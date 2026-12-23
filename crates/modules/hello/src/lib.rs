//! The smallest module that does something; docs/MODULES.md walks through it.
#![no_std]
extern crate alloc;

use alloc::string::String;
use kernel::kprintln;

/// Brings the module up. After an error nothing of it may be registered anywhere.
fn init() -> Result<(), String> {
    kprintln!("hello: init");
    Ok(())
}

/// Takes back everything `init` registered. An error keeps the module loaded.
fn exit() -> Result<(), String> {
    kprintln!("hello: exit");
    Ok(())
}

/// Optional: `loos run hello [arguments]`.
fn main(args: &str) -> i32 {
    kprintln!("hello: {args}");
    0
}

kernel::module!(init, exit, main);
