//! NDIS host: real NDIS 6.x layouts (per the published WDK structures),
//! bridged to a LoOS NIC (`loos_drivers::hw::Nic`).
//!
//! Layouts implemented (x64, from the Microsoft Learn syntax):
//!
//! * `NDIS_MINIPORT_DRIVER_CHARACTERISTICS`: `NDIS_OBJECT_HEADER` (8 bytes),
//!   `Major/MinorNdisVersion` + driver versions (4×u8), `Flags` u32, then
//!   handlers in order — `SetOptionsHandler@0x10`, `InitializeHandlerEx@0x18`,
//!   `HaltHandlerEx@0x20`, `UnloadHandler@0x28`, `PauseHandler@0x30`,
//!   `RestartHandler@0x38`, `OidRequestHandler@0x40`,
//!   `SendNetBufferListsHandler@0x48`, `ReturnNetBufferListsHandler@0x50`,
//!   `CancelSendHandler@0x58`, `CheckForHangHandlerEx@0x60`,
//!   `ResetHandlerEx@0x68`, `DevicePnPEventNotifyHandler@0x70`,
//!   `ShutdownHandlerEx@0x78`, `CancelOidRequestHandler@0x80`,
//!   `DirectOidRequestHandler@0x88` (rev 2+), `CancelDirectOidRequestHandler@0x90`,
//!   `SynchronousOidRequestHandler@0x98` (rev 3). Header.Size selects the
//!   revision: rev1 = 0x88, rev2 = 0x98, rev3 = 0xA0; anything else is
//!   `NDIS_STATUS_BAD_CHARACTERISTICS`.
//! * `NET_BUFFER_LIST`: `Next@0`, `FirstNetBuffer@8`, `Context@0x10`,
//!   `ParentNetBufferList@0x18`, `NdisPoolHandle@0x20`, reserved arrays,
//!   `Scratch@0x68`, `SourceHandle@0x70`, `NblFlags@0x78`, `ChildRefCount@0x7C`,
//!   `Flags@0x80`, `Status@0x84`, `NetBufferListInfo[22]@0x88`.
//! * `NET_BUFFER`: `Next@0`, `CurrentMdl@8`, `CurrentMdlOffset@0x10`,
//!   `DataLength@0x18`, `MdlChain@0x20`, `DataOffset@0x28`,
//!   `ChecksumBias@0x30`, `NdisPoolHandle@0x38`, reserved arrays,
//!   `DataPhysicalAddress@0xA0`, `SharedMemoryInfo@0xA8`.
//! * `MDL`: the real layout (`MappedSystemVa@0x18`, `ByteCount@0x28` — see
//!   `nt::Mdl`).
//! * `InitializeEx(NdisMiniportHandle, MiniportDriverContext, InitParameters)`
//!   with `NDIS_MINIPORT_INIT_PARAMETERS` (72 bytes: Header, Flags,
//!   AllocatedResources, IMDeviceInstanceContext, MiniportAddDeviceContext,
//!   IfIndex, NetLuid, DefaultPortAuthStates, PciDeviceCustomProperties).
//! * Registration: the real 5-argument `NdisMRegisterMiniportDriver`, and
//!   `NdisMSetMiniportAttributes` reading `MiniportAdapterContext` from the
//!   embedded `RegistrationAttributes` (adapter attributes header@0,
//!   add-device registration @8..0x20, registration @0x20: context@+8).
//!
//! Receive is guest-driven, as on Windows: there is no receive callback in
//! the characteristics. The host triggers the guest's
//! `CheckForHangHandlerEx` (its poll point in this subset); the guest builds
//! an NBL and calls `NdisMIndicateReceiveNetBufferLists`, which the host
//! records (frame bytes walked through the real NB/MDL fields).

use crate::load;
use crate::nt::{self, Mdl, NtHost, STATUS_NOT_IMPLEMENTED, STATUS_SUCCESS};
use alloc::format;
use alloc::boxed::Box;
use alloc::string::ToString;
use alloc::vec::Vec;
use core::ffi::c_void;
use core::ptr;
use loos_drivers::hw::Nic;

