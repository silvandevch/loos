//! The media popup (Windows' media flyout, macOS's Now Playing): what is playing, which app plays it, how far
//! along, and previous / play-pause / next. It opens over the taskbar's right end on a media key or Ctrl+Super+P,
//! stays while the pointer is on it, and hides [`SHOW_MS`] after that. The session comes from the backend
//! (`media_get` / `media_cmd`); with no player it says so.
use crate::backend::{MediaState, ShellBackend, MEDIA_NEXT, MEDIA_PLAY_PAUSE, MEDIA_PREV};
use crate::compositor::Compositor;
use crate::draw::Rect;
use crate::ffi::{self, Fb};
use crate::font::ShellFont;
use crate::font_data;
use core::ffi::c_char;

pub const W: i32 = 360;
pub const H: i32 = 156;
pub const SHOW_MS: u32 = 4000;
const BTN: i32 = 40;

/// All-zero is valid: hidden, no session.
#[derive(Clone, Copy)]
pub struct Media {
    /// Shown until this time (0 hidden); kept open while `hover`.
    pub until: u32,
    pub hover: bool,
    /// The button under the pointer: 1 previous, 2 play/pause, 3 next, 0 none.
    pub hot: i32,
    pub has: bool,
    pub s: MediaState,
}

pub fn rect(c: &Compositor) -> Rect {
    let bar = crate::taskbar::rect(c);
    let x = c.lw() - W - 12;
    let y = if bar.y == 0 && bar.h > 0 { bar.y + bar.h + 12 } else { bar.y - 12 - H };
    Rect::new(x, y, W, H)
}

/// Previous, play/pause, next (index 0..3).
pub fn button(c: &Compositor, i: i32) -> Rect {
    let r = rect(c);
    let mid = r.x + r.w / 2;
    Rect::new(mid - BTN / 2 + (i - 1) * (BTN + 16), r.y + r.h - BTN - 14, BTN, BTN)
}

fn contains(r: Rect, x: i32, y: i32) -> bool {
    x >= r.x && y >= r.y && x < r.x + r.w && y < r.y + r.h
}

/// Re-reads the session; true when what is shown changed.
pub fn poll(m: &mut Media, be: &ShellBackend) -> bool {
    let now = be.media_get();
    let changed = now.is_some() != m.has || now.is_some_and(|s| s != m.s);
    m.has = now.is_some();
    m.s = now.unwrap_or(MediaState::EMPTY);
    changed
}

pub fn show(m: &mut Media, c: &mut Compositor) {
    m.until = c.now_ms.wrapping_add(SHOW_MS).max(1);
    c.damage_logical(grow(rect(c)));
}

pub fn shown(m: &Media) -> bool {
    m.until != 0
}

fn grow(r: Rect) -> Rect {
    Rect::new(r.x - 30, r.y - 30, r.w + 60, r.h + 60)
}

/// Hides it once its time is up and the pointer is elsewhere.
pub fn tick(m: &mut Media, c: &mut Compositor) {
    if m.until != 0 && !m.hover && c.now_ms.wrapping_sub(m.until) < 1 << 31 {
        m.until = 0;
        c.damage_logical(grow(rect(c)));
    }
}

/// Pointer motion (logical px).
pub fn hover(m: &mut Media, c: &mut Compositor, x: i32, y: i32) {
    if !shown(m) {
        return;
    }
    let over = contains(rect(c), x, y);
    let hot = (0..3).find(|&i| contains(button(c, i), x, y)).map_or(0, |i| i + 1);
    if over != m.hover || hot != m.hot {
        if !over && m.hover {
            m.until = c.now_ms.wrapping_add(1500).max(1); // leaving it: a short grace, then it goes
        }
        m.hover = over;
        m.hot = hot;
        c.damage_logical(grow(rect(c)));
    }
}

/// A press (logical px): the command for a button, if one was hit. `taken` when the press was on the popup.
pub fn press(m: &mut Media, c: &mut Compositor, x: i32, y: i32) -> (bool, Option<i32>) {
    if !shown(m) || !contains(rect(c), x, y) {
        return (false, None);
    }
    let cmd = [MEDIA_PREV, MEDIA_PLAY_PAUSE, MEDIA_NEXT];
    for i in 0..3 {
        let usable = i == 1 || (i == 0 && m.s.can_prev) || (i == 2 && m.s.can_next);
        if m.has && usable && contains(button(c, i), x, y) {
            return (true, Some(cmd[i as usize]));
        }
    }
    (true, None)
}

fn font(size: i32, bold: bool) -> ShellFont {
    let face = if bold { core::ptr::addr_of!(font_data::loos_font_semibold) } else { core::ptr::addr_of!(font_data::loos_font_regular) };
    ShellFont { face, size }
}

fn text(fb: *mut Fb, clip: Rect, x: i32, y: i32, s: &[u8], max_w: i32, col: u32, f: ShellFont) {
    let mut b = [0u8; 72];
    let s = &s[..s.iter().position(|&c| c == 0).unwrap_or(s.len()).min(70)];
    b[..s.len()].copy_from_slice(s);
    let w = unsafe { ffi::shell_text_width_ex(b.as_ptr() as *const c_char, f) };
    if w > max_w {
        // cut to fit and end on "..."
        let mut n = s.len();
        while n > 0 && unsafe { ffi::shell_text_width_ex(b.as_ptr() as *const c_char, f) } > max_w - 14 {
            n -= 1;
            b[n] = 0;
        }
        b[n..n + 3].copy_from_slice(b"...");
    }
    unsafe { ffi::fb_text_ex(fb, clip, x, y, b.as_ptr() as *const c_char, col, f) };
}

