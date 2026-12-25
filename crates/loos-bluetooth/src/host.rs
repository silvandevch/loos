//! The host: commands to the adapter one after the other, its events, and a queue of requests for every connection.
use crate::{uuid, Adapter, Addr, Ask, Char, Device, Service, View};
use alloc::collections::{BTreeMap, VecDeque};
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;

const RESET: u16 = 0x0c03;
const EVENT_MASK: u16 = 0x0c01;
const INQUIRY_MODE: u16 = 0x0c45;
const LE_HOST: u16 = 0x0c6d;
const READ_ADDR: u16 = 0x1009;
const LE_EVENT_MASK: u16 = 0x2001;
const LE_BUFFERS: u16 = 0x2002;
const SCAN_SETUP: u16 = 0x200b;
const SCAN: u16 = 0x200c;
const LE_CONNECT: u16 = 0x200d;
const LE_CANCEL: u16 = 0x200e;
const LE_UPDATE: u16 = 0x2013;
const INQUIRY: u16 = 0x0401;
const INQUIRY_CANCEL: u16 = 0x0402;
const DISCONNECT: u16 = 0x0406;
const NAME: u16 = 0x0419;

const CID_ATT: u16 = 4;
const CID_SIGNAL: u16 = 5;
const CID_SECURITY: u16 = 6;
const PRIMARY: u16 = 0x2800;
const DECLARATION: u16 = 0x2803;
const LISTEN: &str = "00002902-0000-1000-8000-00805f9b34fb";
/// The longest value packets we take.
const MTU: usize = 247;

const COMMAND_MS: u64 = 4_000;
const CONNECT_MS: u64 = 15_000;
const VALUE_MS: u64 = 20_000;
/// Between two searches for Classic devices.
const PAUSE_MS: u64 = 2_000;
/// Devices nobody hears any more are forgotten after this.
const FORGET_MS: u64 = 120_000;

/// Something for the adapter.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Packet {
    /// A command: goes over the control pipe.
    Command(Vec<u8>),
    /// Data for a connection.
    Data(Vec<u8>),
}

/// What became of an [`Ask`].
pub type Done = (u32, Result<Vec<u8>, String>);

/// What a request on a connection is for.
enum Op {
    Mtu,
    Services,
    Chars(usize),
    Descs(usize, usize),
    Read(u32, u16, Vec<u8>),
    Write(u32),
    /// Turning announcements of a value on or off.
    Listen(u32, u16, bool),
}
struct Link {
    addr: Addr,
    mtu: usize,
    queue: VecDeque<(Op, Vec<u8>)>,
    /// The one on its way, and until when it has time.
    waiting: Option<(Op, u64)>,
    /// A packet that is not all there.
    partial: Vec<u8>,
}

/// The host side of one adapter.
#[derive(Default)]
pub struct Host {
    view: View,
    now: u64,
    out: VecDeque<Packet>,
    commands: VecDeque<(u16, Vec<u8>, Option<u32>)>,
    /// The command the adapter works on: which, whom to tell, until when.
    busy: Option<(u16, Option<u32>, u64)>,
    done: Vec<Done>,
    values: Vec<(Addr, u16, Vec<u8>)>,
    events: Vec<u8>,
    /// What came of a data packet so far.
    coming: Vec<u8>,
    links: BTreeMap<u16, Link>,
    /// Being connected to: address, whom to tell, until when.
    connecting: Option<(Addr, u32, u64)>,
    /// Data packets the adapter still has room for, and how long they may be.
    room: usize,
    piece: usize,
    data: VecDeque<Vec<u8>>,
    seen: BTreeMap<Addr, u64>,
    /// Classic devices whose name is asked for next.
    nameless: VecDeque<Addr>,
    inquiry: bool,
    /// When to look for Classic devices again.
    again: u64,
    /// The adapter does not answer.
    dead: bool,
}

