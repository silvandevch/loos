//! Terminals. Each is a pair: programs have the slave (`/dev/pts/N`), with a line discipline that edits lines, echoes and
//! turns Ctrl+C into a signal; the master belongs to a terminal emulator, which is another program (`/dev/ptmx`) or the
//! LoOS desktop. Terminal 0 is the console: what programs print there goes to the system log.

use super::*;

const ICANON: u32 = 2;
const ECHO: u32 = 8;
const ISIG: u32 = 1;
const BUFFER: usize = 64 << 10;
const SIGHUP: u32 = 1;
const SIGINT: u32 = 2;
const SIGQUIT: u32 = 3;
const SIGTSTP: u32 = 20;
const SIGTTIN: u32 = 21;
const SIGWINCH: u32 = 28;

pub(super) struct Tty {
    pub(super) termios: [u8; 36],
    /// The line being typed, in canonical mode.
    line: Vec<u8>,
    /// What programs can read; in canonical mode, `lines` says where each line ends (an empty one is end of file).
    pub(super) input: VecDeque<u8>,
    lines: VecDeque<usize>,
    /// What the master can read.
    pub(super) out: VecDeque<u8>,
    /// Rows, columns.
    pub(super) size: (u16, u16),
    pub(super) masters: usize,
    pub(super) slaves: usize,
    /// Packet mode: what the master reads begins with a byte that says what it is (0: output). VTE's terminals want it.
    packet: bool,
    /// The master is a window of the desktop.
    pub(super) desktop: bool,
    /// A slave was open once: a master read then ends when none is left.
    used: bool,
    /// Foreground process group and session.
    pub(super) fg: Pid,
    sid: Pid,
    /// Moves with every change, for edge-triggered epoll.
    pub(super) gen: u64,
}

