//! Kernel side of the Linux subsystem: builds user page tables from `loos_lin::mem::UserMem`,
//! enters ring 3 through `run_user` (usermode.S) and services SYSCALLs / exceptions with
//! `LinSystem`. Single CPU, preemptive: a thread runs until it traps or its time slice (local-APIC one-shot timer,
//! [`SLICE_US`]) ends, then the next runnable thread gets the CPU, as with Linux's scheduler tick.

use alloc::collections::BTreeMap;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::arch::asm;
use core::cell::UnsafeCell;
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use loos_lin::fs::{LinFs, MemFs};
use loos_lin::mem::{UserMem, PROT_EXEC, PROT_WRITE};
use loos_lin::sys::{Delivery, LinSystem, Pid, Sys};
use loos_shell::desktop::Desktop;
use loos_shell::hosted::HostEvent;
use crate::smp;

#[derive(Clone, Copy)]
#[repr(C, align(64))]
pub(crate) struct UFrame {
    pub(crate) gpr: [u64; 16],
    pub(crate) vector: u64,
    pub(crate) error: u64,
    pub(crate) rip: u64,
    pub(crate) cs: u64,
    pub(crate) rflags: u64,
    pub(crate) rsp: u64,
    pub(crate) ss: u64,
    pub(crate) cr3: u64,
    /// XSAVE (or FXSAVE) image; usermode.S does `xsave`/`xrstor 192(frame)`, which must be 64-byte aligned.
    pub(crate) fx: [u8; loos_lin::sys::FX_SIZE],
}

const _: () = assert!(core::mem::offset_of!(UFrame, fx) == 192, "UFrame.fx must sit where usermode.S saves the FPU state");

/// Application processors that can run Linux threads.
const MAX_AP: usize = 8;
const AP_IDLE: u32 = 0;
const AP_REQ: u32 = 1;
const AP_WORK: u32 = 2;
const AP_TRAP: u32 = 3;
const AP_STOP: u32 = 4;

const EMPTY_FRAME: UFrame = UFrame {
    gpr: [0; 16],
    vector: 0,
    error: 0,
    rip: 0,
    cs: loos_lin::sys::USER_CS as u64,
    rflags: 2,
    rsp: 0,
    ss: loos_lin::sys::USER_SS as u64,
    cr3: 0,
    fx: [0; loos_lin::sys::FX_SIZE],
};

/// One AP mailbox. The BSP owns the LinSystem and fills the frame; the AP only executes it.
struct ApSlot {
    frame: UnsafeCell<UFrame>,
    fs: AtomicU64,
    gs: AtomicU64,
    tid: AtomicU32,
    state: AtomicU32,
    cr2: AtomicU64,
    /// TSC cycles the AP spent inside `run_user` on its last slice (read by the BSP at the trap).
    cycles: AtomicU64,
}
// SAFETY: access to `frame` is handed between the BSP and exactly one AP by the `state` protocol
// (REQ -> WORK -> TRAP -> WORK/IDLE) with acquire/release ordering.
unsafe impl Sync for ApSlot {}
impl ApSlot {
    const fn new() -> Self {
        Self { frame: UnsafeCell::new(EMPTY_FRAME), fs: AtomicU64::new(0), gs: AtomicU64::new(0), tid: AtomicU32::new(0), state: AtomicU32::new(AP_IDLE), cr2: AtomicU64::new(0), cycles: AtomicU64::new(0) }
    }
}
static AP: [ApSlot; MAX_AP] = [const { ApSlot::new() }; MAX_AP];
static AP_ACTIVE: AtomicBool = AtomicBool::new(false);

/// Runs on an AP: request work from the BSP, enter ring 3, hand the trap back, repeat.
pub(crate) fn lin_ap_worker(cpu: u32) {
    let cpu = cpu as usize;
    if cpu == 0 || cpu >= MAX_AP {
        return;
    }
    let slot = &AP[cpu];
    let mut run = false;
    loop {
        if !run {
            if !AP_ACTIVE.load(Ordering::Acquire) {
                if slot.state.load(Ordering::Acquire) == AP_STOP {
                    return;
                }
                slot.state.store(AP_IDLE, Ordering::Release);
                core::hint::spin_loop();
                continue;
            }
            slot.state.store(AP_REQ, Ordering::Release);
            loop {
                match slot.state.load(Ordering::Acquire) {
                    AP_WORK => break,
                    AP_STOP => return,
                    AP_IDLE => break,
                    _ => core::hint::spin_loop(),
                }
            }
            if slot.state.load(Ordering::Acquire) != AP_WORK {
                core::hint::spin_loop();
                continue;
            }
        }
        run = false;
        let frame = unsafe { &mut *slot.frame.get() };
        let mut cr2 = 0u64;
        // SAFETY: FS/GS MSRs and ring-3 entry on this AP; the frame was filled by the BSP.
        let v = unsafe {
            wrmsr(MSR_FS_BASE, slot.fs.load(Ordering::Relaxed));
            wrmsr(MSR_KERNEL_GS_BASE, slot.gs.load(Ordering::Relaxed));
            if user_timer_ok_cpu(cpu as u32) != 0 {
                user_timer_arm_cpu(cpu as u32, SLICE_US);
            }
            let c0 = rdtsc();
            let v = run_user(frame);
            let c1 = rdtsc();
            slot.cycles.store(c1.wrapping_sub(c0), Ordering::Relaxed);
            cr2 = read_cr2();
            user_timer_stop_cpu(cpu as u32);
            if v == VEC_TICK {
                user_timer_eoi_cpu(cpu as u32);
            }
            v
        };
        frame.vector = v;
        slot.cr2.store(cr2, Ordering::Release);
        if !AP_ACTIVE.load(Ordering::Acquire) {
            slot.state.store(AP_STOP, Ordering::Release);
            return;
        }
        slot.state.store(AP_TRAP, Ordering::Release);
        loop {
            match slot.state.load(Ordering::Acquire) {
                AP_WORK => {
                    run = true;
                    break;
                }
                AP_IDLE => break,
                AP_STOP => return,
                _ => core::hint::spin_loop(),
            }
        }
    }
}


/// Vector run_user returns when the time-slice timer ended the user thread's run.
pub(crate) const VEC_TICK: u64 = 0x20;
/// Time slice of a user thread (Linux's desktop scheduler granularity is a few milliseconds).
const SLICE_US: u32 = 4000;

/// Enter ring 3 with `f` until the next SYSCALL, exception or timer tick; returns the vector (0x100 = syscall). The
/// XSAVE image is made safe for XRSTOR before and complete after (see `loos_lin::sys::fx_sanitize`/`fx_normalize`).
/// Ring-3 entry state (SYSCALL MSRs, FPU/AVX, slice timer); idempotent. Tells the Linux layer which XSAVE features
/// the CPU saves, for signal frames and image fix-ups.
pub(crate) unsafe fn user_init() {
    // SAFETY: plain kernel calls.
    unsafe {
        user_init_raw();
        loos_lin::sys::set_xstate(user_xstate_features(), user_xstate_size());
    }
}

pub(crate) unsafe fn run_user(f: &mut UFrame) -> u64 {
    loos_lin::sys::fx_sanitize(&mut f.fx);
    // SAFETY: the caller hands a fully initialised frame; the image was just sanitised.
    let v = unsafe { run_user_raw(f) };
    loos_lin::sys::fx_normalize(&mut f.fx);
    v
}

extern "C" {
    #[link_name = "run_user"]
    fn run_user_raw(f: *mut UFrame) -> u64;
    pub(crate) fn user_timer_ok() -> i32;
    pub(crate) fn user_timer_arm(us: u32);
    pub(crate) fn user_timer_stop();
    pub(crate) fn user_timer_eoi();
    fn user_timer_ok_cpu(cpu: u32) -> i32;
    fn user_timer_arm_cpu(cpu: u32, us: u32);
    fn user_timer_stop_cpu(cpu: u32);
    fn user_timer_eoi_cpu(cpu: u32);
    fn user_xstate_features() -> u32;
    fn user_xstate_size() -> u32;
    fn serial_putc(c: i8);
    fn serial_puts(s: *const u8);
    pub(crate) fn time_us() -> u64;
    fn rtc_unix() -> u64;
    #[link_name = "user_init"]
    fn user_init_raw();
    /// Copy the kernel video backbuffer to the screen.
    fn gui_present();
    /// Copy one rectangle of the kernel video backbuffer to the screen.
    fn gui_present_rect(x: i32, y: i32, w: i32, h: i32);
    fn ps2_init();
    fn ps2_poll_raw(out: *mut KRaw) -> i32;
}

/// `struct kraw` (kernel.h): one PS/2 event, keys as Linux evdev codes.
#[repr(C)]
#[derive(Default)]
struct KRaw {
    ty: i32,
    key: u32,
    down: i32,
    dx: i32,
    dy: i32,
    buttons: u32,
}

const P: u64 = 1;
const W: u64 = 2;
const U: u64 = 4;
const NX: u64 = 1 << 63;
pub(crate) const MSR_FS_BASE: u32 = 0xC000_0100;
const MSR_KERNEL_GS_BASE: u32 = 0xC000_0102;

/// Decimal / hex number on the serial line and the on-screen console.
fn dec(v: u64) {
    say(&alloc::format!("{v}"));
}
fn hex(v: u64) {
    say(&alloc::format!("{v:#018x}"));
}

pub(crate) fn say(s: &str) {
    for b in s.bytes() {
        // SAFETY: serial_putc is plain port I/O.
        unsafe { serial_putc(b as i8) };
    }
    console_log(s.as_bytes());
}

/// The on-screen console: the last lines of serial output (program output and `lin:` messages),
/// so a running Linux program is visibly alive before it opens a window.
struct ConsoleLog {
    lines: alloc::collections::VecDeque<Vec<u8>>,
    changed: bool,
}

struct LogCell(core::cell::UnsafeCell<Option<ConsoleLog>>);
// SAFETY: the kernel runs this code on one CPU, never from interrupts.
unsafe impl Sync for LogCell {}
static LOG: LogCell = LogCell(core::cell::UnsafeCell::new(None));
const LOG_LINES: usize = 40;

fn console_log(bytes: &[u8]) {
    // SAFETY: single-threaded kernel (see LogCell).
    let log = unsafe { &mut *LOG.0.get() }.get_or_insert_with(|| ConsoleLog { lines: alloc::collections::VecDeque::from([Vec::new()]), changed: true });
    for &b in bytes {
        match b {
            b'\n' => {
                // Detail lines (indented diagnostics: thread and memory dumps, syscall traces) stay on the
                // serial log; drawing them all slows the program down.
                let l = log.lines.back_mut().unwrap();
                if l.starts_with(b"lin:   ") || l.starts_with(b" ") {
                    l.clear();
                    continue;
                }
                log.lines.push_back(Vec::new());
                if log.lines.len() > LOG_LINES {
                    log.lines.pop_front();
                }
            }
            b'\r' => {}
            _ => {
                let l = log.lines.back_mut().unwrap();
                if l.len() < 240 {
                    l.push(if b == b'\t' { b' ' } else { b });
                }
            }
        }
    }
    log.changed = true;
}

