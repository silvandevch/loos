//! The default (generic) drivers LoOS always ships — the safety net every
//! machine boots on, like Windows' inbox drivers or Linux' `simpledrm` +
//! `snd-dummy` + loopback.
//!
//! The rule of the compatibility layer (see [`crate::compat`]): *exact
//! beats generic, generic beats nothing.* These drivers are what "generic"
//! means, concretely:
//!
//! | Class   | Generic driver | Real driver it stands in front of |
//! |---------|----------------|-----------------------------------|
//! | Display | [`BasicDisplay`] (firmware framebuffer) + [`OffscreenDisplay`] when there is no framebuffer at all | virtio-gpu, QEMU VGA, vendor GPU |
//! | Audio   | [`SilentAudio`] — accepts sound, plays silence, never errors | Intel HDA, vendor audio |
//! | Network | [`LoopbackNic`] — wired to itself: local services always work | e1000, virtio-net, vendor NIC |
//! | Input   | PS/2 + HID (in `crate::ps2` / `crate::xhci`) via [`InputQueue`] | vendor touchpads etc. |
//!
//! They also define the **class interfaces** the rest of the OS binds to —
//! [`DisplayDevice`], [`AudioDevice`], and the existing [`crate::hw::Nic`] —
//! so swapping a generic driver for a vendor one never changes a call site.
//! Vendor drivers implement the same traits (the HDA mixer's volume/tone
//! machinery is reused by [`SilentAudio`] via [`crate::hda::Mixer`]).

use crate::compat::{Capabilities, DeviceClass};
use crate::display::{Display, FbInfo, Rect};
use crate::hw::Nic;
use crate::input::InputEvent;
use crate::DriverError;
use alloc::collections::VecDeque;
use alloc::vec::Vec;

/// The display class interface: what the compositor needs from *any*
/// display driver, generic or vendor.
pub trait DisplayDevice {
    /// Current surface size/format in pixels.
    fn geometry(&self) -> (u32, u32);
    /// Capabilities of this driver (no modeset for the basic driver, …).
    fn capabilities(&self) -> Capabilities;
    /// Present a whole-screen `0x00RRGGBB` backbuffer.
    fn present(&mut self, src: &[u32], src_stride: usize) -> Result<(), DriverError>;
    /// Present only `rect` of the backbuffer (dirty-region compositing:
    /// `src` is still indexed by absolute screen coordinates). Default:
    /// a rect covering the whole screen goes through [`present`](Self::present);
    /// anything smaller is `Err(Invalid)` — check
    /// [`Capabilities::RECT_PRESENT`] before relying on it.
    fn present_rect(&mut self, src: &[u32], src_stride: usize, rect: Rect) -> Result<(), DriverError> {
        let (w, h) = self.geometry();
        let covers = rect.x <= 0
            && rect.y <= 0
            && rect.x.saturating_add(rect.w) >= w as i32
            && rect.y.saturating_add(rect.h) >= h as i32;
        if covers {
            self.present(src, src_stride)
        } else {
            Err(DriverError::Invalid)
        }
    }
    /// Change the surface size (modeset). Returns `false` where the mode
    /// is fixed (firmware framebuffer). Check [`Capabilities::MODESET`]
    /// before calling; on success the top-left overlap is preserved.
    fn set_mode(&mut self, _width: u32, _height: u32) -> bool {
        false
    }
    /// Fill a rectangle with `0x00RRGGBB`.
    fn fill(&mut self, rect: Rect, rgb: u32);
    /// Move the hardware/software cursor (no-op where unsupported).
    fn move_cursor(&mut self, _x: i32, _y: i32) {}
    /// Hide the cursor.
    fn hide_cursor(&mut self) {}
    /// One pixel of the *presented* surface as `0x00RRGGBB` (0 if unknown).
    fn pixel(&self, x: i32, y: i32) -> u32 {
        let _ = (x, y);
        0
    }
    /// Self-test: fill the top-left pixel, present, read it back. The
    /// manager runs this before a vendor display driver is allowed to
    /// replace the basic one — a driver that blacks out the screen is
    /// rolled back automatically.
    fn self_test(&mut self) -> bool {
        let (w, h) = self.geometry();
        if w == 0 || h == 0 {
            return false;
        }
        self.fill(Rect { x: 0, y: 0, w: 1, h: 1 }, 0x00ff00);
        self.pixel(0, 0) == 0x00ff00
    }
}

