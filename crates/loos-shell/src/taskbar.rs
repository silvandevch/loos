//! Taskbar, tray, Quick Settings and calendar flyouts (C `taskbar.c`).
#![allow(missing_docs)]

use crate::compositor::{
    Compositor, KEY_ALT, KEY_ESC, KEY_SUPER, MOD_ALT, SHELL_MAX_WINDOWS, WF_MINIMIZED,
    WF_NOTASKBAR, WF_STICKY, WF_VISIBLE,
};
use crate::draw::{mix, Rect};
use crate::ffi::{self, Fb};
use crate::font::ShellFont;
use crate::font_data;
use crate::launcher::{self, ShellLauncher};
use crate::text;
use core::ffi::{c_char, c_void};

const START_W: i32 = 40;
const BTN_ICON: i32 = 44;
/// Room the tray may take (LED, NET, speaker, battery, bell, clock).
const TRAY_W: i32 = 262;

const QS_W: i32 = 360;
const QS_H: i32 = 300;
const CAL_W: i32 = 300;
const CAL_H: i32 = 290;

pub const NET_IDLE: i32 = 0;
pub const NET_ACTIVE: i32 = 1;
pub const NET_BLOCKED: i32 = 2;

pub const QS_NET: i32 = 0;
pub const QS_DARK: i32 = 1;
pub const QS_LARGE: i32 = 2;
pub const QS_CENTER: i32 = 3;
pub const QS_LABELS: i32 = 4;
pub const QS_MOTION: i32 = 5;
pub const QS_ACCENT: i32 = 6;
pub const QS_OPACITY: i32 = 7;
pub const QS_SETTINGS: i32 = 8;
/// Volume slider: value 0..=100.
pub const QS_VOLUME: i32 = 9;
/// Mute button: value 1 mute, 0 unmute.
pub const QS_MUTE: i32 = 10;
/// Brightness slider: value 10..=100.
pub const QS_BRIGHTNESS: i32 = 11;

#[no_mangle]
pub static mut shell_taskbar_h: i32 = 48;

pub fn taskbar_h() -> i32 {
    // SAFETY: single-threaded shell; the global is only set by taskbar_configure.
    unsafe { shell_taskbar_h }
}
fn set_taskbar_h(v: i32) {
    // SAFETY: as above.
    unsafe { shell_taskbar_h = v };
}

pub type QuickFn = unsafe extern "C" fn(i32, u32, *mut c_void);
pub type NetToggleFn = unsafe extern "C" fn(bool, *mut c_void);

/// C `shell_taskbar`.
#[repr(C)]
#[allow(missing_docs)]
pub struct ShellTaskbar {
    pub comp: *mut Compositor,
    pub launcher: *mut ShellLauncher,
    pub hover_btn: i32,
    pub net_sockets: i32,
    pub net_hard_off: bool,
    pub hour: i32,
    pub minute: i32,
    pub day: i32,
    pub month: i32,
    pub year: i32,
    pub flyout: i32,
    pub size: i32,
    pub on_quick: Option<QuickFn>,
    pub centered: bool,
    pub labels: bool,
    pub top: bool,
    pub on_net_toggle: Option<NetToggleFn>,
    pub user: *mut c_void,
    /// Alt+Tab ([`crate::switcher`]).
    pub sw: crate::switcher::Switcher,
    /// Pinned apps, in taskbar order (filled by the host from `taskbar.pins`).
    pub pins: [Pin; MAX_PINS],
    pub npins: i32,
    /// The shell's context menu ([`crate::menu`]): taskbar buttons, desktop, title bars, Files. Drawn by this overlay.
    pub menu: crate::menu::Menu,
    /// A pick from a menu the host opened (kind, target, code); kind 0 = none. Taken by the host.
    pub picked: (u8, i32, u16),
    /// Pin (true) or unpin the app with this window owner (host callback; it rewrites `taskbar.pins`).
    pub on_pin: Option<PinFn>,
    /// Tray: audio output present, its volume (0..=100) and mute.
    pub audio: bool,
    pub volume: i32,
    pub muted: bool,
    /// Tray: a battery, its charge (%), charging, minutes left (-1 unknown).
    pub battery: bool,
    pub bat_pct: i32,
    pub bat_charging: bool,
    pub bat_min: i32,
    /// The volume slider is being dragged.
    pub vol_drag: bool,
    /// Screen brightness (10..=100) and its slider being dragged.
    pub brightness: i32,
    pub bri_drag: bool,
    /// Hover previews of a button's windows ([`crate::preview`]).
    pub pv: crate::preview::Preview,
    /// `ui.taskbar.style` ([`crate::bar`]): 0 is this classic bar, anything else the chip bar.
    pub style: i32,
    /// Applets, dash, quick settings and widgets. `None` until the config is read.
    pub ui: Option<alloc::boxed::Box<crate::bar::Ui>>,
}

pub const MAX_PINS: usize = 10;
pub type PinFn = unsafe extern "C" fn(owner: u32, pin: bool, user: *mut c_void);

/// A pinned app: what Start would open (`target`) and the window owner its windows carry.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct Pin {
    pub name: [u8; 48],
    pub target: [u8; 128],
    pub owner: u32,
}

impl Pin {
    pub const EMPTY: Self = Self { name: [0; 48], target: [0; 128], owner: 0 };
}

/// Window owners from here up are app identities shared by all windows of one program (built-in apps use 100..):
/// their windows share one taskbar button. Below it every window has its own.
pub const OWNER_APP_MIN: u32 = 100;
const OWNER_SOLO: u32 = 0x8000_0000;

/// One taskbar button: a pinned app and/or a group of windows of one app.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Btn {
    /// Index in `pins`, or -1.
    pub pin: i32,
    pub owner: u32,
    /// The group's most recently used window (0: a pinned app that is not running).
    pub win: i32,
    pub count: i32,
}

fn group_key(w: &crate::compositor::Window) -> u32 {
    if w.owner >= OWNER_APP_MIN && w.owner < OWNER_SOLO { w.owner } else { OWNER_SOLO | w.id as u32 }
}

/// Pins first (in pin order), then the other running apps in the order they started.
pub fn buttons(t: &ShellTaskbar, c: &Compositor) -> alloc::vec::Vec<Btn> {
    let mut v: alloc::vec::Vec<Btn> =
        (0..t.npins.clamp(0, MAX_PINS as i32)).map(|i| Btn { pin: i, owner: t.pins[i as usize].owner, win: 0, count: 0 }).collect();
    for &id in collect(c).iter().filter(|&&id| id != 0) {
        let Some(w) = c.get(id) else { continue };
        let key = group_key(w);
        match v.iter_mut().find(|b| b.owner == key) {
            Some(b) => {
                b.count += 1;
                if b.win == 0 || c.get(b.win).map_or(true, |o| o.used < w.used) {
                    b.win = id;
                }
            }
            None => v.push(Btn { pin: -1, owner: key, win: id, count: 1 }),
        }
    }
    v
}

pub fn group_windows_pub(c: &Compositor, owner: u32) -> alloc::vec::Vec<i32> {
    group_windows(c, owner)
}
fn group_windows(c: &Compositor, owner: u32) -> alloc::vec::Vec<i32> {
    collect(c).iter().copied().filter(|&id| id != 0 && c.get(id).is_some_and(|w| group_key(w) == owner)).collect()
}

fn launch_pin(t: &ShellTaskbar, pin: i32) {
    if t.launcher.is_null() || pin < 0 {
        return;
    }
    let l = unsafe { &*t.launcher };
    let p = &t.pins[pin as usize];
    let mut it = crate::inventory::ShellItem::EMPTY;
    it.name = p.name;
    it.target = p.target;
    it.kind = crate::inventory::ITEM_APP;
    if let Some(f) = l.launch {
        // SAFETY: the launcher's host callback with its own user pointer.
        unsafe { f(&it, l.user) };
    }
}

/// Left click: start a pinned app, switch to (or minimize) a single window, cycle through a group.
pub fn click_button(t: &mut ShellTaskbar, c: &mut Compositor, b: Btn) {
    if b.count == 0 {
        launch_pin(t, b.pin);
    } else if b.count == 1 {
        activate_window(c, b.win);
    } else {
        let ws = group_windows(c, b.owner);
        match ws.iter().position(|&id| id == c.focus) {
            Some(i) => {
                let next = ws[(i + 1) % ws.len()];
                c.restore(next);
                c.raise(next);
            }
            None => {
                c.restore(b.win);
                c.raise(b.win);
            }
        }
    }
    c.damage_all();
}

pub const MI_OPEN: u8 = 1;
pub const MI_CLOSE: u8 = 2;
pub const MI_PIN: u8 = 3;
pub const MI_UNPIN: u8 = 4;

/// The button's menu (jump list): its actions, top to bottom.
pub fn menu_items(b: &Btn) -> alloc::vec::Vec<(u8, &'static [u8])> {
    let mut v = alloc::vec::Vec::new();
    v.push((MI_OPEN, if b.count == 0 { &b"Open\0"[..] } else { b"New window\0" }));
    if b.pin >= 0 {
        v.push((MI_UNPIN, &b"Unpin from taskbar\0"[..]));
    } else if b.owner < OWNER_SOLO {
        v.push((MI_PIN, &b"Pin to taskbar\0"[..]));
    }
    if b.count == 1 {
        v.push((MI_CLOSE, &b"Close window\0"[..]));
    } else if b.count > 1 {
        v.push((MI_CLOSE, &b"Close all windows\0"[..]));
    }
    if b.pin < 0 {
        v.remove(0); // only pinned apps know how to start another copy
    }
    v
}

pub(crate) fn open_button_menu(t: &mut ShellTaskbar, c: &Compositor, i: i32) {
    let Some(b) = buttons(t, c).get(i as usize).copied() else { return };
    let items: alloc::vec::Vec<(u16, &[u8], u8)> = menu_items(&b).iter().map(|&(code, l)| (code as u16, l, 0)).collect();
    let br = button_rect(t, c, i);
    let screen = Rect::new(0, 0, c.lw(), c.lh());
    let x = br.x + br.w / 2 - crate::menu::W / 2;
    if br.y < c.lh() / 2 {
        crate::menu::open(&mut t.menu, crate::menu::KIND_TASKBAR, i, x, br.y + br.h + 8, &items, screen);
    } else {
        crate::menu::open_above(&mut t.menu, crate::menu::KIND_TASKBAR, i, x, br.y - 8, &items, screen);
    }
}

