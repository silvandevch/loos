//! The package service state machine: refresh, resolve, download, verify, unpack.

use crate::index::{gunzip, Entry, Index};
use crate::openpgp::verify_clearsigned;
use crate::release::{verify, HashEntry, Release};
use crate::sources::Source;
use crate::Error;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

/// A byte transport. The shell implements this over the native HTTPS stack; tests use a fixture.
pub trait Transport {
    /// GET `url`, returning at most `max` bytes.
    fn get(&mut self, url: &str, max: usize) -> Result<Vec<u8>, Error>;

    /// GET with extra request headers. Transports that cannot set headers use [`Transport::get`].
    fn get_headers(&mut self, url: &str, max: usize, _headers: &[(&str, &str)]) -> Result<Vec<u8>, Error> {
        self.get(url, max)
    }

    /// POSTs a JSON text and returns the answer. Transports that only fetch say so.
    fn post_json(&mut self, _url: &str, _max: usize, _json: &str) -> Result<Vec<u8>, Error> {
        Err(Error::Transport)
    }
}

/// Result of one metadata refresh.
#[derive(Clone, Debug, Default)]
pub struct RefreshReport {
    /// Packages parsed across all indexed components.
    pub packages: usize,
    /// True when the Release came from a verified clearsigned InRelease.
    pub signed: bool,
    /// Components fetched.
    pub components: usize,
    /// Compressed bytes downloaded.
    pub bytes: usize,
    /// Release label/suite for the UI.
    pub release: String,
}

/// Result of installing one package.
#[derive(Clone, Debug, Default)]
pub struct InstallReport {
    /// Package name.
    pub package: String,
    /// Version.
    pub version: String,
    /// `.deb` bytes.
    pub bytes: usize,
    /// Files/directories written.
    pub files: usize,
}

/// Release and index cache plus the install path.
pub struct Service {
    /// Sources in configuration order.
    pub sources: Vec<Source>,
    /// Release from the last successful refresh (first source).
    pub release: Option<Release>,
    /// Parsed candidates.
    pub index: Index,
    /// Unix time of the last refresh (0 when never).
    pub refreshed_at: i64,
    /// Human label (`Ubuntu noble`).
    pub label: String,
    /// True when the last successful refresh verified an InRelease signature.
    pub signed: bool,
}

impl Service {
    /// A service over the given sources.
    pub fn new(sources: Vec<Source>) -> Self {
        Self { sources, release: None, index: Index::default(), refreshed_at: 0, label: String::new(), signed: false }
    }

    /// The default: Ubuntu `main`, `restricted` and `multiverse` for `series`.
    pub fn ubuntu_main(series: &str) -> Self {
        Self::new(alloc::vec![Source::ubuntu_main(series)])
    }

    /// True once a refresh produced at least one package.
    pub fn ready(&self) -> bool {
        !self.index.entries.is_empty()
    }

    /// Number of candidates in the current index.
    pub fn package_count(&self) -> usize {
        self.index.entries.len()
    }

    /// Finds the newest candidate for `name`.
    pub fn find(&self, name: &str) -> Option<&Entry> {
        self.index.find(name)
    }

    /// Refreshes every enabled source: clearsigned InRelease, then each component's `Packages.gz`.
    pub fn refresh(&mut self, t: &mut dyn Transport, now: i64) -> Result<RefreshReport, Error> {
        self.refresh_with(t, now, true)
    }

    /// Test-only path for fixtures that do not carry a signature.
    #[cfg(test)]
    pub(crate) fn refresh_unsigned(&mut self, t: &mut dyn Transport, now: i64) -> Result<RefreshReport, Error> {
        self.refresh_with(t, now, false)
    }

