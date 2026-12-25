//! Files and directories of the top-level subvolume, for reading and writing, as a [`FileSystem`].
//!
//! Metadata changes go straight to the trees in memory. File data waits in whole sectors ([`BtrfsFs::pages`])
//! and is given space on the disk by [`BtrfsFs::write_back`], so that many small writes become one extent.
//! Nothing is durable before [`FileSystem::flush`]; what is durable is always the state at some flush.
use crate::compress;
use crate::consts::*;
use crate::dev::Dev;
use crate::error::{Error, Result};
use crate::fs::{name_hash, parse_dir_items, parse_file_extent, ExtentKind, FileExtent};
use crate::store::Store;
use crate::volume::*;
use alloc::boxed::Box;
use alloc::collections::BTreeMap;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use loos_btrfs::crc32c;
use loos_fs::{Entry, FileKind, FsError};
use loos_vfs::overlay::UpperFs;
use loos_vfs::{FileSystem, Flush, Space, VfsError};

const SECTOR: u64 = 4096;
const FS: u64 = FS_TREE_OBJECTID;
/// Largest extent written. A small change to a file keeps the whole old extent, so they must not be huge.
const MAX_EXTENT: u64 = 1 << 20;
/// Data is read and checked in pieces of this size.
const WINDOW: u64 = 64 << 10;
const CACHED_WINDOWS: usize = 256;
/// Sectors of unwritten data that make the next write give them space and checksums: whoever writes much does that work,
/// in portions that keep nobody waiting, and little is left for the commit.
const MAX_PAGES: usize = 1024;
/// Bytes of data in memory that make the next operation commit first; at a quarter of that writers are asked to
/// ([`FileSystem::behind`]).
const MAX_WAITING: usize = 256 << 20;
/// Changed blocks that make the next operation commit first.
const MAX_BLOCKS: usize = 8192;
const S_IFMT: u32 = 0o170000;
const S_IFREG: u32 = 0o100000;
const S_IFDIR: u32 = 0o040000;
const S_IFLNK: u32 = 0o120000;
const S_IFCHR: u32 = 0o020000;
/// Marks a directory that hides the one below it, as in Linux's overlayfs.
const OPAQUE: &[u8] = b"trusted.overlay.opaque";

fn up(n: u64) -> u64 {
    n.next_multiple_of(SECTOR)
}
fn inode_key(ino: u64) -> Key {
    Key::new(ino, INODE_ITEM_KEY, 0)
}
fn split(path: &str) -> (&str, &str) {
    path.rsplit_once('/').unwrap_or(("", path))
}

/// An inode record as it is stored.
struct Inode {
    ino: u64,
    raw: Vec<u8>,
}

impl Inode {
    fn mode(&self) -> u32 {
        le32(&self.raw, 52)
    }
    fn is(&self, kind: u32) -> bool {
        self.mode() & S_IFMT == kind
    }
    /// The overlay's mark for a deleted name.
    fn is_whiteout(&self) -> bool {
        self.is(S_IFCHR) && le64(&self.raw, 56) == 0
    }
    fn size(&self) -> u64 {
        le64(&self.raw, 16)
    }
    fn set_size(&mut self, n: u64) {
        put64(&mut self.raw, 16, n);
    }
    fn links(&self) -> u32 {
        le32(&self.raw, 40)
    }
    fn no_checksums(&self) -> bool {
        le64(&self.raw, 64) & INODE_NODATASUM != 0
    }
    /// Changes the bytes of disk space (or inline data) in use.
    fn add_bytes(&mut self, by: i64) {
        let n = le64(&self.raw, 24).saturating_add_signed(by);
        put64(&mut self.raw, 24, n);
    }
}

/// A read/write btrfs volume. `Dev` must make writes durable in [`Dev::flush`].
pub struct BtrfsFs<D: Dev> {
    store: Store<D>,
    /// Written data without space on the disk: inode, sector number.
    pages: BTreeMap<(u64, u64), Vec<u8>>,
    /// Checked data read from the disk, by address (compressed extents whole, in plain form): use count, bytes.
    windows: BTreeMap<u64, (u64, Vec<u8>)>,
    tick: u64,
    next_ino: u64,
    now: u64,
    /// Hears why the volume takes no more changes, when that happens.
    pub on_trouble: Option<fn(&'static str)>,
}

impl<D: Dev> BtrfsFs<D> {
    /// Opens the volume on `dev`. One that cannot be written safely is opened for reading: see [`Self::why_read_only`].
    pub fn open(dev: D) -> Result<Self> {
        let mut store = Store::open(dev)?;
        let last = store.floor(FS, Key::max(LAST_FREE_OBJECTID))?.map_or(FIRST_FREE_OBJECTID, |i| i.0.objectid);
        let now = store.get(FS, inode_key(FIRST_FREE_OBJECTID))?.filter(|d| d.len() >= 160).ok_or(Error::Corrupt("no root directory")).map(|d| le64(&d, 136))?;
        Ok(BtrfsFs { store, pages: BTreeMap::new(), windows: BTreeMap::new(), tick: 0, next_ino: last + 1, now, on_trouble: None })
    }
    /// The file system's identity.
    pub fn uuid(&self) -> [u8; 16] {
        self.store.vol.sb.fsid
    }
    /// The volume's label.
    pub fn label(&self) -> &str {
        &self.store.vol.sb.label
    }
    /// What keeps the volume from being written, if anything does.
    pub fn why_read_only(&self) -> Option<&'static str> {
        self.store.read_only
    }
    /// Number of the last durable commit.
    pub fn generation(&self) -> u64 {
        self.store.vol.sb.generation
    }
    /// The device, for tests.
    pub fn device(&mut self) -> Option<&mut D> {
        let id = self.store.vol.sb.dev_item.devid;
        self.store.vol.dev_mut(id)
    }
    /// Makes every change so far durable.
    pub fn commit(&mut self) -> Result<()> {
        if self.store.read_only.is_some() {
            return Ok(());
        }
        self.settle()?;
        let r = self.write_back().and_then(|()| if self.store.is_dirty() { self.store.commit(self.now) } else { Ok(()) });
        self.done(r)
    }

