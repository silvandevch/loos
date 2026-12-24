//! Kernel threads: work of the kernel and its modules that goes on beside the desktop, on whatever processor is free.
//!
//! A thread runs with the kernel lock ([`crate::klock`]), like all kernel code, and lets go of it where it says so: in
//! [`sleep_us`] and [`pause`], where it also leaves its processor, and in [`crate::klock::outside`] for long work on memory
//! of its own. It is never interrupted anywhere else, so what is shared needs no further locks; but whoever waits must not
//! keep a reference into shared things (the file tree, the network, a service) across one of these calls.
//!
//! Threads run on the application processors. On a machine without any they take turns with the main loop, in
//! [`crate::idle_us`].
use crate::smp;
use alloc::boxed::Box;
use alloc::rc::Rc;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::cell::{Cell, RefCell, UnsafeCell};
use core::ops::Range;
use core::sync::atomic::{AtomicBool, AtomicPtr, AtomicU32, AtomicU64, Ordering};

/// Bytes of a thread's stack. Nothing is mapped around it: the words at its end are checked instead.
const STACK: usize = 256 << 10;
const CANARY: u64 = 0x6b73_7461_636b_2121;
/// A thread that calls [`pause`] keeps its processor for this long.
const TURN_US: u64 = 2_000;

/// A thread that waited this long for a processor goes first, whatever its class.
const PATIENCE_US: u64 = 100_000;

/// How urgent a thread is. Of those that can run, the more urgent one does.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Class {
    /// Has a deadline and little to do: sound, the network card.
    Urgent,
    /// Somebody waits for the result.
    Normal,
    /// Nobody does.
    Background,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum State {
    Ready,
    Running,
    /// Until then, on the microsecond clock.
    Sleeping(u64),
    Done,
}

/// What a thread and whoever started it both see.
#[derive(Default)]
struct Shared {
    /// It should stop, and how much it did: also for those who look without the kernel lock.
    cancel: Arc<AtomicBool>,
    moved: Arc<AtomicU64>,
    done: Cell<bool>,
    note: RefCell<String>,
}

struct Thread {
    id: u32,
    name: String,
    class: Class,
    state: State,
    /// Where its registers are, while it does not run.
    rsp: usize,
    stack: Box<[u64]>,
    work: Option<Box<dyn FnOnce()>>,
    /// An address in the module whose code it runs.
    code: usize,
    shared: Rc<Shared>,
    /// When it got its processor or, while it waits for one, when it began to; and how long it had one in all.
    since: u64,
    ran_us: u64,
    /// Order among equals: the one that waited longest goes first.
    turn: u64,
    /// It let go of the kernel lock ([`outside`]).
    unlocked: bool,
}

impl Thread {
    /// Its class, unless it has waited so long that it is time.
    fn rank(&self, now: u64) -> Class {
        if self.state == State::Ready && now.saturating_sub(self.since) > PATIENCE_US { Class::Urgent } else { self.class }
    }
}

struct Table(UnsafeCell<(Vec<Box<Thread>>, u64)>);
// SAFETY: accessed with the kernel lock held; what threads share is, too.
unsafe impl Sync for Table {}
static TABLE: Table = Table(UnsafeCell::new((Vec::new(), 0)));
fn table() -> &'static mut (Vec<Box<Thread>>, u64) {
    // SAFETY: see the Sync impl; references are not kept across a switch.
    unsafe { &mut *TABLE.0.get() }
}

/// The thread on each processor, and where the registers of what ran there before are.
static CURRENT: [AtomicPtr<Thread>; smp::MAX_CPU] = [const { AtomicPtr::new(core::ptr::null_mut()) }; smp::MAX_CPU];
static BEFORE: [AtomicU64; smp::MAX_CPU] = [const { AtomicU64::new(0) }; smp::MAX_CPU];
/// For processors without the lock: how many threads could run, and when the next one wants to.
static READY: AtomicU32 = AtomicU32::new(0);
static NEXT: AtomicU64 = AtomicU64::new(u64::MAX);

