//! Alt+Tab: an overlay of window thumbnails, most recently focused first. Alt+Tab opens it on the previous window,
//! further Tabs (Shift: backwards) move the selection, releasing Alt switches, Esc cancels.

use crate::compositor::{Compositor, WF_MINIMIZED};
use crate::draw::Rect;
use crate::ffi::{self, Fb};
use crate::taskbar;

/// Most windows the switcher lists.
pub const MAX: usize = 16;

#[repr(C)]
#[derive(Clone, Copy)]
pub struct Switcher {
    pub open: bool,
    pub sel: i32,
    pub n: i32,
    pub ids: [i32; MAX],
    /// The modifiers of the chord that opened it (Alt and/or Super): releasing them switches.
    pub hold: u32,
}

impl Switcher {
    pub const EMPTY: Self = Self { open: false, sel: 0, n: 0, ids: [0; MAX], hold: 0 };
}

/// Taskbar windows (current desktop) by focus recency, most recent first; never-focused windows newest first.
pub fn mru(c: &Compositor) -> ([i32; MAX], i32) {
    let all = taskbar::collect(c);
    let mut v: alloc::vec::Vec<(u32, i32)> =
        all.iter().filter(|&&id| id != 0).filter_map(|&id| c.get(id).map(|w| (w.used, id))).collect();
    v.sort_unstable_by(|a, b| b.cmp(a));
    let mut ids = [0; MAX];
    for (slot, &(_, id)) in ids.iter_mut().zip(v.iter()) {
        *slot = id;
    }
    (ids, v.len().min(MAX) as i32)
}

/// Alt+Tab (or Alt+Shift+Tab when `back`): open on the window before the focused one, or move the selection.
pub fn step(s: &mut Switcher, c: &mut Compositor, back: bool) {
    if !s.open {
        let (ids, n) = mru(c);
        if n == 0 {
            return;
        }
        *s = Switcher { open: true, sel: 0, n, ids, hold: s.hold };
        let first = if ids[0] == c.focus { 1 } else { 0 };
        s.sel = if back { n - 1 } else { first.min(n - 1) };
    } else {
        s.sel = (s.sel + if back { s.n - 1 } else { 1 }) % s.n;
    }
    c.damage_all();
}

/// Alt released: switch to the selected window.
pub fn commit(s: &mut Switcher, c: &mut Compositor) {
    if !s.open {
        return;
    }
    s.open = false;
    let id = s.ids[s.sel as usize];
    if let Some(w) = c.get(id).copied() {
        if (w.flags & WF_MINIMIZED) != 0 {
            c.restore(id);
        } else {
            c.raise(id);
            c.focus(id);
        }
    }
    c.damage_all();
}

pub fn cancel(s: &mut Switcher, c: &mut Compositor) {
    if s.open {
        s.open = false;
        c.damage_all();
    }
}

const TILE_W: i32 = 208;
const THUMB_H: i32 = 128;
const TILE_H: i32 = THUMB_H + 36;
const GAP: i32 = 12;

/// Where tile `i` goes: a centred grid that wraps to the screen width.
pub fn tile_rect(s: &Switcher, c: &Compositor, i: i32) -> Rect {
    let cols = ((c.lw() - 80 + GAP) / (TILE_W + GAP)).clamp(1, s.n.max(1));
    let rows = (s.n + cols - 1) / cols;
    let (pw, ph) = (cols * (TILE_W + GAP) - GAP, rows * (TILE_H + GAP) - GAP);
    let (x0, y0) = ((c.lw() - pw) / 2, (c.lh() - ph) / 2);
    Rect::new(x0 + (i % cols) * (TILE_W + GAP), y0 + (i / cols) * (TILE_H + GAP), TILE_W, TILE_H)
}

/// A window's live picture scaled into `area` (aspect kept); its app tile when there is no picture (minimized).
/// Shared by Alt+Tab and the taskbar's hover previews.
pub fn thumb(c: &Compositor, fb: *mut Fb, clip: Rect, area: Rect, w: &crate::compositor::Window) {
    if !w.client.is_null() && w.client_w > 0 && w.client_h > 0 && (w.flags & WF_MINIMIZED) == 0 {
        let (mut tw, mut th) = (area.w, area.w * w.client_h / w.client_w);
        if th > area.h {
            th = area.h;
            tw = (area.h * w.client_w / w.client_h).max(1);
        }
        let r = Rect::new(area.x + (area.w - tw) / 2, area.y + (area.h - th) / 2, tw, th);
        unsafe { ffi::fb_blit_scaled(fb, clip, r, w.client, w.client_w, w.client_h, w.client_stride) };
    } else {
        let sz = 48.min(area.h - 8);
        taskbar::draw_app_tile(fb, clip, Rect::new(area.x + (area.w - sz) / 2, area.y + (area.h - sz) / 2, sz, sz), taskbar::title(w), c.tile_radius(sz));
    }
}

