//! What the machine was started with: the loader's boot block, its command line and modules, and the installed system's
//! configuration area (written by the installer, `crates/modules/installer`).
use crate::block::{self, Disk};
use alloc::string::String;
use alloc::vec::Vec;
use loos_fs::BlockDev;
use loos_vfs::parts::{le32, le64, sector};

/// `LOOS_BOOT_MAX_MODULES`, `LOOS_BOOT_MORE_MODULES`.
const MODULES: usize = 8;
const MORE_MODULES: usize = 8;
/// `LOOS_BOOT_FLAG_MORE`: a loader from before kernel modules (up to 0.1.3) passes no [`More`].
const FLAG_MORE: u32 = 1 << 2;

/// `struct loos_boot_module` in `bootinfo.h`.
#[repr(C)]
pub struct Module {
    name: [u8; 16],
    phys: u64,
    size: u64,
}

/// `struct loos_bootinfo`.
#[repr(C)]
pub struct BootInfo {
    pub magic: u64,
    pub version: u32,
    pub size: u32,
    pub flags: u32,
    pub mmap_count: u32,
    pub mmap_phys: u64,
    pub rsdp_phys: u64,
    pub kernel_phys: u64,
    pub kernel_size: u64,
    pub kernel_virt: u64,
    pub cr3: u64,
    pub fb_phys: u64,
    /// Pitch, width, height, bits per pixel, format.
    pub framebuffer: [u32; 5],
    module_count: u32,
    modules: [Module; MODULES],
    cmdline: [u8; 256],
}
const _: () = assert!(core::mem::size_of::<BootInfo>() == 616);

/// `struct loos_bootinfo_more`: the modules that did not fit, right behind [`BootInfo`].
#[repr(C)]
struct More {
    module_count: u32,
    reserved: u32,
    modules: [Module; MORE_MODULES],
}

static mut BOOT: Option<&'static mut BootInfo> = None;

/// # Safety
/// The loader's block, which stays mapped; called once, first.
pub(crate) unsafe fn set(b: *mut BootInfo) {
    // SAFETY: per contract.
    unsafe { BOOT = b.as_mut() };
}

pub fn boot() -> Option<&'static BootInfo> {
    // SAFETY: set once at the start; the boot menu changes the command line before anything keeps a reference to it.
    unsafe { (*core::ptr::addr_of!(BOOT)).as_deref() }
}

fn bytes0(b: &[u8]) -> &[u8] {
    &b[..b.iter().position(|&c| c == 0).unwrap_or(b.len())]
}

/// The files the loader read into memory, by name, and the kernel modules this kernel brought itself ([`unpack`]).
pub fn modules() -> impl Iterator<Item = (&'static str, &'static [u8])> {
    let first = boot().map_or(&[][..], |b| &b.modules[..(b.module_count as usize).min(MODULES)]);
    let more = boot().filter(|b| b.flags & FLAG_MORE != 0).map_or(&[][..], |b| {
        // SAFETY: the flag says that the loader put it there; as long-lived as the block itself.
        let m = unsafe { &*core::ptr::from_ref(b).add(1).cast::<More>() };
        &m.modules[..(m.module_count as usize).min(MORE_MODULES)]
    });
    // SAFETY: the loader's modules are identity mapped and never freed.
    let passed = first.iter().chain(more).map(|m| (core::str::from_utf8(bytes0(&m.name)).unwrap_or(""), unsafe { core::slice::from_raw_parts(m.phys as *const u8, m.size as usize) }));
    // SAFETY: written once, before anything asks for modules.
    passed.chain(unsafe { (*core::ptr::addr_of!(OWN_MODULES)).iter().copied() })
}

// ---------------------------------------------------------------- what a bridge kernel carries

