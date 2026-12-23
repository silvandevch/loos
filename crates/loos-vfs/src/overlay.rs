//! A writable layer over a read-only one, with the rules of Linux's overlayfs: changed files are copied to the
//! upper layer, a deleted lower name is covered by a whiteout, and an opaque directory hides the lower one.
use crate::{ops, FileSystem, Space, VfsError};
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use loos_fs::{Entry, FileKind, FsError};

type Result<T> = core::result::Result<T, VfsError>;

/// A file system that can be the upper layer. Its ordinary calls behave as if whiteouts were not there.
pub trait UpperFs: FileSystem {
    /// Whether `path` is a whiteout.
    fn is_whiteout(&mut self, path: &str) -> Result<bool>;
    /// Names of the whiteouts in `dir`.
    fn whiteouts(&mut self, dir: &str) -> Result<Vec<String>>;
    /// Makes or removes a whiteout. The name must be free, the directory must exist.
    fn set_whiteout(&mut self, path: &str, on: bool) -> Result<()>;
    /// Whether `dir` hides the lower directory of the same name.
    fn is_opaque(&mut self, dir: &str) -> Result<bool>;
    /// Makes `dir` hide the lower directory of the same name.
    fn set_opaque(&mut self, dir: &str) -> Result<()>;
}

/// What each layer has at a path. `lower` is set only where it shows through.
struct Found {
    upper: Option<Entry>,
    lower: Option<Entry>,
}

impl Found {
    fn entry(self) -> Result<Entry> {
        self.upper.or(self.lower).ok_or(VfsError::Fs(FsError::NotFound))
    }
}

/// See the module text.
pub struct Overlay<L, U> {
    lower: L,
    upper: U,
    on_flush: Option<fn(&mut U) -> Result<()>>,
}

fn optional<T>(r: Result<T>) -> Result<Option<T>> {
    match r {
        Ok(v) => Ok(Some(v)),
        Err(VfsError::Fs(FsError::NotFound | FsError::NotDir)) => Ok(None),
        Err(e) => Err(e),
    }
}
fn parent(path: &str) -> &str {
    match path.rfind('/') {
        Some(0) | None => "/",
        Some(i) => &path[..i],
    }
}
fn child(dir: &str, name: &str) -> String {
    if dir == "/" { format!("/{name}") } else { format!("{dir}/{name}") }
}

impl<L: FileSystem, U: UpperFs> Overlay<L, U> {
    /// Joins two layers.
    pub fn new(lower: L, upper: U) -> Self {
        Self { lower, upper, on_flush: None }
    }
    /// Has `save` store the upper layer when the volume is flushed, for one that is not on a disk itself.
    pub fn on_flush(mut self, save: fn(&mut U) -> Result<()>) -> Self {
        self.on_flush = Some(save);
        self
    }
    /// The writable layer.
    pub fn upper(&mut self) -> &mut U {
        &mut self.upper
    }

    fn find(&mut self, path: &str) -> Result<Found> {
        let mut shows = true;
        let mut upper = None;
        // From the top: where the upper layer ends, only the lower one can go on.
        let ends = path.char_indices().skip(1).filter(|(_, c)| *c == '/').map(|(i, _)| i).chain(core::iter::once(path.len()));
        for end in ends {
            let at = &path[..end];
            upper = optional(self.upper.stat(at))?;
            match &upper {
                None if self.upper.is_whiteout(at)? => return Ok(Found { upper: None, lower: None }),
                None => break,
                Some(e) => shows = shows && e.kind == FileKind::Dir && !self.upper.is_opaque(at)?,
            }
        }
        let mut lower = if shows { optional(self.lower.stat(path))? } else { None };
        if upper.is_some() {
            lower = lower.filter(|l| l.kind == FileKind::Dir);
        }
        Ok(Found { upper, lower })
    }

    /// Makes `dir` (and what leads to it) exist in the upper layer.
    fn raise_dir(&mut self, dir: &str) -> Result<()> {
        let f = self.find(dir)?;
        if let Some(e) = f.upper {
            return if e.kind == FileKind::Dir { Ok(()) } else { Err(VfsError::Fs(FsError::NotDir)) };
        }
        let e = f.lower.ok_or(VfsError::Fs(FsError::NotFound))?;
        if e.kind != FileKind::Dir {
            return Err(VfsError::Fs(FsError::NotDir));
        }
        self.raise_dir(parent(dir))?;
        self.upper.mkdir(dir, e.mode)?;
        self.upper.set_mtime(dir, e.mtime)
    }

