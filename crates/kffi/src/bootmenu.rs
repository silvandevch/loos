//! Startup menu: F8 while the system starts, `bootmenu` on the command line, or by itself after a crash.
use crate::console::{self, Video};
use crate::input::{self, KEY};
use crate::log::{now_ms, outb};
use crate::{conf, dump, kprintln};
use alloc::format;
use alloc::vec::Vec;

/// A program demo: appears when `module` is on the media and carries `file` (a USTAR member).
const DEMOS: &[(&str, &str, &str, &str)] = &[
    ("Windows app: Hello (LoOS Windows layer)", "winroot", "Windows/System32/hello_gui.exe", "loos.gui=hello_gui.exe loos.net=1"),
    ("Windows app: Notepad", "winroot", "Windows/System32/notepad.exe", "loos.gui=notepad.exe loos.net=1"),
    ("Windows console: Command Prompt", "winroot", "Windows/System32/cmd.exe", "loos.gui=cmd.exe"),
    ("Windows app: network test", "winroot", "Windows/System32/nettest.exe", "loos.gui=nettest.exe loos.net=1"),
    ("Linux app: GUI demo (LoOS Linux layer)", "initrd", "bin/gui", "loos.lin=/bin/gui"),
    ("Linux app: syscall self-test", "initrd", "bin/lbox", "loos.lin=/bin/lbox,selftest"),
    ("macOS app: Foundation demo (LoOS Prism)", "initrd", "Applications/Found_x86_64.app/Contents/MacOS/found", "loos.lin=HOME=/tmp,/Applications/Found_x86_64.app"),
    ("macOS app: Apple Silicon hello (arm64 on Prism)", "initrd", "bin/mac_hello_arm64", "loos.lin=HOME=/tmp,/bin/mac_hello_arm64"),
];

/// Whether the USTAR archive holds a member (with or without a leading "./").
fn tar_has(tar: &[u8], name: &str) -> bool {
    let mut at = 0;
    while let Some(h) = tar.get(at..at + 512).filter(|h| h[0] != 0) {
        let n = &h[..100];
        let n = n.strip_prefix(b"./").unwrap_or(n);
        let end = n.iter().position(|&c| c == 0).unwrap_or(n.len());
        if n[..end].strip_suffix(b"/").unwrap_or(&n[..end]) == name.as_bytes() {
            return true;
        }
        let size = h[124..136].iter().take_while(|c| (b'0'..=b'7').contains(c)).fold(0usize, |s, c| s << 3 | usize::from(c - b'0'));
        at += 512 + size.next_multiple_of(512);
    }
    false
}

fn f8_held(ms: u32) -> bool {
    let start = now_ms();
    while now_ms().wrapping_sub(start) < ms {
        while let Some(k) = input::poll() {
            if k.ty == KEY && k.down && (k.key == 0x127 || k.key == 27) {
                return true;
            }
        }
        crate::idle_us(1000);
    }
    false
}

fn draw(v: &Video, items: &[(&str, &str)], sel: usize, crash: Option<u32>, secs: Option<u32>) {
    let s = if v.w >= 2560 { 2 } else { 1 };
    let (x, mut y) = (v.w / 2 - 260 * s, (v.h / 2 - (90 + items.len() as i32 * 15) * s).max(8));
    v.fill(0, 0, v.w, v.h, 0x0b101a);
    v.text(x, y, 2 * s, b"Choose how to start LoOS", 0xf3f4f6, 0x0b101a);
    y += 44 * s;
    if let Some(c) = crash {
        v.text(x, y, s, format!("The last session stopped: {}", dump::name(c)).as_bytes(), 0xfca5a5, 0x0b101a);
        y += 28 * s;
    }
    for (i, (label, _)) in items.iter().enumerate() {
        let bg = if i == sel { 0x2563eb } else { 0x1a2130 };
        v.fill(x - 12 * s, y, 544 * s, 26 * s, bg);
        v.text(x, y + 5 * s, s, label.as_bytes(), 0xffffff, bg);
        y += 30 * s;
    }
    let hint = match secs {
        Some(n) => format!("Up/Down to choose, Enter to start - automatic in {n} s"),
        None => "Up/Down to choose, Enter to start".into(),
    };
    v.text(x, y + 10 * s, s, hint.as_bytes(), 0x9ca3af, 0x0b101a);
    v.present(0, 0, v.w, v.h);
}

/// Shows the menu if asked for, and applies the choice to the command line.
pub(crate) fn run(crash: Option<u32>, wait_ms: u32) {
    let Some(v) = console::video() else { return };
    if !conf::flag("bootmenu") && crash.is_none() && !f8_held(wait_ms) {
        return;
    }
    let mut items: Vec<(&str, &str)> = [("Start LoOS normally", ""), ("Safe mode (one CPU)", "safemode"), ("Restart", ""), ("Console only (no desktop)", "loos.cli")].into();
    items.extend(DEMOS.iter().filter(|d| conf::module(d.1).is_some_and(|t| tar_has(t, d.2))).map(|d| (d.0, d.3)));
    let mut sel = usize::from(crash.is_some());
    let auto = conf::arg("bootmenu.auto").and_then(|a| a.parse().ok()).filter(|i| *i < items.len()); // tests answer it this way
    if let Some(i) = auto {
        sel = i;
        kprintln!("bootmenu: picked {}", items[sel].0);
    } else {
        let _screen = console::take();
        let (start, mut left) = (now_ms(), Some(9));
        draw(&v, &items, sel, crash, left);
        'menu: loop {
            while let Some(k) = input::poll() {
                if k.ty != KEY || !k.down {
                    continue;
                }
                left = None;
                match k.key {
                    0x100 => sel = (sel + items.len() - 1) % items.len(),
                    0x101 => sel = (sel + 1) % items.len(),
                    13 => break 'menu,
                    c if (0x31..0x31 + items.len() as u32).contains(&c) => sel = (c - 0x31) as usize,
                    _ => {}
                }
                draw(&v, &items, sel, crash, left);
            }
            if let Some(shown) = left {
                match 9u32.checked_sub(now_ms().wrapping_sub(start) / 1000) {
                    None => break,
                    Some(n) if n != shown => {
                        left = Some(n);
                        draw(&v, &items, sel, crash, left);
                    }
                    _ => {}
                }
            }
            crate::idle_us(5000);
        }
        console::release();
        kprintln!("bootmenu: {}", items[sel].0);
        if sel == 2 {
            outb(0x64, 0xfe);
        }
    }
    if !items[sel].1.is_empty() {
        conf::add_arg(items[sel].1);
    }
}
