//! Wayland compositor protocol for the Linux layer.
//!
//! Transport-independent: the socket layer feeds each client `sendmsg` to
//! [`Server::receive_with_fds`] and drains encoded events (plus the fds that must travel with them)
//! with [`Server::take_events`] / [`Server::take_out_fds`]. Implements what real toolkits (GTK,
//! SDL, Firefox's widget layer) bind on a desktop compositor: wl_compositor/region/subcompositor,
//! wl_shm with live pools, wl_seat with pointer and keyboard, wl_output, xdg-shell (toplevels,
//! popups, positioners) and a data-device stub. Object ids are recycled through
//! `wl_display.delete_id`, and every event respects the version the client bound.

use crate::mem::SharedBuf;
use crate::sys::Bo;
use alloc::collections::{BTreeMap, VecDeque};
use alloc::rc::Rc;
use alloc::string::String;
use alloc::vec::Vec;

/// Protocol parsing or object-state failure (the connection is dropped, like `wl_display.error`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    /// The request header or payload is truncated/malformed.
    Malformed,
    /// The request references an unknown object.
    UnknownObject,
    /// The request is outside the implemented protocol.
    Unsupported,
    /// The request violates object lifecycle rules.
    InvalidState,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Iface {
    Display,
    Registry,
    Callback,
    Compositor,
    Region,
    Subcompositor,
    Subsurface,
    Shm,
    ShmPool,
    Buffer,
    Surface,
    Seat,
    Pointer,
    Keyboard,
    Touch,
    Output,
    XdgWmBase,
    XdgPositioner,
    XdgSurface,
    XdgToplevel,
    XdgPopup,
    DataDeviceManager,
    DataSource,
    DataDevice,
    DataOffer,
    DecorationManager,
    ToplevelDecoration,
    Viewporter,
    Viewport,
    Activation,
    ActivationToken,
    Dmabuf,
    DmabufParams,
    DmabufFeedback,
    RelativePointerManager,
    RelativePointer,
    PointerConstraints,
    LockedPointer,
    ConfinedPointer,
    XwaylandShell,
    XwaylandSurface,
}

#[derive(Debug, Default)]
struct Surface {
    pending: Option<u32>,
    attached: Option<u32>,
    frame_cbs: Vec<u32>,
    pending_cbs: Vec<u32>,
    xdg: Option<u32>,
    role_top: Option<u32>,
    /// It is a window of an X program.
    x: Option<XWindow>,
    /// Content of the last commit (`0xAARRGGBB`, premultiplied as wl_shm defines), width, height.
    pixels: Rc<Pixels>,
    size: (u32, u32),
    /// Subsurface role: parent surface and position relative to it.
    parent: Option<u32>,
    pos: (i32, i32),
    /// Subsurfaces stacked above this surface, bottom to top, and whether one came, went or moved since the last frame.
    children: Vec<u32>,
    restacked: bool,
    /// `wl_surface.enter` was sent: the surface is shown on the (single) output.
    entered: bool,
    /// `wp_viewport` (applied at commit): source rectangle in buffer pixels (x, y, w, h) and destination size.
    /// Wine's Wayland driver sizes every window through a viewport.
    view_src: Option<(u32, u32, u32, u32)>,
    view_dst: Option<(u32, u32)>,
    /// What the client said it changed since its last commit.
    damage: Option<Area>,
    /// Window surfaces: what the desktop has not fetched yet, and how the window was laid out when it last did
    /// (size, visible part).
    dirty: Option<Area>,
    /// The size of the last GPU buffer shown, whose pixels may still be on their way.
    coming: Option<(u32, u32)>,
    /// The GPU buffer shown as it is, its object and itself: the client has it back when the next one comes.
    held: Option<(u32, Rc<Bo>, Option<(u32, u32, bool)>)>,
    /// Window surfaces: where a GPU buffer was replaced by one like it, and nothing else changed.
    flipped: Option<Area>,
    laid: Option<((u32, u32), (u32, u32, u32, u32))>,
}

impl Surface {
    /// Whether a buffer of this size is shown as it is. A viewport that does that counts as none: Firefox always has one.
    fn plain(&self, (w, h): (u32, u32)) -> bool {
        self.view_src.is_none_or(|v| v == (0, 0, w, h)) && self.view_dst.is_none_or(|v| v == (w, h))
    }
}

/// What a surface shows. Frames that are being drawn share it; a commit meanwhile makes another one.
#[derive(Clone, Debug, Default)]
struct Pixels {
    px: Vec<u32>,
    /// Rows without a see-through pixel.
    solid: Vec<bool>,
}

/// A rectangle: left, top, and the first column and row after it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Area(i32, i32, i32, i32);

impl Area {
    const ALL: Area = Area(i32::MIN, i32::MIN, i32::MAX, i32::MAX);
    fn is_empty(self) -> bool {
        self.0 >= self.2 || self.1 >= self.3
    }
    fn and(self, o: Area) -> Area {
        Area(self.0.max(o.0), self.1.max(o.1), self.2.min(o.2), self.3.min(o.3))
    }
    /// The smallest one around both.
    fn with(self, o: Option<Area>) -> Area {
        o.map_or(self, |o| Area(self.0.min(o.0), self.1.min(o.1), self.2.max(o.2), self.3.max(o.3)))
    }
    fn moved(self, x: i32, y: i32) -> Area {
        Area(self.0.saturating_add(x), self.1.saturating_add(y), self.2.saturating_add(x), self.3.saturating_add(y))
    }
}

#[derive(Debug)]
struct Obj {
    iface: Iface,
    version: u32,
    surface: Option<u32>,
    pool: Option<Pool>,
    buffer: Option<Buffer>,
    surf: Option<Surface>,
    title: String,
    app_id: String,
    /// `xdg_surface.set_window_geometry` (x, y, w, h): the visible window inside the buffer
    /// (client-side shadows lie outside it).
    geometry: Option<(u32, u32, u32, u32)>,
    /// xdg_surface with a toplevel role whose first configure waits for the initial commit.
    awaiting_initial_commit: bool,
    /// xdg_positioner: the rules it collected. xdg_popup: the rules it was placed with.
    positioner: Option<Positioner>,
    /// xdg_popup: the parent's wl_surface and the popup's place relative to the parent's window geometry.
    placed: Option<Placement>,
    /// A toplevel that wants the whole screen.
    fullscreen: bool,
    /// wl_data_source: the MIME types it offers.
    mimes: Vec<String>,
    /// Relative pointer: the wl_pointer it follows. Pointer constraint: the wl_pointer it constrains.
    pointer: Option<u32>,
    /// `zwp_linux_buffer_params_v1`: the buffer, where the picture starts in it, and its stride.
    plane: Option<(Rc<Bo>, u32, u32)>,
}

/// `xdg_positioner` state: where a popup goes relative to an anchor rectangle on its parent.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Positioner {
    pub size: (i32, i32),
    pub anchor_rect: (i32, i32, i32, i32),
    /// xdg_positioner.anchor / gravity: 0 none, 1 top, 2 bottom, 3 left, 4 right, 5 top_left, 6 bottom_left,
    /// 7 top_right, 8 bottom_right.
    pub anchor: u32,
    pub gravity: u32,
    /// constraint_adjustment bits: 1 slide_x, 2 slide_y, 4 flip_x, 8 flip_y, 16 resize_x, 32 resize_y.
    pub adjust: u32,
    pub offset: (i32, i32),
}

/// Where a popup sits: relative to its parent's window geometry (what the client is told), plus the place it
/// takes when flipped, for the presenter to use when the first one runs off the screen.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Placement {
    /// The parent's wl_surface (a toplevel or another popup).
    pub parent: u32,
    pub x: i32,
    pub y: i32,
    pub flip_x: i32,
    pub flip_y: i32,
    /// constraint_adjustment of the positioner.
    pub adjust: u32,
}

impl Positioner {
    /// The popup rectangle's top-left for this anchor and gravity (xdg-shell rules).
    pub fn place(&self, anchor: u32, gravity: u32) -> (i32, i32) {
        let (ax, ay, aw, ah) = self.anchor_rect;
        let (w, h) = self.size;
        // the anchor point on the anchor rectangle
        let px = match anchor { 3 | 5 | 6 => ax, 4 | 7 | 8 => ax + aw, _ => ax + aw / 2 };
        let py = match anchor { 1 | 5 | 7 => ay, 2 | 6 | 8 => ay + ah, _ => ay + ah / 2 };
        // gravity: the direction the popup extends from that point
        let x = match gravity { 3 | 5 | 6 => px - w, 4 | 7 | 8 => px, _ => px - w / 2 };
        let y = match gravity { 1 | 5 | 7 => py - h, 2 | 6 | 8 => py, _ => py - h / 2 };
        (x + self.offset.0, y + self.offset.1)
    }
}

/// The opposite edge for flipping: top<->bottom (`vertical`) or left<->right.
fn flip(v: u32, vertical: bool) -> u32 {
    if vertical {
        match v { 1 => 2, 2 => 1, 5 => 6, 6 => 5, 7 => 8, 8 => 7, v => v }
    } else {
        match v { 3 => 4, 4 => 3, 5 => 7, 7 => 5, 6 => 8, 8 => 6, v => v }
    }
}

#[derive(Debug, Clone)]
struct Pool {
    buf: SharedBuf,
    size: usize,
}

#[derive(Clone, Debug)]
struct Buffer {
    pool: Pool,
    offset: usize,
    width: u32,
    height: u32,
    stride: u32,
    format: u32,
    /// The GPU's buffer behind `pool`: its pixels have to be fetched first.
    gpu: Option<Rc<Bo>>,
}

/// A GPU buffer that a client showed on a surface. Its pixels are on their way; then it goes to [`Server::fetched`].
#[derive(Debug)]
pub(crate) struct Fetch {
    surface: u32,
    buffer: u32,
    of: Buffer,
    area: Area,
    /// The client redrew all of it, or the surface had another size before.
    whole: bool,
}
impl Fetch {
    /// Which pixels to bring: the buffer, a part of the picture (x, y, width, height), and where the picture starts in the
    /// buffer, and the bytes from one row to the next.
    pub(crate) fn wanted(&self) -> (&Rc<Bo>, (u32, u32, u32, u32), u64, u32) {
        let a = self.area;
        (self.of.gpu.as_ref().expect("only GPU buffers are fetched"), (a.0 as u32, a.1 as u32, (a.2 - a.0) as u32, (a.3 - a.1) as u32), self.of.offset as u64, self.of.stride)
    }
}

/// A descriptor passed with requests: a file's page cache, or a pipe the host keeps (named by a token).
#[derive(Clone, Debug)]
pub enum InFd {
    File(SharedFd),
    /// Memory of the GPU's.
    Gpu(Rc<Bo>),
    /// The write end of a client pipe (`wl_data_offer.receive`): the host writes [`Server::take_clip_writes`] into it.
    Pipe(u32),
}

/// A descriptor to send with events.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OutFd {
    /// Open this file for the client.
    Path(String),
    /// A file with these bytes.
    Bytes(Vec<u8>),
    /// Make a pipe: the client gets the write end, the host reads the other (token from the event).
    Pipe(u32),
}

