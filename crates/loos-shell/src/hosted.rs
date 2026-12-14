//! Windows of programs that run outside the shell (Linux, Windows via Wine, macOS via Prism): the compat session
//! hands the shell each window's pixels and gets back what the user did to it, so those windows live on the same
//! desktop as everything else (taskbar, Alt+Tab, snap, Start). The program draws its own decorations (client-side,
//! as Wayland toolkits do), so hosted windows have no shell chrome; the shell still moves, snaps and maximizes them
//! and tells the program the size it should draw at ([`HostEvent::Resize`]).
//!
//! Coordinates are device pixels, the same as the program's buffers.
#![allow(missing_docs)]

use crate::compositor::{ev, ShellEvent, WF_NOCHROME, WF_NOFOCUS, WF_NOTASKBAR, WF_OPAQUE};
use crate::desktop::Desktop;
use crate::draw::Rect;
use alloc::boxed::Box;
use alloc::collections::VecDeque;
use alloc::vec::Vec;

/// Window owner tag of hosted windows (the built-in apps use small numbers).
pub const OWNER_HOSTED: u32 = 0x484f_5354;

/// What happened to a hosted window, in the program's terms.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HostEvent {
    /// Pointer at (x, y) inside the window.
    Motion { x: i32, y: i32 },
    /// Linux evdev button (`BTN_LEFT` 0x110, `BTN_RIGHT` 0x111, `BTN_MIDDLE` 0x112) at (x, y).
    Button { x: i32, y: i32, code: u32, down: bool },
    /// Linux evdev key code.
    Key { code: u32, down: bool },
    /// The window got (true) or lost (false) the keyboard focus.
    Focus(bool),
    /// The shell gave the window this size (snap, maximize, restore): the program should draw at it.
    Resize { w: i32, h: i32 },
    /// The user asked to close the window (taskbar, Alt+F4).
    Close,
}

pub struct Hosted {
    pub win: i32,
    /// Client pixels (`w * h`), owned here and shown by the compositor.
    px: Vec<u32>,
    w: i32,
    h: i32,
    /// Keys go straight here (the compositor's queue only knows shell key codes).
    keys: VecDeque<HostEvent>,
}

impl Desktop {
    fn hosted_list(&mut self) -> &mut Vec<Hosted> {
        self.hosted.get_or_insert_with(|| Box::new(Vec::new()))
    }

    fn hosted_get(&mut self, win: i32) -> Option<&mut Hosted> {
        self.hosted.as_mut()?.iter_mut().find(|h| h.win == win)
    }

    /// True when `win` is a hosted window.
    pub fn is_hosted(&self, win: i32) -> bool {
        self.hosted.as_ref().is_some_and(|l| l.iter().any(|h| h.win == win))
    }

    /// Opens a window for a program's `w x h` surface. Top-level windows get a taskbar button and the focus; popups
    /// (menus, tooltips) appear at (x, y) without either. Returns the window id, 0 when the window table is full.
    pub fn host_open(&mut self, title: &[u8], w: i32, h: i32, toplevel: bool, at: Option<(i32, i32)>) -> i32 {
        let (w, h) = (w.max(1), h.max(1));
        let wa = self.comp.work_area;
        let n = self.hosted.as_ref().map_or(0, |l| l.len()) as i32;
        let (x, y) = at.unwrap_or_else(|| {
            // Cascade inside the work area, keeping as much of the window visible as fits.
            let x = wa.x + 40 + 24 * (n % 8);
            let y = wa.y + 40 + 24 * (n % 8);
            ((x.min(wa.x + wa.w - w)).max(wa.x), (y.min(wa.y + wa.h - h)).max(wa.y))
        });
        let flags = WF_NOCHROME | if toplevel { 0 } else { WF_NOTASKBAR | WF_NOFOCUS };
        // one program runs at a time: its windows share one owner (one taskbar button, pinnable by its path)
        let owner = self.running.as_ref().map_or(OWNER_HOSTED, |p| crate::desktop::program_owner(p));
        let win = self.comp.create(title, Rect::new(x, y, w, h), flags, owner);
        if win == 0 {
            return 0;
        }
        if let Some(wd) = self.comp.get_mut(win) {
            wd.min_w = 1; // the program decides its size, menus included
            wd.min_h = 1;
        }
        self.comp.set_rect(win, Rect::new(x, y, w, h));
        let mut hw = Hosted { win, px: alloc::vec![0; (w * h) as usize], w, h, keys: VecDeque::new() };
        self.comp.set_client(win, hw.px.as_mut_ptr(), w, h, w);
        while self.comp.pop_event(win, &mut ShellEvent::default()) {} // creation's own resize/move/focus
        if toplevel {
            hw.keys.push_back(HostEvent::Focus(true));
        }
        self.hosted_list().push(hw);
        win
    }

