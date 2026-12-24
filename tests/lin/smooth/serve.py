#!/usr/bin/env python3
"""Serves the smoothness page and prints what it reports.  serve.py PORT DIR MONITOR-SOCKET LOG
Plays the user's part of the `wheel` and `keys` phases through QEMU's monitor."""
import http.server, json, os, socket, sys, threading, time, urllib.parse
port, folder, mon, out = int(sys.argv[1]), sys.argv[2], sys.argv[3], open(sys.argv[4], "w", buffering=1)
os.chdir(folder)

def monitor(lines, gap):
    s = socket.socket(socket.AF_UNIX); s.connect(mon); s.settimeout(0.01)
    for line in lines:
        s.sendall(line.encode() + b"\n"); time.sleep(gap)
        try: s.recv(65536)
        except OSError: pass
    s.close()

def user(phase):
    time.sleep(0.4)
    if phase == "wheel": monitor(["mouse_move 0 0 -1"] * 60 + ["mouse_move 0 0 1"] * 40, 0.05)
    if phase == "keys": monitor([l for i in range(60) for l in ("mouse_move %d 3" % (9 if i % 20 < 10 else -9), "sendkey a 20" if i % 5 == 0 else "mouse_move 2 0")], 0.04)

class H(http.server.SimpleHTTPRequestHandler):
    protocol_version = "HTTP/1.1"
    def do_GET(self):
        path, _, q = self.path.partition("?"); q = urllib.parse.unquote(q)
        if path not in ("/report", "/phase", "/hello", "/done"): return super().do_GET()
        out.write(path[1:] + " " + q + "\n")
        if path == "/phase": threading.Thread(target=user, args=(q,), daemon=True).start()
        self.send_response(204); self.send_header("Content-Length", "0"); self.end_headers()
    def handle(self):
        try: super().handle()
        except ConnectionError: pass   # Firefox drops connections it does not need
    def log_message(self, *a): pass
http.server.ThreadingHTTPServer(("0.0.0.0", port), H).serve_forever()