/// A menu result: taskbar picks are handled here, others are left in `picked` for the host. Hover, keys and closing
/// repaint only the menu's area; whatever a pick changes repaints itself.
pub(crate) fn menu_result(t: &mut ShellTaskbar, c: &mut Compositor, hit: crate::menu::Hit) -> bool {
    use crate::menu::Hit;
    if hit == Hit::None {
        return false;
    }
    c.damage_logical(crate::menu::grown(crate::menu::rect(&t.menu)));
    match hit {
        Hit::None => {}
        Hit::Used => {}
        Hit::Picked(crate::menu::KIND_TASKBAR, i, code) => {
            if let Some(b) = buttons(t, c).get(i as usize).copied() {
                menu_pick(t, c, b, code as u8);
            }
        }
        Hit::Picked(crate::menu::KIND_APPLET, i, code) => crate::bar::menu_pick(t, c, i, code),
        Hit::Picked(k, target, code) => t.picked = (k, target, code),
    }
    true
}

fn menu_pick(t: &mut ShellTaskbar, c: &mut Compositor, b: Btn, item: u8) {
    match item {
        MI_OPEN => launch_pin(t, b.pin),
        MI_CLOSE => {
            for id in group_windows(c, b.owner) {
                c.request_close(id);
            }
        }
        MI_PIN | MI_UNPIN => {
            if let Some(f) = t.on_pin {
                // SAFETY: host callback installed with a matching user pointer.
                unsafe { f(b.owner, item == MI_PIN, t.user) };
            }
        }
        _ => {}
    }
    c.damage_all();
}


impl ShellTaskbar {
    pub const EMPTY: Self = Self {
        comp: core::ptr::null_mut(),
        launcher: core::ptr::null_mut(),
        hover_btn: -1,
        net_sockets: 0,
        net_hard_off: false,
        hour: 0,
        minute: 0,
        day: 0,
        month: 0,
        year: 0,
        flyout: 0,
        size: 0,
        on_quick: None,
        centered: false,
        labels: false,
        top: false,
        on_net_toggle: None,
        user: core::ptr::null_mut(),
        sw: crate::switcher::Switcher::EMPTY,
        pins: [Pin::EMPTY; MAX_PINS],
        npins: 0,
        menu: crate::menu::Menu::EMPTY,
        picked: (0, 0, 0),
        on_pin: None,
        audio: false,
        volume: 0,
        muted: false,
        battery: false,
        bat_pct: 0,
        bat_charging: false,
        bat_min: -1,
        vol_drag: false,
        brightness: 100,
        bri_drag: false,
        pv: crate::preview::Preview::EMPTY,
        style: 0,
        ui: None,
    };
}

fn comp<'a>(t: &ShellTaskbar) -> Option<&'a mut Compositor> {
    if t.comp.is_null() { None } else { Some(unsafe { &mut *t.comp }) }
}

pub fn init(t: &mut ShellTaskbar, c: *mut Compositor, l: *mut ShellLauncher) {
    *t = ShellTaskbar::EMPTY;
    t.comp = c;
    t.launcher = l;
    t.hover_btn = -1;
    if let Some(c) = comp(t) {
        c.taskbar = t as *mut ShellTaskbar as *mut c_void;
        c.add_overlay(overlay, t as *mut ShellTaskbar as *mut c_void);
    }
    configure(t, true, false, false, 1);
}

pub fn configure(t: &mut ShellTaskbar, centered: bool, labels: bool, top: bool, size: i32) {
    t.centered = centered;
    t.labels = labels;
    t.top = top;
    t.size = if !(0..=2).contains(&size) { 1 } else { size };
    let (over, under) = if t.style != 0 { crate::bar::reserves(t) } else if top { (40 + 8 * t.size, 0) } else { (0, 40 + 8 * t.size) };
    set_taskbar_h(over + under);
    let Some(c) = comp(t) else { return };
    let dev = |v: i32| v * c.scale_pct as i32 / 100;
    let area = Rect::new(0, dev(over), c.screen_w, c.screen_h - dev(over) - dev(under));
    c.bottom_reserve = under;
    c.top_reserve = over;
    c.set_work_area(area);
    c.damage_all();
}

/// The screen without the bar (and dock), logical px.
pub fn free(c: &Compositor) -> Rect {
    Rect::new(0, c.top_reserve, c.lw(), c.lh() - c.top_reserve - c.bottom_reserve)
}

/// The launcher (Start, or the dash's search).
pub(crate) fn start<'a>(t: &ShellTaskbar) -> Option<&'a mut ShellLauncher> {
    // SAFETY: the launcher is another field of the desktop; it is only touched from these event handlers.
    unsafe { t.launcher.as_mut() }
}
pub(crate) fn start_ref(t: &ShellTaskbar) -> Option<&ShellLauncher> {
    // SAFETY: as above.
    unsafe { t.launcher.as_ref() }
}
pub(crate) fn start_open(t: &ShellTaskbar) -> bool {
    start_ref(t).is_some_and(|l| l.open)
}
/// The dash is open: it hides every window.
pub(crate) fn dash_covers(c: &Compositor) -> bool {
    chips(c).is_some_and(start_open)
}
fn chips(c: &Compositor) -> Option<&ShellTaskbar> {
    // SAFETY: `init` stored the taskbar that lives beside the compositor.
    unsafe { (c.taskbar as *const ShellTaskbar).as_ref() }.filter(|t| t.style != 0)
}

/// The bar (the dock when the chip bar is split in two).
pub fn rect(c: &Compositor) -> Rect {
    if let Some(t) = chips(c) {
        return crate::bar::layout(t, c).bars[0];
    }
    let top = if c.taskbar.is_null() { false } else { unsafe { (*(c.taskbar as *const ShellTaskbar)).top } };
    Rect::new(0, if top { 0 } else { c.lh() - taskbar_h() }, c.lw(), taskbar_h())
}

fn dirty(t: &mut ShellTaskbar) {
    if let Some(c) = comp(t) {
        damage(t, c);
    }
}
fn dirty_values(t: &mut ShellTaskbar) {
    if let Some(c) = comp(t) {
        damage_values(t, c);
    }
}
/// Repaints the bar, and what else shows its values: the open panel, the widgets and the dash.
pub fn damage(t: &ShellTaskbar, c: &mut Compositor) {
    if t.style == 0 {
        c.damage_logical(rect(c));
    } else {
        crate::bar::damage(t, c);
    }
}
pub fn damage_values(t: &ShellTaskbar, c: &mut Compositor) {
    damage(t, c);
    c.damage_logical(flyout_rect(t, c));
    if let Some(u) = t.ui.as_deref() {
        for w in &u.widgets {
            let r = crate::applets::widget_rect(c, w);
            c.damage_logical(r);
        }
    }
    if t.style != 0 && start_open(t) {
        c.damage_all();
    }
}

pub fn set_time(t: &mut ShellTaskbar, h: i32, m: i32) {
    if t.hour != h || t.minute != m {
        t.hour = h;
        t.minute = m;
        dirty_values(t);
    }
}
pub fn set_date(t: &mut ShellTaskbar, d: i32, m: i32, y: i32) {
    if t.day != d || t.month != m || t.year != y {
        t.day = d;
        t.month = m;
        t.year = y;
        dirty_values(t);
    }
}
pub fn set_net(t: &mut ShellTaskbar, sockets: i32) {
    if t.net_sockets != sockets {
        t.net_sockets = sockets;
        dirty_values(t);
    }
}
pub fn net_state(t: &ShellTaskbar) -> i32 {
    if t.net_hard_off {
        return NET_BLOCKED;
    }
    if t.net_sockets > 0 { NET_ACTIVE } else { NET_IDLE }
}

pub(crate) fn collect(c: &Compositor) -> [i32; SHELL_MAX_WINDOWS] {
    let mut ids = [0i32; SHELL_MAX_WINDOWS];
    let mut n = 0usize;
    for i in 0..SHELL_MAX_WINDOWS {
        let w = &c.win[i];
        if w.id == 0 || (w.flags & WF_VISIBLE) == 0 || (w.flags & WF_NOTASKBAR) != 0 {
            continue;
        }
        if (w.flags & WF_STICKY) == 0 && w.desktop != c.cur_desktop {
            continue;
        }
        let max = SHELL_MAX_WINDOWS;
        let mut pos = if n < max { n } else { max - 1 };
        if n < max {
            n += 1;
        }
        while pos > 0 && ids[pos - 1] > w.id {
            ids[pos] = ids[pos - 1];
            pos -= 1;
        }
        ids[pos] = w.id;
    }
    ids
}

pub fn button_count(t: &ShellTaskbar, c: &Compositor) -> i32 {
    buttons(t, c).len() as i32
}
/// The window a button stands for (its group's most recent one; 0 for a pinned app that is not running).
pub fn button_window(t: &ShellTaskbar, c: &Compositor, index: i32) -> i32 {
    buttons(t, c).get(index as usize).map_or(0, |b| b.win)
}

fn button_w(t: &ShellTaskbar, c: &Compositor, n: i32) -> i32 {
    if !t.labels {
        return BTN_ICON;
    }
    let avail = c.lw() - TRAY_W - 16 - START_W - 8;
    let w = if n != 0 { avail / n - 4 } else { 180 };
    if w > 180 { 180 } else if w < BTN_ICON { BTN_ICON } else { w }
}
fn group_x(t: &ShellTaskbar, c: &Compositor) -> i32 {
    let n = button_count(t, c);
    let w = button_w(t, c, n);
    let total = START_W + 4 + n * (w + 4);
    let x = if t.centered { (c.lw() - total) / 2 } else { 8 };
    if x < 8 { 8 } else { x }
}
pub fn button_rect(t: &ShellTaskbar, c: &Compositor, index: i32) -> Rect {
    if t.style != 0 {
        return crate::bar::button_rect(t, c, index);
    }
    let n = button_count(t, c);
    let w = button_w(t, c, n);
    let bar = rect(c);
    Rect::new(group_x(t, c) + START_W + 4 + index * (w + 4), bar.y + 4, w, taskbar_h() - 8)
}

