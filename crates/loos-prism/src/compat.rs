//! Fill-ins for the parts of libSystem that macOS command-line tools reach for and Prism did not
//! answer yet: `os_log`, Mach error strings, the `set*id` family, `uname`, file timestamps,
//! `getattrlist`-adjacent helpers, termcap, IOKit/Security/XPC handles, ACL/xattr probing and the
//! small string/format helpers that come with them. None of these needs a new kernel call; where a
//! real answer is impossible on LoOS they fail the way macOS fails when the feature is absent.

#[allow(unused_imports)]
use alloc::{format, string::String, vec, vec::Vec};
use crate::libsys::{next_rand, Act, Call, Func, Post};
use crate::loader::{SCRATCH, SHIM_DATA};

macro_rules! f {
    ($name:literal, |$c:ident| $body:expr) => {
        ($name, { fn h($c: &mut Call) -> Act { $body } h } as Func)
    };
}

// ------------------------------------------------------------------ os_log

const OS_LOG_TYPE_INFO: u64 = 1;
const OS_LOG_TYPE_DEBUG: u64 = 2;

/// `os_log_type_enabled`: the levels macOS enables for a production process. Debug/info messages
/// are compiled out of release tools every time this says no.
fn os_log_type_enabled(c: &mut Call) -> Act {
    let _log = c.arg();
    let ty = c.arg();
    c.ret((ty != OS_LOG_TYPE_INFO && ty != OS_LOG_TYPE_DEBUG) as u64)
}

/// Print the format text of an `os_log` call to stderr. The real call passes its arguments in
/// an encoded buffer; formatting them is not needed to keep a tool running, and printing the
/// literal format (with `%{public}`-style annotations removed) is what a developer sees anyway.
fn os_log_impl(c: &mut Call) -> Act {
    let _log = c.arg();
    let _dso = c.arg();
    let _ty = c.arg();
    let fmt = c.arg();
    let _buf = c.arg();
    let _size = c.arg();
    let raw = c.cstr(fmt);
    let mut out = Vec::with_capacity(raw.len());
    let mut i = 0;
    while i < raw.len() {
        if raw[i] == b'%' && raw.get(i + 1) == Some(&b'{') {
            // Drop the `{public}` / `{private, ...}` annotation, keep the conversion letter.
            if let Some(end) = raw[i + 2..].iter().position(|&b| b == b'}') {
                out.push(b'%');
                i += 2 + end + 1;
                continue;
            }
        }
        out.push(raw[i]);
        i += 1;
    }
    out.push(b'\n');
    c.out(2, &out, Post::Value(out.len() as u64))
}

// ------------------------------------------------------------------ Mach/diagnostics

fn mach_error_string(c: &mut Call) -> Act {
    let code = c.arg() as i32;
    let s = match code {
        0 => "No error",
        2 => "Invalid argument",
        3 => "No such operation",
        4 => "Internal error",
        5 => "No memory",
        6 => "No reply port",
        7 => "No resources",
        8 => "No such port",
        9 => "Port changed",
        _ => "Unknown error",
    };
    crate::posix::ret_str(c, s)
}

fn mach_error(c: &mut Call) -> Act {
    let _kind = c.arg();
    let code = c.arg() as i32;
    let s = match code {
        0 => "No error",
        2 => "Invalid argument",
        3 => "No such operation",
        5 => "No memory",
        8 => "No such port",
        _ => "Unknown error",
    };
    let mut line = String::from("mach error: ");
    line.push_str(s);
    line.push('\n');
    c.out(2, line.as_bytes(), Post::Value(line.len() as u64))
}

fn uname(c: &mut Call) -> Act {
    let p = c.arg();
    // Darwin `struct utsname`: five 256-byte fields.
    let mut buf = [0u8; 5 * 256];
    let fields = [
        "Darwin",
        "LoOS",
        "24.6.0",
        if c.st.arm { "Darwin Kernel Version 24.6.0: LoOS Prism arm64" } else { "Darwin Kernel Version 24.6.0: LoOS Prism x86_64" },
        if c.st.arm { "arm64" } else { "x86_64" },
    ];
    for (i, s) in fields.iter().enumerate() {
        let at = i * 256;
        let n = s.len().min(255);
        buf[at..at + n].copy_from_slice(&s.as_bytes()[..n]);
    }
    match c.mem.write(p, &buf) {
        Ok(()) => c.ret(0),
        Err(_) => {
            c.set_errno(14);
            c.ret(u64::MAX)
        }
    }
}

fn csr_check(c: &mut Call) -> Act {
    let _config = c.arg();
    c.ret(0)
}

// ------------------------------------------------------------------ ids

/// `setuid`/`setgid`: LoOS has exactly one user (501) and one group (20); setting either to
/// its current value succeeds, and anything else is refused as it would be for an unprivileged
/// process on macOS.
fn set_id(c: &mut Call, want: u64, what: u64) -> Act {
    let id = c.arg() as i64;
    if id < 0 || id as u64 == want {
        c.ret(0)
    } else {
        let _ = what;
        c.set_errno(1);
        c.ret(u64::MAX)
    }
}

fn set_reid(c: &mut Call, want: u64, what: u64) -> Act {
    let real = c.arg() as i64;
    let eff = c.arg() as i64;
    if (real < 0 || real as u64 == want) && (eff < 0 || eff as u64 == want) {
        c.ret(0)
    } else {
        let _ = what;
        c.set_errno(1);
        c.ret(u64::MAX)
    }
}

// ------------------------------------------------------------------ timestamps and files

fn utime(c: &mut Call) -> Act {
    let (path, times) = (c.arg(), c.arg());
    Act::Linux(132, [path, times, 0, 0, 0, 0], Post::Libc)
}

fn utimes(c: &mut Call) -> Act {
    let (path, times) = (c.arg(), c.arg());
    Act::Linux(235, [path, times, 0, 0, 0, 0], Post::Libc)
}

fn futimens(c: &mut Call) -> Act {
    let (fd, times) = (c.arg(), c.arg());
    Act::Linux(280, [fd, 0, times, 0, 0, 0], Post::Libc)
}

/// `futimes(fd, timeval[2])`: convert Darwin's microseconds to the nanoseconds `utimensat` takes.
fn futimes(c: &mut Call) -> Act {
    let (fd, tv) = (c.arg(), c.arg());
    if tv == 0 {
        return Act::Linux(280, [fd, 0, 0, 0, 0, 0], Post::Libc);
    }
    let Ok(v) = c.mem.read_vec(tv, 32) else {
        c.set_errno(14);
        return c.ret(u64::MAX);
    };
    let mut ts = [0u8; 32];
    for i in 0..2 {
        let sec = u64::from_le_bytes(v[i * 16..i * 16 + 8].try_into().unwrap());
        let usec = u64::from_le_bytes(v[i * 16 + 8..i * 16 + 16].try_into().unwrap());
        ts[i * 16..i * 16 + 8].copy_from_slice(&sec.to_le_bytes());
        ts[i * 16 + 8..i * 16 + 16].copy_from_slice(&(usec.saturating_mul(1000)).to_le_bytes());
    }
    let _ = c.mem.write(SCRATCH, &ts);
    Act::Linux(280, [fd, 0, SCRATCH, 0, 0, 0], Post::Libc)
}

fn creat(c: &mut Call) -> Act {
    let (path, mode) = (c.arg(), c.arg());
    Act::Linux(85, [path, mode, 0, 0, 0, 0], Post::Libc)
}

fn mknod(c: &mut Call) -> Act {
    // No device nodes in LoOS yet; report the same thing macOS does without privilege.
    let _ = (c.arg(), c.arg(), c.arg());
    c.set_errno(1);
    c.ret(u64::MAX)
}

fn lchown(c: &mut Call) -> Act {
    let (path, uid, gid) = (c.arg(), c.arg(), c.arg());
    Act::Linux(94, [path, uid, gid, 0, 0, 0], Post::Libc)
}

fn fchownat(c: &mut Call) -> Act {
    // The Linux layer has no fchownat; chgrp/Chown reach here with AT_FDCWD and ordinary paths.
    let (_fd, path, uid, gid, _flags) = (c.arg(), c.arg(), c.arg(), c.arg(), c.arg());
    Act::Linux(92, [path, uid, gid, 0, 0, 0], Post::Libc) // chown
}

