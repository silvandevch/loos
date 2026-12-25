//! Two kinds of output. The *log* ([`kprintln!`](crate::kprintln), and the C half's `serial_puts`) goes to COM1 and is
//! kept for `loos log`; it is on the screen only with `loos.verbose` in the boot configuration. What a user has to see
//! ([`say`], [`kwarn!`](crate::kwarn)) goes to COM1 and the console ([`crate::console`]).
use alloc::string::String;
use core::cell::UnsafeCell;
use core::sync::atomic::{AtomicBool, AtomicU8, AtomicUsize, Ordering};
use crate::thread::{self, Class};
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

/// How many bytes the port takes at once: 16 with a FIFO, or 0 before it was asked.
static AT_ONCE: AtomicU8 = AtomicU8::new(0);
fn at_once() -> usize {
    if AT_ONCE.load(Ordering::Relaxed) == 0 {
        while uart_present() && inb(COM1 + 5) & 0x40 == 0 {
            core::hint::spin_loop(); // turning the FIFO on drops what is not sent yet
        }
        outb(COM1 + 2, 1);
        AT_ONCE.store(if inb(COM1 + 2) & 0xc0 == 0xc0 { 16 } else { 1 }, Ordering::Relaxed);
    }
    AT_ONCE.load(Ordering::Relaxed).into()
}

/// Text on its way to COM1. Every access to the port takes long in a virtual machine (up to a millisecond on a busy one),
/// and on real hardware every byte does. Whoever logs has the kernel lock, and sound, input and programs wait for that: so a
/// thread sends the text, without the lock.
struct Queue {
    text: [AtomicU8; 64 << 10],
    /// Bytes put in, and taken out by whoever sends them.
    put: AtomicUsize,
    taken: AtomicUsize,
    /// The thread runs. Before that, and when the machine is about to stop, text is sent at once.
    works: AtomicBool,
}
static QUEUE: Queue = Queue { text: [const { AtomicU8::new(0) }; 64 << 10], put: AtomicUsize::new(0), taken: AtomicUsize::new(0), works: AtomicBool::new(false) };

impl Queue {
    /// Sends up to `most` bytes; whether there was that much. Needs no lock.
    fn send(&self, most: usize) -> bool {
        let mut left = most;
        while left > 0 {
            let (at, put) = (self.taken.load(Ordering::Acquire), self.put.load(Ordering::Acquire));
            let n = put.wrapping_sub(at).min(at_once()).min(left);
            if n == 0 {
                return false;
            }
            let mut part = [0u8; 16];
            for (i, b) in part[..n].iter_mut().enumerate() {
                *b = self.text[(at.wrapping_add(i)) % self.text.len()].load(Ordering::Relaxed);
            }
            if self.taken.compare_exchange(at, at.wrapping_add(n), Ordering::AcqRel, Ordering::Relaxed).is_err() {
                continue; // somebody else sends this
            }
            while inb(COM1 + 5) & 0x20 == 0 {
                core::hint::spin_loop();
            }
            // SAFETY: port output of `part`; the port has room for that much.
            unsafe { core::arch::asm!("rep outsb", in("dx") COM1, inout("rsi") part.as_ptr() => _, inout("rcx") n => _, options(nostack, readonly, preserves_flags)) };
            left -= n;
        }
        true
    }
}

/// Writes to COM1 only.
fn send(text: &[u8]) {
    for part in text.chunks(QUEUE.text.len() / 2) {
        let put = QUEUE.put.load(Ordering::Relaxed);
        if put.wrapping_sub(QUEUE.taken.load(Ordering::Acquire)) + part.len() > QUEUE.text.len() {
            QUEUE.send(usize::MAX); // the port cannot keep up: whoever logs that much waits
        }
        for (i, b) in part.iter().enumerate() {
            QUEUE.text[put.wrapping_add(i) % QUEUE.text.len()].store(*b, Ordering::Relaxed);
        }
        QUEUE.put.store(put.wrapping_add(part.len()), Ordering::Release);
    }
    if !QUEUE.works.load(Ordering::Relaxed) {
        QUEUE.send(usize::MAX);
    }
}

/// From now on a thread sends what is logged.
pub(crate) fn start() {
    QUEUE.works.store(true, Ordering::Relaxed);
    drop(thread::spawn("log", Class::Normal, || loop {
        while thread::outside(|| QUEUE.send(256)) {
            thread::pause();
        }
        thread::sleep_us(20_000);
    }));
}
/// The machine is about to stop: sends what is left, and from now on everything at once.
#[no_mangle]
pub extern "C" fn serial_direct() {
    QUEUE.works.store(false, Ordering::Relaxed);
    QUEUE.send(usize::MAX);
}

/// The last part of the log.
struct Kept(UnsafeCell<([u8; 64 << 10], usize)>);
// SAFETY: written on the boot CPU; another CPU's early messages can at worst garble a line.
unsafe impl Sync for Kept {}
static KEPT: Kept = Kept(UnsafeCell::new(([0; 64 << 10], 0)));

fn keep(new: &[u8]) {
    // SAFETY: see the Sync impl.
    let (text, n) = unsafe { &mut *KEPT.0.get() };
    for b in new {
        text[*n % text.len()] = *b;
        *n += 1;
    }
}

/// The log so far, or its last 64 KiB.
pub fn text() -> String {
    // SAFETY: as above.
    let (text, n) = unsafe { &*KEPT.0.get() };
    let (new, old) = text.split_at(n % text.len());
    let all = if *n > text.len() { [old, new].concat() } else { new.to_vec() };
    String::from_utf8_lossy(&all).into_owned()
}

/// Adds `text` to the log.
pub fn write(text: &[u8]) {
    send(text);
    keep(text);
    if crate::console::verbose() {
        text.iter().for_each(|b| crate::console::put(*b));
    }
}

/// For the user: on the serial line and the console.
pub fn say(s: &str) {
    send(s.as_bytes());
    s.bytes().for_each(crate::console::put);
}

/// Collects formatted text, which comes in small pieces, for `to`.
struct Out {
    to: fn(&[u8]),
    text: [u8; 128],
    n: usize,
}
impl fmt::Write for Out {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        for b in s.bytes() {
            self.text[self.n] = b;
            self.n += 1;
            if self.n == self.text.len() {
                (self.to)(&self.text);
                self.n = 0;
            }
        }
        Ok(())
    }
}
fn format(to: fn(&[u8]), args: fmt::Arguments<'_>) {
    let mut out = Out { to, text: [0; 128], n: 0 };
    let _ = fmt::write(&mut out, args);
    to(&out.text[..out.n]);
}
/// `format!` straight to the log, without allocating.
pub fn print(args: fmt::Arguments<'_>) {
    format(write, args);
}
/// As [`print`], and on the console whatever the boot configuration says: something is wrong.
pub fn warn(args: fmt::Arguments<'_>) {
    print(args);
    if !crate::console::verbose() {
        format(|text| text.iter().for_each(|b| crate::console::put(*b)), args);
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
    write(&[c]);
}
/// # Safety
/// `s` is NUL-terminated.
#[no_mangle]
pub unsafe extern "C" fn serial_puts(s: *const u8) {
    // SAFETY: per contract.
    write(unsafe { core::ffi::CStr::from_ptr(s.cast()) }.to_bytes());
}
#[no_mangle]
pub extern "C" fn serial_hex(v: u64) {
    print(format_args!("{v:#018x}"));
}
#[no_mangle]
pub extern "C" fn serial_dec(v: u64) {
    print(format_args!("{v}"));
}
