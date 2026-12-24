//! The GPU device, against a host that keeps textures as plain memory.
mod common;
use common::*;
use loos_lin::sys::{GpuInfo, LinGpu};
use loos_lin::mem::DevicePage;
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::rc::Rc;

/// What arrived, and fences not reported yet.
#[derive(Default)]
struct Host {
    log: Vec<(u32, u32, Vec<u32>)>,
    /// Backing pages by resource, and what each shows after a "draw".
    pages: BTreeMap<u32, Vec<(u64, u32)>>,
    color: BTreeMap<u32, u32>,
    fences: Vec<u64>,
    hold: bool,
}
struct Fake(Rc<RefCell<Host>>);
impl LinGpu for Fake {
    fn info(&self) -> GpuInfo {
        GpuInfo { blob: true, contexts: true, capsets: vec![(2, 2, vec![7; 100])], window: None }
    }
    fn send(&mut self, m: &[u8], data: &[u8], fence: Option<u64>) -> bool {
        let h = &mut *self.0.borrow_mut();
        let w: Vec<u32> = m.chunks(4).map(|c| u32::from_le_bytes(c.try_into().unwrap())).collect();
        let (kind, ctx, body) = (w[0], w[4], w[6..].to_vec());
        match kind {
            0x106 => drop(h.pages.insert(body[0], data.chunks(16).map(|e| (u64::from_le_bytes(e[..8].try_into().unwrap()), u32::from_le_bytes(e[8..12].try_into().unwrap()))).collect())),
            // A "command stream" is (resource, colour): the host paints the resource.
            0x207 if data.len() == 8 => drop(h.color.insert(u32::from_le_bytes(data[..4].try_into().unwrap()), u32::from_le_bytes(data[4..].try_into().unwrap()))),
            0x206 => {
                let (x, y, n, rows, off, res, stride) = (body[0], body[1], body[3], body[4], body[6], body[8], body[10]);
                assert_eq!(off, y * stride + x * 4);
                let flat: Vec<u64> = h.pages[&res].iter().flat_map(|(a, l)| (0..u64::from(*l) / 4096).map(move |i| a + i * 4096)).collect();
                for i in (0..rows).flat_map(|r| (0..n).map(move |c| (off + r * stride + c * 4) as usize)) {
                    // SAFETY: a page of the buffer object, which lives while the resource does.
                    unsafe { *((flat[i / 4096] as usize + i % 4096) as *mut u32) = h.color[&res] };
                }
            }
            0x102 => drop(h.pages.remove(&body[0])),
            _ => {}
        }
        h.log.push((kind, ctx, body));
        h.fences.extend(fence);
        true
    }
    fn ask(&mut self, _: &[u8], _: &mut [u8]) -> Option<u32> {
        None
    }
    fn finished(&mut self) -> Vec<u64> {
        let h = &mut *self.0.borrow_mut();
        if h.hold { Vec::new() } else { std::mem::take(&mut h.fences) }
    }
    fn window_pages(&mut self, _: u64, _: usize) -> Vec<DevicePage> {
        Vec::new()
    }
}

const RDWR: u64 = 2;
fn ioctl(nr: u32, size: u32) -> u64 {
    u64::from(3 << 30 | size << 16 | 0x6400 | nr)
}