/// Draw the console panel over the bottom of `fb`. Returns false when there is nothing to draw.
fn draw_console(fb: &mut [u32], screen: (i32, i32)) {
    use loos_shell::draw::{Canvas, Rect as SRect};
    // SAFETY: single-threaded kernel (see LogCell).
    let Some(log) = (unsafe { &mut *LOG.0.get() }) else { return };
    log.changed = false;
    let (w, h) = screen;
    let line_h = 16;
    let rows = log.lines.len() as i32;
    let panel_h = (rows * line_h + 34).min(h * 2 / 3);
    let mut c = Canvas { px: &mut fb[..(w * h) as usize], w, h, stride: w, scale: 0 };
    let all = SRect::new(0, 0, w, h);
    let top = h - panel_h;
    c.fill(all, SRect::new(0, top, w, panel_h), 0xE0101418);
    let font = loos_shell::font_data::regular();
    loos_shell::text::draw(&mut c, all, 12, top + 6, b"Linux console  (F12 hides/shows)", 0xFF8FB4FF, &font, 13);
    let visible = ((panel_h - 28) / line_h).max(0) as usize;
    let first = log.lines.len().saturating_sub(visible);
    for (i, l) in log.lines.iter().skip(first).enumerate() {
        let color = if l.starts_with(b"lin:") { 0xFFFFD27F } else { 0xFFE6E6E6 };
        loos_shell::text::draw(&mut c, all, 12, top + 26 + i as i32 * line_h, l, color, &font, 13);
    }
}

fn console_changed() -> bool {
    // SAFETY: single-threaded kernel (see LogCell).
    unsafe { &*LOG.0.get() }.as_ref().is_some_and(|l| l.changed)
}

const TABLE: core::alloc::Layout = match core::alloc::Layout::from_size_align(4096, 4096) {
    Ok(l) => l,
    Err(_) => panic!(),
};

/// A zeroed page-table page from the kernel heap (identity mapped), or null.
unsafe fn new_table() -> *mut u64 {
    // SAFETY: non-zero-sized layout.
    unsafe { alloc::alloc::alloc_zeroed(TABLE) as *mut u64 }
}

/// Free a user page-table tree from [`build_pml4`]: every table below the user half, never the
/// shared kernel entry (511). The CPU must not be using it (run_user switches back to the kernel CR3).
pub(crate) fn free_pml4(pml4: u64) {
    unsafe fn level(t: *mut u64, depth: u32) {
        // SAFETY: `t` is a table from new_table; present non-leaf entries point at tables we allocated.
        unsafe {
            if depth < 3 {
                for i in 0..512 {
                    let e = *t.add(i);
                    if e & P != 0 {
                        level((e & 0x000f_ffff_ffff_f000) as *mut u64, depth + 1);
                    }
                }
            }
            alloc::alloc::dealloc(t as *mut u8, TABLE);
        }
    }
    if pml4 == 0 {
        return;
    }
    let t = pml4 as *mut u64;
    // SAFETY: as above; entry 511 is the kernel's, cleared so it is not walked.
    unsafe {
        *t.add(511) = 0;
        level(t, 0);
    }
}

pub(crate) fn read_cr3() -> u64 {
    let v: u64;
    // SAFETY: reading CR3 is side-effect free.
    unsafe { asm!("mov {}, cr3", out(reg) v, options(nomem, nostack)) };
    v
}

pub(crate) fn rdtsc() -> u64 {
    let (lo, hi): (u32, u32);
    // SAFETY: rdtsc only reads the timestamp counter.
    unsafe { asm!("rdtsc", out("eax") lo, out("edx") hi, options(nomem, nostack)) };
    (u64::from(hi) << 32) | u64::from(lo)
}

/// Nanoseconds per TSC tick in 32.32 fixed point, measured against the kernel clock over 20 ms.
fn tsc_mult() -> u64 {
    // SAFETY: monotonic microsecond clock.
    let (u0, t0) = (unsafe { time_us() }, rdtsc());
    let mut u1 = u0;
    while u1 - u0 < 20_000 {
        // SAFETY: as above.
        u1 = unsafe { time_us() };
    }
    let ticks = rdtsc().wrapping_sub(t0).max(1);
    ((((u1 - u0) * 1000) as u128) << 32).checked_div(ticks as u128).unwrap_or(1 << 32) as u64
}

pub(crate) fn read_cr2() -> u64 {
    let v: u64;
    // SAFETY: reading CR2 is side-effect free.
    unsafe { asm!("mov {}, cr2", out(reg) v, options(nomem, nostack)) };
    v
}

pub(crate) unsafe fn wrmsr(msr: u32, v: u64) {
    // SAFETY: caller passes a valid MSR.
    unsafe { asm!("wrmsr", in("ecx") msr, in("eax") v as u32, in("edx") (v >> 32) as u32, options(nomem, nostack)) };
}

/// Build a PML4 mapping every page of `mem` as user memory; entry 511 (kernel image) is shared.
pub(crate) fn build_pml4(mem: &UserMem) -> u64 {
    // SAFETY: tables come from kalloc (identity mapped); indices are masked to 0..512.
    unsafe {
        let pml4 = new_table();
        if pml4.is_null() {
            return 0;
        }
        let kernel = read_cr3() & 0x000f_ffff_ffff_f000;
        *pml4.add(511) = *(kernel as *const u64).add(511);
        let mut ok = true;
        mem.for_each_page(|va, pa, prot| ok &= map_page(pml4, va, pa, prot));
        if !ok {
            free_pml4(pml4 as u64);
            return 0;
        }
        pml4 as u64
    }
}

/// The leaf entry for `va` in `pml4` (0 when unmapped).
fn leaf_of(pml4: u64, va: u64) -> u64 {
    // SAFETY: tables come from kalloc (identity mapped); indices are masked to 0..512.
    unsafe {
        let mut t = pml4 as *const u64;
        for shift in [39u32, 30, 21] {
            let e = *t.add(((va >> shift) & 511) as usize);
            if e & P == 0 {
                return 0;
            }
            t = (e & 0x000f_ffff_ffff_f000) as *const u64;
        }
        *t.add(((va >> 12) & 511) as usize)
    }
}

/// Set (or with `prot == 0`, clear) the leaf entry for `va` in `pml4`. False when out of memory.
pub(crate) fn map_page(pml4: *mut u64, va: u64, pa: u64, prot: u32) -> bool {
    // SAFETY: tables come from kalloc (identity mapped); indices are masked to 0..512.
    unsafe {
        let mut t = pml4;
        for shift in [39u32, 30, 21] {
            let e = t.add(((va >> shift) & 511) as usize);
            if *e & P == 0 {
                if prot == 0 {
                    return true;
                }
                let n = new_table();
                if n.is_null() {
                    return false;
                }
                *e = n as u64 | P | W | U;
            }
            t = (*e & 0x000f_ffff_ffff_f000) as *mut u64;
        }
        let leaf = if prot == 0 { 0 } else { pa | P | U | if prot & PROT_WRITE != 0 { W } else { 0 } | if prot & PROT_EXEC == 0 { NX } else { 0 } };
        *t.add(((va >> 12) & 511) as usize) = leaf;
        // Drop a stale translation if this table is live (others are flushed by the next CR3 load).
        if read_cr3() & 0x000f_ffff_ffff_f000 == pml4 as u64 {
            asm!("invlpg [{}]", in(reg) va, options(nostack));
        }
        true
    }
}


/// The Linux layer's view of the kernel network: the NIC-backed stack and its pump.
struct KLinNet;

impl loos_lin::sys::LinNet for KLinNet {
    fn stack(&mut self) -> Option<&mut loos_net::stack::Stack> {
        crate::sys::net_stack()
    }
    fn pump(&mut self, now_ms: u64) {
        crate::sys::loos_net_poll(now_ms);
    }
    fn dns_server(&self) -> Option<[u8; 4]> {
        crate::sys::dns_server()
    }
}

struct Lin {
    sys: LinSystem<MemFs>,
    /// LoOS Prism: macOS (Mach-O) processes living in `sys`.
    prism: loos_prism::Prism,
    pml4: BTreeMap<Pid, (u64, u64)>,
    last: Pid,
    /// Win32k desktop of the `liblooswin` bridge (LoOS API test programs); drawn over the shell while it has windows.
    desk: alloc::rc::Rc<core::cell::RefCell<loos_win32k::Win32k>>,
    /// The LoOS shell: Wayland windows become its windows (taskbar, Alt+Tab, snap). Null when headless.
    shell: *mut Desktop,
    /// Shell windows showing Wayland surfaces, keyed by (connection, wl_surface id), with the title last shown.
    wayland_windows: BTreeMap<(usize, u32), (i32, Vec<u8>)>,
    /// Window ids handed out when headless (no shell to own them).
    next_virtual: i32,
    /// When the clock was last read, and the hour and minute it said (the taskbar clock).
    clock_us: u64,
    hm: (i32, i32),
    /// `loos_shell::clipboard::generation()` last exchanged with the programs.
    clip_gen: u32,
    /// Kernel video backbuffer (`screen.0 * screen.1` pixels) or null when headless.
    back: *mut u32,
    screen: (i32, i32),
    dirty: bool,
    last_present_us: u64,
    /// PS/2 input is routed to Linux windows (only with a screen).
    input: bool,
    /// Held modifiers as XKB masks (Shift 1, Ctrl 4, Alt 8, Super 64) and Caps Lock (2).
    mods: u32,
    caps: bool,
    /// The console panel is shown (until the first window appears; F12 toggles).
    show_console: bool,
    /// Heartbeat: when the run started, when the last status line went out, syscalls so far.
    started_us: u64,
    beat_us: u64,
    syscalls: u64,
    /// Syscalls in the current heartbeat window, by (thread, number).
    hot: BTreeMap<(Pid, u64), u32>,
    /// TSC cycles per phase since the last heartbeat: loop, user, syscall, fault, present; then fault count.
    prof: [u64; 6],
    /// Presentation cost since the last heartbeat: TSC cycles and how many shows.
    present_cycles: u64,
    present_n: u64,
    /// Of that: rendering the shell, and blitting it to scan-out.
    render_cycles: u64,
    blit_cycles: u64,
    /// Spacing between Wayland frames (commit to commit) since the last heartbeat.
    frame_gap_cycles: u64,
    frame_gap_n: u64,
    last_frame_tsc: u64,
    /// TSC cycles spent handling each syscall number since the last heartbeat.
    sys_cycles: BTreeMap<u64, u64>,
    /// Wayland frames shown so far.
    frames_shown: u64,
    presents: u64,
    /// Input diagnostics: raw (mouse packets, keys) and what reached Wayland clients (pointer, keys).
    input_stats: [u64; 4],
    /// Threads preempted by the slice timer so far.
    preemptions: u64,
    /// Full page-table rebuilds (an address-space walk each) since the start.
    rebuilds: u64,
    /// Nanoseconds per TSC cycle (32.32 fixed point), for turning cycle counts into time.
    tsc_mult: u64,
    /// TSC cycles of the run loop's parts since the last heartbeat: clock advance, I/O polling, pick, page tables.
    lprof: [u64; 4],
    /// When the oldest key not yet followed by a new frame went to a Wayland client (input latency).
    key_at: Option<u64>,
    /// Threads currently executing on each AP (BSP scheduling must skip them).
    ap_tids: [Option<Pid>; MAX_AP],
    /// Round-robin cursor for handing work to APs.
    ap_last: Pid,
    /// Set when a thread on an AP ended the main process.
    main_status: Option<i32>,
    term: Option<crate::term::Term>,
    /// AP workers are running for this session.
    ap_enabled: bool,
    /// Diagnostics: AP frames handed out and traps serviced.
    ap_fills: u64,
    ap_traps: u64,
    /// TSC value at which the Linux clock was last sampled (for the vDSO time page on APs).
    tsc_clock: u64,
    /// The process the session is waiting on (AP traps compare against it).
    main_pid: Pid,
}