/// Guest miniport callbacks, as registered (real driver-characteristics layout).
#[derive(Debug, Clone, Copy, Default)]
pub struct MiniportChars {
    pub revision: u16,
    pub set_options: u64,
    pub initialize_ex: u64,
    pub halt: u64,
    pub unload: u64,
    pub pause: u64,
    pub restart: u64,
    pub oid_request: u64,
    pub send: u64,
    pub return_nbl: u64,
    pub cancel_send: u64,
    pub check_for_hang: u64,
    pub reset: u64,
    pub pnp_notify: u64,
    pub shutdown: u64,
    pub cancel_oid: u64,
    pub direct_oid: u64,
    pub cancel_direct_oid: u64,
    pub sync_oid: u64,
}

/// Host-side NDIS state for one miniport.
#[derive(Debug, Default)]
pub struct NdisState {
    pub chars: Option<MiniportChars>,
    pub driver_context: u64,
    pub adapter_ctx: u64,
    pub adapter_handle: u64,
    pub miniport_handle: u64,
    pub completed_sends: u32,
    /// Frames the guest indicated via NdisMIndicateReceiveNetBufferLists.
    pub indicated_frames: Vec<Vec<u8>>,
}

/// `NET_BUFFER_LIST` (real layout, see module docs).
#[repr(C)]
pub struct NetBufferList {
    pub next: *mut NetBufferList,
    pub first_net_buffer: *mut NetBuffer,
    pub context: *mut c_void,
    pub parent: *mut NetBufferList,
    pub ndis_pool_handle: *mut c_void,
    pub ndis_reserved: [*mut c_void; 2],
    pub protocol_reserved: [*mut c_void; 4],
    pub miniport_reserved: [*mut c_void; 2],
    pub scratch: *mut c_void,
    pub source_handle: u64,
    pub nbl_flags: u32,
    pub child_ref_count: i32,
    pub flags: u32,
    pub status: u32,
    pub net_buffer_list_info: [*mut c_void; 22],
}

/// `NET_BUFFER` (real layout, see module docs).
#[repr(C)]
pub struct NetBuffer {
    pub next: *mut NetBuffer,
    pub current_mdl: *mut Mdl,
    pub current_mdl_offset: u32,
    _pad0: u32,
    pub data_length: u32,
    _pad1: u32,
    pub mdl_chain: *mut Mdl,
    pub data_offset: u32,
    _pad2: u32,
    pub checksum_bias: u16,
    pub reserved: u16,
    _pad3: u32,
    pub ndis_pool_handle: *mut c_void,
    pub ndis_reserved: [*mut c_void; 2],
    pub protocol_reserved: [*mut c_void; 6],
    pub miniport_reserved: [*mut c_void; 4],
    pub data_physical_address: u64,
    pub shared_memory_info: *mut c_void,
}

impl NetBufferList {
    fn new(first: *mut NetBuffer) -> Self {
        NetBufferList {
            next: ptr::null_mut(),
            first_net_buffer: first,
            context: ptr::null_mut(),
            parent: ptr::null_mut(),
            ndis_pool_handle: ptr::null_mut(),
            ndis_reserved: [ptr::null_mut(); 2],
            protocol_reserved: [ptr::null_mut(); 4],
            miniport_reserved: [ptr::null_mut(); 2],
            scratch: ptr::null_mut(),
            source_handle: 0,
            nbl_flags: 0,
            child_ref_count: 0,
            flags: 0,
            status: 0,
            net_buffer_list_info: [ptr::null_mut(); 22],
        }
    }
}

impl NetBuffer {
    fn new(mdl: *mut Mdl, len: usize) -> Self {
        NetBuffer {
            next: ptr::null_mut(),
            current_mdl: mdl,
            current_mdl_offset: 0,
            _pad0: 0,
            data_length: len as u32,
            _pad1: 0,
            mdl_chain: mdl,
            data_offset: 0,
            _pad2: 0,
            checksum_bias: 0,
            reserved: 0,
            _pad3: 0,
            ndis_pool_handle: ptr::null_mut(),
            ndis_reserved: [ptr::null_mut(); 2],
            protocol_reserved: [ptr::null_mut(); 6],
            miniport_reserved: [ptr::null_mut(); 4],
            data_physical_address: 0,
            shared_memory_info: ptr::null_mut(),
        }
    }
    /// Host-owned contiguous bytes for this buffer (single-MDL subset;
    /// multi-MDL chains are walked by `collect_nb`).
    fn data_ptr(&self) -> *mut u8 {
        let mdl = if self.current_mdl.is_null() { self.mdl_chain } else { self.current_mdl };
        if mdl.is_null() {
            return ptr::null_mut();
        }
        // SAFETY: MDL chain built by the host (or a guest-built chain with
        // the same real layout).
        unsafe { (*mdl).mapped_system_va.add(self.data_offset as usize) }
    }
}

