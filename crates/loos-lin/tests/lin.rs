mod common;
use common::*;
use loos_lin::bridge::*;
use loos_lin::errno::*;
use loos_lin::fs::LinFs;
use loos_lin::sys::*;
use loos_lin::loader;
use std::cell::RefCell;
use std::rc::Rc;

#[test]
fn l2_static_echo_runs_and_exits() {
    let mut sys = new_sys();
    sys.fs.add_file("/bin/echo", &elf_exec(&echo_program("hello from linux\n", 3), 0), 0o755);
    let pid = sys.spawn("/bin/echo", &[sh("echo"), sh("hi")], &[sh("PATH=/bin")]).unwrap();
    let r = run(&mut sys, pid);
    assert_eq!(r, Sys::ProcessExit(3 << 8));
    assert_eq!(sys.console_take(), b"hello from linux\n");
}

#[test]
fn l0_stack_layout_and_auxv() {
    let mut sys = new_sys();
    sys.fs.add_file("/bin/nop", &elf_exec(&[0x0F, 0x05], 0x3000), 0o755);
    let pid = sys.spawn("/bin/nop", &[sh("nop"), sh("a1"), sh("a2")], &[sh("K=V")]).unwrap();
    let t = sys.thread(pid).unwrap().regs;
    assert_eq!(t.rip, 0x400078);
    assert_eq!(t.rsp % 16, 0);
    let mem = &mut sys.process_mut(pid).unwrap().mem;
    assert_eq!(mem.read_u64(t.rsp).unwrap(), 3);
    let a0 = mem.read_u64(t.rsp + 8).unwrap();
    assert_eq!(mem.read_cstr(a0, 100).unwrap(), "nop");
    let a2 = mem.read_u64(t.rsp + 24).unwrap();
    assert_eq!(mem.read_cstr(a2, 100).unwrap(), "a2");
    assert_eq!(mem.read_u64(t.rsp + 32).unwrap(), 0);
    let e0 = mem.read_u64(t.rsp + 40).unwrap();
    assert_eq!(mem.read_cstr(e0, 100).unwrap(), "K=V");
    // auxv follows envp NULL
    let mut p = t.rsp + 56;
    let mut aux = std::collections::BTreeMap::new();
    loop {
        let (k, v) = (mem.read_u64(p).unwrap(), mem.read_u64(p + 8).unwrap());
        if k == 0 {
            break;
        }
        aux.insert(k, v);
        p += 16;
    }
    assert_eq!(aux[&loader::at::PAGESZ], 4096);
    assert_eq!(aux[&loader::at::ENTRY], 0x400078);
    assert_eq!(aux[&loader::at::PHDR], 0x400040);
    assert_eq!(aux[&loader::at::PHNUM], 1);
    assert_eq!(aux[&loader::at::BASE], 0);
    assert_eq!(mem.read_cstr(aux[&loader::at::PLATFORM], 16).unwrap(), "x86_64");
    // bss is zero and mapped; brk starts after the image
    assert_eq!(mem.read_u64(0x401000).unwrap(), 0);
    assert!(mem.brk_start >= 0x403000);
}

#[test]
fn loader_rejects_malformed_elf() {
    use loos_lin::elf::Elf;
    assert_eq!(Elf::parse(b"not an elf").unwrap_err(), ENOEXEC);
    let mut e = elf_exec(&[0x90], 0);
    e[64 + 32] = 0xff; // filesz huge
    e[64 + 33] = 0xff;
    assert_eq!(Elf::parse(&e).unwrap_err(), EINVAL);
    let mut e = elf_exec(&[0x90], 0);
    e[18] = 40; // ARM
    assert_eq!(Elf::parse(&e).unwrap_err(), ENOEXEC);
    let mut e = elf_exec(&[0x90], 0);
    e[64 + 16..64 + 24].copy_from_slice(&0xffff_ffff_ffff_f000u64.to_le_bytes());
    assert!(Elf::parse(&e).is_err());
}

#[test]
fn l3_dynamic_debian_style_load_with_host_ldso() {
    // Uses the host's real glibc + ld.so + a real PIE binary when present (unmodified upstream files).
    let (ld, libc, bin) = ("/lib64/ld-linux-x86-64.so.2", "/lib64/libc.so.6", "/usr/bin/true");
    let (Ok(ldd), Ok(libcd), Ok(bind)) = (std::fs::read(ld), std::fs::read(libc), std::fs::read(bin)) else {
        eprintln!("host glibc not found; skipping");
        return;
    };
    let mut sys = new_sys();
    sys.fs.add_file("/lib64/ld-linux-x86-64.so.2", &ldd, 0o755);
    sys.fs.add_file("/lib/x86_64-linux-gnu/libc.so.6", &libcd, 0o755);
    sys.fs.add_symlink("/lib/x86_64-linux-gnu/libc.so.6.link", "libc.so.6");
    sys.fs.add_file("/usr/bin/true", &bind, 0o755);
    let pid = sys.spawn("/usr/bin/true", &[sh("true")], &[]).unwrap();
    let t = sys.thread(pid).unwrap().regs;
    let p = sys.process(pid).unwrap();
    // Entry is inside the interpreter mapping, program PIE is at its base.
    assert!(t.rip >= loader::INTERP_BASE && t.rip < loader::INTERP_BASE + (16 << 20), "rip {:#x}", t.rip);
    let maps = p.mem.maps();
    assert!(maps.contains("/usr/bin/true") && maps.contains("ld-linux"), "{maps}");
    let mut mem = p.mem.clone();
    assert_eq!(mem.read_vec(loader::INTERP_BASE + 1, 3).unwrap(), b"ELF");
    // Emulate the start of ld.so: it mmaps libc from a real fd and we hand back the real bytes.
    let tid = pid;
    let path = put(&mut sys, pid, "/lib/x86_64-linux-gnu/libc.so.6.link");
    let fd = sc(&mut sys, tid, 257, &[(-100i64) as u64, path, 0]);
    assert!(fd >= 3, "openat -> {fd}");
    let st = put(&mut sys, pid, &"\0".repeat(150));
    assert_eq!(sc(&mut sys, tid, 5, &[fd as u64, st]), 0);
    let size = sys.process_mut(pid).unwrap().mem.read_u64(st + 48).unwrap();
    assert_eq!(size as usize, libcd.len());
    let addr = sc(&mut sys, tid, 9, &[0, size, 1, 2, fd as u64, 0]);
    assert!(addr > 0);
    let got = sys.process_mut(pid).unwrap().mem.read_vec(addr as u64, 4).unwrap();
    assert_eq!(&got, b"\x7fELF");
    assert_eq!(sc(&mut sys, tid, 10, &[addr as u64, size, 5]), 0);
    assert_eq!(sc(&mut sys, tid, 11, &[addr as u64, size]), 0);
    assert_eq!(sc(&mut sys, tid, 3, &[fd as u64]), 0);
    // glibc startup probes
    assert_eq!(sc(&mut sys, tid, 158, &[0x1002, 0x7fff_f7e0_1000]), 0);
    assert_eq!(sys.thread(tid).unwrap().regs.fs_base, 0x7fff_f7e0_1000);
    assert_eq!(sc(&mut sys, tid, 218, &[0x7fff_f7e0_1010]), tid as i64);
    assert_eq!(sc(&mut sys, tid, 334, &[0, 32, 0, 0]), -ENOSYS);
    let missing = put(&mut sys, pid, "/etc/ld.so.cache");
    assert_eq!(sc(&mut sys, tid, 257, &[(-100i64) as u64, missing, 0]), -ENOENT);
}

#[test]
fn shebang_exec_and_fork_pipe_wait() {
    let mut sys = new_sys();
    sys.fs.add_file("/bin/child", &elf_exec(&echo_program("child says hi\n", 5), 0), 0o755);
    sys.fs.add_file("/tmp/s.sh", b"#!/bin/child -x\necho\n", 0o755);
    let pid = spawn_nop(&mut sys);
    // pipe
    let fds = put(&mut sys, pid, &"\0".repeat(8));
    assert_eq!(sc(&mut sys, pid, 22, &[fds]), 0);
    let (r, w) = {
        let m = &mut sys.process_mut(pid).unwrap().mem;
        (m.read_u32(fds).unwrap() as u64, m.read_u32(fds + 4).unwrap() as u64)
    };
    // fork
    let child = sc(&mut sys, pid, 57, &[]) as u32;
    assert!(child > pid);
    assert_eq!(sys.thread(child).unwrap().regs.rax, 0);
    // parent: wait4 blocks until child exits
    let st = put(&mut sys, pid, "\0\0\0\0\0\0\0\0");
    assert_eq!(sys.syscall(pid, 61, [u64::MAX, st, 0, 0, 0, 0]), Sys::Blocked);
    // child: reads from the empty pipe -> blocks; parent writes -> child wakes with data
    let buf = put(&mut sys, child, &"\0".repeat(16));
    assert_eq!(sys.syscall(child, 0, [r, buf, 16, 0, 0, 0]), Sys::Blocked);
    let msg = put(&mut sys, pid, "ping");
    // parent must close its read end for EOF semantics later; write 4 bytes
    assert_eq!(sc(&mut sys, pid, 1, &[w, msg, 4]), 4);
    assert_eq!(sys.thread(child).unwrap().regs.rax, 4);
    assert_eq!(sys.process_mut(child).unwrap().mem.read_vec(buf, 4).unwrap(), b"ping");
    // child execs the script (shebang -> /bin/child), runs, exits 5; parent's wait4 completes
    let path = put(&mut sys, child, "/tmp/s.sh");
    let argv_s = put(&mut sys, child, "s.sh");
    let argv = put(&mut sys, child, &"\0".repeat(16));
    sys.process_mut(child).unwrap().mem.write_u64(argv, argv_s).unwrap();
    assert_eq!(sys.syscall(child, 59, [path, argv, 0, 0, 0, 0]), Sys::Exec);
    assert_eq!(sys.process(child).unwrap().exe, "/bin/child");
    assert_eq!(sys.process(child).unwrap().argv, vec!["/bin/child", "-x", "/tmp/s.sh"]);
    assert_eq!(run(&mut sys, child), Sys::ProcessExit(5 << 8));
    assert_eq!(sys.console_take(), b"child says hi\n");
    assert_eq!(sys.thread(pid).unwrap().regs.rax, child as u64, "wait4 returned child pid");
    assert_eq!(sys.process_mut(pid).unwrap().mem.read_u32(st).unwrap(), 5 << 8);
    assert!(sys.process(child).is_none(), "zombie reaped");
    assert_eq!(sc(&mut sys, pid, 61, &[u64::MAX, 0, 1]), -ECHILD);
}

#[test]
fn l5_threads_futex_and_exit_clears_tid() {
    let mut sys = new_sys();
    let pid = spawn_nop(&mut sys);
    let word = put(&mut sys, pid, "\0\0\0\0");
    sys.process_mut(pid).unwrap().mem.write_u32(word, 1).unwrap();
    let stack = 0x7fff_f000_0000u64;
    sys.process_mut(pid).unwrap().mem.map_fixed(stack - 0x10000, 0x10000, 3, &[], "tstack").unwrap();
    // CLONE_VM|FS|FILES|SIGHAND|THREAD|SYSVSEM|SETTLS|PARENT_SETTID|CHILD_CLEARTID
    let flags = 0x100 | 0x200 | 0x400 | 0x800 | 0x10000 | 0x40000 | 0x80000 | 0x100000 | 0x200000;
    let ctid = word + 8;
    let t2 = sc(&mut sys, pid, 56, &[flags, stack, ctid, ctid, 0xdead_0000]) as u32;
    assert!(t2 > pid);
    let c = sys.thread(t2).unwrap();
    assert_eq!((c.regs.rax, c.regs.rsp, c.regs.fs_base, c.pid), (0, stack, 0xdead_0000, pid));
    assert_eq!(sys.process_mut(pid).unwrap().mem.read_u32(ctid).unwrap(), t2);
    // main thread futex-waits on *word==1 (blocks), child wakes it
    assert_eq!(sys.syscall(pid, 202, [word, 128, 1, 0, 0, 0]), Sys::Blocked);
    assert_eq!(sc(&mut sys, t2, 202, &[word, 129, 1]), 1);
    assert_eq!(sys.thread(pid).unwrap().state, TState::Runnable);
    assert_eq!(sys.thread(pid).unwrap().regs.rax, 0);
    // value mismatch -> EAGAIN
    assert_eq!(sc(&mut sys, pid, 202, &[word, 128, 7]), -EAGAIN);
    // timeout: wait with 1ms timeout, advance clock
    let ts = put(&mut sys, pid, &"\0".repeat(16));
    sys.process_mut(pid).unwrap().mem.write_u64(ts + 8, 1_000_000).unwrap();
    assert_eq!(sys.syscall(pid, 202, [word, 128, 1, ts, 0, 0]), Sys::Blocked);
    sys.advance(2_000_000);
    assert_eq!(sys.thread(pid).unwrap().regs.rax as i64, -ETIMEDOUT);
    // main waits on ctid (pthread_join); child thread exits -> ctid zeroed + waiter woken
    assert_eq!(sys.syscall(pid, 202, [ctid, 128, t2 as u64, 0, 0, 0]), Sys::Blocked);
    assert_eq!(sys.syscall(t2, 60, [0; 6]), Sys::ThreadExit);
    assert_eq!(sys.process_mut(pid).unwrap().mem.read_u32(ctid).unwrap(), 0);
    assert_eq!(sys.thread(pid).unwrap().state, TState::Runnable);
    assert!(sys.thread(t2).is_none());
    assert_eq!(sys.process(pid).unwrap().threads, vec![pid]);
}

#[test]
fn a_signal_on_the_way_to_sleep_ends_the_sleep() {
    let mut sys = new_sys();
    let pid = spawn_nop(&mut sys);
    assert_eq!(sys.take_ready(0), Some(pid));
    // It computes on processor 0 and is about to call pause() when another processor sends SIGTERM.
    assert!(sys.send_signal(pid, None, 15));
    sys.syscall(pid, 34, [0; 6]);
    assert_eq!(sys.deliver_signal(pid), Delivery::Killed(15));
}

#[test]
fn opening_a_fifo_waits_for_the_other_side() {
    let mut sys = new_sys();
    let (w, r) = (spawn_nop(&mut sys), spawn_nop(&mut sys));
    let (pw, pr) = (put(&mut sys, w, "/ff"), put(&mut sys, r, "/ff"));
    assert_eq!(sc(&mut sys, w, 133, &[pw, 0o010600, 0]), 0);
    assert_eq!(sc(&mut sys, w, 2, &[pw, 0o4001, 0]), -6, "ENXIO: nobody reads");
    // The writer comes first and waits, so what it writes cannot get lost before anybody reads.
    assert_eq!(sys.syscall(w, 2, [pw, 1, 0, 0, 0, 0]), Sys::Blocked);
    let fr = sc(&mut sys, r, 2, &[pr, 0]) as u64;
    assert_eq!(sys.thread(w).unwrap().state, TState::Runnable);
    let fw = sys.thread(w).unwrap().regs.rax;
    assert_eq!(sc(&mut sys, w, 1, &[fw, pw, 3]), 3);
    assert_eq!(sc(&mut sys, w, 3, &[fw]), 0);
    let to = pr + 64;
    assert_eq!((sc(&mut sys, r, 0, &[fr, to, 8]), sc(&mut sys, r, 0, &[fr, to, 8])), (3, 0));
    assert_eq!(sc(&mut sys, r, 3, &[fr]), 0);
    // A signal ends the wait, and the side it had opened is gone again.
    assert_eq!(sys.syscall(r, 2, [pr, 0, 0, 0, 0, 0]), Sys::Blocked);
    assert!(sys.send_signal(r, None, 15));
    assert_eq!(sys.deliver_signal(r), Delivery::Killed(15));
    assert_eq!(sc(&mut sys, w, 2, &[pw, 0o4001, 0]), -6);
}

