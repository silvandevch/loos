//! In-kernel `.sys` loading: the boot kernel hands a driver image (a boot
//! module named by `loos.sys=<module>`) to the `loos-syshost` loader, which
//! maps it with `kalloc`, binds its NT imports to the host, sets per-section
//! protections (`vm_protect`: text RX, data RW-), and calls `DriverEntry`.
//! Downloaded `.sys` drivers use the same registry through
//! `crates/kffi/src/drivers.rs`.
use crate::kdrivers;

/// Load a `.sys` image and call its `DriverEntry`. Returns the entry
/// NTSTATUS bit pattern (0 = success), or -1 when the image is invalid.
///
/// # Safety
/// `bytes` must point at `len` readable bytes (a boot module).
#[no_mangle]
pub unsafe extern "C" fn loos_sys_load(bytes: *const u8, len: usize) -> i32 {
    if bytes.is_null() || len == 0 {
        return -1;
    }
    // SAFETY: per contract.
    let slice = unsafe { core::slice::from_raw_parts(bytes, len) };
    match kdrivers::load_sys_module("boot-sys", "boot", slice, None, None) {
        Ok(status) => status,
        Err(_) => -1,
    }
}

/// Self-test for the loaded class driver: sends the echo IOCTL
/// (`\DosDevices\LoosEcho`, 0x222000) and checks the bytes came back
/// incremented. Returns 0 on success, -1 otherwise. Used by the
/// `loos.systest` boot test; harmless when nothing is loaded.
#[no_mangle]
pub extern "C" fn loos_sys_echo_test() -> i32 {
    kdrivers::sys_echo_test()
}

/// 1 when a `.sys` driver is currently loaded in-kernel.
#[no_mangle]
pub extern "C" fn loos_sys_loaded() -> i32 {
    i32::from(kdrivers::sys_count() > 0)
}
