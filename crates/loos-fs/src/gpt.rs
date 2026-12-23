//! Writes a GUID partition table: protective MBR, both headers and both copies of the entries. Sectors of 512 bytes.
use crate::{BlockDev, FsError, Result};
use alloc::vec;

/// Type of an EFI system partition, as stored on the disk (first three fields little endian).
pub const TYPE_ESP: [u8; 16] = [0x28, 0x73, 0x2a, 0xc1, 0x1f, 0xf8, 0xd2, 0x11, 0xba, 0x4b, 0x00, 0xa0, 0xc9, 0x3e, 0xc9, 0x3b];
/// Type of a Linux file system partition.
pub const TYPE_LINUX: [u8; 16] = [0xaf, 0x3d, 0xc6, 0x0f, 0x83, 0x84, 0x72, 0x47, 0x8e, 0x79, 0x3d, 0x69, 0xd8, 0x47, 0x7e, 0x4f];

const ENTRIES: usize = 128;
const ENTRY_SECTORS: u64 = 32;
/// First sector a partition can use.
pub const FIRST_USABLE: u64 = 2048;

/// Last sector a partition can use on a disk of this many.
pub fn last_usable(sectors: u64) -> u64 {
    sectors.saturating_sub(ENTRY_SECTORS + 2)
}

/// A partition to write.
#[derive(Clone, Copy, Debug)]
pub struct Partition<'a> {
    /// First sector.
    pub first: u64,
    /// Last sector.
    pub last: u64,
    /// What it is for.
    pub ty: [u8; 16],
    /// Its own identity.
    pub id: [u8; 16],
    /// Up to 35 ASCII characters.
    pub name: &'a str,
}

fn crc32(b: &[u8]) -> u32 {
    !b.iter().fold(!0u32, |c, &x| (0..8).fold(c ^ u32::from(x), |c, _| c >> 1 ^ 0xedb8_8320 & 0u32.wrapping_sub(c & 1)))
}

fn put(b: &mut [u8], at: usize, data: &[u8]) {
    b[at..at + data.len()].copy_from_slice(data);
}

/// Writes the table for the whole of `dev`.
pub fn write<D: BlockDev>(dev: &mut D, disk_id: [u8; 16], parts: &[Partition<'_>]) -> Result<()> {
    let sectors = dev.len() / 512;
    let ok = |i: usize, p: &Partition<'_>| {
        p.first >= FIRST_USABLE && p.first <= p.last && p.last <= last_usable(sectors) && p.ty != [0; 16] && p.id != [0; 16]
            && p.name.is_ascii() && p.name.len() <= 35
            && parts[..i].iter().all(|o| (p.first > o.last || o.first > p.last) && p.id != o.id)
    };
    if sectors < 4096 || disk_id == [0; 16] || parts.len() > ENTRIES || !parts.iter().enumerate().all(|(i, p)| ok(i, p)) {
        return Err(FsError::Unsupported);
    }
    let mut entries = vec![0; ENTRIES * 128];
    for (e, p) in entries.chunks_exact_mut(128).zip(parts) {
        put(e, 0, &p.ty);
        put(e, 16, &p.id);
        put(e, 32, &p.first.to_le_bytes());
        put(e, 40, &p.last.to_le_bytes());
        p.name.bytes().enumerate().for_each(|(i, c)| e[56 + 2 * i] = c);
    }
    let header = |this: u64, other: u64, table: u64| {
        let mut h = [0; 512];
        put(&mut h, 0, b"EFI PART\0\0\x01\0");
        put(&mut h, 12, &92u32.to_le_bytes());
        for (at, v) in [(24, this), (32, other), (40, FIRST_USABLE), (48, last_usable(sectors)), (72, table)] {
            put(&mut h, at, &v.to_le_bytes());
        }
        put(&mut h, 56, &disk_id);
        for (at, v) in [(80, ENTRIES as u32), (84, 128), (88, crc32(&entries))] {
            put(&mut h, at, &v.to_le_bytes());
        }
        let sum = crc32(&h[..92]);
        put(&mut h, 16, &sum.to_le_bytes());
        h
    };
    // The protective MBR: one partition over the whole disk, for tools that do not know GPT.
    let mut mbr = [0; 512];
    put(&mut mbr, 446, &[0, 0, 2, 0, 0xee, 0xff, 0xff, 0xff, 1, 0, 0, 0]);
    put(&mut mbr, 458, &u32::try_from(sectors - 1).unwrap_or(u32::MAX).to_le_bytes());
    put(&mut mbr, 510, &[0x55, 0xaa]);
    let (last, backup) = (sectors - 1, sectors - 1 - ENTRY_SECTORS);
    dev.write_at(0, &mbr)?;
    dev.write_at(512, &header(1, last, 2))?;
    dev.write_at(1024, &entries)?;
    dev.write_at(backup * 512, &entries)?;
    dev.write_at(last * 512, &header(last, 1, backup))
}