#[test]
fn l5_signal_handler_frame_and_sigreturn() {
    let mut sys = new_sys();
    let pid = spawn_nop(&mut sys);
    let act = put(&mut sys, pid, &"\0".repeat(32));
    let (handler, restorer) = (0x400100u64, 0x400200u64);
    {
        let m = &mut sys.process_mut(pid).unwrap().mem;
        m.write_u64(act, handler).unwrap();
        m.write_u64(act + 8, 0x0400_0000).unwrap(); // SA_RESTORER
        m.write_u64(act + 16, restorer).unwrap();
    }
    assert_eq!(sc(&mut sys, pid, 13, &[10, act, 0, 8]), 0);
    // set some register state, send SIGUSR1 to self, deliver
    {
        let t = sys.thread_mut(pid).unwrap();
        t.regs.rbx = 0xb0b;
        t.regs.rip = 0x400080;
    }
    let before = sys.thread(pid).unwrap().regs;
    assert_eq!(sc(&mut sys, pid, 62, &[pid as u64, 10]), 0);
    assert_eq!(sys.deliver_signal(pid), Delivery::Handler(10));
    let t = sys.thread(pid).unwrap().clone();
    assert_eq!((t.regs.rip, t.regs.rdi), (handler, 10));
    assert_eq!((t.regs.rsp + 8) % 16, 0, "handler entry alignment");
    assert_ne!(t.sigmask & (1 << 9), 0, "signal blocked during handler");
    assert_eq!(sys.process_mut(pid).unwrap().mem.read_u64(t.regs.rsp).unwrap(), restorer);
    // handler returns via restorer -> rt_sigreturn
    sys.thread_mut(pid).unwrap().regs.rsp += 8;
    assert_eq!(sys.syscall(pid, 15, [0; 6]), Sys::Restored);
    let after = sys.thread(pid).unwrap();
    assert_eq!(after.regs, before);
    assert_eq!(after.sigmask, 0);
    // SIG_IGN drops, default SIGTERM kills with status 15
    let ign = put(&mut sys, pid, &"\u{1}\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0");
    assert_eq!(sc(&mut sys, pid, 13, &[12, ign, 0, 8]), 0);
    sc(&mut sys, pid, 62, &[pid as u64, 12]);
    assert_eq!(sys.deliver_signal(pid), Delivery::None);
    sc(&mut sys, pid, 62, &[pid as u64, 15]);
    assert_eq!(sys.deliver_signal(pid), Delivery::Killed(15));
    assert!(sys.process(pid).is_none());
    // blocked sleeper gets EINTR
    let p2 = spawn_nop(&mut sys);
    let ts = put(&mut sys, p2, &"\0".repeat(16));
    sys.process_mut(p2).unwrap().mem.write_u64(ts, 5).unwrap();
    assert_eq!(sys.syscall(p2, 35, [ts, 0, 0, 0, 0, 0]), Sys::Blocked);
    let h = put(&mut sys, p2, &"\0".repeat(32));
    sys.process_mut(p2).unwrap().mem.write_u64(h, 0x400100).unwrap();
    sc(&mut sys, p2, 13, &[2, h, 0, 8]);
    sys.send_signal(p2, None, 2);
    assert_eq!(sys.thread(p2).unwrap().regs.rax as i64, -EINTR);
}

#[test]
fn files_dirs_mmap_brk_and_misc_syscalls() {
    let mut sys = new_sys();
    let pid = spawn_nop(&mut sys);
    let t = pid;
    // create/write/read/lseek
    let f = put(&mut sys, t, "/tmp/a.txt");
    let fd = sc(&mut sys, t, 257, &[(-100i64) as u64, f, 0o102, 0o644]);
    assert!(fd >= 3);
    let data = put(&mut sys, t, "hello world");
    assert_eq!(sc(&mut sys, t, 1, &[fd as u64, data, 11]), 11);
    assert_eq!(sc(&mut sys, t, 8, &[fd as u64, 6, 0]), 6);
    let buf = put(&mut sys, t, &"\0".repeat(32));
    assert_eq!(sc(&mut sys, t, 0, &[fd as u64, buf, 32]), 5);
    assert_eq!(sys.process_mut(t).unwrap().mem.read_vec(buf, 5).unwrap(), b"world");
    assert_eq!(sc(&mut sys, t, 8, &[fd as u64, 0, 2]), 11);
    assert_eq!(sys.fs.file("/tmp/a.txt").unwrap(), b"hello world");
    // O_EXCL on existing
    assert_eq!(sc(&mut sys, t, 257, &[(-100i64) as u64, f, 0o302, 0o644]), -EEXIST);
    // getdents64
    let d = put(&mut sys, t, "/tmp");
    let dfd = sc(&mut sys, t, 257, &[(-100i64) as u64, d, 0o200000]);
    let db = put(&mut sys, t, &"\0".repeat(512));
    let n = sc(&mut sys, t, 217, &[dfd as u64, db, 512]);
    assert!(n > 0);
    let names = sys.process_mut(t).unwrap().mem.read_vec(db, n as usize).unwrap();
    assert!(String::from_utf8_lossy(&names).contains("a.txt"));
    // mkdir / rename / unlink / chdir / getcwd
    let nd = put(&mut sys, t, "/tmp/sub");
    assert_eq!(sc(&mut sys, t, 83, &[nd, 0o755]), 0);
    assert_eq!(sc(&mut sys, t, 80, &[nd]), 0);
    let cw = put(&mut sys, t, &"\0".repeat(64));
    assert_eq!(sc(&mut sys, t, 79, &[cw, 64]), 9);
    assert_eq!(sys.process_mut(t).unwrap().mem.read_cstr(cw, 64).unwrap(), "/tmp/sub");
    let rel_old = put(&mut sys, t, "../a.txt");
    let rel_new = put(&mut sys, t, "b.txt");
    assert_eq!(sc(&mut sys, t, 82, &[rel_old, rel_new]), 0);
    assert!(sys.fs.file("/tmp/sub/b.txt").is_some());
    let (abs, here) = (put(&mut sys, t, "/tmp/sub/b.txt"), sc(&mut sys, t, 257, &[(-100i64) as u64, nd, 0o200000]));
    let ln = put(&mut sys, t, "ln");
    assert_eq!(sc(&mut sys, t, 266, &[abs, here as u64, ln]), 0, "symlinkat");
    assert_eq!(sys.fs.readlink("/tmp/sub/ln").unwrap(), "/tmp/sub/b.txt");
    assert_eq!((sc(&mut sys, t, 74, &[fd as u64]), sc(&mut sys, t, 162, &[])), (0, 0));
    assert_eq!(sc(&mut sys, t, 87, &[rel_new]), 0);
    let ne = put(&mut sys, t, "/nonexistent");
    assert_eq!(sc(&mut sys, t, 80, &[ne]), -ENOENT);
    // brk grows and is writable
    let b0 = sc(&mut sys, t, 12, &[0]) as u64;
    assert_eq!(sc(&mut sys, t, 12, &[b0 + 0x5000]) as u64, b0 + 0x5000);
    sys.process_mut(t).unwrap().mem.write_u64(b0 + 0x4ff0, 42).unwrap();
    assert_eq!(sc(&mut sys, t, 12, &[b0]) as u64, b0);
    assert!(sys.process_mut(t).unwrap().mem.write_u64(b0 + 0x4ff0, 1).is_err());
    // anon mmap, partial munmap splits the region, mprotect, fixed overlap replaces
    let m = sc(&mut sys, t, 9, &[0, 0x4000, 3, 0x22, u64::MAX, 0]) as u64;
    assert_eq!(m % 4096, 0);
    assert_eq!(sc(&mut sys, t, 11, &[m + 0x1000, 0x1000]), 0);
    assert!(sys.process_mut(t).unwrap().mem.read_vec(m + 0x1000, 1).is_err());
    assert!(sys.process_mut(t).unwrap().mem.read_vec(m + 0x2000, 1).is_ok());
    assert_eq!(sc(&mut sys, t, 10, &[m, 0x1000, 1]), 0);
    assert_eq!(sys.process(t).unwrap().mem.prot_at(m), Some(1));
    assert_eq!(sc(&mut sys, t, 9, &[m, 0x1000, 3, 0x32, u64::MAX, 0]) as u64, m);
    assert_eq!(sc(&mut sys, t, 9, &[0, 0, 3, 0x22, u64::MAX, 0]), -EINVAL);
    // uname / clock / getrandom / prlimit / ioctl / dev nodes
    let ub = put(&mut sys, t, &"\0".repeat(400));
    assert_eq!(sc(&mut sys, t, 63, &[ub]), 0);
    assert_eq!(sys.process_mut(t).unwrap().mem.read_cstr(ub, 64).unwrap(), "Linux");
    let ts = put(&mut sys, t, &"\0".repeat(16));
    assert_eq!(sc(&mut sys, t, 228, &[1, ts]), 0);
    sys.advance(1_500_000_000);
    assert_eq!(sc(&mut sys, t, 228, &[1, ts]), 0);
    assert_eq!(sys.process_mut(t).unwrap().mem.read_u64(ts).unwrap(), 1);
    assert_eq!(sc(&mut sys, t, 318, &[ub, 32, 0]), 32);
    assert_eq!(sc(&mut sys, t, 16, &[1, 0x5413, ub]), 0);
    assert_eq!(sc(&mut sys, t, 16, &[fd as u64, 0x5401, ub]), -ENOTTY);
    let dn = put(&mut sys, t, "/dev/null");
    let nul = sc(&mut sys, t, 257, &[(-100i64) as u64, dn, 1]);
    assert_eq!(sc(&mut sys, t, 1, &[nul as u64, data, 11]), 11);
    let pm = put(&mut sys, t, "/proc/self/maps");
    let pr = sc(&mut sys, t, 257, &[(-100i64) as u64, pm, 0]);
    assert_eq!(sc(&mut sys, t, 0, &[pr as u64, ub, 64]), 64);
    assert!(sc(&mut sys, t, 41, &[2, 1, 0]) >= 3, "sockets are supported (loopback)");
    assert_eq!(sc(&mut sys, t, 99999, &[]), -ENOSYS);
    // dup2 / close
    assert_eq!(sc(&mut sys, t, 33, &[fd as u64, 20]), 20);
    assert_eq!(sc(&mut sys, t, 3, &[20]), 0);
    assert_eq!(sc(&mut sys, t, 3, &[20]), -EBADF);
}

#[test]
fn dri_render_node_answers_mesa_probing_ioctls() {
    let mut sys = new_sys();
    let t = spawn_nop(&mut sys);
    let dn = put(&mut sys, t, "/dev/dri/renderD128");
    let fd = sc(&mut sys, t, 257, &[(-100i64) as u64, dn, 2]);
    assert!(fd >= 3, "open /dev/dri/renderD128 -> {fd}");
    // fstat: character device with rdev major 226, minor 128.
    let stbuf = put(&mut sys, t, &"\0".repeat(144));
    assert_eq!(sc(&mut sys, t, 5, &[fd as u64, stbuf]), 0);
    let rdev = sys.process_mut(t).unwrap().mem.read_u64(stbuf + 40).unwrap();
    assert_eq!(rdev, 128 | (226 << 8), "rdev should encode major 226, minor 128: {rdev}");
    // DRM_IOCTL_VERSION fills version 2.4.0 and the LoOS name/desc/date strings.
    let name_buf = put(&mut sys, t, &"\0".repeat(32));
    let desc_buf = put(&mut sys, t, &"\0".repeat(64));
    let date_buf = put(&mut sys, t, &"\0".repeat(16));
    let ver = put(&mut sys, t, &"\0".repeat(56));
    let m = sys.process_mut(t).unwrap();
    m.mem.write_u32(ver + 12, 32).unwrap();
    m.mem.write_u64(ver + 16, name_buf).unwrap();
    m.mem.write_u32(ver + 24, 64).unwrap();
    m.mem.write_u64(ver + 32, desc_buf).unwrap();
    m.mem.write_u32(ver + 40, 16).unwrap();
    m.mem.write_u64(ver + 48, date_buf).unwrap();
    assert_eq!(sc(&mut sys, t, 16, &[fd as u64, 0xC038_6400, ver]), 0);
    let m = sys.process_mut(t).unwrap();
    assert_eq!(m.mem.read_u32(ver).unwrap(), 2);
    assert_eq!(m.mem.read_u32(ver + 4).unwrap(), 4);
    assert_eq!(m.mem.read_cstr(name_buf, 8).unwrap(), "LoOS");
    // DRM_IOCTL_GET_CAP: TIMESTAMP_MONOTONIC (6) -> 1.
    let cap = put(&mut sys, t, &"\0".repeat(16));
    sys.process_mut(t).unwrap().mem.write_u64(cap, 6).unwrap();
    assert_eq!(sc(&mut sys, t, 16, &[fd as u64, 0xC010_640C, cap]), 0);
    assert_eq!(sys.process_mut(t).unwrap().mem.read_u64(cap + 8).unwrap(), 1);
    // DRM_IOCTL_GET_MAGIC -> 1; an unimplemented GEM ioctl -> ENODEV.
    let magic = put(&mut sys, t, &"\0".repeat(4));
    assert_eq!(sc(&mut sys, t, 16, &[fd as u64, 0x8004_6407, magic]), 0);
    assert_eq!(sys.process_mut(t).unwrap().mem.read_u32(magic).unwrap(), 1);
    assert_eq!(sc(&mut sys, t, 16, &[fd as u64, 0xC008_640A, magic]), -19);
    // Listing /dev/dri shows the synthesized nodes.
    let dd = put(&mut sys, t, "/dev/dri");
    let dfd = sc(&mut sys, t, 257, &[(-100i64) as u64, dd, 0]);
    assert!(dfd >= 3, "open /dev/dri -> {dfd}");
    let ents = put(&mut sys, t, &"\0".repeat(4096));
    let n = sc(&mut sys, t, 217, &[dfd as u64, ents, 4096]);
    assert!(n > 0, "getdents /dev/dri -> {n}");
    let raw = sys.process_mut(t).unwrap().mem.read_vec(ents, n as usize).unwrap();
    assert!(raw.windows(5).any(|w| w == b"card0"), "card0 listed");
    assert!(raw.windows(10).any(|w| w == b"renderD128"), "renderD128 listed");
}

#[test]
fn stack_grows_down_on_demand() {
    let mut sys = new_sys();
    let pid = spawn_nop(&mut sys);
    let sp = sys.thread(pid).unwrap().regs.rsp;
    let m = &mut sys.process_mut(pid).unwrap().mem;
    assert!(m.write_u64(sp - 1024 * 1024, 7).is_ok());
    assert_eq!(m.read_u64(sp - 1024 * 1024).unwrap(), 7);
    assert!(m.write_u64(sp - (9 << 20), 7).is_err(), "beyond RLIMIT_STACK");
}

#[test]
fn l6_linux_app_opens_loos_window_via_bridge() {
    use loos_win32k::*;
    let k = Rc::new(RefCell::new(Win32k::new(640, 480)));
    let mut sys = new_sys();
    sys.set_bridge(Box::new(Win32Bridge::new(k.clone())));
    let pid = spawn_nop(&mut sys);
    let b = |f: u32| BRIDGE_BASE + f as u64;
    assert_eq!(sc(&mut sys, pid, b(LW_VERSION), &[]), 0x0A00_0001);
    let title = put(&mut sys, pid, "Linux GUI");
    let h = sc(&mut sys, pid, b(LW_CREATE_WINDOW), &[title, 30, 30, 240, 160, (WS_OVERLAPPEDWINDOW) as u64]);
    assert!(h > 0, "{h}");
    let h = h as u64;
    assert_eq!(sc(&mut sys, pid, b(LW_SHOW), &[h, 5]), 0);
    assert_eq!(sc(&mut sys, pid, b(LW_FILL_RECT), &[h, 10, 10, 60, 40, rgb(0, 200, 0) as u64]), 0);
    let txt = put(&mut sys, pid, "Hello from Linux");
    assert_eq!(sc(&mut sys, pid, b(LW_TEXT), &[h, 10, 50, txt, 0]), 0);
    assert_eq!(sc(&mut sys, pid, b(LW_LINE), &[h, 0, 0, 50, 50, rgb(255, 0, 0) as u64]), 0);
    // paint event reported, background untouched afterwards
    let ev = put(&mut sys, pid, &"\0".repeat(32));
    assert_eq!(sc(&mut sys, pid, b(LW_NEXT_EVENT), &[h, ev]), 1);
    assert_eq!(sys.process_mut(pid).unwrap().mem.read_u32(ev + 4).unwrap(), WM_PAINT);
    {
        let kk = k.borrow();
        let (px, w, _) = kk.window_pixels(h as u32).unwrap();
        // the app drew before the first paint was serviced; erase happened inside begin_paint -> drawing wiped?
        let _ = (px, w);
    }
    assert_eq!(sc(&mut sys, pid, b(LW_FILL_RECT), &[h, 10, 10, 60, 40, rgb(0, 200, 0) as u64]), 0);
    {
        let mut kk = k.borrow_mut();
        let (px, w, _) = kk.window_pixels(h as u32).unwrap();
        assert_eq!(px[(20 * w + 20) as usize], 0xFF00C800);
        let mut fb = vec![0u32; 640 * 480];
        kk.compose(&mut fb);
        assert_eq!(fb[(30 + 2 + 24 + 20) * 640 + 30 + 2 + 20], 0xFF00C800, "visible on the desktop");
        // user clicks the close button
        let cb = kk.close_button(h as u32);
        kk.inject_mouse_move(cb.left + 4, cb.top + 4);
        kk.inject_mouse_button(0, true);
        kk.inject_mouse_button(0, false);
    }
    // app polls events: SYSCOMMAND -> (default proc destroys) -> then quit (-1)
    let mut got_quit = false;
    for _ in 0..8 {
        let r = sc(&mut sys, pid, b(LW_NEXT_EVENT), &[0, ev]);
        if r == -1 {
            got_quit = true;
            break;
        }
    }
    assert!(got_quit);
    assert!(!k.borrow().is_window(h as u32));
}

#[test]
fn syscall_names_for_trace() {
    assert_eq!(syscall_name(1), "write");
    assert_eq!(syscall_name(BRIDGE_BASE + 2), "looswin");
}

