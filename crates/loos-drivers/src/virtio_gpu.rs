//! virtio-gpu 1.x over the PCI transport (split virtqueue, polled), 2D path.
//!
//! This is the transport/resource foundation for GPU work: it discovers the display, creates a
//! guest-backed 2D resource, attaches the backing pages, sets it as the scanout, transfers frames
//! into it and flushes. 3D contexts/Venus are a later layer; the same control queue carries those
//! commands.
//!
//! The transport registers are reached through one [`Mmio`] window (the BAR holding the virtio
//! capabilities); [`Layout`] carries the capability offsets the PCI layer parsed.

use crate::hw::{DmaArena, Mmio};
use alloc::vec;
use crate::DriverError;

// Common configuration offsets (virtio 1.x §4.1.4.3).
const DEV_FEAT_SEL: usize = 0x00;
const DEV_FEAT: usize = 0x04;
const DRV_FEAT_SEL: usize = 0x08;
const DRV_FEAT: usize = 0x0c;
const STATUS: usize = 0x14;
const Q_SELECT: usize = 0x16;
const Q_SIZE: usize = 0x18;
const Q_ENABLE: usize = 0x1c;
const Q_NOTIFY_OFF: usize = 0x1e;
const Q_DESC: usize = 0x20;
const Q_DRIVER: usize = 0x28;
const Q_DEVICE: usize = 0x30;

const S_ACK: u8 = 1;
const S_DRIVER: u8 = 2;
const S_DRIVER_OK: u8 = 4;
const S_FEATURES_OK: u8 = 8;
const S_FAILED: u8 = 0x80;
const F_VERSION_1_HI: u32 = 1;
/// `VIRTIO_GPU_F_VIRGL`: the device accepts virgl 3D contexts.
const F_VIRGL: u32 = 1 << 0;
/// `VIRTIO_GPU_F_CONTEXT_INIT`: context_init is honoured (1 = virgl, 2 = venus).
const F_CONTEXT_INIT: u32 = 1 << 4;

/// Where the transport structures live inside the BAR window.
#[derive(Debug, Clone, Copy)]
pub struct Layout {
    /// Common configuration offset.
    pub common: usize,
    /// Notification region offset.
    pub notify: usize,
    /// `notify_off_multiplier` from the notify capability.
    pub notify_mult: u32,
}

const QSZ: usize = 32;
const F_NEXT: u16 = 1;
const F_WRITE: u16 = 2;
const DESC_OFF: usize = 0;
const AVAIL_OFF: usize = QSZ * 16;
const USED_OFF: usize = 4096;
const CMD_OFF: usize = USED_OFF + 4096;
const RSP_OFF: usize = CMD_OFF + 4096;
const CMD_MAX: usize = 4096;
const RSP_MAX: usize = 4096;
/// Resource pixels start here; callers can hand [`Self::resource_ptr`] to a framebuffer writer.
const RES_OFF: usize = RSP_OFF + RSP_MAX;
/// Arena bytes for queue + control buffers + one 640x480 BGRX resource.
pub const ARENA_BYTES: usize = RES_OFF + 640 * 480 * 4;

/// Control queue command types.
pub const CMD_GET_DISPLAY_INFO: u32 = 0x0100;
/// Create a 2D resource.
pub const CMD_RESOURCE_CREATE_2D: u32 = 0x0101;
/// Drop a resource.
pub const CMD_RESOURCE_UNREF: u32 = 0x0102;
/// Bind a resource to a scanout.
pub const CMD_SET_SCANOUT: u32 = 0x0103;
/// Flush a rectangle to the display.
pub const CMD_RESOURCE_FLUSH: u32 = 0x0104;
/// Copy guest pixels into the host resource.
pub const CMD_TRANSFER_TO_HOST_2D: u32 = 0x0105;
/// Attach guest pages to a resource.
pub const CMD_RESOURCE_ATTACH_BACKING: u32 = 0x0106;
/// Detach guest pages.
pub const CMD_RESOURCE_DETACH_BACKING: u32 = 0x0107;
/// 3D context creation (used by the Venus stage).
pub const CMD_CTX_CREATE: u32 = 0x0200;
/// 3D context destruction.
pub const CMD_CTX_DESTROY: u32 = 0x0201;
/// Attach a resource to a context.
pub const CMD_CTX_ATTACH_RESOURCE: u32 = 0x0202;
/// Detach a resource from a context.
pub const CMD_CTX_DETACH_RESOURCE: u32 = 0x0203;
/// Create a 3D resource.
pub const CMD_RESOURCE_CREATE_3D: u32 = 0x0204;
/// Upload guest data into a 3D resource.
pub const CMD_TRANSFER_TO_HOST_3D: u32 = 0x0205;
/// Read a 3D resource back into guest backing.
pub const CMD_TRANSFER_FROM_HOST_3D: u32 = 0x0206;
/// Submit a 3D command buffer.
pub const CMD_SUBMIT_3D: u32 = 0x0207;

