//! Plain-text editing buffer for Notepad: lines, caret, scrolling. Byte offsets, UTF-8 safe.

use alloc::string::String;
use alloc::vec::Vec;

/// Keys the editor understands (values match `KEY_*` in shell.h).
#[allow(missing_docs)]
pub mod key {
    pub const BACKSPACE: u32 = 8;
    pub const ENTER: u32 = 13;
    pub const TAB: u32 = 9;
    pub const DELETE: u32 = 127;
    pub const UP: u32 = 0x100;
    pub const DOWN: u32 = 0x101;
    pub const LEFT: u32 = 0x102;
    pub const RIGHT: u32 = 0x103;
    pub const HOME: u32 = 0x104;
    pub const END: u32 = 0x105;
    pub const PGUP: u32 = 0x106;
    pub const PGDN: u32 = 0x107;
}

/// Modifier bits passed to [`Editor::key_mods`] (same values as the shell's `MOD_*`).
#[allow(missing_docs)]
pub mod mods {
    pub const SHIFT: u32 = 1;
    pub const CTRL: u32 = 2;
    pub const ALT: u32 = 4;
}

const UNDO_MAX: usize = 200;

/// What the last edit was, so a run of typing undoes as one step (as in every editor).
#[derive(Clone, Copy, PartialEq, Eq)]
enum EditKind {
    Other,
    Typing,
    Deleting,
}

#[derive(Clone)]
struct Snapshot {
    lines: Vec<String>,
    row: usize,
    col: usize,
}

/// Text buffer with a caret, a selection and undo.
pub struct Editor {
    /// Lines without terminators.
    pub lines: Vec<String>,
    /// Caret line.
    pub row: usize,
    /// Caret byte offset in the line.
    pub col: usize,
    /// First visible line.
    pub top: usize,
    /// Modified since load/save.
    pub dirty: bool,
    /// The other end of the selection (row, col); the caret is one end. `None`: nothing selected.
    pub anchor: Option<(usize, usize)>,
    /// Overwrite mode (Insert key): typing replaces the character under the caret.
    pub overwrite: bool,
    /// Column Up/Down aim for, in characters, so moving through a short line keeps the column.
    goal: Option<usize>,
    undo: Vec<Snapshot>,
    redo: Vec<Snapshot>,
    last: EditKind,
}

impl Default for Editor {
    fn default() -> Self {
        Self {
            lines: alloc::vec![String::new()],
            row: 0,
            col: 0,
            top: 0,
            dirty: false,
            anchor: None,
            overwrite: false,
            goal: None,
            undo: Vec::new(),
            redo: Vec::new(),
            last: EditKind::Other,
        }
    }
}

fn prev_boundary(s: &str, i: usize) -> usize {
    (0..i).rev().find(|&k| s.is_char_boundary(k)).unwrap_or(0)
}
fn next_boundary(s: &str, i: usize) -> usize {
    (i + 1..=s.len()).find(|&k| s.is_char_boundary(k)).unwrap_or(s.len())
}
fn is_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}
/// Start of the word left of `i` (skipping spaces first), as Ctrl+Left does.
fn word_left(s: &str, i: usize) -> usize {
    let before: Vec<(usize, char)> = s[..i].char_indices().collect();
    let mut k = before.len();
    while k > 0 && before[k - 1].1.is_whitespace() { k -= 1; }
    if k > 0 {
        let w = is_word(before[k - 1].1);
        while k > 0 && !before[k - 1].1.is_whitespace() && is_word(before[k - 1].1) == w { k -= 1; }
    }
    before.get(k).map_or(if k == 0 { 0 } else { i }, |p| p.0)
}
/// End of the word right of `i` plus the spaces after it, as Ctrl+Right does.
fn word_right(s: &str, i: usize) -> usize {
    let mut it = s[i..].char_indices().peekable();
    let mut end = s.len() - i;
    if let Some(&(_, c0)) = it.peek() {
        let w = is_word(c0);
        let ws = c0.is_whitespace();
        end = s.len() - i;
        for (k, c) in it {
            if ws { if !c.is_whitespace() { end = k; break; } continue; }
            if c.is_whitespace() || is_word(c) != w {
                end = k;
                break;
            }
        }
        if !ws {
            let rest = &s[i + end..];
            end += rest.len() - rest.trim_start().len();
        }
    }
    i + end
}

