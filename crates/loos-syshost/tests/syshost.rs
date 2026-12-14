//! End-to-end `.sys` execution tests: synthetic PE32+ drivers built
//! byte-by-byte (see `loos_syshost::testdata`), loaded through the real
//! loader, entry points called through the real ABI trampolines, imports
//! served by the real host.

use loos_drivers::generic::LoopbackNic;
use loos_drivers::hw::Nic;
use loos_syshost::load::load_and_start;
use loos_syshost::nt::KNOWN_IMPORTS as KNOWN;
use loos_syshost::pe::{assess, parse, SysKind};
use loos_syshost::testdata::{class_driver, dxgk_driver, kmdf_driver, ndis_driver};
use loos_syshost::NtHost;

#[test]
fn windows_package_flows_through_the_driver_manager() {
    use loos_drivers::manager::{sha256_hex, Error as MgrError, Manager, Policy, Transport};
    use loos_drivers::{builtin_catalog, Device, DeviceId, DriverKind};

    const INF: &str = r#"
[Version]
Class=Net
Provider=Realtek

[Manufacturer]
%Mfg%=Realtek,NTamd64

[Realtek.NTamd64]
"Realtek PCIe GbE Family Controller"=Install,PCI\VEN_10EC&DEV_8168&SUBSYS_012310EC&REV_07

[Install.NT.Services]
AddService = RTK64,2,ServiceInstall

[ServiceInstall]
ServiceBinary = %12%\rtk64.sys

[Strings]
Mfg="Realtek"
"#;
    let (file, _us) = class_driver();
    let (info, assessment) = loos_syshost::inf::windows_driver_info(INF, "https://drivers.example.test", &file).expect("package");
    assert_eq!(info.kind, DriverKind::WindowsSys);
    assert_eq!(info.vendor_id, 0x10ec);
    assert_eq!(info.device_id, 0x8168);
    assert_eq!(info.subsystem, 0x10ec_0123);
    assert_eq!(info.download_url, "https://drivers.example.test/rtk64.sys");
    assert_eq!(info.sha256, sha256_hex(&file), "hash is over the real .sys bytes");
    assert!(assessment.runnable(), "{}", assessment.plain);

    struct Mirror(Vec<u8>);
    impl Transport for Mirror {
        fn fetch(&mut self, url: &str) -> Result<Vec<u8>, MgrError> {
            assert_eq!(url, "https://drivers.example.test/rtk64.sys");
            Ok(self.0.clone())
        }
    }
    let mut mgr = Manager::new(builtin_catalog());
    mgr.add_catalog(info);
    let dev = Device::at(DeviceId::pci(0x10ec, 0x8168, 0x10ec, 0x0123, 0x0200_00, 7), "PCI 03:00.0");
    let reports = mgr.scan_devices(&[dev.clone()]);
    assert_eq!(reports[0].active.as_ref().unwrap().id, "loos-loopback-net", "boots on the generic NIC");
    assert_eq!(reports[0].upgrade.as_ref().unwrap().id, "win-rtk64");

    let mut mirror = Mirror(file);
    let mut probe = |_: &loos_drivers::DriverInfo| true;
    let fix = mgr.fix_all(&[dev], &mut mirror, &Policy::default(), &mut probe);
    assert_eq!(fix.installed, vec!["win-rtk64"]);
    assert_eq!(fix.reports[0].active.as_ref().unwrap().id, "win-rtk64");
}

#[test]
fn class_driver_creates_device_and_answers_ioctl() {
    let (file, _us) = class_driver();
    let img = parse(&file).unwrap();
    let a = assess(&img, KNOWN);
    assert_eq!(a.kind, SysKind::ClassDriver);
    assert_eq!(a.level, loos_syshost::pe::Level::Runnable, "{}", a.plain);

    let mut host = NtHost::new();
    // Serialize with other guest-running tests: CURRENT is thread-local, so
    // parallel tests on different threads are fine.
    let (_loaded, status) = load_and_start(&mut host, &file).expect("load");
    assert_eq!(status, 0, "DriverEntry failed; log: {:?}", host.log);
    assert!(host.device_names().contains(&"\\Device\\LoosEcho"), "devices: {:?}", host.device_names());

    // CREATE dispatch via the symlink name.
    host.open_device("\\DosDevices\\LoosEcho").expect("create dispatch");

    // BUFFERED IOCTL: bytes incremented by the guest.
    let mut out = [0u8; 4];
    let (st, n) = host.device_control("\\DosDevices\\LoosEcho", 0x222000, b"AB", &mut out);
    assert_eq!(st, 0);
    assert_eq!(n, 2);
    assert_eq!(&out[..2], b"BC");

    // Unknown IOCTL → STATUS_INVALID_DEVICE_REQUEST from the guest itself.
    let (st, _) = host.device_control("\\Device\\LoosEcho", 0x1234, b"", &mut out);
    assert_eq!(st, 0xC000_0010);
}

