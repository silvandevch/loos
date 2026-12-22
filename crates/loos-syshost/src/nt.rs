//! The LoOS NT host: the slice of `ntoskrnl.exe` a driver actually talks to
//! on day one — device/driver objects, IRPs, pool, symlinks — implemented
//! against LoOS device classes instead of Windows internals.
//!
//! Struct layouts here match the documented x64 NT offsets for the fields
//! the host subset touches (`MajorFunction` at `DRIVER_OBJECT+0x38`,
//! `DeviceExtension` at `DEVICE_OBJECT+0x40`, `IoStatus` at `IRP+0x30`,
//! `SystemBuffer` at `IRP+0x18`, IO_STACK_LOCATION parameters at `+0x08`).
//! Fields outside the subset are zero — drivers that read them directly
//! rather than through imports get zeros today, and the assessment
//! (`crate::pe::assess`) says so via their missing imports.

use crate::dxgk::DxgkState;
use crate::load;
use crate::ndis::NdisState;
use alloc::format;
use alloc::boxed::Box;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::cell::RefCell;
use core::ffi::{c_char, c_void};
use core::ptr;

// NTSTATUS codes (u32; the high bit is the error bit).
pub const STATUS_SUCCESS: u32 = 0x0000_0000;
pub const STATUS_NOT_IMPLEMENTED: u32 = 0xC000_0002;
pub const STATUS_INVALID_PARAMETER: u32 = 0xC000_000D;
pub const STATUS_INVALID_DEVICE_REQUEST: u32 = 0xC000_0010;
pub const STATUS_NO_MEMORY: u32 = 0xC000_0017;
pub const STATUS_OBJECT_NAME_NOT_FOUND: u32 = 0xC000_0034;
pub const STATUS_OBJECT_NAME_COLLISION: u32 = 0xC000_0035;
pub const STATUS_TIMEOUT: u32 = 0x0000_0102;
pub const STATUS_INVALID_HANDLE: u32 = 0xC000_0008;
pub const WAIT_OBJECT_0: u32 = 0x0000_0000;
pub const STATUS_BUFFER_TOO_SMALL: u32 = 0xC000_0023;

/// IRP offsets (real x64 layout, verified against the DDK headers:
/// AssociatedIrp.SystemBuffer@0x18, IoStatus.Status@0x30,
/// IoStatus.Information@0x38, Tail.Overlay.CurrentStackLocation@0xB8).
pub const IRP_SYSTEM_BUFFER_OFF: usize = 0x18;
pub const IRP_IO_STATUS_OFF: usize = 0x30;
pub const IRP_INFORMATION_OFF: usize = 0x38;
/// Tail.Overlay.CurrentStackLocation — where the host stores the current
/// IO_STACK_LOCATION pointer (real drivers read it here directly).
pub const IRP_STACK_PTR_OFF: usize = 0xB8;
/// Size of a host IRP allocation (real sizeof(IRP) is 208; round up).
pub const IRP_BYTES: usize = 0xE0;

/// `UNICODE_STRING` (subset fields at their real offsets).
#[repr(C)]
#[derive(Debug)]
pub struct UnicodeString {
    pub len: u16,
    pub max_len: u16,
    pub buffer: *mut u16,
}

impl UnicodeString {
    /// A UNICODE_STRING over guest-writable UTF-16 chosen by the caller.
    pub const fn empty() -> Self {
        UnicodeString { len: 0, max_len: 0, buffer: ptr::null_mut() }
    }
}

/// Read a `PUNICODE_STRING` into a Rust string (lossy: surrogates → U+FFFD).
/// Field reads are unaligned-tolerant: a guest struct is not obliged to be
/// perfectly aligned.
pub fn unicode_to_string(us: *const UnicodeString) -> String {
    if us.is_null() {
        return String::new();
    }
    // SAFETY: guest contract: us points at a valid UNICODE_STRING.
    let (len, buffer) = unsafe {
        (
            ptr::read_unaligned(us.cast::<u16>()),
            ptr::read_unaligned(us.cast::<u8>().add(core::mem::offset_of!(UnicodeString, buffer)) as *const *mut u16),
        )
    };
    if buffer.is_null() || len == 0 {
        return String::new();
    }
    let n = (len / 2) as usize;
    // SAFETY: buffer holds len/2 UTF-16 units per contract.
    let units = unsafe { core::slice::from_raw_parts(buffer, n.min(1024)) };
    String::from_utf16_lossy(units)
}

/// `DRIVER_EXTENSION` (real layout: DriverObject@0, AddDevice@8,
/// Count@16, ServiceKeyName@24). PnP drivers register `AddDevice` here.
#[repr(C)]
pub struct DriverExtension {
    pub driver_object: *mut DriverObject,
    pub add_device: *mut c_void,
    pub count: u32,
    _pad: u32,
    pub service_key_name: UnicodeString,
}

/// `DRIVER_OBJECT` subset — `MajorFunction` sits at offset `0x38`, exactly
/// as on Windows x64 (28 dispatch slots, then `DriverUnload` at `0x118`).
#[repr(C)]
pub struct DriverObject {
    pub ty: u16,
    pub size: u16,
    pub device_object: *mut DeviceObject,
    pub flags: u32,
    _pad1: u32,
    pub driver_start: *mut c_void,
    pub driver_size: u32,
    _pad2: u32,
    pub driver_section: *mut c_void,
    pub driver_extension: *mut c_void,
    pub major_function: [*mut c_void; 28],
    pub driver_unload: *mut c_void,
}

impl DriverObject {
    fn new() -> Self {
        DriverObject {
            ty: 4, // IO_TYPE_DRIVER
            size: core::mem::size_of::<DriverObject>() as u16,
            device_object: ptr::null_mut(),
            flags: 0,
            _pad1: 0,
            driver_start: ptr::null_mut(),
            driver_size: 0,
            _pad2: 0,
            driver_section: ptr::null_mut(),
            driver_extension: ptr::null_mut(),
            major_function: [default_dispatch as *const () as *mut c_void; 28],
            driver_unload: ptr::null_mut(),
        }
    }
}

/// `DEVICE_OBJECT` subset — `DeviceExtension` at `0x40`, `DeviceType` at
/// `0x48`, as on Windows x64.
#[repr(C)]
pub struct DeviceObject {
    pub ty: u16,
    pub size: u16,
    pub reference_count: u32,
    pub driver_object: *mut DriverObject,
    pub next_device: *mut DeviceObject,
    pub attached_device: *mut DeviceObject,
    pub current_irp: *mut c_void,
    pub timer: *mut c_void,
    pub flags: u32,
    pub characteristics: u32,
    pub vpb: *mut c_void,
    pub device_extension: *mut c_void,
    pub device_type: u32,
    pub stack_size: u8,
    _tail: [u8; 0xF8],
}

impl DeviceObject {
    fn new(driver: *mut DriverObject, ext: *mut c_void, device_type: u32, characteristics: u32) -> Self {
        DeviceObject {
            ty: 3, // IO_TYPE_DEVICE
            size: core::mem::size_of::<DeviceObject>() as u16,
            reference_count: 1,
            driver_object: driver,
            next_device: ptr::null_mut(),
            attached_device: ptr::null_mut(),
            current_irp: ptr::null_mut(),
            timer: ptr::null_mut(),
            flags: 0,
            characteristics,
            vpb: ptr::null_mut(),
            device_extension: ext,
            device_type,
            stack_size: 1,
            _tail: [0; 0xF8],
        }
    }
}

/// IO_STACK_LOCATION (real x64 layout, 72 bytes: parameters at `+0x08`,
/// `FileObject@0x30`, `CompletionRoutine@0x38`, `Context@0x40`).
#[repr(C)]
pub struct IoStackLocation {
    pub major: u8,
    pub minor: u8,
    pub flags: u8,
    pub control: u8,
    _pad0: u32,
    pub output_len: u64,
    pub input_len: u64,
    pub ioctl_code: u32,
    _pad1: u32,
    pub type3_input: *mut c_void,
    _params_tail: [u8; 8],
    pub file_object: *mut c_void,
    pub completion_routine: *mut c_void,
    pub context: *mut c_void,
}

impl IoStackLocation {
    fn new() -> Self {
        IoStackLocation {
            major: 0,
            minor: 0,
            flags: 0,
            control: 0,
            _pad0: 0,
            output_len: 0,
            input_len: 0,
            ioctl_code: 0,
            _pad1: 0,
            type3_input: ptr::null_mut(),
            _params_tail: [0; 8],
            file_object: ptr::null_mut(),
            completion_routine: ptr::null_mut(),
            context: ptr::null_mut(),
        }
    }
}

/// `MDL` subset (NDIS buffer chains walk these).
#[repr(C)]
pub struct Mdl {
    pub next: *mut Mdl,
    pub size: u16,
    pub mdl_flags: u16,
    pub process: *mut c_void,
    pub mapped_system_va: *mut u8,
    pub start_va: *mut u8,
    pub byte_count: u32,
    pub byte_offset: u32,
}

impl Mdl {
    pub fn new(buf: *mut u8, len: usize) -> Self {
        Mdl { next: ptr::null_mut(), size: core::mem::size_of::<Mdl>() as u16, mdl_flags: 0, process: ptr::null_mut(), mapped_system_va: buf, start_va: buf, byte_count: len as u32, byte_offset: 0 }
    }
}

struct DeviceRec {
    name: String,
    obj: Box<DeviceObject>,
    deleted: bool,
}

struct IrpRec {
    irp: *mut u8,
    stack: Box<IoStackLocation>,
    buffer: *mut u8,
    buffer_len: usize,
    completed: bool,
}

struct MmioRec {
    phys: u64,
    size: usize,
    ptr: *mut u8,
}

/// A connected guest interrupt (IoConnectInterrupt).
#[derive(Debug, Clone)]
pub struct IrqRec {
    pub vector: u32,
    pub routine: u64,
    pub service_context: u64,
    pub interrupt_object: u64,
}

/// One registry key in the host's in-memory hive (path normalized to
/// uppercase; values keyed by uppercase name: (type, raw bytes)).
#[derive(Debug, Clone)]
pub struct RegKeyRec {
    pub path: String,
    pub values: Vec<(String, u32, Vec<u8>)>,
}

/// One registered dispatcher object (KEVENT/KMUTEX/KSEMAPHORE/KTIMER) the
/// guest initialized through the Ke* APIs or IoCreate*Event. The host
/// registry is authoritative; the guest-visible `SignalState` (+8) is
/// mirrored for drivers that peek at it.
#[derive(Debug, Clone)]
pub struct SyncRec {
    pub ptr: u64,
    pub kind: SyncKind,
}

#[derive(Debug, Clone)]
pub enum SyncKind {
    Event { sync: bool, signaled: bool },
    Mutex { held: bool },
    Semaphore { count: i32, max: i32 },
    Timer { due_100ns: i64, period_ms: u32, dpc: u64, active: bool, signaled: bool },
}

/// `CM_PARTIAL_RESOURCE_LIST` (real layout: Version@0, Revision@2,
/// Count@4, descriptors@8; descriptor: Type@0, ShareDisposition@1,
/// Flags@2, Memory{Start@8, Length@16} / Interrupt{Level@8, Vector@12}).
pub mod cm_resource {
    pub const TYPE_INTERRUPT: u8 = 2;
    pub const TYPE_MEMORY: u8 = 3;
    pub const DESCRIPTOR_SIZE: usize = 24;
}

/// Snapshot of a host IRP's delivery parameters.
pub(crate) struct IrpInfo {
    pub buffer: *mut u8,
    pub input_len: usize,
    pub output_len: usize,
    pub ioctl_code: u32,
}

/// The host: one loaded driver's world (objects, pool, IRPs, logs) plus
/// the NDIS/DXGK bridge state. Tests own one per driver load.
pub struct NtHost {
    pub log: Vec<String>,
    driver_object: Box<DriverObject>,
    driver_extension: Box<DriverExtension>,
    devices: Vec<DeviceRec>,
    links: Vec<(String, String)>,
    allocs: Vec<(*mut u8, usize)>,
    irps: Vec<IrpRec>,
    buffers: Vec<(*mut u8, usize)>,
    pub unresolved_calls: Vec<String>,
    pub bugcheck: Option<u32>,
    pub ndis: NdisState,
    pub dxgk: DxgkState,
    pub kmdf: crate::kmdf::KmdfState,
    mmio: Vec<MmioRec>,
    pub irqs: Vec<IrqRec>,
    /// Dispatcher objects by guest address (Ke*/IoCreate*Event registry).
    pub sync: Vec<SyncRec>,
    /// The in-memory registry hive (ZwCreateKey/ZwOpenKey/…).
    pub registry: Vec<RegKeyRec>,
    /// Open registry key handles: (token, normalized path).
    pub reg_handles: Vec<(u64, String)>,
    /// In-memory file system for ZwCreateFile & friends: (normalized path, bytes).
    pub fs: Vec<(String, Vec<u8>)>,
    /// Open file handles: (token, normalized path, current position).
    pub file_handles: Vec<(u64, String, u64)>,
    /// Deferred procedure calls by guest address: (dpc, routine, context).
    pub dpc_funcs: Vec<(u64, u64, u64)>,
    /// Queued DPC invocations: (dpc, routine, context, arg1, arg2).
    pub dpc_queue: Vec<(u64, u64, u64, u64, u64)>,
    /// Host clock in 100 ns units (KeQuerySystemTime epoch; starts at 0).
    pub host_time_100ns: i64,
}

