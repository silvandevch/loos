//! Intel e1000 (QEMU 82540EM, VMware 82545EM) and e1000e (82574L) network cards.
#![no_std]
extern crate alloc;

use alloc::boxed::Box;
use alloc::string::String;
use kernel::kprintln;
use loos_drivers::hw::Nic;
use loos_drivers::DriverError;
use loos_drv::{by_id, Device, Dma, Global, Regs};
use loos_drivers::e1000::{E1000, ARENA_BYTES};

/// The field order is the drop order: first the device stops, then its memory goes.
struct Card {
    _device: Device,
    nic: E1000<Regs, Dma>,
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

fn init() -> Result<(), String> {
    for dev in by_id(&[(0x8086, 0x100e), (0x8086, 0x100f), (0x8086, 0x10d3)]) {
        let card = Device::claim(dev, 0, 0, ARENA_BYTES).and_then(|(d, regs, dma)| Ok(Card { _device: d, nic: E1000::new(regs, dma).map_err(|_| "it did not start")? }));
        match card {
            Ok(c) => {
                *ATTACHED.get() = lkm_net::attach("e1000", Box::new(c));
                return ATTACHED.get().map(drop).ok_or_else(|| "another network card is in use".into());
            }
            Err(why) => kprintln!("e1000: a card cannot be used: {why}"),
        }
    }
    Err("there is no usable card".into())
}

fn exit() -> Result<(), String> {
    if let Some(id) = ATTACHED.get().take() {
        lkm_net::detach(id);
    }
    Ok(())
}

kernel::module!(init, exit);