fn le16(b: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_le_bytes([*b.get(at)?, *b.get(at + 1)?]))
}
/// An address from the wire, where it is the other way round (and back).
fn turned(b: &[u8]) -> Option<Addr> {
    let mut a: Addr = b.get(..6)?.try_into().ok()?;
    a.reverse();
    Some(a)
}
fn reason(status: u8) -> String {
    match status {
        0x02 => "the device is not connected".into(),
        0x05 | 0x06 => "the device wants to be paired first, which LoOS cannot do yet".into(),
        0x08 | 0x3e => "the device does not answer".into(),
        0x13 | 0x14 | 0x15 => "the device ended the connection".into(),
        0x16 => "the connection was ended".into(),
        0x0c => "the adapter cannot do that now".into(),
        s => format!("the adapter says error {s:#04x}"),
    }
}
fn att_error(code: u8) -> String {
    match code {
        0x01 => "there is no such value".into(),
        0x02 => "the value cannot be read".into(),
        0x03 => "the value cannot be written".into(),
        0x05 | 0x08 | 0x0c | 0x0f => "the device wants to be paired first, which LoOS cannot do yet".into(),
        0x0d => "the value has the wrong length".into(),
        c => format!("the device says error {c:#04x}"),
    }
}

impl Host {
    /// For an adapter that was just found.
    pub fn new() -> Self {
        let mut h = Host { piece: 27, room: 1, ..Host::default() };
        h.command(RESET, &[], None);
        h.command(READ_ADDR, &[], None);
        // Everything of old, and what Low Energy brought.
        h.command(EVENT_MASK, &[0xff, 0xff, 0xfb, 0xff, 0x07, 0xf8, 0xbf, 0x3d], None);
        h.command(LE_HOST, &[1, 0], None);
        h.command(LE_EVENT_MASK, &[0x0f, 0, 0, 0, 0, 0, 0, 0], None);
        h.command(LE_BUFFERS, &[], None);
        h.command(INQUIRY_MODE, &[2], None);
        h
    }

    /// The adapter and the devices.
    pub fn view(&self) -> &View {
        &self.view
    }
    /// What the adapter is to get.
    pub fn take_out(&mut self) -> Vec<Packet> {
        self.out.drain(..).collect()
    }
    /// What became of requests.
    pub fn take_done(&mut self) -> Vec<Done> {
        core::mem::take(&mut self.done)
    }
    /// Values devices sent on their own: address, handle, value.
    pub fn take_values(&mut self) -> Vec<(Addr, u16, Vec<u8>)> {
        core::mem::take(&mut self.values)
    }
    /// The adapter does not answer any more.
    pub fn is_dead(&self) -> bool {
        self.dead
    }

    fn device(&mut self, addr: Addr) -> &mut Device {
        let at = self.view.devices.iter().position(|d| d.addr == addr).unwrap_or_else(|| {
            self.view.devices.push(Device { addr, ..Device::default() });
            self.view.devices.len() - 1
        });
        &mut self.view.devices[at]
    }
    fn link_of(&mut self, addr: Addr) -> Option<(u16, &mut Link)> {
        self.links.iter_mut().find(|l| l.1.addr == addr).map(|(h, l)| (*h, l))
    }
    fn finish(&mut self, token: u32, r: Result<Vec<u8>, String>) {
        self.done.push((token, r));
    }

    // ---------------------------------------------------------------- requests

