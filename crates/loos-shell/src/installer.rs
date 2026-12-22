//! Guided local-only installer wizard (C `installer.c`); disk work goes through `shell_inst_backend`.
#![allow(missing_docs)]

use crate::draw::{Rect, Theme};
use crate::ffi;
use crate::gfx::{alpha, fit, inset, width, Face, Icon, G};
use crate::stage::{self, Kind, Stage, ACCENTS, CHIP_RAD};
use crate::ui::{self, UiCtx};
use crate::util;
use alloc::format;
use core::ffi::{c_char, c_void};

pub const INST_MAX_DISKS: usize = 8;
pub const IP_WELCOME: i32 = 0;
pub const IP_LOOK: i32 = 1;
pub const IP_DISK: i32 = 2;
pub const IP_ACCOUNT: i32 = 3;
pub const IP_PRIVACY: i32 = 4;
pub const IP_REVIEW: i32 = 5;
pub const IP_INSTALL: i32 = 6;
pub const IP_DONE: i32 = 7;
pub const IP_ERROR: i32 = 8;

#[repr(C)]
#[derive(Clone, Copy)]
pub struct InstDisk {
    pub name: [u8; 32],
    pub model: [u8; 48],
    pub bytes: u64,
    pub boot_media: bool,
    pub too_small: bool,
}
impl InstDisk {
    pub const EMPTY: Self = Self { name: [0; 32], model: [0; 48], bytes: 0, boot_media: false, too_small: false };
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct InstConfig {
    pub disk: i32,
    pub display: [u8; 48],
    pub username: [u8; 32],
    pub hostname: [u8; 32],
    pub password: [u8; 64],
    pub net_blocked: bool,
    pub updates: bool,
    /// The look picked during setup: light palette, and the accent as `#RRGGBB` (empty: the palette's own).
    pub theme_light: bool,
    pub accent_hex: [u8; 8],
}
impl InstConfig {
    pub const EMPTY: Self = Self { disk: 0, display: [0; 48], username: [0; 32], hostname: [0; 32], password: [0; 64], net_blocked: false, updates: false, theme_light: false, accent_hex: [0; 8] };
}

pub type ListDisks = unsafe extern "C" fn(*mut c_void, *mut InstDisk, i32) -> i32;
pub type Begin = unsafe extern "C" fn(*mut c_void, *const InstConfig, *mut c_char, usize) -> bool;
pub type Step = unsafe extern "C" fn(*mut c_void, *mut i32, *mut c_char, usize, *mut c_char, usize) -> i32;
pub type Reboot = unsafe extern "C" fn(*mut c_void);

#[repr(C)]
pub struct ShellInstBackend {
    pub list_disks: Option<ListDisks>,
    pub begin: Option<Begin>,
    pub step: Option<Step>,
    pub reboot: Option<Reboot>,
    pub user: *mut c_void,
}

#[repr(C)]
pub struct ShellInstaller {
    pub be: *const ShellInstBackend,
    pub page: i32,
    pub disks: [InstDisk; INST_MAX_DISKS],
    pub ndisks: i32,
    pub sel_disk: i32,
    pub display: [u8; 48],
    pub user: [u8; 32],
    pub host: [u8; 32],
    pub pw: [u8; 64],
    pub pw2: [u8; 64],
    pub c_display: i32,
    pub c_user: i32,
    pub c_host: i32,
    pub c_pw: i32,
    pub c_pw2: i32,
    pub user_edited: bool,
    pub host_edited: bool,
    pub net_blocked: bool,
    pub updates: bool,
    pub percent: i32,
    pub msg: [u8; 96],
    pub err: [u8; 160],
    pub live_requested: bool,
    pub light: bool,
    pub accent: i32,
    /// The last frame changed what it had already drawn: draw once more.
    pub repaint: bool,
    pub stage: Stage,
}

fn bytes0(a: &[u8]) -> &[u8] {
    let n = a.iter().position(|&b| b == 0).unwrap_or(a.len());
    &a[..n]
}
fn eq(a: &[u8], b: &[u8]) -> bool { bytes0(a) == bytes0(b) }
fn put(dst: &mut [u8], src: &[u8]) {
    dst.fill(0);
    let n = src.len().min(dst.len() - 1);
    dst[..n].copy_from_slice(&src[..n]);
}

pub fn valid_username(s: &[u8]) -> bool {
    let s = bytes0(s);
    if s.is_empty() || s.len() > 31 || !s[0].is_ascii_lowercase() {
        return false;
    }
    if !s.iter().all(|&c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'_' || c == b'-') {
        return false;
    }
    s != b"root" && s != b"system" && s != b"admin"
}

pub fn valid_hostname(s: &[u8]) -> bool {
    let s = bytes0(s);
    if s.is_empty() || s.len() > 31 || s[0] == b'-' || s[s.len() - 1] == b'-' {
        return false;
    }
    s.iter().all(|&c| c.is_ascii_alphanumeric() || c == b'-')
}

pub fn password_problem(pw: &[u8], pw2: &[u8]) -> Option<&'static [u8]> {
    let pw = bytes0(pw);
    if pw.len() < 8 {
        return Some(b"Use at least 8 characters.");
    }
    if pw != bytes0(pw2) {
        return Some(b"The passwords do not match.");
    }
    let (mut digit, mut alpha, mut other) = (false, false, false);
    for &c in pw {
        if c.is_ascii_digit() { digit = true; }
        else if (c | 32).is_ascii_lowercase() { alpha = true; }
        else { other = true; }
    }
    if (digit as u8 + alpha as u8 + other as u8) < 2 {
        return Some(b"Mix letters with digits or symbols.");
    }
    None
}