impl DisplayDevice for Display<'_> {
    fn geometry(&self) -> (u32, u32) {
        (self.info().width, self.info().height)
    }
    fn capabilities(&self) -> Capabilities {
        // Software cursor + dirty-rect presents; the firmware mode itself
        // is fixed at this layer (no MODESET).
        Capabilities(Capabilities::HW_CURSOR | Capabilities::RECT_PRESENT)
    }
    fn present(&mut self, src: &[u32], src_stride: usize) -> Result<(), DriverError> {
        let (w, h) = (self.info().width as i32, self.info().height as i32);
        Display::present(self, src, src_stride, Rect { x: 0, y: 0, w, h })
    }
    fn present_rect(&mut self, src: &[u32], src_stride: usize, rect: Rect) -> Result<(), DriverError> {
        Display::present(self, src, src_stride, rect)
    }
    fn fill(&mut self, rect: Rect, rgb: u32) {
        Display::fill(self, rect, rgb)
    }
    fn move_cursor(&mut self, x: i32, y: i32) {
        Display::move_cursor(self, x, y)
    }
    fn hide_cursor(&mut self) {
        Display::hide_cursor(self)
    }
    fn pixel(&self, x: i32, y: i32) -> u32 {
        Display::pixel(self, x, y)
    }
}

/// The always-works display: no framebuffer at all (headless box, broken
/// GPU, driver being installed). Keeps a real backbuffer so the compositor
/// and self-tests behave exactly as with a screen; nothing is visible.
pub struct OffscreenDisplay {
    width: u32,
    height: u32,
    back: Vec<u32>,
    cursor: Option<(i32, i32)>,
}

impl OffscreenDisplay {
    /// New off-screen surface of `width`x`height` (clamped to sane bounds).
    pub fn new(width: u32, height: u32) -> Self {
        let width = width.clamp(1, 16_384);
        let height = height.clamp(1, 16_384);
        OffscreenDisplay { width, height, back: alloc::vec![0; (width as usize) * (height as usize)], cursor: None }
    }

    /// The framebuffer info a real basic driver would report for this size.
    pub fn fb_info(&self) -> FbInfo {
        FbInfo { width: self.width, height: self.height, pitch: self.width * 4, format: crate::display::PixelFormat::Bgrx32 }
    }
}

