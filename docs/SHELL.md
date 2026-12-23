# LoOS shell (`crates/loos-shell`, 100% Rust)

The whole desktop is Rust (`#![no_std]` + `alloc`), no OS calls: the caller owns the framebuffer and feeds input events,
so the same code runs in the kernel host (`src/kernel/boot/shellhost.c`, through the small C ABI in `shellabi.h` /
`shellgfx.h`) and in host tests (`cargo +1.97.1 test -p loos-shell`). Palette comes from `branding/brand.h`.
The former C implementation (`src/shell`, `tests/shell`, `tools/shell`) is gone; only the two kernel-side ABI headers remain.

## Layers

| Layer | Files | What it does |
|---|---|---|
| Drawing | `draw.rs`, `ffi.rs`, `raster.rs`, `font.rs`, `text.rs`, `font_data.rs` | rects, rounded rects, alpha blend, outline-font text, damage list |
| Compositor | `compositor.rs` | window stack, z-order, hit zones, drag/resize/maximize, focus, per-window event queue, damage-driven repaint, occlusion culling |
| Window manager | `wm.rs` | snap layouts, drag-to-edge preview, Super+arrow/digit keys, 8 virtual desktops, multi-monitor + per-window DPI, focus-follows-mouse, tiling (gap / main width) |
| Shortcuts | `shortcuts.rs` | registry of shell actions with default chords, `keys.<action>` rebinding, conflict marking on the Behavior page |
| Desktop icons | `deskicons.rs` | Files, Home, then the desktop folder (`desktop.folder`, re-read every 2 s); click, Ctrl+click and a box on the wallpaper select; Shift+arrows extend; double click or Enter opens; drag moves icons on the grid (one onto another swaps) and the spots are kept in `~/.config/loos-desktop/positions`; F2 or the icon menu renames in place (typing replaces the stem, the extension stays); Delete or Move to Trash moves to `~/.local/share/Trash/files`; desktop menu toggles them and cycles the size (`desktop.icons`, `desktop.icon_size`); drawn by the compositor's backdrop layer under every window |
| App icons | `appicon.rs` | white pictograms for the built-in apps (Files, Settings, Task Manager, Notepad, LoCmd, Calculator, Browser, Store) on their coloured tile everywhere tiles are drawn; other apps keep the initial letter |
| Notifications | `notify.rs` | wired into the desktop: toasts stack above the tray, bell between NET and the clock (Super+N), `Desktop::tell` shows the shell's own problems (bad rename, cannot open, config errors) |
| Volume and battery | `taskbar.rs` (tray, Quick Settings), `desktop.rs` (`set_volume`, `poll_tray`) | speaker in the tray (waves by level, cross when muted, slash with no device) and a battery icon only when the backend reports one; both open Quick Settings, which has a mute button, a volume slider and the battery line; `audio.volume`/`audio.muted` keep the level, Ctrl+Super+Up/Down/M change it; low battery (10%) warns once. Backend hooks `audio_get`/`audio_set`/`power_get` (slots 25-27); nothing provides them on real hardware yet (no audio or ACPI battery driver) |
| Hover previews | `preview.rs` | resting 400 ms on a running app's button shows a card per window (title, x to close, live thumbnail via `switcher::thumb`); moving along the bar switches at once; click a card to switch |
| Snap layouts | `snaplayouts.rs` | resting 500 ms on a maximize button opens halves, 2/3+1/3, thirds and quarters as mini screens (zones scaled from `wm::snap_rect`); click a zone to snap; Esc or leaving closes |
| Picture wallpaper | `image.rs`, `Desktop::sync_wallpaper` | `ui.wallpaper=4` shows `ui.wallpaper_image` (PNG, baseline/progressive JPEG, BMP; no dependencies) fitted by `ui.wallpaper_fit` (fill, fit, stretch, centre, tile) into one screen-sized buffer the compositor copies from; set in Settings > Personalize or "Set as desktop background" in Files and on desktop icons; unreadable files fall back to the gradient with a notification saying why. Shot: `shots/wallpaper-picture.png` |
| Clipboard history | `popups.rs`, `clipboard.rs` | Super+V (`keys.clipboard`) lists the last 25 copied texts, newest first, two-line previews; click or Enter puts one back on the clipboard and sends Ctrl+V to the focused window; x or Delete forgets one, "Clear all" forgets all; arrows, Esc. Shot: `shots/clipboard-history-and-volume.png` |
| Volume indicator | `popups.rs` | volume and mute shortcuts show a level pill above the taskbar for 1.5 s |
| More shortcuts (all rebindable, `keys.*`) | `shortcuts.rs`, `Desktop::run_shortcut` | Super+E Files, Super+I Settings, Ctrl+Shift+Esc Task Manager, Super+R Run, Super+M / Super+Shift+M minimize / restore all, Super+Home minimize others (again: back), Ctrl+Super+Left/Right previous / next desktop, Super+Shift+S screenshot, Super+A Quick Settings, Super+Shift+Up full height, Ctrl+Super+N Do not disturb; Alt+F4 with no window offers Restart / Shut down |
| Screenshots | `image::encode_png`, `Desktop::screenshot` | Super+Shift+S saves `Pictures/Screenshots/Screenshot (n).png`, puts its path on the clipboard and says so in a notification |
| Desktop menu extras | `deskicons.rs` | New folder and New text document (free name, then rename at once), Sort by name; Ctrl+A selects every icon |
| Clipboard pins, preview middle-click | `clipboard.rs`, `popups.rs`, `preview.rs` | a pin (or P) keeps a clipboard entry through "Clear all" and out of the 25-entry limit; middle-click on a taskbar preview card closes its window |
| Context menus | `menu.rs` | one shell menu at a time: desktop, title bar (and Alt+Space), taskbar buttons, Files entries; keyboard and mouse |
| Chip bar, dash, applets | `bar.rs`, `dash.rs`, `quick.rs`, `applets.rs`, drawn with `gfx.rs` (icons, rings, sliders), `frost.rs` (blurred wallpaper), `wallart.rs` ("Lines") | the default desktop; see UI-CUSTOMIZATION.md. Clicks push a `bar::Cmd`, which `Desktop::run_commands` carries out. `Ui` holds all its state, boxed in the taskbar |
| Classic taskbar + launcher | `taskbar.rs`, `launcher.rs`, `inventory.rs` | window buttons (pins from `taskbar.pins`, one button per app, right-click menu), network LED + hard "no network" switch, clock, Alt+Tab (`switcher.rs`: most recent first, thumbnails), Super / Ctrl+Space, fuzzy local search, sums (`12*7`), power menu (Restart, Shut down via ACPI) |
| Toolkit | `ui.rs`, `apphost.rs` | immediate-mode widgets, focus ring, accessibility registry, `AppWindow` hosts a frame function in a compositor window |
| Theme + Looks | `theme.rs`, `look.rs`, `looks_ui.rs`, `settings.rs` | base palettes, HSL accent, token overrides, 8 whole-desktop **Looks**, behaviour keys, night light (see [UI-CUSTOMIZATION.md](UI-CUSTOMIZATION.md)) |
| Backend contract | `backend.rs`, `backend_mem.rs` | the only way shell code reaches the OS (NetMonitor/Firewall, Perms, Fs, Ps, local config). `MemBackend` is the in-process reference |
| Apps | `settings.rs`, `filemgr.rs`, `taskmon.rs`, `apps/` (Notepad, LoCmd, Calculator, Browser, Store) | privacy control center, files, task monitor, built-ins |
| Session | `session.rs`, `installer.rs` | local accounts (PBKDF2-HMAC-SHA256, per-account salt, exponential lockout), login/lock screen, setup wizard |
| Privacy services | `perms.rs`, `notify.rs` | per-app permission broker, notification center with permission gate |
| Desktop object | `desktop.rs` | the whole shell as one object; exports `desktop_*` (see `src/kernel/boot/shellabi.h`) |

