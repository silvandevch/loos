//! Pure store state: search, filters, selection and the install transaction. The GUI owns pixels;
//! this module owns decisions, so it can be tested without a framebuffer.
#![allow(clippy::missing_docs_in_private_items)]

use crate::catalog::{CatalogApp, Category, Source, CATALOG};
use alloc::vec::Vec;

/// Longest search query kept.
pub const QUERY_MAX: usize = 64;
/// Maximum filtered results (the catalog itself is capped by the 64-bit install mask).
pub const MAX_RESULTS: usize = 96;
/// How long an install takes, in milliseconds.
pub const INSTALL_MS: i32 = 1500;

/// The three views in the left rail.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum View {
    /// Browse the whole catalog.
    Discover,
    /// Only apps in the local library.
    Installed,
    /// Search every package in the loaded apt index.
    Ubuntu,
    /// Live Snap Store search.
    Snap,
    /// Live Flathub search.
    Flathub,
    /// Live Winget search.
    Winget,
    /// Available updates (empty until the package service reports versions).
    Updates,
}

impl View {
    /// Title shown above the grid.
    pub const fn title(self) -> &'static str {
        match self {
            View::Discover => "Discover",
            View::Installed => "Your library",
            View::Ubuntu => "Ubuntu packages",
            View::Snap => "Snap Store",
            View::Flathub => "Flathub",
            View::Winget => "Winget",
            View::Updates => "Updates",
        }
    }

    /// True for views whose rows come from a live/loaded index rather than the static shelf.
    pub const fn is_live(self) -> bool {
        matches!(self, View::Ubuntu | View::Snap | View::Flathub | View::Winget)
    }

    /// Supporting sentence.
    pub const fn subtitle(self) -> &'static str {
        match self {
            View::Discover => "Windows, Linux, macOS and LoOS apps, ready for this machine.",
            View::Installed => "Everything on this device. Nothing tied to an account.",
            View::Ubuntu => "Search every package in the signed Ubuntu index.",
            View::Snap => "Search the Snap Store. Nothing is installed until you ask.",
            View::Flathub => "Search Flathub, the Flatpak app catalogue.",
            View::Winget => "Search Microsoft's Winget package index.",
            View::Updates => "Checked locally. Nothing is downloaded without your say-so.",
        }
    }
}

/// Store state. All fields are plain data so the desktop can keep it in a `.bss` object.
pub struct Store {
    /// Active view.
    pub view: View,
    /// Source filter, `None` for every source.
    pub source: Option<Source>,
    /// Category filter, `None` for every category.
    pub category: Option<Category>,
    /// NUL-terminated search query.
    pub query: [u8; QUERY_MAX],
    /// Search caret (owned by the text field).
    pub qcaret: i32,
    /// Catalog indexes currently shown.
    pub results: [usize; MAX_RESULTS],
    /// Number of valid entries in `results`.
    pub nresults: usize,
    /// Selected position in `results`.
    pub selected: usize,
    /// Card-grid scroll offset in pixels.
    pub scroll: i32,
    /// Catalog index being installed.
    pub installing: Option<usize>,
    /// Install progress, 0-100.
    pub progress: i32,
    /// One bit per catalog index: 1 = in the local library.
    pub installed: u64,
}

impl Default for Store {
    fn default() -> Self {
        Self::new()
    }
}

impl Store {
    /// An empty store with the native built-ins already in the library.
    pub fn new() -> Self {
        let mut s = Self {
            view: View::Discover,
            source: None,
            category: None,
            query: [0; QUERY_MAX],
            qcaret: 0,
            results: [0; MAX_RESULTS],
            nresults: 0,
            selected: 0,
            scroll: 0,
            installing: None,
            progress: 0,
            installed: 0,
        };
        s.install_preinstalled();
        s.refresh();
        s
    }

    /// Marks every native built-in as present.
    pub fn install_preinstalled(&mut self) {
        for (i, a) in CATALOG.iter().enumerate() {
            if a.preinstalled && i < 64 {
                self.installed |= 1u64 << i;
            }
        }
    }

    /// Bytes of the NUL-terminated query.
    pub fn query_bytes(&self) -> &[u8] {
        let n = self.query.iter().position(|&b| b == 0).unwrap_or(self.query.len());
        &self.query[..n]
    }

    /// Replaces the query (truncating and NUL-terminating it).
    pub fn set_query(&mut self, q: &[u8]) {
        self.query.fill(0);
        let n = q.len().min(QUERY_MAX - 1);
        self.query[..n].copy_from_slice(&q[..n]);
        self.qcaret = n as i32;
        self.selected = 0;
        self.scroll = 0;
        self.refresh();
    }

