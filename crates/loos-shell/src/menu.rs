//! The shell's context menu: one at a time, drawn above everything by the taskbar overlay, used for the desktop,
//! window title bars, taskbar buttons and Files entries. Mouse (hover, click, click outside closes) and keyboard
//! (Up/Down, Home/End, Enter, Esc). Who opened it (`kind`, `target`) decides what a picked `code` does.

use crate::compositor::{Compositor, KEY_DOWN, KEY_END, KEY_ENTER, KEY_ESC, KEY_HOME, KEY_SPACE, KEY_UP};
use crate::draw::Rect;
use crate::ffi::{self, Fb};
use core::ffi::c_char;

pub const MAX_ITEMS: usize = 14;
const LABEL: usize = 40;
pub const ROW_H: i32 = 32;
const SEP_H: i32 = 9;
pub const W: i32 = 220;

/// Item flags.
pub const CHECKED: u8 = 1;
pub const DISABLED: u8 = 2;
/// A separator line above the item.
pub const SEP: u8 = 4;

/// Menu kinds (who handles the pick).
pub const KIND_TASKBAR: u8 = 1;
pub const KIND_DESKTOP: u8 = 2;
pub const KIND_WINDOW: u8 = 3;
pub const KIND_FILES: u8 = 4;
pub const KIND_ICONS: u8 = 5;
pub const KIND_POWER: u8 = 6;
/// A chip, a dash tile or a desktop widget ([`crate::bar::menu_pick`]).
pub const KIND_APPLET: u8 = 7;

#[repr(C)]
#[derive(Clone, Copy)]
pub struct Item {
    pub code: u16,
    pub flags: u8,
    pub label: [u8; LABEL],
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct Menu {
    pub open: bool,
    pub kind: u8,
    /// What the menu is about: a window id, a taskbar button index, ...
    pub target: i32,
    pub x: i32,
    pub y: i32,
    pub n: i32,
    /// Keyboard / hover selection, -1 = none.
    pub sel: i32,
    pub items: [Item; MAX_ITEMS],
}

impl Menu {
    pub const EMPTY: Self = Self { open: false, kind: 0, target: 0, x: 0, y: 0, n: 0, sel: -1, items: [Item { code: 0, flags: 0, label: [0; LABEL] }; MAX_ITEMS] };
}

/// What a pointer event did to an open menu.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Hit {
    /// The menu is closed (or was not open): the event is someone else's.
    None,
    /// Over the menu, or a click outside that closed it: consumed.
    Used,
    /// An item was clicked: (kind, target, code); the menu is closed.
    Picked(u8, i32, u16),
}

fn height(m: &Menu) -> i32 {
    m.items[..m.n as usize].iter().map(|it| ROW_H + if it.flags & SEP != 0 { SEP_H } else { 0 }).sum::<i32>() + 8
}

pub fn rect(m: &Menu) -> Rect {
    Rect::new(m.x, m.y, W, height(m))
}

pub fn row(m: &Menu, i: i32) -> Rect {
    let mut y = m.y + 4;
    for (k, it) in m.items[..m.n as usize].iter().enumerate() {
        if it.flags & SEP != 0 {
            y += SEP_H;
        }
        if k as i32 == i {
            return Rect::new(m.x + 4, y, W - 8, ROW_H);
        }
        y += ROW_H;
    }
    Rect::new(0, 0, 0, 0)
}

/// Opens at (x, y) (logical px), flipped left / up so it stays inside `screen`. Items: (code, label, flags).
pub fn open(m: &mut Menu, kind: u8, target: i32, x: i32, y: i32, items: &[(u16, &[u8], u8)], screen: Rect) {
    *m = Menu::EMPTY;
    for (slot, &(code, label, flags)) in m.items.iter_mut().zip(items) {
        slot.code = code;
        slot.flags = flags;
        let n = label.iter().position(|&b| b == 0).unwrap_or(label.len()).min(LABEL - 1);
        slot.label[..n].copy_from_slice(&label[..n]);
    }
    m.n = items.len().min(MAX_ITEMS) as i32;
    m.open = m.n > 0;
    m.kind = kind;
    m.target = target;
    let h = height(m);
    m.x = if x + W > screen.x + screen.w { (x - W).max(screen.x) } else { x };
    m.y = if y + h > screen.y + screen.h { (y - h).max(screen.y) } else { y };
}

/// Like [`open`], with the menu's bottom edge at `y` (menus that rise from the taskbar).
pub fn open_above(m: &mut Menu, kind: u8, target: i32, x: i32, y: i32, items: &[(u16, &[u8], u8)], screen: Rect) {
    open(m, kind, target, x, y, items, screen);
    m.y = (y - height(m)).max(screen.y);
}

/// The menu's rect plus its shadow: what to repaint when it opens, changes or closes.
pub fn grown(r: Rect) -> Rect {
    Rect::new(r.x - 20, r.y - 20, r.w + 40, r.h + 44)
}

