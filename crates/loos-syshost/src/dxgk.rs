//! DXGK (WDDM) host: three registration models, all by their real layouts.
//!
//! * **Legacy basic subset** (`DxgkInitializeDisplayBasicDriver`): the
//!   original harness model — callbacks at `+0x08..+0x30` in a small struct,
//!   `AddDevice(*ctx_out, device_ctx)`, `StartDevice(ctx, caps)`,
//!   `PresentDisplayOnly(ctx, {source,width,height,pitch})`, and
//!   `DxgkGetScanoutBuffer` handing out host scanout memory. Kept working
//!   for the synthetic guest written against it.
//! * **Display-only miniport (KMDDOD)** and **full WDDM miniport**: the
//!   real `DRIVER_INITIALIZATION_DATA` / `KMDDOD_INITIALIZATION_DATA`
//!   tables (dispmprt.h): `Version@0`, then `AddDevice@8`, `StartDevice@16`,
//!   `StopDevice@24`, `RemoveDevice@32`, `DispatchIoRequest@40`,
//!   `InterruptRoutine@48`, `DpcRoutine@56`, `QueryChildRelations@64`,
//!   `QueryChildStatus@72`, `QueryDeviceDescriptor@80`, `SetPowerState@88`,
//!   `NotifyAcpiEvent@96`, `ResetDevice@104`, `Unload@112`,
//!   `QueryInterface@120`, `ControlEtwLogging@128`, `QueryAdapterInfo@136`;
//!   KMDDOD continues `SetPalette@144` … `PresentDisplayOnly@256`.
//!   `DxgkDdiAddDevice(PDO, &ctx)`,
//!   `DxgkDdiStartDevice(ctx, DXGK_START_INFO, DXGKRNL_INTERFACE, &sources, &children)`,
//!   `DxgkDdiPresentDisplayOnly(ctx, DXGKARG_PRESENT_DISPLAYONLY)` with the
//!   real arg layout (`VidPnSourceId@0`, `pSource@8`, `BytesPerPixel@16`,
//!   `Pitch@20`, `Flags@24`, `NumMoves@28`, `pMoves@32`, `NumDirtyRects@40`,
//!   `pDirtyRect@48`, `pfnProgress@56`). The other hundred-plus DDIs
//!   (render, allocations, paging) are not driven by this host.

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

/// Which registration model the loaded miniport used.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DxgkModel {
    #[default]
    None,
    /// Legacy harness subset (`DxgkInitializeDisplayBasicDriver`).
    Basic,
    /// Display-only miniport (`DxgkInitializeDisplayOnlyDriver`).
    Dod,
    /// Full WDDM miniport (`DxgkInitialize`).
    Full,
}

