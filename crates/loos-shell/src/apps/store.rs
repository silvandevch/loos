//! LoOS Store: the graphical app shelf.
//!
//! Three panes: a luminous source rail, an editorial card grid, and a large detail panel that
//! makes the selected app the hero. The catalog, filters and install transaction live in
//! `loos-store`; this module owns pixels, pointer handling and the local library file.
//!
//! Nothing is listed or installed here without a real source behind it: every Install goes through
//! [`crate::pkgd`], which downloads, verifies, installs and adds the app to Start. Everything listed
//! comes from the sources' own live indexes, a page at a time as the list is scrolled. The compiled-in
//! shelf holds LoOS's own apps, and is what Discover shows until the sources answer.
#![allow(clippy::missing_safety_doc, missing_docs)]

use super::{cs, BeHost, MOD_CTRL};
use crate::draw::{mix, Rect, Theme};
use crate::ffi::{self};
use crate::font::ShellFont;
use crate::font_data;
use crate::pkgd::{now_unix, Pkgd, RemoteHit};
use crate::work::{self, Job};
use loos_pkgd::catalog::Origin;
use crate::ui::{self, UiCtx};
use alloc::boxed::Box;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::ffi::{c_char, c_void};
use loos_store::{CatalogApp, Category, Source, Store, View, CATALOG};

const SEARCH_PLACEHOLDER: &str = "Search apps, publishers, categories";

const RAIL: i32 = 208;
const RAIL_SMALL: i32 = 176;
const PAD: i32 = 24;
const CARD_H: i32 = 112;
const CARD_GAP: i32 = 14;
const TOAST_MS: u32 = 3600;
/// So many rows a list has at most: every one is kept. A search finds the others.
const MOST: usize = 5000;

/// A page of apps: the copy of the package service that asked for it, the apps, whether there are more, and what went wrong.
type Listed = (Pkgd, Vec<RemoteHit>, bool, Vec<String>);

/// Store window state.
pub struct StoreUi {
    be: BeHost,
    /// Catalog, filters and install transaction.
    pub model: Store,
    /// Toast message.
    status: String,
    /// When the toast expires.
    status_until: u32,
    /// What the desktop should open: a built-in's name or a program's path (taken by `loos_store_take_launch`).
    launch: String,
    /// Last clicked result and its timestamp (double-click).
    last_click: i32,
    last_click_ms: u32,
    /// Sidebar and card-grid scroll offsets.
    rail_scroll: i32,
    grid_scroll: i32,
    /// Package daemon.
    pkg: Box<Pkgd>,
    /// A standalone refresh was requested from the Updates page.
    pkg_refresh: bool,
    pkg_refresh_at: u32,
    /// Why the last refresh failed.
    pkg_trouble: String,
    /// Rows of the live views: search results, a source's own listing, or the installed apps.
    hits: Vec<RemoteHit>,
    /// Source for the active live view.
    live_source: Origin,
    /// A remote listing waiting to run (query).
    remote_job: Option<String>,
    remote_job_at: u32,
    /// The next page of the list, and whether there is one.
    page: usize,
    more: bool,
    /// Sources a search has still to ask for this page: what each finds shows at once.
    asks: Vec<Origin>,
    /// When to look after running installers.
    jobs_at: u32,
    /// The install waiting to run (source, id), and the earliest frame to start it.
    job: Option<(Origin, String)>,
    job_at: u32,
    /// An app to remove.
    removal: Option<String>,
    /// The refresh, install or removal under way: it works on a copy of `pkg`, which takes its place at the end.
    work: Option<Job<(Pkgd, Result<String, String>)>>,
    /// The listing under way, and the copy of `pkg` that has the indexes it fetched.
    listing: Option<Job<Listed>>,
    /// Why a source has nothing to show.
    trouble: String,
    /// Set when apps were installed or removed, so the desktop rebuilds Start.
    apps_changed: bool,
    apt_sel: usize,
    apt_scroll: i32,
}

/// A created Store. `be` is the desktop backend (files + config).
#[no_mangle]
pub extern "C" fn loos_store_new(be: *const c_void) -> *mut StoreUi {
    // The daemon reads /etc/apt/sources.list and the ownership DB; it never fetches until asked.
    let mut s = StoreUi {
        be: BeHost(be),
        model: Store::new(),
        status: String::new(),
        status_until: 0,
        launch: String::new(),
        last_click: -1,
        last_click_ms: 0,
        rail_scroll: 0,
        grid_scroll: 0,
        pkg: Box::new(Pkgd::new(be)),
        pkg_refresh: false,
        pkg_refresh_at: 0,
        pkg_trouble: String::new(),
        hits: Vec::new(),
        live_source: Origin::Ubuntu,
        remote_job: None,
        remote_job_at: 0,
        page: 0,
        more: false,
        asks: Vec::new(),
        jobs_at: 0,
        job: None,
        job_at: 0,
        removal: None,
        work: None,
        listing: None,
        trouble: String::new(),
        apps_changed: false,
        apt_sel: 0,
        apt_scroll: 0,
    };
    s.sync_library();
    s.refresh_live(0);
    Box::into_raw(Box::new(s))
}

/// True while work is queued (the desktop keeps the window redrawing).
#[no_mangle]
pub unsafe extern "C" fn loos_store_busy(app: *const c_void) -> bool {
    unsafe { (app as *const StoreUi).as_ref() }.is_some_and(|s| s.job.is_some() || s.remote_job.is_some() || s.pkg_refresh || s.removal.is_some() || s.listing.is_some())
}

/// Copies a pending built-in launch target and clears it. Returns false when nothing is pending.
#[no_mangle]
pub unsafe extern "C" fn loos_store_take_launch(app: *mut c_void, out: *mut c_char, cap: usize) -> bool {
    let Some(s) = (unsafe { (app as *mut StoreUi).as_mut() }) else { return false };
    let target = core::mem::take(&mut s.launch);
    // (Half a path is another path.)
    if target.is_empty() || out.is_null() || target.len() >= cap {
        return false;
    }
    let n = target.len();
    // SAFETY: the caller provides `cap` bytes.
    unsafe { core::ptr::copy_nonoverlapping(target.as_ptr(), out as *mut u8, n) };
    // SAFETY: as above; n < cap.
    unsafe { *out.add(n) = 0 };
    true
}

/// True once after apps were installed or removed.
pub(crate) unsafe fn take_apps_changed(app: *mut c_void) -> bool {
    unsafe { (app as *mut StoreUi).as_mut() }.is_some_and(|s| core::mem::take(&mut s.apps_changed))
}

#[no_mangle]
pub unsafe extern "C" fn loos_store_frame(app: *mut c_void, u: *mut UiCtx, w: i32, h: i32) {
    // SAFETY: app is a StoreUi from loos_store_new; u is live for this frame.
    let (s, u) = unsafe { (&mut *(app as *mut StoreUi), u) };
    frame(s, u, w, h);
}

impl StoreUi {
    /// Marks the shelf cards whose app is on this machine.
    fn sync_library(&mut self) {
        for (i, a) in CATALOG.iter().enumerate() {
            if !a.preinstalled {
                self.model.set_installed(i, self.pkg.is_installed(a.package));
            }
        }
    }

    fn set_launch(&mut self, target: &str) {
        self.launch = target.into();
    }

    fn toast(&mut self, msg: String, now: u32) {
        self.status = msg;
        self.status_until = now.wrapping_add(TOAST_MS);
    }

    /// The search, or nothing if it is too short for one.
    fn query(&self) -> String {
        let q = String::from_utf8_lossy(self.model.query_bytes()).trim().to_string();
        if q.len() < 2 { String::new() } else { q }
    }

