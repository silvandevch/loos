#!/usr/bin/env python3
"""A root file system for the sweep: the packages of the programs in apps.txt as they are installed on this machine, the
data every desktop program wants, and the libraries all of it needs.    root.py OUT.tar [name...]"""
import hashlib, io, os, re, shutil, subprocess, sys, tarfile
here = os.path.dirname(os.path.abspath(__file__)); out, want = sys.argv[1], sys.argv[2:]
BASE = """/usr/lib64/qt6 /usr/lib64/gtk-3.0 /usr/lib64/gtk-4.0 /usr/lib64/girepository-1.0 /usr/lib64/gio /usr/lib64/gdk-pixbuf-2.0 /usr/lib64/gstreamer-1.0 /usr/libexec/glycin-loaders
 /usr/lib64/dri /usr/lib64/gbm /usr/lib64/gconv/gconv-modules.cache /usr/share/glvnd /usr/share/vulkan /usr/share/drirc.d /usr/share/glycin-loaders /usr/share/glib-2.0 /usr/share/mime /usr/share/icons/breeze /usr/share/icons/Adwaita
 /usr/share/icons/hicolor /usr/share/fonts/adwaita-sans-fonts /usr/share/fonts/google-noto-vf /usr/share/fonts/liberation-sans-fonts /usr/share/fonts/hack-fonts /usr/share/xkeyboard-config-2 /usr/share/X11 /usr/share/kf6 /usr/share/plasma
 /usr/share/color-schemes /usr/share/kstyle /usr/share/gtk-3.0 /usr/share/gtk-4.0 /usr/share/themes /usr/share/qt6 /usr/share/applications /usr/share/dbus-1 /usr/share/terminfo /usr/share/zoneinfo/Europe /usr/share/hwdata
 /etc/fonts /etc/xdg /etc/dbus-1 /etc/gtk-3.0 /etc/dconf /etc/ld.so.conf /etc/ld.so.conf.d /etc/ld.so.cache /etc/pki/tls /etc/pki/ca-trust/extracted /usr/share/pki/ca-trust-source /etc/ssl /etc/services /etc/protocols /etc/localtime /etc/crypto-policies /etc/alternatives""".split()
LIBS = """libEGL_mesa.so.0 libGLX_mesa.so.0 libGLX.so.0 libGL.so.1 libEGL.so.1 libGLESv2.so.2 libvulkan.so.1 libvulkan_virtio.so libvulkan_lvp.so libgbm.so.1 libnss_files.so.2 libnss_dns.so.2 libnss_myhostname.so.2 libsoftokn3.so
 libfreeblpriv3.so libfreebl3.so libnssckbi.so libgcc_s.so.1 libcups.so.2 libpulse.so.0 libpulse-simple.so.0 libasound.so.2 libspeechd.so.2 libsecret-1.so.0 libnotify.so.4 libappindicator3.so.1 libXss.so.1 libXtst.so.6 libva.so.2 libva-drm.so.2""".split()
PKGS = """bash coreutils coreutils-single util-linux util-linux-core procps-ng findutils grep sed gawk which file hostname dbus-daemon dbus-x11 dbus-common dbus-libs shared-mime-info xdg-utils python3 python3-libs libgcc glibc glibc-common glibc-gconv-extra
 qqc2-desktop-style qqc2-breeze-style kf6-kirigami plasma-breeze breeze-icon-theme plasma-integration layer-shell-qt kf6-qqc2-desktop-style kf6-kiconthemes kf6-frameworkintegration kf6-kio-core kf6-kded kde-cli-tools kf6-kservice gvfs-client
 tar gzip alsa-lib flatpak flatpak-libs flatpak-session-helper ostree-libs ostree gpgme xorg-x11-server-Xwayland xkbcomp xkeyboard-config flexiblas flexiblas-netlib flexiblas-openblas-openmp mesa-demos glx-utils bubblewrap iproute dbus-tools at-spi2-core at-spi2-atk gvfs python3-libxml2 python3-requests python3-urllib3 python3-idna python3-charset-normalizer libvirt-glib python3-cairo gtksourceview4 gtk-vnc2 spice-gtk3 libosinfo vte291 ibus-libs pcre2-utf32 SDL3 sdl2-compat libdecor pipewire-libs pipewire gdk-pixbuf2 gdk-pixbuf2-modules glycin-libs glycin-loaders xdg-dbus-proxy libproxy glib-networking iso-codes
 glib2 dconf gsettings-desktop-schemas webkitgtk6.0 webkit2gtk4.1 javascriptcoregtk4.1 xfconf exo""".split()
apps = [l.rstrip("\n").split("|") for l in open(here + "/apps.txt") if "|" in l and l[0] != "#"]
key = hashlib.md5((" ".join(sorted(want)) + open(__file__).read() + open(here + "/apps.txt").read() + subprocess.run(["rpm", "-qa", "--last"], capture_output=True, text=True).stdout.split("\n")[0]).encode()).hexdigest()
if os.path.exists(out) and os.path.exists(out + ".key") and open(out + ".key").read() == key: sys.exit(print(out, "unchanged"))
def rpmfiles(ps):
    r = []
    for p in ps:
        t = subprocess.run(["rpm", "-ql", p], capture_output=True, text=True)
        if t.returncode == 0: r += [f for f in t.stdout.split("\n") if f.startswith("/")]
    return r
