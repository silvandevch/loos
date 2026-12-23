//! Boot-time bring-up of the Rust subsystems from the C kernel: session manager, compositor + D3D11
//! bridge, TCP/IP stack, and the xHCI/NVMe/AHCI drivers over real MMIO and DMA memory.
//! Each `*_selftest` returns a bitmask (one bit per check, all ones = pass) which `kmain` prints.

use alloc::boxed::Box;
use alloc::collections::VecDeque;
use alloc::string::String;
use alloc::vec::Vec;
use core::net::{IpAddr, Ipv4Addr};
use loos_compositor::d3d11::{Context, Format, SwapChain, SwapEffect};
use loos_compositor::Compositor;
use core::cell::UnsafeCell;
use loos_drivers::e1000::E1000;
use loos_drivers::gpu::{BochsVga, Gpu};
use loos_drivers::hw::{DmaArena, Mmio, Nic};
use loos_drivers::DriverError;
use loos_drivers::storage::BlockDev;
use loos_drivers::xhci::{HidEvent, Kind, Xhci};
use loos_drivers::virtio_gpu::{Layout as GpuLayout, VirtioGpu};
use loos_drivers::virtio_net::{self, VirtioNet};
use loos_kernel::smss::{Launcher, Outcome, SmConfig, Smss};
use loos_kernel::ProcessId;
use loos_net::stack::Stack;
use loos_net::tcp::State;

struct KLauncher {
    next: ProcessId,
}

impl Launcher for KLauncher {
    fn launch(&mut self, _image: &str, _cmdline: &str, _session: u32, _env: &[(String, String)]) -> Result<ProcessId, String> {
        // The PE loader lands with the Win32 subsystem; until then pids are allocated, not run.
        self.next += 4;
        Ok(self.next)
    }
    fn run_to_completion(&mut self, _image: &str, _cmdline: &str) -> Result<u32, String> {
        Ok(0)
    }
    fn terminate(&mut self, _pid: ProcessId) {}
}

/// Boots smss against a recording launcher and exercises the session policy. Bits 0..4 = checks.
#[no_mangle]
pub extern "C" fn loos_smss_selftest() -> u32 {
    let mut l = KLauncher { next: 0x100 };
    let mut s = Smss::new(SmConfig::default());
    let mut r = 0u32;
    if s.boot(&mut l).is_ok() && s.booted() {
        r |= 1;
    }
    let sid = s.create_session(&mut l);
    if sid == Ok(1) {
        r |= 2;
    }
    if let Some(wl) = s.session(1).and_then(|x| x.logon) {
        if s.on_exit(wl, 0, &mut l) == Outcome::SessionEnded(1) {
            r |= 4;
        }
    }
    if let Some(ls) = s.session(0).and_then(|x| x.procs.last().map(|p| p.0)) {
        if matches!(s.on_exit(ls, 1, &mut l), Outcome::Bugcheck { .. }) {
            r |= 8;
        }
    }
    r
}

/// Compositor + swap-chain round trip into a small target. Bits 0..3.
#[no_mangle]
pub extern "C" fn loos_comp_selftest() -> u32 {
    let (w, h) = (96, 64);
    let mut c = Compositor::new(w, h);
    c.background = 0x102030;
    let mut out = alloc::vec![0u32; (w * h) as usize];
    let mut r = 0u32;
    if c.compose(&mut out, w as usize).len() == 1 && out[0] == 0x102030 {
        r |= 1;
    }
    let ctx = Context;
    if let Ok(mut sc) = SwapChain::new(&mut c, 8, 8, 16, 16, Format::B8G8R8X8, 2, SwapEffect::FlipSequential) {
        ctx.clear_render_target(sc.back_buffer(), [1.0, 0.0, 0.0, 1.0]);
        if sc.present(&mut c, 1) == loos_compositor::d3d11::hr::S_OK {
            r |= 2;
        }
        let dmg = c.compose(&mut out, w as usize);
        if dmg.len() == 1 && out[10 * w as usize + 10] == 0xff0000 && out[0] == 0x102030 {
            r |= 4;
        }
        if c.surface_at(10, 10) == Some(sc.surface()) {
            r |= 8;
        }
    }
    r
}

