#!/usr/bin/env bash
# Starts many real programs of this machine on LoOS, one after the other in one boot, and says what became of each: a
# window, a crash, system calls that are missing. The table of programs is tests/lin/sweep/apps.txt.
#   lin_sweep_test.sh [name...]     without names: all of the table
#   LOOS_GPU=1|vulkan  with the host's GPU     SECS=n  seconds for each (12)     BUS=1  with a D-Bus session
# Screenshots: shot-<name>.png in the output folder.
set -u
here=$(cd "$(dirname "$0")" && pwd); root=$here/..; sweep=$root/tests/lin/sweep
out=${LOOS_BOOT_OUT:-$root/build/sweep/run}; mkdir -p "$out"; out=$(cd "$out" && pwd)
[ $# -gt 0 ] || set -- $(grep -v '^#' "$sweep/apps.txt" | cut -d'|' -f1)
tar=${LIN_ROOTFS:-$out/root.tar}; [ -n "${LIN_ROOTFS:-}" ] || python3 "$sweep/root.py" "$tar" "$@" || exit 1
sockdir=$(mktemp -d); trap 'rm -rf "$sockdir"' EXIT   # the data drive cannot hold Unix sockets
mon=$sockdir/monitor.sock; log=$out/lin-dyn.log; rm -f "$log" "$out"/shot-*
# Which programs: in a file, for the kernel's command line has little room.
t=$(mktemp -d); mkdir -p "$t/home/sweep"; printf '%s\n' "$@" > "$t/home/sweep/list"; cp "$sweep"/* "$t/home/sweep/" 2>/dev/null
tar --format=ustar --owner=0 --group=0 -C "$t" -rf "$tar" home/sweep/ 2>/dev/null; rm -rf "$t"
drive() {
    local n= seen=
    until grep -aq "^SWEEP over\|^lin: program finished" "$log" 2>/dev/null; do
        n=$(grep -a "^SWEEP .* shot" "$log" 2>/dev/null | tail -1 | cut -d' ' -f2)
        if [ -n "$n" ] && [ "$n" != "$seen" ]; then
            seen=$n
            if [ -n "${LOOS_GPU:-}" ]; then "$here/tools/gpu_shot.sh" "$mon" "$log" "$out/shot-$n.png" >/dev/null 2>&1
            else echo "screendump $out/shot-$n.ppm" | socat - "UNIX-CONNECT:$mon" >/dev/null 2>&1; fi
        fi
        sleep 0.2
    done
    sleep 1; echo quit | socat - "UNIX-CONNECT:$mon" >/dev/null 2>&1
}
drive & driver=$!
LIN_BOOT=uefi LIN_DISK_IF=virtio LOOS_BOOT_OUT=$out LIN_ROOTFS=$tar QEMU_SMP=${QEMU_SMP:-4} QEMU_MEM=${QEMU_MEM:-10G} TIMEOUT=${TIMEOUT:-$((90 + $# * (${SECS:-12} + 4)))} \
LOOS_CMDLINE="${LOOS_GPU:+loos.gpushot }${LOOS_CMDLINE:-}" QEMU_EXTRA="-monitor unix:$mon,server,nowait ${QEMU_EXTRA:-}" \
    "$here/lin_dyn_test.sh" "SECS=${SECS:-12},BUS=${BUS:-},LINES_=${LINES_:-12},/home/sweep/run.sh" > "$out/build.log" 2>&1
kill $driver 2>/dev/null; wait $driver 2>/dev/null
python3 - "$log" "$@" <<'P'
import re, sys
L = open(sys.argv[1], errors="replace").read().split("\n"); bad = 0
for n in sys.argv[2:]:
    try: a = next(i for i, l in enumerate(L) if l.startswith(f"SWEEP {n} begin"))
    except StopIteration: print(f"GAP  {n}: never started"); bad += 1; continue
    b = next((i for i, l in enumerate(L[a:], a) if l.startswith(f"SWEEP {n} end")), len(L)); P = L[a:b + 1]
    win = [re.search(r'window "(.*?)" (\d+x\d+).*after (\d+) ms', l) for l in P if l.startswith("lin: wayland window")]
    end = P[-1].split(" end ")[-1] if " end " in P[-1] else "LoOS stopped"
    faults = [l[5:150] for l in P if re.search(r"faulted: vector|panic|seccomp: .*ended|out of memory|deadlock", l)]
    says = [l.split(" | ", 1)[1] for l in P if l.startswith(f"SWEEP {n} | ")]
    ok = (win and end == "running" or not win and end == "exit 0") and not faults
    bad += not ok
    print(("ok   " if ok else "GAP  ") + f"{n}: {end}" + (f', "{win[0][1]}" {win[0][2]} after {win[0][3]} ms' if win and win[0] else ", no window"))
    if not ok:
        for l in faults[:3] + says[-9:]: print("       " + l[:190])
print(f"SWEEP: {len(sys.argv[2:]) - bad} of {len(sys.argv[2:])} ok")
sys.exit(bad != 0)
P
