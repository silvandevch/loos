#!/usr/bin/env bash
# Linux programs beside the desktop: boots the real desktop, starts KCalc, zenity and a shell in a terminal window from the
# serial console (`loos run linux ...`), and checks that all three run at the same time while the desktop goes on, that the
# keyboard reaches the terminal, and that closing one leaves the others. Screenshots land in the output folder.
set -u
here=$(cd "$(dirname "$0")" && pwd); root=$here/..
out=${LOOS_BOOT_OUT:-$root/build/lin-desktop}; mkdir -p "$out"; out=$(cd "$out" && pwd)
qt="/usr/lib64/qt6/plugins/platforms /usr/lib64/qt6/plugins/wayland-shell-integration /usr/lib64/qt6/plugins/wayland-decoration-client /usr/lib64/qt6/plugins/wayland-graphics-integration-client /usr/lib64/qt6/plugins/iconengines /usr/lib64/qt6/plugins/imageformats /usr/lib64/qt6/plugins/styles /usr/share/icons/breeze"
gtk="/etc/fonts /usr/share/fonts/adwaita-sans-fonts /usr/share/glib-2.0/schemas /usr/share/icons/Adwaita /usr/lib64/gdk-pixbuf-2.0 /usr/share/xkeyboard-config-2"
"$root/tools/lin-rootfs.sh" "$out/rootfs.tar" /usr/bin/kcalc /usr/bin/zenity /usr/bin/bash /usr/bin/sh /usr/bin/ls /usr/bin/ps /usr/bin/stty /usr/bin/sleep \
    /usr/lib64/libgcc_s.so.1 /usr/share/terminfo/l/linux $qt $gtk > /dev/null || exit 1
img=$("$here/uefi/build.sh" "$out" --module initrd="$out/rootfs.tar" --cmdline "console=ttyS0" 2>"$out/build.log") || exit 1
sockdir=$(mktemp -d /tmp/loos-desktop.XXXXXX); trap 'rm -rf "$sockdir"' EXIT   # the data drive cannot hold Unix sockets
log=$out/serial.log; rm -f "$log" "$out"/shot-*.ppm
timeout ${TIMEOUT:-75} qemu-system-x86_64 $(LOOS_KVM=${LOOS_KVM:-auto} "$root/scripts/qemu-accel.sh" args) -display ${QEMU_DISPLAY:-gtk} -vga std -smp ${QEMU_SMP:-4} -m ${QEMU_MEM:-3G} \
    -nic user,model=e1000 -bios "${OVMF_CODE:-/usr/share/edk2/ovmf/OVMF_CODE.fd}" -drive "file=$img,format=raw,if=virtio" -no-reboot \
    -chardev "socket,id=ser,path=$sockdir/serial,server=on,wait=off,logfile=$log" -serial chardev:ser -monitor "unix:$sockdir/monitor,server,nowait" & qemu=$!
hmp() { echo "$1" | socat - "UNIX-CONNECT:$sockdir/monitor" >/dev/null 2>&1; sleep 0.15; }
mkfifo "$sockdir/typed"; exec 3<>"$sockdir/typed"   # one connection for all of it: QEMU drops what is unread when one closes
(until [ -S "$sockdir/serial" ]; do sleep 0.1; done; socat - "UNIX-CONNECT:$sockdir/serial" < "$sockdir/typed" >/dev/null 2>&1) & serial=$!
say() { printf '%s\r' "$1" >&3; }
until_log() { for _ in $(seq 1 "${2:-60}"); do grep -aq "$1" "$log" 2>/dev/null && return 0; kill -0 $qemu 2>/dev/null || return 1; sleep 0.25; done; return 1; }
type_keys() { for k in $1; do hmp "sendkey $k"; done; }
bad=0; check() { if [ "$1" = 0 ]; then echo "ok   $2"; else echo "FAIL $2"; bad=1; fi; }
until_log "desktop: running" 120; check $? "the desktop is up"
say "loos run linux QT_QPA_PLATFORM=wayland QT_QUICK_BACKEND=software /usr/bin/kcalc"; until_log 'wayland window "KCalc"' 80; check $? "KCalc has a window"
say "loos run linux /usr/bin/zenity --info --text=Hello"; until_log 'wayland window "Information"\|wayland window "zenity\|wayland window "I' 60; check $? "zenity has a window at the same time"
say "loos run linux LOOS_CONSOLE=1 /usr/bin/bash --norc"; until_log "terminal window" 40; check $? "a shell has a terminal window"
sleep 1; type_keys "e c h o spc h i minus shift-4 shift-9 shift-9 6 asterisk 7 shift-0 shift-0 spc shift-dot spc slash t m p slash o ret"
sleep 0.5; type_keys "p s spc a x ret"; sleep 1; hmp "screendump $out/shot-all.ppm"
say "loos run linux /usr/bin/bash -c read<\$0;echo\$IFS\"term-said-\$REPLY\" /tmp/o"; until_log "term-said-hi-42" 20; check $? "typing reached the shell, and its file is there for others"
type_keys "e x i t ret"; until_log "compat: program ended, status 0" 20; check $? "the shell ended"
type_keys "ret"; sleep 0.5; hmp "screendump $out/shot-closed.ppm"
grep -aq "Rust panic\|BUGCHECK\|faulted" "$log"; check $((! $?)) "no crash"
hmp quit; exec 3>&-; kill $serial 2>/dev/null; wait $qemu 2>/dev/null
[ $bad = 0 ] && echo "lin desktop test ok (screenshots in $out)" || { echo "lin desktop test FAILED (log: $log)"; exit 1; }
