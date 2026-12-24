//! Kernel heap behind Rust's global allocator.
//!
//! The boot `kalloc` is a bump allocator that never frees, so long-running programs (the Linux layer's
//! page copies, window frames, file buffers) used to leak until the machine ran out of memory. This
//! heap keeps its free lists *inside* the free memory, so it never allocates for itself:
//!
//! * blocks up to 2 KiB: power-of-two size classes, each a singly linked free list of equal blocks
//!   carved from 64 KiB chunks (a block of class `c` is `c`-aligned);
//! * single 4 KiB pages: a list of their own, filled [`PAGE_BATCH`] at a time. Programs' memory is made of these, and
//!   they come and go by the thousand;
//! * larger blocks: whole 4 KiB pages from an address-ordered free list of runs, first fit, split on
//!   allocation and merged with both neighbours on free.
//!
//! Fresh memory comes from a `grow` callback (the bump allocator in the kernel, a host buffer in tests).

use core::alloc::Layout;
use core::ptr::null_mut;

const CLASSES: usize = 8; // 16 .. 2048
const SMALL_MAX: usize = 2048;
const CHUNK: usize = 64 << 10;
const PAGE: usize = 4096;
const GROW_MIN: usize = 1 << 20;
/// Pages taken from the run list at once for the list of single ones.
const PAGE_BATCH: usize = 64;

/// A free page run, stored at its own start.
struct Run {
    pages: usize,
    next: *mut Run,
}

/// The allocator state. `grow(size, align)` returns fresh memory or null.
pub struct Heap {
    small: [*mut u8; CLASSES],
    /// Free single pages, linked through their first word, and how many.
    single: *mut u8,
    singles: usize,
    runs: *mut Run,
    /// Pages on the run list (kept in step with `runs` for O(1) diagnostics/accounting).
    free_pages: usize,
    grow: fn(usize, usize) -> *mut u8,
}

// SAFETY: all raw pointers refer only to memory owned by this heap, and no interior pointer is shared.
unsafe impl Send for Heap {}

fn class(size: usize) -> usize {
    size.max(16).next_power_of_two().trailing_zeros() as usize - 4
}

impl Heap {
    /// An empty heap drawing fresh memory from `grow`.
    pub const fn new(grow: fn(usize, usize) -> *mut u8) -> Self {
        Self { small: [null_mut(); CLASSES], single: null_mut(), singles: 0, runs: null_mut(), free_pages: 0, grow }
    }

    /// Allocates `l` (null when out of memory). The returned memory is uninitialised.
    ///
    /// # Safety
    /// The heap must be accessed exclusively while the returned block is live.
    pub unsafe fn alloc(&mut self, l: Layout) -> *mut u8 {
        if l.align() > PAGE {
            // Take enough whole pages to contain an aligned block, then return the unaligned head/tail.
            let pages = l.size().max(1).div_ceil(PAGE);
            let extra = l.align() / PAGE - 1;
            let total = pages.checked_add(extra).unwrap_or(0);
            if total == 0 {
                return null_mut();
            }
            // SAFETY: the run is ours; the trimmed head and tail are whole pages of it.
            return unsafe {
                let base = self.take_pages(total);
                if base.is_null() {
                    return base;
                }
                let mis = base as usize & (l.align() - 1);
                let lead = if mis == 0 { 0 } else { (l.align() - mis) / PAGE };
                if lead > 0 {
                    self.free_pages(base, lead);
                }
                if extra > lead {
                    self.free_pages(base.add((lead + pages) * PAGE), extra - lead);
                }
                base.add(lead * PAGE)
            };
        }
        let size = l.size().max(l.align());
        if size <= SMALL_MAX {
            let c = class(size);
            if self.small[c].is_null() && !self.refill(c) {
                return null_mut();
            }
            let b = self.small[c];
            // SAFETY: free blocks hold the next pointer in their first word.
            self.small[c] = unsafe { *(b as *mut *mut u8) };
            return b;
        }
        let pages = size.div_ceil(PAGE);
        // SAFETY: the lists only contain memory owned by this heap.
        unsafe {
            if pages == 1 {
                return self.take_single();
            }
            let p = self.take_pages(pages);
            if !p.is_null() || self.single.is_null() {
                return p;
            }
            // The missing piece may be lying around in single pages.
            self.merge_singles();
            self.take_pages(pages)
        }
    }

