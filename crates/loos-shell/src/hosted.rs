//! Windows of programs that run outside the shell (Linux, Windows via Wine, macOS via Prism): the compat session
//! hands the shell each window's pixels and gets back what the user did to it, so those windows live on the same
//! desktop as everything else (taskbar, Alt+Tab, snap, Start). The program draws its own decorations (client-side,
//! as Wayland toolkits do), so their windows have no shell chrome; the shell still moves, snaps and maximizes them
//! and tells the program the size it should draw at ([`HostEvent::Resize`]). A terminal's window has the shell's own frame.
//!
//! Coordinates are device pixels, the same as the program's buffers.
#![allow(missing_docs)]

use crate::compositor::{ev, ShellEvent, WF_FULLSCREEN, WF_HOLES, WF_NOCHROME, WF_NOFOCUS, WF_NOTASKBAR};
use crate::desktop::Desktop;
use crate::draw::Rect;
use alloc::boxed::Box;
use alloc::collections::VecDeque;
use alloc::vec::Vec;
use crate::bands::Shared;

/// Window owner tag of hosted windows (the built-in apps use small numbers).
pub const OWNER_HOSTED: u32 = 0x484f_5354;

/// What happened to a hosted window, in the program's terms.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HostEvent {
    /// Pointer at (x, y) inside the window.
    Motion { x: i32, y: i32 },
    /// Linux evdev button (`BTN_LEFT` 0x110, `BTN_RIGHT` 0x111, `BTN_MIDDLE` 0x112) at (x, y).
    Button { x: i32, y: i32, code: u32, down: bool },
    /// The mouse wheel turned at (x, y), in notches towards the user.
    Wheel { x: i32, y: i32, notches: i32 },
    /// Linux evdev key code.
    Key { code: u32, down: bool },
    /// The modifiers held (`MOD_*`) from the next key on. Keys may wait in the queue: what is held when they are read says
    /// nothing about them.
    Modifiers(u32),
    /// The window got (true) or lost (false) the keyboard focus.
    Focus(bool),
    /// The shell gave the window this size (snap, maximize, restore): the program should draw at it.
    Resize { w: i32, h: i32 },
    /// The user asked to close the window (taskbar, Alt+F4).
    Close,
}

/// A picture of the GPU's in a window, or on the screen. The window's own pixels are 0 there: a hole. It never comes to the
/// processor; who shows the screen lays it under what the desktop drew.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GpuPiece {
    /// The host's number for the picture.
    pub resource: u32,
    /// Where in the picture this part starts.
    pub from: (i32, i32),
    /// Where it goes.
    pub at: Rect,
    /// If it is plain memory: width, height, bytes per row, where it starts, whether it has alpha.
    pub memory: Option<(u32, u32, u32, u32, bool)>,
}

