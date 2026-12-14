//! Built-in apps: Notepad, LoCmd terminal, Calculator, LoOS Browser, LoOS Store. Logic is safe Rust
//! ([`editor`], [`term`], [`calc`], [`browser`], [`store`]); the `loos_*_frame` functions draw through the C
//! widget toolkit (`src/shell/ui.h`) until it is ported (prompts/shell-rust/PHASE-5).
#![allow(clippy::missing_safety_doc, missing_docs)]

pub mod browser;
pub mod calc;
pub mod editor;
pub mod store;
pub mod term;

use crate::draw::{Rect, Theme};
use crate::ffi::{self, Fb};
use crate::font::ShellFont;
use crate::font_data;
use alloc::boxed::Box;
use alloc::ffi::CString;
use alloc::string::String;
use alloc::vec::Vec;
use core::ffi::{c_char, c_void};

/// Opaque C `ui_ctx`.
#[repr(C)]
pub struct UiCtx {
    _p: [u8; 0],
}

#[repr(C)]
struct FsEntry {
    name: [u8; 64],
    is_dir: bool,
    size: u64,
    mtime: i64,
    attrs: u32,
}

extern "C" {
    fn ui_fb(u: *mut UiCtx) -> *mut Fb;
    fn ui_theme_of(u: *const UiCtx) -> *const Theme;
    fn ui_pointer(u: *const UiCtx, x: *mut i32, y: *mut i32, pressed: *mut bool, wheel: *mut i32);
    fn ui_next_input(u: *mut UiCtx, key: *mut u32, mods: *mut u32, is_char: *mut bool) -> bool;
    fn ui_blur(u: *mut UiCtx);
    fn ui_button(u: *mut UiCtx, r: Rect, label: *const c_char) -> bool;
    fn ui_button_accent(u: *mut UiCtx, r: Rect, label: *const c_char) -> bool;
    fn ui_textfield(u: *mut UiCtx, r: Rect, buf: *mut c_char, cap: usize, caret: *mut i32, placeholder: *const c_char) -> bool;
    fn ui_textfield_id(placeholder: *const c_char, r: Rect) -> u32;
    fn ui_focus(u: *mut UiCtx, id: u32);
    fn ui_focused(u: *const UiCtx, id: u32) -> bool;
    fn ui_take_key(u: *mut UiCtx, key: u32, need_mods: u32) -> bool;
    fn fb_text(fb: *mut Fb, clip: Rect, x: i32, y: i32, s: *const c_char, c: u32) -> i32;
    fn fb_text_ex(fb: *mut Fb, clip: Rect, x: i32, y: i32, s: *const c_char, c: u32, f: ShellFont) -> i32;
    fn shell_text_width(s: *const c_char) -> i32;
    fn shell_text_width_ex(s: *const c_char, f: ShellFont) -> i32;
    fn shell_text_fit(s: *const c_char, max_px: i32) -> i32;
    fn shell_text_index_at(s: *const c_char, x: i32) -> i32;
    fn be_fs_list(b: *const c_void, path: *const c_char, out: *mut FsEntry, max: i32) -> i32;
    fn be_fs_read(b: *const c_void, path: *const c_char, out: *mut c_char, cap: usize) -> i64;
    fn be_fs_write(b: *const c_void, path: *const c_char, data: *const c_char, len: usize) -> bool;
    fn be_fs_mkdir(b: *const c_void, path: *const c_char) -> bool;
    fn be_fs_remove(b: *const c_void, path: *const c_char) -> bool;
    fn be_ps_list(b: *const c_void, out: *mut c_char, cap: usize) -> i32;
}

pub(crate) fn cs(s: &str) -> CString {
    CString::new(s.replace('\0', "")).unwrap_or_default()
}

/// Thin drawing wrapper over one frame's `ui_ctx`.
pub(crate) struct Ui {
    pub(crate) u: *mut UiCtx,
    pub(crate) fb: *mut Fb,
    pub(crate) t: Theme,
    pub(crate) clip: Rect,
}

