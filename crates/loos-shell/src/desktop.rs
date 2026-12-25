//! The whole LoOS desktop as one portable object (was `src/shell/desktop.c`): compositor, window manager, taskbar,
//! launcher and the built-in apps drawing into a caller-owned back buffer. No hardware access: the kernel feeds PS/2
//! input and presents the back buffer; host tests feed scripted input. The `desktop_*` C entry points at the bottom are
//! the only surface the kernel host (`crates/modules/gui`) sees.
#![allow(missing_docs, clippy::missing_safety_doc)]

use crate::apphost::{AppWindow, FrameFn};
use crate::backend::{cfg_set_bool, cfg_set_int, ShellBackend};
use crate::backend_mem::MemBackend;
use crate::compositor::{Compositor, MOD_ALT, MOD_CTRL, MOD_SHIFT, MOD_SUPER, WF_NOCHROME, WF_NORESIZE, WF_NOTASKBAR, WF_TOPMOST};
use crate::draw::Rect;
use crate::ffi::{c_bytes, Fb};
use crate::filemgr::ShellFilemgr;
use crate::installer::{ShellInstBackend, ShellInstaller};
use crate::inventory::{ShellInventory, ShellItem, ITEM_SETTING};
use crate::launcher::ShellLauncher;
use crate::session::{ShellAccounts, ShellLogin, ShellSession};
use crate::settings::ShellSettings;
use crate::taskbar::{ShellTaskbar, QS_BRIGHTNESS, QS_MUTE, QS_SETTINGS, QS_VOLUME};
use crate::taskmon::ShellTaskmon;
use crate::ui::UiCtx;
use crate::wm::ShellWm;
use alloc::boxed::Box;
use core::ffi::{c_char, c_void};
use core::mem::MaybeUninit;

// desktop menu codes
const DM_PERSONALIZE: u16 = 1;
const DM_LOOKS: u16 = 2;
const DM_FILES: u16 = 3;
const DM_TASKS: u16 = 4;
const DM_TILE: u16 = 5;
const DM_SHOW_DESKTOP: u16 = 6;
const DM_ICONS: u16 = 7;
const DM_ICON_SIZE: u16 = 8;
const DM_REFRESH: u16 = 9;
const DM_NEW_FOLDER: u16 = 10;
const DM_NEW_TEXT: u16 = 11;
const DM_SORT: u16 = 12;
const PM_RESTART: u16 = 1;
const PM_OFF: u16 = 2;
const IM_OPEN: u16 = 1;
const IM_RENAME: u16 = 2;
const IM_DELETE: u16 = 3;
const IM_WALLPAPER: u16 = 4;
// window menu codes
const WM_MAXIMIZE: u16 = 1;
const WM_MINIMIZE: u16 = 2;
const WM_SNAP_L: u16 = 3;
const WM_SNAP_R: u16 = 4;
const WM_TOP: u16 = 5;
const WM_NEXT_DESKTOP: u16 = 6;
const WM_CLOSE: u16 = 7;

/// `desktop_take_power` values.
pub const POWER_RESTART: i32 = 1;
pub const POWER_OFF: i32 = 2;

pub const MODE_NORMAL: i32 = 0;
pub const MODE_INSTALLER: i32 = 1;
pub const MODE_LOGIN: i32 = 2;
pub const MODE_RECOVERY: i32 = 3;

/// App slots: index into [`Desktop::aw`], [`Desktop::surf`] and [`Desktop::app`].
pub(crate) const A_FILES: usize = 0;
pub(crate) const A_SETTINGS: usize = 1;
const A_TASKS: usize = 2;
const A_NOTEPAD: usize = 3;
const A_TERM: usize = 4;
const A_CALC: usize = 5;
const A_BROWSER: usize = 6;
const A_STORE: usize = 7;
const NAPPS: usize = 8;

pub type AllocFn = unsafe extern "C" fn(usize, *mut c_void) -> *mut c_void;
pub type LogFn = unsafe extern "C" fn(*const c_char, *mut c_void);

/// What the installer window callback receives: the wizard state and whether it was opened from the live desktop.
/// All-zero is valid (no wizard state).
pub struct InstallerHost {
    pub inst: *mut ShellInstaller,
    pub live: bool,
}

/// All desktop state. Zero is a valid initial value (the kernel keeps one in `.bss`); the only non-POD field is
/// `mem`, an `Option<Box<_>>` whose all-zero pattern is `None`.
pub struct Desktop {
    pub mode: i32,
    pub installer: ShellInstaller,
    /// See [`Desktop::set_warning`].
    warning: Option<alloc::string::String>,
    /// The recovery screen (recovery media only); it borrows the installer's window and backdrop.
    pub recovery: Option<alloc::boxed::Box<crate::recovery::Recovery>>,
    pub aw_installer: AppWindow,
    /// Client surface for the installer opened from the live desktop (the boot wizard uses `surf[A_FILES]`).
    pub inst_surf: *mut u32,
    /// Callback argument for `aw_installer` (`InstallerHost`; plain data so zero is valid).
    pub installer_host: InstallerHost,
    pub accounts: ShellAccounts,
    pub session: ShellSession,
    pub login: ShellLogin,
    pub aw_login: AppWindow,
    pub comp: Compositor,
    pub wm: ShellWm,
    pub inv: ShellInventory,
    pub launcher: ShellLauncher,
    pub taskbar: ShellTaskbar,
    pub mem: Option<Box<MemBackend>>,
    pub be: ShellBackend,
    pub settings: ShellSettings,
    pub files: ShellFilemgr,
    pub tasks: ShellTaskmon,
    pub fb: Fb,
    pub aw: [AppWindow; NAPPS],
    pub surf: [*mut u32; NAPPS],
    pub app: [*mut c_void; NAPPS],
    pub alloc: Option<AllocFn>,
    pub alloc_aux: *mut c_void,
    pub mx: i32,
    pub my: i32,
    pub buttons: u32,
    pub log: Option<LogFn>,
    pub aux: *mut c_void,
    /// `settings.changes` last seen by [`Desktop::sync_look`].
    pub seen_changes: i32,
    pub night: i32,
    /// Windows of programs outside the shell ([`crate::hosted`]). Boxed so all-zero is `None`.
    pub hosted: Option<Box<alloc::vec::Vec<crate::hosted::Hosted>>>,
    /// Modifiers held on the evdev keyboard path ([`Desktop::key_evdev`]): `MOD_*` bits.
    pub evdev_mods: u32,
    /// Super is held and no other key was pressed since: releasing it opens Start (Super+arrow must not).
    pub super_alone: bool,
    /// Lock key states the shell tracks for their indicator (Num Lock starts on, as the driver's does).
    pub caps_on: bool,
    /// The media popup and the session it shows.
    pub media: crate::media::Media,
    pub num_off: bool,
    /// The `[shell]` text last handed to the host by [`Desktop::take_config`]. Boxed so all-zero is `None`
    /// (guaranteed for `Option<Box<_>>`; a zeroed `Option<Vec<_>>` is not `None`: Vec keeps its niche in the capacity).
    pub cfg_saved: Option<Box<alloc::vec::Vec<u8>>>,
    /// Overlay-only damage (an opening/moving context menu): draws overlays over already
    /// valid back-buffer pixels without repainting the scene beneath.
    pub overlay_damage: crate::draw::Damage,
    /// Desktop icons ([`crate::deskicons`]).
    pub icons: crate::deskicons::DeskIcons,
    /// When the tray next asks the backend for audio and battery.
    pub tray_poll: u32,
    /// When the Task Manager next re-reads real processes and sockets.
    pub tm_poll: u32,
    /// Where on the screen a program's GPU picture is new.
    pub gpu_news: Rect,
    /// When the progress of jobs was last looked at.
    pub work_shown: u32,
    /// The low-battery warning was shown for this discharge.
    pub bat_warned: bool,
    /// The volume indicator and clipboard history ([`crate::popups`]).
    pub pops: crate::popups::Popups,
    /// The picture wallpaper, fitted to the screen (`comp.wall_image` points into it), and what it was made from.
    pub wall_px: Option<Box<alloc::vec::Vec<u32>>>,
    pub wall_sig: u64,
    /// Toasts and the notification center ([`crate::notify`]).
    pub notify: crate::notify::ShellNotify,
    /// What programs may do, and the question about it ([`crate::perms`]).
    pub perms: crate::perms::ShellPerms,
    /// A program the kernel should start (`openwith::request_text`), taken by `desktop_take_launch`.
    /// All-zero is `None` (Vec's pointer is non-null).
    pub launch: Option<alloc::vec::Vec<u8>>,
    /// Restart or Shut down asked for from Start ([`POWER_RESTART`], [`POWER_OFF`]), taken by `desktop_take_power`.
    pub power: i32,
    /// Paths of the programs started so far, each once: a window's owner number leads back to the path, for grouping and
    /// pinning. All-zero is `None`.
    pub programs: Option<Box<alloc::vec::Vec<alloc::vec::Vec<u8>>>>,
}

/// Built-in apps: Start target and the window owner their window carries.
const APP_OWNERS: [(&[u8], u32); 8] = [
    (b"files", 100),
    (b"settings", 101),
    (b"loos-taskmgr.exe", 102),
    (b"loos-notepad.exe", 103),
    (b"loos-cmd.exe", 104),
    (b"calc.exe", 105),
    (b"loos-browser.exe", 106),
    (b"loos-store.exe", 107),
];

/// The window owner of a program started from `path`: all its windows share it (one taskbar button).
pub fn program_owner(path: &[u8]) -> u32 {
    let mut h = 2_166_136_261u32;
    for &b in path {
        h = (h ^ b as u32).wrapping_mul(16_777_619);
    }
    0x4000_0000 | (h & 0x3FFF_FFFF)
}

fn target_owner(target: &[u8]) -> u32 {
    APP_OWNERS.iter().find(|(t, _)| *t == target).map_or_else(|| program_owner(target), |&(_, o)| o)
}

fn clampi(v: i32, lo: i32, hi: i32) -> i32 {
    v.max(lo).min(hi)
}

/// UI scale (percent) that gives a comfortable size at this resolution.
pub fn auto_scale(w: i32, h: i32) -> i32 {
    let m = w.min(h);
    if m >= 2000 { 200 } else if m >= 1300 { 150 } else { 100 }
}

unsafe extern "C" fn files_cb(a: *mut c_void, u: *mut UiCtx, w: i32, h: i32) {
    unsafe { crate::filemgr::fm_frame(a as *mut ShellFilemgr, u, w, h) }
}
unsafe extern "C" fn settings_cb(a: *mut c_void, u: *mut UiCtx, w: i32, h: i32) {
    unsafe { crate::settings::settings_frame(a as *mut ShellSettings, u, w, h) }
}
unsafe extern "C" fn tasks_cb(a: *mut c_void, u: *mut UiCtx, w: i32, h: i32) {
    unsafe { crate::taskmon::tm_frame(a as *mut ShellTaskmon, u, w, h) }
}
unsafe extern "C" fn installer_cb(a: *mut c_void, u: *mut UiCtx, w: i32, h: i32) {
    let Some(host) = (unsafe { (a as *const InstallerHost).as_ref() }) else { return };
    let Some(inst) = (unsafe { host.inst.as_mut() }) else { return };
    crate::installer::frame_mode(inst, unsafe { &mut *u }, w, h, host.live);
}
unsafe extern "C" fn recovery_cb(a: *mut c_void, u: *mut UiCtx, w: i32, h: i32) {
    // SAFETY: the running desktop; the window pumps from inside it, on fields nothing else holds then.
    let Some(d) = (unsafe { (a as *mut Desktop).as_mut() }) else { return };
    let Some(r) = d.recovery.as_deref_mut() else { return };
    crate::recovery::frame(r, &mut d.installer, unsafe { &mut *u }, w, h);
}
unsafe extern "C" fn login_cb(a: *mut c_void, u: *mut UiCtx, w: i32, h: i32) {
    unsafe { crate::session::login_frame(a as *mut ShellLogin, u, w, h) }
}

unsafe extern "C" fn on_quick(action: i32, value: u32, user: *mut c_void) {
    let d = unsafe { &mut *(user as *mut Desktop) };
    if action == QS_SETTINGS {
        d.open(A_SETTINGS);
    } else if action == QS_VOLUME {
        d.set_volume(value as i32, false); // moving the slider unmutes, as on Windows
    } else if action == QS_BRIGHTNESS {
        d.set_brightness(value as i32);
    } else if action == QS_MUTE {
        d.set_volume(d.taskbar.volume, value != 0);
    } else {
        crate::settings::quick(&mut d.settings, action, value);
        d.sync_look();
    }
}
/// The compositor's backdrop layer: desktop icons over the wallpaper, in logical px.
fn paint_backdrop_region(c: &Compositor, d: &Desktop, fb: *mut Fb, region: Rect) {
    if region.is_empty() {
        return;
    }
    let mut view = unsafe { *fb };
    view.scale = c.scale_pct as i32;
    if let Some(mut g) = crate::gfx::G::new(c, &mut view, region) {
        crate::applets::draw_widgets(&mut g, c, &d.taskbar);
    }
    crate::deskicons::draw(&d.icons, c, &mut view, region);
}

unsafe extern "C" fn icons_cb(c: *mut Compositor, fb: *mut Fb, clip: Rect, user: *mut c_void) {
    let (Some(c), Some(d)) = (unsafe { c.as_ref() }, unsafe { (user as *const Desktop).as_ref() }) else { return };
    paint_backdrop_region(c, d, fb, c.clip_logical(clip));
}

unsafe extern "C" fn pops_cb(c: *mut Compositor, fb: *mut Fb, clip: Rect, user: *mut c_void) {
    let (Some(c), Some(d)) = (unsafe { c.as_ref() }, unsafe { (user as *const Desktop).as_ref() }) else { return };
    let mut view = unsafe { *fb };
    view.scale = c.scale_pct as i32;
    crate::popups::draw(&d.pops, &d.taskbar, c, &mut view, c.clip_logical(clip));
    crate::media::draw(&d.media, c, &mut view, c.clip_logical(clip));
    if let Some(w) = &d.warning {
        draw_warning(w, c, &mut view, c.clip_logical(clip));
    }
    if d.pops.keys_open {
        crate::keysheet::draw(&d.be, c, &mut view, c.clip_logical(clip));
    }
}

/// Where [`Desktop::set_warning`]'s text is: top centre, over every window.
fn warning_rect(text: &str, c: &Compositor) -> Rect {
    let w = crate::text::width(&crate::font_data::regular(), 13, text.as_bytes()) + 24;
    Rect::new((c.work_area.w - w) / 2 + c.work_area.x, c.work_area.y + 6, w, 26)
}
fn draw_warning(text: &str, c: &Compositor, view: &mut Fb, clip: Rect) {
    let r = warning_rect(text, c);
    // SAFETY: the frame buffer the compositor is drawing into.
    let Some(mut k) = (unsafe { crate::ffi::canvas(view) }) else { return };
    k.fill_round(clip, r, 13, 0xF0B45309);
    crate::text::draw(&mut k, clip, r.x + 12, r.y + 5, text.as_bytes(), 0xFFFFFFFF, &crate::font_data::regular(), 13);
}

unsafe extern "C" fn on_pin(owner: u32, pin: bool, user: *mut c_void) {
    let d = unsafe { &mut *(user as *mut Desktop) };
    d.set_pinned(owner, pin);
}
unsafe extern "C" fn on_net_toggle(off: bool, user: *mut c_void) {
    let d = unsafe { &mut *(user as *mut Desktop) };
    d.be_ref().net_off_set(off);
    crate::settings::apply(&mut d.settings);
}
unsafe extern "C" fn launch(it: *const ShellItem, user: *mut c_void) {
    let (d, it) = unsafe { (&mut *(user as *mut Desktop), &*it) };
    let target = nul(&it.target);
    if it.kind == ITEM_SETTING {
        if let Some(pg) = crate::settings::page_by_id(target) {
            d.settings.page = pg;
            d.open(A_SETTINGS);
            return;
        }
    }
    if target.starts_with(b"look:") || target.starts_with(b"act:") || target.starts_with(b"power:") {
        d.run_action(target);
        return;
    }
    let slot = match target {
        b"loos-taskmgr.exe" => A_TASKS,
        b"loos-notepad.exe" => A_NOTEPAD,
        b"loos-cmd.exe" => A_TERM,
        b"calc.exe" => A_CALC,
        b"loos-browser.exe" => A_BROWSER,
        b"loos-store.exe" => A_STORE,
        b"files" => A_FILES,
        b"settings" => A_SETTINGS,
        p if p.starts_with(b"/") => {
            d.open_file(p);
            return;
        }
        _ => {
            if let Some(log) = d.log {
                let mut line = [0u8; 160];
                let msg = b"launch: no process loader yet: ";
                line[..msg.len()].copy_from_slice(msg);
                let n = target.len().min(line.len() - msg.len() - 1);
                line[msg.len()..msg.len() + n].copy_from_slice(&target[..n]);
                // SAFETY: line is NUL-terminated (zero-initialised, last byte untouched).
                unsafe { log(line.as_ptr() as *const c_char, d.aux) };
            }
            return;
        }
    };
    d.open(slot);
}

/// Double-click in Files: programs go to their compatibility layer (the kernel starts them between frames).
unsafe extern "C" fn on_open_file(path: *const c_char, user: *mut c_void) {
    let d = unsafe { &mut *(user as *mut Desktop) };
    d.open_file(unsafe { c_bytes(path) });
}

/// The Rust apps declare `UiCtx` as an opaque pointee of their own; it is the same `ui::UiCtx` the toolkit passes.
fn app_frame(f: *const ()) -> FrameFn {
    // SAFETY: the four app frame functions have exactly the FrameFn ABI (pointer, ctx pointer, w, h); only the pointee's nominal type differs.
    unsafe { core::mem::transmute::<*const (), FrameFn>(f) }
}

fn nul(a: &[u8]) -> &[u8] {
    &a[..a.iter().position(|&b| b == 0).unwrap_or(a.len())]
}

impl Desktop {
    /// Open `path` (a LoOS path) the way its contents say: see [`crate::openwith`].
    pub fn open_file(&mut self, path: &[u8]) {
        use crate::openwith;
        let mut cpath = [0u8; crate::filemgr::FM_PATH];
        let n = path.len().min(cpath.len() - 1);
        cpath[..n].copy_from_slice(&path[..n]);
        let mut e = crate::backend::FsEntry::EMPTY;
        if !self.be.fs_stat(cpath.as_ptr() as *const c_char, &mut e) {
            let mut m = alloc::format!("Cannot find {}", core::str::from_utf8(path).unwrap_or("that file")).into_bytes();
            m.truncate(95);
            m.push(0);
            crate::filemgr::set_status(&mut self.files, &m);
            let msg = alloc::string::String::from_utf8_lossy(&m[..m.len() - 1]).into_owned();
            self.tell("Cannot open", &msg);
            return;
        }
        let op = crate::filemgr::opener_for(&self.files, &e, &cpath);
        let name = &path[path.iter().rposition(|&c| c == b'/').map_or(0, |i| i + 1)..];
        let say = |d: &mut Self, parts: &[&[u8]]| {
            let mut m = alloc::vec::Vec::new();
            for p in parts {
                m.extend_from_slice(p);
            }
            m.truncate(95);
            m.push(0);
            crate::filemgr::set_status(&mut d.files, &m);
            if let Some(log) = d.log {
                // SAFETY: m is NUL-terminated.
                unsafe { log(m.as_ptr() as *const c_char, d.aux) };
            }
        };
        // a reason it could not open: also a toast, since the desktop may be where it was opened from
        let fail = |d: &mut Self, parts: &[&[u8]]| {
            say(d, parts);
            let m: alloc::vec::Vec<u8> = parts.concat();
            crate::notify::system(&mut d.notify, b"Cannot open", &m);
        };
        // documents go to their `files.open_with` handler; programs to their compat layer
        let (prog, op, file): (alloc::vec::Vec<u8>, _, Option<&[u8]>) = if openwith::is_program(op) {
            (path.to_vec(), op, None)
        } else {
            let map = crate::config::get(&self.be, "files.open_with");
            match openwith::association(&map, name) {
                Some("notepad") => {
                    self.open_in_notepad(path);
                    return;
                }
                Some(h) if h.starts_with('/') => {
                    let mut hp = [0u8; crate::filemgr::FM_PATH];
                    let k = h.len().min(hp.len() - 1);
                    hp[..k].copy_from_slice(&h.as_bytes()[..k]);
                    let mut he = crate::backend::FsEntry::EMPTY;
                    let hop = if self.be.fs_stat(hp.as_ptr() as *const c_char, &mut he) { crate::filemgr::opener_for(&self.files, &he, &hp) } else { openwith::Opener::Document };
                    if !openwith::is_program(hop) {
                        fail(self, &[b"The program for ", name, b" is missing: ", h.as_bytes()]);
                        return;
                    }
                    (h.as_bytes().to_vec(), hop, Some(path))
                }
                _ => {
                    fail(self, &[b"No app opens ", name, b" yet (Open in Notepad, or set files.open_with)"]);
                    return;
                }
            }
        };
        // Pins and settings saved before 2026-12-23 name programs below /programs; the tree has no such folder now.
        let inside = |p: &[u8]| -> Option<alloc::string::String> {
            let p = core::str::from_utf8(p).ok()?;
            Some(p.strip_prefix("/programs").filter(|r| r.starts_with('/')).unwrap_or(p).into())
        };
        let (Some(inner), Some(arg)) = (inside(&prog), file.map_or(Some(None), |f| inside(f).map(Some))) else {
            fail(self, &[b"The name of ", name, b" is not valid text"]);
            return;
        };
        let mut cmd = openwith::command(op, &inner);
        // A terminal program's output stays on screen until a key is pressed.
        if inner.ends_with(".tty.sh") {
            cmd.insert(0, "LOOS_CONSOLE=1".into());
        }
        cmd.extend(arg);
        self.launch = Some(openwith::request_text(&cmd).into_bytes());
        self.note_program(&prog);
        say(self, &[b"Starting ", name, b" (", openwith::layer_name(op).as_bytes(), b")"]);
    }

