#!/usr/bin/env python3
"""A Bluetooth adapter in software for testing LoOS, with a heart rate sensor and a lamp near it. It touches no radio.

QEMU plugs it in over the usbredir protocol:
    fake_dongle.py SOCKET &
    qemu ... -chardev socket,id=bt,path=SOCKET -device usb-redir,chardev=bt
Every command and request is printed. boot/run-desktop.sh does this with LOOS_BLUETOOTH=fake.
"""
import os, selectors, socket, struct, sys, time

MAC = bytes.fromhex("100000000e57")[::-1]          # on the wire the last byte comes first
SENSOR, LAMP = bytes.fromhex("c41122334455")[::-1], bytes.fromhex("c4aabbccddee")[::-1]
DEVICE = bytes([18, 1, 0, 2, 0xe0, 1, 1, 64, 0x12, 0x0a, 1, 0, 0, 1, 0, 0, 0, 1])
CONFIG = bytes([9, 2, 39, 0, 1, 1, 0, 0xc0, 0, 9, 4, 0, 0, 3, 0xe0, 1, 1, 0,
                7, 5, 0x81, 3, 16, 0, 1, 7, 5, 0x02, 2, 64, 0, 0, 7, 5, 0x82, 2, 64, 0, 0])
CAPS = 1 << 1 | 1 << 4 | 1 << 5 | 1 << 6

def say(*a):
    print(f"{time.monotonic() - T0:7.2f}", *a, flush=True)
T0 = time.monotonic()

class Peer:
    """A device: attributes by handle as [type, value, ...]."""
    def __init__(s, addr, name, services, appearance):
        s.addr, s.name, s.appearance, s.services, s.attrs, s.ends = addr, name, appearance, [x[0] for x in services], {}, {}
        h = 1
        for uuid, chars in services:
            first = h; s.attrs[h] = [0x2800, struct.pack("<H", uuid)]; h += 1
            for cu, props, value in chars:
                s.attrs[h] = [0x2803, struct.pack("<BHH", props, h + 1, cu)]; s.attrs[h + 1] = [cu, value]; h += 2
                if props & 0x10:
                    s.attrs[h] = [0x2902, b"\0\0"]; h += 1
            s.ends[first] = h - 1
    def advert(s):
        d = bytes([2, 1, 6, 1 + 2 * len(s.services), 3]) + b"".join(struct.pack("<H", u) for u in s.services) + bytes([len(s.name) + 1, 9]) + s.name.encode()
        return bytes([2, 1, 0, 1]) + s.addr + bytes([len(d)]) + d + struct.pack("b", -58)
    def att(s, a):
        op, h = a[0], struct.unpack_from("<H", a, 1)[0] if len(a) > 2 else 0
        def none(code): return struct.pack("<BBHB", 1, op, h, code)
        if op == 2: return struct.pack("<BH", 3, 185)
        if op in (4, 8, 0x10):
            end = struct.unpack_from("<H", a, 3)[0]; found = [(k, v) for k, v in sorted(s.attrs.items()) if h <= k <= end]
            if op == 4: return b"\x05\x01" + b"".join(struct.pack("<HH", k, v[0]) for k, v in found[:4]) if found else none(10)
            want = struct.unpack_from("<H", a, 5)[0]; found = [(k, v) for k, v in found if v[0] == want]
            if not found: return none(10)
            if op == 8: k, v = found[0]; return bytes([9, len(v[1]) + 2]) + struct.pack("<H", k) + v[1]
            return b"\x11\x06" + b"".join(struct.pack("<HH", k, s.ends[k]) + v[1] for k, v in found[:3])
        v = s.attrs.get(h)
        if not v: return none(1)
        if op == 0x0a: return b"\x0b" + v[1][:184]
        if op == 0x0c: return b"\x0d" + v[1][struct.unpack_from("<H", a, 3)[0]:][:184]
        if op in (0x12, 0x52):
            v[1] = a[3:]; say(f"{s.name}: {v[0]:04x} is now {v[1].hex()}")
            return b"\x13" if op == 0x12 else None
        return None if op == 0x1e else none(6)

