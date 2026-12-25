# Settings audit — every config key and what consumes it

Checked 2026-12-23 on `master` (`3e351b2`), following findings F5 and F8 and
§2.12 of `docs/AUDIT-2026-12-22.md`. Scope of the table: every key in
`crates/loos-shell/src/config.rs` (`KEYS`, lines 68–136). "Consumer" means code
that reads the effective value and acts on it; a GUI writer, a test assertion,
or the reset-to-defaults table in `crates/loos-shell/src/center.rs` does not
count. Line numbers are the checked revision; function names are given too
because concurrent edits shift lines.

## Inert items found and fixed in Settings (Task 1)

Later change: LoOS now has an updater ([`UPDATES.md`](UPDATES.md)). The Updates
page is live again and `updates.enabled`, `updates.offline` and `updates.mirror`
are read by `crates/kffi/src/update.rs`, so the two Updates entries below describe
the state before it.

Each item below was confirmed by searching the whole repository (`rg` over the
tree, excluding `target/` and vendored crates) before changing the UI.

### Firewall page (`settings:firewall`) — labelled "Not enforced yet"

- The page stored per-process rules through the backend (`fw_set`/`fw_list` in
  `crates/loos-shell/src/backend_mem.rs:462-470`, a RAM table; the header at
  `backend_mem.rs:1-3` says nothing there touches network or disk).
- No code outside `settings.rs` read those rules to decide anything: `rg
  fw_check|fw_set(` outside `backend.rs`/`backend_mem.rs`/`settings.rs` found
  no callers, and the C engine `src/net/fw.c` is not built into the kernel
  (no `fw` in `boot/build-kernel.sh`; it is only in `src/net/CMakeLists.txt`
  and its host test `tests/net/fw_test.c`).
- **Decision: label, do not hide.** Hiding the page would break live links in
  files this change does not own: Quick Settings "Network" targets
  `settings:firewall` (`crates/loos-shell/src/quick.rs:85`) and search targets
  it too (`crates/loos-shell/src/inventory.rs:123`). The page also carries the
  network switch and the connection list. So `page_network` in
  `crates/loos-shell/src/settings.rs` now shows a "Not enforced yet" paragraph
  (`FW_NOTICE`), the connection rows say "not enforced" instead of a stored
  verdict, and the Allow/Block/Ask buttons were removed. The Privacy tiles now
  read "Firewall rules (not enforced)" / "App grants (not enforced)".
  The "Block all network access" switch on this page was left untouched (see
  "Network switch" below). Page id `settings:firewall` still resolves
  (`page_by_id`, pinned by `settings::tests::unenforced_pages_keep_their_ids_and_say_so`).

### App permissions page (`settings:permissions`) — labelled "Not enforced yet"

Later change (2026-12-25): the broker is installed (`Desktop::perms`), and notifications, location and Bluetooth of Linux and
Windows programs go through it ([LINUX-COMPAT.md](LINUX-COMPAT.md)). The page has switches for these three again, and answers are
saved. The rest describes the state before.

- Grants were stored in the RAM backend (`perm_get`/`perm_set`/`perm_state`,
  `backend_mem.rs:494-516`). The permission broker that would read them
  (`crates/loos-shell/src/perms.rs`, `check` at line 129) is never installed in
  the running desktop: `Desktop::init` passes a null perms pointer to
  notifications (`crates/loos-shell/src/desktop.rs:1181`), and no caller of
  `perms_init`/`perms_install` exists anywhere (`rg perms_init|perms_install`
  finds only their definitions in `perms.rs:438,444`). The only broker client
  found is notifications (`crates/loos-shell/src/notify.rs:276,306`, resource
  3); camera/microphone/files/location have no resource callers at all.
- **Decision: label, do not hide**, for the same link reason as the firewall
  (`inventory.rs:124` targets `settings:permissions`). `page_permissions` now
  shows a "Not enforced yet" paragraph (`PERM_NOTICE`) and read-only
  "granted / not granted" labels instead of toggles; nothing in Settings calls
  `perm_set` any more (`perms.rs` still can, itself unwired as above).