    /// Returns a block from [`Self::alloc`] with the same layout.
    ///
    /// # Safety
    /// `p` must come from `alloc(l)` on this heap and not be freed twice.
    pub unsafe fn dealloc(&mut self, p: *mut u8, l: Layout) {
        if l.align() > PAGE {
            // SAFETY: the block is `ceil(l.size())` pages at `p`, as handed out above.
            unsafe { self.free_pages(p, l.size().max(1).div_ceil(PAGE)) };
            return;
        }
        let size = l.size().max(l.align());
        if size <= SMALL_MAX {
            let c = class(size);
            // SAFETY: the block is ours and at least pointer sized (classes start at 16 bytes).
            unsafe { *(p as *mut *mut u8) = self.small[c] };
            self.small[c] = p;
            return;
        }
        if size <= PAGE {
            // SAFETY: a page of this heap.
            unsafe { *p.cast::<*mut u8>() = self.single };
            self.single = p;
            self.singles += 1;
            return;
        }
        // SAFETY: as above, page aligned and `pages` long.
        unsafe { self.free_pages(p, size.div_ceil(PAGE)) }
    }

    unsafe fn take_single(&mut self) -> *mut u8 {
        // SAFETY: free pages hold the next pointer in their first word; a fresh batch is ours to cut up.
        unsafe {
            if self.single.is_null() {
                let batch = self.take_pages(PAGE_BATCH);
                if batch.is_null() {
                    return self.take_pages(1);
                }
                for i in (0..PAGE_BATCH).rev() {
                    let p = batch.add(i * PAGE);
                    *p.cast::<*mut u8>() = self.single;
                    self.single = p;
                }
                self.singles += PAGE_BATCH;
            }
            let p = self.single;
            self.single = *p.cast::<*mut u8>();
            self.singles -= 1;
            p
        }
    }

    /// Puts the single pages back among the runs, where neighbours become larger ones. Slow; only when memory is short.
    unsafe fn merge_singles(&mut self) {
        // SAFETY: as above.
        unsafe {
            while !self.single.is_null() {
                let p = self.single;
                self.single = *p.cast::<*mut u8>();
                self.free_pages(p, 1);
            }
        }
        self.singles = 0;
    }

    fn refill(&mut self, c: usize) -> bool {
        let size = 16usize << c;
        // SAFETY: a fresh chunk from the page allocator, carved into blocks linked through their first word.
        unsafe {
            let chunk = self.take_pages(CHUNK / PAGE);
            if chunk.is_null() {
                return false;
            }
            for i in (0..CHUNK / size).rev() {
                let b = chunk.add(i * size);
                *(b as *mut *mut u8) = self.small[c];
                self.small[c] = b;
            }
        }
        true
    }

    /// First fit from the run list; grows the heap when nothing fits.
    unsafe fn take_pages(&mut self, pages: usize) -> *mut u8 {
        if pages == 0 {
            return null_mut();
        }
        let bytes = match pages.checked_mul(PAGE) {
            Some(b) => b,
            None => return null_mut(),
        };
        // SAFETY: runs are valid, disjoint, owned by the heap.
        unsafe {
            let mut link: *mut *mut Run = &mut self.runs;
            while !(*link).is_null() {
                let r = *link;
                if (*r).pages >= pages {
                    self.free_pages -= pages;
                    if (*r).pages == pages {
                        *link = (*r).next;
                    } else {
                        // Hand out the tail: the run keeps its place in the list.
                        (*r).pages -= pages;
                        return (r as *mut u8).add((*r).pages * PAGE);
                    }
                    return r as *mut u8;
                }
                link = &mut (*r).next;
            }
            let want = bytes.max(GROW_MIN);
            let fresh = (self.grow)(want, PAGE);
            if fresh.is_null() {
                // Not enough for the batch: try the exact size.
                return (self.grow)(bytes, PAGE);
            }
            if want > bytes {
                self.free_pages(fresh.add(bytes), want / PAGE - pages);
            }
            fresh
        }
    }

