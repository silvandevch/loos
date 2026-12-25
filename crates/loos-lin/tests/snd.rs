//! The sound card as `libasound` uses it, against a card that is asked for frames by hand.
mod common;
use common::*;

type Sysx = loos_lin::sys::LinSystem<loos_lin::fs::MemFs>;
const HW_REFINE: u64 = 0xc260_4110;
const HW_PARAMS: u64 = 0xc260_4111;
const SW_PARAMS: u64 = 0xc088_4113;
const SYNC_PTR: u64 = 0xc088_4123;
const DELAY: u64 = 0x8008_4121;
const WRITEI: u64 = 0x4018_4150;
const PREPARE: u64 = 0x4140;
const START: u64 = 0x4142;
const DRAIN: u64 = 0x4144;

struct Snd {
    sys: Sysx,
    t: u32,
    fd: u64,
    at: u64,
    /// The next calls do not return at once.
    waits: bool,
}
fn open(sys: &mut Sysx, t: u32, path: &str, flags: u64) -> i64 {
    let name = put(sys, t, path);
    sc(sys, t, 257, &[-100i64 as u64, name, flags])
}
impl Snd {
    fn new(flags: u64) -> Self {
        let mut sys = new_sys();
        let t = spawn_nop(&mut sys);
        assert_eq!(open(&mut sys, t, "/dev/snd/pcmC0D0p", 2), -2, "no card, no device");
        sys.attach_sound(2048);
        let fd = open(&mut sys, t, "/dev/snd/pcmC0D0p", 2 | flags) as u64;
        let at = put(&mut sys, t, &"\0".repeat(32768));
        Snd { sys, t, fd, at, waits: false }
    }
    fn io(&mut self, nr: u64, arg: u64) -> i64 {
        if self.waits {
            assert_eq!(self.sys.syscall(self.t, 16, [self.fd, nr, arg, 0, 0, 0]), loos_lin::sys::Sys::Blocked);
            return 0;
        }
        sc(&mut self.sys, self.t, 16, &[self.fd, nr, arg])
    }
    fn w32(&mut self, off: u64, v: u32) {
        self.sys.process_mut(self.t).unwrap().mem.write_u32(self.at + off, v).unwrap();
    }
    fn w64(&mut self, off: u64, v: u64) {
        self.sys.process_mut(self.t).unwrap().mem.write_u64(self.at + off, v).unwrap();
    }
    fn r32(&mut self, off: u64) -> u32 {
        self.sys.process_mut(self.t).unwrap().mem.read_u32(self.at + off).unwrap()
    }
    fn r64(&mut self, off: u64) -> u64 {
        self.sys.process_mut(self.t).unwrap().mem.read_u64(self.at + off).unwrap()
    }
    /// What `snd_pcm_hw_params_any` starts with: everything.
    fn any(&mut self) {
        for i in 0..24 {
            self.w32(4 + i * 4, u32::MAX);
        }
        for i in 0..12 {
            (self.w32(260 + i * 12, 0), self.w32(264 + i * 12, u32::MAX), self.w32(268 + i * 12, 0));
        }
    }
    fn interval(&mut self, i: u64) -> (u32, u32, u32) {
        (self.r32(260 + i * 12), self.r32(264 + i * 12), self.r32(268 + i * 12))
    }
    /// 10 ms periods, 40 ms of buffer; starts with a full buffer.
    fn ready() -> Self {
        let mut s = Snd::new(0);
        s.any();
        (s.w32(260 + 5 * 12, 480), s.w32(264 + 5 * 12, 480));
        (s.w32(260 + 9 * 12, 1920), s.w32(264 + 9 * 12, 1920));
        assert_eq!(s.io(HW_PARAMS, s.at), 0);
        (0..17).for_each(|i| s.w64(i * 8, 0));
        (s.w64(16, 480), s.w64(32, 1920), s.w64(40, 1920));
        assert_eq!((s.io(SW_PARAMS, s.at), s.io(PREPARE, 0)), (0, 0));
        s
    }
    /// Writes `n` frames of this value.
    fn write(&mut self, n: u64, v: i16) -> i64 {
        let data = vec![v.to_le_bytes(); n as usize * 2].concat();
        self.sys.process_mut(self.t).unwrap().mem.write(self.at + 4096, &data).unwrap();
        (self.w64(1024, 0), self.w64(1032, self.at + 4096), self.w64(1040, n));
        self.io(WRITEI, self.at + 1024)
    }
    fn play(&mut self, n: usize) -> Vec<i32> {
        let mut out = vec![0; n * 2];
        self.sys.play(&mut out);
        out
    }
}

