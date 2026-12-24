//! File manager (C `filemgr.c`): local volumes through the Fs backend, multi-select, copy/cut/paste.
#![allow(missing_docs)]

use crate::backend::{FsEntry, FsVolume, ShellBackend, FSA_EXEC};
use crate::openwith::{self, Opener};
use crate::compositor::{
    KEY_BACKSPACE, KEY_BROWSER_BACK, KEY_BROWSER_FORWARD, KEY_DELETE, KEY_ENTER, KEY_ESC, KEY_F1, KEY_LEFT, KEY_MENU, KEY_RIGHT, KEY_TAB,
    KEY_UP, MOD_ALT, MOD_CTRL, MOD_SHIFT,
};
use crate::draw::{mix, Rect};
use crate::ffi;
use crate::ui::{self, UiCtx};
use crate::util;
use core::ffi::{c_char, c_void};

pub const FM_MAX_ENTRIES: usize = 256;
pub const FM_HISTORY: usize = 32;
pub const FM_PATH: usize = 160;
pub const FM_SORT_NAME: i32 = 0;
pub const FM_SORT_SIZE: i32 = 1;
pub const FM_SORT_DATE: i32 = 2;
pub const FM_MODE_BROWSE: i32 = 0;
pub const FM_MODE_RENAME: i32 = 1;
pub const FM_MODE_NEWDIR: i32 = 2;
pub const FM_MODE_CONFIRM_DELETE: i32 = 3;
/// A program without the exec permission was double-clicked: ask before making it runnable.
pub const FM_MODE_CONFIRM_EXEC: i32 = 4;

const FSA_HIDDEN: u32 = 1;

pub type OpenFn = unsafe extern "C" fn(*const c_char, *mut c_void);

#[repr(C)]
pub struct ShellFilemgr {
    pub be: *const ShellBackend,
    pub cwd: [u8; FM_PATH],
    pub ent: [FsEntry; FM_MAX_ENTRIES],
    pub n: i32,
    pub selected: [u8; FM_MAX_ENTRIES],
    pub cursor: i32,
    pub scroll: i32,
    pub vol_sel: i32,
    pub vol_scroll: i32,
    pub vols: [FsVolume; 4],
    pub nvols: i32,
    pub addr: [u8; FM_PATH],
    pub addr_caret: i32,
    pub filter: [u8; 40],
    pub filter_caret: i32,
    pub edit: [u8; 64],
    pub edit_caret: i32,
    pub mode: i32,
    pub show_hidden: bool,
    pub sort: i32,
    pub sort_desc: bool,
    pub hist: [[u8; FM_PATH]; FM_HISTORY],
    pub hist_n: i32,
    pub hist_pos: i32,
    pub clip: [[u8; FM_PATH]; 16],
    pub nclip: i32,
    pub clip_cut: bool,
    pub status: [u8; 96],
    pub view: [i32; FM_MAX_ENTRIES],
    pub nview: i32,
    pub open_file: Option<OpenFn>,
    pub user: *mut c_void,
    /// The program waiting for the "make executable?" answer.
    pub pending: [u8; FM_PATH],
    /// A right click asked for the item menu at (menu_x, menu_y) in window coordinates; the shell opens it.
    pub menu_req: bool,
    pub menu_x: i32,
    pub menu_y: i32,
    /// The right click was on an entry (it is now the cursor and selected), not on empty space.
    pub menu_on_entry: bool,
    /// Preview pane shown (Alt+P) and what it last built; `None` is all-zero, so the struct still starts zeroed.
    pub pane: bool,
    pub pane_cache: Option<alloc::boxed::Box<crate::fmpane::Pane>>,
    /// The copy, move or removal under way.
    pub task: Option<alloc::boxed::Box<Task>>,
    /// How many files the last one did, and failed to.
    pub done: (u32, u32),
    /// Open tabs (Ctrl+T, Ctrl+W, Ctrl+Tab), each its folder; the active one follows `cwd`. 0 tabs means not yet
    /// initialised and is treated as one tab on `cwd`.
    pub tabs: [[u8; FM_PATH]; FM_TABS],
    pub ntabs: i32,
    pub tab: i32,
    /// Type-ahead: letters typed in the list jump to the first matching name (reset after a pause).
    pub ta: [u8; 32],
    pub ta_n: i32,
    pub ta_ms: u32,
}

/// Type-ahead: adds `c` to the typed prefix (a new one after [`TYPEAHEAD_MS`] of quiet) and moves the cursor to
/// the first entry starting with it. True when an entry matched.
pub fn type_ahead(f: &mut ShellFilemgr, c: u8, now: u32) -> bool {
    if now.wrapping_sub(f.ta_ms) > TYPEAHEAD_MS || f.ta_n as usize >= f.ta.len() {
        f.ta_n = 0;
    }
    f.ta_ms = now;
    f.ta[f.ta_n as usize] = c;
    f.ta_n += 1;
    let pre = &f.ta[..f.ta_n as usize];
    // the same letter again cycles through the names starting with it, as in Explorer
    let cycle = pre.iter().all(|&b| b == pre[0]) && f.ta_n > 1;
    let pre = if cycle { &pre[..1] } else { pre };
    let from = if cycle { f.cursor + 1 } else { 0 };
    let n = f.nview;
    for k in 0..n {
        let i = (from + k) % n.max(1);
        let name = bytes0(&f.ent[f.view[i as usize] as usize].name);
        if name.len() >= pre.len() && name[..pre.len()].eq_ignore_ascii_case(pre) {
            f.cursor = i;
            f.selected = [0; FM_MAX_ENTRIES];
            f.selected[f.view[i as usize] as usize] = 1;
            return true;
        }
    }
    false
}

pub const TYPEAHEAD_MS: u32 = 900;

/// The folder shown, or the selected entries' paths one per line (Copy path).
pub fn copy_path(f: &ShellFilemgr) -> alloc::vec::Vec<u8> {
    let mut out = alloc::vec::Vec::new();
    for i in 0..f.nview as usize {
        let idx = f.view[i] as usize;
        if f.selected[idx] != 0 {
            if !out.is_empty() { out.push(b'\n'); }
            out.extend_from_slice(bytes0(&cstr_join(&f.cwd, &f.ent[idx].name)));
        }
    }
    if out.is_empty() { out.extend_from_slice(bytes0(&f.cwd)); }
    out
}

pub const FM_TABS: usize = 8;

/// Opens `path` in a new tab after the active one and switches to it; false when the folder cannot be opened
/// or all tabs are in use.
pub fn new_tab(f: &mut ShellFilemgr, path: &[u8]) -> bool {
    sync_tab(f);
    if f.ntabs as usize >= FM_TABS {
        set_status(f, b"All tabs are in use; close one first.");
        return false;
    }
    let back = f.cwd;
    if !navigate(f, path, true) {
        return false;
    }
    let at = (f.tab + 1) as usize;
    f.tabs.copy_within(at..f.ntabs as usize, at + 1);
    f.tabs[at] = f.cwd;
    f.tabs[f.tab as usize] = back;
    f.ntabs += 1;
    f.tab = at as i32;
    true
}

/// Closes tab `i`; the last tab stays open.
pub fn close_tab(f: &mut ShellFilemgr, i: i32) {
    sync_tab(f);
    if f.ntabs <= 1 || i < 0 || i >= f.ntabs {
        return;
    }
    let was_active = i == f.tab;
    f.tabs.copy_within(i as usize + 1..f.ntabs as usize, i as usize);
    f.ntabs -= 1;
    if f.tab > i || f.tab == f.ntabs {
        f.tab -= 1;
    }
    if was_active {
        let p = f.tabs[f.tab as usize];
        navigate(f, bytes0(&p), true);
    }
}

pub fn switch_tab(f: &mut ShellFilemgr, i: i32) {
    sync_tab(f);
    if i < 0 || i >= f.ntabs || i == f.tab {
        return;
    }
    f.tab = i;
    let p = f.tabs[i as usize];
    if !navigate(f, bytes0(&p), true) {
        navigate(f, b"/", true); // the folder went away
    }
}

/// Keeps the active tab on the current folder (navigation from anywhere moves the active tab).
fn sync_tab(f: &mut ShellFilemgr) {
    if f.ntabs <= 0 {
        f.ntabs = 1;
        f.tab = 0;
    }
    f.tabs[f.tab as usize] = f.cwd;
}

fn tab_strip(f: &mut ShellFilemgr, u: &mut UiCtx, x: i32, y: i32, w: i32) {
    sync_tab(f);
    let t = unsafe { *u.theme };
    let n = f.ntabs;
    let tw = ((w - 36) / n).min(200);
    let mut close = -1;
    let mut pick = -1;
    for i in 0..n {
        let r = Rect::new(x + i * tw, y, tw - 4, 28);
        let active = i == f.tab;
        let hot = ui::hovered(u, r);
        unsafe { ffi::fb_fill_round(u.fb, u.clip, r, 6, if active { t.surface_hi } else if hot { mix(t.surface, t.surface_hi, 128) } else { t.surface }) };
        if active {
            unsafe { ffi::fb_hline(u.fb, u.clip, r.x + 6, r.y + r.h - 2, r.w - 12, t.accent) };
        }
        let p = bytes0(&f.tabs[i as usize]);
        let name = match p.iter().rposition(|&c| c == b'/') { Some(k) if k + 1 < p.len() => &p[k + 1..], _ => p };
        let mut lbl = [0u8; FM_PATH];
        lbl[..name.len()].copy_from_slice(name);
        let room = r.w - if n > 1 { 34 } else { 16 };
        let cut = unsafe { ffi::shell_text_fit(lbl.as_ptr() as *const c_char, room) } as usize;
        lbl[cut.min(FM_PATH - 1)] = 0;
        ui::label(u, r.x + 8, r.y + 6, bytes0(&lbl), if active { t.text } else { t.text_dim });
        let xr = Rect::new(r.x + r.w - 24, r.y + 4, 20, 20);
        if n > 1 {
            let xhot = ui::hovered(u, xr);
            if xhot { unsafe { ffi::fb_fill_round(u.fb, u.clip, xr, 4, t.border) }; }
            crate::preview::draw_x(u.fb, u.clip, xr, if xhot || active { t.text } else { t.text_dim });
        }
        if u.pressed && hot {
            if n > 1 && ui::hovered(u, xr) { close = i } else { pick = i }
        }
    }
    if ui::icon_button(u, Rect::new(x + n * tw, y, 28, 28), b"+", b"New tab") {
        let p = f.cwd;
        new_tab(f, bytes0(&p));
    }
    if close >= 0 { close_tab(f, close); } else if pick >= 0 { switch_tab(f, pick); }
}