const RESP_OK_NODATA: u32 = 0x1100;
const RESP_OK_DISPLAY_INFO: u32 = 0x1101;
const RESP_ERR_UNSPEC: u32 = 0x1200;

/// Pixel format: 32-bit BGRA, no alpha (virtio-gpu's B8G8R8X8_UNORM).
pub const FORMAT_B8G8R8X8: u32 = 2;

/// One scanout's mode from `GET_DISPLAY_INFO`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DisplayInfo {
    /// Width in pixels.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
    /// Resources already bound to this scanout (0 = none).
    pub enabled: bool,
}

struct Queue {
    base: usize,
    avail_idx: u16,
    last_used: u16,
    notify_off: usize,
}

impl Queue {
    fn desc<D: DmaArena>(&self, dma: &mut D, i: usize, addr: u64, len: u32, flags: u16, next: u16) {
        let mut d = [0u8; 16];
        d[..8].copy_from_slice(&addr.to_le_bytes());
        d[8..12].copy_from_slice(&len.to_le_bytes());
        d[12..14].copy_from_slice(&flags.to_le_bytes());
        d[14..16].copy_from_slice(&next.to_le_bytes());
        dma.write(self.base + DESC_OFF + i * 16, &d);
    }

    fn push<D: DmaArena>(&mut self, dma: &mut D, head: u16) {
        let slot = self.avail_idx as usize % QSZ;
        dma.write(self.base + AVAIL_OFF + 4 + slot * 2, &head.to_le_bytes());
        dma.barrier();
        self.avail_idx = self.avail_idx.wrapping_add(1);
        dma.write(self.base + AVAIL_OFF + 2, &self.avail_idx.to_le_bytes());
        dma.barrier();
    }

    fn pop<D: DmaArena>(&mut self, dma: &D) -> Option<(u16, u32)> {
        let mut idx = [0u8; 2];
        dma.read(self.base + USED_OFF + 2, &mut idx);
        if u16::from_le_bytes(idx) == self.last_used {
            return None;
        }
        let mut e = [0u8; 8];
        dma.read(self.base + USED_OFF + 4 + (self.last_used as usize % QSZ) * 8, &mut e);
        self.last_used = self.last_used.wrapping_add(1);
        Some((u32::from_le_bytes([e[0], e[1], e[2], e[3]]) as u16, u32::from_le_bytes([e[4], e[5], e[6], e[7]])))
    }
}

fn hdr(cmd: u32) -> [u8; 24] {
    let mut h = [0u8; 24];
    h[..4].copy_from_slice(&cmd.to_le_bytes());
    h
}

fn rect(x: u32, y: u32, w: u32, h: u32) -> [u8; 16] {
    let mut r = [0u8; 16];
    r[..4].copy_from_slice(&x.to_le_bytes());
    r[4..8].copy_from_slice(&y.to_le_bytes());
    r[8..12].copy_from_slice(&w.to_le_bytes());
    r[12..].copy_from_slice(&h.to_le_bytes());
    r
}

/// The 2D/control driver.
pub struct VirtioGpu<M: Mmio, D: DmaArena> {
    regs: M,
    dma: D,
    lay: Layout,
    queue: Queue,
    next_id: u32,
    display: DisplayInfo,
    resource: Option<u32>,
    /// Device accepts virgl/venus 3D contexts and context_init.
    pub virgl: bool,
    pub context_init: bool,
    /// Device feature word (diagnostics).
    pub feature_lo: u32,
    res_w: u32,
    res_h: u32,
    pub(crate) max_w: u32,
    pub(crate) max_h: u32,
}

