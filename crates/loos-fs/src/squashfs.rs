//! Read-only SquashFS 4.0 (the format used by Snap packages).
//!
//! Supports the compression IDs actually seen in modern snaps: gzip/zlib, xz and zstd.
//! The reader covers directories, regular files (including fragment blocks) and symlinks.
//! It is `no_std` + `alloc`, rejects malformed metadata, and never writes to the image.

use crate::{BlockDev, FsError, Result};
use alloc::borrow::Cow;
use alloc::string::{String, ToString};
use alloc::collections::BTreeMap;
use alloc::sync::Arc;
use alloc::vec::Vec;

const MAGIC: u32 = 0x7371_7368;
const SQUASHFS_METADATA_SIZE: usize = 8192;
const COMPRESSED_METADATA: u16 = 1 << 15;
const COMPRESSED_DATA: u32 = 1 << 24;
const INVALID_FRAGMENT: u32 = 0xFFFF_FFFF;

/// What kind of entry a path is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// Directory.
    Dir,
    /// Regular file.
    File,
    /// Symbolic link.
    Symlink,
    /// Device/FIFO/socket (reported but not readable).
    Special,
}

/// Path metadata.
#[derive(Clone, Debug)]
pub struct Entry {
    /// Inode number from the filesystem.
    pub ino: u32,
    /// Kind.
    pub kind: Kind,
    /// POSIX mode bits (without the type bits).
    pub mode: u16,
    /// File size.
    pub size: u64,
    /// Modification time (Unix seconds, truncated to i64).
    pub mtime: i64,
}

/// A sink for `Squashfs::extract`.
pub trait Sink {
    /// Create a directory (path is relative to the image root, no leading slash).
    fn mkdir(&mut self, path: &str, mode: u16) -> Result<()>;
    /// Write a regular file.
    fn file(&mut self, path: &str, mode: u16, data: &[u8]) -> Result<()>;
    /// Create a symbolic link.
    fn symlink(&mut self, path: &str, target: &str) -> Result<()>;
}

/// One directory entry.
#[derive(Clone, Debug)]
pub struct DirEntry {
    /// Name.
    pub name: String,
    /// Kind.
    pub kind: Kind,
    /// Inode number.
    pub ino: u32,
    /// Metadata.
    pub entry: Entry,
}

/// Compression used by the image.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Compression {
    /// zlib/gzip.
    Gzip,
    /// LZO1X.
    Lzo,
    /// XZ/LZMA2.
    Xz,
    /// Zstandard.
    Zstd,
    /// Valid but unsupported.
    Unsupported(u16),
}

#[derive(Clone, Copy)]
struct Super {
    block_size: u32,
    fragments: u32,
    compression: u16,
    root_inode: u64,
    inode_table: u64,
    dir_table: u64,
    fragment_table: u64,
}

impl Super {
    fn parse(b: &[u8]) -> Result<Self> {
        if b.len() < 96 || u32::from_le_bytes([b[0], b[1], b[2], b[3]]) != MAGIC {
            return Err(FsError::NotRecognized);
        }
        let u = |o: usize| u32::from_le_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]]);
        let q = |o: usize| u64::from_le_bytes([b[o], b[o + 1], b[o + 2], b[o + 3], b[o + 4], b[o + 5], b[o + 6], b[o + 7]]);
        let major = u16::from_le_bytes([b[28], b[29]]);
        let minor = u16::from_le_bytes([b[30], b[31]]);
        if major != 4 || minor != 0 {
            return Err(FsError::Unsupported);
        }
        Ok(Super {
            block_size: u(12),
            fragments: u(16),
            compression: u16::from_le_bytes([b[20], b[21]]),
            root_inode: q(32),
            inode_table: q(64),
            dir_table: q(72),
            fragment_table: q(80),
        })
    }
}

/// Read-only SquashFS image over a block device.
pub struct Squashfs<D: BlockDev> {
    dev: D,
    sb: Super,
    comp: Compression,
    meta: Meta,
    /// The block of file ends that was used last: small files that follow each other share one.
    ends: Option<(u32, Arc<Vec<u8>>)>,
}

/// Unpacked blocks of inodes and folders by place, with the place of the one after each.
type Meta = BTreeMap<u64, (Arc<Vec<u8>>, u64)>;
/// How many of them are kept.
const META_KEPT: usize = 64;

