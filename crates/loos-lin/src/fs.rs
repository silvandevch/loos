//! Linux view of the filesystem. `LinFs` is implemented over the LoOS VFS/btrfs
//! (`\Lin` root); `MemFs` is the in-memory implementation used by tests and the
//! initial ramdisk.

#[allow(unused_imports)]
use alloc::borrow::Cow;
use alloc::{boxed::Box, format, string::{String, ToString}, vec, vec::Vec};
use crate::errno::*;
use alloc::collections::BTreeMap;

/// File kind.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// Regular file.
    File,
    /// Directory.
    Dir,
    /// Symlink.
    Symlink,
    /// Character device (virtual /dev nodes).
    Char,
    /// Pipe.
    Fifo,
    /// Local socket bound to a path (lives in the socket table, not in the backend).
    Socket,
}

/// `stat` result.
#[derive(Clone, Copy, Debug)]
pub struct Stat {
    /// Inode number.
    pub ino: u64,
    /// Kind.
    pub kind: Kind,
    /// Permission bits.
    pub mode: u32,
    /// Size in bytes.
    pub size: u64,
    /// Link count.
    pub nlink: u64,
    /// Owner.
    pub uid: u32,
    /// Group.
    pub gid: u32,
    /// Modification time (seconds).
    pub mtime: i64,
    /// Device number of a device node (`makedev(major, minor)`), 0 otherwise. Programs tell devices apart by
    /// it: Wine compares stderr with /dev/null and turns all its logging off when they look the same.
    pub rdev: u64,
}

/// `makedev(major, minor)` in the encoding glibc and the kernel use for `st_rdev`.
pub const fn makedev(major: u64, minor: u64) -> u64 {
    (minor & 0xff) | (major & 0xfff) << 8 | (minor & !0xff) << 12 | (major & !0xfff) << 32
}

impl Stat {
    /// st_mode including S_IFMT.
    pub fn st_mode(&self) -> u32 {
        let t = match self.kind {
            Kind::File => 0o100000,
            Kind::Dir => 0o040000,
            Kind::Symlink => 0o120000,
            Kind::Char => 0o020000,
            Kind::Fifo => 0o010000,
            Kind::Socket => 0o140000,
        };
        t | (self.mode & 0o7777)
    }
}

/// Directory entry.
#[derive(Clone, Debug)]
pub struct DirEnt {
    /// Name.
    pub name: String,
    /// Inode.
    pub ino: u64,
    /// Kind.
    pub kind: Kind,
}

/// Filesystem operations needed by the Linux layer. Paths are absolute, normalised, with no
/// symlink components except possibly the last (resolution is done by [`resolve`]).
pub trait LinFs {
    /// `lstat`.
    fn lstat(&mut self, path: &str) -> Result<Stat, i64>;
    /// Read file bytes.
    fn read(&mut self, path: &str, off: u64, buf: &mut [u8]) -> Result<usize, i64>;
    /// Write file bytes (extends, zero-filling holes).
    fn write(&mut self, path: &str, off: u64, data: &[u8]) -> Result<usize, i64>;
    /// Create a regular file (fails with `EEXIST`).
    fn create(&mut self, path: &str, mode: u32) -> Result<(), i64>;
    /// Truncate to `len`.
    fn truncate(&mut self, path: &str, len: u64) -> Result<(), i64>;
    /// `mkdir`.
    fn mkdir(&mut self, path: &str, mode: u32) -> Result<(), i64>;
    /// `unlink` / `rmdir`.
    fn remove(&mut self, path: &str, dir: bool) -> Result<(), i64>;
    /// `rename`.
    fn rename(&mut self, from: &str, to: &str) -> Result<(), i64>;
    /// `readlink`.
    fn readlink(&mut self, path: &str) -> Result<String, i64>;
    /// `symlink`.
    fn symlink(&mut self, target: &str, path: &str) -> Result<(), i64>;
    /// Directory listing (without `.` / `..`).
    fn list(&mut self, path: &str) -> Result<Vec<DirEnt>, i64>;
    /// The current wall-clock time (Unix seconds), stamped on files as they change. Backends that keep
    /// their own times ignore it.
    fn set_now(&mut self, _secs: i64) {}
    /// `chmod`: set the permission bits (`mode & 0o7777`). Backends without Unix modes accept and ignore it.
    fn chmod(&mut self, path: &str, mode: u32) -> Result<(), i64> {
        self.lstat(path).map(|_| ())
    }
    /// `link`: the backends store files by path, so a hard link is a snapshot copy (enough for the
    /// create-then-link-into-place pattern of sem_open/lockfiles; later writes are not shared).
    fn link(&mut self, from: &str, to: &str) -> Result<(), i64> {
        let st = self.lstat(from)?;
        if st.kind == Kind::Dir {
            return Err(crate::errno::EPERM);
        }
        if self.lstat(to).is_ok() {
            return Err(crate::errno::EEXIST);
        }
        let mut data = alloc::vec![0u8; st.size as usize];
        let n = self.read(from, 0, &mut data)?;
        self.create(to, st.mode)?;
        self.write(to, 0, &data[..n])?;
        Ok(())
    }
}