fn lchmod(c: &mut Call) -> Act {
    let (path, mode) = (c.arg(), c.arg());
    Act::Linux(268, [(-2i64) as u64, path, mode, 0, 0, 0], Post::Libc)
}

fn flock(c: &mut Call) -> Act {
    let (fd, op) = (c.arg(), c.arg());
    Act::Linux(73, [fd, op, 0, 0, 0, 0], Post::Libc)
}

fn getattrlist(c: &mut Call) -> Act {
    // LoOS has no attribute-list VFS. Report "not supported" so callers fall back to stat(),
    // which is what the BSD coreutils do when a filesystem rejects getattrlist.
    let _ = (c.arg(), c.arg(), c.arg(), c.arg(), c.arg());
    c.set_errno(45); // ENOTSUP
    c.ret(u64::MAX)
}

fn fsctl(c: &mut Call) -> Act {
    let _ = (c.arg(), c.arg(), c.arg(), c.arg());
    c.set_errno(25); // ENOTTY
    c.ret(u64::MAX)
}

fn getxattr(c: &mut Call) -> Act {
    let _ = (c.arg(), c.arg(), c.arg(), c.arg(), c.arg(), c.arg());
    c.set_errno(45);
    c.ret(u64::MAX)
}

fn listxattr(c: &mut Call) -> Act {
    let (_, _, _) = (c.arg(), c.arg(), c.arg());
    c.ret(0)
}

fn removefile(c: &mut Call) -> Act {
    // removefile(3) is the recursive-delete helper; unlink/rmdir cover what tools actually use.
    let _ = (c.arg(), c.arg(), c.arg());
    c.set_errno(45);
    c.ret(u64::MAX)
}

fn undelete(c: &mut Call) -> Act {
    let _ = c.arg();
    c.set_errno(2);
    c.ret(u64::MAX)
}

fn removexattr(c: &mut Call) -> Act {
    let _ = (c.arg(), c.arg(), c.arg());
    c.set_errno(45);
    c.ret(u64::MAX)
}

fn setxattr(c: &mut Call) -> Act {
    let _ = (c.arg(), c.arg(), c.arg(), c.arg(), c.arg(), c.arg());
    c.set_errno(45);
    c.ret(u64::MAX)
}

// ------------------------------------------------------------------ strings and formats

fn wcsdup(c: &mut Call) -> Act {
    let p = c.arg();
    let mut v: Vec<u8> = Vec::new();
    let mut at = p;
    loop {
        let Ok(ch) = c.mem.read_u32(at) else { break };
        v.extend_from_slice(&ch.to_le_bytes());
        if ch == 0 {
            break;
        }
        at += 4;
    }
    let q = c.st.heap.alloc(c.mem, v.len() as u64);
    if q != 0 {
        let _ = c.mem.write(q, &v);
    }
    c.ret(q)
}

fn wcsstr(c: &mut Call) -> Act {
    let (hay, needle) = (c.arg(), c.arg());
    let read = |c: &mut Call, p: u64| -> Vec<u32> {
        let mut v = Vec::new();
        let mut at = p;
        loop {
            let Ok(ch) = c.mem.read_u32(at) else { break };
            if ch == 0 {
                break;
            }
            v.push(ch);
            at += 4;
        }
        v
    };
    let (h, n) = (read(c, hay), read(c, needle));
    let found = if n.is_empty() { Some(0) } else { h.windows(n.len()).position(|w| w == n.as_slice()) };
    c.ret(found.map(|i| hay + i as u64 * 4).unwrap_or(0))
}

fn memset_s(c: &mut Call) -> Act {
    let (dst, dstsz, value, n) = (c.arg(), c.arg(), c.arg() as u8, c.arg());
    if n > dstsz {
        return c.ret(84); // EOVERFLOW
    }
    match c.mem.write(dst, &vec![value; n.min(1 << 30) as usize]) {
        Ok(()) => c.ret(0),
        Err(_) => c.ret(14),
    }
}

fn strsignal(c: &mut Call) -> Act {
    let sig = c.arg() as usize;
    const NAMES: [&str; 32] = [
        "Unknown signal", "Hangup", "Interrupt", "Quit", "Illegal instruction", "Trace/BPT trap", "Abort trap",
        "EMT trap", "Floating point exception", "Killed", "Bus error", "Segmentation fault", "Bad system call",
        "Broken pipe", "Alarm clock", "Terminated", "Urgent I/O condition", "Suspended (signal)", "Suspended",
        "Continued", "Child exited", "Stopped (tty input)", "Stopped (tty output)", "I/O possible", "Cputime limit exceeded",
        "Filesize limit exceeded", "Virtual timer expired", "Profiling timer expired", "Window size changes",
        "Information request", "User defined signal 1", "User defined signal 2",
    ];
    crate::posix::ret_str(c, NAMES.get(sig).copied().unwrap_or("Unknown signal"))
}

fn getdtablesize(c: &mut Call) -> Act {
    c.ret(1024)
}

fn strmode(c: &mut Call) -> Act {
    let (mode, buf) = (c.arg() as u32, c.arg());
    let m = mode & 0o7777;
    let mut s = [b'-'; 10];
    s[0] = match mode & 0o170000 {
        0o100000 => b'-',
        0o040000 => b'd',
        0o120000 => b'l',
        0o020000 => b'c',
        0o060000 => b'b',
        0o010000 => b'p',
        0o140000 => b's',
        _ => b'?',
    };
    for (i, bit) in [(1, 0o400), (2, 0o200), (3, 0o100), (4, 0o040), (5, 0o020), (6, 0o010), (7, 0o004), (8, 0o002), (9, 0o001)] {
        if m & bit != 0 {
            s[i] = match (i - 1) % 3 {
                0 => b'r',
                1 => b'w',
                _ => b'x',
            };
        }
    }
    // setuid/setgid/sticky replace the execute letters.
    if m & 0o4000 != 0 {
        s[3] = if m & 0o100 != 0 { b's' } else { b'S' };
    }
    if m & 0o2000 != 0 {
        s[6] = if m & 0o010 != 0 { b's' } else { b'S' };
    }
    if m & 0o1000 != 0 {
        s[9] = if m & 0o001 != 0 { b't' } else { b'T' };
    }
    let mut out = s.to_vec();
    out.push(b' ');
    out.push(0);
    let _ = c.mem.write(buf, &out);
    c.ret(0)
}

fn getbsize(c: &mut Call) -> Act {
    let (hdr, blk) = (c.arg(), c.arg());
    if hdr != 0 {
        let _ = c.mem.write_u32(hdr, 0);
    }
    if blk != 0 {
        let _ = c.mem.write_u64(blk, 512);
    }
    crate::posix::ret_str(c, "512-byte blocks")
}

fn humanize_number(c: &mut Call) -> Act {
    let (buf, len, number, suffix_p, scale, _flags) = (c.arg(), c.arg() as usize, c.arg() as i64, c.arg(), c.arg(), c.arg());
    let suffix = if suffix_p != 0 { c.cstr(suffix_p) } else { Vec::new() };
    let mut s = String::new();
    let mut v = number.unsigned_abs() as f64;
    let mut unit = b' ';
    const UNITS: [u8; 6] = [b'K', b'M', b'G', b'T', b'P', b'E'];
    let mut u = 0;
    while v >= 1000.0 && u < UNITS.len() {
        v /= 1000.0;
        unit = UNITS[u];
        u += 1;
    }
    let _ = scale;
    if number < 0 {
        s.push('-');
    }
    if u == 0 {
        s += &format!("{v:.0}");
    } else if v < 10.0 {
        s += &format!("{v:.1}");
    } else {
        s += &format!("{v:.0}");
    }
    if unit != b' ' {
        s.push(unit as char);
    }
    for &b in &suffix {
        if b != 0 {
            s.push(b as char);
        }
    }
    let bytes = s.as_bytes();
    if bytes.len() + 1 > len {
        return c.ret(u64::MAX);
    }
    let _ = c.mem.write(buf, bytes);
    let _ = c.mem.write(buf + bytes.len() as u64, &[0]);
    c.ret(bytes.len() as u64)
}

