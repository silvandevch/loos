//! Signals: who gets one, what it does, what the handler is told; timers that send them; and what ends or stops a process.

use super::*;

/// Why a signal was sent (`siginfo_t`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SigInfo {
    /// Signal number.
    pub signo: u32,
    /// `si_errno`: what a seccomp filter says about the call it caught.
    pub errno: i32,
    /// `si_code`: `SI_USER` 0, `SI_QUEUE` -1, `SI_TIMER` -2, `SI_TKILL` -6, `SI_KERNEL` 0x80, `CLD_*`, `SYS_SECCOMP` 1.
    pub code: i32,
    /// Sender (or timer id).
    pub pid: u32,
    /// Sender's user (or overrun count).
    pub uid: u32,
    /// Exit status (`SIGCHLD`) or the queued value.
    pub value: u64,
}

impl SigInfo {
    pub(super) fn kernel(signo: u32) -> Self {
        SigInfo { signo, code: 0x80, ..Self::default() }
    }

    /// The 128 bytes programs see.
    pub(super) fn bytes(&self) -> [u8; 128] {
        let mut b = [0u8; 128];
        b[0..4].copy_from_slice(&self.signo.to_le_bytes());
        b[4..8].copy_from_slice(&self.errno.to_le_bytes());
        b[8..12].copy_from_slice(&self.code.to_le_bytes());
        b[16..20].copy_from_slice(&self.pid.to_le_bytes());
        b[20..24].copy_from_slice(&self.uid.to_le_bytes());
        b[24..32].copy_from_slice(&self.value.to_le_bytes());
        b
    }
}

/// An interval timer (`setitimer`, `alarm`) or POSIX timer that sends a signal.
#[derive(Clone, Copy, Debug, Default)]
pub struct Alarm {
    /// When it fires next (0: stopped).
    pub(super) next: u64,
    interval: u64,
    signo: u32,
    value: u64,
    tid: Option<Pid>,
    realtime: bool,
    overrun: u32,
}

const SIGKILL: u32 = 9;
const SIGCHLD: u32 = 17;
const SIGCONT: u32 = 18;
const SIGSTOP: u32 = 19;
const CLD_EXITED: i32 = 1;
const CLD_KILLED: i32 = 2;
const CLD_STOPPED: i32 = 5;
const CLD_CONTINUED: i32 = 6;
const SA_NOCLDSTOP: u64 = 1;
const SA_NOCLDWAIT: u64 = 2;
const SA_RESTART: u64 = 0x1000_0000;
/// Signals no mask can hold back.
const UNBLOCKABLE: u64 = 1 << (SIGKILL - 1) | 1 << (SIGSTOP - 1);

fn bit(sig: u32) -> u64 {
    1 << (sig - 1)
}
/// What a signal without a handler does.
fn ignored_by_default(sig: u32) -> bool {
    matches!(sig, SIGCHLD | SIGCONT | 23 | 28)
}
fn stops(sig: u32) -> bool {
    matches!(sig, SIGSTOP..=22)
}
/// Calls that start again after a handler with `SA_RESTART` (signal(7)).
fn restartable(nr: u64) -> bool {
    matches!(nr, 0 | 1 | 2 | 16 | 17..=20 | 40 | 42..=47 | 61 | 72 | 73 | 202 | 247 | 257 | 275 | 288 | 295 | 296 | 299 | 307 | 318 | 327 | 328)
}

impl<F: LinFs> LinSystem<F> {
    /// Signals `tid` could take now, its own and its process's.
    pub(super) fn takeable(&self, tid: Pid, mask: u64) -> u64 {
        let Some(t) = self.threads.get(&tid) else { return 0 };
        (t.pending | self.procs.get(&t.pid).map_or(0, |p| p.pending)) & mask
    }

    /// Whether `tid` has something to do before it goes on in user mode ([`Self::deliver_signal`]).
    pub fn signal_waits(&self, tid: Pid) -> bool {
        self.threads.get(&tid).is_some_and(|t| t.saved_mask.is_some() || self.takeable(tid, !t.sigmask | UNBLOCKABLE) != 0)
    }

    /// Threads that got a signal while on a processor: it has to look.
    pub fn take_pokes(&mut self) -> Vec<Pid> {
        core::mem::take(&mut self.pokes)
    }

    /// Takes one pending signal out of `mask` for `tid`.
    pub(super) fn take_signal(&mut self, tid: Pid, mask: u64) -> Option<SigInfo> {
        let t = self.threads.get_mut(&tid)?;
        let own = t.pending & mask;
        let (pending, infos) = if own != 0 {
            (&mut t.pending, &mut t.infos)
        } else {
            let p = self.procs.get_mut(&t.pid)?;
            (&mut p.pending, &mut p.infos)
        };
        let ready = *pending & mask;
        if ready == 0 {
            return None;
        }
        let sig = ready.trailing_zeros() + 1;
        let info = infos.iter().position(|i| i.signo == sig).map_or(SigInfo { signo: sig, ..SigInfo::default() }, |i| infos.remove(i));
        if !infos.iter().any(|i| i.signo == sig) {
            *pending &= !bit(sig);
        }
        Some(info)
    }

