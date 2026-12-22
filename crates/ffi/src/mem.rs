//! Host-testable section/view/COW memory model (was `src/kernel/mm.c`).

use std::ffi::c_void;

const VIEW_ALIGNMENT: u64 = 65536;
const PAGE_SIZE: u64 = 4096;

const OK: i32 = 0;
const EINVAL: i32 = -1;
const ENOMEM: i32 = -2;
const EFAULT: i32 = -3;
const EACCES: i32 = -6;

const READ: u32 = 1;
const WRITE: u32 = 2;
const EXECUTE: u32 = 4;

extern "C" {
    fn calloc(nmemb: usize, size: usize) -> *mut c_void;
    fn malloc(size: usize) -> *mut c_void;
    fn free(ptr: *mut c_void);
}

type ReadPageFn = unsafe extern "C" fn(*mut c_void, u64, *mut u8) -> i32;

#[repr(C)]
pub struct LoosMmPage {
    virtual_address: u64,
    physical_page: *mut u8,
    protection: u32,
    present: bool,
    copy_on_write: bool,
    references: *mut u32,
}

#[repr(C)]
pub struct LoosMmSection {
    size: u64,
    protection: u32,
    file_backed: bool,
    opaque: *mut c_void,
    read_page: Option<ReadPageFn>,
}

#[repr(C)]
pub struct LoosMmView {
    section: *mut LoosMmSection,
    base: u64,
    size: u64,
    pages: *mut LoosMmPage,
    page_count: usize,
}

fn align_up(value: u64, alignment: u64) -> u64 {
    if value > u64::MAX - (alignment - 1) {
        return 0;
    }
    (value + alignment - 1) & !(alignment - 1)
}

#[no_mangle]
pub unsafe extern "C" fn loos_mm_section_init(
    section: *mut LoosMmSection,
    size: u64,
    protection: u32,
    file_backed: bool,
    read_page: Option<ReadPageFn>,
    opaque: *mut c_void,
) -> i32 {
    // SAFETY: caller contract.
    unsafe {
        let Some(s) = section.as_mut() else { return EINVAL };
        if size == 0
            || (protection & !7) != 0
            || (protection & (WRITE | EXECUTE)) == (WRITE | EXECUTE)
            || (file_backed && read_page.is_none())
        {
            return EINVAL;
        }
        s.size = size;
        s.protection = protection;
        s.file_backed = file_backed;
        s.read_page = read_page;
        s.opaque = opaque;
        OK
    }
}

#[no_mangle]
pub unsafe extern "C" fn loos_mm_map_view(
    view: *mut LoosMmView,
    section: *mut LoosMmSection,
    requested_base: u64,
    size: u64,
    protection: u32,
    page_storage: *mut c_void,
    page_storage_size: usize,
) -> i32 {
    // SAFETY: caller contract.
    unsafe {
        let (Some(v), Some(s)) = (view.as_mut(), section.as_ref()) else { return EINVAL };
        if size == 0
            || (protection & !s.protection) != 0
            || (protection & (WRITE | EXECUTE)) == (WRITE | EXECUTE)
            || requested_base % VIEW_ALIGNMENT != 0
        {
            return EINVAL;
        }
        let view_size = align_up(size, PAGE_SIZE);
        if view_size == 0 || view_size < size || view_size > s.size || requested_base > u64::MAX - view_size {
            return EINVAL;
        }
        let pages_u64 = view_size / PAGE_SIZE;
        let Ok(pages) = usize::try_from(pages_u64) else { return ENOMEM };
        let page_bytes = match pages.checked_mul(std::mem::size_of::<LoosMmPage>()) {
            Some(n) => n,
            None => return ENOMEM,
        };
        if page_storage.is_null() || page_storage_size < page_bytes {
            return ENOMEM;
        }
        std::ptr::write_bytes(v as *mut LoosMmView as *mut u8, 0, std::mem::size_of::<LoosMmView>());
        v.section = section;
        v.base = requested_base;
        v.size = view_size;
        v.pages = page_storage as *mut LoosMmPage;
        v.page_count = pages;
        for i in 0..pages {
            let p = v.pages.add(i);
            (*p).virtual_address = requested_base.wrapping_add((i as u64) * PAGE_SIZE);
            (*p).physical_page = std::ptr::null_mut();
            (*p).protection = protection;
            (*p).present = false;
            (*p).copy_on_write = false;
            (*p).references = std::ptr::null_mut();
        }
        OK
    }
}