impl<D: BlockDev> Squashfs<D> {
    /// Opens an image.
    pub fn new(dev: D) -> Result<Self> {
        let mut s = Self { dev, sb: Super { block_size: 0, fragments: 0, compression: 0, root_inode: 0, inode_table: 0, dir_table: 0, fragment_table: 0 }, comp: Compression::Unsupported(0), meta: Meta::new(), ends: None };
        let mut b = [0u8; 96];
        s.dev.read_at(0, &mut b)?;
        s.sb = Super::parse(&b)?;
        s.comp = match s.sb.compression {
            1 => Compression::Gzip,
            3 => Compression::Lzo,
            4 => Compression::Xz,
            6 => Compression::Zstd,
            n => Compression::Unsupported(n),
        };
        if matches!(s.comp, Compression::Unsupported(_)) {
            return Err(FsError::Unsupported);
        }
        Ok(s)
    }

    /// Consumes the reader and returns the device.
    pub fn into_inner(self) -> D {
        self.dev
    }

    /// Bounding metadata for the root.
    pub fn root(&mut self) -> Result<Entry> {
        self.stat_inode(self.sb.root_inode)
    }

    /// `stat` a path.
    pub fn stat(&mut self, path: &str) -> Result<Entry> {
        let (_, e, _) = self.lookup(path)?;
        Ok(e)
    }

    /// List a directory.
    pub fn list(&mut self, path: &str) -> Result<Vec<DirEntry>> {
        let (_, e, ref_) = self.lookup(path)?;
        if e.kind != Kind::Dir {
            return Err(FsError::NotDir);
        }
        let mut out = Vec::new();
        for (name, kind, ino, at) in self.names(ref_)? {
            out.push(DirEntry { name, kind, ino, entry: self.stat_inode(at)? });
        }
        Ok(out)
    }

    /// What is in the folder whose inode is at `r`: name, kind, inode number, and where the inode is.
    fn names(&mut self, r: u64) -> Result<Vec<(String, Kind, u32, u64)>> {
        let Inode::Dir { start, offset, size, .. } = self.inode(r)? else { return Err(FsError::NotDir) };
        let mut cur = MetaCursor::new(&mut self.dev, &mut self.meta, self.comp, self.sb.dir_table + u64::from(start), offset as usize)?;
        let data = cur.read_exact((size as usize).saturating_sub(3))?; // the size counts `.` and `..`, which are not there
        let (mut out, mut p) = (Vec::new(), 0);
        while p + 12 <= data.len() {
            let (count, block, base) = (u32(&data, p) as usize, u32(&data, p + 4), u32(&data, p + 8));
            p += 12;
            for _ in 0..=count {
                if p + 8 > data.len() {
                    return Err(FsError::Corrupt);
                }
                let (off, delta, n) = (u16(&data, p), u32::from(u16(&data, p + 2)), u16(&data, p + 6) as usize + 1);
                let kind = match u16(&data, p + 4) {
                    1 | 8 => Kind::Dir,
                    2 | 9 => Kind::File,
                    3 | 10 => Kind::Symlink,
                    _ => Kind::Special,
                };
                p += 8;
                let name = data.get(p..p + n).and_then(|b| core::str::from_utf8(b).ok()).ok_or(FsError::Corrupt)?;
                p += n;
                out.push((name.to_string(), kind, base.wrapping_add(delta), u64::from(block) << 16 | u64::from(off)));
            }
        }
        Ok(out)
    }

    /// Read a regular file.
    pub fn read_file(&mut self, path: &str) -> Result<Vec<u8>> {
        let (_, e, ref_) = self.lookup(path)?;
        if e.kind != Kind::File {
            return Err(FsError::IsDir);
        }
        self.read_inode_file(ref_)
    }

    /// Read a symlink target.
    pub fn read_link(&mut self, path: &str) -> Result<String> {
        let (_, e, ref_) = self.lookup(path)?;
        if e.kind != Kind::Symlink {
            return Err(FsError::InvalidName);
        }
        let inode = self.inode(ref_)?;
        match inode {
            Inode::Symlink { target, .. } => Ok(target),
            _ => Err(FsError::Corrupt),
        }
    }

    /// Extracts the whole tree through `sink`. Paths are relative (`usr/bin/hello`).
    pub fn extract(&mut self, sink: &mut dyn Sink) -> Result<usize> {
        let mut n = 0;
        self.extract_dir("", self.sb.root_inode, sink, &mut n)?;
        Ok(n)
    }