impl Default for NtHost {
    fn default() -> Self {
        NtHost::new()
    }
}

impl NtHost {
    /// A fresh host with an empty DRIVER_OBJECT.
    pub fn new() -> Self {
        let mut drv = Box::new(DriverObject::new());
        let mut ext = Box::new(DriverExtension { driver_object: ptr::null_mut(), add_device: ptr::null_mut(), count: 0, _pad: 0, service_key_name: UnicodeString::empty() });
        drv.driver_extension = &*ext as *const DriverExtension as *mut c_void;
        ext.driver_object = &*drv as *const DriverObject as *mut DriverObject;
        NtHost {
            log: Vec::new(),
            driver_object: drv,
            driver_extension: ext,
            devices: Vec::new(),
            links: Vec::new(),
            allocs: Vec::new(),
            irps: Vec::new(),
            buffers: Vec::new(),
            unresolved_calls: Vec::new(),
            bugcheck: None,
            ndis: NdisState::default(),
            dxgk: DxgkState::default(),
            kmdf: crate::kmdf::KmdfState::default(),
            mmio: Vec::new(),
            irqs: Vec::new(),
            sync: Vec::new(),
            registry: Vec::new(),
            reg_handles: Vec::new(),
            fs: Vec::new(),
            file_handles: Vec::new(),
            dpc_funcs: Vec::new(),
            dpc_queue: Vec::new(),
            host_time_100ns: 0,
        }
    }

    /// The driver object `DriverEntry` will receive.
    pub fn driver_object(&mut self) -> *mut DriverObject {
        Box::as_mut(&mut self.driver_object)
    }

    /// Note the image a driver object was loaded from.
    pub fn set_image(&mut self, base: *mut c_void, size: u32) {
        self.driver_object.driver_start = base;
        self.driver_object.driver_size = size;
    }

    fn pool_alloc(&mut self, size: usize) -> *mut u8 {
        let size = size.max(1);
        let layout = alloc::alloc::Layout::from_size_align(size, 16).unwrap();
        // SAFETY: layout is valid; failure handled below.
        let p = unsafe { alloc::alloc::alloc_zeroed(layout) };
        if p.is_null() {
            return ptr::null_mut();
        }
        self.allocs.push((p, size));
        p
    }

    pub(crate) fn pool_free(&mut self, p: *mut u8) {
        if let Some(i) = self.allocs.iter().position(|(a, _)| *a == p) {
            let (_, size) = self.allocs.remove(i);
            let layout = alloc::alloc::Layout::from_size_align(size, 16).unwrap();
            // SAFETY: p came from pool_alloc with this layout.
            unsafe { alloc::alloc::dealloc(p, layout) };
        }
    }

    fn buffer_alloc(&mut self, size: usize) -> *mut u8 {
        let size = size.max(1);
        let layout = alloc::alloc::Layout::from_size_align(size, 16).unwrap();
        let p = unsafe { alloc::alloc::alloc_zeroed(layout) };
        if !p.is_null() {
            self.buffers.push((p, size));
        }
        p
    }

    fn buffer_free(&mut self, p: *mut u8) {
        if let Some(i) = self.buffers.iter().position(|(a, _)| *a == p) {
            let (_, size) = self.buffers.remove(i);
            let layout = alloc::alloc::Layout::from_size_align(size, 16).unwrap();
            unsafe { alloc::alloc::dealloc(p, layout) };
        }
    }

    fn find_device(&self, name: &str) -> Option<*mut DeviceObject> {
        // \DosDevices\X resolves through the symlink table first.
        let target = self.links.iter().find(|(l, _)| l == name).map(|(_, t)| t.clone());
        let want = target.as_deref().unwrap_or(name);
        self.devices.iter().find(|d| !d.deleted && d.name == want).map(|d| d.obj.as_ref() as *const DeviceObject as *mut DeviceObject)
    }

    /// Names of live devices (for logs/tests).
    pub fn device_names(&self) -> Vec<&str> {
        self.devices.iter().filter(|d| !d.deleted).map(|d| d.name.as_str()).collect()
    }

    pub(crate) fn new_irp(&mut self, major: u8, buffer_len: usize) -> *mut u8 {
        let irp = self.buffer_alloc(IRP_BYTES);
        let buf = if buffer_len > 0 { self.buffer_alloc(buffer_len) } else { ptr::null_mut() };
        let mut stack = Box::new(IoStackLocation::new());
        stack.major = major;
        // SAFETY: irp is a fresh zeroed IRP_BYTES allocation.
        unsafe {
            ptr::write_unaligned(irp.add(IRP_SYSTEM_BUFFER_OFF) as *mut *mut u8, buf);
            ptr::write_unaligned(irp.add(IRP_STACK_PTR_OFF) as *mut *mut IoStackLocation, stack.as_mut() as *mut IoStackLocation);
        }
        self.irps.push(IrpRec { irp, stack, buffer: buf, buffer_len, completed: false });
        irp
    }

    pub(crate) fn free_irp(&mut self, irp: *mut u8) {
        if let Some(i) = self.irps.iter().position(|r| r.irp == irp) {
            let rec = self.irps.remove(i);
            if !rec.buffer.is_null() {
                self.buffer_free(rec.buffer);
            }
            self.buffer_free(rec.irp);
        }
    }

    fn irp_complete(&mut self, irp: *mut u8) {
        if let Some(rec) = self.irps.iter_mut().find(|r| r.irp == irp) {
            rec.completed = true;
        }
    }

    /// Open a device by `\Device\…` or `\DosDevices\…` name, delivering an
    /// IRP_MJ_CREATE dispatch first (like a real CreateFile).
    pub fn open_device(&mut self, name: &str) -> Result<*mut DeviceObject, u32> {
        let Some(dev) = self.find_device(name) else { return Err(STATUS_OBJECT_NAME_NOT_FOUND) };
        let irp = self.new_irp(0, 0);
        let dispatch = self.driver_object.major_function[0] as usize;
        let status = if dispatch == default_dispatch_addr() {
            default_dispatch(dev, irp)
        } else {
            let prev = set_current(self);
            let s = load::call_guest2(dispatch as u64, dev as u64, irp as u64);
            set_current(prev);
            s
        };
        let final_status = self.irp_status(irp, status);
        self.free_irp(irp);
        if final_status >> 31 != 0 {
            return Err(final_status);
        }
        Ok(dev)
    }

    pub(crate) fn irp_status(&self, irp: *mut u8, fallback: u32) -> u32 {
        // SAFETY: irp is a host IRP of IRP_BYTES.
        let st = unsafe { ptr::read_unaligned(irp.add(IRP_IO_STATUS_OFF) as *const u32) };
        if st == 0 && fallback != 0 {
            fallback
        } else {
            st
        }
    }

    /// Send a METHOD_BUFFERED device-control request: input and output share
    /// one buffer, exactly as a buffered IOCTL on Windows.
    /// Returns `(NTSTATUS, bytes written into `out`)`.
    pub fn device_control(&mut self, name: &str, code: u32, input: &[u8], out: &mut [u8]) -> (u32, usize) {
        let Some(dev) = self.find_device(name) else { return (STATUS_OBJECT_NAME_NOT_FOUND, 0) };
        let buf_len = input.len().max(out.len());
        let irp = self.new_irp(14, buf_len);
        let sysbuf = self.irp_buffer(irp);
        if !sysbuf.is_null() && !input.is_empty() {
            // SAFETY: sysbuf holds buf_len >= input.len() bytes.
            unsafe { ptr::copy_nonoverlapping(input.as_ptr(), sysbuf, input.len()) };
        }
        {
            let stack = self.irp_stack(irp);
            if !stack.is_null() {
                // SAFETY: stack is the IRP's host IO_STACK_LOCATION.
                unsafe {
                    (*stack).major = 14;
                    (*stack).ioctl_code = code;
                    (*stack).input_len = input.len() as u64;
                    (*stack).output_len = out.len() as u64;
                }
            }
        }
        // KMDF devices deliver IRPs to their queue callback instead of a
        // raw MajorFunction dispatch (the framework owns the IRP there).
        if let Some(kmdf_status) = self.kmdf_deliver_ioctl(dev, irp, code) {
            let final_status = self.irp_status(irp, kmdf_status);
            // SAFETY: irp Information field per contract.
            let info = unsafe { ptr::read_unaligned(irp.add(IRP_INFORMATION_OFF) as *const usize) };
            let n = info.min(out.len());
            if !sysbuf.is_null() && n > 0 {
                // SAFETY: sysbuf holds buf_len >= n bytes.
                unsafe { ptr::copy_nonoverlapping(sysbuf, out.as_mut_ptr(), n) };
            }
            self.free_irp(irp);
            return (final_status, n);
        }
        let dispatch = self.driver_object.major_function[14] as usize;
        let status = if dispatch == default_dispatch_addr() {
            default_dispatch(dev, irp)
        } else {
            let prev = set_current(self);
            let s = load::call_guest2(dispatch as u64, dev as u64, irp as u64);
            set_current(prev);
            s
        };
        let final_status = self.irp_status(irp, status);
        // SAFETY: irp Information field per contract.
        let info = unsafe { ptr::read_unaligned(irp.add(IRP_INFORMATION_OFF) as *const usize) };
        let n = info.min(out.len());
        if !sysbuf.is_null() && n > 0 {
            // SAFETY: sysbuf holds buf_len >= n bytes.
            unsafe { ptr::copy_nonoverlapping(sysbuf, out.as_mut_ptr(), n) };
        }
        self.free_irp(irp);
        (final_status, n)
    }

    /// PnP add: create a PDO named `pdo_name`, then call the guest's
    /// `DriverExtension->AddDevice(driver_object, pdo)` like the PnP manager.
    /// Returns the PDO object the guest FDO attaches to.
    pub fn pnp_add_device(&mut self, pdo_name: &str) -> Result<*mut DeviceObject, u32> {
        let add_device = self.driver_extension.add_device as usize;
        if add_device == 0 {
            return Err(STATUS_INVALID_DEVICE_REQUEST);
        }
        let drv = self.driver_object();
        let (status, pdo) = self.create_device_internal(drv, pdo_name, 0, 0x22, 0);
        if status != 0 {
            return Err(status);
        }
        let prev = set_current(self);
        let status = load::call_guest2(add_device as u64, drv as u64, pdo as u64);
        set_current(prev);
        if status != 0 {
            return Err(status);
        }
        Ok(pdo)
    }

    /// Deliver a PnP START_DEVICE IRP (major 27, minor 0) to the FDO's
    /// dispatch, completing it with the guest's status when unhandled.
    pub fn pnp_start_device(&mut self, fdo_name: &str) -> u32 {
        self.pnp_deliver(fdo_name, 0)
    }

    /// Deliver an IRP_MN_REMOVE_DEVICE IRP (major 27, minor 2): a well
    /// behaved guest detaches (`IoDetachDevice`), disconnects interrupts,
    /// deletes its FDO (`IoDeleteDevice`), and completes the IRP.
    pub fn pnp_remove_device(&mut self, fdo_name: &str) -> u32 {
        self.pnp_deliver(fdo_name, 2)
    }

    fn pnp_deliver(&mut self, fdo_name: &str, minor: u8) -> u32 {
        let Some(dev) = self.find_device(fdo_name) else { return STATUS_OBJECT_NAME_NOT_FOUND };
        let irp = self.new_irp(27, 0);
        {
            let stack = self.irp_stack(irp);
            if !stack.is_null() {
                // SAFETY: host IO_STACK_LOCATION.
                unsafe {
                    (*stack).major = 27;
                    (*stack).minor = minor;
                }
            }
        }
        let dispatch = self.driver_object.major_function[27] as usize;
        let status = if dispatch == default_dispatch_addr() {
            default_dispatch(dev, irp)
        } else {
            let prev = set_current(self);
            let s = load::call_guest2(dispatch as u64, dev as u64, irp as u64);
            set_current(prev);
            s
        };
        let final_status = self.irp_status(irp, status);
        self.free_irp(irp);
        final_status
    }

