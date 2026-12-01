#!/usr/bin/env bash
# Shell settings survive a reboot (BIOS, IDE): install unattended, boot the installed disk with a test word that changes
# one setting the way Settings does (loos.settest=ui.reduce_motion=1), check the [shell] slot on disk and that the machine
# half of the config area (header + account hashes) is byte-for-byte unchanged, then boot again without the word and
# check the setting is loaded. Env: QEMU_ACCEL="-enable-kvm -cpu host" to run under KVM.
set -u
here=$(cd "$(dirname "$0")" && pwd); root=$here/../..
out=${1:-$root/out/boot}
accel=${QEMU_ACCEL:-}
mkdir -p "$out"
work=$(mktemp -d "${TMPDIR:-/tmp}/loos-settings.XXXXXX")
trap 'rm -rf "$work"' EXIT
img=$("$here/build.sh" "$out" --cmdline "installer installer.auto=1 installer.user=tester installer.pass=correct-horse9 login.test=tester:correct-horse9 loos.test") || exit 1
disk=$work/target.img
truncate -s 2G "$disk"
qemu() { timeout 300 qemu-system-x86_64 $accel -vga std -smp 2 -m 512M -serial "file:$1" "${@:2}" -device isa-debug-exit,iobase=0xf4,iosize=0x04 -no-reboot; }
need() { for w in "${@:2}"; do grep -qF -- "$w" "$1" || { echo "missing '$w'"; cat "$1"; exit 1; }; done; }

qemu "$work/install.log" -drive "file=$img,format=raw,if=ide,index=0" -drive "file=$disk,format=raw,if=ide,index=1"
need "$work/install.log" "install: ok (verified)"

# boot table cmdline: 232 bytes at offset 16 of LBA 65
setcmd() { python3 - "$disk" "$1" <<'PY'
import sys
f = open(sys.argv[1], "r+b"); f.seek(65 * 512 + 16); cmd = f.read(232).split(b"\0")[0].decode()
cmd = " ".join(w for w in cmd.split() if not w.startswith("loos.settest=")) + sys.argv[2]
assert len(cmd) < 231, cmd
f.seek(65 * 512 + 16); f.write(cmd.encode().ljust(232, b"\0"))
PY
}
head_before=$(dd if="$disk" bs=512 skip=67 count=4 2>/dev/null | sha256sum)

setcmd " loos.settest=ui.reduce_motion=1"
qemu "$work/boot1.log" -drive "file=$disk,format=raw,if=ide,index=0"
need "$work/boot1.log" "login: ok tester" "config: settings saved"
[ "$(dd if="$disk" bs=512 skip=67 count=4 2>/dev/null | sha256sum)" = "$head_before" ] || { echo "machine half of the config area changed"; exit 1; }
slot=$(dd if="$disk" bs=512 skip=71 count=4 2>/dev/null | tr -d '\0')
case "$slot" in "[shell]"*"ui.reduce_motion=1"*) ;; *) echo "slot on disk: $slot"; exit 1;; esac

setcmd " loos.settest=ui.night=0"      # a default value: changes nothing, so nothing is written
qemu "$work/boot2.log" -drive "file=$disk,format=raw,if=ide,index=0"
need "$work/boot2.log" "login: ok tester" "config: settings slot:" "ui.reduce_motion=1"
grep -q "config: settings saved" "$work/boot2.log" && { echo "unchanged settings were written again"; exit 1; }
grep -q "config: line" "$work/boot2.log" && { echo "config lines rejected:"; grep "config: line" "$work/boot2.log"; exit 1; }
echo "settings persist ok"