    /// Begins with `ask`; [`Self::take_done`] has the result later, under `token`.
    pub fn ask(&mut self, token: u32, ask: Ask) {
        let Some(on) = self.view.adapter.as_ref().map(|a| a.powered) else { return self.finish(token, Err("there is no Bluetooth adapter".into())) };
        if !on && !matches!(ask, Ask::Power(_)) {
            return self.finish(token, Err("Bluetooth is off".into()));
        }
        match ask {
            Ask::Power(want) => {
                if on && !want {
                    self.discover(false, None);
                    for h in self.links.keys().copied().collect::<Vec<_>>() {
                        self.command(DISCONNECT, &[h as u8, (h >> 8) as u8, 0x16], None);
                    }
                    self.view.devices.retain(|d| d.connected);
                }
                if let Some(a) = self.view.adapter.as_mut() {
                    a.powered = want;
                }
                self.finish(token, Ok(Vec::new()));
            }
            Ask::Discover(on) => self.discover(on, Some(token)),
            Ask::Connect(addr) => self.connect(addr, token),
            Ask::Disconnect(addr) => match self.link_of(addr).map(|l| l.0) {
                Some(h) => {
                    self.command(DISCONNECT, &[h as u8, (h >> 8) as u8, 0x13], None);
                    self.finish(token, Ok(Vec::new()));
                }
                None => self.finish(token, Err("the device is not connected".into())),
            },
            Ask::Remove(addr) => {
                if let Some(h) = self.link_of(addr).map(|l| l.0) {
                    self.command(DISCONNECT, &[h as u8, (h >> 8) as u8, 0x13], None);
                }
                self.view.devices.retain(|d| d.addr != addr);
                self.finish(token, Ok(Vec::new()));
            }
            Ask::Read(addr, at) => self.request(addr, token, |_| Ok((Op::Read(token, at, Vec::new()), pdu(0x0a, &[at], &[])))),
            Ask::Write(addr, at, data, true) => self.request(addr, token, |l| if data.len() > l.mtu - 3 { Err("the value is too long") } else { Ok((Op::Write(token), pdu(0x12, &[at], &data))) }),
            Ask::Write(addr, at, data, false) => match self.link_of(addr) {
                Some((h, l)) if data.len() <= l.mtu - 3 => {
                    self.send(h, CID_ATT, &pdu(0x52, &[at], &data));
                    self.finish(token, Ok(Vec::new()));
                }
                Some(_) => self.finish(token, Err("the value is too long".into())),
                None => self.finish(token, Err("the device is not connected".into())),
            },
            Ask::Notify(addr, at, on) => {
                let c = self.view.devices.iter().find(|d| d.addr == addr).into_iter().flat_map(|d| &d.services).flat_map(|v| &v.chars).find(|c| c.value == at);
                let how = c.map_or(0, |c| c.props >> 4 & 3);
                let switch = c.and_then(|c| c.descs.iter().find(|d| d.1 == LISTEN)).map(|d| d.0);
                let Some(switch) = switch.filter(|_| how != 0) else { return self.finish(token, Err("the device does not announce this value".into())) };
                let want = if !on { 0 } else if how & 1 != 0 { 1u8 } else { 2 };
                self.request(addr, token, |_| Ok((Op::Listen(token, at, on), pdu(0x12, &[switch], &[want, 0]))));
            }
        }
    }

    fn request(&mut self, addr: Addr, token: u32, make: impl FnOnce(&Link) -> Result<(Op, Vec<u8>), &'static str>) {
        let r = match self.link_of(addr) {
            Some((h, l)) => make(l).map(|q| {
                l.queue.push_back(q);
                h
            }),
            None => Err("the device is not connected"),
        };
        match r {
            Ok(h) => self.next_request(h),
            Err(why) => self.finish(token, Err(why.into())),
        }
    }

    fn discover(&mut self, on: bool, token: Option<u32>) {
        let Some(a) = self.view.adapter.as_mut() else { return };
        if a.discovering == on {
            if let Some(t) = token {
                self.finish(t, Ok(Vec::new()));
            }
            return;
        }
        a.discovering = on;
        if on {
            self.command(SCAN_SETUP, &[1, 0x60, 0, 0x30, 0, 0, 0], None);
            self.command(SCAN, &[1, 0], token);
            self.inquire();
        } else {
            self.command(SCAN, &[0, 0], token);
            if core::mem::take(&mut self.inquiry) {
                self.command(INQUIRY_CANCEL, &[], None);
            }
            self.nameless.clear();
        }
    }
    /// Looks for Classic devices for ten seconds.
    fn inquire(&mut self) {
        self.inquiry = true;
        self.command(INQUIRY, &[0x33, 0x8b, 0x9e, 8, 0], None);
    }

    fn connect(&mut self, addr: Addr, token: u32) {
        let Some(d) = self.view.devices.iter().find(|d| d.addr == addr) else { return self.finish(token, Err("the device was not found yet".into())) };
        if d.connected {
            return self.finish(token, Ok(Vec::new()));
        }
        if !d.le {
            return self.finish(token, Err("this is a Bluetooth Classic device, which LoOS can only find yet".into()));
        }
        if self.connecting.is_some() {
            return self.finish(token, Err("another connection is being made".into()));
        }
        let random = d.random;
        self.connecting = Some((addr, token, self.now + CONNECT_MS));
        // Many adapters cannot do both at once.
        if self.view.adapter.as_ref().is_some_and(|a| a.discovering) {
            self.command(SCAN, &[0, 0], None);
        }
        let mut p = vec![0x60, 0, 0x30, 0, 0, u8::from(random)];
        p.extend(addr.iter().rev());
        p.push(0);
        // Every 30 to 50 ms; lost after 5 s of silence.
        p.extend([0x18, 0, 0x28, 0, 0, 0, 0xf4, 1, 0, 0, 0, 0]);
        self.command(LE_CONNECT, &p, None);
    }
    /// An attempt is over, well or not: looking for devices goes on.
    fn connected(&mut self, r: Result<Vec<u8>, String>) {
        let Some((_, token, until)) = self.connecting.take() else { return };
        // The adapter only says that it was told to stop.
        self.finish(token, r.map_err(|why| if until == u64::MAX { "the device does not answer".into() } else { why }));
        if self.view.adapter.as_ref().is_some_and(|a| a.discovering) {
            self.command(SCAN, &[1, 0], None);
        }
    }