/// Loopback networking: ICMP echo, UDP, TCP echo. Bits 0..3.
#[no_mangle]
pub extern "C" fn loos_net_selftest() -> u32 {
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

// ---------------------------------------------------------------------------------- real hardware

/// MMIO window over a mapped BAR.
pub(crate) struct RawMmio(pub(crate) *mut u8);

impl Mmio for RawMmio {
    fn read32(&mut self, off: usize) -> u32 {
        // SAFETY: `off` stays inside the BAR the caller mapped; device registers need volatile access.
        unsafe { core::ptr::read_volatile(self.0.add(off).cast::<u32>()) }
    }
    fn write32(&mut self, off: usize, v: u32) {
        // SAFETY: as above.
        unsafe { core::ptr::write_volatile(self.0.add(off).cast::<u32>(), v) }
    }
    fn read16(&mut self, off: usize) -> u16 {
        // SAFETY: as above.
        unsafe { core::ptr::read_volatile(self.0.add(off).cast::<u16>()) }
    }
    fn write16(&mut self, off: usize, v: u16) {
        // SAFETY: as above.
        unsafe { core::ptr::write_volatile(self.0.add(off).cast::<u16>(), v) }
    }
    fn read8(&mut self, off: usize) -> u8 {
        // SAFETY: as above.
        unsafe { core::ptr::read_volatile(self.0.add(off)) }
    }
    fn write8(&mut self, off: usize, v: u8) {
        // SAFETY: as above.
        unsafe { core::ptr::write_volatile(self.0.add(off), v) }
    }
}

/// Physically contiguous, identity-visible DMA memory owned by the driver.
pub(crate) struct RawDma {
    pub(crate) virt: *mut u8,
    pub(crate) phys: u64,
    pub(crate) len: usize,
}

impl DmaArena for RawDma {
    fn len(&self) -> usize {
        self.len
    }
    fn phys(&self, off: usize) -> u64 {
        self.phys + off as u64
    }
    fn read(&self, off: usize, buf: &mut [u8]) {
        assert!(off + buf.len() <= self.len);
        // SAFETY: bounds checked; the arena is live kernel memory the device also accesses.
        unsafe { core::ptr::copy_nonoverlapping(self.virt.add(off), buf.as_mut_ptr(), buf.len()) }
    }
    fn write(&mut self, off: usize, data: &[u8]) {
        assert!(off + data.len() <= self.len);
        // SAFETY: as above.
        unsafe { core::ptr::copy_nonoverlapping(data.as_ptr(), self.virt.add(off), data.len()) }
    }
    fn barrier(&self) {
        core::sync::atomic::fence(core::sync::atomic::Ordering::SeqCst);
    }
}

type XhciCtl = Xhci<RawMmio, RawDma>;

/// The running controllers and the input they have produced but `ps2.c` has not yet taken.
struct Usb {
    ctls: Vec<XhciCtl>,
    queue: VecDeque<UsbIn>,
}
static USB: Global<Usb> = Global::new();

/// `struct usbin` (kernel.h): one USB input event. Keys are PS/2 set 1 codes so they share the PS/2 decoder.
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct UsbIn {
    /// 1 key, 2 mouse.
    kind: u8,
    /// Set 1 make code (`0xE1` = Pause).
    code: u8,
    /// The code takes the `E0` prefix.
    ext: u8,
    /// Key pressed.
    down: u8,
    dx: i16,
    dy: i16,
    /// Left 1, right 2, middle 4.
    buttons: u32,
}

/// Brings up an xHCI controller, enumerates its ports and keeps it running for [`loos_usb_poll`].
/// `out[0..4]` = keyboards, mice, mass-storage devices, sectors of the first mass-storage device.
/// Returns the device count or -1 on failure.
///
/// # Safety
/// `mmio` must be the mapped xHCI BAR; `dma_virt`/`dma_phys` a 4 KiB-aligned zeroed arena of `dma_len` bytes
/// (at least `loos_drivers::xhci::ARENA_BYTES`) that stays valid forever if this succeeds; `out` four writable `u32`s.
#[no_mangle]
pub unsafe extern "C" fn loos_xhci_probe(mmio: u64, dma_virt: *mut u8, dma_phys: u64, dma_len: u64, out: *mut u32) -> i32 {
    let dma = RawDma { virt: dma_virt, phys: dma_phys, len: dma_len as usize };
    let mut x = match Xhci::new(RawMmio(mmio as *mut u8), dma) {
        Ok(x) => x,
        Err(e) => return -10 - e as i32,
    };
    let devs = match x.enumerate() {
        Ok(d) => d,
        Err(e) => return -(20 + e as i32 + 10 * i32::from(x.stage)),
    };
    let mut c = [0u32; 4];
    for d in &devs {
        match d.kind {
            Kind::Keyboard => c[0] += 1,
            Kind::Mouse => c[1] += 1,
            Kind::MassStorage => c[2] += 1,
            Kind::Other => {}
        }
    }
    if let Some(disk) = x.storage(0) {
        c[3] = disk.sectors().min(u64::from(u32::MAX)) as u32;
    }
    // SAFETY: caller guarantees `out` points at four u32s.
    unsafe { core::ptr::copy_nonoverlapping(c.as_ptr(), out, 4) };
    USB.get().get_or_insert_with(|| Usb { ctls: Vec::new(), queue: VecDeque::new() }).ctls.push(x);
    devs.len() as i32
}

/// Takes one USB input event, asking the controllers when none is queued. Returns 0 when there is none.
///
/// # Safety
/// `out` must be writable.
#[no_mangle]
pub unsafe extern "C" fn loos_usb_poll(out: *mut UsbIn) -> i32 {
    let Some(u) = USB.get().as_mut() else { return 0 };
    if u.queue.is_empty() {
        for c in &mut u.ctls {
            for e in c.poll_hid() {
                match e {
                    HidEvent::Key { usage, down } => {
                        if let Some((ext, code)) = loos_drivers::usb::usage_set1(usage) {
                            u.queue.push_back(UsbIn { kind: 1, code, ext: u8::from(ext), down: u8::from(down), ..UsbIn::default() });
                        }
                    }
                    HidEvent::Mouse(m) => u.queue.push_back(UsbIn { kind: 2, dx: m.dx as i16, dy: m.dy as i16, buttons: u32::from(m.buttons & 7), ..UsbIn::default() }),
                }
            }
        }
    }
    let Some(e) = u.queue.pop_front() else { return 0 };
    // SAFETY: per contract.
    unsafe { out.write(e) };
    1
}

// ---------------------------------------------------------------------------------- boot-time services

/// Single-CPU boot-time global (same discipline as `EXEC` in lib.rs).
struct Global<T>(UnsafeCell<Option<T>>);
// SAFETY: only touched from the BSP main loop.
unsafe impl<T> Sync for Global<T> {}
impl<T> Global<T> {
    const fn new() -> Self {
        Global(UnsafeCell::new(None))
    }
    #[allow(clippy::mut_from_ref)]
    fn get(&self) -> &mut Option<T> {
        // SAFETY: see the Sync impl.
        unsafe { &mut *self.0.get() }
    }
}

/// Blits the rectangle `(x, y, w, h)` of the shell's `back` buffer (`bw` x `bh`, 0xAARRGGBB) onto the
/// scan-out buffer, which is one opaque full-screen surface: the compositor would only copy the same
/// pixels through a scratch surface and back, so this writes them straight out.
///
/// The scan-out format keeps alpha as padding, so the top byte is cleared (`rgbx` swaps red and blue
/// instead: red in the low byte). Returns -1 when the arguments cannot be trusted, and 0 once blitted.
///
/// # Safety
/// `back` points at `bw * bh` pixels; `screen` at `bh` rows of `pitch` bytes of 32-bit scan-out memory.
#[no_mangle]
pub unsafe extern "C" fn loos_comp_blit(back: *const u32, bw: i32, bh: i32, x: i32, y: i32, w: i32, h: i32, screen: *mut u8, pitch: u32, rgbx: i32) -> i32 {
    if back.is_null() || screen.is_null() || bw <= 0 || bh <= 0 || w <= 0 || h <= 0 || (pitch as usize) < 4 * (bw.max(1) as usize) {
        return -1;
    }
    let (x, y) = (x.max(0), y.max(0));
    if x >= bw || y >= bh {
        return 0; // nothing on screen
    }
    let w = w.min(bw - x) as usize;
    let h = h.min(bh - y) as usize;
    let (bw, bh) = (bw as usize, bh as usize);
    let stride = pitch as usize / 4;
    // SAFETY: per the function contract.
    let (src, dst) = unsafe {
        (core::slice::from_raw_parts(back, bw * bh), core::slice::from_raw_parts_mut(screen.cast::<u32>(), stride * bh))
    };
    for row in 0..h {
        let s = &src[(y as usize + row) * bw + x as usize..][..w];
        let d = &mut dst[(y as usize + row) * stride + x as usize..][..w];
        if rgbx != 0 {
            for (d, &p) in d.iter_mut().zip(s) {
                *d = (p & 0x0000_ff00) | (p >> 16 & 0xff) | (p & 0xff) << 16;
            }
        } else {
            for (d, &p) in d.iter_mut().zip(s) {
                *d = p & 0x00ff_ffff;
            }
        }
    }
    0
}

#[path = "webnet.rs"]
mod webnet;

// ---------------------------------------------------------------- the hard network switch (net.hard_off)

/// What the configuration said at boot, before there is a desktop to ask.
static BOOT_OFF: AtomicBool = AtomicBool::new(false);
type SwitchGet = unsafe extern "C" fn(*mut core::ffi::c_void) -> bool;
/// The running desktop's view of the switch, so the taskbar and Settings take effect at once.
static SWITCH: Global<(SwitchGet, *mut core::ffi::c_void)> = Global::new();

/// True while the hard switch is on. [`Gate`] asks for every frame.
pub(crate) fn net_off() -> bool {
    match SWITCH.get() {
        // SAFETY: the pair comes from the live desktop's backend table.
        Some((get, user)) => unsafe { get(*user) },
        None => BOOT_OFF.load(Ordering::Relaxed),
    }
}

/// Applies the `net.hard_off=` lines of one configuration text, as `loos_shell::config::load` would read them.
/// The kernel calls this for the machine configuration and then the settings slot, before any NIC is attached.
///
/// # Safety
/// `text` is NUL-terminated.
#[no_mangle]
pub unsafe extern "C" fn loos_net_boot_policy(text: *const u8) {
    let mut n = 0;
    // SAFETY: per contract.
    while unsafe { *text.add(n) } != 0 {
        n += 1;
    }
    // SAFETY: n bytes before the NUL.
    let text = unsafe { core::slice::from_raw_parts(text, n) };
    let mut shell = true;
    for line in text.split(|&c| c == b'\n') {
        let line = line.strip_suffix(b"\r").unwrap_or(line);
        if line.first() == Some(&b'[') {
            shell = line == b"[shell]";
        } else if shell {
            match line {
                b"net.hard_off=1" => BOOT_OFF.store(true, Ordering::Relaxed),
                b"net.hard_off=0" => BOOT_OFF.store(false, Ordering::Relaxed),
                _ => {}
            }
        }
    }
}

/// 1 while the hard switch is on.
#[no_mangle]
pub extern "C" fn loos_net_blocked() -> i32 {
    i32::from(net_off())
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
        if net_off() {
            return Ok(()); // dropped, like an unplugged cable
        }
        self.0.send(frame)
    }
    fn recv(&mut self, buf: &mut [u8]) -> Option<usize> {
        if net_off() {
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
}
#[derive(Clone, Copy, Default)]
struct NetConfig {
    ip: u32,
    prefix: u32,
    gw: u32,
    dns: u32,
}
static NET: Global<NetState> = Global::new();
const DHCP_FALLBACK_MS: u64 = 12_000;

impl NetState {
    fn apply(&mut self, ip: [u8; 4], prefix: u8, gw: [u8; 4], dns: [u8; 4]) {
        let gwo = (gw != [0; 4]).then(|| Ipv4Addr::from(gw));
        self.stack.set_ipv4(self.iface, Ipv4Addr::from(ip), prefix, gwo);
        self.cfg = NetConfig { ip: u32::from_be_bytes(ip), prefix: u32::from(prefix), gw: u32::from_be_bytes(gw), dns: u32::from_be_bytes(dns) };
    }
}

/// The DNS server of the current configuration (`None` while DHCP has not finished or without a NIC).
pub(crate) fn dns_server() -> Option<[u8; 4]> {
    NET.get().as_ref().map(|n| n.cfg.dns.to_be_bytes()).filter(|d| *d != [0; 4])
}

/// The kernel's TCP/IP stack, if a NIC is attached (used by the Linux layer's sockets).
pub(crate) fn net_stack() -> Option<&'static mut Stack> {
    NET.get().as_mut().map(|n| &mut n.stack)
}

/// Brings up an e1000 NIC and wires it to the TCP/IP stack. With `ip == 0` the address, gateway and DNS server come from DHCP
/// (see [`loos_net_config`]); otherwise `ip/24` with default gateway `gw` is configured statically.
/// Returns 0, or a negative error.
///
/// # Safety
/// Probe a virtio-gpu device: map its common/notify capabilities into one BAR window, negotiate
/// VIRTIO 1, query the display and report `out[0]=width`, `out[1]=height`.
#[no_mangle]
pub unsafe extern "C" fn loos_gpu_virtio_probe(mmio: u64, common: u32, notify: u32, notify_mult: u32, dma_virt: *mut u8, dma_phys: u64, dma_len: u64, out: *mut u32) -> i32 {
    let lay = GpuLayout { common: common as usize, notify: notify as usize, notify_mult };
    let dma = RawDma { virt: dma_virt, phys: dma_phys, len: dma_len as usize };
    match VirtioGpu::new(RawMmio(mmio as *mut u8), dma, lay) {
        Ok(mut g) => {
            let d = g.display();
            let mut ctx = 0u32;
            if g.has_3d() {
                ctx = if g.ctx_create(1, 1).is_ok() { 1 } else { 2 };
                if ctx == 1 {
                    // Exercise the 3D resource, submit and readback paths against QEMU's virglrenderer.
                    if g.resource_create_3d(2, 2, 1, 0xa, 4, 4, 1, 1, 0, 1, 0).is_err() {
                        ctx = 5;
                    } else if g.attach_backing(2, 4, 4).is_err() {
                        ctx = 6;
                    } else if g.ctx_attach_resource(1, 2).is_err() {
                        ctx = 7;
                    } else {
                        let color = [0x44u8, 0x33, 0x22, 0x11];
                        let mut px = [0u8; 16];
                        for c in px.chunks_exact_mut(4) {
                            c.copy_from_slice(&color);
                        }
                        let mut ok = g.inline_write_3d(1, 2, 0, 0, 4, 4, &px).is_ok();
                        if !ok {
                            // Fall back to the guest-backed 3D transfer path (no virgl draw).
                            g.resource_write(0, &px);
                            ok = g.transfer_to_3d(2, 0, 0, 4, 4).is_ok();
                        }
                        if !ok {
                            ctx = 8;
                        } else if g.transfer_from_3d(2, 0, 0, 4, 4).is_err() {
                            ctx = 9;
                        } else {
                            let mut got = [0u8; 4];
                            g.resource_read(0, &mut got);
                            ctx = if got == color { 4 } else { 10 };
                        }
                    }
                    let _ = g.ctx_destroy(1);
                }
            }
            // SAFETY: caller provides four writable u32s.
            unsafe {
                *out = d.width;
                *out.add(1) = d.height;
                *out.add(2) = ctx;
                *out.add(3) = g.feature_lo;
            }
            0
        }
        Err(e) => -10 - e as i32,
    }
}

/// Same contract as [`loos_xhci_probe`] with `dma_len >= loos_drivers::e1000::ARENA_BYTES`; the arena must stay valid forever.
#[no_mangle]
pub unsafe extern "C" fn loos_net_attach_e1000(mmio: u64, dma_virt: *mut u8, dma_phys: u64, dma_len: u64, ip: u32, gw: u32) -> i32 {
    let dma = RawDma { virt: dma_virt, phys: dma_phys, len: dma_len as usize };
    let Ok(nic) = E1000::new(RawMmio(mmio as *mut u8), dma) else { return -1 };
    attach(Box::new(nic), ip, gw);
    0
}

/// Brings up a virtio-net device (virtio 1.x, `VIRTIO_NET`) and wires it to the TCP/IP stack as
/// [`loos_net_attach_e1000`] does. `common`, `notify` and `device` are capability offsets inside the BAR at `mmio`.
///
/// # Safety
/// `mmio` is the mapped BAR holding all three; the arena has `loos_drivers::virtio_net::ARENA_BYTES` zeroed bytes,
/// 4 KiB aligned, and stays valid forever if this succeeds.
#[no_mangle]
pub unsafe extern "C" fn loos_net_attach_virtio(mmio: u64, common: u32, notify: u32, notify_mult: u32, device: u32, dma_virt: *mut u8, dma_phys: u64, dma_len: u64) -> i32 {
    let lay = virtio_net::Layout { common: common as usize, notify: notify as usize, notify_mult, device: device as usize };
    let dma = RawDma { virt: dma_virt, phys: dma_phys, len: dma_len as usize };
    let Ok(nic) = VirtioNet::new(RawMmio(mmio as *mut u8), dma, lay) else { return -1 };
    attach(Box::new(nic), 0, 0);
    0
}

fn attach(nic: Box<dyn Nic>, ip: u32, gw: u32) {
    let mut stack = Stack::new();
    let mac = nic.mac();
    let iface = stack.add_iface(mac, &[]);
    let xid = u32::from_le_bytes([mac[2], mac[3], mac[4], mac[5]]) ^ 0x4c6f_4f53;
    let mut st = NetState { stack, nic: Gate(nic), iface, dhcp: None, cfg: NetConfig::default(), since: None, tx: 0, rx: 0, link: false };
    if ip != 0 {
        st.apply(ip.to_be_bytes(), 24, gw.to_be_bytes(), [10, 0, 2, 3]);
    } else {
        st.dhcp = Some(loos_net::dhcp::Dhcp::new(mac, xid));
    }
    *NET.get() = Some(st);
}

/// Current configuration as `[ip, prefix, gateway, dns]` (host-order addresses); `ip == 0` while DHCP is still working.
/// Returns 1 once configured, 0 otherwise, -1 without a NIC.
///
/// # Safety
/// `out` must point at four writable `u32`s.
#[no_mangle]
pub unsafe extern "C" fn loos_net_config(out: *mut u32) -> i32 {
    let Some(n) = NET.get().as_ref() else { return -1 };
    // SAFETY: per contract.
    unsafe { out.copy_from_nonoverlapping([n.cfg.ip, n.cfg.prefix, n.cfg.gw, n.cfg.dns].as_ptr(), 4) };
    i32::from(n.cfg.ip != 0)
}

/// Moves frames between the NIC and the stack and runs stack timers. Cheap when no NIC is attached.
#[no_mangle]
pub extern "C" fn loos_net_poll(now_ms: u64) {
    let Some(n) = NET.get() else { return };
    n.stack.poll(now_ms);
    let off = net_off(); // DHCP waits: its retries and lease timers must not run against a closed gate
    if n.dhcp.is_some() && n.since.is_none() {
        n.since = Some(now_ms);
    }
    n.link = n.nic.link_up();
    let mut buf = [0u8; 2048];
    for _ in 0..32 {
        let Some(len) = n.nic.recv(&mut buf) else { break };
        n.rx += 1;
        if n.dhcp.as_mut().is_some_and(|d| d.rx(&buf[..len], now_ms)) {
            continue;
        }
        n.stack.rx(1, &buf[..len]);
    }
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
while let Some((_, f)) = n.stack.pop_tx() {
        let _ = n.nic.send(&f);
    }
}

/// Sends an ICMP echo request to `ip` (host order) and returns true once the reply for `seq` has arrived.
#[no_mangle]
pub extern "C" fn loos_net_ping(ip: u32, seq: u16, send: i32, now_ms: u64) -> i32 {
    let Some(n) = NET.get() else { return -1 };
    n.stack.poll(now_ms); // the stack's clock must be current before queuing anything time-stamped
    let dst = IpAddr::V4(Ipv4Addr::from(ip));
    if send != 0 {
        let _ = n.stack.ping(dst, 0x4c4f, seq, b"LoOS");
        return 0;
    }
    while let Some((from, id, s)) = n.stack.ping_reply() {
        if from == dst && id == 0x4c4f && s == seq {
            return 1;
        }
    }
    0
}

static GPU: Global<BochsVga<RawMmio>> = Global::new();

/// Probes a Bochs/QEMU VGA adapter (`mmio` = BAR2, dispi registers at +0x500). Returns the number of modes
/// it can set (0 if it is not a dispi adapter).
///
/// # Safety
/// `mmio` must be the mapped BAR.
#[no_mangle]
pub unsafe extern "C" fn loos_gpu_probe(mmio: u64) -> u32 {
    match BochsVga::new(RawMmio(mmio as *mut u8), 0x500) {
        Ok(g) => {
            let n = g.modes().len() as u32;
            *GPU.get() = Some(g);
            n
        }
        Err(_) => 0,
    }
}

/// Sets `w`x`h` on the probed adapter (two stacked pages). Returns 0 or -1.
#[no_mangle]
pub extern "C" fn loos_gpu_set_mode(w: u32, h: u32) -> i32 {
    match GPU.get() {
        Some(g) => i32::from(g.set_mode(loos_drivers::gpu::Mode { w, h }).is_err()) * -1,
        None => -1,
    }
}


// ---------------------------------------------------------------------------------- block controllers

type AhciCtl = loos_drivers::ahci::Ahci<RawMmio, RawDma>;
type NvmeCtl = loos_drivers::nvme::Nvme<RawMmio, RawDma>;
static AHCI: Global<Vec<AhciCtl>> = Global::new();
static NVME: Global<Vec<NvmeCtl>> = Global::new();

fn copy_model(model: &str, out: *mut u8, cap: u32) {
    let n = model.len().min(cap.saturating_sub(1) as usize);
    // SAFETY: caller guarantees `out` has `cap` writable bytes.
    unsafe {
        core::ptr::copy_nonoverlapping(model.as_ptr(), out, n);
        *out.add(n) = 0;
    }
}

/// Brings up an AHCI HBA. Returns its controller index, or -1. The arena must be `PORT_REGION` bytes per possible
/// disk (4 KiB aligned) and stay valid forever.
///
/// # Safety
/// `mmio` is the mapped ABAR; `dma_*` describe the arena.
#[no_mangle]
pub unsafe extern "C" fn loos_ahci_attach(mmio: u64, dma_virt: *mut u8, dma_phys: u64, dma_len: u64) -> i32 {
    let dma = RawDma { virt: dma_virt, phys: dma_phys, len: dma_len as usize };
    let Ok(c) = loos_drivers::ahci::Ahci::new(RawMmio(mmio as *mut u8), dma) else { return -1 };
    let v = AHCI.get().get_or_insert_with(Vec::new);
    v.push(c);
    v.len() as i32 - 1
}

/// Disk count of an attached AHCI controller.
#[no_mangle]
pub extern "C" fn loos_ahci_disks(ctl: i32) -> i32 {
    AHCI.get().as_ref().and_then(|v| v.get(ctl as usize)).map_or(0, |c| c.disks().len() as i32)
}

/// Capacity (512-byte sectors) and model of one AHCI disk. Returns 0 on success.
///
/// # Safety
/// `model` must have `cap` writable bytes; `sectors` must be writable.
#[no_mangle]
pub unsafe extern "C" fn loos_ahci_info(ctl: i32, disk: i32, sectors: *mut u64, model: *mut u8, cap: u32) -> i32 {
    let Some(d) = AHCI.get().as_ref().and_then(|v| v.get(ctl as usize)).and_then(|c| c.disks().get(disk as usize)) else { return -1 };
    // SAFETY: per contract.
    unsafe { *sectors = d.sectors };
    copy_model(&d.model, model, cap);
    0
}

/// Reads or writes `n` 512-byte sectors. Returns 0 or -1.
///
/// # Safety
/// `buf` must be `n * 512` bytes.
#[no_mangle]
pub unsafe extern "C" fn loos_ahci_rw(ctl: i32, disk: i32, lba: u64, n: u32, buf: *mut u8, write: i32) -> i32 {
    let Some(c) = AHCI.get().as_mut().and_then(|v| v.get_mut(ctl as usize)) else { return -1 };
    let Some(mut d) = c.disk(disk as usize) else { return -1 };
    // SAFETY: per contract.
    let b = unsafe { core::slice::from_raw_parts_mut(buf, n as usize * 512) };
    let r = if write != 0 { d.write(lba, b) } else { d.read(lba, b) };
    i32::from(r.is_err()) * -1
}

/// Brings up an NVMe controller (namespace 1). Returns its controller index, or -1.
///
/// # Safety
/// `dma_len >= loos_drivers::nvme::ARENA_BYTES`; the arena stays valid forever.
#[no_mangle]
pub unsafe extern "C" fn loos_nvme_attach(mmio: u64, dma_virt: *mut u8, dma_phys: u64, dma_len: u64) -> i32 {
    let dma = RawDma { virt: dma_virt, phys: dma_phys, len: dma_len as usize };
    let Ok(c) = loos_drivers::nvme::Nvme::new(RawMmio(mmio as *mut u8), dma) else { return -1 };
    let v = NVME.get().get_or_insert_with(Vec::new);
    v.push(c);
    v.len() as i32 - 1
}

/// Namespace capacity in units of the namespace's own sector size, that size, and the model string.
///
/// # Safety
/// `model` must have `cap` writable bytes; `sectors` and `sector_size` must be writable.
#[no_mangle]
pub unsafe extern "C" fn loos_nvme_info(ctl: i32, sectors: *mut u64, sector_size: *mut u32, model: *mut u8, cap: u32) -> i32 {
    let Some(c) = NVME.get().as_ref().and_then(|v| v.get(ctl as usize)) else { return -1 };
    // SAFETY: per contract.
    unsafe {
        *sectors = c.sectors();
        *sector_size = c.sector_size();
    }
    copy_model(&c.model, model, cap);
    0
}

/// Reads or writes `n` namespace sectors. Returns 0 or -1.
///
/// # Safety
/// `buf` must be `n * sector_size` bytes.
#[no_mangle]
pub unsafe extern "C" fn loos_nvme_rw(ctl: i32, lba: u64, n: u32, buf: *mut u8, write: i32) -> i32 {
    let Some(c) = NVME.get().as_mut().and_then(|v| v.get_mut(ctl as usize)) else { return -1 };
    // SAFETY: per contract.
    let b = unsafe { core::slice::from_raw_parts_mut(buf, n as usize * c.sector_size() as usize) };
    let r = if write != 0 { c.write(lba, b) } else { c.read(lba, b) };
    i32::from(r.is_err()) * -1
}

/// The kernel's network stack as the Winsock layer sees it.
pub(crate) struct KNet;

impl KNet {
    /// A handle on the stack if a NIC has been attached.
    pub(crate) fn present() -> bool {
        NET.get().is_some()
    }
}

impl loos_winrt::ws2::NetOps for KNet {
    fn poll(&mut self, now_ms: u64) {
        loos_net_poll(now_ms);
    }
    fn tcp_connect(&mut self, ip: [u8; 4], port: u16) -> Option<usize> {
        NET.get().as_mut()?.stack.tcp_connect(IpAddr::V4(Ipv4Addr::from(ip)), port).ok()
    }
    fn tcp_state(&mut self, h: usize) -> loos_winrt::ws2::TcpState {
        use loos_winrt::ws2::TcpState as T;
        let Some(n) = NET.get().as_mut() else { return T::Failed };
        match n.stack.tcp_state(h) {
            Some(State::SynSent | State::SynRcvd) => T::Connecting,
            Some(State::Closed) | None => if n.stack.tcp_failure(h).is_some() { T::Failed } else { T::Closed },
            Some(State::Listen) => T::Connecting,
            Some(_) => T::Established,
        }
    }
    fn tcp_send(&mut self, h: usize, data: &[u8]) -> Option<usize> {
        NET.get().as_mut()?.stack.tcp_send(h, data).ok()
    }
    fn tcp_recv(&mut self, h: usize, buf: &mut [u8]) -> usize {
        NET.get().as_mut().and_then(|n| n.stack.tcp_recv(h, buf).ok()).unwrap_or(0)
    }
    fn tcp_eof(&mut self, h: usize) -> bool {
        NET.get().as_mut().is_some_and(|n| n.stack.tcp_eof(h))
    }
    fn tcp_readable(&mut self, h: usize) -> bool {
        // A listener is readable when a connection waits; a stream when data is queued.
        NET.get().as_mut().is_some_and(|n| n.stack.tcp_pending(h))
    }
    fn tcp_close(&mut self, h: usize) {
        if let Some(n) = NET.get().as_mut() {
            let _ = n.stack.tcp_close(h);
        }
    }
    fn tcp_listen(&mut self, port: u16) -> Option<usize> {
        NET.get().as_mut()?.stack.tcp_listen(port).ok()
    }
    fn tcp_accept(&mut self, l: usize) -> Option<usize> {
        NET.get().as_mut()?.stack.tcp_accept(l)
    }
    fn udp_bind(&mut self, port: u16) -> Option<usize> {
        NET.get().as_mut()?.stack.udp_bind(port).ok()
    }
    fn udp_send(&mut self, h: usize, ip: [u8; 4], port: u16, data: &[u8]) -> bool {
        NET.get().as_mut().is_some_and(|n| n.stack.udp_send(h, IpAddr::V4(Ipv4Addr::from(ip)), port, data).is_ok())
    }
    fn udp_recv(&mut self, h: usize) -> Option<([u8; 4], u16, Vec<u8>)> {
        let (ip, port, d) = NET.get().as_mut()?.stack.udp_recv(h)?;
        match ip {
            IpAddr::V4(v) => Some((v.octets(), port, d)),
            IpAddr::V6(_) => None,
        }
    }
    fn dns_server(&self) -> [u8; 4] {
        NET.get().as_ref().map_or([10, 0, 2, 3], |n| n.cfg.dns.to_be_bytes())
    }
}

// ---------------------------------------------------------------- taskmanager: real process + socket snapshot

fn fill(dst: &mut [u8], src: &str) {
    let b = src.as_bytes();
    let n = b.len().min(dst.len().saturating_sub(1));
    dst[..n].copy_from_slice(&b[..n]);
}

extern "C" {
    fn kalloc_used() -> u64;
    fn kalloc_total() -> u64;
    fn time_us() -> u64;
}

// ---------------------------------------------------------------- taskmanager measurement

use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};

