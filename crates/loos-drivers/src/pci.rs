//! PCI / PCIe configuration space, enumeration and resource management.
//!
//! Everything hardware-specific is behind [`PciConfig`], so the scan, BAR
//! sizing, capability walk and command-register handling are safe, reusable
//! code tested against an in-memory configuration space. [`LegacyPci`] is the
//! x86 CF8/CFC mechanism #1 backend; a PCIe ECAM backend can implement the same
//! trait without changing any caller.

use crate::hw::PortIo32;
use alloc::vec::Vec;

/// PCI configuration address (bus/device/function).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct PciAddress {
    /// PCI bus number.
    pub bus: u8,
    /// PCI device number (0..=31).
    pub dev: u8,
    /// PCI function number (0..=7).
    pub func: u8,
}

impl PciAddress {
    /// Builds an address, returning `None` when device or function is out of range.
    pub const fn new(bus: u8, dev: u8, func: u8) -> Option<Self> {
        if dev >= 32 || func >= 8 {
            None
        } else {
            Some(Self { bus, dev, func })
        }
    }
}

/// One 32-bit config-space access backend.
pub trait PciConfig {
    /// Reads the dword at `off & !3`.
    fn read32(&mut self, bus: u8, dev: u8, func: u8, off: u8) -> u32;
    /// Writes the dword at `off & !3`.
    fn write32(&mut self, bus: u8, dev: u8, func: u8, off: u8, val: u32);
}

/// x86 legacy PCI configuration mechanism #1 (ports 0xCF8 / 0xCFC).
pub struct LegacyPci<P: PortIo32> {
    io: P,
}

impl<P: PortIo32> LegacyPci<P> {
    /// Wraps a dword port-I/O provider.
    pub fn new(io: P) -> Self {
        LegacyPci { io }
    }

    /// Borrows the underlying port-I/O provider (tests/diagnostics).
    pub fn io(&mut self) -> &mut P {
        &mut self.io
    }

    /// Returns the underlying port-I/O provider.
    pub fn into_inner(self) -> P {
        self.io
    }

    fn address(bus: u8, dev: u8, func: u8, off: u8) -> u32 {
        0x8000_0000
            | (u32::from(bus) << 16)
            | (u32::from(dev) << 11)
            | (u32::from(func) << 8)
            | u32::from(off & 0xfc)
    }
}

impl<P: PortIo32> PciConfig for LegacyPci<P> {
    fn read32(&mut self, bus: u8, dev: u8, func: u8, off: u8) -> u32 {
        self.io.outl(0xcf8, Self::address(bus, dev, func, off));
        self.io.inl(0xcfc)
    }

    fn write32(&mut self, bus: u8, dev: u8, func: u8, off: u8, val: u32) {
        self.io.outl(0xcf8, Self::address(bus, dev, func, off));
        self.io.outl(0xcfc, val);
    }
}

/// A function found during enumeration.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PciDevice {
    /// Bus/device/function address.
    pub addr: PciAddress,
    /// Vendor ID (`0xFFFF` means no device).
    pub vendor: u16,
    /// Device ID.
    pub device: u16,
    /// Base class byte.
    pub class_code: u8,
    /// Sub-class byte.
    pub subclass: u8,
    /// Programming interface byte.
    pub prog_if: u8,
    /// Revision ID.
    pub revision: u8,
    /// Header type (bit 7 = multifunction, low 7 bits = layout).
    pub header_type: u8,
}

impl PciDevice {
    /// True when this function lives on a multifunction device.
    pub const fn is_multifunction(&self) -> bool {
        self.header_type & 0x80 != 0
    }

    /// True for a PCI-to-PCI bridge header (layout type 1).
    pub const fn is_bridge(&self) -> bool {
        self.header_type & 0x7f == 1
    }

    /// Packed `base << 16 | sub << 8 | prog-if` class word.
    pub const fn class_code24(&self) -> u32 {
        (self.class_code as u32) << 16
            | (self.subclass as u32) << 8
            | self.prog_if as u32
    }
}

/// Command-register bits used by [`PciBus`].
pub mod command {
    /// Enable I/O port decoding.
    pub const IO: u16 = 1 << 0;
    /// Enable memory decoding.
    pub const MEMORY: u16 = 1 << 1;
    /// Allow the device to become a bus master.
    pub const BUS_MASTER: u16 = 1 << 2;
    /// Assert SERR# on errors.
    pub const SERR: u16 = 1 << 8;
    /// Parity error response.
    pub const PARITY: u16 = 1 << 6;
    /// Interrupt disable.
    pub const INT_DISABLE: u16 = 1 << 10;
}

/// Width/addressing kind of a Base Address Register.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BarKind {
    /// Memory-mapped BAR.
    Memory,
    /// Port-mapped I/O BAR.
    Io,
}

