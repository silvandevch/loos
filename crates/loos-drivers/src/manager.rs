//! The driver manager: the user-friendly face of the compatibility layer.
//!
//! If [`crate::compat`] is the matching rules, this is Windows Update meets
//! Linux' "Additional Drivers" dialog, minus the dialogs:
//!
//! ```text
//! let mut mgr = Manager::with_builtins("https://drivers.loos.os");
//! let reports = mgr.scan_devices(&devices);   // what works, what needs what
//! let report  = mgr.fix_all(&devices, &mut transport, &policy, &mut probe);
//! // fix_all downloads the real drivers, verifies them, self-tests them,
//! // and only then swaps them in — rolling back automatically on failure.
//! ```
//!
//! # The guarantees
//!
//! * **Never black-screen the user.** The generic driver stays active until
//!   a downloaded driver has been fetched, verified (size + SHA-256) *and*
//!   passed the caller's probe (display present test, audio pump test,
//!   NIC loopback test — see [`crate::generic`]). A failed probe rolls
//!   back to the driver that was working a second ago.
//! * **One failure never blocks the rest.** `fix_all` continues past a
//!   broken download and reports it in plain English.
//! * **Nothing talks to the network by itself.** Downloads go through a
//!   caller-supplied [`Transport`] (the shell's HTTPS stack on LoOS, a
//!   fixture in tests), HTTPS-only by default, size-capped. Every step is
//!   appended to a plain-English log a UI can show verbatim.
//! * **Rollback is one call.** [`Manager::rollback`] returns a device to
//!   the driver it had before the last install.

use crate::compat::{best_match, builtin_catalog, vendor_catalog, DriverInfo};
#[cfg(test)]
use crate::compat::Tier;
use crate::Device;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

/// Where downloaded driver bytes come from. The manager itself does no
/// I/O (same pattern as `loos-pkgd`): the OS shell supplies HTTPS.
pub trait Transport {
    /// Fetch the whole payload at `url`.
    fn fetch(&mut self, url: &str) -> Result<Vec<u8>, Error>;
}

/// Loads a verified driver payload into the running kernel.
///
/// The manager calls [`load`](Self::load) only after the download passed the
/// URL/size/SHA-256 policy checks. If the caller's probe then rejects the
/// driver, the manager calls [`unload`](Self::unload) before keeping the
/// previous driver active.
pub trait DriverLoader {
    /// Load `bytes` for `dev` and make the driver active in the kernel.
    fn load(&mut self, dev: &Device, info: &DriverInfo, bytes: &[u8]) -> Result<(), Error>;
    /// Undo a previous [`load`](Self::load) for `dev` (best effort cleanup).
    fn unload(&mut self, dev: &Device, id: &str) -> Result<(), Error> {
        let _ = (dev, id);
        Ok(())
    }
}

/// Loader used by the metadata-only convenience methods (tests/UI previews):
/// verifies everything and tracks the binding without touching kernel memory.
#[derive(Debug, Default)]
pub struct NoopLoader;

impl DriverLoader for NoopLoader {
    fn load(&mut self, _dev: &Device, _info: &DriverInfo, _bytes: &[u8]) -> Result<(), Error> {
        Ok(())
    }
}

/// Download/install policy. Defaults are the safe ones.
#[derive(Debug, Clone)]
pub struct Policy {
    /// Refuse payloads whose manifest has no SHA-256 (default: refuse —
    /// a driver with no published hash is unverifiable by definition).
    pub allow_unverified: bool,
    /// Hard cap on one download, in bytes. Default 512 MiB.
    pub max_download_bytes: u64,
    /// Only accept `https://` download URLs. Default true.
    pub require_https: bool,
    /// Refuse downloaded kernel-driver payloads (`.sys`, `.ko`, native ELF)
    /// unless their LOOSSIG1 signature verifies against the pinned LoOS root.
    /// Default true.
    pub require_signature: bool,
}

impl Default for Policy {
    fn default() -> Self {
        Policy { allow_unverified: false, max_download_bytes: 512 * 1024 * 1024, require_https: true, require_signature: true }
    }
}

/// Why a download/install did not (or must not) happen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    /// The transport could not fetch the URL.
    Transport,
    /// The URL violates policy (e.g. not HTTPS when HTTPS is required).
    Policy(String),
    /// Payload larger than the policy cap.
    TooLarge(u64),
    /// Payload size differs from the manifest.
    Size { expected: u64, got: u64 },
    /// SHA-256 differs from the manifest.
    Hash { expected: String, got: String },
    /// Manifest published no hash and policy forbids unverified installs.
    Unverified(String),
    /// The driver's self-test/probe failed; previous driver kept.
    ProbeFailed(String),
    /// No downloaded driver would improve this device.
    NoUpgrade(String),
    /// Unknown driver id.
    NotFound(String),
    /// The verified payload could not be loaded into the kernel.
    Load(String),
}