    /// Begins to make every change so far durable. What is returned does the writing and needs nothing of the volume, which
    /// can be used meanwhile; [`Self::settle`] takes in the result.
    fn begin_commit(&mut self) -> Result<Option<Flush>> {
        if let Some(wait) = self.store.flight_wait() {
            return Ok(Some(Flush { run: wait, last: false })); // one at a time: then ask again
        }
        self.settle()?;
        if self.store.read_only.is_some() {
            return Ok(None);
        }
        let Some(mut dev) = self.store.writer() else { return self.commit().map(|()| None) };
        let r = self.write_back().and_then(|()| if self.store.is_dirty() { self.store.prepare(self.now).map(Some) } else { Ok(None) });
        Ok(self.done(r)?.map(|w| Flush { run: Box::new(move || w.run(&mut *dev)), last: true }))
    }
    /// Takes in the result of the commit under way, waiting for it if need be.
    fn settle(&mut self) -> Result<()> {
        let r = self.store.settle_flight();
        self.done(r)
    }

    /// Passes on the result of a change. After one that failed half-way the volume is back at the last commit, for reading.
    fn done<T>(&mut self, r: Result<T>) -> Result<T> {
        if let Err(e) = &r {
            let why = match e {
                Error::Corrupt(why) | Error::Invalid(why) | Error::Unsupported(why) => why,
                Error::Io => "the disk does not work",
                Error::Csum => "a checksum is wrong",
                Error::NoSpace => "there was no space in the middle of a change",
                Error::NotFound => "something is missing",
                _ => "a change to it failed",
            };
            if self.store.read_only.is_none() {
                if let Some(tell) = self.on_trouble {
                    tell(why);
                }
            }
            self.store.give_up(why);
            self.pages.clear();
            self.windows.clear();
        }
        r
    }

    /// Prepares a change that adds `sectors` of data, or (with `None`) one that frees space. It may write waiting
    /// data, which changes the inodes of files: read the one to change afterwards.
    fn begin(&mut self, sectors: Option<u64>) -> Result<()> {
        if self.store.read_only.is_some() {
            return Err(Error::ReadOnly);
        }
        self.store.trim_cache();
        if self.store.changed_blocks() > MAX_BLOCKS {
            self.commit()?;
        }
        if self.pages.len() > MAX_PAGES {
            let r = self.write_back();
            self.done(r)?;
        }
        if self.store.waiting_bytes() > MAX_WAITING {
            self.commit()?;
        }
        for last in [false, true] {
            let (waiting, add) = (self.pages.len() as u64, sectors.unwrap_or(0));
            let r = self.store.has_blocks(waiting.min(1024) + 4, waiting + add, sectors.is_some());
            if self.done(r)? && (sectors.is_none() || self.store.data_now() >= (waiting + add) * SECTOR) {
                break;
            }
            if last {
                return Err(Error::NoSpace);
            }
            self.commit()?; // what was given up becomes free
        }
        Ok(())
    }

    // ----------------------------------------------------------------------------------------------------- inodes

