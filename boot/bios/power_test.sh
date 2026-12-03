#!/usr/bin/env bash
# Start's Restart and Shut down (BIOS live boot): loos.power=off must turn the machine off through ACPI (QEMU exits 0,
# not through the test exit port), loos.power=restart must reset it (QEMU exits on reset because of -no-reboot).
# Env: QEMU_ACCEL="-enable-kvm -cpu host" to run under KVM.
set -u
here=$(cd "$(dirname "$0")" && pwd); root=$here/../..
out=${1:-$root/out/boot}
accel=${QEMU_ACCEL:-}
work=$(mktemp -d "${TMPDIR:-/tmp}/loos-power.XXXXXX"); trap 'rm -rf "$work"' EXIT
for what in off restart; do
    img=$("$here/build.sh" "$out" --cmdline "console=ttyS0 loos.test=1 loos.power=$what") || exit 1
    log=$work/$what.log
    timeout 120 qemu-system-x86_64 $accel -vga std -smp 2 -m 256M -serial "file:$log" -drive "file=$img,format=raw,if=ide" \
        -device isa-debug-exit,iobase=0xf4,iosize=0x04 -no-reboot
    rc=$?
    want=$([ $what = off ] && echo "power: shutting down" || echo "power: restarting")
    grep -qF "$want" "$log" || { echo "$what: missing '$want'"; cat "$log"; exit 1; }
    grep -q "ACPI shutdown failed\|stage 0 done" "$log" && { echo "$what: the machine kept running"; cat "$log"; exit 1; }
    [ $rc -eq 0 ] || { echo "$what: qemu exit $rc"; cat "$log"; exit 1; }
done
echo "power ok"
