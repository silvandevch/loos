//! The writable half of a volume: copy-on-write trees, space allocation and the commit.
//!
//! A tree block is never changed where it lies on the disk. The first change in a transaction moves it to free
//! space in memory; [`Store::commit`] writes the moved blocks, makes them durable, and only then writes the
//! superblock that points at them. Space given up in a transaction stays untouched until its commit is durable,
//! so a power cut at any moment leaves either the old state or the new one.
//!
//! The writing itself needs nothing of the store: [`Store::prepare`] ends the transaction and hands out what is to be
//! written ([`Writes`]), the next one can begin at once, and [`Store::finish`] takes in what came of it. Until then the
//! blocks on their way are found in memory, and the space they replace stays untouched.
//!
//! The extent tree describes its own blocks. Changes to it are therefore queued ([`Store::refs`],
//! [`Store::data`]) and applied by the commit, in a loop that ends when applying them moves no more blocks.
use crate::consts::*;
use crate::dev::Dev;
use crate::error::{Error, Result};
use crate::raid::{ChunkMap, Stripe};
use crate::volume::*;
use alloc::boxed::Box;
use alloc::collections::BTreeMap;
use alloc::sync::Arc;
use alloc::vec;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU8, Ordering};
use loos_btrfs::{crc32c, ChecksumAlgorithm};

const SECTOR: u64 = 4096;
const MIB: u64 = 1 << 20;
/// Clean tree blocks kept in memory.
const CACHED_NODES: usize = 1024;
/// Trees this module changes. The root and chunk trees are found through the superblock, the others through the root tree.
const TREES: [u64; 6] = [ROOT_TREE_OBJECTID, EXTENT_TREE_OBJECTID, CHUNK_TREE_OBJECTID, DEV_TREE_OBJECTID, FS_TREE_OBJECTID, CSUM_TREE_OBJECTID];
/// Incompat features whose rules the writer follows. (`MIXED_GROUPS`, RAID and the rest change the format.)
const WRITABLE: u64 = INCOMPAT_MIXED_BACKREF
    | INCOMPAT_COMPRESS_LZO
    | INCOMPAT_COMPRESS_ZSTD
    | INCOMPAT_BIG_METADATA
    | INCOMPAT_EXTENDED_IREF
    | INCOMPAT_SKINNY_METADATA
    | INCOMPAT_NO_HOLES;

enum Body {
    Leaf(Vec<(Key, Vec<u8>)>),
    /// First key, address and generation of every child.
    Inner(Vec<(Key, u64, u64)>),
}

struct Node {
    body: Body,
    level: u8,
    owner: u64,
    /// The transaction that made it. A block of the running transaction is not on the disk yet and may change.
    gen: u64,
    used: u64,
}

impl Node {
    fn size(&self) -> usize {
        match &self.body {
            Body::Leaf(v) => v.iter().map(|(_, d)| ITEM_SIZE + d.len()).sum(),
            Body::Inner(v) => v.len() * KEY_PTR_SIZE,
        }
    }
    fn len(&self) -> usize {
        match &self.body {
            Body::Leaf(v) => v.len(),
            Body::Inner(v) => v.len(),
        }
    }
    fn first(&self) -> Option<Key> {
        match &self.body {
            Body::Leaf(v) => v.first().map(|i| i.0),
            Body::Inner(v) => v.first().map(|i| i.0),
        }
    }
    fn split_off(&mut self, at: usize) -> Node {
        let body = match &mut self.body {
            Body::Leaf(v) => Body::Leaf(v.split_off(at)),
            Body::Inner(v) => Body::Inner(v.split_off(at)),
        };
        Node { body, ..*self }
    }
    /// Where to cut a block that is over `cap`: near the middle, or before the last entry when that is the new
    /// one, so that growing at the end fills blocks. The left part always fits.
    fn cut(&self, cap: usize, at_end: bool) -> usize {
        let n = self.len();
        let size = |i: usize| match &self.body {
            Body::Leaf(v) => ITEM_SIZE + v[i].1.len(),
            Body::Inner(_) => KEY_PTR_SIZE,
        };
        if at_end && self.size() - size(n - 1) <= cap {
            return n - 1;
        }
        let half = self.size() / 2;
        let (mut sum, mut i) = (0, 0);
        while i < n - 1 {
            let s = size(i);
            if i > 0 && (sum + s > cap || sum >= half) {
                break;
            }
            sum += s;
            i += 1;
        }
        i
    }
}

#[derive(Clone, Copy)]
struct Root {
    at: u64,
    level: u8,
    gen: u64,
    /// Bytes in the tree's blocks.
    bytes: u64,
}

/// One block group: a stretch of logical addresses for one kind of data.
struct Group {
    start: u64,
    len: u64,
    flags: u64,
    used: u64,
    /// `used` as the extent tree has it; `None` for a new group.
    stored: Option<u64>,
    free: BTreeMap<u64, u64>,
    /// Sum of `free`.
    room: u64,
}

impl Group {
    fn new(start: u64, len: u64, flags: u64) -> Group {
        Group { start, len, flags, used: 0, stored: None, free: BTreeMap::from([(start, len)]), room: len }
    }
    fn is(&self, flags: u64) -> bool {
        self.flags & BLOCK_GROUP_TYPE_MASK == flags
    }
    /// Takes `[at, at + len)` out of the free space.
    fn take(&mut self, at: u64, len: u64) -> Result<()> {
        let (s, l) = self.free.range(..=at).next_back().map(|(s, l)| (*s, *l)).ok_or(Error::Corrupt("extents overlap"))?;
        if at + len > s + l {
            return Err(Error::Corrupt("extents overlap"));
        }
        self.free.remove(&s);
        self.room -= len;
        if at > s {
            self.free.insert(s, at - s);
        }
        if s + l > at + len {
            self.free.insert(at + len, s + l - at - len);
        }
        Ok(())
    }
    fn give(&mut self, mut at: u64, mut len: u64) {
        self.room += len;
        if let Some((s, l)) = self.free.range(..at).next_back().map(|(s, l)| (*s, *l)).filter(|(s, l)| s + l == at) {
            self.free.remove(&s);
            at = s;
            len += l;
        }
        if let Some(l) = self.free.remove(&(at + len)) {
            len += l;
        }
        self.free.insert(at, len);
    }
    /// The first free space of at least `want` bytes.
    fn find(&self, want: u64) -> Option<u64> {
        self.free.iter().find(|(_, l)| **l >= want).map(|(s, _)| *s)
    }
}

/// A queued change to the reference on a tree block.
#[derive(Clone, Copy, PartialEq)]
enum BlockRef {
    Add { owner: u64, level: u8 },
    Drop { level: u8 },
}

