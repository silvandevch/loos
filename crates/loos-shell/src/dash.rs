//! The dash: the full-screen start page of the chip bar, over the blurred wallpaper. Four pages: Apps (tiles and
//! search), Applets (what goes in the bar, here and on the desktop), Theming and Wallpapers.
use crate::applets::{self, info, str0, Ap, Tile};
use crate::bar::{self, Cmd, Slide, Ui};
use crate::compositor::*;
use crate::draw::{mix, Rect};
use crate::ffi::Fb;
use crate::gfx::{alpha, chip, chip_rad, contains, fit, inset, mid, tile_rad, width, Face, Icon, G};
use crate::inventory::{ShellInventory, ITEM_APP};
use crate::launcher::{self, ShellLauncher};
use crate::taskbar::{self, ShellTaskbar};
use crate::theme::{self, SCHEMES};
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::ffi::{c_char, c_void};

pub const APPS: i32 = 0;
pub const APPLETS: i32 = 1;
pub const THEMING: i32 = 2;
pub const WALLPAPERS: i32 = 3;

const PICTURES: &str = "/home/user/Pictures";
const MAX_PICS: usize = 24;
/// Bigger files are listed without a preview: decoding one takes too long between two frames.
const PIC_PREVIEW_MAX: u64 = 6 << 20;

struct Pic {
    name: String,
    size: u64,
    /// Preview of `THUMB`; empty: none (yet).
    px: Vec<u32>,
    tried: bool,
}
const THUMB: (i32, i32) = (320, 200);

#[derive(Default)]
pub struct Dash {
    pub page: i32,
    pub scroll: i32,
    /// Keyboard selection among the launchable tiles, -1 none.
    pub sel: i32,
    /// Previews of the drawn wallpapers, and the look they were made for.
    walls: Vec<Vec<u32>>,
    walls_key: u32,
    pics: Vec<Pic>,
    pics_read: bool,
}
impl Dash {
    pub fn show(&mut self, page: i32) {
        self.page = page;
        self.scroll = 0;
        self.sel = -1;
        self.pics_read = false;
    }
}

// ---------------------------------------------------------------- the settings on the Theming page

