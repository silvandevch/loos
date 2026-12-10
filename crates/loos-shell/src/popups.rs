//! Small shell popups drawn over everything, above the taskbar:
//! - the volume indicator, as on Windows: changing the volume from the keyboard shows the level for [`OSD_MS`];
//! - clipboard history (Super+V): recent copied texts; a click or Enter pastes one into the focused window,
//!   its x (or Delete) forgets it, its pin (or P) keeps it through "Clear all", which forgets the rest. Arrows
//!   move, Esc closes.
//!
//! State lives in the desktop; coordinates are logical px.
use crate::clipboard;
use crate::compositor::Compositor;
use crate::draw::Rect;
use crate::ffi::{self, Fb};
use crate::taskbar::{self, ShellTaskbar};
use alloc::vec::Vec;

pub const OSD_MS: u32 = 1500;
const OSD_W: i32 = 240;
const OSD_H: i32 = 52;
const CLIP_W: i32 = 380;
const HEAD_H: i32 = 44;
const ROW_H: i32 = 58;
const ROWS: usize = 6;
const PAD: i32 = 10;

/// All-zero is valid (nothing shown).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Popups {
    /// The volume indicator shows until this time (0: hidden).
    pub osd_until: u32,
    pub clip_open: bool,
    /// Keyboard choice and first row shown (history index).
    pub clip_sel: i32,
    pub clip_top: i32,
    /// Under the pointer: row index + 1 (0 none), and whether on its x; -1 on "Clear all".
    pub clip_hot: i32,
    pub clip_hot_x: bool,
    /// Over the hot row's pin.
    pub clip_hot_pin: bool,
    /// When set, the indicator shows this text (NUL-terminated, e.g. "Caps Lock on") instead of the volume.
    pub osd_text: [u8; 24],
    /// The indicator shows brightness instead of volume.
    pub osd_bright: bool,
    /// The keyboard shortcut sheet is open (Super+/).
    pub keys_open: bool,
}

/// What a press or key in the clipboard panel asks of the desktop.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClipAct {
    None,
    /// Paste history entry `i` into the focused window.
    Paste(usize),
}

fn above_bar(c: &Compositor, w: i32, h: i32, gap: i32) -> Rect {
    let bar = taskbar::rect(c);
    let x = (c.lw() - w) / 2;
    // on the screen side of the taskbar, wherever it is
    let y = if bar.y == 0 && bar.h > 0 { bar.y + bar.h + gap } else { bar.y - gap - h };
    Rect::new(x, y, w, h)
}

pub fn osd_rect(c: &Compositor) -> Rect {
    above_bar(c, OSD_W, OSD_H, 24)
}

fn grow(r: Rect, by: i32) -> Rect {
    Rect::new(r.x - by, r.y - by, r.w + 2 * by, r.h + 2 * by)
}

fn contains(r: Rect, x: i32, y: i32) -> bool {
    x >= r.x && y >= r.y && x < r.x + r.w && y < r.y + r.h
}

/// Shows the volume indicator (the level is read from the taskbar when drawn).
pub fn show_osd(p: &mut Popups, c: &mut Compositor) {
    p.osd_text[0] = 0;
    p.osd_bright = false;
    p.osd_until = c.now_ms.wrapping_add(OSD_MS).max(1);
    c.damage_logical(grow(osd_rect(c), 24));
}

/// Shows the brightness level (read from the taskbar when drawn).
pub fn show_osd_brightness(p: &mut Popups, c: &mut Compositor) {
    show_osd(p, c);
    p.osd_bright = true;
}

/// Shows a short message in the indicator ("Caps Lock on").
pub fn show_osd_text(p: &mut Popups, c: &mut Compositor, text: &[u8]) {
    p.osd_text = [0; 24];
    let n = text.len().min(23);
    p.osd_text[..n].copy_from_slice(&text[..n]);
    p.osd_until = c.now_ms.wrapping_add(OSD_MS).max(1);
    c.damage_logical(grow(osd_rect(c), 24));
}

