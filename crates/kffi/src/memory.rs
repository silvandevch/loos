//! How much memory is left, and the reserve that carries the kernel while whoever knows what can go makes room.
use crate::RESERVE;
use core::ptr::null_mut;
use core::sync::atomic::{AtomicPtr, Ordering};

extern "C" {
    fn kalloc_total() -> u64;
    fn kalloc_free() -> u64;
}

/// Bytes: all, and those that programs and the kernel's heap can still get. What is kept for drivers is not among them.
pub fn size() -> (u64, u64) {
    #[cfg(target_os = "none")]
    let kept = crate::pmm::reserved();
    #[cfg(not(target_os = "none"))]
    let kept = 0;
    // SAFETY: plain C accessors.
    unsafe { (kalloc_total(), kalloc_free().saturating_sub(kept)) }
}

static KEPT: AtomicPtr<u8> = AtomicPtr::new(null_mut());

/// The reserve, once: from the allocator, when there is nothing else.
pub(crate) fn take_reserve() -> *mut u8 {
    KEPT.swap(null_mut(), Ordering::AcqRel)
}
/// Whether the reserve had to be used.
pub fn is_out() -> bool {
    KEPT.load(Ordering::Acquire).is_null()
}
/// Sets a reserve aside if there is none and enough memory for one.
pub fn keep_reserve() {
    let (total, free) = size();
    if is_out() && free > total / 16 + 2 * RESERVE as u64 {
        // SAFETY: a valid layout; the memory is given to the heap by whoever takes it.
        let p = unsafe { alloc::alloc::alloc(core::alloc::Layout::from_size_align_unchecked(RESERVE, 4096)) };
        if !p.is_null() && KEPT.compare_exchange(null_mut(), p, Ordering::AcqRel, Ordering::Relaxed).is_err() {
            // SAFETY: the same layout.
            unsafe { alloc::alloc::dealloc(p, core::alloc::Layout::from_size_align_unchecked(RESERVE, 4096)) };
        }
    }
}
