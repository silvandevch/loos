//! End-to-end `.ko` execution tests: synthetic ELF modules built
//! byte-by-byte (`testdata`), loaded through the real loader, init called
//! through the real SysV path, kernel APIs served by the real host.

use loos_drivers::manager::{sha256_hex, DriverLoader, Error as MgrError, Manager, Policy, Transport};
use loos_drivers::{builtin_catalog, Device, DeviceId, DriverInfo, DriverKind};
use loos_kmod::elf::{assess, parse, KoKind, KoLevel};
use loos_kmod::host::{kernel_crcs, KNOWN_SYMBOLS};
use loos_kmod::load::{call_cleanup, call_native_cleanup, call_native_init, load_and_init, load_and_init_params, load_native, loos_signature_ok, module_params, NativeDevice};
use loos_kmod::testdata::{misc_driver, native_driver, pci_net_driver, pci_net_driver_crc};
use loos_kmod::{linux_driver_info, LinuxHost};

#[test]
fn misc_char_driver_registers_and_answers_ioctl() {
    let file = misc_driver();
    let img = parse(&file).unwrap();
    let a = assess(&img, KNOWN_SYMBOLS, &kernel_crcs());
    assert_eq!(a.kind, KoKind::CharDevice, "{}", a.plain);
    assert_eq!(a.level, KoLevel::Runnable, "{}", a.plain);

    let mut host = LinuxHost::new();
    let (loaded, status) = load_and_init(&mut host, &file).expect("load");
    assert_eq!(status, 0, "init_module failed; log: {:?}", host.log);
    assert!(host.misc.iter().any(|d| d.name == "loos_test"), "misc: {:?}", host.misc);
    assert!(host.log.iter().any(|l| l.contains("loos_test: init")), "printk: {:?}", host.log);

    let idx = host.chr_open("loos_test").expect("open");
    let mut buf = *b"AB";
    let rc = host.chr_ioctl(idx, 0x222000, buf.as_mut_ptr() as u64);
    assert_eq!(rc, 2);
    assert_eq!(&buf, b"BC", "guest incremented both bytes via copy_from_user/to_user");
    let bad = host.chr_ioctl(idx, 0x9999, buf.as_mut_ptr() as u64);
    assert_eq!(bad, -25);

    assert_eq!(call_cleanup(&mut host, &loaded), 0);
    assert!(host.misc.is_empty(), "cleanup deregistered");
}

#[test]
fn pci_net_driver_probes_and_transmits() {
    let file = pci_net_driver();
    let img = parse(&file).unwrap();
    let a = assess(&img, KNOWN_SYMBOLS, &kernel_crcs());
    assert_eq!(a.kind, KoKind::NetDriver, "{}", a.plain);
    assert_eq!(a.level, KoLevel::Runnable, "{}", a.plain);
    assert!(a.aliases.iter().any(|s| s.contains("v00008086d0000100E")), "{:?}", a.aliases);

    let mut host = LinuxHost::new();
    host.add_pci_device(0x8086, 0x100e, 0x8086, 0x1234, 0x0200_00);
    host.add_pci_device(0x10de, 0x2182, 0, 0, 0x0300_00); // must not probe
    let (_loaded, status) = load_and_init(&mut host, &file).expect("load");
    assert_eq!(status, 0, "log: {:?}", host.log);
    assert_eq!(host.pci_drivers.len(), 1);
    assert_eq!(host.pci_drivers[0].bound.len(), 1, "probed exactly the e1000: {:?}", host.log);
    assert_eq!(host.netdevs.len(), 1);
    assert_eq!(host.netdevs[0].name, "ethX");

    host.net_open("ethX").expect("ndo_open");
    let frame = [0xAA, 0xBB, 0xCC, 0xDD, 0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88, 0x08, 0x00];
    host.net_transmit("ethX", &frame).expect("start_xmit");
    let mut aperture = [0u8; 14];
    assert!(host.mmio_read(0xF800_0000, &mut aperture), "ioremap aperture exists");
    assert_eq!(&aperture, &frame, "guest copied the frame into the fake NIC aperture");
}

#[test]
fn bad_crc_is_refused_by_assessment() {
    let file = pci_net_driver_crc(false);
    let img = parse(&file).unwrap();
    let a = assess(&img, KNOWN_SYMBOLS, &kernel_crcs());
    assert!(matches!(a.level, KoLevel::VersionMismatch(_)), "{}", a.plain);
    assert!(a.plain.contains("printk"), "{}", a.plain);
}

