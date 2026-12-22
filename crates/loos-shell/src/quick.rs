//! Quick settings of the chip bar: clock with timer and stopwatch, world clocks, energy, volume and brightness,
//! switches, and a bottom row with Do not disturb, less motion and the interface size.
use crate::applets::{self, Ap};
use crate::bar::{self, Cmd, Slide, Ui};
use crate::compositor::Compositor;
use crate::draw::{mix, Rect};
use crate::ffi::Fb;
use crate::gfx::{chip, contains, inset, mid, tile_rad, width, Face, Icon, G};
use crate::taskbar::{self, ShellTaskbar};
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

const W: i32 = 392;
const PAD: i32 = 16;
const GAP: i32 = 8;

/// Timer and stopwatch. Times are the compositor's milliseconds.
pub struct Quick {
    pub minutes: i32,
    /// Running: when it rings. Paused: what is left.
    timer_end: Option<u32>,
    timer_left: Option<u32>,
    sw_from: Option<u32>,
    sw_ms: u32,
    shown: u32,
}
impl Default for Quick {
    fn default() -> Self {
        Self { minutes: 15, timer_end: None, timer_left: None, sw_from: None, sw_ms: 0, shown: 0 }
    }
}
impl Quick {
    /// Milliseconds left on the timer; `None` when it is neither running nor paused.
    pub fn left(&self, now: u32) -> Option<u32> {
        self.timer_end.map(|e| (e.wrapping_sub(now) as i32).max(0) as u32).or(self.timer_left)
    }
    pub fn stopwatch(&self, now: u32) -> u32 {
        self.sw_ms + self.sw_from.map_or(0, |f| now.wrapping_sub(f))
    }
    fn toggle_timer(&mut self, now: u32) {
        match self.timer_end.take() {
            Some(e) => self.timer_left = Some((e.wrapping_sub(now) as i32).max(0) as u32),
            None => self.timer_end = Some(now.wrapping_add(self.timer_left.take().unwrap_or(self.minutes as u32 * 60_000))),
        }
    }
    fn toggle_stopwatch(&mut self, now: u32) {
        match self.sw_from.take() {
            Some(f) => self.sw_ms += now.wrapping_sub(f),
            None => self.sw_from = Some(now),
        }
    }
}

/// One control of the panel.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Q {
    Title,
    Settings,
    Ring,
    Timer,
    TimerLess,
    TimerMore,
    TimerGo,
    Watch,
    WatchReset,
    WatchGo,
    World(usize),
    Energy,
    Power,
    Mute,
    Vol,
    Sun,
    Bri,
    Toggle(usize),
    /// The arrow in a toggle: its page in Settings.
    More(usize),
    Dnd,
    Motion,
    Scale(i32),
}

/// The switches: name, icon, and where the arrow leads (empty: none).
const TOGGLES: [(&str, Icon, &str); 6] = [
    ("Network", Icon::Network, "settings:firewall"),
    ("Dark mode", Icon::Moon, "settings:looks"),
    ("Night light", Icon::Night, "settings:behavior"),
    ("Tiling", Icon::Tiles, "settings:behavior"),
    ("Keyboard", Icon::Keyboard, ""),
    ("Screenshot", Icon::Camera, ""),
];
const SCALES: [i32; 3] = [100, 125, 150];

fn on(t: &ShellTaskbar, c: &Compositor, u: &Ui, i: usize) -> bool {
    match i {
        0 => !t.net_hard_off,
        1 => !crate::theme::is_light(c.theme.surface),
        2 => u.st.night > 0,
        3 => u.st.tiling,
        _ => false,
    }
}