    // ---------------------------------------------------------------- commands and events

    fn command(&mut self, op: u16, args: &[u8], token: Option<u32>) {
        let mut b = vec![op as u8, (op >> 8) as u8, args.len() as u8];
        b.extend(args);
        self.commands.push_back((op, b, token));
        self.next_command();
    }
    /// The adapter takes one command at a time.
    fn next_command(&mut self) {
        if self.busy.is_none() {
            if let Some((op, b, token)) = self.commands.pop_front() {
                self.busy = Some((op, token, self.now + COMMAND_MS));
                self.out.push_back(Packet::Command(b));
            }
        }
    }

    /// Bytes from the adapter's event pipe, as they come.
    pub fn event(&mut self, bytes: &[u8]) {
        self.events.extend(bytes);
        while self.events.len() >= 2 && self.events.len() >= 2 + usize::from(self.events[1]) {
            let rest = self.events.split_off(2 + usize::from(self.events[1]));
            let e = core::mem::replace(&mut self.events, rest);
            // An event that is cut short says nothing.
            let _ = self.handle(e[0], &e[2..]);
        }
    }

    fn handle(&mut self, code: u8, p: &[u8]) -> Option<()> {
        match code {
            0x0e => self.answered(le16(p, 1)?, *p.get(3).unwrap_or(&0), p.get(4..).unwrap_or(&[])),
            0x0f => {
                let (status, op) = (*p.first()?, le16(p, 2)?);
                self.answered(op, status, &[]);
            }
            0x01 if self.inquiry => {
                self.inquiry = false;
                self.again = self.now + PAUSE_MS;
                self.next_name();
            }
            0x02 | 0x22 => {
                for i in 0..usize::from(*p.first()?) {
                    let r = p.get(1 + i * 14..)?;
                    // The two forms differ by what is reserved, and by the strength at the end.
                    let (class, rssi) = if code == 0x02 { (r.get(9..12)?, None) } else { (r.get(8..11)?, Some(*r.get(13)? as i8)) };
                    self.found_classic(turned(r)?, class, rssi, &[]);
                }
            }
            0x2f => self.found_classic(turned(p.get(1..)?)?, p.get(9..12)?, Some(*p.get(14)? as i8), p.get(15..)?),
            0x07 => {
                let addr = turned(p.get(1..)?)?;
                if p[0] == 0 {
                    let n = p.get(7..)?;
                    let n = &n[..n.iter().position(|b| *b == 0).unwrap_or(n.len())];
                    self.device(addr).name = Some(String::from_utf8_lossy(n).into_owned()).filter(|n| !n.is_empty());
                }
                self.next_name();
            }
            0x05 => {
                let (status, handle, why) = (*p.first()?, le16(p, 1)?, *p.get(3)?);
                if status == 0 {
                    self.lost(handle, &reason(why));
                }
            }
            0x13 => {
                for i in 0..usize::from(*p.first()?) {
                    self.room += usize::from(le16(p, 3 + i * 4)?);
                }
                self.next_data();
            }
            0x3e => match *p.first()? {
                1 => {
                    let (status, handle, addr) = (*p.get(1)?, le16(p, 2)? & 0xfff, turned(p.get(6..)?)?);
                    if status != 0 {
                        self.connected(Err(reason(status)));
                        return Some(());
                    }
                    let d = self.device(addr);
                    (d.connected, d.le) = (true, true);
                    self.links.insert(handle, Link { addr, mtu: 23, queue: VecDeque::new(), waiting: None, partial: Vec::new() });
                    self.connected(Ok(Vec::new()));
                    if let Some(l) = self.links.get_mut(&handle) {
                        l.queue.push_back((Op::Mtu, pdu(0x02, &[MTU as u16], &[])));
                        l.queue.push_back((Op::Services, pdu(0x10, &[1, 0xffff, PRIMARY], &[])));
                    }
                    self.next_request(handle);
                }
                2 => {
                    let mut r = p.get(2..)?;
                    for _ in 0..p[1] {
                        let n = usize::from(*r.get(8)?);
                        let (random, addr, data, rssi) = (r[1] & 1 != 0, turned(&r[2..])?, r.get(9..9 + n)?, *r.get(9 + n)? as i8);
                        r = &r[10 + n..];
                        self.seen.insert(addr, self.now);
                        let d = self.device(addr);
                        (d.le, d.random) = (true, random);
                        heard(d, rssi);
                        announced(d, data);
                    }
                }
                _ => {}
            },
            _ => {}
        }
        Some(())
    }

