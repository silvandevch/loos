//! I/O multiplexing and counters for the Linux layer: real readiness for `poll`/`ppoll`/`select`/`pselect6`/`epoll_*`,
//! `eventfd`, and the small credential calls glibc startup makes. Waiting uses [`Wait::Poll`]: a blocked poller is re-run
//! after every syscall and network poll, with its original deadline.

use super::*;

fn ok(v: i64) -> Result<Sys, i64> {
    Ok(Sys::Ret(v))
}

const POLLIN: u16 = 1;
const POLLOUT: u16 = 4;
const POLLERR: u16 = 8;
const POLLHUP: u16 = 0x10;
const POLLNVAL: u16 = 0x20;

const EPOLLIN: u32 = 1;
const EPOLLOUT: u32 = 4;
const EPOLLERR: u32 = 8;
const EPOLLHUP: u32 = 0x10;
const EPOLLRDHUP: u32 = 0x2000;
const EPOLLONESHOT: u32 = 1 << 30;
const EPOLLET: u32 = 1 << 31;

/// What a file descriptor can do right now.
#[derive(Clone, Copy, Default)]
struct Ready {
    read: bool,
    write: bool,
    hup: bool,
    err: bool,
}

impl<F: LinFs> LinSystem<F> {
    fn sock_ready(&mut self, i: usize) -> Ready {
        let (tcp, udp, listening, peer, rx_empty, peer_closed) = {
            let s = &self.socks[i];
            (s.tcp, s.udp, s.listening, s.peer, s.rx.is_empty(), s.peer_closed)
        };
        if let Some(h) = tcp {
            let Some(net) = self.stack_mut() else { return Ready { hup: true, ..Ready::default() } };
            let st = net.tcp_state(h);
            let failed = net.tcp_failure(h).is_some();
            let eof = net.tcp_eof(h);
            let open = matches!(st, Some(State::Established | State::CloseWait));
            return Ready { read: net.tcp_pending(h) || eof || failed, write: open || failed, hup: eof || st == Some(State::Closed), err: failed };
        }
        if let Some(h) = udp {
            let pending = self.stack_mut().is_some_and(|n| n.udp_pending(h));
            return Ready { read: pending, write: true, ..Ready::default() };
        }
        if listening {
            return Ready { read: !self.socks[i].backlog.is_empty(), ..Ready::default() };
        }
        match peer {
            None => Ready { write: true, hup: true, ..Ready::default() },
            Some(pe) => Ready {
                read: !rx_empty || peer_closed,
                write: !self.socks[i].shut && (self.socks[i].hup || PIPE_CAP > self.socks[pe].rx.len()),
                hup: self.socks[i].hup || peer_closed && self.socks[i].shut,
                err: false,
            },
        }
    }

    /// What `f` can do for thread `tid` of `p` now; the poll being served will also wait for it.
    fn readiness(&mut self, p: &Process, tid: Pid, f: &FileRef) -> Ready {
        let read = |read| Ready { read, ..Ready::default() };
        let key = match f.borrow().kind {
            FKind::Tty(i) => Wait::Tty(i),
            FKind::Ptm(i) => Wait::Ptm(i),
            FKind::PipeR(i) | FKind::PipeW(i) => Wait::Pipe(i),
            FKind::EventFd(i) => Wait::Event(i),
            FKind::Sock(i) => Wait::Sock(i),
            FKind::TimerFd(i) => Wait::Timer(i),
            FKind::SignalFd(_) => Wait::Signal,
            FKind::Notify(i) => Wait::Notify(i),
            FKind::PidFd(pid) => Wait::Process(pid),
            FKind::Epoll(i) => Wait::Epoll(i),
            FKind::SyncFile(_) => Wait::Gpu,
            FKind::Pcm(ref s) => Wait::Sound(s.borrow().id),
            FKind::SndControl => return Ready::default(),
            _ => return Ready { read: true, write: true, ..Ready::default() },
        };
        self.polled.push(key);
        match key {
            Wait::Tty(i) => {
                let t = &self.ttys[i];
                let gone = i != 0 && t.masters == 0;
                Ready { read: t.readable() || gone || i == 0 && self.stdin_eof, write: true, hup: gone, err: false }
            }
            Wait::Ptm(i) => {
                let t = &self.ttys[i];
                Ready { read: !t.out.is_empty(), write: true, hup: t.slaves == 0 && t.gen > 0, err: false }
            }
            Wait::Pipe(i) => {
                let q = &self.pipes[i];
                if matches!(f.borrow().kind, FKind::PipeR(_)) {
                    let over = q.writers == 0 && q.seen_w;
                    Ready { hup: over, ..read(!q.buf.is_empty() || over) }
                } else {
                    let broken = q.readers == 0 && q.seen_r;
                    Ready { write: broken || q.buf.len() + 4096 <= PIPE_CAP, err: broken, ..Ready::default() }
                }
            }
            Wait::Gpu => {
                self.due_at(self.now_ns + 100_000);
                let FKind::SyncFile(fences) = &f.borrow().kind else { return Ready::default() };
                read(self.fences_done(fences))
            }
            Wait::Sound(_) => {
                let FKind::Pcm(s) = &f.borrow().kind else { return Ready::default() };
                let (write, err) = s.borrow().ready();
                Ready { write, err, ..Ready::default() }
            }
            Wait::Event(i) => Ready { write: self.eventfds[i].0 < u64::MAX - 1, ..read(self.eventfds[i].0 > 0) },
            Wait::Sock(i) => self.sock_ready(i),
            Wait::Timer(i) => read(self.timers[i].next != 0 && self.now_ns >= self.timers[i].next),
            Wait::Signal => {
                let FKind::SignalFd(mask) = f.borrow().kind else { return Ready::default() };
                read((p.pending | self.threads.get(&tid).map_or(0, |t| t.pending)) & mask != 0)
            }
            Wait::Notify(i) => read(!self.notifies[i].events.is_empty()),
            Wait::Process(pid) => read(self.procs.get(&pid).is_none_or(|q| q.exit.is_some()) && pid != p.pid),
            Wait::Epoll(i) => read(!self.epoll_scan(p, tid, i, 1).is_empty()),
            _ => Ready::default(),
        }
    }

