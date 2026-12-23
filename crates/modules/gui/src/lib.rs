//! The LoOS desktop as a module: it takes the screen from the kernel's console, feeds the shell (`loos-shell`) with input,
//! files, processes and sound, and gives the screen back when it is closed.
//!
//! `main` is everything a user sees: the installer or the recovery screen on such media, the sign-in screen on an
//! installed system, then the desktop, until it is told to stop (`loos gui stop`, `loos module unload gui`).
#![no_std]
extern crate alloc;

mod splash;
mod tasks;
pub mod update;

use alloc::ffi::CString;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::cell::UnsafeCell;
use core::ffi::{c_char, c_void};
use kernel::conf::SaveError;
use kernel::console::Video;
use kernel::input::{self, MOUSE};
use kernel::log::now_ms;
use kernel::services::{self, Breathe, BREATHE, DRIVERS, INSTALLER, PROGRAMS, SOUND};
use kernel::{auth, cli, conf, console, kprintln, modules, power, signing, stat, tree};
use loos_shell::backend::{DriverRow, F_DRIVERS_FIX, F_DRIVERS_QUERY, F_NET_OFF_GET};
use loos_shell::desktop::{self as desk, Desktop};
use loos_shell::draw::Rect;
use splash::Splash;

extern "C" {
    fn time_us() -> u64;
    fn rtc_time(hour: *mut i32, minute: *mut i32, second: *mut i32);
    fn rtc_unix() -> u64;
    fn kalloc(size: u64, align: u64) -> *mut u8;
    fn kfree(p: *mut u8);
}

const NAME: &str = "gui";
/// The session-only setting behind "Allow unsigned drivers"; the kernel's signing policy is what counts.
const UNSIGNED: &str = "drivers.allow_unsigned";

struct State {
    video: Option<Video>,
    /// Memory the shell asked for: its surfaces.
    surfaces: Vec<*mut u8>,
    /// Who signed in; None on a live system.
    user: Option<String>,
    clock: (i32, i32),
    clock_at: Option<u32>,
    breathed: u32,
    /// What the unsigned-driver switch last said, to tell a change there from one on the console.
    unsigned: bool,
}
struct Slot(UnsafeCell<State>);
// SAFETY: modules run on the boot CPU's main loop only.
unsafe impl Sync for Slot {}
static STATE: Slot = Slot(UnsafeCell::new(State { video: None, surfaces: Vec::new(), user: None, clock: (12, 0), clock_at: None, breathed: 0, unsigned: false }));
fn state() -> &'static mut State {
    // SAFETY: see the Sync impl; references are not kept across calls.
    unsafe { &mut *STATE.0.get() }
}

/// The one desktop.
fn d() -> &'static mut Desktop {
    // SAFETY: a valid all-zero object before its first use; references are not kept across calls.
    unsafe { &mut *desk::desktop_instance() }
}
fn c(s: &str) -> CString {
    CString::new(s.replace('\0', " ")).unwrap_or_default()
}

/// Memory for the desktop's surfaces, given back by [`close`].
///
/// # Safety
/// None: it only allocates. The type is the shell's.
pub unsafe extern "C" fn alloc_surface(n: usize, _: *mut c_void) -> *mut c_void {
    // SAFETY: allocation only.
    let p = unsafe { kalloc(n as u64, 4096) };
    if !p.is_null() {
        state().surfaces.push(p);
    }
    p.cast()
}
unsafe extern "C" fn log(line: *const c_char, _: *mut c_void) {
    // SAFETY: a NUL-terminated line from the shell.
    kprintln!("{}", unsafe { core::ffi::CStr::from_ptr(line) }.to_string_lossy());
}

// ---------------------------------------------------------------- frames

fn feed_inputs() {
    for _ in 0..48 {
        let Some(e) = input::poll() else { break };
        // SAFETY: the running desktop.
        unsafe {
            if e.ty == MOUSE {
                desk::desktop_pointer(d(), e.dx, e.dy, e.buttons);
            } else {
                desk::desktop_key(d(), e.key, e.ch, e.mods, e.down);
            }
        }
    }
}

