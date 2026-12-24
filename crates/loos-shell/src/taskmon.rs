//! Task monitor (C `taskmon.c`): process tree, sockets, CPU/memory and kill confirmation.
#![allow(missing_docs)]

use crate::backend::{NetConn, PsProc, ShellBackend};
use crate::compositor::KEY_ESC;
use crate::draw::Rect;
use crate::ffi;
use crate::ui::{self, UiCtx};
use crate::util;
use core::ffi::c_void;

pub const TM_MAX: usize = 64;
pub const TM_SORT_NAME: i32 = 0;
pub const TM_SORT_PID: i32 = 1;
pub const TM_SORT_CPU: i32 = 2;
pub const TM_SORT_MEM: i32 = 3;
pub const TM_SORT_THREADS: i32 = 4;
pub const TM_SORT_SOCKETS: i32 = 5;
pub const TM_SORT_GPU: i32 = 6;
pub const TM_SORT_DISK: i32 = 7;

/// `PsProc.cpu_x10` when per-process CPU time cannot be measured (rendered `n/a`, not counted).
pub const CPU_UNKNOWN: u32 = u32::MAX;
/// `PsProc.io_read` / `PsProc.io_write` when disk I/O per process cannot be measured.
pub const IO_UNKNOWN: u64 = u64::MAX;
/// `PsProc.handles` when the number of open handles cannot be measured.
pub const HANDLES_UNKNOWN: u32 = u32::MAX;
/// `PsProc.mem` when per-process memory cannot be measured.
pub const MEM_UNKNOWN: u64 = u64::MAX;
/// `PsProc.gpu_x10` when display/present work cannot be measured.
pub const GPU_UNKNOWN: u32 = u32::MAX;

#[repr(C)]
pub struct ShellTaskmon {
    pub be: *const ShellBackend,
    pub p: [PsProc; TM_MAX],
    pub n: i32,
    pub view: [i32; TM_MAX],
    pub depth: [i32; TM_MAX],
    pub nview: i32,
    pub conns: [NetConn; 32],
    pub nconns: i32,
    pub sel: i32,
    pub scroll: i32,
    pub selected_pid: u32,
    pub sort: i32,
    pub desc: bool,
    pub tree: bool,
    pub filter: [u8; 32],
    pub filter_caret: i32,
    pub confirm_kill: bool,
    pub status: [u8; 96],
    pub total_cpu_x10: u32,
    /// How busy each processor is, in tenths of a percent, and how many there are (0: the host does not say).
    pub cores: [u32; 32],
    pub ncores: i32,
    pub total_mem: u64,
    pub total_sockets: u32,
    /// Real total kernel-allocator memory when the host provides it; 0 means unknown.
    pub mem_total: u64,
    /// Real recent memory-pressure samples (percent of `mem_total`); newest last. Empty until a real total is known.
    pub mem_history: [u32; 32],
    pub mem_history_n: u32,
    /// Measured display/present percent x10 summed over all processes.
    pub total_gpu_x10: u32,
    /// Bytes read + written by all processes since boot (known fields only).
    pub total_io: u64,
    /// Recent aggregate disk rate in bytes/second, from refresh-to-refresh deltas.
    pub io_rate: u64,
    pub io_last_total: u64,
    pub io_last_ms: u32,
    pub io_rate_seen: bool,
    /// Per-process disk rate (bytes/second) at the last refresh, indexed like `p`.
    pub io_rate_row: [u64; TM_MAX],
    /// Previous cumulative I/O per pid, for rate computation: (pid, io_read + io_write).
    pub io_prev: [(u32, u64); TM_MAX],
    /// Recent total CPU / GPU percent samples (0..100) for the metric-card sparklines.
    pub cpu_history: [u32; 32],
    pub cpu_history_n: u32,
    pub gpu_history: [u32; 32],
    pub gpu_history_n: u32,
    /// Recent aggregate disk-rate samples (bytes/second) for the Disk card sparkline.
    pub disk_history: [u64; 32],
    pub disk_history_n: u32,
    /// Recent CPU percent samples of the selected process, for its sidebar chart.
    pub sel_cpu_history: [u32; 32],
    pub sel_cpu_n: u32,
    pub sel_cpu_pid: u32,
}

const EMPTY_PROC: PsProc = PsProc {
    pid: 0,
    ppid: 0,
    name: [0; 32],
    threads: 0,
    handles: 0,
    sockets: 0,
    mem: 0,
    cpu_x10: 0,
    io_read: 0,
    io_write: 0,
    gpu_x10: 0,
};

fn bytes0(a: &[u8]) -> &[u8] {
    let n = a.iter().position(|&b| b == 0).unwrap_or(a.len());
    &a[..n]
}
fn lc(c: u8) -> u8 {
    if c.is_ascii_uppercase() {
        c + 32
    } else {
        c
    }
}
fn ci_cmp(a: &[u8], b: &[u8]) -> i32 {
    let n = a.len().min(b.len());
    for i in 0..n {
        let (x, y) = (lc(a[i]), lc(b[i]));
        if x != y {
            return x as i32 - y as i32;
        }
    }
    if a.len() == b.len() {
        0
    } else if a.len() < b.len() {
        -1
    } else {
        1
    }
}
fn ci_contains(h: &[u8], n: &[u8]) -> bool {
    if n.is_empty() {
        return true;
    }
    if n.len() > h.len() {
        return false;
    }
    for s in 0..=h.len() - n.len() {
        if (0..n.len()).all(|i| lc(h[s + i]) == lc(n[i])) {
            return true;
        }
    }
    false
}

fn cmp_proc(t: &ShellTaskmon, ia: usize, ib: usize) -> i32 {
    let (a, b) = (&t.p[ia], &t.p[ib]);
    let mut c = match t.sort {
        TM_SORT_PID => {
            if a.pid < b.pid {
                -1
            } else {
                (a.pid > b.pid) as i32
            }
        }
        TM_SORT_CPU => {
            if a.cpu_x10 < b.cpu_x10 {
                -1
            } else {
                (a.cpu_x10 > b.cpu_x10) as i32
            }
        }
        TM_SORT_MEM => {
            if a.mem < b.mem {
                -1
            } else {
                (a.mem > b.mem) as i32
            }
        }
        TM_SORT_THREADS => {
            if a.threads < b.threads {
                -1
            } else {
                (a.threads > b.threads) as i32
            }
        }
        TM_SORT_SOCKETS => {
            if a.sockets < b.sockets {
                -1
            } else {
                (a.sockets > b.sockets) as i32
            }
        }
        TM_SORT_GPU => {
            if a.gpu_x10 < b.gpu_x10 {
                -1
            } else {
                (a.gpu_x10 > b.gpu_x10) as i32
            }
        }
        TM_SORT_DISK => {
            let (x, y) = (t.io_rate_row[ia], t.io_rate_row[ib]);
            if x < y {
                -1
            } else {
                (x > y) as i32
            }
        }
        _ => ci_cmp(bytes0(&a.name), bytes0(&b.name)),
    };
    if c == 0 {
        c = if a.pid < b.pid {
            -1
        } else {
            (a.pid > b.pid) as i32
        };
    }
    if t.desc {
        -c
    } else {
        c
    }
}

fn visible(t: &ShellTaskmon, i: usize) -> bool {
    ci_contains(bytes0(&t.p[i].name), bytes0(&t.filter))
}

fn sort_indices(t: &ShellTaskmon, idx: &mut [i32], n: usize) {
    for i in 1..n {
        let v = idx[i];
        let mut j = i;
        while j > 0 && cmp_proc(t, idx[j - 1] as usize, v as usize) > 0 {
            idx[j] = idx[j - 1];
            j -= 1;
        }
        idx[j] = v;
    }
}