    fn refresh_with(&mut self, t: &mut dyn Transport, now: i64, signed: bool) -> Result<RefreshReport, Error> {
        let mut out = RefreshReport::default();
        out.signed = signed;
        let mut index = Index::default();
        let mut first_release = None;
        let mut used = 0;
        for (si, source) in self.sources.iter().enumerate() {
            if !source.enabled {
                continue;
            }
            source.acceptable()?;
            let bytes = if signed {
                let ring = source.keyring();
                if ring.is_empty() {
                    return Err(Error::Signature("no trusted Release keyring is built in"));
                }
                let raw = match t.get(&source.inrelease_url()?, 32 << 20) {
                    Err(_) if source.optional() => continue, // not there today; the rest works without it
                    r => r?,
                };
                out.bytes += raw.len();
                verify_clearsigned(&raw, &ring)?
            } else {
                let raw = t.get(&source.release_url()?, 32 << 20)?;
                out.bytes += raw.len();
                raw
            };
            let text = core::str::from_utf8(&bytes).map_err(|_| Error::Parse)?;
            let release = Release::parse(text)?;
            release.check(source, now, 86_400)?;
            if first_release.is_none() {
                let mut l = release.origin.clone();
                if l.is_empty() {
                    l = release.label.clone();
                }
                if !release.suite.is_empty() {
                    if !l.is_empty() {
                        l.push(' ');
                    }
                    l.push_str(&release.suite);
                }
                self.label = l;
                first_release = Some(release.clone());
            }
            for comp in &source.components {
                let rel_path = alloc::format!("{}/binary-{}/Packages.gz", comp, source.arch);
                let Some(ent) = release.file(&rel_path) else { continue };
                let url = source.index_url(comp, "Packages.gz")?;
                // A partial mirror may lack a component; skip it rather than failing the whole
                // refresh. A file that *is* present but fails its hash is never skipped.
                let Ok(gz) = t.get(&url, 32 << 20) else { continue };
                verify(ent, &gz)?;
                let text = gunzip(&gz, 192 << 20)?;
                let text = core::str::from_utf8(&text).map_err(|_| Error::Parse)?;
                let mut part = Index::parse(text, si)?;
                part.entries.retain(|e| source.may_have(&e.package));
                out.packages += part.entries.len();
                out.components += 1;
                out.bytes += gz.len();
                index.entries.extend(part.entries);
                used += 1;
            }
        }
        if used == 0 {
            return Err(Error::NotFound);
        }
        self.index = index;
        self.release = first_release;
        self.refreshed_at = now;
        self.signed = signed;
        out.release = self.label.clone();
        Ok(out)
    }

    /// Downloads and verifies the `.deb` for `entry`.
    pub fn download(&self, entry: &Entry, t: &mut dyn Transport) -> Result<Vec<u8>, Error> {
        let source = self.sources.get(entry.source).ok_or(Error::NotFound)?;
        source.acceptable()?;
        let url = source.pool_url(&entry.filename)?;
        let data = t.get(&url, (entry.size as usize).saturating_add(1).max(1 << 20))?;
        if data.len() as u64 != entry.size {
            return Err(Error::Hash);
        }
        if !loos_pkgstate::sha256::verify(&data, &entry.sha256) {
            return Err(Error::Hash);
        }
        Ok(data)
    }

    /// Downloads, verifies and unpacks one named package into `sink`.
    ///
    /// Base libraries (`libc6`, `libstdc++6`, ...) are supplied by the Linux layer; this method
    /// installs the named payload, not a dependency closure. [`Service::plan`] reports the
    /// closure for a future transactional installer.
    pub fn install_named(&self, name: &str, t: &mut dyn Transport, sink: &mut dyn loos_dpkg::archive::Sink) -> Result<InstallReport, Error> {
        let entry = self.find(name).cloned().ok_or(Error::NotFound)?;
        let data = self.download(&entry, t)?;
        let files = loos_dpkg::archive::unpack(&data, sink).map_err(|e| match e {
            loos_dpkg::archive::Error::CompressionUnsupported => Error::Compression,
            _ => Error::Archive,
        })?;
        Ok(InstallReport { package: entry.package, version: entry.version, bytes: data.len(), files })
    }

    /// Dependency closure for `name` using the current index. The returned list is in install
    /// order and includes `name`; it does not include base packages the Linux layer provides.
    pub fn plan(&self, name: &str) -> Result<Vec<String>, Error> {
        let mut u = loos_dpkg::resolver::Universe::default();
        for e in &self.index.entries {
            let (Some(v), Some(dep)) = (loos_dpkg::version::Version::parse(&e.version), loos_dpkg::deps::parse(&e.depends)) else { continue };
            let pkg = loos_dpkg::resolver::Pkg { name: e.package.clone(), version: v, depends: dep, conflicts: Vec::new(), provides: e.provides.clone(), size_kib: e.size / 1024 };
            u.available.entry(e.package.clone()).or_insert_with(Vec::new).push(pkg);
        }
        // The Linux layer already provides these; treat them as installed at a high version so
        // the planner does not try to download a second libc into the user's tree.
        let spare: &[&str] = if name.starts_with("wine-") { &WINE_SPARE } else { &[] };
        for name in BASE_PACKAGES.iter().chain(spare) {
            if let Some(v) = loos_dpkg::version::Version::parse("999:999") {
                u.installed.insert(name.to_string(), loos_dpkg::resolver::Pkg { name: name.to_string(), version: v, depends: Vec::new(), conflicts: Vec::new(), provides: Vec::new(), size_kib: 0 });
            }
        }
        let plan = u.plan_install(name).map_err(|e| match e {
            loos_dpkg::resolver::Error::NotFound(_) => Error::NotFound,
            _ => Error::Parse,
        })?;
        Ok(plan.install.into_iter().map(|(n, _)| n).collect())
    }
}

