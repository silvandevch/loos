//! Applets: the things that can sit in the bar as a chip, and in the dash or on the desktop as a tile. This module
//! holds the table of them, their tiles (drawing and clicks) and the widgets on the desktop. The bar is [`crate::bar`].
use crate::backend::{MediaState, MEDIA_NEXT, MEDIA_PLAY_PAUSE, MEDIA_PREV};
use crate::bar::{Cmd, Ui};
use crate::compositor::Compositor;
use crate::draw::{mix, Rect};
use crate::gfx::{alpha, contains, fit, inset, isqrt64, mid, tile_rad, width, Face, Icon, G};
use crate::taskbar::ShellTaskbar;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Ap {
    Dash,
    Search,
    Apps,
    Workspaces,
    Focused,
    Sep,
    System,
    Clock,
    Date,
    Battery,
    Media,
    Calculator,
    Bell,
    Network,
    Volume,
    Brightness,
    Night,
    Settings,
    Session,
    Keyboard,
}

pub struct Applet {
    pub ap: Ap,
    /// Name in the config keys.
    pub id: &'static str,
    pub name: &'static str,
    pub icon: Icon,
    /// Where its chip goes when added to the bar: 0 left, 1 center, 2 right. `None`: no chip.
    pub zone: Option<usize>,
    /// Tile width in columns; 0: no tile.
    pub units: i32,
}
const fn a(ap: Ap, id: &'static str, name: &'static str, icon: Icon, zone: Option<usize>, units: i32) -> Applet {
    Applet { ap, id, name, icon, zone, units }
}
pub const ALL: &[Applet] = &[
    a(Ap::Dash, "dash", "Dash", Icon::Dash, Some(0), 0),
    a(Ap::Search, "search", "Search", Icon::Search, Some(1), 0),
    a(Ap::Apps, "apps", "Dock", Icon::Dock, Some(1), 0),
    a(Ap::Workspaces, "workspaces", "Workspaces", Icon::Workspaces, Some(0), 0),
    a(Ap::Focused, "focused", "Focused", Icon::Focused, Some(0), 0),
    a(Ap::System, "system", "Processes", Icon::Processes, Some(0), 1),
    a(Ap::Clock, "clock", "Clock", Icon::Clock, Some(2), 1),
    a(Ap::Date, "date", "Calendar", Icon::Calendar, Some(2), 1),
    a(Ap::Media, "media", "Media", Icon::Media, Some(0), 2),
    a(Ap::Calculator, "calculator", "Calculator", Icon::Calculator, Some(1), 1),
    a(Ap::Bell, "bell", "Notifications", Icon::Bell, Some(2), 1),
    a(Ap::Network, "network", "Network", Icon::Network, Some(2), 1),
    a(Ap::Volume, "volume", "Volume", Icon::Volume, Some(2), 2),
    a(Ap::Brightness, "brightness", "Brightness", Icon::Sun, Some(2), 2),
    a(Ap::Battery, "battery", "Energy", Icon::Battery, Some(2), 1),
    a(Ap::Night, "night", "Night light", Icon::Night, Some(2), 1),
    a(Ap::Keyboard, "keyboard", "Keyboard", Icon::Keyboard, Some(2), 1),
    a(Ap::Settings, "settings", "Settings", Icon::Gear, Some(2), 1),
    a(Ap::Session, "session", "Session", Icon::Power, Some(2), 1),
    a(Ap::Sep, "sep", "Separator", Icon::Minus, Some(1), 0),
];
pub fn info(ap: Ap) -> &'static Applet {
    ALL.iter().find(|x| x.ap == ap).expect("every applet is in ALL")
}
pub fn by_id(id: &str) -> Option<Ap> {
    ALL.iter().find(|x| x.id == id.trim()).map(|x| x.ap)
}

