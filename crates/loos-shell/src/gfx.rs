//! Drawing context for the shell's modern surfaces (bar, dash, tiles, quick settings): text from `&str`, frosted
//! panels, anti-aliased strokes, progress rings and the outline icon set. Integer math only.
//!
//! Strokes are drawn from signed distances in 1/16 device px, so overlapping parts of one icon never double up
//! when the colour is translucent, and everything stays sharp at any UI scale.
use crate::compositor::Compositor;
use crate::draw::{blend, mix, Canvas, Rect};
use crate::ffi::{self, Fb};
use crate::font::Font;
use crate::font_data;

/// sin(0..=90 degrees) in Q14.
const SIN: [i32; 91] = [
    0, 286, 572, 857, 1143, 1428, 1713, 1997, 2280, 2563, 2845, 3126, 3406, 3686, 3964, 4240, 4516, 4790, 5063, 5334, 5604, 5872, 6138,
    6402, 6664, 6924, 7182, 7438, 7692, 7943, 8192, 8438, 8682, 8923, 9162, 9397, 9630, 9860, 10087, 10311, 10531, 10749, 10963, 11174,
    11381, 11585, 11786, 11982, 12176, 12365, 12551, 12733, 12911, 13085, 13255, 13421, 13583, 13741, 13894, 14044, 14189, 14330, 14466,
    14598, 14726, 14849, 14968, 15082, 15191, 15296, 15396, 15491, 15582, 15668, 15749, 15826, 15897, 15964, 16026, 16083, 16135, 16182,
    16225, 16262, 16294, 16322, 16344, 16362, 16374, 16382, 16384,
];

/// sin of an angle in tenths of a degree, Q14.
pub fn sin10(a: i32) -> i32 {
    let a = a.rem_euclid(3600);
    let (a, neg) = if a >= 1800 { (a - 1800, true) } else { (a, false) };
    let a = if a > 900 { 1800 - a } else { a };
    let (i, f) = ((a / 10) as usize, a % 10);
    let v = if i >= 90 { SIN[90] } else { SIN[i] + (SIN[i + 1] - SIN[i]) * f / 10 };
    if neg { -v } else { v }
}
/// The point at `a` tenths of a degree clockwise from 12 o'clock, on a circle of radius `r`.
fn polar(a: i32, r: i32) -> (i32, i32) {
    ((r as i64 * sin10(a) as i64 >> 14) as i32, -((r as i64 * sin10(a + 900) as i64 >> 14) as i32))
}

pub fn isqrt64(v: i64) -> i32 {
    if v <= u32::MAX as i64 {
        return crate::draw::isqrt(v.max(0) as u32) as i32;
    }
    let mut x = 1i64 << ((64 - v.leading_zeros() as i64 + 1) / 2);
    loop {
        let y = (x + v / x) >> 1;
        if y >= x {
            return x as i32;
        }
        x = y;
    }
}