    /// Build a `CM_PARTIAL_RESOURCE_LIST` (memory BAR + interrupt) in pool
    /// memory for START_DEVICE / PrepareHardware delivery.
    pub fn build_resource_list(&mut self, mem_phys: u64, mem_len: u32, irq_vector: u32, irq_level: u32) -> *mut u8 {
        let list = self.pool_alloc(8 + 2 * cm_resource::DESCRIPTOR_SIZE);
        if list.is_null() {
            return ptr::null_mut();
        }
        // SAFETY: list is fresh pool memory of the computed size.
        unsafe {
            ptr::write_unaligned(list as *mut u16, 1u16); // Version
            ptr::write_unaligned(list.add(2) as *mut u16, 1u16); // Revision
            ptr::write_unaligned(list.add(4) as *mut u32, 2u32); // Count
            // Memory descriptor @8
            *list.add(8) = cm_resource::TYPE_MEMORY;
            ptr::write_unaligned(list.add(16) as *mut u64, mem_phys); // Start @8+8
            ptr::write_unaligned(list.add(24) as *mut u32, mem_len); // Length @8+16
            // Interrupt descriptor @8+24=32
            *list.add(32) = cm_resource::TYPE_INTERRUPT;
            ptr::write_unaligned(list.add(40) as *mut u32, irq_level); // Level @32+8
            ptr::write_unaligned(list.add(44) as *mut u32, irq_vector); // Vector @32+12
        }
        list
    }

    /// Deliver START_DEVICE with a resource list (memory + interrupt):
    /// Parameters.StartDevice.AllocatedResources @stack+8,
    /// AllocatedResourcesTranslated @stack+16 (union overlay).
    pub fn pnp_start_device_with_resources(&mut self, fdo_name: &str, mem_phys: u64, mem_len: u32, irq_vector: u32, irq_level: u32) -> u32 {
        let raw = self.build_resource_list(mem_phys, mem_len, irq_vector, irq_level);
        let translated = self.build_resource_list(mem_phys, mem_len, irq_vector, irq_level);
        if raw.is_null() || translated.is_null() {
            return STATUS_NO_MEMORY;
        }
        let Some(dev) = self.find_device(fdo_name) else { return STATUS_OBJECT_NAME_NOT_FOUND };
        let irp = self.new_irp(27, 0);
        {
            let stack = self.irp_stack(irp);
            if !stack.is_null() {
                // SAFETY: host IO_STACK_LOCATION; union overlays at +8/+16.
                unsafe {
                    (*stack).major = 27;
                    (*stack).minor = 0;
                    ptr::write_unaligned((stack as *mut u8).add(8) as *mut u64, raw as u64);
                    ptr::write_unaligned((stack as *mut u8).add(16) as *mut u64, translated as u64);
                }
            }
        }
        let dispatch = self.driver_object.major_function[27] as usize;
        let status = if dispatch == default_dispatch_addr() {
            default_dispatch(dev, irp)
        } else {
            let prev = set_current(self);
            let s = load::call_guest2(dispatch as u64, dev as u64, irp as u64);
            set_current(prev);
            s
        };
        let final_status = self.irp_status(irp, status);
        self.free_irp(irp);
        self.pool_free(raw);
        self.pool_free(translated);
        final_status
    }

    /// Raise a connected interrupt: call every guest ISR registered for
    /// `vector` until one returns TRUE (handled). Returns handlers invoked.
    pub fn trigger_interrupt(&mut self, vector: u32) -> usize {
        let handlers: Vec<IrqRec> = self.irqs.iter().filter(|r| r.vector == vector).cloned().collect();
        let mut invoked = 0;
        for rec in &handlers {
            let prev = set_current(self);
            let handled = load::call_guest2(rec.routine, rec.interrupt_object, rec.service_context);
            set_current(prev);
            invoked += 1;
            if handled & 0xff != 0 {
                break;
            }
        }
        invoked
    }

    /// Advance the host clock by `ms` milliseconds, expiring due timers:
    /// each signals its KTIMER object and enqueues its DPC (coalesced per
    /// DPC, like real hardware). Periodic timers re-arm. DPCs themselves
    /// run only via [`run_dpcs`](Self::run_dpcs).
    pub fn advance_time_ms(&mut self, ms: u64) {
        self.advance_time_100ns((ms * 10_000) as i64);
    }

    /// Advance the host clock by `delta` 100 ns units (see `advance_time_ms`).
    pub fn advance_time_100ns(&mut self, delta: i64) {
        self.host_time_100ns = self.host_time_100ns.saturating_add(delta);
        let now = self.host_time_100ns;
        let mut fired: Vec<(u64, u64)> = Vec::new();
        for rec in self.sync.iter_mut() {
            if let SyncKind::Timer { due_100ns, period_ms, dpc, active, signaled } = &mut rec.kind {
                if *active && *due_100ns <= now {
                    *signaled = true;
                    fired.push((rec.ptr, *dpc));
                    if *period_ms > 0 {
                        let p = (*period_ms as i64) * 10_000;
                        while *due_100ns <= now {
                            *due_100ns += p;
                        }
                    } else {
                        *active = false;
                    }
                }
            }
        }
        for (obj, dpc) in fired {
            write_signal_state(obj, 1);
            self.queue_dpc(dpc, 0, 0);
        }
    }

    /// Enqueue a DPC invocation by guest DPC-object address (no-op when
    /// the DPC was never initialized, or is already queued).
    pub fn queue_dpc(&mut self, dpc: u64, arg1: u64, arg2: u64) {
        if dpc == 0 || self.dpc_queue.iter().any(|(p, ..)| *p == dpc) {
            return;
        }
        if let Some(&(_, routine, ctx)) = self.dpc_funcs.iter().find(|(p, ..)| *p == dpc) {
            self.dpc_queue.push((dpc, routine, ctx, arg1, arg2));
        }
    }

    /// Run queued DPCs (guest `PKDEFERRED_ROUTINE(dpc, ctx, arg1, arg2)`)
    /// until the queue drains, including DPCs queued by DPCs. Returns the
    /// number executed.
    pub fn run_dpcs(&mut self) -> usize {
        let mut ran = 0;
        while ran < 10_000 {
            if self.dpc_queue.is_empty() {
                break;
            }
            let batch: Vec<_> = core::mem::take(&mut self.dpc_queue);
            for (dpc, routine, ctx, a1, a2) in batch {
                let prev = set_current(self);
                if routine == crate::kmdf::kmdf_timer_marker() {
                    // KMDF timer expiry: direct SysV call into the KMDF shim,
                    // which calls the guest EvtTimerFunc properly.
                    type DirectFn = extern "C" fn(u64);
                    let f: DirectFn = unsafe { core::mem::transmute(routine as usize) };
                    f(ctx);
                } else {
                    load::call_guest4(routine, dpc, ctx, a1, a2);
                }
                set_current(prev);
                ran += 1;
            }
        }
        ran
    }

    /// Pre-seed a REG_DWORD value (test/boot API: the hive a driver reads
    /// at START_DEVICE). Creates the key path if needed.
    pub fn reg_set_dword(&mut self, path: &str, name: &str, v: u32) {
        self.reg_set_value(path, name, 4, &v.to_le_bytes());
    }

    /// Pre-seed a REG_SZ value (UTF-16LE + NUL, like the real store).
    pub fn reg_set_sz(&mut self, path: &str, name: &str, v: &str) {
        let mut b: Vec<u8> = v.encode_utf16().flat_map(|c| c.to_le_bytes()).collect();
        b.extend_from_slice(&[0, 0]);
        self.reg_set_value(path, name, 1, &b);
    }

    pub fn reg_set_value(&mut self, path: &str, name: &str, ty: u32, data: &[u8]) {
        let (path, name) = (reg_norm(path), reg_norm(name));
        let idx = match self.registry.iter().position(|k| k.path == path) {
            Some(i) => i,
            None => {
                self.registry.push(RegKeyRec { path: path.clone(), values: Vec::new() });
                self.registry.len() - 1
            }
        };
        let rec = &mut self.registry[idx];
        match rec.values.iter_mut().find(|(n, _, _)| *n == name) {
            Some(e) => {
                e.1 = ty;
                e.2 = data.to_vec();
            }
            None => rec.values.push((name, ty, data.to_vec())),
        }
    }

    /// Read a seeded value back (test assertions).
    pub fn reg_get_value(&self, path: &str, name: &str) -> Option<(u32, Vec<u8>)> {
        let (p, n) = (reg_norm(path), reg_norm(name));
        self.registry.iter().find(|k| k.path == p)?.values.iter().find(|(vn, _, _)| *vn == n).map(|(_, t, d)| (*t, d.clone()))
    }

    /// Seed a file in the host FS (test/boot API). Paths are normalized
    /// like the registry (uppercase; `\??\`/`\DosDevices\` prefixes stripped).
    pub fn fs_seed(&mut self, path: &str, bytes: &[u8]) {
        let p = fs_norm_path(path);
        match self.fs.iter_mut().find(|(f, _)| *f == p) {
            Some(e) => e.1 = bytes.to_vec(),
            None => self.fs.push((p, bytes.to_vec())),
        }
    }

    /// Read a seeded file back (test assertions).
    pub fn fs_read(&self, path: &str) -> Option<&[u8]> {
        let p = fs_norm_path(path);
        self.fs.iter().find(|(f, _)| *f == p).map(|(_, b)| b.as_slice())
    }

    fn fs_path_from_attrs(&self, attrs: *const u8) -> Result<String, u32> {
        if attrs.is_null() {
            return Err(STATUS_INVALID_PARAMETER);
        }
        // SAFETY: guest OBJECT_ATTRIBUTES (RootDirectory@8, ObjectName@16).
        let (root, name_us) = unsafe {
            (
                ptr::read_unaligned(attrs.add(8) as *const u64),
                ptr::read_unaligned(attrs.add(16) as *const *const UnicodeString),
            )
        };
        if name_us.is_null() {
            return Err(STATUS_INVALID_PARAMETER);
        }
        let name = unicode_to_string(name_us);
        let full = if root != 0 {
            match self.file_handles.iter().find(|(t, _, _)| *t == root) {
                Some((_, base, _)) => {
                    let dir = base.rsplit_once('\\').map(|(d, _)| d).unwrap_or("");
                    format!("{}\\{}", dir, name)
                }
                None => return Err(STATUS_INVALID_HANDLE),
            }
        } else {
            name
        };
        Ok(fs_norm_path(&full))
    }

    /// Deliver IRP_MJ_CREATE to a device's dispatch with a subset
    /// FILE_OBJECT in the stack location (FsContext@24 zeroed for the
    /// driver to claim; FileName inline at +112). Returns the file object.
    pub fn nt_open_file(&mut self, device_name: &str, file_name_us: *const UnicodeString) -> Result<u64, u32> {
        let Some(dev) = self.find_device(device_name) else {
            return Err(STATUS_OBJECT_NAME_NOT_FOUND);
        };
        let fo = self.pool_alloc(256);
        if fo.is_null() {
            return Err(STATUS_NO_MEMORY);
        }
        // SAFETY: fresh zeroed pool memory; inline UNICODE_STRING at +112.
        unsafe {
            ptr::write_unaligned(fo.add(112) as *mut u16, (*file_name_us).len);
            ptr::write_unaligned(fo.add(114) as *mut u16, (*file_name_us).max_len);
            ptr::write_unaligned(fo.add(120) as *mut *const u16, (*file_name_us).buffer);
        }
        let irp = self.new_irp(0, 0);
        let stack = self.irp_stack(irp);
        if !stack.is_null() {
            // SAFETY: host IO_STACK_LOCATION.
            unsafe { (*stack).file_object = fo as *mut c_void };
        }
        let dispatch = self.driver_object.major_function[0] as usize;
        let status = if dispatch == default_dispatch_addr() {
            0
        } else {
            let prev = set_current(self);
            let s = load::call_guest2(dispatch as u64, dev as u64, irp as u64);
            set_current(prev);
            s
        };
        let final_status = self.irp_status(irp, status);
        self.free_irp(irp);
        if final_status != 0 {
            self.pool_free(fo);
            return Err(final_status);
        }
        Ok(fo as u64)
    }

    /// Deliver IRP_MJ_CLOSE for an nt_open_file file object, then free it.
    pub fn nt_close_file(&mut self, file_object: u64) -> Result<(), u32> {
        if file_object == 0 {
            return Err(STATUS_INVALID_HANDLE);
        }
        // The owning device is the one whose dispatch created it; for the
        // close we need any live device with a CREATE dispatch — use the
        // first non-deleted device (single-driver host).
        let dev = self.devices.iter().find(|d| !d.deleted).map(|d| d.obj.as_ref() as *const DeviceObject as *mut DeviceObject);
        let Some(dev) = dev else { return Err(STATUS_OBJECT_NAME_NOT_FOUND) };
        let irp = self.new_irp(2, 0);
        let stack = self.irp_stack(irp);
        if !stack.is_null() {
            // SAFETY: host IO_STACK_LOCATION.
            unsafe { (*stack).file_object = file_object as *mut c_void };
        }
        let dispatch = self.driver_object.major_function[2] as usize;
        if dispatch != default_dispatch_addr() {
            let prev = set_current(self);
            load::call_guest2(dispatch as u64, dev as u64, irp as u64);
            set_current(prev);
        }
        self.free_irp(irp);
        self.pool_free(file_object as *mut u8);
        Ok(())
    }

