//! The system's one file tree ([`loos_vfs::Vfs`]) and the volume it is on. The file system module mounts the root
//! volume; the desktop and every program share the tree:
//!
//! - `/`: the root volume, over a read-only layer of the standard files (`/system/files` on the volume) and, if the loader
//!   brought one, the programs' `initrd`;
//! - `/tmp`, `/run` and the like: scratch space, empty after a restart.
//!
//! The volume also holds the system itself: `/modules`, `/drivers` and `/system` (see [`crate::modules`]).
use crate::block::{self, Part};
use crate::conf::{self, Volume};
use crate::{kprintln, ramdisk, thread};
use alloc::boxed::Box;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use alloc::{format, vec};
use core::cell::UnsafeCell;
use loos_vfs::overlay::{Overlay, UpperFs};
use loos_vfs::{appsnap::AppSnap, ops, parts, records, FileSystem, RamFs, Space, Vfs, VolumeId, UNLINKED_DIR};

extern "C" {
    fn kalloc_total() -> u64;
    fn kalloc_free() -> u64;
    fn rtc_unix() -> u64;
}

/// What a volume says about itself.
pub struct Probe {
    pub uuid: [u8; 16],
    pub label: String,
}

/// A mounted volume.
pub struct Mounted {
    pub fs: Box<dyn UpperFs>,
    /// Why it cannot be written, if so.
    pub read_only: Option<String>,
    /// The state that was mounted, for the log.
    pub state: String,
}

/// A file system that can hold the root volume. A module provides it in [`FS`].
pub trait FsDriver {
    fn name(&self) -> &'static str;
    fn probe(&self, dev: &mut Part) -> Option<Probe>;
    fn mount(&self, dev: Part) -> Result<Mounted, String>;
    /// Makes an empty volume.
    fn format(&self, dev: Part, label: &str, uuid: [u8; 16]) -> Result<(), String>;
}

pub static FS: crate::services::Slot<dyn FsDriver> = crate::services::Slot::new();

struct Root {
    disk: i32,
    /// For `loos status`: "btrfs on sata0, writable".
    about: String,
}

struct State {
    tree: Option<Vfs>,
    root: Result<Root, String>,
}
struct Slot(UnsafeCell<State>);
// SAFETY: the boot CPU's main loop only.
unsafe impl Sync for Slot {}
static STATE: Slot = Slot(UnsafeCell::new(State { tree: None, root: Err(String::new()) }));
fn state() -> &'static mut State {
    // SAFETY: see the Sync impl; references are not kept.
    unsafe { &mut *STATE.0.get() }
}

/// Folders of the volume that hold modules.
const MODULE_DIRS: [&str; 2] = ["/modules", "/drivers"];
/// Which release a volume has: `version=`, `abi=` and `build=` lines, and a `file=` line for each of its files.
pub const RELEASE: &str = "/system/release";
/// An update's set of modules until the kernel that came with it has proved itself, and the set that it replaced.
pub const NEXT: &str = "/system/next";
/// See [`NEXT`].
pub const PREVIOUS: &str = "/system/previous";
/// Files every system starts with; they appear in the tree unless changed.
const FILES: &str = "/system/files";
const SCRATCH: [&str; 5] = ["/tmp", "/run", "/dev/shm", "/var/tmp", "/var/cache"];

/// The disk the root volume is on.
pub fn root_disk() -> Option<i32> {
    state().root.as_ref().ok().map(|r| r.disk)
}
/// What the root volume is, or why there is none.
pub fn root() -> Result<String, String> {
    state().root.as_ref().map(|r| r.about.clone()).map_err(Clone::clone)
}
/// The name of the root's file system, "ram" without a volume.
pub fn fs_name() -> &'static str {
    if state().root.is_ok() { FS.get().map_or("ram", |f| f.name()) } else { "ram" }
}

