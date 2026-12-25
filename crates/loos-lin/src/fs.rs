//! Linux view of the filesystem: every [`loos_vfs::FileSystem`] (the kernel's one tree, `loos_vfs::Vfs`, or a
//! plain RAM tree in tests) is a [`LinFs`]. Generated `/proc` and device nodes belong to [`crate::sys::LinSystem`].

use crate::errno::*;
use alloc::{boxed::Box, format, string::{String, ToString}, vec::Vec};
use loos_fs::{FileKind, FsError};
use loos_vfs::ops::{self, Step, WalkError};
use loos_vfs::{FileSystem, VfsError};

/// The RAM file system.
pub use loos_vfs::RamFs as MemFs;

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
    fn chmod(&mut self, path: &str, mode: u32) -> Result<(), i64>;
    /// Sets the modification time (Unix seconds).
    fn set_mtime(&mut self, _path: &str, _secs: i64) -> Result<(), i64> {
        Err(ENOSYS)
    }
    /// `link`. Where the file system has no hard links it is a copy (enough for the create-then-link-into-place
    /// pattern of sem_open/lockfiles; later writes are not shared).
    fn link(&mut self, from: &str, to: &str) -> Result<(), i64>;
    /// The mountpoint `path` is on.
    fn mount_of(&mut self, _path: &str) -> String {
        "/".into()
    }
    /// `fsync`: what was written is on the disk when this returns.
    fn sync(&mut self) -> Result<(), i64> {
        Ok(())
    }
    /// [`Self::sync`] for the file system `path` is on.
    fn sync_file(&mut self, _path: &str) -> Result<(), i64> {
        self.sync()
    }
    /// So much waits to be written that writers should [`Self::sync`] before they go on.
    fn behind(&self) -> bool {
        false
    }
    /// Reads `path` for as long as its pages are cached, whatever else happens to the file system; None: it has to be read
    /// all at once.
    fn pager(&self, _path: &str) -> Option<Box<dyn Pager>> {
        None
    }
    /// Total and free bytes of the file system, if it knows.
    fn space(&mut self) -> Option<(u64, u64)> {
        None
    }
}

/// Where the pages of a cached file come from.
pub trait Pager {
    /// Fills `buf` from `off`; what lies past the end stays as it is.
    fn read(&mut self, off: u64, buf: &mut [u8]);
    /// The file has another name now.
    fn renamed(&mut self, path: &str);
}

struct FilePager {
    fs: Box<dyn FileSystem>,
    path: String,
}
impl Pager for FilePager {
    fn read(&mut self, off: u64, buf: &mut [u8]) {
        let mut done = 0;
        while done < buf.len() {
            match self.fs.read(&self.path, off + done as u64, &mut buf[done..]) {
                Ok(n) if n > 0 => done += n,
                _ => return,
            }
        }
    }
    fn renamed(&mut self, path: &str) {
        self.path = path.into();
    }
}

/// Normalise `path` against `cwd` (handles `.`/`..`/repeated slashes); never escapes `/`.
pub fn normalize(cwd: &str, path: &str) -> String {
    if loos_vfs::is_normal(path) {
        return path.into();
    }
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
    let full = if path.starts_with('/') { path.to_string() } else { format!("{cwd}/{path}") };
    let look = |p: &str| match fs.lstat(p) {
        Ok(st) if st.kind == Kind::Symlink => fs.readlink(p).map(Step::Link),
        Ok(_) => Ok(Step::Other),
        Err(ENOENT) => Ok(Step::Missing),
        Err(e) => Err(e),
    };
    ops::walk(&full, follow_last, look).map_err(|e| match e {
        WalkError::Missing => ENOENT,
        WalkError::Loop => ELOOP,
        WalkError::Lookup(e) => e,
    })
}

/// uid and gid of the desktop user every Linux program runs as (`user` in /etc/passwd).
pub const USER_ID: u32 = 1000;

/// The system belongs to root; the user's home and scratch areas to the desktop user.
fn owner(path: &str) -> u32 {
    let user = ["/home", "/tmp", "/run/user", "/dev/shm"].iter().any(|d| path.strip_prefix(d).is_some_and(|r| r.is_empty() || r.starts_with('/')));
    if user { USER_ID } else { 0 }
}

fn errno(error: VfsError) -> i64 {
    match error {
        VfsError::Fs(e) => match e {
            FsError::Io | FsError::NotRecognized | FsError::Corrupt => EIO,
            FsError::NotFound => ENOENT,
            FsError::NotDir => ENOTDIR,
            FsError::IsDir => EISDIR,
            FsError::Exists => EEXIST,
            FsError::NotEmpty => ENOTEMPTY,
            FsError::NoSpace => ENOSPC,
            FsError::InvalidName => EINVAL,
            FsError::Unsupported => ENOSYS,
            FsError::ReadOnly => EROFS,
        },
        VfsError::InvalidPath | VfsError::InvalidGuid => EINVAL,
        VfsError::DuplicateVolume | VfsError::AlreadyMounted | VfsError::MountConflict => EEXIST,
        VfsError::VolumeNotFound | VfsError::MountNotFound => ENOENT,
        VfsError::Busy => EBUSY,
        VfsError::Unsupported => ENOSYS,
        VfsError::HandleClosed => EBADF,
        VfsError::CrossDevice => EXDEV,
    }
}

