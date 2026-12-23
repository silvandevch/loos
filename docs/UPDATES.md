# LoOS — updates

An installed LoOS updates itself from **Settings → Updates**: check, download, verify, restart. With
*Check automatically after sign-in* on (off by default, also asked by the installer) it checks once per
start and shows a notification; it never installs by itself.

## How an update works

1. LoOS hashes (SHA-256) everything installed that a release could replace: all modules and drivers, the standard files in
   `/system/files`, the kernel, the boot loader and the modules on the boot partition.
2. It fetches the newest release's hash list and checks its signature.
3. It compares. If the release is newer, or if it is the installed version but files differ from it, *Download and install*
   appears. If everything matches, it says so. An older release is never installed.
4. Only files whose hash differs are downloaded; the others are copied from what is installed. Each is checked against the
   list. A download that was cut short goes on where it stopped.
5. The new set is put together beside the installed one, read back from the disk and checked once more, and tried at the next
   start (see below).

A damaged or changed module is repaired the same way. Modules you added yourself are not in the list and stay as they are.
Since a module only fits the kernel it was built with, most of them change with every version; what an update saves is mainly
the unchanged files, and a repair fetches just the damaged one.

## What protects an update

- The hash list is signed (ECDSA P-256, SHA-256). The private key exists only on the release
  laptop (`~/.config/loos/update-signing-key.pem`); the public half is
  `crates/loos-update/update-key.pub` and is built into the kernel. The web server holds no key,
  so taking it over is not enough to ship code.
- Every module inside an update carries its own signature as well, checked when it loads ([`MODULES.md`](MODULES.md)).
- The signed list fixes the size and SHA-256 of every file, and never makes LoOS install an older version: only a **newer** version or a
  repair of the installed one is accepted, so an old signed release cannot be replayed as a downgrade.
- The new kernel is written beside the old one (`\LOOS\KERNEL.NEW`) and tried **once** by the boot
  loader, together with its own modules: those that reach the disk beside the old ones (`\LOOS\*.NEW`), the rest in
  `/system/next` on the root volume. All of it becomes the installed version after the new kernel has run the desktop for
  ten seconds; if it never gets there,
  the next power-on starts the old kernel and LoOS says the update did not start.
  A kernel that hangs needs that power cycle from you: there is no watchdog.

An attacker on the server can still withhold updates (serve the old list). The site is
<https://loos.farted.net>. If the domain does not deliver a valid update list or kernel, LoOS asks
`http://92.5.150.102/updates` instead (releases up to 0.1.2 only ask there). That traffic is plain HTTP: it can be
read and blocked, not forged. A configured `updates.mirror` has no fallback.

## Limits

- UEFI installs only, made with this version or later (the loader must know how to try a kernel). BIOS
  installs and live media can check but not install.
- The kernel, its modules (the desktop and all drivers among them) and the boot loader are updated.
- The Windows/Linux/macOS
  program payloads (`WINROOT.BIN`, `INITRD.BIN`) are replaced by reinstalling; boot options and settings are yours.
- A new loader is tried once, started by the installed one, and replaces it only after booting the new kernel. The
  loaders up to 0.1.3 cannot do that: theirs is replaced once the new kernel has run, without a trial.

## Systems from before modules (0.1.0 to 0.1.3)

They update with their own updater, unchanged: *Check for updates*, *Download and install*, restart. What they know is
`latest.txt`, a signed list with one file, the kernel, which they download and try once. So the kernel named there is a
**bridge** (`boot/build-bridge.sh`): the release's kernel with its modules, root volume and boot loader packed inside. It is
smaller than the kernels those versions had.

On its one try the bridge loads the storage drivers and btrfs from itself, puts the release's modules on the system volume
(`/system/next`) and starts the desktop from there. After ten seconds on the desktop it becomes the installed kernel, the
boot loader is replaced by one that knows modules, and the boot partition gets the modules it needs with their lines in
`BOOT.CFG`; your boot options stay. If power fails in between, the next start goes on with it. If the bridge does not get
that far, the old version starts again, by itself if the bridge cannot reach the disk.

Accounts and settings are kept, and the old version stays on the disk as the previous one: the recovery media can go back to
it. (Files on the desktop were never kept over a restart by these versions; from the first release with modules on they are.) From then on the system
updates like any other: the list names the bridge's hash too, so it counts as that release's kernel.

This is why `struct loos_bootinfo` (`src/kernel/boot/bootinfo.h`) must not change, only get additions behind it: loaders and
kernels from before and after modules meet in both directions.

BIOS installs of these versions cannot update, as before: their loader cannot try a kernel. Install again from the ISO.

## Publishing a release

On the release laptop:

```bash
# raise `version` in crates/Cargo.toml first
python3 server/release.py publish --notes "What changed, in one line"
```

This builds the kernel, its modules, the bridge kernel and the ISOs, writes and signs the two lists
(`latest-modules.txt`, and `latest.txt` for systems up to 0.1.3), and uploads them with the docs to the `server` SSH host
(`/var/www/loos`). `--no-upload` leaves the result in `out/www` for a look. `release.py site` uploads
the docs and deploys the web server.

## The web server

`server/web` is a small Go program: download page, docs rendered from Markdown, and the release files.
nginx forwards to it on `127.0.0.1:18100`. First-time setup, as root on the server:

```bash
install -d -o ubuntu -g ubuntu /var/www/loos /opt/loos-web
install -m 644 loos-web.service /etc/systemd/system/
install -m 644 nginx-loos.conf /etc/nginx/sites-available/loos
ln -s /etc/nginx/sites-available/loos /etc/nginx/sites-enabled/loos
# before the first nginx reload, with the two port-80 blocks only (the third needs the certificate):
certbot certonly --webroot -w /var/www/letsencrypt -d loos.farted.net
```

then `python3 server/release.py site` from the laptop, and on the server
`systemctl enable --now loos-web && nginx -t && systemctl reload nginx`.

To look at the site locally after `publish --no-upload`:

```bash
cd server/web && go run . -data ../../out/www
```

Back up the key somewhere offline (a USB stick in a drawer). If it is lost, installed systems can no
longer be updated; if it leaks, make a new pair, and every system needs a reinstall to trust it.

## Testing against another server

`updates.mirror` (settings key) replaces the server address. The signature check is unchanged, so this
cannot be used to install anything unsigned.
