//! The installer: puts the running installation media on a disk. Also the installed system's configuration area.
//!
//! The source is the media's own files, delivered by the loader as boot modules (BIOS: the whole image as `bootimg`;
//! UEFI: `kernel.elf`, `efi`, `boot.cfg` and any extra ones), so it works from any media the firmware can start and the
//! kernel never has to read it. The target is any ATA, AHCI or NVMe disk.
//!
//! - BIOS: MBR, stage 2, boot table, configuration, boot files, gap, btrfs data partition (MBR entry).
//! - UEFI: GPT, ESP (FAT32: `EFI\BOOT\BOOTX64.EFI`; `LOOS\` with `KERNEL.ELF`, `BOOT.CFG`, `CONFIG.BIN` and the modules),
//!   btrfs data partition.
//!
//! The configuration holds the new account (only a PBKDF2 hash of its password), the machine's settings and the UUID of
//! the data partition. Old partition tables and signatures are wiped first; everything written is read back.
use crate::lin::{say, time_us};
use crate::persist::{self, Disk};
use alloc::borrow::Cow;
use alloc::{boxed::Box, format, string::String, vec, vec::Vec};
use core::ffi::{c_char, c_int, c_void, CStr};
use core::ptr::{addr_of, addr_of_mut, null, null_mut};
use loos_btrfs_ops::volume::Super;
use loos_fs::BlockDev;
use loos_shell::installer::{InstConfig, InstDisk, ShellInstBackend};
use loos_shell::session::{self, ShellAccount, ShellAccounts, ACC_MAX, ACC_NAME_MAX};
use loos_vfs::parts::{le32, le64, sector};

// The BIOS boot area: `boot/bios/build.sh`.
const TABLE_LBA: u64 = 65;
const TABLE_BYTES: usize = 1024;
const TABLE_FILES: usize = 248;
const TABLE_ENTRY: usize = 40;
const CONFIG_LBA: u64 = 67;

/// The configuration area. The first half is the machine's: header, keys, `[accounts]`. The second is the shell's
/// `[shell]` settings slot. The shell only writes the slot's sectors, so that even a torn write leaves the accounts alone.
const CONFIG_BYTES: usize = 4096;
const SLOT: usize = CONFIG_BYTES / 2;
const CONFIG_MAGIC: &[u8] = b"LOOSCFG1\n";
const SLOT_MAGIC: &[u8] = b"[shell]\n";

const CHUNK: u64 = 128;
const MIB: u64 = 1 << 20;
const MIN_DISK_SECTORS: u64 = 2048 * MIB / 512;
/// `LOOS_BTRFS_MIN_DEVICE_BYTES`.
const MIN_DATA_SECTORS: u64 = 128 * MIB / 512;
const ESP_MIN_BYTES: u64 = 300 * MIB;
/// FAT32 tables, clusters, and a second kernel (up to 64 MiB) for updates.
const ESP_SLACK_BYTES: u64 = 160 * MIB;
const WIPE_HEAD: u64 = 4096;
const WIPE_TAIL: u64 = 2048;
/// `DUMP_AREA_SECTORS` in `kernel.h`: crash dumps go right before the data partition.
const DUMP_SECTORS: u64 = 2048;

/// `struct loos_boot_module` in `bootinfo.h`.
#[repr(C)]
struct Module {
    name: [u8; 16],
    phys: u64,
    size: u64,
}

/// `struct loos_bootinfo`.
#[repr(C)]
pub struct BootInfo {
    magic: u64,
    version: u32,
    size: u32,
    flags: u32,
    mmap_count: u32,
    addresses: [u64; 7],
    framebuffer: [u32; 5],
    module_count: u32,
    modules: [Module; 8],
    cmdline: [u8; 256],
}
const _: () = assert!(core::mem::size_of::<BootInfo>() == 616);

static mut BOOT: Option<&'static BootInfo> = None;

/// `struct gpt_part` in `diskfmt.h`.
#[repr(C)]
struct GptPart {
    first: u64,
    last: u64,
    ty: [u8; 16],
    id: [u8; 16],
    name: [u8; 36],
}

/// `struct fat32`; only the C side looks inside.
#[repr(C, align(8))]
struct Fat32([u8; 131_200]);

/// `struct loos_btrfs_mkfs_params`.
#[repr(C)]
struct MkfsParams {
    bytes: u64,
    label: *const c_char,
    fsid: [u8; 16],
    others: [[u8; 16]; 3],
    time: u64,
}

type WriteFn = unsafe extern "C" fn(*mut c_void, u64, *const c_void, usize) -> c_int;
type ReadFn = unsafe extern "C" fn(*mut c_void, u64, *mut c_void, usize) -> c_int;

