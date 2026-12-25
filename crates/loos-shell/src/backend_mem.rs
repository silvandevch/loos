//! In-process backend: config store, process list, firewall and permission tables behind the [`ShellBackend`] vtable,
//! and the file calls, which go to a [`Vfs`]: the kernel's one tree, or a RAM tree in host tests. Nothing here
//! touches the network.
#![allow(missing_docs)]

use crate::backend::{AudioState, FsEntry, FsVolume, FwRule, NetConn, PowerState, PsProc, ShellBackend, FSA_EXEC};
use crate::ffi::c_bytes;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::ffi::{c_char, c_void};
use loos_fs::{Entry, FileKind};
use loos_vfs::{normalize_absolute, ops, FileSystem, RamFs, Vfs};

pub const MAX_CONN: usize = 64;
pub const MAX_RULES: usize = 64;
pub const MAX_APPS: usize = 32;
pub const MAX_CFG: usize = 256;
pub const MAX_PROCS: usize = 64;
pub const RES_COUNT: i32 = 6;

pub const PERM_RES_NAMES: [&str; 6] = ["Camera", "Microphone", "Files", "Notifications", "Location", "Bluetooth"];

/// The reference backend state. `vtable()` hands the shell a [`ShellBackend`] that points back at it.
pub struct MemBackend {
    conn: Vec<NetConn>,
    rule: Vec<FwRule>,
    app: Vec<[u8; 32]>,
    perm: Vec<u8>,
    decided: Vec<u8>,
    cfg: Vec<([u8; 40], [u8; 96])>,
    vfs: Vfs,
    vol: Vec<FsVolume>,
    proc_: Vec<PsProc>,
    /// The audio output, if any. None (the default): no device, as until LoOS has an audio driver.
    pub audio: Option<AudioState>,
    /// A media session (None: no player has one) and the last command sent to it.
    pub media: Option<crate::backend::MediaState>,
    pub media_last_cmd: i32,
    /// The sound card's level setter and chime (the kernel's `desktop_set_audio`); sounds played, for tests.
    pub audio_set_hook: Option<unsafe extern "C" fn(i32, bool)>,
    pub chime_hook: Option<unsafe extern "C" fn()>,
    pub sounds: u32,
    /// The battery, if any. None (the default): a desktop without one.
    pub power: Option<PowerState>,
    /// Bytes the shell itself read/wrote through this backend (its file I/O, for the Task Manager's kernel row).
    pub io_read: u64,
    pub io_write: u64,
}

fn copy_str<const N: usize>(dst: &mut [u8; N], src: &[u8]) {
    dst.fill(0);
    let n = src.len().min(N - 1);
    dst[..n].copy_from_slice(&src[..n]);
}
fn nul(a: &[u8]) -> &[u8] {
    &a[..a.iter().position(|&b| b == 0).unwrap_or(a.len())]
}
impl Default for MemBackend {
    fn default() -> Self {
        Self::new()
    }
}

impl MemBackend {
    /// A backend on an empty RAM tree.
    pub fn new() -> Self {
        Self::with_vfs(Vfs::with_root(RamFs::new()))
    }
    pub fn with_vfs(vfs: Vfs) -> Self {
        Self {
            conn: Vec::new(),
            rule: Vec::new(),
            app: Vec::new(),
            perm: Vec::new(),
            decided: Vec::new(),
            cfg: Vec::new(),
            vfs,
            vol: Vec::new(),
            proc_: Vec::new(),
            audio: None,
            media: None,
            media_last_cmd: 0,
            audio_set_hook: None,
            chime_hook: None,
            sounds: 0,
            power: None,
            io_read: 0,
            io_write: 0,
        }
    }

    /// The vtable the shell talks to. `self` must stay at this address while the vtable is in use.
    pub fn vtable(&mut self) -> ShellBackend {
        macro_rules! fp {
            ($f:expr) => {
                $f as *const () as *mut c_void
            };
        }
        ShellBackend {
            user: self as *mut Self as *mut c_void,
            funcs: [
                fp!(net_query), fp!(fw_list), fp!(fw_set), fp!(fw_check), fp!(hard_get), fp!(hard_set),
                fp!(perm_apps), fp!(perm_get), fp!(perm_set), fp!(perm_state), fp!(perm_reset),
                fp!(fs_list), fp!(fs_stat), fp!(fs_mkdir), fp!(fs_remove), fp!(fs_rename), fp!(fs_copy),
                fp!(fs_read), fp!(fs_write), fp!(fs_volumes), fp!(ps_snapshot), fp!(ps_kill),
                fp!(cfg_get), fp!(cfg_set), fp!(fs_set_exec), fp!(audio_get), fp!(audio_set), fp!(power_get),
                fp!(media_get), fp!(media_cmd), fp!(sound),
                core::ptr::null_mut(), core::ptr::null_mut(), // drivers query/fix: only the kernel backend has a scan
                fp!(fs_symlink),
                core::ptr::null_mut(), // processors: only the kernel knows
            ],
        }
    }