    /// Queue signal `sig` for `pid` (or a specific `tid`), from the system.
    pub fn send_signal(&mut self, pid: Pid, tid: Option<Pid>, sig: u32) -> bool {
        self.send_info(pid, tid, SigInfo::kernel(sig))
    }

    pub(super) fn send_info(&mut self, pid: Pid, tid: Option<Pid>, info: SigInfo) -> bool {
        let sig = info.signo;
        if sig == 0 || sig > 64 {
            return false;
        }
        let Some(p) = self.procs.get_mut(&pid) else { return false };
        if p.exit.is_some() || tid.is_some_and(|t| !p.threads.contains(&t)) {
            return false;
        }
        // Stop and continue act when they are sent.
        if sig == SIGCONT || sig == SIGKILL {
            let clear = !(bit(SIGSTOP) | bit(20) | bit(21) | bit(22));
            p.pending &= clear;
            p.infos.retain(|i| !stops(i.signo));
            if core::mem::take(&mut p.stopped) {
                let threads = p.threads.clone();
                p.report = Some((CLD_CONTINUED, SIGCONT));
                threads.into_iter().for_each(|t| self.enqueue(t));
                if sig == SIGCONT {
                    self.tell_parent(pid, CLD_CONTINUED, SIGCONT);
                }
            }
        }
        let p = self.procs.get_mut(&pid).unwrap();
        let act = p.acts[sig as usize];
        let masked = |t: &Thread| t.sigmask & bit(sig) & !UNBLOCKABLE != 0;
        let candidates: Vec<Pid> = tid.map_or_else(|| p.threads.clone(), |t| vec![t]);
        // A thread that waits for this very signal comes first, then any that does not block it.
        let waits = candidates.iter().copied().find(|t| matches!(self.threads[t].state, TState::Blocked { wait: Wait::Signal, restart: Some((128, a)), .. } if a[4] & bit(sig) != 0));
        let target = waits.or_else(|| candidates.iter().copied().find(|t| !masked(&self.threads[t])));
        let all_block = target.is_none();
        if !all_block && waits.is_none() && sig != SIGKILL && sig != SIGSTOP {
            if act.handler == 1 || act.handler == 0 && ignored_by_default(sig) {
                return true;
            }
        }
        if stops(sig) && (sig == SIGSTOP || act.handler == 0 && !all_block) {
            self.stop_process(pid, sig);
            return true;
        }
        let (pending, infos) = match tid {
            Some(t) => {
                let t = self.threads.get_mut(&t).unwrap();
                (&mut t.pending, &mut t.infos)
            }
            None => {
                let p = self.procs.get_mut(&pid).unwrap();
                (&mut p.pending, &mut p.infos)
            }
        };
        // Real-time signals queue; the others are pending once.
        if *pending & bit(sig) == 0 || sig >= 32 && infos.len() < 4096 {
            infos.push(info);
        }
        *pending |= bit(sig);
        self.wake_on(Wait::Signal); // signalfd
        // `sigtimedwait` was woken above and takes the signal itself.
        if let Some(t) = target.filter(|_| waits.is_none()) {
            self.interrupt(t);
        }
        true
    }

    /// A signal that came while `tid` was on its way to sleep, on another processor, ends that sleep as well.
    pub(super) fn interrupt_if_pending(&mut self, tid: Pid) {
        let mask = self.threads.get(&tid).map_or(0, |t| !t.sigmask | UNBLOCKABLE);
        if self.takeable(tid, mask) != 0 {
            self.interrupt(tid);
        }
    }

    /// Ends `tid`'s sleep because of a signal: the call returns EINTR, or starts again ([`Self::deliver_signal`]).
    fn interrupt(&mut self, tid: Pid) {
        let Some(t) = self.threads.get_mut(&tid) else { return };
        match t.state.clone() {
            TState::Runnable => {
                if t.cpu.is_some() {
                    self.pokes.push(tid);
                }
            }
            TState::Blocked { wait: Wait::VFork(_), .. } => {} // not before the child is done
            TState::Blocked { wait, deadline, .. } => {
                let (pid, now) = (t.pid, self.now_ns);
                // A write that has placed some bytes reports them.
                match core::mem::take(&mut t.partial) {
                    0 => {
                        t.regs.rax = -EINTR as u64;
                        t.restart = t.in_call.filter(|c| restartable(*c));
                    }
                    n => t.regs.rax = n,
                }
                if let (Wait::Sleep, Some((nr, a)), Some(d)) = (wait, t.sleep_args.take(), deadline) {
                    // nanosleep says how much was left.
                    let rem = if nr == 35 { a[1] } else if a[1] & 1 == 0 { a[3] } else { 0 };
                    let left = d.saturating_sub(now);
                    if let (true, Some(p)) = (rem != 0, self.procs.get_mut(&pid)) {
                        let _ = p.mem.write_u64(rem, left / 1_000_000_000);
                        let _ = p.mem.write_u64(rem + 8, left % 1_000_000_000);
                    }
                }
                if let Wait::FutexSet(id) = wait {
                    self.futex_sets.remove(&id);
                }
                if let Wait::Fifo(_) = wait {
                    self.drop_fifo_open(tid);
                }
                if let Wait::NtSync(id) = wait {
                    self.ntsync_waits.remove(id);
                }
                self.resume(tid);
            }
        }
    }

