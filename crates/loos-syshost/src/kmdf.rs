//! KMDF host: the Windows Driver Framework subset LoOS implements —
//! version binding with the real 1.15 function-table indexes, driver /
//! device / queue creation, and request completion mapped onto LoOS
//! devices.
//!
//! A real KMDF binary's `FxDriverEntry` stub calls
//! `WdfVersionBind(DriverObject, RegistryPath, BindInfo, &ComponentGlobals)`
//! (from `wdfldr.sys`), where `WDF_BIND_INFO` is:
//! `Size@0`, `Component@8`, `Version{Major,Minor,Build}@16`,
//! `FuncCount@28`, `FuncTable@32` (pointer to the function array),
//! `Module@40`. The host fills `FuncTable` with a 512-entry table indexed
//! by the canonical KMDF 1.15+ `wdffuncenum.h` indexes (append-only across
//! versions), implemented functions at their real slots and stubs
//! (STATUS_NOT_IMPLEMENTED) elsewhere. Table entries are MS→SysV thunks
//! into the Rust implementations, whose signatures are the real PFNs
//! (driver globals first).

use crate::load;
use crate::nt::{self, NtHost, UnicodeString};
use alloc::boxed::Box;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::ffi::c_void;
use core::ptr;

/// One KMDF device: host token is its NT DEVICE_OBJECT pointer.
#[derive(Debug, Clone)]
pub struct KmdfDevice {
    pub handle: u64,
    pub nt_device: *mut nt::DeviceObject,
    pub name: String,
    pub evt_prepare_hardware: u64,
    pub evt_release_hardware: u64,
    pub evt_file_create: u64,
    pub evt_file_close: u64,
    pub evt_file_cleanup: u64,
}

/// One KMDF I/O queue.
#[derive(Debug)]
pub struct KmdfQueue {
    pub handle: u64,
    pub device: u64,
    pub evt_io_default: u64,
    pub evt_io_device_control: u64,
}

/// KMDF host state for one loaded driver.
#[derive(Default)]
pub struct KmdfState {
    pub bound: bool,
    pub version: u32,
    pub evt_driver_device_add: u64,
    pub evt_driver_unload: u64,
    pub driver_handle: u64,
    pub devices: Vec<KmdfDevice>,
    pub queues: Vec<Box<KmdfQueue>>,
    /// (init token addr, prepare, release) staged by SetPnpPowerEventCallbacks.
    pub pending_pnp: Vec<(u64, u64, u64)>,
    /// (init token addr, create, close, cleanup) staged by SetFileObjectConfig.
    pub pending_file_config: Vec<(u64, u64, u64, u64)>,
    /// Live file objects: (fileobject token, device handle).
    pub files: Vec<(u64, u64)>,
    /// Allocated typed contexts: (object handle, type-info ptr, context ptr, cleanup fn).
    pub contexts: Vec<(u64, u64, u64, u64)>,
    /// Queue whose EvtIoDeviceControl is currently running (WdfRequestGetIoQueue).
    pub current_queue: u64,
    /// KMDF timers by handle (handle == their NT KTIMER address):
    /// (handle, EvtTimerFunc, period_ms from WDF_TIMER_CONFIG).
    pub timers: Vec<(u64, u64, u32)>,
    /// KMDF DPCs by handle (handle == synthetic KDPC address): EvtDpcFunc.
    pub dpcs: Vec<(u64, u64)>,
    table_page: *mut u8,
}

impl core::fmt::Debug for KmdfState {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("KmdfState").field("bound", &self.bound).field("version", &self.version).field("devices", &self.devices.len()).field("queues", &self.queues.len()).finish()
    }
}

/// Table size: KMDF 1.15 defines indexes up to ~440; later versions append.
pub const TABLE_ENTRIES: usize = 512;

// Canonical KMDF 1.15+ function-table indexes (wdffuncenum.h).
const IDX_WDF_DEVICE_CREATE: usize = 75;
const IDX_WDF_DEVICE_CREATE_SYMBOLIC_LINK: usize = 80;
const IDX_WDF_DRIVER_CREATE: usize = 116;
const IDX_WDF_IO_QUEUE_CREATE: usize = 152;
const IDX_WDF_OBJECT_DELETE: usize = 208;
const IDX_WDF_REQUEST_COMPLETE: usize = 263;
const IDX_WDF_REQUEST_COMPLETE_WITH_INFO: usize = 265;
const IDX_WDF_REQUEST_GET_PARAMETERS: usize = 266;
const IDX_WDF_REQUEST_RETRIEVE_INPUT_BUFFER: usize = 269;
const IDX_WDF_REQUEST_RETRIEVE_OUTPUT_BUFFER: usize = 270;
const IDX_WDF_DEVICE_INIT_SET_PNP_POWER_CALLBACKS: usize = 55;
const IDX_WDF_CM_RESOURCE_LIST_GET_COUNT: usize = 304;
const IDX_WDF_CM_RESOURCE_LIST_GET_DESCRIPTOR: usize = 305;
const IDX_WDF_DEVICE_INIT_ASSIGN_NAME: usize = 67;
const IDX_WDF_IO_QUEUE_GET_DEVICE: usize = 157;
const IDX_WDF_OBJECT_GET_TYPED_CONTEXT: usize = 202;
const IDX_WDF_OBJECT_ALLOCATE_CONTEXT: usize = 203;
const IDX_WDF_REQUEST_GET_IO_QUEUE: usize = 282;
const IDX_WDF_SPINLOCK_CREATE: usize = 315;
const IDX_WDF_SPINLOCK_ACQUIRE: usize = 316;
const IDX_WDF_SPINLOCK_RELEASE: usize = 317;
const IDX_WDF_TIMER_CREATE: usize = 318;
const IDX_WDF_TIMER_START: usize = 319;
const IDX_WDF_TIMER_STOP: usize = 320;
const IDX_WDF_DPC_CREATE: usize = 111;
const IDX_WDF_DPC_ENQUEUE: usize = 112;
const IDX_WDF_DPC_CANCEL: usize = 113;
const IDX_WDF_DEVICE_INIT_SET_FILE_OBJECT_CONFIG: usize = 71;
const IDX_WDF_FILEOBJECT_GET_FILE_NAME: usize = 137;
const IDX_WDF_FILEOBJECT_GET_DEVICE: usize = 139;

