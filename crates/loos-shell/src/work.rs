//! Work that takes long (a download, a copy) beside the desktop: in a thread of the host's, which it lends with
//! [`set_host`]. Without one (tests) the work is done at once.
//!
//! The work runs at the same time as the desktop and everything else. It has only what it was given, which the compiler
//! checks (`Send`), and does every step that touches files, the network or the desktop's backend in [`inside`].
use alloc::boxed::Box;
use alloc::sync::Arc;
use core::sync::atomic::{AtomicBool, AtomicPtr, AtomicU64, Ordering};
use loos_ksync::SpinLock;

/// How the host does it.
pub struct Host {
    /// Runs the work in a new thread: its name, whether somebody waits for it, a flag that asks it to stop, and a counter
    /// of the bytes it moved.
    pub spawn: fn(&str, bool, Arc<AtomicBool>, Arc<AtomicU64>, Box<dyn FnOnce() + Send>),
    /// Runs a step while nobody else uses what is shared.
    pub inside: fn(&mut dyn FnMut()),
    /// After a piece of long work in a step, with its bytes: lets others have what is shared. False if the work should stop.
    pub moved: fn(u64) -> bool,
}

static HOST: AtomicPtr<Host> = AtomicPtr::new(core::ptr::null_mut());

pub fn set_host(h: Option<&'static Host>) {
    HOST.store(h.map_or(core::ptr::null_mut(), |h| core::ptr::from_ref(h).cast_mut()), Ordering::Release);
}
fn host() -> Option<&'static Host> {
    // SAFETY: null or what `set_host` was given.
    unsafe { HOST.load(Ordering::Acquire).as_ref() }
}

struct Shared<T> {
    result: SpinLock<Option<T>>,
    cancel: Arc<AtomicBool>,
    moved: Arc<AtomicU64>,
}

/// Work under way. Dropping it asks the work to stop, and forgets the result.
pub struct Job<T>(Arc<Shared<T>>);

/// What the work knows of its job.
#[derive(Default)]
pub struct Ctl(Arc<AtomicBool>);
impl Ctl {
    /// Nobody wants the result any more.
    pub fn cancelled(&self) -> bool {
        self.0.load(Ordering::Relaxed)
    }
}

/// Starts `work`. `wanted`: somebody waits for it; otherwise it is done when there is time.
pub fn start<T: Send + 'static>(name: &str, wanted: bool, work: impl FnOnce(&Ctl) -> T + Send + 'static) -> Job<T> {
    let s = Arc::new(Shared { result: SpinLock::new(None), cancel: Arc::default(), moved: Arc::default() });
    let own = s.clone();
    let run: Box<dyn FnOnce() + Send> = Box::new(move || {
        let r = work(&Ctl(own.cancel.clone()));
        *own.result.lock() = Some(r);
    });
    match host() {
        Some(h) => (h.spawn)(name, wanted, s.cancel.clone(), s.moved.clone(), run),
        None => run(),
    }
    Job(s)
}

impl<T> Job<T> {
    /// The result, once it is there.
    pub fn take(&self) -> Option<T> {
        self.0.result.lock().take()
    }
    /// Asks it to stop; its result still comes.
    pub fn cancel(&self) {
        self.0.cancel.store(true, Ordering::Relaxed);
    }
    pub fn is_cancelled(&self) -> bool {
        self.0.cancel.load(Ordering::Relaxed)
    }
    /// Bytes copied, or files removed, so far.
    pub fn moved(&self) -> u64 {
        self.0.moved.load(Ordering::Relaxed)
    }
}
impl<T> Drop for Job<T> {
    fn drop(&mut self) {
        self.cancel();
    }
}

/// One step of work that touches what is shared. No reference to that may leave it.
pub fn inside<R>(f: impl FnOnce() -> R) -> R {
    let Some(h) = host() else { return f() };
    let (mut f, mut r) = (Some(f), None);
    (h.inside)(&mut || r = f.take().map(|f| f()));
    r.expect("the host runs the step")
}

/// See [`Host::moved`]. For code that also runs outside of jobs, where it says to go on.
pub fn moved(n: u64) -> bool {
    host().is_none_or(|h| (h.moved)(n))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn without_a_host_the_work_is_done_at_once() {
        let j = start("test", true, |c| if c.cancelled() { 0 } else { inside(|| 7) });
        assert_eq!((j.take(), j.take()), (Some(7), None));
        assert!(moved(10) && !j.is_cancelled());
    }
}
