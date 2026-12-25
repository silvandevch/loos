//! The network: TCP/IP (`loos-net`), DHCP, and the HTTP(S) client the desktop uses ([`web`]). Network card drivers are
//! modules that hand their card to [`attach`]. Nothing leaves the machine that the user did not ask for: the hard
//! switch (`net.hard_off`) is enforced here, at the one door every frame goes through.
#![no_std]
#![allow(clippy::missing_safety_doc)]
extern crate alloc;

pub mod web;

use alloc::boxed::Box;
use alloc::string::String;
use alloc::vec::Vec;
use core::net::{IpAddr, Ipv4Addr};
use core::sync::atomic::{AtomicBool, Ordering};
use kernel::services::PROGRAMS;
use kernel::thread::{self, Class, Job};
use kernel::{conf, kprintln, log::now_ms};
use loos_drivers::hw::Nic;
use loos_drivers::DriverError;
pub use loos_net::stack::{ConnInfo, Stack};
use loos_net::tcp::State;

/// A module's state; modules run on the boot CPU's main loop only.
struct Global<T>(core::cell::UnsafeCell<T>);
// SAFETY: see above.
unsafe impl<T> Sync for Global<T> {}
impl<T> Global<T> {
    const fn new(v: T) -> Self {
        Global(core::cell::UnsafeCell::new(v))
    }
    #[allow(clippy::mut_from_ref)]
    fn get(&self) -> &mut T {
        // SAFETY: see above.
        unsafe { &mut *self.0.get() }
    }
}

// ---------------------------------------------------------------- the hard network switch (net.hard_off)

/// What the configuration said at boot, before there is a desktop to ask.
static BOOT_OFF: AtomicBool = AtomicBool::new(false);
type Switch = (unsafe extern "C" fn(*mut core::ffi::c_void) -> bool, *mut core::ffi::c_void);
/// The running desktop's view of the switch, so the taskbar and Settings take effect at once.
static SWITCH: Global<Option<Switch>> = Global::new(None);

/// True while the hard switch is on. [`Gate`] asks for every frame.
pub fn off() -> bool {
    match SWITCH.get() {
        // SAFETY: the pair comes from the live desktop's backend table.
        Some((get, user)) => unsafe { get(*user) },
        None => BOOT_OFF.load(Ordering::Relaxed),
    }
}

/// The desktop takes over the switch; with None its last word stays.
///
/// # Safety
/// The function may be called with its argument until the switch is set again.
pub unsafe fn set_switch(s: Option<Switch>) {
    if s.is_none() {
        BOOT_OFF.store(off(), Ordering::Relaxed);
    }
    *SWITCH.get() = s;
}

/// Applies the `net.hard_off=` lines of one configuration text, as `loos_shell::config::load` would read them.
fn boot_policy(text: &str) {
    let mut shell = true;
    for line in text.lines() {
        if line.starts_with('[') {
            shell = line == "[shell]";
        } else if shell {
            match line {
                "net.hard_off=1" => BOOT_OFF.store(true, Ordering::Relaxed),
                "net.hard_off=0" => BOOT_OFF.store(false, Ordering::Relaxed),
                _ => {}
            }
        }
    }
}

/// The one door to the wire. Everything that leaves or enters the machine (DHCP, ARP, DNS, sockets, the
/// fetcher) passes through here, so with the switch on no frame does.
struct Gate(Box<dyn Nic>);

impl Nic for Gate {
    fn mac(&self) -> [u8; 6] {
        self.0.mac()
    }
    fn link_up(&mut self) -> bool {
        self.0.link_up()
    }
    fn send(&mut self, frame: &[u8]) -> Result<(), DriverError> {
        if off() {
            return Ok(()); // dropped, like an unplugged cable
        }
        self.0.send(frame)
    }
    fn recv(&mut self, buf: &mut [u8]) -> Option<usize> {
        if off() {
            // Empty the ring so old frames are not delivered when the switch goes back off.
            for _ in 0..64 {
                if self.0.recv(buf).is_none() {
                    break;
                }
            }
            return None;
        }
        self.0.recv(buf)
    }
}

struct NetState {
    stack: Stack,
    nic: Gate,
    iface: usize,
    dhcp: Option<loos_net::dhcp::Dhcp>,
    /// Address, prefix, gateway and DNS server in use; `ip == 0` until configured.
    cfg: NetConfig,
    /// When DHCP started (ms), for the fall-back to the QEMU user-network defaults.
    since: Option<u64>,
    /// Frames sent / received and the link state at the last poll, for diagnostics.
    tx: u32,
    rx: u32,
    link: bool,
    /// When that was looked at.
    link_at: u64,
    /// The driver's name, for the log.
    name: &'static str,
    /// The address was announced; the gateway's answer to a ping is awaited until this time.
    ping_until: Option<u64>,
    announced: bool,
}
#[derive(Clone, Copy, Default)]
pub struct NetConfig {
    /// Host-order address; 0 while DHCP is still working.
    pub ip: u32,
    pub prefix: u32,
    pub gw: u32,
    pub dns: u32,
}
static NET: Global<Option<NetState>> = Global::new(None);