#[test]
fn fs_resolve_symlinks_and_loops() {
    let mut fs = loos_lin::fs::MemFs::new();
    fs.add_dir("/usr/lib");
    fs.add_symlink("/lib", "usr/lib");
    fs.add_file("/usr/lib/x.so", b"x", 0o644);
    fs.add_symlink("/loop", "/loop");
    assert_eq!(loos_lin::fs::resolve(&mut fs, "/", "/lib/x.so", true).unwrap(), "/usr/lib/x.so");
    assert_eq!(loos_lin::fs::resolve(&mut fs, "/", "/lib", false).unwrap(), "/lib");
    assert_eq!(loos_lin::fs::resolve(&mut fs, "/usr", "../lib/./x.so", true).unwrap(), "/usr/lib/x.so");
    assert_eq!(loos_lin::fs::resolve(&mut fs, "/", "/loop", true).unwrap_err(), ELOOP);
    assert_eq!(fs.lstat("/nope").unwrap_err(), ENOENT);
}

#[test]
fn map_shared_survives_fork_and_vfork_shares_memory() {
    let mut sys = new_sys();
    let pid = spawn_nop(&mut sys);
    let shared = sc(&mut sys, pid, 9, &[0, 0x1000, 3, 0x21, u64::MAX, 0]) as u64; // MAP_SHARED|ANON
    let private = sc(&mut sys, pid, 9, &[0, 0x1000, 3, 0x22, u64::MAX, 0]) as u64;
    let child = sc(&mut sys, pid, 57, &[]) as u32;
    sys.process_mut(child).unwrap().mem.write_u64(shared, 0xAA).unwrap();
    sys.process_mut(child).unwrap().mem.write_u64(private, 0xBB).unwrap();
    assert_eq!(sys.process_mut(pid).unwrap().mem.read_u64(shared).unwrap(), 0xAA, "shared visible to parent");
    assert_eq!(sys.process_mut(pid).unwrap().mem.read_u64(private).unwrap(), 0, "private is copy-on-fork");
    // vfork-style CLONE_VM|CLONE_VFORK: child writes (e.g. posix_spawn error slot) are seen by the parent
    assert_eq!(sys.syscall(pid, 56, [0x100 | 0x4000 | 17, 0, 0, 0, 0, 0]), Sys::Blocked, "vfork parent waits for exec/exit");
    let v = *sys.thread_ids().iter().max().unwrap();
    sys.process_mut(v).unwrap().mem.write_u64(private, 0xCC).unwrap();
    assert_eq!(sys.process_mut(pid).unwrap().mem.read_u64(private).unwrap(), 0xCC);
    // child exec gives it a fresh image; parent memory untouched
    let path = put(&mut sys, v, "/bin/nop");
    let argv = put(&mut sys, v, &"\0".repeat(8));
    assert_eq!(sys.syscall(v, 59, [path, argv, 0, 0, 0, 0]), Sys::Exec);
    sys.advance(1);
    let t = sys.thread(pid).unwrap();
    assert_eq!((t.state.clone(), t.regs.rax), (loos_lin::sys::TState::Runnable, v as u64), "exec releases the parent with the child pid");
    assert_eq!(sys.process_mut(pid).unwrap().mem.read_u64(private).unwrap(), 0xCC);
    // after the vfork child exec'd, the parent's memory is private again: a later fork child gets a
    // copy-on-write snapshot, so parent writes after the fork stay invisible to it
    let f2 = sc(&mut sys, pid, 57, &[]) as u32;
    sys.process_mut(pid).unwrap().mem.write_u64(private, 0xEE).unwrap();
    assert_eq!(sys.process_mut(f2).unwrap().mem.read_u64(private).unwrap(), 0xCC, "fork after vfork is a snapshot");
    // partial munmap of a shared region keeps both halves coherent
    assert_eq!(sc(&mut sys, pid, 11, &[shared, 0x1000]), 0);
}

fn sockaddr_in(port: u16) -> Vec<u8> {
    let mut b = vec![0u8; 16];
    b[0] = 2;
    b[2..4].copy_from_slice(&port.to_be_bytes());
    b[4..8].copy_from_slice(&[127, 0, 0, 1]);
    b
}

#[test]
fn loopback_stream_sockets_connect_accept_echo_and_unix_pair() {
    let mut sys = new_sys();
    let srv = spawn_nop(&mut sys);
    let cli = spawn_nop(&mut sys);
    let sa_s = put_bytes(&mut sys, srv, &sockaddr_in(8080));
    let sa_c = put_bytes(&mut sys, cli, &sockaddr_in(8080));
    let ls = sc(&mut sys, srv, 41, &[2, 1, 0]) as u64;
    assert_eq!(sc(&mut sys, srv, 49, &[ls, sa_s, 16]), 0);
    assert_eq!(sc(&mut sys, srv, 50, &[ls, 8]), 0);
    // second bind to same port fails
    let ls2 = sc(&mut sys, srv, 41, &[2, 1, 0]) as u64;
    assert_eq!(sc(&mut sys, srv, 49, &[ls2, sa_s, 16]), -98);
    // accept blocks until a client connects
    assert_eq!(sys.syscall(srv, 43, [ls, 0, 0, 0, 0, 0]), Sys::Blocked);
    let c = sc(&mut sys, cli, 41, &[2, 1, 0]) as u64;
    assert_eq!(sc(&mut sys, cli, 42, &[c, sa_c, 16]), 0);
    let conn = sys.thread(srv).unwrap().regs.rax as i64;
    assert!(conn >= 3, "accept woke with fd {conn}");
    let m = put(&mut sys, cli, "hello");
    assert_eq!(sc(&mut sys, cli, 44, &[c, m, 5, 0, 0, 0]), 5);
    let buf = put(&mut sys, srv, &"\0".repeat(16));
    assert_eq!(sc(&mut sys, srv, 0, &[conn as u64, buf, 16]), 5);
    assert_eq!(sc(&mut sys, srv, 1, &[conn as u64, buf, 5]), 5, "echo");
    let rb = put(&mut sys, cli, &"\0".repeat(16));
    assert_eq!(sc(&mut sys, cli, 0, &[c, rb, 16]), 5);
    // blocked reader wakes on data; close -> EOF
    assert_eq!(sys.syscall(cli, 0, [c, rb, 16, 0, 0, 0]), Sys::Blocked);
    sc(&mut sys, srv, 1, &[conn as u64, buf, 3]);
    assert_eq!(sys.thread(cli).unwrap().regs.rax, 3);
    assert_eq!(sc(&mut sys, srv, 3, &[conn as u64]), 0);
    assert_eq!(sc(&mut sys, cli, 0, &[c, rb, 16]), 0, "EOF after peer close");
    assert_eq!(sc(&mut sys, cli, 1, &[c, rb, 1]), -EPIPE);
    // refused / non-loopback / datagram
    let sa_x = put_bytes(&mut sys, cli, &sockaddr_in(9));
    let c2 = sc(&mut sys, cli, 41, &[2, 1, 0]) as u64;
    assert_eq!(sc(&mut sys, cli, 42, &[c2, sa_x, 16]), -111);
    // datagrams work on loopback without a network card
    let (u1, u2) = (sc(&mut sys, cli, 41, &[2, 2, 0]) as u64, sc(&mut sys, cli, 41, &[2, 2, 0]) as u64);
    let sa_u = put_bytes(&mut sys, cli, &sockaddr_in(4242));
    assert_eq!(sc(&mut sys, cli, 49, &[u1, sa_u, 16]), 0);
    let ping = put(&mut sys, cli, "ping");
    assert_eq!(sc(&mut sys, cli, 44, &[u2, ping, 4, 0, sa_u, 16]), 4);
    assert_eq!(sc(&mut sys, cli, 45, &[u1, rb, 16, 0, 0, 0]), 4);
    // socketpair
    let fds = put(&mut sys, cli, &"\0".repeat(8));
    assert_eq!(sc(&mut sys, cli, 53, &[1, 1, 0, fds]), 0);
    let (a, b) = {
        let m = &mut sys.process_mut(cli).unwrap().mem;
        (m.read_u32(fds).unwrap() as u64, m.read_u32(fds + 4).unwrap() as u64)
    };
    let d = put(&mut sys, cli, "xy");
    assert_eq!(sc(&mut sys, cli, 1, &[a, d, 2]), 2);
    assert_eq!(sc(&mut sys, cli, 0, &[b, rb, 16]), 2);
}

#[test]
fn tar_initrd_populates_rootfs_and_runs() {
    // build a ustar archive in memory: /bin dir, /bin/echo (ELF), /bin/sh -> echo symlink
    fn hdr(name: &str, size: usize, ty: u8, mode: u32, link: &str) -> Vec<u8> {
        let mut h = vec![0u8; 512];
        h[..name.len()].copy_from_slice(name.as_bytes());
        h[100..107].copy_from_slice(format!("{mode:07o}").as_bytes());
        h[124..135].copy_from_slice(format!("{size:011o}").as_bytes());
        h[156] = ty;
        h[157..157 + link.len()].copy_from_slice(link.as_bytes());
        h
    }
    let elf = elf_exec(&echo_program("from initrd\n", 0), 0);
    let mut tar = hdr("bin/", 0, b'5', 0o755, "");
    tar.extend(hdr("bin/echo", elf.len(), b'0', 0o755, ""));
    tar.extend(&elf);
    tar.extend(vec![0u8; (512 - elf.len() % 512) % 512]);
    tar.extend(hdr("bin/sh", 0, b'2', 0o777, "echo"));
    tar.extend(vec![0u8; 1024]);
    let mut sys = new_sys();
    assert_eq!(sys.fs.load_tar(&tar), 3);
    let pid = sys.spawn("/bin/sh", &[sh("sh")], &[]).unwrap();
    assert_eq!(run(&mut sys, pid), Sys::ProcessExit(0));
    assert_eq!(sys.console_take(), b"from initrd\n");
}

#[test]
fn file_backed_map_shared_writes_back_on_msync_munmap_and_exit() {
    let mut sys = new_sys();
    sys.fs.add_file("/tmp/data.bin", &[b'a'; 8192], 0o644);
    let pid = spawn_nop(&mut sys);
    let path = put(&mut sys, pid, "/tmp/data.bin");
    let fd = sc(&mut sys, pid, 257, &[(-100i64) as u64, path, 2]) as u64; // O_RDWR
    let m = sc(&mut sys, pid, 9, &[0, 8192, 3, 1, fd, 0]) as u64; // MAP_SHARED
    sys.process_mut(pid).unwrap().mem.write(m + 10, b"XY").unwrap();
    assert_eq!(&sys.fs.file("/tmp/data.bin").unwrap()[10..12], b"aa", "not yet written back");
    assert_eq!(sc(&mut sys, pid, 26, &[m, 8192, 4]), 0); // msync
    assert_eq!(&sys.fs.file("/tmp/data.bin").unwrap()[10..12], b"XY");
    sys.process_mut(pid).unwrap().mem.write(m + 4096, b"Z").unwrap();
    assert_eq!(sc(&mut sys, pid, 11, &[m + 4096, 4096]), 0); // munmap flushes the unmapped part
    assert_eq!(sys.fs.file("/tmp/data.bin").unwrap()[4096], b'Z');
    sys.process_mut(pid).unwrap().mem.write(m + 20, b"Q").unwrap();
    assert_eq!(sys.syscall(pid, 231, [0; 6]), Sys::ProcessExit(0)); // exit flushes the rest
    assert_eq!(sys.fs.file("/tmp/data.bin").unwrap()[20], b'Q');
    assert_eq!(sys.fs.file("/tmp/data.bin").unwrap().len(), 8192, "file never grows");
}

#[test]
fn fault_signal_frame_carries_fault_info_and_fpu_state() {
    let mut sys = new_sys();
    let pid = spawn_nop(&mut sys);
    let act = put(&mut sys, pid, &"\0".repeat(32));
    {
        let m = &mut sys.process_mut(pid).unwrap().mem;
        m.write_u64(act, 0x400100).unwrap();
        m.write_u64(act + 8, 0x0400_0000).unwrap(); // SA_RESTORER
        m.write_u64(act + 16, 0x400200).unwrap();
    }
    assert_eq!(sc(&mut sys, pid, 13, &[11, act, 0, 8]), 0);
    // The program had changed its FPU state (MXCSR rounding toward zero) before faulting.
    sys.thread_mut(pid).unwrap().fx[24..28].copy_from_slice(&0x7f80u32.to_le_bytes());
    sys.fault(pid, 14, 4, 0xdead_0000); // user-mode read of an unmapped page
    assert_eq!(sys.deliver_signal(pid), Delivery::Handler(11));
    let t = sys.thread(pid).unwrap().clone();
    assert_eq!(&t.fx[24..28], &0x1f80u32.to_le_bytes(), "handler runs with a clean FPU state");
    let m = &mut sys.process_mut(pid).unwrap().mem;
    let (info, mc) = (t.regs.rsi, t.regs.rdx + 40);
    assert_eq!(m.read_u32(info + 8).unwrap(), 1, "SEGV_MAPERR");
    assert_eq!(m.read_u64(info + 16).unwrap(), 0xdead_0000, "si_addr");
    assert_eq!((m.read_u64(mc + 20 * 8).unwrap(), m.read_u64(mc + 22 * 8).unwrap()), (14, 0xdead_0000), "trapno, cr2");
    let fpregs = m.read_u64(mc + 23 * 8).unwrap();
    assert!(fpregs != 0 && fpregs % 16 == 0, "uc_mcontext.fpregs points at an aligned FXSAVE image");
    assert_eq!(m.read_u32(fpregs + 24).unwrap(), 0x7f80);
    // sigreturn brings the interrupted FPU state back
    sys.thread_mut(pid).unwrap().regs.rsp += 8;
    assert_eq!(sys.syscall(pid, 15, [0; 6]), Sys::Restored);
    assert_eq!(&sys.thread(pid).unwrap().fx[24..28], &0x7f80u32.to_le_bytes());
}

#[test]
fn unlinked_file_lives_until_its_last_descriptor_closes() {
    let mut sys = new_sys();
    let pid = spawn_nop(&mut sys);
    sys.fs.mkdir("/dev/shm", 0o777).ok();
    let path = put(&mut sys, pid, "/dev/shm/org.mozilla.ipc.1");
    let fd = sc(&mut sys, pid, 257, &[(-100i64) as u64, path, 0o2 | 0o100 | 0o200, 0o600]) as u64; // O_RDWR|O_CREAT|O_EXCL
    let fd2 = sc(&mut sys, pid, 257, &[(-100i64) as u64, path, 0, 0]) as u64;
    assert_eq!(sc(&mut sys, pid, 87, &[path]), 0, "unlink");
    assert_eq!(sc(&mut sys, pid, 257, &[(-100i64) as u64, path, 0, 0]), -ENOENT, "the name is gone");
    assert_eq!(sc(&mut sys, pid, 285, &[fd, 0, 0, 8]), 0, "fallocate through the open fd");
    let buf = put(&mut sys, pid, "shared!");
    assert_eq!(sc(&mut sys, pid, 1, &[fd, buf, 7]), 7);
    let out = put(&mut sys, pid, "........");
    assert_eq!(sc(&mut sys, pid, 0, &[fd2, out, 7]), 7, "the other descriptor sees the same file");
    assert_eq!(sys.process_mut(pid).unwrap().mem.read_vec(out, 7).unwrap(), b"shared!");
    sc(&mut sys, pid, 3, &[fd]);
    let map = sc(&mut sys, pid, 9, &[0, 8, 1, 1, fd2, 0]);
    assert!(map > 0, "still mappable through the other descriptor");
    sc(&mut sys, pid, 3, &[fd2]);
    assert_eq!(sys.fs.list("/.loos-unlinked").unwrap().len(), 1, "a mapping keeps it too");
    sc(&mut sys, pid, 11, &[map as u64, 8]);
    let left: Vec<_> = sys.fs.list("/.loos-unlinked").map(|v| v.len()).into_iter().collect();
    assert_eq!(left, vec![0], "storage freed with the last descriptor");
}

#[test]
fn seqpacket_socketpair_keeps_message_boundaries() {
    let mut sys = new_sys();
    let pid = spawn_nop(&mut sys);
    let sv = put(&mut sys, pid, "........");
    assert_eq!(sc(&mut sys, pid, 53, &[1, 5 | 0o2000000, 0, sv]), 0, "socketpair(AF_UNIX, SOCK_SEQPACKET|SOCK_CLOEXEC)");
    let (a, b) = {
        let m = &mut sys.process_mut(pid).unwrap().mem;
        (m.read_u32(sv).unwrap() as u64, m.read_u32(sv + 4).unwrap() as u64)
    };
    let one = put(&mut sys, pid, "first");
    let two = put(&mut sys, pid, "second!");
    assert_eq!(sc(&mut sys, pid, 1, &[a, one, 5]), 5);
    assert_eq!(sc(&mut sys, pid, 1, &[a, two, 7]), 7);
    let out = put(&mut sys, pid, &".".repeat(32));
    assert_eq!(sc(&mut sys, pid, 0, &[b, out, 32]), 5, "one message per read");
    assert_eq!(sc(&mut sys, pid, 0, &[b, out, 3]), 3, "a short buffer truncates the message");
    assert_eq!(sys.process_mut(pid).unwrap().mem.read_vec(out, 3).unwrap(), b"sec");
    assert_eq!(sc_nonblock_empty(&mut sys, pid, b), -EAGAIN, "the truncated rest is gone");
}

