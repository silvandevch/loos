//! Ring 3: what every program runtime (Linux, Windows) shares. Entering and leaving user mode is in
//! `src/kernel/boot/usermode.S` and `user.c`; whose code runs, and what its system calls do, is up to a module.
use core::arch::asm;
use loos_khal::user::{fx_normalize, fx_sanitize, set_xstate, FX_SIZE, USER_CS, USER_SS};

/// A user thread's registers, as `usermode.S` loads and saves them.
#[derive(Clone, Copy)]
#[repr(C, align(64))]
pub struct UFrame {
    pub gpr: [u64; 16],
    pub vector: u64,
    pub error: u64,
    pub rip: u64,
    pub cs: u64,
    pub rflags: u64,
    pub rsp: u64,
    pub ss: u64,
    pub cr3: u64,
    /// XSAVE (or FXSAVE) image; `usermode.S` does `xsave`/`xrstor 192(frame)`, which must be 64-byte aligned.
    pub fx: [u8; FX_SIZE],
}
const _: () = assert!(core::mem::offset_of!(UFrame, fx) == 192, "UFrame.fx must sit where usermode.S saves the FPU state");

/// Vector [`run_user`] returns when the time-slice timer ended the user thread's run.
pub const VEC_TICK: u64 = 0x20;
pub const MSR_FS_BASE: u32 = 0xC000_0100;
/// `mmap` protection bits, as [`map_page`] takes them.
pub const PROT_WRITE: u32 = 2;
/// See [`PROT_WRITE`].
pub const PROT_EXEC: u32 = 4;

const P: u64 = 1;
const W: u64 = 2;
const U: u64 = 4;
const NX: u64 = 1 << 63;
const ADDR: u64 = 0x000f_ffff_ffff_f000;

extern "C" {
    #[link_name = "run_user"]
    fn run_user_raw(f: *mut UFrame) -> u64;
    #[link_name = "user_init"]
    fn user_init_raw();
    fn user_xstate_features() -> u32;
    fn user_xstate_size() -> u32;
}

/// Ring-3 entry state (SYSCALL MSRs, FPU/AVX, slice timer); idempotent.
pub fn init() {
    // SAFETY: plain kernel calls.
    unsafe {
        user_init_raw();
        set_xstate(user_xstate_features(), user_xstate_size());
    }
}

/// Where the kernel image starts: the only memory that is mapped while a user's page tables are active.
const KERNEL_BASE: usize = 0xffff_ffff_8000_0000;

/// Frames for threads on other processors. A module's own memory is not in the kernel image, so it cannot hold them.
pub struct Frames(core::cell::UnsafeCell<[UFrame; crate::smp::MAX_CPU]>);
// SAFETY: each entry belongs to one processor's run at a time; its runtime sees to that.
unsafe impl Sync for Frames {}
static FRAMES: Frames = Frames(core::cell::UnsafeCell::new(
    [UFrame { gpr: [0; 16], vector: 0, error: 0, rip: 0, cs: USER_CS as u64, rflags: 2, rsp: 0, ss: USER_SS as u64, cr3: 0, fx: [0; FX_SIZE] }; crate::smp::MAX_CPU],
));
/// The frame for `cpu` (below [`MAX_CPU`](crate::smp::MAX_CPU)).
pub fn frame_of(cpu: usize) -> *mut UFrame {
    assert!(cpu < crate::smp::MAX_CPU);
    // SAFETY: in bounds.
    unsafe { FRAMES.0.get().cast::<UFrame>().add(cpu) }
}

/// Enters ring 3 with `f` until the next SYSCALL, exception or timer tick; returns the vector (0x100 = syscall). The
/// XSAVE image is made safe for XRSTOR before and complete after. `f` must be on the kernel's stack or from [`frame_of`].
///
/// # Safety
/// `f` is a complete frame whose page tables map the kernel's half.
pub unsafe fn run_user(f: &mut UFrame) -> u64 {
    assert!(core::ptr::from_ref(f) as usize >= KERNEL_BASE, "a user frame outside the kernel image");
    fx_sanitize(&mut f.fx);
    // SAFETY: per contract; the image was just sanitised.
    let v = unsafe { run_user_raw(f) };
    fx_normalize(&mut f.fx);
    v
}

const TABLE: core::alloc::Layout = match core::alloc::Layout::from_size_align(4096, 4096) {
    Ok(l) => l,
    Err(_) => panic!(),
};

/// A zeroed page-table page from the kernel heap (identity mapped), or null.
pub fn new_table() -> *mut u64 {
    // SAFETY: non-zero-sized layout.
    unsafe { alloc::alloc::alloc_zeroed(TABLE) as *mut u64 }
}