impl Lin {
    fn flush_console(&mut self) {
        if !self.sys.diag.is_empty() {
            say(&core::mem::take(&mut self.sys.diag));
        }
        let out = self.sys.console_take();
        for &b in &out {
            // SAFETY: port I/O.
            unsafe { serial_putc(b as i8) };
        }
        if !out.is_empty() {
            console_log(&out);
            if let Some(t) = self.term.as_mut() {
                t.write(&out);
                self.dirty = true;
            }
        }
    }

    fn cr3_for(&mut self, pid: Pid) -> u64 {
        let Some(p) = self.sys.process_mut(pid) else { return 0 };
        let ver = p.mem.version;
        let remap = p.mem.take_remap();
        if let Some(&(v, cr3)) = self.pml4.get(&pid) {
            if v == ver {
                // Kernel writes that allocated or un-shared pages: refresh just those entries.
                for va in remap {
                    let (pa, prot) = p.mem.pte(va).unwrap_or((0, 0));
                    if !map_page(cr3 as *mut u64, va, pa, prot) {
                        return 0;
                    }
                }
                return cr3;
            }
        }
        self.rebuilds += 1;
        let p = self.sys.process(pid).unwrap();
        let cr3 = build_pml4(&p.mem);
        if let Some((_, old)) = self.pml4.insert(pid, (ver, cr3)) {
            free_pml4(old);
        }
        // Tables of processes that are gone.
        let sys = &self.sys;
        let dead: Vec<Pid> = self.pml4.keys().copied().filter(|p| sys.process(*p).is_none()).collect();
        for d in dead {
            free_pml4(self.pml4.remove(&d).unwrap().1);
        }
        cr3
    }

    /// Pick a thread for the BSP, skipping threads an AP owns.
    fn pick(&mut self) -> Option<Pid> {
        let n = self.sys.threads().count();
        let mut after = self.last;
        for _ in 0..n {
            let tid = self.sys.next_runnable(after)?;
            after = tid;
            if self.ap_tids.iter().flatten().any(|&t| t == tid) {
                continue;
            }
            return Some(tid);
        }
        None
    }

    /// Pick a thread for an AP: runnable, not already on another CPU, and not a Prism process.
    fn pick_ap(&mut self) -> Option<Pid> {
        let n = self.sys.threads().count();
        let mut after = self.ap_last;
        for _ in 0..n {
            let tid = self.sys.next_runnable(after)?;
            after = tid;
            if self.ap_tids.iter().flatten().any(|&t| t == tid) {
                continue;
            }
            let pid = self.sys.thread(tid)?.pid;
            // Keep child processes on the BSP for now: cross-process wait/exit needs the process table
            // consistent while the BSP services an AP trap. Wine's game threads share the main pid.
            if pid != self.main_pid || self.prism.owns(pid) {
                continue;
            }
            self.ap_last = after;
            return Some(tid);
        }
        None
    }

    /// Fill an AP mailbox with `tid`'s ring-3 state. The BSP's `LinSystem` stays the only owner of the process.
    fn fill_ap(&mut self, cpu: usize, tid: Pid) -> bool {
        let Some(pid) = self.sys.thread(tid).map(|t| t.pid) else { return false };
        match self.sys.deliver_signal(tid) {
            Delivery::Killed(_) => return false,
            Delivery::Handler(_) | Delivery::None => {}
        }
        if self.sys.thread(tid).is_none() {
            return false;
        }
        // Without a working slice timer a user thread on this AP could never be recalled.
        if unsafe { user_timer_ok_cpu(cpu as u32) } == 0 {
            return false;
        }
        let cr3 = self.cr3_for(pid);
        if cr3 == 0 {
            return false;
        }
        let t = self.sys.thread(tid).unwrap();
        let r = t.regs;
        let f = unsafe { &mut *AP[cpu].frame.get() };
        f.gpr = [r.rax, r.rcx, r.rdx, r.rbx, 0, r.rbp, r.rsi, r.rdi, r.r8, r.r9, r.r10, r.r11, r.r12, r.r13, r.r14, r.r15];
        f.rip = r.rip;
        f.rsp = r.rsp;
        f.rflags = (r.rflags & 0xcd5) | 2 | 0x200; // IF on: the AP's slice timer preempts ring 3
        f.cr3 = cr3;
        f.fx = *t.fx;
        AP[cpu].fs.store(r.fs_base, Ordering::Relaxed);
        AP[cpu].gs.store(r.gs_base, Ordering::Relaxed);
        AP[cpu].tid.store(tid, Ordering::Release);
        self.ap_tids[cpu] = Some(tid);
        self.ap_fills += 1;
        self.sys.set_clock_page(self.tsc_clock, self.tsc_mult);
        AP[cpu].state.store(AP_WORK, Ordering::Release);
        true
    }

    /// Service AP mailboxes: hand out work, or take a trap and either resume the thread or let it go.
    fn service_aps(&mut self) {
        if !self.ap_enabled {
            return;
        }
        for cpu in 1..MAX_AP {
            match AP[cpu].state.load(Ordering::Acquire) {
                AP_REQ => {
                    if !AP_ACTIVE.load(Ordering::Acquire) {
                        AP[cpu].state.store(AP_IDLE, Ordering::Release);
                        continue;
                    }
                    let Some(tid) = self.pick_ap() else {
                        AP[cpu].state.store(AP_IDLE, Ordering::Release);
                        continue;
                    };
                    if !self.fill_ap(cpu, tid) {
                        self.ap_tids[cpu] = None;
                        AP[cpu].state.store(AP_IDLE, Ordering::Release);
                    }
                }
                AP_TRAP => {
                    let tid = AP[cpu].tid.load(Ordering::Acquire);
                    self.ap_tids[cpu] = None;
                    let resume = self.handle_ap_trap(cpu, tid);
                    if resume && AP_ACTIVE.load(Ordering::Acquire) && self.fill_ap(cpu, tid) {
                        // WORK already published.
                    } else {
                        AP[cpu].state.store(AP_IDLE, Ordering::Release);
                    }
                }
                _ => {}
            }
        }
    }

    /// TSC cycles converted to nanoseconds with this run's calibration (0 before calibration).
    fn cyc_ns(&self, cycles: u64) -> u64 {
        ((cycles as u128 * self.tsc_mult as u128) >> 32) as u64
    }

    /// Charges `cycles` of CPU time (user slice or syscall service) to a process.
    fn add_cpu(&mut self, pid: Pid, cycles: u64) {
        if cycles == 0 || self.tsc_mult == 0 {
            return;
        }
        let ns = self.cyc_ns(cycles);
        if let Some(p) = self.sys.process_mut(pid) {
            p.cpu_ns = p.cpu_ns.saturating_add(ns);
        }
    }

    /// A trap from an AP: save its frame, run the syscall/fault on the BSP, and report whether to resume it.
    fn handle_ap_trap(&mut self, cpu: usize, tid: Pid) -> bool {
        self.ap_traps += 1;
        let frame = unsafe { &*AP[cpu].frame.get() };
        let Some(pid) = self.sys.thread(tid).map(|t| t.pid) else { return false };
        // The AP's slice was user time for this process (measured there, charged here).
        let ap_cycles = AP[cpu].cycles.load(Ordering::Relaxed);
        if ap_cycles > 0 {
            self.add_cpu(pid, ap_cycles);
        }
        let vector = frame.vector;
        let g = frame.gpr;
        {
            let Some(t) = self.sys.thread_mut(tid) else { return false };
            let r = &mut t.regs;
            [r.rax, r.rcx, r.rdx, r.rbx, _, r.rbp, r.rsi, r.rdi, r.r8, r.r9, r.r10, r.r11, r.r12, r.r13, r.r14, r.r15] = g;
            r.rip = frame.rip;
            r.rsp = frame.rsp;
            r.rflags = frame.rflags;
            *t.fx = frame.fx;
        }
        if vector == VEC_TICK {
            self.preemptions += 1;
            return true;
        }
        if vector == 0x100 {
            let (nr, a) = (g[0], [g[7], g[6], g[2], g[10], g[8], g[9]]);
            self.syscalls += 1;
            *self.hot.entry((tid, nr)).or_insert(0) += 1;
            let t_sys0 = rdtsc();
            let r = self.sys.syscall(tid, nr, a);
            self.add_cpu(pid, rdtsc().wrapping_sub(t_sys0));
            match r {
                Sys::ProcessExit(st) => {
                    if pid == self.main_pid {
                        self.main_status = Some(st);
                    }
                    return false;
                }
                Sys::ThreadExit | Sys::Blocked => return false,
                Sys::ExecForeign => return false,
                _ => {}
            }
            if !LinSystem::<MemFs>::io_neutral(nr) {
                self.present_wayland();
            }
            return self.sys.thread(tid).is_some();
        }
        // Fault: the AP's CR2 is saved in its mailbox (the BSP's CR2 is unrelated).
        let cr2 = AP[cpu].cr2.load(Ordering::Acquire);
        let write = frame.error & 2 != 0;
        let fixed = vector == 14
            && match self.sys.process_mut(pid).and_then(|p| p.mem.handle_fault_kind(cr2, write, frame.error & 0x10 != 0)) {
                Some((va, pa, prot)) => match self.pml4.get(&pid) {
                    Some(&(_, cr3)) => map_page(cr3 as *mut u64, va, pa, prot),
                    None => true,
                },
                None => false,
            };
        if fixed {
            return true;
        }
        self.sys.fault(tid, vector, frame.error, cr2);
        self.sys.thread(tid).is_some()
    }

