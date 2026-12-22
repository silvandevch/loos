#![allow(missing_docs)]
use loos_lin::errno::*;
use loos_lin::mem::*;
use std::cell::RefCell;
use std::rc::Rc;

#[test]
fn mmap_gaps_are_reused_top_down() {
    let mut m = UserMem::new();
    let a = m.map_anywhere(3 * PAGE, PROT_READ | PROT_WRITE, &[], "a").unwrap();
    let b = m.map_anywhere(2 * PAGE, PROT_READ | PROT_WRITE, &[], "b").unwrap();
    assert_eq!(a, MMAP_TOP - 3 * PAGE);
    assert_eq!(b, a - 2 * PAGE);
    m.unmap(b, 2 * PAGE).unwrap();
    let c = m.map_anywhere(2 * PAGE, PROT_READ | PROT_WRITE, &[], "c").unwrap();
    assert_eq!(c, b, "the freed gap is reused instead of moving the mmap area down");
    let d = m.map_anywhere(3 * PAGE, PROT_READ | PROT_WRITE, &[], "d").unwrap();
    assert_eq!(d, c - 3 * PAGE, "a larger mapping still goes below the occupied gap");
}

#[test]
fn forbid_write_blocks_mprotect_and_splits_cleanly() {
    let mut m = UserMem::new();
    let base = 0x10_0000;
    m.map_fixed(base, 2 * PAGE, PROT_READ | PROT_WRITE, &[], "ro").unwrap();
    m.forbid_write(base, PAGE);
    assert!(!m.may_write(base));
    assert!(m.may_write(base + PAGE));
    assert_eq!(m.prot_at(base), Some(PROT_READ));
    assert_eq!(m.prot_at(base + PAGE), Some(PROT_READ | PROT_WRITE));
    assert_eq!(m.protect(base, PAGE, PROT_READ | PROT_WRITE), Err(EACCES));
    assert_eq!(m.protect(base, 2 * PAGE, PROT_READ | PROT_WRITE), Err(EACCES));
    assert_eq!(m.protect(base + PAGE, PAGE, PROT_READ), Ok(()), "the writable half can still be protected");
    assert_eq!(m.protect(base, PAGE, PROT_READ), Ok(()));
}

#[test]
fn mapping_buffers_rejects_wrapping_file_offsets_without_side_effects() {
    let buf: SharedBuf = Rc::new(RefCell::new(PageBuf::zeroed(PAGE as u64)));
    let mut m = UserMem::new();
    assert!(m.map_shared_buf(None, PAGE, PROT_READ, buf.clone(), usize::MAX - 16, "wrap").is_err());
    assert_eq!(m.regions().count(), 0);
    assert!(m.map_shared_buf(None, u64::MAX, PROT_READ, buf.clone(), 0, "huge").is_err());
    assert_eq!(m.regions().count(), 0);
    let ok = m.map_shared_buf(None, PAGE, PROT_READ, buf, 0, "ok").unwrap();
    assert!(m.read_vec(ok, 8).is_ok());
}