    /// Opens a desktop icon: Files, a folder in Files, a file the way Files would, or the live installer.
    pub fn open_icon(&mut self, it: &crate::deskicons::Icon) {
        use crate::deskicons::{K_DIR, K_FILES, K_HOME, K_INSTALL};
        match it.kind {
            K_FILES => self.open(A_FILES),
            K_HOME | K_DIR => {
                crate::filemgr::navigate(&mut self.files, it.path(), true);
                self.aw[A_FILES].dirty = true;
                self.open(A_FILES);
            }
            K_INSTALL => {
                self.open_live_installer();
                return;
            }
            _ => self.open_file(it.path()),
        }
        self.comp.damage_all();
    }

    /// True while the live-media desktop can still install LoOS to a disk.
    pub fn live_install_available(&self) -> bool {
        self.mode == MODE_NORMAL && !self.installer.be.is_null()
    }

    /// True while the installer wizard is open as a modal window over the live desktop.
    pub fn live_installer_open(&self) -> bool {
        self.mode == MODE_NORMAL && self.aw_installer.is_open()
    }

    /// Opens (or focuses) the installer wizard from the live desktop's "Install LoOS" icon.
    pub fn open_live_installer(&mut self) -> bool {
        if !self.live_install_available() {
            return false;
        }
        if self.aw_installer.is_open() {
            let win = self.aw_installer.win;
            self.comp.restore(win);
            self.comp.raise(win);
            self.comp.focus(win);
            self.comp.damage_all();
            return true;
        }
        if self.inst_surf.is_null() {
            self.inst_surf = unsafe { self.alloc_px(self.surf_bytes()) };
        }
        if self.inst_surf.is_null() {
            return false;
        }
        let be = self.installer.be;
        crate::installer::init(&mut self.installer, be);
        let (w, h) = (self.fb.w, self.fb.h);
        unsafe { self.installer.stage.init(self.alloc_px(self.surf_bytes()), (w * h) as usize) };
        self.installer_host = InstallerHost { inst: &mut self.installer as *mut _, live: true };
        let (c, px) = (&mut self.comp as *mut Compositor, self.inst_surf);
        let app = &mut self.installer_host as *mut _ as *mut c_void;
        let ok = unsafe {
            self.aw_installer.open(
                c,
                b"Install LoOS",
                Rect::new(0, 0, w, h),
                WF_NOCHROME | WF_NOTASKBAR | WF_NORESIZE | WF_TOPMOST,
                200,
                px,
                w,
                h,
                installer_cb,
                app,
            )
        };
        if ok {
            self.comp.damage_all();
        }
        ok
    }

    fn close_live_installer(&mut self) {
        if self.aw_installer.is_open() {
            self.aw_installer.close();
        }
        self.installer.live_requested = false;
        self.comp.damage_all();
    }

    fn pump_installer_window(&mut self) {
        if self.installer.page == crate::installer::IP_INSTALL {
            self.aw_installer.dirty = true; // the progress page advances the install every frame
        }
        self.aw_installer.pump();
        for _ in 0..4 {
            if !self.installer.repaint {
                break;
            }
            self.aw_installer.dirty = true; // a page/look change repaints once more with the new state
            self.aw_installer.pump();
        }
    }

    /// Opens `path` (a LoOS path) in Notepad.
    pub fn open_in_notepad(&mut self, path: &[u8]) {
        self.open(A_NOTEPAD);
        if !self.app[A_NOTEPAD].is_null() {
            let mut z = [0u8; 160];
            let n = path.len().min(159);
            z[..n].copy_from_slice(&path[..n]);
            // SAFETY: the app is a live Notepad; z is NUL-terminated.
            unsafe { crate::apps::loos_notepad_open_path(self.app[A_NOTEPAD] as *mut _, z.as_ptr() as *const c_char) };
            self.aw[A_NOTEPAD].dirty = true;
        }
    }

    /// A zeroed desktop on the heap (host tests; the kernel uses the `.bss` instance).
    pub fn boxed() -> Box<Desktop> {
        // SAFETY: Desktop's all-zero pattern is valid (see the type docs).
        unsafe { Box::new_zeroed().assume_init() }
    }

    /// The back buffer the desktop draws into (null before `init`).
    pub fn back_buffer(&self) -> *mut u32 {
        if self.mode == MODE_NORMAL { self.fb.px } else { core::ptr::null_mut() }
    }

    /// One line to the host log (serial on the kernel).
    /// Sets the output volume (0..=100) and mute: kept in `audio.*`, sent to the device, shown in the tray.
    pub fn set_volume(&mut self, volume: i32, muted: bool) {
        let v = volume.clamp(0, 100);
        cfg_set_int(&self.be, b"audio.volume\0", v);
        cfg_set_bool(&self.be, b"audio.muted\0", muted);
        self.be.audio_set(v, muted);
        if (self.taskbar.volume, self.taskbar.muted) != (v, muted) {
            self.taskbar.volume = v;
            self.taskbar.muted = muted;
            crate::taskbar::damage_values(&self.taskbar, &mut self.comp);
        }
    }

    /// Screen brightness (10..=100 %), kept in `display.brightness`. The whole screen is redrawn at the new level.
    pub fn set_brightness(&mut self, pct: i32) {
        let v = pct.clamp(10, 100);
        cfg_set_int(&self.be, b"display.brightness\0", v);
        if self.taskbar.brightness != v {
            self.taskbar.brightness = v;
            self.comp.damage_all();
        }
    }

    /// Reads the audio device and the battery for the tray. A device whose level changed elsewhere wins over ours.
    pub fn poll_tray(&mut self) {
        let t = &mut self.taskbar;
        let before = (t.audio, t.volume, t.muted, t.battery, t.bat_pct, t.bat_charging, t.bat_min);
        match self.be.audio_get() {
            Some(_) if !t.audio => {
                t.audio = true; // a device appeared: it gets our level
                self.be.audio_set(t.volume, t.muted);
            }
            Some(a) => {
                if (a.volume, a.muted) != (t.volume, t.muted) {
                    t.volume = a.volume.clamp(0, 100);
                    t.muted = a.muted;
                    cfg_set_int(&self.be, b"audio.volume\0", t.volume);
                    cfg_set_bool(&self.be, b"audio.muted\0", t.muted);
                }
            }
            None => t.audio = false,
        }
        match self.be.power_get() {
            Some(p) => {
                t.battery = true;
                t.bat_pct = p.percent.clamp(0, 100);
                t.bat_charging = p.charging;
                t.bat_min = p.minutes;
            }
            None => t.battery = false,
        }
        let low = t.battery && !t.bat_charging && t.bat_pct <= 10;
        let pct = t.bat_pct;
        let changed = before != (t.audio, t.volume, t.muted, t.battery, t.bat_pct, t.bat_charging, t.bat_min);
        if low && !self.bat_warned {
            self.bat_warned = true;
            self.tell("Battery low", &alloc::format!("{pct}% left. Plug in your PC soon."));
        } else if !low {
            self.bat_warned = false;
        }
        if changed {
            crate::taskbar::damage_values(&self.taskbar, &mut self.comp);
        }
    }

    /// Something the user must see: logged, and shown as a toast (and kept in the notification center).
    /// Loads the picture wallpaper when style 4 is chosen and its file, fit, screen or desktop colour changed.
    /// A file that cannot be shown falls back to the glow gradient, and a notification says why.
    pub fn sync_wallpaper(&mut self) {
        let mode = crate::config::int(&self.be, "ui.wallpaper");
        let path = crate::config::get(&self.be, "ui.wallpaper_image");
        let fit = crate::config::int(&self.be, "ui.wallpaper_fit");
        let (w, h) = (self.comp.screen_w, self.comp.screen_h);
        let mut st = crate::backend::FsEntry::EMPTY;
        let mut zp = alloc::vec::Vec::from(path.as_bytes());
        zp.push(0);
        let found = mode == 4 && !path.is_empty() && self.be.fs_stat(zp.as_ptr() as *const c_char, &mut st) && !st.is_dir;
        let mut sig = 0xcbf2_9ce4_8422_2325u64;
        let parts = [mode as u64, fit as u64, w as u64, h as u64, self.comp.theme.desktop as u64, st.size, st.mtime as u64, found as u64];
        for b in path.bytes().map(|b| b as u64).chain(parts) {
            sig = (sig ^ b).wrapping_mul(0x100_0000_01b3);
        }
        if sig == self.wall_sig {
            return;
        }
        self.wall_sig = sig;
        self.comp.wall_image = core::ptr::null();
        self.wall_px = None;
        self.comp.wall_gen = self.comp.wall_gen.wrapping_add(1);
        self.comp.damage_all();
        if mode != 4 || w <= 0 || h <= 0 {
            return;
        }
        let name = path.rsplit('/').next().unwrap_or(&path);
        let why = if path.is_empty() {
            Err("no picture is chosen")
        } else if !found {
            Err("the file was not found")
        } else if st.size > 64 << 20 {
            Err("the file is over 64 MB")
        } else {
            let mut buf = alloc::vec![0u8; st.size as usize];
            let n = self.be.fs_read(zp.as_ptr() as *const c_char, buf.as_mut_ptr() as *mut c_char, buf.len());
            buf.truncate(n.max(0) as usize);
            crate::image::decode(&buf)
        };
        match why {
            Ok(img) => {
                let px = Box::new(crate::image::fit(&img, w, h, fit, self.comp.theme.desktop));
                self.comp.wall_image = px.as_ptr();
                self.wall_px = Some(px);
            }
            Err(e) => {
                let body = if path.is_empty() { alloc::format!("Pick a picture in Settings: {e}.") } else { alloc::format!("{name} can't be shown: {e}.") };
                self.tell("Wallpaper", &body);
            }
        }
    }

    /// Super+M, Super+Shift+M and Super+Home: minimize every window, bring minimized ones back, or minimize all
    /// but the active one (pressed again, the others come back).
    fn minimize_many(&mut self, a: usize) {
        use crate::compositor::{WF_MINIMIZED, WF_NOTASKBAR};
        use crate::shortcuts as sc;
        let c = &mut self.comp;
        let ids: alloc::vec::Vec<i32> = c.order[..c.nwin as usize].to_vec();
        let here = |c: &Compositor, id: i32| c.get(id).is_some_and(|w| w.flags & WF_NOTASKBAR == 0 && (w.desktop == c.cur_desktop || w.flags & crate::compositor::WF_STICKY != 0));
        let shown = |c: &Compositor, id: i32| here(c, id) && c.get(id).is_some_and(|w| w.flags & WF_MINIMIZED == 0);
        let keep = if a == sc::MINIMIZE_OTHERS { c.focus } else { 0 };
        if a == sc::RESTORE_ALL || (a == sc::MINIMIZE_OTHERS && !ids.iter().any(|&id| id != keep && shown(c, id))) {
            for &id in &ids {
                if here(c, id) && !shown(c, id) {
                    c.restore(id);
                }
            }
            if keep != 0 {
                c.raise(keep);
                c.focus(keep);
            }
        } else {
            for &id in ids.iter().rev() {
                if id != keep && shown(c, id) {
                    c.minimize(id);
                }
            }
        }
        c.damage_all();
    }

    /// Saves the screen as `Pictures/Screenshots/Screenshot (n).png` and says where.
    pub fn screenshot(&mut self) {
        if self.fb.px.is_null() {
            return;
        }
        self.render_all();
        let (w, h) = (self.fb.w, self.fb.h);
        // SAFETY: the back buffer holds w*h pixels while the desktop lives.
        let px = unsafe { core::slice::from_raw_parts(self.fb.px, (w * h) as usize) };
        let png = crate::image::encode_png(w, h, px);
        for d in [c"/home/user/Pictures", c"/home/user/Pictures/Screenshots"] {
            self.be.fs_mkdir(d.as_ptr());
        }
        let mut st = crate::backend::FsEntry::EMPTY;
        let name = (1..10_000)
            .map(|n| alloc::format!("Screenshot ({n}).png"))
            .find(|n| !self.be.fs_stat(alloc::format!("/home/user/Pictures/Screenshots/{n}\0").as_ptr() as *const c_char, &mut st))
            .unwrap_or_default();
        let path = alloc::format!("/home/user/Pictures/Screenshots/{name}");
        if self.be.fs_write(alloc::format!("{path}\0").as_ptr() as *const c_char, png.as_ptr() as *const c_char, png.len()) {
            crate::clipboard::set(path.as_bytes());
            self.tell("Screenshot saved", &alloc::format!("Pictures/Screenshots/{name} (its path is on the clipboard)"));
        } else {
            self.tell("Screenshot", "Pictures/Screenshots can't be written to.");
        }
    }

    /// Puts clipboard-history entry `i` back on the clipboard and pastes it into the focused window (Ctrl+V).
    pub fn paste_history(&mut self, i: usize) {
        let Some(t) = crate::clipboard::history().into_iter().nth(i) else { return };
        crate::clipboard::set(&t);
        if self.comp.focus != 0 {
            self.comp.key(b'v' as u32, true, MOD_CTRL);
            self.comp.key(b'v' as u32, false, MOD_CTRL);
        }
    }

    /// "Set as desktop background": picture wallpaper from `path`, kept in Settings.
    pub fn set_wallpaper_file(&mut self, path: &[u8]) {
        let Ok(p) = core::str::from_utf8(path) else { return };
        if crate::config::check(crate::config::find("ui.wallpaper_image").unwrap(), p).is_err() {
            self.tell("Wallpaper", "The picture's path is too long; move it to a shorter one, such as /home/user/Pictures.");
            return;
        }
        crate::config::set(&self.be, "ui.wallpaper_image", p);
        self.settings.spec.wallpaper = 4;
        crate::theme::spec_store(&self.settings.spec, &self.be);
        crate::settings::show_wall_path(&mut self.settings, path);
        crate::settings::changed(&mut self.settings);
        self.sync_look();
    }

    /// A line that stays on top of everything until it is set to "": the system runs with a protection off.
    pub fn set_warning(&mut self, text: &str) {
        let old = self.warning.take();
        if old.as_deref().unwrap_or("") != text {
            for t in [old.as_deref().unwrap_or(""), text] {
                self.comp.damage_logical(warning_rect(t, &self.comp));
            }
        }
        self.warning = Some(text).filter(|t| !t.is_empty()).map(Into::into);
    }

    pub fn tell(&mut self, title: &str, body: &str) {
        self.say(&alloc::format!("{title}: {body}"));
        if self.mode == MODE_NORMAL {
            crate::notify::system(&mut self.notify, title.as_bytes(), body.as_bytes());
        }
    }

    fn say(&self, msg: &str) {
        if let Some(log) = self.log {
            let mut line = alloc::vec::Vec::with_capacity(msg.len() + 1);
            line.extend(msg.bytes().filter(|&b| b != 0));
            line.push(0);
            // SAFETY: line is NUL-terminated.
            unsafe { log(line.as_ptr() as *const c_char, self.aux) };
        }
    }

    /// The `[shell]` settings text when it changed since the last call (`None` otherwise). The first call only records
    /// the baseline, so what the host applied at boot (including command-line overrides) is not written back.
    pub fn take_config(&mut self) -> Option<alloc::vec::Vec<u8>> {
        if self.mode != MODE_NORMAL {
            return None;
        }
        let now = crate::config::save_text(&self.be);
        let changed = self.cfg_saved.as_ref().is_some_and(|old| **old != now);
        let out = if changed { Some(now.clone()) } else { None };
        self.cfg_saved = Some(Box::new(now));
        out
    }

    fn be_ref(&self) -> &ShellBackend {
        &self.be
    }

    fn reset(&mut self) {
        drop(self.mem.take());
        drop(self.warning.take());
        drop(self.cfg_saved.take());
        drop(self.hosted.take());
        drop(self.programs.take());
        drop(self.taskbar.ui.take());
        drop(self.comp.frost.take());
        let (log, aux) = (self.log, self.aux);
        // "Try LoOS" hands control back to the kernel host, which re-initialises the same Desktop as the live
        // desktop via desktop_init(). Keep the installer backend so the live desktop's Install LoOS icon can
        // open the same wizard and install for real.
        let live_be = if self.mode == MODE_INSTALLER && self.installer.live_requested { self.installer.be } else { core::ptr::null() };
        // SAFETY: all-zero is a valid Desktop; `mem` was just taken.
        unsafe { core::ptr::write_bytes(self as *mut Desktop, 0, 1) };
        self.log = log;
        self.aux = aux;
        self.installer.be = live_be;
    }

    unsafe fn alloc_px(&self, bytes: usize) -> *mut u32 {
        match self.alloc {
            Some(f) => unsafe { f(bytes, self.alloc_aux) as *mut u32 },
            None => core::ptr::null_mut(),
        }
    }
    fn surf_bytes(&self) -> usize {
        self.fb.w as usize * self.fb.h as usize * 4
    }

    // ---- window placement (designed in logical px, converted to device px)
    fn arrange(&self, which: i32) -> Rect {
        let sc = self.comp.scale_pct as i32;
        let (lw, lh) = (self.comp.lw(), self.comp.lh() - crate::taskbar::taskbar_h());
        let mut r = match which {
            0 => Rect::new(lw * 3 / 100, lh * 4 / 100, clampi(lw * 40 / 100, 520, 760), clampi(lh * 52 / 100, 360, 560)),
            1 => Rect::new(lw * 36 / 100, lh * 12 / 100, clampi(lw * 42 / 100, 560, 780), clampi(lh * 66 / 100, 440, 640)),
            _ => Rect::new(lw * 6 / 100, lh * 48 / 100, clampi(lw * 46 / 100, 620, 840), clampi(lh * 44 / 100, 320, 460)),
        };
        if self.icons.show {
            r.x = r.x.max(crate::deskicons::column_w(&self.icons)); // leave the icon column free, as Windows does
        }
        if r.x + r.w > lw - 8 { r.x = lw - 8 - r.w }
        if r.y + r.h > lh - 8 { r.y = lh - 8 - r.h }
        r.x = r.x.max(0);
        r.y = r.y.max(0);
        Rect::new(r.x * sc / 100, r.y * sc / 100, r.w * sc / 100, r.h * sc / 100)
    }
    fn centered(&self, w: i32, h: i32, nudge: i32) -> Rect {
        let sc = self.comp.scale_pct as i32;
        let (lw, lh) = (self.comp.lw(), self.comp.lh() - crate::taskbar::taskbar_h());
        let (w, h) = (clampi(w, 200, lw - 16), clampi(h, 160, lh - 16));
        let x = clampi((lw - w) / 2 + nudge, 0, lw - w);
        let y = clampi((lh - h) / 2 + nudge / 2, 0, lh - h);
        Rect::new(x * sc / 100, y * sc / 100, w * sc / 100, h * sc / 100)
    }

    fn focus_existing(&mut self, slot: usize) {
        let win = self.aw[slot].win;
        self.comp.restore(win);
        self.comp.raise(win);
        self.comp.focus(win);
    }

    /// Command-palette actions: `look:<id>` applies a Look, `act:<name>` flips one behaviour key.
    pub fn run_action(&mut self, target: &[u8]) {
        let b = &self.be;
        if let Some(p) = target.strip_prefix(b"power:") {
            self.power = match p {
                b"restart" => POWER_RESTART,
                b"off" => POWER_OFF,
                _ => return,
            };
            return;
        }
        if let Some(id) = target.strip_prefix(b"look:") {
            if let Some(i) = core::str::from_utf8(id).ok().and_then(crate::look::look_index) {
                crate::look::store_look(b, &crate::look::LOOKS[i]);
            }
        } else {
            match target {
                b"act:tiling" => cfg_set_bool(b, b"wm.tiling\0", !crate::config::boolean(b, "wm.tiling")),
                b"act:focus" => cfg_set_int(b, b"wm.focus\0", 1 - crate::config::int(b, "wm.focus").clamp(0, 1)),
                b"act:night" => cfg_set_int(b, b"ui.night\0", if crate::config::int(b, "ui.night") > 0 { 0 } else { 60 }),
                b"act:motion" => cfg_set_bool(b, b"ui.reduce_motion\0", !crate::config::boolean(b, "ui.reduce_motion")),
                b"act:network" => b.net_off_set(!b.net_off_get()),
                b"act:icons" => crate::config::set(b, "desktop.icons", if self.icons.show { "0" } else { "1" }),
                _ => return,
            }
        }
        self.settings.changes += 1;
        crate::settings::apply(&mut self.settings);
        self.sync_look();
    }