#[test]
fn real_clang_misc_fixture_runs() {
    let file = include_bytes!("fixtures/loos_test.ko");
    let img = parse(file).unwrap();
    let a = assess(&img, KNOWN_SYMBOLS, &kernel_crcs());
    assert_eq!(a.kind, KoKind::CharDevice, "{}", a.plain);
    assert_eq!(a.level, KoLevel::Runnable, "{}", a.plain);

    let mut host = LinuxHost::new();
    let (loaded, status) = load_and_init(&mut host, file).expect("load");
    assert_eq!(status, 0, "log: {:?}", host.log);
    assert!(host.misc.iter().any(|d| d.name == "loos_test"));
    let idx = host.chr_open("loos_test").expect("open");
    let mut buf = *b"AB";
    assert_eq!(host.chr_ioctl(idx, 0x222000, buf.as_mut_ptr() as u64), 2);
    assert_eq!(&buf, b"BC");
    assert_eq!(call_cleanup(&mut host, &loaded), 0);
    assert!(host.misc.is_empty());
}

#[test]
fn real_clang_pci_net_fixture_runs() {
    let file = include_bytes!("fixtures/pcinet.ko");
    let img = parse(file).unwrap();
    let a = assess(&img, KNOWN_SYMBOLS, &kernel_crcs());
    assert_eq!(a.kind, KoKind::NetDriver, "{}", a.plain);
    assert_eq!(a.level, KoLevel::Runnable, "{}", a.plain);

    let mut host = LinuxHost::new();
    host.add_pci_device_ex(0x8086, 0x100e, 0x8086, 0x1234, 0x0200_00, 0xF800_0000, 0x1000, 11);
    assert!(!host.pci_pre_map_bar0(0).is_null());
    assert!(host.mmio_write(0xF800_0000, &0x4C4F_4F53u32.to_le_bytes()), "poke BAR magic");
    let (loaded, status) = load_and_init(&mut host, file).expect("load");
    assert_eq!(status, 0, "log: {:?}", host.log);
    assert_eq!(host.pci_drivers[0].bound.len(), 1, "log: {:?}", host.log);
    assert_eq!(host.netdevs[0].name, "ethX");

    host.net_open("ethX").expect("ndo_open");
    let frame = [0xAA, 0xBB, 0xCC, 0xDD, 0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88, 0x08, 0x00];
    host.net_transmit("ethX", &frame).expect("start_xmit");
    let mut aperture = [0u8; 14];
    assert!(host.mmio_read(0xF800_0000, &mut aperture));
    assert_eq!(&aperture, &frame);

    // IRQ -> guest ISR increments the coherent-DMA counter.
    assert_eq!(host.trigger_irq(11), 1);
    let dma_addr = unsafe { *(loaded.symbol_addr("loos_dma_addr").expect("dma addr sym") as *const u64) };
    let mut counter = [0u8; 4];
    assert!(host.dma_read(dma_addr, &mut counter));
    assert_eq!(u32::from_le_bytes(counter), 1);
}