extern "C" {
    static GPT_TYPE_ESP: [u8; 16];
    static GPT_TYPE_LINUX_DATA: [u8; 16];
    fn krandom(out: *mut u8, n: usize);
    fn rtc_unix() -> u64;
    fn gpt_first_usable_lba() -> u64;
    fn gpt_last_usable_lba(sectors: u64) -> u64;
    fn gpt_write(sectors: u64, id: *const u8, parts: *const GptPart, n: c_int, boot: *const u8, write: WriteFn, to: *mut c_void) -> c_int;
    fn fat32_fat_entries(bytes: u64) -> u32;
    fn fat32_format(fs: *mut Fat32, write: WriteFn, to: *mut c_void, base: u64, bytes: u64, id: u32, label: *const c_char, time: u64, fat: *mut u32) -> c_int;
    fn fat32_mkdir(fs: *mut Fat32, parent: u32, name: *const c_char) -> u32;
    fn fat32_write_file(fs: *mut Fat32, dir: u32, name: *const c_char, size: u64, read: ReadFn, from: *mut c_void, first: *mut u32) -> c_int;
    fn fat32_cluster_offset(fs: *const Fat32, cluster: u32) -> u64;
    fn fat32_finish(fs: *mut Fat32) -> c_int;
    fn loos_btrfs_mkfs(p: *const MkfsParams, write: WriteFn, to: *mut c_void) -> c_int;
}

/// Where the C formatters write: a disk, and the byte their offsets count from.
struct Sink(Disk, u64);

unsafe extern "C" fn put(to: *mut c_void, offset: u64, data: *const c_void, n: usize) -> c_int {
    // SAFETY: `to` is the Sink given along with this function, `data` holds `n` bytes.
    let (sink, data) = unsafe { (&mut *to.cast::<Sink>(), core::slice::from_raw_parts(data.cast::<u8>(), n)) };
    if sink.0.write_at(sink.1 + offset, data).is_ok() { 0 } else { -1 }
}

unsafe extern "C" fn get(from: *mut c_void, offset: u64, out: *mut c_void, n: usize) -> c_int {
    // SAFETY: `from` is the slice given along with this function, `out` has room for `n` bytes.
    let (data, out) = unsafe { (*from.cast::<&[u8]>(), core::slice::from_raw_parts_mut(out.cast::<u8>(), n)) };
    let Some(part) = data.get(offset as usize..offset as usize + n) else { return -1 };
    out.copy_from_slice(part);
    0
}

fn bytes0(b: &[u8]) -> &[u8] {
    &b[..b.iter().position(|&c| c == 0).unwrap_or(b.len())]
}
fn text(b: &[u8]) -> Cow<'_, str> {
    String::from_utf8_lossy(bytes0(b))
}
fn le16(b: &[u8], at: usize) -> u64 {
    u16::from_le_bytes([b[at], b[at + 1]]).into()
}
fn put32(b: &mut [u8], at: usize, v: u32) {
    b[at..at + 4].copy_from_slice(&v.to_le_bytes());
}

/// Fills `out` with `s`, cut to fit, and a NUL.
///
/// # Safety
/// `out` has room for `cap` bytes.
unsafe fn put_text(out: *mut c_char, cap: usize, s: &[u8]) -> c_int {
    if out.is_null() || cap == 0 {
        return 0;
    }
    let n = s.len().min(cap - 1);
    // SAFETY: n < cap.
    unsafe {
        core::ptr::copy_nonoverlapping(s.as_ptr(), out.cast(), n);
        *out.add(n) = 0;
    }
    n as c_int
}

// ---------------------------------------------------------------- what the loader passed

fn boot() -> Option<&'static BootInfo> {
    // SAFETY: set once at the start of the boot, single-threaded.
    unsafe { BOOT }
}

fn modules() -> impl Iterator<Item = (&'static [u8], &'static [u8])> {
    let all = boot().map_or(&[][..], |b| &b.modules[..(b.module_count as usize).min(b.modules.len())]);
    // SAFETY: the loader's modules are identity mapped and never freed.
    all.iter().map(|m| (bytes0(&m.name), unsafe { core::slice::from_raw_parts(m.phys as *const u8, m.size as usize) }))
}
fn module(name: &str) -> Option<&'static [u8]> {
    modules().find(|(n, _)| *n == name.as_bytes()).map(|(_, data)| data)
}
fn is_uefi() -> bool {
    boot().is_some_and(|b| b.flags & 1 != 0)
}

/// The value of `key` (with its `=`) on the kernel command line.
fn cmdline(key: &str) -> Option<&'static [u8]> {
    bytes0(&boot()?.cmdline).split(|&c| c == b' ').find_map(|w| w.strip_prefix(key.as_bytes()))
}

/// The first 16 bytes in hexadecimal text; other characters are skipped.
fn hex16(text: &[u8]) -> Option<[u8; 16]> {
    let mut digits = text.iter().filter_map(|&c| (c as char).to_digit(16));
    let mut id = [0; 16];
    for b in &mut id {
        *b = (digits.next()? << 4 | digits.next()?) as u8;
    }
    Some(id)
}

// ---------------------------------------------------------------- the installed configuration

/// The configuration area this system started with, if it is an installed one.
fn config() -> Option<&'static [u8]> {
    module("config").filter(|c| c.starts_with(CONFIG_MAGIC))
}

