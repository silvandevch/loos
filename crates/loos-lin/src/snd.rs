//! Sound as programs see it: `/dev/snd/controlC0` and `/dev/snd/pcmC0D0p` with the interface of Linux's ALSA
//! (`include/uapi/sound/asound.h`). The unmodified `libasound` speaks it, and through that Wine, SDL and most games. It also
//! converts: this card plays 48 kHz, 16 bits, stereo only.
//!
//! Every program that opens the card gets a *stream* of its own with its own buffer ([`Pcm`]). The sound card sets the pace:
//! its driver asks for the next frames of all streams added up ([`LinSystem::play`]), which moves their play positions on.
//! So nothing drifts, and a program that waits for room in its buffer is woken by the card's clock.
//!
//! Positions count frames and wrap at the *boundary*, a multiple of the buffer size, as ALSA has it.

use super::*;

/// Frames per second.
pub const RATE: u64 = 48_000;
/// Bytes of a frame.
const FRAME: usize = 4;
/// Streams at a time.
const STREAMS: usize = 32;
/// Frames in a period and a buffer. The card takes about 10 ms at once, so a buffer holds several times that.
const PERIOD: (u32, u32) = (240, 16_384);
const BUFFER: (u32, u32) = (1_920, 65_536);
const PERIODS: (u32, u32) = (2, 256);

/// The stream is not in a state for this.
const EBADFD: i64 = 77;

const OPEN: u32 = 0;
const SETUP: u32 = 1;
const PREPARED: u32 = 2;
const RUNNING: u32 = 3;
const XRUN: u32 = 4;
const DRAINING: u32 = 5;
const PAUSED: u32 = 6;

// Offsets in `struct snd_pcm_hw_params`.
const MASKS: usize = 4;
const INTERVALS: usize = 260;
const CHANGED: usize = 516;
const INFO: usize = 520;
/// mmap, valid during it, interleaved, block transfer, pause; positions move in large steps.
const FEATURES: u32 = 0x1 | 0x2 | 0x100 | 0x1_0000 | 0x8_0000 | 0x10;

pub(super) type PcmRef = Rc<RefCell<Pcm>>;

/// A stream.
pub(super) struct Pcm {
    pub(super) id: u32,
    state: u32,
    buf: SharedBuf,
    /// Frames in the buffer and in a period.
    size: u64,
    period: u64,
    boundary: u64,
    /// What has been played, and written.
    hw: u64,
    appl: u64,
    avail_min: u64,
    start_at: u64,
    stop_at: u64,
    /// When it started or stopped, and when `hw` last moved, on the monotonic clock.
    since: u64,
    moved: u64,
    /// Frames of the write that is being waited for that are in the buffer already.
    partial: u64,
    /// Interleaved writes (not mmap) were chosen.
    monotonic: bool,
}

impl Pcm {
    fn new(id: u32) -> Self {
        Pcm { id, state: OPEN, buf: Rc::new(RefCell::new(PageBuf::zeroed(0))), size: 0, period: 0, boundary: 1, hw: 0, appl: 0, avail_min: 1, start_at: 1, stop_at: 0, since: 0, moved: 0, partial: 0, monotonic: false }
    }
    /// Frames written and not played. Negative when the card is ahead (it was told not to stop).
    fn waiting(&self) -> i64 {
        let d = self.appl as i64 - self.hw as i64;
        let half = self.boundary as i64 / 2;
        if d > half { d - self.boundary as i64 } else if d < -half { d + self.boundary as i64 } else { d }
    }
    /// Room in the buffer, in frames.
    fn avail(&self) -> u64 {
        (self.size as i64 - self.waiting()).max(0) as u64
    }
    fn add(&self, at: u64, n: u64) -> u64 {
        (at + n) % self.boundary
    }
    fn enter(&mut self, state: u32, now: u64) {
        (self.state, self.since) = (state, now);
    }
    /// What `poll` says: room for writing, and trouble.
    pub(super) fn ready(&self) -> (bool, bool) {
        match self.state {
            PREPARED | RUNNING | PAUSED => (self.avail() >= self.avail_min, false),
            DRAINING => (false, false),
            _ => (true, true),
        }
    }

