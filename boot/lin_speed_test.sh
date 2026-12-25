#!/usr/bin/env bash
# How long everyday work takes on LoOS and on this machine's Linux, with the same programs and four processors each: a table
# with the ratio. Nothing else should be running. LoOS is in a virtual machine, which itself costs something.
#   lin_speed_test.sh          everyday work (tests/lin/sweep/speed.sh)
#   lin_speed_test.sh bench    single operations (tests/lin/conform.c)
set -u
here=$(cd "$(dirname "$0")" && pwd); root=$here/..
out=${LOOS_BOOT_OUT:-$root/build/lin-speed}; mkdir -p "$out"; out=$(cd "$out" && pwd); log=$out/lin-dyn.log
export LOOS_BOOT_OUT=$out LIN_BOOT=uefi LIN_DISK_IF=virtio QEMU_SMP=4
if [ "${1:-}" = bench ]; then
    gcc -O2 -w -o "$out/conform" "$root/tests/lin/conform.c" -lpthread -lrt -lutil || exit 1
    QEMU_MEM=4G TIMEOUT=100 ROOTFS_BINS="$out/conform=/usr/bin/conform /usr/bin/bash /usr/lib64/libgcc_s.so.1" "$here/lin_dyn_test.sh" "/usr/bin/conform,bench" > "$out/build.log" 2>&1
    taskset -c 0-3 "$out/conform" bench > "$out/host.txt"; word=bench
else
    tar=${LIN_ROOTFS:-$out/root.tar}; [ -n "${LIN_ROOTFS:-}" ] || python3 "$root/tests/lin/sweep/root.py" "$tar" node ffplay || exit 1
    QEMU_MEM=8G TIMEOUT=200 LIN_ROOTFS=$tar "$here/lin_dyn_test.sh" /home/sweep/speed.sh > "$out/build.log" 2>&1
    taskset -c 0-3 "$root/tests/lin/sweep/speed.sh" > "$out/host.txt" 2>&1; word=speed
fi
python3 - "$out/host.txt" "$log" "$word" <<'P'
import re, sys
def read(f):
    r = {}
    for l in open(f, errors="replace"):
        m = re.match(sys.argv[3] + r"\s+(\S+)\s+([\d.]+)\s*(\S*)", l)
        if m: r[m[1]] = (float(m[2]), m[3])
    return r
a, b = read(sys.argv[1]), read(sys.argv[2])
print(f"{'':16} {'Linux':>12} {'LoOS':>12}   LoOS takes")
for k, (v, u) in a.items():
    if k in b and v and b[k][0]:
        w = b[k][0]; r = v / w if "/s" in u else w / v
        print(f"{k:16} {v:12.2f} {w:12.2f} {u:8} {r:.2f}x the time")
    else: print(f"{k:16} {v:12.2f} {'-':>12}")
sys.exit(not b)
P
