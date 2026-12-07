//! Shell bridge for `pkgd`: HTTPS transport, apt source file, package sink and ownership.
//!
//! The package decisions remain in `loos-pkgd`; this file adapts them to the LoOS desktop:
//! fetch through the native web client, read `/etc/apt/sources.list`, install into the writable
//! compat Programs volume when it is mounted, persist ownership, and locate a runnable binary.

use crate::backend::{be_fs_mkdir, be_fs_read, be_fs_remove, be_fs_write, FsEntry, ShellBackend, FSA_EXEC};
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::ffi::{c_char, c_void};
use loos_pkgd::catalog::{self, Origin};
use loos_pkgd::{parse_sources, Error, Service, Source, Transport};
use loos_pkgstate::ownership::Db;

const DB_DIR: &str = "/var/lib/loos-pkg";
const DB_FILE: &str = "/var/lib/loos-pkg/owned.tsv";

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
    let n = unsafe { loos_web_last_error(b.as_mut_ptr().cast(), b.len()) };
    if n == 0 {
        "the mirror did not answer (network or TLS failure)".into()
    } else {
        String::from_utf8_lossy(&b[..n.min(b.len())]).into_owned()
    }
}

/// Raw HTTPS transport over the native web client, with a caller-selected body limit.
pub struct WebTransport;

impl Transport for WebTransport {
    fn get(&mut self, url: &str, max: usize) -> Result<Vec<u8>, Error> {
        self.get_headers(url, max, &[])
    }

    fn get_headers(&mut self, url: &str, max: usize, headers: &[(&str, &str)]) -> Result<Vec<u8>, Error> {
        let cap = max.saturating_add(1 << 20).clamp(1 << 16, 64 << 20);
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
        let ok = unsafe { loos_pkg_fetch(u.as_ptr(), out.as_mut_ptr().cast(), out.len(), &mut out_len, final_url.as_mut_ptr().cast(), final_url.len(), h.as_ptr(), max) };
        if !ok || out_len == 0 || out_len > out.len() {
            return Err(Error::Transport);
        }
        out.truncate(out_len);
        Ok(out)
    }
}

/// A sink that writes package payloads through the desktop backend.
pub struct FsSink {
    be: *const ShellBackend,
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
        Self { be: be as *const ShellBackend, root: root.trim_end_matches('/').to_string(), files: 0, skipped_symlinks: 0, paths: Vec::new(), execs: Vec::new() }
    }

    fn full(&self, rel: &str) -> String {
        let rel = rel.trim_start_matches('/');
        if self.root.is_empty() {
            alloc::format!("/{}", rel)
        } else {
            alloc::format!("{}/{}", self.root, rel)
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
            unsafe { be_fs_mkdir(self.be, p.as_ptr()) };
        }
    }
}

impl loos_fs::squashfs::Sink for FsSink {
    fn mkdir(&mut self, path: &str, mode: u16) -> loos_fs::Result<()> {
        let p = cs(&self.full(path));
        // SAFETY: NUL-terminated path; existing directories are fine.
        unsafe { be_fs_mkdir(self.be, p.as_ptr()) };
        self.files += 1;
        self.paths.push((path.trim_start_matches('/').to_string(), true));
        let _ = mode;
        Ok(())
    }

    fn file(&mut self, path: &str, mode: u16, data: &[u8]) -> loos_fs::Result<()> {
        self.ensure_parent(path);
        let p = cs(&self.full(path));
        // SAFETY: path is NUL-terminated; data is valid for its length.
        if !unsafe { be_fs_write(self.be, p.as_ptr(), data.as_ptr().cast(), data.len()) } {
            return Err(loos_fs::FsError::Io);
        }
        if mode & 0o111 != 0 {
            // SAFETY: the backend copy is live for this sink; path is NUL-terminated.
            unsafe { (*self.be).fs_set_exec(p.as_ptr(), true) };
            if path.starts_with("usr/bin/") || path.starts_with("bin/") || path.starts_with("usr/games/") {
                self.execs.push(path.trim_start_matches('/').to_string());
            }
        }
        self.files += 1;
        self.paths.push((path.trim_start_matches('/').to_string(), false));
        Ok(())
    }

