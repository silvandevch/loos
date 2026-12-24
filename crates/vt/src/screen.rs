//! Cell-grid screen model driven by parser events.

use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

use crate::parser::Event;

/// Cell color.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Color {
    /// Terminal default.
    Default,
    /// 256-color palette index.
    Idx(u8),
    /// 24-bit color.
    Rgb(u8, u8, u8),
}

/// Attribute bits.
pub mod attr {
    /// Bold.
    pub const BOLD: u8 = 1;
    /// Underline.
    pub const UNDERLINE: u8 = 2;
    /// Reverse video.
    pub const REVERSE: u8 = 4;
}

/// One screen cell.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Cell {
    /// Character.
    pub ch: char,
    /// Foreground.
    pub fg: Color,
    /// Background.
    pub bg: Color,
    /// Attribute bits.
    pub attrs: u8,
}

const BLANK: Cell = Cell { ch: ' ', fg: Color::Default, bg: Color::Default, attrs: 0 };

/// The screen.
pub struct Screen {
    /// Columns.
    pub cols: usize,
    /// Rows.
    pub rows: usize,
    cells: Vec<Cell>,
    /// Cursor column.
    pub cx: usize,
    /// Cursor row.
    pub cy: usize,
    wrap_pending: bool,
    /// Scroll region (DECSTBM), both rows inclusive.
    top: usize,
    bottom: usize,
    pen: Cell,
    saved: (usize, usize),
    /// Cursor visible (DECTCEM).
    pub cursor_visible: bool,
    /// Window title (OSC 0/2).
    pub title: String,
    /// Lines scrolled off the top, oldest first (bounded).
    pub scrollback: Vec<Vec<Cell>>,
    /// The normal screen while a full-screen program shows the alternate one: cells and cursor.
    normal: Option<(Vec<Cell>, usize, usize)>,
    /// Arrow keys send `ESC O` instead of `ESC [` (DECCKM).
    pub app_cursor: bool,
    /// What the terminal has to say to the program (cursor position, device attributes).
    pub answers: Vec<u8>,
}

impl Screen {
    /// New blank screen.
    pub fn new(cols: usize, rows: usize) -> Self {
        let (cols, rows) = (cols.max(1), rows.max(1));
        Self {
            cols,
            rows,
            cells: vec![BLANK; cols * rows],
            cx: 0,
            cy: 0,
            wrap_pending: false,
            top: 0,
            bottom: rows - 1,
            pen: BLANK,
            saved: (0, 0),
            cursor_visible: true,
            title: String::new(),
            scrollback: Vec::new(),
            normal: None,
            app_cursor: false,
            answers: Vec::new(),
        }
    }

    /// Changes the size, keeping what fits: the lines around the cursor and the left part of each.
    pub fn resize(&mut self, cols: usize, rows: usize) {
        let (cols, rows) = (cols.max(1), rows.max(1));
        let refit = |cells: &[Cell], (old_cols, old_rows): (usize, usize), cy: usize| {
            let skip = (cy + 1).saturating_sub(rows);
            let mut new = vec![BLANK; cols * rows];
            for y in 0..rows.min(old_rows - skip) {
                let w = cols.min(old_cols);
                new[y * cols..y * cols + w].copy_from_slice(&cells[(y + skip) * old_cols..][..w]);
            }
            (new, cy - skip)
        };
        let old = (self.cols, self.rows);
        (self.cells, self.cy) = refit(&self.cells, old, self.cy);
        if let Some((cells, x, y)) = self.normal.take() {
            let (cells, y) = refit(&cells, old, y);
            self.normal = Some((cells, x.min(cols - 1), y));
        }
        (self.cols, self.rows, self.top, self.bottom) = (cols, rows, 0, rows - 1);
        (self.cx, self.wrap_pending) = (self.cx.min(cols - 1), false);
    }

