//! L0: ELF loader. Maps PT_LOAD segments, loads PT_INTERP, builds the initial
//! stack (argv/envp/auxv) exactly as the Linux kernel does, and handles `#!`.

#[allow(unused_imports)]
use alloc::{boxed::Box, format, string::{String, ToString}, vec, vec::Vec};
use crate::elf::*;
use crate::errno::*;
use crate::fs::{resolve, LinFs};
use crate::mem::*;

/// Where PIE main programs load.
pub const PIE_BASE: u64 = 0x5555_5555_4000;
/// Where the dynamic linker loads.
pub const INTERP_BASE: u64 = 0x7fff_f7f0_0000;

/// AT_* auxv keys.
#[allow(missing_docs)]
pub mod at {
    pub const NULL: u64 = 0;
    pub const PHDR: u64 = 3;
    pub const PHENT: u64 = 4;
    pub const PHNUM: u64 = 5;
    pub const PAGESZ: u64 = 6;
    pub const BASE: u64 = 7;
    pub const FLAGS: u64 = 8;
    pub const ENTRY: u64 = 9;
    pub const UID: u64 = 11;
    pub const EUID: u64 = 12;
    pub const GID: u64 = 13;
    pub const EGID: u64 = 14;
    pub const PLATFORM: u64 = 15;
    pub const HWCAP: u64 = 16;
    pub const CLKTCK: u64 = 17;
    pub const SECURE: u64 = 23;
    pub const RANDOM: u64 = 25;
    pub const HWCAP2: u64 = 26;
    pub const EXECFN: u64 = 31;
    pub const MINSIGSTKSZ: u64 = 51;
    pub const SYSINFO_EHDR: u64 = 33;
}

/// Result of loading a program.
#[derive(Clone, Debug)]
pub struct Loaded {
    /// First instruction to run (interpreter entry if dynamic).
    pub entry: u64,
    /// Initial stack pointer (16-byte aligned).
    pub sp: u64,
    /// Main program entry (AT_ENTRY).
    pub prog_entry: u64,
    /// AT_PHDR value.
    pub phdr: u64,
    /// Main image load bias.
    pub bias: u64,
    /// Interpreter base (0 if static).
    pub interp_base: u64,
    /// Interpreter path.
    pub interp: Option<String>,
    /// Main image TLS template (vaddr, filesz, memsz, align) if PT_TLS exists.
    pub tls: Option<(u64, u64, u64, u64)>,
    /// Final resolved path of the executable.
    pub exe: String,
    /// Effective argv (differs from the input after `#!` expansion).
    pub argv: Vec<String>,
    /// The auxiliary vector.
    pub auxv: Vec<(u64, u64)>,
}

/// Files whose pages the caller has: path as the program sees it, and contents.
type Images = [(String, SharedBuf)];

/// The files starting `path` maps: the program (or the interpreter of a script) and its ELF interpreter.
pub fn images(fs: &mut dyn LinFs, path: &str) -> Result<Vec<String>, i64> {
    let mut exe = resolve(fs, "/", path, true)?;
    for _ in 0..5 {
        let st = fs.lstat(&exe)?;
        if st.kind != crate::fs::Kind::File {
            return Err(EACCES);
        }
        let mut head = vec![0u8; (st.size as usize).min(4096)];
        fs.read(&exe, 0, &mut head)?;
        if let Some(line) = head.strip_prefix(b"#!") {
            let line = line.split(|b| *b == b'\n').next().unwrap_or_default();
            let line = String::from_utf8_lossy(line);
            let interp = line.trim().split([' ', '\t']).next().unwrap_or_default().to_string();
            if interp.is_empty() {
                return Err(ENOEXEC);
            }
            exe = resolve(fs, "/", &interp, true)?;
            continue;
        }
        let mut out = vec![exe.clone()];
        if let Some((at, len)) = Elf::interp_range(&head) {
            let mut name = vec![0u8; len];
            let n = fs.read(&exe, at, &mut name)?;
            let name = name[..n].strip_suffix(b"\0").and_then(|n| core::str::from_utf8(n).ok()).ok_or(EINVAL)?;
            out.push(resolve(fs, "/", name, true)?);
        }
        return Ok(out);
    }
    Err(ELOOP)
}

