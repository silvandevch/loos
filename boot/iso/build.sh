#!/usr/bin/env bash
# Builds the LoOS UEFI install ISO (El Torito EFI image + hybrid GPT, so it can also be dd'd to a USB stick).
#   build.sh [outdir] [--cmdline TEXT] [--core]     -> prints the ISO path (outdir/loos.iso)
# --core leaves out the Windows/Linux/macOS program payloads: kernel, desktop and installer only (the public download).
# Default command line is "installer" (interactive wizard). VMware/VirtualBox/QEMU/real hardware: see docs/INSTALL.md.
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd); root=$here/../..
out=$root/out/boot
if [ $# -gt 0 ] && [[ $1 != --* ]]; then out=$1; shift; fi
cmdline="installer"; core=0
while [ $# -gt 0 ]; do case $1 in --cmdline) cmdline=$2; shift 2;; --core) core=1; shift;; *) echo "bad arg $1" >&2; exit 2;; esac; done
for t in xorriso mformat mcopy mmd; do command -v $t >/dev/null || { echo "missing $t (dnf/apt install xorriso mtools)" >&2; exit 1; }; done
mkdir -p "$out"
# Compatibility-layer file systems carried on the media (and copied to the installed system): Windows, Linux and macOS apps.
payload=(); modules=()
if [ $core = 0 ]; then
    mods=$(bash "$root/boot/compat-modules.sh" "$out")
    for n in winroot initrd; do
        f=$(sed -n "s/^$n=//p" <<<"$mods"); payload+=("$f=$(tr a-z A-Z <<<"$n").BIN"); modules+=(--module "$n=$f")
    done
fi
bash "$root/boot/uefi/build.sh" "$out" "${modules[@]}" --cmdline "$cmdline" >/dev/null
stage=$out/iso-root; rm -rf "$stage"; mkdir -p "$stage/EFI/BOOT" "$stage/LOOS"
# El Torito EFI system image: a bare FAT volume with the same layout as the ESP the firmware would see on a disk.
efiimg=$stage/efiboot.img
while IFS= read -r m; do payload+=("${m#*=}=$(tr a-z A-Z <<<"${m%%=*}")"); done < "$out/boot.modules"
payload+=("$out/root.img=ROOT.BIN")
files=("$out/kernel.elf" "$out/BOOTX64.EFI"); for m in "${payload[@]}"; do files+=("${m%=*}"); done
kb=$(( $(stat -c %s "${files[@]}" | paste -sd+ | bc) / 1024 + 8192 ))
truncate -s "$(( (kb + 1023) / 1024 * 1024 ))K" "$efiimg"
mformat -i "$efiimg" -v LOOSBOOT ::
mmd -i "$efiimg" ::EFI ::EFI/BOOT ::LOOS
mcopy -i "$efiimg" "$out/BOOTX64.EFI" ::EFI/BOOT/BOOTX64.EFI
mcopy -i "$efiimg" "$out/kernel.elf" ::LOOS/KERNEL.ELF
mcopy -i "$efiimg" "$out/BOOT.CFG" ::LOOS/BOOT.CFG
for m in "${payload[@]}"; do mcopy -i "$efiimg" "${m%=*}" "::LOOS/${m##*=}"; done
cp "$out/BOOTX64.EFI" "$stage/EFI/BOOT/"; cp "$out/kernel.elf" "$stage/LOOS/KERNEL.ELF"; cp "$out/BOOT.CFG" "$stage/LOOS/"
for m in "${payload[@]}"; do cp "${m%=*}" "$stage/LOOS/${m##*=}"; done
args=(-as mkisofs -iso-level 3 -full-iso9660-filenames -volid LOOS_INSTALL -appid "LoOS installer" -o "$out/loos.iso"
      -eltorito-alt-boot -e efiboot.img -no-emul-boot -isohybrid-gpt-basdat)
xorriso "${args[@]}" "$stage" >/dev/null 2>"$out/iso.log" || { cat "$out/iso.log" >&2; exit 1; }
echo "$out/loos.iso"