#[test]
fn real_clang_pci_msi_fixture_runs() {
    // Same PCI NIC shape as pcinet.ko, but interrupts come from
    // pci_alloc_irq_vectors(PCI_IRQ_MSI) + pci_irq_vector: the host
    // assigns the message-signaled vector (64 on a fresh host) and the
    // legacy INTx line stays unclaimed.
    let file = include_bytes!("fixtures/pcinet_msi.ko");
    let img = parse(file).unwrap();
    let a = assess(&img, KNOWN_SYMBOLS, &kernel_crcs());
    assert_eq!(a.kind, KoKind::NetDriver, "{}", a.plain);
    assert_eq!(a.level, KoLevel::Runnable, "{}", a.plain);

    let mut host = LinuxHost::new();
    host.add_pci_device_ex(0x8086, 0x100e, 0x8086, 0x1234, 0x0200_00, 0xF800_0000, 0x1000, 11);
    assert!(!host.pci_pre_map_bar0(0).is_null());
    assert!(host.mmio_write(0xF800_0000, &0x4C4F_4F53u32.to_le_bytes()), "poke BAR magic");
    let (loaded, status) = load_and_init(&mut host, file).expect("load");
    assert_eq!(status, 0, "log: {:?}", host.log);
    assert_eq!(host.pci_drivers[0].bound.len(), 1, "log: {:?}", host.log);
    assert_eq!(host.pci_devices[0].msi_base, 64, "host assigned the first MSI vector");
    assert_eq!(host.pci_devices[0].msi_count, 1);
    assert!(host.log.iter().any(|l| l == "loos_pcinet_msi: vector=64"), "guest read its vector back: {:?}", host.log);
    assert_eq!(host.netdevs[0].name, "ethX");

    host.net_open("ethX").expect("ndo_open");
    let frame = [0xAA, 0xBB, 0xCC, 0xDD, 0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88, 0x08, 0x00];
    host.net_transmit("ethX", &frame).expect("start_xmit");
    let mut aperture = [0u8; 14];
    assert!(host.mmio_read(0xF800_0000, &mut aperture));
    assert_eq!(&aperture, &frame);

    // The legacy line must NOT fire the handler; the MSI vector must.
    assert_eq!(host.trigger_irq(11), 0, "no handler on the legacy line");
    assert_eq!(host.trigger_irq(64), 1, "MSI handler ran");
    let dma_addr = unsafe { *(loaded.symbol_addr("loos_dma_addr").expect("dma addr sym") as *const u64) };
    let mut counter = [0u8; 4];
    assert!(host.dma_read(dma_addr, &mut counter));
    assert_eq!(u32::from_le_bytes(counter), 1, "MSI ISR incremented the coherent-DMA counter");
}

#[test]
fn real_clang_platform_driver_fixture_runs() {
    // Platform bus end to end: the host registers a platform device with a
    // MEM resource; the driver's probe fetches it with
    // platform_get_resource, ioremaps it (sharing the pre-mapped aperture),
    // checks the magic, and stamps BAR[1]; remove() stamps BAR[2].
    let file = include_bytes!("fixtures/platmod.ko");
    let img = parse(file).unwrap();
    let a = assess(&img, KNOWN_SYMBOLS, &kernel_crcs());
    assert_eq!(a.level, KoLevel::Runnable, "{}", a.plain);

    let mut host = LinuxHost::new();
    host.add_platform_device("loos-plat", 0, &[(0xF800_0000, 0x1000, 0x200 /* IORESOURCE_MEM */)]);
    assert!(!host.mmio_pre_map(0xF800_0000, 0x1000).is_null());
    assert!(host.mmio_write(0xF800_0000, &0x4C4F_4F53u32.to_le_bytes()), "poke BAR magic");
    let (loaded, status) = load_and_init(&mut host, file).expect("load");
    assert_eq!(status, 0, "log: {:?}", host.log);
    assert!(host.log.iter().any(|l| l == "platmod: probed"), "log: {:?}", host.log);
    assert_eq!(host.plat_drivers.len(), 1);
    assert_eq!(host.plat_drivers[0].name, "loos-plat");
    assert_eq!(host.plat_drivers[0].bound.len(), 1, "probe bound to the platform device");
    let mut v = [0u8; 4];
    assert!(host.mmio_read(0xF800_0004, &mut v));
    assert_eq!(u32::from_le_bytes(v), 1, "probe incremented BAR[1]");

    assert_eq!(call_cleanup(&mut host, &loaded), 0);
    assert!(host.plat_drivers.is_empty(), "unregister dropped the driver");
    assert!(host.mmio_read(0xF800_0008, &mut v));
    assert_eq!(u32::from_le_bytes(v), 0xBEEF, "remove() stamped BAR[2] on unregister");
}

