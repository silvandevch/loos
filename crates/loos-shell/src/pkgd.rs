//! Shell bridge for `pkgd`: HTTPS transport, apt source file, package sink and ownership.
//!
//! The package decisions remain in `loos-pkgd`; this file adapts them to the LoOS desktop:
//! fetch through the native web client, read `/etc/apt/sources.list`, install into the writable
//! compat Programs volume when it is mounted, persist ownership, and locate a runnable binary.

use crate::backend::{be_fs_mkdir, be_fs_read, be_fs_remove, be_fs_write, FsEntry, ShellBackend};
use crate::work::inside;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::ffi::{c_char, c_void};
use loos_pkgd::catalog::{self, Origin};
use loos_pkgd::{parse_sources, Error, Service, Source, Transport};
use loos_pkgstate::ownership::Db;

/// Both live on the volume the files are installed to, so the records and the files cannot disagree.
const DB_DIR: &str = "var/lib/loos-pkg";
const DB_FILE: &str = "var/lib/loos-pkg/owned.tsv";
/// One launcher script per installed app, and `apps.tsv` listing them for Start (inventory format).
pub const APPS_DIR: &str = "var/lib/loos-apps";
pub const APPS_LIST: &str = "var/lib/loos-apps/apps.tsv";
/// Largest single download (Ubuntu's `libwine` alone is 105 MB).
const MAX_DOWNLOAD: usize = 192 << 20;

extern "C" {
    fn loos_web_last_error(out: *mut c_char, cap: usize) -> usize;
    fn loos_pkg_fetch(
        url: *const c_char,
        out: *mut c_char,
        cap: usize,
        out_len: *mut usize,
        final_url: *mut c_char,
        final_cap: usize,
        headers: *const c_char,
        max_body: usize,
    ) -> bool;
}

fn cs(s: &str) -> alloc::ffi::CString {
    alloc::ffi::CString::new(s.replace('\0', "")).unwrap_or_default()
}

fn web_error() -> String {
    let mut b = [0u8; 256];
    // SAFETY: b is writable for its length.
    let n = inside(|| unsafe { loos_web_last_error(b.as_mut_ptr().cast(), b.len()) });
    if n == 0 {
        "the mirror did not answer (network or TLS failure)".into()
    } else {
        String::from_utf8_lossy(&b[..n.min(b.len())]).into_owned()
    }
}

const BWRAP_SHIM: &[u8] = include_bytes!("../../../tools/bwrap-shim.sh");
/// The smallest system bus Flatpak accepts.
const SYSTEM_BUS: &[u8] = b"<!DOCTYPE busconfig PUBLIC \"-//freedesktop//DTD D-Bus Bus Configuration 1.0//EN\"
 \"http://www.freedesktop.org/standards/dbus/1.0/busconfig.dtd\">
<busconfig>
  <type>system</type>
  <listen>unix:path=/run/dbus/system_bus_socket</listen>
  <auth>EXTERNAL</auth>
  <policy context=\"default\">
    <allow user=\"*\"/><allow own=\"*\"/><allow send_destination=\"*\"/><allow receive_sender=\"*\"/>
  </policy>
</busconfig>
";

/// Raw HTTPS transport over the native web client, with a caller-selected body limit.
pub struct WebTransport;

impl Transport for WebTransport {
    fn get(&mut self, url: &str, max: usize) -> Result<Vec<u8>, Error> {
        self.get_headers(url, max, &[])
    }