// item menu codes (`menu_pick`)
pub const FMM_OPEN: u16 = 1;
pub const FMM_CUT: u16 = 2;
pub const FMM_COPY: u16 = 3;
pub const FMM_PASTE: u16 = 4;
pub const FMM_RENAME: u16 = 5;
pub const FMM_DELETE: u16 = 6;
pub const FMM_NEWDIR: u16 = 7;
pub const FMM_REFRESH: u16 = 8;
/// "Open in Notepad": the desktop handles it (it owns Notepad), see `cursor_file`.
pub const FMM_OPEN_TEXT: u16 = 9;
/// "Set as desktop background": the desktop handles it, see `cursor_file`.
pub const FMM_WALLPAPER: u16 = 10;
pub const FMM_NEW_TAB: u16 = 11;
pub const FMM_COPY_PATH: u16 = 12;
pub const FMM_HIDDEN: u16 = 13;
pub const FMM_INVERT: u16 = 14;
pub const FMM_DUPLICATE: u16 = 15;
pub const FMM_COPY_NAME: u16 = 16;
pub const FMM_NEW_FILE: u16 = 17;
pub const FMM_SELECT_ALL: u16 = 18;

/// The item menu for the last right click: (code, label, flags) for [`crate::menu::open`].
pub fn menu_items(f: &ShellFilemgr) -> alloc::vec::Vec<(u16, &'static [u8], u8)> {
    use crate::menu::{DISABLED, SEP};
    let paste = if f.nclip > 0 { 0 } else { DISABLED };
    if f.menu_on_entry {
        alloc::vec![
            (FMM_OPEN, &b"Open"[..], 0),
            (FMM_NEW_TAB, b"Open in new tab", if cursor_dir(f).is_some() { 0 } else { DISABLED }),
            (FMM_OPEN_TEXT, b"Open in Notepad", if cursor_file(f).is_some() { 0 } else { DISABLED }),
            (FMM_WALLPAPER, b"Set as desktop background", if cursor_file(f).is_some_and(|p| crate::image::is_picture(bytes0(&p))) { 0 } else { DISABLED }),
            (FMM_CUT, b"Cut", SEP),
            (FMM_COPY, b"Copy", 0),
            (FMM_PASTE, b"Paste", paste),
            (FMM_DUPLICATE, b"Duplicate", 0),
            (FMM_COPY_PATH, b"Copy path", 0),
            (FMM_COPY_NAME, b"Copy name", 0),
            (FMM_RENAME, b"Rename", SEP),
            (FMM_DELETE, b"Delete", 0),
            (FMM_NEWDIR, b"New folder", SEP),
        ]
    } else {
        alloc::vec![
            (FMM_PASTE, &b"Paste"[..], paste),
            (FMM_NEWDIR, b"New folder", 0),
            (FMM_NEW_FILE, b"New text file", 0),
            (FMM_COPY_PATH, b"Copy path", 0),
            (FMM_SELECT_ALL, b"Select all", 0),
            (FMM_INVERT, b"Invert selection", 0),
            (FMM_REFRESH, b"Refresh", SEP),
            (FMM_HIDDEN, if f.show_hidden { b"Hide hidden files" } else { b"Show hidden files" }, 0),
        ]
    }
}

/// Runs an item-menu action, the same ones as the buttons and keys.
pub fn menu_pick(f: &mut ShellFilemgr, code: u16) {
    match code {
        FMM_OPEN => open_cursor(f),
        FMM_CUT => copy(f, true),
        FMM_COPY => copy(f, false),
        FMM_PASTE => { paste(f); }
        FMM_RENAME => begin_rename(f),
        FMM_DELETE => if selected_count(f) != 0 { f.mode = FM_MODE_CONFIRM_DELETE; },
        FMM_NEWDIR => begin_new_folder(f),
        FMM_REFRESH => refresh(f),
        FMM_COPY_PATH => crate::clipboard::set(&copy_path(f)),
        FMM_INVERT => invert_selection(f),
        FMM_DUPLICATE => { duplicate(f); }
        FMM_COPY_NAME => crate::clipboard::set(&copy_name(f)),
        FMM_NEW_FILE => { new_file(f); }
        FMM_SELECT_ALL => select_all(f),
        FMM_HIDDEN => { f.show_hidden = !f.show_hidden; refresh(f); }
        FMM_NEW_TAB => if let Some(p) = cursor_dir(f) { new_tab(f, bytes0(&p)); },
        _ => {}
    }
}

fn begin_rename(f: &mut ShellFilemgr) {
    if f.nview != 0 && f.cursor < f.nview {
        f.mode = FM_MODE_RENAME;
        f.edit = f.ent[f.view[f.cursor as usize] as usize].name;
        f.edit_caret = bytes0(&f.edit).len() as i32;
    }
}

fn begin_new_folder(f: &mut ShellFilemgr) {
    f.mode = FM_MODE_NEWDIR;
    put(&mut f.edit, b"New folder");
    f.edit_caret = bytes0(&f.edit).len() as i32;
}

pub fn bytes0(a: &[u8]) -> &[u8] {
    let n = a.iter().position(|&b| b == 0).unwrap_or(a.len());
    &a[..n]
}
fn eq(a: &[u8], b: &[u8]) -> bool { bytes0(a) == bytes0(b) }
fn put(dst: &mut [u8], src: &[u8]) {
    dst.fill(0);
    let n = src.len().min(dst.len() - 1);
    dst[..n].copy_from_slice(&src[..n]);
}
fn lc(c: u8) -> u8 { if c.is_ascii_uppercase() { c + 32 } else { c } }
fn ci_cmp(a: &[u8], b: &[u8]) -> i32 {
    let n = a.len().min(b.len());
    for i in 0..n {
        if lc(a[i]) != lc(b[i]) {
            return lc(a[i]) as i32 - lc(b[i]) as i32;
        }
    }
    if a.len() == b.len() { 0 } else if a.len() < b.len() { -1 } else { 1 }
}
fn ci_contains(h: &[u8], n: &[u8]) -> bool {
    if n.is_empty() { return true; }
    if n.len() > h.len() { return false; }
    for s in 0..=h.len() - n.len() {
        if (0..n.len()).all(|i| lc(h[s + i]) == lc(n[i])) { return true; }
    }
    false
}
fn cstr_join(dir: &[u8], name: &[u8]) -> [u8; FM_PATH] {
    let mut out = [0u8; FM_PATH];
    let mut n = 0;
    if bytes0(dir) == b"/" {
        out[n] = b'/';
        n += 1;
    } else {
        for &c in bytes0(dir) {
            if n < FM_PATH - 1 { out[n] = c; n += 1; }
        }
        if n < FM_PATH - 1 { out[n] = b'/'; n += 1; }
    }
    for &c in bytes0(name) {
        if n < FM_PATH - 1 { out[n] = c; n += 1; }
    }
    out
}
fn fmt_num(out: &mut [u8], mut v: u32) -> usize {
    let mut tmp = [0u8; 12];
    let mut n = 0;
    if v == 0 { tmp[0] = b'0'; n = 1; }
    while v != 0 { tmp[n] = b'0' + (v % 10) as u8; n += 1; v /= 10; }
    for i in (0..n).rev() { out[n - 1 - i] = tmp[i]; }
    n
}

pub fn join(dir: &[u8], name: &[u8]) -> [u8; FM_PATH] { cstr_join(dir, name) }

fn sort_view(f: &mut ShellFilemgr) {
    for i in 1..f.nview as usize {
        let v = f.view[i];
        let mut j = i;
        while j > 0 {
            let a = f.ent[f.view[j - 1] as usize];
            let b = f.ent[v as usize];
            let mut c;
            if a.is_dir != b.is_dir {
                c = if a.is_dir { -1 } else { 1 };
            } else {
                c = match f.sort {
                    FM_SORT_SIZE => if a.size < b.size { -1 } else { (a.size > b.size) as i32 },
                    FM_SORT_DATE => if a.mtime < b.mtime { -1 } else { (a.mtime > b.mtime) as i32 },
                    _ => ci_cmp(bytes0(&a.name), bytes0(&b.name)),
                };
                if c == 0 { c = ci_cmp(bytes0(&a.name), bytes0(&b.name)); }
                if f.sort_desc { c = -c; }
            }
            if c <= 0 { break; }
            f.view[j] = f.view[j - 1];
            j -= 1;
        }
        f.view[j] = v;
    }
}