fn prot_of(flags: u32) -> u32 {
    (if flags & 4 != 0 { PROT_READ } else { 0 }) | (if flags & 2 != 0 { PROT_WRITE } else { 0 }) | (if flags & 1 != 0 { PROT_EXEC } else { 0 })
}

fn read_file(fs: &mut dyn LinFs, path: &str) -> Result<Vec<u8>, i64> {
    let st = fs.lstat(path)?;
    if st.kind != crate::fs::Kind::File {
        return Err(EACCES);
    }
    if st.size > 1 << 30 {
        return Err(ENOMEM);
    }
    let mut buf = vec![0u8; st.size as usize];
    let mut off = 0;
    while off < buf.len() {
        let n = fs.read(path, off as u64, &mut buf[off..])?;
        if n == 0 {
            break;
        }
        off += n;
    }
    buf.truncate(off);
    Ok(buf)
}

/// Where a file's bytes come from.
enum Image {
    Read(Vec<u8>),
    /// Page cache, and the file's length.
    Cached(SharedBuf, usize),
}

impl Image {
    fn open(fs: &mut dyn LinFs, path: &str, files: &Images) -> Result<Self, i64> {
        Ok(match files.iter().find(|(p, _)| p == path) {
            Some((_, buf)) => Image::Cached(buf.clone(), fs.lstat(path)?.size as usize),
            None => Image::Read(read_file(fs, path)?),
        })
    }
    fn len(&self) -> usize {
        match self {
            Image::Read(d) => d.len(),
            Image::Cached(_, n) => *n,
        }
    }
    /// `len` bytes at `at`, fewer at the end of the file.
    fn bytes(&self, at: usize, len: usize) -> Vec<u8> {
        let end = at.saturating_add(len).min(self.len());
        match self {
            Image::Read(d) => d.get(at..end).unwrap_or_default().to_vec(),
            Image::Cached(b, _) => {
                let mut v = vec![0u8; end.saturating_sub(at)];
                b.borrow_mut().read_file(at, &mut v);
                v
            }
        }
    }
    /// Its headers are in the first pages; the rest is looked at when it is mapped.
    fn elf(&self) -> Result<Elf, i64> {
        Elf::parse_head(&self.bytes(0, 64 << 10), self.len() as u64)
    }
}

fn map_image(mem: &mut UserMem, elf: &Elf, image: &Image, bias: u64, name: &str) -> Result<(), i64> {
    for p in elf.phdrs.iter().filter(|p| p.kind == PT_LOAD) {
        let start = floor(p.vaddr).checked_add(bias).ok_or(ENOMEM)?;
        let lead = p.vaddr - floor(p.vaddr);
        let len = ceil(p.vaddr + p.memsz) - floor(p.vaddr);
        // Whole pages of the file are mapped, shared with every process that runs it, as mmap would; only the page where
        // the file's part ends and zeros begin is a copy.
        let whole = if p.memsz > p.filesz { floor(lead + p.filesz) } else { ceil(lead + p.filesz) };
        match image {
            Image::Cached(buf, _) if whole > 0 && p.offset >= lead && (p.offset - lead) % PAGE == 0 => {
                let from = p.offset - lead;
                mem.map_private_view(Some(start), whole, prot_of(p.flags), buf.clone(), from as usize, name)?;
                if len > whole {
                    let tail = image.bytes((from + whole) as usize, (lead + p.filesz - whole) as usize);
                    mem.map_fixed(start + whole, len - whole, prot_of(p.flags), &tail, name)?;
                }
            }
            _ => {
                let mut init = vec![0u8; lead as usize];
                init.extend(image.bytes(p.offset as usize, p.filesz as usize));
                mem.map_fixed(start, len, prot_of(p.flags), &init, name)?;
            }
        }
    }
    Ok(())
}