/// Text MIME types LoOS exchanges through the clipboard, preferred first.
pub const TEXT_MIMES: [&str; 5] = ["text/plain;charset=utf-8", "UTF8_STRING", "text/plain", "TEXT", "STRING"];

/// A file descriptor carried by `SCM_RIGHTS`: the file's live page cache.
#[derive(Clone, Debug)]
pub struct SharedFd {
    /// Shared pages of the file (also mapped by the client).
    pub buf: SharedBuf,
}

/// A committed wl_shm frame ready for compositor presentation.
#[derive(Clone, Debug)]
pub struct Frame {
    /// wl_surface object id (the window key).
    pub surface: u32,
    /// The window's width in pixels.
    pub width: u32,
    /// The window's height in pixels.
    pub height: u32,
    /// What changed: x, y, width, height.
    pub area: (u32, u32, u32, u32),
    /// The surfaces the window is made of, bottom to top.
    layers: Vec<Layer>,
    /// The GPU's pictures among them, bottom to top. [`Self::row`] has zeros in their place.
    pub pictures: Vec<GpuPicture>,
    /// The part of the window in which one of them is new.
    pub news: (u32, u32, u32, u32),
    /// `xdg_toplevel.set_title`.
    pub title: Vec<u8>,
    /// `xdg_toplevel.set_app_id`.
    pub app_id: Vec<u8>,
    /// False for popups/menus (no window decoration, no taskbar entry).
    pub toplevel: bool,
    /// The desktop draws a title bar and border around it: the program has none.
    pub framed: bool,
    /// `xdg_toplevel.set_fullscreen`: it wants the whole screen, without the taskbar.
    pub fullscreen: bool,
    /// A popup's place next to its parent ([`Placement`]).
    pub placed: Option<Placement>,
}

/// A window of an X program, as the window manager for those ([`crate::xwm`]) sees it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct XWindow {
    pub title: Vec<u8>,
    /// The program's name.
    pub class: Vec<u8>,
    /// False for menus and the like.
    pub toplevel: bool,
    /// It wants a title bar.
    pub framed: bool,
    /// A menu's place.
    pub placed: Option<Placement>,
}

/// What the user did to the window of an X program.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum XEvent {
    Focus,
    /// Width, height, and whether it is maximized.
    Resize(u32, u32, bool),
    Close,
}

/// A buffer of the GPU's in a window.
#[derive(Clone, Debug)]
pub struct GpuPicture {
    /// It stays the host's as long as somebody has this.
    pub bo: Rc<Bo>,
    /// Where it is in the window (x, y, width, height); parts may be outside.
    pub at: (i32, i32, i32, i32),
    /// If it is plain memory: bytes per row, where it starts, whether it has alpha.
    pub memory: Option<(u32, u32, bool)>,
}

/// A global advertised by the registry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Global {
    /// Registry numeric name.
    pub name: u32,
    /// Interface name.
    pub interface: &'static str,
    /// Maximum supported protocol version.
    pub version: u32,
}

const DMABUF: &str = "zwp_linux_dmabuf_v1";
/// Pixel formats GPU buffers may have (`AR24`, `XR24`), and their layouts: as the driver likes it, and row by row.
const GPU_FORMATS: [u32; 2] = [0x3432_5241, 0x3432_5258];
const GPU_LAYOUTS: [u64; 2] = [0x00ff_ffff_ffff_ffff, 0];
const GLOBALS: [(&str, u32, Iface); 15] = [
    ("wl_compositor", 5, Iface::Compositor),
    ("wl_subcompositor", 1, Iface::Subcompositor),
    ("wl_shm", 1, Iface::Shm),
    ("wl_seat", 7, Iface::Seat),
    ("wl_output", 4, Iface::Output),
    ("xdg_wm_base", 5, Iface::XdgWmBase),
    ("wl_data_device_manager", 3, Iface::DataDeviceManager),
    ("zxdg_decoration_manager_v1", 1, Iface::DecorationManager),
    ("wp_viewporter", 1, Iface::Viewporter),
    // Window activation (focus hand-over). Firefox marks its window active (and lets its tabs paint) only
    // after a token round trip through this protocol; every desktop compositor offers it.
    ("xdg_activation_v1", 1, Iface::Activation),
    // Relative motion and pointer capture: Wine's Wayland driver needs both for mouse look in games.
    ("zwp_relative_pointer_manager_v1", 1, Iface::RelativePointerManager),
    ("zwp_pointer_constraints_v1", 1, Iface::PointerConstraints),
    // Xwayland says with it which surface is which X window.
    ("xwayland_shell_v1", 1, Iface::XwaylandShell),
    // GPU buffers; only offered when there is a GPU.
    (DMABUF, 4, Iface::Dmabuf),
    ("wl_display", 0, Iface::Display), // sentinel, never advertised
];

/// Path of the XKB keymap sent to clients (generated into the rootfs); `/dev/null` means "no keymap".
pub const KEYMAP_PATH: &str = "/usr/share/loos/keymap.xkb";

/// One Wayland client connection.
pub struct Server {
    objects: BTreeMap<u32, Obj>,
    globals: Vec<Global>,
    events: Vec<u8>,
    out_fds: Vec<OutFd>,
    in_fds: VecDeque<InFd>,
    /// Text the desktop's clipboard holds: offered to this client while it has the keyboard focus.
    clip: Option<Vec<u8>>,
    /// The client's current selection source (it owns the clipboard until another selection replaces it).
    selection_source: Option<u32>,
    /// (pipe token, bytes) the host must write and close for `wl_data_offer.receive`.
    clip_writes: Vec<(u32, Vec<u8>)>,
    next_token: u32,
    next_server_id: u32,
    closed: Vec<u32>,
    /// Window surfaces whose client asked for an interactive move (`xdg_toplevel.move`).
    moves: Vec<u32>,
    /// Surfaces a client asked to activate (`xdg_activation_v1.activate`).
    activations: Vec<u32>,
    serial: u32,
    /// Client-area size a maximized window gets (the output minus the window frame LoOS draws).
    pub work_area: (u32, u32),
    /// (width, height) of the output.
    pub screen: (u32, u32),
    /// Keymap file size (bytes) for `wl_keyboard.keymap`; 0 sends `no_keymap`.
    pub keymap_size: u32,
    pointer_focus: Option<u32>,
    key_focus: Option<u32>,
    /// Last pointer position in surface coordinates (surface, x, y), for relative-pointer deltas.
    last_motion: Option<(u32, i32, i32)>,
    /// Active pointer constraint: (constraint object, surface, pointer, locked).
    constraint: Option<(u32, u32, u32, bool)>,
    time_ms: u32,
    /// GPU buffers shown since the last [`Server::take_fetches`].
    fetches: Vec<Fetch>,
    /// The screen is the GPU's: its buffers are shown without fetching them.
    pub direct: bool,
    /// Surfaces of X windows and their numbers, and what happened to those windows, for the window manager.
    x_serials: Vec<(u32, u64)>,
    x_events: Vec<(u32, XEvent)>,
}

impl Default for Server {
    fn default() -> Self {
        Self::new()
    }
}

impl Server {
    /// Whether the desktop has something to fetch: a frame, or a window that moves, closes or wants the focus.
    pub fn has_news(&self) -> bool {
        !(!self.objects.values().any(|o| o.surf.as_ref().is_some_and(|s| s.dirty.is_some() || s.flipped.is_some())) && self.closed.is_empty() && self.moves.is_empty() && self.activations.is_empty())
    }

    /// A fresh connection (object 1 is `wl_display`).
    pub fn new() -> Self {
        let mut objects = BTreeMap::new();
        objects.insert(1, new_obj(Iface::Display, 1));
        let globals = GLOBALS.iter().filter(|g| g.1 > 0 && g.0 != DMABUF).enumerate().map(|(i, g)| Global { name: i as u32 + 1, interface: g.0, version: g.1 }).collect();
        Self { objects, globals, events: Vec::new(), out_fds: Vec::new(), in_fds: VecDeque::new(), clip: None, selection_source: None, clip_writes: Vec::new(), next_token: 1, next_server_id: 0xff00_0000, closed: Vec::new(), moves: Vec::new(), activations: Vec::new(), serial: 1, screen: (1024, 768), work_area: (1024, 720), keymap_size: 0, pointer_focus: None, key_focus: None, last_motion: None, constraint: None, time_ms: 0, fetches: Vec::new(), direct: false, x_serials: Vec::new(), x_events: Vec::new() }
    }

    /// Lets clients show GPU buffers. Before the first request.
    pub fn offer_gpu(&mut self) {
        self.globals.push(Global { name: self.globals.len() as u32 + 1, interface: DMABUF, version: 4 });
    }

    /// The globals `wl_registry.global` advertises.
    pub fn globals(&self) -> &[Global] {
        &self.globals
    }

    /// Feeds requests without fds.
    pub fn receive(&mut self, bytes: &[u8]) -> Result<(), Error> {
        self.receive_with_fds(bytes, &[])
    }

    /// Feeds one `sendmsg` worth of requests plus its `SCM_RIGHTS` fds (consumed in order).
    pub fn receive_with_fds(&mut self, bytes: &[u8], fds: &[SharedFd]) -> Result<(), Error> {
        self.receive_with(bytes, fds.iter().cloned().map(InFd::File).collect())
    }

    /// Like [`Server::receive_with_fds`], with pipes among the descriptors.
    pub fn receive_with(&mut self, bytes: &[u8], fds: Vec<InFd>) -> Result<(), Error> {
        self.in_fds.extend(fds);
        let mut off = 0;
        while off < bytes.len() {
            if bytes.len() - off < 8 {
                return Err(Error::Malformed);
            }
            let object = get_u32(&bytes[off..])?;
            let word = get_u32(&bytes[off + 4..])?;
            let size = (word >> 16) as usize;
            if size < 8 || size % 4 != 0 || size > bytes.len() - off {
                return Err(Error::Malformed);
            }
            self.request(object, (word & 0xffff) as u16, &bytes[off + 8..off + size])?;
            off += size;
        }
        Ok(())
    }

    /// Takes encoded events.
    pub fn take_events(&mut self) -> Vec<u8> {
        core::mem::take(&mut self.events)
    }

    /// Paths of files whose fds must accompany the events just taken (in order).
    pub fn take_out_fds(&mut self) -> Vec<OutFd> {
        core::mem::take(&mut self.out_fds)
    }

    /// The desktop clipboard changed (`None`: empty, or it now holds this client's own selection). The client with
    /// the keyboard focus is offered the text; a selection this client owned is cancelled.
    pub fn set_clipboard(&mut self, text: Option<Vec<u8>>, own: bool) {
        if !own {
            if let Some(src) = self.selection_source.take() {
                if self.objects.contains_key(&src) {
                    self.event(src, 2, &[]); // wl_data_source.cancelled
                }
            }
        }
        self.clip = text;
        self.offer_selection();
    }

    /// (pipe token, text) the host writes into the client's pipe and then closes (`wl_data_offer.receive`).
    pub fn take_clip_writes(&mut self) -> Vec<(u32, Vec<u8>)> {
        core::mem::take(&mut self.clip_writes)
    }

