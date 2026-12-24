//! virtio-gpu 1.x over the PCI transport: the control queue. It carries messages to the host's GPU and says which of them
//! are done; what the messages mean is up to who sends them (`loos-lin`'s DRM device, for the drivers of Mesa).
//!
//! Messages are sent without waiting for the answer, many at a time. One with a *fence* is answered only when the host's
//! GPU has finished the work; [`VirtioGpu::finished`] reports it. [`VirtioGpu::ask`] waits, for the few questions that have
//! an answer worth reading.
//!
//! The transport registers are reached through one [`Mmio`] window (the BAR holding the virtio capabilities); [`Layout`]
//! carries the capability offsets the PCI layer parsed.

use crate::hw::{DmaArena, Mmio};
use crate::DriverError;
use alloc::collections::VecDeque;
use alloc::vec;
use alloc::vec::Vec;

// Common configuration offsets (virtio 1.x §4.1.4.3).
const DEV_FEAT_SEL: usize = 0x00;
const DEV_FEAT: usize = 0x04;
const DRV_FEAT_SEL: usize = 0x08;
const DRV_FEAT: usize = 0x0c;
const STATUS: usize = 0x14;
const Q_SELECT: usize = 0x16;
const Q_SIZE: usize = 0x18;
const Q_ENABLE: usize = 0x1c;
const Q_NOTIFY_OFF: usize = 0x1e;
const Q_DESC: usize = 0x20;
const Q_DRIVER: usize = 0x28;
const Q_DEVICE: usize = 0x30;

const S_ACK: u8 = 1;
const S_DRIVER: u8 = 2;
const S_DRIVER_OK: u8 = 4;
const S_FEATURES_OK: u8 = 8;
const S_FAILED: u8 = 0x80;
const F_VERSION_1_HI: u32 = 1;
/// The device accepts 3D contexts.
const F_VIRGL: u32 = 1 << 0;
/// Resources that are plain memory of the host or the guest.
const F_RESOURCE_BLOB: u32 = 1 << 3;
/// Contexts say which command set they speak (1 and 2: OpenGL, 4: Vulkan).
const F_CONTEXT_INIT: u32 = 1 << 4;
/// Number of command sets, in the device's own configuration.
const CFG_CAPSETS: usize = 12;

/// Where the transport structures live inside the BAR window.
#[derive(Debug, Clone, Copy)]
pub struct Layout {
    /// Common configuration offset.
    pub common: usize,
    /// Notification region offset.
    pub notify: usize,
    /// `notify_off_multiplier` from the notify capability.
    pub notify_mult: u32,
    /// Device configuration offset (0: none).
    pub device: usize,
}

const QSZ: usize = 256;
const F_NEXT: u16 = 1;
const F_WRITE: u16 = 2;
/// A message is up to three descriptors: itself, more data, the answer.
const PARTS: usize = 3;
const SLOTS: usize = QSZ / PARTS;
const HEAD_MAX: usize = 128;
const REPLY_MAX: usize = 64;
/// Room for the answer of [`VirtioGpu::ask`].
const ANSWER_MAX: usize = 16 << 10;

const DESC_OFF: usize = 0;
const AVAIL_OFF: usize = QSZ * 16;
const USED_OFF: usize = AVAIL_OFF + 4096;
const HEAD_OFF: usize = USED_OFF + 4096;
const REPLY_OFF: usize = HEAD_OFF + SLOTS * HEAD_MAX;
const ANSWER_OFF: usize = REPLY_OFF + SLOTS * REPLY_MAX;
const DATA_OFF: usize = (ANSWER_OFF + ANSWER_MAX).next_multiple_of(4096);
/// Command streams and page lists on their way to the host.
const DATA_LEN: usize = 4 << 20;
/// Memory the driver needs.
pub const ARENA_BYTES: usize = DATA_OFF + DATA_LEN;

/// Bytes of the header every message starts with.
pub const HEADER: usize = 24;
const FLAG_FENCE: u32 = 1;
const GET_CAPSET_INFO: u32 = 0x0108;
const GET_CAPSET: u32 = 0x0109;
/// Answers from here on are errors.
const RESP_ERR: u32 = 0x1200;