## Rendering (resolution independent)

* **Logical pixels.** Apps, overlays (taskbar, launcher, notifications, prompts) and the installer lay out in *logical* px;
  `shell_fb.scale` (percent) maps them to device px inside every drawing primitive, so a 1920x1080 screen at 100% and a
  3840x2160 screen at 200% show the same layout, equally sharp. `desktop_auto_scale()` picks 100/150/200 by resolution; the
  Settings app and `scale=NNN` on the kernel command line override it. Client surfaces are device resolution.
* **Text.** Inter outlines (`crates/loos-shell/src/font_data.rs`) are rasterised on demand by `raster.rs` (exact-area coverage, integer only, usable in
  the kernel) at the exact device size and a quarter-pixel phase, cached by `font.rs` (both in `crates/loos-shell`). Proportional layout (`shell_text_width`,
  `shell_ellipsize`, caret mapping) is measured in logical px; UTF-8 is decoded, Latin-1 plus a few symbols are included.
* **Shapes.** Rounded rects, rings and circles are anti-aliased by distance coverage; windows have soft distance-based shadows
  and rounded corners (client surfaces are masked in the corners); the cursor is an anti-aliased polygon; the wallpaper is a
  dithered gradient with two soft glows derived from the theme.
* **Toolkit + theme.** `ui.rs` is the immediate-mode widget toolkit (focus, clipping, accessibility tree); `theme.rs`
  resolves presets, HSL accents, per-token overrides and the WCAG contrast guard, and exports/imports the `ui.*` text form.