impl DisplayDevice for OffscreenDisplay {
    fn geometry(&self) -> (u32, u32) {
        (self.width, self.height)
    }
    fn capabilities(&self) -> Capabilities {
        Capabilities(Capabilities::MODESET | Capabilities::RECT_PRESENT)
    }
    fn present(&mut self, src: &[u32], src_stride: usize) -> Result<(), DriverError> {
        if src_stride < self.width as usize || src.len() < src_stride * self.height as usize {
            return Err(DriverError::Invalid);
        }
        for y in 0..self.height as usize {
            let row = &src[y * src_stride..y * src_stride + self.width as usize];
            self.back[y * self.width as usize..(y + 1) * self.width as usize].copy_from_slice(row);
        }
        Ok(())
    }
    fn present_rect(&mut self, src: &[u32], src_stride: usize, rect: Rect) -> Result<(), DriverError> {
        if src_stride < self.width as usize || src.len() < src_stride * self.height as usize {
            return Err(DriverError::Invalid);
        }
        let x0 = rect.x.max(0).min(self.width as i32);
        let y0 = rect.y.max(0).min(self.height as i32);
        let x1 = rect.x.saturating_add(rect.w).min(self.width as i32);
        let y1 = rect.y.saturating_add(rect.h).min(self.height as i32);
        for y in y0..y1 {
            let row = &src[y as usize * src_stride + x0 as usize..y as usize * src_stride + x1 as usize];
            self.back[y as usize * self.width as usize + x0 as usize..y as usize * self.width as usize + x1 as usize]
                .copy_from_slice(row);
        }
        Ok(())
    }
    fn set_mode(&mut self, width: u32, height: u32) -> bool {
        if width == 0 || height == 0 || width > 16_384 || height > 16_384 {
            return false;
        }
        if width == self.width && height == self.height {
            return true;
        }
        let mut next = alloc::vec![0u32; (width as usize) * (height as usize)];
        let cw = width.min(self.width) as usize;
        let ch = height.min(self.height) as usize;
        for y in 0..ch {
            let (old, new) = (y * self.width as usize, y * width as usize);
            next[new..new + cw].copy_from_slice(&self.back[old..old + cw]);
        }
        self.back = next;
        self.width = width;
        self.height = height;
        self.cursor = None; // saved under-cursor pixels do not survive a resize
        true
    }
    fn fill(&mut self, rect: Rect, rgb: u32) {
        let x0 = rect.x.max(0).min(self.width as i32);
        let y0 = rect.y.max(0).min(self.height as i32);
        let x1 = rect.x.saturating_add(rect.w).min(self.width as i32);
        let y1 = rect.y.saturating_add(rect.h).min(self.height as i32);
        for y in y0..y1 {
            for x in x0..x1 {
                self.back[y as usize * self.width as usize + x as usize] = rgb;
            }
        }
    }
    fn move_cursor(&mut self, x: i32, y: i32) {
        self.cursor = Some((x, y));
    }
    fn hide_cursor(&mut self) {
        self.cursor = None;
    }
    fn pixel(&self, x: i32, y: i32) -> u32 {
        if x < 0 || y < 0 || x >= self.width as i32 || y >= self.height as i32 {
            0
        } else {
            self.back[y as usize * self.width as usize + x as usize]
        }
    }
}

/// The audio class interface: what the OS mixer needs from any sound
/// driver, generic or vendor.
pub trait AudioDevice {
    /// Queue interleaved stereo `i16` samples; returns frames accepted.
    fn queue_pcm(&mut self, stereo: &[i16]) -> usize;
    /// Set volume 0..=100.
    fn set_volume(&mut self, volume: u8);
    /// Current volume 0..=100.
    fn volume(&self) -> u8;
    /// Mute/unmute.
    fn set_muted(&mut self, muted: bool);
    /// Frames that have actually been mixed/played so far.
    fn played_frames(&self) -> u64;
    /// Recent output peak, permille of full scale (0..=1000). For mixer
    /// level meters; 0 where the driver does not meter.
    fn peak_level(&self) -> u16 {
        0
    }
    /// Advance the hardware/output by one pump (real drivers: fill the DMA
    /// ring from the mixer; the silent driver mixes into a scratch buffer).
    /// The kernel's audio pump calls this on its schedule.
    fn pump(&mut self) {}
    /// Capabilities of this driver.
    fn capabilities(&self) -> Capabilities;
    /// Self-test: queue a short tone, pump once, and check samples were
    /// consumed — the manager uses this to decide whether a vendor audio
    /// driver may replace the silent one.
    fn self_test(&mut self) -> bool {
        let before = self.played_frames();
        let mut stereo = alloc::vec![0i16; 960]; // 10 ms at 48 kHz, constant level
        for pair in stereo.chunks_exact_mut(2) {
            pair[0] = 8000;
            pair[1] = 8000;
        }
        let queued = self.queue_pcm(&stereo);
        self.pump();
        queued > 0 && self.played_frames() > before
    }
}

/// The dummy sound card: accepts every sample, mixes it (so volume/mute
/// behave and bugs surface exactly as with real hardware), and plays it
/// nowhere. This is Linux' `snd-dummy` / Windows' generic HD Audio with
/// no codec. It can never fail, block, or make noise.
pub struct SilentAudio {
    mixer: crate::hda::Mixer,
}

impl Default for SilentAudio {
    fn default() -> Self {
        SilentAudio::new(50)
    }
}

impl SilentAudio {
    /// A silent card at the given start volume (0..=100).
    pub fn new(volume: u32) -> Self {
        let mut mixer = crate::hda::Mixer::default();
        mixer.volume = volume.min(100);
        SilentAudio { mixer }
    }