#[test]
fn ndis_miniport_registers_sends_and_receives() {
    let file = ndis_driver();
    let img = parse(&file).unwrap();
    assert_eq!(assess(&img, KNOWN).kind, SysKind::NdisMiniport);

    let mut host = NtHost::new();
    let (_loaded, status) = load_and_start(&mut host, &file).expect("load");
    assert_eq!(status, 0, "log: {:?}", host.log);
    host.ndis_start().expect("initialize");

    // Send: guest stamps 0xEE over the first byte via NdisGetDataBuffer,
    // completes, and the host puts the modified frame on the wire.
    let mut nic = LoopbackNic::default();
    host.ndis_send(&mut nic, &[0x11, 0x22, 0x33, 0, 0, 0, 0x88, 0x99, 0xAA, 0xBB, 0xCC, 0xDD, 0x08, 0x00]).expect("send");
    assert_eq!(host.ndis.completed_sends, 1);
    let mut buf = [0u8; 1514];
    let n = nic.recv(&mut buf).expect("frame on loopback");
    assert_eq!(n, 14);
    assert_eq!(buf[0], 0xEE, "guest-modified first byte reached the NIC: {buf:02x?}");

    // Receive is guest-driven on real NDIS: the host polls via
    // CheckForHang, the guest builds an NBL over its static frame and
    // indicates it; the host walks the real NB/MDL fields to read it back.
    assert_eq!(host.ndis_check_for_hang(), Ok(true));
    assert_eq!(host.ndis.indicated_frames.len(), 1);
    assert_eq!(host.ndis.indicated_frames[0].len(), 14);
    assert_eq!(host.ndis.indicated_frames[0][0], 0xAB);
    assert_eq!(host.ndis.indicated_frames[0][13], 0x46);
}

#[test]
fn dxgk_miniport_presents_into_scanout() {
    let file = dxgk_driver();
    let img = parse(&file).unwrap();
    assert_eq!(assess(&img, KNOWN).kind, SysKind::DxgkMiniport);

    let mut host = NtHost::new();
    let (_loaded, status) = load_and_start(&mut host, &file).expect("load");
    assert_eq!(status, 0, "log: {:?}", host.log);
    host.dxgk_alloc_scanout(4, 2, 16);
    host.dxgk_start_adapter().expect("add/start");
    // 4x2 BGRA frame, pitch 16.
    let src: Vec<u8> = (0..32).map(|i| i as u8).collect();
    host.dxgk_present(&src, 4, 2, 16).expect("present");
    assert_eq!(host.dxgk.presents, 1);
    assert_eq!(&host.dxgk_scanout()[..32], &src[..], "scanout holds the presented frame");
    // The guest also wrote the frame through its MmMapIoSpace aperture.
    let mut aperture_readback = [0u8; 32];
    assert!(host.mmio_read(0xF800_0000, &mut aperture_readback), "aperture mapping exists");
    assert_eq!(&aperture_readback, &src[..], "aperture holds the presented frame");
}

#[test]
fn loos_signature_verifies_and_tamper_fails() {
    let signed = include_bytes!("fixtures/wdm_signed.sys");
    let img = parse(signed).unwrap();
    let sig = img.signature.clone().expect("LoOS signature parsed");
    assert!(sig.loos_format);
    assert!(sig.verified, "signature must verify: {:?}", sig);
    assert_eq!(sig.signer, "LoOS Test Signer");
    let a = assess(&img, KNOWN);
    assert!(a.plain.contains("signature verified"), "{}", a.plain);

    // Flip one image byte: digest must no longer verify.
    let mut tampered = signed.to_vec();
    tampered[0x200] ^= 0xFF;
    let img2 = parse(&tampered).unwrap();
    let sig2 = img2.signature.clone().expect("trailer still parses");
    assert!(sig2.loos_format);
    assert!(!sig2.verified, "tampered image must not verify");
}

