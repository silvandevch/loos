//! The btrfs root file system: `loos-btrfs-ops` on the kernel's disks. The kernel mounts the root volume through this
//! module; it depends on nothing but the kernel, because everything else is on that volume.
#![no_std]
extern crate alloc;

use alloc::boxed::Box;
use alloc::string::{String, ToString};
use alloc::{format, vec};
use kernel::block::{Later, Part};
use kernel::tree::{self, FsDriver, Mounted, Probe};
use loos_btrfs_ops::dev::{Dev, DevError};
use loos_btrfs_ops::mkfs;
use loos_btrfs_ops::rwfs::BtrfsFs;
use loos_btrfs_ops::volume::Super;
use loos_fs::BlockDev;

/// The volume's partition. The writer flushes where the order of writes matters.
struct Disk(Later);
impl Dev for Disk {
    fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> Result<(), DevError> {
        self.0.read_at(offset, buf).map_err(|_| DevError::Io)
    }
    fn write_at(&mut self, offset: u64, buf: &[u8]) -> Result<(), DevError> {
        self.0.write_at(offset, buf).map_err(|_| DevError::Io)
    }
    fn flush(&mut self) -> Result<(), DevError> {
        self.0.flush().map_err(|_| DevError::Io)
    }
    fn len(&self) -> u64 {
        self.0 .0.len
    }
    fn handle(&self) -> Option<Box<dyn Dev + Send>> {
        Some(Box::new(Disk(self.0)))
    }
}

struct Btrfs;
static BTRFS: Btrfs = Btrfs;

extern "C" {
    fn krandom(out: *mut u8, n: usize);
    fn rtc_unix() -> u64;
}

impl FsDriver for Btrfs {
    fn name(&self) -> &'static str {
        "btrfs"
    }
    /// Reads the first intact superblock copy.
    fn probe(&self, dev: &mut Part) -> Option<Probe> {
        let mut raw = vec![0; 4096];
        let s = [64 << 10, 64 << 20, 256 << 30].into_iter().find_map(|at| dev.read_at(at, &mut raw).ok().and_then(|()| Super::parse(&raw, at).ok()))?;
        Some(Probe { uuid: s.fsid, label: s.label })
    }
    fn mount(&self, dev: Part) -> Result<Mounted, String> {
        let mut fs = BtrfsFs::open(Disk(Later(dev))).map_err(|e| format!("the btrfs volume on {} cannot be read: {e}", dev.disk.name()))?;
        let (read_only, state) = (fs.why_read_only().map(ToString::to_string), format!("commit {}", fs.generation()));
        fs.on_trouble = Some(|why| kernel::kprintln!("btrfs: the volume is read-only from now on, as of its last commit: {why}"));
        Ok(Mounted { fs: Box::new(fs), read_only, state })
    }
    fn format(&self, dev: Part, label: &str, uuid: [u8; 16]) -> Result<(), String> {
        let mut ids = [[0; 16]; 3];
        for id in &mut ids {
            // SAFETY: fills 16 bytes.
            unsafe { krandom(id.as_mut_ptr(), 16) };
            id[6] = id[6] & 0x0f | 0x40;
            id[8] = id[8] & 0x3f | 0x80;
        }
        // SAFETY: CMOS clock.
        let time = unsafe { rtc_unix() };
        mkfs::format(&mut Disk(Later(dev)), &mkfs::Params { label, fsid: uuid, chunk_tree: ids[0], device: ids[1], subvolume: ids[2], time }).map_err(|e| e.to_string())
    }
}

fn init() -> Result<(), String> {
    tree::FS.set(Some(&BTRFS));
    Ok(())
}

fn exit() -> Result<(), String> {
    if let Ok(root) = tree::root() {
        return Err(format!("the root volume is mounted with it ({root})"));
    }
    tree::FS.set(None);
    Ok(())
}

kernel::module!(init, exit);