    /// Frames it could play now; `None`: it does not run. One that ends, or goes on whatever happens, holds up nobody.
    fn supply(&self) -> Option<usize> {
        match self.state {
            RUNNING if self.stop_at <= self.size => Some(self.waiting().max(0) as usize),
            RUNNING | DRAINING => Some(usize::MAX),
            _ => None,
        }
    }

    /// Adds the next frames to `out` (stereo pairs). False if the stream needs nothing.
    fn play(&mut self, out: &mut [i32], now: u64) -> bool {
        if !matches!(self.state, RUNNING | DRAINING) {
            return false;
        }
        let want = out.len() as u64 / 2;
        let have = (self.waiting().max(0) as u64).min(want);
        let mut bytes = vec![0u8; have as usize * FRAME];
        self.copy(self.hw, &mut bytes, false);
        for (o, s) in out.iter_mut().zip(bytes.chunks_exact(2)) {
            *o += i32::from(i16::from_le_bytes([s[0], s[1]]));
        }
        self.moved = now;
        if self.state == DRAINING {
            self.hw = self.add(self.hw, have);
            if self.waiting() <= 0 {
                self.enter(SETUP, now);
            }
        } else {
            self.hw = self.add(self.hw, want.min(self.size));
            if have < want && self.avail() >= self.stop_at {
                // Less than was needed: the program was too slow. It has to start again.
                self.hw = if self.waiting() < 0 { self.appl } else { self.hw };
                self.enter(XRUN, now);
            }
        }
        true
    }

    /// Between the buffer from frame `at` on and `bytes`.
    fn copy(&self, at: u64, bytes: &mut [u8], write: bool) {
        let (mut off, mut done) = ((at % self.size.max(1)) as usize * FRAME, 0);
        let end = self.size as usize * FRAME;
        while done < bytes.len() {
            let n = (end - off).min(bytes.len() - done);
            if write {
                self.buf.borrow_mut().write_at(off, &bytes[done..done + n]);
            } else {
                self.buf.borrow().read_at(off, &mut bytes[done..done + n]);
            }
            (off, done) = (0, done + n);
        }
    }
}

/// An interval of ALSA's: its ends, whether they are left out, whether only whole numbers count.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Interval {
    min: u32,
    max: u32,
    openmin: bool,
    openmax: bool,
    integer: bool,
}
impl Interval {
    const fn new(min: u32, max: u32) -> Self {
        Interval { min, max, openmin: false, openmax: false, integer: true }
    }
    fn read(b: &[u8]) -> Self {
        let v = |i: usize| u32::from_le_bytes([b[i], b[i + 1], b[i + 2], b[i + 3]]);
        Interval { min: v(0), max: v(4), openmin: v(8) & 1 != 0, openmax: v(8) & 2 != 0, integer: v(8) & 4 != 0 }
    }
    fn write(&self, b: &mut [u8]) {
        let flags = u32::from(self.openmin) | u32::from(self.openmax) << 1 | u32::from(self.integer) << 2;
        for (i, v) in [self.min, self.max, flags].into_iter().enumerate() {
            b[i * 4..i * 4 + 4].copy_from_slice(&v.to_le_bytes());
        }
    }
    /// What both allow.
    fn and(self, o: Self) -> Option<Self> {
        let mut r = self;
        if o.min > r.min || o.min == r.min && o.openmin {
            (r.min, r.openmin) = (o.min, o.openmin);
        }
        if o.max < r.max || o.max == r.max && o.openmax {
            (r.max, r.openmax) = (o.max, o.openmax);
        }
        r.integer |= o.integer;
        if r.integer {
            if core::mem::take(&mut r.openmin) {
                r.min = r.min.saturating_add(1);
            }
            if core::mem::take(&mut r.openmax) {
                r.max = r.max.checked_sub(1)?;
            }
        }
        (r.min < r.max || r.min == r.max && !r.openmin && !r.openmax).then_some(r)
    }
    /// The whole numbers in it times `mul` / `div`.
    fn whole(self) -> (u64, u64) {
        (u64::from(self.min) + u64::from(self.openmin), u64::from(self.max).saturating_sub(u64::from(self.openmax)))
    }
    /// The frames whose duration in microseconds is in it.
    fn frames_of_time(self) -> Interval {
        let (lo, hi) = (u64::from(self.min) * RATE, u64::from(self.max) * RATE);
        let min = if self.openmin { lo / 1_000_000 + 1 } else { lo.div_ceil(1_000_000) };
        let max = if self.openmax { hi.div_ceil(1_000_000).saturating_sub(1) } else { hi / 1_000_000 };
        Interval::new(min.min(u64::from(u32::MAX)) as u32, max.min(u64::from(u32::MAX)) as u32)
    }
    /// The durations of these many frames.
    fn time_of_frames(self) -> Interval {
        let (lo, hi) = (u64::from(self.min) * 1_000_000, u64::from(self.max) * 1_000_000);
        Interval { min: (lo / RATE) as u32, openmin: lo % RATE != 0, max: hi.div_ceil(RATE) as u32, openmax: hi % RATE != 0, integer: false }
    }
}

