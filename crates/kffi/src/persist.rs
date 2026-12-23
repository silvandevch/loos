//! The disks behind the file tree: finds this system's btrfs volume, and the snapshots older systems kept.
use alloc::vec;
use alloc::vec::Vec;
use core::ffi::{c_char, c_int, c_void};
use loos_btrfs_ops::dev::{Dev, DevError};
use loos_btrfs_ops::rwfs::BtrfsFs;
use loos_btrfs_ops::volume::Super;
use loos_fs::{BlockDev, FsError};
use loos_vfs::appsnap::AppSnap;
use loos_vfs::parts;

use crate::install::{self, Volume};
use crate::lin::say;

/// `struct blkdev` in `src/kernel/boot/kernel.h`.
#[repr(C)]
pub struct BlkDev {
    pub(crate) name: [c_char; 24],
    pub(crate) model: [c_char; 48],
    pub(crate) sectors: u64,
    pub(crate) sector_size_ok: c_int,
    read: unsafe extern "C" fn(*mut BlkDev, u64, u32, *mut c_void) -> c_int,
    write: unsafe extern "C" fn(*mut BlkDev, u64, u32, *const c_void) -> c_int,
    drv: *mut c_void,
}

extern "C" {
    fn blk_count() -> c_int;
    fn blk_get(i: c_int) -> *mut BlkDev;
}

/// A registered disk. The registry never frees one.
#[derive(Clone, Copy)]
pub(crate) struct Disk(*mut BlkDev);

impl Disk {
    pub(crate) fn info(&self) -> &BlkDev {
        // SAFETY: registered disks stay; nothing writes these fields after that.
        unsafe { &*self.0 }
    }
}

/// First sector and sector count of a transfer, which must be whole sectors.
fn span(offset: u64, len: usize) -> loos_fs::Result<(u64, u32)> {
    if offset % 512 != 0 || len % 512 != 0 {
        return Err(FsError::Io);
    }
    Ok((offset / 512, u32::try_from(len / 512).map_err(|_| FsError::Io)?))
}

impl BlockDev for Disk {
    fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> loos_fs::Result<()> {
        let (lba, n) = span(offset, buf.len())?;
        // SAFETY: a registered disk with its own driver; buf holds `n` sectors.
        if unsafe { ((*self.0).read)(self.0, lba, n, buf.as_mut_ptr().cast()) } == 0 { Ok(()) } else { Err(FsError::Io) }
    }
    fn write_at(&mut self, offset: u64, buf: &[u8]) -> loos_fs::Result<()> {
        let (lba, n) = span(offset, buf.len())?;
        // SAFETY: as above.
        if unsafe { ((*self.0).write)(self.0, lba, n, buf.as_ptr().cast()) } == 0 { Ok(()) } else { Err(FsError::Io) }
    }
    /// Every disk driver flushes the drive's cache before `write` returns.
    fn flush(&mut self) -> loos_fs::Result<()> {
        Ok(())
    }
    fn len(&self) -> u64 {
        self.info().sectors.saturating_mul(512)
    }
}

/// A partition, or a whole disk.
pub(crate) struct Part {
    disk: Disk,
    start: u64,
    len: u64,
}

impl Part {
    fn at(&self, offset: u64, len: usize) -> Result<u64, DevError> {
        offset.checked_add(len as u64).filter(|end| *end <= self.len).ok_or(DevError::Io)?;
        Ok(self.start + offset)
    }
}

impl Dev for Part {
    fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> Result<(), DevError> {
        let at = self.at(offset, buf.len())?;
        self.disk.read_at(at, buf).map_err(|_| DevError::Io)
    }
    fn write_at(&mut self, offset: u64, buf: &[u8]) -> Result<(), DevError> {
        let at = self.at(offset, buf.len())?;
        self.disk.write_at(at, buf).map_err(|_| DevError::Io)
    }
    fn flush(&mut self) -> Result<(), DevError> {
        self.disk.flush().map_err(|_| DevError::Io)
    }
    fn len(&self) -> u64 {
        self.len
    }
}

