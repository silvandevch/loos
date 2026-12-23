#!/usr/bin/env bash
# The modular kernel in QEMU: modules load from btrfs and can be unloaded, signing holds at boot and cannot be left off,
# and failures are clear; systems from before modules can update to it. The tests are crates/loos-boottest.
#   boot/modules_test.sh [outdir] [case...]        Env: QEMU_ACCEL, QEMU_DISPLAY, BOOTTEST_WAIT (seconds per answer)
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd); root=$here/..
out=${1:-$root/out/boot}; [ $# -gt 0 ] && shift
bash "$here/uefi/build.sh" "$out" >/dev/null      # for the boot loader, which the bridge kernel carries
bash "$here/build-bridge.sh" "$out" >/dev/null
bash "$here/bios/build.sh" "$out" >/dev/null
export CARGO_TARGET_DIR=${CARGO_TARGET_DIR:-${LOOS_RUST_TARGET:-/tmp/opencode/loos-target}}
exec cargo ${LOOS_RUST_TOOLCHAIN-+1.97.1} run --release --offline -q -p loos-boottest --manifest-path "$root/crates/Cargo.toml" \
    --target-dir "$CARGO_TARGET_DIR/host" -- "$out" "$out/modules-test" "$@"
