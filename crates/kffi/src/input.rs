//! The input funnel. Keyboard and mouse drivers (modules) are [`Source`]s of set 1 scancodes and mouse motion; this
//! decodes them into the desktop's keys ([`poll`]) or Linux evdev codes ([`poll_raw`]), and keeps the lock keys.
use crate::log::{now_ms, say};
use alloc::vec::Vec;
use core::cell::UnsafeCell;

/// What a driver delivers.
#[derive(Clone, Copy, Debug)]
pub enum Event {
    /// One byte of set 1 scancode, as an i8042 translates it. The keyboard repeats held keys itself.
    Scan(u8),
    /// A set 1 make code (`ext`: with the `E0` prefix; `0xE1` is Pause) from a device that reports changes only.
    Key { code: u8, ext: bool, down: bool },
    /// `wheel`: notches, towards the user positive.
    Mouse { dx: i32, dy: i32, wheel: i32, buttons: u32 },
}

/// An input driver, polled.
pub trait Source {
    fn poll(&self) -> Option<Event>;
    /// Shows the lock keys' state: scroll 1, num 2, caps 4.
    fn leds(&self, _state: u8) {}
    /// Brings the device back to a known state after something else has driven it.
    fn reset(&self) {}
    fn has_mouse(&self) -> bool;
}

/// `type` of [`Kin`] and [`KRaw`].
pub const KEY: i32 = 1;
pub const MOUSE: i32 = 2;

/// A decoded event: `key` is the shell's key code, `ch` the character, `mods` shift 1, ctrl 2, alt 4, super 8.
#[derive(Clone, Copy, Debug, Default)]
pub struct Kin {
    pub ty: i32,
    pub key: u32,
    pub ch: u32,
    pub mods: u32,
    pub down: bool,
    pub dx: i32,
    pub dy: i32,
    pub wheel: i32,
    pub buttons: u32,
}

/// An event for the Linux layer: `key` is an evdev code, modifiers included.
#[derive(Clone, Copy, Debug, Default)]
pub struct KRaw {
    pub ty: i32,
    pub key: u32,
    pub down: i32,
    pub dx: i32,
    pub dy: i32,
    pub wheel: i32,
    pub buttons: u32,
}

/// Keys that repeat in software start after this long, then come this often.
const REPEAT_DELAY_MS: u32 = 500;
const REPEAT_EVERY_MS: u32 = 33;

/// Decoder state of a byte stream: saw `E0`; bytes left of Pause.
#[derive(Clone, Copy, Default)]
struct Dec {
    ext: bool,
    skip: u8,
}

struct Input {
    sources: Vec<(&'static dyn Source, Dec)>,
    /// The key of a changes-only keyboard that is held, and when it repeats.
    held: Option<(u8, bool)>,
    repeat_at: u32,
    last_poll: u32,
    last_input: u32,
    shift: bool,
    ctrl: bool,
    alt: bool,
    sup: bool,
    caps: bool,
    num: bool,
    scroll: bool,
    /// Said that a keyboard / mouse works: one line each in the log.
    said: [bool; 2],
}

struct Slot(UnsafeCell<Input>);
// SAFETY: the boot CPU's main loop only, never interrupts.
unsafe impl Sync for Slot {}
static INPUT: Slot = Slot(UnsafeCell::new(Input {
    sources: Vec::new(), held: None, repeat_at: 0, last_poll: 0, last_input: 0, shift: false, ctrl: false, alt: false, sup: false, caps: false, num: true, scroll: false, said: [false; 2],
}));
fn input() -> &'static mut Input {
    // SAFETY: see the Sync impl.
    unsafe { &mut *INPUT.0.get() }
}

pub fn add(s: &'static dyn Source) {
    input().sources.push((s, Dec::default()));
}
/// A driver's `exit` calls this before its memory goes.
pub fn remove(s: &'static dyn Source) {
    let i = input();
    i.sources.retain(|(o, _)| !core::ptr::addr_eq(*o, s));
    i.held = None;
}
/// Sources whose code or data is in `range`.
pub(crate) fn used_by(range: &core::ops::Range<usize>) -> bool {
    input().sources.iter().any(|(s, _)| range.contains(&(core::ptr::from_ref(*s).cast::<u8>() as usize)))
}
pub fn reset() {
    input().sources.iter().for_each(|(s, _)| s.reset());
}
pub fn has_mouse() -> bool {
    input().sources.iter().any(|(s, _)| s.has_mouse())
}
/// When the last input arrived.
pub fn last_ms() -> u32 {
    input().last_input
}

