//! Ring 3: what every program runtime (Linux, Windows) shares. Entering and leaving user mode is in
//! `src/kernel/boot/usermode.S` and `user.c`; whose code runs, and what its system calls do, is up to a module.
use core::arch::asm;
use loos_khal::user::{fx_normalize, fx_sanitize, set_xstate, Segments, FX_SIZE, USER_CS, USER_SS};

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
/// Vector [`run_user`] returns for `int 0x80`, the system call of 32-bit code.
pub const VEC_SYSCALL32: u64 = 0x80;
pub const MSR_FS_BASE: u32 = 0xC000_0100;
/// The GS base of ring 3 while the kernel runs.
pub const MSR_KERNEL_GS_BASE: u32 = 0xC000_0102;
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
    fn run_user_raw(f: *mut UFrame, how: u64) -> u64;
    fn user_fpu_save(f: *mut UFrame);
    fn user_tags() -> i32;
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
    let v = unsafe { run_user_raw(f, 0) };
    fx_normalize(&mut f.fx);
    v
}

/// [`run_user`] for a runtime that goes in and out all the time: the FPU state stays in the processor afterwards, until
/// [`save_fpu`]. With `loaded` it is still there from the last time, and `f.fx` is not looked at.
///
/// # Safety
/// As [`run_user`]. With `loaded`, nothing else was in ring 3 on this processor since.
pub unsafe fn run_user_keep(f: &mut UFrame, loaded: bool) -> u64 {
    assert!(core::ptr::from_ref(f) as usize >= KERNEL_BASE, "a user frame outside the kernel image");
    if !loaded {
        fx_sanitize(&mut f.fx);
    }
    // SAFETY: per contract; what is loaded was just sanitised.
    unsafe { run_user_raw(f, 2 | u64::from(loaded)) }
}
/// Gets the FPU state that [`run_user_keep`] left in the processor into `f.fx`.
pub fn save_fpu(f: &mut UFrame) {
    // SAFETY: a frame with an aligned area of the right size.
    unsafe { user_fpu_save(f) };
    fx_normalize(&mut f.fx);
}

/// In `UFrame::cr3` with a [`tag`](tags): the TLB still has what it had with that tag, and it is right.
pub const KEEP_TLB: u64 = 1 << 63;
/// Whether the low 12 bits of `UFrame::cr3` can be a tag: a number, not 0, of the address space on this processor. Its
/// translations then stay in the TLB until the tag is used without [`KEEP_TLB`].
pub fn tags() -> bool {
    // SAFETY: reads a variable.
    unsafe { user_tags() != 0 }
}

/// The selectors in DS, ES, FS and GS. The kernel does not touch them: right after [`run_user`] they are the thread's.
pub fn segments() -> [u16; 4] {
    let (ds, es, fs, gs): (u16, u16, u16, u16);
    // SAFETY: only reads the registers.
    unsafe { asm!("mov {0:x}, ds", "mov {1:x}, es", "mov {2:x}, fs", "mov {3:x}, gs", out(reg) ds, out(reg) es, out(reg) fs, out(reg) gs, options(nomem, nostack, preserves_flags)) };
    [ds, es, fs, gs]
}

/// Gives this processor a thread's segments, for the next [`run_user`]. FS and GS begin at the bases unless a selector
/// says where.
///
/// # Safety
/// The bases are canonical addresses.
pub unsafe fn load_segments(s: &Segments, fs_base: u64, gs_base: u64) {
    let [ds, es, fs, gs] = [s.ds, s.es, s.fs, s.gs].map(|v| s.allowed(v));
    // SAFETY: the table is this processor's own and has these slots (entry.S, cpu.c); every selector loaded is 0 or
    // names a present data segment of ring 3. GS is the kernel's until `run_user`: the thread's goes in behind `swapgs`,
    // where no interrupt may look.
    unsafe {
        // The thread's own segments are there before it loads one, and those of the last thread are not.
        let mut table = [0u16; 5];
        asm!("sgdt [{}]", in(reg) &mut table, options(nostack, preserves_flags));
        let base = u64::from(table[1]) | u64::from(table[2]) << 16 | u64::from(table[3]) << 32 | u64::from(table[4]) << 48;
        let own = (base as *mut u64).add(loos_khal::gdt::sel::TLS_SLOT).cast::<[u64; 3]>();
        if own.read_volatile() != s.own {
            own.write_volatile(s.own);
        }
        if [ds, es, fs, gs] != [0; 4] || segments() != [0; 4] {
            asm!("mov ds, {0:x}", "mov es, {1:x}", "mov fs, {2:x}", "pushfq", "cli", "swapgs", "mov gs, {3:x}", "swapgs", "popfq", in(reg) ds, in(reg) es, in(reg) fs, in(reg) gs);
        }
        if fs == 0 {
            wrmsr(MSR_FS_BASE, fs_base);
        }
        if gs == 0 {
            wrmsr(MSR_KERNEL_GS_BASE, gs_base);
        }
    }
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

/// Calls `f` with the address of every page of the user half that was not used since the last call, and forgets which were.
/// No processor may be in ring 3 on it.
pub fn unused_pages(pml4: u64, f: &mut dyn FnMut(u64)) {
    const ACCESSED: u64 = 1 << 5;
    unsafe fn level(t: *mut u64, depth: u32, entries: usize, base: u64, f: &mut dyn FnMut(u64)) {
        // SAFETY: as in `free_level`.
        unsafe {
            for i in 0..entries {
                let e = *t.add(i);
                let va = base + ((i as u64) << (39 - 9 * depth));
                if e & P == 0 {
                    continue;
                }
                if depth < 3 {
                    level((e & ADDR) as *mut u64, depth + 1, 512, va, f);
                } else if e & ACCESSED == 0 {
                    f(va);
                } else {
                    *t.add(i) = e & !ACCESSED;
                }
            }
        }
    }
    // SAFETY: the user half of a table from `new_pml4`.
    unsafe { level(pml4 as *mut u64, 0, 256, 0, f) };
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
/// `msr` exists.
pub unsafe fn rdmsr(msr: u32) -> u64 {
    let (lo, hi): (u32, u32);
    // SAFETY: per contract.
    unsafe { asm!("rdmsr", in("ecx") msr, out("eax") lo, out("edx") hi, options(nomem, nostack)) };
    u64::from(hi) << 32 | u64::from(lo)
}
/// # Safety
/// `msr` exists and takes `v`.
pub unsafe fn wrmsr(msr: u32, v: u64) {
    // SAFETY: per contract.
    unsafe { asm!("wrmsr", in("ecx") msr, in("eax") v as u32, in("edx") (v >> 32) as u32, options(nomem, nostack)) };
}
