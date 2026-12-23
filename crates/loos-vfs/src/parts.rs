//! The partitions of a disk, from its GPT or MBR.
use alloc::vec::Vec;
use loos_fs::BlockDev;

const SECTOR: u64 = 512;

/// The type a partition table gives a partition.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Type {
    /// GPT, as on the disk.
    Gpt([u8; 16]),
    /// MBR.
    Mbr(u8),
}

/// A partition, inside its disk.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Part {
    /// First sector.
    pub first: u64,
    /// Number of sectors.
    pub sectors: u64,
    /// What it is for.
    pub ty: Type,
}

/// Little-endian number at a byte offset.
pub fn le32(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]])
}
/// Little-endian number at a byte offset.
pub fn le64(b: &[u8], at: usize) -> u64 {
    u64::from(le32(b, at)) | u64::from(le32(b, at + 4)) << 32
}
/// One sector.
pub fn sector<D: BlockDev>(dev: &mut D, lba: u64) -> Option<[u8; 512]> {
    let mut b = [0u8; 512];
    dev.read_at(lba.checked_mul(SECTOR)?, &mut b).ok()?;
    Some(b)
}

/// The partitions; none for a disk without a table. Entries that reach past the end of the disk are left out.
pub fn list<D: BlockDev>(dev: &mut D) -> Vec<Part> {
    let mut out = Vec::new();
    let Some(mbr) = sector(dev, 0).filter(|b| b[510..] == [0x55, 0xaa]) else { return out };
    match sector(dev, 1).filter(|b| b[..8] == *b"EFI PART") {
        Some(head) => gpt(dev, &head, &mut out),
        None => out.extend(mbr[446..510].chunks_exact(16).map(|e| Part { first: le32(e, 8).into(), sectors: le32(e, 12).into(), ty: Type::Mbr(e[4]) })),
    }
    let end = dev.len() / SECTOR;
    out.retain(|p| p.first > 0 && p.sectors > 0 && p.first.checked_add(p.sectors).is_some_and(|e| e <= end));
    out
}

fn gpt<D: BlockDev>(dev: &mut D, head: &[u8; 512], out: &mut Vec<Part>) {
    let (table, count, size) = (le64(head, 72), le32(head, 80), le32(head, 84));
    if !(128..=512).contains(&size) || count > 128 {
        return;
    }
    for off in (0..u64::from(count)).map(|k| k * u64::from(size)) {
        let Some(ents) = table.checked_add(off / SECTOR).and_then(|lba| sector(dev, lba)) else { return };
        // An entry that crosses its sector (only odd entry sizes do) is not one of ours.
        let Some(e) = ents.get((off % SECTOR) as usize..).filter(|e| e.len() >= 48) else { continue };
        let mut ty = [0; 16];
        ty.copy_from_slice(&e[..16]);
        let (first, last) = (le64(e, 32), le64(e, 40));
        if let Some(sectors) = last.checked_sub(first).and_then(|n| n.checked_add(1)).filter(|_| ty != [0; 16]) {
            out.push(Part { first, sectors, ty: Type::Gpt(ty) });
        }
    }
}