    fn stop_process(&mut self, pid: Pid, sig: u32) {
        let Some(p) = self.procs.get_mut(&pid) else { return };
        if core::mem::replace(&mut p.stopped, true) {
            return;
        }
        p.report = Some((CLD_STOPPED, sig));
        let running: Vec<Pid> = p.threads.iter().copied().filter(|t| self.threads[t].cpu.is_some()).collect();
        self.pokes.extend(running);
        self.tell_parent(pid, CLD_STOPPED, sig);
    }

    /// A child changed: its parent's waits look again and it gets SIGCHLD.
    fn tell_parent(&mut self, pid: Pid, code: i32, status: u32) {
        let Some(p) = self.procs.get(&pid) else { return };
        let (ppid, uid) = (p.ppid, p.uid);
        self.wake_on(Wait::Child);
        let Some(parent) = self.procs.get(&ppid) else { return };
        if parent.acts[SIGCHLD as usize].flags & SA_NOCLDSTOP != 0 && matches!(code, CLD_STOPPED | CLD_CONTINUED) {
            return;
        }
        let pid = self.pid_for(parent, pid);
        self.deferred.push((ppid, None, SigInfo { signo: SIGCHLD, code, pid, uid, value: u64::from(status), errno: 0 }));
    }

    /// Deliver one pending, unblocked signal to `tid` (call when the thread returns to user mode).
    pub fn deliver_signal(&mut self, tid: Pid) -> Delivery {
        loop {
            let Some(t) = self.threads.get(&tid) else { return Delivery::None };
            if t.state != TState::Runnable {
                return Delivery::None;
            }
            let pid = t.pid;
            let Some(info) = self.take_signal(tid, !t.sigmask | UNBLOCKABLE) else {
                // Nothing to deliver: a temporary mask ends, and an interrupted call goes on.
                let t = self.threads.get_mut(&tid).unwrap();
                if let Some(m) = t.saved_mask.take() {
                    t.sigmask = m;
                    if self.signal_waits(tid) {
                        continue;
                    }
                }
                let t = self.threads.get_mut(&tid).unwrap();
                if let Some(nr) = t.restart.take() {
                    t.regs.rax = nr;
                    t.regs.rip -= 2;
                }
                return Delivery::None;
            };
            let sig = info.signo;
            let act = self.procs.get(&pid).unwrap().acts[sig as usize];
            if sig != SIGKILL && act.handler == 1 {
                continue;
            }
            if sig == SIGKILL || act.handler == 0 {
                if ignored_by_default(sig) {
                    continue;
                }
                if stops(sig) {
                    self.stop_process(pid, sig);
                    self.drain();
                    return Delivery::None;
                }
                self.exit_process(pid, sig as i32);
                self.drain();
                return Delivery::Killed(sig);
            }
            return self.enter_handler(tid, pid, info, act);
        }
    }

    fn enter_handler(&mut self, tid: Pid, pid: Pid, info: SigInfo, act: SigAct) -> Delivery {
        let sig = info.signo;
        let mut p = self.procs.remove(&pid).unwrap();
        let t = self.threads.get_mut(&tid).unwrap();
        if let Some(nr) = t.restart.take().filter(|_| act.flags & SA_RESTART != 0) {
            t.regs.rax = nr;
            t.regs.rip -= 2;
        }
        let r = t.regs;
        let old_mask = t.saved_mask.take().unwrap_or(t.sigmask);
        let on_alt = act.flags & 0x0800_0000 != 0 && t.altstack.1 != 0;
        // A handler that interrupts one already on the alternate stack goes below it.
        let inside = r.rsp > t.altstack.0 && r.rsp <= t.altstack.0 + t.altstack.1;
        let mut sp = if on_alt && !inside { t.altstack.0 + t.altstack.1 } else { r.rsp.wrapping_sub(128) };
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
        put(&mut buf, 8 + 24, if t.altstack.1 == 0 { 2 } else { 0 });
        put(&mut buf, 8 + 32, t.altstack.1);
        let mc = 8 + 40;
        let order = [r.r8, r.r9, r.r10, r.r11, r.r12, r.r13, r.r14, r.r15, r.rdi, r.rsi, r.rbp, r.rbx, r.rdx, r.rax, r.rcx, r.rsp, r.rip, r.rflags];
        for (i, v) in order.iter().enumerate() {
            put(&mut buf, mc + i * 8, *v);
        }
        // sigcontext tail: cs/gs/fs/ss, err, trapno, oldmask, cr2, fpstate pointer
        let fault = t.fault.take();
        let (vector, error, cr2) = fault.unwrap_or((0, 0, 0));
        let cs = if r.code32 { USER_CS32 } else { USER_CS };
        put(&mut buf, mc + 18 * 8, u64::from(USER_SS) << 48 | u64::from(cs));
        put(&mut buf, mc + 19 * 8, error);
        put(&mut buf, mc + 20 * 8, vector);
        put(&mut buf, mc + 21 * 8, old_mask);
        put(&mut buf, mc + 22 * 8, cr2);
        put(&mut buf, mc + 23 * 8, frame + 584);
        put(&mut buf, 8 + 296 - 8 + 8, old_mask); // uc_sigmask @ mcontext+256
        buf[432..560].copy_from_slice(&info.bytes());
        if fault.is_some() {
            let code: u32 = match (sig, vector) {
                (7, _) => 2,                                    // BUS_ADRERR
                (11, _) => if error & 1 != 0 { 2 } else { 1 }, // SEGV_ACCERR / SEGV_MAPERR
                (8, 0) => 1,                                    // FPE_INTDIV
                (8, _) => 7,                                    // FPE_FLTINV
                (4, _) => 2,                                    // ILL_ILLOPN
                _ => 128,                                       // SI_KERNEL
            };
            buf[440..444].copy_from_slice(&code.to_le_bytes());
            put(&mut buf, 448, if matches!(sig, 7 | 11) { cr2 } else { r.rip });
            put(&mut buf, 456, 0);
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
            self.exit_process(pid, 11);
            self.drain();
            return Delivery::Killed(11);
        }
        t.sigmask |= (act.mask | if act.flags & 0x4000_0000 != 0 { 0 } else { bit(sig) }) & !UNBLOCKABLE;
        if act.flags & 0x8000_0000 != 0 {
            p.acts[sig as usize] = SigAct::default(); // SA_RESETHAND: one-shot handler
        }
        t.fx = fx_default(); // handlers start with a clean FPU state, as on Linux
        t.regs.code32 = false; // handlers are 64-bit code
        t.regs.rsp = frame;
        t.regs.rip = act.handler;
        t.regs.rdi = sig as u64;
        t.regs.rsi = frame + 432;
        t.regs.rdx = frame + 8;
        t.regs.rax = 0;
        self.procs.insert(pid, p);
        Delivery::Handler(sig)
    }

