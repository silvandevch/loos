//! OS updates. Trust comes from the signature alone: the list of a release's files must be signed by the release key (whose
//! private half never leaves the release machine), and fixes the size and SHA-256 of every file. The server and the
//! connection are not trusted.
//!
//! An update compares hashes: what is installed is hashed ([`Installed`]), the newest release's list is fetched
//! ([`MANIFEST`]), and only files that differ are downloaded ([`Release::compare`]). An older release is never installed;
//! one of the same version is when files differ from it, as a repair.
//!
//! The list, written by `server/release.py`:
//! ```text
//! loos-modules 1
//! version 0.2.0
//! notes <one line>
//! kernel <bytes> <sha256 hex> <path relative to the list>
//! bridge <sha256 hex>                         (the same kernel as systems up to 0.1.3 get it, see below)
//! loader <bytes> <sha256 hex> <path>          (optional)
//! file <bytes> <sha256 hex> <path on the root volume>    (every module, /system/files and /system/release)
//! sig <hex of the DER ECDSA-P256/SHA-256 signature over every byte above this line>
//! ```
//! A `file` is at `files/<sha256 hex>` on the server.
//!
//! **Systems up to 0.1.3** had everything in the kernel. They read `latest.txt`, a list in their format that names one file,
//! the kernel, and can only fetch and try that. So it names a *bridge* kernel (`boot/build-bridge.sh`): the release's kernel
//! with its modules and boot loader inside. On its one try it puts the modules on the root volume; once it has proved
//! itself, [`Esp::adopt`] makes the boot partition fit for modules. From then on the system is like any other.
//!
//! Installing (see `boot/uefi/main.c` for the loader's half): the new kernel is written as `KERNEL.NEW` and marked with
//! `TRY`. The loader deletes `TRY` and boots `KERNEL.NEW` once; [`Esp::commit`] makes it permanent once it has run. A
//! kernel that never gets that far is not tried again, so the next power-on is the old one.
//!
//! The kernel's modules change with it. The caller puts the new set on the root volume beside the installed one; the few
//! that the loader passes (`\LOOS\*.LKM`, needed to reach that volume) are staged here as `*.NEW`, and a commit keeps the
//! replaced ones as `*.OLD`. The loader passes all versions and the kernel takes its own, so kernel and modules match
//! whichever kernel starts, also after a power cut in the middle of a commit.
//!
//! A new boot loader goes along as `LOADER.NEW`. A loader that can (`loos.chain=1`) starts it for that one try, and it
//! replaces `\EFI\BOOT\BOOTX64.EFI` only if it got the new kernel running; an older loader cannot try it, so there it
//! is replaced once the new kernel has run.
#![cfg_attr(not(test), no_std)]
#![forbid(unsafe_code)]

extern crate alloc;

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use loos_fs::fat::Fat;
use loos_fs::BlockDev;
use loos_security::ecc::{ecdsa_verify, Curve};
use loos_security::hash::sha256;

/// Public half of the release key.
pub const RELEASE_KEY: &[u8; 65] = include_bytes!("../update-key.pub");
/// Where updates come from unless `updates.mirror` names another place.
pub const DEFAULT_URL: &str = "https://loos.farted.net/updates";
/// The same server by address, for when the domain does not deliver. Plain HTTP is enough: the signature is checked.
pub const FALLBACK_URL: &str = "http://92.5.150.102/updates";
/// The running version (`LOOS_VERSION` at build time overrides the workspace version).
pub const VERSION: &str = match option_env!("LOOS_VERSION") {
    Some(v) => v,
    None => env!("CARGO_PKG_VERSION"),
};
/// The list's name. (`latest.txt` is for systems up to 0.1.3.)
pub const MANIFEST: &str = "latest-modules.txt";
/// Largest list accepted.
pub const MAX_MANIFEST: usize = 256 << 10;
/// Largest file accepted.
pub const MAX_FILE: usize = 64 << 20;