#[test]
fn real_clang_input_device_fixture_runs() {
    // The input subsystem, end to end: allocate + configure + register an
    // input_dev, capability bits land in the guest bitmaps, and reported
    // key/relative/sync events are captured by the host verbatim.
    let file = include_bytes!("fixtures/inputmod.ko");
    let img = parse(file).unwrap();
    let a = assess(&img, KNOWN_SYMBOLS, &kernel_crcs());
    assert_eq!(a.kind, KoKind::CharDevice, "{}", a.plain);
    assert_eq!(a.level, KoLevel::Runnable, "{}", a.plain);

    let mut host = LinuxHost::new();
    let (loaded, status) = load_and_init(&mut host, file).expect("load");
    assert_eq!(status, 0, "log: {:?}", host.log);
    assert!(host.log.iter().any(|l| l == "inputmod: registered"), "log: {:?}", host.log);
    assert_eq!(host.input_devices.len(), 1);
    assert_eq!(host.input_devices[0].name, "loos-test-input");
    assert_eq!(
        host.input_events,
        [
            ("loos-test-input".to_string(), 1u16, 30u16, 1),  // EV_KEY KEY_A down
            ("loos-test-input".to_string(), 2u16, 0u16, 5),   // EV_REL REL_X +5
            ("loos-test-input".to_string(), 0u16, 0u16, 0),   // EV_SYN SYN_REPORT
        ],
        "init-time reports captured in order"
    );
    // Capability bits written into the guest struct: evbit has KEY|REL|ABS,
    // keybit has A(30) and B(48), relbit/absbit have X(0).
    let idev = loaded.symbol_addr("idev").expect("idev symbol");
    let idev_val = unsafe { *(idev as *const u64) };
    let evbit = unsafe { *((idev_val + 32) as *const u64) };
    assert_eq!(evbit, (1 << 1) | (1 << 2) | (1 << 3), "EV_KEY|EV_REL|EV_ABS");
    let keybit = unsafe { *((idev_val + 48) as *const u64) };
    assert_eq!(keybit, (1u64 << 30) | (1u64 << 48), "KEY_A|KEY_B");
    let relbit = unsafe { *((idev_val + 144) as *const u64) };
    assert_eq!(relbit, 1, "REL_X");
    let absbit = unsafe { *((idev_val + 160) as *const u64) };
    assert_eq!(absbit, 1, "ABS_X");

    // Ioctl-triggered second report burst.
    let idx = host.chr_open("loos_input").expect("open");
    assert_eq!(host.chr_ioctl(idx, 0x222030, 0), 0);
    assert_eq!(host.input_events.len(), 6);
    assert_eq!(host.input_events[3], ("loos-test-input".to_string(), 1, 48, 1));
    assert_eq!(host.input_events[4], ("loos-test-input".to_string(), 1, 48, 0));
    assert_eq!(host.input_events[5], ("loos-test-input".to_string(), 0, 0, 0));

    assert_eq!(call_cleanup(&mut host, &loaded), 0);
    assert!(host.input_devices.is_empty(), "cleanup unregistered the device");
}

#[test]
fn real_clang_deferred_work_timer_completion() {
    // Deferred execution, the way real drivers use it every day: init
    // queues work and arms a timer; work completes a completion; the
    // timer callback re-queues the work. The host drives time and work
    // explicitly (advance_jiffies / run_work), like hardware would.
    let file = include_bytes!("fixtures/workmod.ko");
    let img = parse(file).unwrap();
    let a = assess(&img, KNOWN_SYMBOLS, &kernel_crcs());
    assert_eq!(a.kind, KoKind::CharDevice, "{}", a.plain);
    assert_eq!(a.level, KoLevel::Runnable, "{}", a.plain);

    let mut host = LinuxHost::new();
    let (loaded, status) = load_and_init(&mut host, file).expect("load");
    assert_eq!(status, 0, "log: {:?}", host.log);
    let idx = host.chr_open("workmod").expect("open");
    let count = |host: &mut LinuxHost, idx: usize, code: u32| -> u32 {
        let mut v = 0u32;
        assert_eq!(host.chr_ioctl(idx, code, &mut v as *mut u32 as u64), 4);
        v
    };
    assert_eq!(count(&mut host, idx, 0x222010), 0, "work queued but not run yet");
    assert_eq!(host.chr_ioctl(idx, 0x222012, 0), 0, "completion wait times out (nothing ran)");
    assert_eq!(host.run_work(), 1, "work_fn ran");
    assert_eq!(count(&mut host, idx, 0x222010), 1);
    assert_eq!(host.chr_ioctl(idx, 0x222012, 0), 100, "completion consumed (full timeout remains)");
    assert_eq!(host.chr_ioctl(idx, 0x222012, 0), 0, "second wait times out again");
    assert_eq!(count(&mut host, idx, 0x222011), 0, "timer not due yet");
    assert_eq!(host.advance_jiffies(60), 1, "50 ms timer fired");
    assert_eq!(count(&mut host, idx, 0x222011), 1);
    assert_eq!(host.run_work(), 1, "timer callback re-queued the work");
    assert_eq!(count(&mut host, idx, 0x222010), 2);
    assert_eq!(call_cleanup(&mut host, &loaded), 0);
}

