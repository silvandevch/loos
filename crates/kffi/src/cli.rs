//! The command line: one command, `loos`. It works on the serial console at any time, and on the screen and keyboard
//! while no module has the screen. The GUI's terminal runs the same commands through [`command`].
use crate::input::{self, KEY};
use crate::log::{now_ms, say, serial_read};
use crate::modules::{self, Info};
use crate::{auth, block, console, klock, power, signing, smp, stat, thread, tree};
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::cell::UnsafeCell;

const HELP: &str = "\
loos status                          what is running
loos module list                     every module: kind, state, version
loos module info <name>              what a module is and needs
loos module load <name>              load a module and what it depends on
loos module load --unsigned <name>   load one module that has no signature (dangerous)
loos module unload <name>            unload a module
loos driver list | load | unload     the same for drivers
loos gui                             start the desktop (loads it if needed)
loos gui stop                        close the desktop
loos run <name> [arguments]          run a module that works in the foreground
loos signing                         whether modules must be signed
loos signing disable | enable        for this session only; every start requires signatures
loos threads                         processors, kernel threads, and how quick the desktop is
loos log                             the kernel log of this session
loos restart | off                   restart or turn off the machine
loos logout                          sign out of this console";

/// Who gives a command.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Caller {
    /// May change modules, signing and power.
    pub admin: bool,
    /// Typed inside the desktop, which then cannot start another foreground module.
    pub in_gui: bool,
}

const ADMIN: &str = "Only an administrator can do that.";

/// What the processors and the kernel's threads did since the last call.
fn threads() -> String {
    /// When that was, and each processor's idle time then.
    struct Last(UnsafeCell<(u64, [u64; smp::MAX_CPU])>);
    // SAFETY: accessed with the kernel lock held.
    unsafe impl Sync for Last {}
    static LAST: Last = Last(UnsafeCell::new((0, [0; smp::MAX_CPU])));
    extern "C" {
        fn time_us() -> u64;
        fn time_cycles_per_us() -> u64;
    }
    // SAFETY: monotonic clock; see the Sync impl.
    let (now, (then, idle)) = unsafe { (time_us(), &mut *LAST.0.get()) };
    let took = (now - core::mem::replace(then, now)).max(1);
    // SAFETY: plain C accessor.
    let per_us = unsafe { time_cycles_per_us() }.max(1);
    let busy: Vec<String> = (0..smp::online()).map(|c| {
        let was = core::mem::replace(&mut idle[c], smp::idle_time_us(c));
        format!("{}%", 100 - ((idle[c] - was) * 100 / took).min(100))
    }).collect();
    let (steps, us, longest) = stat::main_loop();
    let mut out = format!("processors: {} busy\nmain loop: {steps} steps, {} us on average, longest {longest} us\n", busy.join(" "), us / steps.max(1));
    let [desktop, threads, programs] = klock::held().map(|(all, longest)| format!("{} ms, longest {} us", all / per_us / 1000, longest / per_us));
    out += &format!("kernel lock: desktop {desktop}; threads {threads}; programs {programs}\n");
    for t in thread::list() {
        out += &format!("thread {:<18} {:<11} {:>8} ms, stack {:>3} KiB\n", t.name, format!("{:?}", t.class).to_lowercase(), t.cpu_us / 1000, t.stack.div_ceil(1024));
    }
    out
}

