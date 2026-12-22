//! Live catalogues: the same Store views, backed by real remote indexes instead of a fixed list.
//!
//! * Snap Store search (`api.snapcraft.io`)
//! * Flathub's AppStream id list + per-app metadata (`flathub.org/api/v2/appstream`)
//! * Winget's own source index (`cdn.winget.microsoft.com/cache/source.msix` → SQLite)
//! * Ubuntu's signed archive index (handled by [`crate::Service`])
//!
//! Nothing in this module hardcodes an app. Results are fetched when the user searches.

use crate::json::{self, Value};
use crate::wingetidx::Index as WingetIndex;
use crate::wingetidx::App as WingetIndexApp;
use crate::{Error, Transport};
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

/// Where an app comes from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Origin {
    /// Signed Ubuntu archive.
    Ubuntu,
    /// Snap Store.
    Snap,
    /// Flathub.
    Flathub,
    /// Winget source.
    Winget,
    /// Built for LoOS.
    Loos,
}

impl Origin {
    /// Stable id.
    pub const fn id(self) -> &'static str {
        match self {
            Origin::Ubuntu => "ubuntu",
            Origin::Snap => "snap",
            Origin::Flathub => "flathub",
            Origin::Winget => "winget",
            Origin::Loos => "loos",
        }
    }
    /// Human label.
    pub const fn label(self) -> &'static str {
        match self {
            Origin::Ubuntu => "Ubuntu",
            Origin::Snap => "Snap",
            Origin::Flathub => "Flathub",
            Origin::Winget => "Winget",
            Origin::Loos => "LoOS",
        }
    }
}

/// One app from a live source.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RemoteApp {
    /// Source.
    pub origin: Origin,
    /// Source identifier (snap name, flatpak id, winget id, ubuntu package).
    pub id: String,
    /// Display name.
    pub name: String,
    /// Publisher / developer.
    pub publisher: String,
    /// Version.
    pub version: String,
    /// One-line summary.
    pub summary: String,
    /// Longer description.
    pub description: String,
    /// Category (first one the source provides).
    pub category: String,
}

impl RemoteApp {
    fn new(origin: Origin, id: &str) -> Self {
        Self {
            origin,
            id: id.to_string(),
            name: id.to_string(),
            publisher: String::new(),
            version: String::new(),
            summary: String::new(),
            description: String::new(),
            category: String::new(),
        }
    }
}

const SNAP_SEARCH: &str = "https://api.snapcraft.io/v2/snaps/find?q=";
const SNAP_FEATURED: &str = "https://api.snapcraft.io/v2/snaps/find?category=featured";
const FLATHUB_POPULAR: &str = "https://flathub.org/api/v2/collection/popular?page=1&per_page=";
const SNAP_FIELDS: &str = "&fields=title,summary,publisher,version,media,categories,description";
const SNAP_HEADERS: [(&str, &str); 2] = [("Snap-Device-Series", "16"), ("Accept", "application/json")];
const FLATHUB_IDS: &str = "https://flathub.org/api/v2/appstream";
const FLATHUB_APP: &str = "https://flathub.org/api/v2/appstream/";
const WINGET_MSIX: &str = "https://cdn.winget.microsoft.com/cache/source.msix";
const WINGET_RAW: &str = "https://raw.githubusercontent.com/microsoft/winget-pkgs/master/";

