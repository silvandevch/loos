//! PS/2 keyboard and mouse behind the i8042 controller, polled. The controller translates to scancode set 1.
#![no_std]
extern crate alloc;

use alloc::string::String;
use core::cell::Cell;
use kernel::input::{self, Event, Source};
use kernel::irq::Line;
use kernel::log::{inb, outb};

const DATA: u16 = 0x60;
const CMD: u16 = 0x64;

struct Ps2 {
    mouse: Cell<bool>,
    /// The mouse packet so far.
    packet: Cell<([u8; 4], usize)>,
    /// Packets have a fourth byte: the wheel.
    wheel: Cell<bool>,
}
/// The interrupts of the keyboard and the mouse.
static LINES: Line = Line::new(1 << 1 | 1 << 12);
// SAFETY: modules run on the boot CPU's main loop only.
unsafe impl Sync for Ps2 {}
static PS2: Ps2 = Ps2 { mouse: Cell::new(false), packet: Cell::new(([0; 4], 0)), wheel: Cell::new(false) };

/// A floating bus reads all ones: a machine without an i8042 must not look like one with endless input.
fn present() -> bool {
    inb(CMD) != 0xff
}
fn can_write() -> bool {
    (0..100_000).any(|_| inb(CMD) & 2 == 0)
}
fn can_read() -> bool {
    (0..100_000).any(|_| inb(CMD) & 1 != 0)
}
fn send(port: u16, v: u8) -> bool {
    can_write() && {
        outb(port, v);
        true
    }
}
fn drain() {
    for _ in 0..1000 {
        if inb(CMD) & 1 == 0 {
            break;
        }
        inb(DATA);
    }
}

/// A command to the mouse; true once it acknowledges.
fn mouse_command(b: u8) -> bool {
    send(CMD, 0xd4)
        && send(DATA, b)
        // Stray keyboard and mouse bytes may come before the answer.
        && (0..8).map_while(|_| can_read().then(|| inb(DATA))).find(|r| matches!(r, 0xfa | 0xfe)) == Some(0xfa)
}

impl Source for Ps2 {
    fn poll(&self) -> Option<Event> {
        if !LINES.look() {
            return None;
        }
        for _ in 0..64 {
            let status = inb(CMD);
            if status == 0xff || status & 1 == 0 {
                LINES.empty();
                return None;
            }
            let b = inb(DATA);
            if status & 0x20 == 0 {
                return Some(Event::Scan(b));
            }
            let (mut p, n) = self.packet.get();
            if n == 0 && b & 8 == 0 {
                continue; // out of step
            }
            p[n] = b;
            let last = if self.wheel.get() { 3 } else { 2 };
            self.packet.set((p, (n + 1) % (last + 1)));
            if n < last || p[0] & 0xc0 != 0 {
                continue;
            }
            let motion = |v: u8, sign: u8| i32::from(v) - if p[0] & sign != 0 { 256 } else { 0 };
            return Some(Event::Mouse { dx: motion(p[1], 0x10), dy: -motion(p[2], 0x20), wheel: if last == 3 { i32::from((p[3] << 4) as i8 >> 4) } else { 0 }, buttons: u32::from(p[0] & 7) });
        }
        None
    }
    fn leds(&self, state: u8) {
        if present() && send(DATA, 0xed) {
            send(DATA, state); // the acknowledgements come as scan bytes and are ignored
        }
    }
    fn reset(&self) {
        self.mouse.set(false);
        self.packet.set(([0; 4], 0));
        self.wheel.set(false);
        if !present() {
            return;
        }
        drain();
        send(CMD, 0xa8); // enable the mouse port
        send(CMD, 0x20);
        let config = if can_read() { inb(DATA) } else { 0 };
        send(CMD, 0x60);
        send(DATA, config & !0x20 | 3); // mouse clock on
        // Defaults, then reporting on. The first command after enabling the port is often lost.
        self.mouse.set((0..3).any(|_| {
            mouse_command(0xf6);
            // These three sample rates in a row ask a mouse with a wheel to say so, in the answer to "what are you".
            let asked = [200, 100, 80].iter().all(|rate| mouse_command(0xf3) && mouse_command(*rate)) && mouse_command(0xf2);
            self.wheel.set(asked && can_read() && inb(DATA) == 3);
            mouse_command(0xf3);
            mouse_command(100);
            mouse_command(0xf4)
        }));
        drain();
        LINES.listen();
        // The keyboard is on already; its answer, which counts as no key, shows whether interrupts arrive.
        send(DATA, 0xf4);
    }
    fn has_mouse(&self) -> bool {
        self.mouse.get()
    }
}

fn init() -> Result<(), String> {
    if !present() {
        return Err("this machine has no PS/2 controller".into());
    }
    PS2.reset();
    input::add(&PS2);
    Ok(())
}

fn exit() -> Result<(), String> {
    input::remove(&PS2);
    Ok(())
}

kernel::module!(init, exit);
