//! Stage-0 physical page allocator: the `loos_kmem` buddy allocator wired
//! behind the kernel's `kalloc`/`kalloc_high` C ABI.
//!
//! Bootstrap order (the chicken-and-egg this module exists to solve):
//! `kalloc_init` (C) picks the low (<4 GiB) and high arena ranges from the
//! boot memory map and serves bump allocations. `loos_pmm_init` then builds
//! one buddy allocator per arena — its metadata `Vec`s come from the Rust
//! heap above the still-live C bump allocator — and only afterwards reads
//! the bump cursors and hands the *remaining* arena frames to the buddy
//! pools. From that moment `kalloc`/`kalloc_high` delegate here and the
//! bump cursors never move again, so pre-PMM allocations (early probe
//! buffers, the buddy metadata itself) can never be handed out twice.
//! `kfree` returns PMM pages to the pool; pointers that predate the PMM
//! (or do not belong to it) are recognised by range and ignored.
//!
//! Buddy blocks are at most `2^MAX_ORDER` frames, and each arena's buddy
//! base frame is aligned down to that block size, which makes every
//! returned block aligned to its own size in absolute addresses.

use core::ptr::null_mut;
use core::sync::atomic::{AtomicBool, Ordering};
use loos_kmem::buddy::{BuddyAllocator, MAX_ORDER};
use loos_ksync::SpinLock;

const PAGE: u64 = 4096;

/// One arena: a buddy allocator plus the frame range actually pooled
/// (the buddy index space may start below the pool for alignment).
struct Arena {
    buddy: BuddyAllocator,
    pool_first: u64,
    pool_last: u64,
}

struct Pmm {
    low: Arena,
    high: Option<Arena>,
}

static PMM: SpinLock<Option<Pmm>> = SpinLock::new(None);
static LIVE: AtomicBool = AtomicBool::new(false);

extern "C" {
    fn kalloc_bump_low_cursor() -> u64;
    fn kalloc_bump_high_cursor() -> u64;
}

fn make_arena(base: u64, end: u64) -> Option<Arena> {
    let first = base.div_ceil(PAGE);
    let last = end / PAGE;
    if last <= first {
        return None;
    }
    // Align the buddy base down to the largest block so absolute addresses
    // inherit the block alignment; the padding frames are never pooled.
    let buddy_base = first & !((1u64 << MAX_ORDER) - 1);
    let buddy = BuddyAllocator::new(buddy_base, last - buddy_base);
    Some(Arena { buddy, pool_first: first, pool_last: last })
}

fn pool_from(arena: &mut Arena, used_end: u64) {
    let start = arena.pool_first.max(used_end.div_ceil(PAGE));
    if start < arena.pool_last {
        // Cannot fail for a fresh allocator; if it ever did, the arena
        // simply stays unpooled rather than risking double ownership.
        if arena.buddy.add_free(start, arena.pool_last - start).is_ok() {
            arena.pool_first = start;
            return;
        }
    }
    arena.pool_first = arena.pool_last; // empty pool
}

/// Builds both buddies (metadata still bump-allocated), snapshots the bump
/// cursors, pools the untouched remainder of each arena, and goes live.
/// Called once from `kalloc_pmm_init` (C) right after `kalloc_init`.
#[no_mangle]
pub extern "C" fn loos_pmm_init(low_base: u64, low_end: u64, high_base: u64, high_end: u64) {
    let Some(mut low) = make_arena(low_base, low_end) else { return };
    let mut high = if high_end > high_base { make_arena(high_base, high_end) } else { None };
    // SAFETY: plain C getters reading the bump cursors; called after all
    // metadata allocation so the heap's own growth is excluded from pools.
    let (low_used, high_used) = unsafe { (kalloc_bump_low_cursor(), kalloc_bump_high_cursor()) };
    pool_from(&mut low, low_used);
    if let Some(h) = high.as_mut() {
        pool_from(h, high_used);
    }
    let _irq = crate::IrqOff::new();
    *PMM.lock() = Some(Pmm { low, high });
    LIVE.store(true, Ordering::Release);
}

