//! Desktop icons, as on Windows: a grid down the left of the screen, under every window.
//! The first icons are fixed (Files, the home folder); the rest are the entries of the desktop folder
//! (`desktop.folder`, default `/home/user/Desktop`), re-read every 2 s so new files appear on their own.
//! Click selects, Ctrl+click adds, dragging on the wallpaper selects with a box, double click or Enter opens,
//! arrows move the selection, dragging icons moves them to another grid spot (kept in [`POSITIONS`]),
//! F2 renames, Delete moves to [`TRASH`]. `desktop.icons` hides them, `desktop.icon_size` picks the size.
//! All coordinates here are logical px; the compositor's backdrop layer calls [`draw`].
use crate::backend::{FsEntry, ShellBackend};
use crate::compositor::Compositor;
use crate::draw::Rect;
use crate::ffi;
use crate::ffi::Fb;
use alloc::vec::Vec;
use core::ffi::c_char;

pub const MAX_ICONS: usize = 48;
/// Two clicks on the same icon within this many ms open it.
pub const DOUBLE_MS: u32 = 500;
/// How often the desktop folder is re-read.
pub const POLL_MS: u32 = 2000;
/// Pointer travel (logical px) before a press on an icon becomes a drag.
const DRAG_SLOP: i32 = 4;

pub const K_FILES: u8 = 1;
pub const K_HOME: u8 = 2;
pub const K_DIR: u8 = 3;
pub const K_FILE: u8 = 4;
/// Fixed "Install LoOS" icon shown when the live media still has an installer backend.
pub const K_INSTALL: u8 = 5;

pub const HOME: &[u8] = b"/home/user";
pub const DEFAULT_FOLDER: &str = "/home/user/Desktop";
/// Where each icon sits: lines of `<slot>\t<name>` (`:files`, `:home` for the fixed ones).
pub const POSITIONS: &str = "/home/user/.config/loos-desktop/positions";
/// Delete moves here (recoverable), as the Recycle Bin does.
pub const TRASH: &str = "/home/user/.local/share/Trash/files";

const G_NONE: u8 = 0;
const G_PRESS: u8 = 1;
const G_DRAG: u8 = 2;
const G_BAND: u8 = 3;

#[derive(Clone, Copy)]
pub struct Icon {
    pub kind: u8,
    pub name: [u8; 64],
    pub path: [u8; 160],
    /// Grid slot, column-major (`col * rows + row`).
    pub slot: i32,
}

/// All-zero is valid (no icons, hidden), as the desktop requires.
pub struct DeskIcons {
    pub show: bool,
    /// The live media is running from RAM and can still install to a disk.
    pub live_install: bool,
    /// 0 small, 1 medium, 2 large.
    pub size: i32,
    pub n: i32,
    pub items: [Icon; MAX_ICONS],
    /// Keyboard focus and range anchor, -1 none.
    pub sel: i32,
    /// The selection, one bit per icon.
    pub marked: u64,
    /// The icon being renamed, plus one; 0 when not renaming.
    pub rename: i32,
    pub edit: [u8; 64],
    /// The stem is still selected: the first key replaces it (the extension stays), as on Windows.
    fresh: bool,
    /// Bytes after the caret (the kept extension).
    edit_tail: u8,
    pub folder: [u8; 160],
    last_ms: u32,
    last_idx: i32,
    gest: u8,
    ctrl: bool,
    base: u64,
    px: i32,
    py: i32,
    cx: i32,
    cy: i32,
    next_poll: u32,
}

fn cstr(b: &[u8]) -> &[u8] {
    &b[..b.iter().position(|&c| c == 0).unwrap_or(b.len())]
}

fn put(dst: &mut [u8], s: &[u8]) {
    let n = s.len().min(dst.len() - 1);
    dst[..n].copy_from_slice(&s[..n]);
    dst[n..].fill(0);
}

fn z(s: &[u8]) -> Vec<u8> {
    let mut v = s.to_vec();
    v.push(0);
    v
}

impl Icon {
    pub fn name(&self) -> &[u8] {
        cstr(&self.name)
    }
    pub fn path(&self) -> &[u8] {
        cstr(&self.path)
    }
    pub fn fixed(&self) -> bool {
        self.kind == K_FILES || self.kind == K_HOME || self.kind == K_INSTALL
    }
    fn key(&self) -> &[u8] {
        match self.kind {
            K_FILES => b":files",
            K_HOME => b":home",
            K_INSTALL => b":install",
            _ => self.name(),
        }
    }
}

fn bit(i: i32) -> u64 {
    if (0..64).contains(&i) { 1u64 << i } else { 0 }
}

impl DeskIcons {
    pub fn is_marked(&self, i: i32) -> bool {
        self.marked & bit(i) != 0
    }
    /// The selected icons, in grid order.
    pub fn selected(&self) -> Vec<Icon> {
        (0..self.n).filter(|&i| self.is_marked(i)).map(|i| self.items[i as usize]).collect()
    }
    /// A pointer gesture or a rename is in progress (input goes here first).
    pub fn busy(&self) -> bool {
        self.gest != G_NONE || self.rename != 0
    }
}

/// Icon square, cell width and cell height for a size step.
fn metrics(size: i32) -> (i32, i32, i32) {
    match size {
        0 => (32, 76, 70),
        2 => (64, 108, 104),
        _ => (48, 90, 86),
    }
}

/// Width the first icon column takes, for placing new windows beside it.
pub fn column_w(d: &DeskIcons) -> i32 {
    metrics(d.size).1 + 14
}

/// Where the grid may go: the screen minus the taskbar.
fn area(c: &Compositor) -> Rect {
    let tb = crate::taskbar::rect(c);
    let top = if tb.y <= 0 { tb.h } else { 0 };
    Rect::new(0, top, c.lw(), c.lh() - tb.h)
}

/// Rows and columns of the grid.
fn grid(d: &DeskIcons, c: &Compositor) -> (i32, i32) {
    let (_, cw, ch) = metrics(d.size);
    let a = area(c);
    (((a.h - 8) / ch).max(1), ((a.w - 8) / (cw + 2)).max(1))
}

