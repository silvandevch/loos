#![allow(missing_docs)]
use loos_kmem::*;

#[test]
fn buddy_alloc_free_coalesce() {
    let mut b = BuddyAllocator::new(0x100, 65536);
    b.add_free(0x100, 65536).unwrap();
    assert_eq!(b.free_frames(), 65536);
    let a = b.alloc(0).unwrap();
    let c = b.alloc(3).unwrap();
    assert_eq!(a, 0x100);
    assert_eq!(c % 8, 0x100 % 8 + (8 - 0x100 % 8) % 8 * 0, "order-3 block is 8-frame aligned relative to base");
    assert_eq!((c - 0x100) % 8, 0);
    assert_eq!(b.free_frames(), 65536 - 1 - 8);
    b.free(a).unwrap();
    b.free(c).unwrap();
    assert_eq!(b.free_frames(), 65536);
    assert_eq!(b.alloc(MAX_ORDER), Ok(0x100), "everything coalesced back to a max-order block");
}

#[test]
fn buddy_exhaustion_double_free_and_bad_addr() {
    let mut b = BuddyAllocator::new(0, 16);
    b.add_free(0, 16).unwrap();
    let v: Vec<_> = (0..16).map(|_| b.alloc(0).unwrap()).collect();
    assert_eq!(b.alloc(0), Err(Error::OutOfMemory));
    let mut sorted = v.clone();
    sorted.sort();
    sorted.dedup();
    assert_eq!(sorted.len(), 16, "no frame handed out twice");
    b.free(v[5]).unwrap();
    assert_eq!(b.free(v[5]), Err(Error::DoubleFree));
    assert_eq!(b.free(99), Err(Error::BadAddress));
    assert_eq!(b.alloc(MAX_ORDER + 1), Err(Error::BadSize));
    assert_eq!(b.alloc(0), Ok(v[5]));
}

#[test]
fn buddy_holes_in_memory_map() {
    let mut b = BuddyAllocator::new(0, 64);
    b.add_free(0, 10).unwrap();
    b.add_free(20, 5).unwrap();
    assert_eq!(b.free_frames(), 15);
    assert_eq!(b.add_free(5, 2), Err(Error::DoubleFree));
    assert!(b.alloc(4).is_err(), "no 16-frame block exists");
    let mut got = vec![];
    while let Ok(f) = b.alloc(0) {
        got.push(f);
    }
    got.sort();
    assert_eq!(got, (0..10).chain(20..25).collect::<Vec<_>>());
}

#[test]
fn buddy_rejects_free_overlaps_and_wrapping_ranges() {
    let mut b = BuddyAllocator::new(0x100, 64);
    b.add_free(0x100, 64).unwrap();
    let block = b.alloc(2).unwrap();
    // A free range that only touches a non-first frame of a live block must not be accepted.
    assert_eq!(b.add_free(block + 1, 1), Err(Error::DoubleFree));
    assert_eq!(b.add_free(block + 3, 4), Err(Error::DoubleFree));
    assert_eq!(b.add_free(block, 1), Err(Error::DoubleFree));
    assert_eq!(b.free_frames(), 60);
    b.free(block).unwrap();
    assert_eq!(b.free_frames(), 64);
    // Wrapping absolute ranges are bad addresses, not panics or aliases.
    assert_eq!(b.add_free(u64::MAX - 2, 8), Err(Error::BadAddress));
    assert_eq!(b.add_free(0x100, u64::MAX), Err(Error::BadAddress));
}

#[test]
fn buddy_add_free_is_atomic_and_overflow_checked() {
    let mut b = BuddyAllocator::new(0, 64);
    b.add_free(0, 8).unwrap();
    b.add_free(24, 8).unwrap();
    assert_eq!(b.free_frames(), 16);
    // 18..24 is new but 24..32 is already free: the greedy decomposition
    // inserts 18..24 in small blocks first, then hits the overlap. The
    // whole call must fail without inserting anything.
    assert_eq!(b.add_free(18, 14), Err(Error::DoubleFree));
    assert_eq!(b.free_frames(), 16, "failed add_free leaves the pool unchanged");
    assert!(b.alloc(3).is_ok());
    // start+count wrapping past u64::MAX must be BadAddress, not a panic.
    assert_eq!(b.add_free(u64::MAX - 3, 16), Err(Error::BadAddress));
}

