//! A small, allocation-only virtual filesystem mount manager.
//!
//! The manager owns registered filesystem backends, resolves normalized absolute paths to the
//! longest matching mountpoint, and provides common stat, directory, read, and write operations.
//! The concrete adapters in this crate bridge the filesystems implemented by [`loos_fs`].
#![no_std]
#![forbid(unsafe_code)]

extern crate alloc;

pub mod appsnap;
pub mod ops;
pub mod overlay;
pub mod parts;
mod contents;
mod ramfs;
pub mod records;
pub mod squashfs;

pub use ramfs::RamFs;

use alloc::borrow::Cow;
use alloc::boxed::Box;
use alloc::collections::BTreeMap;
use alloc::format;
use alloc::rc::Rc;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::cell::RefCell;
use core::fmt;
use loos_fs::{Entry, FileKind, FsError};

/// A 128-bit volume identity, suitable for a filesystem GUID or a generated volume identifier.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct VolumeId([u8; 16]);

impl VolumeId {
    /// Creates an identifier from its raw bytes.
    pub const fn new(bytes: [u8; 16]) -> Self {
        Self(bytes)
    }

    /// Returns the raw identifier bytes.
    pub const fn bytes(self) -> [u8; 16] {
        self.0
    }

    /// Parses a GUID in either `00112233-4455-6677-8899-aabbccddeeff` or compact form.
    ///
    /// The textual byte order is retained. This is intentional: the VFS treats the value as an
    /// identity and does not reinterpret a platform-specific on-disk GUID layout.
    pub fn from_guid(text: &str) -> Result<Self, VfsError> {
        let mut bytes = [0u8; 16];
        let mut nibbles = 0usize;
        let mut pending = None;
        for c in text.chars() {
            if c == '-' {
                continue;
            }
            let v = c.to_digit(16).ok_or(VfsError::InvalidGuid)? as u8;
            if let Some(hi) = pending.take() {
                if nibbles >= 32 {
                    return Err(VfsError::InvalidGuid);
                }
                bytes[nibbles / 2] = (hi << 4) | v;
                nibbles += 2;
            } else {
                pending = Some(v);
            }
        }
        if pending.is_some() || nibbles != 32 {
            return Err(VfsError::InvalidGuid);
        }
        Ok(Self(bytes))
    }
}

impl From<[u8; 16]> for VolumeId {
    fn from(bytes: [u8; 16]) -> Self {
        Self::new(bytes)
    }
}

/// Errors produced by the VFS manager and adapters.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VfsError {
    /// An operation failed in the underlying filesystem.
    Fs(FsError),
    /// A path was not absolute, contained an invalid drive form, or contained NUL.
    InvalidPath,
    /// A GUID string was malformed.
    InvalidGuid,
    /// The volume identifier is already registered.
    DuplicateVolume,
    /// The requested volume is not registered.
    VolumeNotFound,
    /// A mountpoint or alias is already in use.
    MountConflict,
    /// The requested mountpoint has no mounted filesystem.
    MountNotFound,
    /// A volume is already mounted.
    AlreadyMounted,
    /// An unmount was blocked by open handles.
    Busy,
    /// The requested operation is not supported by the backend.
    Unsupported,
    /// A handle was already closed.
    HandleClosed,
    /// A rename or link would cross from one volume to another.
    CrossDevice,
}

impl From<FsError> for VfsError {
    fn from(error: FsError) -> Self {
        Self::Fs(error)
    }
}

impl fmt::Display for VfsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Fs(e) => e.fmt(f),
            Self::InvalidPath => f.write_str("invalid absolute path"),
            Self::InvalidGuid => f.write_str("invalid volume GUID"),
            Self::DuplicateVolume => f.write_str("volume already registered"),
            Self::VolumeNotFound => f.write_str("volume not found"),
            Self::MountConflict => f.write_str("mountpoint or alias already in use"),
            Self::MountNotFound => f.write_str("mount not found"),
            Self::AlreadyMounted => f.write_str("volume already mounted"),
            Self::Busy => f.write_str("mount is busy"),
            Self::Unsupported => f.write_str("unsupported operation"),
            Self::HandleClosed => f.write_str("handle is closed"),
            Self::CrossDevice => f.write_str("the two names are on different volumes"),
        }
    }
}

/// Size of a volume in bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Space {
    /// All of it.
    pub total: u64,
    /// What new files can use.
    pub free: u64,
}

/// What an [`Entry`] says in numbers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(missing_docs)]
pub struct Meta {
    pub kind: FileKind,
    pub size: u64,
    pub mtime: u64,
    pub mode: u32,
    pub id: u64,
}
impl Meta {
    fn of(e: &Entry) -> Self {
        Self { kind: e.kind, size: e.size, mtime: e.mtime, mode: e.mode, id: e.id }
    }
}