pub fn suggest_username(display: &[u8]) -> [u8; 32] {
    let mut out = [0u8; 32];
    let mut n = 0;
    for &mut_c in bytes0(display) {
        let mut c = mut_c;
        if c.is_ascii_uppercase() { c += 32; }
        if c.is_ascii_lowercase() || (n > 0 && (c.is_ascii_digit() || c == b'-' || c == b'_')) {
            if n + 1 < out.len() && n < 31 {
                out[n] = c;
                n += 1;
            }
        } else if c == b' ' && n > 0 {
            break;
        }
    }
    out
}

pub fn init(in_: &mut ShellInstaller, be: *const ShellInstBackend) {
    in_.be = be;
    in_.page = IP_WELCOME;
    in_.disks = [InstDisk::EMPTY; INST_MAX_DISKS];
    in_.ndisks = 0;
    in_.sel_disk = -1;
    in_.display = [0; 48];
    in_.user = [0; 32];
    in_.host = [0; 32];
    in_.pw = [0; 64];
    in_.pw2 = [0; 64];
    in_.c_display = 0;
    in_.c_user = 0;
    in_.c_host = 0;
    in_.c_pw = 0;
    in_.c_pw2 = 0;
    in_.user_edited = false;
    in_.host_edited = false;
    in_.net_blocked = true;
    in_.updates = false;
    in_.percent = 0;
    in_.msg = [0; 96];
    in_.err = [0; 160];
    in_.live_requested = false;
    in_.light = false;
    in_.accent = 0;
    in_.repaint = false;
    // SAFETY: no wallpaper buffer until the host hands one over.
    unsafe { in_.stage.init(core::ptr::null_mut(), 0) };
    put(&mut in_.host, b"loos-pc");
    in_.c_host = 8;
}

fn refresh_disks(in_: &mut ShellInstaller) {
    let be = unsafe { &*in_.be };
    in_.ndisks = match be.list_disks {
        Some(f) => unsafe { f(be.user, in_.disks.as_mut_ptr(), INST_MAX_DISKS as i32) },
        None => 0,
    };
    if in_.ndisks < 0 {
        in_.ndisks = 0;
    }
    if in_.ndisks > INST_MAX_DISKS as i32 {
        in_.ndisks = INST_MAX_DISKS as i32;
    }
    if in_.sel_disk >= in_.ndisks || (in_.sel_disk >= 0 && (in_.disks[in_.sel_disk as usize].boot_media || in_.disks[in_.sel_disk as usize].too_small)) {
        in_.sel_disk = -1;
    }
    if in_.sel_disk < 0 {
        for i in 0..in_.ndisks as usize {
            if !in_.disks[i].boot_media && !in_.disks[i].too_small {
                in_.sel_disk = i as i32;
                break;
            }
        }
    }
}

fn account_ok(in_: &ShellInstaller) -> bool {
    in_.display[0] != 0 && valid_username(&in_.user) && valid_hostname(&in_.host) && password_problem(&in_.pw, &in_.pw2).is_none()
}

// ---------------------------------------------------------------- drawing

const STEPS: [&str; 5] = ["Appearance", "Disk", "Account", "Privacy", "Review"];

fn text(a: &[u8]) -> &str {
    core::str::from_utf8(bytes0(a)).unwrap_or("")
}

/// The parts of a wizard page: the tile with the form and, on wide screens, the tile beside it.
struct Page {
    main: Rect,
    side: Option<Rect>,
    pad: i32,
}

impl Page {
    fn x(&self) -> i32 {
        self.main.x + self.pad
    }
    fn w(&self) -> i32 {
        self.main.w - 2 * self.pad
    }
    /// Where the content under the heading starts.
    fn top(&self) -> i32 {
        self.main.y + self.pad + if self.pad < 30 { 56 } else { 74 }
    }
    fn foot(&self) -> i32 {
        self.main.y + self.main.h - self.pad - 40
    }
}

fn open_page(g: &mut G, t: &Theme, card: Rect) -> Page {
    let pad = if card.h < 460 { 20 } else { 32 };
    let side = (card.w >= 780).then(|| Rect::new(card.x, card.y, 280, card.h));
    let main = match side {
        Some(s) => Rect::new(s.x + s.w + 12, card.y, card.w - s.w - 12, card.h),
        None => card,
    };
    if let Some(s) = side {
        stage::tile(g, t, s);
    }
    stage::tile(g, t, main);
    Page { main, side, pad }
}

fn heading(u: &mut UiCtx, g: &mut G, t: &Theme, p: &Page, title: &str, sub: &str) {
    stage::say(u, g, p.x(), p.main.y + p.pad, title, t.text, Face::Mono, 24);
    let sub = fit(Face::Body, 14, sub, p.w());
    stage::say(u, g, p.x(), p.main.y + p.pad + 36, &sub, t.text_dim, Face::Body, 14);
}

/// Back and Continue. `auto`: Continue takes the focus when nothing has it.
fn footer(u: &mut UiCtx, g: &mut G, t: &Theme, p: &Page, ready: bool, auto: bool) -> (bool, bool) {
    let back = stage::button(u, g, t, Rect::new(p.x(), p.foot(), 110, 40), "Back", Kind::Plain, false);
    let kind = if ready { Kind::Primary } else { Kind::Disabled };
    let next = stage::button(u, g, t, Rect::new(p.x() + p.w() - 160, p.foot(), 160, 40), "Continue", kind, auto);
    (back, next)
}

/// The side tile's words: an icon, a title and a few lines.
fn aside(u: &mut UiCtx, g: &mut G, t: &Theme, s: Rect, icon: Icon, title: &str, body: &str) {
    stage::badge(g, Rect::new(s.x + 28, s.y + 30, 64, 64), icon, t.accent);
    stage::say(u, g, s.x + 28, s.y + 116, title, t.text, Face::Mono, 18);
    stage::para(u, g, s.x + 28, s.y + 150, s.w - 56, body, t.text_dim, 14, false);
}

