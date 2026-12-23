#!/usr/bin/env python3
"""Builds, signs and publishes LoOS releases. Runs on the release laptop only: the signing key
(~/.config/loos/update-signing-key.pem) never goes to the server, whose web server (server/web) only reads.

  release.py publish [--notes TEXT]   build the ISO and kernel, sign, upload them with the docs
  release.py site                     upload the docs and deploy the web server
  --no-upload                         stop after writing out/www (look at it first)

The version is the workspace version in crates/Cargo.toml (--version overrides it). See docs/UPDATES.md.
"""
import argparse
import datetime
import getpass
import hashlib
import json
import os
import pathlib
import re
import shlex
import shutil
import subprocess
import sys

ROOT = pathlib.Path(__file__).resolve().parent.parent
WWW = ROOT / "out" / "www"
BUILD = ROOT / "out" / "release"
KEY = pathlib.Path(os.environ.get("LOOS_SIGNING_KEY", "~/.config/loos/update-signing-key.pem")).expanduser()
PUBLIC_KEY = ROOT / "crates" / "loos-update" / "update-key.pub"
HOST = os.environ.get("LOOS_SERVER", "server")
REMOTE = "/var/www/loos"
# One connection for all steps: hosts that rate-limit SSH refuse a burst of new ones.
SSH = ["ssh", "-o", "ControlMaster=auto", "-o", "ControlPath=~/.ssh/loos-%C", "-o", "ControlPersist=60"]


def run(*args, **kw):
    return subprocess.run([str(a) for a in args], check=True, **kw)


def sha256(path):
    h = hashlib.sha256()
    with open(path, "rb") as f:
        while chunk := f.read(1 << 20):
            h.update(chunk)
    return h.hexdigest()


def unlock():
    """Checks the signing key before the long build and returns the openssl arguments that open it,
    so an encrypted key asks for its passphrase once per run."""
    if not KEY.is_file():
        sys.exit(f"no signing key at {KEY}")
    passin = []
    if b"ENCRYPTED" in KEY.read_bytes():
        os.environ["LOOS_KEY_PASS"] = getpass.getpass(f"passphrase for {KEY}: ")
        passin = ["-passin", "env:LOOS_KEY_PASS"]
    opened = subprocess.run(["openssl", "ec", "-in", KEY, *passin, "-pubout", "-outform", "DER"], capture_output=True)
    if opened.returncode:
        sys.exit(f"cannot open {KEY} (wrong passphrase?)")
    if opened.stdout[-65:] != PUBLIC_KEY.read_bytes():
        sys.exit(f"{KEY} does not belong to {PUBLIC_KEY}: installed systems would refuse the release")
    return passin


def sign(data: bytes, passin) -> bytes:
    return run("openssl", "dgst", "-sha256", "-sign", KEY, *passin, input=data, capture_output=True).stdout


def build_release(version, notes, passin):
    if not re.fullmatch(r"\d+\.\d+\.\d+", version):
        sys.exit(f"version {version!r} is not MAJOR.MINOR.PATCH")
    if "\n" in notes:
        sys.exit("notes are one line")
    env = dict(os.environ, LOOS_VERSION=version)
    env.setdefault("CARGO_TARGET_DIR", str(ROOT / "build" / "release-target"))
    run("bash", ROOT / "boot" / "iso" / "build.sh", BUILD, "--core", env=env, stdout=subprocess.DEVNULL)

    updates, download = WWW / "updates" / version, WWW / "download"
    updates.mkdir(parents=True, exist_ok=True)
    download.mkdir(parents=True, exist_ok=True)
    kernel = updates / "kernel.elf"
    shutil.copyfile(BUILD / "kernel.elf", kernel)
    # The signed manifest (crates/loos-update).
    body = (f"loos-update 1\nversion {version}\nkernel {kernel.stat().st_size} {sha256(kernel)} {version}/kernel.elf\n"
            f"notes {notes}\n").encode()
    (WWW / "updates" / "latest.txt").write_bytes(body + b"sig " + sign(body, passin).hex().encode() + b"\n")

    iso = download / f"loos-{version}.iso"
    shutil.copyfile(BUILD / "loos.iso", iso)
    sums = f"{sha256(iso)}  {iso.name}\n".encode()
    (download / "SHA256SUMS").write_bytes(sums)
    (download / "SHA256SUMS.sig").write_bytes(sign(sums, passin))
    run("openssl", "ec", "-in", KEY, *passin, "-pubout", "-out", download / "loos-release-key.pem", stderr=subprocess.DEVNULL)
    info = {"version": version, "notes": notes, "iso": iso.name, "bytes": iso.stat().st_size, "sha256": sums.decode().split()[0],
            "date": datetime.date.today().isoformat()}
    (download / "release.json").write_text(json.dumps(info, indent=1))


