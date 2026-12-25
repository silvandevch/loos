//! The processors: what each does when, how they wake each other, and how they share one piece of work.
//!
//! Every application processor goes round the same loop ([`loos_ap_main`]): it helps with a job somebody split
//! ([`parallel`]), runs a kernel thread that is ready ([`crate::thread`]), runs programs ([`Runner`]), and sleeps when there
//! is none of these. The boot processor has the main loop (the desktop), and runs programs while that sleeps.

use crate::{klock, thread};
use alloc::format;
use alloc::string::String;
use core::cell::UnsafeCell;
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use loos_ksync::SpinLock;

/// The most processors LoOS uses (`SMP_MAX_CPUS` in kernel.h).
pub const MAX_CPU: usize = 32;
const MAX_TASKS: usize = 4;

#[derive(Clone, Copy)]
struct Task {
    func: fn(u32),
    arg: u32,
}

const fn noop(_: u32) {}

struct Queue {
    tasks: [Task; MAX_TASKS],
    head: usize,
    tail: usize,
}

impl Queue {
    const fn new() -> Self {
        Self { tasks: [Task { func: noop, arg: 0 }; MAX_TASKS], head: 0, tail: 0 }
    }

    fn push(&mut self, t: Task) -> bool {
        if self.tail - self.head >= MAX_TASKS {
            return false;
        }
        self.tasks[self.tail % MAX_TASKS] = t;
        self.tail += 1;
        true
    }

    fn pending(&self) -> bool {
        self.tail != self.head
    }

    fn pop(&mut self) -> Option<Task> {
        if self.tail == self.head {
            return None;
        }
        let t = self.tasks[self.head % MAX_TASKS];
        self.head += 1;
        Some(t)
    }
}

static QUEUES: [SpinLock<Queue>; MAX_CPU] = [const { SpinLock::new(Queue::new()) }; MAX_CPU];
static DONE: [AtomicU32; MAX_CPU] = [const { AtomicU32::new(0) }; MAX_CPU];
static TOTAL: AtomicU32 = AtomicU32::new(0);

extern "C" {
    fn smp_wake_aps();
    fn smp_online_count() -> u32;
}

/// CPUs online, including the BSP.
pub fn online() -> usize {
    // SAFETY: plain C counter.
    unsafe { smp_online_count() as usize }
}

/// Runs `func` on processor `cpu`, for tests of one processor; other work belongs in a thread.
pub(crate) fn spawn(cpu: usize, func: fn(u32), arg: u32) -> bool {
    if !push(cpu, func, arg) {
        return false;
    }
    // SAFETY: fixed IPI, no memory access.
    unsafe { smp_wake_aps() };
    true
}

/// The processor this code runs on.
pub fn this_cpu() -> usize {
    let cpu: usize;
    // SAFETY: in the kernel, GS points at the processor's block of usermode.S, whose sixth word is its number.
    unsafe { core::arch::asm!("mov {}, gs:[40]", out(reg) cpu, options(nostack, readonly, preserves_flags)) };
    cpu
}

/// What an application processor does as long as the machine runs (called from `ap_entry` after its per-CPU
/// GDT/TSS/IDT is live).
///
/// # Safety
/// The caller is an application processor with a private stack and interrupts enabled (the TLB-shootdown IPI handler
/// must be able to preempt the idle loop; it is a lock-free asm stub that touches no queue or heap state).
#[no_mangle]
pub unsafe extern "C" fn loos_ap_main(cpu: u32) -> ! {
    let me = cpu as usize;
    note_cpu(me);
    loop {
        let task = QUEUES[me].lock().pop();
        if let Some(t) = task {
            (t.func)(t.arg);
        } else if !help() {
            let shared = || thread::waiting() || programs_wait(me) || programs_due();
            // Whoever has the lock may be waiting for this processor to help, and others may be faster.
            let other = || JOB.open.load(Ordering::Acquire) || QUEUES[me].lock().pending() || !shared();
            if shared() && klock::enter_unless(other) {
                if thread::waiting() {
                    thread::run_one(me);
                }
                run_programs(me, None);
                // SAFETY: held, nothing kept.
                unsafe { klock::leave() };
            }
            idle(me);
        }
    }
}

// ---------------------------------------------------------------- programs