* **Taskbar + Start.** `taskbar.rs` / `launcher.rs` own the bar, tray, Quick Settings/calendar flyouts and Start
  (fuzzy local search only: no web results, feed or ads); `notify.rs` owns the notification center; `inventory.rs` the app list.
* **Compositor + WM.** `crates/loos-shell/src/{compositor,wm}.rs` own window state, z-order, focus, hit testing,
  damaged-region painting with occlusion culling, wallpaper, chrome, cursor and the WM (snap, desktops, tiling).
* **Desktop object.** `desktop.rs` is the whole shell as one portable object (used by the kernel and by `cargo run -p loos-shell --example snap`,
  which renders every Look at any resolution to PPM files for review).

## Rules the code enforces

- No UI action generates network traffic. The network LED and the hard switch read/write the same backend state the
  Settings firewall page uses, so they cannot disagree.
- Permissions: ASK until the user decides; floods of requests fail closed; revoking an app also drops its in-use indicators.
- Updates are opt-in and the mirror address defaults to empty: no address is built in.
- Passwords are never stored or logged in clear; typed password buffers are wiped after each attempt; the account store
  refuses to create a hash without a caller-supplied or CSPRNG salt.

## Contract for backend implementers

`shell_backend` in `backend.h`. Every entry takes the backend `user` pointer first. Real implementations map onto:
`net_query`/`fw_*` -> NetMonitor + Firewall, `perm_*` -> Perms, `fs_*` -> Fs, `ps_*` -> Ps.snapshot, `cfg_*` -> registry hive.
`backend_mem_save/load` shows the on-disk text format used until the registry service exists.

## Tests

`cargo +1.97.1 test -p loos-shell` (153 tests: compositor, wm, taskbar, ui, settings, session, notify, theme, looks, store, pkgd, desktop boot,
backend). `cargo run -p loos-shell --example snap -- <dir> [w h]` writes one PPM per Look; add `--pages` for the new Settings pages.
Kernel integration: `boot/bios/boot_test.sh` expects `desktop: 3 windows at 1920x1080, UI scale 100%`.

## Installer and login

`installer.rs` is the setup wizard (welcome, appearance, disk, account, privacy, review, progress) with strict validation (RFC 1123 host
names, `[a-z][a-z0-9_-]*` user names, password policy) and private defaults (network blocked, updates off). It talks to a
`shell_inst_backend`; the kernel's backend (`crates/kffi/src/install.rs`) installs a BIOS (MBR) or UEFI (GPT + FAT32 ESP) layout to any
ATA/AHCI/NVMe disk, formats the data partition as btrfs, stores the account as a salted PBKDF2 hash
(iterations calibrated to ~0.3 s on the machine) in the config area, and verifies everything by reading it back.
The mode and accent picked under *appearance* are written as `ui.base` / `ui.accent_hex` in the machine configuration.
`session.rs`'s login screen then guards the installed system in that look; both pages are drawn with `stage.rs` (lines
wallpaper, frosted tiles, pill buttons). `cargo run -p loos-shell --example snap -- <dir> --setup` renders every page.
Every step works from the keyboard; on the review page nothing is focused, so Enter alone never erases a disk. See [BOOT.md](BOOT.md).

Start search answers: sums, unit conversions ("5 km to mi", "100 c to f", "2 gib in mb", "90 min to h"; length,
weight, data, time, volume, temperature), bases ("0x1f", "255 in hex", "5 to bin") and "15% of 80"; Enter with no result
copies the answer. Esc clears the search before closing, Ctrl+Backspace deletes a word, Home/End/PgUp/PgDn and Shift+Tab move
the selection. New shortcuts: Super+C centers the window, Ctrl+Alt+T opens LoCmd, Ctrl+Alt+N opens Notepad.

