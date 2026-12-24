//! The terminal window a program without a window of its own runs in: `loos-vt` keeps the cells,
//! this draws them and turns key codes into the bytes a terminal sends.

use alloc::string::String;
use alloc::vec::Vec;
use loos_shell::draw::{Canvas, Rect};
use loos_vt::parser::Parser;
use loos_vt::screen::{attr, Color, Screen};

const SIZE: i32 = 15;
const LINE: i32 = 19;
const PAD: i32 = 10;
const FG: u32 = 0xFFE6E6E6;
const BG: u32 = 0xFF101418;
const PALETTE: [u32; 16] = [
    0xFF1C1F26, 0xFFE06C75, 0xFF98C379, 0xFFE5C07B, 0xFF61AFEF, 0xFFC678DD, 0xFF56B6C2, 0xFFD0D4DC,
    0xFF6B7080, 0xFFFF7B86, 0xFFB5E890, 0xFFFFD68A, 0xFF7CC4FF, 0xFFE79BFF, 0xFF6FE0EC, 0xFFFFFFFF,
];

pub(crate) struct Term {
    screen: Screen,
    parser: Parser,
    cell: i32,
    /// Size of the window's inside.
    size: (i32, i32),
}

/// Columns and rows that fit.
fn grid(cell: i32, width: i32, height: i32) -> (usize, usize) {
    (((width - 2 * PAD) / cell).max(20) as usize, ((height - 2 * PAD) / LINE).max(3) as usize)
}

impl Term {
    pub(crate) fn new(width: i32, height: i32) -> Self {
        let cell = loos_shell::text::width(&loos_shell::font_mono::mono(), SIZE, b"M").max(1);
        let (cols, rows) = grid(cell, width, height);
        Self { screen: Screen::new(cols, rows), parser: Parser::new(), cell, size: (width, height) }
    }

    pub(crate) fn resize(&mut self, width: i32, height: i32) {
        self.size = (width.max(1), height.max(1));
        let (cols, rows) = grid(self.cell, width, height);
        self.screen.resize(cols, rows);
    }

    /// Size of the window's inside.
    pub(crate) fn pixels(&self) -> (i32, i32) {
        self.size
    }

    /// What the terminal answers to the program's questions.
    pub(crate) fn take_answer(&mut self) -> Vec<u8> {
        core::mem::take(&mut self.screen.answers)
    }

    /// Arrow keys in the form the program asked for.
    pub(crate) fn app_cursor(&self) -> bool {
        self.screen.app_cursor
    }

    /// Rows and columns, as the program's `TIOCGWINSZ` should report them.
    pub(crate) fn size(&self) -> (u16, u16) {
        (self.screen.rows as u16, self.screen.cols as u16)
    }

    pub(crate) fn write(&mut self, bytes: &[u8]) {
        self.screen.write(&mut self.parser, bytes);
    }

    pub(crate) fn draw(&self, fb: &mut [u32], width: i32, height: i32) {
        let mut c = Canvas { px: &mut fb[..(width * height) as usize], w: width, h: height, stride: width, scale: 0 };
        let all = Rect::new(0, 0, width, height);
        c.fill(all, all, BG);
        let font = loos_shell::font_mono::mono();
        let color = |k: Color, plain: u32| match k {
            Color::Default => plain,
            Color::Rgb(r, g, b) => 0xFF00_0000 | u32::from(r) << 16 | u32::from(g) << 8 | u32::from(b),
            Color::Idx(i) if i < 16 => PALETTE[i as usize],
            Color::Idx(i) if i >= 232 => {
                let v = u32::from(i - 232) * 10 + 8;
                0xFF00_0000 | v << 16 | v << 8 | v
            }
            Color::Idx(i) => {
                let i = u32::from(i - 16);
                let step = |v: u32| if v == 0 { 0 } else { 55 + v * 40 };
                0xFF00_0000 | step(i / 36) << 16 | step(i / 6 % 6) << 8 | step(i % 6)
            }
        };
        let mut utf = String::new();
        for y in 0..self.screen.rows {
            for x in 0..self.screen.cols {
                let cell = self.screen.cell(x, y);
                let cursor = self.screen.cursor_visible && (x, y) == (self.screen.cx, self.screen.cy);
                let (mut fg, mut bg) = (color(cell.fg, FG), color(cell.bg, BG));
                if (cell.attrs & attr::REVERSE != 0) != cursor {
                    core::mem::swap(&mut fg, &mut bg);
                }
                let (px, py) = (PAD + x as i32 * self.cell, PAD + y as i32 * LINE);
                if bg != BG {
                    c.fill(all, Rect::new(px, py, self.cell, LINE), bg);
                }
                if cell.ch != ' ' {
                    utf.clear();
                    utf.push(cell.ch);
                    loos_shell::text::draw(&mut c, all, px, py + 1, utf.as_bytes(), fg, &font, SIZE);
                }
            }
        }
    }
}

/// The bytes a terminal sends for an evdev key press.
pub(crate) fn key_bytes(code: u32, shift: bool, ctrl: bool, caps: bool, app_cursor: bool, out: &mut Vec<u8>) {
    let seq: &[u8] = match code {
        1 => b"\x1b",
        14 => b"\x7f",
        15 if shift => b"\x1b[Z",
        15 => b"\t",
        28 => b"\r",
        103 if app_cursor => b"\x1bOA",
        108 if app_cursor => b"\x1bOB",
        106 if app_cursor => b"\x1bOC",
        105 if app_cursor => b"\x1bOD",
        59 => b"\x1b[[A",
        60 => b"\x1b[[B",
        61 => b"\x1b[[C",
        62 => b"\x1b[[D",
        63 => b"\x1b[[E",
        64 => b"\x1b[17~",
        65 => b"\x1b[18~",
        66 => b"\x1b[19~",
        67 => b"\x1b[20~",
        68 => b"\x1b[21~",
        87 => b"\x1b[23~",
        88 => b"\x1b[24~",
        103 => b"\x1b[A",
        108 => b"\x1b[B",
        106 => b"\x1b[C",
        105 => b"\x1b[D",
        102 => b"\x1b[H",
        107 => b"\x1b[F",
        104 => b"\x1b[5~",
        109 => b"\x1b[6~",
        110 => b"\x1b[2~",
        111 => b"\x1b[3~",
        96 => b"\r",
        _ => b"",
    };
    if !seq.is_empty() {
        out.extend_from_slice(seq);
        return;
    }
    let (_, ch) = loos_shell::hosted::evdev_to_shell(code, shift);
    let Ok(mut b) = u8::try_from(ch) else { return };
    if b == 0 {
        return;
    }
    if caps && b.is_ascii_alphabetic() {
        b ^= 0x20;
    }
    if ctrl && b == b' ' {
        b = 0;
    } else if ctrl && (b'@'..=b'~').contains(&b) {
        b &= 0x1f;
    }
    out.push(b);
}