impl Editor {
    /// Replaces the contents (CRLF or LF; invalid UTF-8 is replaced).
    pub fn load(&mut self, bytes: &[u8]) {
        let text = String::from_utf8_lossy(bytes);
        let lines = text.split('\n').map(|l| String::from(l.strip_suffix('\r').unwrap_or(l))).collect();
        *self = Editor { lines, ..Default::default() };
    }
    /// Contents with LF line ends.
    pub fn text(&self) -> String {
        self.lines.join("\n")
    }
    fn clamp_col(&mut self) {
        let l = &self.lines[self.row];
        self.col = self.col.min(l.len());
        while !l.is_char_boundary(self.col) {
            self.col -= 1;
        }
    }

    // ------------------------------------------------------------ undo

    fn checkpoint(&mut self, kind: EditKind) {
        if kind == EditKind::Other || kind != self.last {
            self.undo.push(Snapshot { lines: self.lines.clone(), row: self.row, col: self.col });
            if self.undo.len() > UNDO_MAX {
                self.undo.remove(0);
            }
        }
        self.redo.clear();
        self.last = kind;
        self.dirty = true;
    }
    fn restore(&mut self, s: Snapshot) {
        self.lines = s.lines;
        self.row = s.row.min(self.lines.len() - 1);
        self.col = s.col;
        self.clamp_col();
        self.anchor = None;
        self.last = EditKind::Other;
        self.dirty = true;
    }
    /// Ctrl+Z. False when there is nothing to undo.
    pub fn undo(&mut self) -> bool {
        let Some(s) = self.undo.pop() else { return false };
        self.redo.push(Snapshot { lines: self.lines.clone(), row: self.row, col: self.col });
        self.restore(s);
        true
    }
    /// Ctrl+Y / Ctrl+Shift+Z.
    pub fn redo(&mut self) -> bool {
        let Some(s) = self.redo.pop() else { return false };
        self.undo.push(Snapshot { lines: self.lines.clone(), row: self.row, col: self.col });
        self.restore(s);
        true
    }

    // ------------------------------------------------------------ selection

    /// The selection as (start, end) positions in document order, if any and not empty.
    pub fn selection(&self) -> Option<((usize, usize), (usize, usize))> {
        let a = self.anchor?;
        let c = (self.row, self.col);
        if a == c { None } else if a < c { Some((a, c)) } else { Some((c, a)) }
    }
    /// The selected text (LF line ends).
    pub fn selected_text(&self) -> Option<String> {
        let ((r0, c0), (r1, c1)) = self.selection()?;
        if r0 == r1 {
            return Some(String::from(&self.lines[r0][c0..c1]));
        }
        let mut s = String::from(&self.lines[r0][c0..]);
        for l in &self.lines[r0 + 1..r1] {
            s.push('\n');
            s.push_str(l);
        }
        s.push('\n');
        s.push_str(&self.lines[r1][..c1]);
        Some(s)
    }
    /// Ctrl+A.
    pub fn select_all(&mut self) {
        self.anchor = Some((0, 0));
        self.row = self.lines.len() - 1;
        self.col = self.lines[self.row].len();
    }
    /// Selects the word at the caret (double click).
    pub fn select_word(&mut self) {
        let l = &self.lines[self.row];
        let start = if self.col > 0 && l[..self.col].chars().next_back().is_some_and(is_word) { word_left(l, self.col) } else { self.col };
        let mut end = self.col;
        for (k, c) in l[self.col..].char_indices() {
            if !is_word(c) { end = self.col + k; break; }
            end = self.col + k + c.len_utf8();
        }
        self.anchor = Some((self.row, start));
        self.col = end;
    }
    /// Removes the selected text; true when there was some.
    fn delete_selection(&mut self) -> bool {
        let Some(((r0, c0), (r1, c1))) = self.selection() else {
            self.anchor = None;
            return false;
        };
        let tail = String::from(&self.lines[r1][c1..]);
        self.lines[r0].truncate(c0);
        self.lines[r0].push_str(&tail);
        self.lines.drain(r0 + 1..=r1);
        self.row = r0;
        self.col = c0;
        self.anchor = None;
        true
    }
    /// Cut: the selection, or the caret line with its line break when nothing is selected.
    pub fn cut(&mut self) -> String {
        self.checkpoint(EditKind::Other);
        if let Some(s) = self.selected_text() {
            self.delete_selection();
            return s;
        }
        let mut line = if self.lines.len() > 1 { self.lines.remove(self.row) } else { core::mem::take(&mut self.lines[0]) };
        line.push('\n');
        self.row = self.row.min(self.lines.len() - 1);
        self.col = 0;
        line
    }