const KERNEL: &str = "LOOS/KERNEL.ELF";
const NEW: &str = "LOOS/KERNEL.NEW";
const OLD: &str = "LOOS/KERNEL.OLD";
const TRY: &str = "LOOS/TRY";
const LOADER: &str = "EFI/BOOT/BOOTX64.EFI";
const LOADER_NEW: &str = "LOOS/LOADER.NEW";
const BOOT_CFG: &str = "LOOS/BOOT.CFG";
const CONFIG: &str = "LOOS/CONFIG.BIN";
/// A file being written, before it takes the place of the one it replaces.
const TEMPORARY: &str = "LOOS/WRITE.TMP";
/// `CONFIG.BIN`: the machine's half (accounts), then the shell's settings (`crates/kffi/src/conf.rs`).
const CONFIG_BYTES: usize = 4096;
/// A string every LoOS loader holds: another system's loader is never overwritten.
const LOADER_MARK: &[u8] = b"LoOS UEFI loader";

/// Why an update cannot be used or installed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    /// Not a manifest this version understands.
    Format,
    /// Not signed by the release key.
    Signature,
    /// The download does not match the manifest.
    Mismatch,
    /// No installed boot partition was found.
    NoEsp,
    /// The boot partition has no room.
    Space,
    /// Reading or writing the disk failed.
    Disk,
    /// The boot partition has a boot loader that is not LoOS's.
    Loader,
}

impl Error {
    /// A sentence for the Updates page.
    pub fn message(self) -> &'static str {
        match self {
            Error::Format => "The server's answer is not an update list.",
            Error::Signature => "REFUSED: the update is not signed by the LoOS release key.",
            Error::Mismatch => "REFUSED: the download does not match its signed checksum.",
            Error::NoEsp => "No installed boot partition was found.",
            Error::Space => "The boot partition is too full for the update.",
            Error::Disk => "The boot partition could not be written.",
            Error::Loader => "The boot partition has another system's boot loader. LoOS does not replace it.",
        }
    }
}

/// A file named by a verified manifest.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct File {
    /// Size in bytes.
    pub size: usize,
    /// SHA-256.
    pub sha256: [u8; 32],
    /// Location, relative to the manifest.
    pub path: String,
}

impl File {
    /// Whether `data` is exactly the file the signature covers.
    pub fn check(&self, data: &[u8]) -> Result<(), Error> {
        if data.len() == self.size && sha256(data) == self.sha256 {
            Ok(())
        } else {
            Err(Error::Mismatch)
        }
    }

    fn parse(line: &str) -> Option<File> {
        let mut f = line.split(' ');
        let size: usize = f.next()?.parse().ok()?;
        let sha256 = f.next().and_then(unhex)?.try_into().ok()?;
        let path = f.next()?;
        let inside = !path.starts_with('/') && !path.contains("..") && !path.contains(':');
        (size != 0 && size <= MAX_FILE && inside).then(|| File { size, sha256, path: path.into() })
    }
}

/// SHA-256 of a file.
pub type Hash = [u8; 32];

/// What is installed: the hash of every file a release can bring. Taken before the server is asked for anything.
#[derive(Default)]
pub struct Installed {
    pub kernel: Option<Hash>,
    pub loader: Option<Hash>,
    /// The modules on the boot partition, by name (`btrfs`).
    pub boot: Vec<(String, Hash)>,
    /// The files on the root volume, by path.
    pub files: Vec<(String, Hash)>,
}

impl Installed {
    fn file(&self, path: &str) -> Option<&Hash> {
        self.files.iter().find(|f| f.0 == path).map(|f| &f.1)
    }
}

/// How what is installed differs from a release.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Changes {
    pub kernel: bool,
    pub loader: bool,
    /// The files to download, as numbers in [`Release::files`].
    pub files: Vec<usize>,
    /// Modules that are right on the root volume, but not on the boot partition.
    pub boot: Vec<String>,
}

impl Changes {
    pub fn none(&self) -> bool {
        *self == Changes::default()
    }
}