impl<M: Mmio, D: DmaArena> VirtioGpu<M, D> {
    /// Reset/negotiate VIRTIO 1 and set up the control queue. 2D format is BGRX.
    pub fn new(mut regs: M, mut dma: D, lay: Layout) -> Result<Self, DriverError> {
        if dma.len() < ARENA_BYTES || dma.phys(0) % 4096 != 0 {
            return Err(DriverError::Invalid);
        }
        let c = lay.common;
        regs.write8(c + STATUS, 0);
        regs.write8(c + STATUS, S_ACK);
        regs.write8(c + STATUS, S_ACK | S_DRIVER);
        regs.write32(c + DEV_FEAT_SEL, 0);
        let lo = regs.read32(c + DEV_FEAT);
        regs.write32(c + DEV_FEAT_SEL, 1);
        let hi = regs.read32(c + DEV_FEAT);
        if hi & F_VERSION_1_HI == 0 {
            regs.write8(c + STATUS, S_FAILED);
            return Err(DriverError::Protocol);
        }
        let want_lo = lo & (F_VIRGL | F_CONTEXT_INIT);
        regs.write32(c + DRV_FEAT_SEL, 0);
        regs.write32(c + DRV_FEAT, want_lo);
        regs.write32(c + DRV_FEAT_SEL, 1);
        regs.write32(c + DRV_FEAT, F_VERSION_1_HI);
        regs.write8(c + STATUS, S_ACK | S_DRIVER | S_FEATURES_OK);
        if regs.read8(c + STATUS) & S_FEATURES_OK == 0 {
            regs.write8(c + STATUS, S_FAILED);
            return Err(DriverError::Protocol);
        }

        regs.write16(c + Q_SELECT, 0);
        let max = regs.read16(c + Q_SIZE) as usize;
        if max < QSZ {
            regs.write8(c + STATUS, S_FAILED);
            return Err(DriverError::Protocol);
        }
        regs.write16(c + Q_SIZE, QSZ as u16);
        for b in 0..(USED_OFF + 4096) / 8 {
            dma.write(b * 8, &[0u8; 8]);
        }
        let wr64 = |regs: &mut M, off: usize, v: u64| {
            regs.write32(off, v as u32);
            regs.write32(off + 4, (v >> 32) as u32);
        };
        wr64(&mut regs, c + Q_DESC, dma.phys(DESC_OFF));
        wr64(&mut regs, c + Q_DRIVER, dma.phys(AVAIL_OFF));
        wr64(&mut regs, c + Q_DEVICE, dma.phys(USED_OFF));
        let noff = regs.read16(c + Q_NOTIFY_OFF) as usize;
        regs.write16(c + Q_ENABLE, 1);
        regs.write8(c + STATUS, S_ACK | S_DRIVER | S_FEATURES_OK | S_DRIVER_OK);
        let queue = Queue { base: 0, avail_idx: 0, last_used: 0, notify_off: lay.notify + noff * lay.notify_mult as usize };
        let mut g = Self { regs, dma, lay, queue, next_id: 1, display: DisplayInfo::default(), resource: None, virgl: want_lo & F_VIRGL != 0, context_init: want_lo & F_CONTEXT_INIT != 0, feature_lo: lo, res_w: 0, res_h: 0, max_w: 0, max_h: 0 };
        if let Some(d) = g.query_display()? {
            g.display = d;
        }
        Ok(g)
    }

    /// Run one control command. `body` excludes the 24-byte header; `resp` has room for the reply body.
    fn command(&mut self, cmd: u32, body: &[u8], resp: &mut [u8]) -> Result<u32, DriverError> {
        self.command_ctx(cmd, 0, body, resp)
    }

