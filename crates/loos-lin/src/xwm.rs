//! Programs for X11, the display system before Wayland (Steam, VLC, everything in Java, most older programs), run on
//! `Xwayland`, an X server that shows each X window as a Wayland surface. It wants a window manager, which this is: it
//! speaks the X11 protocol as a client, decides about windows, and tells the Wayland server ([`Server`]) which surface is
//! which window.
use crate::wayland::{Placement, Server, XEvent, XWindow};
use alloc::collections::{BTreeMap, VecDeque};
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

const ATOMS: [&str; 30] = [
    "WM_S0", "_NET_WM_CM_S0", "WL_SURFACE_ID", "WL_SURFACE_SERIAL", "WM_PROTOCOLS", "WM_DELETE_WINDOW", "WM_TAKE_FOCUS", "WM_STATE", "UTF8_STRING", "_NET_WM_NAME",
    "_NET_SUPPORTED", "_NET_SUPPORTING_WM_CHECK", "_NET_ACTIVE_WINDOW", "_NET_WM_STATE", "_NET_WM_STATE_FULLSCREEN", "_NET_WM_STATE_MAXIMIZED_VERT", "_NET_WM_STATE_MAXIMIZED_HORZ",
    "_MOTIF_WM_HINTS", "_NET_WM_MOVERESIZE", "_NET_CLOSE_WINDOW", "_NET_WM_WINDOW_TYPE", "CLIPBOARD", "TARGETS", "_LOOS_SELECTION", "_NET_CLIENT_LIST", "_NET_WORKAREA", "_NET_WM_PID", "_NET_FRAME_EXTENTS",
    "_NET_CURRENT_DESKTOP", "_NET_NUMBER_OF_DESKTOPS",
];
/// Predefined atoms.
const ATOM: u32 = 4;
const CARDINAL: u32 = 6;
const STRING: u32 = 31;
const WINDOW: u32 = 33;
const WM_NAME: u32 = 39;
const WM_CLASS: u32 = 67;
const WM_TRANSIENT_FOR: u32 = 68;

/// What an answer from the server is to.
#[derive(Clone, Copy, Debug)]
enum Asked {
    Atom(usize),
    Composite,
    Property(u32, u32),
    /// Text of another program's selection.
    Selection,
}

#[derive(Debug, Default)]
struct Window {
    /// Places itself: menus, tooltips.
    itself: bool,
    at: (i32, i32),
    size: (i32, i32),
    mapped: bool,
    serial: Option<u64>,
    surface: Option<u32>,
    title: Vec<u8>,
    /// The title is from `_NET_WM_NAME`, which counts more than `WM_NAME`.
    utf8: bool,
    class: Vec<u8>,
    parent: u32,
    /// It draws its own title bar, or wants none.
    bare: bool,
    can_close: bool,
    takes_focus: bool,
}

/// The window manager's connection to the X server.
#[derive(Default)]
pub struct Xwm {
    data: Vec<u8>,
    out: Vec<u8>,
    ready: bool,
    seq: u16,
    asked: VecDeque<(u16, Asked)>,
    root: u32,
    base: u32,
    atoms: BTreeMap<&'static str, u32>,
    composite: u8,
    windows: BTreeMap<u32, Window>,
    /// The managed window that has the focus.
    focus: u32,
    /// The clipboard's text, for X programs that ask while the desktop has it.
    clip: Option<Vec<u8>>,
    /// Text that an X program put on the clipboard.
    copied: Option<Vec<u8>>,
}