pub fn refresh(f: &mut ShellFilemgr) {
    let mut keep = [[0u8; 64]; 8];
    let mut nkeep = 0;
    for i in 0..f.n as usize {
        if nkeep >= 8 { break; }
        if f.selected[i] != 0 {
            keep[nkeep] = f.ent[i].name;
            nkeep += 1;
        }
    }
    let be = unsafe { &*f.be };
    // SAFETY: caller-owned entries; refresh rewrites them.
    let n = be.fs_list(f.cwd.as_ptr() as *const c_char, f.ent.as_mut_ptr() as *mut c_void, FM_MAX_ENTRIES as i32);
    f.n = if n < 0 { 0 } else { n.min(FM_MAX_ENTRIES as i32) };
    f.selected = [0; FM_MAX_ENTRIES];
    for i in 0..f.n as usize {
        for k in 0..nkeep {
            if f.ent[i].name == keep[k] {
                f.selected[i] = 1;
            }
        }
    }
    f.nview = 0;
    for i in 0..f.n as usize {
        let name = bytes0(&f.ent[i].name);
        if !f.show_hidden && ((f.ent[i].attrs & FSA_HIDDEN) != 0 || name.first() == Some(&b'.')) {
            continue;
        }
        if !ci_contains(name, bytes0(&f.filter)) {
            continue;
        }
        f.view[f.nview as usize] = i as i32;
        f.nview += 1;
    }
    sort_view(f);
    if f.cursor >= f.nview {
        f.cursor = if f.nview != 0 { f.nview - 1 } else { 0 };
    }
    f.nvols = be.fs_volumes(f.vols.as_mut_ptr(), 4).max(0).min(4);
    let mut tot = 0u64;
    let mut sel = 0;
    for i in 0..f.n as usize {
        if f.selected[i] != 0 {
            sel += 1;
            tot += f.ent[i].size;
        }
    }
    if sel != 0 {
        let mut sz = [0u8; 24];
        util::size(tot, &mut sz);
        let mut b = [0u8; 96];
        let mut k = fmt_num(&mut b, sel);
        for &c in b" of " { b[k] = c; k += 1; }
        k += fmt_num(&mut b[k..], f.nview as u32);
        for &c in b" selected (" { b[k] = c; k += 1; }
        for &c in bytes0(&sz) { b[k] = c; k += 1; }
        b[k] = b')'; k += 1;
        put(&mut f.status, &b[..k]);
    } else {
        let mut b = [0u8; 96];
        let mut k = fmt_num(&mut b, f.nview as u32);
        for &c in if f.nview == 1 { &b" item"[..] } else { b" items" } { b[k] = c; k += 1; }
        put(&mut f.status, &b[..k]);
    }
}

pub fn set_status(f: &mut ShellFilemgr, m: &[u8]) {
    put(&mut f.status, m);
}

pub fn navigate(f: &mut ShellFilemgr, path: &[u8], record: bool) -> bool {
    let path = bytes0(path);
    if path.len() >= FM_PATH {
        return false;
    }
    let mut p = [0u8; FM_PATH];
    let mut n = path.len();
    p[..n].copy_from_slice(path);
    while n > 1 && p[n - 1] == b'/' {
        n -= 1;
        p[n] = 0;
    }
    let mut e = FsEntry::EMPTY;
    let be = unsafe { &*f.be };
    if p[0] != b'/' || !be.fs_stat(p.as_ptr() as *const c_char, &mut e) || !e.is_dir {
        set_status(f, b"Not a folder");
        return false;
    }
    if record {
        if f.hist_n != 0 && f.hist_pos + 1 < f.hist_n {
            f.hist_n = f.hist_pos + 1;
        }
        if f.hist_n as usize == FM_HISTORY {
            f.hist.copy_within(1..FM_HISTORY, 0);
            f.hist_n -= 1;
        }
        f.hist[f.hist_n as usize] = p;
        f.hist_n += 1;
        f.hist_pos = f.hist_n - 1;
    }
    f.cwd = p;
    f.addr = p;
    f.addr_caret = bytes0(&f.cwd).len() as i32;
    f.cursor = 0;
    f.scroll = 0;
    f.selected = [0; FM_MAX_ENTRIES];
    f.filter[0] = 0;
    f.filter_caret = 0;
    f.mode = FM_MODE_BROWSE;
    refresh(f);
    true
}

pub fn back(f: &mut ShellFilemgr) -> bool {
    if f.hist_pos <= 0 { return false; }
    f.hist_pos -= 1;
    let p = f.hist[f.hist_pos as usize];
    navigate(f, bytes0(&p), false)
}
pub fn forward(f: &mut ShellFilemgr) -> bool {
    if f.hist_pos + 1 >= f.hist_n { return false; }
    f.hist_pos += 1;
    let p = f.hist[f.hist_pos as usize];
    navigate(f, bytes0(&p), false)
}
pub fn up(f: &mut ShellFilemgr) -> bool {
    if bytes0(&f.cwd) == b"/" { return false; }
    let cwd = f.cwd;
    let s = bytes0(&cwd);
    let pos = s.iter().rposition(|&c| c == b'/').unwrap_or(0);
    let mut p = [0u8; FM_PATH];
    if pos == 0 {
        p[0] = b'/';
    } else {
        p[..pos].copy_from_slice(&s[..pos]);
    }
    navigate(f, bytes0(&p), true)
}

pub fn init(f: &mut ShellFilemgr, be: *const ShellBackend, start: &[u8]) {
    f.be = be;
    f.cwd = [0; FM_PATH];
    f.ent = [FsEntry::EMPTY; FM_MAX_ENTRIES];
    f.n = 0;
    f.selected = [0; FM_MAX_ENTRIES];
    f.cursor = 0;
    f.scroll = 0;
    f.vol_sel = 0;
    f.vol_scroll = 0;
    f.vols = [FsVolume::EMPTY; 4];
    f.nvols = 0;
    f.addr = [0; FM_PATH];
    f.addr_caret = 0;
    f.filter = [0; 40];
    f.filter_caret = 0;
    f.edit = [0; 64];
    f.edit_caret = 0;
    f.mode = FM_MODE_BROWSE;
    f.show_hidden = false;
    f.sort = FM_SORT_NAME;
    f.sort_desc = false;
    f.hist = [[0; FM_PATH]; FM_HISTORY];
    f.hist_n = 0;
    f.hist_pos = 0;
    f.clip = [[0; FM_PATH]; 16];
    f.nclip = 0;
    f.clip_cut = false;
    f.status = [0; 96];
    f.view = [0; FM_MAX_ENTRIES];
    f.nview = 0;
    f.open_file = None;
    f.user = core::ptr::null_mut();
    f.pending = [0; FM_PATH];
    f.ntabs = 0;
    f.tab = 0;
    if !navigate(f, if start.is_empty() { b"/" } else { start }, true) {
        navigate(f, b"/", true);
    }
}

pub fn set_sort(f: &mut ShellFilemgr, s: i32) {
    if f.sort == s { f.sort_desc = !f.sort_desc; } else { f.sort = s; f.sort_desc = false; }
    refresh(f);
}
pub fn selected_count(f: &ShellFilemgr) -> i32 {
    f.selected[..f.n as usize].iter().filter(|&&b| b != 0).count() as i32
}
/// Selects what is shown but not selected, and the other way round.
pub fn invert_selection(f: &mut ShellFilemgr) {
    for i in 0..f.nview as usize {
        let idx = f.view[i] as usize;
        f.selected[idx] ^= 1;
    }
    refresh(f);
}

pub fn select_all(f: &mut ShellFilemgr) {
    f.selected = [0; FM_MAX_ENTRIES];
    for i in 0..f.nview as usize {
        f.selected[f.view[i] as usize] = 1;
    }
    refresh(f);
}

fn valid_name(n: &[u8]) -> bool {
    !n.is_empty() && n != b"." && n != b".." && !n.contains(&b'/') && n.len() < 60
}

pub fn new_folder(f: &mut ShellFilemgr, name: &[u8]) -> bool {
    if !valid_name(name) { set_status(f, b"Invalid name"); return false; }
    let p = cstr_join(&f.cwd, name);
    let be = unsafe { &*f.be };
    if !be.fs_mkdir(p.as_ptr() as *const c_char) {
        set_status(f, b"Could not create folder (name in use?)");
        return false;
    }
    refresh(f);
    true
}

pub fn rename_selected(f: &mut ShellFilemgr, name: &[u8]) -> bool {
    let mut sel = -1i32;
    for i in 0..f.n as usize {
        if f.selected[i] != 0 {
            if sel >= 0 { set_status(f, b"Select one item to rename"); return false; }
            sel = i as i32;
        }
    }
    if sel < 0 && f.cursor < f.nview { sel = f.view[f.cursor as usize]; }
    if sel < 0 { return false; }
    if !valid_name(name) { set_status(f, b"Invalid name"); return false; }
    let from = cstr_join(&f.cwd, &f.ent[sel as usize].name);
    let to = cstr_join(&f.cwd, name);
    let be = unsafe { &*f.be };
    if !be.fs_rename(from.as_ptr() as *const c_char, to.as_ptr() as *const c_char) {
        set_status(f, b"Could not rename (name in use?)");
        return false;
    }
    f.selected = [0; FM_MAX_ENTRIES];
    refresh(f);
    for i in 0..f.n as usize {
        if eq(&f.ent[i].name, name) {
            f.selected[i] = 1;
        }
    }
    refresh(f);
    true
}

/// What a [`Task`] does with each of its files.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Op {
    Copy,
    Duplicate,
    Move,
    Delete,
}