/// Who is being set up: avatar, name and `user@computer`, at the foot of the side tile (or its middle).
fn who(u: &mut UiCtx, g: &mut G, t: &Theme, s: Rect, y: i32, in_: &ShellInstaller) {
    let r = Rect::new(s.x + 20, y, s.w - 40, 76);
    g.round(r, CHIP_RAD + 4, alpha(t.surface_hi, 200));
    stage::avatar(g, t, Rect::new(r.x + 14, r.y + 14, 48, 48), text(&in_.display));
    let name = if in_.display[0] != 0 { text(&in_.display) } else { "Your name" };
    let login = format!("{}@{}", if in_.user[0] != 0 { text(&in_.user) } else { "user" }, text(&in_.host));
    let (name, login) = (fit(Face::Semi, 15, name, r.w - 88), fit(Face::Mono, 12, &login, r.w - 88));
    stage::say(u, g, r.x + 74, r.y + 18, &name, t.text, Face::Semi, 15);
    stage::say(u, g, r.x + 74, r.y + 44, &login, t.text_dim, Face::Mono, 12);
}

/// The chips on the wallpaper: product, progress through the steps, and the state of the network.
fn top_bar(u: &mut UiCtx, g: &mut G, t: &Theme, in_: &ShellInstaller, w: i32) {
    stage::chip(g, t, 12, 12, Icon::Dash, "LoOS Setup", false);
    let (icon, state) = if in_.net_blocked { (Icon::NetworkOff, "Network off") } else { (Icon::Network, "Network on") };
    stage::chip(g, t, w - 12, 12, icon, state, true);
    if in_.page < IP_LOOK || in_.page > IP_REVIEW {
        return;
    }
    let cur = in_.page - IP_LOOK;
    let name = STEPS[cur as usize];
    let dots = 4 * 14 + 30 + 4 * 6;
    let cw = dots + width(Face::Mono, 13, name) + 46;
    let r = Rect::new((w - cw) / 2, 12, cw, 34);
    g.panel(r, 17, alpha(t.surface, 228), true);
    let mut x = r.x + 16;
    for i in 0..STEPS.len() as i32 {
        let sw = if i == cur { 30 } else { 14 };
        let c = if i <= cur { t.accent } else { t.border };
        g.round(Rect::new(x, r.y + 14, sw, 6), 3, if i < cur { alpha(c, 150) } else { c });
        x += sw + 6;
    }
    ui::a11y_register(u, 0, ui::A11Y_PROGRESS, b"Setup step", name.as_bytes(), r, false, false);
    g.text_v(x + 8, r.y + 17, name, t.text, Face::Mono, 13);
}

fn welcome(in_: &mut ShellInstaller, u: &mut UiCtx, g: &mut G, t: &Theme, card: Rect, live: bool) {
    let cw = card.w.min(760);
    let ch = card.h.min(480);
    let c = Rect::new(card.x + (card.w - cw) / 2, card.y + (card.h - ch) / 2, cw, ch);
    stage::tile(g, t, c);
    let mid = c.x + c.w / 2;
    let tall = c.h >= 440;
    let mut y = c.y + if tall { 34 } else { 18 };
    if tall {
        stage::badge(g, Rect::new(mid - 34, y, 68, 68), Icon::Dash, t.accent);
        y += 84;
    }
    stage::say_mid(u, g, mid, y, if live { "Install LoOS" } else { "Welcome to LoOS" }, t.text, Face::Mono, 32);
    y += 48;
    stage::say_mid(
        u,
        g,
        mid,
        y,
        if live { "You are trying LoOS from the installation media. Nothing has been changed yet." } else { "A private, local-only operating system." },
        t.text_dim,
        Face::Body,
        16,
    );
    y += 40;
    const POINTS: [(Icon, &str, &str); 3] = [
        (Icon::NetworkOff, "Offline first", "The network stays off until you allow it."),
        (Icon::Scales, "No telemetry", "Nothing is collected. No cloud account."),
        (Icon::Layers, "Your apps", "Windows and Linux programs run natively."),
    ];
    let pw = (c.w - 48 - 24) / 3;
    let ph = (c.y + c.h - 90 - y).min(150);
    for (i, (icon, title, body)) in POINTS.iter().enumerate() {
        let r = Rect::new(c.x + 24 + i as i32 * (pw + 12), y, pw, ph);
        g.round(r, CHIP_RAD + 4, alpha(t.surface_hi, 190));
        g.icon(Rect::new(r.x + 14, r.y + 14, 24, 24), *icon, t.accent);
        stage::say(u, g, r.x + 14, r.y + 46, title, t.text, Face::Semi, 15);
        if ph >= 110 {
            stage::para(u, g, r.x + 14, r.y + 70, r.w - 24, body, t.text_dim, 13, false);
        }
    }
    let by = c.y + c.h - 68;
    if stage::button(u, g, t, Rect::new(mid - 232, by, 224, 44), "Install LoOS", Kind::Primary, true) {
        in_.page = IP_LOOK;
    }
    let second = if live { "Back to desktop" } else { "Try without installing" };
    if stage::button(u, g, t, Rect::new(mid + 8, by, 224, 44), second, Kind::Plain, false) {
        in_.live_requested = true;
    }
}