// `boot/build-bridge.sh`: systems up to 0.1.3 can only fetch and try one file, the kernel. The one they are offered has
// the kernel modules, the root volume's image and the boot loader inside. Empty in every other kernel.
extern "C" {
    static loos_payload: u8;
    static loos_payload_end: u8;
}
static mut OWN_MODULES: Vec<(&'static str, &'static [u8])> = Vec::new();

/// The files in the payload: name, unpacked size, zlib data (`crates/loos-modtool/src/bridge.rs`).
fn payload() -> impl Iterator<Item = (&'static str, usize, &'static [u8])> {
    let (from, to) = (core::ptr::addr_of!(loos_payload), core::ptr::addr_of!(loos_payload_end));
    // SAFETY: both ends of one read-only section.
    let mut rest = unsafe { core::slice::from_raw_parts(from, to as usize - from as usize) };
    core::iter::from_fn(move || {
        let (head, data) = rest.split_at_checked(32)?;
        let number = |at: usize| usize::try_from(le64(head, at)).ok();
        let (size, packed) = (number(16)?, number(24)?);
        let file = data.get(..packed)?;
        rest = data.get(packed.next_multiple_of(8)..).unwrap_or(&[]);
        Some((core::str::from_utf8(bytes0(&head[..16])).ok()?, size, file))
    })
}
/// Whether this kernel brought its modules and boot loader along.
pub fn is_bridge() -> bool {
    payload().next().is_some()
}
/// Unpacks a file this kernel brought along: `root`, `efi`, or a kernel module.
pub fn unpack(name: &str) -> Option<Vec<u8>> {
    let (_, size, data) = payload().find(|f| f.0 == name)?;
    miniz_oxide::inflate::decompress_to_vec_zlib_with_limit(data, size).ok().filter(|d| d.len() == size)
}
/// Makes the kernel modules this kernel brought along available as if the loader had passed them.
pub(crate) fn unpack_modules() {
    let own = payload().filter(|f| f.0.ends_with(".lkm")).filter_map(|f| Some((f.0, &*unpack(f.0)?.leak()))).collect();
    // SAFETY: early boot, before anything asks for modules.
    unsafe { OWN_MODULES = own };
}
pub fn module(name: &str) -> Option<&'static [u8]> {
    modules().find(|(n, _)| *n == name).map(|(_, data)| data)
}
pub fn is_uefi() -> bool {
    boot().is_some_and(|b| b.flags & 1 != 0)
}

pub fn cmdline() -> &'static str {
    boot().map_or("", |b| core::str::from_utf8(bytes0(&b.cmdline)).unwrap_or(""))
}
/// The value of the word `name` or `name=value` ("" without one).
pub fn arg(name: &str) -> Option<&'static str> {
    cmdline().split(' ').find_map(|w| {
        let rest = w.strip_prefix(name)?;
        if rest.is_empty() { Some("") } else { rest.strip_prefix('=') }
    })
}
pub fn flag(name: &str) -> bool {
    arg(name).is_some()
}
/// Adds a word (the startup menu).
pub(crate) fn add_arg(word: &str) {
    // SAFETY: early boot, single-threaded; no slice of the command line is held.
    let Some(b) = (unsafe { (*core::ptr::addr_of_mut!(BOOT)).as_deref_mut() }) else { return };
    let n = bytes0(&b.cmdline).len();
    if n + word.len() + 2 <= b.cmdline.len() {
        b.cmdline[n] = b' ';
        b.cmdline[n + 1..n + 1 + word.len()].copy_from_slice(word.as_bytes());
        b.cmdline[n + 1 + word.len()] = 0;
    }
}

/// The first 16 bytes in hexadecimal text; other characters are skipped.
pub fn hex16(text: &str) -> Option<[u8; 16]> {
    let mut digits = text.chars().filter_map(|c| c.to_digit(16));
    let mut id = [0; 16];
    for b in &mut id {
        *b = (digits.next()? << 4 | digits.next()?) as u8;
    }
    Some(id)
}

// ---------------------------------------------------------------- the configuration area