impl Tty {
    pub(super) fn new() -> Self {
        Tty { termios: cooked_termios(), line: Vec::new(), input: VecDeque::new(), lines: VecDeque::new(), out: VecDeque::new(), size: (24, 80), masters: 0, slaves: 0, packet: false, desktop: false, used: false, fg: 0, sid: 0, gen: 0 }
    }
    fn flag(&self, word: usize) -> u32 {
        u32::from_le_bytes(self.termios[word * 4..word * 4 + 4].try_into().unwrap())
    }
    fn local(&self, bits: u32) -> bool {
        self.flag(3) & bits != 0
    }
    fn cc(&self, i: usize) -> u8 {
        self.termios[17 + i]
    }
    pub(super) fn readable(&self) -> bool {
        if self.local(ICANON) { !self.lines.is_empty() } else { !self.input.is_empty() }
    }
    fn echo(&mut self, b: u8) {
        match b {
            b'\n' => self.output(b"\n"),
            b'\t' => self.out.push_back(b),
            0..=31 => self.out.extend([b'^', b + 64]),
            _ => self.out.push_back(b),
        }
    }
    /// Program output on its way to the screen: a newline also returns the carriage.
    pub(super) fn output(&mut self, data: &[u8]) {
        let crlf = self.flag(1) & 5 == 5; // OPOST | ONLCR
        for &b in data {
            if b == b'\n' && crlf {
                self.out.push_back(b'\r');
            }
            self.out.push_back(b);
        }
        self.gen += 1;
    }
    fn end_line(&mut self) {
        self.lines.push_back(self.line.len());
        self.input.extend(self.line.drain(..));
    }
    fn erase(&mut self) -> bool {
        let Some(b) = self.line.pop() else { return false };
        // One character may be several bytes of UTF-8.
        if b & 0xc0 == 0x80 {
            while self.line.pop().is_some_and(|b| b & 0xc0 == 0x80) {}
        }
        if self.local(ECHO) {
            self.out.extend(if b < 32 { &b"\x08 \x08\x08 \x08"[..] } else { b"\x08 \x08" });
        }
        true
    }
    /// Typed bytes. Returns the signals for the foreground group.
    pub(super) fn typed(&mut self, data: &[u8]) -> Vec<u32> {
        let mut signals = Vec::new();
        self.gen += 1;
        for &b in data {
            let iflag = self.flag(0);
            let b = match b {
                b'\r' if iflag & 0x80 != 0 => continue,     // IGNCR
                b'\r' if iflag & 0x100 != 0 => b'\n',       // ICRNL
                b'\n' if iflag & 0x40 != 0 => b'\r',        // INLCR
                b => b,
            };
            if self.local(ISIG) && b != 0 {
                if let Some(s) = [(0, SIGINT), (1, SIGQUIT), (10, SIGTSTP)].iter().find(|(i, _)| self.cc(*i) == b) {
                    if !self.local(0x80) {
                        self.line.clear();
                        self.input.clear();
                        self.lines.clear();
                    }
                    if self.local(ECHO) {
                        self.echo(b);
                    }
                    signals.push(s.1);
                    continue;
                }
            }
            if !self.local(ICANON) {
                self.input.push_back(b);
                if self.local(ECHO) {
                    self.echo(b);
                }
                continue;
            }
            if b != 0 && b == self.cc(2) {
                self.erase();
            } else if b != 0 && b == self.cc(3) {
                while self.erase() {}
            } else if b != 0 && b == self.cc(14) {
                while self.line.last() == Some(&b' ') && self.erase() {}
                while self.line.last().is_some_and(|c| *c != b' ') && self.erase() {}
            } else if b != 0 && b == self.cc(4) {
                self.end_line();
            } else {
                self.line.push(b);
                if self.local(ECHO) || b == b'\n' && self.local(0x40) {
                    self.echo(b);
                }
                if b == b'\n' {
                    self.end_line();
                }
            }
        }
        signals
    }
    /// Up to `max` bytes for a program; in canonical mode at most one line (None: nothing there).
    fn take(&mut self, max: usize) -> Option<Vec<u8>> {
        if !self.readable() {
            return None;
        }
        self.gen += 1;
        let n = if self.local(ICANON) {
            let line = self.lines.front_mut().unwrap();
            let n = max.min(*line);
            *line -= n;
            if *line == 0 {
                self.lines.pop_front();
            }
            n
        } else {
            self.lines.clear();
            max.min(self.input.len())
        };
        Some(self.input.drain(..n).collect())
    }
    fn set_termios(&mut self, t: [u8; 36]) {
        let was = self.local(ICANON);
        self.termios = t;
        if was && !self.local(ICANON) {
            let line = core::mem::take(&mut self.line); // a half-typed line is released
            self.input.extend(line);
            self.lines.clear();
        } else if !was && self.local(ICANON) && !self.input.is_empty() {
            self.lines.push_back(self.input.len());
        }
    }
}

impl<F: LinFs> LinSystem<F> {
    // ---------------------------------------------------------------- for the desktop

    /// A terminal whose master the caller keeps, `size` in rows and columns.
    pub fn open_terminal(&mut self, size: (u16, u16)) -> usize {
        let i = self.new_tty();
        (self.ttys[i].masters, self.ttys[i].desktop) = (1, true);
        self.ttys[i].size = size;
        i
    }
    /// What programs printed on terminal `i` since the last call.
    pub fn terminal_output(&mut self, i: usize) -> Vec<u8> {
        let out: Vec<u8> = self.ttys[i].out.drain(..).collect();
        if !out.is_empty() {
            self.wake_on(Wait::Tty(i));
            self.drain();
        }
        out
    }
    /// Keys typed on terminal `i`.
    pub fn terminal_input(&mut self, i: usize, data: &[u8]) {
        self.tty_typed(i, data);
        self.drain();
    }
    /// The terminal's window changed.
    pub fn terminal_resize(&mut self, i: usize, size: (u16, u16)) {
        if core::mem::replace(&mut self.ttys[i].size, size) != size {
            let fg = self.ttys[i].fg;
            self.signal_group(None, fg, SigInfo::kernel(SIGWINCH));
            self.drain();
        }
    }
    /// The terminal's window closed: its programs are told to end.
    pub fn close_terminal(&mut self, i: usize) {
        self.ttys[i].masters = 0;
        self.hang_up(i);
        self.drain();
    }
    /// Feed console input (unblocks readers of the console).
    pub fn console_feed(&mut self, data: &[u8]) {
        let t = &mut self.ttys[0];
        t.input.extend(data);
        t.lines.push_back(data.len());
        self.wake_on(Wait::Tty(0));
        self.drain();
    }
    /// Keys typed on the console.
    pub fn tty_input(&mut self, data: &[u8]) {
        self.terminal_input(0, data);
    }