    fn extract_dir(&mut self, prefix: &str, dir: u64, sink: &mut dyn Sink, n: &mut usize) -> Result<()> {
        for (name, kind, _, at) in self.names(dir)? {
            let path = if prefix.is_empty() { name } else { alloc::format!("{prefix}/{name}") };
            match self.inode(at)? {
                Inode::Dir { mode, .. } if kind == Kind::Dir => {
                    sink.mkdir(&path, mode)?;
                    self.extract_dir(&path, at, sink, n)?;
                }
                Inode::File { mode, .. } if kind == Kind::File => {
                    let data = self.read_inode_file(at)?;
                    sink.file(&path, mode, &data)?;
                }
                Inode::Symlink { target, .. } if kind == Kind::Symlink => sink.symlink(&path, &target)?,
                Inode::Special { .. } => continue,
                _ => return Err(FsError::Corrupt),
            }
            *n += 1;
        }
        Ok(())
    }

    /// Resolve a path (symlinks followed, bounded).
    pub fn resolve(&mut self, path: &str) -> Result<String> {
        if path.is_empty() || !path.starts_with('/') {
            return Err(FsError::NotFound);
        }
        let mut parts: Vec<String> = path.split('/').filter(|s| !s.is_empty()).map(|s| s.to_string()).collect();
        let mut cur = String::new();
        let mut hops = 0;
        let mut i = 0;
        while i < parts.len() {
            let part = &parts[i];
            let next = if cur.is_empty() { alloc::format!("/{part}") } else { alloc::format!("{cur}/{part}") };
            let (_, e, _) = self.lookup(&next)?;
            if e.kind == Kind::Symlink {
                hops += 1;
                if hops > 40 {
                    return Err(FsError::Corrupt);
                }
                let target = self.read_link(&next)?;
                let mut repl: Vec<String> = target.split('/').filter(|s| !s.is_empty()).map(|s| s.to_string()).collect();
                if target.starts_with('/') {
                    cur.clear();
                }
                parts.splice(i..=i, repl.drain(..));
            } else {
                cur = next;
                i += 1;
            }
        }
        Ok(cur)
    }

    fn lookup(&mut self, path: &str) -> Result<(u32, Entry, u64)> {
        if path.is_empty() || !path.starts_with('/') {
            return Err(FsError::NotFound);
        }
        // Walk without following symlinks: the caller can use `resolve` first.
        let mut ref_ = self.sb.root_inode;
        for part in path.split('/').filter(|s| !s.is_empty()) {
            let e = self.stat_inode(ref_)?;
            if e.kind != Kind::Dir {
                return Err(FsError::NotDir);
            }
            let r = self.names(ref_)?.into_iter().find(|n| n.0 == part).ok_or(FsError::NotFound)?.3;
            ref_ = r;
        }
        let e = self.stat_inode(ref_)?;
        Ok((e.ino, e, ref_))
    }

    fn stat_inode(&mut self, r: u64) -> Result<Entry> {
        let i = self.inode(r)?;
        let (ino, mode, mtime, kind, size) = match &i {
            Inode::Dir { ino, mode, mtime, .. } => (*ino, *mode, *mtime, Kind::Dir, 0),
            Inode::File { ino, mode, mtime, size, .. } => (*ino, *mode, *mtime, Kind::File, *size),
            Inode::Symlink { ino, mode, mtime, target, .. } => (*ino, *mode, *mtime, Kind::Symlink, target.len() as u64),
            Inode::Special { ino, mode, mtime, .. } => (*ino, *mode, *mtime, Kind::Special, 0),
        };
        Ok(Entry { ino, kind, mode, size, mtime })
    }