/// Real `DRIVER_INITIALIZATION_DATA` / `KMDDOD_INITIALIZATION_DATA` head
/// callbacks (offsets above); `present_display_only` is KMDDOD-only.
#[derive(Debug, Clone, Copy, Default)]
pub struct DxgkFullChars {
    pub add_device: u64,
    pub start_device: u64,
    pub stop_device: u64,
    pub remove_device: u64,
    pub dispatch_io_request: u64,
    pub interrupt_routine: u64,
    pub dpc_routine: u64,
    pub query_child_relations: u64,
    pub query_child_status: u64,
    pub query_device_descriptor: u64,
    pub set_power_state: u64,
    pub notify_acpi_event: u64,
    pub reset_device: u64,
    pub unload: u64,
    pub query_interface: u64,
    pub control_etw_logging: u64,
    pub query_adapter_info: u64,
    pub create_device: u64,
    pub create_allocation: u64,
    pub destroy_allocation: u64,
    /// Captured for registration fidelity; the render `Present` path is
    /// not driven by this host (display-only present is the KMDDOD route).
    pub present: u64,
    pub create_context: u64,
    pub destroy_context: u64,
    pub render: u64,
    pub present_display_only: u64,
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
    /// Registration model in use (None until DriverEntry registers).
    pub model: DxgkModel,
    /// Real-model callbacks (Dod/Full), when registered.
    pub full: Option<DxgkFullChars>,
    /// Adapter LUID low-half counter for DXGK_START_INFO.
    pub luid_counter: u32,
    /// Video present sources the miniport reported at StartDevice.
    pub num_sources: u32,
    /// Children from DxgkDdiQueryChildRelations: (ChildUid, ChildDeviceType).
    pub children: Vec<(u32, u32)>,
    /// Connected flag reported by DxgkDdiQueryChildStatus for child 0.
    pub child_connected: bool,
    /// Allocation handles from DxgkDdiCreateAllocation (guest-written).
    pub allocations: Vec<u64>,
    /// Last DxgkDdiQueryAdapterInfo output buffer contents.
    pub last_query_output: Vec<u8>,
    /// Device handle from DxgkDdiCreateDevice (0 until created).
    pub device_handle: u64,
    /// Context handle from DxgkDdiCreateContext (0 = device is the context).
    pub context_handle: u64,
    /// ContextInfo.DmaBufferSize the guest reported at CreateContext.
    pub context_dma_size: u32,
    /// Render submissions (`dxgk_render` calls completed).
    pub renders: u32,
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

fn dxgk_register_full(h: &mut NtHost, init_data: *const u8, model: DxgkModel) -> u32 {
    if init_data.is_null() {
        return nt::STATUS_INVALID_PARAMETER;
    }
    // SAFETY: guest DRIVER_INITIALIZATION_DATA per the real layout.
    let version = unsafe { ptr::read_unaligned(init_data as *const u32) };
    if version == 0 {
        return nt::STATUS_INVALID_PARAMETER;
    }
    let rd = |off: usize| read_fn(init_data, off);
    h.dxgk.full = Some(DxgkFullChars {
        add_device: rd(0x08),
        start_device: rd(0x10),
        stop_device: rd(0x18),
        remove_device: rd(0x20),
        dispatch_io_request: rd(0x28),
        interrupt_routine: rd(0x30),
        dpc_routine: rd(0x38),
        query_child_relations: rd(0x40),
        query_child_status: rd(0x48),
        query_device_descriptor: rd(0x50),
        set_power_state: rd(0x58),
        notify_acpi_event: rd(0x60),
        reset_device: rd(0x68),
        unload: rd(0x70),
        query_interface: rd(0x78),
        control_etw_logging: rd(0x80),
        query_adapter_info: rd(0x88),
        create_device: rd(0x90),
        create_context: rd(0x1D0),
        destroy_context: rd(0x1D8),
        render: rd(0x1A8),
        create_allocation: rd(0x98),
        destroy_allocation: rd(0xA0),
        present: rd(0x1B0),
        present_display_only: if model == DxgkModel::Dod { rd(0x100) } else { 0 },
    });
    h.dxgk.model = model;
    h.dxgk.chars = None;
    h.log.push(alloc::format!(
        "DXGK: {} miniport registered (interface version {version:#x})",
        if model == DxgkModel::Dod { "display-only" } else { "full WDDM" }
    ));
    STATUS_SUCCESS
}

extern "C" fn dxgk_initialize(_driver: *mut c_void, _registry: *mut c_void, init_data: *const u8) -> u32 {
    let Some(r) = nt::with_host(|h| dxgk_register_full(h, init_data, DxgkModel::Full)) else {
        return STATUS_NOT_IMPLEMENTED;
    };
    r
}

extern "C" fn dxgk_initialize_display_only_driver(_driver: *mut c_void, _registry: *mut c_void, init_data: *const u8) -> u32 {
    let Some(r) = nt::with_host(|h| dxgk_register_full(h, init_data, DxgkModel::Dod)) else {
        return STATUS_NOT_IMPLEMENTED;
    };
    r
}

/// Resolve a `dxgkrnl.sys` import name to a host function address.
pub fn resolve(name: Option<&str>) -> Option<usize> {
    Some(match name? {
        "DxgkInitializeDisplayBasicDriver" => dxgk_initialize_display_basic_driver as *const () as usize,
        "DxgkGetScanoutBuffer" => dxgk_get_scanout_buffer as *const () as usize,
        "DxgkInitialize" => dxgk_initialize as *const () as usize,
        "DxgkInitializeDisplayOnlyDriver" => dxgk_initialize_display_only_driver as *const () as usize,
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

    /// Full/KMDDOD lifecycle: `DxgkDdiAddDevice(PDO, &ctx)`, then
    /// `DxgkDdiStartDevice(ctx, DXGK_START_INFO, DXGKRNL_INTERFACE, &n, &n)`,
    /// then child enumeration (`QueryChildRelations`/`QueryChildStatus`).
    pub fn dxgk_start_adapter_full(&mut self, pdo_name: &str) -> Result<(), u32> {
        let Some(full) = self.dxgk.full else {
            self.log.push("DXGK: start requested but no miniport registered".to_string());
            return Err(nt::STATUS_INVALID_DEVICE_REQUEST);
        };
        if full.add_device == 0 {
            return Err(nt::STATUS_INVALID_DEVICE_REQUEST);
        }
        let drv = self.driver_object();
        let (status, pdo) = self.create_device_internal(drv, pdo_name, 0, 0x22, 0);
        if status != 0 {
            return Err(status);
        }
        let mut ctx_out: u64 = 0;
        let prev = nt::set_current(self);
        let status = load::call_guest2(full.add_device, pdo as u64, &mut ctx_out as *mut u64 as u64);
        nt::set_current(prev);
        if status != 0 {
            return Err(status);
        }
        self.dxgk.adapter_ctx = ctx_out;
        if full.start_device != 0 {
            // DXGK_START_INFO (64 B zeroed): RequiredDmaQueueEntry@0,
            // AdapterGuid@4 (zero), AdapterLuid{Low@20, High@24}.
            let info = self.loader_alloc(64);
            let iface = self.loader_alloc(256);
            if info.is_null() || iface.is_null() {
                return Err(nt::STATUS_NO_MEMORY);
            }
            // SAFETY: fresh loader memory.
            unsafe {
                ptr::write_bytes(info, 0, 64);
                ptr::write_bytes(iface, 0, 256);
                ptr::write_unaligned(info.add(20) as *mut u32, self.dxgk.luid_counter);
                ptr::write_unaligned(iface as *mut u32, 256); // DXGKRNL_INTERFACE.Size
            }
            self.dxgk.luid_counter += 1;
            let mut num_sources: u32 = 0;
            let mut num_children: u32 = 0;
            let prev = nt::set_current(self);
            let status = load::call_guest(
                full.start_device,
                &[ctx_out, info as u64, iface as u64, &mut num_sources as *mut u32 as u64, &mut num_children as *mut u32 as u64],
            );
            nt::set_current(prev);
            self.loader_dealloc(info);
            self.loader_dealloc(iface);
            if status != 0 {
                return Err(status);
            }
            self.dxgk.num_sources = num_sources;
        }
        // Child enumeration: 8 slots x 28-byte DXGK_CHILD_DESCRIPTOR.
        self.dxgk.children.clear();
        if full.query_child_relations != 0 {
            let buf = self.loader_alloc(28 * 8);
            if !buf.is_null() {
                // SAFETY: fresh loader memory.
                unsafe { ptr::write_bytes(buf, 0, 28 * 8) };
                let prev = nt::set_current(self);
                let status = load::call_guest(full.query_child_relations, &[ctx_out, buf as u64, (28 * 8) as u64]);
                nt::set_current(prev);
                if status == 0 {
                    for i in 0..8 {
                        // SAFETY: descriptor array per the real layout.
                        let (ty, uid) = unsafe {
                            (
                                ptr::read_unaligned(buf.add(i * 28) as *const u32),
                                ptr::read_unaligned(buf.add(i * 28 + 24) as *const u32),
                            )
                        };
                        if ty == 0 {
                            break;
                        }
                        self.dxgk.children.push((uid, ty));
                    }
                }
                self.loader_dealloc(buf);
            }
        }
        if full.query_child_status != 0 {
            if let Some(&(uid0, _)) = self.dxgk.children.first() {
                let buf = self.loader_alloc(64);
                if !buf.is_null() {
                    // SAFETY: fresh loader memory; preset Type=StatusConnection(1), ChildUid.
                    unsafe {
                        ptr::write_bytes(buf, 0, 64);
                        ptr::write_unaligned(buf as *mut u32, 1);
                        ptr::write_unaligned(buf.add(4) as *mut u32, uid0);
                    }
                    let prev = nt::set_current(self);
                    let status = load::call_guest(full.query_child_status, &[ctx_out, buf as u64, 0]);
                    nt::set_current(prev);
                    if status == 0 {
                        // SAFETY: guest filled HotPlug.Connected at +8.
                        self.dxgk.child_connected = unsafe { *buf.add(8) != 0 };
                    }
                    self.loader_dealloc(buf);
                }
            }
        }
        self.log.push(alloc::format!(
            "DXGK: adapter started ({} source(s), {} child(ren), connected: {})",
            self.dxgk.num_sources,
            self.dxgk.children.len(),
            self.dxgk.child_connected
        ));
        Ok(())
    }

    /// `DxgkDdiStopDevice` + `DxgkDdiRemoveDevice` for the started adapter.
    pub fn dxgk_stop_adapter(&mut self) -> Result<(), u32> {
        let (Some(full), ctx) = (self.dxgk.full, self.dxgk.adapter_ctx) else {
            return Ok(());
        };
        if full.stop_device != 0 {
            let prev = nt::set_current(self);
            let status = load::call_guest2(full.stop_device, ctx, 0);
            nt::set_current(prev);
            if status != 0 {
                return Err(status);
            }
        }
        if full.remove_device != 0 {
            let prev = nt::set_current(self);
            let status = load::call_guest2(full.remove_device, ctx, 0);
            nt::set_current(prev);
            if status != 0 {
                return Err(status);
            }
        }
        self.dxgk.adapter_ctx = 0;
        self.log.push("DXGK: adapter stopped".to_string());
        Ok(())
    }

    /// KMDDOD present: build the real `DXGKARG_PRESENT_DISPLAYONLY` and call
    /// `DxgkDdiPresentDisplayOnly(ctx, &arg)`. `dirty` rects are
    /// (left, top, right, bottom) in source pixels.
    pub fn dxgk_present_display_only(&mut self, source: &[u8], bytes_per_pixel: u32, pitch: i32, dirty: &[(i32, i32, i32, i32)]) -> Result<(), u32> {
        let Some(full) = self.dxgk.full else { return Err(nt::STATUS_INVALID_DEVICE_REQUEST) };
        if full.present_display_only == 0 {
            return Err(nt::STATUS_INVALID_DEVICE_REQUEST);
        }
        let arg = self.loader_alloc(64);
        let rects = if dirty.is_empty() { ptr::null_mut() } else { self.loader_alloc(16 * dirty.len()) };
        if arg.is_null() || (!dirty.is_empty() && rects.is_null()) {
            return Err(nt::STATUS_NO_MEMORY);
        }
        // SAFETY: fresh loader memory for the arg + rect array.
        unsafe {
            ptr::write_bytes(arg, 0, 64);
            ptr::write_unaligned(arg.add(8) as *mut *const u8, source.as_ptr());
            ptr::write_unaligned(arg.add(16) as *mut u32, bytes_per_pixel);
            ptr::write_unaligned(arg.add(20) as *mut i32, pitch);
            ptr::write_unaligned(arg.add(40) as *mut u32, dirty.len() as u32);
            if !dirty.is_empty() {
                for (i, &(l, t, r, b)) in dirty.iter().enumerate() {
                    let o = rects.add(i * 16);
                    ptr::write_unaligned(o as *mut i32, l);
                    ptr::write_unaligned(o.add(4) as *mut i32, t);
                    ptr::write_unaligned(o.add(8) as *mut i32, r);
                    ptr::write_unaligned(o.add(12) as *mut i32, b);
                }
                ptr::write_unaligned(arg.add(48) as *mut *mut u8, rects);
            }
        }
        let prev = nt::set_current(self);
        let status = load::call_guest2(full.present_display_only, self.dxgk.adapter_ctx, arg as u64);
        nt::set_current(prev);
        self.loader_dealloc(arg);
        if !rects.is_null() {
            self.loader_dealloc(rects);
        }
        if status != 0 {
            return Err(status);
        }
        self.dxgk.presents += 1;
        Ok(())
    }

    /// `DxgkDdiQueryAdapterInfo(ctx, DXGKARG_QUERYADAPTERINFO)` with a
    /// host-owned output buffer; the filled bytes land in
    /// `dxgk.last_query_output` for inspection.
    pub fn dxgk_query_adapter_info(&mut self, query_type: u32, out_size: u32) -> Result<(), u32> {
        let Some(full) = self.dxgk.full else { return Err(nt::STATUS_INVALID_DEVICE_REQUEST) };
        if full.query_adapter_info == 0 {
            return Err(nt::STATUS_INVALID_DEVICE_REQUEST);
        }
        let arg = self.loader_alloc(48);
        let out = self.loader_alloc(out_size.max(1) as usize);
        if arg.is_null() || out.is_null() {
            return Err(nt::STATUS_NO_MEMORY);
        }
        // SAFETY: fresh loader memory; arg layout per DXGKARG_QUERYADAPTERINFO.
        unsafe {
            ptr::write_bytes(arg, 0, 48);
            ptr::write_bytes(out, 0, out_size.max(1) as usize);
            ptr::write_unaligned(arg as *mut u32, query_type);
            ptr::write_unaligned(arg.add(24) as *mut *mut u8, out);
            ptr::write_unaligned(arg.add(32) as *mut u32, out_size);
        }
        let prev = nt::set_current(self);
        let status = load::call_guest2(full.query_adapter_info, self.dxgk.adapter_ctx, arg as u64);
        nt::set_current(prev);
        // SAFETY: out holds out_size bytes the guest may have filled.
        let filled = unsafe { core::slice::from_raw_parts(out, out_size as usize) }.to_vec();
        self.loader_dealloc(arg);
        self.loader_dealloc(out);
        if status != 0 {
            return Err(status);
        }
        self.dxgk.last_query_output = filled;
        Ok(())
    }

    /// `DxgkDdiCreateAllocation(ctx, DXGKARG_CREATEALLOCATION)`: builds the
    /// arg + an 88-byte-stride `DXGK_ALLOCATION_INFO` array (real layout),
    /// the guest writes each `hAllocation` at +0x38; handles are recorded.
    pub fn dxgk_create_allocation(&mut self, count: u32) -> Result<Vec<u64>, u32> {
        let Some(full) = self.dxgk.full else { return Err(nt::STATUS_INVALID_DEVICE_REQUEST) };
        if full.create_allocation == 0 || count == 0 {
            return Err(nt::STATUS_INVALID_DEVICE_REQUEST);
        }
        let arg = self.loader_alloc(40);
        let infos = self.loader_alloc(88 * count as usize);
        if arg.is_null() || infos.is_null() {
            return Err(nt::STATUS_NO_MEMORY);
        }
        // SAFETY: fresh loader memory; layouts per DXGKARG_CREATEALLOCATION /
        // DXGK_ALLOCATION_INFO (hAllocation out at +0x38).
        unsafe {
            ptr::write_bytes(arg, 0, 40);
            ptr::write_bytes(infos, 0, 88 * count as usize);
            ptr::write_unaligned(arg.add(12) as *mut u32, count); // NumAllocations
            ptr::write_unaligned(arg.add(16) as *mut *mut u8, infos);
            for i in 0..count as usize {
                // Size@+0x10: a plausible allocation length for the guest to read.
                ptr::write_unaligned(infos.add(i * 88 + 0x10) as *mut usize, 0x1000usize);
            }
        }
        let prev = nt::set_current(self);
        let status = load::call_guest2(full.create_allocation, self.dxgk.adapter_ctx, arg as u64);
        nt::set_current(prev);
        let mut handles = Vec::new();
        if status == 0 {
            for i in 0..count as usize {
                // SAFETY: guest wrote hAllocation at +0x38 per element.
                let h = unsafe { ptr::read_unaligned(infos.add(i * 88 + 0x38) as *const u64) };
                handles.push(h);
            }
            self.dxgk.allocations.extend_from_slice(&handles);
        }
        self.loader_dealloc(arg);
        self.loader_dealloc(infos);
        if status != 0 {
            return Err(status);
        }
        Ok(handles)
    }

    /// `DxgkDdiCreateDevice(ctx, DXGKARG_CREATEDEVICE{hDevice@0, Flags@8})`.
    pub fn dxgk_create_device(&mut self) -> Result<u64, u32> {
        let Some(full) = self.dxgk.full else { return Err(nt::STATUS_INVALID_DEVICE_REQUEST) };
        if full.create_device == 0 {
            return Err(nt::STATUS_INVALID_DEVICE_REQUEST);
        }
        let arg = self.loader_alloc(16);
        if arg.is_null() {
            return Err(nt::STATUS_NO_MEMORY);
        }
        // SAFETY: fresh loader memory.
        unsafe { ptr::write_bytes(arg, 0, 16) };
        let prev = nt::set_current(self);
        let status = load::call_guest2(full.create_device, self.dxgk.adapter_ctx, arg as u64);
        nt::set_current(prev);
        // SAFETY: guest wrote hDevice at +0.
        let handle = unsafe { ptr::read_unaligned(arg as *const u64) };
        self.loader_dealloc(arg);
        if status != 0 {
            return Err(status);
        }
        self.dxgk.device_handle = handle;
        Ok(handle)
    }

    /// `DxgkDdiPresent(hDevice, DXGKARG_PRESENT*)`: the arg's leading fields
    /// (`pDmaBuffer@0`, `DmaSize@8`) are stable across WDDM versions; the
    /// tail is zeroed. The DMA buffer is a host copy the guest consumes
    /// (and updates `pDmaBuffer` past, per the DDI contract).
    pub fn dxgk_present_full(&mut self, cmdbuf: &[u8]) -> Result<(), u32> {
        let Some(full) = self.dxgk.full else { return Err(nt::STATUS_INVALID_DEVICE_REQUEST) };
        if full.present == 0 || self.dxgk.device_handle == 0 {
            return Err(nt::STATUS_INVALID_DEVICE_REQUEST);
        }
        let arg = self.loader_alloc(256);
        let dma = self.loader_alloc(cmdbuf.len().max(1));
        if arg.is_null() || dma.is_null() {
            return Err(nt::STATUS_NO_MEMORY);
        }
        // SAFETY: fresh loader memory; arg leading layout per DXGKARG_PRESENT.
        unsafe {
            ptr::write_bytes(arg, 0, 256);
            ptr::copy_nonoverlapping(cmdbuf.as_ptr(), dma, cmdbuf.len());
            ptr::write_unaligned(arg as *mut *mut u8, dma);
            ptr::write_unaligned(arg.add(8) as *mut u32, cmdbuf.len() as u32);
        }
        let prev = nt::set_current(self);
        let status = load::call_guest2(full.present, self.dxgk.device_handle, arg as u64);
        nt::set_current(prev);
        self.loader_dealloc(arg);
        self.loader_dealloc(dma);
        if status != 0 {
            return Err(status);
        }
        self.dxgk.presents += 1;
        Ok(())
    }

    /// `DxgkDdiDestroyAllocation(ctx, DXGKARG_DESTROYALLOCATION)` for every
    /// recorded allocation.
    pub fn dxgk_destroy_allocations(&mut self) -> Result<(), u32> {
        let Some(full) = self.dxgk.full else { return Err(nt::STATUS_INVALID_DEVICE_REQUEST) };
        if full.destroy_allocation == 0 {
            return Err(nt::STATUS_INVALID_DEVICE_REQUEST);
        }
        let handles: Vec<u64> = core::mem::take(&mut self.dxgk.allocations);
        if handles.is_empty() {
            return Ok(());
        }
        let arg = self.loader_alloc(32);
        let list = self.loader_alloc(8 * handles.len());
        if arg.is_null() || list.is_null() {
            self.dxgk.allocations = handles;
            return Err(nt::STATUS_NO_MEMORY);
        }
        // SAFETY: fresh loader memory; DXGKARG_DESTROYALLOCATION (0x20 B).
        unsafe {
            ptr::write_bytes(arg, 0, 32);
            ptr::write_unaligned(arg as *mut u32, handles.len() as u32); // NumAllocations
            ptr::write_unaligned(arg.add(8) as *mut *mut u8, list);
            for (i, h) in handles.iter().enumerate() {
                ptr::write_unaligned(list.add(i * 8) as *mut u64, *h);
            }
        }
        let prev = nt::set_current(self);
        let status = load::call_guest2(full.destroy_allocation, self.dxgk.adapter_ctx, arg as u64);
        nt::set_current(prev);
        self.loader_dealloc(arg);
        self.loader_dealloc(list);
        if status != 0 {
            self.dxgk.allocations = handles;
            return Err(status);
        }
        Ok(())
    }

    /// `DxgkDdiCreateContext(hDevice, DXGKARG_CREATECONTEXT)`: node 0,
    /// engine 0, no private data. Reads back `hContext@0` and
    /// `ContextInfo.DmaBufferSize@36`.
    pub fn dxgk_create_context(&mut self) -> Result<u64, u32> {
        let Some(full) = self.dxgk.full else { return Err(nt::STATUS_INVALID_DEVICE_REQUEST) };
        if full.create_context == 0 || self.dxgk.device_handle == 0 {
            return Err(nt::STATUS_INVALID_DEVICE_REQUEST);
        }
        let arg = self.loader_alloc(72);
        if arg.is_null() {
            return Err(nt::STATUS_NO_MEMORY);
        }
        // SAFETY: fresh loader memory.
        unsafe { ptr::write_bytes(arg, 0, 72) };
        let prev = nt::set_current(self);
        let status = load::call_guest2(full.create_context, self.dxgk.device_handle, arg as u64);
        nt::set_current(prev);
        // SAFETY: guest filled hContext@0 and ContextInfo@36.
        let (handle, dma_size) = unsafe {
            (
                ptr::read_unaligned(arg as *const u64),
                ptr::read_unaligned(arg.add(36) as *const u32),
            )
        };
        self.loader_dealloc(arg);
        if status != 0 {
            return Err(status);
        }
        self.dxgk.context_handle = handle;
        self.dxgk.context_dma_size = dma_size;
        Ok(handle)
    }

    /// `DxgkDdiDestroyContext(hContext)`.
    pub fn dxgk_destroy_context(&mut self) -> Result<(), u32> {
        let Some(full) = self.dxgk.full else { return Err(nt::STATUS_INVALID_DEVICE_REQUEST) };
        if full.destroy_context == 0 || self.dxgk.context_handle == 0 {
            return Err(nt::STATUS_INVALID_DEVICE_REQUEST);
        }
        let prev = nt::set_current(self);
        let status = load::call_guest2(full.destroy_context, self.dxgk.context_handle, 0);
        nt::set_current(prev);
        if status != 0 {
            return Err(status);
        }
        self.dxgk.context_handle = 0;
        self.dxgk.context_dma_size = 0;
        Ok(())
    }

    /// `DxgkDdiRender(hContext, DXGKARG_RENDER*)`: the leading fields
    /// (`pCommand@0`, `CommandLength@8`, `pDmaBuffer@16` out,
    /// `DmaSize@24`, `pAllocationList@48`, `AllocationListSize@56`) are
    /// stable across WDDM versions; the tail is zeroed. The context is
    /// the created context, or the device handle when the miniport made
    /// no context (the documented dxgkrnl fallback).
    pub fn dxgk_render(&mut self, command: &[u8]) -> Result<(), u32> {
        let Some(full) = self.dxgk.full else { return Err(nt::STATUS_INVALID_DEVICE_REQUEST) };
        if full.render == 0 || self.dxgk.device_handle == 0 {
            return Err(nt::STATUS_INVALID_DEVICE_REQUEST);
        }
        let ctx = if self.dxgk.context_handle != 0 { self.dxgk.context_handle } else { self.dxgk.device_handle };
        let arg = self.loader_alloc(120);
        let cmd = self.loader_alloc(command.len().max(1));
        let dma = self.loader_alloc(4096);
        let list = self.loader_alloc(48);
        if arg.is_null() || cmd.is_null() || dma.is_null() || list.is_null() {
            return Err(nt::STATUS_NO_MEMORY);
        }
        // SAFETY: fresh loader memory.
        unsafe {
            ptr::write_bytes(arg, 0, 120);
            ptr::write_bytes(dma, 0, 4096);
            ptr::write_bytes(list, 0, 48);
            ptr::copy_nonoverlapping(command.as_ptr(), cmd, command.len());
            ptr::write_unaligned(arg as *mut *mut u8, cmd);
            ptr::write_unaligned(arg.add(8) as *mut u32, command.len() as u32);
            ptr::write_unaligned(arg.add(16) as *mut *mut u8, dma);
            ptr::write_unaligned(arg.add(24) as *mut u32, 4096);
            ptr::write_unaligned(arg.add(48) as *mut *mut u8, list);
            ptr::write_unaligned(arg.add(56) as *mut u32, 3); // AllocationListSize
            // DXGK_ALLOCATIONLIST[0] is NULL by contract; [1]=src, [2]=dst
            // (hDeviceSpecificAllocation is the first field, stride 16 subset).
            if !self.dxgk.allocations.is_empty() {
                let a0 = self.dxgk.allocations[0];
                let a1 = *self.dxgk.allocations.get(1).unwrap_or(&a0);
                ptr::write_unaligned(list.add(16) as *mut u64, a0);
                ptr::write_unaligned(list.add(32) as *mut u64, a1);
            }
        }
        let prev = nt::set_current(self);
        let status = load::call_guest2(full.render, ctx, arg as u64);
        nt::set_current(prev);
        self.loader_dealloc(arg);
        self.loader_dealloc(cmd);
        self.loader_dealloc(dma);
        self.loader_dealloc(list);
        if status != 0 {
            return Err(status);
        }
        self.dxgk.renders += 1;
        Ok(())
    }
}