/// Day, month and year of a Unix time (Howard Hinnant's algorithm).
fn civil(unix: u64) -> (i32, i32, i32) {
    let z = (unix / 86400) as i64 + 719_468;
    let (era, doe) = (z / 146_097, z % 146_097);
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    ((doy - (153 * mp + 2) / 5 + 1) as i32, month as i32, (yoe + era * 400 + i64::from(month <= 2)) as i32)
}

fn read_clock() {
    let (mut h, mut m, mut s) = (0, 0, 0);
    // SAFETY: the CMOS clock into locals.
    let date = unsafe {
        rtc_time(&mut h, &mut m, &mut s);
        civil(rtc_unix())
    };
    state().clock = (h, m);
    // SAFETY: the running desktop.
    unsafe { desk::desktop_set_date(d(), date.0, date.1, date.2) };
}

fn show(r: Rect) {
    if let (Some(v), true) = (state().video, r.w > 0) {
        // SAFETY: monotonic clock.
        let t = unsafe { time_us() };
        v.present(r.x, r.y, r.w, r.h);
        // SAFETY: as above.
        stat::add_gpu_ns(unsafe { time_us() }.saturating_sub(t) * 1000);
    }
}

fn poll_sound() {
    if let Some(s) = SOUND.get() {
        s.poll();
    }
}

/// One frame: sound, input, apps, repaint of what changed; then everything that is not the desktop's.
fn frame() {
    poll_sound();
    feed_inputs();
    let now = now_ms();
    if state().clock_at.is_none_or(|t| now.wrapping_sub(t) > 1000) {
        state().clock_at = Some(now);
        read_clock();
    }
    let (h, m) = state().clock;
    // SAFETY: the running desktop.
    show(unsafe {
        desk::desktop_tick(d(), now, h, m);
        desk::desktop_render(d())
    });
    services::background();
}

/// Input, sound and the network card are polled, so sleep in short steps between frames: about 1 ms while the user is
/// typing or moving the mouse (the controller hands over one byte at a time), 8 ms otherwise (sound runs 85 ms ahead).
fn idle() {
    kernel::idle_us(if now_ms().wrapping_sub(input::last_ms()) < 200 { 1000 } else { 8000 });
}

/// Called from inside the updater's blocking downloads and disk writes: keeps the pointer and the screen alive. Only motion
/// is delivered; a click or key here could start a second request inside the first.
struct Keeper;
static KEEPER: Keeper = Keeper;
impl Breathe for Keeper {
    fn breathe(&self) {
        if !update::is_busy() || state().video.is_none() || now_ms().wrapping_sub(state().breathed) < 30 {
            return;
        }
        poll_sound();
        for _ in 0..48 {
            let Some(e) = input::poll() else { break };
            if e.ty == MOUSE {
                // SAFETY: `busy` promises that nothing holds the desktop.
                unsafe { desk::desktop_pointer(d(), e.dx, e.dy, 0) };
            }
        }
        // SAFETY: as above.
        show(unsafe { desk::desktop_render(d()) });
        state().breathed = now_ms(); // 30 ms of work between frames, however long a frame took
    }
}

/// Lets a new screen lay itself out, and logs what it drew.
fn settle(what: &str, v: &Video) {
    // SAFETY: the running desktop; the buffer is w * h pixels.
    unsafe {
        for _ in 0..2 {
            desk::desktop_tick(d(), 0, 12, 0);
            desk::desktop_render_all(d());
        }
        let base = desk::desktop_theme_desktop(d());
        let px = core::slice::from_raw_parts(v.back, (v.w * v.h) as usize);
        let drawn = px.iter().filter(|p| **p != base).count() * 100 / px.len();
        kprintln!("{what}: {} windows at {}x{}, UI scale {}%, {drawn}% of the screen drawn", desk::desktop_window_count(d()), v.w, v.h, desk::desktop_scale_pct(d()));
    }
}