    /// Tells every data device of this client what the selection is: a fresh offer of the desktop's text, or none.
    fn offer_selection(&mut self) {
        if self.key_focus.is_none() {
            return;
        }
        for dev in self.with(Iface::DataDevice) {
            let offer = match &self.clip {
                Some(_) => {
                    let id = self.next_server_id;
                    self.next_server_id += 1;
                    let version = self.objects[&dev].version;
                    self.objects.insert(id, new_obj(Iface::DataOffer, version));
                    self.event(dev, 0, &words(&[id])); // data_offer
                    for m in TEXT_MIMES {
                        let mut b = Vec::new();
                        put_string(&mut b, m);
                        self.event(id, 0, &b); // wl_data_offer.offer
                    }
                    id
                }
                None => 0,
            };
            self.event(dev, 5, &words(&[offer])); // selection
        }
    }

    /// What changed in each window since the last call, for presentation.
    pub fn take_frames(&mut self) -> Vec<Frame> {
        let roots: Vec<u32> = self.objects.iter().filter(|(_, o)| o.surf.as_ref().is_some_and(|s| s.dirty.is_some() || s.flipped.is_some())).map(|(&k, _)| k).collect();
        roots.into_iter().filter_map(|r| self.compose(r)).collect()
    }

    /// The desktop has nothing of the window `surface` any more: the next frame is a whole one.
    pub fn redraw(&mut self, surface: u32) {
        if let Some(s) = self.objects.get_mut(&surface).and_then(|o| o.surf.as_mut()) {
            s.dirty = Some(Area::ALL);
        }
    }

    /// Window surfaces whose client started an interactive move since the last call.
    pub fn take_moves(&mut self) -> Vec<u32> {
        core::mem::take(&mut self.moves)
    }

    /// Surfaces whose clients asked to be activated since the last call.
    pub fn take_activations(&mut self) -> Vec<u32> {
        core::mem::take(&mut self.activations)
    }

    /// Surfaces whose toplevel/popup role ended (their windows should go away).
    pub fn take_closed(&mut self) -> Vec<u32> {
        core::mem::take(&mut self.closed)
    }

    /// True while any surface has a `wl_surface.frame` callback waiting for a presentation.
    pub fn has_pending_frame_callbacks(&self) -> bool {
        self.objects.values().any(|o| o.surf.as_ref().is_some_and(|s| !s.frame_cbs.is_empty() || !s.pending_cbs.is_empty()))
    }

    /// The compositor showed the last frames: fire pending `wl_surface.frame` callbacks.
    ///
    /// Both committed callbacks (`frame_cbs`, moved by `commit`) and merely requested ones
    /// (`pending_cbs`) fire: vsync-paced clients (Firefox/WebRender) request the callback and
    /// only then draw+commit, so a callback that waits for a commit first would deadlock the
    /// paint transaction. One presentation tick answers every callback requested before it.
    pub fn frames_presented(&mut self, time_ms: u32) {
        self.time_ms = time_ms;
        let ids: Vec<u32> = self.objects.iter().filter(|(_, o)| o.surf.as_ref().is_some_and(|s| !s.frame_cbs.is_empty() || !s.pending_cbs.is_empty())).map(|(&k, _)| k).collect();
        for id in ids {
            let surf = self.objects.get_mut(&id).unwrap().surf.as_mut().unwrap();
            let mut cbs = core::mem::take(&mut surf.frame_cbs);
            cbs.extend(core::mem::take(&mut surf.pending_cbs));
            for cb in cbs {
                self.done(cb, time_ms);
            }
        }
    }

    /// The window manager gave the toplevel showing `surface` this size (snap, maximize, restore): send a configure so
    /// the client draws at it. `maximized` adds the maximized state (toolkits then drop their resize margins).
    pub fn resize(&mut self, surface: u32, w: u32, h: u32, maximized: bool) {
        if self.x_event(surface, XEvent::Resize(w, h, maximized)) {
            return;
        }
        let Some(top) = self.objects.get(&surface).and_then(|o| o.surf.as_ref()).and_then(|s| s.role_top) else { return };
        if let Some(xdg) = self.objects.get(&top).and_then(|o| o.surface) {
            self.configure_toplevel_as(xdg, top, (w, h), maximized.then_some(1));
        }
    }

    /// Ask the toplevel showing `surface` to close (the user clicked the window's close button).
    pub fn close(&mut self, surface: u32) {
        if self.x_event(surface, XEvent::Close) {
            return;
        }
        if let Some(top) = self.objects.get(&surface).and_then(|o| o.surf.as_ref()).and_then(|s| s.role_top) {
            self.event(top, 1, &[]);
        }
    }

    /// Notes `e` if `surface` is the window of an X program.
    fn x_event(&mut self, surface: u32, e: XEvent) -> bool {
        let is = self.objects.get(&surface).and_then(|o| o.surf.as_ref()).is_some_and(|s| s.x.is_some());
        if is {
            self.x_events.push((surface, e));
        }
        is
    }
    pub(crate) fn take_x_events(&mut self) -> Vec<(u32, XEvent)> {
        core::mem::take(&mut self.x_events)
    }
    /// Surfaces that got a number since the last call.
    pub(crate) fn take_x_serials(&mut self) -> Vec<(u32, u64)> {
        core::mem::take(&mut self.x_serials)
    }
    pub(crate) fn keep_x_serial(&mut self, surface: u32, serial: u64) {
        if self.objects.contains_key(&surface) {
            self.x_serials.push((surface, serial));
        }
    }
    /// The surface with a number.
    pub(crate) fn x_surface(&mut self, serial: u64) -> Option<u32> {
        let i = self.x_serials.iter().position(|s| s.1 == serial)?;
        Some(self.x_serials.swap_remove(i).0)
    }
    pub(crate) fn x_activate(&mut self, surface: u32) {
        self.activations.push(surface);
    }
    pub(crate) fn x_move(&mut self, surface: u32) {
        self.moves.push(surface);
    }
    /// Surface `surface` is this window of an X program, or none any more.
    pub(crate) fn set_x_window(&mut self, surface: u32, window: Option<XWindow>) {
        let Some(s) = self.objects.get_mut(&surface).and_then(|o| o.surf.as_mut()) else { return };
        if s.x == window {
            return;
        }
        s.x = window;
        if s.x.is_none() {
            s.dirty = None;
            self.closed.push(surface);
        } else if s.size.0 > 0 {
            s.dirty = Some(Area::ALL);
        }
    }

    /// Pointer moved to surface-local (x, y) over `surface`.
    pub fn pointer_motion(&mut self, surface: u32, x: i32, y: i32, time_ms: u32) {
        // The window shown on screen is cropped to the xdg window geometry; the surface's own
        // coordinates include the client's shadow margin in front of it.
        let (gx, gy) = self.geometry_origin(surface);
        let (fx, fy) = (((x + gx) * 256) as u32, ((y + gy) * 256) as u32);
        // Relative motion is what a captured pointer (games) reads; the delta is in surface coordinates,
        // which differ from the window geometry by a constant offset.
        let previous = self.last_motion;
        self.last_motion = Some((surface, x, y));
        let (dx, dy) = match previous {
            Some((s, px, py)) if s == surface => (x - px, y - py),
            _ => (0, 0),
        };
        self.send_relative(dx, dy, time_ms);
        let pointers = self.with(Iface::Pointer);
        if self.pointer_focus != Some(surface) {
            let serial = self.next_serial();
            for &p in &pointers {
                if let Some(old) = self.pointer_focus.filter(|o| self.objects.contains_key(o)) {
                    self.event(p, 1, &words(&[serial, old]));
                }
                self.event(p, 0, &words(&[serial, surface, fx, fy]));
            }
            self.pointer_focus = Some(surface);
        }
        let locked = self.constraint.is_some_and(|(_, s, _, locked)| locked && s == surface);
        for &p in &pointers {
            if !locked {
                self.event(p, 2, &words(&[time_ms, fx, fy]));
            }
            self.pointer_frame(p);
        }
    }

    /// Send relative motion for a raw mouse delta (a captured/locked pointer), without moving the cursor.
    pub fn pointer_relative(&mut self, surface: u32, dx: i32, dy: i32, time_ms: u32) {
        if self.pointer_focus == Some(surface) {
            self.send_relative(dx, dy, time_ms);
        }
    }

    /// The surface currently holding a locked pointer (game mouse capture), if any.
    pub fn captured(&self) -> Option<u32> {
        self.constraint.filter(|&(_, _, _, locked)| locked).map(|(_, s, _, _)| s)
    }

    fn send_relative(&mut self, dx: i32, dy: i32, time_ms: u32) {
        let relative = self.with(Iface::RelativePointer);
        if relative.is_empty() {
            return;
        }
        let time_us = time_ms as u64 * 1_000;
        let fixed = |v: i32| ((v as i64) * 256) as i32 as u32;
        for r in relative {
            self.event(r, 0, &words(&[(time_us >> 32) as u32, time_us as u32, fixed(dx), fixed(dy), fixed(dx), fixed(dy)]));
        }
    }

    /// Top-left of the window geometry inside `surface` (0,0 without one).
    fn geometry_origin(&self, surface: u32) -> (i32, i32) {
        self.objects
            .get(&surface)
            .and_then(|o| o.surf.as_ref())
            .and_then(|s| s.xdg)
            .and_then(|x| self.objects.get(&x))
            .and_then(|o| o.geometry)
            .map_or((0, 0), |g| (g.0 as i32, g.1 as i32))
    }

    /// Mouse button (Linux `BTN_*` code) pressed or released over the focused surface.
    pub fn pointer_button(&mut self, button: u32, pressed: bool, time_ms: u32) {
        if self.pointer_focus.is_none() {
            return;
        }
        let serial = self.next_serial();
        for p in self.with(Iface::Pointer) {
            self.event(p, 3, &words(&[serial, time_ms, button, pressed as u32]));
            self.pointer_frame(p);
        }
        if pressed {
            if let Some(s) = self.pointer_focus {
                self.keyboard_focus(s);
            }
        }
    }

    /// Vertical wheel: `clicks` notches (positive = down).
    pub fn pointer_axis(&mut self, clicks: i32, time_ms: u32) {
        for p in self.with(Iface::Pointer) {
            if self.objects.get(&p).is_some_and(|o| o.version >= 5) {
                self.event(p, 6, &words(&[0])); // axis_source: a wheel
                self.event(p, 8, &words(&[0, clicks as u32])); // axis_discrete
            }
            self.event(p, 4, &words(&[time_ms, 0, (clicks * 15 * 256) as u32])); // as far as libinput says for a notch
            self.pointer_frame(p);
        }
    }

    /// Give keyboard focus to `surface`.
    pub fn keyboard_focus(&mut self, surface: u32) {
        if self.key_focus != Some(surface) {
            self.x_event(surface, XEvent::Focus);
        }
        if self.key_focus == Some(surface) {
            return;
        }
        let serial = self.next_serial();
        for k in self.with(Iface::Keyboard) {
            if let Some(old) = self.key_focus.filter(|o| self.objects.contains_key(o)) {
                self.event(k, 2, &words(&[serial, old]));
            }
            let mut b = words(&[serial, surface]);
            put_u32(&mut b, 0); // empty pressed-keys array
            self.event(k, 1, &b);
            self.event(k, 4, &words(&[serial, 0, 0, 0, 0]));
        }
        self.key_focus = Some(surface);
        self.offer_selection(); // the client with the keyboard learns what the clipboard holds
    }

