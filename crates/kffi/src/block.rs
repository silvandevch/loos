//! The disks. Whatever drives one (a storage module, the RAM disk) registers it here; everything else reads and writes
//! through [`Disk`].
use alloc::boxed::Box;
use alloc::string::String;
use core::cell::UnsafeCell;
use core::ops::Range;
use core::sync::atomic::{AtomicBool, Ordering};
use loos_ksync::SpinLock;
use loos_fs::{BlockDev, FsError};

/// A disk driver's half: whole 512-byte sectors. What was written may be lost with the power until [`Driver::flush`].
pub trait Driver {
    fn read(&mut self, lba: u64, buf: &mut [u8]) -> bool;
    fn write(&mut self, lba: u64, data: &[u8]) -> bool;
    fn flush(&mut self) -> bool;
}

struct Entry {
    name: String,
    model: String,
    sectors: u64,
    usable: bool,
    driver: Box<dyn Driver>,
}

const MAX_DISKS: usize = 16;

struct Registry(UnsafeCell<[Option<Entry>; MAX_DISKS]>);
// SAFETY: changed with the kernel lock held. A driver is used under [`TALKING`], also by a commit that is
// written beside other work ([`Later`]); its disk holds the root volume and is not removed meanwhile.
unsafe impl Sync for Registry {}
/// One processor at a time talks to the disks: two of them can be on one controller. The crash path does not ask: whoever
/// has the lock never gives it back.
static TALKING: SpinLock<()> = SpinLock::new(());
static CRASHED: AtomicBool = AtomicBool::new(false);
/// From here on only the caller runs.
pub(crate) fn crashed() {
    CRASHED.store(true, Ordering::Relaxed);
}
static DISKS: Registry = Registry(UnsafeCell::new([const { None }; MAX_DISKS]));
fn slots() -> &'static mut [Option<Entry>; MAX_DISKS] {
    // SAFETY: see the Sync impl; references are not kept.
    unsafe { &mut *DISKS.0.get() }
}

/// Adds a disk called `<prefix><n>`; `usable` is false for sector sizes other than 512 bytes. Its number stays its own
/// until it is removed.
pub fn register(prefix: &str, model: &str, sectors: u64, usable: bool, driver: Box<dyn Driver>) -> Option<i32> {
    let name = (0..).map(|k| alloc::format!("{prefix}{k}")).find(|n| !slots().iter().flatten().any(|d| d.name == *n))?;
    let i = slots().iter().position(Option::is_none)?;
    crate::kprintln!("  {name}: {model}, {} MiB", sectors >> 11);
    slots()[i] = Some(Entry { name, model: model.trim().into(), sectors, usable, driver });
    Some(i as i32)
}

/// Removes a disk; its driver is dropped. Refused while the root volume is on it.
pub fn unregister(i: i32) -> Result<(), String> {
    if crate::tree::root_disk() == Some(i) {
        return Err(alloc::format!("{} holds the root volume", Disk(i).name()));
    }
    crate::dump::forget(i);
    if let Some(s) = slots().get_mut(i as usize) {
        *s = None;
    }
    Ok(())
}

/// Whether a disk's driver has its code in `range`.
pub(crate) fn used_by(range: &Range<usize>) -> bool {
    // The first word of a vtable is the destructor; the vtable itself lies in the module too.
    slots().iter().flatten().any(|d| {
        // SAFETY: a wide pointer is two words: data, vtable.
        let [_, vtable]: [usize; 2] = unsafe { core::mem::transmute(core::ptr::from_ref::<dyn Driver>(&*d.driver)) };
        range.contains(&vtable)
    })
}

/// A disk, by its number. Transfers fail once it is removed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Disk(i32);

impl Disk {
    fn entry(&self) -> Option<&'static mut Entry> {
        slots().get_mut(self.0 as usize)?.as_mut()
    }
    pub fn number(&self) -> i32 {
        self.0
    }
    pub fn name(&self) -> String {
        self.entry().map_or_else(|| "removed".into(), |e| e.name.clone())
    }
    pub fn model(&self) -> String {
        self.entry().map_or_else(String::new, |e| e.model.clone())
    }
    /// 512-byte sectors.
    pub fn sectors(&self) -> u64 {
        self.entry().map_or(0, |e| e.sectors)
    }
    pub fn usable(&self) -> bool {
        self.entry().is_some_and(|e| e.usable)
    }
}

/// First sector of a transfer, which must be whole sectors.
fn sector_of(offset: u64, len: usize) -> loos_fs::Result<u64> {
    if offset % 512 == 0 && len % 512 == 0 { Ok(offset / 512) } else { Err(FsError::Io) }
}