    fn reg_path_from_attrs(&self, attrs: *const u8) -> Result<String, u32> {
        if attrs.is_null() {
            return Err(STATUS_INVALID_PARAMETER);
        }
        // SAFETY: guest OBJECT_ATTRIBUTES (RootDirectory@8, ObjectName@16).
        let (root, name_us) = unsafe {
            (
                ptr::read_unaligned(attrs.add(8) as *const u64),
                ptr::read_unaligned(attrs.add(16) as *const *const UnicodeString),
            )
        };
        if name_us.is_null() {
            return Err(STATUS_INVALID_PARAMETER);
        }
        let name = unicode_to_string(name_us);
        let full = if root != 0 {
            match self.reg_handles.iter().find(|(h, _)| *h == root) {
                Some((_, base)) => format!("{}\\{}", base.trim_end_matches('\\'), name),
                None => return Err(STATUS_INVALID_HANDLE),
            }
        } else {
            name
        };
        Ok(reg_norm(&full))
    }

    fn reg_open_handle(&mut self, path: String) -> *mut u8 {
        let tok = self.pool_alloc(16);
        if !tok.is_null() {
            self.reg_handles.push((tok as u64, path));
        }
        tok
    }

    /// Pre-create an MMIO aperture at `phys` (test/boot API: poke device
    /// registers before the guest maps them with MmMapIoSpace).
    pub fn mmio_pre_map(&mut self, phys: u64, size: usize) -> *mut u8 {
        if let Some(rec) = self.mmio.iter().find(|r| r.phys == phys) {
            return rec.ptr;
        }
        let ptr = self.pool_alloc(size.max(1));
        if !ptr.is_null() {
            self.mmio.push(MmioRec { phys, size, ptr });
        }
        ptr
    }

    /// Attach an existing mapping (for example the kernel's identity-mapped
    /// real device BAR) as the aperture for a physical range. The host does
    /// not own or free the pointer.
    ///
    /// # Safety
    /// `ptr` must remain valid for `size` bytes for as long as this host lives.
    pub unsafe fn mmio_attach(&mut self, phys: u64, size: usize, ptr: *mut u8) {
        if ptr.is_null() || size == 0 {
            return;
        }
        if self.mmio.iter().any(|r| r.phys == phys || (phys >= r.phys && phys < r.phys + r.size as u64)) {
            return;
        }
        self.mmio.push(MmioRec { phys, size, ptr });
    }

    /// True when the guest registered a PnP AddDevice callback.
    pub fn has_add_device(&self) -> bool {
        !self.driver_extension.add_device.is_null()
    }

    /// Call the guest's DriverUnload callback, if any.
    pub fn unload_driver(&mut self) {
        let unload = self.driver_object.driver_unload as usize;
        if unload == 0 {
            return;
        }
        let drv = self.driver_object();
        let prev = set_current(self);
        let _ = crate::load::call_guest(unload as u64, &[drv as u64]);
        set_current(prev);
    }

    /// Write bytes into an MMIO aperture by physical address.
    pub fn mmio_write(&mut self, phys: u64, data: &[u8]) -> bool {
        let Some(rec) = self.mmio.iter().find(|r| phys >= r.phys && phys < r.phys + r.size as u64) else { return false };
        let off = (phys - rec.phys) as usize;
        let n = data.len().min(rec.size - off);
        // SAFETY: rec.ptr is a live mapping.
        unsafe { ptr::copy_nonoverlapping(data.as_ptr(), rec.ptr.add(off), n) };
        true
    }

    fn irp_buffer(&self, irp: *mut u8) -> *mut u8 {
        // SAFETY: host IRP.
        unsafe { ptr::read_unaligned(irp.add(IRP_SYSTEM_BUFFER_OFF) as *const *mut u8) }
    }

    fn irp_stack(&self, irp: *mut u8) -> *mut IoStackLocation {
        // SAFETY: host IRP.
        unsafe { ptr::read_unaligned(irp.add(IRP_STACK_PTR_OFF) as *const *mut IoStackLocation) }
    }

    /// Whether the host's current IRP (set around a dispatch) has a stack.
    pub fn log_line(&mut self, line: String) {
        self.log.push(line);
    }

    /// Record an MMIO mapping made through the pool (NDIS MmMapIoSpace).
    pub(crate) fn mmio_push(&mut self, phys: u64, size: usize, ptr: *mut u8) {
        self.mmio.push(MmioRec { phys, size, ptr });
    }

    /// Drop an MMIO mapping by virtual address.
    pub(crate) fn mmio_unmap(&mut self, va: *mut u8) {
        if let Some(i) = self.mmio.iter().position(|r| r.ptr == va) {
            self.mmio.remove(i);
            self.pool_free(va);
        }
    }

    /// Read bytes from an `MmMapIoSpace` mapping by physical address
    /// (host tests and bridges inspect apertures through this).
    pub fn mmio_read(&self, phys: u64, out: &mut [u8]) -> bool {
        let Some(rec) = self.mmio.iter().find(|r| phys >= r.phys && phys < r.phys + r.size as u64) else { return false };
        let off = (phys - rec.phys) as usize;
        let n = out.len().min(rec.size - off);
        // SAFETY: rec.ptr is a live mapping of rec.size bytes.
        unsafe { ptr::copy_nonoverlapping(rec.ptr.add(off), out.as_mut_ptr(), n) };
        true
    }

    /// Pool allocation for the loader (registry path strings etc.).
    pub fn loader_alloc(&mut self, size: usize) -> *mut u8 {
        self.pool_alloc(size)
    }

    /// Free a loader/pool allocation made through `loader_alloc`.
    pub fn loader_dealloc(&mut self, p: *mut u8) {
        self.pool_free(p);
    }

    /// Create a device object (shared by `IoCreateDevice` and KMDF).
    pub(crate) fn create_device_internal(&mut self, driver: *mut DriverObject, name: &str, ext_size: u32, device_type: u32, characteristics: u32) -> (u32, *mut DeviceObject) {
        if !name.is_empty() && self.devices.iter().any(|d| !d.deleted && d.name == name) {
            return (STATUS_OBJECT_NAME_COLLISION, ptr::null_mut());
        }
        let ext = if ext_size > 0 { self.pool_alloc(ext_size as usize) } else { ptr::null_mut() };
        let mut obj = Box::new(DeviceObject::new(driver, ext as *mut c_void, device_type, characteristics));
        obj.stack_size = 1;
        let obj_ptr = obj.as_mut() as *mut DeviceObject;
        // Append to the driver object's device list (via next_device).
        unsafe {
            if (*driver).device_object.is_null() {
                (*driver).device_object = obj_ptr;
            } else {
                let mut tail = (*driver).device_object;
                while !(*tail).next_device.is_null() {
                    tail = (*tail).next_device;
                }
                (*tail).next_device = obj_ptr;
            }
        }
        self.devices.push(DeviceRec { name: name.to_string(), obj, deleted: false });
        (STATUS_SUCCESS, obj_ptr)
    }

    /// Create a symbolic link (shared by `IoCreateSymbolicLink` and KMDF).
    pub(crate) fn create_symbolic_link(&mut self, link: &str, target: &str) -> u32 {
        if self.links.iter().any(|(l, _)| l == link) {
            return STATUS_OBJECT_NAME_COLLISION;
        }
        self.links.push((link.to_string(), target.to_string()));
        STATUS_SUCCESS
    }

    /// Delete a device by object pointer (shared by `IoDeleteDevice`/KMDF).
    pub(crate) fn delete_device_internal(&mut self, obj: *mut DeviceObject) {
        if let Some(rec) = self.devices.iter_mut().find(|d| d.obj.as_ref() as *const DeviceObject == obj) {
            rec.deleted = true;
        }
    }

    /// Mark a host IRP completed (KMDF request completion).
    pub(crate) fn irp_complete_pub(&mut self, irp: *mut u8) {
        self.irp_complete(irp);
    }

    /// Snapshot of a host IRP's delivery parameters (KMDF retrieve APIs).
    pub(crate) fn irp_rec_pub(&self, irp: *mut u8) -> Option<IrpInfo> {
        let rec = self.irps.iter().find(|r| r.irp == irp)?;
        Some(IrpInfo { buffer: rec.buffer, input_len: rec.stack.input_len as usize, output_len: rec.stack.output_len as usize, ioctl_code: rec.stack.ioctl_code })
    }
}

impl Drop for NtHost {
    fn drop(&mut self) {
        for (p, size) in self.allocs.drain(..) {
            let layout = alloc::alloc::Layout::from_size_align(size, 16).unwrap();
            // SAFETY: tracked pool allocations.
            unsafe { alloc::alloc::dealloc(p, layout) };
        }
        for (p, size) in self.buffers.drain(..) {
            let layout = alloc::alloc::Layout::from_size_align(size, 16).unwrap();
            unsafe { alloc::alloc::dealloc(p, layout) };
        }
    }
}

/// The host the guest is currently executing against (import thunks land
/// here). Host: thread-local (parallel tests stay isolated). Kernel: a
/// single BSP-owned slot, like the sound card state in kffi.
#[cfg(not(target_os = "none"))]
thread_local! {
    pub static CURRENT: RefCell<*mut NtHost> = const { RefCell::<*mut NtHost>::new(ptr::null_mut()) };
}

#[cfg(target_os = "none")]
struct CurrentSlot(core::cell::UnsafeCell<*mut NtHost>);

// SAFETY: only touched from the BSP main loop / driver calls.
#[cfg(target_os = "none")]
unsafe impl Sync for CurrentSlot {}
#[cfg(target_os = "none")]
static CURRENT_KERNEL: CurrentSlot = CurrentSlot(core::cell::UnsafeCell::new(ptr::null_mut()));

/// Run `f` against the current host, if a guest call is in flight.
pub fn with_host<R>(f: impl FnOnce(&mut NtHost) -> R) -> Option<R> {
    #[cfg(not(target_os = "none"))]
    {
        CURRENT.with(|h| {
            let p = *h.borrow();
            if p.is_null() {
                None
            } else {
                // SAFETY: the caller set CURRENT to a live NtHost for this call.
                Some(f(unsafe { &mut *p }))
            }
        })
    }
    #[cfg(target_os = "none")]
    {
        // SAFETY: BSP-only slot, set around every guest call.
        let p = unsafe { *CURRENT_KERNEL.0.get() };
        if p.is_null() {
            None
        } else {
            // SAFETY: as above.
            Some(f(unsafe { &mut *p }))
        }
    }
}

/// Install `h` as the current host (returns the previous pointer).
pub fn set_current(h: *mut NtHost) -> *mut NtHost {
    #[cfg(not(target_os = "none"))]
    {
        CURRENT.with(|c| c.replace(h))
    }
    #[cfg(target_os = "none")]
    {
        // SAFETY: BSP-only slot.
        let old = unsafe { *CURRENT_KERNEL.0.get() };
        unsafe { *CURRENT_KERNEL.0.get() = h };
        old
    }
}

// ------------------------------------------------------------------ imports
// All import functions use the SysV signature Rust gives them on the host;
// the loader's MS→SysV thunks (load.rs) translate guest calls. MS x64
// argument registers rcx/rdx/r8/r9 become rdi/rsi/rdx/rcx, stack args
// beyond the fourth ride the thunk's stack shuffle.

/// Address installed in every MajorFunction slot a driver did not set.
/// The host checks for this sentinel before calling a dispatch, so guest
/// code never calls this SysV-ABI function with MS-ABI registers.
pub(crate) fn default_dispatch_addr() -> usize {
    default_dispatch as *const () as usize
}

fn default_dispatch(_dev: *mut DeviceObject, irp: *mut u8) -> u32 {
    // A driver with no handler for this major function: complete the IRP
    // successfully would lie, so report STATUS_INVALID_DEVICE_REQUEST.
    let _ = with_host(|h| {
        if !irp.is_null() {
            // SAFETY: host IRP.
            unsafe {
                ptr::write_unaligned(irp.add(IRP_IO_STATUS_OFF) as *mut u32, STATUS_INVALID_DEVICE_REQUEST);
                ptr::write_unaligned(irp.add(IRP_INFORMATION_OFF) as *mut usize, 0);
            }
            h.irp_complete(irp);
        }
    });
    STATUS_INVALID_DEVICE_REQUEST
}

