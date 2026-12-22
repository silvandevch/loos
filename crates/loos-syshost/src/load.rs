//! Loading and calling guest `.sys` code on the host.
//!
//! A driver image is mapped with `mmap` (RWX for the test rig — the real
//! kernel loader will split protections once the kernel has a VA allocator
//! and an executable-data policy), rebased by its DIR64 relocations, and
//! its IAT slots are pointed at generated thunks.
//!
//! Two ABI bridges make this work across the SysV (host) / Microsoft x64
//! (guest) divide:
//!
//! * **Guest → host**: every import thunk shuffles MS registers
//!   (`rcx,rdx,r8,r9` + shadow space) into SysV registers
//!   (`rdi,rsi,rdx,rcx,r8,r9` + stack) and tail-jumps to the Rust host
//!   function, so the return address lands straight back in the guest.
//! * **Host → guest**: `call_guest` builds the mirror-image trampoline
//!   for `DriverEntry` and dispatch routines.

use crate::nt::{self, NtHost, UnicodeString};
use crate::pe;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::ffi::c_void;
use core::ptr;

const PROT_READ: i32 = 1;
const PROT_WRITE: i32 = 2;
const PROT_EXEC: i32 = 4;
const MAP_PRIVATE: i32 = 0x02;
const MAP_ANONYMOUS: i32 = 0x20;

unsafe extern "C" {
    fn mmap(addr: *mut c_void, len: usize, prot: i32, flags: i32, fd: i32, off: i64) -> *mut c_void;
    fn munmap(addr: *mut c_void, len: usize) -> i32;
}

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

/// Allocate executable memory for guest code (host: anonymous mmap;
/// kernel: a recyclable pool backed by `kalloc` + `vm_protect`).
pub(crate) fn alloc_exec_mem(len: usize) -> *mut u8 {
    if len == 0 {
        return ptr::null_mut();
    }
    #[cfg(not(target_os = "none"))]
    {
        map_page(len)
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
        // SAFETY: kalloc is the kernel bump allocator; vm_protect sets the
        // leaf PTE flags for the range (see vm.c).
        let p = unsafe { kalloc(need as u64, 4096) };
        if !p.is_null() && unsafe { vm_protect(p as u64, need as u64, 1, 1) } != 0 {
            return ptr::null_mut();
        }
        p
    }
}

/// Free executable memory (public wrapper for the KMDF table page).
pub fn free_exec_mem_public(p: *mut u8, len: usize) {
    free_exec_mem(p, len);
}

