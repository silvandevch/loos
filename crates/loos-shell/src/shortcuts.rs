//! Keyboard shortcut registry: every shell shortcut is a named action with a default chord, rebindable with the
//! config key `keys.<action>` ("Ctrl+Alt+T", "Super+Left", "none" to turn it off, empty for the default).
//! The desktop looks keys up here and runs the action; the Behavior page lists the live bindings.
//! A bare `Super` binding acts when Super is released on its own. The switcher bindings must hold Alt or Super
//! (it switches when that modifier is released); others fall back to the default.

use crate::backend::ShellBackend;
use crate::compositor::{
    KEY_BACKSPACE, KEY_DELETE, KEY_DOWN, KEY_END, KEY_ENTER, KEY_ESC, KEY_F1, KEY_HOME, KEY_LEFT, KEY_PGDN, KEY_PGUP,
    KEY_RIGHT, KEY_SPACE, KEY_SUPER, KEY_TAB, KEY_UP, MOD_ALT, MOD_CTRL, MOD_SHIFT, MOD_SUPER,
};
use alloc::string::String;

/// A shell action that can have a shortcut.
pub struct Action {
    /// Config name: `keys.<id>`.
    pub id: &'static str,
    /// What it does, for the Behavior page and docs.
    pub label: &'static str,
    /// Built-in chord.
    pub default: &'static str,
}

pub const START: usize = 0;
pub const PALETTE: usize = 1;
pub const SWITCH: usize = 2;
pub const SWITCH_BACK: usize = 3;
pub const CLOSE: usize = 4;
pub const WINDOW_MENU: usize = 5;
pub const SNAP_LEFT: usize = 6;
pub const SNAP_RIGHT: usize = 7;
pub const MAXIMIZE: usize = 8;
pub const MINIMIZE: usize = 9;
pub const MONITOR_LEFT: usize = 10;
pub const MONITOR_RIGHT: usize = 11;
pub const TILE: usize = 12;
pub const ON_TOP: usize = 13;
pub const SHOW_DESKTOP: usize = 14;
pub const VOLUME_UP: usize = 15;
pub const VOLUME_DOWN: usize = 16;
pub const MUTE: usize = 17;
pub const CLIP_HISTORY: usize = 18;
pub const OPEN_FILES: usize = 19;
pub const OPEN_SETTINGS: usize = 20;
pub const OPEN_TASKS: usize = 21;
pub const RUN: usize = 22;
pub const MINIMIZE_ALL: usize = 23;
pub const RESTORE_ALL: usize = 24;
pub const MINIMIZE_OTHERS: usize = 25;
pub const DESKTOP_PREV: usize = 26;
pub const DESKTOP_NEXT: usize = 27;
pub const SCREENSHOT: usize = 28;
pub const QUICK_SETTINGS: usize = 29;
pub const TALL: usize = 30;
pub const DND: usize = 31;
pub const CENTER: usize = 32;
pub const OPEN_TERMINAL: usize = 33;
pub const OPEN_NOTEPAD: usize = 34;
pub const BRIGHTNESS_UP: usize = 35;
pub const BRIGHTNESS_DOWN: usize = 36;
pub const KEY_SHEET: usize = 37;
pub const MEDIA: usize = 38;
pub const THIRD_LEFT: usize = 39;
pub const THIRD_CENTER: usize = 40;
pub const THIRD_RIGHT: usize = 41;
pub const TWO_THIRDS_LEFT: usize = 42;
pub const TWO_THIRDS_RIGHT: usize = 43;
pub const HALF_TOP: usize = 44;
pub const HALF_BOTTOM: usize = 45;
pub const RESTORE: usize = 46;
pub const NUDGE_LEFT: usize = 47;
pub const NUDGE_RIGHT: usize = 48;
pub const NUDGE_UP: usize = 49;
pub const NUDGE_DOWN: usize = 50;
pub const GROW: usize = 51;
pub const SHRINK: usize = 52;
pub const WIDE: usize = 53;
pub const CASCADE: usize = 54;
pub const FOCUS_LEFT: usize = 55;
pub const FOCUS_RIGHT: usize = 56;
pub const FOCUS_UP: usize = 57;
pub const FOCUS_DOWN: usize = 58;
pub const NEXT_WINDOW: usize = 59;
pub const PREV_WINDOW: usize = 60;
pub const SEND_PREV: usize = 61;
pub const SEND_NEXT: usize = 62;
pub const FIRST_DESKTOP: usize = 63;
pub const LAST_DESKTOP: usize = 64;
pub const MASTER_NARROWER: usize = 65;
pub const MASTER_WIDER: usize = 66;
pub const NIGHT: usize = 67;
pub const MOTION: usize = 68;
pub const FOCUS_MODE: usize = 69;
pub const AIRPLANE: usize = 70;
pub const ICONS: usize = 71;
pub const THEME: usize = 72;
pub const OPEN_BROWSER: usize = 73;
pub const OPEN_STORE: usize = 74;
pub const OPEN_CALC: usize = 75;
pub const CLEAR_NOTES: usize = 76;
pub const CLOCK: usize = 77;

