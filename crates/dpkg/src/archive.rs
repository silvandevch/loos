//! Safe, allocation-bounded Debian `ar`/tar data archive handling.
//!
//! This module deliberately does not execute maintainer scripts. It extracts
//! only files, directories and links from the `data.tar` member: plain, zstd (Ubuntu), xz (Debian, and what
//! Ubuntu takes from there as it is) or gzip.

use alloc::collections::BTreeMap;
use alloc::string::String;
use alloc::vec::Vec;

/// Largest decompressed `data.tar` and largest file in one accepted (a package payload, not a whole disk image). Only one
/// file at a time is in memory.
const MAX_DATA_TAR: usize = 4 << 30;
const MAX_FILE: usize = 512 << 20;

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
    /// Write or replace a regular file with what the package's file `first`, written before, has.
    /// Without it, a package that has such files is refused.
    fn again(&mut self, _path: &str, _mode: u32, _first: &str) -> Result<(), ()> {
        Err(())
    }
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
    Xz(&'a [u8]),
    Gzip(&'a [u8]),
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
        if name == "data.tar.xz" {
            return Ok(Payload::Xz(payload));
        }
        if name == "data.tar.gz" {
            return Ok(Payload::Gzip(payload));
        }
        if name.starts_with("data.tar") {
            return Err(Error::CompressionUnsupported);
        }
        off = end.checked_add(size & 1).ok_or(Error::Malformed)?;
    }
    Err(Error::MissingData)
}