    fn inode(&mut self, ino: u64) -> Result<Inode> {
        let raw = self.store.get(FS, inode_key(ino))?.filter(|d| d.len() >= 160).ok_or(Error::Corrupt("an inode is missing"))?;
        Ok(Inode { ino, raw })
    }
    fn save(&mut self, mut i: Inode) -> Result<()> {
        put64(&mut i.raw, 8, self.store.gen);
        let seq = le64(&i.raw, 72) + 1;
        put64(&mut i.raw, 72, seq);
        self.store.put(FS, inode_key(i.ino), i.raw)
    }
    /// Stamps the change time, and the modification time if the contents changed.
    fn stamp(&self, i: &mut Inode, contents: bool) {
        for at in [124, 136].into_iter().take(1 + contents as usize) {
            put64(&mut i.raw, at, self.now);
            put32(&mut i.raw, at + 8, 0);
        }
    }
    fn name(&mut self, dir: u64, name: &str) -> Result<Option<u64>> {
        let Some(d) = self.store.get(FS, Key::new(dir, DIR_ITEM_KEY, name_hash(name.as_bytes())))? else { return Ok(None) };
        match parse_dir_items(&d)?.into_iter().find(|i| i.2 == name.as_bytes()) {
            Some((loc, ..)) if loc.ty == INODE_ITEM_KEY => Ok(Some(loc.objectid)),
            Some(_) => Err(Error::Unsupported("subvolume")),
            None => Ok(None),
        }
    }
    /// The inode at a normalized path, whiteout or not.
    fn find(&mut self, path: &str) -> Result<Inode> {
        let mut i = self.inode(FIRST_FREE_OBJECTID)?;
        for part in path.split('/').filter(|p| !p.is_empty()) {
            if !i.is(S_IFDIR) {
                return Err(Error::NotDir);
            }
            let ino = self.name(i.ino, part)?.ok_or(Error::NotFound)?;
            i = self.inode(ino)?;
        }
        Ok(i)
    }
    /// The inode at a path that is not a whiteout.
    fn at(&mut self, path: &str) -> Result<Inode> {
        self.find(path).and_then(|i| if i.is_whiteout() { Err(Error::NotFound) } else { Ok(i) })
    }
    fn file(&mut self, path: &str) -> Result<Inode> {
        let i = self.at(path)?;
        match i.mode() & S_IFMT {
            S_IFREG => Ok(i),
            S_IFDIR => Err(Error::IsDir),
            _ => Err(Error::Invalid("not a regular file")),
        }
    }
    /// The directory a new entry at `path` goes to, and its name there.
    fn place<'a>(&mut self, path: &'a str) -> Result<(Inode, &'a str)> {
        let (dir, name) = split(path);
        if name.is_empty() {
            return Err(Error::Exists);
        }
        if name.len() > 255 {
            return Err(Error::Invalid("name length"));
        }
        let d = self.at(dir)?;
        if !d.is(S_IFDIR) {
            return Err(Error::NotDir);
        }
        match self.name(d.ino, name)? {
            Some(_) => Err(Error::Exists),
            None => Ok((d, name)),
        }
    }

    // ------------------------------------------------------------------------------------------------ directories

    /// Enters `ino` in `dir` as `name`; saves the directory, not the inode.
    fn enter(&mut self, mut dir: Inode, name: &str, ino: u64, kind: u8) -> Result<()> {
        let n = name.as_bytes();
        let last = self.store.floor(FS, Key::new(dir.ino, DIR_INDEX_KEY, u64::MAX))?.map(|i| i.0).filter(|k| k.objectid == dir.ino && k.ty == DIR_INDEX_KEY);
        let index = last.map_or(2, |k| k.offset + 1);
        let item = dir_item(inode_key(ino), self.store.gen, n, &[], kind);
        self.add_named(Key::new(dir.ino, DIR_ITEM_KEY, name_hash(n)), &item)?;
        self.store.put(FS, Key::new(dir.ino, DIR_INDEX_KEY, index), item)?;
        let mut r = Vec::from(index.to_le_bytes());
        r.extend_from_slice(&(n.len() as u16).to_le_bytes());
        r.extend_from_slice(n);
        self.add_named(Key::new(ino, INODE_REF_KEY, dir.ino), &r)?;
        dir.set_size(dir.size() + 2 * n.len() as u64);
        self.stamp(&mut dir, true);
        self.save(dir)
    }
    /// Takes the entry out of `dir`; saves the directory, not the inode.
    fn leave(&mut self, dir: u64, name: &str, ino: u64) -> Result<()> {
        let n = name.as_bytes();
        let key = Key::new(ino, INODE_REF_KEY, dir);
        let refs = self.store.get(FS, key)?.unwrap_or_default();
        let (mut at, mut index) = (0, None);
        while at + 10 <= refs.len() {
            let end = at + 10 + le16(&refs, at + 8) as usize;
            if refs.get(at + 10..end) == Some(n) {
                index = Some((le64(&refs, at), at, end));
                break;
            }
            at = end;
        }
        let (index, from, to) = index.ok_or(Error::Corrupt("a name is missing in its inode"))?;
        self.cut_named(key, refs, from, to)?;
        self.store.remove(FS, Key::new(dir, DIR_INDEX_KEY, index))?;
        self.cut_dir_item(Key::new(dir, DIR_ITEM_KEY, name_hash(n)), n)?;
        let mut d = self.inode(dir)?;
        d.set_size(d.size().saturating_sub(2 * n.len() as u64));
        self.stamp(&mut d, true);
        self.save(d)
    }
    /// Adds a record to the ones that share a key.
    fn add_named(&mut self, key: Key, record: &[u8]) -> Result<()> {
        let mut d = self.store.get(FS, key)?.unwrap_or_default();
        d.extend_from_slice(record);
        self.store.put(FS, key, d)
    }
    fn cut_named(&mut self, key: Key, mut d: Vec<u8>, from: usize, to: usize) -> Result<()> {
        d.drain(from..to);
        if d.is_empty() { self.store.remove(FS, key) } else { self.store.put(FS, key, d) }
    }
    fn cut_dir_item(&mut self, key: Key, name: &[u8]) -> Result<()> {
        let d = self.store.get(FS, key)?.unwrap_or_default();
        let mut at = 0;
        for (_, _, n, value) in parse_dir_items(&d)? {
            let end = at + 30 + n.len() + value.len();
            if n == name {
                return self.cut_named(key, d, at, end);
            }
            at = end;
        }
        Err(Error::Corrupt("a directory entry is missing"))
    }
    /// Whether the records that share `key` leave room for one more.
    fn has_room(&mut self, key: Key) -> Result<bool> {
        Ok(self.store.get(FS, key)?.map_or(0, |d| d.len()) < 3000)
    }

    fn create(&mut self, path: &str, mode: u32, target: &[u8]) -> Result<()> {
        let (dir, name) = self.place(path)?;
        if !self.has_room(Key::new(dir.ino, DIR_ITEM_KEY, name_hash(name.as_bytes())))? {
            return Err(Error::NoSpace);
        }
        self.begin(Some(0))?;
        let r = self.create_in(dir, name, mode, target);
        self.done(r)
    }
    fn create_in(&mut self, dir: Inode, name: &str, mode: u32, target: &[u8]) -> Result<()> {
        let ino = self.next_ino;
        self.next_ino += 1;
        let kind = match mode & S_IFMT {
            S_IFDIR => FT_DIR,
            S_IFLNK => FT_SYMLINK,
            S_IFCHR => FT_CHRDEV,
            _ => FT_REG_FILE,
        };
        let mut raw = vec![0u8; 160];
        put64(&mut raw, 0, self.store.gen);
        put64(&mut raw, 16, target.len() as u64);
        put64(&mut raw, 24, target.len() as u64);
        put32(&mut raw, 40, 1);
        put32(&mut raw, 52, mode);
        for at in [112, 124, 136, 148] {
            put64(&mut raw, at, self.now);
        }
        self.save(Inode { ino, raw })?;
        if !target.is_empty() {
            let mut d = vec![0u8; 21];
            put64(&mut d, 0, self.store.gen);
            put64(&mut d, 8, target.len() as u64);
            d.extend_from_slice(target);
            self.store.put(FS, Key::new(ino, EXTENT_DATA_KEY, 0), d)?;
        }
        self.enter(dir, name, ino, kind)
    }
    /// Takes one name away from an inode, and the inode with its last name.
    fn unlink(&mut self, dir: u64, name: &str, ino: u64) -> Result<()> {
        self.leave(dir, name, ino)?;
        let mut i = self.inode(ino)?;
        if i.links() > 1 {
            let n = i.links() - 1;
            put32(&mut i.raw, 40, n);
            self.stamp(&mut i, false);
            return self.save(i);
        }
        self.drop_pages(ino, 0);
        self.punch(&mut i, 0, u64::MAX)?;
        for (k, _) in self.store.range(FS, Key::min(ino), Key::max(ino))? {
            self.store.remove(FS, k)?;
        }
        Ok(())
    }
    fn is_empty(&mut self, dir: u64) -> Result<bool> {
        Ok(self.store.first(FS, Key::new(dir, DIR_INDEX_KEY, 0), Key::new(dir, DIR_INDEX_KEY, u64::MAX))?.is_none())
    }
    /// Removes what `path` names, which must be a directory (an empty one) or not, as said.
    fn delete(&mut self, path: &str, directory: bool, whiteout: bool) -> Result<()> {
        let i = self.find(path)?;
        if i.is_whiteout() != whiteout {
            return Err(Error::NotFound);
        }
        match (i.is(S_IFDIR), directory) {
            (true, false) => return Err(Error::IsDir),
            (false, true) => return Err(Error::NotDir),
            (true, true) if !self.is_empty(i.ino)? => return Err(Error::NotEmpty),
            _ => {}
        }
        let (dir, name) = split(path);
        let dir = self.find(dir)?.ino;
        self.begin(None)?;
        let r = self.unlink(dir, name, i.ino);
        self.done(r)
    }

    // -------------------------------------------------------------------------------------------------- file data

    /// Extents that touch `[from, to)`.
    fn extents(&mut self, ino: u64, from: u64, to: u64) -> Result<Vec<FileExtent>> {
        let key = |o| Key::new(ino, EXTENT_DATA_KEY, o);
        let start = self.store.floor(FS, key(from))?.map(|i| i.0).filter(|k| k.objectid == ino && k.ty == EXTENT_DATA_KEY).map_or(from, |k| k.offset);
        let mut v = Vec::new();
        for (k, d) in self.store.range(FS, key(start), key(to.saturating_sub(1)))? {
            let e = parse_file_extent(k.offset, &d)?;
            if e.file_offset + e.len() > from {
                v.push(e);
            }
        }
        Ok(v)
    }

    /// The window of plain data at disk address `at`, checked and cached.
    fn window(&mut self, at: u64, len: u64, e: &FileExtent, checked: bool) -> Result<&[u8]> {
        self.tick += 1;
        if !self.windows.contains_key(&at) {
            if self.windows.len() >= CACHED_WINDOWS {
                let old = self.windows.iter().min_by_key(|w| w.1 .0).map(|w| *w.0);
                old.map(|k| self.windows.remove(&k));
            }
            let mut b = vec![0u8; up(len) as usize];
            self.store.read_data(at, &mut b)?;
            if checked {
                let sums = self.store.csums(at, b.len() as u64)?;
                for (i, s) in b.chunks(SECTOR as usize).enumerate() {
                    if sums.get(&(at + i as u64 * SECTOR)) != Some(&crc32c(s)) {
                        return Err(Error::Csum);
                    }
                }
            }
            if let ExtentKind::Regular { compression, ram_bytes, .. } = e.kind {
                if compression != COMPRESS_NONE {
                    b.truncate(len as usize);
                    b = compress::decompress(compression, &b, ram_bytes as usize, SECTOR as usize)?;
                }
            }
            self.windows.insert(at, (0, b));
        }
        let w = self.windows.get_mut(&at).ok_or(Error::Io)?;
        w.0 = self.tick;
        Ok(&w.1)
    }

    /// Fills `buf` with what the disk has from `from` on. Holes are zero.
    fn read_disk(&mut self, i: &Inode, from: u64, buf: &mut [u8]) -> Result<()> {
        buf.fill(0);
        let to = from + buf.len() as u64;
        for e in self.extents(i.ino, from, to)? {
            let (lo, hi) = (from.max(e.file_offset), to.min(e.file_offset + e.len()));
            let out = &mut buf[(lo - from) as usize..(hi - from) as usize];
            let rel = lo - e.file_offset;
            match &e.kind {
                ExtentKind::Inline { compression, ram_bytes, data } => {
                    let plain = match *compression {
                        COMPRESS_NONE => data.clone(),
                        c => compress::decompress(c, data, *ram_bytes as usize, SECTOR as usize)?,
                    };
                    let src = plain.get(rel as usize..).unwrap_or(&[]);
                    let n = src.len().min(out.len());
                    out[..n].copy_from_slice(&src[..n]);
                }
                ExtentKind::Regular { prealloc: true, .. } | ExtentKind::Regular { disk_bytenr: 0, .. } => {}
                ExtentKind::Regular { compression, disk_bytenr, disk_num_bytes, offset, .. } => {
                    let whole = *compression != COMPRESS_NONE;
                    let mut done = 0;
                    while done < out.len() {
                        let at = offset + rel + done as u64;
                        let w = if whole { 0 } else { at / WINDOW * WINDOW };
                        if w >= *disk_num_bytes && !whole {
                            return Err(Error::Corrupt("extent range"));
                        }
                        let len = if whole { *disk_num_bytes } else { WINDOW.min(disk_num_bytes - w) };
                        let src = self.window(disk_bytenr + w, len, &e, !i.no_checksums())?;
                        let src = src.get((at - w) as usize..).filter(|s| !s.is_empty()).ok_or(Error::Corrupt("extent range"))?;
                        let n = src.len().min(out.len() - done);
                        out[done..done + n].copy_from_slice(&src[..n]);
                        done += n;
                    }
                }
            }
        }
        Ok(())
    }

    fn read_file(&mut self, i: &Inode, from: u64, buf: &mut [u8]) -> Result<usize> {
        let n = (buf.len() as u64).min(i.size().saturating_sub(from)) as usize;
        let buf = &mut buf[..n];
        if n == 0 {
            return Ok(0);
        }
        self.read_disk(i, from, buf)?;
        let to = from + n as u64;
        for ((_, p), d) in self.pages.range((i.ino, from / SECTOR)..(i.ino, to.div_ceil(SECTOR))) {
            let (lo, hi) = (from.max(p * SECTOR), to.min((p + 1) * SECTOR));
            buf[(lo - from) as usize..(hi - from) as usize].copy_from_slice(&d[(lo - p * SECTOR) as usize..(hi - p * SECTOR) as usize]);
        }
        Ok(n)
    }

    fn drop_pages(&mut self, ino: u64, from: u64) {
        while let Some(k) = self.pages.range((ino, from)..(ino + 1, 0)).next().map(|p| *p.0) {
            self.pages.remove(&k);
        }
    }

    /// Takes `[from, to)` out of the file's extents, both at sector limits.
    fn punch(&mut self, i: &mut Inode, from: u64, to: u64) -> Result<()> {
        for e in self.extents(i.ino, from, to)? {
            let (start, end) = (e.file_offset, e.file_offset + e.len());
            let ino = i.ino;
            let key = |o| Key::new(ino, EXTENT_DATA_KEY, o);
            let ExtentKind::Regular { disk_bytenr, disk_num_bytes, offset, .. } = e.kind else {
                i.add_bytes(-(e.len() as i64));
                self.store.remove(FS, key(start))?;
                continue;
            };
            let item = self.store.get(FS, key(start))?.ok_or(Error::Corrupt("extent item"))?;
            let part = |at: u64, len: u64| {
                let mut d = item.clone();
                if disk_bytenr != 0 {
                    put64(&mut d, 37, offset + (at - start));
                }
                put64(&mut d, 45, len);
                d
            };
            let mut parts = 0;
            if start < from {
                self.store.put(FS, key(start), part(start, from - start))?;
                parts += 1;
            } else {
                self.store.remove(FS, key(start))?;
            }
            if end > to {
                self.store.put(FS, key(to), part(to, end - to))?;
                parts += 1;
            }
            if disk_bytenr != 0 {
                i.add_bytes(-((end.min(to) - start.max(from)) as i64));
                if parts != 1 {
                    self.store.refer(disk_bytenr, disk_num_bytes, i.ino, start.wrapping_sub(offset), parts - 1, false)?;
                }
            }
        }
        Ok(())
    }

    /// Records a hole. Volumes with `NO_HOLES` leave holes out.
    fn add_hole(&mut self, ino: u64, mut from: u64, to: u64) -> Result<()> {
        if from >= to || self.store.vol.sb.incompat & INCOMPAT_NO_HOLES != 0 {
            return Ok(());
        }
        // A file that grows by appending keeps one hole at its end.
        if let Some(e) = from.checked_sub(1).map(|b| self.extents(ino, b, from)).transpose()?.and_then(|v| v.into_iter().next()) {
            if matches!(e.kind, ExtentKind::Regular { disk_bytenr: 0, .. }) {
                from = e.file_offset;
            }
        }
        self.store.put(FS, Key::new(ino, EXTENT_DATA_KEY, from), extent_item(self.store.gen, 0, to - from))
    }

    /// Reads what a change to the bytes at each of `ends` needs, before anything is changed: old data that cannot
    /// be read then fails that one change and not the volume. Says whether the data lies in the inode's leaf.
    fn prepare(&mut self, i: &Inode, ends: [u64; 2]) -> Result<bool> {
        for at in ends.into_iter().filter(|at| at % SECTOR != 0 && *at < i.size()) {
            self.page(i, at / SECTOR)?;
        }
        let inline = self.extents(i.ino, 0, 1)?.iter().any(|e| matches!(e.kind, ExtentKind::Inline { .. }));
        if inline {
            self.page(i, 0)?; // it is never more than a sector
        }
        Ok(inline)
    }
    /// Makes room for the page [`Self::prepare`] made of data in the leaf, so that every extent is made of sectors.
    fn uninline(&mut self, i: &mut Inode) -> Result<()> {
        self.punch(i, 0, SECTOR)?;
        self.add_hole(i.ino, 0, up(i.size()))
    }

    /// The waiting page `p`, made from what the disk has if there is none.
    fn page(&mut self, i: &Inode, p: u64) -> Result<&mut Vec<u8>> {
        if !self.pages.contains_key(&(i.ino, p)) {
            let mut d = vec![0u8; SECTOR as usize];
            if p * SECTOR < i.size() {
                self.read_disk(i, p * SECTOR, &mut d)?;
            }
            self.pages.insert((i.ino, p), d);
        }
        self.pages.get_mut(&(i.ino, p)).ok_or(Error::Io)
    }

    fn write_file(&mut self, mut i: Inode, inline: bool, from: u64, data: &[u8]) -> Result<()> {
        if inline {
            self.uninline(&mut i)?;
        }
        let mut done = 0;
        while done < data.len() {
            let at = from + done as u64;
            let (p, o) = (at / SECTOR, (at % SECTOR) as usize);
            let n = (SECTOR as usize - o).min(data.len() - done);
            if n == SECTOR as usize {
                self.pages.insert((i.ino, p), data[done..done + n].to_vec());
            } else {
                self.page(&i, p)?[o..o + n].copy_from_slice(&data[done..done + n]);
            }
            done += n;
        }
        let end = from + data.len() as u64;
        if end > i.size() {
            self.add_hole(i.ino, up(i.size()), up(end))?;
            i.set_size(end);
        }
        self.stamp(&mut i, true);
        self.save(i)
    }

    fn resize(&mut self, mut i: Inode, inline: bool, len: u64) -> Result<()> {
        if inline {
            self.uninline(&mut i)?;
        }
        let old = i.size();
        if len < old {
            if len % SECTOR != 0 {
                // What is cut off must read as zero if the file grows again.
                self.page(&i, len / SECTOR)?[(len % SECTOR) as usize..].fill(0);
            }
            self.drop_pages(i.ino, len.div_ceil(SECTOR));
            self.punch(&mut i, up(len), u64::MAX)?;
        } else {
            self.add_hole(i.ino, up(old), up(len))?;
        }
        i.set_size(len);
        self.stamp(&mut i, true);
        self.save(i)
    }

    /// Gives all waiting data its place on the disk.
    fn write_back(&mut self) -> Result<()> {
        while let Some((&(ino, first), _)) = self.pages.first_key_value() {
            let mut i = self.inode(ino)?;
            let mut run = Vec::new();
            while (run.len() as u64) < MAX_EXTENT {
                match self.pages.remove(&(ino, first + run.len() as u64 / SECTOR)) {
                    Some(d) => run.extend_from_slice(&d),
                    None => break,
                }
            }
            let mut done = 0;
            while done < run.len() {
                let (at, len) = self.store.alloc_data((run.len() - done) as u64)?;
                let part = &run[done..done + len as usize];
                let old: Vec<u64> = self.windows.range(at.saturating_sub(WINDOW)..at + len).map(|w| *w.0).collect();
                for w in old {
                    self.windows.remove(&w);
                }
                self.store.write_data(at, part);
                let from = first * SECTOR + done as u64;
                self.punch(&mut i, from, from + len)?;
                self.store.put(FS, Key::new(ino, EXTENT_DATA_KEY, from), extent_item(self.store.gen, at, len))?;
                self.store.refer(at, len, ino, from, 1, true)?;
                if !i.no_checksums() {
                    self.store.put_csums(at, part)?;
                }
                i.add_bytes(len as i64);
                done += len as usize;
            }
            self.save(i)?;
        }
        Ok(())
    }

    fn entry(&mut self, i: Inode, name: &str) -> Result<Entry> {
        let kind = match i.mode() & S_IFMT {
            S_IFREG => FileKind::File,
            S_IFDIR => FileKind::Dir,
            S_IFLNK => FileKind::Symlink,
            _ => FileKind::File, // devices and pipes; `file` refuses their contents
        };
        let target = if kind == FileKind::Symlink {
            let mut b = vec![0u8; i.size().min(SECTOR) as usize];
            self.read_file(&i, 0, &mut b)?;
            Some(String::from_utf8_lossy(&b).into_owned())
        } else {
            None
        };
        let size = if kind == FileKind::Dir { 0 } else { i.size() };
        Ok(Entry { name: name.into(), kind, size, mtime: le64(&i.raw, 136), mode: i.mode() & 0o7777, uid: le32(&i.raw, 44), gid: le32(&i.raw, 48), target, id: i.ino })
    }
    /// The entries of a directory: inodes with their names.
    fn list(&mut self, path: &str) -> Result<Vec<(Inode, String)>> {
        let i = self.at(path)?;
        if !i.is(S_IFDIR) {
            return Err(Error::NotDir);
        }
        let mut out = Vec::new();
        for (_, d) in self.store.range(FS, Key::new(i.ino, DIR_INDEX_KEY, 0), Key::new(i.ino, DIR_INDEX_KEY, u64::MAX))? {
            for (loc, _, name, _) in parse_dir_items(&d)? {
                if loc.ty == INODE_ITEM_KEY {
                    out.push((self.inode(loc.objectid)?, String::from_utf8_lossy(&name).into_owned()));
                }
            }
        }
        Ok(out)
    }
    /// Changes an inode's record in place.
    fn modify(&mut self, path: &str, f: impl FnOnce(&Self, &mut Inode)) -> Result<()> {
        self.at(path)?;
        self.begin(None)?;
        let mut i = self.at(path)?;
        f(self, &mut i);
        let r = self.save(i);
        self.done(r)
    }
    fn move_entry(&mut self, from: &str, to: &str) -> Result<()> {
        let i = self.at(from)?;
        let (old_dir, old_name) = split(from);
        let (new_dir, new_name) = split(to);
        if from == to {
            return Ok(());
        }
        if old_name.is_empty() || new_name.is_empty() || new_name.len() > 255 || to.strip_prefix(from).is_some_and(|r| r.starts_with('/')) {
            return Err(Error::Invalid("name"));
        }
        let dir = i.is(S_IFDIR);
        let old_dir = self.at(old_dir)?.ino;
        let new = self.at(new_dir)?;
        if !new.is(S_IFDIR) {
            return Err(Error::NotDir);
        }
        let there = match self.name(new.ino, new_name)? {
            Some(n) => Some(self.inode(n)?),
            None => None,
        };
        if let Some(t) = &there {
            if t.ino == i.ino {
                return Ok(());
            }
            match (t.is(S_IFDIR), dir) {
                (true, false) => return Err(Error::IsDir),
                (false, true) => return Err(Error::NotDir),
                (true, true) if !self.is_empty(t.ino)? => return Err(Error::NotEmpty),
                _ => {}
            }
        }
        if !self.has_room(Key::new(new.ino, DIR_ITEM_KEY, name_hash(new_name.as_bytes())))? || !self.has_room(Key::new(i.ino, INODE_REF_KEY, new.ino))? {
            return Err(Error::NoSpace);
        }
        self.begin(None)?;
        let r = (|| {
            if let Some(t) = there {
                self.unlink(new.ino, new_name, t.ino)?;
            }
            self.leave(old_dir, old_name, i.ino)?;
            let new = self.inode(new.ino)?; // its size may have changed just now
            self.enter(new, new_name, i.ino, kind_of(&i))?;
            let mut i = self.inode(i.ino)?;
            self.stamp(&mut i, false);
            self.save(i)
        })();
        self.done(r)
    }
    fn add_link(&mut self, from: &str, to: &str) -> Result<()> {
        let i = self.file(from)?;
        let (dir, name) = self.place(to)?;
        if !self.has_room(Key::new(i.ino, INODE_REF_KEY, dir.ino))? || !self.has_room(Key::new(dir.ino, DIR_ITEM_KEY, name_hash(name.as_bytes())))? {
            return Err(Error::Unsupported("more names")); // the caller copies
        }
        self.begin(Some(0))?;
        let r = (|| {
            self.enter(dir, name, i.ino, FT_REG_FILE)?;
            let mut i = self.inode(i.ino)?;
            let n = i.links() + 1;
            put32(&mut i.raw, 40, n);
            self.stamp(&mut i, false);
            self.save(i)
        })();
        self.done(r)
    }
}

