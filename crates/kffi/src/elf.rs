//! Loadable module images: ELF64 shared objects linked by `crates/loos-modtool`. The linker has done everything that
//! can be done ahead: what is left is copying the segments, four kinds of relocation, and page protections. Every
//! number from the file is checked before use.
use alloc::string::String;
use alloc::vec::Vec;
use core::ops::Range;

extern "C" {
    fn kalloc_high(size: u64, align: u64) -> *mut u8;
    fn kfree(p: *mut u8);
    fn vm_protect(va: u64, len: u64, writable: i32, executable: i32) -> i32;
}

const PAGE: u64 = 4096;
/// Largest image accepted, once loaded.
const MAX_SPAN: u64 = 512 << 20;

fn bytes<const N: usize>(b: &[u8], at: u64) -> Option<[u8; N]> {
    b.get(usize::try_from(at).ok()?..)?.first_chunk().copied()
}
fn u16_at(b: &[u8], at: u64) -> Option<u64> {
    bytes(b, at).map(|x| u16::from_le_bytes(x).into())
}
fn u32_at(b: &[u8], at: u64) -> Option<u64> {
    bytes(b, at).map(|x| u32::from_le_bytes(x).into())
}
fn u64_at(b: &[u8], at: u64) -> Option<u64> {
    bytes(b, at).map(u64::from_le_bytes)
}

fn is_module(file: &[u8]) -> bool {
    // ELF, 64 bit, little endian; a shared object for x86-64.
    file.starts_with(b"\x7fELF\x02\x01") && u16_at(file, 16) == Some(3) && u16_at(file, 18) == Some(62)
}

/// The contents of the section `name`. `read` returns parts of the file, so that it need not be in memory whole.
pub fn section(name: &str, mut read: impl FnMut(u64, usize) -> Option<Vec<u8>>) -> Option<Vec<u8>> {
    let head = read(0, 64)?;
    if !is_module(&head) {
        return None;
    }
    let (at, size, n, names) = (u64_at(&head, 40)?, u16_at(&head, 58)?, u16_at(&head, 60)?, u16_at(&head, 62)?);
    if size != 64 || n > 256 {
        return None;
    }
    let table = read(at, n as usize * 64)?;
    let range = |i: u64| Some((u64_at(&table, i * 64 + 24)?, usize::try_from(u64_at(&table, i * 64 + 32)?).ok().filter(|l| *l <= 1 << 16)?));
    let (at, len) = range(names)?;
    let strings = read(at, len)?;
    let i = (0..n).find(|i| {
        let rest = u32_at(&table, i * 64).and_then(|o| strings.get(o as usize..));
        rest.is_some_and(|r| r.starts_with(name.as_bytes()) && r.get(name.len()) == Some(&0))
    })?;
    let (at, len) = range(i)?;
    read(at, len)
}

/// Memory for an image, given back when dropped.
struct Memory(Range<usize>);
impl Drop for Memory {
    fn drop(&mut self) {
        // SAFETY: from `kalloc_high`; ordinary memory is writable and not executable.
        unsafe {
            vm_protect(self.0.start as u64, self.0.len() as u64, 1, 0);
            kfree(self.0.start as *mut u8);
        }
    }
}

/// An image in memory, ready to run.
pub struct Image {
    memory: Memory,
    symbols: u64,
    strings: Range<u64>,
    count: u64,
}