    /// Key event (Linux evdev keycode) for the focused surface, plus the resulting modifier masks.
    pub fn key(&mut self, code: u32, pressed: bool, mods: (u32, u32, u32), time_ms: u32) {
        if self.key_focus.is_none() {
            return;
        }
        let serial = self.next_serial();
        for k in self.with(Iface::Keyboard) {
            self.event(k, 3, &words(&[serial, time_ms, code, pressed as u32]));
            self.event(k, 4, &words(&[serial, mods.0, mods.1, mods.2, 0]));
        }
    }

    fn pointer_frame(&mut self, p: u32) {
        if self.objects.get(&p).is_some_and(|o| o.version >= 5) {
            self.event(p, 5, &[]);
        }
    }

    fn with(&self, iface: Iface) -> Vec<u32> {
        self.objects.iter().filter(|(_, o)| o.iface == iface).map(|(&k, _)| k).collect()
    }

    fn next_serial(&mut self) -> u32 {
        self.serial = self.serial.wrapping_add(1).max(1);
        self.serial
    }

    fn new_id(&mut self, p: &[u8], at: usize, iface: Iface, parent: u32) -> Result<u32, Error> {
        let id = get_u32(p.get(at..).ok_or(Error::Malformed)?)?;
        let version = self.objects.get(&parent).map_or(1, |o| o.version);
        self.insert(id, iface, version)?;
        Ok(id)
    }

    fn destroy(&mut self, id: u32) {
        if let Some(o) = self.objects.remove(&id) {
            match o.iface {
                Iface::XdgToplevel | Iface::XdgPopup => {
                    if let Some(s) = self.surface_of_role(id) {
                        self.closed.push(s);
                    }
                }
                Iface::Surface => {
                    self.closed.push(id);
                    if self.pointer_focus == Some(id) {
                        self.pointer_focus = None;
                    }
                    if self.key_focus == Some(id) {
                        self.key_focus = None;
                    }
                    if self.last_motion.is_some_and(|(s, _, _)| s == id) {
                        self.last_motion = None;
                    }
                    if self.constraint.is_some_and(|(_, s, _, _)| s == id) {
                        self.constraint = None;
                    }
                }
                Iface::Pointer => {
                    if self.constraint.is_some_and(|(_, _, p, _)| p == id) {
                        self.constraint = None;
                    }
                }
                Iface::LockedPointer | Iface::ConfinedPointer => {
                    if self.constraint.is_some_and(|(c, _, _, _)| c == id) {
                        self.constraint = None;
                    }
                }
                _ => {}
            }
        }
        self.event(1, 1, &words(&[id]));
    }

    /// `wl_buffer.release`: the compositor no longer reads the buffer.
    fn release_buffer(&mut self, buffer: u32) {
        if self.objects.get(&buffer).is_some_and(|o| o.iface == Iface::Buffer) {
            self.event(buffer, 0, &[]);
        }
    }

    /// wl_surface behind an xdg_toplevel/xdg_popup.
    fn surface_of_role(&self, role: u32) -> Option<u32> {
        let xdg = self.objects.iter().find(|(_, o)| o.iface == Iface::XdgSurface && o.surf.as_ref().is_some_and(|s| s.role_top == Some(role))).map(|(&k, _)| k)?;
        self.objects.get(&xdg)?.surface
    }

    fn done(&mut self, cb: u32, data: u32) {
        if self.objects.remove(&cb).is_some() {
            self.event(cb, 0, &words(&[data]));
            self.event(1, 1, &words(&[cb]));
        }
    }

