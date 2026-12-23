//! The "LoOS apps" region: snapshots of the changed files, as systems before 2026-12-23 kept them. The btrfs volume
//! has taken over; [`AppSnap`] only reads the last snapshot so that it can be moved there.
//!
//! Sector 0 holds `LOOSAPPS`; two slots of equal size follow from sector 8. A slot is one header sector (magic,
//! sequence number, length, checksum; all little endian) followed by the data. Slots were written alternately and
//! the header last, so a torn write left the previous snapshot.
use crate::parts::{self, le64, sector, Type};
use alloc::vec;
use loos_fs::BlockDev;

/// GPT partition type of the region.
const GPT_TYPE: [u8; 16] = [0x53, 0x4f, 0x6f, 0x4c, 0x70, 0x41, 0x73, 0x70, 0x80, 0x00, 0x4c, 0x6f, 0x4f, 0x53, 0x00, 0x01];
/// MBR partition type of the region.
const MBR_TYPE: u8 = 0xda;

const SECTOR: u64 = 512;
const REGION_MAGIC: &[u8; 8] = b"LOOSAPPS";
/// In place of the magic once the files are on the volume. The snapshots stay.
const RETIRED_MAGIC: &[u8; 8] = b"LOOSMOVD";
const SLOT_MAGIC: &[u8; 8] = b"LSNAP001";
const FIRST_SLOT: u64 = 8;
const MIN_SECTORS: u64 = 2048;
/// Bytes per transfer.
const RUN: usize = 128 * SECTOR as usize;
const FNV_START: u64 = 0xcbf2_9ce4_8422_2325;

fn fnv(h: u64, data: &[u8]) -> u64 {
    data.iter().fold(h, |h, &b| (h ^ u64::from(b)).wrapping_mul(0x100_0000_01b3))
}

#[derive(Clone, Copy)]
struct Head {
    seq: u64,
    len: u64,
    sum: u64,
}

/// An opened region.
pub struct AppSnap<D> {
    dev: D,
    base: u64,
    slot_sectors: u64,
    /// The slot whose data was verified.
    good: Option<(usize, Head)>,
}

impl<D: BlockDev> AppSnap<D> {
    /// Finds the region on a disk: the whole disk, an MBR partition or a GPT partition. Gives the disk back if there is none.
    pub fn find(mut dev: D) -> Result<Self, D> {
        match locate(&mut dev) {
            Some((base, sectors)) => Ok(Self { dev, base, slot_sectors: (sectors - FIRST_SLOT) / 2, good: None }),
            None => Err(dev),
        }
    }

    fn slot_lba(&self, slot: usize) -> u64 {
        self.base + FIRST_SLOT + slot as u64 * self.slot_sectors
    }
    fn capacity(&self) -> u64 {
        (self.slot_sectors - 1) * SECTOR
    }
    fn head(&mut self, slot: usize) -> Option<Head> {
        let lba = self.slot_lba(slot);
        let b = sector(&mut self.dev, lba)?;
        let h = Head { seq: le64(&b, 8), len: le64(&b, 16), sum: le64(&b, 24) };
        (b[..8] == *SLOT_MAGIC && h.len > 0 && h.len <= self.capacity()).then_some(h)
    }
    /// The slot with the newest header, leaving out `skip` (one already found damaged).
    fn newest(&mut self, skip: Option<usize>) -> Option<(usize, Head)> {
        let mut best: Option<(usize, Head)> = None;
        for s in (0..2).filter(|s| Some(*s) != skip) {
            if let Some(h) = self.head(s) {
                if best.is_none_or(|(_, b)| h.seq > b.seq) {
                    best = Some((s, h));
                }
            }
        }
        best
    }
    /// Passes a slot's data to `out` in order; false when the device fails.
    fn read_slot(&mut self, slot: usize, len: u64, out: &mut dyn FnMut(&[u8])) -> bool {
        let mut buf = vec![0u8; RUN];
        let (mut at, mut left) = ((self.slot_lba(slot) + 1) * SECTOR, len);
        while left > 0 {
            let n = left.min(RUN as u64) as usize;
            if self.dev.read_at(at, &mut buf[..n.next_multiple_of(SECTOR as usize)]).is_err() {
                return false;
            }
            out(&buf[..n]);
            at += RUN as u64;
            left -= n as u64;
        }
        true
    }

    /// Picks the newest snapshot whose checksum holds and returns its length. `damaged` is told of each one skipped.
    pub fn verify(&mut self, damaged: &mut dyn FnMut()) -> Option<u64> {
        self.good = None;
        let mut bad = None;
        for _ in 0..2 {
            let (s, h) = self.newest(bad)?;
            let mut sum = FNV_START;
            if self.read_slot(s, h.len, &mut |b| sum = fnv(sum, b)) && sum == h.sum {
                self.good = Some((s, h));
                return Some(h.len);
            }
            damaged();
            bad = Some(s);
        }
        None
    }