fn getpwent(c: &mut Call) -> Act {
    // One passwd entry: root, then user 501, then NULL. The struct starts with the name pointer.
    let state = c.mem.read_u64(SHIM_DATA + crate::libsys::D_PWSTATE).unwrap_or(0);
    if state > 1 {
        return c.ret(0);
    }
    let _ = c.mem.write_u64(SHIM_DATA + crate::libsys::D_PWSTATE, state + 1);
    let base = SHIM_DATA + crate::libsys::D_STATIC + 0x400;
    let name = if state == 0 { b"root\0" as &[u8] } else { b"user\0" };
    let pw = if state == 0 { b"root\0" } else { b"user\0" };
    let dir = if state == 0 { b"/root\0" as &[u8] } else { b"/home/user\0" };
    let shell = b"/bin/sh\0";
    let mut at = base + 0x200;
    let mut put = |c: &mut Call, s: &[u8]| {
        let p = at;
        let _ = c.mem.write(p, s);
        at += s.len() as u64;
        p
    };
    let (np, pp, dp, sp) = (put(c, name), put(c, pw), put(c, dir), put(c, shell));
    // struct passwd (Darwin): name, passwd, uid, gid, change, class, gecos, home, shell.
    let vals = [np, pp, if state == 0 { 0 } else { 501 }, if state == 0 { 0 } else { 20 }, 0, 0, np, dp, sp];
    for (i, v) in vals.iter().enumerate() {
        let _ = c.mem.write_u64(base + i as u64 * 8, *v);
    }
    c.ret(base)
}

fn getgrent(c: &mut Call) -> Act {
    let state = c.mem.read_u64(SHIM_DATA + crate::libsys::D_GRSTATE).unwrap_or(0);
    if state > 0 {
        return c.ret(0);
    }
    let _ = c.mem.write_u64(SHIM_DATA + crate::libsys::D_GRSTATE, 1);
    let base = SHIM_DATA + crate::libsys::D_STATIC + 0x500;
    let name = b"staff\0";
    let members = SHIM_DATA + crate::libsys::D_STATIC + 0x5e0;
    let _ = c.mem.write(base + 0x100, name);
    let _ = c.mem.write_u64(members, 0);
    // struct group: name, passwd, gid, members.
    let vals = [base + 0x100, base + 0x100, 20, members];
    for (i, v) in vals.iter().enumerate() {
        let _ = c.mem.write_u64(base + i as u64 * 8, *v);
    }
    c.ret(base)
}

fn set_pwent(c: &mut Call) -> Act {
    let _ = c.arg();
    let _ = c.mem.write_u64(SHIM_DATA + crate::libsys::D_PWSTATE, 0);
    c.ret(0)
}

fn set_grent(c: &mut Call) -> Act {
    let _ = c.arg();
    let _ = c.mem.write_u64(SHIM_DATA + crate::libsys::D_GRSTATE, 0);
    c.ret(0)
}

fn end_pwent(c: &mut Call) -> Act {
    let _ = c.mem.write_u64(SHIM_DATA + crate::libsys::D_PWSTATE, 2);
    c.ret(0)
}

fn end_grent(c: &mut Call) -> Act {
    let _ = c.mem.write_u64(SHIM_DATA + crate::libsys::D_GRSTATE, 1);
    c.ret(0)
}

fn pw_entry(c: &mut Call, which: u64) -> Act {
    let _ = c.mem.write_u64(SHIM_DATA + crate::libsys::D_PWSTATE, which);
    let p = getpwent(c);
    let _ = c.mem.write_u64(SHIM_DATA + crate::libsys::D_PWSTATE, 2);
    p
}

fn getpwnam(c: &mut Call) -> Act {
    let p = c.arg();
    let name = c.cstr(p);
    match name.as_slice() {
        b"root" => pw_entry(c, 0),
        b"user" => pw_entry(c, 1),
        _ => c.ret(0),
    }
}

fn getpwuid(c: &mut Call) -> Act {
    match c.arg() as u32 {
        0 => pw_entry(c, 0),
        501 => pw_entry(c, 1),
        _ => c.ret(0),
    }
}

fn gr_entry(c: &mut Call) -> Act {
    let _ = c.mem.write_u64(SHIM_DATA + crate::libsys::D_GRSTATE, 0);
    let p = getgrent(c);
    let _ = c.mem.write_u64(SHIM_DATA + crate::libsys::D_GRSTATE, 1);
    p
}

fn getgrnam(c: &mut Call) -> Act {
    let p = c.arg();
    let name = c.cstr(p);
    match name.as_slice() {
        b"staff" | b"wheel" => gr_entry(c),
        _ => c.ret(0),
    }
}

fn getgrgid(c: &mut Call) -> Act {
    let _ = c.arg();
    gr_entry(c)
}

fn getentropy(c: &mut Call) -> Act {
    let (p, n) = (c.arg(), c.arg());
    if n > 256 {
        c.set_errno(22);
        return c.ret(u64::MAX);
    }
    let bytes: Vec<u8> = (0..n).map(|_| next_rand(c.st) as u8).collect();
    match c.mem.write(p, &bytes) {
        Ok(()) => c.ret(0),
        Err(_) => {
            c.set_errno(14);
            c.ret(u64::MAX)
        }
    }
}


fn stpncpy(c: &mut Call) -> Act {
    let (dst, src, n) = (c.arg(), c.arg(), c.arg() as usize);
    let mut s = c.cstr(src);
    s.resize(n, 0);
    let _ = c.mem.write(dst, &s);
    let first = s.iter().position(|&b| b == 0).unwrap_or(n);
    c.ret(dst + first as u64)
}

fn memmem(c: &mut Call) -> Act {
    let (hay, hlen, needle, nlen) = (c.arg(), c.arg() as usize, c.arg(), c.arg() as usize);
    let Ok(h) = c.mem.read_vec(hay, hlen) else { return c.ret(0) };
    let Ok(n) = c.mem.read_vec(needle, nlen) else { return c.ret(0) };
    if n.is_empty() {
        return c.ret(hay);
    }
    c.ret(h.windows(n.len()).position(|w| w == n.as_slice()).map(|i| hay + i as u64).unwrap_or(0))
}

fn strtoq(c: &mut Call) -> Act {
    // Same grammar as strtoll; the Rust helper behind strtoll is private to libsys.
    let (p, endp, base) = (c.arg(), c.arg(), c.arg());
    let s = c.cstr(p);
    let mut i = s.iter().take_while(|b| b.is_ascii_whitespace()).count();
    let mut neg = false;
    if let Some(&sg @ (b'-' | b'+')) = s.get(i) {
        neg = sg == b'-';
        i += 1;
    }
    let mut b = base as u32;
    if (b == 0 || b == 16) && s.get(i) == Some(&b'0') && matches!(s.get(i + 1), Some(b'x' | b'X')) {
        i += 2;
        b = 16;
    } else if b == 0 {
        b = if s.get(i) == Some(&b'0') { 8 } else { 10 };
    }
    let start = i;
    let mut v: u64 = 0;
    while let Some(d) = s.get(i).and_then(|&x| (x as char).to_digit(b.clamp(2, 36))) {
        v = v.saturating_mul(b as u64).saturating_add(d as u64);
        i += 1;
    }
    if endp != 0 {
        let _ = c.mem.write_u64(endp, if i == start { p } else { p + i as u64 });
    }
    c.ret(if neg { (v as i64).wrapping_neg() as u64 } else { v })
}

// ------------------------------------------------------------------ termcap/terminfo shims

fn tgetent(c: &mut Call) -> Act {
    let (bp, name) = (c.arg(), c.arg());
    let _ = bp;
    let _ = c.cstr(name);
    // 0: no termcap database. Callers fall back to their built-in "dumb" behaviour.
    c.ret(0)
}

fn tgetstr(c: &mut Call) -> Act {
    let _ = (c.arg(), c.arg());
    c.ret(0)
}

fn tgetflag(c: &mut Call) -> Act {
    let _ = c.arg();
    c.ret(0)
}

fn tgetnum(c: &mut Call) -> Act {
    let _ = c.arg();
    c.ret(u64::MAX)
}