pub fn draw(s: &Switcher, c: &Compositor, fb: *mut Fb, clip: Rect) {
    if !s.open || s.n == 0 {
        return;
    }
    let t = &c.theme;
    let (a, b) = (tile_rect(s, c, 0), tile_rect(s, c, s.n - 1));
    let top_right = tile_rect(s, c, ((c.lw() - 80 + GAP) / (TILE_W + GAP)).clamp(1, s.n) - 1);
    let panel = Rect::new(a.x - 16, a.y - 16, top_right.x + TILE_W - a.x + 32, b.y + TILE_H - a.y + 32);
    unsafe {
        ffi::fb_shadow(fb, clip, panel, 14, 24, 8, 0x6000_0000);
        ffi::fb_fill_round(fb, clip, panel, 14, (t.surface & 0x00FF_FFFF) | 0xF000_0000);
    }
    for i in 0..s.n {
        let Some(w) = c.get(s.ids[i as usize]) else { continue };
        let r = tile_rect(s, c, i);
        if i == s.sel {
            unsafe {
                ffi::fb_fill_round(fb, clip, r, 10, (t.text & 0x00FF_FFFF) | 0x1800_0000);
                ffi::fb_stroke_round(fb, clip, r, 10, 2, t.accent);
            }
        }
        thumb(c, fb, clip, Rect::new(r.x + 8, r.y + 8, r.w - 16, THUMB_H - 8), w);
        let mut label = [0u8; 96];
        taskbar::ellipsize(&mut label, taskbar::title(w), r.w - 16);
        taskbar::text(fb, clip, r.x + 8, r.y + THUMB_H + 8, &label, if i == s.sel { t.text } else { t.text_dim });
    }
}

#[cfg(test)]
mod tests {
    use crate::compositor::{KEY_ALT, KEY_ESC, KEY_TAB, MOD_ALT, MOD_SHIFT};
    use crate::desktop::tests::desk;
    use crate::desktop::Desktop;
    use crate::draw::Rect;

    fn alt_tab(d: &mut Desktop, tabs: u32, shift: bool) {
        let m = MOD_ALT | if shift { MOD_SHIFT } else { 0 };
        d.key(KEY_ALT, 0, MOD_ALT, true);
        for _ in 0..tabs {
            d.key(KEY_TAB, 0, m, true);
            d.key(KEY_TAB, 0, m, false);
        }
        assert!(d.taskbar.sw.open, "the switcher shows while Alt is held");
        d.key(KEY_ALT, 0, 0, false);
        assert!(!d.taskbar.sw.open);
    }

    #[test]
    fn alt_tab_is_most_recent_first_and_switches_on_alt_release() {
        let _g = crate::test_lock();
        let (mut d, _b) = desk(1280, 720);
        let ids: alloc::vec::Vec<i32> = [&b"A"[..], b"B", b"C"]
            .iter()
            .map(|t| {
                let id = d.comp.create(t, Rect::new(100, 100, 300, 200), crate::compositor::WF_VISIBLE, 1);
                d.comp.focus(id);
                id
            })
            .collect();
        let (a, b, c) = (ids[0], ids[1], ids[2]);
        d.comp.focus(a); // focus history: a (latest), c, b
        alt_tab(&mut d, 1, false);
        assert_eq!(d.comp.focus, c, "one Tab: the previously used window, not the next by creation");
        alt_tab(&mut d, 1, false);
        assert_eq!(d.comp.focus, a, "Alt+Tab twice in a row flips between the last two");
        alt_tab(&mut d, 2, false);
        assert_eq!(d.comp.focus, b, "two Tabs reach the third most recent");
        let (order, n) = super::mru(&d.comp);
        assert_eq!(&order[..3], &[b, a, c], "the list is the focus history");
        alt_tab(&mut d, 1, true);
        assert_eq!(d.comp.focus, order[n as usize - 1], "Shift goes backwards: the least recent");
        d.comp.focus(c);
        // Esc cancels: the focus stays
        d.key(KEY_TAB, 0, MOD_ALT, true);
        d.key(KEY_ESC, 0, MOD_ALT, true);
        d.key(KEY_ALT, 0, 0, false);
        assert_eq!(d.comp.focus, c);
        // a minimized window is restored when picked
        d.comp.minimize(b); // history now c, a, ... and b (minimized) still listed
        let (order, _) = super::mru(&d.comp);
        let at = order.iter().position(|&id| id == b).unwrap() as u32;
        alt_tab(&mut d, at, false);
        assert_eq!(d.comp.focus, b);
        assert!(d.comp.get(b).unwrap().flags & crate::compositor::WF_MINIMIZED == 0);
    }

    #[test]
    fn switcher_draws_thumbnails_inside_the_screen() {
        let _g = crate::test_lock();
        let (mut d, _b) = desk(1280, 720);
        for _ in 0..9 {
            let id = d.comp.create(b"W", Rect::new(10, 10, 300, 200), crate::compositor::WF_VISIBLE, 1);
            d.comp.focus(id);
        }
        d.key(KEY_TAB, 0, MOD_ALT, true);
        let s = d.taskbar.sw;
        assert!(s.n >= 9, "{}", s.n);
        let screen = Rect::new(0, 0, d.comp.lw(), d.comp.lh());
        for i in 0..s.n {
            let r = super::tile_rect(&s, &d.comp, i);
            assert_eq!(r.intersect(screen), r, "tile {i} on screen");
        }
        d.render(); // the overlay with thumbnails draws without panicking
        d.key(KEY_ALT, 0, 0, false);
    }
}
