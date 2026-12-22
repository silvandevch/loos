//! Application-processor run queues.
//!
//! Each AP owns a small fixed queue of kernel tasks. The BSP enqueues work and sends an IPI; the AP
//! drains its queue and idles with `pause`. This is the scheduling substrate the Linux worker loop
//! will use once `LinSystem` is locked. No heap is used: the queues are static and the tasks are
//! plain function pointers.

use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use loos_ksync::SpinLock;

/// CPUs with a run queue (matches the C `SMP_MAX_CPUS` limit we bring up in practice).
pub const MAX_CPU: usize = 8;
const MAX_TASKS: usize = 32;

#[derive(Clone, Copy)]
struct Task {
    func: fn(u32),
    arg: u32,
}

const fn noop(_: u32) {}

struct Queue {
    tasks: [Task; MAX_TASKS],
    head: usize,
    tail: usize,
}

impl Queue {
    const fn new() -> Self {
        Self { tasks: [Task { func: noop, arg: 0 }; MAX_TASKS], head: 0, tail: 0 }
    }

    fn push(&mut self, t: Task) -> bool {
        if self.tail - self.head >= MAX_TASKS {
            return false;
        }
        self.tasks[self.tail % MAX_TASKS] = t;
        self.tail += 1;
        true
    }

    fn pop(&mut self) -> Option<Task> {
        if self.tail == self.head {
            return None;
        }
        let t = self.tasks[self.head % MAX_TASKS];
        self.head += 1;
        Some(t)
    }

    fn len(&self) -> usize {
        self.tail - self.head
    }
}

static QUEUES: [SpinLock<Queue>; MAX_CPU] = [const { SpinLock::new(Queue::new()) }; MAX_CPU];
static DONE: [AtomicU32; MAX_CPU] = [const { AtomicU32::new(0) }; MAX_CPU];
static TOTAL: AtomicU32 = AtomicU32::new(0);

extern "C" {
    fn smp_wake_aps();
    fn smp_online_count() -> u32;
}

/// CPUs online, including the BSP.
pub fn online() -> usize {
    // SAFETY: plain C counter.
    unsafe { smp_online_count() as usize }
}

/// Queue a task on `cpu` and wake the APs.
pub fn spawn(cpu: usize, func: fn(u32), arg: u32) -> bool {
    if !push(cpu, func, arg) {
        return false;
    }
    // SAFETY: fixed IPI, no memory access.
    unsafe { smp_wake_aps() };
    true
}

/// AP scheduler entry (called from `ap_entry` after its per-CPU GDT/TSS/IDT is live).
///
/// # Safety
/// The caller is an application processor with a private stack and interrupts
/// enabled (the TLB-shootdown IPI handler must be able to preempt the idle
/// loop; it is a lock-free asm stub that touches no queue or heap state).
#[no_mangle]
pub unsafe extern "C" fn loos_ap_main(cpu: u32) -> ! {
    let cpu = cpu as usize;
    if cpu >= MAX_CPU {
        loop {
            core::hint::spin_loop();
        }
    }
    loop {
        // Look at the queue with interrupts off: a wake-up IPI sent after the
        // check stays pending and ends the `hlt` below instead of being lost.
        #[cfg(target_os = "none")]
        // SAFETY: masking interrupts around the queue check.
        unsafe {
            core::arch::asm!("cli");
        }
        let task = QUEUES[cpu].lock().pop();
        if let Some(t) = task {
            // Tasks run interruptible (TLB shootdown IPIs).
            #[cfg(target_os = "none")]
            // SAFETY: shared IDT loaded, only lock-free stub handlers reachable.
            unsafe {
                core::arch::asm!("sti");
            }
            (t.func)(t.arg);
        } else {
            // Idle until `spawn` (or a shootdown) sends an IPI.
            #[cfg(target_os = "none")]
            // SAFETY: as above; `sti`'s one-instruction shadow covers the `hlt`.
            unsafe {
                core::arch::asm!("sti", "hlt");
            }
            #[cfg(not(target_os = "none"))]
            core::hint::spin_loop();
        }
    }
}

