//! SATA disks behind AHCI controllers: `loos_drivers::ahci` on the real hardware.
#![no_std]
extern crate alloc;

use alloc::boxed::Box;
use alloc::rc::Rc;
use alloc::string::String;
use alloc::vec::Vec;
use core::cell::RefCell;
use kernel::{block, kprintln};
use loos_drivers::ahci::{Ahci, PORT_REGION};
use loos_drivers::storage::BlockDev;
use loos_drv::{by_class, Device, Dma, Global, Regs};

/// Memory for this many disks per controller.
const DISKS: usize = 8;

/// The field order is the drop order: first the device stops, then its memory goes.
struct Controller {
    _device: Device,
    ahci: Ahci<Regs, Dma>,
}

struct Disk(Rc<RefCell<Controller>>, usize);
impl block::Driver for Disk {
    fn read(&mut self, lba: u64, buf: &mut [u8]) -> bool {
        self.0.borrow_mut().ahci.disk(self.1).is_some_and(|mut d| d.read(lba, buf).is_ok())
    }
    fn write(&mut self, lba: u64, data: &[u8]) -> bool {
        self.0.borrow_mut().ahci.disk(self.1).is_some_and(|mut d| d.write(lba, data).is_ok())
    }
    fn flush(&mut self) -> bool {
        self.0.borrow_mut().ahci.disk(self.1).is_some_and(|mut d| d.flush().is_ok())
    }
}

/// Numbers of the disks registered.
static REGISTERED: Global<Vec<i32>> = Global::new(Vec::new());

fn init() -> Result<(), String> {
    for dev in by_class(1, 6, 1) {
        let (device, regs, dma) = match Device::claim(dev, 5, 0x2000, PORT_REGION * DISKS) {
            Ok(c) => c,
            Err(why) => {
                kprintln!("ahci: a controller cannot be used: {why}");
                continue;
            }
        };
        let Ok(ahci) = Ahci::new(regs, dma) else {
            kprintln!("ahci: controller init failed");
            continue;
        };
        let disks: Vec<_> = ahci.disks().iter().map(|d| (d.model.clone(), d.sectors)).collect();
        let c = Rc::new(RefCell::new(Controller { _device: device, ahci }));
        for (i, (model, sectors)) in disks.into_iter().enumerate() {
            REGISTERED.get().extend(block::register("sata", &model, sectors, true, Box::new(Disk(c.clone(), i))));
        }
    }
    Ok(())
}

fn exit() -> Result<(), String> {
    block::unregister_all(REGISTERED.get())
}

kernel::module!(init, exit);