fn u16_at(b: &[u8], at: usize) -> u16 {
    b.get(at..at + 2).map_or(0, |b| u16::from_le_bytes([b[0], b[1]]))
}
fn i16_at(b: &[u8], at: usize) -> i32 {
    i32::from(u16_at(b, at) as i16)
}
fn u32_at(b: &[u8], at: usize) -> u32 {
    b.get(at..at + 4).map_or(0, |b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
}

impl Xwm {
    /// Connects.
    pub fn new() -> Self {
        Xwm { out: vec![b'l', 0, 11, 0, 0, 0, 0, 0, 0, 0, 0, 0], ..Self::default() }
    }

    /// What is to be sent to the X server.
    pub fn take_out(&mut self) -> Vec<u8> {
        core::mem::take(&mut self.out)
    }

    /// Text an X program copied since the last call.
    pub fn take_copied(&mut self) -> Option<Vec<u8>> {
        self.copied.take()
    }

    /// The desktop's clipboard has new text, or none.
    pub fn set_clipboard(&mut self, text: Option<Vec<u8>>) {
        self.clip = text;
        self.own_clipboard();
    }
    /// It is always the window manager's: whoever takes it away has copied something.
    fn own_clipboard(&mut self) {
        if self.ready {
            let (me, sel) = (self.me(), self.atom("CLIPBOARD"));
            self.request(22, 0, &[me, sel, 0]);
        }
    }

    fn atom(&self, name: &str) -> u32 {
        self.atoms.get(name).copied().unwrap_or(0)
    }
    /// The window manager's own window.
    fn me(&self) -> u32 {
        self.base | 1
    }

    fn request_bytes(&mut self, op: u8, data: u8, body: &[u8]) {
        let words = 1 + body.len().div_ceil(4);
        self.out.extend([op, data]);
        self.out.extend((words as u16).to_le_bytes());
        self.out.extend(body);
        self.out.resize(self.out.len().next_multiple_of(4), 0);
        self.seq = self.seq.wrapping_add(1);
    }
    fn request(&mut self, op: u8, data: u8, words: &[u32]) {
        let body: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
        self.request_bytes(op, data, &body);
    }
    fn ask(&mut self, what: Asked) {
        self.asked.push_back((self.seq, what));
    }
    fn get_property(&mut self, window: u32, property: u32) {
        self.request(20, 0, &[window, property, 0, 0, 2048]);
        self.ask(Asked::Property(window, property));
    }
    fn set_property(&mut self, window: u32, property: u32, kind: u32, format: u8, data: &[u8]) {
        let n = data.len() / usize::from(format / 8);
        let mut b: Vec<u8> = [window, property, kind, u32::from(format), n as u32].iter().flat_map(|w| w.to_le_bytes()).collect();
        b.extend(data);
        self.request_bytes(18, 0, &b);
    }
    fn set_words(&mut self, window: u32, property: &str, kind: u32, words: &[u32]) {
        let data: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
        self.set_property(window, self.atom(property), kind, 32, &data);
    }
    fn send_event(&mut self, to: u32, mask: u32, event: &[u8; 32]) {
        let mut b: Vec<u8> = [to, mask].iter().flat_map(|w| w.to_le_bytes()).collect();
        b.extend(event);
        self.request_bytes(25, 0, &b);
    }
    /// A message of the `WM_PROTOCOLS` kind.
    fn protocol(&mut self, window: u32, what: &str) {
        let mut e = [0u8; 32];
        (e[0], e[1]) = (33, 32);
        for (at, v) in [(4, window), (8, self.atom("WM_PROTOCOLS")), (12, self.atom(what))] {
            e[at..at + 4].copy_from_slice(&v.to_le_bytes());
        }
        self.send_event(window, 0, &e);
    }
    /// `ConfigureWindow`: position and size (`None` stays), and to the top.
    fn configure(&mut self, window: u32, at: Option<(i32, i32)>, size: Option<(i32, i32)>, raise: bool) {
        let (mut mask, mut v) = (0u32, vec![window, 0]);
        for (bit, value) in [(1, at.map(|a| a.0)), (2, at.map(|a| a.1)), (4, size.map(|s| s.0.max(1))), (8, size.map(|s| s.1.max(1))), (0x40, raise.then_some(0))] {
            if let Some(value) = value {
                mask |= bit;
                v.push(value as u32);
            }
        }
        v[1] = mask;
        self.request(12, 0, &v);
    }

    /// Bytes from the X server. False: it is not one.
    pub fn feed(&mut self, bytes: &[u8], w: Option<&mut Server>) -> bool {
        self.data.extend(bytes);
        let mut none = None;
        let mut w = w.map_or(none.take(), Some);
        loop {
            let len = if self.root == 0 {
                8 + 4 * usize::from(u16_at(&self.data, 6))
            } else if matches!(self.data.first(), Some(1 | 35)) {
                32 + 4 * u32_at(&self.data, 4) as usize
            } else {
                32
            };
            if self.data.len() < len.max(8) {
                return true;
            }
            let m: Vec<u8> = self.data.drain(..len).collect();
            if self.root == 0 {
                if m[0] != 1 || !self.hello(&m) {
                    return false;
                }
            } else {
                self.message(&m, w.as_deref_mut());
            }
        }
    }

    fn hello(&mut self, m: &[u8]) -> bool {
        let screen = 40 + usize::from(u16_at(m, 24)).next_multiple_of(4) + 8 * usize::from(m[29]);
        (self.base, self.root) = (u32_at(m, 12), u32_at(m, screen));
        for (i, name) in ATOMS.iter().enumerate() {
            let mut b = (name.len() as u32).to_le_bytes().to_vec();
            b.extend(name.as_bytes());
            self.request_bytes(16, 0, &b);
            self.ask(Asked::Atom(i));
        }
        self.request_bytes(98, 0, b"\x09\0\0\0Composite");
        self.ask(Asked::Composite);
        self.root != 0
    }

    /// Everything needed is known: takes over the windows.
    fn begin(&mut self) {
        let (root, me) = (self.root, self.me());
        const REDIRECT: u32 = 1 << 20;
        const NOTIFY: u32 = 1 << 19;
        const PROPERTIES: u32 = 1 << 22;
        self.request(2, 0, &[root, 0x800, REDIRECT | NOTIFY | PROPERTIES]);
        if self.composite != 0 {
            self.request(self.composite, 0, &[0, 4]); // QueryVersion; its answer is nobody's
            self.request(self.composite, 2, &[root, 1]); // RedirectSubwindows, manual
        }
        // CreateWindow, input only
        let mut b: Vec<u8> = [me, root].iter().flat_map(|w| w.to_le_bytes()).collect();
        for v in [0u16, 0, 1, 1, 0, 2] {
            b.extend(v.to_le_bytes());
        }
        b.extend([0; 8]);
        self.request_bytes(1, 0, &b);
        for s in ["_NET_WM_CM_S0", "WM_S0"] {
            let s = self.atom(s);
            self.request(22, 0, &[me, s, 0]);
        }
        let (utf8, name) = (self.atom("UTF8_STRING"), self.atom("_NET_WM_NAME"));
        self.set_property(me, name, utf8, 8, b"LoOS");
        for w in [root, me] {
            self.set_words(w, "_NET_SUPPORTING_WM_CHECK", WINDOW, &[me]);
        }
        let known: Vec<u32> = ATOMS.iter().filter(|a| a.starts_with("_NET_") && **a != "_NET_WM_CM_S0").map(|a| self.atom(a)).collect();
        self.set_words(root, "_NET_SUPPORTED", ATOM, &known);
        self.set_words(root, "_NET_NUMBER_OF_DESKTOPS", CARDINAL, &[1]);
        self.set_words(root, "_NET_CURRENT_DESKTOP", CARDINAL, &[0]);
        self.ready = true;
        self.own_clipboard();
    }

    fn message(&mut self, m: &[u8], w: Option<&mut Server>) {
        match m[0] & 0x7f {
            0 => {
                let seq = u16_at(m, 2); // an error: no answer will come
                self.asked.retain(|a| a.0 != seq);
            }
            1 => {
                let seq = u16_at(m, 2);
                let Some(i) = self.asked.iter().position(|a| a.0 == seq) else { return };
                let (_, what) = self.asked.remove(i).unwrap();
                self.answer(m, what, w);
            }
            code => self.event(code, m, w),
        }
    }

    fn answer(&mut self, m: &[u8], what: Asked, w: Option<&mut Server>) {
        match what {
            Asked::Atom(i) => drop(self.atoms.insert(ATOMS[i], u32_at(m, 8))),
            Asked::Composite => {
                self.composite = if m[8] != 0 { m[9] } else { 0 };
                self.begin();
            }
            Asked::Property(id, property) => {
                let (format, n) = (usize::from(m[1]) / 8, u32_at(m, 16) as usize);
                let v = m.get(32..32 + format * n).unwrap_or(&[]).to_vec();
                self.property(id, property, &v);
                self.show(id, w);
            }
            Asked::Selection => {
                let (format, n) = (usize::from(m[1]) / 8, u32_at(m, 16) as usize);
                let text = m.get(32..32 + n).filter(|t| format == 1 && !t.is_empty() && Some(*t) != self.clip.as_deref());
                self.copied = text.map(<[u8]>::to_vec);
                self.own_clipboard();
            }
        }
    }

    fn property(&mut self, id: u32, property: u32, v: &[u8]) {
        let words: Vec<u32> = v.chunks_exact(4).map(|c| u32_at(c, 0)).collect();
        let (delete, focus) = (self.atom("WM_DELETE_WINDOW"), self.atom("WM_TAKE_FOCUS"));
        let (name, protocols, motif) = (self.atom("_NET_WM_NAME"), self.atom("WM_PROTOCOLS"), self.atom("_MOTIF_WM_HINTS"));
        let Some(win) = self.windows.get_mut(&id) else { return };
        if property == name && !v.is_empty() {
            (win.title, win.utf8) = (v.to_vec(), true);
        } else if property == WM_NAME && !win.utf8 {
            // Latin-1, unless it is UTF-8 all the same
            win.title = if core::str::from_utf8(v).is_ok() { v.to_vec() } else { v.iter().map(|b| *b as char).collect::<String>().into_bytes() };
        } else if property == WM_CLASS {
            // instance, class
            win.class = v.split(|c| *c == 0).nth(1).unwrap_or(&[]).to_vec();
        } else if property == WM_TRANSIENT_FOR {
            win.parent = words.first().copied().unwrap_or(0);
        } else if property == protocols {
            (win.can_close, win.takes_focus) = (words.contains(&delete), words.contains(&focus));
        } else if property == motif {
            win.bare = words.first().is_some_and(|f| f & 2 != 0) && words.get(2) == Some(&0);
        }
    }

    fn event(&mut self, code: u8, m: &[u8], w: Option<&mut Server>) {
        match code {
            16 => {
                // CreateNotify
                let id = u32_at(m, 8);
                if id == self.me() {
                    return;
                }
                self.windows.insert(id, Window { itself: m[22] != 0, at: (i16_at(m, 12), i16_at(m, 14)), size: (i16_at(m, 16), i16_at(m, 18)), ..Window::default() });
                self.request(2, 0, &[id, 0x800, 1 << 22]); // its properties
            }
            17 => {
                self.hide(u32_at(m, 8), w);
                self.windows.remove(&u32_at(m, 8));
                self.list_clients();
            }
            18 => {
                let id = u32_at(m, 8);
                self.hide(id, w);
                if let Some(win) = self.windows.get_mut(&id) {
                    (win.mapped, win.serial, win.surface) = (false, None, None);
                    if !win.itself {
                        self.set_state(id, 0);
                    }
                }
            }
            19 => {
                let id = u32_at(m, 8);
                if let Some(win) = self.windows.get_mut(&id) {
                    win.mapped = true;
                    win.itself = m[12] != 0;
                }
                self.ask_about(id);
                self.show(id, w);
            }
            20 => {
                // MapRequest
                let id = u32_at(m, 8);
                self.set_state(id, 1);
                self.request(8, 0, &[id]);
                self.list_clients();
            }
            22 => {
                // ConfigureNotify
                let id = u32_at(m, 8);
                let Some(win) = self.windows.get_mut(&id) else { return };
                let moved = win.at != (i16_at(m, 16), i16_at(m, 18));
                win.at = (i16_at(m, 16), i16_at(m, 18));
                win.size = (i16_at(m, 20), i16_at(m, 22));
                if moved && win.itself {
                    self.show(id, w);
                }
            }
            23 => {
                // ConfigureRequest: as it likes
                let (id, mask) = (u32_at(m, 8), u16_at(m, 26));
                let Some(win) = self.windows.get(&id) else { return };
                let pick = |bit: u16, new: i32, old: i32| if mask & bit != 0 { new } else { old };
                let at = (pick(1, i16_at(m, 16), win.at.0), pick(2, i16_at(m, 18), win.at.1));
                let size = (pick(4, i16_at(m, 20), win.size.0), pick(8, i16_at(m, 22), win.size.1));
                let same = (at, size) == (win.at, win.size);
                self.configure(id, Some(at), Some(size), false);
                if same {
                    self.say_place(id); // nothing changes, so the server says nothing: the program waits for word
                }
            }
            28 => {
                // PropertyNotify
                let (id, property) = (u32_at(m, 4), u32_at(m, 8));
                let known = [WM_NAME, WM_CLASS, WM_TRANSIENT_FOR, self.atom("_NET_WM_NAME"), self.atom("WM_PROTOCOLS"), self.atom("_MOTIF_WM_HINTS")];
                if self.windows.contains_key(&id) && m[16] == 0 && known.contains(&property) {
                    self.get_property(id, property);
                }
            }
            29 => {
                // SelectionClear: an X program has copied something
                if u32_at(m, 12) == self.atom("CLIPBOARD") {
                    self.fetch_clipboard();
                }
            }
            30 => self.selection_request(m),
            31 => {
                // SelectionNotify: the text is in our property
                let property = u32_at(m, 20);
                if property != 0 {
                    let me = self.me();
                    self.request(20, 1, &[me, property, 0, 0, 1 << 18]);
                    self.ask(Asked::Selection);
                }
            }
            33 => self.client_message(m, w),
            _ => {}
        }
    }

    fn client_message(&mut self, m: &[u8], w: Option<&mut Server>) {
        let (id, kind) = (u32_at(m, 4), u32_at(m, 8));
        let data = |i: usize| u32_at(m, 12 + 4 * i);
        let is = |name: &str| kind == self.atom(name);
        if is("WL_SURFACE_SERIAL") {
            if let Some(win) = self.windows.get_mut(&id) {
                win.serial = Some(u64::from(data(0)) | u64::from(data(1)) << 32);
            }
            self.show(id, w);
        } else if is("WL_SURFACE_ID") {
            if let Some(win) = self.windows.get_mut(&id) {
                win.surface = Some(data(0));
            }
            self.show(id, w);
        } else if is("_NET_ACTIVE_WINDOW") {
            if let (Some(w), Some(s)) = (w, self.windows.get(&id).and_then(|x| x.surface)) {
                w.x_activate(s);
            }
        } else if is("_NET_WM_MOVERESIZE") && data(2) == 8 {
            if let (Some(w), Some(s)) = (w, self.windows.get(&id).and_then(|x| x.surface)) {
                w.x_move(s);
            }
        } else if is("_NET_CLOSE_WINDOW") {
            self.close(id);
        } else if is("_NET_WM_STATE") {
            let full = self.atom("_NET_WM_STATE_FULLSCREEN");
            let on = data(0) == 1 || data(0) == 2; // add, toggle
            if [data(1), data(2)].contains(&full) {
                let state = if on { vec![full] } else { Vec::new() };
                self.set_words(id, "_NET_WM_STATE", ATOM, &state);
                if let Some(w) = w.filter(|_| on) {
                    self.configure(id, Some((0, 0)), Some((w.screen.0 as i32, w.screen.1 as i32)), true);
                }
            }
        }
    }

    // ---------------------------------------------------------------- windows

    fn set_state(&mut self, id: u32, state: u32) {
        let kind = self.atom("WM_STATE");
        self.set_words(id, "WM_STATE", kind, &[state, 0]);
    }

    fn list_clients(&mut self) {
        let list: Vec<u32> = self.windows.iter().filter(|(_, w)| !w.itself && w.mapped).map(|(i, _)| *i).collect();
        let root = self.root;
        self.set_words(root, "_NET_CLIENT_LIST", WINDOW, &list);
    }

    fn ask_about(&mut self, id: u32) {
        for p in [WM_NAME, WM_CLASS, WM_TRANSIENT_FOR, self.atom("_NET_WM_NAME"), self.atom("WM_PROTOCOLS"), self.atom("_MOTIF_WM_HINTS")] {
            self.get_property(id, p);
        }
    }

    /// Tells a program where its window is (`ConfigureNotify`).
    fn say_place(&mut self, id: u32) {
        let Some(win) = self.windows.get(&id) else { return };
        let mut e = [0u8; 32];
        e[0] = 22;
        e[4..8].copy_from_slice(&id.to_le_bytes());
        e[8..12].copy_from_slice(&id.to_le_bytes());
        for (i, v) in [win.at.0, win.at.1, win.size.0, win.size.1].into_iter().enumerate() {
            e[16 + 2 * i..18 + 2 * i].copy_from_slice(&(v as i16).to_le_bytes());
        }
        self.send_event(id, 1 << 17, &e);
    }

    /// Windows whose surfaces the server has learnt of meanwhile, and what the user did to windows.
    pub fn sync(&mut self, w: &mut Server) {
        for (surface, serial) in w.take_x_serials() {
            if let Some(id) = self.windows.iter().find(|(_, x)| x.serial == Some(serial)).map(|(i, _)| *i) {
                self.windows.get_mut(&id).unwrap().surface = Some(surface);
                self.show(id, Some(w));
            } else {
                w.keep_x_serial(surface, serial); // the X side of it comes later
            }
        }
        for (surface, e) in w.take_x_events() {
            let Some(id) = self.windows.iter().find(|(_, x)| x.surface == Some(surface)).map(|(i, _)| *i) else { continue };
            match e {
                XEvent::Focus => self.take_focus(id),
                XEvent::Resize(width, height, max) => {
                    let states = if max { vec![self.atom("_NET_WM_STATE_MAXIMIZED_VERT"), self.atom("_NET_WM_STATE_MAXIMIZED_HORZ")] } else { Vec::new() };
                    self.set_words(id, "_NET_WM_STATE", ATOM, &states);
                    self.configure(id, None, Some((width as i32, height as i32)), false);
                }
                XEvent::Close => self.close(id),
            }
        }
    }

    fn take_focus(&mut self, id: u32) {
        let Some(win) = self.windows.get(&id).filter(|w| !w.itself) else { return };
        if self.focus == id {
            return;
        }
        let takes = win.takes_focus;
        self.focus = id;
        self.request(42, 1, &[id, 0]); // SetInputFocus
        if takes {
            self.protocol(id, "WM_TAKE_FOCUS");
        }
        self.configure(id, None, None, true);
        let root = self.root;
        self.set_words(root, "_NET_ACTIVE_WINDOW", WINDOW, &[id]);
    }

    fn close(&mut self, id: u32) {
        match self.windows.get(&id) {
            Some(w) if w.can_close => self.protocol(id, "WM_DELETE_WINDOW"),
            Some(_) => self.request(113, 0, &[id]), // KillClient
            None => {}
        }
    }

    fn hide(&mut self, id: u32, w: Option<&mut Server>) {
        if self.focus == id {
            self.focus = 0;
        }
        if let (Some(s), Some(w)) = (self.windows.get(&id).and_then(|x| x.surface), w) {
            w.set_x_window(s, None);
        }
    }

    /// Shows a window, or tells the desktop what is new about it.
    fn show(&mut self, id: u32, w: Option<&mut Server>) {
        let (Some(win), Some(w)) = (self.windows.get(&id), w) else { return };
        let surface = win.surface.or_else(|| w.x_surface(win.serial?));
        let Some(surface) = surface.filter(|_| win.mapped && win.size.0 > 0) else { return };
        // Menus are next to the window they belong to, or the one in use.
        let near = [win.parent, self.focus].into_iter().find_map(|p| Some((self.windows.get(&p).filter(|_| p != id)?, p)));
        let placed = near.filter(|_| win.itself).and_then(|(p, _)| {
            let (x, y) = (win.at.0 - p.at.0, win.at.1 - p.at.1);
            Some(Placement { parent: p.surface?, x, y, flip_x: x, flip_y: y, adjust: 0 })
        });
        let shown = XWindow { title: win.title.clone(), class: win.class.clone(), toplevel: !win.itself, framed: !win.itself && !win.bare, placed };
        w.set_x_window(surface, Some(shown));
        self.windows.get_mut(&id).unwrap().surface = Some(surface);
    }

    // ---------------------------------------------------------------- the clipboard

    /// Asks the owner of the clipboard for its text.
    fn fetch_clipboard(&mut self) {
        let me = self.me();
        let v = [me, self.atom("CLIPBOARD"), self.atom("UTF8_STRING"), self.atom("_LOOS_SELECTION"), 0];
        self.request(24, 0, &v); // ConvertSelection
    }

    /// An X program wants the desktop's text.
    fn selection_request(&mut self, m: &[u8]) {
        let (time, who, selection, target, property) = (u32_at(m, 4), u32_at(m, 12), u32_at(m, 16), u32_at(m, 20), u32_at(m, 24));
        let property = if property == 0 { target } else { property };
        let (targets, utf8) = (self.atom("TARGETS"), self.atom("UTF8_STRING"));
        let text = self.clip.clone().filter(|_| selection == self.atom("CLIPBOARD"));
        let given = match text {
            Some(_) if target == targets => {
                let list: Vec<u8> = [targets, utf8, STRING].iter().flat_map(|a| a.to_le_bytes()).collect();
                self.set_property(who, property, ATOM, 32, &list);
                true
            }
            Some(t) if (target == utf8 || target == STRING) && t.len() < 200_000 => {
                self.set_property(who, property, target, 8, &t);
                true
            }
            _ => false,
        };
        let mut e = [0u8; 32];
        e[0] = 31;
        for (at, v) in [(4, time), (8, who), (12, selection), (16, target), (20, if given { property } else { 0 })] {
            e[at..at + 4].copy_from_slice(&v.to_le_bytes());
        }
        self.send_event(who, 0, &e);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The requests in `b`: operation and body.
    fn requests(b: &[u8]) -> Vec<(u8, Vec<u8>)> {
        let (mut v, mut at) = (Vec::new(), 0);
        while at < b.len() {
            let n = 4 * usize::from(u16_at(b, at + 2));
            v.push((b[at], b[at + 4..at + n].to_vec()));
            at += n;
        }
        v
    }
    fn event(code: u8, words: &[(usize, u32)]) -> Vec<u8> {
        let mut e = vec![0u8; 32];
        e[0] = code;
        for &(at, v) in words {
            e[at..at + 4].copy_from_slice(&v.to_le_bytes());
        }
        e
    }

    #[test]
    fn takes_over_and_shows_a_window() {
        let mut x = Xwm::new();
        assert_eq!(x.take_out().len(), 12);
        // Setup: vendor of 4 bytes, one format, one screen whose root is 0x55
        let mut hello = vec![0u8; 40 + 4 + 8 + 40];
        hello[0] = 1;
        let words = (hello.len() - 8) as u16 / 4;
        hello[6..8].copy_from_slice(&words.to_le_bytes());
        hello[12..16].copy_from_slice(&0x20_0000u32.to_le_bytes());
        (hello[24], hello[28], hello[29]) = (4, 1, 1);
        hello[52..56].copy_from_slice(&0x55u32.to_le_bytes());
        assert!(x.feed(&hello[..20], None) && x.feed(&hello[20..], None));
        let asked = requests(&x.take_out());
        assert_eq!(asked.iter().filter(|r| r.0 == 16).count(), ATOMS.len());
        for i in 0..=ATOMS.len() as u32 {
            let mut m = event(1, &[(8, 100 + i)]);
            m[2..4].copy_from_slice(&(i as u16 + 1).to_le_bytes());
            if i == ATOMS.len() as u32 {
                m[8..12].copy_from_slice(&[1, 142, 0, 0]);
            }
            assert!(x.feed(&m, None));
        }
        let begun = requests(&x.take_out());
        assert!(begun.iter().any(|r| r.0 == 142) && begun.iter().any(|r| r.0 == 2 && u32_at(&r.1, 0) == 0x55), "redirects the root's windows");
        // A window is made, wants to be shown, and is.
        let mut e = event(16, &[(4, 0x55), (8, 0x40_0001)]);
        e[16..20].copy_from_slice(&[200, 0, 100, 0]);
        x.feed(&e, None);
        x.feed(&event(20, &[(4, 0x55), (8, 0x40_0001)]), None);
        assert!(requests(&x.take_out()).iter().any(|r| r.0 == 8 && u32_at(&r.1, 0) == 0x40_0001));
        x.feed(&event(19, &[(4, 0x55), (8, 0x40_0001)]), None);
        assert!(x.windows[&0x40_0001].mapped);
        assert_eq!(requests(&x.take_out()).iter().filter(|r| r.0 == 20).count(), 6, "asks who it is");
        // It cannot be asked to close, so it is ended.
        x.close(0x40_0001);
        assert_eq!(requests(&x.take_out())[0].0, 113);
    }

    #[test]
    fn nonsense_from_the_server_is_refused() {
        assert!(!Xwm::new().feed(&[0; 64], None));
    }
}