fn start_rect(c: &Compositor) -> Rect {
    if let Some(t) = chips(c) {
        return crate::bar::slot(t, c, crate::applets::Ap::Dash);
    }
    let b = rect(c);
    let x = if c.taskbar.is_null() { 8 } else { group_x(unsafe { &*(c.taskbar as *const ShellTaskbar) }, c) };
    Rect::new(x, b.y + 4, START_W, taskbar_h() - 8)
}
pub fn start_rect_pub(c: &Compositor) -> Rect {
    start_rect(c)
}
/// Tray layout, right to left: clock, bell, battery (only with one), speaker, NET, LED.
struct Tray {
    led: Rect,
    net: Rect,
    speaker: Rect,
    battery: Option<Rect>,
    bell: Rect,
}
fn tray(c: &Compositor) -> Tray {
    let b = rect(c);
    let bat = !c.taskbar.is_null() && unsafe { (*(c.taskbar as *const ShellTaskbar)).battery };
    let icon = |x: i32| Rect::new(x, b.y + (taskbar_h() - 28) / 2, 28, 28);
    let bell = icon(c.lw() - 76 - 34);
    let battery = bat.then(|| icon(bell.x - 30));
    let speaker = icon(battery.map_or(bell.x, |r| r.x) - 30);
    let net = Rect::new(speaker.x - 46, b.y + 10, 40, taskbar_h() - 20);
    Tray { led: Rect::new(net.x - 18, b.y + taskbar_h() / 2 - 5, 10, 10), net, speaker, battery, bell }
}
fn net_toggle_rect(c: &Compositor) -> Rect {
    tray(c).net
}
/// The notification bell; empty when the chip bar has none ([`crate::notify`] handles it, and draws the classic one).
pub fn bell_rect(c: &Compositor) -> Rect {
    if let Some(t) = chips(c) {
        return crate::bar::slot(t, c, crate::applets::Ap::Bell);
    }
    tray(c).bell
}
fn clock_rect(c: &Compositor) -> Rect {
    let b = rect(c);
    Rect::new(c.lw() - 76, b.y + 4, 66, taskbar_h() - 8)
}
/// Show desktop: the sliver at the far right edge, as on Windows (pointer slammed into the corner hits it).
fn peek_rect(c: &Compositor) -> Rect {
    let b = rect(c);
    Rect::new(c.lw() - 8, b.y, 8, taskbar_h())
}
fn led_rect(c: &Compositor) -> Rect {
    tray(c).led
}

fn contains(r: Rect, x: i32, y: i32) -> bool {
    x >= r.x && y >= r.y && x < r.x + r.w && y < r.y + r.h
}

fn hit_button(t: &ShellTaskbar, c: &Compositor, x: i32, y: i32) -> i32 {
    if contains(start_rect(c), x, y) {
        return 0;
    }
    if contains(net_toggle_rect(c), x, y) {
        return -2;
    }
    if contains(led_rect(c), x, y) {
        return -3;
    }
    if contains(clock_rect(c), x, y) {
        return -4;
    }
    if contains(peek_rect(c), x, y) {
        return -5;
    }
    let tr = tray(c);
    if contains(tr.speaker, x, y) || tr.battery.is_some_and(|r| contains(r, x, y)) {
        return -6; // speaker and battery open Quick Settings, as on Windows
    }
    let n = button_count(t, c);
    for i in 0..n {
        if contains(button_rect(t, c, i), x, y) {
            return 1 + i;
        }
    }
    -1
}

fn activate_window(c: &mut Compositor, id: i32) {
    let Some(w) = c.get(id).copied() else { return };
    if (w.flags & WF_MINIMIZED) != 0 {
        c.restore(id);
    } else if c.focus == id {
        c.minimize(id);
    } else {
        c.raise(id);
        c.focus(id);
    }
}

const QS_ACCENTS: [u32; 8] = [0xFF3B_82F6, 0xFF8B_5CF6, 0xFFEC_4899, 0xFFEF_4444, 0xFFF5_9E0B, 0xFF10_B981, 0xFF06_B6D4, 0xFF64_748B];
const QS_OPAC: [i32; 4] = [60, 80, 92, 100];
const QS_NAME: [&[u8]; 6] = [b"Network\0", b"Dark mode\0", b"Large text\0", b"Centered\0", b"Titles\0", b"Less motion\0"];

pub fn flyout_rect(t: &ShellTaskbar, c: &Compositor) -> Rect {
    if t.flyout == 0 {
        return Rect::new(0, 0, 0, 0);
    }
    let (w, h) = if t.flyout != 1 { (CAL_W, CAL_H) } else if t.style != 0 { crate::quick::size(t, c) } else { (QS_W, qs_h(t)) };
    if t.style != 0 {
        let f = free(c);
        let y = if crate::bar::panels_at_top(t) { f.y + 10 } else { f.y + f.h - 10 - h };
        return Rect::new(f.x + f.w - w - 10, y.max(4), w, h);
    }
    Rect::new(c.lw() - w - 12, if t.top { taskbar_h() + 12 } else { c.lh() - taskbar_h() - 12 - h }, w, h)
}

fn qs_state(t: &ShellTaskbar, c: &Compositor, i: i32) -> bool {
    let th = &c.theme;
    let lum = ((th.surface >> 16) & 255) + ((th.surface >> 8) & 255) + (th.surface & 255);
    match i {
        0 => !t.net_hard_off,
        1 => lum < 384,
        2 => c.scale_pct >= 150,
        3 => t.centered,
        4 => t.labels,
        _ => c.reduce_motion,
    }
}
/// Quick Settings grows a volume row, and a battery line when there is one.
fn qs_h(t: &ShellTaskbar) -> i32 {
    QS_H + 52 + BRI_ROW + if t.battery { 30 } else { 0 }
}
fn qs_mute() -> Rect {
    Rect::new(14, QS_H, 34, 34)
}
fn qs_slider() -> Rect {
    Rect::new(60, QS_H + 8, QS_W - 60 - 60, 18)
}
const BRI_ROW: i32 = 44;
fn qs_bright_icon() -> Rect {
    Rect::new(14, QS_H + BRI_ROW, 34, 34)
}
fn qs_bright_slider() -> Rect {
    Rect::new(60, QS_H + BRI_ROW + 8, QS_W - 60 - 60, 18)
}
/// The brightness the slider gives at `x` (it never goes fully dark).
fn bright_value(x: i32) -> i32 {
    slider_value(x).max(10)
}

/// A sun: a disc with eight rays, for brightness.
pub fn draw_sun(fb: *mut Fb, clip: Rect, r: Rect, col: u32) {
    let (cx, cy) = (r.x + r.w / 2, r.y + r.h / 2);
    let rad = r.w.min(r.h) / 5;
    unsafe { ffi::fb_fill_circle(fb, clip, cx, cy, rad, col) };
    const D: [(i32, i32); 8] = [(10, 0), (7, 7), (0, 10), (-7, 7), (-10, 0), (-7, -7), (0, -10), (7, -7)];
    let (a, b) = (rad + r.w / 10, rad + r.w / 4);
    for (dx, dy) in D {
        for k in a..=b {
            let (x, y) = (cx + dx * k / 10, cy + dy * k / 10);
            unsafe { ffi::fb_fill(fb, clip, Rect::new(x - 1, y - 1, 2, 2), col) };
        }
    }
}

/// A slider track with its filled part and knob (Quick Settings).
fn draw_slider(fb: *mut Fb, clip: Rect, sl: Rect, v: i32, on: u32, th: &crate::draw::Theme, knob_hole: u32) {
    let track = Rect::new(sl.x, sl.y + sl.h / 2 - 2, sl.w, 4);
    let kx = sl.x + sl.w * v.clamp(0, 100) / 100;
    unsafe {
        ffi::fb_fill_round(fb, clip, track, 2, (th.text & 0x00FF_FFFF) | 0x3000_0000);
        ffi::fb_fill_round(fb, clip, Rect::new(sl.x, track.y, kx - sl.x, 4), 2, on);
        ffi::fb_fill_round(fb, clip, Rect::new(kx - 8, sl.y + sl.h / 2 - 8, 16, 16), 8, on);
        ffi::fb_fill_round(fb, clip, Rect::new(kx - 4, sl.y + sl.h / 2 - 4, 8, 8), 4, knob_hole);
    }
}

fn slider_value(x: i32) -> i32 {
    let s = qs_slider();
    ((x - s.x) * 100 / s.w.max(1)).clamp(0, 100)
}
fn qs_tile(i: i32) -> Rect {
    Rect::new(16 + (i % 3) * 112, 16 + (i / 3) * 72, 104, 64)
}
fn qs_swatch(i: i32) -> Rect {
    Rect::new(16 + i * 41, 196, 32, 32)
}
fn qs_opac_btn(i: i32) -> Rect {
    Rect::new(16 + i * 82, 252, 76, 30)
}

