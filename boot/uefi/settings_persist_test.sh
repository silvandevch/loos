#!/usr/bin/env bash
# Shell settings survive a reboot (UEFI, IDE): the UEFI twin of boot/bios/settings_persist_test.sh. The settings slot
# lives in the second half of \LOOS\CONFIG.BIN on the ESP; the first half (header + account hashes) must not change and
# the ESP must stay fsck-clean. Env: QEMU_ACCEL, OVMF_CODE.
set -u
here=$(cd "$(dirname "$0")" && pwd); root=$here/../..
out=${1:-$root/out/boot-uefi}
accel=${QEMU_ACCEL:-}
fw=${OVMF_CODE:-/usr/share/edk2/ovmf/OVMF_CODE.fd}
[ -r "$fw" ] || { echo "OVMF not found ($fw): skipping"; exit 77; }
for t in sgdisk fsck.fat mcopy dd; do command -v $t >/dev/null || { echo "missing $t: skipping"; exit 77; }; done
mkdir -p "$out"
work=$(mktemp -d "${TMPDIR:-/tmp}/loos-uefi-settings.XXXXXX"); trap 'rm -rf "$work"' EXIT
img=$("$here/build.sh" "$out" --cmdline "installer installer.auto=1 installer.user=tester installer.pass=correct-horse9 login.test=tester:correct-horse9 loos.test") || exit 1
media=$work/media.img; cp "$img" "$media"
disk=$work/target.img; truncate -s 2G "$disk"
qemu() { timeout 400 qemu-system-x86_64 $accel -vga std -smp 2 -m ${QEMU_MEM:-4G} -serial "file:$1" -bios "$fw" "${@:2}" -device isa-debug-exit,iobase=0xf4,iosize=0x04 -no-reboot; }
need() { for w in "${@:2}"; do grep -qF -- "$w" "$1" || { echo "missing '$w'"; cat "$1"; exit 1; }; done; }

qemu "$work/install.log" -drive "file=$media,format=raw,if=ide,index=0" -drive "file=$disk,format=raw,if=ide,index=1"
need "$work/install.log" "install: ok (verified)"
esp=$(( $(sgdisk -i 1 "$disk" | awk '/First sector:/ {print $3}') * 512 ))
config() { mcopy -o -i "$disk@@$esp" ::/LOOS/CONFIG.BIN "$work/c.bin"; }
setcmd() {   # BOOT.CFG: replace any loos.settest= word on the cmdline= line
    mcopy -o -i "$disk@@$esp" ::/LOOS/BOOT.CFG "$work/b.cfg"
    sed -i -E "/^cmdline=/ { s/ loos\.settest=[^ ]*//g; s/\$/$1/ }" "$work/b.cfg"
    mcopy -o -i "$disk@@$esp" "$work/b.cfg" ::/LOOS/BOOT.CFG
}
config; head_before=$(head -c 2048 "$work/c.bin" | sha256sum)

setcmd " loos.settest=ui.reduce_motion=1"
qemu "$work/boot1.log" -drive "file=$disk,format=raw,if=ide,index=0"
need "$work/boot1.log" "boot: UEFI" "login: ok tester" "config: settings saved"
config
[ "$(head -c 2048 "$work/c.bin" | sha256sum)" = "$head_before" ] || { echo "machine half of CONFIG.BIN changed"; exit 1; }
slot=$(tail -c 2048 "$work/c.bin" | tr -d '\0')
case "$slot" in "[shell]"*"ui.reduce_motion=1"*) ;; *) echo "slot in CONFIG.BIN: $slot"; exit 1;; esac
dd if="$disk" of="$work/esp.img" bs=512 skip=$((esp / 512)) count="$(sgdisk -i 1 "$disk" | awk '/Partition size:/ {print $3}')" status=none
fsck.fat -n "$work/esp.img" > "$work/fsck.log" 2>&1 || { echo "ESP not clean"; cat "$work/fsck.log"; exit 1; }

setcmd " loos.settest=ui.night=0"
qemu "$work/boot2.log" -drive "file=$disk,format=raw,if=ide,index=0"
need "$work/boot2.log" "login: ok tester" "config: settings slot:" "ui.reduce_motion=1"
grep -q "config: settings saved" "$work/boot2.log" && { echo "unchanged settings were written again"; exit 1; }
echo "uefi settings persist ok"