    fn answered(&mut self, op: u16, status: u8, r: &[u8]) {
        let Some((_, token, _)) = self.busy.take_if(|b| b.0 == op) else { return self.next_command() };
        match op {
            READ_ADDR if status == 0 => {
                if let Some(addr) = turned(r) {
                    self.view.adapter = Some(Adapter { addr, powered: true, discovering: false });
                }
            }
            LE_BUFFERS if status == 0 && r.len() >= 3 => {
                let (len, n) = (usize::from(u16::from_le_bytes([r[0], r[1]])), usize::from(r[2]));
                if len >= 27 && n > 0 {
                    (self.piece, self.room) = (len, n);
                }
            }
            LE_CONNECT if status != 0 => self.connected(Err(reason(status))),
            INQUIRY if status != 0 => (self.inquiry, self.again) = (false, self.now + PAUSE_MS),
            NAME if status != 0 => drop(self.next_name()),
            SCAN if status != 0 && token.is_some() => {
                if let Some(a) = self.view.adapter.as_mut() {
                    a.discovering = false;
                }
            }
            _ => {}
        }
        if let Some(t) = token {
            self.finish(t, if status == 0 { Ok(Vec::new()) } else { Err(reason(status)) });
        }
        self.next_command();
    }

    /// Asks the next Classic device for its name. False if there is none to ask.
    fn next_name(&mut self) {
        let Some(addr) = self.nameless.pop_front() else { return };
        let mut p: Vec<u8> = addr.iter().rev().copied().collect();
        p.extend([2, 0, 0, 0]);
        self.command(NAME, &p, None);
    }
    fn found_classic(&mut self, addr: Addr, class: &[u8], rssi: Option<i8>, eir: &[u8]) {
        self.seen.insert(addr, self.now);
        let d = self.device(addr);
        d.class = u32::from(class[0]) | u32::from(class[1]) << 8 | u32::from(class[2]) << 16;
        if let Some(r) = rssi {
            heard(d, r);
        }
        announced(d, eir);
        if d.name.is_none() && !self.nameless.contains(&addr) {
            self.nameless.push_back(addr);
        }
    }

    /// Time goes by: `now` in milliseconds.
    pub fn tick(&mut self, now: u64) {
        self.now = now;
        if self.busy.as_ref().is_some_and(|b| now > b.2) {
            let (op, token, _) = self.busy.take().unwrap_or_default();
            if op == RESET || self.view.adapter.is_none() {
                self.dead = true;
                return;
            }
            if let Some(t) = token {
                self.finish(t, Err("the adapter does not answer".into()));
            }
            self.next_command();
        }
        if now >= self.again && !self.inquiry && self.nameless.is_empty() && self.view.adapter.as_ref().is_some_and(|a| a.discovering) {
            self.inquire();
        }
        if let Some(c) = self.connecting.as_mut().filter(|c| now > c.2) {
            c.2 = u64::MAX; // the adapter says that it gave up, and that ends it
            self.command(LE_CANCEL, &[], None);
        }
        let late: Vec<u16> = self.links.iter().filter(|(_, l)| l.waiting.as_ref().is_some_and(|w| now > w.1)).map(|l| *l.0).collect();
        for h in late {
            // After that nothing more may be asked on it.
            self.command(DISCONNECT, &[h as u8, (h >> 8) as u8, 0x13], None);
            self.lost(h, "the device does not answer");
        }
        if self.view.devices.iter().any(|d| !d.connected && self.seen.get(&d.addr).is_none_or(|t| now > t + FORGET_MS)) {
            let seen = &self.seen;
            self.view.devices.retain(|d| d.connected || seen.get(&d.addr).is_some_and(|t| now <= t + FORGET_MS));
            self.seen.retain(|_, t| now <= *t + FORGET_MS);
        }
    }

    // ---------------------------------------------------------------- connections

