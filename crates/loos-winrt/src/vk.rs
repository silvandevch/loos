//! Software Vulkan 1.4 (`vulkan-1.dll` imports, loaded through the same dyn-stub path as
//! `opengl32`): instance/device discovery, buffers and images in host memory, SPIR-V shaders
//! executed per-invocation by [`crate::spirv`], command buffers recorded as compact command
//! lists and replayed synchronously at submit, and swapchains presented into a window's client
//! bitmap exactly like OpenGL's `SwapBuffers`. The device reports the newest Vulkan revision
//! at the time of writing (1.4.371) with the 1.3/1.4 core features that are actually
//! implemented here: dynamic rendering, synchronization2 (incl. timeline semaphores),
//! maintenance4/5, shader draw parameters and draw-indirect-count.
//!
//! Everything is one queue executed eagerly, so fences/semaphores signal immediately at
//! submit and waits never block. Guest structs are read/written at their spec offsets
//! (x86-64 Windows layout); mapped memory is a real guest mapping copied back on
//! unmap/flush/submit, so persistently mapped buffers work.

use crate::spirv::{Ctx as SpirvCtx, Module, Scalar};
use crate::{Process, Ret};
use alloc::collections::BTreeMap;
use alloc::rc::Rc;
use alloc::string::String;
use alloc::vec::Vec;
use core::cell::RefCell;
use loos_win32k::Win32k;

/// First syscall number of the Vulkan table (right after OpenGL's reserved block).
pub const VK_BASE: u32 = 0xb00;
/// Second syscall range: `NAMES` entries past the first 0x100.
pub const VK_BASE2: u32 = 0x1800;

/// Whether syscall `nr` is a Vulkan entry point.
pub fn is_vk(nr: u32) -> bool {
    (VK_BASE..VK_BASE + 0x100).contains(&nr) || (VK_BASE2..VK_BASE2 + 0x100).contains(&nr)
}
/// The Vulkan version this device reports: newest revision (1.4.371, Dec 2026).
pub const API_VERSION: u32 = (1 << 22) | (4 << 12) | 371;
/// Device name reported in `VkPhysicalDeviceProperties`.
pub const DEVICE_NAME: &str = "LoOS Software Vulkan (CPU rasterizer)";

const OK: i32 = 0;
const NOT_READY: i32 = 1;
const EVENT_SET: i32 = 3;
const EVENT_RESET: i32 = 4;
const INCOMPLETE: i32 = 5;
const ERR_OOM_DEVICE: i32 = -2;
const ERR_INIT: i32 = -3;
const ERR_MAP: i32 = -5;
const ERR_LAYER: i32 = -6;
const ERR_EXT: i32 = -7;
const ERR_OUT_OF_DATE: i32 = -1000001004;

const B_INST: u64 = 0x5000_0000;
const B_DEV: u64 = 0x5100_0000;
const B_QUEUE: u64 = 0x5100_8000;
const B_SURFACE: u64 = 0x6000_0000;
const B_SWAP: u64 = 0x6100_0000;
const B_BUF: u64 = 0x5200_0000;
const B_MEM: u64 = 0x5300_0000;
const B_IMG: u64 = 0x5400_0000;
const B_VIEW: u64 = 0x5500_0000;
const B_SHADER: u64 = 0x5600_0000;
const B_PIPE: u64 = 0x5700_0000;
const B_LAYOUT: u64 = 0x5800_0000;
const B_RP: u64 = 0x5900_0000;
const B_FB: u64 = 0x5a00_0000;
const B_POOL: u64 = 0x5b00_0000;
const B_CMDBUF: u64 = 0x5c00_0000;
const B_SEM: u64 = 0x5d00_0000;
const B_FENCE: u64 = 0x5e00_0000;
const B_EVENT: u64 = 0x5f00_0000;
const B_DSL: u64 = 0x6200_0000;
const B_DSPOOL: u64 = 0x6300_0000;
const B_DS: u64 = 0x6400_0000;
const B_SAMPLER: u64 = 0x6500_0000;
const B_QUERY: u64 = 0x6600_0000;
const B_CACHE: u64 = 0x6700_0000;
const B_BVIEW: u64 = 0x6800_0000;
const B_YCBCR: u64 = 0x6900_0000;
/// Base device address of buffer `idx` (buffer_device_address scheme: 512MiB stride).
fn buf_addr(idx: usize) -> u64 {
    0x1_0000_0000 + (idx as u64) * 0x2000_0000
}
const B_MSG: u64 = 0x6a00_0000;
const B_AS: u64 = 0x6b00_0000;
const B_VIDEO: u64 = 0x6c00_0000;
const ERR_FEATURE: i32 = -8;

fn enc(base: u64, idx: usize) -> u64 {
    base + (((idx as u64) + 1) << 4)
}
fn dec(h: u64, base: u64) -> Option<usize> {
    if h >= base && (h - base) % 16 == 0 {
        let i = ((h - base) >> 4).checked_sub(1)?;
        usize::try_from(i).ok()
    } else {
        None
    }
}

type MemCell = Rc<RefCell<Vec<u8>>>;

#[derive(Clone)]
enum Cmd {
    BeginPass {
        rp: u64,
        fb: u64,
        area: (i32, i32, u32, u32),
        clears: Vec<[u32; 4]>,
    },
    BeginRendering {
        area: (i32, i32, u32, u32),
        colors: Vec<(u64, u32, u32, [u32; 4], u64, u32)>,
        depth: Option<(u64, u32, u32, f32, u64, u32)>,
        stencil: Option<(u64, u32, u32, u32)>,
    },
    EndPass,
    NextSubpass,
    SetEvent(u64),
    ResetEvent(u64),
    BeginConditionalRendering { buf: u64, off: u64 },
    PushDescriptor { set: u32, writes: u64, count: u32 },
    BindTF { entries: Vec<(u32, u64, u64, u64)> },
    BeginTF,
    EndTF,
    EndConditionalRendering,
    BlitImage {
        src: u64,
        dst: u64,
        regions: Vec<(i32, i32, i32, i32, i32, i32, i32, i32, u32, u32, u32, u32)>,
        filter: u32,
    },
    ResolveImage {
        src: u64,
        dst: u64,
        regions: Vec<(i32, i32, i32, i32, u32, u32, u32, u32, u32, u32)>,
    },
    SetStencilRef {
        face: u32,
        reference: u32,
    },
    SetStencilCmpMask {
        face: u32,
        mask: u32,
    },
    SetStencilWriteMask {
        face: u32,
        mask: u32,
    },
    SetLineWidth(f32),
    BindPipeline(u64),
    BindDesc {
        first: u32,
        sets: Vec<u64>,
    },
    Push {
        off: u32,
        data: Vec<u8>,
    },
    BindVertex {
        first: u32,
        bufs: Vec<(u64, u64)>,
    },
    BindIndex {
        buf: u64,
        off: u64,
        itype: u32,
    },
    Viewport([f32; 6]),
    Scissor(i32, i32, u32, u32),
    Draw {
        count: u32,
        instances: u32,
        first_vertex: u32,
        first_instance: u32,
    },
    DrawIndexed {
        count: u32,
        instances: u32,
        first_index: u32,
        vertex_offset: i32,
        first_instance: u32,
    },
    DrawIndirect {
        buf: u64,
        off: u64,
        count: u32,
        stride: u32,
        indexed: bool,
    },
    BuildAS {
        items: Vec<(u64, u64)>,
    },
    TraceRays {
        raygen: (u64, u64, u64),
        miss: (u64, u64, u64),
        hit: (u64, u64, u64),
        callable: (u64, u64, u64),
        w: u32,
        h: u32,
        d: u32,
    },
    TraceRaysIndirect {
        raygen: (u64, u64, u64),
        miss: (u64, u64, u64),
        hit: (u64, u64, u64),
        callable: (u64, u64, u64),
        buf: u64,
        off: u64,
    },
    DrawMesh {
        x: u32,
        y: u32,
        z: u32,
    },
    DrawMeshIndirect {
        buf: u64,
        off: u64,
        count: u32,
        stride: u32,
    },
    DrawMeshIndirectCount {
        buf: u64,
        off: u64,
        count_buf: u64,
        count_off: u64,
        max_count: u32,
        stride: u32,
    },
    DrawIndirectCount {
        buf: u64,
        off: u64,
        count_buf: u64,
        count_off: u64,
        max_count: u32,
        stride: u32,
        indexed: bool,
    },
    Dispatch(u32, u32, u32),
    DispatchIndirect { buf: u64, off: u64 },
    CopyBuffer {
        src: u64,
        dst: u64,
        regions: Vec<(u64, u64, u64)>,
    },
    CopyBufferImage {
        src: u64,
        dst: u64,
        regions: Vec<(u64, u32, u32, i32, i32, u32, u32, u32, u32, u32)>,
    },
    CopyImageBuffer {
        src: u64,
        dst: u64,
        regions: Vec<(u64, u32, u32, i32, i32, u32, u32, u32, u32, u32)>,
    },
    CopyImage {
        src: u64,
        dst: u64,
        regions: Vec<(i32, i32, u32, u32, i32, i32, u32, u32)>,
    },
    FillBuffer {
        buf: u64,
        off: u64,
        size: u64,
        data: u32,
    },
    ClearImage {
        img: u64,
        color: [u32; 4],
    },
    ExecuteCommands(Vec<u64>),
    WriteTimestamp {
        pool: u64,
        id: u32,
    },
    CopyQueries {
        pool: u64,
        first: u32,
        count: u32,
        buf: u64,
        off: u64,
        stride: u64,
    },
    ResetQueries {
        pool: u64,
        first: u32,
        count: u32,
    },
    BeginQuery { pool: u64, id: u32 },
    EndQuery { pool: u64, id: u32 },
}

#[allow(dead_code)]
#[derive(Clone)]
struct PipeSnap {
    vert: Option<Rc<Module>>,
    frag: Option<Rc<Module>>,
    compute: Option<Rc<Module>>,
    attrs: Vec<(u32, u32, u32, u32)>,
    bindings: Vec<(u32, u32, u32)>,
    topology: u32,
    restart: bool,
    depth_bias: f32,
    depth_slope: f32,
    a2c: bool,
    tf: Vec<(u32, u64, u32, u64, u32)>,
    logic_op: i32,
    vp: Option<[f32; 6]>,
    dyn_vp: bool,
    dyn_scissor: bool,
    depth_test: bool,
    depth_write: bool,
    depth_cmp: u32,
    cull: u32,
    front_face: u32,
    poly: u32,
    discard: bool,
    line_width: f32,
    dyn_line_width: bool,
    blend: bool,
    blend_s: u32,
    blend_d: u32,
    blend_op: u32,
    layout: u64,
    subpass: u32,
    samples: u32,
    stencil_test: bool,
    st_front: (u32, u32, u32, u32),
    st_back: (u32, u32, u32, u32),
    st_cmp_mask_front: u32,
    st_write_mask_front: u32,
    st_ref_front: u32,
    st_cmp_mask_back: u32,
    st_write_mask_back: u32,
    st_ref_back: u32,
    geom: Option<Rc<Module>>,
    tess_ctrl: Option<Rc<Module>>,
    tess_eval: Option<Rc<Module>>,
    patch_vertices: u32,
    binding_divisors: Vec<(u32, u32)>,
    rt: Option<Rc<crate::spirv::RtInfo>>,
    task: Option<Rc<Module>>,
    mesh: Option<Rc<Module>>,
}

impl Default for PipeSnap {
    fn default() -> PipeSnap {
        PipeSnap {
            vert: None,
            frag: None,
            compute: None,
            attrs: Vec::new(),
            bindings: Vec::new(),
            topology: 3,
            restart: false,
            depth_bias: 0.0,
            depth_slope: 0.0,
            a2c: false,
            tf: Vec::new(),
            logic_op: -1,
            vp: None,
            dyn_vp: false,
            dyn_scissor: false,
            depth_test: false,
            depth_write: false,
            depth_cmp: 3,
            cull: 0,
            front_face: 0,
            poly: 0,
            discard: false,
            line_width: 1.0,
            dyn_line_width: false,
            blend: false,
            blend_s: 1,
            blend_d: 0,
            blend_op: 0,
            layout: 0,
            subpass: 0,
            samples: 1,
            stencil_test: false,
            st_front: (0, 0, 0, 7),
            st_back: (0, 0, 0, 7),
            st_cmp_mask_front: 0xff,
            st_write_mask_front: 0xff,
            st_ref_front: 0,
            st_cmp_mask_back: 0xff,
            st_write_mask_back: 0xff,
            st_ref_back: 0,
            geom: None,
            tess_ctrl: None,
            tess_eval: None,
            patch_vertices: 3,
            binding_divisors: Vec::new(),
            rt: None,
            task: None,
            mesh: None,
        }
    }
}

#[derive(Default)]
struct Buffer {
    size: u64,
    own: MemCell,
    bind: Option<(usize, u64)>,
}
#[derive(Default)]
struct Memory {
    size: u64,
    data: MemCell,
    mapped: Option<(u64, u64, u64)>, // guest va, memory offset, length
}
#[derive(Default)]
struct Image {
    w: u32,
    h: u32,
    format: u32,
    mip_levels: u32,
    layers: u32,
    samples: u32,
    own: MemCell,
    /// Stencil plane, one byte per (level, layer, pixel, sample) for depth-stencil formats.
    stencil: Vec<u8>,
    bind: Option<(usize, u64)>,
}

/// Byte size of one mip level of an image (all layers and samples).
fn level_bytes(w: u32, h: u32, fmt: u32, level: u32, layers: u32, samples: u32) -> usize {
    let lw = (w >> level).max(1) as usize;
    let lh = (h >> level).max(1) as usize;
    lw * lh * (layers.max(1) as usize) * (samples.max(1) as usize) * format_bpp(fmt)
}
/// Total bytes of an image across mip levels.
fn image_total_bytes(w: u32, h: u32, fmt: u32, mips: u32, layers: u32, samples: u32) -> usize {
    (0..mips.max(1))
        .map(|l| level_bytes(w, h, fmt, l, layers, samples))
        .sum()
}
/// Byte offset of a mip level inside an image's storage.
fn image_level_offset(w: u32, h: u32, fmt: u32, level: u32, layers: u32, samples: u32) -> usize {
    (0..level)
        .map(|l| level_bytes(w, h, fmt, l, layers, samples))
        .sum()
}
struct Swapchain {
    hwnd: u32,
    format: u32,
    w: u32,
    h: u32,
    images: Vec<usize>,
    next: usize,
}
#[allow(dead_code)]
#[derive(Clone)]
enum Desc {
    Buffer {
        buf: usize,
        off: u64,
        range: u64,
    },
    Image {
        view: usize,
        sampler: u64,
        layout: u32,
    },
    TexelBuffer {
        view: usize,
    },
    Accel {
        accel: usize,
    },
}
#[derive(Default, Clone)]
struct DescSet {
    entries: BTreeMap<(u32, u32), Desc>,
}
#[derive(Clone)]
#[allow(dead_code)]
struct Attach {
    format: u32,
    load: u32,
    store: u32,
    stencil_load: u32,
    stencil_store: u32,
}
#[derive(Clone)]
struct Subpass {
    colors: Vec<u32>,
    depth: Option<u32>,
    resolves: Vec<Option<u32>>,
    inputs: Vec<u32>,
    view_mask: u32,
}
struct RenderPass {
    attachments: Vec<Attach>,
    subpasses: Vec<Subpass>,
}
#[allow(dead_code)]
struct Framebuffer {
    views: Vec<usize>,
    w: u32,
    h: u32,
}
struct CmdBuf {
    pool: usize,
    cmds: Vec<Cmd>,
}
#[derive(Clone)]
struct Semaphore {
    inner: Rc<RefCell<(bool, Option<u64>)>>,
}
#[allow(dead_code)]
struct QueryPool {
    count: u32,
    qtype: u32,
    results: Vec<u64>,
}

/// A built acceleration structure object (flattened world-space geometry).
#[derive(Clone)]
struct AccelObj {
    ty: u32,
    addr: u64,
    tris: Vec<crate::spirv::RTri>,
    aabbs: Vec<crate::spirv::RAabb>,
}

/// All Vulkan objects of one process.
#[derive(Default)]
pub struct VkState {
    instances: Vec<Option<()>>,
    devices: Vec<Option<()>>,
    surfaces: Vec<Option<u32>>,
    swapchains: Vec<Option<Swapchain>>,
    buffers: Vec<Option<Buffer>>,
    memories: Vec<Option<Memory>>,
    images: Vec<Option<Image>>,
    views: Vec<Option<(usize, u32, u32)>>, // image idx, format, base mip level
    buffer_views: Vec<Option<(usize, u64, u64, u32)>>, // buffer idx, offset, range, format
    ycbcr: Vec<Option<()>>,
    messengers: Vec<Option<()>>,
    addr_queried: Vec<bool>,
    accels: Vec<Option<AccelObj>>,
    videos: Vec<Option<()>>,
    shaders: Vec<Option<Rc<Module>>>,
    pipelines: Vec<Option<PipeSnap>>,
    layouts: Vec<Option<()>>,
    renderpasses: Vec<Option<RenderPass>>,
    framebuffers: Vec<Option<Framebuffer>>,
    cmdpools: Vec<Option<()>>,
    cmdbufs: Vec<Option<CmdBuf>>,
    semaphores: Vec<Option<Semaphore>>,
    fences: Vec<Option<Rc<RefCell<(bool, Option<u64>)>>>>,
    events: Vec<Option<bool>>,
    dslayouts: Vec<Option<Vec<(u32, u32, u32)>>>,
    dspools: Vec<Option<()>>,
    dsets: Vec<Option<DescSet>>,
    samplers: Vec<Option<crate::spirv::SamplerParams>>,
    queries: Vec<Option<QueryPool>>,
    caches: Vec<Option<()>>,
    timestamps: u64,
}

fn push_new<T>(v: &mut Vec<Option<T>>, item: T) -> usize {
    if let Some(idx) = v.iter().position(|s| s.is_none()) {
        v[idx] = Some(item);
        idx
    } else {
        v.push(Some(item));
        v.len() - 1
    }
}

impl VkState {
    fn buf_data(&self, i: usize) -> Vec<u8> {
        let b = match self.buffers.get(i).and_then(|x| x.as_ref()) {
            Some(b) => b,
            None => return Vec::new(),
        };
        if let Some((mi, off)) = b.bind {
            if let Some(m) = self.memories.get(mi).and_then(|x| x.as_ref()) {
                let cell = m.data.borrow();
                let lo = off as usize;
                let hi = lo.saturating_add(b.size as usize).min(cell.len());
                if lo <= hi && lo < cell.len() {
                    return cell[lo..hi].to_vec();
                }
                return Vec::new();
            }
            Vec::new()
        } else {
            b.own.borrow().clone()
        }
    }
    fn buf_cell(&mut self, i: usize) -> (MemCell, usize, usize) {
        let bind = self
            .buffers
            .get(i)
            .and_then(|x| x.as_ref())
            .and_then(|b| b.bind);
        let size = self
            .buffers
            .get(i)
            .and_then(|x| x.as_ref())
            .map_or(0, |b| b.size) as usize;
        if let Some((mi, off)) = bind {
            if let Some(m) = self.memories.get(mi).and_then(|x| x.as_ref()) {
                let cell = m.data.clone();
                let lo = off as usize;
                {
                    let mut c = cell.borrow_mut();
                    if c.len() < lo + size {
                        c.resize(lo + size, 0);
                    }
                }
                return (cell, lo, lo + size);
            }
        }
        let cell = self
            .buffers
            .get(i)
            .and_then(|x| x.as_ref())
            .map_or_else(|| Rc::new(RefCell::new(Vec::new())), |b| b.own.clone());
        {
            let mut c = cell.borrow_mut();
            if c.len() < size {
                c.resize(size, 0);
            }
        }
        (cell, 0, size)
    }
    fn img_data(&self, i: usize) -> Vec<u8> {
        let im = match self.images.get(i).and_then(|x| x.as_ref()) {
            Some(x) => x,
            None => return Vec::new(),
        };
        let need = image_total_bytes(im.w, im.h, im.format, im.mip_levels, im.layers, im.samples);
        if let Some((mi, off)) = im.bind {
            if let Some(m) = self.memories.get(mi).and_then(|x| x.as_ref()) {
                let cell = m.data.borrow();
                let lo = off as usize;
                let hi = lo.saturating_add(need).min(cell.len());
                if lo <= hi && lo < cell.len() {
                    return cell[lo..hi].to_vec();
                }
                return Vec::new();
            }
            Vec::new()
        } else {
            let own = im.own.borrow();
            own[..own.len().min(need)].to_vec()
        }
    }
    fn img_cell(&mut self, i: usize) -> (MemCell, usize, usize) {
        let bind = self
            .images
            .get(i)
            .and_then(|x| x.as_ref())
            .and_then(|x| x.bind);
        let need = self.img_bytes_needed(i);
        if let Some((mi, off)) = bind {
            if let Some(m) = self.memories.get(mi).and_then(|x| x.as_ref()) {
                let cell = m.data.clone();
                let lo = off as usize;
                {
                    let mut c = cell.borrow_mut();
                    if c.len() < lo + need {
                        c.resize(lo + need, 0);
                    }
                }
                return (cell, lo, lo + need);
            }
        }
        let cell = self
            .images
            .get(i)
            .and_then(|x| x.as_ref())
            .map_or_else(|| Rc::new(RefCell::new(Vec::new())), |im| im.own.clone());
        {
            let mut c = cell.borrow_mut();
            if c.len() < need {
                c.resize(need, 0);
            }
        }
        (cell, 0, need)
    }
    fn img_bytes_needed(&self, i: usize) -> usize {
        self.images.get(i).and_then(|x| x.as_ref()).map_or(0, |im| {
            image_total_bytes(im.w, im.h, im.format, im.mip_levels, im.layers, im.samples)
        })
    }
    fn img_stencil_count(&self, i: usize) -> usize {
        self.images.get(i).and_then(|x| x.as_ref()).map_or(0, |im| {
            (0..im.mip_levels.max(1))
                .map(|l| {
                    ((im.w >> l).max(1) as usize)
                        * ((im.h >> l).max(1) as usize)
                        * (im.layers.max(1) as usize)
                        * (im.samples.max(1) as usize)
                })
                .sum()
        })
    }
    fn img_stencil_mut(&mut self, i: usize) -> &mut [u8] {
        let need = self.img_stencil_count(i);
        if let Some(im) = self.images.get_mut(i).and_then(|x| x.as_mut()) {
            if im.stencil.len() < need {
                im.stencil.resize(need, 0);
            }
            let n = im.stencil.len();
            &mut im.stencil[..need.min(n)]
        } else {
            &mut []
        }
    }
}

// ---- formats ----

fn format_bpp(fmt: u32) -> usize {
    match fmt {
        9 => 1,
        37 | 43 | 44 | 50 | 98 | 100 | 124 | 125 | 126 | 129 => 4,
        83 | 97 | 101 | 112 => 8,
        103 | 104 => 8,
        106 => 12,
        107 | 109 => 16,
        41 => 4,
        _ => 4,
    }
}

fn sqrtf(x: f32) -> f32 {
    if x <= 0.0 {
        return 0.0;
    }
    let mut g = f32::from_bits((x.to_bits() >> 1) + 0x1f80_0000);
    for _ in 0..5 {
        g = 0.5 * (g + x / g);
    }
    g
}
fn floorf(x: f32) -> f32 {
    if x != x || x.abs() >= 8388608.0 {
        return x;
    }
    let i = x as i64 as f32;
    if x < 0.0 && i != x {
        i - 1.0
    } else {
        i
    }
}
fn ceilf(x: f32) -> f32 {
    if x != x || x.abs() >= 8388608.0 {
        return x;
    }
    let i = x as i64 as f32;
    if x > 0.0 && i != x {
        i + 1.0
    } else {
        i
    }
}
fn srgb_encode(c: f32) -> f32 {
    let c = c.clamp(0.0, 1.0);
    if c <= 0.0031308 {
        12.92 * c
    } else {
        1.055 * crate::spirv::pow_f(c, 1.0 / 2.4) - 0.055
    }
}
fn f32_to_bits16(x: f32) -> u16 {
    if x != x {
        return 0x7e00;
    }
    let sign = if x.is_sign_negative() { 0x8000u32 } else { 0 };
    let a = x.abs();
    if a >= 65504.0 {
        return (sign | 0x7c00) as u16;
    }
    if a < 6.1035e-5 {
        // subnormal half
        let v = (a / 6.1035e-5 * 1024.0 + 0.5) as u32;
        return (sign | v as u32) as u16;
    }
    let bits = a.to_bits();
    let exp = ((bits >> 23) & 0xff) as i32 - 127 + 15;
    let mant = bits & 0x7f_ffff;
    (sign | ((exp as u32) << 10) | (mant >> 13)) as u16
}
fn bits16_to_f32(h: u16) -> f32 {
    let sign = if h & 0x8000 != 0 { -1.0 } else { 1.0 };
    let exp = ((h >> 10) & 0x1f) as i32;
    let mant = f32::from(h & 0x3ff) / 1024.0;
    if exp == 31 {
        return sign * if mant > 0.0 { f32::NAN } else { f32::INFINITY };
    }
    if exp == 0 {
        return sign * mant * 6.1035e-5;
    }
    sign * (1.0 + mant) * crate::spirv::exp_f((exp - 15) as f32 * core::f32::consts::LN_2)
}
fn q8(v: f32) -> u8 {
    (v.clamp(0.0, 1.0) * 255.0 + 0.5) as u8
}
fn write_color(data: &mut [u8], px: usize, fmt: u32, c: [f32; 4]) {
    let put = |data: &mut [u8], off: usize, bytes: &[u8]| {
        if off + bytes.len() <= data.len() {
            data[off..off + bytes.len()].copy_from_slice(bytes);
        }
    };
    match fmt {
        37 | 41 => put(data, px * 4, &[q8(c[0]), q8(c[1]), q8(c[2]), q8(c[3])]),
        43 => put(
            data,
            px * 4,
            &[
                q8(srgb_encode(c[0])),
                q8(srgb_encode(c[1])),
                q8(srgb_encode(c[2])),
                q8(c[3]),
            ],
        ),
        44 => put(data, px * 4, &[q8(c[2]), q8(c[1]), q8(c[0]), q8(c[3])]),
        50 => put(
            data,
            px * 4,
            &[
                q8(srgb_encode(c[2])),
                q8(srgb_encode(c[1])),
                q8(srgb_encode(c[0])),
                q8(c[3]),
            ],
        ),
        9 => put(data, px, &[q8(c[0])]),
        100 | 126 | 129 => put(data, px * 4, &c[0].to_le_bytes()),
        103 => {
            let mut b = Vec::new();
            b.extend_from_slice(&c[0].to_le_bytes());
            b.extend_from_slice(&c[1].to_le_bytes());
            put(data, px * 8, &b);
        }
        106 => {
            let mut b = Vec::new();
            for v in &c[..3] {
                b.extend_from_slice(&v.to_le_bytes());
            }
            put(data, px * 12, &b);
        }
        109 => {
            let mut b = Vec::new();
            for v in &c {
                b.extend_from_slice(&v.to_le_bytes());
            }
            put(data, px * 16, &b);
        }
        97 => {
            let mut b = Vec::new();
            for v in &c {
                b.extend_from_slice(&f32_to_bits16(*v).to_le_bytes());
            }
            put(data, px * 8, &b);
        }
        83 => {
            let mut b = Vec::new();
            b.extend_from_slice(&f32_to_bits16(c[0]).to_le_bytes());
            b.extend_from_slice(&f32_to_bits16(c[1]).to_le_bytes());
            put(data, px * 4, &b);
        }
        98 | 107 => put(data, px * 4, &(c[0] as u32).to_le_bytes()),
        124 => put(
            data,
            px * 2,
            &((c[0].clamp(0.0, 1.0) * 65535.0 + 0.5) as u16).to_le_bytes(),
        ),
        112 => put(data, px * 8, &(c[0] as f64).to_bits().to_le_bytes()),
        _ => put(data, px * 4, &[q8(c[0]), q8(c[1]), q8(c[2]), q8(c[3])]),
    }
}
fn read_color(data: &[u8], px: usize, fmt: u32) -> [f32; 4] {
    let rd = |off: usize, n: usize| -> u64 {
        let mut v = 0u64;
        for k in 0..n {
            v |= u64::from(*data.get(off + k).unwrap_or(&0)) << (8 * k);
        }
        v
    };
    let f = |off: usize| f32::from_bits(rd(off, 4) as u32);
    match fmt {
        37 | 43 | 41 => [
            rd(px * 4, 1) as f32 / 255.0,
            rd(px * 4 + 1, 1) as f32 / 255.0,
            rd(px * 4 + 2, 1) as f32 / 255.0,
            rd(px * 4 + 3, 1) as f32 / 255.0,
        ],
        44 | 50 => [
            rd(px * 4 + 2, 1) as f32 / 255.0,
            rd(px * 4 + 1, 1) as f32 / 255.0,
            rd(px * 4, 1) as f32 / 255.0,
            rd(px * 4 + 3, 1) as f32 / 255.0,
        ],
        9 => [rd(px, 1) as f32 / 255.0, 0.0, 0.0, 1.0],
        100 | 126 | 129 => [f(px * 4), 0.0, 0.0, 1.0],
        103 => [f(px * 8), f(px * 8 + 4), 0.0, 1.0],
        106 => [f(px * 12), f(px * 12 + 4), f(px * 12 + 8), 1.0],
        109 => [f(px * 16), f(px * 16 + 4), f(px * 16 + 8), f(px * 16 + 12)],
        97 => [
            bits16_to_f32(rd(px * 8, 2) as u16),
            bits16_to_f32(rd(px * 8 + 2, 2) as u16),
            bits16_to_f32(rd(px * 8 + 4, 2) as u16),
            bits16_to_f32(rd(px * 8 + 6, 2) as u16),
        ],
        124 => [rd(px * 2, 2) as f32 / 65535.0, 0.0, 0.0, 1.0],
        _ => [
            rd(px * 4, 1) as f32 / 255.0,
            rd(px * 4 + 1, 1) as f32 / 255.0,
            rd(px * 4 + 2, 1) as f32 / 255.0,
            rd(px * 4 + 3, 1) as f32 / 255.0,
        ],
    }
}
fn is_depth(fmt: u32) -> bool {
    matches!(fmt, 124 | 125 | 126 | 129)
}
fn depth_read(data: &[u8], px: usize, fmt: u32) -> f32 {
    if fmt == 124 {
        let v = u64::from(*data.get(px * 2).unwrap_or(&0))
            | u64::from(*data.get(px * 2 + 1).unwrap_or(&0)) << 8;
        v as f32 / 65535.0
    } else {
        let mut b = [0u8; 4];
        for k in 0..4 {
            b[k] = *data.get(px * 4 + k).unwrap_or(&0);
        }
        f32::from_bits(u32::from_le_bytes(b))
    }
}
fn depth_write(data: &mut [u8], px: usize, fmt: u32, z: f32) {
    if fmt == 124 {
        let v = (z.clamp(0.0, 1.0) * 65535.0 + 0.5) as u16;
        if px * 2 + 2 <= data.len() {
            data[px * 2..px * 2 + 2].copy_from_slice(&v.to_le_bytes());
        }
    } else if px * 4 + 4 <= data.len() {
        data[px * 4..px * 4 + 4].copy_from_slice(&z.to_le_bytes());
    }
}
fn blend_factor(code: u32, _s: [f32; 4], d: [f32; 4], chan: usize) -> f32 {
    match code {
        0 => 0.0,
        1 => 1.0,
        2 => _s[chan],
        3 => 1.0 - _s[chan],
        4 => d[chan],
        5 => 1.0 - d[chan],
        6 => _s[3],
        7 => 1.0 - _s[3],
        8 => d[3],
        9 => 1.0 - d[3],
        14 => _s[3].min(1.0 - d[3]),
        _ => 1.0,
    }
}

// ---- guest memory helpers ----

impl Process {
    fn vk_f32x(&self, i: usize) -> f32 {
        f32::from_bits(u32::from_le_bytes(self.xmm[i][0..4].try_into().unwrap()))
    }
    fn g32(&mut self, a: u64, off: u64) -> u32 {
        self.mem.read_u32(a.wrapping_add(off)).unwrap_or(0)
    }
    fn gi32(&mut self, a: u64, off: u64) -> i32 {
        self.g32(a, off) as i32
    }
    fn g64(&mut self, a: u64, off: u64) -> u64 {
        self.mem.read_u64(a.wrapping_add(off)).unwrap_or(0)
    }
    fn gf32(&mut self, a: u64, off: u64) -> f32 {
        f32::from_bits(self.g32(a, off))
    }
    fn w32(&mut self, a: u64, off: u64, v: u32) {
        let _ = self.mem.write_u32(a.wrapping_add(off), v);
    }
    fn w64(&mut self, a: u64, off: u64, v: u64) {
        let _ = self.mem.write_u64(a.wrapping_add(off), v);
    }
    fn wf32(&mut self, a: u64, off: u64, v: f32) {
        self.w32(a, off, v.to_bits());
    }
    fn handles(&mut self, a: u64, n: u32) -> Vec<u64> {
        (0..n as u64)
            .map(|i| self.mem.read_u64(a.wrapping_add(i * 8)).unwrap_or(0))
            .collect()
    }
    fn u32s(&mut self, a: u64, n: u32) -> Vec<u32> {
        (0..n as u64)
            .map(|i| self.mem.read_u32(a.wrapping_add(i * 4)).unwrap_or(0))
            .collect()
    }
    fn vk_names(&mut self, a: u64, n: u32) -> Vec<String> {
        let ptrs = self.handles(a, n);
        ptrs.iter()
            .map(|p| self.mem.read_cstr(*p, 256).unwrap_or_default())
            .collect()
    }
    fn vk_chain(&mut self, mut a: u64) -> Vec<(i32, u64)> {
        let mut out = Vec::new();
        for _ in 0..16 {
            if a == 0 {
                break;
            }
            out.push((self.gi32(a, 0), a));
            a = self.g64(a, 8);
        }
        out
    }
    fn vk_write_exts(
        &mut self,
        count_ptr: u64,
        arr: u64,
        exts: &[(&str, u32)],
        count_in: u32,
    ) -> i32 {
        self.w32(count_ptr, 0, exts.len() as u32);
        if arr != 0 {
            let n = (count_in as usize).min(exts.len());
            for (i, (name, ver)) in exts.iter().take(n).enumerate() {
                let e = arr + (i as u64) * 260;
                let _ = self.mem.write(e, &alloc::vec![0u8; 256]);
                let _ = self.mem.write(e, name.as_bytes());
                self.w32(e, 256, *ver);
            }
        }
        if arr != 0 && (count_in as usize) < exts.len() {
            INCOMPLETE
        } else {
            OK
        }
    }
}