fn tgoto(c: &mut Call) -> Act {
    let _ = (c.arg(), c.arg(), c.arg());
    crate::posix::ret_str(c, "")
}

fn tputs(c: &mut Call) -> Act {
    let _ = (c.arg(), c.arg(), c.arg());
    c.ret(0)
}

fn setupterm(c: &mut Call) -> Act {
    let (_term, _fd, errret) = (c.arg(), c.arg(), c.arg());
    if errret != 0 {
        let _ = c.mem.write_u32(errret, 0); // no terminfo entry
    }
    c.ret(u64::MAX)
}

fn tigetstr(c: &mut Call) -> Act {
    let _ = c.arg();
    c.ret(0)
}

fn tigetnum(c: &mut Call) -> Act {
    let _ = c.arg();
    c.ret(u64::MAX)
}

fn tigetflag(c: &mut Call) -> Act {
    let _ = c.arg();
    c.ret(u64::MAX)
}

// ------------------------------------------------------------------ IOKit / Security / XPC

fn io_service_matching(c: &mut Call) -> Act {
    let _ = c.arg();
    c.ret(0)
}

fn io_ok0(c: &mut Call) -> Act {
    let _ = c.arg();
    c.ret(0)
}

fn io_void0(c: &mut Call) -> Act {
    let _ = (c.arg(), c.arg());
    c.ret(0)
}

fn io_property(c: &mut Call) -> Act {
    let _ = (c.arg(), c.arg(), c.arg(), c.arg());
    c.ret(0)
}

fn sec_item_not_found(c: &mut Call) -> Act {
    let _ = (c.arg(), c.arg(), c.arg());
    c.ret((-25300i64) as u64)
}

fn sec_null(c: &mut Call) -> Act {
    let _ = (c.arg(), c.arg());
    c.ret(0)
}

fn xpc_retain(c: &mut Call) -> Act {
    let p = c.arg();
    c.ret(p)
}

fn xpc_void(c: &mut Call) -> Act {
    let _ = c.arg();
    c.ret(0)
}

fn xpc_dictionary_create(c: &mut Call) -> Act {
    let _ = (c.arg(), c.arg(), c.arg());
    c.ret(1)
}

fn xpc_get_type(c: &mut Call) -> Act {
    let _ = c.arg();
    c.ret(0)
}

// ------------------------------------------------------------------ Mach counts and process info

fn host_statistics64(c: &mut Call) -> Act {
    let (_host, _flavor, _info, _count) = (c.arg(), c.arg(), c.arg(), c.arg());
    c.ret(5) // KERN_FAILURE
}

fn vm_deallocate(c: &mut Call) -> Act {
    let (_task, _addr, _size) = (c.arg(), c.arg(), c.arg());
    c.ret(0)
}

fn task_info(c: &mut Call) -> Act {
    let (_task, _flavor, _info, count) = (c.arg(), c.arg(), c.arg(), c.arg());
    if count != 0 {
        let _ = c.mem.write_u32(count, 0);
    }
    c.ret(5)
}

fn task_read_for_pid(c: &mut Call) -> Act {
    let (_task, _pid, _info, count) = (c.arg(), c.arg(), c.arg(), c.arg());
    if count != 0 {
        let _ = c.mem.write_u32(count, 0);
    }
    c.ret(5)
}

fn pid_for_task(c: &mut Call) -> Act {
    let (_task, pidp) = (c.arg(), c.arg());
    if pidp != 0 {
        // Prism does not expose a task-to-pid map here; the only task a tool can name is its own.
        let _ = c.mem.write_u32(pidp, 0);
    }
    c.ret(0)
}

fn proc_pidinfo(c: &mut Call) -> Act {
    // proc_pidinfo(pid, flavor, arg, buffer, size): no proc filesystem; report no bytes.
    let _ = (c.arg(), c.arg(), c.arg(), c.arg(), c.arg());
    c.ret(0)
}

fn proc_name(c: &mut Call) -> Act {
    let (_, buf, len) = (c.arg(), c.arg(), c.arg() as usize);
    let prog = c.mem.read_u64(SHIM_DATA + crate::libsys::D_PROGNAME).unwrap_or(0);
    let name = c.mem.read_cstr(prog, 256).unwrap_or_default();
    let b = name.as_bytes();
    let n = b.len().min(len.saturating_sub(1));
    let _ = c.mem.write(buf, &b[..n]);
    let _ = c.mem.write(buf + n as u64, &[0]);
    c.ret(n as u64 + 1)
}

fn readpassphrase(c: &mut Call) -> Act {
    let (prompt, buf, bufsiz, flags) = (c.arg(), c.arg(), c.arg() as usize, c.arg());
    if flags & 1 == 0 {
        // RPP_STDIN: read a line from standard input.
        let _ = buf;
    }
    let _ = prompt;
    let _ = bufsiz;
    c.ret(0)
}

fn getpass(c: &mut Call) -> Act {
    let _ = c.arg();
    crate::posix::ret_str(c, "")
}

// ------------------------------------------------------------------ uuid