    /// Connection `handle` is over.
    fn lost(&mut self, handle: u16, why: &str) {
        let Some(l) = self.links.remove(&handle) else { return };
        for op in l.waiting.map(|w| w.0).into_iter().chain(l.queue.into_iter().map(|q| q.0)) {
            if let Op::Read(t, ..) | Op::Write(t) | Op::Listen(t, ..) = op {
                self.finish(t, Err(why.into()));
            }
        }
        self.seen.insert(l.addr, self.now);
        if let Some(d) = self.view.devices.iter_mut().find(|d| d.addr == l.addr) {
            (d.connected, d.resolved) = (false, false);
            d.services.clear();
        }
    }

    /// `data` for a channel of connection `handle`, in pieces the adapter takes.
    fn send(&mut self, handle: u16, channel: u16, data: &[u8]) {
        let mut b = (data.len() as u16).to_le_bytes().to_vec();
        b.extend(channel.to_le_bytes());
        b.extend(data);
        for (i, c) in b.chunks(self.piece).enumerate() {
            let h = handle | if i == 0 { 0 } else { 1 << 12 };
            let mut p = h.to_le_bytes().to_vec();
            p.extend((c.len() as u16).to_le_bytes());
            p.extend(c);
            self.data.push_back(p);
        }
        self.next_data();
    }
    fn next_data(&mut self) {
        while self.room > 0 {
            let Some(d) = self.data.pop_front() else { return };
            self.room -= 1;
            self.out.push_back(Packet::Data(d));
        }
    }

    /// Bytes from the adapter's data pipe, in pieces of any size.
    pub fn data(&mut self, bytes: &[u8]) {
        self.coming.extend(bytes);
        while let Some(len) = le16(&self.coming, 2).map(|n| 4 + usize::from(n)).filter(|n| self.coming.len() >= *n) {
            let rest = self.coming.split_off(len);
            let p = core::mem::replace(&mut self.coming, rest);
            self.data_packet(&p);
        }
    }

    fn data_packet(&mut self, p: &[u8]) {
        let (Some(h), Some(len)) = (le16(p, 0), le16(p, 2)) else { return };
        let (handle, first) = (h & 0xfff, h >> 12 & 3 != 1);
        let (Some(l), Some(d)) = (self.links.get_mut(&handle), p.get(4..4 + usize::from(len))) else { return };
        if first {
            l.partial.clear();
        }
        l.partial.extend(d);
        let Some(whole) = le16(&l.partial, 0).map(|n| usize::from(n) + 4).filter(|n| l.partial.len() >= *n) else { return };
        let b = core::mem::take(&mut l.partial);
        let (channel, b) = (u16::from_le_bytes([b[2], b[3]]), &b[4..whole]);
        match (channel, b.first()) {
            (CID_ATT, Some(_)) => drop(self.att(handle, b)),
            // "Other times for the connection, please": as it likes.
            (CID_SIGNAL, Some(0x12)) if b.len() >= 12 => {
                self.send(handle, CID_SIGNAL, &[0x13, b[1], 2, 0, 0, 0]);
                let mut p = handle.to_le_bytes().to_vec();
                p.extend(&b[4..12]);
                p.extend([0; 4]);
                self.command(LE_UPDATE, &p, None);
            }
            // It wants to pair.
            (CID_SECURITY, Some(1 | 0x0b)) => self.send(handle, CID_SECURITY, &[5, 5]),
            _ => {}
        }
    }

    /// The next request goes out when the last was answered.
    fn next_request(&mut self, handle: u16) {
        let until = self.now + VALUE_MS;
        let Some(l) = self.links.get_mut(&handle).filter(|l| l.waiting.is_none()) else { return };
        if let Some((op, p)) = l.queue.pop_front() {
            l.waiting = Some((op, until));
            self.send(handle, CID_ATT, &p);
        }
    }

    fn att(&mut self, handle: u16, p: &[u8]) -> Option<()> {
        let op = p[0];
        let l = self.links.get_mut(&handle)?;
        let addr = l.addr;
        match op {
            0x1b | 0x1d => {
                self.values.push((addr, le16(p, 1)?, p.get(3..)?.to_vec()));
                if op == 0x1d {
                    self.send(handle, CID_ATT, &[0x1e]);
                }
                return Some(());
            }
            // The device asks us, who have nothing to offer.
            0x02 => {
                l.mtu = l.mtu.max(MTU.min(le16(p, 1)?.into()));
                self.send(handle, CID_ATT, &pdu(0x03, &[MTU as u16], &[]));
                return Some(());
            }
            0x52 | 0xd2 | 0x1e => return Some(()),
            _ if op & 1 == 0 => {
                self.send(handle, CID_ATT, &[1, op, p.get(1).copied().unwrap_or(0), p.get(2).copied().unwrap_or(0), if op == 0x04 || op == 0x06 || op == 0x08 || op == 0x10 { 0x0a } else { 0x06 }]);
                return Some(());
            }
            _ => {}
        }
        let (what, _) = l.waiting.take()?;
        let error = (op == 0x01).then(|| p.get(4).copied().unwrap_or(0));
        self.next_step(handle, addr, what, p, error);
        self.next_request(handle);
        Some(())
    }

