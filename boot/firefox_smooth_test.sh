#!/usr/bin/env bash
# How smoothly Firefox runs: opens tests/lin/smooth/index.html in LoOS on a full HD screen, which scrolls, animates and
# plays a video, and prints frames per second, frame times (ms) and input delay of every phase.
#   firefox_smooth_test.sh [phase,phase...]     idle scroll jump wheel keys css canvas video (default: all)
#   MIN_FPS=n  fails below n frames per second in any phase     SEC=n  seconds per phase
#   LIN_PREFS="name=value;..."  preferences for this run     LOOS_GPU=1  draws with the host GPU
set -u
here=$(cd "$(dirname "$0")" && pwd); root=$here/..
out=${LOOS_BOOT_OUT:-${LOOS_BUILD:-$HOME/.cache/loos-build}/smooth}; mkdir -p "$out/www"; out=$(cd "$out" && pwd)
port=${PORT:-8942}
cp "$root/tests/lin/smooth/index.html" "$out/www/"
[ -s "$out/www/video.webm" ] || ffmpeg -v error -y -f lavfi -i testsrc2=size=1280x720:rate=60 -t 8 -c:v libvpx-vp9 -deadline realtime -cpu-used 8 -b:v 3M "$out/www/video.webm" || rm -f "$out/www/video.webm"
export LIN_PREFS="browser.shell.checkDefaultBrowser=false;browser.aboutwelcome.enabled=false;datareporting.policy.dataSubmissionEnabled=false;datareporting.policy.firstRunURL=\"\";browser.startup.homepage_override.mstone=\"ignore\";privacy.reduceTimerPrecision=false;${LIN_PREFS:-}"
sockdir=$(mktemp -d); srv=; trap 'kill $srv 2>/dev/null; rm -rf "$sockdir"' EXIT   # the data drive cannot hold Unix sockets
mon=$sockdir/monitor.sock; log=$out/lin-dyn.log; res=$out/result.txt; rm -f "$log" "$res" "$out"/shot-*.{ppm,png}
python3 "$root/tests/lin/smooth/serve.py" "$port" "$out/www" "$mon" "$res" & srv=$!
hmp() { echo "$1" | socat - "UNIX-CONNECT:$mon" >/dev/null 2>&1; }
drive() {
    until grep -aq "wayland window" "$log" 2>/dev/null; do sleep 0.5; done
    until grep -q "^hello" "$res" 2>/dev/null; do sleep 0.3; done
    until grep -q "^done" "$res"; do
        # the pointer goes over the page before the phases that need it
        [ -n "${SHOTS:-}" ] && { n=$((${n:-0} + 1)); if [ -n "${LOOS_GPU:-}" ]; then "$here/tools/gpu_shot.sh" "$mon" "$log" "$out/shot-$n.png"; else hmp "screendump $out/shot-$n.ppm"; fi; }
        sleep 1
    done
    hmp "screendump $out/shot-end.ppm"; hmp quit
}
drive & driver=$!
phases=${1:+&run=$1}
QEMU_NIC=${QEMU_NIC:-virtio-net-pci} LIN_MESA=${LOOS_GPU:-} LOOS_CMDLINE=${SHOTS:+loos.gpushot} LOOS_BOOT_OUT=$out QEMU_SMP=${QEMU_SMP:-4} QEMU_MEM=${QEMU_MEM:-6G} QEMU_EXTRA="-monitor unix:$mon,server,nowait ${QEMU_EXTRA:-}" TIMEOUT=${TIMEOUT:-240} \
    "$here/lin_firefox_test.sh" "http://10.0.2.2:$port/index.html?sec=${SEC:-6}$phases" > "$out/build.log" 2>&1
kill $driver 2>/dev/null; wait $driver 2>/dev/null
python3 - "$res" "${MIN_FPS:-0}" <<'P'
import json, sys
rows = [json.loads(l[7:]) for l in open(sys.argv[1]) if l.startswith("report ")]; done = any(l.startswith("done") for l in open(sys.argv[1]))
print(next((l.strip() for l in open(sys.argv[1]) if l.startswith("hello")), "the page never loaded"))
for r in rows: print("%-7s" % r.pop("name"), " ".join(f"{k} {v}" for k, v in r.items()))
bad = [r for r in rows if r.get("fps", 0) < float(sys.argv[2])]
print("firefox smooth test", "ok" if done and rows and not bad else "FAILED"); sys.exit(not (done and rows and not bad))
P
