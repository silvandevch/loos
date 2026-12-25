//! User address-space model: page-granular regions with protections, brk, mmap area,
//! and a growable stack. The kernel backs this with its VM manager; the semantics
//! (overlap replacement, splitting on partial munmap/mprotect) match Linux.

#[allow(unused_imports)]
use alloc::{boxed::Box, format, string::{String, ToString}, vec, vec::Vec};
use crate::errno::*;
use core::cell::RefCell;
use alloc::collections::BTreeMap;
use alloc::rc::Rc;
use core::sync::atomic::{AtomicU64, Ordering};

static NEXT_ID: AtomicU64 = AtomicU64::new(1);

/// One 4 KiB page. Backing memory is page-aligned so the kernel can map it straight into a
/// user page table (the model's bytes *are* the process's physical pages).
#[repr(C, align(4096))]
#[derive(Clone)]
pub struct Page(pub [u8; 4096]);

/// A page of a device's memory, such as what a GPU's host shows.
pub struct DevicePage(&'static mut Page);
impl DevicePage {
    /// # Safety
    /// `at` is the address of 4096 bytes that are there as long as the system runs, page aligned, mapped at their physical
    /// address, and not memory of the allocator.
    pub unsafe fn new(at: *mut Page) -> Self {
        // SAFETY: per contract. Programs and the device write it too: it holds bytes only, and nobody relies on them.
        DevicePage(unsafe { &mut *at })
    }
}

/// Where a page's bytes are.
enum Frame {
    Own(Box<Page>),
    Device(DevicePage),
}
impl core::ops::Deref for Frame {
    type Target = Page;
    fn deref(&self) -> &Page {
        match self {
            Frame::Own(p) => p,
            Frame::Device(p) => p.0,
        }
    }
}
impl core::ops::DerefMut for Frame {
    fn deref_mut(&mut self) -> &mut Page {
        match self {
            Frame::Own(p) => p,
            Frame::Device(p) => p.0,
        }
    }
}
impl Clone for Frame {
    fn clone(&self) -> Self {
        Frame::Own(Box::new(Page(self.0)))
    }
}

/// A present page; one whose `Rc` is shared with another address space is copy-on-write.
type Slot = Rc<Frame>;

static ZERO: Page = Page([0; 4096]);

/// Page-granular, lazily allocated, copy-on-write byte buffer (length is a multiple of the page size).
/// Sparse: only touched pages are stored, so a huge `PROT_NONE` reservation costs nothing.
#[derive(Clone, Default)]
pub struct PageBuf {
    pages: BTreeMap<usize, Slot>,
    /// Pages nobody used for a while, compressed ([`UserMem::pack`]); each is in one of the two maps. Only a process's own
    /// pages, never those of a [`SharedBuf`]. Whoever looks at a page unpacks it first.
    packed: BTreeMap<usize, Rc<[u8]>>,
    n: usize,
    /// For a file's page cache: the file's length. Pages past its end cannot be touched.
    file_len: Option<usize>,
    /// When somebody last asked for this file, for a page cache.
    pub used: u64,
    /// Where pages that are not here yet come from.
    source: Option<Rc<RefCell<Box<dyn crate::fs::Pager>>>>,
}

/// Pages of zeros made together.
const AHEAD: usize = 7;
/// Pages of a file read together.
const READ_AHEAD: usize = 16;

impl core::fmt::Debug for PageBuf {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(f, "PageBuf({} pages, {} resident)", self.n, self.pages.len())
    }
}

