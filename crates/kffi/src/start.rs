//! `kmain`: from the boot loader's hand-off to the console.
//!
//! The kernel brings up memory, processors and its own services, loads the modules the loader brought (storage and
//! btrfs), mounts the root volume, and loads everything else from there. Only then does something run in the
//! foreground: by default the GUI module, and the console whenever nothing else does.
use crate::conf::{self, BootInfo};
use crate::{bootmenu, cli, console, dump, input, kprintln, kwarn, modules, signing, tree};
use alloc::format;
use alloc::string::String;
use loos_kernel::{ObjectManager, SyscallArgs};

const MAGIC: u64 = u64::from_le_bytes(*b"LOOSBOOT");
/// Never changes: see `bootinfo.h`.
const VERSION: u32 = 2;
const TYPE_USABLE: u32 = 1;

/// `struct loos_mem_entry`.
#[repr(C)]
struct MemEntry {
    base: u64,
    length: u64,
    ty: u32,
    attr: u32,
}

/// `struct acpi_cpus` (kernel.h).
#[repr(C)]
struct Cpus {
    count: u32,
    apic_id: [u32; 256],
    lapic_phys: u64,
    ok: i32,
}

extern "C" {
    static k_blob: u8;
    static k_blob_size: u64;
    fn trap_init(b: *const BootInfo);
    fn kalloc_init(b: *const BootInfo);
    fn kalloc_pmm_init();
    fn time_init();
    fn vm_pte(cr3: u64, va: u64, size: *mut u64) -> u64;
    fn acpi_parse_madt(rsdp: u64, out: *mut Cpus) -> i32;
    fn smp_start_aps(b: *const BootInfo, cpus: *const Cpus) -> u32;
    fn bugcheck_selftest(what: *const u8);
}

fn crc32(data: &[u8]) -> u32 {
    !data.iter().fold(!0u32, |c, &b| (0..8).fold(c ^ u32::from(b), |c, _| c >> 1 ^ 0xedb8_8320 & 0u32.wrapping_sub(c & 1)))
}

/// Ends a test run in QEMU (`isa-debug-exit`); harmless on other machines.
fn test_exit(code: u8) -> ! {
    crate::log::serial_direct();
    crate::log::outb(0xf4, code);
    loop {
        // SAFETY: nothing is left to do.
        unsafe { core::arch::asm!("hlt") };
    }
}

fn die(why: &str) -> ! {
    kprintln!("LoOS kernel: {why}");
    test_exit(0x11)
}

/// Text must be read-only and executable, constants read-only, data writable, and only that.
fn check_wx(b: &BootInfo) {
    static mut DATA: u64 = 1;
    static RODATA: [u8; 8] = *b"rodata\0\0";
    // SAFETY: reads the live page tables.
    let pte = |a: usize| unsafe { vm_pte(b.cr3, a as u64, core::ptr::null_mut()) };
    let nx = |p: u64| p >> 63 != 0;
    let w = |p: u64| p & 2 != 0;
    let (t, r, d) = (pte(kmain as *const () as usize), pte(RODATA.as_ptr() as usize), pte(core::ptr::addr_of!(DATA) as usize));
    let text = t != 0 && !nx(t) && !w(t);
    let ro = r != 0 && nx(r) && !w(r);
    let data = d != 0 && nx(d) && w(d);
    // SAFETY: the write must succeed on the data page.
    unsafe { core::ptr::write_volatile(core::ptr::addr_of_mut!(DATA), 2) };
    let show = |ok, s| if ok { s } else { "BAD" };
    kprintln!("W^X: text {}, rodata {}, data {}{}", show(text, "r-x"), show(ro, "r--"), show(data, "rw-"), if text && ro && data { " ok" } else { " FAILED" });
}