    /// Fills the taskbar's pins from `taskbar.pins`: names from Start's inventory, program paths by file name.
    pub fn refresh_pins(&mut self) {
        let list = crate::config::get(&self.be, "taskbar.pins");
        let t = &mut self.taskbar;
        t.npins = 0;
        for target in list.as_bytes().split(|&b| b == b',').map(|s| s.trim_ascii()).filter(|s| !s.is_empty()) {
            if t.npins as usize >= crate::taskbar::MAX_PINS {
                break;
            }
            let mut p = crate::taskbar::Pin::EMPTY;
            let inv = &self.inv.item[..self.inv.n as usize];
            let name = match inv.iter().find(|it| nul(&it.target) == target || (target == b"settings" && nul(&it.target).starts_with(b"settings:"))) {
                Some(it) if target != b"settings" => nul(&it.name),
                _ if target == b"settings" => &b"Settings"[..],
                _ => &target[target.iter().rposition(|&c| c == b'/').map_or(0, |i| i + 1)..],
            };
            let n = name.len().min(47);
            p.name[..n].copy_from_slice(&name[..n]);
            let n = target.len().min(127);
            p.target[..n].copy_from_slice(&target[..n]);
            p.owner = target_owner(target);
            t.pins[t.npins as usize] = p;
            t.npins += 1;
        }
        self.comp.damage_all();
    }

    /// Pins or unpins the app whose windows carry `owner` (taskbar button menu); rewrites `taskbar.pins`.
    pub fn set_pinned(&mut self, owner: u32, pin: bool) -> bool {
        let target: alloc::vec::Vec<u8> = match APP_OWNERS.iter().find(|&&(_, o)| o == owner) {
            Some((t, _)) => t.to_vec(),
            None => match self.programs.iter().flat_map(|l| l.iter()).find(|p| program_owner(p) == owner) {
                Some(p) => p.clone(),
                _ => match self.taskbar.pins[..self.taskbar.npins as usize].iter().find(|p| p.owner == owner) {
                    Some(p) => nul(&p.target).to_vec(),
                    None => return false,
                },
            },
        };
        let cur = crate::config::get(&self.be, "taskbar.pins");
        let mut items: alloc::vec::Vec<&[u8]> = cur.as_bytes().split(|&b| b == b',').map(|s| s.trim_ascii()).filter(|s| !s.is_empty()).collect();
        items.retain(|&t| target_owner(t) != owner);
        if pin {
            items.push(&target);
        }
        let joined = items.join(&b',');
        let Ok(text) = core::str::from_utf8(&joined) else { return false };
        let key = crate::config::find("taskbar.pins").expect("taskbar.pins is in the schema");
        if crate::config::check(key, text).is_err() {
            self.tell("Taskbar", "Too many pinned apps: unpin one first");
            return false;
        }
        crate::config::set(&self.be, "taskbar.pins", text);
        self.settings.changes += 1;
        self.sync_look();
        true
    }

    /// Applies a Look by id (kernel command line `loos.look=<id>`).
    pub fn apply_look(&mut self, id: &[u8]) -> bool {
        let mut t = [0u8; 40];
        t[..5].copy_from_slice(b"look:");
        let n = id.len().min(30);
        t[5..5 + n].copy_from_slice(&id[..n]);
        let ok = core::str::from_utf8(&id[..n]).ok().and_then(crate::look::look_index).is_some();
        if ok {
            self.run_action(&t[..5 + n]);
        }
        ok
    }

    fn seed_palette(&mut self) {
        use crate::inventory::{add, ITEM_APP};
        let inv = &mut self.inv;
        add(inv, b"Files", b"files", b"file manager folders browse btrfs", ITEM_APP);
        add(inv, b"Settings", b"settings:privacy", b"preferences control panel", ITEM_SETTING);
        for l in crate::look::LOOKS.iter() {
            let (mut name, mut tgt) = ([0u8; 48], [0u8; 40]);
            let nm = [b"Look: ".as_slice(), l.name.as_bytes()].concat();
            name[..nm.len().min(47)].copy_from_slice(&nm[..nm.len().min(47)]);
            let tg = [b"look:".as_slice(), l.id.as_bytes()].concat();
            tgt[..tg.len()].copy_from_slice(&tg);
            add(inv, &name[..nm.len().min(47)], &tgt[..tg.len()], b"theme preset style appearance look", ITEM_SETTING);
        }
        for (n, t, k) in [
            (&b"Toggle tiling"[..], &b"act:tiling"[..], &b"windows tile tiler layout"[..]),
            (b"Toggle focus follows mouse", b"act:focus", b"sloppy focus windows"),
            (b"Toggle night light", b"act:night", b"blue light warm eyes evening display"),
            (b"Toggle reduce motion", b"act:motion", b"animations accessibility"),
            (b"Toggle network (hard switch)", b"act:network", b"offline airplane block internet privacy"),
            (b"Toggle desktop icons", b"act:icons", b"desktop icons wallpaper clean"),
        ] {
            add(inv, n, t, k, ITEM_SETTING);
        }
        add(inv, b"Restart", b"power:restart", b"reboot power", ITEM_SETTING);
        add(inv, b"Shut down", b"power:off", b"power off turn off halt", ITEM_SETTING);
    }

    /// Rebuilds Start's inventory: the built-ins, the apps the Store installed, and what Windows
    /// installers put in Wine's Start menu.
    pub fn reload_apps(&mut self) {
        crate::inventory::init(&mut self.inv);
        crate::inventory::defaults(&mut self.inv);
        self.seed_palette();
        let mut buf = alloc::vec![0u8; 64 << 10];
        let list = alloc::ffi::CString::new(alloc::format!("/{}", crate::pkgd::APPS_LIST)).unwrap_or_default();
        // SAFETY: buf is writable for its length; the path is NUL-terminated.
        let n = unsafe { crate::backend::be_fs_read(&self.be, list.as_ptr(), buf.as_mut_ptr().cast(), buf.len()) };
        if n > 0 {
            crate::inventory::parse(&mut self.inv, &buf[..n as usize]);
        }
        for menu in ["/home/.wine/drive_c/ProgramData/Microsoft/Windows/Start Menu/Programs", "/home/.wine/drive_c/users/user/AppData/Roaming/Microsoft/Windows/Start Menu/Programs"] {
            self.add_shortcuts(menu, 2);
        }
        self.refresh_pins();
    }

    /// Lists the `.lnk` shortcuts under `dir` in Start; opening one runs it through Wine.
    fn add_shortcuts(&mut self, dir: &str, depth: u32) {
        let Ok(path) = alloc::ffi::CString::new(dir) else { return };
        let mut ents = alloc::vec![crate::backend::FsEntry::EMPTY; 64];
        // SAFETY: ents holds 64 entries; the path is NUL-terminated.
        let n = unsafe { crate::backend::be_fs_list(&self.be, path.as_ptr(), ents.as_mut_ptr().cast(), ents.len() as i32) };
        for e in &ents[..n.clamp(0, 64) as usize] {
            let name = alloc::string::String::from_utf8_lossy(nul(&e.name)).into_owned();
            let full = alloc::format!("{dir}/{name}");
            if e.is_dir {
                if depth > 0 {
                    self.add_shortcuts(&full, depth - 1);
                }
                continue;
            }
            let Some(title) = name.strip_suffix(".lnk").filter(|t| !t.to_ascii_lowercase().contains("uninstall")) else { continue };
            // A target too long for Start cannot be launched from there.
            // The Store lists the app it installed itself.
            let known = self.inv.item[..self.inv.n as usize].iter().any(|i| nul(&i.name) == title.as_bytes());
            if full.len() < 128 && !known {
                crate::inventory::add(&mut self.inv, title.as_bytes(), full.as_bytes(), b"windows installed", crate::inventory::ITEM_APP);
            }
        }
    }

    /// Opens (or focuses) one of the built-in apps.
    pub fn open(&mut self, slot: usize) {
        if self.aw[slot].is_open() {
            return self.focus_existing(slot);
        }
        let (title, owner, frame, rect): (&[u8], u32, FrameFn, Rect) = match slot {
            A_FILES => (b"Files", 100, files_cb as FrameFn, self.arrange(0)),
            A_SETTINGS => (b"Settings", 101, settings_cb as FrameFn, self.arrange(1)),
            A_TASKS => (b"Task Manager", 102, tasks_cb as FrameFn, self.arrange(2)),
            A_NOTEPAD => (b"Notepad", 103, app_frame(crate::apps::loos_notepad_frame as *const ()), self.centered(720, 480, 40)),
            A_TERM => (b"LoCmd", 104, app_frame(crate::apps::loos_term_frame as *const ()), self.centered(760, 440, -60)),
            A_CALC => (b"Calculator", 105, app_frame(crate::apps::loos_calc_frame as *const ()), self.centered(320, 600, 200)),
            A_BROWSER => (b"LoOS Browser", 106, app_frame(crate::apps::browser::loos_browser_frame as *const ()), self.centered(1000, 720, 0)),
            _ => (b"LoOS Store", 107, app_frame(crate::apps::store::loos_store_frame as *const ()), self.centered(1180, 800, 0)),
        };
        // Rust apps are created on first open and live for the session (their state survives closing the window).
        if self.app[slot].is_null() {
            let be = &self.be as *const ShellBackend as *const c_void;
            self.app[slot] = match slot {
                A_FILES => &mut self.files as *mut _ as *mut c_void,
                A_SETTINGS => &mut self.settings as *mut _ as *mut c_void,
                A_TASKS => &mut self.tasks as *mut _ as *mut c_void,
                A_NOTEPAD => crate::apps::loos_notepad_new(be, c"/home/user/README.txt".as_ptr()) as *mut c_void,
                A_TERM => crate::apps::loos_term_new(be) as *mut c_void,
                A_CALC => crate::apps::loos_calc_new() as *mut c_void,
                A_BROWSER => crate::apps::browser::loos_browser_new(be, c"loos://home".as_ptr()) as *mut c_void,
                _ => crate::apps::store::loos_store_new(be) as *mut c_void,
            };
        }
        if self.surf[slot].is_null() {
            self.surf[slot] = unsafe { self.alloc_px(self.surf_bytes()) };
        }
        if self.surf[slot].is_null() || self.app[slot].is_null() {
            return;
        }
        if slot == A_TASKS {
            crate::taskmon::refresh(&mut self.tasks);
        }
        let (c, px, app, cw, ch) = (&mut self.comp as *mut Compositor, self.surf[slot], self.app[slot], self.fb.w, self.fb.h);
        // SAFETY: the compositor, surface and app all live as long as the desktop.
        unsafe { self.aw[slot].open(c, title, rect, 0, owner, px, cw, ch, frame, app) };
    }

    /// Hands a local page to the browser (opening it first if needed).
    pub fn open_url(&mut self, url: &[u8]) {
        self.open(A_BROWSER);
        if !self.app[A_BROWSER].is_null() && !url.is_empty() {
            let z: alloc::vec::Vec<u8> = url.iter().copied().take_while(|b| *b != 0).chain([0]).collect();
            unsafe { crate::apps::browser::loos_browser_navigate_to(self.app[A_BROWSER], z.as_ptr() as *const c_char) };
        }
        if self.aw[A_BROWSER].is_open() {
            let win = self.aw[A_BROWSER].win;
            self.comp.raise(win);
            self.comp.focus(win);
        }
    }

    /// The backend on the system's file tree ([`set_system_vfs`]). Without one (host tests and tools) it is a RAM tree
    /// with the standard files. Processes and network connections come only from real snapshots a host provides.
    fn seed_backend(&mut self) {
        // SAFETY: single-threaded shell; see `set_system_vfs`.
        let (vfs, fstype) = unsafe { (*core::ptr::addr_of!(SYSTEM_VFS)).clone() }.unwrap_or_else(|| {
            let mut fs = loos_vfs::RamFs::new();
            standard_files(&mut fs);
            (loos_vfs::Vfs::with_root(fs), "ram")
        });
        let read_only = loos_vfs::FileSystem::is_read_only(&vfs);
        let mut m = Box::new(MemBackend::with_vfs(vfs));
        m.add_volume("/", "LoOS (System)", fstype, 0, 0, read_only);
        #[cfg(test)]
        for (p, dir, sz) in [
            ("/home/user/Documents/report.txt", false, 2048),
            ("/home/user/Documents/notes.md", false, 512),
            ("/home/user/Music/song.ogg", false, 4 << 20),
            ("/home/user/Desktop/Projects", true, 0),
        ] {
            m.add_node(p, dir, sz, 1_700_001_000, 0);
        }
        for a in ["loos-notepad.exe", "calc.exe", "loos-browser.exe"] {
            m.add_app(a);
        }
        self.be = m.vtable();
        self.mem = Some(m);
    }

    pub fn init(&mut self, backbuf: *mut u32, w: i32, h: i32, scale_pct: i32, alloc: AllocFn, aux: *mut c_void) -> bool {
        if !(640..=8192).contains(&w) || !(400..=8192).contains(&h) {
            return false;
        }
        self.reset();
        self.alloc = Some(alloc);
        self.alloc_aux = aux;
        self.fb = Fb { px: backbuf, w, h, stride: w, scale: 100 };
        let surf = self.surf_bytes();
        for s in [A_FILES, A_SETTINGS, A_TASKS] {
            self.surf[s] = unsafe { self.alloc_px(surf) };
            if self.surf[s].is_null() {
                return false;
            }
        }
        let me = self as *mut Desktop as *mut c_void;
        self.comp.init(w, h);
        self.comp.set_scale(if scale_pct > 0 { scale_pct } else { auto_scale(w, h) } as u32);
        crate::wm::init(&mut self.wm, &mut self.comp);
        unsafe { crate::wm::wm_install(&mut self.wm) };
        self.seed_backend();
        unsafe {
            crate::inventory::inventory_defaults(&mut self.inv);
            self.seed_palette();
            crate::launcher::launcher_init(&mut self.launcher, &self.inv, Some(launch), me);
            crate::taskbar::taskbar_init(&mut self.taskbar, &mut self.comp, &mut self.launcher);
        }
        self.reload_apps(); // and what was installed before
        let b = &self.be;
        unsafe {
            crate::taskbar::taskbar_configure(
                &mut self.taskbar,
                crate::config::boolean(b, "ui.taskbar.center"),
                crate::config::boolean(b, "ui.taskbar.labels"),
                crate::config::boolean(b, "ui.taskbar.top"),
                crate::config::int(b, "ui.taskbar.size"),
            );
        }
        self.taskbar.on_quick = Some(on_quick);
        self.taskbar.volume = crate::config::int(&self.be, "audio.volume").clamp(0, 100);
        self.taskbar.muted = crate::config::boolean(&self.be, "audio.muted");
        self.taskbar.brightness = crate::config::int(&self.be, "display.brightness").clamp(10, 100);
        self.taskbar.on_net_toggle = Some(on_net_toggle);
        self.taskbar.on_pin = Some(on_pin);
        self.taskbar.user = me;
        self.comp.backdrop = crate::compositor::Overlay { func: Some(icons_cb), user: me };
        crate::perms::init(&mut self.perms, &self.be, &mut self.comp);
        crate::notify::init(&mut self.notify, (&raw mut self.perms).cast(), &mut self.comp);
        crate::notify::install(&mut self.notify);
        self.comp.add_overlay(pops_cb, me);
        crate::perms::install(&mut self.perms); // over everything else
        let wall = unsafe { self.alloc_px(surf) };
        self.comp.set_wallpaper_cache(wall); // null is fine: the wallpaper is then drawn live
        self.settings.boot_scale = self.comp.scale_pct as i32; // what `ui.scale=0` (automatic) restores
        crate::settings::init(&mut self.settings, &self.be, &mut self.comp, &mut self.taskbar);
        self.sync_wallpaper();
        unsafe {
            crate::filemgr::fm_init(&mut self.files, &self.be, c"/home/user".as_ptr());
            crate::taskmon::tm_init(&mut self.tasks, &self.be);
        }
        self.icons.sel = -1;
        self.icons.live_install = !self.installer.be.is_null();
        crate::deskicons::refresh(&mut self.icons, &self.be, &self.comp);
        self.files.open_file = Some(on_open_file);
        self.files.user = me;
        self.app[A_FILES] = &mut self.files as *mut _ as *mut c_void;
        self.app[A_SETTINGS] = &mut self.settings as *mut _ as *mut c_void;
        self.app[A_TASKS] = &mut self.tasks as *mut _ as *mut c_void;
        // The desktop starts with no windows open: apps open only when the user asks for them.
        self.seen_changes = -1;
        self.sync_look();
        self.mx = w / 2;
        self.my = h / 2;
        true
    }

    fn init_fullscreen(&mut self, backbuf: *mut u32, w: i32, h: i32, scale_pct: i32, alloc: AllocFn, aux: *mut c_void) -> bool {
        if !(640..=8192).contains(&w) || !(400..=8192).contains(&h) {
            return false;
        }
        self.reset();
        self.alloc = Some(alloc);
        self.alloc_aux = aux;
        self.fb = Fb { px: backbuf, w, h, stride: w, scale: 100 };
        self.surf[A_FILES] = unsafe { self.alloc_px(self.surf_bytes()) }; // one surface for the single app
        if self.surf[A_FILES].is_null() {
            return false;
        }
        self.comp.init(w, h);
        self.comp.set_scale(if scale_pct > 0 { scale_pct } else { auto_scale(w, h) } as u32);
        self.mx = w / 2;
        self.my = h / 2;
        true
    }

    pub unsafe fn init_installer(&mut self, backbuf: *mut u32, w: i32, h: i32, scale_pct: i32, alloc: AllocFn, aux: *mut c_void, be: *const ShellInstBackend) -> bool {
        if !self.init_fullscreen(backbuf, w, h, scale_pct, alloc, aux) {
            return false;
        }
        self.mode = MODE_INSTALLER;
        unsafe { crate::installer::installer_init(&mut self.installer, be) };
        self.installer_host = InstallerHost { inst: &mut self.installer as *mut _, live: false };
        unsafe { self.installer.stage.init(self.alloc_px(self.surf_bytes()), (w * h) as usize) };
        let (c, px) = (&mut self.comp as *mut Compositor, self.surf[A_FILES]);
        let app = &mut self.installer_host as *mut _ as *mut c_void;
        unsafe { self.aw_installer.open(c, b"LoOS Setup", Rect::new(0, 0, w, h), WF_NOCHROME | WF_NOTASKBAR | WF_NORESIZE, 200, px, w, h, installer_cb, app) }
    }

    pub unsafe fn init_recovery(&mut self, backbuf: *mut u32, w: i32, h: i32, scale_pct: i32, alloc: AllocFn, aux: *mut c_void, be: &'static crate::recovery::RecoveryBackend) -> bool {
        if !self.init_fullscreen(backbuf, w, h, scale_pct, alloc, aux) {
            return false;
        }
        self.mode = MODE_RECOVERY;
        self.recovery = Some(alloc::boxed::Box::new(crate::recovery::Recovery::new(be)));
        unsafe { self.installer.stage.init(self.alloc_px(self.surf_bytes()), (w * h) as usize) };
        let (c, px) = (&mut self.comp as *mut Compositor, self.surf[A_FILES]);
        let app = self as *mut Desktop as *mut c_void;
        unsafe { self.aw_installer.open(c, b"LoOS Recovery", Rect::new(0, 0, w, h), WF_NOCHROME | WF_NOTASKBAR | WF_NORESIZE, 202, px, w, h, recovery_cb, app) }
    }

    pub unsafe fn init_login(&mut self, backbuf: *mut u32, w: i32, h: i32, scale_pct: i32, alloc: AllocFn, aux: *mut c_void, accounts: *const c_char, iters: u32) -> bool {
        if !self.init_fullscreen(backbuf, w, h, scale_pct, alloc, aux) {
            return false;
        }
        self.mode = MODE_LOGIN;
        unsafe {
            crate::session::accounts_init(&mut self.accounts, iters);
            if crate::session::accounts_load(&mut self.accounts, accounts) < 1 {
                return false;
            }
            crate::session::session_init(&mut self.session, &mut self.accounts);
            crate::session::login_init(&mut self.login, &mut self.session);
            self.login.stage.init(self.alloc_px(self.surf_bytes()), (w * h) as usize);
        }
        let (c, px) = (&mut self.comp as *mut Compositor, self.surf[A_FILES]);
        let app = &mut self.login as *mut _ as *mut c_void;
        unsafe { self.aw_login.open(c, b"Sign in", Rect::new(0, 0, w, h), WF_NOCHROME | WF_NOTASKBAR | WF_NORESIZE, 201, px, w, h, login_cb, app) }
    }