pub const ACTIONS: [Action; 78] = [
    Action { id: "start", label: "Open or close Start", default: "Super" },
    Action { id: "palette", label: "Search apps, files and settings", default: "Ctrl+Space" },
    Action { id: "switch", label: "Switch windows, most recent first", default: "Alt+Tab" },
    Action { id: "switch_back", label: "Switch windows, backwards", default: "Alt+Shift+Tab" },
    Action { id: "close", label: "Close the window", default: "Alt+F4" },
    Action { id: "window_menu", label: "Window menu", default: "Alt+Space" },
    Action { id: "snap_left", label: "Snap left", default: "Super+Left" },
    Action { id: "snap_right", label: "Snap right", default: "Super+Right" },
    Action { id: "maximize", label: "Maximize; on a half: top quarter", default: "Super+Up" },
    Action { id: "minimize", label: "Restore or minimize; on a half: bottom quarter", default: "Super+Down" },
    Action { id: "monitor_left", label: "Move the window to the monitor on the left", default: "Super+Shift+Left" },
    Action { id: "monitor_right", label: "Move the window to the monitor on the right", default: "Super+Shift+Right" },
    Action { id: "tile", label: "Tile windows on or off", default: "Super+T" },
    Action { id: "on_top", label: "Keep the window on top (again to release)", default: "Ctrl+Super+T" },
    Action { id: "show_desktop", label: "Show the desktop (again to bring the windows back)", default: "Super+D" },
    Action { id: "volume_up", label: "Volume up", default: "Ctrl+Super+Up" },
    Action { id: "volume_down", label: "Volume down", default: "Ctrl+Super+Down" },
    Action { id: "mute", label: "Mute or unmute", default: "Ctrl+Super+M" },
    Action { id: "clipboard", label: "Clipboard history: paste something copied earlier", default: "Super+V" },
    Action { id: "files", label: "Open Files", default: "Super+E" },
    Action { id: "settings", label: "Open Settings", default: "Super+I" },
    Action { id: "task_manager", label: "Open Task Manager", default: "Ctrl+Shift+Esc" },
    Action { id: "run", label: "Run: Start with the search ready", default: "Super+R" },
    Action { id: "minimize_all", label: "Minimize all windows", default: "Super+M" },
    Action { id: "restore_all", label: "Restore minimized windows", default: "Super+Shift+M" },
    Action { id: "minimize_others", label: "Minimize all but the active window (again to bring them back)", default: "Super+Home" },
    Action { id: "desktop_prev", label: "Previous virtual desktop", default: "Ctrl+Super+Left" },
    Action { id: "desktop_next", label: "Next virtual desktop", default: "Ctrl+Super+Right" },
    Action { id: "screenshot", label: "Screenshot to Pictures/Screenshots", default: "Super+Shift+S" },
    Action { id: "quick_settings", label: "Quick Settings", default: "Super+A" },
    Action { id: "tall", label: "Stretch the window to the full screen height", default: "Super+Shift+Up" },
    Action { id: "dnd", label: "Do not disturb on or off", default: "Ctrl+Super+N" },
    Action { id: "center", label: "Center the window on its screen", default: "Super+C" },
    Action { id: "terminal", label: "Open LoCmd", default: "Ctrl+Alt+T" },
    Action { id: "notepad", label: "Open Notepad", default: "Ctrl+Alt+N" },
    Action { id: "brightness_up", label: "Brightness up", default: "Ctrl+Super+PgUp" },
    Action { id: "brightness_down", label: "Brightness down", default: "Ctrl+Super+PgDn" },
    Action { id: "key_sheet", label: "Show all keyboard shortcuts", default: "Super+/" },
    Action { id: "media", label: "What is playing: the media controls", default: "Ctrl+Super+P" },
    Action { id: "third_left", label: "Snap to the left third", default: "Super+Alt+Left" },
    Action { id: "third_center", label: "Snap to the middle third", default: "Super+Alt+Down" },
    Action { id: "third_right", label: "Snap to the right third", default: "Super+Alt+Right" },
    Action { id: "two_thirds_left", label: "Snap to the left two thirds", default: "Super+Alt+Shift+Left" },
    Action { id: "two_thirds_right", label: "Snap to the right two thirds", default: "Super+Alt+Shift+Right" },
    Action { id: "half_top", label: "Snap to the top half", default: "Super+Alt+Up" },
    Action { id: "half_bottom", label: "Snap to the bottom half", default: "Super+Alt+Shift+Down" },
    Action { id: "restore", label: "Undo a snap or maximize", default: "Super+Shift+R" },
    Action { id: "nudge_left", label: "Move the window left", default: "Ctrl+Alt+Left" },
    Action { id: "nudge_right", label: "Move the window right", default: "Ctrl+Alt+Right" },
    Action { id: "nudge_up", label: "Move the window up", default: "Ctrl+Alt+Up" },
    Action { id: "nudge_down", label: "Move the window down", default: "Ctrl+Alt+Down" },
    Action { id: "grow", label: "Make the window bigger", default: "Super+=" },
    Action { id: "shrink", label: "Make the window smaller", default: "Super+-" },
    Action { id: "wide", label: "Stretch the window to the full screen width", default: "Super+W" },
    Action { id: "cascade", label: "Cascade the windows", default: "Super+Shift+C" },
    Action { id: "focus_left", label: "Focus the window on the left", default: "Ctrl+Super+Alt+Left" },
    Action { id: "focus_right", label: "Focus the window on the right", default: "Ctrl+Super+Alt+Right" },
    Action { id: "focus_up", label: "Focus the window above", default: "Ctrl+Super+Alt+Up" },
    Action { id: "focus_down", label: "Focus the window below", default: "Ctrl+Super+Alt+Down" },
    Action { id: "next_window", label: "Focus the next window", default: "Super+]" },
    Action { id: "prev_window", label: "Focus the previous window", default: "Super+[" },
    Action { id: "send_prev", label: "Send the window to the previous desktop and go there", default: "Ctrl+Super+Shift+Left" },
    Action { id: "send_next", label: "Send the window to the next desktop and go there", default: "Ctrl+Super+Shift+Right" },
    Action { id: "first_desktop", label: "First virtual desktop", default: "Ctrl+Super+Home" },
    Action { id: "last_desktop", label: "Last virtual desktop", default: "Ctrl+Super+End" },
    Action { id: "master_narrower", label: "Tiling: narrower main window", default: "Ctrl+Super+," },
    Action { id: "master_wider", label: "Tiling: wider main window", default: "Ctrl+Super+." },
    Action { id: "night", label: "Night light on or off", default: "Ctrl+Super+L" },
    Action { id: "motion", label: "Reduce motion on or off", default: "Ctrl+Super+R" },
    Action { id: "focus_mode", label: "Focus follows the mouse, or click to focus", default: "Ctrl+Super+F" },
    Action { id: "airplane", label: "Network off or on", default: "Ctrl+Super+A" },
    Action { id: "icons", label: "Show or hide the desktop icons", default: "Super+Alt+I" },
    Action { id: "theme", label: "Dark or light theme", default: "Super+Alt+L" },
    Action { id: "browser", label: "Open the Browser", default: "Super+B" },
    Action { id: "store", label: "Open the Store", default: "Super+S" },
    Action { id: "calculator", label: "Open Calculator", default: "Super+K" },
    Action { id: "clear_notifications", label: "Clear all notifications", default: "Super+Shift+N" },
    Action { id: "clock", label: "Show the time and date", default: "Super+Alt+T" },
];

