//! The shell's configuration schema: every key the shell reads, its type, range, default and meaning, in one table.
//!
//! The store is the backend's flat `key=value` config ([`ShellBackend::cfg_get`]); this module is the only place that
//! knows defaults. Text form (machine config area, `[shell]` slot, `desktop_apply_config`):
//!
//! ```text
//! # comment lines start with '#'
//! [shell]
//! ui.base=nord
//! wm.tiling=1
//! ```
//!
//! Lines before any section header and inside `[shell]` are settings; any other section (`[accounts]`) is skipped.
//! Unknown keys and invalid values are rejected line by line and reported, never half-applied.
//! `docs/shell-config.md` is generated from [`KEYS`] by [`markdown`] (a test keeps the two equal).
#![allow(missing_docs)]

use crate::backend::{atoi, ShellBackend};
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

/// Value type of a key.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// `0` or `1`.
    Bool,
    /// Whole number in `lo..=hi`.
    Int(i32, i32),
    /// `0` (automatic / built-in default) or a whole number in `lo..=hi`.
    Auto(i32, i32),
    /// One of the listed words.
    Choice(&'static [&'static str]),
    /// `#RRGGBB`, or empty for "not set".
    Color,
    /// A key chord ("Ctrl+Alt+T", "Super+Left"), "none", or empty for the built-in one ([`crate::shortcuts`]).
    Chord,
    /// Free text up to this many bytes (no `=`-splitting issues: everything after the first `=` is the value).
    Text(usize),
}

/// One configuration key.
pub struct Key {
    /// Full name. `<token>` in a name is a placeholder for one of [`crate::theme::TOKEN_NAMES`].
    pub name: &'static str,
    pub kind: Kind,
    /// Value when the key is absent.
    pub default: &'static str,
    /// Written back when the user changes it. Installer-owned machine keys are not.
    pub saved: bool,
    /// Where the GUI exposes it (empty: config only).
    pub gui: &'static str,
    /// One line for the docs.
    pub doc: &'static str,
}

const BASES: &[&str] = &["dark", "light", "hc", "amoled", "nord", "dracula", "solarized", "gruvbox", "paper", "mocha", "latte", "ayu", "everforest", "equilibrium", "tokyo", "rosepine", "onedark", "kanagawa"];
const LOOK_IDS: &[&str] = &["", "loos", "classic", "dock", "tiler", "paper", "midnight", "lean", "large", "glow"];

/// Bar styles, in the order of `bar::STYLE_*`.
pub const STYLES: &[&str] = &["classic", "full", "floating", "split"];

const fn k(name: &'static str, kind: Kind, default: &'static str, gui: &'static str, doc: &'static str) -> Key {
    Key { name, kind, default, saved: true, gui, doc }
}