impl core::fmt::Display for Error {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Error::Transport => write!(f, "download failed"),
            Error::Policy(why) => write!(f, "blocked by policy: {why}"),
            Error::TooLarge(n) => write!(f, "download is {n} bytes, over the limit"),
            Error::Size { expected, got } => write!(f, "corrupt download: expected {expected} bytes, got {got}"),
            Error::Hash { expected, got } => write!(f, "corrupt download: checksum mismatch (expected {expected}, got {got})"),
            Error::Unverified(id) => write!(f, "driver {id} has no published checksum"),
            Error::ProbeFailed(id) => write!(f, "driver {id} failed its self-test"),
            Error::NoUpgrade(what) => write!(f, "no better driver available for {what}"),
            Error::NotFound(id) => write!(f, "unknown driver {id}"),
            Error::Load(why) => write!(f, "loading the driver failed: {why}"),
        }
    }
}

/// How a device is doing right now, in the words of the status column.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    /// A real (vendor/builtin/downloaded) driver is running it.
    Working,
    /// The generic driver is running it: usable, but a real one exists
    /// (or might, for this class) and would be better.
    GenericActive,
    /// Nothing drives this device yet.
    NoDriver,
}

/// One row of the "Devices & drivers" screen: everything a UI needs to
/// render a line and a button, already in plain English.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceReport {
    /// The device this row is about.
    pub device: Device,
    /// Working / generic / no driver.
    pub status: Status,
    /// The driver active now (clone of the catalog entry), if any.
    pub active: Option<DriverInfo>,
    /// A downloadable driver that would be better than the active one —
    /// the offer behind the row's button. `None` when already best.
    pub upgrade: Option<DriverInfo>,
    /// e.g. "Display — LoOS Basic Display Driver"
    pub headline: String,
    /// One or two plain sentences: what is happening and what to do.
    pub detail: String,
}

impl DeviceReport {
    /// Button label for the action this row offers, if any:
    /// "Download AMD Radeon (amdgpu + Mesa RADV) · 48 MB".
    pub fn action_label(&self) -> Option<String> {
        self.upgrade.as_ref().map(|u| {
            let size = if u.size_bytes > 0 { format!(" · {}", format_size(u.size_bytes)) } else { String::new() };
            format!("Download {}{}", u.name, size)
        })
    }

    /// Short status word for a badge column: "Working", "Basic driver",
    /// "Needs driver".
    pub const fn status_label(&self) -> &'static str {
        match self.status {
            Status::Working => "Working",
            Status::GenericActive => "Basic driver",
            Status::NoDriver => "Needs driver",
        }
    }
}

/// Outcome of a `fix_all` run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FixReport {
    /// Plain-English lines, in order — safe to print in a dialog verbatim.
    pub lines: Vec<String>,
    /// Driver ids installed during the run.
    pub installed: Vec<String>,
    /// True when any installed driver asked for a reboot to take over.
    pub reboot_needed: bool,
    /// Fresh device reports after the run.
    pub reports: Vec<DeviceReport>,
}

/// Stable key for one physical device (location when known, else its most
/// specific hardware ID).
pub fn device_key(dev: &Device) -> String {
    if !dev.location.is_empty() {
        format!("{}|{}", dev.location, dev.id.hardware_ids().first().cloned().unwrap_or_default())
    } else {
        dev.id.hardware_ids().first().cloned().unwrap_or_else(|| dev.friendly_name())
    }
}

/// "48 MB", "812 KB", "1.5 GB" — sizes the way a person reads them.
pub fn format_size(bytes: u64) -> String {
    const KB: u64 = 1024;
    const MB: u64 = 1024 * KB;
    const GB: u64 = 1024 * MB;
    if bytes >= GB {
        format!("{:.1} GB", bytes as f64 / GB as f64)
    } else if bytes >= MB {
        format!("{:.0} MB", bytes as f64 / MB as f64)
    } else if bytes >= KB {
        format!("{:.0} KB", bytes as f64 / KB as f64)
    } else {
        format!("{bytes} B")
    }
}

/// The driver manager: catalog + installed set + bindings + the log.
#[derive(Debug, Clone)]
pub struct Manager {
    catalog: Vec<DriverInfo>,
    installed: Vec<String>,
    /// device_key -> driver id the user/kernel pinned (rollback target).
    pinned: Vec<(String, String)>,
    /// device_key -> driver id before the last install (rollback source).
    previous: Vec<(String, String)>,
    reboot_pending: Vec<String>,
    log: Vec<String>,
}

impl Manager {
    /// A manager over an explicit catalog (tests, custom mirrors).
    pub fn new(catalog: Vec<DriverInfo>) -> Self {
        Manager { catalog, installed: Vec::new(), pinned: Vec::new(), previous: Vec::new(), reboot_pending: Vec::new(), log: Vec::new() }
    }

    /// Catalog = the shipped inbox drivers + the downloadable vendor
    /// drivers from `mirror` (the user's configured HTTPS mirror).
    pub fn with_builtins(mirror: &str) -> Self {
        let mut catalog = builtin_catalog();
        catalog.extend(vendor_catalog(mirror));
        Manager::new(catalog)
    }

    /// Add one driver (e.g. parsed from a `.loosdrv` file on a USB stick).
    /// An entry with the same id replaces the old one.
    pub fn add_catalog(&mut self, info: DriverInfo) {
        self.catalog.retain(|d| d.id != info.id);
        self.catalog.push(info);
    }