    /// Sets the active view and clears the scroll.
    pub fn set_view(&mut self, v: View) {
        self.view = v;
        self.selected = 0;
        self.scroll = 0;
        self.refresh();
    }

    /// Filters to one source (`None` = all) and clears the scroll.
    pub fn set_source(&mut self, s: Option<Source>) {
        self.source = s;
        self.selected = 0;
        self.scroll = 0;
        self.refresh();
    }

    /// Filters to one category (`None` = all) and clears the scroll.
    pub fn set_category(&mut self, c: Option<Category>) {
        self.category = c;
        self.selected = 0;
        self.scroll = 0;
        self.refresh();
    }

    /// Recomputes `results` from the current view, filters and query.
    pub fn refresh(&mut self) {
        let prev = self.selected_id();
        let mut v: Vec<usize> = Vec::with_capacity(CATALOG.len());
        for (i, a) in CATALOG.iter().enumerate() {
            if matches!(self.view, View::Updates | View::Ubuntu | View::Snap | View::Flathub | View::Winget) {
                // Updates has no version comparison yet; Ubuntu packages come from the apt
                // index (the GUI asks pkgd directly) rather than this static shelf.
                continue;
            }
            if self.view == View::Installed && !self.is_installed(i) {
                continue;
            }
            if self.source.is_some_and(|s| s != a.source) {
                continue;
            }
            if self.category.is_some_and(|c| c != a.category) {
                continue;
            }
            if !matches(a, self.query_bytes()) {
                continue;
            }
            v.push(i);
        }
        // Featured first, then native before Windows/Linux/macOS, then catalog order. Stable and
        // deterministic: the same library always draws the same shelf.
        v.sort_by(|&a, &b| {
            let (aa, bb) = (&CATALOG[a], &CATALOG[b]);
            (!aa.featured, source_rank(aa.source), a).cmp(&(!bb.featured, source_rank(bb.source), b))
        });
        self.nresults = v.len().min(MAX_RESULTS);
        self.results[..self.nresults].copy_from_slice(&v[..self.nresults]);
        if self.nresults == 0 {
            self.selected = 0;
        } else if let Some(id) = prev {
            let pos = self.results().position(|a| a.id == id);
            self.selected = pos.unwrap_or(0).min(self.nresults - 1);
        } else {
            self.selected = self.selected.min(self.nresults - 1);
        }
    }

