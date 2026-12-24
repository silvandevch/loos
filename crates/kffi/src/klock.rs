//! The kernel lock: whoever holds it runs kernel code. Modules, the desktop, the file tree and the network were written for
//! one processor; with this lock "the boot CPU's main loop only" means "only while holding the kernel lock", so other
//! processors can serve their own programs' system calls. The boot CPU holds it whenever it is not asleep
//! ([`crate::idle_us`]); others take it when a program traps. User code runs without it.
//!
//! It is first come, first served (a ticket lock), so neither the desktop nor a busy program can starve the other. It is
//! not taken by interrupt handlers and not recursive.
use core::sync::atomic::{AtomicU32, Ordering};

static NEXT: AtomicU32 = AtomicU32::new(0);
static SERVING: AtomicU32 = AtomicU32::new(0);

/// Waits for the lock. Interrupts keep their state: a waiting processor still answers TLB shootdowns.
pub fn enter() {
    let ticket = NEXT.fetch_add(1, Ordering::Relaxed);
    while SERVING.load(Ordering::Acquire) != ticket {
        core::hint::spin_loop();
    }
}

/// Lets the next one in.
///
/// # Safety
/// The caller holds the lock and keeps no reference into anything it protects.
pub unsafe fn leave() {
    SERVING.fetch_add(1, Ordering::Release);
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
        // SAFETY: held, nothing kept.
        unsafe { leave() };
    }
}
