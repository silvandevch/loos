//! The system's half of OS updates: the network and disks behind [`loos_update`]. The work is done in a thread; the desktop's
//! loop starts it on behalf of the Updates page, shows what it says, and takes in the result.
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;
use kernel::block::{self, Chunked};
use kernel::tree::System;
use kernel::thread::{self, Class, Job};
use kernel::{conf, kprintln, modules, tree};
use loos_vfs::FileSystem;
use loos_security::hash::sha256;
use loos_shell::desktop::Desktop;
use loos_shell::settings::{UPD_CHECK, UPD_INSTALL, UPD_RESTART};
use loos_update::{self as update, Changes, Esp, File, Installed, Release, VERSION};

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
    /// What is under way, and what it said last.
    job: Option<Job<Outcome>>,
    said: String,
}

/// What came of a job.
enum Outcome {
    /// Looked for a new release: what to tell, and what to offer. `asked`: the user did it.
    Checked { asked: bool, result: Result<(String, Option<(Release, Changes)>), String> },
    /// The release is ready for a restart.
    Installed(Result<String, String>),
    /// After the start: what became of the last update.
    Settled(Vec<String>, bool),
}

static mut STATE: State = State { can_install: false, trial: false, take_loader: false, esp_guid: String::new(), offer: None, settled: false, auto_checked: false, job: None, said: String::new() };

fn state() -> &'static mut State {
    // SAFETY: accessed with the kernel lock held, and no reference is kept while others may have it.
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
            now.files.push((path, thread::outside(|| sha256(&d))));
        }
        thread::pause();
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