const NAMES: &[&str] = &[
    "vkEnumerateInstanceVersion",
    "vkEnumerateInstanceLayerProperties",
    "vkEnumerateInstanceExtensionProperties",
    "vkCreateInstance",
    "vkDestroyInstance",
    "vkEnumeratePhysicalDevices",
    "vkGetPhysicalDeviceProperties",
    "vkGetPhysicalDeviceProperties2",
    "vkGetPhysicalDeviceFeatures",
    "vkGetPhysicalDeviceFeatures2",
    "vkGetPhysicalDeviceMemoryProperties",
    "vkGetPhysicalDeviceMemoryProperties2",
    "vkGetPhysicalDeviceQueueFamilyProperties",
    "vkGetPhysicalDeviceQueueFamilyProperties2",
    "vkEnumerateDeviceExtensionProperties",
    "vkCreateDevice",
    "vkDestroyDevice",
    "vkGetDeviceQueue",
    "vkGetDeviceQueue2",
    "vkDeviceWaitIdle",
    "vkQueueWaitIdle",
    "vkCreateWin32SurfaceKHR",
    "vkDestroySurfaceKHR",
    "vkGetPhysicalDeviceSurfaceSupportKHR",
    "vkGetPhysicalDeviceSurfaceCapabilitiesKHR",
    "vkGetPhysicalDeviceSurfaceFormatsKHR",
    "vkGetPhysicalDeviceSurfacePresentModesKHR",
    "vkCreateSwapchainKHR",
    "vkDestroySwapchainKHR",
    "vkGetSwapchainImagesKHR",
    "vkAcquireNextImageKHR",
    "vkQueuePresentKHR",
    "vkGetInstanceProcAddr",
    "vkGetDeviceProcAddr",
    "vkCreateBuffer",
    "vkDestroyBuffer",
    "vkGetBufferMemoryRequirements",
    "vkCreateImage",
    "vkDestroyImage",
    "vkGetImageMemoryRequirements",
    "vkCreateImageView",
    "vkDestroyImageView",
    "vkBindBufferMemory",
    "vkBindImageMemory",
    "vkAllocateMemory",
    "vkFreeMemory",
    "vkMapMemory",
    "vkUnmapMemory",
    "vkFlushMappedMemoryRanges",
    "vkInvalidateMappedMemoryRanges",
    "vkCreateSemaphore",
    "vkDestroySemaphore",
    "vkGetSemaphoreCounterValue",
    "vkSignalSemaphore",
    "vkWaitSemaphores",
    "vkCreateFence",
    "vkDestroyFence",
    "vkWaitForFences",
    "vkResetFences",
    "vkGetFenceStatus",
    "vkCreateEvent",
    "vkDestroyEvent",
    "vkSetEvent",
    "vkResetEvent",
    "vkGetEventStatus",
    "vkCreateCommandPool",
    "vkDestroyCommandPool",
    "vkResetCommandPool",
    "vkAllocateCommandBuffers",
    "vkFreeCommandBuffers",
    "vkBeginCommandBuffer",
    "vkEndCommandBuffer",
    "vkResetCommandBuffer",
    "vkCreateRenderPass",
    "vkDestroyRenderPass",
    "vkCreateFramebuffer",
    "vkDestroyFramebuffer",
    "vkCreateShaderModule",
    "vkDestroyShaderModule",
    "vkCreateGraphicsPipelines",
    "vkCreateComputePipelines",
    "vkDestroyPipeline",
    "vkCreatePipelineLayout",
    "vkDestroyPipelineLayout",
    "vkCreatePipelineCache",
    "vkDestroyPipelineCache",
    "vkCreateDescriptorSetLayout",
    "vkDestroyDescriptorSetLayout",
    "vkCreateDescriptorPool",
    "vkDestroyDescriptorPool",
    "vkAllocateDescriptorSets",
    "vkFreeDescriptorSets",
    "vkUpdateDescriptorSets",
    "vkCreateSampler",
    "vkDestroySampler",
    "vkCreateQueryPool",
    "vkDestroyQueryPool",
    "vkGetQueryPoolResults",
    "vkGetPhysicalDeviceFormatProperties",
    "vkGetBufferDeviceAddress",
    "vkGetDeviceMemoryRequirements",
    "vkCreateBufferView",
    "vkDestroyBufferView",
    "vkQueueSubmit",
    "vkQueueSubmit2",
    "vkCmdBeginRenderPass",
    "vkCmdEndRenderPass",
    "vkCmdNextSubpass",
    "vkCmdBeginRendering",
    "vkCmdEndRendering",
    "vkCmdBindPipeline",
    "vkCmdBindDescriptorSets",
    "vkCmdPushConstants",
    "vkCmdBindVertexBuffers",
    "vkCmdBindIndexBuffer",
    "vkCmdSetViewport",
    "vkCmdSetStencilReference",
    "vkCmdSetStencilCompareMask",
    "vkCmdSetStencilWriteMask",
    "vkCmdSetScissor",
    "vkCmdSetLineWidth",
    "vkCmdDraw",
    "vkCmdDrawIndexed",
    "vkCmdDrawIndirect",
    "vkCmdDrawIndexedIndirect",
    "vkCmdDrawIndirectCount",
    "vkCmdDrawIndexedIndirectCount",
    "vkCmdDispatch",
    "vkCmdCopyBuffer",
    "vkCmdCopyBufferToImage",
    "vkCmdCopyImageToBuffer",
    "vkCmdCopyImage",
    "vkCmdFillBuffer",
    "vkCmdClearColorImage",
    "vkCmdClearDepthStencilImage",
    "vkCmdPipelineBarrier",
    "vkCmdPipelineBarrier2",
    "vkCmdExecuteCommands",
    "vkCmdResetQueryPool",
    "vkCmdWriteTimestamp",
    "vkCmdCopyQueryPoolResults",
    "vkCmdBeginQuery",
    "vkCmdEndQuery",
    "vkCmdResetEvent",
    "vkCmdSetEvent",
    "vkCmdWaitEvents",
    "vkEnumeratePhysicalDeviceGroups",
    "vkBindImageMemorySparse",
    "vkBindBufferMemorySparse",
    "vkQueueBindSparse",
    "vkGetImageSparseMemoryRequirements",
    "vkGetPhysicalDeviceExternalImageFormatProperties",
    "vkGetSemaphoreFdKHR",
    "vkImportSemaphoreFdKHR",
    "vkGetFenceFdKHR",
    "vkImportFenceFdKHR",
    "vkGetMemoryFdKHR",
    "vkGetMemoryFdPropertiesKHR",
    "vkImportMemoryFdKHR",
    "vkCreateSamplerYcbcrConversion",
    "vkDestroySamplerYcbcrConversion",
    "vkGetImageMemoryRequirements2",
    "vkGetBufferMemoryRequirements2",
    "vkCreateDebugUtilsMessengerEXT",
    "vkDestroyDebugUtilsMessengerEXT",
    "vkSubmitDebugUtilsMessageEXT",
    "vkCmdBeginDebugUtilsLabelEXT",
    "vkCmdEndDebugUtilsLabelEXT",
    "vkCmdInsertDebugUtilsLabelEXT",
    "vkSetDebugUtilsObjectNameEXT",
    "vkQueueBeginDebugUtilsLabelEXT",
    "vkQueueEndDebugUtilsLabelEXT",
    "vkQueueInsertDebugUtilsLabelEXT",
    "vkGetPhysicalDeviceCooperativeMatrixPropertiesKHR",
    "vkGetPhysicalDeviceCooperativeMatrixPropertiesNV",
    "vkCreateAccelerationStructureKHR",
    "vkDestroyAccelerationStructureKHR",
    "vkGetAccelerationStructureBuildSizesKHR",
    "vkCmdBuildAccelerationStructuresKHR",
    "vkCmdBuildAccelerationStructuresIndirectKHR",
    "vkGetAccelerationStructureDeviceAddressKHR",
    "vkCmdCopyAccelerationStructureKHR",
    "vkCreateRayTracingPipelinesKHR",
    "vkDestroyRayTracingPipelinesKHR",
    "vkGetRayTracingShaderGroupHandlesKHR",
    "vkCmdTraceRaysKHR",
    "vkCmdTraceRaysIndirectKHR",
    "vkCmdDrawMeshTasksEXT",
    "vkCmdDrawMeshTasksIndirectEXT",
    "vkCmdDrawMeshTasksIndirectCountEXT",
    "vkCreateVideoSessionKHR",
    "vkDestroyVideoSessionKHR",
    "vkCreateVideoPipelineKHR",
    "vkDestroyVideoPipelineKHR",
    "vkCmdBeginVideoCodingKHR",
    "vkCmdEndVideoCodingKHR",
    "vkCmdControlVideoCodingKHR",
    "vkGetPhysicalDeviceVideoCapabilitiesKHR",
    "vkGetPhysicalDeviceVideoFormatPropertiesKHR",
    "vkGetPhysicalDeviceVideoCodecOperationPropertiesKHR",
    "vkQueueSubmitKHR",
    "vkGetPhysicalDeviceFormatProperties2",
    "vkCmdBeginConditionalRenderingEXT",
    "vkCmdEndConditionalRenderingEXT",
    "vkCmdBlitImage",
    "vkCmdResolveImage",
    "vkCmdDispatchIndirect",
    "vkCmdPushDescriptorSetKHR",
    "vkCmdBindTransformFeedbackBuffersEXT",
    "vkCmdBeginTransformFeedbackEXT",
    "vkCmdEndTransformFeedbackEXT",
    "vkEnumerateDeviceLayerProperties",
    "vkGetDeviceMemoryCommitment",
    "vkGetPhysicalDeviceSparseImageFormatProperties",
    "vkGetPhysicalDeviceSparseImageFormatProperties2",
    "vkGetImageSparseMemoryRequirements2",
    "vkGetDeviceImageSparseMemoryRequirements",
    "vkGetImageSubresourceLayout",
    "vkGetImageSubresourceLayout2",
    "vkGetDeviceImageSubresourceLayout",
    "vkGetPipelineCacheData",
    "vkMergePipelineCaches",
    "vkResetDescriptorPool",
    "vkGetRenderAreaGranularity",
    "vkGetRenderingAreaGranularity",
    "vkCmdSetDepthBias",
    "vkCmdSetBlendConstants",
    "vkCmdSetDepthBounds",
    "vkCmdUpdateBuffer",
    "vkCmdClearAttachments",
    "vkBindBufferMemory2",
    "vkBindImageMemory2",
    "vkGetDeviceGroupPeerMemoryFeatures",
    "vkCmdSetDeviceMask",
    "vkCmdDispatchBase",
    "vkGetPhysicalDeviceImageFormatProperties",
    "vkGetPhysicalDeviceImageFormatProperties2",
    "vkTrimCommandPool",
    "vkCreateDescriptorUpdateTemplate",
    "vkDestroyDescriptorUpdateTemplate",
    "vkUpdateDescriptorSetWithTemplate",
    "vkGetPhysicalDeviceExternalBufferProperties",
    "vkGetPhysicalDeviceExternalFenceProperties",
    "vkGetPhysicalDeviceExternalSemaphoreProperties",
    "vkGetDescriptorSetLayoutSupport",
    "vkCreateRenderPass2",
    "vkCmdBeginRenderPass2",
    "vkCmdNextSubpass2",
    "vkCmdEndRenderPass2",
    "vkResetQueryPool",
    "vkGetBufferOpaqueCaptureAddress",
    "vkGetDeviceMemoryOpaqueCaptureAddress",
    "vkGetPhysicalDeviceToolProperties",
    "vkCreatePrivateDataSlot",
    "vkDestroyPrivateDataSlot",
    "vkSetPrivateData",
    "vkGetPrivateData",
    "vkCmdSetEvent2",
    "vkCmdResetEvent2",
    "vkCmdWaitEvents2",
    "vkCmdWriteTimestamp2",
    "vkCmdCopyBuffer2",
    "vkCmdCopyImage2",
    "vkCmdCopyBufferToImage2",
    "vkCmdCopyImageToBuffer2",
    "vkCmdBlitImage2",
    "vkCmdResolveImage2",
    "vkCmdSetCullMode",
    "vkCmdSetFrontFace",
    "vkCmdSetPrimitiveTopology",
    "vkCmdSetViewportWithCount",
    "vkCmdSetScissorWithCount",
    "vkCmdBindVertexBuffers2",
    "vkCmdSetDepthTestEnable",
    "vkCmdSetDepthWriteEnable",
    "vkCmdSetDepthCompareOp",
    "vkCmdSetDepthBoundsTestEnable",
    "vkCmdSetStencilTestEnable",
    "vkCmdSetStencilOp",
    "vkCmdSetRasterizerDiscardEnable",
    "vkCmdSetDepthBiasEnable",
    "vkCmdSetPrimitiveRestartEnable",
    "vkGetDeviceBufferMemoryRequirements",
    "vkGetDeviceImageMemoryRequirements",
    "vkCmdSetLineStipple",
    "vkMapMemory2",
    "vkUnmapMemory2",
    "vkCmdBindIndexBuffer2",
    "vkCmdPushDescriptorSet",
    "vkCmdPushDescriptorSetWithTemplate",
    "vkCmdSetRenderingAttachmentLocations",
    "vkCmdSetRenderingInputAttachmentIndices",
    "vkCmdBindDescriptorSets2",
    "vkCmdPushConstants2",
    "vkCmdPushDescriptorSet2",
    "vkCmdPushDescriptorSetWithTemplate2",
    "vkCopyMemoryToImage",
    "vkCopyImageToMemory",
    "vkCopyImageToImage",
    "vkTransitionImageLayout",
];

/// Syscall number of a vulkan-1.dll import (or a `vkGet*ProcAddr` name).
///
/// Promoted entry points also answer to their extension spelling
/// (`vkCmdBeginRenderingKHR`, `vkCmdSetCullModeEXT`, ...), as on any real
/// driver: they are the same command.
pub fn lookup(name: &str) -> Option<u32> {
    let pos = |n: &str| NAMES.iter().position(|x| *x == n);
    pos(name)
        .or_else(|| {
            ["KHR", "EXT"]
                .iter()
                .find_map(|sfx| name.strip_suffix(sfx))
                .and_then(pos)
        })
        .map(|i| {
            if i < 0x100 {
                VK_BASE + i as u32
            } else {
                VK_BASE2 + (i - 0x100) as u32
            }
        })
}

/// `NAMES` entry of syscall `nr` (inverse of `lookup`).
fn name_of(nr: u32) -> &'static str {
    let i = if nr >= VK_BASE2 {
        (nr - VK_BASE2) as usize + 0x100
    } else {
        nr.wrapping_sub(VK_BASE) as usize
    };
    NAMES.get(i).copied().unwrap_or("")
}

const INST_EXTS: &[(&str, u32)] = &[
    ("VK_KHR_surface", 25),
    ("VK_KHR_win32_surface", 6),
    ("VK_KHR_get_physical_device_properties2", 2),
    ("VK_KHR_portability_enumeration", 1),
    ("VK_EXT_debug_utils", 2),
];
const DEV_EXTS: &[(&str, u32)] = &[
    ("VK_KHR_swapchain", 70),
    ("VK_KHR_synchronization2", 1),
    ("VK_KHR_dynamic_rendering", 1),
    ("VK_KHR_maintenance4", 2),
    ("VK_KHR_maintenance5", 1),
    ("VK_KHR_external_memory", 1),
    ("VK_KHR_external_semaphore", 1),
    ("VK_KHR_external_fence", 1),
    ("VK_KHR_sampler_ycbcr_conversion", 14),
    ("VK_EXT_vertex_attribute_divisor", 3),
    ("VK_KHR_cooperative_matrix", 2),
    ("VK_NV_cooperative_matrix", 2),
    ("VK_KHR_acceleration_structure", 13),
    ("VK_KHR_ray_tracing_pipeline", 1),
    ("VK_KHR_ray_query", 1),
    ("VK_KHR_deferred_host_operations", 4),
    ("VK_EXT_mesh_shader", 1),
    ("VK_KHR_video_queue", 1),
    ("VK_KHR_video_decode_queue", 1),
    ("VK_EXT_conditional_rendering", 1),
    ("VK_KHR_push_descriptor", 2),
    ("VK_KHR_multiview", 1),
    ("VK_KHR_depth_stencil_resolve", 1),
    ("VK_EXT_transform_feedback", 1),
];

fn res(r: i32) -> Ret {
    Ret::Value(r as i64 as u64)
}
fn val(v: u64) -> Ret {
    Ret::Value(v)
}