fn push(cpu: usize, func: fn(u32), arg: u32) -> bool {
    cpu < MAX_CPU && QUEUES[cpu].lock().push(Task { func, arg })
}

fn task_cpu(cpu: u32) {
    DONE[cpu as usize].fetch_add(1, Ordering::SeqCst);
    TOTAL.fetch_add(1, Ordering::SeqCst);
}

/// Boot self-test: put one task on every AP queue and check that all of them ran.
#[no_mangle]
pub extern "C" fn loos_smp_selftest(cpus: u32) -> u32 {
    let n = (cpus as usize).min(MAX_CPU);
    if n <= 1 {
        return 1; // one CPU is trivially "online"
    }
    for c in 0..MAX_CPU {
        DONE[c].store(0, Ordering::SeqCst);
    }
    TOTAL.store(0, Ordering::SeqCst);
    for c in 1..n {
        if !push(c, task_cpu, c as u32) {
            return 0;
        }
    }
    // SAFETY: sends a fixed IPI through the BSP's local APIC; no memory is touched.
    unsafe { smp_wake_aps() };
    for _ in 0..20_000_000 {
        if TOTAL.load(Ordering::SeqCst) as usize == n - 1 {
            return 1;
        }
        core::hint::spin_loop();
    }
    0
}

/// Number of tasks each CPU has run (for diagnostics/tests).
pub fn tasks_done(cpu: usize) -> u32 {
    DONE.get(cpu).map_or(0, |d| d.load(Ordering::SeqCst))
}

// ---------------------------------------------------------------------------
// TLB shootdown (sender side; the receiver is the ktlb_stub in usermode.S,
// vector 0x22 — boot asm stays asm per docs/LANGUAGE.md §C.2).
//
// Protocol: the BSP (only caller context: vm_protect/vm_map_mmio/vm_unmap_page
// in vm.c) publishes [from, to) and bumps TLB_GEN, sends a fixed IPI to all
// other CPUs, and waits until every other online CPU's ack cell equals the
// generation. Each AP's handler flushes invlpg-by-invlpg (or one CR3 reload
// for wide ranges), stores its ack, and EOIs. APs run with IF=1 (ap_entry
// sti) so the handler can preempt idle loops and ring-3 execution.
// ---------------------------------------------------------------------------

/// Matches `SMP_MAX_CPUS` in the C kernel headers.
pub const TLB_MAX_CPUS: usize = 32;
/// IPI vector for TLB shootdown (0x20 = slice timer, 0x21 = wakeup).
const TLB_VECTOR: u32 = 0x22;

/// Range being flushed; written by the sender, read by the asm stub.
#[no_mangle]
pub static TLB_FROM: AtomicU64 = AtomicU64::new(0);
/// End (exclusive) of the flushed range.
#[no_mangle]
pub static TLB_TO: AtomicU64 = AtomicU64::new(0);
/// Generation counter, bumped per shootdown after the range stores.
#[no_mangle]
pub static TLB_GEN: AtomicU64 = AtomicU64::new(0);
/// Per-CPU ack cells, indexed by CPU slot (the stub writes through the
/// pointer installed in its per-CPU block at `ap_entry`).
#[no_mangle]
pub static TLB_ACK: [AtomicU64; TLB_MAX_CPUS] = [const { AtomicU64::new(0) }; TLB_MAX_CPUS];

static TLB_CTR: AtomicU64 = AtomicU64::new(0);
static TLB_SENDING: AtomicBool = AtomicBool::new(false);

fn rdmsr(msr: u32) -> u64 {
    let lo: u32;
    let hi: u32;
    // SAFETY: reading APIC_BASE (0x1b) is side-effect free.
    unsafe {
        core::arch::asm!("rdmsr", in("ecx") msr, out("eax") lo, out("edx") hi, options(nomem, nostack));
    }
    (u64::from(hi) << 32) | u64::from(lo)
}

