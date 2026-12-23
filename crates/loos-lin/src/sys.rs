//! L1/L5: Linux x86-64 syscall layer over the LoOS executive model: processes,
//! threads (`clone`), futexes, pipes, signals, fork/exec/wait, time, VFS.

#[allow(unused_imports)]
use alloc::{boxed::Box, format, string::{String, ToString}, vec, vec::Vec};
use crate::errno::*;
const ENOTSOCK: i64 = 88;
const EOPNOTSUPP: i64 = 95;
const ENOTCONN: i64 = 107;
const ECONNRESET: i64 = 104;
const ECONNREFUSED: i64 = 111;
const EINPROGRESS: i64 = 115;
const EALREADY: i64 = 114;
const EDESTADDRREQ: i64 = 89;
use crate::fs::{normalize, resolve, Kind, LinFs, Stat};
use crate::loader;
use crate::mem::*;
use crate::mountns::MountNs;
use crate::ntsync::{self, NtSync};
use loos_vfs::UNLINKED_DIR;
use crate::wayland::{Frame as WaylandFrame, InFd, OutFd, Server as WaylandServer, SharedFd, KEYMAP_PATH};
use core::cell::RefCell;
use alloc::collections::{BTreeMap, VecDeque};
use alloc::rc::Rc;
use core::net::{IpAddr, Ipv4Addr};
use loos_net::stack::Stack;
use loos_net::tcp::State;

/// Process/thread id (one shared id space, as in Linux).
pub type Pid = u32;
/// Tag in a futex key's pid half marking a shared-memory futex (real pids stay far below it).
const SHARED_FUTEX: Pid = 0x8000_0000;

/// Base of the `liblooswin` bridge syscall range ("LO" << 16).
pub const BRIDGE_BASE: u64 = 0x4C4F_0000;
const AT_FDCWD: i32 = -100;
/// Wall-clock epoch offset (2025-10-09) added to the monotonic clock.
pub const EPOCH_BASE_S: u64 = 1_760_000_000;
const PIPE_CAP: usize = 64 * 1024;

/// CPU register state of a thread.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[allow(missing_docs)]
pub struct Regs {
    pub rax: u64,
    pub rbx: u64,
    pub rcx: u64,
    pub rdx: u64,
    pub rsi: u64,
    pub rdi: u64,
    pub rbp: u64,
    pub rsp: u64,
    pub r8: u64,
    pub r9: u64,
    pub r10: u64,
    pub r11: u64,
    pub r12: u64,
    pub r13: u64,
    pub r14: u64,
    pub r15: u64,
    pub rip: u64,
    pub rflags: u64,
    pub fs_base: u64,
    pub gs_base: u64,
}

/// The network the Linux layer's AF_INET sockets run on. The kernel implements it over its NIC-backed stack; a bare
/// [`Stack`] (host tests) implements it with no hardware to pump.
pub trait LinNet {
    /// The TCP/IP stack, if a network adapter exists.
    fn stack(&mut self) -> Option<&mut Stack>;
    /// Moves frames between the adapter and the stack and runs timers.
    fn pump(&mut self, now_ms: u64);
    /// The DNS server the network configuration names (DHCP), for `/etc/resolv.conf`.
    fn dns_server(&self) -> Option<[u8; 4]> {
        None
    }
}

impl LinNet for Stack {
    fn stack(&mut self) -> Option<&mut Stack> {
        Some(self)
    }
    fn pump(&mut self, now_ms: u64) {
        self.poll(now_ms);
    }
}

/// What a blocked thread waits for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Wait {
    /// futex word (pid, address).
    Futex(Pid, u64),
    /// `futex_waitv`: a set of futex words (index into [`LinSystem::futex_sets`]).
    FutexSet(u32),
    /// `ntsync` multi-object wait (id into the device's waiter table).
    NtSync(u64),
    /// Timed sleep.
    Sleep,
    /// Pipe readable/writable.
    Pipe(usize),
    /// A child to exit.
    Child,
    /// Console input.
    Stdin,
    /// Socket readable / connection pending.
    Sock(usize),
    /// `poll`/`select`/`epoll_wait`: re-checked after every event.
    Poll,
    /// eventfd counter.
    Event(usize),
    /// `CLONE_VFORK` parent: until child (pid) execs or exits; resumes returning the child pid.
    VFork(Pid),
    /// A timerfd read waiting for its expiry.
    Timer(usize),
}

/// Thread scheduling state.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TState {
    /// Can run.
    Runnable,
    /// Blocked inside a syscall.
    Blocked {
        /// Reason.
        wait: Wait,
        /// Syscall to re-run on wake (None: result is set by the waker).
        restart: Option<(u64, [u64; 6])>,
        /// Absolute deadline (ns).
        deadline: Option<u64>,
    },
}

/// A Linux thread.
#[derive(Clone, Debug)]
pub struct Thread {
    /// The last syscalls this thread made, oldest first (reported when the process crashes).
    pub recent: alloc::collections::VecDeque<(u64, [u64; 3], Sys)>,
    /// Thread id.
    pub tid: Pid,
    /// Owning process.
    pub pid: Pid,
    /// Registers.
    pub regs: Regs,
    /// State.
    pub state: TState,
    /// Blocked-signal mask.
    pub sigmask: u64,
    /// Pending signals.
    pub pending: u64,
    /// Alternate signal stack (sp, size).
    pub altstack: (u64, u64),
    /// `set_tid_address` / CLONE_CHILD_CLEARTID.
    pub clear_tid: u64,
    /// Robust futex list head.
    pub robust: u64,
    /// Deadline of a poll that is being re-run after a wake-up (so waking does not restart its timeout).
    pub resume_deadline: Option<u64>,
    /// x87/SSE/AVX register state (XSAVE standard-format image: FXSAVE legacy area, header at 512, AVX at 576),
    /// saved and restored by the kernel around each run.
    pub fx: Box<[u8; FX_SIZE]>,
    /// CPU exception behind the signal being delivered: (vector, error code, cr2).
    pub fault: Option<(u64, u64, u64)>,
    /// `prctl(PR_SET_NAME)` name (empty: the program's file name).
    pub name: String,
}

/// Size of a thread's saved FPU area: an XSAVE image for x87 | SSE | AVX (832 bytes) with room to spare.
pub const FX_SIZE: usize = 1024;

/// XSAVE features the kernel enabled for user code (bit 0 x87, 1 SSE, 2 AVX; 0 = FXSAVE only) and their image size.
static XSTATE: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);

/// Record what the CPU saves (`features` as in XCR0, 0 without XSAVE): signal frames then carry the extended
/// state the way Linux lays it out.
pub fn set_xstate(features: u32, size: u32) {
    XSTATE.store(u64::from(features) | u64::from(size) << 32, core::sync::atomic::Ordering::Relaxed);
}

/// (features, image size); features 0 means FXSAVE.
pub fn xstate() -> (u64, usize) {
    let v = XSTATE.load(core::sync::atomic::Ordering::Relaxed);
    (v & 0xffff_ffff, (v >> 32) as usize)
}

/// Make an XSAVE image safe and exact for XRSTOR: x87 and SSE are always taken from the legacy area (the kernel
/// edits xmm/MXCSR there), unknown feature bits and the reserved header are cleared (they would fault in ring 0),
/// and reserved MXCSR bits are dropped.
pub fn fx_sanitize(fx: &mut [u8; FX_SIZE]) {
    let mxcsr = u32::from_le_bytes(fx[24..28].try_into().unwrap()) & 0xffff;
    fx[24..28].copy_from_slice(&mxcsr.to_le_bytes());
    let (features, _) = xstate();
    let bv = (u64::from_le_bytes(fx[512..520].try_into().unwrap()) | 3) & features.max(3);
    fx[512..520].copy_from_slice(&bv.to_le_bytes());
    fx[520..576].fill(0);
}

/// After XSAVE: components the CPU found in their initial state are not written (their bytes are stale). Fill
/// them in, so every reader of the legacy area (signals, Prism, Win32 float returns) sees the real registers.
pub fn fx_normalize(fx: &mut [u8; FX_SIZE]) {
    let (features, size) = xstate();
    if features == 0 {
        return;
    }
    let bv = u64::from_le_bytes(fx[512..520].try_into().unwrap());
    if bv & 1 == 0 {
        fx[0..24].fill(0);
        fx[0] = 0x7f;
        fx[1] = 0x03;
        fx[32..160].fill(0);
    }
    if bv & 2 == 0 {
        fx[160..416].fill(0);
    }
    if bv & 4 == 0 && size > 576 {
        fx[576..size.min(FX_SIZE)].fill(0);
    }
    fx[512..520].copy_from_slice(&(features & 7).to_le_bytes());
}

/// Initial FPU state: x87 control word 0x37f, MXCSR 0x1f80 (all exceptions masked), AVX registers zero.
pub fn fx_default() -> Box<[u8; FX_SIZE]> {
    let mut fx = Box::new([0u8; FX_SIZE]);
    fx[0] = 0x7f;
    fx[1] = 0x03;
    fx[24..28].copy_from_slice(&0x1f80u32.to_le_bytes());
    fx[28..32].copy_from_slice(&0xffffu32.to_le_bytes()); // MXCSR_MASK
    fx[512] = 3; // XSTATE_BV: x87 + SSE from this image
    fx
}

/// Signal action (`struct kernel_sigaction`).
#[derive(Clone, Copy, Debug, Default)]
pub struct SigAct {
    /// SIG_DFL=0, SIG_IGN=1 or handler address.
    pub handler: u64,
    /// SA_* flags.
    pub flags: u64,
    /// SA_RESTORER trampoline.
    pub restorer: u64,
    /// Extra mask during the handler.
    pub mask: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MapKind {
    Uid,
    Gid,
    Setgroups,
}

/// A PID namespace: local pids are handed out in order, starting at 1 (the init).
#[derive(Clone, Debug, Default)]
pub struct PidNs {
    next: Pid,
}

impl PidNs {
    fn alloc(&mut self) -> Pid {
        self.next += 1;
        self.next
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum NsKind {
    Mnt,
    User,
    Pid,
    Ipc,
    Uts,
}

impl NsKind {
    const fn flag(self) -> u64 {
        match self {
            NsKind::Mnt => 0x2_0000,
            NsKind::User => 0x1000_0000,
            NsKind::Pid => 0x2000_0000,
            NsKind::Ipc => 0x0800_0000,
            NsKind::Uts => 0x0400_0000,
        }
    }
    const fn name(self) -> &'static str {
        match self {
            NsKind::Mnt => "mnt",
            NsKind::User => "user",
            NsKind::Pid => "pid",
            NsKind::Ipc => "ipc",
            NsKind::Uts => "uts",
        }
    }
}

enum FKind {
    Reg(String),
    Gen(Vec<u8>),
    Null,
    Zero,
    Random,
    Tty,
    PipeR(usize),
    PipeW(usize),
    Dir(String),
    Sock(usize),
    EventFd(usize),
    Epoll(usize),
    /// timerfd: index into `timers`.
    TimerFd(usize),
    /// `/dev/ntsync` itself (object creation and waits).
    NtSync,
    /// `/dev/dri/card0` (minor 0) / `/dev/dri/renderD128` (minor 128): minimal DRM
    /// render node so Mesa's loader probing finds a device and falls back to its
    /// software drivers (llvmpipe/lavapipe) instead of failing to find one.
    Dri(u32),
    /// One NT synchronization object created through `/dev/ntsync`.
    NtSyncObj(u32),
    /// A namespace file descriptor (`/proc/self/ns/mnt`, ...).
    Ns(NsKind, usize),
    /// `/proc/self/uid_map`, `gid_map`, `setgroups`.
    Map(MapKind),
}

/// A timerfd: next expiry on the monotonic clock (`now_ns` domain; 0 = disarmed) and the period.
#[derive(Clone, Copy, Debug, Default)]
pub struct Timer {
    next: u64,
    interval: u64,
    realtime: bool,
}

struct OpenFile {
    kind: FKind,
    off: u64,
    flags: u32,
}

type FileRef = Rc<RefCell<OpenFile>>;

#[derive(Clone)]
struct FdEnt {
    file: FileRef,
    cloexec: bool,
}

#[derive(Default)]
struct Sock {
    key: Option<String>,
    listening: bool,
    backlog: VecDeque<usize>,
    peer: Option<usize>,
    peer_closed: bool,
    rx: VecDeque<u8>,
    closed: bool,
    udp: Option<usize>,
    /// Handle of a real TCP connection in the network stack.
    tcp: Option<usize>,
    /// Default destination of a connected UDP socket.
    udp_peer: Option<(Ipv4Addr, u16)>,
    datagram: bool,
    /// Passed fds by the stream position of the first byte of the message that carried them.
    rights: VecDeque<(u64, Vec<FileRef>)>,
    /// Bytes ever queued / consumed on `rx` (stream positions for `rights`).
    rx_tail: u64,
    rx_head: u64,
    wayland: Option<WaylandServer>,
    /// Local SOCK_SEQPACKET / SOCK_DGRAM: `rx` holds whole messages whose lengths are in `msgs`.
    packet: bool,
    msgs: VecDeque<usize>,
}

struct Pipe {
    buf: VecDeque<u8>,
    readers: usize,
    writers: usize,
    /// Bumped whenever bytes go in or out (edge-triggered epoll).
    gen: u64,
}

/// One thread blocked in `NTSYNC_IOC_WAIT_ANY` / `WAIT_ALL`.
struct NtWait {
    tid: Pid,
    /// `struct ntsync_wait_args *` from the ioctl (for writing `index`).
    args: u64,
    /// Object ids from the child descriptors (the alert event, if any, is separate).
    ids: Vec<u32>,
    alert: Option<u32>,
    all: bool,
    owner: u32,
}

/// A Linux process.
#[derive(Clone)]
pub struct Process {
    /// Pid.
    pub pid: Pid,
    /// Parent pid (0 = none).
    pub ppid: Pid,
    /// Address space.
    pub mem: UserMem,
    fds: BTreeMap<i32, FdEnt>,
    /// Working directory.
    pub cwd: String,
    /// Executable path.
    pub exe: String,
    /// argv (for /proc/self/cmdline).
    pub argv: Vec<String>,
    /// Signal actions (index = signo).
    pub acts: Vec<SigAct>,
    /// Threads.
    pub threads: Vec<Pid>,
    /// Wait status once zombie.
    pub exit: Option<i32>,
    /// umask.
    pub umask: u32,
    /// File-backed MAP_SHARED mappings: (start, length, path, file offset) — written back on msync/munmap/exit.
    pub fmaps: Vec<(u64, u64, String, u64)>,
    /// RLIMIT_NOFILE (soft, hard): the soft limit bounds descriptor numbers. Programs such as wineserver raise
    /// the soft limit to the hard one and expect more than 1024 descriptors.
    pub nofile: (u64, u64),
    /// Per-process mount namespace (shared by fork, copied by unshare(CLONE_NEWNS)).
    pub mnt_ns: Rc<RefCell<MountNs>>,
    /// Inside a user namespace (getuid/getgid report 0).
    pub userns: bool,
    /// UTS hostname (`uname` nodename).
    pub hostname: String,
    /// PID namespace in which this process's children are born.
    pub child_pid_ns: Rc<RefCell<PidNs>>,
    /// This process's PID inside its own PID namespace (`getpid`).
    pub local_pid: Pid,
    /// Parent PID inside the same namespace (0 for a namespace init).
    pub local_ppid: Pid,
    /// uid/gid inside a user namespace (`getuid`/`getgid`).
    pub uid: u32,
    /// gid inside a user namespace.
    pub gid: u32,
    /// Writable uid map: (inside, outside, count).
    pub uid_map: Vec<(u32, u32, u32)>,
    /// Writable gid map: (inside, outside, count).
    pub gid_map: Vec<(u32, u32, u32)>,
    /// CPU time consumed (user + syscall service + interpreter), nanoseconds; filled by the kernel scheduler glue.
    pub cpu_ns: u64,
    /// Display work for this process's windows (frame upload/present time), nanoseconds.
    pub gpu_ns: u64,
    /// Bytes read from regular files through read-like syscalls.
    pub io_read: u64,
    /// Bytes written to regular files through write-like syscalls.
    pub io_write: u64,
}

/// Outcome of a syscall.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Sys {
    /// Value for RAX (already stored in the thread's regs).
    Ret(i64),
    /// Thread is blocked.
    Blocked,
    /// This thread ended.
    ThreadExit,
    /// Whole process ended with this wait-status.
    ProcessExit(i32),
    /// `execve` replaced the image (regs fully rewritten).
    Exec,
    /// `rt_sigreturn` restored regs (RAX is the restored value).
    Restored,
    /// `execve` of a program another loader runs (a Mach-O): the request is in
    /// [`LinSystem::foreign_exec`]; that loader finishes it with [`LinSystem::exec_image`].
    ExecForeign,
}

/// An `execve` handed to another loader (see [`Sys::ExecForeign`]).
#[derive(Clone, Debug)]
pub struct ForeignExec {
    /// Calling thread.
    pub tid: Pid,
    /// Absolute path of the program.
    pub path: String,
    /// Arguments.
    pub argv: Vec<String>,
    /// Environment.
    pub envp: Vec<String>,
}

/// Is this the start of a Mach-O file (thin 64-bit or universal)?
pub fn is_macho(head: &[u8]) -> bool {
    matches!(head.get(..4), Some([0xcf, 0xfa, 0xed, 0xfe] | [0xca, 0xfe, 0xba, 0xbe]))
}

/// What `deliver_signal` did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Delivery {
    /// Nothing deliverable.
    None,
    /// Frame pushed; thread will enter the handler.
    Handler(u32),
    /// Default action killed the process (wait status).
    Killed(u32),
}

/// Bridge into the LoOS/Win32 API (`liblooswin`).
pub trait Bridge {
    /// Handle `func = nr - BRIDGE_BASE` for thread `tid`.
    fn call(&mut self, tid: Pid, mem: &mut UserMem, func: u32, a: [u64; 6]) -> i64;
}

/// The Linux subsystem state.
pub struct LinSystem<F: LinFs> {
    /// Filesystem.
    pub fs: F,
    /// Page cache of files mapped `MAP_SHARED` (or handed to the compositor): every mapping of a
    /// path aliases these pages, so a client's drawing into a memfd is live for the compositor.
    page_cache: BTreeMap<String, SharedBuf>,
    /// Clipboard pipes a client writes its selection into: (connection, read end). See [`LinSystem::take_clipboard`].
    clip_in: Vec<(usize, FileRef)>,
    /// Pipe write ends clients passed with `wl_data_offer.receive`, by token, until the text is written.
    clip_out: BTreeMap<u32, FileRef>,
    next_clip_token: u32,
    /// The desktop clipboard's text, for connections made after it was set.
    clip_text: Option<Vec<u8>>,
    /// `futex_waitv` wait sets: id -> (waiting thread, the (pid, address) keys it waits on).
    futex_sets: BTreeMap<u32, (Pid, Vec<(Pid, u64)>)>,
    next_futex_set: u32,
    /// memfd seals by file (files without an entry are sealed against new seals).
    seals: BTreeMap<String, u32>,
    /// Unlinked files kept for open descriptors: hidden path -> open-file objects still referring to it.
    unlinked_open: BTreeMap<String, usize>,
    /// The vDSO time page shared (read-only) by every process; see [`Self::set_clock_page`].
    vvar: SharedBuf,
    /// Output size advertised to Wayland clients.
    pub wayland_screen: (u32, u32),
    /// Client area of a maximized Linux window (screen minus LoOS window frame).
    pub wayland_work_area: (u32, u32),
    procs: BTreeMap<Pid, Process>,
    threads: BTreeMap<Pid, Thread>,
    sweeps: u64,
    /// Page-cache paths mapped `MAP_SHARED` through a writable descriptor: their bytes may be newer than the
    /// file's, so they are written back when no mapping uses them any more.
    cache_writable: alloc::collections::BTreeSet<String>,
    pipes: Vec<Pipe>,
    socks: Vec<Sock>,
    next_id: Pid,
    /// Monotonic clock in ns (driven by [`LinSystem::advance`]).
    pub now_ns: u64,
    /// Unix time (s) at `now_ns == 0`; the kernel sets it from the RTC.
    pub epoch_base_s: u64,
    /// Syscall numbers that returned ENOSYS, with how often (a to-do list for the compatibility layer).
    pub missing: BTreeMap<u64, u32>,
    /// Bytes written to the console (fd on /dev/tty).
    pub console_out: Vec<u8>,
    /// Diagnostics for the system log (never mixed into program output).
    pub diag: String,
    /// Log every syscall to the console (strace-style).
    pub trace: bool,
    /// When set, trace only these syscall numbers.
    pub trace_only: Option<Vec<u64>>,
    /// When set, trace only the first process whose argv contains this text (`strace@explorer`); its pid once seen.
    pub trace_proc: Option<String>,
    trace_pid: Option<Pid>,
    /// Last I/O fingerprint pollers were checked against, and when they were last swept.
    io_seen: u64,
    poll_sweep_ns: u64,
    /// Diagnostics: per process, the last fd poll/epoll reported ready ("fd N <what> ev X").
    pub last_ready: BTreeMap<Pid, String>,
    /// When set, reads from the console return EOF instead of blocking (batch runs).
    pub stdin_eof: bool,
    console_in: VecDeque<u8>,
    /// The console's `termios`, the line being typed in canonical mode, a pending Ctrl-D, and the
    /// window size (rows, columns) the terminal on screen has.
    termios: [u8; 36],
    tty_line: Vec<u8>,
    tty_eof: bool,
    pub tty_size: (u16, u16),
    bridge: Option<Box<dyn Bridge>>,
    rng: u64,
    wakeq: Vec<Pid>,
    deferred: Vec<(Pid, Option<Pid>, u32)>,
    /// CPUs visible to Linux programs (the BSP plus the AP workers that run game threads).
    pub cpus: u32,
    /// Optional LoOS network stack used by AF_INET datagram sockets.
    net: Option<Box<dyn LinNet>>,
    eventfds: Vec<(u64, bool)>,
    /// timerfds.
    pub(crate) timers: Vec<Timer>,
    /// NT synchronization objects (`/dev/ntsync`) and threads blocked on them.
    ntsync: NtSync,
    ntsync_waits: BTreeMap<u64, NtWait>,
    next_ntsync_wait: u64,
    /// epoll sets: (fd, events, data, activity seen at the last report for EPOLLET).
    /// epoll sets: (fd, events, data, last activity reported, the open file registered). A
    /// registration belongs to the open file, as on Linux: once that file is closed it is gone, even
    /// if the fd number is reused (its data would point at the old file's freed watcher).
    epolls: Vec<Vec<(i32, u32, u64, u64, alloc::rc::Weak<RefCell<OpenFile>>)>>,
    /// The pending [`Sys::ExecForeign`] request.
    pub foreign_exec: Option<ForeignExec>,
    /// Namespace inherited by new processes.
    root_ns: Rc<RefCell<MountNs>>,
    /// Mount namespaces addressable by `/proc/self/ns/mnt` descriptors.
    ns_reg: BTreeMap<usize, Rc<RefCell<MountNs>>>,
    /// PID namespace inherited by new processes.
    root_pid_ns: Rc<RefCell<PidNs>>,
    /// PID namespaces addressable by `/proc/self/ns/pid` descriptors.
    pid_ns_reg: BTreeMap<usize, Rc<RefCell<PidNs>>>,
}

#[path = "sysio.rs"]
mod sysio;

fn err<T>(e: i64) -> Result<T, i64> {
    Err(e)
}

/// Render a uid/gid map the way `/proc/self/{uid,gid}_map` presents it.
fn map_text(map: &[(u32, u32, u32)]) -> String {
    if map.is_empty() {
        return "0 1000 1\n".into();
    }
    map.iter().map(|&(inside, outside, count)| format!("{inside} {outside} {count}\n")).collect()
}

impl<F: LinFs> LinSystem<F> {
    /// New subsystem over `fs`. Pid 1 is reserved.
    pub fn new(fs: F) -> Self {
        let root_ns = Rc::new(RefCell::new(MountNs::default()));
        let mut ns_reg = BTreeMap::new();
        ns_reg.insert(Rc::as_ptr(&root_ns) as usize, root_ns.clone());
        let root_pid_ns = Rc::new(RefCell::new(PidNs::default()));
        let mut pid_ns_reg = BTreeMap::new();
        pid_ns_reg.insert(Rc::as_ptr(&root_pid_ns) as usize, root_pid_ns.clone());
        Self {
            foreign_exec: None,
            root_ns,
            ns_reg,
            root_pid_ns,
            pid_ns_reg,
            fs,
            procs: BTreeMap::new(),
            threads: BTreeMap::new(),
            sweeps: 0,
            cache_writable: Default::default(),
            pipes: Vec::new(),
            socks: vec![Sock { key: Some("unix:/run/user/1000/wayland-0".into()), listening: true, ..Sock::default() }],
            page_cache: BTreeMap::new(),
            clip_in: Vec::new(),
            clip_out: BTreeMap::new(),
            next_clip_token: 1,
            clip_text: None,
            futex_sets: BTreeMap::new(),
            next_futex_set: 1,
            seals: BTreeMap::new(),
            unlinked_open: BTreeMap::new(),
            wayland_screen: (1024, 768),
            wayland_work_area: (1024, 720),
            vvar: {
                let mut pb = PageBuf::default();
                pb.write_at(0, &[1; 8]); // allocate the page now: its address must never change
                Rc::new(RefCell::new(pb))
            },
            next_id: 100,
            now_ns: 0,
            epoch_base_s: EPOCH_BASE_S,
            missing: BTreeMap::new(),
            console_out: Vec::new(),
            diag: String::new(),
            trace: false,
            trace_only: None,
            trace_proc: None,
            trace_pid: None,
            last_ready: BTreeMap::new(),
            io_seen: 0,
            poll_sweep_ns: 0,
            stdin_eof: false,
            console_in: VecDeque::new(),
            termios: cooked_termios(),
            tty_line: Vec::new(),
            tty_eof: false,
            tty_size: (24, 80),
            bridge: None,
            rng: 0x9E37_79B9_7F4A_7C15,
            wakeq: Vec::new(),
            deferred: Vec::new(),
            cpus: 1,
            net: None,
            eventfds: Vec::new(),
            timers: Vec::new(),
            epolls: Vec::new(),
            ntsync: NtSync::new(),
            ntsync_waits: BTreeMap::new(),
            next_ntsync_wait: 1,
        }
    }

    /// Install the liblooswin bridge.
    pub fn set_bridge(&mut self, b: Box<dyn Bridge>) {
        self.bridge = Some(b);
    }
    /// Attaches the LoOS network to Linux AF_INET sockets.
    pub fn attach_net(&mut self, net: impl LinNet + 'static) {
        self.net = Some(Box::new(net));
    }
    /// True when a network is attached (even if its adapter is absent).
    pub fn net_attached(&self) -> bool {
        self.net.is_some()
    }
    fn stack_mut(&mut self) -> Option<&mut Stack> {
        self.net.as_mut().and_then(|n| n.stack())
    }
    /// True when some thread waits on I/O (so the caller must keep pumping the network instead of declaring deadlock).
    pub fn io_waiters(&self) -> bool {
        self.threads.values().any(|t| matches!(t.state, TState::Blocked { wait: Wait::Poll | Wait::Sock(_), .. }))
    }
    /// Polls the attached network. The kernel calls this from its timer/NIC loop.
    pub fn poll_net(&mut self, now_ms: u64) {
        if let Some(net) = self.net.as_mut() {
            net.pump(now_ms);
        }
        let io: Vec<usize> = self.socks.iter().enumerate().filter_map(|(i, s)| (s.udp.is_some() || s.tcp.is_some()).then_some(i)).collect();
        for i in io {
            self.wake_where(|t| matches!(t.state, TState::Blocked { wait: Wait::Sock(q), .. } if q == i));
        }
        self.wake_pollers();
        self.drain();
    }

    /// The shared page cache for `path`, created from the file's current bytes. Entries no mapping
    /// or compositor pool uses any more are dropped.
    /// The file at `path` changed outside the cache (truncated, renamed, unlinked): forget a cached copy no
    /// mapping uses. A mapped one stays: the mappings keep seeing the bytes they map, as before.
    fn cache_invalidate(&mut self, path: &str) {
        if self.page_cache.get(path).is_some_and(|b| Rc::strong_count(b) == 1) {
            self.page_cache.remove(path);
            self.cache_writable.remove(path);
        }
    }

    fn cached_file(&mut self, path: &str) -> Result<SharedBuf, i64> {
        self.drop_unused_cache();
        if let Some(b) = self.page_cache.get(path) {
            return Ok(b.clone());
        }
        let st = self.fs.lstat(path)?;
        let mut bytes = vec![0u8; st.size.min(1 << 30) as usize];
        let n = self.fs.read(path, 0, &mut bytes)?;
        let mut pb = PageBuf::default();
        pb.write_at(0, &bytes[..n]);
        pb.grow_to(st.size as usize);
        let b = Rc::new(RefCell::new(pb));
        self.page_cache.insert(path.into(), b.clone());
        Ok(b)
    }

    /// `process_vm_readv` / `process_vm_writev(pid, local_iov, liovcnt, remote_iov, riovcnt, flags)`: copy between
    /// this process's memory and another's (all processes run as one user, so any may be accessed). Like Linux,
    /// a fault in the remote range ends the copy early and the bytes copied so far are returned. Wine's server
    /// reads and writes Windows processes' memory this way (ReadProcessMemory, VirtualAllocEx, ...).
    fn process_vm(&mut self, p: &mut Process, write: bool, a: [u64; 6]) -> Result<Sys, i64> {
        const IOV_MAX: u64 = 1024;
        if a[5] != 0 {
            return err(EINVAL);
        }
        if a[2] > IOV_MAX || a[4] > IOV_MAX {
            return err(EINVAL);
        }
        let iovs = |mem: &mut UserMem, at: u64, n: u64| -> Result<Vec<(u64, u64)>, i64> {
            (0..n).map(|i| Ok((mem.read_u64(at + i * 16)?, mem.read_u64(at + i * 16 + 8)?))).collect()
        };
        let local = iovs(&mut p.mem, a[1], a[2])?;
        let remote = iovs(&mut p.mem, a[3], a[4])?;
        let pid = a[0] as Pid;
        let own = pid == p.pid;
        if !own && self.procs.get(&pid).is_none_or(|q| q.exit.is_some()) {
            return err(ESRCH);
        }
        if write {
            // Gather the local bytes, then scatter them into the remote ranges.
            let mut data = Vec::new();
            for &(base, len) in &local {
                data.extend(p.mem.read_vec(base, len as usize)?);
            }
            let mem = if own { &mut p.mem } else { &mut self.procs.get_mut(&pid).unwrap().mem };
            let mut done = 0usize;
            for &(base, len) in &remote {
                let n = (len as usize).min(data.len() - done);
                if n == 0 || mem.write(base, &data[done..done + n]).is_err() {
                    break;
                }
                done += n;
            }
            return if done == 0 && !data.is_empty() { err(EFAULT) } else { Ok(Sys::Ret(done as i64)) };
        }
        let mut data = Vec::new();
        {
            let mem = if own { &mut p.mem } else { &mut self.procs.get_mut(&pid).unwrap().mem };
            for &(base, len) in &remote {
                match mem.read_vec(base, len as usize) {
                    Ok(v) => data.extend(v),
                    Err(_) => break,
                }
            }
        }
        let want: u64 = remote.iter().map(|r| r.1).sum();
        if data.is_empty() && want != 0 {
            return err(EFAULT);
        }
        let mut done = 0usize;
        for &(base, len) in &local {
            let n = (len as usize).min(data.len() - done);
            if n == 0 {
                break;
            }
            p.mem.write(base, &data[done..done + n])?;
            done += n;
        }
        Ok(Sys::Ret(done as i64))
    }