    /// The whole catalog (shipped + downloadable).
    pub fn catalog(&self) -> &[DriverInfo] {
        &self.catalog
    }

    /// Plain-English log lines accumulated so far.
    pub fn log_lines(&self) -> &[String] {
        &self.log
    }

    fn say(&mut self, line: String) {
        self.log.push(line);
    }

    fn is_available(&self, d: &DriverInfo) -> bool {
        d.kind.is_installed() || self.installed.iter().any(|id| id == &d.id)
    }

    /// What one device is running and what it could run better:
    /// best *available* driver vs. best *overall* driver.
    fn report_for(&self, dev: &Device) -> DeviceReport {
        let key = device_key(dev);
        let available: Vec<DriverInfo> = self.catalog.iter().filter(|d| self.is_available(d)).cloned().collect();
        let mut active = best_match(&dev.id, &available).cloned();
        if let Some(pinned_id) = self.pinned.iter().find(|(k, _)| *k == key).map(|(_, v)| v.clone()) {
            if let Some(p) = self.catalog.iter().find(|d| d.id == pinned_id && self.is_available(d)) {
                active = Some(p.clone());
            }
        }
        let best_overall = best_match(&dev.id, &self.catalog).cloned();
        let upgrade = match (&active, &best_overall) {
            (Some(a), Some(b)) if b.needs_download() && (b.id != a.id) => Some(b.clone()),
            (None, Some(b)) if b.needs_download() => Some(b.clone()),
            _ => None,
        };
        let name = dev.friendly_name();
        let class = dev.id.class.label();
        let (status, headline, detail) = match (&active, &upgrade) {
            (Some(a), Some(u)) if a.is_generic => (
                Status::GenericActive,
                format!("{class} — using the basic driver"),
                format!(
                    "{} is running on “{}”, which works everywhere but is limited. Downloading {} ({}) fixes that{}.",
                    name,
                    a.name,
                    u.name,
                    format_size(u.size_bytes),
                    if u.needs_reboot { " (a restart afterwards finishes the switch)" } else { " (no restart needed)" }
                ),
            ),
            (Some(a), _) if a.is_generic => (
                Status::GenericActive,
                format!("{class} — using the basic driver"),
                format!("{} is running on “{}”. It works; if a vendor driver appears in the catalog, this screen will offer it.", name, a.name),
            ),
            (Some(a), _) => (
                Status::Working,
                format!("{class} — {}", a.name),
                format!("{} is working with {}.", name, a.name),
            ),
            (None, Some(u)) => (
                Status::NoDriver,
                format!("{class} — needs a driver"),
                format!("{} has no driver yet. Download {} to make it work.", name, u.name),
            ),
            (None, None) => (
                Status::NoDriver,
                format!("{class} — needs a driver"),
                format!("{} has no driver in the catalog yet. LoOS has no generic driver for this kind of device.", name),
            ),
        };
        DeviceReport { device: dev.clone(), status, active, upgrade, headline, detail }
    }

    /// Scan devices and say, per device, what is running and what (if
    /// anything) to download. This is the whole "Device Manager" screen.
    pub fn scan_devices(&self, devices: &[Device]) -> Vec<DeviceReport> {
        devices.iter().map(|d| self.report_for(d)).collect()
    }

    /// One-line summary for a title bar:
    /// "3 devices need a download (57 MB) — everything else is working."
    pub fn summary(&self, reports: &[DeviceReport]) -> String {
        let needs: Vec<&DeviceReport> = reports.iter().filter(|r| r.upgrade.is_some() || r.status == Status::NoDriver).collect();
        let bytes: u64 = needs.iter().filter_map(|r| r.upgrade.as_ref().map(|u| u.size_bytes)).sum();
        if needs.is_empty() {
            "Every device is working. Nothing to download.".to_string()
        } else if bytes > 0 {
            format!("{} device(s) can be improved with a driver download ({} total).", needs.len(), format_size(bytes))
        } else {
            format!("{} device(s) need attention.", needs.len())
        }
    }

    /// Verify a payload against a manifest: size cap, exact size, SHA-256.
    pub fn verify_payload(info: &DriverInfo, bytes: &[u8], policy: &Policy) -> Result<(), Error> {
        if bytes.len() as u64 > policy.max_download_bytes {
            return Err(Error::TooLarge(bytes.len() as u64));
        }
        if info.size_bytes > 0 && bytes.len() as u64 != info.size_bytes {
            return Err(Error::Size { expected: info.size_bytes, got: bytes.len() as u64 });
        }
        if info.sha256.is_empty() {
            if policy.allow_unverified {
                return Ok(());
            }
            return Err(Error::Unverified(info.id.clone()));
        }
        let got = sha256_hex(bytes);
        if got != info.sha256.to_ascii_lowercase() {
            return Err(Error::Hash { expected: info.sha256.clone(), got });
        }
        Ok(())
    }

