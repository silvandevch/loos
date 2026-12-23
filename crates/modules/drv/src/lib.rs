//! What driver modules share: a claimed PCI function with its registers mapped and memory for DMA, and a place for a
//! module's one instance. Drivers themselves are the safe code of `loos-drivers`.
#![no_std]

use core::cell::UnsafeCell;
use kernel::pci::{self, PciDev};
use loos_drivers::hw::{DmaArena, Mmio};

extern "C" {
    fn kalloc(size: u64, align: u64) -> *mut u8;
    fn kfree(p: *mut u8);
}

/// Registers of a mapped BAR.
pub struct Regs(*mut u8);
impl Regs {
    /// `base` is what [`PciDev::map`] returned.
    pub fn new(base: *mut u8) -> Self {
        Regs(base)
    }
}

macro_rules! access {
    ($($read:ident $write:ident $t:ty),*) => {$(
        #[inline]
        fn $read(&mut self, off: usize) -> $t {
            // SAFETY: `off` stays inside the BAR that was mapped; device registers need volatile access.
            unsafe { self.0.add(off).cast::<$t>().read_volatile() }
        }
        #[inline]
        fn $write(&mut self, off: usize, v: $t) {
            // SAFETY: as above.
            unsafe { self.0.add(off).cast::<$t>().write_volatile(v) }
        }
    )*};
}
impl Mmio for Regs {
    access!(read32 write32 u32, read16 write16 u16, read8 write8 u8);
}

/// Zeroed, physically contiguous memory below 4 GiB, given back when dropped. The driver value that owns it must be
/// dropped only after [`Device::release`] has stopped the device.
pub struct Dma {
    base: *mut u8,
    len: usize,
}
impl Dma {
    pub fn new(len: usize) -> Option<Self> {
        // SAFETY: allocation, then a write inside it.
        unsafe {
            let base = kalloc(len as u64, 4096);
            if base.is_null() {
                return None;
            }
            base.write_bytes(0, len);
            Some(Dma { base, len })
        }
    }
}
impl Drop for Dma {
    fn drop(&mut self) {
        // SAFETY: from `kalloc`, freed once.
        unsafe { kfree(self.base) }
    }
}
impl DmaArena for Dma {
    fn len(&self) -> usize {
        self.len
    }
    fn phys(&self, off: usize) -> u64 {
        self.base as u64 + off as u64 // kernel memory is identity mapped
    }
    fn read(&self, off: usize, buf: &mut [u8]) {
        assert!(off + buf.len() <= self.len);
        // SAFETY: bounds checked; the arena is live kernel memory the device also accesses.
        unsafe { core::ptr::copy_nonoverlapping(self.base.add(off), buf.as_mut_ptr(), buf.len()) }
    }
    fn write(&mut self, off: usize, data: &[u8]) {
        assert!(off + data.len() <= self.len);
        // SAFETY: as above.
        unsafe { core::ptr::copy_nonoverlapping(data.as_ptr(), self.base.add(off), data.len()) }
    }
    fn barrier(&self) {
        core::sync::atomic::fence(core::sync::atomic::Ordering::SeqCst);
    }
}

/// A PCI function this module drives. Dropping it stops the device's DMA, so keep it in front of (dropped before) the
/// driver value that owns the DMA memory.
pub struct Device(pub PciDev);
impl Drop for Device {
    fn drop(&mut self) {
        self.0.quiesce();
    }
}

impl Device {
    /// Maps BAR `bar` (at least `min` bytes of it) and lets the device work with `dma` bytes of memory.
    pub fn claim(dev: PciDev, bar: i32, min: u64, dma: usize) -> Result<(Self, Regs, Dma), &'static str> {
        let (regs, _) = dev.map(bar, min).ok_or("its registers cannot be mapped")?;
        let dma = Dma::new(dma).ok_or("there is no memory for it")?;
        dev.enable();
        Ok((Device(dev), Regs(regs), dma))
    }
}

/// The functions with this class, subclass and programming interface.
pub fn by_class(class: u8, subclass: u8, prog_if: u8) -> impl Iterator<Item = PciDev> {
    pci::scan().into_iter().filter(move |d| (d.class, d.subclass, d.prog_if) == (class, subclass, prog_if))
}
/// The functions with one of these vendor and device numbers.
pub fn by_id(ids: &'static [(u16, u16)]) -> impl Iterator<Item = PciDev> {
    pci::scan().into_iter().filter(move |d| ids.contains(&(d.vendor, d.device)))
}

/// A module's state. Modules run on the boot CPU's main loop only.
pub struct Global<T>(UnsafeCell<T>);
// SAFETY: see above.
unsafe impl<T> Sync for Global<T> {}
impl<T> Global<T> {
    pub const fn new(v: T) -> Self {
        Global(UnsafeCell::new(v))
    }
    /// References must not be kept across calls that may come back to the module.
    #[allow(clippy::mut_from_ref)]
    pub fn get(&self) -> &mut T {
        // SAFETY: see above.
        unsafe { &mut *self.0.get() }
    }
}