/// A mounted filesystem backend.
pub trait FileSystem {
    /// Returns metadata for a path relative to the backend root.
    fn stat(&mut self, path: &str) -> Result<Entry, VfsError>;
    /// The numbers of [`Self::stat`], without the texts: what programs ask for all the time.
    fn meta(&mut self, path: &str) -> Result<Meta, VfsError> {
        self.stat(path).map(|e| Meta::of(&e))
    }
    /// Lists a directory relative to the backend root.
    fn read_dir(&mut self, path: &str) -> Result<Vec<Entry>, VfsError>;
    /// Reads at most `buf.len()` bytes from a file.
    fn read(&mut self, path: &str, offset: u64, buf: &mut [u8]) -> Result<usize, VfsError>;
    /// Writes bytes at an offset when the backend supports mutation.
    fn write(&mut self, path: &str, offset: u64, data: &[u8]) -> Result<(), VfsError> {
        let _ = (path, offset, data);
        Err(VfsError::Fs(FsError::ReadOnly))
    }
    /// Creates (or truncates to empty) a regular file. Backends without mutation keep the default.
    fn create_file(&mut self, path: &str) -> Result<(), VfsError> {
        let _ = path;
        Err(VfsError::Unsupported)
    }
    /// Resizes a regular file, preserving bytes below the new length.
    fn truncate(&mut self, path: &str, len: u64) -> Result<(), VfsError> {
        let _ = (path, len);
        Err(VfsError::Unsupported)
    }
    /// Creates a directory with the supplied POSIX mode.
    fn mkdir(&mut self, path: &str, mode: u32) -> Result<(), VfsError> {
        let _ = (path, mode);
        Err(VfsError::Unsupported)
    }
    /// Removes a regular file or an empty directory.
    fn remove(&mut self, path: &str, directory: bool) -> Result<(), VfsError> {
        let _ = (path, directory);
        Err(VfsError::Unsupported)
    }
    /// Creates a symbolic link.
    fn symlink(&mut self, target: &str, path: &str) -> Result<(), VfsError> {
        let _ = (target, path);
        Err(VfsError::Unsupported)
    }
    /// Atomically renames `from` over `to` (replacing it). btrfs backends map this to a CoW rename.
    fn rename(&mut self, from: &str, to: &str) -> Result<(), VfsError> {
        let _ = (from, to);
        Err(VfsError::Unsupported)
    }
    /// Gives a regular file a second name. Backends without hard links keep the default; callers then copy.
    fn link(&mut self, from: &str, to: &str) -> Result<(), VfsError> {
        let _ = (from, to);
        Err(VfsError::Unsupported)
    }
    /// Sets the permission bits. Backends without Unix modes accept and ignore it.
    fn chmod(&mut self, path: &str, mode: u32) -> Result<(), VfsError> {
        let _ = mode;
        self.stat(path).map(drop)
    }
    /// Sets the modification time (Unix seconds). Backends that keep their own times ignore it.
    fn set_mtime(&mut self, path: &str, secs: u64) -> Result<(), VfsError> {
        let _ = secs;
        self.stat(path).map(drop)
    }
    /// The wall-clock time (Unix seconds) to stamp on entries as they change.
    fn set_now(&mut self, secs: u64) {
        let _ = secs;
    }
    /// Size of the volume, if known.
    fn space(&mut self) -> Option<Space> {
        None
    }
    /// The mountpoint `path` belongs to; a single file system is one mount.
    fn mount_of(&mut self, path: &str) -> String {
        let _ = path;
        String::from("/")
    }
    /// Makes completed writes durable.
    fn flush(&mut self) -> Result<(), VfsError> {
        Ok(())
    }
    /// Begins a [`Self::flush`]: what has to be written, to be run without this file system, which others may use
    /// meanwhile; then [`Self::flush_end`]. None: it is done.
    fn flush_begin(&mut self) -> Result<Option<Flush>, VfsError> {
        self.flush().map(|()| None)
    }
    /// The result of what [`Self::flush_begin`] returned, after it has run.
    fn flush_end(&mut self) -> Result<(), VfsError> {
        Ok(())
    }
    /// So much waits to be written that writers should flush before they go on.
    fn behind(&self) -> bool {
        false
    }
    /// [`Self::flush`] for the file system `path` is on.
    fn flush_file(&mut self, _path: &str) -> Result<(), VfsError> {
        self.flush()
    }
    /// Another handle on the same file system, if it is one that can be shared.
    fn share(&self) -> Option<alloc::boxed::Box<dyn FileSystem>> {
        None
    }
    /// Whether the backend itself is intrinsically read-only.
    fn is_read_only(&self) -> bool {
        false
    }
}

/// The writing part of a flush.
pub struct Flush {
    /// Does it.
    pub run: Box<dyn FnOnce() + Send>,
    /// False: this only waited for an earlier flush, and [`FileSystem::flush_begin`] has to be asked again.
    pub last: bool,
}

/// Normalizes an absolute path using `/` separators.
///
/// A backslash is an ordinary character, as in Linux file names; [`winpath`] translates Windows paths. Empty and `.` components are removed, while `..`
/// removes one component and is clamped at the root. This function never lets `..` escape `/` and
/// never uses string-prefix matching for component boundaries.
pub fn normalize_absolute(path: &str) -> Result<String, VfsError> {
    if is_normal(path) {
        return Ok(path.into());
    }
    if path.is_empty() || !path.starts_with('/') || path.bytes().any(|b| b == 0) {
        return Err(VfsError::InvalidPath);
    }
    let mut components: Vec<&str> = Vec::new();
    for component in path.split('/') {
        match component {
            "" | "." => {}
            ".." => {
                components.pop();
            }
            value if value.bytes().any(|b| b == 0) => return Err(VfsError::InvalidPath),
            value => components.push(value),
        }
    }
    let mut out = String::from("/");
    for (i, component) in components.iter().enumerate() {
        if i != 0 {
            out.push('/');
        }
        out.push_str(component);
    }
    Ok(out)
}

/// Whether [`normalize_absolute`] would leave `path` as it is.
pub fn is_normal(path: &str) -> bool {
    path == "/" || path.strip_prefix('/').is_some_and(|p| !p.as_bytes().contains(&0) && p.split('/').all(|c| !matches!(c, "" | "." | "..")))
}

/// Alias for [`normalize_absolute`].
pub fn normalize_path(path: &str) -> Result<String, VfsError> {
    normalize_absolute(path)
}

/// Public information about a mounted volume.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MountInfo {
    /// Stable mount identifier.
    pub id: u64,
    /// Registered volume identity.
    pub volume: VolumeId,
    /// Canonical mountpoint.
    pub mountpoint: String,
    /// Effective read-only state.
    pub read_only: bool,
    /// Aliases resolving to this mountpoint.
    pub aliases: Vec<String>,
    /// Number of currently open handles.
    pub open_handles: usize,
}

struct Volume {
    id: VolumeId,
    backend: Box<dyn FileSystem>,
    mounted: bool,
}

struct Mount {
    info: MountInfo,
    volume_index: usize,
}

/// A registered-volume and mountpoint manager.
pub struct MountManager {
    volumes: Vec<Volume>,
    mounts: Vec<Mount>,
    next_mount_id: u64,
    /// What [`Self::stat`] found lately, by normalized path: directories, symbolic links, and names nothing has. Not
    /// files: one can change through another name.
    names: BTreeMap<String, Option<Entry>>,
    /// The same for files, until anything is written: a file can have several names, or be written under one of its own.
    files: BTreeMap<String, Entry>,
}

/// Names kept.
const MAX_NAMES: usize = 8192;

impl Default for MountManager {
    fn default() -> Self {
        Self::new()
    }
}

impl MountManager {
    /// Creates an empty manager.
    pub const fn new() -> Self {
        Self {
            volumes: Vec::new(),
            mounts: Vec::new(),
            next_mount_id: 1,
            names: BTreeMap::new(),
            files: BTreeMap::new(),
        }
    }

    /// Registers a backend under a stable volume identity.
    pub fn register_volume<F>(&mut self, id: VolumeId, backend: F) -> Result<(), VfsError>
    where
        F: FileSystem + 'static,
    {
        self.register_boxed(id, Box::new(backend))
    }

    /// Registers an already boxed backend.
    pub fn register_boxed(
        &mut self,
        id: VolumeId,
        backend: Box<dyn FileSystem>,
    ) -> Result<(), VfsError> {
        if self.volumes.iter().any(|v| v.id == id) {
            return Err(VfsError::DuplicateVolume);
        }
        self.volumes.push(Volume {
            id,
            backend,
            mounted: false,
        });
        Ok(())
    }