#[test]
fn a_program_finds_the_card_and_what_it_can_do() {
    let mut s = Snd::new(0);
    let ctl = open(&mut s.sys, s.t, "/dev/snd/controlC0", 0) as u64;
    s.w32(0, u32::MAX);
    assert_eq!((sc(&mut s.sys, s.t, 16, &[ctl, 0x8004_5530, s.at]), s.r32(0)), (0, 0));
    assert_eq!((sc(&mut s.sys, s.t, 16, &[ctl, 0x8004_5530, s.at]), s.r32(0)), (0, u32::MAX), "one device");
    (0..17).for_each(|i| s.w64(i * 8, 0));
    assert_eq!((s.io(SYNC_PTR, s.at), s.r32(8), s.io(PREPARE, 0)), (0, 0, -77), "libasound looks at the state first");
    s.any();
    assert_eq!(s.io(HW_REFINE, s.at), 0);
    assert_eq!([0, 2, 3].map(|i| s.interval(i)), [(16, 16, 4), (2, 2, 4), (48_000, 48_000, 4)]);
    let ((p0, p1, _), (n0, _, _), (b0, b1, _)) = (s.interval(5), s.interval(7), s.interval(9));
    assert_eq!((p0, p1, n0, b0, b1), (240, 16_384, 2, 1_920, 65_536));
    assert_eq!(s.interval(4), (5_000, 341_334, 2), "240 frames are 5 ms, 16384 are not a whole number of them");
    // 10 ms periods and at least 50 ms: the card settles on the first, and as much buffer as there is.
    s.any();
    (s.w32(260 + 4 * 12, 10_000), s.w32(264 + 4 * 12, 10_000));
    (s.w32(260 + 8 * 12, 50_000), s.w32(264 + 8 * 12, 100_000));
    assert_eq!(s.io(HW_PARAMS, s.at), 0);
    assert_eq!((s.interval(5), s.interval(9).0, s.interval(7).0), ((480, 480, 4), 4_800, 10));
    // Other formats are left to libasound.
    s.any();
    (s.w32(36, 1 << 10), s.w32(40, 0));
    assert_eq!(s.io(HW_REFINE, s.at), -22);
    s.any();
    (s.w32(260 + 3 * 12, 44_100), s.w32(264 + 3 * 12, 44_100));
    assert_eq!(s.io(HW_REFINE, s.at), -22);
}

#[test]
fn what_is_written_is_played_once_and_in_order() {
    let mut s = Snd::ready();
    assert_eq!(s.write(960, 100), 0);
    assert!(s.sys.sound_ready().is_none(), "starts with a full buffer");
    assert_eq!(s.write(960, 200), 0);
    assert!(s.sys.sound_ready().is_some());
    assert_eq!((s.io(DELAY, s.at), s.r64(0)), (0, 1920 + 2048));
    let out = s.play(1200);
    assert!(out[..1920].iter().all(|v| *v == 100) && out[1920..].iter().all(|v| *v == 200));
    assert_eq!((s.write(1200, 300), s.r64(1024)), (0, 1200), "over the end of the buffer");
    let out = s.play(1000);
    assert!(out[..1440].iter().all(|v| *v == 200) && out[1440..].iter().all(|v| *v == 300));
    // Too late: the rest is played, then the program is told.
    let out = s.play(1000);
    assert_eq!((out[1839], out[1840], s.sys.sound_ready().is_some()), (300, 0, false));
    assert_eq!(s.write(100, 1), -32);
    assert_eq!((s.io(PREPARE, 0), s.write(100, 1), s.io(START, 0)), (0, 0, 0));
}