/// An entry of `ui.dash.tiles`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Tile {
    Applet(Ap),
    /// The next `n` apps (0: all that are left).
    Apps(i32),
}
pub fn parse_tiles(s: &str) -> Vec<Tile> {
    s.split(',')
        .filter_map(|t| match t.trim() {
            "apps" => Some(Tile::Apps(0)),
            t => match t.strip_prefix("apps:") {
                Some(n) => n.parse().ok().filter(|&n| n > 0).map(Tile::Apps),
                None => by_id(t).filter(|&ap| info(ap).units > 0).map(Tile::Applet),
            },
        })
        .collect()
}
pub fn tiles_text(v: &[Tile]) -> String {
    let one = |t: &Tile| match *t {
        Tile::Applet(ap) => String::from(info(ap).id),
        Tile::Apps(0) => "apps".into(),
        Tile::Apps(n) => format!("apps:{n}"),
    };
    v.iter().map(one).collect::<Vec<_>>().join(",")
}

/// A tile on the desktop; the position is in px from the left and top edge, below 0 from the right and bottom (-1: at the edge).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Widget {
    pub ap: Ap,
    pub x: i32,
    pub y: i32,
}
pub fn parse_widgets(s: &str) -> Vec<Widget> {
    s.split(',')
        .filter_map(|t| {
            let mut p = t.split(':');
            let ap = by_id(p.next()?).filter(|&ap| info(ap).units > 0)?;
            let mut n = || p.next()?.trim().parse::<i32>().ok().map(|v| v.clamp(-9999, 9999));
            Some(Widget { ap, x: n()?, y: n()? })
        })
        .collect()
}
pub fn widgets_text(v: &[Widget]) -> String {
    v.iter().map(|w| format!("{}:{}:{}", info(w.ap).id, w.x, w.y)).collect::<Vec<_>>().join(",")
}

const WIDGET: i32 = 176;
const WIDGET_GAP: i32 = 14;
/// Free space between the widgets and the edges of the desktop.
const WIDGET_EDGE: i32 = 20;
pub fn widget_rect(c: &Compositor, w: &Widget) -> Rect {
    let f = inset(crate::taskbar::free(c), WIDGET_EDGE);
    let units = info(w.ap).units;
    let (tw, th) = (units * WIDGET + (units - 1) * WIDGET_GAP, WIDGET);
    let at = |v: i32, start: i32, len: i32, size: i32| {
        let p = if v < 0 { len - size + v + 1 } else { v };
        start + p.min(len - size).max(0)
    };
    Rect::new(at(w.x, f.x, f.w, tw), at(w.y, f.y, f.h, th), tw, th)
}
/// The widget under a point, topmost first.
pub fn widget_at(u: &Ui, c: &Compositor, x: i32, y: i32) -> Option<usize> {
    (0..u.widgets.len()).rev().find(|&i| contains(widget_rect(c, &u.widgets[i]), x, y))
}
/// Moves widget `i` so its corner is at (x, y), snapped to line up with its neighbours.
pub fn widget_move(u: &mut Ui, c: &Compositor, i: usize, x: i32, y: i32) {
    let f = crate::taskbar::free(c);
    let r = widget_rect(c, &u.widgets[i]);
    let (mut x, mut y) = (x, y);
    for (_, o) in u.widgets.iter().enumerate().filter(|&(k, _)| k != i) {
        let o = widget_rect(c, o);
        for t in [o.x, o.x + o.w + WIDGET_GAP, o.x - r.w - WIDGET_GAP, o.x + o.w - r.w] {
            if (x - t).abs() < 9 {
                x = t;
            }
        }
        for t in [o.y, o.y + o.h + WIDGET_GAP, o.y - r.h - WIDGET_GAP] {
            if (y - t).abs() < 9 {
                y = t;
            }
        }
    }
    // measured from the nearer edge, so it stays in its corner on any screen
    let f = inset(f, WIDGET_EDGE);
    let part = |v: i32, len: i32, size: i32| {
        let v = v.clamp(0, (len - size).max(0));
        if v * 2 + size > len { v + size - len - 1 } else { v }
    };
    u.widgets[i].x = part(x - f.x, f.w, r.w);
    u.widgets[i].y = part(y - f.y, f.h, r.h);
}
pub fn draw_widgets(g: &mut G, c: &Compositor, t: &ShellTaskbar) {
    let Some(u) = t.ui.as_deref() else { return };
    for w in &u.widgets {
        let r = widget_rect(c, w);
        if g.sees(r) {
            tile(g, c, t, w.ap, r, u.hot == r, true);
        }
    }
}