    /// Removes an unmounted volume registration.
    pub fn unregister_volume(&mut self, id: VolumeId) -> Result<(), VfsError> {
        let index = self.volume_index(id)?;
        if self.volumes[index].mounted {
            return Err(VfsError::Busy);
        }
        self.volumes.remove(index);
        for mount in &mut self.mounts {
            if mount.volume_index > index {
                mount.volume_index -= 1;
            }
        }
        Ok(())
    }

    /// Mounts a registered volume at an absolute mountpoint.
    ///
    /// Aliases may be Windows drive names such as `C:` or absolute paths. Drive names are matched
    /// case-insensitively and only as complete drive prefixes (`C:` / `C:/...`).
    pub fn mount(
        &mut self,
        volume: VolumeId,
        mountpoint: &str,
        aliases: &[&str],
        read_only: bool,
    ) -> Result<u64, VfsError> {
        let volume_index = self.volume_index(volume)?;
        if self.volumes[volume_index].mounted {
            return Err(VfsError::AlreadyMounted);
        }
        let mountpoint = normalize_absolute(mountpoint)?;
        let mut normalized_aliases = Vec::with_capacity(aliases.len());
        for alias in aliases {
            let normalized = normalize_alias(alias)?;
            if normalized == mountpoint {
                return Err(VfsError::MountConflict);
            }
            if normalized_aliases.iter().any(|x| x == &normalized) {
                return Err(VfsError::MountConflict);
            }
            normalized_aliases.push(normalized);
        }
        if self.mounts.iter().any(|m| {
            m.info.mountpoint == mountpoint
                || aliases_conflict(&m.info.mountpoint, &normalized_aliases)
                || aliases_conflict_any(&m.info.aliases, &mountpoint, &normalized_aliases)
        }) {
            return Err(VfsError::MountConflict);
        }
        let effective_read_only = read_only || self.volumes[volume_index].backend.is_read_only();
        let id = self.next_mount_id;
        self.next_mount_id = self.next_mount_id.checked_add(1).unwrap_or(1);
        self.volumes[volume_index].mounted = true;
        self.names.clear();
        self.files.clear();
        self.mounts.push(Mount {
            info: MountInfo {
                id,
                volume,
                mountpoint,
                read_only: effective_read_only,
                aliases: normalized_aliases,
                open_handles: 0,
            },
            volume_index,
        });
        Ok(id)
    }

    /// Returns a snapshot of mounted volumes.
    pub fn mounts(&self) -> Vec<MountInfo> {
        self.mounts.iter().map(|m| m.info.clone()).collect()
    }

    /// Unmounts by canonical mountpoint or one of its aliases.
    pub fn unmount(&mut self, path: &str) -> Result<(), VfsError> {
        let index = self.mount_index_for(path)?;
        if self.mounts[index].info.open_handles != 0 {
            return Err(VfsError::Busy);
        }
        let volume_index = self.mounts[index].volume_index;
        self.volumes[volume_index].backend.flush()?;
        self.volumes[volume_index].mounted = false;
        self.names.clear();
        self.files.clear();
        self.mounts.remove(index);
        Ok(())
    }

    /// Returns metadata for a path.
    pub fn stat(&mut self, path: &str) -> Result<Entry, VfsError> {
        if let Some(known) = self.known(path) {
            return known.cloned();
        }
        let canonical = self.canonicalize(path)?;
        let (index, subpath) = self.locate(&canonical)?;
        let r = self.volumes[self.mounts[index].volume_index].backend.stat(subpath);
        let known = match &r {
            Ok(e) if e.kind == FileKind::File => {
                if canonical == path {
                    if self.files.len() >= MAX_NAMES {
                        self.files.clear();
                    }
                    self.files.insert(canonical.into_owned(), e.clone());
                }
                return r;
            }
            Ok(e) => Some(Some(e.clone())),
            Err(VfsError::Fs(FsError::NotFound)) => Some(None),
            _ => None,
        };
        // Other spellings of the path are not worth a place, and changes could not find them.
        if let Some(known) = known.filter(|_| canonical == path) {
            if self.names.len() >= MAX_NAMES {
                self.names.clear();
            }
            self.names.insert(canonical.into_owned(), known);
        }
        r
    }
    /// What an earlier [`Self::stat`] found.
    fn known(&self, path: &str) -> Option<Result<&Entry, VfsError>> {
        if let Some(e) = self.files.get(path) {
            return Some(Ok(e));
        }
        Some(self.names.get(path)?.as_ref().ok_or(VfsError::Fs(FsError::NotFound)))
    }
    /// The numbers of [`Self::stat`].
    pub fn meta(&mut self, path: &str) -> Result<Meta, VfsError> {
        match self.known(path) {
            Some(known) => known.map(Meta::of),
            None => self.stat(path).map(|e| Meta::of(&e)),
        }
    }

    /// Forgets what is known about `path`, everything below it, and the directory it is in.
    fn forget(&mut self, path: &str) {
        self.files.clear();
        let Ok(p) = self.canonicalize(path).map(Cow::into_owned) else { return self.names.clear() };
        if p == "/" {
            return self.names.clear();
        }
        if let Some((dir, _)) = p.rsplit_once('/') {
            self.names.remove(if dir.is_empty() { "/" } else { dir });
        }
        // Names that only begin alike ("a.b" after "a") lie between those below it.
        let below = |k: &str| k.strip_prefix(p.as_str()).is_some_and(|r| r.is_empty() || r.starts_with('/'));
        let gone: Vec<String> = self.names.range(p.clone()..).map(|(k, _)| k).take_while(|k| k.starts_with(p.as_str())).filter(|k| below(k)).cloned().collect();
        for k in gone {
            self.names.remove(&k);
        }
    }

    /// Lists a directory.
    pub fn read_dir(&mut self, path: &str) -> Result<Vec<Entry>, VfsError> {
        let (index, subpath) = self.resolve(path)?;
        let volume_index = self.mounts[index].volume_index;
        self.volumes[volume_index].backend.read_dir(&subpath)
    }

    /// Reads a file.
    pub fn read(&mut self, path: &str, offset: u64, buf: &mut [u8]) -> Result<usize, VfsError> {
        let (index, subpath) = self.resolve(path)?;
        let volume_index = self.mounts[index].volume_index;
        self.volumes[volume_index]
            .backend
            .read(&subpath, offset, buf)
    }

    /// Writes a file, enforcing the mount's effective read-only state first.
    pub fn write(&mut self, path: &str, offset: u64, data: &[u8]) -> Result<(), VfsError> {
        let (index, subpath) = self.resolve(path)?;
        if self.mounts[index].info.read_only {
            return Err(VfsError::Fs(FsError::ReadOnly));
        }
        self.files.clear();
        let volume_index = self.mounts[index].volume_index;
        self.volumes[volume_index]
            .backend
            .write(&subpath, offset, data)
    }

    /// Creates or truncates a regular file, enforcing the mount's read-only state.
    pub fn create_file(&mut self, path: &str) -> Result<(), VfsError> {
        let (fs, p) = self.writable(path)?;
        fs.create_file(&p)
    }

