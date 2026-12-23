# LoOS — Codebase Status (honest snapshot)

Plain-English report of what the code in this repo actually is right now: what it
can do, what it cannot do, what is built-and-tested vs. modelled vs. not started.

> **Changed since this snapshot (2026-12-23):** the kernel is modular ([`MODULES.md`](MODULES.md)). `kmain.c`, `shellhost.c`, `blk.c`,
> `ps2.c`, `snd.c`, `install.c`, `persist.c` and `crates/kffi/src/{sys,support,compat,lin,win}.rs`, which are named as evidence
> below, are gone or moved to `crates/modules/*`. Files are kept on the btrfs root volume ([`VFS.md`](VFS.md)), and USB
> keyboards and mice work (`tests/boot/usb_input_qemu.py`). Statements below that say otherwise are out of date.

Last updated: 2026-12-23, checked against `master` at `3e351b2` (the two later
commits by other agents touch only `docs/VFS.md` and a `loos-btrfs-ops` test
helper, neither cited below). File/line
references below are the evidence for each statement; anything marked
**unverified** was not run or could not be confirmed from the code alone in this
check. What was run for this revision: `cargo +1.97.1 test -p loos-shell` in
`crates/`, plus `wc`/`ls`/`rg` counts. Baseline before the Settings change:
227 passed, 2 failed. After: single-threaded (`-- --test-threads=1`) 228
passed, 2 failed — the same two pre-existing failures
(`launcher::tests::keyboard_navigation_wraps`,
`menu::tests::shell::wallpaper_and_title_bar_menus`). In parallel runs,
`text::tests::renders_pixels_like_c` also failed intermittently with a
different wrong pixel hash each time; it passes alone and single-threaded, so
that is interference between tests in files outside the Settings change, not
a new failure from it. QEMU boots, the CTest suite, and live-network
behaviour were **not** run for this revision.

## The one-sentence version