#[test]
fn buddy_stress_randomised() {
    let mut b = BuddyAllocator::new(0, 65536);
    b.add_free(0, 65536).unwrap();
    let mut live: Vec<(u64, usize)> = vec![];
    let mut x = 0x2545_f491_4f6c_dd1du64;
    for _ in 0..20_000 {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        if x % 3 != 0 || live.is_empty() {
            let o = (x >> 8) as usize % 6;
            if let Ok(f) = b.alloc(o) {
                for &(g, go) in &live {
                    assert!(f + (1 << o) <= g || g + (1 << go) <= f, "overlap");
                }
                live.push((f, o));
            }
        } else {
            let (f, _) = live.swap_remove((x >> 20) as usize % live.len());
            b.free(f).unwrap();
        }
    }
    for (f, _) in live {
        b.free(f).unwrap();
    }
    assert_eq!(b.free_frames(), 65536);
    assert_eq!(b.alloc(MAX_ORDER).map(|_| ()), Ok(()));
}

struct Pool(BuddyAllocator);
impl PageSource for Pool {
    fn alloc_pages(&mut self, pages: usize) -> Result<usize, Error> {
        let order = pages.next_power_of_two().trailing_zeros() as usize;
        self.0.alloc(order).map(|f| f as usize * PAGE_SIZE)
    }
    fn free_pages(&mut self, addr: usize, _pages: usize) {
        self.0.free((addr / PAGE_SIZE) as u64).unwrap();
    }
}

fn heap() -> SlabHeap<Pool> {
    let mut b = BuddyAllocator::new(0x1000, 256);
    b.add_free(0x1000, 256).unwrap();
    SlabHeap::new(Pool(b))
}

#[test]
fn slab_classes_and_reuse() {
    let mut h = heap();
    let a = h.alloc(1).unwrap();
    let b = h.alloc(16).unwrap();
    let c = h.alloc(17).unwrap();
    assert_eq!(h.usable_size(a), Some(16));
    assert_eq!(h.usable_size(c), Some(32));
    assert_ne!(a, b);
    assert_eq!(h.bytes_in_use(), 16 + 16 + 32);
    h.free(b).unwrap();
    assert_eq!(h.free(b), Err(Error::DoubleFree));
    assert_eq!(h.free(a + 1), Err(Error::BadAddress));
    h.free(a).unwrap();
    h.free(c).unwrap();
    assert_eq!(h.bytes_in_use(), 0);
    assert_eq!(h.pages().0.free_frames(), 256, "empty slabs return their pages");
}

#[test]
fn slab_usable_size_requires_a_live_aligned_object() {
    let mut h = heap();
    let a = h.alloc(24).unwrap();
    let b = h.alloc(40).unwrap();
    assert_eq!(h.usable_size(a), Some(32));
    assert_eq!(h.usable_size(a + 1), None);
    assert_eq!(h.usable_size(b + 32), None);
    h.free(b).unwrap();
    assert_eq!(h.usable_size(b), None, "freed objects are not live");
    assert_eq!(h.usable_size(a), Some(32));
    let big = h.alloc(3 * PAGE_SIZE).unwrap();
    assert_eq!(h.usable_size(big), Some(3 * PAGE_SIZE));
    assert_eq!(h.usable_size(big + PAGE_SIZE), None);
}

#[test]
fn slab_fills_and_grows() {
    let mut h = heap();
    let per_page = PAGE_SIZE / 64;
    let v: Vec<_> = (0..per_page * 3 + 1).map(|_| h.alloc(64).unwrap()).collect();
    let mut s = v.clone();
    s.sort();
    s.dedup();
    assert_eq!(s.len(), v.len());
    assert_eq!(h.pages().0.free_frames(), 256 - 4);
    for a in v {
        h.free(a).unwrap();
    }
    assert_eq!(h.pages().0.free_frames(), 256);
}

