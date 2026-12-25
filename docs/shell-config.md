<!-- Generated from crates/loos-shell/src/config.rs (config::markdown). Do not edit: change the schema and run
     LOOS_BLESS=1 cargo +1.97.1 test -p loos-shell docs_match_schema   (from crates/) -->
# LoOS shell configuration

Every setting the shell reads is one line `key=value`. This page lists all of them; nothing else is read.

## Where settings live

| Source | Wins over | Written by |
|---|---|---|
| Defaults (the table below) | | the shell source (`crates/loos-shell/src/config.rs`) |
| Machine config (first 2 KiB of the installed config area) | defaults | the installer |
| `[shell]` slot (last 2 KiB of the config area) | machine config | the shell, whenever a setting changes (GUI, Quick Settings, shortcuts) |
| Kernel command line (`loos.look=<id>`, `loos.night=<0-100>`, `scale=<pct>`) | everything, for this boot only | you, at boot |

The Settings app is a view over these keys: changing a toggle writes the key, and the shell saves the `[shell]` slot
about a second later. The slot holds only values that differ from the defaults. Account data (password hashes) is never
in the slot, so a settings write cannot damage it. Live systems (not installed) keep settings for the session only.

## Format

```
# Lines starting with '#' are comments.
[shell]
ui.base=nord
ui.accent_hex=#88C0D0
wm.tiling=1
```

- One `key=value` per line; everything after the first `=` is the value. No quoting, no spaces around `=`.
- Lines before any `[section]` and inside `[shell]` are settings. Other sections (`[accounts]`) are not settings.
- A line with an unknown key or an invalid value is skipped and reported on the serial log
  (`config: line 4: ui.radius=99: expected a whole number -1..24`); the other lines still apply.
- Applying a **Look** (Settings > Looks, or `loos.look=<id>`) writes the Look's keys; each stays editable afterwards.

## Keys