fn report_boot(b: &BootInfo) {
    // SAFETY: constants of the kernel image.
    let blob = unsafe { core::slice::from_raw_parts(core::ptr::addr_of!(k_blob), k_blob_size as usize) };
    kprintln!("boot: {}, KASLR {}, kernel phys {:#018x} virt {:#018x} size {}", if conf::is_uefi() { "UEFI" } else { "BIOS" }, if b.flags & 2 != 0 { "on" } else { "off" }, b.kernel_phys, b.kernel_virt, b.kernel_size);
    let test = conf::flag("loos.test");
    if test {
        kprintln!("blob: {} bytes, crc32 {:#018x}", blob.len(), crc32(blob));
    }
    // SAFETY: the loader's memory map.
    let map = unsafe { core::slice::from_raw_parts(b.mmap_phys as *const MemEntry, b.mmap_count as usize) };
    if map.windows(2).any(|w| w[1].base < w[0].base + w[0].length) {
        die("memory map is not sorted/disjoint");
    }
    let usable: u64 = map.iter().filter(|e| e.ty == TYPE_USABLE).map(|e| e.length).sum();
    kprintln!("memory: {} ranges, usable {} MiB", map.len(), usable >> 20);
    for (name, data) in conf::modules() {
        // Checksums only for the boot tests: hundreds of MiB would take minutes.
        let sum = if test && data.len() <= 16 << 20 { format!(", crc32 {:#018x}", crc32(data)) } else { String::new() };
        kprintln!("module: {name} {} bytes{sum}", data.len());
    }
    kprintln!("cmdline: {}", conf::cmdline());
}

/// Creates the executive and the System process with its initial thread, and one more through the system call path.
fn start_executive(cpus: u32) {
    let m = crate::executive().insert(ObjectManager::with_cpus(cpus));
    let pid = m.create_process(None).ok().filter(|(h, _)| m.create_thread(*h).is_ok()).map_or(0, |(_, pid)| pid);
    let ok = loos_kernel::dispatch(m, 6, SyscallArgs([0; 6])).status as i32 == 0;
    kprintln!("executive: System pid {pid}, syscalls {}", if ok { "ok" } else { "FAILED" });
}

fn foreground(name: &str, args: &str) -> Option<i32> {
    modules::run(name, args).map_err(|e| kwarn!("module: {e}")).ok()
}