extern "C" {
    fn time_us() -> u64;
    /// Pushes the registers a function must keep, stores the stack pointer to `*save` and goes on where `load` was stored.
    fn loos_switch(save: *mut u64, load: u64);
}
core::arch::global_asm!(
    ".global loos_switch",
    "loos_switch:",
    "push rbp",
    "push rbx",
    "push r12",
    "push r13",
    "push r14",
    "push r15",
    "mov [rdi], rsp",
    "mov rsp, rsi",
    "pop r15",
    "pop r14",
    "pop r13",
    "pop r12",
    "pop rbx",
    "pop rbp",
    "ret",
);

fn now() -> u64 {
    // SAFETY: monotonic clock.
    unsafe { time_us() }
}

/// Brings [`READY`] and [`NEXT`] up to date, and processors for what became ready.
fn refresh() {
    let (mut ready, mut next) = (0, u64::MAX);
    for t in &table().0 {
        match t.state {
            State::Ready => ready += 1,
            State::Sleeping(until) => next = next.min(until),
            _ => {}
        }
    }
    NEXT.store(next, Ordering::Release);
    if ready > READY.swap(ready, Ordering::AcqRel) {
        smp::kick(ready as usize);
    }
    smp::due_at(next);
}

/// Whether a thread could run now. Needs no lock.
pub fn waiting() -> bool {
    READY.load(Ordering::Acquire) > 0 || NEXT.load(Ordering::Acquire) <= now()
}
/// For whoever runs programs, which holds the kernel lock: whether a thread should have this processor before the next
/// program. An urgent one at any time; others in `turn` with programs, and work nobody waits for only when no program
/// does (`programs`) or it was put off for long.
pub fn first(turn: bool, programs: bool) -> bool {
    if !waiting() {
        return false;
    }
    let at = now();
    let ready = table().0.iter().filter(|t| match t.state {
        State::Ready => true,
        State::Sleeping(until) => until <= at,
        _ => false,
    });
    ready.map(|t| t.rank(at)).min().is_some_and(|c| match c {
        Class::Urgent => true,
        Class::Normal => turn,
        Class::Background => turn && !programs,
    })
}
/// When the next sleeping thread wakes up, on the microsecond clock. Needs no lock.
pub fn next_due() -> u64 {
    NEXT.load(Ordering::Acquire)
}

extern "C" fn enter() -> ! {
    let t = current().expect("a thread was entered");
    let work = t.work.take();
    if let Some(work) = work {
        work();
    }
    leave(State::Done);
    unreachable!("a finished thread went on")
}

fn current() -> Option<&'static mut Thread> {
    let p = CURRENT[smp::this_cpu()].load(Ordering::Relaxed);
    // SAFETY: the running thread stays in the table until it is done, and only it and the table's user, who has the lock,
    // look at it.
    unsafe { p.as_mut() }
}

/// Whether this code runs in a kernel thread.
pub fn here() -> bool {
    !CURRENT[smp::this_cpu()].load(Ordering::Relaxed).is_null()
}

/// Gives the processor back. It returns when the thread has one again, perhaps another.
fn leave(state: State) {
    let me = smp::this_cpu();
    let Some(t) = current() else { return };
    t.state = state;
    let save = core::ptr::from_mut(&mut t.rsp).cast::<u64>();
    // SAFETY: this processor went from there into this thread, in `run_one`, and waits in the switch.
    unsafe { loos_switch(save, BEFORE[me].load(Ordering::Relaxed)) };
}

