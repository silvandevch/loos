//! Shell bridge for `pkgd`: HTTPS transport, apt source file, package sink and ownership.
//!
//! The package decisions remain in `loos-pkgd`; this file adapts them to the LoOS desktop:
//! fetch through the native web client, read `/etc/apt/sources.list`, install into the writable
//! compat Programs volume when it is mounted, persist ownership, and locate a runnable binary.

use crate::backend::{be_fs_list, be_fs_mkdir, be_fs_read, be_fs_remove, be_fs_write, FsEntry, ShellBackend};
use crate::work::inside;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::ffi::{c_char, c_void};
use core::sync::atomic::{AtomicU32, Ordering};
use loos_pkgd::catalog::{self, Checksum, Installer, Origin};
use loos_pkgd::{chocolatey, parse_sources, Error, Service, Source, Transport};
use loos_pkgstate::ownership::Db;

/// Both live on the volume the files are installed to, so the records and the files cannot disagree.
const DB_DIR: &str = "var/lib/loos-pkg";
const DB_FILE: &str = "var/lib/loos-pkg/owned.tsv";
/// One launcher script per installed app, and `apps.tsv` listing them for Start (inventory format).
pub const APPS_DIR: &str = "var/lib/loos-apps";
pub const APPS_LIST: &str = "var/lib/loos-apps/apps.tsv";
/// Largest single download (Ubuntu's `libwine` alone is 105 MB, office suites have three times that).
const MAX_DOWNLOAD: usize = 512 << 20;

extern "C" {
    fn loos_web_last_error(out: *mut c_char, cap: usize) -> usize;
}

fn cs(s: &str) -> alloc::ffi::CString {
    alloc::ffi::CString::new(s.replace('\0', "")).unwrap_or_default()
}

fn web_error() -> String {
    let mut b = [0u8; 256];
    // SAFETY: b is writable for its length.
    let n = inside(|| unsafe { loos_web_last_error(b.as_mut_ptr().cast(), b.len()) });
    if n == 0 {
        "the server did not answer (network or TLS failure)".into()
    } else {
        String::from_utf8_lossy(&b[..n.min(b.len())]).into_owned()
    }
}

/// The Linux libraries Wine uses.
const WINE_LIBS: &str = "LD_LIBRARY_PATH=/usr/lib/x86_64-linux-gnu:/usr/lib";

/// Surroundings of the Flatpak client: Ubuntu's libraries, and the user's own installation.
const FLATPAK_ENV: [&str; 3] = ["HOME=/home/user", "LD_LIBRARY_PATH=/usr/lib/x86_64-linux-gnu:/usr/lib:/usr/libexec", "XDG_DATA_DIRS=/home/user/.local/share/flatpak/exports/share:/usr/local/share:/usr/share"];

/// Raw HTTPS transport over the native web client, with a caller-selected body limit.
pub struct WebTransport;

impl Transport for WebTransport {
    fn get(&mut self, url: &str, max: usize) -> Result<Vec<u8>, Error> {
        self.get_headers(url, max, &[])
    }

    fn get_headers(&mut self, url: &str, max: usize, headers: &[(&str, &str)]) -> Result<Vec<u8>, Error> {
        self.ask(url, max, headers, "")
    }

    fn post_json(&mut self, url: &str, max: usize, json: &str) -> Result<Vec<u8>, Error> {
        self.ask(url, max, &[("Accept", "application/json")], json)
    }
}
impl WebTransport {
    fn ask(&mut self, url: &str, max: usize, headers: &[(&str, &str)], json: &str) -> Result<Vec<u8>, Error> {
        let mut hs = String::new();
        for (k, v) in headers {
            if k.is_empty() || k.contains(['\r', '\n', ':']) || v.contains(['\r', '\n']) {
                return Err(Error::BadUrl);
            }
            if !hs.is_empty() {
                hs.push_str("\r\n");
            }
            hs.push_str(k);
            hs.push_str(": ");
            hs.push_str(v);
        }
        let (u, h, j) = (cs(url), cs(&hs), cs(json));
        inside(|| crate::web::package(&u, &h, &j, max.min(MAX_DOWNLOAD))).filter(|b| !b.is_empty()).ok_or(Error::Transport)
    }
}

/// A sink that writes package payloads through the desktop backend.
pub struct FsSink {
    be: Be,
    /// Empty for the shell root, `/programs` for the compat runtime.
    root: String,
    pub files: usize,
    pub skipped_symlinks: usize,
    /// Repository-relative paths and whether they are shared (directories are).
    pub paths: Vec<(String, bool)>,
    /// Executable files, repository-relative.
    pub execs: Vec<String>,
    /// Folders that are there already.
    dirs: alloc::collections::BTreeSet<String>,
    /// Leave out what LoOS has no use for in Wine's packages: a GB of it.
    wine: bool,
}

impl FsSink {
    /// Creates a sink for a backend and install root.
    pub fn new(be: *const c_void, root: &str) -> Self {
        Self { be: Be(be as *const ShellBackend), root: root.trim_end_matches('/').to_string(), files: 0, skipped_symlinks: 0, paths: Vec::new(), execs: Vec::new(), dirs: Default::default(), wine: false }
    }

    /// 32-bit programs run with the Windows half of Wine's 32-bit package alone; with the Linux half beside it Wine would
    /// want a whole 32-bit Linux. The rest is for developers.
    fn unwanted(&self, path: &str) -> bool {
        self.wine && (path.contains("/i386-unix") || path.ends_with(".a") || path.contains("/share/man/") || path.contains("/share/doc/") || path.contains("/include/"))
    }

    fn full(&self, rel: &str) -> String {
        let rel = rel.trim_start_matches('/');
        if self.root.is_empty() {
            alloc::format!("/{}", rel)
        } else {
            alloc::format!("{}/{}", self.root, rel)
        }
    }

    /// Shared libraries are reached through links; a volume without them reports each as skipped.
    fn link(&mut self, path: &str, target: &str) {
        self.ensure_parent(path);
        let (p, t) = (cs(&self.full(path)), cs(target));
        // SAFETY: both strings are NUL-terminated; the backend is live for this sink.
        if self.be.with(|b| b.fs_symlink(t.as_ptr(), p.as_ptr())) {
            self.paths.push((path.trim_start_matches('/').to_string(), false));
        } else {
            self.skipped_symlinks += 1;
        }
    }

    fn ensure_parent(&mut self, rel: &str) {
        let Some((dir, _)) = rel.rsplit_once('/') else { return };
        if !self.dirs.insert(dir.into()) {
            return;
        }
        let mut acc = self.root.clone();
        for seg in dir.split('/') {
            if seg.is_empty() {
                continue;
            }
            acc.push('/');
            acc.push_str(seg);
            let p = cs(&acc);
            // SAFETY: path is NUL-terminated; a false return can mean "already exists".
            self.be.with(|b| unsafe { be_fs_mkdir(b, p.as_ptr()) });
        }
    }
}

impl loos_fs::squashfs::Sink for FsSink {
    fn mkdir(&mut self, path: &str, mode: u16) -> loos_fs::Result<()> {
        let p = cs(&self.full(path));
        // SAFETY: NUL-terminated path; existing directories are fine.
        self.be.with(|b| unsafe { be_fs_mkdir(b, p.as_ptr()) });
        self.files += 1;
        self.paths.push((path.trim_start_matches('/').to_string(), true));
        let _ = mode;
        Ok(())
    }

    fn file(&mut self, path: &str, mode: u16, data: &[u8]) -> loos_fs::Result<()> {
        self.ensure_parent(path);
        let p = cs(&self.full(path));
        // SAFETY: path is NUL-terminated; data is valid for its length.
        if !self.be.with(|b| unsafe { be_fs_write(b, p.as_ptr(), data.as_ptr().cast(), data.len()) }) {
            return Err(loos_fs::FsError::Io);
        }
        if mode & 0o111 != 0 {
            // SAFETY: the backend copy is live for this sink; path is NUL-terminated.
            self.be.with(|b| b.fs_set_exec(p.as_ptr(), true));
            if path.starts_with("usr/bin/") || path.starts_with("bin/") || path.starts_with("usr/games/") {
                self.execs.push(path.trim_start_matches('/').to_string());
            }
        }
        self.files += 1;
        self.paths.push((path.trim_start_matches('/').to_string(), false));
        Ok(())
    }

    fn symlink(&mut self, path: &str, target: &str) -> loos_fs::Result<()> {
        self.link(path, target);
        Ok(())
    }
}

impl loos_dpkg::archive::Sink for FsSink {
    fn mkdir(&mut self, path: &str, _mode: u32) -> Result<(), ()> {
        if self.unwanted(path) {
            return Ok(());
        }
        let p = cs(&self.full(path));
        // SAFETY: NUL-terminated path; existing directories are fine.
        self.be.with(|b| unsafe { be_fs_mkdir(b, p.as_ptr()) });
        self.files += 1;
        self.paths.push((path.trim_start_matches('/').to_string(), true));
        Ok(())
    }

    fn file(&mut self, path: &str, mode: u32, data: &[u8]) -> Result<(), ()> {
        if self.unwanted(path) {
            return Ok(());
        }
        let lean = if self.wine { loos_pkgd::pe::strip(data) } else { None };
        let data = lean.as_deref().unwrap_or(data);
        self.ensure_parent(path);
        let p = cs(&self.full(path));
        // SAFETY: path is NUL-terminated; data is valid for its length.
        if !self.be.with(|b| unsafe { be_fs_write(b, p.as_ptr(), data.as_ptr().cast(), data.len()) }) {
            return Err(());
        }
        if mode & 0o111 != 0 {
            // SAFETY: the backend copy is live for this sink; path is NUL-terminated.
            self.be.with(|b| b.fs_set_exec(p.as_ptr(), true));
            if path.starts_with("usr/bin/") || path.starts_with("bin/") || path.starts_with("usr/games/") {
                self.execs.push(path.trim_start_matches('/').to_string());
            }
        }
        self.files += 1;
        self.paths.push((path.trim_start_matches('/').to_string(), false));
        Ok(())
    }

    fn again(&mut self, path: &str, mode: u32, first: &str) -> Result<(), ()> {
        if self.unwanted(path) {
            return Ok(());
        }
        self.ensure_parent(path);
        let (from, to) = (cs(&self.full(first)), cs(&self.full(path)));
        if !self.be.with(|b| b.fs_copy(from.as_ptr(), to.as_ptr())) {
            return Err(());
        }
        self.be.with(|b| b.fs_set_exec(to.as_ptr(), mode & 0o111 != 0));
        self.files += 1;
        self.paths.push((path.trim_start_matches('/').to_string(), false));
        Ok(())
    }

    fn symlink(&mut self, path: &str, target: &str) -> Result<(), ()> {
        self.link(path, target);
        Ok(())
    }
}

/// The desktop's backend, used in steps of jobs too.
#[derive(Clone, Copy)]
struct Be(*const ShellBackend);
// SAFETY: it stays as long as the desktop, which waits for its jobs, and is used in steps `inside` only.
unsafe impl Send for Be {}
impl Be {
    /// One step with it.
    fn with<R>(self, f: impl FnOnce(&ShellBackend) -> R) -> R {
        // SAFETY: see above.
        inside(|| f(unsafe { &*self.0 }))
    }
}