    fn request(&mut self, object: u32, op: u16, p: &[u8]) -> Result<(), Error> {
        let iface = self.objects.get(&object).ok_or(Error::UnknownObject)?.iface;
        use Iface::*;
        match (iface, op) {
            (Display, 0) => {
                let cb = self.new_id(p, 0, Callback, object)?;
                let s = self.serial;
                self.done(cb, s);
            }
            (Display, 1) => {
                let reg = self.new_id(p, 0, Registry, object)?;
                for g in self.globals.clone() {
                    let mut b = words(&[g.name]);
                    put_string(&mut b, g.interface);
                    put_u32(&mut b, g.version);
                    self.event(reg, 0, &b);
                }
            }
            (Registry, 0) => self.bind(p)?,
            (XwaylandShell, 1) => {
                let id = self.new_id(p, 0, XwaylandSurface, object)?;
                self.objects.get_mut(&id).unwrap().surface = Some(get_u32(p.get(4..).ok_or(Error::Malformed)?)?);
            }
            (XwaylandSurface, 0) => {
                let serial = u64::from(get_u32(p)?) | u64::from(get_u32(p.get(4..).ok_or(Error::Malformed)?)?) << 32;
                if let Some(s) = self.objects[&object].surface {
                    self.x_serials.push((s, serial));
                }
            }
            (XwaylandShell, 0) | (XwaylandSurface, 1) => self.destroy(object),
            (Compositor, 0) => {
                let id = self.new_id(p, 0, Surface, object)?;
                self.objects.get_mut(&id).unwrap().surf = Some(self::Surface::default());
                if self.objects[&id].version >= 6 {
                    self.event(id, 2, &words(&[1]));
                }
            }
            (Compositor, 1) => {
                self.new_id(p, 0, Region, object)?;
            }
            (Region, 0) | (Buffer, 0) | (XdgPositioner, 0) | (DataSource, 1) | (ToplevelDecoration, 0) | (Subcompositor, 0) | (DecorationManager, 0) | (XdgWmBase, 0) | (Viewporter, 0) => self.destroy(object),
            (Pointer, 1) | (Keyboard, 0) | (Touch, 0) | (Seat, 3) | (Output, 0) | (DataDevice, 2) | (Shm, 1) | (DataDeviceManager, 2) => self.destroy(object),
            (Region, 1) | (Region, 2) => {}
            (Subcompositor, 1) => {
                // get_subsurface(id, surface, parent)
                let id = self.new_id(p, 0, Subsurface, object)?;
                let surface = get_u32(p.get(4..).ok_or(Error::Malformed)?)?;
                let parent = get_u32(p.get(8..).ok_or(Error::Malformed)?)?;
                if !self.objects.get(&surface).is_some_and(|o| o.surf.is_some()) || !self.objects.get(&parent).is_some_and(|o| o.surf.is_some()) {
                    return Err(Error::InvalidState);
                }
                self.objects.get_mut(&id).unwrap().surface = Some(surface);
                self.surf(surface).parent = Some(parent);
                let s = self.surf(parent);
                s.children.push(surface);
                s.restacked = true;
            }
            (Subsurface, 0) => {
                if let Some(child) = self.objects.get(&object).and_then(|o| o.surface) {
                    self.unparent(child);
                }
                self.destroy(object);
            }
            (Subsurface, 1) => {
                // set_position(x, y): applied with the parent's next commit (we apply it at once)
                let (x, y) = (get_u32(p)? as i32, get_u32(p.get(4..).ok_or(Error::Malformed)?)? as i32);
                if let Some(child) = self.objects.get(&object).and_then(|o| o.surface) {
                    let s = self.surf(child);
                    let moved = core::mem::replace(&mut s.pos, (x, y)) != (x, y);
                    if let Some(parent) = s.parent.filter(|_| moved) {
                        self.surf(parent).restacked = true;
                    }
                }
            }
            (Subsurface, 2) | (Subsurface, 3) => {
                // place_above / place_below(sibling): restack among the parent's children
                let sibling = get_u32(p)?;
                if let Some(child) = self.objects.get(&object).and_then(|o| o.surface) {
                    if let Some(parent) = self.objects.get(&child).and_then(|o| o.surf.as_ref()).and_then(|s| s.parent) {
                        let s = self.surf(parent);
                        s.restacked = true;
                        let kids = &mut s.children;
                        kids.retain(|&c| c != child);
                        let at = kids.iter().position(|&c| c == sibling).map_or(if op == 2 { kids.len() } else { 0 }, |i| if op == 2 { i + 1 } else { i });
                        kids.insert(at.min(kids.len()), child);
                    }
                }
            }
            (Subsurface, 4) | (Subsurface, 5) => {}
            (Dmabuf, 0) | (DmabufParams, 0) | (DmabufFeedback, 0) => self.destroy(object),
            (Dmabuf, 1) => {
                self.new_id(p, 0, DmabufParams, object)?;
            }
            (Dmabuf, 2 | 3) => {
                // get_default_feedback(id), get_surface_feedback(id, surface): which device, formats and layouts to use
                let id = self.new_id(p, 0, DmabufFeedback, object)?;
                let mut table = Vec::new();
                for f in GPU_FORMATS {
                    for l in GPU_LAYOUTS {
                        table.extend(f.to_le_bytes().into_iter().chain([0; 4]).chain(l.to_le_bytes()));
                    }
                }
                self.event(id, 1, &words(&[table.len() as u32]));
                let entries = table.len() as u16 / 16;
                self.out_fds.push(OutFd::Bytes(table));
                let array = |bytes: &[u8]| {
                    let mut b = Vec::new();
                    put_array(&mut b, bytes);
                    b
                };
                let device = array(&crate::sys::RENDER_NODE.to_le_bytes());
                self.event(id, 2, &device); // main_device
                self.event(id, 4, &device); // tranche_target_device
                self.event(id, 6, &words(&[0])); // tranche_flags
                self.event(id, 5, &array(&(0..entries).flat_map(u16::to_le_bytes).collect::<Vec<u8>>())); // tranche_formats
                self.event(id, 3, &[]); // tranche_done
                self.event(id, 0, &[]); // done
            }
            (DmabufParams, 1) => {
                // add(fd, plane, offset, stride, layout: upper and lower half)
                let Some(InFd::Gpu(bo)) = self.in_fds.pop_front() else { return Err(Error::InvalidState) };
                let v = |i: usize| get_u32(p.get(i * 4..).ok_or(Error::Malformed)?);
                if v(0)? == 0 {
                    self.objects.get_mut(&object).unwrap().plane = Some((bo, v(1)?, v(2)?));
                }
            }
            (DmabufParams, 2 | 3) => {
                // create(width, height, format, flags), create_immed(id, width, height, format, flags)
                let v = |i: usize| get_u32(p.get((i + op as usize - 2) * 4..).ok_or(Error::Malformed)?);
                let (width, height, format) = (v(0)?, v(1)?, v(2)?);
                let Some((bo, offset, stride)) = self.objects.get_mut(&object).unwrap().plane.take() else { return Err(Error::InvalidState) };
                let end = u64::from(offset) + u64::from(stride) * u64::from(height);
                if width == 0 || height == 0 || width > 16384 || stride < width * 4 || end > bo.len() || !GPU_FORMATS.contains(&format) {
                    self.event(object, 1, &[]); // failed
                    return if op == 2 { Ok(()) } else { Err(Error::InvalidState) };
                }
                let id = if op == 3 {
                    self.new_id(p, 0, Buffer, object)?
                } else {
                    let id = self.next_server_id;
                    self.next_server_id += 1;
                    self.insert(id, Buffer, 1)?;
                    self.event(object, 0, &words(&[id])); // created
                    id
                };
                let pool = Pool { buf: bo.pages(), size: bo.len() as usize };
                self.objects.get_mut(&id).unwrap().buffer = Some(self::Buffer { pool, offset: offset as usize, width, height, stride, format, gpu: Some(bo) });
            }
            (Shm, 0) => {
                let id = get_u32(p)?;
                let size = get_u32(p.get(4..).ok_or(Error::Malformed)?)? as usize;
                let Some(InFd::File(fd)) = self.in_fds.pop_front() else { return Err(Error::InvalidState) };
                self.insert(id, ShmPool, 1)?;
                fd.buf.borrow_mut().grow_to(size);
                self.objects.get_mut(&id).unwrap().pool = Some(Pool { buf: fd.buf, size });
            }
            (ShmPool, 0) => {
                let pool = self.objects[&object].pool.clone().ok_or(Error::InvalidState)?;
                let v = |i: usize| get_u32(p.get(i * 4..).ok_or(Error::Malformed)?);
                let (offset, width, height, stride, format) = (v(1)? as usize, v(2)?, v(3)?, v(4)?, v(5)?);
                if format > 1 && format != 0x3432_4258 && format != 0x3432_5258 {
                    return Err(Error::Unsupported);
                }
                if width == 0 || height == 0 || stride < width * 4 || offset + stride as usize * height as usize > pool.size {
                    return Err(Error::InvalidState);
                }
                let id = self.new_id(p, 0, Buffer, object)?;
                self.objects.get_mut(&id).unwrap().buffer = Some(self::Buffer { pool, offset, width, height, stride, format, gpu: None });
            }
            (ShmPool, 1) => self.destroy(object),
            (ShmPool, 2) => {
                let size = get_u32(p)? as usize;
                let pool = self.objects.get_mut(&object).unwrap().pool.as_mut().ok_or(Error::InvalidState)?;
                pool.buf.borrow_mut().grow_to(size);
                pool.size = pool.size.max(size);
            }
            (Surface, 0) => {
                self.unparent(object);
                self.destroy(object);
            }
            (Surface, 1) => {
                let b = get_u32(p)?;
                self.surf(object).pending = Some(b);
            }
            (Surface, 3) => {
                let cb = self.new_id(p, 0, Callback, object)?;
                self.surf(object).pending_cbs.push(cb);
            }
            // damage / damage_buffer(x, y, width, height): the same thing without a scale; see `commit` for viewports
            (Surface, 2) | (Surface, 9) => {
                let v = |i: usize| get_u32(p.get(i * 4..).ok_or(Error::Malformed)?).map(|x| x as i32);
                let (x, y, w, h) = (v(0)?, v(1)?, v(2)?, v(3)?);
                let s = self.surf(object);
                s.damage = Some(Area(x, y, x.saturating_add(w), y.saturating_add(h)).with(s.damage));
            }
            (Surface, 4) | (Surface, 5) | (Surface, 7) | (Surface, 8) | (Surface, 10) => {}
            (Surface, 6) => self.commit(object)?,
            (Seat, 0) => {
                self.new_id(p, 0, Pointer, object)?;
            }
            (Seat, 1) => {
                let k = self.new_id(p, 0, Keyboard, object)?;
                if self.keymap_size > 0 {
                    self.event(k, 0, &words(&[1, self.keymap_size]));
                    self.out_fds.push(OutFd::Path(KEYMAP_PATH.into()));
                } else {
                    self.event(k, 0, &words(&[0, 0]));
                    self.out_fds.push(OutFd::Path("/dev/null".into()));
                }
                if self.objects[&k].version >= 4 {
                    self.event(k, 5, &words(&[25, 400]));
                }
            }
            (Seat, 2) => {
                self.new_id(p, 0, Touch, object)?;
            }
            (Pointer, 0) => {}
            (RelativePointerManager, 0) | (RelativePointer, 0) | (PointerConstraints, 0) => self.destroy(object),
            (RelativePointerManager, 1) => {
                // get_relative_pointer(id, wl_pointer)
                let id = self.new_id(p, 0, RelativePointer, object)?;
                let pointer = get_u32(p.get(4..).ok_or(Error::Malformed)?)?;
                if self.objects.get(&pointer).is_none_or(|o| o.iface != Pointer) {
                    return Err(Error::InvalidState);
                }
                self.objects.get_mut(&id).unwrap().pointer = Some(pointer);
            }
            (PointerConstraints, 1 | 2) => {
                // lock_pointer/confine_pointer(id, surface, pointer, region, lifetime)
                let id = self.new_id(p, 0, if op == 1 { LockedPointer } else { ConfinedPointer }, object)?;
                let v = |i: usize| get_u32(p.get(i * 4..).ok_or(Error::Malformed)?);
                let (surface, pointer, region) = (v(1)?, v(2)?, v(3)?);
                let _lifetime = v(4)?; // 0 oneshot, 1 persistent: kept until the object is destroyed
                if self.objects.get(&surface).is_none_or(|o| o.surf.is_none()) || self.objects.get(&pointer).is_none_or(|o| o.iface != Pointer) {
                    return Err(Error::InvalidState);
                }
                if region != 0 && !self.objects.contains_key(&region) {
                    return Err(Error::InvalidState);
                }
                if let Some((old, _, _, _)) = self.constraint.take() {
                    if self.objects.contains_key(&old) {
                        self.event(old, 1, &[]); // unlocked / unconfined
                    }
                }
                {
                    let o = self.objects.get_mut(&id).unwrap();
                    o.surface = Some(surface);
                    o.pointer = Some(pointer);
                }
                self.constraint = Some((id, surface, pointer, op == 1));
                self.event(id, 0, &[]); // locked / confined
            }
            (LockedPointer, 1 | 2) | (ConfinedPointer, 1 | 2) => {} // hint / region
            (LockedPointer, 0) | (ConfinedPointer, 0) => {
                if self.constraint.is_some_and(|(c, _, _, _)| c == object) {
                    self.constraint = None;
                }
                self.destroy(object);
            }
            (XdgWmBase, 1) => {
                self.new_id(p, 0, XdgPositioner, object)?;
            }
            (XdgWmBase, 2) => {
                let id = self.new_id(p, 0, XdgSurface, object)?;
                let surface = get_u32(p.get(4..).ok_or(Error::Malformed)?)?;
                let o = self.objects.get_mut(&id).unwrap();
                o.surface = Some(surface);
                o.surf = Some(self::Surface::default());
                self.surf(surface).xdg = Some(id);
            }
            (XdgWmBase, 3) => {}
            (XdgPositioner, 1..=6) => {
                let v = |i: usize| get_u32(p.get(i * 4..).ok_or(Error::Malformed)?).map(|x| x as i32);
                let mut pos = self.objects[&object].positioner.unwrap_or_default();
                match op {
                    1 => pos.size = (v(0)?, v(1)?),
                    2 => pos.anchor_rect = (v(0)?, v(1)?, v(2)?, v(3)?),
                    3 => pos.anchor = v(0)? as u32,
                    4 => pos.gravity = v(0)? as u32,
                    5 => pos.adjust = v(0)? as u32,
                    _ => pos.offset = (v(0)?, v(1)?),
                }
                self.objects.get_mut(&object).unwrap().positioner = Some(pos);
            }
            (XdgPositioner, 7..=9) => {}
            (XdgSurface, 0) => self.destroy(object),
            (XdgSurface, 1) => {
                let top = self.new_id(p, 0, XdgToplevel, object)?;
                self.role(object, top);
                // xdg-shell: the first configure answers the client's initial commit, not the role
                // request. Toolkits realize the window in between (GTK only maps Firefox's content
                // surface on a size allocation that happens after realization).
                self.objects.get_mut(&object).unwrap().awaiting_initial_commit = true;
            }
            (XdgSurface, 2) => {
                let popup = self.new_id(p, 0, XdgPopup, object)?;
                self.role(object, popup);
                let parent_xdg = get_u32(p.get(4..).ok_or(Error::Malformed)?)?;
                let positioner = get_u32(p.get(8..).ok_or(Error::Malformed)?)?;
                let pos = self.objects.get(&positioner).and_then(|o| o.positioner).unwrap_or_default();
                let parent = self.objects.get(&parent_xdg).and_then(|o| o.surface).unwrap_or(0);
                self.place_popup(popup, object, parent, pos, None);
            }
            (XdgSurface, 3) => {
                let v = |i: usize| get_u32(p.get(i * 4..).ok_or(Error::Malformed)?);
                let g = (v(0)?, v(1)?, v(2)?, v(3)?);
                self.objects.get_mut(&object).unwrap().geometry = (g.2 > 0 && g.3 > 0).then_some(g);
            }
            (XdgSurface, 4) => {}
            (XdgToplevel, 0) | (XdgPopup, 0) => self.destroy(object),
            (XdgToplevel, 2) => {
                let (t, _) = get_string(p)?;
                self.objects.get_mut(&object).unwrap().title = t.into();
            }
            (XdgToplevel, 3) => {
                let (t, _) = get_string(p)?;
                self.objects.get_mut(&object).unwrap().app_id = t.into();
            }
            // set_maximized / unset_maximized / set_fullscreen / unset_fullscreen: answer with a
            // configure carrying the size the window now has (toolkits lay out on that size change).
            (XdgToplevel, 9..=12) => {
                let (size, state) = match op {
                    9 => (self.work_area, Some(1)),
                    11 => (self.screen, Some(2)),
                    _ => ((0, 0), None),
                };
                if let Some(o) = self.objects.get_mut(&object).filter(|_| op >= 11) {
                    o.fullscreen = op == 11;
                }
                if let Some(xdg) = self.objects.get(&object).and_then(|o| o.surface) {
                    self.configure_toplevel_as(xdg, object, size, state);
                }
            }
            (XdgToplevel, 5) => {
                // move(seat, serial): the user pressed on the client-drawn titlebar; the window manager drags it.
                if let Some(wl) = self.objects.get(&object).and_then(|o| o.surface).and_then(|x| self.objects.get(&x)).and_then(|o| o.surface) {
                    self.moves.push(wl);
                }
            }
            (XdgToplevel, 1) | (XdgToplevel, 4) | (XdgToplevel, 6..=8) | (XdgToplevel, 13) => {}
            (XdgToplevel, 14) => {}
            (XdgPopup, 1) => {}
            // reposition(positioner, token): repositioned, then a new configure with the new place
            (XdgPopup, 2) => {
                let positioner = get_u32(p.get(0..).ok_or(Error::Malformed)?)?;
                let token = get_u32(p.get(4..).ok_or(Error::Malformed)?)?;
                let pos = self.objects.get(&positioner).and_then(|o| o.positioner).unwrap_or_default();
                let (Some(xdg), Some(parent)) = (self.objects[&object].surface, self.objects[&object].placed.map(|pl| pl.parent)) else { return Ok(()) };
                self.place_popup(object, xdg, parent, pos, Some(token));
            }
            (DataDeviceManager, 0) => {
                self.new_id(p, 0, DataSource, object)?;
            }
            (DataDeviceManager, 1) => {
                self.new_id(p, 0, DataDevice, object)?;
            }
            // wl_data_source.offer(mime): remember the types it has
            (DataSource, 0) => {
                let (m, _) = get_string(p)?;
                self.objects.get_mut(&object).unwrap().mimes.push(m.into());
            }
            (DataSource, 2) | (DataDevice, 0) => {}
            // set_selection(source, serial): the client copied. Ask it for the text through a pipe.
            (DataDevice, 1) => {
                let src = get_u32(p)?;
                if let Some(old) = self.selection_source.take().filter(|&o| o != src && self.objects.contains_key(&o)) {
                    self.event(old, 2, &[]); // cancelled
                }
                let mimes = self.objects.get(&src).map(|o| o.mimes.clone()).unwrap_or_default();
                if let Some(m) = TEXT_MIMES.iter().find(|m| mimes.iter().any(|l| l == **m)) {
                    self.selection_source = Some(src);
                    let token = self.next_token;
                    self.next_token += 1;
                    let mut b = Vec::new();
                    put_string(&mut b, m);
                    self.event(src, 1, &b); // wl_data_source.send(mime, fd)
                    self.out_fds.push(OutFd::Pipe(token));
                }
            }
            // wl_data_offer: accept, receive(mime, fd), destroy, finish, set_actions
            (DataOffer, 1) => {
                let Some(InFd::Pipe(token)) = self.in_fds.pop_front() else { return Err(Error::InvalidState) };
                self.clip_writes.push((token, self.clip.clone().unwrap_or_default()));
            }
            (DataOffer, 2) => self.destroy(object),
            (DataOffer, _) => {}
            (Activation, 0) | (ActivationToken, 4) => self.destroy(object),
            (Activation, 1) => {
                self.new_id(p, 0, ActivationToken, object)?;
            }
            (Activation, 2) => {
                // activate(token, surface): any token we issued is good (a single-seat desktop, the user is here).
                let (_, used) = get_string(p)?;
                let surface = get_u32(p.get(used..).ok_or(Error::Malformed)?)?;
                self.activations.push(surface);
            }
            (ActivationToken, 0..=2) => {} // serial / app id / surface: hints for focus-stealing prevention
            (ActivationToken, 3) => {
                // commit: hand out the token at once.
                let serial = self.next_serial();
                let mut b = Vec::new();
                put_string(&mut b, &alloc::format!("loos-{serial}"));
                self.event(object, 0, &b);
            }
            (DecorationManager, 1) => {
                let d = self.new_id(p, 0, ToplevelDecoration, object)?;
                self.event(d, 0, &words(&[1])); // client-side: toolkits draw their own titlebar
            }
            (ToplevelDecoration, 1) | (ToplevelDecoration, 2) => {}
            (Viewporter, 1) => {
                // get_viewport(id, surface)
                let id = self.new_id(p, 0, Viewport, object)?;
                let surface = get_u32(p.get(4..).ok_or(Error::Malformed)?)?;
                if !self.objects.get(&surface).is_some_and(|o| o.surf.is_some()) {
                    return Err(Error::InvalidState);
                }
                self.objects.get_mut(&id).unwrap().surface = Some(surface);
            }
            (Viewport, 0) => {
                // destroy: the surface goes back to its buffer's size
                if let Some(sid) = self.objects.get(&object).and_then(|o| o.surface) {
                    if let Some(sf) = self.objects.get_mut(&sid).and_then(|o| o.surf.as_mut()) {
                        sf.view_src = None;
                        sf.view_dst = None;
                    }
                }
                self.destroy(object);
            }
            (Viewport, 1) | (Viewport, 2) => {
                // set_source(x, y, w, h: wl_fixed, all -1 = unset) / set_destination(w, h: int, -1 = unset)
                let n = if op == 1 { 4 } else { 2 };
                let v: Vec<i32> = (0..n).map(|i| get_u32(p.get(i * 4..).ok_or(Error::Malformed)?).map(|x| x as i32)).collect::<Result<_, _>>()?;
                let Some(sid) = self.objects.get(&object).and_then(|o| o.surface) else { return Err(Error::InvalidState) };
                let sf = self.surf(sid);
                if v.iter().all(|&x| x == -1 || (op == 1 && x == -256)) {
                    if op == 1 { sf.view_src = None } else { sf.view_dst = None }
                } else if v.iter().any(|&x| x < 0) || v[n - 2] == 0 || v[n - 1] == 0 {
                    return Err(Error::InvalidState); // bad_value
                } else if op == 1 {
                    let px = |f: i32| (f / 256) as u32; // wl_fixed (24.8) to whole pixels
                    sf.view_src = Some((px(v[0]), px(v[1]), px(v[2]).max(1), px(v[3]).max(1)));
                } else {
                    sf.view_dst = Some((v[0] as u32, v[1] as u32));
                }
            }
            _ => return Err(Error::Unsupported),
        }
        Ok(())
    }