/// Hides what has timed out; call every frame.
pub fn tick(p: &mut Popups, c: &mut Compositor) {
    if p.osd_until != 0 && c.now_ms.wrapping_sub(p.osd_until) < 1 << 31 {
        p.osd_until = 0;
        c.damage_logical(grow(osd_rect(c), 24));
    }
}

// ---------------------------------------------------------------- clipboard history

pub fn clip_rect(c: &Compositor) -> Rect {
    let n = clipboard::history().len().clamp(1, ROWS) as i32;
    above_bar(c, CLIP_W, HEAD_H + n * ROW_H + PAD, 12)
}

fn row_rect(panel: Rect, k: i32) -> Rect {
    Rect::new(panel.x + PAD, panel.y + HEAD_H + k * ROW_H, panel.w - 2 * PAD, ROW_H - 6)
}

fn x_rect(row: Rect) -> Rect {
    Rect::new(row.x + row.w - 32, row.y + 4, 28, 26)
}

fn pin_rect(row: Rect) -> Rect {
    Rect::new(row.x + row.w - 64, row.y + 4, 28, 26)
}

fn clear_rect(panel: Rect) -> Rect {
    Rect::new(panel.x + panel.w - PAD - 84, panel.y + 9, 84, 26)
}

fn damage_clip(c: &mut Compositor) {
    let r = grow(clip_rect(c), 30);
    // the panel shrinks as entries go: cover the tallest it can be
    c.damage_logical(Rect::new(r.x, r.y + r.h - (HEAD_H + ROWS as i32 * ROW_H + PAD) - 60, r.w, HEAD_H + ROWS as i32 * ROW_H + PAD + 60));
}

pub fn open_clip(p: &mut Popups, c: &mut Compositor) {
    p.clip_open = true;
    p.clip_sel = 0;
    p.clip_top = 0;
    p.clip_hot = 0;
    damage_clip(c);
}

pub fn close_clip(p: &mut Popups, c: &mut Compositor) {
    if p.clip_open {
        damage_clip(c);
    }
    p.clip_open = false;
}

/// Keeps the choice valid and in view after the history changed.
fn settle(p: &mut Popups) {
    let n = clipboard::history().len() as i32;
    p.clip_sel = p.clip_sel.clamp(0, (n - 1).max(0));
    if p.clip_sel < p.clip_top {
        p.clip_top = p.clip_sel;
    }
    if p.clip_sel >= p.clip_top + ROWS as i32 {
        p.clip_top = p.clip_sel - ROWS as i32 + 1;
    }
    p.clip_top = p.clip_top.clamp(0, (n - ROWS as i32).max(0));
}

/// What is under a logical point: (row index + 1 or -1 for "Clear all" or 0, on its x, on its pin).
fn hit(p: &Popups, c: &Compositor, x: i32, y: i32) -> (i32, bool, bool) {
    let panel = clip_rect(c);
    let n = clipboard::history().len() as i32;
    if n > 0 && contains(clear_rect(panel), x, y) {
        return (-1, false, false);
    }
    for k in 0..(n - p.clip_top).min(ROWS as i32) {
        let r = row_rect(panel, k);
        if contains(r, x, y) {
            return (p.clip_top + k + 1, contains(x_rect(r), x, y), contains(pin_rect(r), x, y));
        }
    }
    (0, false, false)
}

/// Pointer moved (logical px). True when over the open panel.
pub fn clip_hover(p: &mut Popups, c: &mut Compositor, x: i32, y: i32) -> bool {
    if !p.clip_open {
        return false;
    }
    let h = hit(p, c, x, y);
    if h != (p.clip_hot, p.clip_hot_x, p.clip_hot_pin) {
        (p.clip_hot, p.clip_hot_x, p.clip_hot_pin) = h;
        damage_clip(c);
    }
    contains(clip_rect(c), x, y)
}

