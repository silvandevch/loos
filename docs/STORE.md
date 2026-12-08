# LoOS Store

The graphical app shelf (`crates/loos-shell/src/apps/store.rs`) and its catalog/model
(`crates/loos-store`). One window, four worlds: native LoOS, Windows, Linux and macOS apps.

![LoOS Store](../shots/store.png)

## What it is

A catalogue front-end. The curated shelf is local and offline; the **Ubuntu, Snap, Flathub
and Winget views are live searches over those projects' own indexes**, so the app list is not
hardcoded. Opening the store creates no account and reports no usage; a source is contacted
only when you search it.

| Source | Entries | Runs on |
|---|---|---|
| LoOS | 7 native built-ins | Native Rust SDK (`loos.h`) |
| Windows | 11 | Wine on the Linux layer / `loos-winrt` |
| Linux | 17 curated + every Ubuntu package | Native ELF through `loos-lin` (apt) |
| macOS | 7 | Mach-O through Prism |

Live views:

| View | Index | Install |
|---|---|---|
| **Ubuntu packages** | signed apt index, ≈70k packages (noble `main` + `universe`) | verified `.deb` + dependency closure |
| **Snap Store** | `api.snapcraft.io/v2/snaps/find` search | SHA3-384 + SquashFS extraction (non-sandboxed) |
| **Flathub** | `flathub.org/api/v2/appstream` id list + per-app metadata | `flatpakref`, Ubuntu `flatpak` closure when missing, CLI install + run (non-sandboxed shim) |
| **Winget** | Microsoft's own `source.msix` → `Public/index.db` (16,709 packages) | manifest + SHA-256 installer; archives extracted, installers staged for Wine |

The Winget view reads the same SQLite index the Winget client uses (`loos-pkgd::sqlite` +
`wingetidx`), not a scraped page. Snap and Flathub use their public JSON APIs. Nothing in the
live paths contains a hardcoded app list; the curated shelf remains for the LoOS-native,
Windows, Linux and macOS entries that ship with the system.

The curated shelf lives in [`crates/loos-store/src/catalog.rs`](../crates/loos-store/src/catalog.rs);
the live clients are [`crates/loos-pkgd/src/catalog.rs`](../crates/loos-pkgd/src/catalog.rs),
[`sqlite.rs`](../crates/loos-pkgd/src/sqlite.rs) and
[`wingetidx.rs`](../crates/loos-pkgd/src/wingetidx.rs). A curated entry names its source,
execution runtime, category, version, size, package id, license and search tags. A source filter, category filter, free-text search and the
`Discover / Your library / Updates` views are pure logic in
[`model.rs`](../crates/loos-store/src/model.rs).

## Layout

```
┌───────────────┬─────────────────────────────────────┬──────────────────┐
│ Discover      │  Discover                           │  [ app icon ]    │
│ Your library  │  search                             │  Name            │
│ Updates       │  ┌────────────┐ ┌────────────┐      │  publisher       │
│               │  │ card       │ │ card       │      │  [source] [run]  │
│ Sources       │  └────────────┘ └────────────┘      │  description     │
│ Categories    │  ┌────────────┐ ┌────────────┐      │  version / size  │
│               │  │ card       │ │ card       │      │  [ Install ]     │
│ Local only    │  └────────────┘ └────────────┘      │  runtime + note  │
└───────────────┴─────────────────────────────────────┴──────────────────┘
```

The rail carries the source colors (LoOS mint, Windows blue, Linux amber, macOS lilac).
Cards use the app's own accent for the monogram and selected halo. The detail panel is the
hero: large icon, source/runtime badges, description, facts and one primary action.

## Install model

**Linux apps are real installs from the configured apt mirror.** The Store calls
`pkgd` (`crates/loos-pkgd` + `crates/loos-shell/src/pkgd.rs`):

1. Read `/etc/apt/sources.list` (the default is Ubuntu noble `main restricted universe
   multiverse`).
2. Fetch `dists/noble/InRelease`, **verify its OpenPGP RSA signature** against the bundled
   Ubuntu archive keyring, then parse the signed text and check suite/date/Valid-Until.
3. Fetch + hash-verify + gunzip each `Packages.gz` (≈70k packages across `main` + `universe`).
4. Resolve the dependency plan with `loos-dpkg`; base libraries supplied by the Linux layer are
   filtered out, everything else is installed.
5. For every package: fetch the `.deb`, verify size and SHA-256, unpack `data.tar` (plain or
   zstd) into the writable **Programs** volume (`/programs`), and set executable bits.
6. Record file ownership in `/var/lib/loos-pkg/owned.tsv`; the Store can then Open a discovered
   `/usr/bin/<name>` through the Linux compatibility session.

The Updates page refreshes the same index and shows the release label and package count.
One mirror operation runs at a time; the Store paints “Contacting the mirror...” first.

![Updates and the package index](../shots/store-updates.png)

The Snap view is also a real installer: Snap Store metadata, SHA3-384 verification, SquashFS
extraction into `/programs/snap/<name>` and the default app command. It is non-sandboxed until
AppArmor and full confinement exist.

