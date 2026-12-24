//! virtio-gpu: the host's GPU, for programs and for the screen. The driver is `loos_drivers::virtio_gpu`; what programs send
//! through it comes from the Linux layer's DRM device.
//!
//! **The screen** is a picture on the GPU. The desktop goes on drawing into its own memory; what it changed is copied into a
//! second picture, from there onto the screen, and between the two go the pictures that programs made with the GPU. They
//! never leave it.
#![no_std]
extern crate alloc;

mod draw;

use alloc::collections::BTreeSet;
use alloc::string::String;
use alloc::vec::Vec;
use kernel::kprintln;
use kernel::console::Video;
use kernel::services::{Gpu, GpuInfo, GpuPart, GPU};
use loos_drivers::virtio_gpu::{message, Layout, VirtioGpu, ARENA_BYTES};
use loos_drivers::hw::DmaArena;
use loos_drv::{by_id, Device, Dma, Global, Regs};

/// Shared memory number 1 of a virtio GPU: what the host lets the guest see of its memory.
const HOST_VISIBLE: u8 = 1;

/// The field order is the drop order: first the device stops, then its memory goes.
struct Card {
    _device: Device,
    gpu: VirtioGpu<Regs, Dma>,
    info: GpuInfo,
    told: u32,
    /// The desktop's memory (address, width, height) that the pictures are for.
    screen: Option<(u64, u32, u32)>,
    /// Programs' pictures on the screen now.
    shown: Vec<u32>,
    /// Pieces of memory that the host was told are pictures.
    typed: BTreeSet<u32>,
    /// For tests (`loos.gpushot`): the screen as it was up to half a second ago, for the hypervisor's `pmemsave`, which
    /// cannot see a GPU's pictures; and when that was.
    copy: Option<(Dma, u32)>,
}

/// Numbers of our own things; those of the Linux layer count up from 1.
const CONTEXT: u32 = 0x8000_0000;
const SCREEN: u32 = 0x8000_0000;
const DESKTOP: u32 = 0x8000_0001;
const CORNERS: u32 = 0x8000_0002;
/// Messages, and commands within one (`virgl_protocol.h`).
const SET_SCANOUT: u32 = 0x0103;
const FLUSH: u32 = 0x0104;
const ATTACH_BACKING: u32 = 0x0106;
const CTX_CREATE: u32 = 0x0200;
const CTX_ATTACH: u32 = 0x0202;
const CREATE_3D: u32 = 0x0204;
const TO_HOST: u32 = 0x0205;
const FROM_HOST: u32 = 0x0206;
const SUBMIT: u32 = 0x0207;
const COPY: u32 = 17;
const SET_TYPE: u32 = 49;
const BGRA: u32 = 1;
const BGRX: u32 = 2;

impl Card {
    fn say(&mut self, kind: u32, context: u32, body: &[u32], data: &[u8]) -> bool {
        let mut m = message(kind, body);
        m[16..20].copy_from_slice(&context.to_le_bytes());
        self.gpu.send(&m, data, None).is_ok()
    }

    fn submit(&mut self, commands: &[u32]) -> bool {
        let bytes: Vec<u8> = commands.iter().flat_map(|c| c.to_le_bytes()).collect();
        self.say(SUBMIT, CONTEXT, &[bytes.len() as u32, 0], &bytes)
    }