pub(crate) fn disk(i: c_int) -> Option<Disk> {
    // SAFETY: plain C accessors.
    unsafe { (0..blk_count()).contains(&i).then(|| blk_get(i)) }.filter(|d| !d.is_null()).map(Disk)
}

/// The disks this kernel can use, with their numbers.
pub(crate) fn disks() -> impl Iterator<Item = (c_int, Disk)> {
    (0..).map_while(|i| Some((i, disk(i)?))).filter(|(_, d)| d.info().sector_size_ok != 0)
}

/// The superblock of a btrfs volume there, from the first intact copy.
fn superblock(p: &mut Part) -> Option<Super> {
    let mut raw = vec![0; 4096];
    [64 << 10, 64 << 20, 256 << 30].into_iter().find_map(|at| p.read_at(at, &mut raw).ok().and_then(|()| Super::parse(&raw, at).ok()))
}

/// This system's volume. Never another one: a disk may hold another Linux. Says what is wrong if an installed
/// system has none that can be used.
pub(crate) fn volume() -> Option<BtrfsFs<Part>> {
    let (known, home) = install::volume();
    if matches!(known, Volume::Live) {
        return None;
    }
    let mut found = Vec::new();
    for (i, mut disk) in disks() {
        let whole = Part { disk, start: 0, len: disk.len() };
        let parts = parts::list(&mut disk).into_iter().map(|p| Part { disk, start: p.first * 512, len: p.sectors * 512 });
        for mut p in core::iter::once(whole).chain(parts) {
            // A system installed before the UUID was recorded has its volume on the disk it starts from.
            let ours = |s: &Super| match known {
                Volume::Uuid(id) => s.fsid == id,
                _ => home == Some(i) && s.label == "LoOS",
            };
            if superblock(&mut p).is_some_and(|s| ours(&s)) {
                found.push((i, p));
            }
        }
    }
    if found.len() > 1 {
        found.retain(|(i, _)| home == Some(*i)); // a copy of the disk is attached
    }
    let r = match (found.pop(), found.is_empty()) {
        (Some((_, p)), true) => BtrfsFs::open(p).map_err(|_| "it cannot be read"),
        (Some(_), false) => Err("there is more than one"),
        (None, _) => Err("it was not found"),
    };
    match r {
        Ok(fs) => {
            if let Some(why) = fs.why_read_only() {
                say(&alloc::format!("vfs: the system volume is READ-ONLY: {why}\n"));
            } else {
                say(&alloc::format!("vfs: system volume mounted, commit {}\n", fs.generation()));
            }
            Some(fs)
        }
        Err(why) => {
            say(&alloc::format!("vfs: no system volume ({why}); changes will be lost at power-off\n"));
            None
        }
    }
}

/// Passes the newest intact snapshot of an older system to `take`, and marks it as moved when that says so. An installed
/// system kept it on the disk it starts from; one on another disk belongs to another system.
pub(crate) fn move_snapshot(take: impl FnOnce(&[u8]) -> bool) {
    let home = install::volume().1;
    let Some(mut r) = disks().filter(|(i, _)| home.is_none_or(|h| h == *i)).find_map(|(_, d)| AppSnap::find(d).ok()) else { return };
    let mut damaged = false;
    let len = r.verify(&mut || {
        damaged = true;
        say("persist: a damaged snapshot was skipped\n");
    });
    if len.is_none() && damaged {
        return say("persist: no snapshot on the old apps partition is intact; it is left as it is\n");
    }
    let mut data = Vec::new();
    if let Some(len) = len {
        if usize::try_from(len).is_err() || data.try_reserve_exact(len as usize).is_err() {
            return say("persist: not enough memory to move the files of the old apps partition\n");
        }
        data.resize(len as usize, 0);
        if !r.load(&mut data) {
            return say("persist: the old apps partition could not be read\n");
        }
    }
    if take(&data) && !r.retire() {
        say("persist: the old apps partition could not be marked as moved\n");
    }
}