LoOS today is a **bootable x86-64 kernel and desktop prototype** — BIOS and UEFI
loaders in `boot/bios` and `boot/uefi`, a kernel entry point `_kstart` in
`src/kernel/boot/entry.S` calling `kmain` in `src/kernel/boot/kmain.c`, linked
by `boot/build-kernel.sh`, with an ISO builder in `boot/iso/build.sh` — **but it
has no general persistent filesystem**: desktop files live in a RAM backend
(`crates/loos-shell/src/backend_mem.rs`, lines 1–3: "Nothing here touches the
network or the disk"), compat files in a RAM `MemFs`
(`crates/kffi/src/compat.rs:12`), and the installer's btrfs partition is only
formatted (`loos_btrfs_mkfs`, `src/kernel/boot/install.c:546`), never mounted by
the kernel. The one persistence exception found is installed apps: `persist.c`
(in `boot/build-kernel.sh`'s object list) snapshots what the compat filesystem
gained since boot (`src/kernel/boot/persist.c` header). Assessment: usable for
development in QEMU; **not safe for a user's only copy of anything**.

## What is real and tested

| Area | Code | Evidence |
|------|------|----------|
| Boot chain | `boot/bios`, `boot/uefi`, `src/kernel/boot/entry.S`, `src/kernel/boot/kmain.c` | `_kstart` calls `kmain` (`entry.S:4-25`); `boot/build-kernel.sh:21` links `-e _kstart`. Booting in QEMU: **unverified** in this revision (not run) |
| ISO | `boot/iso/build.sh` | Builds `out/boot/loos.iso` (hybrid GPT, `LOOS_INSTALL` volume) from `BOOTX64.EFI`, `KERNEL.ELF`, `BOOT.CFG`, `WINROOT.BIN`, `INITRD.BIN` (the script's `mcopy` lines). ISO size varies with the payload (`boot/compat-modules.sh`); no fixed size is claimed. `out/boot/loos.iso` is gitignored (`.gitignore:22`) |
| Build system | `CMakePresets.json`, `cmake/` | The four preset names exist (`host-clang`, `kernel-clang`, `windows-msvc`, `windows-mingw`, read from `CMakePresets.json`). "Configure + build clean": **unverified** (not run) |
| Tests | `tests/`, `crates/` | Measured here: `cargo +1.97.1 test -p loos-shell` single-threaded → 228 passed, 2 failed (the baseline pair named in the header); parallel runs intermittently add `text::tests::renders_pixels_like_c` (passes alone/single-threaded). Whole-workspace and CTest results: **unverified** in this revision |
| Desktop shell | `crates/loos-shell` | `Desktop::init` (`desktop.rs:1136`) seeds the RAM backend and starts Files/Tasks/Settings windows. Settings honesty (firewall/permissions/updates): see `docs/SETTINGS-AUDIT.md` |
| btrfs C library | `src/fs/btrfs/btrfs.c` (2,337 lines, `wc -l` 2026-12-23) | `loos_btrfs_read_file` (`btrfs.c:1786`) and `loos_btrfs_set_xattr` (`btrfs.c:1649`) exist. Runtime mounting: **none** — the kernel's only btrfs calls are constants in `crates/kffi/src/support.rs:29-31` and the installer's mkfs (`install.c:546`). "Tested against a real `mkfs.btrfs` image": **unverified** |
| Block layer | `src/io/block.h`; kernel `src/kernel/boot/blk.c`, `rustblk.c` | `src/io/block.c` does not exist on this branch (`ls src/io` shows only `block.h`); the kernel build compiles `blk.c`/`rustblk.c` (`boot/build-kernel.sh:10`). AHCI/NVMe probes are called from `blk.c:37-38` |
| Crypto (C) | `src/security/crypto.h`, `kdf.h` | `src/security/crypto.c` does not exist on this branch (`ls src/security`). Where the old snapshot's SHA-256 code lives now, and the old constant-time bug claim: **unverified** |
| PE loader | `src/win32/pe/pe.c` (646 lines, `wc -l`) | File and line count verified. "Tested against real Wine DLLs": **unverified** |
| ntdll loader | `src/win32/ldr/ldr.c` (470 lines, `wc -l`) | File and line count verified; behaviour **unverified** here |
| API sets | `src/win32/apisets/apiset_table.c` (740 lines, `wc -l`) | File and line count verified; behaviour **unverified** here |
| Compat engine | `src/win32/compat/compat.c` (329 lines, `wc -l`) | File and line count verified; behaviour **unverified** here |
| Win32 DLLs | `scripts/win32/build-pe.sh` | The script exists. Building PE32+ `ntdll.dll`/`kernel32.dll` here: **unverified** (not run) |
| Desktop apps | `apps/calc`, `apps/loos-cmd`, `apps/loos-notepad`, `apps/loos-taskmgr`, `apps/circlecraft` | `find apps -name '*.c' -o -name '*.cpp' \| xargs wc -l` = 19,927 lines (2026-12-23). "LoCmd verified under Wine": **unverified** |
| LoOS Browser | `crates/loos-shell/src/apps/browser.rs` (2,566 lines, `wc -l`) | Tabs/history/bookmarks/HTML subset are this snapshot's claim: **unverified** (not run). Live HTTP(S) goes through a host web bridge (`boot/web-bridge.py`, started by `boot/run-desktop.sh`), not guest sockets — see `docs/PRIVACY-EGRESS.md`. Firefox/Gecko: planned per `docs/BROWSER.md` (**unverified**) |
| LoOS Store + live catalogues | `crates/loos-store`, `crates/loos-pkgd/src/{catalog,sqlite,wingetidx,snapstore,snap,sha3,json}.rs`, `crates/winget` | The crates/files exist. Package counts, live-archive verification, and install behaviour: **unverified** (no network run in this check) |
| Mount/user namespaces | `crates/loos-lin/src/mountns.rs` (161 lines, `wc -l`) | The file exists and implements a per-process mount table per its header. The detailed syscall coverage in the previous snapshot: **unverified** |
| SquashFS/Snap reader | `crates/loos-fs/src/squashfs.rs` (729 lines, `wc -l`) | The file exists. "Tested on a real `hello-world.snap`": **unverified** |
| `pkgd` apt core | `crates/loos-pkgd` + `crates/loos-shell/src/pkgd.rs` | The crates exist; OpenPGP-verified index download and package counts: **unverified** (no live run). Maintainer scripts never run: `crates/dpkg/src/archive.rs:3` (per the 2026-12-22 audit) |
| Flatpak runtime | `crates/loos-pkgd`, `tools/bwrap-shim.sh`, `boot/flatpak_test.sh` | The files exist. "`flatpak_test.sh` prints `hello from flatpak`" and the non-sandboxed claim: **unverified** (not run) |
| Boot support crates | `crates/kffi/src/support.rs` | `kmain.c` runs `report_selftest("support", loos_support_selftest(), 0x3ff)`; the support bits are constants such as `loos_btrfs::crc32c` (`support.rs:29-31`) |
| Executive object model | `crates/loos-kernel` (`lib.rs`, `ps.rs`, `seh.rs`, `smss.rs`) | The files exist. "Five host tests pass": **unverified** (not run in this check) |
| Registry hive | `crates/loos-registry` (`lib.rs`, `service.rs`, `vfs_store.rs`) | The files exist. Round-trip test claims: **unverified** (not run) |
| Persistence (apps only) | `src/kernel/boot/persist.c` | Header: snapshots what the compat filesystem gained since boot and restores it next start; two-checksum slots (`persist.c:1-8`). Behaviour across a real reboot: **unverified** (not run) |

Counts measured 2026-12-23: `src/` C files total 22,768 lines
(`find src -name '*.c' | xargs wc -l`). The previous snapshot's stub/TODO count
is dropped (**unverified**: marker counts depend on the search pattern). Three
"not implemented" notes were re-verified by `rg`: `src/win32/ntdll/ldr_api.c:7`
(PATH/SxS/KnownDlls), `src/win32/kernel32/strings.c:5` (locale collation),
`src/win32/kernel32/message.c:5` (`FORMAT_MESSAGE_FROM_HMODULE`).

## What it CAN do right now

- Build the kernel (`boot/build-kernel.sh`), the ISO (`boot/iso/build.sh`), and
  the host libraries/apps (scripts above); every build's success here is
  **unverified** except the `loos-shell` test build, which compiled and ran.
- Boot BIOS/UEFI loaders (`boot/bios`, `boot/uefi`) — QEMU boot **unverified**
  in this revision.
- Show its own desktop UI (`crates/loos-shell`, `Desktop::init` in
  `desktop.rs:1136`).
- Run a Linux program at boot via `loos.lin=` (`kmain.c:327`) and a Windows GUI
  program at boot via `loos.gui=`/`loos.win=` (`kmain.c:343`, `kmain.c:359`).
  From the desktop, Windows programs route to Wine (`crates/loos-shell/src/openwith.rs`),
  which ships only with `LOOS_WINE=1` (`boot/compat-modules.sh`).
- Keep installed compat apps across restarts via the `persist.c` snapshot
  (code verified; reboot behaviour **unverified**).
- Keep shell settings, accounts and crash dumps across restarts on installed
  systems (the `[shell]` slot; `crates/loos-shell/src/config.rs:285-299`
  `save_text`) — general user files do **not** persist (see header).

## What it CANNOT do yet

- **Keep general user data across a reboot.** Desktop files are the RAM
  `MemBackend` (`backend_mem.rs:1-3`), compat files are RAM `MemFs`
  (`crates/kffi/src/compat.rs:12`), and the btrfs data partition the installer
  formats (`install.c:546`) is never mounted (`support.rs:29-31` is constants
  only). Only `[shell]` settings, accounts, crash dumps, and the `persist.c`
  installed-apps snapshot survive (files cited in the header).
- **Use USB keyboards/mice or USB storage in the running kernel.** The xHCI
  controller is probed for a log line and dropped (`loos_xhci_probe`,
  `crates/kffi/src/sys.rs:191`); nothing in the kernel calls
  `Xhci::poll_input` (its only callers are host tests,
  `crates/loos-drivers/tests/usb.rs`). Input is PS/2 (`ps2.c` in
  `boot/build-kernel.sh:10`).
- **Run a Windows program from a default desktop build.** Double-click routes
  Windows files to Wine (`openwith.rs`), and Wine is shipped only with
  `LOOS_WINE=1` (`boot/compat-modules.sh`). The native Win32 layer runs via
  the `loos.gui=`/`loos.win=` boot parameters (`kmain.c:343,359`).
- **Run several compat programs at once.** "One compat program at a time: a
  second program … waits until the first exits" (`DEFERRED.md`).
- **Update anything but the kernel, or update a BIOS install.** UEFI installs
  update the kernel (desktop included) from a signed release
  ([`UPDATES.md`](UPDATES.md)); the loader and the compat payloads change only
  by reinstalling.
- **Enforce firewall rules or app permissions.** Both are stored tables in the
  RAM backend (`backend_mem.rs` `fw_*`/`perm_*` at lines 462–526) with no
  enforcement caller; `src/net/fw.c` is not in `boot/build-kernel.sh`
  (verified: no `fw` in that script). See `docs/SETTINGS-AUDIT.md`.
- **Show a fully green test suite.** Measured here: the same 2 `loos-shell`
  failures before and after the Settings change (named in the header), plus
  an intermittent parallel-only `text::tests::renders_pixels_like_c` failure
  in files outside that change. Workspace/CTest state: **unverified**.
- **Boot on real hardware, install in QEMU, or pass the `boot/*_test.sh`
  scripts.** All **unverified** in this revision (none were run).

## The things called "kernel" — don't mix them up

1. **The real boot kernel:** `src/kernel/boot/` (`entry.S` `_kstart`,
   `kmain.c`, `install.c`, `persist.c`, …) plus the BIOS/UEFI loaders in
   `boot/bios` and `boot/uefi`, linked by `boot/build-kernel.sh`. This is the
   kernel the ISO and `./loos qemu` boot.
2. **The portable model headers:** `src/kernel/core.h` and `src/kernel/mm.h`
   are the only files beside `src/kernel/boot/` (`ls src/kernel`). There is no
   `src/kernel/core.c` or `src/kernel/mm.c` on this branch — the previous
   snapshot's description of them was stale.
3. **The NT 5.2 study tree:** booted via `./loos qemu-nt`
   (`loos` script case `qemu-nt` → `remote/run-qemu.sh`), an external tree,
   not LoOS.

## Virtue signals

- The remaining known gaps are written down in the code (`DEFERRED.md`,
  `docs/SETTINGS-AUDIT.md`, per-file headers) rather than only in this page.
- The measured test result above is reproducible with the command in the header.

## Near-term critical path

In dependency order, with the evidence for each blocker:

1. **Persistent filesystem** — mount the btrfs the installer formats, or pick
   another on-disk FS, and point the shell and compat layers at it. Today:
   RAM backends only (`backend_mem.rs:1-3`, `compat.rs:12`,
   `install.c:546` mkfs with no kernel mount caller).
2. **Honest UI** — done for Settings in this revision
   (`docs/SETTINGS-AUDIT.md`); the seeded demo files in `Desktop::seed_backend`
   (`desktop.rs:1065`) remain.
3. **USB input/storage** — keep the xHCI controller alive and feed
   `Xhci::poll_input` into the input path (`sys.rs:191` currently drops it).
4. **Enforcement** — a real firewall/permissions consumer and a real update
   path (`docs/SETTINGS-AUDIT.md` lists the inert keys).
5. **Concurrency** — more than one compat program (`DEFERRED.md`).
6. **Green tests in CI** — fix the two measured `loos-shell` failures (header)
   and run the QEMU boot tests (**unverified** here that CI does).

## Scope note (full-OS backlog)

The board also tracks the work to make LoOS a *complete* OS: HAL and full
virtual memory, real drivers (storage/USB/display/audio/NIC), filesystem
drivers, networking + firewall, security (accounts/logon/UAC/disk
encryption/code signing), the package managers, the installer + recovery + OTA
updates, and the long tail of Win32/system-app/accessibility/diagnostic work.
Board state itself is **unverified** here; see `docs/DEVELOPMENT.md` and
`docs/AGENTS.md` for the category/owner routing.
