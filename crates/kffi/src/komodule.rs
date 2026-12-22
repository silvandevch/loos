//! In-kernel `.ko` loading: the boot kernel hands a Linux module image
//! (a boot module named by `loos.ko=<module>`) to the `loos-kmod` loader,
//! which maps it with `kalloc`, resolves kernel symbols against the
//! Linux host, tightens section protections with `vm_protect`, and calls
//! `init_module`. Downloaded `.ko` drivers use the same registry through
//! `crates/kffi/src/drivers.rs`.
use crate::kdrivers;

/// Load a `.ko` image and call its `init_module`. Returns the init status
/// (0 = success), or -1 when the image is invalid.
///
/// # Safety
/// `bytes` must point at `len` readable bytes (a boot module).
#[no_mangle]
pub unsafe extern "C" fn loos_ko_load(bytes: *const u8, len: usize) -> i32 {
    if bytes.is_null() || len == 0 {
        return -1;
    }
    // SAFETY: per contract.
    let slice = unsafe { core::slice::from_raw_parts(bytes, len) };
    match kdrivers::load_ko_module("boot-ko", "boot", slice, None, None) {
        Ok(status) => status,
        Err(_) => -1,
    }
}

/// Self-test for the loaded misc driver: opens `loos_test` and checks the
/// echo IOCTL turns "AB" into "BC". Returns 0 on success, -1 otherwise.
#[no_mangle]
pub extern "C" fn loos_ko_echo_test() -> i32 {
    kdrivers::ko_echo_test()
}

/// 1 when a `.ko` module is currently loaded in-kernel.
#[no_mangle]
pub extern "C" fn loos_ko_loaded() -> i32 {
    i32::from(kdrivers::ko_count() > 0)
}