    /// Drop page-cache entries no mapping uses any more, writing their bytes to the file first: a mapping
    /// can end without munmap (replaced by another MAP_FIXED mapping, as Wine does when it reuses a view's
    /// address), and the cache is the file's newest content.
    ///
    /// Entries only ever mapped read-only (libraries, DLLs, fonts: almost all of them) stay cached, like Linux's
    /// page cache: the next process that maps them shares the same pages instead of reading the file again.
    /// Writes, truncation, renames and unlinks keep them in step (see `cache_invalidate`).
    fn drop_unused_cache(&mut self) {
        let unused: Vec<String> = self.page_cache.iter().filter(|(p, b)| Rc::strong_count(b) == 1 && self.cache_writable.contains(*p)).map(|(p, _)| p.clone()).collect();
        for path in unused {
            self.cache_writable.remove(&path);
            let b = self.page_cache.remove(&path).unwrap();
            let Ok(st) = self.fs.lstat(&path) else { continue }; // deleted meanwhile
            let mut bytes = vec![0u8; (st.size as usize).min(b.borrow().len())];
            b.borrow().read_at(0, &mut bytes);
            let _ = self.fs.write(&path, 0, &bytes);
        }
    }

    /// Activity counter of an open file: moves whenever its readiness may have changed
    /// (data in or out, counters, timers). Edge-triggered epoll reports only when it moved.
    pub(crate) fn activity(&self, f: &FileRef) -> u64 {
        match f.borrow().kind {
            FKind::Sock(i) => {
                let s = &self.socks[i];
                let drained = s.peer.map_or(0, |pe| self.socks[pe].rx_head);
                s.rx_tail.wrapping_add(drained).wrapping_add(s.backlog.len() as u64).wrapping_add(s.peer_closed as u64)
            }
            FKind::PipeR(i) | FKind::PipeW(i) => self.pipes[i].gen.wrapping_add(self.pipes[i].writers as u64 * 7 + self.pipes[i].readers as u64 * 13),
            FKind::EventFd(i) => self.eventfds[i].0,
            FKind::TimerFd(i) => self.timers[i].next ^ (self.now_ns >= self.timers[i].next) as u64,
            _ => 0,
        }
    }

    /// Queue a message for local socket `i`; `fds` travel with its first byte (SCM_RIGHTS).
    fn sock_push(&mut self, i: usize, data: &[u8], fds: Vec<FileRef>) {
        let s = &mut self.socks[i];
        if !fds.is_empty() {
            s.rights.push_back((s.rx_tail, fds));
        }
        s.rx.extend(data);
        s.rx_tail += data.len() as u64;
        if s.packet {
            s.msgs.push_back(data.len());
        }
    }

    /// Take up to `max` received bytes from local socket `i`, plus the fds sent with them. Like Linux,
    /// a read never runs into a later message that carries fds, so every fd set arrives with exactly
    /// the bytes it was sent with. Packet sockets return one whole message (excess is discarded).
    fn sock_pop(&mut self, i: usize, max: usize) -> (Vec<u8>, Vec<FileRef>) {
        let s = &mut self.socks[i];
        let start = s.rx_head;
        let fds = match s.rights.front() {
            Some((pos, _)) if *pos <= start => s.rights.pop_front().unwrap().1,
            _ => Vec::new(),
        };
        let (take, keep) = if s.packet {
            let l = s.msgs.pop_front().unwrap_or(s.rx.len());
            (l, l.min(max))
        } else {
            let limit = s.rights.front().map_or(usize::MAX, |(pos, _)| (pos - start) as usize);
            let n = max.min(s.rx.len()).min(limit);
            (n, n)
        };
        let take = take.min(s.rx.len());
        let mut out: Vec<u8> = s.rx.drain(..take).collect();
        out.truncate(keep);
        s.rx_head += take as u64;
        (out, fds)
    }

    fn wake_pollers(&mut self) {
        self.wake_where(|t| matches!(t.state, TState::Blocked { wait: Wait::Poll, .. }));
    }

    /// Takes frames committed by Wayland clients, keyed by connection, and lets those clients
    /// draw their next frame (`wl_surface.frame` callbacks fire once a frame was presented).
    /// With `fire_callbacks_now` false the caller reports presentation later through
    /// [`Self::wayland_presented`] (callbacks then pace clients at the display refresh).
    pub fn take_wayland_frames(&mut self, fire_callbacks_now: bool) -> Vec<(usize, WaylandFrame)> {
        let time_ms = (self.now_ns / 1_000_000) as u32;
        let mut out = Vec::new();
        for i in 0..self.socks.len() {
            if let Some(server) = self.socks[i].wayland.as_mut() {
                let frames = server.take_frames();
                if !frames.is_empty() && fire_callbacks_now {
                    server.frames_presented(time_ms);
                }
                out.extend(frames.into_iter().map(|f| (i, f)));
                self.wayland_flush(i);
            }
        }
        out
    }

    /// True while any Wayland client waits on a `wl_surface.frame` callback.
    pub fn has_wayland_frame_callbacks(&self) -> bool {
        self.socks.iter().any(|s| s.wayland.as_ref().is_some_and(|w| w.has_pending_frame_callbacks()))
    }

    /// The screen showing the latest Wayland frames was presented: fire every pending
    /// `wl_surface.frame` callback, so clients draw their next frame at the display's pace.
    pub fn wayland_presented(&mut self) {
        // Clients compare callback times with their own CLOCK_MONOTONIC (GTK, Firefox's vsync).
        let time_ms = (self.now_ns / 1_000_000) as u32;
        for i in 0..self.socks.len() {
            if let Some(server) = self.socks[i].wayland.as_mut() {
                server.frames_presented(time_ms);
                self.wayland_flush(i);
            }
        }
    }

    /// Surfaces clients asked to activate (`xdg_activation_v1`), keyed by connection.
    pub fn take_wayland_activations(&mut self) -> Vec<(usize, u32)> {
        let mut out = Vec::new();
        for (i, s) in self.socks.iter_mut().enumerate() {
            if let Some(server) = s.wayland.as_mut() {
                out.extend(server.take_activations().into_iter().map(|c| (i, c)));
            }
        }
        out
    }

    /// Windows to drag with the mouse (`xdg_toplevel.move`), keyed by connection.
    pub fn take_wayland_moves(&mut self) -> Vec<(usize, u32)> {
        let mut out = Vec::new();
        for (i, s) in self.socks.iter_mut().enumerate() {
            if let Some(server) = s.wayland.as_mut() {
                out.extend(server.take_moves().into_iter().map(|c| (i, c)));
            }
        }
        out
    }

    /// Surfaces whose windows should close, keyed by connection (role destroyed or client gone).
    pub fn take_wayland_closed(&mut self) -> Vec<(usize, u32)> {
        let mut out = Vec::new();
        for (i, s) in self.socks.iter_mut().enumerate() {
            if let Some(server) = s.wayland.as_mut() {
                out.extend(server.take_closed().into_iter().map(|c| (i, c)));
            }
        }
        out
    }

    /// True while connection `conn` still has its client.
    pub fn wayland_alive(&self, conn: usize) -> bool {
        self.socks.get(conn).is_some_and(|s| s.wayland.is_some() && s.peer.is_some() && !s.peer_closed)
    }

    /// Text a program put on the clipboard (copy), once it has written all of it: (connection, text).
    pub fn take_clipboard(&mut self) -> Option<(usize, Vec<u8>)> {
        let done = self.clip_in.iter().position(|(_, f)| matches!(f.borrow().kind, FKind::PipeR(i) if self.pipes[i].writers == 0))?;
        let (conn, f) = self.clip_in.remove(done);
        let FKind::PipeR(i) = f.borrow().kind else { unreachable!() };
        let text: Vec<u8> = self.pipes[i].buf.drain(..).take(1 << 20).collect();
        self.release(f);
        Some((conn, text))
    }

    /// The desktop clipboard changed: every Wayland client is told (the one it came from, `from`, keeps its source).
    pub fn set_clipboard(&mut self, text: Option<Vec<u8>>, from: Option<usize>) {
        self.clip_text = text.clone();
        for conn in 0..self.socks.len() {
            if let Some(w) = self.socks[conn].wayland.as_mut() {
                w.set_clipboard(text.clone(), from == Some(conn));
                self.wayland_flush(conn);
            }
        }
    }

    fn wake_all_pipes(&mut self) {
        self.wake_where(|t| matches!(t.state, TState::Blocked { wait: Wait::Pipe(_), .. }));
        self.wake_pollers();
    }

    /// Deliver compositor input/requests to connection `conn` (pointer, keys, close).
    pub fn wayland_input(&mut self, conn: usize, f: impl FnOnce(&mut WaylandServer)) {
        if let Some(server) = self.socks.get_mut(conn).and_then(|s| s.wayland.as_mut()) {
            f(server);
            self.wayland_flush(conn);
        }
    }

    /// The surface holding a locked pointer (game mouse capture) on connection `conn`, if any.
    pub fn wayland_captured(&self, conn: usize) -> Option<u32> {
        self.socks.get(conn).and_then(|s| s.wayland.as_ref()).and_then(|w| w.captured())
    }

    /// Move a server socket's pending events (and the fds they carry) to its client.
    fn wayland_flush(&mut self, srv: usize) {
        let Some(server) = self.socks[srv].wayland.as_mut() else { return };
        let events = server.take_events();
        let paths = server.take_out_fds();
        let Some(cli) = self.socks[srv].peer else { return };
        if events.is_empty() {
            return;
        }
        let mut files = Vec::new();
        for out in paths {
            match out {
                OutFd::Path(path) => {
                    let kind = if path == "/dev/null" { FKind::Null } else { FKind::Reg(path) };
                    files.push(self.new_fd(kind, 0));
                }
                OutFd::Pipe(_) => {
                    // wl_data_source.send: the client writes its selection into the pipe and closes it
                    self.pipes.push(Pipe { buf: VecDeque::new(), readers: 0, writers: 0, gen: 0 });
                    let i = self.pipes.len() - 1;
                    let reader = self.new_fd(FKind::PipeR(i), 0);
                    files.push(self.new_fd(FKind::PipeW(i), 1));
                    self.clip_in.push((srv, reader));
                }
            }
        }
        self.sock_push(cli, &events, files);
        self.wake_where(|t| matches!(t.state, TState::Blocked { wait: Wait::Sock(q), .. } if q == cli));
        self.wake_pollers();
    }

    /// Feed client bytes (and passed fds) to the compositor connection `srv`.
    fn wayland_feed(&mut self, srv: usize, data: &[u8], rights: Vec<FileRef>) -> Result<(), i64> {
        let mut shared = Vec::new();
        for r in rights {
            let (path, pipe_w) = match &r.borrow().kind {
                FKind::Reg(path) => (Some(path.clone()), false),
                FKind::PipeW(_) => (None, true),
                _ => (None, false),
            };
            match (path, pipe_w) {
                (Some(path), _) => shared.push(InFd::File(SharedFd { buf: self.cached_file(&path)? })),
                (None, true) => {
                    // wl_data_offer.receive: LoOS writes the clipboard text into this pipe
                    let t = self.next_clip_token;
                    self.next_clip_token += 1;
                    self.clip_out.insert(t, r.clone());
                    shared.push(InFd::Pipe(t));
                }
                _ => return err(EINVAL),
            }
        }
        let r = self.socks[srv].wayland.as_mut().unwrap().receive_with(data, shared);
        let writes = self.socks[srv].wayland.as_mut().unwrap().take_clip_writes();
        for (t, bytes) in writes {
            let Some(f) = self.clip_out.remove(&t) else { continue };
            if let FKind::PipeW(i) = f.borrow().kind {
                self.pipes[i].buf.extend(bytes);
                self.pipes[i].gen += 1;
            }
            self.release(f); // the reader sees the end of the text
        }
        self.wake_all_pipes();
        self.wayland_flush(srv);
        r.map_err(|_| EPROTO)
    }
    /// Process by pid.
    pub fn process(&self, pid: Pid) -> Option<&Process> {
        self.procs.get(&pid)
    }
    /// Mutable process (tests, kernel glue).
    pub fn process_mut(&mut self, pid: Pid) -> Option<&mut Process> {
        self.procs.get_mut(&pid)
    }
    /// The filesystem together with one process (a loader reading files into its memory).
    pub fn fs_and_process(&mut self, pid: Pid) -> Option<(&mut F, &mut Process)> {
        let p = self.procs.get_mut(&pid)?;
        Some((&mut self.fs, p))
    }
    /// All thread ids, ascending.
    /// Live processes (zombies excluded) and threads, for status reports.
    pub fn counts(&self) -> (usize, usize) {
        (self.procs.values().filter(|p| p.exit.is_none()).count(), self.threads.len())
    }
    /// Whether `tid` belongs to the process selected by [`Self::trace_proc`] (always, without one).
    fn trace_this(&mut self, tid: Pid) -> bool {
        let Some(want) = &self.trace_proc else { return true };
        let Some(pid) = self.threads.get(&tid).map(|t| t.pid) else { return false };
        // A traced process that exited (a daemon's first stage) hands tracing to the next match.
        if self.trace_pid.is_some_and(|p| self.procs.get(&p).is_none_or(|p| p.exit.is_some())) {
            self.trace_pid = None;
        }
        match self.trace_pid {
            Some(p) => p == pid,
            None => {
                let hit = want.parse::<Pid>().map_or_else(
                    |_| self.procs.get(&pid).is_some_and(|p| p.argv.iter().any(|a| a.contains(want.as_str()))),
                    |n| n == pid,
                );
                if hit {
                    self.trace_pid = Some(pid);
                }
                hit
            }
        }
    }
    /// Processes that have not exited.
    pub fn live_processes(&self) -> impl Iterator<Item = &Process> {
        self.procs.values().filter(|p| p.exit.is_none())
    }
    /// Open file descriptions of a process (its handle count for status reports).
    pub fn fd_count(&self, pid: Pid) -> usize {
        self.procs.get(&pid).map_or(0, |p| p.fds.len())
    }
    /// The process holding socket `sock` (index into the socket table), if any.
    pub fn sock_owner(&self, sock: usize) -> Option<Pid> {
        self.procs.values().find(|p| p.fds.values().any(|e| matches!(e.file.borrow().kind, FKind::Sock(i) if i == sock))).map(|p| p.pid)
    }
    /// Every real network socket mapped to its owner: `(true, tcp_handle)` / `(false, udp_handle)` -> pid.
    pub fn socket_owners(&self) -> BTreeMap<(bool, usize), Pid> {
        let mut out = BTreeMap::new();
        for p in self.procs.values() {
            if p.exit.is_some() {
                continue;
            }
            for e in p.fds.values() {
                if let FKind::Sock(i) = e.file.borrow().kind {
                    if let Some(h) = self.socks[i].tcp {
                        out.insert((true, h), p.pid);
                    }
                    if let Some(h) = self.socks[i].udp {
                        out.insert((false, h), p.pid);
                    }
                }
            }
        }
        out
    }
    /// All thread ids.
    /// Round robin: the first runnable thread after `last` (wrapping), without collecting the thread table.
    pub fn next_runnable(&self, last: Pid) -> Option<Pid> {
        let run = |(&t, th): (&Pid, &Thread)| (th.state == TState::Runnable).then_some(t);
        self.threads.range(last.saturating_add(1)..).find_map(run).or_else(|| self.threads.range(..=last).find_map(run))
    }

    pub fn thread_ids(&self) -> Vec<Pid> {
        self.threads.keys().copied().collect()
    }
    /// Earliest blocking deadline (ns) of any thread, if one exists.
    pub fn next_deadline(&self) -> Option<u64> {
        let timers = self.timers.iter().filter(|t| t.next > self.now_ns).map(|t| t.next);
        self.threads.values().filter_map(|t| if let TState::Blocked { deadline, .. } = &t.state { *deadline } else { None }).chain(timers).min()
    }

    /// Expirations of timerfd `i` up to now; consumes them (re-arming periodic timers).
    fn timer_take(&mut self, i: usize) -> u64 {
        let now = self.now_ns;
        let t = &mut self.timers[i];
        if t.next == 0 || now < t.next {
            return 0;
        }
        if t.interval == 0 {
            t.next = 0;
            return 1;
        }
        let n = 1 + (now - t.next) / t.interval;
        t.next += n * t.interval;
        n
    }
    /// Thread by tid.
    pub fn thread(&self, tid: Pid) -> Option<&Thread> {
        self.threads.get(&tid)
    }
    /// All threads, by tid.
    pub fn threads(&self) -> impl Iterator<Item = &Thread> {
        self.threads.values()
    }
    /// Mutable thread.
    pub fn thread_mut(&mut self, tid: Pid) -> Option<&mut Thread> {
        self.threads.get_mut(&tid)
    }
    /// Feed console input (unblocks readers of /dev/tty).
    pub fn console_feed(&mut self, data: &[u8]) {
        self.console_in.extend(data);
        let w: Vec<Pid> = self.threads.values().filter(|t| matches!(t.state, TState::Blocked { wait: Wait::Stdin, .. })).map(|t| t.tid).collect();
        self.wakeq.extend(w);
        self.drain();
    }
    /// Bytes typed at the console: the line discipline (echo, line editing, Ctrl-C, Ctrl-D) as the
    /// program's `termios` asks for it.
    pub fn tty_input(&mut self, data: &[u8]) {
        let flag = |t: &[u8; 36], at: usize| u32::from_le_bytes([t[at], t[at + 1], t[at + 2], t[at + 3]]);
        let (iflag, lflag) = (flag(&self.termios, 0), flag(&self.termios, 12));
        let (icrnl, isig, icanon, echo) = (iflag & 0x100 != 0, lflag & 1 != 0, lflag & 2 != 0, lflag & 8 != 0);
        let mut ready = Vec::new();
        for &b in data {
            let b = if b == b'\r' && icrnl { b'\n' } else { b };
            if isig && b == 3 {
                self.tty_line.clear();
                if echo {
                    self.console_out.extend_from_slice(b"^C\n");
                }
                let pids: Vec<Pid> = self.procs.keys().copied().collect();
                for pid in pids {
                    self.send_signal(pid, None, 2);
                }
                continue;
            }
            if !icanon {
                ready.push(b);
                if echo {
                    self.console_out.push(b);
                }
                continue;
            }
            match b {
                0x7f | 0x08 => {
                    if self.tty_line.pop().is_some() && echo {
                        self.console_out.extend_from_slice(b"\x08 \x08");
                    }
                }
                4 => {
                    // Ctrl-D: hand over what is typed; on an empty line that reads as end of file.
                    self.tty_eof = self.tty_line.is_empty();
                    ready.append(&mut self.tty_line);
                }
                _ => {
                    self.tty_line.push(b);
                    if echo {
                        self.console_out.push(b);
                    }
                    if b == b'\n' {
                        ready.append(&mut self.tty_line);
                    }
                }
            }
        }
        if !ready.is_empty() || self.tty_eof {
            self.console_feed(&ready);
        }
    }
    /// Take and clear console output.
    pub fn console_take(&mut self) -> Vec<u8> {
        core::mem::take(&mut self.console_out)
    }

    fn rand_u64(&mut self) -> u64 {
        let mut x = self.rng;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.rng = x;
        x
    }

    fn alloc_id(&mut self) -> Pid {
        self.next_id += 1;
        self.next_id
    }

    fn new_fd(&mut self, kind: FKind, flags: u32) -> FileRef {
        match &kind {
            FKind::PipeR(i) => self.pipes[*i].readers += 1,
            FKind::PipeW(i) => self.pipes[*i].writers += 1,
            _ => {}
        }
        Rc::new(RefCell::new(OpenFile { kind, off: 0, flags }))
    }

    /// Unlink a file. Open descriptors keep an unlinked file alive (Linux semantics programs rely on,
    /// e.g. shared memory that is created, opened, unlinked, then resized through the fd): such a file
    /// moves to a hidden path that its descriptors follow, and goes away with the last of them.
    /// The live local socket bound to file-system path `abs` (`bind` puts the name there; `unlink` removes it).
    fn bound_socket(&self, abs: &str) -> Option<usize> {
        // Accepted connections carry the listener's address too (getsockname); only the bound socket owns the name.
        self.socks.iter().position(|s| !s.closed && s.peer.is_none() && s.key.as_deref().and_then(|k| k.strip_prefix("unix:")) == Some(abs))
    }

    /// Socket address key for `bind`/`connect`: path-named local sockets are made absolute against the
    /// caller's directory (Wine's server binds and connects to "socket" relative to its server folder).
    fn sock_key_at(p: &mut Process, addr: u64, len: u64) -> Result<String, i64> {
        let key = Self::sock_key(&mut p.mem, addr, len)?;
        match key.strip_prefix("unix:") {
            Some(path) if !path.is_empty() && !path.starts_with('\0') && !path.starts_with('/') => Ok(format!("unix:{}", normalize(&p.cwd, path))),
            _ => Ok(key),
        }
    }

    fn unlink(&mut self, p: &mut Process, abs: &str) -> Result<(), i64> {
        if let Some(i) = self.bound_socket(abs) {
            self.socks[i].key = None;
            return Ok(());
        }
        let open: Vec<FileRef> = p
            .fds
            .values()
            .chain(self.procs.values().flat_map(|q| q.fds.values()))
            .map(|e| e.file.clone())
            .filter(|f| matches!(&f.borrow().kind, FKind::Reg(x) if x == abs))
            .collect();
        if open.is_empty() && !self.page_cache.contains_key(abs) {
            return self.fs.remove(abs, false);
        }
        self.fs.lstat(abs)?;
        // On the same mount: a rename cannot leave it.
        let dir = format!("{}/{UNLINKED_DIR}", self.fs.mount_of(abs).trim_end_matches('/'));
        let hidden = format!("{dir}/{}", self.next_id);
        self.next_id = self.next_id.wrapping_add(1);
        if self.fs.lstat(&dir).is_err() {
            self.fs.mkdir(&dir, 0o700)?;
        }
        self.fs.rename(abs, &hidden)?;
        // Distinct open-file objects (dup'd and inherited descriptors share one).
        let mut objs: Vec<FileRef> = Vec::new();
        for f in open {
            if !objs.iter().any(|o| Rc::ptr_eq(o, &f)) {
                f.borrow_mut().kind = FKind::Reg(hidden.clone());
                objs.push(f);
            }
        }
        self.unlinked_open.insert(hidden.clone(), objs.len());
        if let Some(b) = self.page_cache.remove(abs) {
            self.page_cache.insert(hidden.clone(), b);
        }
        if let Some(sl) = self.seals.remove(abs) {
            self.seals.insert(hidden.clone(), sl);
        }
        for q in self.procs.values_mut().map(|q| &mut q.fmaps).chain(core::iter::once(&mut p.fmaps)) {
            for m in q.iter_mut().filter(|m| m.2 == abs) {
                m.2 = hidden.clone();
            }
        }
        Ok(())
    }

    /// Map the shared vDSO time page into a fresh program image (only when there is a vDSO).
    fn map_clock_page(&self, mem: &mut UserMem) -> Result<(), i64> {
        if crate::vdso::memory_image().is_some() {
            mem.map_shared_buf(Some(crate::vdso::VVAR_ADDR), PAGE, PROT_READ, self.vvar.clone(), 0, "[vvar]")?;
            mem.forbid_write(crate::vdso::VVAR_ADDR, PAGE); // shared by every process
        }
        Ok(())
    }

    /// Refresh the vDSO time page before user code runs: the monotonic clock is `now_ns` at TSC
    /// value `tsc`, and `mult` converts TSC ticks to nanoseconds (32.32 fixed point). The kernel must
    /// advance `now_ns` by the same TSC-derived amount afterwards, so the clock never runs backwards.
    pub fn set_clock_page(&mut self, tsc: u64, mult: u64) {
        let mut page = [0u8; 40];
        for (k, v) in [self.now_ns, tsc, mult, self.epoch_base_s].iter().enumerate() {
            page[k * 8..k * 8 + 8].copy_from_slice(&v.to_le_bytes());
        }
        self.vvar.borrow_mut().write_at(0, &page);
    }

    /// Delete unlinked files that no descriptor and no mapping uses any more.
    fn reap_unlinked(&mut self) {
        let dead: Vec<String> = self
            .unlinked_open
            .iter()
            .filter(|(p, &n)| n == 0 && !self.page_cache.get(*p).is_some_and(|b| Rc::strong_count(b) > 1))
            .map(|(p, _)| p.clone())
            .collect();
        for path in dead {
            self.unlinked_open.remove(&path);
            let _ = self.fs.remove(&path, false);
            self.page_cache.remove(&path);
            self.seals.remove(&path);
        }
    }

    fn release(&mut self, f: FileRef) {
        self.release_inner(f);
        self.reap_unlinked();
    }

    fn release_inner(&mut self, f: FileRef) {
        if Rc::strong_count(&f) == 1 {
            // Last descriptor of an unlinked file: now it really goes.
            if let FKind::Reg(path) = &f.borrow().kind {
                if let Some(n) = self.unlinked_open.get_mut(path) {
                    *n = n.saturating_sub(1);
                }
            }
            if let FKind::NtSyncObj(id) = &f.borrow().kind {
                let id = *id;
                // A blocked waiter still refers to the object even if its own fd was closed.
                if !self.ntsync_waits.values().any(|w| w.ids.contains(&id) || w.alert == Some(id)) {
                    self.ntsync.remove(id);
                }
            }
            if let FKind::Sock(i) = f.borrow().kind {
                if let Some(h) = self.socks[i].udp.take() {
                    if let Some(net) = self.stack_mut() {
                        net.udp_close(h);
                    }
                }
                if let Some(h) = self.socks[i].tcp.take() {
                    if let Some(net) = self.stack_mut() {
                        let _ = net.tcp_close(h);
                    }
                }
                self.socks[i].closed = true;
                if let Some(pe) = self.socks[i].peer {
                    self.socks[pe].peer_closed = true;
                    self.wake_where(|t| matches!(t.state, TState::Blocked { wait: Wait::Sock(q), .. } if q == pe));
                }
                self.socks[i].key = None;
            }
            let (r, w) = match f.borrow().kind {
                FKind::PipeR(i) => (Some(i), None),
                FKind::PipeW(i) => (None, Some(i)),
                _ => (None, None),
            };
            if let Some(i) = r {
                self.pipes[i].readers -= 1;
            }
            if let Some(i) = w {
                self.pipes[i].writers -= 1;
            }
            if r.is_some() || w.is_some() {
                let i = r.or(w).unwrap();
                self.wake_where(|t| matches!(t.state, TState::Blocked { wait: Wait::Pipe(p), .. } if p == i));
            }
        }
    }

    /// A `CLONE_VFORK` child exec'd or exited: its parent may run again.
    fn vfork_done(&mut self, child: Pid) {
        let parents: Vec<Pid> = self.threads.values().filter(|t| matches!(t.state, TState::Blocked { wait: Wait::VFork(c), .. } if c == child)).map(|t| t.pid).collect();
        for pid in parents {
            if let Some(p) = self.procs.get_mut(&pid) {
                p.mem.end_vfork();
            }
        }
        self.wake_where(|t| matches!(t.state, TState::Blocked { wait: Wait::VFork(c), .. } if c == child));
    }

    fn wake_where(&mut self, pred: impl Fn(&Thread) -> bool) {
        let v: Vec<Pid> = self.threads.values().filter(|t| pred(t)).map(|t| t.tid).collect();
        self.wakeq.extend(v);
    }

    /// Create a process running `path` with fds 0-2 on the console.
    pub fn spawn(&mut self, path: &str, argv: &[String], envp: &[String]) -> Result<Pid, i64> {
        let mut mem = UserMem::new();
        let seed = self.rand_u64();
        let l = loader::load(&mut self.fs, &mut mem, path, argv, envp, seed)?;
        let regs = Regs { rip: l.entry, rsp: l.sp, rflags: 0x202, ..Regs::default() };
        self.spawn_image(mem, regs, l.exe, argv)
    }

    /// Create a process from an address space another loader built (e.g. LoOS Prism's Mach-O
    /// loader), with fds 0-2 on the console and one thread starting at `regs`.
    pub fn spawn_image(&mut self, mut mem: UserMem, regs: Regs, exe: String, argv: &[String]) -> Result<Pid, i64> {
        self.map_clock_page(&mut mem)?;
        let pid = self.alloc_id();
        let tty = self.new_fd(FKind::Tty, 2);
        let mut fds = BTreeMap::new();
        for i in 0..3 {
            fds.insert(i, FdEnt { file: tty.clone(), cloexec: false });
        }
        let mut acts = vec![SigAct::default(); 65];
        acts[0] = SigAct::default();
        self.procs.insert(
            pid,
            Process { pid, ppid: 0, mem, fds, cwd: "/".into(), exe, argv: argv.to_vec(), acts, threads: vec![pid], exit: None, umask: 0o022, fmaps: Vec::new(), nofile: rlimit(7), mnt_ns: self.root_ns.clone(), userns: false, hostname: "loos".into(), child_pid_ns: self.root_pid_ns.clone(), local_pid: pid, local_ppid: 0, uid: crate::fs::USER_ID, gid: crate::fs::USER_ID, uid_map: Vec::new(), gid_map: Vec::new(), cpu_ns: 0, gpu_ns: 0, io_read: 0, io_write: 0 },
        );
        self.threads.insert(pid, Thread { tid: pid, pid, regs, state: TState::Runnable, sigmask: 0, pending: 0, altstack: (0, 0), clear_tid: 0, robust: 0, resume_deadline: None, fx: fx_default(), fault: None, name: String::new(), recent: Default::default() });
        Ok(pid)
    }

    /// Advance the clock: fires sleep/futex timeouts.
    /// Safety-net poller sweeps so far (each re-runs every blocked poll/epoll wait).
    pub fn sweeps(&self) -> u64 {
        self.sweeps
    }