    // ---------------------------------------------------------------- the end of threads and processes

    /// What a thread leaves behind for others: its "I am gone" word, and the robust mutexes it held.
    pub(super) fn thread_gone(&mut self, mem: &mut UserMem, pid: Pid, th: &Thread) {
        if th.robust != 0 {
            let offset = mem.read_u64(th.robust + 8).unwrap_or(0);
            let pending = mem.read_u64(th.robust + 16).unwrap_or(0);
            let mut at = mem.read_u64(th.robust).unwrap_or(0);
            let mut held = Vec::new();
            while at != 0 && at != th.robust && held.len() < 2048 {
                held.push(at);
                at = mem.read_u64(at & !1).unwrap_or(0);
            }
            held.extend((pending != 0).then_some(pending));
            for entry in held {
                let word = (entry & !1).wrapping_add(offset);
                let Ok(v) = mem.read_u32(word) else { continue };
                if v & 0x3fff_ffff == th.tid && mem.write_u32(word, v & 0x8000_0000 | 0x4000_0000).is_ok() {
                    for op in [0, 128] {
                        let key = Self::futex_key(mem, op, word, pid);
                        self.futex_wake(key.0, key.1, 1);
                    }
                }
            }
        }
        if th.clear_tid != 0 && mem.write_u32(th.clear_tid, 0).is_ok() {
            for op in [0, 128] {
                let key = Self::futex_key(mem, op, th.clear_tid, pid);
                self.futex_wake(key.0, key.1, i32::MAX as usize);
            }
        }
    }

    pub(super) fn exit_process(&mut self, pid: Pid, status: i32) {
        let Some(mut p) = self.procs.remove(&pid) else { return };
        for t in p.threads.drain(..).collect::<Vec<_>>() {
            if let Some(th) = self.remove_thread(t) {
                self.thread_gone(&mut p.mem, pid, &th);
            }
        }
        let fds: Vec<FdEnt> = core::mem::take(&mut p.fds).into_values().collect();
        for f in fds {
            self.release(f.file);
        }
        self.locks_gone(pid);
        p.exit = Some(status);
        p.stopped = false;
        p.report = None;
        p.alarms.clear();
        p.mem = Space::new(UserMem::new()); // a zombie keeps no memory
        self.vfork_done(pid);
        self.wake_on(Wait::Process(pid));
        if p.sid == pid {
            self.session_over(&p);
        }
        let ppid = p.ppid;
        // Orphans go to the nearest ancestor that asked for them; without one nobody waits for them.
        let heir = self.reaper(&p);
        let mut hup = Vec::new();
        for c in self.procs.values_mut().filter(|c| c.ppid == pid) {
            c.ppid = heir;
            if c.pdeath != 0 && c.exit.is_none() {
                hup.push((c.pid, c.pdeath));
            }
        }
        if p.local_pid == 1 && !Rc::ptr_eq(&p.pid_ns, &self.root_pid_ns) {
            // Process 1 takes its namespace with it.
            hup.extend(self.procs.values().filter(|q| q.exit.is_none() && Rc::ptr_eq(&q.pid_ns, &p.pid_ns)).map(|q| (q.pid, SIGKILL)));
        }
        self.deferred.extend(hup.into_iter().map(|(c, s)| (c, None, SigInfo { signo: s, code: 0, pid, ..SigInfo::default() })));
        // A waiting parent's process is briefly absent from `procs` while its own syscall is being
        // serviced; the thread table still proves it is alive. Reaping the child then loses the wait.
        let parent_alive = ppid != 0 && (self.procs.contains_key(&ppid) || self.threads.values().any(|t| t.pid == ppid));
        let unwanted = self.procs.get(&ppid).is_some_and(|q| q.acts[SIGCHLD as usize].handler == 1 || q.acts[SIGCHLD as usize].flags & SA_NOCLDWAIT != 0);
        self.ended.push((pid, status));
        self.service_ended(pid, status);
        if !Rc::ptr_eq(&p.mnt_ns, &self.root_ns) {
            p.mnt_ns = self.root_ns.clone(); // a zombie has no use for its own
            self.sweep_mounts();
        }
        if parent_alive {
            self.procs.insert(pid, p);
            let (code, value) = if status & 0x7f == 0 { (CLD_EXITED, status >> 8 & 0xff) } else { (CLD_KILLED, status & 0x7f) };
            self.tell_parent(pid, code, value as u32);
            if unwanted {
                self.procs.remove(&pid);
            }
        }
        // Dead zombies whose parent is gone.
        self.procs.retain(|c| c.exit.is_none() || c.ppid != 0);
        if heir != 0 {
            self.wake_on(Wait::Child);
        }
    }