/// Collect `nb`'s bytes by walking its MDL chain (real NB/MDL fields).
fn collect_nb(nb: *mut NetBuffer, cap: usize) -> Vec<u8> {
    if nb.is_null() {
        return Vec::new();
    }
    // SAFETY: host/guest-built NB with the real layout.
    let (mut mdl, offset, total) = unsafe {
        let nb = &*nb;
        (nb.mdl_chain, nb.data_offset as usize, nb.data_length as usize)
    };
    let mut out = Vec::new();
    let mut skip = offset;
    while !mdl.is_null() && out.len() < total.min(cap) {
        // SAFETY: MDL chain per contract.
        let (next, va, count) = unsafe { ((*mdl).next, (*mdl).mapped_system_va, (*mdl).byte_count as usize) };
        if skip >= count {
            skip -= count;
        } else {
            let take = (count - skip).min(total.min(cap) - out.len());
            if !va.is_null() && take > 0 {
                // SAFETY: MDL describes `count` bytes at va.
                out.extend_from_slice(unsafe { core::slice::from_raw_parts(va.add(skip), take) });
            }
            skip = 0;
        }
        mdl = next;
    }
    out
}

fn read_u64(p: *const u8, off: usize) -> u64 {
    // SAFETY: guest struct per contract.
    unsafe { ptr::read_unaligned(p.add(off) as *const u64) }
}
fn read_u16(p: *const u8, off: usize) -> u16 {
    // SAFETY: guest struct per contract.
    unsafe { ptr::read_unaligned(p.add(off) as *const u16) }
}
fn read_u32(p: *const u8, off: usize) -> u32 {
    // SAFETY: guest struct per contract.
    unsafe { ptr::read_unaligned(p.add(off) as *const u32) }
}

// ---- NDIS 5.x registration (legacy wrapper API, real mingw/WDK layout) ----
// NDIS_MINIPORT_CHARACTERISTICS (5.0/5.1): MajorNdisVersion@0, MinorNdisVersion@1,
// Reserved@4, CheckForHang@8, DisableInterrupt@16, EnableInterrupt@24, Halt@32,
// HandleInterrupt@40, Initialize@48, ISR@56, QueryInformation@64, Reconfigure@72,
// Reset@80, Send@88, SetInformation@96, TransferData@104, CancelSendPackets@112 (5.1+),
// PnPEventNotify@120, AdapterShutdown@128, Reserved1-4@136..168.

extern "C" fn ndis_initialize_wrapper(handle_out: *mut u64, _a: u64, _b: u64, _c: u64) -> u32 {
    let Some(r) = nt::with_host(|h| {
        if handle_out.is_null() {
            return nt::STATUS_INVALID_PARAMETER;
        }
        // SAFETY: guest out pointer per contract.
        unsafe { *handle_out = h as *mut NtHost as u64 };
        STATUS_SUCCESS
    }) else {
        return STATUS_NOT_IMPLEMENTED;
    };
    r
}

extern "C" fn ndis_m_register_miniport(_wrapper: u64, chars: *const u8, length: u32) -> u32 {
    let Some(r) = nt::with_host(|h| {
        if chars.is_null() || length < 112 {
            return nt::STATUS_INVALID_PARAMETER;
        }
        let major = unsafe { *chars };
        if major != 5 {
            h.log.push(format!("NDIS5: unsupported characteristics major version {major}"));
            return 0xC000_00A0; // BAD_CHARACTERISTICS
        }
        let rd = |off: usize| read_u64(chars, off);
        h.ndis.chars = Some(MiniportChars {
            revision: 5,
            set_options: 0,
            initialize_ex: rd(48),
            halt: rd(32),
            unload: 0,
            pause: 0,
            restart: 0,
            oid_request: rd(64), // QueryInformation slot (v5 query)
            send: rd(88),
            return_nbl: 0,
            cancel_send: if length >= 120 { rd(112) } else { 0 },
            check_for_hang: rd(8),
            reset: rd(80),
            pnp_notify: if length >= 128 { rd(120) } else { 0 },
            shutdown: if length >= 136 { rd(128) } else { 0 },
            cancel_oid: 0,
            direct_oid: 0,
            cancel_direct_oid: 0,
            sync_oid: 0,
        });
        h.ndis.miniport_handle = h as *mut NtHost as u64;
        h.log.push("NDIS5: miniport registered".to_string());
        STATUS_SUCCESS
    }) else {
        return STATUS_NOT_IMPLEMENTED;
    };
    r
}

