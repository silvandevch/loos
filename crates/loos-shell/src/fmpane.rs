//! The file manager's preview pane (Alt+P, as in Windows Explorer; the Preview column of Finder): the item under
//! the cursor with its details, a thumbnail for pictures and the first lines of text files. The result is cached
//! by path, size and modification time, so a frame costs nothing unless the cursor moved or the file changed.
use crate::draw::Rect;
use crate::filemgr::{bytes0, join, ShellFilemgr, FM_PATH};
use crate::image;
use crate::ui::{self, UiCtx};
use crate::util;
use crate::ffi;
use alloc::boxed::Box;
use alloc::vec::Vec;
use core::ffi::c_char;

pub const PANE_W: i32 = 240;
/// Below this window width the list keeps the room and the pane stays hidden.
pub const MIN_WINDOW_W: i32 = 760;
const THUMB_W: i32 = 224;
const THUMB_H: i32 = 150;
const TEXT_BYTES: usize = 4096;
const TEXT_LINES: usize = 12;
/// Larger pictures are not decoded for a preview.
const MAX_PICTURE: u64 = 4 << 20;

pub enum Body {
    Nothing,
    Picture { w: i32, h: i32, thumb: Vec<u32> },
    Text(Vec<Vec<u8>>),
}

pub struct Pane {
    key: [u8; FM_PATH],
    size: u64,
    mtime: i64,
    body: Body,
}

fn looks_like_text(b: &[u8]) -> bool {
    !b.is_empty() && b.iter().all(|&c| c == b'\n' || c == b'\r' || c == b'\t' || (0x20..0x7F).contains(&c) || c >= 0x80)
}

fn read(f: &ShellFilemgr, path: &[u8; FM_PATH], cap: usize) -> Vec<u8> {
    let mut buf = alloc::vec![0u8; cap];
    // SAFETY: the backend is installed by `init` and outlives the file manager; `path` is NUL terminated.
    let n = unsafe { f.be.as_ref() }.map_or(-1, |be| be.fs_read(path.as_ptr() as *const c_char, buf.as_mut_ptr() as *mut c_char, cap));
    buf.truncate(n.max(0) as usize);
    buf
}

fn build(f: &ShellFilemgr, name: &[u8], path: &[u8; FM_PATH], size: u64, bg: u32) -> Body {
    if image::is_picture(name) && size <= MAX_PICTURE {
        if let Ok(img) = image::decode(&read(f, path, size as usize)) {
            return Body::Picture { w: img.w, h: img.h, thumb: image::fit(&img, THUMB_W, THUMB_H, image::FIT_FIT, bg) };
        }
        return Body::Nothing;
    }
    let head = read(f, path, TEXT_BYTES.min(size as usize));
    if !looks_like_text(&head) {
        return Body::Nothing;
    }
    let lines = head.split(|&c| c == b'\n').take(TEXT_LINES).map(|l| {
        let mut l: Vec<u8> = l.iter().copied().filter(|&c| c != b'\r').map(|c| if c == b'\t' { b' ' } else { c }).collect();
        l.push(0);
        l
    }).collect();
    Body::Text(lines)
}

/// Brings the cached preview in line with the cursor entry; false when there is nothing to show.
fn sync(f: &mut ShellFilemgr, bg: u32) -> bool {
    if f.cursor < 0 || f.cursor >= f.nview {
        f.pane_cache = None;
        return false;
    }
    let e = f.ent[f.view[f.cursor as usize] as usize];
    let path = join(&f.cwd, &e.name);
    let stale = f.pane_cache.as_ref().map_or(true, |p| p.key != path || p.size != e.size || p.mtime != e.mtime);
    if stale {
        let body = if e.is_dir { Body::Nothing } else { build(f, bytes0(&e.name), &path, e.size, bg) };
        f.pane_cache = Some(Box::new(Pane { key: path, size: e.size, mtime: e.mtime, body }));
    }
    true
}

