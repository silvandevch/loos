#!/usr/bin/env bash
# Builds tests/win/cube32.rs, a 32-bit Windows program, with the Rust compiler alone: its `core` is compiled from rust-src
# once. Prints where the program is.
#   cube32.sh OUTDIR
set -eu
root=$(cd "$(dirname "$0")/.." && pwd); mkdir -p "$1"; out=$(cd "$1" && pwd)
sys=$(rustc --print sysroot); host=$(rustc -vV | sed -n 's/^host: //p'); lib=$out/lib-$(rustc -V | md5sum | cut -c1-8)
export RUSTC_BOOTSTRAP=1   # `core` for a target rustup has not installed
rc() { rustc --target i686-pc-windows-msvc -Copt-level=2 -Cpanic=abort -L "$lib" "$@"; }
if [ ! -s "$lib/libcore.rlib" ] || [ ! -s "$lib/libcompiler_builtins.rlib" ]; then
    mkdir -p "$lib"
    rc --edition 2024 --crate-name core --crate-type rlib --cap-lints allow --out-dir "$lib" "$sys/lib/rustlib/src/rust/library/core/src/lib.rs"
    cat > "$lib/none.rs" <<'R'   # the few functions the compiler calls by itself
#![feature(compiler_builtins)]
#![no_std]
#![compiler_builtins]
#![no_builtins]
#[no_mangle] pub unsafe extern "C" fn memcpy(to: *mut u8, from: *const u8, n: usize) -> *mut u8 { let mut i = 0; while i < n { *to.add(i) = *from.add(i); i += 1 } to }
#[no_mangle] pub unsafe extern "C" fn memset(to: *mut u8, v: i32, n: usize) -> *mut u8 { let mut i = 0; while i < n { *to.add(i) = v as u8; i += 1 } to }
#[no_mangle] pub unsafe extern "C" fn strlen(s: *const u8) -> usize { let mut i = 0; while *s.add(i) != 0 { i += 1 } i }
R
    rc --edition 2021 --crate-name compiler_builtins --crate-type rlib --cap-lints allow --out-dir "$lib" "$lib/none.rs"
fi
if [ ! "$out/cube32.exe" -nt "$root/tests/win/cube32.rs" ]; then
    args=(); for a in subsystem:console entry:mainCRTStartup nodefaultlib safeseh:no debug:none; do args+=("-Clink-arg=/$a"); done
    rc --edition 2021 -Clinker="$sys/lib/rustlib/$host/bin/rust-lld" "${args[@]}" -o "$out/cube32.exe" "$root/tests/win/cube32.rs"
fi
echo "$out/cube32.exe"
