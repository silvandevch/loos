#!/usr/bin/env bash
# Builds a Linux root filesystem tar for the LoOS Linux layer from host binaries and every shared library they need.
#   lin-rootfs.sh out.tar /usr/bin/echo /usr/bin/ls ...     (files land at the same path; /bin -> /usr/bin)
#   src=/dst                                                (a file or folder staged at another path)
#   ln:/dst=target                                          (a symbolic link)
set -euo pipefail
out=$1; shift
here=$(cd "$(dirname "$0")" && pwd)
# Rebuilding a multi-GB rootfs takes minutes: skip it when the arguments, every source file (path, size, mtime)
# and this script are what the existing tar was built from.
key=$( { printf '%s\n' "$@" "${LIN_MESA:-}" "x11=${LIN_X11:-}"; for b in "$@"; do case $b in ln:*) ;; *) find -L "${b%%=/*}" -printf '%p %s %T@\n' 2>/dev/null || true ;; esac; done
         cat "$0" "$here/xkb-keymap.py" "$here/bwrap-shim.sh" 2>/dev/null; } | md5sum | cut -d' ' -f1)
if [ -s "$out" ] && [ "$(cat "$out.key" 2>/dev/null)" = "$key" ]; then echo "$out: unchanged (cached)"; exit 0; fi
rm -f "$out.key"
stage=$(mktemp -d); trap 'rm -rf "$stage"' EXIT
add() {                         # copy a file (and its symlink target) keeping its path
    local f=$1; mkdir -p "$stage$(dirname "$f")"
    [ -e "$stage$f" ] || cp -pL "$f" "$stage$f"   # -p: programs key caches on mtimes (Wine fonts)
}
deps() { ldd "$1" 2>/dev/null | { grep -o '/[^ ]*' | sort -u | while read -r l; do [ -e "$l" ] && add "$l"; done || true; } || true; }
# A directory argument is copied whole (minus tests, caches and site-packages); shared objects inside pull in their libraries.
for b in "$@"; do
    if [[ $b == ln:/* ]]; then
        l=${b#ln:}; dst=${l%%=*}; mkdir -p "$stage$(dirname "$dst")"; ln -sfn "${l#*=}" "$stage$dst"
        continue
    fi
    if [[ $b == *=/* ]]; then
        src=${b%%=/*}; dst=/${b#*=/}; mkdir -p "$stage$(dirname "$dst")"
        if [ -d "$src" ]; then mkdir -p "$stage$dst"; tar -C "$src" --hard-dereference -cf - . | tar -C "$stage$dst" -xf -; else cp -pL "$src" "$stage$dst"; fi
        find "$src" -type f \( -name '*.so*' -o -perm -u+x \) | while read -r s; do if head -c4 "$s" | grep -q ELF; then deps "$s"; fi; done
        continue
    fi
    if [ -d "$b" ]; then
        mkdir -p "$stage$b"
        tar -C "$b" --hard-dereference --exclude=test --exclude=tests --exclude=__pycache__ --exclude=site-packages --exclude=idlelib --exclude=tkinter -cf - . | tar -C "$stage$b" -xf -
        find "$b" -type f \( -name '*.so*' -o -perm -u+x \) -not -path '*/site-packages/*' | while read -r s; do deps "$s"; done
    else
        add "$b"; deps "$b"
    fi
done
# Mesa's drivers for the GPU LoOS offers (LIN_MESA=1): loaded by name, so no program lists them.
if [ -n "${LIN_MESA:-}" ]; then
    for f in /usr/lib64/{dri/virtio_gpu_dri.so,dri/libdril_dri.so,dri/swrast_dri.so,dri/kms_swrast_dri.so,libEGL.so.1,libEGL_mesa.so.0,libGL.so.1,libGLX.so.0,libGLX_mesa.so.0,libGLESv2.so.2,libgbm.so.1,gbm/dri_gbm.so,libdrm.so.2,libvulkan.so.1,libvulkan_virtio.so} \
             /usr/share/glvnd/egl_vendor.d/50_mesa.json /usr/share/vulkan/icd.d/virtio_icd.x86_64.json /usr/share/drirc.d/00-mesa-defaults.conf; do
        [ -e "$f" ] && { add "$f"; deps "$f"; }
    done
fi
# The X server for programs that know only X11 (LIN_X11=1): LoOS starts it when the first one connects.
if [ -n "${LIN_X11:-}" ] && [ -x /usr/bin/Xwayland ] && [ -x /usr/bin/xkbcomp ]; then
    for f in /usr/bin/Xwayland /usr/bin/xkbcomp; do add "$f"; deps "$f"; done
    mkdir -p "$stage/usr/share/X11/xkb"; tar -C "$(realpath /usr/share/X11/xkb)" --hard-dereference -cf - . | tar -C "$stage/usr/share/X11/xkb" -xf -
fi
# Sound: ALSA's own configuration, and LoOS's card for everything (libasound converts what the card does not play itself). The
# host's would send it to a sound server that is not there.
if [ -e "$stage/usr/lib64/libasound.so.2" ] || [ -e "$stage/lib64/libasound.so.2" ]; then
    for f in /usr/share/alsa/alsa.conf /usr/share/alsa/cards/aliases.conf /usr/share/alsa/pcm/*.conf /usr/share/alsa/ctl/default.conf; do [ -e "$f" ] && add "$f"; done
    mkdir -p "$stage/etc"
    printf 'pcm.!default { type plug slave.pcm "hw:0,0" }\nctl.!default { type hw card 0 }\n' > "$stage/etc/asound.conf"
fi
# HTTPS in browsers: NSS loads its cryptography and the list of certificate authorities by name.
if [ -e "$stage/usr/lib64/libnss3.so" ] || [ -e "$stage/lib64/libnss3.so" ]; then
    for f in /usr/lib64/{libsoftokn3,libfreebl3,libfreeblpriv3}.{so,chk} /usr/lib64/libnssckbi.so /usr/share/pki/ca-trust-source/ca-bundle.trust.p11-kit; do
        [ -e "$f" ] && { add "$f"; deps "$f"; }
    done
fi
add /lib64/ld-linux-x86-64.so.2
[ -d /usr/lib/locale/C.utf8 ] && { mkdir -p "$stage/usr/lib/locale"; cp -rL /usr/lib/locale/C.utf8 "$stage/usr/lib/locale/"; }   # LANG=C.UTF-8: without it programs print ? for every other character
for l in bin sbin lib; do [ -e "$stage/$l" ] || ln -s "usr/$l" "$stage/$l"; done   # merged-/usr layout
# Files staged below /bin itself make it a folder of its own: what is in /usr/bin is there too (scripts want /bin/sh).
if [ -d "$stage/bin" ] && [ ! -L "$stage/bin" ]; then
    for f in "$stage"/usr/bin/*; do n=$(basename "$f"); [ -e "$stage/bin/$n" ] || ln -s "../usr/bin/$n" "$stage/bin/$n"; done
fi
mkdir -p "$stage/usr/bin"; [ -e "$stage/usr/sbin" ] || ln -s bin "$stage/usr/sbin"
mkdir -p "$stage/usr/share/loos"
# Sandboxes: GTK decodes every icon in one. The stand-in runs things without, where this machine has no bubblewrap.
if [ -x /usr/bin/bwrap ]; then
    [ -e "$stage/usr/bin/bwrap" ] || { add /usr/bin/bwrap; deps /usr/bin/bwrap; }
elif [ -e "$stage/usr/bin/bash" ] || [ -e "$stage/bin/bash" ]; then
    install -m 755 "$here/bwrap-shim.sh" "$stage/usr/bin/bwrap"; add /usr/bin/env
fi
python3 "$here/xkb-keymap.py" > "$stage/usr/share/loos/keymap.xkb" || rm -f "$stage/usr/share/loos/keymap.xkb"   # wl_keyboard keymap
mkdir -p "$stage/etc" "$stage/tmp" "$stage/dev/shm" "$stage/proc" "$stage/home" "$stage/run"
echo "loos" > "$stage/etc/hostname"
printf 'root:x:0:0:root:/root:/bin/sh\nuser:x:1000:1000:user:/home/user:/bin/sh\n' > "$stage/etc/passwd"
printf 'root:x:0:\nuser:x:1000:\n' > "$stage/etc/group"
printf 'nameserver 10.0.2.3\n' > "$stage/etc/resolv.conf"
printf '127.0.0.1 localhost loos\n::1 localhost loos\n' > "$stage/etc/hosts"   # its own name must not need the network
printf 'hosts: files dns\npasswd: files\ngroup: files\n' > "$stage/etc/nsswitch.conf"
for ca in /etc/pki/tls/certs/ca-bundle.crt /etc/pki/ca-trust/extracted/pem/tls-ca-bundle.pem /etc/ssl/certs/ca-certificates.crt; do [ -e "$ca" ] && { mkdir -p "$stage$(dirname "$ca")"; cp -L "$ca" "$stage$ca"; }; done
tar --format=ustar --hard-dereference --owner=0 --group=0 --numeric-owner -C "$stage" -cf "$out" .
echo "$key" > "$out.key"
echo "$out: $(tar -tf "$out" | wc -l) entries, $(du -h "$out" | cut -f1)"