    /// Mix `out` (interleaved stereo) out of the queue — to nowhere. Kept
    /// public so tests/the manager can prove samples flowed.
    pub fn mix(&mut self, out: &mut [i16]) {
        self.mixer.mix(out);
    }

    /// Play the volume-change chime into the (discarded) stream.
    pub fn chime(&mut self) {
        self.mixer.chime();
    }
}

impl AudioDevice for SilentAudio {
    fn queue_pcm(&mut self, stereo: &[i16]) -> usize {
        self.mixer.queue(stereo)
    }
    fn set_volume(&mut self, volume: u8) {
        self.mixer.volume = u32::from(volume).min(100);
    }
    fn volume(&self) -> u8 {
        self.mixer.volume.min(100) as u8
    }
    fn set_muted(&mut self, muted: bool) {
        self.mixer.muted = muted;
    }
    fn played_frames(&self) -> u64 {
        self.mixer.played
    }
    fn peak_level(&self) -> u16 {
        self.mixer.peak
    }
    fn pump(&mut self) {
        if self.mixer.busy() {
            let mut scratch = alloc::vec![0i16; 960];
            self.mixer.mix(&mut scratch);
        } else {
            // Idle: no scratch buffer, just let the level meter fall.
            self.mixer.peak = self.mixer.peak * 3 / 4;
        }
    }
    fn capabilities(&self) -> Capabilities {
        Capabilities(Capabilities::AUDIO_OUT)
    }
}

/// The loopback network card: every frame sent arrives back. Local
/// services, tests and IPC-over-TCP work before any NIC driver exists.
pub struct LoopbackNic {
    rx: VecDeque<Vec<u8>>,
    mac: [u8; 6],
    pub sent: u64,
    pub received: u64,
}

impl Default for LoopbackNic {
    fn default() -> Self {
        LoopbackNic { rx: VecDeque::new(), mac: [0x52, 0x54, 0x00, 0x12, 0x34, 0x56], sent: 0, received: 0 }
    }
}

impl LoopbackNic {
    /// New loopback with a locally-administered MAC.
    pub fn new(mac: [u8; 6]) -> Self {
        LoopbackNic { mac, ..Default::default() }
    }
}

impl Nic for LoopbackNic {
    fn mac(&self) -> [u8; 6] {
        self.mac
    }
    fn link_up(&mut self) -> bool {
        true
    }
    fn send(&mut self, frame: &[u8]) -> Result<(), DriverError> {
        if !(14..=1514).contains(&frame.len()) {
            return Err(DriverError::Invalid);
        }
        if self.rx.len() >= 64 {
            return Err(DriverError::Busy);
        }
        self.rx.push_back(frame.to_vec());
        self.sent += 1;
        Ok(())
    }
    fn recv(&mut self, buf: &mut [u8]) -> Option<usize> {
        // Peek semantics (see `Nic::recv`): a too-small buffer leaves the
        // frame queued instead of consuming and truncating it.
        let frame = self.rx.front()?;
        if buf.len() < frame.len() {
            return None;
        }
        let frame = self.rx.pop_front().expect("peeked above");
        buf[..frame.len()].copy_from_slice(&frame);
        self.received += 1;
        Some(frame.len())
    }
}

/// Send a frame into a NIC and expect it back unchanged — the loopback
/// self-test every network driver (generic or vendor) must pass before
/// the manager trusts it. Returns false on any failure; never panics.
pub fn nic_self_test(nic: &mut dyn Nic) -> bool {
    // A minimal valid-looking Ethernet frame (dst, src, ethertype, payload).
    let mut frame = alloc::vec![0u8; 64];
    frame[..6].copy_from_slice(&nic.mac());
    frame[6..12].copy_from_slice(&nic.mac());
    frame[12] = 0x08;
    frame[13] = 0x00;
    for (i, b) in frame[14..].iter_mut().enumerate() {
        *b = (i as u8).wrapping_add(0x5a);
    }
    if nic.send(&frame).is_err() {
        return false;
    }
    let mut buf = alloc::vec![0u8; 1514];
    match nic.recv(&mut buf) {
        Some(n) => buf[..n.min(frame.len())] == frame[..n.min(frame.len())],
        None => false,
    }
}

