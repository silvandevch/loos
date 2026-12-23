//! The Bochs display interface of QEMU's standard VGA. The screen keeps the mode the firmware set; this finds out what the
//! adapter could do.
#![no_std]
extern crate alloc;

use alloc::string::String;
use kernel::kprintln;
use loos_drivers::gpu::{BochsVga, Gpu};
use loos_drv::{by_id, Global, Regs};

/// Offset of the interface's registers in BAR 2.
const DISPI: usize = 0x500;

static GPU: Global<Option<BochsVga<Regs>>> = Global::new(None);

fn init() -> Result<(), String> {
    let dev = by_id(&[(0x1234, 0x1111)]).next().ok_or("there is no such adapter")?;
    let (regs, _) = dev.map(2, 0x1000).ok_or("its registers cannot be mapped")?;
    let gpu = BochsVga::new(Regs::new(regs), DISPI).map_err(|_| "the adapter does not answer")?;
    kprintln!("gpu: bochs vga, modes {}", gpu.modes().len());
    *GPU.get() = Some(gpu);
    Ok(())
}

fn exit() -> Result<(), String> {
    *GPU.get() = None;
    Ok(())
}

kernel::module!(init, exit);
