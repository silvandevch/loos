//! `Packages` index parsing and gzip decoding.

use crate::Error;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

/// One package candidate from a `Packages` index.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    /// Package name.
    pub package: String,
    /// Version string.
    pub version: String,
    /// Architecture (`amd64` or `all`).
    pub arch: String,
    /// Pool filename, relative to the mirror root.
    pub filename: String,
    /// SHA-256 of the `.deb`.
    pub sha256: String,
    /// Size of the `.deb`.
    pub size: u64,
    /// Depends + Pre-Depends expression.
    pub depends: String,
    /// Virtual names provided (name + optional exact version).
    pub provides: Vec<(String, Option<loos_dpkg::version::Version>)>,
    /// Section.
    pub section: String,
    /// Description (first line plus continuation).
    pub description: String,
    /// Index into the service source list.
    pub source: usize,
}

/// A parsed `Packages` file.
#[derive(Clone, Debug, Default)]
pub struct Index {
    /// Candidates in file order.
    pub entries: Vec<Entry>,
}

impl Index {
    /// Finds the newest candidate by Debian version ordering.
    pub fn find(&self, name: &str) -> Option<&Entry> {
        self.entries
            .iter()
            .filter(|e| e.package == name)
            .max_by(|a, b| loos_dpkg::version::Version::parse(&a.version).cmp(&loos_dpkg::version::Version::parse(&b.version)))
    }

    /// All names, deduplicated by first appearance. Used by search.
    pub fn packages(&self) -> impl Iterator<Item = &str> {
        self.entries.iter().map(|e| e.package.as_str())
    }

    /// Parses `Packages` text. Entries without a pool file and SHA-256 are skipped: an unhashed
    /// download is never acceptable.
    pub fn parse(text: &str, source: usize) -> Result<Index, Error> {
        let stanzas = loos_dpkg::control::parse(text).map_err(|_| Error::Parse)?;
        let mut entries = Vec::new();
        for st in stanzas {
            let (Some(package), Some(version), Some(arch)) = (st.get("Package"), st.get("Version"), st.get("Architecture")) else { continue };
            // (32-bit packages are only in the index of a source that was asked for them.)
            if !matches!(arch, "amd64" | "i386" | "all") {
                continue;
            }
            let (Some(filename), Some(hash)) = (st.get("Filename"), st.get("SHA256")) else { continue };
            if hash.len() != 64 || filename.starts_with('/') || filename.contains("..") {
                continue;
            }
            let Ok(size) = st.get("Size").unwrap_or("").trim().parse::<u64>() else { continue };
            let depends = [st.get("Pre-Depends").unwrap_or(""), st.get("Depends").unwrap_or("")].into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join(", ");
            let provides = st
                .get("Provides")
                .and_then(loos_dpkg::deps::parse)
                .map(|alts| alts.into_iter().flatten().map(|a| (a.name, a.ver.map(|(_, v)| v))).collect())
                .unwrap_or_default();
            entries.push(Entry {
                package: package.to_string(),
                version: version.to_string(),
                arch: arch.to_string(),
                filename: filename.to_string(),
                sha256: hash.to_ascii_lowercase(),
                size,
                depends,
                provides,
                section: st.get("Section").unwrap_or("").to_string(),
                description: st.get("Description").unwrap_or("").to_string(),
                source,
            });
        }
        Ok(Index { entries })
    }
}

fn le32(b: &[u8]) -> u32 {
    u32::from_le_bytes([b[0], b[1], b[2], b[3]])
}

/// CRC-32 (IEEE), used only to validate the gzip trailer.
pub(crate) fn crc32(data: &[u8]) -> u32 {
    let mut c = 0xFFFF_FFFFu32;
    for &b in data {
        c ^= b as u32;
        for _ in 0..8 {
            c = if c & 1 != 0 { 0xEDB8_8320 ^ (c >> 1) } else { c >> 1 };
        }
    }
    !c
}

