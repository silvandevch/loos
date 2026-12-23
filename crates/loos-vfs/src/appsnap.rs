//! The "LoOS apps" region: snapshots of what the compat file system gained since boot.
//!
//! Sector 0 holds `LOOSAPPS`; two slots of equal size follow from sector 8. A slot is one header sector (magic,
//! sequence number, length, checksum; all little endian) followed by the data. Slots are written alternately and
//! the header goes last, so a torn write leaves the previous snapshot.
use alloc::vec;
use alloc::vec::Vec;
use loos_fs::BlockDev;

/// GPT partition type of the region.
pub const GPT_TYPE: [u8; 16] = [0x53, 0x4f, 0x6f, 0x4c, 0x70, 0x41, 0x73, 0x70, 0x80, 0x00, 0x4c, 0x6f, 0x4f, 0x53, 0x00, 0x01];
/// MBR partition type of the region (`PERSIST_MBR_TYPE` in `kernel.h`).
pub const MBR_TYPE: u8 = 0xda;

const SECTOR: u64 = 512;
const REGION_MAGIC: &[u8; 8] = b"LOOSAPPS";
const SLOT_MAGIC: &[u8; 8] = b"LSNAP001";
const FIRST_SLOT: u64 = 8;
const MIN_SECTORS: u64 = 2048;
/// Bytes per transfer.
const RUN: usize = 128 * SECTOR as usize;
const FNV_START: u64 = 0xcbf2_9ce4_8422_2325;

fn fnv(h: u64, data: &[u8]) -> u64 {
    data.iter().fold(h, |h, &b| (h ^ u64::from(b)).wrapping_mul(0x100_0000_01b3))
}
fn le32(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]])
}
fn le64(b: &[u8], at: usize) -> u64 {
    u64::from(le32(b, at)) | u64::from(le32(b, at + 4)) << 32
}
fn sector<D: BlockDev>(dev: &mut D, lba: u64) -> Option<[u8; 512]> {
    let mut b = [0u8; 512];
    dev.read_at(lba.checked_mul(SECTOR)?, &mut b).ok()?;
    Some(b)
}

/// Why a snapshot could not be started.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BeginError {
    /// The device failed.
    Io,
    /// The snapshot is empty or larger than a slot.
    Size,
}

#[derive(Clone, Copy)]
struct Head {
    seq: u64,
    len: u64,
    sum: u64,
}

struct Writer {
    slot: usize,
    lba: u64,
    head: Head,
    done: u64,
    sum: u64,
    buf: Vec<u8>,
}

/// An opened region.
pub struct AppSnap<D> {
    dev: D,
    base: u64,
    slot_sectors: u64,
    /// The slot whose data was verified or written last.
    good: Option<(usize, Head)>,
    w: Option<Writer>,
}