/// A Windows installer or uninstaller that runs.
#[derive(Clone, Debug)]
struct Work {
    key: String,
    title: String,
    version: String,
    removes: bool,
    /// The shortcuts and program folders there were before.
    before: Vec<String>,
    /// How often it was looked at since it ended.
    looks: u32,
}

/// Wine's `C:`, from the root of the file system.
const DRIVE: &str = "home/.wine/drive_c";

/// Package daemon state owned by the Store. A job works on a copy, which then takes the place of the original.
#[derive(Clone)]
pub struct Pkgd {
    be: Be,
    service: Arc<Service>,
    status: String,
    /// `/programs` when the compat volume is mounted, otherwise the shell root.
    root: String,
    /// File ownership database.
    db: Db,
    /// What the last install or removal needs run once: a script.
    setup: Option<String>,
    /// Windows installers and uninstallers that run, by the names of their files in [`APPS_DIR`].
    jobs: Vec<Work>,
    /// Packages the install under way has done, and all of them; shared with the job's copy.
    progress: Arc<[AtomicU32; 2]>,
    /// Parsed Winget source index, fetched once from Microsoft's cache.
    winget: Option<Arc<loos_pkgd::wingetidx::Index>>,
}

impl loos_pkgd::snaprun::Installed for Pkgd {
    fn yaml(&self, snap: &str) -> Option<String> {
        self.snap_yaml(snap)
    }
    fn folder(&self, path: &str) -> bool {
        let mut e = FsEntry::EMPTY;
        let p = cs(&self.root_path(path));
        // SAFETY: e is writable; path is NUL-terminated.
        self.be.with(|b| b.fs_stat(p.as_ptr(), &mut e)) && e.is_dir
    }
}

impl Pkgd {
    /// Reads `/etc/apt/sources.list` (falling back to Ubuntu noble), the ownership DB and the
    /// writable Programs mount, then creates the daemon.
    pub fn new(be: *const c_void) -> Self {
        let be = be as *const ShellBackend;
        let mut text = [0u8; 8192];
        // SAFETY: text is writable for its length; path is NUL-terminated.
        let n = unsafe { be_fs_read(be, cs("/etc/apt/sources.list").as_ptr(), text.as_mut_ptr().cast(), text.len()) };
        let sources: Vec<Source> = if n > 0 {
            parse_sources(core::str::from_utf8(&text[..n as usize]).unwrap_or(""))
        } else {
            Vec::new()
        };
        let mut service = if sources.iter().any(|s| s.enabled) { Service::new(sources) } else { Service::new(alloc::vec![Source::ubuntu("noble")]) };
        if let Some(u) = service.sources.iter().find(|s| s.enabled && s.uri.contains("ubuntu")).cloned() {
            service.sources.extend(["amd64", "i386"].map(|arch| Source::winehq(&u.suite, arch)));
        }
        let mut ent = FsEntry::EMPTY;
        // SAFETY: ent is writable; path is NUL-terminated.
        let root = if unsafe { (*be).fs_stat(cs("/programs").as_ptr(), &mut ent) } && ent.is_dir { "/programs".to_string() } else { String::new() };
        let status = if service.sources.iter().any(|s| s.enabled) { "Ubuntu mirror configured" } else { "No package source configured" }.to_string();
        let mut d = Self { be: Be(be), service: Arc::new(service), status, root, db: Db::default(), setup: None, jobs: Vec::new(), progress: Arc::default(), winget: None };
        d.load_db();
        d
    }

    /// The index of the Winget source, which is fetched once: a listing on a copy hands it back.
    pub fn take_winget(&mut self) -> Option<Arc<loos_pkgd::wingetidx::Index>> {
        self.winget.take()
    }
    /// See [`Self::take_winget`].
    pub fn keep_winget(&mut self, index: Option<Arc<loos_pkgd::wingetidx::Index>>) {
        self.winget = self.winget.take().or(index);
    }

    fn load_db(&mut self) {
        if let Some(raw) = self.read_rel(DB_FILE, 4 << 20) {
            self.db = core::str::from_utf8(&raw).ok().and_then(|t| Db::from_text(t).ok()).unwrap_or_default();
        }
    }

    /// Refreshes the signed Release and Packages indexes.
    pub fn refresh(&mut self, now: i64) -> Result<String, String> {
        self.status = "Contacting the mirror...".into();
        // The old index serves until the new one is complete.
        let mut service = Service::new(self.service.sources.clone());
        match service.refresh(&mut WebTransport, now) {
            Ok(r) => {
                self.service = Arc::new(service);
                self.status = alloc::format!(
                    "{}: {} packages in {} components{}",
                    self.label(),
                    r.packages,
                    r.components,
                    if r.signed { ", InRelease signature verified" } else { "" }
                );
                Ok(self.status.clone())
            }
            Err(e) => {
                self.status = alloc::format!("Mirror error: {}", explain(&e));
                Err(self.status.clone())
            }
        }
    }

    /// Picks up the Programs volume if it was mounted after this daemon was created.
    fn ensure_root(&mut self) {
        if !self.root.is_empty() {
            return;
        }
        let mut e = FsEntry::EMPTY;
        // SAFETY: e is writable; path is NUL-terminated.
        if self.be.with(|b| b.fs_stat(cs("/programs").as_ptr(), &mut e)) && e.is_dir {
            self.root = "/programs".to_string();
            self.load_db();
        }
    }

    /// Installs `name` plus every non-base dependency, verifies every `.deb`, records ownership
    /// and finds a runnable binary.
    pub fn install(&mut self, name: &str, now: i64) -> Result<String, String> {
        self.ensure_root();
        let mut paths = Vec::new();
        let status = self.install_packages(name, now, &mut paths)?;
        if !self.register_deb(name, &paths) {
            return Ok(alloc::format!("{status}. It has no program to start (a library or data package)"));
        }
        Ok(alloc::format!("{status}. Added to Start"))
    }

    /// Downloads and unpacks `name` and its missing dependencies; `paths` receives `name`'s own files.
    fn install_packages(&mut self, name: &str, now: i64, paths: &mut Vec<String>) -> Result<String, String> {
        self.ensure_root();
        if self.db.version(name).is_some() {
            return Ok(alloc::format!("{name} is already installed"));
        }
        if !self.service.ready() {
            self.refresh(now)?;
        }
        if self.service.find(name).is_none() {
            self.status = alloc::format!("{} is not in {}", name, self.label());
            return Err(self.status.clone());
        }
        let plan = match self.service.plan(name) {
            Ok(p) => p,
            Err(e) => {
                self.status = alloc::format!("Resolve failed: {}", explain(&e));
                return Err(self.status.clone());
            }
        };
        let mut t = WebTransport;
        let (mut installed, mut files, mut bytes, mut version, mut skipped) = (0usize, 0usize, 0usize, String::new(), 0usize);
        let plan: Vec<String> = plan.into_iter().filter(|p| !loos_pkgd::service::BASE_PACKAGES.contains(&p.as_str()) && self.db.version(p).is_none()).collect();
        self.progress[1].store(plan.len() as u32, Ordering::Relaxed);
        for pkg in plan {
            self.progress[0].store(installed as u32, Ordering::Relaxed);
            let mut sink = FsSink::new(self.be.0.cast(), &self.root);
            sink.wine = pkg.starts_with("wine-");
            let r = match self.service.install_named(&pkg, &mut t, &mut sink) {
                Ok(r) => r,
                Err(e) => {
                    self.status = alloc::format!("Install {} failed: {}", pkg, explain(&e));
                    return Err(self.status.clone());
                }
            };
            let owned: Vec<(&str, bool)> = sink.paths.iter().map(|(p, s)| (p.as_str(), *s)).collect();
            // Persist after each package so a later failure never loses earlier ownership.
            if self.db.install(&pkg, &r.version, &owned).is_ok() {
                self.save_db();
            }
            if pkg == name {
                version = r.version.clone();
                paths.extend(sink.paths.iter().filter(|(_, shared)| !shared).map(|(p, _)| p.clone()));
            }
            installed += 1;
            files += r.files;
            bytes += r.bytes;
            skipped += sink.skipped_symlinks;
        }
        self.status = alloc::format!(
            "{} {} from {}: {} packages, {} files, {} KB{}",
            name,
            version,
            self.label(),
            installed,
            files,
            (bytes + 1023) / 1024,
            if skipped > 0 { alloc::format!(", {} links skipped", skipped) } else { String::new() }
        );
        Ok(self.status.clone())
    }

    /// Writes the launcher and Start entry for an apt package: from its `.desktop` file when it ships
    /// one, else its program of the same name (a terminal program). False when there is nothing to run.
    fn register_deb(&mut self, name: &str, paths: &[String]) -> bool {
        const ENV: [&str; 2] = ["LD_LIBRARY_PATH=/usr/lib/x86_64-linux-gnu:/usr/lib", "XDG_DATA_DIRS=/usr/local/share:/usr/share"];
        let entries: Vec<(&String, DesktopEntry)> = paths.iter().filter(|p| p.starts_with("usr/share/applications/") && p.ends_with(".desktop")).filter_map(|p| Some((p, DesktopEntry::parse(&String::from_utf8_lossy(&self.read_rel(p, 64 << 10)?))?))).collect();
        // Of several the one called like the package, then one that starts a program called so, then one with a window.
        let file = |p: &str| p.rsplit('/').next().unwrap_or(p).to_string();
        if let Some((_, e)) = entries.into_iter().min_by_key(|(p, e)| (file(p) != alloc::format!("{name}.desktop"), file(&e.argv[0]) != name || e.argv.len() > 1, e.terminal)) {
            return self.register(name, &e.name, &ENV, &e.argv, e.terminal);
        }
        let bins = [alloc::format!("usr/bin/{name}"), alloc::format!("usr/games/{name}"), alloc::format!("bin/{name}")];
        let own = || paths.iter().filter(|p| p.starts_with("usr/bin/") || p.starts_with("usr/games/"));
        // Whatever begins most like the package's name.
        let alike = |p: &str| file(p).bytes().zip(name.bytes()).take_while(|(a, b)| a == b).count();
        let bin = bins.iter().find(|b| self.rel_exists(b)).or_else(|| own().min_by_key(|p| core::cmp::Reverse(alike(p))));
        match bin.cloned() {
            Some(b) => self.register(name, name, &ENV, &[alloc::format!("/{b}")], true),
            None => false,
        }
    }