extern "C" fn kmdf_stub() -> u32 {
    nt::STATUS_NOT_IMPLEMENTED
}

fn build_table() -> *mut u8 {
    // Slots at page+0 (512*8 = 0x1000), thunk code from page+0x1000.
    let total = 0x1000 + TABLE_ENTRIES * load::THUNK + 0x1000;
    let page = load::alloc_exec_mem(total);
    if page.is_null() {
        return ptr::null_mut();
    }
    let stub = kmdf_stub as *const () as usize;
    let mut fill = |slot: usize, target: usize, page: *mut u8| {
        let thunk = load::import_thunk_pub(target as u64);
        // SAFETY: fresh executable pages from alloc_exec_mem.
        unsafe {
            ptr::copy_nonoverlapping(thunk.as_ptr(), page.add(0x1000 + slot * load::THUNK), load::THUNK);
            ptr::write_unaligned(page.add(slot * 8) as *mut u64, (page as u64) + 0x1000 + (slot * load::THUNK) as u64);
        }
    };
    for slot in 0..TABLE_ENTRIES {
        fill(slot, stub, page);
    }
    let real: [(usize, usize); 30] = [
        (IDX_WDF_DRIVER_CREATE, wdf_driver_create as *const () as usize),
        (IDX_WDF_DEVICE_CREATE, wdf_device_create as *const () as usize),
        (IDX_WDF_DEVICE_CREATE_SYMBOLIC_LINK, wdf_device_create_symbolic_link as *const () as usize),
        (IDX_WDF_IO_QUEUE_CREATE, wdf_io_queue_create as *const () as usize),
        (IDX_WDF_OBJECT_DELETE, wdf_object_delete as *const () as usize),
        (IDX_WDF_REQUEST_COMPLETE, wdf_request_complete as *const () as usize),
        (IDX_WDF_REQUEST_COMPLETE_WITH_INFO, wdf_request_complete_with_information as *const () as usize),
        (IDX_WDF_REQUEST_GET_PARAMETERS, wdf_request_get_parameters as *const () as usize),
        (IDX_WDF_REQUEST_RETRIEVE_INPUT_BUFFER, wdf_request_retrieve_input_buffer as *const () as usize),
        (IDX_WDF_REQUEST_RETRIEVE_OUTPUT_BUFFER, wdf_request_retrieve_output_buffer as *const () as usize),
        (IDX_WDF_DEVICE_INIT_SET_PNP_POWER_CALLBACKS, wdf_device_init_set_pnp_power_callbacks as *const () as usize),
        (IDX_WDF_CM_RESOURCE_LIST_GET_COUNT, wdf_cm_resource_list_get_count as *const () as usize),
        (IDX_WDF_CM_RESOURCE_LIST_GET_DESCRIPTOR, wdf_cm_resource_list_get_descriptor as *const () as usize),
        (IDX_WDF_DEVICE_INIT_ASSIGN_NAME, wdf_device_init_assign_name as *const () as usize),
        (IDX_WDF_IO_QUEUE_GET_DEVICE, wdf_io_queue_get_device as *const () as usize),
        (IDX_WDF_OBJECT_GET_TYPED_CONTEXT, wdf_object_get_typed_context_worker as *const () as usize),
        (IDX_WDF_OBJECT_ALLOCATE_CONTEXT, wdf_object_allocate_context as *const () as usize),
        (IDX_WDF_REQUEST_GET_IO_QUEUE, wdf_request_get_io_queue as *const () as usize),
        (IDX_WDF_SPINLOCK_CREATE, wdf_spinlock_create as *const () as usize),
        (IDX_WDF_SPINLOCK_ACQUIRE, wdf_spinlock_acquire as *const () as usize),
        (IDX_WDF_SPINLOCK_RELEASE, wdf_spinlock_release as *const () as usize),
        (IDX_WDF_TIMER_CREATE, wdf_timer_create as *const () as usize),
        (IDX_WDF_TIMER_START, wdf_timer_start as *const () as usize),
        (IDX_WDF_TIMER_STOP, wdf_timer_stop as *const () as usize),
        (IDX_WDF_DPC_CREATE, wdf_dpc_create as *const () as usize),
        (IDX_WDF_DPC_ENQUEUE, wdf_dpc_enqueue as *const () as usize),
        (IDX_WDF_DPC_CANCEL, wdf_dpc_cancel as *const () as usize),
        (IDX_WDF_DEVICE_INIT_SET_FILE_OBJECT_CONFIG, wdf_device_init_set_file_object_config as *const () as usize),
        (IDX_WDF_FILEOBJECT_GET_FILE_NAME, wdf_file_object_get_file_name as *const () as usize),
        (IDX_WDF_FILEOBJECT_GET_DEVICE, wdf_file_object_get_device as *const () as usize),
    ];
    for (slot, target) in real {
        fill(slot, target, page);
    }
    page
}

