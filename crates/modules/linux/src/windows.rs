//! The windows of running programs on the LoOS desktop: Wayland surfaces, terminals for programs that have no window of
//! their own, and what the user does to them. Runs in the desktop's main loop ([`Windows::pump`]).

use alloc::collections::BTreeMap;
use alloc::string::String;
use alloc::vec::Vec;
use kernel::input;
use kernel::services::GPU;
use loos_lin::sys::{LinSystem, Pid};
use loos_lin::wayland::{Frame, GpuPicture};
use loos_shell::compositor::{MOD_ALT, MOD_CTRL, MOD_SHIFT, MOD_SUPER};
use loos_shell::desktop::Desktop;
use loos_shell::draw::Rect;
use loos_shell::hosted::{GpuPiece, HostEvent};
use loos_vfs::Vfs;

use crate::say;
use crate::term::Term;

/// Programs draw their next frame at the pace of the display.
const FRAME_NS: u64 = 16_666_667;

struct Shown {
    win: i32,
    title: Vec<u8>,
    /// Modifiers held, as XKB masks.
    mods: u32,
    /// Pictures of the GPU's in it: they are on the screen, so they stay.
    pictures: Vec<GpuPicture>,
}

/// A terminal window and the programs on it.
struct TermWindow {
    win: i32,
    /// Its number in the Linux layer.
    tty: usize,
    term: Term,
    /// The program it was opened for; the window stays after that ended until a key is pressed.
    pid: Pid,
    ended: bool,
    changed: bool,
    /// Modifiers held (`MOD_*`).
    mods: u32,
}

/// New contents of a window of size `w` x `h`: the pixels of `area` in it.
pub(crate) struct Picture {
    pub(crate) win: i32,
    pub(crate) w: i32,
    pub(crate) h: i32,
    pub(crate) area: Rect,
    pub(crate) content: Content,
}
pub(crate) enum Content {
    /// The pixels of the area.
    Pixels(Vec<u32>),
    /// What a program committed: the surfaces are put together where they are shown.
    Frame(Frame),
}
/// Lets several processors draw one frame.
struct Drawn<'a>(&'a Frame);
// SAFETY: drawing reads what nobody changes while the frame exists; its reference counts are left alone.
unsafe impl Sync for Drawn<'_> {}
impl Drawn<'_> {
    fn row(&self, x: i32, y: i32, out: &mut [u32]) -> bool {
        self.0.row(x, y, out)
    }
}

impl Picture {
    /// Puts it into its window. Needs no lock; dropping it does.
    pub(crate) fn show(&self, d: &mut Desktop) {
        match &self.content {
            Content::Pixels(px) => d.host_frame(self.win, self.w, self.h, self.area, px),
            Content::Frame(f) => {
                let f = Drawn(f);
                d.host_draw(self.win, self.w, self.h, self.area, &|x, y, out| f.row(x, y, out));
            }
        }
    }
}

pub(crate) struct Windows {
    /// By connection and `wl_surface` id.
    shown: BTreeMap<(usize, u32), Shown>,
    terms: Vec<TermWindow>,
    /// Windows of the `liblooswin` bridge, by handle.
    bridge: BTreeMap<u32, i32>,
    /// Window ids handed out without a desktop.
    next_virtual: i32,
    /// `loos_shell::clipboard::generation()` last exchanged with the programs.
    clip_gen: u32,
    /// When programs were last told to draw their next frame.
    vsync_ns: u64,
    /// Paths of the programs that were started, by process.
    pub(crate) programs: BTreeMap<Pid, String>,
}

impl Windows {
    pub(crate) fn new() -> Self {
        Windows { shown: BTreeMap::new(), terms: Vec::new(), bridge: BTreeMap::new(), next_virtual: 0, clip_gen: loos_shell::clipboard::generation().wrapping_sub(1), vsync_ns: 0, programs: BTreeMap::new() }
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.shown.is_empty() && self.terms.is_empty() && self.bridge.is_empty()
    }