    /// A terminal program keeps the console on screen until a key is pressed (`.tty.sh`).
    fn script_rel(key: &str, terminal: bool) -> String {
        let slug: String = key.chars().take(56).map(|c| if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_' | '+') { c } else { '-' }).collect();
        alloc::format!("{APPS_DIR}/{slug}{}.sh", if terminal { ".tty" } else { "" })
    }

    fn script_of(&self, key: &str) -> Option<String> {
        [false, true].iter().map(|&t| Self::script_rel(key, t)).find(|r| self.rel_exists(r))
    }

    /// The path `rel` has inside the compatibility session, whose root is the Programs volume.
    fn inner(rel: &str) -> String {
        alloc::format!("/{}", rel.trim_start_matches('/'))
    }

    /// Writes `key`'s launcher script and lists it in Start.
    fn register(&mut self, key: &str, title: &str, env: &[&str], argv: &[String], terminal: bool) -> bool {
        let quote = |a: &str| alloc::format!("'{}'", a.replace('\'', "'\\''"));
        let mut text = String::from("#!/bin/sh\n");
        for e in env {
            if let Some((k, v)) = e.split_once('=') {
                text.push_str(&alloc::format!("export {k}={}\n", quote(v)));
            }
        }
        text.push_str("exec");
        for a in argv {
            text.push(' ');
            text.push_str(&quote(a));
        }
        text.push_str(" \"$@\"\n");
        self.register_script(key, title, &text, terminal)
    }

    /// The same with a script that is there already.
    fn register_script(&mut self, key: &str, title: &str, text: &str, terminal: bool) -> bool {
        self.unregister(key);
        let rel = Self::script_rel(key, terminal);
        if !self.write_rel(&rel, text.as_bytes(), true) {
            return false;
        }
        let clean: String = title.chars().filter(|c| !matches!(c, '|' | '\n' | '\r')).take(40).collect();
        let mut list = self.apps_list();
        list.push_str(&alloc::format!("app|{clean}|{}|installed {key}\n", self.root_path(&rel)));
        self.write_rel(APPS_LIST, list.as_bytes(), false)
    }

    fn apps_list(&self) -> String {
        self.read_rel(APPS_LIST, 64 << 10).map(|b| String::from_utf8_lossy(&b).into_owned()).unwrap_or_default()
    }

    /// Drops `key`'s launcher and Start entry.
    fn unregister(&mut self, key: &str) {
        let Some(rel) = self.script_of(key) else { return };
        let path = self.root_path(&rel);
        // SAFETY: path is NUL-terminated.
        self.be.with(|b| unsafe { be_fs_remove(b, cs(&path).as_ptr()) });
        let list: String = self.apps_list().lines().filter(|l| l.split('|').nth(2) != Some(path.as_str())).map(|l| alloc::format!("{l}\n")).collect();
        self.write_rel(APPS_LIST, list.as_bytes(), false);
    }

    /// A page of one live catalogue, and whether there is more: what matches `query`, or without one everything (of
    /// `category`), the most popular first where a source knows that. Ubuntu reads the loaded index; Winget downloads and
    /// parses its own 23 MiB index once and caches it; the others are asked over HTTPS each time.
    /// An error says why there is nothing, for the user.
    pub fn browse(&mut self, origin: Origin, query: &str, category: Option<&str>, page: usize) -> Result<(Vec<RemoteHit>, bool), String> {
        const SIZE: usize = 40;
        let t = &mut WebTransport;
        // Where there are no categories, a word does.
        let word = match category {
            Some(c) if query.is_empty() => catalog::category_word(c),
            _ => query,
        };
        let list = match origin {
            Origin::Ubuntu => return Ok(self.browse_ubuntu(query, category, page, SIZE)),
            // (It has no pages.)
            Origin::Snap if !query.is_empty() => if page == 0 { catalog::snap_search(t, query, 120).map(|l| (l, false)) } else { Ok((Vec::new(), false)) },
            Origin::Snap => catalog::snap_browse(t, category, page).map(|l| l.map_or((Vec::new(), false), |l| (l, true))),
            Origin::Flathub if !query.is_empty() => if page == 0 { catalog::flathub_search(t, query, 120).map(|l| (l, false)) } else { Ok((Vec::new(), false)) },
            Origin::Flathub => catalog::flathub_browse(t, category, page, SIZE).map(|l| { let more = l.len() == SIZE; (l, more) }),
            Origin::Winget => self.winget_index().map(|i| catalog::winget_search(&i, word, page, SIZE)).map(|l| { let more = l.len() == SIZE; (l, more) }),
            // (Some of a page are no apps and left out.)
            Origin::Chocolatey => chocolatey::list(t, word, page, SIZE).map(|l| { let more = !l.is_empty(); (l, more) }),
            Origin::Loos => Ok((Vec::new(), false)),
        };
        list.map(|(l, more)| (l.into_iter().map(RemoteHit::from_app).collect(), more)).map_err(|e| format!("{}: {}", origin.label(), explain(&e)))
    }

    /// The loaded Ubuntu index. Without a search, libraries and other parts of programs are left out.
    fn browse_ubuntu(&self, query: &str, category: Option<&str>, page: usize, size: usize) -> (Vec<RemoteHit>, bool) {
        const PARTS: [&str; 18] = ["libs", "libdevel", "oldlibs", "debug", "doc", "python", "perl", "ruby", "php", "javascript", "java", "haskell", "golang", "rust", "ocaml", "introspection", "localization", "metapackages"];
        let q = query.to_ascii_lowercase();
        let mut found = self.service.index.entries.iter().filter(|e| {
            let section = e.section.rsplit('/').next().unwrap_or("");
            let kind = category.is_none_or(|c| match c {
                "internet" => ["web", "net", "mail", "news", "comm"].contains(&section),
                "productivity" => ["editors", "text", "tex"].contains(&section),
                "development" => ["devel", "vcs", "interpreters"].contains(&section),
                "media" => ["sound", "video"].contains(&section),
                "graphics" => section == "graphics",
                "games" => section == "games",
                "utilities" => ["utils", "misc", "otherosfs"].contains(&section),
                _ => ["admin", "shells", "kernel", "x11"].contains(&section),
            });
            kind && if q.is_empty() { !PARTS.contains(&section) } else { e.package.to_ascii_lowercase().contains(&q) || e.description.to_ascii_lowercase().contains(&q) }
        }).skip(page * size);
        let list = found.by_ref().take(size).map(|e| RemoteHit {
            origin: Origin::Ubuntu,
            id: e.package.clone(),
            name: e.package.clone(),
            publisher: "Ubuntu".into(),
            version: e.version.clone(),
            summary: e.description.lines().next().unwrap_or("").into(),
            description: e.description.clone(),
            category: e.section.clone(),
        }).collect();
        (list, found.next().is_some())
    }

    /// Number of apps in Winget's index, once that is there.
    pub fn winget_apps(&self) -> usize {
        self.winget.as_ref().map_or(0, |i| i.apps.len())
    }

    /// Winget's index, fetched once.
    fn winget_index(&mut self) -> Result<Arc<loos_pkgd::wingetidx::Index>, Error> {
        if self.winget.is_none() {
            self.winget = Some(Arc::new(catalog::winget_index(&mut WebTransport)?));
        }
        self.winget.clone().ok_or(Error::NotFound)
    }

    /// Absolute path inside the Programs volume.
    fn root_path(&self, rel: &str) -> String {
        let rel = rel.trim_start_matches('/');
        if self.root.is_empty() { alloc::format!("/{rel}") } else { alloc::format!("{}/{}", self.root, rel) }
    }

    fn mkdirs(&self, rel: &str) -> bool {
        let mut acc = String::new();
        for part in rel.split('/').filter(|p| !p.is_empty()) {
            acc.push('/');
            acc.push_str(part);
            let p = cs(&self.root_path(&acc));
            // SAFETY: path is NUL-terminated; existing directories are fine.
            self.be.with(|b| unsafe { be_fs_mkdir(b, p.as_ptr()) });
        }
        true
    }

    fn write_rel(&self, rel: &str, data: &[u8], exec: bool) -> bool {
        if let Some((dir, _)) = rel.rsplit_once('/') {
            self.mkdirs(dir);
        }
        let p = cs(&self.root_path(rel));
        // SAFETY: path is NUL-terminated; data is valid for its length.
        if !self.be.with(|b| unsafe { be_fs_write(b, p.as_ptr(), data.as_ptr().cast(), data.len()) }) {
            return false;
        }
        if exec {
            // SAFETY: path is NUL-terminated; the backend copy is live for this call.
            self.be.with(|b| b.fs_set_exec(p.as_ptr(), true));
        }
        true
    }

    fn read_rel(&self, rel: &str, max: usize) -> Option<Vec<u8>> {
        let mut buf = alloc::vec![0u8; max];
        let p = cs(&self.root_path(rel));
        // SAFETY: buf is writable for its length; path is NUL-terminated.
        let n = self.be.with(|b| unsafe { be_fs_read(b, p.as_ptr(), buf.as_mut_ptr().cast(), buf.len()) });
        if n <= 0 { None } else { buf.truncate(n as usize); Some(buf) }
    }

    fn rel_exists(&self, rel: &str) -> bool {
        let mut e = FsEntry::EMPTY;
        let p = cs(&self.root_path(rel));
        // SAFETY: e is writable; path is NUL-terminated.
        self.be.with(|b| b.fs_stat(p.as_ptr(), &mut e))
    }

    /// Installs a Winget package: fetches the manifest and the installer it names for this machine, and verifies that.
    pub fn install_winget(&mut self, id: &str, now: i64) -> Result<String, String> {
        self.ensure_root();
        let index = self.winget_index().map_err(|e| alloc::format!("Winget: {}", explain(&e)))?;
        let app = index
            .apps
            .iter()
            .find(|a| a.id == id)
            .cloned()
            .ok_or_else(|| alloc::format!("{id} is not in the Winget index"))?;
        let mut t = WebTransport;
        let list = catalog::winget_installers(&mut t, &app).map_err(|e| alloc::format!("Winget manifest: {}", explain(&e)))?;
        let inst = catalog::choose_winget_installer(&list).cloned().ok_or_else(|| "the manifest has no x64 installer".to_string())?;
        let data = t.get(&inst.url, MAX_DOWNLOAD - (1 << 20)).map_err(|e| alloc::format!("Download failed: {}", explain(&e)))?;
        let name = if app.name.is_empty() { id.split_once('.').map_or(id, |(_, n)| n).to_string() } else { app.name };
        self.install_windows(id, &name, &app.version, &inst, &data, now)
    }

    /// Installs a Chocolatey package: what its script names, or what it brings itself. The script does not run.
    pub fn install_chocolatey(&mut self, id: &str, now: i64) -> Result<String, String> {
        self.ensure_root();
        let mut t = WebTransport;
        let mut plan = chocolatey::plan(&mut t, id).map_err(|e| match e {
            Error::Script(why) => alloc::format!("{id} cannot be installed here: {why}. Winget may have it too"),
            e => alloc::format!("Chocolatey: {}", explain(&e)),
        })?;
        if !plan.installer.url.is_empty() {
            plan.data = t.get(&plan.installer.url, MAX_DOWNLOAD - (1 << 20)).map_err(|e| alloc::format!("Download failed: {}", explain(&e)))?;
        }
        self.install_windows(&alloc::format!("choco:{id}"), &plan.title, &plan.version, &plan.installer, &plan.data, now)
    }

    /// Where the files of a Windows app are that the Store downloaded.
    fn windows_dir(key: &str) -> String {
        key.strip_prefix("choco:").map_or_else(|| alloc::format!("winget/{key}"), |id| alloc::format!("chocolatey/{id}"))
    }

    /// Unpacks a zip/MSIX/APPX payload under `base` (a Programs-relative directory) and returns the
    /// relative path of the program to launch. An MSIX bundle's inner package is unpacked one level
    /// deep, preferring the x64 payload over x86 and arm64.
    fn unpack_app(&mut self, data: &[u8], base: &str, depth: u32) -> Option<String> {
        let z = loos_msix::zip::Archive::open(data).ok()?;
        let mut exe: Option<String> = None;
        let mut manifest: Option<Vec<u8>> = None;
        let mut nested: Option<(u8, String, Vec<u8>)> = None;
        for e in z.entries() {
            // Entry names come from the package: none may leave its folder.
            if e.name.starts_with('/') || e.name.contains('\\') || e.name.split('/').any(|c| c == "..") {
                continue;
            }
            if e.name.ends_with('/') {
                self.mkdirs(&alloc::format!("{base}/{}", e.name.trim_end_matches('/')));
                continue;
            }
            let Ok(bytes) = z.read(&e.name) else { continue };
            let rel = alloc::format!("{base}/{}", e.name);
            let lower = e.name.to_ascii_lowercase();
            if depth > 0 && [".msix", ".appx", ".msixbundle", ".appxbundle"].iter().any(|x| lower.ends_with(x)) {
                let rank = if lower.contains("x64") || lower.contains("amd64") {
                    2
                } else if lower.contains("arm64") || lower.contains("x86") {
                    0
                } else {
                    1
                };
                if nested.as_ref().is_none_or(|(r, _, _)| rank > *r) {
                    nested = Some((rank, e.name.clone(), bytes));
                }
                continue;
            }
            let _ = self.write_rel(&rel, &bytes, false);
            if lower.ends_with("appxmanifest.xml") {
                manifest = Some(bytes);
                continue;
            }
            let helper = ["unins", "setup", "update", "crash", "vc_redist", "elevate"].iter().any(|h| lower.contains(h));
            if !helper && lower.ends_with(".exe") && exe.as_ref().is_none_or(|p: &String| p.len() > rel.len()) {
                exe = Some(rel);
            }
        }
        // An MSIX declares its entry point; that beats guessing from the file list.
        if let Some(m) = manifest {
            if let Some(name) = declared_executable(&m) {
                let rel = alloc::format!("{base}/{name}");
                if self.rel_exists(&rel) {
                    exe = Some(rel);
                }
            }
        }
        if exe.is_none() {
            if let Some((_, name, bytes)) = nested {
                let stem = name.rsplit('/').next().unwrap_or("package");
                let stem: String = stem.chars().take_while(|c| *c != '.').collect();
                exe = self.unpack_app(&bytes, &alloc::format!("{base}/{stem}"), depth - 1);
            }
        }
        exe
    }

    /// Verifies a downloaded Windows app. An archive or a program is there at once; an installer runs next, in Wine, and
    /// [`Self::check_jobs`] sees what it left. Separated from the network, so that it can be tested without.
    fn install_windows(&mut self, key: &str, name: &str, version: &str, inst: &Installer, data: &[u8], now: i64) -> Result<String, String> {
        if !inst.sum.verify(data) {
            return Err(alloc::format!("Checksum mismatch for {}; nothing was installed", inst.url));
        }
        let dir = Self::windows_dir(key);
        self.mkdirs(&dir);
        let file = inst.url.split('?').next().unwrap_or("").rsplit('/').next().filter(|f| !f.is_empty()).unwrap_or("installer");
        let mut file: String = file.chars().map(|c| if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_' | '+') { c } else { '_' }).collect();
        let lower = file.to_ascii_lowercase();
        let ends = |e: &str| lower.ends_with(e);
        let msi = matches!(inst.kind.as_str(), "msi" | "wix") || ends(".msi");
        let archive = !msi && (matches!(inst.kind.as_str(), "zip" | "msix" | "appx") || [".zip", ".msix", ".appx", ".msixbundle", ".appxbundle"].iter().any(|e| ends(e)));
        // Wine goes by the name.
        if !archive && !ends(".exe") && !ends(".msi") {
            file.push_str(if msi { ".msi" } else { ".exe" });
        }
        let program = if archive {
            let base = alloc::format!("{dir}/app");
            let found = self.unpack_app(data, &base, 1);
            // The manifest knows better than a look at the files.
            inst.program.as_ref().map(|p| alloc::format!("{base}/{p}")).filter(|p| self.rel_exists(p)).or(found).ok_or_else(|| alloc::format!("{file} was verified but holds no Windows program LoOS can start"))?
        } else {
            let staged = alloc::format!("{dir}/{file}");
            if !self.write_rel(&staged, data, false) {
                return Err("the Programs volume rejected the installer".into());
            }
            staged
        };
        self.ensure_wine(now)?;
        if !inst.installs {
            if !self.register_windows(key, name, &Self::inner(&program)) {
                return Err("the Programs volume rejected the launcher".into());
            }
            self.write_rel(&Self::note(key, "installed"), alloc::format!("{version}\n").as_bytes(), false);
            self.status = alloc::format!("{name} {version}: verified and unpacked. Added to Start");
            return Ok(self.status.clone());
        }
        let command = inst.command(&Self::inner(&program));
        if !self.start_job(Work { key: key.into(), title: name.into(), version: version.into(), removes: false, before: self.traces(), looks: 0 }, &[command]) {
            return Err("the Programs volume rejected the installer's script".into());
        }
        self.status = alloc::format!("{name} {version}: verified. Its installer runs now");
        Ok(self.status.clone())
    }

    /// The launcher and Start entry of a Windows program or shortcut.
    fn register_windows(&mut self, key: &str, title: &str, path: &str) -> bool {
        let mut cmd = crate::openwith::command(crate::openwith::Opener::Windows, path);
        let at = cmd.iter().position(|a| !a.contains('=')).unwrap_or(0);
        let argv = cmd.split_off(at);
        let mut env: Vec<&str> = cmd.iter().map(String::as_str).collect();
        env.push(WINE_LIBS);
        self.register(key, title, &env, &argv, false)
    }

    /// A file about `key` beside its launcher.
    fn note(key: &str, what: &str) -> String {
        let script = Self::script_rel(key, false);
        alloc::format!("{}.{what}", script.trim_end_matches(".sh"))
    }

    /// Writes the script that runs `commands` in Wine and then says that it is done; the desktop opens it next.
    fn start_job(&mut self, work: Work, commands: &[Vec<String>]) -> bool {
        let quote = |a: &str| alloc::format!("'{}'", a.replace('\'', "'\\''"));
        let note = |what: &str| quote(&Self::inner(&Self::note(&work.key, what)));
        let mut text = String::from("#!/bin/sh\n");
        // Offers to download .NET and a browser engine would wait for an answer; Wine's own menu entries nobody reads.
        for e in crate::openwith::command(crate::openwith::Opener::Windows, "").iter().map(String::as_str).filter(|e| e.contains('=')).chain([WINE_LIBS, "WINEDLLOVERRIDES=mscoree,mshtml=;winemenubuilder.exe=d"]) {
            let (k, v) = e.split_once('=').unwrap_or((e, ""));
            text.push_str(&alloc::format!("export {k}={}\n", quote(v)));
        }
        text.push_str(&alloc::format!("w=/usr/bin/wine64\n[ -e \"$WINEPREFIX/drive_c/windows/system32/kernel32.dll\" ] || $w wineboot -i\n$w uninstaller --list > {}\ncode=0\n", note("before")));
        for c in commands {
            text.push_str("$w");
            c.iter().for_each(|a| text.push_str(&alloc::format!(" {}", quote(a))));
            text.push_str(" || code=$?\n");
        }
        text.push_str(&alloc::format!("$w uninstaller --list > {}\necho $code > {}\n", note("after"), note("done")));
        // Wine's first start was cut short (the machine was switched off): it does not repair that itself. What is there of
        // Windows is made again; nobody's files are in it.
        if self.rel_exists("home/.wine") && !(self.rel_exists("home/.wine/system.reg") && self.rel_exists(&alloc::format!("{DRIVE}/windows/system32/kernel32.dll"))) {
            for f in ["system.reg", "user.reg", "userdef.reg", ".update-timestamp", "drive_c/windows"] {
                self.delete(&alloc::format!("home/.wine/{f}"));
            }
        }
        self.delete(&Self::note(&work.key, "done"));
        let script = Self::note(&work.key, "job.sh");
        if !self.write_rel(&script, text.as_bytes(), true) {
            return false;
        }
        self.setup = Some(self.root_path(&script));
        self.jobs.retain(|j| j.key != work.key);
        self.jobs.push(work);
        true
    }

    fn delete(&self, rel: &str) {
        let p = cs(&self.root_path(rel));
        // SAFETY: path is NUL-terminated.
        self.be.with(|b| unsafe { be_fs_remove(b, p.as_ptr()) });
    }

    /// Whether the installer or uninstaller of `key` runs.
    pub fn works_on(&self, key: &str) -> bool {
        self.jobs.iter().any(|j| j.key == key)
    }
    /// Whether any does.
    pub fn has_jobs(&self) -> bool {
        !self.jobs.is_empty()
    }

    /// Looks whether an installer or uninstaller has ended, and says what came of it.
    pub fn check_jobs(&mut self) -> Option<Result<String, String>> {
        for i in 0..self.jobs.len() {
            let done = Self::note(&self.jobs[i].key, "done");
            let Some(code) = self.read_rel(&done, 16).and_then(|b| core::str::from_utf8(&b).ok()?.trim().parse::<i32>().ok()) else { continue };
            self.jobs[i].looks += 1;
            let work = self.jobs[i].clone();
            let now = self.traces();
            // Some installers and all uninstallers leave a part of the work to a process that goes on for a moment.
            let settled = if work.removes { !now.iter().any(|t| work.before.contains(t)) } else { now.iter().any(|t| t.ends_with(".lnk") && !work.before.contains(t)) };
            if !settled && work.looks < if work.removes { 30 } else { 10 } {
                continue;
            }
            self.jobs.remove(i);
            let result = if work.removes && settled {
                Ok(alloc::format!("{} was removed", work.title))
            } else if work.removes {
                Err(alloc::format!("The uninstaller of {} ended, but the app is still there. It may be running", work.title))
            } else { self.installed(&work, code, &now) };
            for what in ["done", "job.sh", "before", "after"] {
                self.delete(&Self::note(&work.key, what));
            }
            self.status = result.clone().unwrap_or_else(|e| e);
            return Some(result);
        }
        None
    }

    /// An installer has ended: finds its app and adds that to Start.
    fn installed(&mut self, work: &Work, code: i32, now: &[String]) -> Result<String, String> {
        let list = |s: &Self, what: &str| s.read_rel(&Self::note(&work.key, what), 256 << 10).map(|b| String::from_utf8_lossy(&b).lines().map(|l| l.trim().to_string()).collect::<Vec<_>>()).unwrap_or_default();
        let (before, after) = (list(self, "before"), list(self, "after"));
        // How to get rid of it again: what Wine lists for that now and did not before (`id|||name`).
        let own: Vec<String> = after.into_iter().filter(|l| !before.contains(l)).filter_map(|l| Some(l.split_once("|||")?.0.to_string())).collect();
        let new: Vec<&String> = now.iter().filter(|t| !work.before.contains(t)).collect();
        let shortcut = best(new.iter().filter(|t| t.ends_with(".lnk")).map(|t| t.as_str()), &work.title);
        let program = shortcut.map(String::from).or_else(|| {
            let found: Vec<String> = new.iter().filter(|t| !t.ends_with(".lnk")).flat_map(|d| self.find(d, ".exe", 2)).collect();
            best(found.iter().map(String::as_str), &work.title).map(String::from)
        });
        // An update leaves the shortcuts and the entry that were there.
        let again = self.rel_exists(&Self::note(&work.key, "installed"));
        if program.is_none() && own.is_empty() && !again && code != 0 {
            self.delete(&Self::windows_dir(&work.key));
            return Err(alloc::format!("The installer of {} ended without installing it (code {code})", work.title));
        }
        if !own.is_empty() {
            self.write_rel(&Self::note(&work.key, "uninstall"), own.join("\n").as_bytes(), false);
        }
        self.write_rel(&Self::note(&work.key, "installed"), alloc::format!("{}\n", work.version).as_bytes(), false);
        // The installer has done its work.
        self.delete(&Self::windows_dir(&work.key));
        let Some(p) = program else {
            return Ok(if again { alloc::format!("{} is up to date", work.title) } else { alloc::format!("{} is installed. It has no program to open", work.title) });
        };
        let title = p.strip_suffix(".lnk").and_then(|p| p.rsplit('/').next()).unwrap_or(&work.title).to_string();
        if !self.register_windows(&work.key, &title, &Self::inner(&p)) {
            return Err("the Programs volume rejected the launcher".into());
        }
        Ok(alloc::format!("{title} is installed and in Start"))
    }

    /// What an installer can leave for a user to find: shortcuts, and folders with programs.
    fn traces(&self) -> Vec<String> {
        let mut out = Vec::new();
        for menu in ["ProgramData/Microsoft/Windows/Start Menu", "users/user/AppData/Roaming/Microsoft/Windows/Start Menu", "users/user/Desktop", "users/Public/Desktop"] {
            out.extend(self.find(&alloc::format!("{DRIVE}/{menu}"), ".lnk", 4));
        }
        for programs in ["Program Files", "Program Files (x86)", "users/user/AppData/Local/Programs"] {
            let dir = alloc::format!("{DRIVE}/{programs}");
            // (Wine has some of its own from the start.)
            out.extend(self.list(&dir).into_iter().filter(|e| e.1 && !["Common Files", "Internet Explorer", "Windows Media Player", "Windows NT"].contains(&e.0.as_str())).map(|e| alloc::format!("{dir}/{}", e.0)));
        }
        out
    }

    /// Names in a folder, and whether they are folders.
    fn list(&self, dir: &str) -> Vec<(String, bool)> {
        let mut ents = alloc::vec![FsEntry::EMPTY; 256];
        let p = cs(&self.root_path(dir));
        // SAFETY: ents holds that many entries; the path is NUL-terminated.
        let n = self.be.with(|b| unsafe { be_fs_list(b, p.as_ptr(), ents.as_mut_ptr().cast(), ents.len() as i32) });
        ents[..n.clamp(0, 256) as usize].iter().map(|e| (String::from_utf8_lossy(e.name.split(|b| *b == 0).next().unwrap_or(&[])).into_owned(), e.is_dir)).filter(|e| e.0 != "." && e.0 != "..").collect()
    }

    /// Files under `dir` that end so, at most `depth` folders down.
    fn find(&self, dir: &str, end: &str, depth: u32) -> Vec<String> {
        let mut out = Vec::new();
        for (name, is_dir) in self.list(dir) {
            let path = alloc::format!("{dir}/{name}");
            if is_dir && depth > 0 {
                out.extend(self.find(&path, end, depth - 1));
            } else if !is_dir && name.to_ascii_lowercase().ends_with(end) {
                out.push(path);
            }
        }
        out
    }

    /// The version of a Windows app the Store installed.
    pub fn windows_version(&self, key: &str) -> Option<String> {
        self.read_rel(&Self::note(key, "installed"), 128).map(|b| String::from_utf8_lossy(&b).trim().to_string())
    }

    /// Windows apps the Store installed that their source has in another version now.
    pub fn updates(&mut self) -> Result<Vec<RemoteHit>, String> {
        let mut out = Vec::new();
        for mut hit in self.installed_apps().collect::<Vec<_>>() {
            let key = if hit.origin == Origin::Chocolatey { alloc::format!("choco:{}", hit.id) } else { hit.id.clone() };
            let Some(have) = self.windows_version(&key) else { continue };
            let new = match hit.origin {
                Origin::Winget => self.winget_index().map(|i| i.apps.iter().find(|a| a.id == hit.id).map(|a| a.version.clone())),
                Origin::Chocolatey => chocolatey::version(&mut WebTransport, &hit.id).map(Some),
                _ => continue,
            }.map_err(|e| alloc::format!("{}: {}", hit.origin.label(), explain(&e)))?;
            if let Some(new) = new.filter(|n| *n != have) {
                hit.summary = alloc::format!("{have} is installed");
                hit.version = new;
                out.push(hit);
            }
        }
        Ok(out)
    }

    /// Wine, from the compatibility payload when it ships one, else from the Wine project's own packages.
    fn ensure_wine(&mut self, now: i64) -> Result<(), String> {
        const AT: &str = "usr/bin/wine64";
        if self.rel_exists(AT) {
            return Ok(());
        }
        if !self.service.ready() {
            self.refresh(now)?;
        }
        // Ubuntu has a package of that name too, with a Wine that runs no installers.
        if self.service.find("wine-stable-amd64").is_none() {
            self.refresh(now)?;
            if self.service.find("wine-stable-amd64").is_none() {
                return Err("Windows apps need Wine, and dl.winehq.org, where it comes from, does not answer".into());
            }
        }
        // Libraries Wine opens itself and its package does not ask for: fonts (it crashes without), secure connections, 3D.
        for name in ["libfreetype6", "libfontconfig1", "libgnutls30t64", "libvulkan1", "wine-stable"] {
            self.install_packages(name, now, &mut Vec::new()).map_err(|e| alloc::format!("Windows apps need Wine, and installing it failed: {e}"))?;
        }
        let mut sink = FsSink::new(self.be.0.cast(), &self.root);
        for (name, to) in [("wine64", "wine"), ("wine", "wine"), ("wineserver", "wineserver")] {
            sink.link(&alloc::format!("usr/bin/{name}"), &alloc::format!("/opt/wine-stable/bin/{to}"));
        }
        if self.rel_exists(AT) { Ok(()) } else { Err("Wine installed, but its wine program is missing".into()) }
    }

    /// Installs a Flathub app: downloads its `flatpakref`, installs the Flatpak client from the Ubuntu index when it is
    /// missing, and leaves two scripts: one that installs the app, which runs next in a terminal and shows Flatpak's own
    /// progress, and one that starts it. The app runs in Flatpak's sandbox, by the real bubblewrap.
    pub fn install_flathub(&mut self, id: &str, now: i64) -> Result<String, String> {
        let mut t = WebTransport;
        self.install_flathub_with(&mut t, id, now)
    }

    /// `install_flathub` with an injected transport, so the generated launcher is testable offline.
    fn install_flathub_with(&mut self, t: &mut dyn Transport, id: &str, now: i64) -> Result<String, String> {
        self.ensure_root();
        if id.is_empty() || !id.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_')) {
            return Err("that is not a Flatpak application id".into());
        }
        let url = alloc::format!("https://dl.flathub.org/repo/appstream/{id}.flatpakref");
        let data = t.get(&url, 64 << 10).map_err(|e| alloc::format!("Flathub ref: {}", explain(&e)))?;
        let dir = "flatpak";
        self.mkdirs(dir);
        let ref_rel = alloc::format!("{dir}/{id}.flatpakref");
        if !self.write_rel(&ref_rel, &data, false) {
            return Err("the Programs volume rejected the Flatpak ref".into());
        }
        if !self.rel_exists("usr/bin/flatpak") {
            self.install_packages("flatpak", now, &mut Vec::new())
                .map_err(|e| alloc::format!("Flatpak CLI is required and its Ubuntu closure failed: {e}"))?;
            if !self.rel_exists("usr/bin/flatpak") {
                return Err("flatpak installed, but /programs/usr/bin/flatpak is missing".into());
            }
        }
        let ref_path = Self::inner(&ref_rel);
        let name = data.split(|b| *b == b'\n').find_map(|l| l.strip_prefix(b"Title=")).and_then(|t| core::str::from_utf8(t).ok());
        let name = name.map(|t| t.trim().trim_end_matches(" from flathub")).filter(|t| !t.is_empty()).unwrap_or_else(|| id.rsplit('.').next().unwrap_or(id));
        let get = alloc::format!("if ! /usr/bin/flatpak info --user {id} >/dev/null 2>&1; then echo 'Installing {id} from Flathub'; /usr/bin/flatpak install --user --assumeyes --from '{ref_path}' || exit 1; fi");
        if !self.write_script(&Self::flatpak_script(id, "install"), &alloc::format!("{get}\necho '{id} is installed. Open it from Start.'\n")) {
            return Err("the Programs volume rejected the Flathub installer".into());
        }
        // (Started before it was installed, or after that failed, it installs first.)
        let run = alloc::format!("{get}; exec /usr/bin/flatpak run --user {id} \"$@\"");
        if !self.register(id, name, &FLATPAK_ENV, &["/bin/sh".into(), "-c".into(), run, "sh".into()], false) {
            return Err("the Programs volume rejected the Flathub launcher".into());
        }
        self.setup = Some(self.root_path(&Self::flatpak_script(id, "install")));
        self.status = alloc::format!("{name}: Flatpak downloads and installs it now, in a terminal window");
        Ok(self.status.clone())
    }

    fn flatpak_script(id: &str, what: &str) -> String {
        alloc::format!("flatpak/{id}.{what}.tty.sh")
    }
    /// A script for the terminal that works with Flatpak.
    fn write_script(&self, rel: &str, body: &str) -> bool {
        let env: String = FLATPAK_ENV.iter().map(|e| alloc::format!("export {e}\n")).collect();
        self.write_rel(rel, alloc::format!("#!/bin/sh\n{env}{body}").as_bytes(), true)
    }

    /// Installs a snap: downloads, verifies SHA3-384, extracts it under `/snap/<name>`, and once each what it needs (its base,
    /// and the runtimes it names). It runs without snapd's confinement ([`loos_pkgd::snaprun`]).
    pub fn install_snap(&mut self, name: &str, _now: i64) -> Result<String, String> {
        use loos_pkgd::snaprun;
        self.ensure_root();
        let (r, skipped) = self.fetch_snap(name)?;
        let runtimes = self.snap_yaml(name).map(|y| snaprun::providers(&y)).unwrap_or_default();
        for need in r.base.iter().chain(&runtimes) {
            if self.snap_yaml(need).is_none() {
                self.fetch_snap(need).map_err(|e| alloc::format!("{name} needs the {need} runtime: {e}"))?;
            }
        }
        let mut added = "it has no app command to start";
        if let Some(l) = snaprun::launcher(name, r.revision, &*self) {
            l.folders.iter().for_each(|f| drop(self.mkdirs(f)));
            self.write_rel(snaprun::SNAPCTL.0, snaprun::SNAPCTL.1.as_bytes(), true);
            if self.register_script(&alloc::format!("snap:{name}"), name, &l.script, l.terminal) {
                added = "Added to Start";
            }
        }
        self.status = format!(
            "snap {} {} (rev {}) - {} files, {} KB. {added}{}",
            r.name,
            r.version,
            r.revision,
            r.files,
            (r.bytes + 1023) / 1024,
            if skipped > 0 { format!(" ({skipped} links skipped)") } else { String::new() }
        );
        Ok(self.status.clone())
    }

    fn snap_yaml(&self, name: &str) -> Option<String> {
        self.read_rel(&format!("snap/{name}/meta/snap.yaml"), 1 << 20).and_then(|b| String::from_utf8(b).ok())
    }

    /// Downloads, verifies (SHA3-384) and extracts one snap into `snap/<name>`.
    fn fetch_snap(&mut self, name: &str) -> Result<(loos_pkgd::snapstore::SnapInstallReport, usize), String> {
        if name.is_empty() || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
            return Err("that is not a snap name".into());
        }
        let rel = alloc::format!("snap/{name}");
        self.mkdirs(&rel);
        let dir = self.root_path(&rel);
        let mut sink = FsSink::new(self.be.0.cast(), &dir);
        let mut t = WebTransport;
        match loos_pkgd::snapstore::install(name, &mut t, &mut sink) {
            Ok(r) => Ok((r, sink.skipped_symlinks)),
            Err(e) => {
                self.status = format!("Snap install failed: {}", explain(&e));
                Err(self.status.clone())
            }
        }
    }