impl Process {
    /// Vulkan calls. `w` is the window system when called through the GUI driver (swapchain
    /// presentation needs it); `None` for console processes (offscreen rendering only).
    pub(crate) fn vk_syscall(
        &mut self,
        nr: u32,
        a: [u64; 4],
        rsp: u64,
        w: Option<&mut Win32k>,
    ) -> Ret {
        let name = name_of(nr);
        self.cur_rsp = rsp;
        let mut w = w;
        match name {
            "vkEnumerateInstanceVersion" => {
                self.w32(a[0], 0, API_VERSION);
                res(OK)
            }
            "vkEnumerateInstanceLayerProperties" => {
                self.w32(a[0], 0, 0);
                res(OK)
            }
            "vkEnumerateInstanceExtensionProperties" => {
                let n = self.g32(a[0], 0);
                res(self.vk_write_exts(a[0], a[1], INST_EXTS, n))
            }
            "vkEnumerateDeviceExtensionProperties" => {
                // (physicalDevice, pPropertyCount, pProperties[, allocator])
                let n = self.g32(a[1], 0);
                res(self.vk_write_exts(a[1], a[2], DEV_EXTS, n))
            }
            "vkCreateInstance" => {
                let info = a[0];
                let ext_ptr = self.g64(info, 56);
                let ext_cnt = self.g32(info, 48);
                let ext_names = self.vk_names(ext_ptr, ext_cnt);
                let layers = self.g32(info, 32);
                if layers > 0 {
                    return res(ERR_LAYER);
                }
                if ext_names
                    .iter()
                    .any(|e| !INST_EXTS.iter().any(|(n, _)| n == e))
                {
                    return res(ERR_EXT);
                }
                let idx = push_new(&mut self.vk.instances, ());
                self.w64(a[2], 0, enc(B_INST, idx));
                res(OK)
            }
            "vkDestroyInstance" => res(OK),
            "vkEnumeratePhysicalDevices" => {
                let inst = dec(a[0], B_INST).unwrap_or(0);
                let n = self.g32(a[1], 0);
                self.w32(a[1], 0, 1);
                if a[2] != 0 && n >= 1 {
                    self.w64(a[2], 0, enc(B_INST + 0x8000, inst));
                }
                res(OK)
            }
            "vkEnumeratePhysicalDeviceGroups" => {
                let inst = dec(a[0], B_INST).unwrap_or(0);
                let n = self.g32(a[1], 0);
                self.w32(a[1], 0, 1);
                if a[2] != 0 && n >= 1 {
                    let g = a[2];
                    self.w32(g, 0, 1000059000);
                    self.w32(g, 16, 1);
                    // pPhysicalDevices points at a scratch slot holding the one device.
                    let slot = self.vk_group_slot();
                    self.w64(slot, 0, enc(B_INST + 0x8000, inst));
                    self.w64(g, 24, slot);
                    self.w32(g, 32, 0);
                }
                res(OK)
            }
            "vkGetPhysicalDeviceProperties" => {
                self.vk_write_properties(a[1], true);
                res(OK)
            }
            "vkGetPhysicalDeviceProperties2" => {
                self.vk_write_properties(a[1] + 16, true);
                res(OK)
            }
            "vkGetPhysicalDeviceFeatures" => {
                self.vk_write_features(a[1], 0);
                res(OK)
            }
            "vkGetPhysicalDeviceFeatures2" => {
                let chain = self.vk_chain(a[1]);
                for (s, base) in chain {
                    match s {
                        1000059000 => self.vk_write_features(base + 16, 0),
                        49 => self.vk_write_flag_list(base + 16, &[12]),
                        51 => self.vk_write_flag_list(base + 16, &[0, 1, 9, 32, 37, 38, 41]),
                        53 => self.vk_write_flag_list(base + 16, &[3, 9, 12, 14]),
                        55 => self.vk_write_flag_list(base + 16, &[15]),
                        1000314007 => self.w32(base, 16, 1),
                        1000044003 => self.w32(base, 16, 1),
                        1000413000 => self.w32(base, 16, 1),
                        1000470000 => self.w32(base, 16, 1),
                        1000063000 => self.w32(base, 16, 1),
                        1000257000 => {
                            self.w32(base, 16, 1);
                        }
                        1000150013 => {
                            self.w32(base, 16, 1);
                        }
                        1000347000 => {
                            for i in 0..5 {
                                self.w32(base, 16 + i * 4, 1);
                            }
                        }
                        1000348013 => {
                            self.w32(base, 16, 1);
                        }
                        1000328000 => {
                            self.w32(base, 16, 1);
                            self.w32(base, 20, 1);
                        }
                        1000506000 => {
                            self.w32(base, 16, 1);
                        }
                        1000190002 => {
                            self.w32(base, 16, 1);
                            self.w32(base, 20, 1);
                        }
                        1000081001 => {
                            self.w32(base, 16, 1);
                        }
                        1000053001 => {
                            for i in 0..5 {
                                self.w32(base, 16 + i * 4, 1);
                            }
                        }
                        1000028000 => {
                            self.w32(base, 16, 1);
                            self.w32(base, 20, 1);
                        }
                        _ => {}
                    }
                }
                res(OK)
            }
            "vkGetPhysicalDeviceMemoryProperties" => {
                self.vk_write_memory_props(a[1]);
                res(OK)
            }
            "vkGetPhysicalDeviceMemoryProperties2" => {
                self.vk_write_memory_props(a[1] + 16);
                res(OK)
            }
            "vkGetPhysicalDeviceQueueFamilyProperties" => {
                let n = self.g32(a[1], 0);
                self.w32(a[1], 0, 1);
                if a[2] != 0 && n >= 1 {
                    self.vk_write_queue_family(a[2]);
                }
                res(OK)
            }
            "vkGetPhysicalDeviceQueueFamilyProperties2" => {
                // VkPhysicalDeviceQueueFamilyProperties2: count at +16, array ptr at +24.
                let props = a[1];
                let n = self.g32(props, 16);
                self.w32(props, 16, 1);
                let arrp = self.g64(props, 24);
                if arrp != 0 && n >= 1 {
                    self.vk_write_queue_family(arrp);
                }
                res(OK)
            }
            "vkGetPhysicalDeviceFormatProperties" => {
                // VkFormatProperties is three u32 flag words (linear, optimal,
                // buffer), not three u64s. 0x1ff covers sampled/storage/texel/
                // vertex/color-attachment/blending features.
                self.w32(a[2], 0, 0x1ff);
                self.w32(a[2], 4, 0x1ff);
                self.w32(a[2], 8, 0x1ff);
                res(OK)
            }
            "vkGetPhysicalDeviceFormatProperties2" => {
                // VkPhysicalDeviceFormatProperties2{pFormatProperties@16}
                let fp = self.g64(a[1], 16);
                self.w32(fp, 0, 0x1ff);
                self.w32(fp, 4, 0x1ff);
                self.w32(fp, 8, 0x1ff);
                res(OK)
            }
            "vkCreateDevice" => {
                let info = a[1];
                let ext_ptr = self.g64(info, 56);
                let ext_cnt = self.g32(info, 48);
                let ext_names = self.vk_names(ext_ptr, ext_cnt);
                if ext_names
                    .iter()
                    .any(|e| !DEV_EXTS.iter().any(|(n, _)| n == e))
                {
                    return res(ERR_EXT);
                }
                let idx = push_new(&mut self.vk.devices, ());
                self.w64(a[3], 0, enc(B_DEV, idx));
                res(OK)
            }
            "vkDestroyDevice" => res(OK),
            "vkGetDeviceQueue" => {
                let dev = dec(a[0], B_DEV).unwrap_or(0);
                let q = a[2] as usize;
                self.w64(a[3], 0, enc(B_QUEUE, dev * 64 + q));
                res(OK)
            }
            "vkGetDeviceQueue2" => {
                let dev = dec(a[0], B_DEV).unwrap_or(0);
                let q = self.g32(a[1], 24) as usize;
                self.w64(a[2], 0, enc(B_QUEUE, dev * 64 + q));
                res(OK)
            }
            "vkDeviceWaitIdle" | "vkQueueWaitIdle" => res(OK),
            "vkGetInstanceProcAddr" => {
                let nm = self.mem.read_cstr(a[1], 256).unwrap_or_default();
                val(lookup(&nm).map_or(0, |n2| self.dyn_stub(n2)))
            }
            "vkGetDeviceProcAddr" => {
                let nm = self.mem.read_cstr(a[2], 256).unwrap_or_default();
                val(lookup(&nm).map_or(0, |n2| self.dyn_stub(n2)))
            }
            "vkCreateWin32SurfaceKHR" => {
                let hwnd = self.g64(a[1], 32) as u32;
                let idx = push_new(&mut self.vk.surfaces, hwnd);
                self.w64(a[3], 0, enc(B_SURFACE, idx));
                res(OK)
            }
            "vkDestroySurfaceKHR" => {
                if let Some(i) = dec(a[1], B_SURFACE) {
                    if let Some(s) = self.vk.surfaces.get_mut(i) {
                        *s = None;
                    }
                }
                res(OK)
            }
            "vkGetPhysicalDeviceSurfaceSupportKHR" => {
                self.w32(a[3], 0, 1);
                res(OK)
            }
            "vkGetPhysicalDeviceSurfaceCapabilitiesKHR" => {
                let si = dec(a[2], B_SURFACE);
                let hwnd = si
                    .and_then(|i| self.vk.surfaces.get(i).and_then(|s| *s))
                    .unwrap_or(0);
                let (mut cw, mut ch) = (1280u32, 720u32);
                if let (Some(win), Some(h)) = (w.as_deref_mut(), Some(hwnd)) {
                    let _ = h;
                    if let Ok(r) = win.get_client_rect(hwnd) {
                        cw = (r.right - r.left).max(1) as u32;
                        ch = (r.bottom - r.top).max(1) as u32;
                    }
                }
                let caps = a[2]; // (physicalDevice a0, surface a1, caps a2)
                self.w32(caps, 0, 2);
                self.w32(caps, 4, 8);
                self.w32(caps, 8, cw);
                self.w32(caps, 12, ch);
                self.w32(caps, 16, 1);
                self.w32(caps, 20, 1);
                self.w32(caps, 24, 8192);
                self.w32(caps, 28, 8192);
                self.w32(caps, 32, 3);
                self.w32(caps, 36, 1);
                self.w32(caps, 40, 1);
                self.w32(caps, 44, 1);
                self.w32(caps, 48, 0x1f);
                res(OK)
            }
            "vkGetPhysicalDeviceSurfaceFormatsKHR" => {
                let fmts: [(u32, u32); 2] = [(50, 0), (43, 0)];
                let n = self.g32(a[2], 0);
                self.w32(a[2], 0, 2);
                if a[3] != 0 {
                    let m = (n as usize).min(2);
                    for (i, (f, cs)) in fmts.iter().take(m).enumerate() {
                        self.w32(a[3], (i as u64) * 8, *f);
                        self.w32(a[3], (i as u64) * 8 + 4, *cs);
                    }
                }
                res(OK)
            }
            "vkGetPhysicalDeviceSurfacePresentModesKHR" => {
                let modes = [2u32, 1, 0];
                let n = self.g32(a[2], 0);
                self.w32(a[2], 0, modes.len() as u32);
                if a[3] != 0 {
                    for (i, m) in modes.iter().take(n as usize).enumerate() {
                        self.w32(a[3], (i as u64) * 4, *m);
                    }
                }
                res(OK)
            }
            "vkCreateSwapchainKHR" => self.vk_create_swapchain(a[1], a[3]),
            "vkDestroySwapchainKHR" => {
                if let Some(i) = dec(a[1], B_SWAP) {
                    if let Some(s) = self.vk.swapchains.get_mut(i) {
                        *s = None;
                    }
                }
                res(OK)
            }
            "vkGetSwapchainImagesKHR" => {
                let si = dec(a[1], B_SWAP);
                let images: Vec<u64> = si
                    .and_then(|i| self.vk.swapchains.get(i).and_then(|s| s.as_ref()))
                    .map_or(Vec::new(), |s| {
                        s.images.iter().map(|im| enc(B_IMG, *im)).collect()
                    });
                let n = self.g32(a[2], 0);
                self.w32(a[2], 0, images.len() as u32);
                if a[3] != 0 {
                    for (i, h) in images.iter().take(n as usize).enumerate() {
                        self.w64(a[3], (i as u64) * 8, *h);
                    }
                }
                res(OK)
            }
            "vkAcquireNextImageKHR" => {
                let si = dec(a[1], B_SWAP).unwrap_or(0);
                let sem = a[3];
                let fence = self.stack_arg(rsp, 5);
                let outp = self.stack_arg(rsp, 6);
                let idx = match self.vk.swapchains.get_mut(si).and_then(|s| s.as_mut()) {
                    Some(s) => {
                        let i = s.next % s.images.len().max(1);
                        s.next += 1;
                        i as u64
                    }
                    None => return res(ERR_OUT_OF_DATE),
                };
                self.w64(outp, 0, idx);
                if sem != 0 {
                    self.vk_signal_sem(sem, 1);
                }
                if fence != 0 {
                    if let Some(fi) = dec(fence, B_FENCE) {
                        if let Some(f) = self.vk.fences.get_mut(fi).and_then(|x| x.as_mut()) {
                            f.borrow_mut().0 = true;
                        }
                    }
                }
                res(OK)
            }
            "vkQueuePresentKHR" => {
                let info = a[1];
                let wait_n = self.g32(info, 16);
                let wait_ptr = self.g64(info, 24);
                let waits = self.handles(wait_ptr, wait_n);
                for s in waits {
                    self.vk_signal_sem(s, 0);
                }
                let sc_n = self.g32(info, 32);
                let sc_ptr = self.g64(info, 40);
                let scs = self.handles(sc_ptr, sc_n);
                let ix_ptr = self.g64(info, 48);
                let idxs = self.u32s(ix_ptr, sc_n);
                let results_p = self.g64(info, 56);
                for (k, (sc, ix)) in scs.iter().zip(idxs.iter()).enumerate() {
                    let r = self.vk_present(*sc, *ix, w.as_deref_mut());
                    if results_p != 0 {
                        self.w32(results_p, (k as u64) * 4, r as u32);
                    }
                }
                res(OK)
            }
            "vkCreateBuffer" => {
                let info = a[1];
                let size = self.g64(info, 24);
                let usage = self.g32(info, 32);
                if size > (1 << 28) {
                    return res(ERR_OOM_DEVICE);
                }
                let _ = usage;
                let idx = push_new(
                    &mut self.vk.buffers,
                    Buffer {
                        size,
                        own: Rc::new(RefCell::new(alloc::vec![0u8; size as usize])),
                        bind: None,
                    },
                );
                self.w64(a[3], 0, enc(B_BUF, idx));
                res(OK)
            }
            "vkDestroyBuffer" => Self::vk_free(&mut self.vk.buffers, a[1], B_BUF),
            "vkGetBufferMemoryRequirements" => {
                let bi = dec(a[1], B_BUF).unwrap_or(0);
                let sz = self
                    .vk
                    .buffers
                    .get(bi)
                    .and_then(|x| x.as_ref())
                    .map_or(0, |b| b.size);
                self.w64(a[2], 0, sz.max(1));
                self.w64(a[2], 8, 256);
                self.w32(a[2], 16, 0b11);
                res(OK)
            }
            "vkGetDeviceMemoryRequirements" => {
                // VkDeviceBufferMemoryRequirements / VkDeviceImageMemoryRequirements: handle at +16.
                let h = self.g64(a[1], 16);
                if let Some(bi) = dec(h, B_BUF) {
                    let sz = self
                        .vk
                        .buffers
                        .get(bi)
                        .and_then(|x| x.as_ref())
                        .map_or(0, |b| b.size);
                    self.w64(a[2], 0, sz.max(1));
                } else if let Some(ii) = dec(h, B_IMG) {
                    let sz = self.vk.img_bytes_needed(ii) as u64;
                    self.w64(a[2], 0, sz.max(1));
                }
                self.w64(a[2], 8, 256);
                self.w32(a[2], 16, 0b11);
                res(OK)
            }
            "vkCreateImage" => {
                let info = a[1];
                let format = self.g32(info, 24);
                let w = self.g32(info, 28);
                let h = self.g32(info, 32);
                let mip_levels = self.g32(info, 40).max(1);
                let layers = self.g32(info, 44).max(1);
                let samples_flag = self.g32(info, 48);
                let samples = if samples_flag == 0 { 1 } else { samples_flag };
                let usage = self.g32(info, 56);
                let bytes = image_total_bytes(w, h, format, mip_levels, layers, samples);
                if bytes > (1 << 29) {
                    return res(ERR_OOM_DEVICE);
                }
                let _ = usage;
                let n_stencil = (0..mip_levels)
                    .map(|l| {
                        ((w >> l).max(1) as usize)
                            * ((h >> l).max(1) as usize)
                            * (layers as usize)
                            * (samples as usize)
                    })
                    .sum();
                let idx = push_new(
                    &mut self.vk.images,
                    Image {
                        w,
                        h,
                        format,
                        mip_levels,
                        layers,
                        samples,
                        own: Rc::new(RefCell::new(alloc::vec![0u8; bytes])),
                        stencil: alloc::vec![0u8; n_stencil],
                        bind: None,
                    },
                );
                self.w64(a[3], 0, enc(B_IMG, idx));
                res(OK)
            }
            "vkDestroyImage" => Self::vk_free(&mut self.vk.images, a[1], B_IMG),
            "vkGetImageMemoryRequirements" => {
                let ii = dec(a[1], B_IMG).unwrap_or(0);
                let sz = self.vk.img_bytes_needed(ii) as u64;
                self.w64(a[2], 0, sz.max(1));
                self.w64(a[2], 8, 256);
                self.w32(a[2], 16, 0b11);
                res(OK)
            }
            "vkCreateImageView" => {
                let info = a[1];
                let image_h = self.g64(info, 24);
                let format = self.g32(info, 36);
                let img_idx = dec(image_h, B_IMG).unwrap_or(0);
                let fmt = if format != 0 {
                    format
                } else {
                    self.vk
                        .images
                        .get(img_idx)
                        .and_then(|x| x.as_ref())
                        .map_or(37, |im| im.format)
                };
                let base_level = self.g32(info, 60);
                let idx = push_new(&mut self.vk.views, (img_idx, fmt, base_level));
                self.w64(a[3], 0, enc(B_VIEW, idx));
                res(OK)
            }
            "vkDestroyImageView" => Self::vk_free(&mut self.vk.views, a[1], B_VIEW),
            "vkBindBufferMemory" => {
                let bi = dec(a[1], B_BUF);
                let mi = dec(a[2], B_MEM);
                let off = a[3];
                if let (Some(bi), Some(mi)) = (bi, mi) {
                    self.vk_bind_buffer(bi, mi, off);
                    return res(OK);
                }
                res(ERR_INIT)
            }
            "vkBindImageMemory" => {
                let ii = dec(a[1], B_IMG);
                let mi = dec(a[2], B_MEM);
                let off = a[3];
                if let (Some(ii), Some(mi)) = (ii, mi) {
                    self.vk_bind_image(ii, mi, off);
                    return res(OK);
                }
                res(ERR_INIT)
            }
            "vkAllocateMemory" => {
                let info = a[1];
                let size = self.g64(info, 16);
                let ty = self.g32(info, 24);
                if size > (1 << 29) {
                    return res(ERR_OOM_DEVICE);
                }
                let _ = ty;
                // Real cross-process import: VkImportMemoryFdInfoKHR (sType
                // 1000074000) in the pNext chain shares an exported backing cell.
                let mut imported: Option<MemCell> = None;
                let pnext = self.g64(info, 8);
                let chain = self.vk_chain(pnext);
                for (sty, base) in chain {
                    if sty == 1000074000 {
                        let fd = self.gi32(base, 24);
                        let win = w.as_deref_mut();
                        imported = win.and_then(|win| win.ext_mem_get(fd as u64));
                        if imported.is_none() {
                            return res(ERR_INIT);
                        }
                    }
                }
                let data = imported.unwrap_or_else(|| Rc::new(RefCell::new(alloc::vec![0u8; size as usize])));
                let alloc_size = data.borrow().len() as u64;
                let idx = push_new(
                    &mut self.vk.memories,
                    Memory {
                        size: alloc_size,
                        data,
                        mapped: None,
                    },
                );
                self.w64(a[3], 0, enc(B_MEM, idx));
                res(OK)
            }
            "vkFreeMemory" => {
                if let Some(i) = dec(a[1], B_MEM) {
                    if let Some(s) = self.vk.memories.get_mut(i) {
                        *s = None;
                    }
                }
                res(OK)
            }
            "vkMapMemory" => {
                // (device, memory, offset, size, flags, ppData): ppData is arg 6.
                let outp = self.stack_arg(rsp, 6);
                self.vk_map_memory(a[1], a[2], a[3], outp)
            }
            "vkUnmapMemory" => {
                self.vk_sync_memory(dec(a[1], B_MEM).unwrap_or(usize::MAX), true);
                res(OK)
            }
            "vkFlushMappedMemoryRanges" | "vkInvalidateMappedMemoryRanges" => {
                let count = a[1] as u32;
                let arr = a[2];
                let flush = name.starts_with("vkFlush");
                for i in 0..count as u64 {
                    let r = arr + i * 48;
                    let mi = dec(self.g64(r, 16), B_MEM).unwrap_or(usize::MAX);
                    let roff = self.g64(r, 24);
                    let rsize = self.g64(r, 32);
                    self.vk_sync_memory_range(mi, roff, rsize, flush);
                }
                res(OK)
            }
            "vkCreateSemaphore" => {
                let mut timeline = None;
                let mut initial = 0u64;
                let pnext = self.g64(a[1], 8);
                let chain = self.vk_chain(pnext);
                for (s, base) in chain {
                    if s == 1000207002 {
                        if self.g32(base, 16) == 1 {
                            timeline = Some(0);
                        }
                        initial = self.g64(base, 24);
                    }
                }
                if let Some(t) = timeline.as_mut() {
                    *t = initial;
                }
                let idx = push_new(
                    &mut self.vk.semaphores,
                    Semaphore {
                        inner: Rc::new(RefCell::new((false, timeline))),
                    },
                );
                self.w64(a[3], 0, enc(B_SEM, idx));
                res(OK)
            }
            "vkDestroySemaphore" => Self::vk_free(&mut self.vk.semaphores, a[1], B_SEM),
            "vkGetSemaphoreCounterValue" => {
                let v = dec(a[1], B_SEM)
                    .and_then(|i| self.vk.semaphores.get(i).and_then(|s| s.as_ref()))
                    .and_then(|s| s.inner.borrow().1)
                    .unwrap_or(0);
                self.w64(a[2], 0, v);
                res(OK)
            }
            "vkSignalSemaphore" => {
                let info = a[1];
                let sem = self.g64(info, 16);
                let value = self.g64(info, 24);
                if let Some(i) = dec(sem, B_SEM) {
                    if let Some(s) = self.vk.semaphores.get_mut(i).and_then(|x| x.as_mut()) {
                        let mut inner = s.inner.borrow_mut();
                        if let Some(t) = inner.1.as_mut() {
                            *t = value;
                        } else {
                            inner.0 = true;
                        }
                    }
                }
                res(OK)
            }
            "vkWaitSemaphores" => res(OK),
            "vkCreateFence" => {
                let signaled = self.g32(a[1], 16) & 1 != 0;
                let idx = push_new(&mut self.vk.fences, Rc::new(RefCell::new((signaled, None))));
                self.w64(a[3], 0, enc(B_FENCE, idx));
                res(OK)
            }
            "vkDestroyFence" => Self::vk_free(&mut self.vk.fences, a[1], B_FENCE),
            "vkWaitForFences" => {
                let all = a[3] != 0;
                let n = a[1] as u32;
                let hs = self.handles(a[2], n);
                let timeout = self.stack_arg(rsp, 5);
                let mut any_un = false;
                for h in &hs {
                    let sig = dec(*h, B_FENCE)
                        .and_then(|i| {
                            self.vk
                                .fences
                                .get(i)
                                .and_then(|f| f.as_ref().map(|c| c.borrow().0))
                        })
                        .unwrap_or(true);
                    if !sig {
                        any_un = true;
                    }
                }
                if any_un && (timeout == 0) {
                    return res(NOT_READY);
                }
                if any_un {
                    for h in &hs {
                        if let Some(i) = dec(*h, B_FENCE) {
                            if let Some(f) = self.vk.fences.get_mut(i).and_then(|x| x.as_mut()) {
                                f.borrow_mut().0 = true;
                            }
                        }
                    }
                }
                let _ = all;
                res(OK)
            }
            "vkResetFences" => {
                for h in self.handles(a[2], a[1] as u32) {
                    if let Some(i) = dec(h, B_FENCE) {
                        if let Some(f) = self.vk.fences.get_mut(i).and_then(|x| x.as_mut()) {
                            f.borrow_mut().0 = false;
                        }
                    }
                }
                res(OK)
            }
            "vkGetFenceStatus" => {
                let sig = dec(a[1], B_FENCE)
                    .and_then(|i| {
                        self.vk
                            .fences
                            .get(i)
                            .and_then(|f| f.as_ref().map(|c| c.borrow().0))
                    })
                    .unwrap_or(true);
                res(if sig { OK } else { NOT_READY })
            }
            "vkCreateEvent" => {
                let idx = push_new(&mut self.vk.events, false);
                self.w64(a[3], 0, enc(B_EVENT, idx));
                res(OK)
            }
            "vkDestroyEvent" => Self::vk_free(&mut self.vk.events, a[1], B_EVENT),
            "vkSetEvent" => {
                self.vk_set_event(a[1], true);
                res(OK)
            }
            "vkResetEvent" => {
                self.vk_set_event(a[1], false);
                res(OK)
            }
            "vkCmdResetEvent" => {
                self.vk_push_cmd(a[0], Cmd::ResetEvent(a[1]));
                res(OK)
            }
            "vkGetEventStatus" => {
                let sig = dec(a[1], B_EVENT)
                    .and_then(|i| self.vk.events.get(i).and_then(|e| *e))
                    .unwrap_or(true);
                res(if sig { EVENT_SET } else { EVENT_RESET })
            }
            "vkCmdSetEvent" => {
                self.vk_push_cmd(a[0], Cmd::SetEvent(a[1]));
                res(OK)
            }
            "vkCmdWaitEvents" => res(OK),
            "vkCreateCommandPool" => {
                let idx = push_new(&mut self.vk.cmdpools, ());
                self.w64(a[3], 0, enc(B_POOL, idx));
                res(OK)
            }
            "vkDestroyCommandPool" => {
                let pi = dec(a[1], B_POOL).unwrap_or(usize::MAX);
                for cb in self.vk.cmdbufs.iter_mut() {
                    if let Some(c) = cb.as_mut() {
                        if c.pool == pi {
                            *cb = None;
                        }
                    }
                }
                res(OK)
            }
            "vkResetCommandPool" => {
                let pi = dec(a[1], B_POOL).unwrap_or(usize::MAX);
                for cb in self.vk.cmdbufs.iter_mut() {
                    if let Some(c) = cb.as_mut() {
                        if c.pool == pi {
                            c.cmds.clear();
                        }
                    }
                }
                res(OK)
            }
            "vkAllocateCommandBuffers" => {
                let info = a[1];
                let pool = dec(self.g64(info, 16), B_POOL).unwrap_or(0);
                let count = self.g32(info, 28);
                for i in 0..count as u64 {
                    let idx = push_new(
                        &mut self.vk.cmdbufs,
                        CmdBuf {
                            pool,
                            cmds: Vec::new(),
                        },
                    );
                    self.w64(a[2], i * 8, enc(B_CMDBUF, idx));
                }
                res(OK)
            }
            "vkFreeCommandBuffers" => {
                for h in self.handles(a[3], a[2] as u32) {
                    if let Some(i) = dec(h, B_CMDBUF) {
                        if let Some(s) = self.vk.cmdbufs.get_mut(i) {
                            *s = None;
                        }
                    }
                }
                res(OK)
            }
            "vkBeginCommandBuffer" => {
                if let Some(i) = dec(a[0], B_CMDBUF) {
                    if let Some(c) = self.vk.cmdbufs.get_mut(i).and_then(|x| x.as_mut()) {
                        c.cmds.clear();
                    }
                }
                res(OK)
            }
            "vkEndCommandBuffer" => res(OK),
            "vkResetCommandBuffer" => {
                if let Some(i) = dec(a[0], B_CMDBUF) {
                    if let Some(c) = self.vk.cmdbufs.get_mut(i).and_then(|x| x.as_mut()) {
                        c.cmds.clear();
                    }
                }
                res(OK)
            }
            "vkCreateRenderPass" => self.vk_create_renderpass(a[1], a[3]),
            "vkDestroyRenderPass" => Self::vk_free(&mut self.vk.renderpasses, a[1], B_RP),
            "vkCreateFramebuffer" => {
                let info = a[1];
                let n = self.g32(info, 32);
                let view_ptr = self.g64(info, 40);
                let view_hs = self.handles(view_ptr, n);
                let views: Vec<usize> = view_hs
                    .iter()
                    .map(|h| dec(*h, B_VIEW).unwrap_or(0))
                    .collect();
                let fbw = self.g32(info, 48);
                let fbh = self.g32(info, 52);
                let idx = push_new(
                    &mut self.vk.framebuffers,
                    Framebuffer {
                        views,
                        w: fbw,
                        h: fbh,
                    },
                );
                self.w64(a[3], 0, enc(B_FB, idx));
                res(OK)
            }
            "vkDestroyFramebuffer" => Self::vk_free(&mut self.vk.framebuffers, a[1], B_FB),
            "vkCreateShaderModule" => {
                let info = a[1];
                let size = self.g32(info, 24) as usize;
                let pcode = self.g64(info, 32);
                let bytes = self.mem.read_vec(pcode, size).unwrap_or_default();
                let mut words = Vec::with_capacity(size / 4);
                for c in bytes.chunks_exact(4) {
                    words.push(u32::from_le_bytes([c[0], c[1], c[2], c[3]]));
                }
                match Module::parse(&words) {
                    Ok(m) => {
                        let idx = push_new(&mut self.vk.shaders, Rc::new(m));
                        self.w64(a[3], 0, enc(B_SHADER, idx));
                        res(OK)
                    }
                    Err(()) => res(ERR_INIT),
                }
            }
            "vkDestroyShaderModule" => Self::vk_free(&mut self.vk.shaders, a[1], B_SHADER),
            "vkCreateGraphicsPipelines" => {
                let count = a[2] as u32;
                let infos = a[3];
                let outp = self.stack_arg(rsp, 6);
                for i in 0..count as u64 {
                    let snap = self.vk_parse_graphics_pipeline(infos + i * 144);
                    let idx = push_new(&mut self.vk.pipelines, snap);
                    self.w64(outp, i * 8, enc(B_PIPE, idx));
                }
                res(OK)
            }
            "vkCreateComputePipelines" => {
                let count = a[2] as u32;
                let infos = a[3];
                let outp = self.stack_arg(rsp, 6);
                for i in 0..count as u64 {
                    let base = infos + i * 96;
                    let stage_addr = base + 24;
                    let module = self.g64(stage_addr, 24);
                    let mut snap = PipeSnap::default();
                    snap.compute = dec(module, B_SHADER)
                        .and_then(|si| self.vk.shaders.get(si).and_then(|s| s.clone()));
                    snap.layout = self.g64(base, 72);
                    let idx = push_new(&mut self.vk.pipelines, snap);
                    self.w64(outp, i * 8, enc(B_PIPE, idx));
                }
                res(OK)
            }
            "vkDestroyPipeline" => Self::vk_free(&mut self.vk.pipelines, a[1], B_PIPE),
            "vkCreatePipelineLayout" => {
                let idx = push_new(&mut self.vk.layouts, ());
                self.w64(a[3], 0, enc(B_LAYOUT, idx));
                res(OK)
            }
            "vkDestroyPipelineLayout" => Self::vk_free(&mut self.vk.layouts, a[1], B_LAYOUT),
            "vkCreatePipelineCache" => {
                let idx = push_new(&mut self.vk.caches, ());
                self.w64(a[3], 0, enc(B_CACHE, idx));
                res(OK)
            }
            "vkDestroyPipelineCache" => Self::vk_free(&mut self.vk.caches, a[1], B_CACHE),
            "vkCreateDescriptorSetLayout" => {
                let info = a[1];
                let n = self.g32(info, 20);
                let arr = self.g64(info, 24);
                let mut binds = Vec::new();
                for i in 0..n as u64 {
                    let b = arr + i * 24;
                    binds.push((self.g32(b, 0), self.g32(b, 4), self.g32(b, 8)));
                }
                let idx = push_new(&mut self.vk.dslayouts, binds);
                self.w64(a[3], 0, enc(B_DSL, idx));
                res(OK)
            }
            "vkDestroyDescriptorSetLayout" => Self::vk_free(&mut self.vk.dslayouts, a[1], B_DSL),
            "vkCreateDescriptorPool" => {
                let idx = push_new(&mut self.vk.dspools, ());
                self.w64(a[3], 0, enc(B_DSPOOL, idx));
                res(OK)
            }
            "vkDestroyDescriptorPool" => Self::vk_free(&mut self.vk.dspools, a[1], B_DSPOOL),
            "vkAllocateDescriptorSets" => {
                let info = a[1];
                let n = self.g32(info, 24);
                let layout_ptr = self.g64(info, 32);
                let layouts = self.handles(layout_ptr, n);
                let _ = layouts;
                for i in 0..n as u64 {
                    let idx = push_new(&mut self.vk.dsets, DescSet::default());
                    self.w64(a[2], i * 8, enc(B_DS, idx));
                }
                res(OK)
            }
            "vkFreeDescriptorSets" => {
                for h in self.handles(a[3], a[2] as u32) {
                    if let Some(i) = dec(h, B_DS) {
                        if let Some(s) = self.vk.dsets.get_mut(i) {
                            *s = None;
                        }
                    }
                }
                res(OK)
            }
            "vkUpdateDescriptorSets" => {
                let wn = a[1] as u32;
                let writes = a[2];
                self.vk_apply_writes(writes, wn, None);
            let cn = a[3] as u32;
                let copies = self.stack_arg(rsp, 5);
                for i in 0..cn as u64 {
                    let cd = copies + i * 56;
                    let src_set = dec(self.g64(cd, 16), B_DS).unwrap_or(usize::MAX);
                    let dst_set = dec(self.g64(cd, 32), B_DS).unwrap_or(usize::MAX);
                    let sb = self.g32(cd, 24);
                    let db = self.g32(cd, 40);
                    let se = self.g32(cd, 28);
                    let de = self.g32(cd, 44);
                    let cnt = self.g32(cd, 48);
                    for e in 0..cnt {
                        let d = if src_set != usize::MAX {
                            self.vk
                                .dsets
                                .get(src_set)
                                .and_then(|s| s.as_ref())
                                .and_then(|s| s.entries.get(&(sb, se + e)).cloned())
                        } else {
                            None
                        };
                        if let (Some(d), true) = (d, dst_set != usize::MAX) {
                            if let Some(s) = self.vk.dsets.get_mut(dst_set).and_then(|x| x.as_mut())
                            {
                                s.entries.insert((db, de + e), d);
                            }
                        }
                    }
                }
                res(OK)
            }
            "vkCreateSampler" => {
                let info = a[1];
                let border_enum = self.g32(info, 72);
                let border = match border_enum {
                    2 | 3 => [0.0, 0.0, 0.0, 1.0],
                    4 | 5 => [1.0, 1.0, 1.0, 1.0],
                    _ => [0.0, 0.0, 0.0, 0.0],
                };
                let params = crate::spirv::SamplerParams {
                    mag: self.g32(info, 20),
                    min: self.g32(info, 24),
                    mip_mode: self.g32(info, 28),
                    addr: [self.g32(info, 32), self.g32(info, 36), self.g32(info, 40)],
                    lod_bias: self.gf32(info, 44),
                    min_lod: self.gf32(info, 64),
                    max_lod: self.gf32(info, 68),
                    border,
                    unnormalized: self.g32(info, 76) != 0,
                    compare_enable: self.g32(info, 56) != 0,
                    compare_op: self.g32(info, 60),
                };
                let idx = push_new(&mut self.vk.samplers, params);
                self.w64(a[3], 0, enc(B_SAMPLER, idx));
                res(OK)
            }
            "vkCreateBufferView" => {
                let info = a[1];
                let buf_h = self.g64(info, 24);
                let format = self.g32(info, 32);
                let off = self.g64(info, 40);
                let range = self.g64(info, 48);
                let idx = push_new(
                    &mut self.vk.buffer_views,
                    (dec(buf_h, B_BUF).unwrap_or(0), off, range, format),
                );
                self.w64(a[3], 0, enc(B_BVIEW, idx));
                res(OK)
            }
            "vkDestroyBufferView" => Self::vk_free(&mut self.vk.buffer_views, a[1], B_BVIEW),
            "vkDestroySampler" => Self::vk_free(&mut self.vk.samplers, a[1], B_SAMPLER),
            "vkCreateQueryPool" => {
                let count = self.g32(a[1], 24);
                let qtype = self.g32(a[1], 20);
                let idx = push_new(
                    &mut self.vk.queries,
                    QueryPool {
                        count,
                        qtype,
                        results: alloc::vec![0; count as usize],
                    },
                );
                self.w64(a[3], 0, enc(B_QUERY, idx));
                res(OK)
            }
            "vkDestroyQueryPool" => Self::vk_free(&mut self.vk.queries, a[1], B_QUERY),
            "vkGetQueryPoolResults" => {
                let pi = dec(a[1], B_QUERY).unwrap_or(0);
                let first = a[2] as u32;
                let count = a[3] as u32;
                // dataSize=arg5, pData=arg6, stride=arg7, flags=arg8.
                let outp = self.stack_arg(rsp, 6);
                let stride = self.stack_arg(rsp, 7);
                for i in 0..count as u64 {
                    let v = self
                        .vk
                        .queries
                        .get(pi)
                        .and_then(|q| q.as_ref())
                        .and_then(|q| q.results.get((first as u64 + i) as usize))
                        .copied()
                        .unwrap_or(0);
                    self.mem
                        .write(outp + i * stride.max(8), &v.to_le_bytes())
                        .ok();
                }
                res(OK)
            }
            "vkGetBufferDeviceAddress" => {
                let bh = self.g64(a[1], 16);
                let bi = dec(bh, B_BUF).unwrap_or(0);
                if bi >= self.vk.addr_queried.len() {
                    self.vk.addr_queried.resize(bi + 1, false);
                }
                self.vk.addr_queried[bi] = true;
                val(buf_addr(bi))
            }
            "vkGetPhysicalDeviceCooperativeMatrixPropertiesKHR"
            | "vkGetPhysicalDeviceCooperativeMatrixPropertiesNV" => {
                // (physicalDevice, pPropertyCount, pProperties): one 16x16 float32 entry
                // (rows, cols, componentType=float32(1), scope=device(1), result=float32(1)).
                let n = self.g32(a[1], 0);
                self.w32(a[1], 0, 1);
                if a[2] != 0 && n >= 1 {
                    let e = a[2];
                    let _ = self.mem.write(e, &alloc::vec![0u8; 40]);
                    self.w32(e, 0, 1000504000);
                    self.w32(e, 16, 16);
                    self.w32(e, 20, 16);
                    self.w32(e, 24, 1);
                    self.w32(e, 28, 1);
                    self.w32(e, 32, 1);
                }
                res(OK)
            }
            "vkCreateAccelerationStructureKHR" => {
                let info = a[1];
                let buf_h = self.g64(info, 24);
                let offset = self.g64(info, 32);
                let ty = self.g32(info, 48);
                let bi = dec(buf_h, B_BUF).unwrap_or(0);
                let addr = buf_addr(bi) + offset;
                let idx = push_new(
                    &mut self.vk.accels,
                    AccelObj {
                        ty,
                        addr,
                        tris: Vec::new(),
                        aabbs: Vec::new(),
                    },
                );
                self.w64(info, 56, addr);
                self.w64(a[3], 0, enc(B_AS, idx));
                res(OK)
            }
            "vkDestroyAccelerationStructureKHR" => Self::vk_free(&mut self.vk.accels, a[1], B_AS),
            "vkGetAccelerationStructureBuildSizesKHR" => {
                // (device, type, pInfo, pMaxPrimitiveCounts, pSize): our AS storage is
                // host vectors, so sizes are generous upper-bound estimates.
                let info = a[2];
                let geom_count = self.g32(info, 48).max(1) as u64;
                let mut prims: u64 = 0;
                for gi in 0..geom_count {
                    prims += u64::from(self.g32(a[3] + gi * 4, 0));
                }
                if prims == 0 {
                    prims = 1024;
                }
                let size = 4096 + prims * 256;
                let scratch = 65536 + prims * 65536;
                let outp = self.stack_arg(rsp, 5);
                self.w64(outp, 16, size);
                self.w64(outp, 24, scratch);
                self.w64(outp, 32, scratch);
                res(OK)
            }
            "vkCmdBuildAccelerationStructuresKHR" => {
                let count = a[1] as u32;
                let infos = a[2];
                let ranges_arr = a[3];
                let mut items = Vec::new();
                for i in 0..count as u64 {
                    let rp = if ranges_arr != 0 {
                        self.mem.read_u64(ranges_arr + i * 8).unwrap_or(0)
                    } else {
                        0
                    };
                    items.push((infos + i * 80, rp));
                }
                self.vk_push_cmd(a[0], Cmd::BuildAS { items });
                res(OK)
            }
            "vkCmdBuildAccelerationStructuresIndirectKHR" => res(OK),
            "vkGetAccelerationStructureDeviceAddressKHR" => {
                let h = self.g64(a[1], 16);
                let addr = dec(h, B_AS)
                    .and_then(|i| self.vk.accels.get(i).and_then(|o| o.clone()))
                    .map_or(0, |o| o.addr);
                val(addr)
            }
            "vkCmdCopyAccelerationStructureKHR" => {
                let dst = dec(a[1], B_AS);
                let src = dec(a[2], B_AS);
                if let (Some(di), Some(si)) = (dst, src) {
                    if let Some(mut obj) = self.vk.accels.get(si).and_then(|o| o.clone()) {
                        let keep_addr = self
                            .vk
                            .accels
                            .get(di)
                            .and_then(|o| o.as_ref())
                            .map_or(obj.addr, |o| o.addr);
                        obj.addr = keep_addr;
                        if di < self.vk.accels.len() {
                            self.vk.accels[di] = Some(obj);
                        }
                    }
                }
                res(OK)
            }
            "vkCreateRayTracingPipelinesKHR" => {
                // (device, deferredOperation, pipelineCache, createInfoCount,
                //  pCreateInfos, pAllocator, pPipelines)
                let count = a[3] as u32;
                let infos = self.stack_arg(rsp, 5);
                let outp = self.stack_arg(rsp, 7);
                for i in 0..count as u64 {
                    let info = infos + i * 104;
                    let snap = self.vk_parse_rt_pipeline(info);
                    let idx = push_new(&mut self.vk.pipelines, snap);
                    self.w64(outp, i * 8, enc(B_PIPE, idx));
                }
                res(OK)
            }
            "vkDestroyRayTracingPipelinesKHR" => {
                Self::vk_free(&mut self.vk.pipelines, a[1], B_PIPE)
            }
            "vkGetRayTracingShaderGroupHandlesKHR" => {
                let pi = dec(a[1], B_PIPE).unwrap_or(usize::MAX);
                let first = a[2] as u32;
                let count = a[3] as u32;
                // (device, pipeline, firstGroup, groupCount, pData)
                let pdata = self.stack_arg(rsp, 5);
                let handles: Vec<(u32, u32)> = if pi == usize::MAX {
                    Vec::new()
                } else {
                    self.vk
                        .pipelines
                        .get(pi)
                        .and_then(|p| p.as_ref())
                        .and_then(|p| p.rt.clone())
                        .map_or_else(Vec::new, |rt| rt.group_handles.clone())
                };
                for i in 0..count as u64 {
                    let (kind, idx) = handles
                        .get((first as u64 + i) as usize)
                        .copied()
                        .unwrap_or((0, 0));
                    let rec = pdata + i * 32;
                    let _ = self.mem.write(rec, &alloc::vec![0u8; 32]);
                    self.w32(rec, 0, kind);
                    self.w32(rec, 4, idx);
                }
                res(OK)
            }
            "vkCmdTraceRaysKHR" => {
                let relaygen = self.g64(a[1], 0);
                let (miss, hit, callable) = {
                    let (m_addr, m_stride, m_size) =
                        (self.g64(a[2], 0), self.g64(a[2], 8), self.g64(a[2], 16));
                    let (h_addr, h_stride, h_size) =
                        (self.g64(a[3], 0), self.g64(a[3], 8), self.g64(a[3], 16));
                    let cp = self.stack_arg(rsp, 5);
                    let (c_addr, c_stride, c_size) =
                        (self.g64(cp, 0), self.g64(cp, 8), self.g64(cp, 16));
                    (
                        (m_addr, m_stride, m_size),
                        (h_addr, h_stride, h_size),
                        (c_addr, c_stride, c_size),
                    )
                };
                let w = self.stack_arg(rsp, 6) as u32;
                let h = self.stack_arg(rsp, 7) as u32;
                let d = self.stack_arg(rsp, 8) as u32;
                self.vk_push_cmd(
                    a[0],
                    Cmd::TraceRays {
                        raygen: (relaygen, 32, 32),
                        miss,
                        hit,
                        callable,
                        w,
                        h,
                        d,
                    },
                );
                res(OK)
            }
            "vkCmdTraceRaysIndirectKHR" => {
                let relaygen = self.g64(a[1], 0);
                let (miss, hit, callable) = {
                    let (m_addr, m_stride, m_size) =
                        (self.g64(a[2], 0), self.g64(a[2], 8), self.g64(a[2], 16));
                    let (h_addr, h_stride, h_size) =
                        (self.g64(a[3], 0), self.g64(a[3], 8), self.g64(a[3], 16));
                    let cp = self.stack_arg(rsp, 5);
                    let (c_addr, c_stride, c_size) =
                        (self.g64(cp, 0), self.g64(cp, 8), self.g64(cp, 16));
                    (
                        (m_addr, m_stride, m_size),
                        (h_addr, h_stride, h_size),
                        (c_addr, c_stride, c_size),
                    )
                };
                // The 6th argument is the indirect device address itself
                // (a VkTraceRaysIndirectCommandKHR lives there), not buffer+offset.
                let buf = self.stack_arg(rsp, 6);
                let off = 0;
                self.vk_push_cmd(
                    a[0],
                    Cmd::TraceRaysIndirect {
                        raygen: (relaygen, 32, 32),
                        miss,
                        hit,
                        callable,
                        buf,
                        off,
                    },
                );
                res(OK)
            }
            "vkCmdDrawMeshTasksEXT" => {
                self.vk_push_cmd(
                    a[0],
                    Cmd::DrawMesh {
                        x: a[1] as u32,
                        y: a[2] as u32,
                        z: a[3] as u32,
                    },
                );
                res(OK)
            }
            "vkCmdDrawMeshTasksIndirectEXT" => {
                let count = self.stack_arg(rsp, 5) as u32;
                let stride = self.stack_arg(rsp, 6) as u32;
                self.vk_push_cmd(
                    a[0],
                    Cmd::DrawMeshIndirect {
                        buf: a[1],
                        off: a[2],
                        count,
                        stride,
                    },
                );
                res(OK)
            }
            "vkCmdDrawMeshTasksIndirectCountEXT" => {
                let (count_buf, count_off, max_count, stride) = (
                    self.stack_arg(rsp, 5),
                    self.stack_arg(rsp, 6),
                    self.stack_arg(rsp, 7) as u32,
                    self.stack_arg(rsp, 8) as u32,
                );
                self.vk_push_cmd(
                    a[0],
                    Cmd::DrawMeshIndirectCount {
                        buf: a[1],
                        off: a[2],
                        count_buf,
                        count_off,
                        max_count,
                        stride,
                    },
                );
                res(OK)
            }
            "vkCreateVideoSessionKHR" => {
                let idx = push_new(&mut self.vk.videos, ());
                self.w64(a[3], 0, enc(B_VIDEO, idx));
                res(OK)
            }
            "vkDestroyVideoSessionKHR" => Self::vk_free(&mut self.vk.videos, a[1], B_VIDEO),
            "vkCreateVideoPipelineKHR" => {
                let outp = self.stack_arg(rsp, 6);
                let idx = push_new(&mut self.vk.videos, ());
                self.w64(outp, 0, enc(B_VIDEO, idx));
                res(OK)
            }
            "vkDestroyVideoPipelineKHR" => Self::vk_free(&mut self.vk.videos, a[1], B_VIDEO),
            "vkCmdBeginVideoCodingKHR"
            | "vkCmdEndVideoCodingKHR"
            | "vkCmdControlVideoCodingKHR" => res(OK),
            "vkGetPhysicalDeviceVideoCapabilitiesKHR" => {
                let _ = self.mem.write(a[2], &alloc::vec![0u8; 128]);
                res(OK)
            }
            "vkGetPhysicalDeviceVideoFormatPropertiesKHR" => {
                self.w32(a[2], 0, 0);
                res(OK)
            }
            "vkGetPhysicalDeviceVideoCodecOperationPropertiesKHR" => {
                let _ = self.mem.write(a[2], &alloc::vec![0u8; 64]);
                res(OK)
            }
            "vkQueueSubmitKHR" => self.vk_submit2(a, w),
            // Sparse bindings: storage is always fully resident, so these are accepted
            // no-ops (the blocks are already backed).
            "vkBindImageMemorySparse" | "vkBindBufferMemorySparse" | "vkQueueBindSparse" => res(OK),
            "vkGetImageSparseMemoryRequirements" => {
                let ii = dec(a[1], B_IMG).unwrap_or(0);
                let (mips, layers) = self
                    .vk
                    .images
                    .get(ii)
                    .and_then(|x| x.as_ref())
                    .map_or((1, 1), |im| (im.mip_levels.max(1), im.layers.max(1)));
                let n = mips * layers;
                let cnt_p = a[2];
                let cur = self.g32(cnt_p, 0);
                self.w32(cnt_p, 0, n);
                if a[3] != 0 {
                    for i in 0..(cur.min(n)) as u64 {
                        let e = a[3] + i * 56;
                        let _ = self.mem.write(e, &alloc::vec![0u8; 56]);
                        self.w64(e, 0, 0x3);
                        self.w32(e, 24, mips);
                    }
                }
                res(OK)
            }
            "vkGetPhysicalDeviceExternalImageFormatProperties" => {
                let outp = a[2];
                let _ = self.mem.write(outp, &alloc::vec![0u8; 16]);
                res(OK)
            }
            "vkGetMemoryFdKHR" => {
                // (device, pGetFdInfo{memory@16}, pFd@a2)
                let Some(win) = w.as_deref_mut() else {
                    return res(ERR_FEATURE);
                };
                let mi = dec(self.g64(a[1], 16), B_MEM).unwrap_or(usize::MAX);
                let cell = self
                    .vk
                    .memories
                    .get(mi)
                    .and_then(|m| m.as_ref())
                    .map(|m| m.data.clone());
                match cell {
                    Some(c) => {
                        let tok = win.ext_mem_put(c);
                        self.mem.write_u32(a[2], tok as u32).ok();
                        res(OK)
                    }
                    None => res(ERR_INIT),
                }
            }
            "vkGetMemoryFdPropertiesKHR" => {
                // (device, handleType, fd, pProps{memoryTypeBits@16})
                let fd = a[2] as u32 as i32;
                let ok = w
                    .as_deref()
                    .map_or(false, |win| win.ext_mem_get(fd as u64).is_some());
                self.w32(a[3], 16, if ok { 0b11 } else { 0 });
                res(OK)
            }
            "vkImportMemoryFdKHR" => {
                // VkImportMemoryFdInfoKHR{handleType@16, fd@24}; out at stack6.
                let Some(win) = w.as_deref_mut() else {
                    return res(ERR_FEATURE);
                };
                let fd = self.gi32(a[1], 24);
                let cell = match win.ext_mem_get(fd as u64) {
                    Some(c) => c,
                    None => return res(ERR_INIT),
                };
                let size = cell.borrow().len() as u64;
                let idx = push_new(
                    &mut self.vk.memories,
                    Memory {
                        size,
                        data: cell,
                        mapped: None,
                    },
                );
                let outp = self.stack_arg(rsp, 6);
                self.w64(outp, 0, enc(B_MEM, idx));
                res(OK)
            }
            "vkGetSemaphoreFdKHR" => {
                let Some(win) = w.as_deref_mut() else {
                    return res(ERR_FEATURE);
                };
                let si = dec(self.g64(a[1], 16), B_SEM).unwrap_or(usize::MAX);
                let cell = self
                    .vk
                    .semaphores
                    .get(si)
                    .and_then(|x| x.as_ref())
                    .map(|s| s.inner.clone());
                match cell {
                    Some(c) => {
                        let tok = win.ext_sync_put(c);
                        self.mem.write_u32(a[2], tok as u32).ok();
                        res(OK)
                    }
                    None => res(ERR_INIT),
                }
            }
            "vkImportSemaphoreFdKHR" => {
                // VkImportSemaphoreFdInfoKHR{semaphore@16 out, flags@24, handleType@28, fd@32}
                let Some(win) = w.as_deref_mut() else {
                    return res(ERR_FEATURE);
                };
                let fd = self.gi32(a[1], 32);
                let cell = match win.ext_sync_get(fd as u64) {
                    Some(c) => c,
                    None => return res(ERR_INIT),
                };
                // The info's semaphore member names the handle to import into
                // (real Vulkan); fall back to creating one for it when zero.
                let existing = dec(self.g64(a[1], 16), B_SEM);
                let mut placed = false;
                if let Some(si) = existing {
                    if let Some(slot) = self.vk.semaphores.get_mut(si) {
                        if let Some(sem) = slot.as_mut() {
                            sem.inner = cell.clone();
                            placed = true;
                        }
                    }
                }
                if !placed {
                    let idx = push_new(&mut self.vk.semaphores, Semaphore { inner: cell });
                    self.w64(a[1], 16, enc(B_SEM, idx));
                }
                res(OK)
            }
            "vkGetFenceFdKHR" => {
                let Some(win) = w.as_deref_mut() else {
                    return res(ERR_FEATURE);
                };
                let fi = dec(self.g64(a[1], 16), B_FENCE).unwrap_or(usize::MAX);
                let cell = self.vk.fences.get(fi).and_then(|x| x.as_ref()).cloned();
                match cell {
                    Some(c) => {
                        let tok = win.ext_sync_put(c);
                        self.mem.write_u32(a[2], tok as u32).ok();
                        res(OK)
                    }
                    None => res(ERR_INIT),
                }
            }
            "vkImportFenceFdKHR" => {
                let Some(win) = w.as_deref_mut() else {
                    return res(ERR_FEATURE);
                };
                let fd = self.gi32(a[1], 32);
                let cell = match win.ext_sync_get(fd as u64) {
                    Some(c) => c,
                    None => return res(ERR_INIT),
                };
                let existing = dec(self.g64(a[1], 16), B_FENCE);
                let mut placed = false;
                if let Some(fi) = existing {
                    if let Some(slot) = self.vk.fences.get_mut(fi) {
                        if slot.is_some() {
                            *slot = Some(cell.clone());
                            placed = true;
                        }
                    }
                }
                if !placed {
                    let idx = push_new(&mut self.vk.fences, cell);
                    self.w64(a[1], 16, enc(B_FENCE, idx));
                }
                res(OK)
            }
            "vkCreateSamplerYcbcrConversion" => {
                let idx = push_new(&mut self.vk.ycbcr, ());
                self.w64(a[3], 0, enc(B_YCBCR, idx));
                res(OK)
            }
            "vkDestroySamplerYcbcrConversion" => Self::vk_free(&mut self.vk.ycbcr, a[1], B_YCBCR),
            "vkGetImageMemoryRequirements2" | "vkGetBufferMemoryRequirements2" => {
                let h = self.g64(a[1], 16);
                if let Some(bi) = dec(h, B_BUF) {
                    let sz = self
                        .vk
                        .buffers
                        .get(bi)
                        .and_then(|x| x.as_ref())
                        .map_or(0, |b| b.size);
                    self.w64(a[2], 0, sz.max(1));
                } else if let Some(ii) = dec(h, B_IMG) {
                    let sz = self.vk.img_bytes_needed(ii) as u64;
                    self.w64(a[2], 0, sz.max(1));
                }
                self.w64(a[2], 8, 256);
                self.w32(a[2], 16, 0b11);
                res(OK)
            }
            "vkCreateDebugUtilsMessengerEXT" => {
                let idx = push_new(&mut self.vk.messengers, ());
                self.w64(a[3], 0, enc(B_MSG, idx));
                res(OK)
            }
            "vkDestroyDebugUtilsMessengerEXT" => {
                Self::vk_free(&mut self.vk.messengers, a[1], B_MSG)
            }
            "vkSubmitDebugUtilsMessageEXT"
            | "vkCmdBeginDebugUtilsLabelEXT"
            | "vkCmdEndDebugUtilsLabelEXT"
            | "vkCmdInsertDebugUtilsLabelEXT"
            | "vkSetDebugUtilsObjectNameEXT"
            | "vkQueueBeginDebugUtilsLabelEXT"
            | "vkQueueEndDebugUtilsLabelEXT"
            | "vkQueueInsertDebugUtilsLabelEXT" => res(OK),
            "vkQueueSubmit" => self.vk_submit(a, rsp, w),
            "vkQueueSubmit2" => self.vk_submit2(a, w),
            "vkCmdBeginRenderPass" => {
                let info = a[1];
                let rp = self.g64(info, 16);
                let fb = self.g64(info, 24);
                let area = (
                    self.gi32(info, 32),
                    self.gi32(info, 36),
                    self.g32(info, 40),
                    self.g32(info, 44),
                );
                let cn = self.g32(info, 48);
                let cp = self.g64(info, 56);
                let mut clears = Vec::new();
                for i in 0..cn as u64 {
                    clears.push([
                        self.g32(cp, i * 16),
                        self.g32(cp, i * 16 + 4),
                        self.g32(cp, i * 16 + 8),
                        self.g32(cp, i * 16 + 12),
                    ]);
                }
                self.vk_push_cmd(
                    a[0],
                    Cmd::BeginPass {
                        rp,
                        fb,
                        area,
                        clears,
                    },
                );
                res(OK)
            }
            "vkCmdBeginRendering" => {
                let info = a[1];
                let area = (
                    self.gi32(info, 20),
                    self.gi32(info, 24),
                    self.g32(info, 28),
                    self.g32(info, 32),
                );
                let cc = self.g32(info, 44);
                let cp = self.g64(info, 48);
                let mut colors = Vec::new();
                for i in 0..cc as u64 {
                    let at = cp + i * 72;
                    colors.push((
                        self.g64(at, 16),
                        self.g32(at, 44),
                        self.g32(at, 48),
                        [
                            self.g32(at, 52),
                            self.g32(at, 56),
                            self.g32(at, 60),
                            self.g32(at, 64),
                        ],
                        self.g64(at, 32),
                        self.g32(at, 28),
                    ));
                }
                let depth = if self.g64(info, 56) != 0 {
                    let at = self.g64(info, 56);
                    Some((
                        self.g64(at, 16),
                        self.g32(at, 44),
                        self.g32(at, 48),
                        f32::from_bits(self.g32(at, 52)),
                        self.g64(at, 32),
                        self.g32(at, 28),
                    ))
                } else {
                    None
                };
                let stencil = if self.g64(info, 64) != 0 {
                    let at = self.g64(info, 64);
                    Some((
                        self.g64(at, 16),
                        self.g32(at, 44),
                        self.g32(at, 48),
                        self.g32(at, 52),
                    ))
                } else {
                    None
                };
                self.vk_push_cmd(
                    a[0],
                    Cmd::BeginRendering {
                        area,
                        colors,
                        depth,
                        stencil,
                    },
                );
                res(OK)
            }
            "vkCmdEndRenderPass" | "vkCmdEndRendering" => {
                self.vk_push_cmd(a[0], Cmd::EndPass);
                res(OK)
            }
            "vkCmdNextSubpass" => {
                self.vk_push_cmd(a[0], Cmd::NextSubpass);
                res(OK)
            }
            "vkCmdSetStencilReference" => {
                self.vk_push_cmd(
                    a[0],
                    Cmd::SetStencilRef {
                        face: a[1] as u32,
                        reference: a[2] as u32,
                    },
                );
                res(OK)
            }
            "vkCmdSetStencilCompareMask" => {
                self.vk_push_cmd(
                    a[0],
                    Cmd::SetStencilCmpMask {
                        face: a[1] as u32,
                        mask: a[2] as u32,
                    },
                );
                res(OK)
            }
            "vkCmdSetStencilWriteMask" => {
                self.vk_push_cmd(
                    a[0],
                    Cmd::SetStencilWriteMask {
                        face: a[1] as u32,
                        mask: a[2] as u32,
                    },
                );
                res(OK)
            }
            "vkCmdBindPipeline" => {
                self.vk_push_cmd(a[0], Cmd::BindPipeline(a[2]));
                res(OK)
            }
            "vkCmdBindDescriptorSets" => {
                let first = a[3] as u32;
                let count = self.stack_arg(rsp, 5) as u32;
                let sets_ptr = self.stack_arg(rsp, 6);
                let sets = self.handles(sets_ptr, count);
                self.vk_push_cmd(a[0], Cmd::BindDesc { first, sets });
                res(OK)
            }
            "vkCmdPushConstants" => {
                let off = a[3] as u32;
                let size = self.stack_arg(rsp, 5) as usize;
                let vals = self.stack_arg(rsp, 6);
                let data = self.mem.read_vec(vals, size.min(1024)).unwrap_or_default();
                self.vk_push_cmd(a[0], Cmd::Push { off, data });
                res(OK)
            }
            "vkCmdBindVertexBuffers" => {
                let first = a[1] as u32;
                let count = a[2] as u32;
                let bufs = self.handles(a[3], count);
                let offp = self.stack_arg(rsp, 5);
                let mut pairs = Vec::new();
                for (i, b) in bufs.iter().enumerate() {
                    let off = if offp != 0 {
                        self.mem.read_u64(offp + (i as u64) * 8).unwrap_or(0)
                    } else {
                        0
                    };
                    pairs.push((*b, off));
                }
                self.vk_push_cmd(a[0], Cmd::BindVertex { first, bufs: pairs });
                res(OK)
            }
            "vkCmdBindIndexBuffer" => {
                self.vk_push_cmd(
                    a[0],
                    Cmd::BindIndex {
                        buf: a[1],
                        off: a[2],
                        itype: a[3] as u32,
                    },
                );
                res(OK)
            }
            "vkCmdSetViewport" => {
                let p = a[3];
                let v = [
                    self.gf32(p, 0),
                    self.gf32(p, 4),
                    self.gf32(p, 8),
                    self.gf32(p, 12),
                    self.gf32(p, 16),
                    self.gf32(p, 20),
                ];
                self.vk_push_cmd(a[0], Cmd::Viewport(v));
                res(OK)
            }
            "vkCmdSetScissor" => {
                let p = a[3];
                let s = (
                    self.gi32(p, 0),
                    self.gi32(p, 4),
                    self.g32(p, 8),
                    self.g32(p, 12),
                );
                self.vk_push_cmd(a[0], Cmd::Scissor(s.0, s.1, s.2, s.3));
                res(OK)
            }
            "vkCmdSetLineWidth" => {
                let w = self.vk_f32x(1);
                self.vk_push_cmd(a[0], Cmd::SetLineWidth(w));
                res(OK)
            }
            "vkCmdDraw" => {
                self.vk_push_cmd(
                    a[0],
                    Cmd::Draw {
                        count: a[1] as u32,
                        instances: a[2] as u32,
                        first_vertex: a[3] as u32,
                        first_instance: 0,
                    },
                );
                res(OK)
            }
            "vkCmdDrawIndexed" => {
                let voff = self.stack_arg(rsp, 5) as i32;
                let fi = self.stack_arg(rsp, 6) as u32;
                self.vk_push_cmd(
                    a[0],
                    Cmd::DrawIndexed {
                        count: a[1] as u32,
                        instances: a[2] as u32,
                        first_index: a[3] as u32,
                        vertex_offset: voff,
                        first_instance: fi,
                    },
                );
                res(OK)
            }
            "vkCmdDrawIndirect" | "vkCmdDrawIndexedIndirect" => {
                let indexed = name.contains("Indexed");
                let stride = self.stack_arg(rsp, 5) as u32;
                self.vk_push_cmd(
                    a[0],
                    Cmd::DrawIndirect {
                        buf: a[1],
                        off: a[2],
                        count: a[3] as u32,
                        stride,
                        indexed,
                    },
                );
                res(OK)
            }
            "vkCmdDrawIndirectCount" | "vkCmdDrawIndexedIndirectCount" => {
                // (cmd, buffer, offset, countBuffer, countBufferOffset, maxDrawCount, stride)
                let count_buf = a[3];
                let count_off = self.stack_arg(rsp, 5);
                let max = self.stack_arg(rsp, 6) as u32;
                let stride = self.stack_arg(rsp, 7) as u32;
                self.vk_push_cmd(
                    a[0],
                    Cmd::DrawIndirectCount {
                        buf: a[1],
                        off: a[2],
                        count_buf,
                        count_off,
                        max_count: max,
                        stride,
                        indexed: name.starts_with("vkCmdDrawIndexed"),
                    },
                );
                res(OK)
            }
            "vkCmdDispatchIndirect" => {
                self.vk_push_cmd(a[0], Cmd::DispatchIndirect { buf: a[1], off: a[2] });
                res(OK)
            }
            "vkCmdDispatch" => {
                self.vk_push_cmd(a[0], Cmd::Dispatch(a[1] as u32, a[2] as u32, a[3] as u32));
                res(OK)
            }
            "vkCmdCopyBuffer" => {
                let src = a[1];
                let dst = a[2];
                let n = a[3] as u32;
                let rp = self.stack_arg(rsp, 5);
                let mut regions = Vec::new();
                for i in 0..n as u64 {
                    let r = rp + i * 24;
                    regions.push((self.g64(r, 0), self.g64(r, 8), self.g64(r, 16)));
                }
                self.vk_push_cmd(a[0], Cmd::CopyBuffer { src, dst, regions });
                res(OK)
            }
            "vkCmdCopyBufferToImage" | "vkCmdCopyImageToBuffer" => {
                // BufferToImage: (cmd, srcBuf, dstImg, dstLayout, count, regions)
                // ImageToBuffer: (cmd, srcImg, srcLayout, dstBuf, dstLayout, count, regions)
                let to_image = name.contains("BufferToImage");
                let src = a[1];
                let dst = if to_image { a[2] } else { a[3] };
                // ToImage: (cmd, srcBuf, dstImg, dstLayout, count=arg5, regions=arg6)
                // ToBuffer: (cmd, srcImg, srcLayout, dstBuf, count=arg5, regions=arg6)
                let n = self.stack_arg(rsp, 5) as u32;
                let rp = self.stack_arg(rsp, 6);
                let mut regions = Vec::new();
                for i in 0..n as u64 {
                    let r = rp + i * 56;
                    regions.push((
                        self.g64(r, 0),
                        self.g32(r, 8),
                        self.g32(r, 12),
                        self.gi32(r, 32),
                        self.gi32(r, 36),
                        self.g32(r, 44),
                        self.g32(r, 48),
                        self.g32(r, 20),
                        self.g32(r, 24),
                        self.g32(r, 28),
                    ));
                }
                if to_image {
                    self.vk_push_cmd(a[0], Cmd::CopyBufferImage { src, dst, regions });
                } else {
                    self.vk_push_cmd(a[0], Cmd::CopyImageBuffer { src, dst, regions });
                }
                res(OK)
            }
            "vkCmdCopyImage" => {
                // (cmd, src, srcLayout, dst, dstLayout, regionCount, regions)
                let src = a[1];
                let dst = a[3];
                let n = self.stack_arg(rsp, 6) as u32;
                let rp = self.stack_arg(rsp, 7);
                let mut regions = Vec::new();
                for i in 0..n as u64 {
                    let r = rp + i * 68;
                    regions.push((
                        self.gi32(r, 16),
                        self.gi32(r, 20),
                        self.g32(r, 56),
                        self.g32(r, 60),
                        self.gi32(r, 44),
                        self.gi32(r, 48),
                        0,
                        0,
                    ));
                }
                self.vk_push_cmd(a[0], Cmd::CopyImage { src, dst, regions });
                res(OK)
            }
            "vkCmdFillBuffer" => {
                let size = a[3];
                let data = self.stack_arg(rsp, 5) as u32;
                self.vk_push_cmd(
                    a[0],
                    Cmd::FillBuffer {
                        buf: a[1],
                        off: a[2],
                        size,
                        data,
                    },
                );
                res(OK)
            }
            "vkCmdClearColorImage" => {
                let cp = a[3];
                let color = [
                    self.g32(cp, 0),
                    self.g32(cp, 4),
                    self.g32(cp, 8),
                    self.g32(cp, 12),
                ];
                self.vk_push_cmd(a[0], Cmd::ClearImage { img: a[1], color });
                res(OK)
            }
            "vkCmdClearDepthStencilImage" => {
                let cp = a[3];
                let z = f32::from_bits(self.g32(cp, 0));
                let sb = self.g32(cp, 4) as u8;
                if let Some(ii) = dec(a[1], B_IMG) {
                    let (w, h, fmt) = match self.vk.images.get(ii).and_then(|x| x.as_ref()) {
                        Some(im) => (im.w, im.h, im.format),
                        None => (0, 0, 126),
                    };
                    let (cell, lo, hi) = self.vk.img_cell(ii);
                    let mut guard = cell.borrow_mut();
                    let d = &mut guard[lo..hi];
                    let slots = if fmt == 124 { d.len() / 2 } else { d.len() / 4 };
                    for px in 0..slots.min((w * h) as usize * 64) {
                        depth_write(d, px, fmt, z);
                    }
                    let st = self.vk.img_stencil_mut(ii);
                    st.fill(sb);
                }
                res(OK)
            }
            "vkCmdBeginConditionalRenderingEXT" => {
                let info = a[1];
                let cbuf = self.g64(info, 16);
                let coff = self.g64(info, 24);
                self.vk_push_cmd(
                    a[0],
                    Cmd::BeginConditionalRendering { buf: cbuf, off: coff },
                );
                res(OK)
            }
            "vkCmdEndConditionalRenderingEXT" => {
                self.vk_push_cmd(a[0], Cmd::EndConditionalRendering);
                res(OK)
            }
            "vkCmdBlitImage" => {
                // (cmd, src, srcLayout, dst, dstLayout, regionCount, regions, filter):
                // dstLayout is arg 5 (stack), so count/regions/filter are args 6/7/8.
                let n = self.stack_arg(rsp, 6) as u32;
                let rp = self.stack_arg(rsp, 7);
                let filter = self.stack_arg(rsp, 8) as u32;
                let mut regions = Vec::new();
                for i in 0..n as u64 {
                    let r = rp + i * 80;
                    regions.push((
                        self.gi32(r, 16),
                        self.gi32(r, 20),
                        self.gi32(r, 28),
                        self.gi32(r, 32),
                        self.gi32(r, 56),
                        self.gi32(r, 60),
                        self.gi32(r, 68),
                        self.gi32(r, 72),
                        self.g32(r, 4),
                        self.g32(r, 8),
                        self.g32(r, 44),
                        self.g32(r, 48),
                    ));
                }
                self.vk_push_cmd(a[0], Cmd::BlitImage { src: a[1], dst: a[3], regions, filter });
                res(OK)
            }
            "vkCmdResolveImage" => {
                // (cmd, src, srcLayout, dst, dstLayout, regionCount, regions)
                let n = self.stack_arg(rsp, 6) as u32;
                let rp = self.stack_arg(rsp, 7);
                let mut regions = Vec::new();
                for i in 0..n as u64 {
                    let r = rp + i * 68;
                    regions.push((
                        self.gi32(r, 16),
                        self.gi32(r, 20),
                        self.gi32(r, 44),
                        self.gi32(r, 48),
                        self.g32(r, 56),
                        self.g32(r, 60),
                        self.g32(r, 4),
                        self.g32(r, 8),
                        self.g32(r, 32),
                        self.g32(r, 36),
                    ));
                }
                self.vk_push_cmd(a[0], Cmd::ResolveImage { src: a[1], dst: a[3], regions });
                res(OK)
            }
            "vkCmdPushDescriptorSetKHR" => {
                // (cmd, bindPoint, layout, set, writeCount@stack5, pWrites@stack6)
                let set = a[3] as u32;
                let count = self.stack_arg(rsp, 5) as u32;
                let writes = self.stack_arg(rsp, 6);
                self.vk_push_cmd(a[0], Cmd::PushDescriptor { set, writes, count });
                res(OK)
            }
            "vkCmdBindTransformFeedbackBuffersEXT" => {
                // (cmd, firstBinding, bindingCount, pBuffers, pOffsets@stack5, pSizes@stack6)
                let first = a[1] as u32;
                let count = a[2] as u32;
                let bufs = self.handles(a[3], count);
                let offs_p = self.stack_arg(rsp, 5);
                let sizes_p = self.stack_arg(rsp, 6);
                let mut entries = Vec::new();
                for i in 0..count as u64 {
                    entries.push((
                        first + i as u32,
                        bufs.get(i as usize).copied().unwrap_or(0),
                        self.g64(offs_p, i * 8),
                        self.g64(sizes_p, i * 8),
                    ));
                }
                self.vk_push_cmd(a[0], Cmd::BindTF { entries });
                res(OK)
            }
            "vkCmdBeginTransformFeedbackEXT" => {
                self.vk_push_cmd(a[0], Cmd::BeginTF);
                res(OK)
            }
            "vkCmdEndTransformFeedbackEXT" => {
                self.vk_push_cmd(a[0], Cmd::EndTF);
                res(OK)
            }
            "vkCmdPipelineBarrier" | "vkCmdPipelineBarrier2" => res(OK),
            "vkCmdExecuteCommands" => {
                let n = a[1] as u32;
                let bufs = self.handles(a[2], n);
                self.vk_push_cmd(a[0], Cmd::ExecuteCommands(bufs));
                res(OK)
            }
            "vkCmdResetQueryPool" => {
                self.vk_push_cmd(
                    a[0],
                    Cmd::ResetQueries {
                        pool: a[1],
                        first: a[2] as u32,
                        count: a[3] as u32,
                    },
                );
                res(OK)
            }
            "vkCmdWriteTimestamp" => {
                self.vk_push_cmd(
                    a[0],
                    Cmd::WriteTimestamp {
                        pool: a[2],
                        id: a[3] as u32,
                    },
                );
                res(OK)
            }
            "vkCmdCopyQueryPoolResults" => {
                let buf = self.stack_arg(rsp, 5);
                let off = self.stack_arg(rsp, 6);
                let stride = self.stack_arg(rsp, 7);
                self.vk_push_cmd(
                    a[0],
                    Cmd::CopyQueries {
                        pool: a[1],
                        first: a[2] as u32,
                        count: a[3] as u32,
                        buf,
                        off,
                        stride,
                    },
                );
                res(OK)
            }
            "vkCmdBeginQuery" => {
                self.vk_push_cmd(a[0], Cmd::BeginQuery { pool: a[1], id: a[2] as u32 });
                res(OK)
            }
            "vkCmdEndQuery" => {
                self.vk_push_cmd(a[0], Cmd::EndQuery { pool: a[1], id: a[2] as u32 });
                res(OK)
            }
            _ => res(OK),
        }
    }