    /// Applies configuration text (see [`crate::config`]): the machine config, then the user's `[shell]` slot.
    /// Rejected lines are reported on the log and skipped.
    pub fn apply_config(&mut self, text: &[u8]) {
        if self.mode == MODE_LOGIN {
            self.login.stage.configure(text);
            self.aw_login.dirty = true;
        }
        if self.mode != MODE_NORMAL {
            return;
        }
        let (_, errs) = crate::config::load(&self.be, text);
        for e in errs {
            self.tell("Settings file", &alloc::format!("line {}: {}", e.line, e.msg));
        }
        self.settings.changes += 1;
        crate::settings::apply(&mut self.settings);
        self.sync_look();
    }

    /// The mouse wheel turned by `notches`, towards the user positive.
    pub fn wheel(&mut self, notches: i32) {
        self.comp.mouse_wheel(-notches);
    }

    pub fn pointer(&mut self, dx: i32, dy: i32, buttons: u32) {
        let (w, h) = (self.comp.screen_w, self.comp.screen_h);
        self.mx = clampi(self.mx + dx, 0, w - 1);
        self.my = clampi(self.my + dy, 0, h - 1);
        let shell_ui = self.mode == MODE_NORMAL && !self.aw_installer.is_open(); // taskbar + window manager exist only on the desktop, and the live installer is modal
        let (c, tb, wm) = (&mut self.comp as *mut Compositor, &mut self.taskbar as *mut ShellTaskbar, &mut self.wm as *mut ShellWm);
        // SAFETY: the three objects are fields of self and distinct; the callees only touch their own state plus the compositor.
        unsafe {
            if dx != 0 || dy != 0 {
                if shell_ui {
                    crate::taskbar::taskbar_mouse(tb, c, self.mx, self.my, 0, false); // hover
                }
                (*c).mouse_move(self.mx, self.my);
                if shell_ui {
                    crate::wm::wm_after_mouse(wm);
                    crate::popups::clip_hover(&mut self.pops, &mut *c, (*c).logical(self.mx), (*c).logical(self.my));
                    crate::media::hover(&mut self.media, &mut *c, (*c).logical(self.mx), (*c).logical(self.my));
                    if !crate::taskbar::start_open(&*tb) && (*tb).flyout == 0 {
                        let bare = (*c).hit_test(self.mx, self.my).0 == crate::compositor::zone::NONE;
                        crate::bar::widget_motion(&mut *tb, &mut *c, (*c).logical(self.mx), (*c).logical(self.my), bare);
                    }
                    if self.buttons & 1 != 0 {
                        let (lx, ly) = ((*c).logical(self.mx), (*c).logical(self.my));
                        crate::deskicons::motion(&mut self.icons, &mut *c, lx, ly);
                    }
                }
            }
            let changed = buttons ^ self.buttons;
            if shell_ui && self.pops.keys_open && changed & buttons != 0 {
                self.pops.keys_open = false; // a click closes the shortcut sheet
                (*c).damage_all();
                self.buttons = buttons;
                return;
            }
            for b in [1u32, 2, 4] {
                if changed & b == 0 {
                    continue;
                }
                let down = buttons & b != 0;
                if down && crate::perms::prompting(&self.perms) {
                    if b == 1 {
                        crate::perms::mouse(&mut self.perms, self.mx, self.my, true);
                    }
                    continue; // the question about a program comes first
                }
                if b == 1 && down && shell_ui {
                    let (taken, act) = crate::popups::clip_press(&mut self.pops, &mut *c, (*c).logical(self.mx), (*c).logical(self.my));
                    if let crate::popups::ClipAct::Paste(i) = act {
                        self.paste_history(i);
                    }
                    if taken {
                        continue; // the clipboard history
                    }
                    let (taken, cmd) = crate::media::press(&mut self.media, &mut *c, (*c).logical(self.mx), (*c).logical(self.my));
                    if let Some(cmd) = cmd {
                        self.media_command(cmd);
                    }
                    if taken {
                        continue; // the media popup
                    }
                }
                if b == 1 && down && shell_ui && crate::snaplayouts::press(&mut *wm, self.mx, self.my) {
                    continue; // a zone of the snap layouts panel
                }
                if b == 1 && shell_ui && crate::notify::mouse(&mut self.notify, self.mx, self.my, down) {
                    continue; // a toast, the bell or the notification center
                }
                if !shell_ui || !crate::taskbar::taskbar_mouse(tb, c, self.mx, self.my, b as i32, down) {
                    if b == 2 && down && shell_ui && self.context_menu() {
                        continue;
                    }
                    let (lx, ly) = ((*c).logical(self.mx), (*c).logical(self.my));
                    if b == 1 && down && shell_ui {
                        if self.icons.rename != 0 {
                            self.end_icon_rename(true); // clicking elsewhere keeps the typed name, as on Windows
                        }
                        if (*c).hit_test(self.mx, self.my).0 == crate::compositor::zone::NONE {
                            if crate::bar::widget_press(&mut *tb, &*c, lx, ly) {
                                (*c).focus = 0;
                                continue;
                            }
                            let ctrl = (*c).kbd_mods & MOD_CTRL != 0;
                            if let Some(it) = crate::deskicons::press(&mut self.icons, &mut *c, lx, ly, (*c).now_ms, ctrl) {
                                self.open_icon(&it);
                                if self.aw_installer.is_open() {
                                    self.buttons = buttons;
                                    return; // the opening double-click must not also press a wizard control
                                }
                            }
                        }
                    }
                    if b == 1 && !down && shell_ui && crate::bar::widget_release(&mut *tb, &*c, lx, ly) {
                        continue;
                    }
                    if b == 1 && !down && shell_ui && crate::deskicons::release(&mut self.icons, &mut *c, lx, ly) {
                        crate::deskicons::save_positions(&self.icons, &self.be);
                    }
                    (*c).mouse_button(b as i32, down);
                    if shell_ui {
                        crate::wm::wm_after_mouse(wm);
                    }
                }
            }
        }
        self.buttons = buttons;
        self.take_pick();
        self.run_commands();
    }

    /// Carries out what the bar, the dash, quick settings and the widgets asked for.
    fn run_commands(&mut self) {
        use crate::bar::Cmd;
        // one command may ask for another (a tile that opens a panel); a handful of rounds is more than any does
        for _ in 0..4 {
            let cmds = match self.taskbar.ui.as_deref_mut() {
                Some(u) if !u.out.is_empty() => core::mem::take(&mut u.out),
                _ => return,
            };
            for cmd in cmds {
                match cmd {
                    Cmd::Set(k, v) => {
                        crate::config::set(&self.be, k, &v);
                        crate::settings::changed(&mut self.settings);
                        self.sync_look();
                    }
                    Cmd::Scheme(base) => {
                        self.settings.spec.base = base;
                        self.settings.spec.accent = crate::theme::scheme(base).accent;
                        self.settings.spec.ovr_mask = 0; // single colours belong to the palette they were picked on
                        crate::theme::spec_store(&self.settings.spec, &self.be);
                        crate::settings::changed(&mut self.settings);
                        self.sync_look();
                    }
                    Cmd::Launch(target) => {
                        if !target.starts_with("act:") {
                            crate::bar::close_panels(&mut self.taskbar, &mut self.comp);
                        }
                        let mut it = ShellItem::EMPTY;
                        let n = target.len().min(it.target.len() - 1);
                        it.target[..n].copy_from_slice(&target.as_bytes()[..n]);
                        it.kind = if target.starts_with("settings:") { ITEM_SETTING } else { crate::inventory::ITEM_APP };
                        // SAFETY: the same call Start makes; the item lives for it.
                        unsafe { launch(&it, self as *mut Desktop as *mut c_void) };
                    }
                    Cmd::Volume(v) => self.set_volume(v, false),
                    Cmd::Mute(m) => self.set_volume(self.taskbar.volume, m),
                    Cmd::Brightness(v) => self.set_brightness(v),
                    Cmd::Media(-1) => self.show_media(),
                    Cmd::Media(m) => {
                        self.be.media_cmd(m);
                        crate::media::poll(&mut self.media, &self.be);
                        crate::taskbar::damage_values(&self.taskbar, &mut self.comp);
                    }
                    Cmd::Desktop(n) => {
                        crate::wm::command(&mut self.wm, crate::wm::Cmd::Desktop(n));
                        self.comp.damage_all();
                    }
                    Cmd::Flyout(f) => {
                        let f = if self.taskbar.flyout == f { 0 } else { f };
                        crate::bar::close_panels(&mut self.taskbar, &mut self.comp);
                        self.taskbar.flyout = f;
                        self.comp.damage_all();
                    }
                    Cmd::Dnd => {
                        let on = !self.notify.dnd;
                        crate::notify::set_dnd(&mut self.notify, on);
                    }
                    Cmd::Keys => {
                        crate::bar::close_panels(&mut self.taskbar, &mut self.comp);
                        self.pops.keys_open = true;
                        self.comp.damage_all();
                    }
                    Cmd::Power => {
                        crate::bar::close_panels(&mut self.taskbar, &mut self.comp);
                        self.power_menu();
                    }
                    Cmd::Screenshot => {
                        crate::bar::close_panels(&mut self.taskbar, &mut self.comp); // not in the picture
                        self.screenshot();
                    }
                    Cmd::Picture(p) => self.set_wallpaper_file(p.as_bytes()),
                    Cmd::Tell(title, body) => self.tell(title, &body),
                }
            }
        }
    }

    /// Hands the bar and the tiles what they show; repaints them when it changed.
    fn sync_status(&mut self) {
        let Some(u) = self.taskbar.ui.as_deref_mut() else { return };
        let load = self.tasks.n > 0;
        let now = crate::bar::Status {
            cpu: load.then(|| (self.tasks.total_cpu_x10 as i32).clamp(0, 1000)),
            mem: (load && self.tasks.mem_total > 0).then(|| (self.tasks.total_mem.saturating_mul(1000) / self.tasks.mem_total).min(1000) as i32),
            media: self.media.has.then_some(self.media.s),
            unread: crate::notify::unread(&self.notify),
            dnd: self.notify.dnd,
            center: self.notify.center_open,
            night: self.night,
            tiling: self.wm.tiling,
        };
        if u.st != now {
            u.st = now;
            crate::taskbar::damage_values(&self.taskbar, &mut self.comp);
        }
    }

    /// Right click on the wallpaper or a title bar opens the shell's menu for it. True when one opened.
    fn context_menu(&mut self) -> bool {
        let (zone, win) = self.comp.hit_test(self.mx, self.my);
        let (x, y) = (self.comp.logical(self.mx), self.comp.logical(self.my));
        if zone == crate::compositor::zone::NONE {
            let ap = self.taskbar.ui.as_deref().and_then(|u| crate::applets::widget_at(u, &self.comp, x, y).map(|i| u.widgets[i].ap));
            if let Some(ap) = ap {
                crate::bar::open_tile_menu(&mut self.taskbar, &mut self.comp, ap, x, y, true);
                return true;
            }
        }
        match zone {
            crate::compositor::zone::NONE => match crate::deskicons::hit(&self.icons, &self.comp, x, y) {
                -1 => self.open_desktop_menu(x, y),
                i => {
                    crate::deskicons::context(&mut self.icons, &mut self.comp, i);
                    self.open_icon_menu(x, y);
                }
            },
            crate::compositor::zone::CLIENT => return false, // the window's own (Files asks for one itself)
            _ => self.open_window_menu(win, x, y),
        }
        true
    }

    /// Opens the shell menu, repainting only where the old and the new menu are.
    fn show_menu(&mut self, kind: u8, target: i32, x: i32, y: i32, items: &[(u16, &[u8], u8)]) {
        let screen = self.screen();
        let m = &mut self.taskbar.menu;
        let old = if m.open { Some(crate::menu::rect(m)) } else { None };
        crate::menu::open(m, kind, target, x, y, items, screen);
        let new = crate::menu::rect(m);
        if let Some(o) = old {
            self.comp.damage_logical(crate::menu::grown(o));
        }
        // Opening over an unchanged desktop only adds the overlay: the back buffer under
        // the menu's shadow is already the right background.
        let d = self.comp.logical_damage_rect(crate::menu::grown(new));
        self.overlay_damage.add(d);
    }

    fn screen(&self) -> Rect {
        Rect::new(0, 0, self.comp.lw(), self.comp.lh())
    }

    pub fn open_desktop_menu(&mut self, x: i32, y: i32) {
        use crate::menu::{CHECKED, SEP};
        let tiling = if self.wm.tiling { CHECKED } else { 0 };
        let icons = if self.icons.show { CHECKED } else { 0 };
        let size: &[u8] = match self.icons.size { 0 => b"Icon size: small", 2 => b"Icon size: large", _ => b"Icon size: medium" };
        let on = if self.icons.show { 0 } else { crate::menu::DISABLED };
        let items: [(u16, &[u8], u8); 12] = [
            (DM_ICONS, b"Show desktop icons", icons),
            (DM_ICON_SIZE, size, on),
            (DM_SORT, b"Sort by name", on),
            (DM_REFRESH, b"Refresh", 0),
            (DM_NEW_FOLDER, b"New folder", SEP | on),
            (DM_NEW_TEXT, b"New text document", on),
            (DM_PERSONALIZE, b"Personalize", SEP),
            (DM_LOOKS, b"Change the Look", 0),
            (DM_FILES, b"Open Files", SEP),
            (DM_TASKS, b"Task Manager", 0),
            (DM_TILE, b"Tile windows", SEP | tiling),
            (DM_SHOW_DESKTOP, b"Show the desktop", 0),
        ];
        self.show_menu(crate::menu::KIND_DESKTOP, 0, x, y, &items);
    }

    /// The menu of the selected desktop icons.
    pub fn open_icon_menu(&mut self, x: i32, y: i32) {
        use crate::menu::{DISABLED, SEP};
        let sel = self.icons.selected();
        let files = sel.iter().filter(|i| !i.fixed()).count();
        let one = if sel.len() == 1 && files == 1 { 0 } else { DISABLED };
        let pic = if one == 0 && crate::image::is_picture(sel[0].path()) { 0 } else { DISABLED };
        let items: [(u16, &[u8], u8); 4] = [
            (IM_OPEN, b"Open", 0),
            (IM_WALLPAPER, b"Set as desktop background", pic),
            (IM_RENAME, b"Rename", SEP | one),
            (IM_DELETE, b"Move to Trash", if files > 0 { 0 } else { DISABLED }),
        ];
        self.show_menu(crate::menu::KIND_ICONS, 0, x, y, &items);
    }

    fn end_icon_rename(&mut self, commit: bool) {
        let i = self.icons.rename;
        if let Err(e) = crate::deskicons::end_rename(&mut self.icons, &self.be, &mut self.comp, commit) {
            self.tell("Rename", e);
            self.icons.rename = i; // keep editing so the name can be fixed
        }
    }

    fn trash_icons(&mut self) {
        let (done, failed) = crate::deskicons::trash_selected(&mut self.icons, &self.be, &mut self.comp);
        if failed > 0 {
            self.tell("Move to Trash", &alloc::format!("Moved {done}; {failed} could not be moved"));
        }
    }

    /// The window menu (right click on the title bar, or Alt+Space for the focused window).
    pub fn open_window_menu(&mut self, win: i32, x: i32, y: i32) {
        use crate::compositor::{WF_MAXIMIZED, WF_NORESIZE, WF_TOPMOST};
        use crate::menu::{CHECKED, DISABLED, SEP};
        let Some(w) = self.comp.get(win).copied() else { return };
        let fixed = if w.flags & WF_NORESIZE != 0 { DISABLED } else { 0 };
        let more = if self.wm.ndesktops > 1 { 0 } else { DISABLED };
        let items: [(u16, &[u8], u8); 7] = [
            (WM_MAXIMIZE, if w.flags & WF_MAXIMIZED != 0 { b"Restore" } else { b"Maximize" }, fixed),
            (WM_MINIMIZE, b"Minimize", 0),
            (WM_SNAP_L, b"Snap left", fixed | SEP),
            (WM_SNAP_R, b"Snap right", fixed),
            (WM_TOP, b"Always on top", if w.flags & WF_TOPMOST != 0 { CHECKED } else { 0 }),
            (WM_NEXT_DESKTOP, b"Move to next desktop", more),
            (WM_CLOSE, b"Close", SEP),
        ];
        self.show_menu(crate::menu::KIND_WINDOW, win, x, y, &items);
    }

    /// Acts on what was picked in a desktop, window or Files menu.
    fn take_pick(&mut self) {
        let (kind, target, code) = core::mem::take(&mut self.taskbar.picked);
        match kind {
            crate::menu::KIND_DESKTOP => match code {
                DM_PERSONALIZE | DM_LOOKS => {
                    self.settings.page = if code == DM_LOOKS { crate::settings::PG_LOOKS } else { crate::settings::PG_PERSONALIZE };
                    self.aw[A_SETTINGS].dirty = true;
                    self.open(A_SETTINGS);
                }
                DM_FILES => self.open(A_FILES),
                DM_TASKS => self.open(A_TASKS),
                DM_TILE => self.run_action(b"act:tiling"),
                DM_SHOW_DESKTOP => self.comp.toggle_show_desktop(),
                DM_ICONS => self.run_action(b"act:icons"),
                DM_ICON_SIZE => {
                    crate::config::set(&self.be, "desktop.icon_size", ["1", "2", "0"][self.icons.size.clamp(0, 2) as usize]);
                    self.settings.changes += 1;
                }
                DM_SORT => {
                    crate::deskicons::sort_by_name(&mut self.icons, &self.be, &self.comp);
                }
                DM_NEW_FOLDER | DM_NEW_TEXT => {
                    if let Err(e) = crate::deskicons::create_new(&mut self.icons, &self.be, &mut self.comp, code == DM_NEW_FOLDER) {
                        self.tell("New", e);
                    }
                }
                DM_REFRESH => {
                    crate::deskicons::refresh(&mut self.icons, &self.be, &self.comp);
                }
                _ => {}
            },
            crate::menu::KIND_POWER => match code {
                PM_RESTART => self.power = POWER_RESTART,
                PM_OFF => self.power = POWER_OFF,
                _ => {}
            },
            crate::menu::KIND_ICONS => match code {
                IM_OPEN => {
                    for it in self.icons.selected() {
                        self.open_icon(&it);
                    }
                }
                IM_RENAME => {
                    crate::deskicons::begin_rename(&mut self.icons, &mut self.comp);
                }
                IM_DELETE => self.trash_icons(),
                IM_WALLPAPER => {
                    if let Some(it) = self.icons.selected().first() {
                        self.set_wallpaper_file(it.path());
                    }
                }
                _ => {}
            },
            crate::menu::KIND_WINDOW => {
                let (c, wm) = (&mut self.comp, &mut self.wm);
                let Some(w) = c.get(target).copied() else { return };
                let mon = crate::wm::monitor_at(wm, w.rect.x + w.rect.w / 2, w.rect.y + w.rect.h / 2);
                match code {
                    WM_MAXIMIZE => c.toggle_maximize(target),
                    WM_MINIMIZE => c.minimize(target),
                    WM_SNAP_L => { crate::wm::snap_window(wm, target, crate::wm::snap::LEFT, mon); }
                    WM_SNAP_R => { crate::wm::snap_window(wm, target, crate::wm::snap::RIGHT, mon); }
                    WM_TOP => crate::wm::toggle_topmost(c, target),
                    WM_NEXT_DESKTOP => { crate::wm::move_to_desktop(wm, target, (w.desktop + 1) % wm.ndesktops.max(1)); }
                    WM_CLOSE => c.request_close(target),
                    _ => {}
                }
            }
            crate::menu::KIND_FILES if code == crate::filemgr::FMM_OPEN_TEXT => {
                if let Some(p) = crate::filemgr::cursor_file(&self.files) {
                    self.open_in_notepad(nul(&p));
                }
            }
            crate::menu::KIND_FILES if code == crate::filemgr::FMM_WALLPAPER => {
                if let Some(p) = crate::filemgr::cursor_file(&self.files) {
                    self.set_wallpaper_file(crate::filemgr::bytes0(&p));
                }
            }
            crate::menu::KIND_FILES => {
                crate::filemgr::menu_pick(&mut self.files, code);
                self.aw[A_FILES].dirty = true;
            }
            _ => return,
        }
        self.comp.damage_all();
    }