fn sc_nonblock_empty(sys: &mut LinSystem<loos_lin::fs::MemFs>, pid: u32, fd: u64) -> i64 {
    // MSG_DONTWAIT recv on an empty socket reports EAGAIN instead of blocking
    let buf = put(sys, pid, "....");
    sc(sys, pid, 45, &[fd, buf, 4, 0x40, 0, 0])
}

#[test]
fn sendmsg_and_recvmsg_use_every_iovec() {
    let mut sys = new_sys();
    let pid = spawn_nop(&mut sys);
    let sv = put(&mut sys, pid, "........");
    assert_eq!(sc(&mut sys, pid, 53, &[1, 1, 0, sv]), 0);
    let (a, b) = {
        let m = &mut sys.process_mut(pid).unwrap().mem;
        (m.read_u32(sv).unwrap() as u64, m.read_u32(sv + 4).unwrap() as u64)
    };
    // msghdr { name, namelen, iov, iovlen, control, controllen, flags } with two iovecs
    let (h1, h2) = (put(&mut sys, pid, "HEAD"), put(&mut sys, pid, "payload"));
    let iov = put(&mut sys, pid, &"\0".repeat(32));
    let msg = put(&mut sys, pid, &"\0".repeat(56));
    {
        let m = &mut sys.process_mut(pid).unwrap().mem;
        for (k, v) in [h1, 4, h2, 7].iter().enumerate() {
            m.write_u64(iov + k as u64 * 8, *v).unwrap();
        }
        m.write_u64(msg + 16, iov).unwrap();
        m.write_u64(msg + 24, 2).unwrap();
    }
    assert_eq!(sc(&mut sys, pid, 46, &[a, msg, 0]), 11, "both buffers are sent");
    let (r1, r2) = (put(&mut sys, pid, "...."), put(&mut sys, pid, "......."));
    {
        let m = &mut sys.process_mut(pid).unwrap().mem;
        for (k, v) in [r1, 4, r2, 7].iter().enumerate() {
            m.write_u64(iov + k as u64 * 8, *v).unwrap();
        }
    }
    assert_eq!(sc(&mut sys, pid, 47, &[b, msg, 0]), 11);
    let m = &mut sys.process_mut(pid).unwrap().mem;
    assert_eq!((m.read_vec(r1, 4).unwrap(), m.read_vec(r2, 7).unwrap()), (b"HEAD".to_vec(), b"payload".to_vec()), "scattered back in order");
}

#[test]
fn passed_fds_arrive_with_the_bytes_they_were_sent_with() {
    let mut sys = new_sys();
    let pid = spawn_nop(&mut sys);
    let sv = put(&mut sys, pid, "........");
    assert_eq!(sc(&mut sys, pid, 53, &[1, 1, 0, sv]), 0);
    let (a, b) = {
        let m = &mut sys.process_mut(pid).unwrap().mem;
        (m.read_u32(sv).unwrap() as u64, m.read_u32(sv + 4).unwrap() as u64)
    };
    let msg = put(&mut sys, pid, &"\0".repeat(56));
    let iov = put(&mut sys, pid, &"\0".repeat(16));
    let ctl = put(&mut sys, pid, &"\0".repeat(24));
    let send = |sys: &mut LinSystem<loos_lin::fs::MemFs>, text: &str, fd: Option<u64>| {
        let data = put(sys, pid, text);
        let m = &mut sys.process_mut(pid).unwrap().mem;
        m.write_u64(iov, data).unwrap();
        m.write_u64(iov + 8, text.len() as u64).unwrap();
        m.write_u64(msg + 16, iov).unwrap();
        m.write_u64(msg + 24, 1).unwrap();
        match fd {
            Some(fd) => {
                m.write_u64(ctl, 20).unwrap(); // cmsg_len
                m.write_u32(ctl + 8, 1).unwrap(); // SOL_SOCKET
                m.write_u32(ctl + 12, 1).unwrap(); // SCM_RIGHTS
                m.write_u32(ctl + 16, fd as u32).unwrap();
                m.write_u64(msg + 32, ctl).unwrap();
                m.write_u64(msg + 40, 24).unwrap();
            }
            None => {
                m.write_u64(msg + 32, 0).unwrap();
                m.write_u64(msg + 40, 0).unwrap();
            }
        }
        sc(sys, pid, 46, &[a, msg, 0])
    };
    assert_eq!(send(&mut sys, "plain", None), 5);
    assert_eq!(send(&mut sys, "withfd", Some(1)), 6);
    let buf = put(&mut sys, pid, &".".repeat(64));
    let recv = |sys: &mut LinSystem<loos_lin::fs::MemFs>| {
        let m = &mut sys.process_mut(pid).unwrap().mem;
        m.write_u64(iov, buf).unwrap();
        m.write_u64(iov + 8, 64).unwrap();
        m.write_u64(msg + 32, ctl).unwrap();
        m.write_u64(msg + 40, 24).unwrap();
        let n = sc(sys, pid, 47, &[b, msg, 0]);
        let m = &mut sys.process_mut(pid).unwrap().mem;
        (n, m.read_u64(msg + 40).unwrap())
    };
    assert_eq!(recv(&mut sys), (5, 0), "stops before the fd-carrying message; no control data");
    let (n, clen) = recv(&mut sys);
    assert_eq!((n, clen), (6, 24), "the fd comes with its own bytes");
}

#[test]
fn sealed_or_read_only_shared_memory_cannot_be_mapped_writable() {
    let mut sys = new_sys();
    let pid = spawn_nop(&mut sys);
    let name = put(&mut sys, pid, "shm");
    let fd = sc(&mut sys, pid, 319, &[name, 1 | 2]) as u64; // MFD_CLOEXEC | MFD_ALLOW_SEALING
    assert_eq!(sc(&mut sys, pid, 77, &[fd, 4096]), 0);
    assert!(sc(&mut sys, pid, 9, &[0, 4096, 3, 1, fd, 0]) > 0, "writable shared map of an unsealed memfd");
    assert_eq!(sc(&mut sys, pid, 72, &[fd, 1033, 8 | 2 | 4]), 0, "F_ADD_SEALS write|shrink|grow");
    assert_eq!(sc(&mut sys, pid, 72, &[fd, 1034]), 8 | 2 | 4);
    assert_eq!(sc(&mut sys, pid, 9, &[0, 4096, 3, 1, fd, 0]), -EPERM, "write-sealed: no writable mapping");
    assert!(sc(&mut sys, pid, 9, &[0, 4096, 1, 1, fd, 0]) > 0, "read-only mapping still fine");
    let buf = put(&mut sys, pid, "x");
    assert_eq!(sc(&mut sys, pid, 1, &[fd, buf, 1]), -EPERM, "write() refused too");
    assert_eq!(sc(&mut sys, pid, 77, &[fd, 0]), -EPERM, "shrink refused");
    // a read-only descriptor of an ordinary file cannot back a writable shared mapping
    sys.fs.add_file("/tmp/ro", &[0; 4096], 0o644);
    let path = put(&mut sys, pid, "/tmp/ro");
    let ro = sc(&mut sys, pid, 257, &[(-100i64) as u64, path, 0, 0]) as u64;
    assert_eq!(sc(&mut sys, pid, 9, &[0, 4096, 3, 1, ro, 0]), -EACCES);
    assert_eq!(sc(&mut sys, pid, 72, &[ro, 1034]), -EINVAL, "only memfds have seals");
}

#[test]
fn proc_self_fd_reopens_the_same_file_read_only() {
    let mut sys = new_sys();
    let pid = spawn_nop(&mut sys);
    let name = put(&mut sys, pid, "shm");
    let fd = sc(&mut sys, pid, 319, &[name, 0]) as u64;
    let data = put(&mut sys, pid, "frozen");
    assert_eq!(sc(&mut sys, pid, 1, &[fd, data, 6]), 6);
    let link = put(&mut sys, pid, &format!("/proc/self/fd/{fd}"));
    let ro = sc(&mut sys, pid, 257, &[(-100i64) as u64, link, 0, 0]) as u64; // O_RDONLY
    assert!(ro as i64 > 0);
    assert_eq!(sc(&mut sys, pid, 72, &[ro, 3]) & 3, 0, "the new descriptor is read-only");
    assert_eq!(sc(&mut sys, pid, 9, &[0, 4096, 3, 1, ro, 0]), -EACCES, "so it cannot be mapped writable");
    let out = put(&mut sys, pid, "......");
    assert_eq!(sc(&mut sys, pid, 17, &[ro, out, 6, 0]), 6, "pread sees the same bytes");
    assert_eq!(sys.process_mut(pid).unwrap().mem.read_vec(out, 6).unwrap(), b"frozen");
    let buf = put(&mut sys, pid, &".".repeat(64));
    let n = sc(&mut sys, pid, 89, &[link, buf, 64]);
    assert!(n > 0 && sys.process_mut(pid).unwrap().mem.read_vec(buf, n as usize).unwrap().starts_with(b"/tmp/.loos-memfd"), "readlink names the file");
}

#[test]
fn timerfd_expires_on_the_clock_and_wakes_its_reader() {
    let mut sys = new_sys();
    let pid = spawn_nop(&mut sys);
    let fd = sc(&mut sys, pid, 283, &[1, 0o4000]) as u64; // CLOCK_MONOTONIC, TFD_NONBLOCK
    // it_interval = 10 ms, it_value = 50 ms
    let spec = put(&mut sys, pid, &"\0".repeat(32));
    {
        let m = &mut sys.process_mut(pid).unwrap().mem;
        m.write_u64(spec + 8, 10_000_000).unwrap();
        m.write_u64(spec + 24, 50_000_000).unwrap();
    }
    assert_eq!(sc(&mut sys, pid, 286, &[fd, 0, spec, 0]), 0);
    let buf = put(&mut sys, pid, "........");
    assert_eq!(sc(&mut sys, pid, 0, &[fd, buf, 8]), -EAGAIN, "not yet expired");
    sys.advance(75_000_000); // 25 ms past the first expiry: 1 + 2 periodic expirations
    assert_eq!(sc(&mut sys, pid, 0, &[fd, buf, 8]), 8);
    assert_eq!(sys.process_mut(pid).unwrap().mem.read_u64(buf).unwrap(), 3);
    // a blocking read sleeps until the next expiry and then returns its count
    assert_eq!(sc(&mut sys, pid, 72, &[fd, 4, 0]), 0, "clear O_NONBLOCK");
    assert_eq!(sys.syscall(pid, 0, [fd, buf, 8, 0, 0, 0]), Sys::Blocked);
    assert!(sys.next_deadline().is_some(), "the expiry is a deadline the scheduler waits for");
    sys.advance(10_000_000);
    let t = sys.thread(pid).unwrap();
    assert_eq!((t.state.clone(), t.regs.rax), (TState::Runnable, 8));
    assert_eq!(sys.process_mut(pid).unwrap().mem.read_u64(buf).unwrap(), 1);
}

#[test]
fn edge_triggered_epoll_reports_changes_not_levels() {
    let mut sys = new_sys();
    let pid = spawn_nop(&mut sys);
    let sv = put(&mut sys, pid, "........");
    assert_eq!(sc(&mut sys, pid, 53, &[1, 1, 0, sv]), 0);
    let (a, b) = {
        let m = &mut sys.process_mut(pid).unwrap().mem;
        (m.read_u32(sv).unwrap() as u64, m.read_u32(sv + 4).unwrap() as u64)
    };
    let ep = sc(&mut sys, pid, 291, &[0]) as u64;
    let ev = put(&mut sys, pid, &"\0".repeat(12));
    sys.process_mut(pid).unwrap().mem.write_u32(ev, 0x1 | 0x4 | (1 << 31)).unwrap(); // EPOLLIN|EPOLLOUT|EPOLLET
    assert_eq!(sc(&mut sys, pid, 233, &[ep, 1, b, ev]), 0);
    let out = put(&mut sys, pid, &"\0".repeat(48));
    assert_eq!(sc(&mut sys, pid, 232, &[ep, out, 4, 0]), 1, "first report: writable");
    assert_eq!(sc(&mut sys, pid, 232, &[ep, out, 4, 0]), 0, "still writable, but nothing new: no busy loop");
    let data = put(&mut sys, pid, "hi");
    assert_eq!(sc(&mut sys, pid, 1, &[a, data, 2]), 2);
    assert_eq!(sc(&mut sys, pid, 232, &[ep, out, 4, 0]), 1, "data arrived: reported again");
    assert_ne!(sys.process_mut(pid).unwrap().mem.read_u32(out).unwrap() & 1, 0, "with EPOLLIN");
    assert_eq!(sc(&mut sys, pid, 232, &[ep, out, 4, 0]), 0);
}

#[test]
fn mremap_keeps_a_shared_mapping_shared() {
    // A Wayland client (Firefox) grows its memfd pool with mremap; the compositor reads the same
    // pages through a second mapping. Growing in place or moving must not detach either side.
    let mut sys = new_sys();
    let pid = spawn_nop(&mut sys);
    let name = put(&mut sys, pid, "pool");
    let fd = sc(&mut sys, pid, 319, &[name, 1]) as u64;
    assert_eq!(sc(&mut sys, pid, 77, &[fd, 3 * 4096]), 0);
    let a = sc(&mut sys, pid, 9, &[0, 4096, 3, 1, fd, 0]) as u64; // client mapping
    let b = sc(&mut sys, pid, 9, &[0, 3 * 4096, 1, 1, fd, 0]) as u64; // "compositor" mapping
    // grow (b sits right below a in the mmap area, so a cannot grow in place): must move
    let moved = sc(&mut sys, pid, 25, &[a, 4096, 3 * 4096, 1]) as u64; // MREMAP_MAYMOVE
    assert!(moved > 0 && moved % 4096 == 0, "mremap result {moved:#x}");
    sys.process_mut(pid).unwrap().mem.write(moved + 10, b"new").unwrap();
    sys.process_mut(pid).unwrap().mem.write(moved + 2 * 4096, b"tail").unwrap();
    let mut got = [0u8; 4];
    sys.process_mut(pid).unwrap().mem.read(b + 10, &mut got[..3]).unwrap();
    assert_eq!(&got[..3], b"new", "write through the moved mapping is visible to the other mapping");
    sys.process_mut(pid).unwrap().mem.read(b + 2 * 4096, &mut got).unwrap();
    assert_eq!(&got, b"tail", "the grown tail aliases the file too");
    // in-place growth (top of a fresh mapping with room above is not guaranteed; shrink then regrow)
    assert_eq!(sc(&mut sys, pid, 25, &[moved, 3 * 4096, 4096, 0]) as u64, moved);
    let again = sc(&mut sys, pid, 25, &[moved, 4096, 2 * 4096, 0]) as u64;
    assert_eq!(again, moved, "regrow in place");
    sys.process_mut(pid).unwrap().mem.write(moved + 4096 + 5, b"z").unwrap();
    sys.process_mut(pid).unwrap().mem.read(b + 4096 + 5, &mut got[..1]).unwrap();
    assert_eq!(got[0], b'z');
}

#[test]
fn shared_futex_wakes_across_processes() {
    // A process-shared semaphore lives in MAP_SHARED memory: a waiter in one process is woken by a
    // FUTEX_WAKE (no PRIVATE flag) from another process mapping the same page at another address.
    let mut sys = new_sys();
    let pid = spawn_nop(&mut sys);
    let shared = sc(&mut sys, pid, 9, &[0, 0x2000, 3, 0x21, u64::MAX, 0]) as u64; // MAP_SHARED|ANON
    let child = sc(&mut sys, pid, 57, &[]) as u32;
    // the child re-maps the page elsewhere (as an fd-passed shm segment would be); a mapping right
    // after it forces the move
    sc(&mut sys, child, 9, &[shared + 0x2000, 0x1000, 3, 0x32, u64::MAX, 0]); // MAP_FIXED|PRIVATE|ANON
    let elsewhere = sc(&mut sys, child, 25, &[shared, 0x2000, 0x3000, 1]) as u64; // mremap MAYMOVE
    assert_ne!(elsewhere, shared);
    let word = shared + 0x1004;
    assert_eq!(sys.syscall(pid, 202, [word, 0, 0, 0, 0, 0]), Sys::Blocked, "FUTEX_WAIT (shared)");
    assert_eq!(sc(&mut sys, child, 202, &[elsewhere + 0x1004, 1, 1]), 1, "FUTEX_WAKE through the other mapping");
    assert_eq!(sys.thread(pid).unwrap().state, loos_lin::sys::TState::Runnable);
    // private futexes stay per address space: the same address in another process is a different futex
    let private = sc(&mut sys, pid, 9, &[0, 0x1000, 3, 0x22, u64::MAX, 0]) as u64;
    let c2 = sc(&mut sys, pid, 57, &[]) as u32;
    assert_eq!(sys.syscall(pid, 202, [private, 128, 0, 0, 0, 0]), Sys::Blocked, "FUTEX_WAIT_PRIVATE");
    assert_eq!(sc(&mut sys, c2, 202, &[private, 129, 1]), 0, "another process cannot wake a private futex");
    assert_eq!(sc(&mut sys, pid, 202, &[private, 129, 1]), 1, "its own process can");
}