    // ---------------------------------------------------------------- inside

    pub(super) fn new_tty(&mut self) -> usize {
        // A pair nobody holds any more gives its number to the next one.
        let free = (1..self.ttys.len()).find(|&i| self.ttys[i].masters == 0 && self.ttys[i].slaves == 0);
        let i = free.unwrap_or(self.ttys.len());
        if free.is_some() { self.ttys[i] = Tty::new() } else { self.ttys.push(Tty::new()) }
        i
    }

    fn tty_typed(&mut self, i: usize, data: &[u8]) {
        for sig in self.ttys[i].typed(data) {
            let fg = self.ttys[i].fg;
            self.signal_group(None, fg, SigInfo::kernel(sig));
        }
        self.tty_changed(i);
    }

    fn tty_changed(&mut self, i: usize) {
        self.wake_on(Wait::Tty(i));
        self.wake_on(Wait::Ptm(i));
        if i == 0 {
            let out: Vec<u8> = self.ttys[0].out.drain(..).filter(|b| *b != b'\r').collect();
            self.console_out.extend(out);
        }
    }

    fn hang_up(&mut self, i: usize) {
        let (sid, fg) = (self.ttys[i].sid, self.ttys[i].fg);
        if sid != 0 {
            self.deferred.push((sid, None, SigInfo::kernel(SIGHUP)));
        }
        if fg != 0 && fg != sid {
            self.signal_group(None, fg, SigInfo::kernel(SIGHUP));
        }
        self.tty_changed(i);
    }

    /// One end was closed.
    pub(super) fn tty_released(&mut self, i: usize, master: bool) {
        let t = &mut self.ttys[i];
        t.gen += 1;
        if master {
            t.masters -= 1;
            if t.masters == 0 {
                self.hang_up(i);
            }
        } else {
            t.slaves -= 1;
            self.tty_changed(i);
        }
    }

    /// A session leader ended: its terminal is free and the programs on it are told.
    pub(super) fn session_over(&mut self, p: &Process) {
        let Some(i) = p.ctty.filter(|&i| self.ttys[i].sid == p.pid) else { return };
        let fg = self.ttys[i].fg;
        if i != 0 && fg != p.pgid {
            self.signal_group(None, fg, SigInfo::kernel(SIGHUP));
        }
        (self.ttys[i].sid, self.ttys[i].fg) = (0, 0);
        for q in self.procs.values_mut().filter(|q| q.sid == p.pid) {
            q.ctty = None;
        }
    }

    /// Makes terminal `i` the controlling one of `p`'s session.
    pub(super) fn take_terminal(&mut self, p: &mut Process, i: usize) {
        p.ctty = Some(i);
        self.ttys[i].sid = p.sid;
        self.ttys[i].fg = p.pgid;
    }

    /// `/dev/ptmx`, `/dev/pts/N`, `/dev/tty`.
    pub(super) fn open_tty(&mut self, p: &mut Process, abs: &str, flags: u32) -> Option<Result<FileRef, i64>> {
        if matches!(abs, "/dev/ptmx" | "/dev/pts/ptmx") {
            let i = self.new_tty();
            return Some(Ok(self.new_fd(FKind::Ptm(i), flags)));
        }
        let i = match abs {
            "/dev/tty" => match p.ctty {
                Some(i) => i,
                None => return Some(err(6)), // ENXIO
            },
            "/dev/console" => 0,
            _ => {
                let i: usize = abs.strip_prefix("/dev/pts/")?.parse().ok()?;
                if i == 0 || i >= self.ttys.len() || self.ttys[i].masters == 0 {
                    return Some(err(ENOENT));
                }
                i
            }
        };
        if p.sid == p.pid && p.ctty.is_none() && flags & 0o400 == 0 && self.ttys[i].sid == 0 && i != 0 {
            self.take_terminal(p, i);
        }
        Some(Ok(self.new_fd(FKind::Tty(i), flags)))
    }

