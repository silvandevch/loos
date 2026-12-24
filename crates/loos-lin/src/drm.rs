//! The GPU as programs see it: `/dev/dri/renderD128` with the interface of Linux's `virtio_gpu` driver
//! (`include/uapi/drm/virtgpu_drm.h`). Mesa's drivers for it (virgl for OpenGL, venus for Vulkan) run as they are; what they
//! want done becomes virtio-gpu messages for the host ([`LinGpu`]).
//!
//! A *buffer object* ([`Bo`]) is memory the GPU works with. Its pages are a program's to map: the guest's own, which the host
//! copies to and from, or the host's, seen through a window. Programs name buffers by handles of their open device, and pass
//! them on as descriptors (dma-buf), to the desktop among others.
//!
//! Every piece of work gets a number, its *fence*; the host reports numbers that are done. Whoever waits for one is woken in
//! [`LinSystem::gpu_poll`].

use super::*;
use crate::mem::DevicePage;
use crate::wayland::Fetch;
use alloc::collections::BTreeSet;

/// What the host's GPU can do.
#[derive(Default, Clone)]
pub struct GpuInfo {
    /// Buffers can be plain memory, and contexts name their command set.
    pub blob: bool,
    pub contexts: bool,
    /// Command sets: number, version, capabilities.
    pub capsets: Vec<(u32, u32, Vec<u8>)>,
    /// Physical memory in which the host's memory can be shown: start and size.
    pub window: Option<(u64, u64)>,
}

/// The way to the host's GPU, for virtio-gpu messages.
pub trait LinGpu {
    fn info(&self) -> GpuInfo;
    /// Sends a message and its data. With a fence number, [`Self::finished`] says when the work is done.
    fn send(&mut self, message: &[u8], data: &[u8], fence: Option<u64>) -> bool;
    /// Sends a message and waits for the answer: its kind; the body goes to `answer`.
    fn ask(&mut self, message: &[u8], answer: &mut [u8]) -> Option<u32>;
    /// Fences done since the last call.
    fn finished(&mut self) -> Vec<u64>;
    /// `n` pages of the window from physical address `at` on.
    fn window_pages(&mut self, at: u64, n: usize) -> Vec<DevicePage>;
}

// Messages (virtio 1.3 §5.7.6).
const RESOURCE_UNREF: u32 = 0x0102;
const ATTACH_BACKING: u32 = 0x0106;
const CREATE_BLOB: u32 = 0x010c;
const CTX_CREATE: u32 = 0x0200;
const CTX_DESTROY: u32 = 0x0201;
const CTX_ATTACH: u32 = 0x0202;
const CTX_DETACH: u32 = 0x0203;
const CREATE_3D: u32 = 0x0204;
const TRANSFER_TO_HOST: u32 = 0x0205;
const TRANSFER_FROM_HOST: u32 = 0x0206;
const SUBMIT: u32 = 0x0207;
const MAP_BLOB: u32 = 0x0208;
const UNMAP_BLOB: u32 = 0x0209;
const FLAG_RING: u32 = 2;

/// Where a blob's memory is: with the host.
const MEM_HOST: u32 = 2;

/// How often somebody who waits for the GPU looks, in nanoseconds.
const LOOK_NS: u64 = 100_000;
/// The largest buffer.
const BO_MAX: u64 = 1 << 30;

/// The device number of the render node.
pub(crate) const RENDER_NODE: u64 = crate::fs::makedev(226, 128);
/// The folder of the PCI device behind it.
const SYSFS: &str = "/sys/dev/char/226:128/device";

/// Things that ended and that the host has yet to be told about.
type Trash = Rc<RefCell<Vec<Gone>>>;
enum Gone {
    Context(u32),
    Bo { res: u32, buf: SharedBuf, window: Option<u64> },
}