/// The `data.tar` as it is decompressed.
enum Stream<'a> {
    Tar(&'a [u8]),
    Zstd(alloc::boxed::Box<ruzstd::decoding::StreamingDecoder<&'a [u8], ruzstd::decoding::FrameDecoder>>),
    Xz { dec: alloc::boxed::Box<xz4rust::XzDecoder<'static>>, data: &'a [u8], ended: bool },
    Whole(Vec<u8>, usize),
}

impl<'a> Stream<'a> {
    fn open(payload: Payload<'a>) -> Result<Self, Error> {
        Ok(match payload {
            Payload::Tar(t) => Stream::Tar(t),
            Payload::Zstd(z) => Stream::Zstd(alloc::boxed::Box::new(ruzstd::decoding::StreamingDecoder::new(z).map_err(|_| Error::Malformed)?)),
            Payload::Xz(data) => Stream::Xz { dec: alloc::boxed::Box::new(xz4rust::XzDecoder::with_alloc_dict_size(64 << 10, 256 << 20)), data, ended: false },
            Payload::Gzip(z) => Stream::Whole(gzip_decode(z)?, 0),
        })
    }

    /// Some of the next bytes. 0: there are no more.
    fn some(&mut self, out: &mut [u8]) -> Result<usize, Error> {
        match self {
            Stream::Tar(t) => {
                let n = t.len().min(out.len());
                out[..n].copy_from_slice(&t[..n]);
                *t = &t[n..];
                Ok(n)
            }
            Stream::Zstd(dec) => {
                use ruzstd::io::Read;
                dec.read(out).map_err(|_| Error::Malformed)
            }
            Stream::Xz { dec, data, ended } => {
                while !*ended {
                    let r = dec.decode(data, out).map_err(|_| Error::Malformed)?;
                    let (used, made) = (r.input_consumed(), r.output_produced());
                    *data = &data[used..];
                    *ended = r.is_end_of_stream();
                    if made > 0 {
                        return Ok(made);
                    }
                    if used == 0 && !*ended {
                        return Err(Error::Malformed);
                    }
                }
                Ok(0)
            }
            Stream::Whole(t, at) => {
                let n = (t.len() - *at).min(out.len());
                out[..n].copy_from_slice(&t[*at..*at + n]);
                *at += n;
                Ok(n)
            }
        }
    }

    /// The next `n` bytes, and what fills their last block.
    fn take(&mut self, n: usize) -> Result<Vec<u8>, Error> {
        let whole = n.div_ceil(512) * 512;
        // (Not all at once for a size that is only claimed.)
        let (mut out, mut at) = (Vec::new(), 0);
        while at < whole {
            if at == out.len() {
                out.resize(whole.min(at + (4 << 20)), 0);
            }
            let got = self.some(&mut out[at..])?;
            if got == 0 {
                return Err(Error::Malformed);
            }
            at += got;
        }
        out.truncate(n);
        Ok(out)
    }
}

fn gzip_decode(data: &[u8]) -> Result<Vec<u8>, Error> {
    let flags = *data.get(3).filter(|_| data.starts_with(&[0x1f, 0x8b, 8])).ok_or(Error::Malformed)?;
    let mut at = 10;
    if flags & 4 != 0 {
        at += 2 + usize::from(u16::from_le_bytes([*data.get(10).ok_or(Error::Malformed)?, *data.get(11).ok_or(Error::Malformed)?]));
    }
    for bit in [8, 16] {
        if flags & bit != 0 {
            at += data.get(at..).and_then(|d| d.iter().position(|b| *b == 0)).ok_or(Error::Malformed)? + 1;
        }
    }
    at += if flags & 2 != 0 { 2 } else { 0 };
    miniz_oxide::inflate::decompress_to_vec_with_limit(data.get(at..).ok_or(Error::Malformed)?, MAX_FILE).map_err(|_| Error::Malformed)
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

/// Extracts a `data.tar` payload into a filesystem sink.
pub fn unpack(deb: &[u8], sink: &mut dyn Sink) -> Result<usize, Error> {
    let mut tar = Stream::open(data_member(deb)?)?;
    let mut total = 0;
    let mut count = 0;
    // Names that do not fit a header come in an entry of their own before it. Files other entries may be links to.
    let (mut long_name, mut long_link): (Option<Vec<u8>>, Option<Vec<u8>>) = (None, None);
    let mut files: BTreeMap<String, u32> = BTreeMap::new();
    loop {
        let h = &tar.take(512)?[..];
        if h.iter().all(|&b| b == 0) {
            return Ok(count);
        }
        if field(h, 257, 5)? != b"ustar" {
            return Err(Error::Malformed);
        }
        let mode = octal(field(h, 100, 8)?)? & 0o7777;
        let size = octal(field(h, 124, 12)?)? as usize;
        total += size;
        if size > MAX_FILE || total > MAX_DATA_TAR {
            return Err(Error::Malformed);
        }
        let data = tar.take(size)?;
        match h[156] {
            b'L' => {
                long_name = Some(data);
                continue;
            }
            b'K' => {
                long_link = Some(data);
                continue;
            }
            b'x' => {
                // The same, as POSIX has it: lines of "length key=value".
                let mut rest = &data[..];
                while let Some(sp) = rest.iter().position(|b| *b == b' ') {
                    let n = decimal(&rest[..sp])?;
                    let line = rest.get(sp + 1..n.wrapping_sub(1)).ok_or(Error::Malformed)?;
                    if let Some(v) = line.strip_prefix(b"path=") {
                        long_name = Some(v.to_vec());
                    } else if let Some(v) = line.strip_prefix(b"linkpath=") {
                        long_link = Some(v.to_vec());
                    }
                    rest = &rest[n..];
                }
                continue;
            }
            b'g' => continue,
            _ => {}
        }
        // (In GNU's own format the place of the prefix has other things.)
        let prefix = if h[262] == 0 { text(field(h, 345, 155)?)? } else { String::new() };
        let path = match long_name.take() {
            Some(n) => text(&n)?,
            None if prefix.is_empty() => text(field(h, 0, 100)?)?,
            None => alloc::format!("{prefix}/{}", text(field(h, 0, 100)?)?),
        };
        let link = long_link.take().unwrap_or(field(h, 157, 100)?.to_vec());
        let link = &link[..link.iter().position(|b| *b == 0).unwrap_or(link.len())];
        if !path.is_empty() {
            match h[156] {
                b'0' | 0 => {
                    sink.file(&path, mode, &data).map_err(|_| Error::Malformed)?;
                    files.insert(path, mode);
                }
                // A second name for a file: that file again.
                b'1' => {
                    let first = text(link)?;
                    let mode = *files.get(&first).ok_or(Error::Malformed)?;
                    sink.again(&path, mode, &first).map_err(|_| Error::Malformed)?;
                    files.insert(path, mode);
                }
                b'5' => sink.mkdir(&path, mode).map_err(|_| Error::Malformed)?,
                b'2' => {
                    let target = core::str::from_utf8(link).map_err(|_| Error::Malformed)?;
                    // (An absolute one is about the root the package is unpacked to, which is the programs' root.)
                    if target.is_empty() || !target.starts_with('/') && link_escapes(&path, target) {
                        return Err(Error::Malformed);
                    }
                    sink.symlink(&path, target).map_err(|_| Error::Malformed)?;
                }
                _ => {}
            }
        }
        count += 1;
    }
}

/// Returns the uncompressed `data.tar` member for package-service decoders. Zstd members are
/// unpacked by [`unpack`]; this compatibility accessor only returns plain tar.
pub fn data_tar(deb: &[u8]) -> Result<&[u8], Error> {
    match data_member(deb)? {
        Payload::Tar(t) => Ok(t),
        _ => Err(Error::CompressionUnsupported),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::string::ToString;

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
        links: Vec<(String, String)>,
    }
    impl Sink for Mem {
        fn mkdir(&mut self, p: &str, _m: u32) -> Result<(), ()> { self.dirs.push(p.into()); Ok(()) }
        fn file(&mut self, p: &str, _m: u32, d: &[u8]) -> Result<(), ()> { self.files.push((p.into(), d.to_vec())); Ok(()) }
        fn again(&mut self, p: &str, m: u32, first: &str) -> Result<(), ()> {
            let d = self.files.iter().find(|f| f.0 == first).ok_or(())?.1.clone();
            self.file(p, m, &d)
        }
        fn symlink(&mut self, p: &str, t: &str) -> Result<(), ()> { self.links.push((p.into(), t.into())); Ok(()) }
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
        assert_eq!(unpack(&ar("data.tar.lzma", b"x"), &mut m), Err(Error::CompressionUnsupported));
        assert_eq!(unpack(&ar("data.tar.xz", b"x"), &mut m), Err(Error::Malformed));
    }

    #[test]
    fn unpacks_xz_and_gzip_data_members() {
        // `printf 'hello\n' > usr/a; tar --format=gnu usr | xz` and `| gzip`
        for (name, data) in [("data.tar.xz", include_bytes!("../tests/data/data.tar.xz").as_slice()), ("data.tar.gz", include_bytes!("../tests/data/data.tar.gz").as_slice())] {
            let mut m = Mem::default();
            assert!(unpack(&ar(name, data), &mut m).is_ok(), "{name}");
            let long = m.files.iter().find(|f| f.0.len() > 100).expect("the long name is whole");
            assert!(long.0.ends_with("/the-file") && long.1 == b"hello\n", "{name}: {}", long.0);
            assert_eq!(m.files.iter().filter(|f| f.1 == b"hello\n").count(), 2, "{name}: the hard link is a file too");
            assert_eq!(m.links, [("usr/abs".to_string(), "/etc/thing".to_string())], "{name}");
        }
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
