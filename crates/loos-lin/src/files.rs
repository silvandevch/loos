//! What Linux adds to a plain file tree: names that follow open files through renames and unlinks, hard links, times,
//! FIFOs, `inotify`, and the folders that exist only in the system (`/proc`, `/dev/pts`).

use super::*;

pub(super) const IN_MODIFY: u32 = 2;
pub(super) const IN_ATTRIB: u32 = 4;
pub(super) const IN_CLOSE_WRITE: u32 = 8;
const IN_CLOSE_NOWRITE: u32 = 0x10;
const IN_OPEN: u32 = 0x20;
const IN_MOVED_FROM: u32 = 0x40;
const IN_MOVED_TO: u32 = 0x80;
pub(super) const IN_CREATE: u32 = 0x100;
const IN_DELETE: u32 = 0x200;
const IN_DELETE_SELF: u32 = 0x400;
const IN_MOVE_SELF: u32 = 0x800;
const IN_IGNORED: u32 = 0x8000;
const IN_ISDIR: u32 = 0x4000_0000;

/// An inotify descriptor.
#[derive(Default)]
pub(super) struct Notify {
    watches: Vec<(i32, String, u32)>,
    next: i32,
    /// `struct inotify_event`s not read yet.
    pub(super) events: VecDeque<Vec<u8>>,
    pub(super) gen: u64,
    pub(super) open: bool,
}

fn split(path: &str) -> (&str, &str) {
    let (dir, name) = path.rsplit_once('/').unwrap_or(("", path));
    (if dir.is_empty() { "/" } else { dir }, name)
}

impl<F: LinFs> LinSystem<F> {
    // ---------------------------------------------------------------- inotify

    /// Tells watchers of `path` and of its folder what happened to it.
    pub(super) fn notify(&mut self, path: &str, what: u32) {
        self.notify_as(path, what, 0);
    }

    fn notify_as(&mut self, path: &str, what: u32, cookie: u32) {
        let mut woken = Vec::new();
        for (i, n) in self.notifies.iter_mut().enumerate().filter(|(_, n)| !n.watches.is_empty()) {
            let (dir, name) = split(path);
            for (wd, at, mask) in &n.watches {
                let name = if at == dir { name } else if at == path { "" } else { continue };
                let selfish = what & (IN_DELETE_SELF | IN_MOVE_SELF) != 0;
                if mask & what & 0xfff == 0 || selfish != name.is_empty() && what & (IN_CREATE | IN_DELETE | IN_MOVED_FROM | IN_MOVED_TO | IN_DELETE_SELF | IN_MOVE_SELF) != 0 {
                    continue;
                }
                let len = if name.is_empty() { 0 } else { (name.len() + 1).next_multiple_of(16) };
                let mut e = vec![0u8; 16 + len];
                for (k, v) in [*wd as u32, what, cookie, len as u32].iter().enumerate() {
                    e[k * 4..k * 4 + 4].copy_from_slice(&v.to_le_bytes());
                }
                e[16..16 + name.len()].copy_from_slice(name.as_bytes());
                if n.events.back() != Some(&e) && n.events.len() < 16384 {
                    n.events.push_back(e);
                    n.gen += 1;
                    woken.push(i);
                }
            }
        }
        for i in woken {
            self.wake_on(Wait::Notify(i));
        }
    }

    pub(super) fn opened(&mut self, path: &str) {
        if !self.notifies.is_empty() {
            self.notify(path, IN_OPEN);
        }
    }
    pub(super) fn closed(&mut self, path: &str, flags: u32) {
        if !self.notifies.is_empty() {
            self.notify(path, if flags & 3 != 0 { IN_CLOSE_WRITE } else { IN_CLOSE_NOWRITE });
        }
    }