pub const MONTHS: [&str; 12] = ["January", "February", "March", "April", "May", "June", "July", "August", "September", "October", "November", "December"];
pub const DAYS: [&str; 7] = ["Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday", "Sunday"];
pub fn weekday(t: &ShellTaskbar) -> &'static str {
    DAYS[crate::taskbar::weekday(t.year, t.month.max(1), t.day.max(1)) as usize % 7]
}
pub fn month(t: &ShellTaskbar) -> &'static str {
    MONTHS[(t.month - 1).clamp(0, 11) as usize]
}
pub fn str0(b: &[u8]) -> &str {
    core::str::from_utf8(&b[..b.iter().position(|&x| x == 0).unwrap_or(b.len())]).unwrap_or("")
}

/// "Playing title", artist and player of the current session.
pub fn media_text(m: &MediaState) -> (&str, &str, &str) {
    let title = str0(&m.title);
    (if title.is_empty() { "Unknown title" } else { title }, str0(&m.artist), str0(&m.app))
}

/// The controls inside a tile: previous / play / next of Media, the slider and mute of Volume and Brightness.
fn media_btn(r: Rect, i: i32) -> Rect {
    let s = r.h * 22 / 100;
    let y = r.y + r.h - s - r.h * 9 / 100;
    match i {
        0 => Rect::new(r.x + r.h * 9 / 100, y, s, s),
        1 => Rect::new(r.x + r.w - s - r.h * 9 / 100, y, s, s),
        _ => Rect::new(r.x + r.w - 2 * s - r.h * 13 / 100, y, s, s),
    }
}
pub fn slider_rect(r: Rect) -> Rect {
    Rect::new(r.x + r.h * 12 / 100, r.y + r.h * 72 / 100, r.w - r.h * 24 / 100, 18)
}
fn slider_icon(r: Rect) -> Rect {
    let s = r.h * 26 / 100;
    Rect::new(r.x + r.h * 11 / 100, r.y + r.h * 14 / 100, s, s)
}
/// The value a slider gives at `x`.
pub fn slider_value(ap: Ap, sl: Rect, x: i32) -> i32 {
    let v = ((x - sl.x - 8) * 100 / (sl.w - 16).max(1)).clamp(0, 100);
    if ap == Ap::Brightness { v.max(10) } else { v }
}
pub fn slider_cmd(ap: Ap, v: i32) -> Cmd {
    if ap == Ap::Brightness { Cmd::Brightness(v) } else { Cmd::Volume(v) }
}
pub fn slider_hit(ap: Ap, r: Rect, x: i32, y: i32) -> Option<Rect> {
    let sl = slider_rect(r);
    (matches!(ap, Ap::Volume | Ap::Brightness) && contains(Rect::new(sl.x - 6, sl.y - 10, sl.w + 12, sl.h + 20), x, y)).then_some(sl)
}

