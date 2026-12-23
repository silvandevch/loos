//! The system's half of OS updates: the network and disks behind [`loos_update`], driven by the desktop loop on behalf of
//! the Updates page.
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, Ordering};
use kernel::block::{self, Chunked};
use kernel::tree::System;
use kernel::{conf, kprintln, modules, tree};
use loos_vfs::FileSystem;
use loos_security::hash::sha256;
use loos_shell::desktop::Desktop;
use loos_shell::settings::{UPD_CHECK, UPD_INSTALL, UPD_RESTART};
use loos_update::{self as update, Changes, Esp, File, Installed, Release, VERSION};

static BUSY: AtomicBool = AtomicBool::new(false);

/// Whether [`busy`] work is under way: only then may the screen be redrawn from inside it.
pub(crate) fn is_busy() -> bool {
    BUSY.load(Ordering::Relaxed)
}

/// Runs a blocking step with the desktop kept alive. `work` must not hold or reach the desktop.
fn busy<T>(work: impl FnOnce() -> T) -> T {
    BUSY.store(true, Ordering::Relaxed);
    let out = work();
    BUSY.store(false, Ordering::Relaxed);
    out
}

/// After this long on the desktop a tried kernel counts as working.
const SETTLED_MS: u32 = 10_000;
/// The automatic check waits this long, so the desktop is usable first (DHCP is done by then).
const AUTO_CHECK_MS: u32 = 20_000;

struct State {
    /// The loader can try a new kernel (`loos.ab=1`) and this is not installation media.
    can_install: bool,
    /// This start is that one try (`loos.trial=1`) and it is not permanent yet.
    trial: bool,
    /// A staged loader may go in with the kernel: it started this one (`loos.newloader=1`), or the installed loader
    /// cannot try loaders (no `loos.chain=1`).
    take_loader: bool,
    esp_guid: String,
    /// A release to install, and what of it is not installed yet.
    offer: Option<(Release, Changes)>,
    settled: bool,
    auto_checked: bool,
}

static mut STATE: State = State { can_install: false, trial: false, take_loader: false, esp_guid: String::new(), offer: None, settled: false, auto_checked: false };

fn state() -> &'static mut State {
    // SAFETY: only the single-threaded desktop loop calls in here, and no reference outlives one of those calls.
    unsafe { &mut *core::ptr::addr_of_mut!(STATE) }
}

/// The partition the loader started from.
fn esp() -> Result<Esp<Chunked>, update::Error> {
    for (_, d) in block::disks() {
        let mut disk = Chunked(d);
        if let Some(base) = update::find_partition(&mut disk, &state().esp_guid) {
            return Esp::mount(disk, base);
        }
    }
    Err(update::Error::NoEsp)
}

fn fetch(url: &str, limit: usize) -> Result<Vec<u8>, String> {
    lkm_net::web::fetch_file(url, limit).map_err(|f| if f.offline { "No network connection.".into() } else { format!("Download failed: {}", f.reason) })
}

/// The servers to ask, in order. A configured mirror is the only one.
fn base_urls(d: &Desktop) -> Vec<String> {
    let mirror = loos_shell::config::get(&d.be, "updates.mirror");
    if mirror.is_empty() {
        vec![update::DEFAULT_URL.into(), update::FALLBACK_URL.into()]
    } else {
        vec![mirror.trim_end_matches('/').to_string()]
    }
}

/// Downloads `path` from the first server whose answer passes `verify`; else the last server's error.
fn download<T>(bases: &[String], path: &str, limit: usize, verify: impl Fn(Vec<u8>) -> Result<T, update::Error>) -> Result<T, String> {
    let mut result = Err("No update server is set.".to_string());
    for base in bases {
        result = fetch(&format!("{base}/{path}"), limit).and_then(|body| verify(body).map_err(|e| e.message().to_string()));
        match &result {
            Ok(_) => break,
            Err(e) => kprintln!("update: {base}: {e}"),
        }
    }
    result
}

fn allowed(d: &Desktop) -> Result<(), String> {
    if d.be.net_off_get() {
        return Err("The network is turned off.".to_string());
    }
    if loos_shell::config::boolean(&d.be, "updates.offline") {
        return Err("This system is set to stay offline (updates.offline).".to_string());
    }
    Ok(())
}

