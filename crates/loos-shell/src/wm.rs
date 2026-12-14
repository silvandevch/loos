//! Window manager (C `wm.c`): monitors, snapping, virtual desktops and tiling.
#![allow(missing_docs)]

use crate::compositor::{
    comp_add_overlay, ev, zone, Compositor, ShellEvent, Window, MOD_CTRL, MOD_SHIFT, MOD_SUPER, WF_MAXIMIZED, WF_NOCHROME, WF_NOFOCUS,
    WF_NORESIZE, WF_SNAPPED, WF_STICKY, WF_TOPMOST,
};
use crate::draw::Rect;
use crate::ffi::{self, Fb};
use core::ffi::{c_char, c_void};

pub const SHELL_MAX_MONITORS: usize = 4;
const SNAP_EDGE: i32 = 6;
const SNAP_CORNER: i32 = 48;

pub type Snap = i32;
pub mod snap {
    use super::Snap;
    pub const NONE: Snap = 0;
    pub const LEFT: Snap = 1;
    pub const RIGHT: Snap = 2;
    pub const MAXIMIZE: Snap = 3;
    pub const TL: Snap = 4;
    pub const TR: Snap = 5;
    pub const BL: Snap = 6;
    pub const BR: Snap = 7;
    pub const THIRD_L: Snap = 8;
    pub const THIRD_C: Snap = 9;
    pub const THIRD_R: Snap = 10;
    pub const TWO_THIRDS_L: Snap = 11;
    pub const TWO_THIRDS_R: Snap = 12;
    pub const TOP: Snap = 13;
    pub const BOTTOM: Snap = 14;
}

pub type FocusMode = i32;
pub const FOCUS_CLICK: FocusMode = 0;
pub const FOCUS_FOLLOWS_MOUSE: FocusMode = 1;

/// C `shell_monitor`.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct Monitor {
    pub rect: Rect,
    pub scale_pct: u32,
    pub name: [u8; 16],
}

impl Monitor {
    pub const EMPTY: Self = Self { rect: Rect::new(0, 0, 0, 0), scale_pct: 0, name: [0; 16] };
}

/// C `shell_wm`.
#[repr(C)]
#[allow(missing_docs)]
pub struct ShellWm {
    pub comp: *mut Compositor,
    pub mon: [Monitor; SHELL_MAX_MONITORS],
    pub nmon: i32,
    pub focus_mode: FocusMode,
    pub tiling: bool,
    pub gap: i32,
    pub ndesktops: i32,
    pub preview: Snap,
    pub preview_mon: i32,
    pub was_grab: i32,
    pub master_pct: i32,
    /// The snap layouts panel on a maximize button ([`crate::snaplayouts`]).
    pub layouts: crate::snaplayouts::Layouts,
}

// Re-exported under the C enum names.
pub use snap as shell_snap;

fn taskbar_h() -> i32 {
    crate::taskbar::taskbar_h()
}

fn comp<'a>(wm: &ShellWm) -> &'a mut Compositor {
    // SAFETY: `comp` points at the live compositor that owns this wm.
    unsafe { &mut *wm.comp }
}

pub fn init(wm: &mut ShellWm, c: *mut Compositor) {
    wm.comp = c;
    wm.mon = [Monitor::EMPTY; SHELL_MAX_MONITORS];
    wm.nmon = 0;
    wm.focus_mode = FOCUS_CLICK;
    wm.tiling = false;
    wm.gap = 6;
    wm.ndesktops = crate::compositor::SHELL_DESKTOPS;
    wm.preview = snap::NONE;
    wm.preview_mon = 0;
    wm.was_grab = 0;
    wm.master_pct = 55;
    // SAFETY: comp points at a live compositor.
    let (sw, sh, scale) = unsafe { ((*c).screen_w, (*c).screen_h, (*c).scale_pct) };
    add_monitor(wm, Rect::new(0, 0, sw, sh), scale, b"primary");
}

pub fn add_monitor(wm: &mut ShellWm, r: Rect, scale: u32, name: &[u8]) -> bool {
    if wm.nmon as usize >= SHELL_MAX_MONITORS {
        return false;
    }
    let m = &mut wm.mon[wm.nmon as usize];
    wm.nmon += 1;
    m.rect = r;
    m.scale_pct = if scale != 0 { scale } else { 100 };
    m.name = [0; 16];
    let n = name.len().min(15);
    m.name[..n].copy_from_slice(&name[..n]);
    true
}

pub fn monitor_at(wm: &ShellWm, x: i32, y: i32) -> i32 {
    let mut best = 0;
    let mut bestd: i64 = -1;
    for i in 0..wm.nmon as usize {
        let r = wm.mon[i].rect;
        if x >= r.x && y >= r.y && x < r.x + r.w && y < r.y + r.h {
            return i as i32;
        }
        let dx = if x < r.x { r.x - x } else if x >= r.x + r.w { x - (r.x + r.w - 1) } else { 0 };
        let dy = if y < r.y { r.y - y } else if y >= r.y + r.h { y - (r.y + r.h - 1) } else { 0 };
        let d = dx as i64 * dx as i64 + dy as i64 * dy as i64;
        if bestd < 0 || d < bestd {
            bestd = d;
            best = i as i32;
        }
    }
    best
}

pub fn monitor_work_area(wm: &ShellWm, mon: i32) -> Rect {
    let r = wm.mon[mon as usize].rect;
    let wa = r.intersect(comp(wm).work_area);
    if wa.is_empty() { r } else { wa }
}