    pub fn advance(&mut self, ns: u64) {
        let before = self.now_ns;
        self.now_ns += ns;
        if self.now_ns / 1_000_000_000 != before / 1_000_000_000 {
            self.fs.set_now(self.epoch_base_s as i64 + (self.now_ns / 1_000_000_000) as i64);
        }
        let now = self.now_ns;
        // timerfds that expired in this step: their readers and pollers re-check.
        // Safety net: sweep pollers every 10 ms even without a visible I/O change.
        if now.saturating_sub(self.poll_sweep_ns) >= 10_000_000 {
            self.poll_sweep_ns = now;
            self.wake_pollers();
            self.drain();
            self.sweeps += 1;
        }
        let fired: Vec<usize> = (0..self.timers.len()).filter(|&i| self.timers[i].next != 0 && self.timers[i].next > before && self.timers[i].next <= now).collect();
        if !fired.is_empty() {
            self.wake_where(|t| matches!(t.state, TState::Blocked { wait: Wait::Poll, .. } | TState::Blocked { wait: Wait::Timer(_), .. }));
            self.drain();
        }
        let due: Vec<(Pid, Wait)> = self
            .threads
            .values()
            .filter_map(|t| match &t.state {
                TState::Blocked { wait, deadline: Some(d), .. } if *d <= now => Some((t.tid, *wait)),
                _ => None,
            })
            .collect();
        let mut restart = false;
        for (tid, w) in due {
            if matches!(w, Wait::Timer(_)) {
                self.wakeq.push(tid); // re-run the read: it now returns the expiration count
                restart = true;
                continue;
            }
            if let Wait::FutexSet(id) = w {
                self.futex_sets.remove(&id);
            }
            if let Wait::NtSync(id) = w {
                self.ntsync_waits.remove(&id);
            }
            let t = self.threads.get_mut(&tid).unwrap();
            t.state = TState::Runnable;
            t.regs.rax = if matches!(w, Wait::Sleep | Wait::Poll) { 0 } else { (-ETIMEDOUT) as u64 };
        }
        if restart {
            self.drain();
        }
    }

    fn drain(&mut self) {
        while let Some(tid) = self.wakeq.pop() {
            let Some(t) = self.threads.get_mut(&tid) else { continue };
            if let TState::Blocked { restart, wait, deadline } = t.state.clone() {
                t.state = TState::Runnable;
                if wait == Wait::Poll {
                    t.resume_deadline = deadline;
                }
                match restart {
                    Some((nr, a)) => {
                        self.syscall_inner(tid, nr, a);
                    }
                    None => {
                        if !matches!(wait, Wait::NtSync(_)) {
                            t.regs.rax = if let Wait::VFork(c) = wait { c as u64 } else { 0 };
                        }
                    }
                }
            }
        }
        let d = core::mem::take(&mut self.deferred);
        for (pid, tid, sig) in d {
            self.send_signal(pid, tid, sig);
        }
    }

    /// A CPU exception in user mode: queue the matching signal with the fault details
    /// (si_addr, cr2, trapno and error code in the signal frame).
    pub fn fault(&mut self, tid: Pid, vector: u64, error: u64, cr2: u64) {
        let sig = match vector {
            0 | 16 | 19 => 8,
            1 | 3 => 5,
            6 => 4,
            17 => 7,
            _ => 11,
        };
        let Some(t) = self.threads.get_mut(&tid) else { return };
        t.fault = Some((vector, error, cr2));
        let pid = t.pid;
        // A fault the thread cannot take (signal blocked, e.g. inside its own SIGSEGV handler, or ignored) kills
        // the process, as Linux's force_sig_fault does: re-running the faulting instruction would loop forever.
        let bit = 1u64 << (sig - 1);
        let blocked = t.sigmask & bit != 0;
        if let Some(p) = self.procs.get_mut(&pid) {
            if blocked || p.acts[sig as usize].handler == 1 {
                p.acts[sig as usize] = SigAct::default();
                self.threads.get_mut(&tid).unwrap().sigmask &= !bit;
            }
        }
        self.send_signal(pid, Some(tid), sig);
    }

    /// Queue signal `sig` for `pid` (or a specific `tid`). Wakes interruptible sleepers.
    pub fn send_signal(&mut self, pid: Pid, tid: Option<Pid>, sig: u32) -> bool {
        if sig == 0 || sig > 64 {
            return false;
        }
        let Some(p) = self.procs.get(&pid) else { return false };
        if p.exit.is_some() {
            return false;
        }
        let target = match tid {
            Some(t) if p.threads.contains(&t) => t,
            Some(_) => return false,
            None => *p.threads.iter().find(|t| self.threads[t].sigmask & (1 << (sig - 1)) == 0).unwrap_or(&p.threads[0]),
        };
        let ignored = {
            let a = p.acts[sig as usize];
            a.handler == 1 || (a.handler == 0 && matches!(sig, 17 | 18 | 23 | 28 | 19..=22))
        };
        let t = self.threads.get_mut(&target).unwrap();
        if ignored && sig != 9 {
            return true;
        }
        t.pending |= 1 << (sig - 1);
        if t.sigmask & (1 << (sig - 1)) == 0 || sig == 9 {
            if let TState::Blocked { .. } = t.state {
                t.state = TState::Runnable;
                t.regs.rax = (-EINTR) as u64;
            }
        }
        true
    }

    /// Deliver one pending, unblocked signal to `tid` (call when the thread returns to user mode).
    pub fn deliver_signal(&mut self, tid: Pid) -> Delivery {
        let Some(t) = self.threads.get(&tid) else { return Delivery::None };
        if t.state != TState::Runnable {
            return Delivery::None;
        }
        let ready = t.pending & !t.sigmask | (t.pending & (1 << 8));
        if ready == 0 {
            return Delivery::None;
        }
        let sig = ready.trailing_zeros() + 1;
        let pid = t.pid;
        let act = self.procs[&pid].acts[sig as usize];
        self.threads.get_mut(&tid).unwrap().pending &= !(1 << (sig - 1));
        if sig != 9 && act.handler == 1 {
            return Delivery::None;
        }
        if sig == 9 || act.handler == 0 {
            if matches!(sig, 17 | 18 | 23 | 28 | 19..=22) {
                return Delivery::None;
            }
            self.terminate_process(pid, sig as i32);
            return Delivery::Killed(sig);
        }
        let mut p = self.procs.remove(&pid).unwrap();
        let t = self.threads.get_mut(&tid).unwrap();
        let r = t.regs;
        let on_alt = act.flags & 0x0800_0000 != 0 && t.altstack.1 != 0;
        let mut sp = if on_alt { t.altstack.0 + t.altstack.1 } else { r.rsp.wrapping_sub(128) };
        // [pretcode][ucontext 8..432][siginfo 432..560][pad][fpstate 584.., 64-aligned for XSAVE images]
        let (xfeatures, xsize) = xstate();
        let fp_len = if xfeatures != 0 { xsize + 4 } else { 512 };
        sp = (sp.wrapping_sub(584 + fp_len as u64 + 8)) & !63;
        let frame = sp.wrapping_sub(8);
        let mut buf = vec![0u8; 584 + fp_len];
        let put = |b: &mut Vec<u8>, off: usize, v: u64| b[off..off + 8].copy_from_slice(&v.to_le_bytes());
        put(&mut buf, 0, act.restorer);
        // ucontext @8: flags, link, stack_t(sp, flags, size)
        put(&mut buf, 8 + 16, t.altstack.0);
        put(&mut buf, 8 + 32, t.altstack.1);
        let mc = 8 + 40;
        let order = [r.r8, r.r9, r.r10, r.r11, r.r12, r.r13, r.r14, r.r15, r.rdi, r.rsi, r.rbp, r.rbx, r.rdx, r.rax, r.rcx, r.rsp, r.rip, r.rflags];
        for (i, v) in order.iter().enumerate() {
            put(&mut buf, mc + i * 8, *v);
        }
        // sigcontext tail: cs/gs/fs/ss, err, trapno, oldmask, cr2, fpstate pointer
        let fault = t.fault.take();
        let (vector, error, cr2) = fault.unwrap_or((0, 0, 0));
        // The selectors the thread really runs with (LoOS's GDT: user code 0x23, user data 0x1b), not Linux's
        // 0x33/0x2b: Wine compares them with its own %cs/%ss and treats a mismatch as 16-bit code.
        put(&mut buf, mc + 18 * 8, (USER_SS as u64) << 48 | USER_CS as u64);
        put(&mut buf, mc + 19 * 8, error);
        put(&mut buf, mc + 20 * 8, vector);
        put(&mut buf, mc + 21 * 8, t.sigmask);
        put(&mut buf, mc + 22 * 8, cr2);
        put(&mut buf, mc + 23 * 8, frame + 584);
        put(&mut buf, 8 + 296 - 8 + 8, t.sigmask); // uc_sigmask @ mcontext+256
        // siginfo @432: si_signo, si_errno, si_code, then si_addr for faults
        buf[432..436].copy_from_slice(&sig.to_le_bytes());
        if fault.is_some() {
            let code: u32 = match (sig, vector) {
                (11, _) => if error & 1 != 0 { 2 } else { 1 }, // SEGV_ACCERR / SEGV_MAPERR
                (8, 0) => 1,                                    // FPE_INTDIV
                (8, _) => 7,                                    // FPE_FLTINV
                (4, _) => 2,                                    // ILL_ILLOPN
                _ => 128,                                       // SI_KERNEL
            };
            buf[440..444].copy_from_slice(&code.to_le_bytes());
            put(&mut buf, 448, if sig == 11 { cr2 } else { r.rip });
        }
        if xfeatures != 0 {
            // As Linux: the full XSAVE image, announced by fpx_sw_bytes in the legacy area's software-reserved tail
            // and FP_XSTATE_MAGIC2 right after it; uc_flags gets UC_FP_XSTATE.
            buf[584..584 + xsize].copy_from_slice(&t.fx[..xsize]);
            let sw = 584 + 464;
            buf[sw..sw + 4].copy_from_slice(&0x4650_5853u32.to_le_bytes());
            buf[sw + 4..sw + 8].copy_from_slice(&(xsize as u32 + 4).to_le_bytes());
            buf[sw + 8..sw + 16].copy_from_slice(&xfeatures.to_le_bytes());
            buf[sw + 16..sw + 20].copy_from_slice(&(xsize as u32).to_le_bytes());
            buf[584 + xsize..588 + xsize].copy_from_slice(&0x4650_5845u32.to_le_bytes());
            buf[8] |= 1;
        } else {
            buf[584..1096].copy_from_slice(&t.fx[..512]);
        }
        let ok = p.mem.write(frame, &buf).is_ok();
        if !ok {
            self.procs.insert(pid, p);
            self.terminate_process(pid, 11);
            return Delivery::Killed(11);
        }
        t.sigmask |= act.mask | if act.flags & 0x4000_0000 != 0 { 0 } else { 1 << (sig - 1) };
        if act.flags & 0x8000_0000 != 0 {
            p.acts[sig as usize] = SigAct::default(); // SA_RESETHAND: one-shot handler
        }
        t.fx = fx_default(); // handlers start with a clean FPU state, as on Linux
        t.regs.rsp = frame;
        t.regs.rip = act.handler;
        t.regs.rdi = sig as u64;
        t.regs.rsi = frame + 432;
        t.regs.rdx = frame + 8;
        t.regs.rax = 0;
        self.procs.insert(pid, p);
        Delivery::Handler(sig)
    }

    fn terminate_process(&mut self, pid: Pid, sig: i32) {
        let status = sig;
        self.exit_process(pid, status);
    }

    fn exit_process(&mut self, pid: Pid, status: i32) {
        let Some(mut p) = self.procs.remove(&pid) else { return };
        for t in p.threads.drain(..) {
            if let Some(th) = self.threads.remove(&t) {
                if th.clear_tid != 0 && p.mem.write_u32(th.clear_tid, 0).is_ok() {
                    self.futex_wake(pid, th.clear_tid, 1);
                }
            }
            self.futex_sets.retain(|_, (tid, _)| *tid != t);
            self.ntsync_waits.retain(|_, w| w.tid != t);
        }
        let fds: Vec<FdEnt> = core::mem::take(&mut p.fds).into_values().collect();
        for f in fds {
            self.release(f.file);
        }
        p.exit = Some(status);
        p.mem = UserMem::new(); // a zombie keeps no memory (and releases what it shared with a vfork parent)
        self.vfork_done(pid);
        let ppid = p.ppid;
        // Orphans are reparented to nobody and auto-reaped.
        for c in self.procs.values_mut().filter(|c| c.ppid == pid) {
            c.ppid = 0;
        }
        // A waiting parent's process is briefly absent from `procs` while its own syscall is being
        // serviced; the thread table still proves it is alive. Reaping the child then loses the wait.
        let parent_alive = ppid != 0 && (self.procs.contains_key(&ppid) || self.threads.values().any(|t| t.pid == ppid));
        let reap = !parent_alive;
        if !reap {
            self.procs.insert(pid, p);
            self.deferred.push((ppid, None, 17));
            self.wake_where(|t| t.pid == ppid && matches!(t.state, TState::Blocked { wait: Wait::Child, .. }));
        }
        // Dead zombies whose parent is gone.
        let dead: Vec<Pid> = self.procs.values().filter(|c| c.exit.is_some() && c.ppid == 0).map(|c| c.pid).collect();
        for d in dead {
            self.procs.remove(&d);
        }
    }

    fn futex_wake(&mut self, pid: Pid, addr: u64, n: usize) -> usize {
        let mut ws: Vec<(u64, Pid)> = self
            .threads
            .values()
            .filter(|t| matches!(t.state, TState::Blocked { wait: Wait::Futex(p, a), .. } if p == pid && a == addr))
            .map(|t| (t.tid as u64, t.tid))
            .collect();
        ws.sort();
        let mut woken = 0;
        for (_, tid) in ws.into_iter().take(n) {
            let t = self.threads.get_mut(&tid).unwrap();
            t.state = TState::Runnable;
            t.regs.rax = 0;
            woken += 1;
        }
        // A `futex_waitv` waiter counts as one waiter for any of its keys.
        if woken < n {
            let mut sets: Vec<u32> = self.futex_sets.iter().filter(|(_, (_, keys))| keys.contains(&(pid, addr))).map(|(id, _)| *id).collect();
            sets.sort_unstable();
            for id in sets {
                if woken >= n {
                    break;
                }
                let Some((tid, _)) = self.futex_sets.remove(&id) else { continue };
                let Some(t) = self.threads.get_mut(&tid) else { continue };
                if matches!(t.state, TState::Blocked { wait: Wait::FutexSet(x), .. } if x == id) {
                    t.state = TState::Runnable;
                    t.regs.rax = 0;
                    woken += 1;
                }
            }
        }
        woken
    }

    /// Execute a syscall for `tid`. The result is also written to the thread's RAX.
    pub fn syscall(&mut self, tid: Pid, nr: u64, a: [u64; 6]) -> Sys {
        if nr == 231 && a[0] & 0xff != 0 {
            // A program giving up: say who it was and what it last did (the console is the only witness).
            let who = self.threads.get(&tid).and_then(|t| self.procs.get(&t.pid)).map(|p| p.argv.join(" ")).unwrap_or_default();
            self.diag += &format!("lin: [{tid}] exits with status {}: {}\n{}", a[0] & 0xff, who.chars().take(200).collect::<String>(), self.recent_syscalls(tid));
        }
        let r = self.syscall_inner(tid, nr, a);
        if let Some(t) = self.threads.get_mut(&tid) {
            if t.recent.len() == 24 {
                t.recent.pop_front();
            }
            t.recent.push_back((nr, [a[0], a[1], a[2]], r));
        }
        if self.trace && self.trace_only.as_ref().is_none_or(|only| only.contains(&nr)) && self.trace_this(tid) {
            let name = crate::syscalls_generated::syscall_name(nr);
            // Path arguments are shown as text.
            let path_arg = match nr {
                2 | 4 | 6 | 21 | 59 | 80 | 83 | 84 | 87 | 89 => Some(a[0]),
                257 | 262 | 267 | 269 | 322 | 332 | 439 => Some(a[1]),
                _ => None,
            };
            let pid = self.threads.get(&tid).map(|t| t.pid);
            let shown = if nr == 42 {
                // connect: show the Unix path or inet endpoint being reached.
                pid.and_then(|pid| self.process_mut(pid).and_then(|p| Self::sock_key_at(p, a[1], a[2]).ok()))
                    .map(|k| format!(" \"{k}\""))
                    .unwrap_or_default()
            } else {
                path_arg
                    .zip(pid)
                    .and_then(|(addr, pid)| self.process_mut(pid)?.mem.read_cstr(addr, 512).ok())
                    .map(|p| format!(" \"{p}\""))
                    .unwrap_or_default()
            };
            // A successful execve replaced the memory the arguments lived in: show the new argv.
            let shown = match (nr, r, pid.and_then(|p| self.procs.get(&p))) {
                (59, Sys::Exec, Some(p)) => format!(" argv {:?}", p.argv),
                _ => shown,
            };
            let line = format!("[{tid}] {name}#{nr}({:#x}, {:#x}, {:#x}, {:#x}, {:#x}, {:#x}){shown} = {r:?}\n", a[0], a[1], a[2], a[3], a[4], a[5]);
            self.console_out.extend(line.as_bytes());
        }
        self.drain();
        if Self::io_neutral(nr) {
            return r;
        }
        // Re-check poll/epoll sleepers only when I/O state changed: re-running every sleeper's
        // scan after every syscall made each syscall cost dozens.
        let fp = self.io_fingerprint();
        if fp != self.io_seen {
            self.io_seen = fp;
            self.wake_pollers();
            self.drain();
        }
        r
    }

    /// The thread's last syscalls, one per line, for a crash report.
    pub fn recent_syscalls(&self, tid: Pid) -> String {
        let Some(t) = self.threads.get(&tid) else { return String::new() };
        let mut out = String::new();
        for (nr, a, r) in &t.recent {
            let name = crate::syscalls_generated::syscall_name(*nr);
            out += &format!("lin:   [{tid}] {name}#{nr}({:#x}, {:#x}, {:#x}) = {r:?}\n", a[0], a[1], a[2]);
        }
        out
    }

    /// Cheap digest of everything poll/epoll readiness depends on (sockets, pipes, counters, timers).
    /// Syscalls that never change pipe, socket, eventfd or timer state, so nobody waiting in poll/epoll can
    /// become ready through them: memory mapping, signal masks and handlers, path lookups and stat, futexes,
    /// clocks and ids. Skipping the I/O re-check after them matters because the check walks every pipe and
    /// socket ever made (Wine makes thousands) and they are most of what Wine calls.
    pub fn io_neutral(nr: u64) -> bool {
        matches!(
            nr,
            4 | 5 | 6 | 8 | 9 | 10 | 11 | 12 | 13 | 14 | 21 | 24 | 25 | 28 | 39 | 79 | 89 | 96 | 102 | 104 | 107 | 108 | 110 | 158 | 186 | 202 | 218 | 228 | 229 | 262 | 267 | 269 | 273 | 302 | 318 | 332 | 334 | 439
        )
    }

    fn io_fingerprint(&self) -> u64 {
        let mut h: u64 = 0xcbf2_9ce4_8422_2325;
        let mut mix = |v: u64| h = (h ^ v).wrapping_mul(0x100_0000_01b3);
        for s in &self.socks {
            mix(s.rx_tail);
            mix(s.rx_head);
            mix(s.backlog.len() as u64 | (s.peer_closed as u64) << 32 | (s.closed as u64) << 33 | (s.peer.is_some() as u64) << 34);
        }
        for p in &self.pipes {
            mix(p.gen ^ (p.readers as u64) << 40 ^ (p.writers as u64) << 48);
        }
        for e in &self.eventfds {
            mix(e.0);
        }
        for t in &self.timers {
            mix(t.next);
        }
        mix(self.socks.len() as u64 ^ (self.pipes.len() as u64) << 20);
        h
    }

    fn syscall_inner(&mut self, tid: Pid, nr: u64, a: [u64; 6]) -> Sys {
        let Some(pid) = self.threads.get(&tid).map(|t| t.pid) else { return Sys::Ret(-ESRCH) };
        let Some(mut p) = self.procs.remove(&pid) else { return Sys::Ret(-ESRCH) };
        let r = if nr >= BRIDGE_BASE && nr < BRIDGE_BASE + 0x1_0000 {
            match self.bridge.as_mut() {
                Some(b) => Ok(Sys::Ret(b.call(tid, &mut p.mem, (nr - BRIDGE_BASE) as u32, a))),
                None => Ok(Sys::Ret(-ENOSYS)),
            }
        } else {
            self.dispatch(&mut p, tid, nr, a)
        };
        let r = r.unwrap_or_else(|e| Sys::Ret(-e));
        if matches!(r, Sys::Ret(v) if v == -ENOSYS) {
            *self.missing.entry(nr).or_insert(0) += 1;
        }
        // exit_group may have removed the process from the map already.
        if !self.procs.contains_key(&pid) && !matches!(r, Sys::ProcessExit(_)) {
            self.procs.insert(pid, p);
        }
        if let Sys::Ret(v) = r {
            if let Some(t) = self.threads.get_mut(&tid) {
                t.regs.rax = v as u64;
            }
        }
        r
    }

    // ----- helpers -----

    fn block(&mut self, tid: Pid, wait: Wait, nr: u64, a: [u64; 6], deadline: Option<u64>, restart: bool) -> Sys {
        if let Some(t) = self.threads.get_mut(&tid) {
            t.state = TState::Blocked { wait, restart: restart.then_some((nr, a)), deadline };
        }
        Sys::Blocked
    }

    fn ns_node(p: &Process, abs: &str) -> Option<(NsKind, usize)> {
        let rest = abs.strip_prefix("/proc/")?;
        let (who, kind) = rest.split_once("/ns/")?;
        if who != "self" && who != "thread-self" && who.parse::<Pid>().ok() != Some(p.pid) && who.parse::<Pid>().ok() != Some(p.local_pid) {
            return None;
        }
        let kind = match kind {
            "mnt" => NsKind::Mnt,
            "user" => NsKind::User,
            "pid" => NsKind::Pid,
            "ipc" => NsKind::Ipc,
            "uts" => NsKind::Uts,
            _ => return None,
        };
        let id = match kind {
            NsKind::Mnt => Rc::as_ptr(&p.mnt_ns) as usize,
            NsKind::Pid => Rc::as_ptr(&p.child_pid_ns) as usize,
            _ => p.pid as usize,
        };
        Some((kind, id))
    }

    fn path_for(&mut self, p: &Process, dirfd: i32, path: &str, follow: bool) -> Result<String, i64> {
        if path.is_empty() {
            return err(ENOENT);
        }
        let base = if path.starts_with('/') || dirfd == AT_FDCWD {
            p.cwd.clone()
        } else {
            match &p.fds.get(&dirfd).ok_or(EBADF)?.file.borrow().kind {
                FKind::Dir(d) => d.clone(),
                _ => return err(ENOTDIR),
            }
        };
        let normalized = normalize(&base, path);
        let ns = p.mnt_ns.borrow().clone();
        if !ns.is_empty() {
            let mapped = ns.translate(&normalized);
            if mapped.starts_with("/proc/") || mapped == "/proc" || mapped.starts_with("/dev/") || mapped.starts_with("/sys/") {
                return Ok(mapped);
            }
            // Links inside a bound tree point inside the namespace, so resolve there and translate last.
            let seen = resolve(&mut crate::mountns::NsFs { fs: &mut self.fs, ns: &ns }, "/", &normalized, follow)?;
            return Ok(ns.translate(&seen));
        }
        if path.starts_with("/proc/self/") || path.starts_with("/dev/") || path.starts_with("/proc/") || path.starts_with("/sys/") {
            return Ok(normalized);
        }
        resolve(&mut self.fs, &base, path, follow)
    }

    /// Contents of a generated file at `path`. A real `/etc/resolv.conf` takes precedence over the
    /// generated one (the user's or image's resolver configuration wins).
    fn generated(&mut self, p: &Process, path: &str) -> Option<Vec<u8>> {
        if path == "/etc/resolv.conf" && self.fs.lstat(path).is_ok() {
            return None;
        }
        self.gen_proc(p, path)
    }

    fn gen_proc(&self, p: &Process, path: &str) -> Option<Vec<u8>> {
        let t = match path {
            "/proc/self/maps" => p.mem.maps(),
            "/proc/self/cmdline" => p.argv.iter().map(|a| format!("{a}\0")).collect(),
            "/proc/self/comm" => format!("{}\n", p.exe.rsplit('/').next().unwrap_or("")),
            "/proc/self/status" => format!("Name:\t{}\nState:\tR (running)\nTgid:\t{}\nPid:\t{}\nPPid:\t{}\nUid:\t1000\t1000\t1000\t1000\nGid:\t1000\t1000\t1000\t1000\nThreads:\t{}\nVmSize:\t{} kB\n", p.exe.rsplit('/').next().unwrap_or(""), p.pid, p.pid, p.ppid, p.threads.len(), p.mem.mapped() / 1024),
            "/proc/cpuinfo" => {
                let mut s = String::new();
                for c in 0..self.cpus.max(1) {
                    s += &format!("processor\t: {c}\nvendor_id\t: LoOS\nmodel name\t: x86-64 (LoOS native)\ncpu MHz\t\t: 2000.000\nflags\t\t: fpu sse sse2 syscall nx lm\n\n");
                }
                s
            }
            "/sys/devices/system/cpu/online" | "/sys/devices/system/cpu/present" | "/sys/devices/system/cpu/possible" => {
                format!("0-{}\n", self.cpus.max(1) - 1)
            }
            // The resolver configuration follows the network: its DNS server, when one is attached.
            "/etc/resolv.conf" => {
                let d = self.net.as_ref()?.dns_server()?;
                format!("nameserver {}.{}.{}.{}\n", d[0], d[1], d[2], d[3])
            }
            "/proc/meminfo" => "MemTotal:        4194304 kB\nMemFree:         2097152 kB\nMemAvailable:    2097152 kB\n".into(),
            "/proc/version" => "Linux version 6.1.0-loos (loos@loos) #1 SMP LoOS\n".into(),
            "/proc/self/stat" => {
                // All 52 fields, as proc(5) lists them; libuv reads rss (24) and vsize (23).
                let (comm, vsize, rss) = (p.exe.rsplit('/').next().unwrap_or(""), p.mem.mapped(), p.mem.resident_pages());
                let mut f = format!("{} ({comm}) R {} {} {} 0 -1 4194304 0 0 0 0 0 0 0 0 20 0 {} 0 0 {vsize} {rss} 18446744073709551615", p.local_pid, p.local_ppid, p.pid, p.pid, p.threads.len());
                f += &" 0".repeat(52 - 25);
                f + "\n"
            }
            "/proc/self/uid_map" => "0 1000 1\n".into(),
            "/proc/self/gid_map" => "0 1000 1\n".into(),
            "/proc/self/setgroups" => "deny\n".into(),
            "/proc/sys/kernel/random/uuid" => "00000000-0000-4000-8000-000000000000\n".into(),
            // Flatpak's OSTree reads the boot id; keep it stable for the life of the system.
            "/proc/sys/kernel/random/boot_id" => "00000000-0000-4000-8000-000000000000\n".into(),
            "/proc/sys/kernel/osrelease" => "6.1.0-loos\n".into(),
            "/proc/sys/kernel/ostype" => "Linux\n".into(),
            "/proc/sys/kernel/hostname" => format!("{}\n", p.hostname),
            "/proc/sys/kernel/overflowuid" => "65534\n".into(),
            "/proc/sys/kernel/overflowgid" => "65534\n".into(),
            "/proc/sys/user/max_user_namespaces" => "15000\n".into(),
            "/proc/sys/kernel/unprivileged_userns_clone" => "1\n".into(),
            _ => return None,
        };
        Some(t.into_bytes())
    }

    fn stat_abs(&mut self, p: &Process, path: &str) -> Result<Stat, i64> {
        if let Some(st) = Self::device_stat(path) {
            return Ok(st);
        }
        match path {
            "/run/user/1000/wayland-0" => return Ok(Stat { ino: 17, kind: Kind::Fifo, mode: 0o777, size: 0, nlink: 1, uid: 1000, gid: 1000, mtime: 0, rdev: 0 }),
            _ => {}
        }
        if let Some((kind, id)) = Self::ns_node(p, path) {
            let _ = id;
            return Ok(Stat { ino: 14, kind: Kind::Symlink, mode: 0o777, size: kind.name().len() as u64 + 12, nlink: 1, uid: 0, gid: 0, mtime: 0, rdev: 0 });
        }
        if self.bound_socket(path).is_some() {
            return Ok(Stat { ino: 19, kind: Kind::Socket, mode: 0o755, size: 0, nlink: 1, uid: 1000, gid: 1000, mtime: 0, rdev: 0 });
        }
        if let Some(d) = self.generated(p, path) {
            return Ok(Stat { ino: 7, kind: Kind::File, mode: 0o444, size: d.len() as u64, nlink: 1, uid: 0, gid: 0, mtime: 0, rdev: 0 });
        }
        if path == "/proc/self/exe" {
            return Ok(Stat { ino: 8, kind: Kind::Symlink, mode: 0o777, size: p.exe.len() as u64, nlink: 1, uid: 0, gid: 0, mtime: 0, rdev: 0 });
        }
        if let Some(f) = Self::proc_fd(p, path) {
            return match &f?.borrow().kind {
                FKind::Reg(target) | FKind::Dir(target) => self.fs.lstat(target),
                _ => Ok(Stat { ino: 13, kind: Kind::Fifo, mode: 0o600, size: 0, nlink: 1, uid: 0, gid: 0, mtime: 0, rdev: 0 }),
            };
        }
        self.fs.lstat(path)
    }

    /// Where an mmap goes: the exact address for MAP_FIXED / MAP_FIXED_NOREPLACE (validated), the hint when
    /// that range is free, otherwise `None` (pick a gap).
    fn mmap_at(p: &Process, addr: u64, len: u64, flags: u32) -> Result<Option<u64>, i64> {
        let fits = addr != 0 && addr % PAGE == 0 && addr.checked_add(ceil(len)).is_some_and(|e| e <= USER_TOP);
        if flags & 0x10 != 0 || flags & 0x10_0000 != 0 {
            if !fits {
                return Err(EINVAL);
            }
            if flags & 0x10_0000 != 0 && !p.mem.is_free(addr, addr + ceil(len)) {
                return Err(EEXIST);
            }
            return Ok(Some(addr));
        }
        Ok((fits && p.mem.is_free(addr, addr + ceil(len))).then_some(addr))
    }

    /// Device nodes, with Linux's device numbers.
    fn device_stat(path: &str) -> Option<Stat> {
        let (ino, major, minor, mode) = match path {
            "/dev/null" => (3, 1, 3, 0o666),
            "/dev/zero" => (5, 1, 5, 0o666),
            "/dev/random" => (8, 1, 8, 0o666),
            "/dev/urandom" => (9, 1, 9, 0o666),
            "/dev/tty" => (11, 5, 0, 0o666),
            "/dev/console" => (12, 5, 1, 0o620),
            "/dev/ntsync" => (14, 10, 261, 0o666),
            "/dev/dri/card0" => (15, 226, 0, 0o666),
            "/dev/dri/renderD128" => (16, 226, 128, 0o666),
            _ => return None,
        };
        Some(Stat { ino, kind: Kind::Char, mode, size: 0, nlink: 1, uid: 0, gid: 0, mtime: 0, rdev: crate::fs::makedev(major, minor) })
    }

