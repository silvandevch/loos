//! The screen without a desktop: a text console on the boot framebuffer, the startup menu's and the stop screen's
//! drawing. It never allocates after [`init`], so it works in a crash. A module that wants the screen (the GUI) takes it
//! with [`take`]; text keeps collecting meanwhile and is there when the screen comes back.
use crate::conf::BootInfo;
use crate::log::now_ms;
use core::cell::UnsafeCell;

const FONT: &[u8; 95 * 16] = include_bytes!("console_font.bin");
const COLS: usize = 256;
const ROWS: usize = 136;
const BG: u32 = 0x0b101a;
const FG: u32 = 0xd6dae2;
/// ANSI colours 0..=7, bright enough to read on [`BG`].
const COLORS: [u32; 8] = [FG, 0xf87171, 0x86efac, 0xfcd34d, 0x7cb0ff, 0xe0a3ff, 0x67e8f9, 0xffffff];

extern "C" {
    fn kalloc(size: u64, align: u64) -> *mut u8;
}

/// The framebuffer and a buffer of the same size (0xAARRGGBB) that is copied to it.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct Video {
    screen: *mut u32,
    /// Bytes per line of `screen`.
    pitch: usize,
    pub w: i32,
    pub h: i32,
    /// Red is in the low byte.
    rgbx: bool,
    pub back: *mut u32,
}

// SAFETY: it says where the buffers are; whoever draws keeps to an area of their own.
unsafe impl Sync for Video {}

impl Video {
    fn new(b: &BootInfo) -> Option<Self> {
        let [pitch, w, h, bpp, format] = b.framebuffer;
        if b.fb_phys == 0 || bpp != 32 || !(640..=8192).contains(&w) || !(400..=8192).contains(&h) || pitch < 4 * w {
            return None;
        }
        // SAFETY: allocation only.
        let back = unsafe { kalloc(u64::from(w) * u64::from(h) * 4, 4096) }.cast::<u32>();
        (!back.is_null()).then_some(Video { screen: b.fb_phys as *mut u32, pitch: pitch as usize, w: w as i32, h: h as i32, rgbx: format == 1, back })
    }

    /// [`Self::present`] on a GPU: `drawn` (left, top, right, bottom) of `back` is new; `parts` are programs' pictures, to be
    /// drawn again in `redraw`. False without a GPU.
    pub fn present_parts(&self, drawn: [i32; 4], redraw: [i32; 4], parts: &[crate::services::GpuPart]) -> bool {
        let cut = |r: [i32; 4]| [r[0].clamp(0, self.w), r[1].clamp(0, self.h), r[2].clamp(0, self.w), r[3].clamp(0, self.h)];
        crate::services::GPU.get().is_some_and(|g| g.present(self, cut(drawn), cut(redraw), parts))
    }

    /// Copies a rectangle of `back` to the screen; parts outside it are left out. With the kernel lock.
    pub fn present(&self, x: i32, y: i32, w: i32, h: i32) {
        let (x0, y0) = (x.max(0), y.max(0));
        let (x1, y1) = (x.saturating_add(w).min(self.w), y.saturating_add(h).min(self.h));
        if x0 >= x1 || y0 >= y1 {
            return;
        }
        if crate::services::GPU.get().is_some_and(|g| g.present(self, [x0, y0, x1, y1], [0; 4], &[])) {
            return;
        }
        let n = (x1 - x0) as usize;
        // Large areas on several processors, each some rows.
        let pieces = (n * (y1 - y0) as usize / (64 << 10)).clamp(1, 64);
        let at = |i: usize| y0 + ((y1 - y0) as usize * i / pieces) as i32;
        crate::smp::parallel(pieces, &|i| self.present_rows(x0, n, at(i), at(i + 1)));
    }

    fn present_rows(&self, x0: i32, n: usize, y0: i32, y1: i32) {
        for row in y0..y1 {
            // SAFETY: the rectangle is inside both buffers, which stay mapped.
            let (src, dst) = unsafe {
                (core::slice::from_raw_parts(self.back.add(row as usize * self.w as usize + x0 as usize), n),
                 core::slice::from_raw_parts_mut(self.screen.byte_add(row as usize * self.pitch).add(x0 as usize), n))
            };
            if self.rgbx {
                dst.iter_mut().zip(src).for_each(|(d, &p)| *d = p & 0xff00 | p >> 16 & 0xff | (p & 0xff) << 16);
            } else {
                dst.copy_from_slice(src); // the screen ignores the top byte
            }
        }
    }

    pub fn fill(&self, x: i32, y: i32, w: i32, h: i32, color: u32) {
        for row in y.max(0)..y.saturating_add(h).min(self.h) {
            for col in x.max(0)..x.saturating_add(w).min(self.w) {
                // SAFETY: inside `back`.
                unsafe { *self.back.add(row as usize * self.w as usize + col as usize) = 0xff00_0000 | color };
            }
        }
    }

