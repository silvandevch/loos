use loos_drivers::hw::PortIo32;
use loos_drivers::pci::*;
use std::collections::BTreeMap;

#[derive(Clone)]
struct Bar {
    off: u8,
    size: u64,
    /// Low-dword type/prefetch flags.
    flags: u32,
    is_64: bool,
}

#[derive(Clone)]
struct Dev {
    regs: [u8; 256],
    bars: Vec<Bar>,
}

impl Dev {
    fn new(vendor: u16, device: u16, class: u32, header: u8) -> Self {
        let mut regs = [0u8; 256];
        regs[0..2].copy_from_slice(&vendor.to_le_bytes());
        regs[2..4].copy_from_slice(&device.to_le_bytes());
        // `class` uses the packed base<<16 | sub<<8 | prog-if form; PCI
        // config space places it in bits 24:8 of the dword at 0x08.
        regs[8..12].copy_from_slice(&(class << 8).to_le_bytes());
        regs[14] = header;
        Dev { regs, bars: Vec::new() }
    }
    fn set8(&mut self, off: usize, v: u8) {
        self.regs[off] = v;
    }
    fn set32(&mut self, off: usize, v: u32) {
        self.regs[off..off + 4].copy_from_slice(&v.to_le_bytes());
    }
    fn get32(&self, off: usize) -> u32 {
        u32::from_le_bytes(self.regs[off..off + 4].try_into().unwrap())
    }
}

struct MockCfg {
    devs: BTreeMap<(u8, u8, u8), Dev>,
}

impl MockCfg {
    fn new() -> Self {
        MockCfg { devs: BTreeMap::new() }
    }
    fn add(&mut self, bus: u8, dev: u8, func: u8, d: Dev) {
        self.devs.insert((bus, dev, func), d);
    }
}

impl PciConfig for MockCfg {
    fn read32(&mut self, bus: u8, dev: u8, func: u8, off: u8) -> u32 {
        let Some(d) = self.devs.get(&(bus, dev, func)) else { return 0xffff_ffff };
        let off = (off & 0xfc) as usize;
        let raw = d.get32(off);
        if raw == 0xffff_ffff {
            for b in &d.bars {
                if off == b.off as usize {
                    return (b.size.wrapping_neg() & 0xffff_ffff) as u32 | b.flags;
                }
                if b.is_64 && off == b.off as usize + 4 {
                    return (b.size.wrapping_neg() >> 32) as u32;
                }
            }
        }
        raw
    }

    fn write32(&mut self, bus: u8, dev: u8, func: u8, off: u8, val: u32) {
        let Some(d) = self.devs.get_mut(&(bus, dev, func)) else { return };
        let off = (off & 0xfc) as usize;
        if off == 4 {
            // Command/status: command is writable, status is W1C/RO and zero writes leave it alone.
            d.regs[4..6].copy_from_slice(&(val as u16).to_le_bytes());
        } else {
            d.regs[off..off + 4].copy_from_slice(&val.to_le_bytes());
        }
    }
}

#[test]
fn scan_walks_multifunction_and_records_class() {
    let mut cfg = MockCfg::new();
    let mut f0 = Dev::new(0x8086, 0x1234, 0x0200_00, 0x80); // multifunction NIC
    f0.set8(8, 0x06); // revision
    cfg.add(0, 1, 0, f0);
    cfg.add(0, 1, 2, Dev::new(0x8086, 0x5678, 0x0403_00, 0x80));
    cfg.add(0, 2, 0, Dev::new(0x1af4, 0x1000, 0x0100_00, 0x00));
    let mut bus = PciBus::new(cfg);
    let found = bus.scan(64);
    assert_eq!(found.len(), 3);
    let nic = found.iter().find(|d| d.device == 0x1234).unwrap();
    assert_eq!(nic.addr, PciAddress { bus: 0, dev: 1, func: 0 });
    assert_eq!((nic.class_code, nic.subclass, nic.prog_if, nic.revision), (0x02, 0x00, 0x00, 0x06));
    assert_eq!(nic.class_code24(), 0x0200_00);
    assert!(nic.is_multifunction() && !nic.is_bridge());
    let audio = found.iter().find(|d| d.device == 0x5678).unwrap();
    assert_eq!(audio.addr.func, 2);
    // Limit is respected.
    assert_eq!(bus.scan(2).len(), 2);
    assert!(bus.scan(0).is_empty());
}

