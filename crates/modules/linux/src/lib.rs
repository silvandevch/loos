//! Runs Linux programs (Wine among them) and, through LoOS Prism, macOS programs in ring 3. An optional module: the
//! desktop loads it when the first program is started, and works without it.
#![no_std]
extern crate alloc;

mod apis;
mod engine;
mod relief;
mod session;
mod term;
mod windows;

use alloc::string::String;
use alloc::vec::Vec;
use kernel::services::{self, Player, Process, Programs, Task, PLAYER, PROGRAMS};
use kernel::{conf, console, kprintln, tree};

struct Runtime;
static RUNTIME: Runtime = Runtime;
impl Programs for Runtime {
    fn start(&self, argv: Vec<String>) -> Result<u32, String> {
        session::start(argv)
    }
    fn ended(&self) -> Vec<(u32, i32)> {
        session::ended()
    }
    fn rest(&self) -> u32 {
        session::rest()
    }
    fn pointer(&self, dx: i32, dy: i32) -> bool {
        session::pointer(dx, dy)
    }
    fn processes(&self) -> Vec<Process> {
        session::processes()
    }
    fn socket_owners(&self) -> Vec<((bool, usize), u32)> {
        session::socket_owners()
    }
    fn kill(&self, pid: u32) -> bool {
        session::kill(pid)
    }
    fn network(&self) {
        engine::network();
    }
    fn has(&self, pid: u32) -> bool {
        session::has(pid)
    }
}
impl Player for Runtime {
    fn ready(&self) -> Option<usize> {
        engine::sound_ready()
    }
    fn play(&self, out: &mut [i32]) {
        engine::play(out);
    }
}
impl Task for Runtime {
    fn run(&self) {
        session::pump();
    }
}

/// To the log.
pub(crate) fn say(s: &str) {
    kernel::log::print(format_args!("{s}"));
}

fn init() -> Result<(), String> {
    PROGRAMS.set(Some(&RUNTIME));
    PLAYER.set(Some(&RUNTIME));
    services::add_task(&RUNTIME);
    Ok(())
}
fn exit() -> Result<(), String> {
    if session::busy() {
        return Err("programs are running".into());
    }
    session::close_windows();
    if !engine::stop() {
        return Err("another processor is still running a program".into());
    }
    services::remove_task(&RUNTIME);
    PLAYER.set(None);
    PROGRAMS.set(None);
    Ok(())
}

/// `<program> [arguments]`, or `boot <words>` for `loos.lin=` of the boot configuration.
fn main(args: &str) -> i32 {
    let boot = args.strip_prefix("boot ");
    let argv = match boot {
        Some(words) => session::boot_words(words),
        None => Some(args.split_whitespace().map(String::from).collect()),
    };
    let Some(argv) = argv.filter(|a: &Vec<String>| !a.is_empty()) else {
        kprintln!("Usage: loos run linux <program> [arguments]");
        return 1;
    };
    if session::desktop().is_some() {
        // From the desktop's terminal: the program joins the others.
        return match session::start(argv) {
            Ok(pid) => {
                kprintln!("lin: started as process {pid}");
                0
            }
            Err(why) => {
                kprintln!("lin: {why}");
                1
            }
        };
    }
    if conf::flag("loos.net") && !lkm_net::wait_ready(8000) {
        kprintln!("lin: no network yet");
    }
    let screen = console::take();
    let status = session::run(argv, screen.as_ref());
    tree::save();
    // A boot test looks at the last frame.
    if !conf::flag("loos.lin.stop") {
        console::release();
    }
    status
}

kernel::module!(init, exit, main);
