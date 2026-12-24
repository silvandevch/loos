#!/usr/bin/env bash
# A 32-bit Windows program (tests/win/cube32.rs) draws in 3D on LoOS, through Wine: Direct3D 11, OpenGL, Direct3D 9.
# Prints who draws, the frames per second of each, and leaves a screenshot of each in the output folder.
#   LOOS_GPU=vulkan  with the host's GPU     ARGS="d3d9 20 free"  other arguments for the program     MIN_FPS=n  (default 10)
set -u
here=$(cd "$(dirname "$0")" && pwd); root=$here/..
out=${LOOS_BOOT_OUT:-${LOOS_BUILD:-$HOME/.cache/loos-build}/win32-3d}; mkdir -p "$out"; out=$(cd "$out" && pwd)
exe=$("$root/tools/cube32.sh" "$out/exe") || exit 1
wine=$("$root/tools/wine-runtime.sh" "$root/out/wine" | tr '\n' ' ') || exit 1
args=$out/app.args; log=$out/lin-dyn.log; rm -f "$log" "$out"/shot-*
printf '%s\n' WINEPREFIX=/home/.wine HOME=/home USER=user WINEDLLOVERRIDES=mscoree,mshtml= "WINEDEBUG=${WINEDEBUG:-err+all,fixme-all}" DXVK_LOG_LEVEL=info ${LIN_ENV:-} \
    /usr/bin/wine64 /home/.wine/drive_c/cube32.exe ${ARGS:-all 12} > "$args.new"
cmp -s "$args.new" "$args" && rm -f "$args.new" || mv "$args.new" "$args"
sockdir=$(mktemp -d); trap 'rm -rf "$sockdir"' EXIT   # the data drive cannot hold Unix sockets
mon=$sockdir/monitor.sock
said() { grep -a "cube32: ${1:-}" "$log" 2>/dev/null | sed 's/^.*cube32: //; s/\r//'; }   # Wine puts terminal codes before it
drive() {
    local seen= api
    until [ -n "$(said "\(done\|FAILED\)")" ]; do
        api=$(said ".* fps" | tail -1 | cut -d' ' -f1)
        if [ -n "$api" ] && [[ $seen != *$api* ]]; then
            seen+=" $api"
            if [ -n "${LOOS_GPU:-}" ]; then "$here/tools/gpu_shot.sh" "$mon" "$log" "$out/shot-$api.png"
            else echo "screendump $out/shot-$api.ppm" | socat - "UNIX-CONNECT:$mon" >/dev/null 2>&1; fi
        fi
        sleep 0.5
    done
    sleep 1; echo quit | socat - "UNIX-CONNECT:$mon" >/dev/null 2>&1
}
drive & driver=$!
LIN_BOOT=uefi LIN_DISK_IF=virtio LOOS_BOOT_OUT=$out LOOS_KVM=${LOOS_KVM:-auto} QEMU_SMP=${QEMU_SMP:-4} QEMU_MEM=${QEMU_MEM:-12G} \
LOOS_CMDLINE=${LOOS_GPU:+loos.gpushot} LIN_MESA=${LOOS_GPU:-} QEMU_EXTRA="-monitor unix:$mon,server,nowait" TIMEOUT=${TIMEOUT:-120} \
ROOTFS_BINS="$args $exe=/home/.wine/drive_c/cube32.exe /etc/fonts /usr/share/fonts/adwaita-sans-fonts /usr/share/xkeyboard-config-2 /usr/bin/bash /usr/bin/sh $wine" \
    "$here/lin_dyn_test.sh" "@$args" > "$out/build.log" 2>&1
kill $driver 2>/dev/null; wait $driver 2>/dev/null
said
slow=$(said ".* fps" | awk -v min="${MIN_FPS:-10}" '$2 > best[$1] {best[$1] = $2} END {for (a in best) if (best[a] < min) print a}')
if [ -n "$(said done)" ] && [ -z "$slow" ]; then echo "win32 3d test ok"; else echo "win32 3d test FAILED ${slow:+(slow: $slow) }(log: $log)"; exit 1; fi