/// A sized Base Address Register.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PciBar {
    /// Memory or I/O space.
    pub kind: BarKind,
    /// Base address (already stripped of type/flag bits).
    pub address: u64,
    /// Decoded window size in bytes (0 when unimplemented).
    pub size: u64,
    /// True for a 64-bit memory BAR.
    pub is_64bit: bool,
    /// Prefetchable memory BAR flag.
    pub prefetchable: bool,
}

/// Invalid or unsupported PCI configuration operation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PciError {
    /// Offset/index is outside the architectural range.
    Invalid,
    /// BAR uses a reserved encoding or is not a normal memory/I/O BAR.
    UnsupportedBar,
}

/// Safe PCI/PCIe configuration bus over any [`PciConfig`] backend.
pub struct PciBus<C: PciConfig> {
    cfg: C,
}

impl<C: PciConfig> PciBus<C> {
    /// Wraps a configuration-space backend.
    pub fn new(cfg: C) -> Self {
        PciBus { cfg }
    }

    /// Returns the backend.
    pub fn into_inner(self) -> C {
        self.cfg
    }

    /// Reads a dword at `off` (aligned down to 4 bytes).
    pub fn read32(&mut self, dev: &PciDevice, off: u8) -> u32 {
        self.cfg.read32(dev.addr.bus, dev.addr.dev, dev.addr.func, off)
    }

    /// Writes a dword at `off` (aligned down to 4 bytes).
    pub fn write32(&mut self, dev: &PciDevice, off: u8, val: u32) {
        self.cfg.write32(dev.addr.bus, dev.addr.dev, dev.addr.func, off, val);
    }

    /// Reads a 16-bit register.
    pub fn read16(&mut self, dev: &PciDevice, off: u8) -> u16 {
        let v = self.read32(dev, off & 0xfc);
        (v >> ((off & 2) * 8)) as u16
    }

    /// Reads an 8-bit register.
    pub fn read8(&mut self, dev: &PciDevice, off: u8) -> u8 {
        let v = self.read32(dev, off & 0xfc);
        (v >> ((off & 3) * 8)) as u8
    }

    /// Current command register.
    pub fn command(&mut self, dev: &PciDevice) -> u16 {
        self.read16(dev, 0x04)
    }

    /// Current status register.
    pub fn status(&mut self, dev: &PciDevice) -> u16 {
        self.read16(dev, 0x06)
    }

    /// Writes the command register while leaving status untouched (the
    /// upper half is written as zero; W1C status bits are not cleared).
    pub fn write_command(&mut self, dev: &PciDevice, cmd: u16) {
        self.write32(dev, 0x04, u32::from(cmd));
    }

    /// Sets the given command bits.
    pub fn enable(&mut self, dev: &PciDevice, bits: u16) {
        let cmd = self.command(dev);
        self.write_command(dev, cmd | bits);
    }

    /// Clears the given command bits.
    pub fn disable(&mut self, dev: &PciDevice, bits: u16) {
        let cmd = self.command(dev);
        self.write_command(dev, cmd & !bits);
    }

    /// Subsystem vendor/device IDs from config offset 0x2C.
    pub fn subsystem(&mut self, dev: &PciDevice) -> (u16, u16) {
        let v = self.read32(dev, 0x2c);
        ((v >> 16) as u16, v as u16)
    }

    /// Scans every bus/device/function, stopping after `limit` functions.
    /// Function 0 is checked first and functions 1..7 only when the
    /// multifunction header bit is set.
    pub fn scan(&mut self, limit: usize) -> Vec<PciDevice> {
        let mut out = Vec::new();
        if limit == 0 {
            return out;
        }
        for bus in 0..=u8::MAX {
            for dev in 0..32u8 {
                let id = self.cfg.read32(bus, dev, 0, 0);
                if id & 0xffff == 0xffff || id == 0 {
                    continue;
                }
                let hdr = self.cfg.read32(bus, dev, 0, 0x0c);
                let funcs = if (hdr >> 16) & 0x80 != 0 { 8 } else { 1 };
                for func in 0..funcs {
                    let id = if func == 0 { id } else { self.cfg.read32(bus, dev, func, 0) };
                    if id & 0xffff == 0xffff || id == 0 {
                        continue;
                    }
                    if out.len() >= limit {
                        return out;
                    }
                    let cls = self.cfg.read32(bus, dev, func, 0x08);
                    out.push(PciDevice {
                        addr: PciAddress { bus, dev, func },
                        vendor: (id & 0xffff) as u16,
                        device: (id >> 16) as u16,
                        class_code: (cls >> 24) as u8,
                        subclass: (cls >> 16) as u8,
                        prog_if: (cls >> 8) as u8,
                        revision: cls as u8,
                        header_type: ((self.cfg.read32(bus, dev, func, 0x0c) >> 16) & 0xff) as u8,
                    });
                }
            }
        }
        out
    }