pub fn snap_rect(wm: &ShellWm, mon: i32, s: Snap) -> Rect {
    let a = monitor_work_area(wm, mon);
    let g = wm.gap;
    let hw = a.w / 2;
    let hh = a.h / 2;
    let t = a.w / 3;
    let mut r = match s {
        snap::LEFT => Rect::new(a.x, a.y, hw, a.h),
        snap::RIGHT => Rect::new(a.x + hw, a.y, a.w - hw, a.h),
        snap::MAXIMIZE => return a,
        snap::TL => Rect::new(a.x, a.y, hw, hh),
        snap::TR => Rect::new(a.x + hw, a.y, a.w - hw, hh),
        snap::BL => Rect::new(a.x, a.y + hh, hw, a.h - hh),
        snap::BR => Rect::new(a.x + hw, a.y + hh, a.w - hw, a.h - hh),
        snap::THIRD_L => Rect::new(a.x, a.y, t, a.h),
        snap::THIRD_C => Rect::new(a.x + t, a.y, t, a.h),
        snap::THIRD_R => Rect::new(a.x + 2 * t, a.y, a.w - 2 * t, a.h),
        snap::TWO_THIRDS_L => Rect::new(a.x, a.y, 2 * t, a.h),
        snap::TWO_THIRDS_R => Rect::new(a.x + t, a.y, a.w - t, a.h),
        snap::TOP => Rect::new(a.x, a.y, a.w, hh),
        snap::BOTTOM => Rect::new(a.x, a.y + hh, a.w, a.h - hh),
        _ => return a,
    };
    let l = if r.x > a.x { g / 2 } else { 0 };
    let rr = if r.x + r.w < a.x + a.w { g / 2 } else { 0 };
    let tp = if r.y > a.y { g / 2 } else { 0 };
    let b = if r.y + r.h < a.y + a.h { g / 2 } else { 0 };
    r.x += l;
    r.w -= l + rr;
    r.y += tp;
    r.h -= tp + b;
    r
}

pub fn detect_snap(wm: &ShellWm, x: i32, y: i32) -> (Snap, i32) {
    let m = monitor_at(wm, x, y);
    let a = wm.mon[m as usize].rect;
    let l = x < a.x + SNAP_EDGE;
    let r = x >= a.x + a.w - SNAP_EDGE;
    let t = y < a.y + SNAP_EDGE;
    let nl = x < a.x + SNAP_CORNER;
    let nr = x >= a.x + a.w - SNAP_CORNER;
    let nt = y < a.y + SNAP_CORNER;
    let s = if (l && nt) || (t && nl) {
        snap::TL
    } else if (r && nt) || (t && nr) {
        snap::TR
    } else if l && y >= a.y + a.h - SNAP_CORNER - taskbar_h() {
        snap::BL
    } else if r && y >= a.y + a.h - SNAP_CORNER - taskbar_h() {
        snap::BR
    } else if t {
        snap::MAXIMIZE
    } else if l {
        snap::LEFT
    } else if r {
        snap::RIGHT
    } else {
        snap::NONE
    };
    (s, m)
}

pub fn snap_window(wm: &mut ShellWm, win: i32, s: Snap, mon: i32) -> bool {
    let c = comp(wm);
    let Some(w) = c.get(win).copied() else { return false };
    if (w.flags & WF_NORESIZE) != 0 || mon < 0 || mon >= wm.nmon {
        return false;
    }
    if s == snap::NONE {
        unsnap(wm, win);
        return true;
    }
    if (w.flags & (WF_SNAPPED | WF_MAXIMIZED)) == 0 {
        if let Some(w) = c.get_mut(win) {
            w.restore = w.rect;
        }
    }
    let r = snap_rect(wm, mon, s);
    if let Some(w) = c.get_mut(win) {
        if s == snap::MAXIMIZE {
            w.flags |= WF_MAXIMIZED;
            w.flags &= !WF_SNAPPED;
        } else {
            w.flags |= WF_SNAPPED;
            w.flags &= !WF_MAXIMIZED;
        }
    }
    c.set_rect(win, r);
    c.notify(win);
    true
}

pub fn unsnap(wm: &mut ShellWm, win: i32) {
    let c = comp(wm);
    let Some(w) = c.get(win).copied() else { return };
    if (w.flags & (WF_SNAPPED | WF_MAXIMIZED)) == 0 {
        return;
    }
    if let Some(w) = c.get_mut(win) {
        w.flags &= !(WF_SNAPPED | WF_MAXIMIZED);
    }
    c.set_rect(win, w.restore);
    c.notify(win);
}

fn apply_dpi(wm: &mut ShellWm, w: &Window) {
    let mon = monitor_at(wm, w.rect.x + w.rect.w / 2, w.rect.y + w.rect.h / 2);
    let dpi = 96 * wm.mon[mon as usize].scale_pct / 100;
    if dpi != w.dpi {
        let c = comp(wm);
        let id = w.id;
        if let Some(w) = c.get_mut(id) {
            w.dpi = dpi;
        }
        c.post_event(id, ShellEvent { ev_type: ev::DPI_CHANGED, x: dpi as i32, y: 0, button: 0, key: 0, mods: 0 });
    }
}

pub fn move_to_monitor(wm: &mut ShellWm, win: i32, mon: i32) {
    let c = comp(wm);
    let Some(w) = c.get(win).copied() else { return };
    if mon < 0 || mon >= wm.nmon {
        return;
    }
    let from = monitor_at(wm, w.rect.x + w.rect.w / 2, w.rect.y + w.rect.h / 2);
    if from == mon {
        return;
    }
    let a = monitor_work_area(wm, from);
    let b = monitor_work_area(wm, mon);
    if (w.flags & (WF_MAXIMIZED | WF_SNAPPED)) != 0 {
        let mut s = snap::MAXIMIZE;
        if (w.flags & WF_SNAPPED) != 0 {
            let left = w.rect.x < a.x + a.w / 4;
            let right = w.rect.x + w.rect.w > a.x + a.w - a.w / 4;
            s = if left && !right { snap::LEFT } else if right && !left { snap::RIGHT } else { snap::MAXIMIZE };
        }
        let keep = w.restore;
        snap_window(wm, win, s, mon);
        if let Some(w) = comp(wm).get_mut(win) {
            w.restore = Rect::new(b.x + (keep.x - a.x), b.y + (keep.y - a.y), keep.w, keep.h);
        }
    } else {
        let mut r = w.rect;
        r.x = b.x + (r.x - a.x) * b.w / (if a.w != 0 { a.w } else { 1 });
        r.y = b.y + (r.y - a.y) * b.h / (if a.h != 0 { a.h } else { 1 });
        if r.w > b.w {
            r.w = b.w;
        }
        if r.h > b.h {
            r.h = b.h;
        }
        comp(wm).set_rect(win, r);
    }
    if let Some(w) = comp(wm).get(win).copied() {
        apply_dpi(wm, &w);
    }
}

