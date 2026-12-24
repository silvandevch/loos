//! File locks (`flock`, `fcntl`) and System V shared memory and semaphores.

use super::*;

/// Who holds a lock: `flock` locks belong to an open file, record locks to a process.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Holder {
    File(usize),
    Process(Pid),
}

pub(super) struct Lock {
    path: String,
    holder: Holder,
    exclusive: bool,
    start: u64,
    /// Exclusive end.
    end: u64,
}

pub(super) struct Shm {
    pub(super) key: i32,
    pub(super) buf: SharedBuf,
    size: u64,
    attached: usize,
    removed: bool,
    uid: u32,
    /// The namespace it is in.
    ns: u32,
}

pub(super) struct SemSet {
    key: i32,
    vals: Vec<u16>,
    removed: bool,
    ns: u32,
}

impl<F: LinFs> LinSystem<F> {
    fn conflict(&self, path: &str, holder: Holder, exclusive: bool, start: u64, end: u64) -> Option<&Lock> {
        // The two kinds do not see each other, as on Linux.
        let same = |h: &Holder| matches!((h, &holder), (Holder::File(_), Holder::File(_)) | (Holder::Process(_), Holder::Process(_)));
        self.locks.iter().find(|l| l.path == path && same(&l.holder) && l.holder != holder && (l.exclusive || exclusive) && l.start < end && l.end > start)
    }

    /// Replaces what `holder` has in the range (`lock` None: unlocks it).
    fn set_lock(&mut self, path: &str, holder: Holder, start: u64, end: u64, lock: Option<bool>) {
        let mut keep = Vec::new();
        for l in core::mem::take(&mut self.locks) {
            if l.path != path || l.holder != holder || l.end <= start || l.start >= end {
                keep.push(l);
                continue;
            }
            if l.start < start {
                keep.push(Lock { path: path.into(), end: start, ..l });
            }
            if l.end > end {
                keep.push(Lock { path: path.into(), start: end, ..l });
            }
        }
        if let Some(exclusive) = lock {
            keep.push(Lock { path: path.into(), holder, exclusive, start, end });
        }
        self.locks = keep;
        self.wake_on(Wait::Lock);
    }

    fn lock_path(&self, p: &Process, fd: u64) -> Result<(String, FileRef), i64> {
        let f = self.fd(p, fd as i32)?;
        let path = Self::fd_link(&f);
        Ok((path, f))
    }

    pub(super) fn sys_flock(&mut self, p: &Process, tid: Pid, nr: u64, a: [u64; 6]) -> Result<Sys, i64> {
        let (path, f) = self.lock_path(p, a[0])?;
        let holder = Holder::File(Rc::as_ptr(&f) as usize);
        let lock = match a[1] & !4 {
            1 => Some(false),
            2 => Some(true),
            8 => None,
            _ => return err(EINVAL),
        };
        if let Some(exclusive) = lock {
            if self.conflict(&path, holder, exclusive, 0, u64::MAX).is_some() {
                return if a[1] & 4 != 0 { err(EAGAIN) } else { Ok(self.block(tid, Wait::Lock, nr, a, None, true)) };
            }
        }
        self.set_lock(&path, holder, 0, u64::MAX, lock);
        Ok(Sys::Ret(0))
    }

    /// `F_GETLK` 5, `F_SETLK` 6, `F_SETLKW` 7, and the open-file variants 36..38. `struct flock { i16 type, whence; i64 start,
    /// len; i32 pid }`.
    pub(super) fn sys_record_lock(&mut self, p: &mut Process, tid: Pid, nr: u64, a: [u64; 6]) -> Result<Sys, i64> {
        let (path, f) = self.lock_path(p, a[0])?;
        let kind = p.mem.read_u32(a[2])?;
        let (ty, whence) = (kind & 0xffff, kind >> 16);
        let (start, len) = (p.mem.read_u64(a[2] + 8)? as i64, p.mem.read_u64(a[2] + 16)? as i64);
        let base = match whence {
            0 => 0,
            1 => f.borrow().off as i64,
            2 => self.fs.lstat(&path).map_or(0, |s| s.size) as i64,
            _ => return err(EINVAL),
        };
        let at = base.checked_add(start).ok_or(EINVAL)?;
        let (from, to) = match len {
            0 => (at, i64::MAX),
            l if l > 0 => (at, at.saturating_add(l)),
            l => (at.saturating_add(l), at),
        };
        if from < 0 || ty > 2 {
            return err(EINVAL);
        }
        let (from, to) = (from as u64, if to == i64::MAX { u64::MAX } else { to as u64 });
        let holder = if a[1] >= 36 { Holder::File(Rc::as_ptr(&f) as usize) } else { Holder::Process(p.pid) };
        let found = if ty == 2 { None } else { self.conflict(&path, holder, ty == 1, from, to) };
        if matches!(a[1], 5 | 36) {
            let Some(l) = found else {
                p.mem.write(a[2], &2u16.to_le_bytes())?; // F_UNLCK
                return Ok(Sys::Ret(0));
            };
            let pid = match l.holder {
                Holder::Process(pid) => pid,
                Holder::File(_) => u32::MAX,
            };
            let (ty, start, len) = (u32::from(l.exclusive), l.start, if l.end == u64::MAX { 0 } else { l.end - l.start });
            p.mem.write_u32(a[2], ty)?;
            p.mem.write_u64(a[2] + 8, start)?;
            p.mem.write_u64(a[2] + 16, len)?;
            p.mem.write_u32(a[2] + 24, pid)?;
            return Ok(Sys::Ret(0));
        }
        if found.is_some() {
            return if matches!(a[1], 6 | 37) { err(EAGAIN) } else { Ok(self.block(tid, Wait::Lock, nr, a, None, true)) };
        }
        self.set_lock(&path, holder, from, to, (ty != 2).then_some(ty == 1));
        Ok(Sys::Ret(0))
    }

