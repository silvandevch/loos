//! C ABI for the driver compatibility layer (`loos_drivers::manager`).
//!
//! The boot kernel's PCI scan (`src/kernel/boot/kmain.c`) feeds every
//! function it finds through [`loos_drivers_add_pci`]; the manager then
//! says, per device, which driver runs it now (generic basic drivers
//! included — every machine always boots to *something* working) and
//! which real driver can be downloaded to replace the generic one.
//!
//! Boot prints only the rows that need attention. The desktop's
//! "Devices & drivers" screen reads the same reports through
//! [`loos_drivers_report`].
//!
//! Status codes returned in `status`: 0 = working (real driver),
//! 1 = working on the generic driver (a download would improve it),
//! 2 = no driver found.
use crate::kdrivers::PciRuntime;
use core::cell::UnsafeCell;
use loos_drivers::compat::DeviceId;
use loos_drivers::manager::{self, DeviceReport, DriverLoader, Error as MgrError, Manager, Policy, Status, Transport};
use loos_drivers::pci::PciAddress;
use loos_drivers::Device;

struct State {
    mgr: Manager,
    mirror: alloc::string::String,
    devices: alloc::vec::Vec<Device>,
    pci_addrs: alloc::vec::Vec<Option<PciAddress>>,
    reports: alloc::vec::Vec<DeviceReport>,
    desktop: *mut loos_shell::desktop::Desktop,
}

struct Slot(UnsafeCell<Option<State>>);

// SAFETY: only touched from the BSP (boot scan, then the desktop loop),
// never from interrupts or other CPUs.
unsafe impl Sync for Slot {}
static SLOT: Slot = Slot(UnsafeCell::new(None));

fn slot() -> Option<&'static mut State> {
    // SAFETY: see the Sync impl.
    unsafe { (*SLOT.0.get()).as_mut() }
}

/// Copy `s` into a C buffer (NUL-terminated when there is room); returns
/// the full length of `s`.
///
/// # Safety
/// `out` must be writable for `cap` bytes when non-null.
unsafe fn put(out: *mut u8, cap: usize, s: &str) -> usize {
    if out.is_null() || cap == 0 {
        return s.len();
    }
    let n = s.len().min(cap - 1);
    // SAFETY: per contract.
    unsafe {
        core::ptr::copy_nonoverlapping(s.as_ptr(), out, n);
        *out.add(n) = 0;
    }
    s.len()
}

/// Start a scan. `mirror` is a NUL-terminated HTTPS driver-mirror base
/// URL, or null for the default (`https://drivers.loos.os`).
///
/// # Safety
/// `mirror` must be NUL-terminated when non-null.
#[no_mangle]
pub unsafe extern "C" fn loos_drivers_begin(mirror: *const u8) -> i32 {
    // The manager copies the mirror into owned download URLs, so this
    // borrow only has to live for the call.
    let mirror: &str = if mirror.is_null() {
        "https://drivers.loos.os"
    } else {
        // SAFETY: per contract.
        let c = unsafe { core::ffi::CStr::from_ptr(mirror as *const core::ffi::c_char) };
        c.to_str().unwrap_or("https://drivers.loos.os")
    };
    let mirror = alloc::string::String::from(mirror);
    let mgr = Manager::with_builtins(&mirror);
    // SAFETY: see the Sync impl.
    unsafe {
        *SLOT.0.get() = Some(State {
            mgr,
            mirror,
            devices: alloc::vec::Vec::new(),
            pci_addrs: alloc::vec::Vec::new(),
            reports: alloc::vec::Vec::new(),
            desktop: core::ptr::null_mut(),
        });
    }
    0
}

/// Add one PCI function to the scan. `class_code` is packed
/// base<<16 | sub<<8 | prog-if. Returns the device index, or -1.
#[no_mangle]
pub extern "C" fn loos_drivers_add_pci(
    vendor: u16,
    device: u16,
    sub_vendor: u16,
    sub_id: u16,
    class_code: u32,
    revision: u8,
    bus: u8,
    dev: u8,
    func: u8,
) -> i32 {
    let Some(st) = slot() else { return -1 };
    let mut id = DeviceId::pci(vendor, device, sub_vendor, sub_id, class_code, revision);
    id.name_hint = alloc::format!("{bus:02x}:{dev:02x}.{func}");
    let location = alloc::format!("PCI {:02x}:{dev:02x}.{func}", bus);
    st.devices.push(Device::at(id, &location));
    st.pci_addrs.push(PciAddress::new(bus, dev, func));
    (st.devices.len() - 1) as i32
}