/// Load `path` into a fresh address space and build the entry state.
pub fn load(fs: &mut dyn LinFs, mem: &mut UserMem, path: &str, argv: &[String], envp: &[String], seed: u64) -> Result<Loaded, i64> {
    load_depth(fs, mem, path, argv, envp, seed, 0, &[])
}

/// [`load`], with the pages of the files [`images`] named.
pub fn load_cached(fs: &mut dyn LinFs, mem: &mut UserMem, path: &str, argv: &[String], envp: &[String], seed: u64, files: &Images) -> Result<Loaded, i64> {
    load_depth(fs, mem, path, argv, envp, seed, 0, files)
}

#[allow(clippy::too_many_arguments)]
fn load_depth(fs: &mut dyn LinFs, mem: &mut UserMem, path: &str, argv: &[String], envp: &[String], seed: u64, depth: u32, files: &Images) -> Result<Loaded, i64> {
    let exe = resolve(fs, "/", path, true)?;
    let image = Image::open(fs, &exe, files)?;
    let data = image.bytes(0, 256);
    if data.starts_with(b"#!") {
        if depth >= 4 {
            return Err(ELOOP);
        }
        let line_end = data.iter().position(|&b| b == b'\n').unwrap_or(data.len()).min(255);
        let line = String::from_utf8_lossy(&data[2..line_end]).trim().to_string();
        let (interp, arg) = match line.split_once([' ', '\t']) {
            Some((i, a)) => (i.to_string(), Some(a.trim().to_string()).filter(|a| !a.is_empty())),
            None => (line, None),
        };
        if interp.is_empty() {
            return Err(ENOEXEC);
        }
        let mut nargv = vec![interp.clone()];
        nargv.extend(arg);
        nargv.push(path.to_string());
        nargv.extend(argv.iter().skip(1).cloned());
        return load_depth(fs, mem, &interp, &nargv, envp, seed, depth + 1, files);
    }
    let elf = image.elf()?;
    let bias = if elf.etype == ET_DYN { PIE_BASE.wrapping_sub(elf.span().0) } else { 0 };
    let (_, hi) = elf.span();
    map_image(mem, &elf, &image, bias, &exe)?;
    let (mut interp_base, mut interp) = (0, None);
    let mut entry = elf.entry.checked_add(bias).ok_or(EINVAL)?;
    if let Some((at, len)) = elf.interp_at {
        let name = image.bytes(at as usize, len);
        let name = name.strip_suffix(b"\0").and_then(|n| core::str::from_utf8(n).ok()).ok_or(EINVAL)?;
        let ipath = resolve(fs, "/", name, true)?;
        interp = Some(name.to_string());
        let iimage = Image::open(fs, &ipath, files)?;
        let ielf = iimage.elf()?;
        if ielf.interp_at.is_some() || ielf.etype != ET_DYN {
            return Err(ELOOP);
        }
        interp_base = INTERP_BASE - ielf.span().0;
        map_image(mem, &ielf, &iimage, interp_base, &ipath)?;
        entry = ielf.entry.checked_add(interp_base).ok_or(EINVAL)?;
    }
    let prog_entry = elf.entry.checked_add(bias).ok_or(EINVAL)?;
    // AT_PHDR
    let phdr = match elf.phdrs.iter().find(|p| p.kind == PT_PHDR) {
        Some(p) => p.vaddr + bias,
        None => {
            let seg = elf.phdrs.iter().find(|p| p.kind == PT_LOAD && p.offset <= elf.phoff && elf.phoff < p.offset + p.filesz).ok_or(EINVAL)?;
            seg.vaddr + bias + (elf.phoff - seg.offset)
        }
    };
    mem.brk_start = ceil(hi + bias);
    mem.brk = mem.brk_start;
    let tls = elf.tls().map(|t| (t.vaddr + bias, t.filesz, t.memsz, t.align));

    // Stack.
    let total: usize = argv.iter().chain(envp.iter()).map(|s| s.len() + 1).sum::<usize>() + exe.len() + 64;
    if total > 2 << 20 || argv.len() + envp.len() > 1 << 17 || argv.iter().chain(envp).any(|s| s.len() >= 128 << 10) {
        return Err(7); // E2BIG
    }
    let init_stack = 256 * 1024 + ceil((total + (argv.len() + envp.len()) * 8) as u64);
    let low = STACK_TOP - init_stack;
    mem.map_fixed(low, init_stack, PROT_READ | PROT_WRITE | if elf.exec_stack { PROT_EXEC } else { 0 }, &[], "[stack]")?;
    mem.set_stack(low);
    let mut sp = STACK_TOP;
    let push_bytes = |mem: &mut UserMem, sp: &mut u64, b: &[u8]| -> Result<u64, i64> {
        *sp -= b.len() as u64;
        mem.write(*sp, b)?;
        Ok(*sp)
    };
    let cstr = |mem: &mut UserMem, sp: &mut u64, s: &str| -> Result<u64, i64> {
        let mut v = s.as_bytes().to_vec();
        v.push(0);
        push_bytes(mem, sp, &v)
    };
    let execfn = cstr(mem, &mut sp, &exe)?;
    let mut envp_ptrs = Vec::new();
    for e in envp.iter().rev() {
        envp_ptrs.push(cstr(mem, &mut sp, e)?);
    }
    envp_ptrs.reverse();
    let mut argv_ptrs = Vec::new();
    for a in argv.iter().rev() {
        argv_ptrs.push(cstr(mem, &mut sp, a)?);
    }
    argv_ptrs.reverse();
    let platform = cstr(mem, &mut sp, "x86_64")?;
    let mut rnd = [0u8; 16];
    let mut x = seed | 1;
    for b in rnd.iter_mut() {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        *b = (x >> 24) as u8;
    }
    let random = push_bytes(mem, &mut sp, &rnd)?;
    let auxv: Vec<(u64, u64)> = vec![
        (at::PHDR, phdr),
        (at::PHENT, 56),
        (at::PHNUM, elf.phdrs.len() as u64),
        (at::PAGESZ, PAGE),
        (at::BASE, interp_base),
        (at::FLAGS, 0),
        (at::ENTRY, prog_entry),
        (at::UID, u64::from(crate::fs::USER_ID)),
        (at::EUID, u64::from(crate::fs::USER_ID)),
        (at::GID, u64::from(crate::fs::USER_ID)),
        (at::EGID, u64::from(crate::fs::USER_ID)),
        (at::PLATFORM, platform),
        (at::HWCAP, 0x178b_fbff),
        (at::CLKTCK, 100),
        (at::SECURE, 0),
        (at::RANDOM, random),
        (at::HWCAP2, 0),
        (at::EXECFN, execfn),
        (at::MINSIGSTKSZ, 2048),
    ];
    let mut auxv = auxv;
    if let Some(img) = crate::vdso::memory_image() {
        // The vDSO: clock_gettime & co. without system calls (the time page is mapped by the caller).
        mem.map_fixed(crate::vdso::VDSO_ADDR, img.len() as u64, PROT_READ | PROT_EXEC, &img, "[vdso]")?;
        auxv.push((at::SYSINFO_EHDR, crate::vdso::VDSO_ADDR));
    }
    auxv.push((at::NULL, 0));
    let words = 1 + argv_ptrs.len() + 1 + envp_ptrs.len() + 1 + auxv.len() * 2;
    sp &= !15;
    sp -= (words as u64) * 8;
    sp &= !15; // entry rsp is 16-byte aligned; argc sits at [rsp]
    let mut w = Vec::with_capacity(words);
    w.push(argv.len() as u64);
    w.extend(&argv_ptrs);
    w.push(0);
    w.extend(&envp_ptrs);
    w.push(0);
    for (k, v) in &auxv {
        w.push(*k);
        w.push(*v);
    }
    let bytes: Vec<u8> = w.iter().flat_map(|v| v.to_le_bytes()).collect();
    mem.write(sp, &bytes)?;
    Ok(Loaded { entry, sp, prog_entry, phdr, bias, interp_base, interp, tls, exe, argv: argv.to_vec(), auxv })
}