| Key | Type | Default | GUI | Meaning |
|---|---|---|---|---|
| `ui.base` | dark \| light \| hc \| amoled \| nord \| dracula \| solarized \| gruvbox \| paper \| mocha \| latte \| ayu \| everforest \| equilibrium \| tokyo \| rosepine \| onedark \| kanagawa | `mocha` | Personalize | Base palette. |
| `ui.accent_hex` | `#RRGGBB` or empty | `(empty)` | Personalize, Quick Settings | Accent colour. Empty: the palette's own (or the legacy `ui.accent` swatch when one was picked). |
| `ui.accent` | int 0..5 | `0` | Appearance | Legacy accent swatch (0-5), used when `ui.accent_hex` is empty. |
| `ui.theme` | int 0..2 | `0` | Appearance | Legacy theme: 0 dark, 1 light, 2 high contrast. `ui.base` wins when set. |
| `ui.high_contrast` | bool (0/1) | `0` | Accessibility | High-contrast palette. Overrides every theme. |
| `ui.tint` | int 0..100 | `0` | Personalize | Lean surfaces and borders toward the accent hue (%). |
| `ui.radius` | int -1..24 | `14` | Personalize, Theming | Corner radius in px of windows; tiles, chips and panels scale with it. -1: 8. |
| `ui.title_h` | 0 or int 20..48 | `0` | Personalize | Title bar height in px. 0: default. |
| `ui.border` | 0 or int 1..4 | `0` | Personalize | Window border width in px. 0: default. |
| `ui.shadow` | int 0..150 | `100` | Personalize | Window drop shadow strength (%). |
| `ui.glow` | int 0..150 | `100` | Personalize | Wallpaper glow strength (%). 0: flat gradient, cheapest to draw. |
| `ui.opacity` | int 40..100 | `92` | Personalize, Quick Settings | Opacity (%) of the bar, tiles and panels. What shows through is the wallpaper (blurred with `ui.blur`), never a window. |
| `ui.icons` | int 0..2 | `0` | Personalize | App tile shape: 0 rounded, 1 circle, 2 square. |
| `ui.wallpaper` | int 0..5 | `5` | Personalize, Dash (Wallpapers) | Wallpaper: 5 lines around the accent colour with the LoOS mark, 0 gradient with glows, 1 plain gradient, 2 aurora bands, 3 flat colour, 4 picture (`ui.wallpaper_image`). |
| `ui.wallpaper_image` | text ≤63 bytes | `(empty)` | Personalize; Files and desktop menu: Set as desktop background | Picture file for wallpaper 4: PNG, JPEG (baseline or progressive) or BMP. Empty or unreadable: the glow gradient, with a notification saying why. |
| `ui.wallpaper_fit` | int 0..4 | `0` | Personalize | How the picture covers the screen: 0 fill (crop), 1 fit (bars in the desktop colour), 2 stretch, 3 centre, 4 tile. |
| `ui.guard` | bool (0/1) | `1` | Personalize | Contrast guard: keep text at least 4.5:1 against its background. |
| `ui.c.<token>` | `#RRGGBB` or empty | `(empty)` | Personalize | Override one theme colour token. Empty: from the palette. |
| `ui.blur` | bool (0/1) | `1` | Dash (Theming) | Blur the wallpaper behind the bar, tiles, quick settings and the dash. |
| `ui.mono` | int 0..2 | `1` | Dash (Theming) | Monospaced font: 0 nowhere, 1 the bar, clocks and headings, 2 everywhere. |
| `keys.<action>` | shortcut, `none` or empty | `(empty)` | Behavior (listed) | Shortcut for one shell action. Empty: the built-in one (table below); `none`: off. |
| `ui.look` | (empty) \| loos \| classic \| dock \| tiler \| paper \| midnight \| lean \| large \| glow | `(empty)` | Looks | Last applied Look (informational: applying a Look writes its keys). |
| `ui.scale` | 0 or int 100..300 | `0` | Appearance, Accessibility | UI scale (%). 0: automatic from the screen resolution. |
| `ui.reduce_motion` | bool (0/1) | `0` | Appearance, Accessibility, Quick Settings | No animations. |
| `ui.night` | int 0..100 | `0` | Behavior | Night light strength (%). 0: off. |
| `ui.taskbar.style` | classic \| full \| floating \| split | `full` | Personalize, Dash (Theming) | `classic` Windows-like taskbar and Start; `full` chip bar over the whole edge; `floating` chip bar as a centered pill; `split` full bar plus a separate dock with the center chips on the other edge. |
| `ui.bar.left` | text ≤95 bytes | `dash,workspaces,media,system` | Dash (Applets), right click on a chip | Chips at the start of the bar, comma separated. Every id is listed below. |
| `ui.bar.center` | text ≤95 bytes | `search,apps,sep,calculator` | Dash (Applets), right click on a chip | Chips in the middle of the bar (the dock with `split`). |
| `ui.bar.right` | text ≤95 bytes | `battery,network,volume,date,clock,bell` | Dash (Applets), right click on a chip | Chips at the end of the bar. |
| `ui.dash.tiles` | text ≤95 bytes | `clock,date,apps:3,system,battery,media,apps` | Dash (Applets), right click on a tile | Tiles of the dash in order. `apps:3` places the next three apps, `apps` all that are left. |
| `ui.dash.columns` | 0 or int 3..10 | `0` | Dash (Theming) | Tiles per row in the dash. 0: from the screen width. |
| `ui.desktop.widgets` | text ≤95 bytes | `clock:-191:0,date:-1:0,media:-1:190` | Dash (Applets), drag on the desktop | Tiles on the desktop as `id:x:y`, in pixels from the left and the top; below 0 from the right and the bottom (-1 touches that edge). |
| `clock.zone` | int -720..840 | `0` | Dash (Theming) | How far this computer's clock is ahead of UTC, in minutes. Only the world clocks use it. |
| `clock.world` | text ≤95 bytes | `UTC 0,Shanghai 480` | config only | World clocks in quick settings: name and minutes ahead of UTC. The offsets are fixed: daylight saving is not followed. |
| `ui.taskbar.center` | bool (0/1) | `1` | Personalize, Quick Settings | Center the taskbar icons. |
| `ui.taskbar.labels` | bool (0/1) | `0` | Personalize, Quick Settings | Show window titles next to taskbar icons. |
| `ui.taskbar.top` | bool (0/1) | `0` | Personalize | Taskbar at the top of the screen. |
| `ui.taskbar.size` | int 0..2 | `1` | Personalize | Taskbar size: 0 small, 1 medium, 2 large. |
| `taskbar.pins` | text ≤95 bytes | `files,loos-browser.exe,loos-store.exe` | Taskbar button menu: Pin / Unpin | Pinned apps, comma separated: Start targets (`files`, `settings`, `loos-cmd.exe`, `calc.exe`, `loos-notepad.exe`, `loos-taskmgr.exe`, `loos-browser.exe`, `loos-store.exe`) or program paths (`/programs/usr/bin/kcalc`). |
| `audio.volume` | int 0..100 | `50` | Quick Settings, keys.volume_up/down | Output volume (%). Kept while there is no audio device. |
| `display.brightness` | int 10..100 | `100` | Quick Settings, keys.brightness_up/down | Screen brightness (%). The shell dims what it draws, so it works on every display. |
| `audio.muted` | bool (0/1) | `0` | Quick Settings, keys.mute | Output muted. |
| `desktop.icons` | bool (0/1) | `1` | Desktop menu, Start (Toggle desktop icons) | Show icons on the desktop: Files, Home, then the desktop folder's entries. |
| `desktop.icon_size` | int 0..2 | `1` | Desktop menu | Desktop icon size: 0 small, 1 medium, 2 large. |
| `desktop.folder` | text ≤95 bytes | `(empty)` | config only | Folder whose entries are desktop icons. Empty: `/home/user/Desktop`. |
| `files.open_with` | text ≤95 bytes | `txt=notepad,md=notepad,log=notepad,ini=notepad,conf=notepad,json=notepad,csv=notepad` | Files: Open with | Document associations, comma separated `ext=handler`: `notepad` or a program path (`odt=/programs/usr/bin/kwrite`). Programs are recognised by their bytes and need no entry. |
| `wm.tiling` | bool (0/1) | `0` | Behavior, Super+T | Master/stack tiling. |
| `wm.gap` | int 0..24 | `6` | Behavior | Gap between tiles in px. |
| `wm.master` | int 30..70 | `55` | Behavior | Main tile width (%). |
| `wm.focus` | int 0..1 | `0` | Behavior | 0: click to focus. 1: focus follows the mouse. |
| `access.sticky_keys` | bool (0/1) | `0` | Accessibility | Sticky keys (stored only: not acted on yet, see DEFERRED.md). |
| `access.uia` | bool (0/1) | `0` | Accessibility | Screen reader bridge (stored only: not acted on yet, see DEFERRED.md). |
| `login.auto` | bool (0/1) | `0` | Accounts | Sign in automatically (stored only: not acted on yet, see DEFERRED.md). |
| `net.hard_off` | bool (0/1) | `0` | Privacy, taskbar network switch | Hard network switch: 1 blocks all traffic. |
| `location.place` | text ≤63 bytes | `(empty)` | Privacy | Where this computer is, for programs you allow to know: a city as Settings lists it, or `47.38, 8.54`. Empty: they are told nothing. |
| `bluetooth.on` | bool (0/1) | `1` | Privacy | Bluetooth for programs. Each is asked about before it may see devices. |
| `updates.enabled` | bool (0/1) | `0` | Updates | Check for updates after sign-in (opt-in). |
| `updates.offline` | bool (0/1) | `0` | config only | Never contact the update server. |
| `updates.mirror` | text ≤95 bytes | `(empty)` | config only | Update server address. Empty: the official LoOS server. Updates must be signed either way. |
| `drivers.allow_unsigned` | bool (0/1) | `0` | Devices & drivers | Allow kernel modules and drivers without a signature until the next start. UNSAFE: they can be malware and run with full kernel privileges; only driver developers should use it, never normal users. The same as `loos signing disable`; every start requires signatures. Not written back by the shell. |
| `hostname` | text ≤63 bytes | `(empty)` | config only | Machine name, set by the installer. Not written back by the shell. |
| `display` | text ≤31 bytes | `(empty)` | config only | Display mode, set by the installer. Not written back by the shell. |