/// Make codes 0x02..=0x39 as US characters, plain and shifted.
const PLAIN: &[u8] = b"\0\x1b1234567890-=\x08\tqwertyuiop[]\r\0asdfghjkl;'`\0\\zxcvbnm,./\0*\0 ";
const SHIFTED: &[u8] = b"\0\0!@#$%^&*()_+\x08\tQWERTYUIOP{}\r\0ASDFGHJKL:\"~\0|ZXCVBNM<>?\0*\0 ";
const _: () = assert!(PLAIN[2] == b'1' && PLAIN[0x39] == b' ' && SHIFTED[2] == b'!' && SHIFTED[0x39] == b' ' && PLAIN[0x1e] == b'a');
/// `E0` make codes: the shell's key (crates/loos-shell/src/compositor.rs `KEY_*`) and the evdev code.
const EXT: &[(u8, u16, u8)] = &[
    (0x48, 0x100, 103), (0x50, 0x101, 108), (0x4b, 0x102, 105), (0x4d, 0x103, 106), (0x47, 0x104, 102), (0x4f, 0x105, 107),
    (0x49, 0x106, 104), (0x51, 0x107, 109), (0x52, 0x108, 110), (0x53, 127, 111), (0x1c, 13, 96), (0x1d, 0, 97), (0x35, b'/' as u16, 98),
    (0x38, 0, 100), (0x5b, 0x140, 125), (0x5c, 0x140, 126), (0x5d, 0x142, 127), (0x37, 0x143, 99), (0x20, 0x150, 113), (0x2e, 0x151, 114),
    (0x30, 0x152, 115), (0x22, 0x153, 164), (0x24, 0x154, 166), (0x10, 0x155, 165), (0x19, 0x156, 163), (0x21, 0x157, 140),
    (0x6b, 0x158, 157), (0x65, 0x159, 217), (0x32, 0x15a, 172), (0x6a, 0x15b, 158), (0x69, 0x15c, 159), (0x6c, 0x15d, 155),
    (0x5e, 0x15e, 116), (0x5f, 0x15f, 142),
];
/// Keypad 0x47..=0x53 with Num Lock off (Home Up PgUp - Left 5 Right + End Down PgDn Ins Del) and on.
const PAD_NAV: [u16; 13] = [0x104, 0x100, 0x106, b'-' as u16, 0x102, 0, 0x103, b'+' as u16, 0x105, 0x101, 0x107, 0x108, 127];
const PAD_NUM: &[u8; 13] = b"789-456+1230.";

/// One scancode change out of a byte stream: `(code, ext, down)`.
fn scan(d: &mut Dec, b: u8) -> Option<(u8, bool, bool)> {
    if b == 0xfa || b == 0xfe {
        return None; // acknowledges a command (the lights)
    }
    if d.skip > 0 {
        d.skip -= 1;
        return None;
    }
    match b {
        0xe1 => {
            d.skip = 5;
            Some((0xe1, false, true)) // Pause has no break code
        }
        0xe0 => {
            d.ext = true;
            None
        }
        _ => Some((b & 0x7f, core::mem::take(&mut d.ext), b & 0x80 == 0)),
    }
}

impl Input {
    /// The next key change or mouse packet of any source.
    fn next(&mut self) -> Option<Event> {
        let now = now_ms();
        // After a slow frame a release may still be on its way: do not repeat before the device could deliver it.
        if now.wrapping_sub(self.last_poll) > 50 && (self.repeat_at.wrapping_sub(now) as i32) < 100 {
            self.repeat_at = now.wrapping_add(100);
        }
        self.last_poll = now;
        for k in 0..self.sources.len() {
            for _ in 0..64 {
                let Some(e) = self.sources[k].0.poll() else { break };
                self.last_input = now;
                let e = match e {
                    Event::Scan(b) => {
                        let Some((code, ext, down)) = scan(&mut self.sources[k].1, b) else { continue };
                        Event::Key { code, ext, down }
                    }
                    Event::Key { code, ext, down } => {
                        let quiet = matches!(code, 0x1d | 0x2a | 0x36 | 0x38 | 0x5b | 0x5c | 0x3a | 0x45 | 0x46 | 0xe1);
                        if down && !quiet {
                            self.held = Some((code, ext));
                            self.repeat_at = now.wrapping_add(REPEAT_DELAY_MS);
                        } else if !down && self.held == Some((code, ext)) {
                            self.held = None;
                        }
                        e
                    }
                    Event::Mouse { .. } => e,
                };
                let which = usize::from(matches!(e, Event::Mouse { .. }));
                if !core::mem::replace(&mut self.said[which], true) {
                    say(["input: keyboard works\n", "input: mouse works\n"][which]);
                }
                return Some(e);
            }
        }
        let (code, ext) = self.held?;
        if (now.wrapping_sub(self.repeat_at) as i32) < 0 {
            return None;
        }
        self.repeat_at = now.wrapping_add(REPEAT_EVERY_MS);
        self.last_input = now;
        Some(Event::Key { code, ext, down: true })
    }

    fn lock(&mut self, which: u8, down: bool) {
        if down {
            match which {
                0 => self.scroll = !self.scroll,
                1 => self.num = !self.num,
                _ => self.caps = !self.caps,
            }
            let state = u8::from(self.scroll) | u8::from(self.num) << 1 | u8::from(self.caps) << 2;
            self.sources.iter().for_each(|(s, _)| s.leds(state));
        }
    }