enum Ctl {
    /// Mode Light | Dark: switches to the palette's counterpart.
    Mode,
    Accent,
    /// A key and its choices: label, value.
    Seg(&'static str, &'static [(&'static str, &'static str)]),
    Slider(&'static str, i32, i32, &'static str),
    Switch(&'static str),
    /// A key, step, lowest, highest.
    Step(&'static str, i32, i32, i32),
}
struct Row {
    title: &'static str,
    ctl: Ctl,
}
const fn row(title: &'static str, ctl: Ctl) -> Row {
    Row { title, ctl }
}
const GROUPS: &[(&str, &[Row])] = &[
    ("Color scheme", &[row("Mode", Ctl::Mode), row("Accent", Ctl::Accent), row("Tint surfaces with the accent", Ctl::Slider("ui.tint", 0, 100, "%"))]),
    ("General", &[
        row("Corners", Ctl::Seg("ui.radius", &[("Sharp", "0"), ("Medium", "8"), ("Round", "14")])),
        row("Opacity", Ctl::Slider("ui.opacity", 40, 100, "%")),
        row("Blur", Ctl::Switch("ui.blur")),
        row("App icons", Ctl::Seg("ui.icons", &[("Rounded", "0"), ("Circle", "1"), ("Square", "2")])),
        row("Window shadows", Ctl::Slider("ui.shadow", 0, 150, "%")),
        row("Less motion", Ctl::Switch("ui.reduce_motion")),
    ]),
    ("Bar", &[
        row("Style", Ctl::Seg("ui.taskbar.style", &[("Full", "full"), ("Floating", "floating"), ("Bar + dock", "split"), ("Classic", "classic")])),
        row("Swap top and bottom", Ctl::Switch("ui.taskbar.top")),
        row("Size", Ctl::Seg("ui.taskbar.size", &[("Small", "0"), ("Medium", "1"), ("Large", "2")])),
        row("Window titles in the dock", Ctl::Switch("ui.taskbar.labels")),
    ]),
    ("Dash", &[row("Columns", Ctl::Step("ui.dash.columns", 1, 3, 10)), row("Desktop icons", Ctl::Switch("desktop.icons"))]),
    ("Fonts", &[row("Monospace", Ctl::Seg("ui.mono", &[("None", "0"), ("Mixed", "1"), ("All", "2")]))]),
    ("World clocks", &[row("This clock is ahead of UTC by", Ctl::Step("clock.zone", 30, -720, 840))]),
];
/// The accents offered, in the order of the palette's rainbow.
const ACCENTS: [u32; 10] =
    [0xFFF9_E2AF, 0xFFA6_E3A1, 0xFF74_C7EC, 0xFFB4_BEFE, 0xFFCB_A6F7, 0xFFF2_CDCD, 0xFFFA_B387, 0xFFF3_8BA8, 0xFF89_B4FA, 0xFF94_E2D5];
const WALLS: [(i32, &str); 5] = [(5, "Lines"), (0, "Glow"), (2, "Aurora"), (1, "Gradient"), (3, "Solid")];

const HEAD: i32 = 46;
const ROW: i32 = 60;

// ---------------------------------------------------------------- layout

/// What is at a place on the page.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum What {
    Page(i32),
    Search,
    Applet(Ap),
    App(i32),
    /// An applet on the Applets page, and its three placement buttons (bar, dash, desktop).
    Info(Ap),
    Place(Ap, usize),
    Panel,
    /// Group heading, settings row, and the parts of its control.
    Heading(usize),
    Row(usize, usize),
    Opt(usize, usize, usize),
    Scheme(usize),
    Wall(usize),
    Pic(usize),
    Credit,
}

struct Frame {
    /// Content column: x and width.
    x: i32,
    w: i32,
    top: i32,
    /// The scrolling part.
    view: Rect,
    cols: i32,
    tile: i32,
}
const TGAP: i32 = 16;
/// Height of a palette's card.
const CARD: i32 = 140;

fn frame(u: &Ui, c: &Compositor) -> Frame {
    let f = taskbar::free(c);
    let w = (f.w - 48).min(1380);
    let cols = if u.columns > 0 { u.columns } else { (w / 200).clamp(3, 8) };
    let tile = (w - (cols - 1) * TGAP) / cols;
    // a big screen leaves room around the page, a small one uses all of it
    let edge = if f.h >= 800 { f.h * 12 / 100 } else { 14 };
    let top = f.y + edge;
    let y = top + 45 + 30;
    Frame { x: f.x + (f.w - w) / 2, w, top, view: Rect::new(f.x, y, f.w, f.y + f.h - edge - y), cols, tile }
}

fn inv(l: &ShellLauncher) -> Option<&ShellInventory> {
    // SAFETY: the inventory is a field of the desktop that owns the launcher.
    unsafe { l.inv.as_ref() }
}

/// The switch between two pages: name and icon of the other one, only the icon of the current one.
fn page_label(p: i32) -> (&'static str, Icon) {
    match p {
        APPS => ("Apps", Icon::Tiles),
        APPLETS => ("Applets", Icon::Layers),
        THEMING => ("Theming", Icon::Palette),
        _ => ("Wallpapers", Icon::Pictures),
    }
}
fn page_w(p: i32, page: i32) -> i32 {
    if p == page { 45 } else { 14 + 18 + 9 + width(Face::Body, 15, page_label(p).0) + 16 }
}

/// Everything on the current page: what, where (already scrolled), and the height of the scrolling part.
fn items(t: &ShellTaskbar, c: &Compositor) -> (Vec<(What, Rect)>, i32) {
    let (Some(u), Some(l)) = (t.ui.as_deref(), taskbar::start_ref(t)) else { return (Vec::new(), 0) };
    let f = frame(u, c);
    let mut v = Vec::new();
    let page = u.dash.page;
    match page {
        APPS | APPLETS => {
            let a = page_w(APPS, page);
            v.push((What::Page(APPS), Rect::new(f.x, f.top, a, 45)));
            v.push((What::Page(APPLETS), Rect::new(f.x + a, f.top, page_w(APPLETS, page), 45)));
            let w = (f.w - 2 * (184 + 24)).clamp(140, 405);
            if page == APPS {
                v.push((What::Search, Rect::new(f.x + (f.w - w) / 2, f.top, w, 45)));
            }
            v.push((What::Page(THEMING), Rect::new(f.x + f.w - 45, f.top, 45, 45)));
        }
        _ => {
            v.push((What::Page(APPS), Rect::new(f.x, f.top, 45, 45)));
            let (a, b) = (page_w(WALLPAPERS, page), page_w(THEMING, page));
            v.push((What::Page(WALLPAPERS), Rect::new(f.x + f.w - a - b, f.top, a, 45)));
            v.push((What::Page(THEMING), Rect::new(f.x + f.w - b, f.top, b, 45)));
        }
    }
    let y0 = f.view.y - u.dash.scroll;
    let cell = |col: i32, rw: i32, units: i32, h: i32| Rect::new(f.x + col * (f.tile + TGAP), y0 + rw * (h + TGAP), units * f.tile + (units - 1) * TGAP, h);
    let height = match page {
        APPS => {
            let mut what = Vec::new();
            if l.nq > 0 {
                what.extend(l.hit[..l.nhit.max(0) as usize].iter().map(|&i| What::App(i)));
            } else if let Some(inv) = inv(l) {
                let mut apps = (0..inv.n).filter(|&i| inv.item[i as usize].kind == ITEM_APP);
                for tile in &u.tiles {
                    match *tile {
                        Tile::Applet(ap) => what.push(What::Applet(ap)),
                        Tile::Apps(n) => what.extend(apps.by_ref().take(if n == 0 { usize::MAX } else { n as usize }).map(What::App)),
                    }
                }
            }
            let units: Vec<i32> = what.iter().map(|w| if let What::Applet(ap) = w { info(*ap).units } else { 1 }).collect();
            let (at, rows) = applets::pack(&units, f.cols);
            for (i, w) in what.into_iter().enumerate() {
                v.push((w, cell(at[i].0, at[i].1, units[i].min(f.cols), f.tile)));
            }
            rows * (f.tile + TGAP) - TGAP
        }
        APPLETS => {
            let h = f.tile;
            for (i, a) in applets::ALL.iter().enumerate() {
                let i = i as i32;
                let r = cell(i % f.cols, i / f.cols, 1, h);
                v.push((What::Info(a.ap), r));
                let can = [a.zone.is_some(), a.units > 0, a.units > 0];
                let n = can.iter().filter(|&&b| b).count() as i32;
                let (s, mut x) = (30, 0);
                for (k, _) in can.iter().enumerate().filter(|(_, &b)| b) {
                    v.push((What::Place(a.ap, k), Rect::new(r.x + (r.w - n * s) / 2 + x, r.y + r.h * 86 / 100 - s / 2, s, s)));
                    x += s;
                }
            }
            (applets::ALL.len() as i32 + f.cols - 1) / f.cols * (h + TGAP) - TGAP
        }
        THEMING => {
            let sc = if f.w >= 1100 { 2 } else { 1 };
            let cw = if f.w >= 700 { 216 } else { 150 };
            let pw = f.w - sc * (cw + TGAP);
            let start = v.len();
            v.push((What::Panel, Rect::new(0, 0, 0, 0)));
            let pad = if pw > 800 { 56 } else { 24 };
            let (px, inner) = (f.x + pad, pw - 2 * pad);
            let mut y = y0 + 36 + 50; // under the page's title
            for (gi, (_, rows)) in GROUPS.iter().enumerate() {
                v.push((What::Heading(gi), Rect::new(px, y, inner, HEAD)));
                y += HEAD;
                for (ri, rw) in rows.iter().enumerate() {
                    let r = Rect::new(px, y, inner, ROW);
                    v.push((What::Row(gi, ri), r));
                    options(gi, ri, rw, r, &mut v);
                    y += ROW;
                }
                y += 18;
            }
            v.push((What::Credit, Rect::new(px, y, inner, 24)));
            y += 24 + 20;
            let h = y - y0;
            v[start].1 = Rect::new(f.x, y0, pw, h);
            for i in 0..SCHEMES.len() {
                let (col, rw) = (i as i32 % sc, i as i32 / sc);
                v.push((What::Scheme(i), Rect::new(f.x + pw + TGAP + col * (cw + TGAP), y0 + rw * (CARD + TGAP), cw, CARD)));
            }
            h.max((SCHEMES.len() as i32 + sc - 1) / sc * (CARD + TGAP) - TGAP)
        }
        _ => {
            let cols = (f.w / 300).clamp(2, 5);
            let w = (f.w - (cols - 1) * TGAP) / cols;
            let h = w * THUMB.1 / THUMB.0 + 40;
            let n = WALLS.len() + u.dash.pics.len();
            for i in 0..n {
                let r = Rect::new(f.x + (i as i32 % cols) * (w + TGAP), y0 + (i as i32 / cols) * (h + TGAP), w, h);
                v.push((if i < WALLS.len() { What::Wall(i) } else { What::Pic(i - WALLS.len()) }, r));
            }
            (n as i32 + cols - 1) / cols * (h + TGAP) - TGAP
        }
    };
    (v, height)
}

/// The clickable parts of a settings row, right-aligned in it.
fn options(gi: usize, ri: usize, rw: &Row, r: Rect, v: &mut Vec<(What, Rect)>) {
    let right = r.x + r.w - 24;
    let cy = r.y + r.h / 2;
    let mut seg = |names: &mut dyn Iterator<Item = &'static str>| {
        let ws: Vec<i32> = names.map(|n| width(Face::Body, 14, n) + 26).collect();
        let mut x = right - ws.iter().sum::<i32>() - 3;
        for (i, w) in ws.into_iter().enumerate() {
            v.push((What::Opt(gi, ri, i), Rect::new(x, cy - 16, w, 32)));
            x += w;
        }
    };
    match &rw.ctl {
        Ctl::Mode => seg(&mut ["Light", "Dark"].into_iter()),
        Ctl::Seg(_, o) => seg(&mut o.iter().map(|o| o.0)),
        Ctl::Accent => {
            for i in 0..ACCENTS.len() {
                v.push((What::Opt(gi, ri, i), Rect::new(right - (ACCENTS.len() - i) as i32 * 32 + 6, cy - 13, 26, 26)));
            }
        }
        Ctl::Slider(..) => v.push((What::Opt(gi, ri, 0), Rect::new(right - 60 - 200, cy - 9, 200, 18))),
        Ctl::Switch(_) => v.push((What::Opt(gi, ri, 0), Rect::new(right - 46, cy - 13, 46, 26))),
        Ctl::Step(..) => {
            v.push((What::Opt(gi, ri, 0), Rect::new(right - 138, cy - 16, 32, 32)));
            v.push((What::Opt(gi, ri, 1), Rect::new(right - 32, cy - 16, 32, 32)));
        }
    }
}