/// A verified list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Release {
    /// Version it installs.
    pub version: String,
    /// The kernel.
    pub kernel: File,
    /// The hash of the same kernel with its modules inside, which came from a system without modules.
    pub bridge: Option<Hash>,
    /// The boot loader, if the release carries one.
    pub loader: Option<File>,
    /// The files on the root volume, by path. The last one is [`RELEASE_FILE`].
    pub files: Vec<(String, File)>,
    /// One-line release notes.
    pub notes: String,
}

/// Which release a volume has. Written last: a set of files without it is not complete.
pub const RELEASE_FILE: &str = "/system/release";

/// A release only brings files in the system's own folders, never in a user's.
fn is_system_path(path: &str) -> bool {
    let inside = ["/modules/", "/drivers/", "/system/files/"].iter().any(|d| path.strip_prefix(d).is_some_and(|f| !f.is_empty()));
    (inside || path == RELEASE_FILE) && path.split('/').skip(1).all(|p| !matches!(p, "" | "." | ".."))
}

impl Release {
    /// Whether this is newer than `current`; an older release is never installed.
    pub fn newer_than(&self, current: &str) -> bool {
        matches!((version(&self.version), version(current)), (Some(a), Some(b)) if a > b)
    }

    /// What of this release is not installed.
    pub fn compare(&self, now: &Installed) -> Changes {
        let files = (0..self.files.len()).filter(|&i| now.file(&self.files[i].0) != Some(&self.files[i].1.sha256)).collect();
        let boot = now.boot.iter().filter(|(name, hash)| {
            self.files.iter().any(|(path, f)| path.rsplit('/').next().and_then(|n| n.strip_suffix(".lkm")) == Some(name.as_str()) && f.sha256 != *hash)
        });
        Changes {
            kernel: now.kernel.is_none_or(|k| k != self.kernel.sha256 && Some(k) != self.bridge),
            // No loader of ours there: another system's is not replaced.
            loader: self.loader.as_ref().is_some_and(|f| now.loader.is_some_and(|l| l != f.sha256)),
            boot: boot.map(|(n, _)| n.clone()).collect(),
            files,
        }
    }

    /// How many bytes [`Changes`] take to download.
    pub fn bytes(&self, c: &Changes) -> usize {
        let loader = self.loader.as_ref().filter(|_| c.loader).map_or(0, |f| f.size);
        loader + if c.kernel { self.kernel.size } else { 0 } + c.files.iter().map(|&i| self.files[i].1.size).sum::<usize>()
    }
}

fn version(v: &str) -> Option<[u32; 3]> {
    let mut out = [0; 3];
    let mut parts = v.split('.');
    for o in &mut out {
        *o = parts.next()?.parse().ok()?;
    }
    parts.next().is_none().then_some(out)
}

fn unhex(s: &str) -> Option<Vec<u8>> {
    if s.len() % 2 != 0 || !s.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).ok()).collect()
}

/// Verifies the signature of `manifest` with `key`, then parses it. Nothing unsigned is looked at.
pub fn open(manifest: &[u8], key: &[u8]) -> Result<Release, Error> {
    let text = core::str::from_utf8(manifest).map_err(|_| Error::Format)?;
    let at = text.rfind("\nsig ").ok_or(Error::Format)? + 1;
    let (body, sig) = text.split_at(at);
    let sig = unhex(sig[4..].trim_end()).ok_or(Error::Signature)?;
    ecdsa_verify(Curve::P256, key, &sha256(body.as_bytes()), &sig).map_err(|_| Error::Signature)?;

    let mut lines = body.lines();
    if lines.next() != Some("loos-modules 1") {
        return Err(Error::Format);
    }
    let (mut ver, mut kernel, mut bridge, mut loader, mut files, mut notes) = (None, None, None, None, Vec::new(), "");
    for line in lines {
        match line.split_once(' ') {
            Some(("version", v)) => ver = Some(v),
            Some(("kernel", v)) => kernel = Some(File::parse(v).ok_or(Error::Format)?),
            Some(("bridge", v)) => bridge = Some(unhex(v).and_then(|h| h.try_into().ok()).ok_or(Error::Format)?),
            Some(("loader", v)) => loader = Some(File::parse(v).ok_or(Error::Format)?),
            Some(("file", v)) => files.push(volume_file(v).ok_or(Error::Format)?),
            Some(("notes", v)) => notes = v,
            _ => {}
        }
    }
    let (ver, kernel) = (ver.ok_or(Error::Format)?, kernel.ok_or(Error::Format)?);
    version(ver).ok_or(Error::Format)?;
    if files.last().is_none_or(|f: &(String, File)| f.0 != RELEASE_FILE) {
        return Err(Error::Format);
    }
    Ok(Release { version: ver.into(), kernel, bridge, loader, files, notes: notes.into() })
}