    fn inode(&mut self, r: u64) -> Result<Inode> {
        let block = self.sb.inode_table + (r >> 16);
        let off = (r & 0xFFFF) as usize;
        let mut c = MetaCursor::new(&mut self.dev, &mut self.meta, self.comp, block, off)?;
        let base = c.read_exact(16)?;
        let ty = u16(&base, 0);
        let mode = u16(&base, 2) & 0o7777;
        let mtime = u32(&base, 8) as i64;
        let ino = u32(&base, 12);
        match ty {
            1 => {
                let b = c.read_exact(16)?;
                let start = u32(&b, 0);
                let size = u16(&b, 8) as u32;
                let offset = u16(&b, 10) as u32;
                Ok(Inode::Dir { ino, mode, mtime, start, offset, size })
            }
            8 => {
                let b = c.read_exact(24)?;
                let size = u32(&b, 4);
                let start = u32(&b, 8);
                let offset = u16(&b, 18) as u32;
                Ok(Inode::Dir { ino, mode, mtime, start, offset, size })
            }
            2 => {
                let b = c.read_exact(16)?;
                let start = u32(&b, 0);
                let fragment = u32(&b, 4);
                let frag_off = u32(&b, 8);
                let size = u32(&b, 12);
                let n = if fragment == INVALID_FRAGMENT { (size as usize).div_ceil(self.sb.block_size as usize) } else { size as usize / self.sb.block_size as usize };
                let sizes = read_u32s(&mut c, n)?;
                Ok(Inode::File { ino, mode, mtime, start: start as u64, fragment, frag_off, size: size as u64, sizes })
            }
            9 => {
                let b = c.read_exact(40)?;
                let start = u64(&b, 0);
                let size = u64(&b, 8);
                let fragment = u32(&b, 28);
                let frag_off = u32(&b, 32);
                let n = if fragment == INVALID_FRAGMENT { (size as usize).div_ceil(self.sb.block_size as usize) } else { size as usize / self.sb.block_size as usize };
                let sizes = read_u32s(&mut c, n)?;
                Ok(Inode::File { ino, mode, mtime, start, fragment, frag_off, size, sizes })
            }
            3 => {
                let b = c.read_exact(8)?;
                let n = u32(&b, 4) as usize;
                let target = c.read_exact(n)?;
                Ok(Inode::Symlink { ino, mode, mtime, target: String::from_utf8_lossy(&target).into_owned() })
            }
            10 => {
                let b = c.read_exact(8)?;
                let n = u32(&b, 4) as usize;
                let target = c.read_exact(n)?;
                Ok(Inode::Symlink { ino, mode, mtime, target: String::from_utf8_lossy(&target).into_owned() })
            }
            _ => Ok(Inode::Special { ino, mode, mtime }),
        }
    }

    fn read_inode_file(&mut self, r: u64) -> Result<Vec<u8>> {
        let inode = self.inode(r)?;
        let Inode::File { start, fragment, frag_off, size, sizes, .. } = inode else { return Err(FsError::IsDir) };
        let mut out = Vec::with_capacity(size as usize);
        let mut off = start as u64;
        for &raw in &sizes {
            if raw == 0 {
                // A block of zeros only.
                out.resize((out.len() + self.sb.block_size as usize).min(size as usize), 0);
                continue;
            }
            let len = (raw & !COMPRESSED_DATA) as usize;
            let mut buf = alloc::vec![0u8; len];
            self.dev.read_at(off, &mut buf)?;
            off += len as u64;
            let data = if raw & COMPRESSED_DATA != 0 { Cow::Borrowed(&buf[..]) } else { Cow::Owned(self.decompress(&buf, self.sb.block_size as usize + 1)?) };
            let take = (size as usize - out.len()).min(data.len());
            out.extend_from_slice(&data[..take]);
            if out.len() >= size as usize {
                break;
            }
        }
        if fragment != INVALID_FRAGMENT {
            let frag = self.fragment(fragment)?;
            let startf = frag_off as usize;
            let take = (size as usize - out.len()).min(frag.len().saturating_sub(startf));
            if take > 0 {
                out.extend_from_slice(&frag[startf..startf + take]);
            }
        }
        out.truncate(size as usize);
        Ok(out)
    }

    fn fragment(&mut self, index: u32) -> Result<Arc<Vec<u8>>> {
        match &self.ends {
            Some((i, b)) if *i == index => Ok(b.clone()),
            _ => {
                let b = Arc::new(self.read_fragment(index)?);
                self.ends = Some((index, b.clone()));
                Ok(b)
            }
        }
    }

