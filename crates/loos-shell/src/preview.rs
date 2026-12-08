//! Taskbar hover previews, as on Windows: resting the pointer on a running app's button for [`DELAY_MS`] shows a
//! card per window (title, close button, live thumbnail) above the button. Clicking a card switches to that
//! window, its x closes it. Moving from the button onto the cards keeps them open; leaving both hides them.
//! Coordinates are logical px. The taskbar owns the state and draws it in its overlay.
use crate::compositor::Compositor;
use crate::draw::Rect;
use crate::ffi::{self, Fb};
use crate::taskbar::{self, ShellTaskbar};
use alloc::vec::Vec;

pub const DELAY_MS: u32 = 400;
pub const CARD_W: i32 = 228;
pub const CARD_H: i32 = 158;
const GAP: i32 = 8;
const MAX_CARDS: usize = 6;

/// All-zero is valid (nothing shown).
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub struct Preview {
    /// The hovered button, index + 1; 0 none.
    pub btn: i32,
    pub since: u32,
    pub shown: bool,
    /// Card under the pointer (index + 1), and whether over its close button.
    pub hot: i32,
    pub hot_close: bool,
}

/// The windows the cards show, in taskbar order.
impl Preview {
    pub const EMPTY: Self = Self { btn: 0, since: 0, shown: false, hot: 0, hot_close: false };
}

fn windows(t: &ShellTaskbar, c: &Compositor) -> Vec<i32> {
    let Some(b) = taskbar::buttons(t, c).get((t.pv.btn - 1).max(0) as usize).copied() else { return Vec::new() };
    if t.pv.btn == 0 || b.count == 0 {
        return Vec::new();
    }
    let mut v = taskbar::group_windows_pub(c, b.owner);
    v.truncate(MAX_CARDS);
    v
}

/// The card rectangles, centred over the button and kept on screen, on the screen side of the taskbar.
pub fn cards(t: &ShellTaskbar, c: &Compositor) -> Vec<(i32, Rect)> {
    let ws = windows(t, c);
    if ws.is_empty() {
        return Vec::new();
    }
    let br = taskbar::button_rect(t, c, t.pv.btn - 1);
    let bar = taskbar::rect(c);
    let total = ws.len() as i32 * (CARD_W + GAP) - GAP;
    let x0 = (br.x + br.w / 2 - total / 2).clamp(8, (c.lw() - 8 - total).max(8));
    let y = if t.top { bar.y + bar.h + 10 } else { bar.y - 10 - CARD_H };
    ws.iter().enumerate().map(|(i, &w)| (w, Rect::new(x0 + i as i32 * (CARD_W + GAP), y, CARD_W, CARD_H))).collect()
}

/// The whole panel (cards plus their margin), empty when not shown.
pub fn panel(t: &ShellTaskbar, c: &Compositor) -> Rect {
    let cs = cards(t, c);
    if !t.pv.shown || cs.is_empty() {
        return Rect::new(0, 0, 0, 0);
    }
    let (a, b) = (cs[0].1, cs[cs.len() - 1].1);
    Rect::new(a.x - 8, a.y - 8, b.x + b.w - a.x + 16, CARD_H + 16)
}

fn close_rect(r: Rect) -> Rect {
    Rect::new(r.x + r.w - 32, r.y + 4, 28, 26)
}

fn contains(r: Rect, x: i32, y: i32) -> bool {
    x >= r.x && y >= r.y && x < r.x + r.w && y < r.y + r.h
}

fn damage(t: &ShellTaskbar, c: &mut Compositor) {
    let p = panel(t, c);
    if !p.is_empty() {
        c.damage_logical(Rect::new(p.x - 24, p.y - 24, p.w + 48, p.h + 48)); // with the shadow
    }
}

pub fn hide(t: &mut ShellTaskbar, c: &mut Compositor) {
    damage(t, c);
    t.pv = Preview::EMPTY;
}