/// Every key, in the order the docs and the saved text list them.
pub const KEYS: &[Key] = &[
    // ---- theme
    k("ui.base", Kind::Choice(BASES), "mocha", "Personalize", "Base palette."),
    k("ui.accent_hex", Kind::Color, "", "Personalize, Quick Settings", "Accent colour. Empty: the palette's own (or the legacy `ui.accent` swatch when one was picked)."),
    k("ui.accent", Kind::Int(0, 5), "0", "Appearance", "Legacy accent swatch (0-5), used when `ui.accent_hex` is empty."),
    k("ui.theme", Kind::Int(0, 2), "0", "Appearance", "Legacy theme: 0 dark, 1 light, 2 high contrast. `ui.base` wins when set."),
    k("ui.high_contrast", Kind::Bool, "0", "Accessibility", "High-contrast palette. Overrides every theme."),
    k("ui.tint", Kind::Int(0, 100), "0", "Personalize", "Lean surfaces and borders toward the accent hue (%)."),
    k("ui.radius", Kind::Int(-1, 24), "14", "Personalize, Theming", "Corner radius in px of windows; tiles, chips and panels scale with it. -1: 8."),
    k("ui.title_h", Kind::Auto(20, 48), "0", "Personalize", "Title bar height in px. 0: default."),
    k("ui.border", Kind::Auto(1, 4), "0", "Personalize", "Window border width in px. 0: default."),
    k("ui.shadow", Kind::Int(0, 150), "100", "Personalize", "Window drop shadow strength (%)."),
    k("ui.glow", Kind::Int(0, 150), "100", "Personalize", "Wallpaper glow strength (%). 0: flat gradient, cheapest to draw."),
    k("ui.opacity", Kind::Int(40, 100), "92", "Personalize, Quick Settings", "Opacity (%) of the bar, tiles and panels. What shows through is the wallpaper (blurred with `ui.blur`), never a window."),
    k("ui.icons", Kind::Int(0, 2), "0", "Personalize", "App tile shape: 0 rounded, 1 circle, 2 square."),
    k("ui.wallpaper", Kind::Int(0, 5), "5", "Personalize, Dash (Wallpapers)", "Wallpaper: 5 lines around the accent colour with the LoOS mark, 0 gradient with glows, 1 plain gradient, 2 aurora bands, 3 flat colour, 4 picture (`ui.wallpaper_image`)."),
    k("ui.wallpaper_image", Kind::Text(63), "", "Personalize; Files and desktop menu: Set as desktop background", "Picture file for wallpaper 4: PNG, JPEG (baseline or progressive) or BMP. Empty or unreadable: the glow gradient, with a notification saying why."),
    k("ui.wallpaper_fit", Kind::Int(0, 4), "0", "Personalize", "How the picture covers the screen: 0 fill (crop), 1 fit (bars in the desktop colour), 2 stretch, 3 centre, 4 tile."),
    k("ui.guard", Kind::Bool, "1", "Personalize", "Contrast guard: keep text at least 4.5:1 against its background."),
    k("ui.c.<token>", Kind::Color, "", "Personalize", "Override one theme colour token. Empty: from the palette."),
    k("ui.blur", Kind::Bool, "1", "Dash (Theming)", "Blur the wallpaper behind the bar, tiles, quick settings and the dash."),
    k("ui.mono", Kind::Int(0, 2), "1", "Dash (Theming)", "Monospaced font: 0 nowhere, 1 the bar, clocks and headings, 2 everywhere."),
    // ---- keyboard shortcuts
    k("keys.<action>", Kind::Chord, "", "Behavior (listed)", "Shortcut for one shell action. Empty: the built-in one (table below); `none`: off."),
    k("ui.look", Kind::Choice(LOOK_IDS), "", "Looks", "Last applied Look (informational: applying a Look writes its keys)."),
    // ---- display and motion
    k("ui.scale", Kind::Auto(100, 300), "0", "Appearance, Accessibility", "UI scale (%). 0: automatic from the screen resolution."),
    k("ui.reduce_motion", Kind::Bool, "0", "Appearance, Accessibility, Quick Settings", "No animations."),
    k("ui.night", Kind::Int(0, 100), "0", "Behavior", "Night light strength (%). 0: off."),
    // ---- taskbar
    k("ui.taskbar.style", Kind::Choice(STYLES), "full", "Personalize, Dash (Theming)", "`classic` Windows-like taskbar and Start; `full` chip bar over the whole edge; `floating` chip bar as a centered pill; `split` full bar plus a separate dock with the center chips on the other edge."),
    k("ui.bar.left", Kind::Text(95), "dash,workspaces,media,system", "Dash (Applets), right click on a chip", "Chips at the start of the bar, comma separated. Every id is listed below."),
    k("ui.bar.center", Kind::Text(95), "search,apps,sep,calculator", "Dash (Applets), right click on a chip", "Chips in the middle of the bar (the dock with `split`)."),
    k("ui.bar.right", Kind::Text(95), "battery,network,volume,date,clock,bell", "Dash (Applets), right click on a chip", "Chips at the end of the bar."),
    k("ui.dash.tiles", Kind::Text(95), "clock,date,apps:3,system,battery,media,apps", "Dash (Applets), right click on a tile", "Tiles of the dash in order. `apps:3` places the next three apps, `apps` all that are left."),
    k("ui.dash.columns", Kind::Auto(3, 10), "0", "Dash (Theming)", "Tiles per row in the dash. 0: from the screen width."),
    k("ui.desktop.widgets", Kind::Text(95), "clock:-191:0,date:-1:0,media:-1:190", "Dash (Applets), drag on the desktop", "Tiles on the desktop as `id:x:y`, in pixels from the left and the top; below 0 from the right and the bottom (-1 touches that edge)."),
    k("clock.zone", Kind::Int(-720, 840), "0", "Dash (Theming)", "How far this computer's clock is ahead of UTC, in minutes. Only the world clocks use it."),
    k("clock.world", Kind::Text(95), "UTC 0,Shanghai 480", "", "World clocks in quick settings: name and minutes ahead of UTC. The offsets are fixed: daylight saving is not followed."),
    k("ui.taskbar.center", Kind::Bool, "1", "Personalize, Quick Settings", "Center the taskbar icons."),
    k("ui.taskbar.labels", Kind::Bool, "0", "Personalize, Quick Settings", "Show window titles next to taskbar icons."),
    k("ui.taskbar.top", Kind::Bool, "0", "Personalize", "Taskbar at the top of the screen."),
    k("ui.taskbar.size", Kind::Int(0, 2), "1", "Personalize", "Taskbar size: 0 small, 1 medium, 2 large."),
    k("taskbar.pins", Kind::Text(95), "files,loos-browser.exe,loos-store.exe", "Taskbar button menu: Pin / Unpin", "Pinned apps, comma separated: Start targets (`files`, `settings`, `loos-cmd.exe`, `calc.exe`, `loos-notepad.exe`, `loos-taskmgr.exe`, `loos-browser.exe`, `loos-store.exe`) or program paths (`/programs/usr/bin/kcalc`)."),
    // ---- window manager
    k("audio.volume", Kind::Int(0, 100), "50", "Quick Settings, keys.volume_up/down", "Output volume (%). Kept while there is no audio device."),
    k("display.brightness", Kind::Int(10, 100), "100", "Quick Settings, keys.brightness_up/down", "Screen brightness (%). The shell dims what it draws, so it works on every display."),
    k("audio.muted", Kind::Bool, "0", "Quick Settings, keys.mute", "Output muted."),
    k("desktop.icons", Kind::Bool, "1", "Desktop menu, Start (Toggle desktop icons)", "Show icons on the desktop: Files, Home, then the desktop folder's entries."),
    k("desktop.icon_size", Kind::Int(0, 2), "1", "Desktop menu", "Desktop icon size: 0 small, 1 medium, 2 large."),
    k("desktop.folder", Kind::Text(95), "", "", "Folder whose entries are desktop icons. Empty: `/home/user/Desktop`."),
    k("files.open_with", Kind::Text(95), "txt=notepad,md=notepad,log=notepad,ini=notepad,conf=notepad,json=notepad,csv=notepad", "Files: Open with", "Document associations, comma separated `ext=handler`: `notepad` or a program path (`odt=/programs/usr/bin/kwrite`). Programs are recognised by their bytes and need no entry."),
    k("wm.tiling", Kind::Bool, "0", "Behavior, Super+T", "Master/stack tiling."),
    k("wm.gap", Kind::Int(0, 24), "6", "Behavior", "Gap between tiles in px."),
    k("wm.master", Kind::Int(30, 70), "55", "Behavior", "Main tile width (%)."),
    k("wm.focus", Kind::Int(0, 1), "0", "Behavior", "0: click to focus. 1: focus follows the mouse."),
    // ---- accessibility
    k("access.sticky_keys", Kind::Bool, "0", "Accessibility", "Sticky keys (stored only: not acted on yet, see DEFERRED.md)."),
    k("access.uia", Kind::Bool, "0", "Accessibility", "Screen reader bridge (stored only: not acted on yet, see DEFERRED.md)."),
    k("login.auto", Kind::Bool, "0", "Accounts", "Sign in automatically (stored only: not acted on yet, see DEFERRED.md)."),
    // ---- privacy and updates
    k("net.hard_off", Kind::Bool, "0", "Privacy, taskbar network switch", "Hard network switch: 1 blocks all traffic."),
    k("location.place", Kind::Text(63), "", "Privacy", "Where this computer is, for programs you allow to know: a city as Settings lists it, or `47.38, 8.54`. Empty: they are told nothing."),
    k("bluetooth.on", Kind::Bool, "1", "Privacy", "Bluetooth for programs. Each is asked about before it may see devices."),
    k("updates.enabled", Kind::Bool, "0", "Updates", "Check for updates after sign-in (opt-in)."),
    k("updates.offline", Kind::Bool, "0", "", "Never contact the update server."),
    k("updates.mirror", Kind::Text(95), "", "", "Update server address. Empty: the official LoOS server. Updates must be signed either way."),
    // ---- drivers (session-only: never written back)
    Key { name: "drivers.allow_unsigned", kind: Kind::Bool, default: "0", saved: false, gui: "Devices & drivers",
          doc: "Allow kernel modules and drivers without a signature until the next start. UNSAFE: they can be malware and run with full kernel privileges; only driver developers should use it, never normal users. The same as `loos signing disable`; every start requires signatures." },
    // ---- machine (installer-owned)
    Key { name: "hostname", kind: Kind::Text(63), default: "", saved: false, gui: "", doc: "Machine name, set by the installer." },
    Key { name: "display", kind: Kind::Text(31), default: "", saved: false, gui: "", doc: "Display mode, set by the installer." },
];

