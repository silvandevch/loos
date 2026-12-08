#!/usr/bin/env bash
# Proves that Flatpak *installs* inside LoOS, not just runs a pre-made installation.
#
#   boot/flatpak_install_test.sh
#
# The host prepares a local OSTree repository (runtime + app) with its own flatpak and exports it.
# The guest then adds the remote, runs `flatpak install --user` twice (runtime, app) and
# `flatpak run` through the LoOS bwrap shim. Nothing is installed on the host.
#
# What this proves: Flatpak's deployment path (OSTree pull, deploy, exports, metadata) works in
# LoOS. What it does not prove: sandboxing, or that Flathub's HTTPS summary/TLS path works; a
# Flathub install adds only the remote URL and TLS, which the Store's other sources already use.
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd); root=$here/..
out=${LOOS_BOOT_OUT:-/tmp/opencode/flatpak-install-test}; mkdir -p "$out"
fp=${FLATPAK_ROOT:-/tmp/flatpak-root}

# 1. The Ubuntu Flatpak dependency closure (verified .debs, cached), the same steps the Store takes.
if [ ! -x "$fp/usr/bin/flatpak" ]; then
    echo "installing the Ubuntu Flatpak closure into $fp (first run downloads ~94 MiB)"
    LOOS_FULL=1 cargo run -q --manifest-path "$root/crates/Cargo.toml" -p loos-pkgd --example install -- /tmp/ubuntu flatpak "$fp"
fi

# 2. A tiny runtime + app, exported to a local OSTree repository. No installation happens here.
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

# 3. A system bus (Flatpak opens it before it will deploy anything).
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
set -e
export HOME=/home
export LD_LIBRARY_PATH=/usr/lib/x86_64-linux-gnu
export DBUS_SYSTEM_BUS_ADDRESS=unix:path=/run/dbus/system_bus_socket
mkdir -p /run/dbus
/usr/bin/dbus-daemon --config-file=/home/system.conf --fork --nopidfile --print-address
/usr/bin/flatpak --user remote-add --if-not-exists --no-gpg-verify local /repo
/usr/bin/flatpak --user install -y --noninteractive local org.test.Platform//1.0
/usr/bin/flatpak --user install -y --noninteractive local org.test.App//stable
/usr/bin/flatpak --user list
exec /usr/bin/flatpak --user run --no-session-bus --no-a11y-bus --no-documents-portal org.test.App
EOF
chmod +x "$work/run.sh"
mkdir -p "$work/flatpak"

# 4. Boot LoOS with the CLI closure, the repository and the guest script.
ROOTFS_BINS="/usr/bin/bash /usr/bin/sh /usr/bin/mkdir /usr/bin/env $fp/usr=/usr $fp/etc=/etc $root/tools/bwrap-shim.sh=/usr/bin/bwrap $work/repo=/repo $work/system.conf=/home/system.conf $work/run.sh=/home/run.sh" \
QEMU_DISPLAY=${QEMU_DISPLAY:-none} TIMEOUT=${TIMEOUT:-240} LOOS_BOOT_OUT="$out" \
    "$here/lin_dyn_test.sh" "/home/run.sh" >/dev/null 2>&1 || true

log=$out/lin-dyn.log
if grep -aq "hello from flatpak" "$log" && grep -aq "program finished, status 0" "$log"; then
    echo "flatpak install test ok: the guest installed the runtime and app, then ran it"
else
    echo "flatpak install test FAILED"; grep -avE '^lin:   \[' "$log" | tail -25; exit 1
fi
