//! Installed apps across restarts: the kernel's disks behind [`loos_vfs::appsnap`], which owns the format.
use alloc::vec::Vec;
use core::ffi::{c_char, c_int, c_void};
use loos_fs::{BlockDev, FsError};
use loos_vfs::appsnap::{self, AppSnap, BeginError};

/// `struct blkdev` in `src/kernel/boot/kernel.h`.
#[repr(C)]
pub struct BlkDev {
    name: [c_char; 24],
    model: [c_char; 48],
    sectors: u64,
    sector_size_ok: c_int,
    read: unsafe extern "C" fn(*mut BlkDev, u64, u32, *mut c_void) -> c_int,
    write: unsafe extern "C" fn(*mut BlkDev, u64, u32, *const c_void) -> c_int,
    drv: *mut c_void,
}

extern "C" {
    fn blk_count() -> c_int;
    fn blk_get(i: c_int) -> *mut BlkDev;
}

/// A registered disk. The registry never frees one.
pub(crate) struct Disk(pub(crate) *mut BlkDev);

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
        // SAFETY: as above.
        unsafe { (*self.0).sectors }.saturating_mul(512)
    }
}

/// The partition type the installer writes (`kernel.h`).
#[no_mangle]
pub static PERSIST_GPT_TYPE: [u8; 16] = appsnap::GPT_TYPE;

/// Installer: prepares an empty apps partition. 0 ok, -1 failed.
#[no_mangle]
pub unsafe extern "C" fn persist_format(d: *mut BlkDev, first: u64, sectors: u64) -> c_int {
    if appsnap::format(&mut Disk(d), first, sectors) { 0 } else { -1 }
}

static mut REGION: Option<AppSnap<Disk>> = None;

/// The apps region of the first disk that has one, looked for until it is found.
fn region() -> Option<&'static mut AppSnap<Disk>> {
    // SAFETY: single-threaded desktop loop, as the rest of the compat state; no reference outlives one call below.
    let r = unsafe { &mut *core::ptr::addr_of_mut!(REGION) };
    if r.is_none() {
        // SAFETY: plain C accessors; the pointers are valid for good.
        *r = unsafe { (0..blk_count()).map(|i| blk_get(i)).filter(|d| !d.is_null() && (**d).sector_size_ok != 0) }.find_map(|d| AppSnap::find(Disk(d)).ok());
    }
    r.as_mut()
}

/// Why [`load`] or [`save`] did not work.
pub enum Error {
    /// No disk has an apps region.
    Missing,
    /// The snapshot does not fit the region.
    TooSmall,
    /// Not enough memory.
    Memory,
    /// The disk failed.
    Io,
}

/// The newest intact snapshot, if there is one.
pub fn load() -> Result<Option<Vec<u8>>, Error> {
    let Some(r) = region() else { return Ok(None) };
    let Some(len) = r.verify(&mut || crate::lin::say("persist: a damaged snapshot was skipped\n")) else { return Ok(None) };
    let len = usize::try_from(len).map_err(|_| Error::Memory)?;
    let mut buf = Vec::new();
    buf.try_reserve_exact(len).map_err(|_| Error::Memory)?;
    buf.resize(len, 0);
    if r.load(&mut buf) { Ok(Some(buf)) } else { Err(Error::Io) }
}

/// Writes a snapshot of `len` bytes; `fill` passes them to its argument and stops when that returns false.
pub fn save(len: u64, fill: impl FnOnce(&mut dyn FnMut(&[u8]) -> bool) -> bool) -> Result<(), Error> {
    let r = region().ok_or(Error::Missing)?;
    r.begin(len).map_err(|e| match e {
        BeginError::Size => Error::TooSmall,
        BeginError::Io => Error::Io,
    })?;
    if fill(&mut |b| r.push(b)) && r.commit() { Ok(()) } else { Err(Error::Io) }
}
