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
    /// Chocolatey's community repository.
    Chocolatey,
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
            Origin::Chocolatey => "chocolatey",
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
            Origin::Chocolatey => "Chocolatey",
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
    pub(crate) fn new(origin: Origin, id: &str) -> Self {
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
const SNAP_CATEGORY: &str = "https://api.snapcraft.io/v2/snaps/find?category=";
/// The Snap Store has no list of everything. These are its categories, which are.
const SNAP_CATEGORIES: [&str; 20] = [
    "featured", "productivity", "games", "development", "utilities", "social", "music-and-audio", "photo-and-video", "art-and-design", "entertainment",
    "security", "education", "books-and-reference", "news-and-weather", "personalisation", "finance", "health-and-fitness", "science", "server-and-cloud", "devices-and-iot",
];
const FLATHUB_LIST: &str = "https://flathub.org/api/v2/collection/";
const SNAP_FIELDS: &str = "&fields=title,summary,publisher,version,media,categories,description";
const SNAP_HEADERS: [(&str, &str); 2] = [("Snap-Device-Series", "16"), ("Accept", "application/json")];
const FLATHUB_IDS: &str = "https://flathub.org/api/v2/appstream";
const FLATHUB_SEARCH: &str = "https://flathub.org/api/v2/search?locale=en";
const FLATHUB_APP: &str = "https://flathub.org/api/v2/appstream/";
const WINGET_MSIX: &str = "https://cdn.winget.microsoft.com/cache/source.msix";
const WINGET_RAW: &str = "https://raw.githubusercontent.com/microsoft/winget-pkgs/master/";

/// Percent-encode a query for a URL.
pub(crate) fn encode(q: &str) -> String {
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
    parse_snap(text, limit)
}

/// A page of what there is without a search: one category of the Snap Store after the other, its featured apps first. With
/// `category` (one of [`CATEGORIES`]) those that belong to it. `None`: that was all.
pub fn snap_browse(t: &mut dyn Transport, category: Option<&str>, page: usize) -> Result<Option<Vec<RemoteApp>>, Error> {
    let list: &[&str] = match category {
        None => &SNAP_CATEGORIES,
        Some("internet") => &["social", "news-and-weather"],
        Some("productivity") => &["productivity", "finance", "books-and-reference"],
        Some("development") => &["development"],
        Some("media") => &["music-and-audio", "entertainment"],
        Some("graphics") => &["photo-and-video", "art-and-design"],
        Some("games") => &["games"],
        Some("utilities") => &["utilities", "personalisation"],
        Some("system") => &["security", "server-and-cloud", "devices-and-iot"],
        Some(_) => &[],
    };
    let Some(c) = list.get(page) else { return Ok(None) };
    let data = t.get_headers(&format!("{SNAP_CATEGORY}{c}{SNAP_FIELDS}"), 8 << 20, &SNAP_HEADERS)?;
    parse_snap(core::str::from_utf8(&data).map_err(|_| Error::Parse)?, usize::MAX).map(Some)
}

/// A page of Flathub's apps, the most installed first: all of them, or those of `category`.
pub fn flathub_browse(t: &mut dyn Transport, category: Option<&str>, page: usize, size: usize) -> Result<Vec<RemoteApp>, Error> {
    let list = match category {
        None => "popular",
        Some("internet") => "category/Network",
        Some("productivity") => "category/Office",
        Some("development") => "category/Development",
        Some("media") => "category/AudioVideo",
        Some("graphics") => "category/Graphics",
        Some("games") => "category/Game",
        Some("utilities") => "category/Utility",
        Some(_) => "category/System",
    };
    let data = t.get(&format!("{FLATHUB_LIST}{list}?page={}&per_page={size}", page + 1), 8 << 20)?;
    flathub_hits(&data, size)
}

/// The kinds of apps the Store sorts by; each source has its own words for them.
pub const CATEGORIES: [&str; 8] = ["internet", "productivity", "development", "media", "graphics", "games", "utilities", "system"];

/// The word to look for where a source has no categories.
pub fn category_word(category: &str) -> &str {
    match category {
        "internet" => "browser",
        "productivity" => "office",
        "utilities" => "utility",
        c => c,
    }
}

/// The apps of a Flathub search or collection.
fn flathub_hits(data: &[u8], limit: usize) -> Result<Vec<RemoteApp>, Error> {
    let text = core::str::from_utf8(data).map_err(|_| Error::Parse)?;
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
            app.description = plain(&field("description"));
            app.publisher = field("developer_name");
            Some(app)
        })
        .take(limit)
        .collect())
}