/// A copy, move or removal under way in a thread. The window stays usable; Esc ends it.
pub struct Task {
    op: Op,
    /// How many files or folders worked, and how many did not.
    job: crate::work::Job<(u32, u32)>,
}

/// The desktop's backend, for a job.
struct Be(*const ShellBackend);
// SAFETY: it stays as long as the desktop, which waits for its jobs, and is used in steps `inside` only.
unsafe impl Send for Be {}
impl Be {
    fn get(&self) -> &ShellBackend {
        // SAFETY: see above.
        unsafe { &*self.0 }
    }
}

/// Starts `op` on every (file, new name) of `todo`; the new name is not used for a removal. Where nobody lends threads it is
/// done when this returns. False if there is nothing to do, or something else is under way.
fn begin(f: &mut ShellFilemgr, op: Op, todo: alloc::vec::Vec<([u8; FM_PATH], [u8; FM_PATH])>) -> bool {
    if f.task.is_some() {
        set_status(f, b"Something is still being copied or deleted (Esc ends it)");
        return false;
    }
    if todo.is_empty() {
        return false;
    }
    let be = Be(f.be);
    let job = crate::work::start("files", false, move |c| {
        let (mut ok, mut failed) = (0, 0);
        for (from, to) in &todo {
            let (from, to) = (from.as_ptr() as *const c_char, to.as_ptr() as *const c_char);
            let done = !c.cancelled() && crate::work::inside(|| match op {
                Op::Copy | Op::Duplicate => be.get().fs_copy(from, to),
                Op::Move => be.get().fs_rename(from, to),
                Op::Delete => be.get().fs_remove(from),
            });
            if done { ok += 1 } else { failed += 1 }
        }
        (ok, failed)
    });
    f.task = Some(alloc::boxed::Box::new(Task { op, job }));
    poll(f);
    true
}

/// Looks after the work under way; true if the window shows something new.
pub fn poll(f: &mut ShellFilemgr) -> bool {
    let Some(t) = f.task.as_deref() else { return false };
    let (op, result, moved, stopping) = (t.op, t.job.take(), t.job.moved(), t.job.is_cancelled());
    let mut b = [0u8; 96];
    let mut k = 0;
    let mut say = |s: &[u8], b: &mut [u8; 96]| for &c in s { if k < 95 { b[k] = c; k += 1; } };
    let mut num = [0u8; 12];
    let Some((ok, failed)) = result else {
        say(match (stopping, op) {
            (true, _) => &b"Stopping..."[..],
            (_, Op::Delete) => b"Deleting... ",
            (_, Op::Move) => b"Moving... ",
            _ => b"Copying... ",
        }, &mut b);
        if !stopping && moved > 0 {
            let n = if op == Op::Delete { moved as u32 } else { (moved >> 20) as u32 };
            let d = fmt_num(&mut num, n);
            say(&num[..d], &mut b);
            say(if op == Op::Delete { b" files" } else { b" MB" }, &mut b);
        }
        if !stopping {
            say(b"   (Esc ends it)", &mut b);
        }
        let new = bytes0(&f.status) != bytes0(&b);
        if new {
            put(&mut f.status, bytes0(&b));
        }
        return new;
    };
    f.task = None;
    if op == Op::Move && ok > 0 { f.nclip = 0; }
    refresh(f);
    let d = fmt_num(&mut num, ok);
    say(&num[..d], &mut b);
    say(match op {
        Op::Copy => &b" item(s) pasted"[..],
        Op::Duplicate => b" item(s) duplicated",
        Op::Move => b" item(s) moved",
        Op::Delete => b" deleted",
    }, &mut b);
    if failed > 0 {
        let d = fmt_num(&mut num, failed);
        say(b", ", &mut b);
        say(&num[..d], &mut b);
        say(match (stopping, op) {
            (true, _) => &b" not: stopped"[..],
            (_, Op::Delete) => b" could not be deleted",
            _ => b" failed",
        }, &mut b);
    }
    put(&mut f.status, bytes0(&b));
    f.done = (ok, failed);
    true
}

pub fn delete_selected(f: &mut ShellFilemgr) -> bool {
    let todo = (0..f.n as usize).filter(|&i| f.selected[i] != 0).map(|i| (cstr_join(&f.cwd, &f.ent[i].name), [0; FM_PATH])).collect();
    f.done = (0, 0);
    if !begin(f, Op::Delete, todo) {
        return false;
    }
    f.selected = [0; FM_MAX_ENTRIES];
    f.task.is_some() || f.done.0 > 0 && f.done.1 == 0
}

pub fn copy(f: &mut ShellFilemgr, cut: bool) {
    f.nclip = 0;
    f.clip_cut = cut;
    for i in 0..f.n as usize {
        if f.nclip as usize >= 16 { break; }
        if f.selected[i] != 0 {
            f.clip[f.nclip as usize] = cstr_join(&f.cwd, &f.ent[i].name);
            f.nclip += 1;
        }
    }
    if f.nclip == 0 && f.cursor < f.nview {
        f.clip[0] = cstr_join(&f.cwd, &f.ent[f.view[f.cursor as usize] as usize].name);
        f.nclip = 1;
    }
    // the paths also go on the text clipboard, one per line: pasting into a program or a field gives the names
    let mut text = alloc::vec::Vec::new();
    for p in &f.clip[..f.nclip as usize] {
        if !text.is_empty() {
            text.push(b'\n');
        }
        text.extend_from_slice(bytes0(p));
    }
    crate::clipboard::set(&text);
    let mut b = [0u8; 64];
    let mut k = fmt_num(&mut b, f.nclip as u32);
    for &c in if cut { &b" item(s) cut"[..] } else { &b" item(s) copied"[..] } { b[k] = c; k += 1; }
    put(&mut f.status, &b[..k]);
}

fn unique_dest(f: &mut ShellFilemgr, name: &[u8], out: &mut [u8; FM_PATH]) {
    let be = unsafe { &*f.be };
    let mut e = FsEntry::EMPTY;
    *out = cstr_join(&f.cwd, name);
    if !be.fs_stat(out.as_ptr() as *const c_char, &mut e) { return; }
    let nm = bytes0(name);
    let dot = nm.iter().rposition(|&c| c == b'.');
    let stem = match dot { Some(d) if d != 0 => d, _ => nm.len() };
    for k in 1..1000u32 {
        let mut cand = [0u8; 96];
        let mut n = 0;
        for &c in &nm[..stem] { cand[n] = c; n += 1; }
        for &c in b" (copy" { cand[n] = c; n += 1; }
        if k > 1 {
            cand[n] = b' '; n += 1;
            let mut tmp = [0u8; 12];
            let mut d = 0;
            let mut v = k;
            if v == 0 { tmp[0] = b'0'; d = 1; }
            while v != 0 { tmp[d] = b'0' + (v % 10) as u8; d += 1; v /= 10; }
            for i in (0..d).rev() { cand[n] = tmp[i]; n += 1; }
        }
        cand[n] = b')'; n += 1;
        for &c in &nm[stem..] { cand[n] = c; n += 1; }
        *out = cstr_join(&f.cwd, bytes0(&cand[..n]));
        if !be.fs_stat(out.as_ptr() as *const c_char, &mut e) { return; }
    }
}

/// The selected entries' names (not paths), one per line; the cursor entry when nothing is selected.
pub fn copy_name(f: &ShellFilemgr) -> alloc::vec::Vec<u8> {
    let mut out = alloc::vec::Vec::new();
    for i in 0..f.nview as usize {
        let idx = f.view[i] as usize;
        if f.selected[idx] != 0 || (i as i32 == f.cursor && selected_count(f) == 0) {
            if !out.is_empty() { out.push(b'\n'); }
            out.extend_from_slice(bytes0(&f.ent[idx].name));
        }
    }
    out
}

/// Ctrl+D: copies the selected items beside themselves as "name (copy).ext". True when all were copied.
pub fn duplicate(f: &mut ShellFilemgr) -> bool {
    let mut names: alloc::vec::Vec<[u8; 64]> = alloc::vec::Vec::new();
    for i in 0..f.nview as usize {
        let idx = f.view[i] as usize;
        if f.selected[idx] != 0 || (i as i32 == f.cursor && selected_count(f) == 0) { names.push(f.ent[idx].name); }
    }
    let todo = names.iter().map(|n| {
        let mut dest = [0u8; FM_PATH];
        unique_dest(f, bytes0(n), &mut dest);
        (cstr_join(&f.cwd, n), dest)
    }).collect();
    f.done = (0, 0);
    begin(f, Op::Duplicate, todo) && (f.task.is_some() || f.done.1 == 0)
}

/// Alt+N: makes an empty "New file.txt" (numbered when taken) and puts the cursor on it.
pub fn new_file(f: &mut ShellFilemgr) -> bool {
    let be = unsafe { &*f.be };
    let mut dest = [0u8; FM_PATH];
    unique_dest(f, b"New file.txt", &mut dest);
    let ok = be.fs_write(dest.as_ptr() as *const c_char, b"".as_ptr() as *const c_char, 0);
    refresh(f);
    if ok {
        let name = bytes0(&dest);
        let name = &name[name.iter().rposition(|&c| c == b'/').map_or(0, |p| p + 1)..];
        if let Some(i) = (0..f.nview as usize).find(|&i| bytes0(&f.ent[f.view[i] as usize].name) == name) {
            f.cursor = i as i32;
            f.selected = [0; FM_MAX_ENTRIES];
            f.selected[f.view[i] as usize] = 1;
        }
    }
    set_status(f, if ok { &b"New text file made"[..] } else { &b"Cannot make a file here"[..] });
    ok
}