#[no_mangle]
pub unsafe extern "C" fn loos_mm_unmap_view(view: *mut LoosMmView) {
    // SAFETY: caller contract.
    unsafe {
        let Some(v) = view.as_mut() else { return };
        if !v.pages.is_null() {
            for i in 0..v.page_count {
                let p = &mut *v.pages.add(i);
                if !p.references.is_null() {
                    *p.references -= 1;
                    if *p.references == 0 {
                        free(p.physical_page as *mut c_void);
                        free(p.references as *mut c_void);
                    }
                }
                p.physical_page = std::ptr::null_mut();
                p.present = false;
            }
        }
        std::ptr::write_bytes(view as *mut LoosMmView as *mut u8, 0, std::mem::size_of::<LoosMmView>());
    }
}

#[no_mangle]
pub unsafe extern "C" fn loos_mm_fault(view: *mut LoosMmView, address: u64, write: bool, page_out: *mut *mut u8) -> i32 {
    // SAFETY: caller contract.
    unsafe {
        let Some(v) = view.as_mut() else { return EFAULT };
        if page_out.is_null() || v.pages.is_null() || v.section.is_null() || address < v.base || address - v.base >= v.size {
            return EFAULT;
        }
        let index = ((address - v.base) / PAGE_SIZE) as usize;
        let page = &mut *v.pages.add(index);
        if write && (page.protection & WRITE) == 0 && !page.copy_on_write {
            return EACCES;
        }
        if !write && (page.protection & READ) == 0 {
            return EACCES;
        }
        if !page.present {
            let buf = calloc(1, PAGE_SIZE as usize) as *mut u8;
            if buf.is_null() {
                return ENOMEM;
            }
            let section = &*v.section;
            if section.file_backed {
                let Some(read_page) = section.read_page else {
                    free(buf as *mut c_void);
                    return EFAULT;
                };
                if read_page(section.opaque, (index as u64) * PAGE_SIZE, buf) != 0 {
                    free(buf as *mut c_void);
                    return EFAULT;
                }
            }
            page.physical_page = buf;
            page.present = true;
            let refs = malloc(std::mem::size_of::<u32>()) as *mut u32;
            if refs.is_null() {
                free(buf as *mut c_void);
                page.physical_page = std::ptr::null_mut();
                page.present = false;
                return ENOMEM;
            }
            *refs = 1;
            page.references = refs;
        } else if write && page.copy_on_write {
            let copy = malloc(PAGE_SIZE as usize) as *mut u8;
            if copy.is_null() {
                return ENOMEM;
            }
            std::ptr::copy_nonoverlapping(page.physical_page, copy, PAGE_SIZE as usize);
            let new_refs = malloc(std::mem::size_of::<u32>()) as *mut u32;
            if new_refs.is_null() {
                free(copy as *mut c_void);
                return ENOMEM;
            }
            *new_refs = 1;
            if !page.references.is_null() {
                *page.references -= 1;
                if *page.references == 0 {
                    free(page.physical_page as *mut c_void);
                    free(page.references as *mut c_void);
                }
            }
            page.physical_page = copy;
            page.copy_on_write = false;
            page.protection |= WRITE;
            page.references = new_refs;
        }
        *page_out = page.physical_page;
        OK
    }
}

#[no_mangle]
pub unsafe extern "C" fn loos_mm_clone_cow(
    child: *mut LoosMmView,
    parent: *mut LoosMmView,
    page_storage: *mut c_void,
    page_storage_size: usize,
) -> i32 {
    // SAFETY: caller contract.
    unsafe {
        let (Some(c), Some(p)) = (child.as_mut(), parent.as_mut()) else { return EINVAL };
        if p.section.is_null() || p.pages.is_null() || p.page_count == 0 {
            return EINVAL;
        }
        let first_prot = (*p.pages).protection;
        let st = loos_mm_map_view(child, p.section, p.base, p.size, first_prot, page_storage, page_storage_size);
        if st != OK {
            return st;
        }
        let _ = c;
        for i in 0..p.page_count {
            let pp = &mut *p.pages.add(i);
            let cp = &mut *child.as_mut().unwrap().pages.add(i);
            // COW is only for pages the parent may write: either it still has
            // WRITE, or a previous clone stripped WRITE and left copy_on_write
            // set (the writable intent). Read-only pages stay shared read-only.
            let writable_intent = (pp.protection & WRITE) != 0 || pp.copy_on_write;
            cp.physical_page = pp.physical_page;
            cp.protection = pp.protection;
            cp.present = pp.present;
            cp.copy_on_write = pp.present && writable_intent;
            if cp.present {
                if pp.references.is_null() {
                    loos_mm_unmap_view(child);
                    return EFAULT;
                }
                *pp.references += 1;
                cp.references = pp.references;
                if writable_intent {
                    cp.protection &= !WRITE;
                    pp.copy_on_write = true;
                    pp.protection &= !WRITE;
                }
            }
        }
        OK
    }
}