    /// Run one control command with a context id in the header (3D commands).
    fn command_ctx(&mut self, cmd: u32, ctx_id: u32, body: &[u8], resp: &mut [u8]) -> Result<u32, DriverError> {
        if body.len() + 24 > CMD_MAX {
            return Err(DriverError::Invalid);
        }
        let mut h = hdr(cmd);
        h[16..20].copy_from_slice(&ctx_id.to_le_bytes());
        self.dma.write(CMD_OFF, &h);
        self.dma.write(CMD_OFF + 24, body);
        // Two-descriptor chain: command (OUT) -> response (IN).
        let caddr = self.dma.phys(CMD_OFF);
        let raddr = self.dma.phys(RSP_OFF);
        self.queue.desc(&mut self.dma, 0, caddr, (24 + body.len()) as u32, F_NEXT, 1);
        self.queue.desc(&mut self.dma, 1, raddr, RSP_MAX as u32, F_WRITE, 0);
        self.queue.push(&mut self.dma, 0);
        self.regs.write16(self.queue.notify_off, 0);

        for _ in 0..1_000_000 {
            if let Some((head, len)) = self.queue.pop(&self.dma) {
                if head != 0 || len < 24 {
                    return Err(DriverError::Protocol);
                }
                let mut h = [0u8; 24];
                self.dma.read(RSP_OFF, &mut h);
                let ty = u32::from_le_bytes(h[..4].try_into().unwrap());
                let n = (len as usize - 24).min(resp.len());
                self.dma.read(RSP_OFF + 24, &mut resp[..n]);
                return match ty {
                    RESP_OK_NODATA | RESP_OK_DISPLAY_INFO => Ok(ty),
                    RESP_ERR_UNSPEC => Err(DriverError::Protocol),
                    _ => Err(DriverError::Protocol),
                };
            }
            core::hint::spin_loop();
        }
        Err(DriverError::Timeout)
    }

    /// `GET_DISPLAY_INFO`; returns the first enabled mode.
    fn query_display(&mut self) -> Result<Option<DisplayInfo>, DriverError> {
        let mut r = [0u8; 16 * 24];
        let t = self.command(CMD_GET_DISPLAY_INFO, &[], &mut r)?;
        if t != RESP_OK_DISPLAY_INFO {
            return Err(DriverError::Protocol);
        }
        for m in r.chunks_exact(24) {
            let enabled = u32::from_le_bytes(m[..4].try_into().unwrap());
            let w = u32::from_le_bytes(m[12..16].try_into().unwrap());
            let h = u32::from_le_bytes(m[16..20].try_into().unwrap());
            if enabled != 0 && w != 0 && h != 0 {
                self.max_w = w;
                self.max_h = h;
                return Ok(Some(DisplayInfo { width: w, height: h, enabled: true }));
            }
        }
        Ok(None)
    }

    /// The display mode discovered at init.
    pub fn display(&self) -> DisplayInfo {
        self.display
    }

    /// Whether the device negotiated the virgl 3D feature.
    pub fn has_3d(&self) -> bool {
        self.virgl
    }

    /// Attach the arena's pixel area to a resource.
    pub fn attach_backing(&mut self, id: u32, w: u32, h: u32) -> Result<(), DriverError> {
        let mut ab = [0u8; 24];
        ab[..4].copy_from_slice(&id.to_le_bytes());
        ab[4..8].copy_from_slice(&1u32.to_le_bytes());
        ab[8..16].copy_from_slice(&self.dma.phys(RES_OFF).to_le_bytes());
        ab[16..20].copy_from_slice(&(w * h * 4).to_le_bytes());
        ab[20..24].copy_from_slice(&0u32.to_le_bytes());
        let mut r = [0u8; 16];
        self.command(CMD_RESOURCE_ATTACH_BACKING, &ab, &mut r)?;
        Ok(())
    }

    /// Create a 2D resource `w`×`h` and attach the arena's pixel area.
    pub fn create_2d(&mut self, w: u32, h: u32) -> Result<u32, DriverError> {
        if w == 0 || h == 0 || w as usize * h as usize * 4 > ARENA_BYTES - RES_OFF {
            return Err(DriverError::Invalid);
        }
        let id = self.next_id;
        self.next_id = self.next_id.wrapping_add(1).max(1);
        let mut b = [0u8; 16];
        b[..4].copy_from_slice(&id.to_le_bytes());
        b[4..8].copy_from_slice(&FORMAT_B8G8R8X8.to_le_bytes());
        b[8..12].copy_from_slice(&w.to_le_bytes());
        b[12..16].copy_from_slice(&h.to_le_bytes());
        let mut r = [0u8; 16];
        self.command(CMD_RESOURCE_CREATE_2D, &b, &mut r)?;
        self.attach_backing(id, w, h)?;
        self.resource = Some(id);
        self.res_w = w;
        self.res_h = h;
        Ok(id)
    }

