# LoOS Store

The graphical app shelf (`crates/loos-shell/src/apps/store.rs`) and its catalog/model
(`crates/loos-store`). One window, four worlds: native LoOS, Windows, Linux and macOS apps.

![LoOS Store](../shots/store.png)

## What it is

A front-end to the app catalogues of others. Nothing listed is compiled in, except LoOS's own apps and the small shelf that
Discover shows until the sources have answered. Opening the Store asks three of them for what is popular; no account, no usage
reports.

| Source | What there is | Without a search | Installs |
|---|---|---|---|
| **Winget** | Microsoft's own index (`source.msix`, 17,672 apps on 2026-12-25; 23 MB, fetched once per start) | everything, by name | the manifest's installer, SHA-256 |
| **Chocolatey** | `community.chocolatey.org/api/v2` (about 10,000 packages) | the most downloaded first | the package (SHA-512) and the installer it names (SHA-256 or SHA-512) |
| **Flathub** | `flathub.org/api/v2` (3,439 apps) | the most installed first | with the real Flatpak, in its sandbox |
| **Snap Store** | `api.snapcraft.io` | featured, then its 20 categories; it has no full list | SHA3-384, unpacked with the base and runtimes it names; not confined |
| **Ubuntu** | the signed index (73,000 packages, 20 MB) | programs, without libraries | the `.deb` files and what they need |

Lists are endless: the next page is fetched when the end comes near (at most 5,000 rows; a search finds the rest). Searching in
Discover asks one source after the other and shows each answer at once; apps called like the search come first. The filters
*Windows*, *Linux* and *LoOS* choose sources, and the categories are translated into each source's own (`loos_pkgd::catalog`).

## Windows apps

`crates/loos-shell/src/pkgd.rs` (`install_windows` to `installed`):

1. The download is checked. A program or an archive is there at once and goes to Start.
2. An installer runs in Wine without questions: with the manifest's switches, or the usual ones of its kind (`Installer::command`).
   If nobody knows them, it opens and asks.
3. A script (`var/lib/loos-apps/<app>.job.sh`) runs it and notes how it ended. The Store then looks for what is new: shortcuts in
   Wine's Start menu and on its desktop, or a program in a new folder. The one called like the app becomes its Start entry; other
   shortcuts are listed too, except uninstallers.
4. *Remove* runs the app's own uninstaller, which Wine listed as new after the installation.

*Updates* compares the versions of these apps with what Winget and Chocolatey have now.

**Chocolatey without PowerShell.** Its packages install with PowerShell scripts, and LoOS has no PowerShell. Nearly all of them fill
in a table and call one helper. `crates/loos-pkgd/src/pwsh.rs` reads that much of the language and runs nothing. If the address, the
checksum or the switches depend on something it does not know, the package is refused with the reason. So are MD5 and SHA-1
checksums. Of 29 popular packages 24 could be installed; not Firefox, Edge and the Visual C++ runtimes, for example.
`cargo run -p loos-pkgd --example choco -- 1` tries the first page. Not more at once: the server then refuses for a while.

**Wine** comes from the Wine project's Ubuntu repository when it is missing (`Source::winehq`, its key is built in, and it may only
supply packages called `wine-...`). Ubuntu's own Wine cannot run 32-bit programs, which most installers are. LoOS takes the 64-bit
package and the Windows half of the 32-bit one, so no 32-bit Linux libraries are needed, and leaves out debug data
(`loos_pkgd::pe`): 364 MB instead of 1.4 GB. This takes 3 to 4 minutes, once; an app after that about 20 seconds.

## Tests

- `cargo test -p loos-pkgd -p loos-shell -p loos-store`
- `cargo run -p loos-pkgd --example live [word]` asks every source once and says what it understood.
- `cargo run -p loos-pkgd --example plan -- wine-stable` shows what a package brings along.

Seen in LoOS on 2026-12-25, from an empty disk: 7-Zip from Winget and Notepad++ from Chocolatey, installed, opened from Start, and
7-Zip still there after a restart.

Known: an app opened in the seconds after an installation can fail to show its window, because Wine is still ending its session;
opening it again works.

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

One installation runs at a time.

![Updates and the package index](../shots/store-updates.png)

The Snap view is also a real installer: Snap Store metadata, SHA3-384 verification, extraction into `/snap/<name>`, and the
base and runtimes that the snap names. Snaps are not confined.

**Flathub installs run the real Flatpak client**, in a terminal window that shows its progress: `flatpak install --user` with the
app's `.flatpakref` from `dl.flathub.org`. If Flatpak is missing, the Store first installs Ubuntu's (verified `.debs` from the
index). The app runs in Flatpak's own sandbox, by the real bubblewrap ([FLATPAK-SNAP.md](FLATPAK-SNAP.md)).

Windows apps: see [above](#windows-apps). LoOS's own apps are always there, and `Open` starts them.

There is no account and no telemetry. The only network traffic is to the sources,
and the shell shows what it contacts.

**Trust today:** HTTPS + OpenPGP-verified `InRelease` + Release/Index/Package SHA-256 and size
checks. Ubuntu's packages need a key of the bundled Ubuntu archive keyring, Wine's the Wine project's; unsigned
`Release` is not accepted by the production path.

**Transport:** package traffic uses a separate raw fetch path (64 MiB cap), so `universe`
(~19 MiB `Packages.gz`) and ordinary `.deb` files are supported. The browser's 4 MiB page
cap does not apply to `pkgd`.

**Runtimes:** Flatpak and Snap fetch the runtimes an app needs, once each: the first GNOME app from Flathub is a download of
about 900 MB, the first one from the Snap Store of 1.1 GB. See [FLATPAK-SNAP.md](FLATPAK-SNAP.md).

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

- Confinement and updates of snaps.
- Updates for Linux apps; macOS apps from a source.
- No maintainer scripts, conffiles, triggers, or multiarch co-install policy.
- The ownership DB records installed files; upgrade/rollback is not transactional across a
  power loss yet.