#[test]
fn real_clang_module_params_applied_before_init() {
    let file = include_bytes!("fixtures/parammod.ko");
    let img = parse(file).unwrap();
    let a = assess(&img, KNOWN_SYMBOLS, &kernel_crcs());
    assert_eq!(a.kind, KoKind::CharDevice, "{}", a.plain);
    assert_eq!(a.level, KoLevel::Runnable, "{}", a.plain);

    // Insmod-style parameters reach the module before init_module runs.
    let mut host = LinuxHost::new();
    let params = [
        ("bump".to_string(), "10".to_string()),
        ("verbose".to_string(), "1".to_string()),
        ("label".to_string(), "hello-params".to_string()),
    ];
    let (loaded, status) = load_and_init_params(&mut host, file, &params).expect("load with params");
    assert_eq!(status, 0, "log: {:?}", host.log);
    assert!(host.log.iter().any(|l| l == "parammod: bump=10 verbose=1 label=hello-params"), "printk saw params: {:?}", host.log);
    let mut declared = module_params(&loaded);
    declared.sort();
    assert_eq!(declared, ["bump", "label", "verbose"]);

    let idx = host.chr_open("parammod").expect("open");
    let mut buf = *b"AB";
    assert_eq!(host.chr_ioctl(idx, 0x222000, buf.as_mut_ptr() as u64), 2);
    assert_eq!(&buf, b"KL", "bump=10 applied to the IOCTL increment");
    assert_eq!(call_cleanup(&mut host, &loaded), 0);

    // Defaults without parameters: bump=1, label=unset.
    let mut host2 = LinuxHost::new();
    let (loaded2, status2) = load_and_init(&mut host2, file).expect("load defaults");
    assert_eq!(status2, 0, "log: {:?}", host2.log);
    assert!(host2.log.iter().any(|l| l == "parammod: bump=1 verbose=0 label=unset"), "defaults: {:?}", host2.log);
    let idx2 = host2.chr_open("parammod").expect("open");
    let mut buf2 = *b"AB";
    assert_eq!(host2.chr_ioctl(idx2, 0x222000, buf2.as_mut_ptr() as u64), 2);
    assert_eq!(&buf2, b"BC");
    assert_eq!(call_cleanup(&mut host2, &loaded2), 0);

    // Unknown names and unparseable values are refused, like insmod.
    let mut host3 = LinuxHost::new();
    let err = load_and_init_params(&mut host3, file, &[("nope".to_string(), "1".to_string())]).err().expect("unknown param must fail");
    assert!(err.contains("unknown module parameter 'nope'"), "{err}");
    let err2 = load_and_init_params(&mut host3, file, &[("bump".to_string(), "banana".to_string())]).err().expect("bad value must fail");
    assert!(err2.contains("invalid value 'banana'"), "{err2}");
}

#[test]
fn signed_ko_verifies_and_unsigned_is_refused_by_policy() {
    let signed = include_bytes!("fixtures/pcinet_signed.ko");
    let (info, assessment) = linux_driver_info(signed, "pcinet.ko", "https://drivers.example.test").expect("package");
    assert!(assessment.runnable(), "{}", assessment.plain);
    assert!(info.signature_verified, "signed .ko must verify");
    assert_eq!(info.signature, "LoOS Test Signer");

    let unsigned = include_bytes!("fixtures/pcinet.ko");
    let (uinfo, _) = linux_driver_info(unsigned, "pcinet.ko", "https://drivers.example.test").expect("package");
    assert!(!uinfo.signature_verified);

    struct Mirror(Vec<u8>);
    impl Transport for Mirror {
        fn fetch(&mut self, _url: &str) -> Result<Vec<u8>, MgrError> {
            Ok(self.0.clone())
        }
    }
    let mut mgr = Manager::new(builtin_catalog().into_iter().filter(|d| d.id != "intel-e1000").collect());
    mgr.add_catalog(uinfo);
    let dev = Device::at(DeviceId::pci(0x8086, 0x100e, 0x8086, 0x1234, 0x0200_00, 0), "PCI 00:03.0");
    let mut probe = |_: &loos_drivers::DriverInfo| true;
    let strict = Policy { require_signature: true, ..Policy::default() };
    let mut mirror = Mirror(unsigned.to_vec());
    let err = mgr.install_best(&dev, &mut mirror, &strict, &mut probe).unwrap_err();
    assert!(matches!(err, MgrError::Policy(_)), "{err:?} (display: {err})");

    // Same bytes signed: passes the gate (and installs).
    let mut mgr2 = Manager::new(builtin_catalog().into_iter().filter(|d| d.id != "intel-e1000").collect());
    mgr2.add_catalog(info);
    let mut mirror2 = Mirror(signed.to_vec());
    let fix = mgr2.fix_all(&[dev], &mut mirror2, &strict, &mut probe);
    assert_eq!(fix.installed, vec!["linux-pcinet"]);
}