fn slot_rect(d: &DeskIcons, c: &Compositor, slot: i32) -> Rect {
    let (_, cw, ch) = metrics(d.size);
    let a = area(c);
    let (rows, _) = grid(d, c);
    Rect::new(a.x + 6 + (slot / rows) * (cw + 2), a.y + 6 + (slot % rows) * ch, cw, ch - 4)
}

/// The grid (column, row) under a point, clamped to the grid.
fn col_row(d: &DeskIcons, c: &Compositor, x: i32, y: i32) -> (i32, i32) {
    let (_, cw, ch) = metrics(d.size);
    let a = area(c);
    let (rows, cols) = grid(d, c);
    (((x - a.x - 6).div_euclid(cw + 2)).clamp(0, cols - 1), ((y - a.y - 6).div_euclid(ch)).clamp(0, rows - 1))
}

/// The cell of icon `i` (logical px).
pub fn cell(d: &DeskIcons, c: &Compositor, i: i32) -> Rect {
    slot_rect(d, c, d.items[i as usize].slot)
}

/// The icon under (x, y), logical px.
pub fn hit(d: &DeskIcons, c: &Compositor, x: i32, y: i32) -> i32 {
    if !d.show {
        return -1;
    }
    (0..d.n).find(|&i| {
        let r = cell(d, c, i);
        x >= r.x && y >= r.y && x < r.x + r.w && y < r.y + r.h
    }).unwrap_or(-1)
}

fn read_positions(be: &ShellBackend) -> Vec<(Vec<u8>, i32)> {
    let mut buf = alloc::vec![0u8; 4096];
    let n = be.fs_read(z(POSITIONS.as_bytes()).as_ptr() as *const c_char, buf.as_mut_ptr() as *mut c_char, buf.len());
    if n <= 0 {
        return Vec::new();
    }
    buf.truncate(n as usize);
    buf.split(|&b| b == b'\n')
        .filter_map(|l| {
            let tab = l.iter().position(|&b| b == b'\t')?;
            let slot = core::str::from_utf8(&l[..tab]).ok()?.parse().ok()?;
            Some((l[tab + 1..].to_vec(), slot))
        })
        .collect()
}

/// Writes where every icon sits, so the layout survives a reboot.
pub fn save_positions(d: &DeskIcons, be: &ShellBackend) -> bool {
    let mut out = Vec::new();
    for it in &d.items[..d.n as usize] {
        out.extend_from_slice(alloc::format!("{}\t", it.slot).as_bytes());
        out.extend_from_slice(it.key());
        out.push(b'\n');
    }
    for dir in ["/home/user/.config", "/home/user/.config/loos-desktop"] {
        be.fs_mkdir(z(dir.as_bytes()).as_ptr() as *const c_char);
    }
    be.fs_write(z(POSITIONS.as_bytes()).as_ptr() as *const c_char, out.as_ptr() as *const c_char, out.len())
}

/// Re-reads the config keys, the desktop folder and the saved positions. Keeps the selection by path.
/// True when what is drawn changed.
pub fn refresh(d: &mut DeskIcons, be: &ShellBackend, c: &Compositor) -> bool {
    let before = (d.show, d.size, d.n, hash(d));
    let keep: Vec<Vec<u8>> = d.selected().iter().map(|i| i.path().to_vec()).collect();
    let focus = if d.sel >= 0 && d.sel < d.n { Some(d.items[d.sel as usize].path().to_vec()) } else { None };
    d.show = crate::config::get(be, "desktop.icons") != "0";
    d.size = crate::config::get(be, "desktop.icon_size").parse().unwrap_or(1).clamp(0, 2);
    let folder = crate::config::get(be, "desktop.folder");
    let folder = if folder.is_empty() { alloc::string::String::from(DEFAULT_FOLDER) } else { folder };
    put(&mut d.folder, folder.trim_end_matches('/').as_bytes());
    let mut list: Vec<(u8, Vec<u8>, Vec<u8>)> = alloc::vec![(K_FILES, b"Files".to_vec(), b"/".to_vec()), (K_HOME, b"Home".to_vec(), HOME.to_vec())];
    if d.live_install {
        list.push((K_INSTALL, b"Install LoOS".to_vec(), b":install".to_vec()));
    }
    let mut ent = alloc::vec![FsEntry::EMPTY; MAX_ICONS];
    let got = be.fs_list(z(cstr(&d.folder)).as_ptr() as *const c_char, ent.as_mut_ptr() as *mut core::ffi::c_void, MAX_ICONS as i32).max(0) as usize;
    let ent = &mut ent[..got.min(MAX_ICONS)];
    // folders first, then by name, as Files sorts; hidden files stay hidden
    ent.sort_by(|a, b| b.is_dir.cmp(&a.is_dir).then_with(|| cstr(&a.name).cmp(cstr(&b.name))));
    for e in ent.iter() {
        let name = cstr(&e.name);
        if name.is_empty() || name[0] == b'.' || list.len() >= MAX_ICONS {
            continue;
        }
        let mut p = cstr(&d.folder).to_vec();
        p.push(b'/');
        p.extend_from_slice(name);
        list.push((if e.is_dir { K_DIR } else { K_FILE }, name.to_vec(), p));
    }
    let (rows, cols) = grid(d, c);
    let cap = rows * cols;
    let saved = read_positions(be);
    let mut taken = alloc::vec![false; cap.max(MAX_ICONS as i32) as usize];
    d.n = list.len() as i32;
    for (i, (kind, name, path)) in list.iter().enumerate() {
        let it = &mut d.items[i];
        it.kind = *kind;
        put(&mut it.name, name);
        put(&mut it.path, path);
        it.slot = -1;
        if let Some(&(_, s)) = saved.iter().find(|(k, _)| k.as_slice() == it.key()) {
            if (0..cap).contains(&s) && !taken[s as usize] {
                it.slot = s;
                taken[s as usize] = true;
            }
        }
    }
    // the rest fill the first free spots, in list order
    for it in d.items[..d.n as usize].iter_mut().filter(|it| it.slot < 0) {
        let s = taken.iter().position(|&t| !t).unwrap_or(0);
        taken[s] = true;
        it.slot = s as i32;
    }
    d.marked = 0;
    d.sel = -1;
    for i in 0..d.n {
        let p = d.items[i as usize].path();
        if keep.iter().any(|k| k.as_slice() == p) {
            d.marked |= bit(i);
        }
        if focus.as_deref() == Some(p) {
            d.sel = i;
        }
    }
    before != (d.show, d.size, d.n, hash(d))
}