fn kind_of(i: &Inode) -> u8 {
    match i.mode() & S_IFMT {
        S_IFDIR => FT_DIR,
        S_IFLNK => FT_SYMLINK,
        S_IFCHR => FT_CHRDEV,
        0o060000 => FT_BLKDEV,
        0o010000 => FT_FIFO,
        0o140000 => FT_SOCK,
        _ => FT_REG_FILE,
    }
}
fn dir_item(to: Key, gen: u64, name: &[u8], value: &[u8], kind: u8) -> Vec<u8> {
    let mut d = vec![0u8; 30];
    to.write(&mut d);
    put64(&mut d, 17, gen);
    put16(&mut d, 25, value.len() as u16);
    put16(&mut d, 27, name.len() as u16);
    d[29] = kind;
    d.extend_from_slice(name);
    d.extend_from_slice(value);
    d
}
/// A file extent of plain data; at address 0 a hole.
fn extent_item(gen: u64, at: u64, len: u64) -> Vec<u8> {
    let mut d = vec![0u8; 53];
    put64(&mut d, 0, gen);
    put64(&mut d, 8, len);
    d[20] = FILE_EXTENT_REG;
    put64(&mut d, 21, at);
    put64(&mut d, 29, if at == 0 { 0 } else { len });
    put64(&mut d, 45, len);
    d
}

