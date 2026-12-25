//! apt source configuration and mirror URL construction.

use crate::Error;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

/// One apt repository line / deb822 stanza expansion.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Source {
    /// Base URI, without a trailing slash.
    pub uri: String,
    /// Suite/codename (`noble`, `bookworm`, or `./` for a flat repository).
    pub suite: String,
    /// Components (`main`, `universe`, ...). Empty for a flat repository.
    pub components: Vec<String>,
    /// Native architecture chosen from `[arch=...]`.
    pub arch: String,
    /// `Enabled: no` / a disabled line leaves the source in the list for the UI.
    pub enabled: bool,
    /// `[trusted=yes]` was requested. Kept so the front-end can explain why it is refused.
    pub trusted: bool,
}

/// The Wine project's own packages. Ubuntu's Wine has no part for 32-bit programs, which most installers are.
const WINEHQ: &str = "https://dl.winehq.org/wine-builds/ubuntu";

impl Source {
    /// The Wine project's packages for `series`; `arch` `i386` has the part for 32-bit Windows programs.
    pub fn winehq(series: &str, arch: &str) -> Self {
        Self { uri: WINEHQ.into(), suite: series.into(), components: alloc::vec!["main".into()], arch: arch.into(), enabled: true, trusted: false }
    }

    /// Whether `package` is taken from this source: whoever signs Wine's packages has no say about any other, and Ubuntu's
    /// empty package `wine-stable` is another thing.
    pub fn may_have(&self, package: &str) -> bool {
        let wine = package.starts_with("wine-stable") || package.starts_with("wine-devel") || package.starts_with("wine-staging");
        if self.uri == WINEHQ { wine && package.ends_with("-i386") == (self.arch == "i386") } else { !wine }
    }

    /// Whose signature a Release of this source needs.
    pub fn keyring(&self) -> crate::openpgp::Keyring {
        use crate::openpgp::Keyring;
        if self.uri == WINEHQ { Keyring::winehq() } else { Keyring::ubuntu_archive() }
    }

    /// Whether the others are of use without this one.
    pub fn optional(&self) -> bool {
        self.uri == WINEHQ
    }

    /// An Ubuntu archive source for `series`.
    pub fn ubuntu(series: &str) -> Self {
        Self {
            uri: "https://archive.ubuntu.com/ubuntu".into(),
            suite: series.into(),
            components: ["main", "restricted", "universe", "multiverse"].iter().map(|s| s.to_string()).collect(),
            arch: "amd64".into(),
            enabled: true,
            trusted: false,
        }
    }

    /// Ubuntu `main`, `restricted` and `multiverse` only. This is the default because the
    /// current transport caps a response at 4 MiB and `universe/Packages.gz` is ~19 MiB.
    pub fn ubuntu_main(series: &str) -> Self {
        let mut s = Self::ubuntu(series);
        s.components.retain(|c| c != "universe");
        s
    }

    /// True under the package privacy policy: HTTPS, or HTTP only for a local/private host.
    pub fn acceptable(&self) -> Result<(), Error> {
        if self.uri.starts_with("https://") {
            return Ok(());
        }
        if let Some(rest) = self.uri.strip_prefix("http://") {
            let host = rest.split(['/', ':']).next().unwrap_or("");
            if host == "localhost" || host.starts_with("127.") || host.starts_with("10.") || host.starts_with("192.168.") || host.starts_with("[::1]") {
                return Ok(());
            }
            if let Some(o) = host.strip_prefix("172.").and_then(|s| s.split('.').next()).and_then(|s| s.parse::<u8>().ok()) {
                if (16..=31).contains(&o) {
                    return Ok(());
                }
            }
            return Err(Error::SourceRejected("plain HTTP is only allowed for a local/private mirror"));
        }
        Err(Error::SourceRejected("only https:// (or a private HTTP mirror) is supported"))
    }