impl PageBuf {
    /// Zeroed buffer of `len` bytes (rounded up to pages); nothing is allocated yet.
    pub fn zeroed(len: u64) -> Self {
        Self { pages: BTreeMap::new(), packed: BTreeMap::new(), n: (len as usize).div_ceil(4096), file_len: None, used: 0, source: None }
    }
    /// Length in bytes.
    pub fn len(&self) -> usize {
        self.n * 4096
    }
    /// True when empty.
    pub fn is_empty(&self) -> bool {
        self.n == 0
    }
    /// Whether page `i` has contents of its own, packed or not.
    fn has(&self, i: usize) -> bool {
        self.pages.contains_key(&i) || self.packed.contains_key(&i)
    }
    /// Brings page `i` back if it is packed. True if it was.
    fn unpack(&mut self, i: usize) -> bool {
        if self.packed.is_empty() {
            return false;
        }
        let Some(p) = self.packed.remove(&i) else { return false };
        let mut page = Box::new(Page([0; 4096]));
        let n = miniz_oxide::inflate::decompress_slice_iter_to_slice(&mut page.0, core::iter::once(&p[..]), false, true);
        assert_eq!(n, Ok(4096), "a packed page is damaged");
        self.pages.insert(i, Rc::new(Frame::Own(page)));
        true
    }
    /// Packs page `i`, if it is this buffer's alone and gets much smaller. Returns whether its memory is free now.
    fn pack(&mut self, i: usize, packer: &mut Packer) -> bool {
        let Some(p) = self.pages.get(&i).filter(|p| Rc::strong_count(p) == 1) else { return false };
        if p.0.iter().all(|b| *b == 0) {
            self.pages.remove(&i); // it comes back as zeros by itself
            return true;
        }
        let Some(small) = packer.pack(&p.0) else { return false };
        self.packed.insert(i, small.into());
        self.pages.remove(&i);
        true
    }
    /// Bytes of page `i` (the shared zero page when untouched).
    pub fn page(&self, i: usize) -> &[u8; 4096] {
        debug_assert!(!self.packed.contains_key(&i), "page {i} is packed");
        match self.pages.get(&i) {
            Some(p) => &p.0,
            None => &ZERO.0,
        }
    }
    /// Writable page `i`: allocates a zero page or breaks copy-on-write.
    /// The flag is true when the page's physical address changed (its PTE must be refreshed).
    pub fn page_mut(&mut self, i: usize) -> (&mut [u8; 4096], bool) {
        assert!(i < self.n, "page {i} beyond {}", self.n);
        let mut moved = self.unpack(i);
        let slot = self.pages.entry(i).or_insert_with(|| {
            moved = true;
            Rc::new(Frame::Own(Box::new(Page([0; 4096]))))
        });
        moved |= Rc::strong_count(slot) > 1;
        (&mut Rc::make_mut(slot).0, moved)
    }
    /// Make every present page exclusively owned (shared-memory buffers never copy-on-write). Returns whether
    /// any page moved (was copied): mappings of this buffer then point at stale physical pages.
    pub fn unshare(&mut self) -> bool {
        let mut moved = false;
        for p in self.pages.values_mut() {
            if Rc::strong_count(p) > 1 {
                Rc::make_mut(p);
                moved = true;
            }
        }
        moved
    }
    /// Physical address of page `i` and whether it may be mapped writable (exclusively owned);
    /// `None` for an untouched page (left unmapped, filled on first fault).
    pub fn page_addr(&self, i: usize) -> Option<(u64, bool)> {
        self.pages.get(&i).map(Self::addr)
    }
    fn addr(p: &Slot) -> (u64, bool) {
        (&***p as *const Page as u64, Rc::strong_count(p) == 1)
    }
    /// Present pages with index in `[lo, hi)`: (index, physical address, exclusively owned).
    pub fn present(&self, lo: usize, hi: usize) -> impl Iterator<Item = (usize, u64, bool)> + '_ {
        self.pages.range(lo..hi.max(lo)).map(|(&i, p)| {
            let (a, own) = Self::addr(p);
            (i, a, own)
        })
    }
    /// Drop the pages with index in `[lo, hi)`: they read as zero again (MADV_DONTNEED).
    pub fn discard(&mut self, lo: usize, hi: usize) {
        let gone: Vec<usize> = self.pages.range(lo..hi.max(lo)).map(|(&i, _)| i).collect();
        for i in gone {
            self.pages.remove(&i);
        }
        self.packed.retain(|i, _| !(lo..hi).contains(i));
    }
    /// Extend with demand-zero pages to at least `len` bytes (existing pages never move).
    pub fn grow_to(&mut self, len: usize) {
        self.n = self.n.max(len.div_ceil(4096));
    }
    /// Copy `out.len()` bytes starting at `off` (zero beyond the end).
    pub fn read_at(&self, off: usize, out: &mut [u8]) {
        let mut done = 0;
        while done < out.len() {
            let (i, po) = ((off + done) / 4096, (off + done) % 4096);
            let n = (4096 - po).min(out.len() - done);
            out[done..done + n].copy_from_slice(&self.page(i)[po..po + n]);
            done += n;
        }
    }
    /// [`Self::read_at`] for little-endian 32-bit words.
    pub fn read_pixels(&self, off: usize, out: &mut [u32]) {
        if off % 4 != 0 {
            let mut bytes = alloc::vec![0; out.len() * 4];
            self.read_at(off, &mut bytes);
            out.iter_mut().zip(bytes.chunks_exact(4)).for_each(|(p, b)| *p = u32::from_le_bytes([b[0], b[1], b[2], b[3]]));
            return;
        }
        let mut done = 0;
        while done < out.len() {
            let (i, po) = ((off + done * 4) / 4096, (off + done * 4) % 4096);
            let n = ((4096 - po) / 4).min(out.len() - done);
            let page = &self.page(i)[po..po + n * 4];
            out[done..done + n].iter_mut().zip(page.chunks_exact(4)).for_each(|(p, b)| *p = u32::from_le_bytes([b[0], b[1], b[2], b[3]]));
            done += n;
        }
    }
    /// Write `data` at `off`, growing as needed.
    pub fn write_at(&mut self, off: usize, data: &[u8]) {
        self.grow_to(off + data.len());
        let mut done = 0;
        while done < data.len() {
            let (i, po) = ((off + done) / 4096, (off + done) % 4096);
            let n = (4096 - po).min(data.len() - done);
            if data[done..done + n].iter().any(|&b| b != 0) || self.pages.contains_key(&i) {
                self.page_mut(i).0[po..po + n].copy_from_slice(&data[done..done + n]);
            }
            done += n;
        }
    }
    /// A page cache for a file of `len` bytes that reads pages from `source` when they are first used.
    pub fn from_file(len: usize, source: Box<dyn crate::fs::Pager>) -> Self {
        Self { pages: BTreeMap::new(), packed: BTreeMap::new(), n: len.div_ceil(4096), file_len: Some(len), used: 0, source: Some(Rc::new(RefCell::new(source))) }
    }
    /// Memory of a device: these pages.
    pub fn from_device(pages: Vec<DevicePage>) -> Self {
        let n = pages.len();
        Self { pages: pages.into_iter().map(|p| Rc::new(Frame::Device(p))).enumerate().collect(), n, ..Self::default() }
    }
    /// The file has another name now.
    pub fn renamed(&mut self, path: &str) {
        if let Some(s) = &self.source {
            s.borrow_mut().renamed(path);
        }
    }
    /// Makes sure that pages `[lo, hi)` hold the file's bytes, if there is a file. Call before looking at pages of a buffer
    /// that may be a page cache.
    pub fn load(&mut self, lo: usize, hi: usize) {
        let (Some(source), Some(len)) = (self.source.clone(), self.file_len) else { return };
        let end = len.div_ceil(4096);
        let mut i = lo;
        while i < hi.min(end) {
            if self.pages.contains_key(&i) {
                i += 1;
                continue;
            }
            // The rest of the block around it comes along: programs read on.
            let first = i;
            let last = (i / READ_AHEAD + 1) * READ_AHEAD;
            let stop = (first + 1..last.min(end)).find(|j| self.pages.contains_key(j)).unwrap_or(last.min(end));
            let mut bytes = vec![0u8; (stop - first) * 4096];
            let there = (len - first * 4096).min(bytes.len());
            source.borrow_mut().read(first as u64 * 4096, &mut bytes[..there]);
            for (k, c) in bytes.chunks_exact(4096).enumerate() {
                self.pages.insert(first + k, Rc::new(Frame::Own(Box::new(Page(c.try_into().unwrap())))));
            }
            i = stop;
        }
    }
    /// Pages in memory of `[lo, hi)`: index and bytes.
    pub fn resident_bytes(&self, lo: usize, hi: usize) -> impl Iterator<Item = (usize, &[u8; 4096])> + '_ {
        self.pages.range(lo..hi.max(lo)).map(|(&i, p)| (i, &p.0))
    }

    /// The file behind this cache is `len` bytes long now. What was cut off reads as zeros if the file grows again; the
    /// pages stay, for programs still map them.
    pub fn set_file_len(&mut self, len: usize) {
        if let Some(old) = self.file_len.filter(|old| len > *old && self.source.is_some() && old % 4096 != 0) {
            self.load(old / 4096, old / 4096 + 1); // its last page goes on with zeros, not with what is read later
        }
        if let Some(old) = self.file_len.filter(|old| *old > len) {
            for i in len / 4096..old.div_ceil(4096) {
                if self.pages.contains_key(&i) {
                    let from = len.saturating_sub(i * 4096).min(4096);
                    self.page_mut(i).0[from..].fill(0);
                }
            }
        }
        self.grow_to(len);
        self.file_len = Some(len);
    }
    /// [`Self::read_at`], ending at the end of the file. Returns the bytes read.
    pub fn read_file(&mut self, off: usize, out: &mut [u8]) -> usize {
        let n = out.len().min(self.file_len.unwrap_or(self.len()).saturating_sub(off));
        self.load(off / 4096, (off + n).div_ceil(4096));
        self.read_at(off, &mut out[..n]);
        n
    }
    /// [`Self::write_at`], growing the file.
    pub fn write_file(&mut self, off: usize, data: &[u8]) {
        let end = off + data.len();
        if self.file_len.is_some_and(|l| l < end) {
            self.set_file_len(end);
        }
        self.load(off / 4096, end.div_ceil(4096));
        self.write_at(off, data);
    }
    /// Whether page `i` lies past the end of the file.
    fn past_end(&self, i: usize) -> bool {
        self.file_len.is_some_and(|l| i * 4096 >= l)
    }
    /// Pages actually backed by memory.
    pub fn resident(&self) -> usize {
        self.pages.len()
    }
    /// Number of them with index in `[lo, hi)`. A mapping of the whole buffer costs nothing to count: programs ask often, and
    /// a GPU's buffers have tens of thousands.
    fn resident_in(&self, lo: usize, hi: usize) -> usize {
        if lo == 0 && hi >= self.n { self.pages.len() } else { self.pages.range(lo..hi.max(lo)).count() }
    }
    /// Split at `byte` (page aligned), returning the tail.
    pub fn split_off(&mut self, byte: usize) -> PageBuf {
        let at = byte / 4096;
        let tail = self.pages.split_off(&at).into_iter().map(|(i, p)| (i - at, p)).collect();
        let packed = self.packed.split_off(&at).into_iter().map(|(i, p)| (i - at, p)).collect();
        let t = PageBuf { pages: tail, packed, n: self.n.saturating_sub(at), file_len: None, used: 0, source: None };
        self.n = self.n.min(at);
        t
    }
    /// Prepend `bytes` of zero pages (stack growth).
    pub fn prepend_zero(&mut self, bytes: usize) {
        let k = bytes / 4096;
        self.pages = core::mem::take(&mut self.pages).into_iter().map(|(i, p)| (i + k, p)).collect();
        self.packed = core::mem::take(&mut self.packed).into_iter().map(|(i, p)| (i + k, p)).collect();
        self.n += k;
    }
}

