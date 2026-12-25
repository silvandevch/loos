//! What programs learn about the network's interfaces, by both of Linux's ways: netlink sockets (`ip`, glibc, bubblewrap)
//! and `ioctl` (`ifconfig`, Java, Wine). They look; only in a network of their own may they change something, which is to
//! bring its loopback up.
use super::*;

/// `sockaddr_nl` without a port or groups: the kernel.
pub(super) const KERNEL_ADDR: [u8; 12] = [16, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
const ROUTE: u64 = 0;
const KOBJECT_UEVENT: u64 = 15;
const UP: u32 = 1;
const NODEV: i64 = 19;

pub(super) struct Nic {
    index: u32,
    pub(super) name: &'static str,
    pub(super) mac: [u8; 6],
    /// `IFF_*`
    flags: u32,
    mtu: u32,
    pub(super) addr: Option<([u8; 4], u8)>,
}

/// A message: header, the fixed part, attributes.
struct Reply(Vec<u8>);
impl Reply {
    fn new(kind: u16, flags: u16, seq: u32, port: u32, fixed: &[u8]) -> Self {
        let mut b = vec![0; 4];
        b.extend(kind.to_le_bytes());
        b.extend(flags.to_le_bytes());
        b.extend(seq.to_le_bytes());
        b.extend(port.to_le_bytes());
        b.extend(fixed);
        Reply(b)
    }
    fn attr(mut self, kind: u16, v: &[u8]) -> Self {
        self.0.extend((4 + v.len() as u16).to_le_bytes());
        self.0.extend(kind.to_le_bytes());
        self.0.extend(v);
        self.0.resize(self.0.len().next_multiple_of(4), 0);
        self
    }
    fn end(mut self) -> Vec<u8> {
        let n = self.0.len() as u32;
        self.0[..4].copy_from_slice(&n.to_le_bytes());
        self.0
    }
}

impl<F: LinFs> LinSystem<F> {
    /// The interfaces of network `ns`.
    pub(super) fn nics(&mut self, ns: u32) -> Vec<Nic> {
        let up = ns == 0 || self.lo_up.contains(&ns);
        let mut v = vec![Nic { index: 1, name: "lo", mac: [0; 6], flags: 8 | if up { 0x1_0041 } else { 0 }, mtu: 65536, addr: up.then_some(([127, 0, 0, 1], 8)) }];
        if let Some(net) = self.stack_mut().filter(|_| ns == 0) {
            const NAMES: [&str; 4] = ["eth0", "eth1", "eth2", "eth3"];
            for (i, name) in net.ifaces().iter().filter(|i| !i.loopback).zip(NAMES) {
                let addr = i.addrs.iter().find_map(|(a, p)| match a { IpAddr::V4(a) => Some((a.octets(), *p)), IpAddr::V6(_) => None });
                v.push(Nic { index: v.len() as u32 + 1, name, mac: i.mac, flags: 0x1_1043, mtu: 1500, addr });
            }
        }
        v
    }
    pub(super) fn gateway(&mut self, ns: u32) -> Option<[u8; 4]> {
        let r = self.stack_mut().filter(|_| ns == 0)?.routes().lookup(IpAddr::V4(Ipv4Addr::new(8, 8, 8, 8)))?;
        match r.gw { Some(IpAddr::V4(g)) => Some(g.octets()), _ => None }
    }

    /// `socket(AF_NETLINK, type, family)`: the end the program gets. The other end is [`Self::netlink_feed`].
    pub(super) fn netlink_socket(&mut self, p: &Process, family: u64) -> Result<usize, i64> {
        if !matches!(family, ROUTE | KOBJECT_UEVENT) {
            return err(93); // EPROTONOSUPPORT
        }
        let owner = (p.pid, p.uid, p.gid);
        let i = self.socks.len();
        // The first socket of a process has its number for a port.
        let port = if self.socks.iter().any(|s| s.netlink.is_some_and(|n| n.0 == p.pid) && !s.closed) { 0x8000_0000 | i as u32 } else { p.pid };
        self.socks.push(Sock { packet: true, owner, net_ns: p.net_ns, peer: Some(i + 1), netlink: Some((port, 0)), ..Sock::default() });
        self.socks.push(Sock { packet: true, peer: Some(i), net_ns: p.net_ns, netlink_end: true, ..Sock::default() });
        Ok(i)
    }

    /// `bind`: a port, and groups to hear of changes in (there are none to hear of).
    pub(super) fn netlink_bind(&mut self, i: usize, mem: &mut UserMem, addr: u64, len: u64) -> Result<Sys, i64> {
        if len < 12 {
            return err(EINVAL);
        }
        let (port, groups) = (mem.read_u32(addr + 4)?, mem.read_u32(addr + 8)?);
        let own = self.socks[i].netlink.map_or(0, |n| n.0);
        self.socks[i].netlink = Some((if port == 0 { own } else { port }, groups));
        Ok(Sys::Ret(0))
    }

    /// Requests a program sent to the kernel; the answers go into its socket.
    pub(super) fn netlink_feed(&mut self, end: usize, mut data: &[u8], root: bool) {
        let Some(to) = self.socks[end].peer else { return };
        let (ns, port) = (self.socks[to].net_ns, self.socks[to].netlink.map_or(0, |n| n.0));
        while data.len() >= 16 {
            let word = |at: usize| u32::from_le_bytes(data[at..at + 4].try_into().unwrap());
            let (len, kind, flags, seq) = (word(0) as usize, word(4) as u16, (word(4) >> 16) as u16, word(8));
            if len < 16 || len > data.len() {
                break;
            }
            let body = &data[16..len];
            let dump = flags & 0x300 == 0x300;
            let answer = self.netlink_request(ns, port, kind, dump, seq, body, root);
            let ack = |code: i64| Reply::new(2, 0, seq, port, &[&(code as i32).to_le_bytes(), &data[..16]].concat()).end();
            match answer {
                Err(e) => self.sock_push(to, &ack(-e), Vec::new()),
                Ok(list) => {
                    if dump {
                        let all: Vec<u8> = list.into_iter().flatten().collect();
                        if !all.is_empty() {
                            self.sock_push(to, &all, Vec::new());
                        }
                        self.sock_push(to, &Reply::new(3, 2, seq, port, &[0; 4]).end(), Vec::new());
                    } else {
                        list.iter().for_each(|m| self.sock_push(to, m, Vec::new()));
                        if flags & 4 != 0 {
                            self.sock_push(to, &ack(0), Vec::new());
                        }
                    }
                }
            }
            data = &data[len.next_multiple_of(4).min(data.len())..];
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn netlink_request(&mut self, ns: u32, port: u32, kind: u16, dump: bool, seq: u32, body: &[u8], root: bool) -> Result<Vec<Vec<u8>>, i64> {
        const NEWLINK: u16 = 16;
        const NEWADDR: u16 = 20;
        const NEWROUTE: u16 = 24;
        let multi = if dump { 2 } else { 0 };
        let family = body.first().copied().unwrap_or(0);
        let word = |at: usize| body.get(at..at + 4).map(|b| u32::from_le_bytes(b.try_into().unwrap()));
        let nics = self.nics(ns);
        // Attribute `n` behind a fixed part of `from` bytes.
        let attr = |from: usize, n: u16| {
            let mut at = from;
            while let Some(h) = body.get(at..at + 4) {
                let len = usize::from(u16::from_le_bytes([h[0], h[1]]));
                if len < 4 {
                    break;
                }
                if u16::from_le_bytes([h[2], h[3]]) & 0x3fff == n {
                    return body.get(at + 4..at + len);
                }
                at += len.next_multiple_of(4);
            }
            None
        };
        Ok(match kind {
            18 => {
                let (index, name) = (word(4).unwrap_or(0), attr(16, 3).map(|n| n.split(|c| *c == 0).next().unwrap_or(n)));
                let link = |n: &Nic| {
                    let kind: u16 = if n.index == 1 { 772 } else { 1 };
                    let fixed = [&[0, 0][..], &kind.to_le_bytes(), &n.index.to_le_bytes(), &n.flags.to_le_bytes(), &[0; 4]].concat();
                    let state = if n.index == 1 { 0u8 } else { 6 };
                    Reply::new(NEWLINK, multi, seq, port, &fixed).attr(3, &[n.name.as_bytes(), &[0]].concat()).attr(13, &1000u32.to_le_bytes()).attr(16, &[state]).attr(17, &[0]).attr(4, &n.mtu.to_le_bytes())
                        .attr(6, b"noqueue\0").attr(1, &n.mac).attr(2, &if n.index == 1 { [0; 6] } else { [0xff; 6] }).attr(7, &[0; 96]).attr(23, &[0; 200]).end()
                };
                if dump {
                    nics.iter().map(link).collect()
                } else {
                    let n = nics.iter().find(|n| if index != 0 { n.index == index } else { name == Some(n.name.as_bytes()) }).ok_or(NODEV)?;
                    vec![link(n)]
                }
            }
            22 => nics.iter().filter(|_| matches!(family, 0 | 2)).filter_map(|n| {
                let (a, prefix) = n.addr?;
                let fixed = [&[2, prefix, 0x80, if n.index == 1 { 254 } else { 0 }][..], &n.index.to_le_bytes()].concat();
                let r = Reply::new(NEWADDR, multi, seq, port, &fixed).attr(1, &a).attr(2, &a);
                let r = if n.index == 1 { r } else { r.attr(4, &(u32::from_be_bytes(a) | !mask(prefix)).to_be_bytes()) };
                Some(r.attr(3, &[n.name.as_bytes(), &[0]].concat()).attr(8, &0x80u32.to_le_bytes()).end())
            }).collect(),
            26 => {
                let gw = self.gateway(ns);
                let route = |dst: &[u8], prefix: u8, table: u8, nic: u32, gw: Option<[u8; 4]>, src: Option<[u8; 4]>| {
                    let scope = if gw.is_some() { 0 } else { 253 };
                    let mut r = Reply::new(NEWROUTE, multi, seq, port, &[2, prefix, 0, 0, table, 3, scope, 1, 0, 0, 0, 0]).attr(15, &u32::from(table).to_le_bytes());
                    if !dst.is_empty() {
                        r = r.attr(1, dst);
                    }
                    if let Some(g) = gw {
                        r = r.attr(5, &g);
                    }
                    if let Some(s) = src {
                        r = r.attr(7, &s);
                    }
                    r.attr(4, &nic.to_le_bytes()).end()
                };
                let eth = nics.iter().find(|n| n.index > 1);
                if dump {
                    let mut v = Vec::new();
                    if let Some((n, (a, prefix))) = eth.and_then(|n| Some((n, n.addr?))).filter(|_| matches!(family, 0 | 2)) {
                        v.extend(gw.map(|g| route(&[], 0, 254, n.index, Some(g), None)));
                        v.push(route(&(u32::from_be_bytes(a) & mask(prefix)).to_be_bytes(), prefix, 254, n.index, None, Some(a)));
                    }
                    v
                } else {
                    let dst: [u8; 4] = attr(12, 1).and_then(|d| d.try_into().ok()).ok_or(101i64)?;
                    if dst[0] == 127 {
                        vec![route(&dst, 32, 255, 1, None, Some([127, 0, 0, 1]))]
                    } else {
                        let (n, (a, prefix)) = eth.and_then(|n| Some((n, n.addr?))).ok_or(101i64)?; // ENETUNREACH
                        let near = (u32::from_be_bytes(a) ^ u32::from_be_bytes(dst)) & mask(prefix) == 0;
                        vec![route(&dst, 32, 254, n.index, gw.filter(|_| !near), Some(a))]
                    }
                }
            }
            // neighbours, rules, queueing: nothing to tell
            30 | 34 | 38 | 42 if dump => Vec::new(),
            // A network of one's own: its loopback may be brought up and given its address.
            NEWLINK | NEWADDR if ns != 0 && root => {
                if word(4) != Some(1) {
                    return err(NODEV);
                }
                if kind == NEWLINK && word(8).unwrap_or(0) & UP != 0 {
                    self.lo_up.insert(ns);
                }
                Vec::new()
            }
            16..=0x7f => return err(EPERM),
            _ => return err(EOPNOTSUPP),
        })
    }

    /// `ioctl`s about interfaces, on any socket; `None` for others.
    pub(super) fn nic_ioctl(&mut self, p: &mut Process, req: u64, arg: u64) -> Option<Result<Sys, i64>> {
        if !matches!(req, 0x8910 | 0x8912..=0x8915 | 0x8919 | 0x891b | 0x8921 | 0x8927 | 0x8933 | 0x8942) {
            return None;
        }
        Some(self.nic_request(p, req, arg).map(|()| Sys::Ret(0)))
    }

    fn nic_request(&mut self, p: &mut Process, req: u64, arg: u64) -> Result<(), i64> {
        let ns = p.net_ns;
        let nics = self.nics(ns);
        let addr = |a: [u8; 4]| [&[2, 0, 0, 0][..], &a, &[0; 8]].concat();
        if req == 0x8912 {
            // SIOCGIFCONF: all that have an address, 40 bytes each
            let (room, buf) = (p.mem.read_u32(arg)? as usize, p.mem.read_u64(arg + 8)?);
            let mut out = Vec::new();
            for n in &nics {
                if let Some((a, _)) = n.addr {
                    let mut e = [0u8; 40];
                    e[..n.name.len()].copy_from_slice(n.name.as_bytes());
                    e[16..32].copy_from_slice(&addr(a));
                    out.extend(e);
                }
            }
            if buf != 0 {
                out.truncate(room / 40 * 40);
                p.mem.write(buf, &out)?;
            }
            return p.mem.write_u32(arg, out.len() as u32);
        }
        if req == 0x8910 {
            let index = p.mem.read_u32(arg + 16)?;
            let n = nics.iter().find(|n| n.index == index).ok_or(NODEV)?;
            return p.mem.write(arg, &[n.name.as_bytes(), &[0]].concat());
        }
        let name = p.mem.read_vec(arg, 16)?;
        let n = nics.iter().find(|n| name.split(|c| *c == 0).next() == Some(n.name.as_bytes())).ok_or(NODEV)?;
        let ip = || n.addr.ok_or(99i64); // EADDRNOTAVAIL
        let v: Vec<u8> = match req {
            0x8913 => (n.flags as u16).to_le_bytes().to_vec(),
            0x8914 => {
                if ns == 0 || !p.may(confine::CAP_NET_ADMIN) {
                    return err(EPERM);
                }
                if p.mem.read_u32(arg + 16)? & UP != 0 {
                    self.lo_up.insert(ns);
                } else {
                    self.lo_up.remove(&ns);
                }
                return Ok(());
            }
            0x8915 => addr(ip()?.0),
            0x8919 => addr((u32::from_be_bytes(ip()?.0) | !mask(ip()?.1)).to_be_bytes()),
            0x891b => addr(mask(ip()?.1).to_be_bytes()),
            0x8921 => n.mtu.to_le_bytes().to_vec(),
            0x8927 => [&(if n.index == 1 { 772u16 } else { 1 }).to_le_bytes()[..], &n.mac, &[0; 8]].concat(),
            0x8933 => n.index.to_le_bytes().to_vec(),
            _ => 1000u32.to_le_bytes().to_vec(),
        };
        p.mem.write(arg + 16, &v)
    }
}

fn mask(prefix: u8) -> u32 {
    u32::MAX.checked_shl(32 - u32::from(prefix.min(32))).unwrap_or(0)
}
