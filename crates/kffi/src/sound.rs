//! The sound card for the kernel: one Intel HDA controller driven by `loos_drivers::hda`, polled from the desktop
//! loop. The C side (`src/kernel/boot/snd.c`) finds it on PCI and hands over its registers and DMA memory.
use crate::sys::{RawDma, RawMmio};
use core::cell::UnsafeCell;
use loos_drivers::hda::Hda;

struct Card(UnsafeCell<Option<Hda<RawMmio, RawDma>>>);
// SAFETY: only touched from the BSP main loop (boot and desktop), never from interrupts or other CPUs.
unsafe impl Sync for Card {}
static CARD: Card = Card(UnsafeCell::new(None));

fn card() -> Option<&'static mut Hda<RawMmio, RawDma>> {
    // SAFETY: see the Sync impl.
    unsafe { (*CARD.0.get()).as_mut() }
}

/// Brings up the HDA controller at `mmio`. Returns 0, or a negative `DriverError` code.
///
/// # Safety
/// `mmio` is the mapped BAR 0; `dma_virt`/`dma_phys` a 4 KiB-aligned zeroed arena of `dma_len` bytes (at least
/// `loos_drivers::hda::ARENA_BYTES`) that stays allocated.
#[no_mangle]
pub unsafe extern "C" fn loos_snd_attach(mmio: u64, dma_virt: *mut u8, dma_phys: u64, dma_len: u64) -> i32 {
    let dma = RawDma { virt: dma_virt, phys: dma_phys, len: dma_len as usize };
    match Hda::new(RawMmio(mmio as *mut u8), dma) {
        Ok(h) => {
            // SAFETY: see the Sync impl.
            unsafe { *CARD.0.get() = Some(h) };
            0
        }
        Err(e) => -1 - e as i32,
    }
}

/// Codec id, output pin, DAC and pin device (0 line out, 1 speaker, 2 headphones); false without a card.
///
/// # Safety
/// `out` points at four writable `u32`s.
#[no_mangle]
pub unsafe extern "C" fn loos_snd_info(out: *mut u32) -> bool {
    let Some(c) = card() else { return false };
    // SAFETY: per contract.
    unsafe { core::ptr::copy_nonoverlapping([c.codec_id, c.pin, c.dac, c.device].as_ptr(), out, 4) };
    true
}

/// Keeps the output ring filled; call often (every desktop frame).
#[no_mangle]
pub extern "C" fn loos_snd_poll() {
    if let Some(c) = card() {
        c.poll();
    }
}

#[no_mangle]
pub extern "C" fn loos_snd_volume(pct: i32, muted: bool) {
    if let Some(c) = card() {
        c.mixer.volume = pct.clamp(0, 100) as u32;
        c.mixer.muted = muted;
    }
}

/// A tone of `hz` for `ms` at `level` % (before the volume).
#[no_mangle]
pub extern "C" fn loos_snd_tone(hz: u32, ms: u32, level: u32) {
    if let Some(c) = card() {
        c.mixer.tone(hz, ms, 0, level);
    }
}

/// The short two-note chime played when the volume changes.
#[no_mangle]
pub extern "C" fn loos_snd_chime() {
    if let Some(c) = card() {
        c.mixer.chime();
    }
}

/// Queues interleaved 48 kHz stereo samples; returns the frames taken.
///
/// # Safety
/// `samples` holds `frames * 2` readable `i16`s.
#[no_mangle]
pub unsafe extern "C" fn loos_snd_queue(samples: *const i16, frames: u32) -> u32 {
    let Some(c) = card() else { return 0 };
    // SAFETY: per contract.
    let s = unsafe { core::slice::from_raw_parts(samples, frames as usize * 2) };
    c.mixer.queue(s) as u32
}

/// Frames of sound played so far and the hardware's position in the ring (boot test and log).
///
/// # Safety
/// `pos` is writable.
#[no_mangle]
pub unsafe extern "C" fn loos_snd_stats(pos: *mut u32) -> u64 {
    let Some(c) = card() else { return 0 };
    // SAFETY: per contract.
    unsafe { *pos = c.position() as u32 };
    c.mixer.played
}