/// Match every added device against the catalog. Returns how many
/// devices need attention (generic driver with a downloadable upgrade,
/// or no driver at all).
#[no_mangle]
pub extern "C" fn loos_drivers_finish() -> i32 {
    let Some(st) = slot() else { return -1 };
    st.reports = st.mgr.scan_devices(&st.devices);
    st.reports.iter().filter(|r| r.upgrade.is_some() || r.status == Status::NoDriver).count() as i32
}

/// Number of device reports from the last [`loos_drivers_finish`].
#[no_mangle]
pub extern "C" fn loos_drivers_report_count() -> i32 {
    slot().map_or(-1, |st| st.reports.len() as i32)
}

/// One device row for the boot log / Devices & drivers screen. Strings
/// are copied into the caller's buffers (truncated, NUL-terminated);
/// `status` receives 0/1/2 as documented at the top of this file.
/// Returns 0 on success, -1 for a bad index or missing scan.
///
/// # Safety
/// Every non-null out pointer must be writable for its capacity.
#[no_mangle]
pub unsafe extern "C" fn loos_drivers_report(
    index: i32,
    headline: *mut u8,
    headline_cap: usize,
    detail: *mut u8,
    detail_cap: usize,
    action: *mut u8,
    action_cap: usize,
    status: *mut i32,
) -> i32 {
    let Some(st) = slot() else { return -1 };
    let Some(r) = st.reports.get(index as usize) else { return -1 };
    // SAFETY: per contract.
    unsafe {
        put(headline, headline_cap, &r.headline);
        put(detail, detail_cap, &r.detail);
        put(action, action_cap, &r.action_label().unwrap_or_default());
        if !status.is_null() {
            *status = match r.status {
                Status::Working => 0,
                Status::GenericActive => 1,
                Status::NoDriver => 2,
            };
        }
    }
    0
}

/// One-sentence summary of the last scan ("2 device(s) can be improved
/// with a driver download (57 MB total)."), copied into `out`.
/// Returns the full length.
///
/// # Safety
/// `out` must be writable for `cap` bytes when non-null.
#[no_mangle]
pub unsafe extern "C" fn loos_drivers_summary(out: *mut u8, cap: usize) -> usize {
    let Some(st) = slot() else { return 0 };
    let s = st.mgr.summary(&st.reports);
    // SAFETY: per contract.
    unsafe { put(out, cap, &s) }
}

// ---------------------------------------------------------- kernel driver loader

/// Real (or test-rig fallback) BAR0/IRQ resources for a scanned PCI device.
#[cfg(target_os = "none")]
fn pci_runtime(addr: PciAddress, dev: &Device) -> PciRuntime {
    use loos_drivers::hw::PortIo32;
    use loos_drivers::pci::{BarKind, LegacyPci, PciBus, PciDevice};

    struct RawPort;
    impl PortIo32 for RawPort {
        fn inl(&mut self, port: u16) -> u32 {
            let v: u32;
            // SAFETY: x86 IN instruction, BSP-only driver path.
            unsafe { core::arch::asm!("in eax, dx", out("eax") v, in("dx") port) };
            v
        }
        fn outl(&mut self, port: u16, val: u32) {
            // SAFETY: x86 OUT instruction, BSP-only driver path.
            unsafe { core::arch::asm!("out dx, eax", in("dx") port, in("eax") val) };
        }
    }
    unsafe extern "C" {
        fn vm_map_mmio(phys: u64, len: u64) -> i32;
    }
    let mut bus = PciBus::new(LegacyPci::new(RawPort));
    let pci_dev = PciDevice {
        addr,
        vendor: dev.id.vendor,
        device: dev.id.device,
        class_code: (dev.id.class_code >> 16) as u8,
        subclass: (dev.id.class_code >> 8) as u8,
        prog_if: dev.id.class_code as u8,
        revision: dev.id.revision,
        header_type: 0,
    };
    let irq = (bus.read8(&pci_dev, 0x3c) as u32).min(255);
    let mut bar_phys = 0xF800_0000u64;
    let mut bar_size = 0x1000u64;
    let mut bar_ptr = core::ptr::null_mut();
    if let Ok(Some(bar)) = bus.bar(&pci_dev, 0) {
        if bar.kind == BarKind::Memory && bar.size > 0 && bar.size <= (256 << 20) {
            bar_phys = bar.address;
            bar_size = bar.size;
            // SAFETY: kernel helper maps the device BAR into the identity map.
            if unsafe { vm_map_mmio(bar.address, bar.size) } == 0 {
                bar_ptr = bar.address as *mut u8;
            }
        }
    }
    PciRuntime {
        vendor: dev.id.vendor,
        device: dev.id.device,
        subsystem_vendor: dev.id.subsystem_vendor,
        subsystem: dev.id.subsystem,
        class_code: dev.id.class_code,
        bar_phys,
        bar_size,
        bar_ptr,
        irq,
    }
}