/// Runs the most urgent thread that is ready until it leaves this processor, `me`. False if there is none. The caller
/// holds the kernel lock, is no thread itself, and holds the lock again afterwards; others had it meanwhile.
pub fn run_one(me: usize) -> bool {
    let at = now();
    let (list, turns) = table();
    for t in list.iter_mut().filter(|t| matches!(t.state, State::Sleeping(until) if until <= at)) {
        *turns += 1;
        (t.state, t.turn, t.since) = (State::Ready, *turns, at);
    }
    let Some(t) = list.iter_mut().filter(|t| t.state == State::Ready).min_by_key(|t| (t.rank(at), t.turn)) else {
        refresh();
        return false;
    };
    (t.state, t.since) = (State::Running, at);
    let (id, rsp, p) = (t.id, t.rsp as u64, core::ptr::from_mut(&mut **t));
    CURRENT[me].store(p, Ordering::Relaxed);
    refresh();
    crate::klock::now_for(crate::klock::For::Thread);
    // SAFETY: `rsp` is what `leave` or `spawn` stored; the thread comes back here through BEFORE.
    unsafe { loos_switch(BEFORE[me].as_ptr(), rsp) };
    CURRENT[me].store(core::ptr::null_mut(), Ordering::Relaxed);
    let (list, turns) = table();
    if let Some(i) = list.iter().position(|t| t.id == id) {
        let t = &mut list[i];
        assert!(t.stack[..4].iter().all(|w| *w == CANARY), "the kernel thread {} ran out of stack", t.name);
        let end = now();
        t.ran_us += end.saturating_sub(t.since);
        t.since = end;
        *turns += 1;
        t.turn = *turns;
        if t.state == State::Done {
            t.shared.done.set(true);
            list.remove(i); // this is the processor's own stack again: the thread's can go
        }
    }
    refresh();
    true
}

/// Starts a thread. The caller holds the kernel lock.
fn start(name: &str, class: Class, shared: Rc<Shared>, work: Box<dyn FnOnce()>) {
    static IDS: AtomicU32 = AtomicU32::new(1);
    // SAFETY: a wide pointer is two words: data, vtable. The vtable lies in the module of the code.
    let [_, code]: [usize; 2] = unsafe { core::mem::transmute(core::ptr::from_ref::<dyn FnOnce()>(&*work)) };
    let mut stack = alloc::vec![CANARY; STACK / 8].into_boxed_slice();
    // What `loos_switch` takes from the stack: six registers and where to go, then the alignment a function starts with.
    let top = stack.len() - 2 - usize::from(stack.as_ptr() as usize % 16 == 0);
    stack[top - 7..top - 1].fill(0);
    stack[top - 1] = enter as extern "C" fn() -> ! as usize as u64;
    let rsp = core::ptr::from_ref(&stack[top - 7]) as usize;
    let (list, turns) = table();
    *turns += 1;
    list.push(Box::new(Thread {
        id: IDS.fetch_add(1, Ordering::Relaxed),
        name: name.into(),
        class,
        state: State::Ready,
        rsp,
        stack,
        work: Some(work),
        code,
        shared,
        since: now(),
        ran_us: 0,
        turn: *turns,
        unlocked: false,
    }));
    refresh();
}

/// Work in a thread of its own, and its result. Dropping it asks the thread to stop.
pub struct Job<T> {
    shared: Rc<Shared>,
    result: Rc<RefCell<Option<T>>>,
}

/// Runs `work` in a new thread.
pub fn spawn<T: 'static>(name: &str, class: Class, work: impl FnOnce() -> T + 'static) -> Job<T> {
    spawn_with(name, class, Arc::default(), Arc::default(), work)
}
/// As [`spawn`], with the flag that asks it to stop and the counter of [`moved`] from elsewhere.
pub fn spawn_with<T: 'static>(name: &str, class: Class, cancel: Arc<AtomicBool>, moved: Arc<AtomicU64>, work: impl FnOnce() -> T + 'static) -> Job<T> {
    let job = Job { shared: Rc::new(Shared { cancel, moved, ..Shared::default() }), result: Rc::new(RefCell::new(None)) };
    let result = job.result.clone();
    start(name, class, job.shared.clone(), Box::new(move || {
        let r = work();
        *result.borrow_mut() = Some(r);
    }));
    job
}

