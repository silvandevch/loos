//! The chip bar (`ui.taskbar.style` full, floating or split): modules the user picks and orders in `ui.bar.left`,
//! `ui.bar.center` and `ui.bar.right`. It stands in for the classic bar of [`crate::taskbar`], which keeps the window
//! buttons, menus and hover previews both share, and it holds the state of the dash, quick settings and widgets ([`Ui`]).
//!
//! Nothing here changes the desktop directly: a click pushes a [`Cmd`], which the desktop carries out after the event.
use crate::applets::{self, info, str0, Ap, Tile, Widget};
use crate::backend::{MediaState, ShellBackend};
use crate::compositor::{Compositor, SHELL_DESKTOPS, WF_MINIMIZED, WF_NOTASKBAR, WF_VISIBLE};
use crate::draw::{mix, Rect};
use crate::ffi::Fb;
use crate::gfx::{alpha, chip, chip_rad, contains, fit, mid, tile_rad, width, Face, Icon, G};
use crate::launcher;
use crate::taskbar::{self, ShellTaskbar};
use alloc::boxed::Box;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

/// `ShellTaskbar::style`: the index in [`crate::config::STYLES`].
pub const CLASSIC: i32 = 0;
pub const FULL: i32 = 1;
pub const FLOATING: i32 = 2;
pub const SPLIT: i32 = 3;