/// What a click at (x, y) on the tile `ap` in `r` does (sliders are handled by the caller, they drag).
pub fn click(t: &ShellTaskbar, ap: Ap, r: Rect, x: i32, y: i32) -> Option<Cmd> {
    let u = t.ui.as_deref()?;
    Some(match ap {
        Ap::Media => {
            let m = u.st.media.as_ref()?;
            match (0..3).find(|&i| contains(media_btn(r, i), x, y))? {
                0 if m.can_prev => Cmd::Media(MEDIA_PREV),
                1 => Cmd::Media(MEDIA_PLAY_PAUSE),
                2 if m.can_next => Cmd::Media(MEDIA_NEXT),
                _ => return None,
            }
        }
        Ap::Volume => Cmd::Mute(!t.muted),
        Ap::Brightness | Ap::Battery | Ap::Clock => return None,
        Ap::Date => Cmd::Flyout(2),
        Ap::System => Cmd::Launch("loos-taskmgr.exe".into()),
        Ap::Calculator => Cmd::Launch("calc.exe".into()),
        Ap::Settings => Cmd::Launch("settings".into()),
        Ap::Network => Cmd::Launch("act:network".into()),
        Ap::Night => Cmd::Launch("act:night".into()),
        Ap::Bell => Cmd::Dnd,
        Ap::Keyboard => Cmd::Keys,
        Ap::Session => Cmd::Power,
        _ => return None,
    })
}

/// A chip with a small ring and a value, as in the Processes tile.
fn gauge(g: &mut G, c: &Compositor, r: Rect, icon: Icon, pct10: Option<i32>, col: u32) {
    let th = &c.theme;
    g.round(r, (tile_rad(c) * 2 / 3).min(r.h / 2), th.surface_hi);
    let ring = Rect::new(r.x + r.h * 14 / 100, r.y + r.h * 14 / 100, r.h * 72 / 100, r.h * 72 / 100);
    g.ring(ring, (r.h / 11).max(3), pct10.unwrap_or(0), col, mix(th.surface_hi, th.text, 40));
    let sz = (r.h * 24 / 100).clamp(11, 17);
    g.icon(mid(ring, ring.w * 46 / 100), icon, th.text);
    let v = pct10.map_or(String::from("n/a"), |p| format!("{}%", (p + 5) / 10));
    g.text_v(ring.x + ring.w + r.h * 16 / 100, r.y + r.h / 2, &v, th.text, Face::Mono, sz + 2);
}