/// A buffer object.
pub struct Bo {
    /// The host's number for it.
    res: u32,
    size: u64,
    /// 0: a texture or buffer with a copy here; else a blob, by whose memory it is.
    mem: u32,
    /// Its pages; empty while the host's memory is not shown.
    buf: SharedBuf,
    /// Where it is in the window.
    window: core::cell::Cell<Option<u64>>,
    /// The last work with it.
    fence: core::cell::Cell<u64>,
    trash: Trash,
}
impl core::fmt::Debug for Bo {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(f, "Bo({}, {} bytes)", self.res, self.size)
    }
}
impl Bo {
    /// The pages, for whoever reads them after a [`Fetch`].
    pub(crate) fn pages(&self) -> SharedBuf {
        self.buf.clone()
    }
    /// Whether it is a texture of the host's, not a piece of memory.
    pub(crate) fn is_picture(&self) -> bool {
        self.mem == 0
    }
    /// The host's number for it.
    pub fn number(&self) -> u32 {
        self.res
    }
    pub(crate) fn len(&self) -> u64 {
        self.size
    }
}
impl Drop for Bo {
    fn drop(&mut self) {
        self.trash.borrow_mut().push(Gone::Bo { res: self.res, buf: self.buf.clone(), window: self.window.get() });
    }
}

/// One open device.
pub(super) struct DrmFile {
    minor: u32,
    /// Its context on the host, once it needs one, and the command set that speaks.
    context: Option<u32>,
    capset: u32,
    handles: BTreeMap<u32, Rc<Bo>>,
    trash: Trash,
}
impl DrmFile {
    pub(super) fn minor(&self) -> u32 {
        self.minor
    }
}
impl Drop for DrmFile {
    fn drop(&mut self) {
        self.trash.borrow_mut().extend(self.context.map(Gone::Context));
    }
}
pub(super) type DrmRef = Rc<RefCell<DrmFile>>;

/// The GPU, and what is going on there.
#[derive(Default)]
pub(super) struct Drm {
    gpu: Option<Box<dyn LinGpu>>,
    info: GpuInfo,
    trash: Trash,
    resources: u32,
    contexts: u32,
    fences: u64,
    /// Work the host has not finished.
    pending: BTreeSet<u64>,
    /// Memory the host may still use until then.
    limbo: Vec<(u64, SharedBuf, Option<u64>)>,
    /// Used parts of the window: start and size.
    window: BTreeMap<u64, u64>,
    /// Pictures for the desktop that are on their way back from the host, by connection, and since when.
    fetches: VecDeque<(u64, usize, Fetch, u64)>,
    counts: Counts,
}

/// For the log: work sent, pictures brought back, and how long that took together and at most, in nanoseconds.
#[derive(Default)]
struct Counts {
    work: u32,
    pictures: u32,
    took: u64,
    longest: u64,
}

fn message(kind: u32, context: u32, ring: Option<u8>, body: &[u32]) -> Vec<u8> {
    let head = [kind, if ring.is_some() { FLAG_RING } else { 0 }, 0, 0, context, u32::from(ring.unwrap_or(0))];
    head.iter().chain(body).flat_map(|v| v.to_le_bytes()).collect()
}
fn halves(v: u64) -> [u32; 2] {
    [v as u32, (v >> 32) as u32]
}

impl Drm {
    fn done(&self, fence: u64) -> bool {
        !self.pending.contains(&fence)
    }

    fn send(&mut self, m: &[u8], data: &[u8]) {
        if let Some(g) = &mut self.gpu {
            g.send(m, data, None);
        }
    }
    /// Sends work and returns its fence.
    fn work(&mut self, m: &[u8], data: &[u8]) -> u64 {
        self.fences += 1;
        if self.gpu.as_mut().is_some_and(|g| g.send(m, data, Some(self.fences))) {
            self.pending.insert(self.fences);
        }
        self.fences
    }

    /// Tells the host what is gone. Memory it used is kept until it has heard.
    fn sweep(&mut self) {
        let gone = core::mem::take(&mut *self.trash.borrow_mut());
        for g in gone {
            match g {
                Gone::Context(c) => self.send(&message(CTX_DESTROY, c, None, &[]), &[]),
                Gone::Bo { res, buf, window } => {
                    if window.is_some() {
                        self.send(&message(UNMAP_BLOB, 0, None, &[res, 0]), &[]);
                    }
                    let f = self.work(&message(RESOURCE_UNREF, 0, None, &[res, 0]), &[]);
                    self.limbo.push((f, buf, window));
                }
            }
        }
    }

