//! The LoOS window bridge for Prism: the same `0x4C4F_0000 + n` calls `liblooswin` uses,
//! surfaced as libSystem functions the AppKit and CoreGraphics shims call. A macOS window is an
//! ordinary win32k window, so it lives on the LoOS desktop like a Wine or Linux window.

use crate::libsys::{Act, Call, Func, Post};
use loos_lin::sys::BRIDGE_BASE;

macro_rules! f {
    ($name:literal, |$c:ident| $body:expr) => {
        ($name, { #[allow(unused_variables)] fn h($c: &mut Call) -> Act { $body } h } as Func)
    };
}

fn call(n: u64, a: [u64; 6]) -> Act {
    Act::Linux(BRIDGE_BASE + n, a, Post::Libc)
}

/// `looswin_create_window(title, x, y, w, h, style)`.
fn create(c: &mut Call) -> Act {
    let (title, x, y, w, h, style) = (c.arg(), c.arg(), c.arg(), c.arg(), c.arg(), c.arg());
    call(2, [title, x, y, w, h, style])
}

/// `looswin_fill_rect`: AppKit rectangles are already in top-left screen coordinates by the time
/// they reach here (the AppKit shim flips them).
fn fill(c: &mut Call) -> Act {
    let (hwnd, l, t, r, b, color) = (c.arg(), c.arg(), c.arg(), c.arg(), c.arg(), c.arg());
    call(5, [hwnd, l, t, r, b, color])
}

/// `looswin_text(hwnd, x, y, utf8, colorref)`.
fn text(c: &mut Call) -> Act {
    let (hwnd, x, y, p, color) = (c.arg(), c.arg(), c.arg(), c.arg(), c.arg());
    call(6, [hwnd, x, y, p, color, 0])
}

/// `looswin_text_ex`: text at a chosen pixel size.
fn text_ex(c: &mut Call) -> Act {
    let (hwnd, x, y, p, color, height) = (c.arg(), c.arg(), c.arg(), c.arg(), c.arg(), c.arg());
    call(12, [hwnd, x, y, p, color, height])
}

/// `looswin_line(hwnd, x0, y0, x1, y1, colorref)`.
fn line(c: &mut Call) -> Act {
    let (hwnd, x0, y0, x1, y1, color) = (c.arg(), c.arg(), c.arg(), c.arg(), c.arg(), c.arg());
    call(10, [hwnd, x0, y0, x1, y1, color])
}

/// Everything this module adds to Prism's libSystem.
pub static FUNCS: &[(&str, Func)] = &[
    f!("___prism_win_version", |c| call(0, [0; 6])),
    f!("___prism_win_tick", |c| call(1, [0; 6])),
    f!("___prism_win_create", |c| create(c)),
    f!("___prism_win_show", |c| { let (h, cmd) = (c.arg(), c.arg()); call(3, [h, cmd, 0, 0, 0, 0]) }),
    f!("___prism_win_next_event", |c| { let (h, p) = (c.arg(), c.arg()); call(4, [h, p, 0, 0, 0, 0]) }),
    f!("___prism_win_fill", |c| fill(c)),
    f!("___prism_win_text", |c| text(c)),
    f!("___prism_win_text_ex", |c| text_ex(c)),
    f!("___prism_win_text_width", |c| { let (h, p, n) = (c.arg(), c.arg(), c.arg()); call(13, [h, p, n, 0, 0, 0]) }),
    f!("___prism_win_destroy", |c| { let h = c.arg(); call(7, [h, 0, 0, 0, 0, 0]) }),
    f!("___prism_win_invalidate", |c| { let h = c.arg(); call(8, [h, 0, 0, 0, 0, 0]) }),
    f!("___prism_win_set_title", |c| { let (h, p) = (c.arg(), c.arg()); call(9, [h, p, 0, 0, 0, 0]) }),
    f!("___prism_win_line", |c| line(c)),
    f!("___prism_win_post_quit", |c| { let code = c.arg(); call(11, [code, 0, 0, 0, 0, 0]) }),
];