    pub fn key(&mut self, key: u32, ch: u32, mods: u32, down: bool) {
        if down && crate::perms::key(&mut self.perms, key) {
            return; // the question about a program comes first
        }
        // the wizard opened from the live desktop is modal: keys go straight to it
        if self.live_installer_open() {
            if down && key == crate::compositor::KEY_ESC && self.installer.page <= crate::installer::IP_REVIEW {
                self.close_live_installer();
                return;
            }
            self.comp.key(key, down, mods);
            if down && ch != 0 && mods & (MOD_CTRL | MOD_ALT | MOD_SUPER) == 0 {
                self.comp.char_event(ch);
            }
            return;
        }
        // a rename under a desktop icon takes the keyboard until Enter or Esc
        if self.icons.rename != 0 && self.mode == MODE_NORMAL {
            if down {
                use crate::deskicons::RenameKey;
                match crate::deskicons::rename_key(&mut self.icons, &mut self.comp, key, if mods & (MOD_CTRL | MOD_ALT | MOD_SUPER) == 0 { ch } else { 0 }) {
                    RenameKey::Commit => self.end_icon_rename(true),
                    RenameKey::Cancel => self.end_icon_rename(false),
                    RenameKey::Used => {}
                }
            }
            return;
        }
        // the shortcut sheet closes on any key (modifiers alone do nothing, so Super+/ can toggle it)
        if self.pops.keys_open && self.mode == MODE_NORMAL && down && key != crate::compositor::KEY_SUPER && key != crate::compositor::KEY_ALT {
            self.pops.keys_open = false;
            self.comp.damage_all();
            return;
        }
        // clipboard history takes the keyboard while open (its own shortcut still closes it)
        if self.pops.clip_open && self.mode == MODE_NORMAL && mods & MOD_SUPER == 0 {
            if down {
                if let crate::popups::ClipAct::Paste(i) = crate::popups::clip_key(&mut self.pops, &mut self.comp, key) {
                    self.paste_history(i);
                }
            }
            return;
        }
        if self.shortcut(key, ch, mods, down) {
            return;
        }
        // with no window focused, the keyboard works the desktop icons
        if down && self.mode == MODE_NORMAL && self.comp.focus == 0 && self.icons.show && mods & (MOD_CTRL | MOD_ALT | MOD_SUPER) == MOD_CTRL && (key == b'a' as u32 || key == b'A' as u32) {
            return crate::deskicons::select_all(&mut self.icons, &mut self.comp);
        }
        if down && self.mode == MODE_NORMAL && self.comp.focus == 0 && self.icons.show && mods & (MOD_CTRL | MOD_ALT | MOD_SUPER) == 0 {
            use crate::compositor::{KEY_DELETE, KEY_ENTER, KEY_F1};
            match key {
                KEY_ENTER if self.icons.marked != 0 => {
                    for it in self.icons.selected() {
                        self.open_icon(&it);
                    }
                    return;
                }
                KEY_DELETE if self.icons.marked != 0 => return self.trash_icons(),
                k if k == KEY_F1 + 1 => {
                    crate::deskicons::begin_rename(&mut self.icons, &mut self.comp);
                    return;
                }
                _ => {}
            }
            if crate::deskicons::arrow(&mut self.icons, &mut self.comp, key, mods & MOD_SHIFT != 0) {
                return;
            }
        }
        self.comp.key(key, down, mods);
        if down && ch != 0 && mods & (MOD_CTRL | MOD_ALT | MOD_SUPER) == 0 {
            self.comp.char_event(ch);
        }
    }

    /// A key in both forms the keyboard driver knows it in: `key`, `ch` and `mods` for the shell (`key` 0: it has no name
    /// for it), `code` (evdev) for a program's window. Shell shortcuts come first in either case.
    pub fn key_both(&mut self, key: u32, ch: u32, mods: u32, code: u32, down: bool) {
        self.evdev_mods = mods;
        if down && crate::perms::key(&mut self.perms, key) {
            return;
        }
        if !self.is_hosted(self.comp.focus) {
            if key != 0 {
                self.key(key, ch, mods, down);
            }
            return;
        }
        if key != 0 && self.shortcut(key, ch, mods, down) && key != crate::compositor::KEY_ALT {
            return; // the switcher watches Alt, and the program gets it too
        }
        if self.host_key(code, down, mods) {
            self.comp.kbd_mods = mods;
        } else if key != 0 {
            self.key(key, ch, mods, down); // the shortcut moved the focus to a window of the shell
        }
    }

    /// Remembers a program that was started, for its windows' taskbar button.
    pub fn note_program(&mut self, path: &[u8]) {
        let list = self.programs.get_or_insert_with(Default::default);
        if !list.iter().any(|p| p == path) {
            list.push(path.to_vec());
        }
    }

    /// A key as a Linux evdev code (what the compat session reads from the keyboard): shell shortcuts first, then
    /// the focused window. Hosted windows get the evdev code itself; shell windows get the shell key and character.
    pub fn key_evdev(&mut self, code: u32, down: bool) {
        let bit = match code {
            42 | 54 => MOD_SHIFT,
            29 | 97 => MOD_CTRL,
            56 | 100 => MOD_ALT,
            125 | 126 => MOD_SUPER,
            _ => 0,
        };
        if down { self.evdev_mods |= bit } else { self.evdev_mods &= !bit }
        let mods = self.evdev_mods;
        if bit == MOD_ALT {
            self.shortcut(crate::compositor::KEY_ALT, 0, mods, down); // the switcher; the program gets Alt too
        }
        let (key, ch) = crate::hosted::evdev_to_shell(code, mods & MOD_SHIFT != 0);
        if down && crate::perms::key(&mut self.perms, key) {
            return;
        }
        if key != 0 && self.shortcut(key, ch, mods, down) {
            return;
        }
        if self.host_key(code, down, mods) {
            self.comp.kbd_mods = mods;
            return;
        }
        if key != 0 {
            self.key(key, ch, mods, down);
        } else {
            self.comp.kbd_mods = mods;
        }
    }

    /// Taskbar, Start and window-manager keys. True when the shell used the key.
    fn shortcut(&mut self, key: u32, ch: u32, mods: u32, down: bool) -> bool {
        use crate::compositor::{KEY_ALT, KEY_SUPER};
        use crate::shortcuts as sc;
        if self.mode != MODE_NORMAL || self.aw_installer.is_open() {
            return false;
        }
        if down && key == crate::compositor::KEY_ESC && self.wm.layouts.open {
            crate::snaplayouts::close(&mut self.wm);
            return true;
        }
        if crate::notify::key(&mut self.notify, key, down, mods) {
            return true; // Super+N, and Esc or arrows in the notification center
        }
        let (c, tb) = (&mut self.comp as *mut Compositor, &mut self.taskbar as *mut ShellTaskbar);
        if key == KEY_ALT || key == KEY_SUPER {
            // modifier presses and releases: the switcher switches when its modifier is let go
            unsafe { crate::taskbar::taskbar_key(tb, c, key, down, mods) };
        }
        if key == KEY_ALT {
            return true; // windows read Alt from the modifiers
        }
        if key == KEY_SUPER {
            // Start opens when Super is released on its own, so Super+arrow and friends never flash it open
            let alone = !down && self.super_alone;
            self.super_alone = down;
            if alone && sc::binding(&self.be, sc::START) == Some(sc::Chord { key: KEY_SUPER, mods: 0 }) {
                self.run_shortcut(sc::START, mods);
            }
            return true;
        }
        if down {
            self.super_alone = false;
        } else {
            return false;
        }
        if self.launcher.open && mods & MOD_CTRL != 0 && (key == b'c' as u32 || key == b'v' as u32) {
            // Start: Ctrl+C copies the sum's value, Ctrl+V types the clipboard into the search
            if key == b'c' as u32 {
                if let Some(v) = crate::launcher::answer(&self.launcher) {
                    crate::clipboard::set(v.as_bytes());
                }
            } else {
                for &ch in crate::clipboard::get().unwrap_or_default().iter().take_while(|&&ch| ch != b'\n') {
                    crate::launcher::char_event(&mut self.launcher, ch as u32);
                }
            }
            self.comp.damage_all();
            return true;
        }
        // SAFETY: as in `pointer`.
        unsafe {
            let was_open = self.launcher.open;
            if crate::taskbar::taskbar_key(tb, c, key, true, mods) {
                self.take_pick();
                self.run_commands();
                // modal while the launcher is open: it also gets the typed character
                if was_open && self.launcher.open && ch != 0 && mods & (MOD_CTRL | MOD_ALT | MOD_SUPER) == 0 {
                    crate::launcher::launcher_char(&mut self.launcher, ch);
                    (*c).damage_all();
                }
                return true;
            }
        }
        if let Some(a) = sc::lookup(&self.be, key, mods) {
            self.run_shortcut(a, mods);
            return true;
        }
        if self.hardware_key(key, mods) {
            return true;
        }
        if key == crate::compositor::KEY_CAPSLOCK || key == crate::compositor::KEY_NUMLOCK {
            return false;
        }
        // fixed: Super+digit goes to a desktop, with Shift sends the window there
        if mods & MOD_SUPER != 0 && mods & (MOD_CTRL | MOD_ALT) == 0 && (b'1' as u32..b'1' as u32 + self.wm.ndesktops as u32).contains(&key) {
            let n = (key - b'1' as u32) as i32;
            crate::wm::command(&mut self.wm, if mods & MOD_SHIFT != 0 { crate::wm::Cmd::SendToDesktop(n) } else { crate::wm::Cmd::Desktop(n) });
            return true;
        }
        false
    }

    /// The keyboard's own media, launch and power keys (fixed, as on every desktop). Rebindable shortcuts come first,
    /// so a user can still bind one of these keys to something else.
    fn hardware_key(&mut self, key: u32, mods: u32) -> bool {
        use crate::compositor::*;
        use crate::shortcuts as sc;
        let action = match key {
            KEY_VOLUME_UP => sc::VOLUME_UP,
            KEY_VOLUME_DOWN => sc::VOLUME_DOWN,
            KEY_MUTE => sc::MUTE,
            KEY_BRIGHTNESS_UP => sc::BRIGHTNESS_UP,
            KEY_BRIGHTNESS_DOWN => sc::BRIGHTNESS_DOWN,
            KEY_PRTSC => sc::SCREENSHOT,
            KEY_SEARCH => sc::PALETTE,
            KEY_COMPUTER => sc::OPEN_FILES,
            KEY_CALCULATOR => { self.open(A_CALC); return true; }
            KEY_HOMEPAGE => { self.open(A_BROWSER); return true; }
            KEY_POWER | KEY_SLEEP => { self.power_menu(); return true; }
            KEY_PLAY_PAUSE => { self.media_command(crate::backend::MEDIA_PLAY_PAUSE); return true; }
            KEY_MEDIA_NEXT => { self.media_command(crate::backend::MEDIA_NEXT); return true; }
            KEY_MEDIA_PREV => { self.media_command(crate::backend::MEDIA_PREV); return true; }
            KEY_MEDIA_STOP => { self.media_command(crate::backend::MEDIA_STOP); return true; }
            KEY_DELETE if mods & (MOD_CTRL | MOD_ALT) == MOD_CTRL | MOD_ALT => { self.open(A_TASKS); return true; }
            KEY_CAPSLOCK | KEY_NUMLOCK => {
                let on = if key == KEY_CAPSLOCK { self.caps_on = !self.caps_on; self.caps_on } else { self.num_off = !self.num_off; !self.num_off };
                let name: &[u8] = if key == KEY_CAPSLOCK { b"Caps Lock " } else { b"Num Lock " };
                let msg = [name, if on { b"on" } else { b"off" }].concat();
                crate::popups::show_osd_text(&mut self.pops, &mut self.comp, &msg);
                return false; // the key still reaches the window
            }
            _ => return false,
        };
        self.run_shortcut(action, mods);
        true
    }

    /// Sends a play/pause, next, previous or stop to the current player and shows the media popup.
    pub fn media_command(&mut self, cmd: i32) {
        self.be.media_cmd(cmd);
        self.show_media();
    }
    /// Re-reads what is playing and shows the media popup.
    pub fn show_media(&mut self) {
        crate::media::poll(&mut self.media, &self.be);
        crate::media::show(&mut self.media, &mut self.comp);
    }

    /// Restart / Shut down, centred (Alt+F4 on the bare desktop, the power key).
    fn power_menu(&mut self) {
        let (x, y) = (self.comp.lw() / 2 - 90, self.comp.lh() / 2 - 60);
        self.show_menu(crate::menu::KIND_POWER, 0, x, y, &[(PM_RESTART, b"Restart", 0), (PM_OFF, b"Shut down", 0)]);
    }

    /// Runs a registry action ([`crate::shortcuts`]).
    pub fn run_shortcut(&mut self, a: usize, mods: u32) {
        use crate::shortcuts as sc;
        use crate::wm::{command, Cmd};
        let c = &mut self.comp;
        match a {
            sc::START | sc::PALETTE => {
                if self.taskbar.style != 0 {
                    // a search shortcut on an open dash keeps it open
                    if a == sc::START || !self.launcher.open {
                        crate::bar::toggle_dash(&mut self.taskbar, c, crate::dash::APPS);
                    }
                } else if self.launcher.open && a == sc::START {
                    crate::launcher::close(&mut self.launcher);
                } else {
                    crate::launcher::open(&mut self.launcher);
                }
                c.damage_all();
            }
            sc::SWITCH | sc::SWITCH_BACK => {
                self.taskbar.sw.hold = mods & (MOD_ALT | MOD_SUPER);
                crate::switcher::step(&mut self.taskbar.sw, c, a == sc::SWITCH_BACK);
            }
            sc::CLOSE => {
                if c.focus != 0 {
                    c.request_close(c.focus);
                } else {
                    self.power_menu(); // on the desktop itself, as Alt+F4 on the Windows desktop
                }
            }
            sc::OPEN_FILES => self.open(A_FILES),
            sc::OPEN_SETTINGS => self.open(A_SETTINGS),
            sc::OPEN_TASKS => self.open(A_TASKS),
            sc::OPEN_TERMINAL => self.open(A_TERM),
            sc::OPEN_NOTEPAD => self.open(A_NOTEPAD),
            sc::CENTER => {
                if let Some(w) = c.get(c.focus).copied() {
                    let mon = crate::wm::monitor_at(&self.wm, w.rect.x + w.rect.w / 2, w.rect.y + w.rect.h / 2);
                    let a = crate::wm::monitor_work_area(&self.wm, mon);
                    self.comp.set_rect(w.id, Rect::new(a.x + (a.w - w.rect.w) / 2, a.y + (a.h - w.rect.h) / 2, w.rect.w, w.rect.h));
                    self.comp.damage_all();
                }
            }
            sc::RUN => {
                if !self.launcher.open {
                    crate::launcher::open(&mut self.launcher);
                }
                c.damage_all();
            }
            sc::MINIMIZE_ALL | sc::RESTORE_ALL | sc::MINIMIZE_OTHERS => self.minimize_many(a),
            sc::DESKTOP_PREV | sc::DESKTOP_NEXT => {
                let n = c.cur_desktop + if a == sc::DESKTOP_NEXT { 1 } else { -1 };
                if (0..self.wm.ndesktops).contains(&n) {
                    command(&mut self.wm, Cmd::Desktop(n));
                }
            }
            sc::SCREENSHOT => self.screenshot(),
            sc::DND => {
                let on = !self.notify.dnd;
                crate::notify::set_dnd(&mut self.notify, on);
                self.comp.damage_all();
            }
            sc::QUICK_SETTINGS => {
                self.taskbar.flyout = if self.taskbar.flyout == 1 { 0 } else { 1 };
                c.damage_all();
            }
            sc::TALL => {
                if let Some(w) = c.get(c.focus).copied() {
                    let mon = crate::wm::monitor_at(&self.wm, w.rect.x + w.rect.w / 2, w.rect.y + w.rect.h / 2);
                    let a = crate::wm::monitor_work_area(&self.wm, mon);
                    self.comp.set_rect(w.id, Rect::new(w.rect.x, a.y, w.rect.w, a.h));
                    self.comp.damage_all();
                }
            }
            sc::WINDOW_MENU => {
                let f = c.focus;
                if let Some(w) = c.get(f).copied() {
                    let (x, y) = (c.logical(w.rect.x) + 8, c.logical(w.rect.y) + 8);
                    self.open_window_menu(f, x, y);
                }
            }
            sc::SHOW_DESKTOP => c.toggle_show_desktop(),
            sc::VOLUME_UP | sc::VOLUME_DOWN => {
                let v = self.taskbar.volume + if a == sc::VOLUME_UP { 5 } else { -5 };
                self.set_volume(v, false);
                crate::popups::show_osd(&mut self.pops, &mut self.comp);
                self.be.sound(crate::backend::SOUND_VOLUME); // hear the new level, as on Windows and macOS
            }
            sc::BRIGHTNESS_UP | sc::BRIGHTNESS_DOWN => {
                let v = self.taskbar.brightness + if a == sc::BRIGHTNESS_UP { 10 } else { -10 };
                self.set_brightness(v);
                crate::popups::show_osd_brightness(&mut self.pops, &mut self.comp);
            }
            sc::MEDIA => {
                if crate::media::shown(&self.media) {
                    self.media.until = 0;
                    self.media.hover = false;
                    self.comp.damage_all();
                } else {
                    self.show_media();
                }
            }
            sc::KEY_SHEET => {
                self.pops.keys_open = !self.pops.keys_open;
                self.comp.damage_all();
            }
            sc::MUTE => {
                self.set_volume(self.taskbar.volume, !self.taskbar.muted);
                crate::popups::show_osd(&mut self.pops, &mut self.comp);
            }
            sc::CLIP_HISTORY => {
                if self.pops.clip_open {
                    crate::popups::close_clip(&mut self.pops, &mut self.comp);
                } else {
                    crate::popups::open_clip(&mut self.pops, &mut self.comp);
                }
            }
            sc::FIRST_DESKTOP => { command(&mut self.wm, Cmd::Desktop(0)); }
            sc::LAST_DESKTOP => { let n = self.wm.ndesktops - 1; command(&mut self.wm, Cmd::Desktop(n)); }
            sc::NIGHT => self.toggle_setting(b"act:night", "Night light"),
            sc::MOTION => self.toggle_setting(b"act:motion", "Reduced motion"),
            sc::FOCUS_MODE => self.toggle_setting(b"act:focus", "Focus follows mouse"),
            sc::AIRPLANE => self.toggle_setting(b"act:network", "Network off"),
            sc::ICONS => self.toggle_setting(b"act:icons", "Desktop icons"),
            sc::THEME => {
                let next = if crate::config::get(&self.be, "ui.base") == "light" { "dark" } else { "light" };
                crate::config::set(&self.be, "ui.base", next);
                self.settings.changes += 1;
                crate::settings::apply(&mut self.settings);
                self.sync_look();
                crate::popups::show_osd_text(&mut self.pops, &mut self.comp, if next == "light" { b"Light theme" } else { b"Dark theme" });
            }
            sc::OPEN_BROWSER => self.open(A_BROWSER),
            sc::OPEN_STORE => self.open(A_STORE),
            sc::OPEN_CALC => self.open(A_CALC),
            sc::CLEAR_NOTES => {
                crate::notify::clear_all(&mut self.notify);
                self.comp.damage_all();
                crate::popups::show_osd_text(&mut self.pops, &mut self.comp, b"Notifications cleared");
            }
            sc::CLOCK => {
                let t = &self.taskbar;
                let text = crate::util::clock_text(t.year, t.month, t.day, t.hour, t.minute);
                crate::popups::show_osd_text(&mut self.pops, &mut self.comp, text.as_bytes());
            }
            _ => {
                if let Some(cmd) = sc::window_command(a) {
                    command(&mut self.wm, cmd);
                    // keep the saved keys in step with what the shortcut changed
                    match cmd {
                        Cmd::Tile => cfg_set_bool(&self.be, b"wm.tiling\0", self.wm.tiling),
                        Cmd::Master(_) => cfg_set_int(&self.be, b"wm.master\0", self.wm.master_pct),
                        _ => {}
                    }
                }
            }
        }
    }

    /// Runs a settings toggle (`act:` target of Start) and shows its new state on the OSD.
    fn toggle_setting(&mut self, target: &[u8], name: &str) {
        self.run_action(target);
        let on = match target {
            b"act:night" => crate::config::int(&self.be, "ui.night") > 0,
            b"act:motion" => crate::config::boolean(&self.be, "ui.reduce_motion"),
            b"act:focus" => crate::config::int(&self.be, "wm.focus") == 1,
            b"act:network" => self.be.net_off_get(),
            _ => self.icons.show,
        };
        let text = alloc::format!("{name} {}", if on { "on" } else { "off" });
        crate::popups::show_osd_text(&mut self.pops, &mut self.comp, text.as_bytes());
    }

