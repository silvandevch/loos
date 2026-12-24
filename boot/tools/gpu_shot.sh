#!/usr/bin/env bash
# A picture of the screen when the GPU shows it (LOOS_GPU=1): QEMU's own `screendump` cannot see that. LoOS keeps a copy in
# memory when it was started with `loos.gpushot`.
#   gpu_shot.sh MONITOR-SOCKET LOG OUT.png
read -r at size < <(grep -a "copy of the screen" "$2" | tail -1 | sed 's/.*at \(0x[0-9a-f]*\), \([0-9]*x[0-9]*\).*/\1 \2/')
[ -n "$at" ] || { echo "no copy of the screen (loos.gpushot)" >&2; exit 1; }
rm -f "$3" "$3.raw"
echo "pmemsave $at $(( ${size%x*} * ${size#*x} * 4 )) \"$3.raw\"" | socat - "UNIX-CONNECT:$1" >/dev/null 2>&1
sleep 0.5
ffmpeg -v error -y -f rawvideo -pix_fmt bgr0 -s "$size" -i "$3.raw" "$3"; rm -f "$3.raw"