    fn selected_id(&self) -> Option<&'static str> {
        self.selected_app().map(|a| a.id)
    }

    /// The filtered apps, in display order.
    pub fn results(&self) -> impl Iterator<Item = &'static CatalogApp> + '_ {
        self.results[..self.nresults].iter().map(|&i| &CATALOG[i])
    }

    /// The selected app, if the filter is not empty.
    pub fn selected_app(&self) -> Option<&'static CatalogApp> {
        if self.selected >= self.nresults {
            return None;
        }
        self.results.get(self.selected).map(|&i| &CATALOG[i])
    }

    /// The catalog index behind a result position.
    pub fn result_index(&self, pos: usize) -> Option<usize> {
        if pos >= self.nresults {
            return None;
        }
        self.results.get(pos).copied()
    }

    /// Selects a result position.
    pub fn select(&mut self, pos: usize) {
        if self.nresults != 0 {
            self.selected = pos.min(self.nresults - 1);
        }
    }

    /// Moves the selection by `delta` results.
    pub fn select_relative(&mut self, delta: i32) {
        if self.nresults == 0 {
            return;
        }
        let n = self.nresults as i32;
        self.selected = ((self.selected as i32 + delta).clamp(0, n - 1)) as usize;
    }

    /// Moves by rows in a grid with `cols` columns.
    pub fn select_grid(&mut self, dx: i32, dy: i32, cols: i32) {
        self.select_relative(dy * cols.max(1) + dx);
    }

    /// True when catalog index `i` is in the local library.
    pub fn is_installed(&self, i: usize) -> bool {
        i < 64 && self.installed & (1u64 << i) != 0
    }

    /// True when catalog index `i` is a built-in that cannot be removed.
    pub fn is_preinstalled(&self, i: usize) -> bool {
        CATALOG.get(i).is_some_and(|a| a.preinstalled)
    }

    /// Number of apps in the local library.
    pub fn installed_count(&self) -> usize {
        (0..CATALOG.len()).filter(|&i| self.is_installed(i)).count()
    }

    /// Number of apps per source in the full catalog.
    pub fn source_total(&self, s: Source) -> usize {
        CATALOG.iter().filter(|a| a.source == s).count()
    }

    /// Number of apps per category in the full catalog.
    pub fn category_total(&self, c: Category) -> usize {
        CATALOG.iter().filter(|a| a.category == c).count()
    }

    /// Number of visible results.
    pub fn visible_count(&self) -> usize {
        self.nresults
    }

    /// Starts installing the selected app. Returns false when there is nothing to install.
    pub fn begin_install(&mut self) -> bool {
        let Some(&idx) = self.results.get(self.selected) else { return false };
        if self.is_installed(idx) || self.installing.is_some() {
            return false;
        }
        self.installing = Some(idx);
        self.progress = 0;
        true
    }

    /// Advances an install by `dt_ms`; returns the finished catalog index once complete.
    pub fn tick(&mut self, dt_ms: i32) -> Option<usize> {
        let idx = self.installing?;
        self.progress = (self.progress + (dt_ms.max(0) * 100 / INSTALL_MS).max(1)).min(100);
        if self.progress >= 100 {
            self.finish_install(idx);
            return Some(idx);
        }
        None
    }

    /// Completes an install immediately (tests and a skipped animation).
    pub fn finish_install(&mut self, idx: usize) {
        if idx < 64 {
            self.installed |= 1u64 << idx;
        }
        self.installing = None;
        self.progress = 0;
    }

    /// Removes the selected app from the local library. Built-ins stay.
    pub fn remove_selected(&mut self) -> bool {
        let Some(&idx) = self.results.get(self.selected) else { return false };
        if self.is_preinstalled(idx) || !self.is_installed(idx) {
            return false;
        }
        self.installed &= !(1u64 << idx);
        self.refresh();
        true
    }

    /// Removes a catalog index from the local library.
    pub fn remove(&mut self, idx: usize) -> bool {
        if self.is_preinstalled(idx) || !self.is_installed(idx) {
            return false;
        }
        self.installed &= !(1u64 << idx);
        self.refresh();
        true
    }

    /// Serializes the library as one id per line.
    pub fn encode(&self, out: &mut [u8]) -> usize {
        let head = b"# LoOS Store library. Local app ids, one per line.\n";
        let mut n = head.len().min(out.len());
        if n == out.len() {
            return n;
        }
        out[..n].copy_from_slice(&head[..n]);
        for (i, a) in CATALOG.iter().enumerate() {
            if !self.is_installed(i) {
                continue;
            }
            if n + a.id.len() + 1 >= out.len() {
                break;
            }
            out[n..n + a.id.len()].copy_from_slice(a.id.as_bytes());
            n += a.id.len();
            out[n] = b'\n';
            n += 1;
        }
        n
    }

    /// Loads a library written by [`Store::encode`]. Unknown ids are ignored.
    pub fn load(&mut self, text: &[u8]) {
        for line in text.split(|&b| b == b'\n') {
            let line = trim(line);
            if line.is_empty() || line[0] == b'#' {
                continue;
            }
            if let Ok(id) = core::str::from_utf8(line) {
                if let Some(pos) = CATALOG.iter().position(|a| a.id == id) {
                    if pos < 64 {
                        self.installed |= 1u64 << pos;
                    }
                }
            }
        }
        self.install_preinstalled();
        self.refresh();
    }

    /// True when the selected app can be opened by the shell.
    pub fn selected_launch_target(&self) -> Option<&'static str> {
        self.selected_app().and_then(|a| a.launch)
    }
}

fn source_rank(s: Source) -> u8 {
    match s {
        Source::Loos => 0,
        Source::Windows => 1,
        Source::Linux => 2,
        Source::MacOs => 3,
    }
}

fn trim(s: &[u8]) -> &[u8] {
    let mut a = 0;
    let mut b = s.len();
    while a < b && (s[a] == b' ' || s[a] == b'\t' || s[a] == b'\r') {
        a += 1;
    }
    while b > a && (s[b - 1] == b' ' || s[b - 1] == b'\t' || s[b - 1] == b'\r') {
        b -= 1;
    }
    &s[a..b]
}

fn ascii_lower(c: u8) -> u8 {
    if c.is_ascii_uppercase() {
        c + 32
    } else {
        c
    }
}

fn contains_ci(hay: &[u8], needle: &[u8]) -> bool {
    if needle.is_empty() {
        return true;
    }
    if needle.len() > hay.len() {
        return false;
    }
    hay.windows(needle.len()).any(|w| w.iter().zip(needle).all(|(&a, &b)| ascii_lower(a) == ascii_lower(b)))
}