/// Numbers of the intervals in `hw_params`, from its first one.
const PERIOD_TIME: usize = 4;
const PERIOD_SIZE: usize = 5;
const PERIOD_BYTES: usize = 6;
const PERIOD_COUNT: usize = 7;
const BUFFER_TIME: usize = 8;
const BUFFER_SIZE: usize = 9;
const BUFFER_BYTES: usize = 10;

/// Narrows what the program asks for in `b` (`struct snd_pcm_hw_params`) to what the card can do. With `choose`, one
/// configuration is left: the shortest period, and as much buffer as is allowed.
fn refine(b: &mut [u8], choose: bool) -> Result<(u32, u32), i64> {
    let before = b.to_vec();
    // Access: mapped or written, interleaved. Format: S16_LE. Subformat: the standard one.
    for (i, allowed) in [1u32 | 1 << 3, 1 << 2, 1].into_iter().enumerate() {
        let at = MASKS + i * 32;
        let v = u32::from_le_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]]) & allowed;
        if v == 0 {
            return err(EINVAL);
        }
        b[at..at + 32].fill(0);
        let v = if choose { v & v.wrapping_neg() } else { v };
        b[at..at + 4].copy_from_slice(&v.to_le_bytes());
    }
    let mut v: Vec<Interval> = (0..12).map(|i| Interval::read(&b[INTERVALS + i * 12..])).collect();
    let mut meet = |v: &mut Vec<Interval>, i: usize, with: Interval| -> Result<Interval, i64> {
        v[i] = v[i].and(with).ok_or(EINVAL)?;
        Ok(v[i])
    };
    for (i, only) in [16, 32, 2, RATE as u32].into_iter().enumerate() {
        meet(&mut v, i, Interval::new(only, only))?;
    }
    meet(&mut v, PERIOD_SIZE, Interval::new(PERIOD.0, PERIOD.1))?;
    meet(&mut v, BUFFER_SIZE, Interval::new(BUFFER.0, BUFFER.1))?;
    meet(&mut v, PERIOD_COUNT, Interval::new(PERIODS.0, PERIODS.1))?;
    let mut chosen = 0;
    loop {
        let old = v.clone();
        for (size, time, bytes) in [(PERIOD_SIZE, PERIOD_TIME, PERIOD_BYTES), (BUFFER_SIZE, BUFFER_TIME, BUFFER_BYTES)] {
            let in_time = v[time].frames_of_time();
            meet(&mut v, size, in_time)?;
            let (lo, hi) = v[bytes].whole();
            let s = meet(&mut v, size, Interval::new(lo.div_ceil(4) as u32, (hi / 4) as u32))?;
            meet(&mut v, bytes, Interval::new(s.min * 4, s.max * 4))?;
            meet(&mut v, time, s.time_of_frames())?;
        }
        // buffer = period * periods
        let (p, n, s) = (v[PERIOD_SIZE], v[PERIOD_COUNT], v[BUFFER_SIZE]);
        meet(&mut v, BUFFER_SIZE, Interval::new(p.min * n.min, p.max.saturating_mul(n.max)))?;
        meet(&mut v, PERIOD_COUNT, Interval::new(s.min.div_ceil(p.max), s.max / p.min))?;
        meet(&mut v, PERIOD_SIZE, Interval::new(s.min.div_ceil(n.max), s.max / n.min))?;
        if v != old {
            continue;
        }
        if !choose || chosen == 2 {
            break;
        }
        // First the period, then the largest buffer made of whole periods.
        if chosen == 0 {
            let p = v[PERIOD_SIZE].min;
            meet(&mut v, PERIOD_SIZE, Interval::new(p, p))?;
        } else {
            let (p, s) = (v[PERIOD_SIZE].min, v[BUFFER_SIZE]);
            let n = s.max / p;
            if n * p < s.min {
                return err(EINVAL);
            }
            meet(&mut v, BUFFER_SIZE, Interval::new(n * p, n * p))?;
        }
        chosen += 1;
    }
    // Bits, frame bits, channels, rate ... and the tick, which nobody uses.
    for (i, x) in v.iter().enumerate().take(11) {
        x.write(&mut b[INTERVALS + i * 12..]);
    }
    let differs = |at: usize, n: usize| b[at..at + n] != before[at..at + n];
    let changed = (0..3).filter(|i| differs(MASKS + i * 32, 32)).map(|i| 1u32 << i).chain((0..12).filter(|i| differs(INTERVALS + i * 12, 12)).map(|i| 1 << (i + 8))).sum::<u32>();
    b[CHANGED - 4..CHANGED].fill(0); // nothing requested any more
    for (at, v) in [(CHANGED, changed), (INFO, FEATURES), (INFO + 4, 16), (INFO + 8, RATE as u32), (INFO + 12, 1)] {
        b[at..at + 4].copy_from_slice(&v.to_le_bytes());
    }
    b[INFO + 16..INFO + 24].fill(0); // no FIFO
    Ok((v[PERIOD_SIZE].min, v[BUFFER_SIZE].min))
}