fn add_subtree(t: &mut ShellTaskmon, root: i32, depth: i32, done: &mut [bool; TM_MAX]) {
    let r = root as usize;
    if done[r] || t.nview as usize >= TM_MAX {
        return;
    }
    done[r] = true;
    t.view[t.nview as usize] = root;
    t.depth[t.nview as usize] = depth;
    t.nview += 1;
    let mut kids = [0i32; TM_MAX];
    let mut nk = 0usize;
    for i in 0..t.n as usize {
        if !done[i] && t.p[i].ppid == t.p[r].pid && t.p[i].pid != t.p[r].pid {
            kids[nk] = i as i32;
            nk += 1;
        }
    }
    sort_indices(t, &mut kids, nk);
    for k in 0..nk {
        add_subtree(t, kids[k], depth + 1, done);
    }
}

fn build_view(t: &mut ShellTaskmon) {
    t.nview = 0;
    if t.filter[0] != 0 || !t.tree {
        let mut idx = [0i32; TM_MAX];
        let mut n = 0usize;
        for i in 0..t.n as usize {
            if visible(t, i) {
                idx[n] = i as i32;
                n += 1;
            }
        }
        sort_indices(t, &mut idx, n);
        for i in 0..n {
            t.view[i] = idx[i];
            t.depth[i] = 0;
        }
        t.nview = n as i32;
    } else {
        let mut done = [false; TM_MAX];
        let mut roots = [0i32; TM_MAX];
        let mut nr = 0usize;
        for i in 0..t.n as usize {
            let mut has_parent = false;
            for k in 0..t.n as usize {
                if t.p[k].pid == t.p[i].ppid && k != i {
                    has_parent = true;
                }
            }
            if !has_parent {
                roots[nr] = i as i32;
                nr += 1;
            }
        }
        sort_indices(t, &mut roots, nr);
        for r in 0..nr {
            add_subtree(t, roots[r], 0, &mut done);
        }
        for i in 0..t.n as usize {
            if !done[i] {
                add_subtree(t, i as i32, 0, &mut done);
            }
        }
    }
    t.sel = 0;
    for i in 0..t.nview as usize {
        if t.p[t.view[i] as usize].pid == t.selected_pid {
            t.sel = i as i32;
        }
    }
    if t.nview != 0 {
        t.selected_pid = t.p[t.view[t.sel as usize] as usize].pid;
    } else {
        t.selected_pid = 0;
    }
}

fn push_u32(hist: &mut [u32; 32], n: &mut u32, v: u32) {
    if (*n as usize) < hist.len() {
        hist[*n as usize] = v;
        *n += 1;
    } else {
        hist.copy_within(1.., 0);
        let last = hist.len() - 1;
        hist[last] = v;
    }
}

fn push_u64(hist: &mut [u64; 32], n: &mut u32, v: u64) {
    if (*n as usize) < hist.len() {
        hist[*n as usize] = v;
        *n += 1;
    } else {
        hist.copy_within(1.., 0);
        let last = hist.len() - 1;
        hist[last] = v;
    }
}

pub fn refresh(t: &mut ShellTaskmon) {
    refresh_at(t, t.io_last_ms);
}

/// One snapshot at wall time `now_ms` (the desktop clock): totals, disk rates and histories are
/// measured from the deltas between successive snapshots.
pub fn refresh_at(t: &mut ShellTaskmon, now_ms: u32) {
    let be = unsafe { &*t.be };
    t.n = be.ps_snapshot(t.p.as_mut_ptr(), TM_MAX as i32);
    if t.n < 0 {
        t.n = 0;
    }
    t.nconns = be.net_query(t.conns.as_mut_ptr(), 32);
    if t.nconns < 0 {
        t.nconns = 0;
    }
    t.total_cpu_x10 = 0;
    t.total_gpu_x10 = 0;
    t.total_mem = 0;
    t.total_sockets = 0;
    t.total_io = 0;
    let dt_ms = now_ms.wrapping_sub(t.io_last_ms);
    for i in 0..t.n as usize {
        let mut s = 0;
        for k in 0..t.nconns as usize {
            if t.conns[k].pid == t.p[i].pid {
                s += 1;
            }
        }
        t.p[i].sockets = s;
        if t.p[i].cpu_x10 != CPU_UNKNOWN {
            t.total_cpu_x10 = t.total_cpu_x10.saturating_add(t.p[i].cpu_x10);
        }
        if t.p[i].gpu_x10 != GPU_UNKNOWN {
            t.total_gpu_x10 = t.total_gpu_x10.saturating_add(t.p[i].gpu_x10);
        }
        if t.p[i].mem != MEM_UNKNOWN {
            t.total_mem += t.p[i].mem;
        }
        t.total_sockets += s;
        // Per-process disk rate from this pid's cumulative I/O delta since the previous refresh.
        let mut io = 0u64;
        let mut io_known = false;
        if t.p[i].io_read != IO_UNKNOWN {
            io += t.p[i].io_read;
            io_known = true;
        }
        if t.p[i].io_write != IO_UNKNOWN {
            io += t.p[i].io_write;
            io_known = true;
        }
        if io_known {
            t.total_io = t.total_io.saturating_add(io);
        }
        let mut rate = 0u64;
        if io_known && t.io_rate_seen && dt_ms > 0 {
            let prev = t.io_prev.iter().find(|&&(pid, _)| pid == t.p[i].pid).map(|&(_, v)| v);
            if let Some(prev) = prev {
                rate = io.saturating_sub(prev).saturating_mul(1000) / dt_ms as u64;
            }
        }
        t.io_rate_row[i] = rate;
        if io_known {
            match t.io_prev.iter_mut().find(|slot| slot.0 == t.p[i].pid) {
                Some(slot) => slot.1 = io,
                None => {
                    if let Some(slot) = t.io_prev.iter_mut().find(|slot| slot.0 == 0) {
                        *slot = (t.p[i].pid, io);
                    }
                }
            }
        }
    }
    if t.io_rate_seen && dt_ms > 0 {
        t.io_rate = t.total_io.saturating_sub(t.io_last_total).saturating_mul(1000) / dt_ms as u64;
    }
    if dt_ms > 0 || !t.io_rate_seen {
        t.io_last_total = t.total_io;
        t.io_last_ms = now_ms;
        t.io_rate_seen = true;
    }
    // What the processors say counts everything, also what belongs to no process.
    t.ncores = be.cpus(&mut t.cores).clamp(0, 32);
    if t.ncores > 0 {
        t.total_cpu_x10 = t.cores[..t.ncores as usize].iter().sum::<u32>() / t.ncores as u32;
    }
    // Real histories, sampled once per refresh.
    if t.mem_total != 0 {
        let pct = (t.total_mem.saturating_mul(100) / t.mem_total).min(100) as u32;
        push_u32(&mut t.mem_history, &mut t.mem_history_n, pct);
    }
    push_u32(
        &mut t.cpu_history,
        &mut t.cpu_history_n,
        (t.total_cpu_x10 / 10).min(100),
    );
    push_u32(
        &mut t.gpu_history,
        &mut t.gpu_history_n,
        (t.total_gpu_x10 / 10).min(100),
    );
    push_u64(&mut t.disk_history, &mut t.disk_history_n, t.io_rate);
    build_view(t);
    // Selected-process CPU history for the sidebar chart; resets when the selection changes.
    match selected(t) {
        Some(si) => {
            let p = &t.p[si];
            if t.sel_cpu_pid != p.pid {
                t.sel_cpu_pid = p.pid;
                t.sel_cpu_n = 0;
                t.sel_cpu_history = [0; 32];
            }
            let v = if p.cpu_x10 == CPU_UNKNOWN { 0 } else { (p.cpu_x10 / 10).min(100) };
            push_u32(&mut t.sel_cpu_history, &mut t.sel_cpu_n, v);
        }
        None => {
            t.sel_cpu_pid = 0;
            t.sel_cpu_n = 0;
        }
    }
}