    pub(super) fn sys_inotify(&mut self, p: &mut Process, nr: u64, a: [u64; 6]) -> Result<Sys, i64> {
        if matches!(nr, 253 | 294) {
            let flags = if nr == 294 { a[0] } else { 0 };
            let i = self.notifies.iter().position(|n| !n.open).unwrap_or(self.notifies.len());
            if i == self.notifies.len() {
                self.notifies.push(Notify::default());
            }
            self.notifies[i] = Notify { open: true, next: 1, ..Notify::default() };
            let f = self.new_fd(FKind::Notify(i), if flags & 0o4000 != 0 { 0o4000 } else { 0 });
            let fd = self.alloc_fd(p, 0)?;
            p.fds.insert(fd, FdEnt { file: f, cloexec: flags & 0o2000000 != 0 });
            return Ok(Sys::Ret(i64::from(fd)));
        }
        let FKind::Notify(i) = self.fd(p, a[0] as i32)?.borrow().kind else { return err(EINVAL) };
        if nr == 254 {
            let path = p.mem.read_cstr(a[1], 4096)?;
            let abs = self.path_for(p, AT_FDCWD, &path, a[2] & 0x200_0000 == 0)?;
            let st = self.stat_abs(p, &abs)?;
            if a[2] & 0x100_0000 != 0 && st.kind != Kind::Dir {
                return err(ENOTDIR);
            }
            let n = &mut self.notifies[i];
            if let Some(w) = n.watches.iter_mut().find(|w| w.1 == abs) {
                w.2 = if a[2] & 0x2000_0000 != 0 { w.2 | a[2] as u32 } else { a[2] as u32 };
                return Ok(Sys::Ret(i64::from(w.0)));
            }
            let wd = n.next;
            n.next += 1;
            n.watches.push((wd, abs, a[2] as u32));
            return Ok(Sys::Ret(i64::from(wd)));
        }
        let n = &mut self.notifies[i];
        let at = n.watches.iter().position(|w| w.0 == a[1] as i32).ok_or(EINVAL)?;
        n.watches.remove(at);
        let mut e = vec![0u8; 16];
        e[0..4].copy_from_slice(&(a[1] as u32).to_le_bytes());
        e[4..8].copy_from_slice(&IN_IGNORED.to_le_bytes());
        n.events.push_back(e);
        self.wake_on(Wait::Notify(i));
        Ok(Sys::Ret(0))
    }

    /// Whole events that fit into `max` bytes; None: nothing there.
    pub(super) fn notify_read(&mut self, i: usize, max: usize) -> Result<Option<Vec<u8>>, i64> {
        let n = &mut self.notifies[i];
        let Some(first) = n.events.front() else { return Ok(None) };
        if first.len() > max {
            return err(EINVAL);
        }
        let mut out = Vec::new();
        while n.events.front().is_some_and(|e| out.len() + e.len() <= max) {
            out.extend(n.events.pop_front().unwrap());
        }
        n.gen += 1;
        Ok(Some(out))
    }

    // ---------------------------------------------------------------- names

    /// Everything that knows the file or folder `from` by name now knows it as `to`.
    fn retarget(&mut self, p: &mut Process, from: &str, to: &str) {
        let below = format!("{from}/");
        let moved = |s: &str| if s == from { Some(to.to_string()) } else { s.strip_prefix(&below).map(|r| format!("{to}/{r}")) };
        for q in self.procs.values_mut().chain(core::iter::once(p)) {
            for f in q.fds.values() {
                if let FKind::Reg(s) | FKind::Dir(s) = &mut f.file.borrow_mut().kind {
                    if let Some(n) = moved(s) {
                        *s = n;
                    }
                }
            }
            for m in &mut q.fmaps {
                if let Some(n) = moved(&m.2) {
                    m.2 = n;
                }
            }
            q.mem.rename_file(&moved);
            if let Some(n) = moved(&q.cwd) {
                q.cwd = n;
            }
        }
        fn rekey<V>(m: &mut BTreeMap<String, V>, moved: &impl Fn(&str) -> Option<String>) {
            let hits: Vec<String> = m.keys().filter(|k| moved(k).is_some()).cloned().collect();
            for k in hits {
                let v = m.remove(&k).unwrap();
                m.insert(moved(&k).unwrap(), v);
            }
        }
        rekey(&mut self.page_cache, &moved);
        for (path, b) in self.page_cache.iter().filter(|(k, _)| *k == to || k.strip_prefix(to).is_some_and(|r| r.starts_with('/'))) {
            b.borrow_mut().renamed(path);
        }
        rekey(&mut self.seals, &moved);
        rekey(&mut self.unlinked_open, &moved);
        rekey(&mut self.fifos, &moved);
        rekey(&mut self.links, &moved);
        for v in self.links.values_mut() {
            if let Some(n) = moved(v) {
                *v = n;
            }
        }
        let hits: Vec<String> = self.cache_writable.iter().filter(|k| moved(k).is_some()).cloned().collect();
        for k in hits {
            self.cache_writable.remove(&k);
            self.cache_writable.insert(moved(&k).unwrap());
        }
    }