#[test]
fn static_rootfs_borrows_the_boot_image_and_copies_on_write() {
    use loos_lin::fs::MemFs;
    let mut tar = vec![0u8; 512];
    tar[..5].copy_from_slice(b"a.txt");
    tar[100..107].copy_from_slice(b"0000644");
    tar[124..135].copy_from_slice(b"00000000005");
    tar[156] = b'0';
    tar.extend(b"hello");
    tar.extend(vec![0u8; 507 + 1024]);
    let image: &'static [u8] = Box::leak(tar.into_boxed_slice());
    let mut fs = MemFs::new();
    assert_eq!(fs.load_tar_static(image), 1);
    let mut buf = [0u8; 5];
    assert_eq!(fs.read("/a.txt", 0, &mut buf), Ok(5));
    assert_eq!(&buf, b"hello");
    assert_eq!(fs.write("/a.txt", 0, b"J"), Ok(1));
    fs.read("/a.txt", 0, &mut buf).unwrap();
    assert_eq!(&buf, b"Jello", "writes land in the file");
    assert_eq!(&image[512..517], b"hello", "the boot image itself is never modified");
}

#[test]
fn memfd_rejects_unknown_flags_and_thread_names_truncate() {
    // Chromium's Mojo probes memfd_create("", ~0) and requires EINVAL before using shared-memory channels.
    let mut sys = new_sys();
    let pid = spawn_nop(&mut sys);
    let empty = put(&mut sys, pid, "");
    assert_eq!(sc(&mut sys, pid, 319, &[empty, 0xffff_ffff]), -22, "unknown memfd flags");
    assert!(sc(&mut sys, pid, 319, &[empty, 3]) >= 0, "CLOEXEC|ALLOW_SEALING");
    assert_eq!(sc(&mut sys, pid, 290, &[0, 0xffff_ffff]), -22, "unknown eventfd flags");
    assert!(sc(&mut sys, pid, 290, &[0, 0o2004000]) >= 0, "EFD_CLOEXEC|EFD_NONBLOCK");
    // PR_SET_NAME truncates to 15 bytes instead of failing
    let long = put(&mut sys, pid, "ThreadPoolForegroundWorker");
    assert_eq!(sc(&mut sys, pid, 157, &[15, long]), 0);
    let out = put(&mut sys, pid, "................");
    assert_eq!(sc(&mut sys, pid, 157, &[16, out]), 0);
    let mut b = [0u8; 16];
    sys.process_mut(pid).unwrap().mem.read(out, &mut b).unwrap();
    assert_eq!(&b, b"ThreadPoolForeg\0");
    // pthread_getschedparam: SCHED_OTHER, priority 0
    assert_eq!(sc(&mut sys, pid, 145, &[0]), 0);
    assert_eq!(sc(&mut sys, pid, 143, &[0, out]), 0);
}

#[test]
fn madvise_dontneed_zeroes_private_pages() {
    // glibc's calloc and Chromium's PartitionAlloc rely on MADV_DONTNEED giving back zero pages.
    let mut sys = new_sys();
    let pid = spawn_nop(&mut sys);
    let a = sc(&mut sys, pid, 9, &[0, 0x3000, 3, 0x22, u64::MAX, 0]) as u64; // private anon
    sys.process_mut(pid).unwrap().mem.write(a, &[7u8; 0x3000]).unwrap();
    assert_eq!(sc(&mut sys, pid, 28, &[a + 0x1000, 0x1000, 4]), 0);
    let mut b = [0u8; 0x3000];
    sys.process_mut(pid).unwrap().mem.read(a, &mut b).unwrap();
    assert!(b[..0x1000].iter().all(|&x| x == 7) && b[0x2000..].iter().all(|&x| x == 7), "neighbours kept");
    assert!(b[0x1000..0x2000].iter().all(|&x| x == 0), "advised page zeroed");
    assert_eq!(sys.process_mut(pid).unwrap().mem.take_remap().contains(&(a + 0x1000)), true, "PTE refreshed");
}

#[test]
fn syscalls_cannot_write_read_only_pages() {
    // V8 checks a page is really protected by passing it to getrlimit and requiring EFAULT.
    let mut sys = new_sys();
    let pid = spawn_nop(&mut sys);
    let a = sc(&mut sys, pid, 9, &[0, 0x1000, 3, 0x22, u64::MAX, 0]) as u64;
    assert_eq!(sc(&mut sys, pid, 302, &[0, 6, 0, a]), 0, "writable: filled in");
    assert_eq!(sc(&mut sys, pid, 10, &[a, 0x1000, 1]), 0); // PROT_READ
    assert_eq!(sc(&mut sys, pid, 302, &[0, 6, 0, a]), -14, "read-only: EFAULT");
    assert_eq!(sc(&mut sys, pid, 10, &[a, 0x1000, 0]), 0); // PROT_NONE
    assert_eq!(sc(&mut sys, pid, 1, &[1, a, 8]), -14, "PROT_NONE is not readable either");
}

#[test]
fn sa_resethand_handler_runs_once_then_the_default_applies() {
    // Node's signal-exit handler resets stdio and re-raises the signal, relying on SA_RESETHAND.
    let mut sys = new_sys();
    let pid = spawn_nop(&mut sys);
    let act = put(&mut sys, pid, &"\0".repeat(32));
    {
        let m = &mut sys.process_mut(pid).unwrap().mem;
        m.write_u64(act, 0x400100).unwrap();
        m.write_u64(act + 8, 0x8400_0000).unwrap(); // SA_RESETHAND | SA_RESTORER
        m.write_u64(act + 16, 0x400200).unwrap();
    }
    assert_eq!(sc(&mut sys, pid, 13, &[15, act, 0, 8]), 0);
    sc(&mut sys, pid, 62, &[pid as u64, 15]);
    assert_eq!(sys.deliver_signal(pid), Delivery::Handler(15));
    sys.thread_mut(pid).unwrap().regs.rsp += 8;
    assert_eq!(sys.syscall(pid, 15, [0; 6]), Sys::Restored);
    sc(&mut sys, pid, 62, &[pid as u64, 15]);
    assert_eq!(sys.deliver_signal(pid), Delivery::Killed(15), "re-raised signal takes the default action");
}

#[test]
fn big_file_reads_return_the_exact_bytes() {
    // Electron reads app.asar (MBs) with pread at odd offsets and maps parts of it.
    let mut sys = new_sys();
    let data: Vec<u8> = (0..3_476_670u32).map(|i| (i.wrapping_mul(2654435761) >> 13) as u8).collect();
    sys.fs.add_file("/big.asar", &data, 0o644);
    let pid = spawn_nop(&mut sys);
    let path = put(&mut sys, pid, "/big.asar");
    let fd = sc(&mut sys, pid, 2, &[path, 0]) as u64;
    let buf = sc(&mut sys, pid, 9, &[0, 0x400000, 3, 0x22, u64::MAX, 0]) as u64;
    for &(off, len) in &[(0u64, 4096u64), (1, 100_000), (4095, 8193), (123_457, 2_000_000), (3_400_000, 76_670), (3_476_000, 4096)] {
        let n = sc(&mut sys, pid, 17, &[fd, buf, len, off]); // pread64
        let want = &data[off as usize..(off + len).min(data.len() as u64) as usize];
        assert_eq!(n as usize, want.len(), "pread length at {off}");
        let mut got = vec![0u8; want.len()];
        sys.process_mut(pid).unwrap().mem.read(buf, &mut got).unwrap();
        assert!(got == want, "pread bytes at {off}+{len}");
    }
    // sequential read() in odd chunks
    sc(&mut sys, pid, 8, &[fd, 0, 0]);
    let mut all = Vec::new();
    loop {
        let n = sc(&mut sys, pid, 0, &[fd, buf, 65_537]);
        assert!(n >= 0);
        if n == 0 {
            break;
        }
        let mut got = vec![0u8; n as usize];
        sys.process_mut(pid).unwrap().mem.read(buf, &mut got).unwrap();
        all.extend(got);
    }
    assert!(all == data, "read() stream");
    // mmap of a file range at a page offset
    let m = sc(&mut sys, pid, 9, &[0, 0x10_0000, 1, 2, fd, 0x20_0000]) as u64;
    let mut got = vec![0u8; 0x10_0000];
    sys.process_mut(pid).unwrap().mem.read(m, &mut got).unwrap();
    assert!(got[..] == data[0x20_0000..0x30_0000], "mmap bytes");
}

#[test]
fn proc_self_stat_has_all_fields_for_libuv() {
    // libuv's uv_resident_set_memory skips 22 spaces after the last ')' and reads rss.
    let mut sys = new_sys();
    let pid = spawn_nop(&mut sys);
    let path = put(&mut sys, pid, "/proc/self/stat");
    let fd = sc(&mut sys, pid, 2, &[path, 0]) as u64;
    let buf = sc(&mut sys, pid, 9, &[0, 0x1000, 3, 0x22, u64::MAX, 0]) as u64;
    let n = sc(&mut sys, pid, 0, &[fd, buf, 1024]) as usize;
    let mut b = vec![0u8; n];
    sys.process_mut(pid).unwrap().mem.read(buf, &mut b).unwrap();
    let line = String::from_utf8(b).unwrap();
    let after = &line[line.rfind(')').unwrap() + 2..];
    let f: Vec<&str> = after.split_whitespace().collect();
    assert_eq!(f.len() + 2, 52, "{line}");
    assert!(f[21].parse::<u64>().unwrap() > 0, "rss (field 24) counts resident pages");
}

#[test]
fn epoll_registration_dies_with_its_file_not_its_fd_number() {
    // Chromium closes sockets it watched; a new file reusing the fd number must not be reported
    // with the old registration's data (a pointer to an already freed watcher).
    let mut sys = new_sys();
    let pid = spawn_nop(&mut sys);
    let mem = sc(&mut sys, pid, 9, &[0, 0x1000, 3, 0x22, u64::MAX, 0]) as u64;
    let ep = sc(&mut sys, pid, 291, &[0]) as u64;
    assert_eq!(sc(&mut sys, pid, 22, &[mem]), 0); // pipe
    let rd = sys.process_mut(pid).unwrap().mem.read_u32(mem).unwrap() as u64;
    let wr = sys.process_mut(pid).unwrap().mem.read_u32(mem + 4).unwrap() as u64;
    let ev = mem + 0x100;
    sys.process_mut(pid).unwrap().mem.write_u32(ev, 1).unwrap(); // EPOLLIN
    sys.process_mut(pid).unwrap().mem.write_u64(ev + 4, 0xdead_beef).unwrap();
    assert_eq!(sc(&mut sys, pid, 233, &[ep, 1, rd, ev]), 0);
    sc(&mut sys, pid, 3, &[rd]);
    sc(&mut sys, pid, 3, &[wr]);
    assert_eq!(sc(&mut sys, pid, 22, &[mem]), 0); // the new pipe takes the same fd numbers
    assert_eq!(sys.process_mut(pid).unwrap().mem.read_u32(mem).unwrap() as u64, rd);
    let wr2 = sys.process_mut(pid).unwrap().mem.read_u32(mem + 4).unwrap() as u64;
    assert_eq!(sc(&mut sys, pid, 1, &[wr2, mem, 1]), 1); // new pipe readable
    assert_eq!(sc(&mut sys, pid, 232, &[ep, mem + 0x200, 8, 0]), 0, "stale registration reported");
    // registering the new file works and reports its own data
    sys.process_mut(pid).unwrap().mem.write_u64(ev + 4, 7).unwrap();
    assert_eq!(sc(&mut sys, pid, 233, &[ep, 1, rd, ev]), 0, "no EEXIST from the dead registration");
    assert_eq!(sc(&mut sys, pid, 232, &[ep, mem + 0x200, 8, 0]), 1);
    assert_eq!(sys.process_mut(pid).unwrap().mem.read_u64(mem + 0x204).unwrap(), 7);
}

fn sockaddr_un(path: &str) -> Vec<u8> {
    let mut b = vec![1u8, 0];
    b.extend_from_slice(path.as_bytes());
    b.push(0);
    b
}

#[test]
fn path_bound_local_socket_shows_in_the_file_system_until_unlinked() {
    // Wine's server binds "socket" relative to its server folder; clients stat() it until it appears, then connect.
    let mut sys = new_sys();
    sys.fs.add_dir("/tmp/srv");
    let srv = spawn_nop(&mut sys);
    let cli = spawn_nop(&mut sys);
    let dir = put(&mut sys, srv, "/tmp/srv");
    assert_eq!(sc(&mut sys, srv, 80, &[dir]), 0, "chdir");
    let rel = put_bytes(&mut sys, srv, &sockaddr_un("socket"));
    let ls = sc(&mut sys, srv, 41, &[1, 1, 0]) as u64;
    assert_eq!(sc(&mut sys, srv, 49, &[ls, rel, 9]), 0);
    assert_eq!(sc(&mut sys, srv, 50, &[ls, 8]), 0);
    let path = put(&mut sys, cli, "/tmp/srv/socket");
    let st = put(&mut sys, cli, &"\0".repeat(144));
    assert_eq!(sc(&mut sys, cli, 6, &[path, st]), 0, "lstat sees the bound name");
    let mode = sys.process_mut(cli).unwrap().mem.read_u32(st + 24).unwrap();
    assert_eq!(mode & 0o170000, 0o140000, "S_IFSOCK");
    let abs = put_bytes(&mut sys, cli, &sockaddr_un("/tmp/srv/socket"));
    let c = sc(&mut sys, cli, 41, &[1, 1, 0]) as u64;
    assert_eq!(sc(&mut sys, cli, 42, &[c, abs, 18]), 0, "absolute path reaches the relative bind");
    // a second bind on the name fails; unlink removes the name and new connects are refused
    let ls2 = sc(&mut sys, srv, 41, &[1, 1, 0]) as u64;
    assert_eq!(sc(&mut sys, srv, 49, &[ls2, rel, 9]), -98);
    let name = put(&mut sys, srv, "socket");
    assert_eq!(sc(&mut sys, srv, 87, &[name]), 0, "unlink");
    assert_eq!(sc(&mut sys, cli, 6, &[path, st]), -ENOENT);
    let c2 = sc(&mut sys, cli, 41, &[1, 1, 0]) as u64;
    assert_eq!(sc(&mut sys, cli, 42, &[c2, abs, 18]), -ENOENT);
}

#[test]
fn fault_while_the_signal_is_blocked_kills_instead_of_looping() {
    let mut sys = new_sys();
    let pid = spawn_nop(&mut sys);
    let set = put(&mut sys, pid, &"\0".repeat(8));
    sys.process_mut(pid).unwrap().mem.write_u64(set, 1 << 10).unwrap(); // SIGSEGV
    assert_eq!(sc(&mut sys, pid, 14, &[0, set, 0, 8]), 0, "block SIGSEGV");
    sys.fault(pid, 14, 4, 0x30);
    assert!(matches!(sys.deliver_signal(pid), Delivery::Killed(_)), "default action ends the process");
}

/// wineserver raises RLIMIT_NOFILE to the hard limit and then holds more than 1024 descriptors; a fixed cap of
/// 1024 made it fail with EMFILE (Wine reported STATUS_TOO_MANY_OPENED_FILES) and crash.
#[test]
fn rlimit_nofile_is_raised_and_bounds_descriptors() {
    let mut sys = LinSystem::new(loos_lin::fs::MemFs::new());
    let t = spawn_nop(&mut sys);
    let rl = put(&mut sys, t, &"\0".repeat(16));
    assert_eq!(sc(&mut sys, t, 97, &[7, rl]), 0);
    let mem = &mut sys.process_mut(t).unwrap().mem;
    let (soft, hard) = (mem.read_u64(rl).unwrap(), mem.read_u64(rl + 8).unwrap());
    assert_eq!((soft, hard), (1024, 524_288));
    // At the default soft limit, descriptor 1024 is out of range.
    let null = put(&mut sys, t, "/dev/null");
    let fd = sc(&mut sys, t, 257, &[(-100i64) as u64, null, 0]);
    assert!(fd >= 0);
    assert_eq!(sc(&mut sys, t, 33, &[fd as u64, 1024]), -9); // dup2 -> EBADF
    // Raise the soft limit to the hard one (prlimit64 on self), then descriptors above 1024 work.
    let new = put(&mut sys, t, &"\0".repeat(16));
    sys.process_mut(t).unwrap().mem.write_u64(new, hard).unwrap();
    sys.process_mut(t).unwrap().mem.write_u64(new + 8, hard).unwrap();
    assert_eq!(sc(&mut sys, t, 302, &[0, 7, new, 0]), 0);
    assert_eq!(sc(&mut sys, t, 33, &[fd as u64, 5000]), 5000);
    for _ in 0..1100 {
        assert!(sc(&mut sys, t, 32, &[fd as u64]) >= 0, "dup beyond 1024 after raising the limit");
    }
    assert_eq!(sc(&mut sys, t, 97, &[7, rl]), 0);
    assert_eq!(sys.process_mut(t).unwrap().mem.read_u64(rl).unwrap(), hard);
    // The hard limit cannot be raised, and soft must not exceed hard.
    sys.process_mut(t).unwrap().mem.write_u64(new + 8, hard + 1).unwrap();
    assert_eq!(sc(&mut sys, t, 160, &[7, new]), -1); // EPERM
    sys.process_mut(t).unwrap().mem.write_u64(new, 10).unwrap();
    sys.process_mut(t).unwrap().mem.write_u64(new + 8, 5).unwrap();
    assert_eq!(sc(&mut sys, t, 160, &[7, new]), -22); // EINVAL
}

