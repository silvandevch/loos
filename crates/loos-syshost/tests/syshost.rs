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
    let file = loos_security::test_signing::sign_test_image(&file);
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
fn manager_download_loads_sys_into_the_kernel_host() {
    use loos_drivers::manager::{sha256_hex, DriverLoader, Error as MgrError, Manager, Policy, Transport};
    use loos_drivers::{builtin_catalog, Device, DeviceId};

    struct Mirror(Vec<u8>);
    impl Transport for Mirror {
        fn fetch(&mut self, _url: &str) -> Result<Vec<u8>, MgrError> {
            Ok(self.0.clone())
        }
    }
    #[derive(Default)]
    struct SysLoader {
        host: Option<NtHost>,
        loaded: Option<loos_syshost::LoadedSys>,
        loads: usize,
        unloads: usize,
    }
    impl DriverLoader for SysLoader {
        fn load(&mut self, _dev: &Device, _info: &loos_drivers::DriverInfo, bytes: &[u8]) -> Result<(), MgrError> {
            self.loads += 1;
            let mut host = NtHost::new();
            let (loaded, status) = load_and_start(&mut host, bytes).map_err(MgrError::Load)?;
            if status != 0 {
                return Err(MgrError::Load(format!("DriverEntry returned {status:#x}")));
            }
            assert!(host.device_names().contains(&"\\Device\\LoosEcho"));
            let mut out = [0u8; 4];
            let (st, n) = host.device_control("\\DosDevices\\LoosEcho", 0x222000, b"AB", &mut out);
            assert_eq!((st, n, &out[..2]), (0, 2, &b"BC"[..]), "loaded guest answers IOCTLs in kernel host");
            self.host = Some(host);
            self.loaded = Some(loaded);
            Ok(())
        }
        fn unload(&mut self, _dev: &Device, _id: &str) -> Result<(), MgrError> {
            self.unloads += 1;
            if let Some(mut host) = self.host.take() {
                host.unload_driver();
            }
            self.loaded = None;
            Ok(())
        }
    }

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
    let (file, _) = class_driver();
    let file = loos_security::test_signing::sign_test_image(&file);
    let (info, _) = loos_syshost::inf::windows_driver_info(INF, "https://drivers.example.test", &file).unwrap();
    assert_eq!(info.sha256, sha256_hex(&file));
    let dev = Device::at(DeviceId::pci(0x10ec, 0x8168, 0x10ec, 0x0123, 0x0200_00, 7), "PCI 03:00.0");
    let mut mgr = Manager::new(builtin_catalog());
    mgr.add_catalog(info);
    let mut mirror = Mirror(file);
    let mut loader = SysLoader::default();
    let mut probe = |_: &loos_drivers::DriverInfo| true;
    let fix = mgr.fix_all_with_loader(&[dev.clone()], &mut mirror, &Policy::default(), &mut loader, &mut probe);
    assert_eq!(fix.installed, vec!["win-rtk64"]);
    assert_eq!(loader.loads, 1);
    assert!(loader.host.as_ref().is_some_and(|h| h.device_names().contains(&"\\Device\\LoosEcho")));
    assert!(mgr.rollback_with_loader(&dev, &mut loader));
    assert_eq!(loader.unloads, 1);
    assert!(loader.host.is_none());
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
fn dxgk_kmddod_fixture_registers_starts_presents() {
    // Real KMDDOD registration (dispmprt.h layouts): DxgkInitializeDisplayOnlyDriver
    // with KMDDOD_INITIALIZATION_DATA, lifecycle via DxgkDdiAddDevice/StartDevice,
    // child queries, and PresentDisplayOnly with the real DXGKARG layout.
    let file = include_bytes!("fixtures/dxgkfull.sys");
    let img = parse(file).unwrap();
    let a = assess(&img, KNOWN);
    assert_eq!(a.kind, SysKind::DxgkMiniport, "{}", a.plain);
    assert_eq!(a.level, loos_syshost::pe::Level::Runnable, "{}", a.plain);

    let mut host = NtHost::new();
    assert!(!host.mmio_pre_map(0xF800_0000, 0x40_0000).is_null());
    let (_loaded, status) = load_and_start(&mut host, file).expect("load");
    assert_eq!(status, 0, "DxgkInitializeDisplayOnlyDriver failed; log: {:?}", host.log);
    assert_eq!(host.dxgk.model, loos_syshost::dxgk::DxgkModel::Dod);

    host.dxgk_start_adapter_full("\\Device\\LoosDxgk").expect("add/start");
    assert_eq!(host.dxgk.num_sources, 1);
    assert_eq!(host.dxgk.children, [(0, 1)], "one TypeVideoOutput child, uid 0");
    assert!(host.dxgk.child_connected, "QueryChildStatus reported Connected");
    let mut bar = [0u8; 4];
    assert!(host.mmio_read(0xF800_0000, &mut bar));
    assert_eq!(u32::from_le_bytes(bar), 0x4C4F_4F53, "StartDevice stamped the BAR magic");

    // Present a 2-row frame (pitch 32, bpp 4) dirty-recting only (1,0)-(3,2).
    let src: Vec<u8> = (0..64).map(|i| 0xA0u8.wrapping_add(i as u8)).collect();
    host.dxgk_present_display_only(&src, 4, 32, &[(1, 0, 3, 2)]).expect("present");
    assert_eq!(host.dxgk.presents, 1);
    let mut px = [0u8; 4];
    assert!(host.mmio_read(0xF800_0004, &mut px), "pixel (1,0) written");
    assert_eq!(&px, &src[4..8]);
    assert!(host.mmio_read(0xF800_0024, &mut px), "pixel (1,1) written");
    assert_eq!(&px, &src[36..40]);
    assert!(host.mmio_read(0xF800_0010, &mut px), "pixel (4,0) outside rect");
    assert_eq!(px, [0, 0, 0, 0], "outside the dirty rect stays untouched");

    host.dxgk_stop_adapter().expect("stop/remove");
    assert!(host.mmio_read(0xF800_0004, &mut px));
    assert_eq!(u32::from_le_bytes(px), 0x5151, "StopDevice stamped BAR[1]");
}

#[test]
fn dxgk_full_model_fixture_registers_and_starts() {
    // Full WDDM registration path (DxgkInitialize + DRIVER_INITIALIZATION_DATA):
    // same head callbacks, no PresentDisplayOnly slot.
    let file = include_bytes!("fixtures/dxgkmin.sys");
    let img = parse(file).unwrap();
    let a = assess(&img, KNOWN);
    assert_eq!(a.kind, SysKind::DxgkMiniport, "{}", a.plain);
    assert_eq!(a.level, loos_syshost::pe::Level::Runnable, "{}", a.plain);

    let mut host = NtHost::new();
    assert!(!host.mmio_pre_map(0xF800_0000, 0x40_0000).is_null());
    let (_loaded, status) = load_and_start(&mut host, file).expect("load");
    assert_eq!(status, 0, "DxgkInitialize failed; log: {:?}", host.log);
    assert_eq!(host.dxgk.model, loos_syshost::dxgk::DxgkModel::Full);
    assert_eq!(host.dxgk.full.map(|f| f.present_display_only), Some(0));

    host.dxgk_start_adapter_full("\\Device\\LoosDxgk").expect("add/start");
    assert_eq!(host.dxgk.children, [(0, 1)]);
    assert!(host.dxgk.child_connected);
    let mut bar = [0u8; 4];
    assert!(host.mmio_read(0xF800_0000, &mut bar));
    assert_eq!(u32::from_le_bytes(bar), 0x4C4F_4F53);

    // QueryAdapterInfo plumbing: guest fills the output buffer + stamps the type.
    host.dxgk_query_adapter_info(1, 64).expect("query DriverCaps");
    assert_eq!(&host.dxgk.last_query_output[0..4], &0xD15E_A5E5u32.to_le_bytes(), "guest magic in output");
    assert_eq!(&host.dxgk.last_query_output[4..8], &0x1234u32.to_le_bytes());
    assert!(host.mmio_read(0xF800_0014, &mut bar));
    assert_eq!(u32::from_le_bytes(bar), 1, "guest saw query type 1");

    // Allocation bookkeeping: handles come back at DXGK_ALLOCATION_INFO+0x38.
    let handles = host.dxgk_create_allocation(2).expect("create allocations");
    assert_eq!(handles, [0xA110_C000, 0xA110_C001]);
    assert_eq!(host.dxgk.allocations, handles);
    assert!(host.mmio_read(0xF800_0018, &mut bar));
    assert_eq!(u32::from_le_bytes(bar), 2, "guest created 2 allocations");
    host.dxgk_destroy_allocations().expect("destroy allocations");
    assert!(host.dxgk.allocations.is_empty());
    assert!(host.mmio_read(0xF800_001C, &mut bar));
    assert_eq!(u32::from_le_bytes(bar), 2, "guest destroyed 2 allocations");

    // Render present plumbing: CreateDevice, then Present validates the
    // host-supplied DMA buffer magic and stamps BAR[8].
    let dev = host.dxgk_create_device().expect("create device");
    assert_ne!(dev, 0);
    let mut cmd = vec![0u8; 64];
    cmd[0..4].copy_from_slice(&0xC0FF_EE01u32.to_le_bytes());
    host.dxgk_present_full(&cmd).expect("present");
    assert!(host.mmio_read(0xF800_0020, &mut bar));
    assert_eq!(u32::from_le_bytes(bar), 0x9E57, "guest Present consumed the DMA buffer magic");

    // Context lifecycle + Render: create reports DMA size, render validates
    // the command magic, destroy stamps its marker.
    let ctx = host.dxgk_create_context().expect("create context");
    assert_ne!(ctx, 0);
    assert_eq!(host.dxgk.context_dma_size, 0x10000, "ContextInfo.DmaBufferSize round-tripped");
    assert!(host.mmio_read(0xF800_0024, &mut bar));
    assert_eq!(u32::from_le_bytes(bar), 0xC057, "CreateContext stamped BAR[9]");
    let mut cmd = vec![0u8; 32];
    cmd[0..4].copy_from_slice(&0xC0FF_EE02u32.to_le_bytes());
    host.dxgk_render(&cmd).expect("render");
    assert_eq!(host.dxgk.renders, 1);
    assert!(host.mmio_read(0xF800_002C, &mut bar));
    assert_eq!(u32::from_le_bytes(bar), 0x9E57, "Render consumed the command magic");
    host.dxgk_destroy_context().expect("destroy context");
    assert_eq!(host.dxgk.context_handle, 0);
    assert!(host.mmio_read(0xF800_0028, &mut bar));
    assert_eq!(u32::from_le_bytes(bar), 0xDEAD, "DestroyContext stamped BAR[10]");

    host.dxgk_stop_adapter().expect("stop/remove");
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
    assert!(!loos_syshost::pe::loos_signature_ok(&tampered));
}

#[test]
fn signature_gate_refuses_unsigned_and_self_signed_and_loads_signed() {
    let (unsigned, _) = class_driver();
    assert!(!loos_syshost::pe::loos_signature_ok(&unsigned), "unsigned .sys must be refused");
    let img = parse(&unsigned).unwrap();
    assert!(img.signature.is_none());

    let self_signed = loos_security::test_signing::sign_untrusted_test_image(&unsigned);
    assert!(!loos_syshost::pe::loos_signature_ok(&self_signed), "untrusted/self-signed .sys must be refused");

    let signed = loos_security::test_signing::sign_test_image(&unsigned);
    assert!(loos_syshost::pe::loos_signature_ok(&signed));
    let img = parse(&signed).unwrap();
    let sig = img.signature.clone().expect("trailer parsed");
    assert!(sig.loos_format && sig.verified);
    assert_eq!(sig.signer, "fallback.local");

    let mut host = NtHost::new();
    let (_loaded, status) = load_and_start(&mut host, &signed).expect("signed .sys loads");
    assert_eq!(status, 0, "log: {:?}", host.log);
    assert!(host.device_names().contains(&"\\Device\\LoosEcho"));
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
    // The guest also reads its PollMs config DWORD from the registry.
    host.reg_set_dword("\\Registry\\Machine\\SYSTEM\\CurrentControlSet\\Services\\LoosWdm", "PollMs", 1234);
    host.fs_seed("\\LoOS\\config.txt", &0xCAFE_BABEu32.to_le_bytes());
    assert_eq!(host.pnp_start_device_with_resources("\\Device\\LoosWdm", 0xF800_0000, 0x1000, 11, 11), 0);
    assert!(host.mmio_write(0xF800_0000, &0x4C4F_4F53u32.to_le_bytes()), "guest mapped the BAR");
    assert_eq!(host.trigger_interrupt(11), 1, "guest ISR ran");
    // Registry round-trip in START: PollMs read into BAR[3], Started read back into BAR[4].
    let mut regv = [0u8; 4];
    assert!(host.mmio_read(0xF800_000C, &mut regv));
    assert_eq!(u32::from_le_bytes(regv), 1234, "guest read PollMs=1234 from the registry");
    assert!(host.mmio_read(0xF800_0010, &mut regv));
    assert_eq!(u32::from_le_bytes(regv), 1, "guest wrote Started=1 and read it back");
    assert_eq!(host.reg_get_value("\\Registry\\Machine\\SYSTEM\\CurrentControlSet\\Services\\LoosWdm", "Started"), Some((4, 1u32.to_le_bytes().to_vec())));
    // File read in START: ZwCreateFile + ZwReadFile stamped BAR[5]=bytes, BAR[6]=first dword.
    assert!(host.mmio_read(0xF800_0014, &mut regv));
    assert_eq!(u32::from_le_bytes(regv), 4, "guest read 4 config bytes");
    assert!(host.mmio_read(0xF800_0018, &mut regv));
    assert_eq!(u32::from_le_bytes(regv), 0xCAFE_BABE, "first config dword");
    // IRP_MJ_CREATE delivery: the guest claims an FsContext marker on the
    // stack FileObject; nt_close_file delivers MJ_CLOSE afterwards.
    let cname_utf16: Vec<u16> = "\\LoOS\\config.txt".encode_utf16().chain(std::iter::once(0)).collect();
    let cname_us = loos_syshost::nt::UnicodeString { len: ((cname_utf16.len() - 1) * 2) as u16, max_len: (cname_utf16.len() * 2) as u16, buffer: cname_utf16.as_ptr() as *mut u16 };
    let fo = host.nt_open_file("\\Device\\LoosWdm", &cname_us).expect("MJ_CREATE delivery");
    assert_ne!(fo, 0);
    assert!(host.mmio_read(0xF800_001C, &mut regv));
    assert_eq!(u32::from_le_bytes(regv), 0xCF57, "CREATE handler stamped the FsContext marker");
    host.nt_close_file(fo).expect("MJ_CLOSE delivery");

    let mut out = [0u8; 4];
    let (st, n) = host.device_control("\\DosDevices\\LoosWdm", 0x222004, &[], &mut out);
    assert_eq!((st, n), (0, 4));
    assert_eq!(u32::from_le_bytes(out), 1, "ISR incremented the BAR counter");
    let (st, n) = host.device_control("\\DosDevices\\LoosWdm", 0x222000, b"AB", &mut out);
    assert_eq!(st, 0);
    assert_eq!(n, 2);
    assert_eq!(&out[..2], b"BC");

    // Timer + DPC + event chain: START armed a periodic 50 ms timer whose
    // DPC stamps BAR[2] and signals the event. Before any expiry the wait
    // reports STATUS_TIMEOUT (the host never blocks) and the counter is 0.
    let mut out8 = [0u8; 8];
    let rd = |host: &mut NtHost, out8: &mut [u8; 8]| {
        let (st, n) = host.device_control("\\DosDevices\\LoosWdm", 0x222008, &[], out8);
        assert_eq!((st, n), (0, 8), "log: {:?}", host.log);
        (u32::from_le_bytes(out8[0..4].try_into().unwrap()), u32::from_le_bytes(out8[4..8].try_into().unwrap()))
    };
    assert_eq!(rd(&mut host, &mut out8), (0x102, 0), "STATUS_TIMEOUT, DPC never ran");
    host.advance_time_ms(60);
    assert_eq!(host.run_dpcs(), 1, "one expiry queued one DPC");
    assert_eq!(rd(&mut host, &mut out8), (0, 1), "event signaled, BAR counter stamped");
    host.advance_time_ms(50);
    assert_eq!(host.run_dpcs(), 1, "periodic timer fires again");
    assert_eq!(rd(&mut host, &mut out8), (0, 2), "notification event stays signaled, counter grows");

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

    // Deliberately wrong placeholder name: the compiled driver assigns
    // \\Device\\LoosKmdf itself (WdfDeviceInitAssignName) in DeviceAdd.
    let name_utf16: Vec<u16> = "\\Device\\WrongName".encode_utf16().chain(std::iter::once(0)).collect();
    let name_us = UnicodeString { len: ((name_utf16.len() - 1) * 2) as u16, max_len: (name_utf16.len() * 2) as u16, buffer: name_utf16.as_ptr() as *mut u16 };
    assert!(!host.mmio_pre_map(0xF800_0000, 0x1000).is_null());
    assert!(host.mmio_write(0xF800_0000, &0x4C4F_4F53u32.to_le_bytes()));
    host.kmdf_add_device_with_resources(&name_us, Some((0xF800_0000, 0x1000, 11, 11))).expect("EvtDriverDeviceAdd+PrepareHardware");
    let mut marker = [0u8; 4];
    assert!(host.mmio_read(0xF800_0004, &mut marker));
    assert_eq!(u32::from_le_bytes(marker), 0x1234, "PrepareHardware (compiled) stamped the BAR");
    assert!(host.device_names().contains(&"\\Device\\LoosKmdf"), "AssignName won: {:?}", host.device_names());
    assert!(!host.device_names().contains(&"\\Device\\WrongName"), "placeholder must not survive: {:?}", host.device_names());
    assert_eq!(host.kmdf.queues.len(), 1);

    let mut out = [0u8; 4];
    let (st, n) = host.device_control("\\DosDevices\\LoosKmdf", 0x222000, b"AB", &mut out);
    assert_eq!(st, 0, "log: {:?}", host.log);
    assert_eq!(n, 2);
    assert_eq!(&out[..2], b"BC", "compiled EvtIoDeviceControl incremented the buffer");

    // KMDF DPC queued from EvtIoDeviceControl: runs on host.run_dpcs().
    let bar32 = |host: &NtHost, dword: u64| {
        let mut v = [0u8; 4];
        assert!(host.mmio_read(0xF800_0000 + dword * 4, &mut v), "BAR dword {dword}");
        u32::from_le_bytes(v)
    };
    assert_eq!(bar32(&host, 4), 0, "DPC has not run yet");
    let (st, _) = host.device_control("\\DosDevices\\LoosKmdf", 0x222004, &[], &mut out);
    assert_eq!(st, 0, "log: {:?}", host.log);
    assert_eq!(host.run_dpcs(), 1, "queued KMDF DPC executed");
    assert_eq!(bar32(&host, 4), 1, "DPC stamped BAR[4]");

    // KMDF periodic timer (Period=50 ms) rides the NT clock/DPC machinery.
    assert_eq!(bar32(&host, 3), 0, "timer has not fired yet");
    host.advance_time_ms(60);
    assert_eq!(host.run_dpcs(), 1, "one timer expiry -> one EvtTimerFunc");
    assert_eq!(bar32(&host, 3), 1, "EvtTimerFunc stamped BAR[3]");
    host.advance_time_ms(50);
    assert_eq!(host.run_dpcs(), 1);
    assert_eq!(bar32(&host, 3), 2, "periodic timer fired again");

    // File-object lifecycle: CREATE allocates the typed context via
    // EvtDeviceFileCreate; CLOSE runs Cleanup (context still readable)
    // then Close.
    let fname_utf16: Vec<u16> = "\\DosDevices\\LoosKmdf".encode_utf16().chain(std::iter::once(0)).collect();
    let fname_us = UnicodeString { len: ((fname_utf16.len() - 1) * 2) as u16, max_len: (fname_utf16.len() * 2) as u16, buffer: fname_utf16.as_ptr() as *mut u16 };
    let fo = host.kmdf_create_file("\\Device\\LoosKmdf", &fname_us).expect("create file");
    assert_ne!(fo, 0);
    host.kmdf_close_file(fo).expect("close file");
    assert_eq!(bar32(&host, 5), 1, "EvtFileCleanup saw opens==1 from the typed context");
    assert_eq!(bar32(&host, 6), 1, "EvtFileClose ran once");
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