    /// Resizes a regular file while enforcing the mount's read-only state.
    pub fn truncate(&mut self, path: &str, len: u64) -> Result<(), VfsError> {
        let (index, subpath) = self.resolve(path)?;
        if self.mounts[index].info.read_only {
            return Err(VfsError::Fs(FsError::ReadOnly));
        }
        self.files.clear();
        let vi = self.mounts[index].volume_index;
        self.volumes[vi].backend.truncate(&subpath, len)
    }

    /// Creates a directory while enforcing the mount's read-only state.
    pub fn mkdir(&mut self, path: &str, mode: u32) -> Result<(), VfsError> {
        let (fs, p) = self.writable(path)?;
        fs.mkdir(&p, mode)
    }

    /// Removes a regular file or empty directory while enforcing mount policy.
    pub fn remove(&mut self, path: &str, directory: bool) -> Result<(), VfsError> {
        let (fs, p) = self.writable(path)?;
        fs.remove(&p, directory)
    }

    /// Creates a symbolic link while enforcing the mount's read-only state.
    pub fn symlink(&mut self, target: &str, path: &str) -> Result<(), VfsError> {
        let (fs, p) = self.writable(path)?;
        fs.symlink(target, &p)
    }

    /// Renames within one mount (replacing the destination atomically).
    pub fn rename(&mut self, from: &str, to: &str) -> Result<(), VfsError> {
        let (i1, s1) = self.resolve(from)?;
        let (i2, s2) = self.resolve(to)?;
        if i1 != i2 {
            return Err(VfsError::CrossDevice);
        }
        if self.mounts[i1].info.read_only {
            return Err(VfsError::Fs(FsError::ReadOnly));
        }
        self.forget(from);
        self.forget(to);
        let vi = self.mounts[i1].volume_index;
        self.volumes[vi].backend.rename(&s1, &s2)
    }

    /// The backend and inner path for a change to the entry `path`, unless its mount is read-only.
    fn writable(&mut self, path: &str) -> Result<(&mut dyn FileSystem, String), VfsError> {
        let (index, subpath) = self.resolve(path)?;
        if self.mounts[index].info.read_only {
            return Err(VfsError::Fs(FsError::ReadOnly));
        }
        let subpath = subpath.into_owned();
        self.forget(path);
        let vi = self.mounts[index].volume_index;
        Ok((self.volumes[vi].backend.as_mut(), subpath))
    }

    /// Links within one mount.
    pub fn link(&mut self, from: &str, to: &str) -> Result<(), VfsError> {
        let ((i1, s1), (i2, _)) = (self.resolve(from)?, self.resolve(to)?);
        if i1 != i2 {
            return Err(VfsError::CrossDevice);
        }
        let (fs, s2) = self.writable(to)?;
        fs.link(&s1, &s2)
    }

    /// Sets permission bits.
    pub fn chmod(&mut self, path: &str, mode: u32) -> Result<(), VfsError> {
        let (fs, p) = self.writable(path)?;
        fs.chmod(&p, mode)
    }

    /// Sets the modification time.
    pub fn set_mtime(&mut self, path: &str, secs: u64) -> Result<(), VfsError> {
        let (fs, p) = self.writable(path)?;
        fs.set_mtime(&p, secs)
    }

    /// Tells every volume the time.
    pub fn set_now(&mut self, secs: u64) {
        self.volumes.iter_mut().for_each(|v| v.backend.set_now(secs));
    }

    /// Size of the volume holding `path`.
    pub fn space(&mut self, path: &str) -> Option<Space> {
        let (index, _) = self.resolve(path).ok()?;
        let vi = self.mounts[index].volume_index;
        self.volumes[vi].backend.space()
    }

    /// Flushes every volume; the first error is returned after all were tried.
    pub fn flush_all(&mut self) -> Result<(), VfsError> {
        self.volumes.iter_mut().fold(Ok(()), |r, v| r.and(v.backend.flush()))
    }

    /// Flushes the volume holding `path`.
    pub fn flush_path(&mut self, path: &str) -> Result<(), VfsError> {
        let (index, _) = self.resolve(path)?;
        let vi = self.mounts[index].volume_index;
        self.volumes[vi].backend.flush()
    }

    /// The volumes a flush of `path`, or of everything, is about.
    fn flushed(&self, path: Option<&str>) -> Result<core::ops::Range<usize>, VfsError> {
        match path {
            None => Ok(0..self.volumes.len()),
            Some(p) => self.resolve(p).map(|(i, _)| self.mounts[i].volume_index).map(|v| v..v + 1),
        }
    }

    /// Opens a path and records a busy handle against its mount.
    pub fn open(&mut self, path: &str) -> Result<Handle, VfsError> {
        let (index, subpath) = self.resolve(path)?;
        let volume_index = self.mounts[index].volume_index;
        self.volumes[volume_index].backend.stat(&subpath)?;
        let mount_id = self.mounts[index].info.id;
        self.mounts[index].info.open_handles += 1;
        Ok(Handle {
            mount_id,
            path: subpath.into_owned(),
        })
    }

    fn volume_index(&self, id: VolumeId) -> Result<usize, VfsError> {
        self.volumes
            .iter()
            .position(|v| v.id == id)
            .ok_or(VfsError::VolumeNotFound)
    }