    /// The host's news. True if some work is done.
    fn collect(&mut self) -> bool {
        let done = self.gpu.as_mut().map_or_else(Vec::new, |g| g.finished());
        if done.is_empty() {
            return false;
        }
        for f in &done {
            self.pending.remove(f);
        }
        let (pending, window) = (&self.pending, &mut self.window);
        self.limbo.retain(|(f, _, at)| {
            let keep = pending.contains(f);
            if let Some(at) = at.filter(|_| !keep) {
                window.remove(&at);
            }
            keep
        });
        true
    }

    /// The list of a buffer's pages for the host: address and length of each stretch.
    fn page_list(buf: &SharedBuf) -> (u32, Vec<u8>) {
        let mut b = buf.borrow_mut();
        let mut runs: Vec<(u64, u32)> = Vec::new();
        for i in 0..b.len() / 4096 {
            b.page_mut(i);
            let at = b.page_addr(i).map_or(0, |a| a.0);
            match runs.last_mut() {
                Some((start, n)) if *start + u64::from(*n) == at && *n < 1 << 30 => *n += 4096,
                _ => runs.push((at, 4096)),
            }
        }
        let list = runs.iter().flat_map(|(a, n)| a.to_le_bytes().into_iter().chain(n.to_le_bytes()).chain([0; 4])).collect();
        (runs.len() as u32, list)
    }

    fn bo(&mut self, size: u64, mem: u32) -> Bo {
        self.resources += 1;
        let buf = Rc::new(RefCell::new(PageBuf::zeroed(if mem == MEM_HOST { 0 } else { size })));
        Bo { res: self.resources, size, mem, buf, window: Default::default(), fence: Default::default(), trash: self.trash.clone() }
    }

    /// The context of an open device; made when it is first needed.
    fn context(&mut self, f: &mut DrmFile) -> u32 {
        if let Some(c) = f.context {
            return c;
        }
        self.contexts += 1;
        let c = self.contexts;
        let mut body = [0u32; 18]; // length of the name, command set, the name
        body[1] = f.capset;
        self.send(&message(CTX_CREATE, c, None, &body), &[]);
        f.context = Some(c);
        c
    }

    /// Gives an open device a handle for `bo`: the one it has, or a new one.
    fn handle(&mut self, f: &mut DrmFile, bo: &Rc<Bo>) -> u32 {
        if let Some((h, _)) = f.handles.iter().find(|(_, b)| Rc::ptr_eq(b, bo)) {
            return *h;
        }
        let c = self.context(f);
        self.send(&message(CTX_ATTACH, c, None, &[bo.res, 0]), &[]);
        let h = (1..).find(|h| !f.handles.contains_key(h)).unwrap_or(1);
        f.handles.insert(h, bo.clone());
        h
    }

    /// Shows a blob of the host's memory in the window, so that `bo.buf` has its pages.
    fn show(&mut self, bo: &Bo) -> Result<(), i64> {
        if bo.mem != MEM_HOST || bo.window.get().is_some() {
            return Ok(());
        }
        let (base, len) = self.info.window.ok_or(ENODEV)?;
        // The first gap that is large enough.
        let mut at = 0;
        for (start, size) in &self.window {
            if start - at >= bo.size {
                break;
            }
            at = start + size;
        }
        if at + bo.size > len {
            return Err(ENOSPC);
        }
        let [lo, hi] = halves(at);
        let g = self.gpu.as_mut().ok_or(ENODEV)?;
        g.ask(&message(MAP_BLOB, 0, None, &[bo.res, 0, lo, hi]), &mut [0; 8]).ok_or(EINVAL)?;
        *bo.buf.borrow_mut() = PageBuf::from_device(g.window_pages(base + at, (bo.size / PAGE) as usize));
        self.window.insert(at, bo.size);
        bo.window.set(Some(at));
        Ok(())
    }
}