    /// The sources the view shows.
    fn sources(&self) -> Vec<Origin> {
        let search = !self.query().is_empty();
        match self.model.view {
            View::Discover => match self.model.source {
                Some(Source::Loos) => Vec::new(),
                // (Without a search Winget is in alphabetical order, which is nothing to discover, and Ubuntu's index is a
                // 20 MB download. Both have a page of their own.)
                Some(Source::Windows) => if search { alloc::vec![Origin::Winget, Origin::Chocolatey] } else { alloc::vec![Origin::Chocolatey] },
                Some(Source::Linux) => if search { alloc::vec![Origin::Flathub, Origin::Snap, Origin::Ubuntu] } else { alloc::vec![Origin::Flathub, Origin::Snap] },
                _ if search => alloc::vec![Origin::Winget, Origin::Flathub, Origin::Chocolatey, Origin::Snap, Origin::Ubuntu],
                _ => alloc::vec![Origin::Chocolatey, Origin::Flathub, Origin::Snap],
            },
            View::Ubuntu => alloc::vec![Origin::Ubuntu],
            View::Snap => alloc::vec![Origin::Snap],
            View::Flathub => alloc::vec![Origin::Flathub],
            View::Winget => alloc::vec![Origin::Winget],
            View::Chocolatey => alloc::vec![Origin::Chocolatey],
            View::Installed | View::Updates => Vec::new(),
        }
    }

    /// Refills the live rows for the active view, filters and query.
    fn refresh_live(&mut self, now: u32) {
        let q = self.query();
        self.hits.clear();
        self.trouble.clear();
        self.remote_job = None;
        self.listing = None;
        self.apt_sel = 0;
        self.apt_scroll = 0;
        (self.page, self.more) = (0, false);
        self.asks.clear();
        self.live_source = self.sources().first().copied().unwrap_or(Origin::Loos);
        let what = match self.model.view {
            View::Discover => {
                // The shelf is there at once; the sources answer a moment later.
                let m = &self.model;
                self.hits = CATALOG.iter().filter(|a| m.source.is_none_or(|s| s == a.source) && m.category.is_none_or(|c| c == a.category) && loos_store::model::matches(a, q.as_bytes())).map(shelf_hit).collect();
                "the sources"
            }
            View::Installed => {
                let q = q.to_ascii_lowercase();
                self.hits = CATALOG.iter().filter(|a| a.preinstalled).map(shelf_hit).chain(self.pkg.installed_apps()).filter(|h| h.name.to_ascii_lowercase().contains(&q)).collect();
                return;
            }
            View::Ubuntu if !self.pkg.ready() => {
                if !self.pkg_refresh && self.pkg_trouble.is_empty() {
                    // Whoever comes here wants the index. (Once: a mirror that fails is asked again from Updates.)
                    self.pkg_refresh = true;
                    self.pkg_refresh_at = now;
                    self.toast("Fetching Ubuntu's package index (20 MB)...".into(), now);
                }
                return;
            }
            View::Updates => "the sources of your apps",
            View::Winget if self.pkg.winget_apps() == 0 => "Winget: its index is 20 MB",
            _ => self.live_source.label(),
        };
        if self.live_source == Origin::Loos && self.model.view != View::Updates {
            return;
        }
        // Not at every letter: a moment after the last one.
        if self.live_source != Origin::Ubuntu {
            self.toast(format!("Contacting {what}..."), now);
        }
        self.remote_job_at = now.wrapping_add(if q.is_empty() { 150 } else { 700 });
        self.remote_job = Some(q);
    }

    /// Starts what is due and takes in what is done. True if there is something new to show.
    fn poll(&mut self, now: u32) -> bool {
        let mut news = false;
        if self.work.is_none() {
            let copy = || (*self.pkg).clone();
            if self.pkg_refresh && now >= self.pkg_refresh_at {
                let mut pkg = copy();
                self.work = Some(work::start("store index", true, move |_| {
                    let r = pkg.refresh(work::inside(now_unix));
                    (pkg, r)
                }));
            } else if let Some((origin, id)) = self.job.clone().filter(|_| now >= self.job_at) {
                // Downloads, verifies and installs; the launcher and Start entry are pkgd's job.
                let mut pkg = copy();
                self.work = Some(work::start("store install", true, move |_| {
                    let at = work::inside(now_unix);
                    let r = match origin {
                        Origin::Ubuntu => pkg.install(&id, at),
                        Origin::Snap => pkg.install_snap(&id, at),
                        Origin::Winget => pkg.install_winget(&id, at),
                        Origin::Chocolatey => pkg.install_chocolatey(&id, at),
                        Origin::Flathub => pkg.install_flathub(&id, at),
                        Origin::Loos => Err(String::new()),
                    };
                    (pkg, r)
                }));
            } else if let Some(key) = self.removal.clone() {
                let mut pkg = copy();
                self.work = Some(work::start("store removal", true, move |_| {
                    let r = pkg.remove(&key);
                    (pkg, r)
                }));
            }
        }
        if self.work.is_some() {
            self.status_until = self.status_until.max(now.wrapping_add(500)); // what it is about stays on screen
        }
        if let Some((pkg, r)) = self.work.as_ref().and_then(Job::take) {
            self.work = None;
            let winget = self.pkg.take_winget();
            *self.pkg = pkg;
            self.pkg.keep_winget(winget);
            let refreshed = core::mem::take(&mut self.pkg_refresh);
            if !refreshed {
                (self.job, self.removal) = (None, None);
                // An installer or uninstaller has to run now.
                if let Some(setup) = self.pkg.take_setup().filter(|_| r.is_ok()) {
                    self.set_launch(&setup);
                }
                // A failed install can still have left dependencies behind.
                self.apps_changed = true;
                self.sync_library();
            }
            if refreshed {
                self.pkg_trouble = r.as_ref().err().cloned().unwrap_or_default();
            }
            self.toast(r.unwrap_or_else(|e| e), now);
            if refreshed || self.model.view == View::Installed {
                self.refresh_live(now);
            }
            news = true;
        }
        // An installer that ran leaves an app; an uninstaller takes one away.
        if self.work.is_none() && self.pkg.has_jobs() && now.wrapping_sub(self.jobs_at) as i32 >= 0 {
            self.jobs_at = now.wrapping_add(700);
            if let Some(r) = self.pkg.check_jobs() {
                self.apps_changed = true;
                self.toast(r.unwrap_or_else(|e| e), now);
                self.sync_library();
                if self.model.view == View::Installed {
                    self.refresh_live(now);
                }
                news = true;
            }
        }
        if now >= self.remote_job_at {
            if self.remote_job.take().is_some() {
                self.list();
            }
        }
        if let Some((mut pkg, found, more, trouble)) = self.listing.as_ref().and_then(Job::take) {
            self.listing = None;
            self.pkg.keep_winget(pkg.take_winget());
            // What the sources have takes the place of the shelf; without an answer that stays.
            if self.page == 0 && !found.is_empty() && self.model.view == View::Discover && self.query().is_empty() {
                self.hits.clear();
            }
            let had = self.hits.len();
            for h in found {
                // (Snap's categories overlap, and lists move while one reads them.)
                // The source knows more about an app than the shelf does.
                match self.hits.iter_mut().find(|o| o.origin == h.origin && o.id == h.id) {
                    Some(o) if o.version.is_empty() && !h.version.is_empty() => {
                        let (summary, description) = (core::mem::take(&mut o.summary), core::mem::take(&mut o.description));
                        *o = h;
                        if o.summary.is_empty() {
                            (o.summary, o.description) = (summary, description);
                        }
                    }
                    Some(_) => {}
                    None => self.hits.push(h),
                }
            }
            self.sort_hits();
            // (A failure of one source is no news while others still answer.)
            if !trouble.is_empty() {
                self.trouble = trouble.join("\n");
            }
            if !self.asks.is_empty() {
                self.more |= more;
                self.ask();
                return true;
            }
            let more = more || core::mem::take(&mut self.more);
            self.page += 1;
            // A page with nothing new is followed by another, but not for ever.
            self.more = more && (self.hits.len() > had || self.page < 20) && self.hits.len() < MOST;
            if let Some(t) = trouble.into_iter().next() {
                self.toast(t, now);
            } else if self.hits.is_empty() && self.model.view != View::Updates {
                let q = self.query();
                self.toast(format!("No results{}", if q.is_empty() { String::new() } else { format!(" for \"{q}\"") }), now);
            }
            news = true;
        }
        news
    }

