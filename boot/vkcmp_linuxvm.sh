#!/usr/bin/env bash
# Boots a minimal real Linux VM (host kernel + tiny initramfs with the host's
# real libvulkan loader and Mesa lavapipe) under QEMU, runs tests/win/vkcmp.c
# built for Linux, and extracts VKTEST lines to $OUT/vkcmp_linuxvm.txt.
# This is the oracle side of boot/vkcmp_test.sh (the LoOS side).
# usage: vkcmp_linuxvm.sh [outdir]    (VKCMP_WAIT seconds, default 300)
set -eu
here=$(cd "$(dirname "$0")" && pwd); root=$here/..
out=${1:-/tmp/opencode/linux-vkcmp}; mkdir -p "$out"
kver=${KVER:-$(uname -r)}
kernel=/boot/vmlinuz-$kver
[ -r "$kernel" ] || { echo "kernel $kernel not readable"; exit 1; }

# --- build the Linux test binary (same source as the PE build) ---
vkstage=$out/vkinc; mkdir -p "$vkstage"
src=""
for d in ${VKINC_SRC:-} /usr/include /var/lib/flatpak/runtime/org.freedesktop.Sdk/x86_64/*/*/files/include; do
    [ -n "$d" ] && [ -d "$d/vulkan" ] && { src=$d; break; }
done
[ -n "$src" ] || { echo "no vulkan headers found (set VKINC_SRC)"; exit 1; }
cp -r "$src/vulkan" "$vkstage/" 2>/dev/null || true
[ -d "$src/vk_video" ] && cp -r "$src/vk_video" "$vkstage/" 2>/dev/null || true
gcc -O2 -I"$vkstage" "$root/tests/win/vkcmp.c" -ldl -o "$out/vkcmp_linux"

# --- tiny init: run the test with the real loader+lavapipe, then power off ---
cat > "$out/init.c" <<'EOF'
#include <sys/mount.h>
#include <sys/reboot.h>
#include <sys/wait.h>
#include <unistd.h>
#include <stdlib.h>
#include <stdio.h>
int main(void) {
    mount("proc", "/proc", "proc", 0, NULL);
    mount("sysfs", "/sys", "sysfs", 0, NULL);
    mount("devtmpfs", "/dev", "devtmpfs", 0, NULL);
    setenv("VK_ICD_FILENAMES", "/usr/share/vulkan/icd.d/lvp_icd.x86_64.json", 1);
    setenv("HOME", "/root", 1);
    printf("vkcmp-linuxvm: starting\n"); fflush(stdout);
    pid_t p = fork();
    if (p == 0) {
        execl("/vkcmp_linux", "vkcmp_linux", NULL);
        _exit(127);
    }
    int st = 0;
    waitpid(p, &st, 0);
    printf("vkcmp-linuxvm: child status=0x%x\n", st); fflush(stdout);
    sync();
    reboot(RB_POWER_OFF);
    return 0;
}
EOF
gcc -O2 "$out/init.c" -o "$out/init"

# --- assemble initramfs: test, init, loader + lavapipe + dependency closure ---
stage=$out/rootfs; rm -rf "$stage"
mkdir -p "$stage/usr/lib64" "$stage/lib64" "$stage/usr/share/vulkan/icd.d" \
         "$stage/proc" "$stage/sys" "$stage/dev" "$stage/root" "$stage/tmp"
cp "$out/init" "$stage/init"
cp "$out/vkcmp_linux" "$stage/vkcmp_linux"
cp /usr/lib64/libvulkan.so.1 "$stage/usr/lib64/"
cp /usr/lib64/libvulkan_lvp.so "$stage/usr/lib64/"
cp -L /lib64/libc.so.6 "$stage/lib64/" 2>/dev/null || cp -L /usr/lib64/libc.so.6 "$stage/lib64/"
cp -L /lib64/ld-linux-x86-64.so.2 "$stage/lib64/" 2>/dev/null || true
python3 - "$stage" <<'PY'
import subprocess, sys, os, shutil
stage = sys.argv[1]
seen = set()
queue = ["/usr/lib64/libvulkan.so.1", "/usr/lib64/libvulkan_lvp.so"]
while queue:
    lib = queue.pop()
    if lib in seen:
        continue
    seen.add(lib)
    out = subprocess.run(["ldd", lib], capture_output=True, text=True).stdout
    for line in out.splitlines():
        parts = line.strip().split()
        if "=>" in parts:
            i = parts.index("=>")
            if i + 1 < len(parts) and parts[i + 1].startswith("/"):
                p = parts[i + 1]
                if p not in seen:
                    queue.append(p)
for p in seen:
    base = os.path.basename(p)
    destdir = os.path.join(stage, "lib64" if base in ("libc.so.6", "ld-linux-x86-64.so.2") else "usr/lib64")
    dest = os.path.join(destdir, base)
    if not os.path.exists(dest):
        shutil.copyfile(p, dest)  # follows symlinks: store the real object
print(f"copied {len(seen)} libraries")
PY
cat > "$stage/usr/share/vulkan/icd.d/lvp_icd.x86_64.json" <<'EOF'
{
    "file_format_version": "1.0.0",
    "ICD": {
        "library_path": "/usr/lib64/libvulkan_lvp.so",
        "api_version": "1.4.363"
    }
}
EOF
mknod "$stage/dev/console" c 5 1 2>/dev/null || true
mknod "$stage/dev/null" c 1 3 2>/dev/null || true
(cd "$stage" && find . -print0 | cpio --null -o -H newc 2>/dev/null | gzip -1 > "$out/initramfs.cpio.gz")
echo "initramfs: $(stat -c%s "$out/initramfs.cpio.gz") bytes"

log=$out/vkcmp_linuxvm.log
rm -f "$log"   # never let the wait loop match a previous run's output
qemu-system-x86_64 ${QEMU_ACCEL-$(LOOS_KVM=${LOOS_KVM:-auto} "$root/scripts/qemu-accel.sh" args)} \
    -display none -kernel "$kernel" -initrd "$out/initramfs.cpio.gz" \
    -append "console=ttyS0 panic=-1" -smp 2 -m ${QEMU_MEM:-4096M} \
    -serial "file:$log" -no-reboot &
q=$!
for _ in $(seq 1 "${VKCMP_WAIT:-300}"); do
    grep -q "vkcmp-linuxvm: child status" "$log" 2>/dev/null && break
    kill -0 $q 2>/dev/null || break
    sleep 1
done
kill $q 2>/dev/null || true; wait $q 2>/dev/null || true
grep -a -o 'VKTEST [0-9][0-9] [^ ]* .*' "$log" | tr -d '\r' > "$out/vkcmp_linuxvm.txt"
cat "$out/vkcmp_linuxvm.txt"
echo "--- log: $log  extracted: $out/vkcmp_linuxvm.txt"