impl Ui {
    pub(crate) unsafe fn new(u: *mut UiCtx, w: i32, h: i32) -> Self {
        // SAFETY: called from a frame callback with a live ui_ctx.
        let (fb, t) = unsafe { (ui_fb(u), *ui_theme_of(u)) };
        Ui { u, fb, t, clip: Rect::new(0, 0, w, h) }
    }
    pub(crate) fn fill(&self, r: Rect, c: u32) {
        // SAFETY: fb belongs to the live ui_ctx.
        unsafe { ffi::fb_fill(self.fb, self.clip, r, c) }
    }
    pub(crate) fn frame(&self, r: Rect, c: u32) {
        // SAFETY: fb belongs to the live ui_ctx.
        unsafe { ffi::fb_frame(self.fb, self.clip, r, c) }
    }
    pub(crate) fn round(&self, r: Rect, rad: i32, c: u32) {
        // SAFETY: as above.
        unsafe { ffi::fb_fill_round(self.fb, self.clip, r, rad, c) }
    }
    pub(crate) fn text(&self, x: i32, y: i32, s: &str, c: u32) -> i32 {
        let s = cs(s);
        // SAFETY: as above; s is NUL-terminated.
        unsafe { fb_text(self.fb, self.clip, x, y, s.as_ptr(), c) }
    }
    /// Draw text at a logical size (`bold` selects the semibold face).
    pub(crate) fn text_sized(&self, x: i32, y: i32, s: &str, c: u32, size: i32, bold: bool) -> i32 {
        let s = cs(s);
        let f = face(size, bold);
        // SAFETY: fb belongs to the live ui_ctx; s is NUL-terminated.
        unsafe { fb_text_ex(self.fb, self.clip, x, y, s.as_ptr(), c, f) }
    }
    pub(crate) fn width(s: &str) -> i32 {
        // SAFETY: NUL-terminated.
        unsafe { shell_text_width(cs(s).as_ptr()) }
    }
    /// Width of text at a logical size and weight.
    pub(crate) fn width_sized(s: &str, size: i32, bold: bool) -> i32 {
        let s = cs(s);
        let f = face(size, bold);
        // SAFETY: NUL-terminated.
        unsafe { shell_text_width_ex(s.as_ptr(), f) }
    }
    /// Number of bytes of `s` that fit in `max_px`.
    pub(crate) fn fit(s: &str, max_px: i32) -> usize {
        let s = cs(s);
        // SAFETY: NUL-terminated.
        unsafe { shell_text_fit(s.as_ptr(), max_px.max(0)) as usize }
    }
    pub(crate) fn index_at(s: &str, x: i32) -> usize {
        // SAFETY: NUL-terminated.
        unsafe { shell_text_index_at(cs(s).as_ptr(), x) as usize }
    }
    pub(crate) fn button(&self, r: Rect, label: &str, accent: bool) -> bool {
        let l = cs(label);
        // SAFETY: live ui_ctx, NUL-terminated label.
        unsafe { if accent { ui_button_accent(self.u, r, l.as_ptr()) } else { ui_button(self.u, r, l.as_ptr()) } }
    }
    pub(crate) fn pointer(&self) -> (i32, i32, bool, i32) {
        let (mut x, mut y, mut p, mut w) = (0, 0, false, 0);
        // SAFETY: live ui_ctx.
        unsafe { ui_pointer(self.u, &mut x, &mut y, &mut p, &mut w) };
        (x, y, p, w)
    }
    /// Next queued input: (key or char, mods, is_char).
    pub(crate) fn input(&self) -> Option<(u32, u32, bool)> {
        let (mut k, mut m, mut c) = (0, 0, false);
        // SAFETY: live ui_ctx.
        unsafe { ui_next_input(self.u, &mut k, &mut m, &mut c) }.then_some((k, m, c))
    }
    pub(crate) fn blur(&self) {
        // SAFETY: live ui_ctx.
        unsafe { ui_blur(self.u) }
    }
    /// Whether the left button is held and the frame time in ms (drag selection, double clicks).
    pub(crate) fn mouse_down(&self) -> (bool, u32) {
        // SAFETY: the apps' UiCtx is the shell's `ui::UiCtx` seen opaquely; it is live for this frame.
        let u = unsafe { &*(self.u as *const crate::ui::UiCtx) };
        (u.down, u.now_ms)
    }
    pub(crate) fn focus(&self, id: u32) {
        // SAFETY: live ui_ctx.
        unsafe { ui_focus(self.u, id) }
    }
    pub(crate) fn focused(&self, id: u32) -> bool {
        // SAFETY: live ui_ctx.
        unsafe { ui_focused(self.u, id) }
    }
    /// Pop a keyboard shortcut (lowercase key + required modifiers).
    pub(crate) fn take_key(&self, key: u32, need_mods: u32) -> bool {
        // SAFETY: live ui_ctx.
        unsafe { ui_take_key(self.u, key, need_mods) }
    }
    pub(crate) fn textfield_id(placeholder: &str, r: Rect) -> u32 {
        let p = cs(placeholder);
        // SAFETY: NUL-terminated placeholder.
        unsafe { ui_textfield_id(p.as_ptr(), r) }
    }
    /// Draw an editable single-line field; `buf` must stay NUL-terminated.
    pub(crate) fn textfield(&self, r: Rect, buf: &mut [u8], caret: &mut i32, placeholder: &str) -> bool {
        let p = cs(placeholder);
        // SAFETY: buf has stated capacity and is NUL-terminated by the caller; live ui_ctx.
        unsafe { ui_textfield(self.u, r, buf.as_mut_ptr().cast(), buf.len(), caret, p.as_ptr()) }
    }
}

fn face(size: i32, bold: bool) -> ShellFont {
    let face = if bold { core::ptr::addr_of!(font_data::loos_font_semibold) } else { core::ptr::addr_of!(font_data::loos_font_regular) };
    ShellFont { face, size }
}

/// `shell_backend` seen through the `be_*` C wrappers.
pub(crate) struct BeHost(pub(crate) *const c_void);