/// Hashes everything installed that a release could replace.
fn installed() -> Installed {
    let (mut t, base) = (tree::tree(), modules::base());
    let mut now = Installed::default();
    for path in tree::system_files(&mut t, base) {
        // A file that cannot be read has no hash, so it differs from every release.
        if let Some(d) = tree::read(&mut t, &format!("{base}{path}")) {
            now.files.push((path, sha256(&d)));
        }
        kernel::services::breathe();
    }
    if state().can_install {
        if let Err(e) = esp().and_then(|mut e| e.hash(&mut now)) {
            kprintln!("update: {}", e.message());
        }
    }
    now
}

fn size(bytes: usize) -> String {
    if bytes < 1_000_000 { format!("{} KB", bytes.div_ceil(1000)) } else { format!("{}.{} MB", bytes / 1_000_000, bytes % 1_000_000 / 100_000) }
}

/// The newest release's signed list, from the first server that has one.
fn list(bases: &[String]) -> Result<Release, String> {
    download(bases, update::MANIFEST, update::MAX_MANIFEST, |m| update::open(&m, update::RELEASE_KEY))
}
fn fetch_file(bases: &[String], f: &File) -> Result<Vec<u8>, String> {
    let once = || download(bases, &f.path, f.size + 1, |d| f.check(&d).map(|()| d));
    once().or_else(|_| once()) // one dropped connection does not end an update of many files
}

/// Hashes what is installed, fetches the newest release's list, and compares. Keeps the release if something of it is
/// missing here. Returns what to tell the user.
///
/// # Safety
/// `d` is the running desktop and the caller holds no reference to it.
unsafe fn check(d: *mut Desktop) -> Result<String, String> {
    let bases = {
        // SAFETY: per contract; dropped before the fetch.
        let d = unsafe { &mut *d };
        d.settings.update.offer = false;
        state().offer = None;
        allowed(d)?;
        base_urls(d)
    };
    let (now, release) = busy(|| {
        let now = installed();
        list(&bases).map(|r| (now, r))
    })?;
    let mut changes = release.compare(&now);
    if !state().can_install {
        // Not hashed: this copy did not start from an installed boot partition.
        (changes.kernel, changes.loader) = (false, false);
    }
    let (newer, files) = (release.newer_than(VERSION), release.files.len());
    kprintln!("update: hashed {} files; {} of {files} in LoOS {} differ", now.files.len(), changes.files.len(), release.version);
    if !newer && (release.version != VERSION || changes.none()) {
        return Ok(format!("LoOS {VERSION} is up to date.{}", if release.version == VERSION { format!(" All {files} system files match the release.") } else { String::new() }));
    }
    if !state().can_install {
        let what = if newer { format!("LoOS {} is available", release.version) } else { format!("{} system files differ from the release", changes.files.len()) };
        return Ok(format!("{what}, but this copy cannot update itself: that needs a UEFI install of LoOS."));
    }
    let bytes = size(release.bytes(&changes));
    let msg = if newer {
        format!("LoOS {} is available: {} of {files} files are new, {bytes}. {}", release.version, changes.files.len(), release.notes)
    } else {
        let parts = changes.files.len() + changes.boot.len() + usize::from(changes.kernel) + usize::from(changes.loader);
        let what = if parts == 1 { "1 system file is".to_string() } else { format!("{parts} system files are") };
        format!("LoOS {VERSION} is up to date, but {what} damaged or changed. Installing it again repairs that ({bytes} to download).")
    };
    // SAFETY: per contract.
    unsafe { (*d).settings.update.offer = true };
    state().offer = Some((release, changes));
    Ok(msg)
}

/// The newest signed release and the servers that have it, whatever is installed (the recovery media has no settings, so
/// no mirror).
pub fn latest() -> Result<(Release, Vec<String>), String> {
    let bases = vec![update::DEFAULT_URL.into(), update::FALLBACK_URL.into()];
    Ok((list(&bases)?, bases))
}
/// The kernel and the boot loader of a release.
pub fn boot_files(r: &Release, bases: &[String]) -> Result<(Vec<u8>, Option<Vec<u8>>), String> {
    Ok((fetch_file(bases, &r.kernel)?, r.loader.as_ref().map(|f| fetch_file(bases, f)).transpose()?))
}