/// Distance (same unit as the points) from `p` to the segment `a`-`b`.
pub fn dist_line(p: (i32, i32), a: (i32, i32), b: (i32, i32)) -> i32 {
    dist_seg(p, a, b)
}
fn dist_seg(p: (i32, i32), a: (i32, i32), b: (i32, i32)) -> i32 {
    isqrt64(seg2(p, a, b))
}
/// The square of it.
fn seg2(p: (i32, i32), a: (i32, i32), b: (i32, i32)) -> i64 {
    let (dx, dy) = ((b.0 - a.0) as i64, (b.1 - a.1) as i64);
    let (px, py) = ((p.0 - a.0) as i64, (p.1 - a.1) as i64);
    let l2 = dx * dx + dy * dy;
    let t = if l2 == 0 { 0 } else { (px * dx + py * dy).clamp(0, l2) };
    let (ex, ey) = if l2 == 0 { (px, py) } else { (px - dx * t / l2, py - dy * t / l2) };
    ex * ex + ey * ey
}
#[inline(always)]
fn sq(v: i32) -> i64 {
    v as i64 * v as i64
}
/// Coverage of a point whose squared distance from a centre is `d2` by the band `r` +- `half`: the root is only taken
/// on its two edges, which few pixels lie on.
#[inline(always)]
fn band(d2: i64, r: i32, half: i32) -> u32 {
    let (lo, hi) = (r - half, r + half);
    if d2 >= sq(hi + 8) || (lo > 8 && d2 <= sq(lo - 8)) {
        0
    } else if hi > 8 && d2 <= sq(hi - 8) && (lo <= -8 || d2 >= sq(lo + 8)) {
        255
    } else {
        cover((isqrt64(d2) - r).abs() - half)
    }
}
/// An arc from angle `a0` clockwise to `a1` (tenths of a degree) with round ends, set up once for many points.
struct Arc {
    c: (i32, i32),
    r: i32,
    span: i32,
    /// Directions of the two ends, and the ends themselves.
    dir: [(i32, i32); 2],
    end: [(i32, i32); 2],
}
impl Arc {
    fn new(c: (i32, i32), r: i32, a0: i32, a1: i32) -> Self {
        Self { c, r, span: a1 - a0, dir: [polar(a0, 1024), polar(a1, 1024)], end: [polar(a0, r), polar(a1, r)] }
    }
    fn cov(&self, p: (i32, i32), half: i32) -> u32 {
        let v = (p.0 - self.c.0, p.1 - self.c.1);
        let d2 = sq(v.0) + sq(v.1);
        let on = band(d2, self.r, half);
        if on == 0 || self.span >= 3600 {
            return on;
        }
        let cross = |a: (i32, i32), b: (i32, i32)| a.0 as i64 * b.1 as i64 - a.1 as i64 * b.0 as i64;
        let [u, w] = self.dir;
        let inside = if self.span <= 1800 { cross(u, v) >= 0 && cross(v, w) >= 0 } else { !(cross(w, v) > 0 && cross(v, u) > 0) };
        if inside {
            return on;
        }
        self.end.iter().map(|e| band(sq(v.0 - e.0) + sq(v.1 - e.1), 0, half)).max().unwrap_or(0)
    }
}
/// Signed distance to a rounded rectangle's edge (negative inside).
fn dist_rr(p: (i32, i32), x: i32, y: i32, w: i32, h: i32, r: i32) -> i32 {
    let (qx, qy) = ((2 * p.0 - 2 * x - w).abs() / 2 - w / 2 + r, (2 * p.1 - 2 * y - h).abs() / 2 - h / 2 + r);
    let (mx, my) = (qx.max(0) as i64, qy.max(0) as i64);
    isqrt64(mx * mx + my * my) + qx.max(qy).min(0) - r
}

/// A part of an outline icon, on a 240 x 240 grid. Angles are degrees clockwise from 12 o'clock.
#[derive(Clone, Copy)]
pub enum P {
    /// Line.
    L(i32, i32, i32, i32),
    /// Circle outline: centre, radius.
    C(i32, i32, i32),
    /// Arc outline.
    A(i32, i32, i32, i32, i32),
    /// Rounded rectangle outline: x, y, w, h, corner radius.
    R(i32, i32, i32, i32, i32),
    /// Filled dot.
    D(i32, i32, i32),
    /// Soft (translucent) disc and rounded rectangle, under the outline.
    Sc(i32, i32, i32),
    Sr(i32, i32, i32, i32, i32),
}
use P::*;

/// The outline icons.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Icon {
    Dash, Search, Dock, Workspaces, Focused, Network, NetworkOff, Processes, Memory, Clock, Calendar, Media, Calculator, Bell, BellOff,
    Sliders, Power, Bolt, Battery, Keyboard, Volume, Muted, Sun, Disk, Grid, Layers, Brush, Pictures, Palette, Moon, Camera, Leaf, Scales,
    Gauge, Play, Pause, Prev, Next, Chevron, ChevronLeft, Plus, Minus, Timer, Stopwatch, Stop, Tiles, Night, Text, Folder, Gear, InBar, InDash,
    OnDesktop, Check, Reset,
}