/// Percent-encode a query for a URL.
pub fn encode(q: &str) -> String {
    let mut out = String::new();
    for b in q.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// Search the Snap Store. Returns up to `limit` apps.
pub fn snap_search(t: &mut dyn Transport, query: &str, limit: usize) -> Result<Vec<RemoteApp>, Error> {
    let url = format!("{SNAP_SEARCH}{}{SNAP_FIELDS}", encode(query));
    let data = t.get_headers(&url, 8 << 20, &SNAP_HEADERS)?;
    let text = core::str::from_utf8(&data).map_err(|_| Error::Parse)?;
    Ok(parse_snap(text, limit))
}

/// The Snap Store's own featured list.
pub fn snap_featured(t: &mut dyn Transport, limit: usize) -> Result<Vec<RemoteApp>, Error> {
    let url = format!("{SNAP_FEATURED}{SNAP_FIELDS}");
    let data = t.get_headers(&url, 8 << 20, &SNAP_HEADERS)?;
    let text = core::str::from_utf8(&data).map_err(|_| Error::Parse)?;
    Ok(parse_snap(text, limit))
}

/// Flathub's most installed apps.
pub fn flathub_popular(t: &mut dyn Transport, limit: usize) -> Result<Vec<RemoteApp>, Error> {
    let url = format!("{FLATHUB_POPULAR}{limit}");
    let data = t.get(&url, 4 << 20)?;
    let text = core::str::from_utf8(&data).map_err(|_| Error::Parse)?;
    let v = json::parse(text).ok_or(Error::Parse)?;
    let hits = v.get("hits").and_then(Value::as_arr).ok_or(Error::Parse)?;
    Ok(hits
        .iter()
        .filter_map(|h| {
            let field = |k: &str| h.get(k).and_then(Value::as_str).unwrap_or("").to_string();
            let id = field("app_id");
            if id.is_empty() {
                return None;
            }
            let mut app = RemoteApp::new(Origin::Flathub, &id);
            app.name = field("name");
            app.summary = field("summary");
            app.description = field("description");
            app.publisher = field("developer_name");
            Some(app)
        })
        .take(limit)
        .collect())
}

/// Parse a Snap Store `find` response.
pub fn parse_snap(text: &str, limit: usize) -> Vec<RemoteApp> {
    let Some(v) = json::parse(text) else { return Vec::new() };
    let Some(results) = v.get("results").and_then(Value::as_arr) else { return Vec::new() };
    let mut out = Vec::new();
    for item in results {
        let Some(name) = item.get("name").and_then(Value::as_str) else { continue };
        let snap = item.get("snap");
        let mut app = RemoteApp::new(Origin::Snap, name);
        if let Some(s) = snap {
            app.name = s.get("title").and_then(Value::as_str).filter(|x| !x.is_empty()).unwrap_or(name).to_string();
            app.summary = s.get("summary").and_then(Value::as_str).unwrap_or("").to_string();
            app.description = s.get("description").and_then(Value::as_str).unwrap_or("").to_string();
            if let Some(p) = s.get("publisher") {
                app.publisher = p.get("display-name").and_then(Value::as_str).unwrap_or("").to_string();
            }
            if let Some(c) = s.get("categories").and_then(Value::as_arr).and_then(|a| a.first()) {
                app.category = c.get("name").and_then(Value::as_str).unwrap_or("").to_string();
            }
        }
        app.version = item
            .get("revision")
            .and_then(|r| r.get("version"))
            .and_then(Value::as_str)
            .or_else(|| item.get("version").and_then(Value::as_str))
            .unwrap_or("")
            .to_string();
        out.push(app);
        if out.len() >= limit {
            break;
        }
    }
    out
}

/// The Flathub AppStream id list (all published apps).
pub fn flathub_ids(t: &mut dyn Transport) -> Result<Vec<String>, Error> {
    let data = t.get(FLATHUB_IDS, 1 << 20)?;
    let text = core::str::from_utf8(&data).map_err(|_| Error::Parse)?;
    let v = json::parse(text).ok_or(Error::Parse)?;
    let arr = v.as_arr().ok_or(Error::Parse)?;
    Ok(arr.iter().filter_map(|v| v.as_str().map(String::from)).collect())
}

/// Search the Flathub id list and fetch details for the first matches.
pub fn flathub_search(t: &mut dyn Transport, query: &str, limit: usize) -> Result<Vec<RemoteApp>, Error> {
    let q = query.to_ascii_lowercase();
    let ids = flathub_ids(t)?;
    let matches: Vec<String> = ids.into_iter().filter(|id| id.to_ascii_lowercase().contains(&q)).take(limit).collect();
    if matches.is_empty() {
        return Ok(Vec::new());
    }
    if matches.len() == 1 {
        return Ok(alloc::vec![flathub_app(t, &matches[0])?]);
    }
    let mut out = Vec::new();
    // The list view only needs names; fetch details lazily for the first few so the grid is useful.
    for id in matches {
        let mut app = RemoteApp::new(Origin::Flathub, &id);
        app.name = pretty_id(&id);
        out.push(app);
    }
    for app in out.iter_mut().take(12) {
        if let Ok(detail) = flathub_app(t, &app.id) {
            *app = detail;
        }
    }
    Ok(out)
}

/// Fetch one Flathub app's metadata.
pub fn flathub_app(t: &mut dyn Transport, id: &str) -> Result<RemoteApp, Error> {
    let url = format!("{FLATHUB_APP}{}", encode(id));
    let data = t.get(&url, 2 << 20)?;
    let text = core::str::from_utf8(&data).map_err(|_| Error::Parse)?;
    parse_flathub(text, id).ok_or(Error::Parse)
}

/// Parse one Flathub app document.
pub fn parse_flathub(text: &str, id: &str) -> Option<RemoteApp> {
    let v = json::parse(text)?;
    let mut app = RemoteApp::new(Origin::Flathub, id);
    app.name = v.get("name").and_then(Value::as_str).filter(|s| !s.is_empty()).unwrap_or(id).to_string();
    app.summary = v.get("summary").and_then(Value::as_str).unwrap_or("").to_string();
    app.description = v.get("description").and_then(Value::as_str).unwrap_or("").to_string();
    app.publisher = v.get("developer_name").and_then(Value::as_str).unwrap_or("").to_string();
    app.category = v
        .get("categories")
        .and_then(Value::as_arr)
        .and_then(|a| a.first())
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    app.version = v
        .get("releases")
        .and_then(Value::as_arr)
        .and_then(|a| a.first())
        .and_then(|r| r.get("version"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    Some(app)
}

/// A human-ish name from a reverse-DNS id (`org.mozilla.firefox` → `Firefox`).
fn pretty_id(id: &str) -> String {
    id.rsplit('.').next().unwrap_or(id).to_string()
}

/// Download and parse Winget's source index. This is a 23 MiB MSIX containing a 47 MiB SQLite DB.
pub fn winget_index(t: &mut dyn Transport) -> Result<WingetIndex, Error> {
    let msix = t.get(WINGET_MSIX, 32 << 20)?;
    let zip = loos_msix::zip::Archive::open(&msix).map_err(|_| Error::Archive)?;
    let db = zip.read("Public/index.db").map_err(|_| Error::Archive)?;
    WingetIndex::parse(&db).ok_or(Error::Parse)
}

/// One installer from a Winget manifest.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WingetInstaller {
    /// Architecture (`x64`, `x86`, `arm64`, `neutral`).
    pub arch: String,
    /// Installer type (`msi`, `exe`, `msix`, `zip`, ...).
    pub kind: String,
    /// Download URL.
    pub url: String,
    /// Lower-case hex SHA-256.
    pub sha256: String,
    /// Silent switches, when the manifest gives them.
    pub silent: Option<String>,
}

/// Fetch `<id>.installer.yaml` for an index entry.
pub fn winget_installers(t: &mut dyn Transport, app: &WingetIndexApp) -> Result<Vec<WingetInstaller>, Error> {
    if app.path.is_empty() {
        return Err(Error::NotFound);
    }
    let url = format!("{WINGET_RAW}{}/{}.installer.yaml", app.path, app.id);
    let data = t.get(&url, 2 << 20)?;
    let text = core::str::from_utf8(&data).map_err(|_| Error::Parse)?;
    Ok(parse_winget_installers(text))
}

/// Parse the `Installers` list from an installer manifest.
pub fn parse_winget_installers(text: &str) -> Vec<WingetInstaller> {
    let Some(v) = loos_winget::yaml::parse(text).ok() else { return Vec::new() };
    let Some(items) = v.get("Installers").and_then(loos_winget::yaml::Value::as_seq) else { return Vec::new() };
    let mut out = Vec::new();
    for it in items {
        let Some(url) = it.get("InstallerUrl").and_then(loos_winget::yaml::Value::as_str) else { continue };
        let Some(sha) = it.get("InstallerSha256").and_then(loos_winget::yaml::Value::as_str) else { continue };
        if sha.len() != 64 || !sha.bytes().all(|b| b.is_ascii_hexdigit()) {
            continue;
        }
        out.push(WingetInstaller {
            arch: it.get("Architecture").and_then(loos_winget::yaml::Value::as_str).unwrap_or("neutral").to_string(),
            kind: it.get("InstallerType").and_then(loos_winget::yaml::Value::as_str).unwrap_or("exe").to_string(),
            url: url.to_string(),
            sha256: sha.to_ascii_lowercase(),
            silent: it
                .get("InstallerSwitches")
                .and_then(|s| s.get("Silent"))
                .and_then(loos_winget::yaml::Value::as_str)
                .filter(|s| !s.is_empty())
                .map(String::from),
        });
    }
    out
}

/// Pick the best installer for this x86-64 machine.
pub fn choose_winget_installer<'a>(list: &'a [WingetInstaller]) -> Option<&'a WingetInstaller> {
    for want in ["x64", "neutral", "x86"] {
        if let Some(i) = list.iter().find(|i| i.arch.eq_ignore_ascii_case(want)) {
            return Some(i);
        }
    }
    list.first()
}