    /// Who gets the children of `p`: the nearest living ancestor with `PR_SET_CHILD_SUBREAPER`, or 0.
    fn reaper(&self, p: &Process) -> Pid {
        let mut at = p.ppid;
        for _ in 0..64 {
            let Some(q) = self.procs.get(&at) else { return 0 };
            // The first process of a PID namespace takes in everybody else's children there.
            let first = q.local_pid == 1 && Rc::ptr_eq(&q.pid_ns, &p.pid_ns) && !Rc::ptr_eq(&q.pid_ns, &self.root_pid_ns);
            if (q.subreaper || first) && q.exit.is_none() {
                return at;
            }
            at = q.ppid;
        }
        0
    }

    // ---------------------------------------------------------------- waiting for children

    /// The first child of `p` matching `pick` with something to report under `opts` (WNOHANG 1, WUNTRACED 2, WEXITED 4,
    /// WCONTINUED 8): (pid, code, status). `Err(ECHILD)` without such a child.
    fn child_news(&self, p: &Process, opts: u64, pick: impl Fn(&Process) -> bool) -> Result<Option<(Pid, i32, u32)>, i64> {
        let mut any = false;
        for c in self.procs.values().filter(|c| c.ppid == p.pid && pick(c)) {
            any = true;
            if let Some(st) = c.exit.filter(|_| opts & 4 != 0) {
                return Ok(Some(if st & 0x7f == 0 { (c.pid, CLD_EXITED, (st >> 8 & 0xff) as u32) } else { (c.pid, CLD_KILLED, (st & 0x7f) as u32) }));
            }
            match c.report {
                Some((CLD_STOPPED, s)) if opts & 2 != 0 => return Ok(Some((c.pid, CLD_STOPPED, s))),
                Some((CLD_CONTINUED, s)) if opts & 8 != 0 => return Ok(Some((c.pid, CLD_CONTINUED, s))),
                _ => {}
            }
        }
        if any { Ok(None) } else { err(ECHILD) }
    }

    /// The news was read: a zombie goes, a stop or continue is told once.
    fn news_read(&mut self, p: &mut Process, pid: Pid) {
        if let Some(c) = self.procs.get_mut(&pid) {
            c.report = None;
            if c.exit.is_some() {
                p.child_ns += c.cpu_ns + c.child_ns;
                self.procs.remove(&pid);
            }
        }
    }

    pub(super) fn sys_wait4(&mut self, p: &mut Process, tid: Pid, nr: u64, a: [u64; 6]) -> Result<Sys, i64> {
        let group = p.pgid;
        let want = match a[0] as i32 {
            w if w > 0 => self.pid_seen(p, w as u32).map_or(w, |w| w as i32),
            w if w < -1 => -(Self::group_seen(p, w.unsigned_abs()) as i32),
            w => w,
        };
        let pick = |c: &Process| match want {
            -1 => true,
            0 => c.pgid == group,
            w if w > 0 => c.pid == w as u32,
            w => c.pgid == w.unsigned_abs(),
        };
        let Some((pid, code, status)) = self.child_news(p, a[2] | 4, pick)? else {
            return if a[2] & 1 != 0 { Ok(Sys::Ret(0)) } else { Ok(self.block(tid, Wait::Child, nr, a, None, true)) };
        };
        let word = match code {
            CLD_EXITED => status << 8,
            CLD_STOPPED => status << 8 | 0x7f,
            CLD_CONTINUED => 0xffff,
            _ => status,
        };
        if a[1] != 0 {
            p.mem.write_u32(a[1], word)?;
        }
        if a[3] != 0 {
            let ns = self.procs.get(&pid).map_or(0, |c| c.cpu_ns + c.child_ns);
            p.mem.write(a[3], &rusage(ns, 0))?;
        }
        let shown = self.pid_for(p, pid);
        self.news_read(p, pid);
        Ok(Sys::Ret(shown.into()))
    }

