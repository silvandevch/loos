# Flatpak and Snap on LoOS

This page states the honest boundary. Both formats now **install real payloads and launch apps**;
neither is sandboxed yet. The remaining gap is confinement (namespaces, seccomp, AppArmor,
portals), not downloading or deployment.

## What runs today

- **Flatpak** — the Ubuntu `flatpak` package and its full dependency closure install from the
  signed index (112 packages / 93.7 MiB verified). Inside LoOS the real `flatpak` CLI runs,
  opens a user installation, resolves a runtime, builds bubblewrap's argument vector and
  launches the app. `boot/flatpak_test.sh` boots LoOS and prints `hello from flatpak`.
- **Snap** — the Snap Store client downloads the published `.snap`, verifies SHA3-384 and size,
  extracts SquashFS, reads `meta/snap.yaml` and launches the default app. It is non-sandboxed.

## What is not claimed

- **No sandbox.** `tools/bwrap-shim.sh` speaks bubblewrap's `--args`/`--info-fd`/`--sync-fd`
  protocol and resolves `/usr` and `/app` to the deployment directories, but it performs no
  mount, user, PID or network isolation. The app runs with the user's full access.
- **No seccomp/AppArmor enforcement** (syscall 317 `seccomp` still returns `ENOSYS`).
- **No Portals** and no session bus. Flatpak is run with `--no-session-bus --no-a11y-bus
  --no-documents-portal`; a system bus (`dbus-daemon`) is provided because Flatpak queries the
  system installation before launch.
- **No OSTree client of our own.** Flatpak's `libostree` is the Ubuntu build installed from the
  archive; LoOS does not reimplement the object store.

## Status by layer

| Runtime need | Flatpak | Snap | LoOS today |
|---|---|---|---|
| `.deb` download + SHA-256 + dependency closure | yes | – | **implemented**; `Provides` (virtual packages) resolve |
| squashfs read/extract | – | yes | **implemented** (gzip/xz/zstd, fragments, symlinks) |
| Snap Store metadata + SHA3-384 | – | yes | **implemented** |
| real CLI / app launch | yes | yes | **implemented, non-sandboxed** |
| user + mount namespaces (`unshare`, `setns`) | bubblewrap | snap-confine | **partial**: per-process mount table, `unshare`, `mount`/`umount2`/`pivot_root`, `/proc/self/ns/*` fds, `setns(mnt)`, writable uid/gid maps, `getuid` 0 |
| overlay/bind mounts | yes | yes | bind/tmpfs/proc/dev/sys in the process mount table; overlay not yet |
| PID namespace | yes | yes | not implemented (`unshare(CLONE_NEWPID)` → `EINVAL`) |
| real uid/gid credential mapping | yes | yes | maps accepted; file ownership checks still use the host uid |
| seccomp-bpf | yes | yes | not implemented |
| AppArmor-style profiles | – | yes | not implemented |
| session D-Bus + portals | yes | – | system bus runs; no session bus or portal |
| systemd/snapd control socket | – | yes | no systemd |

## Correct implementation order

1. ~~squashfs read-only reader + extractor~~ — done.
2. ~~namespace fds, `setns(mnt)`, writable uid/gid maps, per-process hostname~~ — done.
3. **PID namespace, real credential translation, overlayfs** — next kernel work. This is what
   lets `bwrap` itself replace the shim.
4. **seccomp-bpf and AppArmor-style profiles** — enforced at exec.
5. **session D-Bus + xdg-desktop-portal** — needed for GUI Flatpak apps and file pickers.
6. Only then claim a sandbox. Until then the Store and these docs say "non-sandboxed".

## What the Store does now

The **Ubuntu packages** view installs `flatpak`, `snapd` and their dependencies from the signed
index. The Snap entry installs and launches from the Snap Store. Flatpak apps launch through the
shim in `boot/flatpak_test.sh`; there is not yet a Flathub remote browser in the Store.