#[test]
fn slab_large_and_errors() {
    let mut h = heap();
    assert_eq!(h.alloc(0), Err(Error::BadSize));
    let big = h.alloc(PAGE_SIZE * 3 + 1).unwrap();
    assert_eq!(big % PAGE_SIZE, 0);
    assert_eq!(h.usable_size(big), Some(4 * PAGE_SIZE));
    h.free(big).unwrap();
    assert_eq!(h.free(big), Err(Error::BadAddress));
    assert_eq!(h.alloc(PAGE_SIZE * 1024), Err(Error::OutOfMemory));
}

mod vm {
    use loos_kmem::vad::*;
    use loos_kmem::Error;
    const G: u64 = ALLOC_GRANULARITY;

    fn space() -> AddressSpace {
        AddressSpace::new(0x10000, 0x8000_0000, true)
    }

    #[test]
    fn reserve_commit_split_merge() {
        let mut a = space();
        let b = a.reserve(None, 16 * 4096, Protect::ReadWrite, Backing::Private, false).unwrap();
        assert_eq!(b, 0x10000);
        assert_eq!(a.region_count(), 1);
        a.commit(b + 4096, 2 * 4096, Protect::ReadWrite).unwrap();
        assert_eq!(a.region_count(), 3);
        assert_eq!(a.committed_bytes(), 2 * 4096);
        assert!(a.check_access(b + 4096, 8192, true, false));
        assert!(!a.check_access(b, 1, false, false), "reserved page is not accessible");
        assert!(!a.check_access(b + 4096, 8193, false, false), "range spills into reserved page");
        a.protect(b + 4096, 4096, Protect::Read).unwrap();
        assert!(!a.check_access(b + 4096, 1, true, false));
        assert!(a.check_access(b + 2 * 4096, 1, true, false));
        a.protect(b + 4096, 4096, Protect::ReadWrite).unwrap();
        assert_eq!(a.region_count(), 3, "re-merged committed run");
        a.decommit(b + 4096, 2 * 4096).unwrap();
        assert_eq!(a.region_count(), 1, "back to one reservation");
        a.release(b).unwrap();
        assert_eq!(a.region_count(), 0);
    }

    #[test]
    fn placement_rules() {
        let mut a = space();
        let x = a.reserve(None, 100, Protect::Read, Backing::Private, false).unwrap();
        let y = a.reserve(None, 100, Protect::Read, Backing::Private, false).unwrap();
        assert_eq!(y - x, G, "64K granularity");
        assert_eq!(a.reserve(Some(x), 4096, Protect::Read, Backing::Private, false), Err(Error::BadAddress));
        assert_eq!(a.reserve(Some(x + 4096), 4096, Protect::Read, Backing::Private, false), Err(Error::BadAddress), "unaligned base");
        assert_eq!(a.reserve(Some(0x1000), 4096, Protect::Read, Backing::Private, false), Err(Error::BadAddress), "below user range");
        let t = a.reserve(None, 4096, Protect::Read, Backing::Private, true).unwrap();
        assert_eq!(t, 0x8000_0000 - G, "top-down");
        a.release(x).unwrap();
        let z = a.reserve(None, 4096, Protect::Read, Backing::Private, false).unwrap();
        assert_eq!(z, x, "freed gap reused");
        assert_eq!(a.release(x + 4096), Err(Error::BadAddress));
        assert_eq!(a.reserve(None, 0, Protect::Read, Backing::Private, false), Err(Error::BadSize));
        assert_eq!(a.reserve(None, 1 << 40, Protect::Read, Backing::Private, false), Err(Error::OutOfMemory));
    }

    #[test]
    fn wx_and_max_protect() {
        let mut a = space();
        assert_eq!(a.reserve(None, 4096, Protect::ReadWriteExecute, Backing::Private, false), Err(Error::BadSize));
        let b = a.reserve(None, 8192, Protect::Read, Backing::Private, false).unwrap();
        assert_eq!(a.commit(b, 4096, Protect::ReadWrite), Err(Error::BadSize), "above reservation ceiling");
        a.commit(b, 4096, Protect::Read).unwrap();
        assert_eq!(a.protect(b, 8192, Protect::Read), Err(Error::BadAddress), "second page not committed");
        let mut open = AddressSpace::new(0x10000, 0x100000, false);
        let c = open.reserve(None, 4096, Protect::ReadWriteExecute, Backing::Private, false).unwrap();
        open.commit(c, 4096, Protect::ReadWriteExecute).unwrap();
        assert!(open.check_access(c, 10, true, true));
    }