/// Queued changes to the references on a data extent, by (inode, file offset the extent would start at).
struct DataRef {
    len: u64,
    /// Made in this transaction: not in the extent tree yet.
    new: bool,
    delta: BTreeMap<(u64, u64), i64>,
}

/// Everything one commit writes, in order: the pieces (address on the device, bytes), then the superblock copies.
pub struct Writes {
    pieces: Vec<(u64, Arc<Vec<u8>>)>,
    supers: Vec<(u64, Vec<u8>)>,
    state: Arc<AtomicU8>,
}
const WRITING: u8 = 0;
const WRITTEN: u8 = 1;
const FAILED: u8 = 2;

impl Writes {
    /// Writes it all to `dev`. The second and later flushes come before any block of the previous state is reused, and
    /// one superblock copy goes at a time, so that a torn write leaves the other.
    pub fn run(self, dev: &mut dyn Dev) {
        let mut write = || {
            // Blocks next to each other go in one transfer.
            let mut run: (u64, Vec<u8>) = (0, Vec::new());
            for (at, d) in &self.pieces {
                if run.0 + run.1.len() as u64 != *at || run.1.len() + d.len() > MIB as usize {
                    if !run.1.is_empty() {
                        dev.write_at(run.0, &run.1)?;
                    }
                    run = (*at, Vec::new());
                }
                run.1.extend_from_slice(d);
            }
            if !run.1.is_empty() {
                dev.write_at(run.0, &run.1)?;
            }
            dev.flush()?;
            for (at, s) in &self.supers {
                dev.write_at(*at, s)?;
                dev.flush()?;
            }
            Ok::<_, crate::dev::DevError>(())
        };
        let state = if write().is_ok() { WRITTEN } else { FAILED };
        self.state.store(state, Ordering::Release);
    }
}
impl Drop for Writes {
    /// Writes nobody ran did not happen.
    fn drop(&mut self) {
        let _ = self.state.compare_exchange(WRITING, FAILED, Ordering::AcqRel, Ordering::Relaxed);
    }
}

/// A commit on its way to the disk.
struct Flight {
    state: Arc<AtomicU8>,
    gen: u64,
    roots: BTreeMap<u64, Root>,
    /// Space it gave up: free once it is durable.
    pinned: Vec<(u64, u64)>,
    /// File data on its way, by address.
    data: BTreeMap<u64, Arc<Vec<u8>>>,
}

/// See the module text.
pub(crate) struct Store<D: Dev> {
    pub vol: Volume<D>,
    /// Why the volume cannot be written, if so.
    pub read_only: Option<&'static str>,
    /// The running transaction.
    pub gen: u64,
    nodes: BTreeMap<u64, Node>,
    roots: BTreeMap<u64, Root>,
    durable: BTreeMap<u64, Root>,
    groups: Vec<Group>,
    /// Device space in chunks: start, length.
    dev_used: BTreeMap<u64, u64>,
    refs: BTreeMap<u64, BlockRef>,
    data: BTreeMap<u64, DataRef>,
    /// Given up in this transaction.
    pinned: Vec<(u64, u64)>,
    /// File data of this transaction, by address: the commit writes it.
    waiting: BTreeMap<u64, Arc<Vec<u8>>>,
    waiting_bytes: usize,
    flight: Option<Flight>,
    raw_super: Vec<u8>,
    chunk_tree_uuid: [u8; 16],
    tick: u64,
}

impl<D: Dev> Store<D> {
    /// Opens the volume, for writing if every structure on it is one the writer knows how to keep correct.
    pub fn open(dev: D) -> Result<Store<D>> {
        let vol = Volume::open(vec![dev])?;
        let gen = vol.sb.generation + 1;
        let mut s = Store {
            vol,
            read_only: None,
            gen,
            nodes: BTreeMap::new(),
            roots: BTreeMap::new(),
            durable: BTreeMap::new(),
            groups: Vec::new(),
            dev_used: BTreeMap::new(),
            refs: BTreeMap::new(),
            data: BTreeMap::new(),
            pinned: Vec::new(),
            waiting: BTreeMap::new(),
            waiting_bytes: 0,
            flight: None,
            raw_super: Vec::new(),
            chunk_tree_uuid: [0; 16],
            tick: 0,
        };
        for id in TREES {
            let r = match id {
                ROOT_TREE_OBJECTID => Root { at: s.vol.sb.root.bytenr, level: s.vol.sb.root.level, gen: s.vol.sb.generation, bytes: 0 },
                CHUNK_TREE_OBJECTID => Root { at: s.vol.sb.chunk_root.bytenr, level: s.vol.sb.chunk_root.level, gen: s.vol.sb.chunk_root_generation, bytes: 0 },
                _ => match s.vol.root_item(id) {
                    Ok(r) => Root { at: r.bytenr, level: r.level, gen: r.generation, bytes: r.bytes_used },
                    Err(Error::NotFound) if id != FS_TREE_OBJECTID => continue,
                    Err(e) => return Err(e),
                },
            };
            s.roots.insert(id, r);
        }
        s.durable = s.roots.clone();
        s.read_only = match s.prepare_writing() {
            Ok(()) => None,
            Err(Error::Unsupported(why) | Error::Corrupt(why)) => Some(why),
            Err(Error::Io) => Some("a tree could not be read"),
            Err(_) => Some("its trees could not be read"),
        };
        Ok(s)
    }

    fn prepare_writing(&mut self) -> Result<()> {
        let no = |why| Err(Error::Unsupported(why));
        let sb = self.vol.sb.clone();
        if sb.log_root != 0 {
            return no("it has a log to replay");
        }
        if sb.flags & !1 != 0 {
            return no("it is marked as damaged or in conversion");
        }
        if sb.incompat & !WRITABLE != 0 || sb.incompat & INCOMPAT_SKINNY_METADATA == 0 || sb.compat_ro != 0 {
            return no("it uses features the writer does not know");
        }
        if sb.num_devices != 1 || self.vol.alg() != ChecksumAlgorithm::Crc32c || sb.sectorsize as u64 != SECTOR {
            return no("it has several devices, another checksum or another sector size");
        }
        if self.roots.len() != TREES.len() {
            return Err(Error::Corrupt("a tree is missing"));
        }
        if self.vol.chunks().iter().any(|c| c.stripes.len() != 1 || c.flags & BLOCK_GROUP_PROFILE_MASK != 0) {
            return no("it stores blocks more than once");
        }
        let known = [EXTENT_TREE_OBJECTID, DEV_TREE_OBJECTID, FS_TREE_OBJECTID, CSUM_TREE_OBJECTID, UUID_TREE_OBJECTID, DATA_RELOC_TREE_OBJECTID];
        for (k, _) in self.range(ROOT_TREE_OBJECTID, Key::min(0), Key::max(u64::MAX))? {
            if (k.ty == ROOT_ITEM_KEY && !known.contains(&k.objectid)) || k.objectid == BALANCE_OBJECTID {
                return no("it has subvolumes, quotas or an unfinished balance");
            }
        }
        let devid = sb.dev_item.devid;
        let dev = self.vol.dev_mut(devid).ok_or(Error::MissingDevice(devid))?;
        if dev.len() < sb.total_bytes {
            return Err(Error::Corrupt("the partition is smaller than the file system"));
        }
        // The primary superblock, or the mirror the volume was opened from.
        self.raw_super = vec![0; SUPER_INFO_SIZE];
        for at in Volume::<D>::super_offsets(sb.total_bytes) {
            dev.read_at(at, &mut self.raw_super)?;
            if Super::parse(&self.raw_super, at).is_ok_and(|s| s.generation == sb.generation) {
                break;
            }
        }
        for (k, d) in self.range(DEV_TREE_OBJECTID, Key::new(devid, DEV_EXTENT_KEY, 0), Key::new(devid, DEV_EXTENT_KEY, u64::MAX))? {
            if d.len() < 48 {
                return Err(Error::Corrupt("device extent size"));
            }
            self.dev_used.insert(k.offset, le64(&d, 24));
            self.chunk_tree_uuid.copy_from_slice(&d[32..48]);
        }
        self.load_groups()
    }