    /// Switches to the alternate screen, which has no history, or back.
    fn alternate(&mut self, on: bool) {
        if on && self.normal.is_none() {
            let blank = vec![BLANK; self.cols * self.rows];
            self.normal = Some((core::mem::replace(&mut self.cells, blank), self.cx, self.cy));
        } else if let Some((cells, x, y)) = self.normal.take_if(|_| !on) {
            (self.cells, self.cx, self.cy) = (cells, x, y);
        }
        (self.top, self.bottom, self.wrap_pending) = (0, self.rows - 1, false);
    }

    /// Cell at (col,row).
    pub fn cell(&self, x: usize, y: usize) -> Cell {
        self.cells[y * self.cols + x]
    }

    /// Row text with trailing blanks trimmed.
    pub fn row_text(&self, y: usize) -> String {
        let s: String = (0..self.cols).map(|x| self.cell(x, y).ch).collect();
        s.trim_end().into()
    }

    fn scroll_up(&mut self, n: usize) {
        let c = self.cols;
        for _ in 0..n.min(self.rows) {
            // Only lines leaving the top of the screen are history.
            if self.top == 0 && self.normal.is_none() {
                if self.scrollback.len() >= 1000 {
                    self.scrollback.remove(0);
                }
                self.scrollback.push(self.cells[..c].to_vec());
            }
            self.cells.copy_within((self.top + 1) * c..(self.bottom + 1) * c, self.top * c);
            let b = self.blank();
            self.cells[self.bottom * c..(self.bottom + 1) * c].fill(b);
        }
    }

    fn scroll_down(&mut self, n: usize) {
        let c = self.cols;
        for _ in 0..n.min(self.rows) {
            self.cells.copy_within(self.top * c..self.bottom * c, (self.top + 1) * c);
            let b = self.blank();
            self.cells[self.top * c..(self.top + 1) * c].fill(b);
        }
    }

    fn blank(&self) -> Cell {
        Cell { ch: ' ', bg: self.pen.bg, ..BLANK }
    }

    fn linefeed(&mut self) {
        if self.cy == self.bottom {
            self.scroll_up(1);
        } else if self.cy + 1 < self.rows {
            self.cy += 1;
        }
    }

    fn print(&mut self, c: char) {
        if self.wrap_pending {
            self.cx = 0;
            self.linefeed();
            self.wrap_pending = false;
        }
        let i = self.cy * self.cols + self.cx;
        self.cells[i] = Cell { ch: c, ..self.pen };
        if self.cx + 1 == self.cols {
            self.wrap_pending = true;
        } else {
            self.cx += 1;
        }
    }

    /// Apply one parser event.
    pub fn apply(&mut self, e: &Event) {
        match e {
            Event::Print(c) => self.print(*c),
            Event::Exec(b) => match b {
                b'\n' | 0x0b | 0x0c => {
                    self.wrap_pending = false;
                    self.linefeed()
                }
                b'\r' => {
                    self.cx = 0;
                    self.wrap_pending = false;
                }
                0x08 => {
                    self.cx = self.cx.saturating_sub(1);
                    self.wrap_pending = false;
                }
                b'\t' => {
                    self.cx = ((self.cx / 8 + 1) * 8).min(self.cols - 1);
                    self.wrap_pending = false;
                }
                _ => {}
            },
            Event::Esc { inter: None, fin } => match fin {
                b'7' => self.saved = (self.cx, self.cy),
                b'8' => {
                    self.cx = self.saved.0.min(self.cols - 1);
                    self.cy = self.saved.1.min(self.rows - 1);
                }
                b'D' => self.linefeed(),
                b'M' => {
                    if self.cy == self.top {
                        self.scroll_down(1)
                    } else {
                        self.cy = self.cy.saturating_sub(1)
                    }
                }
                b'E' => {
                    self.cx = 0;
                    self.linefeed()
                }
                b'c' => *self = Screen::new(self.cols, self.rows),
                _ => {}
            },
            Event::Esc { .. } => {}
            Event::Osc(s) => {
                let mut it = s.splitn(2, |&b| b == b';');
                if matches!(it.next(), Some(b"0") | Some(b"2")) {
                    if let Some(t) = it.next() {
                        self.title = String::from_utf8_lossy(t).into_owned();
                    }
                }
            }
            Event::Csi { params, private, inter, fin } => {
                if inter.is_some() {
                    return;
                }
                if *private == Some(b'?') {
                    let on = *fin == 'h';
                    for mode in params.iter().filter(|_| matches!(fin, 'h' | 'l')) {
                        match mode {
                            1 => self.app_cursor = on,
                            25 => self.cursor_visible = on,
                            47 | 1047 | 1049 => self.alternate(on),
                            _ => {}
                        }
                    }
                    return;
                }
                if private.is_some() {
                    return;
                }
                self.csi(params, *fin);
            }
        }
    }

