use super::*;
use crate::uuid16;

const SENSOR: Addr = [0xc4, 0x11, 0x22, 0x33, 0x44, 0x55];

/// An adapter with a heart rate sensor near it, which has: service 1..=5 (180d) with 2a37 (notify, handles 2/3, switch 4) and
/// a description at 5; service 6..=8 (180f) with 2a19 (read, 7/8).
struct Fake {
    host: Host,
    long: Vec<u8>,
    listening: bool,
    written: Vec<(u16, Vec<u8>)>,
    silent: bool,
    commands: Vec<u16>,
}
impl Fake {
    fn new() -> Self {
        let mut f = Fake { host: Host::new(), long: vec![90], listening: false, written: Vec::new(), silent: false, commands: Vec::new() };
        f.run();
        f
    }
    fn event(&mut self, code: u8, p: &[u8]) {
        let mut e = vec![code, p.len() as u8];
        e.extend(p);
        // As a pipe gives it: in pieces.
        e.chunks(16).for_each(|c| self.host.event(c));
    }
    fn answer(&mut self, att: &[u8]) {
        let mut b = (att.len() as u16).to_le_bytes().to_vec();
        b.extend([4, 0]);
        b.extend(att);
        for (i, c) in b.chunks(27).enumerate() {
            let mut p = vec![0x40, if i == 0 { 0x20 } else { 0x10 }, c.len() as u8, 0];
            p.extend(c);
            p.chunks(16).for_each(|c| self.host.data(c)); // in pieces, as from a small endpoint
        }
    }
    /// Lets both sides talk until they have nothing more to say.
    fn run(&mut self) {
        loop {
            let out = self.host.take_out();
            if out.is_empty() || self.silent {
                return;
            }
            for p in out {
                match p {
                    Packet::Command(c) => self.command(u16::from_le_bytes([c[0], c[1]]), &c[3..]),
                    Packet::Data(d) => {
                        self.event(0x13, &[1, 0x40, 0, 1, 0]);
                        let att = &d[8..];
                        self.request(att);
                    }
                }
            }
        }
    }
    fn command(&mut self, op: u16, p: &[u8]) {
        self.commands.push(op);
        let done = |r: &[u8]| [&[1, op as u8, (op >> 8) as u8, 0], r].concat();
        match op {
            READ_ADDR => self.event(0x0e, &done(&[6, 5, 4, 3, 2, 1])),
            LE_BUFFERS => self.event(0x0e, &done(&[27, 0, 4])),
            INQUIRY | LE_CONNECT | DISCONNECT | NAME => {
                self.event(0x0f, &[0, 1, op as u8, (op >> 8) as u8]);
                if op == LE_CONNECT {
                    assert_eq!((p[5], &p[6..12]), (1, &[0x55, 0x44, 0x33, 0x22, 0x11, 0xc4][..]));
                    self.event(0x3e, &[1, 0, 0x40, 0, 0, 1, 0x55, 0x44, 0x33, 0x22, 0x11, 0xc4, 0x18, 0, 0, 0, 0xf4, 1, 0]);
                } else if op == DISCONNECT {
                    self.event(5, &[0, 0x40, 0, p[2]]);
                } else if op == NAME {
                    self.event(7, &[&[0][..], &p[..6], b"Old Phone\0\0"].concat());
                }
            }
            _ => self.event(0x0e, &done(&[])),
        }
    }
    fn request(&mut self, a: &[u8]) {
        let (from, none) = (le16(a, 1).unwrap_or(0), |op: u8| vec![1, op, 0, 0, 0x0a]);
        let r = match a[0] {
            2 => vec![3, 100, 0],
            0x10 if from == 1 => vec![0x11, 6, 1, 0, 5, 0, 0x0d, 0x18, 6, 0, 0xff, 0xff, 0x0f, 0x18],
            0x08 if from == 1 => vec![0x09, 7, 2, 0, 0x10, 3, 0, 0x37, 0x2a],
            0x08 if from == 6 => vec![0x09, 7, 7, 0, 0x02, 8, 0, 0x19, 0x2a],
            0x04 if from == 4 => vec![0x05, 1, 4, 0, 0x02, 0x29],
            0x04 if from == 5 => vec![0x05, 1, 5, 0, 0x01, 0x29],
            0x0a if from == 8 => [&[0x0b], &self.long[..self.long.len().min(99)]].concat(),
            0x0c => [&[0x0d], self.long.get(usize::from(le16(a, 3).unwrap())..).unwrap_or(&[]).chunks(99).next().unwrap_or(&[])].concat(),
            0x0a => vec![1, 0x0a, 0, 0, 0x05],
            0x12 | 0x52 => {
                self.written.push((from, a[3..].to_vec()));
                self.listening |= (from, &a[3..]) == (4, &[1, 0]);
                if a[0] == 0x52 { return }
                vec![0x13]
            }
            0x1e => return,
            op => none(op),
        };
        self.answer(&r);
    }
    /// The sensor says who it is.
    fn announce(&mut self) {
        let data = [2, 1, 6, 3, 3, 0x0d, 0x18, 7, 9, b'P', b'u', b'l', b's', b'e', b'!', 5, 0xff, 0x4c, 0, 1, 2, 3, 0x19, 0x41, 3];
        let mut p = vec![2, 1, 0, 1, 0x55, 0x44, 0x33, 0x22, 0x11, 0xc4, data.len() as u8];
        p.extend(data);
        p.push(-60i8 as u8);
        self.event(0x3e, &p);
    }
    fn ask(&mut self, a: Ask) -> Result<Vec<u8>, String> {
        self.host.ask(7, a);
        self.run();
        let d = self.host.take_done();
        assert_eq!((d.len(), d[0].0), (1, 7));
        d.into_iter().next().unwrap().1
    }
    fn connected() -> Self {
        let mut f = Self::new();
        f.ask(Ask::Discover(true)).unwrap();
        f.announce();
        f.ask(Ask::Connect(SENSOR)).unwrap();
        f
    }
}

