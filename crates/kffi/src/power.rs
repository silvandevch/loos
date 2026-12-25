//! Restart and power-off.
use crate::log::{inb, outb};
use crate::{kprintln, tree};

extern "C" {
    fn acpi_poweroff() -> i32;
}

/// Restarts the machine; files are written first.
pub fn restart() -> ! {
    tree::save();
    crate::log::serial_direct();
    kprintln!("power: restarting");
    for _ in 0..100_000 {
        if inb(0x64) & 2 == 0 {
            break;
        }
    }
    outb(0x64, 0xfe); // the keyboard controller's reset line
    crate::delay_ms(50);
    // Fallback: an exception with an empty IDT resets the CPU.
    // SAFETY: nothing runs after this.
    unsafe { core::arch::asm!("lidt [{}]", "int3", "2: hlt", "jmp 2b", in(reg) &[0u8; 10], options(noreturn)) }
}

/// Turns the machine off; files are written first. Returns if the firmware did not do it.
pub fn off() {
    tree::save();
    crate::log::serial_direct();
    kprintln!("power: shutting down");
    // SAFETY: the ACPI S5 sequence.
    unsafe { acpi_poweroff() };
    kprintln!("power: ACPI shutdown failed, still running");
}