    /// Copies one entry to the upper layer; of a file at most `keep` bytes.
    fn raise(&mut self, path: &str, keep: u64) -> Result<()> {
        let f = self.find(path)?;
        if f.upper.is_some() {
            return Ok(());
        }
        let e = f.lower.ok_or(VfsError::Fs(FsError::NotFound))?;
        if e.kind == FileKind::Dir {
            return self.raise_dir(path);
        }
        self.raise_dir(parent(path))?;
        if let Some(t) = &e.target {
            return self.upper.symlink(t, path);
        }
        let (lower, upper) = (&mut self.lower, &mut self.upper);
        let r = upper.create_file(path).and_then(|()| {
            ops::copy_bytes(&mut |o, b| lower.read(path, o, b), &mut |o, b| upper.write(path, o, b), e.size.min(keep))
        });
        let r = r.and_then(|()| upper.chmod(path, e.mode)).and_then(|()| upper.set_mtime(path, e.mtime));
        if r.is_err() {
            let _ = upper.remove(path, false); // half a copy must not cover the original
        }
        r
    }

    /// [`Self::raise`] for everything below `path` too.
    fn raise_tree(&mut self, path: &str) -> Result<()> {
        let mut todo = Vec::from([String::from(path)]);
        while let Some(p) = todo.pop() {
            self.raise(&p, u64::MAX)?;
            // Where no lower directory shows through, the upper one is complete.
            if self.find(&p)?.lower.is_some() {
                todo.extend(self.read_dir(&p)?.into_iter().map(|e| child(&p, &e.name)));
            }
        }
        Ok(())
    }

    /// Makes a new entry with `make`, in place of the whiteout if there is one. Returns whether there was.
    fn place(&mut self, path: &str, make: impl FnOnce(&mut U) -> Result<()>) -> Result<bool> {
        self.raise_dir(parent(path))?;
        let covered = self.upper.is_whiteout(path)?;
        if covered {
            self.upper.set_whiteout(path, false)?;
        }
        let r = make(&mut self.upper);
        if r.is_err() && covered {
            self.upper.set_whiteout(path, true)?; // or the deleted lower entry would be back
        }
        r.map(|()| covered)
    }
    fn check_absent(&mut self, path: &str) -> Result<()> {
        match self.find(path)?.entry() {
            Ok(_) => Err(VfsError::Fs(FsError::Exists)),
            Err(_) => Ok(()),
        }
    }
    /// Covers the lower entry at `path`, if one shows now that the upper one is gone.
    fn cover(&mut self, path: &str) -> Result<()> {
        if self.find(path)?.lower.is_some() {
            self.raise_dir(parent(path))?;
            self.upper.set_whiteout(path, true)?;
        }
        Ok(())
    }
}