    fn vk_group_slot(&mut self) -> u64 {
        static ONCE: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);
        let cur = ONCE.load(core::sync::atomic::Ordering::Relaxed);
        if cur != 0 && self.mem.read_u64(cur).is_ok() {
            return cur;
        }
        let p = self.mem.map_anywhere(0x1000, 3, &[], "vkg").unwrap_or(0);
        ONCE.store(p, core::sync::atomic::Ordering::Relaxed);
        p
    }

    fn vk_write_flag_list(&mut self, base: u64, on: &[u32]) {
        for i in 0..64u64 {
            self.w32(base, i * 4, if on.contains(&(i as u32)) { 1 } else { 0 });
        }
    }

    fn vk_write_features(&mut self, base: u64, _pad: u64) {
        let on: [u32; 14] = [0, 1, 2, 3, 9, 10, 15, 16, 33, 35, 40, 44, 45, 46];
        for i in 0..55u64 {
            self.w32(base, i * 4, if on.contains(&(i as u32)) { 1 } else { 0 });
        }
    }

    fn vk_write_properties(&mut self, base: u64, _plain: bool) {
        self.w32(base, 0, API_VERSION);
        self.w32(base, 4, (1 << 22) | (1 << 12));
        self.w32(base, 8, 0x10_05);
        self.w32(base, 12, 1);
        self.w32(base, 16, 4);
        let _ = self.mem.write(base + 20, DEVICE_NAME.as_bytes());
        let _ = self.mem.write(
            base + 276,
            &[0x4c, 0x6f, 0x4f, 0x53, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1],
        );
        let l = base + 296;
        let w = |p: &mut Process, off: u64, v: u32| p.w32(l, off, v);
        w(self, 0, 16384);
        w(self, 4, 16384);
        w(self, 8, 4096);
        w(self, 12, 8192);
        w(self, 16, 2048);
        w(self, 20, 1 << 24);
        w(self, 24, 1 << 26);
        w(self, 28, 1 << 27);
        w(self, 32, 128);
        w(self, 36, 4096);
        w(self, 40, 2048);
        self.w64(l, 48, 64);
        self.w64(l, 56, 1 << 32);
        w(self, 64, 32);
        w(self, 68, 96);
        w(self, 72, 32);
        w(self, 76, 32);
        w(self, 80, 64);
        w(self, 84, 64);
        w(self, 88, 16);
        w(self, 92, 128);
        w(self, 96, 512);
        w(self, 100, 256);
        w(self, 104, 256);
        w(self, 108, 256);
        w(self, 112, 256);
        w(self, 116, 64);
        w(self, 120, 64);
        w(self, 124, 64);
        w(self, 128, 16);
        w(self, 132, 16);
        w(self, 136, 2047);
        w(self, 140, 255);
        w(self, 144, 32);
        w(self, 204, 8);
        w(self, 208, 1);
        w(self, 212, 8);
        w(self, 216, 8);
        w(self, 220, 65535);
        w(self, 224, 65535);
        w(self, 228, 65535);
        w(self, 232, 1024);
        w(self, 236, 1024);
        w(self, 240, 1024);
        w(self, 244, 64);
        w(self, 260, 0xffffffff);
        w(self, 264, 1024);
        self.wf32(l, 268, 0.0);
        self.wf32(l, 272, 16.0);
        w(self, 276, 16);
        w(self, 280, 16384);
        w(self, 284, 16384);
        self.wf32(l, 288, -16384.0);
        self.wf32(l, 292, 16384.0);
        w(self, 296, 4);
        self.w64(l, 304, 4096);
        self.w64(l, 312, 16);
        self.w64(l, 320, 16);
        self.w64(l, 328, 16);
        w(self, 364, 16384);
        w(self, 368, 16384);
        w(self, 372, 64);
        w(self, 392, 8);
        self.wf32(l, 424, 1.0);
        self.wf32(l, 444, 1.0);
        self.wf32(l, 448, 1024.0);
        self.wf32(l, 452, 1.0);
        self.wf32(l, 456, 1.0);
        self.w64(l, 480, 16);
        self.w64(l, 488, 16);
        self.w64(l, 496, 64);
        // VkPhysicalDeviceSparseProperties at props+800: fully resident storage.
        for (i, v) in [1u32, 1, 1, 1, 0].iter().enumerate() {
            self.w32(base, 800 + (i as u64) * 4, *v);
        }
    }

    fn vk_write_memory_props(&mut self, base: u64) {
        self.w32(base, 0, 2);
        self.w32(base, 4, 0x1);
        self.w32(base, 8, 0);
        self.w32(base, 12, 0xe);
        self.w32(base, 16, 1);
        self.w32(base, 260, 2);
        let h = base + 264;
        self.w64(h, 0, 1 << 32);
        self.w32(h, 8, 0x1);
        self.w64(h, 16, 1 << 33);
        self.w32(h, 24, 0);
    }

    fn vk_write_queue_family(&mut self, arr: u64) {
        self.w32(arr, 0, 0x7);
        self.w32(arr, 4, 1);
        self.w32(arr, 8, 64);
        self.w32(arr, 12, 1);
        self.w32(arr, 16, 1);
        self.w32(arr, 20, 1);
    }

    fn vk_free<T>(v: &mut Vec<Option<T>>, h: u64, base: u64) -> Ret {
        if let Some(i) = dec(h, base) {
            if let Some(s) = v.get_mut(i) {
                *s = None;
            }
        }
        res(OK)
    }

    fn vk_set_sem_value(&mut self, h: u64, value: u64) {
        if let Some(i) = dec(h, B_SEM) {
            if let Some(s) = self.vk.semaphores.get_mut(i).and_then(|x| x.as_mut()) {
                let mut inner = s.inner.borrow_mut();
                if let Some(t) = inner.1.as_mut() {
                    *t = value;
                } else {
                    inner.0 = value > 0;
                }
            }
        }
    }

    fn vk_signal_sem(&mut self, h: u64, delta: u64) {
        if let Some(i) = dec(h, B_SEM) {
            if let Some(s) = self.vk.semaphores.get_mut(i).and_then(|x| x.as_mut()) {
                let mut inner = s.inner.borrow_mut();
                if let Some(t) = inner.1.as_mut() {
                    *t += delta;
                } else {
                    inner.0 = delta > 0;
                }
            }
        }
    }

    fn vk_set_event(&mut self, h: u64, v: bool) {
        if let Some(i) = dec(h, B_EVENT) {
            if let Some(e) = self.vk.events.get_mut(i).and_then(|x| x.as_mut()) {
                *e = v;
            }
        }
    }

    fn vk_bind_buffer(&mut self, bi: usize, mi: usize, off: u64) {
        let (size, own) = match self.vk.buffers.get(bi).and_then(|b| b.as_ref()) {
            Some(b) => (b.size, b.own.borrow().clone()),
            None => return,
        };
        if let Some(m) = self.vk.memories.get(mi).and_then(|x| x.as_ref()) {
            let lo = off as usize;
            let hi = lo.saturating_add(size as usize);
            let mut data = m.data.borrow_mut();
            if data.len() < hi {
                data.resize(hi, 0);
            }
            if lo + own.len() <= data.len() && !own.is_empty() {
                data[lo..lo + own.len()].copy_from_slice(&own);
            }
        }
        if let Some(b) = self.vk.buffers.get_mut(bi).and_then(|x| x.as_mut()) {
            b.bind = Some((mi, off));
        }
    }

    fn vk_bind_image(&mut self, ii: usize, mi: usize, off: u64) {
        let own = match self.vk.images.get(ii).and_then(|x| x.as_ref()) {
            Some(im) => im.own.borrow().clone(),
            None => return,
        };
        if let Some(m) = self.vk.memories.get(mi).and_then(|x| x.as_ref()) {
            let lo = off as usize;
            let mut data = m.data.borrow_mut();
            if data.len() < lo + own.len() {
                data.resize(lo + own.len(), 0);
            }
            if !own.is_empty() {
                data[lo..lo + own.len()].copy_from_slice(&own);
            }
        }
        if let Some(im) = self.vk.images.get_mut(ii).and_then(|x| x.as_mut()) {
            im.bind = Some((mi, off));
        }
    }

    fn vk_map_memory(&mut self, mem_h: u64, off: u64, size: u64, outp: u64) -> Ret {
        let mi = match dec(mem_h, B_MEM) {
            Some(i) => i,
            None => return res(ERR_INIT),
        };
        if let Some((va, moff, _)) = self
            .vk
            .memories
            .get(mi)
            .and_then(|m| m.as_ref())
            .and_then(|m| m.mapped)
        {
            self.w64(outp, 0, va + (off - moff));
            return res(OK);
        }
        let (total, init) = match self.vk.memories.get(mi).and_then(|m| m.as_ref()) {
            Some(m) => {
                let len = if size == 0 || size == u64::MAX {
                    m.size.saturating_sub(off)
                } else {
                    size.min(m.size.saturating_sub(off))
                };
                let lo = off as usize;
                let cell = m.data.borrow();
                let hi = lo.saturating_add(len as usize).min(cell.len());
                (
                    len,
                    if lo < hi {
                        cell[lo..hi].to_vec()
                    } else {
                        Vec::new()
                    },
                )
            }
            None => return res(ERR_INIT),
        };
        if total == 0 {
            return res(ERR_MAP);
        }
        match self.mem.map_anywhere(total, 3, &init, "vkmem") {
            Ok(va) => {
                if let Some(m) = self.vk.memories.get_mut(mi).and_then(|x| x.as_mut()) {
                    m.mapped = Some((va, off, total));
                }
                self.w64(outp, 0, va);
                res(OK)
            }
            Err(_) => res(ERR_MAP),
        }
    }

    fn vk_sync_memory(&mut self, mi: usize, guest_to_host: bool) {
        let (va, off, len) = match self
            .vk
            .memories
            .get(mi)
            .and_then(|m| m.as_ref())
            .and_then(|m| m.mapped)
        {
            Some(t) => t,
            None => return,
        };
        if guest_to_host {
            if let Ok(bytes) = self.mem.read_vec(va, len as usize) {
                if let Some(m) = self.vk.memories.get(mi).and_then(|x| x.as_ref()) {
                    let lo = off as usize;
                    let mut data = m.data.borrow_mut();
                    if data.len() < lo + bytes.len() {
                        data.resize(lo + bytes.len(), 0);
                    }
                    data[lo..lo + bytes.len()].copy_from_slice(&bytes);
                }
            }
        } else if let Some(m) = self.vk.memories.get(mi).and_then(|x| x.as_ref()) {
            let lo = off as usize;
            let cell = m.data.borrow();
            let data = cell
                .get(lo..lo + len as usize)
                .map(|s| s.to_vec())
                .unwrap_or_default();
            let _ = self.mem.write(va, &data);
        }
    }

    fn vk_sync_memory_range(&mut self, mi: usize, off: u64, size: u64, guest_to_host: bool) {
        let _ = (off, size);
        self.vk_sync_memory(mi, guest_to_host);
    }

    fn vk_push_cmd(&mut self, cmd_h: u64, cmd: Cmd) {
        if let Some(i) = dec(cmd_h, B_CMDBUF) {
            if let Some(c) = self.vk.cmdbufs.get_mut(i).and_then(|x| x.as_mut()) {
                c.cmds.push(cmd);
            }
        }
    }

    fn vk_create_swapchain(&mut self, info: u64, outp: u64) -> Ret {
        let surface = self.g64(info, 24);
        let si = dec(surface, B_SURFACE).unwrap_or(0);
        let hwnd = self.vk.surfaces.get(si).and_then(|s| *s).unwrap_or(0);
        let min_count = self.g32(info, 32).max(2).min(8);
        let format = self.g32(info, 36);
        let w = self.g32(info, 44).max(1);
        let h = self.g32(info, 48).max(1);
        let usage = self.g32(info, 56);
        let mut images = Vec::new();
        for _ in 0..min_count {
            let bytes = (w as usize) * (h as usize) * format_bpp(format);
            let _ = usage;
            let idx = push_new(
                &mut self.vk.images,
                Image {
                    w,
                    h,
                    format,
                    mip_levels: 1,
                    layers: 1,
                    samples: 1,
                    own: Rc::new(RefCell::new(alloc::vec![0u8; bytes])),
                    stencil: Vec::new(),
                    bind: None,
                },
            );
            images.push(idx);
        }
        let idx = push_new(
            &mut self.vk.swapchains,
            Swapchain {
                hwnd,
                format,
                w,
                h,
                images,
                next: 0,
            },
        );
        self.w64(outp, 0, enc(B_SWAP, idx));
        res(OK)
    }

    fn vk_present(&mut self, sc_h: u64, image_idx: u32, w: Option<&mut Win32k>) -> i32 {
        let Some(w) = w else { return 0 };
        let si = dec(sc_h, B_SWAP).unwrap_or(usize::MAX);
        let (hwnd, img_idx, sw, sh, fmt) = match self.vk.swapchains.get(si).and_then(|s| s.as_ref())
        {
            Some(s) => (
                s.hwnd,
                s.images.get(image_idx as usize).copied(),
                s.w,
                s.h,
                s.format,
            ),
            None => return ERR_OUT_OF_DATE,
        };
        let Some(ii) = img_idx else {
            return ERR_OUT_OF_DATE;
        };
        let data = self.vk.img_data(ii).to_vec();
        let mut px: Vec<u32> = Vec::with_capacity((sw * sh) as usize);
        for p in 0..(sw * sh) as usize {
            let c = read_color(&data, p, fmt);
            px.push(
                0xff00_0000 | (q8(c[0]) as u32) << 16 | (q8(c[1]) as u32) << 8 | q8(c[2]) as u32,
            );
        }
        w.present_pixels(hwnd, sw as i32, sh as i32, &px);
        0
    }

    fn vk_apply_writes(&mut self, writes: u64, wn: u32, override_target: Option<usize>) {
            for i in 0..wn as u64 {
                    let wd = writes + i * 64;
                    let set_h = self.g64(wd, 16);
                    let binding = self.g32(wd, 24);
                    let elem0 = self.g32(wd, 28);
                    let cnt = self.g32(wd, 32);
                    let ty = self.g32(wd, 36);
                    let pimg = self.g64(wd, 40);
                    let pbuf = self.g64(wd, 48);
                    let si = override_target.unwrap_or_else(|| dec(set_h, B_DS).unwrap_or(usize::MAX));
                    for e in 0..cnt {
                        let ptex = self.g64(wd, 56);
                        let accel_handles: Vec<u64> = {
                            let mut v = Vec::new();
                            let mut node = wd;
                            for _ in 0..8 {
                                node = self.g64(node, 8);
                                if node == 0 {
                                    break;
                                }
                                if self.gi32(node, 0) == 1000150007 {
                                    let cnt = self.g32(node, 16);
                                    let arr = self.g64(node, 24);
                                    for k in 0..cnt as u64 {
                                        v.push(self.g64(arr + k * 8, 0));
                                    }
                                    break;
                                }
                            }
                            v
                        };
                        let desc = if !accel_handles.is_empty() {
                            Desc::Accel {
                                accel: dec(
                                    accel_handles[(e as usize).min(accel_handles.len() - 1)],
                                    B_AS,
                                )
                                .unwrap_or(0),
                            }
                        } else if ty == 4 || ty == 5 {
                            let bv_h = self.mem.read_u64(ptex + (e as u64) * 8).unwrap_or(0);
                            Desc::TexelBuffer {
                                view: dec(bv_h, B_BVIEW).unwrap_or(0),
                            }
                        } else if ty == 6 || ty == 7 {
                            let bi = pbuf + (e as u64) * 24;
                            let bh = self.g64(bi, 0);
                            Desc::Buffer {
                                buf: dec(bh, B_BUF).unwrap_or(0),
                                off: self.g64(bi, 8),
                                range: self.g64(bi, 16),
                            }
                        } else {
                            let ii = pimg + (e as u64) * 24;
                            Desc::Image {
                                view: dec(self.g64(ii, 8), B_VIEW).unwrap_or(0),
                                sampler: self.g64(ii, 0),
                                layout: self.g32(ii, 16),
                            }
                        };
                        if si != usize::MAX {
                            if let Some(s) = self.vk.dsets.get_mut(si).and_then(|x| x.as_mut()) {
                                s.entries.insert((binding, elem0 + e), desc);
                            }
                        }
                    }
                }
                // (device, writeCount, writes, copyCount, copies): copyCount is
                // the 4th register argument, copies the first stack argument.
        }

    fn vk_create_renderpass(&mut self, info: u64, outp: u64) -> Ret {
        let an = self.g32(info, 20);
        let ap = self.g64(info, 24);
        let mut atts = Vec::new();
        for i in 0..an as u64 {
            let aaddr = ap + i * 36;
            atts.push(Attach {
                format: self.g32(aaddr, 4),
                load: self.g32(aaddr, 12),
                store: self.g32(aaddr, 16),
                stencil_load: self.g32(aaddr, 20),
                stencil_store: self.g32(aaddr, 24),
            });
        }
        let sn = self.g32(info, 32);
        let sp = self.g64(info, 40);
        let mut subs = Vec::new();
        for i in 0..sn as u64 {
            let saddr = sp + i * 72;
            let cn = self.g32(saddr, 24);
            let cp = self.g64(saddr, 32);
            let mut colors = Vec::new();
            for k in 0..cn as u64 {
                colors.push(self.g32(cp + k * 8, 0));
            }
            let icn = self.g32(saddr, 8);
            let ip = self.g64(saddr, 16);
            let mut inputs = Vec::new();
            if ip != 0 {
                for k in 0..icn as u64 {
                    inputs.push(self.g32(ip + k * 8, 0));
                }
            }
            let dp = self.g64(saddr, 48);
            let depth = if dp != 0 { Some(self.g32(dp, 0)) } else { None };
            let rp = self.g64(saddr, 40);
            let mut resolves = Vec::new();
            for k in 0..cn as u64 {
                let ai = if rp != 0 {
                    self.g32(rp + k * 8, 0)
                } else {
                    0xffff_ffff
                };
                resolves.push(if ai == 0xffff_ffff { None } else { Some(ai) });
            }
            subs.push(Subpass {
                colors,
                depth,
                resolves,
                inputs,
                view_mask: 1,
            });
        }
        let rp_pnext = self.g64(info, 8);
        for (sty, base) in self.vk_chain(rp_pnext) {
            if sty == 1000053000 {
                let cnt = self.g32(base, 16).min(subs.len() as u32);
                let mp = self.g64(base, 24);
                if mp != 0 {
                    for i in 0..cnt as u64 {
                        subs[i as usize].view_mask = self.g32(mp + i * 4, 0);
                    }
                }
            }
        }
        let idx = push_new(
            &mut self.vk.renderpasses,
            RenderPass {
                attachments: atts,
                subpasses: subs,
            },
        );
        self.w64(outp, 0, enc(B_RP, idx));
        res(OK)
    }

    fn vk_parse_rt_pipeline(&mut self, info: u64) -> PipeSnap {
        let mut snap = PipeSnap::default();
        snap.layout = self.g64(info, 80);
        let stage_count = self.g32(info, 20);
        let stages = self.g64(info, 24);
        let mut stage_mods: Vec<Option<Rc<Module>>> = Vec::new();
        for i in 0..stage_count as u64 {
            let st = stages + i * 48;
            let mh = self.g64(st, 24);
            stage_mods.push(
                dec(mh, B_SHADER).and_then(|si| self.vk.shaders.get(si).and_then(|s| s.clone())),
            );
        }
        let group_count = self.g32(info, 32);
        let groups = self.g64(info, 40);
        let mut rt = crate::spirv::RtInfo {
            raygen: None,
            miss: Vec::new(),
            hits: Vec::new(),
            callable: Vec::new(),
            group_handles: Vec::new(),
            miss_sbt: Vec::new(),
            hit_sbt: Vec::new(),
            callable_sbt: Vec::new(),
        };
        let get_mod = |idx: u32| -> Option<Rc<Module>> {
            if idx == 0xffff_ffff {
                None
            } else {
                stage_mods.get(idx as usize).cloned().flatten()
            }
        };
        for gi in 0..group_count as u64 {
            let g = groups + gi * 48;
            let ty = self.g32(g, 16);
            if ty == 0 {
                let m = get_mod(self.g32(g, 20));
                let (kind, idx) = match &m {
                    Some(mm) if mm.entry(5313).is_some() => {
                        rt.raygen = m.clone();
                        (0u32, 0u32)
                    }
                    Some(mm) if mm.entry(5318).is_some() => {
                        let i = rt.callable.len() as u32;
                        rt.callable.push(m.clone().unwrap());
                        (3u32, i)
                    }
                    _ => {
                        let i = rt.miss.len() as u32;
                        if let Some(mm) = m.clone() {
                            rt.miss.push(mm);
                        }
                        (1u32, i)
                    }
                };
                rt.group_handles.push((kind, idx));
            } else {
                let closest = get_mod(self.g32(g, 24));
                let anyhit = get_mod(self.g32(g, 28));
                let intersection = get_mod(self.g32(g, 32));
                let idx = rt.hits.len() as u32;
                rt.hits.push(crate::spirv::RtHitGroup {
                    closest,
                    anyhit,
                    intersection,
                });
                rt.group_handles.push((2, idx));
            }
        }
        snap.rt = Some(Rc::new(rt));
        snap
    }

    fn vk_parse_graphics_pipeline(&mut self, info: u64) -> PipeSnap {
        let mut snap = PipeSnap::default();
        snap.layout = self.g64(info, 104);
        let stage_count = self.g32(info, 20);
        let stages = self.g64(info, 24);
        for i in 0..stage_count as u64 {
            let st = stages + i * 48;
            let stage = self.g32(st, 20);
            let module_h = self.g64(st, 24);
            let mod_rc = dec(module_h, B_SHADER)
                .and_then(|si| self.vk.shaders.get(si).and_then(|s| s.clone()));
            match stage {
                0x40 => snap.task = mod_rc.clone(),
                0x80 => snap.mesh = mod_rc.clone(),
                0x1 => snap.vert = mod_rc,
                0x2 => snap.tess_ctrl = mod_rc,
                0x4 => snap.tess_eval = mod_rc,
                0x8 => snap.geom = mod_rc,
                0x10 => snap.frag = mod_rc,
                _ => {}
            }
        }
        for i in 0..stage_count as u64 {
            let st = stages + i * 48;
            if let Some(m) = dec(self.g64(st, 24), B_SHADER)
                .and_then(|si| self.vk.shaders.get(si).and_then(|x| x.clone()))
            {
                if m.entry(5364).is_some() {
                    snap.task = Some(m.clone());
                }
                if m.entry(5365).is_some() {
                    snap.mesh = Some(m.clone());
                }
            }
        }
        let vi = self.g64(info, 32);
        if vi != 0 {
            let bn = self.g32(vi, 20);
            let bp = self.g64(vi, 24);
            for i in 0..bn as u64 {
                let b = bp + i * 12;
                snap.bindings
                    .push((self.g32(b, 0), self.g32(b, 4), self.g32(b, 8)));
            }
            let an = self.g32(vi, 32);
            let ap = self.g64(vi, 40);
            for i in 0..an as u64 {
                let aaddr = ap + i * 16;
                snap.attrs.push((
                    self.g32(aaddr, 0),
                    self.g32(aaddr, 4),
                    self.g32(aaddr, 8),
                    self.g32(aaddr, 12),
                ));
            }
        }
        let ia = self.g64(info, 40);
        if ia != 0 {
            snap.topology = self.g32(ia, 20);
            snap.restart = self.g32(ia, 24) != 0;
        }
        let gi_pnext = self.g64(info, 8);
        for (sty, base) in self.vk_chain(gi_pnext) {
            if sty == 1000191002 {
                let cnt = self.g32(base, 16);
                let arr = self.g64(base, 24);
                for i in 0..cnt as u64 {
                    let b = arr + i * 40;
                    snap.tf.push((
                        self.g32(b, 0),
                        self.g64(b, 8),
                        self.g32(b, 16),
                        self.g64(b, 24),
                        self.g64(b, 32) as u32,
                    ));
                }
            }
        }
        let vp = self.g64(info, 56);
        if vp != 0 {
            let vn = self.g32(vp, 20);
            if vn > 0 && self.g64(vp, 24) != 0 {
                let p = self.g64(vp, 24);
                snap.vp = Some([
                    self.gf32(p, 0),
                    self.gf32(p, 4),
                    self.gf32(p, 8),
                    self.gf32(p, 12),
                    self.gf32(p, 16),
                    self.gf32(p, 20),
                ]);
            }
        }
        let rz = self.g64(info, 64);
        if rz != 0 {
            snap.discard = self.g32(rz, 24) != 0;
            snap.poly = self.g32(rz, 28);
            snap.cull = self.g32(rz, 32);
            snap.front_face = self.g32(rz, 36);
            if self.g32(rz, 40) != 0 {
                snap.depth_bias = self.gf32(rz, 44);
                snap.depth_slope = self.gf32(rz, 52);
            }
            snap.line_width = self.gf32(rz, 56);
        }
        if vi != 0 {
            let chain = self.vk_chain(vi);
            for (st, base) in chain {
                if st == 1000190001 {
                    let n = self.g32(base, 16);
                    let arr = self.g64(base, 24);
                    for i in 0..n as u64 {
                        snap.binding_divisors
                            .push((self.g32(arr + i * 8, 0), self.g32(arr + i * 8, 4)));
                    }
                }
            }
        }
        snap.subpass = self.g32(info, 120);
        let tess = self.g64(info, 48);
        if tess != 0 {
            snap.patch_vertices = self.g32(tess, 20).max(1);
        }
        let ms = self.g64(info, 72);
        if ms != 0 {
            let s = self.g32(ms, 20);
            snap.samples = if s == 0 { 1 } else { s };
            snap.a2c = self.g32(ms, 36) != 0;
        }
        let ds = self.g64(info, 80);
        if ds != 0 {
            snap.depth_test = self.g32(ds, 20) != 0;
            snap.depth_write = self.g32(ds, 24) != 0;
            snap.depth_cmp = self.g32(ds, 28);
            snap.stencil_test = self.g32(ds, 36) != 0;
            let mut st = |base: u64, o: u64| {
                (
                    self.g32(base, o),
                    self.g32(base, o + 4),
                    self.g32(base, o + 8),
                    self.g32(base, o + 12),
                )
            };
            snap.st_front = st(ds, 40);
            snap.st_back = st(ds, 68);
            snap.st_cmp_mask_front = self.g32(ds, 56);
            snap.st_write_mask_front = self.g32(ds, 60);
            snap.st_ref_front = self.g32(ds, 64);
            snap.st_cmp_mask_back = self.g32(ds, 84);
            snap.st_write_mask_back = self.g32(ds, 88);
            snap.st_ref_back = self.g32(ds, 92);
        }
        let cb = self.g64(info, 88);
        if cb != 0 && self.g32(cb, 20) != 0 {
            snap.logic_op = self.g32(cb, 24) as i32;
        }
        if cb != 0 && self.g32(cb, 28) > 0 && self.g64(cb, 32) != 0 {
            let p = self.g64(cb, 32);
            snap.blend = self.g32(p, 0) != 0;
            snap.blend_s = self.g32(p, 4);
            snap.blend_d = self.g32(p, 8);
            snap.blend_op = self.g32(p, 12);
        }
        let dynp = self.g64(info, 96);
        if dynp != 0 {
            let n = self.g32(dynp, 20);
            let dyn_arr = self.g64(dynp, 24);
            let arr = self.u32s(dyn_arr, n);
            snap.dyn_vp = arr.contains(&0);
            snap.dyn_scissor = arr.contains(&1);
            snap.dyn_line_width = arr.contains(&2);
        }
        snap
    }

    fn vk_submit(&mut self, a: [u64; 4], rsp: u64, mut w: Option<&mut Win32k>) -> Ret {
        let _ = rsp;
        // (queue, submitCount, pSubmits, fence)
        let count = a[1] as u32;
        let submits = a[2];
        let fence = a[3];
        self.vk_sync_all_mapped();
        for i in 0..count as u64 {
            let s = submits + i * 72;
            let wn = self.g32(s, 16);
            let wait_ptr = self.g64(s, 24);
            for h in self.handles(wait_ptr, wn) {
                self.vk_signal_sem(h, 0);
            }
            let cn = self.g32(s, 40);
            let cb_ptr = self.g64(s, 48);
            let cbs = self.handles(cb_ptr, cn);
            self.vk_run_cmdbufs(&cbs, w.as_deref_mut());
            let sn = self.g32(s, 56);
            let sig_ptr = self.g64(s, 64);
            for h in self.handles(sig_ptr, sn) {
                self.vk_signal_sem(h, 1);
            }
        }
        self.vk_sync_all_mapped_to_guest();
        self.vk_signal_fence(fence);
        res(OK)
    }

    fn vk_signal_fence(&mut self, fence: u64) {
        if fence != 0 {
            if let Some(i) = dec(fence, B_FENCE) {
                if let Some(f) = self.vk.fences.get_mut(i).and_then(|x| x.as_mut()) {
                    f.borrow_mut().0 = true;
                }
            }
        }
    }

    fn vk_submit2(&mut self, a: [u64; 4], mut w: Option<&mut Win32k>) -> Ret {
        // (queue, submitCount, pSubmits, fence)
        let count = a[1] as u32;
        let submits = a[2];
        let fence = a[3];
        self.vk_sync_all_mapped();
        for i in 0..count as u64 {
            let s = submits + i * 64;
            let wn = self.g32(s, 20);
            let wp = self.g64(s, 24);
            for k in 0..wn as u64 {
                let si = wp + k * 48;
                let sem = self.g64(si, 16);
                self.vk_signal_sem(sem, 0);
            }
            let cn = self.g32(s, 32);
            let cp = self.g64(s, 40);
            let mut cbs = Vec::new();
            for k in 0..cn as u64 {
                cbs.push(self.g64(cp + k * 32, 16));
            }
            self.vk_run_cmdbufs(&cbs, w.as_deref_mut());
            let sn = self.g32(s, 48);
            let sp = self.g64(s, 56);
            for k in 0..sn as u64 {
                let si = sp + k * 48;
                let sem = self.g64(si, 16);
                let sem_val = self.g64(sp + k * 48, 24);
                self.vk_set_sem_value(sem, sem_val);
            }
        }
        self.vk_sync_all_mapped_to_guest();
        self.vk_signal_fence(fence);
        res(OK)
    }

    /// Push device-side writes back into every mapped guest VA. Paired with the
    /// pre-exec guest->host sync in submit: without it, the next submit's
    /// guest->host copy would clobber device-written bytes in a still-mapped
    /// memory whose VA snapshot predates the write (e.g. an image memory filled
    /// by vkCmdCopyBufferToImage, then drawn from in a later submit).
    fn vk_sync_all_mapped_to_guest(&mut self) {
        let idxs: Vec<usize> = self
            .vk
            .memories
            .iter()
            .enumerate()
            .filter_map(|(i, m)| m.as_ref().and_then(|_| Some(i)))
            .collect();
        for i in idxs {
            self.vk_sync_memory(i, false);
        }
    }

    fn vk_sync_all_mapped(&mut self) {
        let idxs: Vec<usize> = self
            .vk
            .memories
            .iter()
            .enumerate()
            .filter_map(|(i, m)| m.as_ref().and_then(|_| Some(i)))
            .collect();
        for i in idxs {
            self.vk_sync_memory(i, true);
        }
    }

    fn vk_run_cmdbufs(&mut self, handles: &[u64], w: Option<&mut Win32k>) {
        let mut all: Vec<Cmd> = Vec::new();
        for h in handles {
            if let Some(i) = dec(*h, B_CMDBUF) {
                if let Some(c) = self.vk.cmdbufs.get(i).and_then(|x| x.as_ref()) {
                    all.extend(c.cmds.iter().cloned());
                }
            }
        }
        let mut ctx = ExecCtx::default();
        let mut w = w;
        self.vk_exec(&all, &mut ctx, &mut w);
    }
}