/// Fixed shortcuts (not rebindable), for the Behavior page.
pub const FIXED: [(&str, &str); 19] = [
    ("Super+1 .. 8", "Go to desktop 1 .. 8"),
    ("Super+Shift+1 .. 8", "Send the window to desktop 1 .. 8"),
    ("Super+N", "Notifications"),
    ("Volume keys, Mute", "Volume up / down, mute"),
    ("Brightness keys", "Brightness up / down"),
    ("Play/Pause, Next, Previous, Stop", "Control what is playing"),
    ("Print Screen", "Screenshot"),
    ("Search key", "Search apps, files and settings"),
    ("My Computer, Calculator, Home keys", "Open Files, Calculator, Browser"),
    ("Power, Sleep keys", "Restart or Shut down"),
    ("Ctrl+Alt+Delete", "Task Manager"),
    ("Caps Lock, Num Lock", "Show whether they are on"),
    ("Menu key, Shift+F10", "The item menu in Files"),
    ("Ctrl+D, Alt+N, Alt+Home", "Files: duplicate, new text file, home folder"),
    ("Ctrl+/, Ctrl+T, Ctrl+B", "Notepad: comment lines, trim trailing spaces, jump to the matching bracket"),
    ("Ctrl+H, Ctrl+Enter", "Notepad: replace all (old => new), open a line below (Shift: above)"),
    ("F6, F7, F8, F10", "Notepad: line numbers, Title Case, remove duplicate lines, reverse lines"),
    ("Ctrl+G, Ctrl+H", "Calculator: thousands separators, hex / binary / octal"),
    ("Ctrl+L, R, P, Q, Up/Down", "Calculator: memory clear, recall, add, subtract; step through history"),
];