    /// Fetches the next page: one of every source the view shows, mixed; in a search one source after the other, the
    /// quick ones first.
    fn list(&mut self) {
        self.trouble.clear();
        self.more = false;
        self.asks = self.sources();
        if !self.query().is_empty() {
            self.asks.sort_by_key(|o| [Origin::Flathub, Origin::Snap, Origin::Chocolatey, Origin::Winget].iter().position(|q| q == o).unwrap_or(4));
        }
        self.ask();
    }

    fn ask(&mut self) {
        let mut pkg = (*self.pkg).clone();
        let q = self.query();
        let sources: Vec<Origin> = if q.is_empty() { core::mem::take(&mut self.asks) } else { self.asks.drain(..self.asks.len().min(1)).collect() };
        let (category, page, updates) = (self.model.category.map(Category::id), self.page, self.model.view == View::Updates);
        self.listing = Some(work::start("store listing", true, move |c| {
            let (mut lists, mut more, mut trouble) = (Vec::new(), false, Vec::new());
            if updates {
                match pkg.updates() {
                    Ok(l) => lists.push(l.into_iter()),
                    Err(why) => trouble.push(why),
                }
            }
            for origin in sources.into_iter().take_while(|_| !c.cancelled()) {
                match pkg.browse(origin, &q, category, page) {
                    Ok((l, m)) => {
                        lists.push(l.into_iter());
                        more |= m;
                    }
                    Err(why) => trouble.push(why),
                }
            }
            let mut found = Vec::new();
            loop {
                let row: Vec<RemoteHit> = lists.iter_mut().filter_map(Iterator::next).collect();
                if row.is_empty() {
                    break;
                }
                found.extend(row);
            }
            (pkg, found, more, trouble)
        }));
    }

    /// In a search, what is called like that comes first, whatever source it is from. The chosen app stays chosen.
    fn sort_hits(&mut self) {
        let plain = |s: &str| s.chars().filter(|c| c.is_alphanumeric()).flat_map(char::to_lowercase).collect::<String>();
        let q = plain(&self.query());
        if q.is_empty() {
            return;
        }
        let chosen = self.hits.get(self.apt_sel).filter(|_| self.apt_sel > 0).map(|h| (h.origin, h.id.clone()));
        self.hits.sort_by_cached_key(|h| {
            let n = plain(&h.name);
            if n == q || plain(&h.id) == q || h.id.rsplit('.').next().is_some_and(|i| plain(i) == q) { 0 } else if n.starts_with(&q) { 1 } else if n.contains(&q) { 2 } else { 3 }
        });
        self.apt_sel = chosen.and_then(|(o, id)| self.hits.iter().position(|h| h.origin == o && h.id == id)).unwrap_or(0);
    }

    /// The end of the list is near: the next page.
    fn want_more(&mut self, now: u32) {
        if self.more && self.listing.is_none() && self.remote_job.is_none() {
            self.more = false;
            self.remote_job = Some(self.query());
            self.remote_job_at = now;
        }
    }

    fn remove_app(&mut self, key: &str, now: u32) {
        if self.job.is_none() && self.removal.is_none() && !self.pkg_refresh {
            self.removal = Some(key.into());
            self.toast("Removing...".into(), now);
        }
    }
}

/// Goes on with the Store's work. True if its window has something new to show.
pub(crate) fn poll(app: *mut c_void, now: u32) -> bool {
    // SAFETY: the desktop's Store, or null.
    unsafe { (app as *mut StoreUi).as_mut() }.is_some_and(|s| s.poll(now))
}

/// A shelf entry as a live row: which source delivers it, under what id.
fn shelf_hit(a: &CatalogApp) -> RemoteHit {
    let (origin, id) = shelf_source(a);
    RemoteHit {
        origin,
        id: id.into(),
        name: a.name.into(),
        publisher: a.publisher.into(),
        version: if a.preinstalled { a.version.into() } else { String::new() },
        summary: a.summary.into(),
        description: a.description.into(),
        category: a.category.label().into(),
    }
}

fn shelf_source(a: &CatalogApp) -> (Origin, &'static str) {
    if a.preinstalled {
        (Origin::Loos, a.launch.unwrap_or(a.package))
    } else if let Some(n) = a.package.strip_prefix("snap:") {
        (Origin::Snap, n)
    } else if a.source == Source::Windows {
        (Origin::Winget, a.package)
    } else {
        (Origin::Ubuntu, a.package)
    }
}

/// The package daemon's name for an app (snaps are prefixed: their names collide with apt's).
fn key_of(origin: Origin, id: &str) -> String {
    match origin {
        Origin::Snap => format!("snap:{id}"),
        Origin::Chocolatey => format!("choco:{id}"),
        _ => id.into(),
    }
}

// ------------------------------------------------------------------ small drawing helpers

fn tm(ui: &UiCtx) -> Theme {
    // SAFETY: the theme outlives the frame.
    unsafe { *ui.theme }
}

fn fill(ui: &UiCtx, r: Rect, c: u32, rad: i32) {
    // SAFETY: live framebuffer.
    unsafe { ffi::fb_fill_round(ui.fb, ui.clip, r, rad, c) }
}

fn fill_rect(ui: &UiCtx, r: Rect, c: u32) {
    // SAFETY: live framebuffer.
    unsafe { ffi::fb_fill(ui.fb, ui.clip, r, c) }
}

fn stroke(ui: &UiCtx, r: Rect, rad: i32, thick: i32, c: u32) {
    // SAFETY: live framebuffer.
    unsafe { ffi::fb_stroke_round(ui.fb, ui.clip, r, rad, thick, c) }
}

fn glow(ui: &UiCtx, cx: i32, cy: i32, radius: i32, c: u32, strength: i32) {
    // SAFETY: live framebuffer.
    unsafe { ffi::fb_radial_glow(ui.fb, ui.clip, cx, cy, radius, c, strength) }
}

fn dot(ui: &UiCtx, cx: i32, cy: i32, rad: i32, c: u32) {
    // SAFETY: live framebuffer.
    unsafe { ffi::fb_fill_circle(ui.fb, ui.clip, cx, cy, rad, c) }
}

fn face(size: i32, bold: bool) -> ShellFont {
    let f = if bold { core::ptr::addr_of!(font_data::loos_font_semibold) } else { core::ptr::addr_of!(font_data::loos_font_regular) };
    ShellFont { face: f, size }
}

fn txt(ui: &UiCtx, x: i32, y: i32, s: &str, c: u32, size: i32, bold: bool) -> i32 {
    // SAFETY: NUL-terminated text; live framebuffer.
    unsafe { ffi::fb_text_ex(ui.fb, ui.clip, x, y, cs(s).as_ptr(), c, face(size, bold)) }
}

fn tw(s: &str, size: i32, bold: bool) -> i32 {
    // SAFETY: NUL-terminated text.
    unsafe { ffi::shell_text_width_ex(cs(s).as_ptr(), face(size, bold)) }
}

fn ellipsize(s: &str, max_px: i32, size: i32, bold: bool) -> String {
    if tw(s, size, bold) <= max_px {
        return s.to_string();
    }
    let mut out = String::new();
    for ch in s.chars() {
        let mut trial = out.clone();
        trial.push(ch);
        if tw(&trial, size, bold) + tw("...", size, bold) > max_px {
            break;
        }
        out = trial;
    }
    out.push_str("...");
    out
}

fn monogram(name: &str) -> String {
    match name.chars().find(|c| c.is_ascii_alphanumeric()) {
        Some(c) => c.to_ascii_uppercase().to_string(),
        None => "?".into(),
    }
}

fn badge(ui: &UiCtx, x: i32, y: i32, label: &str, fg: u32, bg: u32) -> i32 {
    let w = tw(label, 10, true) + 16;
    fill(ui, Rect::new(x, y, w, 20), bg, 10);
    txt(ui, x + 8, y + 4, label, fg, 10, true);
    w
}

