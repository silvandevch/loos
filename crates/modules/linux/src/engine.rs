//! Runs programs on the processors, for the kernel's loop ([`kernel::smp::Runner`]). Every processor does the same: it takes
//! the kernel lock, serves what its program trapped for (a system call, a page fault, the end of its time slice), takes the
//! next thread, and goes back to ring 3 without the lock. Nothing is handed to another processor. The boot processor joins
//! in while the desktop has nothing to do.
//!
//! Everything in [`Engine`] is protected by the kernel lock ([`kernel::klock`]).
//!
//! **Address spaces on several processors.** A processor in ring 3 may use translations it has cached. Before pages of a
//! process go away or change, [`Engine::evict`] makes the others running it leave ring 3; they cannot return before this
//! processor lets go of the lock, and load the new state when they do.

use alloc::boxed::Box;
use alloc::collections::{BTreeMap, BTreeSet};
use alloc::string::String;
use alloc::vec::Vec;
use core::cell::UnsafeCell;
use core::sync::atomic::{AtomicBool, Ordering};
use kernel::smp::{self, MAX_CPU};
use kernel::{klock, thread};
use kernel::user::{frame_of, free_pml4, load_segments, map_page, new_pml4, protect_user, rdmsr, rdtsc, read_cr2, reset_user, run_user_keep, save_fpu, segments, tags, KEEP_TLB, MSR_FS_BASE, MSR_KERNEL_GS_BASE, VEC_SYSCALL32, VEC_TICK};
use loos_lin::sys::{Delivery, LinSystem, Pid, Seccomp, Segments, Sys, USER_CS, USER_CS32};
use loos_prism::Prism;
use loos_vfs::Vfs;

/// Time slice of a thread (Linux's desktop scheduler granularity is a few milliseconds).
const SLICE_US: u32 = 4000;
const SYSCALL: u64 = 0x100;
const SCHED_YIELD: u64 = 24;
const IOCTL: u64 = 16;
/// Pages mapped around a read fault, if they are in memory.
const AROUND: u64 = 16;

extern "C" {
    fn user_timer_arm_cpu(cpu: u32, us: u32);
    fn user_timer_eoi_cpu(cpu: u32);
    fn time_us() -> u64;
    fn time_cycles_per_us() -> u64;
}

/// Set under the lock before a processor goes to ring 3, cleared when it is back.
static IN_USER: [AtomicBool; MAX_CPU] = [const { AtomicBool::new(false) }; MAX_CPU];
/// The boot processor was woken for the desktop and has not come round yet.
static DESKTOP_TOLD: AtomicBool = AtomicBool::new(false);
static STOP: AtomicBool = AtomicBool::new(false);

struct Cell(UnsafeCell<Option<Box<Engine>>>);
// SAFETY: accessed with the kernel lock held.
unsafe impl Sync for Cell {}
static ENGINE: Cell = Cell(UnsafeCell::new(None));

/// The engine, if programs have run. The caller holds the kernel lock and drops the reference before letting it go.
pub(crate) fn get() -> Option<&'static mut Engine> {
    // SAFETY: see above.
    unsafe { (*ENGINE.0.get()).as_deref_mut() }
}

/// What [`Engine::load`] found.
#[derive(PartialEq, Eq)]
enum Next {
    /// The thread is ready for ring 3.
    Go,
    /// It cannot run now.
    Another,
    /// It ran, in the interpreter: others get the lock before more happens.
    Pause,
}

/// Address spaces a processor keeps in its TLB.
const TAGS: usize = 6;

/// The page tables of an address space.
struct Tables {
    cr3: u64,
    /// The `UserMem::version` they are for.
    version: u64,
    /// How often something that was there changed: what a TLB has from before is wrong.
    changes: u64,
}

/// What a processor is doing.
#[derive(Clone, Copy, Default)]
struct Cpu {
    /// The thread whose registers are in its frame, and its process.
    thread: Option<(Pid, Pid)>,
    /// The address space it last went to ring 3 in.
    space: u64,
    /// The thread's FPU state is in the processor's registers (it is saved only when somebody else needs them, or it).
    fpu: bool,
    /// The segments and bases of FS and GS that are loaded, if they are its thread's.
    segments: Option<(Segments, u64, u64)>,
    /// The address spaces whose translations are in the TLB, with their [`Tables::changes`], by tag - 1; and the next to go.
    tlb: [(u64, u64); TAGS],
    next_tag: usize,
    /// When the thread's slice ends, on the Linux clock.
    slice_end: u64,
    /// Microseconds to set the timer to before the thread runs, if it is a new slice. In a virtual machine that takes longer
    /// than most of what is done with the lock, so it waits until that is free.
    arm: u32,
    /// TSC when it entered ring 3.
    entered: u64,
    /// When the processor is wanted for something else, on the Linux clock.
    until: u64,
}