impl<F: LinFs> LinSystem<F> {
    /// Gives programs a GPU.
    pub fn attach_gpu(&mut self, gpu: impl LinGpu + 'static) {
        self.drm.info = gpu.info();
        self.drm.gpu = Some(Box::new(gpu));
    }
    /// Whether programs have a GPU.
    pub fn has_gpu(&self) -> bool {
        self.drm.gpu.is_some()
    }

    /// Whether the screen is the GPU's: then programs' pictures are shown without fetching them.
    pub fn show_directly(&mut self, direct: bool) {
        for i in 0..self.wl_conns.len() {
            if let Some(w) = self.socks[self.wl_conns[i]].wayland.as_mut() {
                w.direct = direct;
            }
        }
    }

    /// What the GPU did since the last call, for the log. Empty if nothing.
    pub fn gpu_report(&mut self) -> String {
        let c = core::mem::take(&mut self.drm.counts);
        if c.work == 0 {
            return String::new();
        }
        format!("GPU: {} pieces of work, {} pictures brought back in {} us each (longest {})", c.work, c.pictures, c.took / 1000 / u64::from(c.pictures.max(1)), c.longest / 1000)
    }

    pub(super) fn open_drm(&mut self, minor: u32) -> FKind {
        FKind::Dri(Rc::new(RefCell::new(DrmFile { minor, context: None, capset: 0, handles: BTreeMap::new(), trash: self.drm.trash.clone() })))
    }

    // ---------------------------------------------------------------- waiting

    /// Takes the host's news and wakes who waited for them.
    pub(super) fn gpu_poll(&mut self) {
        if !self.drm.trash.borrow().is_empty() {
            self.drm.sweep();
        }
        if self.drm.pending.is_empty() || !self.drm.collect() {
            return;
        }
        self.show_fetched();
        self.wake_on(Wait::Gpu);
        self.drain();
    }

    /// When to look again, if somebody waits.
    pub(super) fn gpu_due(&self) -> Option<u64> {
        (!self.drm.pending.is_empty() && (!self.drm.fetches.is_empty() || self.waiters.contains_key(&Wait::Gpu))).then_some(self.now_ns + LOOK_NS)
    }

    pub(super) fn fences_done(&self, fences: &[u64]) -> bool {
        fences.iter().all(|f| self.drm.done(*f))
    }

    // ---------------------------------------------------------------- pictures for the desktop

    /// The client of connection `conn` showed GPU buffers: brings their pixels here.
    pub(super) fn fetch_pictures(&mut self, conn: usize) {
        let Some(new) = self.socks[conn].wayland.as_mut().map(WaylandServer::take_fetches).filter(|n| !n.is_empty()) else { return };
        for f in new {
            let (bo, (x, y, w, h), offset, stride) = f.wanted();
            let fence = if bo.mem == 0 {
                let [lo, hi] = halves(offset + u64::from(y) * u64::from(stride) + u64::from(x) * 4);
                self.drm.work(&message(TRANSFER_FROM_HOST, 0, None, &[x, y, 0, w, h, 1, lo, hi, bo.res, 0, stride, 0]), &[])
            } else {
                let _ = self.drm.show(bo);
                bo.fence.get()
            };
            self.drm.fetches.push_back((fence, conn, f, self.now_ns));
        }
        self.show_fetched();
        self.due_at(self.now_ns + LOOK_NS);
    }

    fn show_fetched(&mut self) {
        while self.drm.fetches.front().is_some_and(|(f, ..)| self.drm.done(*f)) {
            let Some((_, conn, f, since)) = self.drm.fetches.pop_front() else { return };
            let (c, took) = (&mut self.drm.counts, self.now_ns.saturating_sub(since));
            (c.pictures, c.took, c.longest) = (c.pictures + 1, c.took + took, c.longest.max(took));
            if let Some(w) = self.socks.get_mut(conn).and_then(|s| s.wayland.as_mut()) {
                w.fetched(f);
                self.wayland_flush(conn);
            }
        }
    }

    // ---------------------------------------------------------------- memory