fn tile(ui: &UiCtx, r: Rect, label: &str, base: u32, mono_size: i32, rad: i32) {
    fill(ui, r, mix(base, 0xFF00_0000, 24), rad);
    // A soft gloss and a thin rim keep the monogram from looking like a flat swatch.
    dot(ui, r.x + r.w / 3, r.y + r.h / 3, r.w / 3, 0x22FF_FFFF);
    stroke(ui, r, rad, 1, mix(base, 0xFFFF_FFFF, 100));
    let w = tw(label, mono_size, true);
    txt(ui, r.x + (r.w - w) / 2, r.y + (r.h - mono_size) / 2 + mono_size / 8, label, 0xFFFF_FFFF, mono_size, true);
    dot(ui, r.x + r.w - 8, r.y + r.h - 8, 3, mix(base, 0xFFFF_FFFF, 150));
}

fn nav_icon(ui: &UiCtx, r: Rect, kind: usize, c: u32) {
    let (cx, cy) = (r.x + r.w / 2, r.y + r.h / 2);
    match kind {
        0 => {
            // Discover: a four-tile shelf.
            for (dx, dy) in [(-4, -4), (2, -4), (-4, 2), (2, 2)] {
                fill(ui, Rect::new(cx + dx - 2, cy + dy - 2, 4, 4), c, 1);
            }
        }
        1 => {
            // Library: a small checked card.
            stroke(ui, Rect::new(cx - 6, cy - 5, 12, 10), 3, 1, c);
            fill(ui, Rect::new(cx - 3, cy + 2, 3, 1), c, 0);
            fill(ui, Rect::new(cx + 0, cy + 1, 1, 2), c, 0);
            fill(ui, Rect::new(cx + 1, cy + 0, 3, 1), c, 0);
        }
        _ => {
            // Updates: a small orbit with a settled dot.
            stroke(ui, Rect::new(cx - 6, cy - 6, 12, 12), 6, 1, c);
            dot(ui, cx, cy, 2, c);
        }
    }
}

// ------------------------------------------------------------------ the frame

fn frame(s: &mut StoreUi, u: *mut UiCtx, w: i32, h: i32) {
    // SAFETY: the caller provides a live ui context for this frame.
    let ui = unsafe { &mut *u };
    let t = tm(ui);
    let now = ui.now_ms;

    s.poll(now);

    // Layout. The detail panel folds away on narrow windows; the search stacks below the title.
    let rail = if w < 900 { RAIL_SMALL } else { RAIL };
    let details_w = if w >= 980 { 300 } else if w >= 840 { 264 } else { 0 };
    let grid_x = rail + PAD;
    let grid_w = (w - grid_x - PAD - if details_w > 0 { details_w + PAD } else { 0 }).max(210);
    let cols = ((grid_w + CARD_GAP) / 274).clamp(1, 4);
    let card_w = (grid_w - (cols - 1) * CARD_GAP) / cols;
    let stacked = grid_w < 430;
    let head_h = if stacked { 136 } else { 100 };
    let search_w = if stacked { grid_w } else { (grid_w * 55 / 100).clamp(220, 320) };
    let search = Rect::new(grid_x + grid_w - search_w, if stacked { 82 } else { 26 }, search_w, 38);
    let grid_view = Rect::new(grid_x, head_h, grid_w, (h - head_h - PAD).max(40));
    let detail = if details_w > 0 { Some(Rect::new(w - PAD - details_w, 0, details_w, h)) } else { None };

    let placeholder = if s.model.view.is_live() || s.model.view == View::Installed {
        alloc::format!("Search {}", s.model.view.title())
    } else {
        SEARCH_PLACEHOLDER.to_string()
    };
    let tf = ui::textfield_id(placeholder.as_bytes(), search);
    if ui::take_key(ui, b'f' as u32, MOD_CTRL) {
        ui.focus = tf;
    }

    // Canvas: a quiet night gradient, then a single aurora on the rail and one behind the hero.
    fill_rect(ui, Rect::new(0, 0, w, h), t.surface);
    // SAFETY: live framebuffer.
    unsafe { ffi::fb_gradient_v(ui.fb, ui.clip, Rect::new(0, 0, w, h), mix(t.surface, t.desktop, 42), t.desktop) };

    sidebar(s, ui, rail, h, now);
    header(s, ui, t, grid_x, grid_w, head_h, search, tf, &placeholder, now);
    apt_grid(s, ui, t, grid_view, cols, card_w, tf, ui.now_ms);
    if let Some(d) = detail {
        apt_details(s, ui, t, d);
    }
    toast(s, ui, t, grid_view, now);
}

fn sidebar(s: &mut StoreUi, ui: &mut UiCtx, rail: i32, h: i32, now: u32) {
    let t = tm(ui);
    fill_rect(ui, Rect::new(0, 0, rail, h), mix(t.desktop, t.surface, 105));
    // SAFETY: live framebuffer.
    unsafe { ffi::fb_vline(ui.fb, ui.clip, rail, 0, h, mix(t.border, t.accent, 20)) };
    glow(ui, rail - 10, 112, 210, t.accent, 22);
    glow(ui, 18, h - 100, 150, Source::Windows.color(), 18);
    glow(ui, 10, 300, 130, Source::Loos.color(), 12);

    let saved = ui::clip_push(ui, Rect::new(0, 0, rail, h - 4));

    // Brand.
    let logo = Rect::new(20, 22, 40, 40);
    glow(ui, logo.x + 20, logo.y + 20, 48, t.accent, 60);
    fill(ui, logo, t.accent, 12);
    stroke(ui, logo, 12, 1, mix(t.accent, 0xFFFF_FFFF, 120));
    let lw = tw("L", 23, true);
    txt(ui, logo.x + (logo.w - lw) / 2, logo.y + 8, "L", 0xFFFF_FFFF, 23, true);
    dot(ui, logo.x + logo.w - 10, logo.y + logo.h - 10, 4, mix(t.accent, 0xFFFF_FFFF, 170));
    txt(ui, 72, 25, "LoOS Store", t.text, 18, true);
    txt(ui, 72, 48, "Four worlds. One shelf.", t.text_dim, 11, false);

    // Views.
    let mut y = 96;
    for (i, (v, label)) in [
        (View::Discover, "Discover"),
        (View::Installed, "Your library"),
        (View::Ubuntu, "Ubuntu packages"),
        (View::Snap, "Snap Store"),
        (View::Flathub, "Flathub"),
        (View::Winget, "Winget"),
        (View::Chocolatey, "Chocolatey"),
        (View::Updates, "Updates"),
    ]
    .into_iter()
    .enumerate()
    {
        let r = Rect::new(12, y, rail - 24, 36);
        let sel = s.model.view == v;
        let hot = ui::hovered(ui, r);
        if sel {
            fill(ui, r, mix(t.surface_hi, t.accent, 52), 9);
            fill(ui, Rect::new(r.x, r.y + 8, 3, 20), t.accent, 2);
        } else if hot {
            fill(ui, r, mix(t.surface, t.surface_hi, 140), 9);
        }
        let ink = if sel { t.text } else { t.text_dim };
        nav_icon(ui, Rect::new(r.x + 12, r.y + 9, 18, 18), i, if sel { t.accent } else { t.text_dim });
        txt(ui, r.x + 40, r.y + 10, label, ink, 13, sel);
        let count = match v {
            View::Discover => 0,
            View::Installed => s.model.installed_count().max(CATALOG.iter().filter(|a| a.preinstalled).count() + s.pkg.installed_apps().count()),
            View::Ubuntu => s.pkg.packages(),
            View::Winget if s.pkg.winget_apps() > 0 => s.pkg.winget_apps(),
            View::Snap | View::Flathub | View::Winget | View::Chocolatey => {
                if s.model.view == v { s.hits.len() } else { 0 }
            }
            View::Updates => 0,
        };
        let cs_ = match count {
            0 => String::new(),
            n if n >= 10_000 => format!("{}k", n / 1000),
            n => format!("{n}"),
        };
        let cw = tw(&cs_, 11, false);
        txt(ui, r.x + r.w - 10 - cw, r.y + 11, &cs_, t.text_dim, 11, false);
        if hot && ui.pressed && !ui.consumed_click {
            // What was searched in the sources is seldom what one looks for among one's own apps.
            if matches!(v, View::Installed | View::Updates) {
                s.model.set_query(b"");
            }
            s.model.set_view(v);
            s.refresh_live(now);
            ui.consumed_click = true;
        }
        y += 32;
    }

    // Sources.
    y += 4;
    txt(ui, 22, y, "Sources", t.text_dim, 11, false);
    y += 18;
    let mut rows: [(Option<Source>, &str); 4] = [(None, "All apps"), (Some(Source::Loos), "LoOS"), (Some(Source::Windows), "Windows"), (Some(Source::Linux), "Linux")];
    for (src, label) in rows.iter_mut() {
        let r = Rect::new(12, y, rail - 24, 24);
        let sel = s.model.source == *src;
        let hot = ui::hovered(ui, r);
        if sel {
            fill(ui, r, mix(t.surface_hi, if let Some(x) = src { x.color() } else { t.accent }, 36), 7);
        } else if hot {
            fill(ui, r, mix(t.surface, t.surface_hi, 150), 7);
        }
        let col = src.map_or(t.text_dim, |x| x.color());
        dot(ui, r.x + 12, r.y + 12, 3, if sel { col } else { mix(col, t.surface, 90) });
        txt(ui, r.x + 24, r.y + 4, label, if sel { t.text } else { t.text_dim }, 12, sel);
        if hot && ui.pressed && !ui.consumed_click {
            s.model.set_source(*src);
            s.model.set_view(View::Discover);
            s.refresh_live(now);
            ui.consumed_click = true;
        }
        y += 24;
    }

    // Categories.
    y += 8;
    txt(ui, 22, y, "Categories", t.text_dim, 11, false);
    y += 18;
    for cat in Category::ALL {
        let r = Rect::new(12, y, rail - 24, 23);
        let sel = s.model.category == Some(cat);
        let hot = ui::hovered(ui, r);
        if sel {
            fill(ui, r, mix(t.surface_hi, t.accent, 34), 7);
        } else if hot {
            fill(ui, r, mix(t.surface, t.surface_hi, 150), 7);
        }
        txt(ui, r.x + 10, r.y + 3, cat.label(), if sel { t.text } else { t.text_dim }, 12, sel);
        if hot && ui.pressed && !ui.consumed_click {
            s.model.set_category(if sel { None } else { Some(cat) });
            if matches!(s.model.view, View::Installed | View::Updates) {
                s.model.set_view(View::Discover);
            }
            s.refresh_live(now);
            ui.consumed_click = true;
        }
        y += 22;
    }

    // Local-only promise: sits under the categories on short windows, pinned to the foot on tall ones.
    y += 10;
    let card_y = if h >= 700 { h - 72 } else { y };
    let card = Rect::new(14, card_y, rail - 28, 56);
    fill(ui, card, mix(t.surface_hi, t.success, 22), 11);
    stroke(ui, card, 11, 1, mix(t.border, t.success, 45));
    dot(ui, card.x + 16, card.y + 18, 4, t.success);
    txt(ui, card.x + 27, card.y + 11, "Local only", t.text, 12, true);
    txt(ui, card.x + 12, card.y + 32, "No account. No telemetry.", t.text_dim, 10, false);
    ui::clip_pop(ui, saved);
    // The rail can scroll on very short windows; the scrollbar only appears when it must.
    let content_h = if h >= 700 { h } else { 670 };
    ui::vscroll(ui, b"store-rail", Rect::new(0, 0, rail, h), content_h, &mut s.rail_scroll);
}