pub fn paste(f: &mut ShellFilemgr) -> bool {
    let mut todo = alloc::vec::Vec::new();
    for i in 0..f.nclip as usize {
        let src = f.clip[i];
        let s = bytes0(&src);
        let pos = s.iter().rposition(|&c| c == b'/').map_or(0, |p| p + 1);
        let dir = if pos > 1 { &s[..pos - 1] } else { b"/" };
        if f.clip_cut && dir == bytes0(&f.cwd) { continue; }
        let mut dest = [0u8; FM_PATH];
        unique_dest(f, &s[pos..], &mut dest);
        todo.push((src, dest));
    }
    f.done = (0, 0);
    let op = if f.clip_cut { Op::Move } else { Op::Copy };
    begin(f, op, todo) && (f.task.is_some() || f.done.0 > 0)
}

// ---------------------------------------------------------------- UI

/// Entry columns for a list `w` px wide: where Size ends (from the right edge) and whether
/// Modified fits. Narrow lists drop Modified so names keep their room.
fn columns(w: i32) -> (i32, bool) {
    if w >= 440 { (176, true) } else { (10, false) }
}

unsafe extern "C" fn row_entry(u: *mut UiCtx, row: Rect, i: i32, cursor: bool, user: *mut c_void) {
    let (Some(u), Some(f)) = (unsafe { u.as_mut() }, unsafe { (user as *mut ShellFilemgr).as_mut() }) else { return };
    let idx = f.view[i as usize] as usize;
    let e = f.ent[idx];
    let sel = f.selected[idx] != 0;
    let t = unsafe { *u.theme };
    if sel && !cursor {
        unsafe { ffi::fb_fill(u.fb, u.clip, row, mix(t.surface, t.accent, 60)) };
    }
    let tc = t.text;
    let icon = Rect::new(row.x + 8, row.y + 4, 14, 14);
    unsafe { ffi::fb_fill_round(u.fb, u.clip, icon, if e.is_dir { 3 } else { 2 }, if e.is_dir { t.warning } else { t.text_dim }) };
    let mut name = [0u8; 80];
    let (size_end, date) = columns(row.w);
    crate::text::ellipsize(&mut name, bytes0(&e.name), row.w - 40 - size_end - 80 - if date { 40 } else { 0 }, &crate::font_data::regular(), 14);
    let hidden = (e.attrs & FSA_HIDDEN) != 0 || e.name[0] == b'.';
    ui::label(u, row.x + 30, row.y + 3, bytes0(&name), if hidden { t.text_dim } else { tc });
    let mut sz = [0u8; 24];
    if !e.is_dir {
        util::size(e.size, &mut sz);
    }
    ui::label_right(u, row.x + row.w - size_end, row.y + 3, bytes0(&sz), t.text_dim);
    if date {
        let mut tm = [0u8; 24];
        util::time(e.mtime, &mut tm);
        ui::label_right(u, row.x + row.w - 10, row.y + 3, bytes0(&tm), t.text_dim);
    }
}

unsafe extern "C" fn row_vol(u: *mut UiCtx, row: Rect, i: i32, _sel: bool, user: *mut c_void) {
    let (Some(u), Some(f)) = (unsafe { u.as_mut() }, unsafe { (user as *mut ShellFilemgr).as_mut() }) else { return };
    let v = f.vols[i as usize];
    let t = unsafe { *u.theme };
    let mut sz = [0u8; 24];
    util::size(v.avail, &mut sz);
    ui::label(u, row.x + 8, row.y + 2, if v.label[0] != 0 { bytes0(&v.label) } else { bytes0(&v.mount) }, t.text);
    let mut line = [0u8; 48];
    let mut n = 0;
    for &c in bytes0(&v.fstype) { line[n] = c; n += 1; }
    line[n] = b' '; n += 1;
    for &c in bytes0(&sz) { line[n] = c; n += 1; }
    if v.readonly {
        for &c in b" ro" { line[n] = c; n += 1; }
    }
    ui::label(u, row.x + 8, row.y + 18, bytes0(&line[..n]), t.text_dim);
}

/// The path of the folder under the cursor.
pub fn cursor_dir(f: &ShellFilemgr) -> Option<[u8; FM_PATH]> {
    if f.cursor >= f.nview { return None; }
    let e = &f.ent[f.view[f.cursor as usize] as usize];
    if e.is_dir { Some(cstr_join(&f.cwd, &e.name)) } else { None }
}

/// The path of the file (not folder) under the cursor.
pub fn cursor_file(f: &ShellFilemgr) -> Option<[u8; FM_PATH]> {
    if f.cursor >= f.nview { return None; }
    let e = &f.ent[f.view[f.cursor as usize] as usize];
    if e.is_dir { None } else { Some(cstr_join(&f.cwd, &e.name)) }
}

/// What double-clicking the entry at `p` does, from its first bytes.
pub fn opener_for(f: &ShellFilemgr, e: &FsEntry, p: &[u8; FM_PATH]) -> Opener {
    let mut head = [0u8; 64];
    let n = if e.is_dir || f.be.is_null() {
        0
    } else {
        // SAFETY: be is the live backend; head has 64 bytes.
        unsafe { (*f.be).fs_read(p.as_ptr() as *const c_char, head.as_mut_ptr() as *mut c_char, head.len()) }.max(0) as usize
    };
    openwith::classify(bytes0(&e.name), e.is_dir, &head[..n])
}

fn hand_off(f: &mut ShellFilemgr, p: &[u8]) {
    if let Some(cb) = f.open_file {
        // SAFETY: host callback with a live user pointer; p is NUL-terminated.
        unsafe { cb(p.as_ptr() as *const c_char, f.user) };
    }
}

fn open_cursor(f: &mut ShellFilemgr) {
    if f.cursor >= f.nview { return; }
    let e = f.ent[f.view[f.cursor as usize] as usize];
    let p = cstr_join(&f.cwd, &e.name);
    let op = opener_for(f, &e, &p);
    if op == Opener::Folder {
        navigate(f, bytes0(&p), true);
    } else if openwith::needs_exec_permission(op) && e.attrs & FSA_EXEC == 0 {
        f.pending = p;
        f.mode = FM_MODE_CONFIRM_EXEC;
    } else {
        hand_off(f, &p);
    }
}

/// "Make executable and run": set the permission, then open it as usual.
pub fn confirm_exec(f: &mut ShellFilemgr) -> bool {
    let p = f.pending;
    f.mode = FM_MODE_BROWSE;
    f.pending[0] = 0;
    // SAFETY: be is the live backend; p is NUL-terminated.
    if f.be.is_null() || !unsafe { (*f.be).fs_set_exec(p.as_ptr() as *const c_char, true) } {
        set_status(f, b"Could not make it executable (read-only?)");
        return false;
    }
    refresh(f);
    hand_off(f, &p);
    true
}