Brightness: the brightness keys, Ctrl+Super+PgUp/PgDn or the Quick Settings slider set `display.brightness` (10-100 %);
an indicator like the volume one shows the level. It is software dimming (the shell darkens everything it draws), so it
works on any display but does not lower a laptop backlight. Super+/ shows every keyboard shortcut as key caps; any key
or click closes it (`keysheet.rs`).

Media popup (`media.rs`): the Play/Pause, Next, Previous and Stop keys (or Ctrl+Super+P) open a panel over the taskbar's
right end with the player, title, artist, progress and previous / play-pause / next buttons; it stays while the pointer is
on it. It reads the backend's media session (`media_get` / `media_cmd`, slots 28-29). No LoOS player or audio driver fills
that in yet, so on a real boot it says "Nothing is playing"; the in-memory backend has a stand-in session for tests.

## Not done yet

Per-monitor DPI scaling of fonts (chrome metrics scale, glyphs do not), IME/UIA bridge to external readers (the
registry in `ui.rs` is the data source), search index
persistence for the launcher. Browser: JavaScript, full CSS layout, images and a native network stack (the
Firefox/Gecko port is planned in [BROWSER.md](BROWSER.md); the current app is a local-first shell, HTML/CSS
subset and a development-only QEMU web bridge).

## Built-in apps (Rust: `crates/loos-shell/src/apps`)

| App | Start entry | What works |
|---|---|---|
| Notepad | LoOS Notepad | open/save by path, selection (Shift+keys, drag, Shift+click, double-click word, Ctrl+A), cut/copy/paste of the selection, undo/redo (Ctrl+Z/Y, typing undoes as one step), Ctrl+Left/Right word moves, Ctrl+Backspace/Delete, Ctrl+Home/End, smart Home, auto-indent, Tab/Shift+Tab indent lines, Alt+Up/Down move line, Ctrl+D duplicate, Insert overwrite, Ctrl+F find + F3, Ctrl+G go to line, Ctrl+Shift+K delete line, Ctrl+L select line, Ctrl+Shift+U / Ctrl+U upper/lower case, Ctrl+J join lines, F9 sort lines, Ctrl+N/O/S, status bar with selection, line, word and character counts; Ctrl+/ comment lines (leader by file extension), Ctrl+T trim trailing spaces, Ctrl+H replace all (`old => new`, ASCII case ignored), Ctrl+Enter / Ctrl+Shift+Enter open a line below / above, Ctrl+B jump to the matching bracket (both brackets are lit), F6 line numbers, F7 Title Case, F8 remove duplicate lines, F10 reverse lines, current-line highlight |
| LoCmd | LoCmd | `help cls ver whoami pwd title exit history echo (echo x > file) cd dir/ls type/cat copy mkdir/md del/rm tasklist`, Windows paths, Up/Down history, line editing (Left/Right/Home/End/Delete), Tab completion of commands and paths, Ctrl+C cancel, Ctrl+L clear, Ctrl+U/K, Ctrl+V paste, Esc, PgUp/PgDn scroll, Ctrl+Left/Right and Ctrl+Backspace by word, `~` home, `cd -`, `!!`, `!N`, `touch`, `wc`; filters `grep/find` (-i -v -n), `sort` (-r), `uniq`, `head`/`tail` (-n N), pipes (`dir \| grep txt`), `;` chains, `>>` append, variables (`set NAME=v`, `$NAME`, `%NAME%`), `alias`/`unalias`, `cp`/`mv`/`ren`, `tree`, `du`, `calc` (with `ans`), `seq`, `history -c` and numbered history |
| Calculator | LoOS Calculator | buttons + keyboard, `+ - * / % ( )`, unary minus, 12-digit fixed point (no floats: kernel is soft-float), Ctrl+C copies the result, Ctrl+V pastes, Delete clears the entry, F9 negates, the finished sum stays on the top line, Up/Down step through the last 8 sums; `^`, `n!`, `pi`, `e`, `ans`, `sqrt abs floor ceil round min max` (`;` between arguments); memory keys MC/MR/M+/M- (Ctrl+L/R/P/Q), `√ x² 1/x n!` keys, Ctrl+G thousands separators, Ctrl+H hex/binary/octal line, Ctrl+Shift+C copies the sum. Start search understands the same functions (`sqrt(144)`, `2^10`). Files: Duplicate (Ctrl+D), New text file (Alt+N), Copy name, Select all in the menus, Alt+Home |
| LoOS Browser | LoOS Browser | tabs, back/forward/reload, address bar, bookmarks/history (persisted), HTML+CSS subset renderer, local files and `loos://` pages, local search; under `./loos qemu` live HTTP(S) pages via the host web bridge (COM2), offline fallback otherwise. See [BROWSER.md](BROWSER.md) |
| LoOS Store | LoOS Store | Discover / Your library / Updates, 42-app catalog from native LoOS, Windows (Wine), Linux (ELF) and macOS (Prism), source/category filters, multi-token search, install progress and a persisted local library. Linux apps install from the OpenPGP-verified Ubuntu mirror through `pkgd`; the Ubuntu packages view searches the full index. See [STORE.md](STORE.md) |