/// Everything a draw/dispatch needs from descriptor sets + push constants, resolved once
/// per draw: buffer snapshots, textures/samplers for the SPIR-V interpreter, and the
/// writeback lists that flow storage-buffer/image writes back afterwards.
#[derive(Clone, Default)]
struct BuiltExternals {
    buffers: Rc<BTreeMap<u32, MemCell>>,
    buf_wb: Vec<(usize, u64, MemCell, usize, usize)>,
    textures: Rc<BTreeMap<u32, Rc<crate::spirv::Texture>>>,
    samplers: Rc<BTreeMap<u32, crate::spirv::SamplerParams>>,
    img_wb: Vec<(usize, MemCell)>,
    texel_wb: Vec<(usize, u64, MemCell)>,
    phys: Rc<BTreeMap<u64, MemCell>>,
    accels: Rc<BTreeMap<u32, Rc<crate::spirv::AccelData>>>,
}

#[derive(Default)]
struct TfState {
    bufs: BTreeMap<u32, (u64, u64, u64)>,
    active: bool,
    index: u32,
}

struct ExecCtx {
    pipe: Option<PipeSnap>,
    vbufs: BTreeMap<u32, (u64, u64)>,
    ibuf: Option<(u64, u64, u32)>,
    sets: BTreeMap<u32, u64>,
    push: Vec<u8>,
    viewport: Option<[f32; 6]>,
    scissor: Option<(i32, i32, u32, u32)>,
    targets: Vec<usize>,
    depth_target: Option<usize>,
    area: (i32, i32, u32, u32),
    subpass: usize,
    rp_atts: Vec<Attach>,
    rp_subs: Vec<Subpass>,
    fb_views: Vec<usize>,
    clears: Vec<[u32; 4]>,
    resolves: Vec<Option<usize>>,
    depth_resolve: Option<(usize, u32)>,
    stencil_ref_front: u32,
    stencil_ref_back: u32,
    stencil_cmp_mask_front: u32,
    stencil_cmp_mask_back: u32,
    stencil_write_mask_front: u32,
    stencil_write_mask_back: u32,
    line_width_dyn: Option<f32>,
    /// Reusable interpreter scratch shared across vertex/fragment invocations of a submit.
    scratch: core::cell::RefCell<crate::spirv::Scratch>,
    /// Active occlusion query (pool idx, query id) counting passing samples.
    occ: Option<(usize, u32)>,
    /// Input-attachment textures for the current subpass, by input slot.
    input_textures: BTreeMap<u32, Rc<crate::spirv::Texture>>,
    /// Views to render for the current subpass (multiview); [0] when not multiview.
    mv_views: Vec<u32>,
    view_index: u32,
    mv_depth: u32,
    /// Transform-feedback capture state (bound buffers + active/vertex counter).
    tf: core::cell::RefCell<TfState>,
    /// Conditional rendering gate: when true, draw commands are skipped.
    cond_skip: bool,
}

impl Default for ExecCtx {
    fn default() -> ExecCtx {
        ExecCtx {
            pipe: None,
            vbufs: BTreeMap::new(),
            ibuf: None,
            sets: BTreeMap::new(),
            push: Vec::new(),
            viewport: None,
            scissor: None,
            targets: Vec::new(),
            depth_target: None,
            area: (0, 0, 0, 0),
            subpass: 0,
            rp_atts: Vec::new(),
            rp_subs: Vec::new(),
            fb_views: Vec::new(),
            clears: Vec::new(),
            resolves: Vec::new(),
            depth_resolve: None,
            stencil_ref_front: 0,
            stencil_ref_back: 0,
            stencil_cmp_mask_front: 0xff,
            stencil_cmp_mask_back: 0xff,
            stencil_write_mask_front: 0xff,
            stencil_write_mask_back: 0xff,
            line_width_dyn: None,
            scratch: core::cell::RefCell::new(crate::spirv::Scratch::default()),
            occ: None,
            input_textures: BTreeMap::new(),
            mv_views: alloc::vec![0],
            view_index: 0,
            mv_depth: 0,
            tf: core::cell::RefCell::new(TfState::default()),
            cond_skip: false,
        }
    }
}

#[derive(Clone)]
struct PVtx {
    pos: [f32; 4],
    point_size: f32,
    vary: BTreeMap<u32, Vec<f32>>,
    invw: f32,
}

impl Process {
    fn vk_exec(&mut self, cmds: &[Cmd], ctx: &mut ExecCtx, _w: &mut Option<&mut Win32k>) {
        for cmd in cmds {
            let is_draw = matches!(cmd, Cmd::Draw { .. } | Cmd::DrawIndexed { .. } | Cmd::DrawIndirect { .. } | Cmd::DrawIndirectCount { .. } | Cmd::DrawMesh { .. } | Cmd::DrawMeshIndirect { .. } | Cmd::DrawMeshIndirectCount { .. } | Cmd::TraceRays { .. } | Cmd::TraceRaysIndirect { .. });
            if ctx.cond_skip && is_draw {
                continue;
            }
            if ctx.mv_depth == 0 && ctx.mv_views.len() > 1 && is_draw {
                for v in ctx.mv_views.clone() {
                    ctx.view_index = v;
                    ctx.mv_depth += 1;
                    self.vk_exec(&[cmd.clone()], ctx, _w);
                    ctx.mv_depth -= 1;
                }
                ctx.view_index = 0;
                continue;
            }
            match cmd {
                Cmd::BeginPass {
                    rp,
                    fb,
                    area,
                    clears,
                } => {
                    self.vk_begin_pass(*rp, *fb, *area, clears, ctx);
                }
                Cmd::BeginRendering {
                    area,
                    colors,
                    depth,
                    stencil,
                } => {
                    ctx.area = *area;
                    ctx.rp_subs.clear();
                    ctx.rp_atts.clear();
                    ctx.targets.clear();
                    ctx.resolves.clear();
                    ctx.depth_target = None;
                    ctx.depth_resolve = None;
                    for (view_h, load, _store, clear, resolve_h, _mode) in colors {
                        if let Some(ii) = dec(*view_h, B_VIEW)
                            .and_then(|vi| self.vk.views.get(vi).and_then(|v| *v))
                            .map(|(i, _, _)| i)
                        {
                            if *load == 1 {
                                self.vk_clear_image(ii, clear);
                            }
                            ctx.targets.push(ii);
                            let res = if *resolve_h != 0 {
                                self.vk_view_image(*resolve_h)
                            } else {
                                None
                            };
                            ctx.resolves.push(res);
                        }
                    }
                    if let Some((view_h, load, _store, cz, resolve_h, mode)) = depth {
                        if let Some(ii) = dec(*view_h, B_VIEW)
                            .and_then(|vi| self.vk.views.get(vi).and_then(|v| *v))
                            .map(|(i, _, _)| i)
                        {
                            if *load == 1 {
                                self.vk_clear_depth(ii, *cz);
                            }
                            ctx.depth_target = Some(ii);
                            if *resolve_h != 0 {
                                ctx.depth_resolve =
                                    self.vk_view_image(*resolve_h).map(|ri| (ri, *mode));
                            }
                        }
                    }
                    if let Some((view_h, load, _store, sbits)) = stencil {
                        if let Some(ii) = dec(*view_h, B_VIEW)
                            .and_then(|vi| self.vk.views.get(vi).and_then(|v| *v))
                            .map(|(i, _, _)| i)
                        {
                            if *load == 1 {
                                let st = self.vk.img_stencil_mut(ii);
                                st.fill(*sbits as u8);
                            }
                            if ctx.depth_target.is_none() {
                                ctx.depth_target = Some(ii);
                            }
                        }
                    }
                }
                Cmd::EndPass => {
                    self.vk_resolve_pass(ctx);
                    ctx.targets.clear();
                    ctx.resolves.clear();
                    ctx.depth_target = None;
                    ctx.depth_resolve = None;
                    ctx.rp_subs.clear();
                    ctx.rp_atts.clear();
                    ctx.subpass = 0;
                }
                Cmd::SetEvent(h) => self.vk_set_event(*h, true),
                Cmd::ResetEvent(h) => self.vk_set_event(*h, false),
                Cmd::PushDescriptor { set, writes, count } => {
                    let idx = match ctx.sets.get(set) {
                        Some(h) => dec(*h, B_DS).unwrap_or(usize::MAX),
                        None => {
                            let i = push_new(&mut self.vk.dsets, DescSet::default());
                            ctx.sets.insert(*set, enc(B_DS, i));
                            i
                        }
                    };
                    if idx != usize::MAX {
                        self.vk_apply_writes(*writes, *count, Some(idx));
                    }
                }
                Cmd::BindTF { entries } => {
                    let mut tf = ctx.tf.borrow_mut();
                    for &(b, buf, off, size) in entries {
                        tf.bufs.insert(b, (buf, off, size));
                    }
                }
                Cmd::BeginTF => {
                    let mut tf = ctx.tf.borrow_mut();
                    tf.active = true;
                    tf.index = 0;
                }
                Cmd::EndTF => {
                    ctx.tf.borrow_mut().active = false;
                }
                Cmd::BeginConditionalRendering { buf, off } => {
                    let cond = dec(*buf, B_BUF).map_or(true, |bi| {
                        let data = self.vk.buf_data(bi);
                        let o = *off as usize;
                        let v = u32::from_le_bytes([
                            *data.get(o).unwrap_or(&0),
                            *data.get(o + 1).unwrap_or(&0),
                            *data.get(o + 2).unwrap_or(&0),
                            *data.get(o + 3).unwrap_or(&0),
                        ]);
                        v == 0
                    });
                    ctx.cond_skip = cond;
                }
                Cmd::EndConditionalRendering => {
                    ctx.cond_skip = false;
                }
                Cmd::BlitImage { src, dst, regions, filter } => {
                    self.vk_blit(*src, *dst, regions, *filter);
                }
                Cmd::ResolveImage { src, dst, regions } => {
                    self.vk_resolve(*src, *dst, regions);
                }
                Cmd::NextSubpass => {
                    self.vk_resolve_pass(ctx);
                    ctx.subpass += 1;
                    self.vk_begin_subpass(ctx, false);
                }
                Cmd::SetStencilRef { face, reference } => {
                    if face & 1 != 0 {
                        ctx.stencil_ref_front = *reference;
                    }
                    if face & 2 != 0 {
                        ctx.stencil_ref_back = *reference;
                    }
                }
                Cmd::SetStencilCmpMask { face, mask } => {
                    if face & 1 != 0 {
                        ctx.stencil_cmp_mask_front = *mask;
                    }
                    if face & 2 != 0 {
                        ctx.stencil_cmp_mask_back = *mask;
                    }
                }
                Cmd::SetStencilWriteMask { face, mask } => {
                    if face & 1 != 0 {
                        ctx.stencil_write_mask_front = *mask;
                    }
                    if face & 2 != 0 {
                        ctx.stencil_write_mask_back = *mask;
                    }
                }
                Cmd::BuildAS { items } => {
                    for &(info, range_ptr) in items {
                        self.vk_build_as(info, range_ptr);
                    }
                }
                Cmd::TraceRays {
                    raygen,
                    miss,
                    hit,
                    callable,
                    w,
                    h,
                    d,
                } => {
                    self.vk_trace_rays(*raygen, *miss, *hit, *callable, *w, *h, *d, ctx);
                }
                Cmd::TraceRaysIndirect {
                    raygen,
                    miss,
                    hit,
                    callable,
                    buf,
                    off,
                } => {
                    let (mut w, mut h, mut d) = (0u32, 0u32, 0u32);
                    // `buf` is a device address (or, from older internal callers, an
                    // encoded buffer handle with `off`).
                    let indirect_addr = if dec(*buf, B_BUF).is_some() {
                        self.vk
                            .buffers
                            .get(dec(*buf, B_BUF).unwrap())
                            .and_then(|b| b.as_ref())
                            .map_or(0, |_| buf_addr(dec(*buf, B_BUF).unwrap()))
                            + off
                    } else {
                        *buf + off
                    };
                    {
                        let data = self.resolve_addr_bytes(indirect_addr, 12);
                        let rd = |o: usize| -> u32 {
                            let mut b = [0u8; 4];
                            for k in 0..4 {
                                b[k] = *data.get(o + k).unwrap_or(&0);
                            }
                            u32::from_le_bytes(b)
                        };
                        w = rd(0);
                        h = rd(4);
                        d = rd(8);
                    }
                    self.vk_trace_rays(*raygen, *miss, *hit, *callable, w, h, d, ctx);
                }
                Cmd::DrawMesh { x, y, z } => {
                    self.vk_draw_mesh_counts(*x, *y, *z, ctx);
                }
                Cmd::DrawMeshIndirect {
                    buf,
                    off,
                    count,
                    stride,
                } => {
                    self.vk_draw_mesh_indirect(*buf, *off, *count, *stride, ctx);
                }
                Cmd::DrawMeshIndirectCount {
                    buf,
                    off,
                    count_buf,
                    count_off,
                    max_count,
                    stride,
                } => {
                    self.vk_draw_mesh_indirect_count(
                        *buf, *off, *count_buf, *count_off, *max_count, *stride, ctx,
                    );
                }
                Cmd::BindPipeline(h) => {
                    ctx.pipe = dec(*h, B_PIPE)
                        .and_then(|i| self.vk.pipelines.get(i).and_then(|p| p.clone()));
                    if let Some(p) = &ctx.pipe {
                        ctx.stencil_ref_front = p.st_ref_front;
                        ctx.stencil_ref_back = p.st_ref_back;
                        ctx.stencil_cmp_mask_front = p.st_cmp_mask_front;
                        ctx.stencil_cmp_mask_back = p.st_cmp_mask_back;
                        ctx.stencil_write_mask_front = p.st_write_mask_front;
                        ctx.stencil_write_mask_back = p.st_write_mask_back;
                    }
                }
                Cmd::BindDesc { first, sets } => {
                    for (k, s) in sets.iter().enumerate() {
                        ctx.sets.insert(first + k as u32, *s);
                    }
                }
                Cmd::Push { off, data } => {
                    if ctx.push.len() < (*off as usize) + data.len() {
                        ctx.push.resize((*off as usize) + data.len(), 0);
                    }
                    ctx.push[*off as usize..*off as usize + data.len()].copy_from_slice(data);
                }
                Cmd::BindVertex { first, bufs } => {
                    for (k, (b, o)) in bufs.iter().enumerate() {
                        ctx.vbufs.insert(first + k as u32, (*b, *o));
                    }
                }
                Cmd::BindIndex { buf, off, itype } => {
                    ctx.ibuf = Some((*buf, *off, *itype));
                }
                Cmd::Viewport(v) => ctx.viewport = Some(*v),
                Cmd::Scissor(x, y, w2, h2) => ctx.scissor = Some((*x, *y, *w2, *h2)),
                Cmd::SetLineWidth(w) => {
                    ctx.line_width_dyn = Some(*w);
                }
                Cmd::Draw {
                    count,
                    instances,
                    first_vertex,
                    first_instance,
                } => {
                    let idxs: Vec<u32> = (0..*count).map(|i| first_vertex + i).collect();
                    self.vk_draw_indexed(&idxs, *instances, 0, *first_instance, ctx);
                }
                Cmd::DrawIndexed {
                    count,
                    instances,
                    first_index,
                    vertex_offset,
                    first_instance,
                } => {
                    let idxs = self.vk_read_indices(*count, *first_index, ctx);
                    let idxs: Vec<u32> = idxs
                        .iter()
                        .map(|i| (*i as i32 + vertex_offset) as u32)
                        .collect();
                    self.vk_draw_indexed(
                        &idxs,
                        *instances,
                        *vertex_offset as i32,
                        *first_instance,
                        ctx,
                    );
                }
                Cmd::DrawIndirect {
                    buf,
                    off,
                    count,
                    stride,
                    indexed,
                } => {
                    let bi = dec(*buf, B_BUF).unwrap_or(usize::MAX);
                    if bi != usize::MAX {
                        let data = self.vk.buf_data(bi).to_vec();
                        let esz = if *indexed { 20usize } else { 16usize };
                        let st = if *stride > 0 { *stride as usize } else { esz };
                        let rd = |o: usize| -> u32 {
                            let mut b = [0u8; 4];
                            for k in 0..4 {
                                b[k] = *data.get(o + k).unwrap_or(&0);
                            }
                            u32::from_le_bytes(b)
                        };
                        for n in 0..*count as usize {
                            let base = *off as usize + n * st;
                            let vc = rd(base);
                            let ic = rd(base + 4);
                            let fv = rd(base + 8);
                            let fi = if *indexed { rd(base + 16) } else { 0 };
                            if *indexed {
                                let idxs = self.vk_read_indices_indirect(vc, fv, ctx);
                                self.vk_draw_indexed(&idxs, ic.max(1), 0, fi, ctx);
                            } else {
                                let idxs: Vec<u32> = (0..vc).map(|i| fv + i).collect();
                                self.vk_draw_indexed(&idxs, ic.max(1), 0, fi, ctx);
                            }
                        }
                    }
                }
                Cmd::DrawIndirectCount {
                    buf,
                    off,
                    count_buf,
                    count_off,
                    max_count,
                    stride,
                    indexed,
                } => {
                    let cbi = dec(*count_buf, B_BUF).unwrap_or(usize::MAX);
                    let bi = dec(*buf, B_BUF).unwrap_or(usize::MAX);
                    if cbi != usize::MAX && bi != usize::MAX {
                        let cnt_data = self.vk.buf_data(cbi).to_vec();
                        let co = *count_off as usize;
                        let mut cb4 = [0u8; 4];
                        for k in 0..4 {
                            cb4[k] = *cnt_data.get(co + k).unwrap_or(&0);
                        }
                        let dcnt = (u32::from_le_bytes(cb4)).min(*max_count);
                        let data = self.vk.buf_data(bi).to_vec();
                        let esz = if *indexed { 20usize } else { 16usize };
                        let st = if *stride > 0 { *stride as usize } else { esz };
                        let rd = |o: usize| -> u32 {
                            let mut b = [0u8; 4];
                            for k in 0..4 {
                                b[k] = *data.get(o + k).unwrap_or(&0);
                            }
                            u32::from_le_bytes(b)
                        };
                        for n in 0..dcnt as usize {
                            let base = *off as usize + n * st;
                            let vc = rd(base);
                            let ic = rd(base + 4);
                            let fv = rd(base + 8);
                            let fi = if *indexed { rd(base + 16) } else { 0 };
                            if *indexed {
                                let idxs = self.vk_read_indices_indirect(vc, fv, ctx);
                                self.vk_draw_indexed(&idxs, ic.max(1), 0, fi, ctx);
                            } else {
                                let idxs: Vec<u32> = (0..vc).map(|i| fv + i).collect();
                                self.vk_draw_indexed(&idxs, ic.max(1), 0, fi, ctx);
                            }
                        }
                    }
                }
                Cmd::Dispatch(x, y, z) => self.vk_dispatch(*x, *y, *z, ctx),
                Cmd::DispatchIndirect { buf, off } => {
                    let bi = dec(*buf, B_BUF).unwrap_or(usize::MAX);
                    if bi != usize::MAX {
                        let data = self.vk.buf_data(bi);
                        let o = *off as usize;
                        let rd = |k: usize| -> u32 {
                            u32::from_le_bytes([
                                *data.get(o + k * 4).unwrap_or(&0),
                                *data.get(o + k * 4 + 1).unwrap_or(&0),
                                *data.get(o + k * 4 + 2).unwrap_or(&0),
                                *data.get(o + k * 4 + 3).unwrap_or(&0),
                            ])
                        };
                        let (gx, gy, gz) = (rd(0), rd(1), rd(2));
                        self.vk_dispatch(gx, gy, gz, ctx);
                    }
                }
                Cmd::CopyBuffer { src, dst, regions } => {
                    let si = dec(*src, B_BUF).unwrap_or(usize::MAX);
                    let di = dec(*dst, B_BUF).unwrap_or(usize::MAX);
                    if si != usize::MAX && di != usize::MAX {
                        for &(so, doff, sz) in regions {
                            let sdata = self.vk.buf_data(si).to_vec();
                            let (cell, lo, hi) = self.vk.buf_cell(di);
                            let mut guard = cell.borrow_mut();
                            let d = &mut guard[lo..hi];
                            let lo = doff as usize;
                            let n = (sz as usize)
                                .min(sdata.len().saturating_sub(so as usize))
                                .min(d.len().saturating_sub(lo));
                            if lo < d.len() && (so as usize) < sdata.len() {
                                d[lo..lo + n].copy_from_slice(&sdata[so as usize..so as usize + n]);
                            }
                        }
                    }
                }
                Cmd::CopyBufferImage { src, dst, regions } => {
                    let si = dec(*src, B_BUF).unwrap_or(usize::MAX);
                    let di = dec(*dst, B_IMG).unwrap_or(usize::MAX);
                    if si != usize::MAX && di != usize::MAX {
                        let sdata = self.vk.buf_data(si).to_vec();
                        self.vk_copy_buf_image(&sdata, di, regions, true);
                    }
                }
                Cmd::CopyImageBuffer { src, dst, regions } => {
                    let si = dec(*src, B_IMG).unwrap_or(usize::MAX);
                    let di = dec(*dst, B_BUF).unwrap_or(usize::MAX);
                    if si != usize::MAX && di != usize::MAX {
                        let sdata = self.vk.img_data(si).to_vec();
                        let (iw, ih, fmt, ssamples, ilayers) = {
                            let im = self.vk.images[si].as_ref().unwrap();
                            (
                                im.w,
                                im.h,
                                im.format,
                                im.samples.max(1) as usize,
                                im.layers.max(1),
                            )
                        };
                        let bpp = format_bpp(fmt);
                        let (cell, lo, hi) = self.vk.buf_cell(di);
                        let mut guard = cell.borrow_mut();
                        let d = &mut guard[lo..hi];
                        for &(boff, row_len, _img_h, ox, oy, w2, h2, mip, base_layer, layer_count) in regions {
                            let lw = (iw >> mip).max(1) as usize;
                            let lh = (ih >> mip).max(1) as usize;
                            let bw = (if row_len > 0 { row_len } else { w2 * ssamples as u32 }) as usize;
                            let level_base =
                                image_level_offset(iw, ih, fmt, mip, ilayers, ssamples as u32);
                            let layer_bytes = lw * lh * ssamples * bpp;
                            for li in 0..layer_count.max(1) {
                                let src_base = level_base
                                    + (base_layer + li) as usize * layer_bytes;
                                let dst_base = boff as usize
                                    + li as usize * bw * bpp * h2 as usize;
                                for row in 0..h2 as usize {
                                    let srow = src_base
                                        + (((oy.max(0) as usize) + row) * lw
                                            + ox.max(0) as usize)
                                            * ssamples
                                            * bpp;
                                    let drow = dst_base + row * bw * bpp;
                                    let n = (w2 as usize * ssamples * bpp)
                                        .min(sdata.len().saturating_sub(srow))
                                        .min(d.len().saturating_sub(drow));
                                    if drow < d.len() && srow + n <= sdata.len() {
                                        d[drow..drow + n]
                                            .copy_from_slice(&sdata[srow..srow + n]);
                                    }
                                }
                            }
                        }
                    }
                }
                Cmd::CopyImage { src, dst, regions } => {
                    let si = dec(*src, B_IMG).unwrap_or(usize::MAX);
                    let di = dec(*dst, B_IMG).unwrap_or(usize::MAX);
                    if si != usize::MAX && di != usize::MAX {
                        let sdata = self.vk.img_data(si).to_vec();
                        let (sw, fmt) = {
                            let im = self.vk.images[si].as_ref().unwrap();
                            (im.w, im.format)
                        };
                        let bpp = format_bpp(fmt);
                        let dw = self.vk.images[di].as_ref().map_or(sw, |x| x.w) as usize;
                        let (cell, lo, hi) = self.vk.img_cell(di);
                        let mut guard = cell.borrow_mut();
                        let d = &mut guard[lo..hi];
                        for &(sx, sy, w2, h2, dx, dy, _, _) in regions {
                            for row in 0..h2 as usize {
                                let srow = ((sy as usize) + row) * sw as usize + sx as usize;
                                let drow = ((dy as usize) + row) * dw + dx as usize;
                                let n = (w2 as usize * bpp)
                                    .min(sdata.len().saturating_sub(srow * bpp))
                                    .min(d.len().saturating_sub(drow * bpp));
                                if srow * bpp + n <= sdata.len() && drow * bpp + n <= d.len() {
                                    d[drow * bpp..drow * bpp + n]
                                        .copy_from_slice(&sdata[srow * bpp..srow * bpp + n]);
                                }
                            }
                        }
                    }
                }
                Cmd::FillBuffer {
                    buf,
                    off,
                    size,
                    data,
                } => {
                    let bi = dec(*buf, B_BUF).unwrap_or(usize::MAX);
                    if bi != usize::MAX {
                        let (cell, lo, hi) = self.vk.buf_cell(bi);
                        let mut guard = cell.borrow_mut();
                        let d = &mut guard[lo..hi];
                        let mut p = *off as usize;
                        let end = ((*off + size) as usize).min(d.len());
                        let pat = data.to_le_bytes();
                        let mut k = 0usize;
                        while p < end {
                            d[p] = pat[k % 4];
                            p += 1;
                            k += 1;
                        }
                    }
                }
                Cmd::ClearImage { img, color } => {
                    if let Some(ii) = dec(*img, B_IMG) {
                        self.vk_clear_image_ii(ii, color);
                    }
                }
                Cmd::ExecuteCommands(bufs) => {
                    let mut sub: Vec<Cmd> = Vec::new();
                    for h in bufs {
                        if let Some(i) = dec(*h, B_CMDBUF) {
                            if let Some(c) = self.vk.cmdbufs.get(i).and_then(|x| x.as_ref()) {
                                sub.extend(c.cmds.iter().cloned());
                            }
                        }
                    }
                    self.vk_exec(&sub, ctx, _w);
                }
                Cmd::WriteTimestamp { pool, id } => {
                    self.vk.timestamps += 1;
                    let t = self.vk.timestamps;
                    if let Some(pi) = dec(*pool, B_QUERY) {
                        if let Some(q) = self.vk.queries.get_mut(pi).and_then(|x| x.as_mut()) {
                            if (*id as usize) < q.results.len() {
                                q.results[*id as usize] = t * 1000;
                            }
                        }
                    }
                }
                Cmd::BeginQuery { pool, id } => {
                    if let Some(pi) = dec(*pool, B_QUERY) {
                        let is_occ = self
                            .vk
                            .queries
                            .get(pi)
                            .and_then(|q| q.as_ref())
                            .map_or(false, |q| q.qtype == 0);
                        if is_occ {
                            if let Some(q) = self.vk.queries.get_mut(pi).and_then(|x| x.as_mut()) {
                                if (*id as usize) < q.results.len() {
                                    q.results[*id as usize] = 0;
                                }
                            }
                            ctx.occ = Some((pi, *id));
                        }
                    }
                }
                Cmd::EndQuery { pool, id } => {
                    if let Some(pi) = dec(*pool, B_QUERY) {
                        if ctx.occ == Some((pi, *id)) {
                            ctx.occ = None;
                        }
                    }
                }
                Cmd::ResetQueries { pool, first, count } => {
                    if let Some(pi) = dec(*pool, B_QUERY) {
                        if let Some(q) = self.vk.queries.get_mut(pi).and_then(|x| x.as_mut()) {
                            for i in *first..*first + *count {
                                if (i as usize) < q.results.len() {
                                    q.results[i as usize] = 0;
                                }
                            }
                        }
                    }
                }
                Cmd::CopyQueries {
                    pool,
                    first,
                    count,
                    buf,
                    off,
                    stride,
                } => {
                    let bi = dec(*buf, B_BUF).unwrap_or(usize::MAX);
                    if bi != usize::MAX {
                        let mut vals = Vec::new();
                        for i in *first..*first + *count {
                            vals.push(
                                self.vk
                                    .queries
                                    .get(dec(*pool, B_QUERY).unwrap_or(0))
                                    .and_then(|q| q.as_ref())
                                    .and_then(|q| q.results.get(i as usize))
                                    .copied()
                                    .unwrap_or(0),
                            );
                        }
                        let (cell, lo, hi) = self.vk.buf_cell(bi);
                        let mut guard = cell.borrow_mut();
                        let d = &mut guard[lo..hi];
                        for (i, v) in vals.iter().enumerate() {
                            let p = *off as usize + i * (*stride).max(8) as usize;
                            if p + 8 <= d.len() {
                                d[p..p + 8].copy_from_slice(&v.to_le_bytes());
                            }
                        }
                    }
                }
            }
        }
    }

    fn vk_clear_image(&mut self, ii: usize, clear: &[u32; 4]) {
        self.vk_clear_image_ii(ii, clear);
    }
    fn vk_clear_image_ii(&mut self, ii: usize, clear: &[u32; 4]) {
        let (w, h, fmt) = match self.vk.images.get(ii).and_then(|x| x.as_ref()) {
            Some(im) => (im.w, im.h, im.format),
            None => return,
        };
        let c = [
            f32::from_bits(clear[0]),
            f32::from_bits(clear[1]),
            f32::from_bits(clear[2]),
            f32::from_bits(clear[3]),
        ];
        let _ = (w, h);
        let (cell, lo, hi) = self.vk.img_cell(ii);
        let mut guard = cell.borrow_mut();
        let d = &mut guard[lo..hi];
        // Every storage slot (levels x layers x samples), not just base pixels.
        let slots = d.len() / format_bpp(fmt).max(1);
        if is_depth(fmt) {
            for px in 0..slots {
                depth_write(d, px, fmt, c[0]);
            }
        } else {
            for px in 0..slots {
                write_color(d, px, fmt, c);
            }
        }
    }
    fn vk_clear_depth(&mut self, ii: usize, z: f32) {
        let fmt = match self.vk.images.get(ii).and_then(|x| x.as_ref()) {
            Some(im) => im.format,
            None => return,
        };
        let (cell, lo, hi) = self.vk.img_cell(ii);
        let mut guard = cell.borrow_mut();
        let d = &mut guard[lo..hi];
        let slots = d.len() / format_bpp(fmt).max(1);
        for px in 0..slots {
            depth_write(d, px, fmt, z);
        }
    }

    fn vk_view_image(&self, view_h: u64) -> Option<usize> {
        dec(view_h, B_VIEW)
            .and_then(|vi| self.vk.views.get(vi).and_then(|v| *v))
            .map(|(i, _, _)| i)
    }

    fn resolve_addr_bytes(&mut self, addr: u64, len: usize) -> Vec<u8> {
        if addr == 0 {
            return alloc::vec![0u8; len];
        }
        for (idx, q) in self.vk.addr_queried.iter().enumerate() {
            if !*q {
                continue;
            }
            let base = buf_addr(idx);
            let bsize = self
                .vk
                .buffers
                .get(idx)
                .and_then(|b| b.as_ref())
                .map_or(0, |b| b.size);
            if addr >= base && (addr - base) < bsize {
                let data = self.vk.buf_data(idx);
                let lo = (addr - base) as usize;
                let mut out = alloc::vec![0u8; len];
                let n = (len).min(data.len().saturating_sub(lo));
                if lo < data.len() {
                    out[..n].copy_from_slice(&data[lo..lo + n]);
                }
                return out;
            }
        }
        self.mem
            .read_vec(addr, len)
            .unwrap_or_else(|_| alloc::vec![0u8; len])
    }

    fn vk_as_by_addr(&self, addr: u64) -> Option<usize> {
        self.vk
            .accels
            .iter()
            .position(|o| o.as_ref().map_or(false, |a| a.addr == addr))
    }

    fn vk_build_as(&mut self, info: u64, range_ptr: u64) {
        let ty = self.g32(info, 16);
        let dst_idx = dec(self.g64(info, 40), B_AS).unwrap_or(usize::MAX);
        if dst_idx == usize::MAX {
            return;
        }
        let geom_count = self.g32(info, 48).max(1);
        let p_geoms = self.g64(info, 56);
        let pp_geoms = self.g64(info, 64);
        let ident: [f32; 12] = [1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0];
        let mut out_tris: Vec<crate::spirv::RTri> = Vec::new();
        let mut out_aabbs: Vec<crate::spirv::RAabb> = Vec::new();
        for gi in 0..geom_count as u64 {
            let geom = if pp_geoms != 0 {
                self.mem.read_u64(pp_geoms + gi * 8).unwrap_or(0)
            } else {
                p_geoms + gi * 96
            };
            if geom == 0 {
                continue;
            }
            let gtype = self.g32(geom, 16);
            let gflags = self.g32(geom, 88);
            let (prim_count, prim_off, first_vertex) = if range_ptr != 0 {
                (
                    self.g32(range_ptr + gi * 16, 0),
                    self.g32(range_ptr + gi * 16 + 4, 4),
                    self.g32(range_ptr + gi * 16 + 8, 8),
                )
            } else {
                (0xffff_ffff, 0, 0)
            };
            let opaque = gflags & 0x1 != 0;
            match gtype {
                0 => {
                    // Triangles (data inline at geom+24)
                    let vfmt = self.g32(geom, 40);
                    let vaddr = self.g64(geom, 48);
                    let vstride = self.g32(geom, 56) as usize;
                    let max_vertex = self.g32(geom, 64);
                    let itype = self.g32(geom, 68);
                    let iaddr = self.g64(geom, 72);
                    let taddr = self.g64(geom, 80);
                    let xform: [f32; 12] = if taddr != 0 {
                        let b = self.resolve_addr_bytes(taddr, 48);
                        let mut m = ident;
                        for i in 0..12 {
                            m[i] = f32::from_bits(u32::from_le_bytes([
                                b[i * 4],
                                b[i * 4 + 1],
                                b[i * 4 + 2],
                                b[i * 4 + 3],
                            ]));
                        }
                        m
                    } else {
                        ident
                    };
                    let total_verts = if prim_count == 0xffff_ffff {
                        // derive from maxVertex/indices
                        if itype == 1000165000 || iaddr == 0 {
                            ((max_vertex - first_vertex + 1) / 3).max(0)
                        } else {
                            ((max_vertex - first_vertex + 1) / 3).max(0)
                        }
                    } else {
                        prim_count
                    };
                    let stride = if vstride == 0 {
                        format_bpp(vfmt)
                    } else {
                        vstride
                    };
                    let need_v = ((first_vertex + total_verts * 3).max(max_vertex + 1) as usize)
                        * stride.max(1);
                    let vbytes = self.resolve_addr_bytes(vaddr, need_v.min(1 << 24));
                    let read_vert = |vi: u32| -> [f32; 3] {
                        let off = vi as usize * stride;
                        let vals = decode_attr(&vbytes, off, vfmt);
                        let g = |i: usize| vals.get(i).map_or(0.0, |s| s.f());
                        let p = [g(0), g(1), g(2)];
                        crate::spirv::xform3(&xform, p, false)
                    };
                    let indexed = itype != 1000165000 && iaddr != 0;
                    let ibytes = if indexed {
                        let isz = if itype == 1 { 4 } else { 2 };
                        self.resolve_addr_bytes(
                            iaddr,
                            (total_verts as usize * 3 + prim_off as usize) * isz + 16,
                        )
                    } else {
                        Vec::new()
                    };
                    let read_idx = |n: u32| -> u32 {
                        if itype == 1 {
                            let o = n as usize * 4;
                            u32::from_le_bytes([
                                *ibytes.get(o).unwrap_or(&0),
                                *ibytes.get(o + 1).unwrap_or(&0),
                                *ibytes.get(o + 2).unwrap_or(&0),
                                *ibytes.get(o + 3).unwrap_or(&0),
                            ])
                        } else {
                            let o = n as usize * 2;
                            u16::from_le_bytes([
                                *ibytes.get(o).unwrap_or(&0),
                                *ibytes.get(o + 1).unwrap_or(&0),
                            ]) as u32
                        }
                    };
                    for pi in 0..total_verts {
                        let vs: [[f32; 3]; 3] = if indexed {
                            let base = prim_off * 3 + pi * 3;
                            [
                                read_vert(read_idx(base)),
                                read_vert(read_idx(base + 1)),
                                read_vert(read_idx(base + 2)),
                            ]
                        } else {
                            let base = first_vertex + (prim_off + pi) * 3;
                            [read_vert(base), read_vert(base + 1), read_vert(base + 2)]
                        };
                        let w2o = invert_affine(&xform);
                        out_tris.push(crate::spirv::RTri {
                            v: vs,
                            prim: prim_off + pi,
                            geom: gi as u32,
                            opaque,
                            custom: 0,
                            inst_id: 0,
                            sbt: gi as u32,
                            mask: 0xff,
                            flags: 0,
                            o2w: xform,
                            w2o,
                        });
                    }
                }
                1 => {
                    // AABBs (data inline at geom+24): data@+16 stride@+24
                    let aaddr = self.g64(geom, 40);
                    let astride = self.g32(geom, 48) as usize;
                    let cnt = if prim_count == 0xffff_ffff {
                        0
                    } else {
                        prim_count
                    };
                    let stride = if astride == 0 { 24 } else { astride };
                    let bytes = self.resolve_addr_bytes(aaddr, cnt as usize * stride);
                    for pi in 0..cnt {
                        let o = pi as usize * stride;
                        let g = |i: usize| {
                            f32::from_bits(u32::from_le_bytes([
                                *bytes.get(o + i * 4).unwrap_or(&0),
                                *bytes.get(o + i * 4 + 1).unwrap_or(&0),
                                *bytes.get(o + i * 4 + 2).unwrap_or(&0),
                                *bytes.get(o + i * 4 + 3).unwrap_or(&0),
                            ]))
                        };
                        out_aabbs.push(crate::spirv::RAabb {
                            min: [g(0), g(1), g(2)],
                            max: [g(3), g(4), g(5)],
                            prim: prim_off + pi,
                            geom: gi as u32,
                            opaque,
                            custom: 0,
                            inst_id: 0,
                            sbt: gi as u32,
                            mask: 0xff,
                            flags: 0,
                            o2w: ident,
                            w2o: ident,
                        });
                    }
                }
                2 => {
                    // Instances (TLAS): data inline at geom+24: arrayOfPointers@+16 data@+24
                    let iaddr = self.g64(geom, 48);
                    let cnt = if prim_count == 0xffff_ffff {
                        0
                    } else {
                        prim_count
                    };
                    let bytes = self.resolve_addr_bytes(iaddr, cnt as usize * 64);
                    for ii in 0..cnt {
                        let o = ii as usize * 64;
                        let mut xf = ident;
                        for i in 0..12 {
                            xf[i] = f32::from_bits(u32::from_le_bytes([
                                *bytes.get(o + i * 4).unwrap_or(&0),
                                *bytes.get(o + i * 4 + 1).unwrap_or(&0),
                                *bytes.get(o + i * 4 + 2).unwrap_or(&0),
                                *bytes.get(o + i * 4 + 3).unwrap_or(&0),
                            ]));
                        }
                        let packed0 = read_u32_at(&bytes, o + 48);
                        let packed1 = read_u32_at(&bytes, o + 52);
                        let custom = packed0 & 0x00ff_ffff;
                        let mask = (packed0 >> 24) & 0xff;
                        let sbt_off = packed1 & 0x00ff_ffff;
                        let iflags = (packed1 >> 24) & 0xff;
                        let blas_addr = read_u64_at(&bytes, o + 56);
                        let Some(bi) = self.vk_as_by_addr(blas_addr) else {
                            continue;
                        };
                        let Some(blas) = self.vk.accels.get(bi).and_then(|x| x.clone()) else {
                            continue;
                        };
                        let w2o = invert_affine(&xf);
                        for t in &blas.tris {
                            let mut nt = t.clone();
                            nt.v = [
                                crate::spirv::xform3(&xf, t.v[0], false),
                                crate::spirv::xform3(&xf, t.v[1], false),
                                crate::spirv::xform3(&xf, t.v[2], false),
                            ];
                            nt.custom = custom;
                            nt.inst_id = ii;
                            nt.sbt = sbt_off + t.geom;
                            nt.mask = mask;
                            nt.flags = iflags;
                            nt.o2w = xf;
                            nt.w2o = w2o;
                            out_tris.push(nt);
                        }
                        for ab in &blas.aabbs {
                            let mut na = ab.clone();
                            let wmin = crate::spirv::xform3(&xf, ab.min, false);
                            let wmax = crate::spirv::xform3(&xf, ab.max, false);
                            na.min = [
                                wmin[0].min(wmax[0]),
                                wmin[1].min(wmax[1]),
                                wmin[2].min(wmax[2]),
                            ];
                            na.max = [
                                wmin[0].max(wmax[0]),
                                wmin[1].max(wmax[1]),
                                wmin[2].max(wmax[2]),
                            ];
                            na.custom = custom;
                            na.inst_id = ii;
                            na.sbt = sbt_off + ab.geom;
                            na.mask = mask;
                            na.flags = iflags;
                            na.o2w = xf;
                            na.w2o = w2o;
                            out_aabbs.push(na);
                        }
                    }
                }
                _ => {}
            }
        }
        let addr = self
            .vk
            .accels
            .get(dst_idx)
            .and_then(|o| o.as_ref())
            .map_or(0, |o| o.addr);
        if dst_idx < self.vk.accels.len() {
            self.vk.accels[dst_idx] = Some(AccelObj {
                ty,
                addr,
                tris: out_tris,
                aabbs: out_aabbs,
            });
        }
        let _ = ty;
    }