    /// Stop AP workers before the session returns, so no user code runs in a freed address space.
    fn stop_aps(&mut self) {
        if !self.ap_enabled {
            return;
        }
        AP_ACTIVE.store(false, Ordering::Release);
        for cpu in 1..MAX_AP {
            AP[cpu].state.store(AP_STOP, Ordering::Release);
        }
        let until = unsafe { time_us() }.saturating_add(500_000);
        while unsafe { time_us() } < until {
            let all = AP[1..].iter().all(|s| matches!(s.state.load(Ordering::Acquire), AP_STOP | AP_IDLE));
            if all {
                break;
            }
            core::hint::spin_loop();
        }
        self.ap_tids = [None; MAX_AP];
        self.ap_enabled = false;
    }

    fn shell(&mut self) -> Option<&mut Desktop> {
        // SAFETY: the shell is the kernel's single desktop object; the session is the only code using it meanwhile.
        unsafe { self.shell.as_mut() }
    }

    /// Screen position of a popup: its place next to the parent window, flipped to the other side of its anchor when
    /// it would leave the work area (if the program allows flipping), else slid back inside.
    fn popup_at(&mut self, conn: usize, frame: &loos_lin::wayland::Frame) -> Option<(i32, i32)> {
        let pl = frame.placed?;
        let pw = self.wayland_windows.get(&(conn, pl.parent))?.0;
        let d = self.shell()?;
        let pr = d.comp.get(pw)?.rect;
        let wa = d.comp.work_area;
        let (w, h) = (frame.width as i32, frame.height as i32);
        let mut x = pr.x + pl.x;
        let mut y = pr.y + pl.y;
        let out_x = |x: i32| x < wa.x || x + w > wa.x + wa.w;
        let out_y = |y: i32| y < wa.y || y + h > wa.y + wa.h;
        if out_x(x) && pl.adjust & 4 != 0 && !out_x(pr.x + pl.flip_x) {
            x = pr.x + pl.flip_x;
        }
        if out_y(y) && pl.adjust & 8 != 0 && !out_y(pr.y + pl.flip_y) {
            y = pr.y + pl.flip_y;
        }
        // slide (also when the program asked for nothing: a menu cut off by the screen edge is never useful)
        x = x.min(wa.x + wa.w - w).max(wa.x);
        y = y.min(wa.y + wa.h - h).max(wa.y);
        Some((x, y))
    }

    /// Clipboard bridge: a program's copy goes on the desktop clipboard; a desktop change is offered to programs.
    fn sync_clipboard(&mut self) {
        if let Some((conn, text)) = self.sys.take_clipboard() {
            let shown: String = String::from_utf8_lossy(&text[..text.len().min(40)]).chars().filter(|c| !c.is_control()).collect();
            say(&alloc::format!("lin: clipboard: copy of {} bytes from a program: \"{shown}\"\n", text.len()));
            loos_shell::clipboard::set(&text);
            self.clip_gen = loos_shell::clipboard::generation();
            self.sys.set_clipboard(Some(text), Some(conn));
        } else if self.clip_gen != loos_shell::clipboard::generation() {
            self.clip_gen = loos_shell::clipboard::generation();
            self.sys.set_clipboard(loos_shell::clipboard::get(), None);
        }
    }

    fn present_wayland(&mut self) {
        self.sync_clipboard();
        for (conn, frame) in self.sys.take_wayland_frames(self.back.is_null()) {
            let key = (conn, frame.surface);
            let title = if frame.title.is_empty() { frame.app_id.clone() } else { frame.title.clone() };
            let win = if let Some((w, shown)) = self.wayland_windows.get_mut(&key) {
                if *shown != title && !title.is_empty() {
                    *shown = title.clone();
                    let w = *w;
                    if let Some(d) = self.shell() {
                        d.host_title(w, &title);
                    }
                    w
                } else {
                    *w
                }
            } else {
                let name = if title.is_empty() { &b"Linux application"[..] } else { &title[..] };
                let (fw, fh) = (frame.width as i32, frame.height as i32);
                let at = self.popup_at(conn, &frame);
                let win = match self.shell() {
                    Some(d) => d.host_open(name, fw, fh, frame.toplevel, at),
                    None => {
                        self.next_virtual += 1;
                        self.next_virtual
                    }
                };
                if win == 0 {
                    continue;
                }
                self.wayland_windows.insert(key, (win, title.clone()));
                if self.show_console {
                    self.show_console = false; // the program draws in its own window now: the panel is not needed
                    self.dirty = true;
                }
                if frame.toplevel {
                    let surface = frame.surface;
                    self.sys.wayland_input(conn, |w| w.keyboard_focus(surface)); // a new top-level window has the focus
                }
                let at = self.shell().and_then(|d| d.comp.get(win).map(|w| (w.rect.x, w.rect.y))).unwrap_or((0, 0));
                // SAFETY: monotonic clock.
                let ms = (unsafe { time_us() } - self.started_us) / 1000;
                say(&alloc::format!("lin: wayland window \"{}\" {}x{} client at {},{} after {ms} ms\n", String::from_utf8_lossy(name), fw, fh, at.0, at.1));
                win
            };
            // a repositioned popup (xdg_popup.reposition) moves with its new place
            if let Some((x, y)) = self.popup_at(conn, &frame) {
                if let Some(d) = self.shell() {
                    if let Some(w) = d.comp.get(win).copied() {
                        if (w.rect.x, w.rect.y) != (x, y) {
                            d.comp.set_rect(win, loos_shell::draw::Rect::new(x, y, w.rect.w, w.rect.h));
                        }
                    }
                }
            }
            if let Some(d) = self.shell() {
                let t_hf = rdtsc();
                d.host_frame(win, frame.width as i32, frame.height as i32, &frame.pixels);
                // Uploading this process's frame to its window is its display ("GPU") work.
                let hf = rdtsc().wrapping_sub(t_hf);
                if hf > 0 {
                    if let Some(owner) = self.sys.sock_owner(conn) {
                        let ns = self.cyc_ns(hf);
                        if let Some(p) = self.sys.process_mut(owner) {
                            p.gpu_ns = p.gpu_ns.saturating_add(ns);
                        }
                    }
                }
            }
            self.dirty = true;
            self.frames_shown += 1;
            let t_frame = rdtsc();
            if self.last_frame_tsc != 0 {
                self.frame_gap_cycles += t_frame.wrapping_sub(self.last_frame_tsc);
                self.frame_gap_n += 1;
            }
            self.last_frame_tsc = t_frame;
            if let Some(t) = self.key_at.take() {
                // SAFETY: monotonic clock.
                say(&alloc::format!("lin: key to frame {} ms\n", (unsafe { time_us() } - t) / 1000));
            }
        }
        for key in self.sys.take_wayland_moves() {
            if let Some(&(w, _)) = self.wayland_windows.get(&key) {
                if let Some(d) = self.shell() {
                    d.host_begin_move(w);
                }
            }
        }
        for (conn, surface) in self.sys.take_wayland_activations() {
            // Activation names the window's root surface (what xdg toplevels pass): raise and focus it.
            if let Some(&(w, _)) = self.wayland_windows.get(&(conn, surface)) {
                if let Some(d) = self.shell() {
                    d.host_activate(w);
                }
                self.sys.wayland_input(conn, |s| s.keyboard_focus(surface));
                self.dirty = true;
            }
        }
        let mut gone = self.sys.take_wayland_closed();
        gone.extend(self.wayland_windows.keys().filter(|k| !self.sys.wayland_alive(k.0)).copied());
        for key in gone {
            if let Some((w, _)) = self.wayland_windows.remove(&key) {
                if let Some(d) = self.shell() {
                    d.host_close(w);
                }
                self.dirty = true;
            }
        }
        self.show();
    }

    /// PS/2 input goes to the shell, which applies its shortcuts and hands the rest to the focused window;
    /// what reached a Wayland window becomes Wayland events.
    fn poll_input(&mut self) {
        if !self.input {
            return;
        }
        let mut ev = KRaw::default();
        let mut any = false;
        // SAFETY: polled port I/O into a local struct.
        while unsafe { ps2_poll_raw(&mut ev) } != 0 {
            any = true;
            if ev.ty == 2 {
                self.input_stats[0] += 1;
                // A game that locked the pointer gets the raw delta and the desktop cursor stays put; the
                // shell still sees the buttons (click / focus handling), just not the motion.
                let captured = self.wayland_windows.keys().find_map(|&(conn, surface)| (self.sys.wayland_captured(conn) == Some(surface)).then_some((conn, surface)));
                if let Some((conn, surface)) = captured {
                    if let Some(d) = self.shell() {
                        d.pointer(0, 0, ev.buttons);
                    }
                    // SAFETY: monotonic clock.
                    let ms = (unsafe { time_us() } / 1000) as u32;
                    self.sys.wayland_input(conn, |w| w.pointer_relative(surface, ev.dx, ev.dy, ms));
                } else if let Some(d) = self.shell() {
                    d.pointer(ev.dx, ev.dy, ev.buttons);
                }
            } else {
                self.input_stats[1] += 1;
                self.key(ev.key, ev.down != 0);
            }
            self.dirty = true;
        }
        if any {
            self.route_host_events();
        }
    }

    /// The terminal has the screen until the program opens a window of its own.
    fn term_shown(&self) -> bool {
        self.term.is_some() && self.wayland_windows.is_empty()
    }

    fn key(&mut self, code: u32, down: bool) {
        if code == 88 {
            if down {
                self.show_console = !self.show_console; // F12: console panel on/off
                self.dirty = true;
            }
            return;
        }
        let bit = match code {
            42 | 54 => 1,
            29 | 97 => 4,
            56 | 100 => 8,
            125 | 126 => 64,
            _ => 0,
        };
        if down {
            self.mods |= bit;
        } else {
            self.mods &= !bit;
        }
        if code == 58 && down {
            self.caps = !self.caps;
        }
        if self.term_shown() {
            if down {
                let mut bytes = Vec::new();
                crate::term::key_bytes(code, self.mods & 1 != 0, self.mods & 4 != 0, self.caps, &mut bytes);
                if !bytes.is_empty() {
                    self.sys.tty_input(&bytes);
                    self.flush_console(); // the echo
                }
            }
            return;
        }
        if let Some(d) = self.shell() {
            d.key_evdev(code, down);
        }
    }