/// Normalise `path` against `cwd` (handles `.`/`..`/repeated slashes); never escapes `/`.
pub fn normalize(cwd: &str, path: &str) -> String {
    let mut parts: Vec<&str> = Vec::new();
    let full = if path.starts_with('/') { path.to_string() } else { format!("{cwd}/{path}") };
    for c in full.split('/') {
        match c {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            c => parts.push(c),
        }
    }
    format!("/{}", parts.join("/"))
}

/// Resolve symlinks (up to 40 hops) in every component; `follow_last` controls the final one.
pub fn resolve(fs: &mut dyn LinFs, cwd: &str, path: &str, follow_last: bool) -> Result<String, i64> {
    if path.is_empty() {
        return Err(ENOENT);
    }
    if path.len() > 4096 {
        return Err(ENAMETOOLONG);
    }
    let mut hops = 0;
    let mut pending: Vec<String> = normalize_keep(cwd, path);
    let mut cur: Vec<String> = Vec::new();
    pending.reverse();
    while let Some(c) = pending.pop() {
        match c.as_str() {
            "" | "." => continue,
            ".." => {
                cur.pop();
                continue;
            }
            _ => {}
        }
        cur.push(c);
        let p = format!("/{}", cur.join("/"));
        let last = pending.iter().all(|x| x.is_empty() || x == ".");
        if last && !follow_last {
            break;
        }
        match fs.lstat(&p) {
            Ok(st) if st.kind == Kind::Symlink => {
                hops += 1;
                if hops > 40 {
                    return Err(ELOOP);
                }
                let t = fs.readlink(&p)?;
                cur.pop();
                if t.starts_with('/') {
                    cur.clear();
                }
                let mut comps: Vec<String> = t.split('/').map(String::from).collect();
                comps.reverse();
                pending.extend(comps);
            }
            Ok(_) => {}
            Err(e) if e == ENOENT && last => {}
            Err(e) => return Err(e),
        }
    }
    Ok(format!("/{}", cur.join("/")))
}

fn normalize_keep(cwd: &str, path: &str) -> Vec<String> {
    let full = if path.starts_with('/') { path.to_string() } else { format!("{cwd}/{path}") };
    full.split('/').map(String::from).collect()
}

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
    /// Differs from the boot image, so a snapshot has to carry it.
    changed: bool,
    /// Modification time (Unix seconds): from the archive, then whenever the entry changes. Programs key
    /// caches on it (Wine's font cache): a constant time made every process rebuild them.
    mtime: i64,
}

/// Time of entries made before the clock is known.
const EPOCH_DEFAULT: i64 = 1_700_000_000;

/// In-memory filesystem.
pub struct MemFs {
    ents: BTreeMap<String, Ent>,
    next_ino: u64,
    now: i64,
    generation: u64,
}

impl Default for MemFs {
    fn default() -> Self {
        Self::new()
    }
}