extern "C" fn io_create_device(
    driver: *mut DriverObject,
    ext_size: u32,
    name: *mut UnicodeString,
    device_type: u32,
    characteristics: u32,
    _exclusive: u8,
    out: *mut *mut DeviceObject,
) -> u32 {
    if driver.is_null() || out.is_null() {
        return STATUS_INVALID_PARAMETER;
    }
    let Some(r) = with_host(|h| {
        let dev_name = unicode_to_string(name);
        let (status, obj_ptr) = h.create_device_internal(driver, &dev_name, ext_size, device_type, characteristics);
        if status == 0 && !out.is_null() {
            // SAFETY: guest provides a writable out pointer.
            unsafe { *out = obj_ptr };
        }
        status
    }) else {
        return STATUS_NOT_IMPLEMENTED;
    };
    r
}

extern "C" fn io_delete_device(device: *mut DeviceObject) -> u32 {
    let Some(r) = with_host(|h| {
        if let Some(rec) = h.devices.iter_mut().find(|d| d.obj.as_ref() as *const DeviceObject == device) {
            rec.deleted = true;
            h.log.push(alloc::format!("IoDeleteDevice({})", rec.name));
        }
        STATUS_SUCCESS
    }) else {
        return STATUS_NOT_IMPLEMENTED;
    };
    r
}

extern "C" fn io_create_symbolic_link(link: *mut UnicodeString, target: *mut UnicodeString) -> u32 {
    let Some(r) = with_host(|h| {
        let (l, t) = (unicode_to_string(link), unicode_to_string(target));
        if h.links.iter().any(|(x, _)| *x == l) {
            return STATUS_OBJECT_NAME_COLLISION;
        }
        h.links.push((l, t));
        STATUS_SUCCESS
    }) else {
        return STATUS_NOT_IMPLEMENTED;
    };
    r
}

extern "C" fn io_connect_interrupt(out: *mut *mut u8, routine: usize, service_context: usize, _spinlock: usize, vector: u32) -> u32 {
    let Some(r) = with_host(|h| {
        if out.is_null() || routine == 0 {
            return STATUS_INVALID_PARAMETER;
        }
        let obj = h.pool_alloc(64);
        if obj.is_null() {
            return STATUS_NO_MEMORY;
        }
        // SAFETY: guest out pointer per contract; vector stored at +0x28 (subset KINTERRUPT head).
        unsafe {
            ptr::write_unaligned(obj.add(0x28) as *mut u32, vector);
            *out = obj;
        }
        h.irqs.push(IrqRec { vector, routine: routine as u64, service_context: service_context as u64, interrupt_object: obj as u64 });
        STATUS_SUCCESS
    }) else {
        return STATUS_NOT_IMPLEMENTED;
    };
    r
}

extern "C" fn io_disconnect_interrupt(interrupt_object: *mut u8) {
    let _ = with_host(|h| {
        h.irqs.retain(|r| r.interrupt_object != interrupt_object as u64);
    });
}

/// Mirror a dispatcher object's SignalState (+8) into guest memory.
fn write_signal_state(ptr: u64, v: i32) {
    if ptr != 0 {
        // SAFETY: dispatcher objects are guest-owned structs; +8 is SignalState.
        unsafe { ptr::write_unaligned((ptr as *mut u8).add(8) as *mut i32, v) };
    }
}

fn sync_register(h: &mut NtHost, ptr: u64, kind: SyncKind) {
    if let Some(rec) = h.sync.iter_mut().find(|r| r.ptr == ptr) {
        rec.kind = kind;
    } else {
        h.sync.push(SyncRec { ptr, kind });
    }
}

extern "C" fn ke_initialize_event(event: *mut c_void, event_type: u8, initial_state: u8) {
    let _ = with_host(|h| {
        let signaled = initial_state != 0;
        sync_register(h, event as u64, SyncKind::Event { sync: event_type != 0, signaled });
        write_signal_state(event as u64, signaled as i32);
    });
}

extern "C" fn ke_set_event(event: *mut c_void, _increment: i32, _wait: u8) -> i32 {
    with_host(|h| {
        if let Some(rec) = h.sync.iter_mut().find(|r| r.ptr == event as u64) {
            if let SyncKind::Event { signaled, .. } = &mut rec.kind {
                let prev = *signaled as i32;
                *signaled = true;
                write_signal_state(rec.ptr, 1);
                return prev;
            }
        }
        0
    })
    .unwrap_or(0)
}

extern "C" fn ke_reset_event(event: *mut c_void) -> u8 {
    with_host(|h| {
        if let Some(rec) = h.sync.iter_mut().find(|r| r.ptr == event as u64) {
            if let SyncKind::Event { signaled, .. } = &mut rec.kind {
                let prev = *signaled;
                *signaled = false;
                write_signal_state(rec.ptr, 0);
                return prev as u8;
            }
        }
        0
    })
    .unwrap_or(0)
}

extern "C" fn ke_clear_event(event: *mut c_void) -> i32 {
    ke_reset_event(event) as i32
}

/// Wait on a dispatcher object. The host is single-threaded: an object
/// that is ready returns immediately (consuming synchronization events /
/// semaphore counts / mutex ownership as the kernel would); anything
/// else returns STATUS_TIMEOUT instead of blocking — including "infinite"
/// waits, which the host cannot honor. Tests signal before waiting.
extern "C" fn ke_wait_for_single_object(obj: *mut c_void, _wait_mode: u8, _alertable: u8, _timeout: *const i64) -> u32 {
    let Some(r) = with_host(|h| {
        let Some(rec) = h.sync.iter_mut().find(|r| r.ptr == obj as u64) else {
            return STATUS_INVALID_HANDLE;
        };
        match &mut rec.kind {
            SyncKind::Event { sync, signaled } => {
                if !*signaled {
                    return STATUS_TIMEOUT;
                }
                if *sync {
                    *signaled = false;
                    write_signal_state(rec.ptr, 0);
                }
                WAIT_OBJECT_0
            }
            SyncKind::Mutex { held } => {
                if *held {
                    return STATUS_TIMEOUT;
                }
                *held = true;
                write_signal_state(rec.ptr, 1);
                WAIT_OBJECT_0
            }
            SyncKind::Semaphore { count, .. } => {
                if *count <= 0 {
                    return STATUS_TIMEOUT;
                }
                *count -= 1;
                let c = *count;
                write_signal_state(rec.ptr, c);
                WAIT_OBJECT_0
            }
            SyncKind::Timer { signaled, .. } => {
                if *signaled { WAIT_OBJECT_0 } else { STATUS_TIMEOUT }
            }
        }
    }) else {
        return STATUS_NOT_IMPLEMENTED;
    };
    r
}

extern "C" fn ke_initialize_mutex(mutex: *mut c_void, _level: u32) {
    let _ = with_host(|h| {
        sync_register(h, mutex as u64, SyncKind::Mutex { held: false });
        write_signal_state(mutex as u64, 1); // a free mutex is signaled
    });
}

extern "C" fn ke_release_mutex(mutex: *mut c_void, _wait: u8) -> i32 {
    with_host(|h| {
        if let Some(rec) = h.sync.iter_mut().find(|r| r.ptr == mutex as u64) {
            if let SyncKind::Mutex { held } = &mut rec.kind {
                let prev = *held as i32;
                *held = false;
                write_signal_state(rec.ptr, 0);
                return prev;
            }
        }
        0
    })
    .unwrap_or(0)
}

extern "C" fn ke_initialize_semaphore(sem: *mut c_void, initial_count: i32, max_count: i32) {
    let _ = with_host(|h| {
        let count = initial_count.max(0);
        sync_register(h, sem as u64, SyncKind::Semaphore { count, max: max_count.max(count) });
        write_signal_state(sem as u64, count);
    });
}

extern "C" fn ke_release_semaphore(sem: *mut c_void, increment: i32, _wait: u8) -> i32 {
    with_host(|h| {
        if let Some(rec) = h.sync.iter_mut().find(|r| r.ptr == sem as u64) {
            if let SyncKind::Semaphore { count, max } = &mut rec.kind {
                let prev = *count;
                *count = (*count + increment.max(0)).min(*max);
                let c = *count;
                write_signal_state(rec.ptr, c);
                return prev;
            }
        }
        0
    })
    .unwrap_or(0)
}

extern "C" fn ke_initialize_timer(timer: *mut c_void) {
    let _ = with_host(|h| {
        sync_register(
            h,
            timer as u64,
            SyncKind::Timer { due_100ns: 0, period_ms: 0, dpc: 0, active: false, signaled: false },
        );
    });
}

fn ke_arm_timer(timer: *mut c_void, due_time: *const i64, period_ms: u32, dpc: *mut c_void) -> u8 {
    with_host(|h| {
        if timer.is_null() || due_time.is_null() {
            return 0;
        }
        // SAFETY: guest passes a valid LARGE_INTEGER due time.
        let v = unsafe { ptr::read_unaligned(due_time) };
        let due = if v < 0 { h.host_time_100ns.saturating_sub(v) } else { v };
        let was = if let Some(rec) = h.sync.iter_mut().find(|r| r.ptr == timer as u64) {
            if let SyncKind::Timer { due_100ns, period_ms: p, dpc: d, active, signaled } = &mut rec.kind {
                let was = *active as u8;
                *due_100ns = due;
                *p = period_ms;
                *d = dpc as u64;
                *active = true;
                *signaled = false;
                write_signal_state(rec.ptr, 0);
                was
            } else {
                0
            }
        } else {
            sync_register(
                h,
                timer as u64,
                SyncKind::Timer { due_100ns: due, period_ms, dpc: dpc as u64, active: true, signaled: false },
            );
            0
        };
        was
    })
    .unwrap_or(0)
}

extern "C" fn ke_set_timer(timer: *mut c_void, due_time: *const i64, dpc: *mut c_void) -> u8 {
    ke_arm_timer(timer, due_time, 0, dpc)
}

extern "C" fn ke_set_timer_ex(timer: *mut c_void, due_time: *const i64, period_ms: i32, dpc: *mut c_void) -> u8 {
    ke_arm_timer(timer, due_time, period_ms.max(0) as u32, dpc)
}

extern "C" fn ke_cancel_timer(timer: *mut c_void) -> u8 {
    with_host(|h| {
        if let Some(rec) = h.sync.iter_mut().find(|r| r.ptr == timer as u64) {
            if let SyncKind::Timer { active, signaled, .. } = &mut rec.kind {
                let was = *active as u8;
                *active = false;
                *signaled = false;
                write_signal_state(rec.ptr, 0);
                return was;
            }
        }
        0
    })
    .unwrap_or(0)
}

extern "C" fn ke_initialize_dpc(dpc: *mut c_void, routine: usize, context: usize) {
    let _ = with_host(|h| {
        if let Some(e) = h.dpc_funcs.iter_mut().find(|(p, ..)| *p == dpc as u64) {
            e.1 = routine as u64;
            e.2 = context as u64;
        } else {
            h.dpc_funcs.push((dpc as u64, routine as u64, context as u64));
        }
    });
}

extern "C" fn ke_insert_queue_dpc(dpc: *mut c_void, arg1: usize, arg2: usize) -> u8 {
    with_host(|h| {
        let before = h.dpc_queue.len();
        h.queue_dpc(dpc as u64, arg1 as u64, arg2 as u64);
        (h.dpc_queue.len() > before) as u8
    })
    .unwrap_or(0)
}

extern "C" fn ke_remove_queue_dpc(dpc: *mut c_void) -> u8 {
    with_host(|h| {
        let before = h.dpc_queue.len();
        h.dpc_queue.retain(|(p, ..)| *p != dpc as u64);
        (h.dpc_queue.len() != before) as u8
    })
    .unwrap_or(0)
}

extern "C" fn ke_flush_queued_dpcs() {
    let _ = with_host(|h| {
        h.run_dpcs();
    });
}

fn io_create_event(out: *mut *mut c_void, _sec: *mut c_void, _name: *const c_void, initial: u8, sync: bool) -> u32 {
    let Some(r) = with_host(|h| {
        if out.is_null() {
            return STATUS_INVALID_PARAMETER;
        }
        let obj = h.pool_alloc(48);
        if obj.is_null() {
            return STATUS_NO_MEMORY;
        }
        let signaled = initial != 0;
        sync_register(h, obj as u64, SyncKind::Event { sync, signaled });
        write_signal_state(obj as u64, signaled as i32);
        // SAFETY: guest out pointer per contract.
        unsafe { *out = obj as *mut c_void };
        STATUS_SUCCESS
    }) else {
        return STATUS_NOT_IMPLEMENTED;
    };
    r
}

extern "C" fn io_create_notification_event(out: *mut *mut c_void, sec: *mut c_void, name: *const c_void, initial: u8) -> u32 {
    io_create_event(out, sec, name, initial, false)
}

extern "C" fn io_create_synchronization_event(out: *mut *mut c_void, sec: *mut c_void, name: *const c_void, initial: u8) -> u32 {
    io_create_event(out, sec, name, initial, true)
}

extern "C" fn ke_query_system_time(out: *mut i64) {
    if out.is_null() {
        return;
    }
    let now = with_host(|h| h.host_time_100ns).unwrap_or(0);
    // SAFETY: guest out pointer per contract.
    unsafe { ptr::write_unaligned(out, now) };
}

