//! Block-device validation and dispatch (was `src/io/block.c`): capacity and
//! power-of-two sector alignment checks over C device callbacks.

use std::ffi::c_void;

const OK: i32 = 0;
const EINVAL: i32 = -1;
const EIO: i32 = -2;
const EALIGN: i32 = -3;
const EBOUNDS: i32 = -4;

type ReadFn = unsafe extern "C" fn(*mut c_void, u64, *mut c_void, usize) -> i32;
type WriteFn = unsafe extern "C" fn(*mut c_void, u64, *const c_void, usize) -> i32;
type FlushFn = unsafe extern "C" fn(*mut c_void) -> i32;

#[repr(C)]
pub struct LoosBlockDevice {
    capacity: u64,
    sector_size: u32,
    opaque: *mut c_void,
    read: Option<ReadFn>,
    write: Option<WriteFn>,
    flush: Option<FlushFn>,
}

fn power_of_two(v: u32) -> bool {
    v != 0 && (v & (v - 1)) == 0
}

unsafe fn validate(device: *const LoosBlockDevice, offset: u64, length: usize, write: bool) -> i32 {
    // SAFETY: caller contract; device may be null.
    let Some(d) = (unsafe { device.as_ref() }) else { return EINVAL };
    if !power_of_two(d.sector_size) || d.sector_size < 512 || d.read.is_none() || (write && d.write.is_none()) {
        return EINVAL;
    }
    let sector = d.sector_size as u64;
    if offset % sector != 0 || (length != 0 && (length as u64) % sector != 0) {
        return EALIGN;
    }
    if offset > d.capacity || (length as u64) > d.capacity - offset {
        return EBOUNDS;
    }
    OK
}

#[no_mangle]
pub unsafe extern "C" fn loos_block_validate(device: *const LoosBlockDevice, offset: u64, length: usize, write: bool) -> i32 {
    // SAFETY: see crate contract.
    unsafe { validate(device, offset, length, write) }
}

#[no_mangle]
pub unsafe extern "C" fn loos_block_read(device: *const LoosBlockDevice, offset: u64, buffer: *mut c_void, length: usize) -> i32 {
    if length != 0 && buffer.is_null() {
        return EINVAL;
    }
    // SAFETY: device checked by validate.
    unsafe {
        let st = validate(device, offset, length, false);
        if st != OK {
            return st;
        }
        let Some(d) = device.as_ref() else { return EINVAL };
        let Some(read) = d.read else { return EINVAL };
        if read(d.opaque, offset, buffer, length) == 0 { OK } else { EIO }
    }
}

#[no_mangle]
pub unsafe extern "C" fn loos_block_write(device: *const LoosBlockDevice, offset: u64, buffer: *const c_void, length: usize) -> i32 {
    if length != 0 && buffer.is_null() {
        return EINVAL;
    }
    // SAFETY: device checked by validate.
    unsafe {
        let st = validate(device, offset, length, true);
        if st != OK {
            return st;
        }
        let Some(d) = device.as_ref() else { return EINVAL };
        let Some(write) = d.write else { return EINVAL };
        if write(d.opaque, offset, buffer, length) == 0 { OK } else { EIO }
    }
}

#[no_mangle]
pub unsafe extern "C" fn loos_block_flush(device: *const LoosBlockDevice) -> i32 {
    // SAFETY: caller contract.
    unsafe {
        let Some(d) = device.as_ref() else { return EINVAL };
        let Some(flush) = d.flush else { return EINVAL };
        if flush(d.opaque) == 0 { OK } else { EIO }
    }
}
