//! Host-testable kernel core helpers (was `src/kernel/core.c`): run queue,
//! syscall registration/dispatch, and user-range validation.

use std::ffi::c_void;

pub const MAX_THREADS: usize = 4096;
pub const MAX_SYSCALLS: usize = 512;

#[repr(C)]
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ThreadState {
    Ready = 0,
    Running = 1,
    Blocked = 2,
    Dead = 3,
}

#[repr(C)]
pub struct LoosThread {
    id: u64,
    priority: u32,
    quantum_ticks: u32,
    remaining_ticks: u32,
    state: ThreadState,
    on_run_queue: bool,
    suspended: bool,
}

#[repr(C)]
pub struct LoosRunQueue {
    threads: [*mut LoosThread; MAX_THREADS],
    count: usize,
    cursor: usize,
}

pub type SchedQueryFn = unsafe extern "C" fn(*mut c_void, u64, *mut u32, *mut bool) -> bool;
pub type SyscallFn = unsafe extern "C" fn(*const u64, *mut u64, *mut c_void) -> i32;
pub type UserRangeCheckFn = unsafe extern "C" fn(*mut c_void, u64, usize, bool) -> bool;

#[repr(C)]
pub struct LoosSyscallEntry {
    function: Option<SyscallFn>,
    opaque: *mut c_void,
}

#[repr(C)]
pub struct LoosSyscallTable {
    entries: [LoosSyscallEntry; MAX_SYSCALLS],
}

unsafe fn valid_thread(t: *const LoosThread) -> Option<&'static LoosThread> {
    // SAFETY: caller contract.
    let t = unsafe { t.as_ref() }?;
    (t.state != ThreadState::Dead && t.priority <= 31).then_some(t)
}

#[no_mangle]
pub unsafe extern "C" fn loos_run_queue_init(queue: *mut LoosRunQueue) -> i32 {
    let Some(q) = (unsafe { queue.as_mut() }) else { return -1 };
    q.count = 0;
    q.cursor = 0;
    // Clear the pointer array as memset would (including stale entries).
    for slot in q.threads.iter_mut() {
        *slot = std::ptr::null_mut();
    }
    0
}

#[no_mangle]
pub unsafe extern "C" fn loos_run_queue_enqueue(queue: *mut LoosRunQueue, thread: *mut LoosThread) -> i32 {
    // SAFETY: caller contract; pointers checked.
    unsafe {
        let (Some(q), Some(t)) = (queue.as_mut(), thread.as_mut()) else { return -1 };
        if !valid_thread(thread).is_some() || t.on_run_queue {
            return -1;
        }
        if q.count == MAX_THREADS {
            return -2;
        }
        q.threads[q.count] = thread;
        q.count += 1;
        t.state = ThreadState::Ready;
        t.on_run_queue = true;
        if t.remaining_ticks == 0 {
            t.remaining_ticks = if t.quantum_ticks == 0 { 1 } else { t.quantum_ticks };
        }
        0
    }
}

#[no_mangle]
pub unsafe extern "C" fn loos_run_queue_remove(queue: *mut LoosRunQueue, thread: *mut LoosThread) -> i32 {
    // SAFETY: caller contract; pointers checked.
    unsafe {
        let (Some(q), Some(t)) = (queue.as_mut(), thread.as_mut()) else { return -1 };
        if !t.on_run_queue {
            return -1;
        }
        let mut index = q.count;
        for i in 0..q.count {
            if q.threads[i] == thread {
                index = i;
                break;
            }
        }
        if index == q.count {
            return -1;
        }
        let mut i = index;
        while i + 1 < q.count {
            q.threads[i] = q.threads[i + 1];
            i += 1;
        }
        q.count -= 1;
        if q.cursor > index && q.cursor != 0 {
            q.cursor -= 1;
        }
        if q.cursor >= q.count && q.count != 0 {
            q.cursor = 0;
        }
        t.on_run_queue = false;
        0
    }
}

