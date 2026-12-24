//! Large areas of pixels, drawn on several processors at once: the host says how ([`set_parallel`]), and code that works on
//! rows says which rows are whose ([`rows`]).
use core::sync::atomic::{AtomicPtr, Ordering};

/// Calls the function with every number below the first argument, possibly at the same time, and returns when all are done.
pub type Parallel = fn(usize, &(dyn Fn(usize) + Sync));

static PARALLEL: AtomicPtr<()> = AtomicPtr::new(core::ptr::null_mut());

/// Without a host's way of doing it, everything is drawn by the caller.
pub fn set_parallel(p: Option<Parallel>) {
    PARALLEL.store(p.map_or(core::ptr::null_mut(), |p| p as *mut ()), Ordering::Release);
}

/// Pixels worth waking a processor for.
const PIECE: i32 = 64 << 10;

/// Calls `f(first row, row after the last)` for pieces that together are rows 0 to `h` of an area `w` pixels wide.
pub fn rows(w: i32, h: i32, f: &(dyn Fn(i32, i32) + Sync)) {
    let p = PARALLEL.load(Ordering::Acquire);
    let pieces = (i64::from(w) * i64::from(h) / i64::from(PIECE)).clamp(1, 64).min(i64::from(h.max(1))) as i32;
    if h <= 0 || w <= 0 {
        return;
    }
    if p.is_null() || pieces == 1 {
        return f(0, h);
    }
    // SAFETY: only `set_parallel` stores something else than null there.
    let parallel: Parallel = unsafe { core::mem::transmute(p) };
    let at = |i: i32| (i64::from(h) * i64::from(i) / i64::from(pieces)) as i32;
    parallel(pieces as usize, &|i| f(at(i as i32), at(i as i32 + 1)));
}

/// A pointer to pixels that several processors write, each its own rows.
pub struct Shared<T>(pub *mut T);
// SAFETY: whoever uses it keeps the rows apart.
unsafe impl<T> Sync for Shared<T> {}
impl<T> Shared<T> {
    /// # Safety
    /// `i` lies in the memory the pointer was made for.
    pub unsafe fn at(&self, i: usize) -> *mut T {
        // SAFETY: per contract.
        unsafe { self.0.add(i) }
    }
}

#[cfg(test)]
pub(crate) fn on_threads(n: usize, f: &(dyn Fn(usize) + Sync)) {
    let next = core::sync::atomic::AtomicUsize::new(0);
    std::thread::scope(|s| {
        for _ in 0..4 {
            s.spawn(|| loop {
                let i = next.fetch_add(1, Ordering::Relaxed);
                if i >= n {
                    break;
                }
                f(i);
            });
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_row_is_drawn_once() {
        set_parallel(Some(on_threads));
        for (w, h) in [(1, 1), (1920, 1080), (3840, 7), (100_000, 3), (10, 0), (640, 101)] {
            let mut seen = alloc::vec![0u8; h as usize];
            let p = Shared(seen.as_mut_ptr());
            // SAFETY: `y` is below `h`.
            rows(w, h, &|a, b| (a..b).for_each(|y| unsafe { *p.at(y as usize) += 1 }));
            assert!(seen.iter().all(|n| *n == 1), "{w}x{h}");
        }
    }
}
