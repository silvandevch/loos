//! The full-screen pages before the desktop (setup and sign-in) in the desktop's own style: the lines wallpaper,
//! frosted tiles in the chosen palette, pill buttons and monospaced headings.

#![allow(missing_docs)]

use crate::draw::{mix, Rect, Theme};
use crate::ffi::Fb;
use crate::frost::Frost;
use crate::gfx::{alpha, fit, inset, width, Face, Icon, G};
use crate::theme::{ThemeSpec, TB_LATTE, TB_MOCHA};
use crate::ui::{self, UiCtx};
use alloc::boxed::Box;

/// Accent names and their colour on the dark (Mocha) and light (Latte) palette.
pub const ACCENTS: [(&str, u32, u32); 6] = [
    ("Lavender", 0xFFB4_BEFE, 0xFF72_87FD),
    ("Blue", 0xFF89_B4FA, 0xFF1E_66F5),
    ("Teal", 0xFF94_E2D5, 0xFF17_9299),
    ("Green", 0xFFA6_E3A1, 0xFF40_A02B),
    ("Peach", 0xFFFA_B387, 0xFFFE_640B),
    ("Pink", 0xFFF5_C2E7, 0xFFEA_76CB),
];
/// Radius of the big tiles; chips and rows use half of it.
pub const RAD: i32 = 24;
pub const CHIP_RAD: i32 = 12;

pub fn accent(light: bool, i: i32) -> u32 {
    let a = ACCENTS[(i.max(0) as usize) % ACCENTS.len()];
    if light { a.2 } else { a.1 }
}

pub fn theme_for(light: bool, accent: u32) -> Theme {
    let spec = ThemeSpec { base: if light { TB_LATTE } else { TB_MOCHA }, accent, radius: 14, guard: true, ..ThemeSpec::EMPTY };
    crate::theme::resolve(&spec)
}

/// What a full-screen page keeps between frames. All zero is a valid, empty stage.
pub struct Stage {
    pub theme: Theme,
    /// Screen-sized pixel buffer for the painted wallpaper, supplied by the host; null: a flat ground.
    wall: *mut u32,
    cap: usize,
    frost: Option<Box<Frost>>,
    key: u32,
}

impl Stage {
    /// # Safety
    /// `wall` is null or `cap` pixels that outlive the stage.
    pub unsafe fn init(&mut self, wall: *mut u32, cap: usize) {
        // the fields may hold zeroed or stale bytes of a reused desktop: write, do not drop
        unsafe { core::ptr::write(self, Stage { theme: theme_for(false, accent(false, 0)), wall, cap, frost: None, key: 0 }) };
        crate::font_data::set_mono_mode(1);
    }

    /// Takes the palette and accent from `key=value` configuration text, so sign-in looks like the desktop will.
    pub fn configure(&mut self, text: &[u8]) {
        let mut base = None;
        let mut accent = None;
        for line in text.split(|&b| b == b'\n').take_while(|l| *l != b"[accounts]") {
            if let Some(v) = line.strip_prefix(b"ui.base=") {
                base = crate::theme::BASE_NAMES.iter().position(|n| &n[..n.len() - 1] == v).map(|i| i as i32).or(base);
            } else if let Some(v) = line.strip_prefix(b"ui.accent_hex=") {
                accent = crate::theme::parse_hex(v);
            }
        }
        if base.is_none() && accent.is_none() {
            return;
        }
        let base = base.unwrap_or(TB_MOCHA);
        let accent = accent.unwrap_or(crate::theme::scheme(base).accent);
        self.theme = crate::theme::resolve(&ThemeSpec { base, accent, radius: 14, guard: true, ..ThemeSpec::EMPTY });
    }

    /// Paints the wallpaper over the whole frame. The painted picture and its blur are kept until the look or the
    /// screen changes.
    pub fn backdrop(&mut self, fb: *mut Fb) {
        let Some(f) = (unsafe { fb.as_ref() }) else { return };
        let (w, h, stride) = (f.w, f.h, f.stride);
        let t = &self.theme;
        let ground = Rect::new(0, 0, w, h);
        if self.wall.is_null() || (w as usize) * (h as usize) > self.cap {
            // SAFETY: the frame's own pixels.
            let px = unsafe { core::slice::from_raw_parts_mut(f.px, (stride * h) as usize) };
            for y in 0..h {
                px[(y * stride) as usize..(y * stride + w) as usize].fill(t.desktop);
            }
            return;
        }
        let key = [t.desktop, t.accent, w as u32, h as u32].iter().fold(2_166_136_261u32, |k, &p| (k ^ p).wrapping_mul(16_777_619)) | 1;
        // SAFETY: `init` contract, and the size was checked.
        let wall = unsafe { core::slice::from_raw_parts_mut(self.wall, (w * h) as usize) };
        if key != self.key {
            crate::wallart::paint(wall, w, w, h, ground, t, 100);
            let mut fr = self.frost.take().unwrap_or_default();
            fr.build(wall, w, h, key, Some(t.desktop));
            self.frost = Some(fr);
            self.key = key;
        }
        for y in 0..h {
            // SAFETY: row `y` of the frame, `w` pixels long.
            let row = unsafe { core::slice::from_raw_parts_mut(f.px.add((y * stride) as usize), w as usize) };
            row.copy_from_slice(&wall[(y * w) as usize..((y + 1) * w) as usize]);
        }
    }