#[test]
fn loader_signature_gate_refuses_unsigned_self_signed_and_tampered() {
    let signed = include_bytes!("fixtures/pcinet_signed.ko");
    let unsigned = include_bytes!("fixtures/pcinet.ko");
    assert!(loos_signature_ok(signed), "correctly signed fixture must pass");
    assert!(!loos_signature_ok(unsigned), "unsigned module must be refused");

    let mut tampered = signed.to_vec();
    tampered[0x200] ^= 0x55;
    assert!(!loos_signature_ok(&tampered), "tampered module must be refused");

    let self_signed = loos_security::test_signing::sign_untrusted_test_image(&pci_net_driver());
    assert!(!loos_signature_ok(&self_signed), "self-signed/untrusted chain must be refused");

    // A module signed with the host test key (pinned test root) is accepted and loads.
    let test_signed = loos_security::test_signing::sign_test_image(&misc_driver());
    assert!(loos_signature_ok(&test_signed));
    let mut host = LinuxHost::new();
    let (_loaded, status) = load_and_init(&mut host, &test_signed).expect("signed module loads");
    assert_eq!(status, 0, "log: {:?}", host.log);
    assert!(host.misc.iter().any(|d| d.name == "loos_test"));
}

#[test]
fn ko_flows_through_the_driver_manager() {
    let file = loos_security::test_signing::sign_test_image(&pci_net_driver());
    let (info, assessment) = linux_driver_info(&file, "loos_pci_net.ko", "https://drivers.example.test").expect("package");
    assert!(assessment.runnable(), "{}", assessment.plain);
    assert_eq!(info.kind, DriverKind::LinuxKmd);
    assert_eq!(info.vendor_id, 0x8086);
    assert_eq!(info.device_id, 0x100e);
    assert_eq!(info.subsystem, 0x8086_1234);
    assert_eq!(info.class, loos_drivers::DeviceClass::Network);
    assert_eq!(info.sha256, sha256_hex(&file));
    assert_eq!(info.download_url, "https://drivers.example.test/loos_pci_net.ko");

    struct Mirror(Vec<u8>);
    impl Transport for Mirror {
        fn fetch(&mut self, url: &str) -> Result<Vec<u8>, MgrError> {
            assert_eq!(url, "https://drivers.example.test/loos_pci_net.ko");
            Ok(self.0.clone())
        }
    }
    let mut mgr = Manager::new(builtin_catalog());
    let dev = Device::at(DeviceId::pci(0x8086, 0x100e, 0x8086, 0x1234, 0x0200_00, 0), "PCI 00:03.0");
    // Before adding: builtin e1000 already drives it (no upgrade offered).
    assert!(mgr.scan_devices(&[dev.clone()])[0].upgrade.is_none());
    mgr.add_catalog(info);
    let reports = mgr.scan_devices(&[dev.clone()]);
    // Builtin e1000 (score 1000 exact subsystem) still wins over the .ko
    // modalias entry (also exact) — tier ties broken by version; either
    // way the device is Working. The .ko becomes the upgrade path on a
    // machine without the builtin, proven via a fresh manager below.
    assert_eq!(reports[0].status, loos_drivers::Status::Working);

    let misc_file = misc_driver();
    let (minfo, _) = linux_driver_info(&misc_file, "loos_test.ko", "https://drivers.example.test").expect("misc package");
    assert_eq!(minfo.id, "linux-loos_test");
    let mut mgr3 = Manager::new(builtin_catalog());
    mgr3.add_catalog(minfo);
    let mut mirror = Mirror(file);
    let mut probe = |_: &loos_drivers::DriverInfo| true;
    let policy = Policy::default();
    // Install the pci_net .ko via fix_all on a manager whose catalog has it
    // but where the builtin was removed by using a fresh catalog:
    let mut mgr4 = Manager::new(builtin_catalog().into_iter().filter(|d| d.id != "intel-e1000").collect());
    let (pinfo, _) = linux_driver_info(&mirror.0, "loos_pci_net.ko", "https://drivers.example.test").unwrap();
    mgr4.add_catalog(pinfo);
    let fix = mgr4.fix_all(&[dev.clone()], &mut mirror, &policy, &mut probe);
    assert_eq!(fix.installed, vec!["linux-loos_pci_net"], "lines: {:?}", fix.lines);
    assert_eq!(fix.reports[0].active.as_ref().unwrap().id, "linux-loos_pci_net");
    let _ = mgr3;
}