/// A small picture of the desktop in `t`'s colours.
fn mini_desktop(g: &mut G, t: &Theme, r: Rect) {
    g.round(r, CHIP_RAD, t.desktop);
    g.round(Rect::new(r.x + 8, r.y + 8, r.w - 16, 10), 5, t.surface_hi);
    g.round(Rect::new(r.x + 14, r.y + 10, 22, 6), 3, t.accent);
    let win = Rect::new(r.x + r.w / 6, r.y + 28, r.w * 2 / 3, r.h - 40);
    g.round(win, 8, t.surface);
    g.border(win, 8, t.border);
    for (i, part) in [5, 7, 4].into_iter().enumerate() {
        let y = win.y + 12 + i as i32 * 12;
        if y + 6 < win.y + win.h - 16 {
            g.round(Rect::new(win.x + 10, y, (win.w - 20) * part / 8, 5), 2, alpha(t.text_dim, 150));
        }
    }
    g.round(Rect::new(win.x + win.w - 42, win.y + win.h - 16, 34, 10), 5, t.accent);
}

fn look(in_: &mut ShellInstaller, u: &mut UiCtx, g: &mut G, t: &Theme, p: &Page) {
    heading(u, g, t, p, "Make it yours", "Pick a mode and an accent colour.");
    let y = p.top();
    let cw = (p.w() - 14) / 2;
    let ch = (p.foot() - y - 80).min(200);
    for (i, name) in ["Dark", "Light"].into_iter().enumerate() {
        let light = i == 1;
        let r = Rect::new(p.x() + i as i32 * (cw + 14), y, cw, ch);
        let h = ui::hit(u, name.as_bytes(), r, ui::A11Y_RADIO, in_.light == light);
        g.round(r, CHIP_RAD + 4, alpha(t.surface_hi, if h.hot { 255 } else { 190 }));
        mini_desktop(g, &stage::theme_for(light, stage::accent(light, in_.accent)), Rect::new(r.x + 10, r.y + 10, r.w - 20, r.h - 44));
        g.text_v(r.x + 16, r.y + r.h - 18, name, t.text, Face::Semi, 14);
        if in_.light == light {
            g.cv().stroke_round(g.clip, r, CHIP_RAD + 4, 2, t.accent);
            g.icon(Rect::new(r.x + r.w - 30, r.y + r.h - 28, 20, 20), Icon::Check, t.accent);
        }
        stage::focus(g, t, r, CHIP_RAD + 4, h.focused);
        if h.clicked {
            in_.light = light;
        }
    }
    let y = y + ch + 20;
    stage::say(u, g, p.x(), y + 8, "Accent", t.text_dim, Face::Body, 14);
    for (i, a) in ACCENTS.iter().enumerate() {
        let r = Rect::new(p.x() + 70 + i as i32 * 46, y, 32, 32);
        let chosen = in_.accent == i as i32;
        let h = ui::hit(u, a.0.as_bytes(), r, ui::A11Y_RADIO, chosen);
        g.round(if h.hot { inset(r, -2) } else { r }, 18, stage::accent(in_.light, i as i32));
        if chosen {
            g.icon(inset(r, 7), Icon::Check, t.surface | 0xFF00_0000);
        }
        stage::focus(g, t, r, 16, h.focused);
        if h.clicked {
            in_.accent = i as i32;
        }
    }
    let (back, next) = footer(u, g, t, p, true, true);
    if back { in_.page = IP_WELCOME; }
    if next {
        refresh_disks(in_);
        in_.page = IP_DISK;
    }
    if let Some(s) = p.side {
        aside(u, g, t, s, Icon::Palette, "Your desktop", "This is how LoOS will look. Settings has many more styles whenever you want a change.");
    }
}

fn usable(d: &InstDisk) -> bool {
    !d.boot_media && !d.too_small
}

fn disk(in_: &mut ShellInstaller, u: &mut UiCtx, g: &mut G, t: &Theme, p: &Page) {
    heading(u, g, t, p, "Choose a disk", "LoOS will be installed on the selected disk.");
    let n = in_.ndisks;
    let cols = if n > 4 { 2 } else { 1 };
    let rows = ((n + cols - 1) / cols).max(1);
    let y0 = p.top();
    let rh = ((p.foot() - 34 - y0) / rows - 8).clamp(34, 66);
    let rw = (p.w() - (cols - 1) * 8) / cols;
    if n == 0 {
        stage::para(u, g, p.x(), y0 + 8, p.w(), "No disks found. Attach a disk (IDE, SATA or NVMe) and restart.", t.danger, 15, false);
    }
    for i in 0..n {
        let d = in_.disks[i as usize];
        let r = Rect::new(p.x() + (i % cols) * (rw + 8), y0 + (i / cols) * (rh + 8), rw, rh);
        let name = text(&d.name);
        let mut size = [0u8; 24];
        util::size(d.bytes, &mut size);
        let size = text(&size);
        let ok = usable(&d);
        let h = ok.then(|| ui::hit(u, name.as_bytes(), r, ui::A11Y_RADIO, in_.sel_disk == i));
        let hot = h.as_ref().is_some_and(|h| h.hot);
        g.round(r, CHIP_RAD + 4, alpha(t.surface_hi, if hot { 255 } else if ok { 190 } else { 90 }));
        let fg = if ok { t.text } else { t.text_dim };
        g.icon(Rect::new(r.x + 14, r.y + r.h / 2 - 14, 28, 28), Icon::Disk, if ok { t.accent } else { t.text_dim });
        let note = if d.boot_media { "Installation media" } else if d.too_small { "Too small (needs 2 GB)" } else if d.model[0] != 0 { text(&d.model) } else { "Unknown model" };
        let two = rh >= 46;
        let ny = if two { r.y + r.h / 2 - 18 } else { r.y + r.h / 2 - 8 };
        let sw = width(Face::Mono, 14, size);
        stage::say(u, g, r.x + 54, ny, &fit(Face::Semi, 15, name, r.w - 100 - sw), fg, Face::Semi, 15);
        if two {
            stage::say(u, g, r.x + 54, ny + 22, &fit(Face::Body, 13, note, r.w - 100 - sw), if d.too_small { t.danger } else { t.text_dim }, Face::Body, 13);
        }
        stage::say(u, g, r.x + r.w - 40 - sw, r.y + r.h / 2 - 7, size, fg, Face::Mono, 14);
        if let Some(h) = h {
            if in_.sel_disk == i {
                g.cv().stroke_round(g.clip, r, CHIP_RAD + 4, 2, t.accent);
                g.icon(Rect::new(r.x + r.w - 28, r.y + r.h / 2 - 9, 18, 18), Icon::Check, t.accent);
            }
            stage::focus(g, t, r, CHIP_RAD + 4, h.focused);
            if h.clicked {
                in_.sel_disk = i;
            }
        }
    }
    stage::say(u, g, p.x(), p.foot() - 28, "Everything on the selected disk will be erased.", t.danger, Face::Body, 14);
    let (back, next) = footer(u, g, t, p, in_.sel_disk >= 0, true);
    if back { in_.page = IP_LOOK; }
    if next { in_.page = IP_ACCOUNT; }
    if let Some(s) = p.side {
        aside(u, g, t, s, Icon::Disk, "Where to install", "LoOS takes the whole disk. Pick one that holds nothing you still need.");
    }
}

