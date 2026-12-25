//! Intel High Definition Audio controller driver (ICH6 and later chipsets, QEMU `intel-hda`): polled, one output.
//!
//! Bring-up: controller reset, CORB/RIRB command rings, then the first codec's audio function group is walked for an
//! output pin (speaker, line out or headphones) wired to a DAC through at most three mixers or selectors. That path is
//! powered, unmuted and pointed at output stream 1 (48 kHz, 16-bit stereo), which loops over a DMA ring of
//! [`RING`] bytes. [`Hda::poll`] keeps [`LEAD`] bytes ahead of the play position filled from the mixer: queued PCM
//! plus generated tones, scaled by the volume in software (so it works with every codec), and silence behind that
//! so a late poll plays nothing rather than stale sound.

use crate::hw::{DmaArena, Mmio};
use crate::DriverError;
use alloc::collections::VecDeque;
use alloc::vec::Vec;

const GCAP: usize = 0x00;
const GCTL: usize = 0x08;
const STATESTS: usize = 0x0e;
const CORBLBASE: usize = 0x40;
const CORBWP: usize = 0x48;
const CORBRP: usize = 0x4a;
const CORBCTL: usize = 0x4c;
const CORBSIZE: usize = 0x4e;
const RIRBLBASE: usize = 0x50;
const RIRBWP: usize = 0x58;
const RINTCNT: usize = 0x5a;
const RIRBCTL: usize = 0x5c;
const RIRBSTS: usize = 0x5d;
const RIRBSIZE: usize = 0x5e;
const DPLBASE: usize = 0x70;
// stream descriptor registers (relative)
const SD_CTL: usize = 0x00;
const SD_STS: usize = 0x03;
const SD_LPIB: usize = 0x04;
const SD_CBL: usize = 0x08;
const SD_LVI: usize = 0x0c;
const SD_FMT: usize = 0x12;
const SD_BDPL: usize = 0x18;
const SD_BDPU: usize = 0x1c;

/// Arena layout: CORB (1 KiB), RIRB (2 KiB), the buffer descriptor list, the streams' positions, then the sample ring.
const CORB: usize = 0x0000;
const RIRB: usize = 0x0400;
const BDL: usize = 0x0c00;
const POSITIONS: usize = 0x0e00;
const DATA: usize = 0x1000;
/// The sample ring: 64 KiB, about a third of a second at 48 kHz stereo.
pub const RING: usize = 0x1_0000;
/// How far ahead of the play position the mixer writes (about 43 ms): what a sound takes at least to be heard.
pub const LEAD: usize = 0x2000;
/// What is asked for at once after a pause (10 ms).
const FIRST: usize = 480 * 4;
/// With less than this ahead (20 ms: two polls) silence is mixed in for whoever has nothing ready.
const FLOOR: usize = 2 * FIRST;
/// Minimum arena size.
pub const ARENA_BYTES: usize = DATA + RING;

pub const RATE: u32 = 48_000;
/// 48 kHz, 16 bits, 2 channels.
pub const FORMAT: u16 = (1 << 4) | 1;
const STREAM_TAG: u32 = 1;

// codec parameters (verb F00) and widget types
const P_NODES: u32 = 0x04;
const P_FG_TYPE: u32 = 0x05;
const P_WIDGET: u32 = 0x09;
const P_PIN: u32 = 0x0c;
const P_CONN_LEN: u32 = 0x0e;
const P_OUT_AMP: u32 = 0x12;
pub const W_DAC: u32 = 0;
pub const W_MIXER: u32 = 2;
pub const W_SELECTOR: u32 = 3;
pub const W_PIN: u32 = 4;