/// The window-manager command behind action `a`, for the actions that are one ([`crate::wm::Cmd`]).
pub fn window_command(a: usize) -> Option<crate::wm::Cmd> {
    use crate::wm::{snap, Cmd};
    Some(match a {
        SNAP_LEFT => Cmd::SnapLeft,
        SNAP_RIGHT => Cmd::SnapRight,
        MAXIMIZE => Cmd::Up,
        MINIMIZE => Cmd::Down,
        MONITOR_LEFT => Cmd::MonitorLeft,
        MONITOR_RIGHT => Cmd::MonitorRight,
        TILE => Cmd::Tile,
        ON_TOP => Cmd::OnTop,
        THIRD_LEFT => Cmd::Snap(snap::THIRD_L),
        THIRD_CENTER => Cmd::Snap(snap::THIRD_C),
        THIRD_RIGHT => Cmd::Snap(snap::THIRD_R),
        TWO_THIRDS_LEFT => Cmd::Snap(snap::TWO_THIRDS_L),
        TWO_THIRDS_RIGHT => Cmd::Snap(snap::TWO_THIRDS_R),
        HALF_TOP => Cmd::Snap(snap::TOP),
        HALF_BOTTOM => Cmd::Snap(snap::BOTTOM),
        RESTORE => Cmd::Restore,
        NUDGE_LEFT => Cmd::Nudge(-1, 0),
        NUDGE_RIGHT => Cmd::Nudge(1, 0),
        NUDGE_UP => Cmd::Nudge(0, -1),
        NUDGE_DOWN => Cmd::Nudge(0, 1),
        GROW => Cmd::Grow(10),
        SHRINK => Cmd::Grow(-10),
        WIDE => Cmd::Wide,
        CASCADE => Cmd::Cascade,
        FOCUS_LEFT => Cmd::Focus(0),
        FOCUS_RIGHT => Cmd::Focus(1),
        FOCUS_UP => Cmd::Focus(2),
        FOCUS_DOWN => Cmd::Focus(3),
        NEXT_WINDOW => Cmd::Cycle(1),
        PREV_WINDOW => Cmd::Cycle(-1),
        SEND_PREV => Cmd::SendFollow(-1),
        SEND_NEXT => Cmd::SendFollow(1),
        MASTER_NARROWER => Cmd::Master(-5),
        MASTER_WIDER => Cmd::Master(5),
        _ => return None,
    })
}

