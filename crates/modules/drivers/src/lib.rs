//! Drivers that are not LoOS modules: matches every PCI function against the catalog (`loos_drivers::manager`), says which
//! driver runs it and what could be downloaded, and hosts Linux `.ko`, Windows `.sys` and plain ELF drivers in the
//! kernel. The desktop's "Devices & drivers" page shows its reports. An optional module: LoOS's own drivers do not need it.
#![no_std]
extern crate alloc;

mod hosts;

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::cell::UnsafeCell;
use hosts::PciRuntime;
use kernel::pci::{self, PciDev};
use kernel::services::{DeviceRow, DriverManager, DRIVERS};
use kernel::{conf, kprintln};
use loos_drivers::compat::DeviceId;
use loos_drivers::manager::{self, DeviceReport, DriverLoader, Error as MgrError, Manager, Policy, Status, Transport};
use loos_drivers::Device;

/// Where drivers are downloaded from.
const MIRROR: &str = "https://drivers.loos.os";

struct State {
    manager: Manager,
    devices: Vec<Device>,
    pci: Vec<PciDev>,
    reports: Vec<DeviceReport>,
}
struct Slot(UnsafeCell<Option<State>>);
// SAFETY: modules run on the boot CPU's main loop only.
unsafe impl Sync for Slot {}
static STATE: Slot = Slot(UnsafeCell::new(None));
fn state() -> Option<&'static mut State> {
    // SAFETY: see the Sync impl.
    unsafe { (*STATE.0.get()).as_mut() }
}

/// Matches every function on the buses against the catalog.
fn scan() -> State {
    let manager = Manager::with_builtins(MIRROR);
    let pci = pci::scan();
    let devices: Vec<Device> = pci.iter().map(|d| {
        let sub = d.read32(0x2c); // subsystem: id in the upper half, vendor in the lower
        let class = u32::from(d.class) << 16 | u32::from(d.subclass) << 8 | u32::from(d.prog_if);
        let mut id = DeviceId::pci(d.vendor, d.device, sub as u16, (sub >> 16) as u16, class, d.read32(8) as u8);
        let at = format!("{:02x}:{:02x}.{}", d.bus, d.dev, d.func);
        id.name_hint = at.clone();
        Device::at(id, &format!("PCI {at}"))
    }).collect();
    let reports = manager.scan_devices(&devices);
    State { manager, devices, pci, reports }
}

/// BAR 0 and the interrupt line of a device, for a hosted driver.
fn runtime(d: &PciDev, dev: &Device) -> PciRuntime {
    let (mut r, small) = (PciRuntime::fake(dev), 256 << 20);
    r.irq = d.read32(0x3c) & 0xff;
    if let Some((base, size)) = d.bar(0).filter(|b| b.1 <= small) {
        (r.bar_phys, r.bar_size) = (base, size);
        r.bar_ptr = d.map(0, 0).map_or(core::ptr::null_mut(), |m| m.0);
    }
    r
}

struct Loader(Vec<(String, PciDev)>);

impl DriverLoader for Loader {
    fn load(&mut self, dev: &Device, info: &loos_drivers::DriverInfo, bytes: &[u8]) -> Result<(), MgrError> {
        let key = manager::device_key(dev);
        let runtime = self.0.iter().find(|(k, _)| *k == key).map(|(_, d)| runtime(d, dev));
        match info.kind {
            loos_drivers::DriverKind::LinuxKmd => {
                let status = hosts::load_ko_module(&info.id, &key, bytes, Some(dev), runtime).map_err(MgrError::Load)?;
                if status != 0 {
                    return Err(MgrError::Load(format!("init_module returned {status}")));
                }
                Ok(())
            }
            loos_drivers::DriverKind::WindowsSys => {
                let status = hosts::load_sys_module(&info.id, &key, bytes, Some(dev), runtime).map_err(MgrError::Load)?;
                if status != 0 {
                    return Err(MgrError::Load(format!("DriverEntry returned {status:#x}")));
                }
                Ok(())
            }
            loos_drivers::DriverKind::DownloadedNative => {
                let status = hosts::load_native_module(&info.id, &key, bytes, Some(dev), runtime).map_err(MgrError::Load)?;
                if status != 0 {
                    return Err(MgrError::Load(format!("native init_module returned {status}")));
                }
                Ok(())
            }
            other => Err(MgrError::Load(format!(
                "driver kind {} has no in-kernel loader",
                other.label()
            ))),
        }
    }

    fn unload(&mut self, dev: &Device, id: &str) -> Result<(), MgrError> {
        let key = manager::device_key(dev);
        if hosts::unload_ko(&key, id)
            || hosts::unload_sys(&key, id)
            || hosts::unload_native(&key, id)
        {
            Ok(())
        } else {
            Err(MgrError::NotFound(format!("{id} is not loaded for {}", dev.friendly_name())))
        }
    }
}