/// The parts of an icon.
pub fn parts(i: Icon) -> &'static [P] {
    match i {
        Icon::Dash => &[L(120, 22, 205, 70), L(205, 70, 205, 170), L(205, 170, 120, 218), L(120, 218, 35, 170), L(35, 170, 35, 70), L(35, 70, 120, 22),
            D(120, 80, 21), D(78, 120, 21), D(162, 120, 21), D(120, 160, 21)],
        Icon::Search => &[Sc(104, 104, 66), C(104, 104, 66), L(152, 152, 208, 208)],
        Icon::Dock => &[Sr(24, 44, 192, 152, 14), R(24, 44, 192, 152, 14), D(80, 160, 11), D(120, 160, 11), D(160, 160, 11)],
        Icon::Workspaces => &[Sr(32, 96, 176, 112, 14), R(32, 96, 176, 112, 14), L(48, 64, 192, 64), L(66, 32, 174, 32)],
        Icon::Focused => &[Sr(24, 40, 192, 160, 14), R(24, 40, 192, 160, 14), D(56, 74, 10), D(88, 74, 10)],
        Icon::Network => &[Sc(120, 120, 92), C(120, 120, 92), L(28, 120, 212, 120), A(184, 120, 112, 214, 326), A(56, 120, 112, 34, 146)],
        Icon::NetworkOff => &[C(120, 120, 92), L(54, 54, 186, 186)],
        Icon::Processes => &[Sr(56, 56, 128, 128, 12), R(56, 56, 128, 128, 12), R(98, 98, 44, 44, 4), L(90, 24, 90, 56), L(150, 24, 150, 56), L(90, 184, 90, 216),
            L(150, 184, 150, 216), L(24, 90, 56, 90), L(24, 150, 56, 150), L(184, 90, 216, 90), L(184, 150, 216, 150)],
        Icon::Memory => &[Sr(20, 64, 200, 96, 10), R(20, 64, 200, 96, 10), L(68, 94, 68, 130), L(104, 94, 104, 130), L(140, 94, 140, 130), L(176, 94, 176, 130),
            L(50, 160, 50, 186), L(98, 160, 98, 186), L(142, 160, 142, 186), L(190, 160, 190, 186)],
        Icon::Clock => &[Sc(120, 120, 94), C(120, 120, 94), L(120, 66, 120, 122), L(120, 122, 162, 122)],
        Icon::Calendar => &[Sr(32, 44, 176, 168, 14), R(32, 44, 176, 168, 14), L(32, 92, 208, 92), L(80, 24, 80, 60), L(160, 24, 160, 60)],
        Icon::Media => &[C(60, 182, 30), C(172, 156, 30), L(90, 182, 90, 62), L(202, 156, 202, 30), L(90, 62, 202, 30), L(90, 102, 202, 70)],
        Icon::Calculator => &[Sr(40, 22, 160, 196, 14), R(40, 22, 160, 196, 14), R(72, 54, 96, 40, 6), D(80, 132, 10), D(120, 132, 10), D(160, 132, 10), D(80, 174, 10),
            D(120, 174, 10), D(160, 174, 10)],
        Icon::Bell => &[Sr(62, 44, 116, 130, 56), A(120, 96, 62, 270, 450), L(58, 96, 52, 150), L(182, 96, 188, 150), L(52, 150, 34, 174), L(188, 150, 206, 174),
            L(34, 174, 206, 174), L(92, 208, 148, 208)],
        Icon::BellOff => &[A(120, 96, 62, 270, 450), L(58, 96, 52, 150), L(182, 96, 188, 150), L(52, 150, 34, 174), L(188, 150, 206, 174), L(34, 174, 206, 174),
            L(92, 208, 148, 208), L(30, 30, 210, 214)],
        Icon::Sliders => &[L(24, 78, 62, 78), C(86, 78, 24), L(110, 78, 216, 78), L(24, 162, 130, 162), C(154, 162, 24), L(178, 162, 216, 162)],
        Icon::Power => &[Sc(120, 126, 86), A(120, 126, 86, 35, 325), L(120, 24, 120, 116)],
        Icon::Bolt => &[L(140, 22, 52, 130), L(52, 130, 112, 142), L(112, 142, 98, 218), L(98, 218, 190, 104), L(190, 104, 128, 92), L(128, 92, 140, 22)],
        Icon::Battery => &[Sr(64, 46, 112, 172, 14), R(64, 46, 112, 172, 14), L(98, 22, 142, 22), L(128, 94, 100, 136), L(100, 136, 140, 136), L(140, 136, 112, 176)],
        Icon::Keyboard => &[Sr(16, 52, 208, 136, 14), R(16, 52, 208, 136, 14), L(52, 88, 188, 88), L(52, 120, 188, 120), L(90, 152, 150, 152), D(54, 152, 8), D(186, 152, 8)],
        Icon::Volume => &[Sr(30, 88, 60, 64, 4), L(30, 88, 74, 88), L(74, 88, 128, 44), L(128, 44, 128, 196), L(128, 196, 74, 152), L(74, 152, 30, 152), L(30, 152, 30, 88),
            A(128, 120, 44, 40, 140), A(128, 120, 84, 40, 140)],
        Icon::Muted => &[L(30, 88, 74, 88), L(74, 88, 128, 44), L(128, 44, 128, 196), L(128, 196, 74, 152), L(74, 152, 30, 152), L(30, 152, 30, 88), L(164, 96, 212, 144),
            L(212, 96, 164, 144)],
        Icon::Sun => &[Sc(120, 120, 48), C(120, 120, 48), L(120, 18, 120, 42), L(120, 198, 120, 222), L(18, 120, 42, 120), L(198, 120, 222, 120), L(48, 48, 65, 65),
            L(175, 175, 192, 192), L(48, 192, 65, 175), L(175, 65, 192, 48)],
        Icon::Disk => &[Sr(28, 66, 184, 108, 16), R(28, 66, 184, 108, 16), D(172, 120, 12), L(60, 120, 124, 120)],
        Icon::Grid => &[R(34, 34, 72, 72, 12), R(134, 34, 72, 72, 12), R(34, 134, 172, 72, 12)],
        Icon::Layers => &[L(120, 28, 212, 78), L(212, 78, 120, 128), L(120, 128, 28, 78), L(28, 78, 120, 28), L(28, 124, 120, 174), L(120, 174, 212, 124), L(28, 168, 120, 218),
            L(120, 218, 212, 168)],
        Icon::Brush => &[Sr(44, 28, 152, 72, 12), R(44, 28, 152, 72, 12), L(44, 64, 44, 126), L(44, 126, 196, 126), L(196, 126, 196, 64), R(100, 126, 40, 88, 12)],
        Icon::Pictures => &[Sr(50, 34, 164, 136, 14), R(50, 34, 164, 136, 14), L(26, 70, 26, 206), L(26, 206, 176, 206), L(58, 146, 104, 98), L(104, 98, 140, 134), L(140, 134, 166, 110),
            L(166, 110, 206, 150), D(164, 72, 11)],
        Icon::Palette => &[R(36, 28, 68, 184, 12), L(104, 96, 154, 46), L(154, 46, 202, 94), L(202, 94, 104, 192), L(150, 146, 212, 146), L(212, 146, 212, 212), L(212, 212, 70, 212), D(70, 176, 10)],
        Icon::Moon => &[A(112, 126, 90, 98, 352), A(166, 74, 68, 190, 280)],
        Icon::Camera => &[Sr(24, 66, 192, 138, 16), R(24, 66, 192, 138, 16), C(120, 134, 38), L(82, 66, 98, 38), L(98, 38, 142, 38), L(142, 38, 158, 66)],
        Icon::Leaf => &[A(136, 136, 100, 270, 360), L(136, 36, 206, 36), L(206, 36, 206, 104), A(106, 104, 100, 90, 180), L(106, 204, 36, 204), L(36, 204, 36, 136), L(36, 204, 140, 100)],
        Icon::Scales => &[L(120, 30, 120, 206), L(76, 206, 164, 206), L(40, 62, 200, 62), A(46, 122, 34, 90, 270), L(12, 122, 80, 122), L(46, 62, 12, 122), L(46, 62, 80, 122),
            A(194, 122, 34, 90, 270), L(160, 122, 228, 122), L(194, 62, 160, 122), L(194, 62, 228, 122)],
        Icon::Gauge => &[A(120, 140, 94, 250, 470), L(120, 140, 162, 88), D(120, 140, 14), L(46, 196, 194, 196)],
        Icon::Play => &[L(74, 42, 74, 198), L(74, 198, 194, 120), L(194, 120, 74, 42)],
        Icon::Pause => &[L(84, 50, 84, 190), L(156, 50, 156, 190)],
        Icon::Prev => &[L(56, 48, 56, 192), L(184, 48, 84, 120), L(84, 120, 184, 192), L(184, 192, 184, 48)],
        Icon::Next => &[L(184, 48, 184, 192), L(56, 48, 156, 120), L(156, 120, 56, 192), L(56, 192, 56, 48)],
        Icon::Chevron => &[L(90, 56, 154, 120), L(154, 120, 90, 184)],
        Icon::ChevronLeft => &[L(150, 56, 86, 120), L(86, 120, 150, 184)],
        Icon::Plus => &[L(120, 50, 120, 190), L(50, 120, 190, 120)],
        Icon::Minus => &[L(50, 120, 190, 120)],
        Icon::Timer => &[Sc(120, 128, 84), C(120, 128, 84), L(120, 82, 120, 130), L(120, 130, 152, 130), L(40, 52, 66, 30), L(200, 52, 174, 30)],
        Icon::Stopwatch => &[Sc(120, 134, 82), C(120, 134, 82), L(120, 134, 154, 100), L(98, 24, 142, 24), L(120, 24, 120, 50)],
        Icon::Stop => &[Sr(62, 62, 116, 116, 12), R(62, 62, 116, 116, 12)],
        Icon::Tiles => &[R(28, 34, 104, 172, 12), R(152, 34, 60, 74, 12), R(152, 130, 60, 76, 12)],
        Icon::Night => &[Sc(120, 120, 60), A(120, 120, 60, 180, 360), L(120, 24, 120, 216), L(28, 120, 44, 120), L(54, 54, 66, 66), L(54, 186, 66, 174)],
        Icon::Text => &[L(28, 190, 88, 48), L(88, 48, 148, 190), L(48, 142, 128, 142), C(186, 158, 30), L(216, 124, 216, 190)],
        Icon::Folder => &[Sr(24, 62, 192, 138, 14), L(24, 184, 24, 58), L(24, 58, 92, 44), L(92, 44, 118, 72), L(118, 72, 216, 72), L(216, 72, 216, 184), L(216, 184, 200, 200), L(200, 200, 40, 200),
            L(40, 200, 24, 184)],
        Icon::Gear => &[C(120, 120, 34), C(120, 120, 72), L(120, 20, 120, 48), L(120, 192, 120, 220), L(20, 120, 48, 120), L(192, 120, 220, 120), L(49, 49, 69, 69), L(171, 171, 191, 191),
            L(49, 191, 69, 171), L(171, 69, 191, 49)],
        Icon::InBar => &[R(24, 48, 192, 144, 10), L(24, 150, 216, 150)],
        Icon::InDash => &[R(32, 40, 72, 60, 8), R(136, 40, 72, 60, 8), R(32, 132, 176, 68, 8)],
        Icon::OnDesktop => &[Sr(24, 36, 192, 140, 14), R(24, 36, 192, 140, 14), L(84, 208, 156, 208)],
        Icon::Check => &[L(48, 124, 98, 174), L(98, 174, 194, 70)],
        Icon::Reset => &[A(120, 124, 84, 60, 350), L(120, 14, 120, 66), L(120, 40, 92, 14), L(120, 40, 92, 66)],
    }
}