    /// Works out the free space from the extent tree, and checks that its records are of the kinds
    /// [`Self::commit`] can change.
    fn load_groups(&mut self) -> Result<()> {
        let mut groups: Vec<Group> = self.vol.chunks().iter().map(|c| Group::new(c.logical, c.length, c.flags)).collect();
        let mut counted = vec![0u64; groups.len()];
        let ns = self.vol.nodesize() as u64;
        let mut wrong = None;
        let (root, mut blocks) = (self.vol.tree_root(EXTENT_TREE_OBJECTID)?, BTreeMap::<u64, u64>::new());
        self.vol.walk_tree(root, Key::min(0), Key::max(u64::MAX), &mut |k, d| {
            let i = groups.partition_point(|g| g.start <= k.objectid).wrapping_sub(1);
            let r = match (groups.get_mut(i), k.ty) {
                (None, _) => Err(Error::Corrupt("an extent outside every chunk")),
                (Some(g), BLOCK_GROUP_ITEM_KEY) if d.len() >= 24 && g.start == k.objectid && g.len == k.offset => {
                    g.used = le64(d, 0);
                    g.stored = Some(g.used);
                    Ok(())
                }
                (Some(g), METADATA_ITEM_KEY) if d.len() == 33 && le64(d, 0) == 1 && le64(d, 16) == 2 && d[24] == TREE_BLOCK_REF_KEY => {
                    if k.objectid % ns != 0 {
                        wrong = Some(Error::Unsupported("its tree blocks are not aligned"));
                        return false;
                    }
                    counted[i] += ns;
                    *blocks.entry(le64(d, 25)).or_default() += ns;
                    g.take(k.objectid, ns)
                }
                (Some(g), EXTENT_ITEM_KEY) if d.len() >= 24 && le64(d, 16) == 1 && data_refs(d).is_ok() => {
                    counted[i] += k.offset;
                    g.take(k.objectid, k.offset)
                }
                _ => Err(Error::Unsupported("it has shared or unusual extents")),
            };
            wrong = r.err();
            wrong.is_none()
        })?;
        if let Some(e) = wrong {
            return Err(e);
        }
        if groups.iter().zip(&counted).any(|(g, n)| g.stored != Some(*n)) {
            return Err(Error::Corrupt("the space count is wrong"));
        }
        for (id, r) in &mut self.roots {
            r.bytes = blocks.get(id).copied().unwrap_or(0);
        }
        self.durable = self.roots.clone();
        for (g, c) in groups.iter_mut().zip(self.vol.chunks()) {
            exclude_supers(g, c.stripes[0].physical);
        }
        self.groups = groups;
        Ok(())
    }

    // ---------------------------------------------------------------------------------------------- reading trees

    fn load(&mut self, at: u64, level: u8, gen: u64) -> Result<&Node> {
        self.tick += 1;
        if !self.nodes.contains_key(&at) {
            let raw = self.vol.read_tree_block(at, Some(level))?;
            if le64(&raw, 80) != gen {
                return Err(Error::Corrupt("tree block of another generation"));
            }
            let body = if level == 0 {
                Body::Leaf(self.vol.leaf_items(&raw)?.into_iter().map(|i| (i.key, i.data)).collect())
            } else {
                Body::Inner(self.vol.node_ptrs(&raw)?)
            };
            self.nodes.insert(at, Node { body, level, owner: le64(&raw, 88), gen, used: 0 });
        }
        let n = self.nodes.get_mut(&at).ok_or(Error::Io)?;
        n.used = self.tick;
        Ok(n)
    }
    fn root(&self, tree: u64) -> Result<Root> {
        self.roots.get(&tree).copied().ok_or(Error::NotFound)
    }
    /// The child of `at` that covers `key`, and how many there are.
    fn step(&mut self, at: u64, level: u8, gen: u64, key: &Key) -> Result<Vec<(Key, u64, u64)>> {
        match &self.load(at, level, gen)?.body {
            Body::Inner(v) => {
                let i = v.partition_point(|c| c.0 <= *key).saturating_sub(1);
                Ok(v[i..].to_vec())
            }
            Body::Leaf(_) => Err(Error::Corrupt("leaf above the bottom")),
        }
    }