/// A labelled field, with a complaint beside the label. True: Enter was pressed in it.
#[allow(clippy::too_many_arguments)]
fn field(u: &mut UiCtx, g: &mut G, t: &Theme, x: i32, y: i32, w: i32, label: &str, buf: &mut [u8], caret: &mut i32, ph: &[u8], password: bool, problem: Option<&str>) -> bool {
    stage::say(u, g, x, y, label, t.text_dim, Face::Body, 13);
    if let Some(p) = problem {
        stage::say(u, g, x + w - width(Face::Body, 13, p), y, p, t.danger, Face::Body, 13);
    }
    let r = Rect::new(x, y + 19, w, 34);
    if password { ui::textfield_password(u, r, buf, caret, ph) } else { ui::textfield(u, r, buf, caret, ph) }
}

fn account(in_: &mut ShellInstaller, u: &mut UiCtx, g: &mut G, t: &Theme, p: &Page) {
    heading(u, g, t, p, "Create your account", "It lives on this computer only. No e-mail, no cloud.");
    let y0 = p.top();
    let step = ((p.foot() - y0 - 34) / 3).clamp(54, 76);
    let half = (p.w() - 16) / 2;
    let x2 = p.x() + half + 16;
    let name_at = Rect::new(p.x(), y0 + 19, half, 34);
    if u.focus == 0 {
        u.focus = ui::textfield_id(b"Ada Lovelace", name_at);
    }
    let before = in_.display;
    let mut enter = field(u, g, t, p.x(), y0, half, "Your name", &mut in_.display, &mut in_.c_display, b"Ada Lovelace", false, None);
    if !eq(&before, &in_.display) && !in_.user_edited {
        in_.user = suggest_username(&in_.display);
        in_.c_user = bytes0(&in_.user).len() as i32;
    }
    let ub = in_.user;
    let bad_user = (in_.user[0] != 0 && !valid_username(&in_.user)).then_some("a-z 0-9 - _ only");
    enter |= field(u, g, t, x2, y0, half, "Username", &mut in_.user, &mut in_.c_user, b"ada", false, bad_user);
    if !eq(&ub, &in_.user) { in_.user_edited = true; }
    let hb = in_.host;
    let bad_host = (in_.host[0] != 0 && !valid_hostname(&in_.host)).then_some("Letters, digits, -");
    enter |= field(u, g, t, p.x(), y0 + step, half, "Computer name", &mut in_.host, &mut in_.c_host, b"loos-pc", false, bad_host);
    if !eq(&hb, &in_.host) { in_.host_edited = true; }
    enter |= field(u, g, t, p.x(), y0 + 2 * step, half, "Password", &mut in_.pw, &mut in_.c_pw, b"At least 8 characters", true, None);
    enter |= field(u, g, t, x2, y0 + 2 * step, half, "Confirm password", &mut in_.pw2, &mut in_.c_pw2, b"Repeat the password", true, None);

    let pw = bytes0(&in_.pw);
    let classes = [pw.iter().any(u8::is_ascii_alphabetic), pw.iter().any(u8::is_ascii_digit), pw.iter().any(|c| !c.is_ascii_alphanumeric())];
    let checks = [
        ("8+ characters", pw.len() >= 8),
        ("Letters with digits or symbols", classes.iter().filter(|&&c| c).count() >= 2),
        ("Passwords match", !pw.is_empty() && pw == bytes0(&in_.pw2)),
    ];
    let cy = y0 + 2 * step + 60;
    let mut x = p.x();
    for (label, ok) in checks {
        let c = if ok { t.success } else { t.text_dim };
        if ok {
            g.icon(Rect::new(x, cy, 14, 14), Icon::Check, c);
        } else {
            g.round(Rect::new(x + 4, cy + 4, 6, 6), 3, c);
        }
        let done = if ok { b"met".as_slice() } else { b"not met" };
        ui::a11y_register(u, 0, ui::A11Y_LABEL, label.as_bytes(), done, Rect::new(x, cy, 14, 14), ok, false);
        g.text(x + 19, cy, label, c, Face::Body, 13);
        x += width(Face::Body, 13, label) + 38;
    }

    let ready = account_ok(in_);
    let (back, next) = footer(u, g, t, p, ready, false);
    if back { in_.page = IP_DISK; }
    if ready && (next || enter) { in_.page = IP_PRIVACY; }
    // drawn after the form, so it shows what was just typed
    if let Some(s) = p.side {
        aside(u, g, t, s, Icon::Focused, "That is you", "The password is stored only as a salted hash and never leaves this computer.");
        who(u, g, t, s, s.y + s.h - 96, in_);
    }
}