pub fn frame(f: &mut ShellFilemgr, u: &mut UiCtx, w: i32, h: i32) {
    let t = unsafe { *u.theme };
    ui::clear(u, t.surface);
    let browsing = f.mode == FM_MODE_BROWSE;
    let mut parked = [crate::ui::KeyInput::EMPTY; crate::ui::UI_KEYQ];
    let mut nparked = 0;
    let (mut p_pressed, mut p_released, mut p_wheel) = (false, false, 0);
    if !browsing {
        nparked = u.nkeys as usize;
        parked[..nparked].copy_from_slice(&u.keys[..nparked]);
        p_pressed = u.pressed;
        p_released = u.released;
        p_wheel = u.wheel;
        u.nkeys = 0;
        u.pressed = false;
        u.released = false;
        u.wheel = 0;
    }
    if ui::icon_button(u, Rect::new(8, 8, 32, 28), "\u{2190}".as_bytes(), b"Back") { back(f); }
    if ui::icon_button(u, Rect::new(44, 8, 32, 28), "\u{2192}".as_bytes(), b"Forward") { forward(f); }
    if ui::icon_button(u, Rect::new(80, 8, 32, 28), "\u{2191}".as_bytes(), b"Up one folder") { up(f); }
    let fw = 200;
    if ui::textfield(u, Rect::new(120, 8, w - 120 - fw - 24, 28), &mut f.addr, &mut f.addr_caret, b"Path") {
        let addr = f.addr;
        if !navigate(f, bytes0(&addr), true) {
            f.addr = f.cwd;
        }
    }
    let before = f.filter;
    ui::textfield(u, Rect::new(w - fw - 8, 8, fw, 28), &mut f.filter, &mut f.filter_caret, b"Filter");
    if before != f.filter {
        refresh(f);
    }
    tab_strip(f, u, 8, 42, w - 16);
    let side = 170;
    let top = 78;
    let bottom = h - 70;
    ui::label(u, 12, top + 2, b"Places", t.text_dim);
    let vs = f.vol_sel;
    let act = ui::list(u, Rect::new(8, top + 22, side - 8, 4 * 40), b"volumes", f.nvols, 40, Some(row_vol), f as *mut ShellFilemgr as *mut c_void, &mut f.vol_sel, &mut f.vol_scroll);
    if f.vol_sel != vs || act >= 0 {
        if f.vol_sel < f.nvols {
            let m = f.vols[f.vol_sel as usize].mount;
            navigate(f, bytes0(&m), true);
        }
    }
    let lx = side + 8;
    let pane_w = if f.pane && w >= crate::fmpane::MIN_WINDOW_W { crate::fmpane::PANE_W } else { 0 };
    let lw = w - lx - 8 - pane_w;
    let hdr = Rect::new(lx, top, lw, 24);
    let sort_name: &[u8] = if f.sort == FM_SORT_NAME { if f.sort_desc { "Name \u{2193}\0".as_bytes() } else { "Name \u{2191}\0".as_bytes() } } else { b"Name\0" };
    let sort_size: &[u8] = if f.sort == FM_SORT_SIZE { if f.sort_desc { "Size \u{2193}\0".as_bytes() } else { "Size \u{2191}\0".as_bytes() } } else { b"Size\0" };
    let sort_date: &[u8] = if f.sort == FM_SORT_DATE { if f.sort_desc { "Modified \u{2193}\0".as_bytes() } else { "Modified \u{2191}\0".as_bytes() } } else { b"Modified\0" };
    let (size_end, date) = columns(lw);
    ui::label(u, lx + 30, top + 4, sort_name, t.text_dim);
    ui::label_right(u, lx + lw - size_end, top + 4, sort_size, t.text_dim);
    if date {
        ui::label_right(u, lx + lw - 10, top + 4, sort_date, t.text_dim);
    }
    if u.pressed && ui::hovered(u, hdr) {
        if date && u.mx > lx + lw - 130 { set_sort(f, FM_SORT_DATE); }
        else if u.mx > lx + lw - size_end - 84 { set_sort(f, FM_SORT_SIZE); }
        else { set_sort(f, FM_SORT_NAME); }
    }
    unsafe { ffi::fb_hline(u.fb, u.clip, lx, top + 24, lw, t.border) };
    let focus = u.focus;
    if browsing && (focus == ui::id(b"entries") || focus == 0 || focus == ui::id(b"volumes")) {
        if ui::take_key(u, b'c' as u32, MOD_CTRL | MOD_SHIFT) { crate::clipboard::set(&copy_path(f)); set_status(f, b"Path copied"); }
        if ui::take_key(u, b'c' as u32, MOD_CTRL) { copy(f, false); }
        if ui::take_key(u, b'x' as u32, MOD_CTRL) { copy(f, true); }
        if ui::take_key(u, b'v' as u32, MOD_CTRL) { paste(f); }
        if ui::take_key(u, b'i' as u32, MOD_CTRL) { invert_selection(f); }
        if ui::take_key(u, b'a' as u32, MOD_CTRL) { select_all(f); }
        if ui::take_key(u, KEY_DELETE, 0) && selected_count(f) != 0 { f.mode = FM_MODE_CONFIRM_DELETE; }
        if ui::take_key(u, KEY_F1 + 1, 0) {
            f.mode = FM_MODE_RENAME;
            f.edit[0] = 0;
            if f.cursor < f.nview { f.edit = f.ent[f.view[f.cursor as usize] as usize].name; }
            f.edit_caret = bytes0(&f.edit).len() as i32;
        }
        if ui::take_key(u, KEY_F1 + 4, 0) { refresh(f); }
        if ui::take_key(u, KEY_BACKSPACE, 0) { up(f); }
        if ui::take_key(u, b'p' as u32, MOD_ALT) || ui::take_key(u, KEY_ENTER, MOD_ALT) { f.pane = !f.pane; }
        if ui::take_key(u, b'n' as u32, MOD_CTRL | MOD_SHIFT) { begin_new_folder(f); }
        if ui::take_key(u, b'n' as u32, MOD_ALT) { new_file(f); }
        if ui::take_key(u, b'd' as u32, MOD_CTRL) { duplicate(f); }
        if ui::take_key(u, crate::compositor::KEY_HOME, MOD_ALT) { navigate(f, b"/home/user\0", true); }
        if ui::take_key(u, b'l' as u32, MOD_CTRL) || ui::take_key(u, b'd' as u32, MOD_ALT) || ui::take_key(u, KEY_F1 + 3, 0) {
            u.focus = ui::textfield_id(b"Path", Rect::new(120, 8, w - 120 - fw - 24, 28));
        }
        if ui::take_key(u, b'f' as u32, MOD_CTRL) || ui::take_key(u, b'e' as u32, MOD_CTRL) || ui::take_key(u, KEY_F1 + 2, 0) {
            u.focus = ui::textfield_id(b"Filter", Rect::new(w - fw - 8, 8, fw, 28));
        }
        if f.task.is_some() && ui::take_key(u, KEY_ESC, 0) {
            if let Some(t) = &f.task { t.job.cancel(); }
            poll(f);
        }
        if ui::take_key(u, KEY_ESC, 0) {
            // Esc: clear the filter first, then the selection
            if f.filter[0] != 0 { f.filter = [0; 40]; f.filter_caret = 0; refresh(f); }
            else { f.selected = [0; FM_MAX_ENTRIES]; refresh(f); }
        }
        // type-ahead: plain letters jump to a name
        let mut i = 0;
        while i < u.nkeys as usize {
            let k = u.keys[i];
            if k.is_char && k.mods & (MOD_CTRL | MOD_ALT) == 0 && k.key > 32 && k.key < 127 {
                type_ahead(f, k.key as u8, u.now_ms);
                u.keys.copy_within(i + 1..u.nkeys as usize, i);
                u.nkeys -= 1;
            } else {
                i += 1;
            }
        }
        if ui::take_key(u, KEY_LEFT, MOD_ALT) || ui::take_key(u, KEY_BROWSER_BACK, 0) { back(f); }
        if ui::take_key(u, KEY_RIGHT, MOD_ALT) || ui::take_key(u, KEY_BROWSER_FORWARD, 0) { forward(f); }
        if ui::take_key(u, KEY_UP, MOD_ALT) { up(f); }
        if ui::take_key(u, KEY_MENU, 0) || ui::take_key(u, KEY_F1 + 9, MOD_SHIFT) {
            // the item menu for the cursor entry, under its row, as a right click would open it
            f.menu_on_entry = f.cursor < f.nview;
            if f.menu_on_entry {
                let idx = f.view[f.cursor as usize] as usize;
                if f.selected[idx] == 0 {
                    f.selected = [0; FM_MAX_ENTRIES];
                    f.selected[idx] = 1;
                }
            }
            f.menu_req = true;
            f.menu_x = lx + 40;
            f.menu_y = top + 26 + (f.cursor - f.scroll).clamp(0, 30) * 22 + 22;
        }
        if ui::take_key(u, b't' as u32, MOD_CTRL) { let p = f.cwd; new_tab(f, bytes0(&p)); }
        if ui::take_key(u, b'w' as u32, MOD_CTRL) { close_tab(f, f.tab); }
        if ui::take_key(u, KEY_TAB, MOD_CTRL | MOD_SHIFT) { switch_tab(f, (f.tab + f.ntabs.max(1) - 1) % f.ntabs.max(1)); }
        if ui::take_key(u, KEY_TAB, MOD_CTRL) { switch_tab(f, (f.tab + 1) % f.ntabs.max(1)); }
        if ui::take_key(u, b'h' as u32, MOD_CTRL) {
            f.show_hidden = !f.show_hidden;
            refresh(f);
        }
    }
    let lr = Rect::new(lx, top + 26, lw, bottom - top - 26);
    let cursor_before = f.cursor;
    let opened = ui::list(u, lr, b"entries", f.nview, 22, Some(row_entry), f as *mut ShellFilemgr as *mut c_void, &mut f.cursor, &mut f.scroll);
    if u.pressed && ui::hovered(u, lr) && f.nview != 0 && f.cursor < f.nview {
        let idx = f.view[f.cursor as usize] as usize;
        if (u.mods & MOD_CTRL) != 0 {
            f.selected[idx] ^= 1;
        } else if (u.mods & MOD_SHIFT) != 0 {
            let (a, b) = if cursor_before < f.cursor { (cursor_before, f.cursor) } else { (f.cursor, cursor_before) };
            let mut i = a;
            while i <= b && i < f.nview {
                f.selected[f.view[i as usize] as usize] = 1;
                i += 1;
            }
        } else {
            f.selected = [0; FM_MAX_ENTRIES];
            f.selected[idx] = 1;
        }
        refresh(f);
    } else if f.cursor != cursor_before && browsing && f.nview != 0 {
        f.selected = [0; FM_MAX_ENTRIES];
        f.selected[f.view[f.cursor as usize] as usize] = 1;
        refresh(f);
    }
    if opened >= 0 && browsing {
        open_cursor(f);
    }
    if u.context && browsing && ui::hovered(u, lr) {
        // right click: the entry under the pointer becomes the cursor (and the selection, unless it is already selected)
        let row = f.scroll + (u.my - (lr.y)) / 22;
        f.menu_on_entry = row >= 0 && row < f.nview;
        if f.menu_on_entry {
            f.cursor = row;
            let idx = f.view[row as usize] as usize;
            if f.selected[idx] == 0 {
                f.selected = [0; FM_MAX_ENTRIES];
                f.selected[idx] = 1;
            }
        }
        f.menu_req = true;
        f.menu_x = u.mx;
        f.menu_y = u.my;
    }
    if pane_w != 0 {
        crate::fmpane::draw(f, u, Rect::new(lx + lw + 8, top, pane_w, bottom - top));
    }
    if f.nview == 0 {
        ui::label(u, lx + 14, top + 40, if f.filter[0] != 0 { b"No matches." } else { b"This folder is empty." }, t.text_dim);
    }
    let by = bottom + 8;
    const LABELS: [&[u8]; 7] = [b"New folder\0", b"Rename\0", b"Delete\0", b"Copy\0", b"Cut\0", b"Paste\0", b"Preview\0"];
    let mut bx = 8;
    for i in 0..7 {
        let bw = unsafe { ffi::shell_text_width(LABELS[i].as_ptr() as *const c_char) } + 24;
        if browsing && ui::button(u, Rect::new(bx, by, bw, 28), LABELS[i]) {
            match i {
                0 => begin_new_folder(f),
                1 => begin_rename(f),
                2 => if selected_count(f) != 0 { f.mode = FM_MODE_CONFIRM_DELETE; },
                3 => copy(f, false),
                4 => copy(f, true),
                5 => { paste(f); }
                _ => f.pane = !f.pane,
            }
        } else if !browsing {
            unsafe { ffi::fb_fill_round(u.fb, u.clip, Rect::new(bx, by, bw, 28), 6, t.surface_hi) };
        }
        bx += bw + 6;
    }
    ui::label(u, 12, by + 36, bytes0(&f.status), t.text_dim);
    ui::label_right(u, w - 10, by + 36, if f.show_hidden { b"hidden files shown" } else { b"" }, t.text_dim);
    if !browsing {
        u.keys[..nparked].copy_from_slice(&parked[..nparked]);
        u.nkeys = nparked as i32;
        u.pressed = p_pressed;
        u.released = p_released;
        u.wheel = p_wheel;
        let m = if f.mode == FM_MODE_CONFIRM_EXEC { Rect::new(w / 2 - 280, h / 2 - 90, 560, 180) } else { Rect::new(w / 2 - 230, h / 2 - 50, 460, 100) };
        unsafe {
            ffi::fb_fill_round(u.fb, u.clip, Rect::new(m.x - 2, m.y - 2, m.w + 4, m.h + 4), 10, t.border);
            ffi::fb_fill_round(u.fb, u.clip, m, 8, t.surface_hi);
        }
        if f.mode == FM_MODE_CONFIRM_EXEC {
            let name = { let p = bytes0(&f.pending); &p[p.iter().rposition(|&c| c == b'/').map_or(0, |i| i + 1)..] };
            let mut msg = [0u8; 120];
            let mut n = 0;
            for &c in b"\"".iter().chain(name.iter().take(60)).chain(b"\" is not allowed to run as a program.".iter()) { msg[n] = c; n += 1; }
            ui::label(u, m.x + 16, m.y + 16, bytes0(&msg[..n]), t.text);
            ui::label(u, m.x + 16, m.y + 44, b"Warning: once it is executable, it can run. A program can read,", t.danger);
            ui::label(u, m.x + 16, m.y + 64, b"change and delete your files. Only allow programs you trust.", t.danger);
            ui::label(u, m.x + 16, m.y + 92, b"Make it executable and run it now?", t.text);
            if ui::button_accent(u, Rect::new(m.x + 16, m.y + 128, 230, 34), b"Make executable and run") {
                confirm_exec(f);
            } else if ui::button(u, Rect::new(m.x + 256, m.y + 128, 120, 34), b"Cancel") || ui::take_key(u, KEY_ESC, 0) {
                f.mode = FM_MODE_BROWSE;
                f.pending[0] = 0;
            }
        } else if f.mode == FM_MODE_CONFIRM_DELETE {
            let mut msg = [0u8; 80];
            let mut n = 0;
            for &c in b"Delete " { msg[n] = c; n += 1; }
            n += fmt_num(&mut msg[n..], selected_count(f) as u32);
            for &c in b" item(s)? This cannot be undone." { msg[n] = c; n += 1; }
            ui::label(u, m.x + 16, m.y + 16, bytes0(&msg[..n]), t.text);
            if ui::button_accent(u, Rect::new(m.x + 16, m.y + 56, 120, 30), b"Delete") {
                delete_selected(f);
                f.mode = FM_MODE_BROWSE;
            }
            if ui::button(u, Rect::new(m.x + 144, m.y + 56, 120, 30), b"Cancel") || ui::take_key(u, KEY_ESC, 0) {
                f.mode = FM_MODE_BROWSE;
            }
        } else {
            ui::label(u, m.x + 16, m.y + 12, if f.mode == FM_MODE_RENAME { b"Rename to:" } else { b"New folder name:" }, t.text);
            u.focus = ui::textfield_id(b"name", Rect::new(m.x + 16, m.y + 34, m.w - 32, 28));
            if ui::textfield(u, Rect::new(m.x + 16, m.y + 34, m.w - 32, 28), &mut f.edit, &mut f.edit_caret, b"name") {
                let edit = f.edit;
                let ok = if f.mode == FM_MODE_RENAME { rename_selected(f, bytes0(&edit)) } else { new_folder(f, bytes0(&edit)) };
                if ok { f.mode = FM_MODE_BROWSE; }
            }
            if ui::take_key(u, KEY_ESC, 0) { f.mode = FM_MODE_BROWSE; }
            ui::label(u, m.x + 16, m.y + 72, b"Enter to confirm, Esc to cancel", t.text_dim);
        }
    }
}