    /// The item with exactly this key.
    pub fn get(&mut self, tree: u64, key: Key) -> Result<Option<Vec<u8>>> {
        let mut r = self.root(tree)?;
        loop {
            match &self.load(r.at, r.level, r.gen)?.body {
                Body::Leaf(v) => return Ok(v.binary_search_by(|i| i.0.cmp(&key)).ok().map(|i| v[i].1.clone())),
                Body::Inner(v) => {
                    let c = v[v.partition_point(|c| c.0 <= key).saturating_sub(1)];
                    r = Root { at: c.1, level: r.level - 1, gen: c.2, bytes: 0 };
                }
            }
        }
    }
    /// Every item from `lo` to `hi`, both included.
    pub fn range(&mut self, tree: u64, lo: Key, hi: Key) -> Result<Vec<(Key, Vec<u8>)>> {
        let mut out = Vec::new();
        let r = self.root(tree)?;
        self.collect(r.at, r.level, r.gen, &lo, &hi, usize::MAX, &mut out)?;
        Ok(out)
    }
    /// The first item from `lo` to `hi`.
    pub fn first(&mut self, tree: u64, lo: Key, hi: Key) -> Result<Option<(Key, Vec<u8>)>> {
        let mut out = Vec::new();
        let r = self.root(tree)?;
        self.collect(r.at, r.level, r.gen, &lo, &hi, 1, &mut out)?;
        Ok(out.pop())
    }
    #[allow(clippy::too_many_arguments)]
    fn collect(&mut self, at: u64, level: u8, gen: u64, lo: &Key, hi: &Key, max: usize, out: &mut Vec<(Key, Vec<u8>)>) -> Result<()> {
        if level == 0 {
            if let Body::Leaf(v) = &self.load(at, 0, gen)?.body {
                let from = v.partition_point(|i| i.0 < *lo);
                out.extend(v[from..].iter().take_while(|i| i.0 <= *hi).take(max - out.len()).cloned());
            }
            return Ok(());
        }
        for (first, at, gen) in self.step(at, level, gen, lo)? {
            if out.len() >= max || first > *hi {
                break;
            }
            self.collect(at, level - 1, gen, lo, hi, max, out)?;
        }
        Ok(())
    }
    /// The last item not after `key`.
    pub fn floor(&mut self, tree: u64, key: Key) -> Result<Option<(Key, Vec<u8>)>> {
        let mut r = self.root(tree)?;
        loop {
            match &self.load(r.at, r.level, r.gen)?.body {
                Body::Leaf(v) => {
                    // Only the first leaf can start after the key: a parent's key is its child's first.
                    return Ok(v.partition_point(|i| i.0 <= key).checked_sub(1).map(|i| v[i].clone()));
                }
                Body::Inner(v) => {
                    let c = v[v.partition_point(|c| c.0 <= key).saturating_sub(1)];
                    r = Root { at: c.1, level: r.level - 1, gen: c.2, bytes: 0 };
                }
            }
        }
    }

    // --------------------------------------------------------------------------------------------- changing trees

    /// Adds an item or replaces the one with this key.
    pub fn put(&mut self, tree: u64, key: Key, data: Vec<u8>) -> Result<()> {
        if data.len() + ITEM_SIZE > self.capacity() {
            return Err(Error::Invalid("item size"));
        }
        self.edit(tree, key, Some(data))
    }
    /// Removes an item that must be there.
    pub fn remove(&mut self, tree: u64, key: Key) -> Result<()> {
        if self.get(tree, key)?.is_none() {
            return Err(Error::Corrupt("an item to remove is missing"));
        }
        self.edit(tree, key, None)
    }
    fn capacity(&self) -> usize {
        self.vol.nodesize() as usize - HEADER_SIZE
    }

    fn edit(&mut self, tree: u64, key: Key, data: Option<Vec<u8>>) -> Result<()> {
        let old = self.root(tree)?;
        let mut kids = self.edit_block(tree, (old.at, old.level, old.gen), &key, data)?;
        let mut level = old.level;
        while kids.len() > 1 {
            level += 1;
            let gen = self.gen;
            let body = Body::Inner(kids.into_iter().map(|(k, at)| (k, at, gen)).collect());
            kids = self.settle(tree, None, Node { body, level, owner: tree, gen, used: 0 }, false)?;
        }
        let mut at = match kids.first() {
            Some(k) => k.1,
            None => {
                level = 0;
                let at = self.alloc_block(tree, 0)?;
                self.nodes.insert(at, Node { body: Body::Leaf(Vec::new()), level: 0, owner: tree, gen: self.gen, used: 0 });
                at
            }
        };
        let mut gen = self.gen;
        // A root with one child is one level too many.
        while level > 0 {
            let only = match &self.load(at, level, gen)?.body {
                Body::Inner(v) if v.len() == 1 => v[0],
                _ => break,
            };
            self.free_block(tree, at, level)?;
            (at, gen) = (only.1, only.2);
            level -= 1;
        }
        let r = self.roots.get_mut(&tree).ok_or(Error::NotFound)?;
        (r.at, r.level, r.gen) = (at, level, gen);
        Ok(())
    }

    /// Applies the change below the block; returns the blocks that take its place in the parent.
    fn edit_block(&mut self, tree: u64, (at, level, gen): (u64, u8, u64), key: &Key, data: Option<Vec<u8>>) -> Result<Vec<(Key, u64)>> {
        let (at, mut node) = self.own(tree, at, level, gen)?;
        let mut at_end = false;
        match &mut node.body {
            Body::Leaf(v) => match (v.binary_search_by(|i| i.0.cmp(key)), data) {
                (Ok(i), Some(d)) => v[i].1 = d,
                (Err(i), Some(d)) => {
                    at_end = i == v.len();
                    v.insert(i, (*key, d));
                }
                (Ok(i), None) => drop(v.remove(i)),
                (Err(_), None) => return Err(Error::Corrupt("an item to remove is missing")),
            },
            Body::Inner(v) => {
                let i = v.partition_point(|c| c.0 <= *key).saturating_sub(1);
                let shrinks = data.is_none();
                let kids = self.edit_block(tree, (v[i].1, level - 1, v[i].2), key, data)?;
                at_end = i + 1 == v.len() && kids.len() > 1;
                let (one, now) = (kids.len() == 1, self.gen);
                v.splice(i..=i, kids.into_iter().map(|(k, at)| (k, at, now)));
                if shrinks && one {
                    self.merge(tree, v, i, level - 1)?;
                }
            }
        }
        self.settle(tree, Some(at), node, at_end)
    }

    /// The block, taken out of the cache and free to change: moved if it is one the disk has.
    fn own(&mut self, tree: u64, at: u64, level: u8, gen: u64) -> Result<(u64, Node)> {
        self.load(at, level, gen)?;
        let mut node = self.nodes.remove(&at).ok_or(Error::Io)?;
        if node.gen == self.gen {
            return Ok((at, node));
        }
        self.free_block(tree, at, level)?;
        node.gen = self.gen;
        node.owner = tree;
        Ok((self.alloc_block(tree, level)?, node))
    }

    /// Puts a changed block back, split if it has grown too large, dropped if it is empty.
    fn settle(&mut self, tree: u64, at: Option<u64>, mut node: Node, at_end: bool) -> Result<Vec<(Key, u64)>> {
        let mut out = Vec::new();
        let mut at = at;
        while node.len() > 0 {
            let rest = if node.size() > self.capacity() {
                let cut = node.cut(self.capacity(), at_end && out.is_empty());
                Some(node.split_off(cut))
            } else {
                None
            };
            let to = match at.take() {
                Some(a) => a,
                None => self.alloc_block(tree, node.level)?,
            };
            out.push((node.first().ok_or(Error::Corrupt("empty block"))?, to));
            self.nodes.insert(to, node);
            match rest {
                Some(r) => node = r,
                None => return Ok(out),
            }
        }
        if let Some(a) = at {
            self.free_block(tree, a, node.level)?;
        }
        Ok(out)
    }