fn vfs<T>(r: Result<T>) -> core::result::Result<T, VfsError> {
    r.map_err(|e| {
        VfsError::Fs(match e {
            Error::NotFound => FsError::NotFound,
            Error::NotDir => FsError::NotDir,
            Error::IsDir => FsError::IsDir,
            Error::Exists => FsError::Exists,
            Error::NotEmpty => FsError::NotEmpty,
            Error::NoSpace | Error::QuotaExceeded => FsError::NoSpace,
            Error::ReadOnly => FsError::ReadOnly,
            Error::Invalid(_) => FsError::InvalidName,
            Error::Unsupported(_) => return VfsError::Unsupported,
            Error::Corrupt(_) | Error::Csum => FsError::Corrupt,
            _ => FsError::Io,
        })
    })
}

impl<D: Dev> FileSystem for BtrfsFs<D> {
    fn stat(&mut self, path: &str) -> core::result::Result<Entry, VfsError> {
        let r = self.at(path).and_then(|i| self.entry(i, split(path).1));
        vfs(r)
    }
    fn read_dir(&mut self, path: &str) -> core::result::Result<Vec<Entry>, VfsError> {
        let l = vfs(self.list(path))?;
        l.into_iter().filter(|(i, _)| !i.is_whiteout()).map(|(i, n)| vfs(self.entry(i, &n))).collect()
    }
    fn read(&mut self, path: &str, offset: u64, buf: &mut [u8]) -> core::result::Result<usize, VfsError> {
        let r = self.file(path).and_then(|i| self.read_file(&i, offset, buf));
        vfs(r)
    }
    fn write(&mut self, path: &str, offset: u64, data: &[u8]) -> core::result::Result<(), VfsError> {
        offset.checked_add(data.len() as u64).filter(|e| *e < 1 << 60).ok_or(VfsError::Fs(FsError::NoSpace))?;
        let mut done = 0;
        // In pieces, so that a write of any size fits in memory.
        loop {
            let part = &data[done..data.len().min(done + (16 << 20))];
            vfs(self.file(path))?;
            vfs(self.begin(Some(part.len() as u64 / SECTOR + 2)))?;
            let i = vfs(self.file(path))?;
            if part.is_empty() {
                return Ok(());
            }
            let from = offset + done as u64;
            let inline = vfs(self.prepare(&i, [from, from + part.len() as u64]))?;
            let r = self.write_file(i, inline, from, part);
            vfs(self.done(r))?;
            done += part.len();
            if done == data.len() {
                return Ok(());
            }
        }
    }
    fn create_file(&mut self, path: &str) -> core::result::Result<(), VfsError> {
        match self.at(path) {
            Ok(_) => self.truncate(path, 0),
            Err(_) => vfs(self.create(path, S_IFREG | 0o644, &[])),
        }
    }
    fn truncate(&mut self, path: &str, len: u64) -> core::result::Result<(), VfsError> {
        if len >= 1 << 60 {
            return Err(VfsError::Fs(FsError::NoSpace));
        }
        vfs(self.file(path))?;
        // Emptying a file must work on a full volume.
        vfs(self.begin(if len == 0 { None } else { Some(2) }))?;
        let i = vfs(self.file(path))?;
        let inline = vfs(self.prepare(&i, [len, len]))?;
        let r = self.resize(i, inline, len);
        vfs(self.done(r))
    }
    fn mkdir(&mut self, path: &str, mode: u32) -> core::result::Result<(), VfsError> {
        vfs(self.create(path, S_IFDIR | mode & 0o7777, &[]))
    }
    fn remove(&mut self, path: &str, directory: bool) -> core::result::Result<(), VfsError> {
        if path == "/" {
            return Err(VfsError::Busy);
        }
        vfs(self.delete(path, directory, false))
    }
    fn symlink(&mut self, target: &str, path: &str) -> core::result::Result<(), VfsError> {
        if target.is_empty() || target.len() > 4000 {
            return Err(VfsError::Fs(FsError::InvalidName));
        }
        vfs(self.create(path, S_IFLNK | 0o777, target.as_bytes()))
    }
    fn rename(&mut self, from: &str, to: &str) -> core::result::Result<(), VfsError> {
        vfs(self.move_entry(from, to))
    }
    fn link(&mut self, from: &str, to: &str) -> core::result::Result<(), VfsError> {
        vfs(self.add_link(from, to))
    }
    fn chmod(&mut self, path: &str, mode: u32) -> core::result::Result<(), VfsError> {
        if vfs(self.at(path))?.is(S_IFLNK) {
            return Err(VfsError::Unsupported); // links have no mode of their own
        }
        vfs(self.modify(path, |fs, i| {
            let m = i.mode() & S_IFMT | mode & 0o7777;
            put32(&mut i.raw, 52, m);
            fs.stamp(i, false);
        }))
    }
    fn set_mtime(&mut self, path: &str, secs: u64) -> core::result::Result<(), VfsError> {
        vfs(self.modify(path, |fs, i| {
            fs.stamp(i, true);
            put64(&mut i.raw, 136, secs);
        }))
    }
    fn set_now(&mut self, secs: u64) {
        self.now = secs;
    }
    fn space(&mut self) -> Option<Space> {
        let waiting = self.pages.len() as u64 * SECTOR;
        Some(Space { total: self.store.vol.sb.total_bytes, free: self.store.data_now().saturating_sub(waiting) })
    }
    fn flush(&mut self) -> core::result::Result<(), VfsError> {
        vfs(self.commit())
    }
    fn flush_begin(&mut self) -> core::result::Result<Option<Flush>, VfsError> {
        vfs(self.begin_commit())
    }
    fn flush_end(&mut self) -> core::result::Result<(), VfsError> {
        vfs(self.settle())
    }
    fn behind(&self) -> bool {
        self.store.waiting_bytes() + self.pages.len() * SECTOR as usize > MAX_WAITING / 4 || self.store.changed_blocks() > MAX_BLOCKS / 2
    }
    fn is_read_only(&self) -> bool {
        self.store.read_only.is_some()
    }
}