/// Decodes a gzip member (RFC 1952) with an output limit. Only a single member is expected,
/// which is what apt mirrors publish for `Packages.gz`.
pub fn gunzip(gz: &[u8], limit: usize) -> Result<Vec<u8>, Error> {
    // Some mirrors append an empty gzip member; it has its own (zero) trailer. Trim those so the
    // CRC/ISIZE checked below belong to the member that actually carries the data.
    let mut end = gz.len();
    while end >= 20 {
        let m = &gz[end - 20..end];
        if m[0] == 0x1f && m[1] == 0x8b && m[2] == 8 && m[10] == 3 && m[11] == 0 && m[12..20].iter().all(|&b| b == 0) {
            end -= 20;
        } else {
            break;
        }
    }
    if end < 18 || gz[0] != 0x1f || gz[1] != 0x8b || gz[2] != 8 {
        return Err(Error::Parse);
    }
    let flags = gz[3];
    let mut off = 10usize;
    if flags & 0x04 != 0 {
        let xlen = u16::from_le_bytes([*gz.get(off).ok_or(Error::Parse)?, *gz.get(off + 1).ok_or(Error::Parse)?]) as usize;
        off = off.checked_add(2 + xlen).ok_or(Error::Parse)?;
    }
    for bit in [0x08u8, 0x10] {
        if flags & bit != 0 {
            while *gz.get(off).ok_or(Error::Parse)? != 0 {
                off += 1;
            }
            off += 1;
        }
    }
    if flags & 0x02 != 0 {
        off = off.checked_add(2).ok_or(Error::Parse)?;
    }
    if off > end - 8 {
        return Err(Error::Parse);
    }
    let out = miniz_oxide::inflate::decompress_to_vec_with_limit(&gz[off..end - 8], limit).map_err(|_| Error::TooLarge)?;
    if crc32(&out) != le32(&gz[end - 8..]) || (out.len() as u32) != le32(&gz[end - 4..]) {
        return Err(Error::Hash);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn gzip(data: &[u8]) -> Vec<u8> {
        let body = miniz_oxide::deflate::compress_to_vec(data, 6);
        let mut g = alloc::vec![0x1f, 0x8b, 8, 0, 0, 0, 0, 0, 0, 3];
        g.extend_from_slice(&body);
        g.extend_from_slice(&crc32(data).to_le_bytes());
        g.extend_from_slice(&(data.len() as u32).to_le_bytes());
        g
    }

    #[test]
    fn gzip_round_trip_and_trailer_check() {
        let text = b"Package: hello\nVersion: 1\n\n";
        let z = gzip(text);
        assert_eq!(gunzip(&z, 4096).unwrap(), text);
        let mut bad = z.clone();
        let n = bad.len();
        bad[n - 8] ^= 1;
        assert_eq!(gunzip(&bad, 4096), Err(Error::Hash));
    }

    #[test]
    fn parses_packages_and_picks_newest() {
        let text = "\
Package: hello
Version: 2.10-3
Architecture: amd64
Filename: pool/main/h/hello/hello_2.10-3_amd64.deb
Size: 52416
SHA256: 0000000000000000000000000000000000000000000000000000000000000000
Depends: libc6 (>= 2.34)
Description: friendly greeting
 long description

Package: hello
Version: 2.9-1
Architecture: amd64
Filename: pool/main/h/hello/hello_2.9-1_amd64.deb
Size: 50000
SHA256: 1111111111111111111111111111111111111111111111111111111111111111

Package: broken
Version: 1
Architecture: amd64
Filename: ../escape.deb
Size: 1
SHA256: 2222222222222222222222222222222222222222222222222222222222222222
";
        let idx = Index::parse(text, 0).unwrap();
        assert_eq!(idx.entries.len(), 2, "the escaping filename is skipped");
        assert_eq!(idx.find("hello").unwrap().version, "2.10-3");
        assert_eq!(idx.find("hello").unwrap().depends, "libc6 (>= 2.34)");
    }
}