/// The card.
#[derive(Default)]
pub(super) struct Snd {
    /// Frames between a stream's play position and the speaker; none: there is no card.
    latency: Option<u64>,
    streams: Vec<alloc::rc::Weak<RefCell<Pcm>>>,
    opened: u32,
}

/// Name fields: (offset, size, text).
fn texts(b: &mut [u8], fields: &[(usize, &str)]) {
    for (at, t) in fields {
        b[*at..*at + t.len()].copy_from_slice(t.as_bytes());
    }
}

impl<F: LinFs> LinSystem<F> {
    /// Gives programs a sound card, whose driver calls [`Self::play`]. `latency`: frames it holds itself.
    pub fn attach_sound(&mut self, latency: u64) {
        self.snd.latency = Some(latency);
    }
    pub(super) fn has_sound(&self) -> bool {
        self.snd.latency.is_some()
    }

    /// The frames that every running stream has ready; `None`: none runs. A card with some left to play asks for no more
    /// than that, and for the rest a moment later: a program that was held up can catch up before it is heard.
    pub fn sound_ready(&self) -> Option<usize> {
        self.snd.streams.iter().filter_map(alloc::rc::Weak::upgrade).filter_map(|s| s.borrow().supply()).min()
    }

    /// The card needs the next frames: those of all streams are added to `out` (stereo pairs). False if nothing plays.
    pub fn play(&mut self, out: &mut [i32]) -> bool {
        self.snd.streams.retain(|s| s.strong_count() > 0);
        let mut any = false;
        let mut look = Vec::new();
        for s in self.snd.streams.iter().filter_map(alloc::rc::Weak::upgrade) {
            let mut s = s.borrow_mut();
            if s.play(out, self.now_ns) {
                any = true;
                if s.state != RUNNING || s.avail() >= s.avail_min {
                    look.push(s.id);
                }
            }
        }
        look.into_iter().for_each(|id| self.wake_on(Wait::Sound(id)));
        self.drain();
        any
    }

    pub(super) fn open_pcm(&mut self) -> Result<FKind, i64> {
        self.snd.streams.retain(|s| s.strong_count() > 0);
        if self.snd.streams.len() >= STREAMS {
            return err(EBUSY);
        }
        self.snd.opened += 1;
        let s = Rc::new(RefCell::new(Pcm::new(self.snd.opened)));
        self.snd.streams.push(Rc::downgrade(&s));
        Ok(FKind::Pcm(s))
    }