    /// Sizes and decodes BAR `index` (0..=5). Returns `Ok(None)` for an
    /// unimplemented/empty BAR. I/O and 32/64-bit memory BARs are supported;
    /// ROM/expansion-ROM and reserved encodings are rejected.
    pub fn bar(&mut self, dev: &PciDevice, index: u8) -> Result<Option<PciBar>, PciError> {
        if index >= 6 {
            return Err(PciError::Invalid);
        }
        let off = 0x10u8 + 4 * index;
        let lo = self.read32(dev, off);
        if lo == 0 || lo == 0xffff_ffff {
            return Ok(None);
        }
        if lo & 1 != 0 {
            return self.size_io_bar(dev, off, lo).map(Some);
        }
        let ty = (lo >> 1) & 3;
        let is_64bit = match ty {
            0 => false,
            2 => true,
            _ => return Err(PciError::UnsupportedBar),
        };
        if is_64bit && index == 5 {
            return Err(PciError::UnsupportedBar);
        }
        let hi = if is_64bit { self.read32(dev, off + 4) } else { 0 };
        let original_cmd = self.command(dev);
        self.write_command(dev, original_cmd & !(command::IO | command::MEMORY));
        self.write32(dev, off, 0xffff_ffff);
        if is_64bit {
            self.write32(dev, off + 4, 0xffff_ffff);
        }
        let m_lo = self.read32(dev, off);
        let m_hi = if is_64bit { self.read32(dev, off + 4) } else { 0 };
        self.write32(dev, off, lo);
        if is_64bit {
            self.write32(dev, off + 4, hi);
        }
        self.write_command(dev, original_cmd);
        let size = if is_64bit {
            let mask = ((u64::from(m_hi) << 32) | u64::from(m_lo)) & !0xf;
            (!mask).wrapping_add(1)
        } else {
            let mask = u64::from(m_lo & !0xf);
            (!mask).wrapping_add(1) & 0xffff_ffff
        };
        if size == 0 {
            return Ok(None);
        }
        let address = if is_64bit {
            ((u64::from(hi)) << 32) | u64::from(lo & !0xf)
        } else {
            u64::from(lo & !0xf)
        };
        Ok(Some(PciBar {
            kind: BarKind::Memory,
            address,
            size,
            is_64bit,
            prefetchable: lo & 8 != 0,
        }))
    }

    fn size_io_bar(&mut self, dev: &PciDevice, off: u8, lo: u32) -> Result<PciBar, PciError> {
        let original_cmd = self.command(dev);
        self.write_command(dev, original_cmd & !(command::IO | command::MEMORY));
        self.write32(dev, off, 0xffff_ffff);
        let m = self.read32(dev, off);
        self.write32(dev, off, lo);
        self.write_command(dev, original_cmd);
        let mask = u64::from(m & !3);
        let size = (!mask).wrapping_add(1) & 0xffff_ffff;
        if size == 0 {
            return Err(PciError::UnsupportedBar);
        }
        Ok(PciBar {
            kind: BarKind::Io,
            address: u64::from(lo & !3),
            size,
            is_64bit: false,
            prefetchable: false,
        })
    }

    /// First offset in the capability list (status bit 4 required).
    pub fn capability_list(&mut self, dev: &PciDevice) -> Option<u8> {
        if self.status(dev) & (1 << 4) == 0 {
            return None;
        }
        let p = self.read8(dev, 0x34) & !3;
        (p >= 0x40).then_some(p)
    }

    /// Walks the capability list (bounded against loops) looking for `cap_id`.
    pub fn find_capability(&mut self, dev: &PciDevice, cap_id: u8) -> Option<u8> {
        let mut p = self.capability_list(dev)?;
        for _ in 0..48 {
            if p < 0x40 || p > 0xfc || p & 3 != 0 {
                return None;
            }
            let v = self.read32(dev, p);
            if v as u8 == cap_id {
                return Some(p);
            }
            let next = ((v >> 8) & 0xff) as u8 & !3;
            if next == 0 || next == p {
                return None;
            }
            p = next;
        }
        None
    }

    /// PCIe capability offset (ID 0x10), if present.
    pub fn pcie_capability(&mut self, dev: &PciDevice) -> Option<u8> {
        self.find_capability(dev, 0x10)
    }

    /// MSI capability offset (ID 0x05), if present.
    pub fn msi_capability(&mut self, dev: &PciDevice) -> Option<u8> {
        self.find_capability(dev, 0x05)
    }

    /// MSI-X capability offset (ID 0x11), if present.
    pub fn msix_capability(&mut self, dev: &PciDevice) -> Option<u8> {
        self.find_capability(dev, 0x11)
    }
}