impl<D: Dev> UpperFs for BtrfsFs<D> {
    fn is_whiteout(&mut self, path: &str) -> core::result::Result<bool, VfsError> {
        match self.find(path) {
            Ok(i) => Ok(i.is_whiteout()),
            Err(Error::NotFound | Error::NotDir) => Ok(false),
            Err(e) => vfs(Err(e)),
        }
    }
    fn whiteouts(&mut self, dir: &str) -> core::result::Result<Vec<String>, VfsError> {
        Ok(vfs(self.list(dir))?.into_iter().filter(|(i, _)| i.is_whiteout()).map(|(_, n)| n).collect())
    }
    fn set_whiteout(&mut self, path: &str, on: bool) -> core::result::Result<(), VfsError> {
        vfs(if on { self.create(path, S_IFCHR, &[]) } else { self.delete(path, false, true) })
    }
    fn is_opaque(&mut self, dir: &str) -> core::result::Result<bool, VfsError> {
        let r = self.at(dir).and_then(|i| self.store.get(FS, Key::new(i.ino, XATTR_ITEM_KEY, name_hash(OPAQUE))));
        let items = vfs(r.and_then(|d| parse_dir_items(&d.unwrap_or_default())))?;
        Ok(items.iter().any(|i| i.2 == OPAQUE && i.3 == b"y"))
    }
    fn set_opaque(&mut self, dir: &str) -> core::result::Result<(), VfsError> {
        if self.is_opaque(dir)? {
            return Ok(());
        }
        let i = vfs(self.at(dir))?;
        vfs(self.begin(None))?;
        let item = dir_item(Key::min(0), self.store.gen, OPAQUE, b"y", FT_XATTR);
        let r = self.add_named(Key::new(i.ino, XATTR_ITEM_KEY, name_hash(OPAQUE)), &item).and_then(|()| self.save(i));
        vfs(self.done(r))
    }
}
