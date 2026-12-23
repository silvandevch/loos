//! Makes an empty single-device volume: what `mkfs.btrfs -d single -m single` leaves on a fresh disk, minus the
//! optional uuid and free-space trees. `btrfs check` accepts it. Physical and logical addresses are the same:
//!
//! `0x10000` superblock | `0x100000` SYSTEM chunk (4 MiB: chunk tree) | `0x500000` METADATA chunk (32 MiB: extent, dev,
//! fs, root, csum and data-reloc trees) | 64 MiB superblock mirror | 72 MiB DATA chunk (64 MiB, clipped to the device).
use crate::dev::Dev;
use crate::error::{Error, Result};
use alloc::vec;
use alloc::vec::Vec;
use loos_btrfs::{crc32c, crc32c_raw};

/// Smallest device accepted.
pub const MIN_BYTES: u64 = 128 << 20;

/// Identity of the new volume.
pub struct Params<'a> {
    /// Up to 255 bytes; the rest is cut off.
    pub label: &'a str,
    pub fsid: [u8; 16],
    pub device: [u8; 16],
    pub chunk_tree: [u8; 16],
    pub subvolume: [u8; 16],
    /// Unix seconds.
    pub time: u64,
}

const NODE: u64 = 16384;
const HEADER: usize = 101;
const SUPER: u64 = 0x1_0000;
const MIRROR: u64 = 0x400_0000;
const SYS: (u64, u64) = (0x10_0000, 0x40_0000);
const META: (u64, u64) = (0x50_0000, 0x200_0000);
const DATA: (u64, u64) = (0x480_0000, 0x400_0000);

const T_ROOT: u64 = 1;
const T_EXTENT: u64 = 2;
const T_CHUNK: u64 = 3;
const T_DEV: u64 = 4;
const T_FS: u64 = 5;
const ROOT_DIR: u64 = 6;
const T_CSUM: u64 = 7;
const T_DATA_RELOC: u64 = -9i64 as u64;
const FIRST: u64 = 256;

const INODE_ITEM: u8 = 1;
const INODE_REF: u8 = 12;
const DIR_ITEM: u8 = 84;
const ROOT_ITEM: u8 = 132;
const METADATA_ITEM: u8 = 169;
const TREE_BLOCK_REF: u8 = 176;
const BLOCK_GROUP: u8 = 192;
const DEV_EXTENT: u8 = 204;
const DEV_ITEM: u8 = 216;
const CHUNK_ITEM: u8 = 228;

const BG_DATA: u64 = 1;
const BG_SYSTEM: u64 = 2;
const BG_METADATA: u64 = 4;

fn put(b: &mut [u8], at: usize, data: &[u8]) {
    b[at..at + data.len()].copy_from_slice(data);
}
fn put64(b: &mut [u8], at: usize, v: u64) {
    put(b, at, &v.to_le_bytes());
}
fn put32(b: &mut [u8], at: usize, v: u32) {
    put(b, at, &v.to_le_bytes());
}
fn put16(b: &mut [u8], at: usize, v: u16) {
    put(b, at, &v.to_le_bytes());
}

/// A tree of one leaf. Items are added in ascending key order.
struct Leaf {
    b: Vec<u8>,
    at: u64,
    n: usize,
    end: usize,
}

impl Leaf {
    fn new(p: &Params<'_>, at: u64, owner: u64) -> Self {
        let mut b = vec![0; NODE as usize];
        put(&mut b, 32, &p.fsid);
        put64(&mut b, 48, at);
        put64(&mut b, 56, 1 | 1 << 56); // WRITTEN | MIXED_BACKREF revision
        put(&mut b, 64, &p.chunk_tree);
        put64(&mut b, 80, 1); // generation
        put64(&mut b, 88, owner);
        Leaf { b, at, n: 0, end: NODE as usize }
    }
    fn add(&mut self, object: u64, ty: u8, offset: u64, data: &[u8]) {
        let item = HEADER + self.n * 25;
        self.end -= data.len();
        assert!(self.end >= item + 25, "the fixed layout fits its leaves");
        put(&mut self.b, self.end, data);
        put64(&mut self.b, item, object);
        self.b[item + 8] = ty;
        put64(&mut self.b, item + 9, offset);
        put32(&mut self.b, item + 17, (self.end - HEADER) as u32);
        put32(&mut self.b, item + 21, data.len() as u32);
        self.n += 1;
    }
    fn write<D: Dev>(mut self, dev: &mut D) -> Result<()> {
        put32(&mut self.b, 96, self.n as u32);
        let sum = crc32c(&self.b[32..]);
        put32(&mut self.b, 0, sum);
        Ok(dev.write_at(self.at, &self.b)?)
    }
}