/// Compresses pages, one after the other with the same working memory.
pub struct Packer {
    state: Box<miniz_oxide::deflate::core::CompressorOxide>,
    out: Box<[u8; 2048]>,
}

impl Default for Packer {
    fn default() -> Self {
        // The fastest level, without a header.
        let flags = miniz_oxide::deflate::core::create_comp_flags_from_zip_params(1, 0, 0);
        Self { state: Box::new(miniz_oxide::deflate::core::CompressorOxide::new(flags)), out: Box::new([0; 2048]) }
    }
}

impl Packer {
    /// The page in at most half its size: more would not free anything, for memory is handed out in powers of two.
    fn pack(&mut self, page: &[u8; 4096]) -> Option<&[u8]> {
        use miniz_oxide::deflate::core::{compress, TDEFLFlush, TDEFLStatus};
        self.state.reset();
        let (status, _, n) = compress(&mut self.state, page, &mut self.out[..], TDEFLFlush::Finish);
        (status == TDEFLStatus::Done).then_some(&self.out[..n])
    }
}

/// Shared backing store (MAP_SHARED).
pub type SharedBuf = Rc<RefCell<PageBuf>>;

/// PROT_READ.
pub const PROT_READ: u32 = 1;
/// PROT_WRITE.
pub const PROT_WRITE: u32 = 2;
/// PROT_EXEC.
pub const PROT_EXEC: u32 = 4;
/// Page size.
pub const PAGE: u64 = 4096;
/// Highest user address + 1.
pub const USER_TOP: u64 = 0x0000_8000_0000_0000;
/// Stack top.
pub const STACK_TOP: u64 = 0x7fff_ffff_f000;
/// Maximum stack size (RLIMIT_STACK default).
pub const STACK_MAX: u64 = 8 << 20;
/// Top of the mmap area (grows down).
pub const MMAP_TOP: u64 = 0x7fff_f7e0_0000;
/// Per-process cap on mapped (virtual) memory; physical pages are only allocated on first touch.
pub const MEM_CAP: u64 = 1 << 46;

/// Round down to page.
pub fn floor(a: u64) -> u64 {
    a & !(PAGE - 1)
}
/// Round up to page.
pub fn ceil(a: u64) -> u64 {
    a.checked_add(PAGE - 1).map_or(u64::MAX & !(PAGE - 1), |v| v & !(PAGE - 1))
}

/// One mapped region.
#[derive(Clone, Debug)]
pub struct Region {
    /// Start (page aligned).
    pub start: u64,
    /// Protection bits.
    pub prot: u32,
    /// Backing bytes (`len() == size`).
    pub data: PageBuf,
    /// Label shown in /proc/self/maps.
    pub name: String,
    /// When set the bytes live in a buffer shared with other address spaces
    /// (`data` is empty); `(buffer, offset, length)`.
    pub shared: Option<(SharedBuf, usize, usize)>,
    /// A `MAP_PRIVATE` mapping of a file's page cache (`shared` is the file, `data` the pages this process
    /// wrote): as on Linux, a page reads the file's current page until the process writes it, and the first
    /// write copies it into `data`. Pages beyond the file live only in `data`.
    pub cow: bool,
    /// False for mappings that must never be made writable by `mprotect` (read-only/sealed shared files, vDSO).
    pub may_write: bool,
}

impl Region {
    /// Size in bytes.
    pub fn size(&self) -> u64 {
        match &self.shared {
            Some((_, _, n)) => *n as u64,
            None => self.data.len() as u64,
        }
    }
    /// End (exclusive).
    pub fn end(&self) -> u64 {
        self.start + self.size()
    }
    /// For a copy-on-write region: the file page backing page `i`, when the file reaches that far.
    fn cow_base(&self, i: usize) -> Option<usize> {
        let (b, o, _) = self.shared.as_ref()?;
        let j = o / 4096 + i;
        (self.cow && j < b.borrow().len() / 4096 && !self.data.has(i)).then_some(j)
    }
    /// Bytes of page `i` as the process sees them.
    fn page_bytes(&mut self, i: usize) -> [u8; 4096] {
        self.data.unpack(i);
        match &self.shared {
            Some((b, o, _)) if !self.cow || self.cow_base(i).is_some() => {
                let mut b = b.borrow_mut();
                b.load(o / 4096 + i, o / 4096 + i + 1);
                *b.page(o / 4096 + i)
            }
            _ => *self.data.page(i),
        }
    }
    /// Writable page `i` (copying a copy-on-write page from the file first); true when its address changed.
    fn page_for_write(&mut self, i: usize) -> (&mut [u8; 4096], bool) {
        if self.cow {
            if let Some(j) = self.cow_base(i) {
                let bytes = {
                    let mut b = self.shared.as_ref().unwrap().0.borrow_mut();
                    b.load(j, j + 1);
                    *b.page(j)
                };
                let (pg, _) = self.data.page_mut(i);
                *pg = bytes;
                return (pg, true);
            }
            return self.data.page_mut(i);
        }
        unreachable!("page_for_write is for copy-on-write regions")
    }
    /// Calls `f(page index, physical address, exclusively owned)` for resident pages in `[lo, hi)`.
    fn each_present(&self, lo: usize, hi: usize, mut f: impl FnMut(usize, u64, bool)) {
        if self.cow {
            self.data.present(lo, hi).for_each(|(i, a, own)| f(i, a, own));
            if let Some((b, o, _)) = &self.shared {
                let o = *o / 4096;
                b.borrow().present(o + lo, o + hi).filter(|(i, _, _)| !self.data.has(i - o)).for_each(|(i, a, _)| f(i - o, a, false));
            }
            return;
        }
        match &self.shared {
            Some((b, o, _)) => {
                let o = *o / 4096;
                b.borrow().present(o + lo, o + hi).for_each(|(i, a, own)| f(i - o, a, own))
            }
            None => self.data.present(lo, hi).for_each(|(i, a, own)| f(i, a, own)),
        }
    }
}

/// The address space of a process, which a `vfork` child (or any `CLONE_VM` process) uses together with its parent.
#[derive(Clone)]
pub struct Space(Rc<core::cell::UnsafeCell<UserMem>>);

