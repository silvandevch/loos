//! Starting programs, and what the rest of the system wants to know about them. Programs live beside the desktop: any
//! number at a time, each until it ends, whatever the user does meanwhile.

use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::cell::UnsafeCell;
use kernel::console::Video;
use kernel::services::{Process, GPU, SOUND};
use kernel::{kprintln, smp, tree};
use loos_lin::fs::LinFs;
use loos_lin::mem::{DevicePage, Page};
use loos_lin::sys::{LinSystem, Pid};
use loos_shell::desktop::Desktop;
use loos_vfs::Vfs;

use crate::engine::{self, Engine};
use crate::say;
use crate::apis::Services;
use crate::windows::Windows;

extern "C" {
    fn rtc_unix() -> u64;
}

/// The desktop's side of running programs.
struct State {
    windows: Windows,
    services: Services,
    /// Programs started here that have not ended, and those whose end nobody asked for yet.
    running: Vec<Pid>,
    ended: Vec<(Pid, i32)>,
    /// Win32k desktop of the `liblooswin` bridge (LoOS API test programs), and its size.
    bridge: Option<(alloc::rc::Rc<core::cell::RefCell<loos_win32k::Win32k>>, (i32, i32))>,
    /// When its windows were last drawn (ms).
    bridge_at: u32,
}
struct Cell(UnsafeCell<Option<State>>);
// SAFETY: used with the kernel lock held, by the boot processor.
unsafe impl Sync for Cell {}
static STATE: Cell = Cell(UnsafeCell::new(None));
fn state() -> &'static mut State {
    // SAFETY: see the Sync impl; references are not kept across calls that could come back here.
    unsafe { &mut *STATE.0.get() }.get_or_insert_with(|| State { windows: Windows::new(), services: Services::new(), running: Vec::new(), ended: Vec::new(), bridge: None, bridge_at: 0 })
}

/// The Linux layer's view of the kernel network: the NIC-backed stack and its pump.
struct KLinNet;
impl loos_lin::sys::LinNet for KLinNet {
    fn stack(&mut self) -> Option<&mut loos_net::stack::Stack> {
        lkm_net::net_stack()
    }
    fn pump(&mut self, _: u64) {
        // The network has one clock, the kernel's: its timers and the Linux clock differ.
        lkm_net::poll(u64::from(kernel::log::now_ms()));
    }
    fn dns_server(&self) -> Option<[u8; 4]> {
        lkm_net::dns_server()
    }
}

/// The host's GPU, through the driver module.
struct KLinGpu;
impl loos_lin::sys::LinGpu for KLinGpu {
    fn info(&self) -> loos_lin::sys::GpuInfo {
        GPU.get().map_or_else(Default::default, |g| {
            let i = g.info();
            loos_lin::sys::GpuInfo { blob: i.blob, contexts: i.contexts, capsets: i.capsets.clone(), window: i.window }
        })
    }
    fn send(&mut self, message: &[u8], data: &[u8], fence: Option<u64>) -> bool {
        GPU.get().is_some_and(|g| g.send(message, data, fence))
    }
    fn ask(&mut self, message: &[u8], answer: &mut [u8]) -> Option<u32> {
        GPU.get()?.ask(message, answer)
    }
    fn finished(&mut self) -> Vec<u64> {
        GPU.get().map_or_else(Vec::new, |g| g.finished())
    }
    fn window_pages(&mut self, at: u64, n: usize) -> Vec<DevicePage> {
        // SAFETY: pages of the device's window, which the driver has mapped where they are.
        (0..n as u64).map(|i| unsafe { DevicePage::new((at + i * 4096) as *mut Page) }).collect()
    }
}

/// The desktop, if it is on the screen.
pub(crate) fn desktop() -> Option<&'static mut Desktop> {
    // SAFETY: the kernel's one desktop object, valid when all zero; the main loop is not inside it when it calls here.
    let d = unsafe { &mut *loos_shell::desktop::desktop_instance() };
    (!d.back_buffer().is_null()).then_some(d)
}