    /// Bind the resource to the display.
    pub fn scanout(&mut self, id: u32, w: u32, h: u32) -> Result<(), DriverError> {
        let mut b = [0u8; 24];
        b[..16].copy_from_slice(&rect(0, 0, w, h));
        b[16..20].copy_from_slice(&0u32.to_le_bytes()); // scanout 0
        b[20..24].copy_from_slice(&id.to_le_bytes());
        let mut r = [0u8; 16];
        self.command(CMD_SET_SCANOUT, &b, &mut r)?;
        Ok(())
    }

    /// Copy `data` (BGRA) into the resource and flush it.
    pub fn present(&mut self, id: u32, x: u32, y: u32, w: u32, h: u32, data: &[u8]) -> Result<(), DriverError> {
        if data.len() < (w * h * 4) as usize {
            return Err(DriverError::Invalid);
        }
        // The resource is guest memory; copy the rectangle into it first.
        let off = (y as usize * self.res_w as usize + x as usize) * 4;
        if off + (w * h * 4) as usize > ARENA_BYTES - RES_OFF {
            return Err(DriverError::Invalid);
        }
        self.dma.write(RES_OFF + off, &data[..(w * h * 4) as usize]);
        let mut tb = [0u8; 28];
        tb[..16].copy_from_slice(&rect(x, y, w, h));
        tb[16..24].copy_from_slice(&((y * self.res_w + x) as u64 * 4).to_le_bytes());
        tb[24..28].copy_from_slice(&id.to_le_bytes());
        let mut r = [0u8; 16];
        self.command(CMD_TRANSFER_TO_HOST_2D, &tb, &mut r)?;
        let mut fb = [0u8; 24];
        fb[..16].copy_from_slice(&rect(x, y, w, h));
        fb[16..20].copy_from_slice(&id.to_le_bytes());
        self.command(CMD_RESOURCE_FLUSH, &fb, &mut r)?;
        Ok(())
    }

    /// Write pixels into the backing area. The caller then calls [`Self::present`].
    pub fn resource_write(&mut self, off: usize, data: &[u8]) {
        self.dma.write(RES_OFF + off, data);
    }

    /// Bytes already available at a resource offset.
    pub fn resource_read(&self, off: usize, out: &mut [u8]) {
        self.dma.read(RES_OFF + off, out);
    }

    /// Bus address of the resource backing (for a framebuffer writer).
    pub fn resource_bus(&self) -> u64 {
        self.dma.phys(RES_OFF)
    }

    /// Submit a virgl `RESOURCE_INLINE_WRITE` for a BGRA rectangle.
    #[allow(clippy::too_many_arguments)]
    pub fn inline_write_3d(&mut self, ctx: u32, id: u32, x: u32, y: u32, w: u32, h: u32, data: &[u8]) -> Result<(), DriverError> {
        let words = 12 + (w * h) as usize;
        if data.len() < (w * h * 4) as usize || words * 4 > CMD_MAX {
            return Err(DriverError::Invalid);
        }
        let mut cmd = vec![0u8; words * 4];
        let header = 9u32 | (((words - 1) as u32) << 16); // VIRGL_CCMD_RESOURCE_INLINE_WRITE, obj 0
        cmd[..4].copy_from_slice(&header.to_le_bytes());
        let mut put = |i: usize, v: u32| cmd[i * 4..i * 4 + 4].copy_from_slice(&v.to_le_bytes());
        put(1, id);
        put(3, 1); // usage: transfer to host
        put(4, w * 4); // stride
        put(9, w);
        put(10, h);
        put(11, 1);
        for i in 0..(w * h) as usize {
            cmd[(12 + i) * 4..(12 + i) * 4 + 4].copy_from_slice(&data[i * 4..i * 4 + 4]);
        }
        self.submit_3d(ctx, &cmd)
    }

