#!/bin/bash
# Flatpak itself, in LoOS: makes a runtime and an app, installs both, and runs the app in its sandbox.
export HOME=/tmp/fp XDG_DATA_HOME=/tmp/fp/.local/share; rm -rf $HOME; w=/tmp/fpw; rm -rf $w; mkdir -p $HOME $w/rt/files/{bin,lib64} $w/rt/usr $w/app/files/bin $w/app/export; cd $w
cp /usr/bin/bash rt/files/bin/sh; cp /usr/bin/{ls,cat,id,touch} rt/files/bin/
for l in $(ldd /usr/bin/bash /usr/bin/ls /usr/bin/cat /usr/bin/id | grep -o '/[^ ]*lib64/[^ )]*' | sort -u); do cp -L $l rt/files/lib64/; done
printf '[Runtime]\nname=org.test.Platform\nruntime=org.test.Platform/x86_64/1.0\nsdk=org.test.Platform/x86_64/1.0\n' > rt/metadata
printf '[Application]\nname=org.test.App\nruntime=org.test.Platform/x86_64/1.0\nsdk=org.test.Platform/x86_64/1.0\ncommand=hello\n[Context]\nshared=ipc;\n' > app/metadata
printf '#!/bin/sh\necho "in the sandbox: $(id -u) $(cat /app/note) $FLATPAK_ID"; [ -e /home/sweep ] && echo "sees the home folder"; touch /app/x 2>/dev/null && echo "changes itself"; exit 5\n' > app/files/bin/hello; chmod +x app/files/bin/hello; echo note > app/files/note
F="flatpak --user"; step() { echo "+ $*"; "$@" 2>&1 | tail -4; return ${PIPESTATUS[0]}; }
step flatpak build-export --disable-sandbox --runtime --files=files repo rt 1.0 && step flatpak build-export --disable-sandbox repo app stable && step $F remote-add --no-gpg-verify local $w/repo \
  && step $F install -y --noninteractive local org.test.Platform//1.0 && step $F install -y --noninteractive local org.test.App || exit 1
out=$($F run --no-documents-portal org.test.App 2>&1); c=$?; echo "$out"
[ $c = 5 ] && [ "$out" = "in the sandbox: $(id -u) note org.test.App" ] && echo "flatpak: all ok"