    /// The started program that `pid` belongs to; its own file if it cut its ties.
    pub(crate) fn program(&self, sys: &LinSystem<Vfs>, pid: Pid) -> Option<Vec<u8>> {
        let mut at = pid;
        for _ in 0..64 {
            if let Some(path) = self.programs.get(&at) {
                return Some(path.clone().into_bytes());
            }
            at = sys.process(at)?.ppid;
        }
        sys.process(pid).map(|p| p.exe.clone().into_bytes())
    }

    /// Screen position of a popup: its place next to the parent window, flipped to the other side of its anchor when
    /// it would leave the work area (if the program allows flipping), else slid back inside.
    fn popup_at(&self, d: &Desktop, conn: usize, frame: &Frame) -> Option<(i32, i32)> {
        let pl = frame.placed?;
        let pr = d.comp.get(self.shown.get(&(conn, pl.parent))?.win)?.rect;
        let wa = d.comp.work_area;
        let (w, h) = (frame.width as i32, frame.height as i32);
        let (mut x, mut y) = (pr.x + pl.x, pr.y + pl.y);
        let out_x = |x: i32| x < wa.x || x + w > wa.x + wa.w;
        let out_y = |y: i32| y < wa.y || y + h > wa.y + wa.h;
        if out_x(x) && pl.adjust & 4 != 0 && !out_x(pr.x + pl.flip_x) {
            x = pr.x + pl.flip_x;
        }
        if out_y(y) && pl.adjust & 8 != 0 && !out_y(pr.y + pl.flip_y) {
            y = pr.y + pl.flip_y;
        }
        // slide (also when the program asked for nothing: a menu cut off by the screen edge is never useful)
        Some((x.min(wa.x + wa.w - w).max(wa.x), y.min(wa.y + wa.h - h).max(wa.y)))
    }

    /// Clipboard bridge: a program's copy goes on the desktop clipboard; a desktop change is offered to programs.
    fn sync_clipboard(&mut self, sys: &mut LinSystem<Vfs>) {
        if let Some((conn, text)) = sys.take_clipboard() {
            let shown: String = String::from_utf8_lossy(&text[..text.len().min(40)]).chars().filter(|c| !c.is_control()).collect();
            say(&alloc::format!("lin: clipboard: copy of {} bytes from a program: \"{shown}\"\n", text.len()));
            loos_shell::clipboard::set(&text);
            self.clip_gen = loos_shell::clipboard::generation();
            sys.set_clipboard(Some(text), Some(conn));
        } else if self.clip_gen != loos_shell::clipboard::generation() {
            self.clip_gen = loos_shell::clipboard::generation();
            sys.set_clipboard(loos_shell::clipboard::get(), None);
        }
    }