    /// The program drew a new `w x h` frame. A size change follows the program (it owns its size).
    pub fn host_frame(&mut self, win: i32, w: i32, h: i32, px: &[u32]) {
        let (w, h) = (w.max(1), h.max(1));
        if px.len() < (w * h) as usize {
            return;
        }
        let Some(hw) = self.hosted_get(win) else { return };
        let resized = hw.w != w || hw.h != h;
        if resized {
            hw.px = alloc::vec![0; (w * h) as usize];
            hw.w = w;
            hw.h = h;
        }
        hw.px.copy_from_slice(&px[..(w * h) as usize]);
        let opaque = hw.px.iter().fold(u32::MAX, |a, &p| a & p) >> 24 == 255;
        let ptr = hw.px.as_mut_ptr();
        if resized {
            let r = self.comp.get(win).map_or(Rect::new(0, 0, 0, 0), |wd| wd.rect);
            // A window that grew (a program maximizing itself) stays inside the work area where it fits.
            let wa = self.comp.work_area;
            let x = if w <= wa.w { r.x.min(wa.x + wa.w - w).max(wa.x) } else { wa.x };
            let y = if h <= wa.h { r.y.min(wa.y + wa.h - h).max(wa.y) } else { wa.y };
            self.comp.set_rect(win, Rect::new(x, y, w, h));
            // our own set_rect is not a shell resize: drop its RESIZE so the program is not told to redraw at
            // the size it just drew
            self.drain_compositor(win, true);
        }
        self.comp.set_client(win, ptr, w, h, w);
        if let Some(wd) = self.comp.get_mut(win) {
            wd.flags = if opaque { wd.flags | WF_OPAQUE } else { wd.flags & !WF_OPAQUE };
        }
    }

    /// Sets the title shown on the taskbar and in Alt+Tab.
    pub fn host_title(&mut self, win: i32, title: &[u8]) {
        self.comp.set_title(win, title);
    }

    /// The program closed its window.
    pub fn host_close(&mut self, win: i32) {
        let Some(list) = self.hosted.as_mut() else { return };
        let Some(i) = list.iter().position(|h| h.win == win) else { return };
        self.comp.destroy(win);
        list.remove(i); // after destroy: the compositor no longer points at the pixels
    }

    /// Gives `win` the focus and raises it (the program asked to be activated).
    pub fn host_activate(&mut self, win: i32) {
        if self.is_hosted(win) {
            self.comp.raise(win);
            self.comp.focus(win);
        }
    }

    /// The program asked for an interactive move (press on its own titlebar): the window follows the pointer until
    /// the button goes up, exactly like a shell titlebar drag (snap preview included).
    pub fn host_begin_move(&mut self, win: i32) {
        let Some(r) = self.comp.get(win).map(|w| w.rect) else { return };
        if !self.is_hosted(win) || self.comp.buttons & 1 == 0 {
            return;
        }
        self.comp.grab_win = win;
        self.comp.grab_zone = crate::compositor::zone::TITLE;
        self.comp.grab_dx = self.comp.mouse_x;
        self.comp.grab_dy = self.comp.mouse_y;
        self.comp.grab_rect = r;
    }

    /// Next thing that happened to `win`, in order.
    pub fn host_event(&mut self, win: i32) -> Option<HostEvent> {
        if !self.is_hosted(win) {
            return None;
        }
        self.drain_compositor(win, false);
        self.hosted_get(win)?.keys.pop_front()
    }

