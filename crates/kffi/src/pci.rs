//! PCI functions, for matching drivers to devices. Enumeration and configuration space are the kernel's
//! (`src/kernel/boot/pci.c`); what drives a device is a module.
use alloc::vec::Vec;

/// `struct pci_dev` (kernel.h).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PciDev {
    pub bus: u8,
    pub dev: u8,
    pub func: u8,
    pub vendor: u16,
    pub device: u16,
    pub class: u8,
    pub subclass: u8,
    pub prog_if: u8,
}

extern "C" {
    fn pci_scan(out: *mut PciDev, max: i32) -> i32;
    fn pci_read32(d: *const PciDev, off: u8) -> u32;
    fn pci_write32(d: *const PciDev, off: u8, v: u32);
    fn pci_bar(d: *const PciDev, index: i32, size: *mut u64) -> u64;
    fn pci_enable(d: *const PciDev);
    fn vm_map_mmio(phys: u64, len: u64) -> i32;
}

/// Maps memory of a device where it is. False if there is no room for the tables.
pub fn map_memory(phys: u64, len: u64) -> bool {
    // SAFETY: maps device memory; RAM mappings are left alone.
    unsafe { vm_map_mmio(phys, len) == 0 }
}

/// Every function on the buses.
pub fn scan() -> Vec<PciDev> {
    let mut v = alloc::vec![PciDev::default(); 128];
    // SAFETY: room for 128 entries.
    let n = unsafe { pci_scan(v.as_mut_ptr(), 128) };
    v.truncate(n.max(0) as usize);
    v
}

impl PciDev {
    pub fn read32(&self, off: u8) -> u32 {
        // SAFETY: configuration reads have no memory effects.
        unsafe { pci_read32(self, off) }
    }
    /// Base and size of a memory BAR.
    pub fn bar(&self, index: i32) -> Option<(u64, u64)> {
        let mut size = 0;
        // SAFETY: `size` is writable.
        let base = unsafe { pci_bar(self, index, &mut size) };
        (base != 0 && size != 0).then_some((base, size))
    }
    /// Maps a memory BAR (at least `min` bytes) and returns its registers and size.
    pub fn map(&self, index: i32, min: u64) -> Option<(*mut u8, u64)> {
        let (base, size) = self.bar(index)?;
        // SAFETY: maps device memory where it already is; RAM mappings are left alone.
        (unsafe { vm_map_mmio(base, size.max(min)) } == 0).then_some((base as *mut u8, size))
    }
    /// Lets the device answer on its BARs and reach memory.
    pub fn enable(&self) {
        // SAFETY: a found function.
        unsafe { pci_enable(self) }
    }
    /// Stops the device from reaching memory: after this its DMA buffers can be freed.
    pub fn quiesce(&self) {
        let cmd = self.read32(4);
        // SAFETY: clears bus mastering and masks the legacy interrupt; the upper half is write-1-to-clear status.
        unsafe { pci_write32(self, 4, cmd & 0xffff & !4 | 0x400) };
    }
    /// The window of shared memory number `which` of a virtio device: physical address and size. Not mapped.
    pub fn virtio_memory(&self, which: u8) -> Option<(u64, u64)> {
        let mut p = self.read32(0x34) as u8;
        for _ in 0..32 {
            if p == 0 {
                break;
            }
            let (h, b) = (self.read32(p), self.read32(p + 4));
            // cfg_type 8: offset and length are 64 bits wide, their upper halves behind the lower ones.
            if h as u8 == 9 && h >> 24 == 8 && (b >> 8) as u8 == which {
                let wide = |at: u8| u64::from(self.read32(p + at)) | u64::from(self.read32(p + at + 8)) << 32;
                let (offset, len) = (wide(8), wide(12));
                let (base, size) = self.bar((b & 0xff) as i32)?;
                return (len > 0 && offset + len <= size).then_some((base + offset, len));
            }
            p = (h >> 8) as u8;
        }
        None
    }
    /// Offsets of a modern virtio device's register blocks inside one BAR:
    /// `(bar, common, notify, notify multiplier, device)`; `device` is 0 without that block.
    pub fn virtio_caps(&self) -> Option<(i32, u32, u32, u32, u32)> {
        let (mut p, mut common, mut notify, mut device) = (self.read32(0x34) as u8, None, None, 0);
        for _ in 0..32 {
            if p == 0 {
                break;
            }
            let h = self.read32(p);
            let (id, len, ty) = (h as u8, (h >> 16) as u8, h >> 24);
            if id == 9 && len >= 16 {
                let (bar, off) = ((self.read32(p + 4) & 0xff) as i32, self.read32(p + 8));
                match ty {
                    1 => common = Some((bar, off)),
                    2 => notify = Some((off, if len >= 20 { self.read32(p + 16) } else { 0 })),
                    4 => device = off,
                    _ => {}
                }
            }
            p = (h >> 8) as u8;
        }
        let ((bar, common), (notify, mult)) = (common?, notify?);
        Some((bar, common, notify, mult, device))
    }
}
