//! `Release` / `InRelease` metadata: suite/date checks and SHA-256 entries.
//!
//! Only the unsigned `Release` document is parsed in this slice. The service therefore claims
//! **hash integrity**, not OpenPGP publisher authenticity; that verification is a separate gate
//! and is named in the crate docs.

use crate::sources::Source;
use crate::Error;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

/// One `SHA256:` line: `hash size path`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HashEntry {
    /// Path inside the repository (`main/binary-amd64/Packages.gz`).
    pub path: String,
    /// Lowercase hex SHA-256.
    pub sha256: String,
    /// Exact size in bytes.
    pub size: u64,
}

/// Parsed repository Release file.
#[derive(Clone, Debug, Default)]
pub struct Release {
    /// Origin field.
    pub origin: String,
    /// Label field.
    pub label: String,
    /// Suite field.
    pub suite: String,
    /// Codename field.
    pub codename: String,
    /// `Date` as Unix seconds (0 when absent/unparsable).
    pub date: i64,
    /// `Valid-Until` as Unix seconds (0 when absent).
    pub valid_until: i64,
    /// Architectures listed.
    pub archs: Vec<String>,
    /// Components listed.
    pub components: Vec<String>,
    /// Hash list.
    pub hashes: Vec<HashEntry>,
}

impl Release {
    /// Parses a Release document.
    pub fn parse(text: &str) -> Result<Release, Error> {
        let stanzas = loos_dpkg::control::parse(text).map_err(|_| Error::Parse)?;
        let st = stanzas.first().ok_or(Error::Parse)?;
        let mut r = Release {
            origin: st.get("Origin").unwrap_or("").to_string(),
            label: st.get("Label").unwrap_or("").to_string(),
            suite: st.get("Suite").unwrap_or("").to_string(),
            codename: st.get("Codename").unwrap_or("").to_string(),
            date: st.get("Date").and_then(parse_rfc2822).unwrap_or(0),
            valid_until: st.get("Valid-Until").and_then(parse_rfc2822).unwrap_or(0),
            archs: st.get("Architectures").map(|v| v.split_whitespace().map(|s| s.to_string()).collect()).unwrap_or_default(),
            components: st.get("Components").map(|v| v.split_whitespace().map(|s| s.to_string()).collect()).unwrap_or_default(),
            hashes: Vec::new(),
        };
        if let Some(list) = st.get("SHA256") {
            for line in list.lines() {
                let mut it = line.split_whitespace();
                let (Some(hash), Some(size), Some(path)) = (it.next(), it.next(), it.next()) else { continue };
                if hash.len() != 64 || !hash.bytes().all(|b| b.is_ascii_hexdigit()) {
                    continue;
                }
                let Ok(size) = size.parse::<u64>() else { continue };
                if path.starts_with('/') || path.contains("..") {
                    continue;
                }
                r.hashes.push(HashEntry { path: path.to_string(), sha256: hash.to_ascii_lowercase(), size });
            }
        }
        if r.hashes.is_empty() {
            return Err(Error::Release("Release has no usable SHA256 entries"));
        }
        Ok(r)
    }

    /// Finds a file entry by exact repository-relative path.
    pub fn file(&self, path: &str) -> Option<&HashEntry> {
        self.hashes.iter().find(|h| h.path == path)
    }

    /// Checks the suite, date window and hash list.
    pub fn check(&self, source: &Source, now: i64, skew: i64) -> Result<(), Error> {
        if !self.suite.is_empty() && source.suite != self.suite && source.suite != self.codename {
            return Err(Error::Release("Release belongs to another suite"));
        }
        if now > 0 {
            if self.date > 0 && self.date > now + skew {
                return Err(Error::Release("Release is dated in the future"));
            }
            if self.valid_until > 0 && self.valid_until < now {
                return Err(Error::Release("Release has expired"));
            }
        }
        Ok(())
    }
}