    fn write_stat(&self, mem: &mut UserMem, addr: u64, st: &Stat) -> Result<(), i64> {
        let mut b = [0u8; 144];
        let w = |b: &mut [u8], o: usize, v: u64| b[o..o + 8].copy_from_slice(&v.to_le_bytes());
        w(&mut b, 0, 1);
        w(&mut b, 8, st.ino);
        w(&mut b, 16, st.nlink);
        b[24..28].copy_from_slice(&st.st_mode().to_le_bytes());
        b[28..32].copy_from_slice(&st.uid.to_le_bytes());
        b[32..36].copy_from_slice(&st.gid.to_le_bytes());
        w(&mut b, 40, st.rdev);
        w(&mut b, 48, st.size);
        w(&mut b, 56, 4096);
        w(&mut b, 64, match st.kind { Kind::Dir => 8, Kind::File => st.size.div_ceil(4096).max(1) * 8, _ => 0 });
        for o in [72, 88, 104] {
            w(&mut b, o, st.mtime as u64);
        }
        mem.write(addr, &b)
    }

    fn write_statx(&self, mem: &mut UserMem, addr: u64, st: &Stat) -> Result<(), i64> {
        let mut b = [0u8; 256];
        b[0..4].copy_from_slice(&0x7ffu32.to_le_bytes());
        b[4..8].copy_from_slice(&4096u32.to_le_bytes());
        b[16..20].copy_from_slice(&(st.nlink as u32).to_le_bytes());
        b[20..24].copy_from_slice(&st.uid.to_le_bytes());
        b[24..28].copy_from_slice(&st.gid.to_le_bytes());
        b[28..30].copy_from_slice(&(st.st_mode() as u16).to_le_bytes());
        b[32..40].copy_from_slice(&st.ino.to_le_bytes());
        b[40..48].copy_from_slice(&st.size.to_le_bytes());
        b[48..56].copy_from_slice(&(match st.kind { Kind::Dir => 8u64, Kind::File => st.size.div_ceil(4096).max(1) * 8, _ => 0 }).to_le_bytes());
        for o in [64, 80, 96, 112] {
            b[o..o + 8].copy_from_slice(&st.mtime.to_le_bytes());
        }
        // stx_rdev_major / stx_rdev_minor
        let (major, minor) = ((st.rdev >> 8 & 0xfff) | (st.rdev >> 32 & !0xfff), (st.rdev & 0xff) | (st.rdev >> 12 & !0xff));
        b[128..132].copy_from_slice(&(major as u32).to_le_bytes());
        b[132..136].copy_from_slice(&(minor as u32).to_le_bytes());
        mem.write(addr, &b)
    }

    /// The open file behind `/proc/self/fd/N` (also `/proc/<own pid>/fd/N`, `/proc/thread-self/fd/N`).
    fn proc_fd(p: &Process, abs: &str) -> Option<Result<FileRef, i64>> {
        let rest = abs.strip_prefix("/proc/")?;
        let (who, n) = rest.split_once("/fd/")?;
        if who != "self" && who != "thread-self" && who.parse::<Pid>().ok() != Some(p.pid) && who.parse::<Pid>().ok() != Some(p.local_pid) {
            return None;
        }
        Some(n.parse::<i32>().ok().and_then(|n| p.fds.get(&n)).map(|e| e.file.clone()).ok_or(ENOENT))
    }

    /// What `readlink("/proc/self/fd/N")` shows.
    pub(crate) fn fd_link(f: &FileRef) -> String {
        match &f.borrow().kind {
            FKind::Reg(path) | FKind::Dir(path) => path.clone(),
            FKind::Sock(i) => format!("socket:[{}]", 10000 + i),
            FKind::PipeR(i) | FKind::PipeW(i) => format!("pipe:[{}]", 20000 + i),
            FKind::Null => "/dev/null".into(),
            FKind::Tty => "/dev/tty".into(),
            FKind::EventFd(_) => "anon_inode:[eventfd]".into(),
            FKind::TimerFd(_) => "anon_inode:[timerfd]".into(),
            FKind::Epoll(_) => "anon_inode:[eventpoll]".into(),
            FKind::NtSync | FKind::NtSyncObj(_) => "anon_inode:[ntsync]".into(),
            FKind::Dri(0) => "/dev/dri/card0".into(),
            FKind::Dri(_) => "/dev/dri/renderD128".into(),
            FKind::Ns(k, id) => format!("{}:[{}]", k.name(), id),
            FKind::Map(_) => "/proc/self/uid_map".into(),
            _ => "anon_inode:[loos]".into(),
        }
    }

    fn open_path(&mut self, p: &mut Process, abs: &str, flags: u32, mode: u32) -> Result<FileRef, i64> {
        // /proc/self/fd/N: a fresh open of the same file (new access mode, e.g. a read-only reopen);
        // pipes, sockets and devices are shared as they are.
        if let Some(f) = Self::proc_fd(p, abs) {
            let f = f?;
            let target = match &f.borrow().kind {
                FKind::Reg(path) => Some(path.clone()),
                _ => None,
            };
            return match target {
                Some(path) => {
                    let f = self.open_path(p, &path, flags & !0o300, mode)?; // no O_CREAT/O_EXCL on the link
                    if let Some(n) = self.unlinked_open.get_mut(&path) {
                        *n += 1; // another open of an unlinked file keeps it alive too
                    }
                    Ok(f)
                }
                None => Ok(f),
            };
        }
        let acc = flags & 3;
        // /proc/self/fd: the process's open descriptors as a directory (listed by getdents64). Programs scan it to
        // close inherited descriptors; without it they fall back to closing every number up to RLIMIT_NOFILE.
        let pid_fd_dir = abs.strip_prefix("/proc/").and_then(|r| r.strip_suffix("/fd")).is_some_and(|w| w == p.pid.to_string().as_str() || w == p.local_pid.to_string().as_str());
        if abs == "/proc/self/fd" || abs == "/proc/thread-self/fd" || pid_fd_dir {
            return Ok(self.new_fd(FKind::Dir(PROC_FD_DIR.to_string()), flags));
        }
        if let Some((kind, id)) = Self::ns_node(p, abs) {
            return Ok(self.new_fd(FKind::Ns(kind, id), flags));
        }
        if let Some(kind) = match abs {
            "/proc/self/uid_map" => Some(MapKind::Uid),
            "/proc/self/gid_map" => Some(MapKind::Gid),
            "/proc/self/setgroups" => Some(MapKind::Setgroups),
            _ => None,
        } {
            return Ok(self.new_fd(FKind::Map(kind), flags));
        }
        let kind = match abs {
            "/dev/null" => Some(FKind::Null),
            "/dev/zero" => Some(FKind::Zero),
            "/dev/urandom" | "/dev/random" => Some(FKind::Random),
            "/dev/tty" | "/dev/console" => Some(FKind::Tty),
            "/dev/ntsync" => Some(FKind::NtSync),
            "/dev/dri/card0" => Some(FKind::Dri(0)),
            "/dev/dri/renderD128" => Some(FKind::Dri(128)),
            "/dev/dri" => Some(FKind::Dir("/dev/dri".to_string())),
            _ => self.generated(p, abs).map(FKind::Gen),
        };
        if let Some(k) = kind {
            return Ok(self.new_fd(k, flags));
        }
        let st = match self.fs.lstat(abs) {
            Ok(st) => {
                if flags & 0o200 != 0 && flags & 0o100 != 0 {
                    return err(EEXIST);
                }
                st
            }
            Err(e) if e == ENOENT && flags & 0o100 != 0 => {
                self.fs.create(abs, mode & !p.umask & 0o7777)?;
                self.fs.lstat(abs)?
            }
            Err(e) => return Err(e),
        };
        match st.kind {
            Kind::Dir => {
                if acc != 0 {
                    return err(EISDIR);
                }
                Ok(self.new_fd(FKind::Dir(abs.to_string()), flags))
            }
            Kind::File => {
                if flags & 0o200000 != 0 {
                    return err(ENOTDIR);
                }
                if flags & 0o1000 != 0 && acc != 0 {
                    self.fs.truncate(abs, 0)?;
                    self.cache_invalidate(abs);
                }
                Ok(self.new_fd(FKind::Reg(abs.to_string()), flags))
            }
            Kind::Symlink => err(ELOOP),
            _ => err(ENODEV),
        }
    }

    fn fd(&self, p: &Process, fd: i32) -> Result<FileRef, i64> {
        p.fds.get(&fd).map(|f| f.file.clone()).ok_or(EBADF)
    }

    fn alloc_fd(&self, p: &Process, min: i32) -> Result<i32, i64> {
        let lim = p.nofile.0.min(NOFILE_MAX) as i32;
        (min..lim).find(|i| !p.fds.contains_key(i)).ok_or(EMFILE)
    }

    fn do_read(&mut self, p: &mut Process, tid: Pid, nr: u64, a: [u64; 6], f: &FileRef, buf: u64, count: u64, at: Option<u64>) -> Result<Sys, i64> {
        // Regular files fill the whole request, as on Linux (up to MAX_RW_COUNT); programs such as
        // Electron's asar reader rely on it. Streams return what they have, at most 1 MiB at a time.
        let reg = match &f.borrow().kind {
            FKind::Reg(path) => Some((path.clone(), at.unwrap_or(f.borrow().off))),
            _ => None,
        };
        let is_reg = reg.is_some();
        let count = match reg {
            Some((path, off)) => {
                // A mapped file's newest bytes (and length) may still be in the page cache.
                let cached = self.page_cache.get(&path).map_or(0, |b| b.borrow().len() as u64);
                let size = self.fs.lstat(&path).map_or(0, |s| s.size).max(cached);
                count.min(size.saturating_sub(off).max(1 << 20)).min(0x7fff_f000)
            }
            None => count.min(1 << 20),
        } as usize;
        let mut data = vec![0u8; count];
        let flags = f.borrow().flags;
        let sock = if let FKind::Sock(i) = f.borrow().kind { Some(i) } else { None };
        if let Some(i) = sock {
            if let Some(h) = self.socks[i].udp {
                let Some(net) = self.stack_mut() else { return err(ENOTCONN) };
                let Some((_, _, d)) = net.udp_recv(h) else {
                    if flags & 0o4000 != 0 {
                        return err(EAGAIN);
                    }
                    return Ok(self.block(tid, Wait::Sock(i), nr, a, None, true));
                };
                let n = d.len().min(count);
                p.mem.write(buf, &d[..n])?;
                return Ok(Sys::Ret(n as i64));
            }
            if let Some(h) = self.socks[i].tcp {
                let Some(net) = self.stack_mut() else { return err(ENOTCONN) };
                let n = net.tcp_recv(h, &mut data).map_err(|_| ECONNRESET)?;
                if n > 0 {
                    p.mem.write(buf, &data[..n])?;
                    return Ok(Sys::Ret(n as i64));
                }
                if net.tcp_eof(h) {
                    return Ok(Sys::Ret(0));
                }
                if net.tcp_failure(h).is_some() || net.tcp_state(h) == Some(State::Closed) {
                    return err(ECONNRESET);
                }
                if flags & 0o4000 != 0 {
                    return err(EAGAIN);
                }
                return Ok(self.block(tid, Wait::Sock(i), nr, a, None, true));
            }
            let sk = &mut self.socks[i];
            if sk.rx.is_empty() {
                if sk.peer_closed || sk.peer.is_none() {
                    return Ok(Sys::Ret(0));
                }
                if flags & 0o4000 != 0 {
                    return err(EAGAIN);
                }
                return Ok(self.block(tid, Wait::Sock(i), nr, a, None, true));
            }
            let (got, fds) = self.sock_pop(i, count);
            for f in fds {
                self.release(f); // read() has nowhere to put passed fds: they are closed, as on Linux
            }
            p.mem.write(buf, &got)?;
            return Ok(Sys::Ret(got.len() as i64));
        }
        let n = {
            let kind_off = {
                let o = f.borrow();
                (o.off, matches!(o.kind, FKind::Reg(_)))
            };
            let _ = kind_off;
            let mut fb = f.borrow_mut();
            let off = at.unwrap_or(fb.off);
            let n = match &fb.kind {
                FKind::Reg(path) => {
                    let path = path.clone();
                    drop(fb);
                    let n = self.fs.read(&path, off, &mut data)?;
                    if let Some(b) = self.page_cache.get(&path) {
                        b.borrow().read_at(off as usize, &mut data[..n]); // mapped: the cache is newest
                    }
                    fb = f.borrow_mut();
                    n
                }
                FKind::Gen(d) => {
                    let o = (off as usize).min(d.len());
                    let n = count.min(d.len() - o);
                    data[..n].copy_from_slice(&d[o..o + n]);
                    n
                }
                FKind::Null => 0,
                FKind::Dri(_) => 0,
                FKind::Ns(_, _) => return err(EINVAL),
                FKind::Map(k) => {
                    let s = match k {
                        MapKind::Uid => map_text(&p.uid_map),
                        MapKind::Gid => map_text(&p.gid_map),
                        MapKind::Setgroups => "deny\n".into(),
                    };
                    let o = (off as usize).min(s.len());
                    let n = count.min(s.len() - o);
                    data[..n].copy_from_slice(&s.as_bytes()[o..o + n]);
                    n
                }
                FKind::Zero => count,
                FKind::Random => {
                    drop(fb);
                    for c in data.chunks_mut(8) {
                        let r = self.rand_u64().to_le_bytes();
                        c.copy_from_slice(&r[..c.len()]);
                    }
                    fb = f.borrow_mut();
                    count
                }
                FKind::Tty => {
                    drop(fb);
                    if self.console_in.is_empty() {
                        if core::mem::take(&mut self.tty_eof) || self.stdin_eof {
                            return Ok(Sys::Ret(0));
                        }
                        if flags & 0o4000 != 0 {
                            return err(EAGAIN);
                        }
                        return Ok(self.block(tid, Wait::Stdin, nr, a, None, true));
                    }
                    let n = count.min(self.console_in.len());
                    for b in data.iter_mut().take(n) {
                        *b = self.console_in.pop_front().unwrap();
                    }
                    fb = f.borrow_mut();
                    n
                }
                FKind::PipeR(i) => {
                    let i = *i;
                    drop(fb);
                    let pipe = &mut self.pipes[i];
                    if pipe.buf.is_empty() {
                        if pipe.writers == 0 {
                            return Ok(Sys::Ret(0));
                        }
                        if flags & 0o4000 != 0 {
                            return err(EAGAIN);
                        }
                        return Ok(self.block(tid, Wait::Pipe(i), nr, a, None, true));
                    }
                    let n = count.min(pipe.buf.len());
                    for b in data.iter_mut().take(n) {
                        *b = pipe.buf.pop_front().unwrap();
                        pipe.gen += 1;
                    }
                    self.wake_where(|t| matches!(t.state, TState::Blocked { wait: Wait::Pipe(q), .. } if q == i));
                    fb = f.borrow_mut();
                    n
                }
                FKind::TimerFd(i) => {
                    let i = *i;
                    drop(fb);
                    if count < 8 {
                        return err(EINVAL);
                    }
                    let n = self.timer_take(i);
                    if n == 0 {
                        if flags & 0o4000 != 0 {
                            return err(EAGAIN);
                        }
                        let at = self.timers[i].next;
                        return Ok(self.block(tid, Wait::Timer(i), nr, a, (at != 0).then_some(at), true));
                    }
                    p.mem.write(buf, &n.to_le_bytes())?;
                    return Ok(Sys::Ret(8));
                }
                FKind::EventFd(i) => {
                    let i = *i;
                    drop(fb);
                    if count < 8 {
                        return err(EINVAL);
                    }
                    let (v, sem) = self.eventfds[i];
                    if v == 0 {
                        if flags & 0o4000 != 0 {
                            return err(EAGAIN);
                        }
                        return Ok(self.block(tid, Wait::Event(i), nr, a, None, true));
                    }
                    let out = if sem { 1 } else { v };
                    self.eventfds[i].0 = v - out;
                    data[..8].copy_from_slice(&out.to_le_bytes());
                    fb = f.borrow_mut();
                    8
                }
                FKind::PipeW(_) | FKind::Sock(_) | FKind::Epoll(_) => return err(EBADF),
                FKind::NtSync | FKind::NtSyncObj(_) => return err(EINVAL),
                FKind::Ns(_, _) => return err(EINVAL),
                FKind::Dir(_) => return err(EISDIR),
            };
            if at.is_none() && matches!(fb.kind, FKind::Reg(_) | FKind::Gen(_)) {
                fb.off += n as u64;
            }
            n
        };
        if is_reg {
            p.io_read += n as u64;
        }
        p.mem.write(buf, &data[..n])?;
        Ok(Sys::Ret(n as i64))
    }

    #[allow(clippy::too_many_arguments)]
    #[allow(clippy::too_many_arguments)]
    fn do_write(&mut self, p: &mut Process, tid: Pid, nr: u64, a: [u64; 6], f: &FileRef, buf: u64, count: u64, at: Option<u64>) -> Result<Sys, i64> {
        let count = count.min(1 << 20) as usize;
        let data = p.mem.read_vec(buf, count)?;
        self.write_bytes(p, tid, nr, a, f, &data, at)
    }

    /// Write bytes that are already in kernel memory (sendfile, the network, a splice).
    #[allow(clippy::too_many_arguments)]
    fn write_bytes(&mut self, p: &mut Process, tid: Pid, nr: u64, a: [u64; 6], f: &FileRef, data: &[u8], at: Option<u64>) -> Result<Sys, i64> {
        let flags = f.borrow().flags;
        let sock = if let FKind::Sock(i) = f.borrow().kind { Some(i) } else { None };
        if let Some(i) = sock {
            if let Some(h) = self.socks[i].udp {
                let (dst, port) = self.socks[i].udp_peer.ok_or(EDESTADDRREQ)?;
                let Some(net) = self.stack_mut() else { return err(ENOTCONN) };
                net.udp_send(h, IpAddr::V4(dst), port, &data).map_err(|_| 101i64)?;
                return Ok(Sys::Ret(data.len() as i64));
            }
            if let Some(h) = self.socks[i].tcp {
                let Some(net) = self.stack_mut() else { return err(ENOTCONN) };
                if net.tcp_failure(h).is_some() || net.tcp_state(h) == Some(State::Closed) {
                    self.deferred.push((p.pid, Some(tid), 13));
                    return err(EPIPE);
                }
                let n = net.tcp_send(h, &data).map_err(|_| EPIPE)?;
                if n == 0 && !data.is_empty() {
                    if flags & 0o4000 != 0 {
                        return err(EAGAIN);
                    }
                    return Ok(self.block(tid, Wait::Sock(i), nr, a, None, true));
                }
                return Ok(Sys::Ret(n as i64));
            }
            let Some(pe) = self.socks[i].peer else { return err(ENOTCONN) };
            if self.socks[pe].closed || self.socks[i].peer_closed {
                self.deferred.push((p.pid, Some(tid), 13));
                return err(EPIPE);
            }
            let room = PIPE_CAP.saturating_sub(self.socks[pe].rx.len());
            if room == 0 {
                if flags & 0o4000 != 0 {
                    return err(EAGAIN);
                }
                return Ok(self.block(tid, Wait::Sock(pe), nr, a, None, true));
            }
            let n = if self.socks[pe].packet { data.len() } else { room.min(data.len()) };
            if self.socks[pe].wayland.is_some() {
                self.wayland_feed(pe, &data[..n], Vec::new())?;
            } else {
                self.sock_push(pe, &data[..n], Vec::new());
                self.wake_where(|t| matches!(t.state, TState::Blocked { wait: Wait::Sock(q), .. } if q == pe));
            }
            return Ok(Sys::Ret(n as i64));
        }
        let (off, kind) = {
            let o = f.borrow();
            (o.off, match &o.kind {
                FKind::Reg(path) => Some(Ok(path.clone())),
                FKind::PipeW(i) => Some(Err(*i)),
                FKind::Map(k) => {
                    let text = core::str::from_utf8(data).unwrap_or("");
                    let parsed: Vec<(u32, u32, u32)> = text
                        .lines()
                        .filter_map(|line| {
                            let mut it = line.split_whitespace();
                            Some((it.next()?.parse().ok()?, it.next()?.parse().ok()?, it.next()?.parse().ok()?))
                        })
                        .collect();
                    match k {
                        MapKind::Uid => p.uid_map = parsed,
                        MapKind::Gid => p.gid_map = parsed,
                        MapKind::Setgroups => {}
                    }
                    drop(o);
                    return Ok(Sys::Ret(data.len() as i64));
                }
                FKind::Tty | FKind::Null | FKind::Zero | FKind::Random => None,                FKind::EventFd(i) => {
                    let i = *i;
                    drop(o);
                    if data.len() < 8 {
                        return err(EINVAL);
                    }
                    let add = u64::from_le_bytes(data[..8].try_into().unwrap());
                    if add == u64::MAX || self.eventfds[i].0.checked_add(add).is_none_or(|v| v >= u64::MAX) {
                        if flags & 0o4000 != 0 {
                            return err(EAGAIN);
                        }
                        return Ok(self.block(tid, Wait::Event(i), nr, a, None, true));
                    }
                    self.eventfds[i].0 += add;
                    self.wake_where(|t| matches!(t.state, TState::Blocked { wait: Wait::Event(q), .. } if q == i));
                    return Ok(Sys::Ret(8));
                }
                _ => return err(EBADF),
            })
        };
        let n = match kind {
            Some(Ok(path)) => {
                if flags & 3 == 0 {
                    return err(EBADF);
                }
                let o = if flags & 0o2000 != 0 { self.fs.lstat(&path)?.size } else { at.unwrap_or(off) };
                if let Some(&sl) = self.seals.get(&path) {
                    if sl & 0x18 != 0 || (sl & 4 != 0 && o + data.len() as u64 > self.fs.lstat(&path)?.size) {
                        return err(EPERM); // write / future-write / grow seals
                    }
                }
                let n = self.fs.write(&path, o, &data)?;
                p.io_write += n as u64;
                if let Some(b) = self.page_cache.get(&path) {
                    b.borrow_mut().write_at(o as usize, &data[..n]);
                }
                if at.is_none() {
                    f.borrow_mut().off = o + n as u64;
                }
                n
            }
            Some(Err(i)) => {
                if self.pipes[i].readers == 0 {
                    self.deferred.push((p.pid, Some(tid), 13));
                    return err(EPIPE);
                }
                let room = PIPE_CAP - self.pipes[i].buf.len();
                if room == 0 {
                    if flags & 0o4000 != 0 {
                        return err(EAGAIN);
                    }
                    return Ok(self.block(tid, Wait::Pipe(i), nr, a, None, true));
                }
                let n = room.min(data.len());
                self.pipes[i].buf.extend(&data[..n]);
                self.pipes[i].gen += 1;
                self.wake_where(|t| matches!(t.state, TState::Blocked { wait: Wait::Pipe(q), .. } if q == i));
                n
            }
            None => {
                if matches!(f.borrow().kind, FKind::Tty) {
                    self.console_out.extend(data);
                }
                data.len()
            }
        };
        Ok(Sys::Ret(n as i64))
    }

    fn read_strv(mem: &mut UserMem, mut addr: u64) -> Result<Vec<String>, i64> {
        let mut v = Vec::new();
        if addr == 0 {
            return Ok(v);
        }
        loop {
            let p = mem.read_u64(addr)?;
            if p == 0 {
                break;
            }
            if v.len() > 8192 {
                return err(7);
            }
            v.push(mem.read_cstr(p, 128 * 1024)?);
            addr += 8;
        }
        Ok(v)
    }

    fn timespec(mem: &mut UserMem, addr: u64) -> Result<u64, i64> {
        let s = mem.read_u64(addr)? as i64;
        let n = mem.read_u64(addr + 8)? as i64;
        if s < 0 || !(0..1_000_000_000).contains(&n) {
            return err(EINVAL);
        }
        Ok((s as u64).saturating_mul(1_000_000_000).saturating_add(n as u64))
    }