impl<L: FileSystem, U: UpperFs> FileSystem for Overlay<L, U> {
    fn stat(&mut self, path: &str) -> Result<Entry> {
        self.find(path)?.entry()
    }
    fn read_dir(&mut self, path: &str) -> Result<Vec<Entry>> {
        let f = self.find(path)?;
        if f.upper.as_ref().or(f.lower.as_ref()).ok_or(VfsError::Fs(FsError::NotFound))?.kind != FileKind::Dir {
            return Err(VfsError::Fs(FsError::NotDir));
        }
        let mut out = if f.upper.is_some() { self.upper.read_dir(path)? } else { Vec::new() };
        if f.lower.is_some() {
            let mut hidden: alloc::collections::BTreeSet<String> = out.iter().map(|e| e.name.clone()).collect();
            if f.upper.is_some() {
                hidden.extend(self.upper.whiteouts(path)?);
            }
            out.extend(self.lower.read_dir(path)?.into_iter().filter(|e| !hidden.contains(&e.name)));
        }
        Ok(out)
    }
    fn read(&mut self, path: &str, offset: u64, buf: &mut [u8]) -> Result<usize> {
        match self.find(path)? {
            Found { upper: Some(_), .. } => self.upper.read(path, offset, buf),
            Found { lower: Some(_), .. } => self.lower.read(path, offset, buf),
            _ => Err(VfsError::Fs(FsError::NotFound)),
        }
    }
    fn write(&mut self, path: &str, offset: u64, data: &[u8]) -> Result<()> {
        self.raise(path, u64::MAX)?;
        self.upper.write(path, offset, data)
    }
    fn create_file(&mut self, path: &str) -> Result<()> {
        match self.find(path)?.entry() {
            Ok(e) if e.kind == FileKind::Dir => Err(VfsError::Fs(FsError::IsDir)),
            Ok(_) => self.truncate(path, 0),
            Err(_) => self.place(path, |u| u.create_file(path)).map(drop),
        }
    }
    fn truncate(&mut self, path: &str, len: u64) -> Result<()> {
        self.raise(path, len)?;
        self.upper.truncate(path, len)
    }
    fn mkdir(&mut self, path: &str, mode: u32) -> Result<()> {
        self.check_absent(path)?;
        if self.place(path, |u| u.mkdir(path, mode))? { self.upper.set_opaque(path) } else { Ok(()) }
    }
    fn remove(&mut self, path: &str, directory: bool) -> Result<()> {
        if path == "/" {
            return Err(VfsError::Busy);
        }
        let f = self.find(path)?;
        let kind = f.upper.as_ref().or(f.lower.as_ref()).ok_or(VfsError::Fs(FsError::NotFound))?.kind;
        match (kind == FileKind::Dir, directory) {
            (true, false) => return Err(VfsError::Fs(FsError::IsDir)),
            (false, true) => return Err(VfsError::Fs(FsError::NotDir)),
            (true, true) if !self.read_dir(path)?.is_empty() => return Err(VfsError::Fs(FsError::NotEmpty)),
            _ => {}
        }
        if f.upper.is_some() {
            if directory {
                for w in self.upper.whiteouts(path)? {
                    self.upper.set_whiteout(&child(path, &w), false)?;
                }
            }
            self.upper.remove(path, directory)?;
        }
        self.cover(path)
    }
    fn symlink(&mut self, target: &str, path: &str) -> Result<()> {
        self.check_absent(path)?;
        self.place(path, |u| u.symlink(target, path)).map(drop)
    }
    fn rename(&mut self, from: &str, to: &str) -> Result<()> {
        let src = self.find(from)?.entry()?;
        if from == to {
            return Ok(());
        }
        let dir = src.kind == FileKind::Dir;
        if from == "/" || to == "/" {
            return Err(VfsError::Busy);
        }
        if to.strip_prefix(from).is_some_and(|r| r.starts_with('/')) {
            return Err(VfsError::Fs(FsError::InvalidName));
        }
        if self.find(parent(to))?.entry()?.kind != FileKind::Dir {
            return Err(VfsError::Fs(FsError::NotDir));
        }
        // Everything that can fail for lack of space comes before the first visible change.
        self.raise_tree(from)?;
        self.raise_dir(parent(to))?;
        if self.find(to)?.entry().is_ok() {
            self.remove(to, dir)?;
        }
        self.place(to, |u| u.rename(from, to))?;
        if dir {
            self.upper.set_opaque(to)?;
        }
        self.cover(from)
    }
    fn link(&mut self, from: &str, to: &str) -> Result<()> {
        if self.find(from)?.upper.is_none() {
            return Err(VfsError::Unsupported); // the caller copies
        }
        self.check_absent(to)?;
        self.place(to, |u| u.link(from, to)).map(drop)
    }
    fn chmod(&mut self, path: &str, mode: u32) -> Result<()> {
        self.raise(path, u64::MAX)?;
        self.upper.chmod(path, mode)
    }
    fn set_mtime(&mut self, path: &str, secs: u64) -> Result<()> {
        self.raise(path, u64::MAX)?;
        self.upper.set_mtime(path, secs)
    }
    fn set_now(&mut self, secs: u64) {
        self.upper.set_now(secs);
    }
    fn space(&mut self) -> Option<Space> {
        self.upper.space()
    }
    fn flush(&mut self) -> Result<()> {
        self.on_flush.map_or(Ok(()), |save| save(&mut self.upper))?;
        self.upper.flush()
    }
    fn is_read_only(&self) -> bool {
        self.upper.is_read_only()
    }
}