/// Reads a whole file.
pub fn read(fs: &mut dyn FileSystem, path: &str) -> Option<Vec<u8>> {
    let len = usize::try_from(fs.stat(path).ok()?.size).ok()?;
    let mut data = Vec::new();
    data.try_reserve_exact(len).ok()?;
    data.resize(len, 0);
    let mut done = 0;
    while done < len {
        match fs.read(path, done as u64, &mut data[done..]) {
            Ok(n) if n > 0 => done += n,
            _ => return None,
        }
    }
    Some(data)
}

/// The files a release consists of: the `file=` lines of its release file.
pub fn release_files(release: &[u8]) -> Vec<String> {
    let text = String::from_utf8_lossy(release);
    // Only the system's own folders: a release never touches a user's files.
    let ours = |p: &&str| !p.contains("..") && MODULE_DIRS.into_iter().chain([FILES]).any(|d| p.strip_prefix(d).is_some_and(|r| r.starts_with('/')));
    text.lines().filter_map(|l| l.strip_prefix("file=")).filter(ours).map(Into::into).collect()
}

/// The files of the system's own folders below `prefix`, without it.
pub fn system_files(fs: &mut dyn FileSystem, prefix: &str) -> Vec<String> {
    fn add(fs: &mut dyn FileSystem, prefix: &str, dir: &str, out: &mut Vec<String>) {
        for e in fs.read_dir(&format!("{prefix}{dir}")).unwrap_or_default() {
            let path = format!("{dir}/{}", e.name);
            if e.kind == loos_fs::FileKind::Dir { add(fs, prefix, &path, out) } else { out.push(path) }
        }
    }
    let mut out = Vec::new();
    MODULE_DIRS.iter().chain([&FILES]).for_each(|d| add(fs, prefix, d, &mut out));
    if fs.stat(&format!("{prefix}{RELEASE}")).is_ok() {
        out.push(RELEASE.into());
    }
    out
}

/// A release's set of files, read completely: whoever replaces one set by another knows first that the new one is good.
pub struct System {
    release: Vec<u8>,
    files: Vec<(String, Vec<u8>)>,
}

impl System {
    /// Reads the release under `source`.
    pub fn read(from: &mut dyn FileSystem, source: &str) -> Result<Self, String> {
        let release = read(from, &format!("{source}{RELEASE}")).ok_or_else(|| format!("{source}{RELEASE} is missing"))?;
        let mut files = Vec::new();
        for path in release_files(&release) {
            let data = read(from, &format!("{source}{path}")).ok_or_else(|| format!("{source}{path} cannot be read"))?;
            files.push((path, data));
            crate::thread::pause();
        }
        Ok(System { release, files })
    }

    /// The release in a volume image, such as an update's `system` file.
    pub fn from_image(image: Vec<u8>) -> Result<Self, String> {
        let fs = FS.get().ok_or("no file system module is loaded")?;
        let i = ramdisk::attach(image.into()).ok_or("the volume image is damaged")?;
        let r = block::disk(i).ok_or_else(|| "the volume image is gone".into()).and_then(|d| fs.mount(Part::whole(d))).and_then(|mut m| Self::read(&mut Upper(&mut m.fs), ""));
        block::unregister(i)?;
        r
    }

    /// The files: path and contents. [`RELEASE`] is not among them.
    pub fn files(&self) -> &[(String, Vec<u8>)] {
        &self.files
    }

    /// The kernel interface this set is for.
    pub fn abi(&self) -> Option<&str> {
        core::str::from_utf8(&self.release).ok()?.lines().find_map(|l| l.strip_prefix("abi="))
    }

    /// The modules that the boot loader must pass: name and file.
    pub fn boot_modules(&self) -> Result<Vec<(String, Vec<u8>)>, String> {
        let name = |p: &str| Some(p.rsplit('/').next()?.strip_suffix(".lkm")?.into());
        let out: Vec<_> = self.files.iter().filter(|(_, d)| crate::modules::is_boot_module(d)).filter_map(|(p, d)| Some((name(p)?, d.clone()))).collect();
        if out.is_empty() { Err("the release has no boot modules".into()) } else { Ok(out) }
    }