    fn csi(&mut self, p: &[u16], fin: char) {
        let n = |i: usize, d: usize| p.get(i).copied().filter(|&v| v != 0).map_or(d, |v| v as usize);
        self.wrap_pending = false;
        match fin {
            'A' => self.cy = self.cy.saturating_sub(n(0, 1)),
            'B' => self.cy = (self.cy + n(0, 1)).min(self.rows - 1),
            'C' => self.cx = (self.cx + n(0, 1)).min(self.cols - 1),
            'D' => self.cx = self.cx.saturating_sub(n(0, 1)),
            'E' => {
                self.cy = (self.cy + n(0, 1)).min(self.rows - 1);
                self.cx = 0;
            }
            'F' => {
                self.cy = self.cy.saturating_sub(n(0, 1));
                self.cx = 0;
            }
            'G' => self.cx = (n(0, 1) - 1).min(self.cols - 1),
            'd' => self.cy = (n(0, 1) - 1).min(self.rows - 1),
            'H' | 'f' => {
                self.cy = (n(0, 1) - 1).min(self.rows - 1);
                self.cx = (n(1, 1) - 1).min(self.cols - 1);
            }
            'J' => {
                let b = self.blank();
                let at = self.cy * self.cols + self.cx;
                match p.first().copied().unwrap_or(0) {
                    0 => self.cells[at..].fill(b),
                    1 => self.cells[..=at].fill(b),
                    2 | 3 => self.cells.fill(b),
                    _ => {}
                }
            }
            'K' => {
                let b = self.blank();
                let row = self.cy * self.cols;
                match p.first().copied().unwrap_or(0) {
                    0 => self.cells[row + self.cx..row + self.cols].fill(b),
                    1 => self.cells[row..=row + self.cx].fill(b),
                    2 => self.cells[row..row + self.cols].fill(b),
                    _ => {}
                }
            }
            'L' | 'M' => {
                // Insert/delete lines between the cursor and the bottom of the scroll region.
                if self.cy < self.top || self.cy > self.bottom {
                    return;
                }
                let k = n(0, 1).min(self.bottom + 1 - self.cy);
                let (c, y, end) = (self.cols, self.cy, self.bottom + 1);
                let b = self.blank();
                if fin == 'L' {
                    self.cells.copy_within(y * c..(end - k) * c, (y + k) * c);
                    self.cells[y * c..(y + k) * c].fill(b);
                } else {
                    self.cells.copy_within((y + k) * c..end * c, y * c);
                    self.cells[(end - k) * c..end * c].fill(b);
                }
            }
            '@' | 'P' | 'X' => {
                // Insert, delete and erase characters on the cursor's line.
                let (start, end) = (self.cy * self.cols + self.cx, (self.cy + 1) * self.cols);
                let k = n(0, 1).min(end - start);
                let b = self.blank();
                match fin {
                    '@' => {
                        self.cells.copy_within(start..end - k, start + k);
                        self.cells[start..start + k].fill(b);
                    }
                    'P' => {
                        self.cells.copy_within(start + k..end, start);
                        self.cells[end - k..end].fill(b);
                    }
                    _ => self.cells[start..start + k].fill(b),
                }
            }
            'r' => {
                let (top, bottom) = (n(0, 1) - 1, n(1, self.rows).min(self.rows) - 1);
                if top < bottom {
                    (self.top, self.bottom, self.cx, self.cy) = (top, bottom, 0, 0);
                }
            }
            'S' => self.scroll_up(n(0, 1)),
            'T' => self.scroll_down(n(0, 1)),
            's' => self.saved = (self.cx, self.cy),
            'u' => {
                self.cx = self.saved.0.min(self.cols - 1);
                self.cy = self.saved.1.min(self.rows - 1);
            }
            'm' => self.sgr(p),
            'c' => self.answers.extend(b"\x1b[?6c"), // a VT102
            'n' => match p.first() {
                Some(5) => self.answers.extend(b"\x1b[0n"),
                Some(6) => self.answers.extend(alloc::format!("\x1b[{};{}R", self.cy + 1, self.cx + 1).into_bytes()),
                _ => {}
            },
            _ => {}
        }
    }