/// A row with a title, an explanation and a switch.
fn choice(u: &mut UiCtx, g: &mut G, t: &Theme, r: Rect, icon: Icon, title: &str, body: &str, value: &mut bool) {
    let h = ui::hit(u, title.as_bytes(), r, ui::A11Y_TOGGLE, *value);
    if h.clicked {
        *value = !*value;
    }
    g.round(r, CHIP_RAD + 4, alpha(t.surface_hi, if h.hot { 255 } else { 190 }));
    g.icon(Rect::new(r.x + 16, r.y + 16, 24, 24), icon, t.accent);
    g.text(r.x + 54, r.y + 16, &fit(Face::Semi, 15, title, r.w - 130), t.text, Face::Semi, 15);
    stage::para(u, g, r.x + 54, r.y + 42, r.w - 130, body, t.text_dim, 13, false);
    g.switch(Rect::new(r.x + r.w - 62, r.y + r.h / 2 - 12, 44, 24), *value, t);
    stage::focus(g, t, r, CHIP_RAD + 4, h.focused);
}

fn privacy(in_: &mut ShellInstaller, u: &mut UiCtx, g: &mut G, t: &Theme, p: &Page) {
    heading(u, g, t, p, "Privacy", "LoOS collects nothing. These two choices are yours.");
    let y = p.top();
    let h = ((p.foot() - y - 24) / 2).min(96);
    choice(u, g, t, Rect::new(p.x(), y, p.w(), h), Icon::NetworkOff, "Keep the network off", "Turn it on from the bar whenever you want.", &mut in_.net_blocked);
    choice(u, g, t, Rect::new(p.x(), y + h + 12, p.w(), h), Icon::Reset, "Check for updates", "Off by default. They come from a mirror you choose.", &mut in_.updates);
    let (back, next) = footer(u, g, t, p, true, true);
    if back { in_.page = IP_ACCOUNT; }
    if next { in_.page = IP_REVIEW; }
    if let Some(s) = p.side {
        aside(u, g, t, s, Icon::Scales, "Private by design", "Telemetry, crash uploads and advertising identifiers do not exist in LoOS.");
    }
}

fn begin_install(in_: &mut ShellInstaller) {
    let mut cfg = InstConfig::EMPTY;
    cfg.disk = in_.sel_disk;
    cfg.net_blocked = in_.net_blocked;
    cfg.updates = in_.updates;
    cfg.theme_light = in_.light;
    let mut hex = [0u8; 8];
    crate::theme::format_hex(stage::accent(in_.light, in_.accent), &mut hex);
    cfg.accent_hex = hex;
    put(&mut cfg.display, &in_.display);
    put(&mut cfg.username, &in_.user);
    put(&mut cfg.hostname, &in_.host);
    put(&mut cfg.password, &in_.pw);
    in_.err[0] = 0;
    in_.percent = 0;
    put(&mut in_.msg, b"Preparing");
    let be = unsafe { &*in_.be };
    let ok = match be.begin {
        // SAFETY: backend contract.
        Some(f) => unsafe { f(be.user, &cfg, in_.err.as_mut_ptr() as *mut c_char, in_.err.len()) },
        None => false,
    };
    // wipe the transient config copy
    unsafe { core::ptr::write_volatile(&mut cfg, InstConfig::EMPTY) };
    if ok {
        in_.page = IP_INSTALL;
    } else {
        if in_.err[0] == 0 { put(&mut in_.err, b"The installer could not start."); }
        in_.page = IP_ERROR;
    }
}

fn review(in_: &mut ShellInstaller, u: &mut UiCtx, g: &mut G, t: &Theme, p: &Page) {
    heading(u, g, t, p, "Ready to install", "Nothing has been written yet.");
    let d = (in_.sel_disk >= 0).then(|| in_.disks[in_.sel_disk as usize]);
    let mut size = [0u8; 24];
    if let Some(d) = d { util::size(d.bytes, &mut size); }
    let disk = d.map_or(format!("-"), |d| format!("{}  {}", text(&d.name), text(&size)));
    let rows: [(Icon, &str, alloc::string::String); 6] = [
        (Icon::Disk, "Install on", disk),
        (Icon::Focused, "Account", format!("{} ({})", text(&in_.display), text(&in_.user))),
        (Icon::Processes, "Computer", format!("{}", text(&in_.host))),
        (Icon::Palette, "Appearance", format!("{}, {}", if in_.light { "Light" } else { "Dark" }, ACCENTS[in_.accent as usize % ACCENTS.len()].0)),
        (Icon::Network, "Network", format!("{}", if in_.net_blocked { "Off until you allow it" } else { "On" })),
        (Icon::Reset, "Updates", format!("{}", if in_.updates { "Automatic checks" } else { "Off" })),
    ];
    let y = p.top() - 4;
    let step = ((p.foot() - 30 - y) / rows.len() as i32).min(40);
    for (i, (icon, key, value)) in rows.iter().enumerate() {
        let r = Rect::new(p.x(), y + i as i32 * step, p.w(), step - 3);
        g.round(r, CHIP_RAD.min(r.h / 2), alpha(t.surface_hi, 190));
        g.icon(Rect::new(r.x + 12, r.y + r.h / 2 - 9, 18, 18), *icon, t.accent);
        stage::say(u, g, r.x + 40, r.y + r.h / 2 - 7, key, t.text_dim, Face::Body, 14);
        stage::say(u, g, r.x + 160, r.y + r.h / 2 - 7, &fit(Face::Semi, 14, value, r.w - 172), t.text, Face::Semi, 14);
    }
    let name = d.map_or("the disk", |_| text(&in_.disks[in_.sel_disk as usize].name));
    let warn = format!("All data on {name} will be permanently erased.");
    stage::say(u, g, p.x(), p.foot() - 26, &warn, t.danger, Face::Body, 14);
    // no automatic focus here: Enter pressed on through the earlier pages must not erase a disk
    if stage::button(u, g, t, Rect::new(p.x(), p.foot(), 110, 40), "Back", Kind::Plain, false) {
        in_.page = IP_PRIVACY;
    }
    let go = stage::button(u, g, t, Rect::new(p.x() + p.w() - 240, p.foot(), 240, 40), "Erase disk and install", Kind::Danger, false);
    if let Some(s) = p.side {
        aside(u, g, t, s, Icon::Check, "One last look", "Check the details. You can still go back and change any of them.");
        who(u, g, t, s, s.y + s.h - 96, in_);
    }
    if go {
        begin_install(in_);
    }
}