    fn symlink(&mut self, _path: &str, _target: &str) -> loos_fs::Result<()> {
        self.skipped_symlinks += 1;
        Ok(())
    }
}

impl loos_dpkg::archive::Sink for FsSink {
    fn mkdir(&mut self, path: &str, _mode: u32) -> Result<(), ()> {
        let p = cs(&self.full(path));
        // SAFETY: NUL-terminated path; existing directories are fine.
        unsafe { be_fs_mkdir(self.be, p.as_ptr()) };
        self.files += 1;
        self.paths.push((path.trim_start_matches('/').to_string(), true));
        Ok(())
    }

    fn file(&mut self, path: &str, mode: u32, data: &[u8]) -> Result<(), ()> {
        self.ensure_parent(path);
        let p = cs(&self.full(path));
        // SAFETY: path is NUL-terminated; data is valid for its length.
        if !unsafe { be_fs_write(self.be, p.as_ptr(), data.as_ptr().cast(), data.len()) } {
            return Err(());
        }
        if mode & 0o111 != 0 {
            // SAFETY: the backend copy is live for this sink; path is NUL-terminated.
            unsafe { (*self.be).fs_set_exec(p.as_ptr(), true) };
            if path.starts_with("usr/bin/") || path.starts_with("bin/") || path.starts_with("usr/games/") {
                self.execs.push(path.trim_start_matches('/').to_string());
            }
        }
        self.files += 1;
        self.paths.push((path.trim_start_matches('/').to_string(), false));
        Ok(())
    }

    fn symlink(&mut self, _path: &str, _target: &str) -> Result<(), ()> {
        // shell_backend has no symlink call yet. The file payload still installs; links are
        // reported as skipped instead of being faked as regular files.
        self.skipped_symlinks += 1;
        Ok(())
    }
}