/// A left press (logical px) while the panel is open. Outside it closes the panel (and the press goes on).
/// Returns (taken, action).
pub fn clip_press(p: &mut Popups, c: &mut Compositor, x: i32, y: i32) -> (bool, ClipAct) {
    if !p.clip_open {
        return (false, ClipAct::None);
    }
    if !contains(clip_rect(c), x, y) {
        close_clip(p, c);
        return (false, ClipAct::None);
    }
    damage_clip(c);
    match hit(p, c, x, y) {
        (-1, _, _) => {
            clipboard::forget_all_but_pinned(false);
            settle(p);
        }
        (i, true, _) if i > 0 => {
            clipboard::forget(i as usize - 1);
            settle(p);
            p.clip_hot = 0;
        }
        (i, _, true) if i > 0 => clipboard::toggle_pin(i as usize - 1),
        (i, false, false) if i > 0 => {
            close_clip(p, c);
            return (true, ClipAct::Paste(i as usize - 1));
        }
        _ => {}
    }
    (true, ClipAct::None)
}

/// A key while the panel is open (it takes every key).
pub fn clip_key(p: &mut Popups, c: &mut Compositor, key: u32) -> ClipAct {
    use crate::compositor::{KEY_DELETE, KEY_DOWN, KEY_END, KEY_ENTER, KEY_ESC, KEY_HOME, KEY_UP};
    let n = clipboard::history().len() as i32;
    damage_clip(c);
    match key {
        KEY_ESC => close_clip(p, c),
        KEY_UP => p.clip_sel -= 1,
        KEY_DOWN => p.clip_sel += 1,
        KEY_HOME => p.clip_sel = 0,
        KEY_END => p.clip_sel = n - 1,
        KEY_DELETE if n > 0 => clipboard::forget(p.clip_sel as usize),
        k if n > 0 && (k == b'p' as u32 || k == b'P' as u32) => clipboard::toggle_pin(p.clip_sel as usize),
        KEY_ENTER if n > 0 => {
            close_clip(p, c);
            return ClipAct::Paste(p.clip_sel as usize);
        }
        _ => {}
    }
    settle(p);
    ClipAct::None
}

/// Up to two lines of `t` for a row: control characters become spaces, the rest is cut to fit.
fn preview_lines(t: &[u8], max_px: i32) -> [[u8; 96]; 2] {
    let mut out = [[0u8; 96]; 2];
    let mut lines = t.split(|&b| b == b'\n').map(|l| l.iter().map(|&b| if b < 32 { b' ' } else { b }).collect::<Vec<u8>>()).filter(|l| !l.iter().all(|&b| b == b' '));
    for o in out.iter_mut() {
        let Some(mut l) = lines.next() else { break };
        l.truncate(200);
        l.push(0);
        taskbar::ellipsize(o, &l, max_px);
    }
    out
}

pub fn draw(p: &Popups, t: &ShellTaskbar, c: &Compositor, fb: *mut Fb, clip: Rect) {
    let th = &c.theme;
    draw_clip(p, c, fb, clip);
    if p.osd_until != 0 {
        let r = osd_rect(c);
        if grow(r, 24).overlaps(clip) {
            unsafe {
                ffi::fb_shadow(fb, clip, r, OSD_H / 2, 20, 6, 0x5000_0000);
                ffi::fb_fill_round(fb, clip, r, OSD_H / 2, c.flyout_color());
                ffi::fb_stroke_round(fb, clip, r, OSD_H / 2, 1, th.border);
            }
            if p.osd_text[0] != 0 {
                let tw = unsafe { ffi::shell_text_width(p.osd_text.as_ptr() as *const core::ffi::c_char) };
                taskbar::text(fb, clip, r.x + (r.w - tw) / 2, r.y + r.h / 2 - 9, &p.osd_text, th.text);
                return;
            }
            let (v, level, dim) = if p.osd_bright {
                taskbar::draw_sun(fb, clip, Rect::new(r.x + 14, r.y + 10, 32, 32), th.text);
                (t.brightness.clamp(0, 100), t.brightness, false)
            } else {
                taskbar::draw_speaker(fb, clip, Rect::new(r.x + 14, r.y + 10, 32, 32), t, th);
                (if t.muted { 0 } else { t.volume.clamp(0, 100) }, t.volume, t.muted)
            };
            let track = Rect::new(r.x + 56, r.y + r.h / 2 - 2, r.w - 56 - 52, 4);
            unsafe {
                ffi::fb_fill_round(fb, clip, track, 2, (th.text & 0x00FF_FFFF) | 0x3000_0000);
                ffi::fb_fill_round(fb, clip, Rect::new(track.x, track.y, track.w * v / 100, 4), 2, th.accent);
            }
            let mut num = [0u8; 8];
            let s = alloc::format!("{}\0", level.clamp(0, 100));
            num[..s.len()].copy_from_slice(s.as_bytes());
            taskbar::text(fb, clip, track.x + track.w + 14, r.y + r.h / 2 - 9, &num, if dim { th.text_dim } else { th.text });
        }
    }
}