    /// An answer: what it was for, and what comes after it.
    fn next_step(&mut self, handle: u16, addr: Addr, what: Op, p: &[u8], error: Option<u8>) {
        match what {
            Op::Mtu => {
                if let (None, Some(m), Some(l)) = (error, le16(p, 1), self.links.get_mut(&handle)) {
                    l.mtu = usize::from(m).clamp(23, MTU);
                }
            }
            Op::Services => {
                let mut last = 0;
                if error.is_none() {
                    let size = usize::from(p.get(1).copied().unwrap_or(0));
                    for c in p.get(2..).unwrap_or(&[]).chunks_exact(size.max(6)) {
                        let (from, to) = (u16::from_le_bytes([c[0], c[1]]), u16::from_le_bytes([c[2], c[3]]));
                        // (Handles that do not go up would have no end.)
                        if let Some(uuid) = uuid(&c[4..]).filter(|_| from > last && to >= from) {
                            let d = self.device(addr);
                            if !d.uuids.contains(&uuid) {
                                d.uuids.push(uuid.clone());
                            }
                            d.services.push(Service { handles: (from, to), uuid, chars: Vec::new() });
                            last = to;
                        }
                    }
                }
                if last != 0 && last != 0xffff {
                    self.first(handle, Op::Services, pdu(0x10, &[last + 1, 0xffff, PRIMARY], &[]));
                } else {
                    self.look_into(handle, addr, 0, None);
                }
            }
            Op::Chars(s) => {
                let mut last = 0;
                if error.is_none() {
                    let size = usize::from(p.get(1).copied().unwrap_or(0));
                    let Some(service) = self.device(addr).services.get_mut(s) else { return };
                    for c in p.get(2..).unwrap_or(&[]).chunks_exact(size.max(7)) {
                        let (at, value) = (u16::from_le_bytes([c[0], c[1]]), u16::from_le_bytes([c[3], c[4]]));
                        if let Some(uuid) = uuid(&c[5..]).filter(|_| at > last && value > at) {
                            service.chars.push(Char { handle: at, value, props: c[2], uuid, ..Char::default() });
                            last = value;
                        }
                    }
                }
                self.look_into(handle, addr, s, Some(last));
            }
            Op::Descs(s, c) => {
                let mut last = 0;
                if error.is_none() {
                    let size = if p.get(1) == Some(&1) { 4 } else { 18 };
                    let Some(ch) = self.device(addr).services.get_mut(s).and_then(|v| v.chars.get_mut(c)) else { return };
                    for d in p.get(2..).unwrap_or(&[]).chunks_exact(size) {
                        let at = u16::from_le_bytes([d[0], d[1]]);
                        if let Some(uuid) = uuid(&d[2..]).filter(|_| at > last) {
                            ch.descs.push((at, uuid));
                            last = at;
                        }
                    }
                }
                self.look_closer(handle, addr, s, if last == 0 { c + 1 } else { c }, last);
            }
            Op::Read(token, at, mut got) => {
                if let Some(e) = error {
                    // (No more of a long value, for devices that have no way to say so.)
                    let r = if got.is_empty() { Err(att_error(e)) } else { Ok(got) };
                    return self.finish(token, r);
                }
                got.extend(&p[1..]);
                let mtu = self.links.get(&handle).map_or(0, |l| l.mtu);
                if p.len() == mtu && got.len() < 512 {
                    let from = got.len() as u16;
                    self.first(handle, Op::Read(token, at, got), pdu(0x0c, &[at, from], &[]));
                } else {
                    self.finish(token, Ok(got));
                }
            }
            Op::Write(token) => self.finish(token, error.map_or(Ok(Vec::new()), |e| Err(att_error(e)))),
            Op::Listen(token, at, on) => {
                if error.is_none() {
                    if let Some(c) = self.device(addr).services.iter_mut().flat_map(|v| &mut v.chars).find(|c| c.value == at) {
                        c.notifying = on;
                    }
                }
                self.finish(token, error.map_or(Ok(Vec::new()), |e| Err(att_error(e))));
            }
        }
    }
    fn first(&mut self, handle: u16, op: Op, p: Vec<u8>) {
        if let Some(l) = self.links.get_mut(&handle) {
            l.queue.push_front((op, p));
        }
    }