    /// Moves the compositor's events for `win` into its queue as [`HostEvent`]s (`discard`: just drop them).
    fn drain_compositor(&mut self, win: i32, discard: bool) {
        let mut e = ShellEvent::default();
        let mut out = Vec::new();
        while self.comp.pop_event(win, &mut e) {
            let button = |b: i32| match b {
                2 => 0x111,
                4 => 0x112,
                _ => 0x110,
            };
            out.push(match e.ev_type {
                ev::MOUSE_MOVE => HostEvent::Motion { x: e.x, y: e.y },
                ev::MOUSE_DOWN | ev::MOUSE_UP => HostEvent::Button { x: e.x, y: e.y, code: button(e.button), down: e.ev_type == ev::MOUSE_DOWN },
                ev::FOCUS | ev::BLUR => HostEvent::Focus(e.ev_type == ev::FOCUS),
                ev::RESIZE => HostEvent::Resize { w: e.x, h: e.y },
                ev::CLOSE_REQUEST => HostEvent::Close,
                _ => continue, // keys arrive as evdev codes through `key_evdev`; enter/leave/move need nothing
            });
        }
        if discard {
            return;
        }
        if let Some(hw) = self.hosted_get(win) {
            hw.keys.extend(out);
        }
    }

    /// Queues a key for the focused hosted window (see [`Desktop::key_evdev`]).
    pub(crate) fn host_key(&mut self, code: u32, down: bool) -> bool {
        let f = self.comp.focus;
        // keep the order: pointer events that came first stay first
        self.drain_compositor(f, false);
        match self.hosted_get(f) {
            Some(hw) => {
                hw.keys.push_back(HostEvent::Key { code, down });
                true
            }
            None => false,
        }
    }
}