/// Parse a Snap Store `find` response.
pub fn parse_snap(text: &str, limit: usize) -> Result<Vec<RemoteApp>, Error> {
    let Some(v) = json::parse(text) else { return Err(Error::Parse) };
    let Some(results) = v.get("results").and_then(Value::as_arr) else { return Err(Error::Parse) };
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
    Ok(out)
}

/// Text without the markup Flathub's descriptions have.
fn plain(html: &str) -> String {
    let mut out = String::new();
    // Line ends in it are only for whoever reads the source.
    let add = |out: &mut String, text: &str| {
        for word in text.split_inclusive(char::is_whitespace) {
            let w = word.trim_end();
            if !w.is_empty() {
                out.push_str(w);
            }
            if w.len() < word.len() && !out.is_empty() && !out.ends_with([' ', '\n']) {
                out.push(' ');
            }
        }
    };
    let mut rest = html;
    while let Some((text, tag)) = rest.split_once('<') {
        add(&mut out, text);
        let Some((name, after)) = tag.split_once('>') else {
            rest = "";
            break;
        };
        rest = after;
        if matches!(name.trim_matches('/').split(' ').next(), Some("p" | "ul" | "ol" | "li" | "br")) {
            out.truncate(out.trim_end().len());
            if !out.is_empty() {
                out.push('\n');
            }
            if name.starts_with("li") {
                out.push_str("- ");
            }
        }
    }
    add(&mut out, rest);
    for (from, to) in [("&lt;", "<"), ("&gt;", ">"), ("&quot;", "\""), ("&#39;", "'"), ("&amp;", "&")] {
        out = out.replace(from, to);
    }
    out.trim().into()
}

/// The Flathub AppStream id list (all published apps).
pub fn flathub_ids(t: &mut dyn Transport) -> Result<Vec<String>, Error> {
    let data = t.get(FLATHUB_IDS, 1 << 20)?;
    let text = core::str::from_utf8(&data).map_err(|_| Error::Parse)?;
    let v = json::parse(text).ok_or(Error::Parse)?;
    let arr = v.as_arr().ok_or(Error::Parse)?;
    Ok(arr.iter().filter_map(|v| v.as_str().map(String::from)).collect())
}

/// Searches Flathub: names, descriptions and keywords. Where that is not to be had, the identifiers.
pub fn flathub_search(t: &mut dyn Transport, query: &str, limit: usize) -> Result<Vec<RemoteApp>, Error> {
    let q: String = query.chars().filter(|c| !matches!(c, '"' | '\\') && !c.is_control()).collect();
    match t.post_json(FLATHUB_SEARCH, 8 << 20, &format!("{{\"query\":\"{q}\",\"hits_per_page\":{limit}}}")) {
        Ok(data) => flathub_hits(&data, limit),
        Err(_) => flathub_search_ids(t, query, limit),
    }
}

/// Search the Flathub id list and fetch details for the first matches.
fn flathub_search_ids(t: &mut dyn Transport, query: &str, limit: usize) -> Result<Vec<RemoteApp>, Error> {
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
    app.description = plain(v.get("description").and_then(Value::as_str).unwrap_or(""));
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

/// The switches the usual makers of installers have in common.
fn own_silent(kind: &str) -> Option<&'static str> {
    Some(match kind.to_ascii_lowercase().as_str() {
        "inno" => "/VERYSILENT /SUPPRESSMSGBOXES /NORESTART /SP-",
        "nullsoft" => "/S",
        "msi" | "wix" => "/qn /norestart",
        "burn" => "/quiet /norestart",
        _ => return None,
    })
}