    /// The pages behind offset `off` of an open device or of a dma-buf, and where in them it starts.
    pub(super) fn gpu_pages(&mut self, f: &FileRef, off: u64) -> Option<Result<(SharedBuf, u64), i64>> {
        let (bo, at) = match &f.borrow().kind {
            FKind::Dri(d) => (d.borrow().handles.values().find(|b| u64::from(b.res) == off >> 32).cloned(), off & 0xffff_ffff),
            FKind::DmaBuf(b) => (Some(b.clone()), off),
            _ => return None,
        };
        Some(bo.ok_or(EINVAL).and_then(|b| {
            self.drm.show(&b)?;
            Ok((b.pages(), at))
        }))
    }

    // ---------------------------------------------------------------- ioctls

    pub(super) fn drm_ioctl(&mut self, p: &mut Process, tid: Pid, file: &DrmRef, a: [u64; 6]) -> Result<Sys, i64> {
        let (req, arg) = (a[1], a[2]);
        if (req >> 8) as u8 != b'd' {
            return err(ENOTTY);
        }
        self.drm.sweep();
        let f = &mut *file.borrow_mut();
        // The structure the program passes, as words.
        let n = ((req >> 16) & 0x3fff) as usize;
        let bytes = p.mem.read_vec(arg, n)?;
        let v: Vec<u32> = bytes.chunks_exact(4).map(|c| u32::from_le_bytes([c[0], c[1], c[2], c[3]])).collect();
        let w = |i: usize| v.get(i).copied().unwrap_or(0);
        let d = |i: usize| u64::from(w(i)) | u64::from(w(i + 1)) << 32;
        let find = |f: &DrmFile, h: u32| f.handles.get(&h).cloned().ok_or(ENOENT);
        match req & 0xff {
            // ---- every DRM device
            0x00 => {
                // VERSION: {major, minor, patch; name, date, description: length and pointer each}. The lengths come back whole.
                for (i, v) in [0u32, 1, 0].iter().enumerate() {
                    p.mem.write_u32(arg + i as u64 * 4, *v)?;
                }
                for (at, text) in [(16, "virtio_gpu"), (32, "0"), (48, "virtio GPU")] {
                    let (room, to) = (p.mem.read_u64(arg + at)?, p.mem.read_u64(arg + at + 8)?);
                    if to != 0 {
                        p.mem.write(to, &text.as_bytes()[..text.len().min(room as usize)])?;
                    }
                    p.mem.write_u64(arg + at, text.len() as u64)?;
                }
            }
            0x01 => p.mem.write_u64(arg, 0)?, // GET_UNIQUE: no name
            0x02 => p.mem.write_u32(arg, 1)?, // GET_MAGIC
            0x07 | 0x0d | 0x11 | 0x1e | 0x1f => {} // SET_VERSION, SET_CLIENT_CAP, AUTH_MAGIC, SET_MASTER, DROP_MASTER
            0x09 => {
                // GEM_CLOSE
                let bo = f.handles.remove(&w(0)).ok_or(EINVAL)?;
                if let Some(c) = f.context {
                    self.drm.send(&message(CTX_DETACH, c, None, &[bo.res, 0]), &[]);
                }
            }
            0x0c => {
                // GET_CAP: buffers can be imported and exported (5), clocks are monotonic (6)
                let value = match d(0) {
                    5 => 3,
                    6 => 1,
                    _ => 0,
                };
                p.mem.write_u64(arg + 8, value)?;
            }
            0x2d => {
                // PRIME_HANDLE_TO_FD {handle, flags, fd}
                let bo = find(f, w(0))?;
                let fd = self.gpu_fd(p, FKind::DmaBuf(bo), w(1) & 0o2000000 != 0)?;
                p.mem.write_u32(arg + 8, fd as u32)?;
            }
            0x2e => {
                // PRIME_FD_TO_HANDLE
                let bo = match &self.fd(p, w(2) as i32)?.borrow().kind {
                    FKind::DmaBuf(b) => b.clone(),
                    _ => return err(EINVAL),
                };
                let h = self.drm.handle(f, &bo);
                p.mem.write_u32(arg, h)?;
            }

            // ---- virtio_gpu
            0x41 => {
                // MAP {offset, handle}: the offset to give to mmap
                let bo = find(f, w(2))?;
                p.mem.write_u64(arg, u64::from(bo.res) << 32)?;
            }
            0x42 => return self.drm_execute(p, f, arg, &v),
            0x43 => {
                // GETPARAM {parameter, pointer to an int}
                let i = &self.drm.info;
                let value = match d(0) {
                    1 | 2 => 1, // 3D, and capability sets answer with their real size
                    3 => u32::from(i.blob),
                    4 => u32::from(i.window.is_some()),
                    5 => 0,
                    6 => u32::from(i.contexts),
                    7 => i.capsets.iter().fold(0, |m, c| m | 1 << c.0),
                    _ => return err(EINVAL),
                };
                p.mem.write_u32(d(2), value)?;
            }
            0x44 => {
                // RESOURCE_CREATE {target, format, bind, width, height, depth, layers, last level, samples, flags; handle,
                // resource, size, stride}
                let size = u64::from(w(12)).max(1).next_multiple_of(PAGE);
                if size > BO_MAX {
                    return err(ENOMEM);
                }
                let bo = Rc::new(self.drm.bo(size, 0));
                let mut body = vec![bo.res];
                body.extend((0..10).map(w));
                body.push(0);
                self.drm.send(&message(CREATE_3D, 0, None, &body), &[]);
                let (n, list) = Drm::page_list(&bo.buf);
                self.drm.send(&message(ATTACH_BACKING, 0, None, &[bo.res, n]), &list);
                let h = self.drm.handle(f, &bo);
                p.mem.write_u32(arg + 40, h)?;
                p.mem.write_u32(arg + 44, bo.res)?;
            }
            0x45 => {
                // RESOURCE_INFO {handle; resource, size, kind of blob}
                let bo = find(f, w(0))?;
                p.mem.write_u32(arg + 4, bo.res)?;
                p.mem.write_u32(arg + 8, bo.size as u32)?;
                if n >= 16 {
                    p.mem.write_u32(arg + 12, bo.mem)?;
                }
            }
            nr @ (0x46 | 0x47) => {
                // TRANSFER_FROM_HOST, TRANSFER_TO_HOST {handle; box; level, offset, stride, layer stride}
                let bo = find(f, w(0))?;
                let c = self.drm.context(f);
                let kind = if nr == 0x46 { TRANSFER_FROM_HOST } else { TRANSFER_TO_HOST };
                let fence = self.drm.work(&message(kind, c, None, &[w(1), w(2), w(3), w(4), w(5), w(6), w(8), 0, bo.res, w(7), w(9), w(10)]), &[]);
                bo.fence.set(fence);
            }
            0x48 => {
                // WAIT {handle, flags}: until the last work with the buffer is done
                let bo = find(f, w(0))?;
                self.drm.collect();
                if !self.drm.done(bo.fence.get()) {
                    if w(1) & 1 != 0 {
                        return err(EBUSY);
                    }
                    self.due_at(self.now_ns + LOOK_NS);
                    return Ok(self.block(tid, Wait::Gpu, 16, a, None, true));
                }
            }
            0x49 => {
                // GET_CAPS {set, version, pointer, size}
                let set = self.drm.info.capsets.iter().find(|c| c.0 == w(0) && c.1 >= w(1)).ok_or(EINVAL)?;
                let n = set.2.len().min(w(4) as usize);
                p.mem.write(d(2), &set.2[..n])?;
            }
            0x4a => return self.drm_create_blob(p, f, arg, &v),
            0x4b => {
                // CONTEXT_INIT {number of parameters; pointer to (parameter, value) pairs}
                if f.context.is_some() {
                    return err(EEXIST);
                }
                for i in 0..u64::from(w(0).min(8)) {
                    let (param, value) = (p.mem.read_u64(d(2) + i * 16)?, p.mem.read_u64(d(2) + i * 16 + 8)?);
                    match param {
                        1 if self.drm.info.capsets.iter().any(|c| u64::from(c.0) == value) => f.capset = value as u32,
                        1 => return err(EINVAL),
                        2..=4 => {} // rings: any number; the name
                        _ => return err(EINVAL),
                    }
                }
                self.drm.context(f);
            }
            _ => return err(EINVAL),
        }
        Ok(Sys::Ret(0))
    }

