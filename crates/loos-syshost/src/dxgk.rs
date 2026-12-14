//! DXGK (WDDM) host subset: register a display miniport's callbacks, run
//! its add/start lifecycle, and present frames into host scanout memory.
//!
//! Real WDDM is a hundred-plus callbacks with versioned `DXGKARG_*`
//! structures; this host implements the display-basic subset a miniport
//! needs to light a screen (the same subset `DxgkInitializeDisplayBasicDriver`
//! exists for), with the layout documented here:
//!
//! * Callbacks struct: `+0x08 AddDevice`, `+0x10 StartDevice`, `+0x18 StopDevice`,
//!   `+0x20 RemoveDevice`, `+0x28 PresentDisplayOnly`, `+0x30 InterruptRoutine`.
//! * `AddDevice(*adapter_ctx_out, device_ctx)`, `StartDevice(ctx, caps)`.
//! * `PresentDisplayOnly(ctx, present)` where `present` is
//!   `{ source: *const u8, width: u32, height: u32, pitch: u32 }`.
//! * `DxgkGetScanoutBuffer(ctx, *mut *mut u8)` hands the guest the host
//!   scanout pointer to write (in lieu of MMIO aperture writes, which need
//!   the `MmMapIoSpace` host surface — reported missing by the assessment).
//!   When the present pitch equals the scanout pitch, a guest may copy the
//!   whole frame (`pitch*height`) in one go; otherwise it copies per row.

use alloc::string::ToString;
use alloc::vec::Vec;
use crate::load;
use crate::nt::{self, NtHost, STATUS_NOT_IMPLEMENTED, STATUS_SUCCESS};
use core::ffi::c_void;
use core::ptr;

/// Guest DXGK callbacks (subset), as registered.
#[derive(Debug, Clone, Copy, Default)]
pub struct DxgkChars {
    pub add_device: u64,
    pub start_device: u64,
    pub stop_device: u64,
    pub remove_device: u64,
    pub present_display_only: u64,
    pub interrupt_routine: u64,
}

/// Host-side DXGK state for one adapter.
#[derive(Debug, Default)]
pub struct DxgkState {
    pub chars: Option<DxgkChars>,
    pub adapter_ctx: u64,
    pub scanout: Vec<u8>,
    pub scanout_w: u32,
    pub scanout_h: u32,
    pub scanout_pitch: u32,
    pub presents: u32,
}

/// `DXGK_PRESENT` subset handed to `PresentDisplayOnly`.
#[repr(C)]
pub struct Present {
    pub source: *const u8,
    pub width: u32,
    pub height: u32,
    pub pitch: u32,
    _pad: u32,
}

fn read_fn(chars: *const u8, off: usize) -> u64 {
    // SAFETY: guest callbacks struct per contract.
    unsafe { ptr::read_unaligned(chars.add(off) as *const u64) }
}

extern "C" fn dxgk_initialize_display_basic_driver(_driver: *mut c_void, chars: *const u8) -> u32 {
    let Some(r) = nt::with_host(|h| {
        if chars.is_null() {
            return nt::STATUS_INVALID_PARAMETER;
        }
        h.dxgk.chars = Some(DxgkChars {
            add_device: read_fn(chars, 0x08),
            start_device: read_fn(chars, 0x10),
            stop_device: read_fn(chars, 0x18),
            remove_device: read_fn(chars, 0x20),
            present_display_only: read_fn(chars, 0x28),
            interrupt_routine: read_fn(chars, 0x30),
        });
        h.log.push("DXGK: display miniport registered".to_string());
        STATUS_SUCCESS
    }) else {
        return STATUS_NOT_IMPLEMENTED;
    };
    r
}

extern "C" fn dxgk_get_scanout_buffer(_ctx: u64, out: *mut *mut u8) -> u32 {
    let Some(r) = nt::with_host(|h| {
        if out.is_null() {
            return nt::STATUS_INVALID_PARAMETER;
        }
        if h.dxgk.scanout.is_empty() {
            h.dxgk.scanout = alloc::vec![0u8; 1920 * 1080 * 4];
            h.dxgk.scanout_w = 1920;
            h.dxgk.scanout_h = 1080;
            h.dxgk.scanout_pitch = 1920 * 4;
        }
        // SAFETY: guest provides a writable out pointer.
        unsafe { *out = h.dxgk.scanout.as_mut_ptr() };
        STATUS_SUCCESS
    }) else {
        return STATUS_NOT_IMPLEMENTED;
    };
    r
}

/// Resolve a `dxgkrnl.sys` import name to a host function address.
pub fn resolve(name: Option<&str>) -> Option<usize> {
    Some(match name? {
        "DxgkInitializeDisplayBasicDriver" => dxgk_initialize_display_basic_driver as *const () as usize,
        "DxgkGetScanoutBuffer" => dxgk_get_scanout_buffer as *const () as usize,
        _ => return None,
    })
}

impl NtHost {
    /// Size the host scanout surface (call before presenting).
    pub fn dxgk_alloc_scanout(&mut self, w: u32, h: u32, pitch: u32) {
        self.dxgk.scanout = alloc::vec![0u8; (pitch as usize) * (h as usize)];
        self.dxgk.scanout_w = w;
        self.dxgk.scanout_h = h;
        self.dxgk.scanout_pitch = pitch;
    }

    /// Current scanout bytes (pitch * height).
    pub fn dxgk_scanout(&self) -> &[u8] {
        &self.dxgk.scanout
    }

    /// Run the guest's `AddDevice` + `StartDevice` lifecycle.
    pub fn dxgk_start_adapter(&mut self) -> Result<(), u32> {
        let Some(chars) = self.dxgk.chars else {
            self.log.push("DXGK: start requested but no miniport registered".to_string());
            return Err(nt::STATUS_INVALID_DEVICE_REQUEST);
        };
        if chars.add_device == 0 {
            return Err(nt::STATUS_INVALID_DEVICE_REQUEST);
        }
        let mut ctx_out: u64 = 0;
        let prev = nt::set_current(self);
        let status = load::call_guest2(chars.add_device, &mut ctx_out as *mut u64 as u64, 0);
        nt::set_current(prev);
        if status != 0 {
            return Err(status);
        }
        self.dxgk.adapter_ctx = ctx_out;
        if chars.start_device != 0 {
            let prev = nt::set_current(self);
            let status = load::call_guest2(chars.start_device, ctx_out, 0);
            nt::set_current(prev);
            if status != 0 {
                return Err(status);
            }
        }
        self.log.push("DXGK: adapter started".to_string());
        Ok(())
    }

    /// Present one frame: the guest copies `source` (pitch-strided rows)
    /// into the host scanout through `DxgkGetScanoutBuffer`.
    pub fn dxgk_present(&mut self, source: &[u8], w: u32, h: u32, pitch: u32) -> Result<(), u32> {
        let Some(chars) = self.dxgk.chars else { return Err(nt::STATUS_INVALID_DEVICE_REQUEST) };
        if chars.present_display_only == 0 {
            return Err(nt::STATUS_INVALID_DEVICE_REQUEST);
        }
        if self.dxgk.scanout.is_empty() {
            self.dxgk_alloc_scanout(w, h, pitch);
        }
        let present = Present { source: source.as_ptr(), width: w, height: h, pitch, _pad: 0 };
        let prev = nt::set_current(self);
        let status = load::call_guest2(chars.present_display_only, self.dxgk.adapter_ctx, &present as *const Present as u64);
        nt::set_current(prev);
        if status != 0 {
            return Err(status);
        }
        self.dxgk.presents += 1;
        Ok(())
    }
}