    /// Everything between the programs and the desktop (None: no screen), once per step of the main loop. Returns what is
    /// to be shown in which windows: copying that takes long enough to be done without the kernel lock.
    pub(crate) fn pump(&mut self, sys: &mut LinSystem<Vfs>, mut desk: Option<&mut Desktop>) -> Vec<Picture> {
        let mut pictures = Vec::new();
        self.sync_clipboard(sys);
        if let Some(d) = desk.as_deref_mut() {
            let [_, r, g, b] = d.comp.theme.surface.to_be_bytes().map(u32::from);
            for n in sys.sync_desktop(r * 3 + g * 6 + b < 1280) {
                // The user is asked before a program's first one.
                let app = alloc::format!("{}\0", if n.app.is_empty() { "Linux" } else { &n.app });
                loos_shell::notify::publish(&mut d.notify, app.as_bytes(), n.title.as_bytes(), n.body.as_bytes(), loos_shell::notify::NOTE_NORMAL, b"", 0);
            }
            let wa = d.comp.work_area;
            sys.wayland_work_area = (wa.w.max(1) as u32, wa.h.max(1) as u32);
            self.route(sys, d);
            // Dimming and the night light work on the desktop's own pixels.
            sys.show_directly(GPU.get().is_some() && d.night == 0 && d.taskbar.brightness >= 100);
        }
        for (conn, frame) in sys.take_wayland_frames(false) {
            pictures.extend(self.show(sys, desk.as_deref_mut(), conn, frame));
        }
        for key in sys.take_wayland_moves() {
            if let (Some(s), Some(d)) = (self.shown.get(&key), desk.as_deref_mut()) {
                d.host_begin_move(s.win);
            }
        }
        for (conn, surface) in sys.take_wayland_activations() {
            // Activation names the window's root surface (what xdg toplevels pass): raise and focus it.
            if let (Some(s), Some(d)) = (self.shown.get(&(conn, surface)), desk.as_deref_mut()) {
                d.host_activate(s.win);
            }
        }
        let mut gone = sys.take_wayland_closed();
        gone.extend(self.shown.keys().filter(|k| !sys.wayland_alive(k.0)).copied());
        for key in gone {
            if let (Some(s), Some(d)) = (self.shown.remove(&key), desk.as_deref_mut()) {
                d.host_close(s.win);
            }
        }
        if let Some(d) = desk {
            self.terminals(sys, d, &mut pictures);
        }
        pictures
    }

    /// Lets programs draw their next frame, if it is time. The last ones have been fetched.
    pub(crate) fn vsync(&mut self, sys: &mut LinSystem<Vfs>) {
        let since = sys.now_ns.saturating_sub(self.vsync_ns);
        if since >= FRAME_NS && sys.has_wayland_frame_callbacks() {
            // On time, or nearly: the pace stays even. Late: the program needed longer, and should not wait on top of that.
            self.vsync_ns = if since < FRAME_NS + FRAME_NS / 4 { self.vsync_ns + FRAME_NS } else { sys.now_ns };
            sys.wayland_presented();
        }
    }

    /// The program whose window has the focus goes before the others.
    pub(crate) fn follow_focus(&self, sys: &mut LinSystem<Vfs>, focus: i32) {
        let window = self.shown.iter().find(|(_, s)| s.win == focus).and_then(|(k, _)| sys.wayland_client(k.0));
        sys.set_front(window.or_else(|| self.terms.iter().find(|t| t.win == focus && t.pid != 0).map(|t| t.pid)));
    }

    /// How long the desktop may sleep before programs need it again, in microseconds.
    pub(crate) fn rest(&self, sys: &LinSystem<Vfs>) -> u32 {
        if !sys.has_wayland_frame_callbacks() {
            return u32::MAX;
        }
        ((self.vsync_ns + FRAME_NS).saturating_sub(sys.now_ns) / 1000) as u32
    }

