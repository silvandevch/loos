//! Pictograms for the built-in apps, drawn in white on their coloured tile (taskbar, Start, Alt+Tab, title bars,
//! desktop). Apps without one keep the tile's initial letter. Shapes are rounded rectangles and lines only, so they
//! stay crisp at every size and scale.
use crate::draw::Rect;
use crate::ffi::{self, Fb};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Glyph {
    Folder,
    Gear,
    Chart,
    Page,
    Prompt,
    Keypad,
    Globe,
    Bag,
}

/// The pictogram for an app name or window title (`LoOS ` prefix already removed), if it has one.
pub fn glyph_for(name: &[u8]) -> Option<Glyph> {
    let mut low = [0u8; 48];
    let n = name.len().min(low.len());
    for (d, s) in low.iter_mut().zip(&name[..n]) {
        *d = s.to_ascii_lowercase();
    }
    let s = &low[..n];
    let has = |k: &[u8]| s.windows(k.len()).any(|w| w == k);
    let starts = |k: &[u8]| s.starts_with(k);
    Some(if starts(b"files") || starts(b"explorer") {
        Glyph::Folder
    } else if starts(b"settings") {
        Glyph::Gear
    } else if starts(b"task manager") || has(b"taskmgr") {
        Glyph::Chart
    } else if has(b"notepad") {
        Glyph::Page
    } else if starts(b"cmd") || has(b"locmd") || has(b"loos-cmd") || has(b"terminal") {
        Glyph::Prompt
    } else if starts(b"calc") {
        Glyph::Keypad
    } else if starts(b"browser") || has(b"loos-browser") || has(b"lofox") {
        Glyph::Globe
    } else if starts(b"store") || has(b"loos-store") {
        Glyph::Bag
    } else {
        return None;
    })
}

/// Draws `g` in white inside the tile `r`; `bg` is the tile colour (for cut-outs).
pub fn draw(fb: *mut Fb, clip: Rect, r: Rect, g: Glyph, bg: u32) {
    const W: u32 = 0xFFFF_FFFF;
    const SOFT: u32 = 0xB0FF_FFFF;
    let u = (r.w / 12).max(1); // stroke unit
    let (cx, cy) = (r.x + r.w / 2, r.y + r.h / 2);
    let fill = |x: i32, y: i32, w: i32, h: i32, rad: i32, c: u32| unsafe { ffi::fb_fill_round(fb, clip, Rect::new(x, y, w, h), rad, c) };
    let ring = |x: i32, y: i32, w: i32, h: i32, rad: i32, t: i32, c: u32| unsafe { ffi::fb_stroke_round(fb, clip, Rect::new(x, y, w, h), rad, t, c) };
    match g {
        Glyph::Folder => {
            let (x, w) = (r.x + r.w * 2 / 10, r.w * 6 / 10);
            fill(x, r.y + r.h * 3 / 10, w * 2 / 5, r.h / 6, u, SOFT);
            fill(x, r.y + r.h * 4 / 10, w, r.h * 4 / 10, u, W);
        }
        Glyph::Gear => {
            let rr = r.w * 3 / 10;
            let t = (r.w / 8).max(2);
            fill(cx - t / 2, cy - rr - t / 2, t, 2 * rr + t, 1, W);
            fill(cx - rr - t / 2, cy - t / 2, 2 * rr + t, t, 1, W);
            let d = rr * 7 / 10;
            for (dx, dy) in [(-d, -d), (d, -d), (-d, d), (d, d)] {
                fill(cx + dx - t / 2, cy + dy - t / 2, t, t, 1, W);
            }
            fill(cx - rr * 3 / 4, cy - rr * 3 / 4, rr * 3 / 2, rr * 3 / 2, rr, W);
            fill(cx - rr / 3, cy - rr / 3, rr * 2 / 3 + 1, rr * 2 / 3 + 1, rr, bg);
        }
        Glyph::Chart => {
            let bw = (r.w / 8).max(2);
            let base = r.y + r.h * 3 / 4;
            for (k, hp) in [(0, 30), (1, 55), (2, 40)] {
                let h = r.h * hp / 100;
                fill(r.x + r.w * 25 / 100 + k * (bw + bw / 2 + 1), base - h, bw, h, 1, if k == 1 { W } else { SOFT });
            }
            fill(r.x + r.w * 2 / 10, base, r.w * 6 / 10, u.max(1), 0, W);
        }
        Glyph::Page => {
            let p = Rect::new(r.x + r.w * 27 / 100, r.y + r.h / 5, r.w * 46 / 100, r.h * 3 / 5);
            fill(p.x, p.y, p.w, p.h, u, W);
            for k in 0..3 {
                fill(p.x + p.w / 5, p.y + p.h / 4 + k * p.h / 5, p.w * 3 / 5 - if k == 2 { p.w / 5 } else { 0 }, u.max(1), 0, bg);
            }
        }
        Glyph::Prompt => {
            let t = (r.w / 12).max(2);
            let (x, y, s) = (r.x + r.w * 25 / 100, cy - r.h / 7, r.h / 7);
            // ">" as two short strokes stepped like a staircase
            for k in 0..s {
                fill(x + k, y + k, t, 1, 0, W);
                fill(x + k, y + 2 * s - k, t, 1, 0, W);
            }
            fill(x + s + t, y + 2 * s - t / 2, r.w / 4, t, 1, W);
        }
        Glyph::Keypad => {
            let k = r.w / 7;
            let g0 = Rect::new(cx - (3 * k + 2 * (k / 2)) / 2, r.y + r.h * 22 / 100, 0, 0);
            fill(g0.x, g0.y, 3 * k + 2 * (k / 2), k, 2, W);
            for row in 0..2 {
                for col in 0..3 {
                    fill(g0.x + col * (k + k / 2), g0.y + (row + 1) * (k + k / 2), k, k, 2, if row == 1 && col == 2 { W } else { SOFT });
                }
            }
        }
        Glyph::Globe => {
            let rr = r.w * 3 / 10;
            let t = (r.w / 16).max(1);
            ring(cx - rr, cy - rr, 2 * rr, 2 * rr, rr, t, W);
            ring(cx - rr / 2, cy - rr, rr, 2 * rr, rr / 2, t, W);
            fill(cx - rr, cy - t / 2, 2 * rr, t, 0, W);
        }
        Glyph::Bag => {
            let (x, w) = (r.x + r.w * 25 / 100, r.w / 2);
            let t = (r.w / 16).max(1);
            ring(cx - w / 4, r.y + r.h * 22 / 100, w / 2, r.h / 4, w / 4, t, W);
            fill(x, r.y + r.h * 36 / 100, w, r.h * 42 / 100, u, W);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn built_in_apps_have_pictograms_and_others_keep_their_letter() {
        for (n, g) in [
            (&b"Files"[..], Glyph::Folder),
            (b"Settings", Glyph::Gear),
            (b"Task Manager", Glyph::Chart),
            (b"Notepad - notes.md", Glyph::Page),
            (b"loos-notepad.exe", Glyph::Page),
            (b"Cmd", Glyph::Prompt),
            (b"loos-cmd.exe", Glyph::Prompt),
            (b"Calculator", Glyph::Keypad),
            (b"Browser", Glyph::Globe),
            (b"loos-store.exe", Glyph::Bag),
        ] {
            assert_eq!(glyph_for(n), Some(g), "{}", core::str::from_utf8(n).unwrap());
        }
        assert_eq!(glyph_for(b"kcalc"), None);
        assert_eq!(glyph_for(b"Welcome.txt"), None);
    }
}
