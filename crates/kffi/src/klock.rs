//! The kernel lock: whoever holds it runs kernel code. Modules, the desktop, the file tree and the network were written for
//! one processor; with this lock "the boot CPU's main loop only" means "only while holding the kernel lock", so other
//! processors can serve their own programs' system calls. The boot CPU holds it whenever it is not asleep
//! ([`crate::idle_us`]); others take it when a program traps. User code runs without it.
//!
//! Whoever is there when it becomes free takes it. Strict turns would be fair, but in a virtual machine the next in line is
//! often not running, and everybody would wait for it. Instead, who waited [`PATIENCE`] is served next, so that neither the
//! desktop nor a busy program can starve the other. It is not taken by interrupt handlers and not recursive.
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};

static TAKEN: AtomicBool = AtomicBool::new(false);
/// Who is served next (a number from [`IDS`]), or 0: whoever comes.
static NEXT: AtomicU32 = AtomicU32::new(0);
static IDS: AtomicU32 = AtomicU32::new(1);
/// Cycles after which somebody who waits is to be served next (0.1 ms or less), and after which others do not care that
/// somebody is: that one may not be running.
const PATIENCE: u64 = 200_000;

/// When the holder got it, and what it was held for so far, in processor cycles.
static SINCE: AtomicU64 = AtomicU64::new(0);
static HELD: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];
static LONGEST: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];
static USE: AtomicU32 = AtomicU32::new(0);

/// What the lock is held for, for [`held`].
#[derive(Clone, Copy)]
pub enum For {
    /// The main loop and everything else.
    Desktop,
    Thread,
    Programs,
}
fn cycles() -> u64 {
    // SAFETY: only reads the timestamp counter.
    unsafe { core::arch::x86_64::_rdtsc() }
}
/// The holder says what follows is for; until then, or until it lets go.
pub fn now_for(what: For) {
    let (now, was) = (cycles(), USE.swap(what as u32, Ordering::Relaxed) as usize);
    let took = now.wrapping_sub(SINCE.swap(now, Ordering::Relaxed));
    HELD[was].fetch_add(took, Ordering::Relaxed);
    LONGEST[was].fetch_max(took, Ordering::Relaxed);
}
/// Cycles the lock was held since the last call, and the longest time at a stretch: for the desktop, for kernel threads,
/// for programs.
pub fn held() -> [(u64, u64); 3] {
    core::array::from_fn(|i| (HELD[i].swap(0, Ordering::Relaxed), LONGEST[i].swap(0, Ordering::Relaxed)))
}

/// Waits for the lock. Interrupts keep their state: a waiting processor still answers TLB shootdowns.
pub fn enter() {
    enter_unless(|| false);
}
/// Waits for the lock until `other` says that there is something else to do. Whether it has the lock now.
pub fn enter_unless(other: impl Fn() -> bool) -> bool {
    let free = || !TAKEN.load(Ordering::Relaxed) && TAKEN.compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed).is_ok();
    if NEXT.load(Ordering::Relaxed) != 0 || !free() {
        let since = cycles();
        let me = IDS.fetch_add(1, Ordering::Relaxed).max(1);
        let got = loop {
            let waited = cycles().wrapping_sub(since);
            let next = NEXT.load(Ordering::Relaxed);
            if waited > PATIENCE && next == 0 {
                let _ = NEXT.compare_exchange(0, me, Ordering::Relaxed, Ordering::Relaxed);
            }
            if (next == 0 || next == me || waited > 10 * PATIENCE) && free() {
                break true;
            }
            if other() {
                break false;
            }
            core::hint::spin_loop();
            // Host threads that wait need not have a processor each, unlike here.
            #[cfg(not(target_os = "none"))]
            std::thread::yield_now();
        };
        let _ = NEXT.compare_exchange(me, 0, Ordering::Relaxed, Ordering::Relaxed);
        if !got {
            return false;
        }
    }
    SINCE.store(cycles(), Ordering::Relaxed);
    USE.store(For::Desktop as u32, Ordering::Relaxed);
    true
}

/// Lets others in.
///
/// # Safety
/// The caller holds the lock and keeps no reference into anything it protects.
pub unsafe fn leave() {
    now_for(For::Desktop);
    let owed = crate::smp::take_owed();
    TAKEN.store(false, Ordering::Release);
    crate::smp::wake_all(owed);
}

/// Runs `f` without the lock: long work on memory of the caller's own, such as drawing, during which other processors may
/// have the kernel.
///
/// # Safety
/// The caller holds the lock. `f` touches nothing the lock protects (files, the network, processes, services), and the
/// caller keeps no reference to such things across the call.
pub unsafe fn outside<R>(f: impl FnOnce() -> R) -> R {
    // SAFETY: per contract.
    unsafe { leave() };
    let r = f();
    enter();
    r
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn excludes_and_lets_everyone_in() {
        static mut N: u64 = 0;
        let work = || {
            for _ in 0..2_000 {
                enter();
                // SAFETY: only while holding the lock, which is what is being tested.
                unsafe { N += 1 };
                // SAFETY: held, nothing kept.
                unsafe { leave() };
                std::thread::yield_now();
            }
        };
        std::thread::scope(|s| (0..4).for_each(|_| drop(s.spawn(work))));
        enter();
        // SAFETY: held; the closure touches nothing.
        assert_eq!(unsafe { outside(|| 7) }, 7);
        // SAFETY: as above.
        assert_eq!(unsafe { N }, 8_000);
        std::thread::scope(|s| assert!(!s.spawn(|| enter_unless(|| true)).join().unwrap(), "it is taken"));
        // SAFETY: held, nothing kept.
        unsafe { leave() };
    }
}