/// Draws the tile `ap` in `r`. `glass`: it lies on the wallpaper (desktop), not on the dash's own backdrop.
pub fn tile(g: &mut G, c: &Compositor, t: &ShellTaskbar, ap: Ap, r: Rect, hot: bool, glass: bool) {
    let Some(u) = t.ui.as_deref() else { return };
    let th = &c.theme;
    let h = r.h;
    let bg = {
        let p = c.panel_color();
        if hot { mix(p | 0xFF00_0000, th.surface_hi, 130) & 0x00FF_FFFF | p & 0xFF00_0000 } else { p }
    };
    let (cx, cy) = (r.x + r.w / 2, r.y + h / 2);
    let dial = matches!(ap, Ap::Clock | Ap::Battery) && tile_rad(c) > 0;
    let rad = if dial { h / 2 } else { tile_rad(c) };
    g.panel(r, rad, bg, glass);
    g.border(r, rad, mix(th.surface, th.border, 150));
    let pad = h * 9 / 100;
    match ap {
        Ap::Clock => {
            // the hour over the minute; the ring runs through the hour
            g.ring(inset(r, h * 9 / 100), (h * 4 / 100).max(3), t.minute * 1000 / 60, th.accent, mix(th.surface_hi, th.border, 100));
            let sz = h * 21 / 100;
            g.text_mid(cx, cy - h * 12 / 100, &format!("{:02}", t.hour), th.text, Face::Mono, sz);
            g.text_mid(cx, cy + h * 12 / 100, &format!("{:02}", t.minute), th.text, Face::Mono, sz);
        }
        Ap::Date => {
            if t.day == 0 {
                return g.text_mid(cx, cy, "--", th.text_dim, Face::Mono, h * 21 / 100); // no clock yet
            }
            let sz = h * 11 / 100;
            g.text_mid(cx, r.y + h * 25 / 100, month(t), th.text, Face::Body, sz);
            g.text_mid(cx, cy, &format!("{}", t.day), th.text, Face::Mono, h * 21 / 100);
            g.text_mid(cx, r.y + h * 76 / 100, weekday(t), th.text_dim, Face::Body, sz);
        }
        Ap::System => {
            let ch = (h - 3 * pad) / 2;
            gauge(g, c, Rect::new(r.x + pad, r.y + pad, r.w - 2 * pad, ch), Icon::Processes, u.st.cpu, th.accent);
            gauge(g, c, Rect::new(r.x + pad, r.y + 2 * pad + ch, r.w - 2 * pad, ch), Icon::Memory, u.st.mem, th.accent);
        }
        Ap::Battery => {
            let ring = inset(r, h * 9 / 100);
            let low = t.bat_pct <= 15 && !t.bat_charging;
            let col = if low { th.danger } else if t.bat_charging { th.success } else { th.accent };
            g.ring(ring, (h * 4 / 100).max(3), if t.battery { t.bat_pct * 10 } else { 0 }, col, th.surface_hi);
            let ic = Rect::new(cx - h * 11 / 100, cy - h * 21 / 100, h * 22 / 100, h * 22 / 100);
            g.icon(ic, if t.bat_charging { Icon::Bolt } else { Icon::Battery }, if t.battery { th.text } else { th.text_dim });
            if t.battery {
                g.text_mid(cx, cy + h * 13 / 100, &format!("{}%", t.bat_pct), th.text, Face::Mono, h * 11 / 100);
            } else {
                g.text_mid(cx, cy + h * 12 / 100, "No battery", th.text_dim, Face::Body, (h * 7 / 100).max(11));
            }
        }
        Ap::Media => media_tile(g, c, u.st.media.as_ref(), r),
        Ap::Volume | Ap::Brightness => {
            let vol = ap == Ap::Volume;
            let v = if vol { t.volume } else { t.brightness };
            let ib = slider_icon(r);
            let off = vol && t.muted;
            g.round(ib, ib.w / 2, if off { th.surface_hi } else { th.accent });
            let ic = if !vol { Icon::Sun } else if t.muted { Icon::Muted } else { Icon::Volume };
            g.icon(mid(ib, ib.w * 58 / 100), ic, if off { th.text } else { th.accent_text });
            let x = ib.x + ib.w + h * 8 / 100;
            let sz = (h * 9 / 100).max(13);
            g.text_v(x, ib.y + ib.h / 2 - sz * 7 / 10, info(ap).name, th.text, Face::Semi, sz);
            let line = if off { String::from("Muted") } else if vol && !t.audio { format!("{v}%, no audio device") } else { format!("{v}%") };
            g.text_v(x, ib.y + ib.h / 2 + sz * 8 / 10, &line, th.text_dim, Face::Body, sz - 2);
            g.slider(slider_rect(r), v, if off { th.text_dim } else { th.accent }, th.surface_hi);
        }
        _ => {
            let (icon, on, note): (Icon, bool, String) = match ap {
                Ap::Network => {
                    if t.net_hard_off {
                        (Icon::NetworkOff, false, "Blocked".into())
                    } else {
                        let n = t.net_sockets;
                        (Icon::Network, true, if n > 0 { format!("{n} connection{}", if n == 1 { "" } else { "s" }) } else { "Idle".into() })
                    }
                }
                Ap::Night => (Icon::Night, u.st.night > 0, if u.st.night > 0 { format!("On, {}%", u.st.night) } else { "Off".into() }),
                Ap::Bell => {
                    let n = u.st.unread;
                    let note = if u.st.dnd { "Do not disturb".into() } else if n > 0 { format!("{n} unread") } else { String::from("Nothing new") };
                    (if u.st.dnd { Icon::BellOff } else { Icon::Bell }, !u.st.dnd && n > 0, note)
                }
                Ap::Keyboard => (Icon::Keyboard, false, "Shortcuts".into()),
                Ap::Session => (Icon::Power, false, "Restart, shut down".into()),
                ap => (info(ap).icon, false, String::new()),
            };
            let s = h * 40 / 100;
            let b = Rect::new(cx - s / 2, r.y + h * 15 / 100, s, s);
            g.round(b, (rad * 3 / 4).min(s / 2), if on { th.accent } else { th.surface_hi });
            g.icon(mid(b, s * 56 / 100), icon, if on { th.accent_text } else { th.text });
            let sz = (h * 8 / 100).max(13);
            g.text_mid(cx, r.y + h * 69 / 100, info(ap).name, th.text, Face::Semi, sz);
            if !note.is_empty() {
                let note = fit(Face::Body, sz - 2, &note, r.w - 16);
                g.text_mid(cx, r.y + h * 82 / 100, &note, th.text_dim, Face::Body, sz - 2);
            }
        }
    }
}