impl Installer {
    /// What Wine is to run to install `file` (a path from the root of the file system). Without switches for it the
    /// installer asks its questions.
    pub fn command(&self, file: &str) -> Vec<String> {
        let silent = self.silent.as_deref().or(own_silent(&self.kind)).unwrap_or("");
        let mut out = if file.to_ascii_lowercase().ends_with(".msi") {
            alloc::vec!["msiexec".into(), "/i".into(), format!("Z:{}", file.replace('/', "\\"))]
        } else {
            alloc::vec![file.to_string()]
        };
        out.extend(split_command(silent));
        out
    }
}

/// A command line, taken apart as a Windows program does: a quoted part is one argument.
pub fn split_command(line: &str) -> Vec<String> {
    let (mut out, mut arg, mut quoted, mut any) = (Vec::new(), String::new(), false, false);
    for c in line.chars() {
        match c {
            '"' => (quoted, any) = (!quoted, true),
            ' ' | '\t' | '\n' if !quoted => {
                if any {
                    out.push(core::mem::take(&mut arg));
                }
                any = false;
            }
            c => {
                arg.push(c);
                any = true;
            }
        }
    }
    if any {
        out.push(arg);
    }
    out
}

/// How to remove the Windows app whose entry in the registry is `id`, without questions if there is a way. `registry` is
/// Wine's file of it.
pub fn uninstall_command(registry: &str, id: &str) -> Option<Vec<String>> {
    let end = format!("\\\\uninstall\\\\{}]", id.replace('\\', "\\\\").to_ascii_lowercase());
    let mut lines = registry.lines();
    lines.find(|l| l.starts_with('[') && l.rsplit_once(' ').map_or(*l, |(k, _)| k).to_ascii_lowercase().ends_with(&end))?;
    let (mut quiet, mut plain) = (None, None);
    for l in lines.take_while(|l| !l.starts_with('[')) {
        let Some((name, value)) = l.split_once('=') else { continue };
        let value = value.split_once('"').and_then(|(_, v)| v.strip_suffix('"')).map(|v| v.replace("\\\"", "\"").replace("\\\\", "\\"));
        match name.to_ascii_lowercase().as_str() {
            "\"quietuninstallstring\"" => quiet = value,
            "\"uninstallstring\"" => plain = value,
            _ => {}
        }
    }
    if id.starts_with('{') && plain.as_deref().is_none_or(|p| p.to_ascii_lowercase().contains("msiexec")) {
        return Some(["msiexec", "/x", id, "/qn", "/norestart"].map(String::from).to_vec());
    }
    let whole = quiet.is_some();
    let line = quiet.or(plain).filter(|l| !l.is_empty())?;
    // (A path with spaces and without quotes is common, too.)
    let at = line.to_ascii_lowercase().find(".exe").map_or(line.len(), |n| n + 4);
    let mut out = if line.starts_with('"') { split_command(&line) } else { core::iter::once(line[..at].to_string()).chain(split_command(&line[at..])).collect() };
    if !whole {
        // Inno Setup calls its uninstaller unins000.exe; most of the others are made with NSIS.
        let file = out[0].rsplit('\\').next().unwrap_or("").to_ascii_lowercase();
        let kind = if file.starts_with("unins0") { "inno" } else { "nullsoft" };
        out.extend(split_command(own_silent(kind).unwrap_or("")));
    }
    Some(out)
}

/// The checksum of a download, in lower-case hex.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Checksum {
    /// SHA-256.
    Sha256(String),
    /// SHA-512.
    Sha512(String),
    /// It came in a package that was checked.
    Checked,
}
impl Checksum {
    /// Whether `data` is what it should be.
    pub fn verify(&self, data: &[u8]) -> bool {
        match self {
            Checksum::Sha256(h) => loos_pkgstate::sha256::verify(data, h),
            Checksum::Sha512(h) => h.len() == 128 && loos_security::sha512::sha512(data).iter().zip(h.as_bytes().chunks(2)).all(|(b, h)| core::str::from_utf8(h).ok().and_then(|h| u8::from_str_radix(h, 16).ok()) == Some(*b)),
            Checksum::Checked => true,
        }
    }
}

