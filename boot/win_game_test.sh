#!/usr/bin/env bash
# How well Windows games run: boots LoOS with Wine and plays tests/win/gamebench.c (Direct3D 11 and 9, vsync and free, sound,
# worker threads) on the desktop, then prints its frame times and whether the sound that reached the card was whole.
#   win_game_test.sh [d3d11,d3d9]     MIN_FPS=n fails below n frames a second with vsync     SEC=n seconds per phase
#   DRAWS=n draw calls a frame    SIZE="1280 720"    LOOS_GPU=vulkan (default) | 0: drawn by the processor
#   WINE_ENV="NAME=value ..." more environment    STRACE=... as in lin_app_test.sh
set -u
here=$(cd "$(dirname "$0")" && pwd); root=$here/..
apis=${1:-d3d11,d3d9}; export LOOS_GPU=${LOOS_GPU:-vulkan}
out=${LOOS_BOOT_OUT:-${LOOS_BUILD:-$HOME/.cache/loos-build}/win-game}; mkdir -p "$out"; out=$(cd "$out" && pwd)
exe=$out/gamebench.exe; src=$root/tests/win/gamebench.c
[ "$exe" -nt "$src" ] || x86_64-w64-mingw32-gcc -O2 -mwindows -o "$exe" "$src" -ld3d11 -ld3d9 -ld3dcompiler_47 -ldxguid -lwinmm || exit 1
wine=$("$root/tools/wine-runtime.sh" "$root/out/wine" | tr '\n' ' ') || exit 1
# The command is one line for sh: every interface in turn.
{   echo '#!/bin/sh'
    echo 'cd /home/.wine/drive_c'
    echo "export WINEPREFIX=/home/.wine HOME=/home USER=user WINEDLLOVERRIDES=mscoree,mshtml= WINEDEBUG=${WINEDEBUG:-err+all,fixme-all} ${WINE_ENV:-}"
    for a in ${apis//,/ }; do echo "/usr/bin/wine64 gamebench.exe $a ${SEC:-6} ${DRAWS:-2000} ${SIZE:-1280 720}"; done
    echo 'echo bench all done'
} > "$out/run.sh"; chmod +x "$out/run.sh"
{ [ -z "${STRACE:-}" ] || echo "strace${STRACE:+:$STRACE}"; echo /home/run.sh; } > "$out/app.args"
sockdir=$(mktemp -d); trap 'rm -rf "$sockdir"' EXIT   # the data drive cannot hold Unix sockets
mon=$sockdir/monitor.sock; log=$out/lin-dyn.log; rm -f "$log" "$out"/sound.wav "$out"/shot.png
hmp() { echo "$1" | socat - "UNIX-CONNECT:$mon" >/dev/null 2>&1; }
drive() {
    until grep -aq "bench d3d.* ready" "$log" 2>/dev/null; do sleep 0.5; grep -aq "^lin: program finished\|panic" "$log" 2>/dev/null && return; done
    sleep 4
    if [ "$LOOS_GPU" != 0 ]; then "$here/tools/gpu_shot.sh" "$mon" "$log" "$out/shot.png"; else hmp "screendump $out/shot.ppm"; fi
    until grep -aq "bench all done\|^lin: program finished\|panic" "$log"; do sleep 0.5; done
    sleep 1; hmp quit
}
drive & driver=$!
common="/etc/fonts /usr/share/fonts/adwaita-sans-fonts /usr/share/xkeyboard-config-2 /usr/bin/bash /usr/bin/sh"
[ "$LOOS_GPU" = 0 ] && gpu= || gpu=$LOOS_GPU
LIN_BOOT=uefi LIN_DISK_IF=virtio LOOS_BOOT_OUT=$out LOOS_CMDLINE="${gpu:+loos.gpushot} ${CMDLINE:-}" QEMU_SMP=${QEMU_SMP:-4} QEMU_MEM=${QEMU_MEM:-10G} TIMEOUT=${TIMEOUT:-120} \
QEMU_EXTRA="-monitor unix:$mon,server,nowait -audiodev wav,id=snd0,path=$out/sound.wav -device intel-hda -device hda-output,audiodev=snd0 ${QEMU_EXTRA:-}" \
LIN_MESA=$gpu ROOTFS_BINS="$out/app.args=/app.args $out/run.sh=/home/run.sh $exe=/home/.wine/drive_c/gamebench.exe $common $wine" "$here/lin_dyn_test.sh" "@/app.args" > "$out/build.log" 2>&1
kill $driver 2>/dev/null; wait $driver 2>/dev/null
grep -a "bench \|presents" "$log" | tr -d '\r' | grep -av "bench all"
python3 - "$log" "$out/sound.wav" "${MIN_FPS:-0}" "$apis" <<'P'
import re, struct, sys
log = open(sys.argv[1], errors="replace").read()
fps = {m[0]: float(m[1]) for m in re.findall(r"bench (d3d\d+) vsync fps ([\d.]+)", log)}
ok = all(fps.get(a, -1) >= float(sys.argv[3]) for a in sys.argv[4].split(","))
# The tone at the card: how long it plays, and in how many pieces.
try: raw = open(sys.argv[2], "rb").read()[44:]
except OSError: raw = b""
s = [v[0] for v in struct.iter_unpack("<hh", raw[: len(raw) // 4 * 4])]
loud = [max(map(abs, s[i:i + 240]), default=0) > 50 for i in range(0, len(s), 240)]
runs = sum(b and not a for a, b in zip([False] + loud, loud))
print("sound at the card: %.2f s in %d pieces" % (sum(loud) * 240 / 44100, runs))
print("win game test", "ok" if ok else "FAILED"); sys.exit(not ok)
P
