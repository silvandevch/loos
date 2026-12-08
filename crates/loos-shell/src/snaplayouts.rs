//! Snap layouts, as on Windows 11: resting the pointer on a window's maximize button for [`DELAY_MS`] opens a
//! panel of layouts (halves, two thirds + one third, thirds, quarters) drawn as small screens. Clicking a zone
//! snaps the window there. The panel closes when the pointer leaves it and the button, or on Esc.
//! State lives in the window manager, which draws it in its overlay; panel coordinates are logical px.
use crate::compositor::{zone, Compositor};
use crate::draw::Rect;
use crate::ffi::{self, Fb};
use crate::wm::{self, snap, ShellWm, Snap};

pub const DELAY_MS: u32 = 500;
const MINI_W: i32 = 76;
const MINI_H: i32 = 48;
const PAD: i32 = 12;

/// The layouts, each a set of zones.
pub const LAYOUTS: [&[Snap]; 4] = [
    &[snap::LEFT, snap::RIGHT],
    &[snap::TWO_THIRDS_L, snap::THIRD_R],
    &[snap::THIRD_L, snap::THIRD_C, snap::THIRD_R],
    &[snap::TL, snap::TR, snap::BL, snap::BR],
];

/// All-zero is valid (closed).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Layouts {
    /// Window whose maximize button is hovered (0 none) and since when.
    pub win: i32,
    pub since: u32,
    pub open: bool,
    /// Panel origin (logical px).
    pub x: i32,
    pub y: i32,
    /// Zone under the pointer: layout * 8 + zone + 1; 0 none.
    pub hot: i32,
}

pub fn panel(l: &Layouts) -> Rect {
    let n = LAYOUTS.len() as i32;
    Rect::new(l.x, l.y, n * MINI_W + (n + 1) * PAD, MINI_H + 2 * PAD)
}

fn mini(l: &Layouts, i: i32) -> Rect {
    Rect::new(l.x + PAD + i * (MINI_W + PAD), l.y + PAD, MINI_W, MINI_H)
}

/// Zone `z` of layout `i` inside its mini screen, scaled from the real snap rectangle.
fn zone_rect(wm: &ShellWm, mon: i32, l: &Layouts, i: i32, z: Snap) -> Rect {
    let m = mini(l, i);
    let a = wm::monitor_work_area(wm, mon);
    let r = wm::snap_rect(wm, mon, z);
    let sx = |v: i32| m.x + 2 + ((v - a.x) as i64 * (m.w - 4) as i64 / a.w.max(1) as i64) as i32;
    let sy = |v: i32| m.y + 2 + ((v - a.y) as i64 * (m.h - 4) as i64 / a.h.max(1) as i64) as i32;
    let (x0, y0, x1, y1) = (sx(r.x), sy(r.y), sx(r.x + r.w), sy(r.y + r.h));
    // a 2px gutter between neighbours, as on Windows
    Rect::new(x0 + 1, y0 + 1, (x1 - x0 - 2).max(2), (y1 - y0 - 2).max(2))
}

fn contains(r: Rect, x: i32, y: i32) -> bool {
    x >= r.x && y >= r.y && x < r.x + r.w && y < r.y + r.h
}

fn mon_of(wm: &ShellWm, c: &Compositor, win: i32) -> i32 {
    c.get(win).map_or(0, |w| wm::monitor_at(wm, w.rect.x + w.rect.w / 2, w.rect.y + w.rect.h / 2))
}

/// The (layout, zone) under a logical point.
fn zone_at(wm: &ShellWm, c: &Compositor, l: &Layouts, x: i32, y: i32) -> Option<(usize, usize)> {
    let mon = mon_of(wm, c, l.win);
    for (i, zs) in LAYOUTS.iter().enumerate() {
        for (k, &z) in zs.iter().enumerate() {
            if contains(zone_rect(wm, mon, l, i as i32, z), x, y) {
                return Some((i, k));
            }
        }
    }
    None
}

fn damage(c: &mut Compositor, l: &Layouts) {
    let p = panel(l);
    c.damage_logical(Rect::new(p.x - 24, p.y - 24, p.w + 48, p.h + 48));
}

pub fn close(wm: &mut ShellWm) {
    let c = unsafe { &mut *wm.comp };
    if wm.layouts.open {
        damage(c, &wm.layouts);
    }
    wm.layouts = Layouts::default();
}

