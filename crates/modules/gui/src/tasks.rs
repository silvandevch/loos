//! The Task Manager's view of the system, measured where this kernel runs code: PID 1 is the kernel and the desktop's main
//! loop, and its threads are listed below it; processes of the executive that never ran report real zeros; processes of a running program report what its
//! runtime counted. Percentages are over the interval since the previous snapshot.
use alloc::string::String;
use alloc::vec::Vec;
use core::cell::UnsafeCell;
use core::ffi::c_void;
use kernel::services::PROGRAMS;
use kernel::{smp, stat, thread};
use loos_shell::backend::{NetConn, PsProc, F_CPUS, F_NET_QUERY, F_PS_KILL, F_PS_SNAPSHOT};
use loos_shell::backend_mem::MemBackend;
use loos_shell::desktop::Desktop;
use loos_shell::taskmon::KERNEL_THREAD;

extern "C" {
    fn kalloc_used() -> u64;
    fn kalloc_total() -> u64;
    fn time_us() -> u64;
}

/// A process's counters at the last snapshot, and the rates then.
struct Sample {
    pid: u32,
    cpu_ns: u64,
    gpu_ns: u64,
    rate: (u32, u32),
}
struct Samples(UnsafeCell<(Vec<Sample>, u64)>);
// SAFETY: accessed with the kernel lock held.
unsafe impl Sync for Samples {}
static SAMPLES: Samples = Samples(UnsafeCell::new((Vec::new(), 0)));

/// Tenths of a percent of all processors together, and of display work, since the last snapshot.
fn rates(old: &[Sample], took_us: u64, pid: u32, cpu_ns: u64, gpu_ns: u64) -> (u32, u32) {
    let Some(o) = old.iter().find(|o| o.pid == pid) else { return (0, 0) };
    if took_us < 1000 {
        return o.rate;
    }
    let rate = |now: u64, before: u64| (now.saturating_sub(before) / took_us).min(u32::MAX.into()) as u32; // ns per us = tenths of a percent
    (rate(cpu_ns, o.cpu_ns) / smp::online().max(1) as u32, rate(gpu_ns, o.gpu_ns))
}

fn fill(dst: &mut [u8], src: &str) {
    let n = src.len().min(dst.len().saturating_sub(1));
    dst[..n].copy_from_slice(&src.as_bytes()[..n]);
}

const KERNEL: &str = "loos-kernel";

/// How busy each processor was since the last call.
unsafe extern "C" fn cpus(_: *mut c_void, out: *mut u32, max: i32) -> i32 {
    struct Last(UnsafeCell<(u64, [u64; smp::MAX_CPU])>);
    // SAFETY: accessed with the kernel lock held.
    unsafe impl Sync for Last {}
    static LAST: Last = Last(UnsafeCell::new((0, [0; smp::MAX_CPU])));
    // SAFETY: monotonic clock; see the Sync impl.
    let (now, (then, idle)) = unsafe { (time_us(), &mut *LAST.0.get()) };
    let took = now.saturating_sub(core::mem::replace(then, now)).max(1);
    let n = smp::online().min(smp::MAX_CPU).min(max.max(0) as usize);
    for c in 0..n {
        let was = core::mem::replace(&mut idle[c], smp::idle_time_us(c));
        // SAFETY: the caller has room for `max`.
        unsafe { out.add(c).write(1000 - ((idle[c] - was) * 1000 / took).min(1000) as u32) };
    }
    n as i32
}