    fn get_headers(&mut self, url: &str, max: usize, headers: &[(&str, &str)]) -> Result<Vec<u8>, Error> {
        let cap = max.saturating_add(1 << 20).clamp(1 << 16, MAX_DOWNLOAD);
        let mut out = alloc::vec![0u8; cap];
        let mut out_len = 0usize;
        let mut final_url = [0u8; 512];
        let u = cs(url);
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
        let h = cs(&hs);
        // SAFETY: buffers are valid for their lengths; url/headers are NUL-terminated. This is
        // the raw package path: no browser deflate and a caller-selected body cap.
        let ok = inside(|| unsafe { loos_pkg_fetch(u.as_ptr(), out.as_mut_ptr().cast(), out.len(), &mut out_len, final_url.as_mut_ptr().cast(), final_url.len(), h.as_ptr(), max) });
        if !ok || out_len == 0 || out_len > out.len() {
            return Err(Error::Transport);
        }
        out.truncate(out_len);
        Ok(out)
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
}

impl FsSink {
    /// Creates a sink for a backend and install root.
    pub fn new(be: *const c_void, root: &str) -> Self {
        Self { be: Be(be as *const ShellBackend), root: root.trim_end_matches('/').to_string(), files: 0, skipped_symlinks: 0, paths: Vec::new(), execs: Vec::new() }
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

    fn ensure_parent(&self, rel: &str) {
        let Some((dir, _)) = rel.rsplit_once('/') else { return };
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
        let p = cs(&self.full(path));
        // SAFETY: NUL-terminated path; existing directories are fine.
        self.be.with(|b| unsafe { be_fs_mkdir(b, p.as_ptr()) });
        self.files += 1;
        self.paths.push((path.trim_start_matches('/').to_string(), true));
        Ok(())
    }

    fn file(&mut self, path: &str, mode: u32, data: &[u8]) -> Result<(), ()> {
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
    /// A Windows installer the last install staged, waiting to be run once.
    setup: Option<String>,
    /// Parsed Winget source index, fetched once from Microsoft's cache.
    winget: Option<Arc<loos_pkgd::wingetidx::Index>>,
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
        let service = if sources.iter().any(|s| s.enabled) { Service::new(sources) } else { Service::new(alloc::vec![Source::ubuntu("noble")]) };
        let mut ent = FsEntry::EMPTY;
        // SAFETY: ent is writable; path is NUL-terminated.
        let root = if unsafe { (*be).fs_stat(cs("/programs").as_ptr(), &mut ent) } && ent.is_dir { "/programs".to_string() } else { String::new() };
        let status = if service.sources.iter().any(|s| s.enabled) { "Ubuntu mirror configured" } else { "No package source configured" }.to_string();
        let mut d = Self { be: Be(be), service: Arc::new(service), status, root, db: Db::default(), setup: None, winget: None };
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
        for pkg in plan {
            if loos_pkgd::service::BASE_PACKAGES.contains(&pkg.as_str()) || self.db.version(&pkg).is_some() {
                continue;
            }
            let mut sink = FsSink::new(self.be.0.cast(), &self.root);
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
        for p in paths.iter().filter(|p| p.starts_with("usr/share/applications/") && p.ends_with(".desktop")) {
            let Some(text) = self.read_rel(p, 64 << 10) else { continue };
            if let Some(e) = DesktopEntry::parse(&String::from_utf8_lossy(&text)) {
                return self.register(name, &e.name, &ENV, &e.argv, e.terminal);
            }
        }
        let bins = [alloc::format!("usr/bin/{name}"), alloc::format!("usr/games/{name}"), alloc::format!("bin/{name}")];
        let bin = bins.iter().find(|b| self.rel_exists(b)).or_else(|| paths.iter().find(|p| p.starts_with("usr/bin/") || p.starts_with("usr/games/")));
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

    /// Queries one live catalogue. Ubuntu reads the loaded index; Snap and Flathub fetch over
    /// HTTPS; Winget downloads and parses its own 23 MiB index once and caches it.
    pub fn search_remote(&mut self, origin: Origin, query: &str, limit: usize) -> Vec<RemoteHit> {
        match origin {
            Origin::Ubuntu => self.search(query, limit).into_iter().map(|h| RemoteHit {
                origin,
                id: h.package.clone(),
                name: h.package,
                publisher: "Ubuntu".into(),
                version: h.version,
                summary: h.description.lines().next().unwrap_or("").into(),
                description: h.description,
                category: h.section,
            }).collect(),
            Origin::Snap => {
                let mut t = WebTransport;
                if query.is_empty() { catalog::snap_featured(&mut t, limit) } else { catalog::snap_search(&mut t, query, limit) }.unwrap_or_default().into_iter().map(RemoteHit::from_app).collect()
            }
            Origin::Flathub => {
                let mut t = WebTransport;
                if query.is_empty() { catalog::flathub_popular(&mut t, limit) } else { catalog::flathub_search(&mut t, query, limit) }.unwrap_or_default().into_iter().map(RemoteHit::from_app).collect()
            }
            Origin::Winget => {
                // The Winget index carries no popularity, so there is nothing to list unasked.
                if query.is_empty() {
                    return Vec::new();
                }
                if self.winget.is_none() {
                    let mut t = WebTransport;
                    self.winget = catalog::winget_index(&mut t).ok().map(Arc::new);
                }
                match &self.winget {
                    Some(idx) => catalog::winget_search(idx, query, limit).into_iter().map(RemoteHit::from_app).collect(),
                    None => Vec::new(),
                }
            }
            Origin::Loos => Vec::new(),
        }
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

    /// Installs a Winget package: fetch the manifest, download the selected installer, verify its
    /// SHA-256, then extract (zip/msix) or stage it with a runnable script. Returns the status line.
    pub fn install_winget(&mut self, id: &str, now: i64) -> Result<String, String> {
        self.ensure_root();
        if self.winget.is_none() {
            let mut t = WebTransport;
            self.winget = catalog::winget_index(&mut t).ok().map(Arc::new);
        }
        let app = self
            .winget
            .as_ref()
            .and_then(|i| i.apps.iter().find(|a| a.id == id))
            .cloned()
            .ok_or_else(|| alloc::format!("{id} is not in the Winget index"))?;
        let mut t = WebTransport;
        let list = catalog::winget_installers(&mut t, &app).map_err(|e| alloc::format!("Winget manifest: {}", explain(&e)))?;
        let inst = catalog::choose_winget_installer(&list).cloned().ok_or_else(|| "the manifest has no x64 installer".to_string())?;
        let data = t.get(&inst.url, MAX_DOWNLOAD - (1 << 20)).map_err(|e| alloc::format!("Download failed: {}", explain(&e)))?;
        self.stage_winget(id, &inst, &data, now)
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

    /// Verifies, extracts or stages already-downloaded Winget installer bytes. Separated from the
    /// network path so the checks and the generated launchers are testable offline.
    fn stage_winget(&mut self, id: &str, inst: &catalog::WingetInstaller, data: &[u8], now: i64) -> Result<String, String> {
        if !loos_pkgstate::sha256::verify(data, &inst.sha256) {
            return Err(alloc::format!("SHA-256 mismatch for {}; nothing was installed", inst.url));
        }
        let dir = alloc::format!("winget/{id}");
        self.mkdirs(&dir);
        let file = inst.url.rsplit('/').next().unwrap_or("installer").split('?').next().unwrap_or("installer");
        let file = file.replace(['/', '\\', ':'], "_");
        let staged = alloc::format!("{dir}/{file}");
        if !self.write_rel(&staged, data, false) {
            return Err("the Programs volume rejected the installer".into());
        }
        // A zip/MSIX is a portable package: extract it and start its program through Wine. Anything
        // else is an installer that Wine has to run first.
        let lower_url = inst.url.to_ascii_lowercase();
        let msi = matches!(inst.kind.as_str(), "msi" | "wix") || lower_url.ends_with(".msi");
        let archive = !msi
            && (matches!(inst.kind.as_str(), "zip" | "msix" | "appx")
                || lower_url.ends_with(".zip")
                || lower_url.ends_with(".msix")
                || lower_url.ends_with(".appx"));
        let portable = if archive { self.unpack_app(data, &alloc::format!("{dir}/app"), 1) } else { None };
        if archive && portable.is_none() {
            return Err(alloc::format!("{file} was verified but holds no Windows program LoOS can start"));
        }
        let extracted = portable.is_some();
        let target = Self::inner(portable.as_deref().unwrap_or(&staged));
        let wine = self.ensure_wine(now)?;
        let mut cmd = crate::openwith::command(crate::openwith::Opener::Windows, &target);
        let at = cmd.iter().position(|a| !a.contains('=')).unwrap_or(0);
        cmd[at] = wine;
        let argv = cmd.split_off(at);
        let mut env: Vec<&str> = cmd.iter().map(String::as_str).collect();
        env.push("LD_LIBRARY_PATH=/usr/lib/x86_64-linux-gnu:/usr/lib");
        let name = id.split_once('.').map_or(id, |(_, n)| n);
        let title = if extracted { name.to_string() } else { alloc::format!("{name} (setup)") };
        if !self.register(id, &title, &env, &argv, false) {
            return Err("the Programs volume rejected the launcher".into());
        }
        if !extracted {
            self.setup = self.launch(id);
        }
        self.status = alloc::format!(
            "winget {} {}: {} ({}), SHA-256 verified{}",
            id,
            inst.arch,
            file,
            if data.len() >= 1 << 20 { alloc::format!("{} MB", data.len() >> 20) } else { alloc::format!("{} KB", (data.len() + 1023) / 1024) },
            if extracted { ", extracted. Added to Start" } else { ". Its installer runs next; the app then appears in Start" }
        );
        Ok(self.status.clone())
    }

    /// Wine, from the compatibility payload when it ships one, else installed from Ubuntu.
    fn ensure_wine(&mut self, now: i64) -> Result<String, String> {
        const AT: [&str; 2] = ["usr/bin/wine64", "usr/lib/wine/wine64"];
        if let Some(p) = AT.iter().find(|p| self.rel_exists(p)) {
            return Ok(Self::inner(p));
        }
        self.install_packages("wine64", now, &mut Vec::new()).map_err(|e| alloc::format!("Windows apps need Wine, and installing it from Ubuntu failed: {e}"))?;
        AT.iter().find(|p| self.rel_exists(p)).map(|p| Self::inner(p)).ok_or_else(|| "Wine installed, but its wine64 program is missing".into())
    }

    /// Installs a Flathub app: download its `flatpakref`, install the Flatpak CLI closure from the
    /// Ubuntu index when it is missing, then leave an executable that adds the remote, installs the
    /// app ref and runs it. Flatpak itself performs the OSTree install; LoOS' bwrap shim makes the
    /// run non-sandboxed and this status line says so instead of implying confinement.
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
        let mut installed_cli = false;
        if !self.rel_exists("usr/bin/flatpak") {
            self.install_packages("flatpak", now, &mut Vec::new())
                .map_err(|e| alloc::format!("Flatpak CLI is required and its Ubuntu closure failed: {e}"))?;
            installed_cli = true;
            if !self.rel_exists("usr/bin/flatpak") {
                return Err("flatpak installed, but /programs/usr/bin/flatpak is missing".into());
            }
        }
        let ref_path = Self::inner(&ref_rel);
        // Ubuntu's bubblewrap needs namespaces LoOS does not have; the shim runs the app unsandboxed.
        if !self.write_rel("usr/bin/bwrap", BWRAP_SHIM, true) || !self.write_rel("flatpak/system.conf", SYSTEM_BUS, false) {
            return Err("the Programs volume rejected the Flatpak support files".into());
        }
        // Flatpak wants a system bus. The first start installs the ref (a large download done by
        // Flatpak itself), then every start runs it.
        let cmd = alloc::format!(
            "set -e; mkdir -p /run/dbus; /usr/bin/dbus-daemon --config-file=/flatpak/system.conf --fork --nopidfile; F=/usr/bin/flatpak; $F remote-add --user --if-not-exists flathub https://dl.flathub.org/repo/flathub.flatpakrepo; $F info --user {id} >/dev/null 2>&1 || $F install --user --noninteractive '{ref_path}'; exec $F run --user --no-session-bus --no-a11y-bus --no-documents-portal {id}"
        );
        let env = ["HOME=/home/user", "LD_LIBRARY_PATH=/usr/lib/x86_64-linux-gnu:/usr/lib:/usr/libexec", "XDG_DATA_HOME=/home/.local/share", "DBUS_SYSTEM_BUS_ADDRESS=unix:path=/run/dbus/system_bus_socket"];
        let name = id.rsplit('.').next().unwrap_or(id);
        if !self.register(id, name, &env, &["/bin/sh".into(), "-c".into(), cmd], true) {
            return Err("the Programs volume rejected the Flathub launcher".into());
        }
        self.status = alloc::format!(
            "Flathub {id}: {}ref saved. Added to Start; the first start downloads it through Flatpak (unsandboxed)",
            if installed_cli { "Flatpak installed from Ubuntu, " } else { "" }
        );
        Ok(self.status.clone())
    }

    /// Installs a Snap Store package (non-sandboxed): downloads, verifies SHA3-384, extracts
    /// SquashFS under `/programs/snap/<name>` and remembers the default app command.
    pub fn install_snap(&mut self, name: &str, _now: i64) -> Result<String, String> {
        self.ensure_root();
        let (r, skipped) = self.fetch_snap(name)?;
        // A snap is built against its base snap's libraries: fetch that too, once.
        if let Some(base) = &r.base {
            if !self.rel_exists(&alloc::format!("snap/{base}/meta/snap.yaml")) {
                self.fetch_snap(base).map_err(|e| alloc::format!("{name} needs the {base} runtime: {e}"))?;
            }
        }
        let mut added = "it has no app command to start";
        if let Some(c) = &r.command {
            let inner = Self::inner(&alloc::format!("snap/{name}"));
            let cmd = c.join("/");
            let mut argv = Vec::new();
            if let Some(base) = &r.base {
                argv.push("/usr/bin/loos-bind".to_string());
                for d in ["usr", "bin", "lib", "lib64"] {
                    let from = alloc::format!("snap/{base}/{d}");
                    if self.rel_exists(&from) {
                        argv.push(alloc::format!("{}:/{d}", Self::inner(&from)));
                    }
                }
                argv.push("--".into());
            }
            argv.push(alloc::format!("{inner}/{}", cmd.trim_start_matches('/').trim_start_matches("$SNAP/")));
            let data = alloc::format!("/home/snap/{name}");
            self.mkdirs(data.trim_start_matches('/'));
            let env = [
                alloc::format!("SNAP={inner}"),
                alloc::format!("SNAP_NAME={name}"),
                "SNAP_ARCH=amd64".into(),
                alloc::format!("SNAP_USER_DATA={data}"),
                alloc::format!("SNAP_USER_COMMON={data}"),
                alloc::format!("SNAP_DATA={data}"),
                alloc::format!("SNAP_COMMON={data}"),
                alloc::format!("LD_LIBRARY_PATH={inner}/lib:{inner}/lib/x86_64-linux-gnu:{inner}/usr/lib:{inner}/usr/lib/x86_64-linux-gnu"),
                alloc::format!("PATH={inner}/bin:{inner}/usr/bin:/usr/bin:/bin"),
            ];
            let env: Vec<&str> = env.iter().map(String::as_str).collect();
            if self.register(&alloc::format!("snap:{name}"), name, &env, &argv, true) {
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
        self.unregister(name);
        if let Some(dir) = name.strip_prefix("snap:").map(|n| format!("snap/{n}")).or_else(|| self.rel_exists(&format!("winget/{name}")).then(|| format!("winget/{name}"))) {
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
        self.status = alloc::format!("{name} removed");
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
        self.db.version(name).is_some() || self.script_of(name).is_some()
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
                None if self.db.version(key).is_some() => (Origin::Ubuntu, key),
                None if self.rel_exists(&alloc::format!("winget/{key}")) => (Origin::Winget, key),
                None => (Origin::Flathub, key),
            };
            Some(RemoteHit { origin, id: id.into(), name: name.into(), publisher: String::new(), version: self.db.version(key).unwrap_or("").into(), summary: "Installed".into(), description: String::new(), category: String::new() })
        }).collect::<Vec<_>>().into_iter()
    }

    /// The launcher of an installed app, as a `/programs/...` path.
    pub fn launch(&self, name: &str) -> Option<String> {
        self.script_of(name).map(|r| self.root_path(&r))
    }

    /// A short list of indexed packages matching `q` (name or description).
    pub fn search(&self, q: &str, limit: usize) -> Vec<AptHit> {
        let q = q.to_ascii_lowercase();
        if q.len() < 2 {
            return Vec::new();
        }
        let mut out = Vec::new();
        for e in &self.service.index.entries {
            if e.package.to_ascii_lowercase().contains(&q) || e.description.to_ascii_lowercase().contains(&q) {
                out.push(AptHit {
                    package: e.package.clone(),
                    version: e.version.clone(),
                    section: e.section.clone(),
                    description: e.description.clone(),
                    size: e.size,
                });
                if out.len() >= limit {
                    break;
                }
            }
        }
        out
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

/// One Ubuntu index hit for the Store's repository search.
#[derive(Clone, Debug)]
pub struct AptHit {
    /// Package name.
    pub package: String,
    /// Version.
    pub version: String,
    /// Section.
    pub section: String,
    /// Description.
    pub description: String,
    /// `.deb` size.
    pub size: u64,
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
        let inst = catalog::WingetInstaller {
            arch: "x64".into(),
            kind: "zip".into(),
            url: "https://example.invalid/Tool.zip".into(),
            sha256: loos_pkgstate::sha256::hex(&loos_pkgstate::sha256::digest(&zip)),
            silent: None,
        };
        let mut m = winget_mem();
        let be = m.vtable();
        let mut d = Pkgd::new(&be as *const ShellBackend as *const c_void);
        let msg = d.stage_winget("Vendor.Tool", &inst, &zip, 0).unwrap();
        assert!(msg.contains("SHA-256 verified") && msg.contains("extracted"), "{msg}");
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
    fn an_msixbundle_unpacks_the_x64_package() {
        let manifest = br#"<Package><Applications><Application Executable="Main.exe" EntryPoint="App"/></Applications></Package>"#;
        let inner_x64 = stored_zip(&[("AppxManifest.xml", manifest), ("z.exe", b"MZ helper"), ("Main.exe", b"MZ x64")]);
        let inner_arm = stored_zip(&[("App.exe", b"MZ arm64")]);
        let bundle = stored_zip(&[("App_x64.msix", &inner_x64), ("App_arm64.msix", &inner_arm)]);
        let inst = catalog::WingetInstaller {
            arch: "x64".into(),
            kind: "msix".into(),
            url: "https://example.invalid/App.msixbundle".into(),
            sha256: loos_pkgstate::sha256::hex(&loos_pkgstate::sha256::digest(&bundle)),
            silent: None,
        };
        let mut m = winget_mem();
        let be = m.vtable();
        let mut d = Pkgd::new(&be as *const ShellBackend as *const c_void);
        d.stage_winget("Vendor.App", &inst, &bundle, 0).unwrap();
        let text = String::from_utf8(d.read_rel("var/lib/loos-apps/Vendor.App.sh", 4096).unwrap()).unwrap();
        // The declared entry point wins over the shortest .exe in the package.
        assert!(text.contains("/app/App_x64/Main.exe"), "{text}");
    }

    #[test]
    fn winget_installer_with_a_bad_hash_installs_nothing() {
        let zip = stored_zip(&[("Tool.exe", b"MZ tool")]);
        let inst = catalog::WingetInstaller {
            arch: "x64".into(),
            kind: "zip".into(),
            url: "https://example.invalid/Tool.zip".into(),
            sha256: "0".repeat(64),
            silent: None,
        };
        let mut m = winget_mem();
        let be = m.vtable();
        let mut d = Pkgd::new(&be as *const ShellBackend as *const c_void);
        let err = d.stage_winget("Vendor.Tool", &inst, &zip, 0).unwrap_err();
        assert!(err.contains("SHA-256 mismatch"), "{err}");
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
        assert!(msg.contains("unsandboxed"), "{msg}");
        assert_eq!(t.0, ["https://dl.flathub.org/repo/appstream/org.test.App.flatpakref".to_string()]);
        assert_eq!(d.launch("org.test.App").as_deref(), Some("/programs/var/lib/loos-apps/org.test.App.tty.sh"));
        let text = String::from_utf8(d.read_rel("var/lib/loos-apps/org.test.App.tty.sh", 4096).unwrap()).unwrap();
        assert!(text.contains("/flatpak/org.test.App.flatpakref") && !text.contains("/programs"), "{text}");
        assert!(text.contains("export LD_LIBRARY_PATH='/usr/lib/x86_64-linux-gnu:"), "{text}");
        assert!(text.contains("run --user") && text.contains("org.test.App"), "{text}");
        assert!(d.is_installed("org.test.App"));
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
