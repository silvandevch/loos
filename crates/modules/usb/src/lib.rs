//! xHCI controllers with the USB keyboards and mice on them: `loos_drivers::xhci` on the real hardware.
#![no_std]
extern crate alloc;

use alloc::collections::VecDeque;
use alloc::string::String;
use alloc::vec::Vec;
use kernel::input::{self, Event, Source};
use kernel::kprintln;
use kernel::services::{Radio, RADIO};
use loos_drivers::storage::BlockDev;
use loos_drivers::usb::usage_set1;
use loos_drivers::xhci::{HidEvent, Kind, Xhci, ARENA_BYTES};
use loos_drv::{by_class, Device, Dma, Global, Regs};

/// The field order is the drop order: first the device stops, then its memory goes.
struct Controller {
    _device: Device,
    xhci: Xhci<Regs, Dma>,
}

struct Usb {
    controllers: Vec<Controller>,
    queue: VecDeque<Event>,
    mouse: bool,
}
static USB: Global<Usb> = Global::new(Usb { controllers: Vec::new(), queue: VecDeque::new(), mouse: false });

struct Input;
impl Source for Input {
    fn poll(&self) -> Option<Event> {
        let u = USB.get();
        if u.queue.is_empty() {
            for c in &mut u.controllers {
                u.queue.extend(c.xhci.poll_hid().into_iter().filter_map(|e| match e {
                    HidEvent::Key { usage, down } => usage_set1(usage).map(|(ext, code)| Event::Key { code, ext, down }),
                    HidEvent::Mouse(m) => Some(Event::Mouse { dx: m.dx as i32, dy: m.dy as i32, wheel: -m.wheel, buttons: u32::from(m.buttons & 7) }),
                }));
            }
        }
        u.queue.pop_front()
    }
    fn has_mouse(&self) -> bool {
        USB.get().mouse
    }
}

/// The Bluetooth adapter, on whichever controller it is.
struct Bluetooth;
fn radio() -> Option<&'static mut Xhci<Regs, Dma>> {
    USB.get().controllers.iter_mut().map(|c| &mut c.xhci).find(|x| x.has_radio())
}
impl Radio for Bluetooth {
    fn command(&self, packet: &[u8]) -> bool {
        radio().is_some_and(|x| x.radio_command(packet).is_ok())
    }
    fn data(&self, packet: &[u8]) -> bool {
        radio().is_some_and(|x| x.radio_data(packet).is_ok())
    }
    fn receive(&self, got: &mut dyn FnMut(bool, &[u8])) {
        if let Some(x) = radio() {
            x.radio_receive(got);
        }
    }
}

fn start(dev: kernel::pci::PciDev) -> Result<(), String> {
    let (device, regs, dma) = Device::claim(dev, 0, 0, ARENA_BYTES)?;
    let mut xhci = Xhci::new(regs, dma).map_err(|e| alloc::format!("it did not start ({e:?})"))?;
    let found = xhci.enumerate().map_err(|e| alloc::format!("its ports could not be read ({e:?})"))?;
    let count = |k| found.iter().filter(|d| d.kind == k).count();
    let sectors = xhci.storage(0).map_or(0, |d| d.sectors());
    kprintln!(
        "usb: xHCI {:04x}:{:04x}, devices {} (keyboards {}, mice {}, storage {}, sectors {sectors}, bluetooth {})",
        dev.vendor, dev.device, found.len(), count(Kind::Keyboard), count(Kind::Mouse), count(Kind::MassStorage), count(Kind::Bluetooth),
    );
    USB.get().mouse |= count(Kind::Mouse) > 0;
    USB.get().controllers.push(Controller { _device: device, xhci });
    Ok(())
}

fn init() -> Result<(), String> {
    for dev in by_class(0x0c, 3, 0x30) {
        if let Err(why) = start(dev) {
            kprintln!("usb: a controller cannot be used: {why}");
        }
    }
    if USB.get().controllers.is_empty() {
        return Err("there is no usable xHCI controller".into());
    }
    input::add(&Input);
    if radio().is_some() {
        RADIO.set(Some(&Bluetooth));
    }
    Ok(())
}

fn exit() -> Result<(), String> {
    input::remove(&Input);
    RADIO.set(None);
    *USB.get() = Usb { controllers: Vec::new(), queue: VecDeque::new(), mouse: false };
    Ok(())
}

kernel::module!(init, exit);