/// Counters since the last report.
#[derive(Clone, Copy, Default)]
pub(crate) struct Counters {
    pub(crate) syscalls: u64,
    pub(crate) faults: u64,
    pub(crate) switches: u64,
    pub(crate) evictions: u64,
    /// Time in page faults, TSC cycles.
    fault_cycles: u64,
    /// Time processors waited for the kernel lock, and time in evictions, TSC cycles.
    waited: u64,
    evicting: u64,
    /// Time for bringing the clock up to date, choosing the next thread, and telling the others, TSC cycles.
    ticking: u64,
    choosing: u64,
    publishing: u64,
}

pub(crate) struct Engine {
    pub(crate) sys: LinSystem<Vfs>,
    /// LoOS Prism: macOS (Mach-O) processes living in `sys`.
    pub(crate) prism: Prism,
    /// By address space (`UserMem::id`).
    tables: BTreeMap<u64, Tables>,
    cpus: [Cpu; MAX_CPU],
    /// Processors there are.
    online: usize,
    /// The Linux clock: nanoseconds per TSC tick (32.32 fixed point) and the TSC when it read zero.
    mult: u64,
    tsc0: u64,
    pub(crate) counters: Counters,
    /// Calls by system call number, their TSC cycles, and those of the longest.
    calls: Box<[(u32, u64, u64); 512]>,
    /// The same for `ioctl` by request.
    ioctls: BTreeMap<u32, (u32, u64, u64)>,
    /// Since the last look at how much memory is left.
    events: u32,
    /// When a program was last ended for its memory, on the Linux clock.
    pub(crate) ended_ns: u64,
    relief: Option<kernel::thread::Job<()>>,
    /// Places in programs where slices ended, and how often.
    samples: BTreeMap<String, u32>,
}

/// Nanoseconds per TSC tick in 32.32 fixed point: the kernel clock's own measure, so that the two never drift apart.
fn tsc_mult() -> u64 {
    // SAFETY: plain C accessor.
    (1000 << 32) / unsafe { time_cycles_per_us() }.max(1)
}

/// System calls that take pages away from the process, or permissions on them.
fn takes_pages(nr: u64, a: &[u64; 6]) -> bool {
    match nr {
        // mprotect, munmap, mremap, brk, shmat, shmdt, execve, exit_group, membarrier
        10 | 11 | 25 | 30 | 67 | 59 | 231 | 324 => true,
        12 => a[0] != 0,
        9 => a[3] & 0x10 != 0,             // MAP_FIXED replaces what is there
        28 => matches!(a[2], 4 | 8 | 9),   // MADV_DONTNEED, FREE, REMOVE
        56 => a[0] & 0x1_0000 == 0,        // a fork makes everything copy-on-write
        57 | 58 | 435 => true,
        _ => false,
    }
}
/// System calls that read or replace the thread's FPU state.
fn needs_fpu(nr: u64) -> bool {
    matches!(nr, 15 | 56 | 57 | 58 | 59 | 435)
}

