//! What happens when memory gets short. First files nobody maps go, those not used for the longest first; then pages of
//! programs that nobody touched for a while are compressed; and when that is not enough, the program with the most memory is
//! ended, and the desktop says so. A thread sees to the first two; the last also happens on the spot, for a program can use
//! up memory faster than the thread looks.
use crate::engine::{self, Engine};
use alloc::vec::Vec;
use kernel::thread::{self, Class, Job};
use kernel::user::unused_pages;
use kernel::{kprintln, memory};
use loos_lin::mem::Packer;
use loos_lin::sys::Pid;

/// How often the thread looks, in microseconds.
const LOOK_US: u32 = 500_000;
/// Pages compressed before others get the kernel: under a millisecond.
const AT_ONCE: usize = 8;
/// After a program was ended its memory takes a moment to come back.
const AGAIN_NS: u64 = 1_000_000_000;

pub(crate) fn start() -> Job<()> {
    thread::spawn("memory", Class::Background, || {
        while !thread::cancelled() {
            thread::sleep_us(LOOK_US);
            memory::keep_reserve();
            let (total, free) = memory::size();
            if free < total / 8 {
                let want = total / 6 - free;
                let freed = engine::get().map_or(0, |e| e.sys.trim_cache(want));
                if freed > 0 {
                    kprintln!("memory: {} MiB of {} free: let go of {} MiB of files", free >> 20, total >> 20, freed >> 20);
                }
            }
            if memory::size().1 < total / 16 {
                pack(total / 10);
            }
            if let Some(e) = engine::get() {
                e.end_biggest_if_full();
            }
        }
    })
}

/// Compresses what programs did not use since the last time, until `enough` bytes are free.
fn pack(enough: u64) {
    let pids: Vec<Pid> = engine::get().map_or_else(Vec::new, |e| e.sys.live_processes().map(|p| p.pid).collect());
    let (mut packer, mut packed, mut seen) = (Packer::default(), 0usize, 0usize);
    for pid in pids {
        let unused = engine::get().map_or_else(Vec::new, |e| e.unused(pid));
        seen += unused.len();
        for some in unused.chunks(AT_ONCE) {
            if thread::cancelled() || memory::size().1 >= enough {
                break;
            }
            packed += engine::get().map_or(0, |e| e.pack(pid, some, &mut packer));
            thread::pause();
        }
    }
    if packed > 0 {
        kprintln!("memory: compressed {} MiB of {} MiB that programs did not use lately", packed >> 8, seen >> 8);
    }
}

impl Engine {
    /// Pages of `pid` nobody used since the last call.
    fn unused(&mut self, pid: Pid) -> Vec<u64> {
        self.evict(kernel::smp::this_cpu(), pid);
        let mut out = Vec::new();
        if let Some(cr3) = self.sys.process(pid).and_then(|p| self.table(p.mem.id)) {
            unused_pages(cr3, &mut |va| out.push(va));
        }
        out
    }

    fn pack(&mut self, pid: Pid, pages: &[u64], packer: &mut Packer) -> usize {
        self.evict(kernel::smp::this_cpu(), pid);
        let Some(p) = self.sys.process_mut(pid).filter(|p| p.exit.is_none()) else { return 0 };
        pages.iter().filter(|va| p.mem.pack(**va, packer)).count()
    }

    /// Ends the program with the most memory if hardly any is left.
    pub(crate) fn end_biggest_if_full(&mut self) {
        let (total, free) = memory::size();
        if free >= total / 32 && !memory::is_out() || self.sys.now_ns < self.ended_ns + AGAIN_NS && self.ended_ns != 0 {
            return;
        }
        self.sys.trim_cache(total / 32);
        if memory::size().1 >= total / 16 {
            return;
        }
        let Some((pid, bytes)) = self.sys.biggest().filter(|b| b.1 > total / 64) else { return };
        let name = self.sys.process(pid).map_or_else(Default::default, |p| p.argv.first().map_or(p.exe.as_str(), |a| a.as_str()).rsplit('/').next().unwrap_or("").into());
        kprintln!("memory: full ({} MiB of {} free): ending {name} [{pid}], which has {} MiB", free >> 20, total >> 20, bytes >> 20);
        self.ended_ns = self.sys.now_ns.max(1);
        self.sys.ended_for_memory.push((name, bytes));
        self.sys.send_signal(pid, None, 9);
    }
}
