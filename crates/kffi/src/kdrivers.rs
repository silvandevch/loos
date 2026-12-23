//! In-kernel registry of driver images loaded at runtime (boot modules and
//! downloads). Each `.ko`/`.sys` keeps its host model and mapped image alive
//! for the lifetime of the kernel, and loaded drivers can be cleaned up when
//! the driver manager rolls one back.

use alloc::boxed::Box;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::cell::UnsafeCell;
use core::ptr;
use loos_drivers::{BusKind, Device};
use loos_kmod::host::LinuxHost;
use loos_kmod::load::{
    call_cleanup, call_native_cleanup, call_native_init, load_and_init, load_native, NativeDevice,
};
use loos_kmod::LoadedKo;
use loos_syshost::load::load_and_start;
use loos_syshost::nt::{NtHost, UnicodeString};
use loos_syshost::LoadedSys;

#[cfg(target_os = "none")]
unsafe extern "C" {
    fn rtc_unix() -> u64;
}

/// Feed the kernel wall clock to `loos-security` before a signature or
/// certificate-validity check (the host uses the system clock itself).
pub(crate) fn sync_clock() {
    #[cfg(target_os = "none")]
    {
        // SAFETY: RTC read helper in ktime.c, BSP-only boot/driver path.
        let t = unsafe { rtc_unix() } as i64;
        loos_security::codesign::set_wall_clock(t);
    }
}

/// Hardware resources for a downloaded driver's PCI function.
#[derive(Clone, Copy)]
pub(crate) struct PciRuntime {
    /// PCI vendor ID.
    pub vendor: u16,
    /// PCI device ID.
    pub device: u16,
    /// Subsystem vendor.
    pub subsystem_vendor: u16,
    /// Subsystem device.
    pub subsystem: u16,
    /// Packed class code.
    pub class_code: u32,
    /// BAR0 physical base.
    pub bar_phys: u64,
    /// BAR0 size in bytes.
    pub bar_size: u64,
    /// Identity-mapped BAR0 pointer (null when the BAR was not mapped).
    pub bar_ptr: *mut u8,
    /// Legacy interrupt line.
    pub irq: u32,
}

impl PciRuntime {
    pub(crate) fn fake(dev: &Device) -> Self {
        PciRuntime {
            vendor: dev.id.vendor,
            device: dev.id.device,
            subsystem_vendor: dev.id.subsystem_vendor,
            subsystem: dev.id.subsystem,
            class_code: dev.id.class_code,
            bar_phys: 0xF800_0000,
            bar_size: 0x1000,
            bar_ptr: ptr::null_mut(),
            irq: 11,
        }
    }
}

struct KoEntry {
    id: String,
    key: String,
    host: Box<LinuxHost>,
    loaded: LoadedKo,
}

struct SysEntry {
    id: String,
    key: String,
    host: Box<NtHost>,
    _loaded: LoadedSys,
    fdo: Option<String>,
}

struct KoSlot(UnsafeCell<Vec<KoEntry>>);
// SAFETY: only touched from the BSP main loop / driver installation path.
unsafe impl Sync for KoSlot {}
static KO: KoSlot = KoSlot(UnsafeCell::new(Vec::new()));

struct SysSlot(UnsafeCell<Vec<SysEntry>>);
// SAFETY: only touched from the BSP main loop / driver installation path.
unsafe impl Sync for SysSlot {}
static SYS: SysSlot = SysSlot(UnsafeCell::new(Vec::new()));

struct NativeEntry {
    id: String,
    key: String,
    loaded: LoadedKo,
}

struct NativeSlot(UnsafeCell<Vec<NativeEntry>>);
// SAFETY: only touched from the BSP main loop / driver installation path.
unsafe impl Sync for NativeSlot {}
static NATIVE: NativeSlot = NativeSlot(UnsafeCell::new(Vec::new()));

fn ko_entries() -> &'static mut Vec<KoEntry> {
    // SAFETY: see the Sync impls above.
    unsafe { &mut *KO.0.get() }
}