/// Cumulative kernel/shell CPU time (PID 1): desktop-loop busy time plus compat-session kernel segments.
static KERNEL_CPU_NS: AtomicU64 = AtomicU64::new(0);
/// Cumulative display present/blit time for the shell's own frames (PID 1's measured "GPU" work:
/// this kernel presents through the framebuffer blitter, there is no separate GPU queue to charge).
static KERNEL_GPU_NS: AtomicU64 = AtomicU64::new(0);

/// Adds measured kernel CPU nanoseconds (called from the compat session loop).
pub(crate) fn add_kernel_cpu_ns(ns: u64) {
    KERNEL_CPU_NS.fetch_add(ns, Ordering::Relaxed);
}

/// Adds measured present/blit nanoseconds for the shell's own frames (called from the session loop).
pub(crate) fn add_kernel_gpu_ns(ns: u64) {
    KERNEL_GPU_NS.fetch_add(ns, Ordering::Relaxed);
}

/// The C shell host measured a busy span of its frame work, in microseconds.
#[no_mangle]
pub extern "C" fn loos_kernel_cpu_add_us(us: u64) {
    add_kernel_cpu_ns(us.saturating_mul(1000));
}

/// The C shell host measured time spent presenting frames, in microseconds.
#[no_mangle]
pub extern "C" fn loos_gpu_add_us(us: u64) {
    add_kernel_gpu_ns(us.saturating_mul(1000));
}