pub fn switch_desktop(wm: &mut ShellWm, n: i32) {
    let c = comp(wm);
    if n < 0 || n >= wm.ndesktops || n == c.cur_desktop {
        return;
    }
    let f = c.get(c.focus).copied();
    if let Some(f) = f {
        if (f.flags & WF_STICKY) == 0 {
            c.post_event(f.id, ShellEvent { ev_type: ev::BLUR, x: 0, y: 0, button: 0, key: 0, mods: 0 });
            c.focus = 0;
        }
    }
    c.cur_desktop = n;
    c.grab_win = 0;
    c.capture = 0;
    c.press_win = 0;
    c.damage_all();
    for i in (0..c.nwin as usize).rev() {
        let id = c.order[i];
        if let Some(w) = c.get(id).copied() {
            if c.is_shown(&w) && (w.flags & WF_NOFOCUS) == 0 {
                c.focus(id);
                break;
            }
        }
    }
    if wm.tiling {
        retile(wm);
    }
    c.notify(0);
}

pub fn move_to_desktop(wm: &mut ShellWm, win: i32, n: i32) -> bool {
    let c = comp(wm);
    let Some(w) = c.get(win).copied() else { return false };
    if n < 0 || n >= wm.ndesktops {
        return false;
    }
    if w.desktop == n {
        return true;
    }
    let had_focus = c.focus == win;
    if let Some(w) = c.get_mut(win) {
        w.desktop = n;
    }
    c.damage_all();
    if !c.get(win).map_or(false, |w| c.is_shown(w)) && had_focus {
        c.focus = 0;
        c.post_event(win, ShellEvent { ev_type: ev::BLUR, x: 0, y: 0, button: 0, key: 0, mods: 0 });
        for i in (0..c.nwin as usize).rev() {
            let id = c.order[i];
            if let Some(o) = c.get(id).copied() {
                if c.is_shown(&o) && (o.flags & WF_NOFOCUS) == 0 {
                    c.focus(id);
                    break;
                }
            }
        }
    }
    if wm.tiling {
        retile(wm);
    }
    c.notify(win);
    true
}

pub fn set_tiling(wm: &mut ShellWm, on: bool) {
    wm.tiling = on;
    if on {
        retile(wm);
    }
}

pub fn retile(wm: &mut ShellWm) {
    let c = comp(wm);
    let mut ids = [0i32; crate::compositor::SHELL_MAX_WINDOWS];
    let mut n = 0usize;
    for i in 0..c.nwin as usize {
        let id = c.order[i];
        let Some(w) = c.get(id).copied() else { continue };
        if c.is_shown(&w) && (w.flags & (WF_NORESIZE | WF_NOCHROME | WF_TOPMOST)) == 0 {
            ids[n] = id;
            n += 1;
        }
    }
    if n == 0 {
        return;
    }
    let a = monitor_work_area(wm, 0);
    let g = wm.gap;
    let area = Rect::new(a.x + g, a.y + g, a.w - 2 * g, a.h - 2 * g);
    for &id in &ids[..n] {
        if let Some(w) = c.get_mut(id) {
            w.flags &= !WF_MAXIMIZED;
            w.flags |= WF_SNAPPED;
        }
    }
    if n == 1 {
        c.set_rect(ids[0], area);
        return;
    }
    let mw = area.w * wm.master_pct / 100;
    c.set_rect(ids[n - 1], Rect::new(area.x, area.y, mw - g / 2, area.h));
    let stack = n - 1;
    let sh = (area.h - (stack as i32 - 1) * g) / stack as i32;
    for i in 0..stack {
        let y = area.y + i as i32 * (sh + g);
        let h = if i == stack - 1 { area.y + area.h - y } else { sh };
        c.set_rect(ids[n - 2 - i], Rect::new(area.x + mw + g / 2, y, area.w - mw - g / 2, h));
    }
}

pub fn after_mouse(wm: &mut ShellWm) {
    let c = comp(wm);
    let g = c.grab_win;
    let wid = if g != 0 { g } else { wm.was_grab };
    let w = c.get(wid).copied();
    if g != 0 && c.grab_zone == zone::TITLE {
        if let Some(w) = w {
            let _ = w;
            let (s, mon) = detect_snap(wm, c.mouse_x, c.mouse_y);
            if s != wm.preview || mon != wm.preview_mon {
                if wm.preview != snap::NONE {
                    c.damage.add(snap_rect(wm, wm.preview_mon, wm.preview));
                }
                wm.preview = s;
                wm.preview_mon = mon;
                if s != snap::NONE {
                    c.damage.add(snap_rect(wm, mon, s));
                }
            }
        }
    } else if g == 0 && wm.was_grab != 0 {
        if wm.preview != snap::NONE {
            if let Some(w) = w {
                let win = w.id;
                let s = wm.preview;
                let mon = wm.preview_mon;
                c.damage.add(snap_rect(wm, mon, s));
                wm.preview = snap::NONE;
                snap_window(wm, win, s, mon);
            }
        }
        if let Some(w) = w {
            apply_dpi(wm, &w);
        }
        wm.preview = snap::NONE;
        if wm.tiling {
            retile(wm);
        }
    }
    wm.was_grab = g;
    if wm.focus_mode == FOCUS_FOLLOWS_MOUSE && g == 0 && c.capture == 0 {
        let (z, hw) = c.hit_test(c.mouse_x, c.mouse_y);
        if z != zone::NONE && hw != c.focus {
            c.focus(hw);
        }
    }
}