fn sys_entries() -> &'static mut Vec<SysEntry> {
    // SAFETY: see the Sync impls above.
    unsafe { &mut *SYS.0.get() }
}

fn native_entries() -> &'static mut Vec<NativeEntry> {
    // SAFETY: see the Sync impls above.
    unsafe { &mut *NATIVE.0.get() }
}

/// Load a `.ko` image into its own Linux host. Returns the raw
/// `init_module` status (0 = success). `device`/`pci` describe the hardware
/// the driver should bind to; with `None` (boot modules) the host has no
/// devices.
pub(crate) fn load_ko_module(
    id: &str,
    key: &str,
    bytes: &[u8],
    device: Option<&Device>,
    pci: Option<PciRuntime>,
) -> Result<i32, String> {
    if bytes.is_empty() {
        return Err("empty module".to_string());
    }
    sync_clock();
    if !loos_kmod::load::loos_signature_ok(bytes) {
        return Err("module is unsigned or its LoOS signature does not verify against the pinned root".to_string());
    }
    let img = loos_kmod::elf::parse(bytes).map_err(|e| e.to_string())?;
    let assessment = loos_kmod::elf::assess(&img, loos_kmod::host::KNOWN_SYMBOLS, &loos_kmod::host::kernel_crcs());
    if !assessment.runnable() {
        return Err(assessment.plain);
    }
    let _ = unload_ko(key, id);
    let mut host = Box::new(LinuxHost::new());
    let mut pci_index = None;
    if let Some(dev) = device {
        if dev.id.bus == BusKind::Pci {
            let p = pci.unwrap_or_else(|| PciRuntime::fake(dev));
            host.add_pci_device_ex(p.vendor, p.device, p.subsystem_vendor, p.subsystem, p.class_code, p.bar_phys, p.bar_size, p.irq);
            if !p.bar_ptr.is_null() && p.bar_size > 0 {
                // SAFETY: the kernel keeps BAR MMIO mapped for the host lifetime.
                unsafe { host.mmio_attach(p.bar_phys, p.bar_size as usize, p.bar_ptr) };
            }
            pci_index = Some(0usize);
        } else {
            let name = if !dev.id.acpi_hid.is_empty() {
                dev.id.acpi_hid.clone()
            } else if !dev.id.name_hint.is_empty() {
                dev.id.name_hint.clone()
            } else {
                "loos-platform".to_string()
            };
            host.add_platform_device(&name, 0, &[]);
        }
    }
    let (loaded, status) = load_and_init(&mut host, bytes)?;
    if status != 0 {
        return Ok(status);
    }
    if let Some(idx) = pci_index {
        let bound = host.pci_drivers.iter().any(|d| d.bound.iter().any(|(di, _)| *di == idx));
        if !bound {
            let _ = call_cleanup(&mut host, &loaded);
            let dev = device.expect("pci_index implies a device");
            return Err(format!(
                "{} loaded but did not bind to PCI {:04x}:{:04x}",
                id, dev.id.vendor, dev.id.device
            ));
        }
    }
    ko_entries().push(KoEntry { id: id.to_string(), key: key.to_string(), host, loaded });
    Ok(0)
}

/// Unload a previously loaded `.ko` (calls `cleanup_module`).
pub(crate) fn unload_ko(key: &str, id: &str) -> bool {
    let entries = ko_entries();
    let Some(pos) = entries.iter().position(|e| e.key == key && e.id == id) else { return false };
    let mut entry = entries.remove(pos);
    let _ = call_cleanup(&mut entry.host, &entry.loaded);
    true
}

/// Number of `.ko` images currently loaded.
pub(crate) fn ko_count() -> usize {
    ko_entries().len()
}

