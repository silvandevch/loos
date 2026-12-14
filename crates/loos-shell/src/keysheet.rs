//! The keyboard shortcut sheet (Super+/, like ChromeOS's Ctrl+Alt+/ or GNOME's shortcut window): every live
//! binding from [`crate::shortcuts`] drawn as key caps, in two columns over the desktop. Any key or click closes it.
use crate::backend::ShellBackend;
use crate::compositor::Compositor;
use crate::draw::Rect;
use crate::ffi::{self, Fb};
use crate::font::ShellFont;
use crate::font_data;
use crate::shortcuts;
use alloc::string::String;
use alloc::vec::Vec;
use core::ffi::c_char;

const ROW: i32 = 26;
const HEAD: i32 = 64;
const PAD: i32 = 24;
/// Descriptions start here (wider key combinations push theirs along).
const KEY_COL: i32 = 186;

/// (keys, what they do) for every shortcut that is bound, then the fixed ones.
pub fn entries(be: &ShellBackend) -> Vec<(String, String)> {
    let mut v: Vec<(String, String)> = (0..shortcuts::ACTIONS.len())
        .filter_map(|i| shortcuts::binding(be, i).map(|c| (shortcuts::format(c), String::from(shortcuts::ACTIONS[i].label))))
        .collect();
    v.extend(shortcuts::FIXED.iter().map(|(k, d)| (String::from(*k), String::from(*d))));
    v
}

/// Columns for `n` entries: two, or three when two would not fit the screen's height.
pub fn columns(c: &Compositor, n: usize) -> i32 {
    let fit = ((c.lh() - 60 - HEAD - PAD) / ROW).max(1) as usize;
    if n > 2 * fit { 3 } else { 2 }
}

pub fn rect(c: &Compositor, n: usize) -> Rect {
    let (sw, sh) = (c.lw(), c.lh());
    let cols = columns(c, n);
    let w = (sw - 80).min(if cols == 3 { 1560 } else { 1040 });
    let rows = (n as i32 + cols - 1) / cols;
    let h = (HEAD + rows * ROW + PAD).min(sh - 60);
    Rect::new((sw - w) / 2, (sh - h) / 2, w, h)
}

fn font(size: i32, bold: bool) -> ShellFont {
    let face = if bold { core::ptr::addr_of!(font_data::loos_font_semibold) } else { core::ptr::addr_of!(font_data::loos_font_regular) };
    ShellFont { face, size }
}

fn z(s: &str) -> Vec<u8> {
    let mut b = Vec::from(s.as_bytes());
    b.push(0);
    b
}

/// Draws "Ctrl+Super+T" as caps; returns the width used.
fn caps(fb: *mut Fb, clip: Rect, x: i32, y: i32, keys: &str, c: &Compositor) -> i32 {
    let th = &c.theme;
    let f = font(12, true);
    let mut cx = x;
    for (i, k) in keys.split('+').enumerate() {
        if i > 0 {
            unsafe { ffi::fb_text_ex(fb, clip, cx + 2, y + 3, b"+\0".as_ptr() as *const c_char, th.text_dim, font(12, false)) };
            cx += 14;
        }
        let k = z(k.trim());
        let w = unsafe { ffi::shell_text_width_ex(k.as_ptr() as *const c_char, f) } + 14;
        let r = Rect::new(cx, y, w.max(24), ROW - 6);
        unsafe {
            ffi::fb_fill_round(fb, clip, Rect::new(r.x, r.y + 2, r.w, r.h), 5, th.border);
            ffi::fb_fill_round(fb, clip, r, 5, th.surface_hi);
            ffi::fb_text_ex(fb, clip, r.x + (r.w - (w - 14)) / 2, r.y + 3, k.as_ptr() as *const c_char, th.text, f);
        }
        cx += r.w;
    }
    cx - x
}

pub fn draw(be: &ShellBackend, c: &Compositor, fb: *mut Fb, clip: Rect) {
    let all = entries(be);
    let r = rect(c, all.len());
    if !r.overlaps(clip) {
        return;
    }
    let th = &c.theme;
    unsafe {
        ffi::fb_fill(fb, clip, Rect::new(0, 0, c.lw(), c.lh()), 0x6000_0000);
        ffi::fb_shadow(fb, clip, r, 14, 30, 8, 0x7000_0000);
        ffi::fb_fill_round(fb, clip, r, 14, c.flyout_color());
        ffi::fb_stroke_round(fb, clip, r, 14, 1, th.border);
        ffi::fb_text_ex(fb, clip, r.x + PAD, r.y + 18, b"Keyboard shortcuts\0".as_ptr() as *const c_char, th.text, font(20, true));
        let hint = b"Change them in Settings > Behavior. Any key closes this.\0";
        let hw = ffi::shell_text_width_ex(hint.as_ptr() as *const c_char, font(12, false));
        ffi::fb_text_ex(fb, clip, r.x + r.w - PAD - hw, r.y + 24, hint.as_ptr() as *const c_char, th.text_dim, font(12, false));
    }
    let rows = ((r.h - HEAD - PAD) / ROW).max(1) as usize;
    let cols = columns(c, all.len());
    let col_w = (r.w - (cols + 1) * PAD) / cols;
    if all.len() > rows * cols as usize {
        // a small screen: say where the rest is
        let more = b"The rest: Settings > Behavior\0";
        unsafe { ffi::fb_text_ex(fb, clip, r.x + PAD, r.y + r.h - 22, more.as_ptr() as *const c_char, th.text_dim, font(12, false)) };
    }
    for (i, (keys, what)) in all.iter().enumerate().take(rows * cols as usize) {
        let (col, row) = (i / rows, i % rows);
        let x = r.x + PAD + col as i32 * (col_w + PAD);
        let y = r.y + HEAD + row as i32 * ROW;
        let used = caps(fb, clip, x, y, keys, c).max(KEY_COL);
        let w = z(what);
        let room = col_w - used - 12;
        let fit = unsafe { ffi::shell_text_fit(w.as_ptr() as *const c_char, room) } as usize;
        let mut cut = w[..fit.min(w.len() - 1)].to_vec();
        if fit < w.len() - 1 {
            // too long for the column: end on "..." instead of mid-word
            let keep = unsafe { ffi::shell_text_fit(w.as_ptr() as *const c_char, room - 16) } as usize;
            cut.truncate(keep.min(cut.len()));
            while cut.last() == Some(&b' ') { cut.pop(); }
            cut.extend_from_slice(b"...");
        }
        cut.push(0);
        unsafe { ffi::fb_text_ex(fb, clip, x + used + 12, y + 3, cut.as_ptr() as *const c_char, th.text, font(13, false)) };
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn lists_every_bound_shortcut_and_the_fixed_ones() {
        let _g = crate::test_lock();
        let (d, _fb) = crate::desktop::tests::desk(1280, 800);
        let e = super::entries(&d.be);
        assert!(e.iter().any(|(k, w)| k == "Super+/" && w.contains("keyboard shortcuts")));
        assert!(e.iter().any(|(k, _)| k == "Ctrl+Alt+Delete"));
        assert_eq!(e.len(), crate::shortcuts::ACTIONS.len() + crate::shortcuts::FIXED.len());
    }
}
