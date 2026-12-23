//! The kernel's half of OS updates: the network and disks behind [`loos_update`], driven by the desktop loop
//! (`src/kernel/boot/shellhost.c`) on behalf of the Updates page.

use crate::persist::{self, Disk};
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;
use core::ffi::{c_char, CStr};
use core::sync::atomic::{AtomicBool, Ordering};
use loos_fs::BlockDev;
use loos_shell::desktop::Desktop;
use loos_shell::settings::{UPD_CHECK, UPD_INSTALL, UPD_RESTART};
use loos_update::{self as update, Esp, Release, VERSION};

extern "C" {
    fn loos_net_fetch_raw(url: *const u8, out: *mut u8, cap: usize, out_len: *mut usize, final_url: *mut u8, final_cap: usize, headers: *const u8, max_body: usize) -> i32;
    fn loos_net_last_error(out: *mut u8, cap: usize) -> usize;
    fn shellhost_breathe();
}

static BUSY: AtomicBool = AtomicBool::new(false);

/// Lets the desktop redraw during [`busy`] work; the network pump and the disk call it, and it does nothing otherwise.
pub(crate) fn breathe() {
    if BUSY.load(Ordering::Relaxed) {
        // SAFETY: no reference to the desktop is live inside `busy` (its contract).
        unsafe { shellhost_breathe() }
    }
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
    esp_guid: String,
    offer: Option<Release>,
    settled: bool,
    auto_checked: bool,
}

static mut STATE: State = State { can_install: false, trial: false, esp_guid: String::new(), offer: None, settled: false, auto_checked: false };

fn state() -> &'static mut State {
    // SAFETY: only the single-threaded desktop loop calls in here, and no reference outlives one of those calls.
    unsafe { &mut *core::ptr::addr_of_mut!(STATE) }
}

/// A kernel disk in transfers every controller accepts.
struct Chunked(Disk);
impl BlockDev for Chunked {
    fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> loos_fs::Result<()> {
        for (i, c) in buf.chunks_mut(64 << 10).enumerate() {
            self.0.read_at(offset + ((i as u64) << 16), c)?;
            breathe();
        }
        Ok(())
    }
    fn write_at(&mut self, offset: u64, buf: &[u8]) -> loos_fs::Result<()> {
        for (i, c) in buf.chunks(64 << 10).enumerate() {
            self.0.write_at(offset + ((i as u64) << 16), c)?;
            breathe();
        }
        Ok(())
    }
    fn flush(&mut self) -> loos_fs::Result<()> {
        self.0.flush()
    }
    fn len(&self) -> u64 {
        self.0.len()
    }
}

/// The partition the loader started from.
fn esp() -> Result<Esp<Chunked>, update::Error> {
    for (_, d) in persist::disks() {
        let mut disk = Chunked(d);
        if let Some(base) = update::find_partition(&mut disk, &state().esp_guid) {
            return Esp::mount(disk, base);
        }
    }
    Err(update::Error::NoEsp)
}

fn fetch(url: &str, limit: usize) -> Result<Vec<u8>, String> {
    let url = format!("{url}\0");
    let mut buf = Vec::new();
    buf.try_reserve_exact(limit).map_err(|_| "Not enough memory for the download.".to_string())?;
    buf.resize(limit, 0);
    let (mut len, mut fin) = (0usize, vec![0u8; 256]);
    // SAFETY: `url` is NUL-terminated and the buffers have the stated sizes.
    let rc = unsafe { loos_net_fetch_raw(url.as_ptr(), buf.as_mut_ptr(), limit, &mut len, fin.as_mut_ptr(), fin.len(), core::ptr::null(), limit) };
    match rc {
        1 => {
            buf.truncate(len);
            Ok(buf)
        }
        0 => Err("No network connection.".to_string()),
        _ => {
            let mut why = [0u8; 120];
            // SAFETY: writable for its length.
            let n = unsafe { loos_net_last_error(why.as_mut_ptr(), why.len()) };
            Err(format!("Download failed: {}", core::str::from_utf8(&why[..n]).unwrap_or("unknown error")))
        }
    }
}