    fn dispatch(&mut self, p: &mut Process, tid: Pid, nr: u64, a: [u64; 6]) -> Result<Sys, i64> {
        let ok = |v: i64| Ok(Sys::Ret(v));
        match nr {
            0 => {
                let f = self.fd(p, a[0] as i32)?;
                self.do_read(p, tid, nr, a, &f, a[1], a[2], None)
            }
            1 => {
                let f = self.fd(p, a[0] as i32)?;
                self.do_write(p, tid, nr, a, &f, a[1], a[2], None)
            }
            17 | 18 => {
                // pread64 / pwrite64
                let f = self.fd(p, a[0] as i32)?;
                if matches!(f.borrow().kind, FKind::PipeR(_) | FKind::PipeW(_) | FKind::Tty) {
                    return err(ESPIPE);
                }
                if nr == 17 {
                    self.do_read(p, tid, nr, a, &f, a[1], a[2], Some(a[3]))
                } else {
                    self.do_write(p, tid, nr, a, &f, a[1], a[2], Some(a[3]))
                }
            }
            46 | 47 => self.dontwait(p, a[0], a[2], |s, p| s.msg_socket(p, tid, nr, a)),
            19 | 20 => {
                // readv / writev
                let f = self.fd(p, a[0] as i32)?;
                if a[2] > 1024 {
                    return err(EINVAL);
                }
                let mut total = 0i64;
                for i in 0..a[2] {
                    let base = p.mem.read_u64(a[1] + i * 16)?;
                    let len = p.mem.read_u64(a[1] + i * 16 + 8)?;
                    let r = if nr == 19 { self.do_read(p, tid, nr, a, &f, base, len, None)? } else { self.do_write(p, tid, nr, a, &f, base, len, None)? };
                    match r {
                        Sys::Ret(n) if n >= 0 => {
                            total += n;
                            if (n as u64) < len {
                                break;
                            }
                        }
                        other if total == 0 => return Ok(other),
                        _ => break,
                    }
                }
                ok(total)
            }
            295 | 327 | 296 | 328 => {
                // preadv / preadv2 / pwritev / pwritev2: vectored I/O at an explicit offset, fd position kept.
                let f = self.fd(p, a[0] as i32)?;
                if matches!(f.borrow().kind, FKind::PipeR(_) | FKind::PipeW(_) | FKind::Tty | FKind::Sock(_)) {
                    return err(ESPIPE);
                }
                if a[2] > 1024 {
                    return err(EINVAL);
                }
                let (read, mut off) = (nr == 295 || nr == 327, a[3]);
                let mut total = 0i64;
                for i in 0..a[2] {
                    let base = p.mem.read_u64(a[1] + i * 16)?;
                    let len = p.mem.read_u64(a[1] + i * 16 + 8)?;
                    let r = if read {
                        self.do_read(p, tid, nr, a, &f, base, len, Some(off))?
                    } else {
                        self.do_write(p, tid, nr, a, &f, base, len, Some(off))?
                    };
                    match r {
                        Sys::Ret(n) if n >= 0 => {
                            total += n;
                            off = off.saturating_add(n as u64);
                            if (n as u64) < len {
                                break;
                            }
                        }
                        other if total == 0 => return Ok(other),
                        _ => break,
                    }
                }
                ok(total)
            }
            2 | 257 => {
                // open / openat
                let (dirfd, pp, fl, mode) = if nr == 2 { (AT_FDCWD, a[0], a[1], a[2]) } else { (a[0] as i32, a[1], a[2], a[3]) };
                let path = p.mem.read_cstr(pp, 4096)?;
                let fl = fl as u32;
                let abs = self.path_for(p, dirfd, &path, fl & 0o400000 == 0)?;
                let f = self.open_path(p, &abs, fl, mode as u32)?;
                let fd = self.alloc_fd(p, 0)?;
                p.fds.insert(fd, FdEnt { file: f, cloexec: fl & 0o2000000 != 0 });
                ok(fd as i64)
            }
            437 => {
                // openat2(dirfd, path, struct open_how { u64 flags, u64 mode, u64 resolve }, size)
                let size = a[3] as usize;
                if size < 24 {
                    return err(EINVAL);
                }
                let fl = p.mem.read_u64(a[2])?;
                let mode = p.mem.read_u64(a[2] + 8)?;
                let resolve = p.mem.read_u64(a[2] + 16)?;
                // RESOLVE_* changes path confinement; the LoOS VFS has no such confinement model.
                if fl > u32::MAX as u64 || mode > u32::MAX as u64 || resolve != 0 {
                    return err(EINVAL);
                }
                let path = p.mem.read_cstr(a[1], 4096)?;
                let abs = self.path_for(p, a[0] as i32, &path, fl as u32 & 0o400000 == 0)?;
                let f = self.open_path(p, &abs, fl as u32, mode as u32)?;
                let fd = self.alloc_fd(p, 0)?;
                p.fds.insert(fd, FdEnt { file: f, cloexec: fl as u32 & 0o2000000 != 0 });
                ok(fd as i64)
            }
            85 => {
                // creat(path, mode): Open with O_CREAT|O_WRONLY|O_TRUNC.
                let path = p.mem.read_cstr(a[0], 4096)?;
                let abs = self.path_for(p, AT_FDCWD, &path, true)?;
                let f = self.open_path(p, &abs, 0o1 | 0o100 | 0o1000, a[1] as u32)?;
                let fd = self.alloc_fd(p, 0)?;
                p.fds.insert(fd, FdEnt { file: f, cloexec: false });
                ok(fd as i64)
            }
            3 => {
                let e = p.fds.remove(&(a[0] as i32)).ok_or(EBADF)?;
                self.release(e.file);
                ok(0)
            }
            8 => {
                let f = self.fd(p, a[0] as i32)?;
                let size = match &f.borrow().kind {
                    FKind::Reg(path) => Some(self.fs.lstat(path)?.size),
                    FKind::Gen(d) => Some(d.len() as u64),
                    FKind::Dir(_) => Some(0),
                    FKind::Null | FKind::Zero | FKind::Random => return ok(0),
                    _ => None,
                };
                let size = size.ok_or(ESPIPE)? as i64;
                let mut fb = f.borrow_mut();
                let base = match a[2] {
                    0 => 0,
                    1 => fb.off as i64,
                    2 => size,
                    _ => return err(EINVAL),
                };
                let n = base.checked_add(a[1] as i64).filter(|&n| n >= 0).ok_or(EINVAL)?;
                fb.off = n as u64;
                ok(n)
            }
            4 | 5 | 6 | 262 | 332 => {
                // stat / fstat / lstat / newfstatat / statx
                let (st, out) = match nr {
                    5 => {
                        let f = self.fd(p, a[0] as i32)?;
                        let k = match &f.borrow().kind {
                            FKind::Reg(x) | FKind::Dir(x) => Ok(x.clone()),
                            FKind::Gen(d) => Err(Stat { ino: 7, kind: Kind::File, mode: 0o444, size: d.len() as u64, nlink: 1, uid: 0, gid: 0, mtime: 0, rdev: 0 }),
                            FKind::PipeR(_) | FKind::PipeW(_) | FKind::Sock(_) | FKind::EventFd(_) | FKind::Epoll(_) => Err(Stat { ino: 13, kind: Kind::Fifo, mode: 0o600, size: 0, nlink: 1, uid: 0, gid: 0, mtime: 0, rdev: 0 }),
                            FKind::NtSync | FKind::NtSyncObj(_) => Err(Self::device_stat("/dev/ntsync").unwrap()),
                            FKind::Dri(0) => Err(Self::device_stat("/dev/dri/card0").unwrap()),
                            FKind::Dri(_) => Err(Self::device_stat("/dev/dri/renderD128").unwrap()),
                            FKind::Null => Err(Self::device_stat("/dev/null").unwrap()),
                            FKind::Zero => Err(Self::device_stat("/dev/zero").unwrap()),
                            FKind::Random => Err(Self::device_stat("/dev/urandom").unwrap()),
                            _ => Err(Self::device_stat("/dev/tty").unwrap()),
                        };
                        (match k {
                            Ok(path) => self.fs.lstat(&path)?,
                            Err(s) => s,
                        }, a[1])
                    }
                    4 | 6 => {
                        let path = p.mem.read_cstr(a[0], 4096)?;
                        let abs = self.path_for(p, AT_FDCWD, &path, nr == 4)?;
                        (self.stat_abs(p, &abs)?, a[1])
                    }
                    _ => {
                        let (pp, fl, out) = if nr == 262 { (a[1], a[3], a[2]) } else { (a[1], a[2], a[4]) };
                        let path = p.mem.read_cstr(pp, 4096)?;
                        let empty = fl & 0x1000 != 0;
                        let st = if path.is_empty() && empty {
                            let f = self.fd(p, a[0] as i32)?;
                            let path = match &f.borrow().kind {
                                FKind::Reg(x) | FKind::Dir(x) => x.clone(),
                                _ => return err(ENOSYS),
                            };
                            self.fs.lstat(&path)?
                        } else {
                            let abs = self.path_for(p, a[0] as i32, &path, fl & 0x100 == 0)?;
                            self.stat_abs(p, &abs)?
                        };
                        (st, out)
                    }
                };
                if nr == 332 {
                    self.write_statx(&mut p.mem, out, &st)?;
                } else {
                    self.write_stat(&mut p.mem, out, &st)?;
                }
                ok(0)
            }
            9 => {
                // mmap
                let (addr, len, prot, flags, fd, off) = (a[0], a[1], a[2] as u32, a[3] as u32, a[4] as i32, a[5]);
                if len == 0 || off % PAGE != 0 || prot & !7 != 0 {
                    return err(EINVAL);
                }
                if len > USER_TOP || off.checked_add(ceil(len)).is_none() {
                    return err(ENOMEM);
                }
                if flags & 3 == 0 || flags & 3 == 3 {
                    return err(EINVAL);
                }
                if flags & 0x20 == 0 && flags & 1 != 0 {
                    // MAP_SHARED of a regular file: alias its page cache.
                    let (path, acc) = match &self.fd(p, fd)?.borrow() {
                        o => (if let FKind::Reg(path) = &o.kind { Some(path.clone()) } else { None }, o.flags & 3),
                    };
                    if let Some(path) = path {
                        if prot & PROT_WRITE != 0 {
                            if acc == 0 {
                                return err(EACCES); // shared writable map needs a writable fd
                            }
                            if self.seals.get(&path).is_some_and(|s| s & 0x18 != 0) {
                                return err(EPERM); // F_SEAL_WRITE / F_SEAL_FUTURE_WRITE
                            }
                        }
                        let sealed = self.seals.get(&path).is_some_and(|s| s & 0x18 != 0);
                        let at = Self::mmap_at(p, addr, len, flags)?;
                        let buf = self.cached_file(&path)?;
                        if acc != 0 {
                            self.cache_writable.insert(path.clone()); // may be written through this mapping
                        }
                        let at = p.mem.map_shared_buf(at, len, prot, buf, off as usize, &path)?;
                        if acc == 0 || sealed {
                            p.mem.forbid_write(at, len);
                        }
                        p.fmaps.push((at, len, path, off));
                        return ok(at as i64);
                    }
                }
                if flags & 0x20 == 0 && flags & 3 == 2 {
                    // MAP_PRIVATE of a file in the page cache (mapped shared now or before): copy-on-write over
                    // the live cache, so it has the newest bytes and later changes show in pages this process has
                    // not written (as on Linux). Other files are copied at mmap time.
                    let path = if let FKind::Reg(path) = &self.fd(p, fd)?.borrow().kind { Some(path.clone()) } else { None };
                    if let Some(path) = path {
                        let at = Self::mmap_at(p, addr, len, flags)?;
                        let buf = self.cached_file(&path)?;
                        let at = p.mem.map_private_view(at, len, prot, buf, off as usize, &path)?;
                        return ok(at as i64);
                    }
                }
                let mut init = Vec::new();
                let mut name = String::new();
                let mut file_backing: Option<(String, u64)> = None;
                if flags & 0x20 == 0 {
                    let f = self.fd(p, fd)?;
                    let fb = f.borrow();
                    // Only the file's bytes are read; the rest of the mapping stays demand-zero.
                    let avail = match &fb.kind {
                        FKind::Reg(path) => self.fs.lstat(path)?.size.saturating_sub(off),
                        FKind::Gen(d) => (d.len() as u64).saturating_sub(off),
                        _ => 0,
                    };
                    let want = len.min(avail) as usize;
                    init = vec![0u8; want];
                    let n = match &fb.kind {
                        FKind::Reg(path) => {
                            name = path.clone();
                            file_backing = Some((path.clone(), off));
                            let path = path.clone();
                            drop(fb);
                            self.fs.read(&path, off, &mut init)?
                        }
                        FKind::Gen(d) => {
                            let o = (off as usize).min(d.len());
                            let n = want.min(d.len() - o);
                            init[..n].copy_from_slice(&d[o..o + n]);
                            n
                        }
                        _ => return err(ENODEV),
                    };
                    init.truncate(n);
                }
                if flags & 0x10 != 0 || flags & 0x10_0000 != 0 {
                    if addr % PAGE != 0 || addr == 0 || addr.checked_add(ceil(len)).is_none_or(|e| e > USER_TOP) {
                        return err(EINVAL);
                    }
                    if flags & 0x10_0000 != 0 && !p.mem.is_free(addr, addr + ceil(len)) {
                        return err(EEXIST);
                    }
                    p.mem.map_fixed(addr, len, prot, &init, &name)?;
                    if flags & 1 != 0 {
                        p.mem.make_shared(addr, len);
                        if let Some((path, o)) = file_backing.take() {
                            p.fmaps.push((addr, len, path, o));
                        }
                    }
                    ok(addr as i64)
                } else {
                    // Honour the hint if it is free (glibc ld.so relies on this for libs).
                    if addr != 0 && addr % PAGE == 0 && addr.checked_add(ceil(len)).is_some_and(|e| e <= USER_TOP) && p.mem.is_free(addr, addr + ceil(len)) {
                        p.mem.map_fixed(addr, len, prot, &init, &name)?;
                        if flags & 1 != 0 {
                            p.mem.make_shared(addr, len);
                            if let Some((path, o)) = file_backing.take() {
                                p.fmaps.push((addr, len, path, o));
                            }
                        }
                        return ok(addr as i64);
                    }
                    let at = p.mem.map_anywhere(len, prot, &init, &name)?;
                    if flags & 1 != 0 {
                        p.mem.make_shared(at, len);
                    }
                    if let (true, Some((path, o))) = (flags & 1 != 0, file_backing.take()) {
                        p.fmaps.push((at, len, path, o));
                    }
                    ok(at as i64)
                }
            }
            26 => {
                // msync(addr, len, flags)
                self.sync_maps(p, a[0], a[1]);
                ok(0)
            }
            10 => {
                if a[0] % PAGE != 0 || a[2] & !7 != 0 {
                    return err(EINVAL);
                }
                p.mem.protect(a[0], a[1], a[2] as u32)?;
                ok(0)
            }
            11 => {
                if a[1] == 0 {
                    return err(EINVAL);
                }
                self.sync_maps(p, a[0], a[1]);
                let (lo, hi) = (a[0], a[0].saturating_add(ceil(a[1])));
                let old = core::mem::take(&mut p.fmaps);
                for (st, l, path, off) in old {
                    if st + l <= lo || st >= hi {
                        p.fmaps.push((st, l, path, off));
                        continue;
                    }
                    if st < lo {
                        p.fmaps.push((st, lo - st, path.clone(), off));
                    }
                    if st + l > hi {
                        p.fmaps.push((hi, st + l - hi, path, off + (hi - st)));
                    }
                }
                p.mem.unmap(a[0], a[1])?;
                self.reap_unlinked();
                ok(0)
            }
            12 => ok(if a[0] == 0 { p.mem.brk as i64 } else { p.mem.set_brk(a[0]) as i64 }),
            25 => {
                // mremap(old, oldlen, newlen, flags)
                let (old, ol, nl) = (a[0], ceil(a[1]), ceil(a[2]));
                if old % PAGE != 0 || nl == 0 || ol == 0 {
                    return err(EINVAL);
                }
                if nl <= ol {
                    p.mem.unmap(old + nl, ol - nl)?;
                    return ok(old as i64);
                }
                let prot = p.mem.prot_at(old).ok_or(EFAULT)?;
                if let Some((buf, off, name)) = p.mem.shared_at(old) {
                    // A shared mapping stays an alias of the same pages (a memfd the compositor reads,
                    // shared memory between processes): grow or move it, never copy it.
                    let at = if p.mem.is_free(old + ol, old + nl) {
                        p.mem.unmap(old, ol)?;
                        p.mem.map_shared_buf(Some(old), nl, prot, buf, off, &name)?
                    } else if a[3] & 1 != 0 {
                        let n = p.mem.map_shared_buf(None, nl, prot, buf, off, &name)?;
                        p.mem.unmap(old, ol)?;
                        n
                    } else {
                        return err(ENOMEM);
                    };
                    for m in p.fmaps.iter_mut().filter(|m| m.0 == old) {
                        m.0 = at;
                        m.1 = nl;
                    }
                    return ok(at as i64);
                }
                let data = p.mem.read_vec(old, ol as usize)?;
                if p.mem.is_free(old + ol, old + nl) {
                    p.mem.map_fixed(old + ol, nl - ol, prot, &[], "")?;
                    return ok(old as i64);
                }
                if a[3] & 1 == 0 {
                    return err(ENOMEM);
                }
                let n = p.mem.map_anywhere(nl, prot, &data, "")?;
                p.mem.unmap(old, ol)?;
                ok(n as i64)
            }
            28 => {
                // MADV_DONTNEED (4) and MADV_REMOVE (9) zero private pages; the rest are hints.
                if a[0] % PAGE != 0 {
                    return err(EINVAL);
                }
                if a[2] == 4 || a[2] == 9 {
                    p.mem.discard(a[0], a[1]);
                }
                ok(0)
            }
            27 => {
                // mincore(addr, length, vec): one status byte per page, bit 0 = resident.
                if a[0] % PAGE != 0 || a[1] == 0 {
                    return err(EINVAL);
                }
                let pages = ceil(a[1]) / PAGE;
                if pages > (1 << 22) {
                    return err(ENOMEM);
                }
                let mut vec = vec![0u8; pages as usize];
                for (i, b) in vec.iter_mut().enumerate() {
                    if p.mem.prot_at(a[0] + i as u64 * PAGE).is_some() {
                        *b = 1;
                    }
                }
                p.mem.write(a[2], &vec)?;
                ok(0)
            }
            40 => self.sys_sendfile(p, tid, nr, a),
            326 => self.sys_copy_file_range(p, tid, nr, a),
            203 => {
                // sched_setaffinity(pid, len, mask): the kernel is single-CPU, so CPU 0 must be in the set.
                if a[1] < 8 || a[1] > 1024 {
                    return err(EINVAL);
                }
                let mask = p.mem.read_u64(a[2])?;
                let n = self.cpus.clamp(1, 64);
                let allowed = if n == 64 { u64::MAX } else { (1u64 << n) - 1 };
                if mask == 0 || mask & !allowed != 0 {
                    return err(EINVAL);
                }
                ok(0)
            }
            148 => {
                // sched_rr_get_interval(pid, timespec *): SCHED_OTHER has no round-robin interval.
                if a[1] != 0 {
                    p.mem.write(a[1], &[0u8; 16])?;
                }
                ok(0)
            }
            314 => {
                // sched_setattr(pid, attr, flags): only SCHED_OTHER (0) exists.
                if p.mem.read_u32(a[1])? < 48 || p.mem.read_u32(a[1] + 4)? != 0 {
                    return err(EINVAL);
                }
                ok(0)
            }
            315 => {
                // sched_getattr(pid, attr, size, flags)
                if a[2] < 48 {
                    return err(EINVAL);
                }
                let n = a[2].min(56) as usize;
                let mut b = vec![0u8; n];
                b[0..4].copy_from_slice(&48u32.to_le_bytes()); // sched_policy = SCHED_OTHER, nice = 0
                p.mem.write(a[1], &b)?;
                ok(0)
            }
            309 => {
                // getcpu(cpu *, node *, tcache)
                if a[0] != 0 {
                    p.mem.write_u32(a[0], 0)?;
                }
                if a[1] != 0 {
                    p.mem.write_u32(a[1], 0)?;
                }
                ok(0)
            }
            324 => {
                // membarrier(cmd, flags, cpu, ...): one CPU, so the barriers are the syscall boundary itself.
                match a[0] {
                    0 => ok(0x2 | 0x8 | 0x10), // QUERY: GLOBAL | PRIVATE_EXPEDITED | REGISTER_PRIVATE_EXPEDITED
                    0x2 | 0x8 | 0x10 => ok(0),
                    _ => err(EINVAL),
                }
            }
            325 => ok(0), // mlock2: every page is already resident and unpaged
            274 => {
                // get_robust_list(pid, head **, len *)
                let t = self.threads.get(&tid).ok_or(ESRCH)?;
                if a[1] != 0 {
                    p.mem.write_u64(a[1], t.robust)?;
                }
                if a[2] != 0 {
                    p.mem.write_u64(a[2], 24)?;
                }
                ok(0)
            }
            187 => ok(0), // readahead: all files are memory-backed
            162 => {
                // sync: write back every shared mapping of every process.
                self.sync_maps(p, 0, u64::MAX);
                let pids: Vec<Pid> = self.procs.keys().copied().collect();
                for pid in pids {
                    if let Some(mut q) = self.procs.remove(&pid) {
                        self.sync_maps(&mut q, 0, u64::MAX);
                        self.procs.insert(pid, q);
                    }
                }
                self.fs.sync()?;
                ok(0)
            }
            227 | 164 => err(EPERM), // clock_settime / settimeofday: no CAP_SYS_TIME
            132 | 235 => {
                // utime / utimes: timestamps live in the VFS policy, not per file; the target must exist.
                let path = p.mem.read_cstr(a[0], 4096)?;
                let abs = self.path_for(p, AT_FDCWD, &path, true)?;
                self.stat_abs(p, &abs)?;
                ok(0)
            }
            135 => {
                // personality(PER_LINUX) and the query form are accepted; nothing else is modelled.
                if a[0] == 0xffff_ffff || a[0] == 0 {
                    ok(0)
                } else {
                    err(EINVAL)
                }
            }
            115 => {
                // getgroups: one supplementary group (the caller's).
                if a[0] == 0 {
                    return ok(1);
                }
                if a[0] < 1 {
                    return err(EINVAL);
                }
                p.mem.write_u32(a[1], p.gid)?;
                ok(1)
            }
            116 => ok(0), // setgroups: accepted; the map governs the real group ids
            117 | 119 => {
                if p.userns {
                    if nr == 117 {
                        if a[0] != u32::MAX as u64 { p.uid = a[0] as u32; }
                    } else if a[0] != u32::MAX as u64 {
                        p.gid = a[0] as u32;
                    }
                }
                ok(0)
            }
            122 | 123 => {
                let old = if nr == 122 { p.uid } else { p.gid };
                if p.userns {
                    if nr == 122 { p.uid = a[0] as u32 } else { p.gid = a[0] as u32 }
                }
                ok(old as i64)
            }
            149 | 150 | 151 | 152 | 153 => ok(0), // mlock*, munlock*
            13 => {
                // rt_sigaction(sig, act, oact, size)
                let sig = a[0] as usize;
                if a[3] != 8 || sig == 0 || sig > 64 || (a[1] != 0 && (sig == 9 || sig == 19)) {
                    return err(EINVAL);
                }
                let old = p.acts[sig];
                if a[2] != 0 {
                    for (i, v) in [old.handler, old.flags, old.restorer, old.mask].iter().enumerate() {
                        p.mem.write_u64(a[2] + i as u64 * 8, *v)?;
                    }
                }
                if a[1] != 0 {
                    p.acts[sig] = SigAct { handler: p.mem.read_u64(a[1])?, flags: p.mem.read_u64(a[1] + 8)?, restorer: p.mem.read_u64(a[1] + 16)?, mask: p.mem.read_u64(a[1] + 24)? };
                }
                ok(0)
            }
            14 => {
                // rt_sigprocmask(how, set, old, size)
                if a[3] != 8 {
                    return err(EINVAL);
                }
                let t = self.threads.get_mut(&tid).unwrap();
                let old = t.sigmask;
                if a[1] != 0 {
                    let set = p.mem.read_u64(a[1])? & !((1 << 8) | (1 << 18));
                    t.sigmask = match a[0] {
                        0 => old | set,
                        1 => old & !set,
                        2 => set,
                        _ => return err(EINVAL),
                    };
                }
                if a[2] != 0 {
                    p.mem.write_u64(a[2], old)?;
                }
                ok(0)
            }
            15 => {
                // rt_sigreturn
                let t = self.threads.get_mut(&tid).unwrap();
                let uc = t.regs.rsp; // after `ret` popped pretcode
                let mc = uc + 40;
                let mut v = [0u64; 18];
                for (i, s) in v.iter_mut().enumerate() {
                    *s = p.mem.read_u64(mc + i as u64 * 8)?;
                }
                let mask = p.mem.read_u64(mc + 256)?;
                let fpstate = p.mem.read_u64(mc + 23 * 8)?;
                if fpstate != 0 {
                    let mut fx = fx_default();
                    p.mem.read(fpstate, &mut fx[..512])?;
                    // An XSAVE image (fpx_sw_bytes magic + MAGIC2 after it) brings the AVX state back too; a plain
                    // FXSAVE frame leaves the upper YMM halves zero, as XRSTOR of a legacy-only image does.
                    let (xfeatures, xsize) = xstate();
                    let magic1 = u32::from_le_bytes(fx[464..468].try_into().unwrap());
                    let size = u32::from_le_bytes(fx[480..484].try_into().unwrap()) as usize;
                    fx[512..520].copy_from_slice(&3u64.to_le_bytes());
                    if xfeatures != 0 && magic1 == 0x4650_5853 && (576..=xsize).contains(&size) && p.mem.read_u32(fpstate + size as u64).ok() == Some(0x4650_5845) {
                        p.mem.read(fpstate + 512, &mut fx[512..size])?;
                    }
                    fx_sanitize(&mut fx);
                    t.fx = fx;
                }
                let r = &mut t.regs;
                [r.r8, r.r9, r.r10, r.r11, r.r12, r.r13, r.r14, r.r15, r.rdi, r.rsi, r.rbp, r.rbx, r.rdx, r.rax, r.rcx, r.rsp, r.rip, r.rflags] = v;
                r.rflags = (r.rflags & 0xDD5) | 0x202;
                t.sigmask = mask & !((1 << 8) | (1 << 18));
                Ok(Sys::Restored)
            }
            131 => {
                // sigaltstack(ss, old)
                let t = self.threads.get_mut(&tid).unwrap();
                if a[1] != 0 {
                    p.mem.write_u64(a[1], t.altstack.0)?;
                    p.mem.write_u32(a[1] + 8, if t.altstack.1 == 0 { 2 } else { 0 })?;
                    p.mem.write_u64(a[1] + 16, t.altstack.1)?;
                }
                if a[0] != 0 {
                    let (sp, fl, sz) = (p.mem.read_u64(a[0])?, p.mem.read_u32(a[0] + 8)?, p.mem.read_u64(a[0] + 16)?);
                    if fl & 2 != 0 {
                        t.altstack = (0, 0);
                    } else if sz < 2048 {
                        return err(12);
                    } else {
                        t.altstack = (sp, sz);
                    }
                }
                ok(0)
            }
            62 | 200 | 234 => {
                // kill(pid,sig) / tkill(tid,sig) / tgkill(tgid,tid,sig)
                let (pid, t, sig) = match nr {
                    62 => (a[0] as i32, None, a[1] as u32),
                    200 => (self.threads.get(&(a[0] as u32)).map_or(0, |t| t.pid) as i32, Some(a[0] as u32), a[1] as u32),
                    _ => (a[0] as i32, Some(a[1] as u32), a[2] as u32),
                };
                if sig > 64 {
                    return err(EINVAL);
                }
                let pid = if pid <= 0 { p.pid } else { pid as u32 };
                if sig == 0 {
                    return if pid == p.pid || self.procs.contains_key(&pid) { ok(0) } else { err(ESRCH) };
                }
                if pid == p.pid || self.procs.contains_key(&pid) {
                    self.deferred.push((pid, t, sig));
                    ok(0)
                } else {
                    err(ESRCH)
                }
            }
            16 => {
                // ioctl
                let f = self.fd(p, a[0] as i32)?;
                let nt = {
                    let b = f.borrow();
                    match &b.kind {
                        FKind::NtSync => Some(None),
                        FKind::NtSyncObj(id) => Some(Some(*id)),
                        _ => None,
                    }
                };
                if let Some(obj) = nt {
                    return self.ntsync_ioctl(p, tid, nr, a, obj);
                }
                if matches!(f.borrow().kind, FKind::Dri(_)) {
                    return self.dri_ioctl(p, a[1], a[2]);
                }
                let tty = matches!(f.borrow().kind, FKind::Tty);
                match a[1] {
                    0x5401 if tty => {
                        // TCGETS: sane cooked defaults
                        p.mem.write(a[2], &self.termios)?;
                        ok(0)
                    }
                    0x5402..=0x5404 if tty => {
                        // TCSETS, TCSETSW, TCSETSF
                        let mut t = [0u8; 36];
                        p.mem.read(a[2], &mut t)?;
                        self.termios = t;
                        // Leaving canonical mode releases a half-typed line.
                        if t[12] & 2 == 0 {
                            let line = core::mem::take(&mut self.tty_line);
                            self.console_in.extend(line);
                        }
                        ok(0)
                    }
                    0x5413 if tty => {
                        let (r, c) = self.tty_size;
                        let (r, c) = (r.to_le_bytes(), c.to_le_bytes());
                        p.mem.write(a[2], &[r[0], r[1], c[0], c[1], 0, 0, 0, 0])?;
                        ok(0)
                    }
                    0x541B => {
                        let n = match &f.borrow().kind {
                            FKind::PipeR(i) => self.pipes[*i].buf.len(),
                            FKind::Tty => self.console_in.len(),
                            FKind::Sock(i) => {
                                let (i, udp, tcp) = (*i, self.socks[*i].udp, self.socks[*i].tcp);
                                match (udp, tcp) {
                                    (Some(h), _) => self.stack_mut().and_then(|n| n.udp_front_len(h)).unwrap_or(0),
                                    (_, Some(_)) => 1,
                                    _ => self.socks[i].rx.len(),
                                }
                            }
                            _ => 0,
                        };
                        p.mem.write_u32(a[2], n as u32)?;
                        ok(0)
                    }
                    0x5421 => {
                        // FIONBIO: same as toggling O_NONBLOCK via fcntl
                        let on = p.mem.read_u32(a[2])? != 0;
                        let mut b = f.borrow_mut();
                        b.flags = if on { b.flags | 0o4000 } else { b.flags & !0o4000 };
                        ok(0)
                    }
                    0x5450 | 0x5451 => {
                        // FIONCLEX / FIOCLEX
                        p.fds.get_mut(&(a[0] as i32)).ok_or(EBADF)?.cloexec = a[1] == 0x5451;
                        ok(0)
                    }
                    _ => err(ENOTTY),
                }
            }
            21 | 269 | 439 => {
                // access / faccessat / faccessat2
                let (dirfd, pp) = if nr == 21 { (AT_FDCWD, a[0]) } else { (a[0] as i32, a[1]) };
                let path = p.mem.read_cstr(pp, 4096)?;
                let abs = self.path_for(p, dirfd, &path, true)?;
                self.stat_abs(p, &abs)?;
                ok(0)
            }
            22 | 293 => {
                // pipe / pipe2
                self.pipes.push(Pipe { buf: VecDeque::new(), readers: 0, writers: 0, gen: 0 });
                let i = self.pipes.len() - 1;
                let fl = if nr == 293 { a[1] as u32 } else { 0 };
                let r = self.new_fd(FKind::PipeR(i), fl & 0o4000);
                let w = self.new_fd(FKind::PipeW(i), (fl & 0o4000) | 1);
                let (fr, fw) = (self.alloc_fd(p, 0)?, 0);
                p.fds.insert(fr, FdEnt { file: r, cloexec: fl & 0o2000000 != 0 });
                let fw = { let _ = fw; self.alloc_fd(p, 0)? };
                p.fds.insert(fw, FdEnt { file: w, cloexec: fl & 0o2000000 != 0 });
                p.mem.write_u32(a[0], fr as u32)?;
                p.mem.write_u32(a[0] + 4, fw as u32)?;
                ok(0)
            }
            32 | 33 | 292 | 72 => {
                // dup / dup2 / dup3 / fcntl
                if nr == 72 {
                    return match a[1] {
                        0 | 1030 => {
                            let f = self.fd(p, a[0] as i32)?;
                            let n = self.alloc_fd(p, a[2] as i32)?;
                            p.fds.insert(n, FdEnt { file: f, cloexec: a[1] == 1030 });
                            ok(n as i64)
                        }
                        1 => ok(p.fds.get(&(a[0] as i32)).ok_or(EBADF)?.cloexec as i64),
                        2 => {
                            p.fds.get_mut(&(a[0] as i32)).ok_or(EBADF)?.cloexec = a[2] & 1 != 0;
                            ok(0)
                        }
                        3 => ok(self.fd(p, a[0] as i32)?.borrow().flags as i64),
                        4 => {
                            let f = self.fd(p, a[0] as i32)?;
                            let mut fb = f.borrow_mut();
                            fb.flags = (fb.flags & !0o6000) | (a[2] as u32 & 0o6000);
                            ok(0)
                        }
                        // Record locks: one process owns the files it locks here, so every lock is granted.
                        6 | 7 | 37 | 38 => {
                            self.fd(p, a[0] as i32)?;
                            ok(0)
                        }
                        5 | 36 => {
                            self.fd(p, a[0] as i32)?;
                            p.mem.write(a[2], &2u16.to_le_bytes())?; // l_type = F_UNLCK: no conflicting lock
                            ok(0)
                        }
                        8 | 9 | 15 | 16 => ok(0), // F_SETOWN / F_GETOWN (+_EX): no SIGIO delivery
                        1031 => ok(65536),       // F_SETPIPE_SZ
                        1032 => ok(65536),       // F_GETPIPE_SZ
                        // File seals (memfd): recorded per file; F_SEAL_SEAL (1) forbids adding more.
                        1033 | 1034 => {
                            let path = match &self.fd(p, a[0] as i32)?.borrow().kind {
                                FKind::Reg(x) => x.clone(),
                                _ => return err(EINVAL),
                            };
                            let Some(seals) = self.seals.get(&path).copied() else { return err(EINVAL) }; // only memfds have seals
                            if a[1] == 1034 {
                                return ok(seals as i64);
                            }
                            if seals & 1 != 0 {
                                return err(EPERM);
                            }
                            self.seals.insert(path, seals | a[2] as u32 & 0x1f);
                            ok(0)
                        }
                        _ => err(EINVAL),
                    };
                }
                let f = self.fd(p, a[0] as i32)?;
                let new = if nr == 32 {
                    self.alloc_fd(p, 0)?
                } else {
                    let n = a[1] as i32;
                    if n < 0 || n as u64 >= p.nofile.0.min(NOFILE_MAX) {
                        return err(EBADF);
                    }
                    if n == a[0] as i32 {
                        return if nr == 33 { ok(n as i64) } else { err(EINVAL) };
                    }
                    if let Some(old) = p.fds.remove(&n) {
                        self.release(old.file);
                    }
                    n
                };
                p.fds.insert(new, FdEnt { file: f, cloexec: nr == 292 && a[2] & 0o2000000 != 0 });
                ok(new as i64)
            }
            217 | 78 => {
                // getdents64 / getdents (64-bit layout used for both)
                let f = self.fd(p, a[0] as i32)?;
                let path = match &f.borrow().kind {
                    FKind::Dir(d) => d.clone(),
                    _ => return err(ENOTDIR),
                };
                let mut ents = vec![(".".to_string(), 1u64, 4u8), ("..".to_string(), 1, 4)];
                if path == PROC_FD_DIR {
                    ents.extend(p.fds.keys().map(|n| (n.to_string(), 0x1_0000 + *n as u64, 10u8)));
                } else if path == "/dev/dri" {
                    // Synthesized DRM nodes (the rootfs /dev is static); DT_CHR = 2.
                    ents.push(("card0".to_string(), 15, 2));
                    ents.push(("renderD128".to_string(), 16, 2));
                    if let Ok(list) = self.fs.list(&path) {
                        for e in list {
                            if e.name != "card0" && e.name != "renderD128" {
                                ents.push((e.name, e.ino, match e.kind { Kind::Dir => 4, Kind::Symlink => 10, _ => 8 }));
                            }
                        }
                    }
                } else {
                    for e in self.fs.list(&path)? {
                        ents.push((e.name, e.ino, match e.kind { Kind::Dir => 4, Kind::Symlink => 10, _ => 8 }));
                    }
                }
                let mut idx = f.borrow().off as usize;
                let mut out = Vec::new();
                while idx < ents.len() {
                    let (n, ino, ty) = &ents[idx];
                    let reclen = (19 + n.len() + 1).div_ceil(8) * 8;
                    if out.len() + reclen > a[2] as usize {
                        if out.is_empty() {
                            return err(EINVAL);
                        }
                        break;
                    }
                    let mut r = vec![0u8; reclen];
                    r[0..8].copy_from_slice(&ino.to_le_bytes());
                    r[8..16].copy_from_slice(&((idx + 1) as u64).to_le_bytes());
                    r[16..18].copy_from_slice(&(reclen as u16).to_le_bytes());
                    r[18] = *ty;
                    r[19..19 + n.len()].copy_from_slice(n.as_bytes());
                    out.extend(r);
                    idx += 1;
                }
                f.borrow_mut().off = idx as u64;
                p.mem.write(a[1], &out)?;
                ok(out.len() as i64)
            }
            79 => {
                let c = p.cwd.clone();
                if c.len() + 1 > a[1] as usize {
                    return err(ERANGE);
                }
                let mut b = c.into_bytes();
                b.push(0);
                p.mem.write(a[0], &b)?;
                ok(b.len() as i64)
            }
            80 | 81 => {
                let abs = if nr == 80 {
                    let path = p.mem.read_cstr(a[0], 4096)?;
                    self.path_for(p, AT_FDCWD, &path, true)?
                } else {
                    match &self.fd(p, a[0] as i32)?.borrow().kind {
                        FKind::Dir(d) => d.clone(),
                        _ => return err(ENOTDIR),
                    }
                };
                if self.fs.lstat(&abs)?.kind != Kind::Dir {
                    return err(ENOTDIR);
                }
                p.cwd = abs;
                ok(0)
            }
            89 | 267 => {
                // readlink / readlinkat
                let (dirfd, pp, buf, sz) = if nr == 89 { (AT_FDCWD, a[0], a[1], a[2]) } else { (a[0] as i32, a[1], a[2], a[3]) };
                let path = p.mem.read_cstr(pp, 4096)?;
                let abs = self.path_for(p, dirfd, &path, false)?;
                let t = if abs == "/proc/self/exe" {
                    p.exe.clone()
                } else if let Some((k, id)) = Self::ns_node(p, &abs) {
                    format!("{}:[{}]", k.name(), id)
                } else if let Some(f) = Self::proc_fd(p, &abs) {
                    Self::fd_link(&f?)
                } else {
                    self.fs.readlink(&abs)?
                };
                let n = t.len().min(sz as usize);
                p.mem.write(buf, &t.as_bytes()[..n])?;
                ok(n as i64)
            }
            86 | 265 => {
                // link / linkat(olddirfd, old, newdirfd, new, flags)
                let (d1, p1, d2, p2, fl) = if nr == 86 { (AT_FDCWD, a[0], AT_FDCWD, a[1], 0) } else { (a[0] as i32, a[1], a[2] as i32, a[3], a[4]) };
                let (s1, s2) = (p.mem.read_cstr(p1, 4096)?, p.mem.read_cstr(p2, 4096)?);
                let (f, t) = (self.path_for(p, d1, &s1, fl & 0x400 != 0)?, self.path_for(p, d2, &s2, false)?);
                self.fs.link(&f, &t)?;
                ok(0)
            }
            83 | 258 | 84 | 87 | 263 | 82 | 264 | 88 | 266 => {
                // mkdir/mkdirat rmdir unlink/unlinkat rename/renameat symlink/symlinkat
                match nr {
                    83 | 258 => {
                        let (d, pp, m) = if nr == 83 { (AT_FDCWD, a[0], a[1]) } else { (a[0] as i32, a[1], a[2]) };
                        let path = p.mem.read_cstr(pp, 4096)?;
                        let abs = self.path_for(p, d, &path, false)?;
                        self.fs.mkdir(&abs, m as u32 & !p.umask)?;
                    }
                    84 | 87 | 263 => {
                        let (d, pp, dir) = match nr {
                            84 => (AT_FDCWD, a[0], true),
                            87 => (AT_FDCWD, a[0], false),
                            _ => (a[0] as i32, a[1], a[2] & 0x200 != 0),
                        };
                        let path = p.mem.read_cstr(pp, 4096)?;
                        let abs = self.path_for(p, d, &path, false)?;
                        if dir {
                            self.fs.remove(&abs, true)?;
                        } else {
                            self.unlink(p, &abs)?;
                            self.cache_invalidate(&abs);
                        }
                    }
                    82 | 264 => {
                        let (d1, p1, d2, p2) = if nr == 82 { (AT_FDCWD, a[0], AT_FDCWD, a[1]) } else { (a[0] as i32, a[1], a[2] as i32, a[3]) };
                        let (s1, s2) = (p.mem.read_cstr(p1, 4096)?, p.mem.read_cstr(p2, 4096)?);
                        let (f, t) = (self.path_for(p, d1, &s1, false)?, self.path_for(p, d2, &s2, false)?);
                        self.fs.rename(&f, &t)?;
                        self.cache_invalidate(&f);
                        self.cache_invalidate(&t);
                    }
                    88 | 266 => {
                        let (d, link) = if nr == 88 { (AT_FDCWD, a[1]) } else { (a[1] as i32, a[2]) };
                        let (t, l) = (p.mem.read_cstr(a[0], 4096)?, p.mem.read_cstr(link, 4096)?);
                        let abs = self.path_for(p, d, &l, false)?;
                        self.fs.symlink(&t, &abs)?;
                    }
                    _ => {}
                }
                ok(0)
            }
            // sched_get_priority_max / _min: SCHED_FIFO and SCHED_RR use 1..99, the others only 0.
            // capget(header, data): a non-root user has no capabilities. Reporting the full set
            // makes bubblewrap think a non-setuid binary was given file capabilities and refuse
            // to start. Inside a user namespace (uid 0) the same sets are what bwrap expects.
            125 => {
                p.mem.write_u32(a[0], 0x2008_0522)?; // _LINUX_CAPABILITY_VERSION_3
                if a[1] != 0 {
                    let (eff, prm) = if p.userns { (u32::MAX, u32::MAX) } else { (0, 0) };
                    for (k, word) in [eff, prm, 0, 0, 0, 0].iter().enumerate() {
                        p.mem.write_u32(a[1] + k as u64 * 4, *word)?;
                    }
                }
                ok(0)
            }
            126 => {
                // capset: dropping capabilities is a no-op in this model.
                ok(0)
            }
            // getpriority returns 20 - nice (every process runs at nice 0); setpriority is accepted.
            140 => ok(20),
            141 => ok(0),
            // sched_setparam / sched_setscheduler accepted; every thread is SCHED_OTHER, priority 0.
            142 | 144 => ok(0),
            143 => {
                p.mem.write(a[1], &0u32.to_le_bytes())?;
                ok(0)
            }
            145 => ok(0),
            146 | 147 => match a[0] {
                1 | 2 => ok(if nr == 146 { 99 } else { 1 }),
                0 | 3 | 5 | 6 => ok(0),
                _ => err(EINVAL),
            },
            285 => {
                // fallocate(fd, mode, offset, len): mode 0 grows the file; punching/zeroing ranges is accepted as-is.
                let path = match &self.fd(p, a[0] as i32)?.borrow().kind {
                    FKind::Reg(x) => x.clone(),
                    _ => return err(ENODEV),
                };
                let end = a[2].checked_add(a[3]).ok_or(EFBIG)?;
                if a[1] == 0 && end > self.fs.lstat(&path)?.size {
                    self.fs.truncate(&path, end)?;
                }
                ok(0)
            }
            77 | 76 => {
                // ftruncate / truncate
                let path = if nr == 77 {
                    match &self.fd(p, a[0] as i32)?.borrow().kind {
                        FKind::Reg(x) => x.clone(),
                        _ => return err(EINVAL),
                    }
                } else {
                    let s = p.mem.read_cstr(a[0], 4096)?;
                    self.path_for(p, AT_FDCWD, &s, true)?
                };
                if let Some(&sl) = self.seals.get(&path) {
                    let size = self.fs.lstat(&path)?.size;
                    if (sl & 2 != 0 && a[1] < size) || (sl & 4 != 0 && a[1] > size) {
                        return err(EPERM); // F_SEAL_SHRINK / F_SEAL_GROW
                    }
                }
                self.fs.truncate(&path, a[1])?;
                self.cache_invalidate(&path);
                ok(0)
            }
            90 | 268 | 452 => {
                // chmod(path, mode) / fchmodat(dirfd, path, mode, flags) / fchmodat2(...)
                let (d, pp, m, fl) = match nr {
                    90 => (AT_FDCWD, a[0], a[1], 0),
                    _ => (a[0] as i32, a[1], a[2], a[3]),
                };
                let path = p.mem.read_cstr(pp, 4096)?;
                let abs = self.path_for(p, d, &path, fl & 0x100 == 0)?;
                if self.bound_socket(&abs).is_some() {
                    return ok(0);
                }
                self.fs.chmod(&abs, m as u32)?;
                ok(0)
            }
            91 => {
                // fchmod: files opened by path; pipes, sockets and devices accept it
                let f = self.fd(p, a[0] as i32)?;
                let path = match &f.borrow().kind { FKind::Reg(x) | FKind::Dir(x) => Some(x.clone()), _ => None };
                if let Some(path) = path {
                    self.fs.chmod(&path, a[1] as u32)?;
                }
                ok(0)
            }
            74 | 75 | 306 => {
                // fsync, fdatasync, syncfs: a commit covers the whole volume, so they are the same.
                self.fd(p, a[0] as i32)?;
                self.sync_maps(p, 0, u64::MAX);
                self.fs.sync()?;
                ok(0)
            }
            73 | 92 | 93 | 94 => ok(0), // flock, chown family
            // setxattr .. fremovexattr: the file systems keep no extended attributes. Linux answers EOPNOTSUPP for
            // such a file system (ENOSYS made Wine fail storing security descriptors: access denied).
            188..=199 => err(EOPNOTSUPP),
            100 => {
                // times(buf): no CPU accounting (all four times 0); returns clock ticks (USER_HZ = 100) since boot
                if a[0] != 0 {
                    p.mem.write(a[0], &[0u8; 32])?;
                }
                ok((self.now_ns / 10_000_000) as i64)
            }
            319 => {
                // Flags: CLOEXEC, ALLOW_SEALING, HUGETLB (with a size in bits 26..32), NOEXEC_SEAL, EXEC.
                let f = a[1] as u32;
                if f & !(0x1f | 0x3f << 26) != 0 || (f & 0x3f << 26 != 0 && f & 4 == 0) {
                    return err(EINVAL);
                }
                let _name = p.mem.read_cstr(a[0], 256)?;
                let path = format!("/tmp/.loos-memfd-{}-{}", p.pid, self.next_id);
                self.next_id = self.next_id.wrapping_add(1);
                self.fs.create(&path, 0o600)?;
                // MFD_ALLOW_SEALING starts unsealed; otherwise F_SEAL_SEAL forbids adding any.
                self.seals.insert(path.clone(), if a[1] & 2 != 0 { 0 } else { 1 });
                let fd = self.alloc_fd(p, 0)?;
                // MFD_CLOEXEC (1) is the close-on-exec flag; the file itself is read-write.
                p.fds.insert(fd, FdEnt { file: self.new_fd(FKind::Reg(path), 2), cloexec: a[1] & 1 != 0 });
                ok(fd as i64)
            }
            310 | 311 => self.process_vm(p, nr == 311, a),
            // identity
            39 | 186 => ok(if nr == 39 { p.local_pid } else { tid } as i64),
            110 => ok(p.local_ppid as i64),
            102 | 104 | 107 | 108 => ok(if nr == 102 || nr == 107 { p.uid } else { p.gid } as i64), // get[e]uid / get[e]gid
            105 | 106 | 113 | 114 => {
                // set*id: inside a user namespace the mapped ids are ours.
                if p.userns {
                    match nr { 105 | 113 => p.uid = a[0] as u32, _ => p.gid = a[0] as u32 }
                }
                ok(0)
            }
            111 | 121 | 112 | 124 => ok(p.local_pid as i64),
            95 => {
                let old = p.umask;
                p.umask = a[0] as u32 & 0o777;
                ok(old as i64)
            }
            170 => {
                // sethostname
                let host = p.mem.read_cstr(a[0], a[1].min(64) as usize)?;
                p.hostname = host;
                ok(0)
            }
            63 => {
                // uname
                let mut b = vec![0u8; 390];
                for (i, s) in ["Linux", p.hostname.as_str(), "6.1.0-loos", "#1 SMP LoOS", "x86_64", "(none)"].iter().enumerate() {
                    b[i * 65..i * 65 + s.len()].copy_from_slice(s.as_bytes());
                }
                p.mem.write(a[0], &b)?;
                ok(0)
            }
            99 => {
                let mut b = vec![0u8; 112];
                b[0..8].copy_from_slice(&(self.now_ns / 1_000_000_000).to_le_bytes());
                b[32..40].copy_from_slice(&(4u64 << 30).to_le_bytes());
                b[40..48].copy_from_slice(&(2u64 << 30).to_le_bytes());
                b[80..82].copy_from_slice(&(self.procs.len() as u16).to_le_bytes());
                b[104..108].copy_from_slice(&1u32.to_le_bytes());
                p.mem.write(a[0], &b)?;
                ok(0)
            }
            97 | 98 => {
                // getrlimit / getrusage
                if nr == 97 {
                    let (cur, max) = if a[0] == 7 { p.nofile } else { rlimit(a[0] as u32) };
                    p.mem.write_u64(a[1], cur)?;
                    p.mem.write_u64(a[1] + 8, max)?;
                } else {
                    p.mem.write(a[1], &[0u8; 144])?;
                }
                ok(0)
            }
            160 | 302 => {
                // setrlimit(res, new) / prlimit64(pid, res, new, old): only RLIMIT_NOFILE is stored (on the calling
                // process); other limits keep their fixed values and changes to them are accepted and ignored.
                let (res, new, old) = if nr == 160 { (a[0], a[1], 0) } else { (a[1], a[2], a[3]) };
                let cur = if res == 7 { p.nofile } else { rlimit(res as u32) };
                if old != 0 {
                    p.mem.write_u64(old, cur.0)?;
                    p.mem.write_u64(old + 8, cur.1)?;
                }
                if new != 0 && res == 7 {
                    let (soft, hard) = (p.mem.read_u64(new)?, p.mem.read_u64(new + 8)?);
                    if soft > hard {
                        return err(EINVAL);
                    }
                    if hard > p.nofile.1 {
                        return err(EPERM); // raising the hard limit needs CAP_SYS_RESOURCE
                    }
                    p.nofile = (soft, hard);
                }
                ok(0)
            }
            228 | 229 => {
                // clock_gettime / clock_getres
                if a[0] > 11 {
                    return err(EINVAL);
                }
                let ns = if nr == 229 { 1 } else if a[0] == 0 { self.epoch_base_s * 1_000_000_000 + self.now_ns } else { self.now_ns };
                p.mem.write_u64(a[1], ns / 1_000_000_000)?;
                p.mem.write_u64(a[1] + 8, ns % 1_000_000_000)?;
                ok(0)
            }
            96 => {
                let ns = self.epoch_base_s * 1_000_000_000 + self.now_ns;
                if a[0] != 0 {
                    p.mem.write_u64(a[0], ns / 1_000_000_000)?;
                    p.mem.write_u64(a[0] + 8, ns % 1_000_000_000 / 1000)?;
                }
                ok(0)
            }
            201 => {
                let s = self.epoch_base_s + self.now_ns / 1_000_000_000;
                if a[0] != 0 {
                    p.mem.write_u64(a[0], s)?;
                }
                ok(s as i64)
            }
            35 | 230 => {
                // nanosleep / clock_nanosleep
                let (req, abs) = if nr == 35 { (a[0], false) } else { (a[2], a[1] & 1 != 0) };
                let ns = Self::timespec(&mut p.mem, req)?;
                let until = if abs {
                    let base = if a[0] == 0 { self.epoch_base_s * 1_000_000_000 } else { 0 };
                    ns.saturating_sub(base)
                } else {
                    self.now_ns.saturating_add(ns)
                };
                if until <= self.now_ns {
                    return ok(0);
                }
                Ok(self.block(tid, Wait::Sleep, nr, a, Some(until), false))
            }
            24 => ok(0), // sched_yield
            204 => {
                // sched_getaffinity: report the CPUs the Linux scheduler can actually use.
                if a[1] < 8 {
                    return err(EINVAL);
                }
                let n = self.cpus.clamp(1, 64);
                let mask = if n == 64 { u64::MAX } else { (1u64 << n) - 1 };
                p.mem.write_u64(a[2], mask)?;
                ok(8)
            }
            318 => {
                let n = a[1].min(1 << 20) as usize;
                let mut b = vec![0u8; n];
                for c in b.chunks_mut(8) {
                    let r = self.rand_u64().to_le_bytes();
                    c.copy_from_slice(&r[..c.len()]);
                }
                p.mem.write(a[0], &b)?;
                ok(n as i64)
            }
            158 => {
                // arch_prctl
                let t = self.threads.get_mut(&tid).unwrap();
                match a[0] {
                    0x1002 => t.regs.fs_base = a[1],
                    0x1001 => t.regs.gs_base = a[1],
                    0x1003 => p.mem.write_u64(a[1], t.regs.fs_base)?,
                    0x1004 => p.mem.write_u64(a[1], t.regs.gs_base)?,
                    _ => return err(EINVAL),
                }
                ok(0)
            }
            218 => {
                self.threads.get_mut(&tid).unwrap().clear_tid = a[0];
                ok(tid as i64)
            }
            273 => {
                self.threads.get_mut(&tid).unwrap().robust = a[0];
                ok(0)
            }
            334 => err(ENOSYS), // rseq → glibc falls back to its own CPU-id tracking
            449 => self.sys_futex_waitv(p, tid, nr, a),
            454 => {
                // futex_wake(uaddr, mask, nr_wake, flags): the mask only selects FUTEX2 waiter bits, which
                // this layer does not model (no FUTEX2_NUMA); every waiter on the word is eligible.
                let op = if a[3] & 0x80 != 0 { 128 } else { 0 }; // FUTEX2_PRIVATE
                let key = Self::futex_key(&p.mem, op, a[0], p.pid);
                Ok(Sys::Ret(self.futex_wake(key.0, key.1, a[2] as usize) as i64))
            }
            455 => {
                // futex_wait(uaddr, val, mask, flags, timeout, clockid): the single-futex form of futex_waitv.
                let (val, mask, flags) = (a[1], a[2], a[3]);
                if mask == 0 {
                    return err(EINVAL);
                }
                let op = if flags & 0x80 != 0 { 128 } else { 0 };
                if p.mem.read_u32(a[0])? as u64 != val & 0xffff_ffff {
                    return err(EAGAIN);
                }
                let key = Self::futex_key(&p.mem, op, a[0], p.pid);
                let deadline = if a[4] == 0 {
                    None
                } else {
                    let ns = Self::timespec(&mut p.mem, a[4])?;
                    Some(if a[5] == 0 { ns.saturating_sub(self.epoch_base_s * 1_000_000_000) } else { self.now_ns.saturating_add(ns) })
                };
                Ok(self.block(tid, Wait::Futex(key.0, key.1), nr, a, deadline, false))
            }
            435 => self.sys_clone3(p, tid, a),
            272 => self.sys_unshare(p, a[0]),
            165 => self.sys_mount(p, a),
            166 => self.sys_umount2(p, a),
            155 => self.sys_pivot_root(p, a),
            308 => self.sys_setns(p, a),
            202 => self.sys_futex(p, tid, nr, a),
            56 => self.sys_clone(p, tid, a),
            57 => self.sys_clone(p, tid, [17, 0, 0, 0, 0, 0]),
            // vfork: copied address space (safe even when the child scribbles on the shared stack), parent waits for exec/exit.
            58 => self.sys_clone(p, tid, [0x4000 | 17, 0, 0, 0, 0, 0]),
            59 => {
                let r = self.sys_execve(p, tid, a);
                if let Err(e) = r {
                    let path = p.mem.read_cstr(a[0], 4096).unwrap_or_default();
                    self.diag += &format!("lin: [{tid}] execve {path} failed: errno {e}\n");
                    if e == EFAULT {
                        let (argv, envp) = (Self::read_strv(&mut p.mem, a[1]).map(|v| v.len()), Self::read_strv(&mut p.mem, a[2]).map(|v| v.len()));
                        self.diag += &format!("lin:   argv {argv:?} envp {envp:?}\n{}", self.recent_syscalls(tid));
                    }
                }
                r
            }
            60 => self.sys_exit(p, tid, a[0] as i32, false),
            231 => self.sys_exit(p, tid, a[0] as i32, true),
            61 => self.sys_wait4(p, tid, nr, a),
            247 => self.sys_waitid(p, tid, nr, a),
            137 | 138 => {
                // statfs / fstatfs: reported as one tmpfs-like filesystem with the size of the root volume.
                if nr == 137 {
                    let path = p.mem.read_cstr(a[0], 4096)?;
                    let abs = self.path_for(p, AT_FDCWD, &path, true)?;
                    self.stat_abs(p, &abs)?;
                } else {
                    self.fd(p, a[0] as i32)?;
                }
                let mut b = [0u8; 120];
                let (total, free) = self.fs.space().map_or((1 << 20, 1 << 19), |(t, f)| (t / 4096, f / 4096));
                for (o, v) in [(0usize, 0x0102_1994u64), (8, 4096), (16, total), (24, free), (32, free), (40, 1 << 20), (48, 1 << 19), (64, 255), (72, 4096)] {
                    b[o..o + 8].copy_from_slice(&v.to_le_bytes());
                }
                p.mem.write(a[1], &b)?;
                Ok(Sys::Ret(0))
            }
            221 => Ok(Sys::Ret(0)), // fadvise64: advisory
            157 => match a[0] {
                // prctl: PDEATHSIG, DUMPABLE, KEEPCAPS, NO_NEW_PRIVS, CHILD_SUBREAPER accepted; names kept per thread elsewhere.
                // PR_SET_VMA (0x53564d41): naming anonymous mappings is cosmetic.
                1 | 4 | 8 | 36 | 38 | 39 | 0x53564d41 => Ok(Sys::Ret(0)),
                2 | 3 | 37 => Ok(Sys::Ret(if a[0] == 3 { 1 } else { 0 })),
                15 => {
                    // Linux copies at most 16 bytes and truncates longer names silently.
                    let mut raw = Vec::new();
                    for i in 0..15 {
                        let mut c = [0u8];
                        p.mem.read(a[1] + i, &mut c)?;
                        if c[0] == 0 {
                            break;
                        }
                        raw.push(c[0]);
                    }
                    let name = String::from_utf8_lossy(&raw).into_owned();
                    if let Some(t) = self.threads.get_mut(&tid) {
                        t.name = name;
                    }
                    Ok(Sys::Ret(0))
                }
                16 => {
                    let own = self.threads.get(&tid).map(|t| t.name.clone()).unwrap_or_default();
                    let n = if own.is_empty() { p.exe.rsplit('/').next().unwrap_or("") } else { own.as_str() }.as_bytes();
                    let mut b = [0u8; 16];
                    let k = n.len().min(15);
                    b[..k].copy_from_slice(&n[..k]);
                    p.mem.write(a[1], &b)?;
                    Ok(Sys::Ret(0))
                }
                _ => err(EINVAL),
            },
            436 => {
                // close_range(first, last, flags): CLOSE_RANGE_CLOEXEC (4) marks instead of closing.
                let (lo, hi) = (a[0] as i64, (a[1] as u32) as i64);
                let fds: Vec<i32> = p.fds.keys().copied().filter(|&f| (f as i64) >= lo && (f as i64) <= hi).collect();
                for f in fds {
                    if a[2] & 4 != 0 {
                        p.fds.get_mut(&f).unwrap().cloexec = true;
                    } else if let Some(e) = p.fds.remove(&f) {
                        self.release(e.file);
                    }
                }
                ok(0)
            }
            44 | 45 => self.dontwait(p, a[0], a[3], |s, p| s.sys_socket(p, tid, nr, a)),
            41..=55 | 288 => self.sys_socket(p, tid, nr, a),
            7 | 23 | 270 | 271 | 213 | 291 | 233 | 232 | 281 | 284 | 290 | 118 | 120 | 307 | 253..=255 | 294 | 283 | 286 | 287 => self.sys_io(p, tid, nr, a),
            280 => {
                // utimensat(dirfd, path, times, flags): timestamps are not stored; the target must exist.
                if a[1] == 0 {
                    self.fd(p, a[0] as i32)?;
                } else {
                    let path = p.mem.read_cstr(a[1], 4096)?;
                    let abs = self.path_for(p, a[0] as i32, &path, a[3] & 0x100 == 0)?;
                    self.stat_abs(p, &abs)?;
                }
                ok(0)
            }
            _ => err(ENOSYS),
        }
    }