fn in_view(w: What) -> bool {
    !matches!(w, What::Page(_) | What::Search)
}
fn clamp_scroll(u: &mut Ui, c: &Compositor, height: i32) {
    let view = frame(u, c).view.h;
    u.dash.scroll = u.dash.scroll.clamp(0, (height - view).max(0));
}

/// The scrollbar's track and thumb, when the page is longer than the view.
fn bar_rects(u: &Ui, c: &Compositor, height: i32) -> Option<(Rect, Rect)> {
    let f = frame(u, c);
    if height <= f.view.h {
        return None;
    }
    let track = Rect::new((f.x + f.w + 8).min(f.view.x + f.view.w - 12), f.view.y, 8, f.view.h);
    let h = (track.h * f.view.h / height).max(40);
    Some((track, Rect::new(track.x, track.y + (track.h - h) * u.dash.scroll / (height - f.view.h), track.w, h)))
}

// ---------------------------------------------------------------- input

fn opt_cmd(u: &Ui, dark: bool, gi: usize, ri: usize, i: usize) -> Option<Cmd> {
    let be = u.be();
    Some(match &GROUPS[gi].1[ri].ctl {
        Ctl::Mode => {
            if (i == 0) != dark {
                return None; // already in that mode
            }
            Cmd::Scheme(theme::counterpart(base(u), i == 0))
        }
        Ctl::Accent => {
            let mut h = [0u8; 8];
            theme::format_hex(ACCENTS[i], &mut h);
            Cmd::Set("ui.accent_hex", str0(&h).into())
        }
        Ctl::Seg(k, o) => Cmd::Set(k, o[i].1.into()),
        Ctl::Switch(k) => Cmd::Set(k, if crate::config::boolean(be, k) { "0" } else { "1" }.into()),
        Ctl::Step(k, by, lo, hi) => {
            let v = crate::config::int(be, k);
            // below the lowest number of columns lies "automatic"
            let auto = *k == "ui.dash.columns";
            let n = if auto && v == 0 { if i == 1 { *lo } else { return None } } else { v + if i == 1 { *by } else { -by } };
            Cmd::Set(k, format!("{}", if auto && n < *lo { 0 } else { n.clamp(*lo, *hi) }))
        }
        Ctl::Slider(..) => return None,
    })
}
fn base(u: &Ui) -> i32 {
    let b = crate::config::get(u.be(), "ui.base");
    theme::BASE_NAMES.iter().position(|n| &n[..n.len() - 1] == b.as_bytes()).unwrap_or(0) as i32
}

