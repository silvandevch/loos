//! Safe, allocation-bounded Debian `ar`/tar data archive handling.
//!
//! This module deliberately does not execute maintainer scripts. It extracts
//! only regular files, directories, and symlinks from an uncompressed or zstd
//! `data.tar` member; gzip/xz data members are reported as unsupported.

use alloc::string::String;
use alloc::vec::Vec;

/// Largest decompressed `data.tar` accepted (a package payload, not a whole disk image).
const MAX_DATA_TAR: usize = 192 << 20;

/// Archive parsing failure.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    /// Header, size, alignment, or path is malformed.
    Malformed,
    /// The package uses a compressed data archive not handled by this slice.
    CompressionUnsupported,
    /// The package has no `data.tar` payload.
    MissingData,
}

/// A filesystem operation emitted while unpacking a package.
pub trait Sink {
    /// Create a directory with the package mode.
    fn mkdir(&mut self, path: &str, mode: u32) -> Result<(), ()>;
    /// Write or replace a regular file.
    fn file(&mut self, path: &str, mode: u32, data: &[u8]) -> Result<(), ()>;
    /// Create or replace a symbolic link.
    fn symlink(&mut self, path: &str, target: &str) -> Result<(), ()>;
}

fn field<'a>(h: &'a [u8], start: usize, len: usize) -> Result<&'a [u8], Error> {
    h.get(start..start + len).ok_or(Error::Malformed)
}

fn decimal(b: &[u8]) -> Result<usize, Error> {
    let s = core::str::from_utf8(b).map_err(|_| Error::Malformed)?.trim();
    s.parse().map_err(|_| Error::Malformed)
}

fn octal(b: &[u8]) -> Result<u32, Error> {
    let s = core::str::from_utf8(b).map_err(|_| Error::Malformed)?.trim_matches(|c| c == '\0' || c == ' ');
    u32::from_str_radix(s, 8).map_err(|_| Error::Malformed)
}

fn text(b: &[u8]) -> Result<String, Error> {
    let end = b.iter().position(|&c| c == 0).unwrap_or(b.len());
    let mut s = core::str::from_utf8(&b[..end]).map_err(|_| Error::Malformed)?.trim_end_matches('/');
    while let Some(rest) = s.strip_prefix("./") {
        s = rest;
    }
    if s.is_empty() || s == "." {
        return Ok(String::new()); // the archive root itself
    }
    if s.starts_with('/') || s.split('/').any(|c| c.is_empty() || c == "." || c == ".." || c.bytes().any(|b| b == 0)) {
        return Err(Error::Malformed);
    }
    Ok(s.into())
}

enum Payload<'a> {
    Tar(&'a [u8]),
    Zstd(&'a [u8]),
}

fn data_member(deb: &[u8]) -> Result<Payload<'_>, Error> {
    if deb.get(..8) != Some(b"!<arch>\n") {
        return Err(Error::Malformed);
    }
    let mut off = 8;
    while off < deb.len() {
        let h = deb.get(off..off + 60).ok_or(Error::Malformed)?;
        if &h[58..60] != b"`\n" {
            return Err(Error::Malformed);
        }
        let size = decimal(field(h, 48, 10)?)?;
        let body = off.checked_add(60).ok_or(Error::Malformed)?;
        let end = body.checked_add(size).ok_or(Error::Malformed)?;
        let payload = deb.get(body..end).ok_or(Error::Malformed)?;
        let name = core::str::from_utf8(field(h, 0, 16)?).map_err(|_| Error::Malformed)?.trim();
        if name == "data.tar" {
            return Ok(Payload::Tar(payload));
        }
        if name == "data.tar.zst" || name == "data.tar.zstd" {
            return Ok(Payload::Zstd(payload));
        }
        if name == "data.tar.gz" || name == "data.tar.xz" {
            return Err(Error::CompressionUnsupported);
        }
        off = end.checked_add(size & 1).ok_or(Error::Malformed)?;
    }
    Err(Error::MissingData)
}