    fn read_fragment(&mut self, index: u32) -> Result<Vec<u8>> {
        if index >= self.sb.fragments {
            return Err(FsError::Corrupt);
        }
        let ptr_index = index as u64 / 512;
        let mut p = [0u8; 8];
        self.dev.read_at(self.sb.fragment_table + ptr_index * 8, &mut p)?;
        let block = u64::from_le_bytes(p);
        let slot = (index as usize % 512) * 16;
        let mut c = MetaCursor::new(&mut self.dev, &mut self.meta, self.comp, block, slot)?;
        let b = c.read_exact(16)?;
        let start = u64(&b, 0);
        let raw_size = u32(&b, 8);
        let len = (raw_size & !COMPRESSED_DATA) as usize;
        if len > self.sb.block_size as usize + 1 {
            return Err(FsError::Corrupt);
        }
        let mut raw = alloc::vec![0u8; len];
        self.dev.read_at(start, &mut raw)?;
        if raw_size & COMPRESSED_DATA != 0 {
            Ok(raw)
        } else {
            self.decompress(&raw, self.sb.block_size as usize + 1)
        }
    }

    fn decompress(&self, data: &[u8], limit: usize) -> Result<Vec<u8>> {
        match self.comp {
            Compression::Gzip => gunzip(data, limit),
            Compression::Lzo => crate::lzo::decode(data, limit),
            Compression::Xz => xz4rust_decode(data, limit),
            Compression::Zstd => zstd_decode(data, limit),
            Compression::Unsupported(_) => Err(FsError::Unsupported),
        }
    }
}

enum Inode {
    Dir { ino: u32, mode: u16, mtime: i64, start: u32, offset: u32, size: u32 },
    File { ino: u32, mode: u16, mtime: i64, start: u64, fragment: u32, frag_off: u32, size: u64, sizes: Vec<u32> },
    Symlink { ino: u32, mode: u16, mtime: i64, target: String },
    Special { ino: u32, mode: u16, mtime: i64 },
}

struct MetaCursor<'a, D: BlockDev> {
    dev: &'a mut D,
    meta: &'a mut Meta,
    comp: Compression,
    data: Arc<Vec<u8>>,
    pos: usize,
    next: u64,
}

impl<'a, D: BlockDev> MetaCursor<'a, D> {
    fn new(dev: &'a mut D, meta: &'a mut Meta, comp: Compression, block: u64, pos: usize) -> Result<Self> {
        let mut c = Self { dev, meta, comp, data: Arc::default(), pos: 0, next: block };
        c.load(block)?;
        if pos > c.data.len() {
            return Err(FsError::Corrupt);
        }
        c.pos = pos;
        Ok(c)
    }
    fn load(&mut self, block: u64) -> Result<()> {
        if let Some((data, next)) = self.meta.get(&block) {
            (self.data, self.next) = (data.clone(), *next);
            return Ok(());
        }
        let mut h = [0u8; 2];
        self.dev.read_at(block, &mut h)?;
        let hdr = u16::from_le_bytes(h);
        let len = (hdr & !COMPRESSED_METADATA) as usize;
        if len == 0 || len > SQUASHFS_METADATA_SIZE + 1 {
            return Err(FsError::Corrupt);
        }
        let mut raw = alloc::vec![0u8; len];
        self.dev.read_at(block + 2, &mut raw)?;
        self.next = block + 2 + len as u64;
        self.data = Arc::new(if hdr & COMPRESSED_METADATA != 0 { raw } else { Self::decomp(self.comp, &raw, SQUASHFS_METADATA_SIZE)? });
        if self.meta.len() >= META_KEPT {
            self.meta.clear();
        }
        self.meta.insert(block, (self.data.clone(), self.next));
        Ok(())
    }
    fn decomp(comp: Compression, data: &[u8], limit: usize) -> Result<Vec<u8>> {
        match comp {
            Compression::Gzip => gunzip(data, limit),
            Compression::Lzo => crate::lzo::decode(data, limit),
            Compression::Xz => xz4rust_decode(data, limit),
            Compression::Zstd => zstd_decode(data, limit),
            Compression::Unsupported(_) => Err(FsError::Unsupported),
        }
    }
    fn read_exact(&mut self, mut n: usize) -> Result<Vec<u8>> {
        let mut out = Vec::with_capacity(n);
        while n > 0 {
            if self.pos >= self.data.len() {
                let next = self.next;
                self.load(next)?;
                self.pos = 0;
            }
            let take = n.min(self.data.len() - self.pos);
            out.extend_from_slice(&self.data[self.pos..self.pos + take]);
            self.pos += take;
            n -= take;
        }
        Ok(out)
    }
}