/// Whether the buddy PMM owns the arenas (C side falls back to bump before).
#[no_mangle]
pub extern "C" fn loos_pmm_live() -> i32 {
    LIVE.load(Ordering::Acquire) as i32
}

fn order_for(size: u64, align: u64) -> Option<usize> {
    let pages = size.checked_add(PAGE - 1)? / PAGE;
    let by_size = if pages <= 1 { 0 } else { (pages - 1).ilog2() as usize + 1 };
    let by_align = if align <= PAGE { 0 } else { (align / PAGE).ilog2() as usize };
    let order = by_size.max(by_align);
    (order <= MAX_ORDER).then_some(order)
}

fn alloc_in(arena: &mut Arena, order: usize) -> *mut u8 {
    match arena.buddy.alloc(order) {
        Ok(frame) => (frame * PAGE) as *mut u8,
        Err(_) => null_mut(),
    }
}

/// Memory below 4 GiB that the heap leaves alone: drivers and the desktop's surfaces need some whatever programs do.
fn low_reserve(low: &Arena) -> u64 {
    ((low.pool_last - low.pool_first) / 16).min((64 << 20) / PAGE)
}

/// [`low_reserve`] in bytes, as far as it is still free.
pub(crate) fn reserved() -> u64 {
    let _irq = crate::IrqOff::new();
    PMM.lock().as_ref().map_or(0, |p| low_reserve(&p.low).min(p.low.buddy.free_frames()) * PAGE)
}

/// Allocates `size` bytes with `align` (power of two, validated by the C
/// caller). `prefer_high` tries the >4 GiB arena first and falls back to
/// the low arena; otherwise only the low arena is used (DMA32 users).
#[no_mangle]
pub extern "C" fn loos_pmm_alloc(size: u64, align: u64, prefer_high: i32) -> *mut u8 {
    let Some(order) = order_for(size.max(1), align) else { return null_mut() };
    let _irq = crate::IrqOff::new();
    let mut guard = PMM.lock();
    let Some(pmm) = guard.as_mut() else { return null_mut() };
    if prefer_high != 0 {
        if let Some(h) = pmm.high.as_mut() {
            let p = alloc_in(h, order);
            if !p.is_null() {
                return p;
            }
        }
        if pmm.low.buddy.free_frames() < low_reserve(&pmm.low) + (1 << order) {
            return null_mut();
        }
    }
    alloc_in(&mut pmm.low, order)
}

/// Returns a `loos_pmm_alloc` block to its arena. Foreign pointers
/// (pre-PMM bump blocks, Rust-heap blocks) fall outside both pools or
/// fail the buddy's own checks and are ignored.
#[no_mangle]
pub extern "C" fn loos_pmm_free(ptr: *mut u8) {
    if ptr.is_null() {
        return;
    }
    let frame = ptr as u64 / PAGE;
    let _irq = crate::IrqOff::new();
    let mut guard = PMM.lock();
    let Some(pmm) = guard.as_mut() else { return };
    if (pmm.low.pool_first..pmm.low.pool_last).contains(&frame) {
        let _ = pmm.low.buddy.free(frame);
    } else if let Some(h) = pmm.high.as_mut() {
        if (h.pool_first..h.pool_last).contains(&frame) {
            let _ = h.buddy.free(frame);
        }
    }
}

/// Bytes currently free in both pools (C accounting; 0 before live).
#[no_mangle]
pub extern "C" fn loos_pmm_free_bytes() -> u64 {
    let _irq = crate::IrqOff::new();
    let guard = PMM.lock();
    guard.as_ref().map_or(0, |p| {
        let f = |a: &Arena| a.buddy.free_frames();
        (f(&p.low) + p.high.as_ref().map_or(0, f)) * PAGE
    })
}

/// Bytes pooled in both arenas (C accounting; 0 before live).
#[no_mangle]
pub extern "C" fn loos_pmm_total_bytes() -> u64 {
    let _irq = crate::IrqOff::new();
    let guard = PMM.lock();
    guard.as_ref().map_or(0, |p| {
        let t = |a: &Arena| (a.pool_last - a.pool_first) * PAGE;
        t(&p.low) + p.high.as_ref().map_or(0, t)
    })
}
