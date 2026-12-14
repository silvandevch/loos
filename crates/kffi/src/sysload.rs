//! In-kernel `.sys` loading: the boot kernel hands a driver image (a boot
//! module named by `loos.sys=<module>`) to the `loos-syshost` loader, which
//! maps it with `kalloc`, binds its NT imports to the host, sets per-section
//! protections (`vm_protect`: text RX, data RW-), and calls `DriverEntry`.
//! See `crates/loos-syshost` for the host model and its test rig.
use alloc::boxed::Box;
use core::cell::UnsafeCell;
use loos_syshost::load::load_and_start;
use loos_syshost::{LoadedSys, NtHost};

struct Slot(UnsafeCell<Option<(Box<NtHost>, LoadedSys)>>);

// SAFETY: only touched from the BSP (boot path, then the desktop loop).
unsafe impl Sync for Slot {}
static SLOT: Slot = Slot(UnsafeCell::new(None));

fn slot() -> Option<&'static mut (Box<NtHost>, LoadedSys)> {
    // SAFETY: see the Sync impl.
    unsafe { (*SLOT.0.get()).as_mut() }
}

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
    // Refuse images whose LoOS signature is present but does not verify.
    if let Ok(img) = loos_syshost::pe::parse(slice) {
        if let Some(sig) = &img.signature {
            if sig.loos_format && !sig.verified {
                return -1;
            }
        }
    }
    let mut host = Box::new(NtHost::new());
    match load_and_start(&mut host, slice) {
        Ok((loaded, status)) => {
            // SAFETY: BSP-only slot.
            unsafe {
                *SLOT.0.get() = Some((host, loaded));
            }
            status as i32
        }
        Err(_) => -1,
    }
}

/// Self-test for the loaded class driver: sends the echo IOCTL
/// (`\DosDevices\LoosEcho`, 0x222000) and checks the bytes came back
/// incremented. Returns 0 on success, -1 otherwise. Used by the
/// `loos.systest` boot test; harmless when nothing is loaded.
#[no_mangle]
pub extern "C" fn loos_sys_echo_test() -> i32 {
    let Some((host, _)) = slot() else { return -1 };
    let mut out = [0u8; 4];
    let (status, n) = host.device_control("\\DosDevices\\LoosEcho", 0x222000, b"AB", &mut out);
    if status == 0 && n == 2 && &out[..2] == b"BC" { 0 } else { -1 }
}

/// 1 when a `.sys` driver is currently loaded in-kernel.
#[no_mangle]
pub extern "C" fn loos_sys_loaded() -> i32 {
    if slot().is_some() { 1 } else { 0 }
}
