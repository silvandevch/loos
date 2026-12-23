//! The RAM file system: the boot image, scratch directories, and the writable layer of a live system.
use crate::overlay::UpperFs;
use crate::{FileSystem, Space, VfsError};
use alloc::borrow::Cow;
use alloc::collections::{BTreeMap, BTreeSet};
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use loos_fs::{Entry, FileKind, FsError};

type Result<T> = core::result::Result<T, VfsError>;

enum Node {
    /// Contents: owned, or borrowed from the boot image (copied on the first write).
    File(Cow<'static, [u8]>),
    Dir,
    Link(String),
}

struct Ent {
    node: Node,
    mode: u32,
    ino: u64,
    /// Modification time (Unix seconds): from the archive, then whenever the entry changes. Programs key
    /// caches on it (Wine's font cache): a constant time made every process rebuild them.
    mtime: u64,
}

/// Time of entries made before the clock is known.
const EPOCH_DEFAULT: u64 = 1_700_000_000;
/// Largest file.
const MAX_FILE: u64 = 1 << 30;

/// In-memory filesystem. Paths are absolute and normalized.
pub struct RamFs {
    ents: BTreeMap<String, Ent>,
    /// Names deleted from a lower layer, and directories that hide the lower one (see [`UpperFs`]).
    whiteouts: BTreeSet<String>,
    opaque: BTreeSet<String>,
    next_ino: u64,
    now: u64,
    generation: u64,
    memory: Option<fn() -> Space>,
}

impl Default for RamFs {
    fn default() -> Self {
        Self::new()
    }
}

fn parent(p: &str) -> &str {
    match p.rfind('/') {
        Some(0) | None => "/",
        Some(i) => &p[..i],
    }
}
/// The prefix of everything below directory `p`.
fn below(p: &str) -> String {
    if p == "/" { "/".into() } else { format!("{p}/") }
}
fn missing<T>() -> Result<T> {
    Err(VfsError::Fs(FsError::NotFound))
}

impl Ent {
    fn kind(&self) -> FileKind {
        match self.node {
            Node::File(_) => FileKind::File,
            Node::Dir => FileKind::Dir,
            Node::Link(_) => FileKind::Symlink,
        }
    }
    fn entry(&self, name: &str) -> Entry {
        let (size, target) = match &self.node {
            Node::File(d) => (d.len() as u64, None),
            Node::Dir => (0, None),
            Node::Link(t) => (t.len() as u64, Some(t.clone())),
        };
        Entry { name: name.into(), kind: self.kind(), size, mtime: self.mtime, mode: self.mode, uid: 0, gid: 0, target, id: self.ino }
    }
}

impl RamFs {
    /// New fs containing `/`.
    pub fn new() -> Self {
        Self::with_first_inode(1)
    }
    /// New fs whose inode numbers start at `first`, so that several can share one tree without two files looking the same.
    pub fn with_first_inode(first: u64) -> Self {
        let mut ents = BTreeMap::new();
        ents.insert("/".to_string(), Ent { node: Node::Dir, mode: 0o755, ino: first, mtime: EPOCH_DEFAULT });
        Self { ents, whiteouts: BTreeSet::new(), opaque: BTreeSet::new(), next_ino: first + 1, now: EPOCH_DEFAULT, generation: 0, memory: None }
    }
    fn insert(&mut self, p: &str, node: Node, mode: u32) {
        let ino = self.next_ino;
        self.next_ino += 1;
        self.ents.insert(p.to_string(), Ent { node, mode, ino, mtime: self.now });
        self.generation += 1;
    }
    fn add(&mut self, p: &str, node: Node, mode: u32) {
        let (mut cur, mut absent) = (parent(p), Vec::new());
        while !self.ents.contains_key(cur) {
            absent.push(cur);
            cur = parent(cur);
        }
        for d in absent.into_iter().rev() {
            self.insert(d, Node::Dir, 0o755);
        }
        self.insert(p, node, mode);
    }
    fn get(&self, p: &str) -> Result<&Ent> {
        self.ents.get(p).ok_or(VfsError::Fs(FsError::NotFound))
    }
    fn change(&mut self, p: &str) -> Result<&mut Ent> {
        self.generation += 1;
        self.ents.get_mut(p).ok_or(VfsError::Fs(FsError::NotFound))
    }
    /// A regular file about to change: stamped with the current time.
    fn change_file(&mut self, p: &str) -> Result<&mut Vec<u8>> {
        let now = self.now;
        let e = self.change(p)?;
        match &mut e.node {
            Node::File(d) => {
                e.mtime = now;
                Ok(d.to_mut())
            }
            Node::Dir => Err(VfsError::Fs(FsError::IsDir)),
            Node::Link(_) => Err(VfsError::Fs(FsError::InvalidName)),
        }
    }
    /// Whether a new entry may be made at `p`.
    fn check_new(&self, p: &str) -> Result<()> {
        if self.ents.contains_key(p) {
            return Err(VfsError::Fs(FsError::Exists));
        }
        match self.get(parent(p))?.node {
            Node::Dir => Ok(()),
            _ => Err(VfsError::Fs(FsError::NotDir)),
        }
    }
    fn has_children(&self, p: &str) -> bool {
        let pre = below(p);
        self.ents.range(pre.clone()..).find(|(k, _)| **k != pre).is_some_and(|(k, _)| k.starts_with(&pre))
    }
    /// Counts changes.
    pub fn generation(&self) -> u64 {
        self.generation
    }
    /// Says how to ask for the size of the memory the files live in.
    pub fn set_memory(&mut self, ask: fn() -> Space) {
        self.memory = Some(ask);
    }
    /// Moves everything below `dir` to a file system of its own (to mount there); `dir` stays, empty.
    pub fn split_off(&mut self, dir: &str, first_inode: u64) -> RamFs {
        let mut out = RamFs::with_first_inode(first_inode);
        if let (Some(from), Some(root)) = (self.ents.get(dir), out.ents.get_mut("/")) {
            root.mode = from.mode;
        }
        let pre = below(dir);
        let keys: Vec<String> = self.ents.range(pre.clone()..).take_while(|(k, _)| k.starts_with(&pre)).map(|(k, _)| k.clone()).collect();
        for k in keys {
            if let Some(mut e) = self.ents.remove(&k) {
                e.ino = out.next_ino;
                out.next_ino += 1;
                out.ents.insert(k[pre.len() - 1..].to_string(), e);
            }
        }
        out
    }
    /// Add (or replace) a file, creating parent directories.
    pub fn add_file(&mut self, path: &str, data: &[u8], mode: u32) {
        self.add(path, Node::File(Cow::Owned(data.to_vec())), mode);
    }
    /// Add a symlink.
    pub fn add_symlink(&mut self, path: &str, target: &str) {
        self.add(path, Node::Link(target.to_string()), 0o777);
    }
    /// Add a directory.
    pub fn add_dir(&mut self, path: &str) {
        self.add(path, Node::Dir, 0o755);
    }
    /// Every regular file as `(absolute path, contents)`.
    pub fn files(&self) -> impl Iterator<Item = (&str, &[u8])> {
        self.ents.iter().filter_map(|(p, e)| match &e.node {
            Node::File(d) => Some((p.as_str(), &d[..])),
            _ => None,
        })
    }
    /// Whole-file read helper.
    pub fn file(&self, path: &str) -> Option<&[u8]> {
        match &self.ents.get(path)?.node {
            Node::File(d) => Some(d),
            _ => None,
        }
    }
    /// Everything but `/` in path order, parents first: path, entry and contents.
    pub(crate) fn entries(&self) -> impl Iterator<Item = (&str, Entry, &[u8])> {
        self.ents.iter().filter(|(p, _)| *p != "/").map(|(p, e)| {
            let data = match &e.node {
                Node::File(d) => &d[..],
                Node::Link(t) => t.as_bytes(),
                Node::Dir => &[],
            };
            (p.as_str(), e.entry(""), data)
        })
    }
    pub(crate) fn whiteout_paths(&self) -> impl Iterator<Item = &str> {
        self.whiteouts.iter().map(String::as_str)
    }