    /// Joins child `i` with a neighbour if both are small.
    fn merge(&mut self, tree: u64, v: &mut Vec<(Key, u64, u64)>, i: usize, level: u8) -> Result<()> {
        let cap = self.capacity();
        let size = self.load(v[i].1, level, v[i].2)?.size();
        if size > cap / 4 {
            return Ok(());
        }
        for left in [Some(i), i.checked_sub(1)].into_iter().flatten().filter(|l| l + 1 < v.len()) {
            let other = if left == i { i + 1 } else { left };
            if self.load(v[other].1, level, v[other].2)?.size() + size > cap * 3 / 4 {
                continue;
            }
            let (to, mut a) = self.own(tree, v[left].1, level, v[left].2)?;
            let (from, b) = self.own(tree, v[left + 1].1, level, v[left + 1].2)?;
            match (&mut a.body, b.body) {
                (Body::Leaf(x), Body::Leaf(y)) => x.extend(y),
                (Body::Inner(x), Body::Inner(y)) => x.extend(y),
                _ => return Err(Error::Corrupt("levels differ")),
            }
            self.free_block(tree, from, level)?;
            self.nodes.insert(to, a);
            v[left] = (v[left].0, to, self.gen);
            v.remove(left + 1);
            break;
        }
        Ok(())
    }

    // ------------------------------------------------------------------------------------------------------ space

    fn group_mut(&mut self, at: u64) -> Result<&mut Group> {
        let i = self.groups.partition_point(|g| g.start <= at).checked_sub(1).ok_or(Error::Corrupt("address outside every chunk"))?;
        Ok(&mut self.groups[i])
    }
    fn alloc_block(&mut self, tree: u64, level: u8) -> Result<u64> {
        let ns = self.vol.nodesize() as u64;
        let kind = if tree == CHUNK_TREE_OBJECTID { BLOCK_GROUP_SYSTEM } else { BLOCK_GROUP_METADATA };
        let (g, at) = self.groups.iter_mut().filter(|g| g.is(kind)).find_map(|g| g.find(ns).map(|at| (g, at))).ok_or(Error::NoSpace)?;
        g.take(at, ns)?;
        self.refs.insert(at, BlockRef::Add { owner: tree, level });
        self.roots.get_mut(&tree).ok_or(Error::NotFound)?.bytes += ns;
        Ok(at)
    }
    fn free_block(&mut self, tree: u64, at: u64, level: u8) -> Result<()> {
        let ns = self.vol.nodesize() as u64;
        self.nodes.remove(&at);
        let r = self.roots.get_mut(&tree).ok_or(Error::NotFound)?;
        r.bytes = r.bytes.saturating_sub(ns);
        if matches!(self.refs.get(&at), Some(BlockRef::Add { .. })) {
            self.refs.remove(&at); // nothing on the disk knows it
            self.group_mut(at)?.give(at, ns);
        } else {
            self.refs.insert(at, BlockRef::Drop { level });
        }
        Ok(())
    }

    /// Space for file data: `want` bytes, or the largest piece there is. The caller adds the reference.
    pub fn alloc_data(&mut self, want: u64) -> Result<(u64, u64)> {
        if !self.groups.iter().any(|g| g.is(BLOCK_GROUP_DATA) && g.find(want).is_some()) {
            self.add_chunk(BLOCK_GROUP_DATA)?;
        }
        let of_data = |g: &&mut Group| g.is(BLOCK_GROUP_DATA);
        let whole = self.groups.iter_mut().filter(of_data).find_map(|g| g.find(want).map(|at| (g, at, want)));
        let (g, at, len) = match whole {
            Some(w) => w,
            None => (self.groups.iter_mut().filter(of_data))
                .filter_map(|g| g.free.iter().max_by_key(|(_, l)| **l).map(|(s, l)| (*s, *l)).map(|(s, l)| (g, s, l)))
                .max_by_key(|x| x.2)
                .ok_or(Error::NoSpace)?,
        };
        g.take(at, len)?;
        Ok((at, len))
    }
    /// Changes how often an inode refers to a data extent. `new` for one from [`Self::alloc_data`].
    pub fn refer(&mut self, at: u64, len: u64, ino: u64, start: u64, by: i64, new: bool) -> Result<()> {
        let r = self.data.entry(at).or_insert_with(|| DataRef { len, new, delta: BTreeMap::new() });
        *r.delta.entry((ino, start)).or_default() += by;
        if r.new && r.delta.values().all(|n| *n == 0) {
            self.data.remove(&at);
            // Its data must not go to the disk any more: the space may have new data by then, beginning somewhere else.
            if let Some(d) = self.waiting.remove(&at) {
                self.waiting_bytes -= d.len();
            }
            self.drop_csums(at, len)?;
            self.group_mut(at)?.give(at, len);
        }
        Ok(())
    }

    fn free_in(&self, kind: u64) -> u64 {
        self.groups.iter().filter(|g| g.is(kind)).map(|g| g.room).sum()
    }
    /// The parts of the device in no chunk.
    fn dev_gaps(&self) -> Vec<(u64, u64)> {
        let (mut at, mut out) = (MIB, Vec::new());
        for (s, l) in self.dev_used.iter().map(|(s, l)| (*s, *l)).chain([(self.vol.sb.total_bytes, 0)]) {
            let from = at.next_multiple_of(MIB);
            if s >= from + 16 * MIB {
                out.push((from, (s - from) / MIB * MIB));
            }
            at = at.max(s + l);
        }
        out
    }
    /// Bytes [`Self::alloc_data`] can hand out before the next commit.
    pub fn data_now(&self) -> u64 {
        self.free_in(BLOCK_GROUP_DATA) + self.dev_gaps().iter().map(|g| g.1).sum::<u64>()
    }