/// `<bytes> <sha256 hex> <path on the volume>`; the path may have spaces.
fn volume_file(line: &str) -> Option<(String, File)> {
    let mut f = line.splitn(3, ' ');
    let (size, hash, path) = (f.next()?, f.next()?, f.next()?);
    let file = File::parse(&format!("{size} {hash} files/{}", hash.to_ascii_lowercase()))?;
    is_system_path(path).then(|| (path.into(), file))
}

/// The byte offset of the GPT partition whose unique GUID is `guid` (text, as in `loos.espguid=`), on a disk of
/// 512-byte sectors.
pub fn find_partition(dev: &mut impl BlockDev, guid: &str) -> Option<u64> {
    let raw = unhex(&guid.replace('-', ""))?;
    let raw: [u8; 16] = raw.try_into().ok()?;
    let order = [3, 2, 1, 0, 5, 4, 7, 6, 8, 9, 10, 11, 12, 13, 14, 15];
    let want: [u8; 16] = core::array::from_fn(|i| raw[order[i]]);
    let mut head = [0u8; 512];
    dev.read_at(512, &mut head).ok()?;
    if &head[..8] != b"EFI PART" {
        return None;
    }
    let le32 = |b: &[u8], o: usize| u32::from_le_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]]);
    let le64 = |b: &[u8], o: usize| u64::from(le32(b, o)) | u64::from(le32(b, o + 4)) << 32;
    let (table, n, size) = (le64(&head, 72), le32(&head, 80), le32(&head, 84));
    if size != 128 || n > 128 {
        return None;
    }
    let mut entries = [0u8; 128 * 128];
    dev.read_at(table.checked_mul(512)?, &mut entries).ok()?;
    let e = entries.chunks_exact(128).take(n as usize).find(|e| e[16..32] == want)?;
    le64(e, 32).checked_mul(512)
}

/// Whether `loader` is one of LoOS's: another system's is never overwritten.
fn is_ours(loader: &[u8]) -> bool {
    loader.windows(LOADER_MARK.len()).any(|w| w == LOADER_MARK)
}

/// A module the loader passes: its name (`btrfs`) and file.
pub type BootModule = (String, Vec<u8>);

/// What a boot partition holds, for the recovery screen.
pub struct Health {
    pub loader: bool,
    pub kernel: bool,
    pub previous: bool,
    pub boot_cfg: bool,
    pub config: bool,
    pub pending: bool,
}

/// The installed system's boot partition.
pub struct Esp<D: BlockDev>(Fat<D>);

impl<D: BlockDev> Esp<D> {
    /// Mounts the FAT volume at byte `base`; it must hold a LoOS kernel.
    pub fn mount(dev: D, base: u64) -> Result<Self, Error> {
        let mut fat = Fat::mount(dev, base).map_err(|_| Error::NoEsp)?;
        fat.set_ordered(true);
        // A commit interrupted between its two renames leaves only KERNEL.OLD (which the loader boots).
        if fat.stat(KERNEL).is_err() && fat.stat(OLD).is_err() {
            return Err(Error::NoEsp);
        }
        Ok(Esp(fat))
    }

    /// Mounts a boot partition to repair it: nothing on it needs to be there.
    pub fn open(dev: D, base: u64) -> Result<Self, Error> {
        let mut fat = Fat::mount(dev, base).map_err(|_| Error::NoEsp)?;
        fat.set_ordered(true);
        for dir in ["LOOS", "EFI", "EFI/BOOT"] {
            if fat.stat(dir).is_err() {
                fat.mkdir(dir).map_err(|_| Error::Disk)?;
            }
        }
        fat.sync().map_err(|_| Error::Disk)?;
        Ok(Esp(fat))
    }