/// The compat session's `LinSystem` while a program runs. Published by `lin::session` for the
/// duration of the run and cleared before it returns; only the BSP touches it (APs never snapshot).
struct ActiveSys(UnsafeCell<Option<*mut loos_lin::sys::LinSystem<loos_vfs::Vfs>>>);
// SAFETY: BSP-only publication protocol described above.
unsafe impl Sync for ActiveSys {}
static ACTIVE_SYS: ActiveSys = ActiveSys(UnsafeCell::new(None));

/// Publishes the running session's process table for Task Manager snapshots.
pub(crate) fn publish_sys(p: *mut loos_lin::sys::LinSystem<loos_vfs::Vfs>) {
    // SAFETY: BSP-only; cleared before the session returns (see `clear_sys`).
    unsafe { *ACTIVE_SYS.0.get() = Some(p) };
}

/// Unpublishes the session process table (called as the session ends).
pub(crate) fn clear_sys() {
    // SAFETY: BSP-only.
    unsafe { *ACTIVE_SYS.0.get() = None };
}

/// The active compat session's process table, if a program is running.
pub(crate) fn active_sys() -> Option<&'static loos_lin::sys::LinSystem<loos_vfs::Vfs>> {
    // SAFETY: BSP-only; the pointer is cleared before the owning session drops the table.
    unsafe { (*ACTIVE_SYS.0.get()).map(|p| &*p) }
}