fn header(s: &mut StoreUi, ui: &mut UiCtx, t: Theme, x: i32, w: i32, head_h: i32, search: Rect, tf: u32, placeholder: &str, now: u32) {
    let _ = now;
    glow(ui, x + 50, 10, 170, t.accent, 14);
    let title = s.model.view.title();
    txt(ui, x, 24, title, t.text, 30, true);
    let q_empty = s.model.query_bytes().is_empty();
    let kind = s.model.category.map_or(String::new(), |c| format!("{}: ", c.label()));
    let sub = kind + &match s.model.view {
        View::Updates => "Windows apps from Winget and Chocolatey that have a newer version.".to_string(),
        View::Installed => "Installed apps are also in Start.".to_string(),
        View::Ubuntu if s.pkg.packages() == 0 => "Every program of Ubuntu.".to_string(),
        View::Ubuntu => format!("{} signed packages, {} installed.", s.pkg.packages(), s.pkg.installed_count()),
        _ if !q_empty => format!("{}{} results. Nothing is installed until you ask.", s.hits.len(), if s.more { "+" } else { "" }),
        View::Discover if s.model.source == Some(Source::Loos) => "The apps LoOS comes with.".to_string(),
        View::Discover => "Popular now on Chocolatey, Flathub and Snap. Search looks through every source.".to_string(),
        View::Snap => "Featured by the Snap Store, then category by category.".to_string(),
        View::Flathub => "All of Flathub, the most installed first.".to_string(),
        View::Chocolatey => "All of Chocolatey, the most downloaded first.".to_string(),
        View::Winget => match s.pkg.winget_apps() {
            0 => "All of Microsoft's Winget catalogue.".to_string(),
            n => format!("All {n} apps of the Winget catalogue, by name."),
        },
    };
    // (Beside the search field, or above it in a narrow window.)
    let room = if search.x > x { search.x - x - 12 } else { w - 4 };
    txt(ui, x, 62, &ellipsize(&sub, room, 12, false), t.text_dim, 12, false);

    // Search field. The magnifier is drawn because the font has no icon glyph.
    let before = s.model.query;
    // Its clear button lies in the field, which would take the click.
    let clear = Rect::new(search.x + search.w - 28, search.y + 8, 22, 22);
    if !q_empty && ui.pressed && !ui.consumed_click && ui::hovered(ui, clear) {
        s.model.query.fill(0);
        s.model.qcaret = 0;
        ui.focus = tf;
        ui.consumed_click = true;
    }
    if ui::textfield_left(ui, search, &mut s.model.query, &mut s.model.qcaret, placeholder.as_bytes(), 34) {
        // Enter in the search box acts on the selection, like the grid.
        if let Some(h) = s.hits.get(s.apt_sel).cloned() {
            live_action(s, &h, now);
        }
    }
    if before != s.model.query {
        s.model.selected = 0;
        s.model.scroll = 0;
        s.grid_scroll = 0;
        s.model.refresh();
        s.refresh_live(now);
    }
    // Magnifier: ring and handle.
    let (mx, my) = (search.x + 14, search.y + 17);
    stroke(ui, Rect::new(mx - 5, my - 5, 10, 10), 5, 1, t.text_dim);
    // SAFETY: live framebuffer.
    unsafe {
        ffi::fb_hline(ui.fb, ui.clip, mx + 4, my + 4, 4, t.text_dim);
        ffi::fb_hline(ui.fb, ui.clip, mx + 4, my + 5, 3, t.text_dim);
    }
    // Clear button inside the field.
    if !q_empty {
        let hot = ui::hovered(ui, clear);
        if hot {
            fill(ui, clear, mix(t.surface, t.text_dim, 30), 6);
        }
        txt(ui, clear.x + 8, clear.y + 2, "x", if hot { t.text } else { t.text_dim }, 13, false);
    }
    let _ = head_h;
}