    /// Upload a 3D resource from its guest backing.
    pub fn transfer_to_3d(&mut self, id: u32, x: u32, y: u32, w: u32, h: u32) -> Result<(), DriverError> {
        let mut b = [0u8; 48];
        b[..4].copy_from_slice(&x.to_le_bytes());
        b[4..8].copy_from_slice(&y.to_le_bytes());
        b[12..16].copy_from_slice(&w.to_le_bytes());
        b[16..20].copy_from_slice(&h.to_le_bytes());
        b[20..24].copy_from_slice(&1u32.to_le_bytes());
        b[32..36].copy_from_slice(&id.to_le_bytes());
        b[40..44].copy_from_slice(&(w * 4).to_le_bytes());
        let mut r = [0u8; 16];
        self.command(CMD_TRANSFER_TO_HOST_3D, &b, &mut r)?;
        Ok(())
    }

    /// Copy a 3D resource back into its guest backing.
    pub fn transfer_from_3d(&mut self, id: u32, x: u32, y: u32, w: u32, h: u32) -> Result<(), DriverError> {
        let mut b = [0u8; 48];
        b[..4].copy_from_slice(&x.to_le_bytes());
        b[4..8].copy_from_slice(&y.to_le_bytes());
        b[8..12].copy_from_slice(&0u32.to_le_bytes());
        b[12..16].copy_from_slice(&w.to_le_bytes());
        b[16..20].copy_from_slice(&h.to_le_bytes());
        b[20..24].copy_from_slice(&1u32.to_le_bytes());
        b[32..36].copy_from_slice(&id.to_le_bytes());
        b[36..40].copy_from_slice(&0u32.to_le_bytes()); // level
        b[40..44].copy_from_slice(&(w * 4).to_le_bytes()); // stride
        let mut r = [0u8; 16];
        self.command(CMD_TRANSFER_FROM_HOST_3D, &b, &mut r)?;
        Ok(())
    }

    /// Create a 3D context (the container Venus/virgl command streams are submitted to).
    pub fn ctx_create(&mut self, id: u32, context_init: u32) -> Result<(), DriverError> {
        let mut b = [0u8; 72];
        b[4..8].copy_from_slice(&context_init.to_le_bytes());
        // nlen = 0: no debug name; the rest is zero.
        let mut r = [0u8; 16];
        self.command_ctx(CMD_CTX_CREATE, id, &b, &mut r)?;
        Ok(())
    }

    /// Destroy a 3D context.
    pub fn ctx_destroy(&mut self, id: u32) -> Result<(), DriverError> {
        let mut r = [0u8; 16];
        self.command_ctx(CMD_CTX_DESTROY, id, &[], &mut r)?;
        Ok(())
    }

    /// Create a 3D resource. `bind` selects the guest/host binding flags, `target` the texture target.
    #[allow(clippy::too_many_arguments)]
    pub fn resource_create_3d(&mut self, id: u32, target: u32, format: u32, bind: u32, w: u32, h: u32, depth: u32, array_size: u32, last_level: u32, samples: u32, flags: u32) -> Result<(), DriverError> {
        let mut b = [0u8; 48];
        for (i, v) in [id, target, format, bind, w, h, depth, array_size, last_level, samples, flags].iter().enumerate() {
            b[i * 4..i * 4 + 4].copy_from_slice(&v.to_le_bytes());
        }
        let mut r = [0u8; 16];
        self.command(CMD_RESOURCE_CREATE_3D, &b, &mut r)?;
        Ok(())
    }

    /// Attach an existing resource to a context.
    pub fn ctx_attach_resource(&mut self, ctx: u32, id: u32) -> Result<(), DriverError> {
        let mut b = [0u8; 8];
        b[..4].copy_from_slice(&id.to_le_bytes());
        let mut r = [0u8; 16];
        self.command_ctx(CMD_CTX_ATTACH_RESOURCE, ctx, &b, &mut r)?;
        Ok(())
    }