    /// What the user did to Wayland windows (through the shell) becomes Wayland events.
    fn route_host_events(&mut self) {
        let Some(d) = (unsafe { self.shell.as_mut() }) else { return };
        // SAFETY: monotonic clock.
        let ms = (unsafe { time_us() } / 1000) as u32;
        let (mods, lock) = (self.mods, if self.caps { 2 } else { 0 });
        let wins: Vec<((usize, u32), i32)> = self.wayland_windows.iter().map(|(k, (w, _))| (*k, *w)).collect();
        for ((conn, surface), win) in wins {
            while let Some(e) = d.host_event(win) {
                match e {
                    HostEvent::Motion { x, y } => self.sys.wayland_input(conn, |w| w.pointer_motion(surface, x, y, ms)),
                    HostEvent::Button { x, y, code, down } => {
                        self.input_stats[2] += 1;
                        self.sys.wayland_input(conn, |w| {
                            w.pointer_motion(surface, x, y, ms);
                            w.pointer_button(code, down, ms);
                        });
                    }
                    HostEvent::Key { code, down } => {
                        self.input_stats[3] += 1;
                        if self.key_at.is_none() {
                            // SAFETY: monotonic clock.
                            self.key_at = Some(unsafe { time_us() });
                        }
                        self.sys.wayland_input(conn, |w| {
                            w.keyboard_focus(surface);
                            w.key(code, down, (mods, 0, lock), ms);
                        });
                    }
                    HostEvent::Focus(true) => self.sys.wayland_input(conn, |w| w.keyboard_focus(surface)),
                    HostEvent::Focus(false) => {}
                    HostEvent::Resize { w, h } => {
                        let max = d.comp.get(win).is_some_and(|wd| wd.flags & loos_shell::compositor::WF_MAXIMIZED != 0);
                        self.sys.wayland_input(conn, |s| s.resize(surface, w.max(1) as u32, h.max(1) as u32, max));
                    }
                    HostEvent::Close => self.sys.wayland_input(conn, |w| w.close(surface)),
                }
            }
        }
    }

    /// One status line every 10 s, so a long start-up is visibly alive (serial and on-screen console).
    fn heartbeat(&mut self, now: u64) {
        let (procs, threads) = self.sys.counts();
        say(&alloc::format!(
            "lin: {}s running, {} syscalls, {} preemptions, {} page-table rebuilds, {} processes, {} threads, {} windows, {} frames, {} screen updates, input mouse/keys {}/{} -> app pointer/keys {}/{} (AP fills {} traps {})\n",
            (now - self.started_us) / 1_000_000,
            self.syscalls,
            self.preemptions,
            self.rebuilds,
            procs,
            threads,
            self.wayland_windows.len(),
            self.frames_shown,
            self.presents,
            self.input_stats[0],
            self.input_stats[1],
            self.input_stats[2],
            self.input_stats[3],
            self.ap_fills,
            self.ap_traps
        ));
        // The busiest thread/syscall pairs of the last 10 s: shows what a busy-but-stuck program spins on.
        let mut hot: Vec<((Pid, u64), u32)> = core::mem::take(&mut self.hot).into_iter().collect();
        hot.sort_by(|a, b| b.1.cmp(&a.1));
        let top: Vec<String> = hot.iter().take(8).map(|((t, nr), n)| alloc::format!("{}x {}#{} [{}:{}]", n, loos_lin::syscalls_generated::syscall_name(*nr), nr, t, self.sys.thread(*t).map_or("", |th| th.name.as_str()))).collect();
        say(&alloc::format!("lin:   busiest: {}\n", top.join(", ")));
        // Live processes by program: a growing count shows what keeps getting started.
        let mut names: BTreeMap<String, Vec<Pid>> = BTreeMap::new();
        for p in self.sys.live_processes() {
            let n = p.argv.iter().rev().find(|a| a.contains(".exe")).or(p.argv.first()).map(|a| a.rsplit(['/', '\\']).next().unwrap_or(a)).unwrap_or("?");
            names.entry(n.into()).or_default().push(p.pid);
        }
        let names: Vec<String> = names.iter().map(|(n, ps)| alloc::format!("{n}{ps:?}")).collect();
        say(&alloc::format!("lin:   live: {}\n", names.join(" ")));
        // Where syscall time goes (share of all syscall time), costliest first.
        let mut cost: Vec<(u64, u64)> = core::mem::take(&mut self.sys_cycles).into_iter().collect();
        cost.sort_by(|a, b| b.1.cmp(&a.1));
        let total = cost.iter().map(|c| c.1).sum::<u64>().max(1);
        // Calls per number in this window (from the per-thread counts), and the average cost of one call.
        let mut calls: BTreeMap<u64, u64> = BTreeMap::new();
        for ((_, nr), n) in &hot {
            *calls.entry(*nr).or_default() += u64::from(*n);
        }
        let ns_per_cycle = self.tsc_mult;
        let top: Vec<String> = cost.iter().take(10).map(|(nr, c)| {
            let n = calls.get(nr).copied().unwrap_or(0).max(1);
            let us = ((*c as u128 * ns_per_cycle as u128) >> 32) as u64 / n / 1000;
            alloc::format!("{}#{} {}% {}x {}us", loos_lin::syscalls_generated::syscall_name(*nr), nr, c * 100 / total, n, us)
        }).collect();
        let secs = ((total as u128 * ns_per_cycle as u128) >> 32) as u64 / 1_000_000;
        say(&alloc::format!("lin:   syscall total {secs} ms in this window\n"));
        say(&alloc::format!("lin:   syscall time: {}\n", top.join(", ")));
        let p = core::mem::take(&mut self.prof);
        let all = p[..5].iter().sum::<u64>().max(1);
        let pct = |i: usize| p[i] * 100 / all;
        let lp = core::mem::take(&mut self.lprof);
        say(&alloc::format!("lin:   loop parts (% of all): clock {} io {} pick {} poll-sweeps {}\n", lp[0] * 100 / all, lp[1] * 100 / all, lp[2] * 100 / all, lp[3] * 100 / all));
        say(&alloc::format!("lin:   time: loop {}%, user {}%, syscall {}%, fault {}% ({} faults), present {}%\n", pct(0), pct(1), pct(2), pct(3), p[5], pct(4)));
        let to_us = |c: u64| ((c as u128 * self.tsc_mult as u128) >> 32) as u64 / 1000;
        let pc = core::mem::take(&mut self.present_cycles);
        let pn = core::mem::take(&mut self.present_n).max(1);
        let gc = core::mem::take(&mut self.frame_gap_cycles);
        let gn = core::mem::take(&mut self.frame_gap_n).max(1);
        let rc = core::mem::take(&mut self.render_cycles);
        let bc = core::mem::take(&mut self.blit_cycles);
        say(&alloc::format!("lin:   present: {} shows, {} us each (render {} us, blit {} us); {} frames, {} us apart\n", pn, to_us(pc) / pn, to_us(rc) / pn, to_us(bc) / pn, gn, to_us(gc) / gn));
        // Every process's share, so a quiet process (a renderer waiting on something) is visible too.
        let mut per: BTreeMap<Pid, u32> = BTreeMap::new();
        for ((t, _), n) in &hot {
            if let Some(th) = self.sys.thread(*t) {
                *per.entry(th.pid).or_default() += n;
            }
        }
        let procs: Vec<String> = per.iter().map(|(pid, n)| {
            let kind = self.sys.process(*pid).and_then(|p| p.argv.iter().find_map(|a| a.strip_prefix("--type=")).map(String::from).or_else(|| p.argv.iter().rev().find(|a| a.contains(".exe")).or(p.argv.first()).map(|a| a.rsplit(['/', '\\']).next().unwrap_or(a).into()))).unwrap_or_else(|| "?".into());
            alloc::format!("{pid}:{kind}={n}")
        }).collect();
        say(&alloc::format!("lin:   per process: {}\n", procs.join(" ")));
        for (pid, n) in &per {
            if *n < 50 {
                let recent = self.sys.recent_syscalls(*pid);
                let lines: Vec<&str> = recent.lines().collect();
                for l in &lines[lines.len().saturating_sub(3)..] {
                    say(&alloc::format!("{l}\n"));
                }
            }
        }
        // Threads of the busiest process that made no syscall in these 10 s, with what they sleep in: a
        // renderer or compositor thread stuck on a lost wake-up shows here while the main thread keeps running.
        if let Some(pid) = hot.first().and_then(|((t, _), _)| self.sys.thread(*t)).map(|t| t.pid) {
            let quiet: Vec<String> = self.sys.threads().filter(|t| t.pid == pid && !hot.iter().any(|((h, _), _)| *h == t.tid)).map(|t| {
                let last = t.recent.back().map_or(String::from("-"), |(nr, a, _)| alloc::format!("{}({:#x},{:#x})", loos_lin::syscalls_generated::syscall_name(*nr), a[0], a[1]));
                let st = match &t.state {
                    loos_lin::sys::TState::Blocked { deadline: Some(d), .. } => alloc::format!("blocked{:+}ms", (*d as i64 - self.sys.now_ns as i64) / 1_000_000),
                    loos_lin::sys::TState::Blocked { .. } => String::from("blocked"),
                    _ => String::from("run"),
                };
                alloc::format!("{}:{}:{st}:{last}", t.tid, t.name)
            }).collect();
            say(&alloc::format!("lin:   quiet threads of {pid}: {}\n", quiet.join(" ")));
        }
        // Main threads of processes that were nearly idle in these 10 s, with their last calls: a child (a
        // browser tab) waiting for something its parent never sends shows here.
        let mut per: BTreeMap<Pid, u32> = BTreeMap::new();
        for ((t, _), n) in &hot {
            if let Some(th) = self.sys.thread(*t) {
                *per.entry(th.pid).or_default() += n;
            }
        }
        let mains: Vec<Pid> = self.sys.threads().filter(|t| t.tid == t.pid && per.get(&t.pid).copied().unwrap_or(0) < 200).map(|t| t.tid).collect();
        for m in mains {
            let recent = self.sys.recent_syscalls(m);
            let lines: Vec<&str> = recent.lines().collect();
            let st = self.sys.thread(m).map_or(String::new(), |t| alloc::format!("{:?}", t.state));
            say(&alloc::format!("lin:   idle main {m} {}: {}\n", st.chars().take(120).collect::<String>(), lines[lines.len().saturating_sub(4)..].join(" | ")));
        }
        // Who the busiest thread is and its last few calls (enough to tell a loop's shape).
        if let Some(((t, _), _)) = hot.first() {
            if let Some(p) = self.sys.thread(*t).and_then(|th| self.sys.process(th.pid)) {
                say(&alloc::format!("lin:   [{t}] is {}\n", p.argv.join(" ").chars().take(160).collect::<String>()));
            }
            let recent = self.sys.recent_syscalls(*t);
            let lines: Vec<&str> = recent.lines().collect();
            for l in &lines[lines.len().saturating_sub(6)..] {
                say(&alloc::format!("{l}\n"));
            }
        }
        // What the busiest threads' processes last saw as ready (a poll loop spinning on one fd shows here).
        let mut shown = Vec::new();
        for ((t, _), _) in hot.iter().take(3) {
            let Some(pid) = self.sys.thread(*t).map(|t| t.pid) else { continue };
            if shown.contains(&pid) {
                continue;
            }
            shown.push(pid);
            if let Some(r) = self.sys.last_ready.get(&pid) {
                say(&alloc::format!("lin:   pid {pid} last ready: {r}\n"));
            }
        }
    }

    /// Draw the shell (with the program windows in it) onto the screen, at most ~60 times a second.
    fn show(&mut self) {
        self.show_inner(false)
    }