fn apply(config: &str) {
    // SAFETY: the running desktop, a NUL-terminated string.
    unsafe { desk::desktop_apply_config(d(), c(config).as_ptr()) };
}

// ---------------------------------------------------------------- settings, power, programs

/// Settings changed: writes the `[shell]` slot of the configuration area.
fn save_settings() {
    let mut text = [0u8; 2048];
    // SAFETY: the running desktop, a buffer of this size.
    let n = unsafe { desk::desktop_take_config(d(), text.as_mut_ptr().cast(), text.len()) };
    if n <= 0 {
        return;
    }
    match conf::save_settings(&text[..n as usize]) {
        Ok(()) => kprintln!("config: settings saved"),
        Err(SaveError::Live) => kprintln!("config: live system, settings kept for this session"),
        Err(e) => kprintln!("config: settings NOT saved ({e:?})"),
    }
}

/// Restart (1) or Shut down (2) from Start: settings are written first.
fn power_request(what: i32) {
    if what != 0 {
        save_settings();
        if what == 1 {
            power::restart();
        }
        power::off();
    }
}

/// Runs what the desktop asked for, full screen, until it exits.
fn run_launch(v: &Video) {
    let mut cmd = alloc::vec![0u8; 4096];
    // SAFETY: the running desktop, a buffer of this size.
    let n = unsafe { desk::desktop_take_launch(d(), cmd.as_mut_ptr().cast(), cmd.len()) };
    if n <= 0 {
        return;
    }
    let argv: Vec<String> = String::from_utf8_lossy(&cmd[..n as usize]).lines().filter(|l| !l.is_empty()).map(String::from).collect();
    kprintln!("compat: starting {}", argv.last().map_or("", String::as_str));
    if PROGRAMS.get().is_none() {
        if let Err(e) = modules::load("linux") {
            kprintln!("compat: {e}");
            d().tell("Programs cannot run", &e.to_string());
        }
    }
    let status = PROGRAMS.get().map_or(-1, |p| p.run(argv, v));
    tree::forget_unlinked();
    kprintln!("compat: program ended, status {status}");
    input::reset(); // the program drove the keyboard itself
    // SAFETY: the running desktop.
    unsafe { desk::desktop_launch_finished(d(), status) };
    tree::save();
    show(Rect::new(0, 0, v.w, v.h));
}

/// The terminal's `loos` command. Colour codes are for the console.
fn system_command(line: &str) -> String {
    let admin = state().user.as_ref().is_none_or(|u| auth::is_admin(u));
    let out = cli::command(line, cli::Caller { admin, in_gui: true });
    let mut plain = String::new();
    let mut rest = out.as_str();
    while let Some((before, after)) = rest.split_once("\x1b[") {
        plain.push_str(before);
        rest = after.split_once('m').map_or("", |s| s.1);
    }
    plain + rest
}

/// Keeps the desktop's unsigned-driver switch and the kernel's policy the same, and shows a warning on top of everything
/// while signing is off or something unsigned runs.
fn sync_signing() {
    let off = !signing::required();
    let wanted = loos_shell::config::boolean(&d().be, UNSIGNED);
    if wanted != state().unsigned && wanted != off {
        let admin = state().user.as_ref().is_none_or(|u| auth::is_admin(u));
        if !wanted {
            signing::enable();
        } else if !admin {
            d().tell("Not allowed", "Only an administrator can turn off module signing.");
        } else if let Err(why) = signing::disable() {
            d().tell("Not possible", why);
        }
    }
    let off = !signing::required();
    if wanted != off {
        apply(if off { "drivers.allow_unsigned=1\n" } else { "drivers.allow_unsigned=0\n" });
    }
    state().unsigned = off;
    let names = modules::unsigned();
    d().set_warning(&match (off, names.is_empty()) {
        (true, _) => "Module signing is OFF until the next start".to_string(),
        (_, false) => alloc::format!("Running without a signature: {}", names.join(", ")),
        _ => String::new(),
    });
}