PEERS = [Peer(SENSOR, "LoOS Heart", [(0x180d, [(0x2a37, 0x10, b"\0\x48"), (0x2a38, 2, b"\x01")]), (0x180f, [(0x2a19, 2, b"\x5a")])], 0x341),
         Peer(LAMP, "LoOS Lamp", [(0xffe5, [(0xffe9, 0x0e, b"\xff\xff\xff")])], 0)]

class Dongle:
    def __init__(s, c):
        s.c, s.buf, s.ids64, s.events, s.data, s.reads, s.on, s.scan, s.link, s.at, s.beat = c, b"", False, [], [], [], False, False, None, 0, 60
        s.partial, s.eid, s.inquiry = b"", 0, 0
        ty = [255] * 32; mp = [0] * 32; iv = [0] * 32; ty[0] = ty[16] = 0
        for i, t, m in ((17, 3, 16), (2, 2, 64), (18, 2, 64)): ty[i], mp[i] = t, m
        iv[17] = 1
        s.put(0, 0, b"LoOS test dongle".ljust(64, b"\0") + struct.pack("<I", CAPS), small=True)
        s.hello = lambda: (s.put(5, 0, bytes(ty) + bytes(iv) + bytes(32) + struct.pack("<32H", *mp)),
                           s.put(4, 0, struct.pack("<I", 1) + bytes(32) + bytes([0xe0] + [0] * 31) + bytes([1] + [0] * 31) * 2),
                           s.put(1, 0, struct.pack("<BBBBHHH", 1, 0xe0, 1, 1, 0x0a12, 1, 0x100)))
    def put(s, t, i, body, small=False):
        s.c.sendall(struct.pack("<II" + ("Q" if s.ids64 and not small else "I"), t, len(body), i) + body)
    def feed(s, b):
        s.buf += b
        while True:
            n = 16 if s.ids64 else 12
            if len(s.buf) < n: return
            t, l = struct.unpack_from("<II", s.buf); i = struct.unpack_from("<Q" if s.ids64 else "<I", s.buf, 8)[0]
            if len(s.buf) < n + l: return
            body, s.buf = s.buf[n:n + l], s.buf[n + l:]; s.packet(t, i, body)
    def packet(s, t, i, b):
        if t == 0:
            s.ids64 = len(b) >= 68 and bool(struct.unpack_from("<I", b, 64)[0] & CAPS & 1 << 5); s.hello()
        elif t == 6: s.put(8, i, bytes([0, b[0]]))
        elif t == 7: s.put(8, i, b"\0\1")
        elif t == 9: s.put(11, i, bytes([0, b[0], b[1]]))
        elif t == 10: s.put(11, i, bytes([0, b[0], 0]))
        elif t == 15: s.on = True; s.put(17, i, bytes([0, b[0]])); s.flush()
        elif t == 16: s.on = False; s.put(17, i, bytes([0, b[0]]))
        elif t == 21: s.reads = [r for r in s.reads if r[0] != i]
        elif t == 3: s.events, s.data, s.reads, s.scan, s.link = [], [], [], False, None
        elif t == 100:
            ep, rq, rt, _, val, idx, ln = struct.unpack_from("<BBBBHHH", b); out = b""
            if rt == 0x20: s.command(b[10:])
            elif (rt, rq) == (0x80, 6): out = {1: DEVICE, 2: CONFIG}.get(val >> 8, b"")[:ln]
            stall = (rt, rq) == (0x80, 6) and not out
            s.put(100, i, struct.pack("<BBBBHHH", ep, rq, rt, 4 if stall else 0, val, idx, len(out) if rt & 0x80 else ln) + out)
        elif t == 101:
            ep, _, ln, st, hi = struct.unpack_from("<BBHIH", b)
            if ep & 0x80: s.reads.append((i, ln)); s.flush()
            else: s.put(101, i, struct.pack("<BBHIH", ep, 0, ln, st, hi)); s.acl(b[10:])
    def flush(s):
        while s.on and s.events:
            e = s.events.pop(0); s.put(103, s.eid, struct.pack("<BBH", 0x81, 0, len(e)) + e); s.eid += 1
        while s.reads and s.data:
            (i, ln), d = s.reads.pop(0), s.data.pop(0)
            if len(d) > ln: s.data.insert(0, d[ln:])
            s.put(101, i, struct.pack("<BBHIH", 0x82, 0, len(d[:ln]), 0, 0) + d[:ln])
    def event(s, code, p):
        e = bytes([code, len(p)]) + p; s.events += [e[k:k + 16] for k in range(0, len(e), 16)]; s.flush()
    def command(s, c):
        op, p = struct.unpack_from("<H", c)[0], c[3:]; say(f"command {op:04x} {p.hex()}")
        done = lambda r=b"": s.event(0x0e, b"\1" + c[:2] + b"\0" + r)
        started = lambda st=0: s.event(0x0f, bytes([st, 1]) + c[:2])
        if op == 0x1009: done(MAC)
        elif op == 0x2002: done(struct.pack("<HB", 27, 4))
        elif op == 0x0c03: s.scan, s.link = False, None; done()
        elif op == 0x200c: s.scan = bool(p[0]); done()
        elif op == 0x0401: started(); s.inquiry = time.monotonic() + 5
        elif op == 0x200d:
            started(); s.link = next((x for x in PEERS if x.addr == p[6:12]), None)
            if s.link: say(f"connected to {s.link.name}"); s.event(0x3e, b"\1\0\x40\0\0\1" + s.link.addr + struct.pack("<HHHB", 24, 0, 500, 0))
        elif op == 0x0406: started(); say("disconnected"); s.link = None; s.event(5, b"\0\x40\0" + p[2:3])
        else: done()
    def send(s, att):
        b = struct.pack("<HH", len(att), 4) + att
        s.data += [struct.pack("<HH", 0x40 | (0x2000 if k == 0 else 0x1000), len(b[k:k + 27])) + b[k:k + 27] for k in range(0, len(b), 27)]; s.flush()
    def acl(s, d):
        h, ln = struct.unpack_from("<HH", d); s.partial = d[4:4 + ln] if h >> 12 & 3 != 1 else s.partial + d[4:4 + ln]
        s.event(0x13, b"\1\x40\0\1\0")
        if s.link and len(s.partial) >= 4 and len(s.partial) >= 4 + struct.unpack_from("<H", s.partial)[0]:
            a, s.partial = s.partial[4:], b""; r = s.link.att(a); say(f"{s.link.name}: {a.hex()} -> {r.hex() if r else '-'}")
            if r: s.send(r)
    def tick(s):
        if s.inquiry and time.monotonic() > s.inquiry: s.inquiry = 0; s.event(1, b"\0")
        if time.monotonic() - s.at < 0.5: return
        s.at = time.monotonic()
        if s.scan:
            for p in PEERS:
                if p is not s.link: s.event(0x3e, p.advert())
        if s.link:
            for h, v in s.link.attrs.items():
                if v[0] == 0x2902 and v[1][0] & 1: s.beat = 60 + (s.beat - 59) % 40; s.send(struct.pack("<BHBB", 0x1b, h - 1, 0, s.beat))

def main():
    path = sys.argv[1]
    if os.path.exists(path): os.unlink(path)
    l = socket.socket(socket.AF_UNIX); l.bind(path); l.listen(1); say("waiting for QEMU")
    c, _ = l.accept(); os.unlink(path); say("plugged in"); d = Dongle(c); c.settimeout(None)
    sel = selectors.DefaultSelector(); sel.register(c, selectors.EVENT_READ)
    while True:
        if sel.select(0.1):
            b = c.recv(65536)
            if not b: return say("unplugged")
            d.feed(b)
        d.tick()
main()