/// What a click on the bar, the dash, quick settings or a tile asks of the desktop.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Cmd {
    /// Store a config key and apply it.
    Set(&'static str, String),
    /// Switch to a palette (`theme::TB_*`) with its own accent.
    Scheme(i32),
    /// Open a Start target: an app, `settings:<page>`, `act:<name>`, a path.
    Launch(String),
    Volume(i32),
    Mute(bool),
    Brightness(i32),
    Media(i32),
    Desktop(i32),
    /// Quick settings (1) or the calendar (2).
    Flyout(i32),
    /// Flip Do not disturb.
    Dnd,
    /// The shortcut sheet.
    Keys,
    /// Restart / Shut down.
    Power,
    Screenshot,
    /// A picture as the wallpaper.
    Picture(String),
    Tell(&'static str, String),
}

/// What the chips and tiles show that the taskbar does not know itself; the desktop refreshes it.
#[derive(Clone, PartialEq, Default)]
pub struct Status {
    /// Percent x10; `None` while unknown.
    pub cpu: Option<i32>,
    pub mem: Option<i32>,
    pub media: Option<MediaState>,
    pub unread: i32,
    pub dnd: bool,
    pub center: bool,
    pub night: i32,
    pub tiling: bool,
}

/// State of everything drawn from applets. The desktop owns one, boxed in the taskbar.
pub struct Ui {
    pub be: *const ShellBackend,
    pub zones: [Vec<Ap>; 3],
    pub tiles: Vec<Tile>,
    pub widgets: Vec<Widget>,
    pub columns: i32,
    /// World clocks: name and minutes ahead of UTC; and this computer's own.
    pub world: Vec<(String, i32)>,
    pub zone: i32,
    pub st: Status,
    pub out: Vec<Cmd>,
    /// What is under the pointer in the dash, quick settings or among the widgets.
    pub hot: Rect,
    /// A slider being dragged: whose, and its track.
    pub slide: Option<(Slide, Rect)>,
    /// A widget being dragged: index, grab offset, press point, moved far enough to be a drag.
    pub drag: Option<(usize, (i32, i32), (i32, i32), bool)>,
    pub dash: crate::dash::Dash,
    pub quick: crate::quick::Quick,
}

/// What a dragged slider sets.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Slide {
    Applet(Ap),
    /// An integer config key in lo..=hi.
    Key(&'static str, i32, i32),
}

impl Ui {
    pub fn new(be: *const ShellBackend) -> Self {
        Self {
            be,
            zones: Default::default(),
            tiles: Vec::new(),
            widgets: Vec::new(),
            columns: 0,
            world: Vec::new(),
            zone: 0,
            st: Status::default(),
            out: Vec::new(),
            hot: Rect::new(0, 0, 0, 0),
            slide: None,
            drag: None,
            dash: Default::default(),
            quick: Default::default(),
        }
    }
    pub fn be(&self) -> &ShellBackend {
        // SAFETY: the backend is a field of the desktop that owns this taskbar.
        unsafe { &*self.be }
    }
    pub fn push(&mut self, c: Cmd) {
        self.out.push(c);
    }
    /// Is `ap` in the bar / the dash / on the desktop?
    pub fn placed(&self, ap: Ap) -> [bool; 3] {
        [self.zones.iter().any(|z| z.contains(&ap)), self.tiles.contains(&Tile::Applet(ap)), self.widgets.iter().any(|w| w.ap == ap)]
    }
    /// Does anything visible show processor and memory load?
    pub fn wants_load(&self, dash_open: bool) -> bool {
        let p = self.placed(Ap::System);
        p[0] || p[2] || (p[1] && dash_open)
    }
}

const ZONE_KEYS: [&str; 3] = ["ui.bar.left", "ui.bar.center", "ui.bar.right"];

/// Reads the bar, dash and widget keys.
pub fn load(t: &mut ShellTaskbar, be: &ShellBackend) {
    use crate::config::{get, int};
    let style = get(be, "ui.taskbar.style");
    t.style = crate::config::STYLES.iter().position(|s| *s == style).unwrap_or(1) as i32;
    let u = t.ui.get_or_insert_with(|| Box::new(Ui::new(be)));
    u.be = be;
    for (z, key) in u.zones.iter_mut().zip(ZONE_KEYS) {
        *z = get(be, key).split(',').filter_map(applets::by_id).collect();
    }
    u.tiles = applets::parse_tiles(&get(be, "ui.dash.tiles"));
    if u.drag.is_none() {
        u.widgets = applets::parse_widgets(&get(be, "ui.desktop.widgets"));
    }
    u.columns = int(be, "ui.dash.columns");
    u.zone = int(be, "clock.zone");
    u.world = get(be, "clock.world")
        .split(',')
        .filter_map(|s| {
            let (name, off) = s.trim().rsplit_once(' ')?;
            Some((name.into(), off.parse().ok().filter(|o| (-720..=840).contains(o))?))
        })
        .collect();
}

/// Stores a comma-separated list key; too long for the store is told, not cut.
fn store(u: &mut Ui, key: &'static str, text: String) -> bool {
    let ok = crate::config::find(key).is_some_and(|k| crate::config::check(k, &text).is_ok());
    u.push(if ok { Cmd::Set(key, text) } else { Cmd::Tell("Applets", "No room for another one here: remove one first.".into()) });
    ok
}
fn zone_text(z: &[Ap]) -> String {
    z.iter().map(|&a| info(a).id).collect::<Vec<_>>().join(",")
}

/// Adds or removes an applet's chip (0), dash tile (1) or desktop widget (2).
pub fn toggle_place(u: &mut Ui, ap: Ap, place: usize) {
    let on = u.placed(ap)[place];
    match place {
        0 => {
            let Some(home) = info(ap).zone else { return };
            for z in 0..3 {
                let mut v = u.zones[z].clone();
                if on && v.contains(&ap) {
                    v.retain(|&a| a != ap);
                } else if !on && z == home {
                    v.push(ap);
                } else {
                    continue;
                }
                if store(u, ZONE_KEYS[z], zone_text(&v)) {
                    u.zones[z] = v;
                }
            }
        }
        1 => {
            let mut v = u.tiles.clone();
            if on {
                v.retain(|&t| t != Tile::Applet(ap));
            } else {
                // before the trailing apps, so it is seen without scrolling
                let at = v.iter().position(|&t| t == Tile::Apps(0)).unwrap_or(v.len());
                v.insert(at, Tile::Applet(ap));
            }
            store(u, "ui.dash.tiles", applets::tiles_text(&v));
        }
        _ => {
            let mut v = u.widgets.clone();
            if on {
                v.retain(|w| w.ap != ap);
            } else {
                v.push(Widget { ap, x: 120 + (v.len() as i32 % 5) * 190, y: 0 });
            }
            store(u, "ui.desktop.widgets", applets::widgets_text(&v));
        }
    }
}

/// Moves a chip one step toward the start or the end of the bar, across the zones.
pub fn move_chip(u: &mut Ui, ap: Ap, dir: i32) {
    let Some(z) = u.zones.iter().position(|v| v.contains(&ap)) else { return };
    let i = u.zones[z].iter().position(|&a| a == ap).unwrap_or(0) as i32;
    let mut zones = u.zones.clone();
    let j = i + dir;
    let mut touched = [z, z];
    if j >= 0 && j < zones[z].len() as i32 {
        zones[z].swap(i as usize, j as usize);
    } else {
        let to = z as i32 + dir;
        if !(0..3).contains(&to) {
            return;
        }
        let to = to as usize;
        zones[z].remove(i as usize);
        let at = if dir > 0 { 0 } else { zones[to].len() };
        zones[to].insert(at, ap);
        touched[1] = to;
    }
    if touched.iter().any(|&k| crate::config::check(crate::config::find(ZONE_KEYS[k]).expect("schema key"), &zone_text(&zones[k])).is_err()) {
        u.push(Cmd::Tell("Applets", "No room for another one in that part of the bar.".into()));
        return;
    }
    // the shorter list is stored first, so an applet is never in two zones after a power cut
    store(u, ZONE_KEYS[touched[0]], zone_text(&zones[touched[0]]));
    if touched[0] != touched[1] {
        store(u, ZONE_KEYS[touched[1]], zone_text(&zones[touched[1]]));
    }
    u.zones = zones;
}

/// Moves a dash tile one step, or a desktop widget to the front (it is drawn last).
pub fn move_tile(u: &mut Ui, ap: Ap, dir: i32) {
    let mut v = u.tiles.clone();
    let Some(i) = v.iter().position(|&t| t == Tile::Applet(ap)) else { return };
    let j = (i as i32 + dir).clamp(0, v.len() as i32 - 1) as usize;
    v.swap(i, j);
    store(u, "ui.dash.tiles", applets::tiles_text(&v));
}

// ---------------------------------------------------------------- layout

pub struct Slot {
    pub ap: Ap,
    pub r: Rect,
}
/// The bar's panels (the second only with `split`) and its chips, left to right.
pub struct Layout {
    pub bars: [Rect; 2],
    pub slots: Vec<Slot>,
    /// Width of one app button in the dock.
    pub app_w: i32,
}

const GAP: i32 = 6;
const EDGE: i32 = 8;
const TXT: i32 = 15;
/// Space above and below a chip.
const INSET: i32 = 5;
/// Space between a floating bar and the screen edge.
pub const FLOAT_GAP: i32 = 10;

pub fn bar_h(t: &ShellTaskbar) -> i32 {
    44 + 8 * t.size
}

pub fn clock_text(t: &ShellTaskbar) -> String {
    format!("{:02}:{:02}", t.hour, t.minute)
}
pub fn date_text(t: &ShellTaskbar) -> String {
    if t.day == 0 {
        return String::from("--");
    }
    format!("{}, {} {}", &applets::weekday(t)[..2], &applets::month(t)[..3], t.day)
}
fn focused_title(c: &Compositor) -> Option<&str> {
    c.get(c.focus).filter(|w| w.flags & WF_NOTASKBAR == 0).map(|w| str0(&w.title)).filter(|s| !s.is_empty())
}
fn media_line(m: &MediaState) -> String {
    match applets::media_text(m) {
        (title, "", _) => title.into(),
        (title, artist, _) => format!("{title} - {artist}"),
    }
}
/// Workspaces shown: every one up to the last in use, and at least three.
fn workspaces(c: &Compositor) -> i32 {
    let used = c.win.iter().filter(|w| w.id != 0 && w.flags & WF_VISIBLE != 0 && w.flags & WF_NOTASKBAR == 0).map(|w| w.desktop + 1).max().unwrap_or(1);
    used.max(c.cur_desktop + 1).clamp(3, SHELL_DESKTOPS)
}

fn item_w(t: &ShellTaskbar, c: &Compositor, ap: Ap, ch: i32, app_w: i32) -> i32 {
    let st = t.ui.as_deref().map(|u| &u.st);
    match ap {
        Ap::Dash => 12 + 20 + 9 + width(Face::Mono, TXT, "Dash") + 14,
        Ap::Apps => taskbar::button_count(t, c) * app_w,
        Ap::Workspaces => workspaces(c) * (ch - 8) + 8,
        Ap::Focused => focused_title(c).map_or(0, |s| width(Face::Body, TXT, s).min(240) + 28),
        Ap::Sep => 9,
        Ap::Media => st.and_then(|s| s.media.as_ref()).map_or(0, |m| 12 + 18 + 9 + width(Face::Mono, TXT, &media_line(m)).min(150) + 12),
        Ap::Clock => 14 + width(Face::Mono, TXT, "00:00") + 9 + 18 + 12,
        Ap::Date => 12 + 18 + 9 + width(Face::Mono, TXT, &date_text(t)) + 14,
        Ap::Battery if !t.battery => 0,
        _ => ch,
    }
}

pub fn layout(t: &ShellTaskbar, c: &Compositor) -> Layout {
    let none = Rect::new(0, 0, 0, 0);
    let mut out = Layout { bars: [none; 2], slots: Vec::new(), app_w: 0 };
    let Some(u) = t.ui.as_deref() else { return out };
    let (lw, lh, h) = (c.lw(), c.lh(), bar_h(t));
    let ch = h - 2 * INSET;
    let napps = taskbar::button_count(t, c).max(1);
    let label_w = if t.labels { 150 } else { ch + 2 };
    out.app_w = label_w.min((lw / 2) / napps).max(24);
    let mut zones = u.zones.clone();
    let sum = |z: &[Ap], app_w: i32| -> i32 {
        let w: Vec<i32> = z.iter().map(|&a| item_w(t, c, a, ch, app_w)).filter(|&w| w > 0).collect();
        w.iter().sum::<i32>() + GAP * (w.len() as i32 - 1).max(0)
    };
    // too narrow a screen: the widest optional chips go first
    let room = lw - 2 * EDGE - 2 * 16 - if t.style == FLOATING { 24 } else { 0 };
    for drop in [Ap::Focused, Ap::Media, Ap::Date, Ap::Calculator, Ap::Workspaces, Ap::System, Ap::Search, Ap::Network, Ap::Brightness] {
        let total = |z: &[Vec<Ap>; 3], a: i32| z.iter().map(|z| sum(z, a)).sum::<i32>();
        if total(&zones, out.app_w) <= room {
            break;
        }
        zones.iter_mut().for_each(|z| z.retain(|&a| a != drop));
    }
    let over = zones.iter().map(|z| sum(z, out.app_w)).sum::<i32>() - room;
    if over > 0 {
        out.app_w = (out.app_w - (over + napps - 1) / napps).max(24);
    }
    let w: [i32; 3] = [sum(&zones[0], out.app_w), sum(&zones[1], out.app_w), sum(&zones[2], out.app_w)];
    let far = |at_top: bool, gap: i32| if at_top { gap } else { lh - h - gap };
    let app_w = out.app_w;
    let mut put = |z: &[Ap], mut x: i32, y: i32| {
        for &ap in z {
            let iw = item_w(t, c, ap, ch, app_w);
            if iw > 0 {
                out.slots.push(Slot { ap, r: Rect::new(x, y + INSET, iw, ch) });
                x += iw + GAP;
            }
        }
    };
    match t.style {
        FLOATING => {
            let parts = w.iter().filter(|&&w| w > 0).count() as i32;
            let total = w.iter().sum::<i32>() + 14 * (parts - 1).max(0) + 2 * 6;
            let bar = Rect::new((lw - total) / 2, far(t.top, FLOAT_GAP), total, h);
            let mut x = bar.x + 6;
            for i in 0..3 {
                if w[i] > 0 {
                    put(&zones[i], x, bar.y);
                    x += w[i] + 14;
                }
            }
            out.bars[0] = bar;
        }
        SPLIT => {
            let total = w[1] + 12;
            let dock = Rect::new((lw - total) / 2, far(t.top, FLOAT_GAP), total, h);
            let bar = Rect::new(0, far(!t.top, 0), lw, h);
            put(&zones[0], EDGE, bar.y);
            put(&zones[1], dock.x + 6, dock.y);
            put(&zones[2], lw - EDGE - w[2], bar.y);
            out.bars = [if w[1] > 0 { dock } else { none }, bar];
        }
        _ => {
            let bar = Rect::new(0, far(t.top, 0), lw, h);
            put(&zones[0], EDGE, bar.y);
            let hi = lw - EDGE - w[2] - 16 - w[1];
            put(&zones[1], ((lw - w[1]) / 2).min(hi).max(EDGE + w[0] + 16), bar.y);
            put(&zones[2], lw - EDGE - w[2], bar.y);
            out.bars[0] = bar;
        }
    }
    out
}

/// Top and bottom space the bar keeps free, logical px.
pub fn reserves(t: &ShellTaskbar) -> (i32, i32) {
    let h = bar_h(t);
    let (near, other) = match t.style {
        FLOATING => (h + FLOAT_GAP, 0),
        SPLIT => (h, h + FLOAT_GAP),
        _ => (h, 0),
    };
    if panels_at_top(t) { (near, other) } else { (other, near) }
}

pub fn slot(t: &ShellTaskbar, c: &Compositor, ap: Ap) -> Rect {
    layout(t, c).slots.iter().find(|s| s.ap == ap).map_or(Rect::new(0, 0, 0, 0), |s| s.r)
}
/// The app button `i` in the dock.
pub fn button_rect(t: &ShellTaskbar, c: &Compositor, i: i32) -> Rect {
    let l = layout(t, c);
    let Some(s) = l.slots.iter().find(|s| s.ap == Ap::Apps) else { return Rect::new(0, 0, 0, 0) };
    Rect::new(s.r.x + i * l.app_w, s.r.y, l.app_w, s.r.h)
}
/// Repaints every bar panel.
pub fn damage(t: &ShellTaskbar, c: &mut Compositor) {
    for b in layout(t, c).bars {
        if !b.is_empty() {
            c.damage_logical(b);
        }
    }
}

/// `hover_btn` of the chip at (x, y): 1 + i for an app button (as in the classic bar), -100 - k for slot k, else -1.
fn hit(t: &ShellTaskbar, l: &Layout, x: i32, y: i32) -> i32 {
    // the pointer slammed against the screen edge still hits the chip next to it
    let b = l.bars.iter().find(|b| contains(Rect::new(b.x, b.y - FLOAT_GAP, b.w, b.h + 2 * FLOAT_GAP), x, y));
    let Some(b) = b else { return -1 };
    let y = y.clamp(b.y + INSET, b.y + b.h - INSET - 1);
    for (k, s) in l.slots.iter().enumerate() {
        if contains(s.r, x, y) {
            let _ = t;
            return if s.ap == Ap::Apps { 1 + (x - s.r.x) / l.app_w } else { -100 - k as i32 };
        }
    }
    -1
}

/// The edge of the bar with the clock, and so of the panels it opens. `split` has it at the top with the dock below;
/// "at the top" swaps the two.
pub fn panels_at_top(t: &ShellTaskbar) -> bool {
    t.top != (t.style == SPLIT)
}

// ---------------------------------------------------------------- input

/// Mouse for the chip bar and everything that opens from it. Coordinates are logical; `button` 0 is motion.
pub fn mouse(t: &mut ShellTaskbar, c: &mut Compositor, x: i32, y: i32, button: i32, down: bool) -> bool {
    if slide(t, c, x, button, down) {
        return true;
    }
    let hit_menu = crate::menu::mouse(&mut t.menu, x, y, down);
    if taskbar::menu_result(t, c, hit_menu) {
        return true;
    }
    let l = layout(t, c);
    let in_bar = l.bars.iter().any(|b| contains(*b, x, y));
    let dash_open = taskbar::start_open(t);
    if t.flyout != 0 {
        let fr = taskbar::flyout_rect(t, c);
        if contains(fr, x, y) {
            if t.flyout == 1 {
                crate::quick::mouse(t, c, x, y, button, down);
            }
            return true;
        }
        if down && !in_bar {
            t.flyout = 0;
            c.damage_logical(crate::menu::grown(fr));
            return true; // the click only closes the panel
        }
    }
    let b = if in_bar { hit(t, &l, x, y) } else { -1 };
    if b != t.hover_btn {
        t.hover_btn = b;
        damage(t, c);
    }
    if !dash_open {
        if button == 0 && crate::preview::hover(t, c, x, y, if in_bar { b } else { -1 }) {
            return true;
        }
        if t.pv.shown && contains(crate::preview::panel(t, c), x, y) {
            if down && button == 1 {
                crate::preview::press(t, c, x, y);
            } else if down && button == 4 {
                crate::preview::middle(t, c, x, y);
            }
            return true;
        }
    }
    if !in_bar {
        return dash_open && crate::dash::mouse(t, c, x, y, button, down);
    }
    if !down {
        return true;
    }
    if t.pv.btn != 0 {
        crate::preview::hide(t, c);
    }
    if button == 2 && b != -1 {
        if b >= 1 {
            taskbar::open_button_menu(t, c, b - 1);
        } else {
            open_chip_menu(t, c, l.slots[(-100 - b) as usize].ap, x, y);
        }
        c.damage_logical(crate::menu::grown(crate::menu::rect(&t.menu)));
        damage(t, c);
    } else if button == 1 && b >= 1 {
        if let Some(&bt) = taskbar::buttons(t, c).get((b - 1) as usize) {
            close_panels(t, c);
            taskbar::click_button(t, c, bt);
        }
    } else if button == 1 && b <= -100 {
        let s = &l.slots[(-100 - b) as usize];
        press(t, c, s.ap, s.r, x);
    }
    true
}

/// Closes the dash and the panels (before something else takes the screen).
pub fn close_panels(t: &mut ShellTaskbar, c: &mut Compositor) {
    if t.flyout != 0 || taskbar::start_open(t) {
        t.flyout = 0;
        if let Some(l) = taskbar::start(t) {
            launcher::close(l);
        }
        c.damage_all();
    }
}

/// Opens the dash on `page`, or closes it when that page is showing.
pub fn toggle_dash(t: &mut ShellTaskbar, c: &mut Compositor, page: i32) {
    let Some(l) = taskbar::start(t) else { return };
    let showing = t.ui.as_deref().is_some_and(|u| u.dash.page == page);
    if l.open && showing {
        launcher::close(l);
    } else {
        launcher::open(l);
        if let Some(u) = t.ui.as_deref_mut() {
            u.dash.show(page);
        }
    }
    t.flyout = 0;
    c.damage_all();
}

fn press(t: &mut ShellTaskbar, c: &mut Compositor, ap: Ap, r: Rect, x: i32) {
    let cmd = match ap {
        Ap::Dash | Ap::Search => return toggle_dash(t, c, crate::dash::APPS),
        Ap::Workspaces => Cmd::Desktop(((x - r.x - 4) / (r.h - 8)).clamp(0, workspaces(c) - 1)),
        Ap::Clock | Ap::Volume | Ap::Battery | Ap::Brightness => Cmd::Flyout(1),
        Ap::Date => Cmd::Flyout(2),
        Ap::Media => Cmd::Media(-1), // only shows what plays
        Ap::Bell => return, // the notification center handles its own chip
        Ap::Focused => {
            let id = c.focus;
            return c.toggle_maximize(id);
        }
        ap => match applets::click(t, ap, r, x, r.y) {
            Some(cmd) => cmd,
            None => return,
        },
    };
    if let Some(u) = t.ui.as_deref_mut() {
        u.push(cmd);
    }
}

const CM_LEFT: u16 = 1;
const CM_RIGHT: u16 = 2;
const CM_REMOVE: u16 = 3;
const CM_APPLETS: u16 = 4;
const CM_THEMING: u16 = 5;
const CM_TILE_LEFT: u16 = 6;
const CM_TILE_RIGHT: u16 = 7;
const CM_TILE_REMOVE: u16 = 8;
const CM_WIDGET_REMOVE: u16 = 9;

fn open_menu(t: &mut ShellTaskbar, c: &Compositor, ap: Ap, x: i32, y: i32, items: &[(u16, &[u8], u8)]) {
    let target = applets::ALL.iter().position(|a| a.ap == ap).unwrap_or(0) as i32;
    crate::menu::open(&mut t.menu, crate::menu::KIND_APPLET, target, x, y, items, Rect::new(0, 0, c.lw(), c.lh()));
}
fn open_chip_menu(t: &mut ShellTaskbar, c: &Compositor, ap: Ap, x: i32, y: i32) {
    let items: [(u16, &[u8], u8); 5] = [
        (CM_LEFT, b"Move left", 0),
        (CM_RIGHT, b"Move right", 0),
        (CM_REMOVE, b"Remove from the bar", 0),
        (CM_APPLETS, b"All applets", crate::menu::SEP),
        (CM_THEMING, b"Theming", 0),
    ];
    open_menu(t, c, ap, x, y, &items);
}
pub fn open_tile_menu(t: &mut ShellTaskbar, c: &mut Compositor, ap: Ap, x: i32, y: i32, on_desktop: bool) {
    if on_desktop {
        open_menu(t, c, ap, x, y, &[(CM_WIDGET_REMOVE, b"Remove from the desktop", 0), (CM_APPLETS, b"All applets", crate::menu::SEP), (CM_THEMING, b"Theming", 0)]);
    } else {
        open_menu(t, c, ap, x, y, &[(CM_TILE_LEFT, b"Move earlier", 0), (CM_TILE_RIGHT, b"Move later", 0), (CM_TILE_REMOVE, b"Remove from the dash", 0)]);
    }
    c.damage_logical(crate::menu::grown(crate::menu::rect(&t.menu)));
}
/// A pick from an applet's menu.
pub fn menu_pick(t: &mut ShellTaskbar, c: &mut Compositor, target: i32, code: u16) {
    let Some(a) = applets::ALL.get(target as usize) else { return };
    let page = match code {
        CM_APPLETS => crate::dash::APPLETS,
        CM_THEMING => crate::dash::THEMING,
        _ => -1,
    };
    if page >= 0 {
        if t.style == CLASSIC {
            return;
        }
        if !taskbar::start_open(t) || t.ui.as_deref().is_some_and(|u| u.dash.page != page) {
            toggle_dash(t, c, page);
        }
        return;
    }
    let Some(u) = t.ui.as_deref_mut() else { return };
    match code {
        CM_LEFT => move_chip(u, a.ap, -1),
        CM_RIGHT => move_chip(u, a.ap, 1),
        CM_REMOVE => toggle_place(u, a.ap, 0),
        CM_TILE_LEFT => move_tile(u, a.ap, -1),
        CM_TILE_RIGHT => move_tile(u, a.ap, 1),
        CM_TILE_REMOVE => toggle_place(u, a.ap, 1),
        CM_WIDGET_REMOVE => toggle_place(u, a.ap, 2),
        _ => {}
    }
}

fn slide_cmd(s: Slide, r: Rect, x: i32) -> Cmd {
    match s {
        Slide::Applet(ap) => applets::slider_cmd(ap, applets::slider_value(ap, r, x)),
        Slide::Key(k, lo, hi) => {
            let v = applets::slider_value(Ap::Volume, r, x);
            Cmd::Set(k, format!("{}", lo + ((hi - lo) * v + 50) / 100))
        }
    }
}
/// Starts dragging a slider.
pub fn start_slide(u: &mut Ui, s: Slide, r: Rect, x: i32) {
    u.slide = Some((s, r));
    u.push(slide_cmd(s, r, x));
}
/// A slider follows the pointer until the button goes up. True while one does.
pub fn slide(t: &mut ShellTaskbar, c: &mut Compositor, x: i32, button: i32, down: bool) -> bool {
    let Some(u) = t.ui.as_deref_mut() else { return false };
    let Some((s, r)) = u.slide else { return false };
    if button == 1 && !down {
        u.slide = None;
    } else if button == 0 {
        let cmd = slide_cmd(s, r, x);
        if u.out.last() != Some(&cmd) {
            u.push(cmd);
        }
    }
    let _ = c;
    true
}

/// Left button on a desktop widget: its controls act at once, the rest of it starts a move. True when one was hit.
pub fn widget_press(t: &mut ShellTaskbar, c: &Compositor, x: i32, y: i32) -> bool {
    let Some(u) = t.ui.as_deref_mut() else { return false };
    let Some(i) = applets::widget_at(u, c, x, y) else { return false };
    let (ap, r) = (u.widgets[i].ap, applets::widget_rect(c, &u.widgets[i]));
    if let Some(sl) = applets::slider_hit(ap, r, x, y) {
        start_slide(u, Slide::Applet(ap), sl, x);
    } else {
        u.drag = Some((i, (x - r.x, y - r.y), (x, y), false));
    }
    true
}
/// Pointer motion over the desktop: highlights, and moves a dragged widget. True while one is dragged.
pub fn widget_motion(t: &mut ShellTaskbar, c: &mut Compositor, x: i32, y: i32, over_wallpaper: bool) -> bool {
    let Some(u) = t.ui.as_deref_mut() else { return false };
    let Some((i, off, from, moved)) = u.drag else {
        let r = if over_wallpaper { applets::widget_at(u, c, x, y).map(|i| applets::widget_rect(c, &u.widgets[i])) } else { None };
        set_hot(u, c, r.unwrap_or(Rect::new(0, 0, 0, 0)));
        return false;
    };
    if moved || applets::far(from, (x, y)) {
        let old = applets::widget_rect(c, &u.widgets[i]);
        applets::widget_move(u, c, i, x - off.0, y - off.1);
        let new = applets::widget_rect(c, &u.widgets[i]);
        u.drag = Some((i, off, from, true));
        if new != old {
            c.damage_logical(old);
            c.damage_logical(new);
            u.hot = new;
        }
    }
    true
}
/// Button up: a moved widget is stored, an unmoved one gets its click. True when a widget was held.
pub fn widget_release(t: &mut ShellTaskbar, c: &Compositor, x: i32, y: i32) -> bool {
    let Some(u) = t.ui.as_deref_mut() else { return false };
    let Some((i, _, _, moved)) = u.drag.take() else { return false };
    if moved {
        let text = applets::widgets_text(&u.widgets);
        store(u, "ui.desktop.widgets", text);
    } else {
        let w = u.widgets[i];
        if let Some(cmd) = applets::click(t, w.ap, applets::widget_rect(c, &w), x, y) {
            if let Some(u) = t.ui.as_deref_mut() {
                u.push(cmd);
            }
        }
    }
    true
}

/// Moves the highlight to `r`, repainting the old and the new place.
pub fn set_hot(u: &mut Ui, c: &mut Compositor, r: Rect) {
    if u.hot != r {
        for d in [u.hot, r] {
            if !d.is_empty() {
                c.damage_logical(d);
            }
        }
        u.hot = r;
    }
}

// ---------------------------------------------------------------- drawing

pub fn draw(t: &ShellTaskbar, c: &Compositor, fb: *mut Fb, clip: Rect) {
    let l = layout(t, c);
    if !l.bars.iter().any(|b| b.overlaps(clip)) {
        return;
    }
    let (Some(u), Some(mut g)) = (t.ui.as_deref(), G::new(c, fb, clip)) else { return };
    let g = &mut g;
    let th = &c.theme;
    for (k, b) in l.bars.iter().enumerate().filter(|(_, b)| !b.is_empty()) {
        let floats = t.style == FLOATING || (t.style == SPLIT && k == 0);
        if floats {
            let rad = (chip_rad(c) + 4).min(b.h / 2);
            g.panel(*b, rad, c.panel_color(), true);
            g.border(*b, rad, th.border);
        } else {
            g.panel(*b, 0, c.panel_color(), true);
            g.fill(Rect::new(b.x, if b.y == 0 { b.y + b.h - 1 } else { b.y }, b.w, 1), th.surface_hi);
        }
    }
    let rad = chip_rad(c);
    for (k, s) in l.slots.iter().enumerate() {
        let r = s.r;
        if !g.sees(r) {
            continue;
        }
        let hot = t.hover_btn == -100 - k as i32;
        let (cy, sq) = (r.y + r.h / 2, mid(r, 20));
        let pressed = match s.ap {
            Ap::Dash => taskbar::start_open(t),
            Ap::Clock => t.flyout == 1,
            Ap::Date => t.flyout == 2,
            Ap::Bell => u.st.center,
            _ => false,
        };
        if !matches!(s.ap, Ap::Apps | Ap::Sep) {
            g.round(r, rad, if pressed { mix(th.surface_hi, th.accent, 70) } else { chip(c, hot) });
        }
        let ink = th.text;
        match s.ap {
            Ap::Dash => {
                g.icon(Rect::new(r.x + 12, cy - 10, 20, 20), Icon::Dash, if pressed || hot { th.accent } else { ink });
                g.text_v(r.x + 41, cy, "Dash", ink, Face::Mono, TXT);
            }
            Ap::Workspaces => {
                let w = r.h - 8;
                for i in 0..workspaces(c) {
                    let q = Rect::new(r.x + 4 + i * w, r.y + 4, w, w);
                    let on = i == c.cur_desktop;
                    let used = c.win.iter().any(|w| w.id != 0 && w.desktop == i && w.flags & WF_VISIBLE != 0 && w.flags & WF_NOTASKBAR == 0);
                    if on {
                        g.round(q, (rad - 2).max(0), th.accent);
                    }
                    g.text_mid(q.x + w / 2, cy, &format!("{}", i + 1), if on { th.accent_text } else if used { ink } else { th.text_dim }, Face::Mono, TXT);
                }
            }
            Ap::Focused => {
                if let Some(s) = focused_title(c) {
                    g.text_v(r.x + 14, cy, &fit(Face::Body, TXT, s, r.w - 28), ink, Face::Body, TXT);
                }
            }
            Ap::Sep => g.round(Rect::new(r.x + r.w / 2 - 1, r.y + 8, 2, r.h - 16), 1, th.border),
            Ap::System => {
                let q = mid(r, r.h - 12);
                g.ring(q, 3, u.st.cpu.unwrap_or(0), th.accent, mix(th.surface_hi, th.text, 40));
                g.icon(mid(r, 14), Icon::Processes, ink);
            }
            Ap::Media => {
                if let Some(m) = &u.st.media {
                    let x = r.x + 39;
                    g.icon(Rect::new(r.x + 12, cy - 9, 18, 18), if m.playing { Icon::Media } else { Icon::Pause }, th.accent);
                    let w = r.x + r.w - 12 - x;
                    let title = media_line(m);
                    g.within(Rect::new(x, r.y, w, r.h), |g| g.text_v(x, cy, &title, ink, Face::Mono, TXT));
                    if width(Face::Mono, TXT, &title) > w {
                        // the title runs out under a fade instead of an ellipsis
                        for k in 0..24 {
                            g.fill(Rect::new(x + w - 24 + k, r.y + 4, 1, r.h - 8), alpha(chip(c, hot), (k * 255 / 23) as u32));
                        }
                    }
                }
            }
            Ap::Clock => {
                g.text_v(r.x + 14, cy, &clock_text(t), ink, Face::Mono, TXT);
                g.icon(Rect::new(r.x + r.w - 30, cy - 9, 18, 18), Icon::Sliders, if pressed || hot { th.accent } else { ink });
            }
            Ap::Date => {
                g.icon(Rect::new(r.x + 12, cy - 9, 18, 18), Icon::Calendar, th.accent);
                g.text_v(r.x + 39, cy, &date_text(t), ink, Face::Mono, TXT);
            }
            Ap::Battery => {
                let low = t.bat_pct <= 15 && !t.bat_charging;
                g.ring(mid(r, r.h - 12), 3, t.bat_pct * 10, if low { th.danger } else { th.accent }, mix(th.surface_hi, th.text, 40));
                g.icon(mid(r, 14), if t.bat_charging { Icon::Bolt } else { Icon::Battery }, if low { th.danger } else { ink });
            }
            Ap::Network => {
                g.icon(sq, if t.net_hard_off { Icon::NetworkOff } else { Icon::Network }, if t.net_hard_off { th.danger } else { ink });
                if taskbar::net_state(t) == taskbar::NET_ACTIVE {
                    g.round(Rect::new(sq.x + 15, sq.y - 2, 7, 7), 4, th.warning); // the network light: something is connected
                }
            }
            Ap::Volume => {
                let off = t.muted || !t.audio;
                g.icon(sq, if off { Icon::Muted } else { Icon::Volume }, if t.audio { ink } else { th.text_dim });
            }
            Ap::Bell => {
                g.icon(sq, if u.st.dnd { Icon::BellOff } else { Icon::Bell }, if u.st.dnd { th.text_dim } else { ink });
                if u.st.unread > 0 && !u.st.dnd {
                    g.round(Rect::new(sq.x + 13, sq.y - 1, 8, 8), 4, th.accent);
                }
            }
            Ap::Night => g.icon(sq, Icon::Night, if u.st.night > 0 { th.accent } else { ink }),
            Ap::Apps => draw_apps(g, t, c, r, l.app_w, rad),
            ap => g.icon(sq, info(ap).icon, ink),
        }
    }
}

fn draw_apps(g: &mut G, t: &ShellTaskbar, c: &Compositor, r: Rect, w: i32, rad: i32) {
    let th = &c.theme;
    for (i, b) in taskbar::buttons(t, c).iter().enumerate() {
        let q = Rect::new(r.x + i as i32 * w + 1, r.y, w - 2, r.h);
        if !g.sees(q) {
            continue;
        }
        let win = c.get(b.win);
        let focused = taskbar::is_focused(c, b);
        let menu = t.menu.open && t.menu.kind == crate::menu::KIND_TASKBAR && t.menu.target == i as i32;
        if b.count > 0 || t.hover_btn == 1 + i as i32 || menu {
            g.round(q, rad, chip(c, focused || t.hover_btn == 1 + i as i32 || menu));
        }
        let name = if b.pin >= 0 { str0(&t.pins[b.pin as usize].name) } else { win.map_or("", |w| str0(&w.title)) };
        let s = (r.h * 66 / 100).min(q.w - 4);
        let label = t.labels && q.w >= 80;
        let ic = Rect::new(if label { q.x + 8 } else { q.x + (q.w - s) / 2 }, q.y + (q.h - s) / 2 - 1, s, s);
        g.app(ic, name, c.tile_radius(s).min(tile_rad(c)));
        if label {
            let shown = win.map_or(name, |w| str0(&w.title));
            let x = ic.x + s + 8;
            let dim = win.map_or(true, |w| w.flags & WF_MINIMIZED != 0);
            g.text_v(x, q.y + q.h / 2, &fit(Face::Body, TXT, shown, q.x + q.w - 8 - x), if dim { th.text_dim } else { th.text }, Face::Body, TXT);
        }
        if b.count > 0 {
            let (pw, col) = if focused { (14, th.accent) } else { (5, th.text_dim) };
            g.round(Rect::new(q.x + q.w / 2 - pw / 2, q.y + q.h - 3, pw, 3), 1, col);
            if b.count > 1 {
                g.round(Rect::new(q.x + q.w / 2 + pw / 2 + 3, q.y + q.h - 3, 3, 3), 1, col);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::desktop::Desktop;

    fn desk(w: i32, h: i32) -> (Box<Desktop>, Vec<u32>) {
        let (mut d, back) = crate::desktop::tests::desk(w, h);
        d.tick(1000, 9, 41);
        (d, back)
    }
    fn go(d: &mut Desktop, x: i32, y: i32, b: u32) {
        d.pointer(x - d.mx, y - d.my, b);
    }
    fn click(d: &mut Desktop, r: Rect) {
        assert!(!r.is_empty());
        for b in [0, 1, 0] {
            go(d, r.x + r.w / 2, r.y + r.h / 2, b);
        }
    }
    fn set(d: &mut Desktop, k: &'static str, v: &str) {
        d.taskbar.ui.as_deref_mut().unwrap().push(Cmd::Set(k, v.into()));
        d.tick(1000, 9, 41);
    }
    fn cfg(d: &Desktop, k: &str) -> String {
        crate::config::get(&d.be, k)
    }

    #[test]
    fn chips_stay_apart_and_on_screen_in_every_style() {
        let _g = crate::test_lock();
        for (w, h) in [(800, 600), (1024, 768), (1920, 1200)] {
            let (mut d, _b) = desk(w, h);
            for style in ["full", "floating", "split"] {
                for top in ["0", "1"] {
                    set(&mut d, "ui.taskbar.style", style);
                    set(&mut d, "ui.taskbar.top", top);
                    let l = layout(&d.taskbar, &d.comp);
                    let screen = Rect::new(0, 0, d.comp.lw(), d.comp.lh());
                    for (i, s) in l.slots.iter().enumerate() {
                        assert_eq!(s.r.intersect(screen), s.r, "{style} {w}: {:?} on screen", s.ap);
                        assert!(l.bars.iter().any(|b| s.r.intersect(*b) == s.r), "{style} {w}: {:?} in a bar", s.ap);
                        assert!(l.slots[..i].iter().all(|o| !o.r.overlaps(s.r)), "{style} {w}: {:?} overlaps", s.ap);
                    }
                    let free = taskbar::free(&d.comp);
                    assert!(l.bars.iter().all(|b| b.is_empty() || !b.overlaps(free)), "{style} top={top}: windows keep off the bars");
                }
            }
        }
    }

    #[test]
    fn the_dash_opens_searches_and_starts_a_program() {
        let _g = crate::test_lock();
        let (mut d, _b) = desk(1920, 1200);
        let r = slot(&d.taskbar, &d.comp, Ap::Dash);
        click(&mut d, r);
        assert!(d.launcher.open);
        d.render();
        for ch in "calc".chars() {
            d.key(ch as u32, ch as u32, 0, true);
        }
        assert_eq!(str0(&d.launcher.query), "calc");
        d.key(crate::compositor::KEY_ESC, 0, 0, true);
        assert!(d.launcher.open && d.launcher.nq == 0, "the first Esc clears the search");
        d.key(crate::compositor::KEY_ESC, 0, 0, true);
        assert!(!d.launcher.open);
        let n = d.comp.nwin;
        click(&mut d, r);
        for ch in "browser".chars() {
            d.key(ch as u32, ch as u32, 0, true);
        }
        d.key(crate::compositor::KEY_ENTER, 0, 0, true);
        assert!(!d.launcher.open && d.comp.nwin > n, "Enter starts the first hit");
    }

    #[test]
    fn applets_are_placed_moved_and_removed() {
        let _g = crate::test_lock();
        let (mut d, _b) = desk(1920, 1200);
        {
            let u = d.taskbar.ui.as_deref_mut().unwrap();
            assert!(!u.placed(Ap::Night)[0]);
            toggle_place(u, Ap::Night, 0);
        }
        d.tick(1000, 9, 41);
        assert!(!slot(&d.taskbar, &d.comp, Ap::Night).is_empty());
        let before = cfg(&d, "ui.bar.left");
        move_chip(d.taskbar.ui.as_deref_mut().unwrap(), Ap::Workspaces, -1);
        d.tick(1000, 9, 41);
        assert_eq!(cfg(&d, "ui.bar.left"), "workspaces,dash,media,system", "was {before}");
        // across the zones, and it is never in two
        move_chip(d.taskbar.ui.as_deref_mut().unwrap(), Ap::System, 1);
        d.tick(1000, 9, 41);
        assert_eq!(cfg(&d, "ui.bar.left"), "workspaces,dash,media");
        assert!(cfg(&d, "ui.bar.center").starts_with("system,"));
        toggle_place(d.taskbar.ui.as_deref_mut().unwrap(), Ap::System, 0);
        d.tick(1000, 9, 41);
        assert!(slot(&d.taskbar, &d.comp, Ap::System).is_empty());
    }

    #[test]
    fn an_idle_desktop_repaints_nothing() {
        let _g = crate::test_lock();
        let (mut d, _b) = desk(1920, 1200);
        for s in 0..3 {
            d.aw[s].close(); // apps repaint for themselves (Task Manager's graphs)
        }
        for dash in [false, true] {
            if dash {
                toggle_dash(&mut d.taskbar, &mut d.comp, crate::dash::APPS);
            }
            for i in 0..6 {
                d.tick(2000 + i * 500, 9, 41);
                d.render();
            }
            d.tick(5100, 9, 41);
            assert_eq!(d.comp.damage.n, 0, "dash open: {dash}");
        }
    }

    #[test]
    fn a_widget_is_dragged_and_remembered() {
        let _g = crate::test_lock();
        let (mut d, _b) = desk(1920, 1200);
        d.key(b'd' as u32, b'd' as u32, crate::compositor::MOD_SUPER, true); // windows out of the way
        let at = |d: &Desktop| applets::widget_rect(&d.comp, &d.taskbar.ui.as_deref().unwrap().widgets[0]);
        let (r, saved) = (at(&d), cfg(&d, "ui.desktop.widgets"));
        let (x, y) = (r.x + r.w / 2, r.y + r.h / 2);
        go(&mut d, x, y, 0);
        go(&mut d, x, y, 1);
        go(&mut d, x - 300, y + 300, 1);
        go(&mut d, x - 300, y + 300, 0);
        let moved = at(&d);
        assert!((moved.x - (r.x - 300)).abs() < 40 && (moved.y - (r.y + 300)).abs() < 40, "{r:?} -> {moved:?}");
        assert_ne!(cfg(&d, "ui.desktop.widgets"), saved);
        d.tick(5000, 9, 42);
        assert_eq!(at(&d), moved, "reading the config back keeps it there");
    }

    #[test]
    fn theming_changes_the_look_at_once() {
        let _g = crate::test_lock();
        let (mut d, back) = desk(1920, 1200);
        let dark = d.comp.theme.surface;
        d.taskbar.ui.as_deref_mut().unwrap().push(Cmd::Scheme(crate::theme::counterpart(crate::theme::TB_MOCHA, true)));
        d.tick(1000, 9, 41);
        assert!(crate::theme::is_light(d.comp.theme.surface) && !crate::theme::is_light(dark));
        d.render();
        let w = d.comp.get(d.comp.focus).unwrap();
        let (x, y) = (w.rect.x + w.rect.w / 2, w.rect.y + w.rect.h - 20);
        assert!(crate::theme::is_light(back[(y * 1920 + x) as usize]), "an open window's contents follow");
        for page in [crate::dash::APPLETS, crate::dash::THEMING, crate::dash::WALLPAPERS] {
            toggle_dash(&mut d.taskbar, &mut d.comp, page);
            d.tick(1000, 9, 41);
            d.render();
            toggle_dash(&mut d.taskbar, &mut d.comp, page);
            assert!(!d.launcher.open);
        }
    }

    #[test]
    fn quick_settings_fit_small_screens_and_switch_things() {
        let _g = crate::test_lock();
        for (w, h) in [(800, 600), (1920, 1200)] {
            let (mut d, _b) = desk(w, h);
            let r = slot(&d.taskbar, &d.comp, Ap::Clock);
            click(&mut d, r);
            assert_eq!(d.taskbar.flyout, 1);
            let p = taskbar::flyout_rect(&d.taskbar, &d.comp);
            let free = taskbar::free(&d.comp);
            assert_eq!(p.intersect(free), p, "{w}x{h}");
            let find = |d: &Desktop, q: crate::quick::Q| {
                let p = taskbar::flyout_rect(&d.taskbar, &d.comp);
                let r = crate::quick::layout(&d.taskbar, taskbar::free(&d.comp).h - 24).0.into_iter().find(|i| i.0 == q).unwrap().1;
                Rect::new(r.x + p.x, r.y + p.y, r.w, r.h)
            };
            let r = find(&d, crate::quick::Q::Dnd);
            click(&mut d, r);
            assert!(d.notify.dnd);
            let r = find(&d, crate::quick::Q::Vol);
            click(&mut d, r);
            assert!((d.taskbar.volume - 50).abs() <= 1, "{}", d.taskbar.volume);
            let v = find(&d, crate::quick::Q::Vol);
            go(&mut d, v.x + 2, v.y + 5, 0);
            go(&mut d, v.x + 2, v.y + 5, 1);
            go(&mut d, v.x + v.w + 200, v.y - 60, 1);
            assert_eq!(d.taskbar.volume, 100, "the slider follows a drag that leaves it");
            go(&mut d, v.x + v.w + 200, v.y - 60, 0);
            assert!(d.taskbar.ui.as_deref().unwrap().slide.is_none());
        }
    }
}
