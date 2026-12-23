//! ELF module loader: lay out allocatable sections in one mapping, resolve
//! symbols against the Linux host, apply relocations, and call
//! `init_module` (SysV, so no ABI trampolines are needed).
//!
//! On the host the image is an anonymous RWX `mmap`; in the kernel it is
//! `kalloc` memory tightened per-section with `vm_protect` (text RX, data
//! RW-) exactly like `.sys` loading in `loos-syshost`.

use crate::elf::{self, KoImage, SHT_NOBITS, SHT_PROGBITS};
use crate::host::{self, LinuxHost};
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;
use core::ffi::c_void;
use core::ptr;

#[cfg(not(target_os = "none"))]
unsafe extern "C" {
    fn mmap(addr: *mut c_void, len: usize, prot: i32, flags: i32, fd: i32, off: i64) -> *mut c_void;
    fn munmap(addr: *mut c_void, len: usize) -> i32;
}

const PROT_READ: i32 = 1;
const PROT_WRITE: i32 = 2;
const PROT_EXEC: i32 = 4;

#[cfg(target_os = "none")]
struct ExecPool(core::cell::UnsafeCell<Vec<(usize, usize)>>);
// SAFETY: only touched from the BSP driver-loading path.
#[cfg(target_os = "none")]
unsafe impl Sync for ExecPool {}
#[cfg(target_os = "none")]
static EXEC_POOL: ExecPool = ExecPool(core::cell::UnsafeCell::new(Vec::new()));

#[cfg(target_os = "none")]
fn exec_pool() -> &'static mut Vec<(usize, usize)> {
    // SAFETY: see the Sync impl above.
    unsafe { &mut *EXEC_POOL.0.get() }
}

/// Allocate executable memory for a module image (host: mmap; kernel: a
/// recyclable pool backed by `kalloc` + `vm_protect`).
pub(crate) fn alloc_exec_mem(len: usize) -> *mut u8 {
    if len == 0 {
        return ptr::null_mut();
    }
    #[cfg(not(target_os = "none"))]
    {
        // SAFETY: anonymous private RWX mapping below 4 GiB (MAP_32BIT) so
        // R_X86_64_32S relocations against the image fit in i32, exactly as
        // they do against the kernel's identity-mapped image in ring 0.
        let p = unsafe { mmap(ptr::null_mut(), len, PROT_READ | PROT_WRITE | PROT_EXEC, 0x22 | 0x40, -1, 0) };
        if p == (-1isize) as *mut c_void || p.is_null() {
            ptr::null_mut()
        } else {
            p as *mut u8
        }
    }
    #[cfg(target_os = "none")]
    {
        unsafe extern "C" {
            fn kalloc(size: u64, align: u64) -> *mut u8;
            fn vm_protect(va: u64, len: u64, writable: i32, executable: i32) -> i32;
        }
        let need = (len + 0xfff) & !0xfff;
        let pool = exec_pool();
        if let Some(pos) = pool.iter().position(|(_, cap)| *cap >= need) {
            let (base, cap) = pool.remove(pos);
            if cap > need {
                pool.push((base + need, cap - need));
            }
            let p = base as *mut u8;
            // SAFETY: recycled block is ours; restore RWX before clearing it
            // because the previous image may have tightened its sections.
            unsafe {
                vm_protect(base as u64, need as u64, 1, 1);
                ptr::write_bytes(p, 0, need);
            }
            return p;
        }
        // SAFETY: kernel bump allocator + page-flag adjustment.
        let p = unsafe { kalloc(need as u64, 4096) };
        if !p.is_null() && unsafe { vm_protect(p as u64, need as u64, 1, 1) } != 0 {
            return ptr::null_mut();
        }
        p
    }
}

