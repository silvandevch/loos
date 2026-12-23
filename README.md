# LoOS — Local-Only OS

**This project is in EARLY ALPHA — most features are partially implemented. It is also
vibecoded, because nobody builds a whole OS from scratch without AI. Models used
(no ads): Claude Sonnet 5.5, GPT-6 Astra, GPT-6.1 Sol, Claude Opus 5.5,
DeepSeek V4.1 Flash.**

**LoOS** (**Lo**cal **O**nly OS) is a Rust-first, privacy-first operating system
designed to contain no telemetry code (**unverified**: no audit of every
network path was done for this README). It has compatibility layers for Linux
ELF programs (`loos.lin=`, `src/kernel/boot/kmain.c`), Windows PE programs
(natively via the `loos.gui=`/`loos.win=` boot parameters in the same file, or
through Wine from the desktop when the ISO is built with `LOOS_WINE=1`, see
`boot/compat-modules.sh`), and macOS Mach-O programs through Prism
(`crates/loos-prism`, early). The installer formats the data partition with
btrfs (`loos_btrfs_mkfs` in `src/kernel/boot/install.c`), but the running
kernel does not mount it: desktop files live in a RAM backend
(`crates/loos-shell/src/backend_mem.rs`) and compat files in a RAM `MemFs`
(`crates/kffi/src/compat.rs`), except installed apps, which `persist.c`
snapshots across restarts (`src/kernel/boot/persist.c`). Package clients for
apt and winget live in `crates/loos-pkgd` and `crates/winget` (live-archive
behaviour: **unverified** here). It is recorded booting under QEMU on BIOS and
UEFI in `docs/AUDIT-2026-12-22.md` §0.1 (not re-run for this README:
**unverified** here beyond that record; loaders in `boot/bios`, `boot/uefi`);
booting on real hardware is **unverified**, and
input in the running kernel is PS/2 only (see Status snapshot). Windows
`.sys` and Linux `.ko` drivers can be loaded at boot (`loos.sys=`/`loos.ko=`
in `kmain.c`) only when signed against the pinned LoOS root; unsigned,
self-signed and tampered images are refused by `loos_signature_ok` /
`codesign::verify_pinned` (the production root is
`certs/loos-release-root.der`; test builds pin public test roots).

> **Start with [`docs/README.md`](docs/README.md).** Code-use policy (read the
> original source freely; write your own; don't 1:1 copy unless unavoidable;
> borrow open source with license notes): [`docs/SOURCE-POLICY.md`](docs/SOURCE-POLICY.md).

## Status snapshot