/// First sector of the partition the loader started from, if it is on this disk (UEFI).
fn boot_esp(d: &mut Disk) -> Option<u64> {
    let mut id = hex16(cmdline("loos.espguid=")?)?;
    id[..4].reverse(); // a GUID's first three fields are little endian on the disk
    id[4..6].reverse();
    id[6..8].reverse();
    let mut entries = [0; 2048];
    d.read_at(1024, &mut entries).ok()?;
    entries.chunks_exact(128).find(|e| e[16..32] == id).map(|e| le64(e, 32))
}

/// True for the disk the running installation media is on.
fn is_boot_media(d: &mut Disk) -> bool {
    if is_uefi() {
        return boot_esp(d).is_some();
    }
    sector(d, TABLE_LBA).is_some_and(|t| t.starts_with(b"LOOSBTAB") && bytes0(&t[16..TABLE_FILES]).split(|&c| c == b' ').any(|w| w == b"installer"))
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
fn config_location() -> Option<(c_int, Disk, u64)> {
    let ours = &module("config")?.get(..CONFIG_BYTES)?[..SLOT];
    let mut found = None;
    for (i, mut d) in persist::disks() {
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

/// The volume that holds this system's files.
pub(crate) enum Volume {
    /// A live system: none.
    Live,
    /// Its btrfs UUID.
    Uuid([u8; 16]),
    /// Installed before 2026-12-23, when the UUID was not recorded.
    Unnamed,
}

/// This system's volume, and the disk with its configuration if it is installed.
pub(crate) fn volume() -> (Volume, Option<c_int>) {
    let named = |id: &[u8]| hex16(id).map_or(Volume::Live, Volume::Uuid);
    if let Some(id) = cmdline("loos.data=") {
        return (named(id), None);
    }
    let Some(c) = config() else { return (Volume::Live, None) };
    let mut machine = bytes0(c).split(|&b| b == b'\n').take_while(|l| *l != b"[accounts]");
    let id = machine.find_map(|l| l.strip_prefix(b"data.uuid="));
    (id.map_or(Volume::Unnamed, named), config_location().map(|(i, ..)| i))
}

#[no_mangle]
pub unsafe extern "C" fn install_set_bootinfo(b: *const BootInfo) {
    // SAFETY: the loader's block, which stays.
    unsafe { BOOT = b.as_ref() };
}

#[no_mangle]
pub unsafe extern "C" fn install_read_config(out: *mut c_char, cap: usize) -> c_int {
    // SAFETY: the caller's buffer.
    config().map_or(0, |c| unsafe { put_text(out, cap, bytes0(c)) })
}

#[no_mangle]
pub unsafe extern "C" fn install_read_settings(out: *mut c_char, cap: usize) -> c_int {
    match config().and_then(|c| c.get(SLOT..CONFIG_BYTES)).filter(|s| s.starts_with(SLOT_MAGIC)) {
        // SAFETY: the caller's buffer.
        Some(s) => unsafe { put_text(out, cap, bytes0(&s[..SLOT - 1])) },
        None => 0,
    }
}

#[no_mangle]
pub unsafe extern "C" fn install_write_settings(settings: *const c_char, len: usize) -> c_int {
    // SAFETY: `len` bytes from the shell.
    let settings = unsafe { core::slice::from_raw_parts(settings.cast::<u8>(), len) };
    let Some(module) = module("config").filter(|c| c.len() >= CONFIG_BYTES) else { return -1 }; // live: they stay in memory
    if len >= SLOT || !settings.starts_with(SLOT_MAGIC) {
        return -2;
    }
    if !module[..SLOT].contains(&0) {
        return -3; // the machine's text reaches into the slot
    }
    let Some((_, mut d, lba)) = config_location() else { return -4 };
    let (mut slot, mut back) = ([0; SLOT], [0; SLOT]);
    slot[..len].copy_from_slice(settings);
    let at = lba * 512 + SLOT as u64;
    if d.write_at(at, &slot).is_err() || d.read_at(at, &mut back).is_err() || back != slot {
        return -5;
    }
    // A later read during this boot sees the same.
    // SAFETY: inside the module, which is writable memory; no reference to it is in use.
    unsafe { core::ptr::copy_nonoverlapping(slot.as_ptr(), module.as_ptr().cast_mut().add(SLOT), SLOT) };
    0
}

#[no_mangle]
pub extern "C" fn install_is_boot_media(disk: c_int) -> c_int {
    persist::disk(disk).is_some_and(|mut d| is_boot_media(&mut d)).into()
}

// ---------------------------------------------------------------- installing

#[derive(Clone, Copy)]
enum Phase {
    Account,
    Wipe(u64),
    Copy(u64),
    Gpt,
    EspFormat,
    EspFiles(usize),
    EspFinish,
    Btrfs,
    VerifyCopy(u64),
    VerifyFiles(usize),
    VerifyData,
    Done,
}

#[derive(Clone, Copy)]
enum Dir {
    Boot,
    Loos,
}

struct EspFile {
    /// 8.3, with a NUL.
    name: String,
    dir: Dir,
    data: Cow<'static, [u8]>,
    /// First cluster, once written.
    first: u32,
}

struct Fat {
    fs: Box<Fat32>,
    /// `fs` points to these two.
    _table: Vec<u32>,
    _sink: Box<Sink>,
    boot: u32,
    loos: u32,
}

enum Media {
    /// The first `end` sectors are the media's, except the partition table, the boot table and the configuration.
    Bios { image: &'static [u8], table: [u8; TABLE_BYTES], end: u64 },
    Uefi { files: Vec<EspFile>, esp: u64, esp_sectors: u64, fat: Option<Fat> },
}

/// An installation in progress.
struct Job {
    disk: Disk,
    cfg: InstConfig,
    config: [u8; CONFIG_BYTES],
    media: Media,
    /// The data partition.
    data: u64,
    data_sectors: u64,
    fsid: [u8; 16],
    phase: Phase,
}

impl Drop for Job {
    fn drop(&mut self) {
        self.forget_password();
    }
}

static mut JOB: Option<Box<Job>> = None;

fn uuid() -> [u8; 16] {
    let mut u = [0; 16];
    // SAFETY: fills 16 bytes.
    unsafe { krandom(u.as_mut_ptr(), 16) };
    u[6] = u[6] & 0x0f | 0x40;
    u[8] = u[8] & 0x3f | 0x80;
    u
}

unsafe extern "C" fn random(out: *mut u8, n: usize, _: *mut c_void) {
    // SAFETY: the caller's buffer.
    unsafe { krandom(out, n) };
}

/// PBKDF2 rounds that take about 0.3 s on this machine.
fn iterations() -> u32 {
    let mut out = [0; 32];
    // SAFETY: monotonic clock.
    let start = unsafe { time_us() };
    loos_security::hash::pbkdf2(b"calibration", b"0123456789abcdef", 2000, &mut out);
    core::hint::black_box(&out);
    // SAFETY: as above.
    let took = unsafe { time_us() }.saturating_sub(start).max(1);
    (2000 * 300_000 / took).clamp(10_000, 1_000_000) as u32 / 1000 * 1000
}

/// A kernel command line without the installer's own words. They may hold a password.
fn without_installer(line: &[u8]) -> Vec<u8> {
    let keep = |w: &&[u8]| !w.is_empty() && *w != b"installer" && !w.starts_with(b"installer.");
    line.split(|&c| c == b' ').filter(keep).collect::<Vec<_>>().join(&b' ')
}

/// `BOOT.CFG` of the installed system: the media's, without the installer's words and modules, with the configuration.
fn installed_cfg(media: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    for line in bytes0(media).split(|&c| c == b'\n') {
        let line = line.strip_suffix(b"\r").unwrap_or(line);
        if let Some(words) = line.strip_prefix(b"cmdline=") {
            out.extend_from_slice(b"cmdline=");
            out.extend(without_installer(words));
        } else if line.is_empty() || [&b"module=efi:"[..], b"module=kernel.elf:", b"module=boot.cfg:", b"module=config:"].iter().any(|m| line.starts_with(m)) {
            continue;
        } else {
            out.extend_from_slice(line);
        }
        out.push(b'\n');
    }
    out.extend_from_slice(b"module=config:\\LOOS\\CONFIG.BIN\n");
    out
}

/// The boot table of the installed system, and where the boot files end.
fn installed_table(image: &[u8]) -> Result<([u8; TABLE_BYTES], u64), &'static str> {
    const DAMAGED: &str = "The installation image is damaged.";
    let at = TABLE_LBA as usize * 512;
    let mut t: [u8; TABLE_BYTES] = image.get(at..at + TABLE_BYTES).and_then(|t| t.try_into().ok()).ok_or("This media cannot install: its image was not loaded.")?;
    let mut n = le32(&t, 8) as usize;
    if !t.starts_with(b"LOOSBTAB") || !(1..=9).contains(&n) {
        return Err(DAMAGED);
    }
    let entry = |i: usize| TABLE_FILES + TABLE_ENTRY * i;
    if let Some(i) = (0..n).find(|&i| t[entry(i)..].starts_with(b"bootimg\0")) {
        t.copy_within(entry(i + 1)..entry(n), entry(i)); // the installed system has no use for the image
        n -= 1;
        t[entry(n)..entry(n + 1)].fill(0);
        put32(&mut t, 8, n as u32);
    }
    let words = without_installer(bytes0(&t[16..TABLE_FILES - 1]));
    t[16..TABLE_FILES].fill(0);
    t[16..16 + words.len()].copy_from_slice(&words);
    let files = (0..n).map(|i| u64::from(le32(&t, entry(i) + 16)) + u64::from(le32(&t, entry(i) + 24)));
    let end = files.fold(CONFIG_LBA + (CONFIG_BYTES / 512) as u64, u64::max);
    if end > (image.len() / 512) as u64 {
        return Err("The installation image is truncated.");
    }
    Ok((t, end))
}

/// The files of the boot partition. `CONFIG.BIN` is filled in later.
fn esp_files() -> Option<Vec<EspFile>> {
    let file = |name: &str, dir, data| EspFile { name: format!("{name}\0"), dir, data, first: 0 };
    let mut files = vec![
        file("BOOTX64.EFI", Dir::Boot, module("efi")?.into()),
        file("KERNEL.ELF", Dir::Loos, module("kernel.elf")?.into()),
        file("BOOT.CFG", Dir::Loos, installed_cfg(module("boot.cfg")?).into()),
        file("CONFIG.BIN", Dir::Loos, vec![0; CONFIG_BYTES].into()),
    ];
    for (name, data) in modules().filter(|(n, _)| ![&b"efi"[..], b"kernel.elf", b"boot.cfg", b"config"].contains(n)) {
        let name: String = name.iter().filter(|c| c.is_ascii_alphanumeric()).take(8).map(|c| c.to_ascii_uppercase() as char).collect();
        files.push(file(&format!("{name}.BIN"), Dir::Loos, data.into()));
    }
    Some(files)
}

fn align(lba: u64) -> u64 {
    lba.next_multiple_of(2048)
}

impl Job {
    fn new(cfg: &InstConfig) -> Result<Box<Self>, &'static str> {
        let mut disk = persist::disk(cfg.disk).ok_or("The selected disk cannot be used.")?;
        if is_boot_media(&mut disk) {
            return Err("That disk holds the installation media.");
        }
        let sectors = disk.info().sectors;
        if too_small(&disk) {
            return Err("The disk is too small or uses 4K sectors.");
        }
        let (media, data, end);
        if is_uefi() {
            let files = esp_files().ok_or("This media cannot install: its boot files were not loaded.")?;
            let need = ESP_SLACK_BYTES + files.iter().map(|f| f.data.len() as u64).sum::<u64>();
            let esp_sectors = need.next_multiple_of(MIB).max(ESP_MIN_BYTES) / 512;
            // SAFETY: plain computations.
            let (esp, last) = unsafe { (gpt_first_usable_lba(), gpt_last_usable_lba(sectors)) };
            (data, end) = (align(esp + esp_sectors + DUMP_SECTORS), last + 1);
            media = Media::Uefi { files, esp, esp_sectors, fat: None };
        } else {
            let image = module("bootimg").ok_or("This media cannot install: its image was not loaded.")?;
            let (table, boot_end) = installed_table(image)?;
            data = align(boot_end + DUMP_SECTORS);
            end = sectors.min(data + u64::from(u32::MAX)); // an MBR entry holds 32 bits
            media = Media::Bios { image, table, end: boot_end };
        }
        if data + MIN_DATA_SECTORS > end {
            return Err("The disk is too small for LoOS.");
        }
        let mut job = Box::new(Self { disk, cfg: InstConfig::EMPTY, config: [0; CONFIG_BYTES], media, data, data_sectors: end - data, fsid: uuid(), phase: Phase::Account });
        job.cfg = *cfg; // straight to its place: it holds the password
        Ok(job)
    }

    fn forget_password(&mut self) {
        self.cfg.password.fill(0);
        core::hint::black_box(&self.cfg.password);
    }

    /// Hashes the password and writes the configuration.
    fn account(&mut self) -> Result<(), &'static str> {
        let mut db = Box::new(ShellAccounts { acc: [ShellAccount::EMPTY; ACC_MAX], n: 0, autologin: [0; ACC_NAME_MAX], default_iters: iterations(), random: Some(random), random_user: null_mut() });
        let c = &self.cfg;
        let created = session::create(&mut db, bytes0(&c.username), bytes0(&c.display), bytes0(&c.password), null(), true);
        self.forget_password();
        if !created {
            return Err("Cannot create the account.");
        }
        let c = &self.cfg;
        let id: String = self.fsid.iter().map(|b| format!("{b:02x}")).collect();
        let head = format!(
            "LOOSCFG1\ndata.uuid={id}\nhostname={}\ndisplay={}\nnet.hard_off={}\nupdates.enabled={}\nui.base={}\nui.accent_hex={}\n[accounts]\n",
            text(&c.hostname), text(&c.display), u8::from(c.net_blocked), u8::from(c.updates), if c.theme_light { "latte" } else { "mocha" }, text(&c.accent_hex),
        );
        // The machine's half ends with a NUL.
        let room = self.config[..SLOT - 1].split_at_mut_checked(head.len()).ok_or("Configuration too large.")?;
        room.0.copy_from_slice(head.as_bytes());
        if session::save(&db, room.1.as_mut_ptr(), room.1.len()) == 0 {
            return Err("Cannot store the account.");
        }
        if let Media::Uefi { files, .. } = &mut self.media {
            files[3].data = self.config.to_vec().into();
        }
        Ok(())
    }

    /// Sectors `lba..` of the BIOS boot area as they are on the installed disk; empty at its end.
    fn boot_area(&self, lba: u64) -> Vec<u8> {
        let Media::Bios { image, table, end } = &self.media else { return Vec::new() };
        let mut b = image[lba as usize * 512..(lba + CHUNK).min(*end) as usize * 512].to_vec();
        let mut patch = |at: u64, data: &[u8]| {
            for (s, new) in (at..).zip(data.chunks_exact(512)) {
                if let Some(old) = s.checked_sub(lba).and_then(|i| b.chunks_exact_mut(512).nth(i as usize)) {
                    old.copy_from_slice(new);
                }
            }
        };
        let mut mbr = image[..512].to_vec();
        mbr[446..510].fill(0);
        mbr[446..454].copy_from_slice(&[0, 0xfe, 0xff, 0xff, 0x83, 0xfe, 0xff, 0xff]); // Linux; addresses beyond CHS
        put32(&mut mbr, 454, self.data as u32);
        put32(&mut mbr, 458, self.data_sectors as u32);
        mbr[510..].copy_from_slice(&[0x55, 0xaa]);
        patch(0, &mbr);
        patch(TABLE_LBA, table);
        patch(CONFIG_LBA, &self.config);
        b
    }

    fn write_gpt(&self, esp: u64, esp_sectors: u64) -> bool {
        let part = |first, sectors, ty, label: &str| {
            let mut name = [0; 36];
            name[..label.len()].copy_from_slice(label.as_bytes());
            GptPart { first, last: first + sectors - 1, ty, id: uuid(), name }
        };
        // SAFETY: constants.
        let (ty_esp, ty_data) = unsafe { (GPT_TYPE_ESP, GPT_TYPE_LINUX_DATA) };
        let parts = [part(esp, esp_sectors, ty_esp, "EFI System"), part(self.data, self.data_sectors, ty_data, "LoOS data")];
        let mut sink = Sink(self.disk, 0);
        // SAFETY: two partitions; `put` goes with the Sink.
        unsafe { gpt_write(self.disk.info().sectors, uuid().as_ptr(), parts.as_ptr(), 2, null(), put, addr_of_mut!(sink).cast()) == 0 }
    }

    fn format_data(&self) -> Result<(), &'static str> {
        // SAFETY: CMOS clock.
        let time = unsafe { rtc_unix() };
        let p = MkfsParams { bytes: self.data_sectors * 512, label: c"LoOS".as_ptr(), fsid: self.fsid, others: [uuid(), uuid(), uuid()], time };
        let mut sink = Sink(self.disk, self.data * 512);
        // SAFETY: `put` goes with the Sink.
        if unsafe { loos_btrfs_mkfs(&p, put, addr_of_mut!(sink).cast()) } != 0 {
            return Err("Cannot format the data partition.");
        }
        let mut mark = [0; 512];
        mark[..13].copy_from_slice(b"LOOSDUMP-AREA");
        mark[16] = 1;
        put32(&mut mark, 20, DUMP_SECTORS as u32);
        let mut disk = self.disk;
        disk.write_at((self.data - DUMP_SECTORS) * 512, &mark).map_err(|_| "Cannot write the crash dump area.")
    }

    /// Does the next piece of work. Returns what comes after it, the progress in percent, and what to show.
    fn step(&mut self) -> Result<(Phase, u64, &'static str), String> {
        const WRITE: &str = "Write error on the target disk.";
        const READ: &str = "Read error while verifying.";
        const COPYING: &str = "Copying system files";
        const VERIFYING: &str = "Verifying the installation";
        let mut disk = self.disk;
        Ok(match self.phase {
            Phase::Account => {
                self.account()?;
                (Phase::Wipe(0), 6, "Erasing the disk")
            }
            Phase::Wipe(at) => {
                let lba = if at < WIPE_HEAD { at } else { disk.info().sectors - WIPE_TAIL + at - WIPE_HEAD };
                disk.write_at(lba * 512, &[0; CHUNK as usize * 512]).map_err(|_| WRITE)?;
                let (at, all) = (at + CHUNK, WIPE_HEAD + WIPE_TAIL);
                let next = match &self.media {
                    _ if at < all => Phase::Wipe(at),
                    Media::Uefi { .. } => Phase::Gpt,
                    Media::Bios { .. } => Phase::Copy(0),
                };
                (next, 6 + at * 6 / all, "Erasing the disk")
            }
            Phase::Copy(lba) => {
                let b = self.boot_area(lba);
                disk.write_at(lba * 512, &b).map_err(|_| WRITE)?;
                let Media::Bios { end, .. } = self.media else { return Err(NOT_RUNNING.into()) };
                let lba = lba + b.len() as u64 / 512;
                (if lba < end { Phase::Copy(lba) } else { Phase::Btrfs }, 12 + lba * 50 / end, COPYING)
            }
            Phase::Btrfs => {
                self.format_data()?;
                (if is_uefi() { Phase::VerifyFiles(0) } else { Phase::VerifyCopy(0) }, 72, VERIFYING)
            }
            Phase::VerifyCopy(lba) => {
                let b = self.boot_area(lba);
                let mut back = vec![0; b.len()];
                disk.read_at(lba * 512, &mut back).map_err(|_| READ)?;
                if back != b {
                    return Err(format!("Verification failed near sector {lba}."));
                }
                let Media::Bios { end, .. } = self.media else { return Err(NOT_RUNNING.into()) };
                let lba = lba + b.len() as u64 / 512;
                (if lba < end { Phase::VerifyCopy(lba) } else { Phase::VerifyData }, 72 + lba * 24 / end, VERIFYING)
            }
            Phase::VerifyData => {
                let mut raw = vec![0; 4096];
                disk.read_at(self.data * 512 + (64 << 10), &mut raw).map_err(|_| READ)?;
                if !Super::parse(&raw, 64 << 10).is_ok_and(|s| s.fsid == self.fsid) {
                    return Err("The data partition did not verify.".into());
                }
                say("install: ok (verified)\n");
                (Phase::Done, 100, "")
            }
            Phase::Done => (Phase::Done, 100, ""),
            phase => return self.esp_step(phase),
        })
    }

    /// The steps for the GPT and the boot partition.
    fn esp_step(&mut self, phase: Phase) -> Result<(Phase, u64, &'static str), String> {
        const COPYING: &str = "Copying system files";
        const VERIFYING: &str = "Verifying the installation";
        let mut disk = self.disk;
        if let (Phase::Gpt, Media::Uefi { esp, esp_sectors, .. }) = (phase, &self.media) {
            if !self.write_gpt(*esp, *esp_sectors) {
                return Err("Cannot write the partition table.".into());
            }
            return Ok((Phase::EspFormat, 14, "Creating the boot partition"));
        }
        let Media::Uefi { files, esp, esp_sectors, fat } = &mut self.media else { return Err(NOT_RUNNING.into()) };
        let count = files.len();
        if matches!(phase, Phase::EspFormat) {
            *fat = Some(Fat::format(disk, *esp * 512, *esp_sectors * 512)?);
            return Ok((Phase::EspFiles(0), 18, COPYING));
        }
        let fat = fat.as_mut().ok_or(NOT_RUNNING)?;
        Ok(match phase {
            Phase::EspFiles(i) => {
                fat.write(&mut files[i])?;
                (if i + 1 < count { Phase::EspFiles(i + 1) } else { Phase::EspFinish }, 18 + (i as u64 + 1) * 40 / count as u64, COPYING)
            }
            Phase::EspFinish => {
                // SAFETY: formatted above.
                if unsafe { fat32_finish(&mut *fat.fs) } != 0 {
                    return Err("Cannot finish the boot partition.".into());
                }
                (Phase::Btrfs, 62, "Creating the data partition")
            }
            Phase::VerifyFiles(i) if i < count => {
                let f = &files[i];
                // SAFETY: as above.
                let at = unsafe { fat32_cluster_offset(&*fat.fs, f.first) };
                let mut back = vec![0; CHUNK as usize * 512];
                for (n, part) in f.data.chunks(back.len()).enumerate() {
                    let back = &mut back[..part.len().next_multiple_of(512)];
                    disk.read_at(at + n as u64 * CHUNK * 512, back).map_err(|_| "Read error while verifying.")?;
                    if back[..part.len()] != *part {
                        return Err(format!("Verification failed in {}.", f.name.trim_end_matches('\0')));
                    }
                }
                (Phase::VerifyFiles(i + 1), 72 + (i as u64 + 1) * 20 / (count as u64 + 1), VERIFYING)
            }
            Phase::VerifyFiles(_) => {
                if !sector(&mut disk, 1).is_some_and(|b| b.starts_with(b"EFI PART")) {
                    return Err("The partition table did not verify.".into());
                }
                (Phase::VerifyData, 96, VERIFYING)
            }
            _ => return Err(NOT_RUNNING.into()),
        })
    }
}