fn put(dst: &mut [u8], s: &str) {
    let n = s.len().min(dst.len().saturating_sub(1));
    dst[..n].copy_from_slice(&s.as_bytes()[..n]);
    if let Some(end) = dst.get_mut(n) {
        *end = 0;
    }
}

unsafe extern "C" fn drivers_query(_: *mut c_void, out: *mut DriverRow, max: i32, summary: *mut u8, cap: usize) -> i32 {
    let Some(m) = DRIVERS.get() else { return 0 };
    let rows = m.rows();
    for (i, r) in rows.iter().take(max.max(0) as usize).enumerate() {
        let mut o = DriverRow { status: r.status, ..DriverRow::EMPTY };
        put(&mut o.headline, &r.headline);
        put(&mut o.detail, &r.detail);
        put(&mut o.action, &r.action);
        // SAFETY: the caller has room for `max` rows.
        unsafe { out.add(i).write(o) };
    }
    if !summary.is_null() {
        // SAFETY: the caller's buffer of `cap` bytes.
        put(unsafe { core::slice::from_raw_parts_mut(summary, cap) }, &m.summary());
    }
    rows.len() as i32
}
unsafe extern "C" fn drivers_fix(_: *mut c_void) -> i32 {
    DRIVERS.get().map_or(-1, |m| m.fix())
}

unsafe extern "C" fn set_volume(volume: i32, muted: bool) {
    if let Some(s) = SOUND.get() {
        s.volume(volume, muted);
    }
}
unsafe extern "C" fn chime() {
    if let Some(s) = SOUND.get() {
        s.chime();
    }
}

// ---------------------------------------------------------------- the screens

/// Whether the module was asked to close.
fn stopping() -> bool {
    modules::stopping(NAME)
}

/// The installer module, loaded when its screens are needed. None: the reason is on the log.
fn installer() -> Option<&'static services::Installer> {
    if let Err(e) = modules::load("installer") {
        kprintln!("module: {e}");
    }
    INSTALLER.get()
}

/// Returns true when the user chose to try LoOS without installing.
fn installer_screen(v: &Video, scale: i32, test: bool) -> bool {
    let Some(i) = installer() else { return true };
    // SAFETY: the installer's constants, which stay while it is loaded.
    if !unsafe { desk::desktop_init_installer(d(), v.back, v.w, v.h, scale, alloc_surface, core::ptr::null_mut(), i.wizard.cast()) } {
        return true;
    }
    settle("installer", v);
    show(Rect::new(0, 0, v.w, v.h));
    if test {
        return false;
    }
    input::reset();
    // SAFETY: the running desktop.
    while !unsafe { desk::desktop_installer_wants_live(d()) } && !stopping() {
        frame();
        idle();
    }
    true
}

fn recovery_screen(v: &Video, scale: i32, test: bool) {
    let Some(i) = installer() else { return };
    // SAFETY: as above.
    if !unsafe { desk::desktop_init_recovery(d(), v.back, v.w, v.h, scale, alloc_surface, core::ptr::null_mut(), i.recovery) } {
        return;
    }
    settle("recovery", v);
    show(Rect::new(0, 0, v.w, v.h));
    if test {
        return;
    }
    input::reset();
    while !stopping() {
        frame();
        // SAFETY: the running desktop.
        unsafe { desk::desktop_recovery_run(d()) };
        idle();
    }
}