impl MemFs {
    /// New fs containing `/`.
    pub fn new() -> Self {
        let mut ents = BTreeMap::new();
        ents.insert("/".to_string(), Ent { node: Node::Dir, mode: 0o755, ino: 1, changed: false, mtime: EPOCH_DEFAULT });
        Self { ents, next_ino: 2, now: EPOCH_DEFAULT, generation: 0 }
    }
    fn parent(p: &str) -> String {
        match p.rfind('/') {
            Some(0) | None => "/".into(),
            Some(i) => p[..i].to_string(),
        }
    }
    fn add(&mut self, p: &str, node: Node, mode: u32) {
        let mut cur = Self::parent(p);
        let mut missing = Vec::new();
        while !self.ents.contains_key(&cur) {
            missing.push(cur.clone());
            cur = Self::parent(&cur);
        }
        for d in missing.into_iter().rev() {
            self.insert(&d, Node::Dir, 0o755);
        }
        self.insert(p, node, mode);
    }
    fn insert(&mut self, p: &str, node: Node, mode: u32) {
        let ino = self.next_ino;
        self.next_ino += 1;
        let mtime = self.now;
        self.ents.insert(p.to_string(), Ent { node, mode, ino, changed: true, mtime });
        self.touch(p);
    }
    fn touch(&mut self, p: &str) {
        if !volatile(p) {
            self.generation += 1;
        }
    }
    /// Takes the current contents as the boot image: snapshots carry only what changes from here on.
    pub fn mark_base(&mut self) {
        self.ents.values_mut().for_each(|e| e.changed = false);
    }
    /// Counts changes worth saving (scratch directories do not count).
    pub fn generation(&self) -> u64 {
        self.generation
    }
    fn changed(&self) -> impl Iterator<Item = (&String, &Ent)> {
        self.ents.iter().filter(|(p, e)| e.changed && !volatile(p))
    }
    /// Length of what [`Self::export`] writes.
    pub fn export_len(&self) -> u64 {
        self.changed().map(|(p, e)| (REC_HEAD + p.len() + e.node.data().len()) as u64).sum()
    }
    /// Writes every changed entry as a record stream; stops and returns false when `out` does.
    pub fn export(&self, out: &mut dyn FnMut(&[u8]) -> bool) -> bool {
        self.changed().all(|(p, e)| {
            let data = e.node.data();
            let kind = match e.node {
                Node::File(_) => 1u8,
                Node::Dir => 2,
                Node::Link(_) => 3,
            };
            let mut h = [0u8; REC_HEAD];
            h[0] = kind;
            h[1..5].copy_from_slice(&e.mode.to_le_bytes());
            h[5..13].copy_from_slice(&e.mtime.to_le_bytes());
            h[13..17].copy_from_slice(&(p.len() as u32).to_le_bytes());
            h[17..25].copy_from_slice(&(data.len() as u64).to_le_bytes());
            out(&h) && out(p.as_bytes()) && out(data)
        })
    }
    /// Applies an [`Self::export`] stream over the current contents, borrowing file data from it.
    /// Returns the number of entries, or `None` at the first malformed record.
    pub fn import(&mut self, mut data: &'static [u8]) -> Option<usize> {
        let mut n = 0;
        while !data.is_empty() {
            let h = data.get(..REC_HEAD)?;
            let mode = u32::from_le_bytes(h[1..5].try_into().ok()?);
            let mtime = i64::from_le_bytes(h[5..13].try_into().ok()?);
            let plen = u32::from_le_bytes(h[13..17].try_into().ok()?) as usize;
            let dlen = usize::try_from(u64::from_le_bytes(h[17..25].try_into().ok()?)).ok()?;
            let path = core::str::from_utf8(data.get(REC_HEAD..REC_HEAD.checked_add(plen)?)?).ok()?;
            let body = data.get(REC_HEAD + plen..(REC_HEAD + plen).checked_add(dlen)?)?;
            let node = match h[0] {
                1 => Node::File(Cow::Borrowed(body)),
                2 => Node::Dir,
                3 => Node::Link(String::from_utf8(body.to_vec()).ok()?),
                _ => return None,
            };
            if !path.starts_with('/') {
                return None;
            }
            self.add(path, node, mode);
            if let Some(e) = self.ents.get_mut(path) {
                e.mtime = mtime;
            }
            data = &data[REC_HEAD + plen + dlen..];
            n += 1;
        }
        Some(n)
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
}

impl MemFs {
    /// Populate from a ustar archive (initrd rootfs). Returns the number of entries added.
    /// Unknown entry types are skipped; malformed headers end the archive.
    pub fn load_tar(&mut self, tar: &[u8]) -> usize {
        self.load_tar_with(tar, |data| Cow::Owned(data.to_vec()))
    }