extern "C" fn ke_stall_execution_processor(microseconds: u32) {
    // Bounded busy-wait: the host has no real time to burn, and guest
    // polling loops must not hang the rig.
    let spins = (microseconds as u64 * 10).min(10_000_000);
    for _ in 0..spins {
        core::hint::spin_loop();
    }
}

extern "C" fn ke_delay_execution_thread(_mode: u8, _alertable: u8, timeout: *const i64) -> u32 {
    if timeout.is_null() {
        return STATUS_TIMEOUT; // an infinite delay cannot be honored here
    }
    // SAFETY: guest passes a valid LARGE_INTEGER timeout.
    let v = unsafe { ptr::read_unaligned(timeout) };
    let delta = if v < 0 {
        (-v).min(600_000_000) // cap at 60 s of fake time
    } else {
        0 // absolute time already past
    };
    let _ = with_host(|h| h.advance_time_100ns(delta));
    STATUS_SUCCESS
}

extern "C" fn ke_get_current_thread() -> usize {
    with_host(|h| h as *mut NtHost as usize).unwrap_or(0)
}

extern "C" fn ex_allocate_pool2(_options: u64, number_of_bytes: usize, _tag: u32) -> *mut u8 {
    with_host(|h| h.pool_alloc(number_of_bytes)).unwrap_or(ptr::null_mut())
}

extern "C" fn io_attach_device_to_device_stack(device: *mut DeviceObject, target_device: *mut DeviceObject) -> *mut DeviceObject {
    if device.is_null() || target_device.is_null() {
        return ptr::null_mut();
    }
    // SAFETY: guest device objects per contract; AttachedDevice@24.
    unsafe {
        (*target_device).attached_device = device;
    }
    device
}

extern "C" fn io_detach_device(device: *mut DeviceObject, target_device: *mut DeviceObject) {
    if device.is_null() || target_device.is_null() {
        return;
    }
    // SAFETY: guest device objects per contract; AttachedDevice@24.
    unsafe {
        if (*target_device).attached_device == device {
            (*target_device).attached_device = ptr::null_mut();
        }
    }
    let _ = with_host(|h| h.log.push("IoDetachDevice".to_string()));
}

extern "C" fn io_delete_symbolic_link(link: *mut UnicodeString) -> u32 {
    let Some(r) = with_host(|h| {
        let l = unicode_to_string(link);
        h.links.retain(|(x, _)| *x != l);
        STATUS_SUCCESS
    }) else {
        return STATUS_NOT_IMPLEMENTED;
    };
    r
}

extern "C" fn iof_complete_request(irp: *mut u8, _boost: u8) -> u32 {
    let Some(r) = with_host(|h| {
        h.irp_complete(irp);
        STATUS_SUCCESS
    }) else {
        return STATUS_NOT_IMPLEMENTED;
    };
    r
}

extern "C" fn io_allocate_irp(_stack_size: u8, _charge: u8) -> *mut u8 {
    with_host(|h| h.new_irp(0, 0)).unwrap_or(ptr::null_mut())
}

extern "C" fn io_free_irp(irp: *mut u8) {
    let _ = with_host(|h| h.free_irp(irp));
}

extern "C" fn io_get_current_irp_stack_location(irp: *mut u8) -> *mut IoStackLocation {
    with_host(|h| h.irp_stack(irp)).unwrap_or(ptr::null_mut())
}

extern "C" fn ex_allocate_pool_with_tag(_pool_type: u32, size: usize, _tag: u32) -> *mut u8 {
    with_host(|h| h.pool_alloc(size)).unwrap_or(ptr::null_mut())
}

extern "C" fn ex_allocate_pool(pool_type: u32, size: usize) -> *mut u8 {
    ex_allocate_pool_with_tag(pool_type, size, 0)
}

extern "C" fn ex_free_pool_with_tag(ptr_: *mut u8, _tag: u32) {
    let _ = with_host(|h| h.pool_free(ptr_));
}

extern "C" fn ex_free_pool(ptr_: *mut u8) {
    ex_free_pool_with_tag(ptr_, 0)
}

/// `DbgPrint` subset: `%s %d %u %x %p` (four register args, as on x64).
extern "C" fn dbg_print(fmt: *const c_char, a: u64, b: u64, c: u64, d: u64) -> u32 {
    if fmt.is_null() {
        return 0;
    }
    // SAFETY: guest passes a NUL-terminated format.
    let text = unsafe { core::ffi::CStr::from_ptr(fmt) }.to_string_lossy().into_owned();
    let args = [a, b, c, d];
    let mut ai = 0usize;
    let mut out = String::new();
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch != '%' {
            out.push(ch);
            continue;
        }
        let Some(spec) = chars.next() else {
            out.push('%');
            break;
        };
        let arg = args[ai.min(3)];
        ai += 1;
        match spec {
            's' => {
                if arg != 0 {
                    // SAFETY: %s points at a NUL-terminated guest string.
                    let s = unsafe { core::ffi::CStr::from_ptr(arg as *const c_char) }.to_string_lossy();
                    out.push_str(&s);
                }
            }
            'd' | 'i' => out.push_str(&((arg as i64).to_string())),
            'u' => out.push_str(&(arg.to_string())),
            'x' => out.push_str(&alloc::format!("{arg:x}")),
            'p' => out.push_str(&alloc::format!("{arg:#x}")),
            '%' => out.push('%'),
            other => {
                out.push('%');
                out.push(other);
            }
        }
    }
    let _ = with_host(|h| h.log.push(out));
    0
}

extern "C" fn rtl_init_unicode_string(dest: *mut UnicodeString, src: *const u16) {
    if dest.is_null() {
        return;
    }
    let mut len = 0usize;
    if !src.is_null() {
        // SAFETY: guest passes a NUL-terminated UTF-16 string.
        while unsafe { *src.add(len) } != 0 {
            len += 1;
        }
    }
    // SAFETY: dest is guest-writable.
    unsafe {
        (*dest).len = (len * 2) as u16;
        (*dest).max_len = (len * 2 + 2) as u16;
        (*dest).buffer = src as *mut u16;
    }
}

extern "C" fn rtl_copy_memory(dst: *mut u8, src: *const u8, len: usize) -> *mut u8 {
    if !dst.is_null() && !src.is_null() && len > 0 {
        // SAFETY: guest guarantees len valid bytes at both pointers.
        unsafe { ptr::copy_nonoverlapping(src, dst, len) };
    }
    dst
}

extern "C" fn rtl_zero_memory(dst: *mut u8, len: usize) -> *mut u8 {
    if !dst.is_null() && len > 0 {
        // SAFETY: guest guarantees len valid bytes.
        unsafe { ptr::write_bytes(dst, 0, len) };
    }
    dst
}

extern "C" fn mm_get_system_address_for_mdl_safe(mdl: *mut Mdl) -> *mut u8 {
    if mdl.is_null() {
        return ptr::null_mut();
    }
    // SAFETY: guest MDL per contract.
    unsafe { (*mdl).mapped_system_va }
}

/// Normalize a registry path/value name (Windows names are case-insensitive).
fn reg_norm(s: &str) -> String {
    s.to_ascii_uppercase()
}

extern "C" fn zw_close(handle: *mut c_void) -> u32 {
    let _ = with_host(|h| {
        h.reg_handles.retain(|(tok, _)| *tok != handle as u64);
        if let Some(pos) = h.file_handles.iter().position(|(t, _, _)| *t == handle as u64) {
            h.file_handles.remove(pos);
            h.pool_free(handle as *mut u8);
        }
    });
    STATUS_SUCCESS
}

/// Normalize an FS path for the host table (uppercase, `\??\`/`\DosDevices\`
/// prefixes stripped, single leading backslash).
fn fs_norm_path(s: &str) -> String {
    let up = s.trim().to_ascii_uppercase();
    let t = up.strip_prefix("\\??\\").or_else(|| up.strip_prefix("\\DOSDEVICES\\")).unwrap_or(&up);
    format!("\\{}", t.trim_start_matches('\\'))
}

fn iosb_write(iosb: *mut u8, status: u32, information: u64) {
    if iosb.is_null() {
        return;
    }
    // SAFETY: guest IO_STATUS_BLOCK {Status@0, Information@8}.
    unsafe {
        ptr::write_unaligned(iosb as *mut u32, status);
        ptr::write_unaligned(iosb.add(8) as *mut u64, information);
    }
}

/// ZwCreateFile dispositions: OPEN=1, CREATE=2, OPEN_IF=3, OVERWRITE=4, SUPERSEDE=5.
extern "C" fn zw_create_file(out_handle: *mut *mut c_void, _desired: u32, attrs: *const u8, iosb: *mut u8, _alloc_size: *const i64, _file_attrs: u32, _share: u32, disposition: u32, _options: u32, _ea: *mut c_void, _ea_len: u32) -> u32 {
    let Some(r) = with_host(|h| {
        if out_handle.is_null() {
            return STATUS_INVALID_PARAMETER;
        }
        let path = match h.fs_path_from_attrs(attrs) {
            Ok(p) => p,
            Err(st) => return st,
        };
        let exists = h.fs.iter().any(|(p, _)| *p == path);
        let (info, truncate) = match disposition {
            1 => {
                if !exists {
                    return STATUS_OBJECT_NAME_NOT_FOUND;
                }
                (1u64, false) // FILE_OPENED
            }
            2 => {
                if exists {
                    return STATUS_OBJECT_NAME_COLLISION;
                }
                (2u64, false) // FILE_CREATED
            }
            3 => {
                if exists {
                    (1u64, false)
                } else {
                    (2u64, false)
                }
            }
            4 => {
                if !exists {
                    return STATUS_OBJECT_NAME_NOT_FOUND;
                }
                (3u64, true) // FILE_OVERWRITTEN
            }
            5 => {
                if exists {
                    (0u64, true) // FILE_SUPERSEDED
                } else {
                    (2u64, false)
                }
            }
            _ => return STATUS_INVALID_PARAMETER,
        };
        if truncate {
            if let Some(e) = h.fs.iter_mut().find(|(p, _)| *p == path) {
                e.1.clear();
            }
        }
        if !exists || disposition == 2 {
            h.fs.push((path.clone(), Vec::new()));
        }
        let tok = h.pool_alloc(16);
        if tok.is_null() {
            return STATUS_NO_MEMORY;
        }
        h.file_handles.push((tok as u64, path, 0));
        iosb_write(iosb, STATUS_SUCCESS, info);
        // SAFETY: guest out pointer per contract.
        unsafe { *out_handle = tok as *mut c_void };
        STATUS_SUCCESS
    }) else {
        return STATUS_NOT_IMPLEMENTED;
    };
    r
}

extern "C" fn zw_read_file(file: *mut c_void, _event: *mut c_void, _apc: usize, _ctx: usize, iosb: *mut u8, buffer: *mut u8, length: u32, byte_offset: *const i64, _key: *mut u32) -> u32 {
    let Some(r) = with_host(|h| {
        let Some(pos) = h.file_handles.iter().position(|(t, _, _)| *t == file as u64) else {
            return STATUS_INVALID_HANDLE;
        };
        let path = h.file_handles[pos].1.clone();
        let cur = h.file_handles[pos].2;
        let offset = if byte_offset.is_null() {
            cur
        } else {
            // SAFETY: guest passes a valid byte-offset pointer.
            let v = unsafe { ptr::read_unaligned(byte_offset) };
            if v < 0 {
                return STATUS_INVALID_PARAMETER;
            }
            v as u64
        };
        let Some((_, data)) = h.fs.iter().find(|(p, _)| *p == path) else {
            return STATUS_OBJECT_NAME_NOT_FOUND;
        };
        let avail = (data.len() as u64).saturating_sub(offset) as usize;
        let n = avail.min(length as usize);
        if !buffer.is_null() && n > 0 {
            // SAFETY: buffer holds `length` bytes; data slice is live.
            unsafe { ptr::copy_nonoverlapping(data[offset as usize..].as_ptr(), buffer, n) };
        }
        if byte_offset.is_null() {
            h.file_handles[pos].2 = cur + n as u64;
        }
        iosb_write(iosb, STATUS_SUCCESS, n as u64);
        STATUS_SUCCESS
    }) else {
        return STATUS_NOT_IMPLEMENTED;
    };
    r
}