fn kind(k: FileKind) -> Kind {
    match k {
        FileKind::File => Kind::File,
        FileKind::Dir => Kind::Dir,
        FileKind::Symlink => Kind::Symlink,
    }
}

impl<T: FileSystem> LinFs for T {
    fn lstat(&mut self, path: &str) -> Result<Stat, i64> {
        let e = self.meta(path).map_err(errno)?;
        let size = if e.kind == FileKind::Dir { 4096 } else { e.size };
        let id = owner(path);
        Ok(Stat { ino: e.id, kind: kind(e.kind), mode: e.mode, size, nlink: 1, uid: id, gid: id, mtime: e.mtime.min(i64::MAX as u64) as i64, rdev: 0 })
    }
    fn read(&mut self, path: &str, off: u64, buf: &mut [u8]) -> Result<usize, i64> {
        FileSystem::read(self, path, off, buf).map_err(errno)
    }
    fn write(&mut self, path: &str, off: u64, data: &[u8]) -> Result<usize, i64> {
        FileSystem::write(self, path, off, data).map(|()| data.len()).map_err(errno)
    }
    fn create(&mut self, path: &str, mode: u32) -> Result<(), i64> {
        match self.stat(path) {
            Ok(_) => Err(EEXIST),
            Err(VfsError::Fs(FsError::NotFound)) => self.create_file(path).and_then(|()| FileSystem::chmod(self, path, mode)).map_err(errno),
            Err(e) => Err(errno(e)),
        }
    }
    fn truncate(&mut self, path: &str, len: u64) -> Result<(), i64> {
        FileSystem::truncate(self, path, len).map_err(errno)
    }
    fn mkdir(&mut self, path: &str, mode: u32) -> Result<(), i64> {
        FileSystem::mkdir(self, path, mode).map_err(errno)
    }
    fn remove(&mut self, path: &str, dir: bool) -> Result<(), i64> {
        FileSystem::remove(self, path, dir).map_err(errno)
    }
    fn rename(&mut self, from: &str, to: &str) -> Result<(), i64> {
        FileSystem::rename(self, from, to).map_err(errno)
    }
    fn readlink(&mut self, path: &str) -> Result<String, i64> {
        self.stat(path).map_err(errno)?.target.ok_or(EINVAL)
    }
    fn symlink(&mut self, target: &str, path: &str) -> Result<(), i64> {
        FileSystem::symlink(self, target, path).map_err(errno)
    }
    fn list(&mut self, path: &str) -> Result<Vec<DirEnt>, i64> {
        Ok(self.read_dir(path).map_err(errno)?.into_iter().map(|e| DirEnt { name: e.name, ino: e.id, kind: kind(e.kind) }).collect())
    }
    fn set_now(&mut self, secs: i64) {
        FileSystem::set_now(self, secs.max(0) as u64);
    }
    fn chmod(&mut self, path: &str, mode: u32) -> Result<(), i64> {
        FileSystem::chmod(self, path, mode).map_err(errno)
    }
    fn set_mtime(&mut self, path: &str, secs: i64) -> Result<(), i64> {
        FileSystem::set_mtime(self, path, secs.max(0) as u64).map_err(errno)
    }
    fn link(&mut self, from: &str, to: &str) -> Result<(), i64> {
        if self.stat(from).map_err(errno)?.kind == FileKind::Dir {
            return Err(EPERM);
        }
        match FileSystem::link(self, from, to) {
            Err(VfsError::Unsupported) => ops::copy_file(self, from, to),
            r => r,
        }
        .map_err(errno)
    }
    fn mount_of(&mut self, path: &str) -> String {
        FileSystem::mount_of(self, path)
    }
    fn sync(&mut self) -> Result<(), i64> {
        self.flush().map_err(errno)
    }
    fn sync_file(&mut self, path: &str) -> Result<(), i64> {
        self.flush_file(path).map_err(errno)
    }
    fn behind(&self) -> bool {
        FileSystem::behind(self)
    }
    fn pager(&self, path: &str) -> Option<Box<dyn Pager>> {
        Some(Box::new(FilePager { fs: self.share()?, path: path.into() }))
    }
    fn space(&mut self) -> Option<(u64, u64)> {
        FileSystem::space(self).map(|s| (s.total, s.free))
    }
}
