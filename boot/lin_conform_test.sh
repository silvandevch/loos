#!/usr/bin/env bash
# Runs tests/lin/conform.c, first on this machine's Linux (where every check must pass), then on LoOS in QEMU, and lists
# what LoOS does differently. An ordinary glibc program: threads, signals, files, sockets, terminals, /proc.
#   lin_conform_test.sh            every check
#   lin_conform_test.sh bench      speed instead
#   lin_conform_test.sh <name>...  some checks
set -u
here=$(cd "$(dirname "$0")" && pwd); root=$here/..
out=${LOOS_BOOT_OUT:-$root/build/lin-conform}; mkdir -p "$out"; out=$(cd "$out" && pwd)
gcc -O2 -w -o "$out/conform" "$root/tests/lin/conform.c" -lpthread -lrt -lutil || exit 1
want=${*:-all}
"$out/conform" $want > "$out/host.txt" || { grep -A0 -B1 GAP "$out/host.txt"; echo "lin conform test: this Linux fails its own checks"; exit 1; }
log=$out/lin-dyn.log
LOOS_BOOT_OUT=$out LIN_BOOT=uefi LIN_DISK_IF=virtio QEMU_SMP=${QEMU_SMP:-4} QEMU_MEM=${QEMU_MEM:-2G} TIMEOUT=${TIMEOUT:-100} \
    ROOTFS_BINS="$out/conform=/usr/bin/conform /usr/bin/bash /usr/bin/sh /usr/bin/cat /usr/lib64/libgcc_s.so.1" \
    "$here/lin_dyn_test.sh" "/usr/bin/conform,${want// /,}" > "$out/build.log" 2>&1
grep -aE "^(GAP|    |CONFORM|bench)" "$log"
grep -a "^smp: workers FAILED" "$log" && { echo "lin conform test FAILED (log: $log)"; exit 1; }
if [ "$want" = bench ] || [ "$want" = spawnbench ]; then grep -aq "^BENCH: done" "$log"; else grep -a "^CONFORM" "$log" | grep -q "$(grep ^CONFORM "$out/host.txt")"; fi \
    && echo "lin conform test ok" || { echo "lin conform test FAILED (log: $log)"; exit 1; }