    /// Turns unused device space into a block group.
    fn add_chunk(&mut self, kind: u64) -> Result<()> {
        let sb = &self.vol.sb;
        let (devid, uuid) = (sb.dev_item.devid, sb.dev_item.uuid);
        let most = if kind == BLOCK_GROUP_DATA { 1 << 30 } else { 256 * MIB };
        let want = (sb.total_bytes / 10 / MIB * MIB).clamp(32 * MIB, most);
        let gaps = self.dev_gaps();
        let Some((phys, len)) = gaps.iter().find(|g| g.1 >= want).or(gaps.iter().max_by_key(|g| g.1)).map(|g| (g.0, g.1.min(want))) else { return Ok(()) };
        let start = self.groups.last().map_or(0, |g| g.start + g.len).next_multiple_of(MIB);
        let mut c = vec![0u8; 80];
        put64(&mut c, 0, len);
        put64(&mut c, 8, EXTENT_TREE_OBJECTID);
        put64(&mut c, 16, STRIPE_LEN);
        put64(&mut c, 24, kind);
        put32(&mut c, 32, STRIPE_LEN as u32);
        put32(&mut c, 36, STRIPE_LEN as u32);
        put32(&mut c, 40, SECTOR as u32);
        put16(&mut c, 44, 1);
        put16(&mut c, 46, 1);
        put64(&mut c, 48, devid);
        put64(&mut c, 56, phys);
        c[64..80].copy_from_slice(&uuid);
        let mut e = vec![0u8; 48];
        put64(&mut e, 0, CHUNK_TREE_OBJECTID);
        put64(&mut e, 8, FIRST_CHUNK_TREE_OBJECTID);
        put64(&mut e, 16, start);
        put64(&mut e, 24, len);
        e[32..48].copy_from_slice(&self.chunk_tree_uuid);
        let dev_key = Key::new(DEV_ITEMS_OBJECTID, DEV_ITEM_KEY, devid);
        let mut dev = self.get(CHUNK_TREE_OBJECTID, dev_key)?.filter(|d| d.len() >= 98).ok_or(Error::Corrupt("device item"))?;
        let used = le64(&dev, 16) + len;
        put64(&mut dev, 16, used);
        put64(&mut self.raw_super, 201 + 16, used);
        self.vol.insert_chunk(ChunkMap { logical: start, length: len, flags: kind, stripe_len: STRIPE_LEN, stripes: vec![Stripe { devid, physical: phys }], sub_stripes: 1 });
        let mut g = Group::new(start, len, kind);
        exclude_supers(&mut g, phys);
        self.groups.push(g);
        self.dev_used.insert(phys, len);
        self.put(CHUNK_TREE_OBJECTID, Key::new(FIRST_CHUNK_TREE_OBJECTID, CHUNK_ITEM_KEY, start), c)?;
        self.put(CHUNK_TREE_OBJECTID, dev_key, dev)?;
        self.put(DEV_TREE_OBJECTID, Key::new(devid, DEV_EXTENT_KEY, phys), e)
    }

    /// Whether the tree blocks that the queued changes and `files` changed files can need are free.
    /// `spare` is kept back so that a full volume can still delete.
    pub fn has_blocks(&mut self, files: u64, sectors: u64, spare: bool) -> Result<bool> {
        let ns = self.vol.nodesize() as u64;
        let count = |t| self.roots.get(&t).map_or(0, |r| r.bytes / ns);
        let queued = (self.refs.len() + self.data.len()) as u64 + 8 * files + 32;
        // Changing a block moves it once, whatever else changes in it.
        let moved = count(EXTENT_TREE_OBJECTID).min(8 * queued) + count(CSUM_TREE_OBJECTID).min(queued) + count(FS_TREE_OBJECTID).min(8 * files + 32);
        let need = (moved + (queued + sectors) / 64 + 64) * ns;
        let more = need * 2 + 4 * MIB;
        if self.free_in(BLOCK_GROUP_METADATA) < more {
            self.add_chunk(BLOCK_GROUP_METADATA)?;
        }
        Ok(self.free_in(BLOCK_GROUP_METADATA) >= if spare { need + 2 * MIB } else { need })
    }

    // -------------------------------------------------------------------------------------------------- checksums

    /// Records the checksum of each sector from `at`.
    pub fn put_csums(&mut self, at: u64, data: &[u8]) -> Result<()> {
        for (i, part) in data.chunks(1024 * SECTOR as usize).enumerate() {
            let sums = part.chunks(SECTOR as usize).flat_map(|s| crc32c(s).to_le_bytes()).collect();
            self.put(CSUM_TREE_OBJECTID, Key::new(EXTENT_CSUM_OBJECTID, EXTENT_CSUM_KEY, at + i as u64 * 1024 * SECTOR), sums)?;
        }
        Ok(())
    }
    /// The checksum of each sector in the range that has one.
    pub fn csums(&mut self, at: u64, len: u64) -> Result<BTreeMap<u64, u32>> {
        let mut out = BTreeMap::new();
        for (start, d) in self.csum_items(at, len)? {
            for (i, c) in d.chunks_exact(4).enumerate() {
                let s = start + i as u64 * SECTOR;
                if (at..at + len).contains(&s) {
                    out.insert(s, le32(c, 0));
                }
            }
        }
        Ok(out)
    }
    fn csum_items(&mut self, at: u64, len: u64) -> Result<Vec<(u64, Vec<u8>)>> {
        let key = |o| Key::new(EXTENT_CSUM_OBJECTID, EXTENT_CSUM_KEY, o);
        let from = match self.floor(CSUM_TREE_OBJECTID, key(at))? {
            Some((k, d)) if k.ty == EXTENT_CSUM_KEY && k.offset + d.len() as u64 / 4 * SECTOR > at => k.offset,
            _ => at,
        };
        Ok(self.range(CSUM_TREE_OBJECTID, key(from), key(at + len - 1))?.into_iter().map(|(k, d)| (k.offset, d)).collect())
    }
    fn drop_csums(&mut self, at: u64, len: u64) -> Result<()> {
        for (start, d) in self.csum_items(at, len)? {
            let end = start + d.len() as u64 / 4 * SECTOR;
            let key = |o| Key::new(EXTENT_CSUM_OBJECTID, EXTENT_CSUM_KEY, o);
            if start >= at {
                self.remove(CSUM_TREE_OBJECTID, key(start))?;
            } else {
                self.put(CSUM_TREE_OBJECTID, key(start), d[..((at - start) / SECTOR * 4) as usize].to_vec())?;
            }
            if end > at + len {
                self.put(CSUM_TREE_OBJECTID, key(at + len), d[((at + len - start) / SECTOR * 4) as usize..].to_vec())?;
            }
        }
        Ok(())
    }

    // ----------------------------------------------------------------------------------------------------- commit

    /// Blocks changed since the last commit.
    pub fn changed_blocks(&self) -> usize {
        self.refs.len()
    }
    /// Whether there is anything to commit.
    pub fn is_dirty(&self) -> bool {
        !self.refs.is_empty() || !self.data.is_empty()
    }
    /// Lets go of clean blocks that were not used lately.
    pub fn trim_cache(&mut self) {
        if self.nodes.len() > 2 * CACHED_NODES + self.refs.len() {
            let (gen, old) = (self.gen, self.tick.saturating_sub(CACHED_NODES as u64));
            // What is on its way to the disk is not there yet.
            let flying = self.flight.as_ref().map(|f| f.gen);
            self.nodes.retain(|_, n| n.gen == gen || Some(n.gen) == flying || n.used > old);
        }
    }
    /// Forgets everything since the last commit and refuses further changes.
    pub fn give_up(&mut self, why: &'static str) {
        self.read_only = Some(why);
        self.nodes.clear();
        self.refs.clear();
        self.data.clear();
        self.waiting.clear();
        self.waiting_bytes = 0;
        self.roots = self.durable.clone();
    }

