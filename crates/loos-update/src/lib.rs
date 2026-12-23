//! OS updates. Trust comes from the signature alone: the manifest must be signed by the release key (whose private half
//! never leaves the release machine), must name a newer version, and fixes the size and SHA-256 of the kernel. The
//! server and the connection are not trusted.
//!
//! Manifest ("latest.txt"), written by `server/release.py`:
//! ```text
//! loos-update 1
//! version 0.2.0
//! kernel <bytes> <sha256 hex> <path relative to the manifest>
//! notes <one line>
//! sig <hex of the DER ECDSA-P256/SHA-256 signature over every byte above this line>
//! ```
//! Installing (see `boot/uefi/main.c` for the loader's half): the new kernel is written as `KERNEL.NEW` and marked with
//! `TRY`. The loader deletes `TRY` and boots `KERNEL.NEW` once; [`Esp::commit`] makes it permanent once it has run. A
//! kernel that never gets that far is not tried again, so the next power-on is the old one.
#![cfg_attr(not(test), no_std)]
#![forbid(unsafe_code)]

extern crate alloc;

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
/// The running version (`LOOS_VERSION` at build time overrides the workspace version).
pub const VERSION: &str = match option_env!("LOOS_VERSION") {
    Some(v) => v,
    None => env!("CARGO_PKG_VERSION"),
};
/// Largest kernel accepted.
pub const MAX_KERNEL: usize = 64 << 20;

const KERNEL: &str = "LOOS/KERNEL.ELF";
const NEW: &str = "LOOS/KERNEL.NEW";
const OLD: &str = "LOOS/KERNEL.OLD";
const TRY: &str = "LOOS/TRY";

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
        }
    }
}

/// A verified manifest.
#[derive(Debug, PartialEq, Eq)]
pub struct Release {
    /// Version it installs.
    pub version: String,
    /// Kernel size in bytes.
    pub size: usize,
    /// Kernel SHA-256.
    pub sha256: [u8; 32],
    /// Kernel location, relative to the manifest.
    pub path: String,
    /// One-line release notes.
    pub notes: String,
}

impl Release {
    /// Whether this is newer than `current`; older and equal releases are never installed.
    pub fn newer_than(&self, current: &str) -> bool {
        matches!((version(&self.version), version(current)), (Some(a), Some(b)) if a > b)
    }

    /// Whether `kernel` is exactly the file the signature covers.
    pub fn check(&self, kernel: &[u8]) -> Result<(), Error> {
        if kernel.len() == self.size && sha256(kernel) == self.sha256 {
            Ok(())
        } else {
            Err(Error::Mismatch)
        }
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
    if lines.next() != Some("loos-update 1") {
        return Err(Error::Format);
    }
    let (mut ver, mut kernel, mut notes) = (None, None, "");
    for line in lines {
        match line.split_once(' ') {
            Some(("version", v)) => ver = Some(v),
            Some(("kernel", v)) => kernel = Some(v),
            Some(("notes", v)) => notes = v,
            _ => {}
        }
    }
    let (ver, kernel) = (ver.ok_or(Error::Format)?, kernel.ok_or(Error::Format)?);
    version(ver).ok_or(Error::Format)?;
    let mut f = kernel.split(' ');
    let size: usize = f.next().and_then(|s| s.parse().ok()).ok_or(Error::Format)?;
    let hash = f.next().and_then(unhex).and_then(|h| h.try_into().ok()).ok_or(Error::Format)?;
    let path = f.next().ok_or(Error::Format)?;
    if size == 0 || size > MAX_KERNEL || path.starts_with('/') || path.contains("..") || path.contains(':') {
        return Err(Error::Format);
    }
    Ok(Release { version: ver.into(), size, sha256: hash, path: path.into(), notes: notes.into() })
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

/// The installed system's boot partition.
pub struct Esp<D: BlockDev>(Fat<D>);

impl<D: BlockDev> Esp<D> {
    /// Mounts the FAT volume at byte `base`; it must hold a LoOS kernel.
    pub fn mount(dev: D, base: u64) -> Result<Self, Error> {
        let mut fat = Fat::mount(dev, base).map_err(|_| Error::NoEsp)?;
        // A commit interrupted between its two renames leaves only KERNEL.OLD (which the loader boots).
        if fat.stat(KERNEL).is_err() && fat.stat(OLD).is_err() {
            return Err(Error::NoEsp);
        }
        Ok(Esp(fat))
    }

    fn remove(&mut self, path: &str) -> Result<(), Error> {
        if self.0.stat(path).is_ok() {
            self.0.remove(path).map_err(|_| Error::Disk)?;
        }
        Ok(())
    }

    /// Puts a checked kernel next to the running one and asks the loader to try it at the next start.
    pub fn stage(&mut self, kernel: &[u8]) -> Result<(), Error> {
        self.remove(TRY)?;
        self.remove(NEW)?;
        // KERNEL.OLD is only spare once KERNEL.ELF is there to boot.
        if self.0.stat(KERNEL).is_ok() {
            self.remove(OLD)?;
        }
        self.0.sync().map_err(|_| Error::Disk)?;
        if (kernel.len() as u64).saturating_add(1 << 20) > self.0.free_bytes() {
            return Err(Error::Space);
        }
        self.0.write_file(NEW, kernel).map_err(|_| Error::Disk)?;
        self.0.sync().map_err(|_| Error::Disk)?;
        if self.0.read_all(NEW).map_err(|_| Error::Disk)? != kernel {
            return Err(Error::Disk);
        }
        self.0.write_file(TRY, b"1\n").map_err(|_| Error::Disk)?;
        self.0.sync().map_err(|_| Error::Disk)
    }

    /// The kernel being tried has run: make it the installed one. `KERNEL.OLD` keeps the previous version, and the
    /// loader boots that if power fails between the two renames.
    pub fn commit(&mut self) -> Result<(), Error> {
        if self.0.stat(NEW).is_err() {
            return Ok(());
        }
        if self.0.stat(KERNEL).is_ok() {
            self.remove(OLD)?;
            self.0.rename(KERNEL, OLD).map_err(|_| Error::Disk)?;
        }
        self.0.rename(NEW, KERNEL).map_err(|_| Error::Disk)?;
        self.remove(TRY)?;
        self.0.sync().map_err(|_| Error::Disk)
    }

    /// On a normal start: if a staged kernel was tried and never committed, removes it and returns true.
    pub fn discard_failed(&mut self) -> bool {
        // TRY still present means the loader has not tried it yet.
        if self.0.stat(TRY).is_ok() || self.0.stat(NEW).is_err() || self.0.stat(KERNEL).is_err() {
            return false;
        }
        self.remove(NEW).is_ok() && self.0.sync().is_ok()
    }

    /// Whether a kernel is waiting for a restart.
    pub fn staged(&mut self) -> bool {
        self.0.stat(TRY).is_ok() && self.0.stat(NEW).is_ok()
    }
}

#[cfg(test)]
mod tests;