    /// Places a popup by its positioner and sends `[repositioned,] configure(x, y, w, h)` and the xdg configure.
    fn place_popup(&mut self, popup: u32, xdg: u32, parent: u32, pos: Positioner, token: Option<u32>) {
        let (x, y) = pos.place(pos.anchor, pos.gravity);
        let (fx, _) = pos.place(flip(pos.anchor, false), flip(pos.gravity, false));
        let (_, fy) = pos.place(flip(pos.anchor, true), flip(pos.gravity, true));
        let (w, h) = (pos.size.0.max(1), pos.size.1.max(1));
        let o = self.objects.get_mut(&popup).unwrap();
        o.positioner = Some(pos);
        o.placed = Some(Placement { parent, x, y, flip_x: fx, flip_y: fy, adjust: pos.adjust });
        if let Some(t) = token {
            self.event(popup, 2, &words(&[t]));
        }
        self.event(popup, 0, &words(&[x as u32, y as u32, w as u32, h as u32]));
        let s = self.next_serial();
        self.event(xdg, 0, &words(&[s]));
    }

    fn role(&mut self, xdg: u32, role: u32) {
        self.objects.get_mut(&role).unwrap().surface = Some(xdg);
        if let Some(s) = self.objects.get_mut(&xdg).and_then(|o| o.surf.as_mut()) {
            s.role_top = Some(role);
        }
        if let Some(ws) = self.objects.get(&xdg).and_then(|o| o.surface) {
            if let Some(s) = self.objects.get_mut(&ws).and_then(|o| o.surf.as_mut()) {
                s.role_top = Some(role);
            }
        }
    }

    /// Capabilities, bounds and the first configure of a new toplevel.
    fn initial_configure(&mut self, xdg: u32, top: u32) {
        let v = self.objects[&top].version;
        if v >= 5 {
            let mut b = Vec::new();
            put_array(&mut b, &words(&[1, 2, 3, 4])); // window menu, maximize, fullscreen, minimize
            self.event(top, 3, &b);
        }
        if v >= 4 {
            self.event(top, 2, &words(&[self.work_area.0, self.work_area.1]));
        }
        self.configure_toplevel(xdg, top);
    }

    fn configure_toplevel(&mut self, xdg: u32, top: u32) {
        self.configure_toplevel_as(xdg, top, (0, 0), None); // 0x0: the client picks its size
    }

    /// `xdg_toplevel.configure(size, [state, activated])` + `xdg_surface.configure`.
    fn configure_toplevel_as(&mut self, xdg: u32, top: u32, size: (u32, u32), state: Option<u32>) {
        let mut b = words(&[size.0, size.1]);
        let mut states: Vec<u32> = state.into_iter().collect();
        states.push(4); // activated
        if state.is_none() && self.objects.get(&top).is_some_and(|o| o.version >= 2) {
            // Tiled on all sides: toolkits then draw neither shadow nor round corners. The desktop makes the corners round,
            // and an opaque window is much less work for a program that draws without a GPU, and for the desktop.
            states.extend([5, 6, 7, 8]);
        }
        put_array(&mut b, &words(&states));
        self.event(top, 0, &b);
        let s = self.next_serial();
        self.event(xdg, 0, &words(&[s]));
    }

    fn surf(&mut self, id: u32) -> &mut Surface {
        self.objects.get_mut(&id).and_then(|o| o.surf.as_mut()).expect("surface object")
    }

    /// Detach a surface from its subsurface parent.
    fn unparent(&mut self, child: u32) {
        let parent = self.objects.get_mut(&child).and_then(|o| o.surf.as_mut()).and_then(|s| s.parent.take());
        if let Some(pa) = parent.and_then(|pa| self.objects.get_mut(&pa)).and_then(|o| o.surf.as_mut()) {
            pa.children.retain(|&c| c != child);
            pa.restacked = true;
        }
    }

    fn commit(&mut self, id: u32) -> Result<(), Error> {
        let xdg = self.surf(id).xdg;
        if let Some(xdg) = xdg.filter(|x| self.objects.get(x).is_some_and(|o| o.awaiting_initial_commit)) {
            self.objects.get_mut(&xdg).unwrap().awaiting_initial_commit = false;
            if let Some(top) = self.objects.get(&xdg).and_then(|o| o.surf.as_ref()).and_then(|s| s.role_top) {
                self.initial_configure(xdg, top);
            }
        }
        let s = self.surf(id);
        let cbs = core::mem::take(&mut s.pending_cbs);
        s.frame_cbs.extend(cbs);
        let damage = s.damage.take();
        let Some(b) = s.pending.take() else { return self.changed(id, None) };
        s.attached = if b == 0 { None } else { Some(b) };
        let area = Area::ALL;
        match self.surf(id).attached {
            None => {
                let s = self.surf(id);
                s.pixels = Rc::default();
                s.size = (0, 0);
                s.held = None;
                if s.parent.is_none() {
                    s.dirty = None;
                    self.closed.push(id); // a window surface without a buffer is unmapped
                    return Ok(());
                }
            }
            Some(bid) => {
                let Some(buffer) = self.objects.get(&bid).and_then(|o| o.buffer.clone()) else { return Err(Error::InvalidState) };
                let whole = Area(0, 0, buffer.width as i32, buffer.height as i32);
                if buffer.gpu.is_none() {
                    return self.show(id, bid, &buffer, damage.map(|d| d.and(whole)));
                }
                // The GPU's pictures only go to the screen as they are.
                if self.direct && buffer.gpu.as_ref().is_some_and(|b| !b.is_picture() || buffer.offset == 0) && self.surf(id).plain((buffer.width, buffer.height)) {
                    return self.hold(id, bid, &buffer, damage.map_or(whole, |d| d.and(whole)));
                }
                let s = self.surf(id);
                let all = s.coming.replace((buffer.width, buffer.height)) != Some((buffer.width, buffer.height)) || !s.plain((buffer.width, buffer.height));
                let area = damage.map_or(whole, |d| if all { whole } else { d.and(whole) });
                self.fetches.push(Fetch { surface: id, buffer: bid, of: buffer, area, whole: all || damage.is_none() });
                return self.changed(id, None);
            }
        }
        self.changed(id, Some(area))
    }

