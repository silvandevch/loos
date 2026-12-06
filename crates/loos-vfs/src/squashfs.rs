//! [`loos_fs::squashfs`] as a read-only VFS filesystem (Snap images).

use crate::{FileSystem, VfsError};
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use loos_fs::squashfs::{Kind, Squashfs};
use loos_fs::{BlockDev, Entry, FileKind};

/// Read-only SquashFS mounted as a VFS backend.
pub struct SquashFs<D: BlockDev> {
    fs: Squashfs<D>,
}

impl<D: BlockDev> SquashFs<D> {
    /// Wraps an image.
    pub fn new(dev: D) -> Result<Self, VfsError> {
        Ok(Self { fs: Squashfs::new(dev).map_err(VfsError::Fs)? })
    }

    fn abs(path: &str) -> String {
        if path.starts_with('/') { path.to_string() } else { alloc::format!("/{path}") }
    }

    fn entry(&mut self, name: &str, path: &str) -> Result<Entry, VfsError> {
        let st = self.fs.stat(&Self::abs(path)).map_err(VfsError::Fs)?;
        let kind = match st.kind {
            Kind::Dir => FileKind::Dir,
            Kind::File => FileKind::File,
            Kind::Symlink => FileKind::Symlink,
            Kind::Special => FileKind::File,
        };
        let target = if kind == FileKind::Symlink { self.fs.read_link(&Self::abs(path)).ok() } else { None };
        Ok(Entry { name: name.to_string(), kind, size: st.size, mtime: st.mtime.max(0) as u64, mode: st.mode as u32, uid: 0, gid: 0, target, id: st.ino as u64 })
    }
}

impl<D: BlockDev> FileSystem for SquashFs<D> {
    fn stat(&mut self, path: &str) -> Result<Entry, VfsError> {
        let name = path.rsplit('/').next().unwrap_or("").to_string();
        self.entry(&name, path)
    }

    fn read_dir(&mut self, path: &str) -> Result<Vec<Entry>, VfsError> {
        let list = self.fs.list(&Self::abs(path)).map_err(VfsError::Fs)?;
        let mut out = Vec::with_capacity(list.len());
        for e in list {
            let p = if path == "/" { alloc::format!("/{}", e.name) } else { alloc::format!("{}/{}", path.trim_end_matches('/'), e.name) };
            out.push(self.entry(&e.name, &p)?);
        }
        Ok(out)
    }

    fn read(&mut self, path: &str, offset: u64, buf: &mut [u8]) -> Result<usize, VfsError> {
        let data = self.fs.read_file(&Self::abs(path)).map_err(VfsError::Fs)?;
        let off = offset.min(data.len() as u64) as usize;
        let n = buf.len().min(data.len() - off);
        buf[..n].copy_from_slice(&data[off..off + n]);
        Ok(n)
    }

    fn is_read_only(&self) -> bool {
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use loos_fs::MemDev;

    #[test]
    fn exposes_a_snap_image_through_the_vfs() {
        let img = include_bytes!("../../loos-fs/tests/data/mini-xz.sqfs");
        let mut fs = SquashFs::new(MemDev::from_image(img.to_vec())).unwrap();
        let root = fs.stat("/").unwrap();
        assert_eq!(root.kind, FileKind::Dir);
        let list = fs.read_dir("/").unwrap();
        assert!(list.iter().any(|e| e.name == "hello.txt" && e.kind == FileKind::File));
        let mut b = [0u8; 8];
        let n = fs.read("/hello.txt", 0, &mut b).unwrap();
        assert_eq!(&b[..n], b"hello\n");
        assert!(fs.is_read_only());
    }
}