fn empty(s: &mut StoreUi, ui: &mut UiCtx, t: Theme, view: Rect) {
    let cx = view.x + view.w / 2;
    let cy = view.y + view.h / 2 - 26;
    glow(ui, cx, cy, 130, t.accent, 26);
    stroke(ui, Rect::new(cx - 34, cy - 34, 68, 68), 34, 2, mix(t.border, t.accent, 40));
    fill(ui, Rect::new(cx - 20, cy - 20, 40, 40), mix(t.surface_hi, t.accent, 28), 20);
    dot(ui, cx, cy, 3, t.accent);
    let trouble = if s.model.view == View::Ubuntu && !s.pkg.ready() { s.pkg_trouble.clone() } else { s.trouble.clone() };
    let asks = s.listing.is_some() || s.remote_job.is_some();
    let (title, body) = if s.model.view == View::Ubuntu && s.pkg_refresh {
        ("Fetching the package index", "Its signature is checked against Ubuntu's key. This takes a moment, once.")
    } else if asks {
        ("Asking", "The answer comes from the source itself.")
    } else if !trouble.is_empty() {
        ("This source did not answer", trouble.as_str())
    } else if s.model.view == View::Updates {
        ("Everything is up to date", "Linux apps are updated by their own sources.")
    } else {
        ("No matches", "Try another word, category or source.")
    };
    let title_w = tw(title, 20, true);
    txt(ui, cx - title_w / 2, cy + 52, title, t.text, 20, true);
    let bw = tw(body, 12, false);
    txt(ui, cx - bw / 2, cy + 84, &ellipsize(body, view.w - 24, 12, false), t.text_dim, 12, false);
    if s.model.view != View::Updates && (!s.model.query_bytes().is_empty() || s.model.source.is_some() || s.model.category.is_some()) {
        let br = Rect::new(cx - 60, cy + 110, 120, 32);
        if ui::button(ui, br, b"Clear filters") {
            s.model.query.fill(0);
            s.model.qcaret = 0;
            s.model.set_source(None);
            s.model.set_category(None);
            s.refresh_live(ui.now_ms);
        }
    }
}

/// Queues one install.
fn queue(s: &mut StoreUi, origin: Origin, id: &str, name: &str, now: u32) {
    if s.job.is_some() || s.pkg_refresh || s.removal.is_some() || origin == Origin::Loos || s.pkg.works_on(&key_of(origin, id)) {
        return;
    }
    s.job = Some((origin, id.into()));
    s.job_at = now.wrapping_add(350);
    let host = match origin {
        Origin::Ubuntu => "archive.ubuntu.com",
        Origin::Snap => "api.snapcraft.io",
        Origin::Winget => "cdn.winget.microsoft.com",
        Origin::Chocolatey => "community.chocolatey.org",
        Origin::Flathub => "dl.flathub.org",
        Origin::Loos => "",
    };
    s.toast(format!("Contacting {host} for {name}..."), now);
}

fn toast(s: &mut StoreUi, ui: &mut UiCtx, t: Theme, view: Rect, now: u32) {
    if s.status.is_empty() || now >= s.status_until {
        return;
    }
    let w = (tw(&s.status, 12, true) + 46).clamp(200, view.w - 12);
    let r = Rect::new(view.x + (view.w - w) / 2, view.y + view.h - 48, w, 38);
    // SAFETY: live framebuffer.
    unsafe { ffi::fb_shadow(ui.fb, ui.clip, r, 19, 18, 4, 0x6600_0000) };
    fill(ui, r, mix(t.surface_hi, t.success, 22), 19);
    stroke(ui, r, 19, 1, mix(t.border, t.success, 55));
    dot(ui, r.x + 18, r.y + 19, 4, t.success);
    txt(ui, r.x + 30, r.y + 11, &ellipsize(&s.status, w - 44, 12, true), t.text, 12, true);
}


/// What the work under way has done so far.
fn under_way(s: &StoreUi) -> String {
    let mb = s.work.as_ref().map_or(0, Job::moved) >> 20;
    match s.pkg.progress() {
        (n, all) if all > 1 => format!("Package {} of {all}, {mb} MB", (n + 1).min(all)),
        _ if mb > 0 => format!("Downloading, {mb} MB..."),
        _ => "Downloading and verifying...".into(),
    }
}

fn first_line(s: &str) -> &str {
    s.split('\n').next().unwrap_or(s)
}

fn origin_color(o: Origin) -> u32 {
    match o {
        Origin::Ubuntu => 0xFFE9_5420,
        Origin::Snap => 0xFF6C_5CE7,
        Origin::Flathub => 0xFF62_9EEF,
        Origin::Winget => 0xFF4C_9AFF,
        Origin::Chocolatey => 0xFFB0_7A4B,
        Origin::Loos => 0xFF5F_E3C0,
    }
}

fn hit_title(h: &RemoteHit) -> &str {
    if h.name.is_empty() { &h.id } else { &h.name }
}

fn hit_blurb(h: &RemoteHit) -> &str {
    if !h.summary.is_empty() { &h.summary } else { first_line(&h.description) }
}

fn monogram_of(h: &RemoteHit) -> &str {
    let t = hit_title(h);
    &t[..t.chars().next().map_or(0, char::len_utf8)]
}

fn apt_grid(s: &mut StoreUi, ui: &mut UiCtx, t: Theme, view: Rect, cols: i32, card_w: i32, tf: u32, now: u32) {
    let n = s.hits.len();
    if n == 0 {
        empty(s, ui, t, view);
        return;
    }
    let rows = ((n as i32) + cols - 1) / cols;
    let content_h = rows * (CARD_H + CARD_GAP) - CARD_GAP;
    if ui::hovered(ui, view) && ui.wheel != 0 {
        s.apt_scroll -= ui.wheel * 42;
        ui.wheel = 0;
    }
    s.apt_scroll = s.apt_scroll.clamp(0, (content_h - view.h).max(0));
    if ui.focus != tf {
        let mut moved = false;
        let step = |sel: &mut usize, d: i32| {
            let n = n as i32;
            *sel = ((*sel as i32 + d).clamp(0, n - 1)) as usize;
        };
        if ui::take_key(ui, crate::compositor::KEY_LEFT, 0) { step(&mut s.apt_sel, -1); moved = true; }
        if ui::take_key(ui, crate::compositor::KEY_RIGHT, 0) { step(&mut s.apt_sel, 1); moved = true; }
        if ui::take_key(ui, crate::compositor::KEY_UP, 0) { step(&mut s.apt_sel, -cols); moved = true; }
        if ui::take_key(ui, crate::compositor::KEY_DOWN, 0) { step(&mut s.apt_sel, cols); moved = true; }
        if ui::take_key(ui, crate::compositor::KEY_HOME, 0) { s.apt_sel = 0; moved = true; }
        if ui::take_key(ui, crate::compositor::KEY_END, 0) { s.apt_sel = n - 1; moved = true; }
        if ui::take_key(ui, crate::compositor::KEY_ENTER, 0) {
            if let Some(h) = s.hits.get(s.apt_sel).cloned() {
                live_action(s, &h, now);
            }
        }
        if moved {
            let row = s.apt_sel as i32 / cols;
            let top = row * (CARD_H + CARD_GAP);
            if top < s.apt_scroll { s.apt_scroll = top; }
            if top + CARD_H > s.apt_scroll + view.h { s.apt_scroll = top + CARD_H - view.h; }
            ui.focus = ui::id(s.hits[s.apt_sel].id.as_bytes());
        }
    }
    s.apt_scroll = s.apt_scroll.clamp(0, (content_h - view.h).max(0));
    let saved = ui::clip_push(ui, view);
    for pos in 0..n {
        let row = pos as i32 / cols;
        let col = pos as i32 % cols;
        let r = Rect::new(view.x + col * (card_w + CARD_GAP), view.y + row * (CARD_H + CARD_GAP) - s.apt_scroll, card_w, CARD_H);
        if r.y + r.h < view.y - 2 || r.y > view.y + view.h + 2 { continue; }
        let hit = s.hits[pos].clone();
        let accent = origin_color(hit.origin);
        let sel = pos == s.apt_sel;
        let hot = ui::hovered(ui, r);
        let bg = if sel { mix(t.surface_hi, accent, 34) } else if hot { mix(t.surface, t.surface_hi, 165) } else { mix(t.surface, t.surface_hi, 105) };
        fill(ui, r, bg, 14);
        stroke(ui, r, 14, if sel { 2 } else { 1 }, if sel { mix(accent, 0xFFFF_FFFF, 60) } else { mix(t.border, accent, 12) });
        // SAFETY: live framebuffer.
        unsafe { ffi::fb_hline(ui.fb, ui.clip, r.x + 16, r.y + 1, r.w - 32, mix(t.border, 0xFFFF_FFFF, 26)) };
        if sel { glow(ui, r.x + 42, r.y + 42, 70, accent, 32); }
        tile(ui, Rect::new(r.x + 16, r.y + 18, 54, 54), monogram_of(&hit), accent, 24, 15);
        let text_x = r.x + 86;
        let text_w = r.w - 86 - 14;
        txt(ui, text_x, r.y + 16, &ellipsize(hit_title(&hit), text_w - 18, 15, true), t.text, 15, true);
        txt(ui, text_x, r.y + 38, &ellipsize(&hit.version, text_w, 11, false), t.text_dim, 11, false);
        txt(ui, text_x, r.y + 58, &ellipsize(hit_blurb(&hit), text_w, 12, false), mix(t.text_dim, t.text, 55), 12, false);
        let bw = badge(ui, text_x, r.y + 82, hit.origin.label(), mix(accent, t.text, 55), mix(t.surface_hi, accent, 38));
        txt(ui, text_x + bw + 8, r.y + 84, &ellipsize(&hit.category, text_w - bw - 74, 10, false), t.text_dim, 10, false);
        if hit.origin == Origin::Loos || s.pkg.is_installed(&key_of(hit.origin, &hit.id)) {
            let lw = tw("Installed", 10, false);
            let x = r.x + r.w - 14 - lw;
            dot(ui, x - 8, r.y + 92, 3, t.success);
            txt(ui, x, r.y + 86, "Installed", t.success, 10, false);
        }
        if hot && ui.pressed && !ui.consumed_click {
            s.apt_sel = pos;
            ui.focus = ui::id(hit.id.as_bytes());
            ui.consumed_click = true;
            if s.last_click == pos as i32 + 100000 && now.wrapping_sub(s.last_click_ms) <= 420 {
                live_action(s, &hit, now);
            }
            s.last_click = pos as i32 + 100000;
            s.last_click_ms = now;
        }
        ui::a11y_register(ui, ui::id(hit.id.as_bytes()), ui::A11Y_BUTTON, hit_title(&hit).as_bytes(), b"", r, sel, true);
    }
    ui::clip_pop(ui, saved);
    if s.apt_scroll + 2 * view.h > content_h {
        s.want_more(now);
    }
    ui::vscroll(ui, b"store-live-grid", view, content_h, &mut s.apt_scroll);
}

