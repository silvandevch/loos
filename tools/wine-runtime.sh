#!/usr/bin/env bash
# Stages LoOS's Windows runtime for the Linux layer: the host's Wine (WoW64 build, so 32-bit programs need no
# 32-bit Linux libraries) with DXVK/vkd3d-proton and Mesa's software Vulkan (lavapipe), stripped of debug info,
# plus a ready-made Wine prefix (C: drive and registry) so the first start does not spend minutes in wineboot.
#   wine-runtime.sh OUTDIR       -> prints the lin-rootfs.sh arguments (one per line) that ship it
# The stage is cached per Wine version in OUTDIR; WINE_I386=0 leaves out 32-bit Windows DLLs (~200 MB).
#
# Games: a DXVK release tree (x64/ + x32/) and a vkd3d-proton release tree (x64/ + x86/) are installed into the
# prefix as native DLLs with the matching DllOverrides. Point DXVK_DIR / VKD3D_DIR at them, or drop them in
# OUTDIR/dxvk and OUTDIR/vkd3d-proton. Wine Gecko is installed by default; Wine Mono is opt-in (WINE_MONO=1, needs
# an output volume that can hold Wine's '?' file names). The build never downloads anything (docs/LANGUAGE.md).
# Without a bundle the host Wine's own D3D stack is used: Fedora's wine-dxvk (D3D11/DXGI through Vulkan) is
# copied with the rest of the Wine tree, and D3D8/9/10 fall back to Wine's wined3d (OpenGL).
set -euo pipefail
out=${1:?output dir}
lib=/usr/lib64/wine-wow64/wine
[ -d "$lib/x86_64-windows" ] || { echo "wine-runtime: host Wine (WoW64 build) not found in $lib" >&2; exit 1; }