pub struct Hosted {
    pub win: i32,
    /// The shell draws the title bar and borders.
    framed: bool,
    /// Client pixels (`w * h`), owned here and shown by the compositor.
    px: Vec<u32>,
    w: i32,
    h: i32,
    /// Rows without a see-through pixel. Holes count as pixels.
    solid: Vec<bool>,
    /// What the GPU drew into it, bottom to top.
    gpu: Vec<GpuPiece>,
    /// Where it was before it had the whole screen.
    before: Option<Rect>,
    /// Modifiers as last told.
    mods: u32,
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
        // Without a word on which program it is, the last one started.
        let program = self.programs.as_ref().and_then(|l| l.last().cloned());
        self.host_open_for(program.as_deref(), title, w, h, toplevel, at, false)
    }

    /// Size of a window whose inside is `w x h`.
    fn outer(&self, framed: bool, w: i32, h: i32) -> (i32, i32) {
        let m = &self.comp.m;
        if framed { (w + 2 * m.border, h + 2 * m.border + m.title_h) } else { (w, h) }
    }

    /// [`Self::host_open`] for a window of `program` (its path: windows of one program share a taskbar button), with the
    /// shell's frame around the `w x h` pixels if `framed`.
    #[allow(clippy::too_many_arguments)]
    pub fn host_open_for(&mut self, program: Option<&[u8]>, title: &[u8], w: i32, h: i32, toplevel: bool, at: Option<(i32, i32)>, framed: bool) -> i32 {
        let (cw, ch) = (w.max(1), h.max(1));
        let (w, h) = self.outer(framed, cw, ch);
        let wa = self.comp.work_area;
        let n = self.hosted.as_ref().map_or(0, |l| l.len()) as i32;
        let (x, y) = at.unwrap_or_else(|| {
            // Cascade inside the work area, keeping as much of the window visible as fits.
            let x = wa.x + 40 + 24 * (n % 8);
            let y = wa.y + 40 + 24 * (n % 8);
            ((x.min(wa.x + wa.w - w)).max(wa.x), (y.min(wa.y + wa.h - h)).max(wa.y))
        });
        let flags = if framed { 0 } else { WF_NOCHROME } | if toplevel { 0 } else { WF_NOTASKBAR | WF_NOFOCUS };
        let owner = program.map_or(OWNER_HOSTED, |p| {
            self.note_program(p);
            crate::desktop::program_owner(p)
        });
        let win = self.comp.create(title, Rect::new(x, y, w, h), flags, owner);
        if win == 0 {
            return 0;
        }
        if let Some(wd) = self.comp.get_mut(win).filter(|_| !framed) {
            wd.min_w = 1; // the program decides its size, menus included
            wd.min_h = 1;
        }
        self.comp.set_rect(win, Rect::new(x, y, w, h));
        let mut hw = Hosted { win, framed, before: None, mods: 0, px: alloc::vec![0; (cw * ch) as usize], w: cw, h: ch, solid: alloc::vec![false; ch as usize], gpu: Vec::new(), keys: VecDeque::new() };
        self.comp.set_client(win, hw.px.as_mut_ptr(), cw, ch, cw);
        while self.comp.pop_event(win, &mut ShellEvent::default()) {} // creation's own resize/move/focus
        if toplevel {
            hw.keys.push_back(HostEvent::Focus(true));
        }
        self.hosted_list().push(hw);
        win
    }

    /// Size of the pixels a hosted window has.
    pub fn host_size(&self, win: i32) -> Option<(i32, i32)> {
        self.hosted.as_ref()?.iter().find(|h| h.win == win).map(|h| (h.w, h.h))
    }

    /// The program drew into its `w x h` window: `px` are the pixels of `area`, which is all of it after a change of size.
    /// A size change follows the program (it owns its size).
    pub fn host_frame(&mut self, win: i32, w: i32, h: i32, area: Rect, px: &[u32]) {
        if area.w <= 0 || px.len() < (area.w * area.h) as usize {
            return;
        }
        self.host_draw(win, w, h, area, &|x, y, out| {
            let from = ((y - area.y) * area.w + x - area.x) as usize;
            out.copy_from_slice(&px[from..from + out.len()]);
            opaque(out)
        });
    }

    /// [`Self::host_frame`] with pixels from `row`: it gets a place in the window and fills the slice with the pixels from
    /// there to the right, on whatever processor, and says whether all of them are opaque.
    pub fn host_draw(&mut self, win: i32, w: i32, h: i32, area: Rect, row: &(dyn Fn(i32, i32, &mut [u32]) -> bool + Sync)) {
        let (w, h) = (w.max(1), h.max(1));
        let area = area.intersect(Rect::new(0, 0, w, h));
        if area.is_empty() {
            return;
        }
        let whole = area == Rect::new(0, 0, w, h);
        let Some(hw) = self.hosted_get(win) else { return };
        let resized = hw.w != w || hw.h != h;
        if resized {
            hw.px = alloc::vec![0; (w * h) as usize];
            hw.solid = alloc::vec![false; h as usize];
            hw.w = w;
            hw.h = h;
        }
        // Rows of the area, in parts of their own: large pictures come in on several processors.
        let (to, solid) = (Shared(hw.px.as_mut_ptr()), Shared(hw.solid.as_mut_ptr()));
        crate::bands::rows(area.w, area.h, &|from, end| {
            for y in area.y + from..area.y + end {
                // SAFETY: the area lies in the window's `w * h` pixels, and each row is written by one processor.
                unsafe {
                    let opaque = row(area.x, y, core::slice::from_raw_parts_mut(to.at((y * w + area.x) as usize), area.w as usize));
                    // See-through pixels beside the area stay: only a whole row makes it opaque again.
                    let s = solid.at(y as usize);
                    *s = opaque && (*s || area.w == w);
                }
            }
        });
        let (ptr, framed, full) = (hw.px.as_mut_ptr(), hw.framed, hw.before.is_some());
        let solid = solid_rows(&hw.solid);
        if resized && !framed {
            let r = self.comp.get(win).map_or(Rect::new(0, 0, 0, 0), |wd| wd.rect);
            // A window that grew (a program maximizing itself) stays inside the work area where it fits.
            let wa = self.comp.work_area;
            let x = if w <= wa.w { r.x.min(wa.x + wa.w - w).max(wa.x) } else { wa.x };
            let y = if h <= wa.h { r.y.min(wa.y + wa.h - h).max(wa.y) } else { wa.y };
            let (x, y) = if full { ((self.comp.screen_w - w) / 2, (self.comp.screen_h - h) / 2) } else { (x, y) };
            self.comp.set_rect(win, Rect::new(x, y, w, h));
            // our own set_rect is not a shell resize: drop its RESIZE so the program is not told to redraw at
            // the size it just drew
            self.drain_compositor(win, true);
        }
        if whole {
            self.comp.set_client(win, ptr, w, h, w);
        } else {
            self.comp.invalidate(win, area);
        }
        if let Some(wd) = self.comp.get_mut(win) {
            wd.solid = Rect::new(0, solid.0 as i32, w, solid.1 as i32);
        }
    }

    /// The GPU's pictures in the window, bottom to top, whose pixels are 0 where they are; `news` of them has changed.
    pub fn host_gpu(&mut self, win: i32, pieces: &[GpuPiece], news: Rect) {
        let Some(hw) = self.hosted_get(win) else { return };
        hw.gpu.clear();
        hw.gpu.extend_from_slice(pieces);
        let Some(w) = self.comp.get_mut(win) else { return };
        w.flags = if pieces.is_empty() { w.flags & !WF_HOLES } else { w.flags | WF_HOLES };
        let id = w.id;
        let r = self.comp.get(id).map_or(Rect::default(), |w| self.comp.client_rect(w));
        self.gpu_news = self.gpu_news.union(Rect::new(r.x + news.x, r.y + news.y, news.w, news.h).intersect(r));
    }

    /// The GPU's pictures on the screen, bottom to top. With them, the part of the screen in which one is new since the last
    /// call.
    pub fn gpu_pieces(&mut self) -> (Vec<GpuPiece>, Rect) {
        let mut out = Vec::new();
        let screen = Rect::new(0, 0, self.comp.screen_w, self.comp.screen_h);
        let hidden = crate::taskbar::dash_covers(&self.comp);
        for i in 0..self.comp.nwin as usize {
            let Some(w) = self.comp.get(self.comp.order[i]).filter(|w| w.flags & WF_HOLES != 0 && self.comp.is_shown(w) && !hidden) else { continue };
            let Some(hw) = self.hosted.as_ref().and_then(|l| l.iter().find(|h| h.win == w.id)) else { continue };
            let inner = self.comp.client_rect(w);
            for p in &hw.gpu {
                let all = Rect::new(inner.x + p.at.x, inner.y + p.at.y, p.at.w, p.at.h);
                let at = all.intersect(inner).intersect(screen);
                if !at.is_empty() {
                    out.push(GpuPiece { from: (p.from.0 + at.x - all.x, p.from.1 + at.y - all.y), at, ..*p });
                }
            }
        }
        (out, core::mem::take(&mut self.gpu_news).intersect(screen))
    }

    /// The program wants the whole screen for `win`, or no longer. It draws at the size it needs by itself.
    pub fn host_fullscreen(&mut self, win: i32, on: bool) {
        let Some(r) = self.comp.get(win).map(|w| w.rect) else { return };
        let screen = Rect::new(0, 0, self.comp.screen_w, self.comp.screen_h);
        let Some(hw) = self.hosted_get(win).filter(|h| h.before.is_some() != on && !h.framed) else { return };
        let to = if on {
            hw.before = Some(r);
            Rect::new((screen.w - r.w) / 2, (screen.h - r.h) / 2, r.w, r.h)
        } else {
            let old = hw.before.take().unwrap_or(r);
            Rect::new(old.x, old.y, r.w, r.h)
        };
        if let Some(w) = self.comp.get_mut(win) {
            w.flags = if on { w.flags | WF_FULLSCREEN } else { w.flags & !WF_FULLSCREEN };
        }
        self.drain_compositor(win, false);
        self.comp.set_rect(win, to);
        self.drain_compositor(win, true); // the program knows its size
        self.comp.damage_all(); // the bar goes, or comes back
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
                ev::MOUSE_WHEEL => HostEvent::Wheel { x: e.x, y: e.y, notches: -e.button },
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
    pub(crate) fn host_key(&mut self, code: u32, down: bool, mods: u32) -> bool {
        let f = self.comp.focus;
        // keep the order: pointer events that came first stay first
        self.drain_compositor(f, false);
        match self.hosted_get(f) {
            Some(hw) => {
                if core::mem::replace(&mut hw.mods, mods) != mods {
                    hw.keys.push_back(HostEvent::Modifiers(mods));
                }
                hw.keys.push_back(HostEvent::Key { code, down });
                true
            }
            None => false,
        }
    }
}

