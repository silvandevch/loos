//! Loadable kernel modules: drivers, the GUI, services and compatibility layers. The kernel image has none of them.
//!
//! A module is a signed ELF file `<name>.lkm` (see [`crate::elf`], docs/MODULES.md). Its manifest, the section
//! `.loos.manifest`, is part of what is signed and says in `key=value` lines:
//!
//! | key | |
//! |---|---|
//! | `name`, `version`, `about` | |
//! | `kind` | `driver`, `fs`, `service`, `gui` or `compat` |
//! | `abi` | the kernel interface it was built against; must equal [`abi`] |
//! | `depends` | modules whose symbols it uses; they are loaded first |
//! | `load` | `boot` (the loader brings it), `auto` (every start), `device` (when `pci` matches), `demand` |
//! | `pci` | `class:CCSSPP` or `id:VVVV:DDDD`, several separated by spaces |
//!
//! The loader brings the modules needed to reach the root volume; the rest come from the volume: drivers in `/drivers`,
//! the others in `/modules`.
//!
//! Lifecycle: *load* (check signature and interface, load dependencies, map), `init`, optionally `main` (the module has
//! the CPU until it returns: the desktop, a program session), `exit`, *unload*.
use crate::elf::{self, Image};
use crate::pci::{self, PciDev};
use crate::signing::{self, Trust};
use crate::{block, conf, input, kprintln, kwarn, services, tree};
use alloc::boxed::Box;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::cell::UnsafeCell;
use core::fmt;
use loos_vfs::FileSystem;

/// What a module exports as `loos_module` (see [`module!`](crate::module)).
#[repr(C)]
pub struct Module {
    pub magic: u64,
    /// Brings the module up. After an error nothing of it may be registered anywhere.
    pub init: fn() -> Result<(), String>,
    /// Takes everything back that `init` and later work registered. An error (still in use) keeps the module loaded.
    pub exit: fn() -> Result<(), String>,
    /// Runs in the foreground with the given arguments, until it is done or [`stopping`] says so.
    pub main: Option<fn(&str) -> i32>,
}
pub const MAGIC: u64 = u64::from_le_bytes(*b"LOOSMOD1");

/// Declares the module of a crate: `module!(init, exit)` or `module!(init, exit, main)`.
#[macro_export]
macro_rules! module {
    ($init:path, $exit:path $(, $main:path)?) => {
        #[allow(non_upper_case_globals)]
        #[no_mangle]
        pub static loos_module: $crate::modules::Module =
            $crate::modules::Module { magic: $crate::modules::MAGIC, init: $init, exit: $exit, main: $crate::module!(@main $($main)?) };
    };
    (@main) => { None };
    (@main $main:path) => { Some($main) };
}

/// Why a module operation did not happen.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Error {
    NotFound(String),
    /// A file that is no module, or a damaged one.
    Invalid(String, String),
    /// Refused by the signing policy: why.
    Signature(String, String),
    /// Built for another kernel.
    Incompatible(String, String),
    /// A dependency could not be loaded.
    Depends(String, Box<Error>),
    /// `init` failed.
    Init(String, String),
    /// It is needed or running: by whom, or what to do.
    InUse(String, String),
    NotLoaded(String),
    Memory(String),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::NotFound(n) => write!(f, "{n}: there is no such module in /drivers or /modules"),
            Error::Invalid(n, why) => write!(f, "{n}: cannot be loaded: {why}"),
            Error::Signature(n, why) => write!(f, "{n}: REFUSED: {why}"),
            Error::Incompatible(n, why) => write!(f, "{n}: does not fit this kernel: {why}"),
            Error::Depends(n, e) => write!(f, "{n}: needs another module, which failed: {e}"),
            Error::Init(n, why) => write!(f, "{n}: did not start: {why}"),
            Error::InUse(n, why) => write!(f, "{n}: is in use: {why}"),
            Error::NotLoaded(n) => write!(f, "{n}: is not loaded"),
            Error::Memory(n) => write!(f, "{n}: not enough memory"),
        }
    }
}

/// When a module is loaded without being asked for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum When {
    Boot,
    Auto,
    Device,
    Demand,
}

/// See the module text.
#[derive(Clone, Debug)]
pub struct Manifest {
    pub name: String,
    pub version: String,
    pub about: String,
    pub kind: String,
    pub abi: String,
    pub depends: Vec<String>,
    pub load: When,
    pci: Vec<String>,
}