    fn in_use(&self, p: &Process, path: &str) -> bool {
        self.page_cache.contains_key(path) || self.procs.values().chain(core::iter::once(p)).any(|q| q.fds.values().any(|e| matches!(&e.file.borrow().kind, FKind::Reg(x) if x == path)))
    }

    /// `renameat2`: flags NOREPLACE 1, EXCHANGE 2.
    pub(super) fn rename(&mut self, p: &mut Process, from: &str, to: &str, flags: u64) -> Result<(), i64> {
        if flags & !3 != 0 || flags == 3 {
            return err(EINVAL);
        }
        if let Some(i) = self.fifos.remove(from) {
            self.fifos.insert(to.into(), i);
            return Ok(());
        }
        let st = self.fs.lstat(from)?;
        let there = self.fs.lstat(to).is_ok();
        if flags & 1 != 0 && there {
            return err(EEXIST);
        }
        if from == to {
            return Ok(());
        }
        if flags & 2 != 0 {
            if !there {
                return err(ENOENT);
            }
            let spare = format!("{to}.loos-swap-{}", self.next_id);
            for (a, b) in [(to, spare.as_str()), (from, to), (spare.as_str(), from)] {
                self.fs.rename(a, b)?;
                self.retarget(p, a, b);
            }
        } else {
            if there && self.in_use(p, to) {
                self.unlink(p, to)?; // whoever has the old file open keeps it
            }
            self.fs.rename(from, to)?;
            self.cache_invalidate(to);
            self.links.remove(to);
            self.retarget(p, from, to);
        }
        let dir = if st.kind == Kind::Dir { IN_ISDIR } else { 0 };
        self.next_id = self.next_id.wrapping_add(1);
        let cookie = self.next_id;
        self.notify_as(from, IN_MOVED_FROM | dir, cookie);
        self.notify_as(to, IN_MOVED_TO | dir, cookie);
        self.notify_as(from, IN_MOVE_SELF | dir, 0);
        Ok(())
    }

    /// A file that is open but has no name (`O_TMPFILE`) gets one: it is the same file afterwards, for whoever has it open.
    pub(super) fn give_name(&mut self, p: &mut Process, hidden: &str, to: &str) -> Result<(), i64> {
        if self.fs.lstat(to).is_ok() {
            return err(EEXIST);
        }
        self.fs.rename(hidden, to)?;
        self.unlinked_open.remove(hidden);
        self.retarget(p, hidden, to);
        self.notify(to, IN_CREATE);
        Ok(())
    }

    pub(super) fn link(&mut self, from: &str, to: &str) -> Result<(), i64> {
        // What is mapped and newer than the file goes into it first: the link may be a copy.
        if let Some(b) = self.page_cache.get(from) {
            let b = b.clone();
            self.write_back(from, &b, 0, u64::MAX);
        }
        self.fs.link(from, to)?;
        let first = self.links.get(from).cloned().unwrap_or_else(|| from.into());
        self.links.insert(to.into(), first);
        self.notify(to, IN_CREATE);
        Ok(())
    }

    /// Hard links in a file system that copies instead: `path` and its other name show the same inode.
    pub(super) fn linked_stat(&mut self, path: &str, mut st: Stat) -> Stat {
        if self.links.is_empty() || st.kind != Kind::File {
            return st;
        }
        let first = self.links.get(path).cloned().unwrap_or_else(|| path.into());
        let names = self.links.values().filter(|v| **v == first).count() as u64;
        if names > 0 {
            st.nlink = names + 1;
            st.ino = self.fs.lstat(&first).map_or(st.ino, |s| s.ino);
        }
        st
    }

    /// `unlink`/`rmdir`, with everything that hangs on the name.
    pub(super) fn remove_name(&mut self, p: &mut Process, abs: &str, dir: bool) -> Result<(), i64> {
        if dir {
            self.fs.remove(abs, true)?;
            self.notify(abs, IN_DELETE | IN_ISDIR);
            self.notify(abs, IN_DELETE_SELF | IN_ISDIR);
            return Ok(());
        }
        if self.fifos.remove(abs).is_some() {
            self.notify(abs, IN_DELETE);
            return Ok(());
        }
        // The first name of a linked file goes: the file lives on under the other one, with whoever has it open or
        // mapped (sem_open and lock files create, link into place, then unlink).
        if let Some(other) = self.links.iter().find(|(_, v)| *v == abs).map(|(k, _)| k.clone()) {
            self.links.remove(&other);
            for v in self.links.values_mut().filter(|v| *v == abs) {
                *v = other.clone();
            }
            if !self.in_use(p, &other) {
                self.fs.rename(abs, &other)?;
                self.retarget(p, abs, &other);
                self.notify(abs, IN_DELETE);
                return Ok(());
            }
        }
        self.links.remove(abs);
        self.unlink(p, abs)?;
        self.cache_invalidate(abs);
        self.notify(abs, IN_DELETE);
        self.notify(abs, IN_DELETE_SELF);
        Ok(())
    }