    /// Inserts a run in address order, merging with its neighbours.
    unsafe fn free_pages(&mut self, p: *mut u8, pages: usize) {
        if pages == 0 {
            return;
        }
        // SAFETY: `p` is a run we handed out; list nodes are valid.
        unsafe {
            self.free_pages += pages;
            let node = p as *mut Run;
            let mut prev: *mut Run = null_mut();
            let mut cur = self.runs;
            while !cur.is_null() && (cur as usize) < node as usize {
                prev = cur;
                cur = (*cur).next;
            }
            (*node).pages = pages;
            (*node).next = cur;
            if !cur.is_null() && node as usize + pages * PAGE == cur as usize {
                (*node).pages += (*cur).pages;
                (*node).next = (*cur).next;
            }
            if prev.is_null() {
                self.runs = node;
            } else if prev as usize + (*prev).pages * PAGE == node as usize {
                (*prev).pages += (*node).pages;
                (*prev).next = (*node).next;
            } else {
                (*prev).next = node;
            }
        }
    }

    /// Adds whole pages to the free ones.
    ///
    /// # Safety
    /// `p` is page aligned, `bytes` long and nobody else's.
    pub unsafe fn give(&mut self, p: *mut u8, bytes: usize) {
        // SAFETY: per contract.
        unsafe { self.free_pages(p, bytes / PAGE) };
    }

