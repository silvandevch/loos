#!/usr/bin/env python3
"""The desktop stays quick while something slow goes on: loads a page from a server that takes its time and copies a large
file in Files, moves the pointer and types meanwhile, and asks LoOS for its longest desktop step (`loos threads`).

    python3 tests/boot/responsive_qemu.py [processors [page] [copy]]   (default 4 and both; LOOS_BOOT_OUT: where to build)
"""
import http.server
import os
import re
import socket
import subprocess
import sys
import tarfile
import tempfile
import threading
import time

ROOT = os.path.abspath(os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", ".."))
sys.path.insert(0, os.path.join(ROOT, "boot", "tools"))
from qemu_drive import Vm  # noqa: E402

CPUS = sys.argv[1] if len(sys.argv) > 1 else "4"
PARTS = sys.argv[2:] or ["page", "copy"]
LIMIT_US = int(os.environ.get("LIMIT_US", "50000"))
MB = 300
PAGE = b"<html><head><title>Slow</title></head><body><h1>It came</h1>" + b"<p>word word word</p>" * 2000 + b"</body></html>"
asked = []


class Slow(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        asked.append(self.path)
        time.sleep(4)
        self.send_response(200)
        self.send_header("Content-Length", str(len(PAGE)))
        self.end_headers()
        try:
            for i in range(0, len(PAGE), 4000):
                self.wfile.write(PAGE[i:i + 4000])
                self.wfile.flush()
                time.sleep(0.2)
            asked.append("sent " + self.path)
        except OSError:
            asked.append("dropped " + self.path)

    def log_message(self, *a):
        pass


def main():
    out = os.environ.get("LOOS_BOOT_OUT", os.path.join(ROOT, "build", "responsive"))
    os.makedirs(out, exist_ok=True)
    tar = os.path.join(out, "files.tar")
    if not os.path.exists(tar):
        with tempfile.NamedTemporaryFile(dir=out) as f, tarfile.open(tar, "w", format=tarfile.USTAR_FORMAT) as t:
            for _ in range(MB):
                f.write(os.urandom(1 << 20))
            f.flush()
            t.add(f.name, arcname="home/user/Big/aaa.bin")
    server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Slow)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    img = subprocess.check_output([os.path.join(ROOT, "boot", "uefi", "build.sh"), out, "--module", "initrd=" + tar, "--cmdline", "console=ttyS0"], text=True, stderr=subprocess.DEVNULL).strip().splitlines()[-1]
    accel = subprocess.check_output([os.path.join(ROOT, "scripts", "qemu-accel.sh"), "args"], text=True).strip()
    fw = os.environ.get("OVMF_CODE", "/usr/share/edk2/ovmf/OVMF_CODE.fd")
    vm = Vm(["-vga", "std", "-smp", CPUS, "-m", "3G", "-bios", fw, "-drive", "file=%s,format=raw,if=virtio,snapshot=on" % img, "-nic", "user,model=e1000", "-no-reboot"], accel=accel)
    bad = []

    def check(ok, what):
        print(("ok   " if ok else "FAIL ") + what, flush=True)
        if not ok:
            bad.append(what)

    def ask():
        """What `loos threads` says, typed into the desktop's own terminal's twin, the serial console."""
        before = vm.serial().count("main loop:")
        ser.sendall(b"loos threads\r")
        for _ in range(100):
            text = vm.serial()
            if text.count("main loop:") > before:
                time.sleep(0.2)
                part = vm.serial().rsplit("processors:", 1)[1]
                return part, int(re.search(r"longest (\d+) us", part)[1])
            time.sleep(0.1)
        return "", 10 ** 9

    def fidget(seconds):
        """Moves the pointer and types, as somebody who does not wait would."""
        end, i = time.time() + seconds, 0
        while time.time() < end:
            i += 1
            vm.hmp("mouse_move %d %d" % ((9, 5) if i % 40 < 20 else (-9, -5)), delay=0.01)

    try:
        ser = vm.console()
        check(vm.wait("desktop: running", 90) and vm.wait("net: ping gateway", 30), "the desktop is up, with a network")
        time.sleep(3)
        ask()
        fidget(3)
        text, quiet = ask()
        print("     at rest: longest step %d us" % quiet)

        if "page" in PARTS:
            url = "10.0.2.2:%d" % server.server_port
            vm.keys("meta_l", gap=0.7)
            vm.text("browser", gap=0.1)
            vm.keys("ret", gap=1.5)
            vm.keys("ctrl-l", gap=0.3)
            for ch in "http://" + url + "/a":
                vm.hmp("sendkey " + {":": "shift-semicolon", "/": "slash", ".": "dot"}.get(ch, ch))
            ask()
            vm.keys("ret", gap=0.1)
            fidget(3)
            text, step = ask()
            check(asked == ["/a"] and "web page" in text, "a page is loading in a thread of its own")
            check(step < LIMIT_US, "loading: longest step %d us" % step)
            vm.shot(os.path.join(out, "loading.ppm"))
            for _ in range(100):
                if "sent /a" in asked:
                    break
                fidget(0.3)
            time.sleep(1.5)
            text, step = ask()
            check("sent /a" in asked and "web page" not in text, "the page came")
            check(step < LIMIT_US, "receiving and laying it out: longest step %d us" % step)
            vm.shot(os.path.join(out, "loaded.ppm"))
            vm.keys("ctrl-r", gap=1.0)
            vm.keys("esc", gap=1.0)
            text, _ = ask()
            check("web page" not in text, "Esc stops loading")

        if "copy" in PARTS:
            vm.keys("meta_l", gap=0.7)
            vm.text("files", gap=0.1)
            vm.keys("ret", gap=1.5)
            # It opens on the home folder with the first entry, the folder with the large file, under the cursor.
            vm.keys("ctrl-c", gap=0.3)
            ask()
            vm.keys("ctrl-v", gap=0.0)
            text, copying = "", 0
            seen = False
            for i in range(60):
                fidget(0.4)
                text, step = ask()
                copying = max(copying, step)
                if "thread files" in text:
                    if not seen:
                        vm.shot(os.path.join(out, "copying.ppm"))
                    seen = True
                elif seen or i > 8:
                    break
            check(seen, "a copy of %d MB runs in a thread of its own" % MB)
            check(copying < LIMIT_US, "copying: longest step %d us" % copying)
            vm.shot(os.path.join(out, "copied.ppm"))
        check("panic" not in vm.serial() and "STOP" not in vm.serial(), "no crash")
        print(text)
    finally:
        vm.close()
        open(os.path.join(out, "serial.log"), "w").write(vm.serial())
        server.shutdown()
    print("responsive test " + ("FAILED: " + "; ".join(bad) if bad else "ok"))
    return 1 if bad else 0


if __name__ == "__main__":
    sys.exit(main())
