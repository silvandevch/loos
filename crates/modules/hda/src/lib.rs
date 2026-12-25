//! Sound through an Intel HD Audio controller: `loos_drivers::hda` on the real hardware, polled.
#![no_std]
extern crate alloc;

use alloc::format;
use alloc::string::String;
use kernel::kprintln;
use kernel::log::now_ms;
use kernel::services::{Sound, PLAYER, SOUND};
use kernel::thread::{self, Class, Job};
use loos_drivers::hda::{Hda, ARENA_BYTES, LEAD};
use loos_drv::{by_class, Device, Dma, Global, Regs};

/// The field order is the drop order: first the device stops, then its memory goes.
struct Card {
    _device: Device,
    hda: Hda<Regs, Dma>,
}
static CARD: Global<Option<Card>> = Global::new(None);
/// Keeps the ring filled.
static FEEDER: Global<Option<Job<()>>> = Global::new(None);

fn with<T>(f: impl FnOnce(&mut Hda<Regs, Dma>) -> T) -> Option<T> {
    CARD.get().as_mut().map(|c| f(&mut c.hda))
}

struct Output;
static OUTPUT: Output = Output;
impl Sound for Output {
    fn name(&self) -> String {
        with(|h| {
            let kind = ["Line out", "Speakers", "Headphones"].get(h.device as usize).unwrap_or(&"Output");
            format!("{kind} (HD Audio {:04x}:{:04x})", h.codec_id >> 16, h.codec_id & 0xffff)
        })
        .unwrap_or_default()
    }
    fn poll(&self) {
        let player = PLAYER.get().and_then(|p| Some((p.ready()?, p)));
        with(|h| match player {
            Some((ready, p)) => h.poll(Some((ready, &mut |out: &mut [i32]| p.play(out)))),
            None => h.poll(None),
        });
    }
    fn latency(&self) -> u32 {
        LEAD as u32 / 4
    }
    fn volume(&self, percent: i32, muted: bool) {
        with(|h| (h.mixer.volume, h.mixer.muted) = (percent.clamp(0, 100) as u32, muted));
    }
    fn chime(&self) {
        with(|h| h.mixer.chime());
    }
}

fn init() -> Result<(), String> {
    for dev in by_class(4, 3, 0) {
        let card = Device::claim(dev, 0, 0x4000, ARENA_BYTES).map_err(String::from).and_then(|(d, regs, dma)| {
            Ok(Card { _device: d, hda: Hda::new(regs, dma).map_err(|e| format!("no usable output ({e:?})"))? })
        });
        match card {
            Ok(c) => {
                let (pin, dac) = (c.hda.pin, c.hda.dac);
                *CARD.get() = Some(c);
                kprintln!("snd: {}, pin {pin} <- DAC {dac}", OUTPUT.name());
                SOUND.set(Some(&OUTPUT));
                // The ring holds 43 ms: whatever else is slow, this goes on.
                *FEEDER.get() = Some(thread::spawn("sound", Class::Urgent, || {
                    while !thread::cancelled() {
                        OUTPUT.poll();
                        thread::sleep_us(10_000);
                    }
                }));
                return Ok(());
            }
            Err(why) => kprintln!("snd: HD Audio controller found: {why}"),
        }
    }
    Err("there is no usable sound card".into())
}

fn exit() -> Result<(), String> {
    if FEEDER.get().take().is_some_and(|f| !f.stop(1000)) {
        return Err("its thread does not end".into());
    }
    SOUND.set(None);
    *CARD.get() = None;
    Ok(())
}

/// `test`: a 440 Hz tone for a second at full volume, then the frames played and the DMA position on the log.
fn main(args: &str) -> i32 {
    if args != "test" {
        kprintln!("Usage: loos run hda test");
        return 1;
    }
    OUTPUT.volume(100, false);
    with(|h| h.mixer.tone(440, 1000, 0, 80));
    let start = now_ms();
    let from = with(|h| h.position()).unwrap_or(0);
    while now_ms().wrapping_sub(start) < 1300 {
        thread::sleep_us(10_000);
    }
    let (played, to) = with(|h| (h.mixer.played, h.position())).unwrap_or((0, 0));
    kprintln!("snd: test: {played} frames of tone played, ring position {from} -> {to}");
    OUTPUT.volume(50, false);
    0
}

kernel::module!(init, exit, main);
