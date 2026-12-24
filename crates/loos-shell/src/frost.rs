//! The blurred wallpaper: a small copy of the cached wallpaper (1/8 size), box-blurred, stretched back when drawn.
//! Panels that sit on the wallpaper use it as frosted glass, and the dash uses it as its backdrop. Windows are never
//! part of it, so no window text can bleed into a panel.
use crate::draw::{blend, Canvas, Rect};
use alloc::vec::Vec;

const STEP: i32 = 8;

#[derive(Default)]
pub struct Frost {
    w: i32,
    h: i32,
    px: Vec<u32>,
    /// The wallpaper it was made from (`Compositor::wall_key`).
    pub key: u32,
}

#[inline(always)]
fn lerp(a: u32, b: u32, t: u32) -> u32 {
    let rb = ((a & 0x00FF_00FF) * (256 - t) + (b & 0x00FF_00FF) * t) >> 8 & 0x00FF_00FF;
    let g = ((a & 0x0000_FF00) * (256 - t) + (b & 0x0000_FF00) * t) >> 8 & 0x0000_FF00;
    0xFF00_0000 | rb | g
}

impl Frost {
    pub fn ready(&self) -> bool {
        !self.px.is_empty()
    }

    /// Builds it from the `sw` x `sh` device-pixel wallpaper `src`. `flat`: the ground of a line drawing, whose colours
    /// are lifted away from it; blurring thin lines would leave little of them.
    pub fn build(&mut self, src: &[u32], sw: i32, sh: i32, key: u32, flat: Option<u32>) {
        self.key = key;
        self.w = (sw + STEP - 1) / STEP;
        self.h = (sh + STEP - 1) / STEP;
        self.px.clear();
        self.px.resize((self.w * self.h) as usize, 0);
        let (w, px) = (self.w, crate::bands::Shared(self.px.as_mut_ptr()));
        // The work is in reading the wallpaper: rows of cells as wide as that.
        crate::bands::rows(sw * STEP, self.h, &|from, end| for by in from..end {
            for bx in 0..w {
                let (mut r, mut g, mut b, mut n) = (0, 0, 0, 0);
                for y in by * STEP..((by + 1) * STEP).min(sh) {
                    for x in bx * STEP..((bx + 1) * STEP).min(sw) {
                        let p = src[(y * sw + x) as usize];
                        r += p >> 16 & 255;
                        g += p >> 8 & 255;
                        b += p & 255;
                        n += 1;
                    }
                }
                let n = n.max(1);
                if let Some(f) = flat {
                    // each cell as far as its brightest channel allows, so the hue stays
                    let (v, f) = ([r / n, g / n, b / n].map(|v| v as i32), [f >> 16 & 255, f >> 8 & 255, f & 255].map(|v| v as i32));
                    let gain = (0..3).filter(|&i| v[i] > f[i]).map(|i| (225 - f[i]).max(0) * 100 / (v[i] - f[i])).min().unwrap_or(100).clamp(100, 420);
                    let lift = |i: usize| (f[i] + (v[i] - f[i]) * gain / 100).clamp(0, 255) as u32 * n;
                    (r, g, b) = (lift(0), lift(1), lift(2));
                }
                // SAFETY: one of the `w * h` cells, and this processor's.
                unsafe { *px.at((by * w + bx) as usize) = 0xFF00_0000 | (r / n) << 16 | (g / n) << 8 | b / n };
            }
        });
        // three box passes each way are close to a gaussian
        let rad = (sh / STEP / 45).max(2);
        let (w, h) = (self.w, self.h);
        let mut line = Vec::new();
        for _ in 0..3 {
            for y in 0..h {
                self.pass(&mut line, y * w, 1, w, rad);
            }
            for x in 0..w {
                self.pass(&mut line, x, w, h, rad);
            }
        }
    }

    /// One box blur over `n` pixels from `at`, `step` apart.
    fn pass(&mut self, line: &mut Vec<u32>, at: i32, step: i32, n: i32, rad: i32) {
        line.clear();
        line.extend((0..n).map(|i| self.px[(at + i * step) as usize]));
        let get = |i: i32| line[i.clamp(0, n - 1) as usize];
        let ch = |p: u32| [p >> 16 & 255, p >> 8 & 255, p & 255];
        let mut s = [0u32; 3];
        for i in -rad..=rad {
            for (a, b) in s.iter_mut().zip(ch(get(i))) {
                *a += b;
            }
        }
        let k = 2 * rad as u32 + 1;
        for i in 0..n {
            self.px[(at + i * step) as usize] = 0xFF00_0000 | (s[0] / k) << 16 | (s[1] / k) << 8 | s[2] / k;
            let (add, sub) = (ch(get(i + rad + 1)), ch(get(i - rad)));
            for c in 0..3 {
                s[c] = s[c] + add[c] - sub[c];
            }
        }
    }

