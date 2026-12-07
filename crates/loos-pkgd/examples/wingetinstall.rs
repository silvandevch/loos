// End-to-end Winget download/verify/extract check (host).
//
//   cargo run -p loos-pkgd --example wingetinstall -- <index.db> <package-id> <out-dir>
//
// Fetches the manifest, the selected installer, verifies its SHA-256, and extracts a zip/MSIX or
// saves the installer. This is the same code path the Store uses.
use loos_pkgd::{catalog, Error, Transport};
use std::process::Command;

struct Curl;
impl Transport for Curl {
    fn get(&mut self, url: &str, max: usize) -> Result<Vec<u8>, Error> {
        self.get_headers(url, max, &[])
    }
    fn get_headers(&mut self, url: &str, max: usize, headers: &[(&str, &str)]) -> Result<Vec<u8>, Error> {
        let mut c = Command::new("curl");
        c.args(["-fsSL", "--max-time", "120", "--max-filesize"]).arg(max.to_string());
        for (k, v) in headers {
            c.arg("-H").arg(format!("{k}: {v}"));
        }
        let out = c.arg(url).output().map_err(|_| Error::Transport)?;
        if !out.status.success() {
            return Err(Error::Transport);
        }
        Ok(out.stdout)
    }
}

fn main() {
    let mut a = std::env::args().skip(1);
    let db = a.next().expect("index.db");
    let id = a.next().expect("package id");
    let out = std::path::PathBuf::from(a.next().expect("out dir"));
    let data = std::fs::read(&db).expect("read index");
    let idx = loos_pkgd::wingetidx::Index::parse(&data).expect("parse index");
    let app = idx.apps.iter().find(|x| x.id.eq_ignore_ascii_case(&id)).expect("package in index");
    println!("{} {} ({})", app.id, app.version, app.path);
    let mut t = Curl;
    let list = catalog::winget_installers(&mut t, app).expect("manifest");
    for i in &list {
        println!("  {:<8} {:<6} {}", i.arch, i.kind, i.url);
    }
    let pick = catalog::choose_winget_installer(&list).expect("an installer");
    let bytes = t.get(&pick.url, 64 << 20).expect("download");
    assert!(loos_pkgstate::sha256::verify(&bytes, &pick.sha256), "SHA-256 mismatch");
    println!("verified {} bytes, sha256 ok", bytes.len());
    std::fs::create_dir_all(&out).unwrap();
    let lower = pick.url.to_ascii_lowercase();
    if matches!(pick.kind.as_str(), "zip" | "msix" | "appx")
        || lower.ends_with(".zip")
        || lower.ends_with(".msix")
        || lower.ends_with(".appx")
        || bytes.starts_with(b"PK\x03\x04")
    {
        let z = loos_msix::zip::Archive::open(&bytes).expect("zip");
        let mut n = 0;
        for e in z.entries() {
            if e.name.ends_with('/') {
                continue;
            }
            if let Ok(b) = z.read(&e.name) {
                let p = out.join(&e.name);
                if let Some(d) = p.parent() { std::fs::create_dir_all(d).unwrap(); }
                std::fs::write(&p, &b).unwrap();
                n += 1;
            }
        }
        println!("extracted {n} files into {}", out.display());
    } else {
        let name = pick.url.rsplit('/').next().unwrap_or("installer");
        std::fs::write(out.join(name), &bytes).unwrap();
        println!("staged {}", out.join(name).display());
    }
}