/// A text face.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Face {
    Body,
    Semi,
    /// Monospaced, unless `ui.mono` is 0.
    Mono,
}
fn font(f: Face) -> Font<'static> {
    match f {
        Face::Body => font_data::regular(),
        Face::Semi => font_data::semibold(),
        Face::Mono if font_data::mono_mode() == 0 => font_data::regular(),
        Face::Mono => crate::font_mono::mono(),
    }
}
pub fn width(f: Face, size: i32, s: &str) -> i32 {
    crate::text::width(&font(f), size, s.as_bytes())
}
/// `s`, shortened with an ellipsis to fit `max` px.
pub fn fit(f: Face, size: i32, s: &str, max: i32) -> alloc::string::String {
    let mut b = [0u8; 128];
    let n = crate::text::ellipsize(&mut b, s.as_bytes(), max, &font(f), size);
    core::str::from_utf8(&b[..n]).unwrap_or("").into()
}

/// `c` with alpha `a` (0..=255).
pub fn alpha(c: u32, a: u32) -> u32 {
    (c & 0x00FF_FFFF) | a.min(255) << 24
}

/// One frame's drawing: a framebuffer view in logical px, its clip, and the blurred wallpaper for frosted fills.
pub struct G<'a> {
    pub fb: *mut Fb,
    pub clip: Rect,
    frost: Option<&'a crate::frost::Frost>,
}

