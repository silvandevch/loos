//! The "Lines" wallpaper (`ui.wallpaper=5`): the LoOS mark in an outlined hexagon on a flat colour, with a bundle of
//! thin lines that twists its way across. All colours come from the theme: the lines run around the accent's hue.
//! The composition is LoOS's own drawing after the look of Caffyne's desktop (see THIRD-PARTY.md, Inspiration).
use crate::draw::{blend, mix, Rect, Theme};
use crate::gfx::{alpha, isqrt64, sin10};
use crate::theme::{hsl, to_hsl};

const LINES: i32 = 27;
/// The two edges of the bundle: turning points (x, y) on a 1104 x 709 sheet, eased between.
const A: [(i32, i32); 7] = [(-40, 495), (268, 190), (478, 502), (697, 222), (975, 527), (1190, 330), (1400, 480)];
const B: [(i32, i32); 8] = [(-260, 420), (30, 251), (360, 456), (562, 375), (782, 511), (1060, 285), (1270, 470), (1500, 260)];

/// y (1/256 px) of an edge at x, both in sheet units scaled by 256.
fn edge(pts: &[(i32, i32)], x: i32) -> i32 {
    let i = pts.windows(2).position(|w| x < w[1].0 * 256).unwrap_or(pts.len() - 2);
    let (p, q) = (pts[i], pts[i + 1]);
    let t = ((x - p.0 * 256) as i64 * 1800 / ((q.0 - p.0) as i64 * 256)).clamp(0, 1800) as i32;
    let ease = (16384 - sin10(t + 900)) / 2; // half a cosine, 0..16384
    p.1 * 256 + ((q.1 - p.1) as i64 * 256 * ease as i64 >> 14) as i32
}

/// Paints the part of the wallpaper inside `v` (device px) into `px`.
pub fn paint(px: &mut [u32], stride: i32, w: i32, h: i32, v: Rect, t: &Theme, strength: i32) {
    let light = crate::theme::is_light(t.desktop);
    for y in v.y..v.y + v.h {
        px[(y * stride + v.x) as usize..(y * stride + v.x + v.w) as usize].fill(t.desktop);
    }
    mark(px, stride, w, h, v, t.desktop, mix(t.desktop, t.surface_hi, if light { 200 } else { 235 }));
    if strength <= 0 {
        return;
    }
    // the sheet covers the screen: same factor both ways, centred
    let k = (w as i64 * 256 / 1104).max(h as i64 * 256 / 709) as i32;
    let (ox, oy) = ((w - 1104 * k / 256) / 2, (h - 709 * k / 256) / 2);
    let (mut hue, mut sat, mut lum) = (0, 0, 0);
    to_hsl(t.accent, &mut hue, &mut sat, &mut lum);
    let lum = if light { lum.min(58) } else { lum.max(74) };
    let ends = [hsl(hue + 58, (sat * 9 / 10).min(85), lum), t.accent, hsl(hue - 34, sat, lum)];
    let half = (h * 256 / 1080 * 11 / 16).max(150); // half a line's width, 1/256 px
    let curve = |x: i32, l: i32| {
        let sx = ((x - ox) as i64 * 65536 / k as i64) as i32;
        let (a, b) = (edge(&A, sx), edge(&B, sx));
        let u = l * 256 / (LINES - 1);
        // the middle lines hang a little, so the knots are woven rather than single points
        let sag = u * (256 - u) / 256 * sin10(sx / 256 * 5) / 1100;
        let y = a as i64 + (b - a) as i64 * u as i64 / 256 + sag as i64;
        (oy as i64 * 256 + y * k as i64 / 256) as i32
    };
    for x in v.x..v.x + v.w {
        let q = x * 512 / w.max(1);
        let col = if q < 256 { mix(ends[0], ends[1], q) } else { mix(ends[1], ends[2], q - 256) };
        for l in 0..LINES {
            let y = curve(x, l);
            let slope = (curve(x + 1, l) - curve(x - 1, l)) as i64 / 2;
            // vertical reach of a line of constant width on this slope
            let reach = isqrt64(65536 + slope * slope) as i64;
            let edge = half as i64 * reach / 256;
            let span = ((edge + reach) / 256 + 1) as i32;
            for yy in (y / 256 - span).max(v.y)..(y / 256 + span + 1).min(v.y + v.h) {
                let d = ((yy * 256 + 128 - y) as i64).abs() * 256 / reach;
                let cov = (half as i64 + 128 - d).clamp(0, 256) as i32;
                if cov > 0 {
                    let p = &mut px[(yy * stride + x) as usize];
                    *p = blend(*p, alpha(col, (cov * strength.min(100) * 235 / 25600) as u32));
                }
            }
        }
    }
}