impl Space {
    /// An address space for one process, so far.
    pub fn new(mem: UserMem) -> Self {
        Space(Rc::new(core::cell::UnsafeCell::new(mem)))
    }
}
impl core::ops::Deref for Space {
    type Target = UserMem;
    fn deref(&self) -> &UserMem {
        // SAFETY: `Rc` keeps it on one thread at a time (the kernel lock's holder), and the system call layer works on
        // one process at a time: it never holds a reference into one process's memory while it changes another's that
        // could be the same.
        unsafe { &*self.0.get() }
    }
}
impl core::ops::DerefMut for Space {
    fn deref_mut(&mut self) -> &mut UserMem {
        // SAFETY: as above.
        unsafe { &mut *self.0.get() }
    }
}
impl core::fmt::Debug for Space {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        (**self).fmt(f)
    }
}

/// Process address space.
#[derive(Clone, Debug)]
pub struct UserMem {
    /// Different for every address space there ever was.
    pub id: u64,
    regions: BTreeMap<u64, Region>,
    /// Initial program break.
    pub brk_start: u64,
    /// Current program break.
    pub brk: u64,
    stack: Option<u64>,
    total: u64,
    /// Bumped on every change of the mapping layout / protections (page-table cache key).
    pub version: u64,
    /// Pages whose physical backing changed outside a fault (kernel writes allocating or
    /// breaking copy-on-write); the page-table owner refreshes them via [`UserMem::take_remap`].
    remap: Vec<u64>,
    /// Every private page became copy-on-write: the page tables must lose their write permissions.
    pub protect_all: bool,
    /// A translation other processors may hold has changed or gone since [`UserMem::take_remap`].
    pub stale: bool,
}

impl Default for UserMem {
    fn default() -> Self {
        Self::new()
    }
}

impl UserMem {
    /// Empty address space.
    pub fn new() -> Self {
        Self { id: NEXT_ID.fetch_add(1, Ordering::Relaxed), regions: BTreeMap::new(), brk_start: 0, brk: 0, stack: None, total: 0, version: 0, remap: Vec::new(), protect_all: false, stale: false }
    }

    /// All regions in address order.
    pub fn regions(&self) -> impl Iterator<Item = &Region> {
        self.regions.values()
    }

    /// Bytes currently mapped.
    pub fn mapped(&self) -> u64 {
        self.total
    }

    /// Pages backed by memory (private pages; shared buffers counted once per mapping).
    pub fn resident_pages(&self) -> usize {
        self.regions.values().map(|r| match &r.shared {
            Some((b, o, n)) => b.borrow().resident_in(o / 4096, (o + n) / 4096) + if r.cow { r.data.resident() } else { 0 },
            None => r.data.resident(),
        }).sum()
    }

    /// The regions that have a part in [start, end), in order. They do not overlap, so only the last one before `start` can
    /// reach into it.
    fn touching(&self, start: u64, end: u64) -> impl Iterator<Item = &Region> {
        let from = self.regions.range(..=start).next_back().filter(|(_, r)| r.end() > start).map_or(start, |(k, _)| *k);
        self.regions.range(from..end.max(from)).map(|(_, r)| r)
    }

    fn overlaps(&self, start: u64, end: u64) -> bool {
        self.touching(start, end).next().is_some()
    }

    /// Is [start,end) completely unmapped?
    pub fn is_free(&self, start: u64, end: u64) -> bool {
        !self.overlaps(start, end)
    }

    fn split_at(&mut self, addr: u64) {
        let Some((&k, r)) = self.regions.range_mut(..addr).next_back() else { return };
        if r.end() > addr {
            let cut = (addr - k) as usize;
            let (tail, shared) = match r.shared.as_mut() {
                Some((buf, off, n)) => {
                    let t = (buf.clone(), *off + cut, *n - cut);
                    *n = cut;
                    (if r.cow { r.data.split_off(cut) } else { PageBuf::default() }, Some(t))
                }
                None => (r.data.split_off(cut), None),
            };
            let nr = Region { start: addr, prot: r.prot, data: tail, name: r.name.clone(), shared, cow: r.cow, may_write: r.may_write };
            self.regions.insert(addr, nr);
        }
    }

    /// Map [start, start+len) replacing whatever was there. `init` is copied to the start.
    pub fn map_fixed(&mut self, start: u64, len: u64, prot: u32, init: &[u8], name: &str) -> Result<(), i64> {
        if start % PAGE != 0 || len == 0 {
            return Err(EINVAL);
        }
        let len = ceil(len);
        let end = start.checked_add(len).filter(|&e| e <= USER_TOP).ok_or(ENOMEM)?;
        let freed: u64 = self.touching(start, end).map(|r| r.end().min(end) - r.start.max(start)).sum();
        if self.total - freed + len > MEM_CAP {
            return Err(ENOMEM);
        }
        self.unmap(start, len)?;
        let mut data = PageBuf::zeroed(len);
        for (i, c) in init[..init.len().min(data.len())].chunks(4096).enumerate() {
            if c.iter().any(|&b| b != 0) {
                data.page_mut(i).0[..c.len()].copy_from_slice(c);
            }
        }
        // page tables: updated per page through `remap` (new pages are demand-zero; init pages are queued below)
        self.regions.insert(start, Region { start, prot, data, name: name.to_string(), shared: None, cow: false, may_write: true });
        self.total += len;
        self.queue_resident(start, start + len);
        Ok(())
    }

    /// Convert a region (or new mapping) to shared backing. Used for `MAP_SHARED`.
    pub fn make_shared(&mut self, start: u64, len: u64) {
        let end = start + ceil(len);
        self.split_at(start);
        self.split_at(end);
        (self.version, self.stale) = (self.version + 1, true);
        for (_, r) in self.regions.range_mut(start..end) {
            if r.shared.is_none() {
                let mut d = core::mem::take(&mut r.data);
                let packed: Vec<usize> = d.packed.keys().copied().collect();
                packed.into_iter().for_each(|i| drop(d.unpack(i)));
                d.unshare();
                let n = d.len();
                r.shared = Some((Rc::new(RefCell::new(d)), 0, n));
            }
        }
    }

    /// Address space for a `fork` child: private pages become copy-on-write in both spaces
    /// (the parent's page tables lose their write permissions), shared mappings stay shared.
    pub fn fork(&mut self) -> UserMem {
        (self.protect_all, self.stale) = (true, true);
        let mut c = self.clone();
        c.protect_all = false;
        c.id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        c.remap.clear();
        c
    }

    /// Queue every resident page of the regions overlapping [start, end) for a page-table refresh.
    fn queue_resident(&mut self, start: u64, end: u64) {
        let mut q = Vec::new();
        for r in self.touching(start, end) {
            let lo = (start.max(r.start) - r.start) / PAGE;
            let hi = (end.min(r.end()) - r.start) / PAGE;
            r.each_present(lo as usize, hi as usize, |i, _, _| q.push(r.start + i as u64 * PAGE));
        }
        self.stale |= !q.is_empty();
        self.remap.extend(q);
    }