    /// `struct snd_pcm_info`.
    fn pcm_info(&self) -> [u8; 288] {
        let mut b = [0u8; 288];
        texts(&mut b, &[(16, "LoOS"), (80, "LoOS Audio"), (160, "subdevice #0")]);
        b[200..204].copy_from_slice(&(STREAMS as u32).to_le_bytes());
        b[204..208].copy_from_slice(&((STREAMS - self.snd.streams.len().min(STREAMS)) as u32).to_le_bytes());
        b
    }

    /// ioctls of `/dev/snd/controlC0`.
    pub(super) fn sound_control(&mut self, p: &mut Process, a: [u64; 6]) -> Result<Sys, i64> {
        let arg = a[2];
        match a[1] {
            0x8004_5500 => p.mem.write_u32(arg, 0x2_000a)?, // PVERSION
            0x8178_5501 => {
                // CARD_INFO
                let mut b = [0u8; 376];
                texts(&mut b, &[(8, "LoOS"), (24, "LoOS"), (40, "LoOS Audio"), (72, "LoOS Audio"), (168, "LoOS Mixer")]);
                p.mem.write(arg, &b)?;
            }
            0xc050_5510 => {
                // ELEM_LIST: no controls; the volume is the desktop's
                p.mem.write(arg + 8, &[0; 8])?;
            }
            0x8004_5530 => {
                // PCM_NEXT_DEVICE: the one after this
                let next = if p.mem.read_u32(arg)? as i32 == -1 { 0 } else { u32::MAX };
                p.mem.write_u32(arg, next)?;
            }
            0xc004_5520 | 0xc004_5540 => p.mem.write_u32(arg, u32::MAX)?, // no hwdep, no MIDI
            0xc120_5531 => {
                // PCM_INFO {device, subdevice, stream}
                let (device, sub, stream) = (p.mem.read_u32(arg)?, p.mem.read_u32(arg + 4)?, p.mem.read_u32(arg + 8)?);
                if device != 0 || stream != 0 || sub as usize >= STREAMS {
                    return err(ENOENT);
                }
                let info = self.pcm_info();
                p.mem.write(arg, &info)?;
            }
            0x4004_5532 | 0xc004_5516 => {} // PCM_PREFER_SUBDEVICE, SUBSCRIBE_EVENTS: there are none
            0x8004_55d1 => p.mem.write_u32(arg, 0)?, // POWER_STATE: on
            _ => return err(ENOTTY),
        }
        Ok(Sys::Ret(0))
    }