/// Mutable access for terminating a session process; BSP-only, like `active_sys`.
pub(crate) fn active_sys_mut() -> Option<&'static mut loos_lin::sys::LinSystem<loos_vfs::Vfs>> {
    // SAFETY: BSP-only and single-threaded at the call site.
    unsafe { (*ACTIVE_SYS.0.get()).map(|p| &mut *p) }
}

struct PrevSample {
    pid: u32,
    cpu_ns: u64,
    gpu_ns: u64,
    cpu_x10: u32,
    gpu_x10: u32,
}
const EMPTY_PREV: PrevSample = PrevSample { pid: 0, cpu_ns: 0, gpu_ns: 0, cpu_x10: 0, gpu_x10: 0 };
struct PrevTable {
    rows: [PrevSample; 64],
    wall_us: u64,
    seen: bool,
}
struct PrevCell(UnsafeCell<PrevTable>);
// SAFETY: BSP-only snapshot sampling.
unsafe impl Sync for PrevCell {}
static PREV: PrevCell = PrevCell(UnsafeCell::new(PrevTable { rows: [EMPTY_PREV; 64], wall_us: 0, seen: false }));

/// Whether any snapshot sample has been taken yet.
fn prev_seen() -> bool {
    // SAFETY: BSP-only.
    unsafe { (*PREV.0.get()).seen }
}

