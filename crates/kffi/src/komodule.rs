//! In-kernel `.ko` loading: the boot kernel hands a Linux module image
//! (a boot module named by `loos.ko=<module>`) to the `loos-kmod` loader,
//! which maps it with `kalloc`, resolves kernel symbols against the
//! Linux host, tightens section protections with `vm_protect`, and calls
//! `init_module`. See `crates/loos-kmod`.
use alloc::boxed::Box;
use core::cell::UnsafeCell;
use loos_kmod::host::LinuxHost;
use loos_kmod::load::load_and_init;
use loos_kmod::LoadedKo;

struct Slot(UnsafeCell<Option<(Box<LinuxHost>, LoadedKo)>>);

// SAFETY: only touched from the BSP (boot path, then the desktop loop).
unsafe impl Sync for Slot {}
static SLOT: Slot = Slot(UnsafeCell::new(None));

fn slot() -> Option<&'static mut (Box<LinuxHost>, LoadedKo)> {
    // SAFETY: see the Sync impl.
    unsafe { (*SLOT.0.get()).as_mut() }
}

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
    if !loos_kmod::load::loos_signature_ok(slice) {
        return -1; // LoOS signature present but invalid: refuse to load
    }
    let mut host = Box::new(LinuxHost::new());
    match load_and_init(&mut host, slice) {
        Ok((loaded, status)) => {
            // SAFETY: BSP-only slot.
            unsafe {
                *SLOT.0.get() = Some((host, loaded));
            }
            status
        }
        Err(_) => -1,
    }
}

/// Self-test for the loaded misc driver: opens `loos_test` and checks the
/// echo IOCTL turns "AB" into "BC". Returns 0 on success, -1 otherwise.
#[no_mangle]
pub extern "C" fn loos_ko_echo_test() -> i32 {
    let Some((host, _)) = slot() else { return -1 };
    let Ok(idx) = host.chr_open("loos_test") else { return -1 };
    let mut buf = *b"AB";
    let rc = host.chr_ioctl(idx, 0x222000, buf.as_mut_ptr() as u64);
    if rc == 2 && &buf == b"BC" { 0 } else { -1 }
}

/// 1 when a `.ko` module is currently loaded in-kernel.
#[no_mangle]
pub extern "C" fn loos_ko_loaded() -> i32 {
    if slot().is_some() { 1 } else { 0 }
}