const SINE: [i16; 256] = [0, 804, 1608, 2410, 3212, 4011, 4808, 5602, 6393, 7179, 7962, 8739, 9512, 10278, 11039, 11793, 12539, 13279, 14010, 14732, 15446, 16151, 16846, 17530, 18204, 18868, 19519, 20159, 20787, 21403, 22005, 22594, 23170, 23731, 24279, 24811, 25329, 25832, 26319, 26790, 27245, 27683, 28105, 28510, 28898, 29268, 29621, 29956, 30273, 30571, 30852, 31113, 31356, 31580, 31785, 31971, 32137, 32285, 32412, 32521, 32609, 32678, 32728, 32757, 32767, 32757, 32728, 32678, 32609, 32521, 32412, 32285, 32137, 31971, 31785, 31580, 31356, 31113, 30852, 30571, 30273, 29956, 29621, 29268, 28898, 28510, 28105, 27683, 27245, 26790, 26319, 25832, 25329, 24811, 24279, 23731, 23170, 22594, 22005, 21403, 20787, 20159, 19519, 18868, 18204, 17530, 16846, 16151, 15446, 14732, 14010, 13279, 12539, 11793, 11039, 10278, 9512, 8739, 7962, 7179, 6393, 5602, 4808, 4011, 3212, 2410, 1608, 804, 0, -804, -1608, -2410, -3212, -4011, -4808, -5602, -6393, -7179, -7962, -8739, -9512, -10278, -11039, -11793, -12539, -13279, -14010, -14732, -15446, -16151, -16846, -17530, -18204, -18868, -19519, -20159, -20787, -21403, -22005, -22594, -23170, -23731, -24279, -24811, -25329, -25832, -26319, -26790, -27245, -27683, -28105, -28510, -28898, -29268, -29621, -29956, -30273, -30571, -30852, -31113, -31356, -31580, -31785, -31971, -32137, -32285, -32412, -32521, -32609, -32678, -32728, -32757, -32767, -32757, -32728, -32678, -32609, -32521, -32412, -32285, -32137, -31971, -31785, -31580, -31356, -31113, -30852, -30571, -30273, -29956, -29621, -29268, -28898, -28510, -28105, -27683, -27245, -26790, -26319, -25832, -25329, -24811, -24279, -23731, -23170, -22594, -22005, -21403, -20787, -20159, -19519, -18868, -18204, -17530, -16846, -16151, -15446, -14732, -14010, -13279, -12539, -11793, -11039, -10278, -9512, -8739, -7962, -7179, -6393, -5602, -4808, -4011, -3212, -2410, -1608, -804];

/// A codec command: 12-bit verbs carry 8 bits of payload, 4-bit verbs (format, amp) 16.
pub fn verb(cad: u32, nid: u32, verb: u32, payload: u32) -> u32 {
    if verb >= 0x100 {
        (cad << 28) | (nid << 20) | (verb << 8) | (payload & 0xff)
    } else {
        (cad << 28) | (nid << 20) | (verb << 16) | (payload & 0xffff)
    }
}

/// One widget as the path search sees it.
#[derive(Clone, Debug, Default)]
pub struct Widget {
    pub nid: u32,
    pub kind: u32,
    /// Pin: can drive an output, its default device (0 line out, 1 speaker, 2 headphones) and whether something is
    /// connected (config default connectivity is not "none").
    pub out_pin: bool,
    pub device: u32,
    pub connected: bool,
    pub conns: Vec<u32>,
}

/// The output path: pin first, DAC last; each step's index is the connection selected to reach the next node.
pub fn find_path(ws: &[Widget]) -> Option<Vec<(u32, usize)>> {
    fn walk(ws: &[Widget], nid: u32, depth: usize, path: &mut Vec<(u32, usize)>) -> bool {
        let Some(w) = ws.iter().find(|w| w.nid == nid) else { return false };
        if w.kind == W_DAC {
            path.push((nid, 0));
            return true;
        }
        if depth == 0 || !(w.kind == W_PIN || w.kind == W_MIXER || w.kind == W_SELECTOR) {
            return false;
        }
        for (i, &c) in w.conns.iter().enumerate() {
            path.push((nid, i));
            if walk(ws, c, depth - 1, path) {
                return true;
            }
            path.pop();
        }
        false
    }
    // speakers first, then line out, then headphones; unconnected jacks last
    let rank = |w: &Widget| (!w.connected as u32) * 10 + match w.device { 1 => 0, 0 => 1, 2 => 2, _ => 3 };
    let mut pins: Vec<&Widget> = ws.iter().filter(|w| w.kind == W_PIN && w.out_pin).collect();
    pins.sort_by_key(|w| rank(w));
    pins.into_iter().find_map(|p| {
        let mut path = Vec::new();
        walk(ws, p.nid, 4, &mut path).then_some(path)
    })
}

/// A generated tone: frequency, frames left, total frames (for the fade in and out).
struct Tone {
    phase: u32,
    step: u32,
    left: u32,
    total: u32,
    gain: i32,
}