    /// Text in the console font, `scale` times its 8x16 size. Characters outside ASCII show as `?`.
    pub fn text(&self, x: i32, y: i32, scale: i32, s: &[u8], fg: u32, bg: u32) {
        for (i, &c) in s.iter().enumerate() {
            let g = (if (32..127).contains(&c) { c } else { b'?' } - 32) as usize * 16;
            for (r, bits) in FONT[g..g + 16].iter().enumerate() {
                for b in 0..8 {
                    let on = bits >> (7 - b) & 1 != 0;
                    self.fill(x + (i as i32 * 8 + b) * scale, y + r as i32 * scale, scale, scale, if on { fg } else { bg });
                }
            }
        }
    }
}

#[derive(Clone, Copy)]
struct Cell(u8, u8);

struct Console {
    video: Option<Video>,
    /// A module has the screen instead of the console.
    taken: bool,
    /// The console may draw: from the start with `loos.verbose`, else once [`open`] was called.
    open: bool,
    /// The kernel log is shown too.
    verbose: bool,
    cells: [[Cell; COLS]; ROWS],
    dirty: [bool; ROWS],
    cols: usize,
    rows: usize,
    x: usize,
    y: usize,
    color: u8,
    /// Inside an escape sequence: 0 no, 1 after ESC, 2 after `[`; and its number.
    esc: (u8, u8),
    drawn_ms: u32,
}

struct Slot(UnsafeCell<Console>);
// SAFETY: written on the boot CPU only.
unsafe impl Sync for Slot {}
static CONSOLE: Slot = Slot(UnsafeCell::new(Console {
    video: None, taken: false, open: false, verbose: false, cells: [[Cell(b' ', 0); COLS]; ROWS], dirty: [true; ROWS], cols: 100, rows: 40, x: 0, y: 0, color: 0, esc: (0, 0), drawn_ms: 0,
}));

fn con() -> &'static mut Console {
    // SAFETY: see the Sync impl; no reference is kept across calls.
    unsafe { &mut *CONSOLE.0.get() }
}

impl Console {
    fn scale(&self) -> i32 {
        if self.video.is_some_and(|v| v.w >= 2560) { 2 } else { 1 }
    }
    fn newline(&mut self) {
        self.x = 0;
        self.y += 1;
        if self.y == self.rows {
            self.y -= 1;
            self.cells.copy_within(1..self.rows, 0);
            self.cells[self.y] = [Cell(b' ', 0); COLS];
            self.dirty = [true; ROWS];
        }
    }
    fn put(&mut self, b: u8) {
        match (self.esc.0, b) {
            (1, b'[') => self.esc = (2, 0),
            (2, b'0'..=b'9') => self.esc.1 = self.esc.1.wrapping_mul(10).wrapping_add(b - b'0'),
            (2, _) => {
                match b {
                    b'm' => self.color = if (31..38).contains(&self.esc.1) { self.esc.1 - 30 } else { 0 },
                    b'K' => {
                        self.cells[self.y][self.x..].fill(Cell(b' ', 0));
                        self.dirty[self.y] = true;
                    }
                    _ => {}
                }
                self.esc.0 = 0;
            }
            (1, _) => self.esc.0 = 0,
            (_, 0x1b) => self.esc = (1, 0),
            (_, b'\n') => self.newline(),
            (_, b'\r') => self.x = 0,
            (_, 8) => self.x = self.x.saturating_sub(1),
            (_, b'\t') => (0..4).for_each(|_| self.put(b' ')),
            (_, 0..=31) => {}
            _ => {
                if self.x == self.cols {
                    self.newline();
                }
                self.cells[self.y][self.x] = Cell(b, self.color);
                self.dirty[self.y] = true;
                self.x += 1;
            }
        }
    }
    fn draw(&mut self) {
        let Some(v) = self.video.filter(|_| self.open && !self.taken) else { return };
        let (s, mx) = (self.scale(), 8);
        for y in 0..self.rows {
            if core::mem::take(&mut self.dirty[y]) {
                let top = mx + y as i32 * 16 * s;
                for x in 0..self.cols {
                    let Cell(c, color) = self.cells[y][x];
                    v.text(mx + x as i32 * 8 * s, top, s, &[c], COLORS[color as usize], BG);
                }
                v.present(0, top, v.w, 16 * s);
            }
        }
        self.drawn_ms = now_ms();
    }
}

