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
ff=$dest/usr/lib64/firefox
[ -x "$srcff/firefox" ] || [ -x "$ff/firefox" ] || { echo "stage.sh: no Firefox payload at $srcff/firefox" >&2; exit 1; }
check

mkdir -p "$dest/usr/lib64" "$dest/usr/bin" "$dest/usr/share/lofox" "$dest/usr/share/applications"

# Firefox payload (distribution defaults of the host build are replaced below). A tree that is kept between builds gets
# the host's Firefox again when that is another one.
# -L: dereference symlinks — staging targets may be exFAT (the DATA drive),
# which cannot hold them; real copies also keep the tar builder simple.
if [ -x "$srcff/firefox" ] && { [ ! -x "$ff/firefox" ] || ! cmp -s "$srcff/application.ini" "$ff/application.ini"; }; then
    rm -rf "$ff.new"; cp -aL "$srcff" "$ff.new"
    rm -rf "$ff"; mv "$ff.new" "$ff"
fi
# Everything of LoFox itself is brought up to date every time; what did not change is not touched (-C), so that a file
# system made from the tree is not made again for nothing.
mkdir -p "$ff/distribution" "$ff/defaults/pref"
install -C -m 644 "$here/distribution/distribution.ini" "$ff/distribution.ini"
install -C -m 644 "$here/distribution/policies.json" "$ff/distribution/policies.json"
install -C -m 644 "$here/defaults/pref/lofox.js" "$ff/defaults/pref/lofox.js"

install -C -m 755 "$here/lofox" "$dest/usr/bin/lofox"
install -C -m 644 "$here/home.html" "$dest/usr/share/lofox/home.html"
install -C -m 644 "$here/desktop/lofox.desktop" "$dest/usr/share/applications/lofox.desktop"

ffver="Firefox $(sed -n 's/^Version=//p' "$ff/application.ini" | head -1)"
note="lofox-staged $ffver from $srcff"
[ "$(cat "$dest/usr/share/lofox/VERSION" 2>/dev/null)" = "$note" ] || echo "$note" > "$dest/usr/share/lofox/VERSION"
echo "LoFox staged at $dest ($ffver)"