fn flyout_click(t: &mut ShellTaskbar, c: &mut Compositor, x: i32, y: i32) {
    if t.flyout != 1 {
        return;
    }
    let Some(quick) = t.on_quick else { return };
    let act = [QS_NET, QS_DARK, QS_LARGE, QS_CENTER, QS_LABELS, QS_MOTION];
    for i in 0..6 {
        if contains(qs_tile(i), x, y) {
            // SAFETY: host callback installed with a matching user pointer.
            unsafe { quick(act[i as usize], 0, t.user) };
        }
    }
    for i in 0..8 {
        if contains(qs_swatch(i), x, y) {
            // SAFETY: as above.
            unsafe { quick(QS_ACCENT, QS_ACCENTS[i as usize], t.user) };
        }
    }
    for i in 0..4 {
        if contains(qs_opac_btn(i), x, y) {
            // SAFETY: as above.
            unsafe { quick(QS_OPACITY, QS_OPAC[i as usize] as u32, t.user) };
        }
    }
    if contains(qs_mute(), x, y) {
        // SAFETY: as above.
        unsafe { quick(QS_MUTE, !t.muted as u32, t.user) };
    }
    let sl = qs_slider();
    if contains(Rect::new(sl.x - 8, sl.y - 8, sl.w + 16, sl.h + 16), x, y) {
        t.vol_drag = true;
        // SAFETY: as above.
        unsafe { quick(QS_VOLUME, slider_value(x) as u32, t.user) };
    }
    let bs = qs_bright_slider();
    if contains(Rect::new(bs.x - 8, bs.y - 8, bs.w + 16, bs.h + 16), x, y) {
        t.bri_drag = true;
        // SAFETY: as above.
        unsafe { quick(QS_BRIGHTNESS, bright_value(x) as u32, t.user) };
    }
    if contains(Rect::new(QS_W - 100, 160, 84, 24), x, y) {
        t.flyout = 0;
        // SAFETY: as above.
        unsafe { quick(QS_SETTINGS, 0, t.user) };
    }
    c.damage_all();
}

pub fn days_in(m: i32, y: i32) -> i32 {
    let d = [31, 28, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31];
    if m == 2 && ((y % 4 == 0 && y % 100 != 0) || y % 400 == 0) { 29 } else { d[((m - 1) % 12) as usize] }
}
/// 0 = Monday.
pub fn weekday(y: i32, m: i32, d: i32) -> i32 {
    let k = [0, 3, 2, 5, 0, 3, 5, 1, 4, 6, 2, 4];
    let y = if m < 3 { y - 1 } else { y };
    (y + y / 4 - y / 100 + y / 400 + k[((m - 1) % 12) as usize] + d + 6) % 7
}

pub(crate) fn text(fb: *mut Fb, clip: Rect, x: i32, y: i32, s: &[u8], col: u32) {
    unsafe { ffi::fb_text(fb, clip, x, y, s.as_ptr() as *const c_char, col) };
}
fn text_ex(fb: *mut Fb, clip: Rect, x: i32, y: i32, s: &[u8], col: u32, f: ShellFont) {
    unsafe { ffi::fb_text_ex(fb, clip, x, y, s.as_ptr() as *const c_char, col, f) };
}
fn width(f: ShellFont, s: &[u8]) -> i32 {
    unsafe { ffi::shell_text_width_ex(s.as_ptr() as *const c_char, f) }
}
fn reg(size: i32) -> ShellFont {
    ShellFont { face: core::ptr::addr_of!(font_data::loos_font_regular), size }
}
fn semi(size: i32) -> ShellFont {
    ShellFont { face: core::ptr::addr_of!(font_data::loos_font_semibold), size }
}

fn draw_flyout(t: &ShellTaskbar, c: &Compositor, fb: *mut Fb, clip: Rect) {
    let r = flyout_rect(t, c);
    if r.is_empty() || !r.overlaps(clip) {
        return;
    }
    let th = &c.theme;
    unsafe {
        ffi::fb_shadow(fb, clip, r, 12, 24, 6, 0x6000_0000);
        ffi::fb_fill_round(fb, clip, r, 12, c.flyout_color());
        ffi::fb_stroke_round(fb, clip, r, 12, 1, th.border);
    }
    let sm = reg(12);
    let hd = semi(14);
    if t.flyout == 1 && t.style == 0 {
        for i in 0..6 {
            let mut q = qs_tile(i);
            q.x += r.x;
            q.y += r.y;
            let on = qs_state(t, c, i);
            unsafe { ffi::fb_fill_round(fb, clip, q, 8, if on { th.accent } else { (th.text & 0x00FF_FFFF) | 0x1400_0000 }) };
            text_ex(fb, clip, q.x + 12, q.y + 38, QS_NAME[i as usize], if on { th.accent_text } else { th.text }, sm);
            unsafe { ffi::fb_fill_round(fb, clip, Rect::new(q.x + 12, q.y + 12, 18, 18), 9, if on { th.accent_text } else { th.text_dim }) };
        }
        text_ex(fb, clip, r.x + 16, r.y + 168, b"Accent\0", th.text_dim, sm);
        text_ex(fb, clip, r.x + QS_W - 100 + 8, r.y + 164, b"All settings\0", th.accent, sm);
        for i in 0..8 {
            let mut q = qs_swatch(i);
            q.x += r.x;
            q.y += r.y;
            if (th.accent | 0xFF00_0000) == QS_ACCENTS[i as usize] {
                unsafe { ffi::fb_fill_round(fb, clip, Rect::new(q.x - 3, q.y - 3, q.w + 6, q.h + 6), 19, th.text) };
            }
            unsafe { ffi::fb_fill_round(fb, clip, q, 16, QS_ACCENTS[i as usize]) };
        }
        text_ex(fb, clip, r.x + 16, r.y + 236, b"Panel opacity\0", th.text_dim, sm);
        for i in 0..4 {
            let mut q = qs_opac_btn(i);
            q.x += r.x;
            q.y += r.y;
            let sel = c.style.opacity_pct == QS_OPAC[i as usize];
            unsafe { ffi::fb_fill_round(fb, clip, q, 6, if sel { th.accent } else { (th.text & 0x00FF_FFFF) | 0x1400_0000 }) };
            let mut lb = [0u8; 8];
            let mut n = 0;
            if QS_OPAC[i as usize] >= 100 {
                lb[n] = b'1';
                n += 1;
            }
            lb[n] = b'0' + (QS_OPAC[i as usize] / 10 % 10) as u8;
            n += 1;
            lb[n] = b'0' + (QS_OPAC[i as usize] % 10) as u8;
            n += 1;
            lb[n] = b'%';
            n += 1;
            lb[n] = 0;
            text_ex(fb, clip, q.x + (q.w - width(sm, &lb[..n])) / 2, q.y + 8, &lb, if sel { th.accent_text } else { th.text }, sm);
        }
        // volume: mute button, slider, value
        let mb = qs_mute();
        let mb = Rect::new(r.x + mb.x, r.y + mb.y, mb.w, mb.h);
        unsafe { ffi::fb_fill_round(fb, clip, mb, 6, (th.text & 0x00FF_FFFF) | if t.muted { 0x3000_0000 } else { 0x1400_0000 }) };
        draw_speaker(fb, clip, Rect::new(mb.x + 3, mb.y + 3, 28, 28), t, th);
        let sl = qs_slider();
        let sl = Rect::new(r.x + sl.x, r.y + sl.y, sl.w, sl.h);
        let on = if t.muted { th.text_dim } else { th.accent };
        draw_slider(fb, clip, sl, t.volume, on, th, c.flyout_color());
        let vs = alloc::format!("{}\0", t.volume.clamp(0, 100));
        text_ex(fb, clip, r.x + QS_W - 16 - width(sm, &vs.as_bytes()[..vs.len() - 1]), sl.y + 1, vs.as_bytes(), th.text, sm);
        if !t.audio {
            text_ex(fb, clip, sl.x, sl.y + 22, b"No audio device: the level is kept for when there is one\0", th.text_dim, reg(11));
        }
        // brightness: sun, slider, value
        let bi = qs_bright_icon();
        draw_sun(fb, clip, Rect::new(r.x + bi.x + 3, r.y + bi.y + 3, 28, 28), th.text);
        let bs = qs_bright_slider();
        let bs = Rect::new(r.x + bs.x, r.y + bs.y, bs.w, bs.h);
        draw_slider(fb, clip, bs, t.brightness, th.accent, th, c.flyout_color());
        let bv = alloc::format!("{}\0", t.brightness.clamp(0, 100));
        text_ex(fb, clip, r.x + QS_W - 16 - width(sm, &bv.as_bytes()[..bv.len() - 1]), bs.y + 1, bv.as_bytes(), th.text, sm);
        if t.battery {
            let state = if t.bat_charging {
                alloc::string::String::from("charging")
            } else if t.bat_min >= 0 {
                alloc::format!("{} h {:02} min left", t.bat_min / 60, t.bat_min % 60)
            } else {
                alloc::string::String::from("on battery")
            };
            let line = alloc::format!("Battery {}% \u{b7} {}\0", t.bat_pct, state);
            draw_battery(fb, clip, Rect::new(r.x + 16, r.y + QS_H + 48 + BRI_ROW, 28, 28), t, th);
            text_ex(fb, clip, r.x + 50, r.y + QS_H + 54 + BRI_ROW, line.as_bytes(), th.text, sm);
        }
        return;
    }
    const MONTHS: [&[u8]; 12] = [
        b"January\0", b"February\0", b"March\0", b"April\0", b"May\0", b"June\0", b"July\0", b"August\0", b"September\0",
        b"October\0", b"November\0", b"December\0",
    ];
    let y = if t.year != 0 { t.year } else { 2026 };
    let m = if t.month != 0 { t.month } else { 1 };
    let mut title = [0u8; 32];
    let mut n = 0;
    let mon = MONTHS[((m - 1) % 12) as usize];
    for &b in mon {
        if b == 0 {
            break;
        }
        title[n] = b;
        n += 1;
    }
    title[n] = b' ';
    n += 1;
    let mut k = 1000;
    while k != 0 {
        title[n] = b'0' + (y / k % 10) as u8;
        n += 1;
        k /= 10;
    }
    title[n] = 0;
    text_ex(fb, clip, r.x + 20, r.y + 16, &title[..n + 1], th.text, hd);
    const WD: [&[u8]; 7] = [b"Mo\0", b"Tu\0", b"We\0", b"Th\0", b"Fr\0", b"Sa\0", b"Su\0"];
    for i in 0..7 {
        text_ex(fb, clip, r.x + 20 + i * 38 + 6, r.y + 50, WD[i as usize], th.text_dim, sm);
    }
    let first = weekday(y, m, 1);
    let nd = days_in(m, y);
    for d in 1..=nd {
        let cell = first + d - 1;
        let q = Rect::new(r.x + 20 + (cell % 7) * 38, r.y + 74 + (cell / 7) * 34, 30, 30);
        if d == t.day {
            unsafe { ffi::fb_fill_round(fb, clip, q, 15, th.accent) };
        }
        let mut s = [0u8; 3];
        s[0] = if d >= 10 { b'0' + (d / 10) as u8 } else { b'0' + d as u8 };
        s[1] = if d >= 10 { b'0' + (d % 10) as u8 } else { 0 };
        let sl = if d >= 10 { 2 } else { 1 };
        text_ex(fb, clip, q.x + (q.w - width(sm, &s[..sl])) / 2, q.y + 8, &s[..sl], if d == t.day { th.accent_text } else { th.text }, sm);
    }
}

