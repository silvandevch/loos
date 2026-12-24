#!/usr/bin/env bash
# Builds the compatibility-layer file systems the boot media carries (shared by ./loos qemu and ./loos install-iso):
#   compat-modules.sh OUTDIR   -> prints "winroot=OUTDIR/winroot.tar" and "initrd=OUTDIR/initrd.tar" (one per line)
# winroot: Windows/System32 PE images for the Windows layer (loos-winrt).
# initrd:  the compat runtime's root (Programs volume in Files): Linux root (/bin, /etc), macOS programs and .app
#          bundles for Prism, Windows programs, and with LOOS_WINE=1 Wine itself. Prism samples are skipped with a
#          warning when the Mach-O toolchain is missing.
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd); root=$here/..
out=${1:?output dir}; mkdir -p "$out"
winrt=$out/winroot.tar; linrt=$out/initrd.tar
python3 - "$root" "$winrt" <<'PY'
import os, sys, tarfile
root, dst = sys.argv[1:3]
with tarfile.open(dst, "w", format=tarfile.USTAR_FORMAT) as t:
    for d in ("Windows", "Windows/System32", "Windows/Fonts", "Users", "Users/user"):
        i = tarfile.TarInfo(d); i.type = tarfile.DIRTYPE; i.mode = 0o755; t.addfile(i)
    for src in ("tests/win/hello_gui.exe", "apps/loos-notepad/notepad.exe", "apps/loos-cmd/cmd.exe", "tests/win/nettest.exe",
                "tests/win/selftest.exe", "tests/win/threads.exe", "tests/win/seh.exe", "tests/win/testdll.dll",
                "apps/calc/LoCalc.exe", "apps/loos-taskmgr/taskmgr.exe"):
        if os.path.exists(f"{root}/{src}"):
            t.add(f"{root}/{src}", arcname=f"Windows/System32/{os.path.basename(src)}")
    fonts = f"{root}/branding/assets/fonts"   # open fonts for DirectWrite/GDI (Inter, Liberation)
    for f in sorted(os.listdir(fonts)):
        if f.endswith(".ttf"):
            t.add(f"{fonts}/{f}", arcname=f"Windows/Fonts/{f}")
PY
cc=(clang --target=x86_64-linux-gnu -static -nostdlib -O2 -ffreestanding -fno-stack-protector -fno-pic -mno-red-zone)
"${cc[@]}" "$root/tests/lin/lbox.c" -o "$out/lbox"
"${cc[@]}" -I"$root/src/lin" "$root/tests/lin/gui.c" "$root/tests/lin/looswin_client.c" -o "$out/gui"
# The initrd is the compat runtime's root: the Programs volume in Files, where a double-click starts Linux,
# Windows (Wine) and macOS (Prism) programs. Built by lin-rootfs.sh (shared libraries, links, /etc).
# Toolchain output goes to a local temporary folder: linkers wrote broken files on the exFAT data drive.
work=$(mktemp -d); trap 'rm -rf "$work"' EXIT
# A shell in the compat root: the Store's Winget/Flathub installer scripts and user scripts need
# one, and it costs a few hundred KB next to the GUI runtimes.
"${cc[@]}" "$root/tools/loos-bind.c" -o "$out/loos-bind"
items=("$out/lbox=/bin/lbox" "$out/gui=/bin/gui" "/usr/bin/bash" "/usr/bin/sh" "/usr/bin/env" "/usr/bin/mkdir" "/usr/bin/readlink"
       "$out/loos-bind=/usr/bin/loos-bind")
# Terminal descriptions for programs run in the Store's terminal (TERM=linux).
for t in /usr/share/terminfo/l/linux /usr/share/terminfo/x/xterm; do [ -e "$t" ] && items+=("$t"); done
printf 'LoOS says hello from the initrd\n' > "$work/motd"; items+=("$work/motd=/etc/motd")
# The libraries the Store's apt installs expect the Linux layer to supply (loos-pkgd BASE_PACKAGES, plus
# the glibc parts beside libc itself).
for l in libm.so.6 libmvec.so.1 libdl.so.2 libpthread.so.0 librt.so.1 libutil.so.1 libresolv.so.2 libnss_files.so.2 libnss_dns.so.2 \
         libgcc_s.so.1 libstdc++.so.6 libz.so.1 libssl.so.3 libcrypto.so.3 libcrypt.so.1 libselinux.so.1 libpcre2-8.so.0 \
         libacl.so.1 libattr.so.1 libcap.so.2 libcom_err.so.2 libkeyutils.so.1 liblz4.so.1 libzstd.so.1; do
    [ -e "/usr/lib64/$l" ] && items+=("/usr/lib64/$l")