    /// Puts this set in place of the one under `prefix`. Files that belong to neither, such as modules the user added,
    /// stay. The release file goes first and comes back last: a copy that was cut short does not look complete.
    pub fn write(&self, to: &mut dyn FileSystem, prefix: &str) -> Result<(), String> {
        let old = read(to, &format!("{prefix}{RELEASE}")).map(|r| release_files(&r)).unwrap_or_default();
        let _ = to.remove(&format!("{prefix}{RELEASE}"), false);
        for path in old.iter().filter(|p| !self.files.iter().any(|(new, _)| new == *p)) {
            let _ = to.remove(&format!("{prefix}{path}"), false);
        }
        for (path, data) in &self.files {
            write(to, &format!("{prefix}{path}"), data)?;
            crate::thread::pause();
        }
        write(to, &format!("{prefix}{RELEASE}"), &self.release)?;
        to.flush().map_err(|e| e.to_string())
    }
}

/// The kernel that came with the set in [`NEXT`] is the installed one now: its modules become the installed ones, and the
/// replaced ones are kept for going back. At every point each of the two kernels finds its complete set in one of the
/// three places.
pub fn commit_system(on: &mut dyn FileSystem) -> Result<(), String> {
    if on.stat(&format!("{NEXT}{RELEASE}")).is_err() {
        return Ok(());
    }
    let next = System::read(on, NEXT)?;
    // A damaged set is not worth keeping. One that is the new one already is from an attempt that was cut short.
    if let Ok(old) = System::read(on, "") {
        if old.release != next.release {
            old.write(on, PREVIOUS)?;
        }
    }
    next.write(on, "")?;
    discard_system(on)
}

/// Puts the modules a kernel brought itself (`conf::is_bridge`) beside the installed ones, unless the volume has a set for
/// this kernel: the first start after an update from a system without modules. Such a set is staged like any update's, so
/// the old system loses nothing if this kernel does not work.
pub(crate) fn place_own_modules() {
    if !conf::is_bridge() || state().root.is_err() || crate::modules::installed().is_some() {
        return;
    }
    const WHAT: &str = "Finishing the update. This can take a minute; please leave the computer on.";
    kprintln!("vfs: {WHAT}");
    crate::console::caption(WHAT);
    let placed = conf::unpack("root").ok_or_else(|| "the kernel's own copy is damaged".into()).and_then(System::from_image).and_then(|s| s.write(&mut tree(), NEXT));
    match placed {
        Ok(()) => kprintln!("vfs: this kernel's modules were put on the system volume"),
        Err(e) => crate::kwarn!("vfs: the modules could not be put on the system volume: {e}"),
    }
}

/// Removes a staged set.
pub fn discard_system(on: &mut dyn FileSystem) -> Result<(), String> {
    if on.stat(NEXT).is_ok() {
        // The release file first: a set without it is not used.
        let _ = on.remove(&format!("{NEXT}{RELEASE}"), false);
        ops::remove_tree(on, NEXT).map_err(|e| format!("{NEXT}: {e}"))?;
    }
    on.flush().map_err(|e| e.to_string())
}

/// Creates or replaces a file, and the folders it is in.
pub fn write(fs: &mut dyn FileSystem, path: &str, data: &[u8]) -> Result<(), String> {
    let dir = path.rsplit_once('/').map_or("/", |p| p.0);
    let made = if dir.is_empty() || fs.stat(dir).is_ok() { Ok(()) } else { ops::make_dirs(fs, dir) };
    made.and_then(|()| fs.create_file(path)).and_then(|()| fs.write(path, 0, data)).map_err(|e| format!("{path}: {e}"))
}

/// Files that live in memory can use all of it.
fn memory() -> Space {
    // SAFETY: plain C accessors.
    unsafe { Space { total: kalloc_total(), free: kalloc_free() } }
}