/// Level-triggered fds that stay ready must not starve the others when a batch is full (Linux re-queues a
/// reported fd at the tail): wineserver waits for 128 events at a time, and with more busy clients than that
/// the newest client's request was never seen.
#[test]
fn epoll_full_batches_rotate_through_every_ready_fd() {
    let mut sys = new_sys();
    let pid = spawn_nop(&mut sys);
    let mem = sc(&mut sys, pid, 9, &[0, 0x1000, 3, 0x22, u64::MAX, 0]) as u64;
    let ep = sc(&mut sys, pid, 291, &[0]) as u64;
    let ev = mem + 0x100;
    for k in 0..5u64 {
        assert_eq!(sc(&mut sys, pid, 22, &[mem]), 0); // pipe
        let rd = sys.process_mut(pid).unwrap().mem.read_u32(mem).unwrap() as u64;
        let wr = sys.process_mut(pid).unwrap().mem.read_u32(mem + 4).unwrap() as u64;
        assert_eq!(sc(&mut sys, pid, 1, &[wr, mem, 1]), 1); // readable, and never drained
        sys.process_mut(pid).unwrap().mem.write_u32(ev, 1).unwrap(); // EPOLLIN
        sys.process_mut(pid).unwrap().mem.write_u64(ev + 4, k).unwrap();
        assert_eq!(sc(&mut sys, pid, 233, &[ep, 1, rd, ev]), 0);
    }
    // Two events per call: three calls must between them report all five fds.
    let mut seen = std::collections::BTreeSet::new();
    for _ in 0..3 {
        let n = sc(&mut sys, pid, 232, &[ep, mem + 0x200, 2, 0]);
        assert_eq!(n, 2);
        for i in 0..2u64 {
            seen.insert(sys.process_mut(pid).unwrap().mem.read_u64(mem + 0x200 + i * 12 + 4).unwrap());
        }
    }
    assert_eq!(seen.len(), 5, "every ready fd reported within three full batches: {seen:?}");
}

/// Files keep their archive modification times, and writes stamp the current time. With one fixed time for
/// every file, Wine's font cache (keyed by mtime) never matched, so each new process rescanned every font and
/// explorer.exe could not create the desktop before its parent gave up and started another.
#[test]
fn memfs_keeps_tar_mtimes_and_stamps_writes() {
    use loos_lin::fs::{LinFs, MemFs};
    let mut h = [0u8; 512];
    h[..9].copy_from_slice(b"fonts/a.t");
    h[100..107].copy_from_slice(b"0000644");
    h[124..135].copy_from_slice(b"00000000003"); // size 3
    h[136..147].copy_from_slice(b"14571142625"); // mtime 0o14571142625 = 1_700_970_901
    h[156] = b'0';
    let mut tar = h.to_vec();
    tar.extend_from_slice(b"abc");
    tar.resize(512 * 2, 0);
    tar.resize(512 * 4, 0); // end-of-archive blocks
    let mut fs = MemFs::new();
    assert_eq!(fs.load_tar(&tar), 1);
    assert_eq!(fs.lstat("/fonts/a.t").unwrap().mtime, 0o14571142625);
    fs.set_now(1_800_000_000);
    fs.write("/fonts/a.t", 0, b"x").unwrap();
    assert_eq!(fs.lstat("/fonts/a.t").unwrap().mtime, 1_800_000_000);
    fs.rename("/fonts/a.t", "/fonts/b.t").unwrap();
    assert_eq!(fs.lstat("/fonts/b.t").unwrap().mtime, 1_800_000_000, "rename keeps the time");
}

/// Device nodes carry Linux's device numbers. Wine turns all its logging off when stderr is a character device
/// with the same st_rdev as /dev/null; with every device at 0, the console looked like /dev/null.
#[test]
fn device_nodes_have_distinct_rdev() {
    let mut sys = new_sys();
    let t = spawn_nop(&mut sys);
    let st = put(&mut sys, t, &"\0".repeat(144));
    let null = put(&mut sys, t, "/dev/null");
    assert_eq!(sc(&mut sys, t, 4, &[null, st]), 0); // stat
    let rdev_null = sys.process_mut(t).unwrap().mem.read_u64(st + 40).unwrap();
    assert_eq!(rdev_null, loos_lin::fs::makedev(1, 3));
    assert_eq!(sc(&mut sys, t, 5, &[2, st]), 0); // fstat(stderr): the console
    let mode = sys.process_mut(t).unwrap().mem.read_u32(st + 24).unwrap();
    assert_eq!(mode & 0o170000, 0o020000, "console is a character device");
    let rdev_err = sys.process_mut(t).unwrap().mem.read_u64(st + 40).unwrap();
    assert_ne!(rdev_err, rdev_null, "stderr must not look like /dev/null");
    // An open /dev/null reports the same device as its path.
    let fd = sc(&mut sys, t, 257, &[(-100i64) as u64, null, 0]);
    assert_eq!(sc(&mut sys, t, 5, &[fd as u64, st]), 0);
    assert_eq!(sys.process_mut(t).unwrap().mem.read_u64(st + 40).unwrap(), rdev_null);
}

/// A read-only MAP_PRIVATE mapping of a file that is mapped shared elsewhere shows later writes to the file
/// (Linux keeps unwritten private pages in the page cache), and becomes a private copy once made writable.
/// Wine maps wineserver's session memfd this way; a snapshot taken at mmap time hid every window class and
/// desktop object wineserver added later, so no Wine program could create the desktop.
#[test]
fn private_readonly_view_tracks_shared_writes_until_made_writable() {
    let mut sys = new_sys();
    let t = spawn_nop(&mut sys);
    let name = put(&mut sys, t, "session");
    let fd = sc(&mut sys, t, 319, &[name, 0]) as u64; // memfd_create
    assert!(fd < 1000);
    assert_eq!(sc(&mut sys, t, 77, &[fd, 0x2000]), 0); // ftruncate
    let shared = sc(&mut sys, t, 9, &[0, 0x2000, 3, 1, fd, 0]) as u64; // PROT_RW, MAP_SHARED
    let view = sc(&mut sys, t, 9, &[0, 0x2000, 1, 2, fd, 0]) as u64; // PROT_READ, MAP_PRIVATE
    assert!(shared < 1 << 47 && view < 1 << 47 && shared != view);
    // Written after the private view was mapped (the second page was never touched before).
    sys.process_mut(t).unwrap().mem.write_u64(shared + 0x1008, 0x5e55_1011).unwrap();
    assert_eq!(sys.process_mut(t).unwrap().mem.read_u64(view + 0x1008).unwrap(), 0x5e55_1011, "view sees later writes");
    // Made writable: now a private copy.
    assert_eq!(sc(&mut sys, t, 10, &[view, 0x2000, 3]), 0); // mprotect RW
    sys.process_mut(t).unwrap().mem.write_u64(view + 0x1008, 7).unwrap();
    assert_eq!(sys.process_mut(t).unwrap().mem.read_u64(shared + 0x1008).unwrap(), 0x5e55_1011, "private writes stay private");
    sys.process_mut(t).unwrap().mem.write_u64(shared + 0x1008, 9).unwrap();
    assert_eq!(sys.process_mut(t).unwrap().mem.read_u64(view + 0x1008).unwrap(), 7, "the copy no longer follows the file");
    // Wine's pattern: map the view read-write MAP_PRIVATE|MAP_FIXED, then mprotect it read-only. Pages it never
    // wrote keep following the file.
    let wine = sc(&mut sys, t, 9, &[0, 0x2000, 3, 2, fd, 0]) as u64;
    assert_eq!(sc(&mut sys, t, 10, &[wine, 0x2000, 1]), 0);
    sys.process_mut(t).unwrap().mem.write_u64(shared + 0x10, 0xabc).unwrap();
    assert_eq!(sys.process_mut(t).unwrap().mem.read_u64(wine + 0x10).unwrap(), 0xabc);
    assert_eq!(sys.process_mut(t).unwrap().mem.read_u64(wine + 0x1008).unwrap(), 9);
}

/// Firefox builds a shared string table in a section (Wine: a memfd) through a writable shared view, unmaps
/// it, and maps it again read-only and private: the data must be there (Firefox asserts on its magic).
#[test]
fn memfd_written_through_shared_view_reads_back_in_a_later_private_view() {
    let mut sys = new_sys();
    let t = spawn_nop(&mut sys);
    let name = put(&mut sys, t, "section");
    let fd = sc(&mut sys, t, 319, &[name, 0]) as u64;
    assert_eq!(sc(&mut sys, t, 77, &[fd, 0x3000]), 0);
    let w = sc(&mut sys, t, 9, &[0, 0x3000, 3, 1, fd, 0]) as u64;
    sys.process_mut(t).unwrap().mem.write_u64(w, 0x9e1f_ab1e).unwrap();
    sys.process_mut(t).unwrap().mem.write_u64(w + 0x2ff8, 0x7a11).unwrap();
    assert_eq!(sc(&mut sys, t, 11, &[w, 0x3000]), 0); // munmap the writer
    let r = sc(&mut sys, t, 9, &[0, 0x3000, 1, 2, fd, 0]) as u64; // PROT_READ, MAP_PRIVATE
    assert_eq!(sys.process_mut(t).unwrap().mem.read_u64(r).unwrap(), 0x9e1f_ab1e);
    assert_eq!(sys.process_mut(t).unwrap().mem.read_u64(r + 0x2ff8).unwrap(), 0x7a11);
    // And with the writer still mapped while the reader maps (both live).
    let w2 = sc(&mut sys, t, 9, &[0, 0x3000, 3, 1, fd, 0]) as u64;
    sys.process_mut(t).unwrap().mem.write_u64(w2 + 8, 5).unwrap();
    let r2 = sc(&mut sys, t, 9, &[0, 0x3000, 1, 2, fd, 0]) as u64;
    assert_eq!(sys.process_mut(t).unwrap().mem.read_u64(r2 + 8).unwrap(), 5);
}

/// A shared file mapping replaced by MAP_FIXED (no munmap, as Wine reuses view addresses) keeps the file's
/// data, and a later munmap/exit must not write the replacement's bytes into the file.
#[test]
fn replaced_shared_mapping_neither_loses_nor_corrupts_the_file() {
    let mut sys = new_sys();
    let t = spawn_nop(&mut sys);
    let name = put(&mut sys, t, "section");
    let fd = sc(&mut sys, t, 319, &[name, 0]) as u64;
    assert_eq!(sc(&mut sys, t, 77, &[fd, 0x1000]), 0);
    let w = sc(&mut sys, t, 9, &[0, 0x1000, 3, 1, fd, 0]) as u64;
    sys.process_mut(t).unwrap().mem.write_u64(w, 0x5afe).unwrap();
    // Replace the view with anonymous memory at the same address, then unmap that.
    assert_eq!(sc(&mut sys, t, 9, &[w, 0x1000, 0, 0x32, u64::MAX, 0]) as u64, w);
    assert_eq!(sc(&mut sys, t, 11, &[w, 0x1000]), 0);
    // A fresh private view (copy path) and a read() both see the data.
    let r = sc(&mut sys, t, 9, &[0, 0x1000, 1, 2, fd, 0]) as u64;
    assert_eq!(sys.process_mut(t).unwrap().mem.read_u64(r).unwrap(), 0x5afe);
    let buf = put(&mut sys, t, &"\0".repeat(16));
    assert_eq!(sc(&mut sys, t, 17, &[fd, buf, 8, 0]), 8); // pread64
    assert_eq!(sys.process_mut(t).unwrap().mem.read_u64(buf).unwrap(), 0x5afe);
}

/// A network with no adapter that names a DNS server (as DHCP would).
struct DnsOnly;
impl LinNet for DnsOnly {
    fn stack(&mut self) -> Option<&mut loos_net::stack::Stack> {
        None
    }
    fn pump(&mut self, _now_ms: u64) {}
    fn dns_server(&self) -> Option<[u8; 4]> {
        Some([10, 0, 2, 3])
    }
}

fn read_file(sys: &mut LinSystem<loos_lin::fs::MemFs>, t: u32, path: &str) -> Option<String> {
    let p = put(sys, t, path);
    let fd = sc(sys, t, 257, &[(-100i64) as u64, p, 0, 0]);
    if fd < 0 {
        return None;
    }
    let buf = put(sys, t, &"\0".repeat(128));
    let n = sc(sys, t, 0, &[fd as u64, buf, 128]);
    sc(sys, t, 3, &[fd as u64]);
    Some(String::from_utf8(sys.process_mut(t).unwrap().mem.read_vec(buf, n as usize).unwrap()).unwrap())
}

#[test]
fn resolv_conf_follows_the_network_unless_a_real_one_exists() {
    let mut sys = new_sys();
    let t = spawn_nop(&mut sys);
    assert_eq!(read_file(&mut sys, t, "/etc/resolv.conf"), None); // no network
    sys.attach_net(DnsOnly);
    assert_eq!(read_file(&mut sys, t, "/etc/resolv.conf").as_deref(), Some("nameserver 10.0.2.3\n"));
    sys.fs.add_file("/etc/resolv.conf", b"nameserver 127.0.0.1\n", 0o644);
    assert_eq!(read_file(&mut sys, t, "/etc/resolv.conf").as_deref(), Some("nameserver 127.0.0.1\n"));
}

#[test]
fn proc_self_fd_lists_open_descriptors() {
    let mut sys = new_sys();
    let pid = spawn_nop(&mut sys);
    let path = put(&mut sys, pid, "/proc/self/fd");
    let dfd = sc(&mut sys, pid, 257, &[(-100i64) as u64, path, 0o200000]); // O_DIRECTORY
    assert!(dfd >= 0, "open /proc/self/fd: {dfd}");
    let buf = put(&mut sys, pid, &"\0".repeat(1024));
    let n = sc(&mut sys, pid, 217, &[dfd as u64, buf, 1024]);
    assert!(n > 0);
    let mut raw = vec![0u8; n as usize];
    sys.process_mut(pid).unwrap().mem.read(buf, &mut raw).unwrap();
    let mut names = Vec::new();
    let mut off = 0;
    while off < raw.len() {
        let reclen = u16::from_le_bytes([raw[off + 16], raw[off + 17]]) as usize;
        let name: Vec<u8> = raw[off + 19..off + reclen].iter().take_while(|&&b| b != 0).copied().collect();
        names.push(String::from_utf8(name).unwrap());
        off += reclen;
    }
    assert!(names.contains(&dfd.to_string()), "the directory's own descriptor is listed: {names:?}");
    assert!(!names.contains(&"9".to_string()));
}

#[test]
fn page_cache_keeps_clean_files_but_never_serves_stale_bytes() {
    let mut sys = new_sys();
    let pid = spawn_nop(&mut sys);
    sys.fs.add_file("/lib/libx.so", &[b'A'; 8192], 0o644);
    let path = put(&mut sys, pid, "/lib/libx.so");
    let map = |sys: &mut LinSystem<loos_lin::fs::MemFs>| {
        let fd = sc(sys, pid, 257, &[(-100i64) as u64, path, 0]) as u64;
        let m = sc(sys, pid, 9, &[0, 8192, 1, 2, fd, 0]) as u64; // PROT_READ, MAP_PRIVATE
        sc(sys, pid, 3, &[fd]);
        m
    };
    let m = map(&mut sys);
    assert_eq!(sys.process_mut(pid).unwrap().mem.read_vec(m, 1).unwrap(), b"A");
    assert_eq!(sc(&mut sys, pid, 11, &[m, 8192]), 0);
    // Rewritten from scratch (O_WRONLY|O_TRUNC) while nothing maps it: the next mapping sees the new bytes.
    let fd = sc(&mut sys, pid, 257, &[(-100i64) as u64, path, 0o1001]) as u64;
    let data = put(&mut sys, pid, "B");
    assert_eq!(sc(&mut sys, pid, 1, &[fd, data, 1]), 1);
    sc(&mut sys, pid, 3, &[fd]);
    let m = map(&mut sys);
    assert_eq!(sys.process_mut(pid).unwrap().mem.read_vec(m, 1).unwrap(), b"B");
    assert_eq!(sys.fs.file("/lib/libx.so").unwrap(), b"B", "the file itself was never overwritten from the cache");
}