fn inode(time: u64) -> [u8; 160] {
    let mut d = [0; 160];
    put64(&mut d, 0, 1);
    put64(&mut d, 24, NODE);
    put32(&mut d, 40, 1);
    put32(&mut d, 52, 0o040755);
    [112, 124, 136, 148].into_iter().for_each(|at| put64(&mut d, at, time));
    d
}

fn root(at: u64, root_dir: u64, time: u64, uuid: Option<&[u8; 16]>) -> [u8; 439] {
    let mut d = [0; 439];
    put(&mut d, 0, &inode(time));
    put64(&mut d, 160, 1); // generation
    put64(&mut d, 168, root_dir);
    put64(&mut d, 176, at);
    put64(&mut d, 192, NODE); // bytes used
    put32(&mut d, 216, 1); // refs
    put64(&mut d, 239, 1); // generation_v2
    if let Some(u) = uuid {
        put(&mut d, 247, u);
        put64(&mut d, 327, time);
        put64(&mut d, 339, time);
    }
    d
}

fn chunk(p: &Params<'_>, (at, len): (u64, u64), ty: u64) -> [u8; 80] {
    let mut d = [0; 80];
    put64(&mut d, 0, len);
    put64(&mut d, 8, 2);
    put64(&mut d, 16, 65536);
    put64(&mut d, 24, ty);
    put32(&mut d, 32, 65536);
    put32(&mut d, 36, 65536);
    put32(&mut d, 40, 4096);
    put16(&mut d, 44, 1);
    put16(&mut d, 46, 1);
    put64(&mut d, 48, 1);
    put64(&mut d, 56, at);
    put(&mut d, 64, &p.device);
    d
}

fn device(p: &Params<'_>, total: u64, used: u64) -> [u8; 98] {
    let mut d = [0; 98];
    put64(&mut d, 0, 1);
    put64(&mut d, 8, total);
    put64(&mut d, 16, used);
    [24, 28, 32].into_iter().for_each(|at| put32(&mut d, at, 4096));
    put(&mut d, 66, &p.device);
    put(&mut d, 82, &p.fsid);
    d
}

fn extent(owner: u64) -> [u8; 33] {
    let mut d = [0; 33];
    put64(&mut d, 0, 1); // refs
    put64(&mut d, 8, 1); // generation
    put64(&mut d, 16, 2); // TREE_BLOCK
    d[24] = TREE_BLOCK_REF;
    put64(&mut d, 25, owner);
    d
}

fn group(used: u64, flags: u64) -> [u8; 24] {
    let mut d = [0; 24];
    put64(&mut d, 0, used);
    put64(&mut d, 8, FIRST);
    put64(&mut d, 16, flags);
    d
}

fn device_extent(p: &Params<'_>, (at, len): (u64, u64)) -> [u8; 48] {
    let mut d = [0; 48];
    put64(&mut d, 0, T_CHUNK);
    put64(&mut d, 8, FIRST);
    put64(&mut d, 16, at);
    put64(&mut d, 24, len);
    put(&mut d, 32, &p.chunk_tree);
    d
}

fn inode_ref(name: &[u8]) -> Vec<u8> {
    let mut d = vec![0; 10];
    put16(&mut d, 8, name.len() as u16);
    d.extend_from_slice(name);
    d
}