    /// Bytes on the large-run free list (diagnostics and tests).
    pub fn free_run_bytes(&self) -> usize {
        (self.free_pages + self.singles).saturating_mul(PAGE)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    thread_local! {
        static ARENA: RefCell<(usize, usize)> = const { RefCell::new((0, 0)) };
    }

    fn grow(size: usize, align: usize) -> *mut u8 {
        ARENA.with(|a| {
            let mut a = a.borrow_mut();
            if a.1 == 0 {
                let buf = Box::leak(vec![0u8; 64 << 20].into_boxed_slice());
                *a = (buf.as_mut_ptr() as usize, buf.as_mut_ptr() as usize + buf.len());
            }
            let p = (a.0 + align - 1) & !(align - 1);
            if p + size > a.1 {
                return null_mut();
            }
            a.0 = p + size;
            p as *mut u8
        })
    }

    #[test]
    fn freed_memory_is_reused_instead_of_growing() {
        let mut h = Heap::new(grow);
        let big = Layout::from_size_align(3 << 20, 8).unwrap();
        // Without frees a 64 MiB arena holds ~21 of these; with reuse, any number fits.
        for _ in 0..200 {
            let p = unsafe { h.alloc(big) };
            assert!(!p.is_null(), "large blocks are recycled");
            assert_eq!(p as usize % PAGE, 0);
            unsafe { h.dealloc(p, big) };
        }
        let small = Layout::from_size_align(24, 8).unwrap();
        let mut v = Vec::new();
        for _ in 0..100_000 {
            let p = unsafe { h.alloc(small) };
            assert_eq!(p as usize % 32, 0, "class alignment");
            v.push(p);
        }
        for p in v.drain(..) {
            unsafe { h.dealloc(p, small) };
        }
        let again = unsafe { h.alloc(small) };
        assert!(!again.is_null());
    }

    #[test]
    fn single_pages_are_recycled_and_merge_when_memory_is_short() {
        let mut h = Heap::new(grow);
        let page = Layout::from_size_align(PAGE, PAGE).unwrap();
        // All of the 64 MiB arena in single pages, every one of them distinct.
        let mut all: Vec<*mut u8> = core::iter::from_fn(|| Some(unsafe { h.alloc(page) }).filter(|p| !p.is_null())).collect();
        assert!(all.len() > 15_000);
        all.sort_unstable();
        all.dedup();
        let n = all.len();
        all.into_iter().for_each(|p| unsafe { h.dealloc(p, page) });
        assert_eq!(h.free_run_bytes(), n * PAGE);
        assert!(!unsafe { h.alloc(Layout::from_size_align(32 << 20, PAGE).unwrap()) }.is_null(), "they make up a large block again");
    }

    #[test]
    fn neighbouring_runs_merge_back_into_one() {
        let mut h = Heap::new(grow);
        let l = Layout::from_size_align(8 * PAGE, PAGE).unwrap();
        let ps: Vec<*mut u8> = (0..6).map(|_| unsafe { h.alloc(l) }).collect();
        let before = h.free_run_bytes();
        for &p in ps.iter().rev().step_by(2).chain(ps.iter().step_by(2)) {
            unsafe { h.dealloc(p, l) };
        }
        assert_eq!(h.free_run_bytes(), before + 6 * 8 * PAGE);
        // fully merged: one allocation of all of it fits without growing
        let all = Layout::from_size_align(before + 48 * PAGE, PAGE).unwrap();
        let p = unsafe { h.alloc(all) };
        assert!(!p.is_null());
        assert_eq!(h.free_run_bytes(), 0);
    }

    fn walk(h: &Heap) -> usize {
        let (mut n, mut r) = (h.singles * PAGE, h.runs);
        while !r.is_null() {
            // SAFETY: list nodes are valid.
            unsafe {
                n += (*r).pages * PAGE;
                r = (*r).next;
            }
        }
        n
    }

    #[test]
    fn over_page_alignment_is_honoured_and_reclaimed() {
        let mut h = Heap::new(grow);
        for &(size, align) in &[(3 * PAGE, 64 * PAGE), (PAGE + 7, 16 * PAGE), (1, 4096)] {
            let l = Layout::from_size_align(size, align).unwrap();
            let p = unsafe { h.alloc(l) };
            assert!(!p.is_null());
            assert_eq!(p as usize % align, 0);
            let free = h.free_run_bytes();
            unsafe { p.write_bytes(0x5a, size) };
            unsafe { h.dealloc(p, l) };
            assert_eq!(h.free_run_bytes(), free + size.div_ceil(PAGE) * PAGE);
            assert_eq!(h.free_run_bytes(), walk(&h));
        }
    }

    #[test]
    fn exhaustion_returns_null_and_leaves_the_heap_usable() {
        let mut h = Heap::new(grow);
        assert!(unsafe { h.alloc(Layout::from_size_align(1 << 30, 8).unwrap()) }.is_null());
        assert!(unsafe { h.alloc(Layout::from_size_align(1 << 30, 1 << 20).unwrap()) }.is_null());
        let l = Layout::from_size_align(1 << 20, 8).unwrap();
        let mut got = Vec::new();
        loop {
            let p = unsafe { h.alloc(l) };
            if p.is_null() {
                break;
            }
            got.push(p);
        }
        assert!(got.len() > 32, "the arena was handed out: {}", got.len());
        for p in got {
            unsafe { h.dealloc(p, l) };
        }
        assert!(!unsafe { h.alloc(l) }.is_null());
        assert_eq!(h.free_run_bytes(), walk(&h));
    }

    #[test]
    fn random_cycles_never_overlap_or_corrupt_blocks() {
        let mut h = Heap::new(grow);
        let mut live: Vec<(*mut u8, Layout, u8)> = Vec::new();
        let mut x = 0x2545_f491_4f6c_dd1du64;
        for round in 0..8_000u32 {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            if x % 5 < 3 && live.len() < 160 {
                let size = 1 + (x >> 8) as usize % if x % 7 == 0 { 40_000 } else { 2_500 };
                let align_exp = ((x >> 40) % if x % 11 == 0 { 15 } else { 6 }) as usize;
                let l = Layout::from_size_align(size, 1usize << align_exp).unwrap();
                let p = unsafe { h.alloc(l) };
                assert!(!p.is_null(), "round {round}");
                assert_eq!(p as usize % (1usize << align_exp), 0);
                for &(q, m, _) in &live {
                    assert!(p as usize + size <= q as usize || q as usize + m.size() <= p as usize, "overlap");
                }
                let tag = (round as u8) | 1;
                unsafe { p.write_bytes(tag, size) };
                live.push((p, l, tag));
            } else if !live.is_empty() {
                let (p, l, tag) = live.swap_remove((x >> 20) as usize % live.len());
                assert!(unsafe { core::slice::from_raw_parts(p, l.size()) }.iter().all(|&b| b == tag), "block was corrupted");
                unsafe { h.dealloc(p, l) };
            }
        }
        for (p, l, tag) in live {
            assert!(unsafe { core::slice::from_raw_parts(p, l.size()) }.iter().all(|&b| b == tag));
            unsafe { h.dealloc(p, l) };
        }
        assert_eq!(h.free_run_bytes(), walk(&h));
    }
}