impl term::Host for BeHost {
    fn list(&self, path: &str) -> Option<Vec<(String, bool, u64)>> {
        let mut buf: Vec<FsEntry> = (0..256).map(|_| FsEntry { name: [0; 64], is_dir: false, size: 0, mtime: 0, attrs: 0 }).collect();
        // SAFETY: buf holds 256 entries; backend pointer is the desktop's.
        let n = unsafe { be_fs_list(self.0, cs(path).as_ptr(), buf.as_mut_ptr(), 256) };
        (n >= 0).then(|| {
            buf.iter().take(n as usize).map(|e| {
                let len = e.name.iter().position(|&b| b == 0).unwrap_or(64);
                (String::from_utf8_lossy(&e.name[..len]).into_owned(), e.is_dir, e.size)
            }).collect()
        })
    }
    fn read(&self, path: &str) -> Option<Vec<u8>> {
        let mut buf = alloc::vec![0u8; 65536];
        // SAFETY: buf has its stated capacity.
        let n = unsafe { be_fs_read(self.0, cs(path).as_ptr(), buf.as_mut_ptr().cast(), buf.len()) };
        (n >= 0).then(|| {
            buf.truncate(n as usize);
            buf
        })
    }
    fn write(&self, path: &str, data: &[u8]) -> bool {
        // SAFETY: data slice is valid for its length.
        unsafe { be_fs_write(self.0, cs(path).as_ptr(), data.as_ptr().cast(), data.len()) }
    }
    fn mkdir(&self, path: &str) -> bool {
        // SAFETY: NUL-terminated path.
        unsafe { be_fs_mkdir(self.0, cs(path).as_ptr()) }
    }
    fn remove(&self, path: &str) -> bool {
        // SAFETY: NUL-terminated path.
        unsafe { be_fs_remove(self.0, cs(path).as_ptr()) }
    }
    fn processes(&self) -> String {
        let mut buf = alloc::vec![0u8; 8192];
        // SAFETY: buf has its stated capacity.
        unsafe { be_ps_list(self.0, buf.as_mut_ptr().cast(), buf.len()) };
        let len = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
        String::from_utf8_lossy(&buf[..len]).into_owned()
    }
}

pub(crate) const MOD_CTRL: u32 = 2;
const LINE: i32 = 20;

// ---------------------------------------------------------------- Notepad

/// Notepad state.
pub struct Notepad {
    be: BeHost,
    ed: editor::Editor,
    path: [u8; 160],
    path_caret: i32,
    focus_text: bool,
    status: String,
    /// The bar under the toolbar: 0 none, [`BAR_FIND`] or [`BAR_GOTO`].
    bar: u8,
    bar_buf: [u8; 64],
    bar_caret: i32,
    last_click: u32,
    dragging: bool,
    /// Line-number gutter (F6).
    numbers: bool,
}

const BAR_FIND: u8 = 1;
const BAR_GOTO: u8 = 2;
const BAR_REPLACE: u8 = 3;

/// The line-comment leader for a file by extension (Ctrl+/); `# ` for anything unknown.
pub(crate) fn comment_prefix(path: &str) -> &'static str {
    match path.rsplit('.').next().map(|e| e.to_ascii_lowercase()).as_deref() {
        Some("rs" | "c" | "h" | "cpp" | "hpp" | "cc" | "js" | "ts" | "java" | "go" | "swift" | "cs" | "css") => "// ",
        Some("sql" | "lua" | "hs") => "-- ",
        Some("ini" | "asm") => "; ",
        Some("bat" | "cmd") => "REM ",
        _ => "# ",
    }
}

#[no_mangle]
pub extern "C" fn loos_notepad_new(be: *const c_void, path: *const c_char) -> *mut Notepad {
    let mut n = Box::new(Notepad { be: BeHost(be), ed: editor::Editor::default(), path: [0; 160], path_caret: 0, focus_text: true, status: String::new(), bar: 0, bar_buf: [0; 64], bar_caret: 0, last_click: 0, dragging: false, numbers: false });
    if !path.is_null() {
        // SAFETY: caller passes a NUL-terminated path.
        let p = unsafe { core::ffi::CStr::from_ptr(path) }.to_bytes();
        let k = p.len().min(159);
        n.path[..k].copy_from_slice(&p[..k]);
        n.path_caret = k as i32;
        n.open();
    }
    Box::into_raw(n)
}

/// Loads `path` (NUL-terminated) into an existing Notepad.
#[no_mangle]
pub unsafe extern "C" fn loos_notepad_open_path(app: *mut Notepad, path: *const c_char) {
    // SAFETY: app is from loos_notepad_new; path is NUL-terminated.
    let (n, p) = unsafe { (&mut *app, core::ffi::CStr::from_ptr(path).to_bytes()) };
    let k = p.len().min(159);
    n.path = [0; 160];
    n.path[..k].copy_from_slice(&p[..k]);
    n.path_caret = k as i32;
    n.open();
}

impl Notepad {
    fn path_str(&self) -> String {
        let len = self.path.iter().position(|&b| b == 0).unwrap_or(0);
        let p = String::from_utf8_lossy(&self.path[..len]).into_owned();
        if p.len() >= 2 && p.as_bytes()[1] == b':' { loos_vfs::winpath::to_loos(&p).unwrap_or(p) } else { p }
    }
    fn open(&mut self) {
        let p = self.path_str();
        match term::Host::read(&self.be, &p) {
            Some(d) => { self.ed.load(&d); self.status = alloc::format!("Opened {}", p); }
            None => self.status = alloc::format!("Cannot open {}", p),
        }
    }
    fn save(&mut self) {
        let p = self.path_str();
        if term::Host::write(&self.be, &p, self.ed.text().as_bytes()) {
            self.ed.dirty = false;
            self.status = alloc::format!("Saved {}", p);
        } else {
            self.status = alloc::format!("Cannot save {} (folder missing, read-only or too large)", p);
        }
    }
}