/// The configuration area. The first half is the machine's: header, keys, `[accounts]`. The second is the shell's
/// `[shell]` settings slot. The shell only writes the slot's sectors, so that even a torn write leaves the accounts alone.
pub const CONFIG_BYTES: usize = 4096;
pub const SLOT: usize = CONFIG_BYTES / 2;
/// Its place on a BIOS disk.
pub const CONFIG_LBA: u64 = 67;
/// The BIOS boot table (`boot/tools/mkbios.py`).
pub const TABLE_LBA: u64 = 65;
const CONFIG_MAGIC: &[u8] = b"LOOSCFG1\n";
const SLOT_MAGIC: &[u8] = b"[shell]\n";

fn area() -> Option<&'static [u8]> {
    module("config").filter(|c| c.starts_with(CONFIG_MAGIC))
}
/// The installed system's configuration text; None on a live system.
pub fn config() -> Option<String> {
    area().map(|c| String::from_utf8_lossy(bytes0(&c[..c.len().min(SLOT)])).into_owned())
}
/// The `[accounts]` section of [`config`].
pub fn accounts() -> Option<String> {
    let c = config()?;
    c.split_once("[accounts]\n").map(|(_, a)| a.into())
}
/// The settings the desktop saved.
pub fn settings() -> Option<String> {
    let s = area()?.get(SLOT..CONFIG_BYTES)?;
    s.starts_with(SLOT_MAGIC).then(|| String::from_utf8_lossy(bytes0(&s[..SLOT - 1])).into_owned())
}

/// First sector of the partition the loader started from, if it is on this disk (UEFI).
pub fn boot_esp(d: &mut Disk) -> Option<u64> {
    let mut id = hex16(arg("loos.espguid")?)?;
    id[..4].reverse(); // a GUID's first three fields are little endian on the disk
    id[4..6].reverse();
    id[6..8].reverse();
    let mut entries = [0; 2048];
    d.read_at(1024, &mut entries).ok()?;
    entries.chunks_exact(128).find(|e| e[16..32] == id).map(|e| le64(e, 32))
}

/// True for the disk the running installation media is on.
pub fn is_boot_media(d: &mut Disk) -> bool {
    if is_uefi() {
        return boot_esp(d).is_some();
    }
    sector(d, TABLE_LBA).is_some_and(|t| t.starts_with(b"LOOSBTAB") && bytes0(&t[16..248]).split(|&c| c == b' ').any(|w| w == b"installer"))
}

fn le16(b: &[u8], at: usize) -> u64 {
    u16::from_le_bytes([b[at], b[at + 1]]).into()
}

/// The sector of `\LOOS\CONFIG.BIN` on the FAT32 partition at `part`, if the file is there and in one piece.
fn config_on_esp(d: &mut Disk, part: u64) -> Option<u64> {
    let b = sector(d, part)?;
    let per_cluster = u64::from(b[13]);
    if le16(&b, 11) != 512 || per_cluster == 0 {
        return None;
    }
    let fat = part.checked_add(le16(&b, 14))?;
    let data = fat.checked_add(u64::from(b[16]) * u64::from(le32(&b, 36)))?;
    let valid = |c: u32| (2..0x0fff_fff8).contains(&c);
    let lba = |c: u32| data.checked_add(u64::from(c - 2) * per_cluster);
    let next = |d: &mut Disk, c: u32| Some(le32(&sector(d, fat + u64::from(c) / 128)?, c as usize % 128 * 4) & 0x0fff_ffff);
    let find = |d: &mut Disk, dir: u32, name: &[u8]| {
        let mut c = dir;
        for _ in 0..4096 {
            if !valid(c) {
                return None;
            }
            for s in 0..per_cluster {
                for e in sector(d, lba(c)? + s)?.chunks_exact(32) {
                    match e[0] {
                        0 => return None,
                        0xe5 => {}
                        _ if e[11] != 0x0f && e[..11] == *name => return Some(((le16(e, 20) << 16 | le16(e, 26)) as u32, le32(e, 28))),
                        _ => {}
                    }
                }
            }
            c = next(d, c)?;
        }
        None
    };
    let (dir, _) = find(d, le32(&b, 44), b"LOOS       ")?;
    let (first, size) = find(d, dir, b"CONFIG  BIN")?;
    if !valid(first) || size as usize != CONFIG_BYTES {
        return None;
    }
    for c in first..first + (CONFIG_BYTES as u64 / 512).div_ceil(per_cluster) as u32 - 1 {
        if next(d, c)? != c + 1 {
            return None;
        }
    }
    lba(first)
}

