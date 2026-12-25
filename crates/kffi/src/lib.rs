//! The LoOS kernel's Rust half, linked into the kernel image by `boot/build-kernel.sh`, and the interface loadable
//! modules (`crates/modules/*`) are built against.
//!
//! The kernel is memory, processors, processes, ring 3, the module loader with its signing policy, the disk registry,
//! the root volume's file tree, input decoding, a text console and the `loos` command. Drivers, file systems, the network,
//! the desktop and the program runtimes are modules; see [`modules`] and docs/MODULES.md.
// Host builds (cargo test --workspace) use std; only the kernel target supplies alloc/panic.
#![cfg_attr(target_os = "none", no_std)]
#![allow(clippy::missing_safety_doc, missing_docs)]

extern crate alloc;

pub mod auth;
pub mod block;
pub mod bootmenu;
pub mod cli;
pub mod conf;
pub mod console;
pub mod dump;
pub mod elf;
pub mod heap;
pub mod input;
pub mod irq;
pub mod klock;
pub mod log;
pub mod memory;
pub mod modules;
pub mod pci;
#[cfg(target_os = "none")]
mod pmm;
pub mod power;
mod ramdisk;
pub mod services;
pub mod signing;
pub mod smp;
mod start;
pub mod stat;
pub mod thread;
pub mod tree;
pub mod user;

#[cfg(target_os = "none")]
use core::alloc::{GlobalAlloc, Layout};
use core::cell::UnsafeCell;
use loos_kdump::format::{Context, DumpWriter, Header, SliceSink};
use loos_kernel::ObjectManager;

#[cfg(target_os = "none")]
extern "C" {
    fn kalloc_high(size: u64, align: u64) -> *mut u8;
}

#[cfg(target_os = "none")]
struct KAlloc(loos_ksync::SpinLock<heap::Heap>);

// SAFETY: Heap's raw pointers are not Send, but every access goes through
// the ticket lock with interrupts off (see GlobalAlloc below), so no two
// CPUs — and no interrupt-time re-entry on one CPU — can touch it at once.
#[cfg(target_os = "none")]
unsafe impl Sync for KAlloc {}

#[cfg(target_os = "none")]
fn kalloc_grow(size: usize, align: usize) -> *mut u8 {
    // SAFETY: kalloc_high is the C bump allocator before the PMM goes live and the buddy PMM after;
    // neither allocates Rust heap memory, so the heap lock cannot be re-entered from here.
    unsafe { kalloc_high(size as u64, align as u64) }
}

/// Interrupts-off bracket for the heap lock: APs and the timer IRQ must not
/// be able to enter the allocator while a holder on another CPU (or an
/// interrupted context on this one) is updating the free lists. Restoring
/// the saved flags keeps the caller's original interrupt state.
#[cfg(target_os = "none")]
pub(crate) struct IrqOff(u64);

#[cfg(target_os = "none")]
impl IrqOff {
    pub(crate) fn new() -> Self {
        let flags: u64;
        // SAFETY: pushfq/pop reads RFLAGS without side effects; cli clears IF.
        unsafe {
            core::arch::asm!("pushfq; pop {flags}", flags = out(reg) flags, options(nomem, nostack));
            core::arch::asm!("cli", options(nomem, nostack));
        }
        Self(flags)
    }
}

#[cfg(target_os = "none")]
impl Drop for IrqOff {
    fn drop(&mut self) {
        // SAFETY: restores the RFLAGS saved on entry (including the caller's IF).
        unsafe { core::arch::asm!("push {flags}; popfq", flags = in(reg) self.0, options(nomem, nostack)) };
    }
}

#[cfg(target_os = "none")]
unsafe impl GlobalAlloc for KAlloc {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        let _irq = IrqOff::new();
        let mut heap = self.0.lock();
        // SAFETY: the ticket lock + IRQs off serialise every heap user, on
        // every CPU and against interrupt-time re-entry. The grow callback
        // is plain C (kalloc_high) and never allocates Rust memory, so the
        // lock cannot be re-entered from inside an allocation.
        unsafe {
            let p = heap.alloc(l);
            if !p.is_null() || l.size() > RESERVE {
                return p;
            }
            // Memory is full. The reserve carries the kernel until somebody has made room (`memory`).
            let reserve = memory::take_reserve();
            if reserve.is_null() {
                return p;
            }
            heap.give(reserve, RESERVE);
            heap.alloc(l)
        }
    }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        let _irq = IrqOff::new();
        let mut heap = self.0.lock();
        // SAFETY: as above; `p` came from `alloc(l)`.
        unsafe { heap.dealloc(p, l) }
    }
}
/// Bytes kept back for when there is no other memory.
const RESERVE: usize = 8 << 20;

/// Memory the heap has and nobody uses, in bytes.
#[cfg(target_os = "none")]
#[no_mangle]
extern "C" fn loos_heap_free_bytes() -> u64 {
    let _irq = IrqOff::new();
    A.0.lock().free_run_bytes() as u64
}