    fn starts(&mut self, path: &str, magic: &[u8]) -> bool {
        let mut head = [0; 4];
        self.0.read_file(path, 0, &mut head[..magic.len()]).is_ok_and(|n| n == magic.len()) && &head[..magic.len()] == magic
    }

    pub fn health(&mut self) -> Health {
        Health {
            loader: self.starts(LOADER, b"MZ"),
            kernel: self.starts(KERNEL, b"\x7fELF"),
            previous: self.starts(OLD, b"\x7fELF"),
            boot_cfg: self.starts(BOOT_CFG, b"kern"),
            config: self.starts(CONFIG, b"LOOS"),
            pending: self.0.stat(NEW).is_ok() || self.0.stat(LOADER_NEW).is_ok(),
        }
    }

    /// Makes `kernel` the installed one at once, dropping any pending update. A sound kernel there now is kept as the
    /// previous one.
    pub fn install_kernel(&mut self, kernel: &[u8], modules: &[BootModule]) -> Result<(), Error> {
        if !self.starts(KERNEL, b"\x7fELF") {
            self.remove(KERNEL)?;
        }
        self.stage(kernel, None, modules)?;
        self.commit(false)
    }

    pub fn previous_kernel(&mut self) -> Result<Vec<u8>, Error> {
        if !self.starts(OLD, b"\x7fELF") {
            return Err(Error::Disk);
        }
        self.0.read_all(OLD).map_err(|_| Error::Disk)
    }

    /// Replaces the boot loader, whatever is there.
    pub fn install_loader(&mut self, loader: &[u8]) -> Result<(), Error> {
        self.remove(LOADER_NEW)?;
        self.exchange(LOADER, loader)
    }

    /// Makes a boot partition from before kernel modules (up to 0.1.3) fit for a kernel that needs them: the modules that
    /// the loader passes, a loader that can, and their lines in `BOOT.CFG`. Every step leaves a partition that starts, and
    /// what is there already is not written again, so it can be cut short and repeated. `installed` says that the modules
    /// belong to the installed kernel; else they are for one that follows, and only fill gaps. True if it changed something.
    pub fn adopt(&mut self, loader: &[u8], modules: &[BootModule], installed: bool) -> Result<bool, Error> {
        let mut changed = false;
        let old = self.0.read_all(LOADER).map_err(|_| Error::Disk)?;
        if !is_ours(&old) {
            return Err(Error::Loader);
        }
        for (name, data) in modules {
            let path = format!("LOOS/{}.LKM", name.to_ascii_uppercase());
            if self.0.stat(&path).is_err() || installed && self.0.read_all(&path).ok().as_ref() != Some(data) {
                self.exchange(&path, data)?;
                changed = true;
            }
        }
        let cfg = self.0.read_all(BOOT_CFG).map_err(|_| Error::Disk)?;
        let text = core::str::from_utf8(&cfg).map_err(|_| Error::Disk)?;
        let missing = |n: &str| !text.lines().any(|l| l.strip_prefix("module=").and_then(|l| l.split(':').next()) == Some(&format!("{n}.lkm")));
        let mut new = String::from(text.trim_end());
        for (name, _) in modules.iter().filter(|(n, _)| missing(n)) {
            new += &format!("\nmodule={name}.lkm:\\LOOS\\{}.LKM", name.to_ascii_uppercase());
        }
        if new.len() != text.trim_end().len() {
            // Only a system that never had modules gets another loader here; after that, updates try one first.
            if old != loader {
                self.exchange(LOADER, loader)?;
            }
            self.exchange(BOOT_CFG, (new + "\n").as_bytes())?;
            changed = true;
        }
        Ok(changed)
    }

