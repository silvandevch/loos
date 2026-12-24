//! seccomp: a program gives up system calls, for itself and everything it starts. It hands over a filter in the byte code
//! of packet filters (classic BPF) that looks at the number and the arguments of a call and says what happens to it.
//! Browsers build the sandbox of their content processes from this.
use super::*;
use super::confine::CAP_SYS_ADMIN;
use super::signal::SigInfo;

/// `AUDIT_ARCH_*`: which system call table a number belongs to.
pub(super) const ARCH_X86_64: u32 = 0xc000_003e;
/// See [`ARCH_X86_64`]: calls made with `int 0x80`.
pub(super) const ARCH_I386: u32 = 0x4000_0003;

const KILL_PROCESS: u32 = 0x8000_0000;
const KILL_THREAD: u32 = 0;
const TRAP: u32 = 0x0003_0000;
const ERRNO: u32 = 0x0005_0000;
const TRACE: u32 = 0x7ff0_0000;
const LOG: u32 = 0x7ffc_0000;
const ALLOW: u32 = 0x7fff_0000;
const ACTION: u32 = 0xffff_0000;
const SIGSYS: u32 = 31;
/// Instructions in all filters of a thread together.
const MAX_TOTAL: usize = 32768;

#[derive(Clone, Copy, Debug)]
struct Insn {
    code: u16,
    jt: u8,
    jf: u8,
    k: u32,
}

/// The call a filter judges (`struct seccomp_data`), as the 32-bit words a filter loads.
type Data = [u32; 16];

fn data(nr: u64, arch: u32, ip: u64, a: &[u64; 6]) -> Data {
    let mut d = [0; 16];
    [d[0], d[1], d[2], d[3]] = [nr as u32, arch, ip as u32, (ip >> 32) as u32];
    for (i, v) in a.iter().enumerate() {
        [d[4 + 2 * i], d[5 + 2 * i]] = [*v as u32, (v >> 32) as u32];
    }
    d
}

/// A filter and the ones installed before it, which still count.
#[derive(Debug)]
pub struct Filter {
    code: Vec<Insn>,
    before: Option<Rc<Filter>>,
    /// 64-bit system calls that this filter and those before allow whatever their arguments are, as bits.
    always: [u64; 8],
}

impl Filter {
    /// Checks a program the way Linux does. After this, running it ends, and stays inside its memory.
    fn new(code: Vec<Insn>, before: Option<Rc<Filter>>) -> Result<Self, i64> {
        for (at, i) in code.iter().enumerate() {
            let left = code.len() - at - 1;
            let ok = match i.code {
                0x20 => i.k < 64 && i.k % 4 == 0,                       // A = data[k]
                0x80 | 0x81 | 0x00 | 0x01 => true,                      // A or X = length, constant
                0x60 | 0x61 | 0x02 | 0x03 => i.k < 16,                  // memory
                0x04 | 0x0c | 0x14 | 0x1c | 0x24 | 0x2c | 0x3c | 0x44 | 0x4c | 0x54 | 0x5c | 0x6c | 0x7c | 0x84 | 0xa4 | 0xac => true,
                0x34 => i.k != 0,                                       // A /= k
                0x64 | 0x74 => i.k < 32,                                // shifts
                0x05 => (i.k as usize) < left,                          // jumps go forward, and not past the end
                0x15 | 0x1d | 0x25 | 0x2d | 0x35 | 0x3d | 0x45 | 0x4d => usize::from(i.jt.max(i.jf)) < left,
                0x06 | 0x16 | 0x07 | 0x87 => true,                      // return, A <-> X
                _ => false,
            };
            if !ok {
                return err(EINVAL);
            }
        }
        if !matches!(code.last(), Some(Insn { code: 0x06 | 0x16, .. })) {
            return err(EINVAL);
        }
        let mut f = Filter { code, before, always: [0; 8] };
        for nr in 0..512u64 {
            let known = f.before.as_ref().is_none_or(|b| b.allows(nr));
            if known && f.run(&data(nr, ARCH_X86_64, 0, &[0; 6]), true).is_some_and(|v| v & ACTION == ALLOW) {
                f.always[nr as usize / 64] |= 1 << (nr % 64);
            }
        }
        Ok(f)
    }

    fn allows(&self, nr: u64) -> bool {
        self.always.get(nr as usize / 64).is_some_and(|w| w >> (nr % 64) & 1 != 0)
    }