/// The read-only layer: standard folders, the programs' image and the volume's standard files.
fn lower(volume: Option<&mut dyn FileSystem>) -> RamFs {
    // Inode numbers of the layers and mounts must differ: programs tell files apart by them.
    let mut fs = RamFs::with_first_inode(1 << 40);
    for d in ["/bin", "/usr/bin", "/lib", "/lib64", "/etc", "/dev", "/proc", "/home/user"] {
        fs.add_dir(d);
    }
    if let Some(tar) = conf::module("initrd") {
        kprintln!("vfs: program image, {} entries", fs.load_tar_static(tar));
    }
    fn add(v: &mut dyn FileSystem, fs: &mut RamFs, dir: &str) {
        for e in v.read_dir(&format!("{FILES}{dir}")).unwrap_or_default() {
            let path = format!("{dir}/{}", e.name);
            if e.kind == loos_fs::FileKind::Dir {
                if fs.stat(&path).is_err() {
                    fs.add_dir(&path);
                }
                add(v, fs, &path);
            } else if fs.stat(&path).is_err() {
                if let Some(data) = read(v, &format!("{FILES}{path}")) {
                    fs.add_file(&path, &data, 0o644);
                }
            }
        }
    }
    if let Some(v) = volume {
        add(v, &mut fs, "");
    }
    for d in ["Documents", "Downloads", "Music", "Pictures", "Desktop"] {
        if fs.stat(&format!("/home/user/{d}")).is_err() {
            fs.add_dir(&format!("/home/user/{d}"));
        }
    }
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
    fs
}

/// Finds this system's volume. Never another one: a disk may hold another Linux.
fn find(fs: &dyn FsDriver, known: Volume, home: Option<i32>, live: Option<i32>) -> Result<Part, String> {
    let mut found = Vec::new();
    for (i, mut disk) in block::disks() {
        if known == Volume::Live && live != Some(i) {
            continue;
        }
        let parts = parts::list(&mut disk).into_iter().map(|p| Part { disk, start: p.first * 512, len: p.sectors * 512 });
        for mut p in core::iter::once(Part::whole(disk)).chain(parts) {
            let ours = |s: &Probe| match known {
                Volume::Live => true,
                Volume::Uuid(id) => s.uuid == id,
                // A system installed before the UUID was recorded has its volume on the disk it starts from.
                Volume::Unnamed => home == Some(i) && s.label == "LoOS",
            };
            if fs.probe(&mut p).is_some_and(|s| ours(&s)) {
                found.push(p);
            }
        }
    }
    if found.len() > 1 {
        found.retain(|p| home == Some(p.disk.number())); // a copy of the disk is attached
    }
    match (found.pop(), found.is_empty()) {
        (Some(p), true) => Ok(p),
        (Some(_), false) => Err("there is more than one".into()),
        (None, _) => Err(format!("it was not found on {}", match block::disks().map(|(_, d)| d.name()).collect::<Vec<_>>() {
            d if d.is_empty() => "any disk: no disk was found".to_string(),
            d => d.join(", "),
        })),
    }
}

/// Mounts the root volume and builds the tree. On failure the tree is in memory, so that the CLI works.
pub(crate) fn mount_root() -> Result<(), String> {
    let mounted = open_root();
    let (root, upper) = match mounted {
        Ok((r, m)) => (Ok(r), Some(m)),
        Err(e) => (Err(e), None),
    };
    state().root = root;
    state().tree = Some(match upper {
        Some(mut m) => {
            let writable = m.read_only.is_none();
            let low = lower(Some(&mut Upper(&mut m.fs)));
            join(low, Boxed(m.fs), |root| {
                if writable {
                    let _ = ops::remove_tree(root, &format!("/{UNLINKED_DIR}")); // from a power cut
                    move_old_files(root);
                }
            })
        }
        None => {
            let mut upper = RamFs::new();
            upper.set_memory(memory);
            join(lower(None), upper, |_| ())
        }
    });
    state().root.as_ref().map(drop).map_err(Clone::clone)
}

