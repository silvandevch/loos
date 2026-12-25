//! Chocolatey's community repository (`community.chocolatey.org`): its list, and what a package installs.
//!
//! A package (`.nupkg`, a zip) has the installer inside, or a script that says where it is. [`crate::pwsh`] reads that script;
//! nothing of it runs. The repository's answers come over HTTPS and name each package's SHA-512; an installer from elsewhere
//! needs the SHA-256 or SHA-512 the script has for it.

use crate::catalog::{Checksum, Installer, Origin, RemoteApp};
use crate::{pwsh, Error, Transport};
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use loos_msix::xml::{self, Node};
use loos_msix::zip::Archive;

const API: &str = "https://community.chocolatey.org/api/v2/";
/// Packages with their installer inside are at most this large.
const MAX_PACKAGE: usize = 400 << 20;

/// What a package needs from its entry in the list.
struct Entry {
    app: RemoteApp,
    sha512: String,
}

/// Packages by popularity, `size` from the `page`th on; with a `query`, those it matches.
pub fn list(t: &mut dyn Transport, query: &str, page: usize, size: usize) -> Result<Vec<RemoteApp>, Error> {
    let q = crate::catalog::encode(&query.replace('\'', "''"));
    let url = alloc::format!("{API}Search()?$filter=IsLatestVersion&$orderby=DownloadCount%20desc&$skip={}&$top={size}&searchTerm='{q}'&targetFramework=''&includePrerelease=false", page * size);
    Ok(parse(&t.get(&url, 8 << 20)?)?.into_iter().map(|e| e.app).filter(|a| is_app(&a.id)).collect())
}

/// Not Chocolatey's own parts, updates of Windows, or the half of a package that the one without `.install` brings.
fn is_app(id: &str) -> bool {
    let id = id.to_ascii_lowercase();
    let update = id.strip_prefix("kb").is_some_and(|n| n.len() >= 5 && n.bytes().all(|b| b.is_ascii_digit()));
    !(update || id == "chocolatey" || id.ends_with(".extension") || id.ends_with(".install") || id.ends_with(".hook"))
}

fn parse(data: &[u8]) -> Result<Vec<Entry>, Error> {
    let text = core::str::from_utf8(data).map_err(|_| Error::Parse)?.trim_start_matches('\u{feff}');
    let feed = xml::parse(text).map_err(|_| Error::Parse)?;
    let one = |e: &Node| {
        let id = e.kid("title")?.text.trim().to_string();
        let p = e.kid("properties")?;
        let get = |k: &str| p.kid(k).map_or(String::new(), |n| n.text.trim().to_string());
        let mut app = RemoteApp::new(Origin::Chocolatey, &id);
        let title = get("Title");
        let title = title.strip_suffix(')').and_then(|t| t.rsplit_once(" (")).filter(|t| t.1.eq_ignore_ascii_case("install")).map_or(title.as_str(), |t| t.0);
        app.name = if title.is_empty() { id } else { title.into() };
        app.version = get("Version");
        app.publisher = e.kid("author").and_then(|a| a.kid("name")).map_or(String::new(), |n| n.text.trim().into());
        app.description = get("Description");
        app.summary = e.kid("summary").map(|s| s.text.trim()).filter(|s| !s.is_empty()).unwrap_or(&app.description).lines().next().unwrap_or("").into();
        app.category = get("Tags").split_whitespace().next().unwrap_or("").into();
        Some(Entry { app, sha512: if get("PackageHashAlgorithm").eq_ignore_ascii_case("sha512") { get("PackageHash") } else { String::new() } })
    };
    if feed.local() == "entry" { Ok(one(&feed).into_iter().collect()) } else { Ok(feed.kids("entry").filter_map(one).collect()) }
}

/// The entry of the newest version of `id`.
fn newest(t: &mut dyn Transport, id: &str) -> Result<Entry, Error> {
    if id.is_empty() || !id.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_')) {
        return Err(Error::BadUrl);
    }
    let url = alloc::format!("{API}Packages()?$filter=(tolower(Id)%20eq%20'{}')%20and%20IsLatestVersion", id.to_ascii_lowercase());
    parse(&t.get(&url, 4 << 20)?)?.into_iter().next().ok_or(Error::NotFound)
}
/// The newest version of package `id`.
pub fn version(t: &mut dyn Transport, id: &str) -> Result<String, Error> {
    newest(t, id).map(|e| e.app.version)
}

/// What installing a package comes to.
#[derive(Clone, Debug)]
pub struct Plan {
    /// Display name.
    pub title: String,
    pub version: String,
    /// How it is installed. Without an address, `data` is it.
    pub installer: Installer,
    /// The installer or program, if the package had it.
    pub data: Vec<u8>,
}