fn read_u32s<D: BlockDev>(c: &mut MetaCursor<'_, D>, n: usize) -> Result<Vec<u32>> {
    if n > (1 << 20) {
        return Err(FsError::Corrupt);
    }
    let b = c.read_exact(n * 4)?;
    Ok((0..n).map(|i| u32(&b, i * 4)).collect())
}

fn u16(b: &[u8], o: usize) -> u16 {
    u16::from_le_bytes([b[o], b[o + 1]])
}
fn u32(b: &[u8], o: usize) -> u32 {
    u32::from_le_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]])
}
fn u64(b: &[u8], o: usize) -> u64 {
    u64::from_le_bytes([b[o], b[o + 1], b[o + 2], b[o + 3], b[o + 4], b[o + 5], b[o + 6], b[o + 7]])
}

fn crc32(data: &[u8]) -> u32 {
    let mut c = 0xFFFF_FFFFu32;
    for &b in data {
        c ^= b as u32;
        for _ in 0..8 {
            c = if c & 1 != 0 { 0xEDB8_8320 ^ (c >> 1) } else { c >> 1 };
        }
    }
    !c
}

fn gunzip(gz: &[u8], limit: usize) -> Result<Vec<u8>> {
    if gz.len() < 18 || gz[0] != 0x1f || gz[1] != 0x8b {
        // SquashFS "gzip" usually stores a zlib stream; try that first.
        return miniz_oxide::inflate::decompress_to_vec_zlib_with_limit(gz, limit).map_err(|_| FsError::Corrupt);
    }
    let mut end = gz.len();
    while end >= 20 {
        let m = &gz[end - 20..end];
        if m[0] == 0x1f && m[1] == 0x8b && m[2] == 8 && m[10] == 3 && m[11] == 0 && m[12..20].iter().all(|&b| b == 0) {
            end -= 20;
        } else {
            break;
        }
    }
    let flags = gz[3];
    let mut off = 10usize;
    if flags & 0x04 != 0 {
        if off + 2 > end {
            return Err(FsError::Corrupt);
        }
        let xlen = u16(gz, off) as usize;
        off += 2 + xlen;
    }
    for bit in [0x08u8, 0x10] {
        if flags & bit != 0 {
            while off < end && gz[off] != 0 {
                off += 1;
            }
            off += 1;
        }
    }
    if flags & 0x02 != 0 {
        off += 2;
    }
    if off > end.saturating_sub(8) {
        return Err(FsError::Corrupt);
    }
    let out = miniz_oxide::inflate::decompress_to_vec_with_limit(&gz[off..end - 8], limit).map_err(|_| FsError::Corrupt)?;
    if crc32(&out) != u32(gz, end - 8) || (out.len() as u32) != u32(gz, end - 4) {
        return Err(FsError::Corrupt);
    }
    Ok(out)
}

fn xz4rust_decode(data: &[u8], limit: usize) -> Result<Vec<u8>> {
    let mut dec = xz4rust::XzDecoder::with_alloc_dict_size(64 * 1024, 64 * 1024 * 1024);
    let mut out = Vec::new();
    let mut pos = 0usize;
    let mut buf = alloc::vec![0u8; 8192];
    loop {
        let r = dec.decode(&data[pos..], &mut buf).map_err(|_| FsError::Corrupt)?;
        let used = r.input_consumed();
        let made = r.output_produced();
        pos += used;
        out.extend_from_slice(&buf[..made]);
        if out.len() > limit {
            return Err(FsError::Corrupt);
        }
        if r.is_end_of_stream() {
            break;
        }
        if used == 0 && made == 0 {
            return Err(FsError::Corrupt);
        }
    }
    Ok(out)
}

