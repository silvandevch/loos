//! Application-processor run queues.
//!
//! Each AP owns a small fixed queue of kernel tasks. The BSP enqueues work and sends an IPI; the AP
//! drains its queue and idles with `pause`. This is the scheduling substrate the Linux worker loop
//! will use once `LinSystem` is locked. No heap is used: the queues are static and the tasks are
//! plain function pointers.

use core::sync::atomic::{AtomicU32, Ordering};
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
/// The caller is an application processor with a private stack and interrupts disabled.
#[no_mangle]
pub unsafe extern "C" fn loos_ap_main(cpu: u32) -> ! {
    let cpu = cpu as usize;
    if cpu >= MAX_CPU {
        loop {
            core::hint::spin_loop();
        }
    }
    loop {
        let task = QUEUES[cpu].lock().pop();
        if let Some(t) = task {
            (t.func)(t.arg);
        } else {
            // Idle. The queue is lock-protected; `pause` keeps the core cool enough for bring-up.
            // The next slice replaces this with IPI + hlt once the Linux worker owns the AP.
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