pub fn draw_preview(c: &mut Compositor, fb: *mut Fb, clip: Rect, wm: &ShellWm) {
    if wm.preview == snap::NONE {
        return;
    }
    let r = snap_rect(wm, wm.preview_mon, wm.preview);
    unsafe {
        ffi::fb_fill_round(fb, clip, r, 8, (c.theme.accent & 0x00FF_FFFF) | 0x3000_0000);
        let inside = Rect::new(r.x + 1, r.y + 1, r.w - 2, r.h - 2);
        ffi::fb_frame(fb, clip, r, c.theme.accent);
        ffi::fb_frame(fb, clip, inside, (c.theme.accent & 0x00FF_FFFF) | 0x8000_0000);
    }
}

pub fn install(wm: &mut ShellWm) {
    // SAFETY: the compositor pointer is live; the wm outlives the overlay registration.
    unsafe {
        comp_add_overlay(wm.comp, Some(wm_draw_preview), wm as *mut ShellWm as *mut c_void);
    }
}

/// The snap layout a snapped window fills on `mon` (`snap::NONE` when it fills none).
pub fn current_snap(wm: &ShellWm, w: &Window, mon: i32) -> Snap {
    if (w.flags & WF_SNAPPED) == 0 {
        return snap::NONE;
    }
    (snap::LEFT..=snap::BOTTOM).find(|&s| s != snap::MAXIMIZE && snap_rect(wm, mon, s) == w.rect).unwrap_or(snap::NONE)
}

/// Always on top: topmost windows stay above all others (the compositor keeps them at the top of the z-order).
pub fn toggle_topmost(c: &mut Compositor, id: i32) {
    let Some(w) = c.get_mut(id) else { return };
    w.flags ^= WF_TOPMOST;
    c.lower(id); // re-insert at the top of the band the window now belongs to
    c.raise(id);
    c.focus(id);
    c.damage_all();
}

/// Window-manager commands (the actions behind the shortcuts in [`crate::shortcuts`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cmd {
    SnapLeft,
    SnapRight,
    /// Maximize; on a half: its top quarter; on a bottom quarter: the half.
    Up,
    /// Restore or minimize; on a half: its bottom quarter; on a top quarter: the half.
    Down,
    MonitorLeft,
    MonitorRight,
    Tile,
    OnTop,
    Desktop(i32),
    SendToDesktop(i32),
    /// Snap to a layout; the same layout again puts the window back.
    Snap(Snap),
    /// Move the window by this many [`NUDGE`] steps (x, y).
    Nudge(i32, i32),
    /// Resize around the centre by this many percent (negative: smaller).
    Grow(i32),
    /// Full work-area width, keeping height and top.
    Wide,
    /// Undo a snap or maximize.
    Restore,
    /// Focus the nearest window to the left (0), right (1), above (2) or below (3).
    Focus(i32),
    /// Focus the next (1) or previous (-1) window by creation order.
    Cycle(i32),
    /// Send the window to the next or previous desktop and go there.
    SendFollow(i32),
    /// Overlap the windows in a staircase.
    Cascade,
    /// Tiling: widen (+) or narrow (-) the main window by this many percent.
    Master(i32),
}

/// Pixels one [`Cmd::Nudge`] step moves a window.
pub const NUDGE: i32 = 40;

/// The windows [`Cmd::Focus`], [`Cmd::Cycle`] and [`Cmd::Cascade`] work on, in creation order.
fn shown_ids(c: &Compositor) -> alloc::vec::Vec<i32> {
    let mut v: alloc::vec::Vec<i32> = (0..c.nwin as usize)
        .filter_map(|i| c.get(c.order[i]).copied())
        .filter(|w| c.is_shown(w) && (w.flags & WF_NOFOCUS) == 0)
        .map(|w| w.id)
        .collect();
    v.sort_unstable();
    v
}

/// The window nearest in direction `dir` (see [`Cmd::Focus`]) from `from`'s centre; sideways drift counts double.
pub fn neighbour(c: &Compositor, from: i32, dir: i32) -> Option<i32> {
    let r = c.get(from)?.rect;
    let (cx, cy) = (r.x + r.w / 2, r.y + r.h / 2);
    shown_ids(c).into_iter().filter(|&id| id != from).filter_map(|id| {
        let o = c.get(id)?.rect;
        let (dx, dy) = (o.x + o.w / 2 - cx, o.y + o.h / 2 - cy);
        let (main, side) = match dir {
            0 => (-dx, dy),
            1 => (dx, dy),
            2 => (-dy, dx),
            _ => (dy, dx),
        };
        (main > 0).then_some((main + 2 * side.abs(), id))
    }).min().map(|(_, id)| id)
}