/// Every control with its place inside the panel, and the panel's height. Blocks that do not fit are left out.
pub fn layout(t: &ShellTaskbar, room: i32) -> (Vec<(Q, Rect)>, i32) {
    let Some(u) = t.ui.as_deref() else { return (Vec::new(), 0) };
    let mut v = Vec::new();
    let inner = W - 2 * PAD;
    let half = (inner - GAP) / 2;
    let world = u.world.len().min(2);
    // title, energy, volume, brightness, toggles, bottom row
    let base = 14 + 30 + (44 + GAP) * 3 + (48 + GAP) * 3 + 44 + PAD;
    let clock = room >= base + 112;
    let cities = world > 0 && room >= base + 112 + 86;
    v.push((Q::Title, Rect::new(PAD, 14, inner - 40, 24)));
    v.push((Q::Settings, Rect::new(W - PAD - 30, 11, 30, 30)));
    let mut y = 48;
    if clock {
        v.push((Q::Ring, Rect::new(PAD, y, 104, 104)));
        let x = PAD + 104 + GAP;
        let w = W - PAD - x;
        for (k, row) in [Q::Timer, Q::Watch].into_iter().enumerate() {
            let r = Rect::new(x, y + k as i32 * 56, w, 48);
            v.push((row, r));
            let b = |i: i32| Rect::new(r.x + r.w - 40 * i - 2, r.y + 6, 36, 36);
            if k == 0 {
                v.push((Q::TimerLess, Rect::new(r.x + 38, r.y + 6, 30, 36)));
                v.push((Q::TimerMore, Rect::new(r.x + r.w - 78, r.y + 6, 30, 36)));
                v.push((Q::TimerGo, b(1)));
            } else {
                v.push((Q::WatchReset, Rect::new(r.x + r.w - 78, r.y + 6, 30, 36)));
                v.push((Q::WatchGo, b(1)));
            }
        }
        y += 112;
    }
    if cities {
        let w = if world == 2 { half } else { inner };
        for i in 0..world {
            v.push((Q::World(i), Rect::new(PAD + i as i32 * (half + GAP), y, w, 78)));
        }
        y += 86;
    }
    v.push((Q::Energy, Rect::new(PAD, y, inner - 44 - GAP, 44)));
    v.push((Q::Power, Rect::new(W - PAD - 44, y, 44, 44)));
    y += 44 + GAP;
    for (icon, bar) in [(Q::Mute, Q::Vol), (Q::Sun, Q::Bri)] {
        v.push((icon, Rect::new(PAD, y, 44, 44)));
        v.push((bar, Rect::new(PAD + 44 + 14, y + 13, inner - 44 - 14 - 52, 18)));
        y += 44 + GAP;
    }
    for i in 0..TOGGLES.len() {
        let r = Rect::new(PAD + (i as i32 % 2) * (half + GAP), y + (i as i32 / 2) * (48 + GAP), half, 48);
        v.push((Q::Toggle(i), r));
        if !TOGGLES[i].2.is_empty() {
            v.push((Q::More(i), Rect::new(r.x + r.w - 36, r.y, 36, r.h)));
        }
    }
    y += 3 * (48 + GAP);
    v.push((Q::Dnd, Rect::new(PAD, y, 44, 44)));
    v.push((Q::Motion, Rect::new(PAD + 44 + GAP, y, 44, 44)));
    let x = PAD + 2 * (44 + GAP);
    let w = (W - PAD - x) / 3;
    for (k, s) in SCALES.into_iter().enumerate() {
        v.push((Q::Scale(s), Rect::new(x + k as i32 * w, y, w, 44)));
    }
    (v, y + 44 + PAD)
}

/// Size of the panel for this screen.
pub fn size(t: &ShellTaskbar, c: &Compositor) -> (i32, i32) {
    (W, layout(t, taskbar::free(c).h - 24).1)
}

fn at(t: &ShellTaskbar, c: &Compositor) -> (Vec<(Q, Rect)>, Rect) {
    let p = taskbar::flyout_rect(t, c);
    let mut v = layout(t, taskbar::free(c).h - 24).0;
    for (_, r) in v.iter_mut() {
        r.x += p.x;
        r.y += p.y;
    }
    (v, p)
}