    /// `madvise(MADV_DONTNEED)`: private pages in [start, start+len) become demand-zero again
    /// (shared mappings keep their contents, as on Linux).
    pub fn discard(&mut self, start: u64, len: u64) {
        let end = start.saturating_add(ceil(len));
        let mut q = Vec::new();
        let from = self.touching(start, end).next().map_or(end, |r| r.start);
        for r in self.regions.range_mut(from..end.max(from)).map(|r| r.1).filter(|r| r.shared.is_none() || r.cow) {
            let lo = ((start.max(r.start) - r.start) / PAGE) as usize;
            let hi = ((end.min(r.end()) - r.start) / PAGE) as usize;
            r.each_present(lo, hi, |i, _, _| q.push(r.start + i as u64 * PAGE));
            r.data.discard(lo, hi);
        }
        self.stale |= !q.is_empty();
        self.remap.extend(q);
    }

    /// The page at `va` was not used for a while: frees its memory if it is the process's own, and zero or easy to compress.
    /// It comes back when it is touched. No processor may be using it.
    pub fn pack(&mut self, va: u64, packer: &mut Packer) -> bool {
        let Some(r) = self.find(va).filter(|r| r.shared.is_none() || r.cow) else { return false };
        let (k, i) = (r.start, ((va - r.start) / PAGE) as usize);
        let zero_is_file = r.cow; // a zero page over a file is not the same as none
        let data = &mut self.regions.get_mut(&k).unwrap().data;
        if zero_is_file && data.pages.get(&i).is_some_and(|p| p.0.iter().all(|b| *b == 0)) || !data.pack(i, packer) {
            return false;
        }
        self.remap.push(floor(va));
        self.stale = true;
        true
    }
    /// Pages that are packed.
    pub fn packed_pages(&self) -> usize {
        self.regions.values().map(|r| r.data.packed.len()).sum()
    }
    /// Pages only this process has: what ending it gives back.
    pub fn own_pages(&self) -> usize {
        self.regions.values().map(|r| r.data.present(0, usize::MAX).filter(|p| p.2).count() + r.data.packed.len() / 2).sum()
    }

    /// Pages to refresh in the page tables (see `remap`).
    pub fn take_remap(&mut self) -> Vec<u64> {
        self.stale = false;
        core::mem::take(&mut self.remap)
    }

    /// Current page-table entry for `va`: (physical address, effective prot), `None` if unmapped/untouched.
    pub fn pte(&self, va: u64) -> Option<(u64, u32)> {
        let r = self.find(va)?;
        let i = ((floor(va) - r.start) / PAGE) as usize;
        let (pa, own) = match &r.shared {
            // Copy-on-write: the file's page read-only until this process writes it.
            Some((b, _, _)) if r.cow => match r.cow_base(i) {
                Some(j) => (b.borrow().page_addr(j)?.0, false),
                None => r.data.page_addr(i)?,
            },
            Some((b, o, _)) => b.borrow().page_addr(o / 4096 + i)?,
            None => r.data.page_addr(i)?,
        };
        Some((pa, if own { r.prot } else { r.prot & !PROT_WRITE }))
    }

    /// Highest free gap of `len` bytes below [`MMAP_TOP`] (top-down first fit, so freed ranges are reused).
    pub fn gap(&self, len: u64) -> Result<u64, i64> {
        if len == 0 {
            return Err(EINVAL);
        }
        let len = ceil(len);
        if len > MMAP_TOP {
            return Err(ENOMEM);
        }
        let mut top = MMAP_TOP;
        for (_, r) in self.regions.range(..MMAP_TOP).rev() {
            if r.end() <= top.saturating_sub(len) {
                break;
            }
            top = r.start;
        }
        top.checked_sub(len).filter(|&s| s >= 0x1_0000).ok_or(ENOMEM)
    }

    /// Find a free gap below [`MMAP_TOP`] and map it.
    pub fn map_anywhere(&mut self, len: u64, prot: u32, init: &[u8], name: &str) -> Result<u64, i64> {
        let start = self.gap(len)?;
        self.map_fixed(start, len, prot, init, name)?;
        Ok(start)
    }

    /// Map [start, start+len) onto bytes `off..` of a buffer other address spaces (or a file's
    /// page cache) also map: writes are visible through every mapping. `start == None` picks a gap.
    pub fn map_shared_buf(&mut self, start: Option<u64>, len: u64, prot: u32, buf: SharedBuf, off: usize, name: &str) -> Result<u64, i64> {
        self.map_buf(start, len, prot, buf, off, name, false)
    }

    /// A `MAP_PRIVATE` mapping of bytes `off..` of a file's page cache: each page shows the file's current
    /// contents until this process writes it (copy-on-write, see [`Region::cow`]). Wine reads the session
    /// objects wineserver keeps adding to a memfd through such a mapping.
    pub fn map_private_view(&mut self, start: Option<u64>, len: u64, prot: u32, buf: SharedBuf, off: usize, name: &str) -> Result<u64, i64> {
        self.map_buf(start, len, prot, buf, off, name, true)
    }

    #[allow(clippy::too_many_arguments)]
    fn map_buf(&mut self, start: Option<u64>, len: u64, prot: u32, buf: SharedBuf, off: usize, name: &str, cow: bool) -> Result<u64, i64> {
        let len = ceil(len);
        let start = match start {
            Some(s) => s,
            None => self.gap(len)?,
        };
        if start % PAGE != 0 || off % 4096 != 0 || len == 0 {
            return Err(EINVAL);
        }
        let len_usize = usize::try_from(len).map_err(|_| ENOMEM)?;
        let off_end = off.checked_add(len_usize).ok_or(EINVAL)?;
        let end = start.checked_add(len).filter(|&e| e <= USER_TOP).ok_or(ENOMEM)?;
        let freed: u64 = self.touching(start, end).map(|r| r.end().min(end) - r.start.max(start)).sum();
        if self.total - freed + len > MEM_CAP {
            return Err(ENOMEM);
        }
        self.unmap(start, len)?;
        let moved = {
            let mut b = buf.borrow_mut();
            if !cow {
                b.grow_to(off_end); // a private view never changes the file's length
            }
            b.unshare()
        };
        // The range's old entries were queued by unmap above and the new pages fault in on first touch, so the
        // page tables need a full rebuild only when unshare moved pages other mappings of `buf` still point at.
        // (Rebuilding on every file mapping made each DLL a program loads cost a whole address-space walk.)
        if moved {
            (self.version, self.stale) = (self.version + 1, true);
        }
        self.regions.insert(start, Region { start, prot, data: PageBuf::default(), name: name.to_string(), shared: Some((buf, off, len_usize)), cow, may_write: true });
        if cow {
            self.regions.get_mut(&start).unwrap().data = PageBuf::zeroed(len);
        }
        self.total += len;
        Ok(start)
    }

    /// Unmap [start, start+len) (partial regions are split). Unmapped holes are fine.
    pub fn unmap(&mut self, start: u64, len: u64) -> Result<(), i64> {
        if start % PAGE != 0 {
            return Err(EINVAL);
        }
        let end = start.checked_add(ceil(len)).ok_or(EINVAL)?;
        self.split_at(start);
        self.split_at(end);
        // page tables: updated per page through `remap` (the removed pages are queued below)
        self.queue_resident(start, end);
        let keys: Vec<u64> = self.regions.range(start..end).map(|(&k, _)| k).collect();
        for k in keys {
            if let Some(r) = self.regions.remove(&k) {
                self.total -= r.size();
            }
        }
        Ok(())
    }