/// One installer from a Winget manifest.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Installer {
    /// Architecture (`x64`, `x86`, `arm64`, `neutral`).
    pub arch: String,
    /// Installer type (`msi`, `exe`, `msix`, `zip`, `portable`, ...).
    pub kind: String,
    /// The program inside an archive, as the manifest names it.
    pub program: Option<String>,
    /// It has to run once, and the app is there afterwards. Otherwise what is downloaded is the app.
    pub installs: bool,
    /// Download URL.
    pub url: String,
    /// What the file has to be.
    pub sum: Checksum,
    /// Silent switches, when the manifest gives them.
    pub silent: Option<String>,
}

/// Fetch `<id>.installer.yaml` for an index entry.
pub fn winget_installers(t: &mut dyn Transport, app: &WingetIndexApp) -> Result<Vec<Installer>, Error> {
    if app.path.is_empty() {
        return Err(Error::NotFound);
    }
    let url = format!("{WINGET_RAW}{}/{}.installer.yaml", app.path, app.id);
    let data = t.get(&url, 2 << 20)?;
    let text = core::str::from_utf8(&data).map_err(|_| Error::Parse)?;
    Ok(parse_winget_installers(text))
}

/// Parse the `Installers` list from an installer manifest.
pub fn parse_winget_installers(text: &str) -> Vec<Installer> {
    let Some(v) = loos_winget::yaml::parse(text).ok() else { return Vec::new() };
    let Some(items) = v.get("Installers").and_then(loos_winget::yaml::Value::as_seq) else { return Vec::new() };
    let mut out = Vec::new();
    // What holds for all installers is said once, at the top.
    type V = loos_winget::yaml::Value;
    for it in items {
        let either = |k: &str| it.get(k).or_else(|| v.get(k));
        let program = |v: &V| Some(v.as_seq()?.first()?.get("RelativeFilePath")?.as_str()?.replace('\\', "/"));
        let Some(url) = it.get("InstallerUrl").and_then(loos_winget::yaml::Value::as_str) else { continue };
        let Some(sha) = either("InstallerSha256").and_then(loos_winget::yaml::Value::as_str) else { continue };
        if sha.len() != 64 || !sha.bytes().all(|b| b.is_ascii_hexdigit()) {
            continue;
        }
        let kind = either("InstallerType").and_then(V::as_str).unwrap_or("exe").to_ascii_lowercase();
        let nested = either("NestedInstallerType").and_then(V::as_str).unwrap_or("portable");
        out.push(Installer {
            installs: match kind.as_str() {
                "zip" => !nested.eq_ignore_ascii_case("portable"),
                "portable" | "msix" | "appx" => false,
                _ => true,
            },
            arch: either("Architecture").and_then(loos_winget::yaml::Value::as_str).unwrap_or("neutral").to_string(),
            kind,
            program: either("NestedInstallerFiles").and_then(program),
            url: url.to_string(),
            sum: Checksum::Sha256(sha.to_ascii_lowercase()),
            silent: {
                let switch = |k: &str| either("InstallerSwitches").and_then(|s| s.get(k)).and_then(V::as_str).filter(|s| !s.is_empty());
                match (switch("Silent").or(switch("SilentWithProgress")), switch("Custom")) {
                    (None, None) => None,
                    (s, c) => Some([s.or(own_silent(either("InstallerType").and_then(V::as_str).unwrap_or(""))).unwrap_or(""), c.unwrap_or("")].join(" ").trim().into()),
                }
            },
        });
    }
    out
}

/// Pick the best installer for this x86-64 machine: of those for it, one that needs no installing, then a real installer,
/// and a package for Windows' own app store last.
pub fn choose_winget_installer(list: &[Installer]) -> Option<&Installer> {
    let arch = |i: &Installer| ["x64", "neutral", "x86"].iter().position(|a| i.arch.eq_ignore_ascii_case(a));
    let kind = |i: &Installer| match i.kind.as_str() {
        _ if !i.installs && !matches!(i.kind.as_str(), "msix" | "appx") => 0,
        "msix" | "appx" => 2,
        _ => 1,
    };
    list.iter().filter_map(|i| Some((arch(i)?, kind(i), i))).min_by_key(|c| (c.0, c.1)).map(|c| c.2)
}