    // ------------------------------------------------------------ typing

    /// Inserts typed text at the caret (replacing the selection; in overwrite mode, the character under the caret).
    pub fn insert(&mut self, c: char) {
        let had_sel = self.selection().is_some();
        self.checkpoint(if had_sel || c == ' ' { EditKind::Other } else { EditKind::Typing });
        self.delete_selection();
        if self.overwrite && !had_sel && self.col < self.lines[self.row].len() {
            let n = next_boundary(&self.lines[self.row], self.col);
            self.lines[self.row].replace_range(self.col..n, "");
        }
        self.lines[self.row].insert(self.col, c);
        self.col += c.len_utf8();
        self.goal = None;
    }
    /// Pastes text (any line ends) as one undo step.
    pub fn paste(&mut self, text: &str) {
        self.checkpoint(EditKind::Other);
        self.delete_selection();
        let text = text.replace("\r\n", "\n");
        let mut parts = text.split('\n');
        let tail = self.lines[self.row].split_off(self.col);
        if let Some(first) = parts.next() {
            self.lines[self.row].push_str(first);
        }
        for p in parts {
            self.row += 1;
            self.lines.insert(self.row, String::from(p));
        }
        self.col = self.lines[self.row].len();
        self.lines[self.row].push_str(&tail);
        self.last = EditKind::Other;
        self.goal = None;
    }

    /// Handles an editing/navigation key without modifiers; `page` = visible lines.
    pub fn key(&mut self, k: u32, page: usize) {
        self.key_mods(k, 0, page);
    }

    /// Handles an editing/navigation key with `mods` ([`mods`]): Shift extends the selection, Ctrl moves and
    /// deletes by word (Home/End: to the document's ends), Alt+Up/Down moves the line.
    pub fn key_mods(&mut self, k: u32, m: u32, page: usize) {
        let (shift, ctrl, alt) = (m & mods::SHIFT != 0, m & mods::CTRL != 0, m & mods::ALT != 0);
        let nav = matches!(k, key::LEFT | key::RIGHT | key::UP | key::DOWN | key::HOME | key::END | key::PGUP | key::PGDN);
        if nav && !alt {
            let sel = self.selection();
            if shift {
                if self.anchor.is_none() { self.anchor = Some((self.row, self.col)); }
            } else {
                self.anchor = None;
                // with a selection, Left/Right go to its edge, as everywhere
                if let Some((a, b)) = sel.filter(|_| !ctrl && (k == key::LEFT || k == key::RIGHT)) {
                    (self.row, self.col) = if k == key::LEFT { a } else { b };
                    return;
                }
            }
            self.last = EditKind::Other;
            if !matches!(k, key::UP | key::DOWN | key::PGUP | key::PGDN) { self.goal = None; }
            self.move_caret(k, ctrl, page);
            return;
        }
        match k {
            key::UP | key::DOWN if alt => self.move_line(k == key::UP),
            key::ENTER => {
                self.checkpoint(EditKind::Other);
                self.delete_selection();
                // keep the indentation of the line, as editors do
                let indent: String = self.lines[self.row].chars().take_while(|&c| c == ' ' || c == '\t').collect();
                let indent = &indent[..indent.len().min(self.col)];
                let rest = self.lines[self.row].split_off(self.col);
                self.row += 1;
                self.lines.insert(self.row, alloc::format!("{indent}{rest}"));
                self.col = indent.len();
            }
            key::TAB if shift => self.outdent(),
            key::TAB => {
                if let Some(((r0, _), (r1, _))) = self.selection().filter(|s| s.0 .0 != s.1 .0) {
                    // a selection over several lines: indent all of them
                    self.checkpoint(EditKind::Other);
                    for l in &mut self.lines[r0..=r1] { l.insert_str(0, "    "); }
                    self.anchor = Some((r0, 0));
                    self.row = r1;
                    self.col = self.lines[r1].len();
                } else {
                    (0..4).for_each(|_| self.insert(' '));
                }
            }
            key::BACKSPACE => {
                if self.selection().is_some() {
                    self.checkpoint(EditKind::Other);
                    self.delete_selection();
                    return;
                }
                self.anchor = None;
                if self.col == 0 && self.row == 0 { return; }
                self.checkpoint(if ctrl { EditKind::Other } else { EditKind::Deleting });
                if self.col > 0 {
                    let p = if ctrl { word_left(&self.lines[self.row], self.col) } else { prev_boundary(&self.lines[self.row], self.col) };
                    self.lines[self.row].replace_range(p..self.col, "");
                    self.col = p;
                } else {
                    let cur = self.lines.remove(self.row);
                    self.row -= 1;
                    self.col = self.lines[self.row].len();
                    self.lines[self.row].push_str(&cur);
                }
            }
            key::DELETE => {
                if self.selection().is_some() {
                    self.checkpoint(EditKind::Other);
                    self.delete_selection();
                    return;
                }
                self.anchor = None;
                let len = self.lines[self.row].len();
                if self.col >= len && self.row + 1 >= self.lines.len() { return; }
                self.checkpoint(if ctrl { EditKind::Other } else { EditKind::Deleting });
                if self.col < len {
                    let n = if ctrl { word_right(&self.lines[self.row], self.col) } else { next_boundary(&self.lines[self.row], self.col) };
                    self.lines[self.row].replace_range(self.col..n, "");
                } else {
                    let next = self.lines.remove(self.row + 1);
                    self.lines[self.row].push_str(&next);
                }
            }
            _ => {}
        }
    }

