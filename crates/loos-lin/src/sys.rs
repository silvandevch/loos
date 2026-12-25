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
    /// Data segments, for 32-bit code.
    pub seg: Segments,
    /// It runs 32-bit code.
    pub code32: bool,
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

/// What a blocked thread waits for (and what [`LinSystem::wake_on`] announces).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Wait {
    /// futex word (pid, address).
    Futex(Pid, u64),
    /// `futex_waitv`: a set of futex words (index into [`LinSystem::futex_sets`]).
    FutexSet(u32),
    /// `ntsync` multi-object wait (id into the device's waiter table).
    NtSync(u64),
    /// Room in a stream of sound, or its end.
    Sound(u32),
    /// Timed sleep.
    Sleep,
    /// Pipe readable/writable.
    Pipe(usize),
    /// Somebody to open the other side of a FIFO.
    Fifo(usize),
    /// A child to exit.
    Child,
    /// Terminal `i`: input for a reader, room for a writer, output for its master.
    Tty(usize),
    /// Terminal `i`'s master side.
    Ptm(usize),
    /// An epoll set whose registrations changed.
    Epoll(usize),
    /// A signal (`sigtimedwait`, `pause`, signalfd).
    Signal,
    /// inotify queue.
    Notify(usize),
    /// A process (pidfd).
    Process(Pid),
    /// A file lock on this file to go away.
    Lock,
    /// A System V semaphore set to change.
    Sem(usize),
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
    /// Work of the GPU's.
    Gpu,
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
    /// The processor running it.
    pub cpu: Option<u8>,
    /// While it polls: the objects it is filed under.
    poll_on: Vec<Wait>,
    /// Blocked-signal mask.
    pub sigmask: u64,
    /// Pending signals.
    pub pending: u64,
    /// Who sent them and why, oldest first (real-time signals queue here).
    infos: Vec<SigInfo>,
    /// Alternate signal stack (sp, size).
    pub altstack: (u64, u64),
    /// `set_tid_address` / CLONE_CHILD_CLEARTID.
    pub clear_tid: u64,
    /// Robust futex list head.
    pub robust: u64,
    /// Deadline of a poll that is being re-run after a wake-up (so waking does not restart its timeout).
    pub resume_deadline: Option<u64>,
    /// The signal mask to go back to after `sigsuspend`, `ppoll`, `pselect` or `epoll_pwait`.
    saved_mask: Option<u64>,
    /// The system call it is in, for one that a signal interrupts.
    in_call: Option<u64>,
    /// That call, if it starts again once the signal is dealt with.
    restart: Option<u64>,
    /// Bytes a blocking `write` has already placed.
    partial: u64,
    /// `nanosleep`'s number and arguments: it reports the time left.
    sleep_args: Option<(u64, [u64; 6])>,
    /// CPU time consumed, nanoseconds.
    pub cpu_ns: u64,
    /// The same in shares, which decide who is next, and its place in the queue.
    shares: u64,
    queued: Option<(u64, u64)>,
    queued_front: bool,
    /// The processor that ran it last, and those that may, as bits.
    last_cpu: Option<u8>,
    affinity: u64,
    /// x87/SSE/AVX register state (XSAVE standard-format image: FXSAVE legacy area, header at 512, AVX at 576),
    /// saved and restored by the kernel around each run.
    pub fx: Box<[u8; FX_SIZE]>,
    /// CPU exception behind the signal being delivered: (vector, error code, cr2).
    pub fault: Option<(u64, u64, u64)>,
    /// `prctl(PR_SET_NAME)` name (empty: the program's file name).
    pub name: String,
    /// System calls it has given up.
    pub seccomp: Seccomp,
    /// `PR_SET_NO_NEW_PRIVS`.
    no_new_privs: bool,
}

pub use loos_khal::user::{fx_default, fx_normalize, fx_sanitize, set_xstate, xstate, Segments, FX_SIZE, USER_CS, USER_CS32, USER_SS};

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
    UserLimit,
}

/// A PID namespace: local pids are handed out in order, starting at 1 (the init).
#[derive(Clone, Debug, Default)]
pub struct PidNs {
    next: Pid,
    /// Which process each number was given to. They stay: a group goes by the number of one that may have ended.
    names: BTreeMap<Pid, Pid>,
}

impl PidNs {
    fn alloc(&mut self, pid: Pid) -> Pid {
        self.next += 1;
        self.names.insert(self.next, pid);
        self.next
    }
}

/// Where a namespace that is mounted as a file comes from: `/proc/nsfs/<kind>/<id>`. It is in no folder.
const NSFS: &str = "/proc/nsfs/";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum NsKind {
    Mnt,
    User,
    Pid,
    Ipc,
    Uts,
    Net,
}

impl NsKind {
    const fn flag(self) -> u64 {
        match self {
            NsKind::Mnt => 0x2_0000,
            NsKind::User => 0x1000_0000,
            NsKind::Pid => 0x2000_0000,
            NsKind::Ipc => 0x0800_0000,
            NsKind::Uts => 0x0400_0000,
            NsKind::Net => 0x4000_0000,
        }
    }
    fn named(name: &str) -> Option<Self> {
        [NsKind::Mnt, NsKind::User, NsKind::Pid, NsKind::Ipc, NsKind::Uts, NsKind::Net].into_iter().find(|k| k.name() == name)
    }
    const fn name(self) -> &'static str {
        match self {
            NsKind::Mnt => "mnt",
            NsKind::User => "user",
            NsKind::Pid => "pid",
            NsKind::Ipc => "ipc",
            NsKind::Uts => "uts",
            NsKind::Net => "net",
        }
    }
}

enum FKind {
    Reg(String),
    Gen(Vec<u8>),
    Null,
    Zero,
    /// `/dev/full`: reads as zeros, writing fails.
    Full,
    Random,
    /// A terminal's slave side.
    Tty(usize),
    /// A terminal's master side.
    Ptm(usize),
    SignalFd(u64),
    /// inotify.
    Notify(usize),
    PidFd(Pid),
    PipeR(usize),
    PipeW(usize),
    Dir(String),
    /// Opened with `O_PATH`, and neither a file nor a folder: only a place, nothing is done to what is there.
    Place(String),
    Sock(usize),
    EventFd(usize),
    Epoll(usize),
    /// timerfd: index into `timers`.
    TimerFd(usize),
    /// `/dev/ntsync` itself (object creation and waits).
    NtSync,
    /// `/dev/dri/card0` (minor 0), `/dev/dri/renderD128` (minor 128): the GPU ([`drm`]). Without one it answers just enough
    /// for Mesa to go on with its software drivers (llvmpipe, lavapipe).
    Dri(drm::DrmRef),
    /// A GPU buffer passed between programs.
    DmaBuf(Rc<Bo>),
    /// Work of the GPU's to wait for.
    SyncFile(Vec<u64>),
    /// `/dev/snd/controlC0`: what is known about the sound card.
    SndControl,
    /// `/dev/snd/pcmC0D0p`: a stream of sound of its own for everybody who opens it ([`snd`]).
    Pcm(snd::PcmRef),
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
    /// Where the program that opened it saw it, if that is another place than where it is.
    seen: Option<String>,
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
    /// The network it was made in (0: the system's).
    net_ns: u32,
    /// A netlink socket: its port and groups. `netlink_end` is the kernel's side of one.
    netlink: Option<(u32, u32)>,
    netlink_end: bool,
    /// The server side of a connection to a message bus: which one.
    bus: Option<usize>,
    key: Option<String>,
    listening: bool,
    /// Its name was unlinked: nobody new finds it.
    unnamed: bool,
    backlog: VecDeque<usize>,
    peer: Option<usize>,
    /// The peer sends no more (it shut down or is gone).
    peer_closed: bool,
    /// The peer is gone.
    hup: bool,
    /// Our side sends no more.
    shut: bool,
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
    /// Made as AF_INET6: its addresses are shown that way.
    v6: bool,
    /// `SO_PASSCRED`: it wants to know who sent what it receives.
    passcred: bool,
    /// Who sent the bytes from a position of the stream on.
    senders: VecDeque<(u64, (Pid, u32, u32))>,
    /// Who made it (pid, uid, gid), for the other end's SO_PEERCRED.
    owner: (Pid, u32, u32),
}

impl Pipe {
    fn new() -> Self {
        Pipe { buf: VecDeque::new(), readers: 0, writers: 0, seen_r: false, seen_w: false, opened: (0, 0), gen: 0 }
    }
}
struct Pipe {
    buf: VecDeque<u8>,
    readers: usize,
    writers: usize,
    /// A FIFO is opened one end at a time: a side that was never there is waited for, one that left is gone.
    seen_r: bool,
    seen_w: bool,
    /// How often it was opened for reading and for writing: who waits for the other side must not miss a short visit.
    opened: (u64, u64),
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
impl NtWait {
    /// Everything it waits for.
    fn objects(&self) -> impl Iterator<Item = u32> + '_ {
        self.ids.iter().copied().chain(self.alert)
    }
}

/// Who waits for NT objects, in the order they came, and for which.
#[derive(Default)]
struct NtWaits {
    waits: BTreeMap<u64, NtWait>,
    by_object: BTreeMap<u32, Vec<u64>>,
    next: u64,
}
impl NtWaits {
    fn add(&mut self, w: NtWait) -> u64 {
        self.next += 1;
        for o in w.objects() {
            let on = self.by_object.entry(o).or_default();
            if on.last() != Some(&self.next) {
                on.push(self.next);
            }
        }
        self.waits.insert(self.next, w);
        self.next
    }
    fn remove(&mut self, id: u64) {
        let Some(w) = self.waits.remove(&id) else { return };
        for o in w.objects() {
            if let Some(on) = self.by_object.get_mut(&o) {
                on.retain(|i| *i != id);
                if on.is_empty() {
                    self.by_object.remove(&o);
                }
            }
        }
    }
    fn remove_thread(&mut self, tid: Pid) {
        let gone: Vec<u64> = self.waits.iter().filter(|(_, w)| w.tid == tid).map(|(id, _)| *id).collect();
        gone.into_iter().for_each(|id| self.remove(id));
    }
    /// Waits for object `o`, the oldest first.
    fn on(&self, o: u32) -> Vec<u64> {
        self.by_object.get(&o).cloned().unwrap_or_default()
    }
}

/// A Linux process.
#[derive(Clone)]
pub struct Process {
    /// Pid.
    pub pid: Pid,
    /// Parent pid (0 = none).
    pub ppid: Pid,
    /// Address space.
    pub mem: Space,
    fds: BTreeMap<i32, FdEnt>,
    /// Working directory.
    pub cwd: String,
    /// Executable path.
    pub exe: String,
    /// argv (for /proc/self/cmdline).
    pub argv: Vec<String>,
    /// Signal actions (index = signo).
    pub acts: Vec<SigAct>,
    /// Environment (for `/proc/PID/environ`) and auxiliary vector as the program was started with them.
    env: Rc<Vec<String>>,
    auxv: Rc<Vec<(u64, u64)>>,
    /// Threads.
    pub threads: Vec<Pid>,
    /// Signals sent to the process as a whole that no thread has taken.
    pending: u64,
    infos: Vec<SigInfo>,
    /// Stopped (`SIGSTOP`, Ctrl+Z).
    pub stopped: bool,
    /// A stop or continue its parent has not heard of: (`CLD_*`, signal).
    report: Option<(i32, u32)>,
    /// `setitimer` (-1..-3) and POSIX timers.
    alarms: BTreeMap<i32, Alarm>,
    /// Process group and session.
    pub pgid: Pid,
    /// See `pgid`.
    pub sid: Pid,
    /// Controlling terminal.
    ctty: Option<usize>,
    /// `PR_SET_PDEATHSIG`, `PR_SET_CHILD_SUBREAPER`.
    pdeath: u32,
    subreaper: bool,
    nice: i32,
    /// It belongs to the program whose window has the focus.
    front: bool,
    /// CPU time of children it has waited for.
    child_ns: u64,
    start_ns: u64,
    /// `ru_maxrss`: when to look again, and kilobytes.
    peak: (u64, u64),
    /// `setrlimit` values other than NOFILE.
    limits: BTreeMap<u32, (u64, u64)>,
    /// System V shared memory: address, segment.
    shm: BTreeMap<u64, usize>,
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
    /// uid/gid inside a user namespace (`getuid`/`getgid`).
    pub uid: u32,
    /// gid inside a user namespace.
    pub gid: u32,
    /// Writable uid map: (inside, outside, count).
    pub uid_map: Vec<(u32, u32, u32)>,
    /// Writable gid map: (inside, outside, count).
    pub gid_map: Vec<(u32, u32, u32)>,
    /// Who it is outside its user namespace, and whether `setgroups` is allowed in it.
    outside: (u32, u32),
    setgroups: bool,
    /// How many user namespaces may be made in its own (`/proc/sys/user/max_user_namespaces`).
    user_limit: u32,
    /// Capabilities: effective, permitted.
    caps: (u64, u64),
    /// Its own process namespace, its network and its System V objects (0: the system's).
    pid_ns: Rc<RefCell<PidNs>>,
    net_ns: u32,
    ipc_ns: u32,
    /// Processes that share root and working folder (`CLONE_FS`) have the same number here, not 0.
    fs_group: u32,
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

/// Moves the first bytes of `from` to `to`, which is not longer.
fn take_bytes(from: &mut VecDeque<u8>, to: &mut [u8]) {
    let (a, b) = from.as_slices();
    let k = a.len().min(to.len());
    to[..k].copy_from_slice(&a[..k]);
    let rest = to.len() - k;
    to[k..].copy_from_slice(&b[..rest]);
    from.drain(..to.len());
}

/// The processes. Every system call takes its own out and puts it back, so they are boxed: that moves a pointer.
#[derive(Default)]
struct Procs(BTreeMap<Pid, Box<Process>>);
impl Procs {
    fn get(&self, pid: &Pid) -> Option<&Process> {
        self.0.get(pid).map(|p| &**p)
    }
    fn get_mut(&mut self, pid: &Pid) -> Option<&mut Process> {
        self.0.get_mut(pid).map(|p| &mut **p)
    }
    fn contains_key(&self, pid: &Pid) -> bool {
        self.0.contains_key(pid)
    }
    fn insert(&mut self, pid: Pid, p: impl Into<Box<Process>>) {
        self.0.insert(pid, p.into());
    }
    fn remove(&mut self, pid: &Pid) -> Option<Box<Process>> {
        self.0.remove(pid)
    }
    fn retain(&mut self, keep: impl Fn(&Process) -> bool) {
        self.0.retain(|_, p| keep(p));
    }
    fn len(&self) -> usize {
        self.0.len()
    }
    fn keys(&self) -> impl Iterator<Item = &Pid> {
        self.0.keys()
    }
    fn values(&self) -> impl DoubleEndedIterator<Item = &Process> {
        self.0.values().map(|p| &**p)
    }
    fn values_mut(&mut self) -> impl Iterator<Item = &mut Process> {
        self.0.values_mut().map(|p| &mut **p)
    }
}

/// The Linux subsystem state.
pub struct LinSystem<F: LinFs> {
    /// Filesystem.
    pub fs: F,
    drm: drm::Drm,
    snd: snd::Snd,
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
    procs: Procs,
    threads: BTreeMap<Pid, Thread>,
    sweeps: u64,
    /// Page-cache paths mapped `MAP_SHARED` through a writable descriptor: their bytes may be newer than the
    /// file's, so they are written back when no mapping uses them any more.
    cache_writable: alloc::collections::BTreeSet<String>,
    pipes: Vec<Pipe>,
    socks: Vec<Sock>,
    next_id: Pid,
    /// Numbers of networks and the like that processes made for themselves, and the networks whose loopback is up.
    next_ns: u32,
    lo_up: alloc::collections::BTreeSet<u32>,
    buses: services::Buses,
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
    /// When pollers were last swept.
    poll_sweep_ns: u64,
    /// Diagnostics: per process, the last fd poll/epoll reported ready ("fd N <what> ev X").
    pub last_ready: BTreeMap<Pid, String>,
    /// When set, reads from the console return EOF instead of blocking (batch runs).
    pub stdin_eof: bool,
    /// Terminals; the first is the console.
    ttys: Vec<Tty>,
    notifies: Vec<Notify>,
    locks: Vec<Lock>,
    shms: Vec<Shm>,
    sems: Vec<SemSet>,
    /// FIFOs by path: pipe and permission bits.
    fifos: BTreeMap<String, (usize, u32)>,
    /// Threads that opened one and wait for the other side: their end, the pipe, and how often the other was opened then.
    fifo_opens: BTreeMap<Pid, (FileRef, usize, u64)>,
    /// Hard links made here: the new name, and the file's first one.
    links: BTreeMap<String, String>,
    /// Programs that were ended because memory was full, for the desktop to say so: name and bytes.
    pub ended_for_memory: Vec<(String, u64)>,
    /// Processes that ended since the desktop last asked: pid and wait status.
    pub ended: Vec<(Pid, i32)>,
    /// Bytes of memory in the machine, and free; the kernel keeps them current.
    pub memory: (u64, u64),
    /// Whoever runs threads looks at `flush` after every system call.
    pub flush_later: bool,
    /// Files to make durable before the thread goes on: the thread that asked for it (it gets the error), and a path on
    /// the volume, or all of them.
    pub flush: Option<(Option<Pid>, Option<String>)>,
    /// Time processors spent asleep, summed (`/proc/uptime`).
    pub idle_ns: u64,
    /// One processor's part of `/proc/cpuinfo`, without its number.
    pub cpu_text: String,
    bridge: Option<Box<dyn Bridge>>,
    rng: u64,
    /// Threads to re-check, in the order things happened.
    wakeq: VecDeque<Pid>,
    /// Blocked threads by what they wait for.
    waiters: BTreeMap<Wait, Vec<Pid>>,
    /// Runnable threads no processor has.
    ready: sched::Queue,
    /// The process whose window has the focus.
    front: Option<Pid>,
    /// What the poll call being served looks at.
    polled: Vec<Wait>,
    /// When something is due next.
    next_due: u64,
    timers_seen: u64,
    /// Threads on some processor that have a signal to take.
    pokes: Vec<Pid>,
    /// Named local sockets: the one bound to each address.
    names: BTreeMap<String, usize>,
    /// Sockets that are the desktop's end of a Wayland connection.
    wl_conns: Vec<usize>,
    deferred: Vec<(Pid, Option<Pid>, SigInfo)>,
    /// CPUs visible to Linux programs (the BSP plus the AP workers that run game threads).
    pub cpus: u32,
    /// Something was handed to the network stack: it should be pumped soon.
    net_dirty: bool,
    /// The loopback network of a machine without a card.
    lo: Stack,
    /// Optional LoOS network stack used by AF_INET datagram sockets.
    net: Option<Box<dyn LinNet>>,
    eventfds: Vec<(u64, bool)>,
    /// timerfds.
    pub(crate) timers: Vec<Timer>,
    /// NT synchronization objects (`/dev/ntsync`) and threads blocked on them.
    ntsync: NtSync,
    ntsync_waits: NtWaits,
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

#[path = "confine.rs"]
mod confine;
#[path = "drm.rs"]
mod drm;
#[path = "files.rs"]
mod files;
#[path = "ipc.rs"]
mod ipc;
#[path = "netlink.rs"]
mod netlink;
#[path = "procfs.rs"]
mod procfs;
#[path = "sched.rs"]
mod sched;
#[path = "seccomp.rs"]
mod seccomp;
use seccomp::ARCH_X86_64;
pub use seccomp::Seccomp;
#[path = "services.rs"]
mod services;
#[path = "snd.rs"]
mod snd;
#[path = "sysio.rs"]
mod sysio;
#[path = "signal.rs"]
mod signal;
#[path = "tty.rs"]
mod tty;
use files::{Notify, IN_ATTRIB, IN_CREATE, IN_MODIFY};
pub(crate) use drm::RENDER_NODE;
pub use drm::{Bo, GpuInfo, LinGpu};
use ipc::{Lock, SemSet, Shm};
use tty::Tty;
pub use signal::SigInfo;
use signal::Alarm;

/// Where Linux programs find the desktop.
const WAYLAND_SOCKET: &str = "unix:/run/user/1000/wayland-0";

/// Whether the system makes up this path (rather than a file system having it).
fn in_system(path: &str) -> bool {
    ["/proc", "/dev", "/sys"].iter().any(|d| path.strip_prefix(d).is_some_and(|r| r.is_empty() || r.starts_with('/'))) && !path.starts_with("/dev/shm/")
}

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
            procs: Procs::default(),
            threads: BTreeMap::new(),
            sweeps: 0,
            cache_writable: Default::default(),
            pipes: Vec::new(),
            socks: [WAYLAND_SOCKET, services::SESSION_BUS, services::SYSTEM_BUS, services::X_SOCKETS[0], services::X_SOCKETS[1]].map(|k| Sock { key: Some(k.into()), listening: true, ..Sock::default() }).into(),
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
            next_ns: 0,
            lo_up: Default::default(),
            buses: services::Buses::new(),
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
            poll_sweep_ns: 0,
            stdin_eof: false,
            ttys: vec![Tty::new()],
            notifies: Vec::new(),
            locks: Vec::new(),
            shms: Vec::new(),
            sems: Vec::new(),
            fifos: BTreeMap::new(),
            fifo_opens: BTreeMap::new(),
            links: BTreeMap::new(),
            ended: Vec::new(),
            memory: (4 << 30, 2 << 30),
            flush_later: false,
            flush: None,
            ended_for_memory: Vec::new(),
            idle_ns: 0,
            cpu_text: "vendor_id\t: LoOS\nmodel name\t: x86-64\nflags\t\t: fpu sse sse2 syscall nx lm\n".into(),
            bridge: None,
            rng: 0x9E37_79B9_7F4A_7C15,
            wakeq: VecDeque::new(),
            waiters: BTreeMap::new(),
            ready: Default::default(),
            front: None,
            polled: Vec::new(),
            next_due: 0,
            timers_seen: 0,
            pokes: Vec::new(),
            names: BTreeMap::from([(WAYLAND_SOCKET.into(), 0), (services::SESSION_BUS.into(), 1), (services::SYSTEM_BUS.into(), 2), (services::X_SOCKETS[0].into(), 3), (services::X_SOCKETS[1].into(), 4)]),
            wl_conns: Vec::new(),
            deferred: Vec::new(),
            cpus: 1,
            net: None,
            drm: drm::Drm::default(),
            snd: snd::Snd::default(),
            net_dirty: false,
            lo: Stack::new(),
            eventfds: Vec::new(),
            timers: Vec::new(),
            epolls: Vec::new(),
            ntsync: NtSync::new(),
            ntsync_waits: NtWaits::default(),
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
        if self.net.as_mut().is_some_and(|n| n.stack().is_some()) { self.net.as_mut().and_then(|n| n.stack()) } else { Some(&mut self.lo) }
    }
    /// Whether a system call gave the network something to do since the last [`Self::poll_net`].
    pub fn net_dirty(&self) -> bool {
        self.net_dirty
    }
    /// True when some thread waits on I/O (so the caller must keep pumping the network instead of declaring deadlock).
    pub fn io_waiters(&self) -> bool {
        self.threads.values().any(|t| matches!(t.state, TState::Blocked { wait: Wait::Poll | Wait::Sock(_), .. }))
    }
    /// Polls the attached network. The kernel calls this from its timer/NIC loop.
    pub fn poll_net(&mut self, now_ms: u64) {
        self.net_dirty = false;
        if let Some(net) = self.net.as_mut() {
            net.pump(now_ms);
        }
        self.lo.poll(now_ms);
        // Threads waiting for a socket of the network stack look again.
        let waited: Vec<Wait> = self.waiters.keys().copied().filter(|w| matches!(w, Wait::Sock(i) if self.socks[*i].udp.is_some() || self.socks[*i].tcp.is_some())).collect();
        for w in waited {
            self.wake_on(w);
        }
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
            b.borrow_mut().used = self.now_ns;
            return Ok(b.clone());
        }
        let st = self.fs.lstat(path)?;
        let mut pb = match self.fs.pager(path) {
            Some(source) => PageBuf::from_file(st.size as usize, source),
            None => {
                let mut bytes = vec![0u8; st.size.min(1 << 30) as usize];
                let n = self.fs.read(path, 0, &mut bytes)?;
                let mut pb = PageBuf::default();
                pb.write_at(0, &bytes[..n]);
                pb.set_file_len(st.size as usize);
                pb
            }
        };
        pb.used = self.now_ns;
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