/// `NdisGetFirstBufferFromPacket(packet, &first, &va, &len, &total)`:
/// packet Private.Head (@+8) is the first buffer (an MDL in this layout).
extern "C" fn ndis_get_first_buffer_from_packet(packet: *const u8, first: *mut *mut u8, va: *mut *mut u8, len: *mut u32, total: *mut u32) -> u32 {
    if packet.is_null() || first.is_null() || va.is_null() || len.is_null() || total.is_null() {
        return nt::STATUS_INVALID_PARAMETER;
    }
    // SAFETY: guest packet per contract.
    unsafe {
        let head = ptr::read_unaligned(packet.add(8) as *const *mut u8);
        *first = head;
        if head.is_null() {
            *va = ptr::null_mut();
            *len = 0;
            *total = 0;
            return STATUS_SUCCESS;
        }
        *va = (*head.cast::<Mdl>()).mapped_system_va;
        *len = (*head.cast::<Mdl>()).byte_count;
        *total = read_u32(packet, 4);
    }
    STATUS_SUCCESS
}

extern "C" fn ndis_m_register_miniport_driver(_driver: *mut c_void, _registry: *mut c_void, driver_context: u64, chars: *const u8, handle_out: *mut u64) -> u32 {
    const BAD_CHARACTERISTICS: u32 = 0xC000_00A0;
    let Some(r) = nt::with_host(|h| {
        if chars.is_null() || handle_out.is_null() {
            return nt::STATUS_INVALID_PARAMETER;
        }
        let size = read_u16(chars, 2);
        let revision = read_u16(chars, 4);
        let minor = unsafe { *chars.add(9) };
        let expected = match revision {
            1 => 0x88u16,
            2 => 0x98u16,
            3 => 0xA0u16,
            _ => 0,
        };
        if expected == 0 || size != expected {
            h.log.push(alloc::format!("NDIS: bad characteristics (size {size:#x}, revision {revision})"));
            return BAD_CHARACTERISTICS;
        }
        if unsafe { *chars.add(8) } != 6 {
            return BAD_CHARACTERISTICS; // MajorNdisVersion must be 6
        }
        h.ndis.chars = Some(MiniportChars {
            revision,
            set_options: read_u64(chars, 0x10),
            initialize_ex: read_u64(chars, 0x18),
            halt: read_u64(chars, 0x20),
            unload: read_u64(chars, 0x28),
            pause: read_u64(chars, 0x30),
            restart: read_u64(chars, 0x38),
            oid_request: read_u64(chars, 0x40),
            send: read_u64(chars, 0x48),
            return_nbl: read_u64(chars, 0x50),
            cancel_send: read_u64(chars, 0x58),
            check_for_hang: read_u64(chars, 0x60),
            reset: read_u64(chars, 0x68),
            pnp_notify: read_u64(chars, 0x70),
            shutdown: read_u64(chars, 0x78),
            cancel_oid: read_u64(chars, 0x80),
            direct_oid: if revision >= 2 { read_u64(chars, 0x88) } else { 0 },
            cancel_direct_oid: if revision >= 2 { read_u64(chars, 0x90) } else { 0 },
            sync_oid: if revision >= 3 { read_u64(chars, 0x98) } else { 0 },
        });
        h.ndis.driver_context = driver_context;
        h.ndis.miniport_handle = h as *mut NtHost as u64;
        h.ndis.adapter_handle = 0;
        // SAFETY: guest provides a writable handle slot.
        unsafe { *handle_out = h.ndis.miniport_handle };
        h.log.push(alloc::format!("NDIS: miniport registered (rev {revision}, NDIS 6.{minor})"));
        STATUS_SUCCESS
    }) else {
        return STATUS_NOT_IMPLEMENTED;
    };
    r
}