/// What runs programs: a module, on every processor that has nothing more urgent.
pub trait Runner: Sync {
    /// Runs programs on processor `cpu` until none is ready, or until the given time on the microsecond clock. The caller
    /// holds the kernel lock, and holds it again afterwards.
    fn run(&self, cpu: usize, until: Option<u64>);
}
struct RunnerSlot(UnsafeCell<Option<&'static dyn Runner>>);
// SAFETY: accessed with the kernel lock held.
unsafe impl Sync for RunnerSlot {}
static RUNNER: RunnerSlot = RunnerSlot(UnsafeCell::new(None));
/// Processors inside of [`Runner::run`].
static RUNNING: AtomicU32 = AtomicU32::new(0);
/// Program threads without a processor, and when a program next wants one for the passing of time.
static PROGRAMS_READY: AtomicU32 = AtomicU32::new(0);
/// Processors, as bits, that threads wait for which can have no other.
static PROGRAMS_BOUND: AtomicU32 = AtomicU32::new(0);
static PROGRAMS_DUE: AtomicU64 = AtomicU64::new(u64::MAX);

/// Sets or removes what runs programs. After a removal, wait until [`runner_busy`] says no.
pub fn set_runner(r: Option<&'static dyn Runner>) {
    // SAFETY: the caller holds the kernel lock, like all kernel code.
    unsafe { *RUNNER.0.get() = r };
    PROGRAMS_READY.store(0, Ordering::Release);
    PROGRAMS_BOUND.store(0, Ordering::Release);
    PROGRAMS_DUE.store(u64::MAX, Ordering::Release);
}
/// Whether a program thread waits that processor `me` could run.
fn programs_wait(me: usize) -> bool {
    PROGRAMS_READY.load(Ordering::Acquire) > 0 || PROGRAMS_BOUND.load(Ordering::Acquire) >> me & 1 != 0
}
/// Whether any program thread waits for a processor.
pub fn programs_waiting() -> bool {
    PROGRAMS_READY.load(Ordering::Acquire) > 0 || PROGRAMS_BOUND.load(Ordering::Acquire) != 0
}
/// Whether a processor other than the boot one has nothing to do.
pub fn somebody_idle() -> bool {
    ASLEEP.load(Ordering::Acquire) != 0 || LOOKING.load(Ordering::Acquire) != 0
}
pub fn runner_busy() -> bool {
    RUNNING.load(Ordering::Acquire) > 0
}

/// For the runner, before it lets go of the kernel lock: how many threads wait for a processor, the processors (as bits)
/// that others are bound to, and when the next one has something to do. Sleeping processors come.
pub fn programs(ready: usize, bound: u32, due_us: u64) {
    PROGRAMS_READY.store(ready as u32, Ordering::Release);
    let new = bound & !PROGRAMS_BOUND.swap(bound, Ordering::AcqRel);
    if new & !1 != 0 {
        OWED[this_cpu()].fetch_or(new & !1, Ordering::Relaxed);
    }
    PROGRAMS_DUE.store(due_us, Ordering::Release);
    due_at(due_us);
    if ready > 0 {
        kick(ready);
    }
}
fn programs_due() -> bool {
    PROGRAMS_DUE.load(Ordering::Acquire) <= now()
}

fn run_programs(me: usize, until: Option<u64>) {
    // SAFETY: the caller holds the kernel lock. A runner is not removed before RUNNING is zero.
    if let Some(r) = unsafe { *RUNNER.0.get() } {
        RUNNING.fetch_add(1, Ordering::AcqRel);
        r.run(me, until);
        RUNNING.fetch_sub(1, Ordering::AcqRel);
    }
}

// ---------------------------------------------------------------- idling

/// How long a processor without work looks for some before it sleeps: waking it takes longer than most waits.
const SPIN_US: u64 = 30;
/// Processors asleep, as bits.
static ASLEEP: AtomicU32 = AtomicU32::new(0);
/// Processors looking for work before they sleep.
static LOOKING: AtomicU32 = AtomicU32::new(0);
/// The one sleeping processor, plus one, that wakes up by itself when something is due, and when that is.
static KEEPER: AtomicUsize = AtomicUsize::new(0);
static KEEPER_DUE: AtomicU64 = AtomicU64::new(u64::MAX);
/// Time each processor had nothing to do, in microseconds.
static IDLE_US: [AtomicU64; MAX_CPU] = [const { AtomicU64::new(0) }; MAX_CPU];

fn now() -> u64 {
    extern "C" {
        fn time_us() -> u64;
    }
    // SAFETY: monotonic clock.
    unsafe { time_us() }
}

/// When the next thread or program wants a processor.
fn next_due() -> u64 {
    thread::next_due().min(PROGRAMS_DUE.load(Ordering::Acquire))
}

/// Processors, as bits, that each processor will wake once it lets go of the kernel lock: sending an interrupt takes longer
/// than most of what is done with the lock.
static OWED: [AtomicU32; MAX_CPU] = [const { AtomicU32::new(0) }; MAX_CPU];
/// Wakes `cpu` when this processor, which holds the kernel lock, lets go of it.
pub fn wake_later(cpu: usize) {
    OWED[this_cpu()].fetch_or(1 << cpu, Ordering::Relaxed);
}
pub(crate) fn take_owed() -> u32 {
    let owed = &OWED[this_cpu()];
    if owed.load(Ordering::Relaxed) == 0 { 0 } else { owed.swap(0, Ordering::Relaxed) }
}
pub(crate) fn wake_all(mut cpus: u32) {
    while cpus != 0 {
        wake(cpus.trailing_zeros() as usize);
        cpus &= cpus - 1;
    }
}

/// Something is due at `us` on the microsecond clock: whoever sleeps longer than that for all has to know.
pub(crate) fn due_at(us: u64) {
    let keeper = KEEPER.load(Ordering::SeqCst);
    if keeper != 0 && us < KEEPER_DUE.load(Ordering::SeqCst) {
        wake_later(keeper - 1);
    }
}

/// Sleeping processors for `n` pieces of work, as bits, as far as there are not enough looking for some already.
fn sleepers(n: usize) -> u32 {
    let mut n = n.saturating_sub(LOOKING.load(Ordering::Acquire) as usize);
    let mut asleep = ASLEEP.load(Ordering::SeqCst);
    let mut chosen = 0;
    while n > 0 && asleep != 0 {
        chosen |= asleep & asleep.wrapping_neg();
        asleep &= asleep - 1;
        n -= 1;
    }
    ASLEEP.fetch_and(!chosen, Ordering::SeqCst); // once is enough
    chosen
}
/// Wakes sleeping processors for `n` pieces of work, once this one lets go of the kernel lock.
pub(crate) fn kick(n: usize) {
    let chosen = sleepers(n);
    if chosen != 0 {
        OWED[this_cpu()].fetch_or(chosen, Ordering::Relaxed);
    }
}

fn idle(me: usize) {
    let work = || programs_wait(me) || JOB.open.load(Ordering::Acquire) || thread::waiting() || programs_due() || QUEUES[me].lock().pending();
    let start = now();
    LOOKING.fetch_add(1, Ordering::AcqRel);
    while !work() && now() < start + SPIN_US {
        core::hint::spin_loop();
    }
    LOOKING.fetch_sub(1, Ordering::AcqRel);
    if !work() {
        let keeper = KEEPER.compare_exchange(0, me + 1, Ordering::SeqCst, Ordering::Relaxed).is_ok();
        let due = if keeper { next_due() } else { u64::MAX };
        if keeper {
            KEEPER_DUE.store(due, Ordering::SeqCst);
        }
        ASLEEP.fetch_or(1 << me, Ordering::SeqCst);
        let us = (due != u64::MAX).then(|| due.saturating_sub(now()).clamp(1, 1_000_000) as u32);
        sleep(me, us, || work() || keeper && next_due() < due);
        ASLEEP.fetch_and(!(1 << me), Ordering::SeqCst);
        if keeper {
            KEEPER_DUE.store(u64::MAX, Ordering::SeqCst);
            KEEPER.store(0, Ordering::SeqCst);
        }
    }
    add_idle(me, now() - start);
}

fn add_idle(cpu: usize, us: u64) {
    IDLE_US[cpu].fetch_add(us, Ordering::Relaxed);
}
/// Time processor `cpu` had nothing to do so far, in microseconds.
pub fn idle_time_us(cpu: usize) -> u64 {
    IDLE_US.get(cpu).map_or(0, |t| t.load(Ordering::Relaxed))
}

/// The main loop, on the boot processor, has nothing to do for `us` microseconds. It holds the kernel lock and nothing
/// else. Programs may have the time, and on a machine with one processor also threads; the rest is slept. Returns when the
/// main loop could go on: it may have waited for the lock after that.
pub(crate) fn boot_idle(us: u32) -> u64 {
    extern "C" {
        fn cpu_idle_us(us: u32);
    }
    let alone = online() <= 1;
    let wanted = now() + u64::from(us);
    // With nobody else to run programs they get a fair share, however busy the desktop is.
    let until = now() + u64::from(if alone && programs_wait(0) { us.max(4_000) } else { us });
    if alone {
        let mut turns = thread::list_len();
        while turns > 0 && thread::waiting() && thread::run_one(0) {
            turns -= 1;
        }
    } else if next_due() <= now() {
        kick(1); // everybody who could have seen to it was busy
    }
    // A thread switch is not worth it for less than half a millisecond.
    if alone || until > now() + 500 && (!somebody_idle() || PROGRAMS_BOUND.load(Ordering::Acquire) & 1 != 0) {
        while now() < until && (programs_wait(0) || programs_due()) && !(alone && thread::waiting()) {
            run_programs(0, Some(until));
            if programs_wait(0) {
                break; // the desktop's turn
            }
        }
    }
    let start = now();
    // Nobody sleeps with an eye on the clock: this processor does.
    let until = if KEEPER.load(Ordering::Acquire) == 0 { until.min(next_due()) } else { until };
    // SAFETY: held, nothing kept; the processor halts until the APIC timer or a wake-up.
    unsafe {
        klock::leave();
        if until > start {
            cpu_idle_us((until - start).min(1_000_000) as u32);
        }
    }
    let woke = now();
    add_idle(0, woke - start);
    klock::enter();
    woke.min(wanted)
}

// ---------------------------------------------------------------- one job, many processors

/// A job in pieces that processors take one after the other.
struct Split {
    /// Somebody has a job here.
    taken: AtomicBool,
    /// Its pieces can be taken: the fields below are set.
    open: AtomicBool,
    work: UnsafeCell<Option<&'static (dyn Fn(usize) + Sync)>>,
    pieces: AtomicUsize,
    next: AtomicUsize,
    /// Processors that may be in the middle of a piece.
    inside: AtomicUsize,
}
// SAFETY: `work` changes only while `open` is unset and nobody is inside.
unsafe impl Sync for Split {}
static JOB: Split = Split { taken: AtomicBool::new(false), open: AtomicBool::new(false), work: UnsafeCell::new(None), pieces: AtomicUsize::new(0), next: AtomicUsize::new(0), inside: AtomicUsize::new(0) };

/// Calls `f(0)` to `f(pieces - 1)`, at the same time on processors that have nothing else to do, and returns when all are
/// done. It waits for nobody who is busy: the caller does what no other takes. `f` runs without the kernel lock on other
/// processors: it works on memory of the caller's own, and every piece on another part of it.
pub fn parallel(pieces: usize, f: &(dyn Fn(usize) + Sync)) {
    if pieces <= 1 || online() <= 1 || JOB.taken.swap(true, Ordering::Acquire) {
        (0..pieces).for_each(f);
        return;
    }
    // SAFETY: `open` is unset; whoever is still inside sees that and leaves. The borrow ends after everybody has left.
    unsafe { *JOB.work.get() = Some(core::mem::transmute::<&(dyn Fn(usize) + Sync), &'static (dyn Fn(usize) + Sync)>(f)) };
    JOB.pieces.store(pieces, Ordering::Relaxed);
    JOB.next.store(0, Ordering::Relaxed);
    JOB.open.store(true, Ordering::SeqCst);
    wake_all(sleepers(pieces - 1)); // now: the caller may keep the lock
    take_pieces(f);
    JOB.open.store(false, Ordering::SeqCst);
    while JOB.inside.load(Ordering::SeqCst) > 0 {
        core::hint::spin_loop();
    }
    JOB.taken.store(false, Ordering::Release);
}

fn take_pieces(f: &(dyn Fn(usize) + Sync)) -> bool {
    let n = JOB.pieces.load(Ordering::Relaxed);
    let mut did = false;
    loop {
        let i = JOB.next.fetch_add(1, Ordering::Relaxed);
        if i >= n {
            return did;
        }
        f(i);
        did = true;
    }
}

/// Does pieces of somebody's job, if there is one with some left.
pub fn help() -> bool {
    if !JOB.open.load(Ordering::Relaxed) {
        return false;
    }
    JOB.inside.fetch_add(1, Ordering::SeqCst);
    let mut did = false;
    if JOB.open.load(Ordering::SeqCst) {
        // SAFETY: the job is open and stays until this processor has left.
        if let Some(f) = unsafe { *JOB.work.get() } {
            did = take_pieces(f);
        }
    }
    JOB.inside.fetch_sub(1, Ordering::SeqCst);
    did
}

// ---------------------------------------------------------------- interrupts for one processor

/// Local APIC ids by CPU number, plus one (0: not online).
static APIC_ID: [AtomicU32; MAX_CPU] = [const { AtomicU32::new(0) }; MAX_CPU];
/// Ends a `hlt`, nothing else.
const WAKE: u32 = 0x21;

fn lapic() -> *mut u32 {
    (rdmsr(loos_khal::msr::APIC_BASE) & 0x000f_ffff_ffff_f000) as *mut u32
}

/// Records the calling processor's APIC id, so that others can reach it.
pub(crate) fn note_cpu(cpu: usize) {
    let l = lapic();
    if !l.is_null() && cpu < MAX_CPU {
        // SAFETY: the local APIC's registers, identity mapped.
        APIC_ID[cpu].store((unsafe { l.add(0x20 / 4).read_volatile() } >> 24) + 1, Ordering::Release);
    }
}

fn send(cpu: usize, vector: u32) {
    let id = APIC_ID.get(cpu).map_or(0, |a| a.load(Ordering::Acquire));
    let l = lapic();
    if id == 0 || l.is_null() {
        return;
    }
    // SAFETY: this processor's own APIC; a fixed interrupt whose handler only acknowledges it, or leaves ring 3.
    unsafe {
        while l.add(0x300 / 4).read_volatile() & 0x1000 != 0 {
            core::hint::spin_loop();
        }
        l.add(0x310 / 4).write_volatile((id - 1) << 24);
        l.add(0x300 / 4).write_volatile(vector | 0x4000);
    }
}

/// Ends the sleep of `cpu`. The boot processor also leaves a program it runs meanwhile.
pub fn wake(cpu: usize) {
    if cpu == 0 { interrupt_user(0) } else { send(cpu, WAKE) }
}

/// Makes `cpu` leave ring 3, as if its time slice had ended. It is lost if the processor is not in ring 3 yet: repeat it
/// until its runtime says it has left.
pub fn interrupt_user(cpu: usize) {
    send(cpu, crate::user::VEC_TICK as u32);
}

/// Halts an application processor until [`wake`], or for at most `us` microseconds if given. `ready` is asked with
/// interrupts off right before, so that a wake-up sent after it said no is not lost.
fn sleep(cpu: usize, us: Option<u32>, ready: impl Fn() -> bool) {
    extern "C" {
        fn user_timer_arm_cpu(cpu: u32, us: u32);
        fn user_timer_stop_cpu(cpu: u32);
    }
    // SAFETY: this processor's timer; `sti`'s one-instruction shadow covers the `hlt`.
    unsafe {
        #[cfg(target_os = "none")]
        core::arch::asm!("cli");
        // A slice timer left over from the last program must not keep waking it.
        user_timer_stop_cpu(cpu as u32);
        if let Some(us) = us {
            user_timer_arm_cpu(cpu as u32, us);
        }
        if ready() {
            #[cfg(target_os = "none")]
            core::arch::asm!("sti");
        } else {
            #[cfg(target_os = "none")]
            core::arch::asm!("sti", "hlt");
        }
        user_timer_stop_cpu(cpu as u32);
    }
}

fn push(cpu: usize, func: fn(u32), arg: u32) -> bool {
    cpu < MAX_CPU && QUEUES[cpu].lock().push(Task { func, arg })
}

fn task_cpu(cpu: u32) {
    DONE[cpu as usize].fetch_add(1, Ordering::SeqCst);
    TOTAL.fetch_add(1, Ordering::SeqCst);
}

/// Boot self-test: put one task on every AP queue and check that all of them ran.
pub(crate) fn selftest(cpus: u32) -> Result<(), String> {
    let n = (cpus as usize).min(MAX_CPU);
    if n <= 1 {
        return Ok(()); // one CPU is trivially "online"
    }
    for c in 0..MAX_CPU {
        DONE[c].store(0, Ordering::SeqCst);
    }
    TOTAL.store(0, Ordering::SeqCst);
    for c in 1..n {
        if !push(c, task_cpu, c as u32) {
            return Err(format!("the queue of processor {c} is full"));
        }
    }
    // SAFETY: sends a fixed IPI through the BSP's local APIC; no memory is touched.
    unsafe { smp_wake_aps() };
    let until = now() + 2_000_000;
    while TOTAL.load(Ordering::SeqCst) as usize != n - 1 {
        crate::idle_us(100); // they may be waiting for the kernel lock already, for a thread that is ready
        if now() > until {
            return Err(format!("{} of {} answer", TOTAL.load(Ordering::SeqCst), n - 1));
        }
    }
    // Every piece of a shared job is done once, and a thread runs, sleeps and gives its result.
    static HITS: [AtomicU32; 256] = [const { AtomicU32::new(0) }; 256];
    for _ in 0..20 {
        parallel(HITS.len(), &|i| {
            HITS[i].fetch_add(1, Ordering::Relaxed);
        });
    }
    let job = thread::spawn("selftest", thread::Class::Normal, || {
        thread::sleep_us(1000);
        this_cpu()
    });
    let until = now() + 1_000_000;
    let mut ran_on = None;
    while ran_on.is_none() && now() < until {
        crate::idle_us(200);
        ran_on = job.take();
    }
    if let Some(i) = HITS.iter().position(|h| h.load(Ordering::Relaxed) != 20) {
        return Err(format!("piece {i} of a job was done {} times instead of 20", HITS[i].load(Ordering::Relaxed)));
    }
    match ran_on {
        Some(c) if c > 0 && c < n => Ok(()),
        Some(c) => Err(format!("a thread ran on processor {c}")),
        None => Err("a thread does not end".into()),
    }
}

// ---------------------------------------------------------------------------
// TLB shootdown (sender side; the receiver is the ktlb_stub in usermode.S,
// vector 0x22 — boot asm stays asm per docs/LANGUAGE.md §C.2).
//
// Protocol: the BSP (only caller context: vm_protect/vm_map_mmio/vm_unmap_page
// in vm.c) publishes [from, to) and bumps TLB_GEN, sends a fixed IPI to all
// other CPUs, and waits until every other online CPU's ack cell equals the
// generation. Each AP's handler flushes invlpg-by-invlpg (or one CR3 reload
// for wide ranges), stores its ack, and EOIs. APs run with IF=1 (ap_entry
// sti) so the handler can preempt idle loops and ring-3 execution.
// ---------------------------------------------------------------------------

/// Matches `SMP_MAX_CPUS` in the C kernel headers.
pub const TLB_MAX_CPUS: usize = 32;
/// IPI vector for TLB shootdown (0x20 = slice timer, 0x21 = wakeup).
const TLB_VECTOR: u32 = 0x22;

/// Range being flushed; written by the sender, read by the asm stub.
#[no_mangle]
pub static TLB_FROM: AtomicU64 = AtomicU64::new(0);
/// End (exclusive) of the flushed range.
#[no_mangle]
pub static TLB_TO: AtomicU64 = AtomicU64::new(0);
/// Generation counter, bumped per shootdown after the range stores.
#[no_mangle]
pub static TLB_GEN: AtomicU64 = AtomicU64::new(0);
/// Per-CPU ack cells, indexed by CPU slot (the stub writes through the
/// pointer installed in its per-CPU block at `ap_entry`).
#[no_mangle]
pub static TLB_ACK: [AtomicU64; TLB_MAX_CPUS] = [const { AtomicU64::new(0) }; TLB_MAX_CPUS];

static TLB_CTR: AtomicU64 = AtomicU64::new(0);
static TLB_SENDING: AtomicBool = AtomicBool::new(false);

fn rdmsr(msr: u32) -> u64 {
    let lo: u32;
    let hi: u32;
    // SAFETY: reading APIC_BASE (0x1b) is side-effect free.
    unsafe {
        core::arch::asm!("rdmsr", in("ecx") msr, out("eax") lo, out("edx") hi, options(nomem, nostack));
    }
    (u64::from(hi) << 32) | u64::from(lo)
}

/// Flushes `[from, to)` from every other online CPU's TLB (the caller has
/// already flushed its own). Serialized: a second concurrent sender spins
/// until the first completes. The ack wait is bounded so a wedged AP can
/// never hang the BSP forever; in practice APs ack within microseconds.
/// No-op with a single CPU, an empty range, or no local APIC.
#[no_mangle]
pub extern "C" fn smp_tlb_shootdown(from: u64, to: u64) {
    let online = online().min(TLB_MAX_CPUS);
    if online <= 1 || from >= to {
        return;
    }
    while TLB_SENDING.swap(true, Ordering::Acquire) {
        core::hint::spin_loop();
    }
    let base = rdmsr(loos_khal::msr::APIC_BASE) & 0x000f_ffff_ffff_f000;
    if base != 0 {
        TLB_FROM.store(from, Ordering::Relaxed);
        TLB_TO.store(to, Ordering::Relaxed);
        let gen = TLB_CTR.fetch_add(1, Ordering::SeqCst) + 1;
        TLB_GEN.store(gen, Ordering::SeqCst);
        // SAFETY: LAPIC MMIO (identity mapped); shorthand "all excluding self".
        // Two attempts: an AP briefly inside an interrupts-off section (e.g.
        // still in cpu_init_ap) acks late rather than never.
        let mut acked = false;
        for _attempt in 0..2 {
            unsafe {
                let lapic = base as *mut u32;
                lapic.add(0x310 / 4).write_volatile(0);
                lapic.add(0x300 / 4).write_volatile(TLB_VECTOR | (3 << 18));
                for _ in 0..1000 {
                    if core::ptr::read_volatile(lapic.add(0x300 / 4)) & 0x1000 == 0 {
                        break;
                    }
                    core::hint::spin_loop();
                }
            }
            for _ in 0..100_000_000u64 {
                if (1..online).all(|s| TLB_ACK[s].load(Ordering::Acquire) == gen) {
                    acked = true;
                    break;
                }
                core::hint::spin_loop();
            }
            if acked {
                break;
            }
        }
        if !acked {
            static LOGGED: AtomicBool = AtomicBool::new(false);
            if !LOGGED.swap(true, Ordering::Relaxed) {
                #[cfg(target_os = "none")]
                {
                    extern "C" {
                        fn serial_puts(s: *const u8);
                    }
                    // SAFETY: static NUL-terminated string.
                    unsafe { serial_puts(b"tlb: shootdown ack timeout (proceeding)\n".as_ptr()) };
                }
            }
        }
    }
    TLB_SENDING.store(false, Ordering::Release);
}

// ---------------------------------------------------------------------------
// Boot self-test (loos.tlbtest): run a tiny ring-3 program on CPU 1 whose
// registers hold known magics across timer slices, while the BSP hammers
// smp_tlb_shootdown (per-page and CR3-reload shapes). Pass = every slice
// boundary observed intact rcx/rdx and the AP acked the final generation.
// This is the only coverage of ktlb_stub's ring-3 path: boot probes alone
// only ever interrupted AP idle loops in ring 0.
// ---------------------------------------------------------------------------

mod tlbtest {
    use super::*;
    use core::alloc::Layout;
    use core::sync::atomic::AtomicPtr;

    const MAGIC_RCX: u64 = 0x1122_3344_5566_7788;
    const MAGIC_RDX: u64 = 0x99aa_bbcc_ddee_ff00;
    const CODE_VA: u64 = 0x40_0000;
    const STACK_VA: u64 = 0x40_1000;
    const PAGE_LAYOUT: Layout = match Layout::from_size_align(4096, 4096) {
        Ok(l) => l,
        Err(_) => panic!(),
    };

    static FRAME: AtomicPtr<crate::user::UFrame> = AtomicPtr::new(core::ptr::null_mut());
    static STOP: AtomicBool = AtomicBool::new(false);
    static STARTED: AtomicBool = AtomicBool::new(false);
    static DONE: AtomicBool = AtomicBool::new(false);
    static CHECKS: AtomicU32 = AtomicU32::new(0);
    static FAILS: AtomicU32 = AtomicU32::new(0);

    extern "C" {
        fn user_timer_ok_cpu(cpu: u32) -> i32;
        fn user_timer_arm_cpu(cpu: u32, us: u32);
        fn user_timer_stop_cpu(cpu: u32);
        fn user_timer_eoi_cpu(cpu: u32);
    }

    /// AP task: run the frame slice by slice until STOP, verifying the
    /// magics the user code left in rcx/rdx after every timer tick.
    fn ring3_task(cpu: u32) {
        let frame = FRAME.load(Ordering::Acquire);
        if frame.is_null() {
            DONE.store(true, Ordering::Release);
            return;
        }
        // SAFETY: BSP published the fully built frame before spawning us.
        let frame = unsafe { &mut *frame };
        STARTED.store(true, Ordering::Release);
        while !STOP.load(Ordering::Acquire) {
            let v = unsafe {
                crate::user::wrmsr(crate::user::MSR_FS_BASE, 0);
                if user_timer_ok_cpu(cpu) != 0 {
                    user_timer_arm_cpu(cpu, 4000);
                }
                let v = crate::user::run_user(frame);
                user_timer_stop_cpu(cpu);
                if v == crate::user::VEC_TICK {
                    user_timer_eoi_cpu(cpu);
                }
                v
            };
            let _ = v;
            CHECKS.fetch_add(1, Ordering::Relaxed);
            // gpr order: rax rcx rdx ...
            if frame.gpr[1] != MAGIC_RCX || frame.gpr[2] != MAGIC_RDX {
                FAILS.fetch_add(1, Ordering::Relaxed);
            }
        }
        DONE.store(true, Ordering::Release);
    }

    /// 1 = pass, 0 = fail. Runs on the BSP; needs an online AP (cpu 1).
    pub fn run() -> u32 {
        use alloc::boxed::Box;
        use crate::user::{PROT_EXEC, PROT_WRITE};

        // Calibrate the LAPIC slice timer (timer_per_ms) — the Lin session
        // normally does this via user_init(); without it arm_cpu writes a
        // count of 1 and slice delivery degenerates.
        crate::user::init();

        // User code: movabs imm64 -> rcx; movabs imm64 -> rdx; jmp $ (spin).
        let code = Box::leak(Box::new([0u8; 4096]));
        let code_pa = code.as_ptr() as u64;
        code[0] = 0x48;
        code[1] = 0xB9;
        code[2..10].copy_from_slice(&MAGIC_RCX.to_le_bytes());
        code[10] = 0x48;
        code[11] = 0xBA;
        code[12..20].copy_from_slice(&MAGIC_RDX.to_le_bytes());
        code[20] = 0xEB;
        code[21] = 0xFE;
        // SAFETY: identity-mapped heap pages, page sized layout.
        let stack = unsafe { alloc::alloc::alloc_zeroed(PAGE_LAYOUT) };
        if stack.is_null() {
            return 0;
        }
        // SAFETY: identity-mapped heap pages, page sized layout.
        let pml4 = unsafe { alloc::alloc::alloc_zeroed(PAGE_LAYOUT) as *mut u64 };
        if pml4.is_null() {
            // SAFETY: fresh allocation above.
            unsafe { alloc::alloc::dealloc(stack, PAGE_LAYOUT) };
            return 0;
        }
        // SAFETY: tables from alloc_zeroed; entry 511 shares the kernel half.
        unsafe {
            let kernel = crate::user::read_cr3() & 0x000f_ffff_ffff_f000;
            *pml4.add(511) = *(kernel as *const u64).add(511);
        }
        // SAFETY: pml4 is ours; pages identity mapped.
        let mapped = unsafe {
            crate::user::map_page(pml4, CODE_VA, code_pa, PROT_EXEC) && crate::user::map_page(pml4, STACK_VA, stack as u64, PROT_WRITE)
        };
        if !mapped {
            cleanup(pml4, stack);
            return 0;
        }
        let mut frame = crate::user::UFrame {
            gpr: [0; 16],
            vector: 0,
            error: 0,
            rip: CODE_VA,
            cs: loos_khal::user::USER_CS as u64,
            rflags: 0x202,
            rsp: STACK_VA + 0x800,
            ss: loos_khal::user::USER_SS as u64,
            cr3: pml4 as u64,
            fx: *loos_khal::user::fx_default(),
        };
        let frame_ptr: *mut crate::user::UFrame = &mut frame;
        CHECKS.store(0, Ordering::Relaxed);
        FAILS.store(0, Ordering::Relaxed);
        STARTED.store(false, Ordering::Relaxed);
        DONE.store(false, Ordering::Relaxed);
        STOP.store(false, Ordering::Relaxed);
        FRAME.store(frame_ptr, Ordering::Release);
        if !super::spawn(1, ring3_task, 1) {
            cleanup(pml4, stack);
            return 0;
        }
        let mut spins = 0u64;
        while !STARTED.load(Ordering::Acquire) && spins < 200_000_000 {
            core::hint::spin_loop();
            spins += 1;
        }
        // Shoot while the AP is in ring 3: per-page flushes every pass, one
        // wide-range (CR3 reload) flush up front.
        super::smp_tlb_shootdown(0x100000, 0x100000 + 4097 * 4096);
        let mut polls = 0u64;
        while CHECKS.load(Ordering::Relaxed) < 30 && FAILS.load(Ordering::Relaxed) == 0 && polls < 5_000 {
            if polls % 20 == 0 {
                super::smp_tlb_shootdown(CODE_VA, STACK_VA + 4096);
            }
            if polls % 500 == 499 {
            }
            polls += 1;
            // Pace the IPIs: an unpaced stream starves the lower-priority
            // slice timer (0x20 < 0x22) and the AP would never return.
            for _ in 0..300_000u32 {
                core::hint::spin_loop();
            }
        }
        STOP.store(true, Ordering::Release);
        spins = 0;
        while !DONE.load(Ordering::Acquire) && spins < 50_000_000 {
            core::hint::spin_loop();
            spins += 1;
        }
        let done = DONE.load(Ordering::Acquire);
        let ok = done
            && CHECKS.load(Ordering::Relaxed) >= 30
            && FAILS.load(Ordering::Relaxed) == 0
            && TLB_ACK[1].load(Ordering::Acquire) == TLB_GEN.load(Ordering::Acquire);
        // Only release the pages once the AP has stopped touching them.
        if done {
            cleanup(pml4, stack);
        }
        ok as u32
    }

    fn cleanup(pml4: *mut u64, stack: *mut u8) {
        // SAFETY: allocations from run() above, freed once, AP already stopped.
        unsafe {
            alloc::alloc::dealloc(pml4 as *mut u8, PAGE_LAYOUT);
            alloc::alloc::dealloc(stack, PAGE_LAYOUT);
        }
    }
}

/// Boot self-test entry (see the `tlbtest` module). 1 = pass.
pub(crate) fn tlb_selftest(cpus: u32) -> bool {
    if cpus < 2 {
        return true; // single CPU: shootdown is a no-op by construction
    }
    tlbtest::run() == 1
}