impl Notepad {
    fn bar_text(&self) -> String {
        let len = self.bar_buf.iter().position(|&b| b == 0).unwrap_or(0);
        String::from_utf8_lossy(&self.bar_buf[..len]).into_owned()
    }
    fn open_bar(&mut self, which: u8) {
        self.bar = which;
        if which == BAR_FIND {
            if let Some(sel) = self.ed.selected_text().filter(|s| !s.contains('\n') && s.len() < 63) {
                self.bar_buf = [0; 64];
                self.bar_buf[..sel.len()].copy_from_slice(sel.as_bytes());
            }
        } else {
            self.bar_buf = [0; 64];
        }
        self.bar_caret = self.bar_buf.iter().position(|&b| b == 0).unwrap_or(0) as i32;
    }
    fn find(&mut self) {
        let q = self.bar_text();
        self.status = if self.ed.find_next(&q) { String::new() } else { alloc::format!("Cannot find \"{q}\"") };
    }
    /// Keyboard shortcuts of the text area; false when `k` is not one.
    fn shortcut(&mut self, k: u32, mods: u32, page: usize) -> bool {
        use editor::mods::SHIFT;
        let k = if (b'A' as u32..=b'Z' as u32).contains(&k) { k + 32 } else { k };
        let ch = char::from_u32(k).unwrap_or('\0');
        if mods & MOD_CTRL == 0 {
            match k {
                _ if k == crate::compositor::KEY_F1 + 5 => {
                    self.numbers = !self.numbers;
                    self.status = if self.numbers { "Line numbers on (F6)" } else { "Line numbers off (F6)" }.into();
                }
                _ if k == crate::compositor::KEY_F1 + 6 => self.ed.title_case(),
                _ if k == crate::compositor::KEY_F1 + 7 => {
                    let n = self.ed.dedupe_lines();
                    self.status = alloc::format!("Removed {n} duplicate line(s)");
                }
                _ if k == crate::compositor::KEY_F1 + 8 => self.ed.sort_lines(),
                _ if k == crate::compositor::KEY_F1 + 9 => self.ed.reverse_lines(),
                crate::compositor::KEY_INSERT => {
                    self.ed.overwrite = !self.ed.overwrite;
                }
                _ if k == crate::compositor::KEY_F1 + 2 => {
                    if self.bar_text().is_empty() { self.open_bar(BAR_FIND) } else { self.find() }
                }
                _ => return false,
            }
            return true;
        }
        match ch {
            's' => self.save(),
            'a' => self.ed.select_all(),
            'c' => {
                let text = self.ed.selected_text().unwrap_or_else(|| alloc::format!("{}\n", self.ed.lines[self.ed.row]));
                crate::clipboard::set(text.as_bytes());
                self.status = "Copied".into();
            }
            'x' => {
                let text = self.ed.cut();
                crate::clipboard::set(text.as_bytes());
            }
            'v' => {
                let text = crate::clipboard::get().unwrap_or_default();
                let text: String = String::from_utf8_lossy(&text).chars().filter(|&c| !c.is_control() || c == '\n' || c == '\t').collect();
                self.ed.paste(&text);
            }
            'z' if mods & SHIFT != 0 => { self.ed.redo(); }
            'z' => { if !self.ed.undo() { self.status = "Nothing to undo".into() } }
            'y' => { self.ed.redo(); }
            'd' => self.ed.duplicate_line(),
            'k' if mods & SHIFT != 0 => self.ed.delete_lines(),
            'l' => self.ed.select_line(),
            'u' => self.ed.change_case(mods & SHIFT != 0),
            'j' => self.ed.join_lines(),
            'f' => self.open_bar(BAR_FIND),
            'g' => self.open_bar(BAR_GOTO),
            'h' => self.open_bar(BAR_REPLACE),
            '/' => { let p = comment_prefix(&self.path_str()); self.ed.toggle_comment(p) }
            't' => {
                let n = self.ed.trim_trailing();
                self.status = alloc::format!("Trimmed {n} trailing space(s)");
            }
            'b' => if !self.ed.goto_matching() { self.status = "No matching bracket".into() },
            '\r' => self.ed.open_line(mods & SHIFT == 0),
            'n' => { self.ed = editor::Editor::default(); self.status = "New document".into() }
            'o' => { self.focus_text = true; self.status = "Type a path and press Enter".into() }
            _ => {
                if mods & crate::compositor::MOD_ALT == 0 && matches!(k, editor::key::LEFT | editor::key::RIGHT | editor::key::HOME | editor::key::END | editor::key::BACKSPACE | editor::key::DELETE | editor::key::UP | editor::key::DOWN) {
                    self.ed.key_mods(k, mods, page);
                    return true;
                }
                return false;
            }
        }
        true
    }
}