File manager: Alt+P or the Preview button toggles a preview pane (`fmpane.rs`): picture thumbnail, first lines of text files, type, size and date. Tabs (up to 8): Ctrl+T new, Ctrl+W close, Ctrl+Tab / Ctrl+Shift+Tab switch, the + button, the x on a tab, and "Open in new tab" on a folder's right-click menu. Alt+Left/Right/Up, Ctrl+L / Alt+D / F4 address bar, Ctrl+F / Ctrl+E / F3 filter, Esc clears the filter then the selection, type-ahead (type a name; the same letter again cycles), Ctrl+Shift+N new folder, Ctrl+Shift+C or the menu's Copy path, Show hidden files and Invert selection (Ctrl+I) in the background menu, Alt+Enter the details pane, the keyboard's Back/Forward keys, and the Menu key or Shift+F10 for the item menu.

Keyboard (PS/2 `src/kernel/boot/ps2.c`, and evdev for Linux apps): media keys (volume, mute, play/pause, next/previous,
stop), Print Screen (screenshot), Search, My Computer (Files), Calculator, Home (Browser), Power/Sleep (power menu),
Insert, Menu, Pause, the whole keypad with Num Lock, Caps Lock and Scroll Lock with their LEDs. Ctrl+Alt+Delete opens Task Manager; Caps Lock and Num Lock show their state above the taskbar. Shortcuts bound in
`keys.*` win over the fixed hardware-key actions.

Logic is safe Rust with unit tests (`cargo test -p loos-shell`). Files have contents: `shell_backend.fs_read/fs_write`
(in-memory backend: 64 files, up to 4 MiB each). The Windows `.exe` builds in `apps/` remain for the PE
compatibility corpus; they run natively once the process loader exists.

## Base-system shortcuts (window manager and desktop)

All are registry actions in `shortcuts.rs`, rebindable with `keys.<id>` (list: `docs/shell-config.md`); the Super+/ sheet
shows them in two or three columns depending on the screen height. Window actions share `wm::Cmd` through
`shortcuts::window_command`.

- Layouts: Super+Alt+Left/Down/Right left/middle/right third, +Shift for the left/right two thirds, Super+Alt+Up top half,
  Super+Alt+Shift+Down bottom half. The same layout again puts the window back; Super+Shift+R undoes any snap or maximize.
- Placement: Ctrl+Alt+arrows move the window 40 px (the title bar stays reachable), Super+= / Super+- resize by 10% around
  the centre, Super+W full width, Super+Shift+C cascade.
- Focus: Ctrl+Super+Alt+arrows focus the nearest window in that direction, Super+] / Super+[ the next / previous.
- Desktops: Ctrl+Super+Shift+Left/Right send the window along and follow it, Ctrl+Super+Home/End first / last desktop.
- Tiling: Ctrl+Super+, / Ctrl+Super+. narrow / widen the main window (saved as `wm.master`).
- Toggles with an OSD of the new state: Ctrl+Super+L night light, +R reduce motion, +F focus follows mouse, +A network
  off; Super+Alt+I desktop icons, Super+Alt+L dark / light theme.
- Launch and info: Super+B Browser, Super+S Store, Super+K Calculator, Super+Shift+N clear all notifications,
  Super+Alt+T time and date with the weekday on the OSD. Super+N alone still toggles the notification center.
