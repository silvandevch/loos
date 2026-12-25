# LoFox — Firefox/Gecko on LoOS

**LoFox** is Mozilla Firefox (Gecko) ported to LoOS, with LoOS product defaults:
no telemetry, no accounts, no sponsored content, no silent background
connections. It is the real Gecko engine — full HTML/CSS/JS, WebRender,
pdf.js, WebExtensions — not the HTML-subset engine in the built-in
**LoOS Browser** (`crates/loos-shell/src/apps/browser.rs`, see [BROWSER.md](BROWSER.md)).

- Port sources: [`ports/lofox/`](../ports/lofox/) (policies, prefs, launcher,
  start page, staging, mozconfig)
- Boot/run: `./loos lofox [url]`, proof: `boot/lofox_test.sh test`
- Engine path today: Gecko on the **Lin** Linux layer (Wayland + GTK3,
  software rendering), presented as a native LoOS window by the compositor.
- License: MPL-2.0 (Firefox/Gecko and its bundled components; see
  [`THIRD-PARTY.md`](../THIRD-PARTY.md)). No Firefox binary is committed to
  this repo; the payload is staged from a host install or a LoOS build.

## 1. What LoFox is (and is not)

| | |
|---|---|
| Engine | Stock Gecko (SpiderMonkey, layout/style, WebRender software path, Necko) |
| Chrome | Firefox's own `browser/` chrome, in its own LoOS window managed by the LoOS shell/compositor |
| Profile | `~/.config/lofox/profile` under the LoOS user home — separate from any stock Firefox profile |
| Defaults | LoOS privacy defaults (below), tunable in `about:config` except the locked policies |
| Not | GeckoView embedding, a Servo reimplementation, or the LoOS Browser subset engine |

## 2. How it runs on LoOS

```
 LoOS shell/compositor ── presents ──► LoFox window (title = page title)
        ▲  keyboard/pointer/clipboard/resize        │ wl_shm frames, frame callbacks
        │                                           ▼
 Lin layer (src/lin, crates/loos-lin) ── Wayland ── Firefox/Gecko (GTK3)
        ▲                                           │
        └── Linux syscalls → LoOS kernel services ──┘
            files on btrfs, sockets via the LoOS network stack + firewall
```

Firefox runs *unmodified* on Lin: the Lin layer supplies the ELF loader, the
Linux syscall ABI, `/proc`/`/dev`, and a Wayland compositor whose `wl_shm`
buffers the LoOS shell presents in its own windows. Input (keyboard, pointer,
clipboard, resize, activation) round-trips through the same compositor path
as every other LoOS window, so to the user LoFox is a LoOS app: it appears in
the taskbar with its page title, takes keyboard focus like a native window,
and its sockets are the ones the firewall/NetMonitor attribute to the process.

This is the "shortest honest path" from [BROWSER.md](BROWSER.md) §4 option A:
stock Firefox first, patches only at integration points, native platform
layers later where they pay off (§6).

## 3. Why it does not stall: Wayland vsync is the compositor's job

Firefox paces content painting on `wl_surface.frame` callbacks
(`widget.wayland.vsync.enabled`, upstream default). A compositor must answer
every committed callback with the presentation timestamp of the frame it
shows, including callbacks committed with no new pixels — otherwise Gecko's
paint transactions wait forever and web content never paints (the old
"window draws, content doesn't" stall that forced a timer-vsync pref).

LoOS now guarantees this in the Lin compositor boundary:

- `Server::frames_presented` fires every pending callback (`crates/loos-lin/src/wayland.rs`).
- `LinSystem::has_wayland_frame_callbacks` lets the host tell "a callback is
  owed" from "nothing is happening", even for no-buffer commits.
- The kernel run loop (`crates/modules/linux/src/session.rs`) takes committed frames on
  the idle path too — not only after syscalls — and answers owed callbacks at
  display pace (≥8 ms apart) when the shell has nothing dirty to repaint.

LoFox therefore ships with stock frame-callback vsync
(`widget.wayland.vsync.enabled=true` in `ports/lofox/defaults/pref/lofox.js`).
It does not start spare content processes in advance (`dom.ipc.processPrelaunch.enabled=false`): without a GPU they made the
first seconds of a page stutter.
The timer fallback remains a documented one-line pref change if a future
regression reappears; it is not the shipped configuration.
Proof: `boot/lofox_test.sh test` (below) runs with it enabled.

## 4. LoOS defaults (the product)

Locked by enterprise policy (`ports/lofox/distribution/policies.json`,
visible in `about:policies`): telemetry off, Pocket off, Firefox Studies off,
feedback commands off, Firefox Accounts off (no sync), app/system-addon
update off (LoOS updates come through the LoOS update channel and are
opt-in), default-browser agent off, DoH off (LoOS resolves DNS itself),
tracking protection (content + cryptomining + fingerprinting) on,
EncryptedMediaExtensions off (no Widevine by default), search suggestions
off, default search engine DuckDuckGo with Google/Bing removed.

Defaults, user-tunable (`ports/lofox/defaults/pref/lofox.js`, visible in
`about:config`): prefetch/speculation off, beacons off, Safe Browsing
remote lookups off (nothing leaves the machine to check a URL), third-party
cookies blocked, HTTPS-only mode on, form autofill off, geolocation/camera/
microphone/desktop-notification denied by default, sponsored new-tab content
off, session restore on crash on, homepage/start page = the LoFox start page
(`file:///usr/share/lofox/home.html`), software WebRender + no hardware
video decode on the software desktop.