/// A key with its modifiers (`MOD_*` among Shift, Ctrl, Alt, Super). A bare `Super` is `KEY_SUPER` with no mods.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Chord {
    pub key: u32,
    pub mods: u32,
}

const MODS: u32 = MOD_SHIFT | MOD_CTRL | MOD_ALT | MOD_SUPER;

const NAMED: [(&str, u32); 16] = [
    ("Left", KEY_LEFT),
    ("Right", KEY_RIGHT),
    ("Up", KEY_UP),
    ("Down", KEY_DOWN),
    ("Home", KEY_HOME),
    ("End", KEY_END),
    ("PgUp", KEY_PGUP),
    ("PgDn", KEY_PGDN),
    ("Tab", KEY_TAB),
    ("Space", KEY_SPACE),
    ("Esc", KEY_ESC),
    ("Enter", KEY_ENTER),
    ("Backspace", KEY_BACKSPACE),
    ("Delete", KEY_DELETE),
    ("Super", KEY_SUPER),
    ("Escape", KEY_ESC),
];

/// Parses "Ctrl+Alt+T" (any case, modifiers in any order). `None` when it is not a chord.
pub fn parse(s: &str) -> Option<Chord> {
    let parts: alloc::vec::Vec<&str> = s.split('+').map(str::trim).collect();
    let (last, mods_s) = parts.split_last()?;
    let mut mods = 0;
    for m in mods_s {
        mods |= match m.to_ascii_lowercase().as_str() {
            "ctrl" | "control" => MOD_CTRL,
            "alt" => MOD_ALT,
            "shift" => MOD_SHIFT,
            "super" | "win" | "meta" => MOD_SUPER,
            _ => return None,
        };
    }
    let key = if let Some(&(_, k)) = NAMED.iter().find(|(n, _)| n.eq_ignore_ascii_case(last)) {
        k
    } else if last.len() > 1 && (last.starts_with('F') || last.starts_with('f')) {
        let n: u32 = last[1..].parse().ok()?;
        if !(1..=12).contains(&n) {
            return None;
        }
        KEY_F1 + n - 1
    } else if last.len() == 1 && last.as_bytes()[0].is_ascii_graphic() {
        last.as_bytes()[0].to_ascii_lowercase() as u32
    } else {
        return None;
    };
    if key == KEY_SUPER && mods != 0 {
        return None; // Super is a modifier everywhere else
    }
    if mods == 0 && key != KEY_SUPER && !(KEY_F1..KEY_F1 + 12).contains(&key) {
        return None; // a plain key is typing, not a shortcut
    }
    Some(Chord { key, mods })
}

