//! File-backed block device (a loop device without the kernel ioctl).
//!
//! Package images (Snap, ISO, disk images) live as files in the Linux view. This adapter exposes
//! one as a [`BlockDev`] so `loos-fs` readers such as SquashFS can consume it directly. It is
//! read/write when the underlying file is writable; SquashFS uses only the read half.

use crate::errno::EIO;
use alloc::string::{String, ToString};
use crate::fs::LinFs;
use loos_fs::{BlockDev, FsError, Result};

/// A file in a [`LinFs`] seen as a byte-addressed block device.
pub struct LoopDev<'a, F: LinFs> {
    fs: &'a mut F,
    path: String,
    len: u64,
}

impl<'a, F: LinFs> LoopDev<'a, F> {
    /// Opens `path` and captures its current length.
    pub fn new(fs: &'a mut F, path: &str) -> core::result::Result<Self, i64> {
        let st = fs.lstat(path)?;
        if st.kind != crate::fs::Kind::File {
            return Err(EIO);
        }
        Ok(Self { fs, path: path.to_string(), len: st.size })
    }

    /// The backing path.
    pub fn path(&self) -> &str {
        &self.path
    }
}

impl<F: LinFs> BlockDev for LoopDev<'_, F> {
    fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> Result<()> {
        if offset.checked_add(buf.len() as u64).is_none_or(|e| e > self.len) {
            return Err(FsError::Io);
        }
        let n = self.fs.read(&self.path, offset, buf).map_err(|_| FsError::Io)?;
        if n != buf.len() {
            return Err(FsError::Io);
        }
        Ok(())
    }

    fn write_at(&mut self, offset: u64, buf: &[u8]) -> Result<()> {
        let n = self.fs.write(&self.path, offset, buf).map_err(|_| FsError::Io)?;
        if n != buf.len() {
            return Err(FsError::Io);
        }
        self.len = self.len.max(offset + buf.len() as u64);
        Ok(())
    }

    fn flush(&mut self) -> Result<()> {
        Ok(())
    }

    fn len(&self) -> u64 {
        self.len
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fs::MemFs;
    use loos_fs::squashfs::{Kind, Squashfs};

    #[test]
    fn squashfs_over_a_file_loop() {
        let mut fs = MemFs::new();
        fs.add_file("/hello.snap", include_bytes!("../../loos-fs/tests/data/mini-xz.sqfs"), 0o644);
        let mut dev = LoopDev::new(&mut fs, "/hello.snap").unwrap();
        // Build the reader while the file handle borrow is alive.
        let mut sq = Squashfs::new(dev).unwrap();
        let list = sq.list("/").unwrap();
        assert!(list.iter().any(|e| e.name == "hello.txt" && e.kind == Kind::File));
    }
}