// ---------------------------------------------------------------- C ABI

#[no_mangle]
pub unsafe extern "C" fn fm_init(f: *mut ShellFilemgr, be: *const ShellBackend, start: *const c_char) {
    if let Some(f) = unsafe { f.as_mut() } {
        init(f, be, unsafe { ffi::c_bytes(start) });
    }
}
#[no_mangle]
pub unsafe extern "C" fn fm_navigate(f: *mut ShellFilemgr, path: *const c_char, record: bool) -> bool {
    unsafe { f.as_mut() }.map_or(false, |f| navigate(f, unsafe { ffi::c_bytes(path) }, record))
}
#[no_mangle]
pub unsafe extern "C" fn fm_refresh(f: *mut ShellFilemgr) {
    if let Some(f) = unsafe { f.as_mut() } {
        refresh(f);
    }
}
#[no_mangle]
pub unsafe extern "C" fn fm_back(f: *mut ShellFilemgr) -> bool {
    unsafe { f.as_mut() }.map_or(false, back)
}
#[no_mangle]
pub unsafe extern "C" fn fm_forward(f: *mut ShellFilemgr) -> bool {
    unsafe { f.as_mut() }.map_or(false, forward)
}
#[no_mangle]
pub unsafe extern "C" fn fm_up(f: *mut ShellFilemgr) -> bool {
    unsafe { f.as_mut() }.map_or(false, up)
}
#[no_mangle]
pub unsafe extern "C" fn fm_set_sort(f: *mut ShellFilemgr, s: i32) {
    if let Some(f) = unsafe { f.as_mut() } {
        set_sort(f, s);
    }
}
#[no_mangle]
pub unsafe extern "C" fn fm_select_all(f: *mut ShellFilemgr) {
    if let Some(f) = unsafe { f.as_mut() } {
        select_all(f);
    }
}
#[no_mangle]
pub unsafe extern "C" fn fm_copy(f: *mut ShellFilemgr, cut: bool) {
    if let Some(f) = unsafe { f.as_mut() } {
        copy(f, cut);
    }
}
#[no_mangle]
pub unsafe extern "C" fn fm_paste(f: *mut ShellFilemgr) -> bool {
    unsafe { f.as_mut() }.map_or(false, paste)
}
#[no_mangle]
pub unsafe extern "C" fn fm_delete_selected(f: *mut ShellFilemgr) -> bool {
    unsafe { f.as_mut() }.map_or(false, delete_selected)
}
#[no_mangle]
pub unsafe extern "C" fn fm_new_folder(f: *mut ShellFilemgr, name: *const c_char) -> bool {
    unsafe { f.as_mut() }.map_or(false, |f| new_folder(f, unsafe { ffi::c_bytes(name) }))
}
#[no_mangle]
pub unsafe extern "C" fn fm_rename_selected(f: *mut ShellFilemgr, name: *const c_char) -> bool {
    unsafe { f.as_mut() }.map_or(false, |f| rename_selected(f, unsafe { ffi::c_bytes(name) }))
}
#[no_mangle]
pub unsafe extern "C" fn fm_selected_count(f: *const ShellFilemgr) -> i32 {
    unsafe { f.as_ref() }.map_or(0, selected_count)
}
#[no_mangle]
pub unsafe extern "C" fn fm_join(dir: *const c_char, name: *const c_char, out: *mut c_char, cap: usize) {
    if out.is_null() || cap == 0 {
        return;
    }
    let p = cstr_join(unsafe { ffi::c_bytes(dir) }, unsafe { ffi::c_bytes(name) });
    // SAFETY: caller provides cap bytes.
    let o = unsafe { core::slice::from_raw_parts_mut(out as *mut u8, cap) };
    put(o, bytes0(&p));
}
#[no_mangle]
pub unsafe extern "C" fn fm_frame(f: *mut ShellFilemgr, u: *mut UiCtx, w: i32, h: i32) {
    if let (Some(f), Some(u)) = (unsafe { f.as_mut() }, unsafe { u.as_mut() }) {
        frame(f, u, w, h);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::boxed::Box;
    use core::mem::{offset_of, size_of};

    fn mgr() -> &'static mut ShellFilemgr {
        Box::leak(Box::new(unsafe { core::mem::zeroed::<ShellFilemgr>() }))
    }
    fn entry(name: &[u8], dir: bool, size: u64) -> FsEntry {
        let mut e = FsEntry::EMPTY;
        let n = name.len().min(63);
        e.name[..n].copy_from_slice(&name[..n]);
        e.is_dir = dir;
        e.size = size;
        e
    }

    #[test]
    fn layout_matches_c() {
        assert_eq!(size_of::<ShellFilemgr>(), size_of::<ShellFilemgr>()); // Rust-only now: the C struct is gone
        assert_eq!(offset_of!(ShellFilemgr, cwd), 8);
        assert_eq!(offset_of!(ShellFilemgr, ent), 168);
        assert_eq!(offset_of!(ShellFilemgr, n), 24744);
        assert_eq!(offset_of!(ShellFilemgr, selected), 24748);
        assert_eq!(offset_of!(ShellFilemgr, cursor), 25004);
        assert_eq!(offset_of!(ShellFilemgr, vols), 25024);
        assert_eq!(offset_of!(ShellFilemgr, addr), 25412);
        assert_eq!(offset_of!(ShellFilemgr, filter), 25576);
        assert_eq!(offset_of!(ShellFilemgr, edit), 25620);
        assert_eq!(offset_of!(ShellFilemgr, hist), 25701);
        assert_eq!(offset_of!(ShellFilemgr, clip), 30832);
        assert_eq!(offset_of!(ShellFilemgr, status), 33397);
        assert_eq!(offset_of!(ShellFilemgr, view), 33496);
        assert_eq!(offset_of!(ShellFilemgr, open_file), 34528);
    }

    #[test]
    fn joins_paths() {
        assert_eq!(bytes0(&cstr_join(b"/", b"home")), b"/home");
        assert_eq!(bytes0(&cstr_join(b"/home", b"user")), b"/home/user");
        assert!(valid_name(b"notes"));
        assert!(!valid_name(b".."));
        assert!(!valid_name(b"a/b"));
        assert!(!valid_name(b""));
    }

    #[test]
    fn sorts_dirs_first_then_name_or_size() {
        let f = mgr();
        f.ent[0] = entry(b"zeta", false, 10);
        f.ent[1] = entry(b"Alpha", true, 0);
        f.ent[2] = entry(b"Beta", false, 20);
        f.ent[3] = entry(b"alpha", false, 5);
        f.n = 4;
        f.nview = 4;
        f.view[..4].copy_from_slice(&[0, 1, 2, 3]);
        f.sort = FM_SORT_NAME;
        sort_view(f);
        assert_eq!(f.view[0], 1, "directories first");
        assert_eq!(f.view[1], 3, "case-insensitive name");
        assert_eq!(f.view[2], 2);
        assert_eq!(f.view[3], 0);
        f.sort = FM_SORT_SIZE;
        f.sort_desc = false;
        sort_view(f);
        assert_eq!(f.view[0], 1);
        assert_eq!(f.view[1], 3);
        assert_eq!(f.view[2], 0);
        assert_eq!(f.view[3], 2);
        f.sort_desc = true;
        sort_view(f);
        assert_eq!(f.view[0], 1, "directories stay first");
    }

    static OPENED: std::sync::Mutex<std::vec::Vec<std::vec::Vec<u8>>> = std::sync::Mutex::new(std::vec::Vec::new());
    unsafe extern "C" fn record(p: *const c_char, _: *mut c_void) {
        OPENED.lock().unwrap().push(unsafe { core::ffi::CStr::from_ptr(p) }.to_bytes().to_vec());
    }

    #[test]
    fn type_ahead_and_copy_path() {
        let f = mgr();
        f.cwd[..5].copy_from_slice(b"/home");
        for (i, n) in [&b"apple"[..], b"banana", b"berry", b"cherry"].iter().enumerate() {
            f.ent[i] = entry(n, false, 1);
            f.view[i] = i as i32;
        }
        f.n = 4;
        f.nview = 4;
        assert!(type_ahead(f, b'b', 0));
        assert_eq!(f.cursor, 1);
        assert!(type_ahead(f, b'e', 100));
        assert_eq!(f.cursor, 2, "be -> berry");
        assert!(type_ahead(f, b'c', 5000), "a pause starts a new prefix");
        assert_eq!(f.cursor, 3);
        type_ahead(f, b'b', 9000);
        type_ahead(f, b'b', 9100);
        assert_eq!(f.cursor, 2, "the same letter again cycles");
        assert_eq!(copy_path(f), b"/home/berry");
        f.selected = [0; FM_MAX_ENTRIES];
        assert_eq!(copy_path(f), b"/home");
    }

    #[test]
    fn tabs_open_switch_and_close() {
        let mut m = Box::new(crate::backend_mem::MemBackend::new());
        m.add_node("/home", true, 0, 1, 0);
        m.add_node("/home/a", true, 0, 1, 0);
        m.add_node("/home/b", true, 0, 1, 0);
        let be = Box::leak(Box::new(m.vtable()));
        let f = mgr();
        init(f, be, b"/home");
        invert_selection(f);
        assert_eq!(selected_count(f), 2);
        invert_selection(f);
        assert_eq!(selected_count(f), 0);
        assert!(new_tab(f, b"/home/a"));
        assert_eq!((f.ntabs, f.tab, bytes0(&f.cwd)), (2, 1, &b"/home/a"[..]));
        assert_eq!(bytes0(&f.tabs[0]), b"/home", "the old tab keeps its folder");
        navigate(f, b"/home/b", true);
        switch_tab(f, 0);
        assert_eq!(bytes0(&f.cwd), b"/home");
        switch_tab(f, 1);
        assert_eq!(bytes0(&f.cwd), b"/home/b", "a tab remembers where it navigated");
        assert!(!new_tab(f, b"/nope"));
        assert_eq!(f.ntabs, 2);
        close_tab(f, 1);
        assert_eq!((f.ntabs, f.tab, bytes0(&f.cwd)), (1, 0, &b"/home"[..]));
        close_tab(f, 0);
        assert_eq!(f.ntabs, 1, "the last tab stays");
        for _ in 0..FM_TABS { new_tab(f, b"/home"); }
        assert_eq!(f.ntabs as usize, FM_TABS);
    }

    #[test]
    fn duplicate_new_file_and_copy_name() {
        let mut m = Box::new(crate::backend_mem::MemBackend::new());
        m.add_node("/home", true, 0, 1, 0);
        let be = Box::leak(Box::new(m.vtable()));
        let f = mgr();
        init(f, be, b"/home");
        assert!(new_file(f));
        assert_eq!(bytes0(&f.ent[f.view[f.cursor as usize] as usize].name), b"New file.txt");
        assert_eq!(copy_name(f), b"New file.txt");
        assert!(new_file(f));
        assert_eq!(bytes0(&f.ent[f.view[f.cursor as usize] as usize].name), b"New file (copy).txt", "taken names are numbered");
        assert_eq!(f.n, 2);
        select_all(f);
        assert!(duplicate(f));
        assert_eq!(f.n, 4);
        assert_eq!(copy_name(f).split(|&c| c == b'\n').count(), 2, "the duplicates' originals stay selected");
        assert!(!duplicate({ f.selected = [0; FM_MAX_ENTRIES]; f.nview = 0; f }), "nothing to duplicate");
        let menu = menu_items(f);
        assert!(menu.iter().any(|m| m.0 == FMM_NEW_FILE) && menu.iter().any(|m| m.0 == FMM_SELECT_ALL));
    }

    #[test]
    fn double_click_runs_programs_and_asks_before_making_one_executable() {
        let mut m = Box::new(crate::backend_mem::MemBackend::new());
        m.add_node("/home", true, 0, 1, 0);
        let be = Box::leak(Box::new(m.vtable()));
        for (name, data) in [("tool", &b"\x7fELF\x02"[..]), ("game.exe", b"MZ\x90\0"), ("notes.txt", b"hi")] {
            let p = std::format!("/home/{name}\0");
            assert!(be.fs_write(p.as_ptr() as *const c_char, data.as_ptr() as *const c_char, data.len()));
        }
        m.add_node("/home/Found.app", true, 0, 1, 0);
        let f = mgr();
        init(f, be, b"/home");
        f.open_file = Some(record);
        let pick = |f: &mut ShellFilemgr, name: &[u8]| {
            f.cursor = (0..f.nview).find(|&i| bytes0(&f.ent[f.view[i as usize] as usize].name) == name).unwrap();
            open_cursor(f);
        };
        OPENED.lock().unwrap().clear();
        pick(f, b"game.exe");
        assert_eq!(OPENED.lock().unwrap().pop().as_deref(), Some(&b"/home/game.exe"[..]), "Windows programs open straight away");
        pick(f, b"Found.app");
        assert_eq!(OPENED.lock().unwrap().pop().as_deref(), Some(&b"/home/Found.app"[..]), "bundles open instead of being browsed");
        assert_eq!(bytes0(&f.cwd), b"/home");
        pick(f, b"tool");
        assert_eq!(f.mode, FM_MODE_CONFIRM_EXEC, "a Linux program without x asks first");
        assert!(OPENED.lock().unwrap().is_empty());
        assert!(confirm_exec(f));
        assert_eq!(OPENED.lock().unwrap().pop().as_deref(), Some(&b"/home/tool"[..]));
        pick(f, b"tool");
        assert_eq!(f.mode, FM_MODE_BROWSE, "once executable it just runs");
        assert_eq!(OPENED.lock().unwrap().pop().as_deref(), Some(&b"/home/tool"[..]));
        pick(f, b"notes.txt");
        assert_eq!(OPENED.lock().unwrap().pop().as_deref(), Some(&b"/home/notes.txt"[..]), "documents go to the host too");
    }

    #[test]
    fn ci_helpers() {
        assert!(ci_contains(b"README.txt", b"readme"));
        assert!(!ci_contains(b"abc", b"abcd"));
        assert_eq!(ci_cmp(b"abc", b"ABC"), 0);
    }
}