fn open_root() -> Result<(Root, Mounted), String> {
    let fs = FS.get().ok_or("no file system module is loaded")?;
    let live = conf::module("root").map(|image| ramdisk::attach(image.into()).ok_or("the live volume the loader passed is damaged")).transpose()?;
    let (known, home) = conf::volume();
    let part = find(fs, known, home, live)?;
    let mut m = fs.mount(part)?;
    // SAFETY: CMOS clock as Unix seconds.
    m.fs.set_now(unsafe { rtc_unix() });
    let on = part.disk.name();
    match &m.read_only {
        Some(why) => kprintln!("vfs: the system volume is READ-ONLY: {why}"),
        None => kprintln!("vfs: system volume mounted ({} on {on}), {}", fs.name(), m.state),
    }
    // Live media started with a volume of its own (`loos.data=`): the volume gets the media's modules when they differ.
    if let Some(i) = live.filter(|i| *i != part.disk.number() && m.read_only.is_none()) {
        let disk = block::disk(i).ok_or("the live volume is gone")?;
        let mut from = fs.mount(Part::whole(disk))?;
        if read(&mut Upper(&mut from.fs), RELEASE) != read(&mut Upper(&mut m.fs), RELEASE) {
            System::read(&mut Upper(&mut from.fs), "")?.write(&mut Upper(&mut m.fs), "")?;
            kprintln!("vfs: system files on {on} brought up to date");
        }
    }
    let about = format!("{} on {on}{}", fs.name(), m.read_only.as_ref().map_or_else(String::new, |w| format!(", read-only: {w}")));
    Ok((Root { disk: part.disk.number(), about }, m))
}

/// Where a path of an old snapshot goes: programs' files in /home moved to /home/user.
fn moved(path: &str) -> String {
    let keep = [".wine", ".local", "snap", "user"];
    match path.strip_prefix("/home/") {
        Some(rest) if !keep.contains(&rest.split('/').next().unwrap_or("")) => format!("/home/user/{rest}"),
        _ => path.into(),
    }
}

/// Moves the files an older system kept in its apps partition onto the volume, once. An installed system kept them on
/// the disk it starts from; a snapshot on another disk belongs to another system.
fn move_old_files(root: &mut dyn FileSystem) {
    let home = conf::volume().1;
    let Some(mut r) = block::disks().filter(|(i, _)| home.is_none_or(|h| h == *i)).find_map(|(_, d)| AppSnap::find(d).ok()) else { return };
    let mut damaged = false;
    let len = r.verify(&mut || {
        damaged = true;
        kprintln!("persist: a damaged snapshot was skipped");
    });
    if len.is_none() && damaged {
        return kprintln!("persist: no snapshot on the old apps partition is intact; it is left as it is");
    }
    let mut data = Vec::new();
    if let Some(len) = len {
        if usize::try_from(len).is_err() || data.try_reserve_exact(len as usize).is_err() {
            return kprintln!("persist: not enough memory to move the files of the old apps partition");
        }
        data = vec![0; len as usize];
        if !r.load(&mut data) {
            return kprintln!("persist: the old apps partition could not be read");
        }
    }
    let done = records::import(root, &data, &moved).and_then(|_| root.flush());
    kprintln!("{}", if done.is_ok() { "persist: files moved to the system volume" } else { "persist: the old files could NOT all be moved; trying again at the next start" });
    if done.is_ok() && !r.retire() {
        kprintln!("persist: the old apps partition could not be marked as moved");
    }
}

fn join<U: UpperFs + 'static>(mut low: RamFs, upper: U, prepare: impl FnOnce(&mut dyn FileSystem)) -> Vfs {
    let mut next = 2u64;
    let scratch = SCRATCH.map(|d| {
        next += 1;
        (d, low.split_off(d, next << 40))
    });
    let mut root = Overlay::new(low, upper);
    // SAFETY: CMOS clock as Unix seconds.
    root.set_now(unsafe { rtc_unix() });
    prepare(&mut root);
    let root = Vfs::with_root(root);
    for (i, (dir, mut fs)) in scratch.into_iter().enumerate() {
        fs.set_memory(memory);
        let id = VolumeId::new([1 + i as u8; 16]);
        let mut m = root.manager();
        if m.register_volume(id, fs).and_then(|()| m.mount(id, dir, &[], false)).is_err() {
            kprintln!("vfs: a scratch directory could not be mounted");
        }
    }
    root
}

/// The tree. In memory and nearly empty before [`mount_root`].
pub fn tree() -> Vfs {
    state().tree.get_or_insert_with(|| Vfs::with_root(RamFs::new())).clone()
}