    pub(super) fn sys_waitid(&mut self, p: &mut Process, tid: Pid, nr: u64, a: [u64; 6]) -> Result<Sys, i64> {
        let (idtype, mut id, info, opts) = (a[0], a[1] as u32, a[2], a[3]);
        if opts & (2 | 4 | 8) == 0 || idtype > 3 {
            return err(EINVAL);
        }
        if idtype == 3 {
            id = match self.fd(p, a[1] as i32)?.borrow().kind {
                FKind::PidFd(pid) => pid,
                _ => return err(EBADF),
            };
        }
        if idtype == 1 {
            id = self.pid_seen(p, id).unwrap_or(id);
        }
        let group = if id == 0 { p.pgid } else { Self::group_seen(p, id) };
        let news = self.child_news(p, opts, |c| match idtype {
            0 => true,
            2 => c.pgid == group,
            _ => c.pid == id,
        })?;
        let Some((pid, code, status)) = news else {
            if opts & 1 == 0 {
                return Ok(self.block(tid, Wait::Child, nr, a, None, true));
            }
            if info != 0 {
                p.mem.write(info, &[0u8; 128])?;
            }
            return Ok(Sys::Ret(0));
        };
        if info != 0 {
            let (uid, pid) = (p.uid, self.pid_for(p, pid));
            p.mem.write(info, &SigInfo { signo: SIGCHLD, code, pid, uid, value: u64::from(status), errno: 0 }.bytes())?;
        }
        if opts & 0x0100_0000 == 0 {
            self.news_read(p, pid);
        }
        Ok(Sys::Ret(0))
    }

    // ---------------------------------------------------------------- system calls

    /// Sends `info` to a process group (0: none is left to get it).
    pub(super) fn signal_group(&mut self, own: Option<&Process>, group: Pid, info: SigInfo) -> usize {
        let members: Vec<Pid> = own.into_iter().chain(self.procs.values()).filter(|q| q.pgid == group && q.exit.is_none()).map(|q| q.pid).collect();
        self.deferred.extend(members.iter().map(|&pid| (pid, None, info)));
        members.len()
    }

