#!/usr/bin/env bash
# User files survive restarts and power cuts. Everything runs in QEMU (KVM when there is one) on one kernel build:
#   install    UEFI install; then, on the installed disk, files are made, edited, moved and deleted through the backend of
#              Files (loos.files=) and by a Linux program; after a restart both must see the same, correct state.
#   desktop    files are changed through Files only, with no program running; the power is cut 3 s later.
#   app        UEFI install; an app is installed the way the Store does it (Ubuntu's `hello`, from the real archive: needs
#              the internet, else the case is skipped); after a restart it must be in Start and run; removed, it stays gone.
#   kill       a Linux program writes and syncs; QEMU is killed at random times. Each time the volume must pass
#              `btrfs check`, hold every file whole, and hold what was synced.
#   log        the same writes, recorded by QEMU (blklogwrites) and replayed to 200 points: what was flushed plus any
#              part of what was not.
#   boot/fs_persist_test.sh [outdir] [case ...]        Env: KILLS=12, CUTS=200, OVMF_CODE
set -u
here=$(cd "$(dirname "$0")" && pwd); root=$here/..
out=${1:-$root/out/fs-persist}; [ $# -gt 0 ] && shift
cases=${*:-install desktop app kill log}
fw=${OVMF_CODE:-/usr/share/edk2/ovmf/OVMF_CODE.fd}
[ -r "$fw" ] || { echo "OVMF not found ($fw): skipping"; exit 77; }
for t in btrfs sgdisk mcopy python3 qemu-system-x86_64; do command -v $t >/dev/null || { echo "missing $t: skipping"; exit 77; }; done
mkdir -p "$out"; out=$(cd "$out" && pwd)
accel=$(bash "$root/scripts/qemu-accel.sh" args)
uuid=5ca1ab1e0000000000000000f5c4ec4e
fail() { echo "FAIL $*"; exit 1; }

cat > "$out/state.sh" <<'G'
#!/usr/bin/bash
cd /home/user
for f in a b m README.txt Desktop/Welcome.txt link d/deep /usr/share/base; do
  if [ -e $f ]; then read -r l < $f; echo "LIN $f: $l"; else echo "LIN $f: absent"; fi
done
[ -e m ] && exit
echo "and linux" >> a; echo linux > b; mv b m; rm Desktop/Welcome.txt /usr/share/base; ln -s a link
mkdir d; echo x > /tmp/scratch; mv /tmp/scratch d/deep; echo gone > /tmp/gone
echo "LIN changed"
G
cat > "$out/work.sh" <<'G'
#!/usr/bin/bash
mkdir -p /home/user/w; cd /home/user/w; read -r n < last; n=${n:-0}
while :; do
  n=$((n+1)); printf -v pad '%*s' $((n*7919%4000)) ''
  echo "${pad// /$n }$n end" > new; mv new f$((n%9))
  [ $((n%4)) = 0 ] && rm -f f$(((n+3)%9))
  [ $((n%5)) = 0 ] && { echo $n > last; sync; echo "LIN synced $n"; }
done
G
echo base > "$out/base"
echo "deb https://archive.ubuntu.com/ubuntu noble main" > "$out/sources.list"
bins=(bash cat mv rm ln mkdir sync); bash "$root/tools/lin-rootfs.sh" "$out/rootfs.tar" "${bins[@]/#//usr/bin/}" "$out/state.sh=/usr/bin/s.sh" "$out/work.sh=/usr/bin/w.sh" "$out/base=/usr/share/base" "$out/sources.list=/etc/apt/sources.list" ln:/usr/bin/sh=bash >/dev/null || fail "rootfs"
media=$(bash "$root/boot/uefi/build.sh" "$out" --module "initrd=$out/rootfs.tar" --cmdline "x" 2>"$out/build.log") || { tail -20 "$out/build.log"; fail "build"; }

# The kernel command line of a disk image. The loader takes at most about 240 characters.
setcmd() {
    [ ${#2} -lt 200 ] || fail "command line too long: $2"
    local at=$(( $(sgdisk -i 1 "$1" | awk '/First sector:/ {print $3}') * 512 ))
    mcopy -o -i "$1@@$at" ::/LOOS/BOOT.CFG "$1.cfg" && sed -i "s|^cmdline=.*|cmdline=$2|" "$1.cfg" && mcopy -o -i "$1@@$at" "$1.cfg" ::/LOOS/BOOT.CFG || fail "BOOT.CFG"
}
qemu() { qemu-system-x86_64 $accel -display "${QEMU_DISPLAY:-gtk}" -vga std -m 2G -nic none -serial "file:$1" -bios "$fw" "${@:2}" -device isa-debug-exit,iobase=0xf4,iosize=0x04 -no-reboot >/dev/null 2>&1; }
ahci() { echo "-device ich9-ahci,id=a0 -device ide-hd,drive=data,bus=a0.0 -drive $1,if=none,id=data"; }
need() { for w in "${@:2}"; do grep -aqF -- "$w" "$1" || { grep -aE '^(install|vfs|persist|files|LIN|compat|desktop)|panic|PANIC' "$1" | tail -40; fail "$1: missing '$w'"; }; done; }
clean() { btrfs check --check-data-csum "$1" > "$1.check" 2>&1 || { cat "$1.check"; fail "btrfs check $1"; }; }

# Installs LoOS on $1/disk.img; then `boot N` starts that disk and logs to $1/N.log. $2: the network card, if any.
installed() {
    d=$1; nic=${2:-}; mkdir -p "$d"
    cp --sparse=always "$media" "$d/media.img"; rm -f "$d"/*.log "$d/disk.img"; truncate -s 3G "$d/disk.img"
    disk=$(ahci "file=$d/disk.img,format=raw,cache=unsafe")   # QEMU is not killed here
    setcmd "$d/media.img" "console=ttyS0 installer installer.auto=1 installer.auto.bytes=$((3 << 30)) loos.test"
    timeout 200 bash -c "$(declare -f qemu); accel='$accel' fw='$fw'; qemu '$d/0.log' -drive file=$d/media.img,format=raw,if=virtio $disk"
    need "$d/0.log" "install: ok (verified)"
    boot() { timeout 90 bash -c "$(declare -f qemu); accel='$accel' fw='$fw'; qemu '$d/$1.log' $disk $nic"; }
}
case_install() {
    installed "$out/install"
    local base="console=ttyS0 loos.test loos.settest=ui.night=0 loos.open=/usr/bin/s.sh"
    setcmd "$d/disk.img" "$base loos.files=write:/home/user/a:desk,rm:/home/user/README.txt,cat:/usr/share/base,cp:/etc/hostname:/home/user/h"
    boot 1; need "$d/1.log" "vfs: system volume mounted" "a:desk = ok" "README.txt = ok" "base = ok base" "h = ok" "LIN a: desk" "LIN README.txt: absent" "LIN /usr/share/base: base" "LIN changed" "compat: program ended, status 0"
    part() { local s n; s=$(sgdisk -i 2 "$d/disk.img" | awk '/First sector:/ {print $3}'); n=$(sgdisk -i 2 "$d/disk.img" | awk '/Partition size:/ {print $3}'); dd if="$d/disk.img" of="$d/part.img" bs=1M iflag=skip_bytes,count_bytes skip=$((s*512)) count=$((n*512)) conv=sparse status=none; clean "$d/part.img"; }
    part
    setcmd "$d/disk.img" "$base loos.files=cat:/home/user/a,cat:/home/user/m,cat:/home/user/README.txt,cat:/home/user/h,cat:/tmp/gone"
    boot 2; need "$d/2.log" "cat:/home/user/a = ok desk" "cat:/home/user/m = ok linux" "README.txt = no" "cat:/tmp/gone = no" \
        "LIN a: desk" "LIN b: absent" "LIN m: linux" "LIN README.txt: absent" "LIN Desktop/Welcome.txt: absent" "LIN link: desk" "LIN d/deep: x" "LIN /usr/share/base: absent"
    part; rm -rf "$d/files"; mkdir "$d/files"; btrfs restore -S "$d/part.img" "$d/files" >/dev/null 2>&1
    [ "$(cat "$d/files/home/user/a")" = $'desk\nand linux' ] || [ "$(cat "$d/files/home/user/a")" = "deskand linux" ] || fail "another btrfs reader sees: $(cat "$d/files/home/user/a")"
    echo "ok install: files correct after a restart, from Files, from Linux programs and for btrfs restore"
}

case_app() {
    curl -sfI -m 15 https://archive.ubuntu.com/ubuntu/dists/noble/InRelease >/dev/null || { echo "SKIP app: archive.ubuntu.com cannot be reached"; return; }
    installed "$out/app" "-nic user,model=e1000"
    local base="console=ttyS0 loos.test loos.settest=ui.night=0" run=/programs/var/lib/loos-apps/hello.tty.sh
    setcmd "$d/disk.img" "$base loos.files=app:hello,install:hello"
    boot 1; need "$d/1.log" "vfs: system volume mounted" "app:hello = no" "install:hello = ok hello"
    setcmd "$d/disk.img" "$base loos.files=app:hello loos.open=$run"
    boot 2; need "$d/2.log" "app:hello = ok $run" "Hello, world!" "compat: program ended, status 0"
    setcmd "$d/disk.img" "$base loos.files=remove:hello"
    boot 3; need "$d/3.log" "remove:hello = ok"
    setcmd "$d/disk.img" "$base loos.files=app:hello,cat:/usr/bin/hello"
    boot 4; need "$d/4.log" "vfs: system volume mounted" "app:hello = no" "cat:/usr/bin/hello = no"
    echo "ok app: an app from the Store is in Start and runs after a restart; removed, it stays gone"
}

# Every file whole; the newest at least $3.
cat > "$out/whole.py" <<'P'
import os, subprocess, sys, tempfile
def whole(img, synced):
    with tempfile.TemporaryDirectory(dir=os.path.dirname(img)) as d:
        subprocess.run(["btrfs", "restore", img, d], check=True, capture_output=True)
        top, w = 0, d + "/home/user/w"
        for f in os.listdir(w) if os.path.isdir(w) else []:
            t = open(f"{w}/{f}").read()
            if f == "new": continue
            if f == "last": last = int(t or 0); assert last <= synced or synced < 0 or last % 5 == 0; continue
            words = t.split(); n = int(words[0])
            assert t.endswith(" end\n") and set(words[:-1]) == {str(n)} and len(words) == n * 7919 % 4000 + 2 and f == f"f{n % 9}", (img, f, n, len(words))
            top = max(top, n)
        assert top >= synced, (img, "newest", top, "synced", synced)
        return top
if __name__ == "__main__": print(whole(sys.argv[1], int(sys.argv[2])))
P
volume() { rm -f "$1"; truncate -s 1G "$1"; bash "$root/boot/modtool.sh" mkfs "$1" $uuid || fail "format"; }

case_desktop() {
    local d=$out/desktop n k pid; mkdir -p "$d"; cp --sparse=always "$media" "$d/boot.img"; volume "$d/data.img"
    local f=("write:/home/user/n:one,mkdir:/home/user/dir,cp:/etc/hostname:/home/user/dir/h,rm:/home/user/README.txt" "cat:/home/user/n,cat:/home/user/dir/h,cat:/home/user/README.txt,write:/home/user/n:two" "cat:/home/user/n")
    for k in 0 1 2; do
        setcmd "$d/boot.img" "console=ttyS0 loos.data=$uuid loos.files=${f[$k]}"; rm -f "$d/$k.log"
        qemu-system-x86_64 $accel -display "${QEMU_DISPLAY:-gtk}" -vga std -m 2G -nic none -serial "file:$d/$k.log" -bios "$fw" -drive "file=$d/boot.img,format=raw,if=virtio" $(ahci "file=$d/data.img,format=raw") >/dev/null 2>&1 &
        pid=$!; for n in $(seq 600); do grep -aqs "desktop: running" "$d/$k.log" && break; sleep 0.1; done
        sleep 3; kill -9 $pid; wait $pid 2>/dev/null
        need "$d/$k.log" "vfs: system volume mounted" "desktop: running"; clean "$d/data.img"
    done
    need "$d/0.log" "n:one = ok" "dir/h = ok" "README.txt = ok"
    need "$d/1.log" "cat:/home/user/n = ok one" "cat:/home/user/dir/h = ok" "cat:/home/user/README.txt = no" "n:two = ok"
    need "$d/2.log" "cat:/home/user/n = ok two"
    echo "ok desktop: changes made in Files are on the disk 3 s later"
}

one_kill_line() {   # line number, kills: one volume through several power cuts
    local d=$out/kill$1 last=0 k n log; mkdir -p "$d"; cp --sparse=always "$media" "$d/boot.img"; volume "$d/data.img"
    setcmd "$d/boot.img" "console=ttyS0 loos.data=$uuid loos.open=/usr/bin/w.sh"
    for k in $(seq "$2"); do
        log=$d/$k.log; rm -f "$log"
        qemu-system-x86_64 $accel -display "${QEMU_DISPLAY:-gtk}" -vga std -m 2G -nic none -serial "file:$log" -bios "$fw" -drive "file=$d/boot.img,format=raw,if=virtio,snapshot=on" $(ahci "file=$d/data.img,format=raw") >/dev/null 2>&1 &
        local pid=$!
        for n in $(seq 600); do grep -aqs "LIN synced" "$log" && break; sleep 0.1; done
        sleep "$(( RANDOM % 3 )).$(( RANDOM % 1000 ))"
        kill -9 $pid; wait $pid 2>/dev/null
        need "$log" "vfs: system volume mounted" "LIN synced"
        last=$(grep -a "LIN synced" "$log" | grep -aoE 'synced [0-9]+.?$' | tail -1 | tr -dc 0-9)
        clean "$d/data.img"; n=$(python3 "$out/whole.py" "$d/data.img" "$last") || fail "kill $1.$k"
        echo "   kill $1.$k: synced $last, newest $n"
    done
}
case_kill() {
    local kills=${KILLS:-12} pids=() i
    for i in 1 2 3; do ( one_kill_line $i $((kills / 3)) ) & pids+=($!); done
    for i in "${pids[@]}"; do wait $i || fail "kill"; done
    echo "ok kill: $((kills / 3 * 3)) power cuts"
}

cat > "$out/replay.py" <<'P'
import multiprocessing, os, random, struct, subprocess, sys
from concurrent.futures import ProcessPoolExecutor
sys.path.insert(0, os.path.dirname(sys.argv[0]))
from whole import whole
base, log, cuts, jobs = sys.argv[1], sys.argv[2], int(sys.argv[3]), 4
f = open(log, "rb"); magic, version, count, ss = struct.unpack("<QQQI", f.read(28)); assert magic == 0x6a736677736872
events, at = [], ss
for _ in range(count):
    f.seek(at); sector, n, flags, _ = struct.unpack("<QQQQ", f.read(32)); at += ss
    events.append((sector * ss, at, 0 if flags & 4 else n * ss, flags)); at += 0 if flags & 4 else n * ss
def run(job):
    rnd, src, img = random.Random(job), open(log, "rb"), f"{base}.{job}"
    subprocess.run(["cp", "--sparse=always", base, img], check=True); disk = open(img, "r+b", buffering=0); done = newest = 0
    def data(e): src.seek(e[1]); return src.read(e[2])
    def put(at, b): disk.seek(at); disk.write(b)
    for c in range(job, cuts, jobs):
        cut = min(count, count * c // cuts + rnd.randrange(count // cuts + 1))
        flushed = max((i for i in range(done, cut) if events[i][3] & 1), default=done)   # writes before a flush are safe
        for e in events[done:flushed]: put(e[0], data(e))
        done, undo = max(done, flushed), []
        late = [(e[0] + o, b[o:o + 4096]) for e in events[done:cut] if e[2] for b in [data(e)] for o in range(0, len(b), 4096) if rnd.random() < 0.5]
        rnd.shuffle(late)
        for a, b in late: disk.seek(a); undo.append((a, disk.read(len(b)))); put(a, b)
        r = subprocess.run(["btrfs", "check", "--check-data-csum", img], capture_output=True, text=True)
        assert r.returncode == 0, f"cut {cut} of {count}: {r.stdout}{r.stderr}"
        newest = max(newest, whole(img, newest if not late else 0) if c % 8 < 4 else 0)
        for a, b in reversed(undo): put(a, b)
    disk.close(); os.remove(img); return newest
with ProcessPoolExecutor(jobs, multiprocessing.get_context("fork")) as p: tops = list(p.map(run, range(jobs)))
print(f"   {count} disk requests, {sum(e[3] & 1 for e in events)} flushes, newest file {max(tops)}")
P
case_log() {
    local d=$out/log; mkdir -p "$d"; cp --sparse=always "$media" "$d/boot.img"; volume "$d/data.img"; cp --sparse=always "$d/data.img" "$d/base.img"; rm -f "$d/w.log" "$d/s.log"; truncate -s 0 "$d/w.log"
    setcmd "$d/boot.img" "console=ttyS0 loos.data=$uuid loos.open=/usr/bin/w.sh"
    qemu-system-x86_64 $accel -display "${QEMU_DISPLAY:-gtk}" -vga std -m 2G -nic none -serial "file:$d/s.log" -bios "$fw" -drive "file=$d/boot.img,format=raw,if=virtio,snapshot=on" \
        $(ahci "driver=blklogwrites,file.driver=file,file.filename=$d/data.img,log.driver=file,log.filename=$d/w.log") > "$d/qemu.log" 2>&1 &
    local pid=$! n
    for n in $(seq 600); do grep -aqs "LIN synced" "$d/s.log" && break; kill -0 $pid 2>/dev/null || { cat "$d/qemu.log"; fail "qemu"; }; sleep 0.1; done
    sleep 10; kill $pid; wait $pid 2>/dev/null
    need "$d/s.log" "vfs: system volume mounted" "LIN synced"
    python3 "$out/replay.py" "$d/base.img" "$d/w.log" "${CUTS:-200}" || fail "replay"
    echo "ok log: ${CUTS:-200} replayed power cuts"
}

pids=(); for c in $cases; do ( case_$c ) > "$out/$c.out" 2>&1 & pids+=($!); done
bad=0; i=0; for c in $cases; do wait "${pids[$i]}" || bad=1; cat "$out/$c.out"; i=$((i+1)); done
[ $bad = 0 ] && echo "fs_persist ok"; exit $bad