def stage_docs():
    """The Markdown the website renders (server/web decides which of it are pages)."""
    for source in [ROOT / "README.md", *sorted((ROOT / "docs").glob("*.md"))]:
        target = WWW / "src" / source.relative_to(ROOT)
        target.parent.mkdir(parents=True, exist_ok=True)
        shutil.copyfile(source, target)


def deploy_server():
    """Builds the web server for the server's CPU and restarts it (first-time setup: docs/UPDATES.md)."""
    arch = run(*SSH, HOST, "uname -m", capture_output=True, text=True).stdout.strip()
    goarch = {"x86_64": "amd64", "aarch64": "arm64"}.get(arch) or sys.exit(f"unsupported server CPU {arch}")
    binary = BUILD / "loos-web"
    BUILD.mkdir(parents=True, exist_ok=True)
    run("go", "build", "-trimpath", "-ldflags=-s -w", "-o", binary, ".", cwd=ROOT / "server" / "web",
        env=dict(os.environ, CGO_ENABLED="0", GOOS="linux", GOARCH=goarch))
    run("rsync", "-e", shlex.join(SSH), "--chmod=F755", binary, f"{HOST}:/opt/loos-web/loos-web")
    run(*SSH, HOST, "sudo systemctl restart loos-web")


def published_version():
    out = run(*SSH, HOST, f"cat {REMOTE}/updates/latest.txt 2>/dev/null || true", capture_output=True, text=True).stdout
    m = re.search(r"^version (\S+)$", out, re.M)
    return m.group(1) if m else None


def upload():
    # The manifest goes last, so it never names a file that is still on its way.
    run("rsync", "-e", shlex.join(SSH), "-rlt", "--chmod=D755,F644", "--exclude=/updates/latest.txt", f"{WWW}/", f"{HOST}:{REMOTE}/")
    if (WWW / "updates" / "latest.txt").is_file():
        run("rsync", "-e", shlex.join(SSH), "-t", "--chmod=F644", WWW / "updates" / "latest.txt", f"{HOST}:{REMOTE}/updates/latest.txt")


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("command", choices=["publish", "site"])
    ap.add_argument("--version")
    ap.add_argument("--notes", default="")
    ap.add_argument("--no-upload", action="store_true")
    a = ap.parse_args()
    if a.command == "publish":
        version = a.version or re.search(r'^version = "([^"]+)"', (ROOT / "crates" / "Cargo.toml").read_text(), re.M).group(1)
        if not a.no_upload:
            live = published_version()
            key = lambda v: [int(x) for x in v.split(".")]
            if live and key(version) <= key(live):
                sys.exit(f"{live} is already published and installed systems only take newer versions: raise the version")
        build_release(version, a.notes, unlock())
    stage_docs()
    if not a.no_upload:
        upload()
        if a.command == "site":
            deploy_server()
    print(f"{'written to' if a.no_upload else 'published from'} {WWW}")


if __name__ == "__main__":
    main()