/// "Ctrl+Alt+T" for a chord, modifiers in a fixed order.
pub fn format(c: Chord) -> String {
    let mut s = String::new();
    for (bit, name) in [(MOD_CTRL, "Ctrl+"), (MOD_ALT, "Alt+"), (MOD_SHIFT, "Shift+"), (MOD_SUPER, "Super+")] {
        if c.mods & bit != 0 {
            s.push_str(name);
        }
    }
    match NAMED.iter().find(|&&(_, k)| k == c.key) {
        Some((n, _)) => s.push_str(n),
        None if (KEY_F1..KEY_F1 + 12).contains(&c.key) => s.push_str(&alloc::format!("F{}", c.key - KEY_F1 + 1)),
        None => s.push((c.key as u8).to_ascii_uppercase() as char),
    }
    s
}

/// The chord bound to action `i`: `keys.<id>` when set and valid, else the default; `None` when turned off.
pub fn binding(be: &ShellBackend, i: usize) -> Option<Chord> {
    let a = &ACTIONS[i];
    let v = crate::config::get(be, &alloc::format!("keys.{}", a.id));
    let c = match v.as_str() {
        "" => parse(a.default),
        "none" => None,
        v => parse(v).or_else(|| parse(a.default)),
    }?;
    // the switcher switches when its modifier is released: only Alt and Super report that
    if (i == SWITCH || i == SWITCH_BACK) && c.mods & (MOD_ALT | MOD_SUPER) == 0 {
        return parse(a.default);
    }
    Some(c)
}

/// The action a key press runs (first match in registry order), if any.
pub fn lookup(be: &ShellBackend, key: u32, mods: u32) -> Option<usize> {
    let key = if (b'A' as u32..=b'Z' as u32).contains(&key) { key + 32 } else { key };
    let want = Chord { key, mods: mods & MODS };
    (0..ACTIONS.len()).find(|&i| i != START && binding(be, i) == Some(want))
        .or_else(|| (binding(be, START) == Some(want) && want.key != KEY_SUPER).then_some(START))
}

/// Actions whose chord another (earlier) action already uses: they never run.
pub fn conflicts(be: &ShellBackend) -> alloc::vec::Vec<usize> {
    let b: alloc::vec::Vec<Option<Chord>> = (0..ACTIONS.len()).map(|i| binding(be, i)).collect();
    (0..b.len()).filter(|&i| b[i].is_some() && b[..i].contains(&b[i])).collect()
}

/// For the config schema: a chord, "none" or empty.
pub fn check(v: &str) -> bool {
    v.is_empty() || v == "none" || parse(v).is_some()
}

#[cfg(test)]
mod tests {

    #[test]
    fn action_constants_name_their_entries() {
        for (i, id) in [
            (START, "start"), (CLOSE, "close"), (VOLUME_UP, "volume_up"), (MUTE, "mute"), (SCREENSHOT, "screenshot"),
            (DND, "dnd"), (CENTER, "center"), (OPEN_TERMINAL, "terminal"), (OPEN_NOTEPAD, "notepad"),
            (BRIGHTNESS_UP, "brightness_up"), (BRIGHTNESS_DOWN, "brightness_down"), (KEY_SHEET, "key_sheet"), (MEDIA, "media"),
        ] {
            assert_eq!(ACTIONS[i].id, id);
        }
    }

    use super::*;

    #[test]
    fn every_default_is_free_and_new_actions_are_wired() {
        let mut seen: alloc::vec::Vec<Chord> = alloc::vec::Vec::new();
        for a in ACTIONS.iter() {
            let c = parse(a.default).unwrap_or_else(|| panic!("{}", a.default));
            assert!(!seen.contains(&c), "{} reuses {}", a.id, a.default);
            seen.push(c);
        }
        for (i, id) in [(THIRD_LEFT, "third_left"), (CLOCK, "clock"), (CLEAR_NOTES, "clear_notifications"), (NIGHT, "night"), (MASTER_WIDER, "master_wider")] {
            assert_eq!(ACTIONS[i].id, id);
        }
        // the window actions are exactly the ones window_command knows
        let wins = (0..ACTIONS.len()).filter(|&i| window_command(i).is_some()).count();
        assert_eq!(wins, 34, "8 old + 26 new window actions");
    }