impl Manifest {
    fn parse(text: &[u8]) -> Option<Self> {
        let text = core::str::from_utf8(text).ok()?;
        let get = |key: &str| text.lines().find_map(|l| l.strip_prefix(key)?.strip_prefix('=')).unwrap_or("").trim();
        let list = |key: &str| get(key).split_whitespace().map(String::from).collect();
        let m = Manifest {
            name: get("name").into(),
            version: get("version").into(),
            about: get("about").into(),
            kind: get("kind").into(),
            abi: get("abi").into(),
            depends: list("depends"),
            load: match get("load") {
                "boot" => When::Boot,
                "auto" => When::Auto,
                "device" => When::Device,
                _ => When::Demand,
            },
            pci: list("pci"),
        };
        valid_name(&m.name).then_some(m)
    }
    pub fn is_driver(&self) -> bool {
        self.kind == "driver"
    }
    /// Whether it drives this PCI function.
    pub fn matches(&self, d: &PciDev) -> bool {
        self.pci.iter().any(|p| {
            *p == format!("class:{:02x}{:02x}{:02x}", d.class, d.subclass, d.prog_if) || *p == format!("id:{:04x}:{:04x}", d.vendor, d.device)
        })
    }
}

fn valid_name(n: &str) -> bool {
    !n.is_empty() && n.len() <= 32 && n.bytes().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-')
}

struct Loaded {
    manifest: Manifest,
    trust: Trust,
    image: Image,
    /// `main` is on the stack.
    running: bool,
    /// `main` should return soon.
    stop: bool,
    /// Unload it when `main` has returned.
    unload: bool,
}

impl Loaded {
    fn module(&self) -> &'static Module {
        // SAFETY: checked by `load`; callers do not keep it beyond the module.
        unsafe { &*(self.image.find("loos_module").unwrap_or(0) as *const Module) }
    }
}

struct Slot(UnsafeCell<Vec<Loaded>>);
// SAFETY: the boot CPU's main loop only.
unsafe impl Sync for Slot {}
static LOADED: Slot = Slot(UnsafeCell::new(Vec::new()));
/// No reference may be held across a call into a module: it may load others.
fn loaded() -> &'static mut Vec<Loaded> {
    // SAFETY: see the Sync impl.
    unsafe { &mut *LOADED.0.get() }
}
fn position(name: &str) -> Option<usize> {
    loaded().iter().position(|m| m.manifest.name == name)
}

// ---------------------------------------------------------------- what the kernel offers

/// `loos_ksyms` and `loos_ksym_count`: generated by `crates/loos-modtool` from what the modules need, sorted by name.
#[repr(C)]
struct Symbol {
    name: *const u8,
    len: usize,
    address: usize,
}
extern "C" {
    static loos_ksyms: [Symbol; 0];
    static loos_ksym_count: usize;
    static loos_kernel_abi: [u8; 16];
}

/// Identifies the kernel's interface to modules: 16 hex digits that change whenever anything a module can see does.
pub fn abi() -> &'static str {
    // SAFETY: a constant of the kernel image.
    core::str::from_utf8(unsafe { &*core::ptr::addr_of!(loos_kernel_abi) }).unwrap_or("")
}

fn kernel_symbol(name: &str) -> Option<usize> {
    // SAFETY: the generated table.
    let table = unsafe { core::slice::from_raw_parts(core::ptr::addr_of!(loos_ksyms).cast::<Symbol>(), loos_ksym_count) };
    // SAFETY: as above.
    let name_of = |s: &Symbol| unsafe { core::slice::from_raw_parts(s.name, s.len) };
    table.binary_search_by(|s| name_of(s).cmp(name.as_bytes())).ok().map(|i| table[i].address)
}

// ---------------------------------------------------------------- finding modules

/// Where the volume's modules for this kernel are. An update puts its set in `/system/next` and keeps the one it replaced
/// in `/system/previous`; a set belongs to the kernel whose interface its release file names.
pub fn base() -> &'static str {
    installed().unwrap_or("")
}
/// As [`base`]; None if the volume has no set for this kernel.
pub fn installed() -> Option<&'static str> {
    let fits = |dir: &str| {
        let release = tree::read(&mut tree::tree(), &format!("{dir}{}", tree::RELEASE)).unwrap_or_default();
        release.split(|&c| c == b'\n').any(|l| l.strip_prefix(b"abi=") == Some(abi().as_bytes()))
    };
    // Kernel and modules of an update are tried together, also when the interface did not change.
    let order = if conf::flag("loos.trial") { [tree::NEXT, "", tree::PREVIOUS] } else { ["", tree::NEXT, tree::PREVIOUS] };
    order.into_iter().find(|d| fits(d))
}