    /// Makes the pictures for the screen and shows them. True if they are there.
    fn show_screen(&mut self, v: &Video) -> bool {
        let want = (v.back as u64, v.w as u32, v.h as u32);
        if self.screen == Some(want) {
            return true;
        }
        if self.screen.is_some() {
            return false; // the screen does not change its size
        }
        let (at, w, h) = want;
        let mut init = [0u32; 18];
        init[1] = if self.info.contexts { self.info.capsets.iter().map(|c| c.0).filter(|c| *c <= 2).max().unwrap_or(0) } else { 0 };
        let mut backing = at.to_le_bytes().to_vec();
        backing.extend((w * h * 4).to_le_bytes().into_iter().chain([0; 4]));
        // bind: render target, sampler view; the screen also scanout
        let ok = self.say(CTX_CREATE, CONTEXT, &init, &[])
            && self.say(CREATE_3D, 0, &[SCREEN, 2, BGRX, 1 << 1 | 1 << 3 | 1 << 18, w, h, 1, 1, 0, 0, 0, 0], &[])
            && self.say(CREATE_3D, 0, &[DESKTOP, 2, BGRA, 1 << 1 | 1 << 3, w, h, 1, 1, 0, 0, 0, 0], &[])
            && self.say(ATTACH_BACKING, 0, &[DESKTOP, 1], &backing)
            && self.say(CTX_ATTACH, CONTEXT, &[SCREEN, 0], &[])
            && self.say(CTX_ATTACH, CONTEXT, &[DESKTOP, 0], &[])
            // a buffer for the corners of rectangles: target buffer, format R8, bind vertex buffer
            && self.say(CREATE_3D, 0, &[CORNERS, 0, 64, 1 << 4, draw::CORNERS_LEN, 1, 1, 1, 0, 0, 0, 0], &[])
            && self.say(CTX_ATTACH, CONTEXT, &[CORNERS, 0], &[])
            && self.submit(&draw::setup(w, h));
        if !ok {
            return false;
        }
        self.screen = Some(want);
        if let Some(copy) = kernel::conf::flag("loos.gpushot").then(|| Dma::new((w * h * 4) as usize)).flatten() {
            kprintln!("gpu: a copy of the screen is at {:#x}, {w}x{h}", copy.phys(0));
            let mut list = copy.phys(0).to_le_bytes().to_vec();
            list.extend((w * h * 4).to_le_bytes().into_iter().chain([0; 4]));
            self.say(ATTACH_BACKING, 0, &[SCREEN, 1], &list);
            self.copy = Some((copy, 0));
        }
        self.compose([0, 0, w as i32, h as i32], [0; 4], &[]);
        self.say(SET_SCANOUT, 0, &[0, 0, w, h, 0, SCREEN], &[])
    }

    fn compose(&mut self, drawn: [i32; 4], redraw: [i32; 4], parts: &[GpuPart]) -> bool {
        let Some((_, w, h)) = self.screen else { return false };
        let size = |r: [i32; 4]| ((r[2] - r[0]).max(0) as u32, (r[3] - r[1]).max(0) as u32);
        let mut commands: Vec<u32> = Vec::new();
        let (dw, dh) = size(drawn);
        let (x, y) = (drawn[0] as u32, drawn[1] as u32);
        if dw > 0 && dh > 0 {
            self.say(TO_HOST, 0, &[x, y, 0, dw, dh, 1, (y * w + x) * 4, 0, DESKTOP, 0, w * 4, 0], &[]);
            commands.extend([COPY | 13 << 16, SCREEN, 0, x, y, 0, DESKTOP, 0, x, y, 0, dw, dh, 1]);
        }
        for (i, p) in parts.iter().enumerate().take(draw::QUADS) {
            if !self.shown.contains(&p.resource) {
                self.say(CTX_ATTACH, CONTEXT, &[p.resource, 0], &[]);
                if let Some(m) = p.memory.filter(|_| !self.typed.contains(&p.resource)) {
                    // Memory of another kind of program (Vulkan): from now on it is a picture, row by row.
                    commands.extend([SET_TYPE | 10 << 16, p.resource, if m.alpha { BGRA } else { BGRX }, 1 << 1 | 1 << 3, m.size.0, m.size.1, 0, 0, 0, m.stride, m.offset]);
                    self.typed.insert(p.resource);
                }
            }
            let (px, py) = (p.at.0 as i32, p.at.1 as i32);
            let cut = [px.max(redraw[0]), py.max(redraw[1]), (px + p.size.0 as i32).min(redraw[2]), (py + p.size.1 as i32).min(redraw[3])];
            let (cw, ch) = size(cut);
            if cw == 0 || ch == 0 {
                continue;
            }
            let (x, y) = (cut[0] as u32, cut[1] as u32);
            commands.extend([COPY | 13 << 16, SCREEN, 0, x, y, 0, p.resource, 0, p.from.0 + x - p.at.0, p.from.1 + y - p.at.1, 0, cw, ch, 1]);
            // The desktop over it.
            draw::over(&mut commands, i as u32, [x, y, x + cw, y + ch], w, h);
        }
        let now = kernel::log::now_ms();
        if let Some((_, at)) = self.copy.as_mut().filter(|c| now.wrapping_sub(c.1) > 500) {
            *at = now;
            let (_, w, h) = self.screen.unwrap_or_default();
            self.say(FROM_HOST, 0, &[0, 0, 0, w, h, 1, 0, 0, SCREEN, 0, w * 4, 0], &[]); // what the frame before this one left
        }
        self.shown = parts.iter().map(|p| p.resource).collect();
        if commands.is_empty() {
            return true;
        }
        self.submit(&commands);
        let all = match (dw > 0 && dh > 0, parts.is_empty()) {
            (true, false) => [drawn[0].min(redraw[0]), drawn[1].min(redraw[1]), drawn[2].max(redraw[2]), drawn[3].max(redraw[3])],
            (true, true) => drawn,
            _ => redraw,
        };
        let (aw, ah) = size(all);
        self.say(FLUSH, 0, &[all[0] as u32, all[1] as u32, aw, ah, SCREEN, 0], &[])
    }
}
static CARD: Global<Option<Card>> = Global::new(None);