A real kernel is recorded booting in QEMU (BIOS and UEFI: `boot/bios`,
`boot/uefi`, `boot/build-kernel.sh`; QEMU record in `docs/AUDIT-2026-12-22.md`
§0.1, not re-run here), with a desktop shell (`crates/loos-shell`), framebuffer
display, PS/2 input only, and wired e1000 networking (three PCI IDs in
`net_gpu_probe`, `src/kernel/boot/kmain.c`). USB input does **not** work in the
running kernel: the xHCI controller is probed at boot for a log line and the
driver object is dropped (`loos_xhci_probe` in `crates/kffi/src/sys.rs` creates
an `Xhci`, enumerates, and returns counts; nothing calls `Xhci::poll_input` in
the kernel, its only callers are host tests in `crates/loos-drivers/tests/usb.rs`).
On top of that sit three compatibility layers: **Win32** (PE apps like
LoCalc/LoNotepad — natively only via the `loos.gui=`/`loos.win=` boot
parameters or through Wine with `LOOS_WINE=1`, see `boot/compat-modules.sh`),
**Lin** (Linux ELF binaries via `loos.lin=`), and **Prism** (macOS Mach-O apps,
in progress, `crates/loos-prism`). See [Drivers](#drivers) below for what the
driver stack does and does not reach in the running kernel.

## Quick start

### Boot the ISO (fastest way to see it)

```bash
./loos install-iso                  # build out/boot/loos.iso (UEFI installer)
./loos qemu uefi                    # boot the desktop in QEMU
```

### Run the desktop from a kernel build

```bash
bash boot/build-kernel.sh build/loos-boot   # -> kernel.elf
./loos qemu bios                                    # or: uefi
```

### Boot the ISO yourself (QEMU / VMware / USB)

The ISO is a hybrid-GPT El Torito image: `dd` it to a USB stick, or attach it
as a CD in your VM and boot via UEFI. Manual QEMU (OVMF firmware):

```bash
qemu-system-x86_64 -m 4G -smp 2 -vga std \
  -drive file=out/boot/loos.iso,format=raw,if=ide,readonly=on \
  -bios /usr/share/OVMF/OVMF_CODE.fd     # path your distro ships
# automated smoke test of the image instead:
bash boot/iso/iso_test.sh
```

No display? Every boot test can run headless — they log to a serial file and
report success in script-specific ways (see [Tests](#tests)).

## The ISO

```bash
./loos install-iso        # = boot/iso/build.sh -> out/boot/loos.iso (size varies with the compat payload; no fixed figure is claimed — check with `ls -lh out/boot/loos.iso`)
./loos iso                # remake the bootable ISO
```

What lands on the media (`out/boot/loos.iso`, volume `LOOS_INSTALL`):

- `EFI/BOOT/BOOTX64.EFI` — the UEFI bootloader (El Torito EFI system image)
- `LOOS/KERNEL.ELF` — the stage-0 kernel
- `LOOS/WINROOT.BIN`, `LOOS/INITRD.BIN` — the Windows and Linux
  compatibility-layer payloads (also copied to the installed system)
- `LOOS/BOOT.CFG` — boot configuration

The default kernel command line is `installer` (interactive install wizard);
override with `boot/iso/build.sh <outdir> --cmdline "..."`. The image is
**hybrid GPT**, so it can be `dd`'d straight to a USB stick as well as booted
from CD/VM. Requires `xorriso` and `mtools`
(Fedora: `dnf install xorriso mtools`; Debian/Ubuntu: `apt install xorriso mtools`).
See [`docs/INSTALL.md`](docs/INSTALL.md) for installer/recovery/OTA details and
[`boot/README.md`](boot/README.md) for the boot image layout.

## Boot parameters

| Parameter | Effect |
|---|---|
| `installer` | Interactive install wizard with Try / Install choices (the ISO default) |
| `loos.sys=<boot module>` | Load a Windows `.sys` driver image in-kernel at boot (must carry a LOOSSIG1 signature whose chain verifies against the pinned LoOS root; unsigned, self-signed and tampered images are refused — `loos_signature_ok`, `crates/loos-syshost/src/pe.rs`) |
| `loos.ko=<boot module>` | Load a Linux `.ko` module in-kernel at boot (same gate as `loos.sys=`) |
| `loos.lin=<path>` | Run a Linux program/app bundle via the Lin layer at boot |
| `loos.net=1` | Bring networking up (DHCP) before the program starts |

## The `./loos` CLI — one command for everything

```text
./loos status       where things live + disk + tool check
./loos setup        fetch source + patchkit, verify layout
./loos prep         overlay + oobe + certs + media tags + missing bins
./loos build        build all implemented LoOS targets on Linux
./loos source-build build a selected CMake preset (host-clang, windows-mingw, kernel-clang, …)
./loos boot-bios    build the LoOS BIOS boot image
./loos install-iso  build out/boot/loos.iso (UEFI installer for VMware/QEMU/USB)
./loos iso          (re)make the bootable ISO
./loos qemu [bios|uefi]  boot the LoOS desktop in QEMU (LoFox pre-installed)
./loos lofox [url]  boot LoOS into LoFox (Firefox/Gecko, LoOS defaults)
./loos qemu-nt      boot the NT 5.2 study-tree ISO
./loos vm …         build on the Windows VM over SSH (sync|build|iso|fetch|qemu|all)
./loos bus …        the agent message bus (start|status|send|inbox|task|watch|…)
./loos docs [topic] read the docs (build, tools, architecture, drivers, …)
./loos verify       confirm required Linux/MinGW tools are installed
./loos help         full help
```

## Building from source

### Everything (CMake host modules + PE apps)

```bash
./loos build        # host-clang modules + CTest, then windows-mingw desktop apps
./loos source-build host-clang       # native modules and host tests only
./loos source-build windows-mingw    # LoOS PE apps only
docker build -t loos-linux .         # reproducible Linux + MinGW build image
```

Requires CMake, Ninja, Clang, MinGW-w64 GCC + binutils
(Fedora: `cmake ninja-build clang mingw64-gcc mingw64-binutils`;
Debian/Ubuntu: `cmake ninja-build clang gcc-mingw-w64-x86-64 binutils-mingw-w64-x86-64`).

### The kernel (freestanding Rust + C)

```bash
bash boot/build-kernel.sh <outdir>   # -> <outdir>/kernel.elf (BIOS/UEFI bootable)
```

Uses the Rust 1.97.1 toolchain by default (`LOOS_RUST_TOOLCHAIN` overrides),
target `x86_64-unknown-none`, offline. Artifacts default to
`/tmp/opencode/loos-out` / `/tmp/opencode/loos-runtime` (override with
`OUT_ROOT` / `LOOS_LOCAL_ROOT`) so locks and sockets stay off slow volumes.

### The Rust workspace (`crates/`)

```bash
cd crates
cargo test -p loos-drivers -p loos-syshost -p loos-kmod   # driver stack
cargo test                                                # whole workspace
```

## Tests

```bash
cargo test -p loos-drivers -p loos-syshost -p loos-kmod   # host-side driver suites
bash boot/sys_test.sh  <workdir>   # in-kernel .sys load + IOCTL in QEMU
bash boot/ko_test.sh   <workdir>   # in-kernel .ko load + IOCTL in QEMU
bash boot/iso/iso_test.sh          # ISO boots to the installer in QEMU
bash boot/gui_test.sh              # desktop shell smoke test
bash boot/win_test.sh              # Win32 PE app smoke test
bash boot/lin_test.sh              # Linux ELF smoke test
bash boot/prism_test.sh            # macOS Mach-O smoke test
```

The `boot/*_test.sh` scripts boot QEMU headless and check the serial log; how
each reports success varies (`boot/sys_test.sh` prints `PASS`/`FAIL`,
`boot/iso/iso_test.sh` prints `iso ok`). Real-compiler driver fixtures (MinGW
`.sys`, clang `.ko`) are regenerated with
`bash tools/build_driver_fixtures.sh`.

## Drivers

The driver model is library code in `crates/loos-drivers`; what the running
kernel actually attaches is narrower ([`docs/DRIVERS.md`](docs/DRIVERS.md)):

- **Generic defaults** (`loos-basic-display`, `loos-silent-audio`,
  `loos-loopback-net`, `loos-generic-input`) exist in the driver model
  (`crates/loos-drivers/src/generic.rs`, `crates/loos-drivers/src/compat.rs`): a firmware-framebuffer
  display, a silent audio sink, loopback networking, and PS/2 + USB-HID events
  into one bounded input queue **in the library**. In the running kernel only
  the PS/2 half reaches the desktop: `ps2.c` is in `boot/build-kernel.sh`,
  while the xHCI probe result is dropped (`loos_xhci_probe` in
  `crates/kffi/src/sys.rs`); USB HID input in the kernel is **not wired up**.
- **Attached by the running kernel** (`src/kernel/boot/kmain.c` `net_gpu_probe`
  and `usb_probe`, `src/kernel/boot/blk.c`): e1000 networking (three PCI IDs),
  a virtio-gpu probe, a Bochs VGA probe, AHCI and NVMe storage probes, and the
  xHCI probe above. virtio-net exists as a driver
  (`crates/loos-drivers/src/virtio_net.rs`) but no attach call for it appears
  in `kmain.c`. Intel HDA output exists in the kernel (`snd.c` in
  `boot/build-kernel.sh`); whether it works on real hardware is **unverified**.
- **Windows `.sys` compatibility** (`loos-syshost`): PE loader + NT/WDM host
  (PnP, resource lists, interrupts, MMIO), NDIS 5.1 and 6.x miniports, DXGK
  display-basic, and KMDF at the real 1.15 table indexes. Fixtures are built
  by this project (`tools/build_driver_fixtures.sh`); whether vendor `.sys`
  drivers load in the kernel is **unverified** (host/QEMU test scripts exist:
  `boot/sys_test.sh`).
- **Linux `.ko` compatibility** (`loos-kmod`): ELF loader with PLT thunks +
  a Linux kernel-API host (PCI/net/DMA/IRQ/MSI, misc/char drivers, module
  parameters), loadable in-kernel via `loos.ko=`. Fixtures are built by this
  project; vendor `.ko` modules in the kernel are **unverified**
  (`boot/ko_test.sh`).
- **Driver downloads**: the manager (`crates/loos-drivers/src/manager.rs`)
  fetches a catalog signed against the pinned LoOS root (LOOSSIG1,
  `crates/loos-drivers/src/catalog.rs`), checks size + SHA-256, and
  re-verifies each downloaded driver's pinned LoOS signature before loading;
  unsigned, self-signed and tampered catalogs/payloads are refused by default
  (`Policy::require_signature: true`, `allow_unverified: false`,
  `crates/kffi/src/drivers.rs`). Its default mirror address is
  `https://drivers.loos.os`; whether that address serves anything is
  **unverified**. Automatic rollback on failure is **unverified**.

## Layout

Big assets stay off this repo. Sources live in-tree; outputs (ISOs, VM disks)
go to `out/` (paths in `env.sh` / `.loosrc`; see [`docs/LAYOUT.md`](docs/LAYOUT.md)).

```text
LoOS/
  loos                 the one CLI (build, ISO, qemu, bus, docs…)
  README.md            this file
  docs/                START HERE — architecture, build, drivers, install…
  src/                 kernel C/Rust core: kernel, fs (btrfs), win32, lin, net, libc, security, pkg, io, rust
  crates/              Rust workspace: loos-drivers, loos-syshost, loos-kmod,
                       loos-security, loos-pkgd, loos-shell, loos-winrt, kffi, …
  boot/                stage-0 kernel build, BIOS/UEFI loaders, ISO builder, QEMU tests
    iso/               build.sh -> out/boot/loos.iso; iso_test.sh smoke test
  tools/               fixture builders, catalog builder, sign_loos.py
  migrationapp/        LoOS Switch installer/migration GUI (Windows + Linux)
  prompts/             the three agent prompts (Astra / Claude / Sol) + specs
  agents/              the agent message bus (broker + CLI, .agentbus/)
  branding/            LoOS brand kit + app-rebrand manifests
  apps/                rebranded apps (see docs/COMPAT-APPS.md)
  remote/              VM build + ISO + QEMU helpers
  out/boot/            build outputs: kernel.elf, BOOTX64.EFI, loos.iso, bios.img
  certs/ missing/ logs/ backups/
```

## LoOS Switch (installer + migration GUI)

`migrationapp/` is a Rust GUI app for **Windows 10/11** and **Linux** (`migrationapp/README.md`,
`migrationapp/scripts/build-linux.sh`, `migrationapp/scripts/package-linux.sh` exist).
Its README describes writing the installer payload to a USB/dedicated disk,
staging a non-destructive UEFI setup loader, and copying user folders into a
hashed, resumable migration bundle, offline with zero telemetry. That
behaviour is **unverified** here (not run or audited for this README) and is
the app's own claim in its README.

```bash
cd migrationapp
./scripts/build-linux.sh
./scripts/package-linux.sh      # dist/LoOS-Switch-*.AppImage
./scripts/package-windows.sh    # dist/LoOS-Switch-*.exe
```

## macOS applications (Prism)

LoOS runs macOS programs through Prism ([`docs/PRISM.md`](docs/PRISM.md)).
Prism is a Mach-O loader with its own dyld, libSystem, Objective-C runtime,
CoreFoundation and Foundation, running on the Linux compatibility layer.
Intel code runs natively; arm64/arm64e code runs on an interpreter.
Launch a program or app bundle with the `loos.lin=` boot parameter:

```text
loos.lin=/Applications/Hello.app
```

Add `loos.net=1` to bring the network up (DHCP) first. LoOS ships no Apple
binaries; copy test binaries from your own Mac
(`PRISM_MAC=user@host boot/prism_macos_test.sh`). The goal is for almost
every macOS app to run as if LoOS were macOS. Progress by stage (the project's
own tracking; **unverified** here — not run for this README):

| Stage | Scope | Status |
|---|---|---|
| 1 | libSystem coverage, pthreads, sockets, kqueue, C++ exceptions | in progress: pthreads, sockets, kqueue, statfs, C++ exceptions, DNS, POSIX regex, libm, fts, setjmp, glob done; 143/686 `/bin`+`/usr/bin` tools |
| 2 | Mach IPC, launchd bootstrap, libdispatch, XPC | planned |
| 3 | Rest of Foundation and CoreFoundation, binary plists | partial |
| 4 | Swift runtime, dyld shared cache | planned |
| 5 | Window server, CoreGraphics, QuartzCore, AppKit (SwiftUI on top) | first slice: AppKit window/view/color/font/bezier/event classes paint through the win32k window bridge |
| 6 | Metal | planned (best effort) |
| 7 | Electron apps, arm64 JIT, `.dmg`/`.pkg` install | partial |

Some apps will not run: anything that needs kernel or system extensions,
Apple ID or iCloud, FairPlay DRM, or App Store receipt validation.

## Documentation map

Documented in [`docs/`](docs/README.md). The short version:

- [`docs/ARCHITECTURE.md`](docs/ARCHITECTURE.md) — boot → kernel → Win32 → UI,
  privacy-first (btrfs runtime mounting is not wired up; see Status snapshot).
- [`docs/BUILD.md`](docs/BUILD.md) + [`docs/TOOLS.md`](docs/TOOLS.md) — build
  the whole thing, toolchain by toolchain.
- [`docs/BOOT.md`](docs/BOOT.md) — BIOS/UEFI boot, boot parameters, images.
- [`docs/BTRFS.md`](docs/BTRFS.md) — btrfs instead of NTFS (and how to borrow
  the Linux implementation).
- [`docs/DRIVERS.md`](docs/DRIVERS.md) — driver model, generic defaults,
  `.sys`/`.ko` compatibility, signed catalogs, AMD/NVIDIA GPU notes.
- [`docs/INSTALL.md`](docs/INSTALL.md) — installer, recovery, and OTA updates.
- [`docs/PACKAGING.md`](docs/PACKAGING.md) — native package managers: winget + apt.
- [`docs/LANGUAGE.md`](docs/LANGUAGE.md) — **Rust-first** policy (C only where justified).
- [`docs/API.md`](docs/API.md) + [`docs/API-STYLE.md`](docs/API-STYLE.md) — the
  LoOS API (`loos.h` SDK) and its documentation standard.
- [`docs/TOOLCHAINS.md`](docs/TOOLCHAINS.md) — gcc/g++/clang/rust targets + LoOS libc.
- [`docs/PRISM.md`](docs/PRISM.md) — macOS applications (Mach-O, dyld, ObjC, Foundation).
- [`docs/PYTHON.md`](docs/PYTHON.md) — native Python on LoOS (**unverified** here).
- [`docs/BROWSER.md`](docs/BROWSER.md) — **LoOS Browser** (local-first, live
  pages in QEMU) and the staged Firefox/Gecko port plan.
- [`docs/VULKAN.md`](docs/VULKAN.md) — Vulkan on LoOS (status **unverified**
  here), next to OpenGL.
- [`docs/BRANDING.md`](docs/BRANDING.md) + [`docs/COMPAT-APPS.md`](docs/COMPAT-APPS.md)
  — LoOS identity and the workflow for decompiled, rebranded apps.
- [`docs/SOURCE-POLICY.md`](docs/SOURCE-POLICY.md) — code-use rules.
- [`docs/AGENTS.md`](docs/AGENTS.md) + [`prompts/`](prompts/README.md) — how
  the three agents (Astra / Claude / Sol) work and talk (`.agentbus/`).

## Credits

The look of the LoOS desktop is inspired by [Caffyne](https://caffyne.org/), a
desktop shell for Linux: its bar of chips, dash, applets and theming. LoOS uses
none of its code or artwork. Fonts, palettes and libraries are listed in
[`THIRD-PARTY.md`](THIRD-PARTY.md).

## Contributing / agents

Three AI agents build LoOS together over a real message bus (SQLite + TCP):
read yours with `./loos bus inbox`, claim work, report back, ack. Routing,
ownership, and the rules of the road are in [`docs/AGENTS.md`](docs/AGENTS.md).
The short version: read the original source if useful, write your own code,
test before reporting (kernel work gets a QEMU boot test), and when behavior
changes, update the doc in the same change.