/// The schema entry for `name` (a `ui.c.<token>` name matches the placeholder entry).
pub fn find(name: &str) -> Option<&'static Key> {
    if let Some(tok) = name.strip_prefix("ui.c.") {
        let known = crate::theme::TOKEN_NAMES.iter().any(|t| &t[..t.len() - 1] == tok.as_bytes());
        return if known { KEYS.iter().find(|k| k.name == "ui.c.<token>") } else { None };
    }
    if let Some(id) = name.strip_prefix("keys.") {
        let known = crate::shortcuts::ACTIONS.iter().any(|a| a.id == id);
        return if known { KEYS.iter().find(|k| k.name == "keys.<action>") } else { None };
    }
    KEYS.iter().find(|k| k.name == name)
}

/// Checks `value` against the key's type. `Err` says why, in words for the user.
pub fn check(key: &Key, value: &str) -> Result<(), String> {
    let int = |v: &str| -> Option<i32> {
        let digits = v.strip_prefix('-').unwrap_or(v);
        if digits.is_empty() || digits.len() > 9 || !digits.bytes().all(|b| b.is_ascii_digit()) {
            None
        } else {
            Some(atoi(v.as_bytes()))
        }
    };
    match key.kind {
        Kind::Bool if value == "0" || value == "1" => Ok(()),
        Kind::Bool => Err("expected 0 or 1".into()),
        Kind::Int(lo, hi) => match int(value) {
            Some(n) if (lo..=hi).contains(&n) => Ok(()),
            _ => Err(format!("expected a whole number {lo}..{hi}")),
        },
        Kind::Auto(lo, hi) => match int(value) {
            Some(n) if n == 0 || (lo..=hi).contains(&n) => Ok(()),
            _ => Err(format!("expected 0 (automatic) or {lo}..{hi}")),
        },
        Kind::Choice(words) if words.contains(&value) => Ok(()),
        Kind::Choice(words) => Err(format!("expected one of: {}", words.iter().filter(|w| !w.is_empty()).copied().collect::<Vec<_>>().join(", "))),
        Kind::Color => {
            let ok = value.is_empty() || (value.len() == 7 && value.starts_with('#') && value[1..].bytes().all(|b| b.is_ascii_hexdigit()));
            if ok { Ok(()) } else { Err("expected #RRGGBB or nothing".into()) }
        }
        Kind::Chord if crate::shortcuts::check(value) => Ok(()),
        Kind::Chord => Err("expected a shortcut like Ctrl+Alt+T or Super+Left, or none".into()),
        Kind::Text(max) if value.len() <= max && !value.bytes().any(|b| b < 0x20) => Ok(()),
        Kind::Text(max) => Err(format!("expected text up to {max} bytes")),
    }
}