/// # Safety
/// Called once by `_kstart` with the loader's block.
#[no_mangle]
pub unsafe extern "C" fn kmain(b: *mut BootInfo) -> ! {
    // SAFETY: the loader's block, identity mapped, checked right below.
    let bi = unsafe { &*b };
    crate::klock::enter(); // for good: only `idle_us` lets other processors in
    kprintln!("LoOS kernel: entered at {:#018x}", kmain as *const () as usize);
    if bi.magic != MAGIC || bi.version != VERSION || bi.size as usize != core::mem::size_of::<BootInfo>() {
        die("BAD BOOTINFO: the boot loader and the kernel are from different versions");
    }
    // SAFETY: the start-up order of the C half: traps, memory, time.
    unsafe {
        trap_init(b);
        kalloc_init(b);
        kalloc_pmm_init();
        time_init();
        conf::set(b);
    }
    crate::memory::keep_reserve();
    conf::unpack_modules();
    let [_, w, h, bpp, _] = bi.framebuffer;
    if bi.fb_phys != 0 {
        kprintln!("framebuffer {w}x{h}x{bpp} at {:#018x}", bi.fb_phys);
        if !console::init(bi, conf::flag("loos.verbose")) {
            kprintln!("console: framebuffer not usable (needs 32 bpp, 640x400..8192x8192, enough RAM)");
        }
    }
    report_boot(bi);
    check_wx(bi);

    // The modules the loader brought: storage and the file system. Only signed ones load from here to `boot_done`.
    modules::load_boot_set();
    if let Err(why) = tree::mount_root() {
        kwarn!("vfs: NO ROOT VOLUME: {why}");
        undo_failed_update();
        kwarn!("vfs: drivers and the desktop are on it. Keyboards do not work without it, only the console on the serial line.");
        kwarn!("vfs: LoOS installation media can repair this system. To turn the machine off, hold its power button.");
    }
    tree::place_own_modules();
    let crash = dump::boot_report();
    modules::load_defaults();

    kprintln!("install: media {}", if conf::flag("installer") { "is installer" } else if conf::accounts().is_some() { "is an installed system" } else { "is a live system" });

    let test = conf::flag("loos.test");
    bootmenu::run(crash, if test { 0 } else { 1500 });
    let safe = conf::flag("safemode");
    if safe {
        kprintln!("boot: SAFE MODE");
    }

    let mut cpus = Cpus { count: 1, apic_id: [0; 256], lapic_phys: 0, ok: 0 };
    // SAFETY: the loader's RSDP; then the processors it lists, once.
    let online = unsafe {
        let ok = acpi_parse_madt(bi.rsdp_phys, &mut cpus) == 0;
        kprintln!("ACPI: RSDP {:#018x}{}", bi.rsdp_phys, if ok { format!(", MADT lists {} CPUs", cpus.count) } else { ", no MADT".into() });
        if safe { 1 } else { smp_start_aps(b, &cpus) }
    };
    crate::smp::note_cpu(0);
    crate::log::serial_listen();
    kprintln!("SMP: {online} CPUs online");
    let result = |ok| if ok { "ok" } else { "FAILED" };
    if online > 1 {
        match crate::smp::selftest(online) {
            Ok(()) => kprintln!("smp: workers ok"),
            Err(why) => kprintln!("smp: workers FAILED: {why}"),
        }
    }
    if conf::flag("loos.tlbtest") {
        kprintln!("tlb: ring3 shootdown {}", result(crate::smp::tlb_selftest(online)));
    }
    start_executive(online);
    crate::log::start();
    if let Some(what) = conf::arg("loos.bugcheck") {
        // SAFETY: a NUL-terminated string; crashes on purpose.
        unsafe { bugcheck_selftest(format!("{what}\0").as_ptr()) };
    }
    // Drivers named on the command line are still part of the start: they must be signed.
    if conf::flag("loos.ko") || conf::flag("loos.sys") {
        foreground("driver-compat", "boot");
    }
    signing::boot_done();
    kprintln!("LoOS kernel: ready");

    if let Some(url) = conf::arg("loos.fetch") {
        foreground("net", &format!("fetch {url}"));
    }
    if conf::flag("loos.soundtest") {
        foreground("hda", "test");
    }
    if let Some(cmd) = conf::arg("loos.lin").filter(|c| !c.is_empty()) {
        foreground("linux", &format!("boot {cmd}"));
        if conf::flag("loos.lin.stop") {
            kprintln!("lin: gui proof complete");
            test_exit(0x10);
        }
    }
    if conf::flag("loos.gui") || conf::flag("loos.win") {
        foreground("windows", "");
    }
    if conf::flag("installer") && conf::flag("installer.auto") {
        foreground("installer", "auto");
        finish();
    }
    // The desktop starts by itself, unless the boot configuration says `loos.cli` or left the module out.
    if !conf::flag("loos.cli") && modules::is_loaded("gui") {
        foreground("gui", "");
    } else if modules::starts_by_itself("gui") {
        undo_failed_update();
    }
    if test {
        finish();
    }
    cli::forget_user();
    input::reset();
    cli::run()
}

/// If this is the one try an update gets, goes back to the version before it: that is what the loader starts next.
fn undo_failed_update() {
    if conf::flag("loos.trial") {
        kwarn!("update: this is the first start of an update, and it did not work. Going back to the version before it in 15 seconds.");
        crate::delay_ms(15_000);
        crate::power::restart();
    }
}

fn finish() -> ! {
    kprintln!("LoOS kernel: stage 0 done");
    test_exit(0x10)
}