    /// Submit a virgl/Venus command buffer to a context.
    pub fn submit_3d(&mut self, ctx: u32, data: &[u8]) -> Result<(), DriverError> {
        if data.len() + 8 > CMD_MAX {
            return Err(DriverError::Invalid);
        }
        let mut b = vec![0u8; 8 + data.len()];
        b[..4].copy_from_slice(&(data.len() as u32).to_le_bytes());
        b[8..].copy_from_slice(data);
        let mut r = [0u8; 16];
        self.command_ctx(CMD_SUBMIT_3D, ctx, &b, &mut r)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hw::tests::{Arena, SharedArena};
    use alloc::rc::Rc;
    use alloc::vec::Vec;
    use core::cell::RefCell;

    const LAY: Layout = Layout { common: 0, notify: 0x1000, notify_mult: 4 };

    struct Dev {
        arena: Rc<RefCell<Arena>>,
        status: u8,
        sel: u16,
        feat_sel: u32,
        drv_feat: [u32; 2],
        qaddr: [u64; 3],
        enabled: bool,
        qsize: u16,
        cmds: Vec<u32>,
        used: u16,
        offer_v1: bool,
    }
    impl Dev {
        fn rd(&self, a: u64, n: usize) -> Vec<u8> {
            let ar = self.arena.borrow();
            ar.mem[(a - ar.base) as usize..][..n].to_vec()
        }
        fn wr(&self, a: u64, d: &[u8]) {
            let mut ar = self.arena.borrow_mut();
            let o = (a - ar.base) as usize;
            ar.mem[o..o + d.len()].copy_from_slice(d);
        }
        fn process(&mut self) {
            if !self.enabled {
                return;
            }
            let [desc, avail, used] = self.qaddr;
            let aidx = u16::from_le_bytes(self.rd(avail + 2, 2).try_into().unwrap());
            while self.used != aidx {
                let slot = self.used as u64 % QSZ as u64;
                let head = u16::from_le_bytes(self.rd(avail + 4 + slot * 2, 2).try_into().unwrap());
                let d0 = self.rd(desc + head as u64 * 16, 16);
                let ca = u64::from_le_bytes(d0[..8].try_into().unwrap());
                let cl = u32::from_le_bytes(d0[8..12].try_into().unwrap()) as usize;
                let d1 = self.rd(desc + (head as u64 + 1) * 16, 16);
                let ra = u64::from_le_bytes(d1[..8].try_into().unwrap());
                let cmd = self.rd(ca, cl);
                let ty = u32::from_le_bytes(cmd[..4].try_into().unwrap());
                self.cmds.push(ty);
                let mut h = [0u8; 24];
                let (rty, len) = if ty == CMD_GET_DISPLAY_INFO {
                    h[..4].copy_from_slice(&RESP_OK_DISPLAY_INFO.to_le_bytes());
                    (RESP_OK_DISPLAY_INFO, 24 + 16 * 24)
                } else {
                    h[..4].copy_from_slice(&RESP_OK_NODATA.to_le_bytes());
                    (RESP_OK_NODATA, 24)
                };
                self.wr(ra, &h);
                if ty == CMD_GET_DISPLAY_INFO {
                    let mut modes = [0u8; 16 * 24];
                    modes[..4].copy_from_slice(&1u32.to_le_bytes());
                    modes[12..16].copy_from_slice(&1024u32.to_le_bytes());
                    modes[16..20].copy_from_slice(&768u32.to_le_bytes());
                    self.wr(ra + 24, &modes);
                }
                let _ = rty;
                let mut e = [0u8; 8];
                e[..4].copy_from_slice(&(head as u32).to_le_bytes());
                e[4..].copy_from_slice(&(len as u32).to_le_bytes());
                self.wr(used + 4 + slot * 8, &e);
                self.used += 1;
                self.wr(used + 2, &self.used.to_le_bytes());
            }
        }
    }
    impl Mmio for Dev {
        fn read32(&mut self, off: usize) -> u32 {
            match off {
                DEV_FEAT => {
                    if self.feat_sel == 0 { 0 } else if self.offer_v1 { F_VERSION_1_HI } else { 0 }
                }
                _ => 0,
            }
        }
        fn write32(&mut self, off: usize, v: u32) {
            match off {
                DEV_FEAT_SEL | DRV_FEAT_SEL => self.feat_sel = v,
                DRV_FEAT => self.drv_feat[self.feat_sel as usize & 1] = v,
                o if (Q_DESC..Q_DESC + 24).contains(&o) => {
                    let (idx, hi) = ((o - Q_DESC) / 8, (o - Q_DESC) % 8 == 4);
                    if hi {
                        self.qaddr[idx] = self.qaddr[idx] & 0xffff_ffff | (v as u64) << 32;
                    } else {
                        self.qaddr[idx] = self.qaddr[idx] & !0xffff_ffff | v as u64;
                    }
                }
                _ => {}
            }
        }
        fn read16(&mut self, off: usize) -> u16 {
            match off {
                Q_SIZE => 256,
                Q_NOTIFY_OFF => 0,
                _ => 0,
            }
        }
        fn write16(&mut self, off: usize, v: u16) {
            match off {
                Q_SELECT => self.sel = v,
                Q_SIZE => self.qsize = v,
                Q_ENABLE => self.enabled = v == 1,
                o if o == LAY.notify => self.process(),
                _ => {}
            }
        }
        fn read8(&mut self, off: usize) -> u8 {
            if off == STATUS {
                return if self.drv_feat[1] & 1 == 1 { self.status } else { self.status & !S_FEATURES_OK };
            }
            0
        }
        fn write8(&mut self, off: usize, v: u8) {
            if off == STATUS {
                self.status = v;
            }
        }
    }

    fn setup(offer_v1: bool) -> (Result<VirtioGpu<Dev, SharedArena>, DriverError>, Rc<RefCell<Arena>>) {
        let arena = Rc::new(RefCell::new(Arena::new(0x20_0000, ARENA_BYTES)));
        let dev = Dev {
            arena: arena.clone(), status: 0, sel: 0, feat_sel: 0, drv_feat: [0; 2], qaddr: [0; 3],
            enabled: false, qsize: 0, cmds: Vec::new(), used: 0, offer_v1,
        };
        (VirtioGpu::new(dev, SharedArena(arena.clone()), LAY), arena)
    }

    #[test]
    fn discovers_the_display_and_negotiates_v1() {
        let (g, _) = setup(true);
        let g = g.unwrap();
        assert_eq!(g.display(), DisplayInfo { width: 1024, height: 768, enabled: true });
        assert_eq!(g.regs.drv_feat[1], 1);
        assert_eq!(g.regs.status, S_ACK | S_DRIVER | S_FEATURES_OK | S_DRIVER_OK);
        assert!(g.regs.enabled && g.regs.qsize == QSZ as u16);
        assert_eq!(g.regs.cmds, [CMD_GET_DISPLAY_INFO]);
    }

    #[test]
    fn creates_backs_scans_and_presents_a_2d_resource() {
        let (g, _) = setup(true);
        let mut g = g.unwrap();
        let id = g.create_2d(640, 480).unwrap();
        assert_eq!(id, 1);
        g.scanout(id, 640, 480).unwrap();
        let frame = alloc::vec![0x12u8; 640 * 480 * 4];
        g.present(id, 0, 0, 640, 480, &frame).unwrap();
        let mut px = [0u8; 4];
        g.resource_read(0, &mut px);
        assert_eq!(px, [0x12; 4]);
        let cmds = &g.regs.cmds;
        for want in [CMD_GET_DISPLAY_INFO, CMD_RESOURCE_CREATE_2D, CMD_RESOURCE_ATTACH_BACKING, CMD_SET_SCANOUT, CMD_TRANSFER_TO_HOST_2D, CMD_RESOURCE_FLUSH] {
            assert!(cmds.contains(&want), "missing command {want:#x}: {cmds:?}");
        }
    }

    #[test]
    fn three_d_context_protocol_is_encoded() {
        let (g, _) = setup(true);
        let mut g = g.unwrap();
        g.ctx_create(7, 2).unwrap();
        g.resource_create_3d(9, 1, 2, 4, 256, 256, 1, 1, 0, 1, 0).unwrap();
        g.ctx_attach_resource(7, 9).unwrap();
        g.submit_3d(7, &[0xaa; 16]).unwrap();
        let cmds = &g.regs.cmds;
        for want in [CMD_CTX_CREATE, CMD_RESOURCE_CREATE_3D, CMD_CTX_ATTACH_RESOURCE, CMD_SUBMIT_3D] {
            assert!(cmds.contains(&want), "missing 3D command {want:#x}: {cmds:?}");
        }
    }

    #[test]
    fn legacy_only_device_is_rejected() {
        let (g, _) = setup(false);
        assert_eq!(g.err(), Some(DriverError::Protocol));
    }
}
