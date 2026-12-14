# LoFox port sources

Firefox/Gecko for LoOS with LoOS product defaults. Start with
[`docs/LOFOX.md`](../../docs/LOFOX.md) — architecture, vsync contract,
privacy defaults, known limits, and the native-build roadmap.

| File | Installs to | Purpose |
|---|---|---|
| `distribution/policies.json` | `firefox/distribution/policies.json` | Locked privacy policy (telemetry/accounts/updates/DoH off, tracking protection on) |
| `distribution/distribution.ini` | `firefox/distribution.ini` | LoFox distribution identity |
| `defaults/pref/lofox.js` | `firefox/defaults/pref/lofox.js` | Tunable defaults (also seeded as the profile `user.js` in tests) |
| `lofox` | `/usr/bin/lofox` | Launcher: profile at `~/.config/lofox/profile`, explicit sandbox-off env |
| `home.html` | `/usr/share/lofox/home.html` | Start page / homepage |
| `desktop/lofox.desktop` | `/usr/share/applications/lofox.desktop` | Desktop entry |
| `stage.sh` | — | Assemble a rootfs-ready tree from a host Firefox payload (`--check` validates sources) |
| `mozconfig.loos` | — | Starting point for the future native Gecko build (`widget/loos` backend) |

Run it: `./loos lofox [url]` · Prove it: `boot/lofox_test.sh test`
