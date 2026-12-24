//! Host tests for the kernel lock (`src/klock.rs`); see `heap.rs` for why the file is included.
/// Nobody to wake here.
mod smp {
    pub fn take_owed() -> u32 {
        0
    }
    pub fn wake_all(_: u32) {}
}
#[allow(dead_code)]
#[path = "../src/klock.rs"]
mod klock;
