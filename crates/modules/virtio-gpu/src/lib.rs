//! virtio-gpu: brings up the control queue and, where the host offers 3D, checks that a resource survives the round trip
//! through it. Nothing draws with it yet.
#![no_std]
extern crate alloc;

use alloc::string::String;
use kernel::kprintln;
use loos_drivers::virtio_gpu::{Layout, VirtioGpu, ARENA_BYTES};
use loos_drv::{by_id, Device, Dma, Global, Regs};

/// The field order is the drop order: first the device stops, then its memory goes.
struct Card {
    _device: Device,
    _gpu: VirtioGpu<Regs, Dma>,
}
static CARD: Global<Option<Card>> = Global::new(None);

/// What came of the 3D check.
fn check_3d(g: &mut VirtioGpu<Regs, Dma>) -> &'static str {
    if !g.has_3d() {
        return "no 3D feature";
    }
    if g.ctx_create(1, 1).is_err() {
        return "3D ctx FAILED";
    }
    let color = [0x44u8, 0x33, 0x22, 0x11];
    let mut px = [0u8; 16];
    px.chunks_exact_mut(4).for_each(|c| c.copy_from_slice(&color));
    let mut run = || {
        g.resource_create_3d(2, 2, 1, 0xa, 4, 4, 1, 1, 0, 1, 0).map_err(|_| "3D resource FAILED")?;
        g.attach_backing(2, 4, 4).map_err(|_| "3D backing FAILED")?;
        g.ctx_attach_resource(1, 2).map_err(|_| "3D attach FAILED")?;
        if g.inline_write_3d(1, 2, 0, 0, 4, 4, &px).is_err() {
            // The guest-backed transfer path (no virgl draw).
            g.resource_write(0, &px);
            g.transfer_to_3d(2, 0, 0, 4, 4).map_err(|_| "3D upload FAILED")?;
        }
        g.transfer_from_3d(2, 0, 0, 4, 4).map_err(|_| "3D readback FAILED")?;
        let mut got = [0u8; 4];
        g.resource_read(0, &mut got);
        if got == color { Ok("3D readback ok") } else { Err("3D readback is WRONG") }
    };
    let r = run().unwrap_or_else(|e| e);
    let _ = g.ctx_destroy(1);
    r
}

fn init() -> Result<(), String> {
    let dev = by_id(&[(0x1af4, 0x1050)]).next().ok_or("there is no such device")?;
    let (bar, common, notify, notify_mult, _) = dev.virtio_caps().ok_or("it is not a virtio 1.x device")?;
    let (device, regs, dma) = Device::claim(dev, bar, 0, ARENA_BYTES.next_multiple_of(4096))?;
    let layout = Layout { common: common as usize, notify: notify as usize, notify_mult };
    let mut gpu = VirtioGpu::new(regs, dma, layout).map_err(|e| alloc::format!("it did not start ({e:?})"))?;
    let (w, h) = (gpu.display().width, gpu.display().height);
    kprintln!("gpu: virtio-gpu {w}x{h}, {}", check_3d(&mut gpu));
    *CARD.get() = Some(Card { _device: device, _gpu: gpu });
    Ok(())
}

fn exit() -> Result<(), String> {
    *CARD.get() = None;
    Ok(())
}

kernel::module!(init, exit);