    /// What epoll set `ep` has to report, at most `max`: (entry, events, data).
    fn epoll_scan(&mut self, p: &Process, tid: Pid, ep: usize, max: usize) -> Vec<(usize, u32, u64)> {
        self.epolls[ep].retain(|e| e.4.strong_count() > 0); // closed files report nothing
        let mut hits = Vec::new();
        for idx in 0..self.epolls[ep].len() {
            let (_, want, data, seen, ref file) = self.epolls[ep][idx];
            let Some(f) = file.upgrade().filter(|_| want & !(EPOLLET | EPOLLONESHOT) != 0) else { continue };
            let r = self.readiness(p, tid, &f);
            // EPOLLET: only report when something happened since the last report.
            if want & EPOLLET != 0 && self.activity(&f) == seen {
                continue;
            }
            let mut ev = 0;
            if r.read {
                ev |= want & (EPOLLIN | 0x40); // EPOLLRDNORM
            }
            if r.write {
                ev |= want & (EPOLLOUT | 0x100); // EPOLLWRNORM
            }
            if r.err {
                ev |= EPOLLERR;
            }
            if r.hup {
                ev |= EPOLLHUP;
            }
            if want & EPOLLRDHUP != 0 && matches!(f.borrow().kind, FKind::Sock(i) if self.socks[i].peer_closed || r.hup) {
                ev |= EPOLLRDHUP;
            }
            if ev != 0 {
                hits.push((idx, ev, data));
                if hits.len() == max {
                    break;
                }
            }
        }
        hits
    }

    fn poll_revents(&mut self, p: &Process, tid: Pid, fd: i32, want: u16) -> u16 {
        if fd < 0 {
            return 0;
        }
        let Some(ent) = p.fds.get(&fd) else { return POLLNVAL };
        let f = ent.file.clone();
        let r = self.readiness(p, tid, &f);
        let mut rev = 0;
        if r.read {
            rev |= want & (POLLIN | 0x40);
        }
        if r.write {
            rev |= want & (POLLOUT | 0x100);
        }
        if want & 0x2000 != 0 && matches!(f.borrow().kind, FKind::Sock(i) if self.socks[i].peer_closed) {
            rev |= 0x2000; // POLLRDHUP
        }
        if r.err {
            rev |= POLLERR;
        }
        if r.hup {
            rev |= POLLHUP;
        }
        rev
    }

    /// Absolute deadline for a wait, reusing the one a wake-up carried over. `rel_ns` of `None` waits forever.
    fn wait_deadline(&mut self, tid: Pid, rel_ns: Option<u64>) -> Option<u64> {
        let resumed = self.threads.get_mut(&tid).and_then(|t| t.resume_deadline.take());
        resumed.or_else(|| rel_ns.map(|r| self.now_ns + r))
    }