/// The network module as the catalog's transport.
struct Net;
impl Transport for Net {
    fn fetch(&mut self, url: &str) -> Result<Vec<u8>, MgrError> {
        lkm_net::web::fetch_file(url, 64 << 20).map_err(|_| MgrError::Transport)
    }
}

struct Backend;
static BACKEND: Backend = Backend;
impl DriverManager for Backend {
    fn rows(&self) -> Vec<DeviceRow> {
        state().map_or_else(Vec::new, |s| s.reports.iter().map(|r| DeviceRow {
            status: match r.status {
                Status::Working => 0,
                Status::GenericActive => 1,
                Status::NoDriver => 2,
            },
            headline: r.headline.clone(),
            detail: r.detail.clone(),
            action: r.action_label().unwrap_or_default().to_string(),
        }).collect())
    }
    fn summary(&self) -> String {
        state().filter(|s| !s.reports.is_empty()).map_or_else(String::new, |s| s.manager.summary(&s.reports))
    }
    /// Downloads are verified, then loaded with the scanned device attached; a driver only counts once it has bound to it.
    fn fix(&self) -> i32 {
        let Some(s) = state() else { return -1 };
        let mut loader = Loader(s.devices.iter().zip(&s.pci).map(|(d, p)| (manager::device_key(d), *p)).collect());
        // Prefer the mirror's signed catalog when it publishes one: its sizes and checksums replace the built-in ones. One
        // that is unsigned, self-signed or tampered with is refused as a whole and changes nothing.
        if let Ok(catalog) = Net.fetch(&format!("{MIRROR}/catalog.signed")) {
            kernel::signing::sync_clock(&catalog);
            let _ = s.manager.add_signed_catalog(&catalog);
        }
        let mut works = |_: &loos_drivers::DriverInfo| true;
        let fix = s.manager.fix_all_with_loader(&s.devices, &mut Net, &Policy::default(), &mut loader, &mut works);
        s.reports = fix.reports;
        fix.installed.len() as i32
    }
}

fn init() -> Result<(), String> {
    let s = scan();
    kprintln!("drivers: {}", s.manager.summary(&s.reports));
    for r in s.reports.iter().filter(|r| r.upgrade.is_some() || r.status == Status::NoDriver) {
        kprintln!("drivers: {} -- {} {}", r.headline, r.detail, r.action_label().map_or_else(String::new, |a| format!("[{a}]")));
    }
    // SAFETY: see `Slot`.
    unsafe { *STATE.0.get() = Some(s) };
    DRIVERS.set(Some(&BACKEND));
    Ok(())
}

fn exit() -> Result<(), String> {
    if hosts::any() {
        hosts::unload_all();
    }
    DRIVERS.set(None);
    // SAFETY: as above.
    unsafe { *STATE.0.get() = None };
    Ok(())
}

/// `boot`: loads the Linux and Windows drivers that the boot configuration names (`loos.ko=<boot module>`,
/// `loos.sys=<boot module>`), and with `loos.kotest` or `loos.systest` checks that they answer.
fn main(args: &str) -> i32 {
    if args != "boot" {
        kprintln!("Usage: loos run driver-compat boot");
        return 1;
    }
    let mut failed = 0;
    for (kind, name, entry, test) in [("ko", conf::arg("loos.ko"), "init_module", "loos.kotest"), ("sys", conf::arg("loos.sys"), "DriverEntry", "loos.systest")] {
        let Some(name) = name.filter(|n| !n.is_empty()) else { continue };
        let Some(bytes) = conf::module(name) else {
            kprintln!("{kind}: module {name} not found");
            failed += 1;
            continue;
        };
        kprintln!("{kind}: loading boot module {name} ({} bytes)", bytes.len());
        let ko = kind == "ko";
        let r = if ko { hosts::load_ko_module("boot-ko", "boot", bytes, None, None) } else { hosts::load_sys_module("boot-sys", "boot", bytes, None, None) };
        match &r {
            Ok(st) => kprintln!("{kind}: {entry} -> {:#018x} {}", *st as u32, if *st == 0 { "ok" } else { "FAILED" }),
            Err(why) => kprintln!("{kind}: {entry} -> not run FAILED: {why}"),
        }
        if r != Ok(0) {
            failed += 1;
        } else if conf::flag(test) {
            let echo = if ko { hosts::ko_echo_test() } else { hosts::sys_echo_test() };
            kprintln!("{kind}: echo IOCTL {}", if echo == 0 { "ok (AB->BC)" } else { "FAILED" });
        }
    }
    failed
}

kernel::module!(init, exit, main);
