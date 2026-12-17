#!/usr/bin/env python3
"""Compare normalized VKTEST lines from the Linux oracle (real libvulkan +
lavapipe) and the LoOS VM (loos-winrt vulkan-1.dll). One line per test number.

Required set: 01-22, 25 and 26-80 must match exactly. Tests 23 (cooperative matrix:
lavapipe reports no FP32 KHR cooperative-matrix shape and rejects the pipeline)
and 24 (mesh shaders: lavapipe faults executing the mesh pipeline) are bonus:
reported, but excluded from the pass criterion because the oracle itself
cannot run them.

usage: vkcmp_compare.py oracle.txt loos.txt   (exit 0 iff all required match)
"""
import re
import sys

REQUIRED = list(range(1, 23)) + [25] + list(range(26, 111))
BONUS = [23, 24]


def parse(path):
    out = {}
    for line in open(path, encoding="utf-8", errors="replace"):
        m = re.match(r"VKTEST (\d+) (\S+) (.*)$", line.rstrip("\r\n"))
        if m:
            out[int(m.group(1))] = (m.group(2), m.group(3).strip())
    return out


def main():
    oracle, loos = parse(sys.argv[1]), parse(sys.argv[2])
    ok = True
    for n in REQUIRED:
        o, l = oracle.get(n), loos.get(n)
        match = o is not None and o == l
        ok &= match
        print(f"{'PASS' if match else 'FAIL'} {n:02d} oracle={o} loos={l}")
    for n in BONUS:
        o, l = oracle.get(n), loos.get(n)
        tag = "same" if o is not None and o == l else "differs (oracle-limited)"
        print(f"bonus {n:02d} [{tag}] oracle={o} loos={l}")
    passed = sum(1 for n in REQUIRED if oracle.get(n) is not None and oracle.get(n) == loos.get(n))
    print(f"{passed}/{len(REQUIRED)} required tests match")
    return 0 if ok else 1


if __name__ == "__main__":
    sys.exit(main())