    /// The shell's key and character for a change; None when it makes no event of its own.
    fn decode(&mut self, code: u8, ext: bool, down: bool) -> Option<(u32, u32)> {
        let key = |k: u16| Some((u32::from(k), 0));
        match (code, ext) {
            (0xe1, _) => key(0x144),
            (0x2a | 0x36, true) => None, // fake shifts around E0 keys
            (0x2a | 0x36, false) => {
                self.shift = down;
                None
            }
            (0x1d, _) => {
                self.ctrl = down;
                None
            }
            (0x38, _) => {
                self.alt = down;
                key(0x141) // the window switcher acts on its release
            }
            (0x35, true) => Some((u32::from(b'/'), if down { u32::from(b'/') } else { 0 })),
            (_, true) => {
                let k = EXT.iter().find(|e| e.0 == code)?.1;
                if k == 0x140 {
                    self.sup = down;
                }
                key(k)
            }
            (0x3a, _) => {
                self.lock(2, down);
                key(0x145)
            }
            (0x45, _) => {
                self.lock(1, down);
                key(0x146)
            }
            (0x46, _) => {
                self.lock(0, down);
                key(0x147)
            }
            (0x37, _) => Some((u32::from(b'*'), u32::from(b'*'))),
            (0x47..=0x53, _) => {
                let i = usize::from(code - 0x47);
                if self.num && !self.shift {
                    let c = u32::from(PAD_NUM[i]);
                    return Some((c, c));
                }
                let k = u32::from(PAD_NAV[i]);
                (k != 0).then_some((k, if k == 0x2d || k == 0x2b { k } else { 0 }))
            }
            (0x3b..=0x44, _) => key(0x120 + u16::from(code - 0x3b)),
            (0x57 | 0x58, _) => key(0x12a + u16::from(code - 0x57)),
            (0x01..=0x39, _) => {
                let k = if code == 1 { 27 } else { PLAIN[usize::from(code)] };
                let up = self.shift != (self.caps && k.is_ascii_lowercase()); // Caps Lock flips letters only
                let c = if up { *SHIFTED.get(usize::from(code))? } else { k };
                if k == 0 || c == 0 && code != 1 {
                    return None;
                }
                // Key events carry the unshifted symbol; editing keys are keys, not characters.
                Some((u32::from(k), if matches!(c, 0 | 8 | b'\t' | b'\r' | 27) { 0 } else { u32::from(c) }))
            }
            _ => None,
        }
    }
}

/// The next key or mouse event, if there is one.
pub fn poll() -> Option<Kin> {
    let i = input();
    loop {
        match i.next()? {
            Event::Mouse { dx, dy, wheel, buttons } => return Some(Kin { ty: MOUSE, dx, dy, wheel, buttons, ..Kin::default() }),
            Event::Key { code, ext, down } => {
                if let Some((key, ch)) = i.decode(code, ext, down) {
                    let mods = u32::from(i.shift) | u32::from(i.ctrl) << 1 | u32::from(i.alt) << 2 | u32::from(i.sup) << 3;
                    return Some(Kin { ty: KEY, key, ch, mods, down, ..Kin::default() });
                }
            }
            Event::Scan(_) => {} // `next` has decoded these
        }
    }
}

/// The next key or mouse event with a key in both forms: as [`poll`] gives it (`key` 0 if it has none), and its evdev code
/// (0 for the keyboard's own fake shifts).
pub fn poll_both() -> Option<(Kin, u32)> {
    let i = input();
    match i.next()? {
        Event::Mouse { dx, dy, wheel, buttons } => Some((Kin { ty: MOUSE, dx, dy, wheel, buttons, ..Kin::default() }, 0)),
        Event::Key { code, ext, down } => {
            let (key, ch) = i.decode(code, ext, down).unwrap_or((0, 0));
            let mods = u32::from(i.shift) | u32::from(i.ctrl) << 1 | u32::from(i.alt) << 2 | u32::from(i.sup) << 3;
            Some((Kin { ty: KEY, key, ch, mods, down, ..Kin::default() }, evdev(code, ext).unwrap_or(0)))
        }
        Event::Scan(_) => Some((Kin { ty: KEY, ..Kin::default() }, 0)),
    }
}

/// Whether Caps Lock is on.
pub fn caps_lock() -> bool {
    input().caps
}

/// The evdev code of a key; None for fake shifts and unknown keys.
fn evdev(code: u8, ext: bool) -> Option<u32> {
    match (code, ext) {
        (0xe1, _) => Some(119),
        (_, false) => Some(u32::from(code)),
        (_, true) => EXT.iter().find(|e| e.0 == code).map(|e| u32::from(e.2)),
    }
}

/// As [`poll`], with evdev key codes.
pub fn poll_raw() -> Option<KRaw> {
    let i = input();
    loop {
        match i.next()? {
            Event::Mouse { dx, dy, wheel, buttons } => return Some(KRaw { ty: MOUSE, dx, dy, wheel, buttons, ..KRaw::default() }),
            Event::Key { code, ext, down } => {
                let Some(key) = evdev(code, ext) else { continue };
                return Some(KRaw { ty: KEY, key, down: down.into(), ..KRaw::default() });
            }
            Event::Scan(_) => {}
        }
    }
}