fn hash(d: &DeskIcons) -> u32 {
    let mut h = 2_166_136_261u32;
    for it in &d.items[..d.n.max(0) as usize] {
        for &b in it.path().iter().chain(&it.slot.to_le_bytes()) {
            h = (h ^ b as u32).wrapping_mul(16_777_619);
        }
    }
    h
}

/// Re-reads the folder every [`POLL_MS`] (not during a drag or a rename). True when the icons changed.
pub fn poll(d: &mut DeskIcons, be: &ShellBackend, c: &Compositor, now_ms: u32) -> bool {
    if d.busy() || now_ms.wrapping_sub(d.next_poll) as i32 <= 0 && d.next_poll != 0 {
        return false;
    }
    d.next_poll = now_ms.wrapping_add(POLL_MS).max(1);
    refresh(d, be, c)
}

fn damage_marked(d: &DeskIcons, c: &mut Compositor, dx: i32, dy: i32) {
    for i in 0..d.n {
        if d.is_marked(i) {
            let r = cell(d, c, i);
            c.damage_logical(Rect::new(r.x + dx - 2, r.y + dy - 2, r.w + 4, r.h + 4));
        }
    }
}

fn set_marked(d: &mut DeskIcons, c: &mut Compositor, m: u64) {
    let changed = d.marked ^ m;
    for i in 0..d.n {
        if changed & bit(i) != 0 {
            let r = cell(d, c, i);
            c.damage_logical(r);
        }
    }
    d.marked = m;
}

fn band(d: &DeskIcons) -> Rect {
    let (x0, y0, x1, y1) = (d.px.min(d.cx), d.py.min(d.cy), d.px.max(d.cx), d.py.max(d.cy));
    Rect::new(x0, y0, x1 - x0 + 1, y1 - y0 + 1)
}

/// A left press on the wallpaper at (x, y). Returns the icon to open on a double click.
pub fn press(d: &mut DeskIcons, c: &mut Compositor, x: i32, y: i32, now_ms: u32, ctrl: bool) -> Option<Icon> {
    if !d.show {
        return None;
    }
    let i = hit(d, c, x, y);
    let double = !ctrl && i >= 0 && i == d.last_idx && now_ms.wrapping_sub(d.last_ms) <= DOUBLE_MS;
    d.last_idx = if double { -1 } else { i };
    d.last_ms = now_ms;
    (d.px, d.py, d.cx, d.cy, d.ctrl) = (x, y, x, y, ctrl);
    if i < 0 {
        // empty wallpaper: a selection box; without Ctrl it starts from nothing
        d.base = if ctrl { d.marked } else { 0 };
        let m = d.base;
        set_marked(d, c, m);
        d.sel = -1;
        d.gest = G_BAND;
        return None;
    }
    let m = if ctrl { d.marked ^ bit(i) } else if d.is_marked(i) { d.marked } else { bit(i) };
    set_marked(d, c, m);
    d.sel = i;
    d.gest = G_PRESS;
    // The live-media "Install LoOS" icon is an action, not a file: one click starts the wizard.
    let install_action = !ctrl && d.items[i as usize].kind == K_INSTALL;
    if double || install_action {
        d.gest = G_NONE;
        return Some(d.items[i as usize]);
    }
    None
}

/// Pointer movement with the left button held.
pub fn motion(d: &mut DeskIcons, c: &mut Compositor, x: i32, y: i32) {
    match d.gest {
        G_PRESS if (x - d.px).abs() > DRAG_SLOP || (y - d.py).abs() > DRAG_SLOP => {
            if d.is_marked(d.sel) {
                d.gest = G_DRAG;
                d.cx = x;
                d.cy = y;
                damage_marked(d, c, 0, 0);
                damage_marked(d, c, x - d.px, y - d.py);
            }
        }
        G_DRAG => {
            damage_marked(d, c, d.cx - d.px, d.cy - d.py);
            d.cx = x;
            d.cy = y;
            damage_marked(d, c, x - d.px, y - d.py);
        }
        G_BAND => {
            let old = band(d);
            d.cx = x;
            d.cy = y;
            let b = band(d);
            c.damage_logical(old);
            c.damage_logical(b);
            let mut m = d.base;
            for i in 0..d.n {
                if cell(d, c, i).overlaps(b) {
                    m |= bit(i);
                }
            }
            set_marked(d, c, m);
        }
        _ => {}
    }
}

/// The left button went up. True when icons moved (the host saves the positions).
pub fn release(d: &mut DeskIcons, c: &mut Compositor, x: i32, y: i32) -> bool {
    let g = core::mem::replace(&mut d.gest, G_NONE);
    match g {
        G_PRESS if !d.ctrl && d.sel >= 0 => {
            let m = bit(d.sel); // a plain click on one of several selected keeps just that one
            set_marked(d, c, m);
            false
        }
        G_BAND => {
            c.damage_logical(band(d));
            false
        }
        G_DRAG => {
            damage_marked(d, c, d.cx - d.px, d.cy - d.py);
            let moved = drop_at(d, c, x, y);
            damage_marked(d, c, 0, 0);
            moved
        }
        _ => false,
    }
}