/// The sign-in screen; true once somebody signed in (always in a test, after trying the stored account).
fn sign_in(v: &Video, scale: i32, accounts: &str, test: bool) -> bool {
    // SAFETY: the desktop copies the accounts.
    if !unsafe { desk::desktop_init_login(d(), v.back, v.w, v.h, scale, alloc_surface, core::ptr::null_mut(), c(accounts).as_ptr(), 10_000) } {
        kprintln!("login: the sign-in screen could not start");
        return false;
    }
    [conf::config(), conf::settings()].into_iter().flatten().for_each(|t| apply(&t)); // the chosen look
    settle("login", v);
    show(Rect::new(0, 0, v.w, v.h));
    if test {
        if let Some((user, password)) = conf::arg("login.test").and_then(|t| t.split_once(':')) {
            // SAFETY: NUL-terminated strings.
            let attempt = |p: &str, ms| unsafe { desk::desktop_login_try(d(), c(user).as_ptr(), c(p).as_ptr(), ms) };
            kprintln!("{}", if attempt("definitely-not-the-password", 1000) == 1 { "login: wrong password rejected" } else { "login: WRONG PASSWORD ACCEPTED" });
            if attempt(password, 2000) == 0 {
                kprintln!("login: ok {user}");
            } else {
                kprintln!("login: correct password refused");
            }
        }
        return conf::flag("loos.settest"); // settings boot test: goes on into the desktop
    }
    input::reset();
    let mut name = [0u8; 32];
    // SAFETY: a buffer of this size.
    while !unsafe { desk::desktop_login_done(d(), name.as_mut_ptr().cast(), name.len()) } {
        if stopping() {
            return false;
        }
        frame();
        idle();
    }
    let name = String::from_utf8_lossy(&name).trim_end_matches('\0').to_string();
    kprintln!("login: signed in as {name}");
    state().user = Some(name);
    true
}

/// Starts the desktop on the system's files. False when the screen cannot be used.
fn start_desktop(v: &Video, scale: i32) -> bool {
    desk::set_system_vfs(tree::tree(), tree::fs_name());
    // SAFETY: the screen's buffer; surfaces are ours.
    if !unsafe { desk::desktop_init(d(), v.back, v.w, v.h, scale, alloc_surface, core::ptr::null_mut()) } {
        return false;
    }
    tasks::install(d());
    d().be.funcs[F_DRIVERS_QUERY] = (drivers_query as *const ()).cast_mut().cast();
    d().be.funcs[F_DRIVERS_FIX] = (drivers_fix as *const ()).cast_mut().cast();
    let get = d().be.funcs[F_NET_OFF_GET];
    if !get.is_null() {
        // SAFETY: that slot holds `bool (*)(void *user)` per the ShellBackend contract; it is taken back in `main`.
        unsafe { lkm_net::set_switch(Some((core::mem::transmute::<*mut c_void, unsafe extern "C" fn(*mut c_void) -> bool>(get), d().be.user))) };
    }
    loos_shell::apps::term::set_system_command(Some(system_command));
    update::init();
    if let Some(t) = conf::config() {
        apply(&t);
    }
    if let Some(t) = conf::settings() {
        kprintln!("config: settings slot:\n{}", t.trim_end());
        apply(&t); // the user's settings win
    }
    sync_signing();
    save_settings(); // records the state at the start: nothing applied so far is written again
    if let Some(kv) = conf::arg("loos.settest").filter(|kv| !kv.is_empty()) {
        apply(&alloc::format!("{kv}\n")); // boot test: change one setting as Settings would, then save
        save_settings();
    }
    if let Some(s) = SOUND.get() {
        // SAFETY: a NUL-terminated name; the functions look for the card each time.
        unsafe { desk::desktop_set_audio(d(), c(&s.name()).as_ptr(), Some(set_volume), Some(chime)) };
    }
    if let Some(look) = conf::arg("loos.look") {
        // SAFETY: a NUL-terminated string.
        unsafe { desk::desktop_apply_look(d(), c(look).as_ptr()) };
    }
    if let Some(n) = conf::arg("loos.night") {
        apply(&alloc::format!("ui.night={n}\n"));
    }
    if let Some(script) = conf::arg("loos.files") {
        loos_shell::backend_mem::file_script(&d().be, script, &mut kernel::log::say); // boot test: what Files would do
    }
    settle("desktop", v);
    true
}