extern "C" fn ndis_m_set_miniport_attributes(_handle: u64, attrs: *const u8) -> u32 {
    let Some(r) = nt::with_host(|h| {
        if attrs.is_null() {
            return nt::STATUS_INVALID_PARAMETER;
        }
        // NDIS_MINIPORT_ADAPTER_ATTRIBUTES: Header@0, AddDeviceRegistrationAttributes@8 (0x18),
        // RegistrationAttributes@0x20 { Header@0, MiniportAdapterContext@8 }.
        let reg = attrs.wrapping_add(0x20);
        let ctx = read_u64(reg, 8);
        if ctx != 0 {
            h.ndis.adapter_ctx = ctx;
            h.log.push("NDIS: adapter context registered".to_string());
        }
        STATUS_SUCCESS
    }) else {
        return STATUS_NOT_IMPLEMENTED;
    };
    r
}

extern "C" fn ndis_get_data_buffer(nb: *mut NetBuffer, length: u32, buffer: *mut u8, _read_write: u32) -> *mut u8 {
    if nb.is_null() {
        return ptr::null_mut();
    }
    let bytes = collect_nb(nb, length as usize);
    if bytes.is_empty() {
        return ptr::null_mut();
    }
    if buffer.is_null() {
        // Single-MDL fast path: point straight at host/guest memory; for a
        // multi-MDL chain the caller must supply a buffer (subset rule).
        // SAFETY: nb is valid per contract.
        let direct = unsafe { (*nb).data_ptr() };
        if !direct.is_null() {
            return direct;
        }
        return ptr::null_mut();
    }
    // SAFETY: guest buffer holds `length` bytes per contract.
    unsafe { ptr::copy_nonoverlapping(bytes.as_ptr(), buffer, bytes.len()) };
    buffer
}

extern "C" fn ndis_m_send_complete(_handle: u64, _nbl: *mut NetBufferList, _flags: u32) -> u32 {
    let _ = nt::with_host(|h| h.ndis.completed_sends += 1);
    STATUS_SUCCESS
}

extern "C" fn ndis_m_indicate_receive(_handle: u64, nbl: *mut NetBufferList, _port: u32, count: u32) -> u32 {
    let Some(r) = nt::with_host(|h| {
        let mut cur = nbl;
        for _ in 0..count.max(1) {
            if cur.is_null() {
                break;
            }
            // SAFETY: guest-built NBL chain with the real layout.
            let (first, next) = unsafe { ((*cur).first_net_buffer, (*cur).next) };
            let frame = collect_nb(first, 1514);
            if !frame.is_empty() {
                h.ndis.indicated_frames.push(frame);
            }
            cur = next;
        }
        STATUS_SUCCESS
    }) else {
        return STATUS_NOT_IMPLEMENTED;
    };
    r
}

extern "C" fn ndis_mmap_io_space(_handle: u64, phys: u64, size: u64, out_va: *mut *mut u8) -> u32 {
    let Some(r) = nt::with_host(|h| {
        if out_va.is_null() {
            return nt::STATUS_INVALID_PARAMETER;
        }
        let ptr = h.loader_alloc(size.max(1) as usize);
        if ptr.is_null() {
            return nt::STATUS_NO_MEMORY;
        }
        h.mmio_push(phys, size as usize, ptr);
        // SAFETY: guest provides a writable out pointer.
        unsafe { *out_va = ptr };
        STATUS_SUCCESS
    }) else {
        return STATUS_NOT_IMPLEMENTED;
    };
    r
}

extern "C" fn ndis_munmap_io_space(_handle: u64, va: *mut u8, _size: u64) {
    let _ = nt::with_host(|h| h.mmio_unmap(va));
}

extern "C" fn ndis_allocate_pool(_params: *const u8) -> *mut u8 {
    nt::with_host(|h| h.loader_alloc(256)).unwrap_or(ptr::null_mut())
}

extern "C" fn ndis_free_pool(pool: *mut u8) {
    let _ = nt::with_host(|h| h.loader_dealloc(pool));
}