fn kind(e_name: &[u8], is_dir: bool, body: &Body, out: &mut [u8; 48]) -> usize {
    let mut n = 0;
    let mut add = |s: &[u8], n: &mut usize| for &c in s { if *n < 47 { out[*n] = c; *n += 1; } };
    match body {
        _ if is_dir => add(b"Folder", &mut n),
        Body::Picture { w, h, .. } => {
            add(b"Picture ", &mut n);
            let mut num = [0u8; 12];
            let k = util::put_u64(&mut num, *w as u64);
            add(&num[..k], &mut n);
            add(b" x ", &mut n);
            let k = util::put_u64(&mut num, *h as u64);
            add(&num[..k], &mut n);
        }
        Body::Text(_) => add(b"Text file", &mut n),
        Body::Nothing => match e_name.rsplit(|&c| c == b'.').next().filter(|_| e_name.contains(&b'.')) {
            Some(ext) => { add(ext, &mut n); add(b" file", &mut n) }
            None => add(b"File", &mut n),
        },
    }
    n
}

pub fn draw(f: &mut ShellFilemgr, u: &mut UiCtx, r: Rect) {
    let t = unsafe { *u.theme };
    unsafe { ffi::fb_vline(u.fb, u.clip, r.x, r.y, r.h, t.border) };
    let (x, mut y) = (r.x + 8, r.y + 10);
    let selected = crate::filemgr::selected_count(f);
    if selected > 1 {
        let mut s = [0u8; 32];
        let n = util::put_u64(&mut s, selected as u64);
        s[n..n + 15].copy_from_slice(b" items selected");
        ui::label(u, x, y, bytes0(&s), t.text);
        return;
    }
    if !sync(f, t.surface) {
        ui::label(u, x, y, b"Select a file to preview it.", t.text_dim);
        return;
    }
    let e = f.ent[f.view[f.cursor as usize] as usize];
    let Some(pane) = f.pane_cache.as_deref() else { return };
    // The name wraps onto its own row; long names are cut to the pane.
    let mut nm = [0u8; 65];
    nm[..64].copy_from_slice(&e.name);
    let fit = unsafe { ffi::shell_text_fit(nm.as_ptr() as *const c_char, PANE_W - 16) } as usize;
    nm[fit.min(64)] = 0;
    ui::label(u, x, y, bytes0(&nm), t.text);
    y += 22;
    match &pane.body {
        Body::Picture { thumb, .. } => {
            unsafe { ffi::fb_blit_scaled(u.fb, u.clip, Rect::new(x, y, THUMB_W, THUMB_H), thumb.as_ptr(), THUMB_W, THUMB_H, THUMB_W) };
            y += THUMB_H + 10;
        }
        Body::Text(lines) => {
            let area = Rect::new(x, y, PANE_W - 16, TEXT_LINES as i32 * 16);
            unsafe { ffi::fb_fill_round(u.fb, u.clip, area, 4, t.surface_hi) };
            for (i, l) in lines.iter().enumerate() {
                let mut line = [0u8; 80];
                let n = l.len().min(79);
                line[..n].copy_from_slice(&l[..n]);
                let cut = unsafe { ffi::shell_text_fit(line.as_ptr() as *const c_char, PANE_W - 28) } as usize;
                line[cut.min(79)] = 0;
                ui::label(u, x + 6, y + 2 + i as i32 * 16, bytes0(&line), t.text_dim);
            }
            y += TEXT_LINES as i32 * 16 + 10;
        }
        Body::Nothing => {}
    }
    let mut k = [0u8; 48];
    let n = kind(&e.name, e.is_dir, &pane.body, &mut k);
    ui::label(u, x, y, bytes0(&k[..n]), t.text_dim);
    y += 20;
    if !e.is_dir {
        let mut sz = [0u8; 24];
        util::size(e.size, &mut sz);
        ui::label(u, x, y, bytes0(&sz), t.text_dim);
        y += 20;
    }
    let mut tm = [0u8; 24];
    util::time(e.mtime, &mut tm);
    ui::label(u, x, y, bytes0(&tm), t.text_dim);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_detection() {
        assert!(looks_like_text(b"hello\nworld\r\n\tx"));
        assert!(!looks_like_text(b"\x89PNG\r\n\x1a\n\0\0"));
        assert!(!looks_like_text(b""));
    }
}