extern "C" fn zw_write_file(file: *mut c_void, _event: *mut c_void, _apc: usize, _ctx: usize, iosb: *mut u8, buffer: *const u8, length: u32, byte_offset: *const i64, _key: *mut u32) -> u32 {
    let Some(r) = with_host(|h| {
        let Some(pos) = h.file_handles.iter().position(|(t, _, _)| *t == file as u64) else {
            return STATUS_INVALID_HANDLE;
        };
        let path = h.file_handles[pos].1.clone();
        let cur = h.file_handles[pos].2;
        let offset = if byte_offset.is_null() {
            cur
        } else {
            // SAFETY: guest passes a valid byte-offset pointer.
            let v = unsafe { ptr::read_unaligned(byte_offset) };
            if v < 0 {
                return STATUS_INVALID_PARAMETER;
            }
            v as u64
        };
        let Some(entry) = h.fs.iter_mut().find(|(p, _)| *p == path) else {
            return STATUS_OBJECT_NAME_NOT_FOUND;
        };
        let end = offset as usize + length as usize;
        if entry.1.len() < end {
            entry.1.resize(end, 0);
        }
        if !buffer.is_null() && length > 0 {
            // SAFETY: buffer holds `length` readable bytes.
            unsafe { ptr::copy_nonoverlapping(buffer, entry.1[offset as usize..].as_mut_ptr(), length as usize) };
        }
        if byte_offset.is_null() {
            h.file_handles[pos].2 = cur + length as u64;
        }
        iosb_write(iosb, STATUS_SUCCESS, length as u64);
        STATUS_SUCCESS
    }) else {
        return STATUS_NOT_IMPLEMENTED;
    };
    r
}

extern "C" fn zw_create_key(out_handle: *mut *mut c_void, _desired: u32, attrs: *const u8, _title: u32, _class: *mut c_void, _options: u32, disposition: *mut u32) -> u32 {
    let Some(r) = with_host(|h| {
        if out_handle.is_null() {
            return STATUS_INVALID_PARAMETER;
        }
        let path = match h.reg_path_from_attrs(attrs) {
            Ok(p) => p,
            Err(st) => return st,
        };
        let created = !h.registry.iter().any(|k| k.path == path);
        if created {
            h.registry.push(RegKeyRec { path: path.clone(), values: Vec::new() });
        }
        if !disposition.is_null() {
            // SAFETY: guest out pointer per contract. 1 = REG_CREATED_NEW_KEY, 2 = REG_OPENED_EXISTING_KEY.
            unsafe { *disposition = if created { 1 } else { 2 } };
        }
        let tok = h.reg_open_handle(path);
        if tok.is_null() {
            return STATUS_NO_MEMORY;
        }
        // SAFETY: guest out pointer per contract.
        unsafe { *out_handle = tok as *mut c_void };
        STATUS_SUCCESS
    }) else {
        return STATUS_NOT_IMPLEMENTED;
    };
    r
}

extern "C" fn zw_open_key(out_handle: *mut *mut c_void, _desired: u32, attrs: *const u8) -> u32 {
    let Some(r) = with_host(|h| {
        if out_handle.is_null() {
            return STATUS_INVALID_PARAMETER;
        }
        let path = match h.reg_path_from_attrs(attrs) {
            Ok(p) => p,
            Err(st) => return st,
        };
        if !h.registry.iter().any(|k| k.path == path) {
            return STATUS_OBJECT_NAME_NOT_FOUND;
        }
        let tok = h.reg_open_handle(path);
        if tok.is_null() {
            return STATUS_NO_MEMORY;
        }
        // SAFETY: guest out pointer per contract.
        unsafe { *out_handle = tok as *mut c_void };
        STATUS_SUCCESS
    }) else {
        return STATUS_NOT_IMPLEMENTED;
    };
    r
}

extern "C" fn zw_set_value_key(key: *mut c_void, value_name: *const UnicodeString, _title: u32, ty: u32, data: *const u8, data_len: u32) -> u32 {
    let Some(r) = with_host(|h| {
        let Some((_, path)) = h.reg_handles.iter().find(|(t, _)| *t == key as u64).cloned() else {
            return STATUS_INVALID_HANDLE;
        };
        let name = if value_name.is_null() {
            String::new()
        } else {
            unicode_to_string(value_name)
        };
        let bytes: Vec<u8> = if data_len == 0 || data.is_null() {
            Vec::new()
        } else {
            // SAFETY: guest passes data_len readable bytes.
            unsafe { core::slice::from_raw_parts(data, data_len as usize) }.to_vec()
        };
        h.reg_set_value(&path, &name, ty, &bytes);
        STATUS_SUCCESS
    }) else {
        return STATUS_NOT_IMPLEMENTED;
    };
    r
}

/// KeyValuePartialInformation (class 2): TitleIndex@0, Type@4, DataOffset@8,
/// DataLength@12, Data@16. Other classes are refused like an unimplemented kernel.
extern "C" fn zw_query_value_key(key: *mut c_void, value_name: *const UnicodeString, info_class: u32, buffer: *mut u8, length: u32, result_len: *mut u32) -> u32 {
    let Some(r) = with_host(|h| {
        if info_class != 2 {
            return 0xC000_0003; // STATUS_INVALID_INFO_CLASS
        }
        let Some((_, path)) = h.reg_handles.iter().find(|(t, _)| *t == key as u64).cloned() else {
            return STATUS_INVALID_HANDLE;
        };
        let name = if value_name.is_null() {
            String::new()
        } else {
            unicode_to_string(value_name)
        };
        let Some((ty, data)) = h.registry.iter()
            .find(|k| k.path == path)
            .and_then(|k| k.values.iter().find(|(n, _, _)| *n == reg_norm(&name)))
            .map(|(_, t, d)| (*t, d.clone()))
        else {
            return STATUS_OBJECT_NAME_NOT_FOUND;
        };
        let needed = (16 + data.len()) as u32;
        if !result_len.is_null() {
            // SAFETY: guest out pointer per contract.
            unsafe { *result_len = needed };
        }
        if buffer.is_null() || length < needed {
            return STATUS_BUFFER_TOO_SMALL;
        }
        // SAFETY: buffer holds `length` >= needed bytes.
        unsafe {
            ptr::write_unaligned(buffer as *mut u32, 0); // TitleIndex
            ptr::write_unaligned(buffer.add(4) as *mut u32, ty);
            ptr::write_unaligned(buffer.add(8) as *mut u32, 16); // DataOffset
            ptr::write_unaligned(buffer.add(12) as *mut u32, data.len() as u32);
            ptr::copy_nonoverlapping(data.as_ptr(), buffer.add(16), data.len());
        }
        STATUS_SUCCESS
    }) else {
        return STATUS_NOT_IMPLEMENTED;
    };
    r
}

extern "C" fn ke_initialize_spin_lock(lock: *mut u64) {
    if !lock.is_null() {
        // SAFETY: guest spinlock storage.
        unsafe { *lock = 0 };
    }
}

extern "C" fn ke_acquire_spin_lock(_lock: *mut u64) -> u8 {
    0
}

extern "C" fn ke_release_spin_lock(_lock: *mut u64, _irql: u8) {}

extern "C" fn mm_map_io_space(phys: u64, size: usize, _protect: u32) -> *mut u8 {
    with_host(|h| {
        // Same physical range already mapped (e.g. pre-mapped by the host):
        // hand back the existing mapping, like real MMIO.
        if let Some(rec) = h.mmio.iter().find(|r| phys >= r.phys && phys < r.phys + r.size as u64) {
            return unsafe { rec.ptr.add((phys - rec.phys) as usize) };
        }
        let ptr = h.pool_alloc(size.max(1));
        if ptr.is_null() {
            return ptr::null_mut();
        }
        h.mmio.push(MmioRec { phys, size, ptr });
        h.log.push(alloc::format!("MmMapIoSpace({phys:#x}, {size:#x})"));
        ptr
    })
    .unwrap_or(ptr::null_mut())
}

extern "C" fn mm_unmap_io_space(base: *mut u8, _size: usize) {
    let _ = with_host(|h| {
        if let Some(i) = h.mmio.iter().position(|r| r.ptr == base) {
            h.mmio.remove(i);
            h.pool_free(base);
        }
    });
}

extern "C" fn mm_get_physical_address(base: *mut c_void) -> u64 {
    with_host(|h| {
        let addr = base as u64;
        for r in &h.mmio {
            let start = r.ptr as u64;
            if addr >= start && addr < start + r.size as u64 {
                return r.phys + (addr - start);
            }
        }
        0
    })
    .unwrap_or(0)
}

extern "C" fn read_register_ulong(addr: *const u32) -> u32 {
    if addr.is_null() {
        return 0;
    }
    // SAFETY: guest passes a valid register VA (mapped aperture or memory).
    unsafe { ptr::read_volatile(addr) }
}

extern "C" fn write_register_ulong(addr: *mut u32, value: u32) {
    if !addr.is_null() {
        // SAFETY: guest passes a valid register VA.
        unsafe { ptr::write_volatile(addr, value) };
    }
}

extern "C" fn read_register_ushort(addr: *const u16) -> u16 {
    if addr.is_null() {
        return 0;
    }
    // SAFETY: guest passes a valid register VA.
    unsafe { ptr::read_volatile(addr) }
}

extern "C" fn write_register_ushort(addr: *mut u16, value: u16) {
    if !addr.is_null() {
        // SAFETY: guest passes a valid register VA.
        unsafe { ptr::write_volatile(addr, value) };
    }
}

extern "C" fn read_register_uchar(addr: *const u8) -> u8 {
    if addr.is_null() {
        return 0;
    }
    // SAFETY: guest passes a valid register VA.
    unsafe { ptr::read_volatile(addr) }
}

extern "C" fn write_register_uchar(addr: *mut u8, value: u8) {
    if !addr.is_null() {
        // SAFETY: guest passes a valid register VA.
        unsafe { ptr::write_volatile(addr, value) };
    }
}

extern "C" fn ps_get_current_process_id() -> *mut c_void {
    4 as *mut c_void
}

extern "C" fn ke_bug_check_ex(code: u32, _a1: usize, _a2: usize, _a3: usize, _a4: usize) -> u32 {
    let _ = with_host(|h| {
        h.bugcheck = Some(code);
        h.log.push(alloc::format!("KeBugCheckEx({code:#x}) -- on a real kernel this stops the machine"));
    });
    code
}

/// The host's unresolved-import stub: logs and returns NOT_IMPLEMENTED so
/// a driver that reaches for an unimplemented API fails visibly, never
/// silently jumps into garbage.
extern "C" fn unresolved_stub() -> u32 {
    let _ = with_host(|h| h.unresolved_calls.push("unresolved import called".to_string()));
    STATUS_NOT_IMPLEMENTED
}