/// Flushes `[from, to)` from every other online CPU's TLB (the caller has
/// already flushed its own). Serialized: a second concurrent sender spins
/// until the first completes. The ack wait is bounded so a wedged AP can
/// never hang the BSP forever; in practice APs ack within microseconds.
/// No-op with a single CPU, an empty range, or no local APIC.
#[no_mangle]
pub extern "C" fn smp_tlb_shootdown(from: u64, to: u64) {
    let online = online().min(TLB_MAX_CPUS);
    if online <= 1 || from >= to {
        return;
    }
    while TLB_SENDING.swap(true, Ordering::Acquire) {
        core::hint::spin_loop();
    }
    let base = rdmsr(loos_khal::msr::APIC_BASE) & 0x000f_ffff_ffff_f000;
    if base != 0 {
        TLB_FROM.store(from, Ordering::Relaxed);
        TLB_TO.store(to, Ordering::Relaxed);
        let gen = TLB_CTR.fetch_add(1, Ordering::SeqCst) + 1;
        TLB_GEN.store(gen, Ordering::SeqCst);
        // SAFETY: LAPIC MMIO (identity mapped); shorthand "all excluding self".
        // Two attempts: an AP briefly inside an interrupts-off section (e.g.
        // still in cpu_init_ap) acks late rather than never.
        let mut acked = false;
        for _attempt in 0..2 {
            unsafe {
                let lapic = base as *mut u32;
                lapic.add(0x310 / 4).write_volatile(0);
                lapic.add(0x300 / 4).write_volatile(TLB_VECTOR | (3 << 18));
                for _ in 0..1000 {
                    if core::ptr::read_volatile(lapic.add(0x300 / 4)) & 0x1000 == 0 {
                        break;
                    }
                    core::hint::spin_loop();
                }
            }
            for _ in 0..100_000_000u64 {
                if (1..online).all(|s| TLB_ACK[s].load(Ordering::Acquire) == gen) {
                    acked = true;
                    break;
                }
                core::hint::spin_loop();
            }
            if acked {
                break;
            }
        }
        if !acked {
            static LOGGED: AtomicBool = AtomicBool::new(false);
            if !LOGGED.swap(true, Ordering::Relaxed) {
                #[cfg(target_os = "none")]
                {
                    extern "C" {
                        fn serial_puts(s: *const u8);
                    }
                    // SAFETY: static NUL-terminated string.
                    unsafe { serial_puts(b"tlb: shootdown ack timeout (proceeding)\n".as_ptr()) };
                }
            }
        }
    }
    TLB_SENDING.store(false, Ordering::Release);
}

// ---------------------------------------------------------------------------
// Boot self-test (loos.tlbtest): run a tiny ring-3 program on CPU 1 whose
// registers hold known magics across timer slices, while the BSP hammers
// smp_tlb_shootdown (per-page and CR3-reload shapes). Pass = every slice
// boundary observed intact rcx/rdx and the AP acked the final generation.
// This is the only coverage of ktlb_stub's ring-3 path: boot probes alone
// only ever interrupted AP idle loops in ring 0.
// ---------------------------------------------------------------------------

#[cfg(target_os = "none")]
mod tlbtest {
    use super::*;
    use core::alloc::Layout;
    use core::sync::atomic::AtomicPtr;

    const MAGIC_RCX: u64 = 0x1122_3344_5566_7788;
    const MAGIC_RDX: u64 = 0x99aa_bbcc_ddee_ff00;
    const CODE_VA: u64 = 0x40_0000;
    const STACK_VA: u64 = 0x40_1000;
    const PAGE_LAYOUT: Layout = match Layout::from_size_align(4096, 4096) {
        Ok(l) => l,
        Err(_) => panic!(),
    };