    fn sock_key(mem: &mut UserMem, addr: u64, len: u64) -> Result<String, i64> {
        if len < 2 || len > 128 {
            return err(EINVAL);
        }
        let b = mem.read_vec(addr, len as usize)?;
        match u16::from_le_bytes([b[0], b[1]]) {
            1 => {
                let raw = &b[2..];
                let end = raw.iter().position(|&c| c == 0 && raw[0] != 0).unwrap_or(raw.len());
                Ok(format!("unix:{}", String::from_utf8_lossy(&raw[..end])))
            }
            2 if len >= 8 => {
                Ok(format!("inet:{}.{}.{}.{}:{}", b[4], b[5], b[6], b[7], u16::from_be_bytes([b[2], b[3]])))
            }
            _ => err(97),
        }
    }

    fn inet_key(key: &str) -> Result<(Ipv4Addr, u16), i64> {
        let rest = key.strip_prefix("inet:").ok_or(EAFNOSUPPORT)?;
        let (ip, port) = rest.rsplit_once(':').ok_or(EINVAL)?;
        let mut oct = [0u8; 4];
        let mut n = 0;
        for part in ip.split('.') {
            if n == 4 { return err(EINVAL); }
            oct[n] = part.parse().map_err(|_| EINVAL)?;
            n += 1;
        }
        if n != 4 { return err(EINVAL); }
        Ok((Ipv4Addr::from(oct), port.parse().map_err(|_| EINVAL)?))
    }

    fn put_sockaddr(mem: &mut UserMem, key: &str, addr: u64, lenp: u64) -> Result<(), i64> {
        if addr == 0 || lenp == 0 {
            return Ok(());
        }
        let mut b = vec![0u8; 16];
        if let Some(rest) = key.strip_prefix("inet:") {
            let (ip, port) = rest.rsplit_once(':').ok_or(EINVAL)?;
            let mut oct = [0u8; 4];
            for (i, v) in ip.split('.').enumerate() {
                if i >= 4 { return err(EINVAL); }
                oct[i] = v.parse().map_err(|_| EINVAL)?;
            }
            b[0] = 2;
            b[2..4].copy_from_slice(&port.parse::<u16>().map_err(|_| EINVAL)?.to_be_bytes());
            b[4..8].copy_from_slice(&oct);
        } else {
            b = vec![0u8; 2 + key.len().saturating_sub(5) + 1];
            b[0] = 1;
            let path = key.strip_prefix("unix:").unwrap_or("");
            b[2..2 + path.len()].copy_from_slice(path.as_bytes());
        }
        let cap = mem.read_u32(lenp)? as usize;
        mem.write(addr, &b[..b.len().min(cap)])?;
        mem.write_u32(lenp, b.len() as u32)
    }

    /// Run a send/recv call with `MSG_DONTWAIT` (0x40) in `msg_flags` as if the fd were O_NONBLOCK.
    fn dontwait(&mut self, p: &mut Process, fd: u64, msg_flags: u64, call: impl FnOnce(&mut Self, &mut Process) -> Result<Sys, i64>) -> Result<Sys, i64> {
        let f = match self.fd(p, fd as i32) {
            Ok(f) if msg_flags & 0x40 != 0 && f.borrow().flags & 0o4000 == 0 => f,
            _ => return call(self, p),
        };
        f.borrow_mut().flags |= 0o4000;
        let r = call(self, p);
        f.borrow_mut().flags &= !0o4000;
        r
    }

    fn msg_socket(&mut self, p: &mut Process, tid: Pid, nr: u64, a: [u64; 6]) -> Result<Sys, i64> {
        let f = self.fd(p, a[0] as i32)?;
        let si = match f.borrow().kind {
            FKind::Sock(i) => i,
            _ => return err(ENOTSOCK),
        };
        let msg = a[1];
        if self.socks[si].tcp.is_some() || self.socks[si].datagram {
            // Network sockets: first iovec only (what resolvers and HTTP clients use), optional peer address.
            let iov = p.mem.read_u64(msg + 16)?;
            let (base, len) = (p.mem.read_u64(iov)?, p.mem.read_u64(iov + 8)?);
            let (name, namelen) = (p.mem.read_u64(msg)?, msg + 8);
            return if nr == 46 {
                let nl = p.mem.read_u32(namelen)? as u64;
                if self.socks[si].datagram && name != 0 {
                    self.sys_socket(p, tid, 44, [a[0], base, len, 0, name, nl])
                } else {
                    self.do_write(p, tid, nr, a, &f, base, len, None)
                }
            } else if self.socks[si].datagram {
                self.sys_socket(p, tid, 45, [a[0], base, len, 0, name, namelen])
            } else {
                self.do_read(p, tid, nr, a, &f, base, len, None)
            };
        }
        // Local sockets: the whole iovec array (header + payload buffers are common, e.g. Firefox IPC).
        let iov = p.mem.read_u64(msg + 16)?;
        let iovlen = p.mem.read_u64(msg + 24)?;
        if iovlen > 1024 {
            return err(EINVAL);
        }
        let mut iovs = Vec::with_capacity(iovlen as usize);
        for k in 0..iovlen {
            iovs.push((p.mem.read_u64(iov + k * 16)?, p.mem.read_u64(iov + k * 16 + 8)? as usize));
        }
        let len = iovs.iter().map(|v| v.1).sum::<usize>().min(1 << 22);
        if nr == 46 {
            let mut data = Vec::with_capacity(len);
            for &(b, l) in &iovs {
                let l = l.min(len - data.len());
                data.extend(p.mem.read_vec(b, l)?);
            }
            let control = p.mem.read_u64(msg + 32)?;
            let control_len = p.mem.read_u64(msg + 40)?.min(1 << 20) as usize;
            let mut rights = Vec::new();
            if control != 0 && control_len != 0 {
                let c = p.mem.read_vec(control, control_len)?;
                let clen = c.get(..8).map(|b| u64::from_ne_bytes(b.try_into().unwrap()) as usize).unwrap_or(0);
                let level = c.get(8..12).map(|b| i32::from_ne_bytes(b.try_into().unwrap())).unwrap_or(0);
                let ty = c.get(12..16).map(|b| i32::from_ne_bytes(b.try_into().unwrap())).unwrap_or(0);
                if clen >= 20 && level == 1 && ty == 1 {
                    let n = (clen - 16) / 4;
                    for j in 0..n {
                        rights.push(self.fd(p, i32::from_ne_bytes(c[16 + j * 4..20 + j * 4].try_into().unwrap()))?);
                    }
                }
            }
            let pe = self.socks[si].peer.ok_or(ENOTCONN)?;
            if self.socks[pe].wayland.is_some() {
                self.wayland_feed(pe, &data, rights)?;
            } else {
                self.sock_push(pe, &data, rights);
            }
            let wake = if self.socks[pe].wayland.is_some() { si } else { pe };
            self.wake_where(|t| matches!(t.state, TState::Blocked { wait: Wait::Sock(q), .. } if q == wake));
            return Ok(Sys::Ret(data.len() as i64));
        }

        if self.socks[si].rx.is_empty() {
            if self.socks[si].peer_closed || self.socks[si].peer.is_none() {
                return Ok(Sys::Ret(0));
            }
            if f.borrow().flags & 0o4000 != 0 {
                return err(EAGAIN);
            }
            return Ok(self.block(tid, Wait::Sock(si), nr, a, None, true));
        }
        let (bytes, fds) = self.sock_pop(si, len);
        let n = bytes.len();
        let mut done = 0;
        for &(b, l) in &iovs {
            if done == n {
                break;
            }
            let k = l.min(n - done);
            p.mem.write(b, &bytes[done..done + k])?;
            done += k;
        }
        let control = p.mem.read_u64(msg + 32)?;
        let control_len = p.mem.read_u64(msg + 40)? as usize;
        let mut flags = 0u32;
        let mut used = 0usize;
        if !fds.is_empty() {
            // As many fds as fit in the control buffer; the rest are closed (MSG_CTRUNC).
            let fit = if control == 0 { 0 } else { control_len.saturating_sub(16) / 4 };
            let given = fds.len().min(fit);
            if given < fds.len() {
                flags |= 8;
            }
            let mut it = fds.into_iter();
            if given > 0 {
                let clen = 16 + given * 4;
                let mut c = vec![0u8; (clen + 7) & !7];
                c[..8].copy_from_slice(&(clen as u64).to_ne_bytes());
                c[8..12].copy_from_slice(&1i32.to_ne_bytes());
                c[12..16].copy_from_slice(&1i32.to_ne_bytes());
                for j in 0..given {
                    let fd = self.alloc_fd(p, 0)?;
                    p.fds.insert(fd, FdEnt { file: it.next().unwrap(), cloexec: a[2] & 0x4000_0000 != 0 });
                    c[16 + j * 4..20 + j * 4].copy_from_slice(&(fd as i32).to_ne_bytes());
                }
                used = c.len().min(control_len);
                p.mem.write(control, &c[..used])?;
            }
            for f in it {
                self.release(f);
            }
        }
        p.mem.write_u64(msg + 40, used as u64)?;
        p.mem.write_u32(msg + 48, flags)?;
        Ok(Sys::Ret(n as i64))
    }