/// Load a native LoOS ELF driver (self-contained `init_module(NativeDevice*)`
/// / `cleanup_module()`, no host imports). Returns the init status.
pub(crate) fn load_native_module(
    id: &str,
    key: &str,
    bytes: &[u8],
    device: Option<&Device>,
    pci: Option<PciRuntime>,
) -> Result<i32, String> {
    if bytes.is_empty() {
        return Err("empty native driver".to_string());
    }
    sync_clock();
    if !loos_kmod::load::loos_signature_ok(bytes) {
        return Err("driver is unsigned or its LoOS signature does not verify against the pinned root".to_string());
    }
    let loaded = load_native(bytes)?;
    let _ = unload_native(key, id);
    let mut dev = NativeDevice {
        vendor: 0,
        device: 0,
        subsystem_vendor: 0,
        subsystem: 0,
        class_code: 0,
        irq: 0,
        bar0_phys: 0,
        bar0_size: 0,
        bar0_ptr: ptr::null_mut(),
    };
    if let Some(d) = device {
        dev.class_code = d.id.class_code;
        if d.id.bus == BusKind::Pci {
            let p = pci.unwrap_or_else(|| PciRuntime::fake(d));
            dev.vendor = p.vendor;
            dev.device = p.device;
            dev.subsystem_vendor = p.subsystem_vendor;
            dev.subsystem = p.subsystem;
            dev.class_code = p.class_code;
            dev.irq = p.irq;
            dev.bar0_phys = p.bar_phys;
            dev.bar0_size = p.bar_size;
            dev.bar0_ptr = p.bar_ptr;
        }
    }
    let status = call_native_init(&loaded, &dev);
    if status != 0 {
        let _ = call_native_cleanup(&loaded);
        return Ok(status);
    }
    native_entries().push(NativeEntry { id: id.to_string(), key: key.to_string(), loaded });
    Ok(0)
}

/// Unload a native LoOS driver (calls its optional `cleanup_module`).
pub(crate) fn unload_native(key: &str, id: &str) -> bool {
    let entries = native_entries();
    let Some(pos) = entries.iter().position(|e| e.key == key && e.id == id) else { return false };
    let entry = entries.remove(pos);
    let _ = call_native_cleanup(&entry.loaded);
    true
}

/// Number of native LoOS ELF drivers currently loaded.
#[allow(dead_code)]
pub(crate) fn native_count() -> usize {
    native_entries().len()
}

/// Echo-IOCTL self-test against any loaded `.ko` that registered `loos_test`.
pub(crate) fn ko_echo_test() -> i32 {
    for entry in ko_entries().iter_mut() {
        let Ok(idx) = entry.host.chr_open("loos_test") else { continue };
        let mut buf = *b"AB";
        let rc = entry.host.chr_ioctl(idx, 0x222000, buf.as_mut_ptr() as u64);
        if rc == 2 && &buf == b"BC" {
            return 0;
        }
    }
    -1
}

fn load_sys_signature_ok(bytes: &[u8]) -> bool {
    loos_syshost::pe::loos_signature_ok(bytes)
}