done
if bash "$root/tests/prism/build.sh" "$work/prism" >"$out/prism-build.log" 2>&1; then
    for a in x86_64 arm64; do
        for p in hello objc cf; do items+=("$work/prism/${p}_$a=/bin/mac_${p}_$a"); done
        items+=("$work/prism/Found_$a.app=/Applications/Found_$a.app")
    done
else
    echo "compat-modules: macOS samples skipped (Mach-O toolchain missing, see $out/prism-build.log)" >&2
fi
# Windows programs (double-click them in Files > Programs > home > Windows Programs). They run on Wine, which
# is ~0.8 GB staged: LOOS_WINE=1 ships it (and needs that much more guest memory); without it they cannot start.
for src in apps/loos-notepad/notepad.exe apps/loos-cmd/cmd.exe apps/calc/LoCalc.exe apps/loos-taskmgr/taskmgr.exe tests/win/hello_gui.exe; do
    [ -e "$root/$src" ] && items+=("$root/$src=/home/Windows Programs/$(basename "$src")")
done
if [ "${LOOS_WINE:-0}" = 1 ]; then
    while IFS= read -r w; do items+=("$w"); done < <(bash "$root/tools/wine-runtime.sh" "$root/out/wine")
fi
# LoFox (Firefox/Gecko with LoOS defaults, ports/lofox) is pre-installed in the
# Programs volume, so ./loos qemu boots with a real browser in Start and in
# Files > Programs > usr/bin/lofox. LOOS_LOFOX=0 skips it (a few hundred MB);
# LOFOX_FIREFOX_DIR picks the Firefox payload (default: the host install).
rm -f "$out/lofox-present"
if [ "${LOOS_LOFOX:-1}" != 0 ]; then
    lofoxstage=${LOOS_BUILD:-$HOME/.cache/loos-build}/lofox-stage
    if [ ! -x "$lofoxstage/usr/lib64/firefox/firefox" ]; then
        if bash "$root/ports/lofox/stage.sh" "$lofoxstage" ${LOFOX_FIREFOX_DIR:-} >"$out/lofox-stage.log" 2>&1; then
            :
        else
            echo "compat-modules: LoFox skipped (no Firefox payload; see $out/lofox-stage.log)" >&2
        fi
    fi
    if [ -x "$lofoxstage/usr/lib64/firefox/firefox" ]; then
        seed="$lofoxstage/home-user/.config/lofox/profile"
        mkdir -p "$seed"
        # The staged copy is kept between builds; its settings are the ones of now.
        sed 's/^pref(/user_pref(/' "$root/ports/lofox/defaults/pref/lofox.js" > "$work/user.js"
        cmp -s "$work/user.js" "$seed/user.js" || cp "$work/user.js" "$seed/user.js"
        cmp -s "$root/ports/lofox/defaults/pref/lofox.js" "$lofoxstage/usr/lib64/firefox/defaults/pref/lofox.js" ||
            install -m 644 "$root/ports/lofox/defaults/pref/lofox.js" "$lofoxstage/usr/lib64/firefox/defaults/pref/lofox.js"
        items+=("$lofoxstage/usr/lib64/firefox=/usr/lib64/firefox"
                "$lofoxstage/usr/bin/lofox=/usr/bin/lofox"
                "$lofoxstage/usr/share/lofox=/usr/share/lofox"
                "$lofoxstage/usr/share/applications/lofox.desktop=/usr/share/applications/lofox.desktop"
                "$lofoxstage/home-user=/home/user")
        # Desktop data Firefox's toolkit needs (same set the Lin app tests stage).
        for p in /usr/lib64/libgtk-3.so.0 /usr/lib64/gdk-pixbuf-2.0 /etc/fonts \
                 /usr/share/fonts/adwaita-sans-fonts /usr/share/fonts/google-noto-vf \
                 /usr/share/glib-2.0/schemas /usr/share/icons/Adwaita /usr/share/icons/hicolor \
                 /usr/libexec/glycin-loaders /usr/share/glycin-loaders /usr/share/mime \
                 /usr/share/xkeyboard-config-2; do
            [ -e "$p" ] && items+=("$p")
        done
        touch "$out/lofox-present"
    fi
fi
bash "$root/tools/lin-rootfs.sh" "$linrt" "${items[@]}" >/dev/null
echo "winroot=$winrt"
echo "initrd=$linrt"