    /// `inet:ip:port` of the local (or remote) end of a network socket, from the stack.
    fn net_sock_key(&mut self, i: usize, peer: bool) -> Option<String> {
        let (tcp, udp, udp_peer, datagram) = (self.socks[i].tcp, self.socks[i].udp, self.socks[i].udp_peer, self.socks[i].datagram);
        let net = self.stack_mut()?;
        let (ip, port) = if let Some(h) = tcp {
            let (l, r) = net.tcp_addrs(h)?;
            if peer { r } else { l }
        } else if datagram {
            if peer {
                let (ip, port) = udp_peer?;
                (IpAddr::V4(ip), port)
            } else {
                let dst = IpAddr::V4(udp_peer.map_or(Ipv4Addr::new(8, 8, 8, 8), |p| p.0));
                (net.source_for(dst).unwrap_or(IpAddr::V4(Ipv4Addr::UNSPECIFIED)), udp.and_then(|h| net.udp_port(h)).unwrap_or(0))
            }
        } else {
            return None;
        };
        match ip {
            IpAddr::V4(v) => Some(format!("inet:{}.{}.{}.{}:{}", v.octets()[0], v.octets()[1], v.octets()[2], v.octets()[3], port)),
            IpAddr::V6(_) => None,
        }
    }

    /// Gives a datagram socket its stack handle (an ephemeral port) the first time it is used.
    fn ensure_udp(&mut self, i: usize) -> Result<(), i64> {
        if self.socks[i].udp.is_none() {
            let Some(net) = self.stack_mut() else { return err(100) };
            self.socks[i].udp = Some(net.udp_bind(0).map_err(|_| 98i64)?);
        }
        Ok(())
    }

    /// Starts (or retries) a real TCP connection through the network stack.
    #[allow(clippy::too_many_arguments)]
    fn tcp_connect(&mut self, tid: Pid, nr: u64, a: [u64; 6], i: usize, ip: Ipv4Addr, port: u16, nonblock: bool) -> Result<Sys, i64> {
        let Some(net) = self.stack_mut() else { return err(101) }; // ENETUNREACH
        let h = net.tcp_connect(IpAddr::V4(ip), port).map_err(|_| 101i64)?;
        self.socks[i].tcp = Some(h);
        if nonblock {
            return err(EINPROGRESS);
        }
        Ok(self.block(tid, Wait::Sock(i), nr, a, None, true))
    }

    fn tcp_connect_state(&mut self, tid: Pid, nr: u64, a: [u64; 6], i: usize, h: usize, nonblock: bool) -> Result<Sys, i64> {
        let Some(net) = self.stack_mut() else { return err(101) };
        match net.tcp_state(h) {
            Some(State::Established | State::CloseWait) => Ok(Sys::Ret(0)),
            Some(State::Closed) | None => err(ECONNREFUSED),
            _ if net.tcp_failure(h).is_some() => err(ECONNREFUSED),
            _ if nonblock => err(EALREADY),
            _ => Ok(self.block(tid, Wait::Sock(i), nr, a, None, true)),
        }
    }

    fn sys_socket(&mut self, p: &mut Process, tid: Pid, nr: u64, a: [u64; 6]) -> Result<Sys, i64> {
        let sid = |this: &Self, p: &Process, fd: u64| -> Result<(usize, FileRef), i64> {
            let f = this.fd(p, fd as i32)?;
            let i = match f.borrow().kind {
                FKind::Sock(i) => i,
                _ => return err(ENOTSOCK),
            };
            Ok((i, f))
        };
        let new_sock = |this: &mut Self, p: &mut Process, i: usize, cloexec: bool, nb: bool| -> Result<i64, i64> {
            let f = this.new_fd(FKind::Sock(i), if nb { 0o4002 } else { 2 });
            let fd = this.alloc_fd(p, 0)?;
            p.fds.insert(fd, FdEnt { file: f, cloexec });
            Ok(fd as i64)
        };
        match nr {
            41 => {
                let (dom, ty) = (a[0], a[1] & 0xf);
                if dom != 1 && dom != 2 {
                    return err(97);
                }
                if dom == 1 && (ty == 2 || ty == 5) {
                    // local datagram / sequenced-packet socket
                    self.socks.push(Sock { packet: true, ..Sock::default() });
                    let i = self.socks.len() - 1;
                    return Ok(Sys::Ret(new_sock(self, p, i, a[1] & 0o2000000 != 0, a[1] & 0o4000 != 0)?));
                }
                if ty != 1 && ty != 2 {
                    return err(93); // EPROTONOSUPPORT
                }
                if ty == 2 && self.stack_mut().is_none() {
                    return err(93); // EPROTONOSUPPORT until a LoOS stack is attached
                }
                self.socks.push(Sock::default());
                let i = self.socks.len() - 1;
                self.socks[i].datagram = ty == 2;
                Ok(Sys::Ret(new_sock(self, p, i, a[1] & 0o2000000 != 0, a[1] & 0o4000 != 0)?))
            }
            53 => {
                let ty = a[1] & 0xf;
                if a[0] != 1 {
                    return err(97);
                }
                if !matches!(ty, 1 | 2 | 5) {
                    return err(93); // EPROTONOSUPPORT
                }
                let packet = ty != 1;
                self.socks.push(Sock { packet, ..Sock::default() });
                self.socks.push(Sock { packet, ..Sock::default() });
                let (x, y) = (self.socks.len() - 2, self.socks.len() - 1);
                self.socks[x].peer = Some(y);
                self.socks[y].peer = Some(x);
                let (cx, nb) = (a[1] & 0o2000000 != 0, a[1] & 0o4000 != 0);
                let fx = new_sock(self, p, x, cx, nb)?;
                let fy = new_sock(self, p, y, cx, nb)?;
                p.mem.write_u32(a[3], fx as u32)?;
                p.mem.write_u32(a[3] + 4, fy as u32)?;
                Ok(Sys::Ret(0))
            }
            49 => {
                let (i, _) = sid(self, p, a[0])?;
                let key = Self::sock_key_at(p, a[1], a[2])?;
                if let Some(path) = key.strip_prefix("unix:").filter(|k| k.starts_with('/')) {
                    if self.fs.lstat(path).is_ok() {
                        return err(98); // EADDRINUSE: the name exists
                    }
                }
                if key.starts_with("inet:") {
                    let (ip, _) = Self::inet_key(&key)?;
                    // INADDR_ANY / in6addr_any needs no network: loopback clients still reach it.
                    if !ip.is_loopback() && !ip.is_unspecified() && self.stack_mut().is_none() {
                        return err(101);
                    }
                }
                if self.socks.iter().any(|s| s.key.as_deref() == Some(key.as_str()) && !s.closed) {
                    return err(98); // EADDRINUSE
                }
                if self.socks[i].datagram {
                    let (_, port) = Self::inet_key(&key)?;
                    let Some(net) = self.stack_mut() else { return err(100) };
                    self.socks[i].udp = Some(net.udp_bind(port).map_err(|_| 98)?);
                }
                self.socks[i].key = Some(key);
                Ok(Sys::Ret(0))
            }
            50 => {
                let (i, _) = sid(self, p, a[0])?;
                if self.socks[i].key.is_none() {
                    return err(EINVAL);
                }
                self.socks[i].listening = true;
                Ok(Sys::Ret(0))
            }
            42 => {
                let (i, f) = sid(self, p, a[0])?;
                if let Some(h) = self.socks[i].tcp {
                    return self.tcp_connect_state(tid, nr, a, i, h, f.borrow().flags & 0o4000 != 0);
                }
                if self.socks[i].peer.is_some() {
                    return err(106); // EISCONN
                }
                let key = Self::sock_key_at(p, a[1], a[2])?;
                if key.starts_with("inet:") {
                    let (ip, port) = Self::inet_key(&key)?;
                    if !ip.is_loopback() {
                        if self.socks[i].datagram {
                            self.ensure_udp(i)?;
                            self.socks[i].udp_peer = Some((ip, port));
                            return Ok(Sys::Ret(0));
                        }
                        return self.tcp_connect(tid, nr, a, i, ip, port, f.borrow().flags & 0o4000 != 0);
                    }
                }
                // A loopback client also reaches a listener on the unspecified address, same port.
                let any = Self::inet_key(&key).ok().map(|(_, port)| format!("inet:0.0.0.0:{port}"));
                let found = |k: &str| self.socks.iter().position(|s| s.listening && !s.closed && s.key.as_deref() == Some(k));
                let Some(l) = found(&key).or_else(|| any.as_deref().and_then(found)) else {
                    // Linux distinguishes a missing socket file (ENOENT) from one that exists
                    // with no listener (ECONNREFUSED); GLib relies on that to fall back when
                    // there is no session bus.
                    return err(if key.starts_with("unix:") { ENOENT } else { 111 });
                };
                if self.socks[l].backlog.len() >= 128 {
                    return err(111);
                }
                let packet = self.socks[l].packet;
                self.socks.push(Sock { packet, ..Sock::default() });
                let srv = self.socks.len() - 1;
                self.socks[srv].key = Some(key.clone());
                self.socks[srv].peer = Some(i);
                self.socks[i].peer = Some(srv);
                if key == "unix:/run/user/1000/wayland-0" {
                    let mut w = WaylandServer::new();
                    w.set_clipboard(self.clip_text.clone(), true);
                    w.screen = self.wayland_screen;
                    w.work_area = self.wayland_work_area;
                    w.keymap_size = self.fs.lstat(KEYMAP_PATH).map_or(0, |st| st.size as u32);
                    self.socks[srv].wayland = Some(w);
                }
                self.socks[l].backlog.push_back(srv);
                self.wake_where(|t| matches!(t.state, TState::Blocked { wait: Wait::Sock(q), .. } if q == l));
                Ok(Sys::Ret(0))
            }
            43 | 288 => {
                let (i, f) = sid(self, p, a[0])?;
                if !self.socks[i].listening {
                    return err(EINVAL);
                }
                let Some(srv) = self.socks[i].backlog.pop_front() else {
                    if f.borrow().flags & 0o4000 != 0 {
                        return err(EAGAIN);
                    }
                    return Ok(self.block(tid, Wait::Sock(i), nr, a, None, true));
                };
                if a[1] != 0 {
                    if let Some(k) = self.socks[i].key.clone() {
                        Self::put_sockaddr(&mut p.mem, &k, a[1], a[2])?;
                    }
                }
                let fl = if nr == 288 { a[3] } else { 0 };
                Ok(Sys::Ret(new_sock(self, p, srv, fl & 0o2000000 != 0, fl & 0o4000 != 0)?))
            }
            44 | 45 => {
                // sendto / recvfrom: stream sockets plus LoOS-backed AF_INET datagrams
                let f = self.fd(p, a[0] as i32)?;
                let si = match f.borrow().kind { FKind::Sock(i) => i, _ => return err(ENOTSOCK) };
                if self.socks[si].datagram {
                    self.ensure_udp(si)?;
                    let h = self.socks[si].udp.unwrap();
                    if nr == 44 {
                        let (dst, port) = if a[4] != 0 {
                            Self::inet_key(&Self::sock_key(&mut p.mem, a[4], a[5])?)?
                        } else {
                            self.socks[si].udp_peer.ok_or(EDESTADDRREQ)?
                        };
                        let data = p.mem.read_vec(a[1], a[2].min(1 << 20) as usize)?;
                        let Some(net) = self.stack_mut() else { return err(100) };
                        net.udp_send(h, IpAddr::V4(dst), port, &data).map_err(|_| 101)?;
                        return Ok(Sys::Ret(data.len() as i64));
                    }
                    let Some(net) = self.stack_mut() else { return err(100) };
                    let Some((from, port, data)) = net.udp_recv(h) else {
                        if f.borrow().flags & 0o4000 != 0 { return err(EAGAIN); }
                        return Ok(self.block(tid, Wait::Sock(si), nr, a, None, true));
                    };
                    let n = data.len().min(a[2] as usize);
                    p.mem.write(a[1], &data[..n])?;
                    if nr == 45 && a[4] != 0 {
                        if let IpAddr::V4(ip) = from {
                            let key = format!("inet:{}.{}.{}.{}:{}", ip.octets()[0], ip.octets()[1], ip.octets()[2], ip.octets()[3], port);
                            Self::put_sockaddr(&mut p.mem, &key, a[4], a[5])?;
                        }
                    }
                    return Ok(Sys::Ret(n as i64));
                }
                if nr == 44 { self.do_write(p, tid, nr, a, &f, a[1], a[2], None) } else { self.do_read(p, tid, nr, a, &f, a[1], a[2], None) }
            }
            48 => {
                let (i, _) = sid(self, p, a[0])?;
                if let Some(h) = self.socks[i].tcp {
                    if a[1] != 0 {
                        if let Some(net) = self.stack_mut() {
                            let _ = net.tcp_close(h);
                        }
                    }
                    return Ok(Sys::Ret(0));
                }
                if let Some(pe) = self.socks[i].peer {
                    self.socks[pe].peer_closed = true;
                    self.wake_where(|t| matches!(t.state, TState::Blocked { wait: Wait::Sock(q), .. } if q == pe));
                }
                Ok(Sys::Ret(0))
            }
            51 | 52 => {
                let (i, _) = sid(self, p, a[0])?;
                if let Some(k) = self.net_sock_key(i, nr == 52) {
                    Self::put_sockaddr(&mut p.mem, &k, a[1], a[2])?;
                    return Ok(Sys::Ret(0));
                }
                if nr == 52 && (self.socks[i].tcp.is_some() || self.socks[i].datagram) {
                    return err(ENOTCONN);
                }
                let k = if nr == 51 { self.socks[i].key.clone() } else { self.socks[i].peer.and_then(|pe| self.socks[pe].key.clone()) };
                match k {
                    Some(k) => Self::put_sockaddr(&mut p.mem, &k, a[1], a[2])?,
                    None if nr == 52 => return err(ENOTCONN),
                    None => {}
                }
                Ok(Sys::Ret(0))
            }
            54 => Ok(Sys::Ret(0)),
            55 => {
                // getsockopt(fd, level, name, optval, optlen)
                let (i, _) = sid(self, p, a[0])?;
                if a[3] == 0 || a[4] == 0 {
                    return Ok(Sys::Ret(0));
                }
                let inet = self.socks[i].tcp.is_some() || self.socks[i].udp.is_some() || self.socks[i].key.as_deref().is_some_and(|k| !k.starts_with("unix:"));
                let mut out: Vec<u8> = match (a[1], a[2]) {
                    (1, 4) => {
                        // SO_ERROR: the outcome of a non-blocking connect
                        let v = self.socks[i].tcp.map_or(0, |h| match self.stack_mut() {
                            Some(net) if net.tcp_failure(h).is_some() || net.tcp_state(h) == Some(State::Closed) => ECONNREFUSED as u32,
                            _ => 0,
                        });
                        v.to_ne_bytes().to_vec()
                    }
                    (1, 3) => (if self.socks[i].datagram { 2u32 } else { 1 }).to_ne_bytes().to_vec(), // SO_TYPE
                    (1, 7) | (1, 8) => 212_992u32.to_ne_bytes().to_vec(),                               // SO_SNDBUF / SO_RCVBUF
                    (1, 30) => (self.socks[i].listening as u32).to_ne_bytes().to_vec(),                 // SO_ACCEPTCONN
                    (1, 39) => (if inet { 2u32 } else { 1 }).to_ne_bytes().to_vec(),                    // SO_DOMAIN
                    (1, 17) => {
                        // SO_PEERCRED: struct ucred { pid, uid, gid } (every process here runs as root)
                        let mut c = p.pid.to_ne_bytes().to_vec();
                        c.extend_from_slice(&[0; 8]);
                        c
                    }
                    _ => 0u32.to_ne_bytes().to_vec(),
                };
                let cap = p.mem.read_u32(a[4])? as usize;
                out.truncate(cap);
                p.mem.write(a[3], &out)?;
                p.mem.write_u32(a[4], out.len() as u32)?;
                Ok(Sys::Ret(0))
            }
            _ => err(ENOSYS),
        }
    }

    /// Write file-backed `MAP_SHARED` pages overlapping [addr, addr+len) back to their files
    /// (never extends a file: bytes past its current size are dropped, as the kernel does).
    fn sync_maps(&mut self, p: &mut Process, addr: u64, len: u64) {
        // A mapping replaced by another one (MAP_FIXED over it) is gone without munmap: forget it, or its
        // address's new contents would be written into the file.
        let mem = &p.mem;
        p.fmaps.retain(|(start, l, path, _)| mem.maps_file_shared(*start, *l, path));
        let end = addr.saturating_add(len);
        let maps: Vec<(u64, u64, String, u64)> = p.fmaps.iter().filter(|m| m.0 < end && m.0 + m.1 > addr).cloned().collect();
        for (start, l, path, off) in maps {
            let Ok(st) = self.fs.lstat(&path) else { continue };
            let n = l.min(st.size.saturating_sub(off));
            if n == 0 || !p.mem.may_write(start) {
                continue;
            }
            if let Ok(data) = p.mem.read_vec(start, n as usize) {
                let _ = self.fs.write(&path, off, &data);
            }
        }
    }

    fn sys_exit(&mut self, p: &mut Process, tid: Pid, code: i32, group: bool) -> Result<Sys, i64> {
        if group || p.threads.len() == 1 {
            self.sync_maps(p, 0, u64::MAX);
        }
        let status = (code & 0xff) << 8;
        if group || p.threads.len() == 1 {
            // exit_process re-inserts the zombie; take our own copy out of the way.
            let mut dead = core::mem::replace(p, Process { pid: p.pid, ppid: p.ppid, mem: UserMem::new(), fds: BTreeMap::new(), cwd: String::new(), exe: String::new(), argv: vec![], acts: vec![], threads: vec![], exit: None, umask: 0, fmaps: Vec::new(), nofile: rlimit(7), mnt_ns: self.root_ns.clone(), userns: false, hostname: "loos".into(), child_pid_ns: self.root_pid_ns.clone(), local_pid: p.pid, local_ppid: 0, uid: crate::fs::USER_ID, gid: crate::fs::USER_ID, uid_map: Vec::new(), gid_map: Vec::new(), cpu_ns: 0, gpu_ns: 0, io_read: 0, io_write: 0 });
            let pid = dead.pid;
            dead.exit = None;
            self.procs.insert(pid, dead);
            self.exit_process(pid, status);
            return Ok(Sys::ProcessExit(status));
        }
        let th = self.threads.remove(&tid).ok_or(ESRCH)?;
        p.threads.retain(|&t| t != tid);
        self.futex_sets.retain(|_, (t, _)| *t != tid);
        self.ntsync_waits.retain(|_, w| w.tid != tid);
        if th.clear_tid != 0 && p.mem.write_u32(th.clear_tid, 0).is_ok() {
            self.futex_wake(p.pid, th.clear_tid, 1);
        }
        Ok(Sys::ThreadExit)
    }

    fn sys_wait4(&mut self, p: &mut Process, tid: Pid, nr: u64, a: [u64; 6]) -> Result<Sys, i64> {
        let want = a[0] as i32;
        let kids: Vec<(Pid, Option<i32>)> = self.procs.values().filter(|c| c.ppid == p.pid && (want <= 0 || c.pid == want as u32)).map(|c| (c.pid, c.exit)).collect();
        if kids.is_empty() {
            return err(ECHILD);
        }
        if let Some((pid, Some(st))) = kids.iter().find(|k| k.1.is_some()).copied() {
            if a[1] != 0 {
                p.mem.write_u32(a[1], st as u32)?;
            }
            self.procs.remove(&pid);
            return Ok(Sys::Ret(pid as i64));
        }
        if a[2] & 1 != 0 {
            return Ok(Sys::Ret(0));
        }
        Ok(self.block(tid, Wait::Child, nr, a, None, true))
    }

    /// waitid(idtype, id, siginfo, options): P_ALL / P_PID, WEXITED with WNOHANG / WNOWAIT.
    fn sys_waitid(&mut self, p: &mut Process, tid: Pid, nr: u64, a: [u64; 6]) -> Result<Sys, i64> {
        let (idtype, id, info, opts) = (a[0], a[1] as u32, a[2], a[3]);
        if opts & 4 == 0 || idtype > 1 {
            return err(EINVAL);
        }
        let kids: Vec<(Pid, Option<i32>)> = self.procs.values().filter(|c| c.ppid == p.pid && (idtype == 0 || c.pid == id)).map(|c| (c.pid, c.exit)).collect();
        if kids.is_empty() {
            return err(ECHILD);
        }
        let mut si = [0u8; 128];
        if let Some((pid, Some(st))) = kids.iter().find(|k| k.1.is_some()).copied() {
            let (code, status) = if st & 0x7f == 0 { (1u32, (st >> 8) & 0xff) } else { (2, st & 0x7f) };
            si[0..4].copy_from_slice(&17u32.to_le_bytes());
            si[8..12].copy_from_slice(&code.to_le_bytes());
            si[16..20].copy_from_slice(&pid.to_le_bytes());
            si[24..28].copy_from_slice(&(status as u32).to_le_bytes());
            if info != 0 {
                p.mem.write(info, &si)?;
            }
            if opts & 0x0100_0000 == 0 {
                self.procs.remove(&pid);
            }
            return Ok(Sys::Ret(0));
        }
        if opts & 1 != 0 {
            if info != 0 {
                p.mem.write(info, &si)?;
            }
            return Ok(Sys::Ret(0));
        }
        Ok(self.block(tid, Wait::Child, nr, a, None, true))
    }

    /// Futex identity. Private futexes (`FUTEX_PRIVATE_FLAG`) are per address space; a shared one
    /// in a `MAP_SHARED` mapping is the memory word itself, whichever process maps it where
    /// (process-shared semaphores and mutexes between e.g. Firefox's processes).
    fn futex_key(p: &UserMem, op: u32, addr: u64, pid: Pid) -> (Pid, u64) {
        if op & 128 == 0 {
            if let Some((buf, off, _)) = p.shared_at(addr) {
                let id = Rc::as_ptr(&buf) as usize as u64;
                return (SHARED_FUTEX | (id >> 4) as Pid, (off as u64) + (addr & (PAGE - 1)));
            }
        }
        (pid, addr)
    }

    /// `/dev/ntsync`: object creation on the device fd, object ioctls on child fds, and multi-object waits.
    /// Minimal DRM node ioctls (`/dev/dri/card0`, `/dev/dri/renderD128`): enough for
    /// libdrm/Mesa loader probing to identify a device and select its software drivers
    /// (llvmpipe for GL/EGL, lavapipe for Vulkan), which then render through the
    /// Wayland wl_shm presentation path. Buffer/GEM/modeset ioctls fail with ENODEV,
    /// which is the answer Mesa already handles by falling back to software paths.
    fn dri_ioctl(&mut self, p: &mut Process, req: u64, arg: u64) -> Result<Sys, i64> {
        // DRM ioctl encoding: type 'd' (0x64) in bits 8..16, nr in bits 0..8.
        if (req >> 8) as u8 != b'd' {
            return err(ENOTTY);
        }
        let nr = (req & 0xff) as u32;
        let w32 = |p: &mut Process, off: u64, v: u32| -> Result<(), i64> { p.mem.write_u32(arg + off, v) };
        match nr {
            0x00 => {
                // DRM_IOCTL_VERSION: struct drm_version {i32 major, minor, patch;
                // u32 name_len; char *name; u32 desc_len; char *desc; u32 date_len; char *date}
                w32(p, 0, 2)?;
                w32(p, 4, 4)?;
                w32(p, 8, 0)?;
                let put_str = |p: &mut Process, len_off: u64, ptr_off: u64, s: &[u8]| -> Result<(), i64> {
                    let buf_len = p.mem.read_u32(arg + len_off).unwrap_or(0) as usize;
                    let ptr = p.mem.read_u64(arg + ptr_off).unwrap_or(0);
                    let n = buf_len.min(s.len());
                    if ptr != 0 && n > 0 {
                        p.mem.write(ptr, &s[..n])?;
                    }
                    p.mem.write_u32(arg + len_off, n as u32)
                };
                put_str(p, 12, 16, b"LoOS")?;
                put_str(p, 24, 32, b"LoOS software DRM device")?;
                put_str(p, 40, 48, b"20261214")?;
                Ok(Sys::Ret(0))
            }
            0x07 => {
                // DRM_IOCTL_GET_MAGIC
                p.mem.write_u32(arg, 1)?;
                Ok(Sys::Ret(0))
            }
            0x0c => {
                // DRM_IOCTL_GET_CAP: {u64 capability; u64 value}
                let cap = p.mem.read_u64(arg).unwrap_or(0);
                let value = if cap == 0x6 { 1 } else { 0 };
                p.mem.write_u64(arg + 8, value)?;
                Ok(Sys::Ret(0))
            }
            0x11 | 0x1e | 0x1f => Ok(Sys::Ret(0)), // AUTH_MAGIC / SET_MASTER / DROP_MASTER
            _ => err(ENODEV),
        }
    }

    fn ntsync_ioctl(&mut self, p: &mut Process, tid: Pid, nr: u64, a: [u64; 6], obj: Option<u32>) -> Result<Sys, i64> {
        match obj {
            None => match a[1] {
                ntsync::CREATE_SEM => {
                    let (count, max) = (p.mem.read_u32(a[2])?, p.mem.read_u32(a[2] + 4)?);
                    let id = self.ntsync.create_sem(count, max)?;
                    self.ntsync_fd(p, id)
                }
                ntsync::CREATE_MUTEX => {
                    let (owner, count) = (p.mem.read_u32(a[2])?, p.mem.read_u32(a[2] + 4)?);
                    let id = self.ntsync.create_mutex(owner, count)?;
                    self.ntsync_fd(p, id)
                }
                ntsync::CREATE_EVENT => {
                    let (manual, signaled) = (p.mem.read_u32(a[2])?, p.mem.read_u32(a[2] + 4)?);
                    let id = self.ntsync.create_event(manual != 0, signaled != 0);
                    self.ntsync_fd(p, id)
                }
                ntsync::WAIT_ANY | ntsync::WAIT_ALL => self.ntsync_wait(p, tid, nr, a, a[1] == ntsync::WAIT_ALL),
                _ => err(ENOTTY),
            },
            Some(id) => match a[1] {
                ntsync::SEM_RELEASE => {
                    let count = p.mem.read_u32(a[2])?;
                    let prev = self.ntsync.sem_release(id, count)?;
                    p.mem.write_u32(a[2], prev)?;
                    self.ntsync_wake(p);
                    Ok(Sys::Ret(0))
                }
                ntsync::SEM_READ => {
                    let (count, max) = self.ntsync.sem_read(id).ok_or(EINVAL)?;
                    p.mem.write_u32(a[2], count)?;
                    p.mem.write_u32(a[2] + 4, max)?;
                    Ok(Sys::Ret(0))
                }
                ntsync::MUTEX_UNLOCK => {
                    let owner = p.mem.read_u32(a[2])?;
                    let prev = self.ntsync.mutex_unlock(id, owner)?;
                    p.mem.write_u32(a[2] + 4, prev)?;
                    self.ntsync_wake(p);
                    Ok(Sys::Ret(0))
                }
                ntsync::MUTEX_KILL => {
                    let owner = p.mem.read_u32(a[2])?;
                    self.ntsync.mutex_kill(id, owner)?;
                    self.ntsync_wake(p);
                    Ok(Sys::Ret(0))
                }
                ntsync::MUTEX_READ => {
                    let (owner, count, dead) = self.ntsync.mutex_read(id).ok_or(EINVAL)?;
                    p.mem.write_u32(a[2], owner)?;
                    p.mem.write_u32(a[2] + 4, count)?;
                    if dead { Ok(Sys::Ret(-EOWNERDEAD)) } else { Ok(Sys::Ret(0)) }
                }
                ntsync::EVENT_SET | ntsync::EVENT_PULSE | ntsync::EVENT_RESET => {
                    let prev = match a[1] {
                        ntsync::EVENT_SET => self.ntsync.event_set(id),
                        ntsync::EVENT_PULSE => self.ntsync.event_pulse(id),
                        _ => self.ntsync.event_reset(id),
                    }
                    .ok_or(EINVAL)?;
                    if a[1] != ntsync::EVENT_RESET {
                        self.ntsync_wake(p);
                    }
                    if a[1] == ntsync::EVENT_PULSE {
                        self.ntsync.event_pulse_finish(id);
                    }
                    p.mem.write_u32(a[2], prev)?;
                    Ok(Sys::Ret(0))
                }
                ntsync::EVENT_READ => {
                    let (manual, signaled) = self.ntsync.event_read(id).ok_or(EINVAL)?;
                    p.mem.write_u32(a[2], manual)?;
                    p.mem.write_u32(a[2] + 4, signaled)?;
                    Ok(Sys::Ret(0))
                }
                _ => err(ENOTTY),
            },
        }
    }

    /// Make a process descriptor for a freshly created ntsync object.
    fn ntsync_fd(&mut self, p: &mut Process, id: u32) -> Result<Sys, i64> {
        if self.ntsync.len() == 1 {
            self.diag += "lin: ntsync: Wine created NT objects (kernel fast sync)\n";
        }
        let fd = self.alloc_fd(p, 0)?;
        p.fds.insert(fd, FdEnt { file: self.new_fd(FKind::NtSyncObj(id), 2), cloexec: true });
        Ok(Sys::Ret(fd as i64))
    }