/// The software mixer: PCM queued by players plus tones, at a volume. Kept apart from the hardware so it is tested
/// on its own.
#[derive(Default)]
pub struct Mixer {
    pcm: VecDeque<i16>,
    tones: Vec<Tone>,
    /// 0..=100.
    pub volume: u32,
    pub muted: bool,
    /// Frames produced that were not silence (for tests and the boot log).
    pub played: u64,
    /// Output peak since the last few mixes, permille of full scale
    /// (0..=1000), post-gain. Decays 25% per mix so a meter falls when
    /// the music stops.
    pub peak: u16,
}

impl Mixer {
    /// Whether it has nothing to play, and the meter has fallen.
    pub fn silent(&self) -> bool {
        self.pcm.is_empty() && self.tones.is_empty() && self.peak == 0
    }
    /// Queues interleaved stereo samples; returns how many frames were taken (the queue holds about two seconds).
    pub fn queue(&mut self, stereo: &[i16]) -> usize {
        let room = (2 * RATE as usize * 2).saturating_sub(self.pcm.len()) / 2;
        let n = (stereo.len() / 2).min(room);
        self.pcm.extend(&stereo[..n * 2]);
        n
    }
    /// A tone of `hz` for `ms`, starting after `delay_ms`, at `level` % of full scale before the volume.
    pub fn tone(&mut self, hz: u32, ms: u32, delay_ms: u32, level: u32) {
        let total = RATE * ms / 1000;
        let delay = RATE * delay_ms / 1000;
        let step = ((hz as u64) << 32) / RATE as u64;
        self.tones.push(Tone { phase: 0, step: step as u32, left: total + delay, total, gain: level.min(100) as i32 });
    }
    /// The volume-change chime: two short notes, as desktops play when the level changes.
    pub fn chime(&mut self) {
        self.tone(880, 60, 0, 30);
        self.tone(1320, 90, 50, 30);
    }
    /// Fills `out` (interleaved stereo frames).
    pub fn mix(&mut self, out: &mut [i16]) {
        self.mix_with(out, &[]);
    }
    /// [`Self::mix`] together with frames that programs play.
    pub fn mix_with(&mut self, out: &mut [i16], programs: &[i32]) {
        let vol = if self.muted { 0 } else { self.volume.min(100) as i32 };
        // perceived loudness is roughly logarithmic: square the slider for the gain
        let g = vol * vol; // 0..=10000
        let mut any = false;
        let mut pk: i32 = 0;
        for (i, f) in out.chunks_exact_mut(2).enumerate() {
            let (mut l, mut r) = match (self.pcm.pop_front(), self.pcm.pop_front()) {
                (Some(a), Some(b)) => (a as i32, b as i32),
                _ => (0, 0),
            };
            for t in self.tones.iter_mut() {
                if t.left == 0 {
                    continue;
                }
                t.left -= 1;
                if t.left >= t.total {
                    continue; // still in its delay
                }
                let done = t.total - t.left;
                let fade = (RATE / 200).max(1); // 5 ms ramps: no clicks
                let env = (done.min(fade).min(t.left + 1) * 256 / fade) as i32;
                let s = SINE[(t.phase >> 24) as usize] as i32 * t.gain / 100 * env / 256;
                t.phase = t.phase.wrapping_add(t.step);
                l += s;
                r += s;
            }
            if let Some(p) = programs.get(i * 2..i * 2 + 2) {
                l += p[0];
                r += p[1];
            }
            // Loud programs together are cut off, not turned into noise.
            l = l.clamp(-65536, 65535) * g / 10000;
            r = r.clamp(-65536, 65535) * g / 10000;
            any |= l != 0 || r != 0;
            pk = pk.max(l.abs()).max(r.abs());
            f[0] = l.clamp(-32768, 32767) as i16;
            f[1] = r.clamp(-32768, 32767) as i16;
        }
        self.tones.retain(|t| t.left > 0);
        if any {
            self.played += (out.len() / 2) as u64;
        }
        let permille = ((pk * 1000 / 32768).min(1000)) as u16;
        self.peak = (self.peak * 3 / 4).max(permille);
    }
    /// Whether anything is waiting to play.
    pub fn busy(&self) -> bool {
        !self.pcm.is_empty() || !self.tones.is_empty()
    }
}