/// Search a parsed Winget index.
pub fn winget_search(index: &WingetIndex, query: &str, limit: usize) -> Vec<RemoteApp> {
    index
        .search(query, limit)
        .into_iter()
        .map(|a| {
            let mut app = RemoteApp::new(Origin::Winget, &a.id);
            app.name = if a.name.is_empty() { a.id.clone() } else { a.name.clone() };
            app.version = a.version.clone();
            app.publisher = a.id.split('.').next().unwrap_or("").to_string();
            app
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snap_response_parses() {
        let text = r#"{"results":[{"name":"firefox","revision":{"version":"161.0.1-1"},"snap":{"title":"Firefox","summary":"Web browser","publisher":{"display-name":"Mozilla"},"categories":[{"name":"productivity"}]}}]}"#;
        let v = parse_snap(text, 10);
        assert_eq!(v.len(), 1);
        assert_eq!(v[0].origin, Origin::Snap);
        assert_eq!(v[0].name, "Firefox");
        assert_eq!(v[0].publisher, "Mozilla");
        assert_eq!(v[0].version, "161.0.1-1");
    }

    #[test]
    fn flathub_response_parses() {
        let text = r#"{"id":"org.mozilla.firefox","name":"Firefox","summary":"Fast browser","developer_name":"Mozilla","categories":["Network"],"releases":[{"version":"128.0"}]}"#;
        let v = parse_flathub(text, "org.mozilla.firefox").unwrap();
        assert_eq!(v.origin, Origin::Flathub);
        assert_eq!(v.name, "Firefox");
        assert_eq!(v.publisher, "Mozilla");
        assert_eq!(v.version, "128.0");
    }

    #[test]
    fn winget_manifest_picks_the_x64_installer() {
        let yaml = "PackageIdentifier: Mozilla.Firefox\nInstallers:\n- Architecture: x86\n  InstallerType: exe\n  InstallerUrl: https://example/x86.exe\n  InstallerSha256: AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA\n- Architecture: x64\n  InstallerType: msi\n  InstallerUrl: https://example/x64.msi\n  InstallerSha256: BBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBB\n  InstallerSwitches:\n    Silent: /qn\n";
        let list = parse_winget_installers(yaml);
        assert_eq!(list.len(), 2);
        let pick = choose_winget_installer(&list).unwrap();
        assert_eq!(pick.arch, "x64");
        assert_eq!(pick.kind, "msi");
        assert_eq!(pick.silent.as_deref(), Some("/qn"));
    }

    #[test]
    fn query_is_url_encoded() {
        assert_eq!(encode("web browser"), "web%20browser");
        assert_eq!(encode("a+b&c"), "a%2Bb%26c");
    }
}