    /// Populate from a ustar archive (initrd rootfs). Returns the number of entries added.
    /// Unknown entry types are skipped; malformed headers end the archive.
    pub fn load_tar(&mut self, tar: &[u8]) -> usize {
        self.load_tar_with(tar, |a, b| Cow::Owned(tar[a..b].to_vec()))
    }

    /// [`Self::load_tar`] for an archive that stays in memory for good (the boot module): file
    /// contents are not copied, only borrowed until something writes to them.
    pub fn load_tar_static(&mut self, tar: &'static [u8]) -> usize {
        self.load_tar_with(tar, |a, b| Cow::Borrowed(&tar[a..b]))
    }

    fn load_tar_with(&mut self, tar: &[u8], keep: impl Fn(usize, usize) -> Cow<'static, [u8]>) -> usize {
        let mut off = 0;
        let mut n = 0;
        while off + 512 <= tar.len() {
            let h = &tar[off..off + 512];
            if h.iter().all(|&b| b == 0) {
                break;
            }
            let cstr = |a: usize, b: usize| {
                let f = &h[a..b];
                let e = f.iter().position(|&c| c == 0).unwrap_or(f.len());
                String::from_utf8_lossy(&f[..e]).into_owned()
            };
            let oct = |a: usize, b: usize| u64::from_str_radix(cstr(a, b).trim(), 8).ok();
            let (Some(size), Some(mode)) = (oct(124, 136), oct(100, 108)) else { break };
            let prefix = cstr(345, 500);
            let name = if prefix.is_empty() { cstr(0, 100) } else { format!("{prefix}/{}", cstr(0, 100)) };
            let Ok(path) = crate::normalize_absolute(&format!("/{name}")) else { break };
            let mtime = oct(136, 148).unwrap_or(EPOCH_DEFAULT);
            let body = off + 512;
            let Some(end) = body.checked_add(size as usize).filter(|&e| e <= tar.len()) else { break };
            let node = match h[156] {
                b'0' | 0 => Some((Node::File(keep(body, end)), (mode & 0o7777) as u32)),
                b'5' => Some((Node::Dir, 0o755)),
                b'2' => Some((Node::Link(cstr(157, 257)), 0o777)),
                _ => None,
            };
            if let Some((node, mode)) = node {
                self.add(&path, node, mode);
                n += 1;
            }
            if let Some(e) = self.ents.get_mut(&path) {
                e.mtime = mtime;
            }
            off = body + (size as usize).div_ceil(512) * 512;
        }
        n
    }
}

impl FileSystem for RamFs {
    fn stat(&mut self, path: &str) -> Result<Entry> {
        Ok(self.get(path)?.entry(path.rsplit('/').next().unwrap_or("")))
    }
    fn read_dir(&mut self, path: &str) -> Result<Vec<Entry>> {
        if !matches!(self.get(path)?.node, Node::Dir) {
            return Err(VfsError::Fs(FsError::NotDir));
        }
        let pre = below(path);
        let mut out = Vec::new();
        let mut from = pre.clone();
        // Subtrees are jumped over: '0' follows '/', so `name0` is past everything below `name/`.
        while let Some((k, e)) = self.ents.range(from.clone()..).next().filter(|(k, _)| k.starts_with(&pre)) {
            let name = &k[pre.len()..];
            match name.find('/') {
                Some(i) => from = format!("{pre}{}0", &name[..i]),
                None => {
                    if !name.is_empty() {
                        out.push(e.entry(name));
                    }
                    from = format!("{k}\0");
                }
            }
        }
        Ok(out)
    }
    fn read(&mut self, path: &str, offset: u64, buf: &mut [u8]) -> Result<usize> {
        match &self.get(path)?.node {
            Node::File(d) => {
                let off = offset.min(d.len() as u64) as usize;
                let n = buf.len().min(d.len() - off);
                buf[..n].copy_from_slice(&d[off..off + n]);
                Ok(n)
            }
            Node::Dir => Err(VfsError::Fs(FsError::IsDir)),
            Node::Link(_) => Err(VfsError::Fs(FsError::InvalidName)),
        }
    }
    fn write(&mut self, path: &str, offset: u64, data: &[u8]) -> Result<()> {
        let end = offset.checked_add(data.len() as u64).filter(|&e| e <= MAX_FILE).ok_or(VfsError::Fs(FsError::NoSpace))? as usize;
        if data.is_empty() {
            return self.read(path, 0, &mut []).map(drop); // no change, but the same errors
        }
        let d = self.change_file(path)?;
        if d.len() < end {
            d.try_reserve(end - d.len()).map_err(|_| VfsError::Fs(FsError::NoSpace))?;
            d.resize(end, 0);
        }
        d[offset as usize..end].copy_from_slice(data);
        Ok(())
    }
    fn create_file(&mut self, path: &str) -> Result<()> {
        if self.ents.contains_key(path) {
            self.change_file(path)?.clear();
            return Ok(());
        }
        self.check_new(path)?;
        self.insert(path, Node::File(Cow::Owned(Vec::new())), 0o644);
        Ok(())
    }
    fn truncate(&mut self, path: &str, len: u64) -> Result<()> {
        if len > MAX_FILE {
            return Err(VfsError::Fs(FsError::NoSpace));
        }
        let d = self.change_file(path)?;
        d.try_reserve((len as usize).saturating_sub(d.len())).map_err(|_| VfsError::Fs(FsError::NoSpace))?;
        d.resize(len as usize, 0);
        Ok(())
    }
    fn mkdir(&mut self, path: &str, mode: u32) -> Result<()> {
        self.check_new(path)?;
        self.insert(path, Node::Dir, mode & 0o7777);
        Ok(())
    }
    fn remove(&mut self, path: &str, directory: bool) -> Result<()> {
        match (&self.get(path)?.node, directory) {
            (Node::Dir, false) => return Err(VfsError::Fs(FsError::IsDir)),
            (Node::Dir, true) if path == "/" => return Err(VfsError::Busy),
            (Node::Dir, true) if self.has_children(path) => return Err(VfsError::Fs(FsError::NotEmpty)),
            (Node::Dir, true) | (_, false) => {}
            (_, true) => return Err(VfsError::Fs(FsError::NotDir)),
        }
        self.ents.remove(path);
        self.opaque.remove(path);
        self.generation += 1;
        Ok(())
    }
    fn symlink(&mut self, target: &str, path: &str) -> Result<()> {
        self.check_new(path)?;
        self.insert(path, Node::Link(target.into()), 0o777);
        Ok(())
    }
    fn rename(&mut self, from: &str, to: &str) -> Result<()> {
        let dir = matches!(self.get(from)?.node, Node::Dir);
        if from == to {
            return Ok(());
        }
        let pre = below(from);
        if to.starts_with(&pre) {
            return Err(VfsError::Fs(FsError::InvalidName));
        }
        match self.ents.get(to) {
            Some(_) => self.remove(to, dir)?,
            None => self.check_new(to)?,
        }
        let moved: Vec<String> = self.ents.range(pre.clone()..).take_while(|(k, _)| k.starts_with(&pre)).map(|(k, _)| k.clone()).collect();
        for k in core::iter::once(from.to_string()).chain(moved) {
            if let Some(e) = self.ents.remove(&k) {
                self.ents.insert(format!("{to}{}", &k[from.len()..]), e);
            }
        }
        for set in [&mut self.whiteouts, &mut self.opaque] {
            let moved: Vec<String> = set.iter().filter(|k| *k == from || k.starts_with(&pre)).cloned().collect();
            for k in moved {
                set.remove(&k);
                set.insert(format!("{to}{}", &k[from.len()..]));
            }
        }
        self.generation += 1;
        Ok(())
    }
    /// A snapshot copy that shares boot-image contents, so linking a large file from the initrd costs nothing.
    fn link(&mut self, from: &str, to: &str) -> Result<()> {
        let e = self.get(from)?;
        let Node::File(d) = &e.node else { return Err(VfsError::Unsupported) };
        let (node, mode) = (Node::File(d.clone()), e.mode);
        self.check_new(to)?;
        self.insert(to, node, mode);
        Ok(())
    }
    fn chmod(&mut self, path: &str, mode: u32) -> Result<()> {
        let e = self.change(path)?;
        if matches!(e.node, Node::Link(_)) {
            return Err(VfsError::Unsupported); // links have no mode of their own
        }
        e.mode = mode & 0o7777;
        Ok(())
    }
    fn set_mtime(&mut self, path: &str, secs: u64) -> Result<()> {
        self.change(path)?.mtime = secs;
        Ok(())
    }
    fn set_now(&mut self, secs: u64) {
        self.now = secs;
    }
    fn space(&mut self) -> Option<Space> {
        self.memory.map(|ask| ask())
    }
}

impl UpperFs for RamFs {
    fn is_whiteout(&mut self, path: &str) -> Result<bool> {
        Ok(self.whiteouts.contains(path))
    }
    fn whiteouts(&mut self, dir: &str) -> Result<Vec<String>> {
        let pre = below(dir);
        Ok(self.whiteouts.range(pre.clone()..).take_while(|k| k.starts_with(&pre)).map(|k| &k[pre.len()..]).filter(|n| !n.contains('/')).map(String::from).collect())
    }
    fn set_whiteout(&mut self, path: &str, on: bool) -> Result<()> {
        if on {
            self.check_new(path)?;
            self.whiteouts.insert(path.into());
        } else if !self.whiteouts.remove(path) {
            return missing();
        }
        self.generation += 1;
        Ok(())
    }
    fn is_opaque(&mut self, dir: &str) -> Result<bool> {
        Ok(self.opaque.contains(dir))
    }
    fn set_opaque(&mut self, dir: &str) -> Result<()> {
        self.get(dir)?;
        self.opaque.insert(dir.into());
        self.generation += 1;
        Ok(())
    }
}