    /// Shows a GPU buffer as it is, until the next one comes.
    fn hold(&mut self, id: u32, bid: u32, buffer: &Buffer, area: Area) -> Result<(), Error> {
        let Some(bo) = buffer.gpu.clone() else { return Err(Error::InvalidState) };
        let s = self.surf(id);
        let alike = s.held.is_some() && s.size == (buffer.width, buffer.height);
        let memory = (!bo.is_picture()).then_some((buffer.stride, buffer.offset as u32, buffer.format == GPU_FORMATS[0]));
        let old = s.held.replace((bid, bo, memory)).map(|h| h.0).filter(|b| *b != bid);
        s.size = (buffer.width, buffer.height);
        s.pixels = Rc::default();
        s.coming = None;
        if let Some(b) = old {
            self.release_buffer(b);
        }
        if !alike {
            return self.changed(id, Some(Area::ALL));
        }
        // Only the picture is another one: the desktop has nothing to draw.
        self.changed(id, None)?;
        let (mut root, mut area) = (id, area);
        while let Some((s, p)) = self.objects.get(&root).and_then(|o| o.surf.as_ref()).and_then(|s| s.parent.map(|p| (s, p))) {
            area = area.moved(s.pos.0, s.pos.1);
            root = p;
        }
        let s = self.surf(root);
        if s.laid.is_some() && !area.is_empty() {
            s.flipped = Some(area.with(s.flipped));
        }
        Ok(())
    }

    /// GPU buffers that clients showed: bring their pixels, then call [`Self::fetched`], in this order.
    pub(crate) fn take_fetches(&mut self) -> Vec<Fetch> {
        core::mem::take(&mut self.fetches)
    }
    /// The pixels are here.
    pub(crate) fn fetched(&mut self, f: Fetch) {
        if self.objects.get(&f.surface).is_some_and(|o| o.surf.is_some()) {
            let _ = self.show(f.surface, f.buffer, &f.of, (!f.whole).then_some(f.area));
        } else {
            self.release_buffer(f.buffer);
        }
    }

    /// Takes the pixels of `buffer`, object `bid`, for surface `id`: those of `damage`, or all.
    fn show(&mut self, id: u32, bid: u32, buffer: &Buffer, damage: Option<Area>) -> Result<(), Error> {
        let (w, h) = (buffer.width, buffer.height);
        let whole = Area(0, 0, w as i32, h as i32);
        if let Some((b, ..)) = self.surf(id).held.take() {
            self.release_buffer(b);
        }
        let s = self.surf(id);
        let same = s.plain((w, h)) && s.size == (w, h) && s.pixels.px.len() == (w * h) as usize;
        // All of it while the old pixels are being drawn: no need to copy those first.
        let redrawn = |d: &Area| *d == whole && Rc::strong_count(&s.pixels) > 1;
        let area = match damage.filter(|d| same && !redrawn(d)) {
            // The rest of the buffer is what the last one was.
            Some(d) => {
                decode_pixels(buffer, d, Rc::make_mut(&mut s.pixels));
                d
            }
            None => {
                let mut pixels = Pixels { px: alloc::vec![0; (w * h) as usize], solid: alloc::vec![false; h as usize] };
                decode_pixels(buffer, whole, &mut pixels);
                s.size = apply_viewport(&mut pixels, (w, h), s.view_src, s.view_dst);
                s.pixels = Rc::new(pixels);
                Area::ALL
            }
        };
        // The pixels are copied, so the client gets the buffer back at once (as wlroots does for
        // shm): toolkits that keep a single buffer per surface (Firefox) redraw only into a released one.
        self.release_buffer(bid);
        self.changed(id, Some(area))
    }

    /// Something of surface `id` changed (`area`, in its own coordinates), or where its window's surfaces are: the window
    /// it belongs to has a frame to fetch.
    fn changed(&mut self, id: u32, area: Option<Area>) -> Result<(), Error> {
        let (mut root, mut area) = (id, area);
        let mut guard = 0;
        while let Some(s) = self.objects.get_mut(&root).and_then(|o| o.surf.as_mut()) {
            if core::mem::take(&mut s.restacked) {
                area = Some(Area::ALL);
            }
            let Some(p) = s.parent else { break };
            area = area.map(|a| a.moved(s.pos.0, s.pos.1));
            root = p;
            guard += 1;
            if guard > 32 {
                return Err(Error::InvalidState);
            }
        }
        let s = self.objects.get(&root).and_then(|o| o.surf.as_ref()).ok_or(Error::InvalidState)?;
        if s.xdg.is_none() && s.role_top.is_none() && s.x.is_none() {
            return Ok(()); // not a window (yet)
        }
        let Some((size, visible)) = self.layout(root) else { return Ok(()) };
        self.enter_tree(root, 0);
        let s = self.surf(root);
        if s.laid != Some((size, visible)) {
            area = Some(Area::ALL);
        }
        if let Some(a) = area.filter(|a| !a.is_empty()) {
            s.dirty = Some(a.with(s.dirty));
        }
        Ok(())
    }

    /// Size of the window with the surface `root`, and the part of it that is shown (x, y, width, height). None while
    /// there is nothing to show.
    fn layout(&self, root: u32) -> Option<((u32, u32), (u32, u32, u32, u32))> {
        let s = self.objects.get(&root)?.surf.as_ref()?;
        let geometry = s.xdg.and_then(|x| self.objects.get(&x)).and_then(|o| o.geometry);
        // The window's own buffer, or (when the client draws only into subsurfaces) a transparent canvas covering
        // the window geometry or else its subsurfaces.
        let (w, h) = if s.size.0 > 0 { s.size } else { geometry.map(|g| (g.0 + g.2, g.1 + g.3)).unwrap_or_else(|| self.extent(root)) };
        if w == 0 || h == 0 {
            return None;
        }
        // Show only the window geometry: drop the client's shadow margin.
        let crop = geometry.and_then(|(gx, gy, gw, gh)| {
            let (gw, gh) = (gw.min(w.saturating_sub(gx)), gh.min(h.saturating_sub(gy)));
            (gw > 0 && gh > 0).then_some((gx, gy, gw, gh))
        });
        Some(((w, h), crop.unwrap_or((0, 0, w, h))))
    }

    /// The part of window `root` that changed since the last time: its surface and all subsurfaces on top of each other.
    fn compose(&mut self, root: u32) -> Option<Frame> {
        let layout = self.layout(root);
        let s = self.surf(root);
        let (dirty, flipped) = (s.dirty.take(), s.flipped.take());
        let layout = layout?;
        let (_, (gx, gy, width, height)) = layout;
        let dirty = if s.laid.replace(layout) == Some(layout) { dirty.unwrap_or(Area(0, 0, 0, 0)) } else { Area::ALL };
        let shown = Area(gx as i32, gy as i32, (gx + width) as i32, (gy + height) as i32);
        let (a, news) = (dirty.and(shown), flipped.unwrap_or(Area(0, 0, 0, 0)).and(shown));
        if a.is_empty() && news.is_empty() {
            return None;
        }
        let in_window = |a: Area| if a.is_empty() { (0, 0, 0, 0) } else { (a.0 as u32 - gx, a.1 as u32 - gy, (a.2 - a.0) as u32, (a.3 - a.1) as u32) };
        let mut layers = Vec::new();
        self.layers(root, -(gx as i32), -(gy as i32), 0, &mut layers);
        let s = self.objects.get(&root)?.surf.as_ref()?;
        let (xdg, top) = (s.xdg, s.role_top);
        let (title, app_id, toplevel, fullscreen, placed) = match top.and_then(|t| self.objects.get(&t)) {
            Some(o) => (o.title.as_bytes().to_vec(), o.app_id.as_bytes().to_vec(), o.iface == Iface::XdgToplevel, o.fullscreen, o.placed),
            None => match &s.x {
                Some(x) => (x.title.clone(), x.class.clone(), x.toplevel, false, x.placed),
                None => (Vec::new(), Vec::new(), xdg.is_none(), false, None),
            },
        };
        let framed = s.x.as_ref().is_some_and(|x| x.framed);
        Some(Frame { surface: root, width, height, area: in_window(a), news: in_window(news), pictures: layers.iter().filter_map(|l| l.gpu.clone().map(|(bo, memory)| GpuPicture { bo, memory, at: (l.x, l.y, l.size.0, l.size.1) })).collect(), layers, title, app_id, toplevel, framed, fullscreen, placed })
    }

    /// A window is on screen: tell its surfaces (once) that they entered the output. Toolkits use
    /// this to pick the monitor (scale, refresh rate) a surface is shown on.
    fn enter_tree(&mut self, id: u32, depth: u32) {
        let Some(s) = self.objects.get_mut(&id).and_then(|o| o.surf.as_mut()) else { return };
        if depth > 16 {
            return;
        }
        let kids = s.children.clone();
        if !s.entered && s.size.0 > 0 {
            s.entered = true;
            for out in self.with(Iface::Output) {
                self.event(id, 0, &words(&[out]));
            }
        }
        for c in kids {
            self.enter_tree(c, depth + 1);
        }
    }

    /// Bottom-right corner of everything the subsurfaces of `id` cover.
    fn extent(&self, id: u32) -> (u32, u32) {
        let Some(s) = self.objects.get(&id).and_then(|o| o.surf.as_ref()) else { return (0, 0) };
        let (mut w, mut h) = s.size;
        for &c in &s.children {
            let Some(cs) = self.objects.get(&c).and_then(|o| o.surf.as_ref()) else { continue };
            let (cw, ch) = self.extent(c);
            w = w.max((cs.pos.0.max(0) as u32).saturating_add(cw));
            h = h.max((cs.pos.1.max(0) as u32).saturating_add(ch));
        }
        (w, h)
    }

    /// Surface `id` with its top left corner at (`x`, `y`) of the window, and its subsurfaces.
    fn layers(&self, id: u32, x: i32, y: i32, depth: u32, out: &mut Vec<Layer>) {
        let Some(s) = self.objects.get(&id).and_then(|o| o.surf.as_ref()).filter(|_| depth <= 16) else { return };
        if s.held.is_some() || !s.pixels.px.is_empty() {
            out.push(Layer { pixels: s.pixels.clone(), gpu: s.held.as_ref().map(|h| (h.1.clone(), h.2)), size: (s.size.0 as i32, s.size.1 as i32), x, y });
        }
        for &c in &s.children {
            if let Some(pos) = self.objects.get(&c).and_then(|o| o.surf.as_ref()).map(|s| s.pos) {
                self.layers(c, x + pos.0, y + pos.1, depth + 1, out);
            }
        }
    }