/// Mouse while the dash is open (outside the bar). It takes everything.
pub fn mouse(t: &mut ShellTaskbar, c: &mut Compositor, x: i32, y: i32, button: i32, down: bool) -> bool {
    let (v, height) = items(t, c);
    let dark = !theme::is_light(c.theme.surface);
    let Some(u) = t.ui.as_deref() else { return true };
    let view = frame(u, c).view;
    let quiet = |w: What| matches!(w, What::Panel | What::Heading(_) | What::Row(..) | What::Credit);
    let found = v.iter().rev().find(|(w, r)| {
        let slider = matches!(w, What::Opt(g, i, _) if matches!(GROUPS[*g].1[*i].ctl, Ctl::Slider(..)));
        let r = if slider { Rect::new(r.x - 6, r.y - 10, r.w + 12, r.h + 20) } else { *r };
        contains(r, x, y) && (!in_view(*w) || contains(view, x, y))
    });
    let found = found.copied();
    let scroll = bar_rects(u, c, height).filter(|(tr, _)| contains(Rect::new(tr.x - 8, tr.y, tr.w + 16, tr.h), x, y));
    if !down {
        if let Some(u) = t.ui.as_deref_mut() {
            bar::set_hot(u, c, found.filter(|(w, _)| !quiet(*w)).map_or(Rect::new(0, 0, 0, 0), |f| f.1.intersect(if in_view(f.0) { view } else { f.1 })));
        }
        return true;
    }
    if button == 2 {
        if let Some((What::Applet(ap), _)) = found {
            bar::open_tile_menu(t, c, ap, x, y, false);
        }
        return true;
    }
    if button != 1 {
        return true;
    }
    if let Some((_, thumb)) = scroll {
        // a click in the track pages toward it
        if let Some(u) = t.ui.as_deref_mut() {
            u.dash.scroll += if y < thumb.y { -view.h } else if y >= thumb.y + thumb.h { view.h } else { 0 };
            clamp_scroll(u, c, height);
        }
        c.damage_all();
        return true;
    }
    let Some((what, r)) = found else {
        if v.iter().all(|(_, r)| !contains(*r, x, y)) {
            bar::close_panels(t, c); // the empty backdrop
        }
        return true;
    };
    let muted_click = if let What::Applet(ap) = what { applets::click(t, ap, r, x, y) } else { None };
    let Some(u) = t.ui.as_deref_mut() else { return true };
    match what {
        What::Page(p) => {
            u.dash.show(p);
            c.damage_all();
        }
        What::Applet(ap) => {
            if let Some(sl) = applets::slider_hit(ap, r, x, y) {
                bar::start_slide(u, Slide::Applet(ap), sl, x);
            } else if let Some(cmd) = muted_click {
                // tiles that open something give way to it; switches stay
                let opens = matches!(&cmd, Cmd::Launch(s) if !s.starts_with("act:")) || matches!(cmd, Cmd::Flyout(_) | Cmd::Keys | Cmd::Power);
                u.push(cmd);
                if opens {
                    bar::close_panels(t, c);
                }
            }
        }
        What::App(i) => launch(t, c, i),
        What::Place(ap, k) => bar::toggle_place(u, ap, k),
        What::Opt(g, i, k) => {
            if let Ctl::Slider(key, lo, hi, _) = GROUPS[g].1[i].ctl {
                bar::start_slide(u, Slide::Key(key, lo, hi), r, x);
            } else if let Some(cmd) = opt_cmd(u, dark, g, i, k) {
                u.push(cmd);
            }
        }
        What::Scheme(i) => u.push(Cmd::Scheme(SCHEMES[i].base)),
        What::Wall(i) => u.push(Cmd::Set("ui.wallpaper", format!("{}", WALLS[i].0))),
        What::Pic(i) => {
            let p = format!("{PICTURES}/{}", u.dash.pics[i].name);
            u.push(Cmd::Picture(p));
        }
        _ => {}
    }
    true
}

