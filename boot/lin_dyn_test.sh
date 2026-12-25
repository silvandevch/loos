#!/usr/bin/env bash
# Boots LoOS under QEMU and runs a dynamically linked glibc program (host /usr/bin/echo + ld.so + libc) from a tar rootfs.
#   lin_dyn_test.sh [program,args...]    default: /usr/bin/echo,dynamic-linking-works
set -u
here=$(cd "$(dirname "$0")" && pwd); root=$here/..
out=${LOOS_BOOT_OUT:-$root/out/boot}; mkdir -p "$out"
cmd=${1:-/usr/bin/echo,dynamic-linking-works}
tar=${LIN_ROOTFS:-$out/lin-rootfs.tar}   # LIN_ROOTFS: one that is made already
[ -n "${LIN_ROOTFS:-}" ] || "$root/tools/lin-rootfs.sh" "$tar" ${ROOTFS_BINS:-/usr/bin/echo /usr/bin/true /usr/bin/ls /usr/bin/cat} >/dev/null || exit 1
# LIN_BOOT=uefi boots through OVMF, whose loader reads big rootfs images far faster than the BIOS path.
boot=${LIN_BOOT:-bios}; fw=()
[ "$boot" = uefi ] && fw=(-bios "${OVMF_CODE:-/usr/share/edk2/ovmf/OVMF_CODE.fd}")
img=$("$here/$boot/build.sh" "$out" --module initrd="$tar" --cmdline "console=ttyS0 loos.test=1 loos.net=1 loos.lin=$cmd${LOOS_CMDLINE:+ $LOOS_CMDLINE}") || exit 1
log=$out/lin-dyn.log; rm -f "$log"
# LOOS_GPU=1: the host's GPU for programs (OpenGL); LOOS_GPU=vulkan: Vulkan too.
gpu=(-vga "${QEMU_VGA:-std}"); window=${QEMU_DISPLAY:-gtk}
case ${LOOS_GPU:-0} in
    0) ;;
    vulkan) gpu=(-vga none -device virtio-vga-gl,ioeventfd=on,hostmem=4G,blob=true,venus=true); window=gtk,gl=on ;;
    *) gpu=(-vga none -device virtio-vga-gl,ioeventfd=on); window=gtk,gl=on ;;
esac
timeout ${TIMEOUT:-60} qemu-system-x86_64 ${QEMU_ACCEL-$(LOOS_KVM=${LOOS_KVM:-auto} "$root/scripts/qemu-accel.sh" args)} -display "$window" "${gpu[@]}" -smp ${QEMU_SMP:-1} -m ${QEMU_MEM:-4G} -nic "user,model=${QEMU_NIC:-e1000}" \
    -serial "file:$log" "${fw[@]}" -drive "file=$img,format=raw,if=${LIN_DISK_IF:-ide}" -device isa-debug-exit,iobase=0xf4,iosize=0x04 -no-reboot ${QEMU_EXTRA:-}
grep -aE "^lin:" "$log" | head -20
grep -aqF "program finished, status 0" "$log" && echo "lin dynamic test ok" || { echo "lin dynamic test FAILED"; tail -15 "$log"; exit 1; }
