//! What the program runtimes share on top of the kernel's ring 3 ([`kernel::user`]).
#![no_std]

use kernel::user::{free_pml4, map_page, new_pml4};
use loos_lin::mem::UserMem;

/// Page tables that map every page of `mem` as user memory, and the kernel's half. 0 when out of memory.
pub fn build_pml4(mem: &UserMem) -> u64 {
    let pml4 = new_pml4();
    if pml4.is_null() {
        return 0;
    }
    let mut ok = true;
    mem.for_each_page(|va, pa, prot| ok &= map_page(pml4, va, pa, prot));
    if !ok {
        free_pml4(pml4 as u64);
        return 0;
    }
    pml4 as u64
}