/// Package daemon state owned by the Store.
pub struct Pkgd {
    be: *const ShellBackend,
    service: Service,
    status: String,
    /// `/programs` when the compat volume is mounted, otherwise the shell root.
    root: String,
    /// File ownership database.
    db: Db,
    /// The binary the last install made runnable.
    launch: Option<String>,
    /// (snap name, launch path) for the non-sandboxed Snap path.
    snap_launch: Option<(String, String)>,
    /// Parsed Winget source index, fetched once from Microsoft's cache.
    winget: Option<loos_pkgd::wingetidx::Index>,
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
        let mut raw = alloc::vec![0u8; 4 << 20];
        // SAFETY: raw is writable for its length; path is NUL-terminated.
        let n = unsafe { be_fs_read(be, cs(DB_FILE).as_ptr(), raw.as_mut_ptr().cast(), raw.len()) };
        let db = if n > 0 { Db::from_text(core::str::from_utf8(&raw[..n as usize]).unwrap_or("")).unwrap_or_default() } else { Db::default() };
        let status = if service.sources.iter().any(|s| s.enabled) { "Ubuntu mirror configured" } else { "No package source configured" }.to_string();
        Self { be, service, status, root, db, launch: None, snap_launch: None, winget: None }
    }

    /// Refreshes the signed Release and Packages indexes.
    pub fn refresh(&mut self, now: i64) -> Result<String, String> {
        self.status = "Contacting the mirror...".into();
        let mut t = WebTransport;
        match self.service.refresh(&mut t, now) {
            Ok(r) => {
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
        if unsafe { (*self.be).fs_stat(cs("/programs").as_ptr(), &mut e) } && e.is_dir {
            self.root = "/programs".to_string();
        }
    }

    /// Installs `name` plus every non-base dependency, verifies every `.deb`, records ownership
    /// and finds a runnable binary.
    pub fn install(&mut self, name: &str, now: i64) -> Result<String, String> {
        self.ensure_root();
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
        let mut conflicts = 0usize;
        for pkg in plan {
            if loos_pkgd::service::BASE_PACKAGES.contains(&pkg.as_str()) || self.db.version(&pkg).is_some() {
                continue;
            }
            let mut sink = FsSink::new(self.be as *const c_void, &self.root);
            let r = match self.service.install_named(&pkg, &mut t, &mut sink) {
                Ok(r) => r,
                Err(e) => {
                    self.status = alloc::format!("Install {} failed: {}", pkg, explain(&e));
                    return Err(self.status.clone());
                }
            };
            let owned: Vec<(&str, bool)> = sink.paths.iter().map(|(p, s)| (p.as_str(), *s)).collect();
            if self.db.install(&pkg, &r.version, &owned).is_ok() {
                // Persist after each package so a later failure never loses earlier ownership.
                self.save_db();
            } else {
                conflicts += 1;
            }
            if pkg == name {
                version = r.version.clone();
                self.launch = self.candidate_launch(name).or_else(|| sink.execs.first().map(|e| self.full(e)));
            }
            installed += 1;
            files += r.files;
            bytes += r.bytes;
            skipped += sink.skipped_symlinks;
        }
        if installed == 0 {
            self.status = alloc::format!("{} is already installed", name);
            return Ok(self.status.clone());
        }
        self.save_db();
        self.status = alloc::format!(
            "{} {} from {}: {} packages, {} files, {} KB{}",
            name,
            version,
            self.label(),
            installed,
            files,
            (bytes + 1023) / 1024,
            if skipped > 0 { alloc::format!(", {} symlinks skipped", skipped) } else { String::new() }
        );
        let _ = conflicts;
        Ok(self.status.clone())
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
                catalog::snap_search(&mut t, query, limit).unwrap_or_default().into_iter().map(RemoteHit::from_app).collect()
            }
            Origin::Flathub => {
                let mut t = WebTransport;
                catalog::flathub_search(&mut t, query, limit).unwrap_or_default().into_iter().map(RemoteHit::from_app).collect()
            }
            Origin::Winget => {
                if self.winget.is_none() {
                    let mut t = WebTransport;
                    self.winget = catalog::winget_index(&mut t).ok();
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
            unsafe { be_fs_mkdir(self.be, p.as_ptr()) };
        }
        true
    }

    fn write_rel(&self, rel: &str, data: &[u8], exec: bool) -> bool {
        if let Some((dir, _)) = rel.rsplit_once('/') {
            self.mkdirs(dir);
        }
        let p = cs(&self.root_path(rel));
        // SAFETY: path is NUL-terminated; data is valid for its length.
        if !unsafe { be_fs_write(self.be, p.as_ptr(), data.as_ptr().cast(), data.len()) } {
            return false;
        }
        if exec {
            // SAFETY: path is NUL-terminated; the backend copy is live for this call.
            unsafe { (*self.be).fs_set_exec(p.as_ptr(), true) };
        }
        true
    }

    fn read_rel(&self, rel: &str, max: usize) -> Option<Vec<u8>> {
        let mut buf = alloc::vec![0u8; max];
        let p = cs(&self.root_path(rel));
        // SAFETY: buf is writable for its length; path is NUL-terminated.
        let n = unsafe { be_fs_read(self.be, p.as_ptr(), buf.as_mut_ptr().cast(), buf.len()) };
        if n <= 0 { None } else { buf.truncate(n as usize); Some(buf) }
    }

    fn rel_exists(&self, rel: &str) -> bool {
        let mut e = FsEntry::EMPTY;
        let p = cs(&self.root_path(rel));
        // SAFETY: e is writable; path is NUL-terminated.
        unsafe { (*self.be).fs_stat(p.as_ptr(), &mut e) }
    }

    /// Installs a Winget package: fetch the manifest, download the selected installer, verify its
    /// SHA-256, then extract (zip/msix) or stage it with a runnable script. Returns the status line.
    pub fn install_winget(&mut self, id: &str, _now: i64) -> Result<String, String> {
        self.ensure_root();
        if self.winget.is_none() {
            let mut t = WebTransport;
            self.winget = catalog::winget_index(&mut t).ok();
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
        let data = t.get(&inst.url, 64 << 20).map_err(|e| alloc::format!("Download failed: {}", explain(&e)))?;
        if !loos_pkgstate::sha256::verify(&data, &inst.sha256) {
            return Err(alloc::format!("SHA-256 mismatch for {}; nothing was installed", inst.url));
        }
        let dir = alloc::format!("winget/{id}");
        self.mkdirs(&dir);
        let file = inst.url.rsplit('/').next().unwrap_or("installer").split('?').next().unwrap_or("installer");
        let file = file.replace(['/', '\\', ':'], "_");
        let staged = alloc::format!("{dir}/{file}");
        if !self.write_rel(&staged, &data, false) {
            return Err("the Programs volume rejected the installer".into());
        }
        // A zip/MSIX is a portable package: extract it and point .launch at an executable.
        let mut extracted = false;
        let lower_url = inst.url.to_ascii_lowercase();
        let archive = matches!(inst.kind.as_str(), "zip" | "msix" | "appx")
            || lower_url.ends_with(".zip")
            || lower_url.ends_with(".msix")
            || lower_url.ends_with(".appx")
            || data.starts_with(b"PK\x03\x04");
        if archive {
            if let Ok(z) = loos_msix::zip::Archive::open(&data) {
                let base = alloc::format!("{dir}/app");
                let mut exe: Option<String> = None;
                for e in z.entries() {
                    if e.name.ends_with('/') {
                        self.mkdirs(&alloc::format!("{base}/{}", e.name.trim_end_matches('/')));
                        continue;
                    }
                    if let Ok(bytes) = z.read(&e.name) {
                        let rel = alloc::format!("{base}/{}", e.name);
                        let _ = self.write_rel(&rel, &bytes, false);
                        if exe.is_none() && e.name.to_ascii_lowercase().ends_with(".exe") {
                            exe = Some(rel);
                        }
                    }
                }
                if let Some(exe) = exe {
                    let _ = self.write_rel(&alloc::format!("{dir}/.launch"), exe.as_bytes(), false);
                }
                extracted = true;
            }
        }
        let script = alloc::format!("{dir}/install.sh");
        let wine = if inst.kind == "msi" || inst.kind == "wix" { "msiexec" } else { "wine" };
        let silent = inst.silent.clone().unwrap_or_else(|| if inst.kind == "msi" || inst.kind == "wix" { "/qn".into() } else { "/S".into() });
        let call = if wine == "msiexec" { alloc::format!("msiexec /i \"$I\" {silent}") } else { alloc::format!("wine \"$I\" {silent}") };
        let text = alloc::format!(
            "#!/bin/sh\n# LoOS: verified Winget installer for {id}\nI=\"{staged}\"\nif command -v {wine} >/dev/null 2>&1; then\n  exec {call}\nfi\nif [ -x /usr/bin/{wine} ]; then\n  exec /usr/bin/{call}\nfi\necho \"Wine is not installed; the verified installer is at $I\"\n"
        );
        let _ = self.write_rel(&script, text.as_bytes(), true);
        let marker = if extracted { ".installed" } else { ".staged" };
        let _ = self.write_rel(&alloc::format!("{dir}/{marker}"), b"ok\n", false);
        self.status = alloc::format!(
            "winget {} {}: {} ({}), SHA-256 verified{}",
            app.id,
            inst.arch,
            file,
            if data.len() >= 1 << 20 { alloc::format!("{} MB", data.len() >> 20) } else { alloc::format!("{} KB", (data.len() + 1023) / 1024) },
            if extracted { ", extracted" } else { ", installer staged" }
        );
        Ok(self.status.clone())
    }

    /// Stages a Flathub app: download its `flatpakref` and, when the Flatpak CLI is installed,
    /// leave a script that adds the remote and installs the ref. The CLI needs the Flatpak runtime
    /// and a TLS path; the Store reports the real result instead of faking a deployment.
    pub fn install_flathub(&mut self, id: &str, _now: i64) -> Result<String, String> {
        self.ensure_root();
        let url = alloc::format!("https://dl.flathub.org/repo/appstream/{id}.flatpakref");
        let mut t = WebTransport;
        let data = t.get(&url, 64 << 10).map_err(|e| alloc::format!("Flathub ref: {}", explain(&e)))?;
        let dir = "flatpak";
        self.mkdirs(dir);
        let ref_file = alloc::format!("{dir}/{id}.flatpakref");
        if !self.write_rel(&ref_file, &data, false) {
            return Err("the Programs volume rejected the Flatpak ref".into());
        }
        if !self.rel_exists("usr/bin/flatpak") {
            return Err("flatpakref downloaded, but the Flatpak CLI is not installed. Install Flatpak from the Ubuntu view first.".into());
        }
        let script = alloc::format!("{dir}/install-{id}.sh");
        let text = alloc::format!(
            "#!/bin/sh\nset -e\n/usr/bin/flatpak remote-add --if-not-exists --user flathub https://dl.flathub.org/repo/flathub.flatpakrepo\nexec /usr/bin/flatpak install --user --noninteractive /{ref_file}\n"
        );
        let _ = self.write_rel(&script, text.as_bytes(), true);
        self.status = alloc::format!("Flathub {id}: ref downloaded; Open runs the Flatpak installer (non-sandboxed).");
        Ok(self.status.clone())
    }

    /// Installs a Snap Store package (non-sandboxed): downloads, verifies SHA3-384, extracts
    /// SquashFS under `/programs/snap/<name>` and remembers the default app command.
    pub fn install_snap(&mut self, name: &str, _now: i64) -> Result<String, String> {
        self.ensure_root();
        let root = format!("{}/snap/{}", self.root, name);
        let mut sink = FsSink::new(self.be as *const c_void, &root);
        let mut t = WebTransport;
        match loos_pkgd::snapstore::install(name, &mut t, &mut sink) {
            Ok(r) => {
                self.launch = r.command.map(|c| format!("{}/{}", root, c.join("/")));
                if let Some(p) = &self.launch {
                    self.snap_launch = Some((r.name.clone(), p.clone()));
                }
                self.status = format!(
                    "snap {} {} (rev {}) - {} files, {} KB{}",
                    r.name,
                    r.version,
                    r.revision,
                    r.files,
                    (r.bytes + 1023) / 1024,
                    if sink.skipped_symlinks > 0 { format!(", {} symlinks skipped", sink.skipped_symlinks) } else { String::new() }
                );
                Ok(self.status.clone())
            }
            Err(e) => {
                self.status = format!("Snap install failed: {}", explain(&e));
                Err(self.status.clone())
            }
        }
    }

    /// Removes an installed apt package's owned files and record.
    pub fn remove(&mut self, name: &str) -> Result<String, String> {
        self.ensure_root();
        if let Some(n) = name.strip_prefix("snap:") {
            let p = cs(&format!("{}/snap/{}", self.root, n));
            // SAFETY: path is NUL-terminated.
            unsafe { be_fs_remove(self.be, p.as_ptr()) };
            if self.snap_launch.as_ref().is_some_and(|(k, _)| k == n) {
                self.snap_launch = None;
            }
            self.status = format!("snap {} removed", n);
            return Ok(self.status.clone());
        }
        let plan = self.db.plan_remove(name).map_err(|e| alloc::format!("remove {name}: {e:?}"))?;
        for f in &plan.delete {
            let p = cs(&self.full(f));
            // SAFETY: path is NUL-terminated.
            unsafe { be_fs_remove(self.be, p.as_ptr()) };
        }
        let _ = self.db.remove(name);
        self.save_db();
        if self.launch.as_deref().is_some_and(|p| p.ends_with(name)) {
            self.launch = None;
        }
        self.status = alloc::format!("{} removed from {}", name, self.label());
        Ok(self.status.clone())
    }

    fn candidate_launch(&self, name: &str) -> Option<String> {
        for rel in [format!("usr/bin/{name}"), format!("bin/{name}"), format!("usr/games/{name}"), format!("usr/local/bin/{name}")] {
            let p = self.full(&rel);
            let mut e = FsEntry::EMPTY;
            // SAFETY: e is writable; path is NUL-terminated.
            if unsafe { (*self.be).fs_stat(cs(&p).as_ptr(), &mut e) } && !e.is_dir && e.attrs & FSA_EXEC != 0 {
                return Some(p);
            }
        }
        None
    }

    fn full(&self, rel: &str) -> String {
        if self.root.is_empty() {
            alloc::format!("/{}", rel.trim_start_matches('/'))
        } else {
            alloc::format!("{}/{}", self.root, rel.trim_start_matches('/'))
        }
    }

    fn save_db(&self) {
        // SAFETY: paths are NUL-terminated; existing directories are fine.
        unsafe {
            be_fs_mkdir(self.be, cs("/var/lib").as_ptr());
            be_fs_mkdir(self.be, cs(DB_DIR).as_ptr());
        }
        let text = self.db.to_text();
        // SAFETY: path is NUL-terminated; text is valid for its length.
        unsafe { be_fs_write(self.be, cs(DB_FILE).as_ptr(), text.as_ptr().cast(), text.len()) };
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

    /// True when apt owns a package record, a Snap is extracted, or a Winget package is staged.
    pub fn is_installed(&self, name: &str) -> bool {
        if self.db.version(name).is_some() {
            return true;
        }
        let snap = name.strip_prefix("snap:").unwrap_or(name);
        if self.rel_exists(&alloc::format!("snap/{snap}/meta/snap.yaml")) {
            return true;
        }
        self.rel_exists(&alloc::format!("winget/{name}/.staged"))
            || self.rel_exists(&alloc::format!("winget/{name}/.installed"))
    }

    /// The installed binary to launch for `name`, as a `/programs/...` path.
    pub fn launch(&self, name: &str) -> Option<String> {
        if let Some(n) = name.strip_prefix("snap:") {
            if let Some(p) = self.snap_launch.as_ref().filter(|(k, _)| k == n).map(|(_, p)| p.clone()) {
                return Some(p);
            }
            // After a restart the transient map is empty; recover the default command from the
            // extracted snap.yaml instead of losing the Open button.
            let meta = format!("{}/snap/{}/meta/snap.yaml", self.root, n);
            let mut buf = alloc::vec![0u8; 64 * 1024];
            // SAFETY: buf is writable for its length; path is NUL-terminated.
            let got = unsafe { be_fs_read(self.be, cs(&meta).as_ptr(), buf.as_mut_ptr().cast(), buf.len()) };
            if got > 0 {
                let text = core::str::from_utf8(&buf[..got as usize]).unwrap_or("");
                for line in text.lines() {
                    if let Some(v) = line.trim().strip_prefix("command:") {
                        let cmd = v.trim().split_whitespace().next().unwrap_or("");
                        if !cmd.is_empty() {
                            return Some(format!("{}/snap/{}/{}", self.root, n, cmd.trim_start_matches('/')));
                        }
                    }
                }
            }
            return None;
        }
        // Winget: a portable package records its executable; an installer is staged as a script.
        if let Some(p) = self.read_rel(&alloc::format!("winget/{name}/.launch"), 4096) {
            let rel = core::str::from_utf8(&p).unwrap_or("").trim();
            if !rel.is_empty() {
                return Some(self.root_path(rel));
            }
        }
        if self.rel_exists(&alloc::format!("winget/{name}/install.sh")) {
            return Some(self.root_path(&alloc::format!("winget/{name}/install.sh")));
        }
        if self.rel_exists(&alloc::format!("flatpak/install-{name}.sh")) {
            return Some(self.root_path(&alloc::format!("flatpak/install-{name}.sh")));
        }
        if self.db.version(name).is_none() {
            return None;
        }
        self.candidate_launch(name)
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
        assert_eq!(d.launch("hello").as_deref(), Some("/programs/usr/bin/hello"));
        let mut sink = FsSink::new(p as *const c_void, "/programs");
        sink.file("usr/share/doc/hello/README", 0o644, b"hi").unwrap();
        assert_eq!(sink.paths, [("usr/share/doc/hello/README".to_string(), false)]);
        let mut out = [0u8; 8];
        // SAFETY: out is writable for its length.
        let n = unsafe { be_fs_read(p, cs("/programs/usr/share/doc/hello/README").as_ptr(), out.as_mut_ptr().cast(), out.len()) };
        assert_eq!(&out[..n as usize], b"hi");
    }
}