#[test]
fn a_writer_waits_for_room_and_the_card_wakes_it() {
    let mut s = Snd::ready();
    s.write(1920, 5);
    s.waits = true;
    s.write(1000, 6);
    s.waits = false;
    assert!(!s.sys.may_run(s.t));
    s.play(480);
    assert!(!s.sys.may_run(s.t), "480 of 1000 have room");
    s.play(480);
    assert!(!s.sys.may_run(s.t));
    s.play(480);
    assert!(s.sys.may_run(s.t));
    assert_eq!(s.r64(1024), 1000);
    assert_eq!(s.play(480)[..], [5; 960]);
    assert_eq!(s.play(480)[..], [6; 960]);
    // Drained: it waits until the last frame.
    s.waits = true;
    s.io(DRAIN, 0);
    assert!(!s.sys.may_run(s.t));
    let out = s.play(960);
    assert_eq!(out.iter().filter(|v| **v == 6).count(), 520 * 2);
    assert!(s.sys.may_run(s.t) && s.sys.sound_ready().is_none());
}

#[test]
fn streams_are_added_up_and_mapped_buffers_work() {
    let mut s = Snd::ready();
    s.w32(0, 1);
    assert_eq!((s.io(0x8018_4132, s.at), s.r64(8), s.r32(16), s.r32(20)), (0, 0, 16, 32), "where the right channel is");
    let map = sc(&mut s.sys, s.t, 9, &[0, 1920 * 4, 3, 1, s.fd, 0]);
    assert!(map > 0, "{map}");
    assert!(sc(&mut s.sys, s.t, 9, &[0, 4096, 1, 1, s.fd, 0x8200_0000]) < 0, "positions come through SYNC_PTR");
    let half = vec![7i16.to_le_bytes(); 1920].concat();
    s.sys.process_mut(s.t).unwrap().mem.write(map as u64, &half).unwrap();
    (0..17).for_each(|i| s.w64(i * 8, 0));
    (s.w64(72, 960), s.w64(80, 480));
    assert_eq!((s.io(SYNC_PTR, s.at), s.io(START, 0)), (0, 0));
    // A second one, by another opening of the device.
    let first = s.fd;
    s.fd = open(&mut s.sys, s.t, "/dev/snd/pcmC0D0p", 2) as u64;
    s.any();
    assert_eq!((s.io(HW_PARAMS, s.at), s.io(PREPARE, 0), s.write(480, 30)), (0, 0, 0));
    assert_eq!(s.play(480)[..], [37; 960]);
    assert_eq!(s.play(240)[..], [7; 480]);
    s.fd = first;
    (s.w32(0, 1 | 2 | 4), s.w64(72, 0));
    assert_eq!(s.io(SYNC_PTR, s.at), 0);
    assert_eq!((s.r32(8), s.r64(16), s.r64(72)), (3, 720, 960), "running; played; written");
    sc(&mut s.sys, s.t, 3, &[first]);
    assert!(s.sys.sound_ready().is_none(), "closed is over");
}

#[test]
fn a_program_that_was_held_up_can_catch_up() {
    let mut s = Snd::ready();
    assert_eq!((s.sys.sound_ready(), s.write(1920, 7)), (None, 0));
    assert_eq!(s.sys.sound_ready(), Some(1920));
    // The card takes everything there is: no trouble yet, and nothing more is asked for.
    assert!(s.play(1920).iter().all(|v| *v == 7));
    assert_eq!((s.sys.sound_ready(), s.write(480, 8)), (Some(0), 0));
    assert_eq!((s.play(480)[0], s.sys.sound_ready()), (8, Some(0)));
    // The card has nothing left either: now it is an underrun.
    assert_eq!((s.play(480)[0], s.sys.sound_ready(), s.write(480, 9)), (0, None, -32));
}
