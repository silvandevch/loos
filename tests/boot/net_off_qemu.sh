#!/usr/bin/env bash
# The hard network switch (net.hard_off) from boot onward, proved on the wire: install unattended (which leaves the
# switch on), boot the installed disk with a QEMU packet capture and expect not one frame, even with a fetch asked for.
# Then override it in the settings slot and expect frames, which shows the capture and the NIC do work.
#   tests/boot/net_off_qemu.sh [outdir]    Env: NIC=e1000|virtio-net-pci, QEMU_ACCEL, QEMU_DISPLAY (default gtk)
set -u
here=$(cd "$(dirname "$0")" && pwd); root=$here/../..
out=${1:-$root/build/net-off}; nic=${NIC:-e1000}
accel=${QEMU_ACCEL--enable-kvm -cpu host}
mkdir -p "$out"; rm -f "$out"/*.log "$out"/*.pcap
img=$(bash "$root/boot/bios/build.sh" "$out" --cmdline "installer installer.auto=1 installer.user=tester installer.pass=correct-horse9 login.test=tester:correct-horse9 loos.test") || exit 1
disk=$out/target.img; rm -f "$disk"; truncate -s 2G "$disk"
qemu() { timeout 300 qemu-system-x86_64 $accel -display "${QEMU_DISPLAY:-gtk}" -vga std -smp 2 -m 1G -serial "file:$1" "${@:2}" -device isa-debug-exit,iobase=0xf4,iosize=0x04 -no-reboot; }
need() { for w in "${@:2}"; do grep -qF -- "$w" "$1" || { echo "missing '$w'"; cat "$1"; exit 1; }; done; }
frames() { python3 - "$1" <<'PY'
import struct, sys
d = open(sys.argv[1], "rb").read(); i, n = 24, 0
assert len(d) >= 24, "no pcap header"
while i + 16 <= len(d):
    i += 16 + struct.unpack("<I", d[i + 8:i + 12])[0]; n += 1
print(n)
PY
}
setcmd() { python3 - "$disk" "$1" <<'PY'   # boot table cmdline: 232 bytes at offset 16 of LBA 65
import sys
f = open(sys.argv[1], "r+b"); f.seek(65 * 512 + 16); cmd = f.read(232).split(b"\0")[0].decode()
cmd = " ".join(w for w in cmd.split() if not w.startswith(("loos.settest=", "loos.fetch="))) + sys.argv[2]
assert len(cmd) < 231, cmd
f.seek(65 * 512 + 16); f.write(cmd.encode().ljust(232, b"\0"))
PY
}
wired() { qemu "$out/$1.log" -drive "file=$disk,format=raw,if=ide,index=0" -netdev user,id=n0 -device "$nic,netdev=n0,romfile=" -object "filter-dump,id=d0,netdev=n0,file=$out/$1.pcap"; }

qemu "$out/install.log" -nic none -drive "file=$img,format=raw,if=ide,index=0" -drive "file=$disk,format=raw,if=ide,index=1"
need "$out/install.log" "install: ok (verified)"

setcmd " loos.fetch=http://example.com/"
wired off
need "$out/off.log" "login: ok tester" "net: switched off" "The network is switched off"
n=$(frames "$out/off.pcap"); echo "switch on: $n frames ($nic)"
[ "$n" = 0 ] || { echo "FAIL: frames left the machine"; exit 1; }

# Put "off" into the settings slot (LBA 71) by hand. Saving it through the desktop (loos.settest) does not work today:
# the slot keeps only values that differ from the defaults, so the installer's net.hard_off=1 comes back.
printf '[shell]\nnet.hard_off=0\n' | dd of="$disk" bs=512 seek=71 conv=notrunc,sync status=none
setcmd ""
wired on
need "$out/on.log" "login: ok tester"
grep -q "net: switched off" "$out/on.log" && { echo "FAIL: the saved choice was not honoured"; exit 1; }
n=$(frames "$out/on.pcap"); echo "switch off: $n frames ($nic)"
[ "$n" -gt 0 ] || { echo "FAIL: control capture is empty"; exit 1; }
echo "net switch test ok"