extern "C" fn wdf_version_bind(_driver: *mut c_void, _registry: *mut c_void, bind_info: *mut u8, comp_globals_out: *mut *mut u8) -> u32 {
    let Some(r) = nt::with_host(|h| {
        if bind_info.is_null() || comp_globals_out.is_null() {
            return nt::STATUS_INVALID_PARAMETER;
        }
        // WDF_BIND_INFO (x64, fxldr.h): Size@0, Component@8, Version@16
        // {Major,Minor,Build}, FuncCount@28, FuncTable@32, Module@40 (48 bytes).
        // SAFETY: guest bind-info struct per the real layout.
        let (size, major, minor) = unsafe {
            (
                ptr::read_unaligned(bind_info as *const u32),
                ptr::read_unaligned(bind_info.add(16) as *const u32),
                ptr::read_unaligned(bind_info.add(20) as *const u32),
            )
        };
        if size < 48 || major != 1 {
            h.log.push(format!("KMDF: unsupported bind (size {size}, version {major}.{minor})"));
            return nt::STATUS_NOT_IMPLEMENTED;
        }
        let table = build_table();
        if table.is_null() {
            return nt::STATUS_NO_MEMORY;
        }
        if !h.kmdf.table_page.is_null() {
            load::free_exec_mem_public(h.kmdf.table_page, 0x1000 + TABLE_ENTRIES * load::THUNK + 0x1000);
        }
        h.kmdf.table_page = table;
        let globals = h.loader_alloc(0x100);
        // SAFETY: guest bind-info + globals out-slot per contract.
        unsafe {
            ptr::write_unaligned(bind_info.add(28) as *mut u32, TABLE_ENTRIES as u32);
            ptr::write_unaligned(bind_info.add(32) as *mut u64, table as u64);
            ptr::write_unaligned(bind_info.add(40) as *mut u64, 0);
            *comp_globals_out = globals;
        }
        h.kmdf.bound = true;
        h.kmdf.version = (major << 16) | minor;
        h.log.push(format!("KMDF: bound, framework {major}.{minor} table installed"));
        nt::STATUS_SUCCESS
    }) else {
        return nt::STATUS_NOT_IMPLEMENTED;
    };
    r
}

extern "C" fn wdf_version_unbind(_registry: *mut c_void, _bind_info: *mut u8, _globals: *mut u8) -> u32 {
    nt::STATUS_SUCCESS
}

// Real PFN signatures: (DriverGlobals, ...args).

extern "C" fn wdf_driver_create(_globals: *mut c_void, _driver: *mut c_void, _registry: *mut c_void, _attrs: *mut c_void, config: *const u8, out: *mut u64) -> u32 {
    let Some(r) = nt::with_host(|h| {
        if config.is_null() || out.is_null() {
            return nt::STATUS_INVALID_PARAMETER;
        }
        // WDF_DRIVER_CONFIG: Size@0, EvtDriverDeviceAdd@8, EvtDriverUnload@16.
        // SAFETY: guest config struct.
        let (add, unload) = unsafe {
            (
                ptr::read_unaligned(config.add(8) as *const u64),
                ptr::read_unaligned(config.add(16) as *const u64),
            )
        };
        h.kmdf.evt_driver_device_add = add;
        h.kmdf.evt_driver_unload = unload;
        h.kmdf.driver_handle = h as *mut NtHost as u64;
        // SAFETY: guest out pointer per contract.
        unsafe { *out = h.kmdf.driver_handle };
        h.log.push("KMDF: WdfDriverCreate".to_string());
        nt::STATUS_SUCCESS
    }) else {
        return nt::STATUS_NOT_IMPLEMENTED;
    };
    r
}

extern "C" fn wdf_device_create(_globals: *mut c_void, device_init_slot: *const *const u8, _attrs: *mut c_void, out: *mut u64) -> u32 {
    let Some(r) = nt::with_host(|h| {
        if device_init_slot.is_null() || out.is_null() {
            return nt::STATUS_INVALID_PARAMETER;
        }
        // PWDFDEVICE_INIT* : deref to the init struct; subset name slot at +8.
        // SAFETY: guest init struct per subset layout.
        let init = unsafe { ptr::read_unaligned(device_init_slot) };
        if init.is_null() {
            return nt::STATUS_INVALID_PARAMETER;
        }
        let name_us = unsafe { ptr::read_unaligned(init.add(8) as *const *const UnicodeString) };
        let name = nt::unicode_to_string(name_us);
        let drv = h.driver_object();
        let (status, obj) = h.create_device_internal(drv, &name, 0x40, 0x22, 0);
        if status != 0 {
            return status;
        }
        let handle = obj as u64;
        let (prep, rel) = h
            .kmdf
            .pending_pnp
            .iter()
            .find(|(tok, _, _)| *tok == device_init_slot as u64)
            .map(|(_, p, r)| (*p, *r))
            .unwrap_or((0, 0));
        let (fcreate, fclose, fcleanup) = h
            .kmdf
            .pending_file_config
            .iter()
            .find(|(tok, _, _, _)| *tok == device_init_slot as u64)
            .map(|(_, c, cl, cu)| (*c, *cl, *cu))
            .unwrap_or((0, 0, 0));
        h.kmdf.devices.push(KmdfDevice {
            handle,
            nt_device: obj,
            name,
            evt_prepare_hardware: prep,
            evt_release_hardware: rel,
            evt_file_create: fcreate,
            evt_file_close: fclose,
            evt_file_cleanup: fcleanup,
        });
        // SAFETY: guest out pointer per contract.
        unsafe { *out = handle };
        nt::STATUS_SUCCESS
    }) else {
        return nt::STATUS_NOT_IMPLEMENTED;
    };
    r
}