    /// `mprotect`: the whole range must be mapped, and write may only be added where the mapping permits it.
    pub fn protect(&mut self, start: u64, len: u64, prot: u32) -> Result<(), i64> {
        if start % PAGE != 0 || prot & !7 != 0 {
            return Err(EINVAL);
        }
        let end = start.checked_add(ceil(len)).ok_or(EINVAL)?;
        let mut cur = start;
        while cur < end {
            let r = self.find(cur).ok_or(ENOMEM)?;
            if prot & PROT_WRITE != 0 && !r.may_write {
                return Err(EACCES);
            }
            cur = r.end();
        }
        self.split_at(start);
        self.split_at(end);
        // page tables: updated per page through `remap` (the affected pages are queued below)
        for (_, r) in self.regions.range_mut(start..end) {
            r.prot = prot;
        }
        self.queue_resident(start, end);
        Ok(())
    }

    /// Forbids `mprotect` from adding write to [start, start+len) (read-only/sealed shared files, vDSO).
    pub fn forbid_write(&mut self, start: u64, len: u64) {
        let end = start.saturating_add(ceil(len));
        if end <= start {
            return;
        }
        self.split_at(start);
        self.split_at(end);
        for (_, r) in self.regions.range_mut(start..end) {
            r.may_write = false;
            r.prot &= !PROT_WRITE;
        }
        self.queue_resident(start, end);
    }

    /// Whether the mapping containing `addr` may be made writable by `mprotect`.
    pub fn may_write(&self, addr: u64) -> bool {
        self.find(addr).is_some_and(|r| r.may_write)
    }

    /// Whether [addr, addr+len) is still one `MAP_SHARED` mapping of the file `name` (not replaced since).
    pub fn maps_file_shared(&self, addr: u64, len: u64, name: &str) -> bool {
        let mut a = addr;
        let end = addr.saturating_add(ceil(len));
        while a < end {
            let Some(r) = self.find(a).filter(|r| r.shared.is_some() && !r.cow && r.name == name) else { return false };
            a = r.end();
        }
        true
    }

    /// For a shared mapping containing `addr`: its buffer, the buffer offset of `addr`, and the region name.
    pub fn shared_at(&self, addr: u64) -> Option<(SharedBuf, usize, String)> {
        let r = self.find(addr)?;
        let (b, o, _) = r.shared.as_ref()?;
        Some((b.clone(), o + (floor(addr) - r.start) as usize, r.name.clone()))
    }

    fn find(&self, addr: u64) -> Option<&Region> {
        self.regions.range(..=addr).next_back().map(|(_, r)| r).filter(|r| r.end() > addr)
    }

    /// Protection of the page containing `addr`.
    pub fn prot_at(&self, addr: u64) -> Option<u32> {
        self.find(addr).map(|r| r.prot)
    }

    /// Mark the region at `top` as the growable stack (grows down to `top - STACK_MAX`).
    pub fn set_stack(&mut self, start: u64) {
        self.stack = Some(start);
    }

    fn grow_stack(&mut self, addr: u64) {
        let Some(s) = self.stack else { return };
        let Some(cur) = self.regions.get(&s).filter(|r| r.shared.is_none()).map(|r| (r.end(), r.prot, r.data.len())) else { return };
        let low = cur.0 - STACK_MAX;
        let want = floor(addr);
        if want >= s || want < low || self.regions.range(want..s).next().is_some() {
            return;
        }
        let mut r = self.regions.remove(&s).unwrap();
        r.data.prepend_zero((s - want) as usize);
        // page tables: updated per page through `remap` (new stack pages are demand-zero)
        r.start = want;
        self.total += s - want;
        self.stack = Some(want);
        self.regions.insert(want, r);
    }

    /// Copy `buf.len()` bytes out of user memory (kernel access: ignores PROT).
    pub fn read(&mut self, addr: u64, buf: &mut [u8]) -> Result<(), i64> {
        let mut a = addr;
        let mut off = 0;
        while off < buf.len() {
            if self.find(a).is_none() {
                self.grow_stack(a);
            }
            let k = self.find(a).ok_or(EFAULT)?.start;
            let r = self.regions.get_mut(&k).unwrap();
            if r.prot & PROT_READ == 0 {
                return Err(EFAULT); // as copy_from_user: PROT_NONE pages are not readable
            }
            let s = (a - r.start) as usize;
            let n = (4096 - s % 4096).min(buf.len() - off);
            let (i, po) = (s / 4096, s % 4096);
            match &r.shared {
                Some(_) if r.cow => buf[off..off + n].copy_from_slice(&r.page_bytes(i)[po..po + n]),
                Some((b, o, _)) => {
                    let mut b = b.borrow_mut();
                    b.load(o / 4096 + i, o / 4096 + i + 1);
                    buf[off..off + n].copy_from_slice(&b.page(o / 4096 + i)[po..po + n]);
                }
                None => {
                    r.data.unpack(i);
                    buf[off..off + n].copy_from_slice(&r.data.page(i)[po..po + n]);
                }
            }
            off += n;
            a = a.checked_add(n as u64).ok_or(EFAULT)?;
        }
        Ok(())
    }

    /// Copy bytes into user memory on behalf of a syscall: like Linux's copy_to_user, a page the
    /// process cannot write is `EFAULT` (programs probe protections this way).
    pub fn write(&mut self, addr: u64, data: &[u8]) -> Result<(), i64> {
        let mut a = addr;
        let mut off = 0;
        while off < data.len() {
            if self.find(a).is_none() {
                self.grow_stack(a);
            }
            let found = self.find(a).ok_or(EFAULT)?;
            if found.prot & PROT_WRITE == 0 {
                return Err(EFAULT);
            }
            let k = found.start;
            let r = self.regions.get_mut(&k).unwrap();
            let s = (a - r.start) as usize;
            let n = (4096 - s % 4096).min(data.len() - off);
            let (i, po) = (s / 4096, s % 4096);
            let moved = match &r.shared {
                Some(_) if r.cow => {
                    let (pg, m) = r.page_for_write(i);
                    pg[po..po + n].copy_from_slice(&data[off..off + n]);
                    m
                }
                Some((b, o, _)) => {
                    let mut b = b.borrow_mut();
                    b.load(o / 4096 + i, o / 4096 + i + 1);
                    let (pg, m) = b.page_mut(o / 4096 + i);
                    pg[po..po + n].copy_from_slice(&data[off..off + n]);
                    m
                }
                None => {
                    let (pg, m) = r.data.page_mut(i);
                    pg[po..po + n].copy_from_slice(&data[off..off + n]);
                    m
                }
            };
            if moved {
                self.remap.push(floor(a));
                self.stale = true;
            }
            off += n;
            a = a.checked_add(n as u64).ok_or(EFAULT)?;
        }
        Ok(())
    }