/// Formats `dev`. What was on it before is not wiped, only no longer found.
pub fn format<D: Dev>(dev: &mut D, p: &Params<'_>) -> Result<()> {
    if dev.len() < MIN_BYTES {
        return Err(Error::Invalid("the device is too small for btrfs"));
    }
    let total = dev.len() & !4095;
    let data = (DATA.0, (total - DATA.0 - (1 << 20)).min(DATA.1) & !((1 << 20) - 1)); // leaves the tail alone
    let used = SYS.1 + META.1 + data.1;
    let (a_chunk, a_extent) = (SYS.0, META.0);
    let [a_dev, a_fs, a_root, a_csum, a_reloc] = [1, 2, 3, 4, 5].map(|i| META.0 + i * NODE);

    let mut l = Leaf::new(p, a_chunk, T_CHUNK);
    l.add(1, DEV_ITEM, 1, &device(p, total, used));
    for (c, ty) in [(SYS, BG_SYSTEM), (META, BG_METADATA), (data, BG_DATA)] {
        l.add(FIRST, CHUNK_ITEM, c.0, &chunk(p, c, ty));
    }
    l.write(dev)?;

    let mut l = Leaf::new(p, a_extent, T_EXTENT);
    l.add(a_chunk, METADATA_ITEM, 0, &extent(T_CHUNK));
    l.add(SYS.0, BLOCK_GROUP, SYS.1, &group(NODE, BG_SYSTEM));
    l.add(a_extent, METADATA_ITEM, 0, &extent(T_EXTENT));
    l.add(META.0, BLOCK_GROUP, META.1, &group(6 * NODE, BG_METADATA));
    for (at, owner) in [(a_dev, T_DEV), (a_fs, T_FS), (a_root, T_ROOT), (a_csum, T_CSUM), (a_reloc, T_DATA_RELOC)] {
        l.add(at, METADATA_ITEM, 0, &extent(owner));
    }
    l.add(data.0, BLOCK_GROUP, data.1, &group(0, BG_DATA));
    l.write(dev)?;

    let mut l = Leaf::new(p, a_dev, T_DEV);
    for c in [SYS, META, data] {
        l.add(1, DEV_EXTENT, c.0, &device_extent(p, c));
    }
    l.write(dev)?;

    // Two empty root directories.
    for (at, owner) in [(a_fs, T_FS), (a_reloc, T_DATA_RELOC)] {
        let mut l = Leaf::new(p, at, owner);
        l.add(FIRST, INODE_ITEM, 0, &inode(p.time));
        l.add(FIRST, INODE_REF, FIRST, &inode_ref(b".."));
        l.write(dev)?;
    }
    Leaf::new(p, a_csum, T_CSUM).write(dev)?;

    let mut default = vec![0; 30];
    put64(&mut default, 0, T_FS); // its key: FS_TREE ROOT_ITEM -1
    default[8] = ROOT_ITEM;
    put64(&mut default, 9, !0);
    put64(&mut default, 17, 1); // transaction
    put16(&mut default, 27, 7); // name length
    default[29] = 2; // a directory
    default.extend_from_slice(b"default");
    let mut l = Leaf::new(p, a_root, T_ROOT);
    l.add(T_EXTENT, ROOT_ITEM, 0, &root(a_extent, 0, p.time, None));
    l.add(T_DEV, ROOT_ITEM, 0, &root(a_dev, 0, p.time, None));
    l.add(T_FS, INODE_REF, ROOT_DIR, &inode_ref(b"default"));
    l.add(T_FS, ROOT_ITEM, 0, &root(a_fs, FIRST, p.time, Some(&p.subvolume)));
    l.add(ROOT_DIR, INODE_ITEM, 0, &inode(p.time));
    l.add(ROOT_DIR, INODE_REF, ROOT_DIR, &inode_ref(b".."));
    l.add(ROOT_DIR, DIR_ITEM, crc32c_raw(!1, b"default").into(), &default);
    l.add(T_CSUM, ROOT_ITEM, 0, &root(a_csum, 0, p.time, None));
    l.add(T_DATA_RELOC, ROOT_ITEM, 0, &root(a_reloc, FIRST, p.time, None));
    l.write(dev)?;

    // The superblock last: until then there is no volume here.
    let mut s = vec![0; 4096];
    put(&mut s, 32, &p.fsid);
    put64(&mut s, 56, 1); // WRITTEN
    put(&mut s, 64, b"_BHRfS_M");
    put64(&mut s, 72, 1); // generation
    put64(&mut s, 80, a_root);
    put64(&mut s, 88, a_chunk);
    put64(&mut s, 112, total);
    put64(&mut s, 120, 7 * NODE);
    put64(&mut s, 128, ROOT_DIR);
    put64(&mut s, 136, 1);
    for (at, v) in [(144, 4096), (148, NODE as u32), (152, NODE as u32), (156, 4096), (160, 97)] {
        put32(&mut s, at, v);
    }
    put64(&mut s, 164, 1); // chunk root generation
    put64(&mut s, 188, 0x1 | 0x20 | 0x40 | 0x100); // MIXED_BACKREF | BIG_METADATA | EXTENDED_IREF | SKINNY_METADATA
    put(&mut s, 201, &device(p, total, used));
    put(&mut s, 299, &p.label.as_bytes()[..p.label.len().min(255)]);
    put64(&mut s, 555, !0); // no free-space cache
    put(&mut s, 571, &p.fsid);
    put64(&mut s, 811, FIRST); // the SYSTEM chunk: key, item
    s[819] = CHUNK_ITEM;
    put64(&mut s, 820, SYS.0);
    put(&mut s, 828, &chunk(p, SYS, BG_SYSTEM));
    for at in [MIRROR, SUPER] {
        put64(&mut s, 48, at);
        let sum = crc32c(&s[32..]);
        put32(&mut s, 0, sum);
        dev.write_at(at, &s)?;
    }
    Ok(dev.flush()?)
}
