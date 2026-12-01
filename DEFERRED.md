# DEFERRED — LoOS Shell

What is knowingly not done, one line each with the reason. Remove a line when it ships.

- `access.sticky_keys`, `access.uia`, `login.auto`: Settings stores them but nothing acts on them yet — accessibility (slice 8) and session work.
- Per-user settings: one machine-wide `[shell]` slot; accounts share it until multi-user session work (needs a per-account slot layout).
- `Desktop.launch` is an `Option<Vec<u8>>` in a struct that relies on all-zero being valid; zeroed it is `Some(empty)`, not `None` (harmless today, UB in principle) — fix with `Option<Box<_>>` like `cfg_saved`.
- One compat program at a time: a second program opened from Files waits until the first exits (the session runs one main process; spawning more into it is slice 4 launcher work).
- Wayland popups (menus, tooltips) open at cascade positions: the server ignores `xdg_positioner`, so menus are not placed under their anchor yet (slice 7, compat bridges).
- Hosted windows are 1:1 device pixels: at 200% scale Linux apps are not scaled up (no `wl_output.scale`/HiDPI yet, slice 7).
- `liblooswin` bridge windows (LoOS API test programs) are still drawn by win32k over the whole shell while they exist, not as shell windows.
- Alt+Tab cycles in window-creation order, not most-recently-used, and has no previews (slice 3).
- `boot/open_test.sh /usr/bin/echo` fails (no launch is taken after `loos.open`); it already failed before slice 1 (checked at c158ba4) — needs its own investigation.
