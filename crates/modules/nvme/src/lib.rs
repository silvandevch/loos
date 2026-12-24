//! NVMe disks (namespace 1): `loos_drivers::nvme` on the real hardware.
#![no_std]
extern crate alloc;

use alloc::boxed::Box;
use alloc::string::String;
use alloc::vec::Vec;
use kernel::{block, kprintln};
use loos_drivers::nvme::{Nvme, ARENA_BYTES};
use loos_drivers::storage::BlockDev;
use loos_drv::{by_class, Device, Dma, Global, Regs};

/// The field order is the drop order: first the device stops, then its memory goes.
struct Disk {
    _device: Device,
    nvme: Nvme<Regs, Dma>,
}
impl block::Driver for Disk {
    fn read(&mut self, lba: u64, buf: &mut [u8]) -> bool {
        self.nvme.read(lba, buf).is_ok()
    }
    fn write(&mut self, lba: u64, data: &[u8]) -> bool {
        self.nvme.write(lba, data).is_ok()
    }
    fn flush(&mut self) -> bool {
        self.nvme.flush().is_ok()
    }
}

static REGISTERED: Global<Vec<i32>> = Global::new(Vec::new());

fn init() -> Result<(), String> {
    for dev in by_class(1, 8, 2) {
        let found = Device::claim(dev, 0, 0x2000, ARENA_BYTES).and_then(|(d, regs, dma)| Ok((d, Nvme::new(regs, dma).map_err(|_| "it did not start")?)));
        match found {
            Err(why) => kprintln!("nvme: a controller cannot be used: {why}"),
            Ok((device, nvme)) => {
                let (model, usable) = (nvme.model.clone(), nvme.sector_size() == 512);
                let sectors = nvme.sectors() * u64::from(nvme.sector_size()) / 512;
                REGISTERED.get().extend(block::register("nvme", &model, sectors, usable, Box::new(Disk { _device: device, nvme })));
            }
        }
    }
    Ok(())
}

fn exit() -> Result<(), String> {
    block::unregister_all(REGISTERED.get())
}

kernel::module!(init, exit);