/// Where a module's file comes from.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Source {
    Boot(&'static [u8]),
    File(String),
}

fn manifest_of(s: &Source) -> Option<Manifest> {
    let text = match s {
        Source::Boot(b) => elf::section(".loos.manifest", |at, n| Some(b.get(at as usize..(at as usize).checked_add(n)?)?.to_vec())),
        Source::File(path) => {
            let mut t = tree::tree();
            elf::section(".loos.manifest", |at, n| {
                let mut b = alloc::vec![0; n];
                (t.read(path, at, &mut b).ok()? == n).then_some(b)
            })
        }
    };
    Manifest::parse(&text?)
}

/// The kernel interface that the module in `file` was built for.
pub fn abi_of(file: &[u8]) -> Option<String> {
    let get = |at: u64, n: usize| Some(file.get(at as usize..(at as usize).checked_add(n)?)?.to_vec());
    Some(Manifest::parse(&elf::section(".loos.manifest", get)?)?.abi)
}

/// Whether the boot loader has to pass the module in `file`.
pub(crate) fn is_boot_module(file: &[u8]) -> bool {
    let get = |at: u64, n: usize| Some(file.get(at as usize..(at as usize).checked_add(n)?)?.to_vec());
    elf::section(".loos.manifest", get).and_then(|t| Manifest::parse(&t)).is_some_and(|m| m.load == When::Boot)
}

/// Every module file, the loader's first.
fn files() -> Vec<(String, Source)> {
    let mut v: Vec<(String, Source)> = Vec::new();
    for (n, b) in conf::modules() {
        // During and after an update the loader passes several versions: `.lkm`, `.new`, `.old`.
        let Some(name) = [".lkm", ".new", ".old"].iter().find_map(|s| n.strip_suffix(s)) else { continue };
        let source = Source::Boot(b);
        match v.iter_mut().find(|(o, _)| o == name) {
            None => v.push((name.into(), source)),
            Some((_, old)) if manifest_of(old).is_none_or(|m| m.abi != abi()) && manifest_of(&source).is_some_and(|m| m.abi == abi()) => *old = source,
            _ => {}
        }
    }
    let mut t = tree::tree();
    for dir in ["/drivers", "/modules"] {
        let dir = format!("{}{dir}", base());
        for e in t.read_dir(&dir).unwrap_or_default() {
            if let Some(n) = e.name.strip_suffix(".lkm") {
                v.push((n.into(), Source::File(format!("{dir}/{}", e.name))));
            }
        }
    }
    v
}

/// One line of `loos module list`.
pub struct Info {
    pub manifest: Manifest,
    pub loaded: bool,
    pub running: bool,
    /// Loaded without a valid signature.
    pub unsigned: bool,
    /// The file, or "boot" for the loader's.
    pub path: String,
}

/// All modules: the loaded ones and those that could be.
pub fn list() -> Vec<Info> {
    let mut out: Vec<Info> = Vec::new();
    for (name, source) in files() {
        let path = match &source {
            Source::Boot(_) => "boot".to_string(),
            Source::File(p) => p.clone(),
        };
        if let Some(i) = out.iter_mut().find(|i| i.manifest.name == name) {
            i.path = path; // the loader's copy is the same module
            continue;
        }
        if let Some(manifest) = manifest_of(&source).filter(|m| m.name == name) {
            out.push(Info { manifest, loaded: false, running: false, unsigned: false, path });
        }
    }
    for l in loaded() {
        let known = out.iter().position(|i| i.manifest.name == l.manifest.name);
        let i = known.unwrap_or_else(|| {
            out.push(Info { manifest: l.manifest.clone(), loaded: true, running: false, unsigned: false, path: "removed".into() });
            out.len() - 1
        });
        out[i].loaded = true;
        out[i].running = l.running;
        out[i].unsigned = l.trust == Trust::Unsigned;
    }
    out.sort_by(|a, b| (&a.manifest.kind, &a.manifest.name).cmp(&(&b.manifest.kind, &b.manifest.name)));
    out
}

pub fn is_loaded(name: &str) -> bool {
    position(name).is_some()
}
/// Names of loaded modules nothing vouches for.
pub fn unsigned() -> Vec<String> {
    loaded().iter().filter(|m| m.trust == Trust::Unsigned).map(|m| m.manifest.name.clone()).collect()
}

// ---------------------------------------------------------------- loading and unloading