fn spin(mut f: impl FnMut() -> bool) -> Result<(), DriverError> {
    // Bounded by register reads; each is a VM exit (~10 us) under virtualisation, so keep a dead device to seconds.
    for _ in 0..1_000_000u32 {
        if f() {
            return Ok(());
        }
        core::hint::spin_loop();
    }
    Err(DriverError::Timeout)
}

/// The controller with one output path running.
pub struct Hda<M: Mmio, D: DmaArena> {
    m: M,
    dma: D,
    cad: u32,
    corb_wp: u16,
    rirb_rp: u16,
    sd: usize,
    /// Where in the arena the card writes the play position, and whether it does.
    told: usize,
    tells: bool,
    /// Where the next mixed bytes go in the ring.
    wpos: usize,
    /// Bytes of silence written since the last sound.
    silence: usize,
    pub mixer: Mixer,
    /// Codec vendor/device id and the path's pin and DAC, for the log and the tray.
    pub codec_id: u32,
    pub pin: u32,
    pub dac: u32,
    /// The pin's default device (0 line out, 1 speaker, 2 headphones).
    pub device: u32,
}

impl<M: Mmio, D: DmaArena> Hda<M, D> {
    /// Resets the controller, finds an output path on the first codec and starts the output stream (silent).
    /// `dma` must be 4 KiB aligned, zeroed and at least [`ARENA_BYTES`] long.
    pub fn new(mut m: M, dma: D) -> Result<Self, DriverError> {
        if dma.phys(0) & 0xfff != 0 || dma.len() < ARENA_BYTES {
            return Err(DriverError::Invalid);
        }
        m.write32(GCTL, 0);
        spin(|| m.read32(GCTL) & 1 == 0)?;
        m.write32(GCTL, 1);
        spin(|| m.read32(GCTL) & 1 == 1)?;
        // codecs announce themselves within about 0.5 ms of the reset ending
        spin(|| m.read16(STATESTS) != 0)?;
        let codecs = m.read16(STATESTS);
        let cad = codecs.trailing_zeros();
        let gcap = m.read16(GCAP);
        let (iss, oss) = (((gcap >> 8) & 0xf) as usize, ((gcap >> 12) & 0xf) as usize);
        if oss == 0 {
            return Err(DriverError::Protocol);
        }
        let mut h = Hda { m, dma, cad, corb_wp: 0, rirb_rp: 0, sd: 0x80 + 0x20 * iss, told: POSITIONS + 8 * iss, tells: false, wpos: 0, silence: 0, mixer: Mixer::default(), codec_id: 0, pin: 0, dac: 0, device: 0 };
        h.mixer.volume = 50;
        h.rings()?;
        h.codec()?;
        h.stream()?;
        Ok(h)
    }

    fn rings(&mut self) -> Result<(), DriverError> {
        let m = &mut self.m;
        m.write8(CORBCTL, 0);
        m.write8(RIRBCTL, 0);
        spin(|| m.read8(CORBCTL) & 2 == 0 && m.read8(RIRBCTL) & 2 == 0)?;
        // 256 entries each (the only size every controller offers is checked through the capability bits)
        if m.read8(CORBSIZE) & 0x40 == 0 || m.read8(RIRBSIZE) & 0x40 == 0 {
            return Err(DriverError::Protocol);
        }
        m.write8(CORBSIZE, 2);
        m.write8(RIRBSIZE, 2);
        let (corb, rirb) = (self.dma.phys(CORB), self.dma.phys(RIRB));
        crate::storage::w64(m, CORBLBASE, corb);
        crate::storage::w64(m, RIRBLBASE, rirb);
        // CORB read pointer reset: set the bit, see it, clear it (some controllers never show it: tolerated)
        m.write16(CORBRP, 0x8000);
        let _ = spin(|| m.read16(CORBRP) & 0x8000 != 0);
        m.write16(CORBRP, 0);
        spin(|| m.read16(CORBRP) & 0x8000 == 0)?;
        m.write16(CORBWP, 0);
        m.write16(RIRBWP, 0x8000);
        m.write16(RINTCNT, 1);
        m.write8(CORBCTL, 2);
        // DMA run + response status. No interrupt reaches the CPU (INTCTL stays 0), but the status bit must latch:
        // after RINTCNT responses QEMU fetches no more verbs until that bit is acknowledged.
        m.write8(RIRBCTL, 3);
        self.corb_wp = 0;
        self.rirb_rp = 0;
        Ok(())
    }

