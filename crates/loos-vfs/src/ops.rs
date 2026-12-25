//! Operations on whole paths and trees, made of the basic [`FileSystem`] calls.
use crate::{FileSystem, VfsError};
use alloc::borrow::Cow;
use alloc::format;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use loos_fs::{Entry, FileKind, FsError};

type Result<T> = core::result::Result<T, VfsError>;

/// What a path component is, for [`walk`].
pub enum Step {
    /// Nothing there.
    Missing,
    /// A symbolic link and its target.
    Link(String),
    /// Anything else.
    Other,
}

/// Why [`walk`] stopped.
#[derive(Debug, PartialEq, Eq)]
pub enum WalkError<E> {
    /// A component before the last does not exist.
    Missing,
    /// More than 40 links.
    Loop,
    /// The lookup failed.
    Lookup(E),
}

/// Resolves the links in an absolute path; `follow_last` is about the final component, which may be missing.
pub fn walk<E>(path: &str, follow_last: bool, mut look: impl FnMut(&str) -> core::result::Result<Step, E>) -> core::result::Result<String, WalkError<E>> {
    let up = |cur: &mut String| cur.truncate(cur.rfind('/').unwrap_or(0));
    let mut hops = 0;
    // What is still to go, from `at` on; and where it is so far, without the `/` at the end.
    let (mut rest, mut at) = (Cow::Borrowed(path), 0);
    let mut cur = String::with_capacity(path.len());
    while at < rest.len() {
        let c = rest[at..].split('/').next().unwrap_or("");
        at += c.len() + 1;
        match c {
            "" | "." => continue,
            ".." => {
                up(&mut cur);
                continue;
            }
            _ => {
                cur.push('/');
                cur.push_str(c);
            }
        }
        let left = rest.get(at..).unwrap_or("");
        let last = left.split('/').all(|x| x.is_empty() || x == ".");
        if last && !follow_last {
            break;
        }
        match look(&cur).map_err(WalkError::Lookup)? {
            Step::Link(t) => {
                hops += 1;
                if hops > 40 {
                    return Err(WalkError::Loop);
                }
                up(&mut cur);
                if t.starts_with('/') {
                    cur.clear();
                }
                (rest, at) = (Cow::Owned(format!("{t}/{left}")), 0);
            }
            Step::Missing if !last => return Err(WalkError::Missing),
            _ => {}
        }
    }
    Ok(if cur.is_empty() { "/".into() } else { cur })
}

/// [`walk`] on a file system.
pub fn resolve(fs: &mut dyn FileSystem, path: &str, follow_last: bool) -> Result<String> {
    let look = |p: &str| match fs.stat(p) {
        Ok(Entry { target: Some(t), .. }) => Ok(Step::Link(t)),
        Ok(_) => Ok(Step::Other),
        Err(VfsError::Fs(FsError::NotFound)) => Ok(Step::Missing),
        Err(e) => Err(e),
    };
    walk(path, follow_last, look).map_err(|e| match e {
        WalkError::Missing => VfsError::Fs(FsError::NotFound),
        WalkError::Loop => VfsError::InvalidPath,
        WalkError::Lookup(e) => e,
    })
}

/// Copies `len` bytes (less when `read` ends early) in pieces.
pub(crate) fn copy_bytes(read: &mut dyn FnMut(u64, &mut [u8]) -> Result<usize>, write: &mut dyn FnMut(u64, &[u8]) -> Result<()>, len: u64) -> Result<()> {
    let mut buf = vec![0u8; len.min(1 << 20) as usize];
    let mut at = 0;
    while at < len {
        let want = (len - at).min(buf.len() as u64) as usize;
        let n = read(at, &mut buf[..want])?;
        if n == 0 {
            break;
        }
        write(at, &buf[..n])?;
        at += n as u64;
    }
    Ok(())
}

fn join(dir: &str, name: &str) -> String {
    format!("{}/{name}", dir.trim_end_matches('/'))
}

/// Called after every piece of long work with how much it was (bytes copied, files removed): the caller may let others at
/// the file system meanwhile. False ends the work with [`VfsError::Busy`].
pub type Moved<'a> = &'a mut dyn FnMut(u64) -> bool;

fn go_on(moved: &mut dyn FnMut(u64) -> bool, n: u64) -> Result<()> {
    if moved(n) { Ok(()) } else { Err(VfsError::Busy) }
}