/// Loads a module and what it depends on. Fine if it is loaded already.
pub fn load(name: &str) -> Result<(), Error> {
    load_with(name, false)
}
/// As [`load`], but this one module may be unsigned: only on the user's explicit request.
pub fn load_unsigned(name: &str) -> Result<(), Error> {
    load_with(name, true)
}

fn load_with(name: &str, unsigned: bool) -> Result<(), Error> {
    load_chain(name, unsigned, &mut Vec::new())
}

fn load_chain(name: &str, unsigned: bool, chain: &mut Vec<String>) -> Result<(), Error> {
    if is_loaded(name) {
        return Ok(());
    }
    let own = || String::from(name);
    if chain.iter().any(|c| c == name) {
        return Err(Error::Invalid(own(), format!("it depends on itself: {}", chain.join(" -> "))));
    }
    if !valid_name(name) {
        return Err(Error::NotFound(own()));
    }
    let source = files().into_iter().find(|(n, _)| n == name).ok_or_else(|| Error::NotFound(own()))?.1;
    let file;
    let bytes = match &source {
        Source::Boot(b) => *b,
        Source::File(p) => {
            file = tree::read(&mut tree::tree(), p).ok_or_else(|| Error::Invalid(own(), format!("{p} cannot be read")))?;
            &file[..]
        }
    };
    // Nothing of the file is looked at before this.
    let trust = signing::check(bytes, unsigned).map_err(|why| Error::Signature(own(), why))?;
    let get = |at: u64, n: usize| Some(bytes.get(at as usize..(at as usize).checked_add(n)?)?.to_vec());
    let manifest = elf::section(".loos.manifest", get).and_then(|t| Manifest::parse(&t)).ok_or_else(|| Error::Invalid(own(), "it is not a LoOS module: it has no manifest".into()))?;
    if manifest.name != name {
        return Err(Error::Invalid(own(), format!("the file holds the module {}", manifest.name)));
    }
    if manifest.abi != abi() {
        return Err(Error::Incompatible(own(), format!("it was built for kernel interface {}, this is {}", manifest.abi, abi())));
    }
    chain.push(own());
    for d in &manifest.depends {
        load_chain(d, false, chain).map_err(|e| Error::Depends(own(), Box::new(e)))?;
    }
    chain.pop();

    let find = |s: &str| kernel_symbol(s).or_else(|| manifest.depends.iter().find_map(|d| loaded()[position(d)?].image.find(s)));
    let image = Image::load(bytes, find).map_err(|e| match e {
        elf::Error::Format(why) => Error::Invalid(own(), why.into()),
        elf::Error::Memory => Error::Memory(own()),
        elf::Error::Missing(s) => Error::Incompatible(own(), format!("nothing provides {}{}", s[0], if s.len() > 1 { format!(" and {} more symbols", s.len() - 1) } else { String::new() })),
    })?;
    let start = image.find("loos_module").filter(|a| *a % 8 == 0 && image.range().contains(&(a + core::mem::size_of::<Module>())));
    // SAFETY: inside the image, aligned; the magic says that the rest is there.
    let Some(module) = start.map(|a| unsafe { &*(a as *const Module) }).filter(|m| m.magic == MAGIC) else {
        return Err(Error::Invalid(own(), "it has no entry point".into()));
    };
    let init = module.init;
    let l = Loaded { manifest, trust, image, running: false, stop: false, unload: false };
    let (version, unsigned) = (l.manifest.version.clone(), l.trust == Trust::Unsigned);
    loaded().push(l);
    if let Err(why) = init() {
        if let Some(i) = position(name) {
            release(loaded().remove(i));
        }
        return Err(Error::Init(own(), why));
    }
    kprintln!("module: {name} {version} loaded{}", if unsigned { " (UNSIGNED)" } else { "" });
    Ok(())
}

/// Frees an image nothing refers to; otherwise it stays, and the log says so.
fn release(l: Loaded) {
    let r = l.image.range();
    if input::used_by(&r) || block::used_by(&r) || services::used_by(&r) || crate::thread::used_by(&r) || tree::FS.within(&r) {
        kwarn!("module: {} left something registered; its memory is kept", l.manifest.name);
        l.image.leak();
    }
}