impl Engine {
    /// The engine, made on first use.
    pub(crate) fn start(make: impl FnOnce() -> LinSystem<Vfs>) -> &'static mut Self {
        // SAFETY: the caller holds the kernel lock.
        let slot = unsafe { &mut *ENGINE.0.get() };
        if slot.is_none() {
            kernel::user::init();
            let mut e = Box::new(Engine { sys: make(), prism: Prism::new(), tables: BTreeMap::new(), cpus: [Cpu::default(); MAX_CPU], online: smp::online().min(MAX_CPU), mult: tsc_mult(), tsc0: rdtsc(), counters: Counters::default(), calls: Box::new([(0, 0, 0); 512]), ioctls: BTreeMap::new(), samples: BTreeMap::new(), events: 0, ended_ns: 0, relief: None });
            // Programs read the clock without a system call: one formula for as long as the system runs.
            e.sys.set_clock_page(e.tsc0, e.mult);
            *slot = Some(e);
            STOP.store(false, Ordering::Release);
            smp::set_runner(Some(&PROCESSORS));
            slot.as_mut().unwrap().relief = Some(crate::relief::start());
            kernel::kprintln!("lin: programs run on {} processors", smp::online().min(MAX_CPU));
        }
        slot.as_deref_mut().unwrap()
    }

    /// Where the time went since the last report, for the log: totals, and the system calls that took the most.
    pub(crate) fn report(&mut self) -> String {
        let text = self.summary();
        self.counters = Counters::default();
        self.calls.fill((0, 0, 0));
        self.ioctls.clear();
        let mut hot: Vec<(String, u32)> = core::mem::take(&mut self.samples).into_iter().collect();
        hot.sort_by_key(|h| core::cmp::Reverse(h.1));
        let hot: Vec<String> = hot.iter().take(6).map(|(at, n)| alloc::format!("{at} {n}x")).collect();
        text + "; busy in " + &hot.join(", ")
    }

    fn summary(&self) -> String {
        let c = &self.counters;
        let ms = |cycles| self.ns(cycles) / 1_000_000;
        let mut top: Vec<(usize, u32, u64, u64)> = self.calls.iter().enumerate().filter(|(_, c)| c.0 > 0).map(|(nr, c)| (nr, c.0, c.1, c.2)).collect();
        top.sort_by_key(|t| core::cmp::Reverse(t.2));
        let top: Vec<String> = top.iter().take(8).map(|(nr, n, cycles, longest)| alloc::format!("{}#{nr} {n}x {} ms (longest {} us)", loos_lin::syscalls_generated::syscall_name(*nr as u64), ms(*cycles), self.ns(*longest) / 1000)).collect();
        let mut ioctls: Vec<(&u32, &(u32, u64, u64))> = self.ioctls.iter().collect();
        ioctls.sort_by_key(|t| core::cmp::Reverse(t.1 .1));
        let ioctls: Vec<String> = ioctls.iter().take(6).map(|(nr, (n, cycles, longest))| alloc::format!("{nr:#x} {n}x {} ms (longest {} us)", ms(*cycles), self.ns(*longest) / 1000)).collect();
        let held = klock::held().map(|(all, longest)| alloc::format!("{} ms (longest {})", ms(all), ms(longest)));
        alloc::format!("lock held for the desktop {}, threads {}, programs {}, of that {} ms evicting; {} system calls, {} faults in {} ms, {} switches, {} evictions, {} ms waiting for the kernel; clock {} ms, choosing {} ms, publishing {} ms; {}; ioctls {}", held[0], held[1], held[2], ms(c.evicting), c.syscalls, c.faults, ms(c.fault_cycles), c.switches, c.evictions, ms(c.waited), ms(c.ticking), ms(c.choosing), ms(c.publishing), top.join(", "), ioctls.join(", "))
    }

    fn ns(&self, cycles: u64) -> u64 {
        ((u128::from(cycles) * u128::from(self.mult)) >> 32) as u64
    }

    /// Brings the Linux clock up to date and fires what is due.
    pub(crate) fn tick(&mut self) -> u64 {
        let t0 = rdtsc();
        let now = self.ns(rdtsc().wrapping_sub(self.tsc0));
        self.sys.advance(now.saturating_sub(self.sys.now_ns));
        self.counters.ticking += rdtsc().wrapping_sub(t0);
        now
    }

    // ---------------------------------------------------------------- other processors

    /// Makes every other processor that runs in `pid`'s memory leave ring 3.
    pub(crate) fn evict(&mut self, me: usize, pid: Pid) {
        if let Some(space) = self.sys.process(pid).map(|p| p.mem.id) {
            self.evict_space(me, space);
        }
    }

    fn evict_space(&mut self, me: usize, space: u64) {
        let others: Vec<usize> = (0..self.online).filter(|&c| c != me && self.cpus[c].space == space && IN_USER[c].load(Ordering::Acquire)).collect();
        if others.is_empty() {
            return;
        }
        self.counters.evictions += 1;
        let t0 = rdtsc();
        others.iter().for_each(|&c| smp::interrupt_user(c));
        for c in others {
            let mut spins = 0u32;
            while IN_USER[c].load(Ordering::Acquire) {
                core::hint::spin_loop();
                spins += 1;
                if spins % 4096 == 0 {
                    smp::interrupt_user(c); // it was not in ring 3 yet when the first one came
                }
            }
        }
        self.counters.evicting += rdtsc().wrapping_sub(t0);
    }

    /// Before the lock is let go: processors whose process changed under them come back in, those whose thread has a
    /// signal look at it, and sleeping ones wake up for threads that have nobody to run them.
    fn publish(&mut self, me: usize) {
        for c in 0..self.online {
            let Some((_, pid)) = self.cpus[c].thread.filter(|_| c != me) else { continue };
            let space = self.cpus[c].space;
            let changed = match self.sys.process(pid) {
                Some(p) => p.mem.stale || p.mem.id != space || self.tables.get(&space).is_some_and(|t| t.version != p.mem.version),
                None => true,
            };
            if changed {
                self.evict_space(me, space);
            }
        }
        for tid in self.sys.take_pokes() {
            if let Some(c) = (0..self.online).find(|&c| c != me && self.cpus[c].thread.is_some_and(|t| t.0 == tid)) {
                smp::interrupt_user(c);
            }
        }
        if me != 0 && !DESKTOP_TOLD.load(Ordering::Relaxed) && self.sys.desktop_news() {
            DESKTOP_TOLD.store(true, Ordering::Relaxed);
            smp::wake_later(0); // the desktop shows it now rather than at its next step
        }
        let (any, bound) = self.sys.waiting();
        // Everybody is busy: whoever runs a thread that had much more than the first in the queue looks again.
        if any > 0 && self.sys.front_waits() && !smp::somebody_idle() {
            let had = |c: usize| self.cpus[c].thread.filter(|t| c != me && IN_USER[c].load(Ordering::Acquire) && self.sys.should_yield(c as u8, t.0, false));
            if let Some(c) = (0..self.online).find(|&c| had(c).is_some()) {
                smp::interrupt_user(c);
            }
        }
        smp::programs(any, bound, self.due_us());
    }

    /// When the Linux clock next has something to do, on the kernel's microsecond clock.
    fn due_us(&self) -> u64 {
        match self.sys.next_due() {
            u64::MAX => u64::MAX,
            due => {
                // SAFETY: monotonic clock.
                let now = unsafe { time_us() };
                now + due.saturating_sub(self.sys.now_ns).div_ceil(1000)
            }
        }
    }

    // ---------------------------------------------------------------- page tables

    /// The page tables of an address space, as they are.
    pub(crate) fn table(&self, space: u64) -> Option<u64> {
        self.tables.get(&space).map(|t| t.cr3)
    }

    /// The page tables of `pid`, up to date. 0 when out of memory.
    fn tables_of(&mut self, me: usize, pid: Pid) -> u64 {
        let Some(p) = self.sys.process(pid) else { return 0 };
        let (space, version) = (p.mem.id, p.mem.version);
        if p.mem.stale || self.tables.get(&space).is_some_and(|t| t.version != version) {
            self.evict(me, pid); // before anything they may be using changes
        }
        let p = self.sys.process_mut(pid).unwrap();
        let protect = core::mem::take(&mut p.mem.protect_all);
        let remap = p.mem.take_remap();
        let t = match self.tables.get_mut(&space) {
            Some(t) => t,
            None => {
                let cr3 = new_pml4() as u64;
                if cr3 == 0 {
                    return 0;
                }
                self.tables.entry(space).or_insert(Tables { cr3, version, changes: 0 })
            }
        };
        let cr3 = t.cr3;
        t.changes += u64::from(t.version != version || protect || !remap.is_empty());
        if t.version != version {
            // Another program, or too much changed to follow: pages come back as they are used.
            t.version = version;
            reset_user(cr3);
            return cr3;
        }
        if protect {
            protect_user(cr3);
        }
        for va in remap {
            let (pa, prot) = p.mem.pte(va).unwrap_or((0, 0));
            if !map_page(cr3 as *mut u64, va, pa, prot) {
                return 0;
            }
        }
        cr3
    }

    /// CR3 for the address space `space` on processor `me`, with a tag if there are such.
    fn tagged(&mut self, me: usize, space: u64, cr3: u64) -> u64 {
        let Some(changes) = self.tables.get(&space).map(|t| t.changes).filter(|_| tags()) else { return cr3 };
        let c = &mut self.cpus[me];
        let tag = c.tlb.iter().position(|t| t.0 == space).unwrap_or_else(|| {
            c.next_tag = (c.next_tag + 1) % TAGS;
            c.next_tag
        });
        let same = core::mem::replace(&mut c.tlb[tag], (space, changes)) == (space, changes);
        cr3 | (tag as u64 + 1) | if same { KEEP_TLB } else { 0 }
    }

    /// Frees the tables of address spaces that nobody has any more.
    fn sweep_tables(&mut self) {
        let used: BTreeSet<u64> = self.sys.live_processes().map(|p| p.mem.id).collect();
        self.tables.retain(|space, t| {
            let alive = used.contains(space);
            if !alive {
                free_pml4(t.cr3);
            }
            alive
        });
    }

    /// A page fault: true if the program can go on.
    fn page_fault(&mut self, me: usize, pid: Pid, error: u64, at: u64) -> bool {
        let Some(p) = self.sys.process_mut(pid) else { return true };
        let Some((va, pa, prot)) = p.mem.handle_fault_kind(at, error & 2 != 0, error & 0x10 != 0) else { return false };
        // A page that was there and is now another one (copy-on-write): others may still see the old one.
        let replaced = error & 1 != 0;
        let mut around = Vec::new();
        if error & 1 == 0 {
            // What is there already around a read; what came along behind a write.
            let from = if error & 2 == 0 { (va & !(AROUND * 4096 - 1)).max(4096) } else { va };
            around.extend((0..AROUND).map(|i| from + i * 4096).filter(|v| *v != va).filter_map(|v| p.mem.pte(v).map(|e| (v, e))));
        }
        let cr3 = self.tables_of(me, pid);
        if cr3 == 0 {
            return false;
        }
        let ok = map_page(cr3 as *mut u64, va, pa, prot);
        for (v, (pa, prot)) in around {
            map_page(cr3 as *mut u64, v, pa, prot);
        }
        if replaced {
            self.evict(me, pid);
            if let Some(t) = self.sys.process(pid).map(|p| p.mem.id).and_then(|space| self.tables.get_mut(&space)) {
                t.changes += 1;
            }
        }
        ok
    }

    // ---------------------------------------------------------------- one processor

    /// The thread's registers go back from the processor's frame.
    fn save(&mut self, me: usize, tid: Pid, fpu: bool) {
        // SAFETY: this processor's frame; it is not in ring 3.
        let f = unsafe { &*frame_of(me) };
        let Some(t) = self.sys.thread_mut(tid) else { return };
        let r = &mut t.regs;
        [r.rax, r.rcx, r.rdx, r.rbx, _, r.rbp, r.rsi, r.rdi, r.r8, r.r9, r.r10, r.r11, r.r12, r.r13, r.r14, r.r15] = f.gpr;
        (r.rip, r.rsp, r.rflags) = (f.rip, f.rsp, f.rflags);
        r.code32 = f.cs == u64::from(USER_CS32);
        let had = (r.seg.fs, r.seg.gs);
        [r.seg.ds, r.seg.es, r.seg.fs, r.seg.gs] = segments();
        // SAFETY: both exist. A thread that took a segment away has the base that was left.
        unsafe {
            if had.0 != 0 && r.seg.fs == 0 {
                r.fs_base = rdmsr(MSR_FS_BASE);
            }
            if had.1 != 0 && r.seg.gs == 0 {
                r.gs_base = rdmsr(MSR_KERNEL_GS_BASE);
            }
        }
        self.cpus[me].segments = Some((r.seg, r.fs_base, r.gs_base));
        if fpu {
            self.save_fpu(me, tid);
        }
    }

    fn save_fpu(&mut self, me: usize, tid: Pid) {
        if core::mem::take(&mut self.cpus[me].fpu) {
            if let Some(t) = self.sys.thread_mut(tid) {
                // SAFETY: as above.
                let f = unsafe { &mut *frame_of(me) };
                save_fpu(f);
                *t.fx = f.fx;
            }
        }
    }

    /// The thread leaves this processor.
    fn drop_thread(&mut self, me: usize) {
        if let Some((tid, _)) = self.cpus[me].thread {
            self.save_fpu(me, tid);
            (self.cpus[me].thread, self.cpus[me].segments) = (None, None);
            self.sys.give_back(tid);
        }
    }

    /// Serves what the thread on this processor trapped for.
    fn serve(&mut self, me: usize, vector: u64, cr2: u64, left: u64) {
        let Some((tid, pid)) = self.cpus[me].thread else { return };
        if self.sys.thread(tid).is_none() {
            return; // its process ended meanwhile
        }
        let spent = self.ns(left.wrapping_sub(self.cpus[me].entered));
        self.counters.waited += rdtsc().wrapping_sub(left);
        self.sys.charge(tid, spent);
        self.events += 1;
        if self.events % 32 == 0 {
            self.end_biggest_if_full(); // it can fill up between two looks of the thread
        }
        self.cpus[me].fpu = true;
        self.save(me, tid, vector != SYSCALL && vector != VEC_TICK && vector != 14);
        self.tick();
        // SAFETY: this processor's frame.
        let (g, error) = unsafe { ((*frame_of(me)).gpr, (*frame_of(me)).error) };
        match vector {
            VEC_TICK => {
                // The timer may have been set for an earlier slice.
                self.cpus[me].arm = self.cpus[me].slice_end.saturating_sub(self.sys.now_ns).div_ceil(1000) as u32;
                // Where programs compute, for the report.
                // SAFETY: this processor's frame.
                let rip = unsafe { (*frame_of(me)).rip };
                if let Some((name, at)) = self.sys.process(pid).and_then(|p| p.mem.locate(rip)) {
                    *self.samples.entry(alloc::format!("{}+{:#x}", name.rsplit('/').next().unwrap_or(name), at & !0xff)).or_default() += 1;
                }
            }
            SYSCALL => {
                self.counters.syscalls += 1;
                let (nr, a) = (g[0], [g[7], g[6], g[2], g[10], g[8], g[9]]);
                // Prism's functions take floating point arguments in the registers.
                if needs_fpu(nr) || self.prism.owns(pid) {
                    self.save_fpu(me, tid);
                }
                if takes_pages(nr, &a) {
                    self.evict(me, pid);
                }
                let t0 = rdtsc();
                self.syscall(tid, pid, nr, a);
                if let Some(c) = self.calls.get_mut(nr as usize) {
                    let took = rdtsc().wrapping_sub(t0);
                    *c = (c.0 + 1, c.1 + took, c.2.max(took));
                }
                if nr == IOCTL {
                    let c = self.ioctls.entry(a[1] as u32).or_default();
                    let took = rdtsc().wrapping_sub(t0);
                    *c = (c.0 + 1, c.1 + took, c.2.max(took));
                }
                if nr == SCHED_YIELD {
                    self.cpus[me].slice_end = 0; // whoever waits and had less goes first
                }
            }
            VEC_SYSCALL32 => {
                self.counters.syscalls += 1;
                self.sys.syscall32(tid, g[0] as u32, [g[3], g[1], g[2], g[6], g[7], g[5]].map(|v| v as u32));
            }
            _ => {
                self.counters.faults += 1;
                let t0 = rdtsc();
                if vector == 14 && self.page_fault(me, pid, error, cr2) {
                    self.counters.fault_cycles += rdtsc().wrapping_sub(t0);
                    return;
                }
                self.save_fpu(me, tid);
                if self.sys.process(pid).is_some_and(|p| p.exit.is_none()) {
                    self.report_fault(tid, pid, vector, cr2);
                    self.sys.fault(tid, vector, error, cr2);
                }
            }
        }
    }

    fn syscall(&mut self, tid: Pid, pid: Pid, nr: u64, a: [u64; 6]) {
        let prism = self.prism.owns(pid);
        let r = if prism { self.prism.syscall(&mut self.sys, tid, nr, a).unwrap_or(Sys::Ret(0)) } else { self.sys.syscall(tid, nr, a) };
        // A Linux program exec'ing a Mach-O: Prism loads it into the process.
        let r = if r == Sys::ExecForeign { self.prism.exec_foreign(&mut self.sys) } else { r };
        if matches!(r, Sys::ProcessExit(_)) {
            if prism {
                self.prism.reap(&self.sys);
            }
            self.sweep_tables();
        } else if r == Sys::Exec {
            self.sweep_tables();
        }
        if self.sys.net_dirty() {
            self.sys.poll_net(self.sys.now_ns / 1_000_000); // what it sent goes out now, not at the next frame
        }
    }

    /// Prepares the thread on this processor for ring 3: signals, page tables, registers.
    fn load(&mut self, me: usize) -> Next {
        let Some((tid, pid)) = self.cpus[me].thread else { return Next::Another };
        if self.sys.signal_waits(tid) {
            self.save_fpu(me, tid);
            self.evict(me, pid); // it may end the process
            if let Delivery::Killed(_) = self.sys.deliver_signal(tid) {
                self.sweep_tables();
                return Next::Another;
            }
        }
        if !self.sys.may_run(tid) {
            return Next::Another;
        }
        if self.prism.owns(pid) {
            self.save_fpu(me, tid);
            if self.prism.is_arm(pid) {
                // Apple Silicon code never enters ring 3: the interpreter runs it against the same address space.
                let t0 = rdtsc();
                if let Some(Sys::ProcessExit(_)) = self.prism.run_arm(&mut self.sys, tid, 20_000) {
                    self.prism.reap(&self.sys);
                }
                let spent = self.ns(rdtsc().wrapping_sub(t0));
                self.sys.charge(tid, spent);
                return Next::Pause;
            }
            self.prism.resume(&mut self.sys, tid);
            // Finishing a call can exec (posix_spawn's child): the process may now be interpreted.
            if self.prism.is_arm(pid) || !self.sys.may_run(tid) {
                return Next::Another;
            }
        }
        let cr3 = self.tables_of(me, pid);
        if cr3 == 0 {
            crate::say("lin: out of memory for page tables\n");
            self.sys.send_signal(pid, None, 9);
            return Next::Another;
        }
        let space = self.sys.process(pid).map_or(0, |p| p.mem.id);
        self.cpus[me].space = space;
        let cr3 = self.tagged(me, space, cr3);
        let Some(t) = self.sys.thread(tid) else { return Next::Another };
        let r = t.regs;
        // SAFETY: this processor's frame.
        let f = unsafe { &mut *frame_of(me) };
        f.gpr = [r.rax, r.rcx, r.rdx, r.rbx, 0, r.rbp, r.rsi, r.rdi, r.r8, r.r9, r.r10, r.r11, r.r12, r.r13, r.r14, r.r15];
        (f.rip, f.rsp, f.cr3) = (r.rip, r.rsp, cr3);
        f.cs = u64::from(if r.code32 { USER_CS32 } else { USER_CS });
        // Interrupts on: the slice timer and other processors must get through.
        f.rflags = r.rflags & 0xcd5 | 0x202;
        if !self.cpus[me].fpu {
            f.fx = *t.fx;
        }
        if self.cpus[me].segments != Some((r.seg, r.fs_base, r.gs_base)) {
            // SAFETY: the thread's own bases, which arch_prctl checked.
            unsafe { load_segments(&r.seg, r.fs_base, r.gs_base) };
        }
        Next::Go
    }

    /// Gets a thread ready to run on this processor: the one it has, or the next in the queue.
    fn choose(&mut self, me: usize) -> bool {
        let mut now = self.sys.now_ns;
        if let Some((tid, _)) = self.cpus[me].thread {
            let slice_over = now >= self.cpus[me].slice_end;
            if !(self.sys.may_run(tid) || self.sys.signal_waits(tid)) || self.sys.should_yield(me as u8, tid, slice_over) {
                self.drop_thread(me);
            } else if slice_over {
                self.new_slice(me, now);
            }
        }
        loop {
            if self.cpus[me].thread.is_some() {
                let next = self.load(me);
                if next == Next::Go {
                    return true;
                }
                self.drop_thread(me);
                if next == Next::Pause {
                    return false;
                }
                now = self.tick();
            }
            let Some(tid) = self.sys.take_ready(me as u8) else { return false };
            let Some(pid) = self.sys.thread(tid).map(|t| t.pid) else { continue };
            self.counters.switches += 1;
            (self.cpus[me].thread, self.cpus[me].segments) = (Some((tid, pid)), None);
            self.cpus[me].fpu = false;
            self.new_slice(me, now);
        }
    }

    /// What `gettid` answers the thread on this processor, if [`at_once`] may answer its calls: nobody watches them, and no
    /// filter of its own decides about them.
    fn quick(&self, me: usize) -> Option<Pid> {
        let (tid, pid) = self.cpus[me].thread?;
        let plain = !self.sys.trace && !self.prism.owns(pid) && matches!(self.sys.thread(tid)?.seccomp, Seccomp::Off);
        // In a PID namespace the first thread has the number the process has there.
        plain.then_some(if tid == pid { self.sys.process(pid)?.local_pid } else { tid })
    }

    fn new_slice(&mut self, me: usize, now: u64) {
        let us = (self.cpus[me].until.saturating_sub(now) / 1000).clamp(1, u64::from(SLICE_US));
        self.cpus[me].slice_end = now + us * 1000;
        self.cpus[me].arm = us as u32;
    }

    // ---------------------------------------------------------------- crash reports

    /// What a crash looked like, on the log: programs often say nothing themselves.
    fn report_fault(&mut self, tid: Pid, pid: Pid, vector: u64, cr2: u64) {
        let Some(p) = self.sys.process(pid) else { return };
        // A handler of its own (Wine, Java, Go, crash reporters) makes it part of normal work.
        let sig = if vector == 14 { 11 } else { 4 };
        if p.acts[sig].handler > 1 {
            return;
        }
        let Some(r) = self.sys.thread(tid).map(|t| t.regs) else { return };
        let place = |at: u64| p.mem.locate(at).map_or(String::from("?"), |(n, o)| alloc::format!("{n}+{o:#x}"));
        let mut text = alloc::format!("lin: {} [{tid}] faulted: vector {vector}, address {cr2:#x}, rip {:#x} in {}\n", p.argv.first().map_or("", String::as_str), r.rip, place(r.rip));
        let (mut shown, mut last) = (0, 0);
        let mem = &mut self.sys.process_mut(pid).unwrap().mem;
        for i in 0..2048u64 {
            let Ok(w) = mem.read_u64(r.rsp + 8 * i) else { break };
            if w != last && mem.prot_at(w).is_some_and(|p| p & 4 != 0) {
                last = w;
                let at = mem.locate(w).map_or(String::new(), |(n, o)| alloc::format!("{n}+{o:#x}"));
                text += &alloc::format!("lin:   at {at}\n");
                shown += 1;
                if shown == 16 {
                    break;
                }
            }
        }
        text += &self.sys.recent_syscalls(tid);
        crate::say(&text);
    }
}