    /// Sends one verb and waits for its response.
    pub fn cmd(&mut self, nid: u32, v: u32, payload: u32) -> Result<u32, DriverError> {
        let c = verb(self.cad, nid, v, payload);
        self.corb_wp = (self.corb_wp + 1) % 256;
        self.dma.write(CORB + self.corb_wp as usize * 4, &c.to_le_bytes());
        self.dma.barrier();
        self.m.write16(CORBWP, self.corb_wp);
        let want = (self.rirb_rp + 1) % 256;
        let m = &mut self.m;
        spin(|| m.read16(RIRBWP) & 0xff == want)?;
        self.rirb_rp = want;
        self.m.write8(RIRBSTS, 5); // acknowledge (write 1 to clear): lets the next verb run
        let mut r = [0u8; 4];
        self.dma.read(RIRB + want as usize * 8, &mut r);
        Ok(u32::from_le_bytes(r))
    }
    fn param(&mut self, nid: u32, p: u32) -> Result<u32, DriverError> {
        self.cmd(nid, 0xf00, p)
    }

    fn codec(&mut self) -> Result<(), DriverError> {
        self.codec_id = self.param(0, 0)?;
        let nodes = self.param(0, P_NODES)?;
        let (start, count) = ((nodes >> 16) & 0xff, nodes & 0xff);
        let afg = (start..start + count).find(|&n| self.param(n, P_FG_TYPE).is_ok_and(|t| t & 0xff == 1)).ok_or(DriverError::Protocol)?;
        self.cmd(afg, 0x705, 0)?; // D0
        let sub = self.param(afg, P_NODES)?;
        let (ws, wn) = ((sub >> 16) & 0xff, sub & 0xff);
        let mut widgets = Vec::new();
        for nid in ws..ws + wn {
            let caps = self.param(nid, P_WIDGET)?;
            let kind = (caps >> 20) & 0xf;
            let mut w = Widget { nid, kind, ..Default::default() };
            if kind == W_PIN {
                let pc = self.param(nid, P_PIN)?;
                let cfg = self.cmd(nid, 0xf1c, 0)?;
                w.out_pin = pc & (1 << 4) != 0;
                w.device = (cfg >> 20) & 0xf;
                w.connected = (cfg >> 30) != 1;
            }
            if caps & (1 << 8) != 0 {
                let len = self.param(nid, P_CONN_LEN)?;
                let long = len & 0x80 != 0;
                let n = (len & 0x7f) as usize;
                let per = if long { 2 } else { 4 };
                let mut i = 0;
                while i < n {
                    let e = self.cmd(nid, 0xf02, i as u32)?;
                    for k in 0..per.min(n - i) {
                        let c = if long { (e >> (16 * k)) & 0xffff } else { (e >> (8 * k)) & 0xff };
                        w.conns.push(c & 0x7fff);
                    }
                    i += per;
                }
            }
            widgets.push(w);
        }
        let path = find_path(&widgets).ok_or(DriverError::Protocol)?;
        self.pin = path[0].0;
        self.dac = path[path.len() - 1].0;
        self.device = widgets.iter().find(|w| w.nid == self.pin).map_or(0, |w| w.device);
        for (i, &(nid, sel)) in path.iter().enumerate() {
            let kind = widgets.iter().find(|w| w.nid == nid).map_or(0, |w| w.kind);
            self.cmd(nid, 0x705, 0)?; // power D0
            if kind == W_PIN || kind == W_SELECTOR {
                self.cmd(nid, 0x701, sel as u32)?;
            }
            // unmute: the output amp at its 0 dB step, and on a mixer the input that leads on
            let out = self.param(nid, P_OUT_AMP).unwrap_or(0);
            let zero_db = out & 0x7f;
            self.cmd(nid, 0x3, (1 << 15) | (3 << 12) | zero_db)?;
            if kind == W_MIXER && i + 1 < path.len() {
                self.cmd(nid, 0x3, (1 << 14) | (3 << 12) | ((sel as u32) << 8))?;
            }
            if kind == W_PIN {
                let hp = if widgets.iter().any(|w| w.nid == nid && w.device == 2) { 0x80 } else { 0 };
                self.cmd(nid, 0x707, 0x40 | hp)?; // output enable
                let _ = self.cmd(nid, 0x70c, 2); // EAPD on (external amplifier), where there is one
            }
        }
        self.cmd(self.dac, 0x2, FORMAT as u32)?;
        self.cmd(self.dac, 0x706, STREAM_TAG << 4)?;
        Ok(())
    }