    fn show(&mut self, sys: &mut LinSystem<Vfs>, desk: Option<&mut Desktop>, conn: usize, frame: Frame) -> Option<Picture> {
        let key = (conn, frame.surface);
        let title = if frame.title.is_empty() { frame.app_id.clone() } else { frame.title.clone() };
        let (w, h) = (frame.width as i32, frame.height as i32);
        let Some(d) = desk else {
            // No screen: the window exists as far as the program can tell.
            if !self.shown.contains_key(&key) {
                self.next_virtual += 1;
                self.shown.insert(key, Shown { win: self.next_virtual, title, mods: 0, pictures: Vec::new() });
            }
            return None;
        };
        let at = self.popup_at(d, conn, &frame);
        let client = sys.wayland_client(conn);
        // A window whose desktop was closed opens again on the new one.
        let win = match self.shown.get_mut(&key).filter(|s| d.is_hosted(s.win)) {
            Some(s) => {
                if s.title != title && !title.is_empty() {
                    d.host_title(s.win, &title);
                    s.title = title;
                }
                s.win
            }
            None => {
                let name = if title.is_empty() { &b"Linux application"[..] } else { &title[..] };
                let program = client.and_then(|pid| self.program(sys, pid));
                let win = d.host_open_for(program.as_deref(), name, w, h, frame.toplevel, at, frame.framed);
                if win == 0 {
                    sys.wayland_redraw(conn, frame.surface); // the window table is full: later
                    return None;
                }
                let place = d.comp.get(win).map_or((0, 0), |w| (w.rect.x, w.rect.y));
                say(&alloc::format!("lin: wayland window \"{}\" {w}x{h} client at {},{} after {} ms\n", String::from_utf8_lossy(name), place.0, place.1, sys.now_ns / 1_000_000));
                self.shown.insert(key, Shown { win, title, mods: 0, pictures: Vec::new() });
                if frame.toplevel {
                    let surface = frame.surface;
                    sys.wayland_input(conn, |w| w.keyboard_focus(surface)); // a new top-level window has the focus
                }
                win
            }
        };
        if frame.toplevel {
            d.host_fullscreen(win, frame.fullscreen);
        }
        // a repositioned popup (xdg_popup.reposition) moves with its new place
        if let (Some((x, y)), Some(r)) = (at, d.comp.get(win).map(|w| w.rect)) {
            if (r.x, r.y) != (x, y) {
                d.comp.set_rect(win, Rect::new(x, y, r.w, r.h));
            }
        }
        // Copying a program's frame into its window is its display ("GPU") work: about a nanosecond per pixel.
        if let Some(p) = client.and_then(|pid| sys.process_mut(pid)) {
            p.gpu_ns += u64::from(frame.area.2) * u64::from(frame.area.3);
        }
        let (x, y, aw, ah) = frame.area;
        let area = Rect::new(x as i32, y as i32, aw as i32, ah as i32);
        if !area.is_empty() && d.host_size(win) != Some((w, h)) && area != Rect::new(0, 0, w, h) {
            sys.wayland_redraw(conn, frame.surface); // a part is no use to a window that is new here
            return None;
        }
        let (x, y, nw, nh) = frame.news;
        let pieces: Vec<GpuPiece> = frame.pictures.iter().map(|p| GpuPiece { resource: p.bo.number(), from: (0, 0), at: Rect::new(p.at.0, p.at.1, p.at.2, p.at.3), memory: p.memory.map(|(stride, offset, alpha)| (p.at.2 as u32, p.at.3 as u32, stride, offset, alpha)) }).collect();
        // Where the picture starts left of or above the window, that part is cut off.
        let pieces: Vec<GpuPiece> = pieces.into_iter().map(|p| {
            let at = p.at.intersect(Rect::new(0, 0, w, h));
            GpuPiece { from: (at.x - p.at.x, at.y - p.at.y), at, ..p }
        }).filter(|p| !p.at.is_empty()).collect();
        let news = if pieces.is_empty() { Rect::default() } else { Rect::new(x as i32, y as i32, nw as i32, nh as i32).union(area) };
        d.host_gpu(win, &pieces, news);
        if let Some(s) = self.shown.get_mut(&key) {
            s.pictures = frame.pictures.clone();
        }
        (!area.is_empty()).then_some(Picture { win, w, h, area, content: Content::Frame(frame) })
    }

