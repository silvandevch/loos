//! Runs Linux programs (Wine among them) and, through LoOS Prism, macOS programs in ring 3. An optional module: the
//! desktop loads it when the first program is started, and works without it.
#![no_std]
extern crate alloc;

mod session;
mod term;

use alloc::string::String;
use alloc::vec::Vec;
use kernel::console::Video;
use kernel::services::{Process, Programs, PROGRAMS};
use kernel::{conf, console, kprintln, tree};

struct Runtime;
static RUNTIME: Runtime = Runtime;
impl Programs for Runtime {
    fn run(&self, argv: Vec<String>, screen: &Video) -> i32 {
        session::session(argv, Some(screen))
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
    fn has(&self, pid: u32) -> bool {
        session::has(pid)
    }
}

fn init() -> Result<(), String> {
    PROGRAMS.set(Some(&RUNTIME));
    Ok(())
}
fn exit() -> Result<(), String> {
    if !session::dismiss_workers() {
        return Err("another processor is still running a program".into());
    }
    PROGRAMS.set(None);
    Ok(())
}

/// `<program> [arguments]`, or `boot <words>` for `loos.lin=` of the boot configuration.
fn main(args: &str) -> i32 {
    let argv = match args.strip_prefix("boot ") {
        Some(words) => session::boot_words(words),
        None => Some(args.split_whitespace().map(String::from).collect()),
    };
    let Some(argv) = argv.filter(|a: &Vec<String>| !a.is_empty()) else {
        kprintln!("Usage: loos run linux <program> [arguments]");
        return 1;
    };
    if conf::flag("loos.net") && !lkm_net::wait_ready(8000) {
        kprintln!("lin: no network yet");
    }
    let screen = console::take();
    let status = session::session(argv, screen.as_ref());
    tree::forget_unlinked();
    tree::save();
    // A boot test looks at the last frame.
    if !conf::flag("loos.lin.stop") {
        console::release();
    }
    status
}

kernel::module!(init, exit, main);
