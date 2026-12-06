#!/usr/bin/env bash
# Runs Flatpak inside LoOS: the Ubuntu-installed CLI, a real user installation (runtime + app),
# a real system D-Bus, and the LoOS bwrap shim.
#
#   boot/flatpak_test.sh
#
# Requires the host `flatpak` (used once to build a ~84 KiB test runtime/app bundle) and network
# on the first run (to install the Ubuntu Flatpak dependency closure into /tmp/flatpak-root).
#
# What this proves: Flatpak resolves its runtime, constructs the bwrap argument vector, and the
# app runs. What it does not prove: sandboxing. The shim performs no mount/user/PID/network
# isolation; see tools/bwrap-shim.sh.
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd); root=$here/..
out=${LOOS_BOOT_OUT:-/tmp/opencode/flatpak-test}; mkdir -p "$out"
fp=${FLATPAK_ROOT:-/tmp/flatpak-root}

# 1. Ubuntu Flatpak dependency closure (cached).
if [ ! -x "$fp/usr/bin/flatpak" ]; then
    echo "installing the Ubuntu Flatpak closure into $fp (first run downloads ~94 MiB)"
    LOOS_FULL=1 cargo run -q --manifest-path "$root/crates/Cargo.toml" -p loos-pkgd --example install -- /tmp/ubuntu flatpak "$fp"
fi

# 2. A tiny real runtime + app, installed as a Flatpak user installation.
work=$(mktemp -d); trap 'rm -rf "$work"' EXIT
mkdir -p "$work/rt/files/usr/bin" "$work/app/files/bin" "$work/home"
printf '[Runtime]\nname=org.test.Platform\nruntime=org.test.Platform/x86_64/1.0\n' > "$work/rt/metadata"
printf '[Application]\nname=org.test.App\nruntime=org.test.Platform/x86_64/1.0\ncommand=hello\n' > "$work/app/metadata"
printf '#!/bin/sh\necho "hello from flatpak"\n' > "$work/app/files/bin/hello"
chmod +x "$work/app/files/bin/hello"
flatpak build-finish "$work/rt" >/dev/null 2>&1
flatpak build-finish "$work/app" >/dev/null 2>&1
flatpak build-export --runtime --files=files "$work/repo" "$work/rt" 1.0 >/dev/null 2>&1
flatpak build-export "$work/repo" "$work/app" stable >/dev/null 2>&1
HOME="$work/home" flatpak --user remote-add --if-not-exists --no-gpg-verify local "$work/repo" >/dev/null 2>&1
HOME="$work/home" flatpak --user install -y local org.test.Platform//1.0 >/dev/null 2>&1
HOME="$work/home" flatpak --user install -y local org.test.App//stable >/dev/null 2>&1

# 3. A system bus for Flatpak (the only service it needs before launching the app).
cat > "$work/system.conf" <<'EOF'
<!DOCTYPE busconfig PUBLIC "-//freedesktop//DTD D-Bus Bus Configuration 1.0//EN"
 "http://www.freedesktop.org/standards/dbus/1.0/busconfig.dtd">
<busconfig>
  <type>system</type>
  <listen>unix:path=/run/dbus/system_bus_socket</listen>
  <auth>EXTERNAL</auth>
  <policy context="default">
    <allow user="*"/><allow own="*"/><allow send_destination="*"/><allow receive_sender="*"/>
  </policy>
</busconfig>
EOF
cat > "$work/run.sh" <<'EOF'
#!/bin/bash
export HOME=/home
export LD_LIBRARY_PATH=/usr/lib/x86_64-linux-gnu
export DBUS_SYSTEM_BUS_ADDRESS=unix:path=/run/dbus/system_bus_socket
mkdir -p /run/dbus
/usr/bin/dbus-daemon --config-file=/home/system.conf --fork --nopidfile --print-address
exec /usr/bin/flatpak --user run --no-session-bus --no-a11y-bus --no-documents-portal org.test.App
EOF
chmod +x "$work/run.sh"

# 4. Boot LoOS with the Flatpak tree, the installation, the bus config and the shim.
ROOTFS_BINS="/usr/bin/bash /usr/bin/sh /usr/bin/mkdir /usr/bin/env $fp/usr=/usr $fp/etc=/etc $root/tools/bwrap-shim.sh=/usr/bin/bwrap $work/home/.local/share/flatpak=/home/.local/share/flatpak $work/system.conf=/home/system.conf $work/run.sh=/home/run.sh" \
QEMU_DISPLAY=${QEMU_DISPLAY:-none} TIMEOUT=${TIMEOUT:-180} LOOS_BOOT_OUT="$out" \
    "$here/lin_dyn_test.sh" "/home/run.sh" >/dev/null 2>&1 || true

log=$out/lin-dyn.log
if grep -aq "hello from flatpak" "$log" && grep -aq "program finished, status 0" "$log"; then
    echo "flatpak test ok: flatpak run org.test.App printed its output"
else
    echo "flatpak test FAILED"; grep -avE '^lin:   \[' "$log" | tail -20; exit 1
fi