    /// [`Self::load_tar`] for an archive that stays in memory for good (the boot module): file
    /// contents are not copied, only borrowed until something writes to them.
    pub fn load_tar_static(&mut self, tar: &'static [u8]) -> usize {
        // SAFETY of the borrow: every slice handed out is a sub-slice of `tar` ('static).
        let base = tar.as_ptr() as usize;
        self.load_tar_with(tar, |data| {
            let off = data.as_ptr() as usize - base;
            Cow::Borrowed(&tar[off..off + data.len()])
        })
    }

    fn load_tar_with(&mut self, tar: &[u8], mut keep: impl FnMut(&[u8]) -> Cow<'static, [u8]>) -> usize {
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
            let path = normalize("/", &name);
            let mtime = oct(136, 148).map_or(EPOCH_DEFAULT, |t| t as i64);
            let body = off + 512;
            let Some(end) = body.checked_add(size as usize).filter(|&e| e <= tar.len()) else { break };
            match h[156] {
                b'0' | 0 => {
                    self.add(&path, Node::File(keep(&tar[body..end])), (mode & 0o7777) as u32);
                    n += 1;
                }
                b'5' => {
                    self.add_dir(&path);
                    n += 1;
                }
                b'2' => {
                    self.add_symlink(&path, &cstr(157, 257));
                    n += 1;
                }
                _ => {}
            }
            if let Some(e) = self.ents.get_mut(&path) {
                e.mtime = mtime;
            }
            off = body + (size as usize).div_ceil(512) * 512;
        }
        n
    }
}

/// Kind, mode, mtime, path length, data length.
const REC_HEAD: usize = 25;

/// Trees that only make sense while the machine is up.
fn volatile(p: &str) -> bool {
    ["/tmp", "/run", "/proc", "/dev", "/var/tmp", "/var/cache"].iter().any(|d| p.strip_prefix(d).is_some_and(|r| r.is_empty() || r.starts_with('/')))
}

impl Node {
    fn data(&self) -> &[u8] {
        match self {
            Node::File(d) => d,
            Node::Link(t) => t.as_bytes(),
            Node::Dir => &[],
        }
    }
}

/// uid and gid of the desktop user every Linux program runs as (`user` in /etc/passwd).
pub const USER_ID: u32 = 1000;