/// Pointer moved (logical px); `btn` is the taskbar button under it (index + 1, or <= 0). True when the pointer
/// is over the shown cards (the taskbar then keeps the event).
pub fn hover(t: &mut ShellTaskbar, c: &mut Compositor, x: i32, y: i32, btn: i32) -> bool {
    if t.pv.shown && contains(panel(t, c), x, y) {
        let cs = cards(t, c);
        let hot = cs.iter().position(|(_, r)| contains(*r, x, y)).map_or(0, |i| i as i32 + 1);
        let hc = hot > 0 && contains(close_rect(cs[hot as usize - 1].1), x, y);
        if (hot, hc) != (t.pv.hot, t.pv.hot_close) {
            t.pv.hot = hot;
            t.pv.hot_close = hc;
            damage(t, c);
        }
        return true;
    }
    let running = btn >= 1 && taskbar::buttons(t, c).get(btn as usize - 1).is_some_and(|b| b.count > 0);
    if !running {
        if t.pv.btn != 0 {
            hide(t, c);
        }
    } else if btn != t.pv.btn {
        let was = t.pv.shown;
        hide(t, c);
        t.pv.btn = btn;
        t.pv.since = c.now_ms;
        t.pv.shown = was; // moving along the taskbar while one is open switches at once, as on Windows
        damage(t, c);
    }
    false
}

/// Shows the cards once the pointer has rested long enough; call every frame.
pub fn tick(t: &mut ShellTaskbar, c: &mut Compositor) {
    let busy = t.menu.open || t.flyout != 0 || t.sw.open || (!t.launcher.is_null() && unsafe { (*t.launcher).open });
    if busy && t.pv.btn != 0 {
        hide(t, c);
    } else if t.pv.btn != 0 && !t.pv.shown && c.now_ms.wrapping_sub(t.pv.since) >= DELAY_MS {
        t.pv.shown = true;
        damage(t, c);
    }
}

/// A left press (logical px). True when it hit the cards: switches to the window, or closes it on its x.
pub fn press(t: &mut ShellTaskbar, c: &mut Compositor, x: i32, y: i32) -> bool {
    if !t.pv.shown || !contains(panel(t, c), x, y) {
        return false;
    }
    if let Some(&(w, r)) = cards(t, c).iter().find(|(_, r)| contains(*r, x, y)) {
        if contains(close_rect(r), x, y) {
            c.request_close(w);
            damage(t, c); // the card goes when the window does
            return true;
        }
        hide(t, c);
        c.restore(w);
        c.raise(w);
        c.focus(w);
    }
    true
}

/// A middle press (logical px): closes the card's window, as on Windows. True when it hit a card.
pub fn middle(t: &mut ShellTaskbar, c: &mut Compositor, x: i32, y: i32) -> bool {
    if !t.pv.shown {
        return false;
    }
    let Some(&(w, _)) = cards(t, c).iter().find(|(_, r)| contains(*r, x, y)) else { return false };
    c.request_close(w);
    damage(t, c);
    true
}

pub fn draw(t: &ShellTaskbar, c: &Compositor, fb: *mut Fb, clip: Rect) {
    let p = panel(t, c);
    if p.is_empty() || !Rect::new(p.x - 24, p.y - 24, p.w + 48, p.h + 48).overlaps(clip) {
        return;
    }
    let th = &c.theme;
    unsafe {
        ffi::fb_shadow(fb, clip, p, 12, 22, 6, 0x6000_0000);
        ffi::fb_fill_round(fb, clip, p, 12, c.flyout_color());
        ffi::fb_stroke_round(fb, clip, p, 12, 1, th.border);
    }
    for (i, (id, r)) in cards(t, c).iter().enumerate() {
        let Some(w) = c.get(*id) else { continue };
        let hot = t.pv.hot == i as i32 + 1;
        if hot || c.focus == *id {
            unsafe { ffi::fb_fill_round(fb, clip, *r, 8, (th.text & 0x00FF_FFFF) | if hot { 0x1C00_0000 } else { 0x1000_0000 }) };
        }
        // title row: app tile, title, close
        let ic = Rect::new(r.x + 8, r.y + 8, 18, 18);
        taskbar::draw_app_tile(fb, clip, ic, taskbar::title(w), c.tile_radius(18));
        let mut label = [0u8; 96];
        taskbar::ellipsize(&mut label, taskbar::title(w), r.w - 36 - 34);
        taskbar::text(fb, clip, ic.x + 26, r.y + 9, &label, th.text);
        if hot {
            let cr = close_rect(*r);
            if t.pv.hot_close {
                unsafe { ffi::fb_fill_round(fb, clip, cr, 5, th.danger) };
            }
            draw_x(fb, clip, cr, if t.pv.hot_close { 0xFFFF_FFFF } else { th.text });
        }
        crate::switcher::thumb(c, fb, clip, Rect::new(r.x + 8, r.y + 34, r.w - 16, r.h - 42), w);
    }
}

