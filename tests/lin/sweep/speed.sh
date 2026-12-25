#!/bin/bash
# What everyday work takes, in milliseconds: the same programs on a real Linux and on LoOS (boot/lin_speed_test.sh).
export HOME=/tmp/speed LANG=C.UTF-8; rm -rf $HOME; mkdir -p $HOME; cd $HOME
work() {   # name, command: the best of three
    local n=$1 best=999999999 a b d; shift
    for _ in 1 2 3; do a=$(date +%s%N); "$@" > /dev/null 2>&1 || { echo "speed $n failed"; return; }; b=$(date +%s%N); d=$(( (b - a) / 10000 )); [ $d -lt $best ] && best=$d; done
    printf 'speed %-14s %8d.%02d ms\n' "$n" $((best / 100)) $((best % 100))
}
python3 -c 'import random; random.seed(1); open("data","wb").write(bytes(random.choices(b"abcdefgh \n", k=24_000_000)))'
mkdir tree; for i in {1..40}; do mkdir tree/$i; for j in {1..25}; do echo "file $i $j" > tree/$i/$j.txt; done; done
work programs bash -c 'for i in {1..150}; do /usr/bin/true; done'
work shell bash -c 'for ((i = 0; i < 200000; i++)); do x=$((x + i)); done'
work pipeline bash -c 'cat data | grep a | sort -S 200M | uniq -c | wc -l'
work copy_files bash -c 'cp -r tree t2 && find t2 -type f | wc -l && rm -rf t2'
work grep_tree bash -c 'grep -r nothing tree data; true'
work tar_gzip bash -c 'tar cf - tree data | gzip -1 > out.gz'
work python_start python3 -c 'import json, re, subprocess, http.client, decimal'
work python_loop python3 -c 'print(sum(i * i % 7 for i in range(2_000_000)))'
work python_files python3 -c 'import os, sqlite3
c = sqlite3.connect("db" + str(os.getpid())); c.execute("create table t(a, b)")
for k in range(20):
    c.executemany("insert into t values(?, ?)", [(i, str(i)) for i in range(2000)]); c.commit()
print(c.execute("select count(*) from t where b like \"%9%\"").fetchone())'
work threads python3 -c 'import hashlib, concurrent.futures as f
d = open("data", "rb").read()
with f.ThreadPoolExecutor(4) as p: print(list(p.map(lambda i: hashlib.sha512(d).hexdigest(), range(12))))'
[ -x /usr/bin/node ] && work node_start node -e 'let s = 0; for (let i = 0; i < 3e7; i++) s += i % 7; console.log(s)'
[ -x /usr/bin/ffmpeg ] && work video ffmpeg -v error -f lavfi -i testsrc2=size=1280x720:rate=30 -t 3 -c:v libvpx-vp9 -deadline realtime -cpu-used 8 -threads 4 -f null -
echo "speed done"