/// Whether the bar is out of the way of a program that has the whole screen. What the user opens from it still shows, and
/// brings it back meanwhile.
fn away(t: &ShellTaskbar, c: &Compositor) -> bool {
    c.fullscreen() && !start_open(t) && t.flyout == 0
}

pub fn mouse(t: &mut ShellTaskbar, c: &mut Compositor, x: i32, y: i32, button: i32, down: bool) -> bool {
    if away(t, c) && !t.menu.open {
        return false;
    }
    let x = c.logical(x);
    let y = c.logical(y);
    if t.style != 0 {
        return crate::bar::mouse(t, c, x, y, button, down);
    }
    if crate::bar::slide(t, c, x, button, down) {
        return true; // a slider on a desktop widget
    }
    if t.vol_drag || t.bri_drag {
        // a slider follows the pointer until the button goes up
        if button == 1 && !down {
            t.vol_drag = false;
            t.bri_drag = false;
        } else if button == 0 && t.flyout == 1 {
            if let Some(quick) = t.on_quick {
                let fr = flyout_rect(t, c);
                let (what, v) = if t.bri_drag { (QS_BRIGHTNESS, bright_value(x - fr.x)) } else { (QS_VOLUME, slider_value(x - fr.x)) };
                // SAFETY: host callback installed with a matching user pointer.
                unsafe { quick(what, v as u32, t.user) };
            }
            c.damage_logical(flyout_rect(t, c));
        }
        return true;
    }
    let hit = crate::menu::mouse(&mut t.menu, x, y, down);
    if menu_result(t, c, hit) {
        return true;
    }
    let in_bar = contains(rect(c), x, y);
    if t.flyout != 0 {
        let fr = flyout_rect(t, c);
        if contains(fr, x, y) {
            if down && button == 1 {
                flyout_click(t, c, x - fr.x, y - fr.y);
            }
            return true;
        }
        if down && !in_bar {
            t.flyout = 0;
            c.damage_all();
        }
    }
    if t.launcher.is_null() == false && unsafe { (*t.launcher).open } {
        let in_start = contains(start_rect(c), x, y);
        if down && !in_start && launcher::mouse(unsafe { &mut *t.launcher }, c, x, y, true) {
            c.damage_all();
            return true;
        }
        let lr = launcher::rect(c);
        if down && !in_start && !contains(lr, x, y) {
            launcher::close(unsafe { &mut *t.launcher });
            c.damage_all();
        }
        if !down && contains(lr, x, y) {
            return true;
        }
    }
    let b = if in_bar { hit_button(t, c, x, y) } else { -1 };
    if b != t.hover_btn {
        t.hover_btn = b;
        dirty(t);
    }
    if button == 0 && crate::preview::hover(t, c, x, y, if in_bar { b } else { -1 }) {
        return true;
    }
    if t.pv.shown && contains(crate::preview::panel(t, c), x, y) {
        if down && button == 1 {
            crate::preview::press(t, c, x, y);
        } else if down && button == 4 {
            crate::preview::middle(t, c, x, y);
        }
        return true;
    }
    if down && in_bar && t.pv.btn != 0 {
        crate::preview::hide(t, c); // a click on the button itself acts on the window, as on Windows
    }
    if !in_bar {
        return false;
    }
    if down && button == 2 && b >= 1 {
        open_button_menu(t, c, b - 1);
        c.damage_logical(crate::menu::grown(crate::menu::rect(&t.menu)));
        dirty(t);
        return true;
    }
    if !down || button != 1 {
        return true;
    }
    if b == 0 && !t.launcher.is_null() {
        let l = unsafe { &mut *t.launcher };
        if l.open { launcher::close(l); } else { launcher::open(l); }
        c.damage_all();
    } else if b == -2 {
        t.net_hard_off = !t.net_hard_off;
        dirty(t);
        if let Some(f) = t.on_net_toggle {
            // SAFETY: host callback installed with a matching user pointer.
            unsafe { f(t.net_hard_off, t.user) };
        }
    } else if b == -3 || b == -4 || b == -6 {
        let want = if b == -4 { 2 } else { 1 };
        t.flyout = if t.flyout == want { 0 } else { want };
        if !t.launcher.is_null() {
            launcher::close(unsafe { &mut *t.launcher });
        }
        c.damage_all();
    } else if b == -5 {
        c.toggle_show_desktop();
    } else if b >= 1 {
        if let Some(&bt) = buttons(t, c).get((b - 1) as usize) {
            click_button(t, c, bt);
        }
    }
    true
}

/// Keys while something of the taskbar is modal (menu, switcher, flyout, Start), and the switcher's end when its
/// modifier is released. Shortcuts themselves are the desktop's ([`crate::shortcuts`]).
pub fn key(t: &mut ShellTaskbar, c: &mut Compositor, key: u32, down: bool, mods: u32) -> bool {
    if t.sw.open {
        let released = !down && ((key == KEY_ALT && t.sw.hold & MOD_ALT != 0) || (key == KEY_SUPER && t.sw.hold & crate::compositor::MOD_SUPER != 0));
        // a key without the held modifier: its release was missed
        if released || (down && mods & t.sw.hold == 0 && key != KEY_ESC && key != KEY_ALT && key != KEY_SUPER) {
            crate::switcher::commit(&mut t.sw, c);
            return released;
        }
    }
    if !down {
        return false;
    }
    if t.menu.open {
        let hit = crate::menu::key(&mut t.menu, key);
        return menu_result(t, c, hit);
    }
    if t.sw.open && key == KEY_ESC {
        crate::switcher::cancel(&mut t.sw, c);
        return true;
    }
    if t.flyout != 0 && key == KEY_ESC {
        t.flyout = 0;
        c.damage_all();
        return true;
    }
    if !t.launcher.is_null() && unsafe { (*t.launcher).open } && key != KEY_SUPER {
        if t.style != 0 {
            return crate::dash::key(t, c, key, mods);
        }
        let r = launcher::key(unsafe { &mut *t.launcher }, key, mods);
        c.damage_all();
        return r;
    }
    false
}

pub(crate) fn ellipsize(out: &mut [u8], s: &[u8], max_px: i32) {
    if max_px < 24 {
        if !out.is_empty() {
            out[0] = 0;
        }
        return;
    }
    text::ellipsize(out, s, max_px, &font_data::regular(), 14);
}

pub fn app_color(name: &[u8]) -> u32 {
    let mut h = 2_166_136_261u32;
    for &b in name {
        h = (h ^ b as u32).wrapping_mul(16_777_619);
    }
    const PAL: [u32; 8] = [0xFF3B_82F6, 0xFF8B_5CF6, 0xFF10_B981, 0xFFF5_9E0B, 0xFFEF_4444, 0xFF06_B6D4, 0xFFEC_4899, 0xFF84_CC16];
    PAL[(h as usize) % 8]
}

pub fn draw_app_tile(fb: *mut Fb, clip: Rect, r: Rect, name: &[u8], radius: i32) {
    let mut name = name;
    if name.len() > 5 && name.starts_with(b"LoOS ") {
        name = &name[5..];
    } else if name.len() > 2 && name[0] == b'L' && name[1] == b'o' && name[2].is_ascii_uppercase() {
        name = &name[2..];
    }
    let col = app_color(name);
    let top = if radius > 1 { radius - 1 } else { 0 };
    unsafe {
        ffi::fb_fill_round(fb, clip, r, radius, col);
        ffi::fb_fill_round(fb, clip, Rect::new(r.x + 1, r.y + 1, r.w - 2, r.h - 2), top, mix(col, 0xFF00_0000, 26));
        ffi::fb_fill_round(fb, clip, Rect::new(r.x + 1, r.y + 1, r.w - 2, r.h * 2 / 3), top, col);
    }
    if let Some(g) = crate::appicon::glyph_for(name) {
        crate::appicon::draw(fb, clip, r, g, col);
        return;
    }
    let mut m = [0u8; 2];
    m[0] = match name.first() {
        Some(&c) if c.is_ascii_lowercase() => c - 32,
        Some(&c) => c,
        None => b'?',
    };
    let f = semi(r.h * 55 / 100);
    let tw = width(f, &m[..1]);
    unsafe { ffi::fb_text_ex(fb, clip, r.x + (r.w - tw) / 2, r.y + (r.h - f.size) / 2 - 1, m.as_ptr() as *const c_char, 0xFFFF_FFFF, f) };
}

fn draw_logo(fb: *mut Fb, clip: Rect, cx: i32, cy: i32, a: u32, hot: bool) {
    let hi = mix(a, 0xFFFF_FFFF, if hot { 110 } else { 70 });
    let lo = a;
    unsafe {
        ffi::fb_fill_round(fb, clip, Rect::new(cx - 9, cy - 9, 8, 8), 2, hi);
        ffi::fb_fill_round(fb, clip, Rect::new(cx - 9, cy + 1, 8, 8), 2, mix(hi, lo, 128));
        ffi::fb_fill_round(fb, clip, Rect::new(cx + 1, cy + 1, 8, 8), 2, lo);
        ffi::fb_fill_round(fb, clip, Rect::new(cx + 2, cy - 8, 6, 6), 3, hi);
    }
}