/// Puts the release's files together beside the installed ones (`tree::NEXT`) on the volume `on`: those that are
/// installed under `base` already are copied, the others downloaded. Files that an attempt before got are not fetched
/// again. Nothing uses the set before its last file is there.
pub fn assemble(r: &Release, bases: &[String], on: &mut dyn FileSystem, base: &str, mut tell: impl FnMut(&str)) -> Result<System, String> {
    let next = |path: &str| format!("{}{path}", tree::NEXT);
    let have = |on: &mut dyn FileSystem, path: &str, f: &File| tree::read(on, path).filter(|d| f.check(d).is_ok());
    let failed = |e: loos_vfs::VfsError| format!("The system volume could not be written: {e}.");
    let _ = on.remove(&next(tree::RELEASE), false);
    for path in tree::system_files(on, tree::NEXT) {
        if !r.files.iter().any(|f| f.0 == path) {
            on.remove(&next(&path), false).map_err(failed)?;
        }
    }
    let total: usize = r.files.iter().map(|f| f.1.size).sum();
    if on.space().is_some_and(|s| s.free < 2 * total as u64) {
        return Err(format!("The system volume is too full: the update needs {} of free space.", size(2 * total)));
    }
    for (i, (path, f)) in r.files.iter().enumerate() {
        if have(on, &next(path), f).is_some() {
            continue;
        }
        let data = match have(on, &format!("{base}{path}"), f) {
            Some(d) => d,
            None => {
                let name = path.rsplit('/').next().unwrap_or(path);
                tell(&format!("Downloading {name}, file {} of {}, {}...", i + 1, r.files.len(), size(f.size)));
                fetch_file(bases, f)?
            }
        };
        tree::write(on, &next(path), &data)?;
        on.flush().map_err(failed)?;
    }
    // Once more, from the volume: only what the signed list names is ever started.
    tell("Verifying...");
    for (path, f) in &r.files {
        have(on, &next(path), f).ok_or_else(|| format!("{path} did not verify on the disk."))?;
    }
    System::read(on, tree::NEXT)
}

fn make_permanent() -> Result<(), String> {
    if state().trial {
        // The volume first: this kernel finds its modules in either place, the previous one too.
        tree::commit_system(&mut tree::tree())?;
        esp().and_then(|mut e| e.commit(state().take_loader)).map_err(|e| e.message().to_string())?;
        state().trial = false;
        kprintln!("update: committed");
    }
    Ok(())
}

/// The other half of leaving a system without modules (up to 0.1.3), once this kernel is the installed one: later updates
/// need the boot loader and the boot partition's modules. Does nothing where that is done.
fn adopt() -> Result<(), String> {
    let Some(loader) = conf::unpack("efi") else { return Ok(()) };
    let modules = System::read(&mut tree::tree(), modules::base())?.boot_modules()?;
    if esp().and_then(|mut e| e.adopt(&loader, &modules, true)).map_err(|e| e.message().to_string())? {
        kprintln!("update: the boot partition has modules now");
    }
    Ok(())
}

/// # Safety
/// As [`check`].
unsafe fn install(d: *mut Desktop) -> Result<String, String> {
    let bases = {
        // SAFETY: per contract; dropped before the download.
        let d = unsafe { &*d };
        allowed(d)?;
        base_urls(d)
    };
    make_permanent()?;
    let (release, changes) = state().offer.as_ref().ok_or("Check for updates first.")?;
    // SAFETY: per contract; called between two steps of the work below, when nothing else refers to the desktop.
    let tell = |msg: &str| report(unsafe { &mut *d }, msg);
    busy(|| {
        adopt()?;
        let system = assemble(release, &bases, &mut tree::tree(), modules::base(), tell)?;
        let said = |e: update::Error| e.message().to_string();
        let kernel = if changes.kernel {
            tell(&format!("Downloading the kernel, {}...", size(release.kernel.size)));
            fetch_file(&bases, &release.kernel)?
        } else {
            esp().and_then(|mut e| e.kernel()).map_err(said)?
        };
        let loader = release.loader.as_ref().filter(|_| changes.loader).map(|f| fetch_file(&bases, f)).transpose()?;
        let modules = system.boot_modules()?;
        esp().and_then(|mut e| e.stage(&kernel, loader.as_deref(), &modules)).map_err(said)
    })?;
    // SAFETY: per contract.
    let d = unsafe { &mut *d };
    d.settings.update.offer = false;
    d.settings.update.staged = true;
    kprintln!("update: staged");
    Ok(format!("LoOS {} is ready. Restart to finish.", release.version))
}