extern "C" fn wdf_device_create_symbolic_link(_globals: *mut c_void, device: u64, link: *const UnicodeString) -> u32 {
    let Some(r) = nt::with_host(|h| {
        let Some(dev) = h.kmdf.devices.iter().find(|d| d.handle == device) else {
            return nt::STATUS_INVALID_PARAMETER;
        };
        let target = dev.name.clone();
        let link_name = nt::unicode_to_string(link);
        h.create_symbolic_link(&link_name, &target)
    }) else {
        return nt::STATUS_NOT_IMPLEMENTED;
    };
    r
}

extern "C" fn wdf_io_queue_create(_globals: *mut c_void, device: u64, config: *const u8, _attrs: *mut c_void, out: *mut u64) -> u32 {
    let Some(r) = nt::with_host(|h| {
        if config.is_null() || out.is_null() {
            return nt::STATUS_INVALID_PARAMETER;
        }
        if !h.kmdf.devices.iter().any(|d| d.handle == device) {
            return nt::STATUS_INVALID_PARAMETER;
        }
        // WDF_IO_QUEUE_CONFIG: EvtIoDefault@16, EvtIoDeviceControl@40.
        // SAFETY: guest config struct.
        let (evt_default, evt_ioctl) = unsafe {
            (
                ptr::read_unaligned(config.add(16) as *const u64),
                ptr::read_unaligned(config.add(40) as *const u64),
            )
        };
        let mut q = Box::new(KmdfQueue { handle: 0, device, evt_io_default: evt_default, evt_io_device_control: evt_ioctl });
        let handle = &*q as *const KmdfQueue as u64;
        q.handle = handle;
        h.kmdf.queues.push(q);
        // SAFETY: guest out pointer per contract.
        unsafe { *out = handle };
        h.log.push("KMDF: WdfIoQueueCreate".to_string());
        nt::STATUS_SUCCESS
    }) else {
        return nt::STATUS_NOT_IMPLEMENTED;
    };
    r
}

fn complete_request(h: &mut NtHost, irp: *mut u8, status: u32, info: usize) -> u32 {
    if irp.is_null() {
        return nt::STATUS_INVALID_PARAMETER;
    }
    // SAFETY: irp is a host IRP from device_control delivery.
    unsafe {
        ptr::write_unaligned(irp.add(nt::IRP_IO_STATUS_OFF) as *mut u32, status);
        ptr::write_unaligned(irp.add(nt::IRP_INFORMATION_OFF) as *mut usize, info);
    }
    h.irp_complete_pub(irp);
    status
}

extern "C" fn wdf_request_complete(_globals: *mut c_void, request: u64, status: u32) -> u32 {
    let Some(r) = nt::with_host(|h| complete_request(h, request as *mut u8, status, 0)) else {
        return nt::STATUS_NOT_IMPLEMENTED;
    };
    r
}

extern "C" fn wdf_request_complete_with_information(_globals: *mut c_void, request: u64, status: u32, info: usize) -> u32 {
    let Some(r) = nt::with_host(|h| complete_request(h, request as *mut u8, status, info)) else {
        return nt::STATUS_NOT_IMPLEMENTED;
    };
    r
}

fn retrieve_buffer(h: &NtHost, req: u64, minimum: usize, out_buf: *mut *mut u8, out_len: *mut usize, input: bool) -> u32 {
    let irp = req as *mut u8;
    if irp.is_null() || out_buf.is_null() || out_len.is_null() {
        return nt::STATUS_INVALID_PARAMETER;
    }
    let Some(rec) = h.irp_rec_pub(irp) else { return nt::STATUS_INVALID_PARAMETER };
    let have = if input { rec.input_len } else { rec.output_len };
    if have < minimum {
        return 0xC000_0023; // STATUS_BUFFER_TOO_SMALL
    }
    // SAFETY: guest out pointers per contract.
    unsafe {
        *out_buf = rec.buffer;
        *out_len = have;
    }
    nt::STATUS_SUCCESS
}

extern "C" fn wdf_request_retrieve_input_buffer(_globals: *mut c_void, request: u64, minimum: usize, out_buf: *mut *mut u8, out_len: *mut usize) -> u32 {
    nt::with_host(|h| retrieve_buffer(h, request, minimum, out_buf, out_len, true)).unwrap_or(nt::STATUS_NOT_IMPLEMENTED)
}

extern "C" fn wdf_request_retrieve_output_buffer(_globals: *mut c_void, request: u64, minimum: usize, out_buf: *mut *mut u8, out_len: *mut usize) -> u32 {
    nt::with_host(|h| retrieve_buffer(h, request, minimum, out_buf, out_len, false)).unwrap_or(nt::STATUS_NOT_IMPLEMENTED)
}

/// Subset `WDF_REQUEST_PARAMETERS`: Type@0=3 (DeviceControl), IoControlCode@8.
extern "C" fn wdf_request_get_parameters(_globals: *mut c_void, request: u64, params: *mut u8) {
    let _ = nt::with_host(|h| {
        let irp = request as *mut u8;
        if irp.is_null() || params.is_null() {
            return;
        }
        let Some(rec) = h.irp_rec_pub(irp) else { return };
        // SAFETY: guest params struct (subset layout above).
        unsafe {
            ptr::write_unaligned(params as *mut u32, 3u32);
            ptr::write_unaligned(params.add(8) as *mut u32, rec.ioctl_code);
        }
    });
}