fn run_desktop(v: &Video) {
    input::reset();
    BREATHE.set(Some(&KEEPER));
    for problem in modules::take_failures() {
        d().tell("A module did not load", &problem);
    }
    kprintln!("desktop: running ({})", if input::has_mouse() { "mouse+keyboard" } else { "keyboard only" });
    let (started, mut saved) = (now_ms(), now_ms());
    while !stopping() {
        // SAFETY: monotonic clock.
        let t0 = unsafe { time_us() }; // everything but the pause below is the kernel's (PID 1) CPU time
        frame();
        run_launch(v);
        // SAFETY: the running desktop; nothing holds it here.
        unsafe {
            power_request(desk::desktop_take_power(d()));
            if update::run(d()) {
                power_request(1); // after `frame`, so "Checking..." is on screen while it works
            }
            update::background(d(), now_ms().wrapping_sub(started));
        }
        sync_signing();
        if now_ms().wrapping_sub(saved) >= 1000 {
            saved = now_ms(); // at most one write a second
            save_settings();
            tree::save();
        }
        // SAFETY: monotonic clock.
        stat::add_cpu_ns(unsafe { time_us() }.saturating_sub(t0) * 1000);
        idle();
    }
    save_settings();
    tree::save();
    BREATHE.set(None);
}

fn screens(v: &Video) {
    let (test, safe) = (conf::flag("loos.test"), conf::flag("safemode"));
    let scale = match conf::arg("scale").and_then(|s| s.parse().ok()).filter(|s| *s > 0) {
        _ if safe => 100,
        Some(s) => s,
        None => desk::desktop_auto_scale(v.w, v.h),
    };
    // SAFETY: a log function that stays while the module is loaded.
    unsafe { desk::desktop_set_log(d(), Some(log), core::ptr::null_mut()) };
    if !safe {
        let mut s = Splash::start(v, scale);
        s.progress(60, "Starting the desktop");
        s.progress(100, "Ready");
    }
    let copy = || {
        // SAFETY: the screen's buffer.
        unsafe { core::slice::from_raw_parts(v.back, (v.w * v.h) as usize) }.to_vec()
    };
    let mut before = (!test).then(copy);
    if conf::flag("recovery") {
        return recovery_screen(v, scale, test);
    }
    if conf::flag("installer") {
        if !installer_screen(v, scale, test) || stopping() {
            return;
        }
        before = (!test).then(copy);
    } else if let Some(accounts) = conf::accounts() {
        if !sign_in(v, scale, &accounts, test) {
            return;
        }
        before = (!test).then(copy);
    }
    if !start_desktop(v, scale) {
        return kprintln!("desktop: failed to start");
    }
    if let Some(path) = conf::arg("loos.open").filter(|p| !p.is_empty()) {
        kprintln!("desktop: opening {path}");
        // SAFETY: a NUL-terminated string.
        unsafe { desk::desktop_open_path(d(), c(path).as_ptr()) };
        run_launch(v);
    }
    if let Some(what) = conf::arg("loos.power") {
        // SAFETY: as above.
        unsafe {
            desk::desktop_run_target(d(), c(&alloc::format!("power:{what}")).as_ptr());
            power_request(desk::desktop_take_power(d()));
        }
    }
    match before {
        Some(old) => splash::fade(v, &old, 400),
        None => return show(Rect::new(0, 0, v.w, v.h)), // a test: the first frame was the point
    }
    kprintln!("LoOS kernel: desktop up");
    run_desktop(v);
}

/// Ends the desktop, whoever started it: takes back everything that points at it, then its memory.
pub fn close() {
    // SAFETY: nothing uses the desktop from here on.
    unsafe {
        lkm_net::set_switch(None);
        desk::shutdown(desk::desktop_instance());
        state().surfaces.drain(..).for_each(|p| kfree(p));
    }
}

fn main(_: &str) -> i32 {
    let Some(v) = console::take() else {
        kprintln!("desktop: there is no screen it could use");
        return 1;
    };
    state().video = Some(v);
    screens(&v);
    close();
    loos_shell::apps::term::set_system_command(None);
    (state().video, state().user, state().clock_at) = (None, None, None);
    if INSTALLER.get().is_some() {
        let _ = modules::unload("installer");
    }
    console::release();
    0
}

fn init() -> Result<(), String> {
    Ok(())
}
fn exit() -> Result<(), String> {
    Ok(())
}

kernel::module!(init, exit, main);