/// Free executable memory. On the host this unmaps; in the kernel the block goes back to the loader pool for reuse.
pub(crate) fn free_exec_mem(p: *mut u8, len: usize) {
    if p.is_null() || len == 0 {
        return;
    }
    #[cfg(not(target_os = "none"))]
    {
        // SAFETY: p came from alloc_exec_mem with this length.
        unsafe { munmap(p as *mut c_void, len) };
    }
    #[cfg(target_os = "none")]
    {
        let need = (len + 0xfff) & !0xfff;
        let pool = exec_pool();
        if !pool.iter().any(|(base, _)| *base == p as usize) {
            pool.push((p as usize, need));
        }
    }
}

fn align_up(v: usize, a: usize) -> usize {
    if a <= 1 {
        v
    } else {
        (v + a - 1) & !(a - 1)
    }
}

/// A mapped module image.
pub struct LoadedKo {
    pub base: *mut u8,
    pub size: usize,
    pub image: KoImage,
    /// Runtime address per section (0 when not allocated).
    section_addrs: Vec<u64>,
    pub init_addr: u64,
    pub cleanup_addr: u64,
    /// Image-local `jiffies` cell address (0 when the module does not
    /// reference it); the host syncs tick values into it.
    pub jiffies_cell: u64,
    /// Undefined symbols with no host implementation: `name`.
    pub unresolved: Vec<String>,
}

impl LoadedKo {
    /// Unmap the image. Idempotent.
    pub fn unload(&mut self) {
        free_exec_mem(self.base, self.size);
        self.base = ptr::null_mut();
    }

    /// Runtime address of a defined symbol by name.
    pub fn symbol_addr(&self, name: &str) -> Option<u64> {
        let sym = self.image.symbols.iter().find(|s| s.name == name && s.is_defined())?;
        let sec = *self.section_addrs.get(sym.shndx as usize)?;
        (sec != 0).then_some(sec + sym.value)
    }
}

impl Drop for LoadedKo {
    fn drop(&mut self) {
        self.unload();
    }
}

