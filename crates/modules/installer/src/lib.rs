//! The installer: puts the running installation media on a disk. The recovery screen's repairs are in [`recovery`].
//!
//! The source is the media itself: the files the loader read (BIOS: the whole image as `bootimg`; UEFI: `kernel.elf`,
//! `efi`, `boot.cfg` and the modules) and the live root volume, so it works from any media the firmware can start. The
//! target is any disk a storage module drives.
//!
//! - BIOS: MBR, stage 2, boot table, configuration, boot files, gap, btrfs data partition (MBR entry).
//! - UEFI: GPT, ESP (FAT32: `EFI\\BOOT\\BOOTX64.EFI`; `LOOS\\` with `KERNEL.ELF`, `BOOT.CFG`, `CONFIG.BIN` and the modules
//!   needed to reach the data partition), btrfs data partition.
//!
//! Everything else is on the btrfs volume: `/modules`, `/drivers` and `/system` are copied from the live volume.
//!
//! The configuration holds the new account (only a PBKDF2 hash of its password), the machine's settings and the UUID of
//! the data partition. Old partition tables and signatures are wiped first; everything written is read back.
#![no_std]
extern crate alloc;

mod recovery;

use alloc::borrow::Cow;
use alloc::string::ToString;
use alloc::{boxed::Box, format, string::String, vec, vec::Vec};
use core::ffi::{c_char, c_int, c_void};
use core::cell::UnsafeCell;
use core::ptr::{addr_of, addr_of_mut, null, null_mut};
use core::sync::atomic::{AtomicU32, Ordering};
use kernel::block::{self, Chunked, Disk, Part};
use kernel::conf::{self, module, CONFIG_BYTES, CONFIG_LBA, SLOT, TABLE_LBA};
use kernel::thread::{self, Class};
use kernel::{dump, kprintln, services, tree};
use loos_fs::fat::{self, Fat};
use loos_fs::{gpt, BlockDev};
use loos_shell::installer::{InstConfig, InstDisk, ShellInstBackend};
use loos_shell::session::{self, ShellAccount, ShellAccounts, ACC_MAX, ACC_NAME_MAX};
use loos_vfs::parts::{le32, sector};
use loos_vfs::FileSystem;

// The BIOS boot table: `boot/tools/mkbios.py`.
const TABLE_BYTES: usize = 1024;
const TABLE_FILES: usize = 248;
const TABLE_ENTRY: usize = 40;
const TABLE_MAX: usize = 17;

const CHUNK: u64 = 128;
const MIB: u64 = 1 << 20;
const MIN_DISK_SECTORS: u64 = 2048 * MIB / 512;
/// What btrfs needs at least.
const MIN_DATA_SECTORS: u64 = 128 * MIB / 512;
const ESP_MIN_BYTES: u64 = 300 * MIB;
/// FAT32 tables, clusters, and a second kernel (up to 64 MiB) for updates.
const ESP_SLACK_BYTES: u64 = 160 * MIB;
const WIPE_HEAD: u64 = 4096;
const WIPE_TAIL: u64 = 2048;

extern "C" {
    fn krandom(out: *mut u8, n: usize);
    fn rtc_unix() -> u64;
    fn time_us() -> u64;
}

fn bytes0(b: &[u8]) -> &[u8] {
    &b[..b.iter().position(|&c| c == 0).unwrap_or(b.len())]
}
fn text(b: &[u8]) -> Cow<'_, str> {
    String::from_utf8_lossy(bytes0(b))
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

// ---------------------------------------------------------------- installing

#[derive(Clone, Copy)]
enum Phase {
    Account,
    Wipe(u64),
    Copy(u64),
    Gpt,
    EspFormat,
    /// A file, and how much of it is written.
    EspFiles(usize, usize),
    Btrfs,
    System,
    VerifyCopy(u64),
    VerifyFiles(usize, usize),
    VerifyData,
    Done,
}

/// A file of the boot partition.
struct EspFile {
    path: String,
    data: Cow<'static, [u8]>,
}