fn media_tile(g: &mut G, c: &Compositor, m: Option<&MediaState>, r: Rect) {
    let th = &c.theme;
    let (h, pad) = (r.h, r.h * 10 / 100);
    // no artwork reaches the shell: a record in the accent's colours stands in for it
    let art = Rect::new(r.x + pad, r.y + pad, h * 46 / 100, h * 46 / 100);
    record(g, art, if m.is_some() { th.accent } else { th.surface_hi }, th.surface);
    g.icon(mid(art, art.w * 34 / 100), Icon::Media, if m.is_some() { th.accent } else { th.text_dim });
    let x = art.x + art.w + pad;
    let w = r.x + r.w - pad - x;
    let sz = (h * 9 / 100).max(13);
    let (title, artist, app) = m.map_or(("Nothing is playing", "", ""), media_text);
    let mut y = r.y + h * 18 / 100;
    if !app.is_empty() {
        g.text_v(x, y, &fit(Face::Body, sz - 2, app, w), th.text_dim, Face::Body, sz - 2);
    }
    y += h * 13 / 100;
    if !artist.is_empty() {
        g.text_v(x, y, &fit(Face::Semi, sz, artist, w), th.text, Face::Semi, sz);
        y += h * 13 / 100;
    }
    g.text_v(x, y, &fit(Face::Body, sz, title, w), if m.is_some() { th.text } else { th.text_dim }, Face::Body, sz);
    let b = [media_btn(r, 0), media_btn(r, 1), media_btn(r, 2)];
    let dim = |on: bool| if on { th.text } else { mix(th.surface, th.text_dim, 110) };
    let bw = b[0].w;
    for k in [b[0], b[2]] {
        g.round(k, (tile_rad(c) * 2 / 3).min(bw / 2), th.surface_hi);
    }
    g.icon(mid(b[0], bw * 48 / 100), Icon::Prev, dim(m.is_some_and(|m| m.can_prev)));
    g.icon(mid(b[2], bw * 48 / 100), Icon::Next, dim(m.is_some_and(|m| m.can_next)));
    g.round(b[1], (tile_rad(c) * 2 / 3).min(bw / 2), if m.is_some() { th.accent } else { th.surface_hi });
    g.icon(mid(b[1], bw * 52 / 100), if m.is_some_and(|m| m.playing) { Icon::Pause } else { Icon::Play }, if m.is_some() { th.accent_text } else { th.text_dim });
    let sl = Rect::new(b[0].x + bw + pad / 2, b[0].y + bw / 2 - 7, b[2].x - b[0].x - bw - pad, 14);
    match m {
        Some(m) if m.len_s > 0 => g.slider(sl, (m.pos_s.clamp(0, m.len_s) as i64 * 100 / m.len_s as i64) as i32, th.accent, th.surface_hi),
        _ => g.round(Rect::new(sl.x, sl.y + 5, sl.w, 4), 2, th.surface_hi),
    }
}