/// A bounded input-event queue both the PS/2 and HID drivers feed — the
/// one place every keyboard/mouse driver (generic or vendor) hands events
/// to the OS. Oldest events drop first; input can never back-pressure a
/// driver into losing the machine.
pub struct InputQueue {
    events: VecDeque<InputEvent>,
}

impl Default for InputQueue {
    fn default() -> Self {
        InputQueue { events: VecDeque::new() }
    }
}

impl InputQueue {
    /// Queue capacity (about a second of frantic typing).
    pub const CAPACITY: usize = 256;

    /// Push an event, dropping the oldest when full.
    pub fn push(&mut self, ev: InputEvent) {
        if self.events.len() >= Self::CAPACITY {
            self.events.pop_front();
        }
        self.events.push_back(ev);
    }

    /// Next event, if any.
    pub fn poll(&mut self) -> Option<InputEvent> {
        self.events.pop_front()
    }

    /// Events waiting.
    pub fn len(&self) -> usize {
        self.events.len()
    }

    /// True when no events wait.
    pub fn is_empty(&self) -> bool {
        self.events.is_empty()
    }
}

/// The class of a generic driver the kernel reaches for first at boot,
/// before PCI enumeration has even run: display from firmware, PS/2 input,
/// silent audio, loopback net. Kept as constants so boot code and the
/// manager always agree on the names.
pub const GENERIC_DRIVERS: &[(&str, DeviceClass)] = &[
    ("loos-basic-display", DeviceClass::Display),
    ("loos-silent-audio", DeviceClass::Audio),
    ("loos-loopback-net", DeviceClass::Network),
    ("loos-generic-input", DeviceClass::Input),
];

#[cfg(test)]
mod tests {
    use super::*;
    use crate::input::{KeyEvent, MouseEvent};

    #[test]
    fn loopback_round_trip_and_self_test() {
        let mut nic = LoopbackNic::default();
        assert!(nic_self_test(&mut nic));
        assert_eq!(nic.sent, 1);
        let mut bad = alloc::vec![0u8; 10]; // too short for Ethernet
        assert_eq!(nic.send(&bad), Err(DriverError::Invalid));
        bad.resize(64, 7);
        nic.send(&bad).unwrap();
        let mut small = alloc::vec![0u8; 10];
        assert_eq!(nic.recv(&mut small), None, "peek: small buffer must not consume the frame");
        let mut buf = alloc::vec![0u8; 1514];
        assert_eq!(nic.recv(&mut buf), Some(64));
        assert_eq!(&buf[..64], &bad[..]);
        assert!(nic.recv(&mut buf).is_none());
    }

    #[test]
    fn silent_audio_never_fails_and_counts_played() {
        let mut a = SilentAudio::default();
        a.set_volume(80);
        assert_eq!(a.volume(), 80);
        assert_eq!(a.queue_pcm(&[1000, -1000, 2000, -2000]), 2);
        let mut out = alloc::vec![0i16; 4];
        a.mix(&mut out);
        assert!(a.played_frames() > 0);
        assert!(a.self_test());
        a.set_muted(true);
        a.queue_pcm(&[5000, 5000]);
        a.mix(&mut out);
        assert_eq!(out, [0, 0, 0, 0]);
    }

    #[test]
    fn offscreen_display_behaves_like_a_screen() {
        let mut d = OffscreenDisplay::new(32, 24);
        assert_eq!(d.geometry(), (32, 24));
        assert!(d.self_test());
        let back = alloc::vec![0x00112233u32; 32 * 24];
        d.present(&back, 32).unwrap();
        assert_eq!(d.pixel(5, 5), 0x00112233);
        assert!(d.present(&back[..10], 32).is_err());
        d.fill(Rect { x: 1, y: 1, w: 2, h: 2 }, 0x00ff0000);
        assert_eq!(d.pixel(1, 1), 0x00ff0000);
    }