impl<'a> G<'a> {
    pub fn new(c: &'a Compositor, fb: *mut Fb, clip: Rect) -> Option<Self> {
        // SAFETY: `fb` is the live view the compositor passed to the caller for this frame.
        unsafe { ffi::canvas(fb) }?;
        Some(Self { fb, clip, frost: c.frost.as_deref() })
    }
    /// The same without a compositor's wallpaper: full-screen pages bring their own blur.
    pub fn with_frost(fb: *mut Fb, clip: Rect, frost: Option<&'a crate::frost::Frost>) -> Option<Self> {
        // SAFETY: the caller passes the live view of the frame it is drawing.
        unsafe { ffi::canvas(fb) }?;
        Some(Self { fb, clip, frost })
    }
    /// The canvas, made anew for every operation so calls that take the raw view can be mixed in.
    pub fn cv(&mut self) -> Canvas<'static> {
        // SAFETY: checked in `new`; the view outlives this frame's drawing and no two canvases are used at once.
        unsafe { ffi::canvas(self.fb) }.expect("checked in new")
    }
    pub fn sees(&self, r: Rect) -> bool {
        r.overlaps(self.clip)
    }
    /// Runs `f` clipped to `r`.
    pub fn within(&mut self, r: Rect, f: impl FnOnce(&mut Self)) {
        let old = self.clip;
        self.clip = old.intersect(r);
        f(self);
        self.clip = old;
    }
    pub fn fill(&mut self, r: Rect, c: u32) {
        self.cv().fill(self.clip, r, c);
    }
    pub fn round(&mut self, r: Rect, rad: i32, c: u32) {
        self.cv().fill_round(self.clip, r, rad, c);
    }
    pub fn border(&mut self, r: Rect, rad: i32, c: u32) {
        self.cv().stroke_round(self.clip, r, rad, 1, c);
    }
    /// A rounded panel. With `glass`, the blurred wallpaper shows through instead of what is really behind it.
    pub fn panel(&mut self, r: Rect, rad: i32, c: u32, glass: bool) {
        match self.frost.filter(|f| glass && c >> 24 < 255 && f.ready()) {
            Some(f) => f.fill(&mut self.cv(), self.clip, r, rad, c),
            None => self.round(r, rad, c),
        }
    }
    pub fn text(&mut self, x: i32, y: i32, s: &str, c: u32, f: Face, size: i32) {
        crate::text::draw(&mut self.cv(), self.clip, x, y, s.as_bytes(), c, &font(f), size);
    }
    /// Text centred on (`cx`, `cy`).
    pub fn text_mid(&mut self, cx: i32, cy: i32, s: &str, c: u32, f: Face, size: i32) {
        self.text(cx - width(f, size, s) / 2, cy - size / 2, s, c, f, size);
    }
    /// Text whose middle is at `cy`.
    pub fn text_v(&mut self, x: i32, cy: i32, s: &str, c: u32, f: Face, size: i32) {
        self.text(x, cy - size / 2, s, c, f, size);
    }

    /// Paints `cov(x, y)` (0..=255, device px centres in 1/16 px) over the logical box `r`.
    fn shade(&mut self, r: Rect, color: u32, cov: impl Fn(i32, i32) -> u32) {
        let mut cv = self.cv();
        let v = cv.drect(r).intersect(cv.clip_dev(self.clip));
        let a0 = color >> 24;
        for y in v.y..v.y + v.h {
            let row = cv.row(y);
            for x in v.x..v.x + v.w {
                let a = cov(x * 16 + 8, y * 16 + 8) * a0 / 255;
                if a != 0 {
                    row[x as usize] = blend(row[x as usize], alpha(color, a));
                }
            }
        }
    }
    /// The coloured tile of an app.
    pub fn app(&mut self, r: Rect, name: &str, rad: i32) {
        crate::taskbar::draw_app_tile(self.fb, self.clip, r, name.as_bytes(), rad);
    }
    /// A picture of exactly `r`'s device size, with rounded corners.
    pub fn image(&mut self, r: Rect, rad: i32, px: &[u32], w: i32, h: i32) {
        let mut cv = self.cv();
        let d = cv.drect(r);
        let v = d.intersect(cv.clip_dev(self.clip));
        let rad = cv.dv(rad);
        for y in v.y..v.y + v.h {
            let row = cv.row(y);
            for x in v.x..v.x + v.w {
                let (sx, sy) = ((x - d.x) * w / d.w.max(1), (y - d.y) * h / d.h.max(1));
                let cov = crate::draw::rr_cov(d, rad, x, y) as u32;
                if cov != 0 {
                    row[x as usize] = blend(row[x as usize], alpha(px[(sy * w + sx) as usize], cov));
                }
            }
        }
    }
    /// An outline icon filling the square box `r`.
    pub fn icon(&mut self, r: Rect, i: Icon, color: u32) {
        self.icon_w(r, i, color, if r.w >= 40 { 14 } else { 17 });
    }
    /// The same with a stroke of `w` grid units.
    pub fn icon_w(&mut self, r: Rect, i: Icon, color: u32, w: i32) {
        if !self.sees(r) {
            return;
        }
        let d = self.cv().drect(r);
        let s = d.w * 16;
        let (ox, oy) = (d.x * 16, d.y * 16);
        let k = |v: i32| v * s / 240;
        let at = |x: i32, y: i32| (ox + k(x), oy + k(y));
        // parts moved to device space once, not per pixel
        let ps: alloc::vec::Vec<P> = parts(i)
            .iter()
            .map(|p| {
                let m = |x, y| at(x, y);
                match *p {
                    L(a, b, c, d) => { let (p, q) = (m(a, b), m(c, d)); L(p.0, p.1, q.0, q.1) }
                    C(x, y, r) => { let p = m(x, y); C(p.0, p.1, k(r)) }
                    A(x, y, r, a, b) => { let p = m(x, y); A(p.0, p.1, k(r), a * 10, b * 10) }
                    R(x, y, w, h, r) => { let p = m(x, y); R(p.0, p.1, k(w), k(h), k(r)) }
                    D(x, y, r) => { let p = m(x, y); D(p.0, p.1, k(r)) }
                    Sc(x, y, r) => { let p = m(x, y); Sc(p.0, p.1, k(r)) }
                    Sr(x, y, w, h, r) => { let p = m(x, y); Sr(p.0, p.1, k(w), k(h), k(r)) }
                }
            })
            .collect();
        let half = (k(w) / 2).max(9); // never thinner than a bit over one device pixel
        let arcs: alloc::vec::Vec<Arc> = ps
            .iter()
            .filter_map(|p| match *p {
                C(x, y, r) => Some(Arc::new((x, y), r, 0, 3600)),
                A(x, y, r, a, b) => Some(Arc::new((x, y), r, a, b)),
                _ => None,
            })
            .collect();
        let reach = half + 8;
        self.shade(r, color, |x, y| {
            let (mut line, mut soft) = (0, 0);
            for a in &arcs {
                line = line.max(a.cov((x, y), half));
            }
            for p in &ps {
                if line == 255 {
                    break;
                }
                match *p {
                    L(a, b, c, d) => {
                        if x > a.min(c) - reach && x < a.max(c) + reach && y > b.min(d) - reach && y < b.max(d) + reach {
                            line = line.max(band(seg2((x, y), (a, b), (c, d)), 0, half));
                        }
                    }
                    R(a, b, w, h, r) => line = line.max(cover(dist_rr((x, y), a, b, w, h, r).abs() - half)),
                    D(cx, cy, r) => line = line.max(band(sq(x - cx) + sq(y - cy), 0, r)),
                    Sc(cx, cy, r) => soft = soft.max(band(sq(x - cx) + sq(y - cy), 0, r)),
                    Sr(a, b, w, h, r) => soft = soft.max(cover(dist_rr((x, y), a, b, w, h, r))),
                    C(..) | A(..) => {}
                }
            }
            line.max(soft * 52 / 255)
        });
    }
    /// A progress ring in the box `r`: the track, then `pct10` (0..=1000) of it clockwise from the top.
    pub fn ring(&mut self, r: Rect, thick: i32, pct10: i32, on: u32, track: u32) {
        if !self.sees(r) {
            return;
        }
        let d = self.cv().drect(r);
        let c = (d.x * 16 + d.w * 8, d.y * 16 + d.h * 8);
        let th = (thick * self.cv().sc() * 16 / 100).max(16);
        let rad = d.w.min(d.h) * 8 - th / 2 - 8;
        let whole = Arc::new(c, rad, 0, 3600);
        self.shade_ring(r, track, &whole, th / 2);
        let a = pct10.clamp(0, 1000) * 36 / 10;
        if a > 0 {
            let part = Arc::new(c, rad, 0, a);
            self.shade_ring(r, on, &part, th / 2);
        }
    }
    /// Like `shade`, but only visits the annulus where an arc can have non-zero coverage.
    fn shade_ring(&mut self, r: Rect, color: u32, arc: &Arc, half: i32) {
        let mut cv = self.cv();
        let v = cv.drect(r).intersect(cv.clip_dev(self.clip));
        let a0 = color >> 24;
        let (cx, cy) = arc.c;
        let (rad, lo) = (arc.r, arc.r - half);
        let hi = rad + half + 8;
        let hi2 = sq(hi);
        let safe_lo = if lo > 8 { lo - 8 } else { 0 };
        let lo2 = sq(safe_lo);
        for y in v.y..v.y + v.h {
            let y16 = y * 16 + 8;
            let dy = y16 - cy;
            let dy2 = sq(dy);
            if dy2 >= hi2 {
                continue;
            }
            let dx = isqrt64(hi2 - dy2) as i32;
            let x0 = ((cx - dx - 8).div_euclid(16) as i32).max(v.x);
            let x1 = ((cx + dx - 8).div_euclid(16) as i32 + 1).min(v.x + v.w);
            if x1 <= x0 {
                continue;
            }
            let inner = if safe_lo > 0 && dy2 < lo2 { isqrt64(lo2 - dy2) as i32 } else { -1 };
            let (ix0, ix1) = if inner >= 0 {
                (((cx - inner - 8).div_euclid(16) as i32), ((cx + inner - 8).div_euclid(16) as i32 + 1))
            } else {
                (1, 0)
            };
            let row = cv.row(y);
            let mut x = x0;
            while x < x1 {
                if x >= ix0 && x < ix1 {
                    x = ix1;
                    continue;
                }
                let a = arc.cov((x * 16 + 8, y16), half) * a0 / 255;
                if a != 0 {
                    row[x as usize] = blend(row[x as usize], alpha(color, a));
                }
                x += 1;
            }
        }
    }
    /// A slider: the filled part, a round knob with a gap on both sides, and the rest.
    pub fn slider(&mut self, r: Rect, pct: i32, on: u32, off: u32) {
        let (k, th) = (r.h.min(16), 5);
        let kx = r.x + (r.w - k) * pct.clamp(0, 100) / 100;
        let cy = r.y + r.h / 2;
        let l = kx - 5 - r.x;
        if l > 2 {
            self.round(Rect::new(r.x, cy - th / 2, l, th), th / 2, on);
        }
        let x = kx + k + 5;
        if r.x + r.w - x > 2 {
            self.round(Rect::new(x, cy - th / 2, r.x + r.w - x, th), th / 2, off);
        }
        self.round(Rect::new(kx, cy - k / 2, k, k), k / 2, on);
    }
    /// A pill switch.
    pub fn switch(&mut self, r: Rect, value: bool, th: &crate::draw::Theme) {
        self.round(r, r.h / 2, if value { th.accent } else { th.border });
        let k = r.h - 6;
        let x = if value { r.x + r.w - k - 3 } else { r.x + 3 };
        self.round(Rect::new(x, r.y + 3, k, k), k / 2, if value { th.accent_text } else { th.text });
    }
}

