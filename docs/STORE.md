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
| **Flathub** | `flathub.org/api/v2/appstream` id list + per-app metadata | browse-only in this build |
| **Winget** | Microsoft's own `source.msix` → `Public/index.db` (16,709 packages) | browse-only in this build |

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
AppArmor and full confinement exist. Flathub and Winget are searchable catalogues in this
build; their installers are the next step and the UI says so instead of pretending.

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

**Runtimes:** The Ubuntu view can install the `flatpak` and `snapd` packages from the index,
but starting Flatpak sandboxes or snaps needs kernel facilities LoOS does not have yet
(squashfs mounts, user/mount namespaces, bubblewrap/AppArmor). The Store does not pretend
those runtimes work. See [PACKAGING.md](PACKAGING.md).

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