    /// This frame's painter. It borrows nothing, so the page can change while it draws.
    ///
    /// # Safety
    /// Not used past the frame: the next `backdrop` may rebuild the blur it reads.
    pub unsafe fn g(&self, u: &UiCtx) -> Option<G<'static>> {
        // SAFETY: the blur is boxed and only `backdrop` changes it (contract above).
        let frost = self.frost.as_deref().map(|f| unsafe { &*(f as *const Frost) });
        G::with_frost(u.fb, u.clip, frost)
    }
}

/// A big frosted panel with a soft shadow.
pub fn tile(g: &mut G, t: &Theme, r: Rect) {
    g.cv().shadow(g.clip, r, RAD, 28, 10, 0x6000_0000);
    g.panel(r, RAD, alpha(t.surface, 228), true);
    g.border(r, RAD, alpha(t.text, 26));
}

/// Text that screen readers hear too.
pub fn say(u: &mut UiCtx, g: &mut G, x: i32, y: i32, s: &str, c: u32, f: Face, size: i32) {
    ui::a11y_register(u, 0, ui::A11Y_LABEL, s.as_bytes(), b"", Rect::new(x, y, width(f, size, s), size + 4), false, false);
    g.text(x, y, s, c, f, size);
}
pub fn say_mid(u: &mut UiCtx, g: &mut G, cx: i32, y: i32, s: &str, c: u32, f: Face, size: i32) {
    let w = width(f, size, s);
    say(u, g, cx - w / 2, y, s, c, f, size);
}

/// Word-wraps `s` into lines `max` wide from (`x`, `y`); returns the height used. `mid`: centred on `x`.
pub fn para(u: &mut UiCtx, g: &mut G, x: i32, y: i32, max: i32, s: &str, c: u32, size: i32, mid: bool) -> i32 {
    let mut line = alloc::string::String::new();
    let (mut h, lh) = (0, size + 7);
    let mut words = s.split(' ').peekable();
    while let Some(word) = words.next() {
        if !line.is_empty() {
            line.push(' ');
        }
        line.push_str(word);
        let full = words.peek().map_or(true, |next| width(Face::Body, size, &line) + width(Face::Body, size, next) + size / 3 > max);
        if full {
            let shown = fit(Face::Body, size, &line, max);
            if mid {
                say_mid(u, g, x, y + h, &shown, c, Face::Body, size);
            } else {
                say(u, g, x, y + h, &shown, c, Face::Body, size);
            }
            line.clear();
            h += lh;
        }
    }
    h
}

/// The ring a keyboard user sees around the focused control.
pub fn focus(g: &mut G, t: &Theme, r: Rect, rad: i32, focused: bool) {
    if focused {
        g.cv().stroke_round(g.clip, inset(r, -3), rad + 3, 2, t.accent);
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// The way forward.
    Primary,
    Plain,
    /// Destroys data.
    Danger,
    Disabled,
}

/// A pill button. `auto`: takes the keyboard focus when nothing has it, so Enter goes on.
pub fn button(u: &mut UiCtx, g: &mut G, t: &Theme, r: Rect, label: &str, kind: Kind, auto: bool) -> bool {
    let rad = r.h / 2;
    if kind == Kind::Disabled {
        g.round(r, rad, alpha(t.surface_hi, 150));
        g.text_mid(r.x + r.w / 2, r.y + r.h / 2, label, t.text_dim, Face::Semi, 15);
        return false;
    }
    let id = ui::id(label.as_bytes()) ^ (r.x * 31 + r.y * 17) as u32;
    if auto && u.focus == 0 {
        u.focus = id;
    }
    let h = ui::hit(u, label.as_bytes(), r, ui::A11Y_BUTTON, false);
    let (bg, ink) = match kind {
        Kind::Primary => (t.accent, t.accent_text),
        Kind::Danger => (t.danger, t.surface | 0xFF00_0000),
        _ => (t.surface_hi, t.text),
    };
    let bg = if h.hot { mix(bg, 0xFFFF_FFFF, 36) } else { bg };
    g.round(r, rad, bg);
    focus(g, t, r, rad, h.focused);
    g.text_mid(r.x + r.w / 2, r.y + r.h / 2, label, ink, Face::Semi, 15);
    h.clicked
}

/// A soft disc in `color` with `icon` on it.
pub fn badge(g: &mut G, r: Rect, icon: Icon, color: u32) {
    g.round(r, r.w / 2, alpha(color, 44));
    g.icon(inset(r, r.w / 4), icon, color);
}

/// A round avatar with the initials of `name`.
pub fn avatar(g: &mut G, t: &Theme, r: Rect, name: &str) {
    g.round(r, r.w / 2, t.accent);
    let mut ini = alloc::string::String::new();
    for word in name.split_whitespace().take(2) {
        ini.extend(word.chars().next().map(|c| c.to_ascii_uppercase()));
    }
    if ini.is_empty() {
        g.icon(inset(r, r.w / 4), Icon::Plus, t.accent_text);
    } else {
        g.text_mid(r.x + r.w / 2, r.y + r.h / 2, &ini, t.accent_text, Face::Mono, r.w * 2 / 5);
    }
}

/// A small pill on the wallpaper with an icon and a text, at `x` (or ending there with `right`).
pub fn chip(g: &mut G, t: &Theme, x: i32, y: i32, icon: Icon, s: &str, right: bool) {
    let w = width(Face::Mono, 13, s) + 50;
    let r = Rect::new(if right { x - w } else { x }, y, w, 34);
    g.panel(r, 17, alpha(t.surface, 228), true);
    g.icon(Rect::new(r.x + 12, r.y + 8, 18, 18), icon, t.accent);
    g.text_v(r.x + 37, r.y + 17, s, t.text, Face::Mono, 13);
}