/// One of the button's windows has the focus.
pub(crate) fn is_focused(c: &Compositor, b: &Btn) -> bool {
    b.count > 0 && c.get(c.focus).is_some_and(|f| group_key(f) == b.owner && (f.flags & WF_MINIMIZED) == 0)
}

pub fn draw(t: &ShellTaskbar, c: &Compositor, fb: *mut Fb, clip: Rect) {
    if t.style != 0 {
        return crate::bar::draw(t, c, fb, clip);
    }
    let th = &c.theme;
    let bar = rect(c);
    if !bar.overlaps(clip) {
        return;
    }
    unsafe {
        ffi::fb_fill(fb, clip, bar, c.panel_color());
        ffi::fb_hline(fb, clip, bar.x, if t.top { bar.y + bar.h - 1 } else { bar.y }, bar.w, (th.border & 0x00FF_FFFF) | 0x9000_0000);
    }
    let sb = start_rect(c);
    let open = !t.launcher.is_null() && unsafe { (*t.launcher).open };
    if open || t.hover_btn == 0 {
        unsafe { ffi::fb_fill_round(fb, clip, sb, 6, (th.text & 0x00FF_FFFF) | 0x1800_0000) };
    }
    draw_logo(fb, clip, sb.x + sb.w / 2, sb.y + sb.h / 2, th.accent, open || t.hover_btn == 0);
    for (i, b) in buttons(t, c).iter().enumerate() {
        let i = i as i32;
        let w = c.get(b.win).copied();
        let r = button_rect(t, c, i);
        let focused = is_focused(c, b);
        let hov = t.hover_btn == 1 + i || (t.menu.open && t.menu.kind == crate::menu::KIND_TASKBAR && t.menu.target == i);
        if focused || hov {
            unsafe { ffi::fb_fill_round(fb, clip, r, 6, (th.text & 0x00FF_FFFF) | (if focused { 0x2000_0000 } else { 0x1400_0000 })) };
        }
        // the pin's name names the app; a window title would change with every document
        let name: &[u8] = if b.pin >= 0 { pin_name(&t.pins[b.pin as usize]) } else { w.as_ref().map_or(&b""[..], |w| title(w)) };
        let ic = Rect::new(r.x + if t.labels { 8 } else { (r.w - 24) / 2 }, r.y + (r.h - 24) / 2 - 1, 24, 24);
        draw_app_tile(fb, clip, ic, name, c.tile_radius(24));
        if t.labels {
            let mut label = [0u8; 96];
            let shown = w.as_ref().map_or(name, |w| title(w));
            ellipsize(&mut label, shown, r.w - 44);
            let dim = w.map_or(true, |w| (w.flags & WF_MINIMIZED) != 0);
            text(fb, clip, ic.x + 32, r.y + (r.h - 16) / 2, &label, if dim { th.text_dim } else { th.text });
        }
        if b.count > 0 {
            // running: a bar under the icon (long when focused); a second, offset bar for a group of several windows
            let pw = if focused { 16 } else { 6 };
            let col = if focused { th.accent } else { th.text_dim };
            unsafe { ffi::fb_fill_round(fb, clip, Rect::new(r.x + r.w / 2 - pw / 2, r.y + r.h - 3, pw, 3), 1, col) };
            if b.count > 1 {
                unsafe { ffi::fb_fill_round(fb, clip, Rect::new(r.x + r.w / 2 + pw / 2 + 3, r.y + r.h - 3, 3, 3), 1, col) };
            }
        }
    }
    let ns = net_state(t);
    let led = if ns == NET_BLOCKED { th.danger } else if ns == NET_ACTIVE { th.warning } else { th.text_dim };
    let lr = led_rect(c);
    if ns == NET_ACTIVE {
        unsafe { ffi::fb_fill_round(fb, clip, Rect::new(lr.x - 2, lr.y - 2, lr.w + 4, lr.h + 4), 7, (led & 0x00FF_FFFF) | 0x5000_0000) };
    }
    unsafe { ffi::fb_fill_round(fb, clip, lr, 5, led) };
    let tg = net_toggle_rect(c);
    let off = t.net_hard_off;
    unsafe {
        ffi::fb_fill_round(fb, clip, tg, 6, if off { th.danger } else if t.hover_btn == -2 { (th.text & 0x00FF_FFFF) | 0x1800_0000 } else { 0 });
        if !off {
            ffi::fb_stroke_round(fb, clip, tg, 6, 1, th.border);
        }
    }
    let tr = tray(c);
    let hot = |r: Rect| unsafe { ffi::fb_fill_round(fb, clip, r, 6, (th.text & 0x00FF_FFFF) | 0x1800_0000) };
    if t.hover_btn == -6 || t.flyout == 1 {
        hot(tr.speaker);
        if let Some(b) = tr.battery {
            hot(b);
        }
    }
    draw_speaker(fb, clip, tr.speaker, t, th);
    if let Some(b) = tr.battery {
        draw_battery(fb, clip, b, t, th);
    }
    let sf = reg(12);
    text_ex(fb, clip, tg.x + (tg.w - width(sf, if off { b"OFF\0" } else { b"NET\0" })) / 2, tg.y + (tg.h - 12) / 2 - 1,
            if off { b"OFF\0" } else { b"NET\0" }, if off { 0xFFFF_FFFF } else { th.text_dim }, sf);
    let clock = [
        b'0' + (t.hour / 10 % 10) as u8,
        b'0' + (t.hour % 10) as u8,
        b':',
        b'0' + (t.minute / 10 % 10) as u8,
        b'0' + (t.minute % 10) as u8,
        0,
    ];
    let right = c.lw() - 18;
    let pk = peek_rect(c);
    unsafe { ffi::fb_vline(fb, clip, pk.x, pk.y + 12, pk.h - 24, if t.hover_btn == -5 { th.text_dim } else { th.border }) };
    if t.day != 0 {
        let mut date = [0u8; 8];
        let mut k = 0;
        if t.day >= 10 {
            date[k] = b'0' + (t.day / 10) as u8;
            k += 1;
        }
        date[k] = b'0' + (t.day % 10) as u8;
        k += 1;
        date[k] = b'.';
        k += 1;
        if t.month >= 10 {
            date[k] = b'0' + (t.month / 10) as u8;
            k += 1;
        }
        date[k] = b'0' + (t.month % 10) as u8;
        k += 1;
        date[k] = b'.';
        k += 1;
        date[k] = 0;
        text_ex(fb, clip, right - width(sf, &clock), bar.y + taskbar_h() / 2 - 16, &clock, th.text, sf);
        text_ex(fb, clip, right - width(sf, &date), bar.y + taskbar_h() / 2 + 2, &date, th.text_dim, sf);
    } else {
        text(fb, clip, right - width(sf, &clock), bar.y + (taskbar_h() - 16) / 2, &clock, th.text);
    }
}

/// A speaker with 0-3 waves for the volume; a cross when muted; struck through when there is no output device.
pub(crate) fn draw_speaker(fb: *mut Fb, clip: Rect, r: Rect, t: &ShellTaskbar, th: &crate::draw::Theme) {
    let ink = if t.audio { th.text } else { th.text_dim };
    let (x, cy) = (r.x + 6, r.y + r.h / 2);
    unsafe {
        ffi::fb_fill_round(fb, clip, Rect::new(x, cy - 3, 4, 7), 1, ink);
        for k in 0..5 {
            // the cone widens step by step
            ffi::fb_fill(fb, clip, Rect::new(x + 4 + k, cy - 3 - k, 1, 7 + 2 * k), ink);
        }
        if t.muted {
            for k in 0..7 {
                ffi::fb_fill(fb, clip, Rect::new(x + 12 + k, cy - 3 + k, 2, 1), ink);
                ffi::fb_fill(fb, clip, Rect::new(x + 12 + k, cy + 3 - k, 2, 1), ink);
            }
            return;
        }
        if !t.audio {
            // no device: one long stroke through the speaker
            for k in 0..16 {
                ffi::fb_fill(fb, clip, Rect::new(x - 1 + k, cy + 7 - k, 2, 1), ink);
            }
            return;
        }
        // waves: right halves of rings, one more per third of the volume
        let waves = if t.volume == 0 { 0 } else { 1 + (t.volume - 1) / 34 };
        let right = clip.intersect(Rect::new(x + 10, r.y, r.w, r.h));
        for k in 0..waves {
            let rr = 4 + k * 4;
            ffi::fb_stroke_round(fb, right, Rect::new(x + 10 - rr, cy - rr, 2 * rr, 2 * rr + 1), rr, 1, ink);
        }
    }
}

/// A battery filled to its charge (red when low and not charging), with a bolt while charging.
fn draw_battery(fb: *mut Fb, clip: Rect, r: Rect, t: &ShellTaskbar, th: &crate::draw::Theme) {
    let body = Rect::new(r.x + 3, r.y + r.h / 2 - 6, 19, 12);
    let low = t.bat_pct <= 15 && !t.bat_charging;
    let fill = if low { th.danger } else if t.bat_charging { th.success } else { th.text };
    unsafe {
        ffi::fb_stroke_round(fb, clip, body, 3, 1, th.text);
        ffi::fb_fill_round(fb, clip, Rect::new(body.x + body.w, body.y + 4, 2, 4), 1, th.text);
        let w = ((body.w - 4) * t.bat_pct.clamp(0, 100) / 100).max(if t.bat_pct > 0 { 1 } else { 0 });
        ffi::fb_fill_round(fb, clip, Rect::new(body.x + 2, body.y + 2, w, body.h - 4), 1, fill);
        if t.bat_charging {
            // bolt: two offset bars, outlined in the panel colour so it reads over the fill
            let (bx, by) = (body.x + body.w / 2, body.y + 1);
            for (dx, dy, h) in [(0, 0, 5), (-2, 4, 6)] {
                ffi::fb_fill(fb, clip, Rect::new(bx + dx - 1, by + dy, 4, h), th.desktop);
                ffi::fb_fill(fb, clip, Rect::new(bx + dx, by + dy, 2, h), 0xFFFF_FFFF);
            }
        }
    }
}