    /// Hashes the installed kernel, loader and modules.
    pub fn hash(&mut self, into: &mut Installed) -> Result<(), Error> {
        into.kernel = self.0.read_all(KERNEL).ok().map(|d| sha256(&d));
        into.loader = self.0.read_all(LOADER).ok().filter(|l| is_ours(l)).map(|d| sha256(&d));
        for n in self.with_extension(".LKM")? {
            let data = self.0.read_all(&format!("LOOS/{n}.LKM")).map_err(|_| Error::Disk)?;
            into.boot.push((n.to_ascii_lowercase(), sha256(&data)));
        }
        Ok(())
    }

    /// The installed kernel.
    pub fn kernel(&mut self) -> Result<Vec<u8>, Error> {
        self.0.read_all(KERNEL).map_err(|_| Error::Disk)
    }

    /// Writes a file so that at every point either the old or the new one is there.
    fn exchange(&mut self, path: &str, data: &[u8]) -> Result<(), Error> {
        self.remove(TEMPORARY)?;
        self.put(TEMPORARY, data)?;
        let there = self.0.stat(path).is_ok();
        if there { self.0.replace(TEMPORARY, path) } else { self.0.rename(TEMPORARY, path) }.map_err(|_| Error::Disk)?;
        self.0.sync().map_err(|_| Error::Disk)
    }

    /// Empties the settings half of `CONFIG.BIN`, in place; accounts are in the other half.
    pub fn reset_settings(&mut self) -> Result<(), Error> {
        if self.0.stat(CONFIG).map_err(|_| Error::Disk)?.size as usize != CONFIG_BYTES {
            return Err(Error::Disk);
        }
        self.0.write_at(CONFIG, CONFIG_BYTES as u64 / 2, &[0; CONFIG_BYTES / 2]).map_err(|_| Error::Disk)?;
        self.0.sync().map_err(|_| Error::Disk)
    }

    pub fn write_boot_cfg(&mut self, text: &[u8]) -> Result<(), Error> {
        // The loader stops at a module that is not there, and one from before modules has none.
        let text = core::str::from_utf8(text).map_err(|_| Error::Format)?;
        let mut cfg = String::new();
        for line in text.lines() {
            let file = line.strip_prefix("module=").and_then(|l| l.split_once(".lkm:")).map(|(_, path)| path.trim_start_matches('\\').replace('\\', "/"));
            if file.is_none_or(|f| self.0.stat(&f).is_ok()) {
                cfg += line;
                cfg.push('\n');
            }
        }
        self.exchange(BOOT_CFG, cfg.as_bytes())
    }

    fn remove(&mut self, path: &str) -> Result<(), Error> {
        if self.0.stat(path).is_ok() {
            self.0.remove(path).map_err(|_| Error::Disk)?;
        }
        Ok(())
    }

    fn put(&mut self, path: &str, data: &[u8]) -> Result<(), Error> {
        if (data.len() as u64).saturating_add(1 << 20) > self.0.free_bytes() {
            return Err(Error::Space);
        }
        self.0.write_file(path, data).map_err(|_| Error::Disk)?;
        self.0.sync().map_err(|_| Error::Disk)?;
        if self.0.read_all(path).map_err(|_| Error::Disk)? != data {
            return Err(Error::Disk);
        }
        Ok(())
    }

    /// Files in `\LOOS` with this extension, without it.
    fn with_extension(&mut self, ext: &str) -> Result<Vec<String>, Error> {
        let names = self.0.read_dir("LOOS").map_err(|_| Error::Disk)?;
        Ok(names.into_iter().filter_map(|e| Some(e.name.to_ascii_uppercase().strip_suffix(ext)?.into())).filter(|n: &String| n != "KERNEL" && n != "LOADER").collect())
    }
    fn remove_modules(&mut self, ext: &str) -> Result<(), Error> {
        self.with_extension(ext)?.iter().try_for_each(|n| self.remove(&format!("LOOS/{n}{ext}")))
    }