#[no_mangle]
pub unsafe extern "C" fn loos_notepad_frame(app: *mut c_void, u: *mut UiCtx, w: i32, h: i32) {
    // SAFETY: app is a Notepad from loos_notepad_new; u is live for this frame.
    let (n, ui) = unsafe { (&mut *(app as *mut Notepad), Ui::new(u, w, h)) };
    let t = ui.t;
    ui.fill(ui.clip, t.surface);
    /* toolbar */
    let field = Rect::new(8, 8, w - 8 - 3 * 76 - 8, 28);
    let ph = cs("File path, e.g. /home/user/notes.txt");
    let (mx, my, pressed, wheel) = ui.pointer();
    let (down, now) = ui.mouse_down();
    if pressed && field.y + field.h > my { n.focus_text = true }
    if n.focus_text && n.bar == 0 { ui.focus(Ui::textfield_id("File path, e.g. /home/user/notes.txt", field)) }
    // SAFETY: path buffer is 160 bytes, NUL-terminated.
    if unsafe { ui_textfield(u, field, n.path.as_mut_ptr().cast(), n.path.len(), &mut n.path_caret, ph.as_ptr()) } { n.open(); n.focus_text = false; ui.blur() }
    let bx = field.x + field.w + 8;
    if ui.button(Rect::new(bx, 8, 70, 28), "Open", false) { n.open() }
    if ui.button(Rect::new(bx + 76, 8, 70, 28), "Save", true) { n.save() }
    if ui.button(Rect::new(bx + 152, 8, 70, 28), "New", false) { n.ed = editor::Editor::default(); n.status = "New document".into() }
    /* find / go to line bar */
    let mut top = 44;
    if n.bar != 0 {
        let label = match n.bar { BAR_FIND => "Find:", BAR_REPLACE => "Replace:", _ => "Go to line:" };
        ui.text(12, top + 5, label, t.text_dim);
        let lw = Ui::width(label) + 20;
        let ph = match n.bar { BAR_FIND => "Text to find (Enter or F3: next)", BAR_REPLACE => "old => new (Enter replaces all)", _ => "Line number" };
        let fr = Rect::new(lw, top, 260, 28);
        ui.focus(Ui::textfield_id(ph, fr));
        n.focus_text = false;
        if ui.textfield(fr, &mut n.bar_buf, &mut n.bar_caret, ph) {
            if n.bar == BAR_FIND {
                n.find();
            } else if n.bar == BAR_REPLACE {
                let q = n.bar_text();
                n.status = match q.split_once("=>") {
                    Some((a, b)) => alloc::format!("Replaced {} occurrence(s)", n.ed.replace_all(a.trim(), b.trim())),
                    None => "Type: old => new".into(),
                };
            } else {
                match n.bar_text().trim().parse::<usize>() {
                    Ok(l) => { n.ed.goto_line(l); n.bar = 0; }
                    Err(_) => n.status = "Type a line number".into(),
                }
            }
        }
        if n.bar == BAR_FIND && ui.button(Rect::new(lw + 268, top, 70, 28), "Next", false) { n.find() }
        if ui.button(Rect::new(lw + 344, top, 70, 28), "Close", false) || ui.take_key(27, 0) { n.bar = 0; ui.blur() }
        top += 36;
    }
    /* text area */
    let area = Rect::new(0, top, w, h - top - 26);
    ui.fill(area, t.surface_hi);
    let page = (area.h / LINE).max(1) as usize;
    // the gutter widens with the line count; text starts after it
    let gutter = if n.numbers { Ui::width(&alloc::format!("{}", n.ed.lines.len())) + 18 } else { 0 };
    let tx = 12 + gutter;
    let in_area = area.y <= my && my < area.y + area.h;
    let pos_at = |ed: &editor::Editor| {
        let row = ((ed.top as i32 + (my - area.y - 6) / LINE).max(0) as usize).min(ed.lines.len() - 1);
        (row, Ui::index_at(&ed.lines[row], mx - tx))
    };
    if pressed && in_area {
        n.focus_text = false;
        n.bar = 0;
        ui.blur();
        let (row, col) = pos_at(&n.ed);
        let shift = unsafe { (*(u as *const crate::ui::UiCtx)).mods } & editor::mods::SHIFT != 0;
        if shift {
            // Shift+click extends the selection
            n.ed.anchor.get_or_insert((n.ed.row, n.ed.col));
        } else {
            n.ed.anchor = Some((row, col));
        }
        (n.ed.row, n.ed.col) = (row, col);
        if now.wrapping_sub(n.last_click) < 400 {
            n.ed.select_word(); // double click
            n.last_click = 0;
        } else {
            n.last_click = now;
            n.dragging = true;
        }
    } else if n.dragging && down {
        (n.ed.row, n.ed.col) = pos_at(&n.ed);
        n.ed.scroll_to_caret(page);
    } else if !down {
        n.dragging = false;
    }
    if wheel != 0 && in_area {
        n.ed.top = (n.ed.top as i32 - wheel * 3).clamp(0, n.ed.lines.len() as i32 - 1) as usize;
    }
    while let Some((k, mods, is_char)) = ui.input() {
        if n.focus_text { continue }
        if !is_char && n.shortcut(k, mods, page) {
        } else if is_char {
            if mods & MOD_CTRL != 0 { continue }
            if let Some(c) = char::from_u32(k).filter(|c| !c.is_control()) { n.ed.insert(c) }
        } else {
            n.ed.key_mods(k, mods, page);
        }
        n.ed.scroll_to_caret(page);
    }
    let sel = n.ed.selection();
    // the bracket at the caret and its partner are lit
    let matching = n.ed.matching_bracket();
    let bracket_here = matching.map(|_| {
        let l = &n.ed.lines[n.ed.row];
        let at = if l[n.ed.col..].starts_with(|c| "()[]{}".contains(c)) { n.ed.col } else { n.ed.col - 1 };
        (n.ed.row, at)
    });
    for (i, line) in n.ed.lines.iter().enumerate().skip(n.ed.top).take(page) {
        let y = area.y + 6 + (i - n.ed.top) as i32 * LINE;
        if let Some(((r0, c0), (r1, c1))) = sel.filter(|s| s.0 .0 <= i && i <= s.1 .0) {
            let a = if i == r0 { c0 } else { 0 };
            let b = if i == r1 { c1 } else { line.len() };
            let (x0, x1) = (tx + Ui::width(&line[..a]), tx + Ui::width(&line[..b]) + if i < r1 { 6 } else { 0 });
            ui.fill(Rect::new(x0, y - 2, (x1 - x0).max(0), LINE), crate::draw::mix(t.surface_hi, t.accent, 90));
        }
        if i == n.ed.row && sel.is_none() {
            ui.fill(Rect::new(gutter, y - 2, w - gutter, LINE), crate::draw::mix(t.surface_hi, t.text, 14)); // current line
        }
        if n.numbers {
            let num = alloc::format!("{}", i + 1);
            ui.text(gutter - 10 - Ui::width(&num), y, &num, if i == n.ed.row { t.text } else { t.text_dim });
        }
        for (_, c) in [matching, bracket_here].into_iter().flatten().filter(|m| m.0 == i) {
            let bx = tx + Ui::width(&line[..c]);
            ui.fill(Rect::new(bx, y - 2, Ui::width(&line[c..c + 1]).max(6), LINE), crate::draw::mix(t.surface_hi, t.accent, 70));
        }
        ui.text(tx, y, line, t.text);
        if i == n.ed.row && !n.focus_text {
            let cx = tx + Ui::width(&line[..n.ed.col]);
            ui.fill(Rect::new(cx, y, if n.ed.overwrite { 8 } else { 2 }, 16), t.accent);
        }
    }
    /* status bar */
    let sb = Rect::new(0, h - 26, w, 26);
    ui.fill(sb, t.surface);
    let selinfo = n.ed.selected_text().map_or(String::new(), |s| alloc::format!(" ({} selected)", s.chars().count()));
    let st = alloc::format!(
        "Ln {}, Col {}{}   {} lines, {} words, {} chars   {}   {}   UTF-8   {}",
        n.ed.row + 1,
        n.ed.lines[n.ed.row][..n.ed.col].chars().count() + 1,
        selinfo,
        n.ed.lines.len(),
        n.ed.words(),
        n.ed.chars(),
        if n.ed.overwrite { "OVR" } else { "INS" },
        if n.ed.dirty { "Modified" } else { "Saved" },
        n.status
    );
    ui.text(12, sb.y + 5, &st, t.text_dim);
}