    pub(super) fn sys_signal(&mut self, p: &mut Process, tid: Pid, nr: u64, a: [u64; 6]) -> Result<Sys, i64> {
        let ok = |v: i64| Ok(Sys::Ret(v));
        let from = |sig: u64, code: i32| SigInfo { signo: sig as u32, code, pid: p.local_pid, uid: p.uid, value: 0, errno: 0 };
        match nr {
            62 => {
                // kill(pid, sig): a process, our group (0), everything (-1), a group (-pgid)
                let (to, sig) = (a[0] as i32, a[1]);
                if sig > 64 {
                    return err(EINVAL);
                }
                let info = from(sig, 0);
                if to > 0 {
                    let to = self.pid_seen(p, to as u32).ok_or(ESRCH)?;
                    if sig != 0 {
                        self.deferred.push((to, None, info));
                    }
                    return ok(0);
                }
                if to == -1 {
                    let all: Vec<Pid> = self.procs.values().filter(|q| q.exit.is_none() && self.sees(p, q)).map(|q| q.pid).collect();
                    self.deferred.extend(all.into_iter().filter(|_| sig != 0).map(|q| (q, None, info)));
                    return ok(0);
                }
                let group = if to == 0 { p.pgid } else { Self::group_seen(p, to.unsigned_abs()) };
                if sig == 0 {
                    let there = p.pgid == group || self.procs.values().any(|q| q.pgid == group);
                    return if there { ok(0) } else { err(ESRCH) };
                }
                if self.signal_group(Some(p), group, info) == 0 { err(ESRCH) } else { ok(0) }
            }
            200 | 234 | 297 | 129 | 424 => {
                // tkill, tgkill, rt_tgsigqueueinfo, rt_sigqueueinfo, pidfd_send_signal
                let (pid, to, sig, at) = match nr {
                    200 => (None, Some(a[0] as u32), a[1], 0),
                    234 => (Some(a[0] as u32), Some(a[1] as u32), a[2], 0),
                    297 => (Some(a[0] as u32), Some(a[1] as u32), a[2], a[3]),
                    129 => (Some(a[0] as u32), None, a[1], a[2]),
                    _ => match self.fd(p, a[0] as i32)?.borrow().kind {
                        FKind::PidFd(pid) => (Some(pid), None, a[1], a[2]),
                        _ => return err(EBADF),
                    },
                };
                let to = to.map(|t| if t == p.local_pid { p.pid } else { t });
                let pid = if nr == 424 { pid } else { pid.map(|n| self.pid_seen(p, n).ok_or(ESRCH)).transpose()? };
                let mut info = from(sig, if to.is_some() { -6 } else { 0 });
                if at != 0 {
                    info.code = p.mem.read_u32(at + 8)? as i32;
                    info.value = p.mem.read_u64(at + 24)?;
                }
                let owner = |t: Pid| self.threads.get(&t).map(|t| t.pid);
                let pid = pid.or_else(|| to.and_then(owner)).ok_or(ESRCH)?;
                let alive = pid == p.pid || self.procs.get(&pid).is_some_and(|q| q.exit.is_none());
                if sig > 64 || a[0] as i32 <= 0 && nr != 424 {
                    return err(EINVAL);
                }
                if !alive || self.procs.get(&pid).is_some_and(|q| !self.sees(p, q)) || to.is_some_and(|t| owner(t) != Some(pid)) {
                    return err(ESRCH);
                }
                if sig != 0 {
                    self.deferred.push((pid, to, info));
                }
                ok(0)
            }
            127 => {
                // rt_sigpending
                let pending = self.threads[&tid].pending | p.pending;
                p.mem.write_u64(a[0], pending & self.threads[&tid].sigmask)?;
                ok(0)
            }
            128 => {
                // rt_sigtimedwait(set, info, timeout, size): the set travels in the unused fifth argument when it sleeps
                let set = p.mem.read_u64(a[0])? & !UNBLOCKABLE;
                if let Some(info) = self.take_from(p, tid, set) {
                    if a[1] != 0 {
                        p.mem.write(a[1], &info.bytes())?;
                    }
                    return ok(i64::from(info.signo));
                }
                let until = if a[2] == 0 { None } else { Some(self.now_ns.saturating_add(Self::timespec(&mut p.mem, a[2])?)) };
                let until = self.threads.get_mut(&tid).and_then(|t| t.resume_deadline.take()).or(until);
                if until.is_some_and(|u| u <= self.now_ns) {
                    return err(EAGAIN);
                }
                let args = [a[0], a[1], a[2], a[3], set, 0];
                Ok(self.block(tid, Wait::Signal, nr, args, until, true))
            }
            130 => {
                // rt_sigsuspend
                let mask = p.mem.read_u64(a[0])? & !UNBLOCKABLE;
                self.temporary_mask(tid, mask);
                Ok(self.block(tid, Wait::Sleep, nr, a, None, false))
            }
            34 => Ok(self.block(tid, Wait::Sleep, nr, a, None, false)), // pause
            289 | 282 => {
                // signalfd4 / signalfd(fd, mask, size, flags)
                let mask = p.mem.read_u64(a[1])? & !UNBLOCKABLE;
                let flags = if nr == 289 { a[3] } else { 0 };
                if a[0] as i32 >= 0 {
                    let f = self.fd(p, a[0] as i32)?;
                    let mut f = f.borrow_mut();
                    let FKind::SignalFd(m) = &mut f.kind else { return err(EINVAL) };
                    *m = mask;
                    return ok(a[0] as i64);
                }
                let f = self.new_fd(FKind::SignalFd(mask), if flags & 0o4000 != 0 { 0o4000 } else { 0 });
                let fd = self.alloc_fd(p, 0)?;
                p.fds.insert(fd, FdEnt { file: f, cloexec: flags & 0o2000000 != 0 });
                ok(i64::from(fd))
            }
            _ => self.sys_alarm(p, nr, a),
        }
    }

    /// [`Self::take_signal`] while `p` is out of the process table (its own system call).
    pub(super) fn take_from(&mut self, p: &mut Process, tid: Pid, mask: u64) -> Option<SigInfo> {
        let pid = p.pid;
        let blank = self.blank_process(pid);
        self.procs.insert(pid, core::mem::replace(p, blank));
        let r = self.take_signal(tid, mask);
        *p = *self.procs.remove(&pid).unwrap();
        r
    }

    /// Blocks `mask` until the call that asked for it returns.
    pub(super) fn temporary_mask(&mut self, tid: Pid, mask: u64) {
        if let Some(t) = self.threads.get_mut(&tid) {
            if t.saved_mask.is_none() {
                t.saved_mask = Some(core::mem::replace(&mut t.sigmask, mask & !UNBLOCKABLE));
            }
        }
    }

