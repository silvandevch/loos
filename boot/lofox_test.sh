#!/usr/bin/env bash
# LoFox end-to-end proof: boot LoOS, run LoFox (Firefox/Gecko + LoOS defaults
# from ports/lofox/) on the Lin layer, open a local page, and require that the
# page actually painted (green background pixels on screen) and that the
# browser chrome reacts to input.
#
#   boot/lofox_test.sh [test|run] [url]
#     test  (default) screenshot + pixel assertions, then quit
#     run             interactive: boots into LoFox on the QEMU display until
#                     the window closes or LOFOX_TIMEOUT (seconds) elapses
#   LOFOX_URL=...     page to open in test mode (default: the staged green page)
#
# Screenshots + log land in $LOOS_BOOT_OUT (default out/lofox).
set -u
here=$(cd "$(dirname "$0")" && pwd); root=$here/..
mode=${1:-test}; url=${2:-${LOFOX_URL:-}}
# Multi-hundred-MB staging + rootfs: keep it off the slow exFAT repo drive
# (same reason lin_app_test.sh defaults under ~/.cache/loos-build).
out=${LOOS_BOOT_OUT:-${LOOS_BUILD:-$HOME/.cache/loos-build}/lofox}; mkdir -p "$out"; out=$(cd "$out" && pwd)

# Stage the LoFox payload (Firefox tree + LoOS defaults) once per out dir.
stage=$out/stage
if [ ! -x "$stage/usr/lib64/firefox/firefox" ]; then
    bash "$root/ports/lofox/stage.sh" "$stage" >/dev/null || { echo "lofox staging failed"; exit 1; }
fi

# Local test page: unmistakable green, so "did Gecko paint content?" is a
# pixel question, not an eyeball question.
page=$out/page.html
cat > "$page" <<'EOF'
<!doctype html><html><head><title>LoFox local page</title></head>
<body style="background:#00aa00;margin:0"><h1 style="color:#ffffff;font:64px sans-serif">LoOS local page</h1></body></html>
EOF

prof=$stage/home-user/.config/lofox/profile
mkdir -p "$prof"
# Apply the shipped defaults as the profile's user.js too, so the test proves
# the exact prefs that ship (defaults/pref/lofox.js also loads from the tree).
# user.js needs user_pref(); the defaults file uses pref().
sed 's/^pref(/user_pref(/' "$root/ports/lofox/defaults/pref/lofox.js" > "$prof/user.js"

# Serve the test page over the QEMU user-network gateway (10.0.2.2 = this host):
# real Necko navigation through the LoOS network stack, no TLS, fully offline.
srv_pid=""
if [ -z "$url" ]; then
    url="http://10.0.2.2:8931/page.html"
    python3 -m http.server 8931 --bind 0.0.0.0 --directory "$out" >"$out/http.log" 2>&1 &
    srv_pid=$!
fi

args=$out/lofox.args
{
    case "${STRACE:-}" in @*) printf 'strace%s\n' "$STRACE" ;; '') ;; *) printf 'strace:%s\n' "$STRACE" ;; esac
    printf '%s\n' HOME=/home/user USER=user GTK_THEME=Adwaita:dark /usr/bin/lofox "$url"
} > "$args"

common="/usr/share/glycin-loaders /usr/libexec/glycin-loaders /etc/fonts /usr/share/fonts/adwaita-sans-fonts /usr/share/fonts/google-noto-vf /usr/share/glib-2.0/schemas /usr/share/icons/Adwaita /usr/share/icons/hicolor /usr/share/xkeyboard-config-2 /usr/share/mime /usr/bin/bash /usr/bin/sh /usr/bin/uname /usr/bin/getconf"
rootfs="$args $page=/home/user/lofox-page.html $stage/usr/lib64/firefox=/usr/lib64/firefox $stage/usr/bin/lofox=/usr/bin/lofox $stage/usr/share/lofox=/usr/share/lofox $stage/home-user=/home/user /usr/lib64/libgtk-3.so.0 /usr/lib64/gdk-pixbuf-2.0 /etc/fonts /usr/share/fonts/adwaita-sans-fonts /usr/share/fonts/google-noto-vf /usr/share/glib-2.0/schemas /usr/share/icons/Adwaita /usr/lib64/gdk-pixbuf-2.0 /usr/libexec/glycin-loaders /usr/share/glycin-loaders /usr/share/mime /usr/bin/bash /usr/bin/sh /usr/bin/mkdir /usr/share/xkeyboard-config-2 ${LIN_FILES:-}"