    /// Download, verify and activate the best driver for one device.
    ///
    /// `probe` is the caller's hardware self-test for the *new* driver
    /// (display present / audio pump / NIC loopback). It runs **before**
    /// the swap: on failure the previous driver stays active and an
    /// [`Error::ProbeFailed`] is returned — the screen/sound/network the
    /// user had a moment ago is never taken away by a bad download.
    pub fn install_best<P: FnMut(&DriverInfo) -> bool>(
        &mut self,
        dev: &Device,
        transport: &mut dyn Transport,
        policy: &Policy,
        probe: &mut P,
    ) -> Result<String, Error> {
        self.install_best_with_loader(dev, transport, policy, &mut NoopLoader, probe)
    }

    /// Download, verify, load into the kernel and probe the best driver for
    /// one device.
    pub fn install_best_with_loader<L: DriverLoader + ?Sized, P: FnMut(&DriverInfo) -> bool>(
        &mut self,
        dev: &Device,
        transport: &mut dyn Transport,
        policy: &Policy,
        loader: &mut L,
        probe: &mut P,
    ) -> Result<String, Error> {
        let report = self.report_for(dev);
        let Some(info) = report.upgrade.clone() else {
            return Err(Error::NoUpgrade(dev.friendly_name()));
        };
        self.install_driver_with_loader(dev, &info, transport, policy, loader, probe)
    }

    /// Download, verify and activate one specific driver for one device
    /// (metadata-only convenience wrapper; see [`Self::install_driver_with_loader`]).
    pub fn install_driver<P: FnMut(&DriverInfo) -> bool>(
        &mut self,
        dev: &Device,
        info: &DriverInfo,
        transport: &mut dyn Transport,
        policy: &Policy,
        probe: &mut P,
    ) -> Result<String, Error> {
        self.install_driver_with_loader(dev, info, transport, policy, &mut NoopLoader, probe)
    }

    /// Download, verify, load into the kernel and activate one specific
    /// driver for one device. Order: fetch → policy/checksum verify → load →
    /// probe. If loading or probing fails nothing is pinned and the previous
    /// driver stays active (a loaded image is unloaded again).
    pub fn install_driver_with_loader<L: DriverLoader + ?Sized, P: FnMut(&DriverInfo) -> bool>(
        &mut self,
        dev: &Device,
        info: &DriverInfo,
        transport: &mut dyn Transport,
        policy: &Policy,
        loader: &mut L,
        probe: &mut P,
    ) -> Result<String, Error> {
        if info.download_url.is_empty() {
            return Err(Error::NotFound(format!("{} has no download URL", info.id)));
        }
        if policy.require_https && !info.download_url.starts_with("https://") {
            return Err(Error::Policy(format!("{} is not an HTTPS URL", info.download_url)));
        }
        self.say(format!("Downloading {} for {}…", info.name, dev.friendly_name()));
        let bytes = transport.fetch(&info.download_url)?;
        Self::verify_payload(info, &bytes, policy).map_err(|e| {
            self.say(match &e {
                Error::Hash { .. } | Error::Size { .. } => format!("“{}” failed its checksum — download discarded, nothing installed.", info.name),
                Error::Unverified(id) => format!("“{id}” has no published checksum, so LoOS refused it. Nothing installed."),
                other => format!("“{}” was rejected: {other}. Nothing installed.", info.name),
            });
            e
        })?;
        if policy.require_signature && matches!(info.kind, crate::DriverKind::WindowsSys | crate::DriverKind::LinuxKmd | crate::DriverKind::DownloadedNative) {
            if !loos_security::codesign::driver_signature_ok(&bytes) {
                self.say(format!(
                    "“{}” is unsigned or its LoOS signature does not reach the pinned root, so LoOS refused it. Nothing installed.",
                    info.name
                ));
                return Err(Error::Policy(format!("{} is unsigned or its signature is not trusted", info.id)));
            }
        }
        self.say(format!("Verified {} ({}). Loading it into the kernel…", info.name, format_size(bytes.len() as u64)));
        if let Err(e) = loader.load(dev, info, &bytes) {
            self.say(format!("“{}” could not be loaded ({e}); the driver that already works stays active.", info.name));
            return Err(e);
        }
        self.say(format!("Loaded {} ({}). Testing it before switching…", info.name, format_size(bytes.len() as u64)));
        if !probe(info) {
            if let Err(e) = loader.unload(dev, &info.id) {
                self.say(format!("“{}” failed its self-test and unload also reported: {e}.", info.name));
            } else {
                self.say(format!("“{}” failed its self-test and was unloaded; LoOS kept the driver that already works.", info.name));
            }
            return Err(Error::ProbeFailed(info.id.clone()));
        }
        // Swap: remember what worked, pin the new driver, no going back
        // unless the user (or a later failed probe) says so.
        let key = device_key(dev);
        if let Some(prev) = self.report_for(dev).active {
            self.previous.retain(|(k, _)| *k != key);
            self.previous.push((key.clone(), prev.id.clone()));
        }
        if !self.installed.iter().any(|id| id == &info.id) {
            self.installed.push(info.id.clone());
        }
        self.pinned.retain(|(k, _)| *k != key);
        self.pinned.push((key, info.id.clone()));
        if info.needs_reboot && !self.reboot_pending.iter().any(|id| id == &info.id) {
            self.reboot_pending.push(info.id.clone());
        }
        self.say(format!(
            "Now using “{}” for {}.{}",
            info.name,
            dev.friendly_name(),
            if info.needs_reboot { " Restart to finish switching." } else { "" }
        ));
        Ok(info.id.clone())
    }