fn draw_clip(p: &Popups, c: &Compositor, fb: *mut Fb, clip: Rect) {
    let th = &c.theme;
    if !p.clip_open {
        return;
    }
    let panel = clip_rect(c);
    if !grow(panel, 30).overlaps(clip) {
        return;
    }
    unsafe {
        ffi::fb_shadow(fb, clip, panel, 12, 22, 6, 0x6000_0000);
        ffi::fb_fill_round(fb, clip, panel, 12, c.flyout_color());
        ffi::fb_stroke_round(fb, clip, panel, 12, 1, th.border);
    }
    taskbar::text(fb, clip, panel.x + PAD + 4, panel.y + 14, b"Clipboard\0", th.text);
    let hist = clipboard::history();
    if hist.is_empty() {
        let r = row_rect(panel, 0);
        taskbar::text(fb, clip, r.x + 4, r.y + 6, b"Nothing copied yet.\0", th.text_dim);
        taskbar::text(fb, clip, r.x + 4, r.y + 26, b"Text you copy shows up here.\0", th.text_dim);
        return;
    }
    let cr = clear_rect(panel);
    if p.clip_hot == -1 {
        unsafe { ffi::fb_fill_round(fb, clip, cr, 6, (th.text & 0x00FF_FFFF) | 0x1C00_0000) };
    }
    taskbar::text(fb, clip, cr.x + 12, cr.y + 4, b"Clear all\0", th.accent);
    for k in 0..(hist.len() as i32 - p.clip_top).min(ROWS as i32) {
        let i = p.clip_top + k;
        let r = row_rect(panel, k);
        let hot = p.clip_hot == i + 1;
        let sel = p.clip_sel == i;
        let bg = (th.text & 0x00FF_FFFF) | if hot { 0x1C00_0000 } else { 0x0E00_0000 };
        unsafe {
            ffi::fb_fill_round(fb, clip, r, 8, bg);
            if sel {
                ffi::fb_stroke_round(fb, clip, r, 8, 2, th.accent);
            }
        }
        let pinned = clipboard::is_pinned(&hist[i as usize]);
        let lines = preview_lines(&hist[i as usize], r.w - 24 - if hot { 68 } else if pinned { 34 } else { 0 });
        taskbar::text(fb, clip, r.x + 12, r.y + 7, &lines[0], th.text);
        taskbar::text(fb, clip, r.x + 12, r.y + 27, &lines[1], th.text_dim);
        if hot || pinned {
            let pr = pin_rect(r);
            let pr = if hot { pr } else { Rect::new(pr.x + 34, pr.y, pr.w, pr.h) };
            if hot && p.clip_hot_pin {
                unsafe { ffi::fb_fill_round(fb, clip, pr, 5, (th.text & 0x00FF_FFFF) | 0x2400_0000) };
            }
            draw_pin(fb, clip, pr, if pinned { th.accent } else { th.text_dim });
        }
        if hot {
            let xr = x_rect(r);
            if p.clip_hot_x {
                unsafe { ffi::fb_fill_round(fb, clip, xr, 5, th.danger) };
            }
            crate::preview::draw_x(fb, clip, xr, if p.clip_hot_x { 0xFFFF_FFFF } else { th.text });
        }
    }
}