#[test]
fn finds_devices_and_what_they_say() {
    let mut f = Fake::new();
    assert_eq!(f.host.view().adapter, Some(Adapter { addr: [1, 2, 3, 4, 5, 6], powered: true, discovering: false }));
    assert_eq!(f.ask(Ask::Connect(SENSOR)), Err("the device was not found yet".into()));
    f.ask(Ask::Discover(true)).unwrap();
    assert!(f.host.view().adapter.as_ref().unwrap().discovering);
    f.announce();
    let d = f.host.view().devices[0].clone();
    assert_eq!((d.addr, d.random, d.le, d.name.as_deref(), d.rssi, d.appearance), (SENSOR, true, true, Some("Pulse!"), Some(-60), 0x341));
    assert_eq!((d.uuids, d.manufacturer), (vec![uuid16(0x180d)], vec![(0x4c, vec![1, 2])]));
    // An old phone, which is asked for its name when the search is over; then the search goes on.
    f.event(0x22, &[1, 9, 8, 7, 6, 5, 4, 1, 0, 0x0c, 0x02, 0x5a, 0, 0, -70i8 as u8]);
    f.event(1, &[0]);
    f.run();
    let d = &f.host.view().devices[1];
    assert_eq!((d.addr, d.le, d.name.as_deref(), d.class, d.rssi), ([4, 5, 6, 7, 8, 9], false, Some("Old Phone"), 0x5a020c, Some(-70)));
    let looked = |f: &Fake| f.commands.iter().filter(|c| **c == INQUIRY).count();
    f.host.tick(PAUSE_MS - 1);
    f.run();
    assert_eq!(looked(&f), 1, "not at once: the adapter may give up quickly");
    f.host.tick(PAUSE_MS);
    f.run();
    assert_eq!(looked(&f), 2);
    assert!(f.ask(Ask::Connect([4, 5, 6, 7, 8, 9])).unwrap_err().contains("Classic"));
    f.ask(Ask::Discover(false)).unwrap();
    // Whoever is not heard any more is forgotten.
    f.host.tick(FORGET_MS + 1);
    assert!(f.host.view().devices.is_empty());
}