    /// What this filter alone says. `number_only`: `None` if that depends on more than the number of the call.
    fn run(&self, d: &Data, number_only: bool) -> Option<u32> {
        let (mut a, mut x, mut m, mut at) = (0u32, 0u32, [0u32; 16], 0);
        loop {
            let i = self.code[at];
            at += 1;
            let v = if i.code & 8 != 0 { x } else { i.k }; // the operand of arithmetic and comparisons
            let mut jump = |yes: bool| at += usize::from(if yes { i.jt } else { i.jf });
            match i.code {
                0x20 if number_only && i.k >= 8 => return None,
                0x20 => a = d[i.k as usize / 4],
                0x80 => a = 64,
                0x81 => x = 64,
                0x00 => a = i.k,
                0x01 => x = i.k,
                0x60 => a = m[i.k as usize],
                0x61 => x = m[i.k as usize],
                0x02 => m[i.k as usize] = a,
                0x03 => m[i.k as usize] = x,
                0x04 | 0x0c => a = a.wrapping_add(v),
                0x14 | 0x1c => a = a.wrapping_sub(v),
                0x24 | 0x2c => a = a.wrapping_mul(v),
                0x34 | 0x3c => a = a.checked_div(v).unwrap_or(0),
                0x44 | 0x4c => a |= v,
                0x54 | 0x5c => a &= v,
                0x64 | 0x6c => a = a.wrapping_shl(v),
                0x74 | 0x7c => a = a.wrapping_shr(v),
                0x84 => a = a.wrapping_neg(),
                0xa4 | 0xac => a ^= v,
                0x05 => at += i.k as usize,
                0x15 | 0x1d => jump(a == v),
                0x25 | 0x2d => jump(a > v),
                0x35 | 0x3d => jump(a >= v),
                0x45 | 0x4d => jump(a & v != 0),
                0x07 => x = a,
                0x87 => a = x,
                0x06 => return Some(i.k),
                _ => return Some(a), // 0x16, the only one left
            }
        }
    }

    fn chain(&self) -> impl Iterator<Item = &Filter> {
        core::iter::successors(Some(self), |f| f.before.as_deref())
    }

    /// The strictest answer of all filters; of equal ones, that of the newest.
    fn judge(&self, d: &Data) -> u32 {
        self.chain().map(|f| f.run(d, false).unwrap_or(KILL_PROCESS)).reduce(|a, b| if ((b & ACTION) as i32) < (a & ACTION) as i32 { b } else { a }).unwrap_or(KILL_PROCESS)
    }
}

/// How a thread is confined.
#[derive(Clone, Debug, Default)]
pub enum Seccomp {
    /// Not at all.
    #[default]
    Off,
    /// `read`, `write`, `_exit` and `sigreturn` are left.
    Strict,
    /// Filters decide.
    Filter(Rc<Filter>),
}

impl Seccomp {
    /// As `prctl(PR_GET_SECCOMP)` and `/proc/PID/status` number them.
    pub(super) fn mode(&self) -> u32 {
        match self {
            Seccomp::Off => 0,
            Seccomp::Strict => 1,
            Seccomp::Filter(_) => 2,
        }
    }
}

impl<F: LinFs> LinSystem<F> {
    /// Asks the thread's filters about a call it makes. `Some`: the call does not happen, this does.
    pub(super) fn confine(&mut self, tid: Pid, nr: u64, arch: u32, a: &[u64; 6]) -> Option<Sys> {
        let t = self.threads.get_mut(&tid)?;
        let verdict = match &t.seccomp {
            Seccomp::Off => return None,
            Seccomp::Strict if arch == ARCH_X86_64 && matches!(nr, 0 | 1 | 15 | 60) => return None,
            Seccomp::Strict => {
                self.exit_process(self.threads[&tid].pid, 9);
                return Some(Sys::ProcessExit(9));
            }
            Seccomp::Filter(f) if arch == ARCH_X86_64 && f.allows(nr) => return None,
            Seccomp::Filter(f) => f.judge(&data(nr, arch, t.regs.rip, a)),
        };
        let mut refuse = |e: i64| {
            t.regs.rax = -e as u64;
            Some(Sys::Ret(-e))
        };
        match verdict & ACTION {
            ALLOW => None,
            ERRNO => refuse(i64::from(verdict & 0xffff).min(4095)),
            TRACE => refuse(ENOSYS), // nobody traces
            LOG => {
                self.console_out.extend(format!("lin: seccomp: [{tid}] {} (logged)\n", crate::syscalls_generated::syscall_name(nr)).as_bytes());
                None
            }
            TRAP => {
                // The handler finds the registers as they were at the call, and puts the result where it belongs.
                t.regs.rax = nr;
                let (ip, errno) = (t.regs.rip, verdict as u16);
                self.force_signal(tid, SigInfo { signo: SIGSYS, errno: i32::from(errno), code: 1, pid: ip as u32, uid: (ip >> 32) as u32, value: nr & 0xffff_ffff | u64::from(arch) << 32 });
                Some(Sys::Restored)
            }
            action => {
                let pid = t.pid;
                if action == KILL_THREAD && self.procs.get(&pid).is_some_and(|p| p.threads.len() > 1) {
                    return Some(self.syscall_inner(tid, 60, [u64::from(SIGSYS), 0, 0, 0, 0, 0]));
                }
                let name = crate::syscalls_generated::syscall_name(nr);
                self.console_out.extend(format!("lin: seccomp: [{tid}] ended for calling {name}#{nr}({:#x}, {:#x}, {:#x})\n", a[0], a[1], a[2]).as_bytes());
                let status = (SIGSYS | 0x80) as i32; // as Linux, which writes a core dump
                self.exit_process(pid, status);
                Some(Sys::ProcessExit(status))
            }
        }
    }