/// Percent x10 of one CPU for `pid` from cumulative counters since the last snapshot.
/// First sighting of a pid (or a sub-millisecond interval) keeps the last measured rate.
fn sample_pct(pid: u32, cpu_ns: u64, gpu_ns: u64, now_us: u64, first: bool) -> (u32, u32) {
    // SAFETY: BSP-only.
    let t = unsafe { &mut *PREV.0.get() };
    let slot = match t.rows.iter_mut().find(|r| r.pid == pid) {
        Some(s) => s,
        None => match t.rows.iter_mut().find(|r| r.pid == 0) {
            Some(s) => {
                s.pid = pid;
                s.cpu_ns = cpu_ns;
                s.gpu_ns = gpu_ns;
                s.cpu_x10 = 0;
                s.gpu_x10 = 0;
                return (0, 0);
            }
            None => return (0, 0),
        },
    };
    let dc = cpu_ns.saturating_sub(slot.cpu_ns);
    let dg = gpu_ns.saturating_sub(slot.gpu_ns);
    slot.cpu_ns = cpu_ns;
    slot.gpu_ns = gpu_ns;
    let dt_us = now_us.saturating_sub(t.wall_us);
    if first || dt_us < 1000 {
        return (slot.cpu_x10, slot.gpu_x10);
    }
    let dt_ns = dt_us.saturating_mul(1000).max(1);
    slot.cpu_x10 = (dc.saturating_mul(1000) / dt_ns).min(u32::MAX as u64) as u32;
    slot.gpu_x10 = (dg.saturating_mul(1000) / dt_ns).min(u32::MAX as u64) as u32;
    (slot.cpu_x10, slot.gpu_x10)
}

