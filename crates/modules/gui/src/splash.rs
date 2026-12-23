//! The screen while the desktop starts: wordmark, tagline and a progress bar.
use kernel::console::Video;
use kernel::log::now_ms;
use loos_shell::draw::{Canvas, Rect};
use loos_shell::{font_data, text};

pub(crate) struct Splash<'a> {
    video: &'a Video,
    scale: i32,
    /// Progress shown, 0..=100 in 24.8 fixed point.
    at: i32,
}

const BAR: (i32, i32) = (320, 5);

impl<'a> Splash<'a> {
    pub(crate) fn start(video: &'a Video, scale: i32) -> Self {
        let s = Splash { video, scale, at: 0 };
        s.draw(None, "");
        video.present(0, 0, video.w, video.h);
        s
    }

    fn draw(&self, only: Option<Rect>, label: &str) {
        let v = self.video;
        // SAFETY: the module has the screen; the buffer is w * h pixels.
        let px = unsafe { core::slice::from_raw_parts_mut(v.back, (v.w * v.h) as usize) };
        let mut c = Canvas { px, w: v.w, h: v.h, stride: v.w, scale: self.scale };
        let s = Rect::new(0, 0, c.lw(), c.lh());
        let clip = only.unwrap_or(s);
        c.gradient_v(clip, s, 0xFF0B101A, 0xFF05080F);
        c.radial_glow(clip, s.w * 78 / 100, s.h * 20 / 100, s.w * 55 / 100, 0xFF3B82F6, 70);
        c.radial_glow(clip, s.w * 12 / 100, s.h * 95 / 100, s.w * 45 / 100, 0xFF7C3AED, 46);
        let (bold, regular) = (font_data::semibold(), font_data::regular());
        let w = text::width(&bold, 72, b"LoOS");
        text::draw(&mut c, clip, s.w / 2 - w / 2, s.h / 2 - 96, b"LoOS", 0xFFF3F4F6, &bold, 72);
        c.fill_circle(clip, s.w / 2 + w / 2 + 7, s.h / 2 - 40, 5, 0xFF3B82F6); // the accent dot after the wordmark
        let centred = |c: &mut Canvas<'_>, y: i32, t: &str, color: u32, size: i32| {
            text::draw(c, clip, s.w / 2 - text::width(&regular, size, t.as_bytes()) / 2, y, t.as_bytes(), color, &regular, size);
        };
        centred(&mut c, s.h / 2 - 8, "Local only.", 0xFF9CA3AF, 16);
        let b = self.bar(s);
        c.fill_round(clip, b, BAR.1 / 2 + 1, 0x30FFFFFF);
        let done = b.w * self.at / 25600;
        if done > 0 {
            let f = Rect::new(b.x, b.y, done.max(BAR.1), b.h);
            c.radial_glow(clip, f.x + f.w, b.y + b.h / 2, 26, 0xFF3B82F6, 90);
            c.fill_round(clip, f, BAR.1 / 2 + 1, 0xFF60A5FA);
        }
        centred(&mut c, b.y + 20, label, 0xFF6B7280, 13);
    }

    fn bar(&self, screen: Rect) -> Rect {
        Rect::new(screen.w / 2 - BAR.0 / 2, screen.h / 2 + 70, BAR.0, BAR.1)
    }

    /// Moves the bar to `percent` over about 150 ms.
    pub(crate) fn progress(&mut self, percent: i32, label: &str) {
        let (v, sc) = (self.video, self.scale);
        let b = self.bar(Rect::new(0, 0, v.w * 100 / sc, v.h * 100 / sc));
        let area = Rect::new(b.x - 60, b.y - 20, b.w + 120, 70);
        let (from, to, start) = (self.at, percent * 256, now_ms());
        loop {
            let t = (now_ms().wrapping_sub(start) * 256 / 150).min(256) as i32;
            self.at = from + (to - from) * (256 - ((256 - t) * (256 - t) >> 8)) / 256;
            self.draw(Some(area), label);
            v.present(area.x * sc / 100 - 2, area.y * sc / 100 - 2, area.w * sc / 100 + 5, area.h * sc / 100 + 5);
            if t == 256 {
                break;
            }
        }
    }
}

/// Fades from `old` to what is in the buffer.
pub(crate) fn fade(v: &Video, old: &[u32], ms: u32) {
    // SAFETY: the module has the screen; the buffer is w * h pixels.
    let back = unsafe { core::slice::from_raw_parts_mut(v.back, (v.w * v.h) as usize) };
    let new = back.to_vec();
    let start = now_ms();
    loop {
        let t = now_ms().wrapping_sub(start) * 256 / ms.max(1);
        if t >= 256 {
            break;
        }
        for ((b, &o), &n) in back.iter_mut().zip(old).zip(&new) {
            let mix = |mask: u32| (u64::from(o & mask) * u64::from(256 - t) + u64::from(n & mask) * u64::from(t) >> 8) as u32 & mask;
            *b = 0xff00_0000 | mix(0xff_00ff) | mix(0xff00);
        }
        v.present(0, 0, v.w, v.h);
    }
    back.copy_from_slice(&new);
    v.present(0, 0, v.w, v.h);
}