    /// Removes an installed app: its Start entry, launcher and files.
    pub fn remove(&mut self, name: &str) -> Result<String, String> {
        self.ensure_root();
        let title = self.installed_apps().find(|h| h.id == name.strip_prefix("choco:").unwrap_or(name)).map_or_else(|| name.to_string(), |h| h.name);
        self.unregister(name);
        if self.windows_version(name).is_some() {
            let entries = self.read_rel(&Self::note(name, "uninstall"), 64 << 10).map(|b| String::from_utf8_lossy(&b).into_owned()).unwrap_or_default();
            let registry: Vec<String> = ["system.reg", "user.reg"].iter().filter_map(|f| Some(String::from_utf8_lossy(&self.read_rel(&alloc::format!("home/.wine/{f}"), 32 << 20)?).into_owned())).collect();
            // (Wine's own uninstaller asks, whatever it is told.)
            let commands: Vec<Vec<String>> = entries.lines().filter(|l| !l.is_empty()).map(|l| registry.iter().find_map(|r| catalog::uninstall_command(r, l)).unwrap_or_else(|| ["uninstaller", "--remove", l].map(String::from).to_vec())).collect();
            for f in [Self::note(name, "installed"), Self::note(name, "uninstall"), Self::windows_dir(name)] {
                self.delete(&f);
            }
            if !commands.is_empty() {
                // Its own uninstaller does it. What it is to take away: its shortcut.
                let shortcut: Vec<String> = self.traces().into_iter().filter(|t| t.ends_with(&alloc::format!("/{title}.lnk"))).collect();
                if self.start_job(Work { key: name.into(), title: title.clone(), version: String::new(), removes: true, before: shortcut, looks: 0 }, &commands) {
                    self.status = alloc::format!("{title}: its uninstaller runs now");
                    return Ok(self.status.clone());
                }
            }
        }
        if self.rel_exists(&format!("flatpak/{name}.flatpakref")) {
            // What Flatpak installed it also takes away, with the runtimes nobody else needs.
            let rel = Self::flatpak_script(name, "remove");
            self.write_script(&rel, &format!("/usr/bin/flatpak uninstall --user --assumeyes --delete-data {name}\n/usr/bin/flatpak uninstall --user --assumeyes --unused\n"));
            self.setup = Some(self.root_path(&rel));
            for f in [format!("flatpak/{name}.flatpakref"), Self::flatpak_script(name, "install")] {
                // SAFETY: path is NUL-terminated.
                self.be.with(|b| unsafe { be_fs_remove(b, cs(&self.root_path(&f)).as_ptr()) });
            }
        }
        if let Some(dir) = name.strip_prefix("snap:").map(|n| format!("snap/{n}")) {
            // SAFETY: path is NUL-terminated.
            self.be.with(|b| unsafe { be_fs_remove(b, cs(&self.root_path(&dir)).as_ptr()) });
        }
        if self.db.version(name).is_some() {
            let plan = self.db.plan_remove(name).map_err(|e| alloc::format!("remove {name}: {e:?}"))?;
            for f in &plan.delete {
                // SAFETY: path is NUL-terminated.
                self.be.with(|b| unsafe { be_fs_remove(b, cs(&self.full(f)).as_ptr()) });
            }
            let _ = self.db.remove(name);
            self.save_db();
        }
        self.status = alloc::format!("{title} was removed");
        Ok(self.status.clone())
    }