/// `/proc/cpuinfo` for one processor (`$CPUS` stands for their number).
fn cpu_text() -> String {
    use core::arch::x86_64::{__cpuid, __cpuid_count};
    let id = __cpuid(0);
    let vendor: Vec<u8> = [id.ebx, id.edx, id.ecx].iter().flat_map(|r| r.to_le_bytes()).collect();
    let one = __cpuid(1);
    let (family, model) = ((one.eax >> 8 & 15) + (one.eax >> 20 & 255), one.eax >> 4 & 15 | one.eax >> 12 & 0xf0);
    let mut name = Vec::new();
    if __cpuid(0x8000_0000).eax >= 0x8000_0004 {
        for leaf in 0x8000_0002..=0x8000_0004u32 {
            let r = __cpuid(leaf);
            name.extend([r.eax, r.ebx, r.ecx, r.edx].iter().flat_map(|r| r.to_le_bytes()));
        }
    }
    let seven = if id.eax >= 7 { __cpuid_count(7, 0) } else { one };
    let mut flags = Vec::new();
    let mut pick = |reg: u32, names: &[(u32, &'static str)]| flags.extend(names.iter().filter(|(b, _)| reg >> b & 1 != 0).map(|n| n.1));
    pick(one.edx, &[(0, "fpu"), (4, "tsc"), (5, "msr"), (8, "cx8"), (9, "apic"), (15, "cmov"), (19, "clflush"), (23, "mmx"), (24, "fxsr"), (25, "sse"), (26, "sse2"), (28, "ht")]);
    pick(one.ecx, &[(0, "pni"), (1, "pclmulqdq"), (9, "ssse3"), (12, "fma"), (13, "cx16"), (19, "sse4_1"), (20, "sse4_2"), (22, "movbe"), (23, "popcnt"), (25, "aes"), (28, "avx"), (29, "f16c"), (30, "rdrand"), (31, "hypervisor")]);
    if id.eax >= 7 {
        pick(seven.ebx, &[(3, "bmi1"), (5, "avx2"), (8, "bmi2"), (9, "erms"), (18, "rdseed"), (19, "adx"), (29, "sha_ni")]);
    }
    let name = String::from_utf8_lossy(&name).trim_matches(['\0', ' ']).to_string();
    alloc::format!(
        "vendor_id\t: {}\ncpu family\t: {family}\nmodel\t\t: {model}\nmodel name\t: {name}\nstepping\t: {}\ncpu MHz\t\t: 2000.000\ncache size\t: 8192 KB\nphysical id\t: 0\nsiblings\t: $CPUS\ncpu cores\t: $CPUS\nfpu\t\t: yes\nflags\t\t: syscall nx lm {}\nclflush size\t: 64\naddress sizes\t: 46 bits physical, 48 bits virtual\n",
        String::from_utf8_lossy(&vendor), one.eax & 15, flags.join(" ")
    )
}

fn new_system() -> LinSystem<Vfs> {
    let mut sys = LinSystem::new(tree::tree());
    sys.cpus = smp::online().min(smp::MAX_CPU) as u32;
    sys.flush_later = true;
    sys.stdin_eof = true; // nobody types on the console
    // SAFETY: plain C accessor (CMOS clock as Unix seconds).
    sys.epoch_base_s = unsafe { rtc_unix() };
    sys.cpu_text = cpu_text();
    sys.attach_net(KLinNet);
    if GPU.get().is_some() {
        sys.attach_gpu(KLinGpu);
    }
    if let Some(s) = SOUND.get() {
        sys.attach_sound(u64::from(s.latency()));
    }
    sys
}

/// Turns the word of the kernel command line `path,arg1,arg2,...` into arguments. It ends at a space, so arguments spell
/// space and comma as %20 and %2C; `@/file` names a file with one entry per line (strace, VAR=value..., program,
/// arguments) for longer ones.
pub(crate) fn boot_words(cmd: &str) -> Option<Vec<String>> {
    let argv: Vec<String> = cmd.split(',').map(|a| a.replace("%20", " ").replace("%2C", ",").replace("%25", "%")).collect();
    let Some(path) = argv.first().and_then(|a| a.strip_prefix('@')) else { return Some(argv) };
    let mut fs = tree::tree();
    let mut text = alloc::vec![0; fs.lstat(path).map_or(0, |st| st.size as usize)];
    if LinFs::read(&mut fs, path, 0, &mut text).is_err() {
        say("lin: argument file not in the rootfs\n");
        return None;
    }
    Some(String::from_utf8_lossy(&text).lines().filter(|l| !l.is_empty()).map(String::from).collect())
}

/// `strace`, `strace:46,47` (only those calls), `strace@text` (only the first process whose arguments contain it, or
/// with `/` first, that runs this file).
fn trace(sys: &mut LinSystem<Vfs>, arg: Option<String>) {
    let Some(arg) = arg else { return };
    let (what, whom) = arg.split_once('@').map_or((arg.as_str(), None), |(w, p)| (w, Some(p.to_string())));
    sys.trace = true;
    sys.trace_only = what.strip_prefix("strace:").map(|l| l.split(|c: char| !c.is_ascii_digit()).filter_map(|n| n.parse().ok()).collect());
    sys.trace_proc = whom;
}

/// Starts a program; `argv` is `[strace...] [VAR=value...] program args...`. Mach-O programs and bundles go to Prism, the
/// rest to the Linux layer (Wine is a Linux program). With `LOOS_CONSOLE=1` it gets a terminal window.
pub(crate) fn start(mut argv: Vec<String>) -> Result<Pid, String> {
    let traced = argv.first().is_some_and(|a| a == "strace" || a.starts_with("strace:") || a.starts_with("strace@")).then(|| argv.remove(0));
    let home = "/home/user";
    let mut env: Vec<String> = [
        "PATH=/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin",
        "HOME=/home/user",
        "USER=user",
        "LOGNAME=user",
        "SHELL=/bin/sh",
        "TMPDIR=/tmp",
        "TMP=/tmp",
        "TERM=linux",
        "XDG_RUNTIME_DIR=/run/user/1000",
        "XDG_SESSION_TYPE=wayland",
        "XDG_CURRENT_DESKTOP=LoOS",
        "XDG_DATA_DIRS=/usr/local/share:/usr/share",
        "WAYLAND_DISPLAY=wayland-0",
        "DBUS_SESSION_BUS_ADDRESS=unix:path=/run/user/1000/bus",
        "GDK_BACKEND=wayland",
        "QT_QPA_PLATFORM=wayland",
        "MOZ_ENABLE_WAYLAND=1",
        "NO_AT_BRIDGE=1",
        "GTK_A11Y=none",
        "LANG=C.UTF-8",
    ].map(String::from).to_vec();
    if GPU.get().is_none() {
        // Toolkits draw with the processor, into memory they share with the desktop.
        env.extend(["GSK_RENDERER=cairo", "GDK_DISABLE=gl,vulkan,dmabuf", "LIBGL_ALWAYS_SOFTWARE=1"].map(String::from));
    }
    if tree::tree().lstat("/usr/bin/Xwayland").is_ok() {
        // For programs that know only X11. Java waits for a window manager that puts windows into others unless told.
        env.extend(["DISPLAY=:0", "_JAVA_AWT_WM_NONREPARENTING=1"].map(String::from));
    }
    // Leading `VAR=value` entries are extra environment: FOO=1,/usr/bin/app,arg
    while argv.first().is_some_and(|a| a.contains('=') && !a.starts_with('/')) {
        let var = argv.remove(0);
        let name = &var[..=var.find('=').unwrap_or(0)];
        // An entry replaces the default of the same name, so getenv and environ agree.
        env.retain(|e| !e.starts_with(name));
        env.push(var);
    }
    let service_env = env.clone();
    let Some(program) = argv.first().cloned() else { return Err("no program named".into()) };
    let e = Engine::start(new_system);
    let st = state();
    trace(&mut e.sys, traced);
    e.sys.set_service_env(&service_env);
    let desk = desktop();
    if let Some(d) = desk.as_deref() {
        let wa = d.comp.work_area;
        e.sys.wayland_screen = (d.comp.screen_w.max(1) as u32, d.comp.screen_h.max(1) as u32);
        e.sys.wayland_work_area = (wa.w.max(1) as u32, wa.h.max(1) as u32);
    }
    if st.bridge.is_none() {
        // liblooswin: Linux programs reach the LoOS window system through bridge syscalls.
        let (w, h) = (e.sys.wayland_screen.0 as i32, e.sys.wayland_screen.1 as i32);
        let w32 = alloc::rc::Rc::new(core::cell::RefCell::new(loos_win32k::Win32k::new(w, h)));
        e.sys.set_bridge(alloc::boxed::Box::new(loos_lin::bridge::Win32Bridge::new(w32.clone())));
        st.bridge = Some((w32, (w, h)));
    }
    for dir in [home, "/run/user", "/run/user/1000"] {
        let _ = LinFs::mkdir(&mut e.sys.fs, dir, 0o755); // usually there
    }
    let started = if loos_prism::recognizes(&mut e.sys.fs, &program) {
        say(&alloc::format!("prism: starting macOS program {program}\n"));
        e.prism.spawn(&mut e.sys, &program, &argv, &env)
    } else {
        let console = env.iter().any(|v| v == "LOOS_CONSOLE=1");
        let tty = desk.filter(|_| console).and_then(|d| st.windows.open_terminal(&mut e.sys, d, &program)).unwrap_or(0);
        let r = e.sys.spawn_on(&program, &argv, &env, tty);
        match r {
            Ok(pid) if tty != 0 => st.windows.terminal_runs(tty, pid),
            Err(_) if tty != 0 => e.sys.close_terminal(tty),
            _ => {}
        }
        r
    };
    say(&core::mem::take(&mut e.sys.diag));
    let pid = started.map_err(|errno| {
        say(&alloc::format!("lin: cannot execute {program} (errno {errno})\n"));
        match errno {
            2 => alloc::format!("{program}, or a file it needs, is missing"),
            8 => alloc::format!("{program} is not a program this system can run"),
            13 => alloc::format!("{program} is not marked as a program"),
            n => alloc::format!("{program} cannot start (error {n})"),
        }
    })?;
    if let Some(p) = e.sys.process_mut(pid) {
        p.cwd = home.into();
    }
    st.windows.programs.insert(pid, program);
    st.running.push(pid);
    st.services.pump(&mut e.sys, desktop(), |sys, pid| st.windows.program(sys, pid)); // so that they know how things are before it asks
    engine::pump(); // somebody runs it right away
    Ok(pid)
}

/// The boot processor's step for programs: called in every round of whatever has the foreground.
pub(crate) fn pump() {
    engine::pump();
    let Some(e) = engine::get() else { return };
    let st = state();
    if !e.sys.diag.is_empty() {
        say(&core::mem::take(&mut e.sys.diag));
    }
    kernel::log::write(&e.sys.console_take());
    let mut desk = desktop();
    let pictures = st.windows.pump(&mut e.sys, desk.as_deref_mut());
    st.services.pump(&mut e.sys, desk.as_deref_mut(), |sys, pid| st.windows.program(sys, pid));
    st.windows.follow_focus(&mut e.sys, desk.as_deref().map_or(0, |d| d.comp.focus));
    let now = kernel::log::now_ms();
    if let (Some(d), Some((w32, size))) = (desk.filter(|_| now.wrapping_sub(st.bridge_at) >= 50), &st.bridge) {
        st.bridge_at = now;
        st.windows.bridge(&mut w32.borrow_mut(), d, *size);
    }
    e.sys.sweep_wayland();
    for (name, bytes) in core::mem::take(&mut e.sys.ended_for_memory) {
        if let Some(d) = desktop() {
            d.tell("Memory was full", &alloc::format!("LoOS closed {name}, which used {} MB, so that everything else goes on.", bytes / 1_000_000));
        }
    }
    for (pid, status) in core::mem::take(&mut e.sys.ended) {
        if st.running.contains(&pid) {
            st.running.retain(|p| *p != pid);
            st.windows.programs.remove(&pid);
            st.ended.push((pid, status));
            if e.sys.counts().0 == 0 {
                tree::forget_unlinked();
                report_missing(&mut e.sys);
            }
        }
    }
    if let Some(d) = desktop().filter(|_| !pictures.is_empty()) {
        // SAFETY: only the desktop's own memory and the pixels fetched above; of the engine's things only the pixels are used.
        unsafe { kernel::klock::outside(|| pictures.iter().for_each(|p| p.show(d))) };
    }
    drop(pictures); // programs may have the surfaces again
    if let Some(e) = engine::get() {
        st.windows.vsync(&mut e.sys);
    }
}

/// System calls programs asked for in vain.
fn report_missing(sys: &mut LinSystem<Vfs>) {
    let missing = core::mem::take(&mut sys.missing);
    if !missing.is_empty() {
        let list: Vec<String> = missing.iter().map(|(nr, n)| alloc::format!("{}#{nr}x{n}", loos_lin::syscalls_generated::syscall_name(*nr))).collect();
        say(&alloc::format!("lin: unimplemented syscalls: {}\n", list.join(" ")));
    }
}

/// Programs that ended since the last call.
pub(crate) fn ended() -> Vec<(u32, i32)> {
    core::mem::take(&mut state().ended)
}

/// How long the main loop may sleep, in microseconds.
pub(crate) fn rest() -> u32 {
    let Some(e) = engine::get().filter(|e| e.sys.counts().0 > 0) else { return u32::MAX };
    state().windows.rest(&e.sys)
}

pub(crate) fn pointer(dx: i32, dy: i32) -> bool {
    engine::get().is_some_and(|e| state().windows.pointer(&mut e.sys, dx, dy))
}

pub(crate) fn processes() -> Vec<Process> {
    let Some(e) = engine::get() else { return Vec::new() };
    let sys = &e.sys;
    let name = |exe: &str, argv: &[String]| {
        let shown = if exe.is_empty() { argv.first().map_or("", String::as_str) } else { exe };
        shown.trim_end_matches('/').rsplit('/').next().unwrap_or(shown).to_string()
    };
    sys.live_processes().map(|p| Process {
        pid: p.pid,
        parent: p.ppid,
        name: name(&p.exe, &p.argv),
        threads: p.threads.len() as u32,
        files: sys.fd_count(p.pid) as u32,
        memory: p.mem.resident_pages() as u64 * 4096,
        cpu_ns: p.cpu_ns,
        gpu_ns: p.gpu_ns,
        read: p.io_read,
        written: p.io_write,
    }).collect()
}
pub(crate) fn socket_owners() -> Vec<((bool, usize), u32)> {
    engine::get().map_or_else(Vec::new, |e| e.sys.socket_owners().into_iter().collect())
}
pub(crate) fn has(pid: u32) -> bool {
    engine::get().is_some_and(|e| e.sys.process(pid).is_some())
}
pub(crate) fn kill(pid: u32) -> bool {
    engine::get().is_some_and(|e| e.sys.send_signal(pid, None, 9))
}

/// What programs did since the last report, on the log.
fn report() {
    let Some(e) = engine::get() else { return };
    let (procs, threads) = e.sys.counts();
    let cpu: u64 = e.sys.live_processes().map(|p| p.cpu_ns).sum();
    kprintln!("lin: {}s running, {procs} processes, {threads} threads, {} ms of processor time in programs; {}", e.sys.now_ns / 1_000_000_000, cpu / 1_000_000, e.report());
    let gpu = e.sys.gpu_report();
    if !gpu.is_empty() {
        kprintln!("lin: {gpu}");
    }
    let (steps, us, longest) = kernel::stat::main_loop();
    kprintln!("lin: desktop: {steps} steps, {} ms, longest {longest} us", us / 1000);
    let threads: Vec<String> = kernel::thread::list().iter().filter(|t| t.cpu_us > 1000).map(|t| alloc::format!("{} {} ms", t.name, t.cpu_us / 1000)).collect();
    kprintln!("lin: kernel threads since the start: {}", threads.join(", "));
}

/// Runs one program in the foreground until it ends: `loos run linux ...`, and `loos.lin=` of the boot configuration. It
/// has the desktop on `screen` meanwhile. Returns the wait status (negative when it could not start).
pub(crate) fn run(argv: Vec<String>, screen: Option<&Video>) -> i32 {
    let own = screen.filter(|_| desktop().is_none());
    if let Some(v) = own {
        if !lkm_gui::open(v) {
            say("lin: cannot start the desktop at this screen size: windows are not shown\n");
        }
    }
    let Ok(pid) = start(argv) else {
        if own.is_some() {
            lkm_gui::close();
        }
        return -1;
    };
    let mut status = None;
    kernel::stat::main_loop();
    let mut saved = kernel::log::now_ms();
    let mut reported = saved;
    while status.is_none() {
        lkm_gui::step(own.is_some());
        status = ended().into_iter().find(|e| e.0 == pid).map(|e| e.1);
        if kernel::log::now_ms().wrapping_sub(saved) >= 1000 {
            saved = kernel::log::now_ms();
            tree::save();
        }
        if kernel::log::now_ms().wrapping_sub(reported) >= 10_000 {
            reported = kernel::log::now_ms();
            report();
        }
    }
    let status = status.unwrap_or(0);
    if let Some(e) = engine::get() {
        kernel::log::write(&e.sys.console_take());
    }
    report();
    // The Linux GUI corpus paints a known green client rectangle; report its pixels so the headless QEMU proof checks
    // rendering, not just syscalls.
    if let Some((w32, (w, h))) = &state().bridge {
        let mut frame = alloc::vec![0u32; (*w * *h) as usize];
        w32.borrow_mut().compose(&mut frame);
        kprintln!("lin: gui composed green pixels {}", frame.iter().filter(|p| **p == 0xff00_c800).count());
    }
    kprintln!("lin: program finished, status {status}");
    if own.is_some() {
        close_windows();
        lkm_gui::close();
    }
    status
}

/// Closes the windows of every program.
pub(crate) fn close_windows() {
    if let Some(d) = desktop() {
        state().windows.close(d);
    }
}

/// Whether windows or programs are left.
pub(crate) fn busy() -> bool {
    !state().running.is_empty() || !state().windows.is_empty() && desktop().is_some()
}