    #[test]
    fn silent_audio_peak_metering() {
        let mut a = SilentAudio::default();
        a.set_volume(100);
        assert_eq!(a.peak_level(), 0);
        // Full-scale stereo blasts the meter (gain 1.0 at volume 100).
        a.queue_pcm(&[30_000, -30_000, 30_000, -30_000]);
        let mut out = alloc::vec![0i16; 4];
        a.mix(&mut out);
        assert!(a.peak_level() > 900, "peak {}", a.peak_level());
        // Silence decays the meter; muted output decays it too.
        a.queue_pcm(&[0, 0, 0, 0]);
        a.mix(&mut out);
        let decayed = a.peak_level();
        assert!(decayed < 900 && decayed > 0, "decayed to {decayed}");
        for _ in 0..40 {
            a.pump(); // idle pumps decay without allocating/mixing
        }
        assert!(a.peak_level() < 10, "idle decay to {}", a.peak_level());
    }

    #[test]
    fn offscreen_present_rect_and_modeset() {
        let mut d = OffscreenDisplay::new(32, 24);
        assert!(d.capabilities().has(Capabilities::MODESET | Capabilities::RECT_PRESENT));
        let red = alloc::vec![0x00ff0000; 32 * 24];
        d.present(&red, 32).unwrap();
        let green = alloc::vec![0x0000ff00; 32 * 24];
        d.present_rect(&green, 32, Rect { x: 4, y: 4, w: 4, h: 4 }).unwrap();
        assert_eq!(d.pixel(5, 5), 0x0000ff00, "inside the rect");
        assert_eq!(d.pixel(0, 0), 0x00ff0000, "outside the rect untouched");
        assert_eq!(d.pixel(9, 9), 0x00ff0000, "outside the rect untouched");
        assert!(d.present_rect(&green[..10], 32, Rect { x: 0, y: 0, w: 4, h: 4 }).is_err());

        // Modeset: shrink preserves the top-left overlap, grow pads black.
        assert!(d.set_mode(16, 12));
        assert_eq!(d.geometry(), (16, 12));
        assert_eq!(d.pixel(5, 5), 0x0000ff00);
        assert_eq!(d.pixel(15, 11), 0x00ff0000);
        assert!(d.set_mode(64, 48));
        assert_eq!(d.pixel(15, 11), 0x00ff0000);
        assert_eq!(d.pixel(40, 40), 0);
        assert!(!d.set_mode(0, 10));
        assert_eq!(d.geometry(), (64, 48));
    }

    #[test]
    fn basic_display_rect_present_no_modeset() {
        let mut mem = alloc::vec![0u8; 32 * 24 * 4];
        let info = FbInfo { width: 32, height: 24, pitch: 32 * 4, format: crate::display::PixelFormat::Bgrx32 };
        let mut d = Display::new(info, &mut mem).unwrap();
        assert!(d.capabilities().has(Capabilities::RECT_PRESENT));
        assert!(!d.capabilities().has(Capabilities::MODESET));
        assert!(!d.set_mode(800, 600), "firmware mode is fixed at this layer");
        let blue = alloc::vec![0x000000ff; 32 * 24];
        d.present_rect(&blue, 32, Rect { x: 2, y: 2, w: 3, h: 3 }).unwrap();
        assert_eq!(d.pixel(3, 3), 0x000000ff);
        assert_eq!(d.pixel(0, 0), 0);
        // The default trait rect path covers the whole screen via present().
        assert!(d.present_rect(&blue, 32, Rect { x: 0, y: 0, w: 32, h: 24 }).is_ok());
        assert_eq!(d.pixel(31, 23), 0x000000ff);
    }

    #[test]
    fn input_queue_drops_oldest_when_full() {
        let mut q = InputQueue::default();
        for i in 0..300u32 {
            q.push(InputEvent::Key(KeyEvent { key: i, ch: 0, down: true, mods: 0 }));
        }
        assert_eq!(q.len(), InputQueue::CAPACITY);
        match q.poll() {
            Some(InputEvent::Key(k)) => assert_eq!(k.key, 44), // 300-256 dropped + kept
            other => panic!("expected first surviving key, got {other:?}"),
        }
        q.push(InputEvent::Mouse(MouseEvent { dx: 1, dy: -1, wheel: 0, buttons: 0 }));
        assert!(q.poll().is_some());
    }
}