/// The disk and sector of this system's configuration area: the only one with exactly the machine half it started with.
fn location() -> Option<(i32, Disk, u64)> {
    let ours = &area()?.get(..CONFIG_BYTES)?[..SLOT];
    let mut found = None;
    for (i, mut d) in block::disks() {
        let at = if is_uefi() { boot_esp(&mut d).and_then(|esp| config_on_esp(&mut d, esp)) } else { Some(CONFIG_LBA) };
        let Some(at) = at else { continue };
        let mut head = [0; SLOT];
        if d.read_at(at * 512, &mut head).is_err() || head != *ours {
            continue;
        }
        if found.is_some() {
            return None; // two copies: no guessing
        }
        found = Some((i, d, at));
    }
    found
}

/// Why settings were not saved.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SaveError {
    /// A live system: they stay in memory.
    Live,
    TooLarge,
    /// The machine's text reaches into the slot.
    MachineText,
    NotFound,
    Disk,
}

/// Writes the settings slot and reads it back.
pub fn save_settings(text: &[u8]) -> Result<(), SaveError> {
    let area = area().filter(|c| c.len() >= CONFIG_BYTES).ok_or(SaveError::Live)?;
    if text.len() >= SLOT || !text.starts_with(SLOT_MAGIC) {
        return Err(SaveError::TooLarge);
    }
    if !area[..SLOT].contains(&0) {
        return Err(SaveError::MachineText);
    }
    let (_, mut d, lba) = location().ok_or(SaveError::NotFound)?;
    let (mut slot, mut back) = ([0; SLOT], [0; SLOT]);
    slot[..text.len()].copy_from_slice(text);
    let at = lba * 512 + SLOT as u64;
    if d.write_at(at, &slot).is_err() || d.read_at(at, &mut back).is_err() || back != slot {
        return Err(SaveError::Disk);
    }
    // A later read during this boot sees the same.
    // SAFETY: inside the module, which is writable memory; no reference to it is in use.
    unsafe { core::ptr::copy_nonoverlapping(slot.as_ptr(), area.as_ptr().cast_mut().add(SLOT), SLOT) };
    Ok(())
}

/// The volume that holds this system's files.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Volume {
    /// A live system: the RAM disk the loader brought.
    Live,
    /// Its btrfs UUID.
    Uuid([u8; 16]),
    /// Installed before 2026-12-23, when the UUID was not recorded.
    Unnamed,
}

/// This system's volume, and the disk with its configuration if it is installed.
pub fn volume() -> (Volume, Option<i32>) {
    let named = |id: &str| hex16(id).map_or(Volume::Live, Volume::Uuid);
    if let Some(id) = arg("loos.data") {
        return (named(id), None);
    }
    let Some(c) = config() else { return (Volume::Live, None) };
    let id = c.lines().take_while(|l| *l != "[accounts]").find_map(|l| l.strip_prefix("data.uuid="));
    (id.map_or(Volume::Unnamed, named), location().map(|(i, ..)| i))
}

/// Words of the command line, for a module that filters them.
pub fn words(line: &str) -> Vec<&str> {
    line.split(' ').filter(|w| !w.is_empty()).collect()
}
