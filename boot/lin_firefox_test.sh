#!/usr/bin/env bash
# Boots LoOS and starts the host's real Firefox (GTK3, Wayland, software rendering) in the Linux layer.
#   lin_firefox_test.sh [url]        STRACE=1 logs every syscall, STRACE=46,47 only those
#   LIN_FILES="/abs/a.html ..." adds host files to the rootfs (e.g. a local page to open)
set -u
here=$(cd "$(dirname "$0")" && pwd)
out=${LOOS_BOOT_OUT:-$here/../out/linfox}; mkdir -p "$out"; out=$(cd "$out" && pwd)
url=${1:-about:blank}
prof=$out/profile; rm -rf "$prof"; mkdir -p "$prof"   # fresh profile, shipped in the rootfs
# LIN_PREFS="name=value;name=value" become user.js prefs (values are JS literals: true, 1, "s").
IFS=';' read -ra prefs <<< "${LIN_PREFS-}"
for kv in "${prefs[@]}"; do [ -n "$kv" ] && printf 'user_pref("%s", %s);\n' "${kv%%=*}" "${kv#*=}" >> "$prof/user.js"; done
touch "$prof/user.js"
args=$out/firefox.args          # too long for the kernel command line: loos.lin=@file reads it from the rootfs
{
    case ${STRACE:-} in '') ;; 1) echo strace ;; *) echo "strace:$STRACE" ;; esac   # STRACE=1 all, STRACE=46,47 only those
    printf '%s\n' MOZ_CRASHREPORTER_DISABLE=1 ${LIN_ENV:-} \
        /usr/lib64/firefox/firefox --no-remote --profile "$prof" "$url"
} > "$args"
# The rootfs is built again when a file's time changed: these get theirs from what they say.
touch -d "@$(( 0x$(cat "$args" "$prof/user.js" | md5sum | cut -c1-7) ))" "$args" "$prof/user.js" "$prof"
# virtio: the BIOS loader reads the ~450 MB rootfs far faster than through emulated IDE PIO
LIN_BOOT=${LIN_BOOT:-uefi} LIN_DISK_IF=${LIN_DISK_IF:-virtio} LOOS_BOOT_OUT=$out LOOS_KVM=${LOOS_KVM:-auto} TIMEOUT=${TIMEOUT:-600} \
ROOTFS_BINS="$args $prof $prof/user.js /usr/lib64/firefox /usr/lib64/firefox/firefox /etc/fonts /usr/share/fonts/adwaita-sans-fonts /usr/share/fonts/google-noto-vf /usr/share/glib-2.0/schemas /usr/share/icons/Adwaita /usr/lib64/gdk-pixbuf-2.0 /usr/libexec/glycin-loaders /usr/share/glycin-loaders /usr/share/mime /usr/bin/bash /usr/share/xkeyboard-config-2 /usr/lib64/libgtk-3.so.0 ${LIN_FILES:-}" \
    "$here/lin_dyn_test.sh" "@$args"