impl Disk {
    /// Runs `f` with the driver, for nobody else at the same time.
    fn with(&self, f: impl FnOnce(&mut dyn Driver) -> bool) -> loos_fs::Result<()> {
        let e = self.entry().ok_or(FsError::Io)?;
        let _held = (!CRASHED.load(Ordering::Relaxed)).then(|| TALKING.lock());
        if f(&mut *e.driver) { Ok(()) } else { Err(FsError::Io) }
    }
}

/// Writes are on the medium when they return.
impl BlockDev for Disk {
    fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> loos_fs::Result<()> {
        let lba = sector_of(offset, buf.len())?;
        self.with(|d| d.read(lba, buf))
    }
    fn write_at(&mut self, offset: u64, buf: &[u8]) -> loos_fs::Result<()> {
        let lba = sector_of(offset, buf.len())?;
        self.with(|d| d.write(lba, buf) && d.flush())
    }
    /// Nothing is left to do.
    fn flush(&mut self) -> loos_fs::Result<()> {
        Ok(())
    }
    fn len(&self) -> u64 {
        self.sectors().saturating_mul(512)
    }
}

/// A partition, or a whole disk. Offsets are bytes from its start.
#[derive(Clone, Copy)]
pub struct Part {
    pub disk: Disk,
    pub start: u64,
    pub len: u64,
}

impl Part {
    pub fn whole(disk: Disk) -> Self {
        Part { disk, start: 0, len: disk.len() }
    }
    fn at(&self, offset: u64, len: usize) -> loos_fs::Result<u64> {
        offset.checked_add(len as u64).filter(|end| *end <= self.len).ok_or(FsError::Io)?;
        Ok(self.start + offset)
    }
}

impl BlockDev for Part {
    fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> loos_fs::Result<()> {
        let at = self.at(offset, buf.len())?;
        self.disk.read_at(at, buf)
    }
    fn write_at(&mut self, offset: u64, buf: &[u8]) -> loos_fs::Result<()> {
        let at = self.at(offset, buf.len())?;
        self.disk.write_at(at, buf)
    }
    fn flush(&mut self) -> loos_fs::Result<()> {
        self.disk.flush()
    }
    fn len(&self) -> u64 {
        self.len
    }
}

/// A partition for a file system that says itself when its writes have to be on the medium: they may not be before
/// [`Later::flush`]. It can be used beside other work, without the kernel lock.
#[derive(Clone, Copy)]
pub struct Later(pub Part);

impl Later {
    pub fn read_at(&self, offset: u64, buf: &mut [u8]) -> loos_fs::Result<()> {
        let lba = sector_of(self.0.at(offset, buf.len())?, buf.len())?;
        self.0.disk.with(|d| d.read(lba, buf))
    }
    /// In pieces, between which others get at the disk.
    pub fn write_at(&self, offset: u64, buf: &[u8]) -> loos_fs::Result<()> {
        let lba = sector_of(self.0.at(offset, buf.len())?, buf.len())?;
        const PIECE: usize = 256 << 10;
        buf.chunks(PIECE).enumerate().try_for_each(|(i, c)| self.0.disk.with(|d| d.write(lba + (i * PIECE / 512) as u64, c)))
    }
    pub fn flush(&self) -> loos_fs::Result<()> {
        self.0.disk.with(|d| d.flush())
    }
}

/// A disk in transfers every controller accepts, with a [`crate::thread::pause`] in between.
pub struct Chunked(pub Disk);

impl BlockDev for Chunked {
    fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> loos_fs::Result<()> {
        for (i, c) in buf.chunks_mut(64 << 10).enumerate() {
            self.0.read_at(offset + ((i as u64) << 16), c)?;
            crate::thread::pause();
        }
        Ok(())
    }
    fn write_at(&mut self, offset: u64, buf: &[u8]) -> loos_fs::Result<()> {
        for (i, c) in buf.chunks(64 << 10).enumerate() {
            self.0.write_at(offset + ((i as u64) << 16), c)?;
            crate::thread::pause();
        }
        Ok(())
    }
    fn flush(&mut self) -> loos_fs::Result<()> {
        self.0.flush()
    }
    fn len(&self) -> u64 {
        self.0.len()
    }
}

pub fn disk(i: i32) -> Option<Disk> {
    Some(Disk(i)).filter(|d| d.entry().is_some())
}
/// Every disk.
pub fn all() -> impl Iterator<Item = Disk> {
    (0..MAX_DISKS as i32).filter_map(disk)
}
/// The disks this kernel can use, with their numbers.
pub fn disks() -> impl Iterator<Item = (i32, Disk)> {
    all().filter(Disk::usable).map(|d| (d.0, d))
}

/// For a storage module's `exit`: removes its disks. Refused, with nothing removed, while the root volume is on one.
pub fn unregister_all(numbers: &mut alloc::vec::Vec<i32>) -> Result<(), String> {
    if let Some(i) = numbers.iter().find(|i| crate::tree::root_disk() == Some(**i)) {
        return unregister(*i);
    }
    numbers.drain(..).try_for_each(unregister)
}