/// Looks at the queue before the host counts as dead (some seconds).
const PATIENCE: u32 = 100_000_000;

/// A command set the host speaks: its number, version, and what it says about itself.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Capset {
    /// 1: virgl, 2: virgl2, 4: venus.
    pub id: u32,
    /// The highest version.
    pub version: u32,
    /// Its capabilities, for the driver in the program.
    pub data: Vec<u8>,
}

#[derive(Default, Clone)]
struct Slot {
    busy: bool,
    fence: Option<u64>,
    /// The start of its data in the ring.
    data: Option<usize>,
}

/// Data in the ring, in the order it was sent.
struct Chunk {
    start: usize,
    end: usize,
    free: bool,
}

/// The control queue.
pub struct VirtioGpu<M: Mmio, D: DmaArena> {
    regs: M,
    dma: D,
    status: usize,
    notify: usize,
    avail: u16,
    used: u16,
    slots: Vec<Slot>,
    chunks: VecDeque<Chunk>,
    done: Vec<u64>,
    /// Messages the host refused, and the last of them (its kind, the answer).
    pub errors: u32,
    pub last_error: (u32, u32),
    /// Blob resources and contexts with a command set work.
    pub blob: bool,
    pub contexts: bool,
    /// What the host speaks; empty without 3D.
    pub capsets: Vec<Capset>,
}

impl<M: Mmio, D: DmaArena> VirtioGpu<M, D> {
    /// Resets the device, sets up the control queue and asks what the host can do.
    pub fn new(mut regs: M, mut dma: D, lay: Layout) -> Result<Self, DriverError> {
        if dma.len() < ARENA_BYTES || dma.phys(0) % 4096 != 0 {
            return Err(DriverError::Invalid);
        }
        let c = lay.common;
        regs.write8(c + STATUS, 0);
        regs.write8(c + STATUS, S_ACK);
        regs.write8(c + STATUS, S_ACK | S_DRIVER);
        regs.write32(c + DEV_FEAT_SEL, 0);
        let lo = regs.read32(c + DEV_FEAT);
        regs.write32(c + DEV_FEAT_SEL, 1);
        let hi = regs.read32(c + DEV_FEAT);
        let want = lo & (F_VIRGL | F_RESOURCE_BLOB | F_CONTEXT_INIT);
        regs.write32(c + DRV_FEAT_SEL, 0);
        regs.write32(c + DRV_FEAT, want);
        regs.write32(c + DRV_FEAT_SEL, 1);
        regs.write32(c + DRV_FEAT, F_VERSION_1_HI);
        regs.write8(c + STATUS, S_ACK | S_DRIVER | S_FEATURES_OK);
        regs.write16(c + Q_SELECT, 0);
        if hi & F_VERSION_1_HI == 0 || regs.read8(c + STATUS) & S_FEATURES_OK == 0 || (regs.read16(c + Q_SIZE) as usize) < QSZ {
            regs.write8(c + STATUS, S_FAILED);
            return Err(DriverError::Protocol);
        }
        regs.write16(c + Q_SIZE, QSZ as u16);
        dma.write(0, &vec![0u8; HEAD_OFF]);
        for (off, at) in [(Q_DESC, DESC_OFF), (Q_DRIVER, AVAIL_OFF), (Q_DEVICE, USED_OFF)] {
            let v = dma.phys(at);
            regs.write32(c + off, v as u32);
            regs.write32(c + off + 4, (v >> 32) as u32);
        }
        let notify = lay.notify + regs.read16(c + Q_NOTIFY_OFF) as usize * lay.notify_mult as usize;
        regs.write16(c + Q_ENABLE, 1);
        regs.write8(c + STATUS, S_ACK | S_DRIVER | S_FEATURES_OK | S_DRIVER_OK);
        let sets = if want & F_VIRGL != 0 && lay.device != 0 { regs.read32(lay.device + CFG_CAPSETS).min(16) } else { 0 };
        let mut g = Self {
            regs, dma, status: c + STATUS, notify, avail: 0, used: 0, slots: vec![Slot::default(); SLOTS], chunks: VecDeque::new(), done: Vec::new(), errors: 0, last_error: (0, 0),
            blob: want & F_RESOURCE_BLOB != 0, contexts: want & F_CONTEXT_INIT != 0, capsets: Vec::new(),
        };
        for i in 0..sets {
            let mut r = [0u8; 16];
            g.ask(&message(GET_CAPSET_INFO, &[i, 0]), &mut r)?;
            let v = |k: usize| u32::from_le_bytes([r[k * 4], r[k * 4 + 1], r[k * 4 + 2], r[k * 4 + 3]]);
            let (id, version, size) = (v(0), v(1), v(2) as usize);
            if id == 0 || size > ANSWER_MAX - HEADER {
                continue;
            }
            let mut data = vec![0u8; size];
            g.ask(&message(GET_CAPSET, &[id, version]), &mut data)?;
            g.capsets.push(Capset { id, version, data });
        }
        Ok(g)
    }