/// Runs one command line and returns what to print.
pub fn command(line: &str, caller: Caller) -> String {
    let words: Vec<&str> = line.split_whitespace().collect();
    let (Some(&"loos"), args) = (words.first(), words.get(1..).unwrap_or(&[])) else {
        return if words.is_empty() { String::new() } else { "Commands start with `loos`. Try `loos help`.".into() };
    };
    let admin = |f: &dyn Fn() -> String| if caller.admin { f() } else { ADMIN.into() };
    match args {
        [] | ["help"] => HELP.into(),
        ["status"] => status(),
        ["threads"] => threads(),
        ["module" | "modules"] | ["module" | "modules", "list"] => list(|_| true),
        ["driver" | "drivers"] | ["driver" | "drivers", "list"] => list(|i| i.manifest.is_driver()),
        ["module" | "driver", "info", name] => info(name),
        ["module" | "driver", "load", "--unsigned", name] | ["module" | "driver", "load", name, "--unsigned"] => admin(&|| load(args[0], name, true)),
        ["module" | "driver", "load", name] if !name.starts_with('-') => admin(&|| load(args[0], name, false)),
        ["module" | "driver", "unload", name] => admin(&|| unload(args[0], name)),
        ["gui"] => foreground("gui", "", caller),
        ["gui", "stop"] => {
            if modules::stop("gui") { "Closing the desktop.".into() } else { "The desktop is not running.".into() }
        }
        ["run", name, rest @ ..] => admin(&|| foreground(name, &rest.join(" "), caller)),
        ["signing"] | ["signing", "status"] => signing_status(),
        ["signing", "disable"] => admin(&|| match signing::disable() {
            Ok(()) => "\x1b[33mWARNING: modules no longer need a signature. An unsigned module can read and change everything on this\n\
                machine, and hide itself. This ends with `loos signing enable` or at the next start.\x1b[0m".into(),
            Err(why) => format!("Not possible: {why}."),
        }),
        ["signing", "enable"] => admin(&|| {
            signing::enable();
            signing_status()
        }),
        ["restart" | "reboot"] => admin(&|| power::restart()),
        ["off" | "poweroff" | "shutdown"] => admin(&|| {
            power::off();
            "The machine did not turn off.".into()
        }),
        // It names the disks and programs of whoever uses the machine.
        ["log"] => admin(&|| crate::log::text().trim_end().into()),
        ["logout"] => {
            cli().user = None;
            String::new()
        }
        ["module" | "driver", "load" | "unload" | "info", ..] => format!("Usage: loos {} {} <name>", args[0], args[1]),
        _ => format!("Unknown command: loos {}\nTry `loos help`.", args.join(" ")),
    }
}

fn state(i: &Info) -> &'static str {
    match (i.running, i.loaded) {
        (true, _) => "running",
        (_, true) => "loaded",
        _ => "-",
    }
}

fn list(want: impl Fn(&Info) -> bool) -> String {
    let all: Vec<Info> = modules::list().into_iter().filter(want).collect();
    if all.is_empty() {
        return match tree::root() {
            Ok(_) => "No modules were found in /drivers and /modules.".into(),
            Err(why) => format!("No modules: the root volume is not mounted: {why}."),
        };
    }
    let mut out = format!("{:<16}{:<9}{:<9}{:<9}WHAT IT IS", "NAME", "KIND", "STATE", "VERSION");
    for i in &all {
        let m = &i.manifest;
        out += &format!("\n{:<16}{:<9}{:<9}{:<9}{}{}", m.name, m.kind, state(i), m.version, m.about, if i.unsigned { "  \x1b[33m[UNSIGNED]\x1b[0m" } else { "" });
    }
    out
}

fn info(name: &str) -> String {
    let Some(i) = modules::list().into_iter().find(|i| i.manifest.name == name) else { return modules::Error::NotFound(name.into()).to_string() };
    let m = &i.manifest;
    let or_none = |s: String| if s.is_empty() { "nothing".into() } else { s };
    format!(
        "{} {} ({}): {}\nstate:      {}{}\nfile:       {}\ndepends on: {}\nloads:      {}",
        m.name, m.version, m.kind, m.about, state(&i).replace('-', "not loaded"), if i.unsigned { ", UNSIGNED" } else { "" }, i.path, or_none(m.depends.join(", ")),
        match m.load {
            modules::When::Boot => "at every start, from the boot partition",
            modules::When::Auto => "at every start",
            modules::When::Device => "when its device is there",
            modules::When::Demand => "when something needs it",
        }
    )
}

/// `loos driver` only touches drivers, so that a typo does not unload the desktop.
fn wrong_kind(what: &str, name: &str) -> Option<String> {
    let i = modules::list().into_iter().find(|i| i.manifest.name == name)?;
    (what == "driver" && !i.manifest.is_driver()).then(|| format!("{name} is not a driver. Use `loos module`."))
}