/// Unloads a module. One that is running in the foreground is asked to stop and unloaded when it has.
/// Returns whether it is gone already.
pub fn unload(name: &str) -> Result<bool, Error> {
    let own = || String::from(name);
    let i = position(name).ok_or_else(|| Error::NotLoaded(own()))?;
    let users: Vec<_> = loaded().iter().filter(|m| m.manifest.depends.iter().any(|d| d == name)).map(|m| m.manifest.name.clone()).collect();
    if !users.is_empty() {
        return Err(Error::InUse(own(), format!("unload {} first", users.join(", "))));
    }
    let l = &mut loaded()[i];
    if l.running {
        (l.stop, l.unload) = (true, true);
        return Ok(false);
    }
    let exit = l.module().exit;
    exit().map_err(|why| Error::InUse(own(), why))?;
    if let Some(i) = position(name) {
        release(loaded().remove(i));
    }
    kprintln!("module: {name} unloaded");
    Ok(true)
}

/// Loads a module if needed and runs its `main`. Returns what that returns.
pub fn run(name: &str, args: &str) -> Result<i32, Error> {
    load(name)?;
    let i = position(name).ok_or_else(|| Error::NotLoaded(name.into()))?;
    let l = &mut loaded()[i];
    if l.running {
        return Err(Error::InUse(name.into(), "it is running already".into()));
    }
    let main = l.module().main.ok_or_else(|| Error::Invalid(name.into(), "it does not run by itself".into()))?;
    (l.running, l.stop) = (true, false);
    let r = main(args);
    if let Some(l) = position(name).map(|i| &mut loaded()[i]) {
        l.running = false;
        if core::mem::take(&mut l.unload) {
            unload(name)?;
        }
    }
    Ok(r)
}

/// Asks a running module's `main` to return. False when it is not running.
pub fn stop(name: &str) -> bool {
    position(name).map(|i| &mut loaded()[i]).filter(|l| l.running).map(|l| l.stop = true).is_some()
}
/// For `main`: whether it should return.
pub fn stopping(name: &str) -> bool {
    position(name).is_some_and(|i| loaded()[i].stop)
}

// ---------------------------------------------------------------- start-up

/// What did not load during the start, for the desktop to tell the user.
static FAILED: Failed = Failed(UnsafeCell::new(Vec::new()));
struct Failed(UnsafeCell<Vec<String>>);
// SAFETY: the boot CPU's main loop only.
unsafe impl Sync for Failed {}

/// Takes the messages about modules that should have loaded by themselves and did not.
pub fn take_failures() -> Vec<String> {
    // SAFETY: see the Sync impl.
    core::mem::take(unsafe { &mut *FAILED.0.get() })
}

fn failed(e: &Error) {
    kwarn!("module: {e}");
    // SAFETY: as above.
    unsafe { &mut *FAILED.0.get() }.push(e.to_string());
}

/// Loads the drivers the loader brought for devices that are here, and the file system module.
pub(crate) fn load_boot_set() {
    let devices = pci::scan();
    let boot: Vec<_> = files().into_iter().filter(|(_, s)| matches!(s, Source::Boot(_))).collect();
    if boot.is_empty() {
        kwarn!("module: the boot loader passed no modules: the root volume cannot be mounted");
    }
    // The manifest only says whether to try: `load` checks the signature before it uses anything.
    for (name, source) in boot {
        match manifest_of(&source) {
            Some(m) if m.is_driver() && !m.pci.is_empty() && !devices.iter().any(|d| m.matches(d)) => {}
            _ => drop(load(&name).map_err(|e| failed(&e))),
        }
    }
}

/// Whether the boot configuration lets a module load and start by itself. `loos.modules=none`: nothing but what the
/// loader brought; `loos.modules=net,gui`: only these (and what they need); without it, everything LoOS ships.
/// `loos.cli` is everything but the desktop.
pub(crate) fn starts_by_itself(name: &str) -> bool {
    if name == "gui" && conf::flag("loos.cli") {
        return false;
    }
    conf::arg("loos.modules").is_none_or(|list| list.split(',').any(|n| n == name))
}

/// Loads from the root volume what this machine needs: the drivers of its devices, and everything marked `auto`.
pub(crate) fn load_defaults() {
    let devices = pci::scan();
    let named = conf::arg("loos.modules").is_some();
    for i in list() {
        let m = &i.manifest;
        // A module named in the boot configuration loads also if it otherwise waits to be needed.
        let fits = named || m.load == When::Auto || m.load == When::Device && devices.iter().any(|d| m.matches(d));
        if is_loaded(&m.name) || !fits || !starts_by_itself(&m.name) {
            continue;
        }
        match load(&m.name) {
            // A driver that looks for its device itself: not every machine has one.
            Err(e @ Error::Init(..)) if m.load == When::Auto && m.is_driver() => kprintln!("module: {e}"),
            r => drop(r.map_err(|e| failed(&e))),
        }
    }
}
