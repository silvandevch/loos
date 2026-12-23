//! The system's one file tree, and the compat runtime that runs programs on it. The desktop and every Linux, Wine
//! and macOS program share the tree ([`loos_vfs::Vfs`]):
//!
//! - `/`: what changed since the first boot, over the read-only boot image (the initrd module and the standard files);
//! - `/tmp`, `/run` and the like: scratch space, empty after a restart.
//!
//! The kernel is single-threaded here (the desktop loop), so the state is a plain static.

use crate::lin::{say, session};
use crate::persist;
use alloc::{format, string::String, vec::Vec};
use core::ffi::c_char;
use loos_vfs::overlay::Overlay;
use loos_vfs::{ops, records, FileSystem, RamFs, Space, Vfs, VfsError, VolumeId, UNLINKED_DIR};

static mut TREE: Option<Vfs> = None;
/// A program is running: snapshots wait until it ends.
static mut BUSY: bool = false;
/// The generation of the changes the disk holds.
static mut SAVED: u64 = 0;

const SCRATCH: [&str; 5] = ["/tmp", "/run", "/dev/shm", "/var/tmp", "/var/cache"];

extern "C" {
    fn kalloc_total() -> u64;
    fn kalloc_free() -> u64;
    fn rtc_unix() -> u64;
}

/// Files that live in memory can use all of it.
fn memory() -> Space {
    // SAFETY: plain C accessors.
    unsafe { Space { total: kalloc_total(), free: kalloc_free() } }
}

/// The boot image: standard folders and files under what the module holds.
fn image(tar: &'static [u8]) -> RamFs {
    // Inode numbers of the layers and mounts must differ: programs tell files apart by them.
    let mut fs = RamFs::with_first_inode(1 << 40);
    for d in ["/bin", "/usr/bin", "/lib", "/lib64", "/etc", "/dev", "/proc", "/home/user"] {
        fs.add_dir(d);
    }
    let files = fs.load_tar_static(tar);
    loos_shell::desktop::standard_files(&mut fs);
    // macOS programs expect the standard ~/Library folders.
    for d in ["/home/user/Library/Preferences", "/home/user/Library/Application Support", "/home/user/Library/Caches", "/run/user/1000"].iter().chain(&SCRATCH) {
        if fs.stat(d).is_err() {
            fs.add_dir(d);
        }
    }
    // Programs had their home in /home until 2026-12-23; Wine prefixes link to these.
    for d in ["Documents", "Downloads", "Desktop", "Music", "Pictures", "Library"] {
        if fs.stat(&format!("/home/{d}")).is_err() {
            fs.add_symlink(&format!("/home/{d}"), &format!("user/{d}"));
        }
    }
    say("lin: rootfs ");
    crate::lin::dec(files as u64);
    say(" entries\n");
    fs
}

/// Where a path of an old snapshot goes: programs' files in /home moved to /home/user.
fn moved(path: &str) -> String {
    let keep = [".wine", ".local", "snap", "user"];
    match path.strip_prefix("/home/") {
        Some(rest) if !keep.contains(&rest.split('/').next().unwrap_or("")) => format!("/home/user/{rest}"),
        _ => path.into(),
    }
}

/// Puts what was changed before the last restart back over the boot image.
fn restore(root: &mut Overlay<RamFs, RamFs>) {
    say(match persist::load() {
        Ok(None) => return,
        Ok(Some(data)) => match records::import(root, &data, &moved) {
            Ok(_) => "persist: files restored\n",
            Err(_) => "persist: the saved files could not all be restored\n",
        },
        Err(persist::Error::Memory) => "persist: not enough memory to restore files\n",
        Err(_) => "persist: the saved files could not be read\n",
    });
}

/// Writes the changes to the apps partition when there are new ones. Cheap otherwise.
fn save(upper: &mut RamFs) -> Result<(), VfsError> {
    // SAFETY: single-threaded; see the module text.
    if unsafe { BUSY || SAVED == upper.generation() } {
        return Ok(());
    }
    // Without an apps partition nothing is kept; either way these changes are dealt with.
    // SAFETY: as above.
    unsafe { SAVED = upper.generation() };
    let len = records::export_len(upper);
    say(match persist::save(len, |out| records::export(upper, out)) {
        Ok(()) => "persist: files saved\n",
        Err(persist::Error::Missing) => return Ok(()),
        Err(persist::Error::TooSmall) => "persist: the apps partition is too small; changes are NOT saved\n",
        Err(_) => "persist: writing the apps partition failed\n",
    });
    Ok(())
}