fn load(what: &str, name: &str, unsigned: bool) -> String {
    if let Some(e) = wrong_kind(what, name) {
        return e;
    }
    if modules::is_loaded(name) {
        return format!("{name} is loaded already.");
    }
    match if unsigned { modules::load_unsigned(name) } else { modules::load(name) } {
        Ok(()) if modules::unsigned().iter().any(|u| u == name) => format!("\x1b[33mWARNING: {name} was loaded without a signature. Nobody vouches for what it does.\x1b[0m"),
        Ok(()) => format!("{name} loaded."),
        Err(e) => format!("\x1b[31m{e}\x1b[0m"),
    }
}

fn unload(what: &str, name: &str) -> String {
    if let Some(e) = wrong_kind(what, name) {
        return e;
    }
    match modules::unload(name) {
        Ok(true) => format!("{name} unloaded."),
        Ok(false) => format!("{name} is running: it will close and then be unloaded."),
        Err(e) => format!("\x1b[31m{e}\x1b[0m"),
    }
}

fn foreground(name: &str, args: &str, caller: Caller) -> String {
    if caller.in_gui {
        return "That needs the whole screen: close the desktop first.".into();
    }
    let done = modules::run(name, args);
    if name == "gui" {
        forget_user(); // whoever sits there when the desktop closes has to say who they are
    }
    match done {
        Ok(0) => String::new(),
        Ok(r) => format!("{name} ended with status {r}."),
        Err(e) => format!("\x1b[31m{e}\x1b[0m"),
    }
}

fn signing_status() -> String {
    let mut out: String = if signing::required() { "Modules must be signed.".into() } else { "\x1b[33mSIGNING IS OFF for this session: unsigned modules can load.\x1b[0m".into() };
    let u = modules::unsigned();
    if !u.is_empty() {
        out += &format!("\nLoaded without a signature: {}. Remove with `loos module unload <name>`.", u.join(", "));
    }
    out
}

fn status() -> String {
    let all = modules::list();
    let running: Vec<_> = all.iter().filter(|i| i.running).map(|i| i.manifest.name.as_str()).collect();
    format!(
        "LoOS {} (kernel interface {})\nroot:     {}\ndisks:    {}\nmodules:  {} of {} loaded{}\nsigning:  {}",
        env!("CARGO_PKG_VERSION"), modules::abi(),
        tree::root().unwrap_or_else(|e| format!("\x1b[31mNOT MOUNTED: {e}\x1b[0m")),
        block::all().map(|d| format!("{} ({}, {} MiB)", d.name(), d.model(), d.sectors() >> 11)).collect::<Vec<_>>().join(", "),
        all.iter().filter(|i| i.loaded).count(), all.len(),
        if running.is_empty() { String::new() } else { format!(", running: {}", running.join(", ")) },
        signing_status().replace('\n', "\n          ")
    )
}

// ---------------------------------------------------------------- the console

/// Wrong passwords before each further try costs time.
const FREE_TRIES: u32 = 3;

struct Cli {
    line: String,
    prompted: bool,
    user: Option<String>,
    /// The name given at the sign-in, while the password is asked for.
    name: Option<String>,
    failures: u32,
    locked_until: u32,
}
struct Slot(UnsafeCell<Cli>);
// SAFETY: the boot CPU's main loop only.
unsafe impl Sync for Slot {}
static CLI: Slot = Slot(UnsafeCell::new(Cli { line: String::new(), prompted: false, user: None, name: None, failures: 0, locked_until: 0 }));
/// Commands may run a module that polls the console again, so no reference is held across [`command`].
fn cli() -> &'static mut Cli {
    // SAFETY: see the Sync impl.
    unsafe { &mut *CLI.0.get() }
}