    fn full(&self, rel: &str) -> String {
        if self.root.is_empty() {
            alloc::format!("/{}", rel.trim_start_matches('/'))
        } else {
            alloc::format!("{}/{}", self.root, rel.trim_start_matches('/'))
        }
    }

    fn save_db(&self) {
        self.mkdirs(DB_DIR);
        self.write_rel(DB_FILE, self.db.to_text().as_bytes(), false);
    }

    /// Packages the install under way has done, and all of them.
    pub fn progress(&self) -> (u32, u32) {
        (self.progress[0].load(Ordering::Relaxed), self.progress[1].load(Ordering::Relaxed))
    }

    /// Current status line for the Store.
    pub fn status(&self) -> &str {
        &self.status
    }

    /// Number of indexed packages.
    pub fn packages(&self) -> usize {
        self.service.package_count()
    }

    /// Release label (`Ubuntu noble`).
    pub fn label(&self) -> &str {
        if self.service.label.is_empty() { "Ubuntu" } else { &self.service.label }
    }

    /// True once an index is loaded.
    pub fn ready(&self) -> bool {
        self.service.ready()
    }

    /// True when the loaded index has this apt package name.
    pub fn has_package(&self, name: &str) -> bool {
        self.service.find(name).is_some()
    }

    /// True when the Release was OpenPGP-verified.
    pub fn signed(&self) -> bool {
        self.service.signed
    }