    fn stream(&mut self) -> Result<(), DriverError> {
        let sd = self.sd;
        let m = &mut self.m;
        m.write8(sd + SD_CTL, 0);
        spin(|| m.read8(sd + SD_CTL) & 2 == 0)?;
        m.write8(sd + SD_CTL, 1);
        spin(|| m.read8(sd + SD_CTL) & 1 == 1)?;
        m.write8(sd + SD_CTL, 0);
        spin(|| m.read8(sd + SD_CTL) & 1 == 0)?;
        // two descriptors, each half the ring
        for i in 0..2 {
            let mut e = [0u8; 16];
            e[..8].copy_from_slice(&self.dma.phys(DATA + i * RING / 2).to_le_bytes());
            e[8..12].copy_from_slice(&((RING / 2) as u32).to_le_bytes());
            self.dma.write(BDL + i * 16, &e);
        }
        self.dma.write(DATA, &alloc::vec![0u8; RING]);
        self.dma.barrier();
        let m = &mut self.m;
        m.write32(sd + SD_CBL, RING as u32);
        m.write16(sd + SD_LVI, 1);
        m.write16(sd + SD_FMT, FORMAT);
        let bdl = self.dma.phys(BDL);
        m.write32(sd + SD_BDPL, bdl as u32);
        m.write32(sd + SD_BDPU, (bdl >> 32) as u32);
        // The card keeps its positions in memory (bit 0): reading a register takes long in a virtual machine.
        let positions = self.dma.phys(POSITIONS);
        m.write32(DPLBASE + 4, (positions >> 32) as u32);
        m.write32(DPLBASE, positions as u32 | 1);
        m.write8(sd + SD_STS, 0x1c); // clear status bits
        m.write8(sd + 2, (STREAM_TAG << 4) as u8);
        m.write8(sd + SD_CTL, 2); // run
        self.wpos = LEAD;
        Ok(())
    }

    /// The hardware's play position in the ring.
    pub fn position(&mut self) -> usize {
        let mut p = [0u8; 4];
        self.dma.read(self.told, &mut p);
        let p = u32::from_le_bytes(p);
        self.tells |= p != 0;
        // A card that never writes it is asked.
        (if self.tells { p } else { self.m.read32(self.sd + SD_LPIB) }) as usize % RING
    }

    /// Tops the ring up to [`LEAD`] bytes ahead of the play position and silences the rest. `programs`, if any play, adds
    /// their next frames; with it comes how many they have ready.
    pub fn poll(&mut self, mut programs: Option<(usize, &mut dyn FnMut(&mut [i32]))>) {
        // The whole ring is silent and nothing is to be played: leave the card alone. Asking it for its position takes long
        // in a virtual machine.
        if programs.is_some() || !self.mixer.silent() {
            self.silence = 0;
        } else if self.silence > RING + LEAD {
            return;
        }
        let pos = self.position() & !3;
        if (self.wpos + RING - pos) % RING > LEAD + 4 {
            // Fell behind (nothing played, or no poll for a while): what lies ahead is silence. Players start behind most
            // of it, or they would have to have that much ready at once.
            self.wpos = (pos + LEAD - FIRST) % RING;
        }
        let mut n = due((self.wpos + RING - pos) % RING, programs.as_ref().map(|p| p.0));
        let (mut buf, mut more) = (alloc::vec![0i16; 2048], alloc::vec![0i32; 2048]);
        while n > 0 {
            let chunk = n.min(buf.len() * 2).min(RING - self.wpos);
            let s = &mut buf[..chunk / 2];
            more[..chunk / 2].fill(0);
            if let Some((_, p)) = &mut programs {
                p(&mut more[..chunk / 2]);
            }
            self.mixer.mix_with(s, &more[..chunk / 2]);
            let bytes: Vec<u8> = s.iter().flat_map(|v| v.to_le_bytes()).collect();
            self.dma.write(DATA + self.wpos, &bytes);
            self.wpos = (self.wpos + chunk) % RING;
            self.silence += chunk;
            n -= chunk;
        }
        // Whatever the hardware reaches before the next poll is silence, not old sound: up to what it plays now.
        let (mut at, mut left) = (self.wpos, (pos + RING - FIRST - self.wpos) % RING);
        while left > 0 {
            let part = left.min(RING - at).min(4096);
            self.dma.write(DATA + at, &[0; 4096][..part]);
            (at, left) = ((at + part) % RING, left - part);
        }
        self.dma.barrier();
    }
}