#[no_mangle]
pub unsafe extern "C" fn loos_scheduler_pick(queue: *mut LoosRunQueue) -> *mut LoosThread {
    // SAFETY: caller contract.
    unsafe {
        let Some(q) = queue.as_mut() else { return std::ptr::null_mut() };
        if q.count == 0 {
            return std::ptr::null_mut();
        }
        let mut best: *mut LoosThread = std::ptr::null_mut();
        let mut best_index = q.cursor;
        for pass in 0..q.count {
            let index = (q.cursor + pass) % q.count;
            let candidate = q.threads[index];
            let Some(c) = candidate.as_mut() else { continue };
            if valid_thread(candidate).is_none() || c.suspended || c.state == ThreadState::Blocked {
                continue;
            }
            let better = match best.as_ref() {
                None => true,
                Some(b) => c.priority > b.priority,
            };
            if better {
                best = candidate;
                best_index = index;
            }
        }
        if let Some(b) = best.as_mut() {
            q.cursor = (best_index + 1) % q.count;
            b.state = ThreadState::Running;
        }
        best
    }
}

#[no_mangle]
pub unsafe extern "C" fn loos_scheduler_sync(queue: *mut LoosRunQueue, query: Option<SchedQueryFn>, opaque: *mut c_void) -> usize {
    // SAFETY: caller contract.
    unsafe {
        let (Some(q), Some(query)) = (queue.as_mut(), query) else { return 0 };
        let mut n = 0;
        for i in 0..q.count {
            let t = q.threads[i];
            let Some(t) = t.as_mut() else { continue };
            let mut priority = 0u32;
            let mut runnable = false;
            if query(opaque, t.id, &mut priority, &mut runnable) && priority <= 31 {
                t.priority = priority;
                t.suspended = !runnable;
                n += 1;
            }
        }
        n
    }
}

#[no_mangle]
pub unsafe extern "C" fn loos_scheduler_tick(queue: *mut LoosRunQueue, current: *mut LoosThread, preempt: *mut bool) -> i32 {
    // SAFETY: caller contract.
    unsafe {
        let (Some(q), Some(c), Some(p)) = (queue.as_mut(), current.as_mut(), preempt.as_mut()) else { return -1 };
        if !c.on_run_queue || c.state != ThreadState::Running {
            return -1;
        }
        let _ = q;
        if c.remaining_ticks > 0 {
            c.remaining_ticks -= 1;
        }
        *p = c.remaining_ticks == 0;
        if *p {
            c.remaining_ticks = if c.quantum_ticks == 0 { 1 } else { c.quantum_ticks };
            c.state = ThreadState::Ready;
        }
        0
    }
}

#[no_mangle]
pub unsafe extern "C" fn loos_syscall_register(
    table: *mut LoosSyscallTable,
    number: u32,
    function: Option<SyscallFn>,
    opaque: *mut c_void,
) -> i32 {
    // SAFETY: caller contract.
    unsafe {
        let Some(t) = table.as_mut() else { return -1 };
        let idx = number as usize;
        if idx >= MAX_SYSCALLS || function.is_none() || t.entries[idx].function.is_some() {
            return -1;
        }
        t.entries[idx].function = function;
        t.entries[idx].opaque = opaque;
        0
    }
}

#[no_mangle]
pub unsafe extern "C" fn loos_syscall_dispatch(
    table: *const LoosSyscallTable,
    number: u32,
    args: *const u64,
    result: *mut u64,
) -> i32 {
    // SAFETY: caller contract.
    unsafe {
        let Some(t) = table.as_ref() else { return -1 };
        let idx = number as usize;
        if args.is_null() || result.is_null() || idx >= MAX_SYSCALLS {
            return -1;
        }
        let Some(f) = t.entries[idx].function else { return -1 };
        f(args, result, t.entries[idx].opaque)
    }
}

#[no_mangle]
pub unsafe extern "C" fn loos_validate_user_range(
    checker: Option<UserRangeCheckFn>,
    opaque: *mut c_void,
    address: u64,
    length: usize,
    write: bool,
) -> i32 {
    let Some(checker) = checker else { return -1 };
    if length != 0 && address > u64::MAX - length as u64 {
        return -1;
    }
    // SAFETY: caller contract.
    if unsafe { checker(opaque, address, length, write) } { 0 } else { -2 }
}
