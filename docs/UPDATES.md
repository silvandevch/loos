# LoOS — updates

An installed LoOS updates itself from **Settings → Updates**: check, download, verify, restart. With
*Check automatically after sign-in* on (off by default, also asked by the installer) it checks once per
start and shows a notification; it never installs by itself.

## What protects an update

- The release manifest is signed (ECDSA P-256, SHA-256). The private key exists only on the release
  laptop (`~/.config/loos/update-signing-key.pem`); the public half is
  `crates/loos-update/update-key.pub` and is built into the kernel. The web server holds no key,
  so taking it over is not enough to ship code.
- The signed manifest fixes the kernel's size and SHA-256, and only a **newer** version is accepted, so
  an old signed release cannot be replayed as a downgrade.
- The new kernel is written beside the old one (`\LOOS\KERNEL.NEW`) and tried **once** by the boot
  loader. It becomes `KERNEL.ELF` after it has run the desktop for ten seconds; if it never gets there,
  the next power-on starts the old kernel and LoOS says the update did not start.
  A kernel that hangs needs that power cycle from you: there is no watchdog.

An attacker on the server can still withhold updates (serve the old manifest). The site is
<https://loos.farted.net>. Releases up to 0.1.2 ask `http://92.5.150.102/updates` instead, so the bare address
stays reachable over plain HTTP: their traffic can be read and blocked, not forged.

## Limits

- UEFI installs only, made with this version or later (the loader must know how to try a kernel). BIOS
  installs and live media can check but not install.
- Only the kernel (which contains the desktop) is updated. The boot loader and the Windows/Linux/macOS
  program payloads (`WINROOT.BIN`, `INITRD.BIN`) are replaced by reinstalling.

## Publishing a release

On the release laptop:

```bash
# raise `version` in crates/Cargo.toml first
python3 server/release.py publish --notes "What changed, in one line"
```

This builds the kernel and the ISO, signs them and uploads them with the docs to the `server` SSH host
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