#[cfg(target_os = "none")]
#[global_allocator]
static A: KAlloc = KAlloc(loos_ksync::SpinLock::new(heap::Heap::new(kalloc_grow)));

#[cfg(target_os = "none")]
#[panic_handler]
fn panic(info: &core::panic::PanicInfo) -> ! {
    // Formatted into a stack buffer: the panic may come from an exhausted heap.
    struct Buf([u8; 384], usize);
    impl core::fmt::Write for Buf {
        fn write_str(&mut self, s: &str) -> core::fmt::Result {
            for &c in s.as_bytes() {
                if self.1 < self.0.len() - 2 && c != 0 {
                    self.0[self.1] = c;
                    self.1 += 1;
                }
            }
            Ok(())
        }
    }
    log::serial_direct();
    let mut b = Buf([0; 384], 0);
    let _ = core::fmt::write(&mut b, format_args!("LoOS kernel: Rust panic: {info}\n"));
    let n = b.1;
    console::open();
    log::say(core::str::from_utf8(&b.0[..n]).unwrap_or("LoOS kernel: Rust panic
"));
    console::flush();
    loop {
        core::hint::spin_loop();
    }
}

/// Callers hold the kernel lock ([`klock`]).
struct Exec(UnsafeCell<Option<ObjectManager>>);
// SAFETY: see above.
unsafe impl Sync for Exec {}
static EXEC: Exec = Exec(UnsafeCell::new(None));

/// The executive: processes, handles and objects.
#[allow(clippy::mut_from_ref)]
pub fn executive() -> &'static mut Option<ObjectManager> {
    // SAFETY: see `Exec`.
    unsafe { &mut *EXEC.0.get() }
}

extern "C" {
    fn time_us() -> u64;
}
/// Has nothing to do until an interrupt, at most this long. Others have the kernel meanwhile ([`klock`]): keep no reference
/// into the file tree, the network or a service across this call.
pub fn idle_us(us: u32) {
    if thread::here() {
        return thread::sleep_us(us);
    }
    // SAFETY: monotonic clock.
    stat::main_loop_step(unsafe { time_us() });
    stat::main_loop_woke(smp::boot_idle(us));
}
/// Waits without letting others have the kernel.
pub fn delay_ms(ms: u32) {
    let start = log::now_ms();
    while log::now_ms().wrapping_sub(start) < ms {
        core::hint::spin_loop();
    }
}

/// Register frame passed by the trap path (matches `struct ktrap_frame` in trap.h).
#[repr(C)]
pub struct TrapFrame {
    /// RAX..R15 in x64 encoding order.
    pub gpr: [u64; 16],
    /// Vector and error code.
    pub vector: u64,
    /// Error code (0 when the CPU pushes none).
    pub error: u64,
    /// Interrupt return frame.
    pub rip: u64,
    /// Code segment.
    pub cs: u64,
    /// Flags.
    pub rflags: u64,
}

/// Writes a crash dump without allocating. Returns its size or -1.
#[no_mangle]
pub unsafe extern "C" fn loos_kbugcheck_dump(
    out: *mut u8, cap: usize, code: u32, params4: *const u64, f: *const TrapFrame, cr2: u64, frames: *const u64, nframes: usize,
) -> i64 {
    if out.is_null() || params4.is_null() || f.is_null() {
        return -1;
    }
    // SAFETY: caller guarantees buffer/array lengths.
    unsafe {
        let p = core::slice::from_raw_parts(params4, 4);
        let f = &*f;
        let h = Header { bugcheck: loos_kdump::BugCheck::new(code, [p[0], p[1], p[2], p[3]]), time_ns: 0, cpu: 0, ncpus: 1, build_id: 0 };
        let Ok(mut w) = DumpWriter::begin(SliceSink::new(core::slice::from_raw_parts_mut(out, cap)), &h) else { return -1 };
        let ctx = Context { gpr: f.gpr, rip: f.rip, rflags: f.rflags, cr: [0, 0, cr2, 0], cs: f.cs as u16, ss: 0x10 };
        let ok = w.context(&ctx).is_ok() && (nframes == 0 || w.stack(core::slice::from_raw_parts(frames, nframes)).is_ok());
        match (ok, w.finish()) {
            (true, Ok((_, n))) => n as i64,
            _ => -1,
        }
    }
}

/// Stop-code name as a NUL-terminated string written into out (cap bytes). Returns its length.
#[no_mangle]
pub unsafe extern "C" fn loos_kbugcheck_name(code: u32, out: *mut u8, cap: usize) -> usize {
    let s = loos_kdump::bugcheck::name(code).as_bytes();
    if !out.is_null() && cap > 0 {
        let n = s.len().min(cap - 1);
        // SAFETY: out has cap bytes.
        unsafe {
            core::ptr::copy_nonoverlapping(s.as_ptr(), out, n);
            *out.add(n) = 0;
        }
    }
    s.len()
}
