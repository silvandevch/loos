//! What the Task Manager shows about the kernel itself (PID 1), counted where the work is done.
use core::sync::atomic::{AtomicU64, Ordering};

static CPU_NS: AtomicU64 = AtomicU64::new(0);
static GPU_NS: AtomicU64 = AtomicU64::new(0);

/// Adds time the kernel and its modules were busy.
pub fn add_cpu_ns(ns: u64) {
    CPU_NS.fetch_add(ns, Ordering::Relaxed);
}
/// Adds time spent copying frames to the screen: there is no GPU queue to charge.
pub fn add_gpu_ns(ns: u64) {
    GPU_NS.fetch_add(ns, Ordering::Relaxed);
}
/// Busy and presenting time so far, in nanoseconds.
pub fn busy() -> (u64, u64) {
    (CPU_NS.load(Ordering::Relaxed), GPU_NS.load(Ordering::Relaxed))
}

static WOKE: AtomicU64 = AtomicU64::new(0);
static STEPS: AtomicU64 = AtomicU64::new(0);
static STEP_US: AtomicU64 = AtomicU64::new(0);
static LONGEST_US: AtomicU64 = AtomicU64::new(0);

pub(crate) fn main_loop_woke(us: u64) {
    WOKE.store(us, Ordering::Relaxed);
}
pub(crate) fn main_loop_step(us: u64) {
    let took = us.saturating_sub(WOKE.load(Ordering::Relaxed));
    STEPS.fetch_add(1, Ordering::Relaxed);
    STEP_US.fetch_add(took, Ordering::Relaxed);
    LONGEST_US.fetch_max(took, Ordering::Relaxed);
}
/// The main loop's steps since the last call, during which no other processor gets into the kernel: how many, their time
/// together, and the longest, in microseconds.
pub fn main_loop() -> (u64, u64, u64) {
    (STEPS.swap(0, Ordering::Relaxed), STEP_US.swap(0, Ordering::Relaxed), LONGEST_US.swap(0, Ordering::Relaxed))
}