fn launch(t: &mut ShellTaskbar, c: &mut Compositor, i: i32) {
    let target = taskbar::start_ref(t).and_then(inv).and_then(|v| v.item.get(i as usize)).map(|it| String::from(str0(&it.target)));
    if let (Some(target), Some(u)) = (target, t.ui.as_deref_mut()) {
        u.push(Cmd::Launch(target));
    }
    bar::close_panels(t, c);
}

/// Keys while the dash is open. Typing goes to the search box (the desktop passes the characters on).
pub fn key(t: &mut ShellTaskbar, c: &mut Compositor, key: u32, mods: u32) -> bool {
    let (v, height) = items(t, c);
    let run: Vec<(What, Rect)> = v.iter().filter(|(w, _)| matches!(w, What::App(_))).copied().collect();
    let Some(l) = taskbar::start(t) else { return false };
    let (query, plain) = (l.nq > 0, mods & (MOD_CTRL | MOD_ALT | MOD_SUPER) == 0);
    let Some(u) = t.ui.as_deref_mut() else { return false };
    let view = frame(u, c).view;
    let n = run.len() as i32;
    let sel = u.dash.sel;
    match key {
        KEY_ESC if query => {
            launcher::open(l); // clears the search
            u.dash.sel = -1;
        }
        KEY_ESC => bar::close_panels(t, c),
        KEY_ENTER => match run.get(if query { sel.max(0) } else { sel } as usize) {
            Some(&(What::App(i), _)) => launch(t, c, i),
            _ if query => {
                launcher::key(l, key, mods); // a sum: its value goes to the clipboard
            }
            _ => {}
        },
        KEY_PGDN | KEY_PGUP | KEY_HOME | KEY_END => {
            u.dash.scroll = match key {
                KEY_PGDN => u.dash.scroll + view.h,
                KEY_PGUP => u.dash.scroll - view.h,
                KEY_HOME => 0,
                _ => i32::MAX / 2,
            };
            clamp_scroll(u, c, height);
        }
        KEY_TAB => u.dash.show((u.dash.page + if mods & MOD_SHIFT != 0 { 3 } else { 1 }) % 4),
        KEY_LEFT | KEY_RIGHT | KEY_UP | KEY_DOWN if u.dash.page == APPS && n > 0 => {
            u.dash.sel = match key {
                _ if sel < 0 => 0,
                KEY_LEFT => (sel + n - 1) % n,
                KEY_RIGHT => (sel + 1) % n,
                _ => {
                    // the nearest tile in the next row that way
                    let from = run[sel.min(n - 1) as usize].1;
                    let down = key == KEY_DOWN;
                    let far = |r: &Rect| ((r.y - from.y).abs(), (r.x - from.x).abs());
                    (0..n).filter(|&i| { let r = run[i as usize].1; if down { r.y > from.y } else { r.y < from.y } }).min_by_key(|&i| far(&run[i as usize].1)).unwrap_or(sel)
                }
            };
            let r = run[u.dash.sel as usize].1;
            if r.y < view.y {
                u.dash.scroll -= view.y - r.y;
            } else if r.y + r.h > view.y + view.h {
                u.dash.scroll += r.y + r.h - view.y - view.h;
            }
        }
        KEY_LEFT | KEY_RIGHT | KEY_UP | KEY_DOWN => {
            u.dash.scroll += if key == KEY_UP { -80 } else if key == KEY_DOWN { 80 } else { 0 };
            clamp_scroll(u, c, height);
        }
        KEY_BACKSPACE => {
            launcher::key(l, key, mods);
            u.dash.sel = -1;
        }
        k if plain && (32..127).contains(&k) => {
            if u.dash.page != APPS {
                u.dash.show(APPS);
            }
            u.dash.sel = -1;
            u.dash.scroll = 0;
        }
        _ => {}
    }
    c.damage_all();
    true
}