    fn move_caret(&mut self, k: u32, ctrl: bool, page: usize) {
        match k {
            key::LEFT => {
                if self.col > 0 {
                    self.col = if ctrl { word_left(&self.lines[self.row], self.col) } else { prev_boundary(&self.lines[self.row], self.col) };
                } else if self.row > 0 {
                    self.row -= 1;
                    self.col = self.lines[self.row].len();
                }
            }
            key::RIGHT => {
                if self.col < self.lines[self.row].len() {
                    self.col = if ctrl { word_right(&self.lines[self.row], self.col) } else { next_boundary(&self.lines[self.row], self.col) };
                } else if self.row + 1 < self.lines.len() {
                    self.row += 1;
                    self.col = 0;
                }
            }
            key::UP | key::PGUP | key::DOWN | key::PGDN => {
                let goal = *self.goal.get_or_insert(self.lines[self.row][..self.col].chars().count());
                let step = if matches!(k, key::UP | key::DOWN) { 1 } else { page.max(1) };
                self.row = if matches!(k, key::UP | key::PGUP) { self.row.saturating_sub(step) } else { (self.row + step).min(self.lines.len() - 1) };
                let l = &self.lines[self.row];
                self.col = l.char_indices().nth(goal).map_or(l.len(), |p| p.0);
            }
            key::HOME if ctrl => { self.row = 0; self.col = 0; }
            key::END if ctrl => { self.row = self.lines.len() - 1; self.col = self.lines[self.row].len(); }
            key::HOME => {
                // first press: after the indentation; again: column 0 (smart Home)
                let ind = self.lines[self.row].len() - self.lines[self.row].trim_start().len();
                self.col = if self.col == ind { 0 } else { ind };
            }
            key::END => self.col = self.lines[self.row].len(),
            _ => {}
        }
    }

    /// Alt+Up/Down: swaps the caret line with its neighbour.
    fn move_line(&mut self, up: bool) {
        let other = if up { self.row.checked_sub(1) } else { Some(self.row + 1).filter(|&r| r < self.lines.len()) };
        let Some(o) = other else { return };
        self.checkpoint(EditKind::Other);
        self.lines.swap(self.row, o);
        self.row = o;
        self.anchor = None;
    }
    /// Ctrl+D: duplicates the caret line below it.
    pub fn duplicate_line(&mut self) {
        self.checkpoint(EditKind::Other);
        let l = self.lines[self.row].clone();
        self.lines.insert(self.row + 1, l);
        self.row += 1;
        self.anchor = None;
    }
    /// Shift+Tab: removes up to four leading spaces (or one tab) from the caret line or the selected lines.
    fn outdent(&mut self) {
        let (r0, r1) = self.selection().map_or((self.row, self.row), |(a, b)| (a.0, b.0));
        self.checkpoint(EditKind::Other);
        for r in r0..=r1 {
            let l = &mut self.lines[r];
            let n = if l.starts_with('\t') { 1 } else { l.bytes().take(4).take_while(|&b| b == b' ').count() };
            l.replace_range(..n, "");
            if r == self.row { self.col = self.col.saturating_sub(n); }
            if let Some(a) = self.anchor.as_mut().filter(|a| a.0 == r) { a.1 = a.1.saturating_sub(n); }
        }
        self.clamp_col();
    }