    fn read_timespec_ns(mem: &mut UserMem, ptr: u64, usec: bool) -> Result<Option<u64>, i64> {
        if ptr == 0 {
            return Ok(None);
        }
        let (s, n) = (mem.read_u64(ptr)?, mem.read_u64(ptr + 8)?);
        Ok(Some(s.saturating_mul(1_000_000_000).saturating_add(if usec { n.saturating_mul(1000) } else { n })))
    }

    pub(super) fn sys_io(&mut self, p: &mut Process, tid: Pid, nr: u64, a: [u64; 6]) -> Result<Sys, i64> {
        self.polled.clear();
        // The signal mask to wait with: a pointer, or for pselect6 a pointer to one.
        let mask = match nr {
            271 => a[3],
            281 | 441 => a[4],
            270 if a[5] != 0 => p.mem.read_u64(a[5])?,
            _ => 0,
        };
        if mask != 0 {
            let mask = p.mem.read_u64(mask)?;
            self.temporary_mask(tid, mask);
        }
        match nr {
            // poll(fds, nfds, timeout_ms) / ppoll(fds, nfds, timespec*, sigmask, sz)
            7 | 271 => {
                let n = a[1].min(4096);
                let rel = if nr == 7 {
                    let ms = a[2] as i32;
                    (ms >= 0).then(|| ms as u64 * 1_000_000)
                } else {
                    Self::read_timespec_ns(&mut p.mem, a[2], false)?
                };
                let mut ready = 0;
                let mut revs = Vec::new();
                for i in 0..n {
                    let base = a[0] + i * 8;
                    let fd = p.mem.read_u32(base)? as i32;
                    let mut e = [0u8; 2];
                    p.mem.read(base + 4, &mut e)?;
                    let rev = self.poll_revents(p, tid, fd, u16::from_le_bytes(e));
                    ready += i64::from(rev != 0);
                    revs.push(rev);
                }
                let deadline = self.wait_deadline(tid, rel);
                if ready == 0 && rel != Some(0) && !deadline.is_some_and(|d| d <= self.now_ns) {
                    return Ok(self.block(tid, Wait::Poll, nr, a, deadline, true));
                }
                for (i, rev) in revs.iter().enumerate() {
                    p.mem.write(a[0] + i as u64 * 8 + 6, &rev.to_le_bytes())?;
                }
                ok(ready)
            }
            // select(n, r, w, x, timeval*) / pselect6(n, r, w, x, timespec*, sig)
            23 | 270 => {
                let nfds = (a[0] as usize).min(1024);
                let bytes = nfds.div_ceil(64) * 8;
                let mut sets: [Option<Vec<u8>>; 3] = [None, None, None];
                for (k, s) in sets.iter_mut().enumerate() {
                    if a[1 + k] != 0 {
                        *s = Some(p.mem.read_vec(a[1 + k], bytes)?);
                    }
                }
                let rel = Self::read_timespec_ns(&mut p.mem, a[4], nr == 23)?;
                let mut out: [Vec<u8>; 3] = [vec![0; bytes], vec![0; bytes], vec![0; bytes]];
                let mut count = 0i64;
                for fd in 0..nfds {
                    let (byte, bit) = (fd / 8, 1u8 << (fd % 8));
                    let want = |k: usize| sets[k].as_ref().is_some_and(|s| s[byte] & bit != 0);
                    if !(want(0) || want(1) || want(2)) {
                        continue;
                    }
                    let Some(ent) = p.fds.get(&(fd as i32)) else { return err(EBADF) };
                    let f = ent.file.clone();
                    let r = self.readiness(p, tid, &f);
                    for (k, hit) in [(0, r.read || r.hup), (1, r.write || r.err), (2, false)] {
                        if want(k) && hit {
                            out[k][byte] |= bit;
                            count += 1;
                        }
                    }
                }
                let deadline = self.wait_deadline(tid, rel);
                if count == 0 && rel != Some(0) && !deadline.is_some_and(|d| d <= self.now_ns) {
                    return Ok(self.block(tid, Wait::Poll, nr, a, deadline, true));
                }
                for k in 0..3 {
                    if sets[k].is_some() {
                        p.mem.write(a[1 + k], &out[k])?;
                    }
                }
                ok(count)
            }
            // epoll_create / epoll_create1
            213 | 291 => {
                self.epolls.push(Vec::new());
                let i = self.epolls.len() - 1;
                let f = self.new_fd(FKind::Epoll(i), 2);
                let fd = self.alloc_fd(p, 0)?;
                p.fds.insert(fd, FdEnt { file: f, cloexec: nr == 291 && a[0] & 0o2000000 != 0 });
                ok(fd as i64)
            }
            // epoll_ctl(epfd, op, fd, event*)
            233 => {
                let ep = match self.fd(p, a[0] as i32)?.borrow().kind {
                    FKind::Epoll(i) => i,
                    _ => return err(EINVAL),
                };
                let fd = a[2] as i32;
                let Some(file) = p.fds.get(&fd).map(|e| e.file.clone()) else { return err(EBADF) };
                let (events, data) = if a[1] == 2 { (0, 0) } else { (p.mem.read_u32(a[3])?, p.mem.read_u64(a[3] + 4)?) };
                let list = &mut self.epolls[ep];
                list.retain(|e| e.4.strong_count() > 0); // registrations of closed files are gone
                let pos = list.iter().position(|e| e.0 == fd && e.4.upgrade().is_some_and(|f| Rc::ptr_eq(&f, &file)));
                let weak = Rc::downgrade(&file);
                self.wake_on(Wait::Epoll(ep)); // whoever waits on the set looks at the new entry
                let list = &mut self.epolls[ep];
                match (a[1], pos) {
                    (1, Some(_)) => err(EEXIST),
                    (1, None) => {
                        list.push((fd, events, data, u64::MAX, weak));
                        ok(0)
                    }
                    (2, Some(i)) => {
                        list.remove(i);
                        ok(0)
                    }
                    (3, Some(i)) => {
                        list[i] = (fd, events, data, u64::MAX, weak); // re-armed: report current state again
                        ok(0)
                    }
                    _ => err(ENOENT),
                }
            }
            // epoll_wait / epoll_pwait(epfd, events*, max, timeout_ms)
            232 | 281 | 441 => {
                let ep = match self.fd(p, a[0] as i32)?.borrow().kind {
                    FKind::Epoll(i) => i,
                    _ => return err(EINVAL),
                };
                let max = (a[2] as i32).clamp(1, 1024) as usize;
                let ms = a[3] as i32;
                let rel = if nr == 441 { Self::read_timespec_ns(&mut p.mem, a[3], false)? } else { (ms >= 0).then(|| ms as u64 * 1_000_000) };
                self.polled.push(Wait::Epoll(ep));
                let hits = self.epoll_scan(p, tid, ep, max);
                let deadline = self.wait_deadline(tid, rel);
                if hits.is_empty() && rel != Some(0) && !deadline.is_some_and(|d| d <= self.now_ns) {
                    return Ok(self.block(tid, Wait::Poll, nr, a, deadline, true));
                }
                for (k, (idx, ev, data)) in hits.iter().enumerate() {
                    let at = a[1] + k as u64 * 12; // struct epoll_event is packed on x86-64
                    p.mem.write(at, &ev.to_le_bytes())?;
                    p.mem.write(at + 4, &data.to_le_bytes())?;
                    let f = self.epolls[ep][*idx].4.upgrade();
                    let act = f.map_or(0, |f| self.activity(&f));
                    let e = &mut self.epolls[ep][*idx];
                    if e.1 & EPOLLET != 0 {
                        e.3 = act;
                    }
                    if e.1 & EPOLLONESHOT != 0 {
                        e.1 = 0;
                    }
                }
                // Linux re-queues a reported level-triggered fd at the tail of the ready list, so a full batch
                // never starves the rest: scan from just past the last reported entry next time. (wineserver
                // asks for 128 events; with more than 128 busy clients the newest never got an answer.)
                if hits.len() >= max {
                    let after = hits.last().unwrap().0 + 1;
                    let n = self.epolls[ep].len();
                    self.epolls[ep].rotate_left(after.min(n));
                }
                ok(hits.len() as i64)
            }
            // eventfd / eventfd2(initval, flags)
            284 | 290 => {
                let flags = if nr == 290 { a[1] } else { 0 };
                if flags & !(1 | 0o4000 | 0o2000000) != 0 {
                    return err(EINVAL); // EFD_SEMAPHORE | EFD_NONBLOCK | EFD_CLOEXEC only
                }
                self.eventfds.push((a[0] & 0xffff_ffff, flags & 1 != 0));
                let i = self.eventfds.len() - 1;
                let f = self.new_fd(FKind::EventFd(i), if flags & 0o4000 != 0 { 0o4002 } else { 2 });
                let fd = self.alloc_fd(p, 0)?;
                p.fds.insert(fd, FdEnt { file: f, cloexec: flags & 0o2000000 != 0 });
                ok(fd as i64)
            }
            // timerfd_create(clock, flags): REALTIME (0), MONOTONIC (1), BOOTTIME (7) and *_ALARM variants
            283 => {
                if !matches!(a[0], 0 | 1 | 7 | 8 | 9) {
                    return err(EINVAL);
                }
                self.timers.push(Timer { next: 0, interval: 0, realtime: a[0] == 0 || a[0] == 8 });
                let i = self.timers.len() - 1;
                let f = self.new_fd(FKind::TimerFd(i), if a[1] & 0o4000 != 0 { 0o4000 } else { 0 });
                let fd = self.alloc_fd(p, 0)?;
                p.fds.insert(fd, FdEnt { file: f, cloexec: a[1] & 0o2000000 != 0 });
                ok(fd as i64)
            }
            // timerfd_settime(fd, flags, new, old) / timerfd_gettime(fd, cur)
            286 | 287 => {
                let i = match self.fd(p, a[0] as i32)?.borrow().kind {
                    FKind::TimerFd(i) => i,
                    _ => return err(EINVAL),
                };
                let ts = |v: u64| -> (u64, u64) { (v / 1_000_000_000, v % 1_000_000_000) };
                let cur = self.timers[i];
                let remain = if cur.next == 0 { 0 } else { cur.next.saturating_sub(self.now_ns).max(1) };
                let old = [ts(cur.interval).0, ts(cur.interval).1, ts(remain).0, ts(remain).1];
                let out = if nr == 287 { a[1] } else { a[3] };
                if out != 0 {
                    for (k, v) in old.iter().enumerate() {
                        p.mem.write_u64(out + k as u64 * 8, *v)?;
                    }
                }
                if nr == 286 {
                    let rd = |p: &mut Process, at: u64| -> Result<u64, i64> {
                        let (sec, ns) = (p.mem.read_u64(at)?, p.mem.read_u64(at + 8)?);
                        if ns >= 1_000_000_000 {
                            return Err(EINVAL);
                        }
                        Ok(sec.saturating_mul(1_000_000_000).saturating_add(ns))
                    };
                    let (interval, value) = (rd(p, a[2])?, rd(p, a[2] + 16)?);
                    let next = if value == 0 {
                        0
                    } else if a[1] & 1 != 0 {
                        // TFD_TIMER_ABSTIME: an absolute time on the timer's clock
                        let base = if self.timers[i].realtime { self.epoch_base_s.saturating_mul(1_000_000_000) } else { 0 };
                        value.saturating_sub(base).max(1)
                    } else {
                        self.now_ns + value
                    };
                    self.timers[i].next = next;
                    self.timers[i].interval = interval;
                    if next != 0 {
                        self.due_at(next);
                    }
                    self.wake_on(Wait::Timer(i));
                }
                ok(0)
            }
            253..=255 | 294 => self.sys_inotify(p, nr, a),
            // getresuid / getresgid
            118 | 120 => {
                let id = if nr == 118 { p.uid } else { p.gid };
                for at in &a[..3] {
                    p.mem.write_u32(*at, id)?;
                }
                ok(0)
            }
            // recvmmsg(fd, msgvec*, vlen, flags, timeout): waits for the first message only
            299 => {
                let mut got = 0i64;
                for i in 0..a[2].min(64) {
                    let m = a[1] + i * 64;
                    let flags = a[3] & !0x1_0000 | if got > 0 { 0x40 } else { 0 };
                    match self.dontwait(p, a[0], flags, |s, p| s.sys_socket_msg(p, tid, 47, [a[0], m, flags, 0, 0, 0])) {
                        Ok(Sys::Ret(n)) if n >= 0 => {
                            p.mem.write_u32(m + 56, n as u32)?;
                            got += 1;
                        }
                        Ok(Sys::Blocked) if got == 0 => {
                            let wait = self.last_wait(tid);
                            return Ok(self.block(tid, wait, nr, a, None, true));
                        }
                        r if got == 0 => return r,
                        _ => break,
                    }
                }
                ok(got)
            }
            // sendmmsg(fd, msgvec*, vlen, flags): each mmsghdr is a 56-byte msghdr plus a u32 length
            307 => {
                let mut sent = 0i64;
                for i in 0..a[2].min(64) {
                    let m = a[1] + i * 64;
                    match self.sys_socket_msg(p, tid, 46, [a[0], m, 0, a[3], 0, 0]) {
                        Ok(Sys::Ret(n)) if n >= 0 => {
                            p.mem.write_u32(m + 56, n as u32)?;
                            sent += 1;
                        }
                        Ok(r) if sent == 0 => return Ok(r),
                        Err(e) if sent == 0 => return Err(e),
                        _ => break,
                    }
                }
                ok(sent)
            }
            _ => err(ENOSYS),
        }
    }

    fn sys_socket_msg(&mut self, p: &mut Process, tid: Pid, nr: u64, a: [u64; 6]) -> Result<Sys, i64> {
        self.msg_socket(p, tid, nr, a)
    }
}