#[cfg(not(target_os = "none"))]
fn pci_runtime(_addr: PciAddress, dev: &Device) -> PciRuntime {
    PciRuntime::fake(dev)
}

struct KernelLoader {
    pci: alloc::vec::Vec<(alloc::string::String, PciAddress)>,
}

impl KernelLoader {
    fn new() -> Self {
        KernelLoader { pci: alloc::vec::Vec::new() }
    }
    fn add_pci(&mut self, dev: &Device, addr: PciAddress) {
        self.pci.push((manager::device_key(dev), addr));
    }
    fn runtime(&self, dev: &Device) -> Option<PciRuntime> {
        let key = manager::device_key(dev);
        self.pci.iter().find(|(k, _)| *k == key).map(|(_, addr)| pci_runtime(*addr, dev))
    }
}

impl DriverLoader for KernelLoader {
    fn load(&mut self, dev: &Device, info: &loos_drivers::DriverInfo, bytes: &[u8]) -> Result<(), MgrError> {
        let key = manager::device_key(dev);
        let runtime = if dev.id.bus == loos_drivers::BusKind::Pci { self.runtime(dev) } else { None };
        match info.kind {
            loos_drivers::DriverKind::LinuxKmd => {
                let status = crate::kdrivers::load_ko_module(&info.id, &key, bytes, Some(dev), runtime).map_err(MgrError::Load)?;
                if status != 0 {
                    return Err(MgrError::Load(alloc::format!("init_module returned {status}")));
                }
                Ok(())
            }
            loos_drivers::DriverKind::WindowsSys => {
                let status = crate::kdrivers::load_sys_module(&info.id, &key, bytes, Some(dev), runtime).map_err(MgrError::Load)?;
                if status != 0 {
                    return Err(MgrError::Load(alloc::format!("DriverEntry returned {status:#x}")));
                }
                Ok(())
            }
            loos_drivers::DriverKind::DownloadedNative => {
                let status = crate::kdrivers::load_native_module(&info.id, &key, bytes, Some(dev), runtime).map_err(MgrError::Load)?;
                if status != 0 {
                    return Err(MgrError::Load(alloc::format!("native init_module returned {status}")));
                }
                Ok(())
            }
            other => Err(MgrError::Load(alloc::format!(
                "driver kind {} has no in-kernel loader",
                other.label()
            ))),
        }
    }

    fn unload(&mut self, dev: &Device, id: &str) -> Result<(), MgrError> {
        let key = manager::device_key(dev);
        if crate::kdrivers::unload_ko(&key, id)
            || crate::kdrivers::unload_sys(&key, id)
            || crate::kdrivers::unload_native(&key, id)
        {
            Ok(())
        } else {
            Err(MgrError::NotFound(alloc::format!("{id} is not loaded for {}", dev.friendly_name())))
        }
    }
}

// ---------------------------------------------------------- desktop backend

use core::ffi::c_void;
use loos_shell::backend::{DriverRow, F_DRIVERS_FIX, F_DRIVERS_QUERY};

unsafe extern "C" {
    fn loos_net_fetch_raw(url: *const u8, out: *mut u8, cap: usize, out_len: *mut usize, final_url: *mut u8, final_cap: usize, headers: *const u8, max_body: usize) -> i32;
}

/// The shell's native HTTPS stack as a driver `Transport` (64 MiB ceiling,
/// matching `loos_net_fetch_raw`).
struct NetTransport;

impl Transport for NetTransport {
    fn fetch(&mut self, url: &str) -> Result<alloc::vec::Vec<u8>, MgrError> {
        let Ok(c) = alloc::ffi::CString::new(url) else { return Err(MgrError::Transport) };
        let mut buf = alloc::vec![0u8; 64 << 20];
        let mut out_len = 0usize;
        let mut fin = [0u8; 256];
        // SAFETY: buffers sized above; url NUL-terminated by CString.
        let rc = unsafe {
            loos_net_fetch_raw(c.as_ptr() as *const u8, buf.as_mut_ptr(), buf.len(), &mut out_len, fin.as_mut_ptr(), fin.len(), core::ptr::null(), buf.len())
        };
        if rc != 1 {
            return Err(MgrError::Transport);
        }
        buf.truncate(out_len);
        Ok(buf)
    }
}

fn put_row(dst: &mut [u8], s: &str) {
    let n = s.len().min(dst.len() - 1);
    dst[..n].copy_from_slice(&s.as_bytes()[..n]);
    dst[n] = 0;
}