    /// Reads the snapshot [`Self::verify`] picked; `out` has the length it returned.
    pub fn load(&mut self, out: &mut [u8]) -> bool {
        let Some((s, h)) = self.good else { return false };
        if out.len() as u64 != h.len {
            return false;
        }
        let mut at = 0;
        self.read_slot(s, h.len, &mut |b| {
            out[at..at + b.len()].copy_from_slice(b);
            at += b.len();
        })
    }

    /// Marks the region as moved, so that it is not found again.
    pub fn retire(&mut self) -> bool {
        let mut b = [0u8; 512];
        b[..8].copy_from_slice(RETIRED_MAGIC);
        self.dev.write_at(self.base * SECTOR, &b).is_ok() && self.dev.flush().is_ok()
    }
}

fn region<D: BlockDev>(dev: &mut D, first: u64, sectors: u64) -> Option<(u64, u64)> {
    let fits = sectors >= MIN_SECTORS && first.checked_add(sectors).is_some_and(|end| end <= dev.len() / SECTOR);
    (fits && sector(dev, first)?[..8] == *REGION_MAGIC).then_some((first, sectors))
}

fn locate<D: BlockDev>(dev: &mut D) -> Option<(u64, u64)> {
    let whole = dev.len() / SECTOR;
    region(dev, 0, whole).or_else(|| {
        let ours = |t| t == Type::Gpt(GPT_TYPE) || t == Type::Mbr(MBR_TYPE);
        parts::list(dev).into_iter().filter(|p| ours(p.ty)).find_map(|p| region(dev, p.first, p.sectors))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec::Vec;
    use loos_fs::MemDev;

    fn put(d: &mut MemDev, at: usize, b: &[u8]) {
        d.data[at..at + b.len()].copy_from_slice(b);
    }
    /// A region at `first` with a snapshot in each slot, the second one newer.
    fn fill(d: &mut MemDev, first: usize, sectors: usize) {
        put(d, first * 512, REGION_MAGIC);
        for (slot, data) in [data(1), data(2)].iter().enumerate() {
            let at = (first + 8 + slot * ((sectors - 8) / 2)) * 512;
            put(d, at, SLOT_MAGIC);
            for (i, v) in [slot as u64 + 1, data.len() as u64, fnv(FNV_START, data)].iter().enumerate() {
                put(d, at + 8 + 8 * i, &v.to_le_bytes());
            }
            put(d, at + 512, data);
        }
    }
    fn data(seed: usize) -> Vec<u8> {
        (0..seed * 70_001).map(|i| (i * 7 + i / 251) as u8 ^ seed as u8).collect()
    }
    fn read(d: &MemDev) -> (Option<Vec<u8>>, usize) {
        let (mut r, mut bad) = (AppSnap::find(d.clone()).ok().expect("region found"), 0);
        let data = r.verify(&mut || bad += 1).map(|n| {
            let mut v = vec![0; n as usize];
            assert!(r.load(&mut v));
            v
        });
        (data, bad)
    }

    #[test]
    fn newest_snapshot_wins_and_a_damaged_one_falls_back() {
        let mut d = MemDev::new(4096 * 512);
        fill(&mut d, 0, 4096);
        assert_eq!(read(&d), (Some(data(2)), 0));
        d.data[(8 + 2044 + 1) * 512 + 5] ^= 1;
        assert_eq!(read(&d), (Some(data(1)), 1));
        d.data[9 * 512] ^= 1;
        assert_eq!(read(&d), (None, 2));
        let mut r = AppSnap::find(d).ok().expect("region found");
        assert!(r.retire());
        assert!(AppSnap::find(r.dev).is_err(), "moved only once");
    }

    #[test]
    fn finds_partitions_and_survives_bad_tables() {
        let mut mbr = MemDev::new(8192 * 512);
        put(&mut mbr, 510, &[0x55, 0xaa]);
        let mut gpt = mbr.clone();
        mbr.data[446 + 16 + 4] = MBR_TYPE;
        put(&mut mbr, 446 + 16 + 8, &2048u32.to_le_bytes());
        put(&mut mbr, 446 + 16 + 12, &4096u32.to_le_bytes());
        assert!(AppSnap::find(mbr.clone()).is_err(), "typed but not formatted");
        fill(&mut mbr, 2048, 4096);
        assert_eq!(read(&mbr).0, Some(data(2)));

        put(&mut gpt, 512, b"EFI PART");
        gpt.data[512 + 72] = 2;
        gpt.data[512 + 80] = 128;
        gpt.data[512 + 84] = 128;
        let e = 1024 + 5 * 128;
        put(&mut gpt, e, &GPT_TYPE);
        put(&mut gpt, e + 32, &2048u64.to_le_bytes());
        put(&mut gpt, e + 40, &6143u64.to_le_bytes());
        fill(&mut gpt, 2048, 4096);
        assert_eq!(read(&gpt).0, Some(data(2)));
        for last in [0u64, u64::MAX] {
            put(&mut gpt, e + 40, &last.to_le_bytes());
            assert!(AppSnap::find(gpt.clone()).is_err());
        }
        gpt.data[512 + 72..512 + 80].fill(0xff);
        assert!(AppSnap::find(gpt).is_err());
    }
}