/// Verifies `data` against one hash entry (size and SHA-256).
pub fn verify(entry: &HashEntry, data: &[u8]) -> Result<(), Error> {
    if entry.size != data.len() as u64 || !loos_pkgstate::sha256::verify(data, &entry.sha256) {
        return Err(Error::Hash);
    }
    Ok(())
}

fn parse_rfc2822(s: &str) -> Option<i64> {
    // "Thu, 18 Oct 2026 12:00:00 UTC" / "Thu, 18 Oct 2026 12:00:00 +0000"
    let rest = s.split_once(',').map_or(s, |(_, r)| r).trim();
    let mut it = rest.split_whitespace();
    let day: u32 = it.next()?.parse().ok()?;
    let mon = match it.next()? {
        "Jan" => 1,
        "Feb" => 2,
        "Mar" => 3,
        "Apr" => 4,
        "May" => 5,
        "Jun" => 6,
        "Jul" => 7,
        "Aug" => 8,
        "Sep" => 9,
        "Oct" => 10,
        "Nov" => 11,
        "Dec" => 12,
        _ => return None,
    };
    let year: i64 = it.next()?.parse().ok()?;
    let mut hms = it.next()?.split(':');
    let hh: u32 = hms.next()?.parse().ok()?;
    let mm: u32 = hms.next()?.parse().ok()?;
    let ss: u32 = hms.next()?.parse().ok()?;
    let mut off = 0i64;
    if let Some(tz) = it.next() {
        if (tz.starts_with('+') || tz.starts_with('-')) && tz.len() == 5 {
            let sign = &tz[1..];
            let oh: i64 = sign[..2].parse().ok()?;
            let om: i64 = sign[2..].parse().ok()?;
            off = (oh * 3600 + om * 60) * if tz.starts_with('-') { -1 } else { 1 };
        }
    }
    loos_timesvc::calendar::to_unix(year, mon, day, hh, mm, ss).map(|t| t - off)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(data: &[u8]) -> alloc::string::String {
        alloc::format!(
            "Origin: Ubuntu\nLabel: Ubuntu\nSuite: noble\nCodename: noble\nDate: Thu, 25 Apr 2024 15:11:21 UTC\nArchitectures: amd64\nComponents: main restricted\nSHA256:\n {} {} main/binary-amd64/Packages.gz\n",
            loos_pkgstate::sha256::hex(&loos_pkgstate::sha256::digest(data)),
            data.len()
        )
    }

    #[test]
    fn parses_and_verifies_files() {
        let data = b"Package: hello\n";
        let r = Release::parse(&sample(data)).unwrap();
        assert_eq!(r.suite, "noble");
        assert_eq!(r.codename, "noble");
        assert_eq!(r.components, ["main", "restricted"]);
        let e = r.file("main/binary-amd64/Packages.gz").unwrap();
        assert!(verify(e, data).is_ok());
        assert!(verify(e, b"tampered").is_err());
    }

    #[test]
    fn rejects_wrong_suite_expired_and_future() {
        let data = b"hello";
        let r = Release::parse(&sample(data)).unwrap();
        let mut s = Source::ubuntu_main("jammy");
        assert!(r.check(&s, 1_800_000_000, 0).is_err());
        s.suite = "noble".into();
        assert!(r.check(&s, 1_800_000_000, 0).is_ok());
        assert!(r.check(&s, 1, 0).is_err(), "dated in the future");
        let mut expired = r.clone();
        expired.valid_until = 10;
        assert!(expired.check(&s, 1_800_000_000, 0).is_err());
    }

    #[test]
    fn never_accepts_paths_above_the_repository() {
        let r = Release::parse("Suite: noble\nSHA256:\n 0000000000000000000000000000000000000000000000000000000000000000 1 ../evil\n").unwrap_err();
        assert_eq!(r, Error::Release("Release has no usable SHA256 entries"));
    }
}