/// Call every frame with the pointer (device px): starts the hover timer, opens the panel, tracks the hot zone.
pub fn tick(wm: &mut ShellWm, mx: i32, my: i32) {
    // SAFETY: the wm's compositor is live while the wm is.
    let c = unsafe { &mut *wm.comp };
    let (z, win) = c.hit_test(mx, my);
    let (x, y) = (c.logical(mx), c.logical(my));
    let on_button = z == zone::MAXIMIZE && c.get(win).is_some_and(|w| w.flags & crate::compositor::WF_NORESIZE == 0);
    let l = &mut wm.layouts;
    if l.open {
        let p = panel(l);
        let near = contains(Rect::new(p.x - 6, p.y - 16, p.w + 12, p.h + 22), x, y);
        if !(near || (on_button && win == l.win)) {
            close(wm);
            return;
        }
        let hot = zone_at(wm, c, &wm.layouts, x, y).map_or(0, |(i, k)| i as i32 * 8 + k as i32 + 1);
        if hot != wm.layouts.hot {
            wm.layouts.hot = hot;
            damage(c, &wm.layouts);
        }
        return;
    }
    if !on_button || c.buttons != 0 {
        l.win = 0;
        return;
    }
    if l.win != win {
        l.win = win;
        l.since = c.now_ms;
    } else if c.now_ms.wrapping_sub(l.since) >= DELAY_MS {
        // below the button, right-aligned to it, kept on screen
        let w = c.get(win).copied().unwrap();
        let p = panel(&Layouts::default());
        l.x = (x - p.w + 60).clamp(8, (c.lw() - p.w - 8).max(8));
        l.y = (c.logical(w.rect.y) + c.logical(c.m.title_h) + 2).clamp(8, (c.lh() - p.h - 8).max(8));
        l.open = true;
        l.hot = 0;
        damage(c, l);
    }
}

/// A left press (device px). True when the panel took it: a zone snaps the window there.
pub fn press(wm: &mut ShellWm, mx: i32, my: i32) -> bool {
    if !wm.layouts.open {
        return false;
    }
    let c = unsafe { &mut *wm.comp };
    let (x, y) = (c.logical(mx), c.logical(my));
    if !contains(panel(&wm.layouts), x, y) {
        close(wm);
        return false;
    }
    if let Some((i, k)) = zone_at(wm, c, &wm.layouts, x, y) {
        let (win, mon) = (wm.layouts.win, mon_of(wm, c, wm.layouts.win));
        close(wm);
        wm::snap_window(wm, win, LAYOUTS[i][k], mon);
        c.focus(win);
    }
    true
}

pub fn draw(wm: &ShellWm, c: &Compositor, fb: *mut Fb, clip: Rect) {
    let l = &wm.layouts;
    if !l.open || !panel(l).overlaps(Rect::new(clip.x - 24, clip.y - 24, clip.w + 48, clip.h + 48)) {
        return;
    }
    let th = &c.theme;
    let p = panel(l);
    let mon = mon_of(wm, c, l.win);
    unsafe {
        ffi::fb_shadow(fb, clip, p, 10, 20, 6, 0x6000_0000);
        ffi::fb_fill_round(fb, clip, p, 10, c.flyout_color());
        ffi::fb_stroke_round(fb, clip, p, 10, 1, th.border);
    }
    for (i, zs) in LAYOUTS.iter().enumerate() {
        let m = mini(l, i as i32);
        unsafe { ffi::fb_stroke_round(fb, clip, m, 5, 1, (th.text & 0x00FF_FFFF) | 0x4000_0000) };
        for (k, &z) in zs.iter().enumerate() {
            let hot = l.hot == i as i32 * 8 + k as i32 + 1;
            let col = if hot { th.accent } else { (th.text & 0x00FF_FFFF) | 0x2800_0000 };
            unsafe { ffi::fb_fill_round(fb, clip, zone_rect(wm, mon, l, i as i32, z), 3, col) };
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::desktop::tests::desk;

    #[test]
    fn resting_on_maximize_offers_layouts_and_a_zone_snaps_the_window() {
        let _g = crate::test_lock();
        let (mut d, _b) = desk(1280, 720);
        d.tick(10_000, 9, 41);
        let win = d.comp.focus;
        let w = d.comp.get(win).copied().unwrap();
        // the maximize button: the second caption button from the right
        let (bx, by) = (w.rect.x + w.rect.w - d.comp.m.button_w * 3 / 2, w.rect.y + d.comp.m.title_h / 2);
        assert_eq!(d.comp.hit_test(bx, by), (crate::compositor::zone::MAXIMIZE, win));
        d.pointer(bx - d.mx, by - d.my, 0);
        d.tick(10_100, 9, 41);
        d.tick(10_300, 9, 41);
        assert!(!d.wm.layouts.open);
        d.tick(10_700, 9, 41);
        assert!(d.wm.layouts.open);
        // the right third of the thirds layout
        let mon = super::mon_of(&d.wm, &d.comp, win);
        let z = super::zone_rect(&d.wm, mon, &d.wm.layouts, 2, crate::wm::snap::THIRD_R);
        let (zx, zy) = (z.x + z.w / 2, z.y + z.h / 2); // logical == device at 100%
        d.pointer(zx - d.mx, zy - d.my, 0);
        d.tick(10_800, 9, 41);
        assert_eq!(d.wm.layouts.hot, 2 * 8 + 2 + 1);
        d.pointer(0, 0, 1);
        d.pointer(0, 0, 0);
        assert!(!d.wm.layouts.open);
        let want = crate::wm::snap_rect(&d.wm, mon, crate::wm::snap::THIRD_R);
        assert_eq!(d.comp.get(win).unwrap().rect, want);
        // moving away before the delay opens nothing
        d.pointer(600 - d.mx, 400 - d.my, 0);
        d.tick(12_000, 9, 41);
        assert!(!d.wm.layouts.open);
    }
}