pub fn close(m: &mut Menu) {
    m.open = false;
}

fn enabled(m: &Menu, i: i32) -> bool {
    i >= 0 && i < m.n && m.items[i as usize].flags & DISABLED == 0
}

fn pick(m: &mut Menu, i: i32) -> Hit {
    if !enabled(m, i) {
        return Hit::Used;
    }
    m.open = false;
    Hit::Picked(m.kind, m.target, m.items[i as usize].code)
}

/// Pointer at logical (x, y); `down` for a button press (any button), false for motion and releases.
pub fn mouse(m: &mut Menu, x: i32, y: i32, down: bool) -> Hit {
    if !m.open {
        return Hit::None;
    }
    let inside = |r: Rect| x >= r.x && y >= r.y && x < r.x + r.w && y < r.y + r.h;
    if !inside(rect(m)) {
        if down {
            m.open = false; // a click outside closes the menu and does nothing else
            return Hit::Used;
        }
        return Hit::None;
    }
    let hit = (0..m.n).find(|&i| inside(row(m, i))).unwrap_or(-1);
    m.sel = hit;
    if down && hit >= 0 {
        return pick(m, hit);
    }
    Hit::Used
}

/// Keyboard while open: every key is the menu's.
pub fn key(m: &mut Menu, key: u32) -> Hit {
    if !m.open {
        return Hit::None;
    }
    let step = |m: &mut Menu, dir: i32| {
        for k in 1..=m.n {
            let i = ((m.sel.max(if dir > 0 { -1 } else { 0 }) + dir * k) % m.n + m.n) % m.n;
            if enabled(m, i) {
                m.sel = i;
                return;
            }
        }
    };
    match key {
        KEY_ESC => m.open = false,
        KEY_DOWN => step(m, 1),
        KEY_UP => step(m, -1),
        KEY_HOME => {
            m.sel = -1;
            step(m, 1);
        }
        KEY_END => {
            m.sel = 0;
            step(m, -1);
        }
        KEY_ENTER | KEY_SPACE => return pick(m, m.sel),
        _ => {}
    }
    Hit::Used
}