/// Fetches package `id`, and the one it only stands for, and finds out what it installs.
pub fn plan(t: &mut dyn Transport, id: &str) -> Result<Plan, Error> {
    let (mut id, mut title, mut version) = (id.to_string(), None, None);
    // (`vlc` is an empty package that depends on `vlc.install`, `python` on `python3`, and that on `python315`.)
    for _ in 0..4 {
        let entry = newest(t, &id)?;
        let title = title.get_or_insert(entry.title()).clone();
        let app = entry.app;
        let version: String = version.get_or_insert(app.version.clone()).clone();
        let data = t.get(&alloc::format!("{API}package/{}/{}", app.id, app.version), MAX_PACKAGE)?;
        if entry.sha512.is_empty() || base64(&loos_security::sha512::sha512(&data)) != entry.sha512 {
            return Err(Error::Hash);
        }
        match contents(&data, &app)? {
            Contents::App(installer, data) => return Ok(Plan { title, version, installer, data }),
            Contents::Only(next) => id = next,
        }
    }
    Err(Error::Script("it only stands for other packages"))
}
impl Entry {
    /// Its name without "(Install)" and the like.
    fn title(&self) -> String {
        let n = &self.app.name;
        n.split(" (").next().unwrap_or(n).trim().into()
    }
}

enum Contents {
    App(Installer, Vec<u8>),
    /// Nothing of its own: this package is it.
    Only(String),
}

fn contents(data: &[u8], app: &RemoteApp) -> Result<Contents, Error> {
    let z = Archive::open(data).map_err(|_| Error::Archive)?;
    // Names in it are parts of addresses, with their characters escaped.
    let names: Vec<(String, &str)> = z.entries().iter().filter(|e| !e.is_dir()).map(|e| (unescape(&e.name), e.name.as_str())).collect();
    let files: Vec<&str> = names.iter().map(|n| n.0.as_str()).collect();
    let read = |file: &str| names.iter().find(|n| n.0 == file).and_then(|n| z.read(n.1).ok());
    let text = |file: &str| read(file).map(|b| String::from_utf8_lossy(&b).into_owned());
    let ends = |f: &str, end: &str| f.len() >= end.len() && f.is_char_boundary(f.len() - end.len()) && f[f.len() - end.len()..].eq_ignore_ascii_case(end);
    if let Some(script) = files.iter().find(|f| ends(f, "chocolateyinstall.ps1")) {
        let package = pwsh::Package { id: &app.id, version: &app.version, title: &app.name, script, files: &files };
        let script = text(script).ok_or(Error::Archive)?;
        match pwsh::read(&script, &package) {
            Ok(i) => return take(i, read),
            Err(why) if installs(&script) => return Err(Error::Script(why)),
            Err(why) if portable(&files).is_none() => return only(&text, &files, app).map(Contents::Only).ok_or(Error::Script(why)),
            // It is beside the program itself and only tidies up.
            Err(_) => {}
        }
    }
    // No script: programs in it are the app, as they are.
    if let Some(exe) = portable(&files) {
        let installer = Installer { arch: "neutral".into(), kind: "zip".into(), program: Some(exe.into()), installs: false, url: String::new(), sum: Checksum::Checked, silent: None };
        return Ok(Contents::App(installer, data.to_vec()));
    }
    only(&text, &files, app).map(Contents::Only).ok_or(Error::Script("it has neither a program nor an installer"))
}

/// Whether a script calls something that installs, more than a shortcut or a path.
fn installs(script: &str) -> bool {
    const HARMLESS: [&str; 6] = ["binfile", "chocolateyshortcut", "chocolateypath", "chocolateyenvironmentvariable", "chocolateyfileassociation", "chocolateyexplorermenuitem"];
    let lines: Vec<&str> = script.trim_start_matches('\u{feff}').lines().filter(|l| !l.trim_start().starts_with('#')).collect();
    let s = lines.join("\n").to_ascii_lowercase();
    s.contains("start-chocolateyprocess") || s.match_indices("install-").any(|(i, w)| !s[..i].ends_with(|c: char| c.is_alphanumeric() || c == '-') && !HARMLESS.iter().any(|h| s[i + w.len()..].starts_with(h)))
}

/// The program of a package without an installer: called like it, or the first.
fn portable<'a>(files: &[&'a str]) -> Option<&'a str> {
    let exes = || files.iter().copied().filter(|f| f.to_ascii_lowercase().ends_with(".exe") && !["unins", "setup", "install"].iter().any(|w| f.to_ascii_lowercase().contains(w)));
    exes().find(|f| f.to_ascii_lowercase().contains("64")).or_else(|| exes().next())
}

/// The dependency that is the app: called like the package, or the only one.
fn only(text: &dyn Fn(&str) -> Option<String>, files: &[&str], app: &RemoteApp) -> Option<String> {
    let spec = xml::parse(text(files.iter().find(|f| f.ends_with(".nuspec"))?)?.trim_start_matches('\u{feff}')).ok()?;
    let deps = spec.kid("metadata")?.kid("dependencies")?;
    let all: Vec<&str> = deps.kids("dependency").chain(deps.kids("group").flat_map(|g| g.kids("dependency"))).filter_map(|d| d.attr("id")).filter(|i| is_app(i) || i.to_ascii_lowercase().ends_with(".install")).collect();
    let own = app.id.to_ascii_lowercase();
    let like = all.iter().find(|i| i.to_ascii_lowercase().starts_with(&own));
    like.or(if all.len() == 1 { all.first() } else { None }).filter(|i| !i.eq_ignore_ascii_case(&own)).map(|i| i.to_string())
}