    fn bind(&mut self, p: &[u8]) -> Result<(), Error> {
        let name = get_u32(p)?;
        let (interface, used) = get_string(&p[4..])?;
        let version = get_u32(p.get(4 + used..).ok_or(Error::Malformed)?)?;
        let id = get_u32(p.get(8 + used..).ok_or(Error::Malformed)?)?;
        let g = self.globals.iter().find(|g| g.name == name && g.interface == interface).copied().ok_or(Error::Unsupported)?;
        if version == 0 || version > g.version {
            return Err(Error::Unsupported);
        }
        let iface = GLOBALS.iter().find(|x| x.0 == interface).unwrap().2;
        self.insert(id, iface, version)?;
        match iface {
            Iface::Dmabuf if version < 4 => {
                for f in GPU_FORMATS {
                    self.event(id, 0, &words(&[f]));
                    for l in GPU_LAYOUTS.iter().filter(|_| version == 3) {
                        self.event(id, 1, &words(&[f, (l >> 32) as u32, *l as u32]));
                    }
                }
            }
            Iface::Shm => {
                self.event(id, 0, &words(&[0]));
                self.event(id, 0, &words(&[1]));
            }
            Iface::Seat => {
                self.event(id, 0, &words(&[3]));
                if version >= 2 {
                    let mut b = Vec::new();
                    put_string(&mut b, "seat0");
                    self.event(id, 1, &b);
                }
            }
            Iface::Output => {
                let mut g = words(&[0, 0, 340, 270, 0]);
                put_string(&mut g, "LoOS");
                put_string(&mut g, "Display");
                put_u32(&mut g, 0);
                self.event(id, 0, &g);
                self.event(id, 1, &words(&[3, self.screen.0, self.screen.1, 60000]));
                if version >= 2 {
                    self.event(id, 3, &words(&[1]));
                }
                if version >= 4 {
                    let mut b = Vec::new();
                    put_string(&mut b, "LOOS-1");
                    self.event(id, 4, &b);
                }
                if version >= 2 {
                    self.event(id, 2, &[]);
                }
                // Surfaces already on screen are on this output too.
                let shown: Vec<u32> = self.objects.iter().filter(|(_, o)| o.iface == Iface::Surface && o.surf.as_ref().is_some_and(|s| s.entered)).map(|(&k, _)| k).collect();
                for surface in shown {
                    self.event(surface, 0, &words(&[id]));
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn insert(&mut self, id: u32, iface: Iface, version: u32) -> Result<(), Error> {
        if id == 0 || self.objects.contains_key(&id) {
            return Err(Error::InvalidState);
        }
        self.objects.insert(id, new_obj(iface, version));
        Ok(())
    }

    fn event(&mut self, object: u32, opcode: u16, body: &[u8]) {
        put_u32(&mut self.events, object);
        put_u32(&mut self.events, (((body.len() + 8) as u32) << 16) | opcode as u32);
        self.events.extend_from_slice(body);
    }
}

fn new_obj(iface: Iface, version: u32) -> Obj {
    Obj { iface, version, surface: None, pool: None, buffer: None, surf: None, title: String::new(), app_id: String::new(), geometry: None, awaiting_initial_commit: false, positioner: None, placed: None, fullscreen: false, mimes: Vec::new(), pointer: None, plane: None }
}

/// A surface of a window that is to be drawn: its pixels, their size, and where they are in the window.
#[derive(Clone, Debug)]
struct Layer {
    pixels: Rc<Pixels>,
    /// Or a picture of the GPU's.
    gpu: Option<(Rc<Bo>, Option<(u32, u32, bool)>)>,
    size: (i32, i32),
    x: i32,
    y: i32,
}

impl Layer {
    /// Which of the `n` pixels in row `y` of the window from column `x` on it has: the first and the one after the last.
    fn covers(&self, x: i32, y: i32, n: usize) -> Option<(usize, usize)> {
        let (from, to) = (x.max(self.x), (x + n as i32).min(self.x + self.size.0));
        ((self.y..self.y + self.size.1).contains(&y) && from < to).then(|| ((from - x) as usize, (to - x) as usize))
    }
    /// Its pixels there. Only if it has some.
    fn row(&self, x: i32, y: i32, (from, to): (usize, usize)) -> &[u32] {
        let at = ((y - self.y) * self.size.0 + x - self.x + from as i32) as usize;
        &self.pixels.px[at..at + to - from]
    }
    /// Whether nothing below shows in row `y`, as far as it reaches.
    fn hides(&self, y: i32) -> bool {
        self.gpu.is_some() || self.pixels.solid.get((y - self.y) as usize) == Some(&true)
    }
}

impl Frame {
    /// Fills `out` with the window's pixels in row `y` from column `x` on, in LoOS `0xAARRGGBB` format, and zeros where a
    /// picture of the GPU's is. True if it knows that nothing beneath the window shows there.
    ///
    /// Several processors may draw one frame, without the lock that protects the server: it only reads what nobody
    /// changes while the frame is there.
    pub fn row(&self, x: i32, y: i32, out: &mut [u32]) -> bool {
        let n = out.len();
        // From the topmost surface that hides all below, if there is one. Else from the lowest one, on nothing.
        let base = self.layers.iter().rposition(|l| l.covers(x, y, n) == Some((0, n)) && l.hides(y));
        let first = base.unwrap_or(0);
        let mut above = first;
        match self.layers.get(first).filter(|l| l.gpu.is_none() && l.covers(x, y, n) == Some((0, n))) {
            Some(l) => {
                out.copy_from_slice(l.row(x, y, (0, n)));
                above += 1;
            }
            None => out.fill(0),
        }
        for (l, part) in self.layers.iter().skip(above).filter_map(|l| l.covers(x, y, n).map(|c| (l, c))) {
            let to = &mut out[part.0..part.1];
            if l.gpu.is_some() {
                to.fill(0);
                continue;
            }
            for (d, &s) in to.iter_mut().zip(l.row(x, y, part)) {
                *d = over(s, *d);
            }
        }
        base.is_some()
    }

    /// The pixels of `area`.
    pub fn pixels(&self) -> Vec<u32> {
        let (x, y, w, h) = self.area;
        let mut out = alloc::vec![0; (w * h) as usize];
        out.chunks_exact_mut(w.max(1) as usize).zip(y as i32..).for_each(|(row, y)| {
            self.row(x as i32, y, row);
        });
        out
    }
}

/// Premultiplied-alpha "over": `src` drawn on top of `dst`.
fn over(src: u32, dst: u32) -> u32 {
    let a = src >> 24;
    if a == 255 {
        return src;
    }
    if a == 0 {
        return dst;
    }
    let inv = 255 - a;
    let ch = |shift: u32| -> u32 {
        let s = (src >> shift) & 0xff;
        let d = (dst >> shift) & 0xff;
        (s + (d * inv + 127) / 255).min(255) << shift
    };
    ch(24) | ch(16) | ch(8) | ch(0)
}

/// Copies `area` of a wl_shm buffer out of its (live) pool into `out`, which is as large as the buffer, as `0xAARRGGBB`.
fn decode_pixels(b: &Buffer, area: Area, out: &mut Pixels) {
    if area.is_empty() {
        return;
    }
    let (x, n, width) = (area.0 as usize, (area.2 - area.0) as usize, b.width as usize);
    let pool = b.pool.buf.borrow();
    let no_alpha = b.format == 1 || b.format == 0x3432_5258; // XRGB: opaque
    for y in area.1 as usize..area.3 as usize {
        let to = &mut out.px[y * width + x..][..n];
        pool.read_pixels(b.offset + y * b.stride as usize + x * 4, to);
        if no_alpha {
            to.iter_mut().for_each(|p| *p |= 0xff00_0000);
        }
        // See-through pixels beside the area stay: only a whole row makes it opaque again.
        let opaque = no_alpha || to.iter().fold(u32::MAX, |a, &p| a & p) >> 24 == 255;
        out.solid[y] = opaque && (out.solid[y] || n == width);
    }
}

fn words(v: &[u32]) -> Vec<u8> {
    let mut b = Vec::with_capacity(v.len() * 4);
    for &x in v {
        put_u32(&mut b, x);
    }
    b
}

fn get_u32(b: &[u8]) -> Result<u32, Error> {
    let bytes: [u8; 4] = b.get(..4).ok_or(Error::Malformed)?.try_into().map_err(|_| Error::Malformed)?;
    Ok(u32::from_ne_bytes(bytes))
}

fn put_u32(out: &mut Vec<u8>, v: u32) {
    out.extend_from_slice(&v.to_ne_bytes());
}

fn put_array(out: &mut Vec<u8>, data: &[u8]) {
    put_u32(out, data.len() as u32);
    out.extend_from_slice(data);
    while out.len() % 4 != 0 {
        out.push(0);
    }
}

fn put_string(out: &mut Vec<u8>, s: &str) {
    put_u32(out, s.len() as u32 + 1);
    out.extend_from_slice(s.as_bytes());
    out.push(0);
    while out.len() % 4 != 0 {
        out.push(0);
    }
}

fn get_string(b: &[u8]) -> Result<(&str, usize), Error> {
    let len = get_u32(b)? as usize;
    if len == 0 {
        return Ok(("", 4));
    }
    let used = 4 + len.div_ceil(4) * 4;
    let raw = b.get(4..4 + len - 1).ok_or(Error::Malformed)?;
    if b.len() < used {
        return Err(Error::Malformed);
    }
    Ok((core::str::from_utf8(raw).map_err(|_| Error::Malformed)?, used))
}

/// The surface content a `wp_viewport` asks for: crop to `src` (buffer pixels), then scale to `dst`
/// (nearest neighbour). Without a viewport the buffer is used as it is.
fn apply_viewport(p: &mut Pixels, (w, h): (u32, u32), src: Option<(u32, u32, u32, u32)>, dst: Option<(u32, u32)>) -> (u32, u32) {
    let (sx, sy, sw, sh) = src.map_or((0, 0, w, h), |(x, y, cw, ch)| (x.min(w), y.min(h), cw.min(w.saturating_sub(x)), ch.min(h.saturating_sub(y))));
    let (dw, dh) = dst.unwrap_or((sw, sh));
    if (sx, sy, sw, sh, dw, dh) == (0, 0, w, h, w, h) || sw == 0 || sh == 0 || dw == 0 || dh == 0 {
        return (w, h);
    }
    let (dw, dh) = (dw.min(16384), dh.min(16384));
    let mut out = Pixels { px: Vec::with_capacity((dw * dh) as usize), solid: Vec::with_capacity(dh as usize) };
    for y in 0..dh {
        let from = sy + y * sh / dh;
        out.solid.push(p.solid.get(from as usize) == Some(&true));
        if (sw, sx + sw <= w) == (dw, true) {
            out.px.extend_from_slice(&p.px[(from * w + sx) as usize..][..dw as usize]);
        } else {
            out.px.extend((0..dw).map(|x| p.px.get((from * w + sx + x * sw / dw) as usize).copied().unwrap_or(0)));
        }
    }
    *p = out;
    (dw, dh)
}

#[cfg(test)]
mod positioner_tests {
    use super::*;

    #[test]
    fn popups_hang_off_their_anchor_and_flip() {
        // a menu under a 100x30 menu-bar button at (10, 0): anchor bottom-left, gravity bottom-right
        let p = Positioner { size: (200, 300), anchor_rect: (10, 0, 100, 30), anchor: 6, gravity: 8, adjust: 8 | 2, offset: (0, 0) };
        assert_eq!(p.place(p.anchor, p.gravity), (10, 30));
        assert_eq!(p.place(flip(p.anchor, true), flip(p.gravity, true)), (10, -300), "flipped: above the button");
        // a tooltip centred under the pointer, with an offset
        let t = Positioner { size: (80, 20), anchor_rect: (50, 50, 1, 1), anchor: 2, gravity: 2, adjust: 0, offset: (0, 12) };
        assert_eq!(t.place(t.anchor, t.gravity), (10, 63));
        // a submenu to the right of its item, flipping to the left
        let s = Positioner { size: (150, 100), anchor_rect: (0, 40, 180, 24), anchor: 7, gravity: 8, adjust: 4, offset: (0, 0) };
        assert_eq!(s.place(s.anchor, s.gravity), (180, 40));
        assert_eq!(s.place(flip(s.anchor, false), flip(s.gravity, false)), (-150, 40));
    }
}