#[test]
fn legacy_backend_uses_cf8_cfc_and_endian_offsets() {
    struct Ports {
        addr: u32,
        data: u32,
        log: Vec<(u16, u32)>,
    }
    impl PortIo32 for Ports {
        fn inl(&mut self, port: u16) -> u32 {
            match port {
                0xcfc => self.data,
                _ => 0,
            }
        }
        fn outl(&mut self, port: u16, val: u32) {
            self.log.push((port, val));
            if port == 0xcf8 {
                self.addr = val;
            } else if port == 0xcfc {
                self.data = val;
            }
        }
    }
    let mut pci = LegacyPci::new(Ports { addr: 0, data: 0x1234_5678, log: Vec::new() });
    let v = pci.read32(3, 5, 2, 0x1c);
    assert_eq!(v, 0x1234_5678);
    assert_eq!(pci.io().log[0], (0xcf8, 0x8000_0000 | 3 << 16 | 5 << 11 | 2 << 8 | 0x1c));
    pci.write32(0, 1, 0, 0x10, 0xdead_beef);
    assert_eq!(pci.io().log.last(), Some(&(0xcfc, 0xdead_beef)));

    // Device with 32-bit, 64-bit and I/O BARs.
    let mut cfg = MockCfg::new();
    let mut d = Dev::new(0x8086, 0x100e, 0x0200_00, 0);
    d.set16_command(0x0107); // IO | MEMORY | BUS_MASTER | SERR
    d.set32(0x10, 0xfeb0_0008); // BAR0 memory 32-bit, size 16 KiB, prefetchable
    d.bars.push(Bar { off: 0x10, size: 0x4000, flags: 0b1000, is_64: false });
    d.set32(0x18, 0x2345_0004); // BAR2 low: 64-bit memory, base 0x1_2345_0000
    d.set32(0x1c, 0x0000_0001);
    d.bars.push(Bar { off: 0x18, size: 0x1_0000, flags: 0b0100, is_64: true });
    d.set32(0x20, 0x0000_c001); // BAR4 I/O, size 256 bytes
    d.bars.push(Bar { off: 0x20, size: 0x100, flags: 1, is_64: false });
    cfg.add(0, 3, 0, d);
    let mut bus = PciBus::new(cfg);
    let dev = PciDevice {
        addr: PciAddress { bus: 0, dev: 3, func: 0 },
        vendor: 0x8086,
        device: 0x100e,
        class_code: 0x02,
        subclass: 0,
        prog_if: 0,
        revision: 0,
        header_type: 0,
    };
    let b0 = bus.bar(&dev, 0).unwrap().unwrap();
    assert_eq!(b0.kind, BarKind::Memory);
    assert_eq!((b0.address, b0.size, b0.is_64bit, b0.prefetchable), (0xfeb0_0000, 0x4000, false, true));
    let b2 = bus.bar(&dev, 2).unwrap().unwrap();
    assert_eq!(b2.kind, BarKind::Memory);
    assert_eq!((b2.address, b2.size, b2.is_64bit), (0x1_2345_0000, 0x1_0000, true));
    let b4 = bus.bar(&dev, 4).unwrap().unwrap();
    assert_eq!(b4.kind, BarKind::Io);
    assert_eq!((b4.address, b4.size), (0xc000, 0x100));
    // Configuration and command register are restored byte-for-byte after sizing.
    assert_eq!(bus.read32(&dev, 0x10), 0xfeb0_0008);
    assert_eq!(bus.read32(&dev, 0x18), 0x2345_0004);
    assert_eq!(bus.read32(&dev, 0x1c), 0x0000_0001);
    assert_eq!(bus.read32(&dev, 0x20), 0x0000_c001);
    assert_eq!(bus.command(&dev), 0x0107);
    // Empty BAR, reserved type and out-of-range index.
    assert_eq!(bus.bar(&dev, 1).unwrap(), None);
    assert_eq!(bus.bar(&dev, 6), Err(PciError::Invalid));
    bus.write32(&dev, 0x14, 0x0000_0002); // reserved memory type 1
    assert_eq!(bus.bar(&dev, 1), Err(PciError::UnsupportedBar));
}

trait DevExt {
    fn set16_command(&mut self, cmd: u16);
}
impl DevExt for Dev {
    fn set16_command(&mut self, cmd: u16) {
        self.regs[4..6].copy_from_slice(&cmd.to_le_bytes());
    }
}

#[test]
fn capability_walk_finds_caps_and_survives_loops() {
    let mut cfg = MockCfg::new();
    let mut d = Dev::new(0x8086, 0x1000, 0x0200_00, 0);
    d.set16_command(0x0000); // command low
    d.set32(4, 0x0010_0000); // status capability-list bit (bit4) in upper half
    d.set8(0x34, 0x50);
    d.set32(0x50, 0x0000_6009); // vendor cap id 9, next 0x60
    d.set32(0x60, 0x0000_0010); // PCIe cap id 0x10, next 0
    cfg.add(0, 0, 0, d);
    cfg.add(0, 1, 0, Dev::new(0x8086, 0x1001, 0x0200_00, 0)); // no capability bit
    let mut bus = PciBus::new(cfg);
    let dev = PciDevice {
        addr: PciAddress { bus: 0, dev: 0, func: 0 },
        vendor: 0x8086,
        device: 0x1000,
        class_code: 0x02,
        subclass: 0,
        prog_if: 0,
        revision: 0,
        header_type: 0,
    };
    assert_eq!(bus.capability_list(&dev), Some(0x50));
    assert_eq!(bus.find_capability(&dev, 0x09), Some(0x50));
    assert_eq!(bus.pcie_capability(&dev), Some(0x60));
    assert_eq!(bus.msi_capability(&dev), None);
    // Capability-list bit clear: no walk.
    let no_caps = PciDevice {
        addr: PciAddress { bus: 0, dev: 1, func: 0 },
        vendor: 0x8086,
        device: 0x1001,
        class_code: 0x02,
        subclass: 0,
        prog_if: 0,
        revision: 0,
        header_type: 0,
    };
    assert_eq!(bus.capability_list(&no_caps), None);

    // A self-looping list must terminate and report no match.
    bus.write32(&dev, 0x50, 0x0000_5009); // next = self
    assert_eq!(bus.find_capability(&dev, 0x10), None);
}