fn base_url(d: &Desktop) -> String {
    let mirror = loos_shell::config::get(&d.be, "updates.mirror");
    let url = if mirror.is_empty() { update::DEFAULT_URL } else { &mirror };
    url.trim_end_matches('/').to_string()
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

/// Fetches and verifies the server's manifest; keeps it when it is newer. Returns what to tell the user.
///
/// # Safety
/// `d` is the running desktop and the caller holds no reference to it.
unsafe fn check(d: *mut Desktop) -> Result<String, String> {
    let url = {
        // SAFETY: per contract; dropped before the fetch.
        let d = unsafe { &mut *d };
        d.settings.update.offer = false;
        state().offer = None;
        allowed(d)?;
        format!("{}/latest.txt", base_url(d))
    };
    let manifest = busy(|| fetch(&url, 64 << 10))?;
    // SAFETY: per contract.
    let d = unsafe { &mut *d };
    let release = update::open(&manifest, update::RELEASE_KEY).map_err(|e| e.message().to_string())?;
    if !release.newer_than(VERSION) {
        return Ok(format!("LoOS {VERSION} is up to date."));
    }
    let mut msg = format!("LoOS {} is available. {}", release.version, release.notes);
    if state().can_install {
        d.settings.update.offer = true;
        state().offer = Some(release);
    } else {
        msg = format!("LoOS {} is available, but this copy cannot update itself: that needs a UEFI install of LoOS.", release.version);
    }
    Ok(msg)
}

fn make_permanent() -> Result<(), String> {
    if state().trial {
        esp().and_then(|mut e| e.commit()).map_err(|e| e.message().to_string())?;
        state().trial = false;
        crate::lin::say("update: committed\n");
    }
    Ok(())
}

/// # Safety
/// As [`check`].
unsafe fn install(d: *mut Desktop) -> Result<String, String> {
    let base = {
        // SAFETY: per contract; dropped before the download.
        let d = unsafe { &*d };
        allowed(d)?;
        base_url(d)
    };
    make_permanent()?;
    let release = state().offer.as_ref().ok_or("Check for updates first.")?;
    busy(|| {
        let kernel = fetch(&format!("{base}/{}", release.path), release.size + 1)?;
        release.check(&kernel).map_err(|e| e.message().to_string())?;
        esp().and_then(|mut e| e.stage(&kernel)).map_err(|e| e.message().to_string())
    })?;
    // SAFETY: per contract.
    let d = unsafe { &mut *d };
    d.settings.update.offer = false;
    d.settings.update.staged = true;
    crate::lin::say("update: staged\n");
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
///
/// # Safety
/// `cmdline` is NUL-terminated.
#[no_mangle]
pub unsafe extern "C" fn loos_update_init(cmdline: *const c_char) {
    // SAFETY: per contract.
    let cmdline = unsafe { CStr::from_ptr(cmdline) }.to_str().unwrap_or("");
    let has = |w: &str| cmdline.split(' ').any(|t| t == w);
    let s = state();
    s.esp_guid = cmdline.split(' ').find_map(|t| t.strip_prefix("loos.espguid=")).unwrap_or("").to_string();
    s.can_install = has("loos.ab=1") && !has("installer") && !s.esp_guid.is_empty();
    s.trial = s.can_install && has("loos.trial=1");
}

/// Does what the Updates page asked for, if anything. This blocks on the network; the host calls it after presenting
/// the frame that shows "Checking...". Returns 1 when the machine should restart.
///
/// # Safety
/// `d` is the running desktop or null.
#[no_mangle]
pub unsafe extern "C" fn loos_update_run(d: *mut Desktop) -> i32 {
    // SAFETY: per contract.
    if d.is_null() {
        return 0;
    }
    // SAFETY: per contract; no reference outlives this statement.
    let request = core::mem::take(unsafe { &mut (*d).settings.update.request });
    let result = match request {
        // SAFETY: the running desktop, no reference held.
        UPD_CHECK => unsafe { check(d) },
        UPD_INSTALL => unsafe { install(d) },
        UPD_RESTART => return 1,
        _ => return 0,
    };
    let msg = result.unwrap_or_else(|e| e);
    crate::lin::say(&format!("update: {msg}\n"));
    // SAFETY: the blocking work is over.
    report(unsafe { &mut *d }, &msg);
    0
}

/// Called every frame with the time spent on the desktop: confirms or cleans up after an update, and checks
/// automatically when the user opted in.
///
/// # Safety
/// `d` is the running desktop or null.
#[no_mangle]
pub unsafe extern "C" fn loos_update_background(desk: *mut Desktop, desktop_ms: u32) {
    // SAFETY: per contract.
    let Some(d) = (unsafe { desk.as_mut() }) else { return };
    let s = state();
    if !s.settled && desktop_ms >= SETTLED_MS {
        s.settled = true;
        if s.trial {
            let msg = match make_permanent() {
                Ok(()) => format!("LoOS was updated to {VERSION}."),
                Err(e) => format!("The update could not be kept: {e}"),
            };
            notify(d, &msg);
            report(d, &msg);
        } else if s.can_install {
            if let Ok(mut e) = esp() {
                if e.discard_failed() {
                    let msg = format!("The last update did not start. You are still on LoOS {VERSION}.");
                    crate::lin::say("update: rolled back\n");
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
                    crate::lin::say(&format!("update: {msg}\n"));
                    report(d, &msg);
                    if s.offer.is_some() {
                        notify(d, &format!("{msg} Open Settings > Updates to install it."));
                    }
                }
                Err(e) => crate::lin::say(&format!("update: automatic check failed: {e}\n")),
            }
        }
    }
}