/// The single tile of the last three pages; returns its middle and top.
fn lone(g: &mut G, t: &Theme, card: Rect) -> (Rect, i32) {
    let (w, h) = (card.w.min(520), card.h.min(400));
    let c = Rect::new(card.x + (card.w - w) / 2, card.y + (card.h - h) / 2, w, h);
    stage::tile(g, t, c);
    (c, c.x + c.w / 2)
}

fn installing(in_: &mut ShellInstaller, u: &mut UiCtx, g: &mut G, t: &Theme, card: Rect) {
    let (c, mid) = lone(g, t, card);
    stage::say_mid(u, g, mid, c.y + 30, "Installing LoOS", t.text, Face::Mono, 24);
    let side = (c.h - 220).clamp(90, 170);
    let ring = Rect::new(mid - side / 2, c.y + 80, side, side);
    g.ring(ring, 12, in_.percent.clamp(0, 100) * 10, t.accent, alpha(t.surface_hi, 255));
    let pct = format!("{}%", in_.percent.clamp(0, 100));
    ui::a11y_register(u, 0, ui::A11Y_PROGRESS, b"progress", pct.as_bytes(), ring, false, false);
    g.text_mid(mid, ring.y + side / 2, &pct, t.text, Face::Mono, 28);
    stage::say_mid(u, g, mid, ring.y + side + 26, &fit(Face::Semi, 15, text(&in_.msg), c.w - 48), t.text, Face::Semi, 15);
    stage::say_mid(u, g, mid, ring.y + side + 56, "Keep the computer powered on.", t.text_dim, Face::Body, 14);
    let be = unsafe { &*in_.be };
    let rc = match be.step {
        // SAFETY: backend contract.
        Some(f) => unsafe {
            f(be.user, &mut in_.percent, in_.msg.as_mut_ptr() as *mut c_char, in_.msg.len(), in_.err.as_mut_ptr() as *mut c_char, in_.err.len())
        },
        None => -1,
    };
    if rc > 0 {
        in_.percent = 100;
        in_.page = IP_DONE;
    } else if rc < 0 {
        if in_.err[0] == 0 { put(&mut in_.err, b"The installation failed."); }
        in_.page = IP_ERROR;
    }
}

fn done(in_: &mut ShellInstaller, u: &mut UiCtx, g: &mut G, t: &Theme, card: Rect) {
    let (c, mid) = lone(g, t, card);
    stage::badge(g, Rect::new(mid - 48, c.y + 32, 96, 96), Icon::Check, t.success);
    stage::say_mid(u, g, mid, c.y + 148, "LoOS is ready", t.text, Face::Mono, 28);
    stage::para(u, g, mid, c.y + 196, c.w - 60, "Remove the installation media, then restart.", t.text, 15, true);
    let line = format!("Sign in as {} with the password you chose.", text(&in_.user));
    stage::para(u, g, mid, c.y + 228, c.w - 60, &line, t.text_dim, 14, true);
    if stage::button(u, g, t, Rect::new(mid - 100, c.y + c.h - 72, 200, 44), "Restart now", Kind::Primary, true) {
        let be = unsafe { &*in_.be };
        if let Some(f) = be.reboot {
            // SAFETY: backend contract.
            unsafe { f(be.user) };
        }
    }
}

fn failed(in_: &mut ShellInstaller, u: &mut UiCtx, g: &mut G, t: &Theme, card: Rect) {
    let (c, mid) = lone(g, t, card);
    stage::badge(g, Rect::new(mid - 48, c.y + 32, 96, 96), Icon::Reset, t.danger);
    stage::say_mid(u, g, mid, c.y + 148, "Installation failed", t.text, Face::Mono, 26);
    let y = c.y + 194;
    let used = stage::para(u, g, mid, y, c.w - 60, text(&in_.err), t.danger, 15, true);
    stage::para(u, g, mid, y + used + 10, c.w - 60, "You can go back and try again.", t.text_dim, 14, true);
    if stage::button(u, g, t, Rect::new(mid - 100, c.y + c.h - 72, 200, 44), "Back to review", Kind::Primary, true) {
        in_.page = IP_REVIEW;
    }
}

pub fn frame(in_: &mut ShellInstaller, u: &mut UiCtx, w: i32, h: i32) {
    frame_mode(in_, u, w, h, false);
}