    /// ioctls of a stream.
    pub(super) fn sound_ioctl(&mut self, p: &mut Process, tid: Pid, s: &PcmRef, a: [u64; 6], nonblock: bool) -> Result<Sys, i64> {
        let (arg, now, latency) = (a[2], self.now_ns, self.snd.latency.unwrap_or(0));
        let s = &mut *s.borrow_mut();
        match a[1] {
            0x8004_4100 => p.mem.write_u32(arg, 0x2_0012)?, // PVERSION
            0x4004_4104 | 0x4004_4102 => {} // USER_PVERSION, TSTAMP
            0x4004_4103 => s.monotonic = p.mem.read_u32(arg)? != 0, // TTSTAMP
            0x8120_4101 => {
                let info = self.pcm_info();
                p.mem.write(arg, &info)?;
            }
            nr @ (0xc260_4110 | 0xc260_4111) => {
                // HW_REFINE, HW_PARAMS
                let set = nr & 1 != 0;
                if set && !matches!(s.state, OPEN | SETUP | PREPARED) {
                    return err(EBADFD);
                }
                let mut b = p.mem.read_vec(arg, 608)?;
                let (period, size) = refine(&mut b, set)?;
                p.mem.write(arg, &b)?;
                if set {
                    (s.period, s.size) = (u64::from(period), u64::from(size));
                    s.buf = Rc::new(RefCell::new(PageBuf::zeroed(s.size * FRAME as u64)));
                    s.boundary = s.size;
                    while s.boundary * 2 <= i64::MAX as u64 - s.size {
                        s.boundary *= 2;
                    }
                    (s.avail_min, s.start_at, s.stop_at, s.hw, s.appl, s.partial) = (s.period, 1, s.size, 0, 0, 0);
                    s.enter(SETUP, now);
                }
            }
            0x4112 => {
                // HW_FREE
                s.size = 0;
                s.enter(OPEN, now);
            }
            nr if s.state == OPEN && nr != 0xc088_4123 => return err(EBADFD),
            0xc088_4113 => {
                // SW_PARAMS
                let v = |p: &mut Process, at: u64| p.mem.read_u64(arg + at);
                (s.avail_min, s.start_at, s.stop_at) = (v(p, 16)?.max(1), v(p, 32)?, v(p, 40)?);
                s.monotonic = p.mem.read_u32(arg + 76)? != 0;
                p.mem.write_u64(arg + 64, s.boundary)?;
            }
            0x8098_4120 | 0xc098_4124 => {
                // STATUS, STATUS_EXT
                let mut b = [0u8; 152];
                let clock = |ns: u64| if s.monotonic { ns } else { ns + self.epoch_base_s * 1_000_000_000 };
                b[..4].copy_from_slice(&s.state.to_le_bytes());
                for (at, ns) in [(8, clock(s.since)), (24, clock(now))] {
                    b[at..at + 8].copy_from_slice(&(ns / 1_000_000_000).to_le_bytes());
                    b[at + 8..at + 16].copy_from_slice(&(ns % 1_000_000_000).to_le_bytes());
                }
                let running = matches!(s.state, RUNNING | DRAINING);
                let delay = s.waiting() + if running { latency as i64 } else { 0 };
                for (at, v) in [(40, s.appl), (48, s.hw), (56, delay as u64), (64, s.avail()), (72, s.avail())] {
                    b[at..at + 8].copy_from_slice(&v.to_le_bytes());
                }
                p.mem.write(arg, &b)?;
            }
            0x8008_4121 => {
                // DELAY
                if s.state == XRUN {
                    return err(EPIPE);
                }
                let running = matches!(s.state, RUNNING | DRAINING);
                p.mem.write_u64(arg, (s.waiting() + if running { latency as i64 } else { 0 }) as u64)?;
            }
            0x8018_4132 => {
                // CHANNEL_INFO {channel; offset for mmap; first bit, bits from one sample to the next}
                let channel = p.mem.read_u32(arg)?;
                if channel >= 2 {
                    return err(EINVAL);
                }
                p.mem.write_u64(arg + 8, 0)?;
                p.mem.write_u32(arg + 16, channel * 16)?;
                p.mem.write_u32(arg + 20, FRAME as u32 * 8)?;
            }
            0x4122 => {
                // HWSYNC: positions are always up to date
                if s.state == XRUN {
                    return err(EPIPE);
                }
            }
            0xc088_4123 => {
                // SYNC_PTR {flags; status; control}
                let flags = p.mem.read_u32(arg)?;
                match s.state {
                    XRUN if flags & 1 != 0 => return err(EPIPE),
                    OPEN | SETUP if flags & 1 != 0 => return err(EBADFD),
                    _ => {}
                }
                if flags & 2 == 0 {
                    let appl = p.mem.read_u64(arg + 72)?;
                    if appl >= s.boundary {
                        return err(EINVAL);
                    }
                    s.appl = appl;
                }
                if flags & 4 == 0 {
                    s.avail_min = p.mem.read_u64(arg + 80)?.max(1);
                }
                let mut b = [0u8; 56];
                b[..4].copy_from_slice(&s.state.to_le_bytes());
                b[8..16].copy_from_slice(&s.hw.to_le_bytes());
                let at = if s.monotonic { s.moved } else { s.moved + self.epoch_base_s * 1_000_000_000 };
                b[16..24].copy_from_slice(&(at / 1_000_000_000).to_le_bytes());
                b[24..32].copy_from_slice(&(at % 1_000_000_000).to_le_bytes());
                p.mem.write(arg + 8, &b)?;
                p.mem.write_u64(arg + 72, s.appl)?;
                p.mem.write_u64(arg + 80, s.avail_min)?;
            }
            0x4140 => {
                // PREPARE
                if matches!(s.state, RUNNING | DRAINING) {
                    return err(EBUSY);
                }
                (s.hw, s.appl, s.partial) = (0, 0, 0);
                s.enter(PREPARED, now);
            }
            0x4141 => s.appl = s.hw, // RESET
            0x4142 => {
                // START
                if s.state != PREPARED {
                    return err(EBADFD);
                }
                if s.waiting() <= 0 {
                    return err(EPIPE);
                }
                s.enter(RUNNING, now);
            }
            0x4143 => {
                // DROP
                s.appl = s.hw;
                s.enter(SETUP, now);
                self.wake_on(Wait::Sound(s.id));
            }
            0x4144 => {
                // DRAIN: until everything has been played
                match s.state {
                    RUNNING | PREPARED if s.waiting() > 0 => s.enter(DRAINING, now),
                    DRAINING => {}
                    _ => {
                        s.enter(SETUP, now);
                        return Ok(Sys::Ret(0));
                    }
                }
                if nonblock {
                    return err(EAGAIN);
                }
                return Ok(self.block(tid, Wait::Sound(s.id), 16, a, None, true));
            }
            0x4004_4145 => {
                // PAUSE
                match (arg as u32 != 0, s.state) {
                    (true, RUNNING) => s.enter(PAUSED, now),
                    (false, PAUSED) => s.enter(RUNNING, now),
                    _ => return err(EBADFD),
                }
            }
            0x4148 => s.enter(XRUN, now),
            nr @ (0x4008_4146 | 0x4008_4149) => {
                // REWIND, FORWARD: by as much as possible, which is told
                let want = p.mem.read_u64(arg)?;
                let n = if nr & 0xff == 0x46 { want.min(s.waiting().max(0) as u64) } else { want.min(s.avail()) };
                s.appl = if nr & 0xff == 0x46 { s.add(s.appl, s.boundary - n) } else { s.add(s.appl, n) };
                p.mem.write_u64(arg, n)?;
                return Ok(Sys::Ret(n as i64));
            }
            0x4018_4150 => return self.sound_write(p, tid, s, a, nonblock),
            _ => return err(ENOTTY),
        }
        Ok(Sys::Ret(0))
    }