    /// `utimensat`, `utimes`, `utime`: only the modification time is kept, in seconds.
    pub(super) fn sys_utimes(&mut self, p: &mut Process, nr: u64, a: [u64; 6]) -> Result<Sys, i64> {
        let (dirfd, name, times, flags) = match nr {
            280 => (a[0] as i32, a[1], a[2], a[3]),
            261 => (a[0] as i32, a[1], a[2], 0),
            _ => (AT_FDCWD, a[0], a[1], 0),
        };
        let abs = if name == 0 {
            match &self.fd(p, dirfd)?.borrow().kind {
                FKind::Reg(x) | FKind::Dir(x) => x.clone(),
                _ => return Ok(Sys::Ret(0)),
            }
        } else {
            let path = p.mem.read_cstr(name, 4096)?;
            self.path_for(p, dirfd, &path, flags & 0x100 == 0)?
        };
        self.stat_abs(p, &abs)?;
        let now = (self.epoch_base_s + self.now_ns / 1_000_000_000) as i64;
        let mtime = match (times, nr) {
            (0, _) => now,
            (t, 132) => p.mem.read_u64(t + 8)? as i64,
            (t, 280) => match p.mem.read_u64(t + 24)? {
                0x3fff_ffff => now,                    // UTIME_NOW
                0x3fff_fffe => return Ok(Sys::Ret(0)), // UTIME_OMIT
                _ => p.mem.read_u64(t + 16)? as i64,
            },
            (t, _) => p.mem.read_u64(t + 16)? as i64,
        };
        match self.fs.set_mtime(&abs, mtime) {
            Ok(()) | Err(ENOSYS) => {}
            Err(e) => return err(e),
        }
        self.notify(&abs, IN_ATTRIB);
        Ok(Sys::Ret(0))
    }

    // ---------------------------------------------------------------- FIFOs

    pub(super) fn sys_mknod(&mut self, p: &mut Process, nr: u64, a: [u64; 6]) -> Result<Sys, i64> {
        let (dirfd, name, mode) = if nr == 133 { (AT_FDCWD, a[0], a[1]) } else { (a[0] as i32, a[1], a[2]) };
        let path = p.mem.read_cstr(name, 4096)?;
        let abs = self.path_for(p, dirfd, &path, false)?;
        if self.stat_abs(p, &abs).is_ok() {
            return err(EEXIST);
        }
        match mode & 0o170000 {
            0 | 0o100000 => self.fs.create(&abs, mode as u32 & 0o7777 & !p.umask)?,
            0o010000 => {
                self.fs.lstat(split(&abs).0)?;
                self.pipes.push(Pipe::new());
                self.fifos.insert(abs.clone(), (self.pipes.len() - 1, mode as u32 & 0o777 & !p.umask));
            }
            _ => return err(EPERM),
        }
        self.notify(&abs, IN_CREATE);
        Ok(Sys::Ret(0))
    }

    /// Of pipe `i`, whose one side is `f`: how many have the other side open, and how often it was opened.
    pub(super) fn other_side(&self, f: &FileRef, i: usize) -> (usize, u64) {
        let q = &self.pipes[i];
        if matches!(f.borrow().kind, FKind::PipeR(_)) { (q.writers, q.opened.1) } else { (q.readers, q.opened.0) }
    }
    /// `tid` no longer waits for the other side of a FIFO.
    pub(super) fn drop_fifo_open(&mut self, tid: Pid) {
        if let Some((f, ..)) = self.fifo_opens.remove(&tid) {
            self.release(f);
        }
    }

    /// Opens one side of a FIFO, pipe `i`. [`Self::open_fd`] waits for the other.
    pub(super) fn open_fifo(&mut self, i: usize, flags: u32) -> Result<FileRef, i64> {
        match flags & 3 {
            0 => Ok(self.new_fd(FKind::PipeR(i), flags)),
            1 if flags & 0o4000 != 0 && self.pipes[i].readers == 0 => err(6), // ENXIO
            1 => Ok(self.new_fd(FKind::PipeW(i), flags)),
            _ => {
                self.pipes[i].opened.0 += 1;
                self.pipes[i].readers += 1; // both ends in one descriptor: it never sees end of file
                Ok(self.new_fd(FKind::PipeW(i), flags))
            }
        }
    }