/// Load `file` (a `.ko`) without calling init yet.
pub fn load_ko(file: &[u8]) -> Result<LoadedKo, String> {
    let image = elf::parse(file).map_err(|e| e.to_string())?;

    // Layout allocatable sections page-aligned in one image.
    let mut section_rvas: Vec<usize> = vec![0; image.sections.len()];
    let mut section_addrs: Vec<u64> = vec![0; image.sections.len()];
    let mut offset = 0usize;
    for (i, s) in image.sections.iter().enumerate() {
        if s.flags & elf::SHF_ALLOC == 0 {
            continue;
        }
        offset = align_up(offset, 0x1000);
        offset = align_up(offset, s.addralign.max(1) as usize);
        section_rvas[i] = offset;
        offset += s.size as usize;
    }
    // GOT area appended after the sections, then PLT thunks for undefined
    // symbols: PC32/PLT32 relocations cannot reach host text across the
    // >2 GiB gap between the image mapping and the host binary, so extern
    // calls go through local `jmp [rip+0]; .quad target` thunks (the same
    // trick a real PLT plays, and required in-kernel too).
    // GOT and thunks each get their own page(s): per-section vm_protect
    // in the kernel must never mark the thunk page NX.
    let got_base_off = align_up(offset, 0x1000);
    let ngot = image.symbols.len();
    let nundef = image.symbols.iter().filter(|s| s.is_undefined()).count();
    // Image-local cells for extern *data* symbols (jiffies & friends): a
    // guest PC32 data reference cannot reach host memory across the gap,
    // so those symbols resolve to a nearby cell the host keeps in sync.
    let ndata = image.symbols.iter().filter(|s| s.is_undefined() && host::is_data_symbol(&s.name)).count();
    let cell_base_off = align_up(got_base_off + ngot * 8, 8);
    let thunk_base_off = align_up(cell_base_off + ndata * 8, 0x1000);
    let total = thunk_base_off + nundef * 16 + 0x1000;

    let base = alloc_exec_mem(total);
    if base.is_null() {
        return Err("allocating module image failed".to_string());
    }
    // SAFETY: fresh allocation of `total` bytes.
    unsafe { ptr::write_bytes(base, 0, total) };
    for (i, s) in image.sections.iter().enumerate() {
        if section_rvas[i] != 0 || s.flags & elf::SHF_ALLOC != 0 {
            section_addrs[i] = (base as u64) + section_rvas[i] as u64;
        }
        if s.sh_type == SHT_PROGBITS && s.size > 0 && s.flags & elf::SHF_ALLOC != 0 {
            let Some(bytes) = file.get(s.offset as usize..s.offset as usize + s.size as usize) else {
                free_exec_mem(base, total);
                return Err(format!("section {} outside file", s.name));
            };
            // SAFETY: destination inside the image allocation.
            unsafe { ptr::copy_nonoverlapping(bytes.as_ptr(), base.add(section_rvas[i]), bytes.len()) };
        }
        let _ = SHT_NOBITS; // NOBITS ranges are the zero fill above.
    }

    // Resolve symbols. `sym_values` is what code references see (the local
    // PLT thunk for externs, so PC32/PLT32 reach across the >2 GiB gap);
    // `sym_targets` is the true address, used where data semantics apply
    // (ABS64 static initializers, GOT slot contents) — e.g. a module's
    // `&param_ops_int` must be the host struct, not a code trampoline.
    let mut sym_values: Vec<u64> = vec![0; image.symbols.len()];
    let mut sym_targets: Vec<u64> = vec![0; image.symbols.len()];
    let mut unresolved: Vec<String> = Vec::new();
    let got_addr = |idx: usize| (base as u64) + (got_base_off + idx * 8) as u64;
    let mut thunk_ord = 0usize;
    let mut cell_ord = 0usize;
    let mut jiffies_cell = 0u64;
    for (i, sym) in image.symbols.iter().enumerate() {
        if sym.shndx == 0xfff1 {
            sym_values[i] = sym.value; // ABS (SHN_ABS)
            sym_targets[i] = sym.value;
        } else if sym.is_defined() {
            sym_values[i] = section_addrs[sym.shndx as usize] + sym.value;
            sym_targets[i] = sym_values[i];
        } else if sym.is_undefined() {
            let target = match host::resolve_symbol(&sym.name) {
                Some(addr) => addr as u64,
                None => {
                    unresolved.push(sym.name.clone());
                    host::unresolved_stub_addr() as u64
                }
            };
            sym_targets[i] = target;
            if host::is_data_symbol(&sym.name) {
                // Data symbol: PC32 references land on an image-local
                // cell (zeroed with the image; the host syncs values
                // such as jiffies ticks into it after load).
                let cell = (base as u64) + (cell_base_off + cell_ord * 8) as u64;
                cell_ord += 1;
                if sym.name == "jiffies" {
                    jiffies_cell = cell;
                }
                sym_values[i] = cell;
            } else {
                // Local PLT thunk: jmp [rip+0]; .quad target
                let thunk_off = thunk_base_off + thunk_ord * 16;
                thunk_ord += 1;
                let thunk_addr = (base as u64) + thunk_off as u64;
                // SAFETY: thunk area is inside the image allocation.
                unsafe {
                    let t = base.add(thunk_off);
                    ptr::copy_nonoverlapping([0xFF, 0x25, 0x00, 0x00, 0x00, 0x00].as_ptr(), t, 6);
                    ptr::write_unaligned(t.add(6) as *mut u64, target);
                }
                sym_values[i] = thunk_addr;
            }
            // SAFETY: GOT slot inside the image tail. Contents are the true
            // target (data semantics); indirect calls through it still work.
            unsafe { ptr::write_unaligned((got_addr(i)) as *mut u64, target) };
        }
    }

    // Relocations.
    for rel in &image.relocations {
        if rel.rtype == elf::rtype::NONE {
            continue;
        }
        let Some(&sec_base) = section_addrs.get(rel.section) else { continue };
        if sec_base == 0 {
            continue;
        }
        let p = sec_base + rel.offset;
        let s = sym_values.get(rel.sym).copied().unwrap_or(0);
        let a = rel.addend;
        // SAFETY: P is inside the mapped image (validated section ranges).
        unsafe {
            match rel.rtype {
                elf::rtype::ABS64 => {
                    let t = sym_targets.get(rel.sym).copied().unwrap_or(s);
                    ptr::write_unaligned(p as *mut u64, (t as i64).wrapping_add(a) as u64)
                }
                elf::rtype::PC64 => ptr::write_unaligned(p as *mut i64, (s as i64).wrapping_add(a) - p as i64),
                elf::rtype::PC32 | elf::rtype::PLT32 => {
                    let v = (s as i64).wrapping_add(a) - p as i64;
                    ptr::write_unaligned(p as *mut i32, v as i32);
                }
                elf::rtype::ABS32 => ptr::write_unaligned(p as *mut u32, ((s as i64).wrapping_add(a)) as u32),
                elf::rtype::ABS32S => ptr::write_unaligned(p as *mut i32, ((s as i64).wrapping_add(a)) as i32),
                elf::rtype::GOT32 => ptr::write_unaligned(p as *mut u32, (got_addr(rel.sym) as i64 + a) as u32),
                elf::rtype::GOTPCREL => {
                    let v = (got_addr(rel.sym) as i64).wrapping_add(a) - p as i64;
                    ptr::write_unaligned(p as *mut i32, v as i32);
                }
                41 | 42 => {
                    // GOTPCRELX/REX_GOTPCRELX: subset treats as GOTPCREL.
                    let v = (got_addr(rel.sym) as i64).wrapping_add(a) - p as i64;
                    ptr::write_unaligned(p as *mut i32, v as i32);
                }
                other => {
                    free_exec_mem(base, total);
                    return Err(format!("unsupported relocation type {other}"));
                }
            }
        }
    }

    // Kernel: tighten protections per section before any guest code runs.
    #[cfg(target_os = "none")]
    {
        unsafe extern "C" {
            fn vm_protect(va: u64, len: u64, writable: i32, executable: i32) -> i32;
        }
        for (i, s) in image.sections.iter().enumerate() {
            if section_addrs[i] == 0 || s.size == 0 {
                continue;
            }
            // SAFETY: ranges are inside the image just loaded. Failure means
            // the section keeps wider rights than intended: refuse the load.
            let st = unsafe {
                vm_protect(
                    section_addrs[i],
                    s.size,
                    if s.flags & elf::SHF_WRITE != 0 { 1 } else { 0 },
                    if s.flags & elf::SHF_EXECINSTR != 0 { 1 } else { 0 },
                )
            };
            if st != 0 {
                free_exec_mem(base, total);
                return Err("vm_protect failed for module image".to_string());
            }
        }
    }

    let sym_addr = |name: &str| -> u64 {
        image
            .symbols
            .iter()
            .find(|s| s.name == name && s.is_defined())
            .map(|s| section_addrs[s.shndx as usize] + s.value)
            .unwrap_or(0)
    };
    Ok(LoadedKo {
        base,
        size: total,
        init_addr: sym_addr("init_module"),
        cleanup_addr: sym_addr("cleanup_module"),
        jiffies_cell,
        image,
        section_addrs,
        unresolved,
    })
}