`<token>` is one of: desktop, surface, surface_hi, border, text, text_dim, accent, accent_text, danger, title_inactive, warning, success.

Chips (`ui.bar.*`) and tiles (`ui.dash.tiles`, `ui.desktop.widgets`):

| Id | Applet | Chip | Tile |
|---|---|---|---|
| `dash` | Dash | yes |  |
| `search` | Search | yes |  |
| `apps` | Dock | yes |  |
| `workspaces` | Workspaces | yes |  |
| `focused` | Focused | yes |  |
| `system` | Processes | yes | yes |
| `clock` | Clock | yes | yes |
| `date` | Calendar | yes | yes |
| `media` | Media | yes | yes |
| `calculator` | Calculator | yes | yes |
| `bell` | Notifications | yes | yes |
| `network` | Network | yes | yes |
| `volume` | Volume | yes | yes |
| `brightness` | Brightness | yes | yes |
| `battery` | Energy | yes | yes |
| `night` | Night light | yes | yes |
| `keyboard` | Keyboard | yes | yes |
| `settings` | Settings | yes | yes |
| `session` | Session | yes | yes |
| `sep` | Separator | yes |  |

`<action>` and its built-in shortcut:

| Action | Default | Does |
|---|---|---|
| `start` | Super | Open or close Start |
| `palette` | Ctrl+Space | Search apps, files and settings |
| `switch` | Alt+Tab | Switch windows, most recent first |
| `switch_back` | Alt+Shift+Tab | Switch windows, backwards |
| `close` | Alt+F4 | Close the window |
| `window_menu` | Alt+Space | Window menu |
| `snap_left` | Super+Left | Snap left |
| `snap_right` | Super+Right | Snap right |
| `maximize` | Super+Up | Maximize; on a half: top quarter |
| `minimize` | Super+Down | Restore or minimize; on a half: bottom quarter |
| `monitor_left` | Super+Shift+Left | Move the window to the monitor on the left |
| `monitor_right` | Super+Shift+Right | Move the window to the monitor on the right |
| `tile` | Super+T | Tile windows on or off |
| `on_top` | Ctrl+Super+T | Keep the window on top (again to release) |
| `show_desktop` | Super+D | Show the desktop (again to bring the windows back) |
| `volume_up` | Ctrl+Super+Up | Volume up |
| `volume_down` | Ctrl+Super+Down | Volume down |
| `mute` | Ctrl+Super+M | Mute or unmute |
| `clipboard` | Super+V | Clipboard history: paste something copied earlier |
| `files` | Super+E | Open Files |
| `settings` | Super+I | Open Settings |
| `task_manager` | Ctrl+Shift+Esc | Open Task Manager |
| `run` | Super+R | Run: Start with the search ready |
| `minimize_all` | Super+M | Minimize all windows |
| `restore_all` | Super+Shift+M | Restore minimized windows |
| `minimize_others` | Super+Home | Minimize all but the active window (again to bring them back) |
| `desktop_prev` | Ctrl+Super+Left | Previous virtual desktop |
| `desktop_next` | Ctrl+Super+Right | Next virtual desktop |
| `screenshot` | Super+Shift+S | Screenshot to Pictures/Screenshots |
| `quick_settings` | Super+A | Quick Settings |
| `tall` | Super+Shift+Up | Stretch the window to the full screen height |
| `dnd` | Ctrl+Super+N | Do not disturb on or off |
| `center` | Super+C | Center the window on its screen |
| `terminal` | Ctrl+Alt+T | Open LoCmd |
| `notepad` | Ctrl+Alt+N | Open Notepad |
| `brightness_up` | Ctrl+Super+PgUp | Brightness up |
| `brightness_down` | Ctrl+Super+PgDn | Brightness down |
| `key_sheet` | Super+/ | Show all keyboard shortcuts |
| `media` | Ctrl+Super+P | What is playing: the media controls |
| `third_left` | Super+Alt+Left | Snap to the left third |
| `third_center` | Super+Alt+Down | Snap to the middle third |
| `third_right` | Super+Alt+Right | Snap to the right third |
| `two_thirds_left` | Super+Alt+Shift+Left | Snap to the left two thirds |
| `two_thirds_right` | Super+Alt+Shift+Right | Snap to the right two thirds |
| `half_top` | Super+Alt+Up | Snap to the top half |
| `half_bottom` | Super+Alt+Shift+Down | Snap to the bottom half |
| `restore` | Super+Shift+R | Undo a snap or maximize |
| `nudge_left` | Ctrl+Alt+Left | Move the window left |
| `nudge_right` | Ctrl+Alt+Right | Move the window right |
| `nudge_up` | Ctrl+Alt+Up | Move the window up |
| `nudge_down` | Ctrl+Alt+Down | Move the window down |
| `grow` | Super+= | Make the window bigger |
| `shrink` | Super+- | Make the window smaller |
| `wide` | Super+W | Stretch the window to the full screen width |
| `cascade` | Super+Shift+C | Cascade the windows |
| `focus_left` | Ctrl+Super+Alt+Left | Focus the window on the left |
| `focus_right` | Ctrl+Super+Alt+Right | Focus the window on the right |
| `focus_up` | Ctrl+Super+Alt+Up | Focus the window above |
| `focus_down` | Ctrl+Super+Alt+Down | Focus the window below |
| `next_window` | Super+] | Focus the next window |
| `prev_window` | Super+[ | Focus the previous window |
| `send_prev` | Ctrl+Super+Shift+Left | Send the window to the previous desktop and go there |
| `send_next` | Ctrl+Super+Shift+Right | Send the window to the next desktop and go there |
| `first_desktop` | Ctrl+Super+Home | First virtual desktop |
| `last_desktop` | Ctrl+Super+End | Last virtual desktop |
| `master_narrower` | Ctrl+Super+, | Tiling: narrower main window |
| `master_wider` | Ctrl+Super+. | Tiling: wider main window |
| `night` | Ctrl+Super+L | Night light on or off |
| `motion` | Ctrl+Super+R | Reduce motion on or off |
| `focus_mode` | Ctrl+Super+F | Focus follows the mouse, or click to focus |
| `airplane` | Ctrl+Super+A | Network off or on |
| `icons` | Super+Alt+I | Show or hide the desktop icons |
| `theme` | Super+Alt+L | Dark or light theme |
| `browser` | Super+B | Open the Browser |
| `store` | Super+S | Open the Store |
| `calculator` | Super+K | Open Calculator |
| `clear_notifications` | Super+Shift+N | Clear all notifications |
| `clock` | Super+Alt+T | Show the time and date |
| (fixed) | Super+1 .. 8 | Go to desktop 1 .. 8 |
| (fixed) | Super+Shift+1 .. 8 | Send the window to desktop 1 .. 8 |
| (fixed) | Super+N | Notifications |
| (fixed) | Volume keys, Mute | Volume up / down, mute |
| (fixed) | Brightness keys | Brightness up / down |
| (fixed) | Play/Pause, Next, Previous, Stop | Control what is playing |
| (fixed) | Print Screen | Screenshot |
| (fixed) | Search key | Search apps, files and settings |
| (fixed) | My Computer, Calculator, Home keys | Open Files, Calculator, Browser |
| (fixed) | Power, Sleep keys | Restart or Shut down |
| (fixed) | Ctrl+Alt+Delete | Task Manager |
| (fixed) | Caps Lock, Num Lock | Show whether they are on |
| (fixed) | Menu key, Shift+F10 | The item menu in Files |
| (fixed) | Ctrl+D, Alt+N, Alt+Home | Files: duplicate, new text file, home folder |
| (fixed) | Ctrl+/, Ctrl+T, Ctrl+B | Notepad: comment lines, trim trailing spaces, jump to the matching bracket |
| (fixed) | Ctrl+H, Ctrl+Enter | Notepad: replace all (old => new), open a line below (Shift: above) |
| (fixed) | F6, F7, F8, F10 | Notepad: line numbers, Title Case, remove duplicate lines, reverse lines |
| (fixed) | Ctrl+G, Ctrl+H | Calculator: thousands separators, hex / binary / octal |
| (fixed) | Ctrl+L, R, P, Q, Up/Down | Calculator: memory clear, recall, add, subtract; step through history |