    fn resolve<'a>(&self, path: &'a str) -> Result<(usize, Cow<'a, str>), VfsError> {
        Ok(match self.canonicalize(path)? {
            Cow::Borrowed(p) => self.locate(p).map(|(i, s)| (i, Cow::Borrowed(s)))?,
            Cow::Owned(p) => self.locate(&p).map(|(i, s)| (i, Cow::Owned(s.into())))?,
        })
    }

    /// The mount of a canonical path, and the path in it.
    fn locate<'a>(&self, canonical: &'a str) -> Result<(usize, &'a str), VfsError> {
        let index = self
            .longest_mount(canonical)
            .ok_or(VfsError::MountNotFound)?;
        let mountpoint = &self.mounts[index].info.mountpoint;
        let suffix = if mountpoint == "/" {
            canonical
        } else if canonical == mountpoint {
            "/"
        } else {
            &canonical[mountpoint.len()..]
        };
        Ok((index, suffix))
    }

    fn mount_index_for(&self, path: &str) -> Result<usize, VfsError> {
        let canonical = self.canonicalize(path)?;
        self.mounts
            .iter()
            .position(|m| {
                m.info.mountpoint == canonical
                    || m.info.aliases.iter().any(|a| a == path || a == &canonical)
            })
            .ok_or(VfsError::MountNotFound)
    }

    fn longest_mount(&self, canonical: &str) -> Option<usize> {
        self.mounts
            .iter()
            .enumerate()
            .filter(|(_, m)| component_prefix(&m.info.mountpoint, canonical))
            .max_by_key(|(_, m)| m.info.mountpoint.len())
            .map(|(i, _)| i)
    }

    fn canonicalize<'a>(&self, path: &'a str) -> Result<Cow<'a, str>, VfsError> {
        if let Some((drive, rest)) = split_drive(path) {
            let alias = self
                .mounts
                .iter()
                .flat_map(|m| m.info.aliases.iter().map(move |a| (m, a)))
                .find(|(_, a)| a.eq_ignore_ascii_case(&drive))
                .map(|(m, _)| m.info.mountpoint.clone())
                .ok_or(VfsError::MountNotFound)?;
            let tail = if rest.is_empty() {
                String::from("/")
            } else {
                normalize_absolute(&format!(
                    "/{}",
                    rest.replace('\\', "/")
                ))?
            };
            return join_paths(&alias, &tail).map(Cow::Owned);
        }
        let normalized = if is_normal(path) { Cow::Borrowed(path) } else { Cow::Owned(normalize_absolute(path)?) };
        let mut best: Option<(&Mount, &str)> = None;
        for mount in &self.mounts {
            for alias in &mount.info.aliases {
                if !alias.starts_with('/') || !component_prefix(alias, &normalized) {
                    continue;
                }
                if best.map_or(true, |(_, old)| alias.len() > old.len()) {
                    best = Some((mount, alias));
                }
            }
        }
        if let Some((mount, alias)) = best {
            let suffix = if normalized == *alias {
                "/"
            } else {
                &normalized[alias.len()..]
            };
            return join_paths(&mount.info.mountpoint, suffix).map(Cow::Owned);
        }
        Ok(normalized)
    }
}

/// Where the Linux layer keeps files that were deleted while open; one per mount, never listed.
pub const UNLINKED_DIR: &str = ".loos-unlinked";

/// The one file tree, shared by the desktop and the programs it runs. Clones are the same tree.
#[derive(Clone, Default)]
pub struct Vfs(Rc<RefCell<MountManager>>);

impl Vfs {
    /// Shares a configured mount table.
    pub fn new(manager: MountManager) -> Self {
        Self(Rc::new(RefCell::new(manager)))
    }
    /// A tree with `root` mounted at `/`. `/programs`, where the desktop once showed the programs' separate tree, is
    /// another name for it, so that saved shortcuts keep working; it is not listed.
    pub fn with_root(root: impl FileSystem + 'static) -> Self {
        let mut m = MountManager::new();
        // Neither call can fail on an empty table.
        let _ = m.register_volume(VolumeId::new([0; 16]), root).and_then(|()| m.mount(VolumeId::new([0; 16]), "/", &["/programs"], false));
        Self::new(m)
    }
    /// Makes completed writes durable: of the volume `path` is on, or of all. `outside` gets the slow part, to run it while
    /// others use the tree. The first error is returned after all volumes were tried.
    pub fn flush_beside(&self, path: Option<&str>, outside: &mut dyn FnMut(Box<dyn FnOnce() + Send>)) -> Result<(), VfsError> {
        let mut result = Ok(());
        let volumes = self.manager().flushed(path)?;
        for v in volumes {
            loop {
                let begun = self.manager().volumes[v].backend.flush_begin();
                match begun {
                    Ok(Some(f)) => {
                        outside(f.run);
                        if f.last {
                            result = result.and(self.manager().volumes[v].backend.flush_end());
                            break;
                        }
                    }
                    Ok(None) => break,
                    Err(e) => {
                        result = result.and(Err(e));
                        break;
                    }
                }
            }
        }
        result
    }

    /// The mount table. Must be dropped before the next call on any clone.
    pub fn manager(&self) -> core::cell::RefMut<'_, MountManager> {
        self.0.borrow_mut()
    }
}

impl FileSystem for Vfs {
    fn meta(&mut self, path: &str) -> Result<Meta, VfsError> {
        self.manager().meta(path)
    }
    fn stat(&mut self, path: &str) -> Result<Entry, VfsError> {
        self.manager().stat(path)
    }
    fn read_dir(&mut self, path: &str) -> Result<Vec<Entry>, VfsError> {
        let mut l = self.manager().read_dir(path)?;
        l.retain(|e| e.name != UNLINKED_DIR);
        Ok(l)
    }
    fn read(&mut self, path: &str, offset: u64, buf: &mut [u8]) -> Result<usize, VfsError> {
        self.manager().read(path, offset, buf)
    }
    fn write(&mut self, path: &str, offset: u64, data: &[u8]) -> Result<(), VfsError> {
        self.manager().write(path, offset, data)
    }
    fn create_file(&mut self, path: &str) -> Result<(), VfsError> {
        self.manager().create_file(path)
    }
    fn truncate(&mut self, path: &str, len: u64) -> Result<(), VfsError> {
        self.manager().truncate(path, len)
    }
    fn mkdir(&mut self, path: &str, mode: u32) -> Result<(), VfsError> {
        self.manager().mkdir(path, mode)
    }
    fn remove(&mut self, path: &str, directory: bool) -> Result<(), VfsError> {
        self.manager().remove(path, directory)
    }
    fn symlink(&mut self, target: &str, path: &str) -> Result<(), VfsError> {
        self.manager().symlink(target, path)
    }
    fn rename(&mut self, from: &str, to: &str) -> Result<(), VfsError> {
        self.manager().rename(from, to)
    }
    fn link(&mut self, from: &str, to: &str) -> Result<(), VfsError> {
        self.manager().link(from, to)
    }
    fn chmod(&mut self, path: &str, mode: u32) -> Result<(), VfsError> {
        self.manager().chmod(path, mode)
    }
    fn set_mtime(&mut self, path: &str, secs: u64) -> Result<(), VfsError> {
        self.manager().set_mtime(path, secs)
    }
    fn set_now(&mut self, secs: u64) {
        self.manager().set_now(secs);
    }
    fn space(&mut self) -> Option<Space> {
        self.manager().space("/")
    }
    fn mount_of(&mut self, path: &str) -> String {
        let m = self.manager();
        m.resolve(path).map_or_else(|_| "/".into(), |(i, _)| m.mounts[i].info.mountpoint.clone())
    }
    fn flush_file(&mut self, path: &str) -> Result<(), VfsError> {
        self.manager().flush_path(path)
    }
    fn share(&self) -> Option<alloc::boxed::Box<dyn FileSystem>> {
        Some(alloc::boxed::Box::new(self.clone()))
    }
    fn flush(&mut self) -> Result<(), VfsError> {
        self.manager().flush_all()
    }
    fn behind(&self) -> bool {
        self.manager().volumes.iter().any(|v| v.backend.behind())
    }
}

/// A busy path handle. Call [`Handle::close`] to release its mount reference.
pub struct Handle {
    mount_id: u64,
    path: String,
}

