# Kernel crypto and block-core contract

`crates/loos-security` provides the freestanding SHA-256, HMAC, PBKDF2 and
constant-time byte comparison API (C ABI in `crates/kffi/src/crypto.rs` for the
boot kernel and `crates/ffi/src/crypto.rs` for hosted builds). The
implementation has no dynamic state, network access, or platform calls.

`crates/ffi/src/block.rs` validates capacity and power-of-two sector alignment
before calling a device's read/write callback. It never rounds requests. Flush
is an explicit callback and returns an error when unavailable or failed.
Filesystem transactions must use it as their persistence barrier.
