#!/usr/bin/env bash
# DHCP and an HTTP fetch over virtio-net, as a transitional (1af4:1000) and a modern (1af4:1041) device.
# The page comes from a server this script runs, so no internet is needed (10.0.2.2 is the host to QEMU's guest).
#   tests/boot/virtio_net_qemu.sh [outdir]    Env: QEMU_ACCEL, QEMU_DISPLAY (default gtk)
set -u
here=$(cd "$(dirname "$0")" && pwd); root=$here/../..
out=${1:-$root/build/virtio-net}
accel=${QEMU_ACCEL--enable-kvm -cpu host}
mkdir -p "$out/www"; rm -f "$out"/*.log
printf 'LoOS virtio-net probe page\n' > "$out/www/probe.txt"
port=$((20000 + RANDOM % 20000))
python3 -I -m http.server "$port" --bind 127.0.0.1 --directory "$out/www" >"$out/http.log" 2>&1 & server=$!
trap 'kill $server 2>/dev/null' EXIT
img=$(bash "$root/boot/bios/build.sh" "$out" --cmdline "console=ttyS0 loos.test loos.fetch=http://10.0.2.2:$port/probe.txt") || exit 1
for legacy in off on; do
    log=$out/legacy-disabled-$legacy.log
    timeout 300 qemu-system-x86_64 $accel -display "${QEMU_DISPLAY:-gtk}" -vga std -smp 2 -m 1G -serial "file:$log" \
        -drive "file=$img,format=raw,if=ide" -netdev user,id=n0 -device "virtio-net-pci,netdev=n0,romfile=,disable-legacy=$legacy" \
        -device isa-debug-exit,iobase=0xf4,iosize=0x04 -no-reboot
    grep -a "^net: virtio\|^web:" "$log"
    for want in "net: virtio-net 10.0.2.15/24, gateway 10.0.2.2" "ping gateway reply" "/probe.txt, 27 bytes"; do
        grep -qaF -- "$want" "$log" || { echo "FAIL (disable-legacy=$legacy): missing '$want'"; cat "$log"; exit 1; }
    done
done
echo "virtio-net test ok"
