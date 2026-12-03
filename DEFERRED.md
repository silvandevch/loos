# DEFERRED — LoOS Shell

What is knowingly not done, one line each with the reason. Remove a line when it ships.

- `access.sticky_keys`, `access.uia`, `login.auto`: Settings stores them but nothing acts on them yet — accessibility (slice 8) and session work.
- Per-user settings: one machine-wide `[shell]` slot; accounts share it until multi-user session work (needs a per-account slot layout).
- `Desktop.launch` is an `Option<Vec<u8>>` in a struct that relies on all-zero being valid; zeroed it is `Some(empty)`, not `None` (harmless today, UB in principle) — fix with `Option<Box<_>>` like `cfg_saved`.
- One compat program at a time: a second program opened from Files waits until the first exits (the compat session runs one main process; starting a second one beside it needs process work in `kffi`, not done in slice 4). So pinning a program works while it runs, and a pinned program's "New window" waits for the running one.
- Popups follow `xdg_positioner` (anchor, gravity, offset, flip, slide); `resize_x/y` and `reactive` are not honoured, and a flip is decided by the presenter, so the program is not told its popup moved.
- Hosted windows are 1:1 device pixels: at 200% scale Linux apps are not scaled up (no `wl_output.scale`/HiDPI yet, slice 7).
- `liblooswin` bridge windows (LoOS API test programs) are still drawn by win32k over the whole shell while they exist, not as shell windows.
- Snap groups (restoring a set of snapped windows together) and a hover layout picker on the maximize button: slice 3 shipped keyboard quarter layouts only.
- Always-on-top has no visual marker on the window; Alt+Tab thumbnails are nearest-neighbour scaled.
- Jump lists are actions only (Open / New window, Pin, Close): no recent documents per app yet (needs a per-app recent-files record).
- The power menu has Restart and Shut down; Lock and Sign out need the login screen to run inside a desktop session (session work).
- Text fields have no selection: Ctrl+C/X take the whole field, Notepad copies the current line.
- Clipboard is text only (text/plain; utf-8 and friends); images and file lists from programs are not bridged.
- Drag and drop between programs and the shell is not bridged (wl_data_device start_drag is ignored).
- Context menus: no "Open with" choice in Files (file associations are slice 7) and no Shift+F10 / Menu key yet (keyboard opens the window menu with Alt+Space only). Program windows (Linux, Wine, macOS) show their own menus.
- Shortcuts are rebound in the config file only: Settings lists them (conflicts in red) but has no key-capture editor yet. The switcher must be held with Alt or Super (only those report their release).
- Pre-session screens (installer, sign-in) keep the fixed LoOS look rather than theme tokens: no user theme exists before sign-in.