impl NetState {
    fn apply(&mut self, ip: [u8; 4], prefix: u8, gw: [u8; 4], dns: [u8; 4]) {
        let gwo = (gw != [0; 4]).then(|| Ipv4Addr::from(gw));
        self.stack.set_ipv4(self.iface, Ipv4Addr::from(ip), prefix, gwo);
        self.cfg = NetConfig { ip: u32::from_be_bytes(ip), prefix: u32::from(prefix), gw: u32::from_be_bytes(gw), dns: u32::from_be_bytes(dns) };
    }
}

/// The driver of the card, if this computer is connected.
pub fn connected() -> Option<&'static str> {
    NET.get().as_ref().filter(|n| n.link && n.cfg.ip != 0 && !off()).map(|n| n.name)
}

/// The DNS server of the current configuration (`None` while DHCP has not finished or without a NIC).
pub fn dns_server() -> Option<[u8; 4]> {
    NET.get().as_ref().map(|n| n.cfg.dns.to_be_bytes()).filter(|d| *d != [0; 4])
}

/// The kernel's TCP/IP stack, if a NIC is attached (used by the Linux layer's sockets).
pub fn net_stack() -> Option<&'static mut Stack> {
    NET.get().as_mut().map(|n| &mut n.stack)
}

/// Which cards exist, by the order they were attached; the number of the next one.
static NEXT: Global<u32> = Global::new(1);
/// The card in use: one interface, the first card that works.
static CARD: Global<u32> = Global::new(0);

/// Wires a card to the stack; the address, gateway and DNS server come from DHCP. Returns a number for [`detach`], or
/// None (the card is dropped) when there is one already.
pub fn attach(name: &'static str, nic: Box<dyn Nic>) -> Option<u32> {
    if NET.get().is_some() {
        kprintln!("net: {name} not used: there is a network card already");
        return None;
    }
    let mut stack = Stack::new();
    let mac = nic.mac();
    let iface = stack.add_iface(mac, &[]);
    let xid = u32::from_le_bytes([mac[2], mac[3], mac[4], mac[5]]) ^ 0x4c6f_4f53;
    let dhcp = Some(loos_net::dhcp::Dhcp::new(mac, xid));
    *NET.get() = Some(NetState { stack, nic: Gate(nic), iface, dhcp, cfg: NetConfig::default(), since: None, tx: 0, rx: 0, link: false, link_at: 0, name, ping_until: None, announced: false });
    let id = *NEXT.get();
    *NEXT.get() += 1;
    *CARD.get() = id;
    poll(u64::from(now_ms())); // the first DHCP request goes out now
    Some(id)
}

/// Takes a card away; its driver is dropped and connections end.
pub fn detach(id: u32) {
    if *CARD.get() == id {
        *CARD.get() = 0;
        *NET.get() = None;
    }
}

/// The current configuration; None without a card.
pub fn config() -> Option<NetConfig> {
    NET.get().as_ref().map(|n| n.cfg)
}

/// Waits for an address, at most this long. False without one.
pub fn wait_ready(ms: u32) -> bool {
    let start = now_ms();
    while !off() && config().is_some_and(|c| c.ip == 0) && now_ms().wrapping_sub(start) < ms {
        thread::sleep_us(1000);
    }
    config().is_some_and(|c| c.ip != 0)
}

/// One line in the log when the address is known, and one when the gateway answers.
fn announce(n: &mut NetState, now: u64) {
    if n.cfg.ip == 0 {
        return;
    }
    let gw = IpAddr::V4(Ipv4Addr::from(n.cfg.gw));
    if !n.announced {
        n.announced = true;
        kprintln!("net: {} {}/{}, gateway {gw}, dns {}", n.name, Ipv4Addr::from(n.cfg.ip), n.cfg.prefix, Ipv4Addr::from(n.cfg.dns));
        if n.cfg.gw != 0 && n.stack.ping(gw, 0x4c4f, 1, b"LoOS").is_ok() {
            n.ping_until = Some(now + 4000);
        }
    }
    if let Some(until) = n.ping_until {
        let reply = core::iter::from_fn(|| n.stack.ping_reply()).any(|(from, id, _)| from == gw && id == 0x4c4f);
        if reply || now > until {
            n.ping_until = None;
            kprintln!("net: ping gateway {}", if reply { "reply" } else { "NO REPLY" });
        }
    }
}