    /// Read a `Vec`.
    pub fn read_vec(&mut self, addr: u64, len: usize) -> Result<Vec<u8>, i64> {
        if len > (1 << 28) {
            return Err(EINVAL);
        }
        let mut v = vec![0u8; len];
        self.read(addr, &mut v)?;
        Ok(v)
    }
    /// Read a u64.
    pub fn read_u64(&mut self, addr: u64) -> Result<u64, i64> {
        let mut b = [0u8; 8];
        self.read(addr, &mut b)?;
        Ok(u64::from_le_bytes(b))
    }
    /// Read a u32.
    pub fn read_u32(&mut self, addr: u64) -> Result<u32, i64> {
        let mut b = [0u8; 4];
        self.read(addr, &mut b)?;
        Ok(u32::from_le_bytes(b))
    }
    /// Write a u64.
    pub fn write_u64(&mut self, addr: u64, v: u64) -> Result<(), i64> {
        self.write(addr, &v.to_le_bytes())
    }
    /// Write a u32.
    pub fn write_u32(&mut self, addr: u64, v: u32) -> Result<(), i64> {
        self.write(addr, &v.to_le_bytes())
    }
    /// Replaces the word at `addr` by `new` if it is `old`, in one step also for threads running on other processors.
    /// Returns what was there.
    pub fn compare_exchange(&mut self, addr: u64, old: u32, new: u32) -> Result<u32, i64> {
        if addr % 4 != 0 {
            return Err(EINVAL);
        }
        // As a write of the program would: the page becomes its own first.
        let (va, pa, prot) = self.handle_fault(addr, true).ok_or(EFAULT)?;
        if prot & PROT_WRITE == 0 {
            return Err(EFAULT);
        }
        self.remap.push(va);
        self.stale = true;
        // SAFETY: `pa` is the page itself (backing pages are identity mapped and stay while `self` maps them); the word
        // lies in it, aligned.
        let cell = unsafe { &*((pa + addr % PAGE) as *const core::sync::atomic::AtomicU32) };
        Ok(cell.compare_exchange(old, new, Ordering::SeqCst, Ordering::SeqCst).unwrap_or_else(|now| now))
    }

    /// Changes the word at `addr` by `f` in one step. Returns what was there.
    pub fn update_u32(&mut self, addr: u64, f: impl Fn(u32) -> u32) -> Result<u32, i64> {
        let mut now = self.read_u32(addr)?;
        loop {
            match self.compare_exchange(addr, now, f(now))? {
                seen if seen == now => return Ok(now),
                seen => now = seen,
            }
        }
    }

    /// Read a NUL-terminated string (max `max` bytes).
    pub fn read_cstr(&mut self, addr: u64, max: usize) -> Result<String, i64> {
        let mut out = Vec::new();
        loop {
            // A piece of the page at a time: what follows the text need not be readable.
            let (at, mut b) = (addr + out.len() as u64, [0u8; 128]);
            let b = &mut b[..(4096 - at as usize % 4096).min(128)];
            self.read(at, b)?;
            let end = b.iter().position(|c| *c == 0);
            out.extend_from_slice(&b[..end.unwrap_or(b.len())]);
            if out.len() > max {
                return Err(ENAMETOOLONG);
            }
            if end.is_some() {
                break;
            }
        }
        String::from_utf8(out).map_err(|e| {
            let _ = e;
            EINVAL
        })
    }

    /// `brk(addr)`: returns the resulting break.
    pub fn set_brk(&mut self, want: u64) -> u64 {
        if self.brk_start == 0 || want < self.brk_start || want >= MMAP_TOP - (1 << 30) {
            return self.brk;
        }
        let (old_end, new_end) = (ceil(self.brk), ceil(want));
        if new_end > old_end {
            if !self.is_free(old_end, new_end) || new_end - self.brk_start > (1 << 30) {
                return self.brk;
            }
            if self.map_fixed(old_end, new_end - old_end, PROT_READ | PROT_WRITE, &[], "[heap]").is_err() {
                return self.brk;
            }
        } else if new_end < old_end {
            self.unmap(new_end, old_end - new_end).ok();
        }
        self.brk = want;
        self.brk
    }

    /// Calls `f(virtual address, backing page address, prot)` for every resident page;
    /// copy-on-write pages are reported without `PROT_WRITE`.
    pub fn for_each_page(&self, mut f: impl FnMut(u64, u64, u32)) {
        for r in self.regions.values() {
            r.each_present(0, (r.size() / PAGE) as usize, |i, pa, own| {
                f(r.start + i as u64 * PAGE, pa, if own { r.prot } else { r.prot & !PROT_WRITE })
            });
        }
    }

    /// Resolve a user page fault at `addr` (`write` from the error code): grows the stack,
    /// fills demand-zero pages and breaks copy-on-write. Returns the page to (re)map as
    /// `(va, pa, prot)`, or `None` when the access is a genuine fault.
    pub fn handle_fault(&mut self, addr: u64, write: bool) -> Option<(u64, u64, u32)> {
        self.handle_access(addr, if write { PROT_WRITE } else { PROT_READ | PROT_EXEC })
    }

    /// [`UserMem::handle_fault`] for an instruction fetch (`exec`), a write, or a read: a fetch from a page without
    /// execute permission is a genuine fault (remapping it unchanged would fault again forever).
    pub fn handle_fault_kind(&mut self, addr: u64, write: bool, exec: bool) -> Option<(u64, u64, u32)> {
        self.handle_access(addr, if write { PROT_WRITE } else if exec { PROT_EXEC } else { PROT_READ | PROT_EXEC })
    }

    fn handle_access(&mut self, addr: u64, need: u32) -> Option<(u64, u64, u32)> {
        if self.find(addr).is_none() {
            self.grow_stack(addr);
        }
        let r = self.find(addr)?;
        if r.prot & need == 0 {
            return None;
        }
        let write = need == PROT_WRITE;
        let k = r.start;
        let va = floor(addr);
        let i = ((va - k) / PAGE) as usize;
        let r = self.regions.get_mut(&k).unwrap();
        match &r.shared {
            Some((b, _, _)) if r.cow => {
                if write {
                    r.page_for_write(i);
                } else if let Some(j) = r.cow_base(i) {
                    let mut b = b.borrow_mut();
                    b.load(j, j + 1);
                    if b.page_addr(j).is_none() {
                        b.page_mut(j); // the file page itself, shared with every other mapping
                    }
                } else if r.data.page_addr(i).is_none() {
                    r.data.page_mut(i); // beyond the file: private zero page
                }
            }
            Some((b, o, _)) if b.borrow().past_end(o / 4096 + i) => return None,
            Some((b, o, _)) => {
                let mut b = b.borrow_mut();
                b.load(o / 4096 + i, o / 4096 + i + 1);
                if write || b.page_addr(o / 4096 + i).is_none() {
                    b.page_mut(o / 4096 + i);
                }
            }
            None => {
                if write || r.data.page_addr(i).is_none() {
                    r.data.page_mut(i);
                }
                // Whoever wrote the page before goes on, as a rule: the next few come along.
                if write && i > 0 && r.data.page_addr(i - 1).is_some() {
                    for next in i + 1..(i + 1 + AHEAD).min(r.data.n) {
                        if r.data.has(next) {
                            break;
                        }
                        r.data.page_mut(next);
                    }
                }
            }
        }
        self.pte(va).map(|(pa, prot)| (va, pa, prot))
    }

    /// Whether `addr` is mapped, but past the end of the file it maps (SIGBUS rather than SIGSEGV).
    pub fn past_file(&self, addr: u64) -> bool {
        let Some(r) = self.find(addr) else { return false };
        let i = ((addr - r.start) / PAGE) as usize;
        r.shared.as_ref().is_some_and(|(b, o, _)| b.borrow().past_end(o / 4096 + i))
    }

