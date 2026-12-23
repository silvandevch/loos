//! virtio network devices, virtio 1.x (QEMU `virtio-net-pci`, transitional or modern).
#![no_std]
extern crate alloc;

use alloc::boxed::Box;
use alloc::string::String;
use kernel::kprintln;
use loos_drivers::hw::Nic;
use loos_drivers::DriverError;
use loos_drv::{by_id, Device, Dma, Global, Regs};
use loos_drivers::virtio_net::{Layout, VirtioNet, ARENA_BYTES};

/// The field order is the drop order: first the device stops, then its memory goes.
struct Card {
    _device: Device,
    nic: VirtioNet<Regs, Dma>,
}
impl Nic for Card {
    fn mac(&self) -> [u8; 6] {
        self.nic.mac()
    }
    fn link_up(&mut self) -> bool {
        self.nic.link_up()
    }
    fn send(&mut self, frame: &[u8]) -> Result<(), DriverError> {
        self.nic.send(frame)
    }
    fn recv(&mut self, buf: &mut [u8]) -> Option<usize> {
        self.nic.recv(buf)
    }
}

static ATTACHED: Global<Option<u32>> = Global::new(None);

fn start(dev: kernel::pci::PciDev) -> Result<Card, &'static str> {
    let (bar, common, notify, notify_mult, device) = dev.virtio_caps().filter(|c| c.4 != 0).ok_or("it is not a virtio 1.x device")?;
    let (d, regs, dma) = Device::claim(dev, bar, 0, ARENA_BYTES)?;
    let layout = Layout { common: common as usize, notify: notify as usize, notify_mult, device: device as usize };
    Ok(Card { _device: d, nic: VirtioNet::new(regs, dma, layout).map_err(|_| "it did not start")? })
}

fn init() -> Result<(), String> {
    for dev in by_id(&[(0x1af4, 0x1000), (0x1af4, 0x1041)]) {
        match start(dev) {
            Ok(c) => {
                *ATTACHED.get() = lkm_net::attach("virtio-net", Box::new(c));
                return ATTACHED.get().map(drop).ok_or_else(|| "another network card is in use".into());
            }
            Err(why) => kprintln!("virtio-net: a device cannot be used: {why}"),
        }
    }
    Err("there is no usable device".into())
}

fn exit() -> Result<(), String> {
    if let Some(id) = ATTACHED.get().take() {
        lkm_net::detach(id);
    }
    Ok(())
}

kernel::module!(init, exit);