    /// The one-button fix: for every device that has a better downloadable
    /// driver, download → verify → load → probe → swap. Continues past
    /// failures and reports each device in plain English.
    pub fn fix_all<P: FnMut(&DriverInfo) -> bool>(
        &mut self,
        devices: &[Device],
        transport: &mut dyn Transport,
        policy: &Policy,
        probe: &mut P,
    ) -> FixReport {
        self.fix_all_with_loader(devices, transport, policy, &mut NoopLoader, probe)
    }

    /// Loader-aware one-button fix used by the kernel/shell backend.
    pub fn fix_all_with_loader<L: DriverLoader + ?Sized, P: FnMut(&DriverInfo) -> bool>(
        &mut self,
        devices: &[Device],
        transport: &mut dyn Transport,
        policy: &Policy,
        loader: &mut L,
        probe: &mut P,
    ) -> FixReport {
        let start = self.log.len();
        let before = self.scan_devices(devices);
        let mut installed = Vec::new();
        for report in &before {
            if report.upgrade.is_none() {
                continue;
            }
            match self.install_driver_with_loader(&report.device, report.upgrade.as_ref().unwrap(), transport, policy, loader, probe) {
                Ok(id) => installed.push(id),
                Err(e) => self.say(format!("Skipped {}: {e}.", report.device.friendly_name())),
            }
        }
        if installed.is_empty() {
            self.say("No drivers needed downloading.".to_string());
        } else {
            self.say(format!("Installed {} driver(s).", installed.len()));
        }
        FixReport {
            lines: self.log[start..].to_vec(),
            reboot_needed: !self.reboot_pending.is_empty(),
            installed,
            reports: self.scan_devices(devices),
        }
    }

    /// Roll one device back to the driver it had before its last install.
    /// Returns false when there is nothing to roll back to.
    pub fn rollback(&mut self, dev: &Device) -> bool {
        self.rollback_with_loader(dev, &mut NoopLoader)
    }

    /// Roll back and unload the currently active downloaded driver first.
    pub fn rollback_with_loader<L: DriverLoader + ?Sized>(&mut self, dev: &Device, loader: &mut L) -> bool {
        let key = device_key(dev);
        let Some((_, prev)) = self.previous.iter().find(|(k, _)| *k == key).cloned() else {
            return false;
        };
        let current = self
            .pinned
            .iter()
            .find(|(k, _)| *k == key)
            .map(|(_, v)| v.clone())
            .or_else(|| self.report_for(dev).active.map(|a| a.id));
        if let Some(cur) = current {
            if let Err(e) = loader.unload(dev, &cur) {
                self.say(format!("Could not unload “{cur}” while rolling {} back: {e}.", dev.friendly_name()));
                return false;
            }
        }
        self.pinned.retain(|(k, _)| *k != key);
        self.pinned.push((key, prev.clone()));
        self.say(format!("Rolled {} back to “{prev}”.", dev.friendly_name()));
        true
    }

    /// True when any installed driver is waiting for a reboot.
    pub fn reboot_needed(&self) -> bool {
        !self.reboot_pending.is_empty()
    }

    /// Forget a pending-reboot mark (call after the machine restarted and
    /// the drivers took over).
    pub fn clear_reboot_pending(&mut self) {
        self.reboot_pending.clear();
    }

    /// Tier of the best driver the user could download for a device class —
    /// internal helper kept honest by tests: generic-only classes never
    /// report a phantom upgrade.
    #[cfg(test)]
    fn best_downloadable_tier(&self, dev: &Device) -> Option<Tier> {
        best_match(&dev.id, &self.catalog).filter(|d| d.needs_download()).map(|d| d.tier)
    }
}

impl Default for Manager {
    fn default() -> Self {
        Manager::with_builtins("https://drivers.loos.os")
    }
}