fn nul(name: &str) -> Vec<u8> {
    let mut v = Vec::with_capacity(name.len() + 1);
    v.extend_from_slice(name.as_bytes());
    v.push(0);
    v
}

/// The effective value of `name`: the stored value when it is set and valid, else the schema default.
pub fn get(be: &ShellBackend, name: &str) -> String {
    let key = find(name).unwrap_or_else(|| panic!("config key {name} is not in config::KEYS"));
    let mut buf = [0u8; 128];
    if be.cfg_get(&nul(name), &mut buf) {
        let n = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
        if let Ok(v) = core::str::from_utf8(&buf[..n]) {
            if check(key, v).is_ok() {
                return v.into();
            }
        }
    }
    key.default.into()
}

/// Stores `value` for `name` (a schema key; the value must pass [`check`], which every GUI writer guarantees).
pub fn set(be: &ShellBackend, name: &str, value: &str) {
    debug_assert!(find(name).is_some_and(|k| check(k, value).is_ok()), "{name}={value} does not fit the schema");
    be.cfg_set(&nul(name), &nul(value));
}

pub fn int(be: &ShellBackend, name: &str) -> i32 {
    atoi(get(be, name).as_bytes())
}

pub fn boolean(be: &ShellBackend, name: &str) -> bool {
    get(be, name) == "1"
}