    // ---- config
    fn cfg_find(&self, k: &[u8]) -> Option<usize> {
        self.cfg.iter().position(|(key, _)| nul(key) == k)
    }
    pub fn set_cfg(&mut self, k: &[u8], v: &[u8]) -> bool {
        if k.len() >= 40 || v.len() >= 96 {
            return false;
        }
        let i = match self.cfg_find(k) {
            Some(i) => i,
            None => {
                if self.cfg.len() >= MAX_CFG {
                    return false;
                }
                let mut key = [0u8; 40];
                copy_str(&mut key, k);
                self.cfg.push((key, [0; 96]));
                self.cfg.len() - 1
            }
        };
        copy_str(&mut self.cfg[i].1, v);
        true
    }
    /// The hard network switch lives in the config store (`net.hard_off`), so the installer's choice, Settings and the
    /// taskbar switch all read and write one value.
    fn hard_off(&self) -> bool {
        self.get_cfg(b"net.hard_off") == Some(b"1")
    }
    pub fn get_cfg(&self, k: &[u8]) -> Option<&[u8]> {
        self.cfg_find(k).map(|i| nul(&self.cfg[i].1))
    }

    // ---- population helpers (also used by tests)
    pub fn add_conn(&mut self, proc_: &str, pid: u32, remote: &str, port: u16, proto: &str, state: &str) {
        if self.conn.len() >= MAX_CONN {
            return;
        }
        let mut c = NetConn::EMPTY;
        copy_str(&mut c.proc, proc_.as_bytes());
        copy_str(&mut c.remote, remote.as_bytes());
        copy_str(&mut c.proto, proto.as_bytes());
        copy_str(&mut c.state, state.as_bytes());
        c.pid = pid;
        c.port = port;
        self.conn.push(c);
    }
    pub fn add_app(&mut self, name: &str) -> bool {
        if self.app.len() >= MAX_APPS || self.app_index(name.as_bytes()).is_some() {
            return false;
        }
        let mut a = [0u8; 32];
        copy_str(&mut a, name.as_bytes());
        self.app.push(a);
        self.perm.push(0); // default deny: every grant is an explicit user action
        self.decided.push(0);
        true
    }
    /// Makes a folder or a file of `size` zero bytes, and the folders leading to it.
    pub fn add_node(&mut self, path: &str, dir: bool, size: u64, mtime: i64, attrs: u32) -> bool {
        let Ok(p) = normalize_absolute(path) else { return false };
        if self.vfs.stat(&p).is_ok() {
            return false;
        }
        let parent = &p[..p.rfind('/').unwrap_or(0)];
        let v = &mut self.vfs;
        let made = (|| {
            if !parent.is_empty() {
                ops::make_dirs(v, parent)?;
            }
            if dir {
                v.mkdir(&p, 0o755)?;
            } else {
                v.create_file(&p)?;
                v.truncate(&p, size)?;
                v.chmod(&p, if attrs & FSA_EXEC != 0 { 0o755 } else { 0o644 })?;
            }
            v.set_mtime(&p, mtime.max(0) as u64)
        })();
        made.is_ok()
    }
    pub fn add_volume(&mut self, mount: &str, label: &str, fstype: &str, total: u64, avail: u64, ro: bool) {
        if self.vol.len() >= 4 {
            return;
        }
        let mut v = FsVolume::EMPTY;
        copy_str(&mut v.mount, mount.as_bytes());
        copy_str(&mut v.label, label.as_bytes());
        copy_str(&mut v.fstype, fstype.as_bytes());
        v.total = total;
        v.avail = avail;
        v.readonly = ro;
        self.vol.push(v);
    }
    pub fn add_proc(&mut self, pid: u32, ppid: u32, name: &str, threads: u32, mem: u64, cpu_x10: u32) {
        if self.proc_.len() >= MAX_PROCS {
            return;
        }
        let mut p = PsProc { pid, ppid, name: [0; 32], threads, handles: threads * 12, sockets: 0, mem, cpu_x10, io_read: 0, io_write: 0, gpu_x10: 0 };
        copy_str(&mut p.name, name.as_bytes());
        self.proc_.push(p);
    }
    /// Creates or replaces a file. The old contents stay until the new ones are complete.
    pub fn put_file(&mut self, path: &str, data: &[u8]) -> bool {
        let v = &mut self.vfs;
        let Ok(p) = normalize_absolute(path).and_then(|p| ops::resolve(v, &p, true)) else { return false };
        let mode = match v.stat(&p) {
            Ok(e) if e.kind == FileKind::Dir => return false,
            Ok(e) => e.mode,
            Err(_) => 0o644,
        };
        let new = format!("{}/.loos-save~", &p[..p.rfind('/').unwrap_or(0)]);
        let done = (|| {
            v.create_file(&new)?;
            for (i, part) in data.chunks(1 << 20).enumerate() {
                v.write(&new, (i as u64) << 20, part)?;
            }
            v.chmod(&new, mode)?;
            v.rename(&new, &p)
        })();
        if done.is_err() {
            let _ = v.remove(&new, false);
        }
        done.is_ok()
    }

