#!/bin/bash
# bubblewrap as GTK's image loaders and Flatpak use it
B="bwrap --unshare-all --die-with-parent --chdir / --ro-bind /usr /usr --dev /dev --ro-bind-try /etc/ld.so.cache /etc/ld.so.cache --ro-bind-try /nix/store /nix/store --tmpfs /tmp-home --tmpfs /tmp-run --clearenv --setenv HOME /tmp-home --symlink /usr/lib /lib --symlink /usr/lib64 /lib64 --symlink /usr/bin /bin"
bad=0; t() { local want=$1 got; shift; got=$("$@" 2>&1); [ "$got" = "$want" ] || { bad=1; echo "bwrap: got '$got' not '$want' from: ${*: -1}"; }; }
t hello $B /usr/bin/echo hello
t "bin dev etc lib lib64 tmp-home tmp-run usr" $B /usr/bin/bash -c 'echo $(ls /)'
t none $B /usr/bin/bash -c 'cat /etc/passwd /home/user/.bashrc 2>/dev/null || echo none'
t readonly $B /usr/bin/bash -c 'touch /usr/x 2>/dev/null || echo readonly'
t written $B /usr/bin/bash -c 'echo written > /tmp-home/f && cat /tmp-home/f'
t gone /usr/bin/bash -c '[ -e /tmp-home/f ] && echo there || echo gone'
t 2 $B --proc /proc /usr/bin/bash -c 'echo $$'
t 2 $B --proc /proc /usr/bin/bash -c 'p=(/proc/[0-9]*); echo ${#p[@]}'
t 1234 $B --uid 1234 /usr/bin/id -u
t 7 /usr/bin/bash -c "$B /usr/bin/bash -c 'exit 7'; echo \$?"
[ $bad = 0 ] && echo "bwrap: all ok"
exit $bad