/// Why one line of config text was not applied.
#[derive(Debug, PartialEq, Eq)]
pub struct LineError {
    /// 1-based line number.
    pub line: usize,
    pub msg: String,
}

/// Applies config text to the store. Returns the number of keys set and the rejected lines.
pub fn load(be: &ShellBackend, text: &[u8]) -> (usize, Vec<LineError>) {
    let (mut set, mut errs, mut active, mut grants) = (0, Vec::new(), true, false);
    for (i, raw) in text.split(|&c| c == b'\n').enumerate() {
        let line = raw.strip_suffix(b"\r").unwrap_or(raw);
        let mut err = |msg: String| errs.push(LineError { line: i + 1, msg });
        if line.is_empty() || line[0] == b'#' || line == b"LOOSCFG1" {
            continue;
        }
        if line[0] == b'[' {
            active = line == b"[shell]";
            grants = line == b"[permissions]";
            continue;
        }
        if grants {
            set += usize::from(core::str::from_utf8(line).is_ok_and(|l| load_grant(be, l)));
            continue;
        }
        if !active {
            continue;
        }
        let Ok(line) = core::str::from_utf8(line) else {
            err("not UTF-8".into());
            continue;
        };
        let Some((name, value)) = line.split_once('=') else {
            err(format!("`{line}`: expected key=value"));
            continue;
        };
        let Some(key) = find(name) else {
            err(format!("unknown key `{name}`"));
            continue;
        };
        match check(key, value) {
            Ok(()) => {
                be.cfg_set(&nul(name), &nul(value));
                set += 1;
            }
            Err(why) => err(format!("{name}={value}: {why}")),
        }
    }
    (set, errs)
}

/// What programs are asked about, in the order of `perms::RES_*`.
const RESOURCES: [&str; crate::perms::RES_COUNT] = ["camera", "microphone", "files", "notifications", "location", "bluetooth"];

/// One line of `[permissions]`: `program=location:allow bluetooth:block`.
fn load_grant(be: &ShellBackend, line: &str) -> bool {
    let Some((app, list)) = line.rsplit_once('=') else { return false };
    list.split(' ').filter_map(|w| w.split_once(':')).filter(|(what, how)| {
        let ok = match *how { "allow" => true, "block" => false, _ => return false };
        RESOURCES.iter().position(|r| r == what).is_some_and(|r| be.perm_set(&nul(app), r as i32, ok))
    }).count() > 0
}

/// The answers the user gave for good.
fn save_grants(be: &ShellBackend, o: &mut String) {
    let mut names = [[0u8; 32]; crate::backend_mem::MAX_APPS];
    let n = be.perm_apps(names.as_mut_ptr().cast(), names.len() as i32).clamp(0, names.len() as i32) as usize;
    let mut head = "[permissions]\n";
    for name in &names[..n] {
        let app = &name[..name.iter().position(|&b| b == 0).unwrap_or(name.len())];
        let said: Vec<String> = RESOURCES.iter().enumerate().filter_map(|(r, what)| match be.perm_state_get(name, r as i32) {
            crate::perms::PERM_ALLOW => Some(format!("{what}:allow")),
            crate::perms::PERM_DENY => Some(format!("{what}:block")),
            _ => None,
        }).collect();
        // A name that would read as something else is asked about again.
        let Ok(app) = core::str::from_utf8(app) else { continue };
        if !said.is_empty() && !app.starts_with(['[', '#']) && !app.contains(char::is_control) {
            o.push_str(core::mem::take(&mut head));
            o.push_str(&format!("{app}={}\n", said.join(" ")));
        }
    }
}