/// SHA-256 (FIPS 180-4) over the standard library-free implementation —
/// what a driver payload is verified against. Returns lowercase hex.
pub fn sha256_hex(data: &[u8]) -> String {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
        0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
        0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
        0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
        0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
        0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
        0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
    ];
    let mut h: [u32; 8] = [0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19];
    let bitlen = (data.len() as u64).wrapping_mul(8);
    let mut msg = data.to_vec();
    msg.push(0x80);
    while msg.len() % 64 != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bitlen.to_be_bytes());
    for block in msg.chunks_exact(64) {
        let mut w = [0u32; 64];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([block[4 * i], block[4 * i + 1], block[4 * i + 2], block[4 * i + 3]]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16].wrapping_add(s0).wrapping_add(w[i - 7]).wrapping_add(s1);
        }
        let (mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh) = (h[0], h[1], h[2], h[3], h[4], h[5], h[6], h[7]);
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let t1 = hh.wrapping_add(s1).wrapping_add(ch).wrapping_add(K[i]).wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);
            hh = g; g = f; f = e; e = d.wrapping_add(t1); d = c; c = b; b = a; a = t1.wrapping_add(t2);
        }
        for (hi, v) in h.iter_mut().zip([a, b, c, d, e, f, g, hh]) {
            *hi = hi.wrapping_add(v);
        }
    }
    let mut out = String::with_capacity(64);
    for v in h {
        out.push_str(&format!("{v:08x}"));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::compat::{BusKind, DeviceClass, DeviceId, Tier};

    struct FixtureTransport {
        payload: Vec<u8>,
    }
    impl Transport for FixtureTransport {
        fn fetch(&mut self, _url: &str) -> Result<Vec<u8>, Error> {
            Ok(self.payload.clone())
        }
    }

    #[derive(Default)]
    struct RecordingLoader {
        loads: Vec<(String, String, Vec<u8>)>,
        unloads: Vec<(String, String)>,
        fail_load: bool,
    }
    impl DriverLoader for RecordingLoader {
        fn load(&mut self, dev: &Device, info: &DriverInfo, bytes: &[u8]) -> Result<(), Error> {
            if self.fail_load {
                return Err(Error::Load("test loader failure".to_string()));
            }
            self.loads.push((device_key(dev), info.id.clone(), bytes.to_vec()));
            Ok(())
        }
        fn unload(&mut self, dev: &Device, id: &str) -> Result<(), Error> {
            self.unloads.push((device_key(dev), id.to_string()));
            Ok(())
        }
    }

    fn radeon() -> Device {
        Device::at(DeviceId::pci(0x1002, 0x73ff, 0, 0, 0x0300_02, 0), "PCI 01:00.0")
    }

    fn signed_payload(seed: u8, len: usize) -> Vec<u8> {
        loos_security::test_signing::sign_test_image(&alloc::vec![seed; len])
    }

    fn downloadable_amdgpu(payload: &[u8]) -> DriverInfo {
        let text = format!(
            "id=linux-amdgpu\nname=AMD Radeon (amdgpu)\nclass=display\nkind=linux-kmd\ntier=accelerated\nbus=pci\nvendor-id=0x1002\nclass-base=0x03\nclass-sub=0x00\nurl=https://drivers.example.test/amdgpu.payload\nsize={}\nsha256={}\nneeds-reboot=yes\n",
            payload.len(),
            sha256_hex(payload)
        );
        DriverInfo::parse_manifest(&text).unwrap()
    }

    #[test]
    fn sha256_known_vectors() {
        assert_eq!(sha256_hex(b""), "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855");
        assert_eq!(sha256_hex(b"abc"), "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
        assert_eq!(
            sha256_hex(b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"),
            "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
        );
    }

    #[test]
    fn scan_offers_upgrade_and_summary_counts_it() {
        let payload = alloc::vec![7u8; 4096];
        let mut mgr = Manager::new(builtin_catalog());
        let info = downloadable_amdgpu(&payload);
        assert_eq!(info.bus, BusKind::Pci);
        mgr.add_catalog(info);
        let reports = mgr.scan_devices(&[radeon()]);
        assert_eq!(reports[0].status, Status::GenericActive);
        assert_eq!(reports[0].active.as_ref().unwrap().id, "loos-basic-display");
        assert_eq!(reports[0].upgrade.as_ref().unwrap().id, "linux-amdgpu");
        assert!(reports[0].action_label().unwrap().starts_with("Download AMD Radeon"));
        assert!(mgr.summary(&reports).contains("4 KB"));
    }

    #[test]
    fn fix_all_installs_verified_driver_and_keeps_it() {
        let payload = signed_payload(9, 2048);
        let mut mgr = Manager::new(builtin_catalog());
        mgr.add_catalog(downloadable_amdgpu(&payload));
        let mut transport = FixtureTransport { payload };
        let policy = Policy::default();
        let mut probe = |_: &DriverInfo| true;
        let fix = mgr.fix_all(&[radeon()], &mut transport, &policy, &mut probe);
        assert_eq!(fix.installed, alloc::vec!["linux-amdgpu".to_string()]);
        assert!(fix.reboot_needed);
        assert_eq!(fix.reports[0].status, Status::Working);
        assert_eq!(fix.reports[0].active.as_ref().unwrap().id, "linux-amdgpu");
        assert!(fix.reports[0].upgrade.is_none(), "already on the best driver");
        assert!(fix.lines.iter().all(|l| !l.is_empty()));
    }

    #[test]
    fn failed_probe_rolls_back_to_the_working_driver() {
        let payload = signed_payload(3, 1024);
        let mut mgr = Manager::new(builtin_catalog());
        mgr.add_catalog(downloadable_amdgpu(&payload));
        let mut transport = FixtureTransport { payload };
        let policy = Policy::default();
        let mut probe = |_: &DriverInfo| false; // the new driver blacks out
        let fix = mgr.fix_all(&[radeon()], &mut transport, &policy, &mut probe);
        assert!(fix.installed.is_empty());
        assert_eq!(fix.reports[0].active.as_ref().unwrap().id, "loos-basic-display", "generic kept");
        assert!(mgr.log_lines().iter().any(|l| l.contains("kept the driver that already works")));
    }

    #[test]
    fn corrupt_and_unverified_downloads_are_refused() {
        let payload = signed_payload(5, 512);
        let mut mgr = Manager::new(builtin_catalog());
        let mut info = downloadable_amdgpu(&payload);
        info.sha256 = "0".repeat(64);
        mgr.add_catalog(info.clone());
        let mut transport = FixtureTransport { payload: payload.clone() };
        let mut probe = |_: &DriverInfo| true;
        let err = mgr.install_best(&radeon(), &mut transport, &Policy::default(), &mut probe).unwrap_err();
        assert!(matches!(err, Error::Hash { .. }), "{err:?}");

        let mut mgr2 = Manager::new(builtin_catalog());
        let mut unverified = downloadable_amdgpu(&payload);
        unverified.sha256 = String::new();
        mgr2.add_catalog(unverified);
        let mut transport2 = FixtureTransport { payload };
        let err = mgr2.install_best(&radeon(), &mut transport2, &Policy::default(), &mut probe).unwrap_err();
        assert!(matches!(err, Error::Unverified(_)), "{err:?}");
    }

    #[test]
    fn unsigned_self_signed_and_tampered_downloads_are_refused() {
        let mut probe = |_: &DriverInfo| true;
        // Unsigned payload with a matching manifest hash.
        let unsigned = alloc::vec![0x4du8; 256];
        let mut mgr = Manager::new(builtin_catalog());
        mgr.add_catalog(downloadable_amdgpu(&unsigned));
        let mut transport = FixtureTransport { payload: unsigned };
        let err = mgr.install_best(&radeon(), &mut transport, &Policy::default(), &mut probe).unwrap_err();
        assert!(matches!(err, Error::Policy(_)), "unsigned must be refused by default: {err:?}");

        // Self-consistent signature that does not chain to a pinned root.
        let untrusted = loos_security::test_signing::sign_untrusted_test_image(&alloc::vec![0x33u8; 256]);
        let mut mgr = Manager::new(builtin_catalog());
        mgr.add_catalog(downloadable_amdgpu(&untrusted));
        let mut transport = FixtureTransport { payload: untrusted };
        let err = mgr.install_best(&radeon(), &mut transport, &Policy::default(), &mut probe).unwrap_err();
        assert!(matches!(err, Error::Policy(_)), "self-signed/untrusted must be refused: {err:?}");

        // Signature trailer tampered (manifest hash matches the tampered bytes, signature does not).
        let mut tampered = signed_payload(0x55, 256);
        let n = tampered.len();
        tampered[n - 40] ^= 1;
        let mut mgr = Manager::new(builtin_catalog());
        mgr.add_catalog(downloadable_amdgpu(&tampered));
        let mut transport = FixtureTransport { payload: tampered };
        let err = mgr.install_best(&radeon(), &mut transport, &Policy::default(), &mut probe).unwrap_err();
        assert!(matches!(err, Error::Policy(_)), "tampered signature must be refused: {err:?}");

        // Correctly signed payload installs.
        let good = signed_payload(0x77, 256);
        let mut mgr = Manager::new(builtin_catalog());
        mgr.add_catalog(downloadable_amdgpu(&good));
        let mut transport = FixtureTransport { payload: good };
        assert!(mgr.install_best(&radeon(), &mut transport, &Policy::default(), &mut probe).is_ok());
    }

    #[test]
    fn rollback_restores_previous_driver() {
        let payload = signed_payload(11, 1024);
        let mut mgr = Manager::new(builtin_catalog());
        mgr.add_catalog(downloadable_amdgpu(&payload));
        let mut transport = FixtureTransport { payload };
        let mut probe = |_: &DriverInfo| true;
        assert!(mgr.install_best(&radeon(), &mut transport, &Policy::default(), &mut probe).is_ok());
        assert!(mgr.rollback(&radeon()));
        let reports = mgr.scan_devices(&[radeon()]);
        assert_eq!(reports[0].active.as_ref().unwrap().id, "loos-basic-display");
        assert!(!mgr.rollback(&Device::new(DeviceId::platform(DeviceClass::Audio, ""))), "nothing to roll back");
    }

    #[test]
    fn builtin_machine_needs_no_downloads() {
        let mgr = Manager::with_builtins("https://drivers.example.test");
        let devices = alloc::vec![
            Device::new(DeviceId::pci(0x8086, 0x100e, 0, 0, 0x0200_00, 0)), // e1000
            Device::new(DeviceId::pci(0x8086, 0x2415, 0, 0, 0x0403_00, 0)), // HDA audio
            Device::new(DeviceId::pci(0x1234, 0x1111, 0, 0, 0x0300_00, 0)), // QEMU VGA
        ];
        let reports = mgr.scan_devices(&devices);
        assert!(reports.iter().all(|r| r.status == Status::Working), "{reports:?}");
        // Audio/VGA are on their best shipped drivers; the e1000 additionally
        // has the downloadable Linux .ko as an equal-match upgrade path.
        assert_eq!(reports[0].upgrade.as_ref().map(|u| u.id.as_str()), Some("linux-e1000-ko"));
        assert!(reports[1].upgrade.is_none() && reports[2].upgrade.is_none());
        assert!(mgr.summary(&reports).contains("can be improved"));
        assert_eq!(mgr.best_downloadable_tier(&devices[0]), Some(Tier::Accelerated));
        assert_eq!(mgr.best_downloadable_tier(&devices[1]), None);
    }

    #[test]
    fn unknown_device_without_generic_class_reports_no_driver() {
        let mgr = Manager::default();
        let dev = Device::new(DeviceId::pci(0x9999, 0x0001, 0, 0, 0xff00_00, 0)); // class Other
        let reports = mgr.scan_devices(&[dev]);
        assert_eq!(reports[0].status, Status::NoDriver);
        assert!(reports[0].detail.contains("no generic driver"));
    }

    #[test]
    fn fix_all_with_loader_loads_verified_payload_then_probes() {
        let payload = signed_payload(7, 4096);
        let mut mgr = Manager::new(builtin_catalog());
        mgr.add_catalog(downloadable_amdgpu(&payload));
        let mut transport = FixtureTransport { payload: payload.clone() };
        let mut loader = RecordingLoader::default();
        let mut probed = 0;
        let mut probe = |info: &DriverInfo| {
            probed += 1;
            assert_eq!(info.id, "linux-amdgpu");
            true
        };
        let fix = mgr.fix_all_with_loader(&[radeon()], &mut transport, &Policy::default(), &mut loader, &mut probe);
        assert_eq!(fix.installed, alloc::vec!["linux-amdgpu".to_string()]);
        assert_eq!(probed, 1);
        assert_eq!(loader.loads.len(), 1);
        assert_eq!(loader.loads[0].0, device_key(&radeon()));
        assert_eq!(loader.loads[0].1, "linux-amdgpu");
        assert_eq!(loader.loads[0].2, payload, "loader receives the exact verified bytes");
        assert!(loader.unloads.is_empty());
    }

    #[test]
    fn loader_failure_keeps_generic_and_skips_probe() {
        let payload = signed_payload(9, 2048);
        let mut mgr = Manager::new(builtin_catalog());
        mgr.add_catalog(downloadable_amdgpu(&payload));
        let mut transport = FixtureTransport { payload };
        let mut loader = RecordingLoader { fail_load: true, ..Default::default() };
        let mut probed = 0;
        let mut probe = |_: &DriverInfo| {
            probed += 1;
            true
        };
        let fix = mgr.fix_all_with_loader(&[radeon()], &mut transport, &Policy::default(), &mut loader, &mut probe);
        assert!(fix.installed.is_empty());
        assert_eq!(probed, 0, "a failed load must not be probed or swapped in");
        assert_eq!(fix.reports[0].active.as_ref().unwrap().id, "loos-basic-display");
        assert!(fix.lines.iter().any(|l| l.contains("could not be loaded")));
        assert!(loader.loads.is_empty());
    }

    #[test]
    fn probe_failure_unloads_loaded_driver() {
        let payload = signed_payload(3, 1024);
        let mut mgr = Manager::new(builtin_catalog());
        mgr.add_catalog(downloadable_amdgpu(&payload));
        let mut transport = FixtureTransport { payload };
        let mut loader = RecordingLoader::default();
        let mut probe = |_: &DriverInfo| false;
        let fix = mgr.fix_all_with_loader(&[radeon()], &mut transport, &Policy::default(), &mut loader, &mut probe);
        assert!(fix.installed.is_empty());
        assert_eq!(loader.loads.len(), 1);
        assert_eq!(loader.unloads, alloc::vec![(device_key(&radeon()), "linux-amdgpu".to_string())]);
        assert_eq!(fix.reports[0].active.as_ref().unwrap().id, "loos-basic-display");
        assert!(fix.lines.iter().any(|l| l.contains("was unloaded")));
    }

    #[test]
    fn corrupted_payload_never_reaches_loader() {
        let payload = signed_payload(5, 512);
        let mut mgr = Manager::new(builtin_catalog());
        let mut info = downloadable_amdgpu(&payload);
        info.sha256 = "0".repeat(64);
        mgr.add_catalog(info);
        let mut transport = FixtureTransport { payload };
        let mut loader = RecordingLoader::default();
        let mut probe = |_: &DriverInfo| true;
        let fix = mgr.fix_all_with_loader(&[radeon()], &mut transport, &Policy::default(), &mut loader, &mut probe);
        assert!(fix.installed.is_empty());
        assert!(loader.loads.is_empty(), "checksum failure must happen before loading");
    }

    #[test]
    fn rollback_with_loader_unloads_active_driver() {
        let payload = signed_payload(11, 1024);
        let mut mgr = Manager::new(builtin_catalog());
        mgr.add_catalog(downloadable_amdgpu(&payload));
        let mut transport = FixtureTransport { payload };
        let mut loader = RecordingLoader::default();
        let mut probe = |_: &DriverInfo| true;
        let fix = mgr.fix_all_with_loader(&[radeon()], &mut transport, &Policy::default(), &mut loader, &mut probe);
        assert_eq!(fix.installed.len(), 1);
        loader.unloads.clear();
        assert!(mgr.rollback_with_loader(&radeon(), &mut loader));
        assert_eq!(loader.unloads, alloc::vec![(device_key(&radeon()), "linux-amdgpu".to_string())]);
        let reports = mgr.scan_devices(&[radeon()]);
        assert_eq!(reports[0].active.as_ref().unwrap().id, "loos-basic-display");
    }
}