/// Finds the boot framebuffer. With `verbose` the kernel log is on it from now on; otherwise it shows the system's name
/// until [`open`] or [`take`]. False when there is no framebuffer the kernel can use.
pub fn init(b: &BootInfo, verbose: bool) -> bool {
    let c = con();
    (c.verbose, c.open) = (verbose, verbose);
    c.video = Video::new(b);
    let Some(v) = c.video else { return false };
    let s = c.scale();
    let had = (c.y, c.rows);
    c.cols = ((v.w - 16) / (8 * s)).min(COLS as i32) as usize;
    c.rows = ((v.h - 16) / (16 * s)).min(ROWS as i32) as usize;
    if had.0 >= c.rows {
        // Fewer rows than what is there already: keep the last ones.
        c.cells.copy_within(had.0 + 1 - c.rows..had.1, 0);
        c.y = c.rows - 1;
    }
    clear_screen(&v);
    if !verbose {
        let (size, name) = (4 * s, b"LoOS");
        v.text((v.w - name.len() as i32 * 8 * size) / 2, v.h / 2 - 16 * size, size, name, 0xf3f4f6, BG);
        v.present(0, 0, v.w, v.h);
    }
    c.dirty = [true; ROWS];
    c.draw();
    true
}

/// A line under the system's name, as long as that is all the screen shows: why the start takes longer than usual.
pub(crate) fn caption(text: &str) {
    let c = con();
    if let Some(v) = c.video.filter(|_| !c.open && !c.taken) {
        let s = c.scale();
        let y = v.h / 2 + 24 * s;
        v.text((v.w - text.len() as i32 * 8 * s) / 2, y, s, text.as_bytes(), 0xf3f4f6, BG);
        v.present(0, y, v.w, 16 * s);
    }
}

/// Whether the log belongs on the screen.
pub fn verbose() -> bool {
    con().verbose
}

/// From now on the console is on the screen, whenever no module has it.
pub fn open() {
    let c = con();
    if !core::mem::replace(&mut c.open, true) {
        redraw(c);
    }
}

fn redraw(c: &mut Console) {
    if let Some(v) = c.video.filter(|_| c.open && !c.taken) {
        clear_screen(&v);
        c.dirty = [true; ROWS];
        c.draw();
    }
}

fn clear_screen(v: &Video) {
    v.fill(0, 0, v.w, v.h, BG);
    v.present(0, 0, v.w, v.h);
}

/// One byte of log or CLI output. Lines are drawn at most every 30 ms; [`flush`] draws the rest.
pub fn put(b: u8) {
    let c = con();
    c.put(b);
    if b == b'\n' && c.video.is_some() && now_ms().wrapping_sub(c.drawn_ms) > 30 {
        c.draw();
    }
}

pub fn flush() {
    con().draw();
}

/// The screen, if there is one, for drawing under the console's control (startup menu).
pub fn video() -> Option<Video> {
    con().video
}

/// Gives the screen to a module until [`release`]. None when there is no screen, or it is taken.
pub fn take() -> Option<Video> {
    let c = con();
    if c.taken {
        return None;
    }
    c.taken = c.video.is_some();
    c.video
}

/// The module that had the screen is done with it.
pub fn release() {
    let c = con();
    c.taken = false;
    redraw(c);
}

/// The stop screen, for `kbugcheck`. `percent` over 100: restarting.
///
/// # Safety
/// `name` is NUL-terminated.
#[no_mangle]
pub unsafe extern "C" fn loos_stop_screen(name: *const u8, code: u32, addr: u64, percent: i32) {
    use core::fmt::Write;
    struct Line([u8; 120], usize);
    impl Write for Line {
        fn write_str(&mut self, s: &str) -> core::fmt::Result {
            let n = s.len().min(self.0.len() - self.1);
            self.0[self.1..self.1 + n].copy_from_slice(&s.as_bytes()[..n]);
            self.1 += n;
            Ok(())
        }
    }
    let Some(v) = con().video else { return };
    if let Some(g) = crate::services::GPU.get() {
        crate::services::GPU.set(None);
        g.abandon_screen();
    }
    const BLUE: u32 = 0x0a5bc4;
    let s = con().scale();
    // SAFETY: per contract.
    let name = unsafe { core::ffi::CStr::from_ptr(name.cast()) }.to_str().unwrap_or("");
    v.fill(0, 0, v.w, v.h, BLUE);
    let (x, mut y) = (v.w / 10, v.h / 6);
    let mut line = |scale: i32, gap: i32, args: core::fmt::Arguments<'_>| {
        let mut l = Line([0; 120], 0);
        let _ = l.write_fmt(args);
        v.text(x, y, scale, &l.0[..l.1], 0xffffff, BLUE);
        y += 16 * scale + gap;
    };
    line(6 * s, 24, format_args!(":("));
    line(2 * s, 8, format_args!("LoOS ran into a problem and has to restart."));
    line(2 * s, 24, format_args!("Error details are saved on this computer. Nothing leaves it."));
    if percent > 100 {
        line(2 * s, 24, format_args!("Restarting..."));
    } else {
        line(2 * s, 24, format_args!("{percent}% complete"));
    }
    line(s, 6, format_args!("Stop code: {name} ({code:#010x})"));
    line(s, 6, format_args!("Faulting address: {addr:#018x}"));
    line(s, 6, format_args!("If this keeps happening, press F8 while LoOS starts and pick Safe mode."));
    v.present(0, 0, v.w, v.h);
}