    /// Number of apt packages in the ownership DB.
    pub fn installed_count(&self) -> usize {
        self.db.packages().count()
    }

    /// True when apt owns a package record or the app has a launcher.
    pub fn is_installed(&self, name: &str) -> bool {
        self.db.version(name).is_some() || self.script_of(name).is_some() || self.rel_exists(&Self::note(name, "installed"))
    }

    /// The installer the last install needs run, once.
    pub fn take_setup(&mut self) -> Option<String> {
        self.setup.take()
    }

    /// The apps installed from a source, from the Start list.
    pub fn installed_apps(&self) -> impl Iterator<Item = RemoteHit> + '_ {
        self.apps_list().lines().filter_map(|l| {
            let mut f = l.split('|');
            let (_, name, _, kw) = (f.next()?, f.next()?, f.next()?, f.next()?);
            let key = kw.strip_prefix("installed ")?;
            let (origin, id) = match key.strip_prefix("snap:") {
                Some(n) => (Origin::Snap, n),
                None if key.starts_with("choco:") => (Origin::Chocolatey, &key[6..]),
                None if self.db.version(key).is_some() => (Origin::Ubuntu, key),
                None if self.windows_version(key).is_some() => (Origin::Winget, key),
                None => (Origin::Flathub, key),
            };
            Some(RemoteHit { origin, id: id.into(), name: name.into(), publisher: String::new(), version: self.db.version(key).map(String::from).or_else(|| self.windows_version(key)).unwrap_or_default(), summary: "Installed".into(), description: String::new(), category: String::new() })
        }).collect::<Vec<_>>().into_iter()
    }

    /// The launcher of an installed app, as a `/programs/...` path.
    pub fn launch(&self, name: &str) -> Option<String> {
        self.script_of(name).map(|r| self.root_path(&r))
    }
}

/// The parts of a freedesktop `.desktop` file Start needs.
struct DesktopEntry {
    name: String,
    argv: Vec<String>,
    terminal: bool,
}

impl DesktopEntry {
    fn parse(text: &str) -> Option<Self> {
        let (mut name, mut argv, mut terminal, mut main) = (String::new(), Vec::new(), false, false);
        for line in text.lines().map(str::trim) {
            if line.starts_with('[') {
                main = line == "[Desktop Entry]";
                continue;
            }
            let Some((k, v)) = line.split_once('=').filter(|_| main) else { continue };
            match k.trim_end() {
                "Name" => name = v.trim().into(),
                // Field codes (%U, %f) name files to open; Start passes none.
                "Exec" => argv = v.split_whitespace().filter(|a| !a.starts_with('%')).map(|a| a.trim_matches('"').to_string()).collect(),
                "Terminal" => terminal = v.trim() == "true",
                "NoDisplay" | "Hidden" if v.trim() == "true" => return None,
                _ => {}
            }
        }
        (!name.is_empty() && !argv.is_empty()).then_some(Self { name, argv, terminal })
    }
}

/// One app from a live catalogue (Ubuntu, Snap, Flathub or Winget).
#[derive(Clone, Debug)]
pub struct RemoteHit {
    /// Source.
    pub origin: Origin,
    /// Source identifier (package, snap name, flatpak id, winget id).
    pub id: String,
    /// Display name.
    pub name: String,
    /// Publisher.
    pub publisher: String,
    /// Version.
    pub version: String,
    /// One-line summary.
    pub summary: String,
    /// Description.
    pub description: String,
    /// Category.
    pub category: String,
}

impl RemoteHit {
    fn from_app(a: catalog::RemoteApp) -> Self {
        Self {
            origin: a.origin,
            id: a.id.clone(),
            name: if a.name.is_empty() { a.id.clone() } else { a.name },
            publisher: a.publisher,
            version: a.version,
            summary: a.summary,
            description: a.description,
            category: a.category,
        }
    }
}