#[test]
fn wdm_real_fixture_pnp_flow() {
    // A real MinGW-built WDM driver (tests/fixtures/wdm.c): DriverEntry
    // registers DriverExtension->AddDevice only; the device appears when
    // the host's PnP manager calls AddDevice with a fake PDO.
    let file = include_bytes!("fixtures/wdm.sys");
    let img = parse(file).unwrap();
    let a = assess(&img, KNOWN);
    assert_eq!(a.kind, SysKind::ClassDriver, "{}", a.plain);
    assert_eq!(a.level, loos_syshost::pe::Level::Runnable, "{}", a.plain);

    let mut host = NtHost::new();
    let (_loaded, status) = load_and_start(&mut host, file).expect("load");
    assert_eq!(status, 0, "DriverEntry failed; log: {:?}", host.log);
    assert!(host.device_names().is_empty(), "no FDO until PnP add: {:?}", host.device_names());

    host.pnp_add_device("\\Device\\PciFake").expect("AddDevice");
    assert!(host.device_names().contains(&"\\Device\\LoosWdm"), "devices: {:?}", host.device_names());
    // START_DEVICE with a memory BAR + interrupt resource list: the guest
    // maps the BAR (MmMapIoSpace) and connects its ISR from the list.
    assert_eq!(host.pnp_start_device_with_resources("\\Device\\LoosWdm", 0xF800_0000, 0x1000, 11, 11), 0);
    assert!(host.mmio_write(0xF800_0000, &0x4C4F_4F53u32.to_le_bytes()), "guest mapped the BAR");
    assert_eq!(host.trigger_interrupt(11), 1, "guest ISR ran");

    let mut out = [0u8; 4];
    let (st, n) = host.device_control("\\DosDevices\\LoosWdm", 0x222004, &[], &mut out);
    assert_eq!((st, n), (0, 4));
    assert_eq!(u32::from_le_bytes(out), 1, "ISR incremented the BAR counter");
    let (st, n) = host.device_control("\\DosDevices\\LoosWdm", 0x222000, b"AB", &mut out);
    assert_eq!(st, 0);
    assert_eq!(n, 2);
    assert_eq!(&out[..2], b"BC");

    // REMOVE_DEVICE lifecycle: the guest disconnects its interrupt,
    // detaches from the PDO, and deletes its FDO.
    assert_eq!(host.pnp_remove_device("\\Device\\LoosWdm"), 0, "log: {:?}", host.log);
    assert!(host.irqs.is_empty(), "guest disconnected its interrupt");
    assert!(!host.device_names().contains(&"\\Device\\LoosWdm"), "FDO gone after removal: {:?}", host.device_names());
    let (st, _) = host.device_control("\\DosDevices\\LoosWdm", 0x222000, b"AB", &mut out);
    assert_ne!(st, 0, "removed device must not answer IOCTLs");
}

#[test]
fn ndis5_real_fixture_registers_and_sends() {
    use loos_drivers::generic::LoopbackNic;
    use loos_drivers::hw::Nic;
    let file = include_bytes!("fixtures/ndis5.sys");
    let img = parse(file).unwrap();
    let a = assess(&img, KNOWN);
    assert_eq!(a.kind, SysKind::NdisMiniport, "{}", a.plain);
    assert_eq!(a.level, loos_syshost::pe::Level::Runnable, "{}", a.plain);

    let mut host = NtHost::new();
    let (_loaded, status) = load_and_start(&mut host, file).expect("load");
    assert_eq!(status, 0, "log: {:?}", host.log);
    assert_eq!(host.ndis.chars.map(|c| c.revision), Some(5));
    host.ndis_start().expect("v5 initialize");

    let mut nic = LoopbackNic::default();
    host.ndis_send(&mut nic, &[0x11, 0x22, 0x33, 0, 0, 0, 0x88, 0x99, 0xAA, 0xBB, 0xCC, 0xDD, 0x08, 0x00]).expect("v5 send");
    let mut buf = [0u8; 1514];
    let n = nic.recv(&mut buf).expect("frame on wire");
    assert_eq!(n, 14);
    assert_eq!(buf[0], 0xEE, "guest stamped first byte via NdisGetFirstBufferFromPacket");
}

