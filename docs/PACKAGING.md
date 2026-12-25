# LoOS — package managers (winget + apt, native)

LoOS ships **two first-class package managers built into the OS**: a
**winget-compatible** manager for Windows software, and a **native apt/dpkg**
engine for Debian/Ubuntu software. Both run on the LoOS kernel directly — not in
a VM, not in a chroot, not emulated (see [LINUX-COMPAT.md](LINUX-COMPAT.md) for
why native Linux binaries run at all). One daemon, one solver, one trust model,
one CLI.

## Why two

The user's workload is both Windows apps (the rebranded corpus, [COMPAT-APPS.md](COMPAT-APPS.md))
and Linux software (Debian/Ubuntu tooling, [LINUX-COMPAT.md](LINUX-COMPAT.md)).
Rather than pick a side, LoOS exposes both ecosystems through one package
service so `loos pkg install` works the same for a `.msix` and a `.deb`.

## The one service (`pkgd`)

`pkgd` is a single system service. Front-ends (CLI, the [LoOS Store](STORE.md) UI, MSI/APPX
shell integration, `apt`/`winget` shims) all talk to it. It owns:

- the **install database** (what is installed, from which source, which files it
  owns, its version and dependencies),
- the **dependency/version solver** (a shared SAT solver, `pkgapsolver`),
- the **download cache** and mirror selection (`pkgcache`),
- **transactional install/upgrade/rollback** (`pkgrollback`),
- the **trust gate** (`pkgtrust`) — every package must be signed by a trusted
  key or explicitly allowlisted, and every install is checked against the
  privacy rules (no telemetry, no unapproved egress).

## Format support

| Format | Engine | Notes |
|---|---|---|
| `winget` manifests (YAML) | `pkgwinget` + `pkgwingetman` | install/search/upgrade/source; community + custom REST sources |
| MSIX / APPX | `pkgmsix` | install/register/provision; per-app capability model |
| MSI | `pkgmsi` | msiexec-compatible engine + custom actions |
| `.deb` | `pkgapt` + `pkgdpkg` | native apt/dpkg: install/remove/upgrade, `/var/lib/dpkg` status db |
| apt repositories | `pkgaptrepo` | `sources.list`, GPG signature verification, mirror selection |
| distro base | `pkgbase` | bootstrap an Ubuntu/Debian rootfs into a LoOS namespace |

## Native apt (not a chroot)

The apt engine installs `.deb` payloads **into the LoOS namespace** using the
Linux VFS layer (`linfs`) built for [LINUX-COMPAT.md](LINUX-COMPAT.md): `/usr`,
`/etc`, `/var` are real LoOS filesystem paths that Linux binaries resolve to,
and `ld.so` + glibc come from the same package set. This is the same machinery
that runs an unmodified dynamic Debian binary (`L3`), so an installed package
runs for the same reason a copied-in binary does.

## CLI

```bash
loos pkg install <name|file>     # resolve across all sources/formats
loos pkg remove <name>
loos pkg update                  # refresh source metadata
loos pkg upgrade [name]          # upgrade all, or one
loos pkg search <query>
loos pkg list                    # installed
loos pkg info <name>             # versions, source, files, deps
loos pkg source add|remove|list  # winget sources + apt repos
```

`winget` and `apt` are also provided as thin shims so existing scripts work:

```bash
winget install 7zip.7zip
apt-get install -y build-essential
```

## Implemented today (`pkgd` / apt slice)

The apt half is wired end to end behind the Store:

| Piece | Where | What works |
|---|---|---|
| Source config | `crates/loos-pkgd/src/sources.rs` | `sources.list` one-line + deb822 `.sources`, `[arch=...]`, HTTPS policy, private HTTP mirrors, pool URL safety |
| OpenPGP | `openpgp.rs` + `keys/ubuntu-archive-keyring.gpg` | v4 RSA signatures, SHA-256/384/512, clearsigned `InRelease`, dash-unescape, CRLF canonicalisation, issuer key lookup |
| Release | `release.rs` | Suite/date/Valid-Until checks, `SHA256:` entries, size + hash verification |
| Index | `index.rs` | `Packages` parsing, gzip (including trailing empty members), newest-version selection |
| Service | `service.rs` | signed refresh → resolve → download → verify → unpack; dependency plan with base libraries filtered |
| Transport | `crates/loos-shell/src/pkgd.rs` | raw native HTTPS/TCP (`loos_pkg_fetch`, 64 MiB cap), `/etc/apt/sources.list`, backend file sink |
| Payload | `crates/dpkg/src/archive.rs` | ar + tar, `data.tar` and `data.tar.zst` (ruzstd), path-escape rejection |
| Ownership | `crates/loos-shell/src/pkgd.rs` + `crates/pkgstate` | per-package file ownership at `/var/lib/loos-pkg/owned.tsv` |
| Run | `pkgd` + `openwith` | installs into `/programs`, sets exec bits, discovers `/usr/bin/<name>`, `open_file()` hands it to `loos_compat_run` |

Default source: `https://archive.ubuntu.com/ubuntu noble main restricted universe multiverse`.
The live noble `main`+`universe` index is **≈70,854 packages**. Real verified proof against
the live archive:

```bash
cd crates
# offline mirror tree of InRelease, Packages.gz and pool files
cargo run -p loos-pkgd --example mirror -- /tmp/ubuntu hello
cargo run -p loos-pkgd --example mirror -- /tmp/ubuntu nano   # + libtinfo6/libncursesw6
cargo run -p loos-pkgd --example verify -- /tmp/ubuntu/dists/noble/InRelease
```

`hello` installs 15 files; `nano` installs its dependency plan (`libtinfo6 → libncursesw6 →
nano`). The Store's **Ubuntu packages** view searches the same index and installs any hit.

### Flatpak and Snap

- **Snap** (`crates/loos-pkgd/src/snapstore.rs`, `snap.rs`, `snaprun.rs`): metadata from `v2/snaps/info/<name>`, SHA3-384 and size
  checked before anything is unpacked, big images in pieces of 64 MB, extraction into `/snap/<name>` with LoOS's own SquashFS
  reader (gzip, xz, zstd, LZO), then the base and the runtimes the snap names, once each. Not confined.
- **Flatpak**: the real client with its real sandbox; Ubuntu's `flatpak` is installed from the index when it is missing.

What works and what does not: [FLATPAK-SNAP.md](FLATPAK-SNAP.md).

## Privacy

Package management is the one place the OS talks to the network a lot, so the
rules are explicit: metadata/downloads go only to the configured sources over
TLS; **no** usage telemetry, no install-behavior reporting, and every fetch is
recorded locally and visible in the privacy LED / `NetMonitor` backend
(`bNet`). The privacy lint in CI (`cipri`) gates any code path that could open
an outbound socket outside this service.

## Tasks

Owned in `pkg` (sol/heavy) unless noted: `pkgd`, `pkgapsolver`, `pkgwinget`,
`pkgwingetman`, `pkgmsix`, `pkgmsi`, `pkgapt`, `pkgaptrepo`, `pkgdpkg`,
`pkgtrust`, `pkgrollback`, `pkgoffline`, `pkgcache`, `pkgcli`, `pkgbase`
(lin-base), `pkgwsl`, plus the **LoOS Store** UI (`lostore`).