    /// Percent-encode only the characters that could change the path meaning. Mirror paths and
    /// package filenames are ASCII in practice; `..`, a leading `/` and a URL scheme are refused.
    fn safe_path(p: &str) -> Result<&str, Error> {
        if p.is_empty() || p.starts_with('/') || p.contains("..") || p.contains("://") || p.contains('\\') || p.chars().any(|c| c.is_control() || c == ' ') {
            return Err(Error::BadUrl);
        }
        Ok(p)
    }

    /// `<uri>/dists/<suite>/Release`.
    pub fn release_url(&self) -> Result<String, Error> {
        if self.suite.ends_with('/') || self.suite.is_empty() {
            return Err(Error::BadUrl);
        }
        Ok(alloc::format!("{}/dists/{}/Release", self.uri, self.suite))
    }

    /// `<uri>/dists/<suite>/InRelease` (OpenPGP clearsigned Release).
    pub fn inrelease_url(&self) -> Result<String, Error> {
        if self.suite.ends_with('/') || self.suite.is_empty() {
            return Err(Error::BadUrl);
        }
        Ok(alloc::format!("{}/dists/{}/InRelease", self.uri, self.suite))
    }

    /// `<uri>/dists/<suite>/<component>/binary-<arch>/Packages<ext>`.
    pub fn index_url(&self, component: &str, ext: &str) -> Result<String, Error> {
        if self.suite.ends_with('/') || component.is_empty() {
            return Err(Error::BadUrl);
        }
        let comp = Self::safe_path(component)?;
        let ext = match ext {
            "Packages" | "Packages.gz" | "Packages.xz" => ext,
            _ => return Err(Error::BadUrl),
        };
        Ok(alloc::format!("{}/dists/{}/{}/binary-{}/{}", self.uri, self.suite, comp, self.arch, ext))
    }

    /// `<uri>/<filename from the Packages index>`.
    pub fn pool_url(&self, filename: &str) -> Result<String, Error> {
        Ok(alloc::format!("{}/{}", self.uri, Self::safe_path(filename)?))
    }
}

fn split_tokens(line: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let b = line.as_bytes();
    let mut i = 0;
    while i < b.len() {
        while i < b.len() && (b[i] == b' ' || b[i] == b'\t' || b[i] == b'\r') {
            i += 1;
        }
        if i >= b.len() {
            break;
        }
        let start = i;
        if b[i] == b'[' {
            while i < b.len() && b[i] != b']' {
                i += 1;
            }
            if i < b.len() {
                i += 1;
            }
        } else {
            while i < b.len() && b[i] != b' ' && b[i] != b'\t' && b[i] != b'\r' {
                i += 1;
            }
        }
        out.push(&line[start..i]);
    }
    out
}

fn parse_options(opts: &str) -> (String, bool) {
    let mut arch = "amd64".to_string();
    let mut trusted = false;
    for kv in opts.trim_matches(['[', ']']).split_whitespace() {
        if let Some(v) = kv.strip_prefix("arch=") {
            if let Some(first) = v.split(',').next() {
                if !first.is_empty() {
                    arch = first.to_string();
                }
            }
        } else if kv == "trusted=yes" || kv == "trusted=true" {
            trusted = true;
        }
    }
    (arch, trusted)
}