    /// `seccomp(op, flags, args)`; `prctl(PR_SET_SECCOMP)` comes here as well.
    pub(super) fn sys_seccomp(&mut self, p: &mut Process, tid: Pid, op: u64, flags: u64, args: u64) -> Result<Sys, i64> {
        const TSYNC: u64 = 1;
        const TSYNC_ESRCH: u64 = 16;
        match op {
            0 => {
                if flags != 0 || args != 0 {
                    return err(EINVAL);
                }
                let t = self.threads.get_mut(&tid).ok_or(ESRCH)?;
                if matches!(t.seccomp, Seccomp::Filter(_)) {
                    return err(EINVAL);
                }
                t.seccomp = Seccomp::Strict;
                Ok(Sys::Ret(0))
            }
            1 => {
                // LOG and SPEC_ALLOW (2, 4) change nothing here. NEW_LISTENER (8) is not there.
                if flags & !(TSYNC | 2 | 4 | TSYNC_ESRCH) != 0 {
                    return err(EINVAL);
                }
                let (len, at) = (p.mem.read_u32(args)? as usize & 0xffff, p.mem.read_u64(args + 8)?);
                if len == 0 || len > 4096 {
                    return err(EINVAL);
                }
                let t = self.threads.get(&tid).ok_or(ESRCH)?;
                if !t.no_new_privs && !p.may(CAP_SYS_ADMIN) {
                    return err(EACCES);
                }
                let before = match &t.seccomp {
                    Seccomp::Off => None,
                    Seccomp::Strict => return err(EINVAL),
                    Seccomp::Filter(f) => Some(f.clone()),
                };
                let raw = p.mem.read_vec(at, len * 8)?;
                let code = raw.chunks_exact(8).map(|c| Insn { code: u16::from_le_bytes([c[0], c[1]]), jt: c[2], jf: c[3], k: u32::from_le_bytes([c[4], c[5], c[6], c[7]]) }).collect();
                if len + before.iter().flat_map(|b| b.chain()).map(|f| f.code.len() + 4).sum::<usize>() > MAX_TOTAL {
                    return err(ENOMEM);
                }
                if flags & TSYNC != 0 {
                    // Every other thread must have come along so far.
                    let same = |t: &Thread| match (&t.seccomp, &before) {
                        (Seccomp::Off, _) => true,
                        (Seccomp::Filter(f), Some(b)) => b.chain().any(|c| core::ptr::eq(c, &**f)),
                        _ => false,
                    };
                    if let Some(other) = p.threads.iter().find(|t| self.threads.get(t).is_some_and(|t| !same(t))) {
                        return if flags & TSYNC_ESRCH != 0 { err(ESRCH) } else { Ok(Sys::Ret(i64::from(*other))) };
                    }
                }
                let filter = Rc::new(Filter::new(code, before)?);
                for id in if flags & TSYNC != 0 { p.threads.clone() } else { vec![tid] } {
                    if let Some(t) = self.threads.get_mut(&id) {
                        t.seccomp = Seccomp::Filter(filter.clone());
                        t.no_new_privs |= flags & TSYNC != 0;
                    }
                }
                Ok(Sys::Ret(0))
            }
            2 => match p.mem.read_u32(args)? {
                KILL_PROCESS | KILL_THREAD | TRAP | ERRNO | TRACE | LOG | ALLOW if flags == 0 => Ok(Sys::Ret(0)),
                _ if flags != 0 => err(EINVAL),
                _ => err(95), // EOPNOTSUPP
            },
            _ => err(EINVAL),
        }
    }

    /// `int 0x80`: the system calls of 32-bit Linux programs. Those themselves do not run here; what is served is what
    /// 64-bit programs need to run 32-bit code (Wine).
    pub fn syscall32(&mut self, tid: Pid, nr: u32, a: [u32; 6]) -> Sys {
        if let Some(r) = self.confine(tid, u64::from(nr), ARCH_I386, &a.map(u64::from)) {
            self.drain();
            return r;
        }
        let r = match nr {
            243 => self.set_thread_area(tid, u64::from(a[0])),
            _ => err(ENOSYS),
        };
        let v = r.map_or_else(|e| -e, |()| 0);
        if let Some(t) = self.threads.get_mut(&tid) {
            t.regs.rax = u64::from(v as u32);
        }
        Sys::Ret(v)
    }