    /// `fsync` and `sync`: now, or by whoever runs the thread, who then keeps nobody else waiting ([`Self::flush`]).
    fn make_durable(&mut self, tid: Pid, path: Option<String>) -> Result<(), i64> {
        if self.flush_later {
            self.flush = Some((Some(tid), path));
            return Ok(());
        }
        match path {
            Some(p) => self.fs.sync_file(&p),
            None => self.fs.sync(),
        }
    }

    /// Drop page-cache entries no mapping uses any more, writing their bytes to the file first: a mapping
    /// can end without munmap (replaced by another MAP_FIXED mapping, as Wine does when it reuses a view's
    /// address), and the cache is the file's newest content.
    ///
    /// Entries only ever mapped read-only (libraries, DLLs, fonts: almost all of them) stay cached, like Linux's
    /// page cache: the next process that maps them shares the same pages instead of reading the file again.
    /// Writes, truncation, renames and unlinks keep them in step (see `cache_invalidate`).
    fn drop_unused_cache(&mut self) {
        let unused: Vec<String> = self.cache_writable.iter().filter(|p| self.page_cache.get(*p).is_none_or(|b| Rc::strong_count(b) == 1)).cloned().collect();
        for path in unused {
            self.cache_writable.remove(&path);
            if let Some(b) = self.page_cache.remove(&path) {
                self.write_back(&path, &b, 0, u64::MAX);
            }
        }
    }

    /// Writes the cached pages of `path` that hold bytes of `[off, off + len)` to the file. It never gets longer: bytes past
    /// its end are dropped, as the kernel does.
    fn write_back(&mut self, path: &str, buf: &SharedBuf, off: u64, len: u64) {
        let Ok(st) = self.fs.lstat(path) else { return }; // deleted meanwhile
        let end = off.saturating_add(len).min(st.size);
        let b = buf.borrow();
        let mut run: (u64, Vec<u8>) = (0, Vec::new());
        for (i, page) in b.resident_bytes((off / PAGE) as usize, end.div_ceil(PAGE) as usize) {
            let at = i as u64 * PAGE;
            if run.0 + run.1.len() as u64 != at || run.1.len() >= 1 << 20 {
                let _ = self.fs.write(path, run.0, &run.1);
                run = (at, Vec::new());
            }
            run.1.extend(&page[..(end - at).min(PAGE) as usize]);
        }
        if !run.1.is_empty() {
            let _ = self.fs.write(path, run.0, &run.1);
        }
    }

    /// Short of memory: lets go of about `bytes` of files nobody maps, those first that nobody asked for the longest. They
    /// are read again when they are needed. Returns how much that was.
    pub fn trim_cache(&mut self, bytes: u64) -> u64 {
        let idle = self.page_cache.iter().filter(|(p, b)| Rc::strong_count(b) == 1 && !self.cache_writable.contains(*p));
        let mut idle: Vec<(u64, u64, String)> = idle.map(|(p, b)| (b.borrow().used, b.borrow().resident() as u64 * PAGE, p.clone())).filter(|f| f.1 > 0).collect();
        idle.sort_unstable();
        let mut freed = 0;
        for (_, size, path) in idle {
            if freed >= bytes {
                break;
            }
            self.page_cache.remove(&path);
            freed += size;
        }
        freed
    }

    /// The process that ending gives the most memory back, and how many bytes.
    pub fn biggest(&self) -> Option<(Pid, u64)> {
        self.procs.values().filter(|p| p.exit.is_none()).map(|p| (p.pid, p.mem.own_pages() as u64 * PAGE)).max_by_key(|p| p.1)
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
        self.wake_on(Wait::Sock(i));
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
        let mut out = vec![0; take];
        take_bytes(&mut s.rx, &mut out);
        out.truncate(keep);
        s.rx_head += take as u64;
        let peer = s.peer;
        self.wake_on(Wait::Sock(i)); // a writer waits here for room
        if let Some(pe) = peer {
            self.wake_on(Wait::Sock(pe));
        }
        (out, fds)
    }