/// Load a `.sys` image into its own NT host and start the matching device
/// lifecycle (NDIS/DXGK/KMDF/PnP/class). Returns the raw DriverEntry status.
pub(crate) fn load_sys_module(
    id: &str,
    key: &str,
    bytes: &[u8],
    device: Option<&Device>,
    pci: Option<PciRuntime>,
) -> Result<i32, String> {
    if bytes.is_empty() {
        return Err("empty driver image".to_string());
    }
    sync_clock();
    if !load_sys_signature_ok(bytes) {
        return Err("driver is unsigned or its LoOS signature does not verify against the pinned root".to_string());
    }
    let img = loos_syshost::pe::parse(bytes).map_err(|e| format!("{e:?}"))?;
    let assessment = loos_syshost::pe::assess(&img, loos_syshost::nt::KNOWN_IMPORTS);
    if !assessment.runnable() {
        return Err(assessment.plain);
    }
    let _ = unload_sys(key, id);
    let mut host = Box::new(NtHost::new());
    if let Some(dev) = device {
        if let Some(p) = pci {
            if !p.bar_ptr.is_null() && p.bar_size > 0 {
                // SAFETY: the kernel keeps BAR MMIO mapped for the host lifetime.
                unsafe { host.mmio_attach(p.bar_phys, p.bar_size as usize, p.bar_ptr) };
            }
            let _ = (dev, &p);
        }
    }
    let (loaded, status) = load_and_start(&mut host, bytes)?;
    if status != 0 {
        return Ok(status as i32);
    }
    let mut fdo = None;
    if host.ndis.chars.is_some() {
        if let Err(st) = host.ndis_start() {
            return Err(format!("NDIS miniport initialization failed ({st:#x})"));
        }
    } else if host.dxgk.full.is_some() {
        if let Err(st) = host.dxgk_start_adapter_full("\\Device\\LoosDxgkPdo") {
            return Err(format!("DXGK adapter start failed ({st:#x})"));
        }
    } else if host.dxgk.chars.is_some() {
        if let Err(st) = host.dxgk_start_adapter() {
            return Err(format!("DXGK adapter start failed ({st:#x})"));
        }
    } else if host.kmdf.bound {
        let name: Vec<u16> = "\\Device\\LoosKmdfPdo".encode_utf16().chain(core::iter::once(0)).collect();
        let us = UnicodeString {
            len: ((name.len() - 1) * 2) as u16,
            max_len: (name.len() * 2) as u16,
            buffer: name.as_ptr() as *mut u16,
        };
        let res = pci.and_then(|p| (p.bar_size > 0).then_some((p.bar_phys, p.bar_size as u32, p.irq, p.irq)));
        if let Err(st) = host.kmdf_add_device_with_resources(&us, res) {
            return Err(format!("KMDF device add failed ({st:#x})"));
        }
    } else if host.has_add_device() {
        let before: Vec<String> = host.device_names().into_iter().map(String::from).collect();
        let pdo_name = format!("\\Device\\LoosPdo{}", sys_entries().len());
        if let Err(st) = host.pnp_add_device(&pdo_name) {
            return Err(format!("PnP AddDevice failed ({st:#x})"));
        }
        let after: Vec<String> = host.device_names().into_iter().map(String::from).collect();
        let new_fdo = after.into_iter().find(|n| !before.iter().any(|b| b == n) && n != &pdo_name);
        let Some(fdo_name) = new_fdo else {
            return Err("AddDevice did not create a functional device object".to_string());
        };
        let start_status = match pci {
            Some(p) if p.bar_size > 0 => {
                host.pnp_start_device_with_resources(&fdo_name, p.bar_phys, p.bar_size as u32, p.irq, p.irq)
            }
            _ => host.pnp_start_device(&fdo_name),
        };
        if start_status != 0 {
            let _ = host.pnp_remove_device(&fdo_name);
            host.unload_driver();
            return Err(format!("PnP StartDevice failed ({start_status:#x})"));
        }
        fdo = Some(fdo_name);
    }
    sys_entries().push(SysEntry { id: id.to_string(), key: key.to_string(), host, _loaded: loaded, fdo });
    Ok(0)
}

/// Unload a loaded `.sys` image (removes any PnP FDO and calls DriverUnload).
pub(crate) fn unload_sys(key: &str, id: &str) -> bool {
    let entries = sys_entries();
    let Some(pos) = entries.iter().position(|e| e.key == key && e.id == id) else { return false };
    let mut entry = entries.remove(pos);
    if let Some(fdo) = entry.fdo.take() {
        let _ = entry.host.pnp_remove_device(&fdo);
    }
    entry.host.unload_driver();
    true
}

/// Number of `.sys` images currently loaded.
pub(crate) fn sys_count() -> usize {
    sys_entries().len()
}

/// Echo-IOCTL self-test against any loaded `.sys` that registered
/// `\DosDevices\LoosEcho`.
pub(crate) fn sys_echo_test() -> i32 {
    for entry in sys_entries().iter_mut() {
        let mut out = [0u8; 4];
        let (status, n) = entry.host.device_control("\\DosDevices\\LoosEcho", 0x222000, b"AB", &mut out);
        if status == 0 && n == 2 && &out[..2] == b"BC" {
            return 0;
        }
    }
    -1
}
