#!/usr/bin/env bash
# Boots LoOS under QEMU with a synthetic Windows .sys as a boot module and
# proves the in-kernel loader: the signed module runs DriverEntry on the NT
# host, creates \Device\LoosEcho, and answers the echo IOCTL (AB -> BC).
# Also boots UNsigned, self-signed/untrusted and tampered modules and proves
# they are refused (DriverEntry never runs, no echo IOCTL).
# usage: boot/sys_test.sh [outdir]
set -u
here=$(cd "$(dirname "$0")" && pwd); root=$here/..
out=${1:-${LOOS_SYS_OUT:-$root/build/loos-sys-$$}}; mkdir -p "$out"
fixtures="$root/crates/loos-syshost/tests/fixtures"
signed="$fixtures/class_driver_signed.sys"
untrusted="$fixtures/class_driver_untrusted.sys"
unsigned="$fixtures/class_driver.sys"
for f in "$signed" "$untrusted" "$unsigned"; do
    [ -f "$f" ] || { echo "missing $f (run tools/build_driver_fixtures.sh)" >&2; exit 1; }
done
tampered="$out/class_driver_tampered.sys"
python3 - "$signed" "$tampered" <<'PY'
import sys
b = bytearray(open(sys.argv[1], "rb").read())
b[0x100] ^= 0x55
open(sys.argv[2], "wb").write(b)
PY
# Test kernels pin the public test root; production builds pin certs/loos-release-root.der.
export LOOS_ROOT_DER="$root/crates/loos-security/testdata/loos-test-root.der"

make_image() { # module extra-cmdline
    local module=$1 extra=${2:-}
    local cmdline="console=ttyS0 loos.test=1 loos.sys=sysdrv loos.systest=1 $extra"
    if [ -f "$out/mbr.bin" ] && [ -f "$out/stage2.bin" ] && [ -f "$out/kernel.elf" ]; then
        python3 "$root/boot/tools/mkbios.py" "$out/bios.img" "$out/mbr.bin" "$out/stage2.bin" "$out/kernel.elf" \
            --module sysdrv="$module" --cmdline "$cmdline" >/dev/null || return 1
        echo "$out/bios.img"
    else
        bash "$here/bios/build.sh" "$out" --module sysdrv="$module" --cmdline "$cmdline"
    fi
}

boot() { # label module log pattern [extra cmdline]
    local label=$1 module=$2 log=$3 pattern=$4 extra=${5:-}
    local img
    img=$(make_image "$module" "$extra") || return 2
    qemu-system-x86_64 ${QEMU_ACCEL-$(LOOS_KVM=${LOOS_KVM:-auto} "$root/scripts/qemu-accel.sh" args)} -display none -vga std -smp 1 -m ${QEMU_MEM:-2G} \
        -serial "file:$log" -drive "file=$img,format=raw,if=ide" -object rng-random,id=rng0,filename=/dev/urandom -device virtio-rng-pci,rng=rng0 -no-reboot &
    local q=$!
    for _ in $(seq 1 "${SYS_WAIT:-240}"); do
        grep -qE "$pattern" "$log" 2>/dev/null && break
        kill -0 $q 2>/dev/null || break
        sleep 1
    done
    kill $q 2>/dev/null; wait $q 2>/dev/null
}

fail=0
log=$out/sys.log
: > "$log"
boot positive "$signed" "$log" "sys: echo IOCTL ok"
grep -E "^sys:" "$log" || true
if grep -q "sys: echo IOCTL ok" "$log"; then
    echo "PASS: signed in-kernel .sys loaded and answered IOCTL"
else
    echo "FAIL: signed .sys did not load"; fail=1
fi

for case in "unsigned:$unsigned:sys" "untrusted:$untrusted:sys" "tampered:$tampered:sys"; do
    name=${case%%:*}; rest=${case#*:}; module=${rest%%:*}
    log=$out/sys-$name.log
    : > "$log"
    boot "$name" "$module" "$log" "sys: DriverEntry -> .* FAILED"
    grep -E "^sys:" "$log" || true
    if grep -qE "sys: DriverEntry -> .* FAILED" "$log" && ! grep -q "sys: echo IOCTL ok" "$log"; then
        echo "PASS: $name .sys refused"
    else
        echo "FAIL: $name .sys was not refused"; fail=1
    fi
done

log=$out/sys-allowed.log
: > "$log"
# Boot-menu item 3 enables test signing for this boot only; the unsigned module then loads.
boot allowed "$unsigned" "$log" "sys: echo IOCTL ok" "bootmenu bootmenu.auto=3"
grep -E "^(sys|bootmenu|drivers):" "$log" || true
if grep -q "sys: echo IOCTL ok" "$log" && grep -q "UNSIGNED DRIVERS ALLOWED" "$log"; then
    echo "PASS: bootmenu test signing allowed the unsigned .sys for this boot"
else
    echo "FAIL: bootmenu test signing did not allow the unsigned .sys"; fail=1
fi

if [ $fail = 0 ]; then echo "PASS: in-kernel .sys signature enforcement (signed loads; unsigned/untrusted/tampered refused; bootmenu override works)"; exit 0; fi
echo "FAIL: see $out"
exit 1