/// Libraries the LoOS Linux layer already supplies. The resolver treats them as installed.
pub const BASE_PACKAGES: [&str; 15] = [
    "libc6", "libgcc-s1", "libstdc++6", "zlib1g", "libssl3", "libcrypt1", "libselinux1", "libpcre2-8-0",
    "libacl1", "libattr1", "libcap2", "libcom-err2", "libkeyutils1", "liblz4-1", "libzstd1",
];

/// What Wine's packages name that LoOS needs no Wine for: other sound servers, scanners, cameras, network capture. Each brings many others.
const WINE_SPARE: [&str; 6] = ["libasound2-plugins", "libsane1", "libgphoto2-6t64", "libgphoto2-port12t64", "libpcap0.8t64", "dpkg"];

/// Convenience: verify a downloaded `.deb` against an index entry.
pub fn verify_deb(entry: &Entry, data: &[u8]) -> Result<(), Error> {
    if data.len() as u64 != entry.size {
        return Err(Error::Hash);
    }
    let e = HashEntry { path: entry.filename.clone(), sha256: entry.sha256.clone(), size: entry.size };
    verify(&e, data)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::index::crc32;
    use alloc::collections::BTreeMap;

    struct Fixture {
        files: BTreeMap<String, Vec<u8>>,
    }

    impl Transport for Fixture {
        fn get(&mut self, url: &str, max: usize) -> Result<Vec<u8>, Error> {
            let b = self.files.get(url).cloned().ok_or(Error::Transport)?;
            if b.len() > max {
                return Err(Error::TooLarge);
            }
            Ok(b)
        }
    }

    fn gzip(data: &[u8]) -> Vec<u8> {
        let body = miniz_oxide::deflate::compress_to_vec(data, 6);
        let mut g = alloc::vec![0x1f, 0x8b, 8, 0, 0, 0, 0, 0, 0, 3];
        g.extend_from_slice(&body);
        g.extend_from_slice(&crc32(data).to_le_bytes());
        g.extend_from_slice(&(data.len() as u32).to_le_bytes());
        g
    }

    fn empty_deb() -> Vec<u8> {
        // ar + tar with one file `README` (the archive parser rejects an absolute path).
        let text = b"hello\n";
        let mut tar = alloc::vec![0u8; 512];
        tar[..6].copy_from_slice(b"README");
        tar[100..108].copy_from_slice(b"0000644\0");
        tar[124..136].copy_from_slice(alloc::format!("{:011o}\0", text.len()).as_bytes());
        tar[156] = b'0';
        tar[257..263].copy_from_slice(b"ustar\0");
        tar[263..265].copy_from_slice(b"00");
        tar.extend_from_slice(text);
        tar.resize(1024, 0);
        tar.extend_from_slice(&[0u8; 1024]);
        let mut ar = b"!<arch>\n".to_vec();
        let mut h = [b' '; 60];
        h[..8].copy_from_slice(b"data.tar");
        h[16..28].copy_from_slice(alloc::format!("{:<12}", 0).as_bytes());
        h[28..34].copy_from_slice(alloc::format!("{:<6}", 0).as_bytes());
        h[34..40].copy_from_slice(alloc::format!("{:<6}", 0).as_bytes());
        h[40..48].copy_from_slice(alloc::format!("{:<8}", "100644").as_bytes());
        h[48..58].copy_from_slice(alloc::format!("{:<10}", tar.len()).as_bytes());
        h[58] = b'`';
        h[59] = b'\n';
        ar.extend_from_slice(&h);
        ar.extend_from_slice(&tar);
        if tar.len() % 2 != 0 {
            ar.push(b'\n');
        }
        ar
    }

    #[test]
    fn refresh_verifies_release_and_index_then_downloads() {
        let base = "https://archive.ubuntu.com/ubuntu";
        let deb = empty_deb();
        let idx_text = "\
Package: hello
Version: 2.10-3
Architecture: amd64
Filename: pool/main/h/hello/hello_2.10-3_amd64.deb
Size: SIZE_PLACEHOLDER
SHA256: SHA256_PLACEHOLDER
Description: friendly greeting
";
        let idx_text = idx_text
            .replace("SIZE_PLACEHOLDER", &alloc::format!("{}", deb.len()))
            .replace("SHA256_PLACEHOLDER", &loos_pkgstate::sha256::hex(&loos_pkgstate::sha256::digest(&deb)));
        let gz = gzip(idx_text.as_bytes());
        let release = alloc::format!(
            "Origin: Ubuntu\nSuite: noble\nCodename: noble\nDate: Thu, 25 Apr 2024 15:11:21 UTC\nSHA256:\n {} {} main/binary-amd64/Packages.gz\n",
            loos_pkgstate::sha256::hex(&loos_pkgstate::sha256::digest(&gz)),
            gz.len()
        );
        let mut fx = Fixture { files: BTreeMap::new() };
        fx.files.insert(alloc::format!("{base}/dists/noble/Release"), release.into_bytes());
        fx.files.insert(alloc::format!("{base}/dists/noble/main/binary-amd64/Packages.gz"), gz);
        fx.files.insert(alloc::format!("{base}/pool/main/h/hello/hello_2.10-3_amd64.deb"), deb);
        let mut s = Service::ubuntu_main("noble");
        let r = s.refresh_unsigned(&mut fx, 1_800_000_000).unwrap();
        assert_eq!(r.packages, 1);
        assert!(s.ready());
        assert_eq!(s.find("hello").unwrap().version, "2.10-3");
        let report = s.install_named("hello", &mut fx, &mut MemSink::default()).unwrap();
        assert_eq!(report.files, 1);
    }

    #[test]
    fn a_tampered_index_is_refused() {
        let base = "https://archive.ubuntu.com/ubuntu";
        let gz = gzip(b"Package: hello\n");
        let release = alloc::format!("Suite: noble\nSHA256:\n {} {} main/binary-amd64/Packages.gz\n", "0".repeat(64), gz.len());
        let mut fx = Fixture { files: BTreeMap::new() };
        fx.files.insert(alloc::format!("{base}/dists/noble/Release"), release.into_bytes());
        fx.files.insert(alloc::format!("{base}/dists/noble/main/binary-amd64/Packages.gz"), gz);
        let mut s = Service::ubuntu_main("noble");
        assert!(matches!(s.refresh_unsigned(&mut fx, 1_800_000_000), Err(Error::Hash)));
    }

    #[test]
    fn resolves_a_virtual_dependency_provided_by_another_package() {
        use alloc::string::ToString;
        let v = |s: &str| loos_dpkg::version::Version::parse(s).unwrap();
        let base = Entry {
            package: "dbus".into(), version: "1.14".into(), arch: "amd64".into(), filename: "pool/dbus.deb".into(),
            sha256: "0".repeat(64), size: 1, depends: String::new(), provides: alloc::vec![("default-dbus-system-bus".to_string(), Some(v("1.14")))],
            section: "admin".into(), description: String::new(), source: 0,
        };
        let app = Entry {
            package: "flatpak".into(), version: "1.14".into(), arch: "amd64".into(), filename: "pool/flatpak.deb".into(),
            sha256: "0".repeat(64), size: 1, depends: "default-dbus-system-bus, bubblewrap".into(), provides: Vec::new(),
            section: "admin".into(), description: String::new(), source: 0,
        };
        let bw = Entry {
            package: "bubblewrap".into(), version: "0.9".into(), arch: "amd64".into(), filename: "pool/bwrap.deb".into(),
            sha256: "0".repeat(64), size: 1, depends: String::new(), provides: Vec::new(),
            section: "admin".into(), description: String::new(), source: 0,
        };
        let mut s = Service::new(Vec::new());
        s.index.entries = alloc::vec![base, app, bw];
        let plan = s.plan("flatpak").unwrap();
        assert!(plan.contains(&"dbus".to_string()));
        assert!(plan.contains(&"bubblewrap".to_string()));
    }

    #[derive(Default)]
    struct MemSink {
        files: usize,
    }
    impl loos_dpkg::archive::Sink for MemSink {
        fn mkdir(&mut self, _p: &str, _m: u32) -> Result<(), ()> { self.files += 1; Ok(()) }
        fn file(&mut self, _p: &str, _m: u32, _d: &[u8]) -> Result<(), ()> { self.files += 1; Ok(()) }
        fn symlink(&mut self, _p: &str, _t: &str) -> Result<(), ()> { Ok(()) }
    }
}