fn zstd_decode(data: &[u8]) -> Result<Vec<u8>, Error> {
    use ruzstd::io::Read;
    let mut dec = ruzstd::decoding::StreamingDecoder::new(data).map_err(|_| Error::Malformed)?;
    let mut out = Vec::new();
    let mut buf = [0u8; 16 * 1024];
    loop {
        let n = dec.read(&mut buf).map_err(|_| Error::Malformed)?;
        if n == 0 {
            break;
        }
        if out.len() + n > MAX_DATA_TAR {
            return Err(Error::Malformed);
        }
        out.extend_from_slice(&buf[..n]);
    }
    Ok(out)
}

/// True when a relative symlink target climbs above the package root.
///
/// Relative links such as `../libpam0g/changelog.Debian.gz` are normal in Debian
/// packages; only targets that escape the extraction root are rejected.
fn link_escapes(path: &str, target: &str) -> bool {
    let mut depth: isize = 0;
    for part in path.trim_start_matches('/').split('/') {
        if !part.is_empty() && part != "." {
            depth += 1;
        }
    }
    depth -= 1; // `path` names the link itself; start in its directory.
    for part in target.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                depth -= 1;
                if depth < 0 {
                    return true;
                }
            }
            _ => depth += 1,
        }
    }
    false
}

/// Extracts a `data.tar` (plain or zstd) payload into a filesystem sink.
pub fn unpack(deb: &[u8], sink: &mut dyn Sink) -> Result<usize, Error> {
    let payload = data_member(deb)?;
    let owned: Vec<u8>;
    let tar = match payload {
        Payload::Tar(t) => t,
        Payload::Zstd(z) => {
            owned = zstd_decode(z)?;
            &owned[..]
        }
    };
    let mut off = 0;
    let mut count = 0;
    while off + 512 <= tar.len() {
        let h = &tar[off..off + 512];
        if h.iter().all(|&b| b == 0) {
            return Ok(count);
        }
        if field(h, 257, 5)? != b"ustar" {
            return Err(Error::Malformed);
        }
        let path = text(field(h, 0, 100)?)?;
        let mode = octal(field(h, 100, 8)?)? & 0o7777;
        let size = octal(field(h, 124, 12)?)? as usize;
        let body = off.checked_add(512).ok_or(Error::Malformed)?;
        let end = body.checked_add(size).ok_or(Error::Malformed)?;
        let data = tar.get(body..end).ok_or(Error::Malformed)?;
        if !path.is_empty() {
            match h[156] {
                b'0' | 0 => sink.file(&path, mode, data).map_err(|_| Error::Malformed)?,
                b'5' => sink.mkdir(&path, mode).map_err(|_| Error::Malformed)?,
                b'2' => {
                    let target = core::str::from_utf8(field(h, 157, 100)?).map_err(|_| Error::Malformed)?.trim_end_matches('\0');
                    if target.is_empty() || target.starts_with('/') || link_escapes(&path, target) {
                        return Err(Error::Malformed);
                    }
                    sink.symlink(&path, target).map_err(|_| Error::Malformed)?;
                }
                _ => {}
            }
        }
        count += 1;
        off = body.checked_add(size.div_ceil(512) * 512).ok_or(Error::Malformed)?;
    }
    Err(Error::Malformed)
}