/// A filled triangle pointing right (or left) inside `r`.
fn tri(fb: *mut Fb, clip: Rect, r: Rect, right: bool, col: u32) {
    for k in 0..r.w {
        let h = r.h * (r.w - k) / r.w;
        let x = if right { r.x + k } else { r.x + r.w - 1 - k };
        unsafe { ffi::fb_vline(fb, clip, x, r.y + (r.h - h) / 2, h.max(1), col) };
    }
}

fn mmss(s: i32) -> alloc::string::String {
    alloc::format!("{}:{:02}\0", s.max(0) / 60, s.max(0) % 60)
}

pub fn draw(m: &Media, c: &Compositor, fb: *mut Fb, clip: Rect) {
    if !shown(m) {
        return;
    }
    let r = rect(c);
    if !grow(r).overlaps(clip) {
        return;
    }
    let th = &c.theme;
    unsafe {
        ffi::fb_shadow(fb, clip, r, 12, 22, 6, 0x6000_0000);
        ffi::fb_fill_round(fb, clip, r, 12, c.flyout_color());
        ffi::fb_stroke_round(fb, clip, r, 12, 1, th.border);
    }
    // cover: a tile in the accent colour with a note, as players without artwork show
    let art = Rect::new(r.x + 16, r.y + 16, 64, 64);
    unsafe {
        ffi::fb_fill_round(fb, clip, art, 8, th.accent);
        ffi::fb_fill_circle(fb, clip, art.x + 26, art.y + 44, 8, th.accent_text);
        ffi::fb_fill(fb, clip, Rect::new(art.x + 32, art.y + 16, 3, 28), th.accent_text);
        ffi::fb_fill(fb, clip, Rect::new(art.x + 32, art.y + 16, 14, 4), th.accent_text);
    }
    let tx = art.x + art.w + 14;
    let tw = r.x + r.w - 16 - tx;
    if !m.has {
        text(fb, clip, tx, r.y + 22, b"Nothing is playing", tw, th.text, font(15, true));
        text(fb, clip, tx, r.y + 46, b"Players show what they play here.", tw, th.text_dim, font(12, false));
    } else {
        let s = &m.s;
        text(fb, clip, tx, r.y + 14, if s.app[0] != 0 { &s.app } else { b"Media" }, tw, th.text_dim, font(11, false));
        text(fb, clip, tx, r.y + 32, if s.title[0] != 0 { &s.title } else { b"Unknown title" }, tw, th.text, font(15, true));
        text(fb, clip, tx, r.y + 54, &s.artist, tw, th.text_dim, font(12, false));
        // progress, with times when the length is known
        let bar = Rect::new(r.x + 16, r.y + 92, r.w - 32, 4);
        unsafe { ffi::fb_fill_round(fb, clip, bar, 2, (th.text & 0x00FF_FFFF) | 0x3000_0000) };
        if s.len_s > 0 {
            let fill = bar.w * s.pos_s.clamp(0, s.len_s) / s.len_s;
            unsafe { ffi::fb_fill_round(fb, clip, Rect::new(bar.x, bar.y, fill, 4), 2, th.accent) };
            let (a, b) = (mmss(s.pos_s), mmss(s.len_s));
            text(fb, clip, bar.x, bar.y + 8, a.as_bytes(), 60, th.text_dim, font(11, false));
            let bw = unsafe { ffi::shell_text_width_ex(b.as_ptr() as *const c_char, font(11, false)) };
            text(fb, clip, bar.x + bar.w - bw, bar.y + 8, b.as_bytes(), 60, th.text_dim, font(11, false));
        }
    }
    for i in 0..3 {
        let b = button(c, i);
        let usable = m.has && (i == 1 || (i == 0 && m.s.can_prev) || (i == 2 && m.s.can_next));
        let col = if usable { th.text } else { th.text_dim & 0x60FF_FFFF };
        if usable && m.hot == i + 1 {
            unsafe { ffi::fb_fill_round(fb, clip, b, b.w / 2, (th.text & 0x00FF_FFFF) | 0x2000_0000) };
        }
        if i == 1 {
            unsafe { ffi::fb_fill_round(fb, clip, b, b.w / 2, if usable { th.accent } else { (th.text & 0x00FF_FFFF) | 0x1800_0000 }) };
            let fg = if usable { th.accent_text } else { col };
            if m.s.playing && m.has {
                unsafe {
                    ffi::fb_fill(fb, clip, Rect::new(b.x + 14, b.y + 12, 4, 16), fg);
                    ffi::fb_fill(fb, clip, Rect::new(b.x + 22, b.y + 12, 4, 16), fg);
                }
            } else {
                tri(fb, clip, Rect::new(b.x + 15, b.y + 11, 14, 18), true, fg);
            }
        } else {
            let right = i == 2;
            let (bx, tx) = if right { (b.x + 26, b.x + 13) } else { (b.x + 12, b.x + 15) };
            unsafe { ffi::fb_fill(fb, clip, Rect::new(bx, b.y + 13, 3, 14), col) };
            tri(fb, clip, Rect::new(tx, b.y + 13, 12, 14), right, col);
        }
    }
}