extern "C" fn ndis_allocate_nbl(_pool: *mut c_void, _ctx_size: usize, _backfill: usize, mdl_chain: *mut Mdl) -> *mut NetBufferList {
    nt::with_host(|h| {
        let nb_mem = h.loader_alloc(core::mem::size_of::<NetBuffer>());
        let nbl_mem = h.loader_alloc(core::mem::size_of::<NetBufferList>());
        if nb_mem.is_null() || nbl_mem.is_null() {
            return ptr::null_mut();
        }
        let len = if mdl_chain.is_null() { 0 } else { unsafe { (*mdl_chain).byte_count as usize } };
        // SAFETY: fresh host pool memory sized for the structs.
        unsafe {
            ptr::write(nb_mem as *mut NetBuffer, NetBuffer::new(mdl_chain, len));
            ptr::write(nbl_mem as *mut NetBufferList, NetBufferList::new(nb_mem as *mut NetBuffer));
        }
        nbl_mem as *mut NetBufferList
    })
    .unwrap_or(ptr::null_mut())
}

extern "C" fn ndis_allocate_nb(_pool: *mut c_void, mdl_chain: *mut Mdl, offset: u32, length: u32) -> *mut NetBuffer {
    nt::with_host(|h| {
        let mem = h.loader_alloc(core::mem::size_of::<NetBuffer>());
        if mem.is_null() {
            return ptr::null_mut();
        }
        // SAFETY: fresh host pool memory.
        unsafe {
            let mut nb = NetBuffer::new(mdl_chain, length as usize);
            nb.data_offset = offset;
            ptr::write(mem as *mut NetBuffer, nb);
        }
        mem as *mut NetBuffer
    })
    .unwrap_or(ptr::null_mut())
}

extern "C" fn ndis_free_nbl(nbl: *mut NetBufferList) {
    let _ = nt::with_host(|h| {
        if nbl.is_null() {
            return;
        }
        // SAFETY: guest-allocated through the subset allocators above.
        let first = unsafe { (*nbl).first_net_buffer as *mut u8 };
        h.loader_dealloc(first);
        h.loader_dealloc(nbl as *mut u8);
    });
}

extern "C" fn ndis_free_nb(nb: *mut NetBuffer) {
    let _ = nt::with_host(|h| {
        if !nb.is_null() {
            h.loader_dealloc(nb as *mut u8);
        }
    });
}

/// Resolve an `ndis.sys` import name to a host function address.
pub fn resolve(name: Option<&str>) -> Option<usize> {
    Some(match name? {
        "NdisMRegisterMiniportDriver" => ndis_m_register_miniport_driver as *const () as usize,
        "NdisMSetMiniportAttributes" => ndis_m_set_miniport_attributes as *const () as usize,
        "NdisGetDataBuffer" => ndis_get_data_buffer as *const () as usize,
        "NdisMSendNetBufferListsComplete" => ndis_m_send_complete as *const () as usize,
        "NdisMIndicateReceiveNetBufferLists" => ndis_m_indicate_receive as *const () as usize,
        "NdisMMapIoSpace" => ndis_mmap_io_space as *const () as usize,
        "NdisMUnmapIoSpace" => ndis_munmap_io_space as *const () as usize,
        "NdisAllocateNetBufferListPool" => ndis_allocate_pool as *const () as usize,
        "NdisFreeNetBufferListPool" => ndis_free_pool as *const () as usize,
        "NdisAllocateNetBufferList" => ndis_allocate_nbl as *const () as usize,
        "NdisFreeNetBufferList" => ndis_free_nbl as *const () as usize,
        "NdisAllocateNetBuffer" => ndis_allocate_nb as *const () as usize,
        "NdisFreeNetBuffer" => ndis_free_nb as *const () as usize,
        "NdisInitializeWrapper" => ndis_initialize_wrapper as *const () as usize,
        "NdisMRegisterMiniport" => ndis_m_register_miniport as *const () as usize,
        "NdisGetFirstBufferFromPacket" => ndis_get_first_buffer_from_packet as *const () as usize,
        _ => return None,
    })
}