/// A push pin: round head, short needle.
fn draw_pin(fb: *mut Fb, clip: Rect, r: Rect, col: u32) {
    let (cx, cy) = (r.x + r.w / 2, r.y + r.h / 2);
    unsafe {
        ffi::fb_fill_round(fb, clip, Rect::new(cx - 5, cy - 8, 10, 9), 4, col);
        ffi::fb_fill(fb, clip, Rect::new(cx - 7, cy, 14, 2), col);
        ffi::fb_fill(fb, clip, Rect::new(cx - 1, cy + 2, 2, 6), col);
    }
}

#[cfg(test)]
mod tests {
    use crate::clipboard;
    use crate::compositor::{KEY_DELETE, KEY_DOWN, KEY_ENTER, MOD_CTRL, MOD_SUPER};
    use crate::desktop::tests::desk;

    #[test]
    fn super_v_lists_copies_and_pastes_the_chosen_one() {
        let _g = crate::test_lock();
        let (mut d, _b) = desk(1280, 720);
        clipboard::forget_all();
        for s in [&b"first"[..], b"second\nline two", b"third", b"first"] {
            clipboard::set(s);
        }
        let h = clipboard::history();
        assert_eq!(h, [&b"first"[..], b"third", b"second\nline two"].map(|s| s.to_vec()), "newest first, no repeats");
        d.key(b'v' as u32, b'v' as u32, MOD_SUPER, true);
        d.key(b'v' as u32, 0, MOD_SUPER, false);
        assert!(d.pops.clip_open);
        d.key(KEY_DOWN, 0, 0, true);
        d.key(KEY_DOWN, 0, 0, true);
        d.key(KEY_DELETE, 0, 0, true); // forget "second..."
        assert_eq!(clipboard::history().len(), 2);
        assert_eq!(d.pops.clip_sel, 1, "the choice stays in range");
        d.render_all();
        // Enter: "third" goes on the clipboard and the panel closes (Ctrl+V goes to the focused window)
        d.key(KEY_ENTER, 0, 0, true);
        assert!(!d.pops.clip_open);
        assert_eq!(clipboard::get().as_deref(), Some(&b"third"[..]));
        // a click on a row pastes too; on its x forgets it
        d.key(b'v' as u32, b'v' as u32, MOD_SUPER, true);
        let panel = super::clip_rect(&d.comp);
        let x = super::x_rect(super::row_rect(panel, 1));
        d.pointer(x.x + 5 - d.mx, x.y + 5 - d.my, 0);
        assert!(d.pops.clip_hot_x);
        d.pointer(0, 0, 1);
        d.pointer(0, 0, 0);
        assert_eq!(clipboard::history(), [b"third".to_vec()]);
        assert!(d.pops.clip_open);
        // a pin survives "Clear all"
        clipboard::set(b"keep me");
        clipboard::set(b"drop me");
        d.key(b'p' as u32, b'p' as u32, 0, true); // the chosen row (the newest after the move)
        let pinned: alloc::vec::Vec<_> = clipboard::history().into_iter().filter(|t| clipboard::is_pinned(t)).collect();
        assert_eq!(pinned.len(), 1);
        clipboard::forget_all_but_pinned(false);
        assert_eq!(clipboard::history(), pinned);
        // a click outside closes it
        d.pointer(600 - d.mx, 100 - d.my, 1);
        d.pointer(0, 0, 0);
        assert!(!d.pops.clip_open);
        let _ = MOD_CTRL;
        clipboard::forget_all();
    }

    #[test]
    fn volume_keys_show_the_level_briefly() {
        let _g = crate::test_lock();
        let (mut d, _b) = desk(1280, 720);
        d.tick(10_000, 9, 41);
        let v = d.taskbar.volume;
        d.key(crate::compositor::KEY_UP, 0, MOD_CTRL | MOD_SUPER, true);
        assert_eq!(d.taskbar.volume, (v + 5).min(100));
        assert!(d.pops.osd_until != 0);
        let r = super::osd_rect(&d.comp);
        assert!(r.y + r.h <= crate::taskbar::rect(&d.comp).y, "above the taskbar");
        d.render_all();
        d.tick(10_000 + super::OSD_MS / 2, 9, 41);
        assert!(d.pops.osd_until != 0);
        d.tick(10_000 + super::OSD_MS + 50, 9, 41);
        assert_eq!(d.pops.osd_until, 0);
    }
}