    /// `setitimer`, `getitimer`, `alarm` (kept as alarms -1..-3) and POSIX timers (0..).
    fn sys_alarm(&mut self, p: &mut Process, nr: u64, a: [u64; 6]) -> Result<Sys, i64> {
        const S: u64 = 1_000_000_000;
        let now = self.now_ns;
        let left = |t: &Alarm| if t.next == 0 { 0 } else { t.next.saturating_sub(now).max(1) };
        match nr {
            37 => {
                let old = p.alarms.get(&-1).map_or(0, left);
                p.alarms.remove(&-1);
                if a[0] != 0 {
                    let next = now + a[0].min(1 << 31) * S;
                    p.alarms.insert(-1, Alarm { next, signo: 14, ..Alarm::default() });
                    self.due_at(next);
                }
                Ok(Sys::Ret(old.div_ceil(S) as i64))
            }
            36 | 38 => {
                // (get|set)itimer(which, ...): struct itimerval { interval, value } in seconds and microseconds
                if a[0] > 2 {
                    return err(EINVAL);
                }
                let (id, signo) = (-1 - a[0] as i32, [14, 26, 27][a[0] as usize]);
                let old = p.alarms.get(&id).copied().unwrap_or_default();
                let mut new = None;
                if nr == 38 && a[1] != 0 {
                    let mut v = [0; 4];
                    for (i, x) in v.iter_mut().enumerate() {
                        *x = p.mem.read_u64(a[1] + i as u64 * 8)?;
                    }
                    if v[1] >= 1_000_000 || v[3] >= 1_000_000 {
                        return err(EINVAL);
                    }
                    new = Some((v[0] * S + v[1] * 1000, v[2] * S + v[3] * 1000));
                }
                let out = if nr == 36 { a[1] } else { a[2] };
                if out != 0 {
                    let l = left(&old);
                    for (i, x) in [old.interval / S, old.interval % S / 1000, l / S, l % S / 1000].iter().enumerate() {
                        p.mem.write_u64(out + i as u64 * 8, *x)?;
                    }
                }
                if let Some((interval, value)) = new {
                    p.alarms.remove(&id);
                    if value != 0 {
                        p.alarms.insert(id, Alarm { next: now + value, interval, signo, ..Alarm::default() });
                        self.due_at(now + value);
                    }
                }
                Ok(Sys::Ret(0))
            }
            222 => {
                // timer_create(clock, sigevent { value, signo, notify, tid }, id *)
                let mut t = Alarm { signo: 14, realtime: a[0] == 0, ..Alarm::default() };
                let id = (0..).find(|i| !p.alarms.contains_key(i)).unwrap();
                t.value = id as u64;
                if a[1] != 0 {
                    t.value = p.mem.read_u64(a[1])?;
                    let notify = p.mem.read_u32(a[1] + 12)?;
                    t.signo = if notify == 1 { 0 } else { p.mem.read_u32(a[1] + 8)? };
                    if notify == 4 {
                        t.tid = Some(p.mem.read_u32(a[1] + 16)?);
                    }
                    if t.signo > 64 {
                        return err(EINVAL);
                    }
                }
                p.mem.write_u32(a[2], id as u32)?;
                p.alarms.insert(id, t);
                Ok(Sys::Ret(0))
            }
            223 | 224 => {
                // timer_settime(id, flags, new, old) / timer_gettime(id, cur)
                let id = a[0] as i32;
                let old = *p.alarms.get(&id).filter(|_| id >= 0).ok_or(EINVAL)?;
                let out = if nr == 224 { a[1] } else { a[3] };
                let new = if nr == 223 { Some((Self::timespec(&mut p.mem, a[2])?, Self::timespec(&mut p.mem, a[2] + 16)?)) } else { None };
                if out != 0 {
                    let l = left(&old);
                    for (i, x) in [old.interval / S, old.interval % S, l / S, l % S].iter().enumerate() {
                        p.mem.write_u64(out + i as u64 * 8, *x)?;
                    }
                }
                if let Some((interval, value)) = new {
                    let base = if old.realtime { self.epoch_base_s * S } else { 0 };
                    let next = match value {
                        0 => 0,
                        v if a[1] & 1 != 0 => v.saturating_sub(base).max(1),
                        v => now + v,
                    };
                    p.alarms.insert(id, Alarm { next, interval, overrun: 0, ..old });
                    if next != 0 {
                        self.due_at(next);
                    }
                }
                Ok(Sys::Ret(0))
            }
            225 => Ok(Sys::Ret(i64::from(p.alarms.get(&(a[0] as i32)).ok_or(EINVAL)?.overrun))),
            226 => p.alarms.remove(&(a[0] as i32)).filter(|_| a[0] as i32 >= 0).map(|_| Sys::Ret(0)).ok_or(EINVAL),
            _ => err(ENOSYS),
        }
    }

    /// Alarms that are due send their signal.
    pub(super) fn fire_alarms(&mut self) {
        let now = self.now_ns;
        for p in self.procs.values_mut() {
            for (&id, t) in p.alarms.iter_mut().filter(|(_, t)| t.next != 0 && t.next <= now) {
                let missed = if t.interval == 0 { 0 } else { (now - t.next) / t.interval };
                t.overrun = missed as u32;
                t.next = if t.interval == 0 { 0 } else { t.next + (missed + 1) * t.interval };
                let info = if id < 0 { SigInfo::kernel(t.signo) } else { SigInfo { signo: t.signo, code: -2, pid: id as u32, uid: t.overrun, value: t.value, errno: 0 } };
                if t.signo != 0 {
                    self.deferred.push((p.pid, t.tid, info));
                }
            }
        }
    }
}

/// `struct rusage` from CPU time and peak memory (in KiB).
pub(super) fn rusage(cpu_ns: u64, rss_kb: u64) -> [u8; 144] {
    let mut b = [0u8; 144];
    b[0..8].copy_from_slice(&(cpu_ns / 1_000_000_000).to_le_bytes());
    b[8..16].copy_from_slice(&(cpu_ns % 1_000_000_000 / 1000).to_le_bytes());
    b[32..40].copy_from_slice(&rss_kb.to_le_bytes());
    b
}
