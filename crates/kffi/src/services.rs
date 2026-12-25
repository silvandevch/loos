//! What modules offer each other without depending on one another: each slot holds the one provider, or nothing while no
//! module offers it. A provider clears its slot in `exit`.
use alloc::string::String;
use alloc::vec::Vec;
use core::cell::UnsafeCell;
use core::ffi::c_void;
use core::ops::Range;

/// A place for one provider of `T`.
pub struct Slot<T: ?Sized + 'static>(UnsafeCell<Option<&'static T>>);
// SAFETY: accessed with the kernel lock held.
unsafe impl<T: ?Sized> Sync for Slot<T> {}

impl<T: ?Sized> Slot<T> {
    pub(crate) const fn new() -> Self {
        Slot(UnsafeCell::new(None))
    }
    pub fn get(&self) -> Option<&'static T> {
        // SAFETY: see the Sync impl.
        unsafe { *self.0.get() }
    }
    pub fn set(&self, provider: Option<&'static T>) {
        // SAFETY: as above.
        unsafe { *self.0.get() = provider };
    }
    pub(crate) fn within(&self, range: &Range<usize>) -> bool {
        self.get().is_some_and(|p| range.contains(&(core::ptr::from_ref(p).cast::<u8>() as usize)))
    }
}

/// A sound card.
pub trait Sound {
    fn name(&self) -> String;
    /// Keeps the output ring filled; at least every 40 ms while something plays.
    fn poll(&self);
    /// Frames it holds between [`Player::play`] and the speaker.
    fn latency(&self) -> u32;
    fn volume(&self, percent: i32, muted: bool);
    /// The sound of a volume change.
    fn chime(&self);
}

/// Whoever has sound to play: 48 kHz, stereo.
pub trait Player {
    /// How many frames there are now, at least, of everybody who plays; `None`: nobody does.
    fn ready(&self) -> Option<usize>;
    /// The card needs these frames next: adds to them.
    fn play(&self, out: &mut [i32]);
}

/// What a [`Gpu`] can do.
#[derive(Default)]
pub struct GpuInfo {
    /// Resources can be plain memory, and contexts name their command set.
    pub blob: bool,
    pub contexts: bool,
    /// Command sets: number, version, capabilities. Empty without 3D.
    pub capsets: Vec<(u32, u32, Vec<u8>)>,
    /// Physical memory in which the host's memory can be shown: start and size.
    pub window: Option<(u64, u64)>,
}

/// A picture that a program's GPU work made, on the screen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GpuPart {
    /// The host's number for it.
    pub resource: u32,
    /// Where in the picture the part starts, where on the screen it goes, and its size, in pixels.
    pub from: (u32, u32),
    pub at: (u32, u32),
    pub size: (u32, u32),
    /// For a piece of memory that holds a picture row by row: how.
    pub memory: Option<GpuMemory>,
}

/// A picture in plain memory of the GPU's: its size, bytes from one row to the next, where it starts, and whether its
/// fourth byte is alpha.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GpuMemory {
    pub size: (u32, u32),
    pub stride: u32,
    pub offset: u32,
    pub alpha: bool,
}

/// A GPU that takes virtio-gpu messages.
pub trait Gpu {
    /// Shows the screen: `drawn` (left, top, right, bottom) of `v.back` is new. The parts, bottom to top, come from the GPU;
    /// what `v.back` has in their place is laid over them (premultiplied: 0 lets all of them through). They are drawn as
    /// far as they are in `redraw`. False if this GPU does not show the screen: then the caller does.
    fn present(&self, v: &crate::console::Video, drawn: [i32; 4], redraw: [i32; 4], parts: &[GpuPart]) -> bool;
    /// Something terrible happened: the screen is the firmware's again.
    fn abandon_screen(&self);
    fn info(&self) -> &GpuInfo;
    /// Sends a message and its data. With a fence number, [`Self::finished`] says when the work is done.
    fn send(&self, message: &[u8], data: &[u8], fence: Option<u64>) -> bool;
    /// Sends a message and waits for the answer: its kind; the body goes to `answer`.
    fn ask(&self, message: &[u8], answer: &mut [u8]) -> Option<u32>;
    /// Fences done since the last call.
    fn finished(&self) -> Vec<u64>;
}

/// A Bluetooth adapter: packets of its host interface (HCI) go out and come in. What they mean is `loos-bluetooth`'s.
pub trait Radio {
    fn command(&self, packet: &[u8]) -> bool;
    fn data(&self, packet: &[u8]) -> bool;
    /// Hands over what came: pieces of events (true) and of data.
    fn receive(&self, got: &mut dyn FnMut(bool, &[u8]));
}

