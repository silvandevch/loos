//! What a process sees of the system: namespaces, its root folder, and the capabilities it has in them.
use super::*;

/// `CAP_*` numbers.
pub(super) const CAP_SYS_CHROOT: u32 = 18;
/// See [`CAP_SYS_CHROOT`].
pub(super) const CAP_SYS_ADMIN: u32 = 21;
/// Every capability there is (up to `CAP_CHECKPOINT_RESTORE`).
const CAP_ALL: u64 = (1 << 41) - 1;
/// Whom an id without a place in the user namespace belongs to ("nobody").
const OVERFLOW_ID: u32 = 65534;

const NEWNS: u64 = 0x2_0000;
const NEWUTS: u64 = 0x0400_0000;
const NEWIPC: u64 = 0x0800_0000;
const NEWUSER: u64 = 0x1000_0000;
const NEWPID: u64 = 0x2000_0000;
const NEWNET: u64 = 0x4000_0000;
/// `CLONE_NEW*` flags there is something behind.
pub(super) const NAMESPACES: u64 = NEWNS | NEWUTS | NEWIPC | NEWUSER | NEWPID | NEWNET;

impl Process {
    /// Whether it has capability `cap`.
    pub(super) fn may(&self, cap: u32) -> bool {
        self.caps.0 >> cap & 1 != 0
    }

    /// The user or group the outside knows as `id`, in this user namespace.
    fn mapped(map: &[(u32, u32, u32)], id: u32) -> u32 {
        map.iter().find(|(_, outside, n)| id.checked_sub(*outside).is_some_and(|d| d < *n)).map_or(OVERFLOW_ID, |(inside, outside, _)| inside + (id - outside))
    }

    /// A write to `/proc/self/uid_map`, `gid_map` or `setgroups` (user_namespaces(7)): once, one id, one's own.
    pub(super) fn write_map(&mut self, kind: MapKind, text: &str) -> Result<(), i64> {
        if kind == MapKind::Setgroups {
            match text.trim() {
                "deny" if self.gid_map.is_empty() => self.setgroups = false,
                "allow" if self.setgroups => {}
                "deny" | "allow" => return err(EPERM),
                _ => return err(EINVAL),
            }
            return Ok(());
        }
        let own = if kind == MapKind::Uid { self.outside.0 } else { self.outside.1 };
        let map = if kind == MapKind::Uid { &mut self.uid_map } else { &mut self.gid_map };
        let numbers: Vec<u32> = text.split_whitespace().map(|n| n.parse().map_err(|_| EINVAL)).collect::<Result<_, _>>()?;
        let [inside, outside, count] = numbers[..] else { return err(if numbers.len() % 3 == 0 && !numbers.is_empty() { EPERM } else { EINVAL }) };
        if !self.userns || !map.is_empty() || outside != own || count != 1 || kind == MapKind::Gid && self.setgroups {
            return err(EPERM);
        }
        *map = vec![(inside, outside, count)];
        (self.uid, self.gid) = (Self::mapped(&self.uid_map, self.outside.0), Self::mapped(&self.gid_map, self.outside.1));
        Ok(())
    }
}

impl<F: LinFs> LinSystem<F> {
    fn new_ns(&mut self) -> u32 {
        self.next_ns += 1;
        self.next_ns
    }

    /// New namespaces for `p`, which `unshare` changes or `clone` just made; but for processes, whom both treat their own
    /// way.
    pub(super) fn enter_new(&mut self, p: &mut Process, flags: u64) -> Result<(), i64> {
        if flags & NEWUSER != 0 {
            // The user is nobody until the maps are written, and may do everything, to what is new here.
            (p.userns, p.setgroups, p.outside) = (true, true, (p.uid, p.gid));
            (p.uid_map, p.gid_map) = (Vec::new(), Vec::new());
            (p.uid, p.gid) = (OVERFLOW_ID, OVERFLOW_ID);
            p.caps = (CAP_ALL, CAP_ALL);
        }
        if flags & NAMESPACES & !NEWUSER != 0 && !p.may(CAP_SYS_ADMIN) {
            return err(EPERM);
        }
        if flags & NEWNS != 0 {
            let copy = (*p.mnt_ns.borrow()).clone();
            self.set_mounts(p, copy);
        }
        if flags & NEWNET != 0 {
            p.net_ns = self.new_ns();
        }
        if flags & NEWIPC != 0 {
            p.ipc_ns = self.new_ns();
        }
        Ok(())
    }

    fn set_mounts(&mut self, p: &mut Process, ns: MountNs) {
        let ns = Rc::new(RefCell::new(ns));
        self.ns_reg.insert(Rc::as_ptr(&ns) as usize, ns.clone());
        p.mnt_ns = ns;
    }

    pub(super) fn sys_unshare(&mut self, p: &mut Process, flags: u64) -> Result<Sys, i64> {
        // Threads share files, folder and memory here: giving that up (CLONE_FS, _FILES, _VM) is for processes of one thread.
        if flags & !(NAMESPACES | 0x200) != 0 {
            return err(EINVAL);
        }
        self.enter_new(p, flags)?;
        if flags & NEWPID != 0 {
            // It is the caller's children that are in the new one: the next is its process 1.
            p.child_pid_ns = self.new_pid_ns();
        }
        if flags & 0x200 != 0 {
            p.fs_group = 0;
        }
        Ok(Sys::Ret(0))
    }