pub fn init(t: &mut ShellTaskmon, be: *const ShellBackend) {
    t.be = be;
    t.p = [EMPTY_PROC; TM_MAX];
    t.n = 0;
    t.view = [0; TM_MAX];
    t.depth = [0; TM_MAX];
    t.nview = 0;
    t.conns = [NetConn::EMPTY; 32];
    t.nconns = 0;
    t.sel = 0;
    t.scroll = 0;
    t.selected_pid = 0;
    t.sort = TM_SORT_NAME;
    t.desc = false;
    t.tree = true;
    t.filter = [0; 32];
    t.filter_caret = 0;
    t.confirm_kill = false;
    t.status = [0; 96];
    t.total_cpu_x10 = 0;
    t.total_mem = 0;
    t.total_sockets = 0;
    t.mem_total = 0;
    t.mem_history = [0; 32];
    t.mem_history_n = 0;
    t.total_gpu_x10 = 0;
    t.total_io = 0;
    t.io_rate = 0;
    t.io_last_total = 0;
    t.io_last_ms = 0;
    t.io_rate_seen = false;
    t.io_rate_row = [0; TM_MAX];
    t.io_prev = [(0, 0); TM_MAX];
    t.cpu_history = [0; 32];
    t.cpu_history_n = 0;
    t.gpu_history = [0; 32];
    t.gpu_history_n = 0;
    t.disk_history = [0; 32];
    t.disk_history_n = 0;
    t.sel_cpu_history = [0; 32];
    t.sel_cpu_n = 0;
    t.sel_cpu_pid = 0;
    refresh(t);
}

pub fn set_sort(t: &mut ShellTaskmon, s: i32) {
    if t.sort == s {
        t.desc = !t.desc;
    } else {
        t.sort = s;
        t.desc = s != TM_SORT_NAME && s != TM_SORT_PID;
    }
    build_view(t);
}

pub fn selected(t: &ShellTaskmon) -> Option<usize> {
    if t.nview != 0 && t.sel >= 0 && t.sel < t.nview {
        Some(t.view[t.sel as usize] as usize)
    } else {
        None
    }
}

fn put(dst: &mut [u8], src: &[u8]) {
    dst.fill(0);
    let n = src.len().min(dst.len() - 1);
    dst[..n].copy_from_slice(&src[..n]);
}

pub fn kill_selected(t: &mut ShellTaskmon) -> bool {
    let Some(i) = selected(t) else { return false };
    let name = t.p[i].name;
    let pid = t.p[i].pid;
    let be = unsafe { &*t.be };
    if !be.ps_kill(pid) {
        let mut b = [0u8; 96];
        let mut k = 0;
        for &c in b"Cannot end " {
            b[k] = c;
            k += 1;
        }
        for &c in bytes0(&name) {
            b[k] = c;
            k += 1;
        }
        for &c in b" (" {
            b[k] = c;
            k += 1;
        }
        let mut tmp = [0u8; 12];
        let mut d = 0;
        let mut v = pid;
        if v == 0 {
            tmp[0] = b'0';
            d = 1;
        }
        while v != 0 {
            tmp[d] = b'0' + (v % 10) as u8;
            d += 1;
            v /= 10;
        }
        for i in (0..d).rev() {
            b[k] = tmp[i];
            k += 1;
        }
        for &c in b"): protected or already gone" {
            b[k] = c;
            k += 1;
        }
        put(&mut t.status, &b[..k]);
        return false;
    }
    let mut b = [0u8; 96];
    let mut k = 0;
    for &c in b"Ended " {
        b[k] = c;
        k += 1;
    }
    for &c in bytes0(&name) {
        b[k] = c;
        k += 1;
    }
    for &c in b" (" {
        b[k] = c;
        k += 1;
    }
    let mut tmp = [0u8; 12];
    let mut d = 0;
    let mut v = pid;
    if v == 0 {
        tmp[0] = b'0';
        d = 1;
    }
    while v != 0 {
        tmp[d] = b'0' + (v % 10) as u8;
        d += 1;
        v /= 10;
    }
    for i in (0..d).rev() {
        b[k] = tmp[i];
        k += 1;
    }
    b[k] = b')';
    k += 1;
    put(&mut t.status, &b[..k]);
    refresh(t);
    true
}

pub fn proc_sockets(t: &ShellTaskmon, pid: u32, out: &mut [NetConn]) -> i32 {
    let mut n = 0;
    for i in 0..t.nconns as usize {
        if n >= out.len() {
            break;
        }
        if t.conns[i].pid == pid {
            out[n] = t.conns[i];
            n += 1;
        }
    }
    n as i32
}

fn num_str(out: &mut [u8], mut v: u32) {
    let mut tmp = [0u8; 12];
    let mut n = 0;
    if v == 0 {
        tmp[0] = b'0';
        n = 1;
    }
    while v != 0 {
        tmp[n] = b'0' + (v % 10) as u8;
        n += 1;
        v /= 10;
    }
    for i in (0..n).rev() {
        out[n - 1 - i] = tmp[i];
    }
    out[n] = 0;
}

// ---------------------------------------------------------------- cyberpunk dashboard rendering

const TM_BG: u32 = 0xFF0D_0D0D;
const TM_PANEL: u32 = 0xFF1A_1A1A;
const TM_PANEL_ALT: u32 = 0xFF16_1616;
const TM_BORDER: u32 = 0xFF2A_2A2A;
const TM_TEXT: u32 = 0xFFE0_E0E0;
const TM_DIM: u32 = 0xFF88_8888;
const TM_CPU: u32 = 0xFF39_FF88;
const TM_MEM: u32 = 0xFFA8_55F7;
const TM_GPU: u32 = 0xFFF9_7316;
const TM_DISK: u32 = 0xFF3B_82F6;
const TM_DANGER: u32 = 0xFFFF_4D4D;
const TM_SELECTED: u32 = 0xFF0F_2A1B;
const NA: &[u8] = b"n/a";

fn draw(u: &mut UiCtx, x: i32, y: i32, s: &[u8], c: u32, size: i32, bold: bool) {
    let mut b = [0u8; 192];
    put(&mut b, bytes0(s));
    let face = if bold {
        core::ptr::addr_of!(crate::font_data::loos_font_semibold)
    } else {
        core::ptr::addr_of!(crate::font_data::loos_font_regular)
    };
    // SAFETY: b is NUL-terminated; u is a live frame context.
    unsafe {
        ffi::fb_text_ex(
            u.fb,
            u.clip,
            x,
            y,
            b.as_ptr() as *const core::ffi::c_char,
            c,
            crate::font::ShellFont { face, size },
        )
    };
}

fn text_w(s: &[u8], size: i32, bold: bool) -> i32 {
    if bold {
        crate::text::width(&crate::font_data::semibold(), size, bytes0(s))
    } else {
        crate::text::width(&crate::font_data::regular(), size, bytes0(s))
    }
}

fn draw_fit(u: &mut UiCtx, x: i32, y: i32, w: i32, s: &[u8], c: u32, size: i32, bold: bool) {
    if w <= 0 {
        return;
    }
    let mut out = [0u8; 192];
    let font = if bold {
        crate::font_data::semibold()
    } else {
        crate::font_data::regular()
    };
    crate::text::ellipsize(&mut out, bytes0(s), w, &font, size);
    draw(u, x, y, bytes0(&out), c, size, bold);
}