pub fn mouse(t: &mut ShellTaskbar, c: &mut Compositor, x: i32, y: i32, button: i32, down: bool) {
    let (v, panel) = at(t, c);
    // the last match wins: buttons lie on their rows
    let over = |r: Rect, q: Q| contains(if matches!(q, Q::Vol | Q::Bri) { Rect::new(r.x - 6, r.y - 12, r.w + 12, r.h + 24) } else { r }, x, y);
    let found = v.iter().rev().find(|(q, r)| over(*r, *q)).copied();
    let (muted, now) = (t.muted, c.now_ms);
    let dark = !crate::theme::is_light(c.theme.surface);
    let Some(u) = t.ui.as_deref_mut() else { return };
    let quiet = |q: Q| matches!(q, Q::Title | Q::Ring | Q::Timer | Q::Watch | Q::World(_) | Q::Energy | Q::Vol | Q::Bri);
    bar::set_hot(u, c, found.filter(|(q, _)| !quiet(*q)).map_or(Rect::new(0, 0, 0, 0), |f| f.1));
    if !down || button != 1 {
        return;
    }
    let Some((q, r)) = found else { return };
    match q {
        Q::Settings => u.push(Cmd::Launch("settings".into())),
        Q::TimerLess | Q::TimerMore => {
            u.quick.minutes = (u.quick.minutes + if q == Q::TimerLess { -5 } else { 5 }).clamp(5, 180);
            u.quick.timer_end = None;
            u.quick.timer_left = None;
        }
        Q::TimerGo => u.quick.toggle_timer(now),
        Q::WatchGo => u.quick.toggle_stopwatch(now),
        Q::WatchReset => {
            u.quick.sw_ms = 0;
            u.quick.sw_from = u.quick.sw_from.map(|_| now);
        }
        Q::Power => u.push(Cmd::Power),
        Q::Mute => u.push(Cmd::Mute(!muted)),
        Q::Vol => bar::start_slide(u, Slide::Applet(Ap::Volume), Rect::new(r.x, r.y, r.w, r.h), x),
        Q::Bri => bar::start_slide(u, Slide::Applet(Ap::Brightness), Rect::new(r.x, r.y, r.w, r.h), x),
        Q::More(i) => u.push(Cmd::Launch(TOGGLES[i].2.into())),
        Q::Toggle(i) => {
            let cmd = match i {
                0 => Cmd::Launch("act:network".into()),
                1 => {
                    let base = crate::config::get(u.be(), "ui.base");
                    let base = crate::theme::BASE_NAMES.iter().position(|n| &n[..n.len() - 1] == base.as_bytes()).unwrap_or(0) as i32;
                    Cmd::Scheme(crate::theme::counterpart(base, dark))
                }
                2 => Cmd::Launch("act:night".into()),
                3 => Cmd::Launch("act:tiling".into()),
                4 => Cmd::Keys,
                _ => Cmd::Screenshot,
            };
            u.push(cmd);
        }
        Q::Dnd => u.push(Cmd::Dnd),
        Q::Motion => u.push(Cmd::Launch("act:motion".into())),
        Q::Scale(s) => u.push(Cmd::Set("ui.scale", format!("{s}"))),
        _ => {}
    }
    c.damage_logical(panel);
}

/// Rings a finished timer, and keeps running times moving while the panel shows them.
pub fn tick(t: &mut ShellTaskbar, c: &mut Compositor) {
    let now = c.now_ms;
    let open = t.flyout == 1;
    let Some(u) = t.ui.as_deref_mut() else { return };
    let q = &mut u.quick;
    if q.timer_end.is_some() && q.left(now) == Some(0) {
        q.timer_end = None;
        let m = q.minutes;
        u.push(Cmd::Tell("Timer", format!("{m} minutes are up.")));
        if open {
            c.damage_logical(taskbar::flyout_rect(t, c));
        }
        return;
    }
    // twenty frames a second are plenty for hundredths
    if !open || (q.timer_end.is_none() && q.sw_from.is_none()) || now.wrapping_sub(q.shown) < 50 {
        return;
    }
    q.shown = now;
    let running = (q.timer_end.is_some(), q.sw_from.is_some());
    for (what, r) in at(t, c).0 {
        if (what == Q::Timer && running.0) || (what == Q::Watch && running.1) {
            c.damage_logical(r);
        }
    }
}