/// Of an installer's shortcuts or programs the one that is the app `title`: called so, or the first that is nothing else.
fn best<'a>(paths: impl Iterator<Item = &'a str>, title: &str) -> Option<&'a str> {
    const NOT: [&str; 20] = ["unins", "remove ", "setup", "install", "update", "crash", "report", "help", "manual", "readme", "read me", "release notes", "license", "website", "web site", "documentation", "homepage", "faq", "vc_redist", "elevate"];
    let words: Vec<String> = title.to_lowercase().split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).map(String::from).collect();
    paths.enumerate().filter_map(|(i, p)| {
        let file = p.rsplit('/').next()?.to_lowercase();
        let name = file.rsplit_once('.').map_or(file.as_str(), |f| f.0);
        if NOT.iter().any(|n| name.contains(n) && !title.to_lowercase().contains(n)) {
            return None;
        }
        let hits = words.iter().filter(|w| name.contains(w.as_str())).count();
        Some(((usize::MAX - hits, name.len(), i), p))
    }).min().map(|b| b.1)
}

/// The first `Executable="..."` an AppxManifest declares: the app's entry point.
fn declared_executable(manifest: &[u8]) -> Option<&str> {
    let text = core::str::from_utf8(manifest).ok()?;
    let at = text.find("Executable=\"")? + "Executable=\"".len();
    let rest = &text[at..];
    let end = rest.find('"')?;
    Some(&rest[..end])
}

fn explain(e: &Error) -> String {
    match e {
        Error::SourceRejected(m) => (*m).into(),
        Error::BadUrl => "the repository returned an unsafe path".into(),
        Error::Transport => web_error(),
        Error::TooLarge => "the mirror response is larger than this transport allows".into(),
        Error::Parse => "the mirror metadata could not be parsed".into(),
        Error::Hash => "a SHA-256/size check failed; nothing was installed".into(),
        Error::Signature(m) => alloc::format!("OpenPGP signature refused: {m}"),
        Error::NoKey => "the Release signature is from a key that is not in the trusted keyring".into(),
        Error::Release(m) => alloc::format!("Release refused: {m}"),
        Error::NotFound => "package not found in the configured index".into(),
        Error::Compression => "the package uses an unsupported data.tar compression".into(),
        Error::Archive => "the .deb payload is malformed or a file would not fit the volume".into(),
        Error::Script(m) => (*m).into(),
        Error::Sink => "the filesystem rejected a package file".into(),
    }
}

fn now_unix_kernel() -> i64 {
    #[cfg(target_os = "none")]
    {
        extern "C" {
            fn rtc_unix() -> u64;
        }
        // SAFETY: kernel RTC accessor.
        return unsafe { rtc_unix() as i64 };
    }
    #[cfg(not(target_os = "none"))]
    {
        // Host tests do not need a wall clock; the service then skips Release date checks.
        0
    }
}