    fn vk_trace_rays(
        &mut self,
        raygen_r: (u64, u64, u64),
        miss_r: (u64, u64, u64),
        hit_r: (u64, u64, u64),
        callable_r: (u64, u64, u64),
        w: u32,
        h: u32,
        d: u32,
        ctx: &mut ExecCtx,
    ) {
        let Some(pipe) = ctx.pipe.clone() else { return };
        let Some(rt0) = pipe.rt.clone() else { return };
        let mut parse_records = |region: &(u64, u64, u64), expect_kind: u32| -> Vec<(u32, u32)> {
            let (addr, stride, size) = *region;
            if addr == 0 || size == 0 {
                return Vec::new();
            }
            let stride = if stride == 0 { 32 } else { stride as usize };
            let count = ((size as usize) / stride).max(1);
            let bytes = self.resolve_addr_bytes(addr, count * stride);
            let mut out = Vec::new();
            for i in 0..count {
                let o = i * stride;
                let kind = read_u32_at(&bytes, o);
                let idx = read_u32_at(&bytes, o + 4);
                out.push(if kind <= 3 {
                    (kind, idx)
                } else {
                    (expect_kind, i as u32)
                });
            }
            out
        };
        let mut rt = (*rt0).clone();
        rt.miss_sbt = parse_records(&miss_r, 1);
        rt.hit_sbt = parse_records(&hit_r, 2);
        rt.callable_sbt = parse_records(&callable_r, 3);
        let _ = parse_records(&raygen_r, 0);
        let rt = Rc::new(rt);
        let Some(raygen_mod) = rt.raygen.clone() else {
            return;
        };
        let built = self.vk_build_externals(&raygen_mod, &ctx.sets, &ctx.push, &ctx.input_textures);
        let total = (w as u64) * (h as u64) * (d.max(1) as u64);
        if total > (1 << 22) {
            return;
        }
        let mut scratch = crate::spirv::Scratch::default();
        for z in 0..d.max(1) {
            for y in 0..h {
                for x in 0..w {
                    let mut sctx = SpirvCtx::default();
                    sctx.externals = built.buffers.clone();
                    sctx.phys = built.phys.clone();
                    sctx.textures = built.textures.clone();
                    sctx.samplers = built.samplers.clone();
                    sctx.accels = built.accels.clone();
                    sctx.rt = Some(rt.clone());
                    sctx.launch_id = [x, y, z];
                    sctx.launch_size = [w.max(1), h.max(1), d.max(1)];
                    let _ = crate::spirv::run_reuse(&raygen_mod, 5313, sctx, &mut scratch);
                }
            }
        }
        self.vk_apply_writebacks(&built);
    }

    fn vk_begin_pass(
        &mut self,
        rp_h: u64,
        fb_h: u64,
        area: (i32, i32, u32, u32),
        clears: &[[u32; 4]],
        ctx: &mut ExecCtx,
    ) {
        ctx.area = area;
        ctx.clears = clears.to_vec();
        ctx.fb_views = dec(fb_h, B_FB)
            .and_then(|i| self.vk.framebuffers.get(i).and_then(|f| f.as_ref()))
            .map(|f| f.views.clone())
            .unwrap_or_default();
        let rp = dec(rp_h, B_RP).and_then(|i| self.vk.renderpasses.get(i).and_then(|r| r.as_ref()));
        match rp {
            Some(r) => {
                ctx.rp_atts = r.attachments.clone();
                ctx.rp_subs = r.subpasses.clone();
            }
            None => {
                ctx.rp_atts.clear();
                ctx.rp_subs.clear();
            }
        }
        ctx.subpass = 0;
        self.vk_begin_subpass(ctx, true);
    }

    fn vk_begin_subpass(&mut self, ctx: &mut ExecCtx, first: bool) {
        ctx.targets.clear();
        ctx.resolves.clear();
        ctx.depth_target = None;
        ctx.depth_resolve = None;
        let Some(sub) = ctx.rp_subs.get(ctx.subpass).cloned() else {
            return;
        };
        ctx.input_textures.clear();
        ctx.mv_views = (0..32).filter(|b| (sub.view_mask >> b) & 1 == 1).collect();
        if ctx.mv_views.is_empty() {
            ctx.mv_views.push(0);
        }
        ctx.view_index = 0;
        for (slot, &ai) in sub.inputs.iter().enumerate() {
            let ii = ctx
                .fb_views
                .get(ai as usize)
                .and_then(|vi| self.vk.views.get(*vi).and_then(|v| *v))
                .map(|(i, _, _)| i);
            if let Some(ii) = ii {
                if let Some(im) = self.vk.images.get(ii).and_then(|x| x.as_ref()) {
                    let tex = Rc::new(crate::spirv::Texture {
                        data: Rc::new(RefCell::new(self.vk.img_data(ii).to_vec())),
                        format: im.format,
                        dim: 1,
                        layers: 1,
                        samples: 1,
                        base_level: 0,
                        levels: alloc::vec![crate::spirv::Level {
                            w: im.w,
                            h: im.h,
                            d: 1,
                            off: 0,
                        }],
                    });
                    ctx.input_textures.insert(slot as u32, tex);
                }
            }
        }
        for (ci, &ai) in sub.colors.iter().enumerate() {
            let ii = ctx
                .fb_views
                .get(ai as usize)
                .and_then(|vi| self.vk.views.get(*vi).and_then(|v| *v))
                .map(|(i, _, _)| i);
            if let Some(ii) = ii {
                if first {
                    if let Some(att) = ctx.rp_atts.get(ai as usize) {
                        if att.load == 1 {
                            if let Some(c) = ctx.clears.get(ai as usize) {
                                self.vk_clear_image_ii(ii, c);
                            }
                        }
                    }
                }
                ctx.targets.push(ii);
                let res = sub.resolves.get(ci).copied().flatten().and_then(|rai| {
                    ctx.fb_views
                        .get(rai as usize)
                        .and_then(|vi| self.vk.views.get(*vi).and_then(|v| *v))
                        .map(|(i, _, _)| i)
                });
                ctx.resolves.push(res);
            }
        }
        if let Some(ai) = sub.depth {
            let ii = ctx
                .fb_views
                .get(ai as usize)
                .and_then(|vi| self.vk.views.get(*vi).and_then(|v| *v))
                .map(|(i, _, _)| i);
            if let Some(ii) = ii {
                if first {
                    if let Some(att) = ctx.rp_atts.get(ai as usize) {
                        if att.load == 1 {
                            let z = ctx
                                .clears
                                .get(ai as usize)
                                .map_or(1.0, |c| f32::from_bits(c[0]));
                            self.vk_clear_depth(ii, z);
                        }
                        if att.stencil_load == 1 {
                            let sb = ctx.clears.get(ai as usize).map_or(0, |c| c[1] as u8);
                            let st = self.vk.img_stencil_mut(ii);
                            st.fill(sb);
                        }
                    }
                }
                ctx.depth_target = Some(ii);
            }
        }
    }

    fn vk_resolve_pass(&mut self, ctx: &ExecCtx) {
        let targets = ctx.targets.clone();
        for (i, &t) in targets.iter().enumerate() {
            let (w, h, fmt, samples) = match self.vk.images.get(t).and_then(|x| x.as_ref()) {
                Some(im) => (im.w, im.h, im.format, im.samples.max(1)),
                None => continue,
            };
            if samples <= 1 {
                continue;
            }
            let Some(Some(ri)) = ctx.resolves.get(i) else {
                continue;
            };
            let ri = *ri;
            let (rw, rh, rfmt, rsamples) = match self.vk.images.get(ri).and_then(|x| x.as_ref()) {
                Some(im) => (im.w, im.h, im.format, im.samples.max(1)),
                None => continue,
            };
            let src = self.vk.img_data(t).to_vec();
            let (cell, lo, hi) = self.vk.img_cell(ri);
            let mut guard = cell.borrow_mut();
            let d = &mut guard[lo..hi];
            for py in 0..(rh.min(h) as usize) {
                for px in 0..(rw.min(w) as usize) {
                    let mut acc = [0.0f32; 4];
                    for s in 0..samples as usize {
                        let c =
                            read_color(&src, (py * w as usize + px) * samples as usize + s, fmt);
                        for k in 0..4 {
                            acc[k] += c[k];
                        }
                    }
                    let inv = 1.0 / samples as f32;
                    let col = [acc[0] * inv, acc[1] * inv, acc[2] * inv, acc[3] * inv];
                    write_color(d, (py * rw as usize + px) * rsamples as usize, rfmt, col);
                }
            }
        }
        if let (Some(dt), Some((ri, mode))) = (ctx.depth_target, ctx.depth_resolve) {
            let (w, h, fmt, samples) = match self.vk.images.get(dt).and_then(|x| x.as_ref()) {
                Some(im) => (im.w, im.h, im.format, im.samples.max(1)),
                None => return,
            };
            if samples > 1 {
                let (rw, rh, rfmt) = match self.vk.images.get(ri).and_then(|x| x.as_ref()) {
                    Some(im) => (im.w, im.h, im.format),
                    None => return,
                };
                let src = self.vk.img_data(dt).to_vec();
                let (cell, lo, hi) = self.vk.img_cell(ri);
                let mut guard = cell.borrow_mut();
                let d = &mut guard[lo..hi];
                for py in 0..(rh.min(h) as usize) {
                    for px in 0..(rw.min(w) as usize) {
                        let base = py * w as usize + px;
                        let mut vals: Vec<f32> = (0..samples as usize)
                            .map(|s| depth_read(&src, base * samples as usize + s, fmt))
                            .collect();
                        let z = match mode {
                            1 => vals.iter().copied().fold(f32::INFINITY, f32::min), // DEPTH resolve min? (mode 1 = MIN for depth)
                            2 => vals.iter().copied().fold(f32::NEG_INFINITY, f32::max),
                            3 => vals[0],
                            _ => vals.iter().sum::<f32>() / samples as f32,
                        };
                        depth_write(d, py * rw as usize + px, rfmt, z);
                    }
                }
                // Stencil: copy sample 0 (resolve of stencil is a separate attachment in
                // dynamic rendering; classic RP depth resolve keeps sample 0 here).
                let sst = self
                    .vk
                    .images
                    .get(dt)
                    .and_then(|x| x.as_ref())
                    .map(|im| im.stencil.clone())
                    .unwrap_or_default();
                if !sst.is_empty() {
                    let rs = self
                        .vk
                        .images
                        .get(ri)
                        .and_then(|x| x.as_ref())
                        .map_or(1, |im| im.samples.max(1)) as usize;
                    let sd = self.vk.img_stencil_mut(ri);
                    for p in 0..(rh.min(h) as usize * rw.min(w) as usize) {
                        if let Some(v) = sst.get(p * samples as usize) {
                            if p * rs < sd.len() {
                                sd[p * rs] = *v;
                            }
                        }
                    }
                }
            }
        }
    }

    fn vk_blit(
        &mut self,
        src: u64,
        dst: u64,
        regions: &[(i32, i32, i32, i32, i32, i32, i32, i32, u32, u32, u32, u32)],
        filter: u32,
    ) {
        let si = dec(src, B_IMG).unwrap_or(usize::MAX);
        let di = dec(dst, B_IMG).unwrap_or(usize::MAX);
        if si == usize::MAX || di == usize::MAX {
            return;
        }
        let (sw, sh, sfmt, slayers) = match self.vk.images.get(si).and_then(|x| x.as_ref()) {
            Some(im) => (im.w, im.h, im.format, im.layers.max(1)),
            None => return,
        };
        let (dw, dh, dfmt, dlayers) = match self.vk.images.get(di).and_then(|x| x.as_ref()) {
            Some(im) => (im.w, im.h, im.format, im.layers.max(1)),
            None => return,
        };
        let sdata = self.vk.img_data(si).to_vec();
        let sbpp = format_bpp(sfmt).max(1);
        let dbpp = format_bpp(dfmt).max(1);
        let (dcell, dlo, dhi) = self.vk.img_cell(di);
        let mut guard = dcell.borrow_mut();
        let d = &mut guard[dlo..dhi];
        for &(sx0, sy0, sx1, sy1, dx0, dy0, dx1, dy1, smip, slayer, dmip, dlayer) in regions {
            let slw = (sw >> smip).max(1) as i32;
            let slh = (sh >> smip).max(1) as i32;
            let dlw = (dw >> dmip).max(1) as i32;
            let dlh = (dh >> dmip).max(1) as i32;
            let sbase = (image_level_offset(sw, sh, sfmt, smip, slayers, 1) / sbpp)
                + slayer as usize * (slw as usize) * (slh as usize);
            let dbase = (image_level_offset(dw, dh, dfmt, dmip, dlayers, 1) / dbpp)
                + dlayer as usize * (dlw as usize) * (dlh as usize);
            let s_w = (sx1 - sx0).max(1) as f32;
            let s_h = (sy1 - sy0).max(1) as f32;
            let d_w = (dx1 - dx0).max(1) as f32;
            let d_h = (dy1 - dy0).max(1) as f32;
            let tap = |ix: i32, iy: i32, sdata: &[u8]| -> [f32; 4] {
                let cx = ix.clamp(sx0, sx1 - 1).max(0).min(slw - 1);
                let cy = iy.clamp(sy0, sy1 - 1).max(0).min(slh - 1);
                read_color(sdata, sbase + (cy as usize) * (slw as usize) + cx as usize, sfmt)
            };
            for dy in 0..(dy1 - dy0) {
                for dx in 0..(dx1 - dx0) {
                    let dxx = dx0 + dx;
                    let dyy = dy0 + dy;
                    if dxx < 0 || dyy < 0 || dxx >= dlw || dyy >= dlh {
                        continue;
                    }
                    let fx = sx0 as f32 + (dx as f32 + 0.5) * s_w / d_w;
                    let fy = sy0 as f32 + (dy as f32 + 0.5) * s_h / d_h;
                    let val = if filter == 0 {
                        tap(floorf(fx) as i32, floorf(fy) as i32, &sdata)
                    } else {
                        let gx = fx - 0.5;
                        let gy = fy - 0.5;
                        let x0 = floorf(gx) as i32;
                        let y0 = floorf(gy) as i32;
                        let tx = gx - x0 as f32;
                        let ty = gy - y0 as f32;
                        let c00 = tap(x0, y0, &sdata);
                        let c10 = tap(x0 + 1, y0, &sdata);
                        let c01 = tap(x0, y0 + 1, &sdata);
                        let c11 = tap(x0 + 1, y0 + 1, &sdata);
                        let mut out = [0.0f32; 4];
                        for k in 0..4 {
                            out[k] = (c00[k] * (1.0 - tx) + c10[k] * tx) * (1.0 - ty)
                                + (c01[k] * (1.0 - tx) + c11[k] * tx) * ty;
                        }
                        out
                    };
                    write_color(d, dbase + (dyy as usize) * (dlw as usize) + dxx as usize, dfmt, val);
                }
            }
        }
    }

    fn vk_resolve(
        &mut self,
        src: u64,
        dst: u64,
        regions: &[(i32, i32, i32, i32, u32, u32, u32, u32, u32, u32)],
    ) {
        let si = dec(src, B_IMG).unwrap_or(usize::MAX);
        let di = dec(dst, B_IMG).unwrap_or(usize::MAX);
        if si == usize::MAX || di == usize::MAX {
            return;
        }
        let (sw, sh, sfmt, ssamples, slayers) = match self.vk.images.get(si).and_then(|x| x.as_ref()) {
            Some(im) => (im.w, im.h, im.format, im.samples.max(1) as usize, im.layers.max(1)),
            None => return,
        };
        let (dw, dh, dfmt, dlayers) = match self.vk.images.get(di).and_then(|x| x.as_ref()) {
            Some(im) => (im.w, im.h, im.format, im.layers.max(1)),
            None => return,
        };
        let sdata = self.vk.img_data(si).to_vec();
        let sbpp = format_bpp(sfmt).max(1);
        let dbpp = format_bpp(dfmt).max(1);
        let (dcell, dlo, dhi) = self.vk.img_cell(di);
        let mut guard = dcell.borrow_mut();
        let d = &mut guard[dlo..dhi];
        for &(sx0, sy0, dx0, dy0, w2, h2, smip, slayer, dmip, dlayer) in regions {
            let slw = (sw >> smip).max(1) as usize;
            let dlw = (dw >> dmip).max(1) as usize;
            let sbase = (image_level_offset(sw, sh, sfmt, smip, slayers, ssamples as u32) / sbpp)
                + slayer as usize * slw * (sh >> smip).max(1) as usize * ssamples;
            let dbase = (image_level_offset(dw, dh, dfmt, dmip, dlayers, 1) / dbpp)
                + dlayer as usize * dlw * (dh >> dmip).max(1) as usize;
            for dy in 0..h2 as i32 {
                for dx in 0..w2 as i32 {
                    let dxx = dx0 + dx;
                    let dyy = dy0 + dy;
                    let sxx = sx0 + dx;
                    let syy = sy0 + dy;
                    let mut sum = [0.0f32; 4];
                    for s in 0..ssamples {
                        let c = read_color(
                            &sdata,
                            sbase + ((syy as usize) * slw + sxx as usize) * ssamples + s,
                            sfmt,
                        );
                        for k in 0..4 {
                            sum[k] += c[k];
                        }
                    }
                    let inv = 1.0 / ssamples as f32;
                    let avg = [sum[0] * inv, sum[1] * inv, sum[2] * inv, sum[3] * inv];
                    write_color(d, dbase + (dyy as usize) * dlw + dxx as usize, dfmt, avg);
                }
            }
        }
    }

    fn vk_copy_buf_image(
        &mut self,
        sdata: &[u8],
        di: usize,
        regions: &[(u64, u32, u32, i32, i32, u32, u32, u32, u32, u32)],
        _to_image: bool,
    ) {
        let (iw, ih, fmt, dsamples, ilayers) = {
            let im = self.vk.images[di].as_ref().unwrap();
            (
                im.w,
                im.h,
                im.format,
                im.samples.max(1) as usize,
                im.layers.max(1),
            )
        };
        let bpp = format_bpp(fmt);
        let (cell, lo, hi) = self.vk.img_cell(di);
        let mut guard = cell.borrow_mut();
        let d = &mut guard[lo..hi];
        for &(boff, row_len, _img_h, ox, oy, w2, h2, mip, base_layer, layer_count) in regions {
            let lw = (iw >> mip).max(1) as usize;
            let lh = (ih >> mip).max(1) as usize;
            let bw = (if row_len > 0 { row_len } else { w2 * dsamples as u32 }) as usize;
            let level_base = image_level_offset(iw, ih, fmt, mip, ilayers, dsamples as u32);
            let layer_bytes = lw * lh * dsamples * bpp;
            for li in 0..layer_count.max(1) {
                let dst_base = level_base + (base_layer + li) as usize * layer_bytes;
                let src_base = boff as usize + li as usize * bw * bpp * h2 as usize;
                for row in 0..h2 as usize {
                    let srow = src_base + row * bw * bpp;
                    let drow = dst_base
                        + (((oy.max(0) as usize) + row) * lw + ox.max(0) as usize)
                            * dsamples
                            * bpp;
                    let n = (w2 as usize * dsamples * bpp)
                        .min(sdata.len().saturating_sub(srow))
                        .min(d.len().saturating_sub(drow));
                    if drow < d.len() && srow + n <= sdata.len() {
                        d[drow..drow + n].copy_from_slice(&sdata[srow..srow + n]);
                    }
                }
            }
        }
    }

    fn vk_read_indices(&self, count: u32, first_index: u32, ctx: &ExecCtx) -> Vec<u32> {
        let mut out = Vec::new();
        let Some((buf_h, off, itype)) = ctx.ibuf else {
            return out;
        };
        let bi = dec(buf_h, B_BUF).unwrap_or(usize::MAX);
        if bi == usize::MAX {
            return out;
        }
        let data = self.vk.buf_data(bi);
        for i in 0..count as u64 {
            let p =
                off as usize + (first_index as u64 + i) as usize * if itype == 1 { 4 } else { 2 };
            let v = if itype == 1 {
                u32::from_le_bytes([
                    *data.get(p).unwrap_or(&0),
                    *data.get(p + 1).unwrap_or(&0),
                    *data.get(p + 2).unwrap_or(&0),
                    *data.get(p + 3).unwrap_or(&0),
                ])
            } else {
                u16::from_le_bytes([*data.get(p).unwrap_or(&0), *data.get(p + 1).unwrap_or(&0)])
                    as u32
            };
            out.push(v);
        }
        out
    }
    fn vk_read_indices_indirect(&self, count: u32, first_index: u32, ctx: &ExecCtx) -> Vec<u32> {
        self.vk_read_indices(count, first_index, ctx)
    }

    fn vk_sampler_params(&self, handle: u64) -> crate::spirv::SamplerParams {
        dec(handle, B_SAMPLER)
            .and_then(|i| self.vk.samplers.get(i).and_then(|s| *s))
            .unwrap_or_default()
    }

    fn vk_make_texture(
        &self,
        desc: &Desc,
        dim: u32,
        storage: bool,
    ) -> Option<(Rc<crate::spirv::Texture>, Option<(usize, MemCell)>)> {
        match desc {
            Desc::Image { view, .. } => {
                let (img_idx, fmt, base) = self.vk.views.get(*view).and_then(|v| *v)?;
                let im = self.vk.images.get(img_idx).and_then(|x| x.as_ref())?;
                let cell: MemCell = Rc::new(RefCell::new(self.vk.img_data(img_idx).to_vec()));
                let mut levels = Vec::new();
                for lvl in base..im.mip_levels.max(1) {
                    levels.push(crate::spirv::Level {
                        w: (im.w >> lvl).max(1),
                        h: (im.h >> lvl).max(1),
                        d: 1,
                        off: image_level_offset(im.w, im.h, im.format, lvl, im.layers, im.samples)
                            as u64,
                    });
                }
                if levels.is_empty() {
                    levels.push(crate::spirv::Level {
                        w: im.w.max(1),
                        h: im.h.max(1),
                        d: 1,
                        off: 0,
                    });
                }
                let wb = if storage {
                    Some((img_idx, cell.clone()))
                } else {
                    None
                };
                Some((
                    Rc::new(crate::spirv::Texture {
                        data: cell,
                        format: fmt,
                        dim,
                        layers: im.layers.max(1),
                        samples: im.samples.max(1),
                        base_level: base,
                        levels,
                    }),
                    wb,
                ))
            }
            Desc::TexelBuffer { view } => {
                let (buf, off, range, fmt) = self.vk.buffer_views.get(*view).and_then(|v| *v)?;
                let src = self.vk.buf_data(buf);
                let lo = off as usize;
                let hi = lo.saturating_add(range as usize).min(src.len());
                let bytes = if lo < hi {
                    src[lo..hi].to_vec()
                } else {
                    Vec::new()
                };
                let cell: MemCell = Rc::new(RefCell::new(bytes));
                let wb = if storage {
                    Some((buf, cell.clone()))
                } else {
                    None
                };
                let _ = wb;
                let n = (range as usize / format_bpp(fmt).max(1)).max(1) as u32;
                Some((
                    Rc::new(crate::spirv::Texture {
                        data: cell,
                        format: fmt,
                        dim: 5,
                        layers: 1,
                        samples: 1,
                        base_level: 0,
                        levels: alloc::vec![crate::spirv::Level {
                            w: n,
                            h: 1,
                            d: 1,
                            off: 0
                        }],
                    }),
                    None,
                ))
            }
            _ => None,
        }
    }

    fn vk_build_externals(
        &self,
        module: &Module,
        sets: &BTreeMap<u32, u64>,
        push: &[u8],
        inputs: &BTreeMap<u32, Rc<crate::spirv::Texture>>,
    ) -> BuiltExternals {
        let mut out = BuiltExternals::default();
        // Accumulate into locals, wrap as Rc at the end: per-invocation ctx
        // setup then shares these maps instead of cloning them per invocation.
        let mut buffers_map: BTreeMap<u32, MemCell> = BTreeMap::new();
        let mut textures_map: BTreeMap<u32, Rc<crate::spirv::Texture>> = BTreeMap::new();
        let mut samplers_map: BTreeMap<u32, crate::spirv::SamplerParams> = BTreeMap::new();
        let mut phys_map: BTreeMap<u64, MemCell> = BTreeMap::new();
        let mut accels_map: BTreeMap<u32, Rc<crate::spirv::AccelData>> = BTreeMap::new();
        for (&var, info) in module.vars() {
            if info.storage == 4 {
                // Workgroup-shared memory: one zeroed cell shared by every
                // invocation of the dispatch (re-zeroed per workgroup in
                // vk_dispatch). Sequential execution makes this faithful.
                let cell: MemCell = Rc::new(RefCell::new(alloc::vec![
                    0u8;
                    module.size_of(info.pointee).max(4)
                ]));
                buffers_map.insert(var, cell);
                continue;
            }
            if info.storage == 9 {
                let mut b = push.to_vec();
                b.resize(module.size_of(info.pointee).max(4), 0);
                buffers_map.insert(var, Rc::new(RefCell::new(b)));
                continue;
            }
            if matches!(
                module.type_info(info.pointee),
                Some(crate::spirv::Type::Image { dim: 6, .. })
            ) {
                let binding = module.decoration(var, 33).unwrap_or(0);
                if let Some(tex) = inputs.get(&binding) {
                    textures_map.insert(var, tex.clone());
                }
                continue;
            }
            let binding = module.decoration(var, 33).unwrap_or(0);
            let setno = module.decoration(var, 34).unwrap_or(0);
            let Some(&set_h) = sets.get(&setno) else {
                continue;
            };
            let Some(si) = dec(set_h, B_DS) else { continue };
            let Some(desc) = self
                .vk
                .dsets
                .get(si)
                .and_then(|s| s.as_ref())
                .and_then(|s| s.entries.get(&(binding, 0)).cloned())
            else {
                continue;
            };
            if matches!(
                module.type_info(info.pointee),
                Some(crate::spirv::Type::AccelerationStructure)
            ) {
                if let Desc::Accel { accel } = desc {
                    if let Some(obj) = self.vk.accels.get(accel).and_then(|o| o.clone()) {
                        accels_map.insert(
                            var,
                            Rc::new(crate::spirv::AccelData {
                                tris: obj.tris.clone(),
                                aabbs: obj.aabbs.clone(),
                            }),
                        );
                    }
                }
                continue;
            }
            // (dim, sampled kind) for image-like variables.
            let img_kind: Option<(u32, u32)> = match module.type_info(info.pointee) {
                Some(crate::spirv::Type::Image { dim, sampled }) => Some((*dim, *sampled)),
                Some(crate::spirv::Type::SampledImage { image }) => {
                    match module.type_info(*image) {
                        Some(crate::spirv::Type::Image { dim, sampled }) => Some((*dim, *sampled)),
                        _ => Some((1, 1)),
                    }
                }
                _ => None,
            };
            if matches!(
                module.type_info(info.pointee),
                Some(crate::spirv::Type::Sampler)
            ) {
                let params = match &desc {
                    Desc::Image { sampler, .. } => self.vk_sampler_params(*sampler),
                    _ => crate::spirv::SamplerParams::default(),
                };
                samplers_map.insert(var, params);
                continue;
            }
            if let Some((dim, sampled)) = img_kind {
                let storage = sampled == 2;
                if let Some((tex, wb)) = self.vk_make_texture(&desc, dim, storage) {
                    if let Some((idx, cell)) = wb {
                        if let Desc::TexelBuffer { view } = &desc {
                            let voff = self
                                .vk
                                .buffer_views
                                .get(*view)
                                .and_then(|v| *v)
                                .map_or(0, |(_, o, _, _)| o);
                            out.texel_wb.push((idx, voff, cell));
                        } else if idx != usize::MAX {
                            out.img_wb.push((idx, cell));
                        }
                    }
                    textures_map.insert(var, tex);
                }
                if let Desc::Image { sampler, .. } = &desc {
                    samplers_map.insert(var, self.vk_sampler_params(*sampler));
                }
                continue;
            }
            if matches!(info.storage, 2 | 12) {
                if let Desc::Buffer { .. } = desc {
                    if let Some(elem_ty) = module.array_elem(info.pointee) {
                        // Descriptor array: expose one combined backing cell
                        // (elements concatenated) so interpreter access-chain
                        // offsets land in the right element; writebacks are
                        // subranges of the combined cell per element.
                        let elem_size = module.size_of(elem_ty).max(4);
                        let mut combined: Vec<u8> = Vec::new();
                        let mut elems: Vec<(usize, u64)> = Vec::new();
                        let mut e = 0u32;
                        loop {
                            let edesc = self
                                .vk
                                .dsets
                                .get(si)
                                .and_then(|x| x.as_ref())
                                .and_then(|x| x.entries.get(&(binding, e)).cloned());
                            match edesc {
                                Some(Desc::Buffer { buf: eb, off: eo, range: er }) => {
                                    let src = self.vk.buf_data(eb);
                                    let lo = eo as usize;
                                    let hi = lo.saturating_add(er as usize).min(src.len());
                                    let mut chunk = if lo < hi { src[lo..hi].to_vec() } else { Vec::new() };
                                    chunk.resize(elem_size, 0);
                                    combined.extend_from_slice(&chunk);
                                    elems.push((eb, eo));
                                    e += 1;
                                    if e >= 64 { break; }
                                }
                                _ => break,
                            }
                        }
                        if e > 0 {
                            let cell: MemCell = Rc::new(RefCell::new(combined));
                            for (i, (eb, eo)) in elems.iter().enumerate() {
                                out.buf_wb.push((*eb, *eo, cell.clone(), i * elem_size, elem_size));
                            }
                            buffers_map.insert(var, cell);
                            continue;
                        }
                    }
                }
                if let Desc::Buffer { buf, off, range } = desc {
                    let src = self.vk.buf_data(buf);
                    let lo = off as usize;
                    let hi = lo.saturating_add(range as usize).min(src.len());
                    let mut bytes = if lo < hi {
                        src[lo..hi].to_vec()
                    } else {
                        Vec::new()
                    };
                    bytes.resize(module.size_of(info.pointee).max(4), 0);
                    let cell: MemCell = Rc::new(RefCell::new(bytes));
                    // Write back for StorageBuffer (12) and also Uniform (2):
                    // shaders compiled without the Vulkan memory model put SSBO
                    // blocks in the Uniform class, which real drivers (Mesa)
                    // still accept as writable storage buffers.
                    out.buf_wb.push((buf, off, cell.clone(), 0, usize::MAX));
                    buffers_map.insert(var, cell);
                } else if let Desc::TexelBuffer { .. } = desc {
                    if let Some((tex, _)) = self.vk_make_texture(&desc, 5, false) {
                        textures_map.insert(var, tex);
                    }
                }
            }
        }
        for (bi, q) in self.vk.addr_queried.iter().enumerate() {
            if *q {
                if self.vk.buffers.get(bi).and_then(|b| b.as_ref()).is_some() {
                    let cell: MemCell = Rc::new(RefCell::new(self.vk.buf_data(bi).to_vec()));
                    out.buf_wb.push((bi, 0, cell.clone(), 0, usize::MAX));
                    phys_map.insert(buf_addr(bi), cell);
                }
            }
        }
        out.buffers = Rc::new(buffers_map);
        out.textures = Rc::new(textures_map);
        out.samplers = Rc::new(samplers_map);
        out.phys = Rc::new(phys_map);
        out.accels = Rc::new(accels_map);
        out
    }

    fn vk_apply_writebacks(&mut self, built: &BuiltExternals) {
        for (buf, off, cell, cell_off, len) in &built.buf_wb {
            let bytes = {
                let b = cell.borrow();
                let lo = (*cell_off).min(b.len());
                let hi = lo.saturating_add(*len).min(b.len());
                if lo < hi { b[lo..hi].to_vec() } else { Vec::new() }
            };
            let (cell, lo, hi) = self.vk.buf_cell(*buf);
            let mut guard = cell.borrow_mut();
            let d = &mut guard[lo..hi];
            let lo = *off as usize;
            let n = bytes.len().min(d.len().saturating_sub(lo));
            if lo < d.len() {
                d[lo..lo + n].copy_from_slice(&bytes[..n]);
            }
        }
        for (buf, off, cell) in &built.texel_wb {
            let bytes = cell.borrow().clone();
            let (cell2, lo, hi) = self.vk.buf_cell(*buf);
            let mut guard = cell2.borrow_mut();
            if guard.len() < lo + hi {
                guard.resize(lo + hi, 0);
            }
            let d = &mut guard[lo..hi];
            let lo2 = *off as usize;
            let n = bytes.len().min(d.len().saturating_sub(lo2));
            if lo2 < d.len() {
                d[lo2..lo2 + n].copy_from_slice(&bytes[..n]);
            }
        }
        for (img, cell) in &built.img_wb {
            let bytes = cell.borrow().clone();
            let (cell, lo, hi) = self.vk.img_cell(*img);
            let mut guard = cell.borrow_mut();
            let d = &mut guard[lo..hi];
            let n = bytes.len().min(d.len());
            d[..n].copy_from_slice(&bytes[..n]);
        }
    }

    fn vk_fetch_attr(
        &self,
        pipe: &PipeSnap,
        ctx: &ExecCtx,
        location: u32,
        vertex_idx: u32,
        instance_idx: u32,
    ) -> Option<(Vec<Scalar>, u32)> {
        let attr = pipe.attrs.iter().find(|a| a.0 == location)?;
        let binding_desc = pipe.bindings.iter().find(|b| b.0 == attr.1);
        let stride = binding_desc.map_or(0u32, |b| b.1) as usize;
        let rate = binding_desc.map_or(0u32, |b| b.2);
        let (buf_h, base_off) = *ctx.vbufs.get(&attr.1)?;
        let bi = dec(buf_h, B_BUF)?;
        let data = self.vk.buf_data(bi);
        let elem = if rate == 1 {
            let div = pipe
                .binding_divisors
                .iter()
                .find(|(b, _)| *b == attr.1)
                .map_or(1, |(_, d)| *d);
            if div == 0 {
                vertex_idx as usize
            } else {
                (instance_idx / div) as usize
            }
        } else {
            vertex_idx as usize
        };
        let addr = base_off as usize + elem * stride + attr.3 as usize;
        let vals = decode_attr(&data, addr, attr.2);
        Some((vals, attr.2))
    }

    fn vk_process_vertex(
        &self,
        pipe: &PipeSnap,
        ctx: &ExecCtx,
        vertex_idx: u32,
        instance_idx: u32,
    ) -> PVtx {
        // Gather attributes by location.
        let mut by_loc: BTreeMap<u32, Vec<Scalar>> = BTreeMap::new();
        for attr in &pipe.attrs {
            if let Some((vals, _)) = self.vk_fetch_attr(pipe, ctx, attr.0, vertex_idx, instance_idx)
            {
                by_loc.insert(attr.0, vals);
            }
        }
        let fallback_pos = |by_loc: &BTreeMap<u32, Vec<Scalar>>| -> [f32; 4] {
            let v = by_loc.get(&0);
            let g = |i: usize| {
                v.and_then(|x| x.get(i))
                    .map_or(if i == 3 { 1.0 } else { 0.0 }, |s| s.f())
            };
            [g(0), g(1), g(2), g(3)]
        };
        let mut pos = fallback_pos(&by_loc);
        let mut point_size = 1.0f32;
        let mut vary: BTreeMap<u32, Vec<f32>> = BTreeMap::new();
        if let Some(module) = &pipe.vert {
            let mut sctx = SpirvCtx {
                vertex_index: vertex_idx,
                instance_index: instance_idx,
                ..Default::default()
            };
            sctx.view_index = ctx.view_index;
            for (&var, info) in module.vars() {
                if info.storage == 1 {
                    if let Some(loc) = module.location(var) {
                        if let Some(vals) = by_loc.get(&loc) {
                            sctx.inputs.insert(var, vals.clone());
                        }
                    }
                }
            }
            let built = self.vk_build_externals(module, &ctx.sets, &ctx.push, &ctx.input_textures);
            sctx.externals = built.buffers.clone();
            sctx.phys = built.phys.clone();
            sctx.textures = built.textures.clone();
            sctx.samplers = built.samplers.clone();
            let run_res = {
                let mut sc = ctx.scratch.borrow_mut();
                crate::spirv::run_reuse(module, 0, sctx, &mut sc)
            };
            if let Ok((outcome, _)) = run_res {
                {
                    let mut tf = ctx.tf.borrow_mut();
                    if tf.active {
                        let mut binding_off: BTreeMap<u32, usize> = BTreeMap::new();
                        for (&var, info) in module.vars() {
                            if info.storage != 3 {
                                continue;
                            }
                            let Some(xb) = module.decoration(var, 36) else { continue };
                            let Some(&(buf_h, base_off, _sz)) = tf.bufs.get(&xb) else { continue };
                            let tf_off = pipe
                                .tf
                                .iter()
                                .find(|t| t.0 == xb)
                                .map_or(0, |t| t.1 as usize);
                            let stride_dec = module.decoration(var, 37).unwrap_or(0) as usize;
                            let stride = if stride_dec > 0 {
                                stride_dec
                            } else {
                                module.size_of(info.pointee)
                            };
                            let cum = *binding_off.get(&xb).unwrap_or(&0);
                            let sz = module.size_of(info.pointee);
                            binding_off.insert(xb, cum + sz);
                            let Some(bytes) = outcome.mem.get(&var).map(|c| {
                                let b = c.borrow();
                                b[..sz.min(b.len())].to_vec()
                            }) else {
                                continue;
                            };
                            let Some(bi) = dec(buf_h, B_BUF) else { continue };
                            let (dst_cell, dst_lo) = match self.vk.buffers.get(bi).and_then(|b| b.as_ref()) {
                                Some(b) => match b.bind {
                                    Some((mi, boff)) => match self.vk.memories.get(mi).and_then(|m| m.as_ref()) {
                                        Some(mm) => (mm.data.clone(), boff as usize),
                                        None => continue,
                                    },
                                    None => (b.own.clone(), 0usize),
                                },
                                None => continue,
                            };
                            let dst_off = dst_lo
                                + base_off as usize
                                + tf_off
                                + tf.index as usize * stride
                                + cum;
                            let mut g = dst_cell.borrow_mut();
                            if g.len() < dst_off + bytes.len() {
                                g.resize(dst_off + bytes.len(), 0);
                            }
                            g[dst_off..dst_off + bytes.len()].copy_from_slice(&bytes);
                        }
                        tf.index += 1;
                    }
                }
                if let Some((var, off, ty)) = module.output_builtin(1) {
                    if let Some(v) = outcome.read_at_var(module, var, off, ty).first() {
                        point_size = v.f().clamp(1.0, 1024.0);
                    }
                }
                if let Some((var, off, ty)) = module.output_builtin(0) {
                    let vals = outcome.read_at_var(module, var, off, ty);
                    if vals.len() >= 2 {
                        pos = [
                            vals[0].f(),
                            vals[1].f(),
                            vals.get(2).map_or(0.0, |s| s.f()),
                            vals.get(3).map_or(1.0, |s| s.f()),
                        ];
                    }
                }
                for (&var, info) in module.vars() {
                    if info.storage == 3 {
                        if let Some(loc) = module.location(var) {
                            let vals = outcome.read_at_var(module, var, 0, info.pointee);
                            vary.insert(loc, vals.iter().map(|s| s.f()).collect());
                        }
                    }
                }
            }
        }
        if vary.is_empty() {
            if let Some(v) = by_loc.get(&1) {
                vary.insert(0, v.iter().map(|s| s.f()).collect());
            }
        }
        let invw = if pos[3].abs() > 1e-12 {
            1.0 / pos[3]
        } else {
            0.0
        };
        let mut vary_w: BTreeMap<u32, Vec<f32>> = BTreeMap::new();
        for (k, v) in vary {
            vary_w.insert(k, v.iter().map(|x| x * invw).collect());
        }
        PVtx {
            pos,
            point_size,
            vary: vary_w,
            invw,
        }
    }