fn fill(u: &mut UiCtx, r: Rect, c: u32) {
    if !r.is_empty() {
        unsafe { ffi::fb_fill(u.fb, u.clip, r, c) }
    }
}
fn fill_round(u: &mut UiCtx, r: Rect, rad: i32, c: u32) {
    if !r.is_empty() {
        unsafe { ffi::fb_fill_round(u.fb, u.clip, r, rad, c) }
    }
}
fn frame_round(u: &mut UiCtx, r: Rect, c: u32) {
    if !r.is_empty() {
        unsafe { ffi::fb_frame(u.fb, u.clip, r, c) }
    }
}
fn panel(u: &mut UiCtx, r: Rect, border: u32) {
    fill_round(u, r, 8, TM_PANEL);
    frame_round(u, r, border);
}
fn hline(u: &mut UiCtx, x: i32, y: i32, len: i32, c: u32) {
    unsafe { ffi::fb_hline(u.fb, u.clip, x, y, len, c) }
}
fn vline(u: &mut UiCtx, x: i32, y: i32, len: i32, c: u32) {
    unsafe { ffi::fb_vline(u.fb, u.clip, x, y, len, c) }
}

fn pill(u: &mut UiCtx, r: Rect, pct: i32, c: u32, known: bool) {
    if r.is_empty() {
        return;
    }
    fill_round(u, r, r.h / 2, 0xFF24_2424);
    if known {
        let k = pct.clamp(0, 100);
        if k > 0 {
            fill_round(
                u,
                Rect::new(r.x, r.y, (r.w * k / 100).max(1), r.h),
                r.h / 2,
                c,
            );
        }
    }
}

fn append(dst: &mut [u8], src: &[u8]) {
    let k = dst
        .iter()
        .position(|&b| b == 0)
        .unwrap_or(dst.len().saturating_sub(1));
    let room = dst.len().saturating_sub(1 + k);
    let n = src.len().min(room);
    dst[k..k + n].copy_from_slice(&src[..n]);
    dst[k + n] = 0;
}

fn proc_cols(w: i32) -> [i32; 6] {
    let pid = 52;
    let cpu = if w > 620 { 78 } else { 62 };
    let mem = if w > 620 { 82 } else { 68 };
    let gpu = if w > 760 { 66 } else { 54 };
    let disk = if w > 760 { 66 } else { 54 };
    let app = (w - pid - cpu - mem - gpu - disk).max(100);
    [app, cpu, mem, gpu, disk, pid]
}

fn metric_cell(u: &mut UiCtx, r: Rect, value: &[u8], pct: i32, known: bool, c: u32) {
    if r.is_empty() {
        return;
    }
    let vy = if r.h >= 30 { r.y + 4 } else { r.y + 3 };
    draw_fit(
        u,
        r.x + 5,
        vy,
        r.w - 10,
        value,
        if known { TM_TEXT } else { TM_DIM },
        12,
        true,
    );
    if r.h >= 28 {
        pill(
            u,
            Rect::new(r.x + 5, r.y + r.h - 10, (r.w - 10).max(1), 4),
            pct,
            c,
            known,
        );
    }
}

/// A process tile: the shell pictogram for known apps (white on `bg`), otherwise the name's initial letter.
fn draw_tile_icon(u: &mut UiCtx, r: Rect, name: &[u8], bg: u32, fg: u32, size: i32) {
    fill_round(u, r, (r.w / 4).max(2), bg);
    if let Some(g) = crate::appicon::glyph_for(name) {
        crate::appicon::draw(u.fb, u.clip, r, g, bg);
    } else {
        let initial = &name[..name.len().min(1)];
        let lw = text_w(initial, size, true);
        draw(
            u,
            r.x + (r.w - lw) / 2,
            r.y + (r.h - size) / 2 + 1,
            initial,
            fg,
            size,
            true,
        );
    }
}

fn render_spark(u: &mut UiCtx, r: Rect, samples: &[u32], n: u32, c: u32) {
    if r.is_empty() {
        return;
    }
    let n = (n as usize).min(samples.len());
    if n == 0 {
        let tw = text_w(NA, 11, false);
        draw(
            u,
            r.x + (r.w - tw) / 2,
            r.y + r.h / 2 - 5,
            NA,
            TM_DIM,
            11,
            false,
        );
        return;
    }
    let count = n.min(24);
    let skip = n - count;
    hline(u, r.x, r.y + r.h - 1, r.w, 0xFF24_2424);
    hline(u, r.x, r.y + r.h / 2, r.w, 0xFF20_2020);
    let col_w = (r.w / count as i32).max(1);
    let gap = if col_w > 3 { 1 } else { 0 };
    for i in 0..count {
        let v = samples[skip + i].min(100);
        let bh = (r.h * v as i32 / 100).max(if v > 0 { 1 } else { 0 });
        if bh > 0 {
            fill(
                u,
                Rect::new(
                    r.x + i as i32 * col_w,
                    r.y + r.h - bh,
                    (col_w - gap).max(1),
                    bh,
                ),
                c,
            );
        }
    }
}

/// Rows from here on are the kernel's own threads; the number says nothing to anybody.
pub const KERNEL_THREAD: u32 = 1 << 31;

/// One bar for each processor, as high as it is busy.
fn render_cores(u: &mut UiCtx, r: Rect, cores: &[u32], accent: u32) {
    let n = cores.len() as i32;
    let gap = if n > 16 { 1 } else { 3 };
    let w = ((r.w - gap * (n - 1)) / n).max(1);
    for (i, &busy) in cores.iter().enumerate() {
        let x = r.x + i as i32 * (w + gap);
        fill(u, Rect::new(x, r.y, w, r.h), 0xFF1A_1A1A);
        let h = ((busy.min(1000) as i32 * r.h + 999) / 1000).max(1); // an idle one is a line
        fill(u, Rect::new(x, r.y + r.h - h, w, h), accent);
    }
}

fn render_metric(
    u: &mut UiCtx,
    r: Rect,
    name: &[u8],
    value: &[u8],
    accent: u32,
    chart: i32,
    samples: &[u32],
    samples_n: u32,
    cores: &[u32],
) {
    panel(u, r, TM_BORDER);
    fill_round(u, Rect::new(r.x + 14, r.y + 13, 22, 22), 11, 0xFF24_2424);
    let icon = match chart {
        1 => b"C".as_slice(),
        2 => b"M".as_slice(),
        3 => b"G".as_slice(),
        _ => b"D".as_slice(),
    };
    let tw = text_w(icon, 11, true);
    draw(u, r.x + 25 - tw / 2, r.y + 17, icon, accent, 11, true);
    draw(u, r.x + 43, r.y + 17, name, TM_DIM, 12, false);
    let value_size = if r.w > 190 { 23 } else { 19 };
    draw_fit(
        u,
        r.x + 14,
        r.y + 39,
        r.w - 28,
        value,
        TM_TEXT,
        value_size,
        true,
    );
    let _ = chart;
    let chart_r = Rect::new(r.x + 14, r.y + r.h - 27, r.w - 28, 17);
    if cores.len() > 1 {
        return render_cores(u, chart_r, cores, accent);
    }
    render_spark(u, chart_r, samples, samples_n, accent);
}