    #[test]
    fn chords_parse_and_format_round_trip() {
        for s in ["Super", "Ctrl+Space", "Alt+Shift+Tab", "Ctrl+Super+T", "Super+Shift+Left", "Alt+F4", "Ctrl+Alt+Delete"] {
            let c = parse(s).unwrap_or_else(|| panic!("{s}"));
            assert_eq!(format(c), s.replace("Super+Shift", "Shift+Super"));
        }
        assert_eq!(parse("ctrl + alt + t"), Some(Chord { key: b't' as u32, mods: MOD_CTRL | MOD_ALT }));
        for bad in ["", "T", "Hyper+T", "Ctrl+", "Ctrl+F13", "Ctrl+Super"] {
            assert!(parse(bad).is_none(), "{bad}");
        }
        assert!(ACTIONS.iter().all(|a| parse(a.default).is_some()), "every default parses");
    }

    mod desktop {
        use super::super::*;
        use crate::compositor::{KEY_ALT, WF_TOPMOST};
        use crate::desktop::tests::desk;

        #[test]
        fn rebinding_moves_a_shortcut_and_none_turns_it_off() {
            let _g = crate::test_lock();
            let (mut d, _b) = desk(1280, 720);
            let f = d.comp.focus;
            d.apply_config(b"keys.on_top=Ctrl+Alt+P\nkeys.tile=none\nkeys.close=Ctrl+Q\nkeys.window_menu=Ctrl+Q\n");
            d.key(b't' as u32, 0, MOD_CTRL | MOD_SUPER, true);
            assert!(d.comp.get(f).unwrap().flags & WF_TOPMOST == 0, "the old chord does nothing now");
            d.key(b'p' as u32, 0, MOD_CTRL | MOD_ALT, true);
            assert!(d.comp.get(f).unwrap().flags & WF_TOPMOST != 0, "the new one does");
            let tiling = d.wm.tiling;
            d.key(b't' as u32, 0, MOD_SUPER, true);
            assert_eq!(d.wm.tiling, tiling, "turned off");
            assert_eq!(conflicts(&d.be), [WINDOW_MENU], "Ctrl+Q is close's: the window menu never gets it");
            assert_eq!(binding(&d.be, TILE), None);
            // a bad value is refused at load time and the default stays
            d.apply_config(b"keys.maximize=Hyper+Up\n");
            assert_eq!(binding(&d.be, MAXIMIZE).map(format).as_deref(), Some("Super+Up"));
        }