/// How many bytes to add to a ring that is filled `ahead` bytes ahead, when programs that play have `ready` frames. No more
/// than those while it lasts: they may have been held up like the card, and the sound goes on without a gap if they catch up.
fn due(ahead: usize, ready: Option<usize>) -> usize {
    let room = LEAD.saturating_sub(ahead);
    ready.map_or(room, |r| room.min(r.saturating_mul(4).max(FLOOR.saturating_sub(ahead))))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn asks_programs_for_what_they_have_while_it_lasts() {
        assert_eq!((due(0, None), due(LEAD - FIRST, None), due(LEAD + 4, None)), (LEAD, FIRST, 0));
        assert_eq!(due(LEAD - FIRST, Some(FIRST / 4)), FIRST, "enough");
        assert_eq!((due(FLOOR + 400, Some(10)), due(FLOOR, Some(0))), (40, 0), "the rest comes later");
        assert_eq!(due(FLOOR - FIRST, Some(10)), FIRST, "nearly dry: whoever has nothing is silent");
        assert_eq!(due(FLOOR, Some(usize::MAX)), LEAD - FLOOR);
    }

    #[test]
    fn verbs_encode() {
        assert_eq!(verb(0, 2, 0xf00, 0x09), 0x002f_0009);
        assert_eq!(verb(1, 3, 0x3, 0xb07f), 0x1033_b07f);
    }

    fn w(nid: u32, kind: u32, conns: &[u32]) -> Widget {
        Widget { nid, kind, conns: conns.to_vec(), connected: true, ..Default::default() }
    }

    #[test]
    fn finds_a_speaker_path_through_a_mixer() {
        let mut hp = w(0x21, W_PIN, &[0x0c]);
        (hp.out_pin, hp.device) = (true, 2);
        let mut spk = w(0x14, W_PIN, &[0x0d, 0x0c]);
        (spk.out_pin, spk.device) = (true, 1);
        let ws = alloc::vec![w(0x02, W_DAC, &[]), w(0x03, W_DAC, &[]), w(0x0c, W_MIXER, &[0x02]), w(0x0d, W_MIXER, &[0x0b]), hp, spk];
        // the speaker wins; its first input leads nowhere, so the second (index 1) is selected
        assert_eq!(find_path(&ws).unwrap(), alloc::vec![(0x14, 1), (0x0c, 0), (0x02, 0)]);
        assert!(find_path(&[w(0x02, W_DAC, &[])]).is_none(), "no pin: no path");
    }

    #[test]
    fn mixer_plays_tones_and_pcm_at_the_volume() {
        let mut m = Mixer { volume: 100, ..Default::default() };
        m.tone(1000, 10, 0, 100);
        let mut out = alloc::vec![0i16; 960];
        m.mix(&mut out);
        let peak = out.iter().map(|v| v.unsigned_abs()).max().unwrap();
        assert!(peak > 30000, "full scale tone, got {peak}");
        assert_eq!(out[0], 0, "fades in");
        assert!(!m.busy(), "10 ms at 48 kHz is 480 frames: done");
        m.volume = 50;
        assert_eq!(m.queue(&[20000, -20000]), 1);
        let mut o = [0i16; 2];
        m.mix(&mut o);
        assert_eq!(o, [5000, -5000], "50 % is a quarter of the amplitude");
        m.muted = true;
        m.queue(&[20000, 20000]);
        m.mix(&mut o);
        assert_eq!(o, [0, 0]);
        let mut d = Mixer { volume: 100, ..Default::default() };
        d.tone(500, 10, 20, 100);
        let mut early = alloc::vec![0i16; 1920];
        d.mix(&mut early);
        assert!(early[..1900].iter().all(|&v| v == 0), "delayed tone is silent at first");
    }
}
