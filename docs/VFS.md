# LoOS VFS: one tree, on disk

**Status: approved 2026-12-23, being built.** Covers audit F1, F2, 2.4 and P0 items 2-3.

## Today (traced in the code)

| Who | Path | Store | After a reboot |
|---|---|---|---|
| Files, Notepad, browser, icons, screenshots, Store | `ShellBackend` → `backend_mem.rs` | `MemBackend` (RAM, 1024 nodes, 64 files, 4 MiB each) plus demo data from `seed_backend` | lost |
| The same apps below `/programs` | `MemBackend::route` → `kffi/compat.rs` | `MemFs` (RAM over the boot tar) | `persist.c` snapshot |
| Linux, Wine, macOS programs | `LinSystem` → `LinFs` → `MemFs` | the same `MemFs` | `persist.c` snapshot |
| Settings, accounts, crash dumps | config area, dump area | disk | kept; not changed here |

**`persist.c`** writes every changed `MemFs` entry to a separate "LoOS apps" partition (a quarter of the disk), in two alternating
checksummed slots. That is sound against torn writes, but:
- deletions are not recorded: a deleted or renamed boot-image file comes back, and removing the *last* changed file is never saved
  (`len == 0` is reported as "partition too small");
- it does not run while a program runs, so a power cut loses the whole session;
- each save rewrites everything, and each boot loads everything into RAM;
- it never sees the desktop's files.

**The btrfs crates cannot write files.** `loos-btrfs*` read, check, scrub and resize; no code creates, edits or deletes a file. The
write path (allocator, copy-on-write trees, checksums, commit) is new work and the largest part of this job.

## Design

```
Files, built-in apps ── ShellBackend ─┐
                                      ├─ Vfs (loos-vfs MountManager)
Linux / Wine / macOS ── LinFs ────────┘    /                          Overlay: upper = btrfs (installed) or RamFs (live)
                                           │                                   lower = boot image, read-only, in RAM
                                           /tmp /run /dev/shm /var/tmp /var/cache   RamFs
```

1. **One `Vfs`**, the existing `MountManager`, owned by `kffi/compat.rs`. `FileSystem` gains chmod, times, statfs and sync. `MemFs`
   becomes its RAM backend. A rename across mounts returns `EXDEV`.
2. **Overlay.** Changes go to the upper layer; deletions are whiteouts in the Linux overlayfs format (0:0 character device,
   `trusted.overlay.opaque`). A system update replaces the lower layer without touching user files. The volume mounted on
   Linux shows plain `/home/user/...`.
3. **Desktop.** `MemBackend` keeps settings, firewall and process data; its file calls go to the Vfs. Its file limits go away. Over-long
   paths are refused: today they are cut at 159 bytes, so an operation can hit a different file. `/programs/x` stays as an unlisted
   alias of `/x` for saved pins. Demo files move to test code; volumes show real sizes only. Programs get `HOME=/home/user`, the
   folder Files opens (Wine's prefix stays `/home/.wine`).
4. **btrfs writer** (new module in `loos-btrfs-ops`, from the format spec, no copied code). Scope: what our mkfs makes, i.e. one device,
   single profile, crc32c, plus chunk allocation. Files, directories, symlinks, modes, times; no compression, snapshots or real
   hard links yet. Anything else mounts read-only with a message.
5. **Commit.** New data and tree blocks go to free space → flush → superblock → flush → mirror. Freed blocks are not reused before the
   commit is durable, so a cut leaves the old or the new state. Commits run on `fsync`, once a second when dirty (also while a
   program runs), at program exit and at power-off. An I/O error turns the volume read-only and says so.
6. **Only our own volume is ever mounted.** The installer stores the btrfs UUID in the system configuration and the kernel mounts only that.
   Existing installs, which have no UUID, match on the boot disk plus label `LoOS`. Today's `system_volume()` takes the first
   btrfs it finds, which on a dual-boot PC may be another Linux.
7. **`persist.c` is retired.** First boot imports the newest snapshot into btrfs, commits, and only then marks the old partition
   imported. The partition is left in place, unused. New installs do not create it. The import code is removed one release later.

## Tests

- **Host:** record every device write of a random file workload; rebuild the disk at 1000 cut points, including lost and reordered
  unflushed writes; each must pass `btrfs check` and hold the last committed files.
- **QEMU `boot/fs_persist_test.sh`:** install; create, edit and delete a file through the Files backend and from a Linux program; reboot; compare.
- **QEMU power cuts:** kill the machine at random times, then `btrfs check`. A killed QEMU does not lose cached writes, so the disk is
  also logged with `blklogwrites` and replayed to its flush points.

## Limits and risks

- Everything runs in the one kernel loop, so a large commit can stall the desktop. The disk drivers flush after every write call: safe, but slow.
- Metadata has a single copy. A disk whose metadata goes bad is detected, not repaired.
- If another Linux adds features to the volume (such as a free-space tree), LoOS mounts it read-only.
- Folder listings cut names at 63 bytes (`FsEntry`, a C structure). Operations on such a cut name are refused.

## Changes outside my files

- **Sonnet's:** `kffi/sys.rs` (four uses of the type name `MemFs`); a few lines in `kmain.c` and `shellhost.c`, in their own commit.
- **Nobody's:** `loos-lin/src/sys.rs` (`fsync` does nothing today) and `vfs.rs`, `install.c`, `kernel.h`, `shellabi.h`,
  `boot/build-kernel.sh`, `boot/run-desktop.sh` (its `apps.img` becomes a btrfs disk), `tools/lin-rootfs.sh` (home in passwd).

## State (2026-12-23)

All of the above is in place. `boot/fs_persist_test.sh` runs the QEMU tests; `cargo test -p loos-btrfs-ops --test rwfs` the host ones.
`persist.c` is now `crates/kffi/src/persist.rs`: it finds the system volume and imports the old snapshots. `loos.data=<uuid>` on the
kernel command line names the volume of a system that is not installed (`boot/run-desktop.sh`, tests).