/// A new address space with the kernel's half in it, or null.
pub fn new_pml4() -> *mut u64 {
    let t = new_table();
    if !t.is_null() {
        // SAFETY: a table of 512 entries; the kernel's is identity mapped.
        unsafe { *t.add(511) = *((read_cr3() & ADDR) as *const u64).add(511) };
    }
    t
}

/// Frees a user page-table tree: every table below the user half, never the shared kernel entry (511). The CPU must not
/// be using it ([`run_user`] switches back to the kernel's).
pub fn free_pml4(pml4: u64) {
    if pml4 != 0 {
        let t = pml4 as *mut u64;
        // SAFETY: as above; entry 511 is the kernel's, cleared so it is not walked.
        unsafe {
            *t.add(511) = 0;
            free_level(t, 0);
        }
    }
}

/// Removes every mapping of the user half; the table itself stays in use. No processor may be in ring 3 on it.
pub fn reset_user(pml4: u64) {
    let t = pml4 as *mut u64;
    for i in 0..256 {
        // SAFETY: a table of 512 entries from `new_pml4`; its lower tables are ours.
        unsafe {
            let e = *t.add(i);
            if e & P != 0 {
                *t.add(i) = 0;
                free_level((e & ADDR) as *mut u64, 1);
            }
        }
    }
}

/// Takes write permission from every page of the user half: a write faults, and the address space's owner decides.
pub fn protect_user(pml4: u64) {
    unsafe fn level(t: *mut u64, depth: u32, entries: usize) {
        // SAFETY: as in `free_level`.
        unsafe {
            for i in 0..entries {
                let e = *t.add(i);
                if e & P == 0 {
                    continue;
                }
                if depth == 3 { *t.add(i) = e & !W } else { level((e & ADDR) as *mut u64, depth + 1, 512) }
            }
        }
    }
    // SAFETY: the user half of a table from `new_pml4`.
    unsafe { level(pml4 as *mut u64, 0, 256) };
}

/// Frees table `t` at `depth` (1: below the top) and all below it, not the pages they map.
unsafe fn free_level(t: *mut u64, depth: u32) {
    // SAFETY: `t` is a table from new_table; present non-leaf entries point at tables we allocated.
    unsafe {
        if depth < 3 {
            for i in 0..512 {
                let e = *t.add(i);
                if e & P != 0 {
                    free_level((e & ADDR) as *mut u64, depth + 1);
                }
            }
        }
        alloc::alloc::dealloc(t.cast(), TABLE);
    }
}

/// Set (or with `prot == 0`, clear) the leaf entry for `va` in `pml4`. False when out of memory.
pub fn map_page(pml4: *mut u64, va: u64, pa: u64, prot: u32) -> bool {
    // SAFETY: tables come from kalloc (identity mapped); indices are masked to 0..512.
    unsafe {
        let mut t = pml4;
        for shift in [39u32, 30, 21] {
            let e = t.add(((va >> shift) & 511) as usize);
            if *e & P == 0 {
                if prot == 0 {
                    return true;
                }
                let n = new_table();
                if n.is_null() {
                    return false;
                }
                *e = n as u64 | P | W | U;
            }
            t = (*e & ADDR) as *mut u64;
        }
        let leaf = if prot == 0 { 0 } else { pa | P | U | if prot & PROT_WRITE != 0 { W } else { 0 } | if prot & PROT_EXEC == 0 { NX } else { 0 } };
        *t.add(((va >> 12) & 511) as usize) = leaf;
        // Drop a stale translation if this table is live (others are flushed by the next CR3 load).
        if read_cr3() & ADDR == pml4 as u64 {
            asm!("invlpg [{}]", in(reg) va, options(nostack));
        }
        true
    }
}

pub fn rdtsc() -> u64 {
    // SAFETY: only reads the timestamp counter.
    unsafe { core::arch::x86_64::_rdtsc() }
}
pub fn read_cr3() -> u64 {
    let v: u64;
    // SAFETY: reading CR3 is side-effect free.
    unsafe { asm!("mov {}, cr3", out(reg) v, options(nomem, nostack)) };
    v
}
pub fn read_cr2() -> u64 {
    let v: u64;
    // SAFETY: reading CR2 is side-effect free.
    unsafe { asm!("mov {}, cr2", out(reg) v, options(nomem, nostack)) };
    v
}
/// # Safety
/// `msr` exists and takes `v`.
pub unsafe fn wrmsr(msr: u32, v: u64) {
    // SAFETY: per contract.
    unsafe { asm!("wrmsr", in("ecx") msr, in("eax") v as u32, in("edx") (v >> 32) as u32, options(nomem, nostack)) };
}