    /// Finds `needle` (ignoring case) after the caret, wrapping around; selects it. False when absent.
    pub fn find_next(&mut self, needle: &str) -> bool {
        if needle.is_empty() { return false; }
        let n = needle.to_lowercase();
        let total = self.lines.len();
        for step in 0..=total {
            let r = (self.row + step) % total;
            let l = self.lines[r].to_lowercase();
            let from = if step == 0 { self.col } else { 0 };
            let hit = if step == total { l[..self.col.min(l.len())].find(&n) } else { l.get(from..).and_then(|t| t.find(&n)).map(|k| k + from) };
            if let Some(k) = hit.filter(|&k| self.lines[r].is_char_boundary(k) && self.lines[r].is_char_boundary(k + n.len())) {
                self.anchor = Some((r, k));
                self.row = r;
                self.col = k + n.len();
                return true;
            }
        }
        false
    }
    /// Moves the caret to line `n` (1-based, clamped).
    pub fn goto_line(&mut self, n: usize) {
        self.row = n.max(1).min(self.lines.len()) - 1;
        self.col = 0;
        self.anchor = None;
    }
    /// Lines the selection touches, or the caret line.
    fn line_span(&self) -> (usize, usize) {
        self.selection().map_or((self.row, self.row), |(a, b)| (a.0, if b.1 == 0 && b.0 > a.0 { b.0 - 1 } else { b.0 }))
    }
    /// Ctrl+Shift+K: deletes the caret line (or the selected lines).
    pub fn delete_lines(&mut self) {
        let (r0, r1) = self.line_span();
        self.checkpoint(EditKind::Other);
        self.lines.drain(r0..=r1);
        if self.lines.is_empty() { self.lines.push(String::new()); }
        self.row = r0.min(self.lines.len() - 1);
        self.col = 0;
        self.anchor = None;
    }
    /// Ctrl+L: selects the caret line (again: the next one too).
    pub fn select_line(&mut self) {
        let start = self.selection().map_or(self.row, |(a, _)| a.0);
        self.anchor = Some((start, 0));
        if self.row + 1 < self.lines.len() {
            self.row += 1;
            self.col = 0;
        } else {
            self.col = self.lines[self.row].len();
        }
    }
    /// Ctrl+Shift+U / Ctrl+U: upper- or lowercases the selection (or the word at the caret).
    pub fn change_case(&mut self, upper: bool) {
        if self.selection().is_none() { self.select_word(); }
        let Some(t) = self.selected_text() else { return };
        let anchor = self.selection().map(|s| s.0);
        self.paste(&if upper { t.to_uppercase() } else { t.to_lowercase() });
        self.anchor = anchor; // keep it selected
    }
    /// Ctrl+J: joins the next line (or the selected lines) onto this one with one space.
    pub fn join_lines(&mut self) {
        let (r0, mut r1) = self.line_span();
        if r1 == r0 { r1 = (r0 + 1).min(self.lines.len() - 1); }
        if r1 == r0 { return; }
        self.checkpoint(EditKind::Other);
        let mut joined = String::from(self.lines[r0].trim_end());
        for l in self.lines.drain(r0 + 1..=r1) {
            let l = l.trim();
            if !l.is_empty() {
                if !joined.is_empty() { joined.push(' '); }
                joined.push_str(l);
            }
        }
        self.col = joined.len();
        self.lines[r0] = joined;
        self.row = r0;
        self.anchor = None;
    }
    /// F9: sorts the selected lines (or the whole document), ignoring case.
    pub fn sort_lines(&mut self) {
        let (r0, r1) = if self.selection().is_some() { self.line_span() } else { (0, self.lines.len() - 1) };
        self.checkpoint(EditKind::Other);
        self.lines[r0..=r1].sort_by_key(|l| l.to_lowercase());
        self.anchor = None;
        self.row = r0;
        self.col = 0;
    }
    /// Characters in the document (line ends count one), for the status bar.
    pub fn chars(&self) -> usize {
        self.lines.iter().map(|l| l.chars().count()).sum::<usize>() + self.lines.len() - 1
    }
    /// Removes trailing spaces and tabs from every line; returns how many characters went.
    pub fn trim_trailing(&mut self) -> usize {
        let n: usize = self.lines.iter().map(|l| l.len() - l.trim_end_matches([' ', '\t']).len()).sum();
        if n > 0 {
            self.checkpoint(EditKind::Other);
            for l in &mut self.lines { l.truncate(l.trim_end_matches([' ', '\t']).len()); }
            self.clamp_col();
        }
        n
    }
    /// Ctrl+/: comments the caret line or the selected lines with `prefix` (e.g. "// "), or removes it when every
    /// non-blank line already has it.
    pub fn toggle_comment(&mut self, prefix: &str) {
        let (r0, r1) = self.line_span();
        let bare = prefix.trim_end();
        let all = self.lines[r0..=r1].iter().filter(|l| !l.trim().is_empty()).all(|l| l.trim_start().starts_with(bare));
        self.checkpoint(EditKind::Other);
        for r in r0..=r1 {
            let l = &mut self.lines[r];
            if l.trim().is_empty() { continue; }
            let ind = l.len() - l.trim_start().len();
            if all {
                let rest = &l[ind + bare.len()..];
                let drop = bare.len() + usize::from(rest.starts_with(' '));
                l.replace_range(ind..ind + drop, "");
            } else {
                l.insert_str(ind, prefix);
            }
        }
        // a multi-line selection stays selected, so the shortcut toggles back
        if r1 > r0 {
            self.anchor = Some((r0, 0));
            self.row = r1;
            self.col = self.lines[r1].len();
        } else {
            self.anchor = None;
            self.clamp_col();
        }
    }
    /// Replaces every occurrence of `find` (ASCII case ignored) with `with`; returns how many.
    pub fn replace_all(&mut self, find: &str, with: &str) -> usize {
        if find.is_empty() { return 0; }
        let f = find.to_ascii_lowercase();
        let hits = |l: &str| l.to_ascii_lowercase().matches(&f).count();
        let n: usize = self.lines.iter().map(|l| hits(l)).sum();
        if n == 0 { return 0; }
        self.checkpoint(EditKind::Other);
        for l in &mut self.lines {
            let low = l.to_ascii_lowercase();
            let mut out = String::new();
            let mut at = 0;
            while let Some(k) = low[at..].find(&f) {
                out.push_str(&l[at..at + k]);
                out.push_str(with);
                at += k + f.len();
            }
            out.push_str(&l[at..]);
            *l = out;
        }
        self.anchor = None;
        self.clamp_col();
        n
    }
    /// Ctrl+Enter / Ctrl+Shift+Enter: opens an empty line below / above the caret line (indented like it) and moves there.
    pub fn open_line(&mut self, below: bool) {
        self.checkpoint(EditKind::Other);
        let indent: String = self.lines[self.row].chars().take_while(|&c| c == ' ' || c == '\t').collect();
        let at = if below { self.row + 1 } else { self.row };
        self.col = indent.len();
        self.lines.insert(at, indent);
        self.row = at;
        self.anchor = None;
    }
    /// Removes later copies of repeated lines in the selection (or the document), keeping the first.
    pub fn dedupe_lines(&mut self) -> usize {
        let (r0, r1) = if self.selection().is_some() { self.line_span() } else { (0, self.lines.len() - 1) };
        let mut seen: Vec<String> = Vec::new();
        let mut keep: Vec<String> = Vec::new();
        for l in self.lines[r0..=r1].iter() {
            if !seen.contains(l) { seen.push(l.clone()); keep.push(l.clone()); }
        }
        let gone = r1 + 1 - r0 - keep.len();
        if gone > 0 {
            self.checkpoint(EditKind::Other);
            self.lines.splice(r0..=r1, keep);
            self.row = r0;
            self.col = 0;
            self.anchor = None;
        }
        gone
    }
    /// Reverses the order of the selected lines (or the document).
    pub fn reverse_lines(&mut self) {
        let (r0, r1) = if self.selection().is_some() { self.line_span() } else { (0, self.lines.len() - 1) };
        self.checkpoint(EditKind::Other);
        self.lines[r0..=r1].reverse();
        self.row = r0;
        self.col = 0;
        self.anchor = None;
    }
    /// Capitalises each word of the selection (or the word at the caret) and lowercases the rest.
    pub fn title_case(&mut self) {
        if self.selection().is_none() { self.select_word(); }
        let Some(t) = self.selected_text() else { return };
        let mut out = String::new();
        let mut start = true;
        for c in t.chars() {
            if c.is_alphanumeric() {
                if start { out.extend(c.to_uppercase()) } else { out.extend(c.to_lowercase()) }
                start = false;
            } else {
                out.push(c);
                start = !(c == '\'');
            }
        }
        let anchor = self.selection().map(|s| s.0);
        self.paste(&out);
        self.anchor = anchor;
    }
    /// The bracket matching the one at or just before the caret, as (row, byte offset).
    pub fn matching_bracket(&self) -> Option<(usize, usize)> {
        let l = &self.lines[self.row];
        let (at, c) = [self.col, self.col.checked_sub(1)?]
            .into_iter()
            .find_map(|k| l.get(k..).and_then(|t| t.chars().next()).filter(|c| "()[]{}".contains(*c)).map(|c| (k, c)))?;
        let (open, close, fwd) = match c {
            '(' => ('(', ')', true),
            '[' => ('[', ']', true),
            '{' => ('{', '}', true),
            ')' => ('(', ')', false),
            ']' => ('[', ']', false),
            _ => ('{', '}', false),
        };
        let mut depth = 0i32;
        let mut cells: Vec<(usize, usize, char)> = Vec::new();
        for (r, line) in self.lines.iter().enumerate() {
            cells.extend(line.char_indices().filter(|(_, ch)| *ch == open || *ch == close).map(|(i, ch)| (r, i, ch)));
        }
        let pos = cells.iter().position(|&(r, i, _)| (r, i) == (self.row, at))?;
        let order: Vec<&(usize, usize, char)> = if fwd { cells[pos..].iter().collect() } else { cells[..=pos].iter().rev().collect() };
        for &&(r, i, ch) in &order {
            depth += if ch == c { 1 } else { -1 };
            if depth == 0 { return Some((r, i)); }
        }
        None
    }
    /// Moves the caret onto the bracket matching the one at the caret; false when there is none.
    pub fn goto_matching(&mut self) -> bool {
        match self.matching_bracket() {
            Some((r, c)) => {
                self.row = r;
                self.col = c;
                self.anchor = None;
                true
            }
            None => false,
        }
    }
    /// Word count (whitespace separated), for the status bar.
    pub fn words(&self) -> usize {
        self.lines.iter().map(|l| l.split_whitespace().count()).sum()
    }
    /// Keeps the caret inside `page` visible lines.
    pub fn scroll_to_caret(&mut self, page: usize) {
        let page = page.max(1);
        if self.row < self.top {
            self.top = self.row;
        } else if self.row >= self.top + page {
            self.top = self.row + 1 - page;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn edit_round_trip() {
        let mut e = Editor::default();
        e.load("ab\r\nc\u{e4}d".as_bytes());
        assert_eq!(e.lines, ["ab", "c\u{e4}d"]);
        e.key(key::DOWN, 10);
        e.key(key::END, 10);
        e.key(key::LEFT, 10);
        e.key(key::LEFT, 10);
        e.key(key::BACKSPACE, 10);                                     /* deletes 'c' */
        assert_eq!(e.lines[1], "\u{e4}d");
        e.key(key::BACKSPACE, 10);                                     /* joins lines */
        assert_eq!(e.text(), "ab\u{e4}d");
        e.key(key::ENTER, 10);
        e.insert('x');
        assert_eq!(e.text(), "ab\nx\u{e4}d");
        e.key(key::DELETE, 10);
        assert_eq!(e.text(), "ab\nxd");
        assert!(e.dirty);
    }

    #[test]
    fn selection_undo_and_words() {
        let mut e = Editor::default();
        e.load(b"hello world\n  indented");
        e.key_mods(key::RIGHT, mods::CTRL, 10);
        assert_eq!(e.col, 6, "Ctrl+Right skips the word and its space");
        e.key_mods(key::END, mods::SHIFT, 10);
        assert_eq!(e.selected_text().as_deref(), Some("world"));
        e.insert('X');
        assert_eq!(e.lines[0], "hello X");
        assert!(e.undo());
        assert_eq!(e.lines[0], "hello world");
        assert!(e.redo());
        assert_eq!(e.lines[0], "hello X");
        e.key_mods(key::BACKSPACE, mods::CTRL, 10);
        assert_eq!(e.lines[0], "hello ");
        e.key_mods(key::DOWN, 0, 10);
        e.key_mods(key::END, 0, 10);
        e.key(key::ENTER, 10);
        assert_eq!(e.lines[2], "  ", "Enter keeps the indentation");
        e.key_mods(key::HOME, mods::CTRL, 10);
        assert_eq!((e.row, e.col), (0, 0));
        e.select_all();
        assert_eq!(e.selected_text().unwrap(), e.text());
        e.key(key::RIGHT, 10);
        assert!(e.selection().is_none());
    }

    #[test]
    fn typing_undoes_as_one_step_and_lines_move() {
        let mut e = Editor::default();
        for c in "abc".chars() { e.insert(c); }
        e.paste("1\n2");
        assert_eq!(e.text(), "abc1\n2");
        e.undo();
        assert_eq!(e.text(), "abc");
        e.undo();
        assert_eq!(e.text(), "", "the typed run is one step");
        e.load(b"a\nb\nc");
        e.key_mods(key::DOWN, mods::ALT, 10);
        assert_eq!(e.text(), "b\na\nc");
        e.duplicate_line();
        assert_eq!(e.text(), "b\na\na\nc");
        e.key_mods(key::TAB, 0, 10);
        e.key_mods(key::TAB, mods::SHIFT, 10);
        assert_eq!(e.lines[2], "a");
        e.goto_line(1);
        assert!(e.find_next("C"));
        assert_eq!((e.row, e.selected_text().as_deref()), (3, Some("c")));
        e.load(b"ab");
        e.overwrite = true;
        e.insert('X');
        assert_eq!(e.text(), "Xb");
        assert_eq!(e.cut(), "Xb\n");
        assert_eq!(e.words(), 0);
    }

    #[test]
    fn line_commands() {
        let mut e = Editor::default();
        e.load(b"pear\napple\n  Banana  \nkiwi");
        e.sort_lines();
        assert_eq!(e.text(), "  Banana  \napple\nkiwi\npear");
        e.goto_line(1);
        e.join_lines();
        assert_eq!(e.lines[0], "  Banana apple");
        e.delete_lines();
        assert_eq!(e.text(), "kiwi\npear");
        e.select_line();
        assert_eq!(e.selected_text().as_deref(), Some("kiwi\n"));
        e.key(key::LEFT, 10);
        e.change_case(true);
        assert_eq!(e.lines[0], "KIWI");
        assert_eq!(e.selected_text().as_deref(), Some("KIWI"));
        e.change_case(false);
        assert_eq!(e.lines[0], "kiwi");
        assert!(e.undo());
        assert_eq!(e.lines[0], "KIWI");
    }

    #[test]
    fn comment_trim_replace_and_lines() {
        let mut e = Editor::default();
        e.load(b"fn a() {  \n    let x = 1;\n\n}\t");
        assert_eq!(e.trim_trailing(), 3);
        assert_eq!(e.trim_trailing(), 0);
        e.select_all();
        e.toggle_comment("// ");
        assert_eq!(e.text(), "// fn a() {\n    // let x = 1;\n\n// }");
        e.toggle_comment("// ");
        assert_eq!(e.text(), "fn a() {\n    let x = 1;\n\n}");
        assert!(e.undo());
        e.load(b"Foo foo FOO bar");
        assert_eq!(e.replace_all("foo", "ab"), 3);
        assert_eq!(e.text(), "ab ab ab bar");
        assert_eq!(e.replace_all("zzz", "y"), 0);
        assert_eq!(e.replace_all("", "y"), 0);
        e.load(b"    x\ny");
        e.open_line(true);
        assert_eq!((e.row, e.col, e.text().as_str()), (1, 4, "    x\n    \ny"));
        e.open_line(false);
        assert_eq!((e.row, e.lines.len()), (1, 4));
        e.load(b"a\nb\na\nc\nb");
        assert_eq!(e.dedupe_lines(), 2);
        assert_eq!(e.text(), "a\nb\nc");
        e.reverse_lines();
        assert_eq!(e.text(), "c\nb\na");
        assert!(e.undo());
        assert_eq!(e.text(), "a\nb\nc");
        e.load(b"hELLO wORLD it's");
        e.select_all();
        e.title_case();
        assert_eq!(e.lines[0], "Hello World It's");
        assert_eq!(e.chars(), 16);
    }

    #[test]
    fn matching_brackets() {
        let mut e = Editor::default();
        e.load(b"f(a, [b], {\n  c(d)\n})");
        e.col = 1;
        assert_eq!(e.matching_bracket(), Some((2, 1)));
        assert!(e.goto_matching());
        assert_eq!((e.row, e.col), (2, 1));
        // after the closer also counts, and brackets of other kinds are skipped
        e.row = 0;
        e.col = 8;
        assert_eq!(e.matching_bracket(), Some((0, 5)));
        e.col = 0;
        assert_eq!(e.matching_bracket(), None);
        e.load(b"(((");
        e.col = 0;
        assert!(!e.goto_matching());
    }

    #[test]
    fn up_down_keep_the_column() {
        let mut e = Editor::default();
        e.load(b"long line\nab\nlong line");
        e.key(key::END, 10);
        e.key(key::DOWN, 10);
        assert_eq!(e.col, 2);
        e.key(key::DOWN, 10);
        assert_eq!(e.col, 9);
    }
}