    /// Takes frames committed by Wayland clients, keyed by connection, and lets those clients
    /// draw their next frame (`wl_surface.frame` callbacks fire once a frame was presented).
    /// With `fire_callbacks_now` false the caller reports presentation later through
    /// [`Self::wayland_presented`] (callbacks then pace clients at the display refresh).
    pub fn take_wayland_frames(&mut self, fire_callbacks_now: bool) -> Vec<(usize, WaylandFrame)> {
        let time_ms = (self.now_ns / 1_000_000) as u32;
        let mut out = Vec::new();
        for i in self.wl_conns.clone() {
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

    /// The desktop lost what it had of a window: the next frame of `surface` is a whole one.
    pub fn wayland_redraw(&mut self, conn: usize, surface: u32) {
        if let Some(w) = self.socks.get_mut(conn).and_then(|s| s.wayland.as_mut()) {
            w.redraw(surface);
        }
    }

    /// Whether the desktop has something to do for programs: windows that changed, terminal output, a program that ended.
    pub fn desktop_news(&self) -> bool {
        !self.ended.is_empty()
            || !self.console_out.is_empty()
            || !self.diag.is_empty()
            || self.ttys.iter().skip(1).any(|t| t.masters > 0 && t.desktop && !t.out.is_empty())
            || self.wl_conns.iter().any(|&i| self.socks[i].peer_closed || self.socks[i].wayland.as_ref().is_some_and(WaylandServer::has_news))
    }

    /// The program at the other end of Wayland connection `conn`.
    pub fn wayland_client(&self, conn: usize) -> Option<Pid> {
        self.socks.get(conn)?.peer.map(|c| self.socks[c].owner.0)
    }

    /// Forgets Wayland connections whose programs are gone; the desktop has closed their windows.
    pub fn sweep_wayland(&mut self) {
        let socks = &mut self.socks;
        self.wl_conns.retain(|&i| {
            let alive = !socks[i].peer_closed;
            if !alive {
                socks[i].wayland = None;
            }
            alive
        });
    }

    /// True while any Wayland client waits on a `wl_surface.frame` callback.
    pub fn has_wayland_frame_callbacks(&self) -> bool {
        self.wl_conns.iter().any(|&i| self.socks[i].wayland.as_ref().is_some_and(|w| w.has_pending_frame_callbacks()))
    }

    /// The screen showing the latest Wayland frames was presented: fire every pending
    /// `wl_surface.frame` callback, so clients draw their next frame at the display's pace.
    pub fn wayland_presented(&mut self) {
        // Clients compare callback times with their own CLOCK_MONOTONIC (GTK, Firefox's vsync).
        let time_ms = (self.now_ns / 1_000_000) as u32;
        for i in self.wl_conns.clone() {
            if let Some(server) = self.socks[i].wayland.as_mut() {
                server.frames_presented(time_ms);
                self.wayland_flush(i);
            }
        }
    }

    /// Surfaces clients asked to activate (`xdg_activation_v1`), keyed by connection.
    pub fn take_wayland_activations(&mut self) -> Vec<(usize, u32)> {
        let mut out = Vec::new();
        for &i in &self.wl_conns {
            if let Some(server) = self.socks[i].wayland.as_mut() {
                out.extend(server.take_activations().into_iter().map(|c| (i, c)));
            }
        }
        out
    }

    /// Windows to drag with the mouse (`xdg_toplevel.move`), keyed by connection.
    pub fn take_wayland_moves(&mut self) -> Vec<(usize, u32)> {
        let mut out = Vec::new();
        for &i in &self.wl_conns {
            if let Some(server) = self.socks[i].wayland.as_mut() {
                out.extend(server.take_moves().into_iter().map(|c| (i, c)));
            }
        }
        out
    }

    /// Surfaces whose windows should close, keyed by connection (role destroyed or client gone).
    pub fn take_wayland_closed(&mut self) -> Vec<(usize, u32)> {
        let mut out = Vec::new();
        for &i in &self.wl_conns {
            if let Some(server) = self.socks[i].wayland.as_mut() {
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
        if let Some(copied) = self.x_copied() {
            return Some(copied);
        }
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
        self.x_clipboard(text.clone());
        for conn in self.wl_conns.clone() {
            if let Some(w) = self.socks[conn].wayland.as_mut() {
                w.set_clipboard(text.clone(), from == Some(conn));
                self.wayland_flush(conn);
            }
        }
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
        self.x_sync(srv);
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
                OutFd::Bytes(b) => files.push(self.new_fd(FKind::Gen(b), 0)),
                OutFd::Pipe(_) => {
                    // wl_data_source.send: the client writes its selection into the pipe and closes it
                    self.pipes.push(Pipe::new());
                    let i = self.pipes.len() - 1;
                    let reader = self.new_fd(FKind::PipeR(i), 0);
                    files.push(self.new_fd(FKind::PipeW(i), 1));
                    self.clip_in.push((srv, reader));
                }
            }
        }
        self.sock_push(cli, &events, files);
    }

    /// Feed client bytes (and passed fds) to the compositor connection `srv`.
    fn wayland_feed(&mut self, srv: usize, data: &[u8], rights: Vec<FileRef>) -> Result<(), i64> {
        let mut shared = Vec::new();
        for r in rights {
            if let FKind::DmaBuf(b) = &r.borrow().kind {
                shared.push(InFd::Gpu(b.clone()));
                continue;
            }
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
        self.fetch_pictures(srv);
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
                    |_| self.procs.get(&pid).is_some_and(|p| if want.starts_with('/') { p.exe == *want } else { p.argv.iter().any(|a| a.contains(want.as_str())) }),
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
    /// What programs printed on the console since the last call.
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
            FKind::PipeR(i) => {
                self.pipes[*i].readers += 1;
                self.pipes[*i].seen_r = true;
                self.pipes[*i].opened.0 += 1;
                self.wake_on(Wait::Pipe(*i));
                self.wake_on(Wait::Fifo(*i));
            }
            FKind::PipeW(i) => {
                self.pipes[*i].writers += 1;
                self.pipes[*i].seen_w = true;
                self.pipes[*i].opened.1 += 1;
                self.wake_on(Wait::Fifo(*i));
            }
            FKind::Tty(i) => self.slave_opened(*i),
            FKind::Ptm(i) => self.ttys[*i].masters += 1,
            _ => {}
        }
        Rc::new(RefCell::new(OpenFile { seen: None, kind, off: 0, flags }))
    }

    /// Unlink a file. Open descriptors keep an unlinked file alive (Linux semantics programs rely on,
    /// e.g. shared memory that is created, opened, unlinked, then resized through the fd): such a file
    /// moves to a hidden path that its descriptors follow, and goes away with the last of them.
    /// The live local socket bound to file-system path `abs` (`bind` puts the name there; `unlink` removes it).
    fn bound_socket(&self, abs: &str) -> Option<usize> {
        // Accepted connections carry the listener's address too (getsockname); only the bound socket owns the name.
        self.names.get(&format!("unix:{abs}")).copied()
    }

    /// Socket address key for `bind`/`connect`: path-named local sockets are made absolute against the
    /// caller's directory (Wine's server binds and connects to "socket" relative to its server folder). `connect` follows
    /// links (`follow`): Flatpak has one where a program looks for the Wayland socket.
    fn sock_key_at(&mut self, p: &mut Process, addr: u64, len: u64, follow: bool) -> Result<String, i64> {
        let key = Self::sock_key(&mut p.mem, addr, len)?;
        match key.strip_prefix("unix:") {
            Some(path) if !path.is_empty() && !path.starts_with('\0') => {
                let real = self.path_for(p, AT_FDCWD, path, follow).unwrap_or_else(|_| p.mnt_ns.borrow().translate(&normalize(&p.cwd, path)));
                Ok(format!("unix:{real}"))
            }
            _ => Ok(key),
        }
    }

    /// Changes a file's length, in the file and where it is mapped.
    fn truncate_file(&mut self, path: &str, len: u64) -> Result<(), i64> {
        self.fs.truncate(path, len)?;
        self.cache_invalidate(path);
        if let Some(b) = self.page_cache.get(path) {
            b.borrow_mut().set_file_len(len as usize);
        }
        self.notify(path, IN_MODIFY);
        Ok(())
    }

    /// A name for a file without one, on the mount of `near`: a rename cannot leave it.
    fn hidden_name(&mut self, near: &str) -> Result<String, i64> {
        let dir = format!("{}/{UNLINKED_DIR}", self.fs.mount_of(near).trim_end_matches('/'));
        let hidden = format!("{dir}/{}", self.next_id);
        self.next_id = self.next_id.wrapping_add(1);
        if self.fs.lstat(&dir).is_err() {
            self.fs.mkdir(&dir, 0o700)?;
        }
        Ok(hidden)
    }

    fn unlink(&mut self, p: &mut Process, abs: &str) -> Result<(), i64> {
        if let Some(i) = self.bound_socket(abs) {
            self.names.remove(&format!("unix:{abs}"));
            self.socks[i].unnamed = true;
            return Ok(());
        }
        let open: Vec<FileRef> = p
            .fds
            .values()
            .chain(self.procs.values().flat_map(|q| q.fds.values()))
            .map(|e| e.file.clone())
            .filter(|f| matches!(&f.borrow().kind, FKind::Reg(x) if x == abs))
            .collect();
        let mounted = self.mounted(abs);
        if open.is_empty() && !mounted && !self.page_cache.contains_key(abs) {
            return self.fs.remove(abs, false);
        }
        self.fs.lstat(abs)?;
        let hidden = self.hidden_name(abs)?;
        self.fs.rename(abs, &hidden)?;
        if mounted {
            for ns in self.ns_reg.values() {
                ns.borrow_mut().entries.iter_mut().filter(|m| m.source == abs).for_each(|m| m.source = hidden.clone());
            }
        }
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
            b.borrow_mut().renamed(&hidden);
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
        for q in self.procs.values_mut().chain(core::iter::once(p)) {
            q.mem.rename_file(&|s| (s == abs).then(|| hidden.clone()));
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

    /// Whether a mount shows the file `path` somewhere: it lives on without its name.
    fn mounted(&self, path: &str) -> bool {
        self.ns_reg.values().any(|ns| ns.borrow().entries.iter().any(|m| m.source == path))
    }

    /// Delete unlinked files that no descriptor, no mapping and no mount uses any more.
    fn reap_unlinked(&mut self) {
        let dead: Vec<String> = self
            .unlinked_open
            .iter()
            .filter(|(p, &n)| n == 0 && !self.page_cache.get(*p).is_some_and(|b| Rc::strong_count(b) > 1) && !self.mounted(p))
            .map(|(p, _)| p.clone())
            .collect();
        for path in dead {
            self.unlinked_open.remove(&path);
            let _ = self.fs.remove(&path, false);
            self.page_cache.remove(&path);
            self.seals.remove(&path);
        }
    }

    /// `p` closed a descriptor of `f`.
    fn close_file(&mut self, p: &Process, f: FileRef) {
        if !self.locks.is_empty() {
            if let FKind::Reg(path) = &f.borrow().kind {
                let path = path.clone();
                self.record_locks_gone(p.pid, Some(&path));
            }
        }
        self.release(f);
    }

    fn release(&mut self, f: FileRef) {
        self.release_inner(f);
        self.reap_unlinked();
    }

    fn release_inner(&mut self, f: FileRef) {
        if Rc::strong_count(&f) == 1 {
            self.file_locks_gone(&f);
            let (reg, flags) = match &f.borrow().kind {
                FKind::Reg(path) => (Some(path.clone()), f.borrow().flags),
                _ => (None, 0),
            };
            if let Some(path) = reg {
                self.closed(&path, flags);
            }
            match f.borrow().kind {
                FKind::Tty(i) => self.tty_released(i, false),
                FKind::Ptm(i) => self.tty_released(i, true),
                FKind::Notify(i) => self.notifies[i] = Notify::default(),
                _ => {}
            }
            // Last descriptor of an unlinked file: now it really goes.
            if let FKind::Reg(path) = &f.borrow().kind {
                if let Some(n) = self.unlinked_open.get_mut(path) {
                    *n = n.saturating_sub(1);
                }
            }
            if let FKind::NtSyncObj(id) = &f.borrow().kind {
                let id = *id;
                // A blocked waiter still refers to the object even if its own fd was closed.
                if !self.ntsync_waits.by_object.contains_key(&id) {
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
                self.socks[i].rx = VecDeque::new();
                if let Some(pe) = self.socks[i].peer {
                    self.bus_gone(pe);
                    self.socks[pe].peer_closed = true;
                    self.socks[pe].hup = true;
                    self.wake_on(Wait::Sock(pe));
                }
                // Connections nobody accepted yet are over.
                for srv in core::mem::take(&mut self.socks[i].backlog) {
                    if let Some(c) = self.socks[srv].peer {
                        self.socks[c].peer_closed = true;
                        self.socks[c].hup = true;
                        self.wake_on(Wait::Sock(c));
                    }
                }
                if let Some(k) = self.socks[i].key.take() {
                    let k = Self::name_key(self.socks[i].net_ns, &k);
                    if self.names.get(&k) == Some(&i) {
                        self.names.remove(&k);
                    }
                }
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
            if let Some(i) = r.or(w) {
                let q = &mut self.pipes[i];
                if q.readers == 0 {
                    q.buf = VecDeque::new();
                }
                if q.readers + q.writers == 0 {
                    (q.seen_r, q.seen_w) = (false, false);
                }
                self.wake_on(Wait::Pipe(i));
            }
        }
    }

    /// A `CLONE_VFORK` child exec'd or exited: its parent may run again.
    fn vfork_done(&mut self, child: Pid) {
        self.wake_on(Wait::VFork(child));
    }

    /// Create a process running `path` with fds 0-2 on the console.
    pub fn spawn(&mut self, path: &str, argv: &[String], envp: &[String]) -> Result<Pid, i64> {
        self.spawn_on(path, argv, envp, 0)
    }

    /// Create a process running `path` in a session of its own on terminal `tty` (0: the console).
    pub fn spawn_on(&mut self, path: &str, argv: &[String], envp: &[String], tty: usize) -> Result<Pid, i64> {
        let mut mem = UserMem::new();
        let seed = self.rand_u64();
        let l = self.load(&MountNs::default(), &mut mem, path, argv, envp, seed)?;
        let regs = Regs { rip: l.entry, rsp: l.sp, rflags: 0x202, ..Regs::default() };
        let pid = self.spawn_image(mem, regs, l.exe, argv)?;
        let mut p = self.procs.remove(&pid).unwrap();
        (p.env, p.auxv) = (Rc::new(envp.to_vec()), Rc::new(l.auxv));
        if tty != 0 {
            let f = self.new_fd(FKind::Tty(tty), 2);
            for i in 0..3 {
                if let Some(old) = p.fds.insert(i, FdEnt { file: f.clone(), cloexec: false }) {
                    self.release(old.file);
                }
            }
        }
        self.take_terminal(&mut p, tty);
        self.procs.insert(pid, p);
        Ok(pid)
    }

    /// Builds the image of program `path` as seen in mount namespace `ns`; its pages are the page cache's.
    fn load(&mut self, ns: &MountNs, mem: &mut UserMem, path: &str, argv: &[String], envp: &[String], seed: u64) -> Result<loader::Loaded, i64> {
        // The loader reads files through the namespace; pages come from the cache under the real path.
        let files = loader::images(&mut crate::mountns::NsFs { fs: &mut self.fs, ns }, path)?;
        let mut bufs = Vec::new();
        for f in files {
            let real = if ns.is_empty() { f.clone() } else { ns.translate(&f) };
            bufs.push((f, self.cached_file(&real)?));
        }
        loader::load_cached(&mut crate::mountns::NsFs { fs: &mut self.fs, ns }, mem, path, argv, envp, seed, &bufs)
    }

    /// A process with nothing in it, to stand in for one that is being changed.
    fn blank_process(&self, pid: Pid) -> Process {
        Process {
            pid, ppid: 0, mem: Space::new(UserMem::new()), fds: BTreeMap::new(), cwd: "/".into(), exe: String::new(), argv: Vec::new(), env: Default::default(), auxv: Default::default(),
            acts: vec![SigAct::default(); 65], threads: Vec::new(), pending: 0, infos: Vec::new(), stopped: false, report: None, alarms: BTreeMap::new(), pgid: pid, sid: pid, ctty: None,
            pdeath: 0, subreaper: false, nice: 0, front: false, child_ns: 0, start_ns: self.now_ns, peak: (0, 0), limits: BTreeMap::new(), shm: BTreeMap::new(), exit: None, umask: 0o022, fmaps: Vec::new(),
            nofile: rlimit(7), mnt_ns: self.root_ns.clone(), userns: false, hostname: "loos".into(), child_pid_ns: self.root_pid_ns.clone(), local_pid: pid,
            uid: crate::fs::USER_ID, gid: crate::fs::USER_ID, uid_map: Vec::new(), gid_map: Vec::new(), outside: (0, 0), setgroups: true, user_limit: 15000, caps: (0, 0),
            pid_ns: self.root_pid_ns.clone(), net_ns: 0, ipc_ns: 0, fs_group: 0, cpu_ns: 0, gpu_ns: 0, io_read: 0, io_write: 0,
        }
    }

    /// Create a process from an address space another loader built (e.g. LoOS Prism's Mach-O
    /// loader), with fds 0-2 on the console and one thread starting at `regs`.
    pub fn spawn_image(&mut self, mut mem: UserMem, regs: Regs, exe: String, argv: &[String]) -> Result<Pid, i64> {
        self.map_clock_page(&mut mem)?;
        let pid = self.alloc_id();
        let tty = self.new_fd(FKind::Tty(0), 2);
        let fds = (0..3).map(|i| (i, FdEnt { file: tty.clone(), cloexec: false })).collect();
        let blank = self.blank_process(pid);
        self.procs.insert(pid, Process { mem: Space::new(mem), fds, exe, argv: argv.to_vec(), threads: vec![pid], ..blank });
        self.add_thread(Thread::new(pid, pid, regs));
        Ok(pid)
    }

    /// Safety-net poller sweeps so far (each re-runs every blocked poll/epoll wait).
    pub fn sweeps(&self) -> u64 {
        self.sweeps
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
        // A mapped page past the end of its file.
        let sig = if vector == 14 && self.procs.get(&pid).is_some_and(|p| p.mem.past_file(cr2)) { 7 } else { sig };
        self.force_signal(tid, SigInfo::kernel(sig));
    }

    /// Sends the thread a signal about something it did itself. One it cannot take (blocked, e.g. inside its own SIGSEGV
    /// handler, or ignored) kills the process, as Linux's force_sig_fault does: going on would repeat it forever.
    fn force_signal(&mut self, tid: Pid, info: SigInfo) {
        let Some(t) = self.threads.get(&tid) else { return };
        let (pid, sig) = (t.pid, info.signo);
        let bit = 1u64 << (sig - 1);
        let blocked = t.sigmask & bit != 0;
        if let Some(p) = self.procs.get_mut(&pid) {
            if blocked || p.acts[sig as usize].handler == 1 {
                p.acts[sig as usize] = SigAct::default();
                self.threads.get_mut(&tid).unwrap().sigmask &= !bit;
            }
        }
        self.send_info(pid, Some(tid), info);
    }

    fn futex_wake(&mut self, pid: Pid, addr: u64, n: usize) -> usize {
        let mut woken = 0;
        while woken < n {
            // First come, first served.
            let Some(&tid) = self.waiters.get(&Wait::Futex(pid, addr)).and_then(|w| w.first()) else { break };
            self.threads.get_mut(&tid).unwrap().regs.rax = 0;
            self.resume(tid);
            woken += 1;
        }
        // A `futex_waitv` waiter counts as one waiter for any of its keys.
        if woken < n && !self.futex_sets.is_empty() {
            let sets: Vec<(u32, Pid, usize)> = self.futex_sets.iter().filter_map(|(id, (tid, keys))| Some((*id, *tid, keys.iter().position(|k| *k == (pid, addr))?))).collect();
            for (id, tid, index) in sets.into_iter().take(n - woken) {
                self.futex_sets.remove(&id);
                if let Some(t) = self.threads.get_mut(&tid) {
                    t.regs.rax = index as u64;
                    self.resume(tid);
                    woken += 1;
                }
            }
        }
        woken
    }

    /// Execute a syscall for `tid`. The result is also written to the thread's RAX.
    pub fn syscall(&mut self, tid: Pid, nr: u64, a: [u64; 6]) -> Sys {
        if let Some(t) = self.threads.get_mut(&tid) {
            (t.in_call, t.restart, t.resume_deadline) = (Some(nr), None, None);
        }
        let r = match self.confine(tid, nr, ARCH_X86_64, &a) {
            Some(r) => r,
            None => self.syscall_inner(tid, nr, a),
        };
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
                pid.and_then(|pid| self.process_mut(pid).and_then(|p| Self::sock_key(&mut p.mem, a[1], a[2]).ok()))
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
            let line = format!("{}.{:03} [{tid}] {name}#{nr}({:#x}, {:#x}, {:#x}, {:#x}, {:#x}, {:#x}){shown} = {r:?}\n", self.now_ns / 1_000_000_000, self.now_ns / 1_000_000 % 1000, a[0], a[1], a[2], a[3], a[4], a[5]);
            self.console_out.extend(line.as_bytes());
        }
        if r == Sys::Blocked {
            self.interrupt_if_pending(tid);
        }
        self.drain();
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
                let v = match core::mem::take(&mut t.partial) {
                    0 => v,
                    before => before as i64 + v.max(0),
                };
                t.regs.rax = v as u64;
            }
        }
        r
    }

    // ----- helpers -----

    /// The processors programs can have, as bits.
    fn all_cpus(&self) -> u64 {
        let n = self.cpus.clamp(1, 64);
        if n == 64 { u64::MAX } else { (1u64 << n) - 1 }
    }

    fn ns_node(p: &Process, abs: &str) -> Option<(NsKind, usize)> {
        Self::ns_mounted(p, abs).or_else(|| Self::ns_link(p, abs))
    }

    /// A namespace that is mounted as a file ([`NSFS`]). Only what a mount shows counts: nobody gets one by its number.
    fn ns_mounted(p: &Process, abs: &str) -> Option<(NsKind, usize)> {
        let (kind, id) = abs.strip_prefix(NSFS)?.split_once('/')?;
        let shown = p.mnt_ns.borrow().entries.iter().any(|m| m.source == abs);
        Some((NsKind::named(kind)?, id.parse().ok()?)).filter(|_| shown)
    }

    /// `/proc/self/ns/user` and its like: a link to a namespace.
    fn ns_link(p: &Process, abs: &str) -> Option<(NsKind, usize)> {
        let rest = abs.strip_prefix("/proc/")?;
        let (who, kind) = rest.split_once("/ns/")?;
        if who != "self" && who != "thread-self" && who.parse::<Pid>().ok() != Some(p.pid) && who.parse::<Pid>().ok() != Some(p.local_pid) {
            return None;
        }
        let kind = NsKind::named(kind)?;
        let id = match kind {
            NsKind::Mnt => Rc::as_ptr(&p.mnt_ns) as usize,
            NsKind::Pid => Rc::as_ptr(&p.child_pid_ns) as usize,
            NsKind::Net => p.net_ns as usize,
            NsKind::Ipc => p.ipc_ns as usize,
            _ => p.pid as usize,
        };
        Some((kind, id))
    }

    /// The system's path for `path` as `p` says it.
    fn path_for(&mut self, p: &Process, dirfd: i32, path: &str, follow: bool) -> Result<String, i64> {
        Ok(self.find(p, dirfd, path, follow)?.0)
    }

    /// The same for a call that changes what is there: not on a read-only mount.
    fn path_to_change(&mut self, p: &Process, dirfd: i32, path: &str, follow: bool) -> Result<String, i64> {
        let (real, seen) = self.find(p, dirfd, path, follow)?;
        if seen.is_some_and(|s| p.mnt_ns.borrow().read_only(&s)) { err(EROFS) } else { Ok(real) }
    }

    /// The same for the name of something new: what exists already is an error of its own.
    fn path_to_make(&mut self, p: &Process, dirfd: i32, path: &str, follow: bool) -> Result<String, i64> {
        let real = self.path_for(p, dirfd, path, follow)?;
        if self.stat_abs(p, &real).is_ok() { Ok(real) } else { self.path_to_change(p, dirfd, path, follow) }
    }

    /// `/proc/self/fd/N` and what is below it, if that is an open folder, or a file: where it leads.
    fn through_fd(p: &Process, real: &str) -> Option<(String, Option<String>)> {
        let rest = real.strip_prefix("/proc/")?.split_once("/fd/").filter(|(who, _)| matches!(*who, "self" | "thread-self") || who.parse() == Ok(p.pid))?.1;
        let (n, below) = rest.split_once('/').unwrap_or((rest, ""));
        let f = p.fds.get(&n.parse().ok()?)?.file.borrow();
        let (FKind::Dir(d) | FKind::Reg(d) | FKind::Place(d)) = &f.kind else { return None };
        let seen = f.seen.as_ref().filter(|_| !p.mnt_ns.borrow().is_empty());
        Some((normalize(d, below), seen.map(|s| normalize(s, below))))
    }

    /// The system's path, and the place in the mount namespace if `p` is in one of its own.
    fn find(&mut self, p: &Process, dirfd: i32, path: &str, follow: bool) -> Result<(String, Option<String>), i64> {
        let (real, seen) = self.find_link(p, dirfd, path, follow)?;
        if real.starts_with("/proc/") && real.contains("/fd/") && (follow || real.matches('/').count() > 4) {
            if let Some((d, s)) = Self::through_fd(p, &real).filter(|(d, _)| in_system(d) || self.fs.lstat(d).is_ok_and(|s| s.kind != Kind::File)) {
                return match s {
                    // Below it there may be links and mounts.
                    Some(s) => self.find_link(p, AT_FDCWD, &s, follow),
                    None if in_system(&d) => Ok((d, None)),
                    None => Ok((resolve(&mut self.fs, "/", &d, follow)?, None)),
                };
            }
        }
        Ok((real, seen))
    }

    fn find_link(&mut self, p: &Process, dirfd: i32, path: &str, follow: bool) -> Result<(String, Option<String>), i64> {
        if path.is_empty() {
            return err(ENOENT);
        }
        let ns = p.mnt_ns.borrow().clone();
        let base = if path.starts_with('/') || dirfd == AT_FDCWD {
            p.cwd.clone()
        } else {
            let f = p.fds.get(&dirfd).ok_or(EBADF)?.file.borrow();
            let FKind::Dir(d) = &f.kind else { return err(ENOTDIR) };
            match &f.seen {
                Some(s) if !ns.is_empty() => s.clone(),
                _ if ns.is_empty() => d.clone(),
                // A folder that has no place in the namespace: from there on it is the system's.
                _ => {
                    let d = d.clone();
                    drop(f);
                    let whole = normalize(&d, path);
                    let real = if in_system(&whole) { self.system_link(p, whole, follow) } else { resolve(&mut self.fs, &d, path, follow)? };
                    return Ok((real, None));
                }
            }
        };
        let normalized = normalize(&base, path);
        if ns.is_empty() {
            let real = if in_system(&normalized) { self.system_link(p, normalized, follow) } else { resolve(&mut self.fs, &base, path, follow)? };
            return Ok((real, None));
        }
        let mapped = ns.translate(&normalized);
        if in_system(&mapped) {
            return Ok((self.system_link(p, mapped, follow), Some(normalized)));
        }
        // Links inside a bound tree point inside the namespace, so resolve there and translate last.
        let seen = resolve(&mut crate::mountns::NsFs { fs: &mut self.fs, ns: &ns }, &base, path, follow)?;
        let real = ns.translate(&seen);
        Ok((if in_system(&real) { self.system_link(p, real, follow) } else { real }, Some(seen)))
    }

    /// Follows the links the system itself has: `/dev/fd`, `/dev/stdin`, `/proc/PID/cwd`, `/proc/mounts`.
    fn system_link(&self, p: &Process, path: String, follow: bool) -> String {
        if let Some(rest) = path.strip_prefix("/dev/fd/") {
            return format!("/proc/self/fd/{rest}");
        }
        if follow {
            match path.as_str() {
                "/dev/stdin" => return "/proc/self/fd/0".into(),
                "/dev/stdout" => return "/proc/self/fd/1".into(),
                "/dev/stderr" => return "/proc/self/fd/2".into(),
                "/dev/fd" => return "/proc/self/fd".into(),
                _ => {}
            }
        }
        if let Some((q, rest)) = self.proc_of(p, &path) {
            for (name, target) in [("cwd", q.cwd.as_str()), ("root", "/")] {
                if let Some(below) = rest.strip_prefix(name).filter(|r| r.starts_with('/') || r.is_empty() && follow) {
                    return normalize("/", &format!("{target}{below}"));
                }
            }
        }
        path
    }

    fn stat_abs(&mut self, p: &Process, path: &str) -> Result<Stat, i64> {
        let special = |ino: u64, kind: Kind, mode: u32| Stat { ino, kind, mode, size: 0, nlink: 1, uid: p.uid, gid: p.gid, mtime: 0, rdev: 0 };
        if let Some(st) = Self::device_stat(path) {
            return Ok(st);
        }
        if let Some(i) = path.strip_prefix("/dev/pts/").and_then(|i| i.parse::<usize>().ok()) {
            return if self.pts().contains(&i) { Ok(self.tty_stat(i)) } else { err(ENOENT) };
        }
        if path == "/run/user/1000/wayland-0" {
            return Ok(special(17, Kind::Socket, 0o777));
        }
        if let Some(&(i, mode)) = self.fifos.get(path) {
            return Ok(special(0x5_0000 + i as u64, Kind::Fifo, mode));
        }
        if Self::ns_mounted(p, path).is_some() {
            return Ok(special(14, Kind::File, 0o444));
        }
        if let Some((kind, _)) = Self::ns_link(p, path) {
            return Ok(Stat { size: kind.name().len() as u64 + 12, ..special(14, Kind::Symlink, 0o777) });
        }
        if self.bound_socket(path).is_some() {
            return Ok(Stat { ino: 19, kind: Kind::Socket, mode: 0o755, size: 0, nlink: 1, uid: 1000, gid: 1000, mtime: 0, rdev: 0 });
        }
        if let Some(d) = self.generated(p, path) {
            return Ok(Stat { ino: 7, kind: Kind::File, mode: 0o444, size: d.len() as u64, nlink: 1, uid: 0, gid: 0, mtime: 0, rdev: 0 });
        }
        if self.proc_link(p, path).is_some() {
            return Ok(special(8, Kind::Symlink, 0o777));
        }
        if let Some(f) = Self::proc_fd(p, path) {
            return match &f?.borrow().kind {
                FKind::Reg(target) | FKind::Dir(target) if !in_system(target) => self.fs.lstat(target),
                k => Ok(self.kind_stat(k)),
            };
        }
        if in_system(path) && !path.starts_with("/dev/shm") {
            if let Some(list) = self.virtual_dir(p, path) {
                return Ok(Stat { nlink: 2 + list.iter().filter(|e| e.2 == 4).count() as u64, ..special(0x6_0000 + path.len() as u64, Kind::Dir, 0o555) });
            }
        }
        let st = self.fs.lstat(path)?;
        Ok(self.linked_stat(path, st))
    }

    /// `/proc/PID/exe` and its like: where they point.
    fn proc_link(&self, p: &Process, path: &str) -> Option<String> {
        if let Some(to) = self.gpu_link(path) {
            return Some(to.into());
        }
        match path {
            "/proc/self" => return Some(p.pid.to_string()),
            "/proc/thread-self" => return Some(format!("{}/task/{}", p.pid, p.pid)),
            "/proc/mounts" | "/dev/fd" => return Some(if path == "/dev/fd" { "/proc/self/fd".into() } else { "self/mounts".into() }),
            "/dev/stdin" => return Some("/proc/self/fd/0".into()),
            "/dev/stdout" => return Some("/proc/self/fd/1".into()),
            "/dev/stderr" => return Some("/proc/self/fd/2".into()),
            _ => {}
        }
        let (q, rest) = self.proc_of(p, path)?;
        match rest {
            "exe" => Some(q.exe.clone()),
            "cwd" => Some(q.cwd.clone()),
            "root" => Some("/".into()),
            _ => None,
        }
    }

    fn tty_stat(&self, i: usize) -> Stat {
        if i == 0 {
            return Self::device_stat("/dev/tty").unwrap();
        }
        Stat { ino: 0x3_0000 + i as u64, kind: Kind::Char, mode: 0o620, size: 0, nlink: 1, uid: crate::fs::USER_ID, gid: 5, mtime: 0, rdev: crate::fs::makedev(136, i as u64) }
    }

    /// `stat` of an open file that is not in a file system.
    fn kind_stat(&self, k: &FKind) -> Stat {
        let special = |ino: usize, kind: Kind| Stat { ino: ino as u64, kind, mode: 0o600, size: 0, nlink: 1, uid: crate::fs::USER_ID, gid: crate::fs::USER_ID, mtime: 0, rdev: 0 };
        let device = |p| Self::device_stat(p).unwrap();
        match k {
            FKind::Gen(d) => Stat { mode: 0o444, size: d.len() as u64, ..special(7, Kind::File) },
            FKind::PipeR(i) | FKind::PipeW(i) => special(0x5_0000 + i, Kind::Fifo),
            FKind::Sock(i) => Stat { mode: 0o777, ..special(0x10_0000 + i, Kind::Socket) },
            FKind::Dir(_) => Stat { mode: 0o555, ..special(0x6_0000, Kind::Dir) },
            FKind::NtSync | FKind::NtSyncObj(_) => device("/dev/ntsync"),
            FKind::SndControl => device("/dev/snd/controlC0"),
            FKind::Pcm(_) => device("/dev/snd/pcmC0D0p"),
            FKind::Dri(d) => device(if d.borrow().minor() == 0 { "/dev/dri/card0" } else { "/dev/dri/renderD128" }),
            FKind::DmaBuf(b) => Stat { size: b.len(), ..special(0x40_0000 + b.number() as usize, Kind::File) },
            FKind::Null => device("/dev/null"),
            FKind::Zero => device("/dev/zero"),
            FKind::Full => device("/dev/full"),
            FKind::Random => device("/dev/urandom"),
            FKind::Tty(i) => self.tty_stat(*i),
            FKind::Ptm(_) => device("/dev/ptmx"),
            _ => special(13, Kind::File), // anonymous inodes
        }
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
            "/dev/full" => (6, 1, 7, 0o666),
            "/dev/ptmx" | "/dev/pts/ptmx" => (7, 5, 2, 0o666),
            "/dev/random" => (8, 1, 8, 0o666),
            "/dev/urandom" => (9, 1, 9, 0o666),
            "/dev/tty" => (11, 5, 0, 0o666),
            "/dev/console" => (12, 5, 1, 0o620),
            "/dev/ntsync" => (14, 10, 261, 0o666),
            "/dev/dri/card0" => (15, 226, 0, 0o666),
            "/dev/dri/renderD128" => (16, 226, 128, 0o666),
            "/dev/snd/controlC0" => (17, 116, 0, 0o666),
            "/dev/snd/pcmC0D0p" => (18, 116, 16, 0o666),
            _ => return None,
        };
        Some(Stat { ino, kind: Kind::Char, mode, size: 0, nlink: 1, uid: 0, gid: 0, mtime: 0, rdev: crate::fs::makedev(major, minor) })
    }

    fn stat_open(&mut self, p: &Process, f: &FileRef) -> Result<Stat, i64> {
        let path = match &f.borrow().kind {
            FKind::Reg(x) | FKind::Dir(x) | FKind::Place(x) => x.clone(),
            k => return Ok(self.kind_stat(k)),
        };
        let mut st = self.stat_abs(p, &path)?;
        if self.unlinked_open.contains_key(&path) {
            st.nlink = 0;
        }
        Ok(st)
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
        b[0..4].copy_from_slice(&0x17ffu32.to_le_bytes()); // the basic ones, and STATX_MNT_ID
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
        b[144..152].copy_from_slice(&21u64.to_le_bytes()); // stx_mnt_id, as mountinfo has it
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
            FKind::Reg(path) | FKind::Dir(path) | FKind::Place(path) => path.clone(),
            FKind::Sock(i) => format!("socket:[{}]", 10000 + i),
            FKind::PipeR(i) | FKind::PipeW(i) => format!("pipe:[{}]", 20000 + i),
            FKind::Null => "/dev/null".into(),
            FKind::Tty(0) => "/dev/tty".into(),
            FKind::Tty(i) => format!("/dev/pts/{i}"),
            FKind::Ptm(_) => "/dev/ptmx".into(),
            FKind::Full => "/dev/full".into(),
            FKind::Zero => "/dev/zero".into(),
            FKind::Random => "/dev/urandom".into(),
            FKind::SignalFd(_) => "anon_inode:[signalfd]".into(),
            FKind::Notify(_) => "anon_inode:inotify".into(),
            FKind::PidFd(_) => "anon_inode:[pidfd]".into(),
            FKind::EventFd(_) => "anon_inode:[eventfd]".into(),
            FKind::TimerFd(_) => "anon_inode:[timerfd]".into(),
            FKind::Epoll(_) => "anon_inode:[eventpoll]".into(),
            FKind::NtSync | FKind::NtSyncObj(_) => "anon_inode:[ntsync]".into(),
            FKind::SndControl => "/dev/snd/controlC0".into(),
            FKind::Pcm(_) => "/dev/snd/pcmC0D0p".into(),
            FKind::Dri(d) => if d.borrow().minor() == 0 { "/dev/dri/card0" } else { "/dev/dri/renderD128" }.into(),
            FKind::DmaBuf(_) => "/dmabuf:".into(),
            FKind::SyncFile(_) => "anon_inode:sync_file".into(),
            FKind::Ns(k, id) => format!("{}:[{}]", k.name(), id),
            FKind::Map(_) => "/proc/self/uid_map".into(),
            _ => "anon_inode:[loos]".into(),
        }
    }

    /// Opens `abs` under a new number, for the call `nr(a)`.
    fn open_fd(&mut self, p: &mut Process, tid: Pid, nr: u64, a: [u64; 6], abs: &str, flags: u32, mode: u32) -> Result<Sys, i64> {
        let f = match self.fifo_opens.remove(&tid) {
            Some(waited) => Ok(waited),
            None => {
                let f = self.open_path(p, abs, flags, mode)?;
                // A FIFO opens when both sides are there, unless O_NONBLOCK or O_RDWR.
                match self.fifos.get(abs).map(|(i, _)| (*i, self.other_side(&f, *i))) {
                    Some((i, (0, opened))) if flags & 0o4003 < 2 => Ok((f, i, opened)),
                    _ => Err(f),
                }
            }
        };
        let f = match f {
            Ok((f, i, seen)) if self.other_side(&f, i).1 == seen => {
                self.fifo_opens.insert(tid, (f, i, seen));
                return Ok(self.block(tid, Wait::Fifo(i), nr, a, None, true));
            }
            Ok((f, ..)) | Err(f) => f,
        };
        let fd = self.alloc_fd(p, 0)?;
        p.fds.insert(fd, FdEnt { file: f, cloexec: flags & 0o2000000 != 0 });
        Ok(Sys::Ret(i64::from(fd)))
    }

    /// `openat2`: where `path` leads from folder `dirfd` without leaving it (`RESOLVE_BENEATH`), as if that were the root
    /// (`RESOLVE_IN_ROOT`), or without links (`RESOLVE_NO_SYMLINKS`). Relative to the folder, and free of links.
    fn confined(&mut self, p: &Process, dirfd: i32, path: &str, how: u64, follow: bool) -> Result<String, i64> {
        let (no_links, beneath) = (how & 4 != 0, how & 8 != 0);
        if beneath && path.starts_with('/') {
            return err(EXDEV);
        }
        if how & 0x18 == 0 && path.starts_with('/') {
            // Only links matter: from the root on.
            let real = self.path_for(p, AT_FDCWD, path, follow)?;
            return if real == normalize("/", path) { Ok(real) } else { err(ELOOP) };
        }
        let mut todo: VecDeque<String> = path.split('/').filter(|c| !c.is_empty() && *c != ".").map(String::from).collect();
        let (mut at, mut links): (Vec<String>, u32) = (Vec::new(), 0);
        while let Some(c) = todo.pop_front() {
            if c == ".." {
                if at.pop().is_none() && beneath {
                    return err(EXDEV);
                }
                continue;
            }
            at.push(c);
            if todo.is_empty() && !follow {
                break;
            }
            let real = self.path_for(p, dirfd, &at.join("/"), false)?;
            if self.stat_abs(p, &real).map(|s| s.kind) != Ok(Kind::Symlink) {
                continue;
            }
            links += 1;
            if no_links || links > 40 {
                return err(ELOOP);
            }
            let target = self.fs.readlink(&real)?;
            at.pop();
            if target.starts_with('/') {
                if beneath {
                    return err(EXDEV);
                }
                at.clear();
            }
            target.split('/').filter(|c| !c.is_empty() && *c != ".").rev().for_each(|c| todo.push_front(c.into()));
        }
        Ok(if at.is_empty() { ".".into() } else { at.join("/") })
    }

    #[allow(clippy::too_many_arguments)]
    fn open_at(&mut self, p: &mut Process, tid: Pid, nr: u64, a: [u64; 6], dirfd: i32, path: &str, flags: u32, mode: u32) -> Result<Sys, i64> {
        let (abs, seen) = self.find(p, dirfd, path, flags & 0o400000 == 0)?;
        if let Some(s) = seen.as_deref().filter(|_| !in_system(&abs)) {
            // On a read-only mount: no writing, and nothing new.
            let changes = flags & 0o1003 != 0 && flags & 0o10000000 == 0 || flags & 0o100 != 0 && self.fs.lstat(&abs).is_err();
            if changes && p.mnt_ns.borrow().read_only(s) {
                let there = self.fs.lstat(&abs).is_ok();
                return err(if there && flags & 0o300 == 0o300 { EEXIST } else if !there && flags & 0o100 == 0 { ENOENT } else { EROFS });
            }
        }
        let r = self.open_fd(p, tid, nr, a, &abs, flags, mode)?;
        if let (Sys::Ret(fd), Some(_)) = (r, &seen) {
            if let Some(f) = p.fds.get(&(fd as i32)) {
                f.file.borrow_mut().seen = seen;
            }
        }
        Ok(r)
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
        if flags & 0o10000000 != 0 {
            let kind = self.stat_abs(p, abs)?.kind;
            if !matches!(kind, Kind::File | Kind::Dir) && (kind != Kind::Symlink || flags & 0o400000 != 0) {
                return Ok(self.new_fd(FKind::Place(abs.into()), flags));
            }
        }
        if let Some(&(i, _)) = self.fifos.get(abs) {
            return self.open_fifo(i, flags);
        }
        if let Some(f) = self.open_tty(p, abs, flags) {
            return f;
        }
        if flags & 0o20000000 != 0 {
            // O_TMPFILE: a file without a name.
            if self.stat_abs(p, abs)?.kind != Kind::Dir || acc == 0 {
                return err(EINVAL);
            }
            let hidden = self.hidden_name(abs)?;
            self.fs.create(&hidden, mode & !p.umask & 0o7777)?;
            self.unlinked_open.insert(hidden.clone(), 1);
            return Ok(self.new_fd(FKind::Reg(hidden), flags & !0o20200000));
        }
        if let Some((kind, id)) = Self::ns_node(p, abs) {
            return Ok(self.new_fd(FKind::Ns(kind, id), flags));
        }
        if let Some(kind) = match abs {
            "/proc/self/uid_map" => Some(MapKind::Uid),
            "/proc/self/gid_map" => Some(MapKind::Gid),
            "/proc/self/setgroups" => Some(MapKind::Setgroups),
            "/proc/sys/user/max_user_namespaces" if acc != 0 => Some(MapKind::UserLimit),
            _ => None,
        } {
            return Ok(self.new_fd(FKind::Map(kind), flags));
        }
        let kind = match abs {
            // Who is ended first when memory runs out is for the system to say; programs may have a wish.
            _ if acc != 0 && abs.starts_with("/proc/") && abs.ends_with("/oom_score_adj") => Some(FKind::Null),
            "/dev/null" => Some(FKind::Null),
            "/dev/zero" => Some(FKind::Zero),
            "/dev/full" => Some(FKind::Full),
            "/dev/urandom" | "/dev/random" => Some(FKind::Random),
            "/dev/ntsync" => Some(FKind::NtSync),
            "/dev/snd/controlC0" if self.has_sound() => Some(FKind::SndControl),
            "/dev/snd/pcmC0D0p" if self.has_sound() => Some(self.open_pcm()?),
            "/dev/dri/card0" => Some(self.open_drm(0)),
            "/dev/dri/renderD128" => Some(self.open_drm(128)),
            _ => self.generated(p, abs).map(FKind::Gen),
        };
        if let Some(k) = kind {
            return Ok(self.new_fd(k, flags));
        }
        if in_system(abs) && !abs.starts_with("/dev/shm") && self.virtual_dir(p, abs).is_some() {
            return if acc == 0 { Ok(self.new_fd(FKind::Dir(abs.to_string()), flags)) } else { err(EISDIR) };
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
                self.notify(abs, IN_CREATE);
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
                    self.truncate_file(abs, 0)?;
                }
                self.opened(abs);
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
        let mut free = min.max(0);
        for &used in p.fds.range(free..).map(|(k, _)| k) {
            if used != free {
                break;
            }
            free += 1;
        }
        if free < lim { Ok(free) } else { err(EMFILE) }
    }

    fn do_read(&mut self, p: &mut Process, tid: Pid, nr: u64, a: [u64; 6], f: &FileRef, buf: u64, count: u64, at: Option<u64>) -> Result<Sys, i64> {
        // Regular files fill the whole request, as on Linux (up to MAX_RW_COUNT); programs such as
        // Electron's asar reader rely on it. Streams return what they have, at most 1 MiB at a time.
        let reg = match &f.borrow().kind {
            FKind::Reg(path) => Some((path.clone(), at.unwrap_or(f.borrow().off))),
            _ => None,
        };
        if f.borrow().flags & 3 == 1 {
            return err(EBADF);
        }
        let is_reg = reg.is_some();
        let count = match reg {
            Some(_) if count <= 1 << 16 => count, // not worth asking how much there is
            Some((path, off)) => {
                // A mapped file's newest bytes (and length) may still be in the page cache.
                let cached = self.page_cache.get(&path).map_or(0, |b| b.borrow().len() as u64);
                let size = self.fs.lstat(&path).map_or(0, |s| s.size).max(cached);
                count.min(size.saturating_sub(off).max(1)).min(0x7fff_f000)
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
            if sk.rx.is_empty() && sk.msgs.is_empty() {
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
                    let n = match self.page_cache.get(&path) {
                        // Cached (mapped now or before): the cache is the newest, and nearest.
                        Some(b) => b.borrow_mut().read_file(off as usize, &mut data),
                        None => self.fs.read(&path, off, &mut data)?,
                    };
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
                FKind::DmaBuf(_) | FKind::SyncFile(_) => return err(EINVAL),
                FKind::Place(_) => return err(EBADF),
                FKind::Ns(_, _) => return err(EINVAL),
                FKind::Map(k) => {
                    let s = match k {
                        MapKind::Uid => map_text(&p.uid_map),
                        MapKind::Gid => map_text(&p.gid_map),
                        MapKind::UserLimit => format!("{}\n", p.user_limit),
                        MapKind::Setgroups => String::from(if p.setgroups { "allow\n" } else { "deny\n" }),
                    };
                    let o = (off as usize).min(s.len());
                    let n = count.min(s.len() - o);
                    data[..n].copy_from_slice(&s.as_bytes()[o..o + n]);
                    n
                }
                FKind::Zero | FKind::Full => count,
                FKind::Random => {
                    drop(fb);
                    for c in data.chunks_mut(8) {
                        let r = self.rand_u64().to_le_bytes();
                        c.copy_from_slice(&r[..c.len()]);
                    }
                    fb = f.borrow_mut();
                    count
                }
                FKind::Tty(i) => {
                    let i = *i;
                    drop(fb);
                    return self.tty_read(p, tid, nr, a, i, buf, count, flags & 0o4000 != 0);
                }
                FKind::Ptm(i) => {
                    let i = *i;
                    drop(fb);
                    return match self.ptm_read(tid, nr, a, i, count, flags & 0o4000 != 0)? {
                        Ok(d) => {
                            p.mem.write(buf, &d)?;
                            Ok(Sys::Ret(d.len() as i64))
                        }
                        Err(asleep) => Ok(asleep),
                    };
                }
                FKind::SignalFd(mask) => {
                    let mask = *mask;
                    drop(fb);
                    if count < 128 {
                        return err(EINVAL);
                    }
                    let Some(info) = self.take_from(p, tid, mask) else {
                        return if flags & 0o4000 != 0 { err(EAGAIN) } else { Ok(self.block(tid, Wait::Signal, nr, a, None, true)) };
                    };
                    // struct signalfd_siginfo
                    let mut b = [0u8; 128];
                    for (at, v) in [(0, info.signo), (8, info.code as u32), (12, info.pid), (16, info.uid), (40, info.value as u32), (44, info.value as u32)] {
                        b[at..at + 4].copy_from_slice(&v.to_le_bytes());
                    }
                    b[48..56].copy_from_slice(&info.value.to_le_bytes());
                    p.mem.write(buf, &b)?;
                    return Ok(Sys::Ret(128));
                }
                FKind::Notify(i) => {
                    let i = *i;
                    drop(fb);
                    return match self.notify_read(i, count)? {
                        Some(d) => {
                            p.mem.write(buf, &d)?;
                            Ok(Sys::Ret(d.len() as i64))
                        }
                        None if flags & 0o4000 != 0 => err(EAGAIN),
                        None => Ok(self.block(tid, Wait::Notify(i), nr, a, None, true)),
                    };
                }
                FKind::PidFd(_) => return err(EINVAL),
                FKind::PipeR(i) => {
                    let i = *i;
                    drop(fb);
                    let pipe = &mut self.pipes[i];
                    if pipe.buf.is_empty() {
                        if pipe.writers == 0 && pipe.seen_w {
                            return Ok(Sys::Ret(0));
                        }
                        if flags & 0o4000 != 0 {
                            return err(EAGAIN);
                        }
                        return Ok(self.block(tid, Wait::Pipe(i), nr, a, None, true));
                    }
                    let n = count.min(pipe.buf.len());
                    take_bytes(&mut pipe.buf, &mut data[..n]);
                    pipe.gen += 1;
                    self.wake_on(Wait::Pipe(i));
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
                    self.wake_on(Wait::Event(i));
                    data[..8].copy_from_slice(&out.to_le_bytes());
                    fb = f.borrow_mut();
                    8
                }
                FKind::PipeW(_) | FKind::Sock(_) | FKind::Epoll(_) => return err(EBADF),
                FKind::NtSync | FKind::NtSyncObj(_) | FKind::Pcm(_) => return err(EINVAL),
                FKind::SndControl => return err(EAGAIN), // no events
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
        if f.borrow().flags & 3 == 0 && !matches!(f.borrow().kind, FKind::Sock(_) | FKind::EventFd(_) | FKind::Map(_)) {
            return err(EBADF);
        }
        let count = count.min(if matches!(f.borrow().kind, FKind::Reg(_)) { 16 << 20 } else { 1 << 20 }) as usize;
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
                    return self.broken_pipe(p, tid, nr, a);
                }
                let n = net.tcp_send(h, &data).map_err(|_| EPIPE)?;
                self.net_dirty = true;
                if n == 0 && !data.is_empty() {
                    if flags & 0o4000 != 0 {
                        return err(EAGAIN);
                    }
                    return Ok(self.block(tid, Wait::Sock(i), nr, a, None, true));
                }
                return Ok(Sys::Ret(n as i64));
            }
            let Some(pe) = self.socks[i].peer else { return err(ENOTCONN) };
            if self.socks[pe].closed || self.socks[i].hup || self.socks[i].shut {
                return self.broken_pipe(p, tid, nr, a);
            }
            let room = PIPE_CAP.saturating_sub(self.socks[pe].rx.len());
            if room == 0 || self.socks[pe].packet && data.len() > room && !self.socks[pe].rx.is_empty() {
                if flags & 0o4000 != 0 {
                    return err(EAGAIN);
                }
                return Ok(self.block(tid, Wait::Sock(pe), nr, a, None, true));
            }
            let n = if self.socks[pe].packet { data.len() } else { room.min(data.len()) };
            self.deliver_to(p, pe, &data[..n], Vec::new())?;
            return Ok(self.wrote(tid, nr, a, Wait::Sock(pe), n, data.len(), flags));
        }
        let (off, kind) = {
            let o = f.borrow();
            (o.off, match &o.kind {
                FKind::Reg(path) => Some(Ok(path.clone())),
                FKind::PipeW(i) => Some(Err(*i)),
                FKind::Map(k) => {
                    p.write_map(*k, core::str::from_utf8(data).map_err(|_| EINVAL)?)?;
                    drop(o);
                    return Ok(Sys::Ret(data.len() as i64));
                }
                FKind::Tty(i) => {
                    let i = *i;
                    drop(o);
                    return match self.tty_write(i, data)? {
                        Some(n) => Ok(self.wrote(tid, nr, a, Wait::Tty(i), n, data.len(), flags)),
                        None if flags & 0o4000 != 0 => err(EAGAIN),
                        None => Ok(self.block(tid, Wait::Tty(i), nr, a, None, true)),
                    };
                }
                FKind::Ptm(i) => {
                    let i = *i;
                    drop(o);
                    self.ptm_write(i, data);
                    return Ok(Sys::Ret(data.len() as i64));
                }
                FKind::Full => return err(ENOSPC),
                FKind::Null | FKind::Zero | FKind::Random => None,
                FKind::EventFd(i) => {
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
                    self.wake_on(Wait::Event(i));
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
                if self.flush_later && self.flush.is_none() && self.fs.behind() {
                    self.flush = Some((None, Some(path.clone()))); // whoever writes much waits for the disk, not everybody
                }
                p.io_write += n as u64;
                if let Some(b) = self.page_cache.get(&path) {
                    b.borrow_mut().write_file(o as usize, &data[..n]);
                }
                if !self.notifies.is_empty() {
                    self.notify(&path, IN_MODIFY);
                }
                if at.is_none() {
                    f.borrow_mut().off = o + n as u64;
                }
                n
            }
            Some(Err(i)) => {
                if self.pipes[i].readers == 0 && self.pipes[i].seen_r {
                    return self.broken_pipe(p, tid, nr, a);
                }
                let room = PIPE_CAP - self.pipes[i].buf.len();
                // Up to PIPE_BUF bytes go in one piece.
                if room == 0 || data.len() <= 4096 && data.len() > room {
                    if flags & 0o4000 != 0 {
                        return err(EAGAIN);
                    }
                    return Ok(self.block(tid, Wait::Pipe(i), nr, a, None, true));
                }
                let n = room.min(data.len());
                self.pipes[i].buf.extend(&data[..n]);
                self.pipes[i].gen += 1;
                self.wake_on(Wait::Pipe(i));
                return Ok(self.wrote(tid, nr, a, Wait::Pipe(i), n, data.len(), flags));
            }
            None => data.len(),
        };
        Ok(Sys::Ret(n as i64))
    }

    /// `n` of `len` bytes went into a pipe, socket or terminal: a blocking `write` goes on until all did.
    #[allow(clippy::too_many_arguments)]
    fn wrote(&mut self, tid: Pid, nr: u64, a: [u64; 6], wait: Wait, n: usize, len: usize, flags: u32) -> Sys {
        if n == len || nr != 1 || flags & 0o4000 != 0 || (len as u64) < a[2] {
            return Sys::Ret(n as i64);
        }
        if let Some(t) = self.threads.get_mut(&tid) {
            t.partial += n as u64;
        }
        self.block(tid, wait, nr, [a[0], a[1] + n as u64, a[2] - n as u64, 0, 0, 0], None, true)
    }

    /// Writing where nobody reads: SIGPIPE, unless the caller said MSG_NOSIGNAL.
    fn broken_pipe(&mut self, p: &Process, tid: Pid, nr: u64, a: [u64; 6]) -> Result<Sys, i64> {
        let flags = match nr {
            44 | 307 => a[3],
            46 => a[2],
            _ => 0,
        };
        if flags & 0x4000 == 0 {
            self.deferred.push((p.pid, Some(tid), SigInfo { signo: 13, code: 0, pid: p.pid, uid: p.uid, ..SigInfo::default() }));
        }
        err(EPIPE)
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
                if matches!(f.borrow().kind, FKind::PipeR(_) | FKind::PipeW(_) | FKind::Tty(_) | FKind::Ptm(_) | FKind::Sock(_)) {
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
                if matches!(f.borrow().kind, FKind::PipeR(_) | FKind::PipeW(_) | FKind::Tty(_) | FKind::Ptm(_) | FKind::Sock(_)) {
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
                self.open_at(p, tid, nr, a, dirfd, &path, fl, mode as u32)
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
                if fl > u32::MAX as u64 || mode > u32::MAX as u64 || resolve & !0x3f != 0 || resolve & 0x18 == 0x18 {
                    return err(EINVAL);
                }
                let path = p.mem.read_cstr(a[1], 4096)?;
                if resolve & 0x20 != 0 {
                    return err(EAGAIN); // RESOLVE_CACHED: only if nothing has to be read for it
                }
                if resolve & 0x1c != 0 {
                    let place = self.confined(p, a[0] as i32, &path, resolve, fl as u32 & 0o400000 == 0)?;
                    return self.open_at(p, tid, nr, a, a[0] as i32, &place, fl as u32 | 0o400000, mode as u32);
                }
                self.open_at(p, tid, nr, a, a[0] as i32, &path, fl as u32, mode as u32)
            }
            85 => {
                // creat(path, mode): Open with O_CREAT|O_WRONLY|O_TRUNC.
                let path = p.mem.read_cstr(a[0], 4096)?;
                self.open_at(p, tid, nr, a, AT_FDCWD, &path, 0o1 | 0o100 | 0o1000, a[1] as u32)
            }
            3 => {
                let e = p.fds.remove(&(a[0] as i32)).ok_or(EBADF)?;
                self.close_file(p, e.file);
                ok(0)
            }
            8 => {
                let f = self.fd(p, a[0] as i32)?;
                let size = match &f.borrow().kind {
                    FKind::Reg(path) => Some(self.fs.lstat(path)?.size),
                    FKind::Gen(d) => Some(d.len() as u64),
                    FKind::Dir(_) => Some(0),
                    FKind::DmaBuf(b) => Some(b.len()),
                    FKind::Null | FKind::Zero | FKind::Random => return ok(0),
                    _ => None,
                };
                let size = size.ok_or(ESPIPE)? as i64;
                let mut fb = f.borrow_mut();
                let base = match a[2] {
                    0 => 0,
                    1 => fb.off as i64,
                    2 => size,
                    3 | 4 => {
                        // SEEK_DATA / SEEK_HOLE: every file is one piece of data with its hole at the end.
                        if a[1] as i64 >= size || (a[1] as i64) < 0 {
                            return err(6);
                        }
                        fb.off = if a[2] == 3 { a[1] } else { size as u64 };
                        return ok(fb.off as i64);
                    }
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
                        (self.stat_open(p, &f)?, a[1])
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
                            self.stat_open(p, &f)?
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
                if flags & 0x20 == 0 {
                    let f = self.fd(p, fd)?;
                    if let Some(pages) = self.gpu_pages(&f, off).or_else(|| self.sound_pages(&f, off)) {
                        let (buf, off) = pages?;
                        if off + ceil(len) > buf.borrow().len() as u64 {
                            return err(EINVAL);
                        }
                        let at = Self::mmap_at(p, addr, len, flags)?;
                        return ok(p.mem.map_shared_buf(at, len, prot, buf, off as usize, if matches!(f.borrow().kind, FKind::Pcm(_)) { "/dev/snd/pcmC0D0p" } else { "/dev/dri/renderD128" })? as i64);
                    }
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
                    // ENOMEM where nothing is mapped: Mesa asks this way whether a number is a pointer.
                    p.mem.prot_at(a[0] + i as u64 * PAGE).ok_or(ENOMEM)?;
                    *b = 1;
                }
                p.mem.write(a[2], &vec)?;
                ok(0)
            }
            40 => self.sys_sendfile(p, tid, nr, a),
            326 => self.sys_copy_file_range(p, tid, nr, a),
            203 => {
                // sched_setaffinity(tid, len, mask): processors there are not do not count, but one there is must be in it.
                if a[1] == 0 || a[1] > 1024 {
                    return err(EINVAL);
                }
                let mut b = [0u8; 8];
                p.mem.read(a[2], &mut b[..a[1].min(8) as usize])?;
                let mask = u64::from_le_bytes(b) & self.all_cpus();
                if mask == 0 {
                    return err(EINVAL);
                }
                let who = if a[0] == 0 { tid } else { a[0] as Pid };
                if !self.threads.contains_key(&who) {
                    return err(ESRCH);
                }
                self.bind(who, if mask == self.all_cpus() { u64::MAX } else { mask });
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
                    p.mem.write_u32(a[0], self.threads[&tid].cpu.map_or(0, u32::from))?;
                }
                if a[1] != 0 {
                    p.mem.write_u32(a[1], 0)?;
                }
                ok(0)
            }
            324 => {
                // membarrier(cmd, flags, cpu, ...): the kernel has pulled the process's other threads out of user mode already.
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
                self.make_durable(tid, None)?;
                ok(0)
            }
            227 | 164 => err(EPERM), // clock_settime / settimeofday: no CAP_SYS_TIME
            132 | 235 | 261 | 280 => self.sys_utimes(p, nr, a),
            133 | 259 => self.sys_mknod(p, nr, a),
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
                let cs = p.mem.read_u64(mc + 18 * 8)? as u16;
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
                r.code32 = cs == USER_CS32;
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
            62 | 200 | 234 | 297 | 129 | 424 | 127 | 128 | 130 | 34 | 282 | 289 | 36..=38 | 222..=226 => self.sys_signal(p, tid, nr, a),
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
                let sound = match &f.borrow().kind {
                    FKind::SndControl => Some(None),
                    FKind::Pcm(s) => Some(Some(s.clone())),
                    _ => None,
                };
                match sound.filter(|_| !matches!(a[1], 0x5421 | 0x5450 | 0x5451)) {
                    Some(Some(s)) => {
                        let nonblock = f.borrow().flags & 0o4000 != 0;
                        return self.sound_ioctl(p, tid, &s, a, nonblock);
                    }
                    Some(None) => return self.sound_control(p, a),
                    None => {}
                }
                let gpu = match &f.borrow().kind {
                    FKind::Dri(d) => Some(Some(d.clone())),
                    FKind::DmaBuf(_) | FKind::SyncFile(_) => Some(None),
                    _ => None,
                };
                match gpu.filter(|_| !matches!(a[1], 0x5421 | 0x5450 | 0x5451)) {
                    Some(Some(d)) if self.has_gpu() => return self.drm_ioctl(p, tid, &d, a),
                    Some(Some(_)) => return self.dri_ioctl(p, a[1], a[2]),
                    Some(None) => return self.shared_gpu_ioctl(p, &f, a),
                    None => {}
                }
                if matches!(f.borrow().kind, FKind::Sock(_)) {
                    if let Some(r) = self.nic_ioctl(p, a[1], a[2]) {
                        return r;
                    }
                }
                let tty = match f.borrow().kind {
                    FKind::Tty(i) => Some((i, false)),
                    FKind::Ptm(i) => Some((i, true)),
                    _ => None,
                };
                if let Some((i, master)) = tty.filter(|_| !matches!(a[1], 0x5421 | 0x5450 | 0x5451)) {
                    if a[1] == 0x5441 && master {
                        // TIOCGPTPEER: the slave of this master
                        let f = self.new_fd(FKind::Tty(i), a[2] as u32);
                        let fd = self.alloc_fd(p, 0)?;
                        p.fds.insert(fd, FdEnt { file: f, cloexec: a[2] & 0o2000000 != 0 });
                        return ok(i64::from(fd));
                    }
                    return self.tty_ioctl(p, i, master, a[1], a[2]).unwrap_or(err(ENOTTY));
                }
                match a[1] {
                    0x541B => {
                        let n = match &f.borrow().kind {
                            FKind::PipeR(i) => self.pipes[*i].buf.len(),
                            FKind::Notify(i) => self.notifies[*i].events.front().map_or(0, Vec::len),
                            FKind::Reg(path) => self.fs.lstat(path).map_or(0, |s| s.size.saturating_sub(f.borrow().off) as usize),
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
                let st = self.stat_abs(p, &abs)?;
                let mode = if nr == 21 { a[1] } else { a[2] };
                if mode & 1 != 0 && st.kind == Kind::File && st.mode & 0o111 == 0 {
                    return err(EACCES);
                }
                ok(0)
            }
            22 | 293 => {
                // pipe / pipe2
                self.pipes.push(Pipe::new());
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
                        5..=7 | 36..=38 => self.sys_record_lock(p, tid, nr, a),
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
                        self.close_file(p, old.file);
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
                let made_up = if in_system(&path) { self.virtual_dir(p, &path) } else { None };
                match made_up {
                    Some(list) => ents.extend(list),
                    None => {
                        for e in self.fs.list(&path)? {
                            ents.push((e.name, e.ino, match e.kind { Kind::Dir => 4, Kind::Symlink => 10, _ => 8 }));
                        }
                        // FIFOs and bound sockets have their names here, not in the file system.
                        let inside = |full: &str| full.strip_prefix(path.trim_end_matches('/')).and_then(|r| r.strip_prefix('/')).filter(|r| !r.contains('/') && !r.is_empty()).map(ToString::to_string);
                        ents.extend(self.fifos.iter().filter_map(|(k, (i, _))| Some((inside(k)?, 0x5_0000 + *i as u64, 1))));
                        ents.extend(self.names.iter().filter_map(|(k, i)| Some((inside(k.strip_prefix("unix:")?)?, 0x10_0000 + *i as u64, 12))));
                        if path == "/" {
                            for (i, d) in ["dev", "proc", "sys"].into_iter().enumerate() {
                                if !ents.iter().any(|e| e.0 == d) {
                                    ents.push((d.into(), 0x7_0000 + i as u64, 4));
                                }
                            }
                        }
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
                let mut seen = None;
                let abs = if nr == 80 {
                    let path = p.mem.read_cstr(a[0], 4096)?;
                    let (real, place) = self.find(p, AT_FDCWD, &path, true)?;
                    seen = place;
                    real
                } else {
                    let f = self.fd(p, a[0] as i32)?;
                    if !p.mnt_ns.borrow().is_empty() {
                        seen = f.borrow().seen.clone();
                    }
                    let f = f.borrow();
                    match &f.kind {
                        FKind::Dir(d) => d.clone(),
                        _ => return err(ENOTDIR),
                    }
                };
                if self.stat_abs(p, &abs)?.kind != Kind::Dir {
                    return err(ENOTDIR);
                }
                p.cwd = seen.unwrap_or(abs);
                self.share_fs(p);
                ok(0)
            }
            161 => self.sys_chroot(p, a),
            317 => self.sys_seccomp(p, tid, a[0], a[1], a[2]),
            89 | 267 => {
                // readlink / readlinkat
                let (dirfd, pp, buf, sz) = if nr == 89 { (AT_FDCWD, a[0], a[1], a[2]) } else { (a[0] as i32, a[1], a[2], a[3]) };
                let path = p.mem.read_cstr(pp, 4096)?;
                let abs = self.path_for(p, dirfd, &path, false)?;
                let t = if let Some(t) = self.proc_link(p, &abs) {
                    t
                } else if let Some((k, id)) = Self::ns_link(p, &abs) {
                    format!("{}:[{}]", k.name(), id)
                } else if let Some(f) = Self::proc_fd(p, &abs) {
                    let f = f?;
                    let seen = f.borrow().seen.clone().filter(|_| !p.mnt_ns.borrow().is_empty());
                    seen.unwrap_or_else(|| Self::fd_link(&f))
                } else {
                    match self.fs.readlink(&abs) {
                        Err(ENOENT) if self.stat_abs(p, &abs).is_ok() => return err(EINVAL), // there, but not a link
                        r => r?,
                    }
                };
                let n = t.len().min(sz as usize);
                p.mem.write(buf, &t.as_bytes()[..n])?;
                ok(n as i64)
            }
            86 | 265 => {
                // link / linkat(olddirfd, old, newdirfd, new, flags)
                let (d1, p1, d2, p2, fl) = if nr == 86 { (AT_FDCWD, a[0], AT_FDCWD, a[1], 0) } else { (a[0] as i32, a[1], a[2] as i32, a[3], a[4]) };
                let (s1, s2) = (p.mem.read_cstr(p1, 4096)?, p.mem.read_cstr(p2, 4096)?);
                let t = self.path_to_change(p, d2, &s2, false)?;
                // A file made without a name (O_TMPFILE) gets one through its descriptor.
                let f = if s1.is_empty() && fl & 0x1000 != 0 { format!("/proc/self/fd/{d1}") } else { self.path_for(p, d1, &s1, fl & 0x400 != 0)? };
                let f = if fl & 0x1400 != 0 { Self::through_fd(p, &f).map_or(f, |d| d.0) } else { f };
                if self.unlinked_open.contains_key(&f) {
                    self.give_name(p, &f, &t)?;
                } else {
                    self.link(&f, &t)?;
                }
                ok(0)
            }
            83 | 258 | 84 | 87 | 263 | 82 | 264 | 316 | 88 | 266 => {
                // mkdir/mkdirat rmdir unlink/unlinkat rename/renameat symlink/symlinkat
                match nr {
                    83 | 258 => {
                        let (d, pp, m) = if nr == 83 { (AT_FDCWD, a[0], a[1]) } else { (a[0] as i32, a[1], a[2]) };
                        let path = p.mem.read_cstr(pp, 4096)?;
                        let abs = self.path_to_make(p, d, &path, false)?;
                        self.fs.mkdir(&abs, m as u32 & !p.umask)?;
                        self.notify(&abs, IN_CREATE | 0x4000_0000);
                    }
                    84 | 87 | 263 => {
                        let (d, pp, dir) = match nr {
                            84 => (AT_FDCWD, a[0], true),
                            87 => (AT_FDCWD, a[0], false),
                            _ => (a[0] as i32, a[1], a[2] & 0x200 != 0),
                        };
                        let path = p.mem.read_cstr(pp, 4096)?;
                        let abs = self.path_to_change(p, d, &path, false)?;
                        self.remove_name(p, &abs, dir)?;
                    }
                    82 | 264 | 316 => {
                        let (d1, p1, d2, p2) = if nr == 82 { (AT_FDCWD, a[0], AT_FDCWD, a[1]) } else { (a[0] as i32, a[1], a[2] as i32, a[3]) };
                        let (s1, s2) = (p.mem.read_cstr(p1, 4096)?, p.mem.read_cstr(p2, 4096)?);
                        let (f, t) = (self.path_to_change(p, d1, &s1, false)?, self.path_to_change(p, d2, &s2, false)?);
                        self.rename(p, &f, &t, if nr == 316 { a[4] } else { 0 })?;
                    }
                    88 | 266 => {
                        let (d, link) = if nr == 88 { (AT_FDCWD, a[1]) } else { (a[1] as i32, a[2]) };
                        let (t, l) = (p.mem.read_cstr(a[0], 4096)?, p.mem.read_cstr(link, 4096)?);
                        let abs = self.path_to_make(p, d, &l, false)?;
                        self.fs.symlink(&t, &abs)?;
                        self.notify(&abs, IN_CREATE);
                    }
                    _ => {}
                }
                ok(0)
            }
            // sched_get_priority_max / _min: SCHED_FIFO and SCHED_RR use 1..99, the others only 0.
            125 | 126 => self.sys_cap(p, nr == 126, a),
            140 | 141 => {
                // getpriority / setpriority(which, who, nice): for one process (who 0: the caller)
                let who = a[1] as Pid;
                let q = if a[0] != 0 || who == 0 || who == p.pid { &mut *p } else { self.procs.get_mut(&who).ok_or(ESRCH)? };
                if nr == 140 {
                    return ok(i64::from(20 - q.nice));
                }
                let nice = (a[2] as i32).clamp(-20, 19);
                if nice < q.nice && !q.userns {
                    return err(EACCES);
                }
                q.nice = nice;
                ok(0)
            }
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
                    self.truncate_file(&path, end)?;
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
                    self.path_to_change(p, AT_FDCWD, &s, true)?
                };
                if let Some(&sl) = self.seals.get(&path) {
                    let size = self.fs.lstat(&path)?.size;
                    if (sl & 2 != 0 && a[1] < size) || (sl & 4 != 0 && a[1] > size) {
                        return err(EPERM); // F_SEAL_SHRINK / F_SEAL_GROW
                    }
                }
                self.truncate_file(&path, a[1])?;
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
                self.notify(&abs, IN_ATTRIB);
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
                // fsync, fdatasync, syncfs: a commit covers the whole volume the file is on, so they are the same.
                let path = match &self.fd(p, a[0] as i32)?.borrow().kind {
                    FKind::Reg(x) | FKind::Dir(x) => x.clone(),
                    _ => return if nr == 306 { ok(0) } else { err(EINVAL) },
                };
                if let Some(b) = self.page_cache.get(&path).filter(|_| self.cache_writable.contains(&path)).cloned() {
                    self.write_back(&path, &b, 0, u64::MAX); // written through a mapping
                }
                self.make_durable(tid, Some(path))?;
                ok(0)
            }
            73 => self.sys_flock(p, tid, nr, a),
            92 | 93 | 94 | 260 => ok(0), // chown family: every file belongs to the one user
            // setxattr .. fremovexattr: the file systems keep no extended attributes. Linux answers EOPNOTSUPP for
            // such a file system (ENOSYS made Wine fail storing security descriptors: access denied).
            188..=199 => err(EOPNOTSUPP),
            100 => {
                // times(buf): user, system, and the same for children, in ticks (USER_HZ = 100); returns ticks since boot
                if a[0] != 0 {
                    for (i, ns) in [p.cpu_ns, 0, p.child_ns, 0].into_iter().enumerate() {
                        p.mem.write_u64(a[0] + i as u64 * 8, ns / 10_000_000)?;
                    }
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
            39 | 186 => ok(if nr == 39 || tid == p.pid { p.local_pid } else { tid } as i64),
            110 => ok(self.pid_for(p, p.ppid).into()),
            102 | 104 | 107 | 108 => ok(if nr == 102 || nr == 107 { p.uid } else { p.gid } as i64), // get[e]uid / get[e]gid
            105 | 106 | 113 | 114 => {
                // set*id: inside a user namespace the mapped ids are ours.
                if p.userns {
                    match nr { 105 | 113 => p.uid = a[0] as u32, _ => p.gid = a[0] as u32 }
                }
                ok(0)
            }
            111 => ok(self.pid_for(p, p.pgid).into()),
            121 | 124 => {
                // getpgid / getsid
                let who = if a[0] == 0 { p.pid } else { self.pid_seen(p, a[0] as Pid).ok_or(ESRCH)? };
                let q = if who == p.pid { &*p } else { self.procs.get(&who).ok_or(ESRCH)? };
                ok(self.pid_for(p, if nr == 121 { q.pgid } else { q.sid }).into())
            }
            109 => {
                // setpgid(pid, pgid)
                let who = if a[0] == 0 { p.pid } else { self.pid_seen(p, a[0] as Pid).ok_or(ESRCH)? };
                let group = if a[1] == 0 { who } else { Self::group_seen(p, a[1] as Pid) };
                let (me, sid) = (p.pid, p.sid);
                let there = group == who || p.pgid == group || self.procs.values().any(|q| q.pgid == group && q.sid == sid);
                let q = if who == me { &mut *p } else { self.procs.get_mut(&who).filter(|q| q.ppid == me).ok_or(ESRCH)? };
                if q.sid == q.pid || q.sid != sid || !there {
                    return err(EPERM);
                }
                q.pgid = group;
                ok(0)
            }
            112 => {
                if p.pgid == p.pid {
                    return err(EPERM);
                }
                (p.sid, p.pgid, p.ctty) = (p.pid, p.pid, None);
                ok(p.local_pid.into())
            }
            29..=31 | 64..=67 | 220 => self.sys_sysv(p, tid, nr, a),
            275 | 276 | 278 => self.sys_splice(p, tid, nr, a),
            277 => ok(0), // sync_file_range
            434 => {
                // pidfd_open(pid, flags)
                let who = self.pid_seen(p, a[0] as Pid).ok_or(ESRCH)?;
                let f = self.new_fd(FKind::PidFd(who), a[1] as u32 & 0o4000);
                let fd = self.alloc_fd(p, 0)?;
                p.fds.insert(fd, FdEnt { file: f, cloexec: true });
                ok(i64::from(fd))
            }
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
                for (i, s) in ["Linux", p.hostname.as_str(), "6.12.0-loos", "#1 SMP LoOS", "x86_64", "(none)"].iter().enumerate() {
                    b[i * 65..i * 65 + s.len()].copy_from_slice(s.as_bytes());
                }
                p.mem.write(a[0], &b)?;
                ok(0)
            }
            99 => {
                let mut b = vec![0u8; 112];
                b[0..8].copy_from_slice(&(self.now_ns / 1_000_000_000).to_le_bytes());
                b[32..40].copy_from_slice(&self.memory.0.to_le_bytes());
                b[40..48].copy_from_slice(&self.memory.1.to_le_bytes());
                b[80..82].copy_from_slice(&(self.procs.len() as u16).to_le_bytes());
                b[104..108].copy_from_slice(&1u32.to_le_bytes());
                p.mem.write(a[0], &b)?;
                ok(0)
            }
            97 | 98 => {
                // getrlimit / getrusage
                if nr == 97 {
                    let (cur, max) = p.limit(a[0] as u32);
                    p.mem.write_u64(a[1], cur)?;
                    p.mem.write_u64(a[1] + 8, max)?;
                } else {
                    // RUSAGE_CHILDREN is -1, RUSAGE_THREAD 1
                    let ns = match a[0] as i32 {
                        0 => p.cpu_ns,
                        -1 => p.child_ns,
                        1 => self.threads[&tid].cpu_ns,
                        _ => return err(EINVAL),
                    };
                    // The most there was so far. Counting takes long in a large process, and games ask thousands of times a second.
                    if self.now_ns >= p.peak.0 {
                        p.peak = (self.now_ns + 1_000_000_000, p.peak.1.max(p.mem.resident_pages() as u64 * 4));
                    }
                    let kb = p.peak.1;
                    p.mem.write(a[1], &signal::rusage(ns, kb))?;
                }
                ok(0)
            }
            160 | 302 => {
                // setrlimit(res, new) / prlimit64(pid, res, new, old)
                let (res, new, old) = if nr == 160 { (a[0], a[1], 0) } else { (a[1], a[2], a[3]) };
                if res > 15 {
                    return err(EINVAL);
                }
                let cur = p.limit(res as u32);
                if old != 0 {
                    p.mem.write_u64(old, cur.0)?;
                    p.mem.write_u64(old + 8, cur.1)?;
                }
                if new != 0 {
                    let (soft, hard) = (p.mem.read_u64(new)?, p.mem.read_u64(new + 8)?);
                    if soft > hard {
                        return err(EINVAL);
                    }
                    if hard > cur.1 {
                        return err(EPERM); // raising the hard limit needs CAP_SYS_RESOURCE
                    }
                    if res == 7 {
                        p.nofile = (soft, hard);
                    } else {
                        p.limits.insert(res as u32, (soft, hard));
                    }
                }
                ok(0)
            }
            228 | 229 => {
                // clock_gettime / clock_getres
                let ns = match a[0] as i32 {
                    0..=11 | i32::MIN..=-1 if nr == 229 => 1,
                    0 | 5 | 8 | 11 => self.epoch_base_s * 1_000_000_000 + self.now_ns,
                    2 => p.cpu_ns,
                    3 => self.threads[&tid].cpu_ns,
                    1 | 4 | 6 | 7 | 9 => self.now_ns,
                    // The CPU clock of a process or thread: ~id << 3 | kind, bit 2 set for a thread.
                    c if c < 0 => {
                        let id = !(c >> 3) as Pid;
                        if c & 4 != 0 {
                            self.threads.get(&if id == 0 { tid } else { id }).ok_or(EINVAL)?.cpu_ns
                        } else if id == 0 || id == p.pid {
                            p.cpu_ns
                        } else {
                            self.procs.get(&id).ok_or(EINVAL)?.cpu_ns
                        }
                    }
                    _ => return err(EINVAL),
                };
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
                if let Some(t) = self.threads.get_mut(&tid) {
                    t.sleep_args = Some((nr, a));
                }
                Ok(self.block(tid, Wait::Sleep, nr, a, Some(until), false))
            }
            24 => ok(0), // sched_yield
            204 => {
                // sched_getaffinity: report the CPUs the Linux scheduler can actually use.
                if a[1] < 8 {
                    return err(EINVAL);
                }
                let who = if a[0] == 0 { tid } else { a[0] as Pid };
                let mask = self.threads.get(&who).ok_or(ESRCH)?.affinity & self.all_cpus();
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
                let r = &mut t.regs;
                match a[0] {
                    0x1001 | 0x1002 if a[1] >= USER_TOP => return err(EPERM),
                    // A base of its own means no segment.
                    0x1002 => (r.seg.fs, r.fs_base) = (0, a[1]),
                    0x1001 => (r.seg.gs, r.gs_base) = (0, a[1]),
                    0x1003 => p.mem.write_u64(a[1], if r.seg.fs == 0 { r.fs_base } else { r.seg.base(r.seg.fs) })?,
                    0x1004 => p.mem.write_u64(a[1], if r.seg.gs == 0 { r.gs_base } else { r.seg.base(r.seg.gs) })?,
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
            // vfork: the parent waits for exec or exit, and the child works in its memory.
            58 => self.sys_clone(p, tid, [0x4000 | 0x100 | 17, 0, 0, 0, 0, 0]),
            59 => self.sys_execve(p, tid, a),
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
                // prctl: DUMPABLE and KEEPCAPS are accepted.
                // PR_SET_VMA (0x53564d41): naming anonymous mappings is cosmetic.
                1 => {
                    p.pdeath = a[1] as u32;
                    ok(0)
                }
                2 => {
                    p.mem.write_u32(a[1], p.pdeath)?;
                    ok(0)
                }
                36 => {
                    p.subreaper = a[1] != 0;
                    ok(0)
                }
                37 => {
                    p.mem.write_u32(a[1], u32::from(p.subreaper))?;
                    ok(0)
                }
                // PR_SET_PTRACER (0x59616d61): who may look into it; nobody can.
                4 | 8 | 29 | 0x53564d41 | 0x5961_6d61 => Ok(Sys::Ret(0)),
                21 => ok(i64::from(self.threads[&tid].seccomp.mode())),
                22 => match a[1] {
                    1 => self.sys_seccomp(p, tid, 0, 0, 0),
                    2 => self.sys_seccomp(p, tid, 1, 0, a[2]),
                    _ => err(EINVAL),
                },
                38 => {
                    if a[1] != 1 || a[2] | a[3] | a[4] != 0 {
                        return err(EINVAL);
                    }
                    self.threads.get_mut(&tid).unwrap().no_new_privs = true;
                    ok(0)
                }
                39 => ok(i64::from(self.threads[&tid].no_new_privs)),
                23 => ok(1), // PR_CAPBSET_READ
                30 => ok(0), // PR_GET_TIMERSLACK
                3 => Ok(Sys::Ret(if a[0] == 3 { 1 } else { 0 })),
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
                        self.close_file(p, e.file);
                    }
                }
                ok(0)
            }
            44 | 45 => self.dontwait(p, a[0], a[3], |s, p| s.sys_socket(p, tid, nr, a)),
            41..=55 | 288 => self.sys_socket(p, tid, nr, a),
            7 | 23 | 270 | 271 | 213 | 291 | 233 | 232 | 281 | 441 | 284 | 290 | 118 | 120 | 307 | 299 | 253..=255 | 294 | 283 | 286 | 287 => self.sys_io(p, tid, nr, a),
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
            // The stack speaks IPv4: `::`, `::1` and IPv4-mapped addresses are what it can reach.
            10 if len >= 24 => {
                let ip = core::net::Ipv6Addr::from(<[u8; 16]>::try_from(&b[8..24]).unwrap());
                let v4 = if ip.is_loopback() { Ipv4Addr::LOCALHOST } else if ip.is_unspecified() { Ipv4Addr::UNSPECIFIED } else { ip.to_ipv4_mapped().ok_or(101i64)? };
                Ok(format!("inet:{v4}:{}", u16::from_be_bytes([b[2], b[3]])))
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

    fn put_sockaddr(mem: &mut UserMem, key: &str, v6: bool, addr: u64, lenp: u64) -> Result<(), i64> {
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
            if v6 {
                let ip = match Ipv4Addr::from(oct) {
                    Ipv4Addr::LOCALHOST => core::net::Ipv6Addr::LOCALHOST,
                    Ipv4Addr::UNSPECIFIED => core::net::Ipv6Addr::UNSPECIFIED,
                    ip => ip.to_ipv6_mapped(),
                };
                let port = [b[2], b[3]];
                b = vec![0u8; 28];
                b[0] = 10;
                b[2..4].copy_from_slice(&port);
                b[8..24].copy_from_slice(&ip.octets());
            }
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
                let all = p.mem.read_vec(control, control_len)?;
                let mut c = &all[..];
                while c.len() >= 16 {
                    let clen = u64::from_ne_bytes(c[..8].try_into().unwrap()) as usize;
                    if clen < 16 || clen > c.len() {
                        return err(EINVAL);
                    }
                    if c[8..16] == [1, 0, 0, 0, 1, 0, 0, 0] {
                        for fd in c[16..clen].chunks_exact(4) {
                            rights.push(self.fd(p, i32::from_ne_bytes(fd.try_into().unwrap()))?);
                        }
                    }
                    c = &c[clen.next_multiple_of(8).min(c.len())..];
                }
            }
            let pe = self.socks[si].peer.ok_or(ENOTCONN)?;
            if self.socks[pe].closed || self.socks[si].hup || self.socks[si].shut {
                return self.broken_pipe(p, tid, nr, a);
            }
            if self.socks[pe].rx.len() > 4 << 20 {
                return if f.borrow().flags & 0o4000 != 0 { err(EAGAIN) } else { Ok(self.block(tid, Wait::Sock(pe), nr, a, None, true)) };
            }
            self.deliver_to(p, pe, &data, rights)?;
            return Ok(Sys::Ret(data.len() as i64));
        }

        if self.socks[si].rx.is_empty() && self.socks[si].msgs.is_empty() {
            if self.socks[si].peer_closed || self.socks[si].peer.is_none() {
                return Ok(Sys::Ret(0));
            }
            if f.borrow().flags & 0o4000 != 0 {
                return err(EAGAIN);
            }
            return Ok(self.block(tid, Wait::Sock(si), nr, a, None, true));
        }
        // MSG_PEEK looks without taking; MSG_TRUNC wants to know how long the message is.
        let whole = if self.socks[si].packet { self.socks[si].msgs.front().copied().unwrap_or(0) } else { 0 };
        let s = &mut self.socks[si];
        while s.senders.get(1).is_some_and(|n| n.0 <= s.rx_head) {
            s.senders.pop_front();
        }
        let sender = s.senders.front().map(|n| n.1).filter(|_| s.passcred);
        let (bytes, fds) = if a[2] & 2 != 0 {
            let s = &self.socks[si];
            (s.rx.iter().take(if s.packet { whole.min(len) } else { len }).copied().collect(), Vec::new())
        } else {
            self.sock_pop(si, len)
        };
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
        let mut flags = if whole > n { 0x20 } else { 0u32 };
        let mut used = 0usize;
        if let Some((pid, uid, gid)) = sender.filter(|_| control != 0) {
            // SCM_CREDENTIALS
            let mut c = [0u8; 32];
            for (at, v) in [(0, 28), (8, 1), (12, 2), (16, self.pid_for(p, pid)), (20, uid), (24, gid)] {
                c[at..at + 4].copy_from_slice(&v.to_ne_bytes());
            }
            used = control_len.min(32);
            p.mem.write(control, &c[..used])?;
            flags |= if used < 28 { 8 } else { 0 };
        }
        let (control, control_len) = (control + used as u64, control_len - used);
        let (name, room) = (p.mem.read_u64(msg)?, p.mem.read_u32(msg + 8)? as usize);
        let from: &[u8] = if self.socks[si].netlink.is_some() { &netlink::KERNEL_ADDR } else { &[] };
        if name != 0 {
            p.mem.write(name, &from[..from.len().min(room)])?;
            p.mem.write_u32(msg + 8, from.len() as u32)?;
        }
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
                let n = c.len().min(control_len);
                p.mem.write(control, &c[..n])?;
                used += n;
            }
            for f in it {
                self.release(f);
            }
        }
        p.mem.write_u64(msg + 40, used as u64)?;
        p.mem.write_u32(msg + 48, flags)?;
        Ok(Sys::Ret(if a[2] & 0x20 != 0 { whole.max(n) } else { n } as i64))
    }

    /// `inet:ip:port` of the local (or remote) end of a network socket, from the stack.
    fn net_sock_key(&mut self, i: usize, peer: bool) -> Option<String> {
        let bound = self.socks[i].key.clone();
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
                let bound = bound.as_deref().and_then(|k| Self::inet_key(k).ok()).map(|k| k.0).filter(|_| udp_peer.is_none());
                let dst = IpAddr::V4(udp_peer.map_or(Ipv4Addr::new(8, 8, 8, 8), |p| p.0));
                (bound.map(IpAddr::V4).or_else(|| net.source_for(dst)).unwrap_or(IpAddr::V4(Ipv4Addr::UNSPECIFIED)), udp.and_then(|h| net.udp_port(h)).unwrap_or(0))
            }
        } else {
            return None;
        };
        match ip {
            IpAddr::V4(v) => Some(format!("inet:{}.{}.{}.{}:{}", v.octets()[0], v.octets()[1], v.octets()[2], v.octets()[3], port)),
            IpAddr::V6(_) => None,
        }
    }

    /// A TCP port on loopback that nobody has.
    fn free_port(&mut self) -> Result<u16, i64> {
        for _ in 0..1000 {
            let port = 32768 + (self.rand_u64() >> 20) as u16 % 28232;
            let taken = |ip: &str| self.names.contains_key(&format!("inet:{ip}:{port}"));
            if !taken("127.0.0.1") && !taken("0.0.0.0") {
                return Ok(port);
            }
        }
        err(98)
    }

    /// A datagram may have come back through loopback: receivers look.
    fn udp_arrived(&mut self) {
        let waited: Vec<Wait> = self.waiters.keys().copied().filter(|w| matches!(w, Wait::Sock(i) if self.socks[*i].udp.is_some())).collect();
        for w in waited {
            self.wake_on(w);
        }
    }

    /// `recv` on a local socket with MSG_PEEK (2), MSG_TRUNC (0x20: the message's whole length is returned) or MSG_WAITALL.
    fn recv_flags(&mut self, p: &mut Process, tid: Pid, nr: u64, a: [u64; 6], i: usize, nonblock: bool) -> Result<Sys, i64> {
        let (want, flags) = (a[2] as usize, a[3]);
        let s = &self.socks[i];
        let over = s.peer_closed || s.peer.is_none();
        let have = s.rx.len();
        let short = flags & 0x100 != 0 && !s.packet && have < want.min(PIPE_CAP) && flags & 2 == 0;
        if (have == 0 && s.msgs.is_empty() || short) && !over {
            return if nonblock || flags & 0x40 != 0 && !short { err(EAGAIN) } else { Ok(self.block(tid, Wait::Sock(i), nr, a, None, true)) };
        }
        let whole = if s.packet { s.msgs.front().copied().unwrap_or(0) } else { have };
        let data = if flags & 2 != 0 {
            s.rx.iter().take(whole.min(want)).copied().collect()
        } else {
            let (data, fds) = self.sock_pop(i, want);
            fds.into_iter().for_each(|f| self.release(f));
            data
        };
        p.mem.write(a[1], &data)?;
        Ok(Sys::Ret(if flags & 0x20 != 0 && self.socks[i].packet { whole } else { data.len() } as i64))
    }

    /// `splice(in, off_in *, out, off_out *, len, flags)`, `tee` and `vmsplice`: through memory, not by moving pages.
    fn sys_splice(&mut self, p: &mut Process, tid: Pid, nr: u64, a: [u64; 6]) -> Result<Sys, i64> {
        if nr == 278 {
            return self.dispatch(p, tid, if matches!(self.fd(p, a[0] as i32)?.borrow().kind, FKind::PipeR(_)) { 19 } else { 20 }, a);
        }
        let (inp, out) = (self.fd(p, a[0] as i32)?, self.fd(p, a[if nr == 275 { 2 } else { 1 }] as i32)?);
        let (len, flags) = if nr == 275 { (a[4], a[5]) } else { (a[2], a[3]) };
        let len = len.min(PIPE_CAP as u64) as usize;
        let from = match &inp.borrow().kind {
            FKind::PipeR(i) => Ok(*i),
            FKind::Reg(path) => Err((path.clone(), inp.borrow().off)),
            _ => return err(EINVAL),
        };
        let data: Vec<u8> = match &from {
            Ok(i) => {
                let q = &self.pipes[*i];
                if q.buf.is_empty() {
                    let wait = !(q.writers == 0 && q.seen_w);
                    return match wait {
                        false => Ok(Sys::Ret(0)),
                        true if flags & 2 != 0 || inp.borrow().flags & 0o4000 != 0 => err(EAGAIN),
                        true => Ok(self.block(tid, Wait::Pipe(*i), nr, a, None, true)),
                    };
                }
                {
                    let (a, b) = q.buf.as_slices();
                    let k = a.len().min(len);
                    [&a[..k], &b[..b.len().min(len - k)]].concat()
                }
            }
            Err((path, off)) => {
                let off = if a[1] != 0 { p.mem.read_u64(a[1])? } else { *off };
                let mut d = vec![0u8; len];
                let n = match self.page_cache.get(path) {
                    Some(b) => b.borrow_mut().read_file(off as usize, &mut d),
                    None => self.fs.read(path, off, &mut d)?,
                };
                d.truncate(n);
                d
            }
        };
        if data.is_empty() {
            return Ok(Sys::Ret(0));
        }
        let at = if nr == 275 && a[3] != 0 { Some(p.mem.read_u64(a[3])?) } else { None };
        let Sys::Ret(n) = self.write_bytes(p, tid, nr, a, &out, &data, at)? else { return Ok(Sys::Blocked) };
        match from {
            Ok(i) if nr == 275 => {
                self.pipes[i].buf.drain(..n as usize);
                self.pipes[i].gen += 1;
                self.wake_on(Wait::Pipe(i));
            }
            Err((_, off)) => {
                if a[1] != 0 {
                    let o = p.mem.read_u64(a[1])?;
                    p.mem.write_u64(a[1], o + n as u64)?;
                } else {
                    inp.borrow_mut().off = off + n as u64;
                }
            }
            _ => {}
        }
        if let Some(o) = at {
            p.mem.write_u64(a[3], o + n as u64)?;
        }
        Ok(Sys::Ret(n))
    }

    /// Gives a datagram socket its stack handle (an ephemeral port) the first time it is used.
    fn ensure_udp(&mut self, i: usize) -> Result<(), i64> {
        if self.socks[i].net_ns != 0 {
            return err(101);
        }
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
                if dom == 16 && matches!(ty, 2 | 3) {
                    let i = self.netlink_socket(p, a[2])?;
                    return Ok(Sys::Ret(new_sock(self, p, i, a[1] & 0o2000000 != 0, a[1] & 0o4000 != 0)?));
                }
                if !matches!(dom, 1 | 2 | 10) {
                    return err(97);
                }
                let owner = (p.pid, p.uid, p.gid);
                if dom == 1 && (ty == 2 || ty == 5) {
                    // local datagram / sequenced-packet socket
                    self.socks.push(Sock { packet: true, owner, net_ns: p.net_ns, ..Sock::default() });
                    let i = self.socks.len() - 1;
                    return Ok(Sys::Ret(new_sock(self, p, i, a[1] & 0o2000000 != 0, a[1] & 0o4000 != 0)?));
                }
                if ty != 1 && ty != 2 {
                    return err(93); // EPROTONOSUPPORT
                }
                if ty == 2 && self.stack_mut().is_none() {
                    return err(93); // EPROTONOSUPPORT until a LoOS stack is attached
                }
                self.socks.push(Sock { datagram: ty == 2, v6: dom == 10, owner, net_ns: p.net_ns, ..Sock::default() });
                let i = self.socks.len() - 1;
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
                let owner = (p.pid, p.uid, p.gid);
                self.socks.push(Sock { packet, owner, ..Sock::default() });
                self.socks.push(Sock { packet, owner, ..Sock::default() });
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
                if self.socks[i].netlink.is_some() {
                    return self.netlink_bind(i, &mut p.mem, a[1], a[2]);
                }
                let mut key = self.sock_key_at(p, a[1], a[2], false)?;
                // A bus of the program's own takes the place of the built-in one.
                if matches!(key.as_str(), services::SESSION_BUS | services::SYSTEM_BUS) && self.names.get(&key).is_some_and(|l| *l < 3) {
                    self.names.remove(&key);
                }
                if let Some(path) = key.strip_prefix("unix:").filter(|k| k.starts_with('/')) {
                    if self.fs.lstat(path).is_ok() {
                        return err(98); // EADDRINUSE: the name exists
                    }
                }
                let net_ns = self.socks[i].net_ns;
                if self.socks[i].datagram {
                    let (ip, port) = Self::inet_key(&key)?;
                    if net_ns != 0 {
                        return err(99); // EADDRNOTAVAIL: that network has no interface
                    }
                    let net = self.stack_mut().ok_or(100i64)?;
                    let h = net.udp_bind(port).map_err(|_| 98i64)?;
                    key = format!("inet:{ip}:{}", net.udp_port(h).unwrap_or(port));
                    self.socks[i].udp = Some(h);
                } else if key.starts_with("inet:") {
                    let (ip, port) = Self::inet_key(&key)?;
                    if port == 0 {
                        key = format!("inet:{ip}:{}", self.free_port()?);
                    }
                }
                if !self.socks[i].datagram && self.names.contains_key(&Self::name_key(net_ns, &key)) {
                    return err(98); // EADDRINUSE
                }
                if !self.socks[i].datagram {
                    self.names.insert(Self::name_key(net_ns, &key), i);
                }
                self.socks[i].key = Some(key);
                Ok(Sys::Ret(0))
            }
            50 => {
                let (i, _) = sid(self, p, a[0])?;
                if self.socks[i].key.is_none() {
                    return err(EINVAL);
                }
                self.socks[i].owner = (p.pid, p.uid, p.gid);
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
                if self.socks[i].netlink.is_some() {
                    return Ok(Sys::Ret(0)); // to the kernel, where it is already
                }
                let key = self.sock_key_at(p, a[1], a[2], true)?;
                let net_ns = self.socks[i].net_ns;
                if key.starts_with("inet:") {
                    let (ip, port) = Self::inet_key(&key)?;
                    if net_ns != 0 && !(ip.is_loopback() && self.lo_up.contains(&net_ns)) {
                        return err(101); // ENETUNREACH: a new network leads nowhere
                    }
                    if self.socks[i].datagram || !(ip.is_loopback() || ip.is_unspecified()) {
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
                let found = |k: &str| self.names.get(&Self::name_key(net_ns, k)).copied().filter(|&l| self.socks[l].listening);
                let Some(l) = found(&key).or_else(|| any.as_deref().and_then(found)) else {
                    // Linux distinguishes a missing socket file (ENOENT) from one that exists
                    // with no listener (ECONNREFUSED); GLib relies on that to fall back when
                    // there is no session bus.
                    let there = key.strip_prefix("unix:").is_none_or(|path| self.names.contains_key(&key) || self.fs.lstat(path).is_ok());
                    return err(if there { ECONNREFUSED } else { ENOENT });
                };
                if services::X_LISTEN.contains(&l) && !self.need_x11() {
                    return err(ECONNREFUSED);
                }
                if self.socks[l].backlog.len() >= 128 {
                    return err(111);
                }
                let (packet, v6, owner) = (self.socks[l].packet, self.socks[l].v6, self.socks[l].owner);
                if self.socks[i].key.is_none() && key.starts_with("inet:") {
                    self.socks[i].key = Some(format!("inet:127.0.0.1:{}", self.free_port()?));
                }
                self.socks[i].owner = (p.pid, p.uid, p.gid);
                self.socks.push(Sock { packet, v6, owner, ..Sock::default() });
                let srv = self.socks.len() - 1;
                self.socks[srv].key = Some(key.clone());
                self.socks[srv].peer = Some(i);
                self.socks[i].peer = Some(srv);
                if key == WAYLAND_SOCKET {
                    let mut w = WaylandServer::new();
                    if self.has_gpu() {
                        w.offer_gpu();
                    }
                    w.set_clipboard(self.clip_text.clone(), true);
                    w.screen = self.wayland_screen;
                    w.work_area = self.wayland_work_area;
                    w.keymap_size = self.fs.lstat(KEYMAP_PATH).map_or(0, |st| st.size as u32);
                    self.socks[srv].wayland = Some(w);
                    self.wl_conns.push(srv);
                } else if let Some(n) = l.checked_sub(1).filter(|n| *n < 2) {
                    self.bus_connect(n, srv, p);
                }
                self.socks[l].backlog.push_back(srv);
                self.wake_on(Wait::Sock(l));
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
                    // The client's address: a local socket usually has none.
                    let k = self.socks[srv].peer.and_then(|c| self.socks[c].key.clone()).unwrap_or_else(|| "unix:".into());
                    let v6 = self.socks[srv].v6;
                    Self::put_sockaddr(&mut p.mem, &k, v6, a[1], a[2])?;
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
                        self.net_dirty = true;
                        self.udp_arrived();
                        return Ok(Sys::Ret(data.len() as i64));
                    }
                    let Some(net) = self.stack_mut() else { return err(100) };
                    if a[3] & 2 != 0 && net.udp_pending(h) {
                        // MSG_PEEK: only the length can be told without taking it (MSG_TRUNC asks for just that)
                        let n = net.udp_front_len(h).unwrap_or(0);
                        return Ok(Sys::Ret(if a[3] & 0x20 != 0 { n } else { n.min(a[2] as usize) } as i64));
                    }
                    let Some((from, port, data)) = net.udp_recv(h) else {
                        if f.borrow().flags & 0o4000 != 0 { return err(EAGAIN); }
                        return Ok(self.block(tid, Wait::Sock(si), nr, a, None, true));
                    };
                    let n = data.len().min(a[2] as usize);
                    p.mem.write(a[1], &data[..n])?;
                    if nr == 45 && a[4] != 0 {
                        if let IpAddr::V4(ip) = from {
                            let key = format!("inet:{}.{}.{}.{}:{}", ip.octets()[0], ip.octets()[1], ip.octets()[2], ip.octets()[3], port);
                            let v6 = self.socks[si].v6;
                            Self::put_sockaddr(&mut p.mem, &key, v6, a[4], a[5])?;
                        }
                    }
                    return Ok(Sys::Ret(n as i64));
                }
                if nr == 45 && self.socks[si].tcp.is_none() && a[3] & (2 | 0x20 | 0x100) != 0 {
                    return self.recv_flags(p, tid, nr, a, si, f.borrow().flags & 0o4000 != 0);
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
                let Some(pe) = self.socks[i].peer else { return err(ENOTCONN) };
                // 0: no more receiving, 1: no more sending, 2: both
                if a[1] != 1 {
                    self.socks[i].peer_closed = true;
                    self.socks[pe].hup |= a[1] == 2;
                }
                if a[1] != 0 {
                    self.socks[pe].peer_closed = true;
                    self.socks[i].shut = true;
                }
                self.wake_on(Wait::Sock(pe));
                self.wake_on(Wait::Sock(i));
                Ok(Sys::Ret(0))
            }
            51 | 52 => {
                let (i, _) = sid(self, p, a[0])?;
                if let Some((port, groups)) = self.socks[i].netlink {
                    let mut b = netlink::KERNEL_ADDR;
                    if nr == 51 {
                        b[4..8].copy_from_slice(&port.to_le_bytes());
                        b[8..12].copy_from_slice(&groups.to_le_bytes());
                    }
                    let cap = p.mem.read_u32(a[2])? as usize;
                    p.mem.write(a[1], &b[..cap.min(12)])?;
                    p.mem.write_u32(a[2], 12)?;
                    return Ok(Sys::Ret(0));
                }
                if let Some(k) = self.net_sock_key(i, nr == 52) {
                    let v6 = self.socks[i].v6;
                    Self::put_sockaddr(&mut p.mem, &k, v6, a[1], a[2])?;
                    return Ok(Sys::Ret(0));
                }
                if nr == 52 && (self.socks[i].tcp.is_some() || self.socks[i].datagram) {
                    return err(ENOTCONN);
                }
                let k = if nr == 51 { self.socks[i].key.clone() } else { self.socks[i].peer.and_then(|pe| self.socks[pe].key.clone()) };
                let s = &self.socks[i];
                let v6 = s.v6;
                let blank = if s.v6 || s.datagram || s.key.as_deref().is_some_and(|k| k.starts_with("inet:")) { "inet:0.0.0.0:0" } else { "unix:" };
                match k {
                    Some(k) => Self::put_sockaddr(&mut p.mem, &k, v6, a[1], a[2])?,
                    None if nr == 52 && self.socks[i].peer.is_none() => return err(ENOTCONN),
                    None => Self::put_sockaddr(&mut p.mem, blank, v6, a[1], a[2])?,
                }
                Ok(Sys::Ret(0))
            }
            54 => {
                if (a[1], a[2]) == (1, 16) {
                    let (i, _) = sid(self, p, a[0])?;
                    self.socks[i].passcred = p.mem.read_u32(a[3])? != 0;
                }
                Ok(Sys::Ret(0))
            }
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
                    (1, 3) if self.socks[i].netlink.is_some() => 3u32.to_ne_bytes().to_vec(),
                    (1, 3) => (if self.socks[i].datagram || self.socks[i].packet { 2u32 } else { 1 }).to_ne_bytes().to_vec(), // SO_TYPE
                    (1, 16) => u32::from(self.socks[i].passcred).to_ne_bytes().to_vec(),
                    (1, 7) | (1, 8) => 212_992u32.to_ne_bytes().to_vec(),                               // SO_SNDBUF / SO_RCVBUF
                    (1, 30) => (self.socks[i].listening as u32).to_ne_bytes().to_vec(),                 // SO_ACCEPTCONN
                    (1, 39) if self.socks[i].netlink.is_some() => 16u32.to_ne_bytes().to_vec(),
                    (1, 39) => (if self.socks[i].v6 { 10u32 } else if inet { 2 } else { 1 }).to_ne_bytes().to_vec(),                    // SO_DOMAIN
                    (1, 17) => {
                        // SO_PEERCRED: struct ucred { pid, uid, gid }
                        let (pid, uid, gid) = self.socks[i].peer.map_or((0, u32::MAX, u32::MAX), |pe| self.socks[pe].owner);
                        let pid = self.pid_for(p, pid);
                        [pid, uid, gid].iter().flat_map(|v| v.to_ne_bytes()).collect()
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
            if let Some(b) = self.page_cache.get(&path).cloned() {
                self.write_back(&path, &b, off, n);
            } else if let Ok(data) = p.mem.read_vec(start, n as usize) {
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
            let blank = self.blank_process(p.pid);
            let mut dead = core::mem::replace(p, blank);
            for id in core::mem::take(&mut dead.shm).into_values() {
                self.shm_left(id);
            }
            let pid = dead.pid;
            dead.exit = None;
            self.procs.insert(pid, dead);
            self.exit_process(pid, status);
            return Ok(Sys::ProcessExit(status));
        }
        let th = self.remove_thread(tid).ok_or(ESRCH)?;
        p.threads.retain(|&t| t != tid);
        self.thread_gone(&mut p.mem, p.pid, &th);
        Ok(Sys::ThreadExit)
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
                    self.ntsync_wake(p, id);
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
                    self.ntsync_wake(p, id);
                    Ok(Sys::Ret(0))
                }
                ntsync::MUTEX_KILL => {
                    let owner = p.mem.read_u32(a[2])?;
                    self.ntsync.mutex_kill(id, owner)?;
                    self.ntsync_wake(p, id);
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
                        self.ntsync_wake(p, id);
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
        let id = self.ntsync_waits.add(NtWait { tid, args: ap, ids, alert, all, owner });
        Ok(self.block(tid, Wait::NtSync(id), nr, a, deadline, false))
    }

    /// Object `o` changed: complete every waiter that can now proceed.
    fn ntsync_wake(&mut self, p: &mut Process, o: u32) {
        for wid in self.ntsync_waits.on(o) {
            if !self.ntsync.ready(&[o], None, false, self.ntsync_waits.waits[&wid].owner) {
                continue; // somebody before it took it
            }
            let w = &self.ntsync_waits.waits[&wid];
            let (tid, args, ids, alert, all, owner) = (w.tid, w.args, w.ids.clone(), w.alert, w.all, w.owner);
            let Some((index, dead)) = self.ntsync_attempt(&ids, alert, all, owner) else { continue };
            self.ntsync_waits.remove(wid);
            let pid = self.threads.get(&tid).map(|t| t.pid);
            let wrote = if pid == Some(p.pid) {
                p.mem.write_u32(args + 20, index as u32).is_ok()
            } else {
                pid.and_then(|pid| self.procs.get_mut(&pid)).is_some_and(|q| q.mem.write_u32(args + 20, index as u32).is_ok())
            };
            if let Some(t) = self.threads.get_mut(&tid) {
                t.regs.rax = if !wrote {
                    (-EFAULT) as u64
                } else if dead {
                    (-EOWNERDEAD) as u64
                } else {
                    0
                };
            }
            self.resume(tid);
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
                let (from, to) = (Wait::Futex(key.0, key.1), Wait::Futex(key2.0, key2.1));
                let mut ids = if from == to { Vec::new() } else { self.waiters.remove(&from).unwrap_or_default() };
                let rest = ids.split_off(ids.len().min(nreq));
                if !rest.is_empty() {
                    self.waiters.insert(from, rest);
                }
                for t in ids {
                    if let Some(TState::Blocked { wait, .. }) = self.threads.get_mut(&t).map(|t| &mut t.state) {
                        *wait = to;
                        moved += 1;
                    }
                    self.waiters.entry(to).or_default().push(t);
                }
                Ok(Sys::Ret((woken + moved) as i64))
            }
            5 => {
                // FUTEX_WAKE_OP: *uaddr2 op= arg; wake val at uaddr; if cmp wake val2 at uaddr2
                let enc = a[5] as u32;
                let (opc, cmp, oparg, cmparg) = (enc >> 28 & 7, enc >> 24 & 15, (enc >> 12 & 0xfff) as u32, (enc & 0xfff) as u32);
                let oparg = if enc >> 28 & 8 != 0 { 1u32 << (oparg & 31) } else { oparg };
                if opc > 4 {
                    return err(ENOSYS);
                }
                let old = p.mem.update_u32(a[4], |old| match opc {
                    0 => oparg,
                    1 => old.wrapping_add(oparg),
                    2 => old | oparg,
                    3 => old & !oparg,
                    _ => old ^ oparg,
                })?;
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
            6 | 8 | 13 => {
                // FUTEX_LOCK_PI, TRYLOCK_PI, LOCK_PI2: the word holds the owner's thread id
                loop {
                    let v = p.mem.read_u32(uaddr)?;
                    let owner = v & 0x3fff_ffff;
                    if owner == tid {
                        return err(35); // EDEADLK
                    }
                    let free = owner == 0 || !self.threads.contains_key(&owner);
                    if !free && op & 127 == 8 {
                        return err(EAGAIN);
                    }
                    let waiters = if self.waiters.contains_key(&Wait::Futex(key.0, key.1)) { 0x8000_0000 } else { 0 };
                    let new = if free { tid | waiters | v & 0x4000_0000 } else { v | 0x8000_0000 };
                    // The owner may be unlocking on another processor right now.
                    if p.mem.compare_exchange(uaddr, v, new)? == v {
                        if free {
                            return Ok(Sys::Ret(0));
                        }
                        break;
                    }
                }
                let deadline = if a[3] == 0 { None } else { Some(Self::timespec(&mut p.mem, a[3])?.saturating_sub(if op & 127 == 6 || op & 256 != 0 { self.epoch_base_s * 1_000_000_000 } else { 0 })) };
                Ok(self.block(tid, Wait::Futex(key.0, key.1), nr, a, deadline, false))
            }
            7 => {
                // FUTEX_UNLOCK_PI: hands the lock to the first waiter
                if p.mem.read_u32(uaddr)? & 0x3fff_ffff != tid {
                    return err(EPERM);
                }
                let list = self.waiters.get(&Wait::Futex(key.0, key.1)).map_or(&[][..], |w| w);
                let next = list.first().map_or(0, |t| t | if list.len() > 1 { 0x8000_0000 } else { 0 });
                p.mem.write_u32(uaddr, next)?;
                self.futex_wake(key.0, key.1, 1);
                Ok(Sys::Ret(0))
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
            // The way into another user's namespace would be a way to its rights.
            NsKind::User => return err(EPERM),
            NsKind::Net => p.net_ns = id as u32,
            NsKind::Ipc => p.ipc_ns = id as u32,
            NsKind::Uts => {}
        }
        Ok(Sys::Ret(0))
    }

    /// `clone3`: the extensible clone. The common glibc/Wine thread path maps exactly onto [`Self::sys_clone`].
    fn sys_clone3(&mut self, p: &mut Process, tid: Pid, a: [u64; 6]) -> Result<Sys, i64> {
        let (base, size) = (a[0], a[1] as usize);
        if size < 64 {
            return err(EINVAL);
        }
        let flags = p.mem.read_u64(base)?;
        let pidfd = p.mem.read_u64(base + 8)?;
        let child_tid = p.mem.read_u64(base + 16)?;
        let parent_tid = p.mem.read_u64(base + 24)?;
        let exit_signal = p.mem.read_u64(base + 32)?;
        let stack = p.mem.read_u64(base + 40)?;
        let stack_size = p.mem.read_u64(base + 48)?;
        let tls = p.mem.read_u64(base + 56)?;
        // set_tid (a PID namespace request) is not supported.
        if size >= 72 && p.mem.read_u64(base + 64)? != 0 {
            return err(EINVAL);
        }
        if size >= 80 && p.mem.read_u64(base + 72)? != 0 {
            return err(EINVAL);
        }
        if flags & 0xff != 0 || exit_signal > 64 {
            return err(EINVAL); // clone3 keeps the exit signal out of the flag word
        }
        let sp = if stack == 0 { 0 } else { stack.checked_add(stack_size).ok_or(EINVAL)? };
        if flags & 0x1000 == 0 {
            return self.sys_clone(p, tid, [flags | exit_signal, sp, parent_tid, child_tid, tls, 0]);
        }
        let r = self.sys_clone(p, tid, [flags | exit_signal, sp, pidfd, child_tid, tls, 0])?;
        if flags & 0x10_0000 != 0 {
            p.mem.write_u32(parent_tid, self.next_id)?;
        }
        Ok(r)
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
            b.borrow_mut().read_file(off as usize, &mut data[..n]);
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
        if inp.borrow().flags & 3 == 1 || out.borrow().flags & 3 == 0 {
            return err(EBADF);
        }
        // Programs ask for as much as can be; the newest bytes of a mapped file are in the page cache.
        let cache = self.page_cache.get(&spath).cloned();
        let size = match &cache {
            Some(b) => b.borrow().len() as u64,
            None => self.fs.lstat(&spath)?.size,
        };
        let mut data = vec![0u8; count.min(size.saturating_sub(soff).min(1 << 20) as usize)];
        let n = match &cache {
            Some(b) => b.borrow_mut().read_file(soff as usize, &mut data),
            None => self.fs.read(&spath, soff, &mut data)?,
        };
        if n == 0 {
            return Ok(Sys::Ret(0));
        }
        let w = self.fs.write(&dpath, doff, &data[..n])?;
        if let Some(b) = self.page_cache.get(&dpath) {
            b.borrow_mut().write_file(doff as usize, &data[..w]);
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
            if tls >= USER_TOP {
                return err(EPERM);
            }
            (regs.seg.fs, regs.fs_base) = (0, tls);
        }
        let new = self.alloc_id();
        let mask = self.threads[&tid].sigmask;
        let parent_fx = self.threads[&tid].fx.clone(); // children start with the parent's FPU state
        let (seccomp, no_new_privs) = (self.threads[&tid].seccomp.clone(), self.threads[&tid].no_new_privs);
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
            let name = self.threads[&tid].name.clone();
            let affinity = self.threads[&tid].affinity;
            self.add_thread(Thread { sigmask: mask, clear_tid: clear, fx: parent_fx, name, affinity, seccomp, no_new_privs, ..Thread::new(new, p.pid, regs) });
            return Ok(Sys::Ret(new as i64));
        }
        // fork, or vfork / posix_spawn (CLONE_VM | CLONE_VFORK), which shares the memory
        if self.procs.len() >= 4096 {
            return err(EAGAIN);
        }
        let vm_shared = flags & 0x100 != 0;
        if flags & 0x200 != 0 && p.fs_group == 0 {
            p.fs_group = self.new_fs_group();
        }
        let mut child = p.clone();
        if flags & 0x200 == 0 {
            child.fs_group = 0;
        }
        self.enter_new(&mut child, flags)?;
        if !vm_shared {
            child.mem = Space::new(p.mem.fork());
        }
        child.pid = new;
        child.ppid = p.pid;
        child.threads = vec![new];
        child.exit = None;
        (child.pending, child.stopped, child.report, child.pdeath, child.subreaper) = (0, false, None, 0, false);
        (child.cpu_ns, child.gpu_ns, child.child_ns, child.io_read, child.io_write, child.start_ns) = (0, 0, 0, 0, 0, self.now_ns);
        child.infos.clear();
        child.alarms.clear();
        self.shm_inherited(p);
        // CLONE_NEWPID gives the child a fresh namespace where it is PID 1; otherwise it
        // inherits the parent's child namespace and the next local pid.
        if flags & 0x2000_0000 != 0 {
            let ns = self.new_pid_ns();
            child.local_pid = ns.borrow_mut().alloc(new);
            child.child_pid_ns = ns;
        } else if Rc::ptr_eq(&p.child_pid_ns, &self.root_pid_ns) {
            // The root namespace is the one clone() answers in: getpid() in the child must equal
            // the pid the parent got back (Firefox's IPC aborts in SetOtherPid otherwise).
            child.child_pid_ns = self.root_pid_ns.clone();
            child.local_pid = new;
        } else {
            let ns = p.child_pid_ns.clone();
            let local = ns.borrow_mut().alloc(new);
            child.child_pid_ns = ns;
            child.local_pid = local;
        }
        child.pid_ns = child.child_pid_ns.clone();
        // Each side gets the number it knows the child by.
        let (own, shown) = (child.local_pid, if Rc::ptr_eq(&child.pid_ns, &p.pid_ns) { child.local_pid } else { new });
        for f in child.fds.values() {
            let _ = f; // shared open-file descriptions: Rc clone already bumped refs
        }
        if flags & 0x10_0000 != 0 && flags & 0x1000 == 0 {
            p.mem.write_u32(ptid, shown)?;
            child.mem.write_u32(ptid, shown).ok();
        }
        if flags & 0x100_0000 != 0 {
            child.mem.write_u32(ctid, own).ok();
        }
        let clear = if flags & 0x20_0000 != 0 { ctid } else { 0 };
        self.procs.insert(new, child);
        let (name, altstack) = (self.threads[&tid].name.clone(), if vm_shared { (0, 0) } else { self.threads[&tid].altstack });
        let affinity = self.threads[&tid].affinity;
        self.add_thread(Thread { sigmask: mask, altstack, clear_tid: clear, fx: parent_fx, name, affinity, seccomp, no_new_privs, ..Thread::new(new, new, regs) });
        if flags & 0x1000 != 0 {
            // CLONE_PIDFD: the parent gets a descriptor of the child (where clone() returns the tid)
            let f = self.new_fd(FKind::PidFd(new), 0);
            let fd = self.alloc_fd(p, 0)?;
            p.fds.insert(fd, FdEnt { file: f, cloexec: true });
            p.mem.write_u32(ptid, fd as u32)?;
        }
        if flags & 0x4000 != 0 {
            return Ok(self.block(tid, Wait::VFork(new), 0, a, None, false));
        }
        Ok(Sys::Ret(shown.into()))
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
        let seen = if path.starts_with("/proc/") { abs } else { path_seen(&p.cwd, &path) };
        let l = self.load(&ns, &mut mem, &seen, &argv, &envp, seed)?;
        let regs = Regs { rip: l.entry, rsp: l.sp, rflags: 0x202, ..Regs::default() };
        self.exec_commit(p, tid, mem, regs, l.exe, l.argv)?;
        (p.env, p.auxv) = (Rc::new(envp), Rc::new(l.auxv));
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
        p.mem = Space::new(mem);
        p.exe = exe;
        p.argv = argv;
        p.peak = (0, 0);
        for s in 1..65 {
            if p.acts[s].handler > 1 {
                p.acts[s] = SigAct::default();
            }
        }
        let closing: Vec<i32> = p.fds.iter().filter(|(_, f)| f.cloexec).map(|(&k, _)| k).collect();
        for k in closing {
            if let Some(f) = p.fds.remove(&k) {
                self.close_file(p, f.file);
            }
        }
        let others: Vec<Pid> = p.threads.iter().copied().filter(|&t| t != tid).collect();
        for t in others {
            self.remove_thread(t);
        }
        p.threads = vec![tid];
        p.alarms.retain(|id, _| *id < 0); // POSIX timers go, setitimer's stay
        for id in core::mem::take(&mut p.shm).into_values() {
            self.shm_left(id);
        }
        let t = self.threads.get_mut(&tid).unwrap();
        if p.uid != 0 {
            p.caps = (0, 0);
        }
        t.name = String::new();
        t.robust = 0;
        t.regs = regs;
        t.fx = fx_default();
        t.altstack = (0, 0);
        t.clear_tid = 0;
        self.vfork_done(p.pid);
        Ok(())
    }
}

/// Highest descriptor count ever handed out, whatever RLIMIT_NOFILE says (Linux's fs.nr_open default).
const NOFILE_MAX: u64 = 1 << 20;



/// The path a program is started by, absolute (a script sees it as `$0`).
fn path_seen(cwd: &str, path: &str) -> String {
    if path.starts_with('/') { path.into() } else { format!("{}/{path}", cwd.trim_end_matches('/')) }
}

impl Process {
    /// `getrlimit`: soft and hard.
    fn limit(&self, res: u32) -> (u64, u64) {
        if res == 7 { self.nofile } else { self.limits.get(&res).copied().unwrap_or_else(|| rlimit(res)) }
    }
}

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
    (t[27], t[31]) = (26, 23); // VSUSP, VWERASE
    t
}