pub fn draw(m: &Menu, c: &Compositor, fb: *mut Fb, clip: Rect) {
    if !m.open {
        return;
    }
    let t = &c.theme;
    let r = rect(m);
    unsafe {
        ffi::fb_shadow(fb, clip, r, 8, 16, 4, 0x5000_0000);
        ffi::fb_fill_round(fb, clip, r, 8, t.surface_hi);
        ffi::fb_stroke_round(fb, clip, r, 8, 1, t.border);
    }
    for i in 0..m.n {
        let it = &m.items[i as usize];
        let rr = row(m, i);
        unsafe {
            if it.flags & SEP != 0 {
                ffi::fb_fill(fb, clip, Rect::new(rr.x + 8, rr.y - SEP_H / 2 - 1, rr.w - 16, 1), t.border);
            }
            if i == m.sel && it.flags & DISABLED == 0 {
                ffi::fb_fill_round(fb, clip, rr, 6, (t.text & 0x00FF_FFFF) | 0x1600_0000);
            }
            if it.flags & CHECKED != 0 {
                ffi::fb_fill_round(fb, clip, Rect::new(rr.x + 10, rr.y + rr.h / 2 - 3, 6, 6), 3, t.accent);
            }
            let col = if it.flags & DISABLED != 0 { t.text_dim } else { t.text };
            ffi::fb_text(fb, clip, rr.x + 26, rr.y + (rr.h - 16) / 2, it.label.as_ptr() as *const c_char, col);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stays_on_screen_and_keyboard_skips_disabled_items() {
        let mut m = Menu::EMPTY;
        let screen = Rect::new(0, 0, 800, 600);
        let items: [(u16, &[u8], u8); 3] = [(1, b"One", 0), (2, b"Two", DISABLED), (3, b"Three", SEP)];
        open(&mut m, KIND_DESKTOP, 7, 790, 590, &items, screen);
        let r = rect(&m);
        assert!(r.x + r.w <= 800 && r.y + r.h <= 600 && r.x >= 0 && r.y >= 0, "{r:?}");
        assert_eq!(key(&mut m, KEY_DOWN), Hit::Used);
        assert_eq!(m.sel, 0);
        key(&mut m, KEY_DOWN);
        assert_eq!(m.sel, 2, "the disabled item is skipped");
        key(&mut m, KEY_DOWN);
        assert_eq!(m.sel, 0, "wraps");
        key(&mut m, KEY_UP);
        assert_eq!(key(&mut m, KEY_ENTER), Hit::Picked(KIND_DESKTOP, 7, 3));
        assert!(!m.open);
        // mouse: a disabled row does nothing, a click outside closes
        open(&mut m, KIND_DESKTOP, 7, 10, 10, &items, screen);
        let two = row(&m, 1);
        assert_eq!(mouse(&mut m, two.x + 5, two.y + 5, true), Hit::Used);
        assert!(m.open);
        assert_eq!(mouse(&mut m, 700, 500, true), Hit::Used);
        assert!(!m.open);
        assert_eq!(mouse(&mut m, 700, 500, true), Hit::None);
    }

    mod shell {
        use super::super::*;
        use crate::compositor::{KEY_ENTER, MOD_ALT, WF_MAXIMIZED, WF_MINIMIZED, WF_TOPMOST};
        use crate::desktop::tests::desk;
        use crate::desktop::Desktop;

        fn right_click(d: &mut Desktop, x: i32, y: i32) {
            d.pointer(x - d.mx, y - d.my, 0);
            d.pointer(0, 0, 2);
            d.pointer(0, 0, 0);
        }
        fn pick(d: &mut Desktop, label: &[u8]) {
            let m = d.taskbar.menu;
            assert!(m.open);
            let i = (0..m.n).find(|&i| m.items[i as usize].label.starts_with(label)).expect("item in the menu");
            let r = row(&m, i);
            d.pointer(r.x + 10 - d.mx, r.y + 10 - d.my, 0);
            d.pointer(0, 0, 1);
            d.pointer(0, 0, 0);
            assert!(!d.taskbar.menu.open);
        }

        #[test]
        fn wallpaper_and_title_bar_menus() {
            let _g = crate::test_lock();
            let (mut d, _b) = desk(1280, 720);
            right_click(&mut d, 1200, 500);
            assert_eq!(d.taskbar.menu.kind, KIND_DESKTOP);
            // opening and drawing the menu repaints only around it, well inside the 50 ms budget
            let t0 = std::time::Instant::now();
            d.render();
            let ms = t0.elapsed().as_millis();
            assert!(ms < 50, "menu repaint took {ms} ms");
            pick(&mut d, b"Show the desktop");
            let shown = crate::taskbar::collect(&d.comp).iter().filter(|&&id| id != 0).filter(|&&id| d.comp.get(id).unwrap().flags & WF_MINIMIZED == 0).count();
            assert_eq!(shown, 0);
            // title bar: always on top, then maximize from the keyboard (Alt+Space, Down, Enter)
            let win = d.aw[crate::desktop::A_SETTINGS].win;
            d.comp.restore(win);
            let r = d.comp.get(win).unwrap().rect;
            right_click(&mut d, r.x + 60, r.y + 10);
            assert_eq!((d.taskbar.menu.kind, d.taskbar.menu.target), (KIND_WINDOW, win));
            pick(&mut d, b"Always on top");
            assert!(d.comp.get(win).unwrap().flags & WF_TOPMOST != 0);
            d.key(KEY_SPACE, 0, MOD_ALT, true);
            assert_eq!(d.taskbar.menu.kind, KIND_WINDOW);
            d.key(KEY_DOWN, 0, 0, true);
            d.key(KEY_ENTER, 0, 0, true);
            assert!(!d.taskbar.menu.open);
            assert!(d.comp.get(win).unwrap().flags & WF_MAXIMIZED != 0);
            // Esc closes without doing anything
            right_click(&mut d, 1200, 500);
            d.key(KEY_ESC, 0, 0, true);
            assert!(!d.taskbar.menu.open);
        }

        #[test]
        fn files_entry_menu_selects_the_entry_and_runs_its_action() {
            let _g = crate::test_lock();
            let (mut d, _b) = desk(1280, 720);
            let win = d.aw[crate::desktop::A_FILES].win;
            d.comp.restore(win);
            d.comp.raise(win);
            d.comp.focus(win);
            d.tick(1000, 9, 0);
            assert!(d.files.nview > 1, "the test home has entries");
            let w = *d.comp.get(win).unwrap();
            let cr = d.comp.client_rect(&w);
            // second row of the list: the list starts under the toolbar and the column header
            let mut hit = None;
            for y in (cr.y + 40..cr.y + 200).step_by(4) {
                right_click(&mut d, cr.x + 300, y);
                d.tick(1100, 9, 0);
                if d.taskbar.menu.open && d.files.menu_on_entry {
                    hit = Some(y);
                    break;
                }
                d.key(KEY_ESC, 0, 0, true);
            }
            assert!(hit.is_some(), "a right click on an entry opens the item menu");
            assert_eq!(d.taskbar.menu.kind, KIND_FILES);
            assert_eq!(d.taskbar.menu.items[0].label[..4], *b"Open");
            assert_eq!(crate::filemgr::selected_count(&d.files), 1);
            pick(&mut d, b"Copy");
            assert_eq!(d.files.nclip, 1, "Copy took the entry");
        }
    }
}