fn prompt() {
    let c = cli();
    if core::mem::replace(&mut c.prompted, true) {
        return;
    }
    if auth::required() && c.user.is_none() {
        say(if c.name.is_some() { "Password: " } else { "\nSign in to use the console.\nUser: " });
    } else {
        if !signing::required() {
            say("\x1b[33m[SIGNING OFF]\x1b[0m ");
        } else if !modules::unsigned().is_empty() {
            say("\x1b[33m[UNSIGNED MODULE]\x1b[0m ");
        }
        say(c.user.as_deref().unwrap_or("loos"));
        say("> ");
    }
    console::flush();
}

fn enter() {
    say("\n");
    let line = core::mem::take(&mut cli().line);
    cli().prompted = false;
    if auth::required() && cli().user.is_none() {
        return sign_in(line);
    }
    let admin = cli().user.as_ref().is_none_or(|u| auth::is_admin(u));
    let out = command(&line, Caller { admin, in_gui: false });
    cli().prompted = false; // a module that had the foreground may have used the console meanwhile
    if !out.is_empty() {
        say(&out);
        say("\n");
    }
}

fn sign_in(line: String) {
    let c = cli();
    let Some(name) = c.name.take() else {
        c.name = Some(line).filter(|l| !l.trim().is_empty()).map(|l| l.trim().into());
        return;
    };
    let now = now_ms();
    if (c.locked_until.wrapping_sub(now) as i32) > 0 {
        return say(&format!("Too many wrong passwords. Try again in {} s.\n", c.locked_until.wrapping_sub(now) / 1000 + 1));
    }
    if auth::check(&name, &line) {
        c.failures = 0;
        crate::kprintln!("console: signed in as {name}");
        c.user = Some(name);
        say("Type `loos help` for the commands, `loos gui` for the desktop.\n");
        return;
    }
    c.failures += 1;
    if c.failures >= FREE_TRIES {
        c.locked_until = now.wrapping_add(5000 << (c.failures - FREE_TRIES).min(6));
    }
    say("That name and password do not match.\n");
}

fn feed(b: u8) {
    prompt();
    let c = cli();
    let secret = c.name.is_some() && c.user.is_none();
    match b {
        b'\r' | b'\n' => enter(),
        8 | 127 => {
            if c.line.pop().is_some() && !secret {
                say("\x08 \x08");
            }
        }
        3 | 0x15 => {
            c.line.clear();
            say("^C\n");
            c.prompted = false;
        }
        b' '..=b'~' if c.line.len() < 200 => {
            c.line.push(b as char);
            if !secret {
                say((b as char).encode_utf8(&mut [0; 4]));
            }
        }
        _ => {}
    }
    prompt();
    console::flush();
}

/// Handles what was typed on the serial line, whatever has the foreground: the console there always works.
pub(crate) fn poll() {
    while let Some(b) = serial_read() {
        feed(b);
    }
}

/// The console has the keyboard and the screen, until the machine is turned off.
pub(crate) fn run() -> ! {
    // What was typed at the desktop does not count as a sign-in here.
    cli().user = None;
    console::open();
    say("\nLoOS console. ");
    say(if auth::required() { "\n" } else { "Type `loos help` for the commands, `loos gui` for the desktop.\n" });
    cli().prompted = false;
    input::reset();
    let mut saved = now_ms();
    loop {
        prompt();
        crate::services::background();
        while let Some(k) = input::poll() {
            if k.ty == KEY && k.down {
                match (k.key, k.ch) {
                    (0x63, _) if k.mods & 2 != 0 => feed(3), // Ctrl+C
                    (13, _) => feed(b'\r'),
                    (8, _) => feed(8),
                    (_, c @ 0x20..=0x7e) if k.mods & 2 == 0 => feed(c as u8),
                    _ => {}
                }
            }
        }
        if now_ms().wrapping_sub(saved) > 1000 {
            saved = now_ms();
            tree::save();
        }
        crate::idle_us(if now_ms().wrapping_sub(input::last_ms()) < 200 { 1000 } else { 8000 });
    }
}

/// Signs the console out.
pub(crate) fn forget_user() {
    let c = cli();
    (c.user, c.name, c.prompted) = (None, None, false);
    c.line.clear();
}
