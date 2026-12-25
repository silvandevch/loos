#!/usr/bin/env bash
# Builds the UEFI boot disk: uefi.img = GPT with a FAT32 ESP holding \EFI\BOOT\BOOTX64.EFI, \LOOS\KERNEL.ELF, the kernel modules
# needed to reach a root volume (\LOOS\*.LKM), the live root volume (\LOOS\ROOT.BIN), other modules and BOOT.CFG.
#   build.sh [outdir] [--module NAME=PATH ...] [--cmdline TEXT]
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd); root=$here/../..
out=$root/out/boot
if [ $# -gt 0 ] && [[ $1 != --* ]]; then out=$1; shift; fi
mkdir -p "$out"
modules=(); cmdline=""
while [ $# -gt 0 ]; do case $1 in --module) modules+=("$2"); shift 2;; --cmdline) cmdline=$2; shift 2;; *) echo "bad arg $1" >&2; exit 2;; esac; done
cc=${CC:-clang}
bash "$root/boot/build-kernel.sh" "$out" >/dev/null
extra=("${modules[@]}"); mapfile -t modules < "$out/boot.modules"; modules+=("root=$out/root.img" "${extra[@]}")
esp_name() { case $1 in *.lkm) tr a-z A-Z <<<"$1" ;; *) echo "$(tr a-z A-Z <<<"$1").BIN" ;; esac; }   # as crates/modules/installer names them

find_lld() {
    [ -n "${LLD:-}" ] && { echo "$LLD"; return; }
    command -v lld-link >/dev/null 2>&1 && { command -v lld-link; return; }
    for t in "$HOME"/.rustup/toolchains/*/lib/rustlib/*/bin/rust-lld; do
        if [ -x "$t" ]; then
            echo "$t -flavor link"
            return
        fi
    done
    echo "error: no lld found (install lld, or set LLD=)" >&2; exit 1
}
LINK=$(find_lld)
if [[ "$LINK" == *rust-lld* ]]; then
    # find_lld runs in command substitution, so repeat the environment setup
    # in the parent shell before invoking the linker.
    rust_lld=${LINK%% *}
    rust_lib=$(cd "$(dirname "$rust_lld")/../../.." && pwd)
    export LD_LIBRARY_PATH="$rust_lib${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}"
fi
cflags="--target=x86_64-unknown-windows -std=c11 -ffreestanding -fshort-wchar -fno-stack-protector -fno-stack-check -mno-red-zone -mgeneral-regs-only -O2 -Wall -Wextra -Werror"
objs=()
for f in "$here/main.c" "$root"/boot/common/{loader,mmap,elf,paging,rt}.c; do
    o=$out/uefi_$(basename "${f%.c}").o; $cc $cflags -c "$f" -o "$o"; objs+=("$o")
done
$LINK /subsystem:efi_application /entry:efi_main /nodefaultlib /opt:ref /Brepro /out:"$out/BOOTX64.EFI" "${objs[@]}" >/dev/null

# ESP contents
cfg=$out/BOOT.CFG
{ echo "kernel=\\LOOS\\KERNEL.ELF"
  for m in "${modules[@]}"; do n=${m%%=*}; echo "module=$n:\\LOOS\\$(esp_name "$n")"; done
  [ -n "$cmdline" ] && echo "cmdline=$cmdline"; true; } > "$cfg"

img=$out/uefi.img
# 192 MiB, or room for the modules plus 64 MiB (a Linux rootfs with Firefox is ~450 MiB).
mods=0; for m in "${modules[@]}"; do mods=$(( mods + $(stat -c %s "${m#*=}") )); done
mib=$(( mods / 1048576 + 64 )); [ $mib -lt 192 ] && mib=192
M="mtools -c"; off=$((2048*512))
# Copying a GB-sized module into the FAT image takes minutes: with the same modules as in the image, only those that changed are
# written again, if together they fit into the room it has left (a file is replaced by writing the new one first).
stamp=$(for m in "${modules[@]}"; do echo "$m $(stat -c '%s %Y' "${m#*=}")"; done)
names() { sed 's/=.*//' <<<"$1"; }
old=$(cat "$img.mods" 2>/dev/null || true)
if [ -s "$img" ] && [ -n "$old" ] && [ "$(names "$old")" = "$(names "$stamp")" ]; then
    changed=(); size=0
    for m in "${modules[@]}"; do
        grep -qxF "$m $(stat -c '%s %Y' "${m#*=}")" <<<"$old" || { changed+=("$m"); size=$(( size + $(stat -c %s "${m#*=}") )); }
    done
    if [ $size -lt $(( 24 << 20 )) ]; then
        rm -f "$img.mods"   # until it is whole again
        mdel -i "$img@@$off" ::NvVars 2>/dev/null || true   # OVMF's boot order: wrong once QEMU has other devices
        mcopy -o -i "$img@@$off" "$out/BOOTX64.EFI" ::EFI/BOOT/BOOTX64.EFI
        mcopy -o -i "$img@@$off" "$out/kernel.elf" ::LOOS/KERNEL.ELF
        mcopy -o -i "$img@@$off" "$cfg" ::LOOS/BOOT.CFG
        for m in "${changed[@]}"; do mcopy -o -i "$img@@$off" "${m#*=}" "::LOOS/$(esp_name "${m%%=*}")"; done
        echo "$stamp" > "$img.mods"
        echo "$img"; exit 0
    fi
fi
rm -f "$img" "$img.mods"; truncate -s ${mib}M "$img"
sgdisk -o -n 1:2048:0 -t 1:ef00 -c 1:LOOS-ESP "$img" >/dev/null
psize=$(sgdisk -i 1 "$img" | awk '/^Partition size:/ {print $3}')
mkfs.fat -F 32 --offset 2048 -S 512 "$img" $(( psize / 2 )) >/dev/null 2>&1
mmd -i "$img@@$off" ::EFI ::EFI/BOOT ::LOOS
mcopy -i "$img@@$off" "$out/BOOTX64.EFI" ::EFI/BOOT/BOOTX64.EFI
mcopy -i "$img@@$off" "$out/kernel.elf" ::LOOS/KERNEL.ELF
mcopy -i "$img@@$off" "$cfg" ::LOOS/BOOT.CFG
for m in "${modules[@]}"; do n=${m%%=*}; p=${m#*=}; mcopy -i "$img@@$off" "$p" "::LOOS/$(esp_name "$n")"; done
echo "$stamp" > "$img.mods"
echo "$img"
