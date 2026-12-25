#!/usr/bin/env bash
# Builds the kernel + boot image and boots the LoOS desktop in a QEMU window to explore.
#   boot/run-desktop.sh [bios|uefi] [extra kernel cmdline words...]
# Keys: Super = Start, F8 during boot = startup menu, Ctrl+Alt+G releases the mouse.
#   Extra words go to the kernel: loos.look=<id> (loos classic dock tiler paper midnight lean large glow), loos.night=<0-100>, scale=<pct>.
#   ./loos qemu bios --look tiler   is shorthand for loos.look=tiler.
#   loos.verbose shows the kernel log on the screen; loos.modules=none|a,b chooses the modules that load by themselves;
#   loos.cli starts without the desktop (docs/MODULES.md). This terminal is LoOS's serial console: type `loos help`.
# Env: LOOS_DATA_DISK=<size> of a new data disk (16G); LOOS_COMPAT=0 skips the Windows/Linux/macOS app file systems; LOOS_LOFOX=0 skips the pre-installed LoFox browser (in the compat payload by default); LOOS_WEBBRIDGE=0 disables the host HTTPS bridge; LOOS_DISPLAY=none runs headless; LOOS_AUDIO picks the host sound backend; LOOS_GPU=0 draws without the graphics chip; LOOS_BLUETOOTH=fake adds a simulated Bluetooth adapter, LOOS_BLUETOOTH=vendor:product passes one through.
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd); out=/run/media/silvan/DATA/LoOS/build/lw/vm
mode=${1:-bios}; shift || true
args=(); while [ $# -gt 0 ]; do case $1 in --look) args+=("loos.look=$2"); shift 2 ;; --night) args+=("loos.night=$2"); shift 2 ;; *) args+=("$1"); shift ;; esac; done
# Files, installed apps and the system's modules are on their own disk (made once; delete it to start clean). A new build
# brings its modules up to date at the next start.
mkdir -p "$out"; data=$out/data.img; data_id=10057e570000000000000000000da7a0
if [ ! -e "$data" ]; then
    truncate -s "${LOOS_DATA_DISK:-16G}" "$data.new"; bash "$here/modtool.sh" mkfs "$data.new" $data_id; mv "$data.new" "$data"
fi
cmdline="console=ttyS0 loos.data=$data_id ${args[*]:-}"
# This machine's graphics chip for LoOS: OpenGL and Vulkan for programs, and it puts the screen together. Without ioeventfd every
# message to it makes the processor that sends it wait until QEMU has drawn its window.
gpu=(-vga std -display gtk)
if [ "${LOOS_GPU:-1}" != 0 ] && compgen -G "/dev/dri/renderD*" >/dev/null && qemu-system-x86_64 -device help 2>/dev/null | grep -q '"virtio-vga-gl"'; then
    gpu=(-vga none -device virtio-vga-gl,ioeventfd=on,hostmem=4G,blob=true,venus=true -display gtk,gl=on)
    export LIN_MESA=1
    echo "LoOS: 3D with this machine's graphics chip (LOOS_GPU=0 without)." >&2
fi
# Windows, Linux and macOS compatibility file systems (boot menu entries + apps). LOOS_COMPAT=0 boots without them.
modargs=()
if [ "${LOOS_COMPAT:-1}" != 0 ]; then
    while IFS= read -r m; do modargs+=(--module "$m"); done < <(bash "$here/compat-modules.sh" "$out")
fi
case $mode in
    bios) img=$(bash "$here/bios/build.sh" "$out" "${modargs[@]}" --cmdline "$cmdline"); fw=() ;;
    uefi) img=$(bash "$here/uefi/build.sh" "$out" "${modargs[@]}" --cmdline "$cmdline"); fw=(-bios "${OVMF_CODE:-/usr/share/edk2/ovmf/OVMF_CODE.fd}") ;;
    *) echo "usage: $0 [bios|uefi] [cmdline words]" >&2; exit 2 ;;
esac
accel=$(bash "$here/../scripts/qemu-accel.sh" args)   # KVM when available (LOOS_KVM=off to force TCG)
# A QEMU window by default (gtk); QEMU_DISPLAY=sdl or none for others.
case "${QEMU_DISPLAY:-gtk}" in
    gtk) display=(-display gtk,zoom-to-fit=on,grab-on-hover=on) ;;
    sdl) display=(-display sdl) ;;
    *) display=(-display none) ;;