/// Linux evdev key code (scancode set 1 make code, extended keys remapped as the kernel's `ps2_poll_raw` does) to
/// the shell's key code and the character it types (US layout). `(0, 0)` for keys the shell has no code for.
pub fn evdev_to_shell(code: u32, shift: bool) -> (u32, u32) {
    const PLAIN: &[u8] = b"\0\x1b1234567890-=\x08\tqwertyuiop[]\r\0asdfghjkl;'`\0\\zxcvbnm,./\0*\0 ";
    const SHIFTED: &[u8] = b"\0\x1b!@#$%^&*()_+\x08\tQWERTYUIOP{}\r\0ASDFGHJKL:\"~\0|ZXCVBNM<>?\0*\0 ";
    use crate::compositor::*;
    let key = match code {
        103 => KEY_UP,
        108 => KEY_DOWN,
        105 => KEY_LEFT,
        106 => KEY_RIGHT,
        102 => KEY_HOME,
        107 => KEY_END,
        104 => KEY_PGUP,
        109 => KEY_PGDN,
        111 => KEY_DELETE,
        96 => KEY_ENTER,
        125 | 126 => KEY_SUPER,
        110 => KEY_INSERT,
        127 => KEY_MENU,
        99 => KEY_PRTSC,
        119 => KEY_PAUSE,
        58 => KEY_CAPSLOCK,
        69 => KEY_NUMLOCK,
        70 => KEY_SCROLLLOCK,
        113 => KEY_MUTE,
        114 => KEY_VOLUME_DOWN,
        115 => KEY_VOLUME_UP,
        164 => KEY_PLAY_PAUSE,
        166 => KEY_MEDIA_STOP,
        165 => KEY_MEDIA_PREV,
        163 => KEY_MEDIA_NEXT,
        140 => KEY_CALCULATOR,
        157 => KEY_COMPUTER,
        217 => KEY_SEARCH,
        172 => KEY_HOMEPAGE,
        158 => KEY_BROWSER_BACK,
        159 => KEY_BROWSER_FORWARD,
        155 => KEY_MAIL,
        116 => KEY_POWER,
        142 => KEY_SLEEP,
        224 => KEY_BRIGHTNESS_DOWN,
        225 => KEY_BRIGHTNESS_UP,
        98 => return (b'/' as u32, b'/' as u32), // keypad /
        55 => return (b'*' as u32, b'*' as u32),
        74 => return (b'-' as u32, b'-' as u32),
        78 => return (b'+' as u32, b'+' as u32),
        59..=68 => 0x120 + (code - 59), // F1..F10
        87 | 88 => 0x120 + 10 + (code - 87),
        2..=57 => {
            let (p, s) = (PLAIN[code as usize], SHIFTED[code as usize]);
            if p == 0 {
                return (0, 0);
            }
            let ch = if shift { s } else { p };
            let ch = if matches!(ch, b'\r' | 0x08 | b'\t' | 0x1b) { 0 } else { ch as u32 };
            return (if p == b'\r' { KEY_ENTER } else { p as u32 }, ch);
        }
        _ => 0,
    };
    (key, 0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::compositor::{WF_MAXIMIZED, WF_NOTASKBAR, WF_OPAQUE, WF_VISIBLE};
    use crate::desktop::tests::desk;

    fn drain(d: &mut Desktop, win: i32) -> Vec<HostEvent> {
        core::iter::from_fn(|| d.host_event(win)).collect()
    }
    fn on_taskbar(d: &Desktop, win: i32) -> bool {
        d.comp.get(win).is_some_and(|w| w.flags & WF_VISIBLE != 0 && w.flags & WF_NOTASKBAR == 0)
    }
    fn click(d: &mut Desktop, x: i32, y: i32) {
        d.pointer(x - d.mx, y - d.my, 0);
        d.pointer(0, 0, 1);
        d.pointer(0, 0, 0);
    }

    #[test]
    fn opaque_hosted_window_culls_what_is_beneath() {
        let (mut d, _fb) = desk(1280, 800);
        let win = d.host_open(b"app", 400, 300, true, Some((100, 100)));
        d.render_all();
        let frame = |alpha: u32| alloc::vec![alpha << 24 | 0x336699; 400 * 300];
        d.host_frame(win, 400, 300, &frame(0xFF));
        assert!(d.comp.get(win).is_some_and(|w| w.flags & WF_OPAQUE != 0));
        let before = d.comp.stat_culled;
        d.render();
        assert!(d.comp.stat_culled > before, "an opaque client's frame repaints only itself");
        let mut half = frame(0xFF);
        half[5] = 0x80336699; // one translucent pixel: what is beneath shows through
        d.host_frame(win, 400, 300, &half);
        assert!(d.comp.get(win).is_some_and(|w| w.flags & WF_OPAQUE == 0));
        let before = d.comp.stat_culled;
        d.render();
        assert_eq!(d.comp.stat_culled, before);
    }

    #[test]
    fn keyboard_media_keys_work() {
        use crate::compositor::*;
        assert_eq!(evdev_to_shell(115, false), (KEY_VOLUME_UP, 0));
        assert_eq!(evdev_to_shell(99, false), (KEY_PRTSC, 0));
        assert_eq!(evdev_to_shell(98, false), (b'/' as u32, b'/' as u32));
        let (mut d, _fb) = desk(1280, 800);
        let v = d.taskbar.volume.min(50);
        d.set_volume(v, false);
        d.key(KEY_VOLUME_UP, 0, 0, true);
        assert_eq!(d.taskbar.volume, v + 5);
        d.key_evdev(114, true);
        assert_eq!(d.taskbar.volume, v, "evdev volume down");
        d.key(KEY_MUTE, 0, 0, true);
        assert!(d.taskbar.muted);
        // a sound card arrives: the tray shows it, its level follows the keys, and the keys chime
        static LEVEL: core::sync::atomic::AtomicI32 = core::sync::atomic::AtomicI32::new(-1);
        unsafe extern "C" fn set(v: i32, _m: bool) { LEVEL.store(v, core::sync::atomic::Ordering::SeqCst) }
        unsafe { crate::desktop::desktop_set_audio(&mut *d, c"Speakers (HD Audio)".as_ptr(), Some(set), None) };
        assert!(d.taskbar.audio);
        d.key(KEY_VOLUME_UP, 0, 0, true);
        assert_eq!(LEVEL.load(core::sync::atomic::Ordering::SeqCst), d.taskbar.volume);
        assert_eq!(d.mem.as_ref().unwrap().sounds, 1, "the volume key chimed");
        d.key(KEY_CAPSLOCK, 0, 0, true);
        assert!(d.caps_on && &d.pops.osd_text[..12] == b"Caps Lock on");
        d.key(KEY_DELETE, 0, MOD_CTRL | MOD_ALT, true);
        assert!(d.aw[2].is_open(), "Ctrl+Alt+Delete opens Task Manager");
        d.set_brightness(100);
        d.key(KEY_BRIGHTNESS_DOWN, 0, 0, true);
        assert_eq!(d.taskbar.brightness, 90);
        assert!(d.pops.osd_bright);
        assert_eq!(crate::config::get(&d.be, "display.brightness"), "90");
        for _ in 0..20 { d.key_evdev(224, true); }
        assert_eq!(d.taskbar.brightness, 10, "never fully dark");
        // media keys: the popup says nothing plays, then follows a player's session
        d.key(KEY_PLAY_PAUSE, 0, 0, true);
        assert!(crate::media::shown(&d.media) && !d.media.has);
        let mut s = crate::backend::MediaState::EMPTY;
        s.title[..5].copy_from_slice(b"Track");
        s.can_next = true;
        s.len_s = 200;
        d.mem.as_mut().unwrap().media = Some(s);
        d.key(KEY_PLAY_PAUSE, 0, 0, true);
        assert!(d.media.has && d.media.s.playing, "play/pause reached the player");
        d.key(KEY_MEDIA_NEXT, 0, 0, true);
        assert_eq!(d.mem.as_ref().unwrap().media_last_cmd, crate::backend::MEDIA_NEXT);
        // a click on the popup's play/pause button pauses
        let b = crate::media::button(&d.comp, 1);
        let (taken, cmd) = crate::media::press(&mut d.media, &mut d.comp, b.x + 5, b.y + 5);
        assert!(taken && cmd == Some(crate::backend::MEDIA_PLAY_PAUSE));
        d.key(b'/' as u32, b'/' as u32, MOD_SUPER, true);
        assert!(d.pops.keys_open);
        d.key(KEY_ESC, 0, 0, true);
        assert!(!d.pops.keys_open, "any key closes the sheet");
    }

    #[test]
    fn a_program_window_joins_the_desktop_gets_input_and_keys_as_evdev() {
        let _g = crate::test_lock();
        let (mut d, _b) = desk(1280, 720);
        let px = alloc::vec![0xff20_4060u32; 400 * 300];
        let win = d.host_open(b"Firefox", 400, 300, true, None);
        assert!(win != 0 && on_taskbar(&d, win), "top-level windows get a taskbar button");
        assert_eq!(d.comp.focus, win, "and the focus");
        d.host_frame(win, 400, 300, &px);
        assert_eq!(drain(&mut d, win), [HostEvent::Focus(true)]);

        let r = d.comp.get(win).unwrap().rect;
        click(&mut d, r.x + 10, r.y + 20);
        let evs = drain(&mut d, win);
        assert!(evs.contains(&HostEvent::Button { x: 10, y: 20, code: 0x110, down: true }), "{evs:?}");
        assert!(evs.contains(&HostEvent::Button { x: 10, y: 20, code: 0x110, down: false }), "{evs:?}");

        d.key_evdev(42, true); // shift
        d.key_evdev(38, true); // L
        d.key_evdev(38, false);
        d.key_evdev(42, false);
        assert_eq!(
            drain(&mut d, win),
            [HostEvent::Key { code: 42, down: true }, HostEvent::Key { code: 38, down: true }, HostEvent::Key { code: 38, down: false }, HostEvent::Key { code: 42, down: false }]
        );
    }

    #[test]
    fn shell_shortcuts_win_over_the_program_and_resizes_reach_it() {
        let _g = crate::test_lock();
        let (mut d, _b) = desk(1280, 720);
        let a = d.host_open(b"A", 300, 200, true, None);
        let b = d.host_open(b"B", 300, 200, true, None);
        drain(&mut d, a);
        drain(&mut d, b);
        // Super+Up maximizes the focused program window: it is told its new size, the key itself is not sent
        d.key_evdev(125, true);
        d.key_evdev(103, true);
        d.key_evdev(103, false);
        d.key_evdev(125, false);
        assert!(d.comp.get(b).unwrap().flags & WF_MAXIMIZED != 0);
        let wa = d.comp.work_area;
        let evs = drain(&mut d, b);
        assert!(evs.contains(&HostEvent::Resize { w: wa.w, h: wa.h }), "{evs:?}");
        assert!(!evs.contains(&HostEvent::Key { code: 103, down: true }), "the shortcut was the shell's: {evs:?}");
        // the program answers at the new size: the window keeps it and no new resize goes back
        let full = alloc::vec![0u32; (wa.w * wa.h) as usize];
        d.host_frame(b, wa.w, wa.h, &full);
        assert!(!drain(&mut d, b).iter().any(|e| matches!(e, HostEvent::Resize { .. })));
        // Alt+Tab moves the focus between program windows (most recent first: the one before b is a)
        d.key_evdev(56, true);
        d.key_evdev(15, true);
        d.key_evdev(15, false);
        d.key_evdev(56, false);
        assert_eq!(d.comp.focus, a);
        assert!(drain(&mut d, b).contains(&HostEvent::Focus(false)));
        assert!(drain(&mut d, a).contains(&HostEvent::Focus(true)));
        // Alt+F4 asks the program to close; it closes its window
        d.key_evdev(56, true);
        d.key_evdev(62, true);
        d.key_evdev(62, false);
        d.key_evdev(56, false);
        assert!(drain(&mut d, a).contains(&HostEvent::Close));
        d.host_close(a);
        assert!(d.comp.get(a).is_none() && !d.is_hosted(a));
    }

    #[test]
    fn popups_have_no_taskbar_button_and_program_drags_move_the_window() {
        let _g = crate::test_lock();
        let (mut d, _b) = desk(1280, 720);
        let top = d.host_open(b"App", 500, 400, true, None);
        let menu = d.host_open(b"", 120, 90, false, Some((300, 300)));
        assert!(!on_taskbar(&d, menu) && d.comp.focus == top, "a menu neither takes the focus nor gets a button");
        assert_eq!(d.comp.get(menu).unwrap().rect, Rect::new(300, 300, 120, 90), "small sizes are kept");
        // press on the program's own titlebar, the program asks for a move, the window follows the pointer
        let r = d.comp.get(top).unwrap().rect;
        d.pointer(r.x + 50 - d.mx, r.y + 10 - d.my, 0);
        d.pointer(0, 0, 1);
        d.host_begin_move(top);
        d.pointer(100, 60, 1);
        d.pointer(0, 0, 0);
        let r2 = d.comp.get(top).unwrap().rect;
        assert_eq!((r2.x - r.x, r2.y - r.y), (100, 60));
        d.host_close(menu);
        d.host_close(top);
    }

    #[test]
    fn keys_still_reach_shell_windows_through_the_evdev_path() {
        let _g = crate::test_lock();
        let (mut d, _b) = desk(1280, 720);
        assert_eq!(evdev_to_shell(30, false), ('a' as u32, 'a' as u32));
        assert_eq!(evdev_to_shell(30, true), ('a' as u32, 'A' as u32));
        assert_eq!(evdev_to_shell(28, false), (crate::compositor::KEY_ENTER, 0));
        assert_eq!(evdev_to_shell(105, false), (crate::compositor::KEY_LEFT, 0));
        let f = d.comp.focus;
        assert!(!d.is_hosted(f));
        while d.comp.pop_event(f, &mut ShellEvent::default()) {}
        d.key_evdev(30, true);
        let mut e = ShellEvent::default();
        assert!(d.comp.pop_event(f, &mut e) && e.ev_type == ev::KEY_DOWN && e.key == 'a' as u32);
        assert!(d.comp.pop_event(f, &mut e) && e.ev_type == ev::CHAR && e.key == 'a' as u32);
    }
}