/// Hashes what is installed, fetches the newest release's list, and compares. Returns what to tell the user, and the
/// release if something of it is missing here.
fn check(bases: &[String]) -> Result<(String, Option<(Release, Changes)>), String> {
    let now = installed();
    let release = list(bases)?;
    let mut changes = release.compare(&now);
    if !state().can_install {
        // Not hashed: this copy did not start from an installed boot partition.
        (changes.kernel, changes.loader) = (false, false);
    }
    let (newer, files) = (release.newer_than(VERSION), release.files.len());
    kprintln!("update: hashed {} files; {} of {files} in LoOS {} differ", now.files.len(), changes.files.len(), release.version);
    if !newer && (release.version != VERSION || changes.none()) {
        return Ok((format!("LoOS {VERSION} is up to date.{}", if release.version == VERSION { format!(" All {files} system files match the release.") } else { String::new() }), None));
    }
    if !state().can_install {
        let what = if newer { format!("LoOS {} is available", release.version) } else { format!("{} system files differ from the release", changes.files.len()) };
        return Ok((format!("{what}, but this copy cannot update itself: that needs a UEFI install of LoOS."), None));
    }
    let bytes = size(release.bytes(&changes));
    let msg = if newer {
        format!("LoOS {} is available: {} of {files} files are new, {bytes}. {}", release.version, changes.files.len(), release.notes)
    } else {
        let parts = changes.files.len() + changes.boot.len() + usize::from(changes.kernel) + usize::from(changes.loader);
        let what = if parts == 1 { "1 system file is".to_string() } else { format!("{parts} system files are") };
        format!("LoOS {VERSION} is up to date, but {what} damaged or changed. Installing it again repairs that ({bytes} to download).")
    };
    Ok((msg, Some((release, changes))))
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

fn install(release: &Release, changes: &Changes, bases: &[String]) -> Result<String, String> {
    make_permanent()?;
    adopt()?;
    let system = assemble(release, bases, &mut tree::tree(), modules::base(), thread::note)?;
    let said = |e: update::Error| e.message().to_string();
    let kernel = if changes.kernel {
        thread::note(&format!("Downloading the kernel, {}...", size(release.kernel.size)));
        fetch_file(bases, &release.kernel)?
    } else {
        esp().and_then(|mut e| e.kernel()).map_err(said)?
    };
    let loader = release.loader.as_ref().filter(|_| changes.loader).map(|f| fetch_file(bases, f)).transpose()?;
    let modules = system.boot_modules()?;
    esp().and_then(|mut e| e.stage(&kernel, loader.as_deref(), &modules)).map_err(said)?;
    kprintln!("update: staged");
    Ok(format!("LoOS {} is ready. Restart to finish.", release.version))
}

/// Confirms an update this start tried, or cleans up after one that did not work. Returns what to tell the user, and
/// whether an update waits for a restart.
fn settle() -> (Vec<String>, bool) {
    let mut tell = Vec::new();
    let was_trial = state().trial;
    if was_trial {
        tell.push(match make_permanent() {
            Ok(()) => format!("LoOS was updated to {VERSION}."),
            Err(e) => format!("The update could not be kept: {e}"),
        });
        if state().trial {
            return (tell, false);
        }
    }
    if let Err(e) = adopt() {
        // Tried again at the next start, and before the next update.
        kprintln!("update: the boot partition could not get modules: {e}");
    }
    let mut staged = false;
    if state().can_install && !was_trial {
        // A repair or an update that lost power after it had switched the kernel.
        if modules::base() == tree::NEXT {
            if let Err(e) = tree::commit_system(&mut tree::tree()) {
                kprintln!("update: {e}");
            }
        }
        if let Ok(mut e) = esp() {
            if e.discard_failed() {
                if let Err(e) = tree::discard_system(&mut tree::tree()) {
                    kprintln!("update: {e}");
                }
                kprintln!("update: rolled back");
                tell.push(format!("The last update did not start. You are still on LoOS {VERSION}."));
            } else {
                staged = e.staged();
            }
        }
    }
    (tell, staged)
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

/// Waits until nothing is under way, for the end of the desktop. A step that writes the boot partition is not left halfway.
pub(crate) fn stop() {
    if let Some(j) = state().job.take() {
        while !j.stop(1000) {
            kprintln!("update: waiting for its last step");
        }
    }
}

fn start(name: &str, class: Class, work: impl FnOnce() -> Outcome + 'static) {
    state().said.clear();
    state().job = Some(thread::spawn(name, class, work));
}

/// Looks for a new release, if that is allowed.
fn start_check(d: &mut Desktop, asked: bool) -> Result<(), String> {
    d.settings.update.offer = false;
    state().offer = None;
    allowed(d)?;
    let bases = base_urls(d);
    start("update check", if asked { Class::Normal } else { Class::Background }, move || Outcome::Checked { asked, result: check(&bases) });
    Ok(())
}
fn start_install(d: &mut Desktop) -> Result<(), String> {
    allowed(d)?;
    let bases = base_urls(d);
    let (release, changes) = state().offer.clone().ok_or("Check for updates first.")?;
    start("update", Class::Normal, move || Outcome::Installed(install(&release, &changes, &bases)));
    Ok(())
}

/// Called every frame with the time spent on the desktop: does what the Updates page asked for, shows how far it is, and
/// what came of it; confirms or cleans up after an update; and checks by itself when the user opted in. Returns true when
/// the machine should restart.
pub(crate) fn run(d: &mut Desktop, desktop_ms: u32) -> bool {
    let request = core::mem::take(&mut d.settings.update.request);
    if request == UPD_RESTART {
        return true;
    }
    if let Some(job) = &state().job {
        let (note, outcome) = (job.note(), job.take());
        if let Some(o) = outcome {
            state().job = None;
            finish(d, o);
        } else if note != state().said {
            report(d, &note);
            state().said = note;
        }
        return false;
    }
    let refused = match request {
        UPD_CHECK => start_check(d, true),
        UPD_INSTALL => start_install(d),
        _ => Ok(()),
    };
    if let Err(why) = refused {
        kprintln!("update: {why}");
        report(d, &why);
    }
    if state().job.is_some() {
        return false;
    }
    if !state().settled && desktop_ms >= SETTLED_MS {
        state().settled = true;
        start("update check-up", Class::Background, || {
            let (tell, staged) = settle();
            Outcome::Settled(tell, staged)
        });
    } else if !state().auto_checked && desktop_ms >= AUTO_CHECK_MS {
        state().auto_checked = true;
        if !d.settings.update.staged && loos_shell::config::boolean(&d.be, "updates.enabled") {
            if let Err(e) = start_check(d, false) {
                kprintln!("update: automatic check failed: {e}");
            }
        }
    }
    false
}

fn finish(d: &mut Desktop, o: Outcome) {
    match o {
        Outcome::Checked { asked, result: Ok((msg, offer)) } => {
            kprintln!("update: {msg}");
            report(d, &msg);
            d.settings.update.offer = offer.is_some();
            if offer.is_some() && !asked {
                notify(d, &format!("{msg} Open Settings > Updates to install it."));
            }
            state().offer = offer;
        }
        Outcome::Checked { asked: false, result: Err(e) } => kprintln!("update: automatic check failed: {e}"),
        Outcome::Installed(Ok(msg)) => {
            d.settings.update.offer = false;
            d.settings.update.staged = true;
            kprintln!("update: {msg}");
            report(d, &msg);
        }
        Outcome::Checked { result: Err(e), .. } | Outcome::Installed(Err(e)) => {
            kprintln!("update: {e}");
            report(d, &e);
        }
        Outcome::Settled(tell, staged) => {
            for msg in &tell {
                notify(d, msg);
                report(d, msg);
            }
            if staged {
                d.settings.update.staged = true;
                report(d, "An update is ready. Restart to finish.");
            }
        }
    }
}