esac
# Host-assisted HTTPS for the browser while LoOS has no native network stack. Disable with LOOS_WEBBRIDGE=0.
web_pid=""; web_args=(); web_dir=""; web_sock=""
if [ "${LOOS_WEBBRIDGE:-1}" != 0 ]; then
    web_dir=$(mktemp -d "${TMPDIR:-/tmp}/loos-webbridge.XXXXXX")   # Unix sockets need a local filesystem (not DATA/exFAT)
    web_sock="$web_dir/web.sock"
    python3 "$here/web-bridge.py" "$web_sock" >"$out/webbridge.log" 2>&1 &
    web_pid=$!
    for _ in $(seq 1 100); do [ -S "$web_sock" ] && break; sleep 0.05; done
    if [ -S "$web_sock" ]; then
        web_args=(-chardev "socket,id=webbridge,path=$web_sock,server=off" -device "isa-serial,chardev=webbridge,index=1")
        echo "LoOS: browser web bridge on (host HTTPS over COM2; LOOS_WEBBRIDGE=0 disables)." >&2
    else
        echo "LoOS: web bridge did not start; browser stays offline (see $out/webbridge.log)" >&2
        kill "$web_pid" 2>/dev/null || true; web_pid=""
    fi
fi
bt_pid=""
cleanup() { [ -n "$bt_pid" ] && kill "$bt_pid" 2>/dev/null || true; [ -n "$web_pid" ] && kill "$web_pid" 2>/dev/null || true; [ -n "$web_dir" ] && rm -rf "$web_dir" || true; }
trap cleanup EXIT INT TERM
# Sound: an Intel HD Audio card played through the host (LOOS_AUDIO=pa, pipewire, alsa, wav,path=x.wav, or none).
audio_args=()
[ "${LOOS_AUDIO:-pa}" != none ] && audio_args=(-audiodev "${LOOS_AUDIO:-pa},id=snd0" -device intel-hda -device hda-output,audiodev=snd0)
# Bluetooth: LOOS_BLUETOOTH=fake plugs in an adapter in software with two devices near it (tests/bluetooth/fake_dongle.py, no
# radio); LOOS_BLUETOOTH=vendor:product (from lsusb) gives LoOS that adapter of this machine, which then has none itself.
bt_args=()
case ${LOOS_BLUETOOTH:-} in
    "") ;;
    fake) sock=$(mktemp -u "${XDG_RUNTIME_DIR:-/tmp}/loos-bt.XXXXXX")
        python3 "$here/../tests/bluetooth/fake_dongle.py" "$sock" > "$out/bluetooth.txt" 2>&1 & bt_pid=$!
        for _ in $(seq 50); do [ -S "$sock" ] && break; sleep 0.1; done
        bt_args=(-device qemu-xhci,id=btx -chardev "socket,id=bt,path=$sock" -device usb-redir,chardev=bt,bus=btx.0) ;;
    *:*) bt_args=(-device qemu-xhci,id=btx -device "usb-host,bus=btx.0,vendorid=0x${LOOS_BLUETOOTH%:*},productid=0x${LOOS_BLUETOOTH#*:}") ;;
    *) echo "LOOS_BLUETOOTH is fake or vendor:product" >&2; exit 2 ;;
esac
# LoFox is pre-installed in the compat payload (Programs volume + Start menu)
# unless LOOS_LOFOX=0; its rootfs lives in guest RAM, so give QEMU more room.
mem=${QEMU_MEM:-4G}
if [ -e "$out/lofox-present" ]; then
    [ -z "${QEMU_MEM:-}" ] && mem=6G
    echo "LoOS: LoFox (Firefox/Gecko, LoOS defaults) is pre-installed — Start menu, or Files > Programs > usr/bin/lofox." >&2
fi
echo "LoOS: $mode boot. Super opens Start, F8 at boot opens the startup menu, Ctrl+Alt+G frees the mouse." >&2
disk_args=(-device ich9-ahci,id=ahci0 -drive "file=$data,format=raw,if=none,id=data" -device ide-hd,drive=data,bus=ahci0.0)
# Apps installed before 2026-12-23 are on a disk of their own; the first start moves them to the data disk.
[ -e "$out/apps.img" ] && disk_args+=(-drive "file=$out/apps.img,format=raw,if=none,id=apps" -device ide-hd,drive=apps,bus=ahci0.1)
# The boot disk is only read by the firmware, for which virtio is many times faster than IDE. The network card too: QEMU does
# the work of its other ones on LoOS's own processors, while everything waits.
exec qemu-system-x86_64 -monitor unix:/run/user/1000/loos-lw.sock,server,nowait -name LoOS $accel -smp 4 -m $mem "${gpu[@]}" -serial file:/run/media/silvan/DATA/LoOS/build/lw/vm/serial.txt \
    -drive "file=$img,format=raw,if=none,id=boot" -device virtio-blk-pci,drive=boot,bootindex=0 -nic user,model=virtio-net-pci "${web_args[@]}" "${disk_args[@]}" "${audio_args[@]}" "${bt_args[@]}" "${fw[@]}"
rc=$?
cleanup
exit $rc