/// Runs a command on the focused window (or the desktop). True when it applied.
pub fn command(wm: &mut ShellWm, cmd: Cmd) -> bool {
    let c = comp(wm);
    let f = c.focus;
    match cmd {
        Cmd::Desktop(n) => {
            switch_desktop(wm, n);
            return true;
        }
        Cmd::SendToDesktop(n) => return f != 0 && move_to_desktop(wm, f, n),
        Cmd::SendFollow(d) => {
            let n = c.cur_desktop + d;
            if f == 0 || n < 0 || n >= wm.ndesktops || !move_to_desktop(wm, f, n) {
                return false;
            }
            switch_desktop(wm, n);
            comp(wm).focus(f);
            return true;
        }
        Cmd::Master(d) => {
            wm.master_pct = (wm.master_pct + d).clamp(30, 70);
            if wm.tiling {
                retile(wm);
            }
            return true;
        }
        Cmd::Focus(dir) => {
            let to = if f == 0 { shown_ids(c).last().copied() } else { neighbour(c, f, dir) };
            return to.is_some_and(|id| {
                c.raise(id);
                c.focus(id);
                true
            });
        }
        Cmd::Cycle(d) => {
            let ids = shown_ids(c);
            let Some(at) = ids.iter().position(|&i| i == f).or(if ids.is_empty() { None } else { Some(0) }) else { return false };
            let id = ids[(at as i32 + d).rem_euclid(ids.len() as i32) as usize];
            c.raise(id);
            c.focus(id);
            return true;
        }
        Cmd::Cascade => {
            if wm.tiling {
                set_tiling(wm, false);
            }
            let a = monitor_work_area(wm, 0);
            let (w, h) = (a.w * 6 / 10, a.h * 7 / 10);
            let mut n = 0;
            for id in shown_ids(c) {
                let Some(win) = c.get(id).copied() else { continue };
                if (win.flags & (WF_NORESIZE | WF_NOCHROME | WF_TOPMOST)) != 0 {
                    continue;
                }
                if let Some(m) = c.get_mut(id) {
                    m.flags &= !(WF_MAXIMIZED | WF_SNAPPED);
                }
                let step = (n % 8) * 36;
                c.set_rect(id, Rect::new(a.x + 24 + step, a.y + 24 + step, w.max(win.min_w), h.max(win.min_h)));
                c.raise(id);
                n += 1;
            }
            c.damage_all();
            return n > 0;
        }
        Cmd::Tile => {
            set_tiling(wm, !wm.tiling);
            return true;
        }
        _ => {}
    }
    let Some(w) = c.get(f).copied() else { return false };
    let mon = monitor_at(wm, w.rect.x + w.rect.w / 2, w.rect.y + w.rect.h / 2);
    let wa = monitor_work_area(wm, mon);
    let left_half = (w.flags & WF_SNAPPED) != 0 && w.rect.x < wa.x + 4;
    let right_half = (w.flags & WF_SNAPPED) != 0 && w.rect.x > wa.x + 4;
    let free = (w.flags & WF_NORESIZE) == 0;
    match cmd {
        Cmd::Snap(s) if current_snap(wm, &w, mon) == s => unsnap(wm, f),
        Cmd::Snap(s) => return snap_window(wm, f, s, mon),
        Cmd::Restore => {
            if (w.flags & (WF_SNAPPED | WF_MAXIMIZED)) == 0 {
                return false;
            }
            unsnap(wm, f);
        }
        Cmd::Nudge(dx, dy) => {
            let (nx, ny) = (w.rect.x + dx * NUDGE, w.rect.y + dy * NUDGE);
            // keep a corner of the title bar reachable
            let r = Rect::new(nx.clamp(wa.x + 80 - w.rect.w, wa.x + wa.w - 80), ny.clamp(wa.y, wa.y + wa.h - 40), w.rect.w, w.rect.h);
            if let Some(m) = c.get_mut(f) {
                m.flags &= !(WF_MAXIMIZED | WF_SNAPPED);
            }
            c.set_rect(f, r);
        }
        Cmd::Grow(pct) if free => {
            let nw = (w.rect.w * (100 + pct) / 100).clamp(w.min_w.max(120), wa.w);
            let nh = (w.rect.h * (100 + pct) / 100).clamp(w.min_h.max(80), wa.h);
            let x = (w.rect.x + (w.rect.w - nw) / 2).clamp(wa.x, (wa.x + wa.w - nw).max(wa.x));
            let y = (w.rect.y + (w.rect.h - nh) / 2).clamp(wa.y, (wa.y + wa.h - nh).max(wa.y));
            if let Some(m) = c.get_mut(f) {
                m.flags &= !(WF_MAXIMIZED | WF_SNAPPED);
            }
            c.set_rect(f, Rect::new(x, y, nw, nh));
        }
        Cmd::Wide if free => {
            if let Some(m) = c.get_mut(f) {
                m.flags &= !(WF_MAXIMIZED | WF_SNAPPED);
            }
            c.set_rect(f, Rect::new(wa.x, w.rect.y, wa.w, w.rect.h));
        }
        Cmd::Grow(_) | Cmd::Wide => return false,
        Cmd::OnTop => toggle_topmost(c, f),
        Cmd::MonitorLeft if mon > 0 => move_to_monitor(wm, f, mon - 1),
        Cmd::MonitorRight if mon + 1 < wm.nmon => move_to_monitor(wm, f, mon + 1),
        Cmd::MonitorLeft | Cmd::MonitorRight => return false,
        Cmd::SnapLeft if right_half => unsnap(wm, f),
        Cmd::SnapLeft => {
            snap_window(wm, f, snap::LEFT, mon);
        }
        Cmd::SnapRight if left_half => unsnap(wm, f),
        Cmd::SnapRight => {
            snap_window(wm, f, snap::RIGHT, mon);
        }
        // snap layouts: a half goes to its top or bottom quarter, a quarter back to its half
        Cmd::Up => {
            let to = match current_snap(wm, &w, mon) {
                snap::LEFT => snap::TL,
                snap::RIGHT => snap::TR,
                snap::BL => snap::LEFT,
                snap::BR => snap::RIGHT,
                _ => snap::MAXIMIZE,
            };
            snap_window(wm, f, to, mon);
        }
        Cmd::Down => {
            let to = match current_snap(wm, &w, mon) {
                snap::LEFT => snap::BL,
                snap::RIGHT => snap::BR,
                snap::TL => snap::LEFT,
                snap::TR => snap::RIGHT,
                _ => snap::NONE,
            };
            if to != snap::NONE {
                snap_window(wm, f, to, mon);
            } else if (w.flags & (WF_MAXIMIZED | WF_SNAPPED)) != 0 {
                unsnap(wm, f);
            } else {
                c.minimize(f);
            }
        }
        _ => {}
    }
    true
}