impl<D: BlockDev> AppSnap<D> {
    /// Finds the region on a disk: the whole disk, an MBR partition or a GPT partition. Gives the disk back if there is none.
    pub fn find(mut dev: D) -> Result<Self, D> {
        match locate(&mut dev) {
            Some((base, sectors)) => Ok(Self { dev, base, slot_sectors: (sectors - FIRST_SLOT) / 2, good: None, w: None }),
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

    /// Starts a snapshot of `len` bytes in the slot that does not hold the current one.
    pub fn begin(&mut self, len: u64) -> Result<(), BeginError> {
        if len == 0 || len > self.capacity() {
            return Err(BeginError::Size);
        }
        let last = self.good.or_else(|| self.newest(None));
        let (slot, seq) = last.map_or((0, 1), |(s, h)| (1 - s, h.seq.wrapping_add(1)));
        // The old header goes first: a torn write leaves no half slot.
        let lba = self.slot_lba(slot);
        self.w = None;
        self.dev.write_at(lba * SECTOR, &[0; 512]).map_err(|_| BeginError::Io)?;
        self.w = Some(Writer { slot, lba: lba + 1, head: Head { seq, len, sum: 0 }, done: 0, sum: FNV_START, buf: Vec::with_capacity(RUN) });
        Ok(())
    }

    fn flush(&mut self) -> bool {
        let Some(w) = self.w.as_mut() else { return false };
        if w.buf.is_empty() {
            return true;
        }
        w.buf.resize(w.buf.len().next_multiple_of(SECTOR as usize), 0);
        if self.dev.write_at(w.lba * SECTOR, &w.buf).is_err() {
            return false;
        }
        w.lba += w.buf.len() as u64 / SECTOR;
        w.buf.clear();
        true
    }

    /// Appends data to the snapshot; false when it exceeds the announced length or the device fails.
    pub fn push(&mut self, mut data: &[u8]) -> bool {
        let Some(w) = self.w.as_mut() else { return false };
        if data.len() as u64 > w.head.len - w.done {
            return false;
        }
        w.sum = fnv(w.sum, data);
        w.done += data.len() as u64;
        while !data.is_empty() {
            let Some(w) = self.w.as_mut() else { return false };
            let (now, rest) = data.split_at(data.len().min(RUN - w.buf.len()));
            w.buf.extend_from_slice(now);
            data = rest;
            if w.buf.len() == RUN && !self.flush() {
                return false;
            }
        }
        true
    }

    /// Finishes the snapshot: the header makes it the current one.
    pub fn commit(&mut self) -> bool {
        if self.w.as_ref().is_none_or(|w| w.done != w.head.len) || !self.flush() || self.dev.flush().is_err() {
            return false;
        }
        let Some(w) = self.w.take() else { return false };
        let head = Head { sum: w.sum, ..w.head };
        let mut b = [0u8; 512];
        b[..8].copy_from_slice(SLOT_MAGIC);
        b[8..16].copy_from_slice(&head.seq.to_le_bytes());
        b[16..24].copy_from_slice(&head.len.to_le_bytes());
        b[24..32].copy_from_slice(&head.sum.to_le_bytes());
        if self.dev.write_at(self.slot_lba(w.slot) * SECTOR, &b).is_err() || self.dev.flush().is_err() {
            return false;
        }
        self.good = Some((w.slot, head));
        true
    }
}

fn region<D: BlockDev>(dev: &mut D, first: u64, sectors: u64) -> Option<(u64, u64)> {
    let fits = sectors >= MIN_SECTORS && first.checked_add(sectors).is_some_and(|end| end <= dev.len() / SECTOR);
    (fits && sector(dev, first)?[..8] == *REGION_MAGIC).then_some((first, sectors))
}

fn locate<D: BlockDev>(dev: &mut D) -> Option<(u64, u64)> {
    let whole = dev.len() / SECTOR;
    if let Some(r) = region(dev, 0, whole) {
        return Some(r);
    }
    let mbr = sector(dev, 0)?;
    if mbr[510..] != [0x55, 0xaa] {
        return None;
    }
    for e in mbr[446..510].chunks_exact(16).filter(|e| e[4] == MBR_TYPE) {
        if let Some(r) = region(dev, u64::from(le32(e, 8)), u64::from(le32(e, 12))) {
            return Some(r);
        }
    }
    let gpt = sector(dev, 1)?;
    let (table, count, size) = (le64(&gpt, 72), le32(&gpt, 80), le32(&gpt, 84));
    if gpt[..8] != *b"EFI PART" || !(128..=512).contains(&size) || count > 128 {
        return None;
    }
    for k in 0..u64::from(count) {
        let off = k * u64::from(size);
        let ents = sector(dev, table.checked_add(off / SECTOR)?)?;
        // An entry that crosses its sector (only odd entry sizes do) is not one of ours.
        let Some(e) = ents.get((off % SECTOR) as usize..).filter(|e| e.len() >= 48 && e[..16] == GPT_TYPE) else { continue };
        let (first, last) = (le64(e, 32), le64(e, 40));
        if let Some(r) = last.checked_sub(first).and_then(|n| region(dev, first, n.checked_add(1)?)) {
            return Some(r);
        }
    }
    None
}

/// Prepares an empty region at `first`.
pub fn format<D: BlockDev>(dev: &mut D, first: u64, sectors: u64) -> bool {
    if sectors < MIN_SECTORS {
        return false;
    }
    let mut b = [0u8; 512];
    for lba in [first + FIRST_SLOT, first + FIRST_SLOT + (sectors - FIRST_SLOT) / 2] {
        if dev.write_at(lba * SECTOR, &b).is_err() {
            return false;
        }
    }
    b[..8].copy_from_slice(REGION_MAGIC);
    dev.write_at(first * SECTOR, &b).is_ok() && dev.flush().is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use loos_fs::MemDev;

    fn open(d: MemDev) -> AppSnap<MemDev> {
        AppSnap::find(d).ok().expect("region found")
    }
    fn blank(sectors: usize) -> MemDev {
        let mut d = MemDev::new(sectors * 512);
        assert!(format(&mut d, 0, sectors as u64));
        d
    }
    fn save(r: &mut AppSnap<MemDev>, data: &[u8]) {
        r.begin(data.len() as u64).unwrap();
        assert!(data.chunks(70_001).all(|c| r.push(c)));
        assert!(r.commit());
    }
    fn read(d: MemDev) -> (Option<Vec<u8>>, usize) {
        let (mut r, mut bad) = (open(d), 0);
        let data = r.verify(&mut || bad += 1).map(|n| {
            let mut v = vec![0; n as usize];
            assert!(r.load(&mut v));
            v
        });
        (data, bad)
    }
    fn data(seed: u8, n: usize) -> Vec<u8> {
        (0..n).map(|i| (i * 7 + i / 251) as u8 ^ seed).collect()
    }

    #[test]
    fn newest_snapshot_wins_and_a_damaged_one_falls_back() {
        let mut r = open(blank(4096));
        assert_eq!(r.verify(&mut || ()), None);
        for (seed, n) in [(1, 200_000), (2, RUN), (3, 513)] {
            save(&mut r, &data(seed, n));
        }
        let mut d = r.dev;
        assert_eq!(read(d.clone()), (Some(data(3, 513)), 0));
        d.data[(FIRST_SLOT as usize + 1) * 512 + 5] ^= 1; // the third save is in slot 0 again
        assert_eq!(read(d), (Some(data(2, RUN)), 1));
    }

    #[test]
    fn an_interrupted_save_keeps_the_previous_snapshot() {
        let mut r = open(blank(4096));
        save(&mut r, b"kept");
        assert!(!r.commit(), "nothing started");
        r.begin(100_000).unwrap();
        assert!(r.push(&data(9, 99_999)));
        assert!(!r.push(b"xx"), "more than announced");
        assert!(!r.commit(), "less than announced");
        assert_eq!(read(r.dev).0.as_deref(), Some(&b"kept"[..]));
    }

    #[test]
    fn sizes_are_checked() {
        let mut r = open(blank(2048));
        let cap = r.capacity();
        assert_eq!((r.begin(0), r.begin(cap + 1)), (Err(BeginError::Size), Err(BeginError::Size)));
        save(&mut r, &data(4, cap as usize));
        save(&mut r, &data(5, cap as usize));
        assert_eq!(read(r.dev).0, Some(data(5, cap as usize)), "full slots do not overlap");
        assert!(!format(&mut MemDev::new(512 * 100), 0, 100));
    }

    #[test]
    fn finds_partitions_and_survives_bad_tables() {
        let mut mbr = MemDev::new(8192 * 512);
        mbr.data[510..512].copy_from_slice(&[0x55, 0xaa]);
        let mut gpt = mbr.clone();
        mbr.data[446 + 16 + 4] = MBR_TYPE;
        mbr.data[446 + 16 + 8..446 + 16 + 12].copy_from_slice(&2048u32.to_le_bytes());
        mbr.data[446 + 16 + 12..446 + 16 + 16].copy_from_slice(&4096u32.to_le_bytes());
        assert!(AppSnap::find(mbr.clone()).is_err(), "typed but not formatted");
        assert!(format(&mut mbr, 2048, 4096));
        assert_eq!(open(mbr).base, 2048);

        gpt.data[512..520].copy_from_slice(b"EFI PART");
        gpt.data[512 + 72] = 2;
        gpt.data[512 + 80] = 128;
        gpt.data[512 + 84] = 128;
        let e = 1024 + 5 * 128;
        gpt.data[e..e + 16].copy_from_slice(&GPT_TYPE);
        gpt.data[e + 32..e + 40].copy_from_slice(&2048u64.to_le_bytes());
        gpt.data[e + 40..e + 48].copy_from_slice(&6143u64.to_le_bytes());
        assert!(format(&mut gpt, 2048, 4096));
        assert_eq!(open(gpt.clone()).slot_sectors, (4096 - 8) / 2);
        for last in [0u64, u64::MAX] {
            gpt.data[e + 40..e + 48].copy_from_slice(&last.to_le_bytes());
            assert!(AppSnap::find(gpt.clone()).is_err());
        }
        gpt.data[512 + 72..512 + 80].fill(0xff);
        assert!(AppSnap::find(gpt).is_err());
    }
}