/// Once a second (also while a program runs), after a program and before power-off: tells the tree the time and makes
/// changes durable.
pub fn save() {
    let mut t = tree();
    // SAFETY: CMOS clock as Unix seconds.
    t.set_now(unsafe { rtc_unix() });
    // Others use the tree while the disk is written.
    if t.flush_beside(None, &mut |write| thread::outside(write)).is_err() {
        kprintln!("vfs: changes could not be written to the disk");
    }
}

/// For a thread that writes a lot: makes changes durable when too many wait in memory, so that nobody else has to.
pub fn keep_up() {
    if tree().behind() {
        save();
    }
}

/// Drops the names of files that a program had open when they were deleted.
pub fn forget_unlinked() {
    let mut t = tree();
    for d in core::iter::once("").chain(SCRATCH) {
        let _ = ops::remove_tree(&mut t, &format!("{d}/{UNLINKED_DIR}"));
    }
}

macro_rules! forward {
    ($t:ty) => {
        impl FileSystem for $t {
            fn stat(&mut self, p: &str) -> R<loos_fs::Entry> { self.0.stat(p) }
            fn read_dir(&mut self, p: &str) -> R<Vec<loos_fs::Entry>> { self.0.read_dir(p) }
            fn read(&mut self, p: &str, at: u64, b: &mut [u8]) -> R<usize> { self.0.read(p, at, b) }
            fn write(&mut self, p: &str, at: u64, d: &[u8]) -> R<()> { self.0.write(p, at, d) }
            fn create_file(&mut self, p: &str) -> R<()> { self.0.create_file(p) }
            fn truncate(&mut self, p: &str, n: u64) -> R<()> { self.0.truncate(p, n) }
            fn mkdir(&mut self, p: &str, m: u32) -> R<()> { self.0.mkdir(p, m) }
            fn remove(&mut self, p: &str, d: bool) -> R<()> { self.0.remove(p, d) }
            fn symlink(&mut self, t: &str, p: &str) -> R<()> { self.0.symlink(t, p) }
            fn rename(&mut self, a: &str, b: &str) -> R<()> { self.0.rename(a, b) }
            fn link(&mut self, a: &str, b: &str) -> R<()> { self.0.link(a, b) }
            fn chmod(&mut self, p: &str, m: u32) -> R<()> { self.0.chmod(p, m) }
            fn set_mtime(&mut self, p: &str, s: u64) -> R<()> { self.0.set_mtime(p, s) }
            fn set_now(&mut self, s: u64) { self.0.set_now(s) }
            fn space(&mut self) -> Option<Space> { self.0.space() }
            fn mount_of(&mut self, p: &str) -> String { self.0.mount_of(p) }
            fn flush(&mut self) -> R<()> { self.0.flush() }
            fn flush_begin(&mut self) -> R<Option<loos_vfs::Flush>> { self.0.flush_begin() }
            fn flush_end(&mut self) -> R<()> { self.0.flush_end() }
            fn behind(&self) -> bool { self.0.behind() }
            fn is_read_only(&self) -> bool { self.0.is_read_only() }
        }
    };
}
type R<T> = Result<T, loos_vfs::VfsError>;
/// A module's volume as a type the overlay can hold.
struct Boxed(Box<dyn UpperFs>);
/// The same, borrowed, as a plain file system.
pub struct Upper<'a>(pub &'a mut Box<dyn UpperFs>);
forward!(Boxed);
forward!(Upper<'_>);
impl UpperFs for Boxed {
    fn is_whiteout(&mut self, p: &str) -> R<bool> { self.0.is_whiteout(p) }
    fn whiteouts(&mut self, d: &str) -> R<Vec<String>> { self.0.whiteouts(d) }
    fn set_whiteout(&mut self, p: &str, on: bool) -> R<()> { self.0.set_whiteout(p, on) }
    fn is_opaque(&mut self, d: &str) -> R<bool> { self.0.is_opaque(d) }
    fn set_opaque(&mut self, d: &str) -> R<()> { self.0.set_opaque(d) }
}