/// `(dll, name)` → host function, for every import the host implements.
/// DLLs are matched lowercased.
pub fn resolve_import(dll: &str, name: Option<&str>) -> Option<usize> {
    let n = name?;
    let f: usize = match (dll, n) {
        ("ntoskrnl.exe", "IoCreateDevice") => io_create_device as *const () as usize,
        ("ntoskrnl.exe", "IoDeleteDevice") => io_delete_device as *const () as usize,
        ("ntoskrnl.exe", "IoCreateSymbolicLink") => io_create_symbolic_link as *const () as usize,
        ("ntoskrnl.exe", "IoAttachDeviceToDeviceStack") => io_attach_device_to_device_stack as *const () as usize,
        ("ntoskrnl.exe", "IoDetachDevice") => io_detach_device as *const () as usize,
        ("ntoskrnl.exe", "IoConnectInterrupt") => io_connect_interrupt as *const () as usize,
        ("ntoskrnl.exe", "IoDisconnectInterrupt") => io_disconnect_interrupt as *const () as usize,
        ("ntoskrnl.exe", "IoDeleteSymbolicLink") => io_delete_symbolic_link as *const () as usize,
        ("ntoskrnl.exe", "IofCompleteRequest") | ("ntoskrnl.exe", "IoCompleteRequest") => iof_complete_request as *const () as usize,
        ("ntoskrnl.exe", "IoAllocateIrp") => io_allocate_irp as *const () as usize,
        ("ntoskrnl.exe", "IoFreeIrp") => io_free_irp as *const () as usize,
        ("ntoskrnl.exe", "IoGetCurrentIrpStackLocation") => io_get_current_irp_stack_location as *const () as usize,
        ("ntoskrnl.exe", "ExAllocatePoolWithTag") => ex_allocate_pool_with_tag as *const () as usize,
        ("ntoskrnl.exe", "ExAllocatePool") => ex_allocate_pool as *const () as usize,
        ("ntoskrnl.exe", "ExFreePoolWithTag") => ex_free_pool_with_tag as *const () as usize,
        ("ntoskrnl.exe", "ExFreePool") => ex_free_pool as *const () as usize,
        ("ntoskrnl.exe", "DbgPrint") => dbg_print as *const () as usize,
        ("ntoskrnl.exe", "RtlInitUnicodeString") => rtl_init_unicode_string as *const () as usize,
        ("ntoskrnl.exe", "RtlCopyMemory") | ("ntoskrnl.exe", "memcpy") => rtl_copy_memory as *const () as usize,
        ("ntoskrnl.exe", "RtlZeroMemory") | ("ntoskrnl.exe", "memset") => rtl_zero_memory as *const () as usize,
        ("ntoskrnl.exe", "MmGetSystemAddressForMdlSafe") => mm_get_system_address_for_mdl_safe as *const () as usize,
        ("ntoskrnl.exe", "MmMapIoSpace") => mm_map_io_space as *const () as usize,
        ("ntoskrnl.exe", "MmUnmapIoSpace") => mm_unmap_io_space as *const () as usize,
        ("ntoskrnl.exe", "MmGetPhysicalAddress") => mm_get_physical_address as *const () as usize,
        ("ntoskrnl.exe", "READ_REGISTER_ULONG") => read_register_ulong as *const () as usize,
        ("ntoskrnl.exe", "WRITE_REGISTER_ULONG") => write_register_ulong as *const () as usize,
        ("ntoskrnl.exe", "READ_REGISTER_USHORT") => read_register_ushort as *const () as usize,
        ("ntoskrnl.exe", "WRITE_REGISTER_USHORT") => write_register_ushort as *const () as usize,
        ("ntoskrnl.exe", "READ_REGISTER_UCHAR") => read_register_uchar as *const () as usize,
        ("ntoskrnl.exe", "WRITE_REGISTER_UCHAR") => write_register_uchar as *const () as usize,
        ("ntoskrnl.exe", "ZwClose") => zw_close as *const () as usize,
        ("ntoskrnl.exe", "ZwCreateKey") => zw_create_key as *const () as usize,
        ("ntoskrnl.exe", "ZwOpenKey") => zw_open_key as *const () as usize,
        ("ntoskrnl.exe", "ZwSetValueKey") => zw_set_value_key as *const () as usize,
        ("ntoskrnl.exe", "ZwQueryValueKey") => zw_query_value_key as *const () as usize,
        ("ntoskrnl.exe", "ZwCreateFile") => zw_create_file as *const () as usize,
        ("ntoskrnl.exe", "ZwReadFile") => zw_read_file as *const () as usize,
        ("ntoskrnl.exe", "ZwWriteFile") => zw_write_file as *const () as usize,
        ("ntoskrnl.exe", "KeInitializeSpinLock") => ke_initialize_spin_lock as *const () as usize,
        ("ntoskrnl.exe", "KeAcquireSpinLock") => ke_acquire_spin_lock as *const () as usize,
        ("ntoskrnl.exe", "KeReleaseSpinLock") => ke_release_spin_lock as *const () as usize,
        ("ntoskrnl.exe", "KeInitializeEvent") => ke_initialize_event as *const () as usize,
        ("ntoskrnl.exe", "KeSetEvent") => ke_set_event as *const () as usize,
        ("ntoskrnl.exe", "KeResetEvent") => ke_reset_event as *const () as usize,
        ("ntoskrnl.exe", "KeClearEvent") => ke_clear_event as *const () as usize,
        ("ntoskrnl.exe", "KeWaitForSingleObject") => ke_wait_for_single_object as *const () as usize,
        ("ntoskrnl.exe", "KeInitializeMutex") => ke_initialize_mutex as *const () as usize,
        ("ntoskrnl.exe", "KeReleaseMutex") => ke_release_mutex as *const () as usize,
        ("ntoskrnl.exe", "KeInitializeSemaphore") => ke_initialize_semaphore as *const () as usize,
        ("ntoskrnl.exe", "KeReleaseSemaphore") => ke_release_semaphore as *const () as usize,
        ("ntoskrnl.exe", "KeInitializeTimer") => ke_initialize_timer as *const () as usize,
        ("ntoskrnl.exe", "KeSetTimer") => ke_set_timer as *const () as usize,
        ("ntoskrnl.exe", "KeSetTimerEx") => ke_set_timer_ex as *const () as usize,
        ("ntoskrnl.exe", "KeCancelTimer") => ke_cancel_timer as *const () as usize,
        ("ntoskrnl.exe", "KeInitializeDpc") => ke_initialize_dpc as *const () as usize,
        ("ntoskrnl.exe", "KeInsertQueueDpc") => ke_insert_queue_dpc as *const () as usize,
        ("ntoskrnl.exe", "KeRemoveQueueDpc") => ke_remove_queue_dpc as *const () as usize,
        ("ntoskrnl.exe", "KeFlushQueuedDpcs") => ke_flush_queued_dpcs as *const () as usize,
        ("ntoskrnl.exe", "IoCreateNotificationEvent") => io_create_notification_event as *const () as usize,
        ("ntoskrnl.exe", "IoCreateSynchronizationEvent") => io_create_synchronization_event as *const () as usize,
        ("ntoskrnl.exe", "KeQuerySystemTime") => ke_query_system_time as *const () as usize,
        ("ntoskrnl.exe", "KeQueryInterruptTime") => ke_query_system_time as *const () as usize,
        ("ntoskrnl.exe", "KeStallExecutionProcessor") => ke_stall_execution_processor as *const () as usize,
        ("ntoskrnl.exe", "KeDelayExecutionThread") => ke_delay_execution_thread as *const () as usize,
        ("ntoskrnl.exe", "KeGetCurrentThread") => ke_get_current_thread as *const () as usize,
        ("ntoskrnl.exe", "ExAllocatePool2") => ex_allocate_pool2 as *const () as usize,
        ("ntoskrnl.exe", "PsGetCurrentProcessId") => ps_get_current_process_id as *const () as usize,
        ("ntoskrnl.exe", "KeBugCheckEx") => ke_bug_check_ex as *const () as usize,
        ("ndis.sys", _) => return crate::ndis::resolve(name),
        ("dxgkrnl.sys", _) => return crate::dxgk::resolve(name),
        ("wdfldr.sys", _) => return crate::kmdf::resolve(name),
        _ => return None,
    };
    Some(f)
}

/// Address of the stub unresolved imports point at.
pub fn unresolved_stub_addr() -> usize {
    unresolved_stub as *const () as usize
}

/// Every `dll!name` key the host implements (for `pe::assess`).
pub const KNOWN_IMPORTS: &[&str] = &[
    "ntoskrnl.exe!IoCreateDevice",
    "ntoskrnl.exe!IoDeleteDevice",
    "ntoskrnl.exe!IoCreateSymbolicLink",
    "ntoskrnl.exe!IoAttachDeviceToDeviceStack",
    "ntoskrnl.exe!IoDetachDevice",
    "ntoskrnl.exe!IoConnectInterrupt",
    "ntoskrnl.exe!IoDisconnectInterrupt",
    "ntoskrnl.exe!IoDeleteSymbolicLink",
    "ntoskrnl.exe!IofCompleteRequest",
    "ntoskrnl.exe!IoCompleteRequest",
    "ntoskrnl.exe!IoAllocateIrp",
    "ntoskrnl.exe!IoFreeIrp",
    "ntoskrnl.exe!IoGetCurrentIrpStackLocation",
    "ntoskrnl.exe!ExAllocatePoolWithTag",
    "ntoskrnl.exe!ExAllocatePool",
    "ntoskrnl.exe!ExFreePoolWithTag",
    "ntoskrnl.exe!ExFreePool",
    "ntoskrnl.exe!DbgPrint",
    "ntoskrnl.exe!RtlInitUnicodeString",
    "ntoskrnl.exe!RtlCopyMemory",
    "ntoskrnl.exe!memcpy",
    "ntoskrnl.exe!RtlZeroMemory",
    "ntoskrnl.exe!memset",
    "ntoskrnl.exe!MmGetSystemAddressForMdlSafe",
    "ntoskrnl.exe!MmMapIoSpace",
    "ntoskrnl.exe!MmUnmapIoSpace",
    "ntoskrnl.exe!MmGetPhysicalAddress",
    "ntoskrnl.exe!READ_REGISTER_ULONG",
    "ntoskrnl.exe!WRITE_REGISTER_ULONG",
    "ntoskrnl.exe!READ_REGISTER_USHORT",
    "ntoskrnl.exe!WRITE_REGISTER_USHORT",
    "ntoskrnl.exe!READ_REGISTER_UCHAR",
    "ntoskrnl.exe!WRITE_REGISTER_UCHAR",
    "ntoskrnl.exe!ZwClose",
    "ntoskrnl.exe!ZwCreateKey",
    "ntoskrnl.exe!ZwOpenKey",
    "ntoskrnl.exe!ZwSetValueKey",
    "ntoskrnl.exe!ZwQueryValueKey",
    "ntoskrnl.exe!ZwCreateFile",
    "ntoskrnl.exe!ZwReadFile",
    "ntoskrnl.exe!ZwWriteFile",
    "ntoskrnl.exe!KeInitializeSpinLock",
    "ntoskrnl.exe!KeAcquireSpinLock",
    "ntoskrnl.exe!KeReleaseSpinLock",
    "ntoskrnl.exe!PsGetCurrentProcessId",
    "ntoskrnl.exe!KeBugCheckEx",
    "ntoskrnl.exe!KeInitializeEvent",
    "ntoskrnl.exe!KeSetEvent",
    "ntoskrnl.exe!KeResetEvent",
    "ntoskrnl.exe!KeClearEvent",
    "ntoskrnl.exe!KeWaitForSingleObject",
    "ntoskrnl.exe!KeInitializeMutex",
    "ntoskrnl.exe!KeReleaseMutex",
    "ntoskrnl.exe!KeInitializeSemaphore",
    "ntoskrnl.exe!KeReleaseSemaphore",
    "ntoskrnl.exe!KeInitializeTimer",
    "ntoskrnl.exe!KeSetTimer",
    "ntoskrnl.exe!KeSetTimerEx",
    "ntoskrnl.exe!KeCancelTimer",
    "ntoskrnl.exe!KeInitializeDpc",
    "ntoskrnl.exe!KeInsertQueueDpc",
    "ntoskrnl.exe!KeRemoveQueueDpc",
    "ntoskrnl.exe!KeFlushQueuedDpcs",
    "ntoskrnl.exe!IoCreateNotificationEvent",
    "ntoskrnl.exe!IoCreateSynchronizationEvent",
    "ntoskrnl.exe!KeQuerySystemTime",
    "ntoskrnl.exe!KeQueryInterruptTime",
    "ntoskrnl.exe!KeStallExecutionProcessor",
    "ntoskrnl.exe!KeDelayExecutionThread",
    "ntoskrnl.exe!KeGetCurrentThread",
    "ntoskrnl.exe!ExAllocatePool2",
    "ndis.sys!NdisMRegisterMiniportDriver",
    "ndis.sys!NdisMSetMiniportAttributes",
    "ndis.sys!NdisGetDataBuffer",
    "ndis.sys!NdisMSendNetBufferListsComplete",
    "ndis.sys!NdisMIndicateReceiveNetBufferLists",
    "ndis.sys!NdisAllocateNetBufferListPool",
    "ndis.sys!NdisFreeNetBufferListPool",
    "ndis.sys!NdisAllocateNetBufferList",
    "ndis.sys!NdisFreeNetBufferList",
    "ndis.sys!NdisAllocateNetBuffer",
    "ndis.sys!NdisFreeNetBuffer",
    "dxgkrnl.sys!DxgkInitializeDisplayBasicDriver",
    "dxgkrnl.sys!DxgkGetScanoutBuffer",
    "dxgkrnl.sys!DxgkInitialize",
    "dxgkrnl.sys!DxgkInitializeDisplayOnlyDriver",
    "wdfldr.sys!WdfVersionBind",
    "wdfldr.sys!WdfVersionUnbind",
    "ndis.sys!NdisMMapIoSpace",
    "ndis.sys!NdisMUnmapIoSpace",
    "ndis.sys!NdisInitializeWrapper",
    "ndis.sys!NdisMRegisterMiniport",
    "ndis.sys!NdisGetFirstBufferFromPacket",
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nt_struct_offsets_match_windows_x64() {
        assert_eq!(core::mem::offset_of!(DriverObject, major_function), 0x38);
        assert_eq!(core::mem::offset_of!(DriverObject, driver_unload), 0x118);
        assert_eq!(core::mem::offset_of!(DeviceObject, device_extension), 0x40);
        assert_eq!(core::mem::offset_of!(DeviceObject, device_type), 0x48);
        assert_eq!(core::mem::offset_of!(IoStackLocation, output_len), 0x08);
        assert_eq!(core::mem::offset_of!(IoStackLocation, ioctl_code), 0x18);
        assert_eq!(core::mem::offset_of!(IoStackLocation, file_object), 0x30);
        assert_eq!(core::mem::offset_of!(IoStackLocation, completion_routine), 0x38);
        assert_eq!(core::mem::offset_of!(IoStackLocation, context), 0x40);
        assert_eq!(core::mem::size_of::<IoStackLocation>(), 72);
        assert_eq!(IRP_STACK_PTR_OFF, 184); // Tail.Overlay.CurrentStackLocation (DDK-verified)
        assert_eq!(core::mem::offset_of!(Mdl, mapped_system_va), 0x18);
    }
}