**Flathub installs run the real Flatpak client.** Pressing Install downloads the app's
`https://dl.flathub.org/repo/appstream/<id>.flatpakref`; if the Flatpak CLI is not in the
Programs volume yet, the Store first installs its Ubuntu dependency closure (verified `.debs`
from the apt index) and only then writes the launcher. The launcher adds the `flathub` remote,
runs `flatpak install --user` on the saved ref and `flatpak run` on the app id. Flatpak performs
the OSTree deployment itself; LoOS' `bwrap` replaces bubblewrap with a shim that performs no
mount, user or PID isolation, so the app runs **unsandboxed** and with `--no-session-bus`. The
status line and the detail panel say this rather than implying confinement.

**Winget downloads and verifies the real installer.** The index row carries its repository
path, so the Store fetches `manifests/.../<Id>.installer.yaml` from `microsoft/winget-pkgs`,
picks the `x64` entry (`neutral`, then `x86`), downloads `InstallerUrl`, and refuses the
package unless the bytes match `InstallerSha256`. A zip/MSIX/APPX payload is extracted under
`/programs/winget/<id>/app` and `run.sh` launches the main executable through Wine. An MSI or
EXE installer is kept at `/programs/winget/<id>/` with an `install.sh` that calls
`msiexec`/`wine` with the manifest's silent switches; if Wine is absent the script says so and
changes nothing. Windows software therefore lands on disk exactly as verified by Microsoft's
published hash, but a GUI installer cannot be completed without Wine's runtime.

Native built-ins are preinstalled and `Open` launches them through the desktop.
Windows and macOS entries are still local-library transactions until their runtime launch
paths are wired. Removing an installed Linux entry removes it from the library; the files
remain in place until the ownership database is persisted.

There is no account and no telemetry. The only network traffic is the configured mirror,
and the shell shows the fetch state before it starts.

**Trust today:** HTTPS + OpenPGP-verified `InRelease` + Release/Index/Package SHA-256 and size
checks. A key that is not in the bundled Ubuntu archive keyring is refused; unsigned
`Release` is not accepted by the production path.

**Transport:** package traffic uses a separate raw fetch path (64 MiB cap), so `universe`
(~19 MiB `Packages.gz`) and ordinary `.deb` files are supported. The browser's 4 MiB page
cap does not apply to `pkgd`.

**Runtimes:** A Flathub action installs `flatpak` from the Ubuntu index when it is missing.
`boot/flatpak_test.sh` proves a real Flatpak runtime and app launching inside LoOS through the
non-sandboxed `bwrap` shim; the Store's launcher drives the same CLI, fetches the app ref and
writes the deployment under `~/.local/share/flatpak`. Snaps are extracted and their binaries
run directly. Neither runtime is confined: there is no seccomp filter, AppArmor profile,
mount/user/PID namespace, portal or session bus. See [PACKAGING.md](PACKAGING.md).

## Adding an app

Append one record to `CATALOG` in `crates/loos-store/src/catalog.rs`:

```rust
app(
    "mozilla.firefox.windows",   // stable id
    "Firefox",                   // name
    "Mozilla",                   // publisher
    Source::Windows,
    Runtime::Wine,
    Category::Internet,
    "141.0",
    72,                          // MB
    "One-line card summary.",
    "A short paragraph for the detail panel.",
    "Mozilla.Firefox",           // winget / apt / Prism bundle
    "MPL-2.0",
    "web browser mozilla privacy", // search tags
    0xFFFF_7A45,                 // tile accent
)
```

Native built-ins use the `native(...)` helper with a Start target and `preinstalled: true`.
The catalog tests enforce unique ids, all four sources, matching source/runtime pairs and a
launch target for every native entry.

## Files

| File | Role |
|---|---|
| `crates/loos-store/src/catalog.rs` | Curated entries, source/category/runtime labels and colors |
| `crates/loos-store/src/model.rs` | Search, filters, selection, install transaction, library text format |
| `crates/loos-pkgd/src/*` | apt sources, OpenPGP InRelease verification, Release/Index, download, install plan |
| `crates/loos-shell/src/pkgd.rs` | Native HTTPS transport, `/etc/apt/sources.list`, backend file sink |
| `crates/loos-shell/src/apps/store.rs` | GUI: rail, header, card grid, detail panel, toast, persistence, mirror jobs |
| `crates/loos-shell/src/ui.rs` | `textfield_left` padding used by the search field |
| `shots/store.png` | Review render (`snap --store`) |

## Verify

```bash
cd crates
cargo +1.97.1 test -p loos-store -p loos-pkgd -p loos-dpkg -p loos-shell
cargo run -p loos-shell --example snap -- /tmp/loos-shots --store
cargo run -p loos-pkgd --example mirror -- /tmp/ubuntu hello   # offline mirror tree
cargo run -p loos-pkgd --example mirror -- /tmp/ubuntu nano    # resolves libtinfo6/libncursesw6
cargo run -p loos-pkgd --example verify -- /tmp/ubuntu/dists/noble/InRelease
```

## Not done yet

- Flatpak and Snap **runtimes**; their package managers install from the Ubuntu index, but the
  kernel lacks squashfs mounts, OSTree and user/mount namespaces. See [PACKAGING.md](PACKAGING.md).
- Windows/macOS entries still add to the local library without an installer download; their
  launch path exists for programs copied into the Programs volume.
- No maintainer scripts, conffiles, triggers, or multiarch co-install policy.
- The ownership DB records installed files; upgrade/rollback is not transactional across a
  power loss yet.