impl LinFs for MemFs {
    fn chmod(&mut self, path: &str, mode: u32) -> Result<(), i64> {
        let e = self.ents.get_mut(path).ok_or(ENOENT)?;
        e.mode = mode & 0o7777;
        e.changed = true;
        self.touch(path);
        Ok(())
    }
    fn lstat(&mut self, path: &str) -> Result<Stat, i64> {
        let e = self.ents.get(path).ok_or(ENOENT)?;
        let (kind, size) = match &e.node {
            Node::File(d) => (Kind::File, d.len() as u64),
            Node::Dir => (Kind::Dir, 4096),
            Node::Link(t) => (Kind::Symlink, t.len() as u64),
        };
        // The system belongs to root; the user's home and scratch areas to the desktop user.
        let id = if ["/home", "/tmp", "/run/user", "/dev/shm"].iter().any(|d| path == *d || path.strip_prefix(d).is_some_and(|r| r.starts_with('/'))) { USER_ID } else { 0 };
        Ok(Stat { ino: e.ino, kind, mode: e.mode, size, nlink: 1, uid: id, gid: id, mtime: e.mtime, rdev: 0 })
    }
    fn read(&mut self, path: &str, off: u64, buf: &mut [u8]) -> Result<usize, i64> {
        match &self.ents.get(path).ok_or(ENOENT)?.node {
            Node::File(d) => {
                let off = off.min(d.len() as u64) as usize;
                let n = buf.len().min(d.len() - off);
                buf[..n].copy_from_slice(&d[off..off + n]);
                Ok(n)
            }
            Node::Dir => Err(EISDIR),
            Node::Link(_) => Err(EINVAL),
        }
    }
    fn set_now(&mut self, secs: i64) {
        self.now = secs;
    }
    fn write(&mut self, path: &str, off: u64, data: &[u8]) -> Result<usize, i64> {
        let now = self.now;
        let e = self.ents.get_mut(path).ok_or(ENOENT)?;
        e.mtime = now;
        e.changed = true;
        if !volatile(path) {
            self.generation += 1;
        }
        match &mut e.node {
            Node::File(d) => {
                let end = (off as usize).checked_add(data.len()).filter(|&e| e <= 1 << 30).ok_or(EINVAL)?;
                let d = d.to_mut();
                if d.len() < end {
                    d.resize(end, 0);
                }
                d[off as usize..end].copy_from_slice(data);
                Ok(data.len())
            }
            Node::Dir => Err(EISDIR),
            Node::Link(_) => Err(EINVAL),
        }
    }
    fn create(&mut self, path: &str, mode: u32) -> Result<(), i64> {
        if self.ents.contains_key(path) {
            return Err(EEXIST);
        }
        match self.ents.get(&Self::parent(path)) {
            Some(Ent { node: Node::Dir, .. }) => {}
            Some(_) => return Err(ENOTDIR),
            None => return Err(ENOENT),
        }
        self.insert(path, Node::File(Cow::Owned(Vec::new())), mode);
        Ok(())
    }
    fn truncate(&mut self, path: &str, len: u64) -> Result<(), i64> {
        let now = self.now;
        let e = self.ents.get_mut(path).ok_or(ENOENT)?;
        e.mtime = now;
        e.changed = true;
        if !volatile(path) {
            self.generation += 1;
        }
        match &mut e.node {
            Node::File(d) => {
                d.to_mut().resize(len.min(1 << 30) as usize, 0);
                Ok(())
            }
            _ => Err(EINVAL),
        }
    }
    fn mkdir(&mut self, path: &str, mode: u32) -> Result<(), i64> {
        if self.ents.contains_key(path) {
            return Err(EEXIST);
        }
        match self.ents.get(&Self::parent(path)) {
            Some(Ent { node: Node::Dir, .. }) => {}
            Some(_) => return Err(ENOTDIR),
            None => return Err(ENOENT),
        }
        self.insert(path, Node::Dir, mode);
        Ok(())
    }
    fn remove(&mut self, path: &str, dir: bool) -> Result<(), i64> {
        let e = self.ents.get(path).ok_or(ENOENT)?;
        match (&e.node, dir) {
            (Node::Dir, false) => return Err(EISDIR),
            (Node::Dir, true) => {
                let pre = format!("{}/", path.trim_end_matches('/'));
                if self.ents.keys().any(|k| k.starts_with(&pre)) {
                    return Err(ENOTEMPTY);
                }
            }
            (_, true) => return Err(ENOTDIR),
            _ => {}
        }
        if path == "/" {
            return Err(EPERM);
        }
        self.ents.remove(path);
        self.touch(path);
        Ok(())
    }
    fn rename(&mut self, from: &str, to: &str) -> Result<(), i64> {
        if !self.ents.contains_key(from) {
            return Err(ENOENT);
        }
        let pre = format!("{from}/");
        let moved: Vec<String> = self.ents.keys().filter(|k| *k == from || k.starts_with(&pre)).cloned().collect();
        if to.starts_with(&pre) {
            return Err(EINVAL);
        }
        if !self.ents.contains_key(&Self::parent(to)) {
            return Err(ENOENT);
        }
        for k in moved {
            let mut e = self.ents.remove(&k).unwrap();
            e.changed = true;
            let new = format!("{to}{}", &k[from.len()..]);
            self.touch(&new);
            self.ents.insert(new, e);
        }
        Ok(())
    }
    fn readlink(&mut self, path: &str) -> Result<String, i64> {
        match &self.ents.get(path).ok_or(ENOENT)?.node {
            Node::Link(t) => Ok(t.clone()),
            _ => Err(EINVAL),
        }
    }
    fn symlink(&mut self, target: &str, path: &str) -> Result<(), i64> {
        if self.ents.contains_key(path) {
            return Err(EEXIST);
        }
        self.insert(path, Node::Link(target.into()), 0o777);
        Ok(())
    }
    /// A snapshot copy that shares boot-image contents, so linking a large file from the initrd costs nothing.
    fn link(&mut self, from: &str, to: &str) -> Result<(), i64> {
        let e = self.ents.get(from).ok_or(ENOENT)?;
        let Node::File(d) = &e.node else { return Err(EPERM) };
        if self.ents.contains_key(to) {
            return Err(EEXIST);
        }
        if !self.ents.contains_key(&Self::parent(to)) {
            return Err(ENOENT);
        }
        let (node, mode) = (Node::File(d.clone()), e.mode);
        self.insert(to, node, mode);
        Ok(())
    }
    fn list(&mut self, path: &str) -> Result<Vec<DirEnt>, i64> {
        match self.ents.get(path).ok_or(ENOENT)?.node {
            Node::Dir => {}
            _ => return Err(ENOTDIR),
        }
        let pre = if path == "/" { "/".to_string() } else { format!("{path}/") };
        Ok(self
            .ents
            .range(pre.clone()..)
            .take_while(|(k, _)| k.starts_with(&pre))
            .filter(|(k, _)| k.len() > pre.len() && !k[pre.len()..].contains('/'))
            .map(|(k, e)| DirEnt {
                name: k[pre.len()..].to_string(),
                ino: e.ino,
                kind: match e.node {
                    Node::File(_) => Kind::File,
                    Node::Dir => Kind::Dir,
                    Node::Link(_) => Kind::Symlink,
                },
            })
            .collect())
    }
}