    /// Sends `head` (a message, header included) and what belongs to it. With a `fence` number, [`Self::finished`] will say
    /// when the host is done with it.
    pub fn send(&mut self, head: &[u8], data: &[u8], fence: Option<u64>) -> Result<(), DriverError> {
        self.post(head, data, fence, None).map(|_| ())
    }

    /// Sends `head` and waits for its answer: returns what kind it is; its body goes to `out`.
    pub fn ask(&mut self, head: &[u8], out: &mut [u8]) -> Result<u32, DriverError> {
        let slot = self.post(head, &[], None, Some(ANSWER_MAX))?;
        self.until(|g| !g.slots[slot].busy)?;
        let mut kind = [0u8; 4];
        self.dma.read(ANSWER_OFF, &mut kind);
        let n = out.len().min(ANSWER_MAX - HEADER);
        self.dma.read(ANSWER_OFF + HEADER, &mut out[..n]);
        let kind = u32::from_le_bytes(kind);
        if kind >= RESP_ERR { Err(DriverError::Protocol) } else { Ok(kind) }
    }

    /// Stops the device: it forgets everything, and the screen shows what it did before.
    pub fn reset(&mut self) {
        self.regs.write8(self.status, 0);
    }

    /// Fences the host is done with since the last call.
    pub fn finished(&mut self) -> Vec<u64> {
        self.collect();
        core::mem::take(&mut self.done)
    }

    fn post(&mut self, head: &[u8], data: &[u8], fence: Option<u64>, answer: Option<usize>) -> Result<usize, DriverError> {
        if !(HEADER..=HEAD_MAX).contains(&head.len()) || data.len() > DATA_LEN / 2 {
            return Err(DriverError::Invalid);
        }
        self.collect();
        self.until(|g| g.slots.iter().any(|s| !s.busy))?;
        let slot = self.slots.iter().position(|s| !s.busy).ok_or(DriverError::Timeout)?;
        let at = if data.is_empty() {
            None
        } else {
            self.until(|g| g.room(data.len()).is_some())?;
            let start = self.room(data.len()).ok_or(DriverError::Timeout)?;
            self.chunks.push_back(Chunk { start, end: start + data.len(), free: false });
            self.dma.write(DATA_OFF + start, data);
            Some(start)
        };
        let mut head = head.to_vec();
        if let Some(f) = fence {
            let flags = u32::from_le_bytes([head[4], head[5], head[6], head[7]]) | FLAG_FENCE;
            head[4..8].copy_from_slice(&flags.to_le_bytes());
            head[8..16].copy_from_slice(&f.to_le_bytes());
        }
        self.dma.write(HEAD_OFF + slot * HEAD_MAX, &head);
        let (reply, room) = answer.map_or((REPLY_OFF + slot * REPLY_MAX, REPLY_MAX), |n| (ANSWER_OFF, n));
        self.dma.write(reply, &[0; 4]);
        let first = slot * PARTS;
        let mut i = first;
        self.describe(i, HEAD_OFF + slot * HEAD_MAX, head.len(), F_NEXT);
        if let Some(start) = at {
            i += 1;
            self.describe(i, DATA_OFF + start, data.len(), F_NEXT);
        }
        self.describe(i + 1, reply, room, F_WRITE);
        self.slots[slot] = Slot { busy: true, fence, data: at };
        self.dma.write(AVAIL_OFF + 4 + self.avail as usize % QSZ * 2, &(first as u16).to_le_bytes());
        self.dma.barrier();
        self.avail = self.avail.wrapping_add(1);
        self.dma.write(AVAIL_OFF + 2, &self.avail.to_le_bytes());
        self.dma.barrier();
        self.regs.write16(self.notify, 0);
        Ok(slot)
    }