/// Makes files durable that the system call just served asked for. The disk is written without the kernel lock; the thread
/// that asked stays on this processor and waits.
fn flush(me: usize) {
    let Some(e) = get() else { return };
    let Some((tid, path)) = e.sys.flush.take() else { return };
    let files = e.sys.fs.clone();
    e.publish(me);
    // SAFETY: the lock is held, and nothing it protects is kept; the write has all it needs with it.
    let r = files.flush_beside(path.as_deref(), &mut |write| unsafe { klock::outside(write) });
    if r.is_err() {
        if let Some(t) = get().zip(tid).and_then(|(e, tid)| e.sys.thread_mut(tid)) {
            t.regs.rax = -5i64 as u64; // EIO
        }
    }
}

/// System calls that need nothing but the thread's own number. Games make them by the thousand while they wait for the GPU.
fn at_once(f: &mut kernel::user::UFrame, tid: Pid) -> bool {
    const GETTID: u64 = 186;
    f.gpr[0] = match f.gpr[0] {
        GETTID => u64::from(tid),
        SCHED_YIELD if !smp::programs_waiting() => 0, // nobody to yield to
        _ => return false,
    };
    true
}

struct Processors;
static PROCESSORS: Processors = Processors;
impl smp::Runner for Processors {
    fn run(&self, cpu: usize, until: Option<u64>) {
        run(cpu, until);
    }
}