    fn vk_outcome_pvtx(
        &self,
        module: &Module,
        outcome: &crate::spirv::Outcome,
        mut pos: [f32; 4],
        mut vary: BTreeMap<u32, Vec<f32>>,
    ) -> PVtx {
        if let Some((var, off, ty)) = module.output_builtin(0) {
            let vals = outcome.read_at_var(module, var, off, ty);
            if vals.len() >= 2 {
                pos = [
                    vals[0].f(),
                    vals[1].f(),
                    vals.get(2).map_or(0.0, |s| s.f()),
                    vals.get(3).map_or(1.0, |s| s.f()),
                ];
            }
        }
        for (&var, info) in module.vars() {
            if info.storage == 3 {
                if let Some(loc) = module.location(var) {
                    let vals = outcome.read_at_var(module, var, 0, info.pointee);
                    vary.insert(loc, vals.iter().map(|s| s.f()).collect());
                }
            }
        }
        let mut pv = self.vk_make_pvtx(pos, vary);
        if let Some((var, off, ty)) = module.output_builtin(1) {
            if let Some(v) = outcome.read_at_var(module, var, off, ty).first() {
                pv.point_size = v.f().clamp(1.0, 1024.0);
            }
        }
        pv
    }

    fn vk_make_pvtx(&self, pos: [f32; 4], vary: BTreeMap<u32, Vec<f32>>) -> PVtx {
        let point_size = 1.0f32;
        let invw = if pos[3].abs() > 1e-12 {
            1.0 / pos[3]
        } else {
            0.0
        };
        let mut vary_w: BTreeMap<u32, Vec<f32>> = BTreeMap::new();
        for (k, v) in vary {
            vary_w.insert(k, v.iter().map(|x| x * invw).collect());
        }
        PVtx {
            pos,
            point_size,
            vary: vary_w,
            invw,
        }
    }

    fn vk_snapshot_pvtx(
        &self,
        module: &Module,
        snap: &[(u32, u32, Vec<u8>)],
        fallback: &PVtx,
    ) -> PVtx {
        let entry_of = |var: u32| -> Option<(u32, &[u8])> {
            snap.iter()
                .find(|(v, _, _)| *v == var)
                .map(|(_, i, b)| (*i, b.as_slice()))
        };
        let mut pos = fallback.pos;
        let mut point_size = fallback.point_size;
        let mut vary: BTreeMap<u32, Vec<f32>> = BTreeMap::new();
        for (&var, info) in module.vars() {
            if info.storage != 3 {
                continue;
            }
            let Some((elem_idx, bytes)) = entry_of(var) else {
                continue;
            };
            let (elem_ty, is_array) = match module.array_elem(info.pointee) {
                Some(e) => (e, true),
                None => (info.pointee, false),
            };
            // Builtins: direct variable, or struct member of an (array) block element.
            let check_builtin = |want: u32| -> Option<crate::spirv::SmallVals> {
                if module.builtin(var) == Some(want) {
                    return Some(module.read_at(elem_ty, bytes, 0));
                }
                if let Some(crate::spirv::Type::Struct(members)) =
                    module.type_info(elem_ty).cloned()
                {
                    for (mi, mt) in members.iter().enumerate() {
                        if module.member_builtin(elem_ty, mi as u32) == Some(want) {
                            let off = module.struct_member_offset(elem_ty, mi as u32);
                            return Some(module.read_at(*mt, bytes, off));
                        }
                    }
                }
                None
            };
            if let Some(vals) = check_builtin(0) {
                if vals.len() >= 2 {
                    pos = [
                        vals[0].f(),
                        vals[1].f(),
                        vals.get(2).map_or(0.0, |s| s.f()),
                        vals.get(3).map_or(1.0, |s| s.f()),
                    ];
                }
            }
            if let Some(vals) = check_builtin(1) {
                if let Some(v) = vals.first() {
                    point_size = v.f().clamp(1.0, 1024.0);
                }
            }
            // User varyings by location (array elements take successive locations).
            if let Some(crate::spirv::Type::Struct(members)) = module.type_info(elem_ty).cloned() {
                for (mi, mt) in members.iter().enumerate() {
                    if let Some(loc) = module.member_location(elem_ty, mi as u32) {
                        let off = module.struct_member_offset(elem_ty, mi as u32);
                        let vals = module.read_at(*mt, bytes, off);
                        vary.insert(loc, vals.iter().map(|s| s.f()).collect());
                    }
                }
            } else if let Some(loc) = module.location(var) {
                let loc = loc;
                let vals = module.read_at(elem_ty, bytes, 0);
                vary.insert(loc, vals.iter().map(|s| s.f()).collect());
            }
        }
        if vary.is_empty() {
            return PVtx {
                pos,
                point_size,
                vary: fallback.vary.clone(),
                invw: fallback.invw,
            };
        }
        let mut pv = self.vk_make_pvtx(pos, vary);
        pv.point_size = point_size;
        pv
    }

    fn vk_flatten_elem(
        &self,
        module: &Module,
        ty: u32,
        v: &PVtx,
        var_loc: Option<u32>,
    ) -> Vec<Scalar> {
        match module.type_info(ty).cloned() {
            Some(crate::spirv::Type::Struct(members)) => {
                let mut out: Vec<Scalar> = Vec::new();
                for (i, mt) in members.iter().enumerate() {
                    let n = module.scalar_count(*mt);
                    let builtin = module.member_builtin(ty, i as u32);
                    let loc = module.member_location(ty, i as u32);
                    let vals: Vec<Scalar> = match builtin {
                        Some(0) => [v.pos[0], v.pos[1], v.pos[2], v.pos[3]]
                            .iter()
                            .map(|x| Scalar::F(*x))
                            .collect(),
                        Some(1) => alloc::vec![Scalar::F(1.0)],
                        Some(_) => Vec::new(),
                        None => match loc.and_then(|l| v.vary.get(&l)) {
                            Some(xs) => {
                                let d = if v.invw.abs() > 1e-12 { v.invw } else { 1.0 };
                                xs.iter().map(|x| Scalar::F(x / d)).collect()
                            }
                            None => Vec::new(),
                        },
                    };
                    out.extend(vals);
                    while out.len() < {
                        let acc: usize =
                            members[..=i].iter().map(|m| module.scalar_count(*m)).sum();
                        acc
                    } {
                        out.push(Scalar::F(0.0));
                    }
                    let _ = n;
                }
                out
            }
            _ => match var_loc.and_then(|l| v.vary.get(&l)) {
                Some(xs) => {
                    let d = if v.invw.abs() > 1e-12 { v.invw } else { 1.0 };
                    let mut out: Vec<Scalar> = xs.iter().map(|x| Scalar::F(x / d)).collect();
                    out.resize(module.scalar_count(ty).max(1), Scalar::F(0.0));
                    out
                }
                None => alloc::vec![Scalar::F(0.0); module.scalar_count(ty).max(1)],
            },
        }
    }

    fn vk_array_input_bytes(&self, module: &Module, verts: &[PVtx]) -> BTreeMap<u32, Vec<u8>> {
        let mut out: BTreeMap<u32, Vec<u8>> = BTreeMap::new();
        for (&var, info) in module.vars() {
            if info.storage != 1 {
                continue;
            }
            let var_loc = module.location(var);
            if let Some(elem) = module.array_elem(info.pointee) {
                let stride = module.array_stride_of(info.pointee).max(1);
                let mut bytes = alloc::vec![0u8; stride * verts.len()];
                for (i, v) in verts.iter().enumerate() {
                    let scalars = self.vk_flatten_elem(module, elem, v, var_loc);
                    module.write_at(elem, &mut bytes, i * stride, &scalars);
                }
                out.insert(var, bytes);
            } else if !verts.is_empty() {
                let mut bytes = alloc::vec![0u8; module.size_of(info.pointee).max(4)];
                let scalars = self.vk_flatten_elem(module, info.pointee, &verts[0], var_loc);
                module.write_at(info.pointee, &mut bytes, 0, &scalars);
                out.insert(var, bytes);
            }
        }
        out
    }

    fn vk_tessellate(
        &self,
        pipe: &PipeSnap,
        ctx: &ExecCtx,
        patch: &[PVtx],
    ) -> (Vec<PVtx>, Vec<Prim>) {
        let mut outer = [1.0f32; 4];
        let mut inner = [1.0f32; 2];
        if let Some(tcs) = &pipe.tess_ctrl {
            let mut sctx = SpirvCtx::default();
            sctx.input_bytes = self.vk_array_input_bytes(tcs, patch);
            let built = self.vk_build_externals(tcs, &ctx.sets, &ctx.push, &ctx.input_textures);
            sctx.externals = built.buffers.clone();
            sctx.phys = built.phys.clone();
            sctx.textures = built.textures.clone();
            sctx.samplers = built.samplers.clone();
            if let Ok((outcome, _)) = crate::spirv::run(tcs, 1, sctx) {
                if let Some((var, off, ty)) = tcs.output_builtin(11) {
                    for (i, v) in outcome.read_at_var(tcs, var, off, ty).iter().enumerate().take(4) {
                        outer[i] = v.f();
                    }
                }
                if let Some((var, off, ty)) = tcs.output_builtin(12) {
                    for (i, v) in outcome.read_at_var(tcs, var, off, ty).iter().enumerate().take(2) {
                        inner[i] = v.f();
                    }
                }
            }
        }
        let Some(tes) = &pipe.tess_eval else {
            return (Vec::new(), Vec::new());
        };
        let modes = tes
            .entry(2)
            .map(|e| {
                tes.entry_modes(e.func)
                    .iter()
                    .map(|(m, _)| *m)
                    .collect::<Vec<u32>>()
            })
            .unwrap_or_default();
        let built = self.vk_build_externals(tes, &ctx.sets, &ctx.push, &ctx.input_textures);
        let run_tes = |coord: [f32; 3], patch: &[PVtx]| -> PVtx {
            let mut sctx = SpirvCtx::default();
            sctx.tess_coord = coord;
            sctx.input_bytes = self.vk_array_input_bytes(tes, patch);
            sctx.externals = built.buffers.clone();
            sctx.phys = built.phys.clone();
            sctx.textures = built.textures.clone();
            sctx.samplers = built.samplers.clone();
            // Fallback: barycentric/bilinear mix of the patch vertices.
            let fb_pos = if patch.len() >= 3 && modes.contains(&22) {
                let w = [coord[0], coord[1], coord[2]];
                let mut p = [0.0f32; 4];
                for i in 0..3 {
                    for k in 0..4 {
                        p[k] += w[i] * patch[i.min(patch.len() - 1)].pos[k];
                    }
                }
                p
            } else if !patch.is_empty() {
                patch[0].pos
            } else {
                [0.0, 0.0, 0.0, 1.0]
            };
            match crate::spirv::run(tes, 2, sctx) {
                Ok((outcome, _)) => self.vk_outcome_pvtx(tes, &outcome, fb_pos, BTreeMap::new()),
                Err(()) => self.vk_make_pvtx(
                    fb_pos,
                    patch.first().map(|v| v.vary.clone()).unwrap_or_default(),
                ),
            }
        };
        let mut verts: Vec<PVtx> = Vec::new();
        let mut prims: Vec<Prim> = Vec::new();
        let spacing: u32 = if modes.contains(&2) {
            2
        } else if modes.contains(&3) {
            3
        } else {
            1
        };
        let point_mode = modes.contains(&10);
        let discard = |levels: &[f32]| levels.iter().any(|v| !v.is_finite() || *v <= 0.0);
        if modes.contains(&24) {
            // Quads: tensor grid over outer edge fractions on both axes plus the
            // inner-level lines, so unequal outer levels and inner levels are exact.
            if discard(&outer[..4]) {
                return (verts, prims);
            }
            let us = union_fracs(&[
                edge_fractions(outer[0], spacing),
                edge_fractions(outer[2], spacing),
                edge_fractions(inner[0], spacing),
            ]);
            let vs = union_fracs(&[
                edge_fractions(outer[1], spacing),
                edge_fractions(outer[3], spacing),
                edge_fractions(inner[1], spacing),
            ]);
            for &v in &vs {
                for &u in &us {
                    verts.push(run_tes([u, v, 0.0], patch));
                }
            }
            if point_mode {
                for i in 0..verts.len() {
                    prims.push(Prim::Point(i));
                }
            } else {
                let idx = |i: usize, j: usize| j * us.len() + i;
                for j in 0..vs.len().saturating_sub(1) {
                    for i in 0..us.len().saturating_sub(1) {
                        prims.push(Prim::Tri(idx(i, j), idx(i + 1, j), idx(i, j + 1)));
                        prims.push(Prim::Tri(idx(i + 1, j), idx(i + 1, j + 1), idx(i, j + 1)));
                    }
                }
            }
        } else if modes.contains(&25) {
            if discard(&outer[..2]) {
                return (verts, prims);
            }
            let us = edge_fractions(outer[0], spacing);
            let vs = edge_fractions(outer[1], spacing);
            for &v in &vs {
                let base = verts.len();
                for &u in &us {
                    verts.push(run_tes([u, v, 0.0], patch));
                }
                if point_mode {
                    for i in 0..us.len() {
                        prims.push(Prim::Point(base + i));
                    }
                } else {
                    for i in 0..us.len().saturating_sub(1) {
                        prims.push(Prim::Line(base + i, base + i + 1));
                    }
                }
            }
        } else {
            // Triangles: barycentric grid over (s along v0->v1, w toward v2).
            // w lines are the union of both side-edge fraction sets and the inner
            // level lines, so every outer edge carries exactly its subdivisions.
            if discard(&outer[..3]) {
                return (verts, prims);
            }
            let f0 = edge_fractions(outer[0], spacing);
            let f1 = edge_fractions(outer[1], spacing);
            let f2 = edge_fractions(outer[2], spacing);
            let fi = edge_fractions(inner[0], spacing);
            let ws = union_fracs(&[f0, f1, fi]);
            let ss = f2;
            let mut grid: BTreeMap<(usize, usize), usize> = BTreeMap::new();
            for (wi, &w) in ws.iter().enumerate() {
                for (si, &sv) in ss.iter().enumerate() {
                    let coord = [(1.0 - w) * (1.0 - sv), (1.0 - w) * sv, w];
                    grid.insert((si, wi), verts.len());
                    verts.push(run_tes(coord, patch));
                }
            }
            if point_mode {
                for i in 0..verts.len() {
                    prims.push(Prim::Point(i));
                }
            } else {
                for wi in 0..ws.len().saturating_sub(1) {
                    for si in 0..ss.len().saturating_sub(1) {
                        let (a, b, c, d) = (
                            grid[&(si, wi)],
                            grid[&(si + 1, wi)],
                            grid[&(si, wi + 1)],
                            grid[&(si + 1, wi + 1)],
                        );
                        prims.push(Prim::Tri(a, b, c));
                        prims.push(Prim::Tri(b, d, c));
                    }
                }
            }
        }
        (verts, prims)
    }

    fn vk_run_geometry(
        &self,
        pipe: &PipeSnap,
        ctx: &ExecCtx,
        feed: &[PVtx],
    ) -> Option<(Vec<PVtx>, Vec<Prim>)> {
        let gs = pipe.geom.as_ref()?;
        let modes = gs
            .entry(3)
            .map(|e| gs.entry_modes(e.func).to_vec())
            .unwrap_or_default();
        let invocations = modes
            .iter()
            .find(|(m, _)| *m == 0)
            .and_then(|(_, o)| o.first().copied())
            .unwrap_or(1)
            .max(1)
            .min(32);
        let out_topo = if modes.iter().any(|(m, _)| *m == 29) {
            4
        } else if modes.iter().any(|(m, _)| *m == 28) {
            2
        } else {
            0
        };
        let built = self.vk_build_externals(gs, &ctx.sets, &ctx.push, &ctx.input_textures);
        let mut gverts: Vec<PVtx> = Vec::new();
        let mut prims: Vec<Prim> = Vec::new();
        let mut prim_id = 0u32;
        for input in assemble_gs_inputs(feed.len(), pipe.topology) {
            let input_pvs: Vec<PVtx> = input
                .iter()
                .map(|&i| PVtx {
                    pos: feed[i].pos,
                    point_size: feed[i].point_size,
                    vary: feed[i].vary.clone(),
                    invw: feed[i].invw,
                })
                .collect();
            for inv in 0..invocations {
                let mut sctx = SpirvCtx::default();
                sctx.input_bytes = self.vk_array_input_bytes(gs, &input_pvs);
                sctx.invocation_id = inv;
                sctx.primitive_id = prim_id;
                sctx.externals = built.buffers.clone();
                sctx.textures = built.textures.clone();
                sctx.samplers = built.samplers.clone();
                let (outcome, _) = crate::spirv::run(gs, 3, sctx).ok()?;
                for prim in &outcome.emitted {
                    let base = gverts.len();
                    for snap in prim {
                        let fb = input_pvs.first().cloned().unwrap_or(PVtx {
                            pos: [0.0, 0.0, 0.0, 1.0],
                            point_size: 1.0,
                            vary: BTreeMap::new(),
                            invw: 0.0,
                        });
                        gverts.push(self.vk_snapshot_pvtx(gs, snap, &fb));
                    }
                    let sub: Vec<PVtx> = Vec::new();
                    let _ = sub;
                    let local: Vec<Prim> = {
                        // assemble() works on index ranges via a slice length; rebuild with indices offset.
                        let slice_len = prim.len();
                        let dummy: Vec<PVtx> = (0..slice_len)
                            .map(|_| PVtx {
                                pos: [0.0, 0.0, 0.0, 1.0],
                                point_size: 1.0,
                                vary: BTreeMap::new(),
                                invw: 0.0,
                            })
                            .collect();
                        assemble(&dummy, out_topo, 0)
                    };
                    for p in local {
                        prims.push(match p {
                            Prim::Tri(a, b, c) => Prim::Tri(base + a, base + b, base + c),
                            Prim::Line(a, b) => Prim::Line(base + a, base + b),
                            Prim::Point(a) => Prim::Point(base + a),
                        });
                    }
                }
            }
            prim_id += 1;
        }
        Some((gverts, prims))
    }

    // TODO(mesh): task/mesh shader pipeline not yet implemented in this
    // rasterizer; these draws currently produce no primitives.

    fn vk_draw_indexed(
        &mut self,
        indices: &[u32],
        instances: u32,
        _voff: i32,
        first_instance: u32,
        ctx: &mut ExecCtx,
    ) {
        let Some(pipe) = ctx.pipe.clone() else { return };
        if ctx.targets.is_empty() && ctx.depth_target.is_none() {
            return;
        }
        let instances = instances.max(1);
        let mut verts: Vec<PVtx> = Vec::with_capacity(indices.len());
        let restart_val: u32 = if ctx.ibuf.map_or(0, |x| x.2) == 1 {
            u32::MAX
        } else {
            0xFFFF
        };
        let runs: Vec<&[u32]> = if pipe.restart {
            let mut v: Vec<&[u32]> = Vec::new();
            let mut start = 0usize;
            for (i, &ix) in indices.iter().enumerate() {
                if ix == restart_val {
                    if start < i {
                        v.push(&indices[start..i]);
                    }
                    start = i + 1;
                }
            }
            if start < indices.len() {
                v.push(&indices[start..]);
            }
            if v.is_empty() {
                v.push(&[]);
            }
            v
        } else {
            alloc::vec![indices]
        };
        for inst in 0..instances {
          for run in &runs {
            verts.clear();
            for &vi in *run {
                verts.push(self.vk_process_vertex(&pipe, ctx, vi, first_instance + inst));
            }
            // Tessellation: VS outputs are control points; TES generates the fed primitives.
            let tess_out: Option<(Vec<PVtx>, Vec<Prim>)> = if pipe.tess_eval.is_some() {
                let pv = (pipe.patch_vertices.max(1)) as usize;
                let mut feed: Vec<PVtx> = Vec::new();
                let mut prims: Vec<Prim> = Vec::new();
                for chunk in verts.chunks(pv) {
                    let (tv, tp) = self.vk_tessellate(&pipe, ctx, chunk);
                    let base = feed.len();
                    feed.extend(tv);
                    for p in tp {
                        prims.push(match p {
                            Prim::Tri(a, b, c) => Prim::Tri(base + a, base + b, base + c),
                            Prim::Line(a, b) => Prim::Line(base + a, base + b),
                            Prim::Point(a) => Prim::Point(base + a),
                        });
                    }
                }
                Some((feed, prims))
            } else {
                None
            };
            let (feed, prims): (&[PVtx], Vec<Prim>) = match &tess_out {
                Some((v, p)) => (v.as_slice(), p.clone()),
                None => (&verts, assemble(&verts, pipe.topology, pipe.poly)),
            };
            if pipe.geom.is_some() {
                if let Some((gv, gp)) = self.vk_run_geometry(&pipe, ctx, feed) {
                    self.vk_raster_prims(&gv, &gp, &pipe, ctx);
                    continue;
                }
            }
            self.vk_raster_prims(feed, &prims, &pipe, ctx);
          }
        }
    }

    fn vk_raster_prims(
        &mut self,
        verts: &[PVtx],
        prims: &[Prim],
        pipe: &PipeSnap,
        ctx: &mut ExecCtx,
    ) {
        for prim in prims {
            match prim {
                Prim::Tri(a, b, c) => {
                    self.vk_raster_tri(&verts[*a], &verts[*b], &verts[*c], pipe, ctx)
                }
                Prim::Line(a, b) => self.vk_raster_line(&verts[*a], &verts[*b], pipe, ctx),
                Prim::Point(a) => self.vk_raster_point(&verts[*a], pipe, ctx),
            }
        }
    }

    fn vk_draw_mesh_counts(&mut self, gx: u32, gy: u32, gz: u32, ctx: &mut ExecCtx) {
        let Some(pipe) = ctx.pipe.clone() else { return };
        let Some(mesh_mod) = pipe.mesh.clone() else {
            return;
        };
        let built_mesh = self.vk_build_externals(&mesh_mod, &ctx.sets, &ctx.push, &ctx.input_textures);
        let total = (gx.max(1) as u64) * (gy.max(1) as u64) * (gz.max(1) as u64);
        if total > (1 << 20) {
            return;
        }
        if let Some(task_mod) = pipe.task.clone() {
            let built_task = self.vk_build_externals(&task_mod, &ctx.sets, &ctx.push, &ctx.input_textures);
            let ws = task_mod.workgroup_size;
            for gz2 in 0..gz.max(1) {
                for gy2 in 0..gy.max(1) {
                    for gx2 in 0..gx.max(1) {
                        let mut sctx = SpirvCtx::default();
                        sctx.externals = built_task.buffers.clone();
                        sctx.phys = built_task.phys.clone();
                        sctx.textures = built_task.textures.clone();
                        sctx.samplers = built_task.samplers.clone();
                        sctx.accels = built_task.accels.clone();
                        sctx.workgroup_id = [gx2, gy2, gz2];
                        sctx.global_id = [gx2 * ws[0], gy2 * ws[1], gz2 * ws[2]];
                        sctx.num_workgroups = [gx.max(1), gy.max(1), gz.max(1)];
                        sctx.local_index = 0;
                        let Ok((outcome, _)) = crate::spirv::run(&task_mod, 5364, sctx) else {
                            continue;
                        };
                        let launched = outcome.mesh_launch.unwrap_or([1, 1, 1]);
                        let lt = (launched[0].max(1) as u64)
                            * (launched[1].max(1) as u64)
                            * (launched[2].max(1) as u64);
                        if lt > (1 << 16) {
                            continue;
                        }
                        for lz in 0..launched[2].max(1) {
                            for ly in 0..launched[1].max(1) {
                                for lx in 0..launched[0].max(1) {
                                    let mut mctx = SpirvCtx::default();
                                    mctx.workgroup_id = [lx, ly, lz];
                                    mctx.global_id = [lx, ly, lz];
                                    if let Some(payload) = &outcome.mesh_payload {
                                        for (&var, info) in mesh_mod.vars() {
                                            if info.storage == 5402 {
                                                mctx.input_bytes.insert(var, payload.clone());
                                            }
                                        }
                                    }
                                    self.vk_run_mesh_once(
                                        &mesh_mod,
                                        &built_mesh,
                                        &mctx,
                                        &pipe,
                                        ctx,
                                    );
                                }
                            }
                        }
                    }
                }
            }
            self.vk_apply_writebacks(&built_task);
        } else {
            for gz2 in 0..gz.max(1) {
                for gy2 in 0..gy.max(1) {
                    for gx2 in 0..gx.max(1) {
                        let mut mctx = SpirvCtx::default();
                        mctx.workgroup_id = [gx2, gy2, gz2];
                        mctx.global_id = [gx2, gy2, gz2];
                        self.vk_run_mesh_once(&mesh_mod, &built_mesh, &mctx, &pipe, ctx);
                    }
                }
            }
        }
        self.vk_apply_writebacks(&built_mesh);
    }

    fn vk_run_mesh_once(
        &mut self,
        mesh_mod: &Rc<Module>,
        built: &BuiltExternals,
        base_ctx: &SpirvCtx,
        pipe: &PipeSnap,
        ctx: &mut ExecCtx,
    ) {
        let mut sctx = base_ctx.clone();
        sctx.externals = built.buffers.clone();
        sctx.phys = built.phys.clone();
        sctx.textures = built.textures.clone();
        sctx.samplers = built.samplers.clone();
        sctx.accels = built.accels.clone();
        let Ok((outcome, _)) = crate::spirv::run(mesh_mod, 5365, sctx) else {
            return;
        };
        // Locate the vertex array (array of PerVertex structs) and primitive indices.
        let mut pos_var: Option<(u32, u32)> = None; // (var, elem struct ty)
        let mut prim_var: Option<(u32, u32)> = None; // (var, elem ty)
        let mut cull_var: Option<u32> = None;
        for (&var, info) in mesh_mod.vars() {
            if info.storage != 3 {
                continue;
            }
            if mesh_mod.builtin(var) == Some(5296) {
                prim_var = Some((
                    var,
                    mesh_mod.array_elem(info.pointee).unwrap_or(info.pointee),
                ));
            } else if mesh_mod.builtin(var) == Some(5299) {
                cull_var = Some(var);
            } else if let Some(elem) = mesh_mod.array_elem(info.pointee) {
                if let Some(crate::spirv::Type::Struct(members)) = mesh_mod.type_info(elem).cloned()
                {
                    if members
                        .iter()
                        .enumerate()
                        .any(|(mi, _)| mesh_mod.member_builtin(elem, mi as u32) == Some(0))
                    {
                        pos_var = Some((var, elem));
                    }
                }
            }
        }
        let Some((pvar, pstruct)) = pos_var else {
            return;
        };
        let array_len = |module: &Module, var: u32, bytes: &[u8]| -> usize {
            let info = &module.vars()[&var];
            match module.type_info(info.pointee) {
                Some(crate::spirv::Type::Array { len, .. }) => *len as usize,
                _ => {
                    let stride = module.array_stride_of(info.pointee).max(1);
                    bytes.len() / stride
                }
            }
        };
        let pbytes = outcome
            .mem
            .get(&pvar)
            .map(|m| m.borrow().clone())
            .unwrap_or_default();
        let vcount = outcome
            .mesh_outputs
            .map_or_else(|| array_len(mesh_mod, pvar, &pbytes), |(v, _)| v as usize)
            .min(1 << 16);
        let mut verts: Vec<PVtx> = Vec::new();
        let members: Vec<u32> = match mesh_mod.type_info(pstruct) {
            Some(crate::spirv::Type::Struct(ms)) => ms.clone(),
            _ => Vec::new(),
        };
        let pstride = mesh_mod
            .array_stride_of(mesh_mod.vars()[&pvar].pointee)
            .max(1);
        for i in 0..vcount {
            let base = i * pstride;
            let mut pos = [0.0f32, 0.0, 0.0, 1.0];
            let mut point_size = 1.0f32;
            let mut vary: BTreeMap<u32, Vec<f32>> = BTreeMap::new();
            for (mi, mt) in members.iter().enumerate() {
                let off = base + mesh_mod.struct_member_offset(pstruct, mi as u32);
                let vals = mesh_mod.read_at(*mt, &pbytes, off);
                match mesh_mod.member_builtin(pstruct, mi as u32) {
                    Some(0) => {
                        pos = [
                            vals[0].f(),
                            vals[1].f(),
                            vals.get(2).map_or(0.0, |s| s.f()),
                            vals.get(3).map_or(1.0, |s| s.f()),
                        ];
                    }
                    Some(1) => {
                        if let Some(v) = vals.first() {
                            point_size = v.f().clamp(1.0, 1024.0);
                        }
                    }
                    _ => {
                        if let Some(loc) = mesh_mod.member_location(pstruct, mi as u32) {
                            vary.insert(loc, vals.iter().map(|s| s.f()).collect());
                        }
                    }
                }
            }
            // Sibling per-vertex array outputs (varyings by location).
            for (&var, info) in mesh_mod.vars() {
                if info.storage != 3 || var == pvar || var == prim_var.map_or(0, |(v, _)| v) {
                    continue;
                }
                if let Some(elem) = mesh_mod.array_elem(info.pointee) {
                    if let Some(loc) = mesh_mod.location(var) {
                        if let Some(mem) = outcome.mem.get(&var) {
                            let b = mem.borrow();
                            let stride = mesh_mod.array_stride_of(info.pointee).max(1);
                            let vals = mesh_mod.read_at(elem, &b, i * stride);
                            vary.entry(loc)
                                .or_insert_with(|| vals.iter().map(|s| s.f()).collect());
                        }
                    }
                }
            }
            verts.push(self.vk_make_pvtx(pos, vary));
            verts.last_mut().unwrap().point_size = point_size;
        }
        let mut prims: Vec<Prim> = Vec::new();
        if let Some((prv, pelem)) = prim_var {
            let pinfo = &mesh_mod.vars()[&prv].clone();
            let pbytes2 = outcome
                .mem
                .get(&prv)
                .map(|m| m.borrow().clone())
                .unwrap_or_default();
            let pcount = outcome
                .mesh_outputs
                .map_or_else(|| array_len(mesh_mod, prv, &pbytes2), |(_, p)| p as usize)
                .min(1 << 16);
            let pstride2 = mesh_mod.array_stride_of(pinfo.pointee).max(1);
            let cull_bytes =
                cull_var.and_then(|cv| outcome.mem.get(&cv).map(|m| m.borrow().clone()));
            for pi in 0..pcount {
                if let Some(cb) = &cull_bytes {
                    if cv_is_true(mesh_mod, cull_var.unwrap(), cb, pi) {
                        continue;
                    }
                }
                let vals = mesh_mod.read_at(pelem, &pbytes2, pi * pstride2);
                let idx = |k: usize| vals.get(k).map_or(0, |s| s.u() as usize);
                let (a, b, c) = (idx(0), idx(1), idx(2));
                if a < verts.len()
                    && b < verts.len()
                    && c < verts.len()
                    && a != b
                    && b != c
                    && a != c
                {
                    prims.push(Prim::Tri(a, b, c));
                }
            }
        }
        self.vk_raster_prims(&verts, &prims, pipe, ctx);
    }

    fn vk_draw_mesh_indirect(
        &mut self,
        buf: u64,
        off: u64,
        count: u32,
        stride: u32,
        ctx: &mut ExecCtx,
    ) {
        let Some(bi) = dec(buf, B_BUF) else { return };
        let data = self.vk.buf_data(bi).to_vec();
        let st = if stride == 0 { 12 } else { stride as usize };
        for i in 0..count as u64 {
            let base = off as usize + (i as usize) * st;
            let rd = |o: usize| -> u32 {
                let mut b = [0u8; 4];
                for k in 0..4 {
                    b[k] = *data.get(base + o + k).unwrap_or(&0);
                }
                u32::from_le_bytes(b)
            };
            let (x, y, z) = (rd(0), rd(4), rd(8));
            self.vk_draw_mesh_counts(x, y, z, ctx);
        }
    }

    fn vk_draw_mesh_indirect_count(
        &mut self,
        buf: u64,
        off: u64,
        count_buf: u64,
        count_off: u64,
        max_count: u32,
        stride: u32,
        ctx: &mut ExecCtx,
    ) {
        let Some(cbi) = dec(count_buf, B_BUF) else {
            return;
        };
        let cdata = self.vk.buf_data(cbi).to_vec();
        let co = count_off as usize;
        let mut cb4 = [0u8; 4];
        for k in 0..4 {
            cb4[k] = *cdata.get(co + k).unwrap_or(&0);
        }
        let n = u32::from_le_bytes(cb4).min(max_count);
        self.vk_draw_mesh_indirect(buf, off, n, stride, ctx);
    }

    fn vk_dispatch(&mut self, gx: u32, gy: u32, gz: u32, ctx: &mut ExecCtx) {
        let Some(pipe) = ctx.pipe.clone() else { return };
        let Some(module) = pipe.compute.clone() else {
            return;
        };
        let ws = module.workgroup_size;
        let built = self.vk_build_externals(&module, &ctx.sets, &ctx.push, &ctx.input_textures);
        let total_x = (gx.max(1) as usize) * (ws[0] as usize);
        let total_y = (gy.max(1) as usize) * (ws[1] as usize);
        let total_z = (gz.max(1) as usize) * (ws[2] as usize);
        if total_x.saturating_mul(total_y).saturating_mul(total_z) > (1 << 22) {
            return;
        }
        let mut local_index = 0u32;
        let mut scratch = crate::spirv::Scratch::default();
        let shared_vars: Vec<u32> = module
            .vars()
            .iter()
            .filter(|(_, i)| i.storage == 4)
            .map(|(v, _)| *v)
            .collect();
        for gz2 in 0..gz.max(1) {
            for gy2 in 0..gy.max(1) {
                for gx2 in 0..gx.max(1) {
                    for &sv in &shared_vars {
                        if let Some(cell) = built.buffers.get(&sv) {
                            cell.borrow_mut().fill(0);
                        }
                    }
                    for lz in 0..ws[2] {
                        for ly in 0..ws[1] {
                            for lx in 0..ws[0] {
                                let mut sctx = SpirvCtx::default();
                                sctx.externals = built.buffers.clone();
                                sctx.phys = built.phys.clone();
                                sctx.textures = built.textures.clone();
                                sctx.samplers = built.samplers.clone();
                                sctx.accels = built.accels.clone();
                                sctx.global_id =
                                    [gx2 * ws[0] + lx, gy2 * ws[1] + ly, gz2 * ws[2] + lz];
                                sctx.local_id = [lx, ly, lz];
                                sctx.workgroup_id = [gx2, gy2, gz2];
                                sctx.num_workgroups = [gx.max(1), gy.max(1), gz.max(1)];
                                sctx.local_index = local_index;
                                let _ = crate::spirv::run_reuse(&module, 5, sctx, &mut scratch);
                                local_index += 1;
                            }
                        }
                    }
                }
            }
        }
        self.vk_apply_writebacks(&built);
    }

    fn vk_project(&self, v: &PVtx, vp: [f32; 6], area: (i32, i32, u32, u32)) -> Option<[f32; 3]> {
        let w = v.pos[3];
        if w.abs() < 1e-12 {
            return None;
        }
        let nx = v.pos[0] / w;
        let ny = v.pos[1] / w;
        let nz = v.pos[2] / w;
        let x = vp[0] + (nx + 1.0) * 0.5 * vp[2];
        let y = vp[1] + (ny + 1.0) * 0.5 * vp[3];
        let z = vp[4] + (nz + 1.0) * 0.5 * (vp[5] - vp[4]);
        let _ = area;
        Some([x, y, z])
    }

    fn vk_raster_tri(
        &mut self,
        va: &PVtx,
        vb: &PVtx,
        vc: &PVtx,
        pipe: &PipeSnap,
        ctx: &mut ExecCtx,
    ) {
        let vp = self.vk_viewport(pipe, ctx);
        let clipped = clip_tri(va, vb, vc);
        // Fan-triangulate the clipped polygon (clipping can produce quads+).
        for i in 1..clipped.len().saturating_sub(1) {
            let (a, b, c) = (&clipped[0], &clipped[i], &clipped[i + 1]);
            let Some(pa) = self.vk_project(a, vp, ctx.area) else {
                continue;
            };
            let Some(pb) = self.vk_project(b, vp, ctx.area) else {
                continue;
            };
            let Some(pc) = self.vk_project(c, vp, ctx.area) else {
                continue;
            };
            let area2 = (pb[0] - pa[0]) * (pc[1] - pa[1]) - (pb[1] - pa[1]) * (pc[0] - pa[0]);
            if area2.abs() < 1e-9 {
                continue;
            }
            let front = if pipe.front_face == 1 {
                area2 > 0.0
            } else {
                area2 < 0.0
            };
            let dldx = [
                (pb[1] - pc[1]) / area2,
                (pc[1] - pa[1]) / area2,
                (pa[1] - pb[1]) / area2,
            ];
            let dldy = [
                (pc[0] - pb[0]) / area2,
                (pa[0] - pc[0]) / area2,
                (pb[0] - pa[0]) / area2,
            ];
            if pipe.cull != 0 {
                match pipe.cull {
                    1 => {
                        if front {
                            continue;
                        }
                    }
                    2 => {
                        if !front {
                            continue;
                        }
                    }
                    3 => continue,
                    _ => {}
                }
            }
            if pipe.poly == 1 {
                self.vk_raster_line(a, b, pipe, ctx);
                self.vk_raster_line(b, c, pipe, ctx);
                self.vk_raster_line(c, a, pipe, ctx);
                continue;
            }
            if pipe.poly == 2 {
                self.vk_raster_point(a, pipe, ctx);
                self.vk_raster_point(b, pipe, ctx);
                self.vk_raster_point(c, pipe, ctx);
                continue;
            }
            let (img_w, img_h) = self.vk_target_size(ctx);
            let sci = self.vk_scissor(ctx, img_w, img_h);
            let samples = self.vk_samples(ctx, pipe);
            let positions = sample_positions(samples);
            let min_x = (floorf(pa[0].min(pb[0]).min(pc[0])) as i32).max(sci.0);
            let max_x = (ceilf(pa[0].max(pb[0]).max(pc[0])) as i32).min(sci.0 + sci.2 as i32);
            let min_y = (floorf(pa[1].min(pb[1]).min(pc[1])) as i32).max(sci.1);
            let max_y = (ceilf(pa[1].max(pb[1]).max(pc[1])) as i32).min(sci.1 + sci.3 as i32);
            let built = match &pipe.frag {
                Some(m) => self.vk_build_externals(m, &ctx.sets, &ctx.push, &ctx.input_textures),
                None => BuiltExternals::default(),
            };
            for y in min_y..max_y {
                for x in min_x..max_x {
                    for (si, (dx, dy)) in positions.iter().enumerate() {
                        let (fx, fy) = (x as f32 + dx, y as f32 + dy);
                        let e = |p: [f32; 3], q: [f32; 3]| {
                            (q[0] - p[0]) * (fy - p[1]) - (q[1] - p[1]) * (fx - p[0])
                        };
                        let (w0, w1, w2) =
                            (e(pb, pc) / area2, e(pc, pa) / area2, e(pa, pb) / area2);
                        if w0 < -1e-6 || w1 < -1e-6 || w2 < -1e-6 {
                            continue;
                        }
                        let z = w0 * pa[2] + w1 * pb[2] + w2 * pc[2];
                        let invw = w0 * a.invw + w1 * b.invw + w2 * c.invw;
                        let (colors, frag_depth, discarded) = self.vk_shade(
                            a,
                            b,
                            c,
                            w0,
                            w1,
                            w2,
                            invw,
                            fx,
                            fy,
                            z,
                            pipe,
                            ctx,
                            &built,
                            [dldx, dldy],
                        );
                        if discarded {
                            continue;
                        }
                        let zt = frag_depth.unwrap_or(z);
                        let dz = (pa[2] * dldx[0] + pb[2] * dldx[1] + pc[2] * dldx[2]).abs()
                            .max((pa[2] * dldy[0] + pb[2] * dldy[1] + pc[2] * dldy[2]).abs());
                        if !self.vk_depth_stencil(ctx, pipe, x, y, si as u32, zt, dz, front) {
                            continue;
                        }
                        if pipe.a2c {
                            let cov = colors.first().map_or(0.0, |c| c[3]) * samples as f32;
                            if (si as f32 + 0.5) > cov {
                                continue;
                            }
                        }
                        self.vk_write_frag(ctx, pipe, x, y, si as u32, &colors);
                    }
                }
            }
            self.vk_apply_writebacks(&built);
        }
    }