impl NtHost {
    /// Start the registered miniport: call `MiniportInitializeEx` with the
    /// real 3-argument signature and a filled `NDIS_MINIPORT_INIT_PARAMETERS`.
    pub fn ndis_start(&mut self) -> Result<(), u32> {
        let Some(chars) = self.ndis.chars else {
            self.log.push("NDIS: start requested but no miniport registered".to_string());
            return Err(nt::STATUS_INVALID_DEVICE_REQUEST);
        };
        if chars.initialize_ex == 0 {
            return Err(nt::STATUS_INVALID_DEVICE_REQUEST);
        }
        self.ndis.adapter_handle = (self as *mut NtHost as u64) ^ 0x1_0000;
        if chars.revision == 5 {
            // W_INITIALIZE_HANDLER(ErrorCode*, SelectedMediumIndex*, MediumArray,
            // MediumArraySize, MiniportAdapterContext, WrapperContext)
            let mediums = self.loader_alloc(4);
            if mediums.is_null() {
                return Err(nt::STATUS_NO_MEMORY);
            }
            // SAFETY: mediums is 4 bytes of host pool memory (NdisMedium802_3 = 0).
            unsafe { ptr::write_unaligned(mediums as *mut u32, 0u32) };
            let mut err_slot: u32 = 0;
            let mut sel_slot: u32 = 0;
            let prev = nt::set_current(self);
            let status = load::call_guest(
                chars.initialize_ex,
                &[&mut err_slot as *mut u32 as u64, &mut sel_slot as *mut u32 as u64, mediums as u64, 1, self.ndis.driver_context, 0],
            );
            nt::set_current(prev);
            self.loader_dealloc(mediums);
            if status != 0 || err_slot != 0 {
                return Err(if status != 0 { status } else { err_slot });
            }
            if self.ndis.adapter_ctx == 0 {
                self.ndis.adapter_ctx = self.ndis.driver_context;
            }
            self.log.push("NDIS5: miniport initialized".to_string());
            return Ok(());
        }
        // NDIS_MINIPORT_INIT_PARAMETERS (72 bytes) + an empty resource list.
        let params_mem = self.loader_alloc(72 + 16);
        if params_mem.is_null() {
            return Err(nt::STATUS_NO_MEMORY);
        }
        // SAFETY: params_mem is fresh pool memory of 88 bytes.
        unsafe {
            ptr::write_bytes(params_mem, 0, 88);
            // Header: Type=0 (subset), Size=72@2, Revision=1@4.
            ptr::write_unaligned(params_mem.add(2) as *mut u16, 72u16);
            ptr::write_unaligned(params_mem.add(4) as *mut u16, 1u16);
            // AllocatedResources@16 -> empty CM_PARTIAL_RESOURCE_LIST (Version=1, Count=0).
            let res = params_mem.add(72);
            ptr::write_unaligned(res as *mut u16, 1u16);
            ptr::write_unaligned(params_mem.add(16) as *mut *mut u8, res);
            // IfIndex@40 = 1.
            ptr::write_unaligned(params_mem.add(40) as *mut u32, 1u32);
        }
        self.ndis.adapter_handle = (self as *mut NtHost as u64) ^ 0x1_0000;
        let prev = nt::set_current(self);
        let status = load::call_guest(chars.initialize_ex, &[self.ndis.adapter_handle, self.ndis.driver_context, params_mem as u64]);
        nt::set_current(prev);
        self.loader_dealloc(params_mem);
        if status != 0 {
            return Err(status);
        }
        if self.ndis.adapter_ctx == 0 {
            self.ndis.adapter_ctx = self.ndis.adapter_handle;
        }
        self.log.push("NDIS: miniport initialized".to_string());
        Ok(())
    }

    fn build_nbl(&mut self, frame: &[u8]) -> (*mut u8, Box<Mdl>, Box<NetBuffer>, Box<NetBufferList>) {
        let buf = self.loader_alloc(frame.len().max(1));
        // SAFETY: buf holds frame.len() bytes.
        unsafe { ptr::copy_nonoverlapping(frame.as_ptr(), buf, frame.len()) };
        let mdl = Box::new(Mdl::new(buf, frame.len()));
        let mdl_ptr = &*mdl as *const Mdl as *mut Mdl;
        let nb = Box::new(NetBuffer::new(mdl_ptr, frame.len()));
        let nb_ptr = &*nb as *const NetBuffer as *mut NetBuffer;
        let nbl = Box::new(NetBufferList::new(nb_ptr));
        (buf, mdl, nb, nbl)
    }