    /// A new descriptor for something of the GPU's.
    fn gpu_fd(&mut self, p: &mut Process, kind: FKind, cloexec: bool) -> Result<i32, i64> {
        let fd = self.alloc_fd(p, 0)?;
        let file = self.new_fd(kind, 2);
        p.fds.insert(fd, FdEnt { file, cloexec });
        Ok(fd)
    }

    /// EXECBUFFER {flags, size, commands; handles, their number; fence descriptor; ring}.
    fn drm_execute(&mut self, p: &mut Process, f: &mut DrmFile, arg: u64, v: &[u32]) -> Result<Sys, i64> {
        let w = |i: usize| v.get(i).copied().unwrap_or(0);
        let d = |i: usize| u64::from(w(i)) | u64::from(w(i + 1)) << 32;
        let (flags, size, count) = (w(0), w(1) as usize, w(6));
        if flags & !7 != 0 || size > 1 << 20 || count > 1 << 16 {
            return err(EINVAL);
        }
        // A fence to wait for (flag 1) needs nothing: the host does everything in the order it was sent.
        let commands = p.mem.read_vec(d(2), size)?;
        let mut used = Vec::with_capacity(count as usize);
        for i in 0..u64::from(count) {
            let h = p.mem.read_u32(d(4) + i * 4)?;
            used.push(f.handles.get(&h).cloned().ok_or(ENOENT)?);
        }
        let c = self.drm.context(f);
        let ring = (flags & 4 != 0).then_some(w(8) as u8);
        let fence = self.drm.work(&message(SUBMIT, c, ring, &[size as u32, 0]), &commands);
        self.drm.counts.work += 1;
        used.iter().for_each(|b| b.fence.set(fence));
        if flags & 2 != 0 {
            let fd = self.gpu_fd(p, FKind::SyncFile(vec![fence]), true)?;
            p.mem.write_u32(arg + 28, fd as u32)?;
        }
        Ok(Sys::Ret(0))
    }