extern "C" fn wdf_device_init_assign_name(_globals: *mut c_void, device_init_slot: *const *const u8, device_name: *const UnicodeString) -> u32 {
    let Some(r) = nt::with_host(|h| {
        if device_init_slot.is_null() || device_name.is_null() {
            return nt::STATUS_INVALID_PARAMETER;
        }
        // SAFETY: guest init struct per subset layout (name slot at +8, the
        // same indirection WdfDeviceCreate reads).
        let init = unsafe { ptr::read_unaligned(device_init_slot) };
        if init.is_null() {
            return nt::STATUS_INVALID_PARAMETER;
        }
        // SAFETY: init is a live guest struct; +8 is the device-name slot.
        unsafe { ptr::write_unaligned(init.add(8) as *mut *const UnicodeString, device_name) };
        nt::STATUS_SUCCESS
    }) else {
        return nt::STATUS_NOT_IMPLEMENTED;
    };
    r
}

extern "C" fn wdf_io_queue_get_device(_globals: *mut c_void, queue: u64) -> u64 {
    nt::with_host(|h| h.kmdf.queues.iter().find(|q| q.handle == queue).map(|q| q.device).unwrap_or(0)).unwrap_or(0)
}

extern "C" fn wdf_request_get_io_queue(_globals: *mut c_void, _request: u64) -> u64 {
    nt::with_host(|h| h.kmdf.current_queue).unwrap_or(0)
}

/// `WDF_OBJECT_ATTRIBUTES` (x64): EvtCleanupCallback@8, ContextSizeOverride@40,
/// ContextTypeInfo@48. `WDF_OBJECT_CONTEXT_TYPE_INFO`: ContextSize@16.
extern "C" fn wdf_object_allocate_context(_globals: *mut c_void, handle: u64, attrs: *const u8, out_context: *mut *mut u8) -> u32 {
    let Some(r) = nt::with_host(|h| {
        if attrs.is_null() || out_context.is_null() {
            return nt::STATUS_INVALID_PARAMETER;
        }
        // SAFETY: guest attributes per the real layout.
        let (cleanup, override_size, type_info) = unsafe {
            (
                ptr::read_unaligned(attrs.add(8) as *const u64),
                ptr::read_unaligned(attrs.add(40) as *const u64),
                ptr::read_unaligned(attrs.add(48) as *const u64),
            )
        };
        let mut size = override_size as usize;
        if size == 0 && type_info != 0 {
            // SAFETY: guest type-info struct; ContextSize at +16.
            size = unsafe { ptr::read_unaligned((type_info as *const u8).add(16) as *const u64) } as usize;
        }
        if size == 0 {
            size = 64;
        }
        let ctx = h.loader_alloc(size.max(1));
        if ctx.is_null() {
            return nt::STATUS_NO_MEMORY;
        }
        // SAFETY: fresh loader memory of `size` bytes.
        unsafe { ptr::write_bytes(ctx, 0, size.max(1)) };
        h.kmdf.contexts.push((handle, type_info, ctx as u64, cleanup));
        // SAFETY: guest out pointer per contract.
        unsafe { *out_context = ctx };
        nt::STATUS_SUCCESS
    }) else {
        return nt::STATUS_NOT_IMPLEMENTED;
    };
    r
}

extern "C" fn wdf_object_get_typed_context_worker(_globals: *mut c_void, handle: u64, type_info: *const c_void) -> *mut u8 {
    nt::with_host(|h| {
        h.kmdf
            .contexts
            .iter()
            .find(|(o, t, ..)| *o == handle && *t == type_info as u64)
            .map(|c| c.2 as *mut u8)
            .unwrap_or(ptr::null_mut())
    })
    .unwrap_or(ptr::null_mut())
}

extern "C" fn wdf_spinlock_create(_globals: *mut c_void, _attrs: *mut c_void, out_lock: *mut u64) -> u32 {
    let Some(r) = nt::with_host(|h| {
        if out_lock.is_null() {
            return nt::STATUS_INVALID_PARAMETER;
        }
        let lock = h.loader_alloc(16);
        if lock.is_null() {
            return nt::STATUS_NO_MEMORY;
        }
        // SAFETY: guest out pointer per contract.
        unsafe { *out_lock = lock as u64 };
        nt::STATUS_SUCCESS
    }) else {
        return nt::STATUS_NOT_IMPLEMENTED;
    };
    r
}

extern "C" fn wdf_spinlock_acquire(_globals: *mut c_void, _lock: u64) {
    // Single-threaded host: the lock is advisory only.
}

extern "C" fn wdf_spinlock_release(_globals: *mut c_void, _lock: u64) {}

/// Address marker placed in the NT DPC queue for KMDF timer expiries:
/// `NtHost::run_dpcs` intercepts it and calls this directly (SysV), which
/// then calls the guest `EvtTimerFunc(timer)` with the proper current-host
/// context. Never invoked as guest code.
pub(crate) extern "C" fn kmdf_timer_dpc_entry(timer_handle: u64) {
    let func = nt::with_host(|h| h.kmdf.timers.iter().find(|(t, ..)| *t == timer_handle).map(|t| t.1).unwrap_or(0));
    if let Some(func) = func.filter(|&f| f != 0) {
        // The caller (run_dpcs) already installed this host as current.
        load::call_guest2(func, timer_handle, 0);
    }
}

pub(crate) fn kmdf_timer_marker() -> u64 {
    kmdf_timer_dpc_entry as *const () as u64
}