    /// Hand one frame to the guest miniport's send handler, then transmit
    /// the (possibly guest-modified) bytes through `nic`.
    pub fn ndis_send(&mut self, nic: &mut dyn Nic, frame: &[u8]) -> Result<(), u32> {
        let Some(chars) = self.ndis.chars else { return Err(nt::STATUS_INVALID_DEVICE_REQUEST) };
        if chars.send == 0 {
            return Err(nt::STATUS_INVALID_DEVICE_REQUEST);
        }
        if chars.revision == 5 {
            // NDIS5 packet path: _NDIS_PACKET.Private{PhysicalCount@0,
            // TotalLength@4, Head@8, Tail@16} + one MDL buffer.
            let buf = self.loader_alloc(frame.len().max(1));
            if buf.is_null() {
                return Err(nt::STATUS_NO_MEMORY);
            }
            // SAFETY: buf holds frame.len() bytes.
            unsafe { ptr::copy_nonoverlapping(frame.as_ptr(), buf, frame.len()) };
            let mdl = Box::new(Mdl::new(buf, frame.len()));
            let mdl_ptr = &*mdl as *const Mdl as *mut Mdl;
            let packet = self.loader_alloc(0x40);
            if packet.is_null() {
                self.loader_dealloc(buf);
                return Err(nt::STATUS_NO_MEMORY);
            }
            // SAFETY: packet is fresh host pool memory of 0x40 bytes.
            unsafe {
                ptr::write_unaligned(packet as *mut u32, 1u32); // PhysicalCount
                ptr::write_unaligned(packet.add(4) as *mut u32, frame.len() as u32); // TotalLength
                ptr::write_unaligned(packet.add(8) as *mut *mut Mdl, mdl_ptr); // Head
                ptr::write_unaligned(packet.add(16) as *mut *mut Mdl, mdl_ptr); // Tail
            }
            let prev = nt::set_current(self);
            let status = load::call_guest(chars.send, &[self.ndis.adapter_ctx, packet as u64, 0]);
            nt::set_current(prev);
            if status != 0 {
                self.loader_dealloc(packet);
                self.loader_dealloc(buf);
                return Err(status);
            }
            // SAFETY: buf still host-owned with frame.len() bytes (guest may stamp it).
            let wire = unsafe { core::slice::from_raw_parts(buf, frame.len()) }.to_vec();
            self.loader_dealloc(packet);
            self.loader_dealloc(buf);
            return nic.send(&wire).map_err(|_| nt::STATUS_INVALID_DEVICE_REQUEST);
        }
        let (buf, _mdl, _nb, nbl) = self.build_nbl(frame);
        let prev = nt::set_current(self);
        let status = load::call_guest4(chars.send, self.ndis.adapter_ctx, &*nbl as *const NetBufferList as *mut NetBufferList as u64, 0, 0);
        nt::set_current(prev);
        if status != 0 {
            self.loader_dealloc(buf);
            return Err(status);
        }
        // SAFETY: buf is still host-owned with frame.len() bytes.
        let wire = unsafe { core::slice::from_raw_parts(buf, frame.len()) }.to_vec();
        self.loader_dealloc(buf);
        nic.send(&wire).map_err(|_| nt::STATUS_INVALID_DEVICE_REQUEST)
    }

    /// Poll point: call the guest's `CheckForHangHandlerEx` (the subset's
    /// trigger for guest-driven receive indication). Returns its status.
    pub fn ndis_check_for_hang(&mut self) -> Result<bool, u32> {
        let Some(chars) = self.ndis.chars else { return Err(nt::STATUS_INVALID_DEVICE_REQUEST) };
        if chars.check_for_hang == 0 {
            return Ok(false);
        }
        let prev = nt::set_current(self);
        let status = load::call_guest(chars.check_for_hang, &[self.ndis.adapter_ctx]);
        nt::set_current(prev);
        if status != 0 {
            return Err(status);
        }
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn real_ndis_layout_offsets() {
        assert_eq!(core::mem::offset_of!(NetBufferList, first_net_buffer), 0x08);
        assert_eq!(core::mem::offset_of!(NetBufferList, ndis_pool_handle), 0x20);
        assert_eq!(core::mem::offset_of!(NetBufferList, source_handle), 0x70);
        assert_eq!(core::mem::offset_of!(NetBufferList, status), 0x84);
        assert_eq!(core::mem::offset_of!(NetBuffer, current_mdl), 0x08);
        assert_eq!(core::mem::offset_of!(NetBuffer, data_length), 0x18);
        assert_eq!(core::mem::offset_of!(NetBuffer, mdl_chain), 0x20);
        assert_eq!(core::mem::offset_of!(NetBuffer, data_offset), 0x28);
        assert_eq!(core::mem::offset_of!(NetBuffer, data_physical_address), 0xA0);
    }
}