    /// Try to complete `ids` (plus an optional alert event) for `owner`; `Some((index, abandoned))`.
    fn ntsync_attempt(&mut self, ids: &[u32], alert: Option<u32>, all: bool, owner: u32) -> Option<(usize, bool)> {
        if all {
            if let Some((_, dead)) = self.ntsync.acquire_all(ids, owner) {
                return Some((0, dead));
            }
            if let Some(a) = alert {
                if let Some((_, dead)) = self.ntsync.acquire_any(&[a], owner) {
                    return Some((ids.len(), dead));
                }
            }
            None
        } else {
            let mut wait = ids.to_vec();
            if let Some(a) = alert {
                wait.push(a);
            }
            self.ntsync.acquire_any(&wait, owner)
        }
    }

    /// `NTSYNC_IOC_WAIT_ANY` / `WAIT_ALL`.
    fn ntsync_wait(&mut self, p: &mut Process, tid: Pid, nr: u64, a: [u64; 6], all: bool) -> Result<Sys, i64> {
        let ap = a[2];
        let timeout = p.mem.read_u64(ap)?;
        let objs = p.mem.read_u64(ap + 8)?;
        let count = p.mem.read_u32(ap + 16)?;
        let flags = p.mem.read_u32(ap + 24)?;
        let owner = p.mem.read_u32(ap + 28)?;
        let alert_fd = p.mem.read_u32(ap + 32)?;
        let pad = p.mem.read_u32(ap + 36)?;
        if pad != 0 || flags & !ntsync::WAIT_REALTIME != 0 || count > ntsync::MAX_WAIT || owner == 0 {
            return err(EINVAL);
        }
        if all && count == 0 {
            p.mem.write_u32(ap + 20, 0)?;
            return Ok(Sys::Ret(0));
        }
        let mut ids = Vec::with_capacity(count as usize);
        for i in 0..count {
            let fd = p.mem.read_u32(objs + i as u64 * 4)? as i32;
            let f = self.fd(p, fd)?;
            let id = match &f.borrow().kind {
                FKind::NtSyncObj(id) => *id,
                _ => return err(EINVAL),
            };
            if all && ids.contains(&id) {
                return err(EINVAL); // WAIT_ALL requires distinct objects
            }
            ids.push(id);
        }
        let alert = if alert_fd != 0 {
            let f = self.fd(p, alert_fd as i32)?;
            let id = {
                let b = f.borrow();
                match &b.kind {
                    FKind::NtSyncObj(id) => *id,
                    _ => return err(EINVAL),
                }
            };
            Some(id)
        } else {
            None
        };
        if let Some((index, dead)) = self.ntsync_attempt(&ids, alert, all, owner) {
            p.mem.write_u32(ap + 20, index as u32)?;
            return Ok(Sys::Ret(if dead { -EOWNERDEAD } else { 0 }));
        }
        // Wine passes an absolute CLOCK_MONOTONIC value, or an absolute CLOCK_REALTIME one with the flag.
        let deadline = if timeout == u64::MAX {
            None
        } else if flags & ntsync::WAIT_REALTIME != 0 {
            Some(timeout.saturating_sub(self.epoch_base_s.saturating_mul(1_000_000_000)))
        } else {
            Some(timeout)
        };
        let id = self.next_ntsync_wait;
        self.next_ntsync_wait = self.next_ntsync_wait.wrapping_add(1).max(1);
        self.ntsync_waits.insert(id, NtWait { tid, args: ap, ids, alert, all, owner });
        Ok(self.block(tid, Wait::NtSync(id), nr, a, deadline, false))
    }

    /// A synchronization object changed: complete every waiter that can now proceed.
    fn ntsync_wake(&mut self, p: &mut Process) {
        let waits: Vec<u64> = self.ntsync_waits.keys().copied().collect();
        for wid in waits {
            let Some(w) = self.ntsync_waits.get(&wid) else { continue };
            let (tid, args, ids, alert, all, owner) = (w.tid, w.args, w.ids.clone(), w.alert, w.all, w.owner);
            let Some((index, dead)) = self.ntsync_attempt(&ids, alert, all, owner) else { continue };
            self.ntsync_waits.remove(&wid);
            let pid = self.threads.get(&tid).map(|t| t.pid);
            let wrote = if pid == Some(p.pid) {
                p.mem.write_u32(args + 20, index as u32).is_ok()
            } else {
                pid.and_then(|pid| self.procs.get_mut(&pid)).is_some_and(|q| q.mem.write_u32(args + 20, index as u32).is_ok())
            };
            if let Some(t) = self.threads.get_mut(&tid) {
                t.state = TState::Runnable;
                t.regs.rax = if !wrote {
                    (-EFAULT) as u64
                } else if dead {
                    (-EOWNERDEAD) as u64
                } else {
                    0
                };
            }
        }
    }

    fn sys_futex(&mut self, p: &mut Process, tid: Pid, nr: u64, a: [u64; 6]) -> Result<Sys, i64> {
        let (uaddr, op, val) = (a[0], a[1] as u32, a[2] as u32);
        if uaddr % 4 != 0 {
            return err(EINVAL);
        }
        let key = Self::futex_key(&p.mem, op, uaddr, p.pid);
        match op & 127 {
            0 | 9 => {
                let cur = p.mem.read_u32(uaddr)?;
                if cur != val {
                    return err(EAGAIN);
                }
                let deadline = if a[3] == 0 {
                    None
                } else {
                    let ns = Self::timespec(&mut p.mem, a[3])?;
                    Some(if op & 127 == 9 { ns.saturating_sub(if op & 256 != 0 { self.epoch_base_s * 1_000_000_000 } else { 0 }) } else { self.now_ns.saturating_add(ns) })
                };
                Ok(self.block(tid, Wait::Futex(key.0, key.1), nr, a, deadline, false))
            }
            1 | 10 => Ok(Sys::Ret(self.futex_wake(key.0, key.1, val as usize) as i64)),
            3 | 4 => {
                let (uaddr2, nreq) = (a[4], a[3] as usize);
                if op & 127 == 4 && p.mem.read_u32(uaddr)? != a[5] as u32 {
                    return err(EAGAIN);
                }
                let woken = self.futex_wake(key.0, key.1, val as usize);
                let key2 = Self::futex_key(&p.mem, op, uaddr2, p.pid);
                let mut moved = 0;
                let ids: Vec<Pid> = self.threads.values().filter(|t| matches!(t.state, TState::Blocked { wait: Wait::Futex(pp, ad), .. } if (pp, ad) == key)).map(|t| t.tid).collect();
                for t in ids.into_iter().take(nreq) {
                    if let TState::Blocked { wait, .. } = &mut self.threads.get_mut(&t).unwrap().state {
                        *wait = Wait::Futex(key2.0, key2.1);
                        moved += 1;
                    }
                }
                Ok(Sys::Ret((woken + moved) as i64))
            }
            5 => {
                // FUTEX_WAKE_OP: *uaddr2 op= arg; wake val at uaddr; if cmp wake val2 at uaddr2
                let enc = a[5] as u32;
                let (opc, cmp, oparg, cmparg) = (enc >> 28 & 7, enc >> 24 & 15, (enc >> 12 & 0xfff) as u32, (enc & 0xfff) as u32);
                let oparg = if enc >> 28 & 8 != 0 { 1u32 << (oparg & 31) } else { oparg };
                let old = p.mem.read_u32(a[4])?;
                let new = match opc {
                    0 => oparg,
                    1 => old.wrapping_add(oparg),
                    2 => old | oparg,
                    3 => old & !oparg,
                    4 => old ^ oparg,
                    _ => return err(ENOSYS),
                };
                p.mem.write_u32(a[4], new)?;
                let mut n = self.futex_wake(key.0, key.1, val as usize);
                let hit = match cmp {
                    0 => old == cmparg,
                    1 => old != cmparg,
                    2 => (old as i32) < cmparg as i32,
                    3 => old as i32 <= cmparg as i32,
                    4 => old as i32 > cmparg as i32,
                    5 => old as i32 >= cmparg as i32,
                    _ => false,
                };
                if hit {
                    let key2 = Self::futex_key(&p.mem, op, a[4], p.pid);
                    n += self.futex_wake(key2.0, key2.1, a[3] as usize);
                }
                Ok(Sys::Ret(n as i64))
            }
            _ => err(ENOSYS),
        }
    }

    /// `futex_waitv`: block until one of up to 128 futex words is woken (Wine/Proton's fast sync path).
    fn sys_futex_waitv(&mut self, p: &mut Process, tid: Pid, nr: u64, a: [u64; 6]) -> Result<Sys, i64> {
        let (list, count, flags, timeout, clockid) = (a[0], a[1], a[2], a[3], a[4]);
        if count == 0 || count > 128 || flags != 0 || clockid > 1 {
            return err(EINVAL);
        }
        let mut keys = Vec::new();
        for i in 0..count {
            let e = list + i * 24;
            let val = p.mem.read_u64(e)?;
            let uaddr = p.mem.read_u64(e + 8)?;
            let wflags = p.mem.read_u32(e + 16)?;
            let reserved = p.mem.read_u32(e + 20)?;
            // FUTEX2 flags carry the word size (bits 0..1) and FUTEX2_PRIVATE (0x80). Only 32-bit words
            // and no FUTEX2_NUMA are modelled; unknown/reserved bits are rejected as Linux does.
            let size = wflags & 0x03;
            if reserved != 0 || uaddr % 4 != 0 || wflags & !(0x80 | 0x03) != 0 || (size != 0 && size != 2) {
                return err(EINVAL);
            }
            if p.mem.read_u32(uaddr)? as u64 != val & 0xffff_ffff {
                return err(EAGAIN);
            }
            keys.push(Self::futex_key(&p.mem, wflags & 0x80, uaddr, p.pid));
        }
        let deadline = if timeout == 0 {
            None
        } else {
            let ns = Self::timespec(&mut p.mem, timeout)?;
            Some(if clockid == 0 { ns.saturating_sub(self.epoch_base_s * 1_000_000_000) } else { self.now_ns.saturating_add(ns) })
        };
        let id = self.next_futex_set;
        self.next_futex_set = self.next_futex_set.wrapping_add(1).max(1);
        self.futex_sets.insert(id, (tid, keys));
        Ok(self.block(tid, Wait::FutexSet(id), nr, a, deadline, false))
    }

    /// `clone3`: the extensible clone. The common glibc/Wine thread path maps exactly onto [`Self::sys_clone`].
    fn sys_unshare(&mut self, p: &mut Process, flags: u64) -> Result<Sys, i64> {
        const NEWNS: u64 = 0x2_0000;
        const NEWUSER: u64 = 0x1000_0000;
        const NEWUTS: u64 = 0x0400_0000;
        const NEWIPC: u64 = 0x0800_0000;
        const NEWPID: u64 = 0x2000_0000;
        if flags & !(NEWNS | NEWUSER | NEWUTS | NEWIPC | NEWPID) != 0 {
            return err(EINVAL);
        }
        if flags & NEWNS != 0 {
            let copy = (*p.mnt_ns.borrow()).clone();
            let ns = Rc::new(RefCell::new(copy));
            self.ns_reg.insert(Rc::as_ptr(&ns) as usize, ns.clone());
            p.mnt_ns = ns;
        }
        if flags & NEWPID != 0 {
            // Linux applies a new PID namespace to the caller's *children*: the caller keeps
            // its pid, and the next child is PID 1 in the new namespace.
            let ns = Rc::new(RefCell::new(PidNs::default()));
            self.pid_ns_reg.insert(Rc::as_ptr(&ns) as usize, ns.clone());
            p.child_pid_ns = ns;
        }
        if flags & NEWUSER != 0 {
            // bwrap writes uid_map/gid_map; getuid/getgid then report 0 inside the namespace.
            p.userns = true;
            p.uid = 0;
            p.gid = 0;
        }
        Ok(Sys::Ret(0))
    }

    fn sys_mount(&mut self, p: &mut Process, a: [u64; 6]) -> Result<Sys, i64> {
        const MS_RDONLY: u64 = 1;
        const MS_REMOUNT: u64 = 0x20;
        const MS_BIND: u64 = 0x1000;
        const MS_REC: u64 = 0x4000;
        let target = p.mem.read_cstr(a[1], 4096)?;
        let fstype = p.mem.read_cstr(a[2], 256)?;
        let flags = a[3];
        let source = if a[0] == 0 { String::new() } else { p.mem.read_cstr(a[0], 4096)? };
        if flags & MS_REMOUNT != 0 {
            return Ok(Sys::Ret(0));
        }
        let target_ns = normalize(&p.cwd, &target);
        if flags & MS_BIND != 0 || fstype.is_empty() || fstype == "none" {
            if source.is_empty() {
                return err(EINVAL);
            }
            // mount(2) follows a symlink named as the source.
            let src = self.path_for(p, AT_FDCWD, &source, true)?;
            let st = self.fs.lstat(&src)?;
            if flags & MS_REC == 0 && st.kind == Kind::Symlink {
                return err(EINVAL);
            }
            p.mnt_ns.borrow_mut().set(&target_ns, &src, "bind", flags);
            return Ok(Sys::Ret(0));
        }
        match fstype.as_str() {
            "tmpfs" => {
                let stage = {
                    let mut ns = p.mnt_ns.borrow_mut();
                    let n = ns.next_stage;
                    ns.next_stage += 1;
                    format!("/run/loos-mnt/{n}")
                };
                let _ = self.fs.mkdir("/run/loos-mnt", 0o755);
                self.fs.mkdir(&stage, 0o755)?;
                if self.fs.lstat(&target_ns).is_err() {
                    self.fs.mkdir(&target_ns, 0o755)?;
                }
                p.mnt_ns.borrow_mut().set(&target_ns, &stage, "tmpfs", flags | MS_RDONLY & 0);
                Ok(Sys::Ret(0))
            }
            "proc" => {
                p.mnt_ns.borrow_mut().set(&target_ns, "/proc", "proc", flags);
                Ok(Sys::Ret(0))
            }
            "devtmpfs" | "dev" => {
                p.mnt_ns.borrow_mut().set(&target_ns, "/dev", "devtmpfs", flags);
                Ok(Sys::Ret(0))
            }
            "sysfs" => {
                p.mnt_ns.borrow_mut().set(&target_ns, "/sys", "sysfs", flags);
                Ok(Sys::Ret(0))
            }
            _ => err(ENOSYS),
        }
    }

    fn sys_umount2(&mut self, p: &mut Process, a: [u64; 6]) -> Result<Sys, i64> {
        let target = p.mem.read_cstr(a[0], 4096)?;
        let target = normalize(&p.cwd, &target);
        if p.mnt_ns.borrow_mut().remove(&target) {
            Ok(Sys::Ret(0))
        } else {
            err(EINVAL)
        }
    }

    fn sys_pivot_root(&mut self, p: &mut Process, a: [u64; 6]) -> Result<Sys, i64> {
        let new_root = p.mem.read_cstr(a[0], 4096)?;
        let put_old = p.mem.read_cstr(a[1], 4096)?;
        let new_root = self.path_for(p, AT_FDCWD, &new_root, true)?;
        self.fs.lstat(&new_root)?;
        let old_root = p.mnt_ns.borrow().translate("/");
        let put = normalize(&p.cwd, &put_old);
        let mut ns = p.mnt_ns.borrow_mut();
        ns.set("/", &new_root, "bind", 0);
        ns.set(&put, &old_root, "bind", 0);
        drop(ns);
        p.cwd = "/".into();
        Ok(Sys::Ret(0))
    }

    fn sys_setns(&mut self, p: &mut Process, a: [u64; 6]) -> Result<Sys, i64> {
        let f = self.fd(p, a[0] as i32)?;
        let (kind, id) = match &f.borrow().kind {
            FKind::Ns(k, id) => (*k, *id),
            _ => return err(EINVAL),
        };
        if a[1] != 0 && a[1] != kind.flag() {
            return err(EINVAL);
        }
        match kind {
            NsKind::Mnt => {
                let ns = self.ns_reg.get(&id).cloned().ok_or(EINVAL)?;
                p.mnt_ns = ns;
            }
            NsKind::Pid => {
                let ns = self.pid_ns_reg.get(&id).cloned().ok_or(EINVAL)?;
                // setns(CLONE_NEWPID) applies to the caller's next child, like unshare.
                p.child_pid_ns = ns;
            }
            NsKind::User => {
                p.userns = true;
                p.uid = 0;
                p.gid = 0;
            }
            // IPC/UTS switching is accepted once the corresponding namespace state exists.
            NsKind::Ipc | NsKind::Uts => {}
        }
        Ok(Sys::Ret(0))
    }

    fn sys_clone3(&mut self, p: &mut Process, tid: Pid, a: [u64; 6]) -> Result<Sys, i64> {
        let (base, size) = (a[0], a[1] as usize);
        if size < 64 {
            return err(EINVAL);
        }
        let flags = p.mem.read_u64(base)?;
        let _pidfd = p.mem.read_u64(base + 8)?;
        let child_tid = p.mem.read_u64(base + 16)?;
        let parent_tid = p.mem.read_u64(base + 24)?;
        let exit_signal = p.mem.read_u64(base + 32)?;
        let stack = p.mem.read_u64(base + 40)?;
        let stack_size = p.mem.read_u64(base + 48)?;
        let tls = p.mem.read_u64(base + 56)?;
        // set_tid (a PID namespace request) is not supported; neither is returning a pidfd yet.
        if size >= 72 && p.mem.read_u64(base + 64)? != 0 {
            return err(EINVAL);
        }
        if size >= 80 && p.mem.read_u64(base + 72)? != 0 {
            return err(EINVAL);
        }
        if flags & 0x1000 != 0 {
            return err(EINVAL); // CLONE_PIDFD: no pidfd descriptor yet
        }
        if flags & 0xff != 0 || exit_signal > 64 {
            return err(EINVAL); // clone3 keeps the exit signal out of the flag word
        }
        let sp = if stack == 0 { 0 } else { stack.checked_add(stack_size).ok_or(EINVAL)? };
        self.sys_clone(p, tid, [flags | exit_signal, sp, parent_tid, child_tid, tls, 0])
    }

    /// `sendfile`: regular file -> any writable file. The input offset only advances by what was written.
    fn sys_sendfile(&mut self, p: &mut Process, tid: Pid, nr: u64, a: [u64; 6]) -> Result<Sys, i64> {
        let out = self.fd(p, a[0] as i32)?;
        let inp = self.fd(p, a[1] as i32)?;
        let count = a[3].min(1 << 20) as usize;
        if count == 0 {
            return Ok(Sys::Ret(0));
        }
        let (path, fd_off) = {
            let f = inp.borrow();
            match &f.kind {
                FKind::Reg(path) => (path.clone(), f.off),
                _ => return err(EINVAL),
            }
        };
        let off = if a[2] != 0 { p.mem.read_u64(a[2])? } else { fd_off };
        let mut data = vec![0u8; count];
        let n = self.fs.read(&path, off, &mut data)?;
        if let Some(b) = self.page_cache.get(&path) {
            b.borrow().read_at(off as usize, &mut data[..n]);
        }
        if n == 0 {
            return Ok(Sys::Ret(0));
        }
        let r = self.write_bytes(p, tid, nr, a, &out, &data[..n], None)?;
        let Sys::Ret(w) = r else { return Ok(r) }; // blocked: nothing consumed, the syscall restarts
        if w > 0 {
            let next = off + w as u64;
            if a[2] != 0 {
                p.mem.write_u64(a[2], next)?;
            } else {
                inp.borrow_mut().off = next;
            }
        }
        Ok(Sys::Ret(w))
    }

    /// `copy_file_range`: regular file -> regular file, in kernel space.
    fn sys_copy_file_range(&mut self, p: &mut Process, _tid: Pid, _nr: u64, a: [u64; 6]) -> Result<Sys, i64> {
        if a[5] != 0 {
            return err(EINVAL);
        }
        let inp = self.fd(p, a[0] as i32)?;
        let out = self.fd(p, a[2] as i32)?;
        let count = a[4].min(1 << 20) as usize;
        let (spath, sfd_off) = {
            let f = inp.borrow();
            match &f.kind {
                FKind::Reg(path) => (path.clone(), f.off),
                _ => return err(EINVAL),
            }
        };
        let (dpath, dfd_off) = {
            let f = out.borrow();
            match &f.kind {
                FKind::Reg(path) => (path.clone(), f.off),
                _ => return err(EINVAL),
            }
        };
        let soff = if a[1] != 0 { p.mem.read_u64(a[1])? } else { sfd_off };
        let doff = if a[3] != 0 { p.mem.read_u64(a[3])? } else { dfd_off };
        if count == 0 {
            return Ok(Sys::Ret(0));
        }
        let mut data = vec![0u8; count];
        let n = self.fs.read(&spath, soff, &mut data)?;
        if let Some(b) = self.page_cache.get(&spath) {
            b.borrow().read_at(soff as usize, &mut data[..n]);
        }
        if n == 0 {
            return Ok(Sys::Ret(0));
        }
        let w = self.fs.write(&dpath, doff, &data[..n])?;
        if let Some(b) = self.page_cache.get(&dpath) {
            b.borrow_mut().write_at(doff as usize, &data[..w]);
        }
        if w > 0 {
            let (next_in, next_out) = (soff + w as u64, doff + w as u64);
            if a[1] != 0 {
                p.mem.write_u64(a[1], next_in)?;
            } else {
                inp.borrow_mut().off = next_in;
            }
            if a[3] != 0 {
                p.mem.write_u64(a[3], next_out)?;
            } else {
                out.borrow_mut().off = next_out;
            }
        }
        Ok(Sys::Ret(w as i64))
    }

    fn sys_clone(&mut self, p: &mut Process, tid: Pid, a: [u64; 6]) -> Result<Sys, i64> {
        let (flags, stack, ptid, ctid, tls) = (a[0], a[1], a[2], a[3], a[4]);
        let parent_regs = self.threads[&tid].regs;
        let mut regs = parent_regs;
        regs.rax = 0;
        if stack != 0 {
            regs.rsp = stack;
        }
        if flags & 0x8_0000 != 0 {
            regs.fs_base = tls;
        }
        let new = self.alloc_id();
        let mask = self.threads[&tid].sigmask;
        let parent_fx = self.threads[&tid].fx.clone(); // children start with the parent's FPU state
        if flags & 0x1_0000 != 0 {
            // thread: needs VM|SIGHAND|FS|FILES semantics
            if flags & 0x100 == 0 || flags & 0x800 == 0 {
                return err(EINVAL);
            }
            if p.threads.len() >= 512 {
                return err(EAGAIN);
            }
            if flags & 0x10_0000 != 0 {
                p.mem.write_u32(ptid, new)?;
            }
            if flags & 0x100_0000 != 0 {
                p.mem.write_u32(ctid, new)?;
            }
            let clear = if flags & 0x20_0000 != 0 { ctid } else { 0 };
            p.threads.push(new);
            self.threads.insert(new, Thread { tid: new, pid: p.pid, regs, state: TState::Runnable, sigmask: mask, pending: 0, altstack: (0, 0), clear_tid: clear, robust: 0, resume_deadline: None, fx: parent_fx.clone(), fault: None, name: String::new(), recent: Default::default() });
            return Ok(Sys::Ret(new as i64));
        }
        // fork / vfork / CLONE_VM|CLONE_VFORK (posix_spawn): copy semantics
        if self.procs.len() >= 4096 {
            return err(EAGAIN);
        }
        let vm_shared = flags & 0x100 != 0;
        let mut child = p.clone();
        child.mem = if vm_shared { p.mem.share_all() } else { p.mem.fork() };
        child.pid = new;
        child.ppid = p.pid;
        child.threads = vec![new];
        child.exit = None;
        // CLONE_NEWPID gives the child a fresh namespace where it is PID 1; otherwise it
        // inherits the parent's child namespace and the next local pid.
        if flags & 0x2000_0000 != 0 {
            let ns = Rc::new(RefCell::new(PidNs::default()));
            self.pid_ns_reg.insert(Rc::as_ptr(&ns) as usize, ns.clone());
            child.child_pid_ns = ns;
            child.local_pid = 1;
            child.local_ppid = 0;
        } else if Rc::ptr_eq(&p.child_pid_ns, &self.root_pid_ns) {
            // The root namespace is the one clone() answers in: getpid() in the child must equal
            // the pid the parent got back (Firefox's IPC aborts in SetOtherPid otherwise).
            child.child_pid_ns = self.root_pid_ns.clone();
            child.local_pid = new;
            child.local_ppid = p.pid;
        } else {
            let ns = p.child_pid_ns.clone();
            let local = ns.borrow_mut().alloc();
            child.child_pid_ns = ns;
            child.local_pid = local;
            child.local_ppid = if local == 1 { 0 } else { p.local_pid };
        }
        if flags & 0x2_0000 != 0 {
            // CLONE_NEWNS: a private copy of the parent's mount table.
            let ns = Rc::new(RefCell::new((*p.mnt_ns.borrow()).clone()));
            self.ns_reg.insert(Rc::as_ptr(&ns) as usize, ns.clone());
            child.mnt_ns = ns;
        }
        for f in child.fds.values() {
            let _ = f; // shared open-file descriptions: Rc clone already bumped refs
        }
        if flags & 0x10_0000 != 0 {
            p.mem.write_u32(ptid, new)?;
            child.mem.write_u32(ptid, new).ok();
        }
        if flags & 0x100_0000 != 0 {
            child.mem.write_u32(ctid, new).ok();
        }
        let clear = if flags & 0x20_0000 != 0 { ctid } else { 0 };
        self.procs.insert(new, child);
        self.threads.insert(new, Thread { tid: new, pid: new, regs, state: TState::Runnable, sigmask: mask, pending: 0, altstack: (0, 0), clear_tid: clear, robust: 0, resume_deadline: None, fx: parent_fx.clone(), fault: None, name: String::new(), recent: Default::default() });
        if flags & 0x4000 != 0 {
            return Ok(self.block(tid, Wait::VFork(new), 0, a, None, false));
        }
        Ok(Sys::Ret(new as i64))
    }

    fn sys_execve(&mut self, p: &mut Process, tid: Pid, a: [u64; 6]) -> Result<Sys, i64> {
        let path = p.mem.read_cstr(a[0], 4096)?;
        let argv = Self::read_strv(&mut p.mem, a[1])?;
        let envp = Self::read_strv(&mut p.mem, a[2])?;
        let abs = match path.as_str() {
            // Chromium relaunches itself for every helper process.
            "/proc/self/exe" => p.exe.clone(),
            _ => self.path_for(p, AT_FDCWD, &path, true)?,
        };
        let st = self.fs.lstat(&abs)?;
        if st.kind != Kind::File {
            return err(EACCES);
        }
        if st.mode & 0o111 == 0 {
            return err(EACCES);
        }
        let argv = if argv.is_empty() { vec![path.clone()] } else { argv };
        let mut head = [0u8; 4];
        if self.fs.read(&abs, 0, &mut head).is_ok_and(|n| n == 4) && is_macho(&head) {
            self.foreign_exec = Some(ForeignExec { tid, path: abs, argv, envp });
            return Ok(Sys::ExecForeign);
        }
        let mut mem = UserMem::new();
        let seed = self.rand_u64();
        // The program's interpreter is looked up where the program sees it.
        let ns = p.mnt_ns.borrow().clone();
        let l = loader::load(&mut crate::mountns::NsFs { fs: &mut self.fs, ns: &ns }, &mut mem, &abs, &argv, &envp, seed)?;
        let regs = Regs { rip: l.entry, rsp: l.sp, rflags: 0x202, ..Regs::default() };
        self.exec_commit(p, tid, mem, regs, l.exe, l.argv)?;
        Ok(Sys::Exec)
    }

    /// Replace the image of `tid`'s process with `mem`, starting at `regs` (the second half of an
    /// `execve`, also used by other loaders for [`Sys::ExecForeign`]).
    pub fn exec_image(&mut self, tid: Pid, mem: UserMem, regs: Regs, exe: String, argv: Vec<String>) -> Result<(), i64> {
        let pid = self.threads.get(&tid).ok_or(ESRCH)?.pid;
        let mut p = self.procs.remove(&pid).ok_or(ESRCH)?;
        let r = self.exec_commit(&mut p, tid, mem, regs, exe, argv);
        self.procs.insert(pid, p);
        r
    }

    fn exec_commit(&mut self, p: &mut Process, tid: Pid, mut mem: UserMem, regs: Regs, exe: String, argv: Vec<String>) -> Result<(), i64> {
        self.map_clock_page(&mut mem)?;
        // Point of no return.
        p.mem = mem;
        p.exe = exe;
        p.argv = argv;
        for s in 1..65 {
            if p.acts[s].handler > 1 {
                p.acts[s] = SigAct::default();
            }
        }
        let closing: Vec<i32> = p.fds.iter().filter(|(_, f)| f.cloexec).map(|(&k, _)| k).collect();
        for k in closing {
            if let Some(f) = p.fds.remove(&k) {
                self.release(f.file);
            }
        }
        let others: Vec<Pid> = p.threads.iter().copied().filter(|&t| t != tid).collect();
        for t in others {
            self.threads.remove(&t);
        }
        p.threads = vec![tid];
        let t = self.threads.get_mut(&tid).unwrap();
        t.regs = regs;
        t.fx = fx_default();
        t.altstack = (0, 0);
        t.clear_tid = 0;
        t.pending = 0;
        self.vfork_done(p.pid);
        Ok(())
    }
}

/// Highest descriptor count ever handed out, whatever RLIMIT_NOFILE says (Linux's fs.nr_open default).
const NOFILE_MAX: u64 = 1 << 20;

/// User-mode code and stack selectors of the LoOS GDT (shown in signal frames).
pub const USER_CS: u16 = 0x23;
/// See [`USER_CS`].
pub const USER_SS: u16 = 0x1b;

/// Directory-descriptor path standing for the calling process's `/proc/self/fd` (listed from its fd table).
const PROC_FD_DIR: &str = "/proc/self/fd";

fn rlimit(res: u32) -> (u64, u64) {
    // A typical desktop Linux's defaults (`ulimit -a`); programs cast some of these to int.
    const INF: u64 = u64::MAX;
    match res {
        3 => (STACK_MAX, INF),
        4 => (0, INF),                // core
        6 | 11 => (63_000, 63_000),   // nproc, sigpending
        7 => (1024, 524_288),         // nofile
        8 => (8 << 20, 8 << 20),      // memlock
        12 => (819_200, 819_200),     // msgqueue
        13 | 14 => (0, 0),            // nice, rtprio
        _ => (INF, INF),
    }
}

include!("syscalls_generated.rs");


/// The terminal settings a shell starts with.
fn cooked_termios() -> [u8; 36] {
    let mut t = [0u8; 36];
    t[0..4].copy_from_slice(&0x500u32.to_le_bytes()); // ICRNL | IXON
    t[4..8].copy_from_slice(&5u32.to_le_bytes()); // OPOST | ONLCR
    t[8..12].copy_from_slice(&0xbfu32.to_le_bytes());
    t[12..16].copy_from_slice(&0x8a3bu32.to_le_bytes()); // ISIG | ICANON | ECHO..
    // c_cc: VINTR, VQUIT, VERASE, VKILL, VEOF, VTIME, VMIN
    t[17..24].copy_from_slice(&[3, 28, 127, 21, 4, 0, 1]);
    t
}