pub fn frame(t: &mut ShellTaskmon, u: &mut UiCtx, w: i32, h: i32) {
    fill(u, Rect::new(0, 0, w, h), TM_BG);
    let modal = t.confirm_kill;
    let mut parked = [crate::ui::KeyInput::EMPTY; crate::ui::UI_KEYQ];
    let mut np = 0;
    let (mut pp, mut pr, mut pw) = (false, false, 0);
    if modal {
        np = u.nkeys as usize;
        parked[..np].copy_from_slice(&u.keys[..np]);
        pp = u.pressed;
        pr = u.released;
        pw = u.wheel;
        u.nkeys = 0;
        u.pressed = false;
        u.released = false;
        u.wheel = 0;
    }

    let pad = 16;
    let top = 50;
    // ---- top bar
    hline(u, 0, top - 1, w, TM_BORDER);
    fill_round(u, Rect::new(pad, 11, 28, 28), 7, 0xFF12_2A1E);
    // stylized pulse, not a copied product logo
    hline(u, pad + 5, 26, 4, TM_CPU);
    hline(u, pad + 9, 21, 4, TM_CPU);
    hline(u, pad + 13, 27, 4, TM_CPU);
    hline(u, pad + 17, 16, 4, TM_CPU);
    hline(u, pad + 21, 24, 4, TM_CPU);
    draw(u, pad + 38, 18, b"LOOS TASK MANAGER", TM_TEXT, 14, true);
    vline(u, pad + 154, 16, 18, TM_BORDER);
    draw(u, pad + 164, 20, b"Kernel / System", TM_DIM, 12, false);
    fill_round(u, Rect::new(pad + 164 + 92, 24, 6, 6), 3, TM_CPU);
    draw(u, pad + 164 + 104, 19, b"Live", TM_CPU, 12, true);

    let search_w = ((w / 3).clamp(180, 420))
        .min((w - 2 * pad - 120).max(120))
        .max(120);
    let search_x = ((w - search_w) / 2)
        .max(pad + 300)
        .min(w - pad - search_w - 80);
    let search = Rect::new(search_x, 9, search_w, 32);
    fill_round(u, search, 16, 0xFF0A_0A0A);
    frame_round(u, search, TM_BORDER);
    let before = t.filter;
    let field = Rect::new(search.x + 42, search.y + 1, search.w - 52, search.h - 2);
    // Search icon + real query input.
    let sx0 = search.x + 15;
    let sy0 = search.y + 14;
    unsafe {
        ffi::fb_stroke_round(
            u.fb,
            u.clip,
            Rect::new(sx0 - 4, sy0 - 4, 9, 9),
            4,
            1,
            TM_DIM,
        )
    };
    fill(u, Rect::new(sx0 + 4, sy0 + 4, 3, 1), TM_DIM);
    ui::textfield(
        u,
        field,
        &mut t.filter,
        &mut t.filter_caret,
        b"Search processes",
    );
    if before != t.filter {
        build_view(t);
    }

    let rx = w - pad - 28;
    let refresh_r = Rect::new(rx - 52, 9, 28, 30);
    if ui::icon_button(u, refresh_r, b"R", b"Refresh") {
        refresh(t);
    }
    let _ = ui::icon_button(u, Rect::new(rx - 24, 9, 28, 30), b"D", b"Dashboard"); // visual utility slot; disabled
    let _ = ui::icon_button(u, Rect::new(rx, 9, 28, 30), b"S", b"Settings"); // visual utility slot; disabled

    // ---- subnavigation
    let sub = top;
    hline(u, 0, sub + 42, w, TM_BORDER);
    let tabs = [
        &b"Activity"[..],
        &b"Resources"[..],
        &b"Startup"[..],
        &b"Services"[..],
    ];
    let mut x = pad;
    for (i, label) in tabs.iter().enumerate() {
        let selected_tab = i == 0;
        let tw = text_w(label, 13, selected_tab);
        let c = if selected_tab { TM_CPU } else { TM_DIM };
        let icon = match i {
            1 => b"R".as_slice(),
            2 => b"U".as_slice(),
            3 => b"S".as_slice(),
            _ => b"A".as_slice(),
        };
        draw(u, x, top + 13, icon, c, 12, selected_tab);
        draw(u, x + 17, top + 13, label, c, 13, selected_tab);
        if selected_tab {
            hline(u, x, top + 38, tw + 17, TM_CPU);
            hline(u, x, top + 39, tw + 17, TM_CPU);
        }
        x += tw + 48;
    }
    let tree_before = t.tree;
    let tree_w = 72;
    ui::toggle(
        u,
        Rect::new(w - pad - tree_w, top + 7, tree_w, 26),
        b"Tree",
        &mut t.tree,
    ); // too cramped on narrow windows; still one toggle
    if tree_before != t.tree {
        build_view(t);
    }

    // ---- metric cards
    let metric_y = top + 52;
    let metric_h = if h > 620 { 104 } else { 94 };
    let card_gap = 12;
    let card_w = ((w - 2 * pad - 3 * card_gap) / 4).max(120);
    let mut mx = pad;
    let nproc = t.n.max(0);
    let any_cpu = (0..t.n.max(0) as usize).any(|i| t.p[i].cpu_x10 != CPU_UNKNOWN);
    let mut cpu_val = [0u8; 16];
    if any_cpu {
        util::pct10(t.total_cpu_x10.min(1000), &mut cpu_val);
    } else {
        put(&mut cpu_val, NA);
    }
    let mut mem_used = [0u8; 24];
    util::size(t.total_mem, &mut mem_used);
    let mem_used = mem_used;
    let mut mem_val = [0u8; 32];
    put(&mut mem_val, bytes0(&mem_used));
    if t.mem_total != 0 {
        let mut tot = [0u8; 24];
        util::size(t.mem_total, &mut tot);
        append(&mut mem_val, b" / ");
        append(&mut mem_val, bytes0(&tot));
    }
    render_metric(
        u,
        Rect::new(mx, metric_y, card_w, metric_h),
        b"CPU",
        bytes0(&cpu_val),
        TM_CPU,
        1,
        &t.cpu_history,
        t.cpu_history_n,
        &t.cores[..t.ncores.clamp(0, 32) as usize],
    );
    mx += card_w + card_gap;
    render_metric(
        u,
        Rect::new(mx, metric_y, card_w, metric_h),
        b"Memory",
        bytes0(&mem_val),
        TM_MEM,
        2,
        &t.mem_history,
        t.mem_history_n,
        &[],
    );
    mx += card_w + card_gap;
    let any_gpu = (0..t.n.max(0) as usize).any(|i| t.p[i].gpu_x10 != GPU_UNKNOWN);
    let mut gpu_val = [0u8; 16];
    if any_gpu {
        util::pct10(t.total_gpu_x10.min(1000), &mut gpu_val);
    } else {
        put(&mut gpu_val, NA);
    }
    render_metric(
        u,
        Rect::new(mx, metric_y, card_w, metric_h),
        b"GPU",
        bytes0(&gpu_val),
        TM_GPU,
        3,
        &t.gpu_history,
        t.gpu_history_n,
        &[],
    );
    mx += card_w + card_gap;
    let mut disk_val = [0u8; 32];
    {
        let mut rate = [0u8; 24];
        util::size(t.io_rate, &mut rate);
        put(&mut disk_val, bytes0(&rate));
        append(&mut disk_val, b"/s");
    }
    // Disk sparkline scaled to the peak sampled rate so the shape stays readable at any speed.
    let mut disk_scaled = [0u32; 32];
    {
        let peak = t.disk_history[..t.disk_history_n.min(32) as usize].iter().copied().max().unwrap_or(0);
        if peak > 0 {
            for i in 0..t.disk_history_n.min(32) as usize {
                disk_scaled[i] = (t.disk_history[i].saturating_mul(100) / peak).min(100) as u32;
            }
        }
    }
    render_metric(
        u,
        Rect::new(mx, metric_y, card_w, metric_h),
        b"Disk",
        bytes0(&disk_val),
        TM_DISK,
        4,
        &disk_scaled,
        t.disk_history_n,
        &[],
    );

    // ---- main process list + details
    let content_y = metric_y + metric_h + 14;
    let footer_h = 30;
    let main_h = (h - content_y - footer_h - pad).max(80);
    let sidebar_w = if w >= 1000 {
        ((w * 30) / 100).clamp(300, 430)
    } else {
        0
    };
    let list_w = w - 2 * pad - if sidebar_w != 0 { sidebar_w + pad } else { 0 };
    let list_x = pad;
    let list_y = content_y;
    let list_r = Rect::new(list_x, list_y + 26, list_w.max(180), (main_h - 26).max(40));
    let hdr = Rect::new(list_x, list_y, list_w.max(180), 24);
    panel(
        u,
        Rect::new(list_x, list_y, list_w.max(180), main_h),
        TM_BORDER,
    );

    let cols = proc_cols(list_r.w - 4);
    let names: [&[u8]; 6] = [b"Application", b"CPU", b"Memory", b"GPU", b"Disk", b"PID"];
    let mut cx = list_x + 8;
    let mut i = 0;
    while i < 6 {
        let sort_for = match i {
            0 => TM_SORT_NAME,
            1 => TM_SORT_CPU,
            2 => TM_SORT_MEM,
            3 => TM_SORT_GPU,
            4 => TM_SORT_DISK,
            5 => TM_SORT_PID,
            _ => -1,
        };
        let mut lb = [0u8; 32];
        put(&mut lb, names[i]);
        if sort_for >= 0 && t.sort == sort_for {
            append(
                &mut lb,
                if t.desc {
                    " \u{2193}".as_bytes()
                } else {
                    " \u{2191}".as_bytes()
                },
            );
        }
        let c = if sort_for >= 0 && t.sort == sort_for {
            TM_CPU
        } else {
            TM_DIM
        };
        if i == 0 {
            draw(u, cx + 18, list_y + 7, bytes0(&lb), c, 11, true);
        } else {
            draw_fit(u, cx, list_y + 7, cols[i] - 4, bytes0(&lb), c, 11, true);
        }
        cx += cols[i];
        i += 1;
    }
    if u.pressed && ui::hovered(u, hdr) {
        let app_w = cols[0];
        let pick = if u.mx < list_x + app_w + 8 {
            TM_SORT_NAME
        } else if u.mx < list_x + app_w + cols[1] + 8 {
            TM_SORT_CPU
        } else if u.mx < list_x + app_w + cols[1] + cols[2] + 8 {
            TM_SORT_MEM
        } else if u.mx < list_x + app_w + cols[1] + cols[2] + cols[3] + 8 {
            TM_SORT_GPU
        } else if u.mx < list_x + app_w + cols[1] + cols[2] + cols[3] + cols[4] + 8 {
            TM_SORT_DISK
        } else if u.mx > hdr.x + hdr.w - cols[5] {
            TM_SORT_PID
        } else {
            -1
        };
        if pick >= 0 {
            set_sort(t, pick);
        }
    }
    hline(u, list_x + 1, list_y + 24, list_w.max(180) - 2, TM_BORDER);
    ui::list(
        u,
        list_r,
        b"procs",
        t.nview,
        28,
        Some(render_row_proc),
        t as *mut ShellTaskmon as *mut c_void,
        &mut t.sel,
        &mut t.scroll,
    );
    if t.nview != 0 && t.sel < t.nview {
        t.selected_pid = t.p[t.view[t.sel as usize] as usize].pid;
    }

    let sel = selected(t);
    if sidebar_w != 0 {
        let sx = list_x + list_w + pad;
        let sy = content_y;
        let sh = main_h;
        let sw = sidebar_w;
        panel(u, Rect::new(sx, sy, sw, sh), TM_BORDER);
        if let Some(si) = sel {
            let p = t.p[si];
            let name = bytes0(&p.name);
            let mut nm_buf = [0u8; 16];
            let nm: &[u8] = if name.is_empty() {
                put(&mut nm_buf, b"pid ");
                let mut nb = [0u8; 12];
                num_str(&mut nb, p.pid);
                append(&mut nm_buf, bytes0(&nb));
                bytes0(&nm_buf)
            } else {
                name
            };
            let inner = sx + 14;
            let iw = sw - 28;
            draw_tile_icon(u, Rect::new(inner, sy + 14, 42, 42), nm, TM_CPU, TM_BG, 18);
            draw_fit(u, inner + 52, sy + 17, iw - 52, nm, TM_TEXT, 16, true);
            fill_round(u, Rect::new(inner + 52, sy + 37, 6, 6), 3, TM_CPU);
            draw(u, inner + 63, sy + 34, b"Running", TM_DIM, 12, false);
            let chart_y = sy + 70;
            let chart_w = (iw - 8) / 2;
            let chart_h = 86;
            panel(u, Rect::new(inner, chart_y, chart_w, chart_h), TM_BORDER);
            panel(
                u,
                Rect::new(inner + chart_w + 8, chart_y, chart_w, chart_h),
                TM_BORDER,
            );
            draw(u, inner + 8, chart_y + 8, b"CPU", TM_DIM, 11, true);
            let mut cpv = [0u8; 16];
            if p.cpu_x10 == CPU_UNKNOWN {
                put(&mut cpv, NA);
            } else {
                util::pct10(p.cpu_x10, &mut cpv);
            }
            draw_fit(
                u,
                inner + 8,
                chart_y + 25,
                chart_w - 16,
                bytes0(&cpv),
                TM_TEXT,
                17,
                true,
            );
            if t.sel_cpu_pid == p.pid {
                render_spark(
                    u,
                    Rect::new(inner + 8, chart_y + 57, chart_w - 16, 18),
                    &t.sel_cpu_history,
                    t.sel_cpu_n,
                    TM_CPU,
                );
            } else {
                render_spark(u, Rect::new(inner + 8, chart_y + 57, chart_w - 16, 18), &[], 0, TM_CPU);
            }
            let mut memv = [0u8; 24];
            let mem_known = p.mem != MEM_UNKNOWN;
            if mem_known {
                util::size(p.mem, &mut memv);
            } else {
                put(&mut memv, NA);
            }
            let memx = inner + chart_w + 16;
            draw(u, memx, chart_y + 8, b"Memory", TM_DIM, 11, true);
            draw_fit(
                u,
                memx,
                chart_y + 25,
                chart_w - 16,
                bytes0(&memv),
                TM_TEXT,
                15,
                true,
            );
            let mem_scale = if t.mem_total != 0 {
                t.mem_total
            } else {
                t.total_mem
            };
            let mem_pct = if mem_known && mem_scale != 0 {
                (p.mem.saturating_mul(100) / mem_scale).min(100) as i32
            } else {
                0
            };
            pill(
                u,
                Rect::new(memx, chart_y + 61, chart_w - 16, 5),
                mem_pct,
                TM_MEM,
                mem_known && mem_scale != 0,
            );
            let details_y = chart_y + chart_h + 14;
            let mut num = [0u8; 24];
            num_str(&mut num, nproc as u32);
            draw(u, inner, details_y, b"Process count", TM_DIM, 11, false);
            draw(
                u,
                inner + iw - 40,
                details_y,
                bytes0(&num),
                TM_TEXT,
                11,
                true,
            );
            num_str(&mut num, p.threads);
            draw(u, inner, details_y + 17, b"Threads", TM_DIM, 11, false);
            draw(
                u,
                inner + iw - 40,
                details_y + 17,
                bytes0(&num),
                TM_TEXT,
                11,
                true,
            );
            num_str(&mut num, p.ppid);
            draw(u, inner, details_y + 34, b"Parent PID", TM_DIM, 11, false);
            draw(
                u,
                inner + iw - 40,
                details_y + 34,
                bytes0(&num),
                TM_TEXT,
                11,
                true,
            );
            let mut sockv = [0u8; 12];
            num_str(&mut sockv, p.sockets);
            draw(u, inner, details_y + 51, b"Sockets", TM_DIM, 11, false);
            draw(
                u,
                inner + iw - 40,
                details_y + 51,
                bytes0(&sockv),
                TM_TEXT,
                11,
                true,
            );
            let btn_y0 = sy + sh - 48;
            let show_disk = details_y + 72 + 34 + 20 < btn_y0;
            let mut dy2 = details_y + 68;
            if show_disk {
                let mut iov = [0u8; 24];
                draw(u, inner, dy2, b"Disk read", TM_DIM, 11, false);
                if p.io_read == IO_UNKNOWN {
                    put(&mut iov, NA);
                } else {
                    util::size(p.io_read, &mut iov);
                }
                draw(u, inner + iw - 64, dy2, bytes0(&iov), TM_TEXT, 11, true);
                dy2 += 17;
                draw(u, inner, dy2, b"Disk written", TM_DIM, 11, false);
                if p.io_write == IO_UNKNOWN {
                    put(&mut iov, NA);
                } else {
                    util::size(p.io_write, &mut iov);
                }
                draw(u, inner + iw - 64, dy2, bytes0(&iov), TM_TEXT, 11, true);
                dy2 += 17;
            }
            let path_y = dy2 + 4;
            draw(u, inner, path_y, b"Executable path", TM_DIM, 11, false);
            let has_path = name.iter().any(|&c| c == b'/');
            draw_fit(
                u,
                inner,
                path_y + 17,
                iw,
                if has_path {
                    nm
                } else if p.pid == 1 {
                    b"LoOS kernel (built-in)"
                } else {
                    NA
                },
                TM_TEXT,
                11,
                false,
            );
            let btn_y = sy + sh - 48;
            let bw = (iw - 8) / 2;
            if ui::button(u, Rect::new(inner, btn_y, bw, 32), b"Inspect") {
                refresh(t);
            }
            let end_r = Rect::new(inner + bw + 8, btn_y, bw, 32);
            if ui::button(u, end_r, b"End Process") {
                t.confirm_kill = true;
            }
            frame_round(u, end_r, TM_DANGER);
            // Every value here is measured by the kernel snapshot; fields a backend cannot measure stay n/a.
        } else {
            let tw = text_w(b"Select a process.", 13, false);
            draw(
                u,
                sx + (sw - tw) / 2,
                sy + sh / 2,
                b"Select a process.",
                TM_DIM,
                13,
                false,
            );
        }
    }

    // ---- footer
    let fy = h - footer_h;
    hline(u, 0, fy, w, TM_BORDER);
    let mut count = [0u8; 32];
    num_str(&mut count, nproc as u32);
    append(&mut count, b" processes");
    draw(u, pad, fy + 9, bytes0(&count), TM_DIM, 11, false);
    // total_sockets is a real count of live sockets; per-process attribution is separate.
    let mut socks = [0u8; 32];
    num_str(&mut socks, t.total_sockets);
    append(&mut socks, b" sockets");
    let cw = text_w(bytes0(&count), 11, false);
    draw(u, pad + cw + 18, fy + 9, bytes0(&socks), TM_DIM, 11, false);
    if bytes0(&t.status).is_empty() {
        let lw = text_w(b"Updated: live", 11, false);
        draw(u, w - pad - lw, fy + 9, b"Updated: live", TM_DIM, 11, false);
    } else {
        draw_fit(
            u,
            w / 2,
            fy + 9,
            w / 2 - pad - 80,
            bytes0(&t.status),
            TM_DIM,
            11,
            false,
        );
        let lw = text_w(b"Updated: live", 11, false);
        draw(u, w - pad - lw, fy + 9, b"Updated: live", TM_DIM, 11, false);
    }

    if modal {
        u.keys[..np].copy_from_slice(&parked[..np]);
        u.nkeys = np as i32;
        u.pressed = pp;
        u.released = pr;
        u.wheel = pw;
        let m = Rect::new(w / 2 - 230, h / 2 - 52, 460, 104);
        fill(u, Rect::new(0, 0, w, h), 0xAA00_0000); // dim + opaque inner replaces simple overlay border
        fill_round(u, m, 9, TM_PANEL);
        frame_round(u, m, TM_DANGER);
        let k = selected(t);
        let mut line = [0u8; 192];
        let mut n = 0;
        let push = |s: &[u8], line: &mut [u8; 192], n: &mut usize| {
            for &c in s {
                if *n < 191 {
                    line[*n] = c;
                    *n += 1;
                }
            }
        };
        push(b"End ", &mut line, &mut n);
        if let Some(i) = k {
            push(bytes0(&t.p[i].name), &mut line, &mut n);
        } else {
            push(b"?", &mut line, &mut n);
        }
        push(b" (", &mut line, &mut n);
        let mut t2 = [0u8; 12];
        num_str(&mut t2, k.map_or(0, |i| t.p[i].pid));
        push(bytes0(&t2), &mut line, &mut n);
        push(b")? Unsaved data in it is lost.", &mut line, &mut n);
        draw_fit(
            u,
            m.x + 16,
            m.y + 17,
            m.w - 32,
            bytes0(&line[..n]),
            TM_TEXT,
            13,
            true,
        );
        if ui::button_accent(u, Rect::new(m.x + 16, m.y + 58, 130, 30), b"End Process") {
            kill_selected(t);
            t.confirm_kill = false;
        }
        if ui::button(u, Rect::new(m.x + 158, m.y + 58, 130, 30), b"Cancel")
            || ui::take_key(u, KEY_ESC, 0)
        {
            t.confirm_kill = false;
        }
        // re-render frame on next pump after state change
    }
}