    /// Finds the values of service `s` that come after handle `done` (0: there are no more; `None`: it begins), then what
    /// there is about them.
    fn look_into(&mut self, handle: u16, addr: Addr, s: usize, done: Option<u16>) {
        let Some((from, to)) = self.device(addr).services.get(s).map(|v| v.handles) else {
            self.device(addr).resolved = true;
            return;
        };
        let next = match done {
            None => from,
            Some(0) => return self.look_closer(handle, addr, s, 0, 0),
            Some(at) if at >= to => return self.look_closer(handle, addr, s, 0, 0),
            Some(at) => at + 1,
        };
        self.first(handle, Op::Chars(s), pdu(0x08, &[next, to, DECLARATION], &[]));
    }
    /// Finds what there is about value `c` after handle `done` (0: from its beginning), and about those that follow.
    fn look_closer(&mut self, handle: u16, addr: Addr, s: usize, c: usize, done: u16) {
        let Some(v) = self.device(addr).services.get(s) else { return };
        // It lies between a value and the next declaration.
        let next = (c..v.chars.len()).find_map(|i| {
            let from = v.chars[i].value.max(if i == c { done } else { 0 }).checked_add(1)?;
            let to = v.chars.get(i + 1).map_or(v.handles.1, |n| n.handle - 1);
            (from <= to).then_some((i, from, to))
        });
        match next {
            Some((i, from, to)) => self.first(handle, Op::Descs(s, i), pdu(0x04, &[from, to], &[])),
            None => self.look_into(handle, addr, s + 1, None),
        }
    }
}

/// A request: its kind, numbers, and bytes.
fn pdu(op: u8, numbers: &[u16], rest: &[u8]) -> Vec<u8> {
    let mut p = vec![op];
    numbers.iter().for_each(|n| p.extend(n.to_le_bytes()));
    p.extend(rest);
    p
}

/// The strength changes with every word: only what makes a difference counts.
fn heard(d: &mut Device, rssi: i8) {
    let r = i16::from(rssi);
    if rssi != 127 && d.rssi.is_none_or(|old| (old - r).abs() >= 8) {
        d.rssi = Some(r);
    }
}

/// What a device says about itself, piece by piece.
fn announced(d: &mut Device, mut b: &[u8]) {
    while let Some((&n, rest)) = b.split_first() {
        let n = usize::from(n);
        let Some((&kind, v)) = rest.get(..n).and_then(<[u8]>::split_first) else { return };
        b = &rest[n..];
        let mut add = |size: usize| for u in v.chunks_exact(size).filter_map(uuid) {
            if !d.uuids.contains(&u) {
                d.uuids.push(u);
            }
        };
        match kind {
            2 | 3 => add(2),
            4 | 5 => add(4),
            6 | 7 => add(16),
            // The whole name is better than the short one.
            8 | 9 if kind == 9 || d.name.is_none() => {
                let name = String::from_utf8_lossy(v).trim_end_matches('\0').to_string();
                if !name.is_empty() {
                    d.name = Some(name);
                }
            }
            0x0a if v.len() == 1 => d.tx_power = Some(v[0] as i8),
            0x19 if v.len() == 2 => d.appearance = u16::from_le_bytes([v[0], v[1]]),
            0x16 | 0x20 | 0x21 => {
                let size = match kind { 0x16 => 2, 0x20 => 4, _ => 16 };
                if let Some(u) = v.get(..size).and_then(uuid) {
                    set(&mut d.service_data, u, &v[size..]);
                }
            }
            0xff if v.len() >= 2 => set(&mut d.manufacturer, u16::from_le_bytes([v[0], v[1]]), &v[2..]),
            _ => {}
        }
    }
}
fn set<K: PartialEq>(list: &mut Vec<(K, Vec<u8>)>, key: K, v: &[u8]) {
    match list.iter_mut().find(|x| x.0 == key) {
        Some(x) if x.1 != v => x.1 = v.to_vec(),
        Some(_) => {}
        None => list.push((key, v.to_vec())),
    }
}

#[cfg(test)]
mod tests;