    /// What the user did to the windows of programs becomes Wayland events.
    fn route(&mut self, sys: &mut LinSystem<Vfs>, d: &mut Desktop) {
        let ms = (sys.now_ns / 1_000_000) as u32;
        let locked = input::caps_lock();
        for (&(conn, surface), s) in &mut self.shown {
            while let Some(e) = d.host_event(s.win) {
                match e {
                    HostEvent::Motion { x, y } => sys.wayland_input(conn, |w| w.pointer_motion(surface, x, y, ms)),
                    HostEvent::Button { x, y, code, down } => sys.wayland_input(conn, |w| {
                        w.pointer_motion(surface, x, y, ms);
                        w.pointer_button(code, down, ms);
                    }),
                    HostEvent::Wheel { x, y, notches } => sys.wayland_input(conn, |w| {
                        w.pointer_motion(surface, x, y, ms);
                        w.pointer_axis(notches, ms);
                    }),
                    HostEvent::Key { code, down } => sys.wayland_input(conn, |w| {
                        w.keyboard_focus(surface);
                        w.key(code, down, (s.mods, 0, if locked { 2 } else { 0 }), ms);
                    }),
                    // XKB masks: Shift 1, Ctrl 4, Alt 8, Super 64
                    HostEvent::Modifiers(m) => s.mods = m & MOD_SHIFT | (m & MOD_CTRL) << 1 | (m & MOD_ALT) << 1 | (m & MOD_SUPER) << 3,
                    HostEvent::Focus(true) => sys.wayland_input(conn, |w| w.keyboard_focus(surface)),
                    HostEvent::Focus(false) => {}
                    HostEvent::Resize { w, h } => {
                        let max = d.comp.get(s.win).is_some_and(|wd| wd.flags & loos_shell::compositor::WF_MAXIMIZED != 0);
                        sys.wayland_input(conn, |s| s.resize(surface, w.max(1) as u32, h.max(1) as u32, max));
                    }
                    HostEvent::Close => sys.wayland_input(conn, |w| w.close(surface)),
                }
            }
        }
    }

    /// The mouse moved: true if a game has locked the pointer and takes the movement itself.
    pub(crate) fn pointer(&mut self, sys: &mut LinSystem<Vfs>, dx: i32, dy: i32) -> bool {
        let Some((conn, surface)) = self.shown.keys().copied().find(|&(conn, surface)| sys.wayland_captured(conn) == Some(surface)) else { return false };
        let ms = (sys.now_ns / 1_000_000) as u32;
        sys.wayland_input(conn, |w| w.pointer_relative(surface, dx, dy, ms));
        true
    }

    // ---------------------------------------------------------------- terminals

    /// Opens a terminal window; the program to run on it is started on the returned terminal.
    pub(crate) fn open_terminal(&mut self, sys: &mut LinSystem<Vfs>, d: &mut Desktop, path: &str) -> Option<usize> {
        let wa = d.comp.work_area;
        let term = Term::new((wa.w * 3 / 5).clamp(480, 1100), (wa.h * 3 / 5).clamp(300, 760));
        let (w, h) = term.pixels();
        let name = path.rsplit('/').next().unwrap_or(path);
        let win = d.host_open_for(Some(path.as_bytes()), name.as_bytes(), w, h, true, None, true);
        if win == 0 {
            return None;
        }
        let tty = sys.open_terminal(term.size());
        say(&alloc::format!("lin: terminal window \"{name}\" {w}x{h}, {} rows, {} columns\n", term.size().0, term.size().1));
        self.terms.push(TermWindow { win, tty, term, pid: 0, ended: false, changed: true, mods: 0 });
        Some(tty)
    }

    pub(crate) fn terminal_runs(&mut self, tty: usize, pid: Pid) {
        if let Some(t) = self.terms.iter_mut().find(|t| t.tty == tty) {
            t.pid = pid;
        }
    }