    fn apply_block_ref(&mut self, at: u64, r: BlockRef) -> Result<()> {
        let ns = self.vol.nodesize() as u64;
        match r {
            BlockRef::Add { owner, level } => {
                let mut d = vec![0u8; 33];
                put64(&mut d, 0, 1);
                put64(&mut d, 8, self.gen);
                put64(&mut d, 16, 2);
                d[24] = TREE_BLOCK_REF_KEY;
                put64(&mut d, 25, owner);
                self.group_mut(at)?.used += ns;
                self.put(EXTENT_TREE_OBJECTID, Key::new(at, METADATA_ITEM_KEY, level as u64), d)
            }
            BlockRef::Drop { level } => {
                self.group_mut(at)?.used -= ns;
                self.pinned.push((at, ns));
                self.remove(EXTENT_TREE_OBJECTID, Key::new(at, METADATA_ITEM_KEY, level as u64))
            }
        }
    }
    fn apply_data_ref(&mut self, at: u64, r: DataRef) -> Result<()> {
        let key = Key::new(at, EXTENT_ITEM_KEY, r.len);
        let mut d = if r.new {
            let mut d = vec![0u8; 24];
            put64(&mut d, 8, self.gen);
            put64(&mut d, 16, 1);
            d
        } else {
            self.get(EXTENT_TREE_OBJECTID, key)?.ok_or(Error::Corrupt("a data extent is missing"))?
        };
        let mut refs = data_refs(&d)?;
        for ((ino, start), by) in r.delta.into_iter().filter(|(_, by)| *by != 0) {
            let i = match refs.iter().position(|x| (x.0, x.1, x.2) == (FS_TREE_OBJECTID, ino, start)) {
                Some(i) => i,
                None if r.new && refs.is_empty() => {
                    refs.push((FS_TREE_OBJECTID, ino, start, 0));
                    0
                }
                None => return Err(Error::Corrupt("a data reference is missing")),
            };
            refs[i].3 = u32::try_from(refs[i].3 as i64 + by).map_err(|_| Error::Corrupt("a data reference count is wrong"))?;
        }
        refs.retain(|x| x.3 > 0);
        if r.new {
            self.group_mut(at)?.used += r.len;
        }
        if refs.is_empty() {
            self.group_mut(at)?.used -= r.len;
            self.pinned.push((at, r.len));
            self.drop_csums(at, r.len)?;
            return if r.new { Ok(()) } else { self.remove(EXTENT_TREE_OBJECTID, key) };
        }
        d.truncate(24);
        put64(&mut d, 0, refs.iter().map(|x| x.3 as u64).sum());
        for (root, ino, start, n) in refs {
            d.push(EXTENT_DATA_REF_KEY);
            for v in [root, ino, start] {
                d.extend_from_slice(&v.to_le_bytes());
            }
            d.extend_from_slice(&n.to_le_bytes());
        }
        self.put(EXTENT_TREE_OBJECTID, key, d)
    }

    /// Makes everything changed so far durable, all of it or (on a power cut) none.
    pub fn commit(&mut self, now: u64) -> Result<()> {
        self.settle_flight()?;
        let w = self.prepare(now)?;
        let devid = self.devid();
        w.run(self.vol.dev_mut(devid).ok_or(Error::Io)?);
        self.settle_flight()
    }
    fn devid(&self) -> u64 {
        le64(&self.raw_super, 201)
    }
    /// The device for writing beside the store, if it has such handles.
    pub fn writer(&mut self) -> Option<Box<dyn Dev + Send>> {
        let devid = self.devid();
        self.vol.dev_mut(devid)?.handle()
    }

    /// If a commit is still being written: what waits for that, without the store.
    pub fn flight_wait(&self) -> Option<Box<dyn FnOnce() + Send>> {
        let state = self.flight.as_ref().map(|f| f.state.clone()).filter(|s| s.load(Ordering::Acquire) == WRITING)?;
        Some(Box::new(move || {
            while state.load(Ordering::Acquire) == WRITING {
                core::hint::spin_loop();
            }
        }))
    }
    /// Waits for the commit under way, if there is one, and takes in its result.
    pub fn settle_flight(&mut self) -> Result<()> {
        let Some(f) = self.flight.take() else { return Ok(()) };
        while f.state.load(Ordering::Acquire) == WRITING {
            core::hint::spin_loop();
        }
        if f.state.load(Ordering::Acquire) != WRITTEN {
            return Err(Error::Io);
        }
        let (root, chunk) = (f.roots[&ROOT_TREE_OBJECTID], f.roots[&CHUNK_TREE_OBJECTID]);
        let sb = &mut self.vol.sb;
        sb.generation = f.gen;
        sb.root = TreeRef { bytenr: root.at, level: root.level };
        sb.chunk_root = TreeRef { bytenr: chunk.at, level: chunk.level };
        self.durable = f.roots;
        if self.read_only.is_some() {
            self.roots = self.durable.clone(); // a later change failed; this state is on the disk all the same
        }
        for (at, len) in f.pinned {
            self.group_mut(at)?.give(at, len);
        }
        Ok(())
    }

    /// Ends the transaction: returns what to write, and begins the next one. No other commit may be under way.
    pub fn prepare(&mut self, now: u64) -> Result<Writes> {
        loop {
            while let Some((at, r)) = self.data.pop_first() {
                self.apply_data_ref(at, r)?;
            }
            while let Some((at, r)) = self.refs.pop_first() {
                self.apply_block_ref(at, r)?;
            }
            for i in 0..self.groups.len() {
                let g = &mut self.groups[i];
                if g.stored == Some(g.used) {
                    continue;
                }
                g.stored = Some(g.used);
                let (key, mut d) = (Key::new(g.start, BLOCK_GROUP_ITEM_KEY, g.len), vec![0u8; 24]);
                put64(&mut d, 0, g.used);
                put64(&mut d, 8, FIRST_CHUNK_TREE_OBJECTID);
                put64(&mut d, 16, g.flags);
                self.put(EXTENT_TREE_OBJECTID, key, d)?;
            }
            for id in TREES.into_iter().filter(|t| *t != ROOT_TREE_OBJECTID && *t != CHUNK_TREE_OBJECTID) {
                self.store_root(id, now)?;
            }
            if self.refs.is_empty() && self.data.is_empty() {
                break;
            }
        }
        let mut pieces = Vec::new();
        let data = core::mem::take(&mut self.waiting);
        self.waiting_bytes = 0;
        for (at, d) in &data {
            pieces.push((self.physical(*at, d.len())?, d.clone()));
        }
        self.blocks(&mut pieces)?;
        let (root, chunk) = (self.root(ROOT_TREE_OBJECTID)?, self.root(CHUNK_TREE_OBJECTID)?);
        let s = &mut self.raw_super;
        put64(s, 72, self.gen);
        put64(s, 80, root.at);
        put64(s, 88, chunk.at);
        put64(s, 120, self.groups.iter().map(|g| g.used).sum());
        put64(s, 164, chunk.gen);
        s[198] = root.level;
        s[199] = chunk.level;
        let supers = Volume::<D>::super_offsets(self.vol.sb.total_bytes).into_iter().map(|at| {
            put64(s, 48, at);
            let sum = crc32c(&s[32..]);
            put32(s, 0, sum);
            (at, s.clone())
        }).collect();
        let state = Arc::new(AtomicU8::new(WRITING));
        self.flight = Some(Flight { state: state.clone(), gen: self.gen, roots: self.roots.clone(), pinned: core::mem::take(&mut self.pinned), data });
        self.gen += 1;
        Ok(Writes { pieces, supers, state })
    }