    /// `force` skips the 60 Hz throttle: the session went idle, so whatever the throttle held back goes out
    /// now. The console's own rate limit still applies (rendering it is a whole-screen repaint).
    fn show_inner(&mut self, force: bool) {
        // SAFETY: monotonic clock.
        let now = unsafe { time_us() };
        if self.show_console && console_changed() && now.saturating_sub(self.last_present_us) >= 250_000 {
            self.dirty = true; // a console-only change redraws at most 4 times a second
        }
        if self.back.is_null() || self.shell.is_null() || (!force && now.saturating_sub(self.last_present_us) < 16_000) {
            return;
        }
        if self.term_shown() {
            if self.dirty {
                // SAFETY: the kernel owns a writable `w * h` backbuffer for the whole run.
                let frame = unsafe { core::slice::from_raw_parts_mut(self.back, (self.screen.0 * self.screen.1) as usize) };
                if let Some(t) = self.term.as_ref() {
                    t.draw(frame, self.screen.0, self.screen.1);
                }
                // SAFETY: plain kernel call; gui_vid was set before the session.
                unsafe { gui_present() };
                self.dirty = false;
                self.last_present_us = now;
            }
            return;
        }
        if now.saturating_sub(self.clock_us) >= 1_000_000 {
            self.clock_us = now;
            // SAFETY: plain C accessor (CMOS clock as Unix seconds).
            let t = unsafe { rtc_unix() } % 86_400;
            self.hm = ((t / 3600) as i32, (t / 60 % 60) as i32);
        }
        let (h, m) = self.hm;
        let bridge = !self.desk.borrow().top_levels().is_empty();
        let overlay = self.show_console || bridge;
        let Some(d) = (unsafe { self.shell.as_mut() }) else { return };
        d.tick((now / 1000) as u32, h, m); // the same clock the desktop host uses
        self.route_host_events(); // the tick may have moved or resized windows
        let Some(d) = (unsafe { self.shell.as_mut() }) else { return };
        let t_show = rdtsc();
        if overlay {
            if !self.dirty {
                // Nothing changed on screen, but a client may be waiting on a frame callback
                // (committed with no new pixels): answer it at display pace so paint
                // transactions that pace on vsync (Firefox) never stall.
                if now.saturating_sub(self.last_present_us) >= 8_000 && self.sys.has_wayland_frame_callbacks() {
                    self.sys.wayland_presented();
                    self.last_present_us = now;
                }
                return;
            }
            d.render_all();
            // SAFETY: the kernel owns a writable `w * h` backbuffer for the whole run.
            let frame = unsafe { core::slice::from_raw_parts_mut(self.back, (self.screen.0 * self.screen.1) as usize) };
            if bridge {
                self.desk.borrow_mut().compose(frame);
            }
            if self.show_console {
                draw_console(frame, self.screen);
            }
            let t_mid = rdtsc();
            self.render_cycles += t_mid.wrapping_sub(t_show);
            // SAFETY: plain kernel call; gui_vid was set before the session.
            unsafe { gui_present() };
            let blit_c = rdtsc().wrapping_sub(t_mid);
            self.blit_cycles += blit_c;
            crate::sys::add_kernel_gpu_ns(self.cyc_ns(blit_c));
        } else {
            let r = d.render();
            if r.w <= 0 || r.h <= 0 {
                // No damage to show, but a frame callback may still be owed (see overlay path).
                if now.saturating_sub(self.last_present_us) >= 8_000 && self.sys.has_wayland_frame_callbacks() {
                    self.sys.wayland_presented();
                    self.last_present_us = now;
                }
                self.dirty = false;
                return;
            }
            let t_mid = rdtsc();
            self.render_cycles += t_mid.wrapping_sub(t_show);
            // SAFETY: plain kernel call; the rectangle lies on screen.
            unsafe { gui_present_rect(r.x, r.y, r.w, r.h) };
            let blit_c = rdtsc().wrapping_sub(t_mid);
            self.blit_cycles += blit_c;
            crate::sys::add_kernel_gpu_ns(self.cyc_ns(blit_c));
        }
        self.present_cycles += rdtsc().wrapping_sub(t_show);
        self.present_n += 1;
        self.presents += 1;
        // The frames are on screen now: Wayland clients may draw their next one.
        self.sys.wayland_presented();
        self.dirty = false;
        self.last_present_us = now;
    }