/// Moves the selection by the grid distance from the press to (x, y). One icon onto another swaps them;
/// a group that would land on other icons or off the grid stays where it was.
fn drop_at(d: &mut DeskIcons, c: &mut Compositor, x: i32, y: i32) -> bool {
    let (rows, cols) = grid(d, c);
    let (c0, r0) = col_row(d, c, d.px, d.py);
    let (c1, r1) = col_row(d, c, x, y);
    let (dc, dr) = (c1 - c0, r1 - r0);
    if dc == 0 && dr == 0 {
        return false;
    }
    let moving: Vec<usize> = (0..d.n as usize).filter(|&i| d.is_marked(i as i32)).collect();
    let mut target = Vec::new();
    for &i in &moving {
        let s = d.items[i].slot;
        let (col, row) = (s / rows + dc, s % rows + dr);
        if !(0..cols).contains(&col) || !(0..rows).contains(&row) {
            return false;
        }
        target.push(col * rows + row);
    }
    let blocker = |s: i32| (0..d.n as usize).find(|&k| !moving.contains(&k) && d.items[k].slot == s);
    if moving.len() == 1 {
        if let Some(k) = blocker(target[0]) {
            d.items[k].slot = d.items[moving[0]].slot;
            c.damage_logical(slot_rect(d, c, d.items[k].slot));
            c.damage_logical(slot_rect(d, c, target[0]));
        }
    } else if target.iter().any(|&s| blocker(s).is_some()) {
        return false;
    }
    for (&i, &s) in moving.iter().zip(&target) {
        d.items[i].slot = s;
    }
    true
}

/// Right press on icon `i`: it joins the selection (alone, unless it already was in it).
pub fn context(d: &mut DeskIcons, c: &mut Compositor, i: i32) {
    if !d.is_marked(i) {
        set_marked(d, c, bit(i));
    }
    d.sel = i;
}

/// Starts renaming the focused icon (not Files or Home).
/// Ctrl+A: every icon.
pub fn select_all(d: &mut DeskIcons, c: &mut Compositor) {
    let all = if d.n >= 64 { u64::MAX } else { (1u64 << d.n.max(0)) - 1 };
    set_marked(d, c, all);
    if d.sel < 0 && d.n > 0 {
        d.sel = 0;
    }
}

/// "Sort by name": forgets the saved spots, so icons line up in list order (folders first, then by name).
pub fn sort_by_name(d: &mut DeskIcons, be: &ShellBackend, c: &Compositor) {
    be.fs_remove(z(POSITIONS.as_bytes()).as_ptr() as *const c_char);
    refresh(d, be, c);
    save_positions(d, be);
}

/// "New > Folder" / "New > Text document": creates it in the desktop folder under a free name, selects it and
/// starts renaming it, as on Windows. Err says why it could not be made.
pub fn create_new(d: &mut DeskIcons, be: &ShellBackend, c: &mut Compositor, folder: bool) -> Result<(), &'static str> {
    let dir = cstr(&d.folder).to_vec();
    be.fs_mkdir(z(&dir).as_ptr() as *const c_char);
    let (stem, ext) = if folder { ("New folder", "") } else { ("New Text Document", ".txt") };
    let mut path = Vec::new();
    for k in 1..100 {
        let name = if k == 1 { alloc::format!("{stem}{ext}") } else { alloc::format!("{stem} ({k}){ext}") };
        path = dir.clone();
        path.push(b'/');
        path.extend_from_slice(name.as_bytes());
        let mut st = FsEntry::EMPTY;
        if !be.fs_stat(z(&path).as_ptr() as *const c_char, &mut st) {
            break;
        }
    }
    let ok = if folder { be.fs_mkdir(z(&path).as_ptr() as *const c_char) } else { be.fs_write(z(&path).as_ptr() as *const c_char, b"".as_ptr() as *const c_char, 0) };
    if !ok {
        return Err("The desktop folder can't be written to.");
    }
    refresh(d, be, c);
    let Some(i) = (0..d.n).find(|&i| d.items[i as usize].path() == path.as_slice()) else { return Err("The desktop is full.") };
    d.sel = i;
    save_positions(d, be);
    begin_rename(d, c);
    Ok(())
}

pub fn begin_rename(d: &mut DeskIcons, c: &mut Compositor) -> bool {
    if d.sel < 0 || d.sel >= d.n || d.items[d.sel as usize].fixed() {
        return false;
    }
    let it = d.items[d.sel as usize];
    d.edit = it.name;
    d.fresh = true;
    d.edit_tail = 0;
    d.rename = d.sel + 1;
    set_marked(d, c, bit(d.sel));
    c.damage_logical(cell(d, c, d.sel));
    true
}

pub enum RenameKey {
    Used,
    Commit,
    Cancel,
}