// ---------------------------------------------------------------- LoCmd

/// Terminal window state.
pub struct Terminal {
    be: BeHost,
    t: term::Term,
    scroll: i32,
}

#[no_mangle]
pub extern "C" fn loos_term_new(be: *const c_void) -> *mut Terminal {
    Box::into_raw(Box::new(Terminal { be: BeHost(be), t: term::Term::new("/home/user"), scroll: 0 }))
}

/// True once the user typed EXIT (the host closes the window and resets this).
#[no_mangle]
pub unsafe extern "C" fn loos_term_take_exit(app: *mut c_void) -> bool {
    // SAFETY: app is a Terminal.
    let t = unsafe { &mut *(app as *mut Terminal) };
    core::mem::take(&mut t.t.exit)
}

#[no_mangle]
pub unsafe extern "C" fn loos_term_frame(app: *mut c_void, u: *mut UiCtx, w: i32, h: i32) {
    // SAFETY: app is a Terminal from loos_term_new; u is live for this frame.
    let (s, ui) = unsafe { (&mut *(app as *mut Terminal), Ui::new(u, w, h)) };
    const BG: u32 = 0xFF0C0C0C;
    const FG: u32 = 0xFFCCCCCC;
    ui.fill(ui.clip, BG);
    let (_, _, _, wheel) = ui.pointer();
    s.scroll = (s.scroll + wheel * 3).max(0);
    let rows = ((h - 12) / LINE).max(1) as usize;
    while let Some((k, mods, is_char)) = ui.input() {
        let ctrl = mods & MOD_CTRL != 0;
        match k {
            editor::key::PGUP if !is_char => { s.scroll += rows as i32 - 1; continue }
            editor::key::PGDN if !is_char => { s.scroll = (s.scroll - rows as i32 + 1).max(0); continue }
            _ => {}
        }
        s.scroll = 0;
        if is_char {
            if ctrl { continue }
            if let Some(c) = char::from_u32(k).filter(|c| !c.is_control()) { s.t.type_char(c) }
            continue;
        }
        let k = if (b'A' as u32..=b'Z' as u32).contains(&k) { k + 32 } else { k };
        if ctrl && k == b'v' as u32 {
            let text = crate::clipboard::get().unwrap_or_default();
            s.t.paste(&String::from_utf8_lossy(&text));
            continue;
        }
        match k {
            editor::key::ENTER => s.t.enter(&s.be),
            editor::key::UP => s.t.recall(-1),
            editor::key::DOWN => s.t.recall(1),
            _ => { s.t.edit_key(k, ctrl, &s.be); }
        }
    }
    let total = s.t.out.len() + 1;
    s.scroll = s.scroll.min(total.saturating_sub(rows) as i32);
    let first = total.saturating_sub(rows + s.scroll as usize);
    let mut y = 6;
    for line in s.t.out.iter().skip(first).take(rows) {
        ui.text(8, y, line, FG);
        y += LINE;
    }
    if first + rows >= total {
        let p = s.t.prompt() + &s.t.input;
        ui.text(8, y, &p, 0xFFFFFFFF);
        let x = 8 + Ui::width(&(s.t.prompt() + &s.t.input[..s.t.caret]));
        ui.fill(Rect::new(x + 1, y + 13, 9, 2), FG);                       /* underline caret */
    }
}

// ---------------------------------------------------------------- Calculator