/// Prepares what drawing needs: the wallpaper previews for the current colours, and one picture preview per call.
pub fn tick(t: &mut ShellTaskbar, c: &mut Compositor) {
    if !taskbar::start_open(t) || t.style == bar::CLASSIC {
        return;
    }
    let Some(u) = t.ui.as_deref_mut() else { return };
    if u.dash.page != WALLPAPERS {
        return;
    }
    let th = &c.theme;
    let mut key = 17u32;
    for v in [th.desktop, th.surface_hi, th.accent, c.style.glow_pct as u32] {
        key = (key ^ v).wrapping_mul(16_777_619);
    }
    if u.dash.walls.is_empty() || u.dash.walls_key != key {
        u.dash.walls_key = key;
        let (w, h) = THUMB;
        u.dash.walls = WALLS
            .iter()
            .map(|&(style, _)| {
                let mut px = alloc::vec![0u32; (w * h) as usize];
                let mut fb = Fb { px: px.as_mut_ptr(), w, h, stride: w, scale: 100 };
                wallpaper_into(c, style, &mut fb, w, h, Rect::new(0, 0, w, h));
                px
            })
            .collect();
        c.damage_all();
    }
    // SAFETY: the backend outlives the taskbar; copied out so the pictures can be filled in while it is used.
    let be = unsafe { &*u.be };
    if !u.dash.pics_read {
        u.dash.pics_read = true;
        let mut list = alloc::vec![crate::backend::FsEntry::EMPTY; 128];
        let n = be.fs_list(format!("{PICTURES}\0").as_ptr() as *const c_char, list.as_mut_ptr() as *mut c_void, list.len() as i32);
        let old = core::mem::take(&mut u.dash.pics);
        let ext = |s: &str| s.rsplit('.').next().is_some_and(|e| ["png", "jpg", "jpeg", "bmp"].iter().any(|k| e.eq_ignore_ascii_case(k)));
        u.dash.pics = list[..n.clamp(0, 128) as usize]
            .iter()
            .filter(|e| !e.is_dir && ext(str0(&e.name)))
            .take(MAX_PICS)
            .map(|e| Pic { name: str0(&e.name).into(), size: e.size, px: Vec::new(), tried: false })
            .collect();
        for p in u.dash.pics.iter_mut() {
            if let Some(o) = old.iter().find(|o| o.name == p.name && o.size == p.size && !o.px.is_empty()) {
                p.px = o.px.clone();
                p.tried = true;
            }
        }
        c.damage_all();
        return;
    }
    if let Some(p) = u.dash.pics.iter_mut().find(|p| !p.tried) {
        p.tried = true;
        if (1..=PIC_PREVIEW_MAX).contains(&p.size) {
            let mut buf = alloc::vec![0u8; p.size as usize];
            let n = be.fs_read(format!("{PICTURES}/{}\0", p.name).as_ptr() as *const c_char, buf.as_mut_ptr() as *mut c_char, buf.len());
            buf.truncate(n.max(0) as usize);
            if let Ok(img) = crate::image::decode(&buf) {
                p.px = crate::image::fit(&img, THUMB.0, THUMB.1, 0, c.theme.desktop);
                c.damage_all();
            }
        }
    }
}

// ---------------------------------------------------------------- drawing