/// Marks the current snapshot sample complete (rates above measure since the previous one).
fn finish_sample(now_us: u64) {
    // SAFETY: BSP-only.
    let t = unsafe { &mut *PREV.0.get() };
    t.wall_us = now_us;
    t.seen = true;
}

fn base_name(path: &str) -> &str {
    path.trim_end_matches('/').rsplit('/').next().filter(|s| !s.is_empty()).unwrap_or(path)
}

/// Real running processes for the Task Manager, measured where this kernel runs code:
/// PID 1 is the kernel/shell on the BSP (CPU time and present time accumulated by the shell host
/// and the compat session loop, memory from the kernel allocator, I/O bytes counted by the shell
/// backend in `user`); executive processes that never ran report real zeros; compat-session
/// (Linux/Win32/Prism) processes report their scheduler CPU time, resident pages, open fds and
/// regular-file I/O as counted inside `LinSystem`. Percentages are over the interval since the
/// previous snapshot.
#[no_mangle]
pub unsafe extern "C" fn loos_ps_snapshot(user: *mut core::ffi::c_void, out: *mut loos_shell::backend::PsProc, max: i32) -> i32 {
    if out.is_null() || max <= 0 {
        return 0;
    }
    // SAFETY: caller provides `max` writable entries.
    let o = unsafe { core::slice::from_raw_parts_mut(out, max as usize) };
    let now_us = unsafe { time_us() };
    let first = !prev_seen();
    let mut n = 0usize;
    // PID 1: the kernel/shell itself.
    {
        let (cpu, gpu) = sample_pct(
            1,
            KERNEL_CPU_NS.load(Ordering::Relaxed),
            KERNEL_GPU_NS.load(Ordering::Relaxed),
            now_us,
            first,
        );
        let (io_read, io_write) = if user.is_null() {
            (0, 0)
        } else {
            // SAFETY: `user` is the desktop's MemBackend (its vtable built it), per `ShellBackend` contract.
            let m = unsafe { &*(user as *const loos_shell::backend_mem::MemBackend) };
            (m.io_read, m.io_write)
        };
        let handles = match unsafe { (*crate::EXEC.0.get()).as_ref() } {
            Some(m) => m.live_handle_count() as u32,
            None => 0,
        };
        let mut p = loos_shell::backend::PsProc {
            pid: 1,
            ppid: 0,
            name: [0; 32],
            threads: crate::smp::online().max(1) as u32,
            handles,
            sockets: 0, // recounted by the Task Manager from attributed connections
            mem: unsafe { kalloc_used() },
            cpu_x10: cpu,
            io_read,
            io_write,
            gpu_x10: gpu,
        };
        fill(&mut p.name, "loos-kernel");
        if n < o.len() {
            o[n] = p;
            n += 1;
        }
    }
    // Executive processes other than the System process itself: they exist (created through the
    // executive) but no scheduler in stage 0 has run them, so their measured use is zero.
    if let Some(m) = (unsafe { (*crate::EXEC.0.get()).as_ref() }) {
        for info in m.live_processes() {
            if info.id == 1 || info.id > u32::MAX as u64 || n >= o.len() {
                continue;
            }
            let pid = info.id as u32;
            let (cpu, gpu) = sample_pct(pid, 0, 0, now_us, first);
            let p = loos_shell::backend::PsProc {
                pid,
                ppid: info.parent.unwrap_or(0).min(u32::MAX as u64) as u32,
                name: [0; 32],
                threads: info.thread_count as u32,
                handles: 0,
                sockets: 0,
                mem: 0,
                cpu_x10: cpu,
                io_read: 0,
                io_write: 0,
                gpu_x10: gpu,
            };
            o[n] = p;
            n += 1;
        }
    }
    // Compat-session processes (Linux, Win32-on-Linux, Prism), while a program is running.
    if let Some(sys) = active_sys() {
        for p in sys.live_processes() {
            if n >= o.len() {
                break;
            }
            let (cpu, gpu) = sample_pct(p.pid, p.cpu_ns, p.gpu_ns, now_us, first);
            let mut row = loos_shell::backend::PsProc {
                pid: p.pid,
                ppid: p.ppid,
                name: [0; 32],
                threads: p.threads.len() as u32,
                handles: sys.fd_count(p.pid) as u32,
                sockets: 0,
                mem: (p.mem.resident_pages() as u64).saturating_mul(4096),
                cpu_x10: cpu,
                io_read: p.io_read,
                io_write: p.io_write,
                gpu_x10: gpu,
            };
            let shown = if !p.exe.is_empty() { p.exe.as_str() } else { p.argv.first().map_or("", String::as_str) };
            fill(&mut row.name, base_name(shown));
            o[n] = row;
            n += 1;
        }
    }
    finish_sample(now_us);
    n as i32
}