/// Free executable memory. On the host this unmaps; in the kernel the block goes back to the loader pool for reuse.
pub(crate) fn free_exec_mem(p: *mut u8, len: usize) {
    if p.is_null() || len == 0 {
        return;
    }
    #[cfg(not(target_os = "none"))]
    {
        unmap(p, len);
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

#[cfg(not(target_os = "none"))]
fn map_page(len: usize) -> *mut u8 {
    // SAFETY: anonymous private RWX mapping of `len` bytes.
    let p = unsafe { mmap(ptr::null_mut(), len, PROT_READ | PROT_WRITE | PROT_EXEC, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0) };
    if p == (-1isize) as *mut c_void || p.is_null() {
        ptr::null_mut()
    } else {
        p as *mut u8
    }
}

#[cfg(not(target_os = "none"))]
fn unmap(p: *mut u8, len: usize) {
    if !p.is_null() {
        // SAFETY: p came from map_page with this length.
        unsafe { munmap(p as *mut c_void, len) };
    }
}

/// Bytes per generated import thunk (~100 used, 112 allocated).
pub const THUNK: usize = 112;

/// MS x64 → SysV import thunk calling `target` (see module docs).
///
/// The thunk saves every register that is callee-saved under MS ABI but
/// caller-saved under SysV (`rsi`, `rdi`) around a real `call`, so guest
/// code can keep state in `rsi` across host calls (KMDF guests hold their
/// function table there). Stack-arg offsets are computed from the
/// 6-push frame (`rsp = E-48` at the loads; `E` = guest rsp at entry).
fn import_thunk(target: u64) -> [u8; THUNK] {
    let mut t = [0xCCu8; THUNK];
    let code: &[u8] = &[
        0x51, // push rcx
        0x52, // push rdx
        0x41, 0x50, // push r8
        0x41, 0x51, // push r9
        0x57, // push rdi
        0x56, // push rsi
        0x48, 0x8B, 0x7C, 0x24, 0x28, // mov rdi,[rsp+0x28]  (saved rcx = arg1)
        0x48, 0x8B, 0x74, 0x24, 0x20, // mov rsi,[rsp+0x20]  (saved rdx = arg2)
        0x48, 0x8B, 0x54, 0x24, 0x18, // mov rdx,[rsp+0x18]  (saved r8 = arg3)
        0x48, 0x8B, 0x4C, 0x24, 0x10, // mov rcx,[rsp+0x10]  (saved r9 = arg4)
        0x4C, 0x8B, 0x44, 0x24, 0x58, // mov r8,[rsp+0x58]   (arg5: E+0x28)
        0x4C, 0x8B, 0x4C, 0x24, 0x60, // mov r9,[rsp+0x60]   (arg6: E+0x30) -- ModRM reg=001
        // Push MS stack args arg11..arg7 (SysV stack slots 7..11): each push
        // moves rsp by 8, so the displacement to the next arg stays 0x88.
        0xFF, 0xB4, 0x24, 0x88, 0x00, 0x00, 0x00, // push qword [rsp+0x88] (arg11)
        0xFF, 0xB4, 0x24, 0x88, 0x00, 0x00, 0x00, // push qword [rsp+0x88] (arg10)
        0xFF, 0xB4, 0x24, 0x88, 0x00, 0x00, 0x00, // push qword [rsp+0x88] (arg9)
        0xFF, 0xB4, 0x24, 0x88, 0x00, 0x00, 0x00, // push qword [rsp+0x88] (arg8)
        0xFF, 0xB4, 0x24, 0x88, 0x00, 0x00, 0x00, // push qword [rsp+0x88] (arg7)
        0x48, 0xB8, // mov rax,imm64 (patched below)
    ];
    t[..code.len()].copy_from_slice(code);
    t[code.len()..code.len() + 8].copy_from_slice(&target.to_le_bytes());
    let tail_at = code.len() + 8;
    let tail: &[u8] = &[
        0xFF, 0xD0, // call rax
        0x48, 0x83, 0xC4, 0x28, // add rsp,40 (drop arg7..arg11 slots)
        0x5E, // pop rsi
        0x5F, // pop rdi
        0x41, 0x59, // pop r9
        0x41, 0x58, // pop r8
        0x5A, // pop rdx
        0x59, // pop rcx
        0xC3, // ret
    ];
    t[tail_at..tail_at + tail.len()].copy_from_slice(tail);
    t
}

/// SysV → MS x64 trampoline calling `target` with up to 6 u64 args.
/// SysV register args (rdi,rsi,rdx,rcx,r8,r9) map to MS (rcx,rdx,r8,r9,
/// stack, stack): args 3/4 are parked in r10/r11, args 5/6 (SysV r8/r9)
/// are staged through rax/rdx into the MS stack slots [rsp+0x20]/[rsp+0x28]
/// after the shadow-space adjustment.
fn win64_trampoline(target: u64, nargs: usize) -> Vec<u8> {
    let mut v: Vec<u8> = Vec::new();
    let sub_amt = if nargs >= 6 { 0x38u8 } else { 0x28u8 };
    if nargs >= 3 {
        v.extend_from_slice(&[0x49, 0x89, 0xD2]); // mov r10,rdx (SysV arg3) -- REX.W+B
    }
    if nargs >= 4 {
        v.extend_from_slice(&[0x49, 0x89, 0xCB]); // mov r11,rcx (SysV arg4) -- REX.W+B
    }
    if nargs >= 5 {
        v.extend_from_slice(&[0x4C, 0x89, 0xC0]); // mov rax,r8 (SysV arg5 temp)
    }
    if nargs >= 6 {
        v.extend_from_slice(&[0x4C, 0x89, 0xCA]); // mov rdx,r9 (SysV arg6; arg3 already saved)
    }
    v.extend_from_slice(&[0x48, 0x83, 0xEC, sub_amt]); // sub rsp,sub_amt (shadow space)
    if nargs >= 5 {
        v.extend_from_slice(&[0x48, 0x89, 0x44, 0x24, 0x20]); // mov [rsp+0x20],rax (MS arg5)
    }
    if nargs >= 6 {
        v.extend_from_slice(&[0x48, 0x89, 0x54, 0x24, 0x28]); // mov [rsp+0x28],rdx (MS arg6)
    }
    v.extend_from_slice(&[0x48, 0x89, 0xF9]); // mov rcx,rdi
    if nargs >= 2 {
        v.extend_from_slice(&[0x48, 0x89, 0xF2]); // mov rdx,rsi
    }
    if nargs >= 3 {
        v.extend_from_slice(&[0x4D, 0x89, 0xD0]); // mov r8,r10
    }
    if nargs >= 4 {
        v.extend_from_slice(&[0x4D, 0x89, 0xD9]); // mov r9,r11
    }
    v.extend_from_slice(&[0x48, 0xB8]);
    v.extend_from_slice(&target.to_le_bytes());
    v.extend_from_slice(&[0xFF, 0xD0]); // call rax
    v.extend_from_slice(&[0x48, 0x83, 0xC4, sub_amt]); // add rsp,sub_amt
    v.push(0xC3);
    v
}

/// The import thunk builder, exposed for KMDF's function table (same
/// MS→SysV shuffle as import binding).
pub(crate) fn import_thunk_pub(target: u64) -> [u8; THUNK] {
    import_thunk(target)
}

/// Call a guest function (MS x64 ABI) at `target` with SysV-style u64 args
/// (at most 6). Returns the guest's `eax`.
pub fn call_guest(target: u64, args: &[u64]) -> u32 {
    if target == 0 || args.len() > 6 {
        return nt::STATUS_INVALID_PARAMETER;
    }
    let page = alloc_exec_mem(0x1000);
    if page.is_null() {
        return nt::STATUS_NO_MEMORY;
    }
    let tramp = win64_trampoline(target, args.len());
    // SAFETY: fresh RWX page; tramp fits in 64 bytes.
    unsafe { ptr::copy_nonoverlapping(tramp.as_ptr(), page, tramp.len()) };
    type GuestFn = extern "C" fn(u64, u64, u64, u64, u64, u64) -> u32;
    let f: GuestFn = unsafe { core::mem::transmute(page as usize) };
    let g = |i: usize| args.get(i).copied().unwrap_or(0);
    let r = f(g(0), g(1), g(2), g(3), g(4), g(5));
    free_exec_mem(page, 0x1000);
    r
}

/// Call a guest `(ptr, ptr) -> NTSTATUS` routine (dispatches, DriverEntry).
pub fn call_guest2(target: u64, a: u64, b: u64) -> u32 {
    call_guest(target, &[a, b])
}

/// Call a guest 4-argument routine (NDIS/DXGK handlers in the host subset).
pub fn call_guest4(target: u64, a: u64, b: u64, c: u64, d: u64) -> u32 {
    call_guest(target, &[a, b, c, d])
}

/// A mapped `.sys` image plus its import-thunk page.
pub struct LoadedSys {
    pub base: *mut u8,
    pub size: usize,
    pub entry: u64,
    pub image: pe::SysImage,
    thunk_page: *mut u8,
    thunk_len: usize,
    /// Imports with no host implementation: `dll!name` (they point at the
    /// host's logging stub).
    pub unresolved: Vec<String>,
}

impl LoadedSys {
    /// Unmap the image and thunk page. Idempotent.
    pub fn unload(&mut self) {
        free_exec_mem(self.base, self.size);
        free_exec_mem(self.thunk_page, self.thunk_len);
        self.base = ptr::null_mut();
        self.thunk_page = ptr::null_mut();
    }
}

impl Drop for LoadedSys {
    fn drop(&mut self) {
        self.unload();
    }
}

/// Map `file` (a PE32+ `.sys`), rebase it, and bind its imports.
pub fn load_image(file: &[u8]) -> Result<LoadedSys, String> {
    #[cfg(not(target_os = "none"))]
    if std::env::var_os("SYSHOST_DUMP").is_some() {
        let _ = std::fs::write("/tmp/guest.sys", file);
    }
    let image = pe::parse(file).map_err(|e| e.to_string())?;
    let size = image.size_of_image as usize;
    let base = alloc_exec_mem(size);
    if base.is_null() {
        return Err("mmap failed for driver image".to_string());
    }
    // Headers + sections.
    // SAFETY: base holds size_of_image bytes; ranges checked against file.
    unsafe {
        let hdr = (image.size_of_headers as usize).min(file.len());
        ptr::copy_nonoverlapping(file.as_ptr(), base, hdr);
        for s in &image.sections {
            if s.raw_size == 0 {
                continue;
            }
            let Some(raw) = file.get(s.raw_ptr as usize..s.raw_ptr as usize + s.raw_size as usize) else {
                free_exec_mem(base, size);
                return Err(format!("section {} raw data outside file", s.name));
            };
            let take = raw.len().min(s.vsize.max(1) as usize).min(size.saturating_sub(s.rva as usize));
            ptr::copy_nonoverlapping(raw.as_ptr(), base.add(s.rva as usize), take);
        }
        // DIR64 relocations.
        let delta = (base as i64).wrapping_sub(image.image_base as i64);
        if delta != 0 {
            for rva in &image.reloc_rvas {
                let slot = base.add(*rva as usize) as *mut u64;
                let v = ptr::read_unaligned(slot);
                ptr::write_unaligned(slot, v.wrapping_add(delta as u64));
            }
        }
    }

    // Import thunks.
    let n = image.imports.len().max(1);
    let thunk_len = n * THUNK;
    let thunk_page = alloc_exec_mem(thunk_len);
    if thunk_page.is_null() {
        free_exec_mem(base, size);
        return Err("mmap failed for import thunks".to_string());
    }
    let mut unresolved = Vec::new();
    for (i, imp) in image.imports.iter().enumerate() {
        let resolved = nt::resolve_import(&imp.dll, imp.name.as_deref());
        let target = match resolved {
            Some(addr) => addr as u64,
            None => {
                unresolved.push(match &imp.name {
                    Some(n) => format!("{}!{}", imp.dll, n),
                    None => format!("{}!#{}", imp.dll, imp.ordinal),
                });
                nt::unresolved_stub_addr() as u64
            }
        };
        let thunk = import_thunk(target);
        // SAFETY: thunk page sized for every import.
        unsafe { ptr::copy_nonoverlapping(thunk.as_ptr(), thunk_page.add(i * THUNK), THUNK) };
        let slot_addr = (base as u64) + imp.slot_rva as u64;
        // SAFETY: slot_rva is inside the image per PE validation.
        unsafe { ptr::write_unaligned(slot_addr as *mut u64, (thunk_page as u64) + (i * THUNK) as u64) };
    }

    // Kernel: tighten page protections per section (imports and relocations
    // are already patched; the thunk page stays RWX from alloc_exec_mem).
    #[cfg(target_os = "none")]
    {
        unsafe extern "C" {
            fn vm_protect(va: u64, len: u64, writable: i32, executable: i32) -> i32;
        }
        // SAFETY: base/rva/len are image ranges from the validated PE. A
        // failure leaves the image less protected than intended, so the
        // load is refused rather than running a driver with loose pages.
        unsafe {
            let mut failed = vm_protect(base as u64, image.size_of_headers as u64, 0, 0) != 0;
            if !failed {
                for s in &image.sections {
                    let len = (s.vsize.max(1)) as u64;
                    if vm_protect(
                        (base as u64) + s.rva as u64,
                        len,
                        if s.chars & 0x8000_0000 != 0 { 1 } else { 0 },
                        if s.chars & 0x2000_0000 != 0 { 1 } else { 0 },
                    ) != 0 {
                        failed = true;
                        break;
                    }
                }
            }
            if failed {
                free_exec_mem(base, size);
                free_exec_mem(thunk_page, thunk_len);
                return Err("vm_protect failed for driver image".to_string());
            }
        }
    }

    Ok(LoadedSys {
        entry: (base as u64) + image.entry_rva as u64,
        base,
        size,
        image,
        thunk_page,
        thunk_len,
        unresolved,
    })
}

/// Load `file` into `host` and call its `DriverEntry`. Returns the image
/// and the entry status (0 = success).
pub fn load_and_start(host: &mut NtHost, file: &[u8]) -> Result<(LoadedSys, u32), String> {
    let loaded = load_image(file)?;
    host.set_image(loaded.base as *mut c_void, loaded.size as u32);
    // Registry path UNICODE_STRING in host pool memory (ASCII-expanded).
    const REG: &[u8] = b"\\Registry\\Machine\\System\\CurrentControlSet\\Services\\LoosSys";
    let path_bytes = REG.len() * 2 + 96;
    let path_mem = host.loader_alloc(path_bytes);
    if path_mem.is_null() {
        return Err("host pool exhausted".to_string());
    }
    // SAFETY: path_mem is host pool memory of path_bytes.
    unsafe {
        let buf = path_mem.add(80) as *mut u16;
        for (i, &b) in REG.iter().enumerate() {
            ptr::write(buf.add(i), u16::from(b));
        }
        ptr::write(buf.add(REG.len()), 0);
        let us = path_mem as *mut UnicodeString;
        ptr::write(us, UnicodeString { len: (REG.len() * 2) as u16, max_len: (REG.len() * 2 + 2) as u16, buffer: buf });
    }
    let drv = host.driver_object();
    let prev = nt::set_current(host);
    let status = call_guest2(loaded.entry, drv as u64, path_mem as u64);
    nt::set_current(prev);
    Ok((loaded, status))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    static SEEN: Mutex<[u64; 7]> = Mutex::new([0; 7]);

    extern "C" fn probe(a1: u64, a2: u64, a3: u64, a4: u64, a5: u64, a6: u64, a7: u64) -> u32 {
        *SEEN.lock().unwrap() = [a1, a2, a3, a4, a5, a6, a7];
        0x1234
    }

    /// A hand-assembled MS-ABI caller: sets rcx/rdx/r8/r9 and the three
    /// stack arguments, calls the thunk address in `rax`, returns eax.
    fn ms_caller(thunk: u64) -> Vec<u8> {
        let mut c: Vec<u8> = Vec::new();
        let mov_imm = |c: &mut Vec<u8>, opcode: &[u8], v: u64| {
            c.extend_from_slice(opcode);
            c.extend_from_slice(&v.to_le_bytes());
        };
        c.extend_from_slice(&[0x48, 0x83, 0xEC, 0x38]); // sub rsp,0x38
        mov_imm(&mut c, &[0x48, 0xB9], 0x1111_1111_1111_1111); // mov rcx
        mov_imm(&mut c, &[0x48, 0xBA], 0x2222_2222_2222_2222); // mov rdx
        mov_imm(&mut c, &[0x49, 0xB8], 0x3333_3333_3333_3333); // mov r8
        mov_imm(&mut c, &[0x49, 0xB9], 0x4444_4444_4444_4444); // mov r9
        mov_imm(&mut c, &[0x48, 0xB8], 0x5555_5555_5555_5555); // mov rax,arg5
        c.extend_from_slice(&[0x48, 0x89, 0x44, 0x24, 0x20]); // mov [rsp+0x20],rax
        mov_imm(&mut c, &[0x48, 0xB8], 0x6666_6666_6666_6666);
        c.extend_from_slice(&[0x48, 0x89, 0x44, 0x24, 0x28]); // mov [rsp+0x28],rax
        mov_imm(&mut c, &[0x48, 0xB8], 0x7777_7777_7777_7777);
        c.extend_from_slice(&[0x48, 0x89, 0x44, 0x24, 0x30]); // mov [rsp+0x30],rax
        mov_imm(&mut c, &[0x48, 0xB8], thunk); // mov rax,thunk
        c.extend_from_slice(&[0xFF, 0xD0]); // call rax
        c.extend_from_slice(&[0x48, 0x83, 0xC4, 0x38, 0xC3]); // add rsp,0x38; ret
        c
    }

    #[test]
    fn import_thunk_shuffles_ms_to_sysv() {
        let thunk_page = map_page(0x1000);
        assert!(!thunk_page.is_null());
        let thunk = import_thunk(probe as *const () as usize as u64);
        // SAFETY: fresh RWX page.
        unsafe { ptr::copy_nonoverlapping(thunk.as_ptr(), thunk_page, THUNK) };
        let guest_page = map_page(0x1000);
        assert!(!guest_page.is_null());
        let code = ms_caller(thunk_page as u64);
        // SAFETY: fresh RWX page.
        unsafe { ptr::copy_nonoverlapping(code.as_ptr(), guest_page, code.len()) };
        let r = call_guest(guest_page as u64, &[0, 0]);
        unmap(thunk_page, 0x1000);
        unmap(guest_page, 0x1000);
        assert_eq!(r, 0x1234, "guest return value");
        assert_eq!(
            *SEEN.lock().unwrap(),
            [
                0x1111_1111_1111_1111,
                0x2222_2222_2222_2222,
                0x3333_3333_3333_3333,
                0x4444_4444_4444_4444,
                0x5555_5555_5555_5555,
                0x6666_6666_6666_6666,
                0x7777_7777_7777_7777,
            ]
        );
    }
}
