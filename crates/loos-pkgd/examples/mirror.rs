//! Offline mirror verifier.
//!
//! Point this at a directory that mirrors
//! `https://archive.ubuntu.com/ubuntu/` (Release, Packages.gz and pool files), then:
//!
//! ```bash
//! cargo run -p loos-pkgd --example mirror -- /tmp/ubuntu hello
//! ```
//!
//! It uses the real `Service` path: Release check, index SHA-256, gzip decode, package SHA-256,
//! ar/tar/zstd unpack. No network is used by the example itself.

use loos_pkgd::{Error, Service, Transport};
use std::path::PathBuf;

struct FileTransport {
    root: PathBuf,
    base: &'static str,
}

impl Transport for FileTransport {
    fn get(&mut self, url: &str, max: usize) -> Result<Vec<u8>, Error> {
        let rel = url.strip_prefix(self.base).ok_or(Error::BadUrl)?;
        let data = std::fs::read(self.root.join(rel.trim_start_matches('/'))).map_err(|_| Error::Transport)?;
        if data.len() > max {
            return Err(Error::TooLarge);
        }
        Ok(data)
    }
}

#[derive(Default)]
struct Count {
    files: usize,
    bytes: usize,
}

impl loos_dpkg::archive::Sink for Count {
    fn mkdir(&mut self, _p: &str, _m: u32) -> Result<(), ()> {
        self.files += 1;
        Ok(())
    }
    fn file(&mut self, p: &str, _m: u32, d: &[u8]) -> Result<(), ()> {
        println!("  {}", p);
        self.files += 1;
        self.bytes += d.len();
        Ok(())
    }
    fn symlink(&mut self, p: &str, t: &str) -> Result<(), ()> {
        println!("  {} -> {}", p, t);
        Ok(())
    }
}

fn main() {
    let mut args = std::env::args().skip(1);
    let root = args.next().unwrap_or_else(|| "/tmp/ubuntu".into());
    let want = args.next().unwrap_or_else(|| "hello".into());
    let mut t = FileTransport { root: PathBuf::from(root), base: "https://archive.ubuntu.com/ubuntu" };
    let mut s = if std::env::var_os("LOOS_FULL").is_some() { Service::new(vec![loos_pkgd::Source::ubuntu("noble")]) } else { Service::ubuntu_main("noble") };
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0);
    match s.refresh(&mut t, now) {
        Ok(r) => println!("index: {} packages, {} components, {} bytes ({})", r.packages, r.components, r.bytes, r.release),
        Err(e) => {
            if std::env::var_os("LOOS_PKGD_DEBUG").is_some() {
                let rel = std::fs::read("/tmp/ubuntu/dists/noble/Release").unwrap();
                let r = loos_pkgd::Release::parse(core::str::from_utf8(&rel).unwrap()).unwrap();
                let f = std::fs::read("/tmp/ubuntu/dists/noble/main/binary-amd64/Packages.gz").unwrap();
                let e = r.file("main/binary-amd64/Packages.gz").unwrap();
                eprintln!("entry: {} {}; file: {}; verify={}", e.sha256, e.size, f.len(), loos_pkgstate::sha256::verify(&f, &e.sha256));
            }
            eprintln!("refresh failed: {e:?}");
            std::process::exit(1);
        }
    }
    let Some(e) = s.find(&want).cloned() else {
        eprintln!("{want} is not in the index");
        std::process::exit(2);
    };
    println!("{} {} ({} bytes, {})", e.package, e.version, e.size, e.filename);
    println!("dependencies: {}", e.depends);
    if let Ok(plan) = s.plan(&want) {
        println!("plan: {}", plan.join(" -> "));
    }
    let plan = match s.plan(&want) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("resolve failed: {e:?}");
            std::process::exit(3);
        }
    };
    let mut total_files = 0;
    let mut total_bytes = 0;
    for pkg in plan {
        if loos_pkgd::service::BASE_PACKAGES.contains(&pkg.as_str()) {
            continue;
        }
        let mut sink = Count::default();
        match s.install_named(&pkg, &mut t, &mut sink) {
            Ok(r) => {
                println!("installed {} {}: {} files, {} bytes", r.package, r.version, r.files, r.bytes);
                total_files += sink.files;
                total_bytes += sink.bytes;
            }
            Err(e) => {
                eprintln!("install {} failed: {e:?}", pkg);
                std::process::exit(3);
            }
        }
    }
    println!("written by sink: {} files, {} bytes", total_files, total_bytes);
}
