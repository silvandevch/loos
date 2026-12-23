#!/usr/bin/env bash
# Builds the kernel, its loadable modules and the volume they are installed from: $1 = output dir.
#   kernel.elf    static PIE ELF (relocated and KASLR-slid by the loader); no drivers, no desktop
#   modules/      every module, signed (<name>.lkm; docs/MODULES.md)
#   root.img      the live root volume: /modules, /drivers, /system
#   boot.modules  what a loader must pass besides the kernel, as NAME=PATH lines: the modules needed to reach a root volume
# Signing: LOOS_SIGN_KEY + LOOS_SIGN_CERTS (release), or a development key of this checkout (crates/loos-modtool).
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd); root=$here/..
out=${1:-${LOOS_BOOT_OUT:-/tmp/opencode/loos-boot}}; mkdir -p "$out"; out=$(cd "$out" && pwd)
cc=${CC:-clang}
kdir=$root/src/kernel/boot
flags="--target=x86_64-unknown-none -ffreestanding -fPIE -fno-stack-protector -mno-red-zone -mgeneral-regs-only -fno-omit-frame-pointer -O2 -Wall -Wextra -Werror -nostdlibinc -isystem $root/src/libc/include -I$kdir"
objs=()
for s in entry.S trap.S usermode.S cpu.c user.c bugcheck.c kclib.c ktime.c kalloc.c pci.c vm.c acpi.c smp.c blob.c; do
    o=$out/k_${s%.*}.o; $cc $flags -c "$kdir/$s" -o "$o"; objs+=("$o")
done
$cc $flags -DLOOS_LIBC_PURE=1 -fno-builtin -I"$root/src/libc/src" -c "$root/src/libc/src/string.c" -o "$out/k_libc_string.o"; objs+=("$out/k_libc_string.o")
$cc $flags -c "$root/crates/khal/src/ap_tramp.S" -o "$out/k_aptramp.o"; objs+=("$out/k_aptramp.o")
# The Rust half and the modules, compiled for the kernel's target in one go.
lib=$(bash "$here/modtool.sh" build "$out")
$cc --target=x86_64-unknown-none -c "$out/ksyms.S" -o "$out/k_ksyms.o"
$cc --target=x86_64-unknown-none -c "$kdir/payload.S" -o "$out/k_payload.o"
printf '%s\n' "${objs[@]}" "$out/k_ksyms.o" "$lib" > "$out/link.txt"
ld -m elf_x86_64 -pie --no-dynamic-linker --gc-sections -z separate-code -z max-page-size=4096 -z noexecstack -z norelro -e _kstart \
    -o "$out/kernel.elf" "${objs[@]}" "$out/k_ksyms.o" "$out/k_payload.o" "$lib"
bash "$here/modtool.sh" pack "$out"
while read -r name _ load; do
    [ "$load" != boot ] || echo "$name.lkm=$out/modules/$name.lkm"
done < "$out/modules.txt" > "$out/boot.modules"
echo "$out/kernel.elf"