    pub fn tick(&mut self, now_ms: u32, hour: i32, minute: i32) {
        self.comp.now_ms = now_ms;
        if self.live_installer_open() {
            self.pump_installer_window();
            if self.installer.live_requested {
                self.close_live_installer(); // "Try LoOS" on the wizard's welcome page returns to the live desktop
            }
            return;
        }
        // new or removed files in the desktop folder show up on their own
        if self.mode == MODE_NORMAL && crate::deskicons::poll(&mut self.icons, &self.be, &self.comp, now_ms) {
            self.comp.damage_all();
        }
        if self.mode == MODE_NORMAL {
            crate::notify::tick(&mut self.notify, now_ms as u64);
            crate::preview::tick(&mut self.taskbar, &mut self.comp);
            crate::popups::tick(&mut self.pops, &mut self.comp);
            crate::media::tick(&mut self.media, &mut self.comp);
            crate::snaplayouts::tick(&mut self.wm, self.mx, self.my);
            crate::quick::tick(&mut self.taskbar, &mut self.comp);
            crate::dash::tick(&mut self.taskbar, &mut self.comp);
            self.run_commands();
            if now_ms.wrapping_sub(self.tray_poll) as i32 >= 0 {
                self.tray_poll = now_ms.wrapping_add(if crate::media::shown(&self.media) { 1000 } else { 2000 });
                self.poll_tray();
                let dash = crate::taskbar::start_open(&self.taskbar);
                if self.taskbar.ui.as_deref().is_some_and(|u| u.wants_load(dash)) && !self.aw[A_TASKS].is_open() {
                    crate::taskmon::refresh_at(&mut self.tasks, now_ms);
                }
                if crate::media::poll(&mut self.media, &self.be) && crate::media::shown(&self.media) {
                    self.comp.damage_logical(crate::media::rect(&self.comp)); // the position moves on
                }
            }
        }
        match self.mode {
            MODE_INSTALLER | MODE_RECOVERY => {
                self.pump_installer_window();
                return;
            }
            MODE_LOGIN => {
                if (self.login.now_ms / 1000) as u32 != now_ms / 1000 {
                    self.aw_login.dirty = true; // clock and lockout countdown tick once a second
                }
                self.login.now_ms = now_ms as u64;
                self.login.hour = hour;
                self.login.minute = minute;
                self.aw_login.pump();
                return;
            }
            _ => {}
        }
        // Work that goes on beside the desktop: what is new shows at once, how far it is ten times a second.
        let progress = now_ms / 100 != self.work_shown / 100;
        self.work_shown = now_ms;
        if !self.app[A_STORE].is_null() {
            let busy = unsafe { crate::apps::store::loos_store_busy(self.app[A_STORE]) };
            self.aw[A_STORE].dirty |= crate::apps::store::poll(self.app[A_STORE], now_ms) || busy && progress;
        }
        self.aw[A_BROWSER].dirty |= crate::apps::browser::poll(self.app[A_BROWSER]);
        self.aw[A_FILES].dirty |= (progress || self.files.task.is_none()) && crate::filemgr::poll(&mut self.files);
        // Real processes and sockets change on their own; re-read once a second while the Task Manager is open.
        if self.mode == MODE_NORMAL && self.aw[A_TASKS].is_open() && !self.app[A_TASKS].is_null() && now_ms.wrapping_sub(self.tm_poll) as i32 >= 0 {
            self.tm_poll = now_ms.wrapping_add(1000);
            crate::taskmon::refresh_at(&mut self.tasks, now_ms);
            self.aw[A_TASKS].dirty = true;
        }
        for i in 0..NAPPS {
            if self.aw[i].is_open() {
                self.aw[i].pump();
            }
        }
        if !self.app[A_STORE].is_null() && unsafe { crate::apps::store::take_apps_changed(self.app[A_STORE]) } {
            self.reload_apps();
        }
        // A built-in opened from the Store ("Open").
        if self.aw[A_STORE].is_open() && !self.app[A_STORE].is_null() {
            let mut t = [0u8; 192];
            // SAFETY: t is writable for its length; the app is a live StoreUi.
            if unsafe { crate::apps::store::loos_store_take_launch(self.app[A_STORE], t.as_mut_ptr().cast(), t.len()) } {
                let target = nul(&t);
                if target.starts_with(b"/") {
                    // An installed apt package: open_file() classifies the ELF/script, strips the
                    // /programs prefix and hands the command to the Linux compatibility session.
                    self.open_file(target);
                } else {
                    let slot = match target {
                        b"files" => Some(A_FILES),
                        b"settings" => Some(A_SETTINGS),
                        b"loos-taskmgr.exe" => Some(A_TASKS),
                        b"loos-notepad.exe" => Some(A_NOTEPAD),
                        b"loos-cmd.exe" => Some(A_TERM),
                        b"calc.exe" => Some(A_CALC),
                        b"loos-browser.exe" => Some(A_BROWSER),
                        _ => None,
                    };
                    if let Some(slot) = slot {
                        self.open(slot);
                    }
                }
            }
        }
        if self.aw[A_TERM].is_open() && !self.app[A_TERM].is_null() && unsafe { crate::apps::loos_term_take_exit(self.app[A_TERM]) } {
            self.aw[A_TERM].close();
        }
        if self.files.menu_req {
            self.files.menu_req = false;
            let win = self.aw[A_FILES].win;
            if let Some(w) = self.comp.get(win).copied() {
                let cr = self.comp.client_rect(&w);
                let (x, y) = (self.comp.logical(cr.x) + self.files.menu_x, self.comp.logical(cr.y) + self.files.menu_y);
                let items = crate::filemgr::menu_items(&self.files);
                self.show_menu(crate::menu::KIND_FILES, win, x, y, &items);
            }
        }
        unsafe { crate::taskbar::taskbar_set_time(&mut self.taskbar, hour, minute) };
        self.sync_look();
        self.sync_status();
    }

    /// Repaints what changed into the back buffer; returns the dirty rectangle (device px), empty if nothing changed.
    fn has_damage(&self) -> bool {
        self.comp.damage.n > 0 || self.overlay_damage.n > 0
    }
    /// Whether [`Self::render`] has something to draw, or a picture of the GPU's is new.
    pub fn needs_render(&self) -> bool {
        self.has_damage() || !self.gpu_news.is_empty()
    }
    pub fn render(&mut self) -> Rect {
        if !self.has_damage() {
            return Rect::new(0, 0, 0, 0);
        }
        let tinted = self.night != 0 || self.taskbar.brightness < 100;
        if tinted {
            // What an overlay is drawn on has its tint already: it is drawn again, to get it once.
            for i in 0..self.overlay_damage.n as usize {
                self.comp.damage.add(self.overlay_damage.r[i]);
            }
            self.overlay_damage.n = 0;
        }
        let drawn = self.comp.damage;
        let r = drawn.bounds().union(self.overlay_damage.bounds());
        self.comp.render_with_overlay(&mut self.fb, &self.overlay_damage);
        self.overlay_damage.n = 0;
        if tinted {
            // Only what was drawn now: between these areas the pixels are tinted.
            for &d in &drawn.r[..drawn.n as usize] {
                let d = clip_to_fb(d, &self.fb);
                crate::look::night_tint(&mut self.fb, d, self.night);
                crate::look::dim(&mut self.fb, d, self.taskbar.brightness);
            }
        }
        clip_to_fb(r, &self.fb)
    }
    pub fn render_all(&mut self) {
        self.comp.render_full(&mut self.fb);
        self.comp.damage.n = 0;
        self.overlay_damage.n = 0;
        let all = Rect::new(0, 0, self.fb.w, self.fb.h);
        crate::look::night_tint(&mut self.fb, all, self.night);
        crate::look::dim(&mut self.fb, all, self.taskbar.brightness);
    }

    /// Re-reads the behaviour keys (`wm.*`, `ui.night`, ...) when Settings reports a change.
    pub fn sync_look(&mut self) {
        if self.mode != MODE_NORMAL || self.seen_changes == self.settings.changes {
            return;
        }
        self.seen_changes = self.settings.changes;
        for w in self.aw.iter_mut() {
            w.dirty = true; // an open window redraws its contents in the new colours
        }
        self.refresh_pins();
        if crate::deskicons::refresh(&mut self.icons, &self.be, &self.comp) {
            self.comp.damage_all();
        }
        self.sync_wallpaper();
        let night = crate::look::apply_behavior(&self.be, &mut self.wm, &mut self.comp, &mut self.taskbar);
        if night != self.night {
            self.night = night;
            self.comp.damage_all();
        }
        let b = crate::config::int(&self.be, "display.brightness").clamp(10, 100);
        if b != self.taskbar.brightness {
            self.taskbar.brightness = b;
            self.comp.damage_all();
        }
    }
}

fn clip_to_fb(r: Rect, fb: &Fb) -> Rect {
    let i = r.intersect(Rect::new(0, 0, fb.w, fb.h));
    if i.is_empty() { Rect::new(i.x, i.y, 0, 0) } else { i }
}

// ---------------------------------------------------------------- seed content
const README: &str = "Welcome to LoOS.\n\n\
Everything stays on this computer: no telemetry, no account, no cloud.\n\n\
Try these:\n\
  - Super opens the dash. Type to search apps, files and settings.\n\
  - In the dash, Applets decides what is in the bar, the dash and on the desktop; the brush opens Theming.\n\
  - Right-click a chip in the bar to move or remove it. Drag the tiles on the desktop where you want them.\n\
  - LoCmd is the terminal. Type HELP. Windows paths work too: cd C:\\Users\\user\n\
  - Notepad edits text files. Ctrl+S saves.\n\
  - LoOS Browser opens local pages. Web addresses explain why they are offline.\n\
  - Click the date for a calendar, the clock for quick settings.\n\
  - Settings > Looks swaps the whole desktop style in one click; Settings > Behavior tunes tiling,\n\
    focus, snap, night light and the clock. Every value there is yours to change.\n";
const WEB_INDEX: &str = "<html><head><title>LoOS Local Site</title></head><body>\n\
<h1>LoOS local site</h1>\n\
<p>This sample site lives on the LoOS disk. It exists so the browser can be tested without a network.</p>\n\
<h2>Pages</h2><ul>\n\
<li><a href=\"guide.html\">Browser guide</a> - tabs, history and bookmarks</li>\n\
<li><a href=\"privacy.html\">Privacy</a> - what this browser does and does not do</li>\n\
</ul>\n\
<h2>Local-first</h2>\n\
<p>No accounts, no trackers, no remote start page. Bookmarks and history are files under \
<b>/home/user/.config/loos-browser</b>.</p>\n\
<h2>An external link</h2>\n\
<p><a href=\"https://example.com\">example.com</a> opens an offline explanation page; no request is made.</p>\n\
<pre>local site /home/user/Web\n\
offline by design</pre>\n\
</body></html>\n";
const WEB_GUIDE: &str = "<html><head><title>Browser Guide</title></head><body>\n\
<h1>Browser guide</h1>\n\
<p>The address bar accepts internal pages, local paths and web addresses.</p>\n\
<h2>Keys</h2><ul>\n\
<li><b>Ctrl+L</b> - focus the address bar</li>\n\
<li><b>Ctrl+T</b> / <b>Ctrl+W</b> - new / close tab</li>\n\
<li><b>Ctrl+R</b> - reload; <b>Ctrl+D</b> - bookmark this page</li>\n\
<li><b>Alt+Left</b> / <b>Alt+Right</b> - back / forward</li>\n\
<li><b>Page Up</b> / <b>Page Down</b> - scroll</li>\n\
</ul>\n\
<h2>Addresses</h2><ul>\n\
<li><b>loos://home</b> - start page</li>\n\
<li><b>loos://bookmarks</b> and <b>loos://history</b></li>\n\
<li><b>/home/user/Web/index.html</b> or <b>file:///home/user/Web/index.html</b></li>\n\
<li>A bare word searches bookmarks and /home/user/Web locally.</li>\n\
</ul>\n\
<p><a href=\"index.html\">Back to the local site</a></p>\n\
</body></html>\n";
const WEB_PRIVACY: &str = "<html><head><title>Privacy in this browser</title></head><body>\n\
<h1>Privacy</h1>\n\
<p>LoOS Browser has no socket code. It cannot send a request, a telemetry ping or a crash report.</p>\n\
<ul><li>No network: HTTP and HTTPS show a local explanation page.</li>\n\
<li>No telemetry and no accounts.</li>\n\
<li>History and bookmarks are plain files you can delete.</li>\n\
<li>No remote search provider. Search is local.</li></ul>\n\
<blockquote>Nothing leaves the machine unless the user started it, and this build cannot start it at all.</blockquote>\n\
<p><a href=\"index.html\">Back</a></p>\n\
</body></html>\n";

// ---------------------------------------------------------------- for the host (crates/modules/gui)
static mut INSTANCE: MaybeUninit<Desktop> = MaybeUninit::zeroed();

/// The single desktop object, kept in `.bss` (it is ~1 MB). All `desktop_*` calls take this pointer.
#[no_mangle]
pub extern "C" fn desktop_instance() -> *mut Desktop {
    // SAFETY: only the address is taken; the shell is single-threaded.
    unsafe { core::ptr::addr_of_mut!(INSTANCE) as *mut Desktop }
}