    /// The open file behind `f` is closed for good.
    pub(super) fn file_locks_gone(&mut self, f: &FileRef) {
        if self.locks.is_empty() {
            return;
        }
        let holder = Holder::File(Rc::as_ptr(f) as usize);
        self.locks.retain(|l| l.holder != holder);
        self.wake_on(Wait::Lock);
    }

    /// Process `pid` closed a descriptor of `path`: its record locks there go (POSIX).
    pub(super) fn record_locks_gone(&mut self, pid: Pid, path: Option<&str>) {
        if self.locks.is_empty() {
            return;
        }
        self.locks.retain(|l| l.holder != Holder::Process(pid) || path.is_some_and(|p| p != l.path));
        self.wake_on(Wait::Lock);
    }

    /// Process `pid` ended.
    pub(super) fn locks_gone(&mut self, pid: Pid) {
        self.record_locks_gone(pid, None);
    }

    // ---------------------------------------------------------------- System V

    pub(super) fn sys_sysv(&mut self, p: &mut Process, tid: Pid, nr: u64, a: [u64; 6]) -> Result<Sys, i64> {
        let ok = |v: usize| Ok(Sys::Ret(v as i64));
        match nr {
            29 | 64 => {
                // shmget(key, size, flags) / semget(key, count, flags)
                let (key, n, flags) = (a[0] as i32, a[1], a[2]);
                let found = if key == 0 {
                    None
                } else if nr == 29 {
                    self.shms.iter().position(|s| s.key == key && !s.removed && s.ns == p.ipc_ns)
                } else {
                    self.sems.iter().position(|s| s.key == key && !s.removed && s.ns == p.ipc_ns)
                };
                if let Some(i) = found {
                    return if flags & 0o3000 == 0o3000 { err(EEXIST) } else { ok(i) };
                }
                if key != 0 && flags & 0o1000 == 0 {
                    return err(ENOENT);
                }
                if n == 0 || nr == 64 && n > 32_000 || nr == 29 && n > 1 << 32 {
                    return err(EINVAL);
                }
                if nr == 29 {
                    let buf = Rc::new(RefCell::new(PageBuf::zeroed(ceil(n))));
                    self.shms.push(Shm { key, buf, size: n, attached: 0, removed: false, uid: p.uid, ns: p.ipc_ns });
                    return ok(self.shms.len() - 1);
                }
                self.sems.push(SemSet { key, vals: vec![0; n as usize], removed: false, ns: p.ipc_ns });
                ok(self.sems.len() - 1)
            }
            30 => {
                // shmat(id, addr, flags)
                let s = self.shms.get_mut(a[0] as usize).filter(|s| s.ns == p.ipc_ns && (!s.removed || s.attached > 0)).ok_or(EINVAL)?;
                let at = if a[1] == 0 { None } else { Some(if a[2] & 0o20000 != 0 { crate::mem::floor(a[1]) } else { a[1] }) };
                let prot = if a[2] & 0o10000 != 0 { PROT_READ } else { PROT_READ | PROT_WRITE };
                let at = p.mem.map_shared_buf(at, ceil(s.size), prot, s.buf.clone(), 0, &format!("/SYSV{:08x}", s.key))?;
                s.attached += 1;
                p.shm.insert(at, a[0] as usize);
                ok(at as usize)
            }
            67 => {
                let id = p.shm.remove(&a[0]).ok_or(EINVAL)?;
                let size = self.shms[id].size;
                p.mem.unmap(a[0], size)?;
                self.shm_left(id);
                ok(0)
            }
            31 => {
                // shmctl(id, cmd, struct shmid_ds *)
                let s = self.shms.get_mut(a[0] as usize).filter(|s| s.ns == p.ipc_ns).ok_or(EINVAL)?;
                match a[1] & 0xff {
                    0 => {
                        s.removed = true;
                        self.shm_free(a[0] as usize);
                    }
                    2 => {
                        let mut b = [0u8; 112];
                        b[0..4].copy_from_slice(&s.key.to_le_bytes());
                        b[4..8].copy_from_slice(&s.uid.to_le_bytes());
                        b[12..16].copy_from_slice(&s.uid.to_le_bytes());
                        b[20..24].copy_from_slice(&0o600u32.to_le_bytes());
                        b[48..56].copy_from_slice(&s.size.to_le_bytes());
                        b[88..96].copy_from_slice(&(s.attached as u64).to_le_bytes());
                        p.mem.write(a[2], &b)?;
                    }
                    1 | 11 | 12 => {}
                    _ => return err(EINVAL),
                }
                ok(0)
            }
            65 | 220 => {
                // semop / semtimedop: struct sembuf { u16 num; i16 op; i16 flags }, all or nothing
                let id = a[0] as usize;
                let set = self.sems.get(id).filter(|s| !s.removed && s.ns == p.ipc_ns).ok_or(if self.threads[&tid].resume_deadline.is_some() { 43 } else { EINVAL })?;
                let mut vals = set.vals.clone();
                let mut wait = None;
                for i in 0..a[2].min(500) {
                    let b = p.mem.read_vec(a[1] + i * 6, 6)?;
                    let half = |o: usize| i16::from_le_bytes([b[o], b[o + 1]]);
                    let (v, op) = (vals.get_mut(half(0) as u16 as usize).ok_or(EFBIG)?, i32::from(half(2)));
                    let new = i32::from(*v) + op;
                    if op == 0 && *v != 0 || new < 0 {
                        wait = Some(half(4) & 0o4000 != 0);
                        break;
                    }
                    *v = u16::try_from(new).ok().filter(|v| *v < 32768).ok_or(ERANGE)?;
                }
                match wait {
                    Some(true) => err(EAGAIN),
                    Some(false) => {
                        let until = if nr == 220 && a[3] != 0 { Some(self.now_ns + Self::timespec(&mut p.mem, a[3])?) } else { None };
                        Ok(self.block(tid, Wait::Sem(id), nr, a, until, true))
                    }
                    None => {
                        self.sems[id].vals = vals;
                        self.wake_on(Wait::Sem(id));
                        ok(0)
                    }
                }
            }
            66 => {
                // semctl(id, num, cmd, arg)
                let id = a[0] as usize;
                let s = self.sems.get_mut(id).filter(|s| !s.removed && s.ns == p.ipc_ns).ok_or(EINVAL)?;
                let n = a[1] as usize;
                let r = match a[2] & 0xff {
                    0 => {
                        s.removed = true;
                        s.vals = Vec::new();
                        0
                    }
                    12 => *s.vals.get(n).ok_or(EINVAL)? as usize,
                    16 => {
                        *s.vals.get_mut(n).ok_or(EINVAL)? = a[3] as u16;
                        0
                    }
                    13 => {
                        let all: Vec<u8> = s.vals.iter().flat_map(|v| v.to_le_bytes()).collect();
                        p.mem.write(a[3], &all)?;
                        0
                    }
                    17 => {
                        let all = p.mem.read_vec(a[3], s.vals.len() * 2)?;
                        s.vals = all.chunks(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
                        0
                    }
                    2 => {
                        let mut b = [0u8; 104];
                        b[80..88].copy_from_slice(&(s.vals.len() as u64).to_le_bytes());
                        p.mem.write(a[3], &b)?;
                        0
                    }
                    1 | 11 | 14 | 15 => 0,
                    _ => return err(EINVAL),
                };
                self.wake_on(Wait::Sem(id));
                ok(r)
            }
            _ => err(ENOSYS),
        }
    }

    /// A fork: the child is attached to everything its parent is.
    pub(super) fn shm_inherited(&mut self, p: &Process) {
        for &id in p.shm.values() {
            self.shms[id].attached += 1;
        }
    }

    pub(super) fn shm_left(&mut self, id: usize) {
        self.shms[id].attached = self.shms[id].attached.saturating_sub(1);
        self.shm_free(id);
    }

    /// Memory of a segment that is marked for removal and has no user left goes.
    fn shm_free(&mut self, id: usize) {
        let s = &mut self.shms[id];
        if s.removed && s.attached == 0 {
            s.buf = SharedBuf::default();
        }
    }
}