/// A process of a program runtime.
pub struct Process {
    pub pid: u32,
    pub parent: u32,
    pub name: String,
    pub threads: u32,
    pub files: u32,
    pub memory: u64,
    pub cpu_ns: u64,
    pub gpu_ns: u64,
    pub read: u64,
    pub written: u64,
}

/// What runs Linux, Windows and macOS programs. They run beside the desktop: [`Programs::start`] returns at once.
pub trait Programs {
    /// Starts a program; `argv` may start with `VAR=value` entries. Returns its process, or why it cannot start.
    fn start(&self, argv: Vec<String>) -> Result<u32, String>;
    /// Started programs that have ended since the last call, and their wait statuses.
    fn ended(&self) -> Vec<(u32, i32)>;
    /// The longest the main loop may sleep now, in microseconds.
    fn rest(&self) -> u32;
    /// The mouse moved. True if a program (a game) has the pointer to itself: it was told, and the desktop's stays.
    fn pointer(&self, dx: i32, dy: i32) -> bool;
    /// The running programs' processes.
    fn processes(&self) -> Vec<Process>;
    /// The process holding the socket `(is TCP, handle)` of the network stack.
    fn socket_owners(&self) -> Vec<((bool, usize), u32)>;
    fn kill(&self, pid: u32) -> bool;
    /// Packets came in, or the network's timers ran: programs may wait for that.
    fn network(&self);
    /// Whether `pid` is one of its processes.
    fn has(&self, pid: u32) -> bool;
}

/// One row of the devices page: status 0 works, 1 works on a basic driver, 2 has none.
pub struct DeviceRow {
    pub status: i32,
    pub headline: String,
    pub detail: String,
    pub action: String,
}

/// Finds and installs drivers from the catalog.
pub trait DriverManager {
    fn rows(&self) -> Vec<DeviceRow>;
    fn summary(&self) -> String;
    /// Downloads, verifies and loads what helps. Returns how many were installed, or -1.
    fn fix(&self) -> i32;
}

/// The installer's screens' backends (types of the GUI module).
pub struct Installer {
    /// `ShellInstBackend`.
    pub wizard: *const c_void,
    /// `RecoveryBackend`.
    pub recovery: *const c_void,
}
// SAFETY: points at constants of the installer module.
unsafe impl Sync for Installer {}

/// Work that has to go on whatever has the foreground (the network's timers and packets).
pub trait Task {
    fn run(&self);
}
struct Tasks(UnsafeCell<Vec<&'static dyn Task>>);
// SAFETY: accessed with the kernel lock held.
unsafe impl Sync for Tasks {}
static TASKS: Tasks = Tasks(UnsafeCell::new(Vec::new()));
fn tasks() -> &'static mut Vec<&'static dyn Task> {
    // SAFETY: see the Sync impl; references are not kept.
    unsafe { &mut *TASKS.0.get() }
}
pub fn add_task(t: &'static dyn Task) {
    tasks().push(t);
}
/// A module's `exit` calls this before its memory goes.
pub fn remove_task(t: &'static dyn Task) {
    tasks().retain(|o| !core::ptr::addr_eq(*o, t));
}
/// Runs every task once. Whatever has the foreground calls this in its loop, at least every few milliseconds.
pub fn background() {
    for i in 0.. {
        let Some(t) = tasks().get(i).copied() else { break };
        t.run();
    }
    crate::cli::poll();
}

pub static SOUND: Slot<dyn Sound> = Slot::new();
pub static PLAYER: Slot<dyn Player> = Slot::new();
pub static PROGRAMS: Slot<dyn Programs> = Slot::new();
pub static GPU: Slot<dyn Gpu> = Slot::new();
pub static RADIO: Slot<dyn Radio> = Slot::new();
pub static DRIVERS: Slot<dyn DriverManager> = Slot::new();
pub static INSTALLER: Slot<Installer> = Slot::new();

/// Whether a provider lives in `range`.
pub(crate) fn used_by(range: &Range<usize>) -> bool {
    SOUND.within(range) || PLAYER.within(range) || GPU.within(range) || RADIO.within(range) || PROGRAMS.within(range) || DRIVERS.within(range) || INSTALLER.within(range)
        || tasks().iter().any(|t| range.contains(&(core::ptr::from_ref(*t).cast::<u8>() as usize)))
}