/// Unix time for Release checks (0 on the host, where tests inject their own timestamp).
pub fn now_unix() -> i64 {
    now_unix_kernel()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::FSA_EXEC;
    use crate::backend_mem::MemBackend;
    use loos_dpkg::archive::Sink as _;

    #[test]
    fn sink_writes_and_marks_executables() {
        let mut m = MemBackend::new();
        m.add_node("/usr", true, 0, 1, 0);
        m.add_node("/usr/bin", true, 0, 1, 0);
        let be = m.vtable();
        let p = &be as *const ShellBackend;
        let mut sink = FsSink::new(p as *const c_void, "");
        sink.file("usr/bin/hello", 0o755, b"#!/bin/sh\necho hello\n").unwrap();
        let mut out = [0u8; 32];
        // SAFETY: out is writable for its length.
        let n = unsafe { be_fs_read(p, cs("/usr/bin/hello").as_ptr(), out.as_mut_ptr().cast(), out.len()) };
        assert_eq!(&out[..n as usize], b"#!/bin/sh\necho hello\n");
        assert!(be.fs_set_exec(cs("/usr/bin/hello").as_ptr(), true));
        assert_eq!(sink.execs, ["usr/bin/hello"]);
    }

    #[test]
    fn defaults_to_ubuntu_when_sources_are_missing() {
        let mut m = MemBackend::new();
        let be = m.vtable();
        let d = Pkgd::new(&be as *const ShellBackend as *const c_void);
        assert!(d.status().contains("Ubuntu"));
        assert_eq!(d.packages(), 0);
    }

    struct RefOnly(Vec<String>);
    impl Transport for RefOnly {
        fn get(&mut self, url: &str, _max: usize) -> Result<Vec<u8>, loos_pkgd::Error> {
            self.0.push(url.to_string());
            Ok(b"[Flatpak Ref]\nName=org.test.App\nBranch=stable\n".to_vec())
        }
    }

    /// A stored (uncompressed) ZIP with the given files, enough for the Winget portable path.
    fn stored_zip(files: &[(&str, &[u8])]) -> Vec<u8> {
        let mut out = Vec::new();
        let mut central = Vec::new();
        for (name, data) in files {
            let off = out.len() as u32;
            let crc = loos_msix::zip::crc32(data);
            out.extend_from_slice(b"PK\x03\x04");
            out.extend_from_slice(&20u16.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(&0x21u16.to_le_bytes());
            out.extend_from_slice(&crc.to_le_bytes());
            out.extend_from_slice(&(data.len() as u32).to_le_bytes());
            out.extend_from_slice(&(data.len() as u32).to_le_bytes());
            out.extend_from_slice(&(name.len() as u16).to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(name.as_bytes());
            out.extend_from_slice(data);
            central.extend_from_slice(b"PK\x01\x02");
            central.extend_from_slice(&20u16.to_le_bytes());
            central.extend_from_slice(&20u16.to_le_bytes());
            central.extend_from_slice(&0u16.to_le_bytes());
            central.extend_from_slice(&0u16.to_le_bytes());
            central.extend_from_slice(&0u16.to_le_bytes());
            central.extend_from_slice(&0x21u16.to_le_bytes());
            central.extend_from_slice(&crc.to_le_bytes());
            central.extend_from_slice(&(data.len() as u32).to_le_bytes());
            central.extend_from_slice(&(data.len() as u32).to_le_bytes());
            central.extend_from_slice(&(name.len() as u16).to_le_bytes());
            central.extend_from_slice(&0u16.to_le_bytes());
            central.extend_from_slice(&0u16.to_le_bytes());
            central.extend_from_slice(&0u16.to_le_bytes());
            central.extend_from_slice(&0u16.to_le_bytes());
            central.extend_from_slice(&0u32.to_le_bytes());
            central.extend_from_slice(&off.to_le_bytes());
            central.extend_from_slice(name.as_bytes());
        }
        let cd_off = out.len() as u32;
        out.extend_from_slice(&central);
        out.extend_from_slice(b"PK\x05\x06");
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&(files.len() as u16).to_le_bytes());
        out.extend_from_slice(&(files.len() as u16).to_le_bytes());
        out.extend_from_slice(&(central.len() as u32).to_le_bytes());
        out.extend_from_slice(&cd_off.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out
    }

    fn winget_mem() -> MemBackend {
        let mut m = MemBackend::new();
        for (path, dir) in [("/programs", true), ("/programs/winget", true), ("/programs/usr", true), ("/programs/usr/bin", true), ("/programs/usr/bin/wine64", false)] {
            m.add_node(path, dir, 0, 1, if dir { 0 } else { FSA_EXEC });
        }
        m
    }

    #[test]
    fn winget_portable_package_is_verified_extracted_and_launched_through_wine() {
        let zip = stored_zip(&[
            ("readme.txt", b"hello"),
            ("Uninstall.exe", b"MZ unused"),
            ("Tool.exe", b"MZ tool"),
        ]);
        let inst = Installer {
            arch: "x64".into(),
            kind: "zip".into(),
            url: "https://example.invalid/Tool.zip".into(),
            sum: Checksum::Sha256(loos_pkgstate::sha256::hex(&loos_pkgstate::sha256::digest(&zip))),
            silent: None,
            program: None,
            installs: false,
        };
        let mut m = winget_mem();
        let be = m.vtable();
        let mut d = Pkgd::new(&be as *const ShellBackend as *const c_void);
        let msg = d.install_windows("Vendor.Tool", "Tool", "1.0", &inst, &zip, 0).unwrap();
        assert!(msg.contains("verified") && msg.contains("Added to Start"), "{msg}");
        assert!(d.is_installed("Vendor.Tool"));
        assert_eq!(d.launch("Vendor.Tool").as_deref(), Some("/programs/var/lib/loos-apps/Vendor.Tool.sh"));
        assert_eq!(d.take_setup(), None, "a portable app has no installer to run");
        let text = String::from_utf8(d.read_rel("var/lib/loos-apps/Vendor.Tool.sh", 4096).unwrap()).unwrap();
        // The uninstaller is skipped; paths are the ones the compatibility session sees.
        assert!(text.contains("'/usr/bin/wine64' 'start' '/wait' '/unix' '/winget/Vendor.Tool/app/Tool.exe'"), "{text}");
        assert!(!text.contains("Uninstall") && !text.contains("/programs"), "{text}");
        assert!(text.contains("export WINEPREFIX='/home/.wine'"), "{text}");
        let apps: Vec<_> = d.installed_apps().collect();
        assert_eq!((apps.len(), apps[0].id.as_str(), apps[0].origin), (1, "Vendor.Tool", Origin::Winget));
        assert_eq!(d.apps_list(), "app|Tool|/programs/var/lib/loos-apps/Vendor.Tool.sh|installed Vendor.Tool\n");
        d.remove("Vendor.Tool").unwrap();
        assert!(!d.is_installed("Vendor.Tool") && d.apps_list().is_empty());
    }

    #[test]
    fn a_windows_installer_runs_and_its_shortcut_goes_to_start() {
        let mut m = winget_mem();
        let be = m.vtable();
        let mut d = Pkgd::new(&be as *const ShellBackend as *const c_void);
        let menu = "home/.wine/drive_c/ProgramData/Microsoft/Windows/Start Menu/Programs";
        d.write_rel(&alloc::format!("{menu}/Other.lnk"), b"L", false);
        let inst = Installer { arch: "neutral".into(), kind: "exe".into(), url: String::new(), sum: Checksum::Checked, silent: Some("/S /x=\"a b\"".into()), program: None, installs: true };
        d.install_windows("choco:7zip", "7-Zip", "26.6", &inst, b"MZ setup", 0).unwrap();
        assert_eq!(d.take_setup().as_deref(), Some("/programs/var/lib/loos-apps/choco-7zip.job.sh"));
        let script = String::from_utf8(d.read_rel("var/lib/loos-apps/choco-7zip.job.sh", 4096).unwrap()).unwrap();
        assert!(script.contains("$w '/chocolatey/7zip/installer.exe' '/S' '/x=a b' || code=$?\n"), "{script}");
        assert!(d.works_on("choco:7zip") && !d.is_installed("choco:7zip") && d.check_jobs().is_none(), "it still runs");
        // What the installer leaves.
        for f in ["7-Zip Help.lnk", "7-Zip File Manager.lnk", "Uninstall 7-Zip.lnk"] {
            d.write_rel(&alloc::format!("{menu}/7-Zip/{f}"), b"L", false);
        }
        d.write_rel("var/lib/loos-apps/choco-7zip.before", b"Old|||Old App\r\n", false);
        d.write_rel("var/lib/loos-apps/choco-7zip.after", b"Old|||Old App\r\n7-Zip|||7-Zip 26.06\r\n", false);
        d.write_rel("var/lib/loos-apps/choco-7zip.done", b"0\n", false);
        assert_eq!(d.check_jobs(), Some(Ok("7-Zip File Manager is installed and in Start".into())));
        assert!(!d.has_jobs() && d.apps_list().starts_with("app|7-Zip File Manager|/programs/var/lib/loos-apps/choco-7zip.sh|"));
        let apps: Vec<_> = d.installed_apps().collect();
        assert_eq!((apps.len(), apps[0].id.as_str(), apps[0].origin, apps[0].version.as_str()), (1, "7zip", Origin::Chocolatey, "26.6"));
        // Its own uninstaller takes it away.
        d.write_rel("home/.wine/system.reg", b"[Software\\\\Uninstall\\\\7-Zip] 1\n\"UninstallString\"=\"C:\\\\Program Files\\\\7-Zip\\\\Uninstall.exe\"\n", false);
        d.remove("choco:7zip").unwrap();
        let script = String::from_utf8(d.read_rel("var/lib/loos-apps/choco-7zip.job.sh", 4096).unwrap()).unwrap();
        assert!(script.contains("$w 'C:\\Program Files\\7-Zip\\Uninstall.exe' '/S' || code=$?\n"), "{script}");
        assert!(!d.is_installed("choco:7zip") && d.apps_list().is_empty());
        d.write_rel("var/lib/loos-apps/choco-7zip.done", b"0\n", false);
        assert!(d.check_jobs().is_none(), "its shortcut is still there: a moment");
        d.delete(&alloc::format!("{menu}/7-Zip"));
        assert_eq!(d.check_jobs(), Some(Ok("7-Zip File Manager was removed".into())));
    }

    #[test]
    fn an_installer_that_fails_leaves_nothing() {
        let mut m = winget_mem();
        let be = m.vtable();
        let mut d = Pkgd::new(&be as *const ShellBackend as *const c_void);
        let inst = Installer { arch: "x64".into(), kind: "nullsoft".into(), url: "https://e/a.exe?x=/b".into(), sum: Checksum::Checked, silent: None, program: None, installs: true };
        d.install_windows("A.B", "B", "1", &inst, b"MZ", 0).unwrap();
        d.write_rel("var/lib/loos-apps/A.B.done", b"2\n", false);
        let end = (0..20).find_map(|_| d.check_jobs());
        assert!(matches!(&end, Some(Err(e)) if e.contains("code 2")), "{end:?}");
        assert!(!d.is_installed("A.B") && !d.rel_exists("winget/A.B/a.exe"));
    }

    #[test]
    fn the_right_program_of_an_ubuntu_package_is_the_app() {
        let mut m = winget_mem();
        let be = m.vtable();
        let mut d = Pkgd::new(&be as *const ShellBackend as *const c_void);
        let mut started = |name: &str, files: &[(&str, &str)]| {
            files.iter().for_each(|(p, t)| assert!(d.write_rel(p, t.as_bytes(), true)));
            assert!(d.register_deb(name, &files.iter().map(|f| f.0.to_string()).collect::<Vec<_>>()));
            let script = d.script_of(name).unwrap();
            String::from_utf8(d.read_rel(&script, 4096).unwrap()).unwrap().lines().last().unwrap().to_string()
        };
        let entry = |name: &str, exec: &str| alloc::format!("[Desktop Entry]\nName={name}\nExec={exec}\n");
        assert_eq!(started("foot", &[("usr/share/applications/foot-server.desktop", &entry("Foot Server", "foot --server")), ("usr/share/applications/foot.desktop", &entry("Foot", "foot"))]), "exec 'foot' \"$@\"");
        assert_eq!(started("ripgrep", &[("usr/bin/other", "x"), ("usr/bin/rip", "x")]), "exec '/usr/bin/rip' \"$@\"");
    }

    #[test]
    fn the_right_shortcut_is_the_app() {
        let of = |l: &[&'static str], t: &str| best(l.iter().copied(), t);
        assert_eq!(of(&["m/VLC/Documentation.lnk", "m/VLC/VideoLAN Website.lnk", "m/VLC/VLC media player skinned.lnk", "m/VLC/VLC media player.lnk"], "VLC media player"), Some("m/VLC/VLC media player.lnk"));
        assert_eq!(of(&["p/uninstall.exe", "p/thing.exe"], "Something else"), Some("p/thing.exe"));
        assert_eq!(of(&["p/uninstall.exe"], "X"), None);
    }

    #[test]
    fn an_msixbundle_unpacks_the_x64_package() {
        let manifest = br#"<Package><Applications><Application Executable="Main.exe" EntryPoint="App"/></Applications></Package>"#;
        let inner_x64 = stored_zip(&[("AppxManifest.xml", manifest), ("z.exe", b"MZ helper"), ("Main.exe", b"MZ x64")]);
        let inner_arm = stored_zip(&[("App.exe", b"MZ arm64")]);
        let bundle = stored_zip(&[("App_x64.msix", &inner_x64), ("App_arm64.msix", &inner_arm)]);
        let inst = Installer {
            arch: "x64".into(),
            kind: "msix".into(),
            url: "https://example.invalid/App.msixbundle".into(),
            sum: Checksum::Sha256(loos_pkgstate::sha256::hex(&loos_pkgstate::sha256::digest(&bundle))),
            silent: None,
            program: None,
            installs: false,
        };
        let mut m = winget_mem();
        let be = m.vtable();
        let mut d = Pkgd::new(&be as *const ShellBackend as *const c_void);
        d.install_windows("Vendor.App", "App", "1.0", &inst, &bundle, 0).unwrap();
        let text = String::from_utf8(d.read_rel("var/lib/loos-apps/Vendor.App.sh", 4096).unwrap()).unwrap();
        // The declared entry point wins over the shortest .exe in the package.
        assert!(text.contains("/app/App_x64/Main.exe"), "{text}");
    }

    #[test]
    fn winget_installer_with_a_bad_hash_installs_nothing() {
        let zip = stored_zip(&[("Tool.exe", b"MZ tool")]);
        let inst = Installer {
            arch: "x64".into(),
            kind: "zip".into(),
            url: "https://example.invalid/Tool.zip".into(),
            sum: Checksum::Sha256("0".repeat(64)),
            silent: None,
            program: None,
            installs: false,
        };
        let mut m = winget_mem();
        let be = m.vtable();
        let mut d = Pkgd::new(&be as *const ShellBackend as *const c_void);
        let err = d.install_windows("Vendor.Tool", "Tool", "1.0", &inst, &zip, 0).unwrap_err();
        assert!(err.contains("Checksum mismatch"), "{err}");
        assert!(!d.is_installed("Vendor.Tool"));
        assert_eq!(d.launch("Vendor.Tool"), None);
    }

    #[test]
    fn flathub_install_writes_a_launcher_that_uses_the_programs_volume() {
        let mut m = MemBackend::new();
        for (path, dir) in [("/programs", true), ("/programs/usr", true), ("/programs/usr/bin", true), ("/programs/usr/bin/flatpak", false), ("/programs/flatpak", true)] {
            m.add_node(path, dir, 0, 1, if dir { 0 } else { FSA_EXEC });
        }
        let be = m.vtable();
        let mut d = Pkgd::new(&be as *const ShellBackend as *const c_void);
        let mut t = RefOnly(Vec::new());
        let msg = d.install_flathub_with(&mut t, "org.test.App", 0).unwrap();
        assert!(msg.contains("in a terminal window"), "{msg}");
        assert_eq!(t.0, ["https://dl.flathub.org/repo/appstream/org.test.App.flatpakref".to_string()]);
        assert_eq!(d.launch("org.test.App").as_deref(), Some("/programs/var/lib/loos-apps/org.test.App.sh"));
        assert_eq!(d.take_setup().as_deref(), Some("/programs/flatpak/org.test.App.install.tty.sh"), "the download begins at once, where it can be seen");
        let setup = String::from_utf8(d.read_rel("flatpak/org.test.App.install.tty.sh", 4096).unwrap()).unwrap();
        assert!(setup.contains("flatpak install --user --assumeyes --from '/flatpak/org.test.App.flatpakref'") && !setup.contains("/programs"), "{setup}");
        assert!(!d.rel_exists("usr/bin/bwrap"), "the sandbox is Flatpak's own");
        let text = String::from_utf8(d.read_rel("var/lib/loos-apps/org.test.App.sh", 4096).unwrap()).unwrap();
        assert!(text.contains("/flatpak/org.test.App.flatpakref") && !text.contains("/programs"), "{text}");
        assert!(text.contains("export LD_LIBRARY_PATH='/usr/lib/x86_64-linux-gnu:"), "{text}");
        assert!(text.contains("run --user") && text.contains("org.test.App"), "{text}");
        assert!(d.is_installed("org.test.App"));
        d.remove("org.test.App").unwrap();
        assert_eq!(d.take_setup().as_deref(), Some("/programs/flatpak/org.test.App.remove.tty.sh"));
        assert!(!d.is_installed("org.test.App") && !d.rel_exists("flatpak/org.test.App.flatpakref"));
    }

    #[test]
    fn installs_into_the_programs_volume_and_finds_the_binary() {
        let mut m = MemBackend::new();
        m.add_node("/programs", true, 0, 1, 0);
        m.add_node("/programs/usr", true, 0, 1, 0);
        m.add_node("/programs/usr/bin", true, 0, 1, 0);
        m.add_node("/programs/usr/bin/hello", false, 1, 1, FSA_EXEC);
        m.add_node("/var", true, 0, 1, 0);
        m.add_node("/var/lib", true, 0, 1, 0);
        let be = m.vtable();
        let p = &be as *const ShellBackend;
        let mut d = Pkgd::new(&be as *const ShellBackend as *const c_void);
        d.db.install("hello", "2.10", &[("usr/bin/hello", false)]).unwrap();
        assert_eq!(d.root, "/programs");
        assert_eq!(d.launch("hello"), None, "no Start entry until registered");
        assert!(d.register_deb("hello", &["usr/bin/hello".into()]));
        assert_eq!(d.launch("hello").as_deref(), Some("/programs/var/lib/loos-apps/hello.tty.sh"));
        let e = DesktopEntry::parse("[Desktop Entry]\nName=Foot\nExec=foot %U\n[Desktop Action x]\nName=Other\n").unwrap();
        assert_eq!((e.name.as_str(), e.argv.as_slice(), e.terminal), ("Foot", &["foot".to_string()][..], false));
        let mut sink = FsSink::new(p as *const c_void, "/programs");
        sink.file("usr/share/doc/hello/README", 0o644, b"hi").unwrap();
        assert_eq!(sink.paths, [("usr/share/doc/hello/README".to_string(), false)]);
        let mut out = [0u8; 8];
        // SAFETY: out is writable for its length.
        let n = unsafe { be_fs_read(p, cs("/programs/usr/share/doc/hello/README").as_ptr(), out.as_mut_ptr().cast(), out.len()) };
        assert_eq!(&out[..n as usize], b"hi");
    }
}