fn zstd_decode(data: &[u8], limit: usize) -> Result<Vec<u8>> {
    use ruzstd::io::Read;
    let mut dec = ruzstd::decoding::StreamingDecoder::new(data).map_err(|_| FsError::Corrupt)?;
    let mut out = Vec::new();
    let mut buf = [0u8; 16 * 1024];
    loop {
        let n = dec.read(&mut buf).map_err(|_| FsError::Corrupt)?;
        if n == 0 {
            break;
        }
        if out.len() + n > limit {
            return Err(FsError::Corrupt);
        }
        out.extend_from_slice(&buf[..n]);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::MemDev;

    #[test]
    fn rejects_non_squashfs() {
        let d = MemDev::from_image(alloc::vec![0u8; 128]);
        assert_eq!(Squashfs::new(d).err(), Some(FsError::NotRecognized));
    }

    #[test]
    fn reads_xz_image() {
        // Generated from a tiny tree with mksquashfs -comp xz.
        let img = include_bytes!("../tests/data/mini-xz.sqfs");
        let mut s = Squashfs::new(MemDev::from_image(img.to_vec())).unwrap();
        assert_eq!(s.read_file("/hello.txt").unwrap(), b"hello\n");
        let list = s.list("/").unwrap();
        assert!(list.iter().any(|e| e.name == "hello.txt" && e.kind == Kind::File));
        assert!(list.iter().any(|e| e.name == "sub" && e.kind == Kind::Dir));
        assert_eq!(s.read_link("/sub/link").unwrap(), "../hello.txt");
        assert!(s.read_file("/sub/link").is_err());
    }

    #[test]
    fn reads_gzip_and_zstd_images() {
        for img in [include_bytes!("../tests/data/mini-gzip.sqfs").as_slice(), include_bytes!("../tests/data/mini-zstd.sqfs").as_slice()] {
            let mut s = Squashfs::new(MemDev::from_image(img.to_vec())).unwrap();
            assert_eq!(s.read_file("/hello.txt").unwrap(), b"hello\n");
            assert_eq!(s.read_file("/sub/nested.txt").unwrap(), b"nested\n");
            assert_eq!(s.read_link("/sub/link").unwrap(), "../hello.txt");
        }
    }

    #[test]
    fn blocks_of_zeros_and_full_folders() {
        // mksquashfs of: `holes` (300 KiB of zeros, "end", 200 KiB of zeros), `many/0`..`many/999` (each with its number)
        for img in [include_bytes!("../tests/data/holes-xz.sqfs").as_slice(), include_bytes!("../tests/data/holes-zstd.sqfs").as_slice(), include_bytes!("../tests/data/holes-lzo.sqfs").as_slice()] {
            let mut s = Squashfs::new(MemDev::from_image(img.to_vec())).unwrap();
            let f = s.read_file("/holes").unwrap();
            assert_eq!((f.len(), &f[300 << 10..(300 << 10) + 3]), ((500 << 10) + 3, &b"end"[..]));
            assert_eq!(f.iter().filter(|b| **b != 0).count(), 3);
            assert_eq!(s.list("/many").unwrap().len(), 1000);
            assert_eq!(s.read_file("/many/742").unwrap(), b"742");
            assert_eq!(s.read_file("/many/1000"), Err(FsError::NotFound));
        }
    }

    #[test]
    fn extracts_the_tree() {
        #[derive(Default)]
        struct M {
            files: alloc::vec::Vec<(String, alloc::vec::Vec<u8>)>,
            links: alloc::vec::Vec<(String, String)>,
        }
        impl Sink for M {
            fn mkdir(&mut self, _p: &str, _m: u16) -> Result<()> { Ok(()) }
            fn file(&mut self, p: &str, _m: u16, d: &[u8]) -> Result<()> { self.files.push((p.into(), d.to_vec())); Ok(()) }
            fn symlink(&mut self, p: &str, t: &str) -> Result<()> { self.links.push((p.into(), t.into())); Ok(()) }
        }
        let img = include_bytes!("../tests/data/mini-xz.sqfs");
        let mut s = Squashfs::new(MemDev::from_image(img.to_vec())).unwrap();
        let mut m = M::default();
        assert!(s.extract(&mut m).unwrap() >= 4);
        assert!(m.files.iter().any(|(p, d)| p == "hello.txt" && d == b"hello\n"));
        assert!(m.links.iter().any(|(p, t)| p == "sub/link" && t == "../hello.txt"));
    }

    #[test]
    fn reads_a_real_snap_xz() {
        let img = include_bytes!("../tests/data/hello-world.snap");
        let mut s = Squashfs::new(MemDev::from_image(img.to_vec())).unwrap();
        let names: alloc::vec::Vec<String> = s.list("/").unwrap().into_iter().map(|e| e.name).collect();
        assert!(names.contains(&"bin".to_string()));
        assert!(names.contains(&"meta".to_string()));
        assert!(!s.read_file("/bin/evil").unwrap().is_empty());
    }
}