/// Calculator state.
pub struct Calculator {
    expr: String,
    result: String,
    /// The last finished sums ("12+3 = 15"), newest first, shown above the display.
    history: Vec<String>,
    /// Last finished value (the `ans` name).
    ans: i128,
    /// Memory register (MC/MR/M+/M-).
    mem: i128,
    has_mem: bool,
    /// Thousands separators in the result (Ctrl+G).
    grouped: bool,
    /// Hex/binary/octal line for whole results (Ctrl+H).
    radix: bool,
    /// Where Up/Down are in `history`.
    hist_pos: usize,
}

#[no_mangle]
pub extern "C" fn loos_calc_new() -> *mut Calculator {
    Box::into_raw(Box::new(Calculator { expr: String::new(), result: "0".into(), history: Vec::new(), ans: 0, mem: 0, has_mem: false, grouped: false, radix: false, hist_pos: 0 }))
}

const CALC_HISTORY: usize = 8;

impl Calculator {
    /// Value of the entry (the expression, else the shown result), or `None` when it does not evaluate.
    fn value(&self) -> Option<i128> {
        let e = if self.expr.is_empty() { self.result.as_str() } else { self.expr.as_str() };
        calc::eval_with(e, self.ans).ok()
    }
    fn show(&self, v: i128) -> String {
        if self.grouped { calc::format_grouped(v) } else { calc::format(v) }
    }
    fn press(&mut self, k: &str) {
        match k {
            "C" => { self.expr.clear(); self.result = "0".into(); self.hist_pos = 0; }
            "\u{232b}" => { self.expr.pop(); }
            "=" => {
                self.result = match calc::eval_with(&self.expr, self.ans) {
                    Ok(v) => {
                        let r = calc::format(v);
                        if self.expr != r {
                            self.history.insert(0, alloc::format!("{} = {}", self.expr, r));
                            self.history.truncate(CALC_HISTORY);
                        }
                        self.ans = v;
                        self.hist_pos = 0;
                        self.expr = r.clone();
                        self.show(v)
                    }
                    Err(calc::CalcError::DivZero) => "Cannot divide by zero".into(),
                    Err(calc::CalcError::Overflow) => "Result too large".into(),
                    Err(_) => "Invalid input".into(),
                };
            }
            "\u{b1}" => self.expr = alloc::format!("-({})", self.expr),
            "CE" => self.expr.clear(),
            // one-key functions wrap the entry and finish the sum, as on a pocket calculator
            "\u{221a}" => { self.expr = alloc::format!("sqrt({})", self.expr); self.press("=") }
            "x\u{b2}" => { self.expr = alloc::format!("({})^2", self.expr); self.press("=") }
            "1/x" => { self.expr = alloc::format!("1/({})", self.expr); self.press("=") }
            "n!" => { self.expr = alloc::format!("({})!", self.expr); self.press("=") }
            "MC" => { self.mem = 0; self.has_mem = false; }
            "MR" if self.has_mem => self.expr.push_str(&calc::format(self.mem)),
            "M+" | "M-" => if let Some(v) = self.value() {
                self.mem = if k == "M+" { self.mem.saturating_add(v) } else { self.mem.saturating_sub(v) };
                self.has_mem = true;
            },
            "MR" => {}
            k => self.expr.push_str(k),
        }
    }
    /// Up/Down: steps through the finished sums, putting each one's expression back to edit.
    fn recall(&mut self, older: bool) {
        if self.history.is_empty() { return }
        self.hist_pos = if older { (self.hist_pos + 1).min(self.history.len()) } else { self.hist_pos.saturating_sub(1) };
        if self.hist_pos > 0 {
            self.expr = self.history[self.hist_pos - 1].split(" = ").next().unwrap_or("").into();
        }
    }
}

