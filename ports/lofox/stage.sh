#!/usr/bin/env bash
# Stage LoFox (Firefox/Gecko + LoOS defaults) into a Linux-root tree.
#
#   stage.sh <destdir> [host-firefox-dir]   assemble destdir/usr/... ready to
#                                           ship in a Lin rootfs / ISO payload
#   stage.sh --check                        validate the LoFox sources only
#
# The Firefox payload is copied, never committed to this repo: LoOS ships its
# own build (see mozconfig.loos) or a host-installed Firefox on dev machines.
# LoFox files (policies, prefs, launcher, start page) come from ports/lofox/.
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)

check() {
    python3 -c 'import json,sys; json.load(open(sys.argv[1]))' "$here/distribution/policies.json" \
        || { echo "stage.sh: distribution/policies.json is not valid JSON" >&2; exit 1; }
    for f in defaults/pref/lofox.js distribution/distribution.ini home.html lofox desktop/lofox.desktop; do
        [ -s "$here/$f" ] || { echo "stage.sh: missing ports/lofox/$f" >&2; exit 1; }
    done
    grep -q 'toolkit.telemetry.enabled", false' "$here/defaults/pref/lofox.js" \
        || { echo "stage.sh: telemetry-off pref missing from lofox.js" >&2; exit 1; }
    grep -q '"DisableTelemetry": true' "$here/distribution/policies.json" \
        || { echo "stage.sh: DisableTelemetry missing from policies.json" >&2; exit 1; }
    echo "lofox sources ok"
}

if [ "${1:-}" = "--check" ]; then check; exit 0; fi

dest=${1:?usage: stage.sh <destdir> [host-firefox-dir]}
srcff=${2:-/usr/lib64/firefox}
[ -x "$srcff/firefox" ] || { echo "stage.sh: no Firefox payload at $srcff/firefox" >&2; exit 1; }
check

ffver=$("$srcff/firefox" --version 2>/dev/null | head -1 || echo unknown)
mkdir -p "$dest/usr/lib64" "$dest/usr/bin" "$dest/usr/share/lofox" "$dest/usr/share/applications"

# Firefox payload (distribution defaults of the host build are replaced below).
# -L: dereference symlinks — staging targets may be exFAT (the DATA drive),
# which cannot hold them; real copies also keep the tar builder simple.
if [ ! -x "$dest/usr/lib64/firefox/firefox" ]; then
    cp -aL "$srcff" "$dest/usr/lib64/firefox"
fi
install -m 644 "$here/distribution/distribution.ini" "$dest/usr/lib64/firefox/distribution.ini"
mkdir -p "$dest/usr/lib64/firefox/distribution" "$dest/usr/lib64/firefox/defaults/pref"
install -m 644 "$here/distribution/policies.json" "$dest/usr/lib64/firefox/distribution/policies.json"
install -m 644 "$here/defaults/pref/lofox.js" "$dest/usr/lib64/firefox/defaults/pref/lofox.js"

install -m 755 "$here/lofox" "$dest/usr/bin/lofox"
install -m 644 "$here/home.html" "$dest/usr/share/lofox/home.html"
install -m 644 "$here/desktop/lofox.desktop" "$dest/usr/share/applications/lofox.desktop"

printf 'lofox-staged %s from %s\n' "$ffver" "$srcff" > "$dest/usr/share/lofox/VERSION"
echo "LoFox staged at $dest ($ffver)"