unsafe extern "C" fn snapshot(user: *mut c_void, out: *mut PsProc, max: i32) -> i32 {
    if out.is_null() || max <= 0 {
        return 0;
    }
    let mut rows = Vec::new();
    let exec = kernel::executive().as_ref();
    let (cpu, gpu) = stat::busy();
    // SAFETY: `user` is the desktop's MemBackend, whose table this is in, or null.
    let (io_read, io_write) = unsafe { user.cast::<MemBackend>().as_ref() }.map_or((0, 0), |m| (m.io_read, m.io_write));
    let row = |pid, ppid| PsProc { pid, ppid, name: [0; 32], threads: 0, handles: 0, sockets: 0, mem: 0, cpu_x10: 0, io_read: 0, io_write: 0, gpu_x10: 0 };
    let mut own = PsProc { threads: kernel::smp::online().max(1) as u32, handles: exec.map_or(0, |m| m.live_handle_count() as u32), io_read, io_write, ..row(1, 0) };
    // SAFETY: plain C accessor.
    own.mem = unsafe { kalloc_used() };
    fill(&mut own.name, KERNEL);
    rows.push((own, cpu, gpu));
    for t in thread::list() {
        let mut r = PsProc { threads: 1, mem: t.stack as u64, ..row(KERNEL_THREAD | t.id, 1) };
        fill(&mut r.name, &t.name);
        rows.push((r, t.cpu_us * 1000, 0));
    }
    for i in exec.map(|m| m.live_processes()).into_iter().flatten().filter(|i| i.id != 1) {
        let Ok(pid) = u32::try_from(i.id) else { continue };
        rows.push((PsProc { threads: i.thread_count as u32, ..row(pid, i.parent.unwrap_or(0) as u32) }, 0, 0));
    }
    for p in PROGRAMS.get().map(|p| p.processes()).into_iter().flatten() {
        let mut r = PsProc { threads: p.threads, handles: p.files, mem: p.memory, io_read: p.read, io_write: p.written, ..row(p.pid, p.parent) };
        fill(&mut r.name, &p.name);
        rows.push((r, p.cpu_ns, p.gpu_ns));
    }
    rows.truncate(max as usize);
    // SAFETY: clock; then the state above, not held anywhere else.
    let (now, (old, last)) = unsafe { (time_us(), &mut *SAMPLES.0.get()) };
    let took = now.saturating_sub(*last);
    let new: Vec<_> = rows.iter().map(|(r, cpu, gpu)| Sample { pid: r.pid, cpu_ns: *cpu, gpu_ns: *gpu, rate: rates(old, took, r.pid, *cpu, *gpu) }).collect();
    for (i, ((mut r, ..), s)) in rows.into_iter().zip(&new).enumerate() {
        (r.cpu_x10, r.gpu_x10) = s.rate;
        // SAFETY: at most `max` entries.
        unsafe { out.add(i).write(r) };
    }
    (*old, *last) = (new, now);
    old.len() as i32
}

/// Live sockets, attributed to the process holding them; the rest belong to the kernel.
unsafe extern "C" fn connections(_: *mut c_void, out: *mut NetConn, max: i32) -> i32 {
    let owners = PROGRAMS.get().map(|p| p.socket_owners()).unwrap_or_default();
    let names: Vec<(u32, String)> = PROGRAMS.get().map(|p| p.processes()).into_iter().flatten().map(|p| (p.pid, p.name)).collect();
    let all = lkm_net::connections();
    let n = all.len().min(max.max(0) as usize);
    for (i, c) in all[..n].iter().enumerate() {
        let mut r = NetConn::EMPTY;
        fill(&mut r.proto, c.proto);
        fill(&mut r.remote, &c.remote);
        fill(&mut r.state, c.state);
        r.port = c.port;
        r.pid = owners.iter().find(|(k, _)| *k == (c.tcp, c.handle)).map_or(1, |o| o.1);
        fill(&mut r.proc, names.iter().find(|n| n.0 == r.pid).map_or(if r.pid == 1 { KERNEL } else { "" }, |n| &n.1));
        // SAFETY: the caller's array of `max`.
        unsafe { out.add(i).write(r) };
    }
    n as i32
}

/// Ends a process. The system process is protected; unknown or finished ones are refused.
unsafe extern "C" fn kill(_: *mut c_void, pid: u32) -> bool {
    if pid <= 1 {
        return false;
    }
    if let Some(p) = PROGRAMS.get().filter(|p| p.has(pid)) {
        return p.kill(pid);
    }
    let Some(m) = kernel::executive() else { return false };
    let Ok(h) = m.open_process(u64::from(pid)) else { return false };
    let ok = m.terminate_process(h, 0).is_ok();
    let _ = m.close(h);
    ok
}

/// Routes the Task Manager's queries here.
pub(crate) fn install(d: &mut Desktop) {
    let f = |f: *const ()| f.cast_mut().cast::<c_void>();
    d.be.funcs[F_PS_SNAPSHOT] = f(snapshot as *const ());
    d.be.funcs[F_NET_QUERY] = f(connections as *const ());
    d.be.funcs[F_PS_KILL] = f(kill as *const ());
    d.be.funcs[F_CPUS] = f(cpus as *const ());
    // SAFETY: plain C accessor.
    d.tasks.mem_total = unsafe { kalloc_total() };
}
