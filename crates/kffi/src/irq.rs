//! Interrupts of the old PC devices (keyboard, mouse, serial port): they say that there is something to read, and end the
//! main loop's sleep. The devices are read in the main loop as before; without interrupts it had to ask them all the time,
//! which in a virtual machine takes long: every port access is a trip to the hypervisor.
use crate::log::now_ms;
use core::sync::atomic::{AtomicBool, AtomicU32, Ordering};

extern "C" {
    /// The lines that fired since their bit was cleared (set by the stubs in usermode.S).
    static kirq_seen: AtomicU32;
    /// Lets a line of the 8259s through (user.c); 1, 4 and 12 have a stub.
    fn pic_listen(line: u32) -> i32;
}

/// How often a device whose interrupts work is asked anyway.
const CHECK_MS: u32 = 1000;

/// The interrupt lines of a device, as bits, and what is known about it. Used with the kernel lock held.
pub struct Line {
    lines: u32,
    /// Its interrupts arrive on this machine. Until that is known, and if it turns out wrong, the device is polled.
    works: AtomicBool,
    /// There may be more to read.
    more: AtomicBool,
    /// It was read because time was up, not because of an interrupt.
    unasked: AtomicBool,
    checked: AtomicU32,
}

impl Line {
    pub const fn new(lines: u32) -> Self {
        Self { lines, works: AtomicBool::new(false), more: AtomicBool::new(false), unasked: AtomicBool::new(false), checked: AtomicU32::new(0) }
    }

    /// Lets the interrupts through. The device has been told to send them, and should have a reason to send one now: until
    /// the first arrives it is polled.
    pub fn listen(&self) {
        for line in (0..16).filter(|l| self.lines >> l & 1 != 0) {
            // SAFETY: programs the interrupt controllers; the line has a stub.
            unsafe { pic_listen(line) };
        }
    }

    /// Whether an interrupt has arrived.
    pub fn works(&self) -> bool {
        self.works.load(Ordering::Relaxed)
    }

    /// Whether the device should be read now. Say [`Self::empty`] when it has nothing left.
    pub fn look(&self) -> bool {
        // SAFETY: a static of the kernel image.
        let fired = unsafe { &kirq_seen }.fetch_and(!self.lines, Ordering::AcqRel) & self.lines != 0;
        if fired {
            self.works.store(true, Ordering::Relaxed);
            self.unasked.store(false, Ordering::Relaxed);
            self.more.store(true, Ordering::Relaxed);
        } else if self.more.load(Ordering::Relaxed) {
            if self.unasked.swap(false, Ordering::Relaxed) {
                self.works.store(false, Ordering::Relaxed); // there was something, and no interrupt said so
            }
        } else if self.works.load(Ordering::Relaxed) {
            let now = now_ms();
            if now.wrapping_sub(self.checked.load(Ordering::Relaxed)) < CHECK_MS {
                return false;
            }
            self.checked.store(now, Ordering::Relaxed);
            self.unasked.store(true, Ordering::Relaxed);
            self.more.store(true, Ordering::Relaxed);
        }
        true
    }

    pub fn empty(&self) {
        self.more.store(false, Ordering::Relaxed);
        self.unasked.store(false, Ordering::Relaxed);
    }
}

/// Whether an interrupt waits for the main loop. Needs no lock.
pub fn waiting() -> bool {
    // SAFETY: a static of the kernel image.
    unsafe { &kirq_seen }.load(Ordering::Acquire) != 0
}