    /// Brings the tree's record in the root tree up to date.
    fn store_root(&mut self, id: u64, now: u64) -> Result<()> {
        let r = self.root(id)?;
        let (key, mut d) = self.first(ROOT_TREE_OBJECTID, Key::new(id, ROOT_ITEM_KEY, 0), Key::new(id, ROOT_ITEM_KEY, u64::MAX))?.ok_or(Error::Corrupt("a tree is missing"))?;
        if d.len() < 439 {
            d.resize(439, 0);
        }
        if (le64(&d, 176), le64(&d, 192), d[238]) == (r.at, r.bytes, r.level) {
            return Ok(());
        }
        put64(&mut d, 160, r.gen);
        put64(&mut d, 176, r.at);
        put64(&mut d, 192, r.bytes);
        d[238] = r.level;
        put64(&mut d, 239, r.gen); // says the fields after it are valid
        if id == FS_TREE_OBJECTID {
            put64(&mut d, 295, r.gen);
            put64(&mut d, 327, now);
        }
        self.put(ROOT_TREE_OBJECTID, key, d)
    }

    /// The blocks this transaction changed, as they go to the disk.
    fn blocks(&self, out: &mut Vec<(u64, Arc<Vec<u8>>)>) -> Result<()> {
        let ns = self.vol.nodesize() as usize;
        let fsid = self.vol.sb.metadata_uuid;
        for (&at, n) in self.nodes.iter().filter(|(_, n)| n.gen == self.gen) {
            let mut block = vec![0; ns];
            let b = &mut block[..];
            b[32..48].copy_from_slice(&fsid);
            put64(b, 48, at);
            put64(b, 56, 1 | 1 << 56); // written; back references of the current kind
            b[64..80].copy_from_slice(&self.chunk_tree_uuid);
            put64(b, 80, n.gen);
            put64(b, 88, n.owner);
            put32(b, 96, n.len() as u32);
            b[100] = n.level;
            match &n.body {
                Body::Leaf(v) => {
                    let mut end = ns;
                    for (i, (k, d)) in v.iter().enumerate() {
                        end -= d.len();
                        b[end..end + d.len()].copy_from_slice(d);
                        let o = HEADER_SIZE + i * ITEM_SIZE;
                        k.write(&mut b[o..]);
                        put32(b, o + 17, (end - HEADER_SIZE) as u32);
                        put32(b, o + 21, d.len() as u32);
                    }
                }
                Body::Inner(v) => {
                    for (i, (k, child, gen)) in v.iter().enumerate() {
                        let o = HEADER_SIZE + i * KEY_PTR_SIZE;
                        k.write(&mut b[o..]);
                        put64(b, o + 17, *child);
                        put64(b, o + 25, *gen);
                    }
                }
            }
            let sum = crc32c(&b[32..]);
            put32(b, 0, sum);
            out.push((self.physical(at, ns)?, Arc::new(block)));
        }
        Ok(())
    }

    /// Where `len` bytes at `at` are on the device.
    fn physical(&self, at: u64, len: usize) -> Result<u64> {
        let c = self.vol.chunk_for(at).filter(|c| at + len as u64 <= c.logical + c.length).ok_or(Error::Corrupt("address outside every chunk"))?;
        Ok(c.stripes[0].physical + (at - c.logical))
    }

    /// Gives file data to space from [`Self::alloc_data`]; the commit writes it.
    pub fn write_data(&mut self, at: u64, data: &[u8]) {
        self.waiting_bytes += data.len();
        self.waiting.insert(at, Arc::new(data.to_vec()));
    }
    /// Bytes of file data that wait for a commit.
    pub fn waiting_bytes(&self) -> usize {
        self.waiting_bytes
    }
    /// Reads file data, wherever it is.
    pub fn read_data(&mut self, at: u64, buf: &mut [u8]) -> Result<()> {
        // The space of a deleted file can have new data: that of the running transaction is the newer.
        for held in [Some(&self.waiting), self.flight.as_ref().map(|f| &f.data)].into_iter().flatten() {
            if let Some((from, d)) = held.range(..=at).next_back() {
                let skip = (at - from) as usize;
                if skip < d.len() {
                    let part = d.get(skip..).ok_or(Error::Corrupt("extent range"))?;
                    let n = part.len().min(buf.len());
                    buf[..n].copy_from_slice(&part[..n]);
                    buf[n..].fill(0);
                    return Ok(());
                }
            }
        }
        self.vol.read_logical(at, buf)
    }
}

/// Keeps the superblock copies out of the free space of a group that lies at `phys` on the device.
fn exclude_supers(g: &mut Group, phys: u64) {
    for at in SUPER_MIRROR_OFFSETS {
        if at + STRIPE_LEN > phys && at < phys + g.len {
            let from = at.max(phys) - phys + g.start;
            let len = (at + STRIPE_LEN).min(phys + g.len) - at.max(phys);
            let _ = g.take(from, len);
        }
    }
}

/// The references in a data extent's record: tree, inode, start, count. All must be of the plain inline kind.
fn data_refs(d: &[u8]) -> Result<Vec<(u64, u64, u64, u32)>> {
    let list = d.get(24..).ok_or(Error::Corrupt("extent item size"))?;
    if list.len() % 29 != 0 || list.chunks(29).any(|r| r[0] != EXTENT_DATA_REF_KEY) {
        return Err(Error::Unsupported("it has shared or unusual extents"));
    }
    let refs: Vec<_> = list.chunks(29).map(|r| (le64(r, 1), le64(r, 9), le64(r, 17), le32(r, 25))).collect();
    if refs.iter().map(|r| r.3 as u64).sum::<u64>() != le64(d, 0) {
        return Err(Error::Unsupported("it has shared or unusual extents"));
    }
    Ok(refs)
}