pick_dir() { for d in "$@"; do [ -d "$d" ] && { printf '%s' "$d"; return 0; }; done; return 1; }
dxvk=${DXVK_DIR:-}
[ -n "$dxvk" ] || dxvk=$(pick_dir "$out/dxvk" /usr/share/dxvk /usr/lib64/dxvk /usr/lib/dxvk /opt/dxvk || true)
vkd3d=${VKD3D_DIR:-}
[ -n "$vkd3d" ] || vkd3d=$(pick_dir "$out/vkd3d-proton" /usr/share/vkd3d-proton /usr/lib64/vkd3d-proton /usr/lib/vkd3d-proton /opt/vkd3d-proton || true)
# Which DLLs exist in a bundle decides the overrides, so verify the layout before caching it.
dxvk64=$(pick_dir "$dxvk/x64" "$dxvk/x86_64" || true); dxvk32=$(pick_dir "$dxvk/x32" "$dxvk/x86" "$dxvk/i386" || true)
vkd3d64=$(pick_dir "$vkd3d/x64" "$vkd3d/x86_64" || true); vkd3d32=$(pick_dir "$vkd3d/x86" "$vkd3d/x32" "$vkd3d/i386" || true)
if [ -n "$dxvk64" ] && [ ! -f "$dxvk64/d3d11.dll" ] && [ ! -f "$dxvk64/d3d9.dll" ]; then dxvk64=; fi
if [ -n "$vkd3d64" ] && [ ! -f "$vkd3d64/d3d12.dll" ]; then vkd3d64=; fi
if [ -n "$dxvk32" ] && [ -z "$(ls "$dxvk32"/*.dll 2>/dev/null | head -1)" ]; then dxvk32=; fi
if [ -n "$vkd3d32" ] && [ -z "$(ls "$vkd3d32"/*.dll 2>/dev/null | head -1)" ]; then vkd3d32=; fi
# Addon packages: Wine Mono (.NET launchers/games) and Wine Gecko (embedded browser control). MSIs are only
# used locally; the build never downloads them. Gecko is on by default; Mono is opt-in because Wine's MSI writes
# names containing '?' (invalid on exFAT/FAT output volumes) and most games ship their own .NET runtime.
mono_msi=${WINE_MONO_MSI:-}
[ -n "$mono_msi" ] || mono_msi=$(ls "$out"/addons/wine-mono-*.msi /usr/share/wine/mono/*.msi 2>/dev/null | tail -1 || true)
gecko_msis=$(ls /usr/share/wine/gecko/*.msi "$out"/addons/wine-gecko-*.msi 2>/dev/null | tr '\n' ' ' || true)
[ "${WINE_GECKO:-1}" = 1 ] || gecko_msis=
if [ "${WINE_MONO:-0}" = 1 ] && [ -n "$mono_msi" ]; then
    probe=$out/.wine-name-probe?
    if ! ( : > "$probe" ) 2>/dev/null; then
        echo "wine-runtime: skipping Mono: $out cannot hold the '?' names Wine's MSI writes" >&2
        mono_msi=
    fi
    rm -f "$probe"
else
    mono_msi=
fi
tag=$(printf '%s|%s|%s|%s|%s|%s' "${dxvk64:-}" "${dxvk32:-}" "${vkd3d64:-}" "${vkd3d32:-}" "${mono_msi:-}" "${gecko_msis:-}" | md5sum | cut -c1-8)
ver=$(wine64 --version 2>/dev/null || echo unknown)
ver=${ver//[^A-Za-z0-9.]/_}; stage=$out/wine-rt-$ver-i386${WINE_I386:-1}-$tag

# Install one D3D DLL set (names follow the upstream release) into a Windows directory of the prefix.
install_dlls() {
    local src=$1 dst=$2; shift 2
    [ -n "$src" ] && [ -d "$src" ] || return 1
    local got=1
    mkdir -p "$dst"
    for n in "$@"; do
        if [ -f "$src/$n" ]; then cp -pL "$src/$n" "$dst/$n"; got=0; fi
    done
    return $got
}

# DllOverrides: drop any previous section, then mark the installed D3D DLLs native. Done after the prefix is
# built, because wineboot rewrites user.reg and the overrides must survive it.
set_overrides() {
    local reg=$1; shift
    python3 - "$reg" "$@" <<'PY'
import sys
reg, names = sys.argv[1], sys.argv[2:]
names = list(dict.fromkeys(names))
with open(reg, encoding='utf-8', errors='surrogateescape') as f:
    lines = f.readlines()
out, skip = [], False
for line in lines:
    if line.startswith('['):
        skip = line.startswith('[Software\\\\Wine\\\\DllOverrides]')
        if skip:
            continue
    if not skip:
        out.append(line)
if names:
    out.append('\n[Software\\\\Wine\\\\DllOverrides] 1700000000\n')
    out.extend(f'"{n}"="native"\n' for n in names)
with open(reg, 'w', encoding='utf-8', errors='surrogateescape') as f:
    f.writelines(out)
PY
}

# A Direct3D section of its own: CSMT (Wine's multithreaded command stream) is a large win for D3D9/10 games.
set_direct3d() {
    local reg=$1
    grep -q '^\[Software\\\\Wine\\\\Direct3D\]' "$reg" && return 0
    printf '\n[Software\\\\Wine\\\\Direct3D] 1700000000\n"csmt"=dword:00000001\n' >> "$reg"
}

if [ ! -e "$stage/.done" ]; then
    rm -rf "$stage"; mkdir -p "$stage$lib" "$stage/usr/share/wine"
    archs="x86_64-windows x86_64-unix"; [ "${WINE_I386:-1}" = 1 ] && archs="$archs i386-windows"
    for a in $archs; do
        mkdir -p "$stage$lib/$a"
        for f in "$lib/$a"/*; do
            d=$stage$lib/$a/$(basename "$f")
            case $a in
                *-windows) x86_64-w64-mingw32-strip --strip-debug -o "$d" "$f" 2>/dev/null || cp -L "$f" "$d" ;;  # keeps the "Wine builtin DLL" stub
                *) cp -L "$f" "$d"; strip --strip-debug "$d" 2>/dev/null || true ;;
            esac
        done
    done
    cp -r /usr/share/wine/nls /usr/share/wine/fonts /usr/share/wine/wine.inf "$stage/usr/share/wine/"
    # Addons are installed into the prefix below from MSI packages (Gecko by default, Mono opt-in). They are not
    # copied into the stage share: the addon tree contains symlinks, and the stage lives on a file system
    # without symlink support.
    # The prefix belongs to the guest's only user (uid 1000, HOME=/home): created here with that name so the
    # profile folder is C:\users\user. Built in a temporary folder (OUTDIR may sit on a file system without
    # symbolic links, like exFAT); its links (dosdevices/c: -> ../drive_c, z: -> /) are recorded in links.txt
    # and recreated in the rootfs.
    tmp=$(mktemp -d); pfx=$tmp/.wine
    WINEPREFIX=$pfx USER=user WINEDEBUG=-all WINEDLLOVERRIDES="mscoree,mshtml=" DISPLAY= WAYLAND_DISPLAY= \
        timeout 300 wine64 wineboot -i >/dev/null 2>&1 || { echo "wine-runtime: wineboot failed" >&2; rm -rf "$tmp"; exit 1; }
    # Wine's addons are MSI packages; `wineboot -u` only prompts for downloads, so install them quietly here.
    # Mono runs .NET launchers/games; Gecko renders the embedded browser control. A failure is not fatal.
    for msi in "$mono_msi" $gecko_msis; do
        [ -n "$msi" ] && [ -f "$msi" ] || continue
        WINEPREFIX=$pfx USER=user WINEDEBUG=-all DISPLAY= WAYLAND_DISPLAY= \
            timeout 300 wine64 msiexec /i "$msi" /qn >/dev/null 2>&1 || echo "wine-runtime: addon $msi not installed" >&2
    done
    WINEPREFIX=$pfx wineserver -w
    # Replace addon symlinks with the files they point at: the stage and the guest rootfs are staged on a
    # file system without symbolic links, and a dangling Mono assembly is worse than a duplicated one.
    find "$pfx/drive_c/windows" -type l 2>/dev/null | while IFS= read -r l; do
        t=$(readlink -f "$l" 2>/dev/null) || { rm -f "$l"; continue; }
        if [ -f "$t" ]; then rm -f "$l"; cp -pL "$t" "$l"; else rm -f "$l"; fi
    done
    rm -rf "$pfx/drive_c/users/user/AppData/Local/Temp"/* 2>/dev/null || true
    # Wine copies its builtin DLLs into system32/syswow64: strip those too (Wine recognises them by the stub).
    find "$pfx/drive_c/windows" -type f \( -iname '*.dll' -o -iname '*.exe' -o -iname '*.drv' -o -iname '*.sys' \) \
        -exec x86_64-w64-mingw32-strip --strip-debug {} + 2>/dev/null || true
    # Only the prefix's own links ship (c: and z:); links into this host (its home folders, disks) become
    # plain folders or are dropped.
    (cd "$tmp" && find .wine -type l | while read -r l; do
        t=$(readlink "$l")
        case $t in
            /) echo "ln:/home/$l=/" ;;
            /*) case $l in */dosdevices/*) ;; *) mkdir -p "$stage/home/$l" ;; esac ;;
            *) echo "ln:/home/$l=$t" ;;
        esac
    done) > "$stage/links.txt"
    mkdir -p "$stage/home"; (cd "$tmp" && tar --exclude-from=<(find .wine -type l) -cf - .wine) | tar -C "$stage/home" -xf -
    # D3D overrides: DXVK for D3D8/9/10/11, vkd3d-proton for D3D12. Both are optional; without them Wine's own
    # stack is used. x32 lives in syswow64 for a WoW64 prefix, x64 in system32.
    win=$stage/home/.wine/drive_c/windows
    ov=
    install_dlls "$dxvk64" "$win/system32" d3d8.dll d3d9.dll d3d10core.dll d3d11.dll dxgi.dll && ov="$ov d3d8 d3d9 d3d10core d3d11 dxgi"
    install_dlls "$vkd3d64" "$win/system32" d3d12.dll d3d12core.dll && ov="$ov d3d12 d3d12core"
    if [ "${WINE_I386:-1}" = 1 ]; then
        install_dlls "$dxvk32" "$win/syswow64" d3d8.dll d3d9.dll d3d10core.dll d3d11.dll dxgi.dll && ov="$ov d3d8 d3d9 d3d10core d3d11 dxgi"
        install_dlls "$vkd3d32" "$win/syswow64" d3d12.dll d3d12core.dll && ov="$ov d3d12 d3d12core"
    fi
    # shellcheck disable=SC2086
    set_overrides "$stage/home/.wine/user.reg" $ov
    set_direct3d "$stage/home/.wine/user.reg"
    rm -rf "$tmp"
    touch "$stage/.done"
fi
# Wine's fonts keep their modification times (cp -a): the prefix's font cache is keyed by them, and without a
# match every process rescans all fonts. Re-copied each time so an older stage gets the times too.
cp -a /usr/share/wine/fonts "$stage/usr/share/wine/"
# Windows Runtime metadata: wine.inf registers it at every prefix update; without it setup retries forever.
cp -a /usr/share/wine/winmd "$stage/usr/share/wine/"
# The prefix records wine.inf's modification time; a different one makes every start redo the prefix setup.
cp -a /usr/share/wine/wine.inf "$stage/usr/share/wine/"
# Mesa's EGL (glvnd + the software rasterizer) is listed below: Wine's Wayland driver uses EGL for OpenGL.
# LoOS has no X server: tell Wine to use its Wayland driver (it otherwise tries X11 first, and explorer's
# desktop never comes up, so every GUI program keeps starting another explorer.exe).
reg=$stage/home/.wine/user.reg
grep -q '^\[Software\\\\Wine\\\\Drivers\]' "$reg" || printf '\n[Software\\\\Wine\\\\Drivers] 1700000000\n"Graphics"="wayland"\n' >> "$reg"
# Sound goes to LoOS's card through ALSA; there is no PulseAudio to look for first.
grep -q '^"Audio"=' "$reg" || sed -i 's/^"Graphics"="wayland"$/&\n"Audio"="alsa"/' "$reg"
cat <<EOF
/usr/bin/wine64
/usr/bin/wineserver
ln:/usr/bin/wine=wine64
$stage$lib=$lib
$stage/usr/share/wine=/usr/share/wine
$stage/home/.wine=/home/.wine
/usr/lib64/libvulkan.so.1
/usr/lib64/libvulkan_lvp.so
/usr/share/vulkan/icd.d/lvp_icd.x86_64.json
/usr/lib64/libvulkan_virtio.so
/usr/share/vulkan/icd.d/virtio_icd.x86_64.json
/usr/lib64/libEGL.so.1
/usr/lib64/libEGL_mesa.so.0
/usr/share/glvnd/egl_vendor.d
/usr/lib64/libgbm.so.1
/usr/lib64/gbm
/usr/lib64/dri/swrast_dri.so
/usr/lib64/dri/kms_swrast_dri.so
EOF
cat "$stage/links.txt"