/// Returns the uncompressed `data.tar` member for package-service decoders. Zstd members are
/// unpacked by [`unpack`]; this compatibility accessor only returns plain tar.
pub fn data_tar(deb: &[u8]) -> Result<&[u8], Error> {
    match data_member(deb)? {
        Payload::Tar(t) => Ok(t),
        Payload::Zstd(_) => Err(Error::CompressionUnsupported),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tar_with_file(name: &str, data: &[u8]) -> Vec<u8> {
        let mut tar = alloc::vec![0u8; 512];
        tar[..name.len()].copy_from_slice(name.as_bytes());
        tar[100..108].copy_from_slice(b"0000644\0");
        tar[124..136].copy_from_slice(alloc::format!("{:011o}\0", data.len()).as_bytes());
        tar[156] = b'0';
        tar[257..263].copy_from_slice(b"ustar\0");
        tar[263..265].copy_from_slice(b"00");
        tar.extend_from_slice(data);
        tar.resize(tar.len().div_ceil(512) * 512, 0);
        tar.extend_from_slice(&[0u8; 1024]);
        tar
    }

    fn ar(member: &str, data: &[u8]) -> Vec<u8> {
        let mut out = b"!<arch>\n".to_vec();
        let mut h = [b' '; 60];
        h[..member.len().min(16)].copy_from_slice(&member.as_bytes()[..member.len().min(16)]);
        h[16..28].copy_from_slice(alloc::format!("{:<12}", 0).as_bytes());
        h[28..34].copy_from_slice(alloc::format!("{:<6}", 0).as_bytes());
        h[34..40].copy_from_slice(alloc::format!("{:<6}", 0).as_bytes());
        h[40..48].copy_from_slice(alloc::format!("{:<8}", "100644").as_bytes());
        h[48..58].copy_from_slice(alloc::format!("{:<10}", data.len()).as_bytes());
        h[58] = b'`';
        h[59] = b'\n';
        out.extend_from_slice(&h);
        out.extend_from_slice(data);
        if data.len() % 2 != 0 {
            out.push(b'\n');
        }
        out
    }

    #[derive(Default)]
    struct Mem {
        files: Vec<(String, Vec<u8>)>,
        dirs: Vec<String>,
    }
    impl Sink for Mem {
        fn mkdir(&mut self, p: &str, _m: u32) -> Result<(), ()> { self.dirs.push(p.into()); Ok(()) }
        fn file(&mut self, p: &str, _m: u32, d: &[u8]) -> Result<(), ()> { self.files.push((p.into(), d.to_vec())); Ok(()) }
        fn symlink(&mut self, _p: &str, _t: &str) -> Result<(), ()> { Ok(()) }
    }

    #[test]
    fn unpacks_plain_and_zstd_data_members() {
        let tar = tar_with_file("usr/share/doc/x/README", b"hello\n");
        let mut plain = Mem::default();
        assert_eq!(unpack(&ar("data.tar", &tar), &mut plain), Ok(1));
        assert_eq!(plain.files[0].1, b"hello\n");

        let z = ruzstd::encoding::compress_to_vec(&tar[..], ruzstd::encoding::CompressionLevel::Fastest);
        let deb = ar("data.tar.zst", &z);
        let mut zs = Mem::default();
        assert_eq!(unpack(&deb, &mut zs), Ok(1));
        assert_eq!(zs.files[0].0, "usr/share/doc/x/README");
        assert_eq!(zs.files[0].1, b"hello\n");
    }

    #[test]
    fn refuses_other_compression() {
        let mut m = Mem::default();
        assert_eq!(unpack(&ar("data.tar.xz", b"x"), &mut m), Err(Error::CompressionUnsupported));
    }

    #[test]
    fn relative_symlinks_may_climb_but_not_escape() {
        // Debian packages link changelogs across sibling directories.
        assert!(!link_escapes("usr/share/doc/a/changelog.gz", "../b/changelog.gz"));
        assert!(!link_escapes("usr/bin/tool", "../lib/tool"));
        assert!(!link_escapes("usr/share/doc/a/x", "../../../../b/x"));
        // Climbing above the package root is rejected.
        assert!(link_escapes("usr/bin/tool", "../../../etc/passwd"));
        assert!(link_escapes("top", "../outside"));
        assert!(link_escapes("usr/bin/tool", "a/../../../../etc"));
    }
}