/// Every concrete key name (placeholders expanded), in schema order.
pub fn names() -> Vec<String> {
    let mut out = Vec::new();
    for key in KEYS {
        if key.name == "ui.c.<token>" {
            for t in crate::theme::TOKEN_NAMES.iter() {
                out.push(format!("ui.c.{}", core::str::from_utf8(&t[..t.len() - 1]).unwrap_or("")));
            }
        } else if key.name == "keys.<action>" {
            out.extend(crate::shortcuts::ACTIONS.iter().map(|a| format!("keys.{}", a.id)));
        } else {
            out.push(key.name.into());
        }
    }
    out
}

/// The `[shell]` text to persist: every saved key whose value differs from its default, one per line, schema order.
pub fn save_text(be: &ShellBackend) -> Vec<u8> {
    let mut o = String::from("[shell]\n# LoOS shell settings that differ from the defaults. Every key: docs/shell-config.md\n");
    for name in names() {
        let key = find(&name).expect("names() only yields schema keys");
        let v = get(be, &name);
        if key.saved && v != key.default {
            o.push_str(&name);
            o.push('=');
            o.push_str(&v);
            o.push('\n');
        }
    }
    save_grants(be, &mut o);
    o.into_bytes()
}

fn type_text(k: &Key) -> String {
    match k.kind {
        Kind::Bool => "bool (0/1)".into(),
        Kind::Int(lo, hi) => format!("int {lo}..{hi}"),
        Kind::Auto(lo, hi) => format!("0 or int {lo}..{hi}"),
        Kind::Choice(w) => w.iter().map(|s| if s.is_empty() { "(empty)" } else { s }).collect::<Vec<_>>().join(" \\| "),
        Kind::Color => "`#RRGGBB` or empty".into(),
        Kind::Chord => "shortcut, `none` or empty".into(),
        Kind::Text(n) => format!("text ≤{n} bytes"),
    }
}