    pub(super) fn new_pid_ns(&mut self) -> Rc<RefCell<PidNs>> {
        let ns = Rc::new(RefCell::new(PidNs::default()));
        self.pid_ns_reg.insert(Rc::as_ptr(&ns) as usize, ns.clone());
        ns
    }

    /// `chroot`: the folder becomes `/`, and nothing outside it has a name any more.
    pub(super) fn sys_chroot(&mut self, p: &mut Process, a: [u64; 6]) -> Result<Sys, i64> {
        let path = p.mem.read_cstr(a[0], 4096)?;
        let real = self.path_for(p, AT_FDCWD, &path, true)?;
        if self.stat_abs(p, &real)?.kind != Kind::Dir {
            return err(ENOTDIR);
        }
        if !p.may(CAP_SYS_CHROOT) {
            return err(EPERM);
        }
        // `/proc/self` is the caller, whoever asks later.
        let real = real.strip_prefix("/proc/self").map_or(real.clone(), |rest| format!("/proc/{}{rest}", p.pid));
        let seen = normalize(&p.cwd, &path);
        let mut ns = MountNs { next_stage: p.mnt_ns.borrow().next_stage, ..MountNs::default() };
        for m in &p.mnt_ns.borrow().entries {
            if let Some(rest) = m.target.strip_prefix(seen.trim_end_matches('/')).filter(|r| r.len() > 1 && r.starts_with('/')) {
                ns.set(rest, &m.source, &m.fstype, m.flags);
            }
        }
        ns.set("/", &real, "chroot", 0);
        self.set_mounts(p, ns);
        self.share_fs(p);
        Ok(Sys::Ret(0))
    }

    /// Processes made with `CLONE_FS` have one root and working folder.
    pub(super) fn share_fs(&mut self, p: &Process) {
        if p.fs_group != 0 {
            for q in self.procs.values_mut().filter(|q| q.fs_group == p.fs_group) {
                (q.cwd, q.mnt_ns) = (p.cwd.clone(), p.mnt_ns.clone());
            }
        }
    }

    pub(super) fn new_fs_group(&mut self) -> u32 {
        self.new_ns()
    }

    /// `capget` / `capset`.
    pub(super) fn sys_cap(&mut self, p: &mut Process, set: bool, a: [u64; 6]) -> Result<Sys, i64> {
        const VERSION: u32 = 0x2008_0522;
        let version = p.mem.read_u32(a[0])?;
        if version != VERSION {
            p.mem.write_u32(a[0], VERSION)?;
            return if a[1] == 0 { Ok(Sys::Ret(0)) } else { err(EINVAL) };
        }
        if set {
            let mut w = [0u64; 6];
            for (i, w) in w.iter_mut().enumerate() {
                *w = u64::from(p.mem.read_u32(a[1] + 4 * i as u64)?);
            }
            let (eff, prm) = ((w[0] | w[3] << 32) & CAP_ALL, (w[1] | w[4] << 32) & CAP_ALL);
            if prm & !p.caps.1 != 0 || eff & !prm != 0 {
                return err(EPERM);
            }
            p.caps = (eff, prm);
        } else if a[1] != 0 {
            let (e, m) = p.caps;
            for (i, v) in [e as u32, m as u32, 0, (e >> 32) as u32, (m >> 32) as u32, 0].into_iter().enumerate() {
                p.mem.write_u32(a[1] + 4 * i as u64, v)?;
            }
        }
        Ok(Sys::Ret(0))
    }

    /// Whether `p` can see `q`: its process namespace is that of `q` or of an ancestor.
    pub(super) fn sees(&self, p: &Process, q: &Process) -> bool {
        if Rc::ptr_eq(&p.pid_ns, &self.root_pid_ns) {
            return true;
        }
        let mut at = q;
        for _ in 0..64 {
            if Rc::ptr_eq(&at.pid_ns, &p.pid_ns) || at.ppid == p.pid {
                return true;
            }
            let Some(up) = self.procs.get(&at.ppid) else { break };
            at = up;
        }
        false
    }

    /// The process that `p` calls `pid`: its number in the namespace, or the one `clone` and `wait` gave out.
    pub(super) fn pid_seen(&self, p: &Process, pid: Pid) -> Option<Pid> {
        if pid == p.pid || pid == p.local_pid {
            return Some(p.pid);
        }
        if let Some(q) = self.procs.values().find(|q| q.local_pid == pid && Rc::ptr_eq(&q.pid_ns, &p.pid_ns)) {
            return Some(q.pid);
        }
        self.procs.get(&pid).filter(|q| self.sees(p, q)).map(|q| q.pid)
    }

    /// What the name of a socket is filed under: names that are not files belong to a network.
    pub(super) fn name_key(net_ns: u32, key: &str) -> String {
        if net_ns != 0 && (key.starts_with("inet:") || key.starts_with("unix:\0")) { format!("{net_ns}!{key}") } else { key.into() }
    }
}