#[no_mangle]
pub unsafe extern "C" fn loos_calc_frame(app: *mut c_void, u: *mut UiCtx, w: i32, h: i32) {
    // SAFETY: app is a Calculator from loos_calc_new; u is live for this frame.
    let (c, ui) = unsafe { (&mut *(app as *mut Calculator), Ui::new(u, w, h)) };
    let t = ui.t;
    ui.fill(ui.clip, t.surface);
    while let Some((k, mods, is_char)) = ui.input() {
        if !is_char && mods & MOD_CTRL != 0 {
            match k | 0x20 {
                0x63 if mods & editor::mods::SHIFT != 0 => crate::clipboard::set(c.expr.as_bytes()), // Ctrl+Shift+C: the sum
                0x63 => crate::clipboard::set(c.result.replace(',', "").as_bytes()),                  // Ctrl+C: the result
                0x76 => {
                    // Ctrl+V: the clipboard's digits and operators
                    let text = crate::clipboard::get().unwrap_or_default();
                    c.expr.extend(text.iter().map(|&b| b as char).filter(|ch| "0123456789+-*/%().^!;".contains(*ch)));
                }
                0x67 => { c.grouped = !c.grouped; c.press("=") }  // Ctrl+G: 1,234
                0x68 => c.radix = !c.radix,                       // Ctrl+H: hex/bin/oct line
                0x6c => c.press("MC"),                            // Ctrl+L, Ctrl+R, Ctrl+P, Ctrl+Q: the memory keys
                0x72 => c.press("MR"),
                0x70 => c.press("M+"),
                0x71 => c.press("M-"),
                _ => {}
            }
            continue;
        }
        match (is_char, k) {
            (true, k) => match char::from_u32(k) {
                Some(ch @ ('0'..='9' | '+' | '-' | '*' | '/' | '%' | '(' | ')' | '.' | '^' | '!' | ';')) => c.expr.push(ch),
                Some('=') => c.press("="),
                Some('r') => c.press("\u{221a}"),
                Some('@') => c.press("x\u{b2}"),
                Some('p') => c.expr.push_str("pi"),
                Some('a') => c.expr.push_str("ans"),
                _ => {}
            },
            (false, editor::key::ENTER) => c.press("="),
            (false, editor::key::BACKSPACE) => c.press("\u{232b}"),
            (false, 27) => c.press("C"),
            (false, editor::key::DELETE) => c.press("CE"),
            (false, editor::key::UP) => c.recall(true),
            (false, editor::key::DOWN) => c.recall(false),
            (false, k) if k == crate::compositor::KEY_F1 + 8 => c.press("\u{b1}"), // F9 negates, as on Windows
            _ => {}
        }
    }
    let disp = Rect::new(12, 12, w - 24, 76);
    ui.round(disp, 8, t.surface_hi);
    // right after "=", the top line shows the finished sum ("12+3 = 15") instead of repeating the result
    let e = match c.history.first() {
        Some(last) if c.expr == c.result.replace(',', "") && c.hist_pos == 0 => last.as_str(),
        _ if c.expr.is_empty() => "0",
        _ => &c.expr,
    };
    ui.text(disp.x + disp.w - 12 - Ui::width(e), disp.y + 12, e, t.text_dim);
    ui.text(disp.x + disp.w - 12 - Ui::width(&c.result), disp.y + 44, &c.result, t.text);
    if c.has_mem { ui.text(disp.x + 10, disp.y + 12, "M", t.accent); }
    let mut top = disp.y + disp.h + 4;
    if c.radix {
        let line = c.value().and_then(calc::radix).unwrap_or_else(|| "Hex / bin / oct: whole numbers only".into());
        ui.text(14, top, &line, t.text_dim);
        top += 22;
    }
    const KEYS: [&str; 28] = [
        "MC", "MR", "M+", "M-", "\u{221a}", "x\u{b2}", "1/x", "n!",
        "C", "(", ")", "/", "7", "8", "9", "*", "4", "5", "6", "-", "1", "2", "3", "+", "\u{b1}", "0", ".", "=",
    ];
    let (gx, gy) = (12, top + 8);
    let (bw, bh) = ((w - 24 - 3 * 6) / 4, ((h - gy - 12 - 6 * 6) / 7).max(24));
    for (i, k) in KEYS.iter().enumerate() {
        let r = Rect::new(gx + (i as i32 % 4) * (bw + 6), gy + (i as i32 / 4) * (bh + 6), bw, bh);
        if ui.button(r, k, *k == "=") { c.press(k) }
    }
}

#[cfg(test)]
mod notepad_tests {
    use super::*;

    #[test]
    fn comment_leaders_follow_the_extension() {
        assert_eq!(comment_prefix("/home/user/main.RS"), "// ");
        assert_eq!(comment_prefix("/etc/fstab.conf"), "# ");
        assert_eq!(comment_prefix("/q.sql"), "-- ");
        assert_eq!(comment_prefix("run.bat"), "REM ");
        assert_eq!(comment_prefix("/home/user/notes"), "# ");
    }
}

#[cfg(test)]
mod calc_state_tests {
    use super::*;

    fn calc() -> Calculator {
        // SAFETY: loos_calc_new returns a fresh Box.
        unsafe { *Box::from_raw(loos_calc_new()) }
    }
    fn keys(c: &mut Calculator, ks: &[&str]) {
        for k in ks { c.press(k) }
    }

    #[test]
    fn memory_keys() {
        let mut c = calc();
        keys(&mut c, &["5", "M+", "C", "3", "M+", "C", "MR"]);
        assert_eq!(c.expr, "8");
        keys(&mut c, &["C", "2", "M-", "C", "MR"]);
        assert_eq!(c.expr, "6");
        keys(&mut c, &["MC", "C", "MR"]);
        assert!(c.expr.is_empty() && !c.has_mem);
    }

    #[test]
    fn function_keys_finish_the_sum() {
        let mut c = calc();
        keys(&mut c, &["9", "\u{221a}"]);
        assert_eq!(c.result, "3");
        keys(&mut c, &["x\u{b2}"]);
        assert_eq!(c.result, "9");
        keys(&mut c, &["C", "4", "1/x"]);
        assert_eq!(c.result, "0.25");
        keys(&mut c, &["C", "5", "n!"]);
        assert_eq!(c.result, "120");
        // ans carries into the next sum
        keys(&mut c, &["C", "a", "n", "s", "+", "1", "="]);
        assert_eq!(c.result, "121");
    }

    #[test]
    fn grouping_and_history_recall() {
        let mut c = calc();
        c.grouped = true;
        keys(&mut c, &["1", "0", "0", "0", "*", "1", "0", "0", "0", "="]);
        assert_eq!(c.result, "1,000,000");
        // the expression stays plain so it can be evaluated again
        assert_eq!(c.expr, "1000000");
        keys(&mut c, &["C", "1", "+", "1", "=", "C", "2", "*", "2", "="]);
        c.recall(true);
        assert_eq!(c.expr, "2*2");
        c.recall(true);
        assert_eq!(c.expr, "1+1");
        c.recall(false);
        assert_eq!(c.expr, "2*2");
        assert!(c.history.len() <= CALC_HISTORY);
    }
}