impl Handle {
    /// Reads through this handle.
    pub fn read(
        &self,
        manager: &mut MountManager,
        offset: u64,
        buf: &mut [u8],
    ) -> Result<usize, VfsError> {
        let index = manager
            .mounts
            .iter()
            .position(|m| m.info.id == self.mount_id)
            .ok_or(VfsError::MountNotFound)?;
        let volume_index = manager.mounts[index].volume_index;
        manager.volumes[volume_index]
            .backend
            .read(&self.path, offset, buf)
    }

    /// Returns metadata through this handle.
    pub fn stat(&self, manager: &mut MountManager) -> Result<Entry, VfsError> {
        let index = manager
            .mounts
            .iter()
            .position(|m| m.info.id == self.mount_id)
            .ok_or(VfsError::MountNotFound)?;
        let volume_index = manager.mounts[index].volume_index;
        manager.volumes[volume_index].backend.stat(&self.path)
    }

    /// Releases this handle, allowing its mount to be unmounted.
    pub fn close(self, manager: &mut MountManager) -> Result<(), VfsError> {
        let index = manager
            .mounts
            .iter()
            .position(|m| m.info.id == self.mount_id)
            .ok_or(VfsError::MountNotFound)?;
        if manager.mounts[index].info.open_handles == 0 {
            return Err(VfsError::HandleClosed);
        }
        manager.mounts[index].info.open_handles -= 1;
        Ok(())
    }
}

fn split_drive(path: &str) -> Option<(String, &str)> {
    let mut chars = path.chars();
    let letter = chars.next()?;
    if !letter.is_ascii_alphabetic() || chars.next()? != ':' {
        return None;
    }
    let rest = &path[2..];
    if !rest.is_empty() && !rest.starts_with('/') && !rest.starts_with('\\') {
        return None;
    }
    Some((format!("{}:", letter.to_ascii_uppercase()), rest))
}

fn normalize_alias(alias: &str) -> Result<String, VfsError> {
    if let Some((drive, rest)) = split_drive(alias) {
        if !rest.is_empty() && rest != "/" && rest != "\\" {
            return Err(VfsError::InvalidPath);
        }
        return Ok(drive);
    }
    normalize_absolute(alias)
}

fn component_prefix(prefix: &str, path: &str) -> bool {
    prefix == "/"
        || prefix == path
        || match path.strip_prefix(prefix) {
            Some(rest) => rest.starts_with('/'),
            None => false,
        }
}

fn join_paths(base: &str, suffix: &str) -> Result<String, VfsError> {
    if base == "/" {
        return normalize_absolute(suffix);
    }
    let mut joined = String::from(base);
    if !suffix.starts_with('/') {
        joined.push('/');
    }
    joined.push_str(suffix);
    normalize_absolute(&joined)
}

fn aliases_conflict(mountpoint: &str, aliases: &[String]) -> bool {
    aliases.iter().any(|alias| {
        alias == mountpoint
            || component_prefix(alias, mountpoint)
            || component_prefix(mountpoint, alias)
    })
}

fn aliases_conflict_any(existing: &[String], mountpoint: &str, aliases: &[String]) -> bool {
    existing.iter().any(|old| {
        old == mountpoint
            || aliases.iter().any(|new| {
                old.eq_ignore_ascii_case(new)
                    || component_prefix(old, new)
                    || component_prefix(new, old)
            })
    })
}

/// Adapter implementations for filesystems from [`loos_fs`].
pub mod winpath;

pub mod adapters {
    use super::{FileSystem, VfsError};
    use alloc::vec::Vec;
    use loos_fs::fat::Fat;
    use loos_fs::iso9660::Iso;
    use loos_fs::ntfs::Ntfs;
    use loos_fs::{BlockDev, Entry};

    /// FAT12/16/32 adapter with read/write support.
    pub struct FatAdapter<D: BlockDev> {
        fs: Fat<D>,
    }

    impl<D: BlockDev> FatAdapter<D> {
        /// Mounts a FAT volume at a device byte offset.
        pub fn mount(dev: D, base: u64) -> Result<Self, VfsError> {
            Ok(Self {
                fs: Fat::mount(dev, base)?,
            })
        }

        /// Wraps an already-mounted FAT filesystem.
        pub fn new(fs: Fat<D>) -> Self {
            Self { fs }
        }

        /// Returns the wrapped filesystem.
        pub fn into_inner(self) -> Fat<D> {
            self.fs
        }
    }

    impl<D: BlockDev> FileSystem for FatAdapter<D> {
        fn stat(&mut self, path: &str) -> Result<Entry, VfsError> {
            let e = self.fs.stat(path)?;
            Ok(Entry {
                name: e.name,
                kind: e.kind,
                size: e.size as u64,
                mtime: e.mtime,
                mode: 0,
                uid: 0,
                gid: 0,
                target: None,
                id: e.first_cluster as u64,
            })
        }

        fn read_dir(&mut self, path: &str) -> Result<Vec<Entry>, VfsError> {
            self.fs
                .read_dir(path)?
                .into_iter()
                .map(|e| {
                    Ok(Entry {
                        name: e.name,
                        kind: e.kind,
                        size: e.size as u64,
                        mtime: e.mtime,
                        mode: 0,
                        uid: 0,
                        gid: 0,
                        target: None,
                        id: e.first_cluster as u64,
                    })
                })
                .collect()
        }

        fn read(&mut self, path: &str, offset: u64, buf: &mut [u8]) -> Result<usize, VfsError> {
            Ok(self.fs.read_file(path, offset, buf)?)
        }

        fn write(&mut self, path: &str, offset: u64, data: &[u8]) -> Result<(), VfsError> {
            Ok(self.fs.write_at(path, offset, data)?)
        }

        fn create_file(&mut self, path: &str) -> Result<(), VfsError> {
            Ok(self.fs.write_file(path, &[])?)
        }

        fn rename(&mut self, from: &str, to: &str) -> Result<(), VfsError> {
            match self.fs.remove(to) {
                Ok(()) | Err(loos_fs::FsError::NotFound) => {}
                Err(e) => return Err(e.into()),
            }
            Ok(self.fs.rename(from, to)?)
        }

        fn flush(&mut self) -> Result<(), VfsError> {
            Ok(self.fs.sync()?)
        }
    }

    /// Read-only ISO 9660/Joliet/Rock Ridge adapter.
    pub struct IsoAdapter<D: BlockDev> {
        fs: Iso<D>,
    }

    impl<D: BlockDev> IsoAdapter<D> {
        /// Mounts an ISO image.
        pub fn mount(dev: D) -> Result<Self, VfsError> {
            Ok(Self {
                fs: Iso::mount(dev)?,
            })
        }

        /// Wraps an already-mounted ISO filesystem.
        pub fn new(fs: Iso<D>) -> Self {
            Self { fs }
        }
    }

