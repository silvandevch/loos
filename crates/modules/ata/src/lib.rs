//! Legacy IDE disks through the classic I/O ports (PIO, polled): the four drives of the two standard channels.
#![no_std]
extern crate alloc;

use alloc::boxed::Box;
use alloc::string::String;
use alloc::vec::Vec;
use core::cell::UnsafeCell;
use kernel::block;
use kernel::log::{inb, now_ms, outb};

const ERR: u8 = 0x01;
const DRQ: u8 = 0x08;
const DF: u8 = 0x20;
const BSY: u8 = 0x80;
/// Sectors per command.
const MOST: usize = 128;

fn read_words(port: u16, buf: &mut [u8]) {
    // SAFETY: fills `buf`, whose length is even, from the data port.
    unsafe { core::arch::asm!("rep insw", in("dx") port, inout("rdi") buf.as_mut_ptr() => _, inout("rcx") buf.len() / 2 => _, options(nostack)) }
}
fn write_words(port: u16, buf: &[u8]) {
    // SAFETY: reads `buf`, whose length is even.
    unsafe { core::arch::asm!("rep outsw", in("dx") port, inout("rsi") buf.as_ptr() => _, inout("rcx") buf.len() / 2 => _, options(nostack, readonly)) }
}

struct Drive {
    io: u16,
    ctl: u16,
    slave: u8,
    lba48: bool,
    sectors: u64,
}

impl Drive {
    fn delay(&self) {
        for _ in 0..4 {
            inb(self.ctl);
        }
    }
    /// Waits for BSY to clear and returns the status.
    fn ready(&self, ms: u32) -> Option<u8> {
        let start = now_ms();
        loop {
            let s = inb(self.io + 7);
            if s & BSY == 0 {
                return Some(s);
            }
            if now_ms().wrapping_sub(start) > ms {
                return None;
            }
        }
    }
    /// Waits until the drive wants a sector moved.
    fn data(&self, ms: u32) -> Option<()> {
        self.delay();
        let start = now_ms();
        loop {
            let s = inb(self.io + 7);
            if s & (ERR | DF) != 0 || now_ms().wrapping_sub(start) > ms {
                return None;
            }
            if s & (BSY | DRQ) == DRQ {
                return Some(());
            }
        }
    }
    fn select(&self, extra: u8) {
        outb(self.io + 6, 0xa0 | extra | self.slave << 4);
        self.delay();
    }

    /// IDENTIFY: fills in the size and returns the model. None when there is no plain ATA disk.
    fn identify(&mut self) -> Option<String> {
        outb(self.ctl, 0);
        self.select(0);
        (2..=5).for_each(|r| outb(self.io + r, 0));
        outb(self.io + 7, 0xec);
        if matches!(inb(self.io + 7), 0 | 0xff) {
            return None; // nothing there, or a floating bus
        }
        self.ready(1000)?;
        if inb(self.io + 4) != 0 || inb(self.io + 5) != 0 {
            return None; // ATAPI or SATA signature
        }
        self.data(1000)?;
        let mut b = [0; 512];
        read_words(self.io, &mut b);
        let word = |i: usize| u64::from(u16::from_le_bytes([b[2 * i], b[2 * i + 1]]));
        self.lba48 = word(83) & 1 << 10 != 0;
        self.sectors = if self.lba48 { word(103) << 48 | word(102) << 32 | word(101) << 16 | word(100) } else { word(61) << 16 | word(60) };
        let model: Vec<u8> = b[54..94].chunks_exact(2).flat_map(|w| [w[1], w[0]]).filter(|&c| c != 0).collect();
        (self.sectors != 0).then(|| String::from_utf8_lossy(&model).trim().into())
    }

    fn command(&self, lba: u64, n: usize, write: bool) {
        let b = lba.to_le_bytes();
        if self.lba48 {
            self.select(0x40);
            for (r, v) in [(2, (n >> 8) as u8), (3, b[3]), (4, b[4]), (5, b[5])] {
                outb(self.io + r, v);
            }
        } else {
            self.select(0x40 | b[3] & 15);
        }
        for (r, v) in [(2, n as u8), (3, b[0]), (4, b[1]), (5, b[2])] {
            outb(self.io + r, v);
        }
        outb(self.io + 7, match (self.lba48, write) {
            (true, true) => 0x34,
            (true, false) => 0x24,
            (false, true) => 0x30,
            (false, false) => 0x20,
        });
    }

    fn fits(&self, lba: u64, len: usize) -> Option<()> {
        lba.checked_add(len as u64 / 512).filter(|e| *e <= self.sectors).map(drop)
    }
    fn read(&self, lba: u64, buf: &mut [u8]) -> Option<()> {
        self.fits(lba, buf.len())?;
        for (i, part) in buf.chunks_mut(MOST * 512).enumerate() {
            self.ready(1000)?;
            self.command(lba + (i * MOST) as u64, part.len() / 512, false);
            for s in part.chunks_mut(512) {
                self.data(30_000)?;
                read_words(self.io, s);
            }
        }
        Some(())
    }
    fn write(&self, lba: u64, data: &[u8]) -> Option<()> {
        self.fits(lba, data.len())?;
        for (i, part) in data.chunks(MOST * 512).enumerate() {
            self.ready(30_000)?;
            self.command(lba + (i * MOST) as u64, part.len() / 512, true);
            for s in part.chunks(512) {
                self.data(30_000)?;
                write_words(self.io, s);
            }
            self.ready(30_000)?;
        }
        Some(())
    }
    /// Empties the drive's write cache onto the medium.
    fn flush(&self) -> Option<()> {
        self.ready(30_000)?;
        outb(self.io + 7, if self.lba48 { 0xea } else { 0xe7 });
        self.ready(30_000).map(drop)
    }
}

impl block::Driver for Drive {
    fn read(&mut self, lba: u64, buf: &mut [u8]) -> bool {
        Drive::read(self, lba, buf).is_some()
    }
    fn write(&mut self, lba: u64, data: &[u8]) -> bool {
        Drive::write(self, lba, data).is_some()
    }
    fn flush(&mut self) -> bool {
        Drive::flush(self).is_some()
    }
}

struct Registered(UnsafeCell<Vec<i32>>);
// SAFETY: modules run on the boot CPU's main loop only.
unsafe impl Sync for Registered {}
static REGISTERED: Registered = Registered(UnsafeCell::new(Vec::new()));

fn init() -> Result<(), String> {
    for (io, ctl) in [(0x1f0, 0x3f6), (0x170, 0x376)] {
        for slave in 0..2 {
            let mut d = Drive { io, ctl, slave, lba48: false, sectors: 0 };
            if let Some(model) = d.identify() {
                // SAFETY: see the Sync impl.
                unsafe { &mut *REGISTERED.0.get() }.extend(block::register("ide", &model, d.sectors, true, Box::new(d)));
            }
        }
    }
    Ok(())
}

fn exit() -> Result<(), String> {
    // SAFETY: see the Sync impl.
    block::unregister_all(unsafe { &mut *REGISTERED.0.get() })
}

kernel::module!(init, exit);
