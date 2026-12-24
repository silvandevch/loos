//! Kernel threads (`src/thread.rs`) on host threads that play the processors.
#![allow(dead_code)]
extern crate alloc;

#[path = "../src/klock.rs"]
mod klock;
#[path = "../src/thread.rs"]
mod thread;

/// What `thread.rs` needs of the processors.
mod smp {
    use std::cell::Cell;
    pub const MAX_CPU: usize = 32;
    thread_local! { pub static CPU: Cell<usize> = const { Cell::new(0) }; }
    #[inline(never)]
    pub fn this_cpu() -> usize {
        // A kernel thread may go on elsewhere: never from a cached address.
        std::hint::black_box(CPU.with(Cell::get))
    }
    pub fn kick(_: usize) {}
    pub fn due_at(_: u64) {}
    pub fn take_owed() -> u32 {
        0
    }
    pub fn wake_all(_: u32) {}
}
fn idle_us(us: u32) {
    // SAFETY: the test's main thread holds the lock here and keeps nothing.
    unsafe { klock::outside(|| std::thread::sleep(std::time::Duration::from_micros(us.into()))) };
}
#[no_mangle]
extern "C" fn time_us() -> u64 {
    static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    START.get_or_init(std::time::Instant::now).elapsed().as_micros() as u64 + 1
}

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use thread::{spawn, Class};

/// Runs `test` with the kernel lock held, beside `cpus` processors that run kernel threads.
fn with_processors(cpus: usize, test: impl FnOnce()) {
    static ONE: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
    let stop = AtomicBool::new(false);
    std::thread::scope(|s| {
        for me in 1..=cpus {
            let stop = &stop;
            s.spawn(move || {
                smp::CPU.with(|c| c.set(me));
                while !stop.load(Ordering::Relaxed) {
                    if thread::waiting() {
                        klock::enter();
                        thread::run_one(me);
                        // SAFETY: held, nothing kept.
                        unsafe { klock::leave() };
                    }
                    std::thread::yield_now();
                }
            });
        }
        klock::enter();
        test();
        // SAFETY: as above.
        unsafe { klock::leave() };
        stop.store(true, Ordering::Relaxed);
    });
}
fn wait_for<T>(j: &thread::Job<T>) -> T {
    for _ in 0..20_000 {
        if let Some(r) = j.take() {
            return r;
        }
        idle_us(200);
    }
    panic!("the thread did not end");
}

#[test]
fn threads_return_results_and_share_state_under_the_lock() {
    with_processors(4, || {
        let sum = Rc::new(RefCell::new(0u64));
        let jobs: Vec<_> = (0..40u64).map(|i| {
            let sum = sum.clone();
            spawn("adder", Class::Normal, move || {
                for k in 0..200 {
                    *sum.borrow_mut() += 1;
                    match k % 3 {
                        0 => thread::pause(),
                        1 => thread::sleep_us(5),
                        // SAFETY: a thread has the lock; nothing is borrowed.
                        _ => unsafe { klock::outside(|| std::hint::black_box((0..500u64).sum::<u64>())); },
                    }
                }
                i * 2
            })
        }).collect();
        let total: u64 = jobs.iter().map(wait_for).sum();
        assert_eq!(total, (0..40).map(|i| i * 2).sum::<u64>());
        assert_eq!(*sum.borrow(), 8000);
        assert!(thread::list().is_empty(), "ended threads are gone");
        assert!(jobs[0].take().is_none(), "a result is given once");
    });
}

#[test]
fn sleeping_takes_the_time_and_nobody_elses_processor() {
    with_processors(1, || {
        let sleeper = spawn("sleeper", Class::Normal, || {
            let t = time_us();
            thread::sleep_us(30_000);
            time_us() - t
        });
        let quick = spawn("quick", Class::Background, || time_us());
        let at = time_us();
        assert!(wait_for(&quick) < at + 25_000, "the only processor was free meanwhile");
        let slept = wait_for(&sleeper);
        assert!((30_000..200_000).contains(&slept), "{slept}");
    });
}

#[test]
fn work_goes_on_without_the_lock_and_comes_back_for_steps() {
    with_processors(3, || {
        let total = Rc::new(std::cell::Cell::new(0u64));
        let jobs: Vec<_> = (0..12).map(|_| {
            let total = total.clone();
            spawn("worker", Class::Background, move || {
                thread::outside(|| {
                    for _ in 0..300 {
                        let n = std::hint::black_box((0..200u64).map(|i| i % 2).sum::<u64>());
                        thread::inside(|| {
                            // Nested, as when a step calls something that takes a step itself.
                            thread::inside(|| total.set(total.get() + n));
                            thread::outside(|| std::hint::black_box(n));
                        });
                    }
                })
            })
        }).collect();
        jobs.iter().for_each(wait_for);
        assert_eq!(total.get(), 12 * 300 * 100);
    });
}

#[test]
fn a_thread_is_told_to_stop() {
    with_processors(2, || {
        let j = spawn("endless", Class::Normal, || {
            let mut n = 0u64;
            while !thread::cancelled() {
                n += 1;
                thread::note("counting");
                assert!(thread::moved(1) || thread::cancelled());
                thread::sleep_us(100);
            }
            n
        });
        while j.note().is_empty() {
            idle_us(100);
        }
        assert_eq!(j.note(), "counting");
        assert!(!j.is_done());
        assert!(j.stop(2_000));
        assert!(j.take().unwrap() >= 1);
        // Dropping the job says the same.
        let seen = Rc::new(std::cell::Cell::new(false));
        let s = seen.clone();
        drop(spawn("dropped", Class::Normal, move || {
            while !thread::cancelled() {
                thread::sleep_us(100);
            }
            s.set(true);
        }));
        for _ in 0..10_000 {
            if seen.get() {
                return;
            }
            idle_us(100);
        }
        panic!("it goes on");
    });
}

#[test]
fn the_more_urgent_thread_goes_first_and_equals_take_turns() {
    // No processors: this one runs the threads itself, as on a machine with one.
    with_processors(0, || {
        let order = Rc::new(RefCell::new(Vec::new()));
        let jobs: Vec<_> = [("b", Class::Background), ("n1", Class::Normal), ("n2", Class::Normal), ("u", Class::Urgent)].map(|(name, class)| {
            let order = order.clone();
            spawn(name, class, move || {
                for _ in 0..2 {
                    order.borrow_mut().push(name);
                    thread::sleep_us(1);
                }
            })
        }).into();
        while thread::run_one(0) || jobs.iter().any(|j| !j.is_done()) {}
        let order = order.borrow();
        assert_eq!(order[0], "u");
        let first = |n: &str| order.iter().position(|o| *o == n).unwrap();
        assert!(first("n1") < first("n2") && first("n2") < first("b"), "{order:?}");
    });
}
