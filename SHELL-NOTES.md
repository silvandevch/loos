# SHELL-NOTES — what the LoOS shell is today (2026-12-01)

Read before building the LoOS Shell. Facts come from the code; file references are relative to the repo root.

## The headline: there were two desktops (merged in slice 2)

Since slice 2, Wayland windows of compat programs (Linux, Wine, Prism) are shell windows (`crates/loos-shell/src/hosted.rs`):
the compat session draws the shell desktop and routes input through it. The table below describes the state before that.

| | **Native desktop** (`crates/loos-shell`) | **Compat session** (`crates/kffi/src/lin.rs` + `crates/loos-win32k`) |
|---|---|---|
| Hosts | Built-in Rust apps only (Files, Settings, Task monitor, Notepad, LoCmd, Calculator, Browser) | Real programs: Linux ELF (Wayland), Windows via Wine on Lin, macOS via Prism |
| Window system | `loos-shell::compositor` (128 windows, z-order, damage, occlusion culling) + `wm.rs` | `loos_win32k::Desktop` (Win32 HWNDs; each Wayland toplevel becomes a `WS_POPUP` HWND) |
| Shell UX | Taskbar, Start, tray, Quick Settings, notifications, snap, Alt+Tab, virtual desktops, themes, Looks | **None.** Windows, client-side decorations, drag via `xdg_toplevel.move`. No taskbar, launcher, switcher, snap, menus |
| Entry | `shellhost_loop` → `desktop_*` C ABI (`src/kernel/boot/shellhost.c`) | `run_launch` → `loos_compat_run(cmd, back, w, h)` takes the **whole framebuffer** until the program exits, then returns to the native desktop |

A user who double-clicks a program in Files leaves the shell entirely. That is the "minimal shell, basically windows"
the brief describes. Closing this gap (one compositor + one shell that hosts every window) is the first real feature,
and it touches the kernel run loop, not only the shell crate.

## Native shell (`crates/loos-shell`, `#![no_std]` + `alloc`, ~26k lines, 114 tests green)

Doc: `docs/SHELL.md`, `docs/UI-CUSTOMIZATION.md`.

- **Host contract.** The caller owns the framebuffer and the clock and feeds input. `Desktop` (`src/desktop.rs`) is the
  entire shell: `init`, `pointer(dx,dy,buttons)`, `key(key,ch,mods,down)`, `tick(now_ms,h,m)`, `render() -> dirty rect`.
  The same code runs in the kernel and in host tests (`cd crates && cargo +1.97.1 test -p loos-shell`).
  `cargo run -p loos-shell --example snap -- <dir> [w h]` renders every Look to PPM.
- **Input routing** (`Desktop::pointer/key`): taskbar first (it owns Start, Alt+Tab, Super), then `wm::key`
  (Super+arrows/digits/T), then the compositor (focused window). Launcher is modal while open and gets typed chars.
- **Compositor** (`compositor.rs`): fixed arrays (`SHELL_MAX_WINDOWS = 128`), flags `WF_NOCHROME/NORESIZE/NOTASKBAR/MINIMIZED`,
  per-window event queue, server-side chrome (title bar, 46px caption buttons), soft shadows, logical px × `scale_pct`.
- **WM** (`wm.rs`): snap left/right/max, quarters, thirds, edge preview (`SNAP_EDGE 6px`, `SNAP_CORNER 48px`),
  Super+arrow keys, 8 virtual desktops, multi-monitor + work areas, focus-follows-mouse, master/stack tiling.
- **Taskbar / Start / tray** (`taskbar.rs`, `launcher.rs`, `inventory.rs`): centered or left, top or bottom, sizes,
  labels; Alt+Tab (since slice 3: `switcher.rs`, most recent first, thumbnails, switches on Alt release); fuzzy local search over apps, settings, Looks and `act:` toggles; network LED + hard switch,
  clock, Quick Settings and calendar flyouts.
- **Notifications** (`notify.rs`): toasts, center, DND (urgent bypasses), permission gate.
- **Toolkit** (`ui.rs`): immediate-mode widgets, focus ring, an accessibility registry (role/name/value/rect) not yet
  exported to anything. `apphost.rs` hosts a frame function in a window.
- **Theme** (`theme.rs`, `look.rs`): 9 base palettes, HSL accent, tint, radius/title/border/shadow/glow metrics,
  per-token overrides (`ui.c.<token>`), WCAG contrast guard, high contrast, 8 Looks (bundles of keys), night light,
  reduced motion (24 call sites). Since slice 6 the desktop's colours are all tokens (`warning` and `success` added); fixed literals remain only in the pre-session screens (installer, sign-in) and categorical palettes (app tiles, accent swatches).
- **Session** (`session.rs`, `installer.rs`): PBKDF2 accounts with lockout, login + lock screen, setup wizard.

## Configuration today

- **Store:** `ShellBackend.cfg_get/cfg_set` (C vtable, `backend.rs`) over `MemBackend` (`backend_mem.rs`):
  flat `key=value`, ≤256 keys, key < 48 bytes, value < 64 bytes. Helpers `cfg_int/cfg_bool/cfg_set_*`.
- **Keys:** `ui.*`, `wm.*`, `net.hard_off`, `updates.enabled`, `hostname`, `display` (documented in UI-CUSTOMIZATION.md tables,
  but there is no single schema: defaults live at each `cfg_int(.., def)` call site).
- **Load:** the kernel reads the machine config area (`install_read_config`, 4 KiB, `src/kernel/boot/kmain.c:302`) and
  calls `desktop_apply_config` with everything before `[accounts]`. Kernel cmdline `loos.look=`, `loos.night=`, `scale=`.
- **Write-back: none.** Settings writes to the in-memory store only. Every GUI change is lost at reboot.
- **Live apply:** `settings.changes` counter → `Desktop::sync_look()` re-reads behaviour keys each tick. That is the
  existing hot-reload mechanism; there is no file watcher (and no file: config is a raw disk area, not a VFS file).
- **Per user:** none. One machine config; accounts are listed in the same area.

## Missing (relative to the brief)

Context menus (since slice 5: `menu.rs`, on the desktop, title bars, taskbar buttons and Files entries), clipboard (shell has none; win32k and the Wayland
data-device are stubs), drag & drop, per-app notification rules,
lock/sign-out from the desktop (Restart and Shut down shipped in slice 4), screen-reader export, user-editable file associations
(`openwith.rs` already sniffs program bytes and picks Wine/Lin/Prism; documents open in built-in apps; no user override), theme bridge to GTK/Qt, config schema + docs,
persistence of settings, per-user config.

## Constraints that shape the design

- `no_std`, kernel-resident, soft-float kernel (calculator is fixed-point). No serde/toml: parsing is hand-written.
  The existing `key=value` line format is already flat, diffable and AI-friendly; keeping it costs nothing.
- Fixed-size arrays and C ABI structs throughout; zero is a valid initial `Desktop` (lives in `.bss`).
- Toolchain: `cargo +1.97.1` from `crates/` (the pinned 1.63 breaks the workspace).
- Boot tests: `boot/bios/boot_test.sh` expects `desktop: 3 windows at 1920x1080, UI scale 100%`.
- Every QEMU launch shows a GTK window; do not use `QEMU_DISPLAY=none`.
- Unrelated uncommitted work exists in `nsns/` (film tooling). Leave it alone; commit only shell files.