/// Moves frames between the NIC and the stack and runs stack timers. Cheap when no NIC is attached.
pub fn poll(now_ms: u64) {
    let Some(n) = NET.get() else { return };
    n.stack.poll(now_ms);
    let off = off(); // DHCP waits: its retries and lease timers must not run against a closed gate
    if n.dhcp.is_some() && n.since.is_none() {
        n.since = Some(now_ms);
    }
    // Asking the card takes long, above all a virtual one, where everybody waits up to a screen's drawing: seldom while the
    // cable is there.
    if now_ms.wrapping_sub(n.link_at) >= if n.link { 5_000 } else { 250 } {
        (n.link, n.link_at) = (n.nic.link_up(), now_ms);
    }
    let mut buf = [0u8; 2048];
    for _ in 0..64 {
        let Some(len) = n.nic.recv(&mut buf) else { break };
        n.rx += 1;
        if n.dhcp.as_mut().is_some_and(|d| d.rx(&buf[..len], now_ms)) {
            continue;
        }
        n.stack.rx_more(1, &buf[..len]);
    }
    n.stack.pump();
    if let Some(d) = n.dhcp.as_mut().filter(|_| !off) {
        if let Some(f) = d.poll(now_ms) {
            n.tx += u32::from(n.nic.send(&f).is_ok());
        }
        match d.lease() {
            Some(l) if n.cfg.ip != u32::from_be_bytes(l.ip) => {
                n.apply(l.ip, l.prefix, l.gw, if l.dns == [0; 4] { l.gw } else { l.dns });
            }
            _ => {}
        }
    }
    announce(n, now_ms);
    while let Some((_, f)) = n.stack.pop_tx() {
        let _ = n.nic.send(&f);
    }
}

/// Every socket on the stack.
pub fn connections() -> Vec<ConnInfo> {
    NET.get().as_ref().map_or_else(Vec::new, |n| n.stack.connections())
}

/// Loopback networking: ICMP echo, UDP, TCP echo. Bits 0..3.
fn selftest() -> u32 {
    let mut s = Stack::new();
    let lo = IpAddr::V4(Ipv4Addr::LOCALHOST);
    let mut r = 0u32;
    if s.ping(lo, 1, 1, b"loos").is_ok() && s.ping_reply() == Some((lo, 1, 1)) {
        r |= 1;
    }
    if let (Ok(a), Ok(b)) = (s.udp_bind(7000), s.udp_bind(0)) {
        if s.udp_send(b, lo, 7000, b"dgram").is_ok() && s.udp_recv(a).is_some_and(|d| d.2 == b"dgram") {
            r |= 2;
        }
    }
    if let Ok(l) = s.tcp_listen(7) {
        if let Ok(c) = s.tcp_connect(lo, 7) {
            if let Some(a) = s.tcp_accept(l) {
                if s.tcp_state(c) == Some(State::Established) {
                    r |= 4;
                }
                let _ = s.tcp_send(c, b"hello tcp");
                let mut buf = [0u8; 16];
                if s.tcp_recv(a, &mut buf).is_ok_and(|n| &buf[..n] == b"hello tcp") {
                    r |= 8;
                }
            }
        }
    }
    r
}

/// The network's own thread.
static PUMP: Global<Option<Job<()>>> = Global::new(None);

/// Looks for packets: every millisecond while there are connections or something came in lately, else now and then.
fn pump() {
    let (mut frames, mut busy_until, mut told) = (0, 0, 0);
    while !thread::cancelled() {
        let now = u64::from(now_ms());
        poll(now);
        let (seen, active) = NET.get().as_ref().map_or((0, false), |n| (n.rx, n.stack.has_sockets()));
        // Programs that wait for the network look again when something came, and now and then for its timers.
        if seen != frames || now.wrapping_sub(told) >= 10 {
            told = now;
            if let Some(p) = PROGRAMS.get() {
                p.network();
            }
        }
        web::tidy(false);
        if seen != frames || active {
            (frames, busy_until) = (seen, now + 200);
        }
        thread::sleep_us(if now < busy_until { 1_000 } else { 10_000 });
    }
}

fn init() -> Result<(), String> {
    // The user's later choice wins over the machine's.
    [conf::config(), conf::settings()].into_iter().flatten().for_each(|t| boot_policy(&t));
    if off() {
        kprintln!("net: switched off (net.hard_off=1)");
    }
    match selftest() {
        0xf => {
            *PUMP.get() = Some(thread::spawn("network", Class::Urgent, pump));
            Ok(())
        }
        bits => Err(alloc::format!("the TCP/IP self-test failed ({bits:#x})")),
    }
}

fn exit() -> Result<(), String> {
    if PUMP.get().take().is_some_and(|p| !p.stop(1000)) {
        return Err("its thread does not end".into());
    }
    web::tidy(true);
    *NET.get() = None;
    Ok(())
}

/// `fetch <url>`: proves DNS, TCP, TLS and HTTP end to end on the log (`loos.fetch=`, boot tests).
fn main(args: &str) -> i32 {
    let Some(url) = args.strip_prefix("fetch ") else {
        kprintln!("Usage: loos run net fetch <url>");
        return 1;
    };
    wait_ready(8000);
    let start = now_ms();
    match web::fetch(url, web::MAX_BODY, "") {
        Ok((body, end)) => {
            kprintln!("web: {url} -> {end}, {} bytes in {} ms", body.len(), now_ms().wrapping_sub(start));
            0
        }
        Err(web::Failure { reason, .. }) => {
            kprintln!("web: {url} FAILED: {reason}");
            1
        }
    }
}

kernel::module!(init, exit, main);