enum Media {
    /// The first `end` sectors are the media's, except the partition table, the boot table and the configuration.
    Bios { image: &'static [u8], table: [u8; TABLE_BYTES], end: u64 },
    Uefi { files: Vec<EspFile>, esp: u64, esp_sectors: u64 },
}

/// The one of [`esp_files`] that is filled in later.
const CONFIG_FILE: &str = "LOOS/CONFIG.BIN";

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
    let keep = |w: &&[u8]| !w.is_empty() && *w != b"installer" && *w != b"recovery" && !w.starts_with(b"installer.");
    line.split(|&c| c == b' ').filter(keep).collect::<Vec<_>>().join(&b' ')
}

/// `BOOT.CFG` of the installed system: the media's, without the installer's words and modules, with the configuration.
fn installed_cfg(media: &[u8]) -> Vec<u8> {
    // Only the installation media needs these; `root` is its live volume.
    const OURS: [&[u8]; 5] = [b"module=efi:", b"module=kernel.elf:", b"module=boot.cfg:", b"module=config:", b"module=root:"];
    let mut out = Vec::new();
    for line in bytes0(media).split(|&c| c == b'\n') {
        let line = line.strip_suffix(b"\r").unwrap_or(line);
        if let Some(words) = line.strip_prefix(b"cmdline=") {
            out.extend_from_slice(b"cmdline=");
            out.extend(without_installer(words));
        } else if line.is_empty() || OURS.iter().any(|m| line.starts_with(m)) {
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
    if !t.starts_with(b"LOOSBTAB") || !(1..=TABLE_MAX).contains(&n) {
        return Err(DAMAGED);
    }
    let entry = |i: usize| TABLE_FILES + TABLE_ENTRY * i;
    // The installed system has no use for the image, and has a volume of its own.
    while let Some(i) = (0..n).find(|&i| t[entry(i)..].starts_with(b"bootimg\0") || t[entry(i)..].starts_with(b"root\0")) {
        t.copy_within(entry(i + 1)..entry(n), entry(i));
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
    let file = |path: &str, data| EspFile { path: path.into(), data };
    let mut files = vec![
        file("EFI/BOOT/BOOTX64.EFI", module("efi")?.into()),
        file("LOOS/KERNEL.ELF", module("kernel.elf")?.into()),
        file("LOOS/BOOT.CFG", installed_cfg(module("boot.cfg")?).into()),
        file(CONFIG_FILE, vec![0; CONFIG_BYTES].into()),
    ];
    for (name, data) in conf::modules().filter(|(n, _)| !["efi", "kernel.elf", "boot.cfg", "config", "root"].contains(n)) {
        // The names `boot/uefi/build.sh` puts in BOOT.CFG.
        let name = name.to_ascii_uppercase();
        let name = if name.ends_with(".LKM") { name } else { format!("{name}.BIN") };
        files.push(file(&format!("LOOS/{name}"), data.into()));
    }
    Some(files)
}

/// Makes the boot partition at byte `base` and mounts it.
fn format_esp(disk: Disk, base: u64, bytes: u64) -> Result<Fat<Chunked>, &'static str> {
    fat::format(&mut Chunked(disk), base, bytes, le32(&uuid(), 0), "LOOSESP").map_err(|_| "Cannot format the boot partition.")?;
    let mut esp = open_esp(disk, base)?;
    ["EFI", "EFI/BOOT", "LOOS"].iter().try_for_each(|d| esp.mkdir(d)).map_err(|_| "Cannot create the boot directories.")?;
    esp.sync().map_err(|_| "Cannot create the boot directories.")?;
    Ok(esp)
}
fn open_esp(disk: Disk, base: u64) -> Result<Fat<Chunked>, &'static str> {
    let mut esp = Fat::mount(Chunked(disk), base).map_err(|_| "The boot partition cannot be read.")?;
    // SAFETY: CMOS clock.
    esp.set_time(unsafe { rtc_unix() });
    Ok(esp)
}
const ESP_WRITE: &str = "Write error on the boot partition.";
/// How much of a file is written or checked between two updates of the progress bar.
const ESP_PART: usize = 8 << 20;

fn write_esp(esp: &mut Fat<Chunked>, f: &EspFile) -> Result<(), &'static str> {
    esp.write_file(&f.path, &f.data).and_then(|()| esp.sync()).map_err(|_| ESP_WRITE)
}