    /// WRITEI_FRAMES {result; the frames; their number}.
    fn sound_write(&mut self, p: &mut Process, tid: Pid, s: &mut Pcm, a: [u64; 6], nonblock: bool) -> Result<Sys, i64> {
        let arg = a[2];
        let (from, count) = (p.mem.read_u64(arg + 8)?, p.mem.read_u64(arg + 16)?);
        match s.state {
            PREPARED | RUNNING | PAUSED => {}
            XRUN if s.partial == 0 => return err(EPIPE),
            XRUN => {}
            _ => return err(EBADFD),
        }
        while s.partial < count && s.state != XRUN {
            let n = (count - s.partial).min(s.avail());
            if n > 0 {
                let mut bytes = p.mem.read_vec(from + s.partial * FRAME as u64, n as usize * FRAME)?;
                s.copy(s.appl, &mut bytes, true);
                s.appl = s.add(s.appl, n);
                s.partial += n;
                if s.state == PREPARED && s.waiting() >= s.start_at.min(i64::MAX as u64) as i64 {
                    s.enter(RUNNING, self.now_ns);
                }
                continue;
            }
            if nonblock || s.state != RUNNING {
                break;
            }
            return Ok(self.block(tid, Wait::Sound(s.id), 16, a, None, true));
        }
        let done = core::mem::take(&mut s.partial);
        if done == 0 && count > 0 {
            return err(EAGAIN);
        }
        p.mem.write_u64(arg, done)?;
        Ok(Sys::Ret(0))
    }

    /// The buffer of a stream, for `mmap` at offset 0. The other offsets (positions) are refused: `SYNC_PTR` has them.
    pub(super) fn sound_pages(&self, f: &FileRef, off: u64) -> Option<Result<(SharedBuf, u64), i64>> {
        let FKind::Pcm(s) = &f.borrow().kind else { return None };
        Some(if off == 0 && s.borrow().size > 0 { Ok((s.borrow().buf.clone(), 0)) } else { err(ENODEV) })
    }
}