const NOT_RUNNING: &str = "The installer is not running.";

impl Fat {
    fn format(disk: Disk, base: u64, bytes: u64) -> Result<Self, &'static str> {
        // SAFETY: a plain computation.
        let entries = unsafe { fat32_fat_entries(bytes) } as usize;
        let mut table = Vec::new();
        table.try_reserve_exact(entries).map_err(|_| "Out of memory.")?;
        table.resize(entries, 0u32);
        // SAFETY: plain bytes, for which zero is a valid value. Too large to pass over the stack.
        let mut fs = unsafe { Box::<Fat32>::new_zeroed().assume_init() };
        let mut sink = Box::new(Sink(disk, 0));
        let id = uuid();
        // SAFETY: `table` has the asked-for entries; it and the Sink live as long as `fs`, and neither moves.
        let (boot, loos) = unsafe {
            let to = addr_of_mut!(*sink).cast();
            if entries == 0 || fat32_format(&mut *fs, put, to, base, bytes, le32(&id, 0), c"LOOSESP".as_ptr(), rtc_unix(), table.as_mut_ptr()) != 0 {
                return Err("Cannot format the boot partition.");
            }
            let efi = fat32_mkdir(&mut *fs, 2, c"EFI".as_ptr());
            (if efi == 0 { 0 } else { fat32_mkdir(&mut *fs, efi, c"BOOT".as_ptr()) }, fat32_mkdir(&mut *fs, 2, c"LOOS".as_ptr()))
        };
        if boot == 0 || loos == 0 {
            return Err("Cannot create the boot directories.");
        }
        Ok(Self { fs, _table: table, _sink: sink, boot, loos })
    }

    fn write(&mut self, f: &mut EspFile) -> Result<(), &'static str> {
        let dir = match f.dir {
            Dir::Boot => self.boot,
            Dir::Loos => self.loos,
        };
        let mut data: &[u8] = &f.data;
        // SAFETY: a NUL-terminated name; `get` goes with the slice.
        let r = unsafe { fat32_write_file(&mut *self.fs, dir, f.name.as_ptr().cast(), data.len() as u64, get, addr_of_mut!(data).cast(), &mut f.first) };
        if r == 0 { Ok(()) } else { Err("Write error on the boot partition.") }
    }
}