    /// The numbers of the terminals in `/dev/pts`.
    pub(super) fn pts(&self) -> Vec<usize> {
        (1..self.ttys.len()).filter(|&i| self.ttys[i].masters > 0).collect()
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn tty_read(&mut self, p: &mut Process, tid: Pid, nr: u64, a: [u64; 6], i: usize, buf: u64, count: usize, nonblock: bool) -> Result<Sys, i64> {
        if p.ctty == Some(i) && self.ttys[i].fg != 0 && self.ttys[i].fg != p.pgid && i != 0 {
            // A background job that wants input stops until it is in the foreground.
            if p.acts[SIGTTIN as usize].handler == 1 {
                return err(EIO);
            }
            let group = p.pgid;
            self.signal_group(Some(p), group, SigInfo::kernel(SIGTTIN));
            return Ok(self.block(tid, Wait::Tty(i), nr, a, None, true));
        }
        if let Some(data) = self.ttys[i].take(count) {
            p.mem.write(buf, &data)?;
            self.wake_on(Wait::Ptm(i));
            return Ok(Sys::Ret(data.len() as i64));
        }
        let t = &self.ttys[i];
        if i == 0 && self.stdin_eof || i != 0 && t.masters == 0 {
            return Ok(Sys::Ret(0));
        }
        let (min, time) = (t.cc(6), t.cc(5));
        let resumed = self.threads.get_mut(&tid).and_then(|t| t.resume_deadline.take());
        let raw = !self.ttys[i].local(ICANON);
        if raw && min == 0 && (time == 0 || resumed.is_some_and(|d| d <= self.now_ns)) {
            return Ok(Sys::Ret(0));
        }
        if nonblock {
            return err(EAGAIN);
        }
        let until = resumed.or((raw && min == 0).then(|| self.now_ns + u64::from(time) * 100_000_000));
        Ok(self.block(tid, Wait::Tty(i), nr, a, until, true))
    }

    pub(super) fn ptm_read(&mut self, tid: Pid, nr: u64, a: [u64; 6], i: usize, count: usize, nonblock: bool) -> Result<Result<Vec<u8>, Sys>, i64> {
        let t = &mut self.ttys[i];
        if t.out.is_empty() {
            if t.used && t.slaves == 0 {
                return err(EIO);
            }
            if nonblock {
                return err(EAGAIN);
            }
            return Ok(Err(self.block(tid, Wait::Ptm(i), nr, a, None, true)));
        }
        t.gen += 1;
        let head = usize::from(t.packet);
        let n = count.saturating_sub(head).min(t.out.len());
        let data = core::iter::repeat_n(0, head).chain(t.out.drain(..n)).collect();
        self.wake_on(Wait::Tty(i));
        Ok(Ok(data))
    }

    /// A program prints on terminal `i`: how much was taken, or None while the master does not read.
    pub(super) fn tty_write(&mut self, i: usize, data: &[u8]) -> Result<Option<usize>, i64> {
        if i != 0 && self.ttys[i].masters == 0 {
            return err(EIO);
        }
        let room = BUFFER.saturating_sub(self.ttys[i].out.len());
        if room == 0 && i != 0 {
            return Ok(None);
        }
        let n = if i == 0 { data.len() } else { room.min(data.len()) };
        self.ttys[i].output(&data[..n]);
        self.tty_changed(i);
        Ok(Some(n))
    }

    pub(super) fn ptm_write(&mut self, i: usize, data: &[u8]) {
        self.tty_typed(i, data);
    }

    pub(super) fn slave_opened(&mut self, i: usize) {
        self.ttys[i].slaves += 1;
        self.ttys[i].used = true;
    }

    /// Terminal ioctls on either end; None: not one of them.
    pub(super) fn tty_ioctl(&mut self, p: &mut Process, i: usize, master: bool, req: u64, arg: u64) -> Option<Result<Sys, i64>> {
        Some(self.tty_ioctl_inner(p, i, master, req, arg).and_then(|r| r.ok_or(ENOTTY)).map(|()| Sys::Ret(0)))
    }

    fn tty_ioctl_inner(&mut self, p: &mut Process, i: usize, master: bool, req: u64, arg: u64) -> Result<Option<()>, i64> {
        match req as u32 {
            0x5401 => p.mem.write(arg, &self.ttys[i].termios)?,
            0x5402..=0x5404 => {
                let mut t = [0u8; 36];
                p.mem.read(arg, &mut t)?;
                if req == 0x5404 {
                    self.ttys[i].input.clear();
                    self.ttys[i].lines.clear();
                }
                self.ttys[i].set_termios(t);
                self.tty_changed(i);
            }
            // TCGETS2, TCSETS2..: the same with two speeds behind it
            0x802c_542a => {
                p.mem.write(arg, &self.ttys[i].termios)?;
                p.mem.write_u32(arg + 36, 38400)?;
                p.mem.write_u32(arg + 40, 38400)?;
            }
            0x402c_542b..=0x402c_542d => return self.tty_ioctl_inner(p, i, master, 0x5402 + (req - 0x402c_542b), arg),
            0x5409 | 0x540a | 0x5425 => {} // TCSBRK, TCXONC, TCSBRKP
            0x540b => {
                // TCFLSH: 0 input, 1 output, 2 both
                if arg != 1 {
                    self.ttys[i].input.clear();
                    self.ttys[i].lines.clear();
                }
                if arg != 0 {
                    self.ttys[i].out.clear();
                }
            }
            0x540e => {
                // TIOCSCTTY
                if p.sid != p.pid || self.ttys[i].sid != 0 && self.ttys[i].sid != p.sid && arg != 1 {
                    return err(EPERM);
                }
                self.take_terminal(p, i);
            }
            0x540f | 0x5429 => {
                let group = self.pid_for(p, if req == 0x540f { self.ttys[i].fg } else { self.ttys[i].sid });
                p.mem.write_u32(arg, group)?;
            }
            0x5410 => {
                let group = p.mem.read_u32(arg)?;
                self.ttys[i].fg = Self::group_seen(p, group);
                self.wake_on(Wait::Tty(i)); // a job brought to the foreground reads on
            }
            0x5411 => p.mem.write_u32(arg, self.ttys[i].out.len() as u32)?,
            0x5413 => {
                let (r, c) = self.ttys[i].size;
                let (r, c) = (r.to_le_bytes(), c.to_le_bytes());
                p.mem.write(arg, &[r[0], r[1], c[0], c[1], 0, 0, 0, 0])?;
            }
            0x5414 => {
                let v = p.mem.read_u32(arg)?;
                let size = (v as u16, (v >> 16) as u16);
                if core::mem::replace(&mut self.ttys[i].size, size) != size {
                    let fg = self.ttys[i].fg;
                    self.signal_group(Some(p), fg, SigInfo::kernel(SIGWINCH));
                }
            }
            0x5422 => p.ctty = None,
            0x541b => {
                let t = &self.ttys[i];
                p.mem.write_u32(arg, if master { t.out.len() } else if t.readable() { t.input.len() } else { 0 } as u32)?;
            }
            0x8004_5430 if master => p.mem.write_u32(arg, i as u32)?, // TIOCGPTN
            0x4004_5431 if master => {}                               // TIOCSPTLCK: never locked
            0x8004_5439 if master => p.mem.write_u32(arg, 0)?,
            0x5420 if master => self.ttys[i].packet = p.mem.read_u32(arg)? != 0, // TIOCPKT
            0x8004_5438 if master => p.mem.write_u32(arg, self.ttys[i].packet.into())?,
            _ => return Ok(None),
        }
        Ok(Some(()))
    }
}
