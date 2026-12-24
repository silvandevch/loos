//! One thing to draw: a rectangle of the desktop's picture over the screen, where its alpha says how much shows of what is
//! there. The commands are virgl's (`virgl_protocol.h`): each a word with its number, a kind of object, and its length.

use super::{BGRA, BGRX, CORNERS, DESKTOP, SCREEN};
use alloc::vec::Vec;

/// Rectangles in one frame.
pub const QUADS: usize = 64;
/// Four corners, each a place on the screen and one in the picture, of four numbers each.
const QUAD_WORDS: u32 = 4 * 8;
pub const CORNERS_LEN: u32 = QUADS as u32 * QUAD_WORDS * 4;

const CREATE: u32 = 1;
const BIND: u32 = 2;
const VIEWPORT: u32 = 4;
const FRAMEBUFFER: u32 = 5;
const VERTEX_BUFFERS: u32 = 6;
const DRAW: u32 = 8;
const WRITE: u32 = 9;
const SAMPLER_VIEWS: u32 = 10;
const BIND_SAMPLERS: u32 = 18;
const BIND_SHADER: u32 = 31;

const BLEND: u32 = 1;
const RASTERIZER: u32 = 2;
const DEPTH: u32 = 3;
const SHADER: u32 = 4;
const VERTEX_ELEMENTS: u32 = 5;
const SAMPLER_VIEW: u32 = 6;
const SAMPLER: u32 = 7;
const SURFACE: u32 = 8;

const VERTEX: u32 = 0;
const FRAGMENT: u32 = 1;

const VERTEX_TEXT: &str = "VERT\nDCL IN[0]\nDCL IN[1]\nDCL OUT[0], POSITION\nDCL OUT[1], GENERIC[0]\n  0: MOV OUT[0], IN[0]\n  1: MOV OUT[1], IN[1]\n  2: END\n";
const FRAGMENT_TEXT: &str = "FRAG\nDCL IN[0], GENERIC[0], LINEAR\nDCL OUT[0], COLOR\nDCL SAMP[0]\nDCL SVIEW[0], 2D, FLOAT\nDCL TEMP[0]\n  0: TEX TEMP[0], IN[0], SAMP[0], 2D\n  1: MOV OUT[0], TEMP[0]\n  2: END\n";

fn command(out: &mut Vec<u32>, what: u32, object: u32, words: &[u32]) {
    out.push(what | object << 8 | (words.len() as u32) << 16);
    out.extend_from_slice(words);
}

fn shader(out: &mut Vec<u32>, handle: u32, stage: u32, text: &str) {
    let mut bytes = text.as_bytes().to_vec();
    bytes.push(0);
    let mut words = alloc::vec![handle, stage, bytes.len() as u32, 300, 0]; // room for its tokens; no stream output
    bytes.resize(bytes.len().next_multiple_of(4), 0);
    words.extend(bytes.chunks_exact(4).map(|c| u32::from_le_bytes([c[0], c[1], c[2], c[3]])));
    command(out, CREATE, SHADER, &words);
    command(out, BIND_SHADER, 0, &[handle, stage]);
}

/// Everything that stays the same, for a screen of `w` x `h`.
pub fn setup(w: u32, h: u32) -> Vec<u32> {
    let mut c = Vec::new();
    let one = 1.0f32.to_bits();
    // The picture is premultiplied: colour + screen * (1 - alpha).
    let over = 1 | 1 << 4 | 0x13 << 9 | 1 << 17 | 0x13 << 22 | 0xf << 27;
    command(&mut c, CREATE, BLEND, &[1, 0, 0, over, 0, 0, 0, 0, 0, 0, 0]);
    // Clipped in depth, pixels have their centre in the middle; sizes of points and lines.
    command(&mut c, CREATE, RASTERIZER, &[2, 1 << 1 | 1 << 29, one, 0, 0, one, 0, 0, 0]);
    command(&mut c, CREATE, DEPTH, &[3, 0, 0, 0, 0]);
    // Two inputs of four numbers.
    command(&mut c, CREATE, VERTEX_ELEMENTS, &[4, 0, 0, 0, 31, 16, 0, 0, 31]);
    command(&mut c, CREATE, SAMPLER_VIEW, &[5, DESKTOP, BGRA, 0, 0, 1 << 3 | 2 << 6 | 3 << 9]);
    // Clamped to the edge, nearest pixel, no smaller copies.
    command(&mut c, CREATE, SAMPLER, &[6, 2 | 2 << 3 | 2 << 6 | 2 << 11, 0, 0, 0, 0, 0, 0, 0]);
    command(&mut c, CREATE, SURFACE, &[7, SCREEN, BGRX, 0, 0]);
    for (kind, handle) in [(BLEND, 1), (RASTERIZER, 2), (DEPTH, 3), (VERTEX_ELEMENTS, 4)] {
        command(&mut c, BIND, kind, &[handle]);
    }
    shader(&mut c, 8, VERTEX, VERTEX_TEXT);
    shader(&mut c, 9, FRAGMENT, FRAGMENT_TEXT);
    command(&mut c, SAMPLER_VIEWS, 0, &[FRAGMENT, 0, 5]);
    command(&mut c, BIND_SAMPLERS, 0, &[FRAGMENT, 0, 6]);
    command(&mut c, FRAMEBUFFER, 0, &[1, 0, 7]);
    let half = |v: u32| (v as f32 / 2.0).to_bits();
    command(&mut c, VIEWPORT, 0, &[0, half(w), half(h), 0.5f32.to_bits(), half(w), half(h), 0.5f32.to_bits()]);
    command(&mut c, VERTEX_BUFFERS, 0, &[32, 0, CORNERS]);
    c
}

/// Draws the part `r` (left, top, right, bottom) of the desktop over the screen, as rectangle number `i` of this frame.
pub fn over(c: &mut Vec<u32>, i: u32, r: [u32; 4], w: u32, h: u32) {
    let mut words = alloc::vec![CORNERS, 0, 0, 0, 0, i * QUAD_WORDS * 4, 0, 0, QUAD_WORDS * 4, 1, 1];
    for (x, y) in [(r[0], r[1]), (r[2], r[1]), (r[0], r[3]), (r[2], r[3])] {
        let (u, v) = (x as f32 / w as f32, y as f32 / h as f32);
        words.extend([u * 2.0 - 1.0, v * 2.0 - 1.0, 0.0, 1.0, u, v, 0.0, 1.0].map(f32::to_bits));
    }
    command(c, WRITE, 0, &words);
    // A strip of two triangles.
    command(c, DRAW, 0, &[i * 4, 4, 5, 0, 1, 0, 0, 0, 0, 0, !0, 0]);
}