/// Runs threads on `me` until there are none (or, with `until`, until then on the microsecond clock). The caller holds the
/// lock, and holds it again afterwards.
fn run(me: usize, until: Option<u64>) {
    if let Some(e) = get() {
        let now = e.tick();
        // SAFETY: monotonic clock.
        e.cpus[me].until = until.map_or(u64::MAX, |u| now + u.saturating_sub(unsafe { time_us() }) * 1000);
    }
    let mut turn = false;
    loop {
        // The kernel's own threads take turns with programs.
        let programs = get().is_some_and(|e| e.sys.ready_len() > 0);
        if until.is_none() && thread::first(turn, programs) {
            turn = false;
            if let Some(e) = get() {
                e.drop_thread(me);
                e.publish(me);
            }
            thread::run_one(me);
            klock::now_for(klock::For::Programs);
            continue;
        }
        let Some(e) = get() else { return };
        let wanted = e.sys.now_ns >= e.cpus[me].until || me == 0 && (DESKTOP_TOLD.load(Ordering::Relaxed) || kernel::irq::waiting());
        let t0 = rdtsc();
        let chosen = !STOP.load(Ordering::Acquire) && !wanted && e.choose(me);
        let t1 = rdtsc();
        e.counters.choosing += t1.wrapping_sub(t0);
        if !chosen {
            e.drop_thread(me);
            e.publish(me);
            return;
        }
        e.publish(me);
        e.counters.publishing += rdtsc().wrapping_sub(t1);
        e.cpus[me].entered = rdtsc();
        let (arm, tid, loaded) = (core::mem::take(&mut e.cpus[me].arm), e.quick(me), e.cpus[me].fpu);
        IN_USER[me].store(true, Ordering::Release);
        // SAFETY: the frame is complete, its page tables hold the kernel's half, and nothing the lock protects is kept.
        let (vector, cr2, left) = unsafe {
            klock::leave();
            if arm != 0 {
                user_timer_arm_cpu(me as u32, arm);
            }
            let mut v = run_user_keep(&mut *frame_of(me), loaded);
            // Answered here and now. For everybody else the processor is still in ring 3: nothing the lock protects is
            // touched, and an interrupt that is to get it out arrives as soon as the program goes on.
            while v == SYSCALL && tid.is_some_and(|tid| at_once(&mut *frame_of(me), tid)) {
                let f = &mut *frame_of(me);
                f.cr3 |= if f.cr3 & 0xfff != 0 { KEEP_TLB } else { 0 };
                v = run_user_keep(f, true);
            }
            let (cr2, left) = (read_cr2(), rdtsc());
            IN_USER[me].store(false, Ordering::Release);
            if v == VEC_TICK {
                user_timer_eoi_cpu(me as u32);
            }
            if me != 0 {
                core::arch::asm!("sti"); // application processors answer interrupts while they wait for the lock
            }
            (v, cr2, left)
        };
        klock::enter();
        klock::now_for(klock::For::Programs);
        turn = true;
        if let Some(e) = get() {
            e.serve(me, vector, cr2, left);
        }
        flush(me);
    }
}