/// Draws the wizard; `live` means it was opened from the live desktop rather than at boot.
pub fn frame_mode(in_: &mut ShellInstaller, u: &mut UiCtx, w: i32, h: i32, live: bool) {
    in_.stage.theme = stage::theme_for(in_.light, stage::accent(in_.light, in_.accent));
    let t = in_.stage.theme;
    u.theme = &t; // for the text fields; `ui::begin` sets it anew for every frame
    in_.stage.backdrop(u.fb);
    // SAFETY: dropped with this frame.
    let Some(mut g) = (unsafe { in_.stage.g(u) }) else { return };
    let shown = (in_.page, in_.light, in_.accent, in_.sel_disk);
    top_bar(u, &mut g, &t, in_, w);
    let top = 58;
    let (cw, ch) = ((w - 24).min(940), (h - top - 12).min(540));
    // centred on the screen (so the wallpaper's mark stays behind it), but clear of the chips
    let card = Rect::new((w - cw) / 2, ((h - ch) / 2).max(top), cw, ch);
    match in_.page {
        IP_WELCOME => welcome(in_, u, &mut g, &t, card, live),
        IP_INSTALL => installing(in_, u, &mut g, &t, card),
        IP_DONE => done(in_, u, &mut g, &t, card),
        IP_LOOK | IP_DISK | IP_ACCOUNT | IP_PRIVACY | IP_REVIEW => {
            let p = open_page(&mut g, &t, card);
            match in_.page {
                IP_LOOK => look(in_, u, &mut g, &t, &p),
                IP_DISK => disk(in_, u, &mut g, &t, &p),
                IP_ACCOUNT => account(in_, u, &mut g, &t, &p),
                IP_PRIVACY => privacy(in_, u, &mut g, &t, &p),
                _ => review(in_, u, &mut g, &t, &p),
            }
        }
        _ => failed(in_, u, &mut g, &t, card),
    }
    if in_.page != shown.0 {
        u.focus = 0;
    }
    in_.repaint = (in_.page, in_.light, in_.accent, in_.sel_disk) != shown;
}

// ---------------------------------------------------------------- C ABI

#[no_mangle]
pub unsafe extern "C" fn installer_init(in_: *mut ShellInstaller, be: *const ShellInstBackend) {
    if let Some(in_) = unsafe { in_.as_mut() } {
        init(in_, be);
    }
}
#[no_mangle]
pub unsafe extern "C" fn installer_frame(in_: *mut ShellInstaller, u: *mut UiCtx, w: i32, h: i32) {
    if let (Some(in_), Some(u)) = (unsafe { in_.as_mut() }, unsafe { u.as_mut() }) {
        frame(in_, u, w, h);
    }
}
#[no_mangle]
pub unsafe extern "C" fn installer_valid_username(s: *const c_char) -> bool {
    valid_username(unsafe { ffi::c_bytes(s) })
}
#[no_mangle]
pub unsafe extern "C" fn installer_valid_hostname(s: *const c_char) -> bool {
    valid_hostname(unsafe { ffi::c_bytes(s) })
}
#[no_mangle]
pub unsafe extern "C" fn installer_password_problem(pw: *const c_char, pw2: *const c_char) -> *const c_char {
    match password_problem(unsafe { ffi::c_bytes(pw) }, unsafe { ffi::c_bytes(pw2) }) {
        Some(p) => p.as_ptr() as *const c_char,
        None => core::ptr::null(),
    }
}
#[no_mangle]
pub unsafe extern "C" fn installer_suggest_username(display: *const c_char, out: *mut c_char, cap: usize) {
    let u = suggest_username(unsafe { ffi::c_bytes(display) });
    if !out.is_null() && cap > 0 {
        // SAFETY: caller buffer.
        let o = unsafe { core::slice::from_raw_parts_mut(out as *mut u8, cap) };
        put(o, bytes0(&u));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::boxed::Box;
    use core::mem::size_of;

    #[test]
    fn layout_matches_c() {
        assert_eq!(size_of::<InstDisk>(), 96);
        assert_eq!(size_of::<InstConfig>(), 192);
        assert_eq!(size_of::<ShellInstBackend>(), 40);
    }

    #[test]
    fn validation_rules() {
        assert!(valid_username(b"ada"));
        assert!(valid_username(b"ada-1_2"));
        assert!(!valid_username(b"Ada"));
        assert!(!valid_username(b"1ada"));
        assert!(!valid_username(b"root"));
        assert!(valid_hostname(b"loos-pc"));
        assert!(!valid_hostname(b"-pc"));
        assert!(!valid_hostname(b"pc-"));
        assert_eq!(password_problem(b"short", b"short"), Some(&b"Use at least 8 characters."[..]));
        assert_eq!(password_problem(b"longenough1", b"other"), Some(&b"The passwords do not match."[..]));
        assert_eq!(password_problem(b"aaaaaaaa", b"aaaaaaaa"), Some(&b"Mix letters with digits or symbols."[..]));
        assert!(password_problem(b"longenough1", b"longenough1").is_none());
    }

    #[test]
    fn suggests_a_login_name() {
        let u = suggest_username(b"Ada Lovelace");
        assert_eq!(bytes0(&u), b"ada");
        let u = suggest_username(b"  Grace M. Hopper");
        assert_eq!(bytes0(&u), b"grace");
        assert!(valid_username(bytes0(&u)));
    }

    #[test]
    fn init_defaults_private_and_hostname() {
        let in_ = Box::leak(Box::new(unsafe { core::mem::zeroed::<ShellInstaller>() }));
        init(in_, core::ptr::null());
        assert_eq!(in_.page, IP_WELCOME);
        assert_eq!(in_.sel_disk, -1);
        assert!(in_.net_blocked);
        assert_eq!(bytes0(&in_.host), b"loos-pc");
        assert_eq!(in_.c_host, 8);
    }
}