    /// Makes staged modules the installed ones. Without `KERNEL.NEW` they belong to the installed kernel: a commit was cut
    /// short after it (they are always removed before `KERNEL.NEW` is).
    fn settle_modules(&mut self) -> Result<(), Error> {
        for n in self.with_extension(".NEW")? {
            let [new, now, old] = ["NEW", "LKM", "OLD"].map(|e| format!("LOOS/{n}.{e}"));
            if self.0.stat(&now).is_ok() {
                self.remove(&old)?;
                self.0.rename(&now, &old).map_err(|_| Error::Disk)?;
            }
            self.0.rename(&new, &now).map_err(|_| Error::Disk)?;
        }
        Ok(())
    }

    /// The modules the loader passes with the previous kernel, for going back to it.
    pub fn previous_modules(&mut self) -> Result<Vec<BootModule>, Error> {
        let names = self.with_extension(".OLD")?;
        names.into_iter().map(|n| Ok((n.to_ascii_lowercase(), self.0.read_all(&format!("LOOS/{n}.OLD")).map_err(|_| Error::Disk)?))).collect()
    }

    /// Puts a checked kernel (and loader) and its boot modules next to the running ones and asks the loader to try them
    /// at the next start.
    pub fn stage(&mut self, kernel: &[u8], loader: Option<&[u8]>, modules: &[BootModule]) -> Result<(), Error> {
        self.remove(TRY)?;
        if self.0.stat(NEW).is_err() {
            self.settle_modules()?;
        }
        self.remove_modules(".NEW")?;
        self.remove(NEW)?;
        self.remove(LOADER_NEW)?;
        // KERNEL.OLD is only spare once KERNEL.ELF is there to boot.
        if self.0.stat(KERNEL).is_ok() {
            self.remove(OLD)?;
        }
        self.0.sync().map_err(|_| Error::Disk)?;
        self.put(NEW, kernel)?;
        if let Some(loader) = loader {
            self.put(LOADER_NEW, loader)?;
        }
        for (name, data) in modules {
            self.put(&format!("LOOS/{}.NEW", name.to_ascii_uppercase()), data)?;
        }
        self.0.write_file(TRY, b"1\n").map_err(|_| Error::Disk)?;
        self.0.sync().map_err(|_| Error::Disk)
    }

    /// The kernel being tried has run: make it the installed one. `KERNEL.OLD` keeps the previous version, and the
    /// loader boots that if power fails between the two renames. `loader` says whether a staged loader goes in too
    /// (it booted this kernel, or the installed one cannot try it).
    pub fn commit(&mut self, loader: bool) -> Result<(), Error> {
        if self.0.stat(NEW).is_err() {
            return self.settle_modules().and_then(|()| self.0.sync().map_err(|_| Error::Disk));
        }
        if self.0.stat(KERNEL).is_ok() {
            self.remove(OLD)?;
            self.0.rename(KERNEL, OLD).map_err(|_| Error::Disk)?;
        }
        self.0.rename(NEW, KERNEL).map_err(|_| Error::Disk)?;
        self.settle_modules()?;
        self.remove(TRY)?;
        self.0.sync().map_err(|_| Error::Disk)?;
        if loader && self.0.stat(LOADER_NEW).is_ok() {
            self.0.replace(LOADER_NEW, LOADER).map_err(|_| Error::Disk)?;
        }
        self.remove(LOADER_NEW)?;
        self.0.sync().map_err(|_| Error::Disk)
    }

    /// On a normal start: if a staged kernel was tried and never committed, removes it and returns true.
    pub fn discard_failed(&mut self) -> bool {
        // TRY still present means the loader has not tried it yet.
        if self.0.stat(TRY).is_ok() || self.0.stat(NEW).is_err() || self.0.stat(KERNEL).is_err() {
            return false;
        }
        self.remove_modules(".NEW").is_ok() && self.remove(NEW).is_ok() && self.remove(LOADER_NEW).is_ok() && self.0.sync().is_ok()
    }

    /// Whether a kernel is waiting for a restart.
    pub fn staged(&mut self) -> bool {
        self.0.stat(TRY).is_ok() && self.0.stat(NEW).is_ok()
    }
}

#[cfg(test)]
mod tests;