/// The hexagon and the four cells of the LoOS mark, turned on their corner.
fn mark(px: &mut [u32], stride: i32, w: i32, h: i32, v: Rect, bg: u32, ink: u32) {
    let (cx, cy) = (w * 8, h * 8); // 1/16 px
    let rad = h * 16 * 245 / 1000;
    let half = rad * 72 / 1000;
    let bx = rad * 866 / 1000;
    let hex = [(0, -rad), (bx, -rad / 2), (bx, rad / 2), (0, rad), (-bx, rad / 2), (-bx, -rad / 2)];
    let (cell, off, round) = (rad * 180 / 1000, rad * 315 / 1000, rad * 50 / 1000);
    let r = Rect::new((cx - rad - half) / 16 - 1, (cy - rad - half) / 16 - 1, (rad + half) / 8 + 3, (rad + half) / 8 + 3).intersect(v);
    for y in r.y..r.y + r.h {
        for x in r.x..r.x + r.w {
            let p = (x * 16 + 8 - cx, y * 16 + 8 - cy);
            let mut d = i32::MAX;
            for i in 0..6 {
                d = d.min(crate::gfx::dist_line(p, hex[i], hex[(i + 1) % 6]) - half);
            }
            // turned 45 degrees: the cells are upright squares in (u, w)
            let (u, q) = ((p.0 + p.1) * 181 / 256, (p.1 - p.0) * 181 / 256);
            for (i, (a, b)) in [(-1, -1), (1, -1), (-1, 1), (1, 1)].into_iter().enumerate() {
                let (a, b) = (u - a * off * 8 / 10, q - b * off * 8 / 10);
                let e = if i == 1 {
                    isqrt64(a as i64 * a as i64 + b as i64 * b as i64) - cell
                } else {
                    let (mx, my) = (a.abs() - cell + round, b.abs() - cell + round);
                    let (sx, sy) = (mx.max(0) as i64, my.max(0) as i64);
                    isqrt64(sx * sx + sy * sy) + mx.max(my).min(0) - round
                };
                d = d.min(e);
            }
            let cov = (8 - d).clamp(0, 16);
            if cov > 0 {
                px[(y * stride + x) as usize] = mix(bg, ink, cov * 16);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_partial_repaint_matches_the_whole_picture() {
        let t = Theme { desktop: 0xFF1E_1E2E, surface_hi: 0xFF31_3244, accent: 0xFFB4_BEFE, ..Theme::default() };
        let (w, h) = (320, 200);
        let mut full = alloc::vec![0u32; (w * h) as usize];
        paint(&mut full, w, w, h, Rect::new(0, 0, w, h), &t, 100);
        let part = Rect::new(90, 60, 120, 70);
        let mut some = alloc::vec![0u32; (w * h) as usize];
        paint(&mut some, w, w, h, part, &t, 100);
        for y in part.y..part.y + part.h {
            for x in part.x..part.x + part.w {
                assert_eq!(full[(y * w + x) as usize], some[(y * w + x) as usize], "{x},{y}");
            }
        }
        assert!(full.iter().any(|&p| p != t.desktop) && full[(w * h - 1) as usize] == t.desktop);
    }
}