pub fn draw(t: &ShellTaskbar, c: &Compositor, fb: *mut Fb, clip: Rect) {
    let p = taskbar::flyout_rect(t, c);
    if t.flyout != 1 || !crate::menu::grown(p).overlaps(clip) {
        return;
    }
    let (Some(u), Some(mut g)) = (t.ui.as_deref(), G::new(c, fb, clip)) else { return };
    let g = &mut g;
    let th = &c.theme;
    let rad = tile_rad(c).min(24);
    let crad = (rad * 2 / 3).min(16);
    g.cv().shadow(clip, p, rad, 24, 6, 0x6000_0000);
    g.round(p, rad, c.flyout_color());
    g.border(p, rad, th.border);
    let now = c.now_ms;
    for (q, r) in at(t, c).0 {
        if !g.sees(r) {
            continue;
        }
        let hot = u.hot == r;
        let (cy, ink) = (r.y + r.h / 2, th.text);
        let button = |g: &mut G, icon: Icon, active: bool| {
            g.round(r, crad.min(r.h / 2), if active { th.accent } else { chip(c, hot) });
            g.icon(mid(r, (r.h * 45 / 100).max(16)), icon, if active { th.accent_text } else { ink });
        };
        let small = |g: &mut G, icon: Icon, col: u32| {
            if hot {
                g.round(r, 8.min(crad), mix(th.surface_hi, ink, 40));
            }
            g.icon(mid(r, 15), icon, col);
        };
        match q {
            Q::Title => g.text_v(r.x + 4, cy, &format!("{} {}, {}", applets::month(t), t.day, applets::weekday(t)), ink, Face::Mono, 15),
            Q::Settings => {
                if hot {
                    g.round(r, crad.min(15), th.surface_hi);
                }
                g.icon(mid(r, 18), Icon::Gear, th.text_dim);
            }
            Q::Ring => applets::tile(g, c, t, Ap::Clock, r, false, false),
            Q::Timer | Q::Watch => {
                g.round(r, crad, th.surface_hi);
                g.icon(Rect::new(r.x + 12, cy - 10, 20, 20), if q == Q::Timer { Icon::Timer } else { Icon::Stopwatch }, th.accent);
                if q == Q::Timer {
                    let s = match u.quick.left(now) {
                        Some(ms) => applets::hms((ms + 999) / 1000),
                        None => format!("{}m", u.quick.minutes),
                    };
                    let (a, b) = (r.x + 68, r.x + r.w - 78);
                    g.text_mid((a + b) / 2, cy, &s, ink, Face::Mono, 15);
                } else {
                    let ms = u.quick.stopwatch(now);
                    g.text_v(r.x + 44, cy, &format!("{}.{:02}", applets::hms(ms / 1000), ms / 10 % 100), ink, Face::Mono, 15);
                }
            }
            Q::TimerLess => small(g, Icon::Minus, ink),
            Q::TimerMore => small(g, Icon::Plus, ink),
            Q::WatchReset => small(g, Icon::Reset, th.text_dim),
            Q::TimerGo => small(g, if u.quick.timer_end.is_some() { Icon::Pause } else { Icon::Play }, th.accent),
            Q::WatchGo => small(g, if u.quick.sw_from.is_some() { Icon::Pause } else { Icon::Play }, th.accent),
            Q::World(i) => {
                let (name, off) = &u.world[i];
                let m = (t.hour * 60 + t.minute - u.zone + off).rem_euclid(1440);
                g.round(r, crad, th.surface_hi);
                let cx = r.x + r.w / 2;
                g.text_mid(cx, r.y + 22, &crate::gfx::fit(Face::Body, 13, name, r.w - 20), ink, Face::Body, 13);
                g.text_mid(cx, r.y + 52, &format!("{:02}:{:02}", m / 60, m % 60), ink, Face::Mono, 20);
            }
            Q::Energy => {
                g.round(r, crad, th.surface_hi);
                let line = if !t.battery {
                    String::from("On mains power")
                } else if t.bat_charging {
                    format!("{}%, charging", t.bat_pct)
                } else if t.bat_min >= 0 {
                    format!("{}%, {} h {:02} min left", t.bat_pct, t.bat_min / 60, t.bat_min % 60)
                } else {
                    format!("{}%", t.bat_pct)
                };
                g.icon(Rect::new(r.x + 13, cy - 10, 20, 20), if t.battery && !t.bat_charging { Icon::Battery } else { Icon::Bolt }, th.accent);
                g.text_v(r.x + 44, cy, &line, ink, Face::Body, 14);
            }
            Q::Power => button(g, Icon::Power, false),
            Q::Mute => button(g, if t.muted { Icon::Muted } else { Icon::Volume }, false),
            Q::Sun => g.icon(mid(r, 20), Icon::Sun, ink),
            Q::Vol | Q::Bri => {
                let v = if q == Q::Vol { t.volume } else { t.brightness };
                let dim = q == Q::Vol && (t.muted || !t.audio);
                g.slider(r, v, if dim { th.text_dim } else { th.accent }, th.surface_hi);
                let s = format!("{v}");
                g.text_v(p.x + W - PAD - 6 - width(Face::Mono, 14, &s), cy, &s, if dim { th.text_dim } else { ink }, Face::Mono, 14);
                if q == Q::Vol && !t.audio {
                    g.text(r.x, r.y + 20, "No audio device: kept for when there is one", th.text_dim, Face::Body, 10);
                }
            }
            Q::Toggle(i) => {
                let act = on(t, c, u, i);
                let bg = if act { if hot { mix(th.accent, ink, 40) } else { th.accent } } else { chip(c, hot) };
                g.round(r, crad, bg);
                let col = if act { th.accent_text } else { ink };
                let icon = if i == 0 && !act { Icon::NetworkOff } else { TOGGLES[i].1 };
                g.icon(Rect::new(r.x + 13, cy - 10, 20, 20), icon, col);
                g.text_v(r.x + 43, cy, TOGGLES[i].0, col, Face::Body, 14);
            }
            Q::More(i) => {
                let col = if on(t, c, u, i) { th.accent_text } else { th.text_dim };
                if hot {
                    g.round(inset(r, 6), 8, crate::gfx::alpha(col, 40));
                }
                g.icon(mid(r, 14), Icon::Chevron, col);
            }
            Q::Dnd => button(g, if u.st.dnd { Icon::BellOff } else { Icon::Bell }, u.st.dnd),
            Q::Motion => button(g, Icon::Leaf, c.reduce_motion),
            Q::Scale(s) => {
                // one inset holds the three sizes; the first draws it
                if s == SCALES[0] {
                    let w = r.w * 3;
                    let track = Rect::new(r.x, r.y, w, r.h);
                    g.within(track, |g| g.round(track, crad, th.surface_hi));
                }
                let sel = c.scale_pct as i32 == s;
                if sel || hot {
                    g.round(inset(r, 4), (crad - 3).max(0), if sel { th.accent } else { mix(th.surface_hi, ink, 30) });
                }
                g.text_mid(r.x + r.w / 2, cy, &format!("{s}%"), if sel { th.accent_text } else { ink }, Face::Mono, 13);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_timer_pauses_and_the_stopwatch_adds_up() {
        let mut q = Quick::default();
        assert_eq!(q.left(0), None);
        q.toggle_timer(1000);
        assert_eq!(q.left(61_000), Some(14 * 60_000));
        q.toggle_timer(61_000);
        assert_eq!(q.left(999_000), Some(14 * 60_000), "paused");
        q.toggle_timer(u32::MAX - 10);
        assert_eq!(q.left(989), Some(14 * 60_000 - 1000), "across the clock's wrap");
        q.toggle_stopwatch(100);
        q.toggle_stopwatch(600);
        q.toggle_stopwatch(1000);
        assert_eq!(q.stopwatch(1250), 750);
    }
}