fn matches(a: &CatalogApp, query: &[u8]) -> bool {
    let fields = [
        a.name.as_bytes(),
        a.publisher.as_bytes(),
        a.summary.as_bytes(),
        a.tags.as_bytes(),
        a.source.label().as_bytes(),
        a.category.label().as_bytes(),
        a.runtime.label().as_bytes(),
        a.package.as_bytes(),
    ];
    let mut tokens = 0;
    for tok in query.split(|&b| b == b' ') {
        if tok.is_empty() {
            continue;
        }
        tokens += 1;
        if !fields.iter().any(|f| contains_ci(f, tok)) {
            return false;
        }
    }
    tokens > 0 || query.is_empty()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_apps_start_in_the_library() {
        let s = Store::new();
        assert!(s.installed_count() >= 7);
        assert!(s.is_installed(0));
        assert!(s.is_preinstalled(0));
        assert!(!s.is_installed(CATALOG.len() - 1));
    }

    #[test]
    fn filters_narrow_the_shelf() {
        let mut s = Store::new();
        s.set_source(Some(Source::MacOs));
        assert!(s.visible_count() >= 5);
        assert!(s.results().all(|a| a.source == Source::MacOs));

        s.set_category(Some(Category::Media));
        assert!(s.results().all(|a| a.source == Source::MacOs && a.category == Category::Media));

        s.set_source(None);
        s.set_category(None);
        s.set_query(b"blender");
        assert_eq!(s.visible_count(), 1);
        assert_eq!(s.results().next().unwrap().name, "Blender");

        s.set_query(b"prism");
        assert!(s.visible_count() >= 5, "runtime is searchable");
        s.set_query(b"nonsense zzz");
        assert_eq!(s.visible_count(), 0);
        assert!(s.selected_app().is_none());
    }

    #[test]
    fn install_is_transactional_and_persistent() {
        let mut s = Store::new();
        s.set_query(b"firefox");
        // Firefox appears from Windows and Linux; pick the first result whatever its source.
        assert!(s.visible_count() >= 2);
        let idx = s.result_index(s.selected).unwrap();
        assert!(!s.is_installed(idx));
        assert!(s.begin_install());
        assert!(!s.begin_install(), "one install at a time");
        let mut done = None;
        for _ in 0..40 {
            done = s.tick(100);
            if done.is_some() {
                break;
            }
        }
        assert_eq!(done, Some(idx));
        assert!(s.is_installed(idx));

        let mut buf = [0u8; 2048];
        let n = s.encode(&mut buf);
        let text = &buf[..n];
        let mut t = Store::new();
        assert!(!t.is_installed(idx));
        t.load(text);
        assert!(t.is_installed(idx));
        assert!(t.is_installed(0), "built-ins always survive a load");
    }

    #[test]
    fn builtins_cannot_be_removed() {
        let mut s = Store::new();
        s.set_source(Some(Source::Loos));
        assert!(s.selected_app().is_some());
        assert!(!s.remove_selected());
        assert!(s.is_installed(s.result_index(0).unwrap()));
    }

    #[test]
    fn installed_view_hides_everything_else() {
        let mut s = Store::new();
        s.set_view(View::Installed);
        assert_eq!(s.visible_count(), s.installed_count());
        assert!(s.results().all(|a| a.preinstalled));
    }

    #[test]
    fn updates_and_ubuntu_shelves_are_dynamic() {
        let mut s = Store::new();
        s.set_view(View::Updates);
        assert_eq!(s.visible_count(), 0);
        s.set_view(View::Ubuntu);
        assert_eq!(s.visible_count(), 0);
        assert!(s.selected_app().is_none());
        for v in [View::Snap, View::Flathub, View::Winget] {
            s.set_view(v);
            assert!(v.is_live());
            assert_eq!(s.visible_count(), 0);
        }
    }

    #[test]
    fn search_is_multi_token_and_case_insensitive() {
        assert!(matches(&CATALOG[0], b"loos browser"));
        assert!(matches(&CATALOG[0], b"BROWSER"));
        assert!(!matches(&CATALOG[0], b"loos blender"));
    }

    #[test]
    fn grid_navigation_clamps() {
        let mut s = Store::new();
        s.select_grid(0, 100, 2);
        assert_eq!(s.selected, s.nresults - 1);
        s.select_grid(0, -100, 2);
        assert_eq!(s.selected, 0);
    }
}