/// `WDF_TIMER_CONFIG` (x64): EvtTimerFunc@8, Period@16 (ms, 0 = one-shot).
extern "C" fn wdf_timer_create(_globals: *mut c_void, config: *const u8, _attrs: *mut c_void, out_timer: *mut u64) -> u32 {
    let Some(r) = nt::with_host(|h| {
        if config.is_null() || out_timer.is_null() {
            return nt::STATUS_INVALID_PARAMETER;
        }
        // SAFETY: guest timer config per the real layout.
        let (func, period) = unsafe {
            (
                ptr::read_unaligned(config.add(8) as *const u64),
                ptr::read_unaligned(config.add(16) as *const u32),
            )
        };
        if func == 0 {
            return nt::STATUS_INVALID_PARAMETER;
        }
        let ktimer = h.loader_alloc(64);
        let kdpc = h.loader_alloc(64);
        if ktimer.is_null() || kdpc.is_null() {
            return nt::STATUS_NO_MEMORY;
        }
        // The KMDF timer rides an NT KTIMER + KDPC pair; expiry enqueues
        // the DPC, whose registered routine is the marker above.
        h.sync.push(nt::SyncRec {
            ptr: ktimer as u64,
            kind: nt::SyncKind::Timer { due_100ns: 0, period_ms: period, dpc: kdpc as u64, active: false, signaled: false },
        });
        h.dpc_funcs.push((kdpc as u64, kmdf_timer_marker(), ktimer as u64));
        h.kmdf.timers.push((ktimer as u64, func, period));
        // SAFETY: guest out pointer per contract.
        unsafe { *out_timer = ktimer as u64 };
        nt::STATUS_SUCCESS
    }) else {
        return nt::STATUS_NOT_IMPLEMENTED;
    };
    r
}

/// `WdfTimerStart(globals, timer, due_time_100ns_relative) -> BOOLEAN`.
extern "C" fn wdf_timer_start(_globals: *mut c_void, timer: u64, due_time: i64) -> u8 {
    nt::with_host(|h| {
        let due = h.host_time_100ns.saturating_add(due_time.max(0));
        for rec in h.sync.iter_mut() {
            if rec.ptr == timer {
                if let nt::SyncKind::Timer { due_100ns, active, signaled, .. } = &mut rec.kind {
                    let was = *active as u8;
                    *due_100ns = due;
                    *active = true;
                    *signaled = false;
                    return was;
                }
            }
        }
        0
    })
    .unwrap_or(0)
}

/// `WdfTimerStop(globals, timer, wait) -> BOOLEAN` (was running).
extern "C" fn wdf_timer_stop(_globals: *mut c_void, timer: u64, _wait: u8) -> u8 {
    nt::with_host(|h| {
        for rec in h.sync.iter_mut() {
            if rec.ptr == timer {
                if let nt::SyncKind::Timer { active, signaled, .. } = &mut rec.kind {
                    let was = *active as u8;
                    *active = false;
                    *signaled = false;
                    return was;
                }
            }
        }
        0
    })
    .unwrap_or(0)
}

/// `WDF_DPC_CONFIG` (x64): EvtDpcFunc@8.
extern "C" fn wdf_dpc_create(_globals: *mut c_void, config: *const u8, _attrs: *mut c_void, out_dpc: *mut u64) -> u32 {
    let Some(r) = nt::with_host(|h| {
        if config.is_null() || out_dpc.is_null() {
            return nt::STATUS_INVALID_PARAMETER;
        }
        // SAFETY: guest DPC config per the real layout.
        let func = unsafe { ptr::read_unaligned(config.add(8) as *const u64) };
        if func == 0 {
            return nt::STATUS_INVALID_PARAMETER;
        }
        let kdpc = h.loader_alloc(64);
        if kdpc.is_null() {
            return nt::STATUS_NO_MEMORY;
        }
        h.dpc_funcs.push((kdpc as u64, func, 0));
        h.kmdf.dpcs.push((kdpc as u64, func));
        // SAFETY: guest out pointer per contract.
        unsafe { *out_dpc = kdpc as u64 };
        nt::STATUS_SUCCESS
    }) else {
        return nt::STATUS_NOT_IMPLEMENTED;
    };
    r
}

/// `WdfDpcEnqueue(globals, dpc) -> BOOLEAN`.
extern "C" fn wdf_dpc_enqueue(_globals: *mut c_void, dpc: u64) -> u8 {
    nt::with_host(|h| {
        let before = h.dpc_queue.len();
        h.queue_dpc(dpc, 0, 0);
        (h.dpc_queue.len() > before) as u8
    })
    .unwrap_or(0)
}

/// `WdfDpcCancel(globals, dpc) -> BOOLEAN`.
extern "C" fn wdf_dpc_cancel(_globals: *mut c_void, dpc: u64) -> u8 {
    nt::with_host(|h| {
        let before = h.dpc_queue.len();
        h.dpc_queue.retain(|(p, ..)| *p != dpc);
        (h.dpc_queue.len() != before) as u8
    })
    .unwrap_or(0)
}

/// `WDF_FILEOBJECT_CONFIG` (x64): EvtDeviceFileCreate@8, EvtFileClose@16,
/// EvtFileCleanup@24. Staged against the device-init token (same pattern as
/// SetPnpPowerEventCallbacks) and attached by WdfDeviceCreate.
extern "C" fn wdf_device_init_set_file_object_config(_globals: *mut c_void, device_init: *const u8, config: *const u8, _attrs: *mut c_void) -> u32 {
    let Some(r) = nt::with_host(|h| {
        if device_init.is_null() || config.is_null() {
            return nt::STATUS_INVALID_PARAMETER;
        }
        // SAFETY: guest file-object config per the real layout.
        let (create, close, cleanup) = unsafe {
            (
                ptr::read_unaligned(config.add(8) as *const u64),
                ptr::read_unaligned(config.add(16) as *const u64),
                ptr::read_unaligned(config.add(24) as *const u64),
            )
        };
        h.kmdf.pending_file_config.push((device_init as u64, create, close, cleanup));
        nt::STATUS_SUCCESS
    }) else {
        return nt::STATUS_NOT_IMPLEMENTED;
    };
    r
}

