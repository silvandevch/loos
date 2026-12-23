#!/usr/bin/env bash
# Boots LoOS under QEMU with a synthetic Windows .sys as a boot module and
# proves in-kernel loading: DriverEntry runs on the NT host, creates
# \Device\LoosEcho, and answers the echo IOCTL (AB -> BC) on the serial log.
# usage: boot/sys_test.sh [outdir]
set -u
here=$(cd "$(dirname "$0")" && pwd); root=$here/..
out=${1:-${LOOS_SYS_OUT:-$root/build/loos-sys-$$}}; mkdir -p "$out"
sysfile=$out/loos.sys
fixture="$root/crates/loos-syshost/tests/fixtures/class_driver_signed.sys"
[ -f "$fixture" ] || { echo "missing $fixture (run tools/build_driver_fixtures.sh)" >&2; exit 1; }
cp "$fixture" "$sysfile" || exit 1
# Test kernels pin the public test root; production builds pin certs/loos-release-root.der.
export LOOS_ROOT_DER="$root/crates/loos-security/testdata/loos-test-root.der"
img=$("$here/bios/build.sh" "$out" --module sysdrv="$sysfile" --cmdline "console=ttyS0 loos.test=1 loos.sys=sysdrv loos.systest=1") || exit 1
log=$out/sys.log
qemu-system-x86_64 ${QEMU_ACCEL-$(LOOS_KVM=${LOOS_KVM:-auto} "$root/scripts/qemu-accel.sh" args)} -display none -vga std -smp 1 -m ${QEMU_MEM:-2G} \
    -serial "file:$log" -drive "file=$img,format=raw,if=ide" -object rng-random,id=rng0,filename=/dev/urandom -device virtio-rng-pci,rng=rng0 -no-reboot &
q=$!
ok=0
for _ in $(seq 1 "${SYS_WAIT:-240}"); do
    grep -q "sys: echo IOCTL" "$log" 2>/dev/null && { ok=1; break; }
    grep -q "sys:.*FAILED\|sys: module.*not found" "$log" 2>/dev/null && break
    kill -0 $q 2>/dev/null || break
    sleep 1
done
kill $q 2>/dev/null; wait $q 2>/dev/null
grep -E "^sys:" "$log" || true
if [ $ok = 1 ] && grep -q "sys: echo IOCTL ok" "$log"; then
    echo "PASS: in-kernel .sys loaded and answered IOCTL"
    exit 0
fi
echo "FAIL: see $log"
exit 1