/// Hardware description passed to a native LoOS ELF driver's `init_module`.
/// Native drivers are self-contained ELF64 relocatable objects with
/// `init_module(const NativeDevice *) -> i32` and an optional
/// `cleanup_module() -> i32`, and no unresolved imports.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct NativeDevice {
    /// PCI vendor ID.
    pub vendor: u16,
    /// PCI device ID.
    pub device: u16,
    /// PCI subsystem vendor ID.
    pub subsystem_vendor: u16,
    /// PCI subsystem ID.
    pub subsystem: u16,
    /// Packed PCI class code.
    pub class_code: u32,
    /// Legacy interrupt line.
    pub irq: u32,
    /// BAR0 physical base.
    pub bar0_phys: u64,
    /// BAR0 size in bytes.
    pub bar0_size: u64,
    /// Identity-mapped BAR0 pointer (null if not mapped).
    pub bar0_ptr: *mut u8,
}

/// Load a self-contained native LoOS ELF driver. Unlike a Linux `.ko`, a
/// native driver may not import host symbols; it gets its hardware resources
/// in [`NativeDevice`] through `init_module` and MMIO through the mapped BAR.
pub fn load_native(file: &[u8]) -> Result<LoadedKo, String> {
    let img = elf::parse(file).map_err(|e| e.to_string())?;
    if let Some(name) = img.undefined().into_iter().next() {
        return Err(format!("native LoOS driver has unresolved import '{name}'"));
    }
    if img.find_symbol("init_module").is_none() {
        return Err("native LoOS driver has no init_module entry".to_string());
    }
    load_ko(file)
}