/// Sets the Updates page's status line. Open windows redraw their contents when `settings.changes` moves.
fn report(d: &mut Desktop, msg: &str) {
    d.settings.update.say(msg);
    d.settings.changes += 1;
}

fn notify(d: &mut Desktop, body: &str) {
    loos_shell::notify::system(&mut d.notify, b"LoOS Update", body.as_bytes());
}

/// Reads the loader's flags from the command line.
pub(crate) fn init() {
    let s = state();
    s.esp_guid = conf::arg("loos.espguid").unwrap_or("").to_string();
    s.can_install = conf::arg("loos.ab") == Some("1") && !conf::flag("installer") && !s.esp_guid.is_empty();
    s.trial = s.can_install && conf::flag("loos.trial");
    s.take_loader = conf::flag("loos.newloader") || !conf::flag("loos.chain");
}

/// Does what the Updates page asked for, if anything. This blocks on the network; the host calls it after presenting
/// the frame that shows "Checking...". Returns true when the machine should restart.
///
/// # Safety
/// `d` is the running desktop, and the caller holds no reference to it.
pub(crate) unsafe fn run(d: *mut Desktop) -> bool {
    // SAFETY: per contract; no reference outlives this statement.
    let request = core::mem::take(unsafe { &mut (*d).settings.update.request });
    let result = match request {
        // SAFETY: the running desktop, no reference held.
        UPD_CHECK => unsafe { check(d) },
        UPD_INSTALL => unsafe { install(d) },
        UPD_RESTART => return true,
        _ => return false,
    };
    let msg = result.unwrap_or_else(|e| e);
    kprintln!("update: {msg}");
    // SAFETY: the blocking work is over.
    report(unsafe { &mut *d }, &msg);
    false
}

/// Called every frame with the time spent on the desktop: confirms or cleans up after an update, and checks
/// automatically when the user opted in.
///
/// # Safety
/// As [`run`].
pub(crate) unsafe fn background(desk: *mut Desktop, desktop_ms: u32) {
    // SAFETY: per contract.
    let d = unsafe { &mut *desk };
    let s = state();
    if !s.settled && desktop_ms >= SETTLED_MS {
        s.settled = true;
        let was_trial = s.trial;
        if s.trial {
            let msg = match make_permanent() {
                Ok(()) => format!("LoOS was updated to {VERSION}."),
                Err(e) => format!("The update could not be kept: {e}"),
            };
            notify(d, &msg);
            report(d, &msg);
            if s.trial {
                return;
            }
        }
        if let Err(e) = adopt() {
            // Tried again at the next start, and before the next update.
            kprintln!("update: the boot partition could not get modules: {e}");
        }
        if s.can_install && !was_trial {
            // A repair or an update that lost power after it had switched the kernel.
            if kernel::modules::base() == tree::NEXT {
                if let Err(e) = tree::commit_system(&mut tree::tree()) {
                    kprintln!("update: {e}");
                }
            }
            if let Ok(mut e) = esp() {
                if e.discard_failed() {
                    if let Err(e) = tree::discard_system(&mut tree::tree()) {
                        kprintln!("update: {e}");
                    }
                    let msg = format!("The last update did not start. You are still on LoOS {VERSION}.");
                    kprintln!("update: rolled back");
                    notify(d, &msg);
                    report(d, &msg);
                } else if e.staged() {
                    d.settings.update.staged = true;
                    report(d, "An update is ready. Restart to finish.");
                }
            }
        }
    }
    let s = state();
    if !s.auto_checked && desktop_ms >= AUTO_CHECK_MS {
        s.auto_checked = true;
        if !d.settings.update.staged && loos_shell::config::boolean(&d.be, "updates.enabled") {
            // SAFETY: the running desktop; `d` is not used until `check` returns.
            let found = unsafe { check(desk) };
            // SAFETY: as above.
            let d = unsafe { &mut *desk };
            match found {
                Ok(msg) => {
                    kprintln!("update: {msg}");
                    report(d, &msg);
                    if s.offer.is_some() {
                        notify(d, &format!("{msg} Open Settings > Updates to install it."));
                    }
                }
                Err(e) => kprintln!("update: automatic check failed: {e}"),
            }
        }
    }
}