/// Whether `to` has every file of the running system's release as it is here.
fn same_system(to: &mut dyn FileSystem) -> bool {
    let mut here = tree::tree();
    let Some(release) = tree::read(&mut here, tree::RELEASE) else { return false };
    let files = tree::release_files(&release);
    !files.is_empty() && files.iter().map(String::as_str).chain([tree::RELEASE]).all(|p| {
        let data = tree::read(&mut here, p);
        data.is_some() && data == tree::read(to, p)
    })
}

fn align(lba: u64) -> u64 {
    lba.next_multiple_of(2048)
}

impl Job {
    fn new(cfg: &InstConfig) -> Result<Box<Self>, &'static str> {
        let mut disk = block::disk(cfg.disk).ok_or("The selected disk cannot be used.")?;
        if conf::is_boot_media(&mut disk) {
            return Err("That disk holds the installation media.");
        }
        let sectors = disk.sectors();
        if too_small(&disk) {
            return Err("The disk is too small or uses 4K sectors.");
        }
        let (media, data, end);
        if conf::is_uefi() {
            let files = esp_files().ok_or("This media cannot install: its boot files were not loaded.")?;
            let need = ESP_SLACK_BYTES + files.iter().map(|f| f.data.len() as u64).sum::<u64>();
            let esp_sectors = need.next_multiple_of(MIB).max(ESP_MIN_BYTES) / 512;
            let esp = gpt::FIRST_USABLE;
            (data, end) = (align(esp + esp_sectors + dump::SECTORS), gpt::last_usable(sectors) + 1);
            media = Media::Uefi { files, esp, esp_sectors };
        } else {
            let image = module("bootimg").ok_or("This media cannot install: its image was not loaded.")?;
            let (table, boot_end) = installed_table(image)?;
            data = align(boot_end + dump::SECTORS);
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
        fill_config(&mut self.config, &head, &db)?;
        if let Media::Uefi { files, .. } = &mut self.media {
            files.iter_mut().filter(|f| f.path == CONFIG_FILE).for_each(|f| f.data = self.config.to_vec().into());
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

    fn write_gpt(&self, esp: u64, esp_sectors: u64) -> Result<(), &'static str> {
        let part = |first, sectors, ty, name| gpt::Partition { first, last: first + sectors - 1, ty, id: uuid(), name };
        let parts = [part(esp, esp_sectors, gpt::TYPE_ESP, "EFI System"), part(self.data, self.data_sectors, gpt::TYPE_LINUX, "LoOS data")];
        gpt::write(&mut Chunked(self.disk), uuid(), &parts).map_err(|_| "Cannot write the partition table.")
    }

    fn data_part(&self) -> Part {
        Part { disk: self.disk, start: self.data * 512, len: self.data_sectors * 512 }
    }

    fn format_data(&self) -> Result<(), String> {
        let fs = tree::FS.get().ok_or("The btrfs module is not loaded.")?;
        fs.format(self.data_part(), "LoOS", self.fsid).map_err(|e| format!("Cannot format the data partition: {e}."))?;
        let mut mark = [0; 512];
        mark[..dump::MARK.len()].copy_from_slice(dump::MARK);
        mark[16] = 1;
        put32(&mut mark, 20, dump::SECTORS as u32);
        let mut disk = self.disk;
        disk.write_at((self.data - dump::SECTORS) * 512, &mark).map_err(|_| "Cannot write the crash dump area.".into())
    }

    /// Mounts the new volume for `f`.
    fn with_volume<T>(&self, f: impl FnOnce(&mut dyn FileSystem) -> Result<T, String>) -> Result<T, String> {
        with_volume(self.data_part(), f)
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
                let lba = if at < WIPE_HEAD { at } else { disk.sectors() - WIPE_TAIL + at - WIPE_HEAD };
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
                (Phase::System, 64, "Copying modules and drivers")
            }
            Phase::System => {
                self.with_volume(|to| tree::System::read(&mut tree::tree(), "")?.write(to, "")).map_err(|e| format!("Cannot copy the system files: {e}."))?;
                (if conf::is_uefi() { Phase::VerifyFiles(0, 0) } else { Phase::VerifyCopy(0) }, 72, VERIFYING)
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
                let same = self.with_volume(|v| Ok(same_system(v)))?;
                if !same || tree::FS.get().and_then(|f| f.probe(&mut self.data_part())).is_none_or(|p| p.uuid != self.fsid) {
                    return Err("The data partition did not verify.".into());
                }
                kprintln!("install: ok (verified)");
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
        let Media::Uefi { files, esp, esp_sectors } = &self.media else { return Err(NOT_RUNNING.into()) };
        let count = files.len();
        // Large files take many steps: what follows when file `i` is done up to `to`, and what part of `whole` that is.
        let after = |i: usize, to: usize, phase: fn(usize, usize) -> Phase| if to < files[i].data.len() { phase(i, to) } else { phase(i + 1, 0) };
        let bytes = |n: usize| files[..n].iter().map(|f| f.data.len() as u64).sum::<u64>();
        let share = |i: usize, to: usize, whole: u64| (bytes(i) + to as u64) * whole / bytes(count).max(1);
        Ok(match phase {
            Phase::Gpt => {
                self.write_gpt(*esp, *esp_sectors)?;
                (Phase::EspFormat, 14, "Creating the boot partition")
            }
            Phase::EspFormat => {
                format_esp(disk, *esp * 512, *esp_sectors * 512)?;
                (Phase::EspFiles(0, 0), 18, COPYING)
            }
            Phase::EspFiles(i, at) if i < count => {
                let f = &files[i];
                let to = f.data.len().min(at + ESP_PART);
                let mut fat = open_esp(disk, *esp * 512)?;
                // The first part replaces what an interrupted attempt may have left.
                if at == 0 { fat.write_file(&f.path, &f.data[..to]) } else { fat.write_at(&f.path, at as u64, &f.data[at..to]) }
                    .and_then(|()| fat.sync())
                    .map_err(|_| ESP_WRITE)?;
                (after(i, to, Phase::EspFiles), 18 + share(i, to, 40), COPYING)
            }
            Phase::EspFiles(..) => (Phase::Btrfs, 62, "Creating the data partition"),
            Phase::VerifyFiles(i, at) if i < count => {
                let f = &files[i];
                let to = f.data.len().min(at + ESP_PART);
                let mut back = vec![0; to - at];
                let mut fat = open_esp(disk, *esp * 512)?;
                let same = fat.stat(&f.path).is_ok_and(|s| s.size as usize == f.data.len()) && fat.read_file(&f.path, at as u64, &mut back) == Ok(to - at) && back == f.data[at..to];
                if !same {
                    return Err(format!("Verification failed in {}.", f.path));
                }
                (after(i, to, Phase::VerifyFiles), 72 + share(i, to, 20), VERIFYING)
            }
            Phase::VerifyFiles(..) => {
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

/// Mounts a volume that is not the running system's for `f`, and makes what that did durable.
fn with_volume<T>(part: Part, f: impl FnOnce(&mut dyn FileSystem) -> Result<T, String>) -> Result<T, String> {
    let mut m = tree::FS.get().ok_or("the btrfs module is not loaded")?.mount(part)?;
    if let Some(why) = m.read_only {
        return Err(format!("the volume cannot be written: {why}"));
    }
    // SAFETY: CMOS clock.
    m.fs.set_now(unsafe { rtc_unix() });
    let r = f(&mut tree::Upper(&mut m.fs))?;
    m.fs.flush().map_err(|e| e.to_string())?;
    Ok(r)
}

// ---------------------------------------------------------------- recovery

/// The machine's half (`head`, ending with `[accounts]`, and the accounts) of a configuration area.
fn fill_config(config: &mut [u8; CONFIG_BYTES], head: &str, db: &ShellAccounts) -> Result<(), &'static str> {
    // The machine's half ends with a NUL.
    let room = config[..SLOT - 1].split_at_mut_checked(head.len()).ok_or("Configuration too large.")?;
    room.0.copy_from_slice(head.as_bytes());
    if session::save(db, room.1.as_mut_ptr(), room.1.len()) == 0 {
        return Err("Cannot store the account.");
    }
    Ok(())
}

/// `BOOT.CFG` as the installer writes it, from this media's.
pub(crate) fn default_boot_cfg() -> Option<Vec<u8>> {
    module("boot.cfg").map(installed_cfg)
}

/// Formats the boot partition and writes it anew from this media. The data partition keeps its files; the accounts were
/// on the boot partition, so one without a password takes their place.
pub(crate) fn rebuild_boot_partition(boot: Part, mut data: Part) -> Result<(), String> {
    let volume = tree::FS.get().and_then(|f| f.probe(&mut data)).ok_or("The data partition is damaged; its files cannot be found.")?;
    let id: String = volume.uuid.iter().map(|b| format!("{b:02x}")).collect();
    let mut db = Box::new(ShellAccounts { acc: [ShellAccount::EMPTY; ACC_MAX], n: 0, autologin: [0; ACC_NAME_MAX], default_iters: iterations(), random: Some(random), random_user: null_mut() });
    if !session::create(&mut db, b"user", b"User", b"", null(), true) {
        return Err("Cannot create the account.".into());
    }
    let mut config = [0; CONFIG_BYTES];
    fill_config(&mut config, &format!("LOOSCFG1\ndata.uuid={id}\nhostname=loos\n[accounts]\n"), &db)?;
    let mut files = esp_files().ok_or("This recovery media is incomplete.")?;
    files.iter_mut().filter(|f| f.path == CONFIG_FILE).for_each(|f| f.data = config.to_vec().into());
    let mut esp = format_esp(boot.disk, boot.start, boot.len)?;
    files.iter().try_for_each(|f| write_esp(&mut esp, f))?;
    Ok(())
}

// ---------------------------------------------------------------- the wizard's and the kernel's side

fn too_small(d: &Disk) -> bool {
    d.sectors() < MIN_DISK_SECTORS || !d.usable()
}

fn begin(cfg: &InstConfig) -> Result<(), &'static str> {
    // SAFETY: the kernel lock is held; the wizard begins only while no thread installs.
    let job = unsafe { &mut *addr_of_mut!(JOB) };
    if worker().is_some() {
        return Err("an installation is in progress");
    }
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
    // The wizard counts rows; `be_begin` turns its choice back into a disk.
    let rows = choices();
    for (i, d) in rows.iter().take(max.max(0) as usize).enumerate() {
        let mut o = InstDisk::EMPTY;
        // SAFETY: `o`'s own buffers; `out` has room for `max` disks.
        unsafe {
            put_text(o.name.as_mut_ptr().cast(), o.name.len(), format!("Disk {} ({})", i + 1, d.name()).as_bytes());
            put_text(o.model.as_mut_ptr().cast(), o.model.len(), d.model().as_bytes());
            o.bytes = d.sectors() * 512;
            o.too_small = too_small(d);
            o.boot_media = conf::is_boot_media(&mut { *d });
            out.add(i).write(o);
        }
    }
    rows.len().min(max.max(0) as usize) as c_int
}

/// The disks the wizard offers: all but the live volume in memory. By name, so that their order does not depend on which
/// driver was loaded first.
fn choices() -> Vec<Disk> {
    let mut v: Vec<Disk> = block::all().filter(|d| !d.name().starts_with("ram")).collect();
    v.sort_by_key(Disk::name);
    v
}

unsafe extern "C" fn be_begin(_: *mut c_void, cfg: *const InstConfig, err: *mut c_char, cap: usize) -> bool {
    // SAFETY: the wizard's configuration and message buffer.
    unsafe {
        let mut cfg = *cfg;
        cfg.disk = choices().get(cfg.disk as usize).map_or(-1, Disk::number);
        let r = begin(&cfg).map_err(|e| put_text(err, cap, e.as_bytes())).is_ok();
        cfg.password.fill(0);
        core::hint::black_box(&cfg.password);
        r
    }
}

/// The thread that installs for the wizard; it ends when all is done or with why it could not go on.
static WORKER: Worker = Worker(UnsafeCell::new(None));
struct Worker(UnsafeCell<Option<thread::Job<Result<(), String>>>>);
// SAFETY: accessed with the kernel lock held.
unsafe impl Sync for Worker {}
fn worker() -> &'static mut Option<thread::Job<Result<(), String>>> {
    // SAFETY: see the Sync impl; references are not kept.
    unsafe { &mut *WORKER.0.get() }
}
/// How far it is, in percent.
static PERCENT: AtomicU32 = AtomicU32::new(0);

fn work() -> Result<(), String> {
    while let Some((percent, what)) = step()? {
        PERCENT.store(percent as u32, Ordering::Relaxed);
        thread::note(what);
        thread::pause();
    }
    Ok(())
}

unsafe extern "C" fn be_step(_: *mut c_void, percent: *mut c_int, msg: *mut c_char, msg_cap: usize, err: *mut c_char, err_cap: usize) -> c_int {
    // SAFETY: the wizard's number and message buffers.
    unsafe {
        let w = worker().get_or_insert_with(|| {
            PERCENT.store(0, Ordering::Relaxed);
            thread::spawn("installer", Class::Normal, work)
        });
        let (result, what) = (w.take(), w.note());
        if result.is_some() {
            *worker() = None;
        }
        match result {
            None => {
                *percent = PERCENT.load(Ordering::Relaxed) as c_int;
                put_text(msg, msg_cap, what.as_bytes());
                0
            }
            Some(Ok(())) => {
                *percent = 100;
                1
            }
            Some(Err(e)) => {
                put_text(err, err_cap, e.as_bytes());
                -1
            }
        }
    }
}

pub(crate) fn reboot() {
    kernel::power::restart()
}
unsafe extern "C" fn be_reboot(_: *mut c_void) {
    reboot();
}

struct Backend(ShellInstBackend);
// SAFETY: never written; its `user` is null.
unsafe impl Sync for Backend {}
static BACKEND: Backend = Backend(ShellInstBackend { list_disks: Some(be_list), begin: Some(be_begin), step: Some(be_step), reboot: Some(be_reboot), user: null_mut() });
static SCREENS: services::Installer = services::Installer { wizard: addr_of!(BACKEND.0).cast(), recovery: addr_of!(recovery::BACKEND).cast() };

/// The disk for an unattended installation: the only one of exactly `installer.auto.bytes`, or by number, counting as the
/// wizard does. A size never guesses.
fn auto_disk() -> Result<Disk, &'static str> {
    if let Some(want) = conf::arg("installer.auto.bytes").and_then(|b| b.parse::<u64>().ok()) {
        let mut fit = choices().into_iter().filter(|d| d.sectors() * 512 == want && !conf::is_boot_media(&mut { *d }));
        return fit.next().filter(|_| fit.next().is_none()).ok_or("no unique non-media disk with the requested size");
    }
    let n = conf::arg("installer.auto").and_then(|n| n.parse::<usize>().ok()).unwrap_or(0);
    choices().get(n).copied().ok_or("there is no such disk")
}

/// `auto`: installs without questions, as the `installer.*` words of the command line say (tests and LoOS Switch).
fn main(args: &str) -> i32 {
    if args != "auto" || !conf::flag("installer") {
        kprintln!("install: only installation media can install");
        return 1;
    }
    let mut cfg = InstConfig { net_blocked: true, ..InstConfig::EMPTY };
    let word = |key: &str, or: &'static str| conf::arg(key).unwrap_or(or);
    let (user, host) = (word("installer.user", "tester"), word("installer.host", "loos-test"));
    for (to, from) in [(&mut cfg.username[..], user), (&mut cfg.display, user), (&mut cfg.hostname, host), (&mut cfg.password, word("installer.pass", "correct horse9"))] {
        // SAFETY: the configuration's own buffers.
        unsafe { put_text(to.as_mut_ptr().cast(), to.len(), from.as_bytes()) };
    }
    let mut r = auto_disk().and_then(|d| {
        cfg.disk = d.number();
        begin(&cfg)
    }).map_err(String::from).map(|()| Some((0, "")));
    let mut shown = "";
    while let Ok(Some((percent, what))) = r {
        if what != shown {
            kprintln!("install: {percent}% {what}");
            shown = what;
        }
        r = step();
    }
    match r {
        Ok(_) => 0,
        Err(e) => {
            kprintln!("install: failed: {e}");
            1
        }
    }
}

fn init() -> Result<(), String> {
    services::INSTALLER.set(Some(&SCREENS));
    Ok(())
}
fn exit() -> Result<(), String> {
    // SAFETY: single-threaded; no step is running.
    if worker().is_some() || unsafe { &*addr_of!(JOB) }.as_ref().is_some_and(|j| !matches!(j.phase, Phase::Done)) {
        return Err("an installation is in progress".into());
    }
    services::INSTALLER.set(None);
    // SAFETY: as above.
    unsafe { *addr_of_mut!(JOB) = None };
    Ok(())
}

kernel::module!(init, exit, main);