#[test]
fn connects_reads_writes_and_listens() {
    let mut f = Fake::connected();
    let d = f.host.view().devices[0].clone();
    assert!(d.connected && d.resolved);
    let is: Vec<_> = d.services.iter().map(|s| (s.handles, s.uuid.clone(), s.chars.iter().map(|c| (c.handle, c.value, c.props, c.descs.iter().map(|d| d.0).collect::<Vec<_>>())).collect::<Vec<_>>())).collect();
    assert_eq!(is, [((1, 5), uuid16(0x180d), vec![(2, 3, 0x10, vec![4, 5])]), ((6, 0xffff), uuid16(0x180f), vec![(7, 8, 2, vec![])])]);
    assert_eq!(f.ask(Ask::Read(SENSOR, 8)), Ok(vec![90]));
    // One that comes in three pieces.
    f.long = (0..250).map(|i| i as u8).collect();
    assert_eq!(f.ask(Ask::Read(SENSOR, 8)), Ok(f.long.clone()));
    assert!(f.ask(Ask::Read(SENSOR, 3)).unwrap_err().contains("paired"));
    f.ask(Ask::Write(SENSOR, 8, vec![1, 2], true)).unwrap();
    f.ask(Ask::Write(SENSOR, 8, vec![3], false)).unwrap();
    assert!(f.ask(Ask::Write(SENSOR, 8, vec![0; 98], true)).is_err());
    assert_eq!(f.written, [(8, vec![1, 2]), (8, vec![3])]);
    f.ask(Ask::Notify(SENSOR, 3, true)).unwrap();
    assert!(f.listening && f.host.view().devices[0].services[0].chars[0].notifying);
    f.answer(&[0x1b, 3, 0, 0, 72]);
    f.answer(&[0x1b, 3, 0, 0, 72]);
    assert_eq!(f.host.take_values(), [(SENSOR, 3, vec![0, 72]), (SENSOR, 3, vec![0, 72])], "the same twice is two values");
    assert!(f.ask(Ask::Notify(SENSOR, 8, true)).is_err());
    f.ask(Ask::Disconnect(SENSOR)).unwrap();
    let d = &f.host.view().devices[0];
    assert!(!d.connected && !d.resolved && d.services.is_empty());
    assert!(f.ask(Ask::Read(SENSOR, 8)).is_err());
}

#[test]
fn nobody_waits_forever() {
    let mut f = Fake::connected();
    f.silent = true;
    f.host.ask(1, Ask::Read(SENSOR, 8));
    f.host.ask(2, Ask::Read(SENSOR, 8));
    f.host.tick(VALUE_MS + 1);
    let d = f.host.take_done();
    assert_eq!(d.iter().map(|d| (d.0, d.1.is_err())).collect::<Vec<_>>(), [(1, true), (2, true)]);
    assert!(!f.host.view().devices[0].connected);
    // An adapter that says nothing from the start.
    let mut h = Host::new();
    h.tick(1);
    h.tick(COMMAND_MS + 2);
    assert!(h.is_dead());
    h.ask(3, Ask::Discover(true));
    assert!(h.take_done()[0].1.is_err());
    // A connection that does not come about.
    let mut f = Fake::new();
    f.ask(Ask::Discover(true)).unwrap();
    f.announce();
    f.silent = true;
    f.host.ask(4, Ask::Connect(SENSOR));
    f.host.take_out();
    f.event(0x0e, &[1, 0x0c, 0x20, 0]);
    f.event(0x0f, &[0, 1, 0x0d, 0x20]);
    f.host.tick(CONNECT_MS + 1);
    f.event(0x3e, &[1, 2, 0, 0, 0, 1, 0x55, 0x44, 0x33, 0x22, 0x11, 0xc4, 0, 0, 0, 0, 0, 0, 0]);
    assert_eq!(f.host.take_done(), [(4, Err("the device does not answer".into()))]);
}

#[test]
fn switched_off_it_does_nothing() {
    let mut f = Fake::connected();
    f.ask(Ask::Power(false)).unwrap();
    let v = f.host.view();
    assert!(!v.adapter.as_ref().unwrap().powered && !v.adapter.as_ref().unwrap().discovering && !v.devices[0].connected);
    assert_eq!(f.ask(Ask::Discover(true)), Err("Bluetooth is off".into()));
    f.ask(Ask::Power(true)).unwrap();
    f.ask(Ask::Discover(true)).unwrap();
}

#[test]
fn nonsense_from_the_air_does_no_harm() {
    let mut x = 88172645463325252u64;
    let mut r = move || { x ^= x << 13; x ^= x >> 7; x ^= x << 17; x };
    let mut f = Fake::connected();
    for _ in 0..200_000 {
        let n = (r() % 40) as usize;
        let mut b: Vec<u8> = (0..n).map(|_| r() as u8).collect();
        match r() % 3 {
            0 => {
                let code = [0x01, 0x02, 0x05, 0x07, 0x0e, 0x0f, 0x13, 0x22, 0x2f, 0x3e][(r() % 10) as usize];
                if code == 0x3e && !b.is_empty() {
                    b[0] = 1 + (r() % 2) as u8;
                }
                let mut e = vec![code, b.len() as u8];
                e.extend(b);
                f.host.event(&e);
            }
            1 => f.answer(&if b.is_empty() { vec![0] } else { b }),
            _ => f.host.data(&b),
        }
        f.host.take_out();
        f.host.take_done();
        f.host.take_values();
        if f.host.view().devices.len() > 200 {
            f = Fake::connected();
        }
    }
}