    /// Defines one of the thread's own segments from a `struct user_desc`.
    fn set_thread_area(&mut self, tid: Pid, at: u64) -> Result<(), i64> {
        const FIRST: u32 = loos_khal::gdt::sel::TLS_SLOT as u32;
        let t = self.threads.get_mut(&tid).ok_or(ESRCH)?;
        let mem = &mut self.procs.get_mut(&t.pid).ok_or(ESRCH)?.mem;
        let [entry, base, limit, flags] = [mem.read_u32(at)?, mem.read_u32(at + 4)?, mem.read_u32(at + 8)?, mem.read_u32(at + 12)?].map(u64::from);
        let bit = |n: u32| flags >> n & 1;
        // seg_32bit, contents, read_exec_only, limit_in_pages, seg_not_present, useable
        let clear = base == 0 && limit == 0 && matches!(flags & 0x7f, 0 | 0x28);
        if !clear && (bit(0) == 0 || flags >> 1 & 3 > 1 || bit(5) != 0) {
            return err(EINVAL);
        }
        let slot = match entry as u32 {
            u32::MAX => t.regs.seg.own.iter().position(|d| *d == 0).ok_or(ESRCH)?,
            n => n.checked_sub(FIRST).map(|n| n as usize).filter(|n| *n < 3).ok_or(EINVAL)?,
        };
        if entry as u32 == u32::MAX {
            mem.write_u32(at, FIRST + slot as u32)?;
        }
        // accessed, writable, grows down; a data segment of ring 3, present
        let access = 0xf1 | (bit(3) ^ 1) << 1 | (flags >> 1 & 3) << 2;
        let high = limit >> 16 & 0xf | bit(6) << 4 | 1 << 6 | bit(4) << 7;
        t.regs.seg.own[slot] = if clear { 0 } else { limit & 0xffff | (base & 0xff_ffff) << 16 | access << 40 | high << 48 | (base >> 24) << 56 };
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn f(code: &[(u16, u8, u8, u32)], before: Option<Rc<Filter>>) -> Result<Filter, i64> {
        Filter::new(code.iter().map(|&(code, jt, jf, k)| Insn { code, jt, jf, k }).collect(), before)
    }

    #[test]
    fn filters_judge_by_number_and_argument() {
        // openat: errno 13; read: only from descriptor 5; everything else goes through.
        let a = Rc::new(f(&[(0x20, 0, 0, 0), (0x15, 0, 1, 257), (0x06, 0, 0, ERRNO | 13), (0x15, 0, 3, 0), (0x20, 0, 0, 16), (0x15, 1, 0, 5), (0x06, 0, 0, TRAP | 7), (0x06, 0, 0, ALLOW)], None).unwrap());
        let on = |f: &Filter, nr, a0| f.judge(&data(nr, ARCH_X86_64, 0, &[a0, 0, 0, 0, 0, 0]));
        assert_eq!((on(&a, 257, 0), on(&a, 0, 5), on(&a, 0, 6), on(&a, 1, 6)), (ERRNO | 13, ALLOW, TRAP | 7, ALLOW));
        assert!(a.allows(1) && !a.allows(0) && !a.allows(257), "only what no argument can change is known in advance");
        // A later filter cannot allow again what an earlier one forbids, and the strictest counts.
        let b = f(&[(0x20, 0, 0, 0), (0x15, 0, 1, 1), (0x06, 0, 0, KILL_PROCESS), (0x06, 0, 0, ALLOW)], Some(a)).unwrap();
        assert_eq!((on(&b, 257, 0), on(&b, 1, 0), on(&b, 2, 0)), (ERRNO | 13, KILL_PROCESS, ALLOW));
        assert!(!b.allows(1) && b.allows(2));
    }

    #[test]
    fn broken_filters_are_refused() {
        let ret = (0x06, 0, 0, ALLOW);
        for bad in [&[(0x20, 0, 0, 0)][..], &[(0x20, 0, 0, 64), ret], &[(0x20, 0, 0, 2), ret], &[(0x05, 0, 0, 1), ret], &[(0x15, 0, 1, 1), ret], &[(0x34, 0, 0, 0), ret], &[(0x02, 0, 0, 16), ret], &[(0x28, 0, 0, 0), ret], &[]] {
            assert_eq!(f(bad, None).err(), Some(EINVAL), "{bad:?}");
        }
    }
}