    /// Run until process `main` ends. Returns its wait status (exit code << 8, or signal number).
    fn run(&mut self, main: Pid) -> i32 {
        self.main_pid = main;
        // The Linux clock runs on the TSC (the vDSO reads the same counter): calibrate it once.
        let mult = tsc_mult();
        self.tsc_mult = mult;
        let mut clock = rdtsc();
        let mut status = None;
        let mut idle_spins = 0u32;
        let mut last_io_us = 0u64;
        let mut frame: UFrame = UFrame { gpr: [0; 16], vector: 0, error: 0, rip: 0, cs: loos_lin::sys::USER_CS as u64, rflags: 2, rsp: 0, ss: loos_lin::sys::USER_SS as u64, cr3: 0, fx: *loos_lin::sys::fx_default() };
        // SAFETY: plain query of what user_init set up.
        let preempt = unsafe { user_timer_ok() } != 0;
        // The thread whose time slice the timer is counting (None: not armed).
        let mut slice_of: Option<Pid> = None;
        while status.is_none() {
            let t_loop = rdtsc();
            // SAFETY: monotonic microsecond clock.
            let now = unsafe { time_us() };
            let t = rdtsc();
            let sw = self.sys.sweeps();
            self.sys.advance(((t.wrapping_sub(clock) as u128 * mult as u128) >> 32) as u64);
            clock = t;
            let t_adv = rdtsc();
            if self.sys.sweeps() != sw {
                self.lprof[3] += t_adv.wrapping_sub(t);
            } else {
                self.lprof[0] += t_adv.wrapping_sub(t_loop);
            }
            // The NIC and PS/2 are hardware reads (VM exits), and poll_net re-checks every thread blocked in
            // poll(): once a millisecond is plenty. Doing it per syscall made a hundred idle poll() waiters
            // spin and cost most of the run time.
            if now.wrapping_sub(last_io_us) >= 1000 {
                last_io_us = now;
                if self.sys.net_attached() {
                    self.sys.poll_net(now / 1000);
                }
                self.poll_input();
            }
            let t_io = rdtsc();
            self.lprof[1] += t_io.wrapping_sub(t_adv);
            if now.saturating_sub(self.beat_us) >= 10_000_000 {
                self.beat_us = now;
                self.heartbeat(now);
            }
            // APs trap into the BSP; service their mailboxes before choosing BSP work.
            self.tsc_clock = clock;
            self.service_aps();
            if let Some(st) = self.main_status.take() {
                status = Some(st);
                self.stop_aps();
                break;
            }
            let t_pk = rdtsc();
            let picked = self.pick();
            self.lprof[2] += rdtsc().wrapping_sub(t_pk);
            let Some(tid) = picked else {
                slice_of = None;
                // Idle: take any Wayland frames committed while every thread blocked (a client
                // waiting on its frame callback must not starve here), then show them.
                self.present_wayland();
                self.show_inner(true); // idle: show any frame the throttle held back
                if self.ap_enabled && self.ap_tids.iter().any(Option::is_some) {
                    continue; // APs are running user threads; keep servicing their traps
                }
                if (self.sys.net_attached() && self.sys.io_waiters()) || (self.input && (self.term.is_some() || !self.wayland_windows.is_empty())) {
                    continue; // waiting for the network or the user: keep polling in real time
                }
                match self.sys.next_deadline() {
                    Some(d) => {
                        let wait = d.saturating_sub(self.sys.now_ns);
                        self.sys.advance(wait.max(1));
                        idle_spins = 0;
                        continue;
                    }
                    None => {
                        say("lin: deadlock (all threads blocked)\n");
                        self.stop_aps();
                        return -1;
                    }
                }
            };
            self.last = tid;
            let pid = self.sys.thread(tid).unwrap().pid;
            // Per-iteration CPU segments (cycles): user slice, syscall service, interpreter.
            let mut iter_user = 0u64;
            let mut iter_sys = 0u64;
            let mut iter_prism = 0u64;
            match self.sys.deliver_signal(tid) {
                Delivery::Killed(sig) => {
                    if pid == main {
                        status = Some(sig as i32);
                    }
                    self.flush_console();
                    continue;
                }
                Delivery::Handler(_) | Delivery::None => {}
            }
            if self.prism.is_arm(pid) {
                // Apple Silicon code never enters ring 3: the interpreter runs it against the same address space.
                idle_spins = 0;
                let t_pr = rdtsc();
                let exited = self.prism.run_arm(&mut self.sys, tid, 200_000);
                iter_prism = rdtsc().wrapping_sub(t_pr);
                self.add_cpu(pid, iter_prism);
                if let Some(Sys::ProcessExit(st)) = exited {
                    if pid == main {
                        status = Some(st);
                    }
                    self.prism.reap(&self.sys);
                }
                self.present_wayland();
                self.flush_console();
                if status.is_none() && self.sys.process(main).is_none() {
                    status = Some(0);
                }
                let kern = rdtsc().wrapping_sub(t_loop).saturating_sub(iter_prism);
                crate::sys::add_kernel_cpu_ns(self.cyc_ns(kern));
                continue;
            }
            if self.prism.owns(pid) {
                let t_pr = rdtsc();
                self.prism.resume(&mut self.sys, tid);
                iter_prism = rdtsc().wrapping_sub(t_pr);
                self.add_cpu(pid, iter_prism);
                // Finishing a call can exec (posix_spawn's child): the process may now be interpreted.
                if self.prism.is_arm(pid) || self.sys.thread(tid).is_none() {
                    continue;
                }
            }
            let prism = self.prism.owns(pid);
            let cr3 = self.cr3_for(pid);
            if cr3 == 0 {
                say("lin: out of memory building page tables\n");
                self.stop_aps();
                return -1;
            }
            let t = self.sys.thread(tid).unwrap();
            let r = t.regs;
            frame.gpr = [r.rax, r.rcx, r.rdx, r.rbx, 0, r.rbp, r.rsi, r.rdi, r.r8, r.r9, r.r10, r.r11, r.r12, r.r13, r.r14, r.r15];
            frame.rip = r.rip;
            frame.rsp = r.rsp;
            // IF on in ring 3 when the slice timer works: its tick (VEC_TICK) preempts code that never traps.
            frame.rflags = (r.rflags & 0xcd5) | 2 | if preempt { 0x200 } else { 0 };
            frame.cr3 = cr3;
            frame.fx = *self.sys.thread(tid).unwrap().fx;
            // vDSO clock: now_ns at TSC `clock`; advance() above uses the same reference, so it is continuous.
            self.sys.set_clock_page(clock, mult);
            // SAFETY: FS base MSR; run_user enters ring 3 with a fully initialised frame and returns on trap.
            let vector = unsafe {
                wrmsr(MSR_FS_BASE, r.fs_base);
                // arch_prctl(ARCH_SET_GS) / Darwin's TSD base (Wine keeps the Windows TEB there): becomes GS on the
                // swapgs into ring 3.
                wrmsr(MSR_KERNEL_GS_BASE, r.gs_base);
                if preempt && slice_of != Some(tid) {
                    user_timer_arm(SLICE_US);
                    slice_of = Some(tid);
                }
                let t_in = rdtsc();
                self.prof[0] += t_in.wrapping_sub(t_loop);
                let v = run_user(&mut frame);
                iter_user = rdtsc().wrapping_sub(t_in);
                self.prof[1] += iter_user;
                v
            };
            let t_out = rdtsc();
            self.add_cpu(pid, iter_user);
            let g = &frame.gpr;
            {
                let t = self.sys.thread_mut(tid).unwrap();
                let r = &mut t.regs;
                [r.rax, r.rcx, r.rdx, r.rbx, _, r.rbp, r.rsi, r.rdi, r.r8, r.r9, r.r10, r.r11, r.r12, r.r13, r.r14, r.r15] = *g;
                r.rip = frame.rip;
                r.rsp = frame.rsp;
                r.rflags = frame.rflags;
                *t.fx = frame.fx;
            }
            if vector == VEC_TICK {
                // Time slice over: acknowledge the tick; the round robin in pick() moves on to the next runnable thread.
                // SAFETY: local-APIC EOI.
                unsafe { user_timer_eoi() };
                slice_of = None;
                idle_spins = 0;
                self.preemptions += 1;
            } else if vector == 0x100 {
                idle_spins = 0;
                let (nr, a) = (g[0], [g[7], g[6], g[2], g[10], g[8], g[9]]);
                self.syscalls += 1;
                *self.hot.entry((tid, nr)).or_insert(0) += 1;
                let r = if prism { self.prism.syscall(&mut self.sys, tid, nr, a).unwrap_or(Sys::Ret(0)) } else { self.sys.syscall(tid, nr, a) };
                // A Linux program exec'ing a Mach-O: Prism loads it into the process.
                let r = if r == Sys::ExecForeign { self.prism.exec_foreign(&mut self.sys) } else { r };
                match r {
                    Sys::ProcessExit(st) if pid == main => status = Some(st),
                    _ => {}
                }
                if prism && matches!(r, Sys::ProcessExit(_)) {
                    self.prism.reap(&self.sys);
                }
                let t_sys = rdtsc();
                iter_sys = t_sys.wrapping_sub(t_out);
                self.prof[2] += iter_sys;
                *self.sys_cycles.entry(nr).or_default() += iter_sys;
                self.add_cpu(pid, iter_sys);
                // New Wayland frames only arrive through socket I/O (the heartbeat and idle paths present too).
                if !LinSystem::<MemFs>::io_neutral(nr) {
                    self.present_wayland();
                }
                self.prof[4] += rdtsc().wrapping_sub(t_sys);
            } else {
                self.prof[5] += 1;
                let cr2 = read_cr2();
                let write = frame.error & 2 != 0;
                let fixed = vector == 14
                    && match self.sys.process_mut(pid).and_then(|p| p.mem.handle_fault_kind(cr2, write, frame.error & 0x10 != 0)) {
                        Some((va, pa, prot)) => match self.pml4.get(&pid) {
                            Some(&(_, cr3)) => map_page(cr3 as *mut u64, va, pa, prot),
                            None => true,
                        },
                        None => false,
                    };
                if !fixed {
                    idle_spins += 1;
                    if idle_spins > 8 {
                        say("lin: unrecoverable fault loop\n");
                        self.stop_aps();
                        return -2;
                    }
                    say("lin: fault vector ");
                    // SAFETY: serial output.
                    dec(vector);
                    say(" rip ");
                    dec(frame.rip);
                    say(" cr2 ");
                    dec(cr2);
                    if let Some((name, off)) = self.sys.process(pid).and_then(|p| p.mem.locate(frame.rip)) {
                        say(" in ");
                        say(name);
                        say(" +");
                        // SAFETY: serial output.
                        hex(off);
                    }
                    // The faulting instruction's bytes (decode with e.g. `xxd -r -p | objdump -D -b binary -mi386:x86-64`).
                    if let Some(p) = self.sys.process_mut(pid) {
                        if let Ok(code) = p.mem.read_vec(frame.rip, 16) {
                            say(" code ");
                            say(&code.iter().map(|b| alloc::format!("{b:02x}")).collect::<String>());
                        }
                    }
                    say(" rsp ");
                    hex(frame.rsp);
                    if let Some(p) = self.sys.process_mut(pid) {
                        let top: Vec<String> = (0..4).filter_map(|i| p.mem.read_u64(frame.rsp + 8 * i).ok()).map(|w| alloc::format!("{w:#x}")).collect();
                        say(&alloc::format!(" [rsp] {}", top.join(" ")));
                        // DEBUG-FF
                        let probe: Vec<String> = [0x14006da18u64, 0x14006d000, 0x14006d008, 0x14006c000, 0x14006e000].iter().map(|&a| alloc::format!("{a:#x}={:#x}", p.mem.read_u64(a).unwrap_or(0xdead))).collect();
                        say(&alloc::format!(" probe {} reg {:?}", probe.join(" "), p.mem.locate(0x14006da18)));
                    }
                    say("\n");
                    // The code addresses on the stack, nearest first: a rough backtrace.
                    if let Some(p) = self.sys.process_mut(pid) {
                        let (mut shown, mut last) = (0, 0);
                        for i in 0..4096u64 {
                            let Ok(w) = p.mem.read_u64(frame.rsp + 8 * i) else { break };
                            if w == last {
                                continue;
                            }
                            if let Some((name, off)) = p.mem.locate(w) {
                                last = w;
                                say("lin:   at ");
                                say(name);
                                say(" +");
                                // SAFETY: serial output.
                                hex(off);
                                say("\n");
                                shown += 1;
                                if shown == 24 {
                                    break;
                                }
                            }
                        }
                    }
                    // Page-table entries that disagree with the process's memory (a stale page would show here).
                    if let (Some(p), Some(&(_, cr3))) = (self.sys.process(pid), self.pml4.get(&pid)) {
                        let mut bad = Vec::new();
                        p.mem.for_each_page(|va, pa, _| {
                            let e = leaf_of(cr3, va);
                            if e & P != 0 && e & 0x000f_ffff_ffff_f000 != pa && bad.len() < 8 {
                                bad.push(alloc::format!("{va:#x}"));
                            }
                        });
                        say(&alloc::format!("lin:   stale ptes: {}\n", bad.join(" ")));
                    }
                    let recent = self.sys.recent_syscalls(tid);
                    say(&recent);
                    self.sys.fault(tid, vector, frame.error, cr2);
                }
            }
            if vector != 0x100 && vector != VEC_TICK {
                self.prof[3] += rdtsc().wrapping_sub(t_out);
            }
            let t_fl = rdtsc();
            self.flush_console();
            self.prof[4] += rdtsc().wrapping_sub(t_fl);
            // Whatever this iteration spent outside the process's own slices is kernel (PID 1) CPU.
            let kern = rdtsc()
                .wrapping_sub(t_loop)
                .saturating_sub(iter_user.saturating_add(iter_sys).saturating_add(iter_prism));
            crate::sys::add_kernel_cpu_ns(self.cyc_ns(kern));
            if status.is_none() && self.sys.process(main).is_none() {
                status = Some(0);
            }
        }
        self.stop_aps();
        // SAFETY: stops the slice timer (other ring-3 users run without it).
        unsafe { user_timer_stop() };
        self.flush_console();
        status.unwrap_or(0)
    }
}

