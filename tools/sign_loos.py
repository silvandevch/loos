#!/usr/bin/env python3
"""Sign a driver image with the LoOS LOOSSIG1 trailer format
(image || blob || len:u32be || "LOOSSIG1"), matching
crates/loos-security/src/codesign.rs: blob = sha256(image) || time:u64be ||
chain_count:u8 || certs(len:u32be||der)... || sig_len:u16be || sig, where
sig = RSA PKCS#1 v1.5 SHA-256 over (digest || time) via `openssl pkeyutl`.

usage: sign_loos.py <image> <key.pem> <out> <cert.der> [cert.der ...]
"""
import hashlib
import subprocess
import sys
import tempfile


def main() -> int:
    image_path, key_path, out_path = sys.argv[1:4]
    cert_paths = sys.argv[4:]
    image = open(image_path, "rb").read()
    chain = [open(p, "rb").read() for p in cert_paths]
    digest = hashlib.sha256(image).digest()
    msg = digest + (1700000000).to_bytes(8, "big")
    # codesign::rsa_sign hashes the message itself; pkeyutl with
    # `digest:sha256` expects the precomputed digest as input.
    to_sign = hashlib.sha256(msg).digest()
    with tempfile.NamedTemporaryFile(delete=False) as f:
        f.write(to_sign)
        msg_path = f.name
    sig = subprocess.run(
        [
            "openssl", "pkeyutl", "-sign", "-inkey", key_path,
            "-pkeyopt", "digest:sha256", "-in", msg_path,
        ],
        capture_output=True,
        check=True,
    ).stdout
    blob = digest + msg[32:] + bytes([len(chain)])
    for cert in chain:
        blob += len(cert).to_bytes(4, "big") + cert
    blob += len(sig).to_bytes(2, "big") + sig
    out = image + blob + len(blob).to_bytes(4, "big") + b"LOOSSIG1"
    open(out_path, "wb").write(out)
    print(f"signed {image_path} -> {out_path} ({len(out)} bytes)")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
