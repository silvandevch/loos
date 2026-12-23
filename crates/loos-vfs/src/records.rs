//! The contents of an [`crate::appsnap`] snapshot: a stream of records that says how the tree differs from the boot image.
use crate::{ops, FileSystem, VfsError};
use alloc::string::String;
use loos_fs::{FileKind, FsError};

/// Kind, mode, mtime, path length, data length.
const HEAD: usize = 25;
const FILE: u8 = 1;
const DIR: u8 = 2;
const LINK: u8 = 3;
/// A name deleted from the boot image. Most snapshots have none of these.
const DELETED: u8 = 4;

fn apply(fs: &mut dyn FileSystem, kind: u8, path: &str, body: &[u8]) -> Result<(), VfsError> {
    let old = match fs.stat(path) {
        Ok(e) => Some(e.kind),
        Err(VfsError::Fs(FsError::NotFound)) => None,
        Err(e) => return Err(e),
    };
    if old.is_some() && !(kind == DIR && old == Some(FileKind::Dir)) {
        ops::remove_tree(fs, path)?;
    }
    match kind {
        DELETED => return Ok(()),
        DIR => return ops::make_dirs(fs, path),
        _ => {}
    }
    match path.rfind('/') {
        Some(i) if i > 0 => ops::make_dirs(fs, &path[..i])?,
        _ => {}
    }
    if kind == LINK {
        return fs.symlink(core::str::from_utf8(body).map_err(|_| VfsError::InvalidPath)?, path);
    }
    fs.create_file(path)?;
    for (i, part) in body.chunks(1 << 20).enumerate() {
        fs.write(path, (i as u64) << 20, part)?;
    }
    Ok(())
}

/// Applies a stream to `fs`, with each path put through `place`. Returns the number of records, or what stopped it (`InvalidPath` for a malformed stream).
pub fn import(fs: &mut dyn FileSystem, mut data: &[u8], place: &dyn Fn(&str) -> String) -> Result<usize, VfsError> {
    let mut n = 0;
    while !data.is_empty() {
        let (kind, mode, mtime, path, body, rest) = parse(data).ok_or(VfsError::InvalidPath)?;
        let path = &place(path);
        apply(fs, kind, path, body)?;
        if matches!(kind, FILE | DIR) {
            fs.chmod(path, mode)?;
        }
        if kind != DELETED {
            fs.set_mtime(path, mtime)?;
        }
        data = rest;
        n += 1;
    }
    Ok(n)
}

type Record<'a> = (u8, u32, u64, &'a str, &'a [u8], &'a [u8]);

fn parse(data: &[u8]) -> Option<Record<'_>> {
    let h = data.get(..HEAD)?;
    let mode = u32::from_le_bytes(h[1..5].try_into().ok()?);
    let mtime = u64::from_le_bytes(h[5..13].try_into().ok()?);
    let plen = u32::from_le_bytes(h[13..17].try_into().ok()?) as usize;
    let dlen = usize::try_from(u64::from_le_bytes(h[17..25].try_into().ok()?)).ok()?;
    let body = HEAD.checked_add(plen)?;
    let end = body.checked_add(dlen)?;
    let path = core::str::from_utf8(data.get(HEAD..body)?).ok()?;
    let valid = (FILE..=DELETED).contains(&h[0]) && path != "/" && crate::normalize_absolute(path).is_ok_and(|n| n == path);
    valid.then_some((h[0], mode, mtime, path, data.get(body..end)?, &data[end..]))
}