/// Boot entry: `cmd` is `path,arg1,arg2,...`; the root filesystem is the tar in `initrd`.
/// When `back` is supplied, the composed Linux desktop is presented into that
/// kernel video backbuffer at the supplied dimensions before returning.
/// Returns the program's wait status (`exit << 8`), or a negative value on setup failure.
#[no_mangle]
pub unsafe extern "C" fn loos_lin_boot(
    initrd: *const u8,
    len: usize,
    cmd: *const u8,
    back: *mut u32,
    width: i32,
    height: i32,
) -> i32 {
    // SAFETY: initrd/len describe the boot module; cmd is NUL terminated.
    let (tar, cmd) = unsafe {
        let mut n = 0;
        while *cmd.add(n) != 0 && *cmd.add(n) != b' ' {
            n += 1;
        }
        // The boot module is never freed: the root filesystem borrows file contents from it.
        (if initrd.is_null() { &[][..] } else { core::slice::from_raw_parts::<'static, u8>(initrd, len) }, String::from_utf8_lossy(core::slice::from_raw_parts(cmd, n)).into_owned())
    };
    let fs = rootfs(tar);
    // The kernel command line ends at a space, so arguments spell space/comma as %20 / %2C.
    let mut argv: Vec<String> = cmd.split(',').map(|a| a.replace("%20", " ").replace("%2C", ",").replace("%25", "%")).collect();
    let fs_args = argv.first().filter(|a| a.starts_with('@')).map(|a| a[1..].to_string());
    // loos.lin=@/file: one entry per line (strace, VAR=value..., program, arguments) for command lines
    // longer than the kernel's.
    if let Some(path) = fs_args {
        match fs.file(&path) {
            Some(text) => argv = String::from_utf8_lossy(text).lines().filter(|l| !l.is_empty()).map(String::from).collect(),
            None => {
                say("lin: argument file not in the rootfs\n");
                return -1;
            }
        }
    }
    session(fs, argv, back, width, height).0
}

/// Memory for the desktop when the session brings it up (lives as long as the kernel).
unsafe extern "C" fn shell_alloc(bytes: usize, _: *mut core::ffi::c_void) -> *mut core::ffi::c_void {
    match core::alloc::Layout::from_size_align(bytes.max(1), 64) {
        // SAFETY: non-zero-sized layout.
        Ok(l) => unsafe { alloc::alloc::alloc_zeroed(l) as *mut core::ffi::c_void },
        Err(_) => core::ptr::null_mut(),
    }
}

/// What a maximized Wayland window may fill: the shell's work area (the screen minus the taskbar).
fn lin_set_work_area(sys: &mut LinSystem<MemFs>, w: i32, h: i32) {
    sys.wayland_work_area = (w.max(1) as u32, h.max(1) as u32);
}

/// The compat runtime's root file system from the boot module (`initrd`): the Linux root, Wine's prefix in
/// /home/.wine and macOS bundles in /Applications. Contents stay borrowed from the module until written.
pub(crate) fn rootfs(tar: &'static [u8]) -> MemFs {
    let mut fs = MemFs::new();
    for d in ["/bin", "/usr/bin", "/lib", "/lib64", "/etc", "/tmp", "/dev", "/proc", "/home", "/run", "/run/user", "/run/user/1000"] {
        fs.add_dir(d);
    }
    let files = fs.load_tar_static(tar);
    // One home (/home) for Linux, Wine (its prefix is /home/.wine) and macOS programs; macOS ones expect the
    // standard ~/Library folders to exist (NSUserDefaults, caches, Application Support).
    for d in ["/home/Library/Preferences", "/home/Library/Application Support", "/home/Library/Caches", "/home/Documents", "/home/Downloads", "/home/Desktop"] {
        if fs.lstat(d).is_err() {
            fs.add_dir(d);
        }
    }
    fs.mark_base();
    say("lin: rootfs ");
    dec(files as u64);
    say(" entries\n");
    fs
}

/// Run one program (and everything it starts) in the compat runtime on `fs` until it exits; `argv` is
/// `[strace[:nrs]] [VAR=value...] program args...`. Mach-O programs and bundles go to Prism, the rest to the
/// Linux layer (Wine is a Linux program). Returns the wait status (negative when it could not start) and the
/// file system, so what the program wrote stays for the next one.
pub(crate) fn session(fs: MemFs, mut argv: Vec<String>, back: *mut u32, width: i32, height: i32) -> (i32, MemFs) {
    // SAFETY: (re)initialises the user-mode entry state; idempotent.
    unsafe { user_init() };
    if argv.is_empty() {
        return (-1, fs);
    }
    // `strace` traces every syscall, `strace:46,47` only those numbers.
    let trace_arg = argv.first().filter(|a| *a == "strace" || a.starts_with("strace:") || a.starts_with("strace@")).cloned();
    let trace = trace_arg.is_some();
    if trace {
        argv.remove(0);
    }
    // `strace[:nrs][@text]`: `@text` limits tracing to the first process whose argv contains `text`.
    let trace_proc = trace_arg.as_ref().and_then(|a| a.split_once('@').map(|(_, t)| String::from(t)));
    let trace_arg = trace_arg.map(|a| String::from(a.split('@').next().unwrap()));
    let trace_only = trace_arg.and_then(|a| a.strip_prefix("strace:").map(|l| l.split(|c: char| !c.is_ascii_digit()).filter_map(|n| n.parse::<u64>().ok()).collect::<Vec<u64>>()));
    let mut sys = LinSystem::new(fs);
    sys.cpus = smp::online().min(64).max(1) as u32;
    sys.trace = trace;
    sys.trace_only = trace_only;
    sys.trace_proc = trace_proc;
    if !back.is_null() {
        sys.wayland_screen = (width.max(1) as u32, height.max(1) as u32);
        sys.wayland_work_area = sys.wayland_screen; // until the shell says (below)
    }
    sys.stdin_eof = true;
    // SAFETY: plain C accessor (CMOS clock as Unix seconds).
    sys.epoch_base_s = unsafe { rtc_unix() };
    sys.attach_net(KLinNet);
    // liblooswin: Linux programs reach the LoOS window system through bridge syscalls.
    let screen_w = width.max(1);
    let screen_h = height.max(1);
    let desk = alloc::rc::Rc::new(core::cell::RefCell::new(loos_win32k::Win32k::new(screen_w, screen_h)));
    sys.set_bridge(alloc::boxed::Box::new(loos_lin::bridge::Win32Bridge::new(desk.clone())));
    let mut env = alloc::vec![
        String::from("PATH=/bin:/usr/bin"),
        String::from("HOME=/home"),
        String::from("TMPDIR=/tmp"),
        String::from("TMP=/tmp"),
        String::from("TERM=linux"),
        String::from("XDG_RUNTIME_DIR=/run/user/1000"),
        String::from("WAYLAND_DISPLAY=wayland-0"),
        String::from("GDK_BACKEND=wayland"),
        // No GPU driver yet: toolkits render in software into wl_shm buffers.
        String::from("GSK_RENDERER=cairo"),
        String::from("GDK_DISABLE=gl,vulkan,dmabuf"),
        String::from("LIBGL_ALWAYS_SOFTWARE=1"),
        String::from("MOZ_ENABLE_WAYLAND=1"),
        String::from("NO_AT_BRIDGE=1"),
        String::from("GTK_A11Y=none"),
        String::from("LANG=C.UTF-8"),
    ];
    // Leading `VAR=value` entries are extra environment: FOO=1,/usr/bin/app,arg
    while argv.first().is_some_and(|a| a.contains('=') && !a.starts_with('/')) {
        let var = argv.remove(0);
        let name = &var[..=var.find('=').unwrap_or(0)];
        // An entry replaces the default of the same name, so getenv and environ agree.
        env.retain(|e| !e.starts_with(name));
        env.push(var);
    }
    if argv.is_empty() {
        return (-1, core::mem::take(&mut sys.fs));
    }
    // Mach-O files and .app bundles go to LoOS Prism; everything else is a Linux program.
    let mut prism = loos_prism::Prism::new();
    let spawned = if loos_prism::recognizes(&mut sys.fs, &argv[0]) {
        say("prism: starting macOS program ");
        say(&argv[0]);
        say("\n");
        let r = prism.spawn(&mut sys, &argv[0], &argv, &env);
        let d = core::mem::take(&mut sys.diag);
        say(&d);
        r
    } else {
        sys.spawn(&argv[0], &argv, &env)
    };
    let pid = match spawned {
        Ok(p) => p,
        Err(e) => {
            say("lin: cannot execute (errno ");
            dec(e as u64);
            say(")\n");
            return (-1, core::mem::take(&mut sys.fs));
        }
    };
    // The program's windows live on the LoOS desktop. Started from the desktop, the shell is already up; booted
    // straight into a program (`loos.lin=`), the session brings the desktop up itself.
    let (shell, from_desktop) = if back.is_null() {
        (core::ptr::null_mut(), false)
    } else {
        let d = loos_shell::desktop::desktop_instance();
        // SAFETY: the kernel's single desktop object; nothing else runs while the session does.
        let dr = unsafe { &mut *d };
        if dr.back_buffer() == back {
            (d, true)
        } else if dr.init(back, screen_w, screen_h, 0, shell_alloc, core::ptr::null_mut()) {
            (d, false)
        } else {
            say("lin: cannot start the desktop at this screen size: windows are not shown\n");
            (core::ptr::null_mut(), false)
        }
    };
    if let Some(d) = unsafe { shell.as_ref() } {
        let wa = d.comp.work_area;
        lin_set_work_area(&mut sys, wa.w, wa.h);
    }
    let mut lin = Lin { sys, prism, pml4: BTreeMap::new(), last: 0, desk: desk.clone(), shell, wayland_windows: BTreeMap::new(), next_virtual: 0, clock_us: 0, hm: (0, 0), clip_gen: loos_shell::clipboard::generation().wrapping_sub(1), back, screen: (screen_w, screen_h), dirty: true, last_present_us: 0, input: !back.is_null(), mods: 0, caps: false, show_console: !from_desktop, started_us: unsafe { time_us() }, beat_us: unsafe { time_us() }, syscalls: 0, hot: BTreeMap::new(), prof: [0; 6], present_cycles: 0, present_n: 0, render_cycles: 0, blit_cycles: 0, frame_gap_cycles: 0, frame_gap_n: 0, last_frame_tsc: 0, sys_cycles: BTreeMap::new(), frames_shown: 0, presents: 0, input_stats: [0; 4], preemptions: 0, rebuilds: 0, tsc_mult: 1 << 32, lprof: [0; 4], key_at: None, ap_tids: [None; MAX_AP], ap_last: 0, main_status: None, term: None, ap_enabled: false, ap_fills: 0, ap_traps: 0, tsc_clock: 0, main_pid: 0 };
    // The Task Manager (running on this same BSP through the desktop) reads live counters from here.
    crate::sys::publish_sys(&mut lin.sys as *mut _);
    if lin.input {
        // SAFETY: polled i8042 setup, as the desktop does.
        unsafe { ps2_init() };
    }
    // Hand Linux threads to the APs when they are online and have a working slice timer. The BSP remains the
    // only owner of LinSystem; APs only enter ring 3 and trap back.
    let ncpu = smp::online().min(MAX_AP);
    if ncpu > 1 && unsafe { user_timer_ok_cpu(1) } != 0 {
        AP_ACTIVE.store(true, Ordering::Release);
        lin.ap_enabled = true;
        for c in 1..ncpu {
            if !smp::spawn(c, lin_ap_worker, c as u32) {
                say("lin: no AP worker slot\n");
            }
        }
    }
    // A terminal program from the desktop: show what it prints, and hold it after it exits.
    let console = env.iter().any(|e| e == "LOOS_CONSOLE=1") && lin.input && !lin.shell.is_null();
    if console {
        let term = crate::term::Term::new(screen_w, screen_h);
        lin.sys.tty_size = term.size();
        lin.sys.stdin_eof = false;
        lin.term = Some(term);
        lin.show_console = false;
    }
    let st = lin.run(pid);
    if lin.term_shown() {
        if let Some(t) = lin.term.as_mut() {
            t.write(b"\n[finished - press Enter to return to the desktop]");
        }
        lin.dirty = true;
        lin.show_inner(true);
        let mut ev = KRaw::default();
        // SAFETY: monotonic clock and polled port I/O into a local struct.
        let until = unsafe { time_us() } + 120_000_000;
        while unsafe { time_us() } < until && !(unsafe { ps2_poll_raw(&mut ev) } != 0 && ev.ty != 2 && ev.down != 0 && ev.key == 28) {
            core::hint::spin_loop();
        }
    }
    // The program is gone: so are its windows.
    let wins: Vec<i32> = lin.wayland_windows.values().map(|(w, _)| *w).collect();
    if let Some(d) = lin.shell() {
        for w in wins {
            d.host_close(w);
        }
    }
    lin.wayland_windows.clear();
    if !lin.sys.missing.is_empty() {
        say("lin: unimplemented syscalls:");
        for (nr, n) in &lin.sys.missing {
            say(" ");
            dec(*nr);
            say("x");
            dec(*n as u64);
        }
        say("\n");
    }
    // Compose the Win32 bridge's desktop into the real kernel video backbuffer.
    // The Linux GUI corpus paints a known green client rectangle; report its
    // pixels so the headless QEMU proof checks rendering, not just syscalls.
    let pixels = (screen_w as usize).saturating_mul(screen_h as usize);
    let frame = if back.is_null() {
        &mut []
    } else {
        // SAFETY: the kernel owns a writable `width * height` ARGB backbuffer.
        unsafe { core::slice::from_raw_parts_mut(back, pixels) }
    };
    desk.borrow_mut().compose(frame);
    let green = frame.iter().filter(|&&p| p == 0xff00_c800).count();
    say("lin: gui composed green pixels ");
    dec(green as u64);
    say("\n");
    // SAFETY: NUL-terminated literal.
    unsafe { serial_puts(b"lin: program finished, status \0".as_ptr()) };
    dec(st as u32 as u64);
    say("\n");
    crate::sys::clear_sys();
    (st, core::mem::take(&mut lin.sys.fs))
}