        #[test]
        fn new_window_and_desktop_shortcuts_act() {
            let _g = crate::test_lock();
            let (mut d, _b) = desk(1280, 720);
            let f = d.comp.focus;
            let ctrl_super = MOD_CTRL | MOD_SUPER;
            // thirds and halves
            d.key(KEY_LEFT, 0, MOD_SUPER | MOD_ALT, true);
            assert_eq!(d.comp.get(f).unwrap().rect, crate::wm::snap_rect(&d.wm, 0, crate::wm::snap::THIRD_L));
            d.key(KEY_UP, 0, MOD_SUPER | MOD_ALT, true);
            assert_eq!(d.comp.get(f).unwrap().rect, crate::wm::snap_rect(&d.wm, 0, crate::wm::snap::TOP));
            d.key(b'r' as u32, 0, MOD_SUPER | MOD_SHIFT, true);
            assert!(d.comp.get(f).unwrap().flags & crate::compositor::WF_SNAPPED == 0, "Super+Shift+R restores");
            // night light, reduce motion: toggled, saved and shown
            d.key(b'l' as u32, 0, ctrl_super, true);
            assert_eq!(crate::config::int(&d.be, "ui.night"), 60);
            assert_eq!(&d.pops.osd_text[..14], b"Night light on");
            d.key(b'l' as u32, 0, ctrl_super, true);
            assert_eq!(crate::config::int(&d.be, "ui.night"), 0);
            d.key(b'r' as u32, 0, ctrl_super, true);
            assert!(crate::config::boolean(&d.be, "ui.reduce_motion"));
            // theme
            let before = crate::config::get(&d.be, "ui.base");
            d.key(b'l' as u32, 0, MOD_SUPER | MOD_ALT, true);
            assert_eq!(crate::config::get(&d.be, "ui.base"), if before == "light" { "dark" } else { "light" });
            // desktop icons
            let icons = d.icons.show;
            d.key(b'i' as u32, 0, MOD_SUPER | MOD_ALT, true);
            assert_eq!(d.icons.show, !icons);
            // clock with its weekday
            crate::taskbar::set_date(&mut d.taskbar, 14, 12, 2026);
            crate::taskbar::set_time(&mut d.taskbar, 9, 41);
            d.key(b't' as u32, 0, MOD_SUPER | MOD_ALT, true);
            assert!(d.pops.osd_text.starts_with(b"Mon 14 Dec 2026  09:41"));
            // notifications
            crate::notify::system(&mut d.notify, b"Hello", b"World");
            assert!(crate::notify::count(&d.notify) > 0);
            d.key(b'n' as u32, 0, MOD_SUPER | MOD_SHIFT, true);
            assert_eq!(crate::notify::count(&d.notify), 0);
            // main window width is saved
            let m = d.wm.master_pct;
            d.key(b'.' as u32, 0, ctrl_super, true);
            assert_eq!(d.wm.master_pct, m + 5);
            assert_eq!(crate::config::int(&d.be, "wm.master"), m + 5);
            // desktops
            d.key(KEY_END, 0, ctrl_super, true);
            assert_eq!(d.comp.cur_desktop, d.wm.ndesktops - 1);
            d.key(KEY_HOME, 0, ctrl_super, true);
            assert_eq!(d.comp.cur_desktop, 0);
        }

        #[test]
        fn a_switcher_bound_to_super_switches_when_super_is_released() {
            let _g = crate::test_lock();
            let (mut d, _b) = desk(1280, 720);
            d.apply_config(b"keys.switch=Super+Tab\nkeys.switch_back=Ctrl+Tab\n");
            assert_eq!(binding(&d.be, SWITCH_BACK).map(format).as_deref(), Some("Alt+Shift+Tab"), "no Alt or Super: default");
            let before = d.comp.focus;
            d.key(KEY_SUPER, 0, MOD_SUPER, true);
            d.key(KEY_TAB, 0, MOD_SUPER, true);
            assert!(d.taskbar.sw.open);
            d.key(KEY_ALT, 0, MOD_SUPER | MOD_ALT, false); // Alt is not what holds it
            assert!(d.taskbar.sw.open);
            d.key(KEY_SUPER, 0, 0, false);
            assert!(!d.taskbar.sw.open);
            assert_ne!(d.comp.focus, before);
            assert!(!d.launcher.open, "Super with Tab in between is no lone Super: Start stays shut");
            // lone Super still opens and closes Start
            d.key(KEY_SUPER, 0, MOD_SUPER, true);
            d.key(KEY_SUPER, 0, 0, false);
            assert!(d.launcher.open);
            d.key(KEY_SUPER, 0, MOD_SUPER, true);
            d.key(KEY_SUPER, 0, 0, false);
            assert!(!d.launcher.open);
        }

        #[test]
        fn warning_and_success_are_theme_tokens() {
            let _g = crate::test_lock();
            let (mut d, _b) = desk(1280, 720);
            d.apply_config(b"ui.c.warning=#123456\nui.c.success=#654321\n");
            assert_eq!(d.comp.theme.warning, 0xFF12_3456);
            assert_eq!(d.comp.theme.success, 0xFF65_4321);
            d.apply_config(b"ui.c.warning=\nui.c.success=\nui.base=paper\n");
            let t = d.comp.theme;
            assert!(crate::theme::contrast_x100(t.warning, t.surface) >= 300, "readable on a light surface");
        }
    }
}
