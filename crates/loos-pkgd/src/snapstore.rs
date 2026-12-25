//! Snap Store metadata, SHA3-384 verification and SquashFS installation.

use crate::json::{self, Value};
use crate::sha3;
use crate::snap::Snap;
use crate::{Error, Transport};
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use loos_fs::squashfs::Sink;

const INFO: &str = "https://api.snapcraft.io/v2/snaps/info/";
const HEADERS: [(&str, &str); 3] = [("X-Ubuntu-Series", "16"), ("Snap-Device-Series", "16"), ("Accept", "application/json")];

/// One downloadable snap revision.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SnapInfo {
    /// Snap name.
    pub name: String,
    /// Version string.
    pub version: String,
    /// Revision number.
    pub revision: i64,
    /// Architecture (`amd64`).
    pub arch: String,
    /// Download URL.
    pub url: String,
    /// SHA3-384, lower-case hex.
    pub sha3_384: String,
    /// Download size.
    pub size: u64,
}

/// Result of a snap install.
#[derive(Clone, Debug)]
pub struct SnapInstallReport {
    /// Snap name.
    pub name: String,
    /// Version.
    pub version: String,
    /// Revision.
    pub revision: i64,
    /// Bytes downloaded.
    pub bytes: usize,
    /// Files/directories extracted.
    pub files: usize,
    /// Default app command (path components).
    pub command: Option<Vec<String>>,
    /// The base snap it runs on.
    pub base: Option<String>,
}

/// Parses the `channel-map` response, choosing `stable` for `arch`.
pub fn parse_info(text: &str, arch: &str) -> Result<SnapInfo, Error> {
    let v = json::parse(text).ok_or(Error::Parse)?;
    let map = v.get("channel-map").and_then(Value::as_arr).ok_or(Error::Parse)?;
    for item in map {
        let channel = item.get("channel").ok_or(Error::Parse)?;
        if channel.get("architecture").and_then(Value::as_str) != Some(arch) {
            continue;
        }
        if channel.get("name").and_then(Value::as_str) != Some("stable") {
            continue;
        }
        let d = item.get("download").ok_or(Error::Parse)?;
        // The v2 response does not repeat the name; the caller requested it.
        let name = item.get("name").and_then(Value::as_str).unwrap_or("").to_string();
        let sha = d.get("sha3-384").and_then(Value::as_str).ok_or(Error::Parse)?.to_ascii_lowercase();
        if sha.len() != 96 || !sha.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(Error::Parse);
        }
        return Ok(SnapInfo {
            name,
            version: item.get("version").and_then(Value::as_str).unwrap_or("").to_string(),
            revision: item.get("revision").and_then(Value::as_i64).unwrap_or(0),
            arch: arch.to_string(),
            url: d.get("url").and_then(Value::as_str).ok_or(Error::Parse)?.to_string(),
            sha3_384: sha,
            size: d.get("size").and_then(Value::as_i64).unwrap_or(0).max(0) as u64,
        });
    }
    Err(Error::NotFound)
}

/// Fetches info for `name` from the Snap Store.
pub fn fetch_info(name: &str, t: &mut dyn Transport) -> Result<SnapInfo, Error> {
    let url = format!("{INFO}{name}");
    let body = t.get_headers(&url, 4 << 20, &HEADERS)?;
    let text = core::str::from_utf8(&body).map_err(|_| Error::Parse)?;
    let mut info = parse_info(text, "amd64")?;
    info.name = name.to_string();
    Ok(info)
}

/// Bigger images are fetched and kept in pieces of this size.
const PIECE: u64 = 64 << 20;

/// The image, in pieces of `piece` bytes if it is longer than that.
fn fetch(info: &SnapInfo, piece: u64, t: &mut dyn Transport) -> Result<Vec<Vec<u8>>, Error> {
    if info.size <= piece {
        return Ok(alloc::vec![t.get(&info.url, (info.size as usize).saturating_add(1).max(1 << 20))?]);
    }
    let mut out = Vec::new();
    let mut at = 0;
    while at < info.size {
        let n = piece.min(info.size - at);
        let part = t.get_headers(&info.url, n as usize, &[("Range", &format!("bytes={at}-{}", at + n - 1))])?;
        if part.len() as u64 != n {
            return Err(Error::Hash);
        }
        out.push(part);
        at += n;
    }
    Ok(out)
}

/// Downloads, verifies and extracts a snap through `sink`.
pub fn install(name: &str, t: &mut dyn Transport, sink: &mut dyn Sink) -> Result<SnapInstallReport, Error> {
    let info = fetch_info(name, t)?;
    let data = fetch(&info, PIECE, t)?;
    if data.iter().map(|p| p.len() as u64).sum::<u64>() != info.size || hex_lower(&sha3::sha3_384_of(data.iter().map(Vec::as_slice))) != info.sha3_384 {
        return Err(Error::Hash);
    }
    let mut snap = Snap::from_pieces(data)?;
    let version = snap.version().unwrap_or(&info.version).to_string();
    let snap_name = snap.name().unwrap_or(&info.name).to_string();
    let command = snap.default_command();
    let base = snap.base().map(String::from);
    let files = snap.extract(sink)?;
    Ok(SnapInstallReport { name: snap_name, version, revision: info.revision, bytes: info.size as usize, files, command, base })
}