/// Builds the tree from the boot module (empty without one).
fn build(tar: &'static [u8]) -> Vfs {
    let mut lower = image(tar);
    let mut next = 2u64;
    let scratch = SCRATCH.map(|d| {
        next += 1;
        (d, lower.split_off(d, next << 40))
    });
    let mut upper = RamFs::new();
    upper.set_memory(memory);
    let mut root = Overlay::new(lower, upper);
    // SAFETY: CMOS clock as Unix seconds.
    root.set_now(unsafe { rtc_unix() });
    restore(&mut root);
    // SAFETY: single-threaded start-up.
    unsafe { SAVED = root.upper().generation() };
    let vfs = Vfs::with_root(root.on_flush(save));
    for (i, (dir, mut fs)) in scratch.into_iter().enumerate() {
        fs.set_memory(memory);
        let id = VolumeId::new([1 + i as u8; 16]);
        let mut m = vfs.manager();
        if m.register_volume(id, fs).and_then(|()| m.mount(id, dir, &[], false)).is_err() {
            say("vfs: a scratch directory could not be mounted\n");
        }
    }
    vfs
}

/// The tree, built on first use.
pub(crate) fn tree(tar: &'static [u8]) -> Vfs {
    // SAFETY: single-threaded; see the module text.
    unsafe { (*core::ptr::addr_of_mut!(TREE)).get_or_insert_with(|| build(tar)) }.clone()
}

/// Builds the tree and gives it to the desktop. Call before `desktop_init`; `initrd` may be null (no programs then).
#[no_mangle]
pub unsafe extern "C" fn loos_files_init(initrd: *const u8, len: usize) {
    // SAFETY: the boot module is never freed.
    let tar = if initrd.is_null() { &[][..] } else { unsafe { core::slice::from_raw_parts::<'static, u8>(initrd, len) } };
    loos_shell::desktop::set_system_vfs(tree(tar), "ram");
}

/// Once a second and before power-off: tells the tree the time and makes changes durable.
#[no_mangle]
pub extern "C" fn loos_compat_save() {
    let mut t = tree(&[]);
    // SAFETY: CMOS clock as Unix seconds.
    t.set_now(unsafe { rtc_unix() });
    if t.flush().is_err() {
        say("vfs: changes could not be written to the disk\n");
    }
}

/// Run a program the desktop asked for (`desktop_take_launch` text: one command entry per line), full screen, until
/// it exits. Returns its wait status (negative: could not start).
#[no_mangle]
pub unsafe extern "C" fn loos_compat_run(cmd: *const c_char, back: *mut u32, width: i32, height: i32) -> i32 {
    // SAFETY: cmd is NUL-terminated.
    let text = unsafe { core::ffi::CStr::from_ptr(cmd) }.to_string_lossy().into_owned();
    let argv: Vec<String> = text.lines().filter(|l| !l.is_empty()).map(String::from).collect();
    say("compat: starting ");
    say(argv.last().map_or("", |s| s.as_str()));
    say("\n");
    let mut t = tree(&[]);
    // SAFETY: single-threaded; see the module text.
    unsafe { BUSY = true };
    let st = session(t.clone(), argv, back, width, height);
    // SAFETY: as above.
    unsafe { BUSY = false };
    // Files deleted while the program had them open.
    for d in core::iter::once("").chain(SCRATCH) {
        let _ = ops::remove_tree(&mut t, &format!("{d}/{UNLINKED_DIR}"));
    }
    st
}

/// Boot tests (`loos.files=`): see [`loos_shell::backend_mem::file_script`].
#[no_mangle]
pub unsafe extern "C" fn loos_files_test(d: *mut loos_shell::desktop::Desktop, script: *const c_char) {
    // SAFETY: the kernel's desktop object and a NUL-terminated command line.
    let (be, script) = unsafe { ((*d).be, core::ffi::CStr::from_ptr(script)) };
    loos_shell::backend_mem::file_script(&be, script.to_str().unwrap_or("").split(' ').next().unwrap_or(""), &mut say);
}