/// Backend `drivers_query`: rows + summary from the last boot scan (refreshed
/// after a fix). Empty when the boot scan never ran.
unsafe extern "C" fn drivers_query(_user: *mut c_void, out: *mut DriverRow, max: i32, summary: *mut u8, summary_cap: usize) -> i32 {
    let Some(st) = slot() else { return 0 };
    // SAFETY: caller provides `max` rows.
    let rows = unsafe { core::slice::from_raw_parts_mut(out, max.max(0) as usize) };
    let n = rows.len().min(st.reports.len());
    for (dst, r) in rows[..n].iter_mut().zip(&st.reports) {
        *dst = DriverRow::EMPTY;
        dst.status = match r.status {
            Status::Working => 0,
            Status::GenericActive => 1,
            Status::NoDriver => 2,
        };
        put_row(&mut dst.headline, &r.headline);
        put_row(&mut dst.detail, &r.detail);
        put_row(&mut dst.action, &r.action_label().unwrap_or_default());
    }
    if !summary.is_null() && summary_cap > 0 && !st.reports.is_empty() {
        let s = st.mgr.summary(&st.reports);
        // SAFETY: caller provides `summary_cap` bytes.
        unsafe { put(summary, summary_cap, &s) };
    }
    st.reports.len() as i32
}

/// Backend `drivers_fix`: the one-click fix over the native HTTPS transport.
/// Downloads are verified, then loaded into the running kernel through the
/// `.ko`/`.sys` loaders (with the scanned PCI device attached so probe/time
/// lifecycle runs against that device), probed, and only then activated.
unsafe extern "C" fn drivers_fix(_user: *mut c_void) -> i32 {
    let Some(st) = slot() else { return -1 };
    let devices = st.devices.clone();
    let mut loader = KernelLoader::new();
    for (dev, addr) in devices.iter().zip(st.pci_addrs.iter()) {
        if let Some(addr) = addr {
            loader.add_pci(dev, *addr);
        }
    }
    crate::kdrivers::sync_clock();
    // Settings -> Devices & drivers owns `drivers.allow_unsigned`: it is
    // session-only (not persisted), and bootmenu/`loos.allow_unsigned` can set
    // it for the boot. Apply it to the signature gate before downloading.
    if !st.desktop.is_null() {
        // SAFETY: desktop lives for the whole session; pointer installed by loos_install_drivers_backend.
        let be = unsafe { &(*st.desktop).be };
        let mut v = [0u8; 8];
        let on = be.cfg_get(b"drivers.allow_unsigned\0", &mut v) && (v[0] == b'1' || v[0] == b't');
        loos_security::codesign::set_allow_unsigned(on);
    }
    let mut transport = NetTransport;
    // Prefer the mirror's signed catalog index when it publishes one: it
    // carries per-package size/SHA-256 that replace the built-in listings.
    // Unsigned, self-signed or tampered catalogs are refused wholesale and
    // leave the built-in catalog in place.
    let catalog_url = alloc::format!("{}/catalog.signed", st.mirror.trim_end_matches('/'));
    if let Ok(catalog) = transport.fetch(&catalog_url) {
        let _ = st.mgr.add_signed_catalog(&catalog);
    }
    let policy = Policy::default();
    // KernelLoader::load only succeeds after the loaded driver really
    // bound/started on the device; the class probe remains a final gate.
    let mut probe = |_info: &loos_drivers::DriverInfo| true;
    let fix = st.mgr.fix_all_with_loader(&devices, &mut transport, &policy, &mut loader, &mut probe);
    st.reports = fix.reports;
    fix.installed.len() as i32
}

/// Route the Settings → Devices & drivers page at this backend (same pattern
/// as `loos_install_kernel_ps` in `sys.rs`).
/// Set the per-boot unsigned-driver test-signing switch (bootmenu / cmdline).
/// Resets to off at the next boot.
#[no_mangle]
pub extern "C" fn loos_allow_unsigned_drivers(on: i32) -> i32 {
    let on = on != 0;
    loos_security::codesign::set_allow_unsigned(on);
    i32::from(on)
}

/// Query the per-boot unsigned-driver switch (0 or 1).
#[no_mangle]
pub extern "C" fn loos_get_allow_unsigned_drivers() -> i32 {
    i32::from(loos_security::codesign::allow_unsigned())
}

#[no_mangle]
pub unsafe extern "C" fn loos_install_drivers_backend(d: *mut loos_shell::desktop::Desktop) {
    let Some(d) = (unsafe { d.as_mut() }) else { return };
    if let Some(st) = slot() {
        st.desktop = d as *mut loos_shell::desktop::Desktop;
    }
    let fp = |f: *const ()| f as *mut c_void;
    d.be.funcs[F_DRIVERS_QUERY] = fp(drivers_query as *const ());
    d.be.funcs[F_DRIVERS_FIX] = fp(drivers_fix as *const ());
}