/// The built-in window-manager chords (C ABI `wm_key`, tests). The desktop uses [`crate::shortcuts`] instead, so
/// rebinding works there.
pub fn key(wm: &mut ShellWm, key: u32, down: bool, mods: u32) -> bool {
    if (mods & MOD_SUPER) == 0 {
        return false;
    }
    if !down {
        return true;
    }
    use crate::compositor::{KEY_DOWN, KEY_LEFT, KEY_RIGHT, KEY_UP};
    let shift = (mods & MOD_SHIFT) != 0;
    if key >= b'1' as u32 && key < b'1' as u32 + wm.ndesktops as u32 {
        let n = (key - b'1' as u32) as i32;
        command(wm, if shift { Cmd::SendToDesktop(n) } else { Cmd::Desktop(n) });
        return true;
    }
    let cmd = match key {
        k if k == b't' as u32 || k == b'T' as u32 => if (mods & MOD_CTRL) != 0 { Cmd::OnTop } else { Cmd::Tile },
        KEY_LEFT if shift => Cmd::MonitorLeft,
        KEY_RIGHT if shift => Cmd::MonitorRight,
        KEY_LEFT => Cmd::SnapLeft,
        KEY_RIGHT => Cmd::SnapRight,
        KEY_UP => Cmd::Up,
        KEY_DOWN => Cmd::Down,
        _ => return false,
    };
    command(wm, cmd);
    true
}

// ---------------------------------------------------------------- C ABI

#[no_mangle]
pub unsafe extern "C" fn wm_init(wm: *mut ShellWm, c: *mut Compositor) {
    if let Some(wm) = unsafe { wm.as_mut() } {
        init(wm, c);
    }
}

#[no_mangle]
pub unsafe extern "C" fn wm_add_monitor(wm: *mut ShellWm, r: Rect, scale: u32, name: *const c_char) -> bool {
    match unsafe { wm.as_mut() } {
        Some(wm) => add_monitor(wm, r, scale, unsafe { ffi::c_bytes(name) }),
        None => false,
    }
}

#[no_mangle]
pub unsafe extern "C" fn wm_monitor_at(wm: *const ShellWm, x: i32, y: i32) -> i32 {
    unsafe { wm.as_ref() }.map_or(0, |wm| monitor_at(wm, x, y))
}

#[no_mangle]
pub unsafe extern "C" fn wm_monitor_work_area(wm: *const ShellWm, mon: i32) -> Rect {
    unsafe { wm.as_ref() }.map_or(Rect::new(0, 0, 0, 0), |wm| monitor_work_area(wm, mon))
}

#[no_mangle]
pub unsafe extern "C" fn wm_snap_rect(wm: *const ShellWm, mon: i32, s: Snap) -> Rect {
    unsafe { wm.as_ref() }.map_or(Rect::new(0, 0, 0, 0), |wm| snap_rect(wm, mon, s))
}

#[no_mangle]
pub unsafe extern "C" fn wm_detect_snap(wm: *const ShellWm, x: i32, y: i32, mon: *mut i32) -> Snap {
    match unsafe { wm.as_ref() } {
        Some(wm) => {
            let (s, m) = detect_snap(wm, x, y);
            if !mon.is_null() {
                unsafe { *mon = m };
            }
            s
        }
        None => snap::NONE,
    }
}

#[no_mangle]
pub unsafe extern "C" fn wm_snap_window(wm: *mut ShellWm, win: i32, s: Snap, mon: i32) -> bool {
    match unsafe { wm.as_mut() } {
        Some(wm) => snap_window(wm, win, s, mon),
        None => false,
    }
}

#[no_mangle]
pub unsafe extern "C" fn wm_unsnap(wm: *mut ShellWm, win: i32) {
    if let Some(wm) = unsafe { wm.as_mut() } {
        unsnap(wm, win);
    }
}

#[no_mangle]
pub unsafe extern "C" fn wm_after_mouse(wm: *mut ShellWm) {
    if let Some(wm) = unsafe { wm.as_mut() } {
        after_mouse(wm);
    }
}

#[no_mangle]
pub unsafe extern "C" fn wm_key(wm: *mut ShellWm, key: u32, down: bool, mods: u32) -> bool {
    match unsafe { wm.as_mut() } {
        Some(wm) => self::key(wm, key, down, mods),
        None => false,
    }
}

#[no_mangle]
pub unsafe extern "C" fn wm_switch_desktop(wm: *mut ShellWm, n: i32) {
    if let Some(wm) = unsafe { wm.as_mut() } {
        switch_desktop(wm, n);
    }
}

#[no_mangle]
pub unsafe extern "C" fn wm_move_to_desktop(wm: *mut ShellWm, win: i32, n: i32) -> bool {
    match unsafe { wm.as_mut() } {
        Some(wm) => move_to_desktop(wm, win, n),
        None => false,
    }
}

#[no_mangle]
pub unsafe extern "C" fn wm_move_to_monitor(wm: *mut ShellWm, win: i32, mon: i32) {
    if let Some(wm) = unsafe { wm.as_mut() } {
        move_to_monitor(wm, win, mon);
    }
}

#[no_mangle]
pub unsafe extern "C" fn wm_set_tiling(wm: *mut ShellWm, on: bool) {
    if let Some(wm) = unsafe { wm.as_mut() } {
        set_tiling(wm, on);
    }
}

#[no_mangle]
pub unsafe extern "C" fn wm_retile(wm: *mut ShellWm) {
    if let Some(wm) = unsafe { wm.as_mut() } {
        retile(wm);
    }
}

#[no_mangle]
pub unsafe extern "C" fn wm_draw_preview(c: *mut Compositor, fb: *mut Fb, clip: Rect, user: *mut c_void) {
    if let (Some(c), Some(wm)) = (unsafe { c.as_mut() }, unsafe { (user as *const ShellWm).as_ref() }) {
        draw_preview(c, fb, clip, wm);
        let mut view = unsafe { *fb };
        view.scale = c.scale_pct as i32;
        crate::snaplayouts::draw(wm, c, &mut view, c.clip_logical(clip));
    }
}