/// Call a native LoOS driver's `init_module(const NativeDevice *) -> i32`.
pub fn call_native_init(loaded: &LoadedKo, dev: &NativeDevice) -> i32 {
    if loaded.init_addr == 0 {
        return -38;
    }
    type InitFn = extern "C" fn(*const NativeDevice) -> i32;
    // SAFETY: entry is in the executable image loaded by `load_native`.
    let f: InitFn = unsafe { core::mem::transmute(loaded.init_addr as usize) };
    f(dev as *const NativeDevice)
}

/// Call a native LoOS driver's optional no-argument `cleanup_module`.
pub fn call_native_cleanup(loaded: &LoadedKo) -> i32 {
    call_entry(loaded.cleanup_addr)
}

/// Call a guest `int (*)(void)` entry (SysV direct — Linux ABI matches).
fn call_entry(addr: u64) -> i32 {
    if addr == 0 {
        return -38; // -ENOSYS
    }
    type InitFn = extern "C" fn() -> i32;
    let f: InitFn = unsafe { core::mem::transmute(addr as usize) };
    f()
}

/// Signature gate for the kernel loader: `bytes` must carry a LOOSSIG1
/// trailer whose chain reaches the pinned LoOS root and whose image digest
/// matches its signature. Unsigned, self-signed (untrusted) and tampered
/// images are all refused unless the per-boot test-signing switch explicitly
/// allows a wholly unsigned image (see `codesign::driver_signature_ok`).
pub fn loos_signature_ok(bytes: &[u8]) -> bool {
    loos_security::codesign::driver_signature_ok(bytes)
}

/// Names (prefix-stripped) of the module parameters a loaded image
/// declares via `__param_*` symbols (the sysfs listing equivalent).
pub fn module_params(loaded: &LoadedKo) -> Vec<String> {
    let mut out = Vec::new();
    for sym in &loaded.image.symbols {
        if !(sym.is_defined() && sym.name.starts_with("__param_")) {
            continue;
        }
        let Some(&sec) = loaded.section_addrs.get(sym.shndx as usize) else { continue };
        if sec == 0 {
            continue;
        }
        if let Some(short) = param_short_name(sec + sym.value) {
            out.push(short);
        }
    }
    out
}

/// Read a `struct kernel_param`'s name at `kp`, stripped of its
/// `KBUILD_MODNAME.` prefix ("parammod.bump" -> "bump").
fn param_short_name(kp: u64) -> Option<String> {
    // SAFETY: kp is a guest kernel_param in the loaded image.
    let name_ptr = unsafe { ptr::read_unaligned(kp as *const *const u8) };
    if name_ptr.is_null() {
        return None;
    }
    // SAFETY: parameter names are NUL-terminated strings in the image.
    let full = unsafe { core::ffi::CStr::from_ptr(name_ptr as *const core::ffi::c_char) }.to_string_lossy().into_owned();
    Some(full.rsplit('.').next().unwrap_or(&full).to_string())
}

