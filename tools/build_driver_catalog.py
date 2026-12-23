#!/usr/bin/env python3
"""Emit a LOOSDRV-CATALOG/1 text over the signed driver fixtures.

Usage: build_driver_catalog.py <out.txt> <pcinet_signed.ko> <wdm_signed.sys>

SHA-256 of each payload is computed here so the catalog always matches
the committed fixture bytes; tools/build_driver_fixtures.sh signs the
result into crates/loos-drivers/tests/fixtures/catalog.signed.
See crates/loos-drivers/src/catalog.rs for the format.
"""
import hashlib
import sys


def sha256_hex(path: str) -> str:
    with open(path, "rb") as fh:
        return hashlib.sha256(fh.read()).hexdigest()


def main() -> int:
    if len(sys.argv) != 4:
        print(__doc__, file=sys.stderr)
        return 2
    out_path, pcinet_ko, wdm_sys = sys.argv[1:4]
    lines = [
        "LOOSDRV-CATALOG/1",
        "linux-pcinet|LoOS Test PCI Net (clang)|LoOS|1.0.0|network|linux-kmd"
        f"|vendor|pci|0x8086|0x100e|0x80861234|0x2|0x0||0|GPL-2.0"
        f"|{sha256_hex(pcinet_ko)}|https://drivers.example.test/pcinet.ko"
        "|Clang-built PCI NIC test driver (probe, DMA, IRQ, BAR aperture)",
        "windows-looswdm|LoOS Test WDM Driver|LoOS|1.0.0|other|windows-sys"
        f"|vendor|platform|0x0|0x0|0x0|0xff|0xff||0|MIT"
        f"|{sha256_hex(wdm_sys)}|https://drivers.example.test/wdm.sys"
        "|MinGW-built WDM PnP test driver (AddDevice, START_DEVICE, IOCTL)",
    ]
    with open(out_path, "w") as fh:
        fh.write("\n".join(lines) + "\n")
    return 0


if __name__ == "__main__":
    sys.exit(main())