/// Why an image cannot be used.
pub enum Error {
    /// Not a module, or damaged: what is wrong.
    Format(&'static str),
    Memory,
    /// Symbols nobody provides.
    Missing(Vec<String>),
}

impl Image {
    /// Loads `file`; `find` gives the address of a symbol of the kernel or of a module it depends on.
    pub fn load(file: &[u8], find: impl Fn(&str) -> Option<usize>) -> Result<Image, Error> {
        const BAD: Error = Error::Format("the image is damaged");
        if !is_module(file) {
            return Err(Error::Format("it is not a LoOS module"));
        }
        let (ph, size, n) = (u64_at(file, 32).ok_or(BAD)?, u16_at(file, 54), u16_at(file, 56).ok_or(BAD)?);
        if size != Some(56) || n > 32 {
            return Err(BAD);
        }
        // type, flags, file offset, address, file size, memory size
        let header = |i: u64| {
            let p = ph.checked_add(i * 56)?;
            Some((u32_at(file, p)?, u32_at(file, p + 4)?, u64_at(file, p + 8)?, u64_at(file, p + 16)?, u64_at(file, p + 32)?, u64_at(file, p + 40)?))
        };
        let headers: Vec<_> = (0..n).map(header).collect::<Option<_>>().ok_or(BAD)?;
        let mut span = 0;
        for &(ty, flags, _, at, in_file, in_memory) in &headers {
            let end = at.checked_add(in_memory).ok_or(BAD)?;
            if ty == 1 {
                if at / PAGE * PAGE < span || in_file > in_memory || end > MAX_SPAN || flags & 3 == 3 {
                    return Err(Error::Format("its segments overlap, or one is writable and executable"));
                }
                span = end.next_multiple_of(PAGE);
            }
        }
        if span == 0 {
            return Err(BAD);
        }
        // SAFETY: allocation only.
        let base = unsafe { kalloc_high(span, PAGE) };
        if base.is_null() {
            return Err(Error::Memory);
        }
        let memory = Memory(base as usize..base as usize + span as usize);
        // SAFETY: fresh memory of this size.
        let image = unsafe {
            base.write_bytes(0, span as usize);
            core::slice::from_raw_parts_mut(base, span as usize)
        };
        for &(ty, _, off, at, in_file, _) in &headers {
            if ty == 1 {
                let from = off.checked_add(in_file).and_then(|e| file.get(off as usize..e as usize)).ok_or(BAD)?;
                image[at as usize..][..from.len()].copy_from_slice(from);
            }
        }

        // The dynamic section: tag, value.
        let dynamic = headers.iter().find(|h| h.0 == 2).ok_or(BAD)?;
        let tag = |t: u64| (0..dynamic.5 / 16).map(|i| dynamic.3 + 16 * i).find(|&p| u64_at(image, p) == Some(t)).and_then(|p| u64_at(image, p + 8));
        let (symbols, strings) = (tag(6).ok_or(BAD)?, tag(5).ok_or(BAD)?);
        let strings = strings..strings.checked_add(tag(10).ok_or(BAD)?).filter(|e| *e <= span).ok_or(BAD)?;
        // The hash table's chain has an entry for every symbol.
        let count = tag(4).and_then(|h| u32_at(image, h.checked_add(4)?)).ok_or(Error::Format("it has no symbol table"))?;
        symbols.checked_add(count * 24).filter(|e| *e <= span).ok_or(BAD)?;
        let tables = [(tag(7), tag(8)), (tag(23), tag(2))];

        let mut out = Image { memory, symbols, strings, count };
        let mut missing = Vec::new();
        let addresses: Vec<u64> = (0..count).map(|i| match out.symbol(i) {
            Some((name, at, _)) if at == 0 && !name.is_empty() => find(name).map_or_else(|| {
                missing.push(name.into());
                0
            }, |a| a as u64),
            Some((_, at, _)) => base as u64 + at,
            None => 0,
        }).collect();
        if !missing.is_empty() {
            return Err(Error::Missing(missing));
        }
        for (at, len) in tables {
            let (Some(at), Some(len)) = (at, len) else { continue };
            for r in 0..len / 24 {
                let p = at.checked_add(r * 24).ok_or(BAD)?;
                let (to, info, add) = (u64_at(image, p).ok_or(BAD)?, u64_at(image, p + 8).ok_or(BAD)?, u64_at(image, p + 16).ok_or(BAD)?);
                let symbol = || addresses.get((info >> 32) as usize).copied().ok_or(BAD);
                let v = match info & 0xffff_ffff {
                    0 => continue,
                    8 => (base as u64).wrapping_add(add), // RELATIVE
                    6 | 7 => symbol()?,                   // GLOB_DAT, JUMP_SLOT
                    1 => symbol()?.wrapping_add(add),     // 64
                    _ => return Err(Error::Format("it has a relocation this kernel does not know")),
                };
                let end = to.checked_add(8).filter(|e| *e <= span).ok_or(BAD)?;
                image[to as usize..end as usize].copy_from_slice(&v.to_le_bytes());
            }
        }
        for &(ty, flags, _, at, _, len) in &headers {
            if ty == 1 && len > 0 {
                // SAFETY: pages of the image, which nothing runs yet.
                if unsafe { vm_protect(base as u64 + at, len, (flags >> 1 & 1) as i32, (flags & 1) as i32) } != 0 {
                    return Err(Error::Memory);
                }
            }
        }
        out.count = count;
        Ok(out)
    }

    /// Where it is.
    pub fn range(&self) -> Range<usize> {
        self.memory.0.clone()
    }

    fn bytes(&self) -> &[u8] {
        // SAFETY: the image's memory, all of it initialised.
        unsafe { core::slice::from_raw_parts(self.memory.0.start as *const u8, self.memory.0.len()) }
    }

    /// Name and offset of a symbol; offset 0: it is another image's. Whether it is code or data.
    fn symbol(&self, i: u64) -> Option<(&str, u64, u8)> {
        let (b, p) = (self.bytes(), self.symbols + 24 * i);
        let name = self.strings.start.checked_add(u32_at(b, p)?).filter(|n| *n < self.strings.end)?;
        let name = &b[name as usize..self.strings.end as usize];
        let name = core::str::from_utf8(&name[..name.iter().position(|&c| c == 0)?]).ok()?;
        let defined = u16_at(b, p + 6)? != 0;
        Some((name, if defined { u64_at(b, p + 8)?.min(b.len() as u64) } else { 0 }, b[p as usize + 4] & 15))
    }

    /// The address of a symbol the image offers.
    pub fn find(&self, name: &str) -> Option<usize> {
        (1..self.count).filter_map(|i| self.symbol(i)).find(|s| s.0 == name && s.1 != 0).map(|s| self.memory.0.start + s.1 as usize)
    }

    /// Keeps the memory for good: something still points into the image.
    pub fn leak(self) {
        core::mem::forget(self.memory);
    }
}