    /// Mappings of a file that got another name.
    pub fn rename_file(&mut self, moved: &dyn Fn(&str) -> Option<String>) {
        for r in self.regions.values_mut().filter(|r| r.shared.is_some()) {
            if let Some(n) = moved(&r.name) {
                r.name = n;
            }
        }
    }

    /// Mapping containing `addr`: (its name, offset of `addr` from the mapping start) — for crash reports.
    pub fn locate(&self, addr: u64) -> Option<(&str, u64)> {
        let r = self.find(addr)?;
        // A library is several mappings with one name (with gaps between segments): measure from its first one.
        let start = self.regions.range(..=r.start).map(|(_, q)| q).find(|q| q.name == r.name).map_or(r.start, |q| q.start);
        Some((r.name.as_str(), addr - start))
    }

    /// `/proc/self/maps` text.
    pub fn maps(&self) -> String {
        let mut s = String::new();
        for r in self.regions.values() {
            let p = |b, c| if r.prot & b != 0 { c } else { '-' };
            let shared = r.shared.is_some() && !r.cow;
            let off = r.shared.as_ref().filter(|_| r.name.starts_with('/')).map_or(0, |s| s.1);
            s.push_str(&format!("{:08x}-{:08x} {}{}{}{} {off:08x} 00:{:02x} {:<26} {}\n", r.start, r.end(), p(PROT_READ, 'r'), p(PROT_WRITE, 'w'), p(PROT_EXEC, 'x'), if shared { 's' } else { 'p' }, u32::from(r.name.starts_with('/')), u32::from(r.name.starts_with('/')), r.name));
        }
        s
    }
}

#[cfg(test)]
mod pack_tests {
    extern crate std;
    use super::*;
    use std::println;

    fn text(seed: u8) -> Vec<u8> {
        (0..4096).map(|i| if i % 64 < 40 { seed } else { (i / 64) as u8 }).collect()
    }

    #[test]
    fn packed_pages_come_back_whoever_looks() {
        let (mut m, mut p) = (UserMem::new(), Packer::default());
        let at = m.map_anywhere(8 * PAGE, PROT_READ | PROT_WRITE, &[], "x").unwrap();
        for i in 0..6 {
            m.write(at + i * PAGE, &text(i as u8 + 1)).unwrap();
        }
        let mut x = 0x2545_f491_4f6c_dd1du64;
        let noise: Vec<u8> = (0..4096).map(|_| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            (x >> 32) as u8
        }).collect();
        m.write(at + 6 * PAGE, &noise).unwrap();
        m.write(at + 7 * PAGE, &[1]).unwrap();
        m.write(at + 7 * PAGE, &[0]).unwrap();
        m.take_remap();
        let done: Vec<bool> = (0..8).map(|i| m.pack(at + i * PAGE, &mut p)).collect();
        assert_eq!(done, [true, true, true, true, true, true, false, true], "noise stays, zeros go");
        assert_eq!((m.packed_pages(), m.resident_pages(), m.take_remap().len()), (6, 1, 7));
        assert!((0..6).all(|i| m.pte(at + i * PAGE).is_none()), "the page tables forget them");
        // A system call reads one and writes one, a program faults on two, one is only partly overwritten.
        assert_eq!(m.read_vec(at, 4096).unwrap(), text(1));
        m.write(at + PAGE + 100, b"new").unwrap();
        let mut want = text(2);
        want[100..103].copy_from_slice(b"new");
        assert_eq!(m.read_vec(at + PAGE, 4096).unwrap(), want);
        assert!(m.handle_fault(at + 2 * PAGE, false).is_some() && m.handle_fault(at + 3 * PAGE, true).is_some());
        assert_eq!((m.read_vec(at + 2 * PAGE, 4096).unwrap(), m.read_vec(at + 3 * PAGE, 4096).unwrap()), (text(3), text(4)));
        // Fork, splitting and moving keep them; discarding does not.
        let mut child = m.fork();
        m.protect(at + 4 * PAGE, PAGE, PROT_READ).unwrap();
        assert_eq!((child.read_vec(at + 4 * PAGE, 4096).unwrap(), m.read_vec(at + 4 * PAGE, 4096).unwrap()), (text(5), text(5)));
        assert_eq!(child.read_vec(at + 5 * PAGE, 4096).unwrap(), text(6));
        m.discard(at + 5 * PAGE, PAGE);
        assert_eq!((m.read_vec(at + 5 * PAGE, 4096).unwrap(), m.packed_pages()), (vec![0; 4096], 0));
    }

    /// How long packing takes: cargo test --release -- --ignored --nocapture packing_speed
    #[test]
    #[ignore]
    fn packing_speed() {
        let (mut m, mut p) = (UserMem::new(), Packer::default());
        let at = m.map_anywhere(4096 * PAGE, 3, &[], "x").unwrap();
        let exe = std::fs::read(std::env::current_exe().unwrap()).unwrap();
        for i in 0..4096 {
            m.write(at + i * PAGE, &exe[i as usize * 509 % (exe.len() - 4096)..][..4096]).unwrap();
        }
        let t = std::time::Instant::now();
        let n = (0..4096).filter(|i| m.pack(at + i * PAGE, &mut p)).count();
        println!("pack {:?} a page, {n} of 4096 packed", t.elapsed() / 4096);
        let t = std::time::Instant::now();
        (0..4096).for_each(|i| drop(m.handle_fault(at + i * PAGE, true)));
        println!("unpack {:?} a page", t.elapsed() / 4096);
    }

    #[test]
    fn a_packed_private_page_still_hides_the_file_below() {
        let (mut m, mut p) = (UserMem::new(), Packer::default());
        let mut file = PageBuf::default();
        file.write_at(0, &[7; 3 * 4096]);
        let file = Rc::new(RefCell::new(file));
        let at = m.map_private_view(None, 3 * PAGE, PROT_READ | PROT_WRITE, file.clone(), 0, "/f").unwrap();
        m.write(at, &text(9)).unwrap();
        m.write(at + PAGE, &[0; 4096]).unwrap();
        assert!(m.pack(at, &mut p));
        assert!(!m.pack(at + PAGE, &mut p), "zeros the process wrote are not the file's bytes");
        assert!(!m.pack(at + 2 * PAGE, &mut p), "the file's own page is not the process's");
        let mut seen = Vec::new();
        m.for_each_page(|va, _, _| seen.push(va));
        assert_eq!(seen, [at + PAGE, at + 2 * PAGE], "the file's first page does not show through");
        assert_eq!(m.pte(at), None);
        let (_, pa, prot) = m.handle_fault(at, false).unwrap();
        assert_ne!((pa, prot & PROT_WRITE), (file.borrow().page_addr(0).unwrap().0, 0));
        assert_eq!(m.read_vec(at, 4096).unwrap(), text(9));
        assert_eq!(m.read_vec(at + PAGE, 8).unwrap(), [0; 8]);
        // Making it shared unpacks what is left.
        let own = m.map_anywhere(PAGE, 3, &text(3), "y").unwrap();
        assert!(m.pack(own, &mut p));
        m.make_shared(own, PAGE);
        assert_eq!(m.read_vec(own, 4096).unwrap(), text(3));
    }
}
