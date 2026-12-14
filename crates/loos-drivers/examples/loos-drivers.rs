//! `loos-drivers` — the Devices & drivers screen, as a command line.
//!
//! Run it:
//!
//! ```text
//! cargo run -p loos-drivers --example loos-drivers          # scan a demo machine
//! cargo run -p loos-drivers --example loos-drivers -- --fix # one-click fix, too
//! ```
//!
//! It scans an emulated PC (an AMD GPU and a Realtek NIC with no vendor
//! driver installed, Intel audio, an NVMe SSD, and one mystery device),
//! prints the same rows the Settings screen shows, and — with `--fix` —
//! runs the real download → verify → probe → swap flow against a local
//! fixture mirror, then rolls the display back to prove that works too.
//!
//! On LoOS itself the identical calls happen in `crates/kffi/src/drivers.rs`
//! with the shell's HTTPS transport; here a `HashMap` plays the mirror.

use loos_drivers::generic::{nic_self_test, AudioDevice, DisplayDevice, LoopbackNic, OffscreenDisplay, SilentAudio};
use loos_drivers::manager::{sha256_hex, Error, Manager, Policy, Transport};
use loos_drivers::{Device, DeviceClass, DeviceId, DriverInfo};
use std::collections::HashMap;

struct Mirror(HashMap<String, Vec<u8>>);

impl Transport for Mirror {
    fn fetch(&mut self, url: &str) -> Result<Vec<u8>, Error> {
        self.0.get(url).cloned().ok_or(Error::Transport)
    }
}

/// A downloadable driver described exactly like a mirror would describe it:
/// a `.loosdrv` manifest next to a payload, hash included.
fn downloadable(id: &str, name: &str, class: &str, vendor_id: u16, payload: &[u8]) -> DriverInfo {
    let (base, sub) = if class == "display" { (0x03, 0x00) } else { (0x02, 0x00) };
    let text = format!(
        "id={id}\nname={name}\nclass={class}\nkind=linux-kmd\ntier=vendor\nbus=pci\nvendor-id={vendor_id:#06x}\nclass-base={base:#04x}\nclass-sub={sub:#04x}\nurl=https://drivers.loos.os/{id}.payload\nsize={}\nsha256={}\nneeds-reboot={}\n",
        payload.len(),
        sha256_hex(payload),
        if class == "display" { "yes" } else { "no" }
    );
    DriverInfo::parse_manifest(&text).expect("manifest")
}

fn demo_machine() -> Vec<Device> {
    vec![
        Device::at(DeviceId::pci(0x1002, 0x73ff, 0, 0, 0x0300_02, 0), "PCI 01:00.0"), // AMD Radeon (no driver yet)
        Device::at(DeviceId::pci(0x8086, 0x2415, 0, 0, 0x0403_00, 0), "PCI 00:1f.5"), // Intel HD Audio
        Device::at(DeviceId::pci(0x10ec, 0x8168, 0, 0, 0x0200_00, 7), "PCI 03:00.0"), // Realtek NIC
        Device::at(DeviceId::pci(0x15b7, 0x5017, 0, 0, 0x0108_02, 0), "PCI 02:00.0"), // NVMe SSD
        Device::at(DeviceId::pci(0x9999, 0x0001, 0, 0, 0xff00_00, 0), "PCI 04:00.0"), // mystery device
    ]
}

fn print_screen(title: &str, mgr: &Manager, devices: &[Device]) {
    let reports = mgr.scan_devices(devices);
    println!("\n== {title} ==");
    for r in &reports {
        println!("{:<14} {}", format!("[{}]", r.status_label()), r.headline);
        println!("{:<14} {}", "", r.detail);
        if let Some(action) = r.action_label() {
            println!("{:<14} {}: {}", "", "You can", action);
        }
        println!("{:<14} {} {}", "", "Hardware IDs:", r.device.id.hardware_ids().join(", "));
    }
    println!("\n{}", mgr.summary(&reports));
}

fn main() {
    let fix = std::env::args().any(|a| a == "--fix");
    let devices = demo_machine();

    let gpu_payload = vec![0xA5u8; 8192];
    let nic_payload = vec![0x3Cu8; 2048];
    let gpu = downloadable("linux-amdgpu", "AMD Radeon (amdgpu + Mesa RADV)", "display", 0x1002, &gpu_payload);
    let nic = downloadable("linux-r8169", "Realtek RTL81xx Ethernet (r8169)", "network", 0x10ec, &nic_payload);
    // The Realtek entry above is vendor-only; pin its device id like a real package.
    let mut nic = nic;
    nic.device_id = 0x8168;

    let mut mgr = Manager::with_builtins("https://drivers.loos.os");
    mgr.add_catalog(gpu);
    mgr.add_catalog(nic);

    print_screen("Devices & drivers", &mgr, &devices);
    if !fix {
        println!("\nRe-run with --fix to download the real drivers (verified, probed, rollback-safe).\n");
        return;
    }

    let mut mirror = Mirror(HashMap::new());
    mirror.0.insert("https://drivers.loos.os/linux-amdgpu.payload".into(), gpu_payload);
    mirror.0.insert("https://drivers.loos.os/linux-r8169.payload".into(), nic_payload);

    // The kernel's job at install time: prove the candidate hardware path
    // responds. Here the generic self-tests stand in for the device probes.
    let mut probe = |info: &DriverInfo| match info.class {
        DeviceClass::Display => OffscreenDisplay::new(64, 48).self_test(),
        DeviceClass::Audio => SilentAudio::default().self_test(),
        DeviceClass::Network => nic_self_test(&mut LoopbackNic::default()),
        _ => true,
    };
    let report = mgr.fix_all(&devices, &mut mirror, &Policy::default(), &mut probe);
    println!("\n== One-click fix ==");
    for line in &report.lines {
        println!("  {line}");
    }
    if report.reboot_needed {
        println!("  (A restart finishes the display driver; everything already works on the basic driver until then.)");
    }

    print_screen("After the fix", &mgr, &devices);

    // Rollback: one call, back to the driver that worked before.
    let gpu_dev = devices[0].clone();
    if mgr.rollback(&gpu_dev) {
        println!("\nRolled the display back to the basic driver. Log:");
        for line in mgr.log_lines() {
            println!("  {line}");
        }
    }
}