    /// RESOURCE_CREATE_BLOB {memory, flags; handle, resource; size; pad, size of a command, the command; blob id}.
    fn drm_create_blob(&mut self, p: &mut Process, f: &mut DrmFile, arg: u64, v: &[u32]) -> Result<Sys, i64> {
        let w = |i: usize| v.get(i).copied().unwrap_or(0);
        let d = |i: usize| u64::from(w(i)) | u64::from(w(i + 1)) << 32;
        let (mem, flags, size, command) = (w(0), w(1), ceil(d(4)), w(7) as usize);
        if !self.drm.info.blob || !(1..=3).contains(&mem) || size == 0 || command > 1 << 20 {
            return err(EINVAL);
        }
        if size > BO_MAX {
            return err(ENOMEM);
        }
        let c = self.drm.context(f);
        if command > 0 {
            let commands = p.mem.read_vec(d(8), command)?;
            self.drm.send(&message(SUBMIT, c, None, &[command as u32, 0]), &commands);
        }
        let bo = Rc::new(self.drm.bo(size, mem));
        let (n, list) = if mem == MEM_HOST { (0, Vec::new()) } else { Drm::page_list(&bo.buf) };
        let ([id0, id1], [size0, size1]) = (halves(d(10)), halves(size));
        let fence = self.drm.work(&message(CREATE_BLOB, if mem == 1 { 0 } else { c }, None, &[bo.res, mem, flags, n, id0, id1, size0, size1]), &list);
        bo.fence.set(fence);
        let h = self.drm.handle(f, &bo);
        p.mem.write_u32(arg + 8, h)?;
        p.mem.write_u32(arg + 12, bo.res)?;
        Ok(Sys::Ret(0))
    }