impl<T> Job<T> {
    /// The result, once, when the thread has ended.
    pub fn take(&self) -> Option<T> {
        if self.shared.done.get() { self.result.borrow_mut().take() } else { None }
    }
    pub fn is_done(&self) -> bool {
        self.shared.done.get()
    }
    /// Asks the thread to stop: it sees that in [`cancelled`].
    pub fn cancel(&self) {
        self.shared.cancel.store(true, Ordering::Relaxed);
    }
    /// What it said last with [`note`].
    pub fn note(&self) -> String {
        self.shared.note.borrow().clone()
    }
    /// Asks it to stop and waits for at most `ms` milliseconds. False if it did not.
    pub fn stop(&self, ms: u32) -> bool {
        self.cancel();
        let until = now() + u64::from(ms) * 1000;
        while !self.is_done() && now() < until {
            sleep_us(500);
        }
        self.is_done()
    }
}
impl<T> Drop for Job<T> {
    fn drop(&mut self) {
        self.cancel();
    }
}

/// Whether the one who started this thread wants it to stop. Always false outside of threads.
pub fn cancelled() -> bool {
    current().is_some_and(|t| t.shared.cancel.load(Ordering::Relaxed))
}
/// Says what this thread is doing, for whoever waits for it.
pub fn note(text: &str) {
    if let Some(t) = current() {
        *t.shared.note.borrow_mut() = text.into();
    }
}
/// For long work, after every piece of `n` (bytes, files): counts it, and is a [`pause`]. False if the work should stop.
pub fn moved(n: u64) -> bool {
    let Some(t) = current() else { return true };
    t.shared.moved.fetch_add(n, Ordering::Relaxed);
    pause();
    !cancelled()
}

/// Waits. Others have the kernel and the processor meanwhile: no reference into anything shared may be kept.
pub fn sleep_us(us: u32) {
    if here() {
        leave(State::Sleeping(now() + u64::from(us)));
    } else {
        crate::idle_us(us);
    }
}

/// For long work, now and then: lets others have the kernel, and the processor if this thread had it for a while. The same
/// rule as for [`sleep_us`]. Does nothing outside of threads.
pub fn pause() {
    let Some(t) = current() else { return };
    if now().saturating_sub(t.since) >= TURN_US {
        leave(State::Ready);
    } else {
        // SAFETY: a thread holds the lock here, and keeps nothing by the rule above.
        unsafe { crate::klock::outside(|| ()) };
    }
}

/// Runs `f`, long work on memory of the caller's own, without the kernel lock if this is a thread. The rule of
/// [`sleep_us`] holds, and in `f` only [`inside`] may touch what is shared.
pub fn outside<R>(f: impl FnOnce() -> R) -> R {
    let Some(t) = current().filter(|t| !t.unlocked) else { return f() };
    t.unlocked = true;
    // SAFETY: the thread holds the lock, and per contract nobody uses anything shared in `f`.
    let r = unsafe { crate::klock::outside(f) };
    t.unlocked = false;
    r
}
/// Runs `f` with the kernel lock, for a step of work that goes on [`outside`]. Elsewhere it is there already.
pub fn inside<R>(f: impl FnOnce() -> R) -> R {
    let Some(t) = current().filter(|t| t.unlocked) else { return f() };
    crate::klock::enter();
    t.unlocked = false;
    let r = f();
    if now().saturating_sub(t.since) >= TURN_US {
        leave(State::Ready); // a good place for others to have the processor
    }
    t.unlocked = true;
    // SAFETY: held; `f` is over.
    unsafe { crate::klock::leave() };
    r
}

/// Whether a thread runs code in `range`.
pub(crate) fn used_by(range: &Range<usize>) -> bool {
    table().0.iter().any(|t| range.contains(&t.code))
}

pub(crate) fn list_len() -> usize {
    table().0.len()
}

/// One line of the list of threads.
pub struct Info {
    pub id: u32,
    pub name: String,
    pub class: Class,
    pub cpu_us: u64,
    /// The most it had on its stack so far, in bytes.
    pub stack: usize,
}
pub fn list() -> Vec<Info> {
    table().0.iter().map(|t| Info {
        id: t.id,
        name: t.name.clone(),
        class: t.class,
        cpu_us: t.ran_us,
        stack: t.stack.iter().skip_while(|w| **w == CANARY).count() * 8,
    }).collect()
}