/// Copies one regular file to a new name; a failed copy is removed.
pub fn copy_file(fs: &mut dyn FileSystem, from: &str, to: &str) -> Result<()> {
    copy_file_with(fs, from, to, &mut |_| true)
}
fn copy_file_with(fs: &mut dyn FileSystem, from: &str, to: &str, moved: Moved<'_>) -> Result<()> {
    let e = fs.stat(from)?;
    if e.kind != FileKind::File {
        return Err(VfsError::Unsupported);
    }
    if fs.stat(to).is_ok() {
        return Err(VfsError::Fs(FsError::Exists));
    }
    fs.create_file(to)?;
    let mut buf = vec![0u8; e.size.min(256 << 10) as usize];
    let mut at = 0;
    let mut copy = || {
        while at < e.size {
            let n = fs.read(from, at, &mut buf)?;
            if n == 0 {
                break;
            }
            fs.write(to, at, &buf[..n])?;
            at += n as u64;
            go_on(moved, n as u64)?;
        }
        fs.chmod(to, e.mode)
    };
    let r = copy();
    if r.is_err() {
        let _ = fs.remove(to, false);
    }
    r
}

/// Copies a file, link or directory with everything in it to a new name.
pub fn copy_tree(fs: &mut dyn FileSystem, from: &str, to: &str) -> Result<()> {
    copy_tree_with(fs, from, to, &mut |_| true)
}
/// As [`copy_tree`], a piece at a time.
pub fn copy_tree_with(fs: &mut dyn FileSystem, from: &str, to: &str, moved: Moved<'_>) -> Result<()> {
    if to == from || to.starts_with(&join(from, "")) {
        return Err(VfsError::Fs(FsError::InvalidName));
    }
    let mut todo = Vec::from([(String::from(from), String::from(to))]);
    while let Some((a, b)) = todo.pop() {
        let e = fs.stat(&a)?;
        match e.kind {
            FileKind::File => copy_file_with(fs, &a, &b, moved)?,
            FileKind::Symlink => fs.symlink(e.target.as_deref().unwrap_or(""), &b)?,
            FileKind::Dir => {
                fs.mkdir(&b, e.mode)?;
                todo.extend(fs.read_dir(&a)?.into_iter().map(|c| (join(&a, &c.name), join(&b, &c.name))));
            }
        }
    }
    Ok(())
}

/// Removes a file, link or directory with everything in it.
pub fn remove_tree(fs: &mut dyn FileSystem, path: &str) -> Result<()> {
    remove_tree_with(fs, path, &mut |_| true)
}
/// As [`remove_tree`], a file at a time.
pub fn remove_tree_with(fs: &mut dyn FileSystem, path: &str, moved: Moved<'_>) -> Result<()> {
    if fs.stat(path)?.kind != FileKind::Dir {
        return fs.remove(path, false);
    }
    let (mut dirs, mut next) = (Vec::from([String::from(path)]), 0);
    while let Some(d) = dirs.get(next).cloned() {
        next += 1;
        for e in fs.read_dir(&d)? {
            if e.kind == FileKind::Dir {
                dirs.push(join(&d, &e.name));
            } else {
                fs.remove(&join(&d, &e.name), false)?;
                go_on(moved, 1)?;
            }
        }
    }
    dirs.iter().rev().try_for_each(|d| fs.remove(d, true))
}

/// Moves a file or tree, copying when the two names are on different volumes.
pub fn move_tree(fs: &mut dyn FileSystem, from: &str, to: &str) -> Result<()> {
    move_tree_with(fs, from, to, &mut |_| true)
}
/// As [`move_tree`], a piece at a time.
pub fn move_tree_with(fs: &mut dyn FileSystem, from: &str, to: &str, moved: Moved<'_>) -> Result<()> {
    match fs.rename(from, to) {
        Err(VfsError::CrossDevice) => {
            if let Err(e) = copy_tree_with(fs, from, to, moved) {
                let _ = remove_tree(fs, to);
                return Err(e);
            }
            remove_tree(fs, from)
        }
        r => r,
    }
}

/// Creates a directory and what leads to it; existing ones are fine.
pub fn make_dirs(fs: &mut dyn FileSystem, path: &str) -> Result<()> {
    for (i, _) in path.match_indices('/').skip(1).chain(core::iter::once((path.len(), ""))) {
        match fs.stat(&path[..i]) {
            Ok(_) => {}
            Err(VfsError::Fs(FsError::NotFound)) => fs.mkdir(&path[..i], 0o755)?,
            Err(e) => return Err(e),
        }
    }
    Ok(())
}
