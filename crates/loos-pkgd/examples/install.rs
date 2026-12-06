//! Install a package and its dependency closure from a mirrored Ubuntu archive.
//!
//! ```bash
//! LOOS_FULL=1 cargo run -p loos-pkgd --example install -- /tmp/ubuntu flatpak /tmp/flatpak-root
//! ```
//!
//! The index and pool files are read from the mirror. Missing pool files are fetched from
//! `https://archive.ubuntu.com/ubuntu/` with `curl` (so this example needs network the first
//! time). The sink writes a real tree with modes and symbolic links, which is what the LoOS
//! `/programs` install does through the shell backend.

use loos_pkgd::{Error, Service, Transport};
use std::fs;
use std::os::unix::fs::{symlink, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Command;

struct FileTransport {
    root: PathBuf,
    base: &'static str,
}

impl Transport for FileTransport {
    fn get(&mut self, url: &str, max: usize) -> Result<Vec<u8>, Error> {
        let rel = url.strip_prefix(self.base).ok_or(Error::BadUrl)?;
        let data = fs::read(self.root.join(rel.trim_start_matches('/'))).map_err(|_| Error::Transport)?;
        if data.len() > max {
            return Err(Error::TooLarge);
        }
        Ok(data)
    }
}

/// Writes the payload under `root`, preserving mode bits and symlinks.
struct DirSink {
    root: PathBuf,
    files: usize,
    bytes: usize,
    symlinks: usize,
}

impl DirSink {
    fn path(&self, rel: &str) -> Option<PathBuf> {
        let mut out = self.root.clone();
        for part in rel.split('/').filter(|p| !p.is_empty()) {
            if part == "." || part == ".." {
                return None;
            }
            out.push(part);
        }
        Some(out)
    }

    fn parent(&self, rel: &str) {
        if let Some(p) = self.path(rel) {
            if let Some(dir) = p.parent() {
                let _ = fs::create_dir_all(dir);
            }
        }
    }
}

impl loos_dpkg::archive::Sink for DirSink {
    fn mkdir(&mut self, rel: &str, mode: u32) -> Result<(), ()> {
        let p = self.path(rel).ok_or(())?;
        fs::create_dir_all(&p).map_err(|_| ())?;
        let _ = fs::set_permissions(&p, fs::Permissions::from_mode(mode & 0o7777));
        Ok(())
    }

    fn file(&mut self, rel: &str, mode: u32, data: &[u8]) -> Result<(), ()> {
        self.parent(rel);
        let p = self.path(rel).ok_or(())?;
        // Replace a prior symlink at this path rather than writing through it.
        if fs::symlink_metadata(&p).map(|m| m.file_type().is_symlink()).unwrap_or(false) {
            let _ = fs::remove_file(&p);
        }
        fs::write(&p, data).map_err(|_| ())?;
        let _ = fs::set_permissions(&p, fs::Permissions::from_mode(mode & 0o7777));
        self.files += 1;
        self.bytes += data.len();
        Ok(())
    }

    fn symlink(&mut self, rel: &str, target: &str) -> Result<(), ()> {
        self.parent(rel);
        let p = self.path(rel).ok_or(())?;
        let _ = fs::remove_file(&p);
        symlink(target, &p).map_err(|_| ())?;
        self.symlinks += 1;
        Ok(())
    }
}

fn fetch(mirror: &Path, filename: &str) -> bool {
    let dest = mirror.join(filename);
    if dest.exists() {
        return true;
    }
    if let Some(dir) = dest.parent() {
        if fs::create_dir_all(dir).is_err() {
            return false;
        }
    }
    let url = format!("https://archive.ubuntu.com/ubuntu/{filename}");
    eprintln!("fetch {url}");
    Command::new("curl")
        .args(["-fsSL", "--retry", "3", "-o"])
        .arg(&dest)
        .arg(&url)
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

fn main() {
    let mut args = std::env::args().skip(1);
    let root = PathBuf::from(args.next().unwrap_or_else(|| "/tmp/ubuntu".into()));
    let want = args.next().unwrap_or_else(|| "flatpak".into());
    let dest = PathBuf::from(args.next().unwrap_or_else(|| "/tmp/flatpak-root".into()));

    fs::create_dir_all(&dest).expect("create destination");
    let mut t = FileTransport { root: root.clone(), base: "https://archive.ubuntu.com/ubuntu" };
    let mut s = if std::env::var_os("LOOS_FULL").is_some() {
        Service::new(vec![loos_pkgd::Source::ubuntu("noble")])
    } else {
        Service::ubuntu_main("noble")
    };
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    match s.refresh(&mut t, now) {
        Ok(r) => println!("index: {} packages ({}), {} components", r.packages, r.release, r.components),
        Err(e) => {
            eprintln!("refresh failed: {e:?}");
            std::process::exit(1);
        }
    }

    let plan = match s.plan(&want) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("resolve {want} failed: {e:?}");
            std::process::exit(2);
        }
    };
    println!("plan: {} packages for {want}", plan.len());

    let mut total = DirSink { root: dest.clone(), files: 0, bytes: 0, symlinks: 0 };
    let mut ok: Vec<String> = Vec::new();
    for pkg in &plan {
        if loos_pkgd::service::BASE_PACKAGES.contains(&pkg.as_str()) {
            continue;
        }
        let Some(entry) = s.find(pkg).cloned() else {
            eprintln!("  {pkg}: not in index, skip");
            continue;
        };
        if !fetch(&root, &entry.filename) {
            eprintln!("  {pkg}: download failed");
            std::process::exit(3);
        }
        match s.install_named(pkg, &mut t, &mut total) {
            Ok(r) => {
                println!("  {} {} -> {} files", r.package, r.version, r.files);
                ok.push(format!("{} {}", r.package, r.version));
            }
            Err(e) => {
                eprintln!("  {pkg}: install failed: {e:?}");
                std::process::exit(4);
            }
        }
    }

    println!(
        "installed {} packages into {}: {} files, {} symlinks, {:.1} MiB",
        ok.len(),
        dest.display(),
        total.files,
        total.symlinks,
        total.bytes as f64 / (1024.0 * 1024.0)
    );
    for bin in ["usr/bin/flatpak", "usr/bin/bwrap", "usr/bin/xdg-dbus-proxy"] {
        let p = dest.join(bin);
        if p.exists() {
            let len = fs::metadata(&p).map(|m| m.len()).unwrap_or(0);
            println!("  {bin}: {} bytes", len);
        }
    }
}