/// Parses `sources.list` (one-line) and deb822 `.sources` text into sources.
pub fn parse_sources(text: &str) -> Vec<Source> {
    let mut out = Vec::new();
    // deb822 first: a stanza starts with "Types:" and has no `deb ` prefix.
    let trimmed = text.trim_start();
    if trimmed.starts_with("Types:") || trimmed.contains("\nTypes:") {
        if let Ok(stanzas) = loos_dpkg::control::parse(text) {
            for st in stanzas {
                let (Some(types), Some(uris), Some(suites)) = (st.get("Types"), st.get("URIs"), st.get("Suites")) else { continue };
                if !types.split_whitespace().any(|t| t == "deb") {
                    continue;
                }
                let comps: Vec<String> = st.get("Components").map(|v| v.split_whitespace().map(|s| s.to_string()).collect()).unwrap_or_default();
                let arch = st
                    .get("Architectures")
                    .and_then(|v| v.split_whitespace().find(|a| *a == "amd64" || *a == "any"))
                    .unwrap_or("amd64")
                    .to_string();
                let enabled = st.get("Enabled").is_none_or(|v| !v.eq_ignore_ascii_case("no"));
                let trusted = st.get("Trusted").is_some_and(|v| v.eq_ignore_ascii_case("yes"));
                for uri in uris.split_whitespace() {
                    for suite in suites.split_whitespace() {
                        out.push(Source { uri: uri.trim_end_matches('/').to_string(), suite: suite.to_string(), components: comps.clone(), arch: arch.clone(), enabled, trusted });
                    }
                }
            }
            return out;
        }
    }
    for raw in text.lines() {
        let line = raw.split('#').next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        let tok = split_tokens(line);
        if tok.len() < 3 || (tok[0] != "deb" && tok[0] != "deb-src") {
            continue;
        }
        if tok[0] == "deb-src" {
            continue;
        }
        let mut i = 1;
        let (mut arch, mut trusted) = ("amd64".to_string(), false);
        if tok[i].starts_with('[') {
            let (a, t) = parse_options(tok[i]);
            arch = a;
            trusted = t;
            i += 1;
        }
        if i + 1 >= tok.len() {
            continue;
        }
        let uri = tok[i].trim_end_matches('/').to_string();
        i += 1;
        let suite = tok[i].to_string();
        i += 1;
        let components: Vec<String> = tok[i..].iter().map(|s| s.to_string()).collect();
        if components.is_empty() && !suite.ends_with('/') {
            continue;
        }
        out.push(Source { uri, suite, components, arch, enabled: true, trusted });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_one_line_sources() {
        let s = parse_sources("# comment\ndeb https://archive.ubuntu.com/ubuntu noble main restricted # root\n");
        assert_eq!(s.len(), 1);
        assert_eq!(s[0].suite, "noble");
        assert_eq!(s[0].components, ["main", "restricted"]);
        assert_eq!(s[0].arch, "amd64");
        assert_eq!(s[0].index_url("main", "Packages.gz").unwrap(), "https://archive.ubuntu.com/ubuntu/dists/noble/main/binary-amd64/Packages.gz");
        assert_eq!(s[0].release_url().unwrap(), "https://archive.ubuntu.com/ubuntu/dists/noble/Release");
    }

    #[test]
    fn parses_deb822_and_options() {
        let s = parse_sources("Types: deb\nURIs: https://mirror.example/ubuntu\nSuites: noble noble-updates\nComponents: main\nArchitectures: amd64\n");
        assert_eq!(s.len(), 2, "one source per suite");
        assert_eq!(s[1].suite, "noble-updates");
        let t = parse_sources("deb [arch=amd64 signed-by=/k.gpg] https://h/ubuntu jammy main universe\n");
        assert_eq!(t[0].components, ["main", "universe"]);
        assert_eq!(t[0].arch, "amd64");
    }

    #[test]
    fn refuses_paths_that_escape_the_mirror() {
        let s = Source::ubuntu_main("noble");
        assert!(s.pool_url("../etc/passwd").is_err());
        assert!(s.pool_url("/etc/passwd").is_err());
        assert!(s.pool_url("pool/main/h/hello/hello_2.10_amd64.deb").is_ok());
    }

    #[test]
    fn policy_accepts_https_and_private_http() {
        assert!(Source::ubuntu_main("noble").acceptable().is_ok());
        let mut s = Source::ubuntu_main("noble");
        s.uri = "http://archive.ubuntu.com/ubuntu".into();
        assert!(s.acceptable().is_err());
        s.uri = "http://192.168.1.5/ubuntu".into();
        assert!(s.acceptable().is_ok());
    }
}