SKIP = re.compile(r"/usr/share/(doc|man|licenses|locale|info|gtk-doc|help/(?!C/)|devhelp)|/usr/lib/debug|\.build-id|__pycache__/test|/python3\.\d+/(test|idlelib|tkinter|config-)|/usr/src|/usr/include|\.a$|/kernels?/")
files, todo, elf = {}, [], set()
def add(f):
    if f in files or SKIP.search(f) or not os.path.lexists(f): return
    d = os.path.dirname(f)
    r = os.path.realpath(d)
    if r != d and not f.startswith(("/usr/", "/opt/", "/etc/")): return add(r + "/" + os.path.basename(f))
    files[f] = 1
    if os.path.islink(f):
        t = os.path.normpath(os.path.join(d, os.readlink(f)))
        if os.path.isdir(t):
            if t.startswith("/usr/share") or t.startswith("/opt"): tree(t)
        else: add(t)
    elif os.path.isdir(f): pass
    else: todo.append(f)
def tree(d):
    if not os.path.isdir(d): return add(d)
    files.setdefault(d, 1)
    for r, ds, fs in os.walk(d):
        for n in fs + ds: add(r + "/" + n)
for d in BASE: tree(d)
for l in LIBS: add("/usr/lib64/" + l)
pk = set(PKGS)
for n, more, cmd in apps:
    if want and n not in want: continue
    pk |= set(more.split()); prog = cmd.split()[0]; path = shutil.which(prog) or prog
    if os.path.exists(path):
        add(path); q = subprocess.run(["rpm", "-qf", "--qf", "%{NAME}\n", path, os.path.realpath(path)], capture_output=True, text=True).stdout.split("\n"); pk |= {p for p in q if p and " " not in p}
        if path.startswith("/opt/"): tree(os.path.dirname(path))
    else: print("not on this machine:", n)
for f in rpmfiles(sorted(pk)): add(f)
while todo:                                                   # libraries, until there are no new ones
    new = [f for f in todo if f not in elf]; todo.clear(); el = []
    for f in new:
        elf.add(f)
        try:
            with open(f, "rb") as h:
                if h.read(4) == b"\x7fELF": el.append(f)
        except OSError: files.pop(f, None)
    for i in range(0, len(el), 200):
        t = subprocess.run(["ldd"] + el[i:i + 200], capture_output=True, text=True).stdout
        for l in set(re.findall(r"(/\S+) \(0x", t)): add(l)
tar = tarfile.open(out + ".new", "w", format=tarfile.USTAR_FORMAT); done = set()
def text(n, s, m=0o644):
    i = tarfile.TarInfo(n); i.size = len(s); i.mode = m; tar.addfile(i, io.BytesIO(s)); done.add("/" + n)
def folder(n, m=0o755):
    if n in done or n in ("", "/"): return
    folder(os.path.dirname(n)); done.add(n); i = tarfile.TarInfo(n[1:]); i.type = tarfile.DIRTYPE; i.mode = m; tar.addfile(i)
for l in ("bin", "sbin", "lib", "lib64"): i = tarfile.TarInfo(l); i.type = tarfile.SYMTYPE; i.linkname = "usr/" + ("bin" if l == "sbin" else l); tar.addfile(i); done.add("/" + l)
for d in ("/tmp", "/proc", "/dev/shm", "/run", "/home/user", "/home/sweep", "/usr/share/loos", "/var/tmp", "/root"): folder(d)
for n in os.listdir(here):
    if n != "root.py" and os.path.isfile(here + "/" + n): text("home/sweep/" + n, open(here + "/" + n, "rb").read(), 0o755)
text("usr/share/loos/keymap.xkb", subprocess.run(["python3", here + "/../../../tools/xkb-keymap.py"], capture_output=True).stdout)
for n, s in {"hostname": "loos\n", "passwd": "root:x:0:0:root:/root:/bin/sh\nuser:x:1000:1000:user:/home/user:/bin/bash\n", "group": "root:x:0:\nuser:x:1000:\n", "resolv.conf": "nameserver 10.0.2.3\n", "hosts": "127.0.0.1 localhost loos\n::1 localhost loos\n",
             "nsswitch.conf": "hosts: files dns\npasswd: files\ngroup: files\n", "machine-id": "10057e57000000000000000000000001\n", "os-release": "NAME=LoOS\nID=loos\nPRETTY_NAME=LoOS\n"}.items(): text("etc/" + n, s.encode())
n = size = 0
for f in sorted(files):
    if f in done or f.startswith(("/usr/sbin/",)) and os.path.islink("/usr/sbin"): continue
    try:
        folder(os.path.dirname(f))
        if os.path.isdir(f) and not os.path.islink(f): folder(f); continue
        i = tar.gettarinfo(f, f[1:]); i.uid = i.gid = 0; i.uname = i.gname = ""
        if i.islnk(): i.type = tarfile.REGTYPE; i.size = os.path.getsize(f)
        if i.isreg():
            with open(f, "rb") as h: tar.addfile(i, h)
        elif i.issym(): tar.addfile(i)
        done.add(f); n += 1; size += i.size
    except (OSError, ValueError): pass                        # a name that does not fit the format
tar.close(); os.rename(out + ".new", out); open(out + ".key", "w").write(key); print(out, n, "files", size >> 20, "MB")