unsafe extern "C" fn render_row_proc(
    u: *mut UiCtx,
    row: Rect,
    i: i32,
    sel: bool,
    user: *mut c_void,
) {
    let (Some(u), Some(t)) = (unsafe { u.as_mut() }, unsafe {
        (user as *mut ShellTaskmon).as_mut()
    }) else {
        return;
    };
    let p = t.p[t.view[i as usize] as usize];
    let nm = bytes0(&p.name);
    // Executive processes carry no image name; show their pid instead of a placeholder.
    let mut name_buf = [0u8; 16];
    let name: &[u8] = if nm.is_empty() {
        put(&mut name_buf, b"pid ");
        let mut nb = [0u8; 12];
        num_str(&mut nb, p.pid);
        append(&mut name_buf, bytes0(&nb));
        bytes0(&name_buf)
    } else {
        nm
    };
    let bg = if sel {
        TM_SELECTED
    } else if i % 2 == 1 {
        TM_PANEL_ALT
    } else {
        TM_PANEL
    };
    fill(u, row, bg);
    hline(u, row.x, row.y + row.h - 1, row.w, TM_BORDER);
    if sel {
        frame_round(
            u,
            Rect::new(row.x + 1, row.y + 1, row.w - 2, row.h - 3),
            TM_CPU,
        );
        fill(u, Rect::new(row.x, row.y + 1, 3, row.h - 2), TM_CPU);
    }
    let indent = (t.depth[i as usize] * 12).min(48);
    let app_x = row.x + 8 + indent;
    let cols = proc_cols(row.w - 4);
    let has_kids = t.tree
        && t.filter[0] == 0
        && (0..t.n as usize).any(|k| t.p[k].ppid == p.pid && t.p[k].pid != p.pid);
    if has_kids {
        draw(u, app_x, row.y + 8, b">", TM_DIM, 11, true);
    }
    let icon_x = app_x + if has_kids { 12 } else { 0 };
    let icon_src = name;
    draw_tile_icon(
        u,
        Rect::new(icon_x, row.y + 6, 16, 16),
        icon_src,
        if sel { TM_CPU } else { 0xFF30_3030 },
        if sel { TM_BG } else { TM_TEXT },
        10,
    );
    let name_x = icon_x + 23;
    let name_w = (row.x + 8 + cols[0] - name_x - 4).max(24);
    draw_fit(u, name_x, row.y + 8, name_w, name, TM_TEXT, 12, sel);
    let mut cx = row.x + 8 + cols[0];
    let mut cpu = [0u8; 24];
    let cpu_known = p.cpu_x10 != CPU_UNKNOWN;
    let cpu_pct = if cpu_known {
        (p.cpu_x10 / 10) as i32
    } else {
        0
    };
    if cpu_known {
        util::pct10(p.cpu_x10, &mut cpu);
    } else {
        put(&mut cpu, NA);
    }
    metric_cell(
        u,
        Rect::new(cx, row.y + 1, cols[1], row.h - 2),
        bytes0(&cpu),
        cpu_pct,
        cpu_known,
        TM_CPU,
    );
    cx += cols[1];
    let mut mem = [0u8; 24];
    let mem_known = p.mem != MEM_UNKNOWN;
    if mem_known {
        util::size(p.mem, &mut mem);
    } else {
        put(&mut mem, NA);
    }
    let mem_scale = if t.mem_total != 0 {
        t.mem_total
    } else {
        t.total_mem
    };
    let mem_pct = if mem_known && mem_scale != 0 {
        (p.mem.saturating_mul(100) / mem_scale).min(100) as i32
    } else {
        0
    };
    metric_cell(
        u,
        Rect::new(cx, row.y + 1, cols[2], row.h - 2),
        bytes0(&mem),
        mem_pct,
        mem_known && mem_scale != 0,
        TM_MEM,
    );
    cx += cols[2];
    let mut gpu = [0u8; 24];
    let gpu_known = p.gpu_x10 != GPU_UNKNOWN;
    let gpu_pct = if gpu_known { (p.gpu_x10 / 10).min(100) as i32 } else { 0 };
    if gpu_known {
        util::pct10(p.gpu_x10, &mut gpu);
    } else {
        put(&mut gpu, NA);
    }
    metric_cell(
        u,
        Rect::new(cx, row.y + 1, cols[3], row.h - 2),
        bytes0(&gpu),
        gpu_pct,
        gpu_known,
        TM_GPU,
    );
    cx += cols[3];
    // Disk shows the measured recent rate; the pill is this process's share of the total rate.
    let pi = t.view[i as usize] as usize;
    let rate = t.io_rate_row[pi];
    let mut disk = [0u8; 24];
    util::size(rate, &mut disk);
    append(&mut disk, b"/s");
    let disk_pct = if t.io_rate > 0 { ((rate.saturating_mul(100) / t.io_rate).min(100)) as i32 } else { 0 };
    metric_cell(
        u,
        Rect::new(cx, row.y + 1, cols[4], row.h - 2),
        bytes0(&disk),
        disk_pct,
        rate > 0 || t.io_rate_seen,
        TM_DISK,
    );
    cx += cols[4];
    let mut pid = [0u8; 12];
    if p.pid < KERNEL_THREAD {
        num_str(&mut pid, p.pid);
    }
    let px = cx + (cols[5] - text_w(bytes0(&pid), 12, false)) / 2;
    draw(u, px, row.y + 8, bytes0(&pid), TM_DIM, 12, false);
}