    impl<D: BlockDev> FileSystem for IsoAdapter<D> {
        fn stat(&mut self, path: &str) -> Result<Entry, VfsError> {
            Ok(self.fs.stat(path)?)
        }
        fn read_dir(&mut self, path: &str) -> Result<Vec<Entry>, VfsError> {
            Ok(self.fs.read_dir(path)?)
        }
        fn read(&mut self, path: &str, offset: u64, buf: &mut [u8]) -> Result<usize, VfsError> {
            Ok(self.fs.read_file(path, offset, buf)?)
        }
        fn is_read_only(&self) -> bool {
            true
        }
    }

    /// Read-only NTFS adapter.
    pub struct NtfsAdapter<D: BlockDev> {
        fs: Ntfs<D>,
    }

    impl<D: BlockDev> NtfsAdapter<D> {
        /// Mounts an NTFS volume at a device byte offset.
        pub fn mount(dev: D, base: u64) -> Result<Self, VfsError> {
            Ok(Self {
                fs: Ntfs::mount(dev, base)?,
            })
        }

        /// Wraps an already-mounted NTFS filesystem.
        pub fn new(fs: Ntfs<D>) -> Self {
            Self { fs }
        }
    }

    impl<D: BlockDev> FileSystem for NtfsAdapter<D> {
        fn stat(&mut self, path: &str) -> Result<Entry, VfsError> {
            Ok(self.fs.stat(path)?)
        }
        fn read_dir(&mut self, path: &str) -> Result<Vec<Entry>, VfsError> {
            Ok(self.fs.read_dir(path)?)
        }
        fn read(&mut self, path: &str, offset: u64, buf: &mut [u8]) -> Result<usize, VfsError> {
            Ok(self.fs.read_file(path, offset, buf)?)
        }
        fn is_read_only(&self) -> bool {
            true
        }
    }
}

#[cfg(test)]
mod tests {
    use super::adapters::IsoAdapter;
    use super::*;
    use alloc::vec;
    use loos_fs::MemDev;

    struct TestFs;

    impl FileSystem for TestFs {
        fn stat(&mut self, path: &str) -> Result<Entry, VfsError> {
            Ok(Entry {
                name: path.into(),
                kind: FileKind::File,
                size: 3,
                mtime: 0,
                mode: 0,
                uid: 0,
                gid: 0,
                target: None,
                id: 1,
            })
        }
        fn read_dir(&mut self, _path: &str) -> Result<Vec<Entry>, VfsError> {
            Ok(Vec::new())
        }
        fn read(&mut self, _path: &str, _offset: u64, buf: &mut [u8]) -> Result<usize, VfsError> {
            let n = buf.len().min(3);
            buf[..n].copy_from_slice(&b"vfs"[..n]);
            Ok(n)
        }
        fn write(&mut self, _path: &str, _offset: u64, _data: &[u8]) -> Result<(), VfsError> {
            Ok(())
        }
    }

    #[test]
    fn normalization_clamps_parent_and_rejects_relative() {
        assert_eq!(normalize_absolute("/a/./b/../../c").unwrap(), "/c");
        assert_eq!(normalize_absolute("/../../").unwrap(), "/");
        assert_eq!(
            normalize_absolute("relative").unwrap_err(),
            VfsError::InvalidPath
        );
    }

    #[test]
    fn longest_mount_uses_component_boundaries() {
        let mut vfs = MountManager::new();
        let one = VolumeId::new([1; 16]);
        let two = VolumeId::new([2; 16]);
        vfs.register_volume(one, TestFs).unwrap();
        vfs.register_volume(two, TestFs).unwrap();
        vfs.mount(one, "/mnt", &[], false).unwrap();
        vfs.mount(two, "/mnt/data", &["D:"], false).unwrap();
        assert_eq!(vfs.stat("/mnt/data/file").unwrap().name, "/file");
        assert_eq!(vfs.stat("/mnt/data2/file").unwrap().name, "/data2/file");
        assert_eq!(vfs.stat("d:\\file").unwrap().name, "/file");
    }

    #[test]
    fn read_only_mount_and_busy_handle_block_mutation_and_unmount() {
        let mut vfs = MountManager::new();
        let id = VolumeId::new([3; 16]);
        vfs.register_volume(id, TestFs).unwrap();
        vfs.mount(id, "/", &[], true).unwrap();
        assert_eq!(
            vfs.write("/x", 0, b"x").unwrap_err(),
            VfsError::Fs(FsError::ReadOnly)
        );
        let handle = vfs.open("/x").unwrap();
        assert_eq!(vfs.unmount("/").unwrap_err(), VfsError::Busy);
        handle.close(&mut vfs).unwrap();
        vfs.unmount("/").unwrap();
    }

    #[test]
    fn unregistering_an_earlier_volume_preserves_mount_indices() {
        let mut vfs = MountManager::new();
        let first = VolumeId::new([4; 16]);
        let mounted = VolumeId::new([5; 16]);
        vfs.register_volume(first, TestFs).unwrap();
        vfs.register_volume(mounted, TestFs).unwrap();
        vfs.mount(mounted, "/data", &[], false).unwrap();
        vfs.unregister_volume(first).unwrap();
        assert_eq!(vfs.stat("/data/file").unwrap().name, "/file");
        vfs.unmount("/data").unwrap();
    }

    #[test]
    fn guid_parser_requires_exactly_sixteen_bytes() {
        let id = VolumeId::from_guid("00112233-4455-6677-8899-aabbccddeeff").unwrap();
        assert_eq!(id.bytes()[0], 0);
        assert!(VolumeId::from_guid("bad").is_err());
    }

    fn iso_record(out: &mut [u8], extent: u32, length: u32, flags: u8, name: &[u8]) -> usize {
        let len = 33 + name.len() + usize::from(name.len() % 2 == 0);
        out[0] = len as u8;
        out[1] = 0;
        out[2..6].copy_from_slice(&extent.to_le_bytes());
        out[6..10].copy_from_slice(&extent.to_be_bytes());
        out[10..14].copy_from_slice(&length.to_le_bytes());
        out[14..18].copy_from_slice(&length.to_be_bytes());
        out[18..25].copy_from_slice(&[124, 1, 1, 0, 0, 0, 0]);
        out[25] = flags;
        out[26] = 0;
        out[28..30].copy_from_slice(&1u16.to_le_bytes());
        out[30..32].copy_from_slice(&1u16.to_be_bytes());
        out[32] = name.len() as u8;
        out[33..33 + name.len()].copy_from_slice(name);
        len
    }

