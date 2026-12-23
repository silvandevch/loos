//! Public-API end-to-end tests for the driver compatibility layer: the
//! flows the kernel (`crates/kffi`) and the shell drive — scan a machine,
//! offer downloads, install the real drivers, roll back.

use loos_drivers::generic::{nic_self_test, AudioDevice, DisplayDevice, LoopbackNic, OffscreenDisplay, SilentAudio};
use loos_drivers::hw::Nic;
use loos_drivers::manager::{sha256_hex, Error, Manager, Policy, Status, Transport};
use loos_drivers::{builtin_catalog, Device, DeviceId, DriverInfo};

struct Mirror(Vec<u8>);
impl Transport for Mirror {
    fn fetch(&mut self, url: &str) -> Result<Vec<u8>, Error> {
        assert!(url.starts_with("https://drivers.example.test/"), "manager must only fetch mirror URLs: {url}");
        Ok(self.0.clone())
    }
}

fn manifest(payload: &[u8]) -> DriverInfo {
    DriverInfo::parse_manifest(&format!(
        "id=linux-amdgpu\nname=AMD Radeon (amdgpu)\nclass=display\nkind=linux-kmd\ntier=accelerated\nbus=pci\nvendor-id=0x1002\nclass-base=0x03\nclass-sub=0x00\nurl=https://drivers.example.test/linux-amdgpu.payload\nsize={}\nsha256={}\nneeds-reboot=yes\n",
        payload.len(),
        sha256_hex(payload)
    ))
    .unwrap()
}

#[test]
fn fresh_machine_boots_on_generics_then_upgrades() {
    let payload = loos_security::test_signing::sign_test_image(&vec![0x5au8; 4096]);
    let mut mgr = Manager::new(builtin_catalog());
    mgr.add_catalog(manifest(&payload));
    let gpu = Device::at(DeviceId::pci(0x1002, 0x73ff, 0, 0, 0x0300_02, 0), "PCI 01:00.0");

    // 1. Scan: basic display is active, the real driver is offered.
    let reports = mgr.scan_devices(&[gpu.clone()]);
    assert_eq!(reports[0].status, Status::GenericActive);
    assert_eq!(reports[0].active.as_ref().unwrap().id, "loos-basic-display");
    assert!(reports[0].headline.contains("Display"));

    // 2. Fix: download → verify → probe (real display self-test) → swap.
    let mut transport = Mirror(payload);
    let mut probe = |info: &DriverInfo| {
        let _ = info;
        OffscreenDisplay::new(320, 200).self_test()
    };
    let fix = mgr.fix_all(&[gpu.clone()], &mut transport, &Policy::default(), &mut probe);
    assert_eq!(fix.installed, vec!["linux-amdgpu"]);
    assert!(fix.reboot_needed);
    assert_eq!(fix.reports[0].status, Status::Working);
    assert_eq!(fix.reports[0].active.as_ref().unwrap().name, "AMD Radeon (amdgpu)");

    // 3. Rollback: back to the basic display driver.
    assert!(mgr.rollback(&gpu));
    let reports = mgr.scan_devices(&[gpu]);
    assert_eq!(reports[0].active.as_ref().unwrap().id, "loos-basic-display");
}

#[test]
fn generic_drivers_pass_their_class_self_tests() {
    // Display: the firmware-framebuffer shape, via the offscreen stand-in.
    let mut display = OffscreenDisplay::new(800, 600);
    assert!(display.self_test());
    // Audio: silent card accepts and "plays" samples, volume behaves.
    let mut audio = SilentAudio::default();
    audio.set_volume(75);
    assert_eq!(audio.volume(), 75);
    assert!(audio.self_test());
    assert!(audio.played_frames() > 0);
    // Network: loopback NIC round-trips through the shared self-test the
    // manager runs for vendor NICs too.
    let mut nic = LoopbackNic::default();
    assert!(nic.link_up());
    assert!(nic_self_test(&mut nic));
    assert_eq!(nic.mac(), [0x52, 0x54, 0x00, 0x12, 0x34, 0x56]);
}

#[test]
fn mirror_tampering_is_caught_before_install() {
    let payload = loos_security::test_signing::sign_test_image(&vec![1u8; 1024]);
    let mut mgr = Manager::new(builtin_catalog());
    mgr.add_catalog(manifest(&payload));
    let gpu = Device::new(DeviceId::pci(0x1002, 0x73ff, 0, 0, 0x0300_02, 0));
    let mut evil = Mirror(payload);
    evil.0[0] = 0xff; // same size, different bytes: only the hash catches this
    let mut probe = |_: &DriverInfo| true;
    let err = mgr.install_best(&gpu, &mut evil, &Policy::default(), &mut probe).unwrap_err();
    assert!(matches!(err, Error::Hash { .. }), "{err:?} (display: {err})");
    // Generic driver untouched.
    assert_eq!(mgr.scan_devices(&[gpu])[0].active.as_ref().unwrap().id, "loos-basic-display");
}