#[test]
fn manager_download_loads_ko_into_the_kernel_host() {
    use loos_drivers::DeviceId;

    struct Mirror(Vec<u8>);
    impl Transport for Mirror {
        fn fetch(&mut self, _url: &str) -> Result<Vec<u8>, MgrError> {
            Ok(self.0.clone())
        }
    }

    #[derive(Default)]
    struct HostLoader {
        host: Option<LinuxHost>,
        loaded: Option<loos_kmod::LoadedKo>,
        loads: usize,
        unloads: usize,
    }
    impl DriverLoader for HostLoader {
        fn load(&mut self, dev: &loos_drivers::Device, _info: &loos_drivers::DriverInfo, bytes: &[u8]) -> Result<(), MgrError> {
            self.loads += 1;
            let mut host = LinuxHost::new();
            host.add_pci_device(dev.id.vendor, dev.id.device, dev.id.subsystem_vendor, dev.id.subsystem, dev.id.class_code);
            let (loaded, status) = load_and_init(&mut host, bytes).map_err(MgrError::Load)?;
            if status != 0 {
                return Err(MgrError::Load(format!("init_module returned {status}")));
            }
            assert!(host.pci_drivers.iter().any(|d| !d.bound.is_empty()), "downloaded module bound its device");
            assert!(!host.netdevs.is_empty(), "guest registered its netdev in the kernel host");
            self.host = Some(host);
            self.loaded = Some(loaded);
            Ok(())
        }
        fn unload(&mut self, _dev: &loos_drivers::Device, _id: &str) -> Result<(), MgrError> {
            self.unloads += 1;
            if let (Some(mut host), Some(loaded)) = (self.host.take(), self.loaded.take()) {
                let _ = call_cleanup(&mut host, &loaded);
            }
            Ok(())
        }
    }

    let file = pci_net_driver();
    let signed = loos_security::test_signing::sign_test_image(&file);
    let (info, _) = linux_driver_info(&signed, "loos_pci_net.ko", "https://drivers.example.test").unwrap();
    let dev = Device::at(DeviceId::pci(0x8086, 0x100e, 0x8086, 0x1234, 0x0200_00, 0), "PCI 00:03.0");
    let mut mgr = Manager::new(builtin_catalog().into_iter().filter(|d| d.id != "intel-e1000").collect());
    mgr.add_catalog(info);
    let mut mirror = Mirror(signed);
    let mut loader = HostLoader::default();
    let mut probe = |_: &loos_drivers::DriverInfo| true;
    let fix = mgr.fix_all_with_loader(&[dev.clone()], &mut mirror, &Policy::default(), &mut loader, &mut probe);
    assert_eq!(fix.installed, vec!["linux-loos_pci_net"], "lines: {:?}", fix.lines);
    assert_eq!(loader.loads, 1);
    assert!(loader.host.as_ref().is_some_and(|h| !h.netdevs.is_empty()), "loaded image stays resident in the kernel");
    assert!(loader.host.as_mut().unwrap().net_open("ethX").is_ok());

    assert!(mgr.rollback_with_loader(&dev, &mut loader));
    assert_eq!(loader.unloads, 1);
    assert!(loader.host.is_none(), "rollback unloaded the driver");
}