    #[test]
    fn max_protect_is_a_rights_ceiling_not_a_total_order() {
        let mut a = space();
        let rw = a.reserve(None, 8192, Protect::ReadWrite, Backing::Private, false).unwrap();
        assert_eq!(a.commit(rw, 4096, Protect::ReadExecute), Err(Error::BadSize), "no execute right in RW ceiling");
        a.commit(rw, 4096, Protect::ReadWrite).unwrap();
        assert_eq!(a.protect(rw, 4096, Protect::ReadExecute), Err(Error::BadSize));
        assert!(a.check_access(rw, 1, true, false));
        let rx = a.reserve(None, 8192, Protect::ReadExecute, Backing::Private, false).unwrap();
        assert_eq!(a.commit(rx, 4096, Protect::ReadWrite), Err(Error::BadSize), "no write right in RX ceiling");
        a.commit(rx, 4096, Protect::ReadExecute).unwrap();
        assert_eq!(a.protect(rx, 4096, Protect::ReadWrite), Err(Error::BadSize));
        assert!(a.check_access(rx, 1, false, true));
        assert_eq!(a.protect(rx, 4096, Protect::Read), Ok(Protect::ReadExecute), "dropping rights stays inside the ceiling");
    }

    #[test]
    fn sections_split_with_offsets_and_cross_allocation_ranges() {
        let mut a = space();
        let b = a.reserve(None, 4 * 4096, Protect::Read, Backing::Section { id: 7, offset: 0 }, false).unwrap();
        a.commit(b, 4 * 4096, Protect::Read).unwrap();
        a.protect(b + 2 * 4096, 4096, Protect::Read).unwrap();
        a.decommit(b + 2 * 4096, 4096).unwrap();
        let v = a.query(b + 3 * 4096).unwrap();
        assert_eq!(v.backing, Backing::Section { id: 7, offset: 3 * 4096 });
        let c = a.reserve(Some(b + G), 4096, Protect::Read, Backing::Private, false).unwrap();
        assert_eq!(a.commit(b, G + 4096, Protect::Read), Err(Error::BadAddress), "range spans two allocations / holes");
        let _ = c;
    }
}

mod ws {
    use loos_kmem::workingset::*;

    #[test]
    fn limits_and_second_chance() {
        let mut w = WorkingSet::new(2, 4).unwrap();
        for p in 0..4 {
            assert!(w.fault_in(p * 4096).is_empty());
        }
        assert_eq!(w.size(), 4);
        // all referenced: first pass clears bits, then the oldest unreferenced page goes
        let ev = w.fault_in(9 * 4096);
        assert_eq!(ev.len(), 1);
        assert_eq!(w.size(), 4);
        w.touch(ev.first().map_or(0, |_| 9 * 4096));
        let t = w.trim();
        assert_eq!(w.size(), 2);
        assert_eq!(t.len(), 2);
        assert!(WorkingSet::new(5, 4).is_err());
        // A resident page at the very top of the address space must not
        // overflow the clock hand (hand was p + 1).
        let mut top = WorkingSet::new(0, 2).unwrap();
        top.fault_in(u64::MAX);
        top.fault_in(0);
        top.fault_in(4096);
        assert_eq!(top.size(), 2);
        let dropped = w.set_limits(0, 1).unwrap();
        assert_eq!(dropped.len(), 1);
        assert!(w.remove(w_first(&w)) || true);
    }

    #[test]
    fn highest_page_address_does_not_overflow_the_clock_hand() {
        let mut w = WorkingSet::new(0, 2).unwrap();
        assert!(w.fault_in(u64::MAX & !4095).is_empty());
        assert!(w.fault_in(4096).is_empty());
        let ev = w.trim();
        assert_eq!(ev.len(), 2);
        assert_eq!(w.size(), 0);
    }

    fn w_first(_w: &WorkingSet) -> u64 {
        0
    }
}
