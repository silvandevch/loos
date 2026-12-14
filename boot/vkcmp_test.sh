#!/usr/bin/env bash
# Boots LoOS under QEMU with the Vulkan comparison PE (tests/win/vkcmp.c) from a
# winroot tar module (loos.gui= console path) and extracts its VKTEST lines from
# the serial log to $OUT/vkcmp_loos.txt. Compare with the Linux oracle run of the
# same program (tests/win/vkcmp.c built for Linux against libvulkan+lavapipe):
#   VK_ICD_FILENAMES=/usr/share/vulkan/icd.d/lvp_icd.x86_64.json ./vkcmp_linux
# then: python3 tests/win/vkcmp_compare.py oracle.txt $OUT/vkcmp_loos.txt
# usage: vkcmp_test.sh [outdir]    (VKCMP_WAIT seconds, default 300)
set -u
here=$(cd "$(dirname "$0")" && pwd); root=$here/..
out=${1:-${LOOS_BOOT_OUT:-/tmp/opencode/loos-vkcmp}}; mkdir -p "$out"
# Stage only the Vulkan headers (the SDK include dir as a whole would pull in
# glibc headers that clash with MinGW's).
vkstage=$out/vkinc; mkdir -p "$vkstage"
src=""
for d in ${VKINC_SRC:-} /usr/include /var/lib/flatpak/runtime/org.freedesktop.Sdk/x86_64/*/*/files/include; do
    [ -n "$d" ] && [ -d "$d/vulkan" ] && { src=$d; break; }
done
[ -n "$src" ] || { echo "no vulkan headers found (set VKINC_SRC)"; exit 1; }
cp -r "$src/vulkan" "$vkstage/" 2>/dev/null || true
[ -d "$src/vk_video" ] && cp -r "$src/vk_video" "$vkstage/" 2>/dev/null || true
x86_64-w64-mingw32-gcc -O2 -nostdlib -Wl,-e,start -Wl,--subsystem,console -Wl,--image-base,0x140000000 \
    -I"$vkstage" "$root/tests/win/vkcmp.c" -lkernel32 -luser32 -o "$out/vkcmp.exe" || exit 1
tarf=$out/winroot.tar
python3 - "$out/vkcmp.exe" "$tarf" <<'PY'
import sys, tarfile
with tarfile.open(sys.argv[2], "w", format=tarfile.USTAR_FORMAT) as t:
    for d in ("Windows", "Windows/System32"):
        i = tarfile.TarInfo(d); i.type = tarfile.DIRTYPE; i.mode = 0o755; t.addfile(i)
    t.add(sys.argv[1], arcname="Windows/System32/vkcmp.exe")
PY
img=$("$here/bios/build.sh" "$out" --module winroot="$tarf" --cmdline "console=ttyS0 loos.test=1 loos.gui=vkcmp.exe") || exit 1
log=$out/vkcmp_loos.log
rm -f "$log"   # never let the wait loop match a previous run's output
qemu-system-x86_64 ${QEMU_ACCEL-$(LOOS_KVM=${LOOS_KVM:-auto} "$root/scripts/qemu-accel.sh" args)} \
    -display none -vga std -smp 1 -m ${QEMU_MEM:-512M} \
    -serial "file:$log" -drive "file=$img,format=raw,if=ide" -no-reboot &
q=$!
for _ in $(seq 1 "${VKCMP_WAIT:-300}"); do
    grep -q "gui process exited\|gui image not found\|FAILED\|fault" "$log" 2>/dev/null && break
    kill -0 $q 2>/dev/null || break
    sleep 1
done
kill $q 2>/dev/null || true; wait $q 2>/dev/null || true
grep -a -o 'VKTEST [0-9][0-9] [^ ]* .*' "$log" | tr -d '\r' > "$out/vkcmp_loos.txt"
cat "$out/vkcmp_loos.txt"
echo "--- log: $log  extracted: $out/vkcmp_loos.txt"