/// A page of the Winget index: what matches `query`, best first, or without one everything by name.
pub fn winget_search(index: &WingetIndex, query: &str, page: usize, size: usize) -> Vec<RemoteApp> {
    index
        .search(query, page * size, size)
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
        let v = parse_snap(text, 10).unwrap();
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
    fn winget_manifest_defaults_at_the_top_hold_for_every_installer() {
        let sha = "C".repeat(64);
        let yaml = alloc::format!("PackageIdentifier: A.B\nInstallerType: zip\nNestedInstallerType: portable\nNestedInstallerFiles:\n- RelativeFilePath: b-1.2\\b.exe\nInstallers:\n- Architecture: arm64\n  InstallerUrl: https://e/arm.zip\n  InstallerSha256: {sha}\n- Architecture: x64\n  InstallerType: nullsoft\n  InstallerUrl: https://e/setup.exe\n  InstallerSha256: {sha}\n- Architecture: x64\n  InstallerUrl: https://e/b.zip\n  InstallerSha256: {sha}\n");
        let list = parse_winget_installers(&yaml);
        assert_eq!(list.iter().map(|i| (i.kind.as_str(), i.installs)).collect::<Vec<_>>(), [("zip", false), ("nullsoft", true), ("zip", false)]);
        let pick = choose_winget_installer(&list).unwrap();
        assert_eq!((pick.url.as_str(), pick.program.as_deref()), ("https://e/b.zip", Some("b-1.2/b.exe")), "what needs no installing comes first");
        assert!(choose_winget_installer(&list[..1]).is_none(), "nothing for this machine");
    }

    #[test]
    fn installers_get_their_switches() {
        let i = |kind: &str, silent: Option<&str>| Installer { arch: "x64".into(), kind: kind.into(), program: None, installs: true, url: String::new(), sum: Checksum::Checked, silent: silent.map(String::from) };
        assert_eq!(i("nullsoft", None).command("/w/a b.exe"), ["/w/a b.exe", "/S"]);
        assert_eq!(i("exe", None).command("/w/a.exe"), ["/w/a.exe"], "nobody knows: it asks");
        assert_eq!(i("msi", Some("/quiet /l*v \"C:\\a b.log\" X=\"\"")).command("/w/a.msi"), ["msiexec", "/i", "Z:\\w\\a.msi", "/quiet", "/l*v", "C:\\a b.log", "X="]);
    }

    #[test]
    fn the_registry_says_how_to_remove_an_app() {
        let reg = r#"WINE REGISTRY Version 2

[Software\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\7-Zip] 1798235557
#time=1dd94ba41844c38
"DisplayName"="7-Zip 26.06"
"QuietUninstallString"="\"C:\\Program Files\\7-Zip\\Uninstall.exe\" /S"
"UninstallString"="\"C:\\Program Files\\7-Zip\\Uninstall.exe\""

[Software\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\Old App] 1
"UninstallString"="C:\\Program Files\\Old App\\unins000.exe"

[Software\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\{AB-1}] 1
"UninstallString"=str(2):"MsiExec.exe /X{AB-1}"
"#;
        let of = |id| uninstall_command(reg, id).unwrap_or_default();
        assert_eq!(of("7-Zip"), ["C:\\Program Files\\7-Zip\\Uninstall.exe", "/S"]);
        assert_eq!(of("old app")[..2], ["C:\\Program Files\\Old App\\unins000.exe", "/VERYSILENT"]);
        assert_eq!(of("{AB-1}"), ["msiexec", "/x", "{AB-1}", "/qn", "/norestart"]);
        assert!(uninstall_command(reg, "Zip").is_none());
    }

    #[test]
    fn descriptions_lose_their_markup() {
        assert_eq!(plain("<p>One &amp; two</p>\n<ul><li>a</li><li>b</li></ul>"), "One & two\n- a\n- b");
        assert_eq!((plain("no tags"), plain("cut <b")), ("no tags".into(), "cut".into()));
    }

    #[test]
    fn query_is_url_encoded() {
        assert_eq!(encode("web browser"), "web%20browser");
        assert_eq!(encode("a+b&c"), "a%2Bb%26c");
    }
}