// ---------------------------------------------------------------- C ABI

#[no_mangle]
pub unsafe extern "C" fn tm_init(t: *mut ShellTaskmon, be: *const ShellBackend) {
    if let Some(t) = unsafe { t.as_mut() } {
        init(t, be);
    }
}
#[no_mangle]
pub unsafe extern "C" fn tm_refresh(t: *mut ShellTaskmon) {
    if let Some(t) = unsafe { t.as_mut() } {
        refresh(t);
    }
}
#[no_mangle]
pub unsafe extern "C" fn tm_set_sort(t: *mut ShellTaskmon, s: i32) {
    if let Some(t) = unsafe { t.as_mut() } {
        set_sort(t, s);
    }
}
#[no_mangle]
pub unsafe extern "C" fn tm_selected(t: *const ShellTaskmon) -> *const PsProc {
    match unsafe { t.as_ref() } {
        Some(t) => match selected(t) {
            Some(i) => &t.p[i],
            None => core::ptr::null(),
        },
        None => core::ptr::null(),
    }
}
#[no_mangle]
pub unsafe extern "C" fn tm_kill_selected(t: *mut ShellTaskmon) -> bool {
    unsafe { t.as_mut() }.map_or(false, kill_selected)
}
#[no_mangle]
pub unsafe extern "C" fn tm_proc_sockets(
    t: *const ShellTaskmon,
    pid: u32,
    out: *mut NetConn,
    max: i32,
) -> i32 {
    let Some(t) = (unsafe { t.as_ref() }) else {
        return 0;
    };
    if out.is_null() || max <= 0 {
        return 0;
    }
    // SAFETY: caller provides max entries.
    let o = unsafe { core::slice::from_raw_parts_mut(out, max as usize) };
    proc_sockets(t, pid, o)
}
#[no_mangle]
pub unsafe extern "C" fn tm_frame(t: *mut ShellTaskmon, u: *mut UiCtx, w: i32, h: i32) {
    if let (Some(t), Some(u)) = (unsafe { t.as_mut() }, unsafe { u.as_mut() }) {
        frame(t, u, w, h);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::PsProc;
    use alloc::boxed::Box;
    use core::mem::{offset_of, size_of};

    fn proc(pid: u32, ppid: u32, name: &[u8], cpu: u32) -> PsProc {
        let mut p = EMPTY_PROC;
        p.pid = pid;
        p.ppid = ppid;
        p.cpu_x10 = cpu;
        let n = name.len().min(31);
        p.name[..n].copy_from_slice(&name[..n]);
        p
    }

    #[test]
    fn layout_matches_c() {
        assert_eq!(size_of::<ShellTaskmon>(), 12432);
        assert_eq!(offset_of!(ShellTaskmon, p), 8);
        assert_eq!(offset_of!(ShellTaskmon, n), 6152);
        assert_eq!(offset_of!(ShellTaskmon, view), 6156);
        assert_eq!(offset_of!(ShellTaskmon, nview), 6668);
        assert_eq!(offset_of!(ShellTaskmon, conns), 6672);
        assert_eq!(offset_of!(ShellTaskmon, sel), 9748);
        assert_eq!(offset_of!(ShellTaskmon, selected_pid), 9756);
        assert_eq!(offset_of!(ShellTaskmon, sort), 9760);
        assert_eq!(offset_of!(ShellTaskmon, status), 9805);
    }

    fn t() -> &'static mut ShellTaskmon {
        let t = Box::leak(Box::new(unsafe { core::mem::zeroed::<ShellTaskmon>() }));
        t.be = core::ptr::null();
        t.p = [EMPTY_PROC; TM_MAX];
        t.tree = true;
        t.sort = TM_SORT_NAME;
        t
    }

    #[test]
    fn sorts_flat_and_builds_the_tree() {
        let t = t();
        t.p[0] = proc(1, 0, b"init", 0);
        t.p[1] = proc(2, 1, b"shell", 30);
        t.p[2] = proc(3, 1, b"notepad", 10);
        t.p[3] = proc(4, 2, b"worker", 0);
        t.n = 4;
        build_view(t);
        assert_eq!(t.nview, 4);
        // Tree: init > notepad, shell > worker (children sorted by name).
        assert_eq!(t.p[t.view[0] as usize].pid, 1);
        assert_eq!(t.depth[0], 0);
        assert_eq!(t.p[t.view[1] as usize].pid, 3);
        assert_eq!(t.depth[1], 1);
        assert_eq!(t.p[t.view[2] as usize].pid, 2);
        assert_eq!(t.depth[2], 1);
        assert_eq!(t.p[t.view[3] as usize].pid, 4);
        assert_eq!(t.depth[3], 2);
        // Flat CPU sort: shell first.
        t.tree = false;
        t.sort = TM_SORT_CPU;
        t.desc = true;
        build_view(t);
        assert_eq!(t.p[t.view[0] as usize].pid, 2);
    }

    #[test]
    fn filter_and_selection() {
        let t = t();
        t.p[0] = proc(1, 0, b"system", 0);
        t.p[1] = proc(2, 1, b"notepad", 0);
        t.n = 2;
        t.selected_pid = 2;
        t.filter[..4].copy_from_slice(b"note");
        build_view(t);
        assert_eq!(t.nview, 1);
        assert_eq!(selected(t), Some(1));
        assert_eq!(t.selected_pid, 2);
    }

    #[test]
    fn ci_helpers() {
        assert!(ci_contains(b"LoOS Browser", b"browser"));
        assert!(!ci_contains(b"abc", b"abcd"));
        assert_eq!(ci_cmp(b"abc", b"ABC"), 0);
        assert!(ci_cmp(b"abc", b"abd") < 0);
    }
}