Firefox's own sandboxes are on: LoOS enforces seccomp and namespaces (see
[LINUX-COMPAT.md](LINUX-COMPAT.md)), so the launcher (`/usr/bin/lofox`,
source `ports/lofox/lofox`) switches none of them off, and Firefox has no
reason to warn. With `MOZ_SANDBOX_LOGGING=1` it says what it confines.

## 5. Running and proving it

```bash
./loos qemu                       # LoOS desktop with LoFox pre-installed:
                                  # Start menu -> LoFox, or Files > Programs
                                  # > usr/bin/lofox (double-click)
./loos lofox                      # boot straight into LoFox (about:blank)
./loos lofox https://example.com  # ...or a URL
boot/lofox_test.sh test           # automated proof (headless screenshots)
ports/lofox/stage.sh --check      # validate policies/prefs/launcher sources
```

**Pre-installed in `./loos qemu`:** `boot/compat-modules.sh` stages the LoFox
payload into the compat (Programs-volume) rootfs by default, so every normal
desktop boot carries the browser — in the Start menu (`LoFox`, search
"gecko" too) and as `Programs/usr/bin/lofox` for Files double-click launches,
which start it through the Lin layer between shell frames. Opt out with
`LOOS_LOFOX=0`; pick the payload with `LOFOX_FIREFOX_DIR`. The boot image
grows by the module size automatically and QEMU gets 6 GiB by default when
LoFox is present (`QEMU_MEM` still wins). If no Firefox payload is found on
the host, the boot proceeds without LoFox and says so on stderr.

`boot/lofox_test.sh test` stages the payload (`ports/lofox/stage.sh`), boots
LoOS in QEMU under Lin, opens a local page, and asserts from the screenshot
that Gecko actually painted it (green-pixel fraction on a green test page),
then that the chrome reacts to `Ctrl+T`. Screenshots and the serial log land
in `out/lofox/`.

Staging (`ports/lofox/stage.sh <dest> [host-firefox-dir]`) assembles a
rootfs-ready tree: the Firefox payload with `distribution.ini` (LoFox
identity), `distribution/policies.json`, `defaults/pref/lofox.js`, the
`/usr/bin/lofox` launcher, the start page and a `.desktop` entry. A tree that
is there already is brought up to date: LoFox's own files always, Firefox when
the host's is another version. For HTTPS, `tools/lin-rootfs.sh` adds what NSS
loads by name: its cryptography and the certificate authorities. The same
tree is what an ISO/install payload ships once LoOS carries its own Firefox
build instead of a host-staged one.

Known limits today, stated plainly:

- **Profile persistence across boots** is limited by the Lin rootfs being an
  initrd tar in the QEMU harness: within a boot the profile is fully
  persistent; across boots it persists only once the btrfs-backed LinFs
  adapter is the boot root (in progress, see [LINUX-COMPAT.md](LINUX-COMPAT.md)).
  The host-side profile directory under `out/lofox/stage/home-user/` is
  re-seeded each run.
- **Media**: software decode only; no hardware video decode, no DRM/EME.
- **Window identity**: the taskbar shows the page title (as with any
  browser); the `LoFox` name is the distribution/launcher identity, since
  the GTK app-id inside stock Firefox still says `firefox`.

## 6. Native build (the long-term port)

`ports/lofox/mozconfig.loos` is the pinned starting point for building Gecko
against LoOS-native backends instead of the Linux toolkit stack, in the
order [BROWSER.md](BROWSER.md) §5 lays out:

1. `widget/loos` — window, surface presentation (client surface + frame
   callbacks with presentation timestamps, the same contract §3 fixes on
   the Lin path), input, clipboard, IME hooks.
2. `gfx` — WebRender over the LoOS compositor client surface; software
   fallback first.
3. Necko over the LoOS socket API, so every socket is firewall-attributed
   and the hard network switch wins.
4. Profile, file-picker, notification and update integration points only;
   layout/JS are never forked.

Until that backend exists, Lin is the supported path and is, by the gates in
§5, indistinguishable from native Linux Firefox to the user.

## 7. Security posture

- No telemetry, crash reporting, Studies/Normandy, remote settings,
  sponsored tiles, search suggestions, Safe Browsing lookups, DoH or account
  sync by default — these are release blockers if a port re-enables them
  ([BROWSER.md](BROWSER.md) §3).
- Egress goes through the LoOS network stack: the firewall and NetMonitor
  attribute LoFox's sockets to the process, and the hard switch refuses.
- Content processes are confined by Firefox's sandbox, which LoOS enforces.
- Site data lives in the LoFox profile under the user home and is deletable
  like any other LoOS user data.

## Related

- [BROWSER.md](BROWSER.md) — LoOS Browser (subset engine) and the staged
  Firefox/Gecko plan this port implements
- [LINUX-COMPAT.md](LINUX-COMPAT.md) — Lin, the layer LoFox runs on today
- [PRIVACY-EGRESS.md](PRIVACY-EGRESS.md) — when anything may leave the machine
- [SHELL.md](SHELL.md) — how windows, taskbar and input reach the app
