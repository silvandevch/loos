# Flatpak and Snap on LoOS

Flatpak installs and runs apps in its real sandbox, from the Store too. Snaps install and start with the runtimes they name,
without a sandbox.

## What runs today

- **Flatpak**: the real `flatpak`, `libostree` and bubblewrap. `flatpak install` checks a runtime and an app out of a repository,
  and `flatpak run` starts the app in namespaces of its own (users, mounts, processes), with Flatpak's seccomp filter, on the
  session and system bus that LoOS has built in. `tests/lin/sweep/flatpak.sh` proves it with a small runtime and app that it
  builds itself: `boot/lin_sweep_test.sh flatpak`.
- **Apps from Flathub**: the Store has the real `flatpak` install them for the user, in a terminal window that shows the progress.
  GNOME Text Editor was installed (7 parts, 900 MB) and works, with its sandbox, on 2026-12-25. From inside it, a link opens in
  the LoOS browser.
- **Snap**: the Snap Store client downloads the published `.snap`, verifies SHA3-384 and size and extracts it, and once each its
  base and the snaps that it takes libraries from (`plugs` with `interface: content` and a `default-provider`: GNOME, Mesa, KDE).
  `crates/loos-pkgd/src/snaprun.rs` makes the start script from `meta/snap.yaml`: base and runtimes are shown where the snap
  expects them (`tools/loos-bind.c`), `layout`, `environment`, `command-chain`, and a `snapctl` that says which plugs are
  connected. It runs with the user's full access. Theme snaps are left out.
- `boot/flatpak_test.sh` installs Ubuntu's `flatpak` with all it needs from the signed index (112 packages, 93.7 MiB) and runs
  an app with it. It needs those downloads; it was not run again since the sandbox is real.

## What is missing

- **Portals**: network, location, links, notifications, settings and a few more ([LINUX-COMPAT.md](LINUX-COMPAT.md)). No file
  chooser and no document portal: an app sees the folders its manifest names.
- **overlay mounts**, AppArmor, systemd and the control socket of `snapd`.
- Files belong to the desktop user whatever a namespace says ([LINUX-COMPAT.md](LINUX-COMPAT.md), known gaps).
- Snaps' own services (`daemon`), hooks, and updates of installed snaps.

Where the machine that builds the file system has no bubblewrap, `tools/bwrap-shim.sh` takes its place, and nothing is confined.

| Runtime need | Flatpak | Snap | LoOS |
|---|---|---|---|
| `.deb` download, SHA-256, dependencies | yes | | yes; `Provides` (virtual packages) resolve |
| SquashFS | | yes | gzip/xz/zstd/LZO, fragments, blocks of zeros, symlinks |
| Snap Store metadata, SHA3-384 | | yes | yes |
| namespaces, `pivot_root`, bind mounts, capabilities | bubblewrap | snap-confine | yes ([LINUX-COMPAT.md](LINUX-COMPAT.md), Sandboxes) |
| seccomp | yes | yes | yes |
| session and system bus | yes | | built in |
| portals | yes | | some; no file chooser |
| AppArmor profiles | | yes | no |
| systemd, `snapd` socket | | yes | no |