/// A key while renaming: typing edits the name; Enter commits, Esc cancels (the host acts on those).
pub fn rename_key(d: &mut DeskIcons, c: &mut Compositor, key: u32, ch: u32) -> RenameKey {
    use crate::compositor::{KEY_BACKSPACE, KEY_END, KEY_ENTER, KEY_ESC, KEY_HOME, KEY_LEFT, KEY_RIGHT};
    if matches!(key, KEY_LEFT | KEY_RIGHT | KEY_HOME | KEY_END) {
        d.fresh = false;
    }
    if core::mem::take(&mut d.fresh) && (key == KEY_BACKSPACE || (ch >= 0x20 && ch != 0x7F)) {
        // replace the stem, keep ".ext" (folders and dot-less names: replace it all)
        let name = cstr(&d.edit).to_vec();
        let keep = match (d.items.get((d.rename - 1).max(0) as usize).map(|i| i.kind), name.iter().rposition(|&b| b == b'.')) {
            (Some(K_FILE), Some(dot)) if dot > 0 => name[dot..].to_vec(),
            _ => Vec::new(),
        };
        d.edit.fill(0);
        if key != KEY_BACKSPACE || !keep.is_empty() {
            put(&mut d.edit, &keep);
        }
        d.edit_tail = keep.len() as u8;
        if key == KEY_BACKSPACE {
            if d.rename > 0 {
                c.damage_logical(cell(d, c, d.rename - 1));
            }
            return RenameKey::Used;
        }
    }
    let n = cstr(&d.edit).len();
    let pos = n - (d.edit_tail as usize).min(n);
    match key {
        KEY_ENTER => return RenameKey::Commit,
        KEY_ESC => return RenameKey::Cancel,
        KEY_HOME => d.edit_tail = n as u8,
        KEY_END => d.edit_tail = 0,
        KEY_LEFT if pos > 0 => {
            let mut k = pos - 1;
            while k > 0 && d.edit[k] & 0xC0 == 0x80 {
                k -= 1;
            }
            d.edit_tail = (n - k) as u8;
        }
        KEY_RIGHT if pos < n => {
            let mut k = pos + 1;
            while k < n && d.edit[k] & 0xC0 == 0x80 {
                k += 1;
            }
            d.edit_tail = (n - k) as u8;
        }
        KEY_BACKSPACE if pos > 0 => {
            // drop one UTF-8 character before the caret
            let mut k = pos - 1;
            while k > 0 && d.edit[k] & 0xC0 == 0x80 {
                k -= 1;
            }
            d.edit.copy_within(pos..n, k);
            d.edit[k + n - pos..].fill(0);
        }
        _ if ch >= 0x20 && ch != 0x7F => {
            let mut b = [0u8; 4];
            let s = char::from_u32(ch).unwrap_or('?').encode_utf8(&mut b);
            let l = s.len();
            if n + l < d.edit.len() {
                d.edit.copy_within(pos..n, pos + l);
                d.edit[pos..pos + l].copy_from_slice(s.as_bytes());
            }
        }
        _ => {}
    }
    if d.rename > 0 {
        c.damage_logical(cell(d, c, d.rename - 1));
    }
    RenameKey::Used
}

/// Ends a rename; with `commit`, renames the file. Err carries the reason to show.
pub fn end_rename(d: &mut DeskIcons, be: &ShellBackend, c: &mut Compositor, commit: bool) -> Result<(), &'static str> {
    let i = core::mem::take(&mut d.rename) - 1;
    if i < 0 || i >= d.n {
        return Ok(());
    }
    c.damage_logical(cell(d, c, i));
    if !commit {
        return Ok(());
    }
    let new = cstr(&d.edit).to_vec();
    let it = d.items[i as usize];
    if new == it.name() {
        return Ok(());
    }
    if new.is_empty() || new == b"." || new == b".." || new.contains(&b'/') || new[0] == b' ' || *new.last().unwrap() == b' ' {
        return Err("That name cannot be used: no slashes, no leading or trailing spaces");
    }
    let mut to = cstr(&d.folder).to_vec();
    to.push(b'/');
    to.extend_from_slice(&new);
    let mut e = FsEntry::EMPTY;
    if be.fs_stat(z(&to).as_ptr() as *const c_char, &mut e) {
        return Err("Something with that name is already on the desktop");
    }
    if !be.fs_rename(z(it.path()).as_ptr() as *const c_char, z(&to).as_ptr() as *const c_char) {
        return Err("Could not rename it");
    }
    // the icon keeps its spot under its new name
    let item = &mut d.items[i as usize];
    put(&mut item.name, &new);
    put(&mut item.path, &to);
    save_positions(d, be);
    refresh(d, be, c);
    Ok(())
}

/// Moves the selected icons' files to [`TRASH`]. Returns how many moved and how many could not.
pub fn trash_selected(d: &mut DeskIcons, be: &ShellBackend, c: &mut Compositor) -> (usize, usize) {
    let (mut done, mut failed) = (0, 0);
    let mut path = Vec::new();
    for dir in ["/home/user/.local", "/home/user/.local/share", "/home/user/.local/share/Trash", TRASH] {
        be.fs_mkdir(z(dir.as_bytes()).as_ptr() as *const c_char);
    }
    for it in d.selected().iter().filter(|it| !it.fixed()) {
        // a free name in the trash: "name", then "name (2)", ...
        let mut ok = false;
        for k in 1..100 {
            path.clear();
            path.extend_from_slice(TRASH.as_bytes());
            path.push(b'/');
            path.extend_from_slice(it.name());
            if k > 1 {
                path.extend_from_slice(alloc::format!(" ({k})").as_bytes());
            }
            let mut e = FsEntry::EMPTY;
            if !be.fs_stat(z(&path).as_ptr() as *const c_char, &mut e) {
                ok = be.fs_rename(z(it.path()).as_ptr() as *const c_char, z(&path).as_ptr() as *const c_char);
                break;
            }
        }
        if ok { done += 1 } else { failed += 1 }
    }
    if done > 0 {
        refresh(d, be, c);
        c.damage_all();
    }
    (done, failed)
}

/// Arrow keys move the focus through the grid; Shift extends the selection. True when it used the key.
pub fn arrow(d: &mut DeskIcons, c: &mut Compositor, key: u32, shift: bool) -> bool {
    use crate::compositor::{KEY_DOWN, KEY_LEFT, KEY_RIGHT, KEY_UP};
    if !d.show || d.n == 0 {
        return false;
    }
    let (rows, _) = grid(d, c);
    let (dc, dr) = match key {
        KEY_UP => (0, -1),
        KEY_DOWN => (0, 1),
        KEY_LEFT => (-1, 0),
        KEY_RIGHT => (1, 0),
        _ => return false,
    };
    let to = if d.sel < 0 {
        (0..d.n).min_by_key(|&i| d.items[i as usize].slot).unwrap_or(0)
    } else {
        // the nearest icon in that direction
        let s = d.items[d.sel as usize].slot;
        let (col, row) = (s / rows, s % rows);
        (0..d.n)
            .filter(|&i| {
                let t = d.items[i as usize].slot;
                let (tc, tr) = (t / rows, t % rows);
                i != d.sel && (tc - col) * dc + (tr - row) * dr > 0
            })
            .min_by_key(|&i| {
                let t = d.items[i as usize].slot;
                let (tc, tr) = (t / rows - col, t % rows - row);
                let along = tc * dc + tr * dr;
                let across = (tc * dr).abs() + (tr * dc).abs();
                along + across * 4
            })
            .unwrap_or(d.sel)
    };
    let m = if shift { d.marked | bit(to) } else { bit(to) };
    set_marked(d, c, m);
    if d.sel >= 0 {
        c.damage_logical(cell(d, c, d.sel));
    }
    d.sel = to;
    c.damage_logical(cell(d, c, to));
    true
}