    static FRAME: AtomicPtr<crate::lin::UFrame> = AtomicPtr::new(core::ptr::null_mut());
    static STOP: AtomicBool = AtomicBool::new(false);
    static STARTED: AtomicBool = AtomicBool::new(false);
    static DONE: AtomicBool = AtomicBool::new(false);
    static CHECKS: AtomicU32 = AtomicU32::new(0);
    static FAILS: AtomicU32 = AtomicU32::new(0);

    extern "C" {
        fn user_timer_ok_cpu(cpu: u32) -> i32;
        fn user_timer_arm_cpu(cpu: u32, us: u32);
        fn user_timer_stop_cpu(cpu: u32);
        fn user_timer_eoi_cpu(cpu: u32);
    }

    /// AP task: run the frame slice by slice until STOP, verifying the
    /// magics the user code left in rcx/rdx after every timer tick.
    fn ring3_task(cpu: u32) {
        let frame = FRAME.load(Ordering::Acquire);
        if frame.is_null() {
            DONE.store(true, Ordering::Release);
            return;
        }
        // SAFETY: BSP published the fully built frame before spawning us.
        let frame = unsafe { &mut *frame };
        STARTED.store(true, Ordering::Release);
        while !STOP.load(Ordering::Acquire) {
            let v = unsafe {
                crate::lin::wrmsr(crate::lin::MSR_FS_BASE, 0);
                if user_timer_ok_cpu(cpu) != 0 {
                    user_timer_arm_cpu(cpu, 4000);
                }
                let v = crate::lin::run_user(frame);
                user_timer_stop_cpu(cpu);
                if v == crate::lin::VEC_TICK {
                    user_timer_eoi_cpu(cpu);
                }
                v
            };
            let _ = v;
            CHECKS.fetch_add(1, Ordering::Relaxed);
            // gpr order: rax rcx rdx ...
            if frame.gpr[1] != MAGIC_RCX || frame.gpr[2] != MAGIC_RDX {
                FAILS.fetch_add(1, Ordering::Relaxed);
            }
        }
        DONE.store(true, Ordering::Release);
    }