    // ---- filesystem
    /// The entry of `p` as Files shows it: a link counts as what it points at (Wine's dosdevices/c:), a dangling one as itself.
    fn shown(&mut self, p: &str, e: Entry) -> FsEntry {
        let to = match e.kind {
            FileKind::Symlink => ops::resolve(&mut self.vfs, p, true).and_then(|t| self.vfs.stat(&t)).unwrap_or(e),
            _ => e,
        };
        let mut o = FsEntry::EMPTY;
        copy_str(&mut o.name, p.rsplit('/').next().filter(|n| !n.is_empty()).unwrap_or("/").as_bytes());
        o.is_dir = to.kind == FileKind::Dir;
        o.size = to.size;
        o.mtime = to.mtime as i64;
        o.attrs = if to.kind == FileKind::File && to.mode & 0o111 != 0 { FSA_EXEC } else { 0 };
        o
    }
    fn app_index(&self, a: &[u8]) -> Option<usize> {
        self.app.iter().position(|n| nul(n) == a)
    }

    // ---- persistence: plain text, local only
    pub fn save(&self) -> Vec<u8> {
        let mut o: Vec<u8> = Vec::new();
        let line = |o: &mut Vec<u8>, k: &[u8], v: &[u8]| {
            o.extend_from_slice(k);
            o.push(b'=');
            o.extend_from_slice(v);
            o.push(b'\n');
        };
        o.extend_from_slice(b"[config]\n");
        for (k, v) in &self.cfg {
            line(&mut o, nul(k), nul(v));
        }
        o.extend_from_slice(b"[firewall]\n");
        for r in &self.rule {
            line(&mut o, nul(&r.proc), if r.action == 1 { b"allow" } else { b"deny" });
        }
        o.extend_from_slice(b"[perms]\n");
        for i in 0..self.app.len() {
            let v = self.perm[i] as u32 | (self.decided[i] as u32) << 8;
            let mut b = [0u8; 12];
            let n = fmt_u32(&mut b, v);
            line(&mut o, nul(&self.app[i]), &b[..n]);
        }
        o
    }
    /// Returns the number of entries read.
    pub fn load(&mut self, text: &[u8]) -> i32 {
        let (mut sect, mut n) = (0, 0);
        for ln in text.split(|&c| c == b'\n') {
            if ln.is_empty() || ln[0] == b'#' {
                continue;
            }
            if ln[0] == b'[' {
                sect = if ln.starts_with(b"[config]") { 1 } else if ln.starts_with(b"[firewall]") { 2 } else if ln.starts_with(b"[perms]") { 3 } else { 0 };
                continue;
            }
            let Some(eq) = ln.iter().position(|&c| c == b'=') else { continue };
            if sect == 0 {
                continue;
            }
            let (k, v) = (&ln[..eq], &ln[eq + 1..]);
            match sect {
                1 => {
                    if self.set_cfg(k, v) {
                        n += 1;
                    }
                }
                2 => {
                    if self.rule_set(k, if v == b"allow" { 1 } else { 2 }) {
                        n += 1;
                    }
                }
                _ => {
                    if let Ok(ks) = core::str::from_utf8(k) {
                        self.add_app(ks);
                    }
                    if let Some(i) = self.app_index(k) {
                        let val = crate::backend::atoi(v) as u32;
                        self.perm[i] = (val & 0xff) as u8;
                        self.decided[i] = ((val >> 8) & 0xff) as u8;
                        if self.decided[i] == 0 {
                            self.decided[i] = self.perm[i];
                        }
                        n += 1;
                    }
                }
            }
        }
        n
    }
    fn rule_set(&mut self, proc_: &[u8], action: i32) -> bool {
        if let Some(i) = self.rule.iter().position(|r| nul(&r.proc) == proc_) {
            if action == 0 {
                self.rule.swap_remove(i);
            } else {
                self.rule[i].action = action;
            }
            return true;
        }
        if action == 0 {
            return true;
        }
        if self.rule.len() >= MAX_RULES {
            return false;
        }
        let mut r = FwRule::EMPTY;
        copy_str(&mut r.proc, proc_);
        r.action = action;
        self.rule.push(r);
        true
    }
}