fn draw_folder(fb: *mut Fb, clip: Rect, r: Rect, col: u32) {
    let tab = Rect::new(r.x, r.y + r.h / 8, r.w * 2 / 5, r.h / 4);
    let body = Rect::new(r.x, r.y + r.h / 4, r.w, r.h * 5 / 8);
    let shade = (col & 0x00FF_FFFF) | 0xB000_0000;
    unsafe {
        ffi::fb_fill_round(fb, clip, tab, r.w / 16 + 1, shade);
        ffi::fb_fill_round(fb, clip, body, r.w / 12 + 1, col);
        ffi::fb_hline(fb, clip, body.x + 2, body.y + body.h / 5, body.w - 4, 0x30FF_FFFF);
    }
}

fn draw_page(fb: *mut Fb, clip: Rect, r: Rect, name: &[u8], ink: u32) {
    let page = Rect::new(r.x + r.w / 6, r.y + r.h / 12, r.w * 2 / 3, r.h * 5 / 6);
    let fold = page.w / 4;
    unsafe {
        ffi::fb_fill_round(fb, clip, page, 3, 0xFFF4_F6FA);
        ffi::fb_fill(fb, clip, Rect::new(page.x + page.w - fold, page.y, fold, fold), 0xFFC9_D1DE);
        for k in 0..3 {
            let y = page.y + page.h / 2 + k * page.h / 9;
            ffi::fb_hline(fb, clip, page.x + page.w / 6, y, page.w * 2 / 3, 0xFFB4_BDCB);
        }
    }
    // the extension, in the accent, says what kind of document it is
    if let Some(dot) = name.iter().rposition(|&b| b == b'.') {
        let mut ext = [0u8; 6];
        let e = &name[dot + 1..];
        let n = e.len().min(4);
        for k in 0..n {
            ext[k] = e[k].to_ascii_uppercase();
        }
        if n > 0 && r.w >= 40 {
            crate::taskbar::text(fb, clip, page.x + 4, page.y + page.h / 6, &ext, ink);
        }
    }
}

fn draw_install(fb: *mut Fb, clip: Rect, r: Rect, accent: u32) {
    let radius = (r.w / 4).max(3);
    unsafe {
        ffi::fb_fill_round(fb, clip, r, radius, accent);
        ffi::fb_fill_round(fb, clip, Rect::new(r.x + 1, r.y + 1, r.w - 2, r.h - 2), (radius - 1).max(0), crate::draw::mix(accent, 0xFF00_0000, 30));
        ffi::fb_fill_round(fb, clip, Rect::new(r.x + 1, r.y + 1, r.w - 2, r.h * 2 / 3), (radius - 1).max(0), accent);
    }
    let cx = r.x + r.w / 2;
    let u = (r.w / 12).max(2);
    let top = r.y + r.h / 5;
    let shaft_h = r.h * 2 / 5;
    unsafe {
        ffi::fb_fill_round(fb, clip, Rect::new(cx - u / 2, top, u, shaft_h), 1, 0xFFFF_FFFF);
        for k in 0..3 {
            let w = u * 4 - k * (u * 4 / 3);
            ffi::fb_fill_round(fb, clip, Rect::new(cx - w / 2, top + shaft_h + k * u / 2, w, u / 2 + 1), 1, 0xFFFF_FFFF);
        }
        ffi::fb_fill_round(fb, clip, Rect::new(r.x + r.w / 4, r.y + r.h * 3 / 4, r.w / 2, u), 1, 0xD0FF_FFFF);
    }
}