fn take(i: pwsh::Install, read: impl Fn(&str) -> Option<Vec<u8>>) -> Result<Contents, Error> {
    let inside = i.url.is_empty();
    let sum = match (inside, i.sum_type.as_str(), i.sum.len()) {
        (true, ..) => Checksum::Checked,
        (_, "sha256" | "", 64) => Checksum::Sha256(i.sum),
        (_, "sha512" | "", 128) => Checksum::Sha512(i.sum),
        (_, _, 0) => return Err(Error::Script("it has no checksum for the installer")),
        _ => return Err(Error::Script("its checksum is of an old kind that proves nothing (MD5 or SHA-1)")),
    };
    if !inside && !i.url.starts_with("https://") && !i.url.starts_with("http://") {
        return Err(Error::BadUrl);
    }
    let data = if inside { read(&i.file).ok_or(Error::Archive)? } else { Vec::new() };
    let kind = if matches!(i.kind.as_str(), "exe" | "msi" | "msu" | "msp" | "zip" | "7z") { i.kind } else { "exe".into() };
    if matches!(kind.as_str(), "msu" | "msp" | "7z") {
        return Err(Error::Script("it is an update of Windows, or an archive LoOS cannot open"));
    }
    let installer = Installer { arch: "neutral".into(), installs: kind != "zip", kind, program: None, url: i.url, sum, silent: Some(i.silent).filter(|s| !s.is_empty()) };
    Ok(Contents::App(installer, data))
}

fn unescape(s: &str) -> String {
    let mut out = Vec::new();
    let b = s.as_bytes();
    let mut i = 0;
    while i < b.len() {
        let hex = (b[i] == b'%').then(|| s.get(i + 1..i + 3)).flatten().and_then(|h| u8::from_str_radix(h, 16).ok());
        out.push(hex.unwrap_or(b[i]));
        i += if hex.is_some() { 3 } else { 1 };
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn base64(data: &[u8]) -> String {
    const A: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for c in data.chunks(3) {
        let n = u32::from(c[0]) << 16 | u32::from(*c.get(1).unwrap_or(&0)) << 8 | u32::from(*c.get(2).unwrap_or(&0));
        for i in 0..4 {
            out.push(if i <= c.len() { A[(n >> (18 - 6 * i) & 63) as usize] as char } else { '=' });
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_list() {
        let feed = r#"<?xml version="1.0" encoding="utf-8"?><feed xmlns:d="x" xmlns:m="y" xmlns="z"><title>Search</title><entry><id>u</id><title type="text">vlc</title><summary type="text">Player</summary><author><name>VideoLAN</name></author><m:properties><d:Version>3.0.24</d:Version><d:Title>VLC (Install)</d:Title><d:Description>All &amp; every</d:Description><d:Tags>vlc media</d:Tags><d:PackageHash>aa==</d:PackageHash><d:PackageHashAlgorithm>SHA512</d:PackageHashAlgorithm></m:properties></entry></feed>"#;
        let l = parse(feed.as_bytes()).unwrap();
        let a = &l[0].app;
        assert_eq!((a.id.as_str(), a.version.as_str(), a.publisher.as_str(), a.summary.as_str(), a.description.as_str()), ("vlc", "3.0.24", "VideoLAN", "Player", "All & every"));
        assert_eq!(a.name, "VLC");
        assert_eq!((l[0].title().as_str(), l[0].sha512.as_str()), ("VLC", "aa=="));
        assert!(!is_app("KB2919355") && !is_app("chocolatey-core.extension") && !is_app("vlc.install") && is_app("kbd") && is_app("putty.portable"));
    }

    #[test]
    fn small_helpers() {
        assert_eq!([&b""[..], b"f", b"fo", b"foo"].map(base64), ["", "Zg==", "Zm8=", "Zm9v"]);
        assert_eq!(unescape("a%20b%2.c"), "a b%2.c");
        assert!(installs("x\nInstall-Python -a") && !installs("Uninstall-X; Install-BinFile a b") && !installs("Remove-Item *.txt") && !installs("\u{feff}#Install-VirtualPackage 'a' 'b'"));
        assert_eq!(portable(&["tools/uninstall.exe", "tools/a.exe", "tools/a64.exe"]), Some("tools/a64.exe"));
    }

    #[test]
    fn weak_or_missing_checksums_are_refused() {
        let i = |sum: &str, t: &str| pwsh::Install { kind: "exe".into(), url: "https://e/a.exe".into(), sum: sum.into(), sum_type: t.into(), ..Default::default() };
        let r = |i| take(i, |_| None).is_ok();
        assert!(r(i(&"a".repeat(64), "sha256")) && r(i(&"a".repeat(128), "")));
        assert!(!r(i("", "")) && !r(i(&"a".repeat(32), "md5")) && !r(i(&"a".repeat(40), "sha1")));
    }
}
