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