#[test]
fn kmdf_real_fixture_binds_prepares_and_answers_ioctl() {
    // A real MinGW-built KMDF driver (tests/fixtures/kmdf.c): standard
    // WdfVersionBind glue, canonical function-table indexes, PnP power
    // callbacks, and a compiler-generated EvtIoDeviceControl.
    use loos_syshost::nt::UnicodeString;
    let file = include_bytes!("fixtures/kmdf.sys");
    let img = parse(file).unwrap();
    let a = assess(&img, KNOWN);
    assert_eq!(a.kind, SysKind::KmdfDriver, "{}", a.plain);
    assert_eq!(a.level, loos_syshost::pe::Level::Runnable, "{}", a.plain);

    let mut host = NtHost::new();
    let (_loaded, status) = load_and_start(&mut host, file).expect("load");
    assert_eq!(status, 0, "DriverEntry/bind failed; log: {:?}", host.log);
    assert!(host.kmdf.bound);

    let name_utf16: Vec<u16> = "\\Device\\LoosKmdf".encode_utf16().chain(std::iter::once(0)).collect();
    let name_us = UnicodeString { len: ((name_utf16.len() - 1) * 2) as u16, max_len: (name_utf16.len() * 2) as u16, buffer: name_utf16.as_ptr() as *mut u16 };
    assert!(!host.mmio_pre_map(0xF800_0000, 0x1000).is_null());
    assert!(host.mmio_write(0xF800_0000, &0x4C4F_4F53u32.to_le_bytes()));
    host.kmdf_add_device_with_resources(&name_us, Some((0xF800_0000, 0x1000, 11, 11))).expect("EvtDriverDeviceAdd+PrepareHardware");
    let mut marker = [0u8; 4];
    assert!(host.mmio_read(0xF800_0004, &mut marker));
    assert_eq!(u32::from_le_bytes(marker), 0x1234, "PrepareHardware (compiled) stamped the BAR");
    assert!(host.device_names().contains(&"\\Device\\LoosKmdf"), "devices: {:?}", host.device_names());
    assert_eq!(host.kmdf.queues.len(), 1);

    let mut out = [0u8; 4];
    let (st, n) = host.device_control("\\DosDevices\\LoosKmdf", 0x222000, b"AB", &mut out);
    assert_eq!(st, 0, "log: {:?}", host.log);
    assert_eq!(n, 2);
    assert_eq!(&out[..2], b"BC", "compiled EvtIoDeviceControl incremented the buffer");
}

#[test]
fn kmdf_driver_binds_creates_device_and_answers_ioctl() {
    use loos_syshost::nt::UnicodeString;
    let file = kmdf_driver();
    let img = parse(&file).unwrap();
    let a = assess(&img, KNOWN);
    assert_eq!(a.kind, SysKind::KmdfDriver);
    assert_eq!(a.level, loos_syshost::pe::Level::Runnable, "{}", a.plain);

    let mut host = NtHost::new();
    let (_loaded, status) = load_and_start(&mut host, &file).expect("load");
    assert_eq!(status, 0, "DriverEntry/bind failed; log: {:?}", host.log);
    assert!(host.kmdf.bound);

    // Framework device-add with a host-side device name.
    let name_utf16: Vec<u16> = "\\Device\\LoosKmdf".encode_utf16().chain(std::iter::once(0)).collect();
    let name_us = UnicodeString { len: ((name_utf16.len() - 1) * 2) as u16, max_len: (name_utf16.len() * 2) as u16, buffer: name_utf16.as_ptr() as *mut u16 };
    assert!(!host.mmio_pre_map(0xF800_0000, 0x1000).is_null());
    assert!(host.mmio_write(0xF800_0000, &0x4C4F_4F53u32.to_le_bytes()));
    host.kmdf_add_device_with_resources(&name_us, Some((0xF800_0000, 0x1000, 11, 11))).expect("EvtDriverDeviceAdd+PrepareHardware");
    let mut marker = [0u8; 4];
    assert!(host.mmio_read(0xF800_0004, &mut marker));
    assert_eq!(u32::from_le_bytes(marker), 0x1234, "PrepareHardware ran and stamped the BAR");
    assert!(host.device_names().contains(&"\\Device\\LoosKmdf"), "devices: {:?}", host.device_names());
    assert_eq!(host.kmdf.queues.len(), 1);

    // IOCTL through the KMDF queue: guest increments each input byte.
    let mut out = [0u8; 4];
    let (st, n) = host.device_control("\\DosDevices\\LoosKmdf", 0x222000, b"AB", &mut out);
    assert_eq!(st, 0, "log: {:?}", host.log);
    assert_eq!(n, 2);
    assert_eq!(&out[..2], b"BC");
}