fn pin_name(p: &Pin) -> &[u8] {
    let n = p.name.iter().position(|&b| b == 0).unwrap_or(p.name.len());
    &p.name[..n]
}

pub(crate) fn title(w: &crate::compositor::Window) -> &[u8] {
    let n = w.title.iter().position(|&b| b == 0).unwrap_or(w.title.len());
    &w.title[..n]
}

unsafe extern "C" fn overlay(c: *mut Compositor, fb: *mut Fb, clip: Rect, u: *mut c_void) {
    let (Some(c), Some(t)) = (unsafe { c.as_mut() }, unsafe { (u as *mut ShellTaskbar).as_mut() }) else { return };
    let mut view = unsafe { *fb };
    view.scale = c.scale_pct as i32;
    let lc = c.clip_logical(clip);
    if t.style != 0 {
        crate::dash::draw(t, c, &mut view, lc);
    }
    if !away(t, c) {
        draw(t, c, &mut view, lc);
    }
    crate::preview::draw(t, c, &mut view, lc);
    if t.style != 0 && t.flyout == 1 {
        crate::quick::draw(t, c, &mut view, lc);
    } else {
        draw_flyout(t, c, &mut view, lc);
    }
    if !t.launcher.is_null() && t.style == 0 {
        launcher::draw(unsafe { &*t.launcher }, c, &mut view, lc);
    }
    crate::menu::draw(&t.menu, c, &mut view, lc);
    crate::switcher::draw(&t.sw, c, &mut view, lc);
}

// ---------------------------------------------------------------- C ABI

#[no_mangle]
pub unsafe extern "C" fn taskbar_init(t: *mut ShellTaskbar, c: *mut Compositor, l: *mut ShellLauncher) {
    if let Some(t) = unsafe { t.as_mut() } {
        init(t, c, l);
    }
}
#[no_mangle]
pub unsafe extern "C" fn taskbar_configure(t: *mut ShellTaskbar, centered: bool, labels: bool, top: bool, size: i32) {
    if let Some(t) = unsafe { t.as_mut() } {
        configure(t, centered, labels, top, size);
    }
}
#[no_mangle]
pub unsafe extern "C" fn taskbar_set_time(t: *mut ShellTaskbar, h: i32, m: i32) {
    if let Some(t) = unsafe { t.as_mut() } {
        set_time(t, h, m);
    }
}
#[no_mangle]
pub unsafe extern "C" fn taskbar_set_date(t: *mut ShellTaskbar, d: i32, m: i32, y: i32) {
    if let Some(t) = unsafe { t.as_mut() } {
        set_date(t, d, m, y);
    }
}
#[no_mangle]
pub unsafe extern "C" fn taskbar_set_net(t: *mut ShellTaskbar, sockets: i32) {
    if let Some(t) = unsafe { t.as_mut() } {
        set_net(t, sockets);
    }
}
#[no_mangle]
pub unsafe extern "C" fn taskbar_net_state(t: *const ShellTaskbar) -> i32 {
    unsafe { t.as_ref() }.map_or(NET_IDLE, net_state)
}
#[no_mangle]
pub unsafe extern "C" fn taskbar_rect(c: *const Compositor) -> Rect {
    unsafe { c.as_ref() }.map_or(Rect::new(0, 0, 0, 0), rect)
}
#[no_mangle]
pub unsafe extern "C" fn taskbar_mouse(t: *mut ShellTaskbar, c: *mut Compositor, x: i32, y: i32, button: i32, down: bool) -> bool {
    match (unsafe { t.as_mut() }, unsafe { c.as_mut() }) {
        (Some(t), Some(c)) => mouse(t, c, x, y, button, down),
        _ => false,
    }
}
#[no_mangle]
pub unsafe extern "C" fn taskbar_key(t: *mut ShellTaskbar, c: *mut Compositor, key: u32, down: bool, mods: u32) -> bool {
    match (unsafe { t.as_mut() }, unsafe { c.as_mut() }) {
        (Some(t), Some(c)) => self::key(t, c, key, down, mods),
        _ => false,
    }
}
#[no_mangle]
pub unsafe extern "C" fn taskbar_flyout_rect(t: *const ShellTaskbar, c: *const Compositor) -> Rect {
    match (unsafe { t.as_ref() }, unsafe { c.as_ref() }) {
        (Some(t), Some(c)) => flyout_rect(t, c),
        _ => Rect::new(0, 0, 0, 0),
    }
}
#[no_mangle]
pub unsafe extern "C" fn taskbar_start_rect(c: *const Compositor) -> Rect {
    unsafe { c.as_ref() }.map_or(Rect::new(0, 0, 0, 0), start_rect)
}
#[no_mangle]
/// The opaque card of the open context menu, if any: pixels inside this rect (apart
/// from its rounded corners) are hidden until the menu overlay draws over them.
pub fn opaque_menu_rect(c: &Compositor) -> Option<Rect> {
    if c.taskbar.is_null() {
        return None;
    }
    // SAFETY: `taskbar` points at the live taskbar installed by taskbar_init.
    let t = unsafe { &*(c.taskbar as *const ShellTaskbar) };
    t.menu.open.then(|| crate::menu::rect(&t.menu))
}