/// The network moved: whoever waits for a socket looks again.
pub(crate) fn network() {
    let Some(e) = get().filter(|e| e.sys.io_waiters() || e.sys.net_dirty()) else { return };
    let now = e.tick();
    e.sys.poll_net(now / 1_000_000);
    e.publish(smp::this_cpu());
}

/// How much sound programs that play some have ready.
pub(crate) fn sound_ready() -> Option<usize> {
    get()?.sys.sound_ready()
}
/// The sound card needs the next frames.
pub(crate) fn play(out: &mut [i32]) {
    let Some(e) = get() else { return };
    e.tick();
    e.sys.play(out);
    e.publish(smp::this_cpu());
}

/// The main loop's part, in every step of it: the time, and the network where it has no thread.
pub(crate) fn pump() {
    let Some(e) = get() else { return };
    DESKTOP_TOLD.store(false, Ordering::Relaxed);
    e.tick();
    e.sys.memory = kernel::memory::size();
    e.sys.idle_ns = (0..smp::online()).map(smp::idle_time_us).sum::<u64>() * 1000;
    if !kernel::modules::is_loaded("net") {
        network();
    }
    e.publish(0);
}

/// Sends the other processors home, so that the module's memory can go. False if one does not answer.
pub(crate) fn stop() -> bool {
    if get().and_then(|e| e.relief.take()).is_some_and(|r| !r.stop(2000)) {
        return false;
    }
    STOP.store(true, Ordering::Release);
    smp::set_runner(None);
    let start = kernel::log::now_ms();
    while smp::runner_busy() {
        (1..MAX_CPU).filter(|&c| IN_USER[c].load(Ordering::Acquire)).for_each(smp::interrupt_user);
        kernel::idle_us(100); // lets them have the lock
        if kernel::log::now_ms().wrapping_sub(start) > 1000 {
            return false;
        }
    }
    // SAFETY: the kernel lock is held and nobody else is in this module.
    unsafe { *ENGINE.0.get() = None };
    kernel::delay_ms(1); // the last one is on its way out of `run`
    true
}