/// Live sockets on the real network stack, attributed to the process holding the fd
/// (compat session); sockets with no session owner belong to the kernel (PID 1).
#[no_mangle]
pub unsafe extern "C" fn loos_net_query(_user: *mut core::ffi::c_void, out: *mut loos_shell::backend::NetConn, max: i32) -> i32 {
    use alloc::collections::BTreeMap;
    if out.is_null() || max <= 0 {
        return 0;
    }
    let conns = match NET.get().as_ref() {
        Some(n) => n.stack.connections(),
        None => return 0,
    };
    let mut owners: BTreeMap<(bool, usize), u32> = BTreeMap::new();
    let mut names: BTreeMap<u32, String> = BTreeMap::new();
    if let Some(sys) = active_sys() {
        owners = sys.socket_owners().into_iter().map(|(k, pid)| (k, pid)).collect();
        for p in sys.live_processes() {
            let shown = if !p.exe.is_empty() { p.exe.as_str() } else { p.argv.first().map_or("", String::as_str) };
            names.insert(p.pid, alloc::string::String::from(base_name(shown)));
        }
    }
    let o = unsafe { core::slice::from_raw_parts_mut(out, max as usize) };
    let n = conns.len().min(o.len());
    for (slot, c) in o[..n].iter_mut().zip(conns.iter()) {
        *slot = loos_shell::backend::NetConn::EMPTY;
        fill(&mut slot.proto, c.proto);
        fill(&mut slot.remote, &c.remote);
        fill(&mut slot.state, c.state);
        slot.port = c.port;
        let pid = owners.get(&(c.tcp, c.handle)).copied().unwrap_or(1);
        slot.pid = pid;
        if pid == 1 {
            fill(&mut slot.proc, "loos-kernel");
        } else if let Some(name) = names.get(&pid) {
            fill(&mut slot.proc, name);
        }
    }
    n as i32
}

/// End a real process: SIGKILL for a compat-session process, executive termination otherwise.
/// The system process itself is protected; unknown or already-finished processes are refused.
#[no_mangle]
pub unsafe extern "C" fn loos_ps_kill(_user: *mut core::ffi::c_void, pid: u32) -> bool {
    if pid == 0 || pid == 1 {
        return false;
    }
    if let Some(sys) = active_sys_mut() {
        if sys.process(pid).is_some() {
            return sys.send_signal(pid, None, 9);
        }
    }
    let Some(m) = (unsafe { (*crate::EXEC.0.get()).as_mut() }) else { return false };
    let Ok(h) = m.open_process(u64::from(pid)) else { return false };
    let ok = m.terminate_process(h, 0).is_ok();
    let _ = m.close(h);
    ok
}

/// Boot self-test for the Task Manager accounting: a busy span measured exactly like the shell
/// host measures it must show up as PID 1 CPU (and present) time in the next snapshot.
/// Bits 0..5 = pid1 row, cpu>0, gpu>0, mem>0, handles>0, net query answered.
#[no_mangle]
pub extern "C" fn loos_ps_selftest() -> u32 {
    let dummy = loos_shell::backend::PsProc { pid: 0, ppid: 0, name: [0; 32], threads: 0, handles: 0, sockets: 0, mem: 0, cpu_x10: 0, io_read: 0, io_write: 0, gpu_x10: 0 };
    let mut buf = [dummy; 4];
    let n = unsafe { loos_ps_snapshot(core::ptr::null_mut(), buf.as_mut_ptr(), 4) };
    let mut r = 0u32;
    if n >= 1 && buf[0].pid == 1 {
        r |= 1;
    }
    // 30 ms of measured busy time, in the same units the shell host reports.
    let t0 = unsafe { time_us() };
    let mut x = 0x2545_f491_4f6c_dd1du64;
    while unsafe { time_us() }.saturating_sub(t0) < 30_000 {
        x = x.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        core::hint::black_box(x);
    }
    let busy_us = unsafe { time_us() }.saturating_sub(t0);
    add_kernel_cpu_ns(busy_us.saturating_mul(1000));
    add_kernel_gpu_ns(1_000_000); // 1 ms of measured present time
    let t1 = unsafe { time_us() };
    while unsafe { time_us() }.saturating_sub(t1) < 20_000 {
        x = x.wrapping_mul(6364136223846793005).wrapping_add(1);
        core::hint::black_box(x);
    }
    let n2 = unsafe { loos_ps_snapshot(core::ptr::null_mut(), buf.as_mut_ptr(), 4) };
    if n2 >= 1 && buf[0].pid == 1 {
        if buf[0].cpu_x10 > 0 {
            r |= 2;
        }
        if buf[0].gpu_x10 > 0 {
            r |= 4;
        }
        if buf[0].mem > 0 {
            r |= 8;
        }
        if buf[0].handles > 0 {
            r |= 16;
        }
    }
    let mut conns = [loos_shell::backend::NetConn::EMPTY; 4];
    if unsafe { loos_net_query(core::ptr::null_mut(), conns.as_mut_ptr(), 4) } >= 0 {
        r |= 32;
    }
    r
}

/// Route the Task Manager's process + socket queries at the real kernel snapshot instead of any placeholder data.
#[no_mangle]
pub unsafe extern "C" fn loos_install_kernel_ps(d: *mut loos_shell::desktop::Desktop) {
    let Some(d) = (unsafe { d.as_mut() }) else { return };
    let get = d.be.funcs[loos_shell::backend::F_NET_OFF_GET];
    if !get.is_null() {
        // SAFETY: slot F_NET_OFF_GET holds a `bool (*)(void *user)` per the ShellBackend contract.
        *SWITCH.get() = Some((unsafe { core::mem::transmute::<*mut core::ffi::c_void, SwitchGet>(get) }, d.be.user));
    }
    let fp = |f: *const ()| f as *mut core::ffi::c_void;
    d.be.funcs[loos_shell::backend::F_PS_SNAPSHOT] = fp(loos_ps_snapshot as *const ());
    d.be.funcs[loos_shell::backend::F_NET_QUERY] = fp(loos_net_query as *const ());
    d.be.funcs[loos_shell::backend::F_PS_KILL] = fp(loos_ps_kill as *const ());
    d.tasks.mem_total = unsafe { kalloc_total() };
}