/// Coverage of a pixel whose centre is `d` (1/16 px) outside an edge.
#[inline(always)]
fn cover(d: i32) -> u32 {
    (8 - d).clamp(0, 16) as u32 * 255 / 16
}

/// Radius of tiles and big panels, and of the small chips inside them, from the user's corner radius.
pub fn tile_rad(c: &Compositor) -> i32 {
    let r = if c.style.radius < 0 { 8 } else { c.style.radius };
    (r * 2).min(32)
}
pub fn chip_rad(c: &Compositor) -> i32 {
    let r = if c.style.radius < 0 { 8 } else { c.style.radius };
    (r * 2 / 3).min(14)
}
/// The fill of chips and rows, and the same under the pointer.
pub fn chip(c: &Compositor, hot: bool) -> u32 {
    if hot { mix(c.theme.surface_hi, c.theme.text, 28) } else { c.theme.surface_hi }
}

pub fn contains(r: Rect, x: i32, y: i32) -> bool {
    x >= r.x && y >= r.y && x < r.x + r.w && y < r.y + r.h
}
/// `r` pulled in by `d` on every side.
pub fn inset(r: Rect, d: i32) -> Rect {
    Rect::new(r.x + d, r.y + d, r.w - 2 * d, r.h - 2 * d)
}
/// The centred square of side `s` in `r`.
pub fn mid(r: Rect, s: i32) -> Rect {
    Rect::new(r.x + (r.w - s) / 2, r.y + (r.h - s) / 2, s, s)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn angles_and_roots() {
        assert_eq!((sin10(0), sin10(900), sin10(1800), sin10(2700)), (0, 16384, 0, -16384));
        assert!((sin10(300) - 8192).abs() <= 1);
        assert_eq!(polar(900, 100), (100, 0));
        assert_eq!(polar(1800, 100), (0, 100));
        for v in [0i64, 1, 2, 15, 16, 17, 1 << 20, (1 << 40) + 5] {
            let r = isqrt64(v) as i64;
            assert!(r * r <= v && (r + 1) * (r + 1) > v, "{v}");
        }
    }

    #[test]
    fn a_quarter_ring_paints_only_the_first_quarter() {
        let on = |x: i32, y: i32, a: i32| Arc::new((0, 0), 1000, 0, a).cov((x, y), 40) == 255;
        assert!(on(700, -700, 900), "on the arc at 45 degrees");
        assert!(!on(-700, -700, 900), "the opposite quarter is empty");
        assert!(on(-1000, 0, 3000), "past half a turn");
        assert!(!on(-500, -866, 2900) && on(-500, -866, 3600));
        assert_eq!((band(sq(1040 + 8), 1000, 40), band(sq(1000), 1000, 40), band(0, 0, 40)), (0, 255, 255));
    }

    #[test]
    fn every_icon_stays_on_its_grid() {
        for i in [Icon::Dash, Icon::Bell, Icon::Network, Icon::Volume, Icon::Scales, Icon::Gauge, Icon::Reset, Icon::Moon, Icon::Leaf] {
            for p in parts(i) {
                let ok = |v: i32| (0..=240).contains(&v);
                if let L(a, b, c, d) = *p {
                    assert!(ok(a) && ok(b) && ok(c) && ok(d), "{i:?}");
                }
            }
        }
    }
}