    /// Fills the rounded logical rect `r` with the blurred wallpaper under the tint `c`.
    pub fn fill(&self, cv: &mut Canvas, clip: Rect, r: Rect, rad: i32, c: u32) {
        let d = cv.drect(r);
        let v = d.intersect(cv.clip_dev(clip));
        let rad = cv.dv(rad).min(d.w / 2).min(d.h / 2);
        if v.is_empty() || self.w <= 0 || self.h <= 0 {
            return;
        }
        // sample positions in 1/256 of a cell, centred on the blocks
        let at = |v: i32, n: i32| {
            let q = (v * 256 + 128) / STEP - 128;
            let q = q.clamp(0, (n - 1) * 256);
            ((q >> 8) as usize, ((q >> 8) + 1).min(n - 1) as usize, (q & 255) as u32)
        };
        let w = self.w as usize;
        // Only the frosted cells under this clip are needed.
        let cmin = at(v.x, self.w).0;
        let cmax = at(v.x + v.w - 1, self.w).1;
        let mut cells = Vec::with_capacity(cmax - cmin + 1);
        let paint_full = |row: &mut [u32], x: i32, cells: &[u32]| {
            let (x0, x1, tx) = at(x, self.w);
            row[x as usize] = lerp(cells[x0 - cmin], cells[x1 - cmin], tx);
        };
        for y in v.y..v.y + v.h {
            let (y0, y1, ty) = at(y, self.h);
            let corner = rad > 0 && (y < d.y + rad || y >= d.y + d.h - rad);
            // this row's visible cells, tinted; between them only one interpolation is left per pixel
            cells.clear();
            cells.extend((cmin..=cmax).map(|i| blend(lerp(self.px[y0 * w + i], self.px[y1 * w + i], ty), c)));
            let row = cv.row(y);
            let x_end = v.x + v.w;
            let (full_l, full_r) = if corner {
                ((d.x + rad).max(v.x), (d.x + d.w - rad).min(x_end))
            } else {
                (v.x, x_end)
            };
            if full_r <= full_l {
                for x in v.x..x_end {
                    let cov = if corner && (x < d.x + rad || x >= d.x + d.w - rad) { crate::draw::rr_cov(d, rad, x, y) as u32 } else { 255 };
                    if cov == 0 {
                        continue;
                    }
                    let (x0, x1, tx) = at(x, self.w);
                    let p = lerp(cells[x0 - cmin], cells[x1 - cmin], tx);
                    let q = &mut row[x as usize];
                    *q = if cov == 255 { p } else { blend(*q, (p & 0x00FF_FFFF) | cov << 24) };
                }
            } else {
                for x in v.x..full_l {
                    let cov = if corner { crate::draw::rr_cov(d, rad, x, y) as u32 } else { 255 };
                    if cov == 0 {
                        continue;
                    }
                    let (x0, x1, tx) = at(x, self.w);
                    let p = lerp(cells[x0 - cmin], cells[x1 - cmin], tx);
                    let q = &mut row[x as usize];
                    *q = if cov == 255 { p } else { blend(*q, (p & 0x00FF_FFFF) | cov << 24) };
                }
                for x in full_l..full_r {
                    paint_full(row, x, &cells);
                }
                for x in full_r..x_end {
                    let cov = if corner { crate::draw::rr_cov(d, rad, x, y) as u32 } else { 255 };
                    if cov == 0 {
                        continue;
                    }
                    let (x0, x1, tx) = at(x, self.w);
                    let p = lerp(cells[x0 - cmin], cells[x1 - cmin], tx);
                    let q = &mut row[x as usize];
                    *q = if cov == 255 { p } else { blend(*q, (p & 0x00FF_FFFF) | cov << 24) };
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_flat_wallpaper_stays_flat_and_an_edge_softens() {
        let mut f = Frost::default();
        f.build(&[0xFF20_4060; 320 * 200], 320, 200, 7, None);
        assert!(f.ready() && f.key == 7);
        assert!(f.px.iter().all(|&p| p == 0xFF20_4060), "a flat picture is unchanged");
        let src: Vec<u32> = (0..320 * 200).map(|i| if i % 320 < 160 { 0xFF00_0000 } else { 0xFFFF_FFFF }).collect();
        f.build(&src, 320, 200, 8, None);
        let mid = f.px[(12 * f.w + f.w / 2) as usize] & 255;
        assert!((60..200).contains(&mid), "{mid}");
        assert!(f.px[(12 * f.w) as usize] & 255 < 10);
    }
}