    fn describe(&mut self, i: usize, at: usize, len: usize, flags: u16) {
        let mut d = [0u8; 16];
        d[..8].copy_from_slice(&self.dma.phys(at).to_le_bytes());
        d[8..12].copy_from_slice(&(len as u32).to_le_bytes());
        d[12..14].copy_from_slice(&flags.to_le_bytes());
        d[14..16].copy_from_slice(&(i as u16 + 1).to_le_bytes());
        self.dma.write(DESC_OFF + i * 16, &d);
    }

    /// Where `len` bytes fit into the ring now.
    fn room(&self, len: usize) -> Option<usize> {
        let (Some(first), Some(last)) = (self.chunks.front(), self.chunks.back()) else { return Some(0) };
        if last.end > first.start {
            // One stretch: behind it, or before it.
            if DATA_LEN - last.end >= len { Some(last.end) } else { (first.start > len).then_some(0) }
        } else {
            (first.start - last.end > len).then_some(last.end)
        }
    }

    /// Takes back what the host has answered.
    fn collect(&mut self) {
        loop {
            let mut idx = [0u8; 2];
            self.dma.read(USED_OFF + 2, &mut idx);
            if u16::from_le_bytes(idx) == self.used {
                return;
            }
            self.dma.barrier();
            let mut e = [0u8; 4];
            self.dma.read(USED_OFF + 4 + self.used as usize % QSZ * 8, &mut e);
            self.used = self.used.wrapping_add(1);
            let slot = u32::from_le_bytes(e) as usize / PARTS;
            let Some(s) = self.slots.get_mut(slot).map(core::mem::take) else { continue };
            if let Some(c) = s.data.and_then(|d| self.chunks.iter_mut().find(|c| c.start == d && !c.free)) {
                c.free = true;
            }
            while self.chunks.front().is_some_and(|c| c.free) {
                self.chunks.pop_front();
            }
            self.done.extend(s.fence);
            let (mut kind, mut asked) = ([0u8; 4], [0u8; 4]);
            self.dma.read(REPLY_OFF + slot * REPLY_MAX, &mut kind);
            if u32::from_le_bytes(kind) >= RESP_ERR {
                self.dma.read(HEAD_OFF + slot * HEAD_MAX, &mut asked);
                self.errors += 1;
                self.last_error = (u32::from_le_bytes(asked), u32::from_le_bytes(kind));
            }
        }
    }

    /// Waits until `ready`, for the host to answer.
    fn until(&mut self, ready: impl Fn(&Self) -> bool) -> Result<(), DriverError> {
        for _ in 0..PATIENCE {
            if ready(self) {
                return Ok(());
            }
            core::hint::spin_loop();
            self.collect();
        }
        Err(DriverError::Timeout)
    }
}