fn hex_lower(d: &[u8]) -> String {
    core::str::from_utf8(&sha3::hex(d)).unwrap_or("").to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::collections::BTreeMap;
    use loos_fs::squashfs::Sink as _;

    struct T {
        files: BTreeMap<String, Vec<u8>>,
    }
    impl Transport for T {
        fn get(&mut self, url: &str, max: usize) -> Result<Vec<u8>, Error> {
            let b = self.files.get(url).cloned().ok_or(Error::Transport)?;
            if b.len() > max {
                return Err(Error::TooLarge);
            }
            Ok(b)
        }
        fn get_headers(&mut self, url: &str, max: usize, h: &[(&str, &str)]) -> Result<Vec<u8>, Error> {
            let Some((_, r)) = h.iter().find(|h| h.0 == "Range") else { return self.get(url, max) };
            let (from, to) = r.strip_prefix("bytes=").and_then(|r| r.split_once('-')).unwrap();
            Ok(self.get(url, usize::MAX)?[from.parse().unwrap()..=to.parse().unwrap()].to_vec())
        }
    }

    #[derive(Default)]
    struct M {
        files: usize,
        links: usize,
    }
    impl Sink for M {
        fn mkdir(&mut self, _p: &str, _m: u16) -> loos_fs::Result<()> { self.files += 1; Ok(()) }
        fn file(&mut self, _p: &str, _m: u16, _d: &[u8]) -> loos_fs::Result<()> { self.files += 1; Ok(()) }
        fn symlink(&mut self, _p: &str, _t: &str) -> loos_fs::Result<()> { self.links += 1; Ok(()) }
    }

    #[test]
    fn installs_a_verified_snap() {
        let snap = include_bytes!("../../loos-fs/tests/data/hello-world.snap").to_vec();
        let sha = hex_lower(&sha3::sha3_384(&snap));
        let info = format!(
            r#"{{"channel-map":[{{"channel":{{"architecture":"amd64","name":"stable"}},"download":{{"sha3-384":"{}","size":{},"url":"https://cdn/hello-world.snap"}},"revision":29,"version":"6.4"}}]}}"#,
            sha,
            snap.len()
        );
        let mut t = T { files: BTreeMap::new() };
        t.files.insert("https://api.snapcraft.io/v2/snaps/info/hello-world".into(), info.into_bytes());
        t.files.insert("https://cdn/hello-world.snap".into(), snap);
        let mut m = M::default();
        let r = install("hello-world", &mut t, &mut m).unwrap();
        assert_eq!(r.name, "hello-world");
        assert_eq!(r.version, "6.4");
        assert_eq!(r.revision, 29);
        assert!(m.files > 3);
        assert_eq!(r.command, Some(alloc::vec!["bin".to_string(), "echo".to_string()]));
    }

    #[test]
    fn a_big_one_comes_in_pieces() {
        let snap = include_bytes!("../../loos-fs/tests/data/hello-world.snap").to_vec();
        let info = SnapInfo { name: "x".into(), version: String::new(), revision: 1, arch: "amd64".into(), url: "u".into(), sha3_384: String::new(), size: snap.len() as u64 };
        let mut t = T { files: BTreeMap::from([("u".into(), snap.clone())]) };
        for piece in [1000, 4096, snap.len() as u64 - 1, snap.len() as u64] {
            let p = fetch(&info, piece, &mut t).unwrap();
            assert_eq!((p.len() as u64, p.concat() == snap), (info.size.div_ceil(piece), true));
            assert_eq!(sha3::sha3_384_of(p.iter().map(Vec::as_slice)), sha3::sha3_384(&snap));
            let (mut s, mut whole) = (Snap::from_pieces(p).unwrap(), Snap::from_bytes(snap.clone()).unwrap());
            assert_eq!(s.read_file("/bin/echo").unwrap(), whole.read_file("/bin/echo").unwrap());
        }
    }

    #[test]
    fn a_tampered_snap_is_refused() {
        let snap = include_bytes!("../../loos-fs/tests/data/hello-world.snap").to_vec();
        let info = format!(
            r#"{{"channel-map":[{{"channel":{{"architecture":"amd64","name":"stable"}},"download":{{"sha3-384":"{}","size":{},"url":"https://cdn/hello-world.snap"}},"revision":29,"version":"6.4"}}]}}"#,
            "0".repeat(96),
            snap.len()
        );
        let mut t = T { files: BTreeMap::new() };
        t.files.insert("https://api.snapcraft.io/v2/snaps/info/hello-world".into(), info.into_bytes());
        t.files.insert("https://cdn/hello-world.snap".into(), snap);
        let mut m = M::default();
        assert!(matches!(install("hello-world", &mut t, &mut m), Err(Error::Hash)));
    }
}