/// The dash's backdrop and page, under the bar.
pub fn draw(t: &ShellTaskbar, c: &Compositor, fb: *mut Fb, clip: Rect) {
    if !taskbar::start_open(t) {
        return;
    }
    let (Some(u), Some(l), Some(mut g)) = (t.ui.as_deref(), taskbar::start_ref(t), G::new(c, fb, clip)) else { return };
    let g = &mut g;
    let th = &c.theme;
    let screen = Rect::new(0, 0, c.lw(), c.lh());
    // windows never show through: it is the blurred wallpaper, or a flat colour without blur
    let veil = mix(th.desktop, 0xFF00_0000, if theme::is_light(th.desktop) { 0 } else { 50 });
    if c.frost.as_deref().is_some_and(|f| f.ready()) {
        g.panel(screen, 0, alpha(veil, 105), true);
    } else {
        g.fill(screen, veil | 0xFF00_0000);
    }
    let (v, height) = items(t, c);
    let f = frame(u, c);
    let rad = chip_rad(c);
    let mut nth = -1;
    for &(w, r) in &v {
        if matches!(w, What::App(_)) {
            nth += 1;
        }
        let area = if in_view(w) { f.view } else { Rect::new(f.x, f.top, f.w, 45) };
        if !r.intersect(area).overlaps(clip) {
            continue;
        }
        let hot = !u.hot.is_empty() && u.hot == r.intersect(if in_view(w) { area } else { r });
        let sel = nth == if l.nq > 0 { u.dash.sel.max(0) } else { u.dash.sel };
        g.within(area, |g| draw_item(g, t, c, u, l, w, r, hot, sel, rad));
    }
    if let Some((_, thumb)) = bar_rects(u, c, height) {
        g.round(thumb, 4, alpha(th.text, 70));
    }
    if u.dash.page == APPS && l.nq > 0 && l.nhit == 0 && launcher::answer(l).is_none() {
        g.text_mid(f.x + f.w / 2, f.view.y + 60, "Nothing found", th.text_dim, Face::Mono, 16);
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_item(g: &mut G, t: &ShellTaskbar, c: &Compositor, u: &Ui, l: &ShellLauncher, w: What, r: Rect, hot: bool, sel: bool, rad: i32) {
    let th = &c.theme;
    let (cx, cy) = (r.x + r.w / 2, r.y + r.h / 2);
    let page = u.dash.page;
    match w {
        What::Page(p) => {
            let on = p == page;
            // on its own a page is one button; beside its neighbour they share a track, drawn by the first
            let lone = if page < THEMING { p >= THEMING } else { p < THEMING };
            let ink = th.text;
            if lone {
                g.round(r, rad, chip(c, hot));
                return g.icon(mid(r, 20), if p == APPS { Icon::Grid } else { Icon::Brush }, ink);
            }
            let other = [APPLETS, APPS, WALLPAPERS, THEMING][p as usize];
            if p == APPS || p == WALLPAPERS {
                g.round(Rect::new(r.x, r.y, r.w + page_w(other, page), r.h), rad, th.surface_hi);
            }
            if on || hot {
                g.round(r, rad, if on { th.border } else { mix(th.surface_hi, th.border, 110) });
            }
            let (label, icon) = page_label(p);
            if on {
                g.icon(mid(r, 20), icon, ink);
            } else {
                g.icon(Rect::new(r.x + 14, cy - 9, 18, 18), icon, ink);
                g.text_v(r.x + 41, cy, label, ink, Face::Body, 15);
            }
        }
        What::Search => {
            g.round(r, rad + 2, chip(c, hot));
            if l.nq > 0 {
                g.border(r, rad + 2, th.accent);
            }
            g.icon(Rect::new(r.x + 14, cy - 9, 18, 18), Icon::Search, th.text_dim);
            let q = str0(&l.query);
            let x = r.x + 44;
            if q.is_empty() {
                g.text_v(x, cy, "Type to search...", th.text_dim, Face::Body, 16);
            } else {
                let ans = launcher::answer(l).map(|a| format!("= {a}"));
                let aw = ans.as_ref().map_or(0, |a| width(Face::Mono, 14, a) + 14);
                g.text_v(x, cy, &fit(Face::Mono, 14, q, r.w - 58 - aw), th.text, Face::Mono, 14);
                let tw = width(Face::Mono, 14, q);
                if tw < r.w - 58 - aw {
                    g.fill(Rect::new(x + tw + 2, cy - 9, 2, 18), th.accent);
                }
                if let Some(a) = ans {
                    g.text_v(r.x + r.w - aw, cy, &a, th.accent, Face::Mono, 14);
                }
            }
        }
        What::Applet(ap) => applets::tile(g, c, t, ap, r, hot, false),
        What::App(i) => {
            let name = inv(l).and_then(|v| v.item.get(i as usize)).map_or("", |it| str0(&it.name));
            applets::app_tile(g, c, r, name, hot, sel);
        }
        What::Info(ap) => {
            let a = info(ap);
            g.round(r, tile_rad(c), c.panel_color());
            g.border(r, tile_rad(c), mix(th.surface, th.border, 150));
            let s = r.h * 27 / 100;
            g.icon(Rect::new(cx - s / 2, r.y + r.h * 26 / 100, s, s), a.icon, th.text);
            g.text_mid(cx, r.y + r.h * 66 / 100, a.name, th.text, Face::Body, (r.h * 8 / 100).max(13));
        }
        What::Place(ap, k) => {
            let on = u.placed(ap)[k];
            if hot {
                g.round(r, rad.min(9), th.surface_hi);
            }
            g.icon(mid(r, 18), [Icon::InBar, Icon::InDash, Icon::OnDesktop][k], if on { th.accent } else { mix(th.surface, th.text_dim, 130) });
        }
        What::Panel => {
            g.round(r, tile_rad(c), c.panel_color());
            g.border(r, tile_rad(c), mix(th.border, th.accent, 120));
            g.text_v(r.x + if r.w > 800 { 56 } else { 24 }, r.y + 52, "Theming", th.text, Face::Mono, 27);
        }
        What::Heading(i) => g.text_v(r.x, r.y + 24, GROUPS[i].0, th.text, Face::Mono, 16),
        What::Row(gi, ri) => {
            // the group is one rounded card: every row draws the whole of it, clipped to itself
            let n = GROUPS[gi].1.len() as i32;
            let card = Rect::new(r.x, r.y - ri as i32 * ROW, r.w, n * ROW);
            g.within(r, |g| {
                g.round(card, rad + 4, th.surface_hi);
                if ri > 0 {
                    g.fill(Rect::new(r.x, r.y, r.w, 1), th.surface);
                }
            });
            let row = &GROUPS[gi].1[ri];
            g.text_v(r.x + 26, cy, row.title, th.text, Face::Body, 15);
            let right = r.x + r.w - 24;
            match &row.ctl {
                Ctl::Slider(k, _, _, unit) => {
                    let s = format!("{}{unit}", crate::config::int(u.be(), k));
                    g.text_v(right - width(Face::Mono, 13, &s), cy, &s, th.text_dim, Face::Mono, 13);
                }
                Ctl::Step(k, ..) => {
                    let v = crate::config::int(u.be(), k);
                    let s = if *k == "clock.zone" { format!("{}{}:{:02}", if v < 0 { "-" } else { "+" }, v.abs() / 60, v.abs() % 60) } else if v == 0 { "Auto".into() } else { format!("{v}") };
                    g.text_mid(right - 69, cy, &s, th.text, Face::Mono, 14);
                }
                Ctl::Mode | Ctl::Seg(..) => {
                    // the dark inset behind the choices
                    let mut o = Vec::new();
                    options(gi, ri, row, r, &mut o);
                    let (a, b) = (o[0].1, o[o.len() - 1].1);
                    g.round(Rect::new(a.x - 3, a.y - 3, b.x + b.w - a.x + 6, a.h + 6), rad + 2, th.surface);
                }
                _ => {}
            }
        }
        What::Opt(gi, ri, i) => {
            let be = u.be();
            let seg = |g: &mut G, name: &str, on: bool| {
                if on || hot {
                    g.round(r, rad, if on { th.accent } else { th.surface_hi });
                }
                g.text_mid(cx, cy, name, if on { th.accent_text } else { th.text }, Face::Body, 14);
            };
            match &GROUPS[gi].1[ri].ctl {
                Ctl::Mode => seg(g, ["Light", "Dark"][i], (i == 0) == theme::is_light(th.surface)),
                Ctl::Seg(k, o) => seg(g, o[i].0, crate::config::get(be, k) == o[i].1 || (o[i].1 == "8" && crate::config::get(be, k) == "-1")),
                Ctl::Accent => {
                    if th.accent == ACCENTS[i] {
                        g.round(Rect::new(r.x - 3, r.y - 3, r.w + 6, r.h + 6), 16, th.text);
                        g.round(Rect::new(r.x - 1, r.y - 1, r.w + 2, r.h + 2), 14, th.surface_hi);
                    }
                    g.round(if hot { r } else { inset(r, 1) }, r.w / 2, ACCENTS[i]);
                }
                Ctl::Slider(k, lo, hi, _) => g.slider(r, (crate::config::int(be, k) - lo) * 100 / (hi - lo), th.accent, th.border),
                Ctl::Switch(k) => g.switch(r, crate::config::boolean(be, k), th),
                Ctl::Step(..) => {
                    g.round(r, rad, if hot { th.border } else { th.surface });
                    g.icon(mid(r, 14), if i == 0 { Icon::Minus } else { Icon::Plus }, th.text);
                }
            }
        }
        What::Credit => g.text_v(r.x + 4, cy, &fit(Face::Body, 12, CREDIT, r.w - 8), th.text_dim, Face::Body, 12),
        What::Scheme(i) => {
            let s = &SCHEMES[i];
            let on = base(u) == s.base;
            // the card wears the palette it stands for
            let p = theme::resolve(&theme::ThemeSpec { base: s.base, accent: s.accent, ..theme::ThemeSpec::EMPTY });
            let tr = tile_rad(c).min(24);
            g.round(r, tr, p.surface);
            g.border(r, tr, if on { th.accent } else if hot { th.text_dim } else { p.border });
            g.text_mid(cx, r.y + r.h * 33 / 100, &fit(Face::Body, 15, s.name, r.w - 20), p.text, Face::Body, 15);
            let w = s.dots.len() as i32 * 27 + 13;
            let chip = Rect::new(cx - w / 2, r.y + r.h * 65 / 100 - 21, w, 42);
            g.round(chip, rad, p.surface_hi);
            for (k, d) in s.dots.iter().enumerate() {
                g.round(Rect::new(chip.x + 10 + k as i32 * 27, chip.y + 11, 20, 20), 10, *d);
            }
        }
        What::Wall(_) | What::Pic(_) => {
            let (name, px, on) = match w {
                What::Wall(i) => (WALLS[i].1, u.dash.walls.get(i), c.style.wallpaper == WALLS[i].0),
                What::Pic(i) => {
                    let p = &u.dash.pics[i];
                    let cur = c.style.wallpaper == 4 && crate::config::get(u.be(), "ui.wallpaper_image").strip_prefix(PICTURES).is_some_and(|s| s.trim_start_matches('/') == p.name);
                    (p.name.as_str(), Some(&p.px).filter(|p| !p.is_empty()), cur)
                }
                _ => return,
            };
            let tr = tile_rad(c).min(20);
            g.round(r, tr, if hot { th.surface_hi } else { c.panel_color() });
            let pic = Rect::new(r.x + 6, r.y + 6, r.w - 12, r.h - 40);
            match px {
                Some(px) => g.image(pic, (tr - 5).max(0), px, THUMB.0, THUMB.1),
                None => {
                    g.round(pic, (tr - 5).max(0), th.surface_hi);
                    g.icon(mid(pic, 40), Icon::Pictures, th.text_dim);
                }
            }
            g.border(r, tr, if on { th.accent } else { th.border });
            g.text_mid(cx, r.y + r.h - 18, &fit(Face::Body, 13, name, r.w - 20), if on { th.accent } else { th.text }, Face::Body, 13);
        }
    }
}

/// Shown on the Theming page and in Settings > Looks.
pub const CREDIT: &str = "Desktop design inspired by Caffyne (caffyne.org). Drawn from scratch for LoOS.";