#[test]
fn clone3_maps_the_extensible_clone_arguments() {
    let mut sys = new_sys();
    let pid = spawn_nop(&mut sys);
    let args = put_bytes(&mut sys, pid, &[0u8; 72]);
    let stack = 0x7fff_e000_0000u64;
    sys.process_mut(pid).unwrap().mem.map_fixed(stack, 0x10000, 3, &[], "tstack3").unwrap();
    {
        let mem = &mut sys.process_mut(pid).unwrap().mem;
        // CLONE_VM|FS|FILES|SIGHAND|THREAD|SYSVSEM; exit_signal is a separate field in clone3.
        mem.write_u64(args, 0x100 | 0x200 | 0x400 | 0x800 | 0x10000 | 0x40000).unwrap();
        mem.write_u64(args + 32, 17).unwrap();
        mem.write_u64(args + 40, stack).unwrap();
        mem.write_u64(args + 48, 0x10000).unwrap();
    }
    let tid = sc(&mut sys, pid, 435, &[args, 72]) as u32;
    assert!(tid > pid);
    let t = sys.thread(tid).unwrap();
    assert_eq!((t.regs.rax, t.regs.rsp, t.pid), (0, stack + 0x10000, pid));
    // A PID-namespace request is rejected, and clone3 keeps the low flag byte empty.
    sys.process_mut(pid).unwrap().mem.write_u64(args + 64, 1).unwrap();
    assert_eq!(sc(&mut sys, pid, 435, &[args, 72]), -EINVAL);
}

#[test]
fn openat2_and_creat_read_the_right_structures() {
    let mut sys = new_sys();
    sys.fs.add_file("/tmp/hello", b"hi", 0o644);
    let pid = spawn_nop(&mut sys);
    let path = put(&mut sys, pid, "/tmp/hello");
    let how = put_bytes(&mut sys, pid, &[0u8; 24]);
    let fd = sc(&mut sys, pid, 437, &[(-100i64) as u64, path, how, 24]);
    assert!(fd >= 3, "openat2 -> {fd}");
    sc(&mut sys, pid, 3, &[fd as u64]);
    // RESOLVE_BENEATH does not take a path from the root, and what is not known is refused rather than ignored.
    for (resolve, want) in [(8, -18), (0x100, -EINVAL)] {
        sys.process_mut(pid).unwrap().mem.write_u64(how + 16, resolve).unwrap();
        assert_eq!(sc(&mut sys, pid, 437, &[(-100i64) as u64, path, how, 24]), want, "{resolve:#x}");
    }
    // creat() is open(O_CREAT|O_WRONLY|O_TRUNC).
    let created = put(&mut sys, pid, "/tmp/new");
    let cfd = sc(&mut sys, pid, 85, &[created, 0o644]);
    assert!(cfd >= 3);
    assert_eq!(sys.fs.file("/tmp/new").unwrap(), b"");
}

#[test]
fn kernel_side_copy_mincore_and_cpu_queries() {
    let mut sys = new_sys();
    sys.fs.add_file("/tmp/src", b"hello world", 0o644);
    sys.fs.add_file("/tmp/dst", b"", 0o644);
    let pid = spawn_nop(&mut sys);
    let src = put(&mut sys, pid, "/tmp/src");
    let dst = put(&mut sys, pid, "/tmp/dst");
    let in_fd = sc(&mut sys, pid, 257, &[(-100i64) as u64, src, 0]) as u64;
    let out_fd = sc(&mut sys, pid, 257, &[(-100i64) as u64, dst, 1]) as u64;
    assert_eq!(sc(&mut sys, pid, 40, &[out_fd, in_fd, 0, 11]), 11);
    assert_eq!(sys.fs.file("/tmp/dst").unwrap(), b"hello world");
    // copy_file_range with explicit offsets leaves the descriptor positions alone.
    sys.fs.truncate("/tmp/dst", 0).unwrap();
    let offs = put_bytes(&mut sys, pid, &[0u8; 16]);
    assert_eq!(sc(&mut sys, pid, 326, &[in_fd, offs, out_fd, offs + 8, 11, 0]), 11);
    {
        let mem = &mut sys.process_mut(pid).unwrap().mem;
        assert_eq!(mem.read_u64(offs).unwrap(), 11);
        assert_eq!(mem.read_u64(offs + 8).unwrap(), 11);
    }
    assert_eq!(sys.fs.file("/tmp/dst").unwrap(), b"hello world");
    // mincore: the data page is resident, and nothing is where nothing is mapped.
    let vec = put(&mut sys, pid, &"\0".repeat(8));
    assert_eq!(sc(&mut sys, pid, 27, &[0x20_0000, 4096, vec]), 0);
    assert_eq!(sys.process_mut(pid).unwrap().mem.read_vec(vec, 1).unwrap(), [1]);
    assert_eq!(sc(&mut sys, pid, 27, &[0x1000_0000, 4096, vec]), -12);
    // membarrier advertises only what the single-CPU kernel implements; getcpu is always 0.
    assert_eq!(sc(&mut sys, pid, 324, &[0, 0, 0, 0]), 0x1a);
    assert_eq!(sc(&mut sys, pid, 324, &[0x10, 0, 0, 0]), 0);
    let cpu = put_bytes(&mut sys, pid, &[0u8; 8]);
    assert_eq!(sc(&mut sys, pid, 309, &[cpu, cpu + 4, 0]), 0);
    assert_eq!(sys.process_mut(pid).unwrap().mem.read_vec(cpu, 8).unwrap(), [0; 8]);
}

#[test]
fn futex_waitv_wakes_and_reports_a_set_waiter() {
    let mut sys = new_sys();
    let pid = spawn_nop(&mut sys);
    let word = put(&mut sys, pid, "\0\0\0\0");
    sys.process_mut(pid).unwrap().mem.write_u32(word, 7).unwrap();
    let list = put_bytes(&mut sys, pid, &[0u8; 24]);
    {
        let mem = &mut sys.process_mut(pid).unwrap().mem;
        mem.write_u64(list, 7).unwrap(); // expected value
        mem.write_u64(list + 8, word).unwrap();
        mem.write_u32(list + 16, 0x80 | 0x02).unwrap(); // FUTEX2_PRIVATE | FUTEX2_SIZE_U32
    }
    // A value mismatch fails before blocking.
    sys.process_mut(pid).unwrap().mem.write_u32(word, 8).unwrap();
    assert_eq!(sc(&mut sys, pid, 449, &[list, 1, 0, 0, 1]), -EAGAIN);
    sys.process_mut(pid).unwrap().mem.write_u32(word, 7).unwrap();
    // Main thread waits on the vector; a second thread wakes the word through futex_wake.
    let stack = 0x7fff_d000_0000u64;
    sys.process_mut(pid).unwrap().mem.map_fixed(stack - 0x10000, 0x10000, 3, &[], "tstackv").unwrap();
    let flags = 0x100 | 0x200 | 0x400 | 0x800 | 0x10000 | 0x40000;
    let t2 = sc(&mut sys, pid, 56, &[flags, stack, 0, 0, 0]) as u32;
    assert_eq!(sys.syscall(pid, 449, [list, 1, 0, 0, 1, 0]), Sys::Blocked);
    assert_eq!(sc(&mut sys, t2, 454, &[word, 0, 1, 0x80]), 1);
    assert_eq!(sys.thread(pid).unwrap().state, TState::Runnable);
    assert_eq!(sys.thread(pid).unwrap().regs.rax, 0);
}

#[test]
fn ntsync_events_semaphores_and_mutexes_drive_wine_fast_sync() {
    use loos_lin::ntsync::*;
    let mut sys = new_sys();
    let pid = spawn_nop(&mut sys);
    let path = put(&mut sys, pid, "/dev/ntsync");
    let dev = sc(&mut sys, pid, 257, &[(-100i64) as u64, path, 2]); // O_RDWR
    assert!(dev >= 3, "open /dev/ntsync -> {dev}");
    let dev = dev as u64;

    // Auto-reset event: create, set, read, then WAIT_ANY consumes it.
    let ea = put(&mut sys, pid, &"\0".repeat(8));
    let ev = sc(&mut sys, pid, 16, &[dev, CREATE_EVENT, ea]) as u64;
    assert!(ev >= 3);
    let prev = put(&mut sys, pid, "\0\0\0\0");
    assert_eq!(sc(&mut sys, pid, 16, &[ev, EVENT_SET, prev]), 0);
    assert_eq!(sys.process_mut(pid).unwrap().mem.read_u32(prev).unwrap(), 0, "previous state");
    assert_eq!(sc(&mut sys, pid, 16, &[ev, EVENT_READ, ea]), 0);
    {
        let mem = &mut sys.process_mut(pid).unwrap().mem;
        assert_eq!((mem.read_u32(ea).unwrap(), mem.read_u32(ea + 4).unwrap()), (0, 1), "manual=0 signaled=1");
    }
    let args = put(&mut sys, pid, &"\0".repeat(40));
    let fds = put(&mut sys, pid, &"\0".repeat(8));
    sys.process_mut(pid).unwrap().mem.write_u32(fds, ev as u32).unwrap();
    {
        let mem = &mut sys.process_mut(pid).unwrap().mem;
        mem.write_u64(args, u64::MAX).unwrap(); // infinite
        mem.write_u64(args + 8, fds).unwrap();
        mem.write_u32(args + 16, 1).unwrap(); // count
        mem.write_u32(args + 28, 7).unwrap(); // owner
    }
    assert_eq!(sc(&mut sys, pid, 16, &[dev, WAIT_ANY, args]), 0);
    assert_eq!(sys.process_mut(pid).unwrap().mem.read_u32(args + 20).unwrap(), 0, "index of the event");

    // A blocked WAIT_ANY wakes when another thread signals the event.
    let ea2 = put(&mut sys, pid, &"\0".repeat(8));
    let ev2 = sc(&mut sys, pid, 16, &[dev, CREATE_EVENT, ea2]) as u64;
    sys.process_mut(pid).unwrap().mem.write_u32(fds, ev2 as u32).unwrap();
    assert_eq!(sys.syscall(pid, 16, [dev, WAIT_ANY, args, 0, 0, 0]), Sys::Blocked);
    let stack = 0x7fff_c000_0000u64;
    sys.process_mut(pid).unwrap().mem.map_fixed(stack - 0x10000, 0x10000, 3, &[], "tntsync").unwrap();
    let flags = 0x100 | 0x200 | 0x400 | 0x800 | 0x10000 | 0x40000;
    let t2 = sc(&mut sys, pid, 56, &[flags, stack, 0, 0, 0]) as u32;
    assert_eq!(sc(&mut sys, t2, 16, &[ev2, EVENT_SET, prev]), 0);
    assert_eq!(sys.thread(pid).unwrap().state, TState::Runnable);
    assert_eq!(sys.thread(pid).unwrap().regs.rax, 0);
    assert_eq!(sys.process_mut(pid).unwrap().mem.read_u32(args + 20).unwrap(), 0);

    // Semaphore: release wakes a waiter and the wait consumes one token.
    let sa = put(&mut sys, pid, &"\0".repeat(8));
    let sem = sc(&mut sys, pid, 16, &[dev, CREATE_SEM, sa]) as u64; // count=0, max=0
    assert!(sem >= 3);
    sys.process_mut(pid).unwrap().mem.write_u32(fds, sem as u32).unwrap();
    // max=0 cannot be released; recreate with max=1.
    sys.process_mut(pid).unwrap().mem.write_u32(sa, 0).unwrap();
    sys.process_mut(pid).unwrap().mem.write_u32(sa + 4, 1).unwrap();
    let sem = sc(&mut sys, pid, 16, &[dev, CREATE_SEM, sa]) as u64;
    sys.process_mut(pid).unwrap().mem.write_u32(fds, sem as u32).unwrap();
    assert_eq!(sys.syscall(pid, 16, [dev, WAIT_ANY, args, 0, 0, 0]), Sys::Blocked);
    let token = put(&mut sys, pid, "\0\0\0\0");
    sys.process_mut(pid).unwrap().mem.write_u32(token, 1).unwrap();
    assert_eq!(sc(&mut sys, t2, 16, &[sem, SEM_RELEASE, token]), 0);
    assert_eq!(sys.thread(pid).unwrap().state, TState::Runnable);
    assert_eq!(sc(&mut sys, pid, 16, &[sem, SEM_READ, sa]), 0);
    assert_eq!(sys.process_mut(pid).unwrap().mem.read_u32(sa).unwrap(), 0, "token consumed by the waiter");

    // Mutex: owned by 7, a waiter owned by 8 is not signaled; unlocking by 7 wakes it.
    sys.process_mut(pid).unwrap().mem.write_u32(sa, 0).unwrap();
    sys.process_mut(pid).unwrap().mem.write_u32(sa + 4, 0).unwrap();
    let mutex = sc(&mut sys, pid, 16, &[dev, CREATE_MUTEX, sa]) as u64;
    sys.process_mut(pid).unwrap().mem.write_u32(fds, mutex as u32).unwrap();
    sys.process_mut(pid).unwrap().mem.write_u32(args + 28, 8).unwrap(); // owner 8
    assert_eq!(sc(&mut sys, pid, 16, &[dev, WAIT_ANY, args]), 0, "unowned mutex acquired");
    assert_eq!(sc(&mut sys, pid, 16, &[mutex, MUTEX_READ, sa]), 0);
    {
        let mem = &mut sys.process_mut(pid).unwrap().mem;
        assert_eq!((mem.read_u32(sa).unwrap(), mem.read_u32(sa + 4).unwrap()), (8, 1));
        mem.write_u32(args + 28, 9).unwrap();
    }
    assert_eq!(sys.syscall(pid, 16, [dev, WAIT_ANY, args, 0, 0, 0]), Sys::Blocked);
    {
        let mem = &mut sys.process_mut(pid).unwrap().mem;
        mem.write_u32(token, 8).unwrap();
        mem.write_u32(token + 4, 0).unwrap();
    }
    assert_eq!(sc(&mut sys, t2, 16, &[mutex, MUTEX_UNLOCK, token]), 0);
    assert_eq!(sys.thread(pid).unwrap().state, TState::Runnable);

    // Timeout on a still-unsignaled event.
    sys.process_mut(pid).unwrap().mem.write_u32(fds, ev2 as u32).unwrap();
    let deadline = sys.now_ns + 2_000_000;
    sys.process_mut(pid).unwrap().mem.write_u64(args, deadline).unwrap();
    assert_eq!(sys.syscall(pid, 16, [dev, WAIT_ANY, args, 0, 0, 0]), Sys::Blocked);
    sys.advance(3_000_000);
    assert_eq!(sys.thread(pid).unwrap().regs.rax as i64, -ETIMEDOUT);
}

#[test]
fn smp_topology_is_visible_to_linux_programs() {
    let mut sys = new_sys();
    sys.cpus = 4;
    let pid = spawn_nop(&mut sys);
    let mask = put_bytes(&mut sys, pid, &[0u8; 8]);
    assert_eq!(sc(&mut sys, pid, 204, &[0, 8, mask]), 8);
    assert_eq!(sys.process_mut(pid).unwrap().mem.read_u64(mask).unwrap(), 0xf, "CPUs 0-3 online");
    assert_eq!(sc(&mut sys, pid, 203, &[0, 8, mask]), 0, "pin to a subset");
    sys.process_mut(pid).unwrap().mem.write_u64(mask, 0x2).unwrap();
    assert_eq!(sc(&mut sys, pid, 203, &[0, 8, mask]), 0);
    let p = put(&mut sys, pid, "/proc/cpuinfo");
    let fd = sc(&mut sys, pid, 257, &[(-100i64) as u64, p, 0]) as u64;
    let buf = put_bytes(&mut sys, pid, &[0u8; 4096]);
    let n = sc(&mut sys, pid, 0, &[fd, buf, 4096]) as usize;
    let info = sys.process_mut(pid).unwrap().mem.read_vec(buf, n).unwrap();
    assert!(String::from_utf8_lossy(&info).contains("processor\t: 3\n"), "four cpuinfo entries");
    let p = put_bytes(&mut sys, pid, b"/sys/devices/system/cpu/online\0");
    let fd = sc(&mut sys, pid, 257, &[(-100i64) as u64, p, 0]);
    assert!(fd >= 0, "open sysfs -> {fd}");
    let n = sc(&mut sys, pid, 0, &[fd as u64, buf, 64]);
    assert!(n >= 0, "read sysfs -> {n}");
    assert_eq!(sys.process_mut(pid).unwrap().mem.read_vec(buf, n as usize).unwrap(), b"0-3\n");
}