#[cfg(test)]
mod snapshot_tests {
    use super::*;

    #[test]
    fn a_snapshot_restores_what_changed_and_nothing_else() {
        let base = |fs: &mut MemFs| {
            fs.add_file("/usr/bin/sh", b"shell", 0o755);
            fs.add_file("/etc/motd", b"hi", 0o644);
            fs.add_dir("/tmp");
            fs.mark_base();
        };
        let mut a = MemFs::new();
        base(&mut a);
        let g = a.generation();
        a.add_file("/tmp/scratch", b"x", 0o644);
        assert_eq!(a.generation(), g, "scratch files are not worth a save");
        a.add_file("/usr/bin/app", b"app", 0o755);
        a.add_symlink("/usr/bin/alias", "app");
        a.write("/etc/motd", 0, b"yo").unwrap();
        assert!(a.generation() > g);
        let mut out = Vec::new();
        assert!(a.export(&mut |b| {
            out.extend_from_slice(b);
            true
        }));
        assert_eq!(out.len() as u64, a.export_len());
        let mut b = MemFs::new();
        base(&mut b);
        assert_eq!(b.import(Vec::leak(out)), Some(3));
        assert_eq!(b.file("/usr/bin/app"), Some(&b"app"[..]));
        assert_eq!(b.file("/etc/motd"), Some(&b"yo"[..]));
        assert_eq!(b.readlink("/usr/bin/alias").unwrap(), "app");
        assert_eq!(b.lstat("/usr/bin/app").unwrap().mode & 0o777, 0o755);
        assert_eq!(MemFs::new().import(b"\x01short"), None);
    }
}