pub unsafe extern "C" fn taskbar_draw(t: *const ShellTaskbar, c: *const Compositor, fb: *mut Fb, clip: Rect) {
    if let (Some(t), Some(c)) = (unsafe { t.as_ref() }, unsafe { c.as_ref() }) {
        draw(t, c, fb, clip);
    }
}
#[no_mangle]
pub unsafe extern "C" fn taskbar_button_count(t: *const ShellTaskbar, c: *const Compositor) -> i32 {
    match (unsafe { t.as_ref() }, unsafe { c.as_ref() }) {
        (Some(t), Some(c)) => button_count(t, c),
        _ => 0,
    }
}
#[no_mangle]
pub unsafe extern "C" fn taskbar_button_rect(t: *const ShellTaskbar, c: *const Compositor, index: i32) -> Rect {
    match (unsafe { t.as_ref() }, unsafe { c.as_ref() }) {
        (Some(t), Some(c)) => button_rect(t, c, index),
        _ => Rect::new(0, 0, 0, 0),
    }
}
#[no_mangle]
pub unsafe extern "C" fn taskbar_button_window(t: *const ShellTaskbar, c: *const Compositor, index: i32) -> i32 {
    match (unsafe { t.as_ref() }, unsafe { c.as_ref() }) {
        (Some(t), Some(c)) => button_window(t, c, index),
        _ => 0,
    }
}
#[no_mangle]
pub unsafe extern "C" fn shell_app_color(name: *const c_char) -> u32 {
    app_color(unsafe { ffi::c_bytes(name) })
}
#[no_mangle]
pub unsafe extern "C" fn shell_draw_app_tile(fb: *mut Fb, clip: Rect, r: Rect, name: *const c_char, radius: i32) {
    draw_app_tile(fb, clip, r, unsafe { ffi::c_bytes(name) }, radius);
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::boxed::Box;
    use core::mem::{offset_of, size_of};

    #[test]
    fn layout_matches_c() {
        assert_eq!(size_of::<ShellTaskbar>(), 2696); // Rust-only: no C code allocates it
        assert_eq!(offset_of!(ShellTaskbar, launcher), 8);
        assert_eq!(offset_of!(ShellTaskbar, hover_btn), 16);
        assert_eq!(offset_of!(ShellTaskbar, net_hard_off), 24);
        assert_eq!(offset_of!(ShellTaskbar, hour), 28);
        assert_eq!(offset_of!(ShellTaskbar, flyout), 48);
        assert_eq!(offset_of!(ShellTaskbar, on_quick), 56);
        assert_eq!(offset_of!(ShellTaskbar, centered), 64);
        assert_eq!(offset_of!(ShellTaskbar, top), 66);
        assert_eq!(offset_of!(ShellTaskbar, on_net_toggle), 72);
        assert_eq!(offset_of!(ShellTaskbar, user), 80);
    }

    #[test]
    fn calendar_weekday_is_thursday() {
        assert_eq!(weekday(2026, 10, 1), 3, "0 = Monday");
        assert_eq!(weekday(2024, 2, 29), 3);
        assert_eq!(days_in(2, 2024), 29);
        assert_eq!(days_in(2, 2026), 28);
        assert_eq!(days_in(10, 2026), 31);
    }

    #[test]
    fn centered_layout_math() {
        let c = Box::leak(Box::new(unsafe { core::mem::zeroed::<Compositor>() }));
        c.init(1280, 720);
        c.create(b"A", Rect::new(0, 0, 200, 200), 0, 1);
        c.create(b"B", Rect::new(0, 0, 200, 200), 0, 1);
        let t = Box::leak(Box::new(ShellTaskbar::EMPTY));
        t.comp = c;
        t.centered = true;
        c.taskbar = t as *mut ShellTaskbar as *mut c_void;
        set_taskbar_h(48);
        let n = 2;
        let w = button_w(t, c, n);
        assert_eq!(w, 44);
        let total = START_W + 4 + n * (w + 4);
        assert_eq!(group_x(t, c), (1280 - total) / 2);
        let sr = start_rect(c);
        assert_eq!(sr, Rect::new(group_x(t, c), 720 - 48 + 4, 40, 40));
        assert_eq!(button_rect(t, c, 1), Rect::new(group_x(t, c) + 44 + 48, 720 - 48 + 4, 44, 40));
    }

    #[test]
    fn app_tile_colors_are_stable() {
        assert_eq!(app_color(b"Calculator"), app_color(b"Calculator"));
        assert_ne!(app_color(b"Calc"), app_color(b"Notepad") | 0);
    }

    mod pins {
        use super::super::*;
        use crate::desktop::tests::desk;
        use crate::desktop::Desktop;

        /// The classic bar, chosen the way the Theming page does.
        fn classic(d: &mut Desktop) {
            d.taskbar.ui.as_deref_mut().unwrap().push(crate::bar::Cmd::Set("ui.taskbar.style", "classic".into()));
            d.tick(1, 9, 41);
            assert_eq!(d.taskbar.style, 0);
        }
        fn press(d: &mut Desktop, r: Rect, bit: u32) {
            let (x, y) = (r.x + r.w / 2, r.y + r.h / 2);
            d.pointer(x - d.mx, y - d.my, 0);
            d.pointer(0, 0, bit);
            d.pointer(0, 0, 0);
        }
        fn btns(d: &Desktop) -> alloc::vec::Vec<Btn> {
            buttons(&d.taskbar, &d.comp)
        }
        fn pins(d: &Desktop) -> alloc::string::String {
            crate::config::get(&d.be, "taskbar.pins")
        }
        fn menu(d: &mut Desktop, i: usize, item: u8) {
            let r = button_rect(&d.taskbar, &d.comp, i as i32);
            press(d, r, 2);
            let b = btns(d)[i];
            let items = menu_items(&b);
            let k = items.iter().position(|&(c, _)| c == item).expect("menu has the item");
            assert!(d.taskbar.menu.open);
            let r = crate::menu::row(&d.taskbar.menu, k as i32);
            press(d, r, 1);
            assert!(!d.taskbar.menu.open);
        }

        #[test]
        fn pinned_apps_start_from_the_taskbar_and_pin_unpin_rewrites_the_key() {
            let _g = crate::test_lock();
            let (mut d, _b) = desk(1280, 720);
            d.take_config(); // the baseline: later changes are what gets saved
            let b = btns(&d);
            assert_eq!(pins(&d), "files,loos-browser.exe,loos-store.exe");
            assert_eq!((b[0].pin, b[0].count), (0, 1), "Files is pinned and running");
            assert_eq!((b[1].pin, b[1].count, b[1].win), (1, 0, 0), "the Browser is pinned, not running");
            assert_eq!((b[2].pin, b[2].count), (2, 0), "the Store is pinned, not running");
            assert!(b[3..].iter().all(|b| b.pin < 0 && b.count == 1), "Task Manager and Settings: running, not pinned");
            // a click on a pin that is not running starts it, on the same button
            let r = button_rect(&d.taskbar, &d.comp, 1);
            press(&mut d, r, 1);
            let b = btns(&d);
            assert_eq!(b.len(), 5);
            assert_eq!(b[1].count, 1);
            assert_eq!(d.comp.focus, b[1].win);
            assert_eq!(&d.comp.get(b[1].win).unwrap().title[..12], b"LoOS Browser");
            // pin Task Manager from its button menu; unpin the Browser
            let tm = btns(&d).iter().position(|b| d.comp.get(b.win).is_some_and(|w| w.title.starts_with(b"Task Manager"))).unwrap();
            menu(&mut d, tm, MI_PIN);
            assert_eq!(pins(&d), "files,loos-browser.exe,loos-store.exe,loos-taskmgr.exe");
            assert!(btns(&d)[3].pin == 3, "the new pin goes last among the pins");
            menu(&mut d, 1, MI_UNPIN);
            assert_eq!(pins(&d), "files,loos-store.exe,loos-taskmgr.exe");
            let saved = d.take_config().unwrap();
            assert!(saved.windows(50).any(|w| w == b"taskbar.pins=files,loos-store.exe,loos-taskmgr.exe"), "saved like any setting");
            // close from the menu
            let n = d.comp.nwin;
            let br = btns(&d).iter().position(|b| b.pin < 0 && d.comp.get(b.win).is_some_and(|w| w.title.starts_with(b"LoOS Browser"))).unwrap();
            menu(&mut d, br, MI_CLOSE);
            d.tick(100, 9, 0);
            assert!(d.comp.nwin < n, "the window closed");
        }

        #[test]
        fn a_programs_windows_share_one_button_that_cycles_them() {
            let _g = crate::test_lock();
            let (mut d, _b) = desk(1280, 720);
            d.note_program(b"/programs/usr/bin/kcalc");
            let a = d.host_open(b"KCalc", 300, 200, true, None);
            let b = d.host_open(b"KCalc - History", 300, 200, true, None);
            let bs = btns(&d);
            let g = bs.iter().position(|x| x.count == 2).expect("one button for both windows");
            assert_eq!(bs.len(), 6, "Files, Browser and Store pins, Tasks, Settings, KCalc");
            assert_eq!(bs[g].win, b, "the button stands for the most recent window");
            let r = button_rect(&d.taskbar, &d.comp, g as i32);
            press(&mut d, r, 1);
            assert_eq!(d.comp.focus, a, "a click on the focused group moves to its next window");
            let r = button_rect(&d.taskbar, &d.comp, g as i32);
            press(&mut d, r, 1);
            assert_eq!(d.comp.focus, b);
            // pin the running program by its path
            menu(&mut d, g, MI_PIN);
            assert_eq!(pins(&d), "files,loos-browser.exe,loos-store.exe,/programs/usr/bin/kcalc");
            let bs = btns(&d);
            assert_eq!((bs[3].pin, bs[3].count), (3, 2), "the pin and the running windows are one button");
            assert_eq!(&d.taskbar.pins[3].name[..5], b"kcalc");
        }

        #[test]
        fn volume_works_without_a_device_and_follows_one_when_it_appears() {
            let _g = crate::test_lock();
            use crate::backend::{AudioState, PowerState};
            use crate::compositor::{KEY_UP, MOD_CTRL, MOD_SUPER};
            let (mut d, _b) = desk(1280, 720);
            classic(&mut d);
            d.tick(10_000, 9, 41);
            assert!(!d.taskbar.audio && !d.taskbar.battery, "the demo machine has neither");
            assert!(tray(&d.comp).battery.is_none(), "no battery icon without a battery");
            assert_eq!(d.taskbar.volume, 50);
            d.key(KEY_UP, 0, MOD_CTRL | MOD_SUPER, true);
            assert_eq!(d.taskbar.volume, 55);
            assert_eq!(crate::config::get(&d.be, "audio.volume"), "55", "kept for later");
            // a device and a battery appear
            let m = d.mem.as_mut().unwrap();
            m.audio = Some(AudioState { volume: 10, muted: false, device: [0; 48] });
            m.power = Some(PowerState { percent: 80, charging: true, on_ac: true, minutes: -1 });
            d.tick(12_100, 9, 41);
            assert!(d.taskbar.audio && d.taskbar.battery && d.taskbar.bat_pct == 80);
            assert_eq!(d.mem.as_ref().unwrap().audio.unwrap().volume, 55, "the device gets our level");
            // the speaker opens Quick Settings; the slider and the mute button drive the device
            let sp = tray(&d.comp).speaker;
            press(&mut d, sp, 1);
            assert_eq!(d.taskbar.flyout, 1);
            let fr = flyout_rect(&d.taskbar, &d.comp);
            let sl = qs_slider();
            press(&mut d, Rect::new(fr.x + sl.x + sl.w / 4, fr.y + sl.y, 1, sl.h), 1);
            assert_eq!(d.taskbar.volume, 25);
            assert_eq!(d.mem.as_ref().unwrap().audio.unwrap().volume, 25);
            let mb = qs_mute();
            press(&mut d, Rect::new(fr.x + mb.x, fr.y + mb.y, mb.w, mb.h), 1);
            assert!(d.taskbar.muted && d.mem.as_ref().unwrap().audio.unwrap().muted);
            // another program changes the level: the tray follows
            d.mem.as_mut().unwrap().audio = Some(AudioState { volume: 70, muted: false, device: [0; 48] });
            d.tick(14_200, 9, 41);
            assert_eq!((d.taskbar.volume, d.taskbar.muted), (70, false));
        }

        #[test]
        fn a_low_battery_warns_once() {
            let _g = crate::test_lock();
            use crate::backend::PowerState;
            let (mut d, _b) = desk(1280, 720);
            d.mem.as_mut().unwrap().power = Some(PowerState { percent: 9, charging: false, on_ac: false, minutes: 25 });
            d.tick(10_000, 9, 41);
            assert_eq!(crate::notify::visible_toasts(&d.notify), 1);
            d.tick(12_100, 9, 41);
            assert_eq!(crate::notify::count(&d.notify), 1, "once per discharge");
        }

        #[test]
        fn show_desktop_hides_and_brings_back_the_windows() {
            let _g = crate::test_lock();
            let (mut d, _b) = desk(1280, 720);
            classic(&mut d);
            let shown = |d: &Desktop| (1..200).filter(|&id| d.comp.get(id).is_some_and(|w| d.comp.is_shown(w) && w.flags & crate::compositor::WF_NOTASKBAR == 0)).count();
            let before = shown(&d);
            assert!(before > 0);
            let top = d.comp.focus;
            d.key(b'd' as u32, b'd' as u32, crate::compositor::MOD_SUPER, true);
            assert_eq!(shown(&d), 0, "Super+D hides every window");
            let c = &d.comp;
            let pk = peek_rect(c);
            press(&mut d, pk, 1); // the corner brings them back
            assert_eq!(shown(&d), before);
            assert_eq!(d.comp.focus, top, "stacking and focus survive");
        }

        #[test]
        fn start_does_sums_and_power() {
            let _g = crate::test_lock();
            let (mut d, _b) = desk(1280, 720);
            let l = &mut d.launcher;
            for (q, want) in [("12*7", Some("84")), ("(1+2)/4", Some("0.75")), ("firefox", None), ("2024", None), ("-3", None)] {
                l.query.fill(0);
                l.query[..q.len()].copy_from_slice(q.as_bytes());
                l.nq = q.len() as i32;
                assert_eq!(crate::launcher::answer(l).as_deref(), want, "{q}");
            }
            unsafe { crate::desktop::desktop_run_target(&mut *d, c"power:off".as_ptr()) };
            assert_eq!(unsafe { crate::desktop::desktop_take_power(&mut *d) }, crate::desktop::POWER_OFF);
            assert_eq!(unsafe { crate::desktop::desktop_take_power(&mut *d) }, 0, "taken once");
            // the power button in Start's footer opens Restart / Shut down
            crate::launcher::open(&mut d.launcher);
            assert!(d.inv.item[..d.inv.n as usize].iter().any(|it| it.target.starts_with(b"power:restart")), "searchable");
        }
    }
}