    fn terminals(&mut self, sys: &mut LinSystem<Vfs>, d: &mut Desktop, pictures: &mut Vec<Picture>) {
        let caps = input::caps_lock();
        self.terms.retain_mut(|t| {
            let mut close = false;
            if !d.is_hosted(t.win) {
                let (w, h) = t.term.pixels(); // the desktop is a new one
                t.win = d.host_open_for(None, b"Terminal", w, h, true, None, true);
                t.changed = true;
            }
            while let Some(e) = d.host_event(t.win) {
                match e {
                    HostEvent::Key { down: true, code } if t.ended => close |= code == 28 || code == 1 || code == 57,
                    HostEvent::Key { down: true, code } => {
                        let mut bytes = Vec::new();
                        crate::term::key_bytes(code, t.mods & MOD_SHIFT != 0, t.mods & MOD_CTRL != 0, caps, t.term.app_cursor(), &mut bytes);
                        if t.mods & MOD_ALT != 0 && !bytes.is_empty() {
                            bytes.insert(0, 0x1b); // Alt sends Escape first
                        }
                        if !bytes.is_empty() {
                            sys.terminal_input(t.tty, &bytes);
                        }
                    }
                    HostEvent::Resize { w, h } => {
                        t.term.resize(w, h);
                        sys.terminal_resize(t.tty, t.term.size());
                        t.changed = true;
                    }
                    HostEvent::Modifiers(m) => t.mods = m,
                    HostEvent::Close => close = true,
                    _ => {}
                }
            }
            let out = sys.terminal_output(t.tty);
            if !out.is_empty() {
                t.term.write(&out);
                t.changed = true;
            }
            let answer = t.term.take_answer();
            if !answer.is_empty() {
                sys.terminal_input(t.tty, &answer);
            }
            if !t.ended && t.pid != 0 && sys.process(t.pid).is_none_or(|p| p.exit.is_some()) {
                t.ended = true;
                t.term.write(b"\r\n[finished - press Enter to close]");
                t.changed = true;
            }
            if close {
                sys.close_terminal(t.tty);
                d.host_close(t.win);
                return false;
            }
            if core::mem::take(&mut t.changed) {
                let (w, h) = t.term.pixels();
                let mut px = alloc::vec![0u32; (w * h) as usize];
                t.term.draw(&mut px, w, h);
                pictures.push(Picture { win: t.win, w, h, area: Rect::new(0, 0, w, h), content: Content::Pixels(px) });
            }
            true
        });
    }

    // ---------------------------------------------------------------- the LoOS API for Linux programs

    /// Windows made through `liblooswin`: win32k draws them, each into a window of the shell.
    pub(crate) fn bridge(&mut self, desk: &mut loos_win32k::Win32k, d: &mut Desktop, screen: (i32, i32)) {
        let tops = desk.top_levels();
        if tops.is_empty() && self.bridge.is_empty() {
            return;
        }
        let mut frame = alloc::vec![0u32; (screen.0 * screen.1) as usize];
        desk.compose(&mut frame);
        let whole = Rect::new(0, 0, screen.0, screen.1);
        for &h in &tops {
            let Ok(r) = desk.get_window_rect(h) else { continue };
            let r = Rect::new(r.left, r.top, r.right - r.left, r.bottom - r.top);
            if r.w <= 0 || r.h <= 0 || r.x < whole.x || r.y < whole.y || r.x + r.w > whole.w || r.y + r.h > whole.h {
                continue;
            }
            let win = *self.bridge.entry(h).or_insert_with(|| d.host_open_for(None, b"LoOS application", r.w, r.h, true, Some((r.x, r.y)), false));
            let px: Vec<u32> = (r.y..r.y + r.h).flat_map(|y| frame[(y * whole.w + r.x) as usize..][..r.w as usize].iter().map(|p| p | 0xff00_0000)).collect();
            d.host_frame(win, r.w, r.h, Rect::new(0, 0, r.w, r.h), &px);
        }
        self.bridge.retain(|h, win| {
            let there = tops.contains(h);
            if !there {
                d.host_close(*win);
            }
            there
        });
    }

    /// Closes every window (the module goes).
    pub(crate) fn close(&mut self, d: &mut Desktop) {
        self.shown.values().map(|s| s.win).chain(self.terms.iter().map(|t| t.win)).chain(self.bridge.values().copied()).for_each(|w| d.host_close(w));
        (self.shown, self.terms, self.bridge) = Default::default();
    }
}