/// A disc with fine grooves and a hole.
fn record(g: &mut G, r: Rect, col: u32, hole: u32) {
    g.round(r, r.w / 2, mix(hole, col, 200));
    for k in 1..4 {
        let q = inset(r, r.w * k / 14);
        g.border(q, q.w / 2, alpha(hole, 70));
    }
    let q = mid(r, r.w * 52 / 100);
    g.round(q, q.w / 2, hole);
}

/// A tile for an app: its icon over its name.
pub fn app_tile(g: &mut G, c: &Compositor, r: Rect, name: &str, hot: bool, sel: bool) {
    let th = &c.theme;
    let rad = tile_rad(c);
    let p = c.panel_color();
    g.round(r, rad, if hot { th.surface_hi } else { p });
    g.border(r, rad, if sel { th.accent } else { mix(th.surface, th.border, 150) });
    let s = r.h * 40 / 100;
    let ic = Rect::new(r.x + (r.w - s) / 2, r.y + r.h * 17 / 100, s, s);
    g.app(ic, name, c.tile_radius(s));
    let sz = (r.h * 8 / 100).max(13);
    let short = name.strip_prefix("LoOS ").unwrap_or(name);
    g.text_mid(r.x + r.w / 2, r.y + r.h * 77 / 100, &fit(Face::Body, sz, short, r.w - 20), th.text, Face::Body, sz);
}

/// Greedy packing of `units`-wide tiles into `cols` columns: (column, row) of each, and the number of rows.
pub fn pack(units: &[i32], cols: i32) -> (Vec<(i32, i32)>, i32) {
    let cols = cols.max(1);
    let mut used: Vec<u32> = Vec::new();
    let mut out = Vec::new();
    for &w in units {
        let w = w.clamp(1, cols);
        let mask = (1u32 << w) - 1;
        let mut row = 0;
        let (cl, rw) = loop {
            if row == used.len() {
                used.push(0);
            }
            if let Some(cl) = (0..=cols - w).find(|&cl| used[row] & mask << cl == 0) {
                break (cl, row);
            }
            row += 1;
        };
        used[rw] |= mask << cl;
        out.push((cl, rw as i32));
    }
    (out, used.len() as i32)
}

/// Seconds as `mm:ss`, or `h:mm:ss` from an hour on.
pub fn hms(s: u32) -> String {
    if s >= 3600 { format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60) } else { format!("{:02}:{:02}", s / 60, s % 60) }
}

/// A fitting text size (from `from` down) for `s` in `max` px.
pub fn fit_size(f: Face, s: &str, max: i32, from: i32) -> i32 {
    let w = width(f, from, s).max(1);
    if w <= max { from } else { (from * max / w).max(9) }
}
/// Distance between two points, for click-or-drag decisions.
pub fn far(a: (i32, i32), b: (i32, i32)) -> bool {
    let (x, y) = ((a.0 - b.0) as i64, (a.1 - b.1) as i64);
    isqrt64(x * x + y * y) > 5
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lists_round_trip_and_skip_what_they_do_not_know() {
        let t = "clock,date,apps:3,system,apps";
        assert_eq!(tiles_text(&parse_tiles(t)), t);
        assert_eq!(parse_tiles("clock,nonsense,dash,apps:x"), [Tile::Applet(Ap::Clock)], "the dash has no tile");
        let w = "clock:880:20,media:985:235";
        assert_eq!(widgets_text(&parse_widgets(w)), w);
        assert_eq!(parse_widgets("clock:1,media,date:-5:2000"), [Widget { ap: Ap::Date, x: -5, y: 2000 }]);
        for a in ALL {
            assert_eq!(by_id(a.id), Some(a.ap));
        }
    }

    #[test]
    fn packing_fills_gaps_and_never_overlaps() {
        let (p, rows) = pack(&[1, 2, 2, 1], 4);
        assert_eq!(p, [(0, 0), (1, 0), (0, 1), (3, 0)], "the last one fills the gap in the first row");
        assert_eq!(rows, 2);
        assert_eq!(pack(&[2], 1).0, [(0, 0)]);
    }
}