/// Whether no pixel of `row` lets anything through.
fn opaque(row: &[u32]) -> bool {
    row.iter().fold(u32::MAX, |a, &p| a & p) >> 24 == 255
}

/// The longest run of opaque rows: the first and how many. Windows with round corners have it between them.
fn solid_rows(rows: &[bool]) -> (usize, usize) {
    let (mut best, mut from) = ((0, 0), 0);
    for (i, solid) in rows.iter().chain([&false]).enumerate() {
        if !solid {
            if i - from > best.1 {
                best = (from, i - from);
            }
            from = i + 1;
        }
    }
    best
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
    use crate::compositor::{WF_MAXIMIZED, WF_NOTASKBAR, WF_VISIBLE};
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
        d.host_frame(win, 400, 300, Rect::new(0, 0, 400, 300), &frame(0xFF));
        assert_eq!(d.comp.get(win).map(|w| w.solid), Some(Rect::new(0, 0, 400, 300)));
        let before = d.comp.stat_culled;
        d.render();
        assert!(d.comp.stat_culled > before, "an opaque client's frame repaints only itself");
        // See-through corners, as programs that draw their own frame have: the rest still hides what is beneath, and the
        // picture is the same as when everything is drawn.
        let mut round = frame(0xFF);
        for i in [0, 1, 399, 400, 400 * 299, 400 * 300 - 1] {
            round[i] = 0x80336699;
        }
        d.host_frame(win, 400, 300, Rect::new(0, 0, 400, 300), &round);
        assert_eq!(d.comp.get(win).map(|w| w.solid), Some(Rect::new(0, 2, 400, 297)));
        let before = d.comp.stat_culled;
        d.render();
        assert!(d.comp.stat_culled > before);
        let fast = _fb.clone();
        d.comp.no_cull = true;
        d.comp.damage_all();
        d.render();
        assert!(fast == _fb, "culling changes no pixel");
        d.comp.no_cull = false;
        // A part of a row does not make it opaque, a hole in it ends that.
        d.host_frame(win, 400, 300, Rect::new(10, 0, 20, 1), &frame(0xFF));
        assert_eq!(d.comp.get(win).map(|w| w.solid.y), Some(2));
        d.host_frame(win, 400, 300, Rect::new(10, 200, 20, 1), &frame(0x10));
        assert_eq!(d.comp.get(win).map(|w| w.solid), Some(Rect::new(0, 2, 400, 198)));
    }

    #[test]
    fn a_game_gets_the_whole_screen_and_gives_it_back() {
        let (mut d, fb) = desk(1280, 800);
        let win = d.host_open(b"game", 400, 300, true, Some((100, 100)));
        let frame = |w: i32, h: i32| alloc::vec![0xFF33_6699u32; (w * h) as usize];
        d.host_frame(win, 400, 300, Rect::new(0, 0, 400, 300), &frame(400, 300));
        d.host_fullscreen(win, true);
        d.host_frame(win, 1280, 800, Rect::new(0, 0, 1280, 800), &frame(1280, 800));
        d.render();
        assert_eq!(d.comp.get(win).unwrap().rect, Rect::new(0, 0, 1280, 800));
        // The pointer is in the middle and the network light at the top, which nothing may cover. The bar is nowhere.
        let strange: Vec<_> = (0..1280 * 800).filter(|i| fb[*i] & 0xFF_FFFF != 0x33_6699).map(|i| (i % 1280, i / 1280)).collect();
        assert!(strange.iter().all(|p| (600..700).contains(&p.0) && ((380..460).contains(&p.1) || p.1 < 40)), "{strange:?}");
        drain(&mut d, win);
        click(&mut d, 640, 795);
        assert!(drain(&mut d, win).iter().any(|e| matches!(e, HostEvent::Button { x: 640, y: 795, down: true, .. })), "where the bar would be, the game is");
        // Another window in front of it: the bar is back.
        let other = d.host_open(b"other", 200, 100, true, Some((10, 10)));
        assert!(!d.comp.fullscreen());
        d.host_close(other);
        assert!(d.comp.fullscreen());
        d.host_fullscreen(win, false);
        d.host_frame(win, 400, 300, Rect::new(0, 0, 400, 300), &frame(400, 300));
        d.render();
        assert_eq!(d.comp.get(win).unwrap().rect, Rect::new(100, 100, 400, 300));
        assert!(fb[1280 * 740..].iter().any(|p| p & 0xFF_FFFF != 0x33_6699) && !d.comp.fullscreen());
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
        d.host_frame(win, 400, 300, Rect::new(0, 0, 400, 300), &px);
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
            [
                HostEvent::Modifiers(crate::compositor::MOD_SHIFT),
                HostEvent::Key { code: 42, down: true },
                HostEvent::Key { code: 38, down: true },
                HostEvent::Key { code: 38, down: false },
                HostEvent::Modifiers(0),
                HostEvent::Key { code: 42, down: false }
            ],
            "Shift is told where it was pressed and let go, however late the program looks"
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
        d.host_frame(b, wa.w, wa.h, Rect::new(0, 0, wa.w, wa.h), &full);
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
    fn a_terminal_window_has_the_shells_frame_and_programs_keep_their_own_buttons() {
        let _g = crate::test_lock();
        let (mut d, _b) = desk(1280, 720);
        let term = d.host_open_for(Some(b"/usr/bin/bash"), b"bash", 640, 400, true, None, true);
        let app = d.host_open_for(Some(b"/usr/bin/kcalc"), b"KCalc", 300, 200, true, None, false);
        let w = *d.comp.get(term).unwrap();
        let inside = d.comp.client_rect(&w);
        assert_eq!((inside.w, inside.h), (640, 400), "the program's pixels fit the inside");
        assert!(w.rect.h > 400 && w.owner != d.comp.get(app).unwrap().owner, "a title bar, and another taskbar button");
        // the focused program gets evdev codes, the shell its own keys, from the same event
        assert_eq!(d.comp.focus, app);
        drain(&mut d, app);
        d.key_both('a' as u32, 'a' as u32, 0, 30, true);
        assert_eq!(drain(&mut d, app), [HostEvent::Key { code: 30, down: true }]);
        d.host_close(term);
        d.host_close(app);
        d.key_both('b' as u32, 'b' as u32, 0, 48, true);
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
