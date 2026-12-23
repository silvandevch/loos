#!/usr/bin/env bash
# Boots LoOS under QEMU with a synthetic Linux .ko as a boot module and
# proves the in-kernel loader: the signed module runs init_module on the Linux
# kernel host, registers the misc device, and answers the echo IOCTL (AB -> BC).
# Also boots UNsigned, self-signed/untrusted and tampered modules and proves
# they are refused (init_module never runs, no echo IOCTL).
# usage: boot/ko_test.sh [outdir]
set -u
here=$(cd "$(dirname "$0")" && pwd); root=$here/..
out=${1:-${LOOS_KO_OUT:-$root/build/loos-ko-$$}}; mkdir -p "$out"
fixtures="$root/crates/loos-kmod/tests/fixtures"
signed="$fixtures/loos_test_signed.ko"
untrusted="$fixtures/loos_test_untrusted.ko"
unsigned="$fixtures/loos_test.ko"
for f in "$signed" "$untrusted" "$unsigned"; do
    [ -f "$f" ] || { echo "missing $f (run tools/build_driver_fixtures.sh)" >&2; exit 1; }
done
tampered="$out/loos_test_tampered.ko"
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
    local cmdline="console=ttyS0 loos.test=1 loos.ko=kokdrv loos.kotest=1 $extra"
    if [ -f "$out/mbr.bin" ] && [ -f "$out/stage2.bin" ] && [ -f "$out/kernel.elf" ]; then
        python3 "$root/boot/tools/mkbios.py" "$out/bios.img" "$out/mbr.bin" "$out/stage2.bin" "$out/kernel.elf" \
            --module kokdrv="$module" --cmdline "$cmdline" >/dev/null || return 1
        echo "$out/bios.img"
    else
        bash "$here/bios/build.sh" "$out" --module kokdrv="$module" --cmdline "$cmdline"
    fi
}

boot() { # label module log pattern [extra cmdline]
    local label=$1 module=$2 log=$3 pattern=$4 extra=${5:-}
    local img
    img=$(make_image "$module" "$extra") || return 2
    qemu-system-x86_64 ${QEMU_ACCEL-$(LOOS_KVM=${LOOS_KVM:-auto} "$root/scripts/qemu-accel.sh" args)} -display none -vga std -smp 1 -m ${QEMU_MEM:-2G} \
        -serial "file:$log" -drive "file=$img,format=raw,if=ide" -object rng-random,id=rng0,filename=/dev/urandom -device virtio-rng-pci,rng=rng0 -no-reboot &
    local q=$!
    for _ in $(seq 1 "${KO_WAIT:-240}"); do
        grep -qE "$pattern" "$log" 2>/dev/null && break
        kill -0 $q 2>/dev/null || break
        sleep 1
    done
    kill $q 2>/dev/null; wait $q 2>/dev/null
}

fail=0
log=$out/ko.log
: > "$log"
boot positive "$signed" "$log" "ko: echo IOCTL ok"
grep -E "^ko:" "$log" || true
if grep -q "ko: echo IOCTL ok" "$log"; then
    echo "PASS: signed in-kernel .ko loaded and answered IOCTL"
else
    echo "FAIL: signed .ko did not load"; fail=1
fi

for case in "unsigned:$unsigned" "untrusted:$untrusted" "tampered:$tampered"; do
    name=${case%%:*}; module=${case#*:}
    log=$out/ko-$name.log
    : > "$log"
    boot "$name" "$module" "$log" "ko: init_module -> .* FAILED"
    grep -E "^ko:" "$log" || true
    if grep -qE "ko: init_module -> .* FAILED" "$log" && ! grep -q "ko: echo IOCTL ok" "$log"; then
        echo "PASS: $name .ko refused"
    else
        echo "FAIL: $name .ko was not refused"; fail=1
    fi
done

log=$out/ko-allowed.log
: > "$log"
# Boot-menu item 3 enables test signing for this boot only; the unsigned module then loads.
boot allowed "$unsigned" "$log" "ko: echo IOCTL ok" "bootmenu bootmenu.auto=3"
grep -E "^(ko|bootmenu|drivers):" "$log" || true
if grep -q "ko: echo IOCTL ok" "$log" && grep -q "UNSIGNED DRIVERS ALLOWED" "$log"; then
    echo "PASS: bootmenu test signing allowed the unsigned .ko for this boot"
else
    echo "FAIL: bootmenu test signing did not allow the unsigned .ko"; fail=1
fi

if [ $fail = 0 ]; then echo "PASS: in-kernel .ko signature enforcement (signed loads; unsigned/untrusted/tampered refused; bootmenu override works)"; exit 0; fi
echo "FAIL: see $out"
exit 1