#[test]
fn native_elf_driver_receives_device_and_cleans_up() {
    let file = native_driver();
    let loaded = load_native(&file).expect("self-contained native ELF loads");
    let mut bar = vec![0u8; 0x1000];
    let dev = NativeDevice {
        vendor: 0x8086,
        device: 0x100e,
        subsystem_vendor: 0x8086,
        subsystem: 0x1234,
        class_code: 0x0200_00,
        irq: 11,
        bar0_phys: 0xFEB0_0000,
        bar0_size: 0x1000,
        bar0_ptr: bar.as_mut_ptr(),
    };
    assert_eq!(call_native_init(&loaded, &dev), 0);
    assert_eq!(u32::from_le_bytes(bar[..4].try_into().unwrap()), 0x1234_5678, "native driver wrote BAR[0]");
    assert_eq!(call_native_cleanup(&loaded), 0, "cleanup_module ran");
    let mut missing_bar = dev;
    missing_bar.bar0_ptr = core::ptr::null_mut();
    assert_eq!(call_native_init(&loaded, &missing_bar), -19, "null BAR rejected");

    // A Linux `.ko` with unresolved host imports is not a valid native image.
    let err = match load_native(&misc_driver()) {
        Ok(_) => panic!("Linux module must not load as native"),
        Err(e) => e,
    };
    assert!(err.contains("unresolved import"), "{err}");
}

#[test]
fn manager_download_loads_native_elf_driver() {
    struct Mirror(Vec<u8>);
    impl Transport for Mirror {
        fn fetch(&mut self, _url: &str) -> Result<Vec<u8>, MgrError> {
            Ok(self.0.clone())
        }
    }
    #[derive(Default)]
    struct NativeLoader {
        loaded: Option<loos_kmod::LoadedKo>,
        bar: Vec<u8>,
        unloads: usize,
    }
    impl DriverLoader for NativeLoader {
        fn load(&mut self, dev: &Device, _info: &DriverInfo, bytes: &[u8]) -> Result<(), MgrError> {
            let loaded = load_native(bytes).map_err(MgrError::Load)?;
            self.bar = vec![0u8; 0x1000];
            let nd = NativeDevice {
                vendor: dev.id.vendor,
                device: dev.id.device,
                subsystem_vendor: dev.id.subsystem_vendor,
                subsystem: dev.id.subsystem,
                class_code: dev.id.class_code,
                irq: 11,
                bar0_phys: 0xFEB0_0000,
                bar0_size: 0x1000,
                bar0_ptr: self.bar.as_mut_ptr(),
            };
            if call_native_init(&loaded, &nd) != 0 {
                return Err(MgrError::Load("native init failed".into()));
            }
            self.loaded = Some(loaded);
            Ok(())
        }
        fn unload(&mut self, _dev: &Device, _id: &str) -> Result<(), MgrError> {
            if let Some(loaded) = self.loaded.take() {
                let _ = call_native_cleanup(&loaded);
            }
            self.unloads += 1;
            Ok(())
        }
    }

    let file = loos_security::test_signing::sign_test_image(&native_driver());
    let manifest = format!(
        "id=native-test\nname=Native Test Driver\nclass=network\nkind=native\ntier=vendor\nbus=pci\nvendor-id=0x8086\ndevice-id=0x100e\nurl=https://drivers.example.test/native-test.elf\nsize={}\nsha256={}\n",
        file.len(),
        sha256_hex(&file)
    );
    let info = DriverInfo::parse_manifest(&manifest).unwrap();
    assert_eq!(info.kind, DriverKind::DownloadedNative);
    let dev = Device::at(DeviceId::pci(0x8086, 0x100e, 0, 0, 0x0200_00, 0), "PCI 00:03.0");
    let mut mgr = Manager::new(builtin_catalog().into_iter().filter(|d| d.id != "intel-e1000").collect());
    mgr.add_catalog(info);
    let mut mirror = Mirror(file);
    let mut loader = NativeLoader::default();
    let mut probe = |_: &DriverInfo| true;
    let fix = mgr.fix_all_with_loader(&[dev.clone()], &mut mirror, &Policy::default(), &mut loader, &mut probe);
    assert_eq!(fix.installed, vec!["native-test"]);
    assert_eq!(u32::from_le_bytes(loader.bar[..4].try_into().unwrap()), 0x1234_5678, "native driver ran with BAR");
    assert!(mgr.rollback_with_loader(&dev, &mut loader));
    assert_eq!(loader.unloads, 1);
    assert!(loader.loaded.is_none());
}
