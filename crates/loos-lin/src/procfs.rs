//! The generated files of `/proc`, `/sys` and `/etc`.

use super::*;

const TICKS: u64 = 10_000_000; // USER_HZ = 100

impl<F: LinFs> LinSystem<F> {
    /// The process a `/proc/<pid>/...` path is about, and the rest of the path. `p` is the caller.
    pub(super) fn proc_of<'a>(&'a self, p: &'a Process, path: &'a str) -> Option<(&'a Process, &'a str)> {
        let rest = path.strip_prefix("/proc/")?;
        let (who, rest) = rest.split_once('/').unwrap_or((rest, ""));
        if who == "self" || who == "thread-self" {
            return Some((p, rest));
        }
        let pid: Pid = who.parse().ok()?;
        if pid == p.pid || pid == p.local_pid {
            return Some((p, rest));
        }
        self.procs.get(&self.pid_seen(p, pid)?).map(|q| (q, rest))
    }

    /// Contents of a generated file at `path`. A real `/etc/resolv.conf` takes precedence over the
    /// generated one (the user's or image's resolver configuration wins).
    pub(super) fn generated(&mut self, p: &Process, path: &str) -> Option<Vec<u8>> {
        if path == "/etc/resolv.conf" {
            if self.fs.lstat(path).is_ok() {
                return None;
            }
            let d = self.net.as_ref()?.dns_server()?;
            return Some(format!("nameserver {}.{}.{}.{}\n", d[0], d[1], d[2], d[3]).into_bytes());
        }
        if path.starts_with("/sys/") || path.starts_with("/proc/") {
            if path == "/proc/sys/kernel/random/uuid" {
                let (a, b) = (self.rand_u64(), self.rand_u64());
                return Some(format!("{:08x}-{:04x}-4{:03x}-8{:03x}-{:012x}\n", a >> 32, a >> 16 & 0xffff, a & 0xfff, b >> 52, b & 0xffff_ffff_ffff).into_bytes());
            }
            return self.system_file(p, path).or_else(|| self.gpu_file(path)).map(String::into_bytes).or_else(|| self.process_file(p, path));
        }
        None
    }

    /// Bytes of memory: all, and free.
    fn memory_kb(&self) -> (u64, u64) {
        (self.memory.0 / 1024, self.memory.1 / 1024)
    }

    fn system_file(&self, p: &Process, path: &str) -> Option<String> {
        let up = self.now_ns / TICKS;
        let cpus = u64::from(self.cpus.max(1));
        Some(match path {
            "/proc/cpuinfo" => {
                let mut s = String::new();
                for c in 0..cpus {
                    s += &format!("processor\t: {c}\n{}\n", self.cpu_text.replace("$CPUS", &cpus.to_string()));
                }
                s
            }
            "/sys/devices/system/cpu/online" | "/sys/devices/system/cpu/present" | "/sys/devices/system/cpu/possible" => {
                if cpus == 1 { "0\n".into() } else { format!("0-{}\n", cpus - 1) }
            }
            "/proc/meminfo" => {
                let (total, free) = self.memory_kb();
                let cached: usize = self.page_cache.values().map(|b| b.borrow().resident()).sum();
                format!("MemTotal: {total:>15} kB\nMemFree: {free:>16} kB\nMemAvailable: {free:>11} kB\nBuffers: {:>16} kB\nCached: {:>17} kB\nSwapCached: {:>13} kB\nSwapTotal: {:>14} kB\nSwapFree: {:>15} kB\nShmem: {:>18} kB\n", 0, cached * 4, 0, 0, 0, 0)
            }
            "/proc/version" => "Linux version 6.12.0-loos (loos@loos) #1 SMP LoOS\n".into(),
            "/proc/uptime" => format!("{}.{:02} {}.{:02}\n", up / 100, up % 100, self.idle_ns / TICKS / 100, self.idle_ns / TICKS % 100),
            "/proc/loadavg" => {
                let run = self.threads.values().filter(|t| t.state == TState::Runnable).count();
                format!("{run}.00 {run}.00 {run}.00 {run}/{} {}\n", self.threads.len(), self.next_id)
            }
            "/proc/stat" => {
                let user: u64 = self.procs.values().chain(core::iter::once(p)).map(|q| q.cpu_ns).sum::<u64>() / TICKS;
                let idle = (up * cpus).saturating_sub(user);
                let mut s = format!("cpu  {user} 0 0 {idle} 0 0 0 0 0 0\n");
                for c in 0..cpus {
                    s += &format!("cpu{c} {} 0 0 {} 0 0 0 0 0 0\n", user / cpus, idle / cpus);
                }
                s + &format!("intr 0\nctxt 0\nbtime {}\nprocesses {}\nprocs_running 1\nprocs_blocked 0\n", self.epoch_base_s, self.next_id)
            }
            "/proc/mounts" | "/etc/mtab" if !p.mnt_ns.borrow().is_empty() => p.mnt_ns.borrow().text(true),
            "/proc/mounts" | "/etc/mtab" => mounts(),
            "/proc/filesystems" => "nodev\tproc\nnodev\tsysfs\nnodev\ttmpfs\nnodev\tdevtmpfs\nnodev\tdevpts\n\tbtrfs\n".into(),
            "/proc/cmdline" => "quiet\n".into(),
            "/proc/net/dev" => "Inter-|   Receive                                                |  Transmit\n face |bytes    packets errs drop fifo frame compressed multicast|bytes    packets errs drop fifo colls carrier compressed\n    lo:       0       0    0    0    0     0          0         0        0       0    0    0    0     0       0          0\n".into(),
            "/proc/net/tcp" | "/proc/net/udp" | "/proc/net/tcp6" | "/proc/net/udp6" => "  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode\n".into(),
            "/proc/net/if_inet6" => "00000000000000000000000000000001 01 80 10 80       lo\n".into(),
            "/proc/sys/kernel/random/boot_id" => {
                let e = self.epoch_base_s;
                format!("{:08x}-10f5-4000-8000-{:012x}\n", e as u32, e)
            }
            "/proc/sys/kernel/random/entropy_avail" | "/proc/sys/kernel/random/poolsize" => "256\n".into(),
            "/proc/sys/kernel/osrelease" => "6.12.0-loos\n".into(),
            "/proc/sys/kernel/ostype" => "Linux\n".into(),
            "/proc/sys/kernel/hostname" => format!("{}\n", p.hostname),
            "/proc/sys/kernel/overflowuid" | "/proc/sys/kernel/overflowgid" => "65534\n".into(),
            "/proc/sys/kernel/pid_max" => "4194304\n".into(),
            "/proc/sys/kernel/threads-max" => "126000\n".into(),
            "/proc/sys/kernel/cap_last_cap" => "40\n".into(),
            "/proc/sys/kernel/ngroups_max" => "65536\n".into(),
            "/proc/sys/kernel/shmmax" => "18446744073692774399\n".into(),
            "/proc/sys/kernel/core_pattern" => "core\n".into(),
            "/proc/sys/kernel/yama/ptrace_scope" => "1\n".into(),
            "/proc/sys/kernel/perf_event_paranoid" => "2\n".into(),
            "/proc/sys/vm/overcommit_memory" => "1\n".into(),
            "/proc/sys/vm/max_map_count" => "1048576\n".into(),
            "/proc/sys/vm/swappiness" => "0\n".into(),
            "/proc/sys/fs/file-max" | "/proc/sys/fs/nr_open" => "1048576\n".into(),
            "/proc/sys/fs/pipe-max-size" => "1048576\n".into(),
            "/proc/sys/fs/inotify/max_user_watches" => "524288\n".into(),
            "/proc/sys/fs/inotify/max_user_instances" => "8192\n".into(),
            "/proc/sys/fs/inotify/max_queued_events" => "16384\n".into(),
            "/proc/sys/net/core/somaxconn" => "4096\n".into(),
            "/proc/sys/user/max_user_namespaces" => format!("{}\n", p.user_limit),
            "/proc/sys/kernel/unprivileged_userns_clone" => "1\n".into(),
            "/sys/fs/cgroup/cgroup.controllers" => "\n".into(),
            "/sys/kernel/mm/transparent_hugepage/enabled" => "always madvise [never]\n".into(),
            _ => return None,
        })
    }

    fn process_file(&self, p: &Process, path: &str) -> Option<Vec<u8>> {
        let (q, rest) = self.proc_of(p, path)?;
        // /proc/PID/task/TID/file and /proc/thread-self/file are the thread's; its process's otherwise.
        let (thread, rest) = match rest.strip_prefix("task/").and_then(|r| r.split_once('/')) {
            Some((t, r)) => (t.parse::<Pid>().ok().filter(|t| q.threads.contains(t))?, r),
            None => (q.pid, rest),
        };
        let own = self.threads.get(&thread).map_or("", |t| t.name.as_str());
        let comm: String = if own.is_empty() { q.exe.rsplit('/').next().unwrap_or("") } else { own }.chars().take(15).collect();
        let running = self.threads.get(&thread).is_some_and(|t| t.state == TState::Runnable) || q.pid == p.pid;
        let state = if q.exit.is_some() { 'Z' } else if q.stopped { 'T' } else if running { 'R' } else { 'S' };
        let tty = q.ctty.filter(|&i| i != 0);
        let text = match rest {
            "maps" => q.mem.maps(),
            "smaps" | "smaps_rollup" => {
                let rss = q.mem.resident_pages() * 4;
                format!("00400000-7ffffffff000 ---p 00000000 00:00 0 [rollup]\nRss: {rss:>16} kB\nPss: {rss:>16} kB\nPrivate_Dirty: {rss:>6} kB\n")
            }
            "cmdline" => q.argv.iter().map(|a| format!("{a}\0")).collect(),
            "comm" => format!("{comm}\n"),
            "environ" => q.env.iter().map(|a| format!("{a}\0")).collect(),
            "status" => {
                let (rss, size) = (q.mem.resident_pages() as u64 * 4, q.mem.mapped() / 1024);
                let name = match state { 'R' => "running", 'Z' => "zombie", 'T' => "stopped", _ => "sleeping" };
                let tracer = 0;
                let (nnp, mode) = self.threads.get(&thread).map_or((0, 0), |t| (u32::from(t.no_new_privs), t.seccomp.mode()));
                let (eff, prm) = q.caps;
                let (pend, mask) = self.threads.get(&thread).map_or((0, 0), |t| (t.pending, t.sigmask));
                let sigs = |h: fn(u64) -> bool| (1..65).filter(|&s| h(q.acts.get(s).map_or(0, |a| a.handler))).fold(0u64, |m, s| m | 1 << (s - 1));
                format!(
                    "Name:\t{comm}\nUmask:\t{:04o}\nState:\t{state} ({name})\nTgid:\t{}\nNgid:\t0\nPid:\t{}\nPPid:\t{}\nTracerPid:\t{tracer}\nUid:\t{u}\t{u}\t{u}\t{u}\nGid:\t{g}\t{g}\t{g}\t{g}\nFDSize:\t{}\nGroups:\t{g}\nVmPeak:\t{size:>8} kB\nVmSize:\t{size:>8} kB\nVmHWM:\t{rss:>8} kB\nVmRSS:\t{rss:>8} kB\nRssAnon:\t{rss:>8} kB\nRssFile:\t       0 kB\nVmData:\t{rss:>8} kB\nVmStk:\t     132 kB\nVmSwap:\t       0 kB\nThreads:\t{}\nSigPnd:\t{pend:016x}\nShdPnd:\t{:016x}\nSigBlk:\t{mask:016x}\nSigIgn:\t{:016x}\nSigCgt:\t{:016x}\nCapInh:\t0000000000000000\nCapPrm:\t{prm:016x}\nCapEff:\t{eff:016x}\nCapBnd:\t0000000000000000\nCapAmb:\t0000000000000000\nNoNewPrivs:\t{nnp}\nSeccomp:\t{mode}\nCpus_allowed:\t{:x}\nCpus_allowed_list:\t0-{}\nvoluntary_ctxt_switches:\t0\nnonvoluntary_ctxt_switches:\t0\n",
                    q.umask, self.pid_for(p, q.pid), if thread == q.pid { self.pid_for(p, q.pid) } else { thread }, self.pid_for(p, q.ppid), q.fds.len().next_power_of_two().max(64), q.threads.len(), q.pending, sigs(|h| h == 1), sigs(|h| h > 1), (1u128 << self.cpus.clamp(1, 64)) - 1, self.cpus.max(1) - 1, u = q.uid, g = q.gid
                )
            }
            "stat" => {
                // All 52 fields, as proc(5) lists them.
                let (vsize, rss) = (q.mem.mapped(), q.mem.resident_pages());
                let cpu = if thread == q.pid { q.cpu_ns } else { self.threads.get(&thread).map_or(0, |t| t.cpu_ns) } / TICKS;
                let id = if thread == q.pid { self.pid_for(p, q.pid) } else { thread };
                let f = format!(
                    "{id} ({comm}) {state} {} {} {} {} {} 4194304 0 0 0 0 {cpu} 0 {} 0 {} {} {} 0 {} {vsize} {rss} 18446744073709551615",
                    self.pid_for(p, q.ppid), self.pid_for(p, q.pgid), self.pid_for(p, q.sid), tty.map_or(0, |i| 136 << 8 | i), tty.map_or(-1, |i| i64::from(self.pid_for(p, self.ttys[i].fg))), q.child_ns / TICKS, 20 + q.nice, q.nice, q.threads.len(), q.start_ns / TICKS
                );
                f + &" 0".repeat(52 - 25) + "\n"
            }
            "statm" => {
                let rss = q.mem.resident_pages();
                format!("{} {rss} 0 0 0 {rss} 0\n", q.mem.mapped() / PAGE)
            }
            "limits" => {
                let mut s = String::from("Limit                     Soft Limit           Hard Limit           Units     \n");
                for (i, name, unit) in [(0, "Max cpu time", "seconds"), (1, "Max file size", "bytes"), (2, "Max data size", "bytes"), (3, "Max stack size", "bytes"), (4, "Max core file size", "bytes"), (5, "Max resident set", "bytes"), (6, "Max processes", "processes"), (7, "Max open files", "files"), (8, "Max locked memory", "bytes"), (9, "Max address space", "bytes"), (10, "Max file locks", "locks"), (11, "Max pending signals", "signals"), (12, "Max msgqueue size", "bytes"), (13, "Max nice priority", ""), (14, "Max realtime priority", ""), (15, "Max realtime timeout", "us")] {
                    let v = |v: u64| if v == u64::MAX { "unlimited".to_string() } else { v.to_string() };
                    let (soft, hard) = q.limit(i);
                    s += &format!("{name:<25} {:<20} {:<20} {unit:<10}\n", v(soft), v(hard));
                }
                s
            }
            "mounts" | "mountinfo" if !q.mnt_ns.borrow().is_empty() => q.mnt_ns.borrow().text(rest == "mounts"),
            "mounts" => mounts(),
            "mountinfo" => "21 1 0:20 / / rw,relatime shared:1 - btrfs /dev/root rw\n22 21 0:21 / /proc rw,nosuid,nodev,noexec,relatime shared:2 - proc proc rw\n23 21 0:22 / /dev rw,nosuid shared:3 - devtmpfs devtmpfs rw\n24 23 0:23 / /dev/pts rw,nosuid,noexec,relatime shared:4 - devpts devpts rw\n25 23 0:24 / /dev/shm rw,nosuid,nodev shared:5 - tmpfs tmpfs rw\n26 21 0:25 / /tmp rw,nosuid,nodev shared:6 - tmpfs tmpfs rw\n27 21 0:26 / /run rw,nosuid,nodev shared:7 - tmpfs tmpfs rw\n".into(),
            "cgroup" => "0::/\n".into(),
            "io" => format!("rchar: {r}\nwchar: {w}\nsyscr: 0\nsyscw: 0\nread_bytes: {r}\nwrite_bytes: {w}\ncancelled_write_bytes: 0\n", r = q.io_read, w = q.io_write),
            "oom_score" | "oom_score_adj" | "loginuid" | "sessionid" => "0\n".into(),
            "wchan" => match self.threads.get(&q.pid).map(|t| &t.state) {
                Some(TState::Blocked { wait, .. }) => format!("{wait:?}"),
                _ => "0".into(),
            },
            "schedstat" => format!("{} 0 0\n", q.cpu_ns),
            "auxv" => return Some(q.auxv.iter().flat_map(|(k, v)| [k.to_le_bytes(), v.to_le_bytes()]).flatten().collect()),
            "uid_map" => map_text(&q.uid_map),
            "gid_map" => map_text(&q.gid_map),
            "setgroups" => if q.setgroups { "allow\n" } else { "deny\n" }.into(),
            _ => match rest.strip_prefix("fdinfo/") {
                Some(n) => {
                    let f = q.fds.get(&n.parse().ok()?)?.file.borrow();
                    format!("pos:\t{}\nflags:\t0{:o}\nmnt_id:\t21\n", f.off, f.flags)
                }
                None => return None,
            },
        };
        Some(text.into_bytes())
    }
}

fn mounts() -> String {
    "/dev/root / btrfs rw,relatime 0 0\nproc /proc proc rw,nosuid,nodev,noexec,relatime 0 0\ndevtmpfs /dev devtmpfs rw,nosuid 0 0\ndevpts /dev/pts devpts rw,nosuid,noexec,relatime 0 0\ntmpfs /dev/shm tmpfs rw,nosuid,nodev 0 0\ntmpfs /tmp tmpfs rw,nosuid,nodev 0 0\ntmpfs /run tmpfs rw,nosuid,nodev 0 0\n".into()
}