    #[test]
    fn iso_adapter_reads_a_real_in_memory_image() {
        let sector = 2048usize;
        let mut image = vec![0u8; sector * 24];
        let pvd = &mut image[16 * sector..17 * sector];
        pvd[0] = 1;
        pvd[1..6].copy_from_slice(b"CD001");
        pvd[6] = 1;
        pvd[40..48].copy_from_slice(b"VFS TEST");
        pvd[80..84].copy_from_slice(&(24u32).to_le_bytes());
        pvd[84..88].copy_from_slice(&(24u32).to_be_bytes());
        pvd[128..130].copy_from_slice(&(2048u16).to_le_bytes());
        pvd[130..132].copy_from_slice(&(2048u16).to_be_bytes());
        iso_record(&mut pvd[156..190], 20, sector as u32, 2, &[0]);
        let term = &mut image[17 * sector..18 * sector];
        term[0] = 255;
        term[1..6].copy_from_slice(b"CD001");
        term[6] = 1;
        let root = &mut image[20 * sector..21 * sector];
        let mut at = 0;
        at += iso_record(&mut root[at..], 20, sector as u32, 2, &[0]);
        at += iso_record(&mut root[at..], 20, sector as u32, 2, &[1]);
        let _ = iso_record(&mut root[at..], 21, 5, 0, b"HELLO.TXT;1");
        image[21 * sector..21 * sector + 5].copy_from_slice(b"hello");

        let backend = IsoAdapter::mount(MemDev::from_image(image)).unwrap();
        let id = VolumeId::new([9; 16]);
        let mut vfs = MountManager::new();
        vfs.register_volume(id, backend).unwrap();
        vfs.mount(id, "/cd", &["E:"], false).unwrap();
        let mut buf = [0u8; 5];
        assert_eq!(vfs.read("e:\\hello.txt", 0, &mut buf).unwrap(), 5);
        assert_eq!(&buf, b"hello");
        assert_eq!(
            vfs.write("/cd/HELLO.TXT", 0, b"x").unwrap_err(),
            VfsError::Fs(FsError::ReadOnly)
        );
    }
}

#[cfg(test)]
mod fat_create_rename_tests {
    extern crate std;
    use super::adapters::FatAdapter;
    use super::*;
    use loos_fs::MemDev;

    #[test]
    fn fat_create_file_and_replace_rename() {
        let img = std::env::temp_dir().join(std::format!("loos-vfs-fat-{}.img", std::process::id()));
        let ok = std::process::Command::new("sh")
            .args(["-c", &std::format!("truncate -s 8M {0} && mkfs.fat -F 16 {0} >/dev/null 2>&1", img.display())])
            .status()
            .is_ok_and(|s| s.success());
        if !ok {
            std::eprintln!("skip: mkfs.fat missing");
            return;
        }
        let data = std::fs::read(&img).unwrap();
        std::fs::remove_file(&img).ok();
        let mut a = FatAdapter::mount(MemDev::from_image(data), 0).unwrap();
        a.create_file("/hive.new").unwrap();
        a.write("/hive.new", 0, b"new-image").unwrap();
        a.create_file("/hive").unwrap();
        a.write("/hive", 0, b"old-image-longer").unwrap();
        a.rename("/hive.new", "/hive").unwrap();
        let mut b = [0u8; 32];
        let n = a.read("/hive", 0, &mut b).unwrap();
        assert_eq!(&b[..n], b"new-image");
        assert!(a.stat("/hive.new").is_err());
    }

    /// Every kind of change shows at once, although directories, links and missing names are remembered.
    #[test]
    fn remembered_names_never_hide_a_change() {
        let mut v = Vfs::with_root(crate::ramfs::RamFs::new());
        let there = |v: &mut Vfs, p: &str| v.stat(p).map(|e| e.kind).ok();
        assert_eq!(there(&mut v, "/a"), None);
        v.mkdir("/a", 0o755).unwrap();
        assert_eq!(there(&mut v, "/a"), Some(FileKind::Dir));
        assert_eq!((there(&mut v, "/a/x"), there(&mut v, "/a.b"), there(&mut v, "/a/y")), (None, None, None));
        v.create_file("/a/x").unwrap();
        v.symlink("x", "/a/y").unwrap();
        v.mkdir("/a.b", 0o700).unwrap();
        assert_eq!((there(&mut v, "/a/x"), there(&mut v, "/a.b"), there(&mut v, "/a/y")), (Some(FileKind::File), Some(FileKind::Dir), Some(FileKind::Symlink)));
        // Through the alias, and by another spelling.
        assert_eq!(there(&mut v, "/programs/n"), None);
        assert_eq!(there(&mut v, "/n"), None);
        v.mkdir("/programs/n", 0o755).unwrap();
        assert_eq!((there(&mut v, "/n"), there(&mut v, "//n/."), there(&mut v, "/programs/n")), (Some(FileKind::Dir), Some(FileKind::Dir), Some(FileKind::Dir)));
        v.chmod("/n", 0o711).unwrap();
        assert_eq!(v.stat("/n").unwrap().mode & 0o777, 0o711);
        // A renamed directory takes along what is below it, and what was missing in it is there now.
        assert_eq!((there(&mut v, "/n/sub"), there(&mut v, "/b/y")), (None, None));
        v.rename("/a", "/b").unwrap();
        assert_eq!((there(&mut v, "/a"), there(&mut v, "/a/y"), there(&mut v, "/a.b"), there(&mut v, "/b/y")), (None, None, Some(FileKind::Dir), Some(FileKind::Symlink)));
        v.remove("/b/y", false).unwrap();
        v.remove("/b/x", false).unwrap();
        v.remove("/b", true).unwrap();
        assert_eq!((there(&mut v, "/b"), there(&mut v, "/b/x")), (None, None));
        // A file is another one after every change, whichever way it was made; asked twice, so that the second is from memory.
        let size = |v: &mut Vfs, p: &str| (v.stat(p).map(|e| e.size).ok(), v.meta(p).map(|m| m.size).ok());
        let same = |n: u64| (Some(n), Some(n));
        v.create_file("/f").unwrap();
        assert_eq!(size(&mut v, "/f"), same(0));
        v.write("/f", 0, b"123").unwrap();
        assert_eq!((size(&mut v, "/f"), size(&mut v, "/programs/f")), (same(3), same(3)));
        v.write("/programs/f", 3, b"45").unwrap();
        assert_eq!(size(&mut v, "/f"), same(5));
        v.truncate("/f", 1).unwrap();
        assert_eq!(size(&mut v, "/f"), same(1));
        v.chmod("/f", 0o600).unwrap();
        assert_eq!(v.meta("/f").unwrap().mode & 0o777, 0o600);
        v.create_file("/g").unwrap();
        assert_eq!(size(&mut v, "/g"), same(0));
        v.rename("/f", "/g").unwrap();
        assert_eq!((size(&mut v, "/f"), size(&mut v, "/g")), ((None, None), same(1)));
        v.remove("/g", false).unwrap();
        assert_eq!(size(&mut v, "/g"), (None, None));
    }
}