struct Driver;
impl Driver {
    /// Whether the last message arrived; what the host refuses is a mistake worth knowing about.
    fn check(c: &mut Card) {
        if c.gpu.errors != c.told && c.told < 20 {
            c.told = c.gpu.errors;
            kprintln!("gpu: the host refused message {:#x} ({:#x})", c.gpu.last_error.0, c.gpu.last_error.1);
        }
    }
}
impl Gpu for Driver {
    fn present(&self, v: &Video, drawn: [i32; 4], redraw: [i32; 4], parts: &[GpuPart]) -> bool {
        CARD.get().as_mut().is_some_and(|c| c.show_screen(v) && c.compose(drawn, redraw, parts))
    }
    fn abandon_screen(&self) {
        if let Some(c) = CARD.get().as_mut().filter(|c| c.screen.is_some()) {
            c.gpu.reset();
        }
    }
    fn info(&self) -> &GpuInfo {
        &CARD.get().as_ref().expect("the slot is empty without a card").info
    }
    fn send(&self, message: &[u8], data: &[u8], fence: Option<u64>) -> bool {
        CARD.get().as_mut().is_some_and(|c| c.gpu.send(message, data, fence).is_ok())
    }
    fn ask(&self, message: &[u8], answer: &mut [u8]) -> Option<u32> {
        CARD.get().as_mut()?.gpu.ask(message, answer).ok()
    }
    fn finished(&self) -> Vec<u64> {
        CARD.get().as_mut().map_or_else(Vec::new, |c| {
            let done = c.gpu.finished();
            Self::check(c);
            done
        })
    }
}

fn init() -> Result<(), String> {
    let dev = by_id(&[(0x1af4, 0x1050)]).next().ok_or("there is no such device")?;
    let (bar, common, notify, notify_mult, config) = dev.virtio_caps().ok_or("it is not a virtio 1.x device")?;
    let window = dev.virtio_memory(HOST_VISIBLE).filter(|w| kernel::pci::map_memory(w.0, w.1));
    let (device, regs, dma) = Device::claim(dev, bar, 0, ARENA_BYTES.next_multiple_of(4096))?;
    let layout = Layout { common: common as usize, notify: notify as usize, notify_mult, device: config as usize };
    let mut gpu = VirtioGpu::new(regs, dma, layout).map_err(|e| alloc::format!("it did not start ({e:?})"))?;
    let info = GpuInfo { blob: gpu.blob, contexts: gpu.contexts, capsets: core::mem::take(&mut gpu.capsets).into_iter().map(|c| (c.id, c.version, c.data)).collect(), window };
    let has = |id| info.capsets.iter().any(|c| c.0 == id);
    kprintln!(
        "gpu: virtio-gpu, {}{}{}",
        if has(1) || has(2) { "OpenGL" } else { "no 3D" },
        if has(4) { " and Vulkan" } else { "" },
        window.map_or(String::new(), |w| alloc::format!(", {} MiB window to the host's memory", w.1 >> 20)),
    );
    let three_d = !info.capsets.is_empty();
    *CARD.get() = Some(Card { _device: device, gpu, info, told: 0, screen: None, shown: Vec::new(), typed: BTreeSet::new(), copy: None });
    if three_d {
        GPU.set(Some(&Driver));
    }
    Ok(())
}

fn exit() -> Result<(), String> {
    GPU.set(None);
    *CARD.get() = None;
    Ok(())
}

kernel::module!(init, exit);