sockdir=$(mktemp -d); trap 'rm -rf "$sockdir"; [ -n "$srv_pid" ] && kill $srv_pid 2>/dev/null; true' EXIT
mon=$sockdir/monitor.sock; log=$out/lin-dyn.log; rm -f "$log" "$out"/shot-*.ppm
hmp() { echo "$1" | socat - "UNIX-CONNECT:$mon" >/dev/null 2>&1; sleep 0.3; }

if [ "$mode" = test ]; then
    drive() {
        for _ in $(seq 1 900); do grep -aq "wayland window" "$log" 2>/dev/null && break; sleep 0.5; done
        sleep ${SETTLE:-25}
        hmp "screendump $out/shot-page.ppm"
        hmp "sendkey ctrl-t"
        sleep 3
        hmp "screendump $out/shot-newtab.ppm"
        hmp "quit"
    }
    drive & driver=$!
    LIN_BOOT=${LIN_BOOT:-uefi} LIN_DISK_IF=${LIN_DISK_IF:-virtio} LOOS_BOOT_OUT=$out LOOS_KVM=${LOOS_KVM:-auto} \
    QEMU_MEM=${QEMU_MEM:-6G} QEMU_EXTRA="-monitor unix:$mon,server,nowait" TIMEOUT=${TIMEOUT:-420} \
    ROOTFS_BINS="$rootfs" "$here/lin_dyn_test.sh" "@$args" > "$out/build.log" 2>&1
    kill $driver 2>/dev/null; wait $driver 2>/dev/null   # not for the web server, which never ends
else
    LIN_BOOT=${LIN_BOOT:-uefi} LIN_DISK_IF=${LIN_DISK_IF:-virtio} LOOS_BOOT_OUT=$out LOOS_KVM=${LOOS_KVM:-auto} \
    QEMU_MEM=${QEMU_MEM:-6G} QEMU_DISPLAY=${QEMU_DISPLAY:-gtk} TIMEOUT=${LOFOX_TIMEOUT:-0} \
    ROOTFS_BINS="$rootfs" "$here/lin_dyn_test.sh" "@$args" > "$out/build.log" 2>&1
    grep -aq "wayland window" "$log" 2>/dev/null && { echo "LoFox window up (log: $log)"; exit 0; }
    echo "LoFox did not open a window; see $log"; exit 1
fi

ok=1
python3 - "$out/shot-page.ppm" <<'PY' || ok=0
import sys
data = open(sys.argv[1], "rb").read()
parts = data.split(b"\n", 3)
assert parts[0].startswith(b"P6"), "not a PPM"
w, h = map(int, parts[1].split())
pix = parts[3]
n = w * h
assert len(pix) >= n * 3, "short screenshot"
green = 0
for i in range(0, n * 3, 3):
    r, g, b = pix[i], pix[i+1], pix[i+2]
    if g > 100 and g > r + 40 and g > b + 40:
        green += 1
frac = green / n
print(f"green page pixels: {frac:.1%}")
assert frac > 0.02, "local page did not paint (no green)"
PY
[ -s "$out/shot-newtab.ppm" ] && ! cmp -s "$out/shot-page.ppm" "$out/shot-newtab.ppm" || { echo "chrome did not react to Ctrl+T"; ok=0; }
grep -a "^lin: .*running," "$log" 2>/dev/null | tail -1
[ $ok = 1 ] && echo "lofox test ok (screenshots in $out)" || { echo "lofox test FAILED (see $out/build.log, $log)"; exit 1; }