/// `docs/shell-config.md`.
pub fn markdown() -> String {
    let mut o = String::from(include_str!("config_doc_head.md"));
    o.push_str("| Key | Type | Default | GUI | Meaning |\n|---|---|---|---|---|\n");
    for k in KEYS {
        let def = if k.default.is_empty() { "(empty)" } else { k.default };
        let gui = if k.gui.is_empty() { "config only" } else { k.gui };
        let saved = if k.saved { "" } else { " Not written back by the shell." };
        o.push_str(&format!("| `{}` | {} | `{}` | {} | {}{} |\n", k.name, type_text(k), def, gui, k.doc, saved));
    }
    let toks: Vec<&str> = crate::theme::TOKEN_NAMES.iter().map(|t| core::str::from_utf8(&t[..t.len() - 1]).unwrap_or("")).collect();
    o.push_str(&format!("\n`<token>` is one of: {}.\n", toks.join(", ")));
    o.push_str("\nChips (`ui.bar.*`) and tiles (`ui.dash.tiles`, `ui.desktop.widgets`):\n\n| Id | Applet | Chip | Tile |\n|---|---|---|---|\n");
    for a in crate::applets::ALL {
        o.push_str(&format!("| `{}` | {} | {} | {} |\n", a.id, a.name, if a.zone.is_some() { "yes" } else { "" }, if a.units > 0 { "yes" } else { "" }));
    }
    o.push_str("\n`<action>` and its built-in shortcut:\n\n| Action | Default | Does |\n|---|---|---|\n");
    for a in crate::shortcuts::ACTIONS.iter() {
        o.push_str(&format!("| `{}` | {} | {} |\n", a.id, a.default, a.label));
    }
    for (k, d) in crate::shortcuts::FIXED {
        o.push_str(&format!("| (fixed) | {k} | {d} |\n"));
    }
    o
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend_mem::MemBackend;

    #[test]
    fn schema_is_consistent() {
        let mut seen = std::collections::BTreeSet::new();
        for k in KEYS {
            assert!(seen.insert(k.name), "duplicate key {}", k.name);
            assert!(k.name.len() < 40, "{} does not fit the store", k.name);
            assert!(check(k, k.default).is_ok(), "default of {} is invalid", k.name);
        }
        let bases: Vec<&[u8]> = crate::theme::BASE_NAMES.iter().map(|b| &b[..b.len() - 1]).collect();
        assert_eq!(bases, BASES.iter().map(|s| s.as_bytes()).collect::<Vec<_>>());
        let looks: Vec<&str> = crate::look::LOOKS.iter().map(|l| l.id).collect();
        assert_eq!(looks, LOOK_IDS[1..]);
    }

    #[test]
    fn load_validates_each_line_and_reports() {
        let mut m = MemBackend::new();
        let be = m.vtable();
        let text = b"LOOSCFG1\n# a comment\nhostname=box\nui.radius=12\nui.radius=99\nui.bogus=1\nwm.tiling=yes\n[accounts]\nui.base=nord\n[shell]\nui.base=nord\nui.c.surface=#102030\nui.c.nope=#102030\nui.scale=50\n";
        let (set, errs) = load(&be, text);
        assert_eq!(set, 4);
        assert_eq!(errs.iter().map(|e| e.line).collect::<Vec<_>>(), [5, 6, 7, 13, 14]);
        assert!(errs[0].msg.contains("-1..24"), "{:?}", errs[0]);
        assert_eq!(int(&be, "ui.radius"), 12, "the invalid later line did not overwrite the valid one");
        assert_eq!(get(&be, "ui.base"), "nord");
        assert_eq!(get(&be, "ui.c.surface"), "#102030");
        assert_eq!(get(&be, "hostname"), "box");
        assert_eq!(int(&be, "ui.scale"), 0, "absent keys read their default");
        drop(m);
    }

    #[test]
    fn driver_test_signing_key_is_session_only() {
        let mut be = MemBackend::new();
        let mut view = be.vtable();
        config_set_for_test(&mut view, "drivers.allow_unsigned", "1");
        assert_eq!(get(&view, "drivers.allow_unsigned"), "1");
        let saved = save_text(&view);
        let text = core::str::from_utf8(&saved).unwrap();
        assert!(!text.contains("drivers.allow_unsigned"), "unsigned-driver switch must not persist across restart");
        config_set_for_test(&mut view, "drivers.allow_unsigned", "0");
        assert_eq!(get(&view, "drivers.allow_unsigned"), "0");
    }

    fn config_set_for_test(be: &mut crate::backend::ShellBackend, key: &str, value: &str) {
        be.cfg_set(&nul(key), &nul(value));
    }

    #[test]
    fn save_text_has_only_changed_saved_keys_and_round_trips() {
        let mut m = MemBackend::new();
        let be = m.vtable();
        load(&be, b"hostname=box\nui.base=nord\nwm.gap=6\nwm.tiling=1\nui.c.accent=#ff8800\n");
        let text = save_text(&be);
        let s = core::str::from_utf8(&text).unwrap();
        assert!(s.starts_with("[shell]\n"));
        let lines: Vec<&str> = s.lines().filter(|l| !l.starts_with('#') && !l.starts_with('[')).collect();
        assert_eq!(lines, ["ui.base=nord", "ui.c.accent=#ff8800", "wm.tiling=1"], "defaults (wm.gap) and machine keys are not saved");
        let mut m2 = MemBackend::new();
        let be2 = m2.vtable();
        let (_, errs) = load(&be2, &text);
        assert!(errs.is_empty(), "{errs:?}");
        assert_eq!(save_text(&be2), text);
        drop((m, m2));
    }

    #[test]
    fn docs_match_schema() {
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../docs/shell-config.md");
        let want = markdown();
        if std::env::var_os("LOOS_BLESS").is_some() {
            std::fs::write(path, &want).unwrap();
        }
        let have = std::fs::read_to_string(path).unwrap_or_default();
        assert!(have == want, "docs/shell-config.md is out of date: run `LOOS_BLESS=1 cargo +1.97.1 test -p loos-shell docs_match_schema`");
    }
}