/// Subset guest FILE_OBJECT: FileName (PUNICODE_STRING)@0, device handle@8.
extern "C" fn wdf_file_object_get_file_name(_globals: *mut c_void, file_object: *mut u8) -> *mut c_void {
    if file_object.is_null() {
        return ptr::null_mut();
    }
    // SAFETY: subset file object per layout above.
    unsafe { ptr::read_unaligned(file_object as *const *mut c_void) }
}

extern "C" fn wdf_file_object_get_device(_globals: *mut c_void, file_object: *mut u8) -> u64 {
    if file_object.is_null() {
        return 0;
    }
    // SAFETY: subset file object per layout above.
    unsafe { ptr::read_unaligned(file_object.add(8) as *const u64) }
}

extern "C" fn wdf_object_delete(_globals: *mut c_void, handle: u64) {
    let _ = nt::with_host(|h| {
        // Typed contexts die with their object: EvtCleanupCallback(object),
        // then free the context block.
        let mut mine: Vec<(u64, u64, u64, u64)> = Vec::new();
        h.kmdf.contexts.retain(|c| {
            if c.0 == handle {
                mine.push(*c);
                false
            } else {
                true
            }
        });
        for (_, _, ctx, cleanup) in mine {
            if cleanup != 0 {
                let prev = nt::set_current(h);
                load::call_guest2(cleanup, handle, 0);
                nt::set_current(prev);
            }
            h.loader_dealloc(ctx as *mut u8);
        }
        if let Some(i) = h.kmdf.queues.iter().position(|q| q.handle == handle) {
            h.kmdf.queues.remove(i);
            h.log.push("KMDF: queue deleted".to_string());
            return;
        }
        if let Some(dev) = h.kmdf.devices.iter().find(|d| d.handle == handle) {
            let obj = dev.nt_device;
            h.delete_device_internal(obj);
            h.log.push("KMDF: device deleted".to_string());
        }
    });
}

extern "C" fn wdf_device_init_set_pnp_power_callbacks(_globals: *mut c_void, device_init: *const u8, callbacks: *const u8) -> u32 {
    let Some(r) = nt::with_host(|h| {
        if device_init.is_null() || callbacks.is_null() {
            return nt::STATUS_INVALID_PARAMETER;
        }
        // WDF_PNPPOWER_EVENT_CALLBACKS: Size@0, D0Entry@8, D0EntryPost@16,
        // D0Exit@24, D0ExitPre@32, PrepareHardware@40, ReleaseHardware@48.
        // SAFETY: guest callbacks struct per real layout.
        let (prep, rel) = unsafe {
            (
                ptr::read_unaligned(callbacks.add(40) as *const u64),
                ptr::read_unaligned(callbacks.add(48) as *const u64),
            )
        };
        h.kmdf.pending_pnp.push((device_init as u64, prep, rel));
        nt::STATUS_SUCCESS
    }) else {
        return nt::STATUS_NOT_IMPLEMENTED;
    };
    r
}

extern "C" fn wdf_cm_resource_list_get_count(_globals: *mut c_void, list: *const u8) -> u32 {
    if list.is_null() {
        return 0;
    }
    // SAFETY: CM_PARTIAL_RESOURCE_LIST Count@4.
    unsafe { ptr::read_unaligned(list.add(4) as *const u32) }
}

extern "C" fn wdf_cm_resource_list_get_descriptor(_globals: *mut c_void, list: *mut u8, index: u32) -> *mut u8 {
    if list.is_null() {
        return ptr::null_mut();
    }
    let count = wdf_cm_resource_list_get_count(_globals, list);
    if index >= count {
        return ptr::null_mut();
    }
    // SAFETY: descriptors are 24-byte entries starting at list+8.
    unsafe { list.add(8 + (index as usize) * 24) }
}

/// Resolve a `wdfldr.sys` import name to a host function address.
pub fn resolve(name: Option<&str>) -> Option<usize> {
    Some(match name? {
        "WdfVersionBind" => wdf_version_bind as *const () as usize,
        "WdfVersionUnbind" => wdf_version_unbind as *const () as usize,
        _ => return None,
    })
}

impl NtHost {
    /// Deliver a device-control request to the KMDF queue callback for the
    /// device behind `dev_obj`, if a queue with `EvtIoDeviceControl` exists.
    /// Called from `device_control` before the plain NT dispatch.
    pub(crate) fn kmdf_deliver_ioctl(&mut self, dev_obj: *mut nt::DeviceObject, irp: *mut u8, code: u32) -> Option<u32> {
        let queue = self.kmdf.queues.iter().find(|q| q.device == dev_obj as u64 && q.evt_io_device_control != 0)?;
        let (queue_handle, cb) = (queue.handle, queue.evt_io_device_control);
        let (input_len, output_len) = {
            let rec = self.irp_rec_pub(irp)?;
            (rec.input_len as u64, rec.output_len as u64)
        };
        self.kmdf.current_queue = queue_handle;
        let prev = nt::set_current(self);
        let status = load::call_guest(cb, &[queue_handle, irp as u64, output_len, input_len, code as u64]);
        nt::set_current(prev);
        self.kmdf.current_queue = 0;
        Some(status)
    }

    /// Framework device-add: call the guest's `EvtDriverDeviceAdd` with a
    /// subset device-init token (`DeviceName` PUNICODE_STRING slot at +8,
    /// passed by pointer to the init pointer, as the real PFN expects).
    pub fn kmdf_add_device(&mut self, device_name_us: *const UnicodeString) -> Result<(), u32> {
        self.kmdf_add_device_with_resources(device_name_us, None)
    }