    /// 1 = pass, 0 = fail. Runs on the BSP; needs an online AP (cpu 1).
    pub fn run() -> u32 {
        use alloc::boxed::Box;
        use loos_lin::mem::{PROT_EXEC, PROT_WRITE};

        // Calibrate the LAPIC slice timer (timer_per_ms) — the Lin session
        // normally does this via user_init(); without it arm_cpu writes a
        // count of 1 and slice delivery degenerates.
        // SAFETY: plain kernel init call, same as the Lin session entry.
        unsafe { crate::lin::user_init() };

        // User code: movabs imm64 -> rcx; movabs imm64 -> rdx; jmp $ (spin).
        let code = Box::leak(Box::new([0u8; 4096]));
        let code_pa = code.as_ptr() as u64;
        code[0] = 0x48;
        code[1] = 0xB9;
        code[2..10].copy_from_slice(&MAGIC_RCX.to_le_bytes());
        code[10] = 0x48;
        code[11] = 0xBA;
        code[12..20].copy_from_slice(&MAGIC_RDX.to_le_bytes());
        code[20] = 0xEB;
        code[21] = 0xFE;
        // SAFETY: identity-mapped heap pages, page sized layout.
        let stack = unsafe { alloc::alloc::alloc_zeroed(PAGE_LAYOUT) };
        if stack.is_null() {
            return 0;
        }
        // SAFETY: identity-mapped heap pages, page sized layout.
        let pml4 = unsafe { alloc::alloc::alloc_zeroed(PAGE_LAYOUT) as *mut u64 };
        if pml4.is_null() {
            // SAFETY: fresh allocation above.
            unsafe { alloc::alloc::dealloc(stack, PAGE_LAYOUT) };
            return 0;
        }
        // SAFETY: tables from alloc_zeroed; entry 511 shares the kernel half.
        unsafe {
            let kernel = crate::lin::read_cr3() & 0x000f_ffff_ffff_f000;
            *pml4.add(511) = *(kernel as *const u64).add(511);
        }
        // SAFETY: pml4 is ours; pages identity mapped.
        let mapped = unsafe {
            crate::lin::map_page(pml4, CODE_VA, code_pa, PROT_EXEC) && crate::lin::map_page(pml4, STACK_VA, stack as u64, PROT_WRITE)
        };
        if !mapped {
            cleanup(pml4, stack);
            return 0;
        }
        let mut frame = crate::lin::UFrame {
            gpr: [0; 16],
            vector: 0,
            error: 0,
            rip: CODE_VA,
            cs: loos_lin::sys::USER_CS as u64,
            rflags: 0x202,
            rsp: STACK_VA + 0x800,
            ss: loos_lin::sys::USER_SS as u64,
            cr3: pml4 as u64,
            fx: *loos_lin::sys::fx_default(),
        };
        let frame_ptr: *mut crate::lin::UFrame = &mut frame;
        CHECKS.store(0, Ordering::Relaxed);
        FAILS.store(0, Ordering::Relaxed);
        STARTED.store(false, Ordering::Relaxed);
        DONE.store(false, Ordering::Relaxed);
        STOP.store(false, Ordering::Relaxed);
        FRAME.store(frame_ptr, Ordering::Release);
        if !super::spawn(1, ring3_task, 1) {
            cleanup(pml4, stack);
            return 0;
        }
        let mut spins = 0u64;
        while !STARTED.load(Ordering::Acquire) && spins < 200_000_000 {
            core::hint::spin_loop();
            spins += 1;
        }
        // Shoot while the AP is in ring 3: per-page flushes every pass, one
        // wide-range (CR3 reload) flush up front.
        super::smp_tlb_shootdown(0x100000, 0x100000 + 4097 * 4096);
        let mut polls = 0u64;
        while CHECKS.load(Ordering::Relaxed) < 30 && FAILS.load(Ordering::Relaxed) == 0 && polls < 5_000 {
            if polls % 20 == 0 {
                super::smp_tlb_shootdown(CODE_VA, STACK_VA + 4096);
            }
            if polls % 500 == 499 {
            }
            polls += 1;
            // Pace the IPIs: an unpaced stream starves the lower-priority
            // slice timer (0x20 < 0x22) and the AP would never return.
            for _ in 0..300_000u32 {
                core::hint::spin_loop();
            }
        }
        STOP.store(true, Ordering::Release);
        spins = 0;
        while !DONE.load(Ordering::Acquire) && spins < 50_000_000 {
            core::hint::spin_loop();
            spins += 1;
        }
        let done = DONE.load(Ordering::Acquire);
        let ok = done
            && CHECKS.load(Ordering::Relaxed) >= 30
            && FAILS.load(Ordering::Relaxed) == 0
            && TLB_ACK[1].load(Ordering::Acquire) == TLB_GEN.load(Ordering::Acquire);
        // Only release the pages once the AP has stopped touching them.
        if done {
            cleanup(pml4, stack);
        }
        ok as u32
    }

    fn cleanup(pml4: *mut u64, stack: *mut u8) {
        // SAFETY: allocations from run() above, freed once, AP already stopped.
        unsafe {
            alloc::alloc::dealloc(pml4 as *mut u8, PAGE_LAYOUT);
            alloc::alloc::dealloc(stack, PAGE_LAYOUT);
        }
    }
}

/// Boot self-test entry (see the `tlbtest` module). 1 = pass.
#[cfg(target_os = "none")]
#[no_mangle]
pub extern "C" fn loos_tlb_selftest(cpus: u32) -> u32 {
    if cpus < 2 {
        return 1; // single CPU: shootdown is a no-op by construction
    }
    tlbtest::run()
}
