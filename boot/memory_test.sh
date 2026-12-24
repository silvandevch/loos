#!/usr/bin/env bash
# What LoOS does when memory runs out, in a 1 GiB machine with the desktop: a program that takes all of it is ended (only
# that one), memory comes back, and the desktop goes on; memory nobody touches is compressed, and is right afterwards.
set -u
here=$(cd "$(dirname "$0")" && pwd); root=$here/..
out=${LOOS_BOOT_OUT:-$root/build/memory}; mkdir -p "$out"; out=$(cd "$out" && pwd)
gcc -O2 -o "$out/memhog" "$root/tests/lin/memhog.c" || exit 1
"$root/tools/lin-rootfs.sh" "$out/rootfs.tar" "$out/memhog=/usr/bin/memhog" /usr/bin/bash > /dev/null || exit 1
img=$("$here/uefi/build.sh" "$out" --module initrd="$out/rootfs.tar" --cmdline "console=ttyS0" 2>"$out/build.log") || { tail -5 "$out/build.log"; exit 1; }
sockdir=$(mktemp -d /tmp/loos-memory.XXXXXX); trap 'rm -rf "$sockdir"' EXIT
log=$out/serial.log; rm -f "$log"
timeout ${TIMEOUT:-120} qemu-system-x86_64 $("$root/scripts/qemu-accel.sh" args) -display ${QEMU_DISPLAY:-gtk} -vga std -smp ${QEMU_SMP:-4} -m ${QEMU_MEM:-1G} \
    -nic none -bios "${OVMF_CODE:-/usr/share/edk2/ovmf/OVMF_CODE.fd}" -drive "file=$img,format=raw,if=virtio" -no-reboot \
    -chardev "socket,id=ser,path=$sockdir/serial,server=on,wait=off,logfile=$log" -serial chardev:ser -monitor "unix:$sockdir/monitor,server,nowait" & qemu=$!
mkfifo "$sockdir/typed"; exec 3<>"$sockdir/typed"
(until [ -S "$sockdir/serial" ]; do sleep 0.1; done; socat - "UNIX-CONNECT:$sockdir/serial" < "$sockdir/typed" >/dev/null 2>&1) & serial=$!
say() { printf '%s\r' "$1" >&3; }
until_log() { for _ in $(seq 1 "${2:-60}"); do grep -aq "$1" "$log" 2>/dev/null && return 0; kill -0 $qemu 2>/dev/null || return 1; sleep 0.25; done; return 1; }
bad=0; check() { if [ "$1" = 0 ]; then echo "ok   $2"; else echo "FAIL $2"; bad=1; fi; }
until_log "desktop: running" 160; check $? "the desktop is up"
say "loos run linux /usr/bin/memhog small"; until_log "SMALL: 2" 40; check $? "a small program runs"
say "loos threads"; sleep 0.5
say "loos run linux /usr/bin/memhog fill"; until_log "memory: full .* ending memhog" 160; check $? "the program that takes all memory is ended"
until_log "compat: program ended, status 9" 20; check $? "it is gone"
say "loos threads"; sleep 1
longest=$(grep -a "main loop:" "$log" | tail -1 | sed 's/.*longest \([0-9]*\) us.*/\1/'); echo "     longest desktop step meanwhile: ${longest:-?} us"
[ "${longest:-999999}" -lt 250000 ]; check $? "the desktop went on"
n=$(grep -a -c "SMALL:" "$log"); sleep 3; [ "$(grep -a -c "SMALL:" "$log")" -gt "$n" ]; check $? "the small program still runs"
[ "$(grep -ac "memory: full" "$log")" = 1 ]; check $? "nothing else was ended"
free=$(grep -ao "[0-9]* MiB of [0-9]* free" "$log" | tail -1 | sed 's/.* of \([0-9]*\) free/\1/'); total=${free:-800}
say "loos run linux /usr/bin/memhog cold $((total * 78 / 100)) 14"; until_log "COLD: .* written" 80; check $? "a program fills most of the memory"
until_log "memory: compressed" 60; check $? "what it does not touch is compressed"
until_log "COLD: 0 bytes are wrong" 120; check $? "and every byte is right afterwards"
grep -aq "Rust panic\|STOP 0x\|faulted" "$log"; check $((! $?)) "no crash"
grep -a "^memory:" "$log"
exec 3>&-; kill $qemu $serial 2>/dev/null; wait 2>/dev/null
[ $bad = 0 ] && echo "memory test ok" || { echo "memory test FAILED (log: $log)"; exit 1; }
