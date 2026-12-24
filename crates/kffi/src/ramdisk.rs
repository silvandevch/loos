//! The live system's root volume: a disk whose contents came with the kernel (the `root` boot module). Only the parts of
//! the volume that hold something are in the module, and what is written stays in memory until power-off.
//!
//! Format (`crates/loos-modtool`, `pack`): `LOOSROOT`, then little-endian u64 volume bytes, u64 number of runs, for each
//! run u64 offset and u64 length (both multiples of 4096, ascending), then the runs' data in the same order.
use crate::block::{self, Driver};
use alloc::borrow::Cow;
use alloc::boxed::Box;
use alloc::collections::BTreeMap;
use alloc::vec::Vec;
use core::ops::Range;

const PAGE: u64 = 4096;

struct RamDisk {
    len: u64,
    image: Cow<'static, [u8]>,
    /// Offset in the volume, range in the image.
    runs: Vec<(u64, Range<usize>)>,
    /// Written pages, by number.
    pages: BTreeMap<u64, Box<[u8; PAGE as usize]>>,
}

impl RamDisk {
    fn parse(image: Cow<'static, [u8]>) -> Option<Self> {
        let word = |i: usize| Some(u64::from_le_bytes(image.get(8 + 8 * i..16 + 8 * i)?.try_into().ok()?));
        if !image.starts_with(b"LOOSROOT") {
            return None;
        }
        let (len, n) = (word(0)?, usize::try_from(word(1)?).ok()?);
        let mut at = n.checked_mul(16)?.checked_add(24)?;
        let (mut runs, mut last) = (Vec::new(), 0);
        for i in 0..n {
            let (off, size) = (word(2 + 2 * i)?, word(3 + 2 * i)?);
            let end = off.checked_add(size)?;
            if off < last || off % PAGE != 0 || size % PAGE != 0 || end > len {
                return None;
            }
            last = end;
            let data = at..at.checked_add(size as usize)?;
            image.get(data.clone())?;
            at = data.end;
            runs.push((off, data));
        }
        Some(RamDisk { len, image, runs, pages: BTreeMap::new() })
    }
    /// The page as the image has it.
    fn original(&self, page: u64) -> Option<&[u8]> {
        let at = page * PAGE;
        let (off, data) = self.runs.get(self.runs.partition_point(|r| r.0 <= at).checked_sub(1)?)?;
        self.image[data.clone()].get((at - off) as usize..(at - off + PAGE) as usize)
    }
    /// Splits a transfer into pages: page, offset in it, range of the buffer.
    fn pieces(&self, lba: u64, n: usize) -> Option<impl Iterator<Item = (u64, usize, core::ops::Range<usize>)>> {
        let start = lba.checked_mul(512)?;
        start.checked_add(n as u64).filter(|e| *e <= self.len)?;
        let mut done = 0;
        Some(core::iter::from_fn(move || {
            (done < n).then(|| {
                let at = start + done as u64;
                let (page, off) = (at / PAGE, (at % PAGE) as usize);
                let len = (PAGE as usize - off).min(n - done);
                done += len;
                (page, off, done - len..done)
            })
        }))
    }
}

impl Driver for RamDisk {
    fn read(&mut self, lba: u64, buf: &mut [u8]) -> bool {
        let Some(pieces) = self.pieces(lba, buf.len()) else { return false };
        for (page, off, r) in pieces {
            let n = r.len();
            match self.pages.get(&page).map(|p| &p[..]).or_else(|| self.original(page)) {
                Some(p) => buf[r].copy_from_slice(&p[off..off + n]),
                None => buf[r].fill(0),
            }
        }
        true
    }
    fn write(&mut self, lba: u64, data: &[u8]) -> bool {
        let Some(pieces) = self.pieces(lba, data.len()) else { return false };
        for (page, off, r) in pieces {
            if !self.pages.contains_key(&page) {
                let mut p = Box::new([0; PAGE as usize]);
                if let Some(o) = self.original(page) {
                    p.copy_from_slice(o);
                }
                self.pages.insert(page, p);
            }
            let Some(p) = self.pages.get_mut(&page) else { return false };
            p[off..off + r.len()].copy_from_slice(&data[r]);
        }
        true
    }
    fn flush(&mut self) -> bool {
        true
    }
}

/// Registers the volume in `image` as a disk.
pub(crate) fn attach(image: Cow<'static, [u8]>) -> Option<i32> {
    let d = RamDisk::parse(image)?;
    let sectors = d.len / 512;
    block::register("ram", "LoOS live volume", sectors, true, Box::new(d))
}