    /// Device-add plus (when the guest registered one) an
    /// `EvtDevicePrepareHardware` call with memory+interrupt resources.
    pub fn kmdf_add_device_with_resources(&mut self, device_name_us: *const UnicodeString, resources: Option<(u64, u32, u32, u32)>) -> Result<(), u32> {
        let cb = self.kmdf.evt_driver_device_add;
        if cb == 0 {
            return Err(nt::STATUS_INVALID_DEVICE_REQUEST);
        }
        let init_mem = self.loader_alloc(16);
        let init_slot = self.loader_alloc(8);
        if init_mem.is_null() || init_slot.is_null() {
            return Err(nt::STATUS_NO_MEMORY);
        }
        // SAFETY: fresh host pool memory for the subset init struct + slot.
        unsafe {
            ptr::write_unaligned(init_mem as *mut u32, 16u32);
            ptr::write_unaligned(init_mem.add(8) as *mut *const UnicodeString, device_name_us);
            ptr::write_unaligned(init_slot as *mut *const u8, init_mem);
        }
        let prev = nt::set_current(self);
        let status = load::call_guest2(cb, self.kmdf.driver_handle, init_slot as u64);
        nt::set_current(prev);
        self.loader_dealloc(init_mem);
        self.loader_dealloc(init_slot);
        if status != 0 {
            return Err(status);
        }
        // Framework PrepareHardware delivery for the newest device.
        if let Some((mem_phys, mem_len, vector, level)) = resources {
            if let Some(dev) = self.kmdf.devices.last().cloned() {
                let prep = dev.evt_prepare_hardware;
                if prep != 0 {
                    let raw = self.build_resource_list(mem_phys, mem_len, vector, level);
                    let translated = self.build_resource_list(mem_phys, mem_len, vector, level);
                    if raw.is_null() || translated.is_null() {
                        return Err(nt::STATUS_NO_MEMORY);
                    }
                    let prev = nt::set_current(self);
                    let status = load::call_guest(prep, &[dev.handle, raw as u64, translated as u64]);
                    nt::set_current(prev);
                    // Lists came from pool_alloc (build_resource_list): free
                    // through the matching pool_free, not loader_dealloc.
                    self.pool_free(raw);
                    self.pool_free(translated);
                    if status != 0 {
                        return Err(status);
                    }
                    self.log.push("KMDF: EvtDevicePrepareHardware done".to_string());
                }
            }
        }
        Ok(())
    }

    /// Deliver an EvtDeviceFileCreate: allocate the subset FILE_OBJECT
    /// ({file name US @0, device handle @8}), build an MJ_CREATE IRP as
    /// the request, and call the guest callback when one is registered.
    /// Returns the file-object token.
    pub fn kmdf_create_file(&mut self, device_name: &str, file_name_us: *const UnicodeString) -> Result<u64, u32> {
        let Some(dev) = self.kmdf.devices.iter().find(|d| d.name == device_name).cloned() else {
            return Err(nt::STATUS_OBJECT_NAME_NOT_FOUND);
        };
        let fileobj = self.loader_alloc(64);
        if fileobj.is_null() {
            return Err(nt::STATUS_NO_MEMORY);
        }
        // SAFETY: fresh loader memory for the subset FILE_OBJECT.
        unsafe {
            ptr::write_bytes(fileobj, 0, 64);
            ptr::write_unaligned(fileobj as *mut *const UnicodeString, file_name_us);
            ptr::write_unaligned(fileobj.add(8) as *mut u64, dev.handle);
        }
        self.kmdf.files.push((fileobj as u64, dev.handle));
        if dev.evt_file_create != 0 {
            let irp = self.new_irp(0, 0);
            let prev = nt::set_current(self);
            load::call_guest(dev.evt_file_create, &[dev.handle, irp as u64, fileobj as u64]);
            nt::set_current(prev);
            let status = self.irp_status(irp, 0);
            self.free_irp(irp);
            if status != 0 {
                self.kmdf.files.retain(|(f, _)| *f != fileobj as u64);
                self.loader_dealloc(fileobj);
                return Err(status);
            }
        }
        Ok(fileobj as u64)
    }

    /// Deliver EvtFileCleanup then EvtFileClose (in that order, like the
    /// framework), run typed-context cleanups for the file object, and
    /// free it.
    pub fn kmdf_close_file(&mut self, file_object: u64) -> Result<(), u32> {
        let Some(&(_, dev_handle)) = self.kmdf.files.iter().find(|(f, _)| *f == file_object) else {
            return Err(nt::STATUS_INVALID_HANDLE);
        };
        let (cleanup_cb, close_cb) = self
            .kmdf
            .devices
            .iter()
            .find(|d| d.handle == dev_handle)
            .map(|d| (d.evt_file_cleanup, d.evt_file_close))
            .unwrap_or((0, 0));
        if cleanup_cb != 0 {
            let prev = nt::set_current(self);
            load::call_guest2(cleanup_cb, file_object, 0);
            nt::set_current(prev);
        }
        if close_cb != 0 {
            let prev = nt::set_current(self);
            load::call_guest2(close_cb, file_object, 0);
            nt::set_current(prev);
        }
        // Context cleanups for this file object (same path as WdfObjectDelete).
        let mut mine: Vec<(u64, u64, u64, u64)> = Vec::new();
        self.kmdf.contexts.retain(|c| {
            if c.0 == file_object {
                mine.push(*c);
                false
            } else {
                true
            }
        });
        for (_, _, ctx, cleanup) in mine {
            if cleanup != 0 {
                let prev = nt::set_current(self);
                load::call_guest2(cleanup, file_object, 0);
                nt::set_current(prev);
            }
            self.loader_dealloc(ctx as *mut u8);
        }
        self.kmdf.files.retain(|(f, _)| *f != file_object);
        self.loader_dealloc(file_object as *mut u8);
        Ok(())
    }
}