/// Apply insmod-style `name=value` parameters before init (like the real
/// loader's `parse_args`): each declared `__param_*` whose short name
/// matches gets `ops.set(value, kp)` called. Unknown parameter names and
/// values the type's setter rejects are errors, as in the kernel.
pub fn apply_module_params(host: &mut LinuxHost, loaded: &LoadedKo, params: &[(String, String)]) -> Result<(), String> {
    if params.is_empty() {
        return Ok(());
    }
    type ParamSet = extern "C" fn(*const core::ffi::c_char, *const u8) -> i32;
    let prev = host::set_current(host);
    let mut used = vec![false; params.len()];
    let mut result: Result<(), String> = Ok(());
    'params: for sym in &loaded.image.symbols {
        if !(sym.is_defined() && sym.name.starts_with("__param_")) {
            continue;
        }
        let Some(&sec) = loaded.section_addrs.get(sym.shndx as usize) else { continue };
        if sec == 0 {
            continue;
        }
        let kp = sec + sym.value;
        let Some(short) = param_short_name(kp) else { continue };
        let Some(idx) = params.iter().position(|(n, _)| n == &short) else { continue };
        // SAFETY: kp.ops at +8 per struct kernel_param.
        let ops = unsafe { ptr::read_unaligned((kp + 8) as *const u64) };
        if ops == 0 {
            result = Err(format!("parameter '{short}' has no ops"));
            break 'params;
        }
        // SAFETY: ops.set at +8 per struct kernel_param_ops.
        let set_addr = unsafe { ptr::read_unaligned((ops + 8) as *const u64) };
        if set_addr == 0 {
            result = Err(format!("parameter '{short}' is read-only"));
            break 'params;
        }
        // The value is leaked: charp setters keep the pointer for the
        // module's lifetime, exactly like the kernel's insmod buffer.
        let value = alloc::ffi::CString::new(params[idx].1.as_bytes()).unwrap_or_default();
        let leaked = alloc::boxed::Box::leak(alloc::boxed::Box::new(value));
        // SAFETY: SysV; ops.set may be a host setter or a guest-custom one.
        let set_fn: ParamSet = unsafe { core::mem::transmute(set_addr as usize) };
        let rc = set_fn(leaked.as_ptr() as *const core::ffi::c_char, kp as *const u8);
        if rc != 0 {
            result = Err(format!("parameter '{}': invalid value '{}' ({rc})", params[idx].0, params[idx].1));
            break 'params;
        }
        used[idx] = true;
    }
    if result.is_ok() {
        if let Some((name, _)) = params.iter().zip(&used).find(|(_, u)| !**u).map(|(p, _)| p) {
            result = Err(format!("unknown module parameter '{name}'"));
        }
    }
    host::set_current(prev);
    result
}

/// Load, apply module parameters, and initialize a module against `host`.
/// Returns the image and the `init_module` status (0 = success).
/// See [`load_native`] for the LoOS-native driver ABI.
pub fn load_and_init_params(host: &mut LinuxHost, file: &[u8], params: &[(String, String)]) -> Result<(LoadedKo, i32), String> {
    // Host is current during relocation too: per-host symbols (jiffies)
    // resolve against this host's state.
    let prev = host::set_current(host);
    let loaded = load_ko(file);
    host::set_current(prev);
    let loaded = loaded?;
    // Point the guest-visible jiffies cell at this image's local cell.
    host::set_jiffies_cell(host, loaded.jiffies_cell);
    apply_module_params(host, &loaded, params)?;
    let prev = host::set_current(host);
    let status = call_entry(loaded.init_addr);
    host::set_current(prev);
    Ok((loaded, status))
}

/// Load and initialize a module against `host` (no parameters). Returns
/// the image and the `init_module` status (0 = success).
pub fn load_and_init(host: &mut LinuxHost, file: &[u8]) -> Result<(LoadedKo, i32), String> {
    load_and_init_params(host, file, &[])
}

/// Call `cleanup_module` if the module has one.
pub fn call_cleanup(host: &mut LinuxHost, loaded: &LoadedKo) -> i32 {
    if loaded.cleanup_addr == 0 {
        return -38;
    }
    let prev = host::set_current(host);
    let rc = call_entry(loaded.cleanup_addr);
    host::set_current(prev);
    rc
}