fn fmt_u32(out: &mut [u8; 12], mut v: u32) -> usize {
    let mut tmp = [0u8; 10];
    let mut d = 0;
    if v == 0 {
        tmp[0] = b'0';
        d = 1;
    }
    while v != 0 {
        tmp[d] = b'0' + (v % 10) as u8;
        d += 1;
        v /= 10;
    }
    for i in 0..d {
        out[i] = tmp[d - 1 - i];
    }
    d
}

// ---------------------------------------------------------------- vtable entries
unsafe fn m<'a>(u: *mut c_void) -> &'a mut MemBackend {
    // SAFETY: `user` is the MemBackend that built the vtable (see `vtable`).
    unsafe { &mut *(u as *mut MemBackend) }
}
unsafe fn out_slice<'a, T>(p: *mut T, max: i32) -> &'a mut [T] {
    if p.is_null() || max <= 0 {
        &mut []
    } else {
        // SAFETY: the shell passes a buffer of `max` elements.
        unsafe { core::slice::from_raw_parts_mut(p, max as usize) }
    }
}

unsafe extern "C" fn net_query(u: *mut c_void, out: *mut NetConn, max: i32) -> i32 {
    let (m, o) = unsafe { (m(u), out_slice(out, max)) };
    let n = m.conn.len().min(o.len());
    o[..n].copy_from_slice(&m.conn[..n]);
    n as i32
}
unsafe extern "C" fn fw_list(u: *mut c_void, out: *mut FwRule, max: i32) -> i32 {
    let (m, o) = unsafe { (m(u), out_slice(out, max)) };
    let n = m.rule.len().min(o.len());
    o[..n].copy_from_slice(&m.rule[..n]);
    n as i32
}
unsafe extern "C" fn fw_set(u: *mut c_void, proc_: *const c_char, a: i32) -> bool {
    unsafe { m(u) }.rule_set(unsafe { c_bytes(proc_) }, a)
}
unsafe extern "C" fn fw_check(u: *mut c_void, proc_: *const c_char) -> i32 {
    let m = unsafe { m(u) };
    if m.hard_off() {
        return 2;
    }
    let p = unsafe { c_bytes(proc_) };
    m.rule.iter().find(|r| nul(&r.proc) == p).map_or(0, |r| r.action)
}
unsafe extern "C" fn hard_get(u: *mut c_void) -> bool {
    unsafe { m(u) }.hard_off()
}
unsafe extern "C" fn hard_set(u: *mut c_void, off: bool) {
    unsafe { m(u) }.set_cfg(b"net.hard_off", if off { b"1" } else { b"0" });
}
unsafe extern "C" fn perm_apps(u: *mut c_void, names: *mut u8, max: i32) -> i32 {
    let m = unsafe { m(u) };
    let n = m.app.len().min(max.max(0) as usize);
    for i in 0..n {
        // SAFETY: names holds `max` rows of 32 bytes.
        unsafe { core::ptr::copy_nonoverlapping(m.app[i].as_ptr(), names.add(i * 32), 32) };
    }
    n as i32
}
unsafe extern "C" fn perm_get(u: *mut c_void, app: *const c_char, r: i32) -> bool {
    let m = unsafe { m(u) };
    m.app_index(unsafe { c_bytes(app) }).map_or(false, |i| (0..RES_COUNT).contains(&r) && m.perm[i] >> r & 1 != 0)
}
unsafe extern "C" fn perm_set(u: *mut c_void, app: *const c_char, r: i32, ok: bool) -> bool {
    let m = unsafe { m(u) };
    let name = unsafe { c_bytes(app) };
    // A program that is asked about for the first time gets its place here.
    if (0..RES_COUNT).contains(&r) && m.app_index(name).is_none() {
        core::str::from_utf8(name).is_ok_and(|n| m.add_app(n));
    }
    let Some(i) = m.app_index(name) else { return false };
    if !(0..RES_COUNT).contains(&r) {
        return false;
    }
    if ok { m.perm[i] |= 1 << r } else { m.perm[i] &= !(1 << r) }
    m.decided[i] |= 1 << r;
    true
}
unsafe extern "C" fn perm_state(u: *mut c_void, app: *const c_char, r: i32) -> i32 {
    let m = unsafe { m(u) };
    match m.app_index(unsafe { c_bytes(app) }) {
        Some(i) if (0..RES_COUNT).contains(&r) && m.decided[i] >> r & 1 != 0 => {
            if m.perm[i] >> r & 1 != 0 { 1 } else { 2 }
        }
        _ => 0,
    }
}
unsafe extern "C" fn perm_reset(u: *mut c_void, app: *const c_char, r: i32) -> bool {
    let m = unsafe { m(u) };
    let Some(i) = m.app_index(unsafe { c_bytes(app) }) else { return false };
    if !(0..RES_COUNT).contains(&r) {
        return false;
    }
    m.perm[i] &= !(1 << r);
    m.decided[i] &= !(1 << r);
    true
}
/// A path from the shell with its links resolved; `follow` is about the last component. None when it is not a
/// valid absolute path or leads nowhere.
unsafe fn arg(m: &mut MemBackend, path: *const c_char, follow: bool) -> Option<String> {
    // SAFETY: NUL-terminated, per the vtable contract.
    let p = normalize_absolute(core::str::from_utf8(unsafe { c_bytes(path) }).ok()?).ok()?;
    ops::resolve(&mut m.vfs, &p, follow).ok()
}
unsafe extern "C" fn fs_list(u: *mut c_void, path: *const c_char, out: *mut c_void, max: i32) -> i32 {
    let m = unsafe { m(u) };
    let Some(p) = (unsafe { arg(m, path, true) }) else { return -1 };
    let Ok(list) = m.vfs.read_dir(&p) else { return -1 };
    let o = unsafe { out_slice(out as *mut FsEntry, max) };
    let n = list.len().min(o.len());
    for (o, e) in o.iter_mut().zip(list) {
        *o = m.shown(&format!("{}/{}", p.trim_end_matches('/'), e.name), e);
    }
    n as i32
}
unsafe extern "C" fn fs_stat(u: *mut c_void, path: *const c_char, out: *mut FsEntry) -> bool {
    let m = unsafe { m(u) };
    let (Some(p), Some(o)) = (unsafe { arg(m, path, false) }, unsafe { out.as_mut() }) else { return false };
    let Ok(e) = m.vfs.stat(&p) else { return false };
    *o = m.shown(&p, e);
    true
}
unsafe extern "C" fn fs_mkdir(u: *mut c_void, path: *const c_char) -> bool {
    let m = unsafe { m(u) };
    unsafe { arg(m, path, false) }.is_some_and(|p| m.vfs.mkdir(&p, 0o755).is_ok())
}
unsafe extern "C" fn fs_read(u: *mut c_void, path: *const c_char, out: *mut c_char, cap: usize) -> i64 {
    let m = unsafe { m(u) };
    let Some(p) = (unsafe { arg(m, path, true) }) else { return -1 };
    // SAFETY: caller provides `cap` bytes.
    let buf = if cap == 0 || out.is_null() { &mut [][..] } else { unsafe { core::slice::from_raw_parts_mut(out as *mut u8, cap) } };
    let Ok(n) = m.vfs.read(&p, 0, buf) else { return -1 };
    m.io_read += n as u64;
    n as i64
}
unsafe extern "C" fn fs_write(u: *mut c_void, path: *const c_char, data: *const c_char, len: usize) -> bool {
    let m = unsafe { m(u) };
    // SAFETY: caller provides `len` bytes.
    let d: &[u8] = if len == 0 || data.is_null() { &[] } else { unsafe { core::slice::from_raw_parts(data as *const u8, len) } };
    let ok = unsafe { arg(m, path, true) }.is_some_and(|p| m.put_file(&p, d));
    if ok {
        m.io_write += len as u64;
    }
    ok
}
unsafe extern "C" fn fs_remove(u: *mut c_void, path: *const c_char) -> bool {
    let m = unsafe { m(u) };
    let Some(p) = (unsafe { arg(m, path, false) }).filter(|p| p != "/") else { return false };
    // Others use the backend between two pieces of long work: only the tree is kept.
    let mut vfs = m.vfs.clone();
    ops::remove_tree_with(&mut vfs, &p, &mut crate::work::moved).is_ok()
}
/// Both names of a rename or copy; the new one must be free.
unsafe fn pair(m: &mut MemBackend, from: *const c_char, to: *const c_char) -> Option<(String, String)> {
    let (f, t) = unsafe { (arg(m, from, false)?, arg(m, to, false)?) };
    m.vfs.stat(&t).is_err().then_some((f, t))
}
unsafe extern "C" fn fs_rename(u: *mut c_void, from: *const c_char, to: *const c_char) -> bool {
    let m = unsafe { m(u) };
    let Some((f, t)) = (unsafe { pair(m, from, to) }) else { return false };
    let mut vfs = m.vfs.clone();
    ops::move_tree_with(&mut vfs, &f, &t, &mut crate::work::moved).is_ok()
}
unsafe extern "C" fn fs_copy(u: *mut c_void, from: *const c_char, to: *const c_char) -> bool {
    let m = unsafe { m(u) };
    let Some((f, t)) = (unsafe { pair(m, from, to) }) else { return false };
    let mut vfs = m.vfs.clone();
    let ok = ops::copy_tree_with(&mut vfs, &f, &t, &mut crate::work::moved).is_ok();
    if !ok {
        let _ = ops::remove_tree(&mut vfs, &t); // no half copies
    }
    ok
}
unsafe extern "C" fn fs_volumes(u: *mut c_void, out: *mut FsVolume, max: i32) -> i32 {
    let (m, o) = unsafe { (m(u), out_slice(out, max)) };
    let n = m.vol.len().min(o.len());
    for (o, v) in o.iter_mut().zip(&m.vol) {
        *o = *v;
        if let Some(s) = core::str::from_utf8(nul(&v.mount)).ok().and_then(|p| m.vfs.manager().space(p)) {
            (o.total, o.avail) = (s.total, s.free);
        }
    }
    n as i32
}
unsafe extern "C" fn ps_snapshot(u: *mut c_void, out: *mut PsProc, max: i32) -> i32 {
    let (m, o) = unsafe { (m(u), out_slice(out, max)) };
    let n = m.proc_.len().min(o.len());
    o[..n].copy_from_slice(&m.proc_[..n]);
    n as i32
}
unsafe extern "C" fn ps_kill(u: *mut c_void, pid: u32) -> bool {
    let m = unsafe { m(u) };
    if pid <= 4 {
        return false; // the system process tree is not killable from the UI
    }
    let Some(i) = m.proc_.iter().position(|p| p.pid == pid) else { return false };
    m.conn.retain(|c| c.pid != pid);
    m.proc_.swap_remove(i);
    for p in m.proc_.iter_mut().filter(|p| p.ppid == pid) {
        p.ppid = 0; // orphans re-parent to the root
    }
    true
}
unsafe extern "C" fn cfg_get(u: *mut c_void, key: *const c_char, out: *mut c_char, cap: usize) -> bool {
    let m = unsafe { m(u) };
    match m.get_cfg(unsafe { c_bytes(key) }) {
        Some(v) if cap > 0 => {
            let n = v.len().min(cap - 1);
            // SAFETY: caller provides `cap` bytes.
            unsafe {
                core::ptr::copy_nonoverlapping(v.as_ptr(), out as *mut u8, n);
                *out.add(n) = 0;
            }
            true
        }
        _ => false,
    }
}
unsafe extern "C" fn cfg_set(u: *mut c_void, key: *const c_char, val: *const c_char) -> bool {
    unsafe { m(u) }.set_cfg(unsafe { c_bytes(key) }, unsafe { c_bytes(val) })
}