#[no_mangle]
pub unsafe extern "C" fn wm_install(wm: *mut ShellWm) {
    if let Some(wm) = unsafe { wm.as_mut() } {
        install(wm);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::boxed::Box;
    use crate::compositor::Compositor;
    use core::mem::{offset_of, size_of};

    fn setup() -> (&'static mut ShellWm, &'static mut Compositor) {
        let c = Box::leak(Box::new(unsafe { core::mem::zeroed::<Compositor>() }));
        c.init(1920, 1080);
        c.bottom_reserve = 48;
        c.work_area = Rect::new(0, 0, 1920, 1032);
        let wm = Box::leak(Box::new(unsafe { core::mem::zeroed::<ShellWm>() }));
        init(wm, c);
        (wm, c)
    }

    #[test]
    fn layout_matches_c() {
        assert_eq!(size_of::<Monitor>(), 36);
        assert_eq!(size_of::<ShellWm>(), 216);
        assert_eq!(offset_of!(ShellWm, mon), 8);
        assert_eq!(offset_of!(ShellWm, nmon), 152);
        assert_eq!(offset_of!(ShellWm, focus_mode), 156);
        assert_eq!(offset_of!(ShellWm, tiling), 160);
        assert_eq!(offset_of!(ShellWm, gap), 164);
        assert_eq!(offset_of!(ShellWm, ndesktops), 168);
        assert_eq!(offset_of!(ShellWm, preview), 172);
        assert_eq!(offset_of!(ShellWm, master_pct), 184);
    }

    #[test]
    fn snap_rects_have_half_gaps_on_interior_edges() {
        let (wm, _c) = setup();
        assert_eq!(snap_rect(wm, 0, snap::LEFT), Rect::new(0, 0, 957, 1032));
        assert_eq!(snap_rect(wm, 0, snap::RIGHT), Rect::new(963, 0, 957, 1032));
        assert_eq!(snap_rect(wm, 0, snap::TL), Rect::new(0, 0, 957, 513));
        assert_eq!(snap_rect(wm, 0, snap::TR), Rect::new(963, 0, 957, 513));
        assert_eq!(snap_rect(wm, 0, snap::MAXIMIZE), Rect::new(0, 0, 1920, 1032));
        assert_eq!(snap_rect(wm, 0, snap::THIRD_C), Rect::new(643, 0, 634, 1032));
    }

    #[test]
    fn snap_window_sets_flags_and_restore() {
        let (wm, c) = setup();
        let id = c.create(b"Snap", Rect::new(100, 100, 400, 300), 0, 1);
        assert!(snap_window(wm, id, snap::LEFT, 0));
        let w = c.get(id).unwrap();
        assert_eq!((w.flags & WF_SNAPPED) != 0, true);
        assert_eq!(w.rect, Rect::new(0, 0, 957, 1032));
        assert_eq!(w.restore, Rect::new(100, 100, 400, 300));
        unsnap(wm, id);
        let w = c.get(id).unwrap();
        assert_eq!(w.rect, Rect::new(100, 100, 400, 300));
        assert_eq!((w.flags & WF_SNAPPED) != 0, false);
    }

    #[test]
    fn thirds_halves_and_toggle() {
        let (wm, c) = setup();
        let id = c.create(b"W", Rect::new(300, 200, 400, 300), 0, 1);
        c.focus(id);
        assert!(command(wm, Cmd::Snap(snap::TOP)));
        assert_eq!(c.get(id).unwrap().rect, snap_rect(wm, 0, snap::TOP));
        assert_eq!(snap_rect(wm, 0, snap::TOP).w, 1920);
        assert!(command(wm, Cmd::Snap(snap::BOTTOM)));
        assert_eq!(c.get(id).unwrap().rect.y, snap_rect(wm, 0, snap::BOTTOM).y);
        assert!(command(wm, Cmd::Snap(snap::THIRD_R)));
        // the same layout again puts the window back where it was
        assert!(command(wm, Cmd::Snap(snap::THIRD_R)));
        assert_eq!(c.get(id).unwrap().rect, Rect::new(300, 200, 400, 300));
        assert!(!command(wm, Cmd::Restore), "nothing to restore");
        command(wm, Cmd::Snap(snap::LEFT));
        assert!(command(wm, Cmd::Restore));
        assert_eq!(c.get(id).unwrap().rect, Rect::new(300, 200, 400, 300));
    }

    #[test]
    fn nudge_grow_and_wide_stay_on_screen() {
        let (wm, c) = setup();
        let id = c.create(b"W", Rect::new(300, 200, 400, 300), 0, 1);
        c.focus(id);
        command(wm, Cmd::Nudge(1, -1));
        assert_eq!(c.get(id).unwrap().rect, Rect::new(340, 160, 400, 300));
        for _ in 0..100 { command(wm, Cmd::Nudge(1, 1)); }
        let r = c.get(id).unwrap().rect;
        assert!(r.x < 1920 && r.x + r.w > 0 && r.y < 1032, "title bar stays reachable: {r:?}");
        for _ in 0..100 { command(wm, Cmd::Nudge(-1, -1)); }
        let r = c.get(id).unwrap().rect;
        assert!(r.x + r.w >= 80 && r.y >= 0);
        c.set_rect(id, Rect::new(500, 300, 400, 300));
        command(wm, Cmd::Grow(10));
        let r = c.get(id).unwrap().rect;
        assert_eq!((r.w, r.h), (440, 330));
        assert_eq!((r.x, r.y), (480, 285), "grows around its centre");
        command(wm, Cmd::Grow(-10));
        assert!(c.get(id).unwrap().rect.w < 440);
        for _ in 0..40 { command(wm, Cmd::Grow(50)); }
        let r = c.get(id).unwrap().rect;
        assert!(r.w <= 1920 && r.h <= 1032);
        c.set_rect(id, Rect::new(500, 300, 400, 300));
        assert!(command(wm, Cmd::Wide));
        assert_eq!(c.get(id).unwrap().rect, Rect::new(0, 300, 1920, 300));
    }

    #[test]
    fn focus_by_direction_cycle_and_cascade() {
        let (wm, c) = setup();
        let a = c.create(b"A", Rect::new(0, 100, 300, 300), 0, 1);
        let b = c.create(b"B", Rect::new(600, 100, 300, 300), 0, 1);
        let d = c.create(b"D", Rect::new(600, 600, 300, 300), 0, 1);
        c.focus(a);
        assert!(command(wm, Cmd::Focus(1)));
        assert_eq!(c.focus, b, "right of A is B, not the one far below");
        assert!(command(wm, Cmd::Focus(3)));
        assert_eq!(c.focus, d);
        assert!(command(wm, Cmd::Focus(2)));
        assert_eq!(c.focus, b);
        assert!(command(wm, Cmd::Focus(0)));
        assert_eq!(c.focus, a);
        assert!(!command(wm, Cmd::Focus(0)), "nothing further left");
        assert_eq!(c.focus, a);
        assert!(command(wm, Cmd::Cycle(1)));
        assert_eq!(c.focus, b);
        assert!(command(wm, Cmd::Cycle(-1)));
        assert!(command(wm, Cmd::Cycle(-1)));
        assert_eq!(c.focus, d, "wraps backwards");
        assert!(command(wm, Cmd::Cascade));
        let (ra, rb, rd) = (c.get(a).unwrap().rect, c.get(b).unwrap().rect, c.get(d).unwrap().rect);
        assert_eq!((rb.x - ra.x, rb.y - ra.y), (36, 36));
        assert_eq!((rd.x - rb.x, rd.y - rb.y), (36, 36));
        assert_eq!(ra.w, rb.w);
    }

    #[test]
    fn send_follow_and_master_width() {
        let (wm, c) = setup();
        wm.ndesktops = 4;
        let id = c.create(b"W", Rect::new(300, 200, 400, 300), 0, 1);
        c.focus(id);
        assert!(command(wm, Cmd::SendFollow(1)));
        assert_eq!((c.cur_desktop, c.get(id).unwrap().desktop, c.focus), (1, 1, id));
        assert!(!command(wm, Cmd::SendFollow(-2)), "no desktop before the first");
        wm.master_pct = 55;
        assert!(command(wm, Cmd::Master(5)));
        assert_eq!(wm.master_pct, 60);
        for _ in 0..20 { command(wm, Cmd::Master(5)); }
        assert_eq!(wm.master_pct, 70);
        for _ in 0..20 { command(wm, Cmd::Master(-5)); }
        assert_eq!(wm.master_pct, 30);
    }

    #[test]
    fn tiling_masters_the_most_recent_window() {
        let (wm, c) = setup();
        let a = c.create(b"A", Rect::new(0, 0, 200, 200), 0, 1);
        let b = c.create(b"B", Rect::new(0, 0, 200, 200), 0, 1);
        set_tiling(wm, true);
        let wa = c.get(a).unwrap().rect;
        let wb = c.get(b).unwrap().rect;
        // Master (B, most recently raised) is on the left, the stack (A) fills the right.
        assert!(wb.x < wa.x);
        assert!(wa.w > 0 && wa.h > 0 && wb.w > 0 && wb.h > 0);
    }

    #[test]
    fn keyboard_snaps_and_switches_desktops() {
        let (wm, c) = setup();
        let id = c.create(b"Keys", Rect::new(300, 200, 400, 300), 0, 1);
        assert!(key(wm, crate::compositor::KEY_LEFT, true, MOD_SUPER));
        assert_eq!(c.get(id).unwrap().rect, Rect::new(0, 0, 957, 1032));
        assert!(key(wm, b'2' as u32, true, MOD_SUPER));
        assert_eq!(c.cur_desktop, 1);
        assert!(!c.is_shown(c.get(id).unwrap()));
        assert!(key(wm, b'1' as u32, true, MOD_SUPER));
        assert_eq!(c.cur_desktop, 0);
    }

    #[test]
    fn super_up_and_down_move_a_half_through_its_quarters() {
        let (wm, c) = setup();
        let id = c.create(b"Q", Rect::new(300, 200, 400, 300), 0, 1);
        c.focus(id);
        let up = crate::compositor::KEY_UP;
        let down = crate::compositor::KEY_DOWN;
        key(wm, crate::compositor::KEY_LEFT, true, MOD_SUPER);
        assert_eq!(current_snap(wm, c.get(id).unwrap(), 0), snap::LEFT);
        key(wm, up, true, MOD_SUPER);
        assert_eq!(c.get(id).unwrap().rect, snap_rect(wm, 0, snap::TL));
        key(wm, down, true, MOD_SUPER);
        assert_eq!(current_snap(wm, c.get(id).unwrap(), 0), snap::LEFT);
        key(wm, down, true, MOD_SUPER);
        assert_eq!(c.get(id).unwrap().rect, snap_rect(wm, 0, snap::BL));
        key(wm, up, true, MOD_SUPER);
        assert_eq!(current_snap(wm, c.get(id).unwrap(), 0), snap::LEFT);
        key(wm, crate::compositor::KEY_RIGHT, true, MOD_SUPER); // back to where it was
        assert_eq!(c.get(id).unwrap().rect, Rect::new(300, 200, 400, 300));
    }

    #[test]
    fn ctrl_super_t_keeps_a_window_on_top() {
        let (wm, c) = setup();
        let a = c.create(b"A", Rect::new(0, 0, 200, 200), 0, 1);
        let b = c.create(b"B", Rect::new(0, 0, 200, 200), 0, 1);
        c.focus(a);
        key(wm, b't' as u32, true, MOD_SUPER | MOD_CTRL);
        assert!(c.get(a).unwrap().flags & WF_TOPMOST != 0);
        assert!(!wm.tiling, "Ctrl+Super+T is not the tiling toggle");
        c.raise(b);
        c.focus(b);
        assert_eq!(c.order[c.nwin as usize - 1], a, "b raised still stays under the pinned window");
        c.focus(a);
        key(wm, b't' as u32, true, MOD_SUPER | MOD_CTRL);
        assert!(c.get(a).unwrap().flags & WF_TOPMOST == 0);
        c.raise(b);
        assert_eq!(c.order[c.nwin as usize - 1], b);
    }
}