// ---------------------------------------------------------------- the wizard's and the kernel's side

fn too_small(d: &Disk) -> bool {
    d.info().sectors < MIN_DISK_SECTORS || d.info().sector_size_ok == 0
}

fn begin(cfg: &InstConfig) -> Result<(), &'static str> {
    // SAFETY: single-threaded; the steps run from the desktop loop.
    let job = unsafe { &mut *addr_of_mut!(JOB) };
    *job = None;
    *job = Some(Job::new(cfg)?);
    Ok(())
}

/// The next piece of work: progress and what to show, or None when all is done.
fn step() -> Result<Option<(u64, &'static str)>, String> {
    // SAFETY: as in `begin`.
    let slot = unsafe { &mut *addr_of_mut!(JOB) };
    let job = slot.as_mut().ok_or(NOT_RUNNING)?;
    if matches!(job.phase, Phase::Done) {
        return Ok(None);
    }
    match job.step() {
        Ok((next, percent, what)) => {
            job.phase = next;
            Ok(Some((percent, what)))
        }
        Err(e) => {
            *slot = None;
            Err(e)
        }
    }
}

unsafe extern "C" fn be_list(_: *mut c_void, out: *mut InstDisk, max: c_int) -> c_int {
    let mut n = 0;
    // The wizard's index is the disk's.
    while let Some(mut d) = persist::disk(n).filter(|_| n < max) {
        let mut o = InstDisk::EMPTY;
        let info = d.info();
        // SAFETY: the driver's NUL-terminated name and model, and `o`'s own buffers; `out` has room for `max` disks.
        unsafe {
            let name = format!("Disk {} ({})", n + 1, CStr::from_ptr(info.name.as_ptr()).to_string_lossy());
            put_text(o.name.as_mut_ptr().cast(), o.name.len(), name.as_bytes());
            put_text(o.model.as_mut_ptr().cast(), o.model.len(), CStr::from_ptr(info.model.as_ptr()).to_bytes());
            o.bytes = info.sectors * 512;
            o.too_small = too_small(&d);
            o.boot_media = is_boot_media(&mut d);
            out.add(n as usize).write(o);
        }
        n += 1;
    }
    n
}

