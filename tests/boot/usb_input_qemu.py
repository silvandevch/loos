#!/usr/bin/env python3
"""Boots the desktop with a USB keyboard and mouse and no i8042, so PS/2 cannot be what delivers input.
Opens Notepad from Start, types into it and saves a screenshot to look at.

    tests/boot/usb_input_qemu.py IMAGE OUTDIR      # IMAGE from boot/uefi/build.sh, cmdline "console=ttyS0"

Passes when the kernel saw USB keyboard and mouse input and the screen changed with the typed text."""
import os, socket, struct, subprocess, sys, tempfile, time, zlib

image, out = sys.argv[1], sys.argv[2]
os.makedirs(out, exist_ok=True)
log = os.path.join(out, "serial.log")
open(log, "w").close()
sock = os.path.join(tempfile.mkdtemp(prefix="loos-usb."), "mon")
accel = os.environ.get("QEMU_ACCEL", "-enable-kvm -cpu host").split()
q = subprocess.Popen(["qemu-system-x86_64", *accel, "-machine", "pc,i8042=off", "-m", "2G", "-smp", "1", "-vga", "std",
                      "-display", os.environ.get("QEMU_DISPLAY", "gtk"), "-serial", "file:" + log, "-nic", "none",
                      "-bios", os.environ.get("OVMF_CODE", "/usr/share/edk2/ovmf/OVMF_CODE.fd"),
                      "-drive", f"file={image},format=raw,if=virtio", "-device", "qemu-xhci",
                      "-device", "usb-kbd", "-device", "usb-mouse", "-monitor", f"unix:{sock},server,nowait"])


def serial():
    return open(log, errors="replace").read()


def wait_for(text, secs):
    end = time.time() + secs
    while text not in serial():
        if time.time() > end or q.poll() is not None:
            sys.exit(f"FAIL: no '{text}' on serial\n{serial()[-2000:]}")
        time.sleep(0.2)


def hmp(cmd, pause=0.12):
    mon.sendall((cmd + "\n").encode())
    time.sleep(pause)
    mon.recv(65536)


def shot(name):
    ppm = os.path.join(out, name + ".ppm")
    hmp("screendump " + os.path.abspath(ppm), 1.0)
    data = open(ppm, "rb").read()
    magic, size, _, pix = data.split(b"\n", 3)
    assert magic == b"P6"
    w, h = map(int, size.split())
    raw = b"".join(b"\0" + pix[y * w * 3:(y + 1) * w * 3] for y in range(h))
    chunk = lambda t, d: struct.pack(">I", len(d)) + t + d + struct.pack(">I", zlib.crc32(t + d))
    open(os.path.join(out, name + ".png"), "wb").write(b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", struct.pack(">IIBBBBB", w, h, 8, 2, 0, 0, 0))
                                                       + chunk(b"IDAT", zlib.compress(raw)) + chunk(b"IEND", b""))
    os.remove(ppm)
    return pix


KEYS = {" ": "spc", "\n": "ret", ".": "dot", ",": "comma", "-": "minus"}


def type_text(s):
    for c in s:
        hmp("sendkey " + (KEYS.get(c) or ("shift-" + c.lower() if c.isupper() else c)))


try:
    wait_for("desktop: running", 90)
    mon = socket.socket(socket.AF_UNIX)
    mon.connect(sock)
    time.sleep(1)
    mon.recv(65536)
    hmp("sendkey meta_l", 1.0)
    type_text("notepad\n")
    time.sleep(2)
    before = shot("1-notepad")
    type_text("Typed on a USB keyboard 123.")
    time.sleep(1)
    after = shot("2-typed")
    for _ in range(6):
        hmp("mouse_move -60 -40")
    hmp("mouse_button 1")
    hmp("mouse_button 0")
    time.sleep(1)
    shot("3-mouse")
    wait_for("input: keyboard works", 5)
    wait_for("input: mouse works", 5)
    assert before != after, "typing changed nothing on screen"
    print("usb input test: serial ok, look at", out + "/2-typed.png")
finally:
    q.kill()