/// Open the app if it is here, else install it.
fn live_action(s: &mut StoreUi, hit: &RemoteHit, now: u32) {
    if s.model.view == View::Updates {
        queue(s, hit.origin, &hit.id, hit_title(hit), now);
        return;
    }
    if hit.origin == Origin::Loos {
        s.set_launch(&hit.id);
        return;
    }
    let key = key_of(hit.origin, &hit.id);
    if s.pkg.is_installed(&key) {
        match s.pkg.launch(&key) {
            Some(path) => s.set_launch(&path),
            None => s.toast(format!("{} is installed and has nothing to open", hit.id), now),
        }
        return;
    }
    queue(s, hit.origin, &hit.id, hit_title(hit), now);
}

fn apt_details(s: &mut StoreUi, ui: &mut UiCtx, t: Theme, panel: Rect) {
    let Some(hit) = s.hits.get(s.apt_sel).cloned() else {
        let cx = panel.x + panel.w / 2;
        let title = if s.model.view == View::Installed { "Nothing matches".to_string() } else { format!("Search {}", s.live_source.label()) };
        let w = tw(&title, 18, true);
        txt(ui, cx - w / 2, panel.h / 2 - 12, &title, t.text, 18, true);
        let body = "Pick an app to see what it is.";
        txt(ui, cx - tw(body, 11, false) / 2, panel.h / 2 + 18, body, t.text_dim, 11, false);
        return;
    };
    let accent = origin_color(hit.origin);
    fill_rect(ui, panel, mix(t.surface, t.desktop, 34));
    // SAFETY: live framebuffer.
    unsafe { ffi::fb_vline(ui.fb, ui.clip, panel.x, 0, panel.h, mix(t.border, accent, 30)) };
    let ring = mix(mix(t.surface, t.desktop, 34), accent, 16);
    let (rx, ry) = (panel.x + panel.w / 2, panel.h / 2 + 120);
    stroke(ui, Rect::new(rx - 150, ry - 150, 300, 300), 150, 1, ring);
    stroke(ui, Rect::new(rx - 104, ry - 104, 208, 208), 104, 1, mix(ring, t.surface, 70));
    if panel.h >= 780 {
        let m = monogram_of(&hit);
        let w = tw(m, 154, true);
        let bg = mix(t.surface, t.desktop, 34);
        txt(ui, panel.x + (panel.w - w) / 2, panel.h / 2 + 34, m, mix(bg, accent, 26), 154, true);
    }
    glow(ui, panel.x + panel.w / 2, 96, 160, accent, 55);
    tile(ui, Rect::new(panel.x + 24, 28, 84, 84), monogram_of(&hit), accent, 38, 22);
    txt(ui, panel.x + 24, 128, &ellipsize(hit_title(&hit), panel.w - 48, 24, true), t.text, 24, true);
    txt(ui, panel.x + 24, 160, &ellipsize(&format!("{} · {}", hit.origin.label(), hit.version), panel.w - 48, 12, false), t.text_dim, 12, false);
    let mut bx = panel.x + 24;
    bx += badge(ui, bx, 186, hit.origin.label(), mix(accent, t.text, 55), mix(t.surface_hi, accent, 38));
    bx += 6;
    if !hit.category.is_empty() {
        badge(ui, bx, 186, &hit.category, mix(t.text_dim, t.text, 40), t.surface_hi);
    }
    let action_y = panel.h - 154;
    let saved = ui::clip_push(ui, Rect::new(panel.x + 20, 216, panel.w - 40, (action_y - 228).max(40)));
    let dy = 218;
    let body = if hit.description.is_empty() { hit_blurb(&hit) } else { &hit.description };
    let ph = ui::paragraph(ui, panel.x + 24, dy, panel.w - 48, body.as_bytes(), mix(t.text_dim, t.text, 35));
    let mut y = dy + ph + 18;
    let label = |ui: &mut UiCtx, x: i32, y: i32, k: &str, v: &str| {
        txt(ui, x, y, k, t.text_dim, 10, false);
        txt(ui, x, y + 14, &ellipsize(v, panel.w / 2 - 30, 12, true), t.text, 12, true);
    };
    label(ui, panel.x + 24, y, "Version", if hit.version.is_empty() { "—" } else { &hit.version });
    label(ui, panel.x + 24 + (panel.w - 48) / 2, y, "Publisher", if hit.publisher.is_empty() { "—" } else { &hit.publisher });
    y += 38;
    label(ui, panel.x + 24, y, "Source", hit.origin.label());
    label(ui, panel.x + 24 + (panel.w - 48) / 2, y, "Identifier", &hit.id);
    y += 38;
    txt(ui, panel.x + 24, y, "Catalogue", t.text_dim, 10, false);
    let src = s.pkg.status().to_string();
    txt(ui, panel.x + 24, y + 14, &ellipsize(&src, panel.w - 48, 11, false), mix(t.text_dim, t.text, 45), 11, false);
    ui::clip_pop(ui, saved);

    fill(ui, Rect::new(panel.x + 16, action_y, panel.w - 32, 140), mix(t.surface_hi, t.surface, 45), 14);
    stroke(ui, Rect::new(panel.x + 16, action_y, panel.w - 32, 140), 14, 1, mix(t.border, accent, 26));
    let r = Rect::new(panel.x + 28, action_y + 14, panel.w - 56, 42);
    let key = key_of(hit.origin, &hit.id);
    let installed = hit.origin == Origin::Loos || s.pkg.is_installed(&key);
    let launch = if hit.origin == Origin::Loos { Some(hit.id.clone()) } else { s.pkg.launch(&key) };
    let runs = s.pkg.works_on(&key);
    let busy = s.job.as_ref().is_some_and(|(o, i)| *o == hit.origin && *i == hit.id) || s.pkg_refresh || runs;
    let update = s.model.view == View::Updates;
    if busy {
        fill(ui, r, mix(t.surface_hi, accent, 26), 8);
        stroke(ui, r, 8, 1, mix(t.border, accent, 55));
        dot(ui, r.x + 18, r.y + r.h / 2, 4, accent);
        txt(ui, r.x + 30, r.y + 12, &if runs { "Its installer runs...".to_string() } else { under_way(s) }, t.text, 12, true);
    } else if installed && !update {
        match launch {
            Some(path) => {
                if ui::button(ui, r, b"Open") {
                    s.set_launch(&path);
                }
            }
            None => {
                fill(ui, r, mix(t.surface_hi, t.success, 24), 8);
                stroke(ui, r, 8, 1, mix(t.border, t.success, 50));
                dot(ui, r.x + 18, r.y + r.h / 2, 4, t.success);
                txt(ui, r.x + 30, r.y + 12, "Installed", t.text, 13, true);
            }
        }
        if hit.origin != Origin::Loos && ui::button(ui, Rect::new(r.x, action_y + 62, r.w, 30), b"Remove") {
            s.remove_app(&key, ui.now_ms);
        }
    } else {
        let label: &[u8] = match hit.origin {
            _ if update => b"Update",
            Origin::Chocolatey => b"Install from Chocolatey",
            Origin::Snap => b"Install from Snap Store",
            Origin::Flathub => b"Install from Flathub",
            Origin::Winget => b"Install from Winget",
            _ => b"Install from Ubuntu",
        };
        if ui::button_accent(ui, r, label) {
            live_action(s, &hit, ui.now_ms);
        }
    }
    let note: &[u8] = match hit.origin {
        Origin::Ubuntu => b"Downloads the signed package and every non-base dependency, verifies each .deb, and writes it to the Programs volume.",
        Origin::Snap => b"Downloads the published snap, verifies SHA3-384, and extracts SquashFS into the Programs volume.",
        Origin::Winget => b"Verifies the installer's SHA-256 and installs it with Wine (from WineHQ if missing). Then it is in Start.",
        Origin::Chocolatey => b"Reads the package's script without running it, verifies the installer and installs it with Wine.",
        Origin::Flathub => b"Downloads the app with Flatpak (installed from Ubuntu when missing). It runs in Flatpak's sandbox.",
        Origin::Loos => b"A native LoOS app.",
    };
    if !installed {
        let saved = ui::clip_push(ui, Rect::new(panel.x + 28, action_y + 62, panel.w - 56, 38));
        ui::paragraph(ui, panel.x + 28, action_y + 62, panel.w - 56, note, t.text_dim);
        ui::clip_pop(ui, saved);
    }
    dot(ui, panel.x + 32, action_y + 118, 3, t.success);
    let foot = s.pkg.status().to_string();
    txt(ui, panel.x + 42, action_y + 112, &ellipsize(&foot, panel.w - 68, 10, false), mix(t.text_dim, t.text, 40), 10, false);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_and_monograms_are_sane() {
        assert_eq!(monogram("Firefox"), "F");
        assert_eq!(monogram("7-Zip"), "7");
        assert_eq!(monogram("qBittorrent"), "Q");
        assert_eq!(monogram("!!!"), "?");
    }

    #[test]
    fn ellipsis_never_overflows() {
        let s = ellipsize("A very long application name that will not fit in a card", 80, 15, true);
        assert!(tw(&s, 15, true) <= 80 + 2);
        assert!(s.ends_with("..."));
    }

    #[test]
    fn every_catalog_entry_has_visible_identity() {
        for a in CATALOG {
            assert!(!monogram(a.name).is_empty());
        }
    }

    #[test]
    fn ubuntu_view_renders_live_search_rows() {
        let _g = crate::test_lock();
        let (mut d, back) = crate::desktop::tests::desk(1280, 720);
        d.open(7);
        let s = unsafe { &mut *(d.app[7] as *mut StoreUi) };
        s.model.set_view(View::Ubuntu);
        s.model.set_query(b"hello");
        s.hits = alloc::vec![
            RemoteHit { origin: Origin::Ubuntu, id: "hello".into(), name: "hello".into(), publisher: "Ubuntu".into(), version: "2.10-3build1".into(), summary: "GNU hello prints a greeting.".into(), description: "GNU hello prints a greeting.".into(), category: "devel".into() },
            RemoteHit { origin: Origin::Ubuntu, id: "hello-traditional".into(), name: "hello-traditional".into(), publisher: "Ubuntu".into(), version: "2.10-1".into(), summary: "The traditional implementation.".into(), description: "The traditional implementation.".into(), category: "devel".into() },
        ];
        s.apt_sel = 0;
        d.aw[7].dirty = true;
        d.tick(1200, 9, 42);
        d.render_all();
        assert!(back.iter().any(|&p| p != 0));
    }

    #[test]
    fn live_views_render_snap_flathub_and_winget_rows() {
        let _g = crate::test_lock();
        let (mut d, back) = crate::desktop::tests::desk(1280, 720);
        d.open(7);
        let s = unsafe { &mut *(d.app[7] as *mut StoreUi) };
        for (view, origin, id) in [
            (View::Snap, Origin::Snap, "firefox"),
            (View::Flathub, Origin::Flathub, "org.mozilla.firefox"),
            (View::Winget, Origin::Winget, "Mozilla.Firefox"),
            (View::Chocolatey, Origin::Chocolatey, "Firefox"),
            (View::Discover, Origin::Chocolatey, "Firefox"),
        ] {
            s.model.set_view(view);
            s.live_source = origin;
            s.hits = alloc::vec![RemoteHit {
                origin,
                id: id.into(),
                name: "Firefox".into(),
                publisher: "Mozilla".into(),
                version: "128.0".into(),
                summary: "Web browser".into(),
                description: "A browser from a live catalogue.".into(),
                category: "Network".into(),
            }];
            s.apt_sel = 0;
            d.aw[7].dirty = true;
            d.tick(1200, 9, 42);
            d.render_all();
            assert!(back.iter().any(|&p| p != 0), "{:?} drew nothing", view);
        }
    }

    #[test]
    fn installs_go_to_their_real_source() {
        let _g = crate::test_lock();
        let mut m = crate::backend_mem::MemBackend::new();
        let be = m.vtable();
        let p = loos_store_new(&be as *const _ as *const c_void);
        // SAFETY: p is the Store just created above.
        let s = unsafe { &mut *p };
        for (entry, origin, id) in [("snap.hello-world", Origin::Snap, "hello-world"), ("gnu.hello.linux", Origin::Ubuntu, "hello"), ("7zip.7zip.windows", Origin::Winget, "7zip.7zip")] {
            let a = CATALOG.iter().find(|a| a.id == entry).expect("on the shelf");
            live_action(s, &shelf_hit(a), 1000);
            assert_eq!(s.job.take(), Some((origin, id.to_string())));
            assert!(s.status.starts_with("Contacting "));
        }
        // SAFETY: created by loos_store_new; no other references remain.
        drop(unsafe { Box::from_raw(p) });
    }

    #[test]
    fn views_and_filters_choose_the_sources() {
        let _g = crate::test_lock();
        let mut m = crate::backend_mem::MemBackend::new();
        let be = m.vtable();
        let p = loos_store_new(&be as *const _ as *const c_void);
        // SAFETY: as above.
        let s = unsafe { &mut *p };
        s.refresh_live(0);
        assert!(!s.hits.is_empty() && s.remote_job.as_deref() == Some(""), "the shelf now, the sources next");
        s.model.set_query(b"vlc");
        assert_eq!(s.sources(), [Origin::Winget, Origin::Flathub, Origin::Chocolatey, Origin::Snap, Origin::Ubuntu]);
        s.model.set_source(Some(Source::Windows));
        assert_eq!(s.sources(), [Origin::Winget, Origin::Chocolatey]);
        s.model.set_source(Some(Source::Loos));
        s.refresh_live(0);
        assert!(s.remote_job.is_none(), "LoOS's own apps are here");
        s.model.set_view(View::Chocolatey);
        assert_eq!(s.sources(), [Origin::Chocolatey]);
        assert_eq!(key_of(Origin::Chocolatey, "vlc"), "choco:vlc");
        for c in Category::ALL {
            assert!(loos_pkgd::catalog::CATEGORIES.contains(&c.id()));
        }
        // SAFETY: as above.
        drop(unsafe { Box::from_raw(p) });
    }
}