unsafe extern "C" fn audio_get(u: *mut c_void, out: *mut AudioState) -> bool {
    match (unsafe { m(u) }.audio, unsafe { out.as_mut() }) {
        (Some(a), Some(o)) => {
            *o = a;
            true
        }
        _ => false,
    }
}
unsafe extern "C" fn audio_set(u: *mut c_void, volume: i32, muted: bool) -> bool {
    let me = unsafe { m(u) };
    let hook = me.audio_set_hook;
    match me.audio.as_mut() {
        Some(a) => {
            a.volume = volume;
            a.muted = muted;
            if let Some(f) = hook {
                // SAFETY: the kernel's setter, installed with the device.
                unsafe { f(volume, muted) };
            }
            true
        }
        None => false,
    }
}
unsafe extern "C" fn sound(u: *mut c_void, which: i32) {
    let me = unsafe { m(u) };
    if me.audio.is_none() || which != crate::backend::SOUND_VOLUME {
        return;
    }
    me.sounds += 1;
    if let Some(f) = me.chime_hook {
        // SAFETY: as above.
        unsafe { f() };
    }
}
unsafe extern "C" fn media_get(u: *mut c_void, out: *mut crate::backend::MediaState) -> bool {
    match (unsafe { m(u) }.media, unsafe { out.as_mut() }) {
        (Some(s), Some(o)) => {
            *o = s;
            true
        }
        _ => false,
    }
}
/// A stand-in player: play/pause flips, stop pauses at 0, next/previous restart the track.
unsafe extern "C" fn media_cmd(u: *mut c_void, cmd: i32) -> bool {
    let me = unsafe { m(u) };
    me.media_last_cmd = cmd;
    let Some(s) = me.media.as_mut() else { return false };
    match cmd {
        crate::backend::MEDIA_PLAY_PAUSE => s.playing = !s.playing,
        crate::backend::MEDIA_STOP => { s.playing = false; s.pos_s = 0; }
        _ => s.pos_s = 0,
    }
    true
}
unsafe extern "C" fn power_get(u: *mut c_void, out: *mut PowerState) -> bool {
    match (unsafe { m(u) }.power, unsafe { out.as_mut() }) {
        (Some(p), Some(o)) => {
            *o = p;
            true
        }
        _ => false,
    }
}
/// Makes a link, replacing a file or link of that name.
unsafe extern "C" fn fs_symlink(u: *mut c_void, target: *const c_char, path: *const c_char) -> bool {
    let m = unsafe { m(u) };
    let (Ok(t), Some(p)) = (core::str::from_utf8(unsafe { c_bytes(target) }), unsafe { arg(m, path, false) }) else { return false };
    if m.vfs.stat(&p).is_ok_and(|e| e.kind != FileKind::Dir) {
        let _ = m.vfs.remove(&p, false);
    }
    m.vfs.symlink(t, &p).is_ok()
}
unsafe extern "C" fn fs_set_exec(u: *mut c_void, path: *const c_char, on: bool) -> bool {
    let m = unsafe { m(u) };
    let Some(p) = (unsafe { arg(m, path, true) }) else { return false };
    let Some(e) = m.vfs.stat(&p).ok().filter(|e| e.kind == FileKind::File) else { return false };
    // like `chmod +x`: everyone who may read it may run it
    let mode = if on { e.mode | (e.mode & 0o444) >> 2 } else { e.mode & !0o111 };
    m.vfs.chmod(&p, mode).is_ok()
}