    // ---------------------------------------------------------------- folders of the system

    /// The contents of a folder that no file system has: (name, inode, `d_type`).
    pub(super) fn virtual_dir(&mut self, p: &Process, path: &str) -> Option<Vec<(String, u64, u8)>> {
        let list = |names: &[&str], ty: u8| names.iter().enumerate().map(|(i, n)| (n.to_string(), 0x2_0000 + i as u64, ty)).collect::<Vec<_>>();
        if let Some(entries) = self.gpu_dir(path) {
            return Some(entries.iter().enumerate().map(|(i, (n, ty))| (n.to_string(), 0x5_0000 + i as u64, *ty)).collect());
        }
        match path {
            "/dev/pts" => {
                let mut v: Vec<_> = self.pts().into_iter().map(|i| (i.to_string(), 0x3_0000 + i as u64, 2)).collect();
                v.push(("ptmx".into(), 0x3_0000, 2));
                return Some(v);
            }
            "/dev" => {
                let mut v = list(&["null", "zero", "full", "random", "urandom", "tty", "console", "ptmx", "ntsync"], 2);
                v.extend(list(if self.has_sound() { &["pts", "dri", "shm", "snd"] } else { &["pts", "dri", "shm"] }, 4));
                v.extend(list(&["fd", "stdin", "stdout", "stderr"], 10));
                return Some(v);
            }
            "/dev/snd" if self.has_sound() => return Some(list(&["controlC0", "pcmC0D0p"], 2)),
            "/dev/dri" => return Some(list(&["card0", "renderD128"], 2)),
            "/proc" => {
                let mut v = list(&["cpuinfo", "meminfo", "stat", "uptime", "loadavg", "version", "filesystems", "cmdline"], 8);
                v.extend(list(&["sys", "net"], 4));
                v.extend(list(&["self", "thread-self", "mounts"], 10));
                let pids = self.procs.values().filter(|q| self.sees(p, q)).map(|q| self.pid_for(p, q.pid)).chain(core::iter::once(p.local_pid)).collect::<alloc::collections::BTreeSet<_>>();
                v.extend(pids.into_iter().map(|q| (q.to_string(), u64::from(q), 4)));
                return Some(v);
            }
            "/sys/devices/system/cpu" => {
                let mut v = list(&["online", "possible", "present"], 8);
                v.extend((0..self.cpus.max(1)).map(|c| (format!("cpu{c}"), 0x4_0000 + u64::from(c), 4)));
                return Some(v);
            }
            "/sys" => return Some(list(&["block", "bus", "class", "dev", "devices", "fs", "kernel", "module"], 4)),
            "/sys/block" | "/sys/kernel" | "/sys/module" => return Some(Vec::new()),
            "/sys/bus" | "/sys/class" | "/sys/dev" | "/sys/fs" | "/sys/devices" => return Some(Vec::new()),
            _ => {}
        }
        let (q, rest) = self.proc_of(p, path)?;
        let files = ["cmdline", "comm", "status", "stat", "statm", "maps", "smaps", "limits", "mounts", "mountinfo", "cgroup", "environ", "auxv", "io", "oom_score_adj", "uid_map", "gid_map"];
        match rest {
            "" => {
                let mut v = list(&files, 8);
                v.extend(list(&["fd", "fdinfo", "task", "ns"], 4));
                v.extend(list(&["exe", "cwd", "root"], 10));
                Some(v)
            }
            "fd" => Some(q.fds.keys().map(|n| (n.to_string(), 0x1_0000 + *n as u64, 10)).collect()),
            "fdinfo" => Some(q.fds.keys().map(|n| (n.to_string(), 0x1_0000 + *n as u64, 8)).collect()),
            "ns" => Some(list(&["mnt", "user", "pid", "ipc", "uts", "net"], 10)),
            "task" => Some(q.threads.iter().map(|t| (t.to_string(), u64::from(*t), 4)).collect()),
            _ => {
                let tid: Pid = rest.strip_prefix("task/")?.parse().ok()?;
                q.threads.contains(&tid).then(|| list(&["comm", "stat", "status"], 8))
            }
        }
    }
}