/// A message of this kind without a context.
pub fn message(kind: u32, body: &[u32]) -> Vec<u8> {
    let mut m = vec![0u8; HEADER];
    m[..4].copy_from_slice(&kind.to_le_bytes());
    m.extend(body.iter().flat_map(|v| v.to_le_bytes()));
    m
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hw::tests::{Arena, SharedArena};
    use alloc::rc::Rc;
    use core::cell::RefCell;

    const LAY: Layout = Layout { common: 0, notify: 0x1000, notify_mult: 4, device: 0x2000 };

    /// A device that answers at once, but holds back answers with a fence while told to.
    struct Dev {
        arena: Rc<RefCell<Arena>>,
        hold: Rc<RefCell<bool>>,
        held: Rc<RefCell<Vec<(u16, u64)>>>,
        status: u8,
        feat_sel: u32,
        drv_feat: [u32; 2],
        qaddr: [u64; 3],
        seen: u16,
        used: u16,
        offer_v1: bool,
        log: Rc<RefCell<Vec<(u32, Vec<u8>)>>>,
    }
    impl Dev {
        fn rd(&self, a: u64, n: usize) -> Vec<u8> {
            let ar = self.arena.borrow();
            ar.mem[(a - ar.base) as usize..][..n].to_vec()
        }
        fn wr(&self, a: u64, d: &[u8]) {
            let mut ar = self.arena.borrow_mut();
            let o = (a - ar.base) as usize;
            ar.mem[o..o + d.len()].copy_from_slice(d);
        }
        fn answer(&mut self, head: u16) {
            let used = self.qaddr[2];
            self.wr(used + 4 + u64::from(self.used) % QSZ as u64 * 8, &u32::from(head).to_le_bytes());
            self.used = self.used.wrapping_add(1);
            self.wr(used + 2, &self.used.to_le_bytes());
        }
        fn process(&mut self) {
            let [desc, avail, _] = self.qaddr;
            if !*self.hold.borrow() {
                let held: Vec<_> = self.held.borrow_mut().drain(..).collect();
                held.into_iter().for_each(|(h, _)| self.answer(h));
            }
            while self.seen != u16::from_le_bytes(self.rd(avail + 2, 2).try_into().unwrap()) {
                let head = u16::from_le_bytes(self.rd(avail + 4 + u64::from(self.seen) % QSZ as u64 * 2, 2).try_into().unwrap());
                self.seen = self.seen.wrapping_add(1);
                let (mut i, mut sent, mut reply) = (head, Vec::new(), 0);
                loop {
                    let d = self.rd(desc + u64::from(i) * 16, 16);
                    let (a, n) = (u64::from_le_bytes(d[..8].try_into().unwrap()), u32::from_le_bytes(d[8..12].try_into().unwrap()));
                    let flags = u16::from_le_bytes(d[12..14].try_into().unwrap());
                    if flags & F_WRITE != 0 { reply = a } else { sent.push(self.rd(a, n as usize)) }
                    if flags & F_NEXT == 0 {
                        break;
                    }
                    i = u16::from_le_bytes(d[14..].try_into().unwrap());
                }
                let word = |k: usize| u32::from_le_bytes(sent[0][k * 4..k * 4 + 4].try_into().unwrap());
                self.log.borrow_mut().push((word(0), sent.get(1).cloned().unwrap_or_default()));
                let mut r = message(if word(0) == 0xbad { RESP_ERR } else { 0x1100 }, &[]);
                match word(0) {
                    GET_CAPSET_INFO => r = message(0x1102, &[4, 1, 8, 0]),
                    GET_CAPSET => r = message(0x1103, &[0x1111, 0x2222]),
                    _ => {}
                }
                self.wr(reply, &r);
                if word(1) & FLAG_FENCE != 0 && *self.hold.borrow() { self.held.borrow_mut().push((head, 0)) } else { self.answer(head) }
            }
        }
    }
    impl Mmio for Dev {
        fn read32(&mut self, off: usize) -> u32 {
            match off {
                DEV_FEAT if self.feat_sel == 0 => F_VIRGL | F_RESOURCE_BLOB | F_CONTEXT_INIT | 1 << 1,
                DEV_FEAT => u32::from(self.offer_v1),
                o if o == LAY.device + CFG_CAPSETS => 1,
                _ => 0,
            }
        }
        fn write32(&mut self, off: usize, v: u32) {
            match off {
                DEV_FEAT_SEL | DRV_FEAT_SEL => self.feat_sel = v,
                DRV_FEAT => self.drv_feat[self.feat_sel as usize & 1] = v,
                o if (Q_DESC..Q_DESC + 24).contains(&o) => {
                    let (q, shift) = (&mut self.qaddr[(o - Q_DESC) / 8], (o - Q_DESC) % 8 * 8);
                    *q = *q & !(0xffff_ffff << shift) | u64::from(v) << shift;
                }
                _ => {}
            }
        }
        fn read16(&mut self, off: usize) -> u16 {
            if off == Q_SIZE { QSZ as u16 } else { 0 }
        }
        fn write16(&mut self, off: usize, _: u16) {
            if off == LAY.notify {
                self.process();
            }
        }
        fn read8(&mut self, off: usize) -> u8 {
            if off == STATUS { self.status } else { 0 }
        }
        fn write8(&mut self, off: usize, v: u8) {
            if off == STATUS {
                self.status = v;
            }
        }
    }

    type Gpu = VirtioGpu<Dev, SharedArena>;
    fn setup(offer_v1: bool) -> (Result<Gpu, DriverError>, Rc<RefCell<bool>>, Rc<RefCell<Vec<(u32, Vec<u8>)>>>) {
        let arena = Rc::new(RefCell::new(Arena::new(0x20_0000, ARENA_BYTES)));
        let (hold, log) = (Rc::new(RefCell::new(false)), Rc::default());
        let dev = Dev { arena: arena.clone(), hold: hold.clone(), held: Rc::default(), status: 0, feat_sel: 0, drv_feat: [0; 2], qaddr: [0; 3], seen: 0, used: 0, offer_v1, log: Rc::clone(&log) };
        (VirtioGpu::new(dev, SharedArena(arena), LAY), hold, log)
    }

    #[test]
    fn negotiates_and_learns_what_the_host_speaks() {
        let (g, _, _) = setup(true);
        let g = g.unwrap();
        assert_eq!(g.regs.drv_feat, [F_VIRGL | F_RESOURCE_BLOB | F_CONTEXT_INIT, 1]);
        assert_eq!(g.regs.status, S_ACK | S_DRIVER | S_FEATURES_OK | S_DRIVER_OK);
        assert!(g.blob && g.contexts);
        assert_eq!(g.capsets, [Capset { id: 4, version: 1, data: vec![0x11, 0x11, 0, 0, 0x22, 0x22, 0, 0] }]);
        assert_eq!(setup(false).0.err(), Some(DriverError::Protocol));
    }

    #[test]
    fn fences_finish_when_the_host_is_done() {
        let (g, hold, _) = setup(true);
        let mut g = g.unwrap();
        *hold.borrow_mut() = true;
        g.send(&message(0x207, &[4, 0]), &[1, 2, 3, 4], Some(7)).unwrap();
        g.send(&message(0x207, &[4, 0]), &[5, 6, 7, 8], Some(8)).unwrap();
        assert!(g.finished().is_empty());
        *hold.borrow_mut() = false;
        g.send(&message(0x102, &[1, 0]), &[], None).unwrap(); // no fence: nothing to report
        assert_eq!(g.finished(), [7, 8]);
        assert!(g.finished().is_empty());
        g.send(&message(0xbad, &[]), &[], None).unwrap();
        g.finished();
        assert_eq!((g.errors, g.last_error), (1, (0xbad, RESP_ERR)));
    }

    #[test]
    fn data_arrives_whole_however_much_there_is() {
        let (g, hold, log) = setup(true);
        let mut g = g.unwrap();
        log.borrow_mut().clear();
        let mut sizes = Vec::new();
        for i in 0..400u32 {
            *hold.borrow_mut() = i % 7 < 3; // some stay in the ring for a while
            let n = (i as usize * 7919) % 300_000 + 1;
            let data: Vec<u8> = (0..n).map(|k| (k as u32 ^ i) as u8).collect();
            g.send(&message(0x207, &[i]), &data, Some(u64::from(i))).unwrap();
            sizes.push(data);
        }
        assert!(log.borrow().iter().map(|l| &l.1).eq(sizes.iter()));
        assert!(g.send(&message(0x207, &[]), &vec![0; DATA_LEN], None).is_err());
    }
}