/// Draws the grid (the compositor's backdrop layer: over the wallpaper, under the windows).
pub fn draw(d: &DeskIcons, c: &Compositor, fb: *mut Fb, clip: Rect) {
    if !d.show {
        return;
    }
    let th = &c.theme;
    let (isz, _, _) = metrics(d.size);
    let (ox, oy) = if d.gest == G_DRAG { (d.cx - d.px, d.cy - d.py) } else { (0, 0) };
    for i in 0..d.n {
        let mut r = cell(d, c, i);
        let marked = d.is_marked(i);
        if marked {
            r.x += ox;
            r.y += oy;
        }
        if !Rect::new(r.x - 2, r.y - 2, r.w + 4, r.h + 4).overlaps(clip) {
            continue;
        }
        let it = &d.items[i as usize];
        if marked {
            unsafe {
                ffi::fb_fill_round(fb, clip, r, 6, (th.accent & 0x00FF_FFFF) | 0x5000_0000);
                ffi::fb_stroke_round(fb, clip, r, 6, 1, (th.accent & 0x00FF_FFFF) | 0xA000_0000);
            }
        } else if i == d.sel {
            unsafe { ffi::fb_stroke_round(fb, clip, r, 6, 1, (th.accent & 0x00FF_FFFF) | 0xA000_0000) };
        }
        let ic = Rect::new(r.x + (r.w - isz) / 2, r.y + 6, isz, isz);
        match it.kind {
            K_DIR | K_HOME => draw_folder(fb, clip, ic, th.warning),
            K_FILE => draw_page(fb, clip, ic, it.name(), th.accent),
            K_INSTALL => draw_install(fb, clip, ic, th.accent),
            _ => crate::taskbar::draw_app_tile(fb, clip, ic, it.name(), c.tile_radius(isz)),
        }
        let y = ic.y + isz + 6;
        if d.rename == i + 1 {
            // the name being typed, in an edit box with a caret
            let s = cstr(&d.edit);
            let w = unsafe { ffi::shell_text_width(z(s).as_ptr() as *const c_char) };
            let caret = unsafe { ffi::shell_text_width(z(&s[..s.len() - (d.edit_tail as usize).min(s.len())]).as_ptr() as *const c_char) };
            let bw = (w + 12).max(r.w - 4);
            let b = Rect::new((r.x + (r.w - bw) / 2).max(2), y - 3, bw, 22);
            unsafe {
                ffi::fb_fill_round(fb, clip, b, 4, th.surface);
                ffi::fb_stroke_round(fb, clip, b, 4, 1, th.accent);
            }
            crate::taskbar::text(fb, clip, b.x + 6, y, &z(s), th.text);
            unsafe { ffi::fb_vline(fb, clip, b.x + 6 + caret, y, 16, th.text) };
            continue;
        }
        // name: centred, one line, with a shadow so it reads on any wallpaper
        let mut label = [0u8; 96];
        crate::taskbar::ellipsize(&mut label, it.name(), r.w - 6);
        let w = unsafe { ffi::shell_text_width(label.as_ptr() as *const c_char) };
        let x = r.x + (r.w - w) / 2;
        crate::taskbar::text(fb, clip, x + 1, y + 1, &label, 0xA000_0000);
        crate::taskbar::text(fb, clip, x, y, &label, 0xFFFF_FFFF);
    }
    if d.gest == G_BAND {
        let b = band(d);
        unsafe {
            ffi::fb_fill(fb, clip, b, (th.accent & 0x00FF_FFFF) | 0x3000_0000);
            ffi::fb_stroke_round(fb, clip, b, 0, 1, th.accent);
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::desktop::tests::desk;
    use crate::desktop::Desktop;

    fn click(d: &mut Desktop, x: i32, y: i32, t: u32) {
        d.comp.now_ms = t;
        d.pointer(x - d.mx, y - d.my, 0);
        d.pointer(0, 0, 1);
        d.pointer(0, 0, 0);
    }

    #[test]
    fn icons_list_fixed_entries_then_the_desktop_folder() {
        let _g = crate::test_lock();
        let (d, _b) = desk(1280, 720);
        let names: alloc::vec::Vec<&[u8]> = d.icons.items[..d.icons.n as usize].iter().map(|i| i.name()).collect();
        assert_eq!(&names[..2], &[&b"Files"[..], b"Home"]);
        assert!(names.contains(&&b"Welcome.txt"[..]), "the desktop folder's files are icons");
        assert!(d.icons.show);
    }

    #[test]
    fn click_selects_double_click_opens_and_a_key_hides_them() {
        let _g = crate::test_lock();
        let (mut d, _b) = desk(1280, 720);
        for s in [0usize, 1, 2] {
            d.aw[s].close(); // a clear desktop
        }
        let r = super::cell(&d.icons, &d.comp, 1);
        let (x, y) = (r.x + r.w / 2, r.y + r.h / 2);
        click(&mut d, x, y, 10_000);
        assert_eq!(d.icons.sel, 1);
        assert!(!d.aw[crate::desktop::A_FILES].is_open());
        click(&mut d, x, y, 10_200);
        assert!(d.aw[crate::desktop::A_FILES].is_open(), "double click on Home opens Files");
        let cwd = &d.files.cwd;
        assert_eq!(&cwd[..cwd.iter().position(|&b| b == 0).unwrap()], b"/home/user");
        // a click on empty wallpaper clears the selection
        click(&mut d, 1000, 300, 20_000);
        assert_eq!(d.icons.sel, -1);
        crate::config::set(&d.be, "desktop.icons", "0");
        d.settings.changes += 1;
        d.tick(30_000, 9, 41);
        assert!(!d.icons.show);
        assert_eq!(super::hit(&d.icons, &d.comp, x, y), -1);
    }

    fn clear(d: &mut Desktop) {
        for s in [0usize, 1, 2] {
            d.aw[s].close();
        }
        d.comp.focus = 0;
    }
    fn idx(d: &Desktop, name: &[u8]) -> i32 {
        (0..d.icons.n).find(|&i| d.icons.items[i as usize].name() == name).unwrap()
    }
    fn mid(d: &Desktop, i: i32) -> (i32, i32) {
        let r = super::cell(&d.icons, &d.comp, i);
        (r.x + r.w / 2, r.y + r.h / 2)
    }
    fn drag(d: &mut Desktop, from: (i32, i32), to: (i32, i32)) {
        d.comp.now_ms += 1000; // apart from the last press, so it is no double click
        d.pointer(from.0 - d.mx, from.1 - d.my, 0);
        d.pointer(0, 0, 1);
        d.pointer((to.0 - from.0) / 2, (to.1 - from.1) / 2, 1);
        d.pointer(to.0 - d.mx, to.1 - d.my, 1);
        d.pointer(0, 0, 0);
    }
    fn exists(d: &Desktop, p: &str) -> bool {
        let mut e = crate::backend::FsEntry::EMPTY;
        d.be.fs_stat(super::z(p.as_bytes()).as_ptr() as *const core::ffi::c_char, &mut e)
    }

    #[test]
    fn a_box_on_the_wallpaper_selects_what_it_touches_and_ctrl_click_adds() {
        let _g = crate::test_lock();
        let (mut d, _b) = desk(1280, 720);
        clear(&mut d);
        let (a, b) = (mid(&d, 0), mid(&d, 1));
        drag(&mut d, (a.0 + 60, a.1 - 30), (b.0, b.1)); // from the empty right of Files down over Home
        assert_eq!(d.icons.marked, 0b11);
        let w = idx(&d, b"Welcome.txt");
        d.comp.kbd_mods = crate::compositor::MOD_CTRL;
        let p = mid(&d, w);
        click(&mut d, p.0, p.1, 50_000);
        d.comp.kbd_mods = 0;
        assert_eq!(d.icons.marked, 0b11 | 1 << w);
    }

    #[test]
    fn dragging_moves_icons_and_the_spot_survives_a_refresh() {
        let _g = crate::test_lock();
        let (mut d, _b) = desk(1280, 720);
        clear(&mut d);
        let w = idx(&d, b"Welcome.txt");
        let (rows, _) = super::grid(&d.icons, &d.comp);
        let to = super::slot_rect(&d.icons, &d.comp, rows + 2); // column 2, row 3
        let f = mid(&d, w);
        drag(&mut d, f, (to.x + to.w / 2, to.y + to.h / 2));
        assert_eq!(d.icons.items[w as usize].slot, rows + 2);
        // onto another icon: the two swap
        let h = idx(&d, b"Home");
        let home_slot = d.icons.items[h as usize].slot;
        let (f, t) = (mid(&d, w), mid(&d, h));
        drag(&mut d, f, t);
        assert_eq!(d.icons.items[w as usize].slot, home_slot);
        assert_eq!(d.icons.items[h as usize].slot, rows + 2);
        // read back from the positions file
        d.icons.items[w as usize].slot = 0;
        super::refresh(&mut d.icons, &d.be, &d.comp);
        assert_eq!(d.icons.items[idx(&d, b"Welcome.txt") as usize].slot, home_slot);
        assert_eq!(d.icons.items[idx(&d, b"Home") as usize].slot, rows + 2);
    }

    #[test]
    fn f2_renames_and_delete_moves_to_the_trash() {
        let _g = crate::test_lock();
        use crate::compositor::{KEY_DELETE, KEY_ENTER, KEY_ESC, KEY_F1};
        let (mut d, _b) = desk(1280, 720);
        clear(&mut d);
        let w = idx(&d, b"Welcome.txt");
        let p = mid(&d, w);
        click(&mut d, p.0, p.1, 60_000);
        d.comp.focus = 0;
        d.key(KEY_F1 + 1, 0, 0, true);
        assert_eq!(d.icons.rename, w + 1);
        for ch in "Hello".chars() {
            d.key(ch as u32, ch as u32, 0, true); // replaces the stem, keeps ".txt"
        }
        d.key(KEY_ENTER, 0, 0, true);
        assert!(exists(&d, "/home/user/Desktop/Hello.txt"));
        let w = idx(&d, b"Hello.txt");
        d.icons.sel = w;
        d.key(KEY_F1 + 1, 0, 0, true);
        d.key(crate::compositor::KEY_BACKSPACE, 0, 0, true); // clears the stem
        for ch in "Welcome".chars() {
            d.key(ch as u32, ch as u32, 0, true);
        }
        d.key(crate::compositor::KEY_END, 0, 0, true); // caret past ".txt"
        for _ in 0..4 {
            d.key(crate::compositor::KEY_BACKSPACE, 0, 0, true); // drop ".txt"
        }
        for ch in ".md".chars() {
            d.key(ch as u32, ch as u32, 0, true);
        }
        d.key(KEY_ENTER, 0, 0, true);
        assert_eq!(d.icons.rename, 0);
        assert!(exists(&d, "/home/user/Desktop/Welcome.md") && !exists(&d, "/home/user/Desktop/Welcome.txt"));
        // a bad name keeps the editor open; Esc gives up
        let w = idx(&d, b"Welcome.md");
        d.icons.sel = w;
        d.key(KEY_F1 + 1, 0, 0, true);
        d.key(b'/' as u32, b'/' as u32, 0, true);
        d.key(KEY_ENTER, 0, 0, true);
        assert_ne!(d.icons.rename, 0);
        d.key(KEY_ESC, 0, 0, true);
        assert_eq!(d.icons.rename, 0);
        // Files and Home cannot be renamed or trashed
        d.icons.sel = 0;
        d.key(KEY_F1 + 1, 0, 0, true);
        assert_eq!(d.icons.rename, 0);
        d.icons.sel = w;
        d.icons.marked = 1 | 1 << w;
        d.key(KEY_DELETE, 0, 0, true);
        assert!(exists(&d, "/home/user/.local/share/Trash/files/Welcome.md"));
        assert!(!exists(&d, "/home/user/Desktop/Welcome.md"));
        assert_eq!(d.icons.items[0].name(), b"Files");
    }

    #[test]
    fn new_files_in_the_desktop_folder_appear_on_their_own() {
        let _g = crate::test_lock();
        let (mut d, _b) = desk(1280, 720);
        let n = d.icons.n;
        d.tick(100_000, 9, 41);
        assert!(d.be.fs_mkdir(c"/home/user/Desktop/New folder".as_ptr()));
        d.tick(100_500, 9, 41);
        assert_eq!(d.icons.n, n, "not before the poll interval");
        d.tick(102_100, 9, 41);
        assert_eq!(d.icons.n, n + 1);
    }

    #[test]
    fn problems_show_as_a_toast_and_the_bell_opens_the_center() {
        let _g = crate::test_lock();
        use crate::compositor::{KEY_ENTER, KEY_F1};
        let (mut d, _b) = desk(1280, 720);
        clear(&mut d);
        d.tick(200_000, 9, 41);
        assert_eq!(crate::notify::visible_toasts(&d.notify), 0);
        d.icons.sel = idx(&d, b"Welcome.txt");
        d.key(KEY_F1 + 1, 0, 0, true);
        d.key(b'/' as u32, b'/' as u32, 0, true);
        d.key(KEY_ENTER, 0, 0, true);
        assert_eq!(crate::notify::visible_toasts(&d.notify), 1, "a bad name is explained on screen");
        d.key(crate::compositor::KEY_ESC, 0, 0, true);
        d.tick(206_000, 9, 41);
        assert_eq!(crate::notify::visible_toasts(&d.notify), 0, "toasts go away by themselves");
        let b = crate::notify::bell_rect(&d.comp);
        assert!(b.overlaps(crate::taskbar::rect(&d.comp)), "the bell sits in the taskbar");
        click(&mut d, b.x + b.w / 2, b.y + b.h / 2, 207_000);
        assert!(d.notify.center_open);
        assert_eq!(crate::notify::count(&d.notify), 1, "the center keeps it");
        d.key(crate::compositor::KEY_ESC, 0, 0, true);
        assert!(!d.notify.center_open);
    }
}