static mut SYSTEM_VFS: Option<(loos_vfs::Vfs, &'static str)> = None;

/// Ends the desktop: drops what it holds. It can be initialised again.
///
/// # Safety
/// `d` is [`desktop_instance`], and nothing uses its surfaces afterwards.
pub unsafe fn shutdown(d: *mut Desktop) {
    // SAFETY: per contract.
    let d = unsafe { &mut *d };
    d.reset();
    d.installer.be = core::ptr::null();
    // SAFETY: single-threaded shell.
    unsafe { *core::ptr::addr_of_mut!(SYSTEM_VFS) = None };
}

/// The file tree and its type for every desktop started from here on. Call before `desktop_init`.
pub fn set_system_vfs(vfs: loos_vfs::Vfs, fstype: &'static str) {
    // SAFETY: called from the kernel's single-threaded start-up.
    unsafe { *core::ptr::addr_of_mut!(SYSTEM_VFS) = Some((vfs, fstype)) };
}

/// Adds the folders and files every system starts with, where `fs` does not have them.
pub fn standard_files(fs: &mut loos_vfs::RamFs) {
    use loos_vfs::FileSystem;
    for d in ["Documents", "Downloads", "Music", "Pictures", "Desktop", "Web", ".config/loos-store"] {
        let p = alloc::format!("/home/user/{d}");
        if fs.stat(&p).is_err() {
            fs.add_dir(&p);
        }
    }
    for (p, text) in [
        ("/etc/hostname", "loos\n"),
        ("/etc/os-release", "NAME=\"LoOS\"\nID=loos\nPRETTY_NAME=\"LoOS\"\nHOME_URL=\"\"\n"),
        // `main`, `restricted` and `multiverse` fit the current transport; `universe` has a ~19 MiB index.
        ("/etc/apt/sources.list", "# LoOS package sources. HTTPS only; local HTTP mirrors are allowed.\ndeb https://archive.ubuntu.com/ubuntu noble main restricted universe multiverse\n"),
        ("/home/user/README.txt", README),
        ("/home/user/Desktop/Welcome.txt", README),
        ("/home/user/Web/index.html", WEB_INDEX),
        ("/home/user/Web/guide.html", WEB_GUIDE),
        ("/home/user/Web/privacy.html", WEB_PRIVACY),
    ] {
        if fs.stat(p).is_err() {
            fs.add_file(p, text.as_bytes(), 0o644);
        }
    }
}

/// Open `path` as a double-click in Files would (tests and `loos.open=`).
#[no_mangle]
pub unsafe extern "C" fn desktop_open_path(d: *mut Desktop, path: *const c_char) {
    unsafe { &mut *d }.open_file(unsafe { c_bytes(path) });
}
/// Settings to persist: copies the `[shell]` text (NUL-terminated) into `out` and returns its length when it changed
/// since the last call, 0 when it did not, -1 when it does not fit `cap` (the change is then not retried).
#[no_mangle]
pub unsafe extern "C" fn desktop_take_config(d: *mut Desktop, out: *mut c_char, cap: usize) -> i64 {
    let d = unsafe { &mut *d };
    let Some(text) = d.take_config() else { return 0 };
    if text.len() + 1 > cap {
        d.tell("Settings not saved", "They no longer fit the config area. Remove some custom keys.");
        return -1;
    }
    // SAFETY: out has cap bytes.
    unsafe {
        core::ptr::copy_nonoverlapping(text.as_ptr(), out as *mut u8, text.len());
        *out.add(text.len()) = 0;
    }
    text.len() as i64
}
/// The pending program start, if any: its command (one entry per line) is copied to `out` (NUL-terminated) and the
/// request is cleared. Returns the text length, 0 when nothing waits, -1 when `out` is too small (request dropped).
/// Restart or Shut down asked for from Start: [`POWER_RESTART`], [`POWER_OFF`], 0 = none. Settings are saved by the
/// host before it acts.
#[no_mangle]
pub unsafe extern "C" fn desktop_take_power(d: *mut Desktop) -> i32 {
    unsafe { d.as_mut() }.map_or(0, |d| core::mem::take(&mut d.power))
}

/// Runs a Start target as if picked there (`power:off`, `act:night`, ...): boot tests.
#[no_mangle]
pub unsafe extern "C" fn desktop_run_target(d: *mut Desktop, target: *const c_char) {
    if let Some(d) = unsafe { d.as_mut() } {
        let t = unsafe { c_bytes(target) };
        let mut it = ShellItem::EMPTY;
        let n = t.len().min(it.target.len() - 1);
        it.target[..n].copy_from_slice(&t[..n]);
        it.kind = ITEM_SETTING;
        unsafe { launch(&it, d as *mut Desktop as *mut c_void) };
    }
}

#[no_mangle]
pub unsafe extern "C" fn desktop_take_launch(d: *mut Desktop, out: *mut c_char, cap: usize) -> i64 {
    let d = unsafe { &mut *d };
    let Some(text) = d.launch.take() else { return 0 };
    if text.len() + 1 > cap {
        return -1;
    }
    // SAFETY: out has cap bytes.
    unsafe {
        core::ptr::copy_nonoverlapping(text.as_ptr(), out as *mut u8, text.len());
        *out.add(text.len()) = 0;
    }
    text.len() as i64
}
/// A started program has ended (`status` as `wait` reports it, negative when it could not start): tell the user.
#[no_mangle]
pub unsafe extern "C" fn desktop_launch_finished(d: *mut Desktop, status: i32) {
    let d = unsafe { &mut *d };
    let msg: &[u8] = if status < 0 { b"The program could not start\0" } else if status == 0 { b"The program finished\0" } else { b"The program ended with an error\0" };
    crate::filemgr::set_status(&mut d.files, msg);
    crate::filemgr::refresh(&mut d.files);
    d.aw[A_FILES].dirty = true;
    d.reload_apps(); // an installer may just have added its shortcuts
}

#[no_mangle]
pub unsafe extern "C" fn desktop_set_log(d: *mut Desktop, log: Option<LogFn>, aux: *mut c_void) {
    let d = unsafe { &mut *d };
    d.log = log;
    d.aux = aux;
}
/// Sign-in check used by the boot self-test. Returns the `auth_result` code (0 = ok, 1 = bad password, 2 = locked, 3 = no such user).
#[no_mangle]
pub unsafe extern "C" fn desktop_login_try(d: *mut Desktop, user: *const c_char, password: *const c_char, now_ms: u64) -> i32 {
    let d = unsafe { &mut *d };
    let mut retry = 0u32;
    unsafe { crate::session::session_login(&mut d.session, user, password, now_ms, &mut retry) }
}
#[no_mangle]
pub unsafe extern "C" fn desktop_apply_look(d: *mut Desktop, id: *const c_char) -> bool {
    unsafe { &mut *d }.apply_look(unsafe { c_bytes(id) })
}
#[no_mangle]
pub unsafe extern "C" fn desktop_theme_desktop(d: *const Desktop) -> u32 {
    unsafe { &*d }.comp.theme.desktop
}
#[no_mangle]
pub unsafe extern "C" fn desktop_window_count(d: *const Desktop) -> i32 {
    unsafe { &*d }.comp.nwin
}
#[no_mangle]
pub unsafe extern "C" fn desktop_scale_pct(d: *const Desktop) -> u32 {
    unsafe { &*d }.comp.scale_pct
}

#[no_mangle]
pub extern "C" fn desktop_auto_scale(w: i32, h: i32) -> i32 {
    auto_scale(w, h)
}
#[no_mangle]
pub unsafe extern "C" fn desktop_init(d: *mut Desktop, backbuf: *mut u32, w: i32, h: i32, scale_pct: i32, alloc: AllocFn, aux: *mut c_void) -> bool {
    unsafe { &mut *d }.init(backbuf, w, h, scale_pct, alloc, aux)
}
#[no_mangle]
pub unsafe extern "C" fn desktop_init_installer(d: *mut Desktop, backbuf: *mut u32, w: i32, h: i32, scale_pct: i32, alloc: AllocFn, aux: *mut c_void, be: *const ShellInstBackend) -> bool {
    unsafe { (&mut *d).init_installer(backbuf, w, h, scale_pct, alloc, aux, be) }
}
#[no_mangle]
pub unsafe extern "C" fn desktop_installer_wants_live(d: *const Desktop) -> bool {
    let d = unsafe { &*d };
    d.mode == MODE_INSTALLER && d.installer.live_requested
}
#[no_mangle]
pub unsafe extern "C" fn desktop_init_recovery(d: *mut Desktop, backbuf: *mut u32, w: i32, h: i32, scale_pct: i32, alloc: AllocFn, aux: *mut c_void, be: *const c_void) -> bool {
    // SAFETY: `be` is the kernel's static `RecoveryBackend`.
    let Some(be) = (unsafe { be.cast::<crate::recovery::RecoveryBackend>().as_ref() }) else { return false };
    unsafe { (&mut *d).init_recovery(backbuf, w, h, scale_pct, alloc, aux, be) }
}
/// Does the repair the screen is showing as under way; the host calls this after presenting that frame.
#[no_mangle]
pub unsafe extern "C" fn desktop_recovery_run(d: *mut Desktop) {
    // SAFETY: the running desktop.
    let d = unsafe { &mut *d };
    if !d.installer.repaint && d.recovery.as_mut().is_some_and(|r| r.run()) {
        d.aw_installer.dirty = true;
    }
}
#[no_mangle]
pub unsafe extern "C" fn desktop_init_login(d: *mut Desktop, backbuf: *mut u32, w: i32, h: i32, scale_pct: i32, alloc: AllocFn, aux: *mut c_void, accounts: *const c_char, iters: u32) -> bool {
    unsafe { (&mut *d).init_login(backbuf, w, h, scale_pct, alloc, aux, accounts, iters) }
}
#[no_mangle]
pub unsafe extern "C" fn desktop_login_done(d: *const Desktop, user_out: *mut c_char, cap: usize) -> bool {
    let d = unsafe { &*d };
    if d.mode != MODE_LOGIN || d.session.state != 1 {
        return false;
    }
    if !user_out.is_null() && cap > 0 {
        let u = nul(&d.session.user);
        let n = u.len().min(cap - 1);
        // SAFETY: caller provides `cap` bytes.
        unsafe {
            core::ptr::copy_nonoverlapping(u.as_ptr(), user_out as *mut u8, n);
            *user_out.add(n) = 0;
        }
    }
    true
}
/// The sound card: its name for the tray, its level setter (called now with the saved level, then on every change)
/// and the volume-change chime.
#[no_mangle]
pub unsafe extern "C" fn desktop_set_audio(d: *mut Desktop, device: *const c_char, set: Option<unsafe extern "C" fn(i32, bool)>, chime: Option<unsafe extern "C" fn()>) {
    let Some(d) = (unsafe { d.as_mut() }) else { return };
    let Some(m) = d.mem.as_mut() else { return };
    let mut a = crate::backend::AudioState { volume: d.taskbar.volume, muted: d.taskbar.muted, device: [0; 48] };
    let name = unsafe { crate::ffi::c_bytes(device) };
    let n = name.len().min(47);
    a.device[..n].copy_from_slice(&name[..n]);
    m.audio = Some(a);
    m.audio_set_hook = set;
    m.chime_hook = chime;
    if let Some(f) = set {
        unsafe { f(a.volume, a.muted) }; // the card starts at the level the user left
    }
    d.poll_tray();
}
#[no_mangle]
pub unsafe extern "C" fn desktop_apply_config(d: *mut Desktop, text: *const c_char) {
    unsafe { &mut *d }.apply_config(unsafe { c_bytes(text) });
}
#[no_mangle]
pub unsafe extern "C" fn desktop_open_url(d: *mut Desktop, url: *const c_char) {
    unsafe { &mut *d }.open_url(unsafe { c_bytes(url) });
}
#[no_mangle]
pub unsafe extern "C" fn desktop_pointer(d: *mut Desktop, dx: i32, dy: i32, buttons: u32) {
    unsafe { &mut *d }.pointer(dx, dy, buttons);
}
#[no_mangle]
pub unsafe extern "C" fn desktop_pointer_to(d: *mut Desktop, x: i32, y: i32, buttons: u32) {
    let d = unsafe { &mut *d };
    let (dx, dy) = (x - d.mx, y - d.my);
    d.pointer(dx, dy, buttons);
}
#[no_mangle]
pub unsafe extern "C" fn desktop_key(d: *mut Desktop, key: u32, ch: u32, mods: u32, down: bool) {
    unsafe { &mut *d }.key(key, ch, mods, down);
}
#[no_mangle]
pub unsafe extern "C" fn desktop_tick(d: *mut Desktop, now_ms: u32, hour: i32, minute: i32) {
    unsafe { &mut *d }.tick(now_ms, hour, minute);
}
#[no_mangle]
pub unsafe extern "C" fn desktop_set_date(d: *mut Desktop, day: i32, month: i32, year: i32) {
    unsafe { crate::taskbar::taskbar_set_date(&mut (*d).taskbar, day, month, year) };
}
#[no_mangle]
pub unsafe extern "C" fn desktop_render(d: *mut Desktop) -> Rect {
    unsafe { &mut *d }.render()
}
#[no_mangle]
pub unsafe extern "C" fn desktop_render_all(d: *mut Desktop) {
    unsafe { &mut *d }.render_all();
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub unsafe extern "C" fn test_alloc(bytes: usize, _aux: *mut c_void) -> *mut c_void {
        let mut v = alloc::vec![0u32; bytes / 4];
        let p = v.as_mut_ptr();
        core::mem::forget(v);
        p as *mut c_void
    }

    pub fn desk(w: i32, h: i32) -> (Box<Desktop>, alloc::vec::Vec<u32>) {
        let mut back = alloc::vec![0u32; (w * h) as usize];
        let mut d = Desktop::boxed();
        assert!(d.init(back.as_mut_ptr(), w, h, 0, test_alloc, core::ptr::null_mut()));
        // The boot desktop is bare; tests that need windows get the usual three explicitly.
        for slot in [0, 2, 1] {
            d.open(slot);
        }
        d.tick(1000, 9, 41);
        d.render_all();
        (d, back)
    }

    #[test]
    fn startup_opens_no_apps() {
        let _g = crate::test_lock();
        let mut back = alloc::vec![0u32; 800 * 600];
        let mut d = Desktop::boxed();
        assert!(d.init(back.as_mut_ptr(), 800, 600, 0, test_alloc, core::ptr::null_mut()));
        assert_eq!(d.comp.nwin, 0, "no app window opens at startup");
        assert!(d.aw.iter().all(|w| !w.is_open()), "Files, Task Manager and Settings stay closed");
    }

    #[test]
    fn night_light_tints_every_pixel_once() {
        let _g = crate::test_lock();
        let (mut d, fb) = desk(1024, 768);
        (d.night, d.taskbar.brightness) = (70, 60);
        d.render_all();
        let whole = fb.clone();
        for _ in 0..3 {
            d.comp.damage.add(Rect::new(400, 10, 200, 100));
            d.comp.damage.add(Rect::new(600, 500, 100, 200));
            d.overlay_damage.add(Rect::new(300, 300, 64, 64));
            d.render();
        }
        assert!(whole == fb, "drawing parts again changes nothing");
    }

    static SETUP_CFG: std::sync::Mutex<Option<crate::installer::InstConfig>> = std::sync::Mutex::new(None);

    unsafe extern "C" fn one_disk(_: *mut c_void, out: *mut crate::installer::InstDisk, _: i32) -> i32 {
        let mut d = crate::installer::InstDisk::EMPTY;
        d.name[..3].copy_from_slice(b"sda");
        d.bytes = 8 << 30;
        unsafe { out.write(d) };
        1
    }
    unsafe extern "C" fn keep_cfg(_: *mut c_void, cfg: *const crate::installer::InstConfig, _: *mut c_char, _: usize) -> bool {
        *SETUP_CFG.lock().unwrap() = Some(unsafe { *cfg });
        true
    }

    #[test]
    fn setup_can_be_completed_with_the_keyboard_alone() {
        use crate::compositor::{KEY_ENTER, KEY_TAB};
        let _g = crate::test_lock();
        let be = ShellInstBackend { list_disks: Some(one_disk), begin: Some(keep_cfg), step: None, reboot: None, user: core::ptr::null_mut() };
        let mut back = alloc::vec![0u32; 1024 * 768];
        let mut d = Desktop::boxed();
        assert!(unsafe { d.init_installer(back.as_mut_ptr(), 1024, 768, 0, test_alloc, core::ptr::null_mut(), &be) });
        let mut now = 1000;
        let mut tick = |d: &mut Desktop| {
            now += 16;
            d.tick(now, 9, 41);
        };
        tick(&mut d);
        let mut press = |d: &mut Desktop, key: u32| {
            d.key(key, 0, 0, true);
            tick(d);
            d.key(key, 0, 0, false);
            tick(d);
        };
        let type_text = |d: &mut Desktop, s: &str| {
            for c in s.bytes() {
                d.key(c as u32, c as u32, 0, true);
                d.key(c as u32, 0, 0, false);
            }
        };
        press(&mut d, KEY_ENTER); // welcome
        press(&mut d, KEY_ENTER); // appearance
        press(&mut d, KEY_ENTER); // disk
        assert_eq!(d.installer.page, crate::installer::IP_ACCOUNT);
        type_text(&mut d, "Ada");
        press(&mut d, KEY_TAB);
        press(&mut d, KEY_TAB);
        press(&mut d, KEY_TAB);
        type_text(&mut d, "horse9staple");
        press(&mut d, KEY_TAB);
        type_text(&mut d, "horse9staple");
        press(&mut d, KEY_ENTER);
        assert_eq!(d.installer.page, crate::installer::IP_PRIVACY);
        press(&mut d, KEY_ENTER);
        assert_eq!(d.installer.page, crate::installer::IP_REVIEW);
        press(&mut d, KEY_ENTER);
        assert!(SETUP_CFG.lock().unwrap().is_none(), "Enter alone must not erase a disk");
        press(&mut d, KEY_TAB);
        press(&mut d, KEY_TAB);
        press(&mut d, KEY_ENTER);
        let cfg = SETUP_CFG.lock().unwrap().take().expect("the install began");
        assert_eq!(&cfg.username[..4], b"ada\0");
        assert_eq!(&cfg.password[..13], b"horse9staple\0");
        assert_eq!(&cfg.accent_hex, b"#B4BEFE\0");
        assert!(cfg.net_blocked && !cfg.theme_light);
    }

    #[test]
    fn boots_renders_and_opens_apps() {
        let _g = crate::test_lock();
        let (mut d, back) = desk(1280, 720);
        assert!(back.iter().any(|&p| p != 0), "something was painted");
        d.open(A_CALC);
        d.open(A_TERM);
        d.tick(1100, 9, 42);
        assert!(d.render().w > 0, "opening apps damages the screen");
        assert!(d.aw[A_CALC].is_open() && d.aw[A_TERM].is_open());
    }

    #[test]
    fn several_processors_paint_the_same_pixels_as_one() {
        let _g = crate::test_lock();
        let paint = || {
            let (mut d, back) = desk(1920, 1080);
            let mut shots = alloc::vec![back.clone()];
            let mut step = |d: &mut Desktop, t: u32| {
                d.tick(t, 9, 42);
                d.render();
                shots.push(back.clone());
            };
            d.open(A_CALC);
            d.open(A_FILES);
            step(&mut d, 1100);
            d.pointer(300, 200, 1); // a drag or a press, whatever is there
            d.pointer(40, 30, 1);
            step(&mut d, 1200);
            d.pointer(0, 0, 0);
            d.night = 60;
            d.comp.damage_all();
            step(&mut d, 1300);
            let win = d.host_open(b"program", 900, 700, true, Some((200, 100)));
            let px: alloc::vec::Vec<u32> = (0..900 * 700u32).map(|i| 0xff00_0000 | i.wrapping_mul(2_654_435_761) >> 8).collect();
            d.host_frame(win, 900, 700, Rect::new(0, 0, 900, 700), &px);
            step(&mut d, 1400);
            d.host_frame(win, 900, 700, Rect::new(100, 50, 640, 400), &px[..640 * 400]);
            step(&mut d, 1500);
            shots
        };
        crate::bands::set_parallel(None);
        let one = paint();
        crate::bands::set_parallel(Some(crate::bands::on_threads));
        let many = paint();
        crate::bands::set_parallel(None);
        for (i, (a, b)) in one.iter().zip(&many).enumerate() {
            let bad = a.iter().zip(b).position(|(a, b)| a != b);
            assert!(bad.is_none(), "step {i}: pixel {:?} differs", bad.map(|p| (p % 1920, p / 1920)));
        }
        assert!(one.windows(2).all(|w| w[0] != w[1]), "every step changed something");
    }

    #[test]
    fn store_opens_and_paints() {
        let _g = crate::test_lock();
        let (mut d, back) = desk(1280, 720);
        // Launch it the way Start does, not by reaching for the slot.
        let mut found = None;
        for i in 0..d.inv.n as usize {
            if nul(&d.inv.item[i].target) == b"loos-store.exe" {
                found = Some(i);
            }
        }
        let i = found.expect("the Store is discoverable in Start");
        // SAFETY: the item lives in the desktop inventory; the desktop outlives the call.
        unsafe { launch(&d.inv.item[i] as *const _, &mut *d as *mut Desktop as *mut c_void) };
        assert!(d.aw[A_STORE].is_open(), "the Store window opens");
        d.tick(1200, 9, 42);
        assert!(d.render().w > 0);
        assert!(back.iter().any(|&p| p != 0));
    }

    #[test]
    fn config_lines_reach_the_backend_and_account_section_stops_parsing() {
        let _g = crate::test_lock();
        let (mut d, _b) = desk(1024, 600);
        d.apply_config(b"hostname=box\nui.base=nord\nbogus=1\n[accounts]\nui.base=dark\n");
        let mut v = [0u8; 16];
        assert!(d.be.cfg_get(b"hostname\0", &mut v));
        assert_eq!(nul(&v), b"box");
        assert!(d.be.cfg_get(b"ui.base\0", &mut v));
        assert_eq!(nul(&v), b"nord");
        assert!(!d.be.cfg_get(b"bogus\0", &mut v));
    }

    #[test]
    fn a_look_restyles_taskbar_and_window_manager_and_night_light_reaches_the_blit() {
        let _g = crate::test_lock();
        let (mut d, _b) = desk(1280, 720);
        let tiler = crate::look::look_index("tiler").unwrap();
        crate::look::store_look(&d.be, &crate::look::LOOKS[tiler]);
        crate::settings::apply(&mut d.settings);
        d.settings.changes += 1; // what the Settings card does
        d.tick(2000, 9, 42);
        assert!(d.taskbar.top && !d.taskbar.centered, "taskbar follows the look");
        assert!(d.wm.tiling && d.wm.gap == 8 && d.wm.focus_mode == 1, "window manager follows the look");

        cfg_set_int(&d.be, b"ui.night\0", 100);
        d.settings.changes += 1;
        d.tick(2100, 9, 42);
        assert_eq!(d.night, 100);
        d.render_all();
        let px = d.fb.px;
        // SAFETY: the back buffer holds w*h pixels.
        let any_warm = (0..1280 * 720).any(|i| unsafe { *px.add(i) } & 0xFF < (unsafe { *px.add(i) } >> 16 & 0xFF) / 2);
        assert!(any_warm, "blue is cut well below red somewhere");
    }

    #[test]
    fn palette_actions_and_kernel_look_option_work() {
        let _g = crate::test_lock();
        let (mut d, _b) = desk(1024, 600);
        assert!(d.apply_look(b"tiler") && !d.apply_look(b"nope"));
        assert!(d.wm.tiling && d.taskbar.top);
        d.run_action(b"act:tiling");
        assert!(!d.wm.tiling);
        d.run_action(b"act:night");
        assert_eq!(d.night, 60);
        d.apply_config(b"ui.night=0\n");
        assert_eq!(d.night, 0);
        let looks = (0..d.inv.n as usize).filter(|&i| nul(&d.inv.item[i].target).starts_with(b"look:")).count();
        assert_eq!(looks, crate::look::LOOKS.len());
    }

    #[test]
    fn window_and_app_shortcuts() {
        use crate::compositor::{KEY_ESC, KEY_HOME, KEY_LEFT, KEY_RIGHT, KEY_UP, MOD_SHIFT, WF_MINIMIZED};
        let _g = crate::test_lock();
        let (mut d, _b) = desk(1280, 720);
        d.tick(10_000, 9, 41);
        let press = |d: &mut Desktop, k: u32, m: u32| {
            d.key(k, 0, m, true);
            d.key(k, 0, m, false);
        };
        let minimized = |d: &Desktop| (0..d.comp.nwin as usize).filter(|&i| d.comp.get(d.comp.order[i]).is_some_and(|w| w.flags & WF_MINIMIZED != 0)).count();
        let n = d.comp.nwin as usize;
        // Super+M, Super+Shift+M
        press(&mut d, b'm' as u32, MOD_SUPER);
        assert_eq!(minimized(&d), n);
        press(&mut d, b'm' as u32, MOD_SUPER | MOD_SHIFT);
        assert_eq!(minimized(&d), 0);
        // Super+Home keeps the active one, and again brings the rest back
        let f = d.comp.focus;
        press(&mut d, KEY_HOME, MOD_SUPER);
        assert_eq!(minimized(&d), n - 1);
        assert!(d.comp.get(f).unwrap().flags & WF_MINIMIZED == 0);
        press(&mut d, KEY_HOME, MOD_SUPER);
        assert_eq!(minimized(&d), 0);
        // Super+Shift+Up: full height
        let f = d.comp.focus;
        press(&mut d, KEY_UP, MOD_SUPER | MOD_SHIFT);
        let w = d.comp.get(f).unwrap().rect;
        let a = crate::wm::monitor_work_area(&d.wm, 0);
        assert_eq!((w.y, w.h), (a.y, a.h));
        // apps: Super+E, Super+I, Ctrl+Shift+Esc focus them
        d.aw[A_FILES].close();
        press(&mut d, b'e' as u32, MOD_SUPER);
        assert!(d.aw[A_FILES].is_open());
        press(&mut d, KEY_ESC, MOD_CTRL | MOD_SHIFT);
        assert_eq!(d.comp.focus, d.aw[A_TASKS].win);
        // virtual desktops
        press(&mut d, KEY_RIGHT, MOD_CTRL | MOD_SUPER);
        assert_eq!(d.comp.cur_desktop, 1);
        press(&mut d, KEY_LEFT, MOD_CTRL | MOD_SUPER);
        press(&mut d, KEY_LEFT, MOD_CTRL | MOD_SUPER);
        assert_eq!(d.comp.cur_desktop, 0, "stops at the first");
        // Super+A Quick Settings, Ctrl+Super+N Do not disturb (Super+N still opens the center)
        press(&mut d, b'a' as u32, MOD_SUPER);
        assert_eq!(d.taskbar.flyout, 1);
        press(&mut d, b'n' as u32, MOD_CTRL | MOD_SUPER);
        assert!(d.notify.dnd);
        // Alt+F4 with no window: the power menu
        d.comp.focus = 0;
        press(&mut d, crate::compositor::KEY_F4, crate::compositor::MOD_ALT);
        assert!(d.taskbar.menu.open && d.taskbar.menu.kind == crate::menu::KIND_POWER);
        d.taskbar.picked = (crate::menu::KIND_POWER, 0, PM_OFF);
        d.take_pick();
        assert_eq!(d.power, POWER_OFF);
    }

    #[test]
    fn desktop_new_sort_select_all_and_screenshot() {
        let _g = crate::test_lock();
        let (mut d, _b) = desk(1280, 720);
        d.tick(10_000, 9, 41);
        let pick = |d: &mut Desktop, code: u16| {
            d.taskbar.picked = (crate::menu::KIND_DESKTOP, 0, code);
            d.take_pick();
        };
        let before = d.icons.n;
        pick(&mut d, DM_NEW_FOLDER);
        pick(&mut d, DM_NEW_FOLDER);
        pick(&mut d, DM_NEW_TEXT);
        assert_eq!(d.icons.n, before + 3);
        let names: alloc::vec::Vec<_> = d.icons.items[..d.icons.n as usize].iter().map(|i| alloc::string::String::from_utf8_lossy(i.name()).into_owned()).collect();
        for n in ["New folder", "New folder (2)", "New Text Document.txt"] {
            assert!(names.iter().any(|x| x == n), "{names:?}");
        }
        assert!(d.icons.rename != 0, "the new one is being named");
        d.key(crate::compositor::KEY_ESC, 0, 0, true);
        // sort by name: list order (Files, Home, folders, then files)
        d.icons.items[2].slot = 40;
        crate::deskicons::save_positions(&d.icons, &d.be);
        pick(&mut d, DM_SORT);
        let slots: alloc::vec::Vec<i32> = d.icons.items[..d.icons.n as usize].iter().map(|i| i.slot).collect();
        assert_eq!(slots, (0..d.icons.n).collect::<alloc::vec::Vec<_>>());
        // Ctrl+A on the desktop
        d.comp.focus = 0;
        d.key(b'a' as u32, 0, MOD_CTRL, true);
        assert_eq!(d.icons.selected().len(), d.icons.n as usize);
        // Super+Shift+S: a PNG that decodes back to the screen
        d.key(b's' as u32, 0, MOD_SUPER | crate::compositor::MOD_SHIFT, true);
        let mut buf = alloc::vec![0u8; 4 << 20];
        let n = d.be.fs_read(c"/home/user/Pictures/Screenshots/Screenshot (1).png".as_ptr(), buf.as_mut_ptr() as *mut c_char, buf.len());
        assert!(n > 0);
        let img = crate::image::decode(&buf[..n as usize]).unwrap();
        assert_eq!((img.w, img.h), (1280, 720));
        let px = unsafe { core::slice::from_raw_parts(d.fb.px, 1280 * 720) };
        assert!(img.px.iter().zip(px).all(|(a, b)| a & 0xFF_FFFF == b & 0xFF_FFFF));
        d.key(b's' as u32, 0, MOD_SUPER | crate::compositor::MOD_SHIFT, true);
        assert!(d.be.fs_read(c"/home/user/Pictures/Screenshots/Screenshot (2).png".as_ptr(), buf.as_mut_ptr() as *mut c_char, 8) > 0, "a new name each time");
    }

    #[test]
    fn a_program_is_asked_about_once_and_the_answer_is_kept() {
        let _g = crate::test_lock();
        let (mut d, _b) = desk(1280, 720);
        static SAID: core::sync::atomic::AtomicI32 = core::sync::atomic::AtomicI32::new(0);
        use core::sync::atomic::Ordering::SeqCst;
        unsafe extern "C" fn said(_: *const c_char, r: i32, ok: bool, _: *mut c_void) {
            SAID.store(r * 10 + i32::from(ok), SeqCst);
        }
        let ask = |d: &mut Desktop, app: &[u8], r| crate::perms::request(&mut d.perms, app, r, Some(said), core::ptr::null_mut());
        let click = |d: &mut Desktop, i: i32| {
            let r = crate::perms::prompt_rect(&d.comp);
            (d.mx, d.my) = (r.x + 16 + i * 146 + 60, r.y + r.h - 30);
            d.pointer(0, 0, 1);
            d.pointer(0, 0, 0);
        };
        // The question is over everything, and the keyboard does not get past it.
        assert_eq!(ask(&mut d, b"maps\0", 4), crate::perms::PERM_ASK);
        let open = d.comp.focus;
        d.tick(20_000, 9, 41);
        let r = crate::perms::prompt_rect(&d.comp);
        let px = unsafe { *d.fb.px.add(((r.y - 1) * 1280 + r.x + r.w / 2) as usize) };
        assert_eq!(px & 0xFF_FFFF, d.comp.theme.accent & 0xFF_FFFF, "it can be seen");
        d.key(crate::compositor::KEY_ESC + 1, 0, 0, true);
        click(&mut d, 1);
        assert_eq!((SAID.load(SeqCst), d.comp.focus), (41, open));
        assert_eq!(ask(&mut d, b"maps\0", 4), crate::perms::PERM_ALLOW, "not asked again");
        // Something else is another question, and Esc is no.
        assert_eq!(ask(&mut d, b"maps\0", 5), crate::perms::PERM_ASK);
        d.key(crate::compositor::KEY_ESC, 0, 0, true);
        assert_eq!(SAID.load(SeqCst), 50);
        ask(&mut d, b"once = more\0", 5);
        click(&mut d, 0);
        assert_eq!(SAID.load(SeqCst), 51);
        // A program's first notification waits for the answer and then shows.
        let before = crate::notify::count(&d.notify);
        crate::notify::publish(&mut d.notify, b"mail\0", b"New\0", b"text\0", 0, b"", 0);
        assert_eq!(crate::notify::count(&d.notify), before);
        click(&mut d, 1);
        assert_eq!(crate::notify::count(&d.notify), before + 1);
        // What was said for good is there after a restart; "once" is not.
        let text = crate::config::save_text(&d.be);
        let shown = alloc::string::String::from_utf8(text.clone()).unwrap();
        assert!(shown.ends_with("[permissions]\nmaps=location:allow\nmail=notifications:allow\n") || shown.contains("maps=location:allow bluetooth:"), "{shown}");
        assert!(!shown.contains("once"), "{shown}");
        let (mut n, _b2) = desk(1280, 720);
        n.apply_config(&text);
        assert_eq!((ask(&mut n, b"maps\0", 4), ask(&mut n, b"mail\0", 3)), (crate::perms::PERM_ALLOW, crate::perms::PERM_ALLOW));
        assert_eq!(ask(&mut n, b"once = more\0", 5), crate::perms::PERM_ASK);
    }

    #[test]
    fn a_picture_becomes_the_wallpaper_and_a_bad_one_says_why() {
        let _g = crate::test_lock();
        let (mut d, _b) = desk(1280, 720);
        let jpg = include_bytes!("../testdata/grad420.jpg");
        d.be.fs_mkdir(c"/home/user/Pictures".as_ptr());
        assert!(d.be.fs_write(c"/home/user/Pictures/w.jpg".as_ptr(), jpg.as_ptr() as *const c_char, jpg.len()));
        assert!(d.be.fs_write(c"/home/user/Pictures/bad.png".as_ptr(), b"\x89PNG\r\n\x1a\nno".as_ptr() as *const c_char, 10));
        assert!(d.comp.wall_image.is_null());
        d.set_wallpaper_file(b"/home/user/Pictures/w.jpg");
        assert_eq!(d.comp.style.wallpaper, 4);
        assert_eq!(crate::config::get(&d.be, "ui.wallpaper_image"), "/home/user/Pictures/w.jpg");
        assert!(!d.comp.wall_image.is_null());
        let want = crate::image::fit(&crate::image::decode(jpg).unwrap(), 1280, 720, 0, d.comp.theme.desktop);
        assert!(**d.wall_px.as_ref().unwrap() == want);
        let gen = d.comp.wall_gen;
        // the same settings again load nothing; another fit does
        d.sync_wallpaper();
        assert_eq!(d.comp.wall_gen, gen);
        crate::config::set(&d.be, "ui.wallpaper_fit", "3");
        d.sync_wallpaper();
        assert_ne!(d.comp.wall_gen, gen);
        assert_eq!(d.wall_px.as_ref().unwrap()[0], d.comp.theme.desktop | 0xFF00_0000, "centred: bars in the desktop colour");
        // an unreadable picture: back to the gradient, and a notification
        let before = crate::notify::count(&d.notify);
        d.set_wallpaper_file(b"/home/user/Pictures/bad.png");
        assert!(d.comp.wall_image.is_null() && d.wall_px.is_none());
        assert_eq!(crate::notify::count(&d.notify), before + 1);
        // the gradient is drawn where the picture would be (no crash on a null picture in style 4)
        d.tick(10_000, 9, 41);
    }

    #[test]
    fn double_clicked_programs_in_the_compat_volume_become_launch_requests() {
        let _g = crate::test_lock();
        let (mut d, _b) = desk(1280, 720);
        let be = d.be;
        assert!(be.fs_write(c"/home/game.exe".as_ptr(), b"MZ".as_ptr() as *const c_char, 2));
        let dp = &mut *d as *mut Desktop;
        let mut out = [0u8; 512];
        assert_eq!(unsafe { desktop_take_launch(dp, out.as_mut_ptr() as *mut c_char, 512) }, 0, "nothing yet");
        d.open_file(b"/home/game.exe");
        let n = unsafe { desktop_take_launch(dp, out.as_mut_ptr() as *mut c_char, 512) } as usize;
        let text = core::str::from_utf8(&out[..n]).unwrap();
        assert!(n > 0, "status: {}", core::str::from_utf8(crate::filemgr::bytes0(&d.files.status)).unwrap());
        assert!(text.contains("/usr/bin/wine64\nstart\n/wait\n/unix\n/home/game.exe\n"), "{text}");
        assert_eq!(unsafe { desktop_take_launch(dp, out.as_mut_ptr() as *mut c_char, 512) }, 0, "taken once");
        unsafe { desktop_launch_finished(dp, 0) };
    }

    #[test]
    fn documents_open_with_their_associated_app() {
        let _g = crate::test_lock();
        let (mut d, _b) = desk(1280, 720);
        let be = d.be;
        assert!(be.fs_write(c"/home/kwrite".as_ptr(), b"\x7fELF\x02".as_ptr() as *const c_char, 5));
        assert!(be.fs_write(c"/home/a.odt".as_ptr(), b"PK".as_ptr() as *const c_char, 2));
        let dp = &mut *d as *mut Desktop;
        // a text file goes to Notepad by default
        assert!(be.fs_write(c"/home/user/n.txt".as_ptr(), b"hi".as_ptr() as *const c_char, 2));
        d.open_file(b"/home/user/n.txt");
        let mut out = [0u8; 512];
        let mut take = |dp| unsafe { desktop_take_launch(dp, out.as_mut_ptr() as *mut c_char, 512) as usize };
        assert!(d.aw[A_NOTEPAD].is_open() && take(dp) == 0, "status: {}", core::str::from_utf8(crate::filemgr::bytes0(&d.files.status)).unwrap());
        // an unlisted document says how to get one
        d.open_file(b"/home/a.odt");
        assert_eq!(take(dp), 0);
        assert!(crate::filemgr::bytes0(&d.files.status).ends_with(b"set files.open_with)"));
        // a program handler gets the file as its argument
        d.apply_config(b"files.open_with=odt=/programs/home/kwrite\n"); // a saved name from before
        d.open_file(b"/home/a.odt");
        let n = take(dp);
        assert_eq!(&out[..n], b"/home/kwrite\n/home/a.odt\n");
        unsafe { desktop_launch_finished(dp, 0) };
    }

    /// Clicks the centre of the Settings control the accessibility registry names `label` (window must be on top).
    fn click_settings_control(d: &mut Desktop, label: &[u8]) {
        d.aw[A_SETTINGS].dirty = true;
        d.tick(3000, 9, 42);
        let ui = &d.aw[A_SETTINGS].ui;
        let item = ui.a11y[..ui.na11y as usize].iter().find(|a| nul(&a.name) == label).expect("control is on the page");
        let win = d.comp.get_mut(d.aw[A_SETTINGS].win).map(|w| *w).unwrap();
        let cr = d.comp.client_rect(&win);
        let (x, y) = (cr.x + item.rect.x + item.rect.w / 2, cr.y + item.rect.y + item.rect.h / 2);
        d.pointer(x - d.mx, y - d.my, 0);
        d.pointer(0, 0, 1);
        d.pointer(0, 0, 0);
        d.tick(3100, 9, 42);
    }

    #[test]
    fn a_settings_toggle_reaches_the_saved_config_text_once() {
        let _g = crate::test_lock();
        let (mut d, _b) = desk(1280, 720);
        d.apply_config(b"LOOSCFG1\nhostname=box\nnet.hard_off=1\n[accounts]\naccount x\n");
        assert!(d.be.net_off_get(), "the installer's network choice reaches the hard switch");
        assert!(d.take_config().is_none(), "the first call records the boot baseline");
        assert!(!crate::config::boolean(&d.be, "ui.reduce_motion"));
        d.settings.page = crate::settings::PG_ACCESS;
        click_settings_control(&mut d, b"Reduce motion");
        assert!(crate::config::boolean(&d.be, "ui.reduce_motion"), "the GUI toggle wrote the key");
        assert!(d.comp.reduce_motion, "and it applied live");
        let text = d.take_config().expect("a change is reported");
        let text = core::str::from_utf8(&text).unwrap();
        assert!(text.starts_with("[shell]\n") && text.contains("\nui.reduce_motion=1\n"), "{text}");
        assert!(!text.contains("hostname"), "installer-owned keys are not copied: {text}");
        assert!(d.take_config().is_none(), "reported once");

        // a fresh desktop given the machine config plus the saved slot comes back the same
        let (mut d2, _b2) = desk(1280, 720);
        d2.apply_config(b"LOOSCFG1\nhostname=box\n");
        d2.apply_config(text.as_bytes());
        assert!(d2.comp.reduce_motion);
        assert_eq!(crate::config::save_text(&d2.be), text.as_bytes());
    }

    #[test]
    fn ui_scale_zero_means_the_boot_scale() {
        let _g = crate::test_lock();
        let (mut d, _b) = desk(1280, 720);
        let boot = d.comp.scale_pct;
        d.apply_config(b"ui.scale=150\n");
        assert_eq!(d.comp.scale_pct, 150);
        d.apply_config(b"ui.scale=0\n");
        assert_eq!(d.comp.scale_pct, boot);
        assert!(!core::str::from_utf8(&crate::config::save_text(&d.be)).unwrap().contains("ui.scale"), "automatic is the default: not saved");
    }

    #[test]
    fn rejects_unsupported_sizes() {
        let _g = crate::test_lock();
        let mut d = Desktop::boxed();
        let mut b = alloc::vec![0u32; 16];
        assert!(!d.init(b.as_mut_ptr(), 320, 200, 0, tests::test_alloc, core::ptr::null_mut()));
    }

    // ---- live ISO Try / Install desktop flow
    use core::sync::atomic::{AtomicI32, Ordering};
    static FAKE_BEGIN: AtomicI32 = AtomicI32::new(0);
    static FAKE_STEP: AtomicI32 = AtomicI32::new(0);
    static FAKE_REBOOT: AtomicI32 = AtomicI32::new(0);
    static FAKE_CFG_OK: AtomicI32 = AtomicI32::new(0);

    unsafe extern "C" fn fake_list_disks(_u: *mut c_void, out: *mut crate::installer::InstDisk, max: i32) -> i32 {
        if out.is_null() || max < 1 {
            return 0;
        }
        let mut d = crate::installer::InstDisk::EMPTY;
        let name = b"fake-disk";
        let model = b"QEMU test disk";
        d.name[..name.len()].copy_from_slice(name);
        d.model[..model.len()].copy_from_slice(model);
        d.bytes = 4 << 30;
        unsafe { *out = d };
        1
    }
    unsafe extern "C" fn fake_begin(_u: *mut c_void, cfg: *const crate::installer::InstConfig, _err: *mut c_char, _cap: usize) -> bool {
        FAKE_BEGIN.fetch_add(1, Ordering::SeqCst);
        if let Some(cfg) = unsafe { cfg.as_ref() } {
            if cfg.disk == 0 && nul(&cfg.username) == b"ada" && nul(&cfg.hostname) == b"loos-live" && nul(&cfg.display) == b"Ada" {
                FAKE_CFG_OK.fetch_add(1, Ordering::SeqCst);
            }
        }
        true
    }
    unsafe extern "C" fn fake_step(
        _u: *mut c_void, _pct: *mut i32, _msg: *mut c_char, _mcap: usize, _err: *mut c_char, _ecap: usize,
    ) -> i32 {
        FAKE_STEP.fetch_add(1, Ordering::SeqCst);
        1
    }
    unsafe extern "C" fn fake_reboot(_u: *mut c_void) {
        FAKE_REBOOT.fetch_add(1, Ordering::SeqCst);
    }
    fn fake_backend() -> &'static ShellInstBackend {
        FAKE_BEGIN.store(0, Ordering::SeqCst);
        FAKE_STEP.store(0, Ordering::SeqCst);
        FAKE_REBOOT.store(0, Ordering::SeqCst);
        FAKE_CFG_OK.store(0, Ordering::SeqCst);
        Box::leak(Box::new(ShellInstBackend {
            list_disks: Some(fake_list_disks),
            begin: Some(fake_begin),
            step: Some(fake_step),
            reboot: Some(fake_reboot),
            user: core::ptr::null_mut(),
        }))
    }
    fn click_at(d: &mut Desktop, x: i32, y: i32, t: u32) {
        d.comp.now_ms = t;
        d.pointer(x - d.mx, y - d.my, 0);
        d.pointer(0, 0, 1);
        d.tick(t + 1, 9, 41);
        d.pointer(0, 0, 0);
        d.tick(t + 2, 9, 41);
    }
    fn installer_button(d: &Desktop, name: &[u8]) -> (i32, i32) {
        let ui = &d.aw_installer.ui;
        let item = ui.a11y[..ui.na11y as usize]
            .iter()
            .find(|a| a.role == crate::ui::A11Y_BUTTON && nul(&a.name) == name)
            .unwrap_or_else(|| panic!("wizard button {:?} is not on the page", core::str::from_utf8(name)));
        let w = d.comp.get(d.aw_installer.win).expect("wizard window");
        let cr = d.comp.client_rect(w);
        let sc = d.comp.scale_pct as i32;
        (cr.x + (item.rect.x + item.rect.w / 2) * sc / 100, cr.y + (item.rect.y + item.rect.h / 2) * sc / 100)
    }
    fn put_field(dst: &mut [u8], s: &[u8]) {
        dst.fill(0);
        dst[..s.len()].copy_from_slice(s);
    }

    #[test]
    fn plain_desktop_has_no_live_install_icon() {
        let _g = crate::test_lock();
        let (d, _b) = desk(1280, 720);
        assert!(!d.live_install_available());
        assert!((0..d.icons.n).all(|i| d.icons.items[i as usize].kind != crate::deskicons::K_INSTALL));
    }

    #[test]
    fn live_try_shows_install_icon_and_runs_the_installer_from_the_desktop() {
        let _g = crate::test_lock();
        let be = fake_backend();
        let (w, h) = (1280, 720);
        let mut back = alloc::vec![0u32; (w * h) as usize];
        let mut d = Desktop::boxed();
        assert!(unsafe { d.init_installer(back.as_mut_ptr(), w, h, 0, test_alloc, core::ptr::null_mut(), be as *const _) });
        d.tick(1000, 9, 41);
        d.render_all();
        let (x, y) = installer_button(&d, b"Try without installing");
        click_at(&mut d, x, y, 1010);
        assert!(unsafe { desktop_installer_wants_live(&*d) }, "Try asks the kernel host for the live desktop");

        // What the GUI module does next: initialise the same Desktop as the normal live desktop.
        assert!(d.init(back.as_mut_ptr(), w, h, 0, test_alloc, core::ptr::null_mut()));
        d.tick(1200, 9, 41);
        assert_eq!(d.mode, MODE_NORMAL);
        assert!(d.live_install_available());
        let icon = (0..d.icons.n)
            .find(|&i| d.icons.items[i as usize].kind == crate::deskicons::K_INSTALL)
            .expect("live desktop has an Install LoOS icon");
        assert_eq!(d.icons.items[icon as usize].name(), b"Install LoOS");
        assert!(d.icons.items[icon as usize].fixed());
        for s in [A_FILES, A_SETTINGS, A_TASKS] {
            d.aw[s].close();
        }
        d.tick(1300, 9, 41);
        d.render_all();

        // Click the desktop icon: the wizard opens as a modal over the live desktop with live wording.
        let r = crate::deskicons::cell(&d.icons, &d.comp, icon);
        let (ix, iy) = (r.x + r.w / 2, r.y + r.h / 2);
        click_at(&mut d, ix, iy, 2000);
        assert!(d.aw_installer.is_open());
        assert!(d.live_installer_open());
        assert_eq!(d.installer.page, crate::installer::IP_WELCOME);
        assert_eq!(d.comp.focus, d.aw_installer.win);
        assert!(d.icons.items[icon as usize].fixed(), "the icon is still there behind the wizard");
        // "Back to desktop" returns to the live desktop without losing the installer icon or backend.
        let (bx, by) = installer_button(&d, b"Back to desktop");
        click_at(&mut d, bx, by, 3000);
        assert!(!d.aw_installer.is_open(), "Back to desktop closes the wizard and stays live");
        assert!(d.live_install_available());

        // Escape cancels before installation starts, too.
        click_at(&mut d, ix, iy, 3500);
        assert!(d.live_installer_open());
        d.key(crate::compositor::KEY_ESC, 0, 0, true);
        d.tick(3600, 9, 41);
        assert!(!d.aw_installer.is_open());

        // Open it again and run the full wizard to a verified install.
        click_at(&mut d, ix, iy, 4000);
        assert!(d.aw_installer.is_open());
        assert_eq!(d.installer.page, crate::installer::IP_WELCOME);
        let (sx, sy) = installer_button(&d, b"Install LoOS");
        click_at(&mut d, sx, sy, 4500);
        assert_eq!(d.installer.page, crate::installer::IP_LOOK);
        let (lx, ly) = installer_button(&d, b"Continue");
        click_at(&mut d, lx, ly, 4700);
        assert_eq!(d.installer.page, crate::installer::IP_DISK);
        let (cx, cy) = installer_button(&d, b"Continue");
        click_at(&mut d, cx, cy, 5000);
        assert_eq!(d.installer.page, crate::installer::IP_ACCOUNT);
        put_field(&mut d.installer.display, b"Ada");
        put_field(&mut d.installer.user, b"ada");
        put_field(&mut d.installer.host, b"loos-live");
        put_field(&mut d.installer.pw, b"longenough1");
        put_field(&mut d.installer.pw2, b"longenough1");
        d.aw_installer.dirty = true;
        d.tick(5100, 9, 41);
        let (cx, cy) = installer_button(&d, b"Continue");
        click_at(&mut d, cx, cy, 5200);
        assert_eq!(d.installer.page, crate::installer::IP_PRIVACY);
        let (cx, cy) = installer_button(&d, b"Continue");
        click_at(&mut d, cx, cy, 5300);
        assert_eq!(d.installer.page, crate::installer::IP_REVIEW);
        let (ex, ey) = installer_button(&d, b"Erase disk and install");
        click_at(&mut d, ex, ey, 5400);
        assert_eq!(FAKE_BEGIN.load(Ordering::SeqCst), 1);
        assert_eq!(FAKE_STEP.load(Ordering::SeqCst), 1);
        assert_eq!(FAKE_CFG_OK.load(Ordering::SeqCst), 1, "the account and disk choices reached the backend");
        assert_eq!(d.installer.page, crate::installer::IP_DONE);
    }
}
