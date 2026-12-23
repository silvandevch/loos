#!/usr/bin/env bash
# Builds crates/loos-modtool for this machine if needed and runs it: modtool.sh build|pack|sign|mkfs|put ...
set -euo pipefail
root=$(cd "$(dirname "$0")" && pwd)/..
export CARGO_TARGET_DIR=${CARGO_TARGET_DIR:-${LOOS_RUST_TARGET:-/tmp/opencode/loos-target}}
env -u LOOS_ROOT_DER cargo ${LOOS_RUST_TOOLCHAIN-+1.97.1} build --release --offline -q -p loos-modtool \
    --manifest-path "$root/crates/Cargo.toml" --target-dir "$CARGO_TARGET_DIR/host" >&2
exec "$CARGO_TARGET_DIR/host/release/loos-modtool" "$@"
