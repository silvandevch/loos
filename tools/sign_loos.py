#!/usr/bin/env python3
"""Sign a driver image or catalog with the LoOS LOOSSIG1 trailer format
(image || blob || len:u32be || "LOOSSIG1"), matching
crates/loos-security/src/codesign.rs: blob = sha256(image) || time:u64be ||
chain_count:u8 || certs(len:u32be||der)... || sig_len:u16be || sig, where
sig = RSA PKCS#1 v1.5 SHA-256 over (digest || time) via `openssl pkeyutl`.

usage: sign_loos.py [--time UNIX] <image> <key.pem> <out> <cert.der> [cert.der ...]

The certificate chain is leaf first; include the root certificate (or omit it
and rely on the verifier's pinned root). The private key is never read from or
written to the repository: point `key.pem` at the external release key
(e.g. ~/.loos-release-keys/signer.key) or at a throwaway test key.
"""
import hashlib
import subprocess
import sys


def main() -> int:
    args = sys.argv[1:]
    when = 1700000000
    if len(args) >= 2 and args[0] == "--time":
        when = int(args[1])
        args = args[2:]
    if len(args) < 4:
        print(__doc__, file=sys.stderr)
        return 2
    image_path, key_path, out_path = args[:3]
    cert_paths = args[3:]
    image = open(image_path, "rb").read()
    chain = [open(p, "rb").read() for p in cert_paths]
    digest = hashlib.sha256(image).digest()
    msg = digest + when.to_bytes(8, "big")
    # codesign::rsa_sign hashes the message itself; pkeyutl with
    # `digest:sha256` expects the precomputed digest as input.
    to_sign = hashlib.sha256(msg).digest()
    sig = subprocess.run(
        [
            "openssl", "pkeyutl", "-sign", "-inkey", key_path,
            "-pkeyopt", "digest:sha256",
        ],
        input=to_sign,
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