    fn vk_raster_line(&mut self, va: &PVtx, vb: &PVtx, pipe: &PipeSnap, ctx: &mut ExecCtx) {
        let vp = self.vk_viewport(pipe, ctx);
        let Some(pa) = self.vk_project(va, vp, ctx.area) else {
            return;
        };
        let Some(pb) = self.vk_project(vb, vp, ctx.area) else {
            return;
        };
        let width = if pipe.dyn_line_width {
            ctx.line_width_dyn.unwrap_or(pipe.line_width)
        } else {
            pipe.line_width
        }
        .clamp(1.0, 64.0);
        let samples = self.vk_samples(ctx, pipe);
        let positions = sample_positions(samples);
        let built = match &pipe.frag {
            Some(m) => self.vk_build_externals(m, &ctx.sets, &ctx.push, &ctx.input_textures),
            None => BuiltExternals::default(),
        };
        if width <= 1.0 {
            let n = ((pb[0] - pa[0]).abs().max((pb[1] - pa[1]).abs()).max(1.0)) as i32;
            for (si, (dx, dy)) in positions.iter().enumerate() {
                for i in 0..=n {
                    let t = i as f32 / n as f32;
                    let (w0, w1) = (1.0 - t, t);
                    let z = w0 * pa[2] + w1 * pb[2];
                    let fx = pa[0] * w0 + pb[0] * w1 + (dx - 0.5);
                    let fy = pa[1] * w0 + pb[1] * w1 + (dy - 0.5);
                    let (x, y) = (floorf(fx) as i32, floorf(fy) as i32);
                    let invw = w0 * va.invw + w1 * vb.invw;
                    let (colors, frag_depth, discarded) = self.vk_shade(
                        va,
                        vb,
                        va,
                        w0,
                        w1,
                        0.0,
                        invw,
                        fx,
                        fy,
                        z,
                        pipe,
                        ctx,
                        &built,
                        [[0.0; 3]; 2],
                    );
                    if discarded {
                        continue;
                    }
                    let zt = frag_depth.unwrap_or(z);
                    if !self.vk_depth_stencil(ctx, pipe, x, y, si as u32, zt, 0.0, true) {
                        continue;
                    }
                    self.vk_write_frag(ctx, pipe, x, y, si as u32, &colors);
                }
            }
            self.vk_apply_writebacks(&built);
            return;
        }
        // Wide line: distance-to-segment coverage over the expanded bounding box.
        let (img_w, img_h) = self.vk_target_size(ctx);
        let sci = self.vk_scissor(ctx, img_w, img_h);
        let half = width / 2.0;
        let min_x = (floorf(pa[0].min(pb[0]) - half) as i32).max(sci.0);
        let max_x = (ceilf(pa[0].max(pb[0]) + half) as i32).min(sci.0 + sci.2 as i32);
        let min_y = (floorf(pa[1].min(pb[1]) - half) as i32).max(sci.1);
        let max_y = (ceilf(pa[1].max(pb[1]) + half) as i32).min(sci.1 + sci.3 as i32);
        let (dxv, dyv) = (pb[0] - pa[0], pb[1] - pa[1]);
        let len2 = dxv * dxv + dyv * dyv;
        for y in min_y..max_y {
            for x in min_x..max_x {
                for (si, (dx, dy)) in positions.iter().enumerate() {
                    let (fx, fy) = (x as f32 + dx, y as f32 + dy);
                    let t = if len2 > 1e-12 {
                        (((fx - pa[0]) * dxv + (fy - pa[1]) * dyv) / len2).clamp(0.0, 1.0)
                    } else {
                        0.0
                    };
                    let (cx, cy) = (pa[0] + dxv * t, pa[1] + dyv * t);
                    let dist = sqrtf((fx - cx) * (fx - cx) + (fy - cy) * (fy - cy));
                    if dist > half {
                        continue;
                    }
                    let (w0, w1) = (1.0 - t, t);
                    let z = w0 * pa[2] + w1 * pb[2];
                    let invw = w0 * va.invw + w1 * vb.invw;
                    let (colors, frag_depth, discarded) = self.vk_shade(
                        va,
                        vb,
                        va,
                        w0,
                        w1,
                        0.0,
                        invw,
                        fx,
                        fy,
                        z,
                        pipe,
                        ctx,
                        &built,
                        [[0.0; 3]; 2],
                    );
                    if discarded {
                        continue;
                    }
                    let zt = frag_depth.unwrap_or(z);
                    if !self.vk_depth_stencil(ctx, pipe, x, y, si as u32, zt, 0.0, true) {
                        continue;
                    }
                    self.vk_write_frag(ctx, pipe, x, y, si as u32, &colors);
                }
            }
        }
        self.vk_apply_writebacks(&built);
    }

    fn vk_raster_point(&mut self, v: &PVtx, pipe: &PipeSnap, ctx: &mut ExecCtx) {
        let vp = self.vk_viewport(pipe, ctx);
        let Some(p) = self.vk_project(v, vp, ctx.area) else {
            return;
        };
        let size = v.point_size.clamp(1.0, 1024.0);
        let samples = self.vk_samples(ctx, pipe);
        let positions = sample_positions(samples);
        let built = match &pipe.frag {
            Some(m) => self.vk_build_externals(m, &ctx.sets, &ctx.push, &ctx.input_textures),
            None => BuiltExternals::default(),
        };
        let (img_w, img_h) = self.vk_target_size(ctx);
        let sci = self.vk_scissor(ctx, img_w, img_h);
        let half = size / 2.0;
        let min_x = (floorf(p[0] - half) as i32).max(sci.0);
        let max_x = (ceilf(p[0] + half) as i32).min(sci.0 + sci.2 as i32);
        let min_y = (floorf(p[1] - half) as i32).max(sci.1);
        let max_y = (ceilf(p[1] + half) as i32).min(sci.1 + sci.3 as i32);
        for y in min_y..max_y {
            for x in min_x..max_x {
                for (si, (dx, dy)) in positions.iter().enumerate() {
                    let (fx, fy) = (x as f32 + dx, y as f32 + dy);
                    if fx < p[0] - half
                        || fx >= p[0] + half
                        || fy < p[1] - half
                        || fy >= p[1] + half
                    {
                        continue;
                    }
                    let (colors, frag_depth, discarded) = self.vk_shade(
                        v,
                        v,
                        v,
                        1.0,
                        0.0,
                        0.0,
                        v.invw,
                        fx,
                        fy,
                        p[2],
                        pipe,
                        ctx,
                        &built,
                        [[0.0; 3]; 2],
                    );
                    if discarded {
                        continue;
                    }
                    let zt = frag_depth.unwrap_or(p[2]);
                    if !self.vk_depth_stencil(ctx, pipe, x, y, si as u32, zt, 0.0, true) {
                        continue;
                    }
                    self.vk_write_frag(ctx, pipe, x, y, si as u32, &colors);
                }
            }
        }
        self.vk_apply_writebacks(&built);
    }

    fn vk_viewport(&self, pipe: &PipeSnap, ctx: &ExecCtx) -> [f32; 6] {
        if pipe.dyn_vp {
            if let Some(v) = ctx.viewport {
                return v;
            }
        }
        if let Some(v) = pipe.vp {
            return v;
        }
        let (ax, ay, aw, ah) = ctx.area;
        [ax as f32, ay as f32, aw as f32, ah as f32, 0.0, 1.0]
    }

    fn vk_target_size(&self, ctx: &ExecCtx) -> (i32, i32) {
        if let Some(&t) = ctx.targets.first() {
            if let Some(im) = self.vk.images.get(t).and_then(|x| x.as_ref()) {
                return (im.w as i32, im.h as i32);
            }
        }
        if let Some(t) = ctx.depth_target {
            if let Some(im) = self.vk.images.get(t).and_then(|x| x.as_ref()) {
                return (im.w as i32, im.h as i32);
            }
        }
        (ctx.area.2 as i32, ctx.area.3 as i32)
    }

    fn vk_scissor(&self, ctx: &ExecCtx, img_w: i32, img_h: i32) -> (i32, i32, u32, u32) {
        let base = if let Some(s) = ctx.scissor {
            if ctx.pipe.as_ref().map_or(false, |p| p.dyn_scissor) {
                s
            } else {
                ctx.area
            }
        } else {
            ctx.area
        };
        let x0 = base.0.max(0);
        let y0 = base.1.max(0);
        let x1 = (base.0 + base.2 as i32).min(img_w);
        let y1 = (base.1 + base.3 as i32).min(img_h);
        (x0, y0, (x1 - x0).max(0) as u32, (y1 - y0).max(0) as u32)
    }

    fn vk_samples(&self, ctx: &ExecCtx, pipe: &PipeSnap) -> u32 {
        if let Some(&t) = ctx.targets.first() {
            if let Some(im) = self.vk.images.get(t).and_then(|x| x.as_ref()) {
                return im.samples.max(1);
            }
        }
        if let Some(t) = ctx.depth_target {
            if let Some(im) = self.vk.images.get(t).and_then(|x| x.as_ref()) {
                return im.samples.max(1);
            }
        }
        pipe.samples.max(1)
    }

    fn vk_depth_stencil(
        &mut self,
        ctx: &ExecCtx,
        pipe: &PipeSnap,
        x: i32,
        y: i32,
        sample: u32,
        z: f32,
        dz: f32,
        front: bool,
    ) -> bool {
        // Polygon offset (depth bias): biased depth for both test and write.
        let z = z + (pipe.depth_bias + pipe.depth_slope * dz) * (1.0 / 16777216.0);
        let occ = ctx.occ;
        let count_occ = |vk: &mut VkState| {
            if let Some((pi, id)) = occ {
                if let Some(q) = vk.queries.get_mut(pi).and_then(|x| x.as_mut()) {
                    if (id as usize) < q.results.len() {
                        q.results[id as usize] += 1;
                    }
                }
            }
        };
        let Some(dt) = ctx.depth_target else {
            count_occ(&mut self.vk);
            return true;
        };
        let (w, h, fmt, samples) = match self.vk.images.get(dt).and_then(|v| v.as_ref()) {
            Some(im) => (im.w as i32, im.h as i32, im.format, im.samples.max(1)),
            None => return true,
        };
        if x < 0 || y < 0 || x >= w || y >= h {
            return false;
        }
        let px = (y * w + x) as usize * samples as usize + sample as usize
            + (ctx.view_index as usize) * ((w * h) as usize) * (samples as usize);
        let cur_depth = depth_read(&self.vk.img_data(dt), px, fmt);
        let cur_stencil = self
            .vk
            .images
            .get(dt)
            .and_then(|v| v.as_ref())
            .and_then(|im| im.stencil.get(px).copied())
            .unwrap_or(0);
        let (refv, cmp_mask, write_mask, ops) = if front {
            (
                ctx.stencil_ref_front,
                ctx.stencil_cmp_mask_front,
                ctx.stencil_write_mask_front,
                pipe.st_front,
            )
        } else {
            (
                ctx.stencil_ref_back,
                ctx.stencil_cmp_mask_back,
                ctx.stencil_write_mask_back,
                pipe.st_back,
            )
        };
        let stencil_pass = if pipe.stencil_test {
            cmp_u(ops.3, refv & cmp_mask, u32::from(cur_stencil) & cmp_mask)
        } else {
            true
        };
        let depth_pass = if pipe.depth_test {
            cmp_f(pipe.depth_cmp, z, cur_depth)
        } else {
            true
        };
        if pipe.stencil_test {
            let op = if !stencil_pass {
                ops.0
            } else if !depth_pass {
                ops.2
            } else {
                ops.1
            };
            let nv = stencil_apply(op, cur_stencil, refv, write_mask);
            let st = self.vk.img_stencil_mut(dt);
            if px < st.len() {
                st[px] = nv;
            }
        }
        if !stencil_pass || !depth_pass {
            return false;
        }
        count_occ(&mut self.vk);
        if pipe.depth_write {
            let (cell, lo, hi) = self.vk.img_cell(dt);
            let mut guard = cell.borrow_mut();
            let d = &mut guard[lo..hi];
            depth_write(d, px, fmt, z);
        }
        true
    }

    fn vk_shade(
        &mut self,
        a: &PVtx,
        b: &PVtx,
        c: &PVtx,
        w0: f32,
        w1: f32,
        w2: f32,
        invw: f32,
        x: f32,
        y: f32,
        z: f32,
        pipe: &PipeSnap,
        _ctx: &ExecCtx,
        built: &BuiltExternals,
        grads: [[f32; 3]; 2],
    ) -> (Vec<[f32; 4]>, Option<f32>, bool) {
        let interp = |loc: u32| -> Option<Vec<Scalar>> {
            let parts = [(&a.vary, w0), (&b.vary, w1), (&c.vary, w2)];
            let mut acc: Option<Vec<f32>> = None;
            for (v, w) in parts {
                if let Some(vals) = v.get(&loc) {
                    let a2 = acc.get_or_insert_with(|| alloc::vec![0.0f32; vals.len()]);
                    if a2.len() < vals.len() {
                        a2.resize(vals.len(), 0.0);
                    }
                    for (i, val) in vals.iter().enumerate() {
                        a2[i] += val * w;
                    }
                }
            }
            acc.map(|v| {
                let d = if invw.abs() > 1e-12 { invw } else { 1.0 };
                v.iter().map(|s| Scalar::F(s / d)).collect()
            })
        };
        let fallback = interp(0)
            .map(|v| {
                let g = |i: usize| v.get(i).map_or(if i == 3 { 1.0 } else { 0.0 }, |s| s.f());
                [g(0), g(1), g(2), g(3)]
            })
            .unwrap_or([1.0, 0.0, 1.0, 1.0]);
        let Some(module) = &pipe.frag else {
            return (alloc::vec![fallback], None, false);
        };
        let mut sctx = SpirvCtx::default();
        sctx.frag_coord = [x, y, z, 1.0];
        sctx.point_coord = [x - floorf(x), y - floorf(y)];
        for (&var, info) in module.vars() {
            if info.storage == 1 {
                if let Some(loc) = module.location(var) {
                    if let Some(vals) = interp(loc) {
                        let mut v = vals;
                        v.resize(module.scalar_count(info.pointee).max(1), Scalar::F(0.0));
                        sctx.inputs.insert(var, v);
                    }
                }
            }
        }
        // Analytic screen-space derivatives of each varying (perspective-correct):
        // A = N/D with N = sum(lambda_i * a_i * invw_i), D = sum(lambda_i * invw_i).
        {
            let ws = [w0, w1, w2];
            let invws = [a.invw, b.invw, c.invw];
            let varys = [&a.vary, &b.vary, &c.vary];
            for (&var, info) in module.vars() {
                if info.storage != 1 {
                    continue;
                }
                let Some(loc) = module.location(var) else {
                    continue;
                };
                let ncomp = module.scalar_count(info.pointee).max(1);
                let get = |vi: usize, ci: usize| -> f32 {
                    varys[vi]
                        .get(&loc)
                        .and_then(|v| v.get(ci).copied())
                        .unwrap_or(0.0)
                };
                let dden = |g: [f32; 3]| invws[0] * g[0] + invws[1] * g[1] + invws[2] * g[2];
                let (ddx, ddy) = (dden(grads[0]), dden(grads[1]));
                let mut dvx = Vec::with_capacity(ncomp);
                let mut dvy = Vec::with_capacity(ncomp);
                for ci in 0..ncomp {
                    let n_val: f32 = (0..3).map(|vi| ws[vi] * get(vi, ci)).sum();
                    let ndx: f32 = (0..3).map(|vi| grads[0][vi] * get(vi, ci)).sum();
                    let ndy: f32 = (0..3).map(|vi| grads[1][vi] * get(vi, ci)).sum();
                    let inv_d2 = if invw.abs() > 1e-12 {
                        1.0 / (invw * invw)
                    } else {
                        0.0
                    };
                    dvx.push((ndx * invw - n_val * ddx) * inv_d2);
                    dvy.push((ndy * invw - n_val * ddy) * inv_d2);
                }
                sctx.derivatives.insert(var, (dvx, dvy));
            }
        }
        sctx.externals = built.buffers.clone();
        sctx.textures = built.textures.clone();
        sctx.samplers = built.samplers.clone();
        sctx.view_index = _ctx.view_index;
        let run_res = {
            let mut sc = _ctx.scratch.borrow_mut();
            crate::spirv::run_reuse(module, 4, sctx, &mut sc)
        };
        match run_res {
            Ok((outcome, discarded)) => {
                if discarded {
                    return (Vec::new(), None, true);
                }
                let frag_depth = module.output_builtin(22).and_then(|(var, off, ty)| {
                    outcome.read_at_var(module, var, off, ty).first().map(|s| s.f())
                });
                let mut colors: Vec<[f32; 4]> = alloc::vec![fallback; 1];
                let mut found = false;
                for (&var, info) in module.vars() {
                    if info.storage == 3 {
                        if let Some(loc) = module.location(var) {
                            let vals = outcome.read_at_var(module, var, 0, info.pointee);
                            let g = |i: usize| {
                                vals.get(i)
                                    .map_or(if i == 3 { 1.0 } else { 0.0 }, |s| s.f())
                            };
                            let col = [g(0), g(1), g(2), g(3)];
                            if (loc as usize) >= colors.len() {
                                colors.resize(loc as usize + 1, fallback);
                            }
                            colors[loc as usize] = col;
                            found = true;
                        }
                    }
                }
                if !found {
                    if let Some((var, off, ty)) = module.output_location(0) {
                        let vals = outcome.read_at_var(module, var, off, ty);
                        let g = |i: usize| {
                            vals.get(i)
                                .map_or(if i == 3 { 1.0 } else { 0.0 }, |s| s.f())
                        };
                        colors[0] = [g(0), g(1), g(2), g(3)];
                    }
                }
                (colors, frag_depth, false)
            }
            Err(()) => (alloc::vec![fallback], None, false),
        }
    }

    fn vk_write_frag(
        &mut self,
        ctx: &ExecCtx,
        pipe: &PipeSnap,
        x: i32,
        y: i32,
        sample: u32,
        colors: &[[f32; 4]],
    ) {
        for (i, &t) in ctx.targets.iter().enumerate() {
            let Some(&color) = colors.get(i) else {
                continue;
            };
            if color[0].is_nan() {
                continue;
            }
            let (w, h, fmt, samples) = match self.vk.images.get(t).and_then(|v| v.as_ref()) {
                Some(im) => (im.w as i32, im.h as i32, im.format, im.samples.max(1)),
                None => continue,
            };
            if x < 0 || y < 0 || x >= w || y >= h {
                continue;
            }
            let px = (y * w + x) as usize * samples as usize + sample as usize
                + (ctx.view_index as usize) * ((w * h) as usize) * (samples as usize);
            let (cell, lo, hi) = self.vk.img_cell(t);
            let mut guard = cell.borrow_mut();
            let d = &mut guard[lo..hi];
            if pipe.logic_op >= 0 && (fmt == 37 || fmt == 44) {
                // Logic ops on the integer framebuffer values (UNORM8 formats).
                let dstb = [
                    *d.get(px * 4).unwrap_or(&0),
                    *d.get(px * 4 + 1).unwrap_or(&0),
                    *d.get(px * 4 + 2).unwrap_or(&0),
                    *d.get(px * 4 + 3).unwrap_or(&0),
                ];
                let mut tmp = [0u8; 4];
                write_color(&mut tmp[..], 0, fmt, color);
                let srcb = tmp;
                let op = pipe.logic_op as u32;
                let mut rb = [0u8; 4];
                for k in 0..4 {
                    let (sv, dv) = (srcb[k], dstb[k]);
                    // VkLogicOp values: CLEAR SET COPY COPY_INVERTED NO_OP INVERT
                    // AND NAND OR NOR XOR EQUIVALENT AND_REVERSE AND_INVERTED
                    // OR_REVERSE OR_INVERTED are Vulkan-ordered differently:
                    // 0 CLEAR, 1 AND, 2 AND_REVERSE, 3 COPY, 4 AND_INVERTED,
                    // 5 NO_OP, 6 XOR, 7 OR, 8 NOR, 9 EQUIVALENT, 10 INVERT,
                    // 11 OR_REVERSE, 12 COPY_INVERTED, 13 OR_INVERTED, 14 NAND, 15 SET
                    rb[k] = match op {
                        0 => 0,
                        1 => sv & dv,
                        2 => sv & !dv,
                        3 => sv,
                        4 => !sv & dv,
                        5 => dv,
                        6 => sv ^ dv,
                        7 => sv | dv,
                        8 => !(sv | dv),
                        9 => !(sv ^ dv),
                        10 => !dv,
                        11 => sv | !dv,
                        12 => !sv,
                        13 => !sv | dv,
                        14 => !(sv & dv),
                        _ => 0xFF,
                    };
                }
                let out = if fmt == 44 {
                    [rb[2] as f32 / 255.0, rb[1] as f32 / 255.0, rb[0] as f32 / 255.0, rb[3] as f32 / 255.0]
                } else {
                    [rb[0] as f32 / 255.0, rb[1] as f32 / 255.0, rb[2] as f32 / 255.0, rb[3] as f32 / 255.0]
                };
                write_color(d, px, fmt, out);
            } else if pipe.blend {
                let dst = read_color(d, px, fmt);
                let mut out = [0.0f32; 4];
                for k in 0..3 {
                    out[k] = color[k] * blend_factor(pipe.blend_s, color, dst, k)
                        + dst[k] * blend_factor(pipe.blend_d, color, dst, k);
                }
                out[3] = color[3] * blend_factor(pipe.blend_s, color, dst, 3)
                    + dst[3] * blend_factor(pipe.blend_d, color, dst, 3);
                write_color(d, px, fmt, out);
            } else {
                write_color(d, px, fmt, color);
            }
        }
    }
}

fn read_u32_at(b: &[u8], o: usize) -> u32 {
    u32::from_le_bytes([
        *b.get(o).unwrap_or(&0),
        *b.get(o + 1).unwrap_or(&0),
        *b.get(o + 2).unwrap_or(&0),
        *b.get(o + 3).unwrap_or(&0),
    ])
}
fn read_u64_at(b: &[u8], o: usize) -> u64 {
    u64::from_le_bytes([
        *b.get(o).unwrap_or(&0),
        *b.get(o + 1).unwrap_or(&0),
        *b.get(o + 2).unwrap_or(&0),
        *b.get(o + 3).unwrap_or(&0),
        *b.get(o + 4).unwrap_or(&0),
        *b.get(o + 5).unwrap_or(&0),
        *b.get(o + 6).unwrap_or(&0),
        *b.get(o + 7).unwrap_or(&0),
    ])
}
fn invert_affine(m: &[f32; 12]) -> [f32; 12] {
    let (a, b, c) = (m[0], m[1], m[2]);
    let (d, e, f) = (m[4], m[5], m[6]);
    let (g, h, i) = (m[8], m[9], m[10]);
    let det = a * (e * i - f * h) - b * (d * i - f * g) + c * (d * h - e * g);
    if det.abs() < 1e-20 {
        return [1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0];
    }
    let inv = 1.0 / det;
    let r00 = (e * i - f * h) * inv;
    let r01 = (c * h - b * i) * inv;
    let r02 = (b * f - c * e) * inv;
    let r10 = (f * g - d * i) * inv;
    let r11 = (a * i - c * g) * inv;
    let r12 = (c * d - a * f) * inv;
    let r20 = (d * h - e * g) * inv;
    let r21 = (b * g - a * h) * inv;
    let r22 = (a * e - b * d) * inv;
    let (tx, ty, tz) = (m[3], m[7], m[11]);
    [
        r00,
        r01,
        r02,
        -(r00 * tx + r01 * ty + r02 * tz),
        r10,
        r11,
        r12,
        -(r10 * tx + r11 * ty + r12 * tz),
        r20,
        r21,
        r22,
        -(r20 * tx + r21 * ty + r22 * tz),
    ]
}

fn cv_is_true(module: &Module, var: u32, bytes: &[u8], i: usize) -> bool {
    let info = &module.vars()[&var];
    let stride = module.array_stride_of(info.pointee).max(1);
    let elem = module.array_elem(info.pointee).unwrap_or(info.pointee);
    module
        .read_at(elem, bytes, i * stride)
        .first()
        .map_or(false, |v| v.u() != 0)
}

fn cmp_f(op: u32, a: f32, b: f32) -> bool {
    match op {
        0 => false,
        1 => a < b,
        2 => (a - b).abs() < 1e-7,
        3 => a <= b,
        4 => a > b,
        5 => (a - b).abs() >= 1e-7,
        6 => a >= b,
        _ => true,
    }
}
fn cmp_u(op: u32, a: u32, b: u32) -> bool {
    match op {
        0 => false,
        1 => a < b,
        2 => a == b,
        3 => a <= b,
        4 => a > b,
        5 => a != b,
        6 => a >= b,
        _ => true,
    }
}
fn stencil_apply(op: u32, cur: u8, reference: u32, write_mask: u32) -> u8 {
    let nv: u32 = match op {
        1 => 0,
        2 => reference & 0xff,
        3 => (u32::from(cur) + 1).min(0xff),
        4 => u32::from(cur).saturating_sub(1),
        5 => !u32::from(cur) & 0xff,
        6 => u32::from(cur).wrapping_add(1) & 0xff,
        7 => u32::from(cur).wrapping_sub(1) & 0xff,
        _ => u32::from(cur),
    };
    let m = write_mask & 0xff;
    (((u32::from(cur) & !m) | (nv & m)) & 0xff) as u8
}
fn sample_positions(n: u32) -> Vec<(f32, f32)> {
    match n {
        0 | 1 => alloc::vec![(0.5, 0.5)],
        2 => alloc::vec![(0.25, 0.25), (0.75, 0.75)],
        4 => alloc::vec![
            (0.375, 0.375),
            (0.625, 0.125),
            (0.125, 0.625),
            (0.875, 0.875)
        ],
        _ => (0..n)
            .map(|i| {
                let fx = ((i as f32) * 0.6180339887 + 0.5) % 1.0;
                let fy = ((i as f32) * 0.3819660113 + 0.25) % 1.0;
                (0.0625 + fx * 0.875, 0.0625 + fy * 0.875)
            })
            .collect(),
    }
}

/// Subdivision fractions along one tessellation edge for a spacing mode
/// (1=equal, 2=fractional_even, 3=fractional_odd), per the GL/Vulkan spec:
/// effective level n (even/odd rounded up), n-2 equal long segments plus two
/// symmetric short segments whose length shrinks as the level approaches n-2.
fn edge_fractions(level: f32, spacing: u32) -> Vec<f32> {
    if !level.is_finite() {
        return alloc::vec![0.0, 1.0];
    }
    match spacing {
        2 => {
            let f = level.clamp(2.0, 64.0);
            let mut n = ceilf(f) as i32;
            if n % 2 == 1 {
                n += 1;
            }
            frac_edge(f, n)
        }
        3 => {
            let f = level.clamp(1.0, 63.0);
            let mut n = ceilf(f) as i32;
            if n % 2 == 0 {
                n += 1;
            }
            frac_edge(f, n)
        }
        _ => {
            let n = (ceilf(level.clamp(1.0, 64.0)) as i32).max(1);
            (0..=n).map(|i| i as f32 / n as f32).collect()
        }
    }
}
fn frac_edge(f: f32, n: i32) -> Vec<f32> {
    if n <= 1 {
        return alloc::vec![0.0, 1.0];
    }
    let l = 1.0 / f;
    let d = (f - (n - 2) as f32).max(0.0);
    let s = (d / 2.0) * l;
    let mut out: Vec<f32> = alloc::vec![0.0];
    if s > 1e-6 {
        out.push(s);
    }
    for i in 1..=(n - 2) {
        out.push(s + i as f32 * l);
    }
    out.push(1.0);
    out.dedup_by(|a, b| (*a - *b).abs() < 1e-6);
    out
}
fn union_fracs(sets: &[Vec<f32>]) -> Vec<f32> {
    let mut all: Vec<f32> = Vec::new();
    for set in sets {
        all.extend(set.iter().copied());
    }
    all.sort_by(|a, b| a.partial_cmp(b).unwrap_or(core::cmp::Ordering::Equal));
    all.dedup_by(|a, b| (*a - *b).abs() < 1e-6);
    if all.is_empty() {
        all.push(0.0);
        all.push(1.0);
    }
    all
}

#[derive(Clone, Copy)]
enum Prim {
    Tri(usize, usize, usize),
    Line(usize, usize),
    Point(usize),
}

/// Input primitive index lists for a geometry shader, in gl_in[] order.
fn assemble_gs_inputs(n: usize, topology: u32) -> Vec<Vec<usize>> {
    let mut out: Vec<Vec<usize>> = Vec::new();
    match topology {
        0 => {
            for i in 0..n {
                out.push(alloc::vec![i]);
            }
        }
        1 => {
            for i in (0..n).step_by(2) {
                if i + 1 < n {
                    out.push(alloc::vec![i, i + 1]);
                }
            }
        }
        2 => {
            for i in 1..n {
                out.push(alloc::vec![i - 1, i]);
            }
        }
        3 => {
            for i in (0..n).step_by(3) {
                if i + 2 < n {
                    out.push(alloc::vec![i, i + 1, i + 2]);
                }
            }
        }
        4 => {
            for i in 2..n {
                out.push(alloc::vec![i - 2, i - 1, i]);
            }
        }
        5 => {
            for i in 2..n {
                out.push(alloc::vec![0, i - 1, i]);
            }
        }
        6 => {
            for i in (0..n).step_by(4) {
                if i + 3 < n {
                    out.push(alloc::vec![i, i + 1, i + 2, i + 3]);
                }
            }
        }
        7 => {
            for i in (0..n.saturating_sub(3)).step_by(2) {
                out.push(alloc::vec![i, i + 1, i + 2, i + 3]);
            }
        }
        8 => {
            for i in (0..n).step_by(6) {
                if i + 5 < n {
                    out.push((i..i + 6).collect());
                }
            }
        }
        9 => {
            let mut i = 0;
            while i + 5 < n {
                out.push((i..i + 6).collect());
                i += 2;
            }
        }
        _ => {}
    }
    out
}

fn assemble(verts: &[PVtx], topology: u32, poly: u32) -> Vec<Prim> {
    let n = verts.len();
    let mut out = Vec::new();
    if poly == 2 || topology == 0 {
        for i in 0..n {
            out.push(Prim::Point(i));
        }
        return out;
    }
    match topology {
        1 => {
            for i in (0..n).step_by(2) {
                if i + 1 < n {
                    out.push(Prim::Line(i, i + 1));
                }
            }
        }
        2 => {
            for i in 1..n {
                out.push(Prim::Line(i - 1, i));
            }
        }
        3 => {
            for i in (0..n).step_by(3) {
                if i + 2 < n {
                    out.push(Prim::Tri(i, i + 1, i + 2));
                }
            }
        }
        4 => {
            for i in 2..n {
                if i % 2 == 0 {
                    out.push(Prim::Tri(i - 2, i - 1, i));
                } else {
                    out.push(Prim::Tri(i - 1, i - 2, i));
                }
            }
        }
        5 => {
            for i in 2..n {
                out.push(Prim::Tri(0, i - 1, i));
            }
        }
        _ => {}
    }
    out
}

fn plane_dist(v: &PVtx, plane: usize) -> f32 {
    let p = &v.pos;
    match plane {
        0 => p[0] + p[3],
        1 => p[3] - p[0],
        2 => p[1] + p[3],
        3 => p[3] - p[1],
        4 => p[2] + p[3],
        _ => p[3] - p[2],
    }
}

fn lerp_pv(a: &PVtx, b: &PVtx, t: f32) -> PVtx {
    let mut vary: BTreeMap<u32, Vec<f32>> = BTreeMap::new();
    for (k, av) in &a.vary {
        let bv = b.vary.get(k).cloned().unwrap_or_default();
        vary.insert(
            *k,
            av.iter()
                .enumerate()
                .map(|(i, x)| x + (bv.get(i).copied().unwrap_or(0.0) - x) * t)
                .collect(),
        );
    }
    PVtx {
        pos: [0, 1, 2, 3].map(|i| a.pos[i] + (b.pos[i] - a.pos[i]) * t),
        point_size: a.point_size,
        vary,
        invw: a.invw + (b.invw - a.invw) * t,
    }
}

fn clip_tri(a: &PVtx, b: &PVtx, c: &PVtx) -> Vec<PVtx> {
    // PVtx is not Clone (BTreeMap is, derive by hand via lerp with t=0 copies is wasteful);
    // represent the polygon by cloning through lerp_pv(a,a,0) style copies.
    let clone_v = |v: &PVtx| PVtx {
        pos: v.pos,
        point_size: v.point_size,
        vary: v.vary.clone(),
        invw: v.invw,
    };
    let mut poly: Vec<PVtx> = alloc::vec![clone_v(a), clone_v(b), clone_v(c)];
    for plane in 0..6 {
        if poly.is_empty() {
            break;
        }
        let inp = core::mem::take(&mut poly);
        let mut prev = clone_v(inp.last().unwrap());
        let mut pd = plane_dist(&prev, plane);
        for cur in &inp {
            let cd = plane_dist(cur, plane);
            match (cd >= 0.0, pd >= 0.0) {
                (true, false) => {
                    poly.push(lerp_pv(&prev, cur, pd / (pd - cd)));
                    poly.push(clone_v(cur));
                }
                (false, true) => poly.push(lerp_pv(&prev, cur, pd / (pd - cd))),
                (true, true) => poly.push(clone_v(cur)),
                _ => {}
            }
            prev = clone_v(cur);
            pd = cd;
        }
    }
    poly
}

fn decode_attr(data: &[u8], addr: usize, fmt: u32) -> Vec<Scalar> {
    let f32at = |o: usize| -> f32 {
        let mut b = [0u8; 4];
        for k in 0..4 {
            b[k] = *data.get(addr + o + k).unwrap_or(&0);
        }
        f32::from_bits(u32::from_le_bytes(b))
    };
    let u32at = |o: usize| -> u32 {
        let mut b = [0u8; 4];
        for k in 0..4 {
            b[k] = *data.get(addr + o + k).unwrap_or(&0);
        }
        u32::from_le_bytes(b)
    };
    let u8at = |o: usize| -> u8 { *data.get(addr + o).unwrap_or(&0) };
    match fmt {
        100 => alloc::vec![Scalar::F(f32at(0))],
        103 => alloc::vec![Scalar::F(f32at(0)), Scalar::F(f32at(4))],
        106 => alloc::vec![
            Scalar::F(f32at(0)),
            Scalar::F(f32at(4)),
            Scalar::F(f32at(8))
        ],
        109 => (0..4).map(|i| Scalar::F(f32at(i * 4))).collect(),
        98 => alloc::vec![Scalar::U(u64::from(u32at(0)))],
        101 => alloc::vec![
            Scalar::U(u64::from(u32at(0))),
            Scalar::U(u64::from(u32at(4)))
        ],
        104 => (0..3).map(|i| Scalar::U(u64::from(u32at(i * 4)))).collect(),
        107 => (0..4).map(|i| Scalar::U(u64::from(u32at(i * 4)))).collect(),
        37 | 43 | 44 | 50 => (0..4).map(|i| Scalar::F(u8at(i) as f32 / 255.0)).collect(),
        9 => alloc::vec![Scalar::F(u8at(0) as f32 / 255.0)],
        97 => (0..4)
            .map(|i| {
                let h = u16::from_le_bytes([
                    *data.get(addr + i * 2).unwrap_or(&0),
                    *data.get(addr + i * 2 + 1).unwrap_or(&0),
                ]);
                Scalar::F(bits16_to_f32(h))
            })
            .collect(),
        112 => {
            let mut b = [0u8; 8];
            for k in 0..8 {
                b[k] = *data.get(addr + k).unwrap_or(&0);
            }
            alloc::vec![Scalar::D(f64::from_bits(u64::from_le_bytes(b)))]
        }
        _ => alloc::vec![
            Scalar::F(f32at(0)),
            Scalar::F(f32at(4)),
            Scalar::F(f32at(8)),
            Scalar::F(f32at(12))
        ],
    }
}

#[cfg(test)]
mod tess_tests {
    use super::*;

    fn approx(a: &[f32], b: &[f32]) {
        assert_eq!(a.len(), b.len(), "len {a:?} vs {b:?}");
        for (x, y) in a.iter().zip(b) {
            assert!((x - y).abs() < 1e-5, "{a:?} vs {b:?}");
        }
    }

    #[test]
    fn edge_fraction_spacing_modes() {
        approx(&edge_fractions(2.5, 1), &[0.0, 1.0 / 3.0, 2.0 / 3.0, 1.0]);
        approx(&edge_fractions(2.5, 2), &[0.0, 0.1, 0.5, 0.9, 1.0]);
        approx(
            &edge_fractions(3.0, 2),
            &[0.0, 1.0 / 6.0, 0.5, 5.0 / 6.0, 1.0],
        );
        approx(&edge_fractions(2.0, 2), &[0.0, 0.5, 1.0]);
        approx(&edge_fractions(2.5, 3), &[0.0, 0.3, 0.7, 1.0]);
        approx(&edge_fractions(2.0, 3), &[0.0, 0.25, 0.75, 1.0]);
        approx(&edge_fractions(1.0, 3), &[0.0, 1.0]);
        approx(&edge_fractions(4.0, 2), &[0.0, 0.25, 0.5, 0.75, 1.0]);
    }
}