/// A small x centred in `r` (two diagonals of 1px steps).
pub fn draw_x(fb: *mut Fb, clip: Rect, r: Rect, col: u32) {
    let (cx, cy) = (r.x + r.w / 2, r.y + r.h / 2);
    for k in -4..=4 {
        unsafe {
            ffi::fb_fill(fb, clip, Rect::new(cx + k, cy + k, 2, 1), col);
            ffi::fb_fill(fb, clip, Rect::new(cx + k, cy - k, 2, 1), col);
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::desktop::tests::desk;
    use crate::desktop::Desktop;
    use crate::draw::Rect;

    fn at(d: &mut Desktop, r: Rect, t: u32) {
        let (x, y) = (r.x + r.w / 2, r.y + r.h / 2);
        d.pointer(x - d.mx, y - d.my, 0);
        d.tick(t, 9, 41);
    }

    #[test]
    fn resting_on_a_button_previews_its_windows_and_a_card_switches_or_closes() {
        let _g = crate::test_lock();
        let (mut d, _b) = desk(1280, 720);
        d.tick(10_000, 9, 41);
        let btns = crate::taskbar::buttons(&d.taskbar, &d.comp);
        let i = btns.iter().position(|b| b.count > 0 && d.comp.get(b.win).is_some_and(|w| crate::taskbar::title(w) == b"Files")).unwrap();
        let files = btns[i].win;
        let r = crate::taskbar::button_rect(&d.taskbar, &d.comp, i as i32);
        at(&mut d, r, 10_100);
        assert!(!d.taskbar.pv.shown, "not at once");
        d.tick(10_600, 9, 41);
        assert!(d.taskbar.pv.shown);
        let cards = super::cards(&d.taskbar, &d.comp);
        assert_eq!(cards.len(), 1);
        assert_eq!(cards[0].0, files);
        assert!(cards[0].1.y + cards[0].1.h <= crate::taskbar::rect(&d.comp).y, "above the taskbar");
        // onto the card: it stays; a click there switches to the window
        let (_, c) = cards[0];
        at(&mut d, Rect::new(c.x + 20, c.y + 80, 1, 1), 10_700);
        assert!(d.taskbar.pv.shown);
        d.comp.focus = 0;
        d.pointer(0, 0, 1);
        d.pointer(0, 0, 0);
        assert_eq!(d.comp.focus, files);
        assert!(!d.taskbar.pv.shown);
        // again, and its x closes the window
        at(&mut d, r, 11_000);
        d.tick(11_500, 9, 41);
        let (_, c) = super::cards(&d.taskbar, &d.comp)[0];
        at(&mut d, super::close_rect(c), 11_600);
        assert!(d.taskbar.pv.hot_close);
        d.pointer(0, 0, 1);
        d.pointer(0, 0, 0);
        for t in 0..5 {
            d.tick(11_700 + t * 20, 9, 41);
        }
        assert!(d.comp.get(files).is_none(), "Files closed from its preview");
        // leaving both hides it
        at(&mut d, Rect::new(600, 200, 1, 1), 12_000);
        assert!(!d.taskbar.pv.shown && d.taskbar.pv.btn == 0);
    }
}