    fn sgr(&mut self, p: &[u16]) {
        if p.is_empty() {
            self.pen = BLANK;
            return;
        }
        let mut i = 0;
        while i < p.len() {
            match p[i] {
                0 => self.pen = BLANK,
                1 => self.pen.attrs |= attr::BOLD,
                4 => self.pen.attrs |= attr::UNDERLINE,
                7 => self.pen.attrs |= attr::REVERSE,
                22 => self.pen.attrs &= !attr::BOLD,
                24 => self.pen.attrs &= !attr::UNDERLINE,
                27 => self.pen.attrs &= !attr::REVERSE,
                v @ 30..=37 => self.pen.fg = Color::Idx((v - 30) as u8),
                v @ 90..=97 => self.pen.fg = Color::Idx((v - 90 + 8) as u8),
                v @ 40..=47 => self.pen.bg = Color::Idx((v - 40) as u8),
                v @ 100..=107 => self.pen.bg = Color::Idx((v - 100 + 8) as u8),
                39 => self.pen.fg = Color::Default,
                49 => self.pen.bg = Color::Default,
                v @ (38 | 48) => {
                    let col = match p.get(i + 1) {
                        Some(5) if i + 2 < p.len() => {
                            i += 2;
                            Some(Color::Idx(p[i] as u8))
                        }
                        Some(2) if i + 4 < p.len() => {
                            i += 4;
                            Some(Color::Rgb(p[i - 2] as u8, p[i - 1] as u8, p[i] as u8))
                        }
                        _ => None,
                    };
                    if let Some(c) = col {
                        if v == 38 {
                            self.pen.fg = c
                        } else {
                            self.pen.bg = c
                        }
                    }
                }
                _ => {}
            }
            i += 1;
        }
    }

    /// Convenience: parse `bytes` and apply all events.
    pub fn write(&mut self, parser: &mut crate::parser::Parser, bytes: &[u8]) {
        let mut ev = Vec::new();
        parser.feed(bytes, &mut ev);
        for e in &ev {
            self.apply(e);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parser::Parser;

    #[test]
    fn full_screen_programs_leave_the_shell_as_it_was() {
        let (mut s, mut p) = (Screen::new(20, 4), Parser::new());
        s.write(&mut p, b"$ vim\r\n");
        s.write(&mut p, b"\x1b[?1049h\x1b[2J\x1b[Hfile\x1b[?1h");
        assert_eq!((s.row_text(0).as_str(), s.app_cursor), ("file", true));
        s.resize(30, 6);
        s.write(&mut p, b"\x1b[?1049l");
        assert_eq!((s.row_text(0).as_str(), s.cx, s.cy), ("$ vim", 0, 1));
    }

    #[test]
    fn questions_are_answered_and_shrinking_keeps_the_cursor_line() {
        let (mut s, mut p) = (Screen::new(10, 5), Parser::new());
        s.write(&mut p, b"a\r\nb\r\nc\r\nd\r\n$ \x1b[6n\x1b[c");
        assert_eq!(s.answers, b"\x1b[5;3R\x1b[?6c");
        s.resize(10, 2);
        assert_eq!((s.row_text(0).as_str(), s.row_text(1).as_str(), s.cy), ("d", "$", 1));
    }
}