/// File operations through the calls Files makes, for boot tests, separated by commas: `write:PATH:TEXT`, `mkdir:PATH`,
/// `rm:PATH`, `mv:PATH:PATH`, `cp:PATH:PATH`, `cat:PATH`; and what the Store does: `install:PACKAGE` (Ubuntu),
/// `remove:PACKAGE`, and `app:PACKAGE`, which prints its launcher when it is installed and listed in Start.
/// Each result goes to `log`.
pub fn file_script(be: &ShellBackend, script: &str, log: &mut dyn FnMut(&str)) {
    let c = |s: &str| alloc::ffi::CString::new(s).unwrap_or_default();
    for op in script.split(',').filter(|o| !o.is_empty()) {
        let mut f = op.splitn(3, ':');
        let (what, a, b) = (f.next().unwrap_or(""), f.next().unwrap_or(""), f.next().unwrap_or(""));
        let (ca, cb) = (c(a), c(b));
        let mut text = alloc::vec![0u8; 256];
        let mut len = 0;
        let mut said = String::new();
        let store = || crate::pkgd::Pkgd::new((be as *const ShellBackend).cast());
        let ok = match what {
            "install" | "remove" => {
                let r = if what == "install" { store().install(a, crate::pkgd::now_unix()) } else { store().remove(a) };
                let ok = r.is_ok();
                said = r.unwrap_or_else(|e| e);
                ok
            }
            "app" => {
                said = store().launch(a).unwrap_or_default();
                // SAFETY: the running desktop's Start list, only read; the shell is single-threaded.
                let inv = unsafe { &(*crate::desktop::desktop_instance()).inv };
                let n = (inv.n.max(0) as usize).min(inv.item.len());
                !said.is_empty() && inv.item[..n].iter().any(|i| nul(&i.target) == said.as_bytes())
            }
            "write" => be.fs_write(ca.as_ptr(), cb.as_ptr(), b.len()),
            "mkdir" => be.fs_mkdir(ca.as_ptr()),
            "rm" => be.fs_remove(ca.as_ptr()),
            "mv" => be.fs_rename(ca.as_ptr(), cb.as_ptr()),
            "cp" => be.fs_copy(ca.as_ptr(), cb.as_ptr()),
            "cat" => {
                len = be.fs_read(ca.as_ptr(), text.as_mut_ptr().cast(), text.len());
                len >= 0
            }
            _ => false,
        };
        if len > 0 {
            said = String::from_utf8_lossy(&text[..len as usize]).into_owned();
        }
        log(&format!("files: {op} = {} {}\n", if ok { "ok" } else { "no" }, said.trim_end()));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::boxed::Box;

    fn setup() -> (Box<MemBackend>, ShellBackend) {
        let mut m = Box::new(MemBackend::new());
        let be = m.vtable();
        (m, be)
    }

    #[test]
    fn files_round_trip_and_rename_follow_contents() {
        let (mut m, be) = setup();
        m.add_node("/d", true, 0, 1, 0);
        assert!(be.fs_write(c"/d/a.txt".as_ptr(), b"hello".as_ptr() as *const c_char, 5));
        assert!(be.fs_rename(c"/d/a.txt".as_ptr(), c"/d/b.txt".as_ptr()));
        let mut buf = [0u8; 16];
        assert_eq!(be.fs_read(c"/d/b.txt".as_ptr(), buf.as_mut_ptr() as *mut c_char, 16), 5);
        assert_eq!(&buf[..5], b"hello");
        assert_eq!(be.fs_read(c"/d/a.txt".as_ptr(), buf.as_mut_ptr() as *mut c_char, 16), -1);
        assert!(!be.fs_write(c"/nope/x".as_ptr(), b"x".as_ptr() as *const c_char, 1));
    }

    #[test]
    fn a_long_path_is_never_cut_to_another_file() {
        let (mut m, be) = setup();
        let dir = format!("/{}", "d".repeat(150));
        m.add_node(&dir, true, 0, 1, 0);
        let (short, long) = (format!("{dir}/12345678\0"), format!("{dir}/12345678-and-more\0"));
        assert!(m.put_file(short.trim_end_matches('\0'), b"keep"));
        assert!(!be.fs_remove(long.as_ptr() as *const c_char));
        assert!(be.fs_write(long.as_ptr() as *const c_char, b"new".as_ptr() as *const c_char, 3));
        let mut buf = [0u8; 8];
        assert_eq!(be.fs_read(short.as_ptr() as *const c_char, buf.as_mut_ptr() as *mut c_char, 8), 4);
        assert_eq!(&buf[..4], b"keep");
        assert!(!be.fs_mkdir(c"relative".as_ptr()));
    }

    #[test]
    fn links_modes_and_copies() {
        let (mut m, be) = setup();
        m.add_node("/bin/tool", false, 4, 1, 0);
        assert!(be.fs_symlink(c"tool".as_ptr(), c"/bin/alias".as_ptr()) && be.fs_symlink(c"/nowhere".as_ptr(), c"/bin/dead".as_ptr()));
        assert!(be.fs_set_exec(c"/bin/alias".as_ptr(), true));
        let mut st = FsEntry::EMPTY;
        assert!(be.fs_stat(c"/bin/tool".as_ptr(), &mut st) && st.attrs == FSA_EXEC && st.size == 4);
        assert!(be.fs_copy(c"/bin".as_ptr(), c"/bin2".as_ptr()) && !be.fs_copy(c"/bin".as_ptr(), c"/bin/in".as_ptr()));
        assert!(be.fs_remove(c"/bin/alias".as_ptr()) && be.fs_stat(c"/bin/tool".as_ptr(), &mut st), "the link goes, not its target");
        let mut ents = [FsEntry::EMPTY; 8];
        assert_eq!(be.fs_list(c"/bin2".as_ptr(), ents.as_mut_ptr() as *mut c_void, 8), 3, "a dangling link is listed, so it can be deleted");
        assert!(!be.fs_remove(c"/".as_ptr()));
    }

    #[test]
    fn config_perm_and_save_load() {
        let (mut m, be) = setup();
        be.cfg_set(b"ui.base\0", b"nord\0");
        m.add_app("calc.exe");
        assert!(be.perm_set(b"calc.exe\0", 2, true));
        assert_eq!(be.perm_state_get(b"calc.exe\0", 2), 1);
        let text = m.save();
        let (mut m2, be2) = setup();
        assert!(m2.load(&text) >= 2);
        let mut v = [0u8; 16];
        assert!(be2.cfg_get(b"ui.base\0", &mut v));
        assert_eq!(nul(&v), b"nord");
        assert_eq!(be2.perm_state_get(b"calc.exe\0", 2), 1);
    }

    #[test]
    fn kill_protects_system_and_reparents() {
        let (mut m, be) = setup();
        m.add_proc(1, 0, "system", 1, 1, 0);
        m.add_proc(9, 1, "a", 1, 1, 0);
        m.add_proc(10, 9, "b", 1, 1, 0);
        assert!(!be.ps_kill(1));
        assert!(be.ps_kill(9));
        let mut p = [PsProc { pid: 0, ppid: 0, name: [0; 32], threads: 0, handles: 0, sockets: 0, mem: 0, cpu_x10: 0, io_read: 0, io_write: 0, gpu_x10: 0 }; 4];
        assert_eq!(be.ps_snapshot(p.as_mut_ptr(), 4), 2);
        assert_eq!(p.iter().find(|x| x.pid == 10).unwrap().ppid, 0);
    }
}