#[test]
fn proc_exposes_the_boot_id_flatpak_reads() {
    let mut sys = new_sys();
    let pid = spawn_nop(&mut sys);
    let path = put(&mut sys, pid, "/proc/sys/kernel/random/boot_id");
    let fd = sc(&mut sys, pid, 257, &[(-100i64) as u64, path, 0]);
    assert!(fd >= 3, "open boot_id -> {fd}");
    let buf = put_bytes(&mut sys, pid, &[0u8; 64]);
    let n = sc(&mut sys, pid, 0, &[fd as u64, buf, 64]);
    assert_eq!(n, 37, "boot_id length");
    let id = sys.process_mut(pid).unwrap().mem.read_vec(buf, n as usize).unwrap();
    assert!(id.ends_with(b"\n"));
    assert!(id[..36].iter().enumerate().all(|(i, c)| if [8, 13, 18, 23].contains(&i) { *c == b'-' } else { c.is_ascii_hexdigit() }));
    let again = sc(&mut sys, pid, 257, &[(-100i64) as u64, path, 0]) as u64;
    assert_eq!(sc(&mut sys, pid, 0, &[again, buf, 64]), 37);
    assert_eq!(sys.process_mut(pid).unwrap().mem.read_vec(buf, 37).unwrap(), id, "the same for the whole life of the system");
}

#[test]
fn pid_namespace_renumbers_children_and_grandchildren() {
    let mut sys = new_sys();
    let pid = spawn_nop(&mut sys);
    let parent_pid = sc(&mut sys, pid, 39, &[]) as u32;
    assert_eq!(sc(&mut sys, pid, 272, &[0x2000_0000]), -1, "only with rights over the namespace");
    assert_eq!(sc(&mut sys, pid, 272, &[0x3000_0000]), 0, "unshare(CLONE_NEWUSER | CLONE_NEWPID)");
    let child = sc(&mut sys, pid, 57, &[]) as u32;
    assert!(child > 1);
    assert_eq!(sc(&mut sys, child, 39, &[]), 1, "namespace init");
    assert_eq!(sc(&mut sys, child, 110, &[]), 0, "init has no visible parent");
    // The unshare caller stays in the old namespace with its old pid.
    assert_eq!(sc(&mut sys, pid, 39, &[]), parent_pid as i64);
    // A grandchild is pid 2 and sees its parent as 1.
    assert_eq!(sc(&mut sys, child, 57, &[]), 2, "its parent knows it by the same number");
    let grand = sys.live_processes().map(|p| p.pid).max().unwrap();
    assert_eq!(sc(&mut sys, grand, 39, &[]), 2);
    assert_eq!(sc(&mut sys, grand, 110, &[]), 1);
    // /proc/<local>/ns/pid is addressable from inside the namespace.
    let p = put(&mut sys, grand, "/proc/2/ns/pid");
    let st = put(&mut sys, grand, &"\0".repeat(64));
    let n = sc(&mut sys, grand, 89, &[p, st, 64]);
    assert!(n > 5);
    let link = sys.process_mut(grand).unwrap().mem.read_vec(st, n as usize).unwrap();
    assert!(link.starts_with(b"pid:["), "got {:?}", String::from_utf8_lossy(&link));
}

#[test]
fn user_namespace_reports_zero_and_accepts_maps() {
    let mut sys = new_sys();
    let pid = spawn_nop(&mut sys);
    assert_eq!(sc(&mut sys, pid, 102, &[]), 1000, "uid outside");
    assert_eq!(sc(&mut sys, pid, 272, &[0x1000_0000]), 0, "unshare(CLONE_NEWUSER)");
    assert_eq!(sc(&mut sys, pid, 102, &[]), 65534, "nobody until the map is written");
    assert_eq!(sc(&mut sys, pid, 104, &[]), 65534);
    let path = put(&mut sys, pid, "/proc/self/uid_map");
    let fd = sc(&mut sys, pid, 257, &[(-100i64) as u64, path, 1]);
    assert!(fd >= 3, "open uid_map -> {fd}");
    let map = put(&mut sys, pid, "0 1000 1\n");
    assert_eq!(sc(&mut sys, pid, 1, &[fd as u64, map, 9]), 9);
    assert_eq!(sc(&mut sys, pid, 1, &[fd as u64, map, 9]), -1, "once");
    let fd = sc(&mut sys, pid, 257, &[(-100i64) as u64, path, 0]);
    let buf = put_bytes(&mut sys, pid, &[0u8; 32]);
    let n = sc(&mut sys, pid, 0, &[fd as u64, buf, 32]);
    let got = sys.process_mut(pid).unwrap().mem.read_vec(buf, n as usize).unwrap();
    assert_eq!(&got, b"0 1000 1\n");
    assert_eq!(sc(&mut sys, pid, 117, &[0, 0, 0]), 0, "setresuid");
    assert_eq!(sc(&mut sys, pid, 102, &[]), 0);
}

/// Firefox hands content pixels to the parent in a memfd that each process maps MAP_SHARED on its own
/// (the fd crosses by SCM_RIGHTS, so neither mapping is inherited). Writes on either side, to pages the
/// other side has or has not touched yet, must be visible to the other, also after ftruncate grows it.
#[test]
fn memfd_mapped_separately_by_two_processes_stays_coherent() {
    let mut sys = new_sys();
    let a = spawn_nop(&mut sys);
    let name = put(&mut sys, a, "shmem");
    let fd = sc(&mut sys, a, 319, &[name, 1]) as u64; // MFD_CLOEXEC
    assert_eq!(sc(&mut sys, a, 77, &[fd, 0x4000]), 0);
    let b = sc(&mut sys, a, 57, &[]) as u32; // fork: b inherits the fd, not a mapping
    let ma = sc(&mut sys, a, 9, &[0, 0x4000, 3, 1, fd, 0]) as u64;
    let mb = sc(&mut sys, b, 9, &[0, 0x4000, 3, 1, fd, 0]) as u64;
    let rd = |s: &mut LinSystem<loos_lin::fs::MemFs>, p: u32, at: u64| s.process_mut(p).unwrap().mem.read_u64(at).unwrap();
    sys.process_mut(b).unwrap().mem.write_u64(mb + 0x10, 0x1111).unwrap();
    assert_eq!(rd(&mut sys, a, ma + 0x10), 0x1111, "b -> a, page untouched by a");
    sys.process_mut(a).unwrap().mem.write_u64(ma + 0x3008, 0x2222).unwrap();
    assert_eq!(rd(&mut sys, b, mb + 0x3008), 0x2222, "a -> b, page untouched by b");
    sys.process_mut(b).unwrap().mem.write_u64(mb + 0x10, 0x3333).unwrap();
    assert_eq!(rd(&mut sys, a, ma + 0x10), 0x3333, "b -> a, page both touched");
    // A third, later mapping in a sees what is already there.
    let m2 = sc(&mut sys, a, 9, &[0, 0x4000, 1, 1, fd, 0]) as u64;
    assert_eq!(rd(&mut sys, a, m2 + 0x3008), 0x2222);
    sys.process_mut(b).unwrap().mem.write_u64(mb + 0x3008, 0x4444).unwrap();
    assert_eq!(rd(&mut sys, a, m2 + 0x3008), 0x4444, "read-only shared view follows writes");
    // What the CPU sees: after write faults on both sides every view maps the same physical page.
    for off in [0u64, 0x1000, 0x2000, 0x3000] {
        sys.process_mut(b).unwrap().mem.handle_fault(mb + off, true).unwrap();
        sys.process_mut(a).unwrap().mem.handle_fault(ma + off, true).unwrap();
        let pa = sys.process_mut(a).unwrap().mem.pte(ma + off).unwrap().0;
        assert_eq!(sys.process_mut(b).unwrap().mem.pte(mb + off).unwrap().0, pa, "page {off:#x}");
        assert_eq!(sys.process_mut(a).unwrap().mem.pte(m2 + off).unwrap().0, pa, "page {off:#x}");
    }
}

#[test]
fn task_manager_counters_track_io_fds_and_socket_owners() {
    let mut sys = new_sys();
    let pid = spawn_nop(&mut sys);
    // Regular-file I/O is counted per process; fds come and go with open/close.
    let path = put(&mut sys, pid, "/tmp/tm-counters");
    let fd = sc(&mut sys, pid, 257, &[(-100i64) as u64, path, 66, 0o644]);
    assert!(fd >= 3, "openat failed: {fd}");
    assert_eq!(sys.fd_count(pid), 4, "stdin/out/err + the file");
    let buf = put_bytes(&mut sys, pid, b"hello");
    assert_eq!(sc(&mut sys, pid, 1, &[fd as u64, buf, 5]), 5);
    assert_eq!(sys.process(pid).unwrap().io_write, 5);
    assert_eq!(sc(&mut sys, pid, 8, &[fd as u64, 0, 0]), 0, "lseek to start");
    let rb = put(&mut sys, pid, &"\0".repeat(8));
    assert_eq!(sc(&mut sys, pid, 0, &[fd as u64, rb, 5]), 5);
    assert_eq!(sys.process(pid).unwrap().io_read, 5);
    assert_eq!(sc(&mut sys, pid, 3, &[fd as u64]), 0);
    assert_eq!(sys.fd_count(pid), 3);
    assert_eq!(sys.process(pid).unwrap().io_write, 5, "counters survive close");
    // Socket ownership on the real stack: a bound UDP socket is attributed to its process,
    // and network traffic does not count as disk I/O. (Loopback TCP pairs are emulated
    // in-process by LinSystem and never reach the stack, so they own no stack handle.)
    struct TestNet(loos_net::stack::Stack);
    impl LinNet for TestNet {
        fn stack(&mut self) -> Option<&mut loos_net::stack::Stack> {
            Some(&mut self.0)
        }
        fn pump(&mut self, _now_ms: u64) {}
        fn dns_server(&self) -> Option<[u8; 4]> {
            None
        }
    }
    sys.attach_net(TestNet(loos_net::stack::Stack::new()));
    let srv_sa = put_bytes(&mut sys, pid, &sockaddr_in(18080));
    let us = sc(&mut sys, pid, 41, &[2, 2, 0]) as u64;
    assert!(us >= 3, "udp socket failed: {us}");
    assert_eq!(sc(&mut sys, pid, 49, &[us, srv_sa, 16]), 0, "bind");
    let owners = sys.socket_owners();
    assert!(owners.values().any(|&o| o == pid), "udp socket owned by pid {pid}: {owners:?}");
    assert!(owners.keys().all(|&(tcp, _)| !tcp), "udp handle keyed as udp: {owners:?}");
    assert_eq!(sys.sock_owner(5), Some(pid), "first created socket is this one");
    let cli = spawn_nop(&mut sys);
    let csa = put_bytes(&mut sys, cli, &sockaddr_in(18081));
    let c = sc(&mut sys, cli, 41, &[2, 2, 0]) as u64;
    assert!(c >= 3, "client udp socket failed: {c}");
    assert_eq!(sc(&mut sys, cli, 49, &[c, csa, 16]), 0, "client bind");
    let owners = sys.socket_owners();
    assert!(owners.values().any(|&o| o == cli), "client udp owned by {cli}: {owners:?}");
    let m = put(&mut sys, cli, "hello");
    let dst = put_bytes(&mut sys, cli, &sockaddr_in(18080));
    assert_eq!(sc(&mut sys, cli, 44, &[c, m, 5, 0, dst, 16]), 5, "sendto");
    assert_eq!(sys.process(cli).unwrap().io_write, 0, "network bytes are not disk writes");
    assert_eq!(sys.process(cli).unwrap().io_read, 0);
}

#[test]
fn mprotect_refuses_to_make_read_only_shared_file_mapping_writable() {
    use loos_lin::mem::{PAGE, PROT_READ};
    let mut sys = new_sys();
    let pid = spawn_nop(&mut sys);
    sys.fs.add_file("/tmp/ro", b"data", 0o444);
    let p = put(&mut sys, pid, "/tmp/ro");
    let fd = sc(&mut sys, pid, 257, &[(-100i64) as u64, p, 0]) as u64; // O_RDONLY
    assert!(fd >= 3);
    let a = sc(&mut sys, pid, 9, &[0, PAGE, PROT_READ as u64, 1, fd, 0]) as u64; // MAP_SHARED
    assert!(a > 0);
    assert_eq!(sc(&mut sys, pid, 10, &[a, PAGE, 3]), -EACCES);
    assert_eq!(sys.process(pid).unwrap().mem.prot_at(a), Some(PROT_READ));
    assert_eq!(sc(&mut sys, pid, 10, &[a, PAGE, PROT_READ as u64]), 0);
}

/// The calls bubblewrap makes to give a program a root of its own.
#[test]
fn a_sandbox_like_bubblewraps() {
    let mut sys = new_sys();
    let p = spawn_nop(&mut sys);
    for d in ["/usr", "/usr/bin", "/tmp", "/run"] {
        let _ = sys.fs.mkdir(d, 0o755);
    }
    sys.fs.create("/usr/bin/tool", 0o755).unwrap();
    sys.fs.create("/secret", 0o644).unwrap();
    fn s(sys: &mut LinSystem<loos_lin::fs::MemFs>, p: u32, t: &str) -> u64 {
        if t.is_empty() { 0 } else { put(sys, p, t) }
    }
    macro_rules! call { ($nr:expr, $($a:expr),*) => {{ let a = [$($a),*]; sc(&mut sys, p, $nr, &a) }} }
    macro_rules! mount { ($from:expr, $to:expr, $ty:expr, $fl:expr) => {{ let a = [s(&mut sys, p, $from), s(&mut sys, p, $to), s(&mut sys, p, $ty), $fl, 0]; assert_eq!(sc(&mut sys, p, 165, &a), 0, "mount {} {}", $from, $to) }} }
    macro_rules! path { ($nr:expr, $t:expr $(, $a:expr)*) => {{ let t = s(&mut sys, p, $t); call!($nr, t $(, $a)*) }} }
    let cwd = (-100i64) as u64;
    let proc_fd = { let t = s(&mut sys, p, "/proc"); call!(257, cwd, t, 0o10000000) } as u64;
    assert_eq!(call!(272, 0x7802_0000 | 0x1000_0000), 0, "unshare");
    mount!("", "/", "", 0x8c000);
    mount!("tmpfs", "/tmp", "tmpfs", 6);
    assert_eq!(path!(80, "/tmp"), 0);
    for d in ["newroot", "oldroot"] {
        assert_eq!(path!(83, d, 0o755), 0, "{d}");
    }
    mount!("newroot", "newroot", "", 0xc0ed_d000);
    let (a, b) = (s(&mut sys, p, "/tmp"), s(&mut sys, p, "oldroot"));
    assert_eq!(call!(155, a, b), 0, "first pivot");
    assert_eq!(path!(80, "/"), 0);
    assert_eq!(path!(83, "/newroot/usr", 0o755), 0);
    let root = path!(2, "/newroot", 0o10000000) as u64;
    let usr = { let t = s(&mut sys, p, "usr"); call!(257, root, t, 0o10000000) };
    mount!("/oldroot/usr", &format!("/oldroot/proc/self/fd/{usr}"), "", 0xd000);
    let info = { let t = s(&mut sys, p, "self/mountinfo"); call!(257, proc_fd, t, 0) } as u64;
    let buf = put_bytes(&mut sys, p, &[0; 1500]);
    let n = call!(0, info, buf, 1500);
    let text = String::from_utf8(sys.process_mut(p).unwrap().mem.read_vec(buf, n as usize).unwrap()).unwrap();
    assert!(text.contains(" /newroot/usr rw"), "{text}");
    mount!("none", "/newroot/usr", "", 0x20_9027);
    mount!("oldroot", "oldroot", "", 0x4_c000);
    assert_eq!(path!(166, "oldroot", 2), 0);
    let old = path!(2, "/", 0o200000) as u64;
    assert_eq!(path!(80, "/newroot"), 0);
    // --ro-bind-data: a file that only the mount keeps.
    for (at, text) in [("/data", "[Application]"), ("/newroot/.info", "")] {
        let f = path!(2, at, 0o101, 0o644) as u64;
        let b = put_bytes(&mut sys, p, text.as_bytes());
        assert_eq!((call!(1, f, b, text.len() as u64), call!(3, f)), (text.len() as i64, 0));
    }
    mount!("/data", "/newroot/.info", "", 0x1000);
    assert_eq!((path!(87, "/data"), path!(21, "/data", 0)), (0, -2));
    let dot = s(&mut sys, p, ".");
    assert_eq!(call!(155, dot, dot), 0, "second pivot");
    assert_eq!(call!(81, old), 0);
    assert_eq!(call!(166, dot, 2), 0, "umount the old root");
    assert_eq!(path!(80, "/"), 0);
    assert!(path!(2, "/usr/bin/tool", 0) > 2);
    assert_eq!(path!(2, "/usr/bin/tool", 1), -30, "read-only");
    assert_eq!(path!(2, "/usr/bin/tool", 0o301), -17, "there already");
    assert_eq!((path!(83, "/usr/new", 0o755), path!(83, "/usr/bin", 0o755)), (-30, -17));
    assert_eq!((path!(2, "/secret", 0), path!(2, "/../secret", 0), path!(2, "/oldroot", 0)), (-2, -2, -2));
    let info = path!(2, "/.info", 0) as u64;
    assert_eq!((call!(0, info, buf, 100), call!(3, info)), (13, 0), "the mount keeps the file");
    assert_eq!(path!(21, "/.info", 0), 0);
    assert_eq!(path!(83, "/own", 0o755), 0, "the rest is its own");
    assert!(sys.fs.lstat("/own").is_err());
}