struct Gl {
    sys: Sysx,
    t: u32,
    fd: u64,
    at: u64,
}
type Sysx = loos_lin::sys::LinSystem<loos_lin::fs::MemFs>;
impl Gl {
    fn new() -> (Self, Rc<RefCell<Host>>) {
        let host = Rc::<RefCell<Host>>::default();
        let mut sys = new_sys();
        sys.attach_gpu(Fake(host.clone()));
        let t = spawn_nop(&mut sys);
        let name = put(&mut sys, t, "/dev/dri/renderD128");
        let fd = sc(&mut sys, t, 257, &[-100i64 as u64, name, RDWR]) as u64;
        let at = put(&mut sys, t, &"\0".repeat(4096));
        (Gl { sys, t, fd, at }, host)
    }
    /// Calls ioctl `nr` with these words and returns what it answered and left there.
    fn call(&mut self, nr: u32, words: &[u32]) -> (i64, Vec<u32>) {
        for (i, w) in words.iter().enumerate() {
            self.sys.process_mut(self.t).unwrap().mem.write_u32(self.at + i as u64 * 4, *w).unwrap();
        }
        let r = sc(&mut self.sys, self.t, 16, &[self.fd, ioctl(nr, words.len() as u32 * 4), self.at]);
        (r, self.words(self.at, words.len()))
    }
    fn words(&mut self, at: u64, n: usize) -> Vec<u32> {
        let m = &mut self.sys.process_mut(self.t).unwrap().mem;
        (0..n as u64).map(|i| m.read_u32(at + i * 4).unwrap()).collect()
    }
    /// A 64x64 picture: its handle and the host's number.
    fn picture(&mut self) -> (u32, u32) {
        let (r, v) = self.call(0x44, &[2, 1, 10, 64, 64, 1, 1, 0, 0, 0, 0, 0, 64 * 64 * 4, 256]);
        assert_eq!(r, 0);
        (v[10], v[11])
    }
    /// Paints it; the work takes the fence.
    fn paint(&mut self, (h, res): (u32, u32), color: u32, flags: u32) -> Vec<u32> {
        let extra = self.at + 2048;
        for (i, w) in [res, color, h].iter().enumerate() {
            self.sys.process_mut(self.t).unwrap().mem.write_u32(extra + i as u64 * 4, *w).unwrap();
        }
        let (lo, list) = (extra as u32, extra as u32 + 8);
        let hi = (extra >> 32) as u32;
        let (r, v) = self.call(0x42, &[flags, 8, lo, hi, list, hi, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        assert_eq!(r, 0);
        v
    }
}

#[test]
fn mesa_finds_the_driver_and_its_capabilities() {
    let (mut g, _) = Gl::new();
    let (name, at) = (g.at + 1024, g.at);
    let (lo, hi) = (name as u32, (name >> 32) as u32);
    let (r, v) = g.call(0, &[0, 0, 0, 0, 64, 0, lo, hi, 0, 0, 0, 0, 0, 0, 0, 0]);
    assert_eq!((r, &v[..3], v[4]), (0, &[0, 1, 0][..], 10));
    assert_eq!(g.sys.process_mut(g.t).unwrap().mem.read_vec(name, 10).unwrap(), b"virtio_gpu");
    let (r, _) = g.call(0x49, &[2, 1, lo, hi, 100, 0]);
    assert_eq!((r, g.words(name, 1)), (0, vec![0x0707_0707]));
    assert_eq!(g.call(0x49, &[4, 0, lo, hi, 100, 0]).0, -22, "a command set the host does not speak");
    assert_eq!((g.call(0x43, &[7, 0, lo, hi]).0, g.words(name, 1)), (0, vec![1 << 2]));
    // what libdrm reads about the device
    let path = put(&mut g.sys, g.t, "/sys/dev/char/226:128/device/subsystem");
    assert_eq!(sc(&mut g.sys, g.t, 89, &[path, at, 100]), 12);
    assert_eq!(g.sys.process_mut(g.t).unwrap().mem.read_vec(at, 12).unwrap(), b"/sys/bus/pci");
}

#[test]
fn work_has_fences_and_memory_waits_for_the_host() {
    let (mut g, host) = Gl::new();
    let pic = g.picture();
    // The program sees the pages the host has.
    let (_, v) = g.call(0x41, &[0, 0, pic.0, 0]);
    let map = sc(&mut g.sys, g.t, 9, &[0, 64 * 64 * 4, 3, 1, g.fd, u64::from(v[1]) << 32 | u64::from(v[0])]);
    assert!(map > 0, "mmap: {map}");
    host.borrow_mut().hold = true;
    let v = g.paint(pic, 0xff12_3456, 2);
    let sync = v[7];
    assert!(sync > 2, "a fence descriptor: {sync}");
    assert_eq!(g.call(0x48, &[pic.0, 1]).0, -16, "busy");
    host.borrow_mut().hold = false;
    let (r, _) = g.call(0x46, &[pic.0, 0, 0, 0, 64, 64, 1, 0, 0, 256, 0]);
    assert_eq!((r, g.call(0x48, &[pic.0, 0]).0), (0, 0));
    assert_eq!(g.words(map as u64 + 64 * 64 * 4 - 4, 1), [0xff12_3456]);
    // Closed, it is still mapped and still the program's; the host lets go of it with the last use.
    assert_eq!(g.call(9, &[pic.0, 0]).0, 0);
    g.call(0x43, &[1, 0, g.at as u32 + 64, (g.at >> 32) as u32]);
    assert!(host.borrow().log.iter().any(|l| l.0 == 0x102 && l.2[0] == pic.1));
    assert_eq!(g.words(map as u64, 1), [0xff12_3456]);
    assert_eq!(g.call(0x48, &[pic.0, 0]).0, -2);
}

#[test]
fn a_buffer_is_the_same_through_a_descriptor() {
    let (mut g, host) = Gl::new();
    let pic = g.picture();
    let (r, v) = g.call(0x2d, &[pic.0, 0, 0]);
    assert_eq!(r, 0);
    assert_eq!(g.call(0x2e, &[0, 0, v[2]]).1[0], pic.0, "the same device has the same handle");
    assert_eq!(sc(&mut g.sys, g.t, 8, &[u64::from(v[2]), 0, 2]), 64 * 64 * 4, "lseek tells the size");
    let name = put(&mut g.sys, g.t, "/dev/dri/renderD128");
    g.fd = sc(&mut g.sys, g.t, 257, &[-100i64 as u64, name, RDWR]) as u64;
    let (r, other) = g.call(0x2e, &[0, 0, v[2]]);
    assert_eq!(r, 0);
    assert_eq!(g.call(0x45, &[other[0], 0, 0, 0]).1[1], pic.1, "another one has its own for the same resource");
    let ctx = host.borrow().log.iter().filter(|l| l.0 == 0x200).map(|l| l.1).collect::<Vec<_>>();
    assert_eq!(ctx, [1, 2]);
    assert_eq!(host.borrow().log.iter().filter(|l| l.0 == 0x202 && l.2[0] == pic.1).map(|l| l.1).collect::<Vec<_>>(), ctx);
}