    /// ioctls of dma-bufs and sync files.
    pub(super) fn shared_gpu_ioctl(&mut self, p: &mut Process, f: &FileRef, a: [u64; 6]) -> Result<Sys, i64> {
        let (group, nr, arg) = ((a[1] >> 8) as u8, a[1] & 0xff, a[2]);
        let fences = match &f.borrow().kind {
            FKind::DmaBuf(b) => match (group, nr) {
                (b'b', 0 | 1 | 3) => return Ok(Sys::Ret(0)), // SYNC, SET_NAME, IMPORT_SYNC_FILE
                (b'b', 2) => vec![b.fence.get()], // EXPORT_SYNC_FILE {flags, fd}
                _ => return err(ENOTTY),
            },
            FKind::SyncFile(s) => s.clone(),
            _ => return err(ENOTTY),
        };
        match (group, nr) {
            (b'b', _) => {
                let fd = self.gpu_fd(p, FKind::SyncFile(fences), true)?;
                p.mem.write_u32(arg + 4, fd as u32)?;
            }
            (b'>', 3) => {
                // MERGE {name[32], second descriptor, the new one}
                let mut both = fences;
                let other = p.mem.read_u32(arg + 32)? as i32;
                match &self.fd(p, other)?.borrow().kind {
                    FKind::SyncFile(s) => both.extend(s),
                    _ => return err(EINVAL),
                }
                both.retain(|f| !self.drm.done(*f));
                let fd = self.gpu_fd(p, FKind::SyncFile(both), true)?;
                p.mem.write_u32(arg + 36, fd as u32)?;
            }
            (b'>', 4) => {
                // FILE_INFO {name[32], status, flags, number of fences, pad, pointer to their details}
                let status = u32::from(self.fences_done(&fences));
                let (room, to) = (p.mem.read_u32(arg + 40)?, p.mem.read_u64(arg + 48)?);
                p.mem.write_u32(arg + 32, status)?;
                p.mem.write_u32(arg + 40, 1)?;
                if room > 0 && to != 0 {
                    let mut one = [0u8; 80];
                    one[..10].copy_from_slice(b"virtio_gpu");
                    one[32..42].copy_from_slice(b"virtio_gpu");
                    one[64..68].copy_from_slice(&status.to_le_bytes());
                    one[72..80].copy_from_slice(&self.now_ns.to_le_bytes());
                    p.mem.write(to, &one)?;
                }
            }
            _ => return err(ENOTTY),
        }
        Ok(Sys::Ret(0))
    }

    // ---------------------------------------------------------------- how programs find it

    /// Files of `/sys` that describe the device: libdrm wants to know what is behind a device node.
    pub(super) fn gpu_file(&self, path: &str) -> Option<String> {
        self.drm.gpu.as_ref()?;
        Some(match path.strip_prefix(SYSFS)?.strip_prefix('/')? {
            "vendor" | "subsystem_vendor" => "0x1af4\n".into(),
            "device" => "0x1050\n".into(),
            "subsystem_device" => "0x1100\n".into(),
            "revision" => "0x01\n".into(),
            "class" => "0x030000\n".into(),
            "uevent" => "DRIVER=virtio-pci\nPCI_CLASS=30000\nPCI_ID=1AF4:1050\nPCI_SUBSYS_ID=1AF4:1100\nPCI_SLOT_NAME=0000:00:02.0\n".into(),
            _ => return None,
        })
    }
    pub(super) fn gpu_dir(&self, path: &str) -> Option<&'static [(&'static str, u8)]> {
        self.drm.gpu.as_ref()?;
        Some(match path {
            "/sys/dev" => &[("char", 4)],
            "/sys/dev/char" => &[("226:128", 4)],
            "/sys/dev/char/226:128" => &[("device", 4)],
            SYSFS => &[("vendor", 8), ("device", 8), ("subsystem_vendor", 8), ("subsystem_device", 8), ("revision", 8), ("class", 8), ("uevent", 8), ("drm", 4), ("subsystem", 10)],
            "/sys/dev/char/226:128/device/drm" => &[("renderD128", 4)],
            "/sys/dev/char/226:128/device/drm/renderD128" | "/sys/bus/pci" => &[],
            "/sys/bus" => &[("pci", 4)],
            _ => return None,
        })
    }
    pub(super) fn gpu_link(&self, path: &str) -> Option<&'static str> {
        (self.has_gpu() && path.strip_prefix(SYSFS) == Some("/subsystem")).then_some("/sys/bus/pci")
    }
}