### Updates page (`settings:updates`) — controls removed, page labelled

- "Check for updates" was the `updates.enabled` toggle, the mirror was a text
  field writing `updates.mirror`, and the status line read both keys to fake a
  status. No consumer exists: `rg updates.enabled|updates.offline|updates.mirror`
  over the tree finds only the schema (`config.rs:130-132`), the Settings page
  itself, the installer's writer (`crates/loos-shell/src/installer.rs:596`
  choice, written into the machine config by `src/kernel/boot/install.c:465`),
  and docs. No updater, fetcher, or A/B/rollback code reads them (audit F8).
- **Decision: remove the controls, keep an honest page.** Search links to
  `settings:updates` (`inventory.rs:125`), so the page stays and now says
  "Not enforced yet: LoOS has no update service…" (`UPDATES_NOTICE`) with
  "Status: updates are not implemented." The `updates.*` keys stay in the
  schema (stored only). The `mirror` field in `ShellSettings` also stays
  (struct layout is pinned by `settings::tests::layout_matches_c`); it is no
  longer displayed or edited.

### Sticky keys / UI Automation (`access.sticky_keys`, `access.uia`) — hidden

- `rg access.sticky_keys|access.uia|Sticky keys` found only the schema
  (`config.rs:125-126`), the two Settings toggles, `DEFERRED.md:5` ("Settings
  stores them but nothing acts on them yet"), docs, and the audit. No input
  path reads either key.
- **Decision: hide.** Removing the two toggles from `page_access` breaks
  nothing (no other file references the toggles). The keys remain in the
  schema, stored only.

### Auto-login (`login.auto`) — hidden

- `rg login.auto` found only the schema (`config.rs:127`), the Settings
  toggle, `DEFERRED.md:5`, and docs. Note the distinct accounts-database field
  `ShellAccounts.autologin` (`crates/loos-shell/src/session.rs:69`): it *is*
  read by `session_boot_core` (`session.rs:509`), but `session_boot` and
  `accounts_set_autologin` have no callers anywhere (`rg` over `src/` and
  `crates/kffi/` finds none), and the Settings toggle wrote the config key
  `login.auto`, not that field.
- **Decision: hide.** The "Sign in automatically" toggle was removed from
  `page_accounts`; the accounts list is unchanged. The key remains stored-only.

### Network switch (`net.hard_off`) — left alone, per brief

Untouched in this change (another agent is making it real). For the record, at
this revision its only readers are in the shell: `backend_mem.rs` `hard_off()`
(line 198) behind `net_off_get` (`crates/loos-shell/src/backend.rs:560`), used
to draw switch state and by the removed firewall display; `rg net.hard_off`
in `crates/kffi/` and the network stack finds no enforcement reader. That is
audit finding F4 and is deliberately not this change's to fix.

### `docs/shell-config.md` GUI column — known stale, not hand-edited

`docs/shell-config.md` is generated from `config.rs` (`config::markdown`) and a
test keeps them equal (`config.rs:394-402`, `docs_match_schema`); its header
says do not edit. The removed toggles above therefore still show
`Accessibility`/`Accounts`/`Updates` in that file's GUI column until the
`config.rs` owner sets those keys' `gui` fields to `""` and re-blesses with
`LOOS_BLESS=1 cargo +1.97.1 test -p loos-shell docs_match_schema`. Hand-editing
the generated file would fail that test, so it was left unchanged (and is
**unverified** as a description of the current Settings UI for those keys).

## Every key in `config.rs` and its consumer

59 entries in `KEYS` (`config.rs:68-136`). Placeholders expand: `ui.c.<token>`
to the 12 names in `theme::TOKEN_NAMES` (listed in `docs/shell-config.md:100`)
and `keys.<action>` to `shortcuts::ACTIONS` (`crates/loos-shell/src/shortcuts.rs`).

| Key | Consumer (reads value and acts) |
|---|---|
| `ui.base` | `theme::spec_load` — `crate::config::get(be, "ui.base")` picks the palette (`crates/loos-shell/src/theme.rs`, `spec_load`) |
| `ui.accent_hex` | `theme::spec_load` — `parse_hex(get(be, "ui.accent_hex"))` overrides the accent (`theme.rs`, `spec_load`) |
| `ui.accent` | Legacy fallback only: `settings::apply` reads `int(b, "ui.accent")` (`settings.rs`, `apply`) and `theme::spec_load` checks `cfg_get(b"ui.accent\0")` when no palette/accent_hex is set (`theme.rs`, `spec_load`) |
| `ui.theme` | `theme::spec_load` — `int(be, "ui.theme")` legacy mapping, plus `settings::apply` (`theme.rs` `spec_load`; `settings.rs` `apply`) |
| `ui.high_contrast` | `settings::apply` — forces `TB_HC` base/theme (`settings.rs`, `apply`) |
| `ui.tint` | `theme::spec_load` — `s.tint = int(be, "ui.tint")` (`theme.rs`, `spec_load`) |
| `ui.radius` | `theme::spec_load` — `s.radius = int(be, "ui.radius")` (`theme.rs`, `spec_load`) |
| `ui.title_h` | `theme::spec_load` — `s.title_h = int(be, "ui.title_h")` (`theme.rs`, `spec_load`) |
| `ui.border` | `theme::spec_load` — `s.border = int(be, "ui.border")` (`theme.rs`, `spec_load`) |
| `ui.shadow` | `theme::spec_load` — `s.shadow = int(be, "ui.shadow")` (`theme.rs`, `spec_load`) |
| `ui.glow` | `theme::spec_load` — `s.glow = int(be, "ui.glow")` (`theme.rs`, `spec_load`) |
| `ui.opacity` | `theme::spec_load` — `s.opacity = int(be, "ui.opacity")` (`theme.rs`, `spec_load`) |
| `ui.icons` | `theme::spec_load` — `s.icons = int(be, "ui.icons")` (`theme.rs`, `spec_load`) |
| `ui.wallpaper` | `theme::spec_load` (`s.wallpaper`) and `Desktop::sync_wallpaper` — `int(&self.be, "ui.wallpaper")` (`desktop.rs`, `sync_wallpaper`) |
| `ui.wallpaper_image` | `Desktop::sync_wallpaper` — `get(&self.be, "ui.wallpaper_image")` loads the picture (`desktop.rs`, `sync_wallpaper`) |
| `ui.wallpaper_fit` | `Desktop::sync_wallpaper` — `int(&self.be, "ui.wallpaper_fit")` (`desktop.rs`, `sync_wallpaper`) |
| `ui.guard` | `theme::spec_load` — `s.guard = boolean(be, "ui.guard")` (`theme.rs`, `spec_load`) |
| `ui.c.<token>` | `theme::spec_load` loop — `key_for(b"ui.c.", TOKEN_NAMES[i])` then `cfg_get` per token (`theme.rs`, `spec_load`) |
| `ui.blur` | `settings::apply` — `c.blur = boolean(b, "ui.blur")` (`settings.rs`, `apply`) |
| `ui.mono` | `look::apply_behavior` — `int(be, "ui.mono")` → `font_data::set_mono_mode` (`crates/loos-shell/src/look.rs`, `apply_behavior`) |
| `keys.<action>` | `shortcuts::binding` — `get(be, &format!("keys.{}", a.id))` (`crates/loos-shell/src/shortcuts.rs`, `binding`) |
| `ui.look` | Informational only: `look::current_look` reads `cfg_get(b"ui.look\0")` and the Looks page highlights it (`look.rs` `current_look`; `crates/loos-shell/src/looks_ui.rs` page_looks). No behaviour depends on it (`config.rs:92` says so too) |
| `ui.scale` | `settings::apply` — `int(b, "ui.scale")` → compositor `set_scale` (`settings.rs`, `apply`) |
| `ui.reduce_motion` | `settings::apply` — `c.reduce_motion = boolean(b, "ui.reduce_motion")` (`settings.rs`, `apply`) |
| `ui.night` | `look::apply_behavior` returns `int(be, "ui.night").clamp(0,100)`; `Desktop::sync_look` applies the tint (`look.rs` `apply_behavior`; `desktop.rs` `sync_look`) |
| `ui.taskbar.style` | `bar::load` — `get(be, "ui.taskbar.style")` → `t.style` (`crates/loos-shell/src/bar.rs`, `load`) |
| `ui.bar.left` | `bar::load` — `ZONE_KEYS` loop, `get(be, key)` per zone (`bar.rs`, `load`) |
| `ui.bar.center` | `bar::load` — same `ZONE_KEYS` loop (`bar.rs`, `load`) |
| `ui.bar.right` | `bar::load` — same `ZONE_KEYS` loop (`bar.rs`, `load`) |
| `ui.dash.tiles` | `bar::load` — `parse_tiles(&get(be, "ui.dash.tiles"))` (`bar.rs`, `load`) |
| `ui.dash.columns` | `bar::load` — `u.columns = int(be, "ui.dash.columns")` (`bar.rs`, `load`) |
| `ui.desktop.widgets` | `bar::load` — `parse_widgets(&get(be, "ui.desktop.widgets"))` (`bar.rs`, `load`) |
| `clock.zone` | `bar::load` — `u.zone = int(be, "clock.zone")` (`bar.rs`, `load`) |
| `clock.world` | `bar::load` — `u.world` parsed from `get(be, "clock.world")` (`bar.rs`, `load`) |
| `ui.taskbar.center` | `look::apply_behavior` → `taskbar::configure(..., boolean(be, "ui.taskbar.center"), ...)` (`look.rs`, `apply_behavior`) |
| `ui.taskbar.labels` | `look::apply_behavior` → `taskbar::configure` (`look.rs`, `apply_behavior`) |
| `ui.taskbar.top` | `look::apply_behavior` → `taskbar::configure` (`look.rs`, `apply_behavior`); also `Desktop::init` (`desktop.rs`, `init`) |
| `ui.taskbar.size` | `look::apply_behavior` → `taskbar::configure(..., int(be, "ui.taskbar.size"))` (`look.rs`, `apply_behavior`) |
| `taskbar.pins` | `Desktop::refresh_pins` — `get(&self.be, "taskbar.pins")` (`desktop.rs`, `refresh_pins`) |
| `audio.volume` | `Desktop::init` — `taskbar.volume = int(&self.be, "audio.volume")` (`desktop.rs`, `init`). Whether a hardware device follows it: **unverified** (the schema doc notes it is kept while there is no audio device, `config.rs:113`) |
| `display.brightness` | `Desktop` frame path — `int(&self.be, "display.brightness")` dims the blit via `look::dim` (`desktop.rs`, `sync_look`/frame; `look.rs` `dim`) |
| `audio.muted` | `Desktop::init` — `taskbar.muted = boolean(&self.be, "audio.muted")` (`desktop.rs`, `init`). Hardware effect: **unverified** (same note as `audio.volume`) |
| `desktop.icons` | `deskicons::refresh` — `d.show = get(be, "desktop.icons") != "0"` (`crates/loos-shell/src/deskicons.rs`, `refresh`) |
| `desktop.icon_size` | `deskicons::refresh` — `d.size` parsed from `get(be, "desktop.icon_size")` (`deskicons.rs`, `refresh`) |
| `desktop.folder` | `deskicons::refresh` — `folder = get(be, "desktop.folder")` (`deskicons.rs`, `refresh`) |
| `files.open_with` | `Desktop` open-with lookup — `get(&self.be, "files.open_with")` (`desktop.rs`, open-with path) |
| `wm.tiling` | `look::apply_behavior` — `boolean(be, "wm.tiling")` → `wm::set_tiling` (`look.rs`, `apply_behavior`) |
| `wm.gap` | `look::apply_behavior` — `wm.gap = int(be, "wm.gap").clamp(0, 24)` (`look.rs`, `apply_behavior`) |
| `wm.master` | `look::apply_behavior` — `wm.master_pct = int(be, "wm.master").clamp(30, 70)` (`look.rs`, `apply_behavior`) |
| `wm.focus` | `look::apply_behavior` — `int(be, "wm.focus")` → `wm.focus_mode` (`look.rs`, `apply_behavior`) |
| `access.sticky_keys` | **none** — no reader found (`rg access.sticky_keys` over the tree: schema `config.rs:125`, `DEFERRED.md:5`, docs only, after this change removed the toggle) |
| `access.uia` | **none** — same search (`config.rs:126`, `DEFERRED.md:5`, docs only) |
| `login.auto` | **none** as a config key — `rg login.auto` finds only `config.rs:127`, `DEFERRED.md:5`, docs. (The separate `ShellAccounts.autologin` field is read by `session_boot_core`, `session.rs:509`, but `session_boot`/`accounts_set_autologin` have no callers; see above.) |
| `net.hard_off` | Shell-side readers only at this revision: `backend_mem.rs` `hard_off()` (line 198) behind `net_off_get` (`backend.rs:560`), drawn by the taskbar/Settings switches; **no enforcement reader** in `crates/kffi/` or the network stack (`rg net.hard_off` there finds none). Left untouched per brief (see above) |
| `updates.enabled` | **none** acting — readers were only the removed Settings toggle/status text; writers: installer (`installer.rs:596`, `install.c:465`). No updater reads it |
| `updates.offline` | **none** — only the removed toggle/status text read it |
| `updates.mirror` | **none** — only the removed text field wrote it and `settings::init` loaded it for display (`settings.rs`, `init`); no fetcher reads it |
| `hostname` | **none** acting in the shell — written by the installer (`install.c:465`); shell code only asserts it round-trips in tests (`desktop.rs` tests, `cfg_get(b"hostname\0")`). (`/etc/hostname` is seeded separately, `desktop.rs` `seed_backend`.) |
| `display` | **none** acting — written by the installer (`install.c:465` from `S.cfg.display`); no reader of the config key found (`rg '"display"'` in the shell finds only the unrelated browser CSS use) |

Out of schema (not in `KEYS`, noted for completeness): `rule.night`,
`rule.night.level`, `rule.night.from/to`, `rule.look`, `rule.look.from/to`,
`rule.look.day/eve` are read with raw `cfg_get` in
`crates/loos-shell/src/center.rs` (Focus/night rules) — they have consumers but
are not config-schema keys, so they are not in the table above.

## Verification for this change

- `cargo +1.97.1 test -p loos-shell` (in `crates/`), run before and after:
  baseline 227 passed / 2 failed; after this change, single-threaded
  (`-- --test-threads=1`) 228 passed / 2 failed — the same 2 pre-existing
  failures (`launcher::tests::keyboard_navigation_wraps`,
  `menu::tests::shell::wallpaper_and_title_bar_menus`), plus this change's
  new settings test. In parallel runs `text::tests::renders_pixels_like_c`
  (in `crates/loos-shell/src/text.rs`, not touched here) failed
  intermittently with a different wrong pixel hash each run; it passes alone
  and single-threaded, so that is interference between tests in other files,
  reported here rather than fixed (not this change's files).
- Behaviour in a running QEMU desktop (that the labelled pages render and the
  hidden toggles are absent on screen): **unverified** — no QEMU run was done
  for this change.
