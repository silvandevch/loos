//! Two kinds of output. The *log* ([`kprintln!`](crate::kprintln), and the C half's `serial_puts`) goes to COM1 and is
//! kept for `loos log`; it is on the screen only with `loos.verbose` in the boot configuration. What a user has to see
//! ([`say`], [`kwarn!`](crate::kwarn)) goes to COM1 and the console ([`crate::console`]).
use alloc::string::String;
use core::cell::UnsafeCell;
use core::sync::atomic::{AtomicBool, Ordering};
use core::fmt;

extern "C" {
    fn time_ms() -> u32;
}

const COM1: u16 = 0x3f8;

pub fn inb(port: u16) -> u8 {
    let v: u8;
    // SAFETY: port input; the caller names a port that may be read.
    unsafe { core::arch::asm!("in al, dx", out("al") v, in("dx") port, options(nomem, nostack)) };
    v
}
pub fn outb(port: u16, v: u8) {
    // SAFETY: port output; the caller names a port that may be written.
    unsafe { core::arch::asm!("out dx, al", in("dx") port, in("al") v, options(nomem, nostack)) };
}
pub fn inl(port: u16) -> u32 {
    let v: u32;
    // SAFETY: as `inb`.
    unsafe { core::arch::asm!("in eax, dx", out("eax") v, in("dx") port, options(nomem, nostack)) };
    v
}
pub fn outl(port: u16, v: u32) {
    // SAFETY: as `outb`.
    unsafe { core::arch::asm!("out dx, eax", in("dx") port, in("eax") v, options(nomem, nostack)) };
}

/// A machine without the port reads all ones.
fn uart_present() -> bool {
    inb(COM1 + 5) != 0xff
}

/// The serial port's interrupts.
static SERIAL: crate::irq::Line = crate::irq::Line::new(1 << 4);

/// Has the serial port say when something is typed.
pub(crate) fn serial_listen() {
    if uart_present() {
        outb(COM1 + 1, 3); // received data, and "ready to send": that is so now, and shows whether interrupts arrive
        outb(COM1 + 4, 0x0b); // DTR, RTS, and the gate to the interrupt line
        SERIAL.listen();
    }
}

/// A byte typed on the serial console.
pub fn serial_read() -> Option<u8> {
    if !SERIAL.look() {
        return None;
    }
    static PROVEN: AtomicBool = AtomicBool::new(false);
    if SERIAL.works() && !PROVEN.swap(true, Ordering::Relaxed) {
        outb(COM1 + 1, 1); // from now on only for received data
    }
    if uart_present() && inb(COM1 + 5) & 1 != 0 {
        return Some(inb(COM1));
    }
    SERIAL.empty();
    None
}

/// Writes to COM1 only.
pub fn serial_write(b: u8) {
    while inb(COM1 + 5) & 0x20 == 0 {
        core::hint::spin_loop();
    }
    outb(COM1, b);
}

/// The last part of the log.
struct Kept(UnsafeCell<([u8; 64 << 10], usize)>);
// SAFETY: written on the boot CPU; another CPU's early messages can at worst garble a line.
unsafe impl Sync for Kept {}
static KEPT: Kept = Kept(UnsafeCell::new(([0; 64 << 10], 0)));

fn keep(b: u8) {
    // SAFETY: see the Sync impl.
    let (text, n) = unsafe { &mut *KEPT.0.get() };
    text[*n % text.len()] = b;
    *n += 1;
}

/// The log so far, or its last 64 KiB.
pub fn text() -> String {
    // SAFETY: as above.
    let (text, n) = unsafe { &*KEPT.0.get() };
    let (new, old) = text.split_at(n % text.len());
    let all = if *n > text.len() { [old, new].concat() } else { new.to_vec() };
    String::from_utf8_lossy(&all).into_owned()
}

fn log(b: u8) {
    serial_write(b);
    keep(b);
    if crate::console::verbose() {
        crate::console::put(b);
    }
}

/// For the user: on the serial line and the console.
pub fn say(s: &str) {
    for b in s.bytes() {
        serial_write(b);
        crate::console::put(b);
    }
}

struct Out(fn(u8));
impl fmt::Write for Out {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        s.bytes().for_each(self.0);
        Ok(())
    }
}
/// `format!` straight to the log, without allocating.
pub fn print(args: fmt::Arguments<'_>) {
    let _ = fmt::write(&mut Out(log), args);
}
/// As [`print`], and on the console whatever the boot configuration says: something is wrong.
pub fn warn(args: fmt::Arguments<'_>) {
    print(args);
    if !crate::console::verbose() {
        let _ = fmt::write(&mut Out(crate::console::put), args);
    }
}
/// Logs one formatted line.
#[macro_export]
macro_rules! kprintln {
    ($($a:tt)*) => { $crate::log::print(format_args!("{}\n", format_args!($($a)*))) };
}
/// Logs one formatted line that the user has to see.
#[macro_export]
macro_rules! kwarn {
    ($($a:tt)*) => { $crate::log::warn(format_args!("\x1b[31m{}\x1b[0m\n", format_args!($($a)*))) };
}

pub fn now_ms() -> u32 {
    // SAFETY: plain clock.
    unsafe { time_ms() }
}

// The C half of the kernel logs through these.
#[no_mangle]
pub extern "C" fn serial_putc(c: u8) {
    log(c);
}
/// # Safety
/// `s` is NUL-terminated.
#[no_mangle]
pub unsafe extern "C" fn serial_puts(mut s: *const u8) {
    // SAFETY: per contract.
    unsafe {
        while *s != 0 {
            log(*s);
            s = s.add(1);
        }
    }
}
#[no_mangle]
pub extern "C" fn serial_hex(v: u64) {
    print(format_args!("{v:#018x}"));
}
#[no_mangle]
pub extern "C" fn serial_dec(v: u64) {
    print(format_args!("{v}"));
}
