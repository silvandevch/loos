#!/usr/bin/env bash
# The bridge kernel: how a system from before kernel modules (up to 0.1.3) updates to one with them. Those versions fetch and
# try exactly one file, a kernel. This one is the release's kernel with its modules, root volume and boot loader inside
# (docs/UPDATES.md). Prints its path.
#   build-bridge.sh OUT     OUT as boot/uefi/build.sh or boot/iso/build.sh left it
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd); out=$(cd "$1" && pwd); cc=${CC:-clang}
bash "$here/modtool.sh" bridge "$out" "$out/BOOTX64.EFI"
$cc --target=x86_64-unknown-none -DPAYLOAD="\"$out/bridge.bin\"" -c "$here/../src/kernel/boot/payload.S" -o "$out/k_payload_bridge.o"
mapfile -t objs < "$out/link.txt"
ld -m elf_x86_64 -pie --no-dynamic-linker --gc-sections -z separate-code -z max-page-size=4096 -z noexecstack -z norelro -e _kstart \
    -o "$out/kernel-bridge.elf" "$out/k_payload_bridge.o" "${objs[@]}"
# 0.1.0 to 0.1.3 load and keep a kernel in one piece of memory; theirs were 14.2 MB. Never ask more of them than that.
size=$(stat -c %s "$out/kernel-bridge.elf")
[ "$size" -le 14175152 ] || { echo "the bridge kernel is $size bytes: too large for systems up to 0.1.3" >&2; exit 1; }
echo "$out/kernel-bridge.elf"