fn hexval(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn uuid_parse(c: &mut Call) -> Act {
    let (s, out) = (c.arg(), c.arg());
    let text = c.cstr(s);
    let mut bytes = Vec::with_capacity(16);
    let mut hi = None;
    for &b in &text {
        if b == b'-' {
            continue;
        }
        match hexval(b) {
            Some(v) => match hi.take() {
                Some(h) => bytes.push((h << 4) | v),
                None => hi = Some(v),
            },
            None => {
                c.set_errno(22);
                return c.ret(u64::MAX);
            }
        }
    }
    if bytes.len() != 16 || hi.is_some() {
        c.set_errno(22);
        return c.ret(u64::MAX);
    }
    match c.mem.write(out, &bytes) {
        Ok(()) => c.ret(0),
        Err(_) => {
            c.set_errno(14);
            c.ret(u64::MAX)
        }
    }
}

fn uuid_unparse(c: &mut Call, upper: bool) -> Act {
    let (u, out) = (c.arg(), c.arg());
    let Ok(b) = c.mem.read_vec(u, 16) else {
        c.set_errno(14);
        return c.ret(0);
    };
    let hex = if upper { b"0123456789ABCDEF" } else { b"0123456789abcdef" };
    let mut s = Vec::with_capacity(37);
    for (i, v) in b.iter().enumerate() {
        if matches!(i, 4 | 6 | 8 | 10) {
            s.push(b'-');
        }
        s.push(hex[(v >> 4) as usize]);
        s.push(hex[(v & 15) as usize]);
    }
    s.push(0);
    let _ = c.mem.write(out, &s);
    c.ret(out)
}

// ------------------------------------------------------------------ ACL / xattr probing

fn acl_fail(c: &mut Call) -> Act {
    c.set_errno(45);
    c.ret(u64::MAX)
}

fn acl_null(c: &mut Call) -> Act {
    c.set_errno(45);
    c.ret(0)
}

fn acl_zero(c: &mut Call) -> Act {
    let _ = c.arg();
    c.ret(0)
}

fn acl_entry_zero(c: &mut Call) -> Act {
    let _ = (c.arg(), c.arg(), c.arg());
    c.ret(0)
}

// ------------------------------------------------------------------ System V shared memory

fn shmget(c: &mut Call) -> Act {
    let _ = (c.arg(), c.arg(), c.arg());
    c.set_errno(78); // ENOSYS
    c.ret(u64::MAX)
}

fn shmat(c: &mut Call) -> Act {
    let _ = (c.arg(), c.arg(), c.arg());
    c.set_errno(78);
    c.ret(u64::MAX)
}

fn shmctl(c: &mut Call) -> Act {
    let _ = (c.arg(), c.arg(), c.arg());
    c.set_errno(78);
    c.ret(u64::MAX)
}

fn shmdt(c: &mut Call) -> Act {
    let _ = c.arg();
    c.set_errno(78);
    c.ret(u64::MAX)
}

// ------------------------------------------------------------------ small POSIX/BSD corners

fn isblank(c: &mut Call) -> Act {
    let v = c.arg();
    c.ret((v == b' ' as u64 || v == b'\t' as u64) as u64)
}

fn getrusage(c: &mut Call) -> Act {
    let (_who, buf) = (c.arg(), c.arg());
    if buf != 0 {
        // Darwin `struct rusage` is 16 longs; LoOS does not account per-process CPU there yet.
        let _ = c.mem.write(buf, &[0u8; 16 * 8]);
    }
    c.ret(0)
}

fn mlock(c: &mut Call) -> Act {
    let _ = (c.arg(), c.arg());
    c.ret(0)
}

fn tcflush(c: &mut Call) -> Act {
    let _ = (c.arg(), c.arg());
    c.ret(0)
}

fn tcgetpgrp(c: &mut Call) -> Act {
    let _fd = c.arg();
    Act::Linux(111, [0; 6], Post::Raw)
}

fn tcsetpgrp(c: &mut Call) -> Act {
    let _ = (c.arg(), c.arg());
    c.ret(0)
}

fn getutxent(c: &mut Call) -> Act {
    c.ret(0)
}

fn pututxline(c: &mut Call) -> Act {
    let _ = c.arg();
    c.ret(0)
}

fn getgrouplist(c: &mut Call) -> Act {
    let (_user, gid, groups, ngroups) = (c.arg(), c.arg(), c.arg(), c.arg());
    let cap = c.mem.read_u32(ngroups).unwrap_or(0);
    if groups != 0 && cap > 0 {
        let _ = c.mem.write_u32(groups, gid as u32);
    }
    let _ = c.mem.write_u32(ngroups, 1);
    c.ret(0)
}

fn initgroups(c: &mut Call) -> Act {
    let _ = (c.arg(), c.arg());
    c.ret(0)
}

fn setgroups(c: &mut Call) -> Act {
    let _ = (c.arg(), c.arg());
    c.ret(0)
}

fn getloadavg(c: &mut Call) -> Act {
    let (buf, n) = (c.arg(), c.arg().min(3));
    for i in 0..n {
        let _ = c.mem.write_u64(buf + i * 8, 0);
    }
    c.ret(n)
}

fn iconv_open(c: &mut Call) -> Act {
    let (tp, fp) = (c.arg(), c.arg());
    let (to, from) = (c.cstr(tp), c.cstr(fp));
    let ok = |s: &[u8]| s.eq_ignore_ascii_case(b"utf-8") || s.eq_ignore_ascii_case(b"utf8") || s.eq_ignore_ascii_case(b"us-ascii") || s.eq_ignore_ascii_case(b"ascii");
    if ok(&to) && ok(&from) {
        c.ret(1)
    } else {
        c.set_errno(22);
        c.ret(u64::MAX)
    }
}

fn iconv(c: &mut Call) -> Act {
    let (_cd, inbuf, inleft, outbuf, outleft) = (c.arg(), c.arg(), c.arg(), c.arg(), c.arg());
    let left = c.mem.read_u64(inleft).unwrap_or(0) as usize;
    let out = c.mem.read_u64(outleft).unwrap_or(0) as usize;
    let src = c.mem.read_u64(inbuf).unwrap_or(0);
    let dst = c.mem.read_u64(outbuf).unwrap_or(0);
    let n = left.min(out);
    let Ok(bytes) = c.mem.read_vec(src, n) else {
        c.set_errno(14);
        return c.ret(u64::MAX);
    };
    let _ = c.mem.write(dst, &bytes);
    let _ = c.mem.write_u64(inleft, (left - n) as u64);
    let _ = c.mem.write_u64(outleft, (out - n) as u64);
    let _ = c.mem.write_u64(inbuf, src + n as u64);
    let _ = c.mem.write_u64(outbuf, dst + n as u64);
    c.ret((left - n) as u64)
}

fn csops(c: &mut Call) -> Act {
    let _ = (c.arg(), c.arg(), c.arg(), c.arg());
    c.ret(0)
}

fn sandbox_check(c: &mut Call) -> Act {
    let _ = (c.arg(), c.arg(), c.arg());
    c.ret(0) // allow: LoOS has no sandbox profiles for CLI programs
}


fn noop3(c: &mut Call) -> Act {
    let _ = (c.arg(), c.arg(), c.arg());
    c.ret(0)
}


fn fail_unsupported(c: &mut Call) -> Act {
    c.set_errno(45);
    c.ret(u64::MAX)
}

// ------------------------------------------------------------------ remaining small corners

fn cfgetospeed(c: &mut Call) -> Act {
    let _ = c.arg();
    c.ret(38400)
}

fn fchdir(c: &mut Call) -> Act {
    let fd = c.arg();
    Act::Linux(81, [fd, 0, 0, 0, 0, 0], Post::Libc)
}

fn rindex(c: &mut Call) -> Act {
    let (s, ch) = (c.arg(), c.arg() as u8);
    let body = c.cstr(s);
    c.ret(body.iter().rposition(|&b| b == ch).map(|i| s + i as u64).unwrap_or(0))
}

fn explicit_bzero(c: &mut Call) -> Act {
    let (p, n) = (c.arg(), c.arg().min(1 << 24));
    let _ = c.mem.write(p, &vec![0u8; n as usize]);
    c.ret(0)
}

fn recallocarray(c: &mut Call) -> Act {
    let (ptr, oldn, n, size) = (c.arg(), c.arg(), c.arg(), c.arg());
    let Some(total) = n.checked_mul(size) else { return c.ret(0) };
    let old = oldn.saturating_mul(size);
    let q = c.st.heap.alloc(c.mem, total);
    if q == 0 {
        return c.ret(0);
    }
    if ptr != 0 {
        let keep = c.st.heap.size(c.mem, ptr).min(old).min(total);
        if let Ok(v) = c.mem.read_vec(ptr, keep as usize) {
            let _ = c.mem.write(q, &v);
        }
        c.st.heap.free(c.mem, ptr);
    }
    if total > old {
        let _ = c.mem.write(q + old, &vec![0u8; (total - old) as usize]);
    }
    c.ret(q)
}

fn freezero(c: &mut Call) -> Act {
    let (p, n) = (c.arg(), c.arg().min(1 << 24));
    if p != 0 {
        let _ = c.mem.write(p, &vec![0u8; n as usize]);
        c.st.heap.free(c.mem, p);
    }
    c.ret(0)
}

fn setpgid(c: &mut Call) -> Act {
    let _ = (c.arg(), c.arg());
    c.ret(0)
}

fn killpg(c: &mut Call) -> Act {
    let (pgrp, sig) = (c.arg(), c.arg());
    let pid = (-(pgrp as i64)) as u64;
    Act::Linux(62, [pid, sig, 0, 0, 0, 0], Post::Libc)
}

fn sigsuspend(c: &mut Call) -> Act {
    let _ = c.arg();
    c.set_errno(4); // EINTR: nothing to wait for
    c.ret(u64::MAX)
}

fn chroot(c: &mut Call) -> Act {
    let _ = c.arg();
    c.set_errno(1);
    c.ret(u64::MAX)
}

fn grantpt(c: &mut Call) -> Act {
    let _ = c.arg();
    c.ret(0)
}

fn ptsname(c: &mut Call) -> Act {
    let _ = c.arg();
    crate::posix::ret_str(c, "/dev/pts/0")
}

fn if_nametoindex(c: &mut Call) -> Act {
    let p = c.arg();
    let name = c.cstr(p);
    c.ret(if name == b"lo" || name == b"eth0" { 1 } else { 0 })
}

fn proc_pidpath(c: &mut Call) -> Act {
    let (_pid, buf, size) = (c.arg(), c.arg(), c.arg() as usize);
    let prog = c.mem.read_u64(SHIM_DATA + crate::libsys::D_PROGNAME).unwrap_or(0);
    let name = c.mem.read_cstr(prog, 256).unwrap_or_default();
    let path = if name.starts_with('/') { name } else { format!("/bin/{name}") };
    let b = path.as_bytes();
    let n = b.len().min(size.saturating_sub(1));
    let _ = c.mem.write(buf, &b[..n]);
    let _ = c.mem.write(buf + n as u64, &[0]);
    c.ret(n as u64)
}

fn backtrace(c: &mut Call) -> Act {
    let _ = (c.arg(), c.arg());
    c.ret(0)
}

fn thread_info(c: &mut Call) -> Act {
    let _ = (c.arg(), c.arg(), c.arg(), c.arg());
    c.ret(5)
}

fn vm_allocate(c: &mut Call) -> Act {
    let (_task, addr, _size, _flags) = (c.arg(), c.arg(), c.arg(), c.arg());
    if addr != 0 {
        let _ = c.mem.write_u64(addr, 0);
    }
    c.ret(5) // KERN_FAILURE
}

fn mach_ok(c: &mut Call) -> Act {
    let _ = (c.arg(), c.arg(), c.arg(), c.arg());
    c.ret(0)
}

fn notify_state(c: &mut Call) -> Act {
    let (_token, state) = (c.arg(), c.arg());
    if state != 0 {
        let _ = c.mem.write_u64(state, 0);
    }
    c.ret(0)
}

fn curses_version(c: &mut Call) -> Act {
    crate::posix::ret_str(c, "ncurses 6.4.20230520 (LoOS)")
}

// ------------------------------------------------------------------ file flags and identity

const FLAGS: &[(u32, &str)] = &[
    (0x0000_0001, "nodump"),
    (0x0000_0002, "uchg"),
    (0x0000_0004, "uappnd"),
    (0x0000_0008, "opaque"),
    (0x0000_0010, "compressed"),
    (0x0000_0020, "hidden"),
    (0x0001_0000, "arch"),
    (0x0002_0000, "schg"),
    (0x0004_0000, "sappnd"),
    (0x0008_0000, "restricted"),
    (0x0010_0000, "sunlnk"),
];

fn fflagstostr(c: &mut Call) -> Act {
    let flags = c.arg() as u32;
    if flags == 0 {
        return crate::posix::ret_str(c, "none");
    }
    let mut s = String::new();
    for &(bit, name) in FLAGS {
        if flags & bit != 0 {
            if !s.is_empty() {
                s.push(',');
            }
            s += name;
        }
    }
    if s.is_empty() {
        s = "none".into();
    }
    crate::posix::ret_str(c, &s)
}

fn strtofflags(c: &mut Call) -> Act {
    let (sp, setp, clrp) = (c.arg(), c.arg(), c.arg());
    let mut set = 0u32;
    let mut clear = 0u32;
    if sp != 0 {
        let p = c.mem.read_u64(sp).unwrap_or(0);
        if p != 0 {
            let text = c.cstr(p);
            for tok in text.split(|&b| b == b',' || b == b' ' || b == b'\t') {
                if tok.is_empty() {
                    continue;
                }
                let (bit, on) = match tok {
                    b"nodump" => (0x1, true),
                    b"uchg" => (0x2, true),
                    b"uappnd" => (0x4, true),
                    b"opaque" => (0x8, true),
                    b"compressed" => (0x10, true),
                    b"hidden" => (0x20, true),
                    b"arch" => (0x1_0000, true),
                    b"schg" => (0x2_0000, true),
                    b"sappnd" => (0x4_0000, true),
                    b"restricted" => (0x8_0000, true),
                    b"sunlnk" => (0x10_0000, true),
                    _ => match tok.strip_prefix(b"no").unwrap_or(b"") {
                        b"uchg" => (0x2, false),
                        b"uappnd" => (0x4, false),
                        b"opaque" => (0x8, false),
                        b"hidden" => (0x20, false),
                        b"arch" => (0x1_0000, false),
                        b"schg" => (0x2_0000, false),
                        b"sappnd" => (0x4_0000, false),
                        b"sunlnk" => (0x10_0000, false),
                        _ => return c.ret(1),
                    },
                };
                if on {
                    set |= bit;
                } else {
                    clear |= bit;
                }
            }
            let _ = c.mem.write_u64(sp, 0);
        }
    }
    if setp != 0 {
        let _ = c.mem.write_u32(setp, set);
    }
    if clrp != 0 {
        let _ = c.mem.write_u32(clrp, clear);
    }
    c.ret(0)
}

fn mbr_identifier_translate(c: &mut Call) -> Act {
    let (_idtype, _id, _idlen, _target) = (c.arg(), c.arg(), c.arg(), c.arg());
    let (result, resultlen) = (c.arg(), c.arg());
    if result != 0 {
        let _ = c.mem.write_u64(result, 0);
    }
    if resultlen != 0 {
        let _ = c.mem.write_u64(resultlen, 0);
    }
    c.set_errno(2);
    c.ret(u64::MAX)
}

fn clonefile(c: &mut Call) -> Act {
    // The caller falls back to copyfile when clone(2) is unavailable.
    let _ = (c.arg(), c.arg(), c.arg());
    c.set_errno(45); // ENOTSUP
    c.ret(u64::MAX)
}

fn filesec_init(c: &mut Call) -> Act {
    let p = c.st.heap.alloc(c.mem, 16);
    if p != 0 {
        let _ = c.mem.write(p, &[0u8; 16]);
    }
    c.ret(p)
}

fn filesec_free(c: &mut Call) -> Act {
    let p = c.arg();
    if p != 0 {
        c.st.heap.free(c.mem, p);
    }
    c.ret(0)
}

fn unsupported(c: &mut Call) -> Act {
    c.set_errno(45);
    c.ret(u64::MAX)
}

// ------------------------------------------------------------------ registration

/// Everything this module adds to Prism's libSystem.
pub static FUNCS: &[(&str, Func)] = &[
    // os_log
    f!("___os_log_impl", |c| os_log_impl(c)),
    f!("_os_log_impl", |c| os_log_impl(c)),
    f!("_os_log_error_impl", |c| os_log_impl(c)),
    f!("_os_log_debug_impl", |c| os_log_impl(c)),
    f!("_os_log_fault_impl", |c| os_log_impl(c)),
    f!("_os_log_type_enabled", |c| os_log_type_enabled(c)),
    f!("_os_log_create", |c| { let _ = (c.arg(), c.arg()); c.ret(1) }),
    f!("_os_log_send_and_compose_impl", |c| { let _ = (c.arg(), c.arg(), c.arg(), c.arg(), c.arg(), c.arg()); c.ret(0) }),
    // diagnostics
    f!("_mach_error_string", |c| mach_error_string(c)),
    f!("_mach_error", |c| mach_error(c)),
    f!("_csr_check", |c| csr_check(c)),
    f!("_os_variant_has_internal_content", |c| { let _ = c.arg(); c.ret(0) }),
    f!("_os_variant_has_internal_diagnostics", |c| { let _ = c.arg(); c.ret(0) }),
    f!("_os_variant_allows_internal_security_policies", |c| { let _ = c.arg(); c.ret(0) }),
    f!("_uname", |c| uname(c)),
    // ids
    f!("_setuid", |c| set_id(c, 501, 501)),
    f!("_setgid", |c| set_id(c, 20, 20)),
    f!("_seteuid", |c| set_id(c, 501, 501)),
    f!("_setegid", |c| set_id(c, 20, 20)),
    f!("_setreuid", |c| set_reid(c, 501, 501)),
    f!("_setregid", |c| set_reid(c, 20, 20)),
    // files and time
    f!("_utime", |c| utime(c)),
    f!("_utimes", |c| utimes(c)),
    f!("_futimens", |c| futimens(c)),
    f!("_futimes", |c| futimes(c)),
    f!("_creat", |c| creat(c)),
    f!("_mknod", |c| mknod(c)),
    f!("_lchown", |c| lchown(c)),
    f!("_fchownat", |c| fchownat(c)),
    f!("_lchmod", |c| lchmod(c)),
    f!("_flock", |c| flock(c)),
    f!("_getattrlist", |c| getattrlist(c)),
    f!("_fsctl", |c| fsctl(c)),
    f!("_getxattr", |c| getxattr(c)),
    f!("_fgetxattr", |c| getxattr(c)),
    f!("_listxattr", |c| listxattr(c)),
    f!("_flistxattr", |c| listxattr(c)),
    f!("_setxattr", |c| setxattr(c)),
    f!("_fsetxattr", |c| setxattr(c)),
    f!("_removexattr", |c| removexattr(c)),
    f!("_fremovexattr", |c| removexattr(c)),
    f!("_removefile", |c| removefile(c)),
    f!("_undelete", |c| undelete(c)),
    // strings and formats
    f!("_wcsdup", |c| wcsdup(c)),
    f!("_wcsstr", |c| wcsstr(c)),
    f!("_memset_s", |c| memset_s(c)),
    f!("_strsignal", |c| strsignal(c)),
    f!("_getdtablesize", |c| getdtablesize(c)),
    f!("_strmode", |c| strmode(c)),
    f!("_getbsize", |c| getbsize(c)),
    f!("_humanize_number", |c| humanize_number(c)),
    f!("_getpwent", |c| getpwent(c)),
    f!("_getpwnam", |c| getpwnam(c)),
    f!("_getpwuid", |c| getpwuid(c)),
    f!("_setpwent", |c| set_pwent(c)),
    f!("_endpwent", |c| end_pwent(c)),
    f!("_getgrent", |c| getgrent(c)),
    f!("_getgrnam", |c| getgrnam(c)),
    f!("_getgrgid", |c| getgrgid(c)),
    f!("_setgrent", |c| set_grent(c)),
    f!("_endgrent", |c| end_grent(c)),
    f!("_getentropy", |c| getentropy(c)),
    f!("_stpncpy", |c| stpncpy(c)),
    f!("_memmem", |c| memmem(c)),
    f!("_strtoq", |c| strtoq(c)),
    f!("_strtouq", |c| strtoq(c)),
    // termcap/terminfo
    f!("_tgetent", |c| tgetent(c)),
    f!("_tgetstr", |c| tgetstr(c)),
    f!("_tgetflag", |c| tgetflag(c)),
    f!("_tgetnum", |c| tgetnum(c)),
    f!("_tgoto", |c| tgoto(c)),
    f!("_tputs", |c| tputs(c)),
    f!("_setupterm", |c| setupterm(c)),
    f!("_tigetstr", |c| tigetstr(c)),
    f!("_tigetnum", |c| tigetnum(c)),
    f!("_tigetflag", |c| tigetflag(c)),
    // IOKit
    f!("_IOServiceMatching", |c| io_service_matching(c)),
    f!("_IOServiceGetMatchingService", |c| io_ok0(c)),
    f!("_IOServiceGetMatchingServices", |c| io_void0(c)),
    f!("_IOServiceOpen", |c| io_void0(c)),
    f!("_IOServiceClose", |c| io_ok0(c)),
    f!("_IOObjectRelease", |c| io_ok0(c)),
    f!("_IOIteratorNext", |c| io_ok0(c)),
    f!("_IOIteratorReset", |c| io_ok0(c)),
    f!("_IORegistryEntryCreateCFProperty", |c| io_property(c)),
    f!("_IORegistryEntryCreateCFProperties", |c| io_property(c)),
    f!("_IORegistryEntrySetCFProperty", |c| io_property(c)),
    f!("_IORegistryEntryGetParentEntry", |c| io_property(c)),
    f!("_IORegistryEntryFromPath", |c| io_property(c)),
    f!("_IOPMAssertionCreateWithDescription", |c| io_property(c)),
    f!("_IOPMAssertionSetProperty", |c| io_property(c)),
    f!("_IOPMAssertionRelease", |c| io_ok0(c)),
    // Security
    f!("_SecItemCopyMatching", |c| sec_item_not_found(c)),
    f!("_SecItemAdd", |c| sec_item_not_found(c)),
    f!("_SecItemUpdate", |c| sec_item_not_found(c)),
    f!("_SecItemDelete", |c| sec_item_not_found(c)),
    f!("_SecCopyErrorMessageString", |c| sec_null(c)),
    f!("_SecKeychainOpen", |c| sec_item_not_found(c)),
    f!("_SecTrustCreateWithCertificates", |c| sec_item_not_found(c)),
    f!("_SecTrustEvaluate", |c| sec_item_not_found(c)),
    f!("_SecIdentityCopyCertificate", |c| sec_item_not_found(c)),
    f!("_SecIdentityCopyPrivateKey", |c| sec_item_not_found(c)),
    f!("_SecIdentityGetTypeID", |c| { let _ = c; c.ret(0) }),
    f!("_SecCertificateGetTypeID", |c| { let _ = c; c.ret(0) }),
    f!("_SecCertificateCopyValues", |c| sec_null(c)),
    // XPC (no service registry; handles are opaque non-null tokens)
    f!("_xpc_get_type", |c| xpc_get_type(c)),
    f!("_xpc_release", |c| xpc_void(c)),
    f!("_xpc_retain", |c| xpc_retain(c)),
    f!("_xpc_dictionary_create", |c| xpc_dictionary_create(c)),
    f!("_xpc_dictionary_set_string", |c| io_property(c)),
    f!("_xpc_dictionary_set_uint64", |c| io_property(c)),
    f!("_xpc_dictionary_get_string", |c| sec_null(c)),
    f!("_xpc_connection_create_mach_service", |c| { let _ = (c.arg(), c.arg(), c.arg()); c.ret(0) }),
    f!("_xpc_connection_set_event_handler", |c| io_property(c)),
    f!("_xpc_connection_resume", |c| xpc_void(c)),
    f!("_xpc_connection_cancel", |c| xpc_void(c)),
    // Mach bookkeeping
    f!("_host_statistics64", |c| host_statistics64(c)),
    f!("_vm_deallocate", |c| vm_deallocate(c)),
    f!("_mach_vm_deallocate", |c| vm_deallocate(c)),
    f!("_task_info", |c| task_info(c)),
    f!("_task_read_for_pid", |c| task_read_for_pid(c)),
    f!("_pid_for_task", |c| pid_for_task(c)),
    f!("_proc_pidinfo", |c| proc_pidinfo(c)),
    f!("_proc_name", |c| proc_name(c)),
    f!("_readpassphrase", |c| readpassphrase(c)),
    f!("_getpass", |c| getpass(c)),
    // uuid
    f!("_uuid_parse", |c| uuid_parse(c)),
    f!("_uuid_unparse", |c| uuid_unparse(c, false)),
    f!("_uuid_unparse_lower", |c| uuid_unparse(c, false)),
    f!("_uuid_unparse_upper", |c| uuid_unparse(c, true)),
    // ACL probing (no ACLs: callers behave as on a filesystem without extended ACLs)
    f!("_acl_free", |c| { let _ = c.arg(); c.ret(0) }),
    f!("_acl_get_link_np", |c| acl_null(c)),
    f!("_acl_get_fd_np", |c| acl_null(c)),
    f!("_acl_get_file", |c| acl_null(c)),
    f!("_acl_init", |c| { let _ = c.arg(); c.ret(0) }),
    f!("_acl_dup", |c| acl_null(c)),
    f!("_acl_get_entry", |c| acl_entry_zero(c)),
    f!("_acl_get_tag_type", |c| acl_fail(c)),
    f!("_acl_get_permset", |c| acl_fail(c)),
    f!("_acl_get_flagset_np", |c| acl_fail(c)),
    f!("_acl_get_qualifier", |c| acl_null(c)),
    f!("_acl_get_perm_np", |c| acl_zero(c)),
    f!("_acl_get_flag_np", |c| acl_zero(c)),
    f!("_acl_to_text", |c| acl_null(c)),
    f!("_acl_set_file", |c| acl_fail(c)),
    f!("_acl_set_fd_np", |c| acl_fail(c)),
    // System V shared memory (not implemented by the Linux layer)
    f!("_shmget", |c| shmget(c)),
    f!("_shmat", |c| shmat(c)),
    f!("_shmctl", |c| shmctl(c)),
    f!("_shmdt", |c| shmdt(c)),
    // small POSIX/BSD corners
    f!("_isblank", |c| isblank(c)),
    f!("_getrusage", |c| getrusage(c)),
    f!("_mlock", |c| mlock(c)),
    f!("_munlock", |c| mlock(c)),
    f!("_tcflush", |c| tcflush(c)),
    f!("_tcgetpgrp", |c| tcgetpgrp(c)),
    f!("_tcsetpgrp", |c| tcsetpgrp(c)),
    f!("_getutxent", |c| getutxent(c)),
    f!("_getutxid", |c| getutxent(c)),
    f!("_getutxline", |c| getutxent(c)),
    f!("_setutxent", |c| c.ret(0)),
    f!("_endutxent", |c| c.ret(0)),
    f!("_pututxline", |c| pututxline(c)),
    f!("_getgrouplist", |c| getgrouplist(c)),
    f!("_initgroups", |c| initgroups(c)),
    f!("_setgroups", |c| setgroups(c)),
    f!("_getloadavg", |c| getloadavg(c)),
    f!("_iconv_open", |c| iconv_open(c)),
    f!("_iconv", |c| iconv(c)),
    f!("_iconv_close", |c| { let _ = c.arg(); c.ret(0) }),
    f!("_csops", |c| csops(c)),
    f!("_csops_audittoken", |c| csops(c)),
    f!("_sandbox_check", |c| sandbox_check(c)),
    f!("_sandbox_init", |c| noop3(c)),
    f!("_sandbox_free_error", |c| { let _ = c.arg(); c.ret(0) }),
    f!("_semaphore_create", |c| { let (_t, sem, _p, _v) = (c.arg(), c.arg(), c.arg(), c.arg()); if sem != 0 { let _ = c.mem.write_u32(sem, 1); } c.ret(0) }),
    f!("_semaphore_destroy", |c| { let _ = (c.arg(), c.arg()); c.ret(0) }),
    f!("_semaphore_signal", |c| { let _ = c.arg(); c.ret(0) }),
    f!("_semaphore_signal_all", |c| { let _ = c.arg(); c.ret(0) }),
    f!("_semaphore_wait", |c| { let _ = c.arg(); c.ret(0) }),
    f!("_semaphore_timedwait", |c| { let _ = (c.arg(), c.arg(), c.arg()); c.ret(0) }),
    f!("_semaphore_wait_signal", |c| { let _ = (c.arg(), c.arg()); c.ret(0) }),
    f!("_voucher_mach_msg_set", |c| { let _ = c.arg(); c.ret(0) }),
    f!("_mig_deallocate", |c| { let _ = (c.arg(), c.arg()); c.ret(0) }),
    f!("_fprint_objid", |c| fail_unsupported(c)),
    f!("_task_generate_corpse", |c| { let _ = (c.arg(), c.arg()); c.ret(5) }),
    f!("_task_map_corpse_info_64", |c| { let _ = (c.arg(), c.arg(), c.arg(), c.arg()); c.ret(5) }),
    f!("_dyld_process_info_create", |c| { let _ = (c.arg(), c.arg(), c.arg()); c.ret(0) }),
    f!("_dyld_process_info_release", |c| { let _ = c.arg(); c.ret(0) }),
    f!("_os_assert_log", |c| { let _ = (c.arg(), c.arg()); c.ret(0) }),
    f!("_os_crash", |c| os_log_impl(c)),
    // remaining small corners
    f!("_cfgetospeed", |c| cfgetospeed(c)),
    f!("_cfgetispeed", |c| cfgetospeed(c)),
    f!("_cfsetospeed", |c| { let _ = (c.arg(), c.arg()); c.ret(0) }),
    f!("_cfsetispeed", |c| { let _ = (c.arg(), c.arg()); c.ret(0) }),
    f!("_fchdir", |c| fchdir(c)),
    f!("_rindex", |c| rindex(c)),
    f!("_explicit_bzero", |c| explicit_bzero(c)),
    f!("_recallocarray", |c| recallocarray(c)),
    f!("_reallocarray", |c| recallocarray(c)),
    f!("_freezero", |c| freezero(c)),
    f!("_setpgid", |c| setpgid(c)),
    f!("_killpg", |c| killpg(c)),
    f!("_sigsuspend", |c| sigsuspend(c)),
    f!("_chroot", |c| chroot(c)),
    f!("_grantpt", |c| grantpt(c)),
    f!("_unlockpt", |c| grantpt(c)),
    f!("_ptsname", |c| ptsname(c)),
    f!("_if_nametoindex", |c| if_nametoindex(c)),
    f!("_proc_pidpath", |c| proc_pidpath(c)),
    f!("_backtrace", |c| backtrace(c)),
    f!("_backtrace_symbols", |c| { let _ = (c.arg(), c.arg()); c.ret(0) }),
    f!("_backtrace_symbols_fd", |c| { let _ = (c.arg(), c.arg(), c.arg()); c.ret(0) }),
    f!("_thread_info", |c| thread_info(c)),
    f!("_vm_allocate", |c| vm_allocate(c)),
    f!("_mach_port_allocate", |c| mach_ok(c)),
    f!("_mach_port_mod_refs", |c| mach_ok(c)),
    f!("_mach_port_insert_right", |c| mach_ok(c)),
    f!("_mach_ports_register", |c| mach_ok(c)),
    f!("_mach_ports_lookup", |c| mach_ok(c)),
    f!("_mach_msg_destroy", |c| { let _ = c.arg(); c.ret(0) }),
    f!("_mach_msg", |c| { let _ = (c.arg(), c.arg(), c.arg(), c.arg(), c.arg(), c.arg()); c.ret(0x1000_0003) }), // MACH_SEND_INVALID_DEST
    f!("_notify_register_dispatch", |c| mach_ok(c)),
    f!("_notify_register_check", |c| mach_ok(c)),
    f!("_notify_cancel", |c| { let _ = c.arg(); c.ret(0) }),
    f!("_notify_get_state", |c| notify_state(c)),
    f!("_notify_post", |c| { let _ = c.arg(); c.ret(0) }),
    f!("_curses_version", |c| curses_version(c)),
    f!("__nc_rootname", |c| { let _ = c.arg(); c.ret(0) }),
    f!("_fgetattrlist", |c| getattrlist(c)),
    f!("_SCPreferencesCreate", |c| { let _ = (c.arg(), c.arg(), c.arg()); c.ret(0) }),
    f!("_SCPreferencesGetValue", |c| { let _ = (c.arg(), c.arg()); c.ret(0) }),
    f!("_SCPreferencesSetValue", |c| { let _ = (c.arg(), c.arg(), c.arg()); c.ret(0) }),
    f!("_SCPreferencesCommitChanges", |c| { let _ = c.arg(); c.ret(0) }),
    f!("_SCPreferencesApplyChanges", |c| { let _ = c.arg(); c.ret(0) }),
    f!("_SCPreferencesSynchronize", |c| { let _ = c.arg(); c.ret(1) }),
    f!("_fflagstostr", |c| fflagstostr(c)),
    f!("_strtofflags", |c| strtofflags(c)),
    f!("_mbr_identifier_translate", |c| mbr_identifier_translate(c)),
    f!("_mbr_identifier_to_uuid", |c| unsupported(c)),
    f!("_clonefile", |c| clonefile(c)),
    f!("_filesec_init", |c| filesec_init(c)),
    f!("_filesec_free", |c| filesec_free(c)),
    f!("_filesec_set_property", |c| { let _ = (c.arg(), c.arg(), c.arg()); c.ret(0) }),
    f!("_filesec_get_property", |c| { let _ = (c.arg(), c.arg(), c.arg()); c.set_errno(45); c.ret(u64::MAX) }),
    f!("_filesec_set_security", |c| { let _ = (c.arg(), c.arg()); c.ret(0) }),
    f!("_filesec_get_security", |c| { let _ = (c.arg(), c.arg()); c.set_errno(45); c.ret(u64::MAX) }),
    f!("_filesec_set_transparent", |c| { let _ = (c.arg(), c.arg()); c.ret(0) }),
    f!("_chmodx_np", |c| unsupported(c)),
    f!("_fchmodx_np", |c| unsupported(c)),
    f!("_acl_add_flag_np", |c| unsupported(c)),
    f!("_acl_add_perm", |c| unsupported(c)),
    f!("_acl_copy_entry", |c| unsupported(c)),
    f!("_acl_create_entry", |c| unsupported(c)),
    f!("_acl_create_entry_np", |c| unsupported(c)),
    f!("_acl_delete_entry", |c| unsupported(c)),
    f!("_acl_delete_flag_np", |c| unsupported(c)),
    f!("_acl_delete_perm", |c| unsupported(c)),
    f!("_acl_set_flagset_np", |c| unsupported(c)),
    f!("_acl_set_permset", |c| unsupported(c)),
    f!("_acl_set_qualifier", |c| unsupported(c)),
    f!("_acl_set_tag_type", |c| unsupported(c)),
];