unsafe extern "C" fn be_begin(_: *mut c_void, cfg: *const InstConfig, err: *mut c_char, cap: usize) -> bool {
    // SAFETY: the wizard's configuration and message buffer.
    unsafe { begin(&*cfg).map_err(|e| put_text(err, cap, e.as_bytes())).is_ok() }
}

unsafe extern "C" fn be_step(_: *mut c_void, percent: *mut c_int, msg: *mut c_char, msg_cap: usize, err: *mut c_char, err_cap: usize) -> c_int {
    // SAFETY: the wizard's number and message buffers.
    unsafe {
        match step() {
            Ok(Some((p, what))) => {
                *percent = p as c_int;
                put_text(msg, msg_cap, what.as_bytes());
                0
            }
            Ok(None) => {
                *percent = 100;
                1
            }
            Err(e) => {
                put_text(err, err_cap, e.as_bytes());
                -1
            }
        }
    }
}

unsafe extern "C" fn be_reboot(_: *mut c_void) {
    // SAFETY: the keyboard controller's reset line; then nothing more.
    unsafe { core::arch::asm!("out 0x64, al", "2: hlt", "jmp 2b", in("al") 0xfeu8, options(noreturn)) }
}

struct Backend(ShellInstBackend);
// SAFETY: never written; its `user` is null.
unsafe impl Sync for Backend {}
static BACKEND: Backend = Backend(ShellInstBackend { list_disks: Some(be_list), begin: Some(be_begin), step: Some(be_step), reboot: Some(be_reboot), user: null_mut() });

#[no_mangle]
pub extern "C" fn install_backend() -> *const ShellInstBackend {
    addr_of!(BACKEND.0)
}

/// Installs without questions (`installer.auto=<disk>`: tests and LoOS Switch).
#[no_mangle]
pub unsafe extern "C" fn install_unattended(disk: c_int, user: *const c_char, pass: *const c_char, host: *const c_char) -> c_int {
    let mut cfg = InstConfig { disk, net_blocked: true, ..InstConfig::EMPTY };
    for (to, from) in [(&mut cfg.username[..], user), (&mut cfg.display, user), (&mut cfg.hostname, host), (&mut cfg.password, pass)] {
        // SAFETY: NUL-terminated strings from the kernel.
        unsafe { put_text(to.as_mut_ptr().cast(), to.len(), CStr::from_ptr(from).to_bytes()) };
    }
    let mut r = begin(&cfg).map_err(String::from).map(|()| Some((0, "")));
    while let Ok(Some(_)) = r {
        r = step();
    }
    match r {
        Ok(_) => 0,
        Err(e) => {
            say(&format!("install: failed: {e}\n"));
            -1
        }
    }
}
