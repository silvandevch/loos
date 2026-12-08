//! Picture decoding for wallpapers: PNG (all colour types and bit depths, Adam7 too), JPEG (baseline and
//! progressive Huffman, any sampling, restart markers) and BMP (24 and 32 bit). Integer maths
//! only: the kernel has no FPU state for the shell. Output is 0xFFRRGGBB; alpha is dropped (a wallpaper is opaque).
//! Also [`fit`], which scales a picture onto the screen the way Windows' "Choose a fit" does.
use alloc::vec;
use alloc::vec::Vec;

/// Largest side accepted, and largest pixel count (a 16k x 8k panorama), to bound memory.
pub const MAX_SIDE: u32 = 16384;
pub const MAX_PIXELS: u64 = 50_000_000;

#[derive(Debug)]
pub struct Image {
    pub w: i32,
    pub h: i32,
    pub px: Vec<u32>,
}

pub type Result<T> = core::result::Result<T, &'static str>;

/// Decodes by content (the file name does not matter).
/// Whether a file name looks like a picture [`decode`] reads (by its extension).
pub fn is_picture(name: &[u8]) -> bool {
    let ext = name.rsplit(|&b| b == b'.').next().unwrap_or(b"");
    name.contains(&b'.') && [&b"png"[..], b"jpg", b"jpeg", b"jpe", b"bmp"].iter().any(|e| ext.eq_ignore_ascii_case(e))
}

/// Encodes opaque `w`x`h` 0xRRGGBB pixels as an RGB PNG (screenshots).
pub fn encode_png(w: i32, h: i32, px: &[u32]) -> Vec<u8> {
    let (w, h) = (w.max(0) as usize, h.max(0) as usize);
    let mut raw = Vec::with_capacity((w * 3 + 1) * h);
    for row in px.chunks_exact(w.max(1)).take(h) {
        raw.push(0); // filter: none
        for &p in row {
            raw.extend_from_slice(&[(p >> 16) as u8, (p >> 8) as u8, p as u8]);
        }
    }
    let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
    let mut ihdr = Vec::new();
    ihdr.extend_from_slice(&(w as u32).to_be_bytes());
    ihdr.extend_from_slice(&(h as u32).to_be_bytes());
    ihdr.extend_from_slice(&[8, 2, 0, 0, 0]);
    png_chunk(&mut out, b"IHDR", &ihdr);
    png_chunk(&mut out, b"IDAT", &miniz_oxide::deflate::compress_to_vec_zlib(&raw, 6));
    png_chunk(&mut out, b"IEND", &[]);
    out
}

fn png_chunk(out: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    let start = out.len();
    out.extend_from_slice(kind);
    out.extend_from_slice(data);
    let mut crc = !0u32;
    for &b in &out[start..] {
        crc ^= b as u32;
        for _ in 0..8 {
            crc = if crc & 1 != 0 { (crc >> 1) ^ 0xEDB8_8320 } else { crc >> 1 };
        }
    }
    out.extend_from_slice(&(!crc).to_be_bytes());
}

pub fn decode(b: &[u8]) -> Result<Image> {
    if b.starts_with(b"\x89PNG\r\n\x1a\n") {
        png(b)
    } else if b.starts_with(&[0xFF, 0xD8]) {
        jpeg(b)
    } else if b.starts_with(b"BM") {
        bmp(b)
    } else {
        Err("not a PNG, JPEG or BMP picture")
    }
}

fn check(w: u32, h: u32) -> Result<()> {
    if w == 0 || h == 0 || w > MAX_SIDE || h > MAX_SIDE || w as u64 * h as u64 > MAX_PIXELS {
        return Err("the picture is empty or too large");
    }
    Ok(())
}

fn be32(b: &[u8], i: usize) -> u32 {
    u32::from_be_bytes([b[i], b[i + 1], b[i + 2], b[i + 3]])
}
fn le16(b: &[u8], i: usize) -> u32 {
    u16::from_le_bytes([b[i], b[i + 1]]) as u32
}
fn le32(b: &[u8], i: usize) -> u32 {
    u32::from_le_bytes([b[i], b[i + 1], b[i + 2], b[i + 3]])
}
fn rgb(r: u8, g: u8, b: u8) -> u32 {
    0xFF00_0000 | (r as u32) << 16 | (g as u32) << 8 | b as u32
}

// ---------------------------------------------------------------- PNG

fn png(b: &[u8]) -> Result<Image> {
    let mut i = 8;
    let (mut w, mut h, mut depth, mut ctype, mut interlace) = (0u32, 0u32, 0u8, 0u8, 0u8);
    let mut pal: Vec<u32> = Vec::new();
    let mut idat = Vec::new();
    while i + 8 <= b.len() {
        let n = be32(b, i) as usize;
        let kind = &b[i + 4..i + 8];
        let Some(data) = b.get(i + 8..i + 8 + n) else { return Err("the PNG is cut short") };
        match kind {
            b"IHDR" if n >= 13 => {
                (w, h, depth, ctype, interlace) = (be32(data, 0), be32(data, 4), data[8], data[9], data[12]);
            }
            b"PLTE" => pal = data.chunks_exact(3).map(|c| rgb(c[0], c[1], c[2])).collect(),
            b"IDAT" => idat.extend_from_slice(data),
            b"IEND" => break,
            _ => {}
        }
        i += 12 + n;
    }
    check(w, h)?;
    let chans = match ctype {
        0 => 1,
        2 => 3,
        3 => 1,
        4 => 2,
        6 => 4,
        _ => return Err("unknown PNG colour type"),
    };
    let ok_depth = match ctype {
        0 => matches!(depth, 1 | 2 | 4 | 8 | 16),
        3 => matches!(depth, 1 | 2 | 4 | 8),
        _ => matches!(depth, 8 | 16),
    };
    if !ok_depth {
        return Err("unsupported PNG bit depth");
    }
    if ctype == 3 && pal.is_empty() {
        return Err("the PNG has no palette");
    }
    let bits = chans * depth as usize;
    let bpp = bits.div_ceil(8).max(1);
    // the decompressed size is known: each (sub)image row is a filter byte plus its pixels
    let passes: Vec<(usize, usize, usize, usize)> = if interlace == 1 {
        vec![(0, 0, 8, 8), (4, 0, 8, 8), (0, 4, 4, 8), (2, 0, 4, 4), (0, 2, 2, 4), (1, 0, 2, 2), (0, 1, 1, 2)]
    } else {
        vec![(0, 0, 1, 1)]
    };
    let (wu, hu) = (w as usize, h as usize);
    let dims = |&(x0, y0, dx, dy): &(usize, usize, usize, usize)| ((wu + dx - 1 - x0) / dx, (hu + dy - 1 - y0) / dy);
    let total: usize = passes.iter().map(|p| {
        let (pw, ph) = dims(p);
        if pw == 0 { 0 } else { ph * (1 + (pw * bits).div_ceil(8)) }
    }).sum();
    let raw = miniz_oxide::inflate::decompress_to_vec_zlib_with_limit(&idat, total).map_err(|_| "the PNG data is damaged")?;
    if raw.len() < total {
        return Err("the PNG is cut short");
    }
    let mut px = vec![0xFF00_0000u32; wu * hu];
    let mut off = 0;
    for p in &passes {
        let (pw, ph) = dims(p);
        if pw == 0 || ph == 0 {
            continue;
        }
        let stride = (pw * bits).div_ceil(8);
        let mut prev = vec![0u8; stride];
        let mut cur = vec![0u8; stride];
        for row in 0..ph {
            let f = raw[off];
            cur.copy_from_slice(&raw[off + 1..off + 1 + stride]);
            off += 1 + stride;
            unfilter(f, &mut cur, &prev, bpp)?;
            for col in 0..pw {
                let v = sample(&cur, col, ctype, depth, chans, &pal);
                px[(p.1 + row * p.3) * wu + p.0 + col * p.2] = v;
            }
            core::mem::swap(&mut prev, &mut cur);
        }
    }
    Ok(Image { w: w as i32, h: h as i32, px })
}

fn unfilter(f: u8, cur: &mut [u8], prev: &[u8], bpp: usize) -> Result<()> {
    let n = cur.len();
    match f {
        0 => {}
        1 => (bpp..n).for_each(|i| cur[i] = cur[i].wrapping_add(cur[i - bpp])),
        2 => (0..n).for_each(|i| cur[i] = cur[i].wrapping_add(prev[i])),
        3 => (0..n).for_each(|i| {
            let a = if i >= bpp { cur[i - bpp] as u16 } else { 0 };
            cur[i] = cur[i].wrapping_add(((a + prev[i] as u16) / 2) as u8);
        }),
        4 => (0..n).for_each(|i| {
            let (a, b, c) = if i >= bpp { (cur[i - bpp] as i16, prev[i] as i16, prev[i - bpp] as i16) } else { (0, prev[i] as i16, 0) };
            let p = a + b - c;
            let (pa, pb, pc) = ((p - a).abs(), (p - b).abs(), (p - c).abs());
            let pr = if pa <= pb && pa <= pc { a } else if pb <= pc { b } else { c };
            cur[i] = cur[i].wrapping_add(pr as u8);
        }),
        _ => return Err("the PNG data is damaged"),
    }
    Ok(())
}

fn sample(row: &[u8], col: usize, ctype: u8, depth: u8, chans: usize, pal: &[u32]) -> u32 {
    if depth < 8 {
        let per = 8 / depth as usize;
        let byte = row[col / per];
        let shift = 8 - depth as usize * (col % per + 1);
        let v = (byte >> shift) & ((1u16 << depth) - 1) as u8;
        return if ctype == 3 {
            pal.get(v as usize).copied().unwrap_or(0xFF00_0000)
        } else {
            let g = (v as u32 * 255 / ((1u32 << depth) - 1)) as u8;
            rgb(g, g, g)
        };
    }
    let step = depth as usize / 8; // 16-bit samples: their high byte
    let c = |k: usize| row[(col * chans + k) * step];
    match ctype {
        0 | 4 => rgb(c(0), c(0), c(0)),
        3 => pal.get(c(0) as usize).copied().unwrap_or(0xFF00_0000),
        _ => rgb(c(0), c(1), c(2)),
    }
}

// ---------------------------------------------------------------- BMP

fn bmp(b: &[u8]) -> Result<Image> {
    if b.len() < 54 {
        return Err("the BMP is cut short");
    }
    let off = le32(b, 10) as usize;
    let w = le32(b, 18) as i32;
    let hh = le32(b, 22) as i32;
    let bpp = le16(b, 28);
    let comp = le32(b, 30);
    if !(bpp == 24 || bpp == 32) || !(comp == 0 || (comp == 3 && bpp == 32)) {
        return Err("only 24 and 32 bit uncompressed BMP pictures are supported");
    }
    let (h, top_down) = (hh.unsigned_abs(), hh < 0);
    check(w.max(0) as u32, h)?;
    let (wu, hu) = (w as usize, h as usize);
    let bytes = bpp as usize / 8;
    let stride = (wu * bytes).div_ceil(4) * 4;
    if off + stride * hu > b.len() {
        return Err("the BMP is cut short");
    }
    let mut px = vec![0u32; wu * hu];
    for y in 0..hu {
        let src = off + stride * if top_down { y } else { hu - 1 - y };
        for x in 0..wu {
            let p = src + x * bytes;
            px[y * wu + x] = rgb(b[p + 2], b[p + 1], b[p]);
        }
    }
    Ok(Image { w, h: h as i32, px })
}

// ---------------------------------------------------------------- JPEG (baseline and progressive)

const ZIGZAG: [u8; 64] = [
    0, 1, 8, 16, 9, 2, 3, 10, 17, 24, 32, 25, 18, 11, 4, 5, 12, 19, 26, 33, 40, 48, 41, 34, 27, 20, 13, 6, 7, 14, 21, 28, 35, 42, 49, 56, 57, 50,
    43, 36, 29, 22, 15, 23, 30, 37, 44, 51, 58, 59, 52, 45, 38, 31, 39, 46, 53, 60, 61, 54, 47, 55, 62, 63,
];

#[derive(Clone, Default)]
struct Huff {
    /// Per code length 1..=16: the first code, how many, and where their values start.
    first: [i32; 17],
    count: [i32; 17],
    start: [i32; 17],
    vals: Vec<u8>,
}

impl Huff {
    fn new(counts: &[u8], vals: &[u8]) -> Self {
        let mut h = Huff { vals: vals.to_vec(), ..Default::default() };
        let (mut code, mut k) = (0i32, 0i32);
        for l in 1..=16 {
            h.first[l] = code;
            h.count[l] = counts[l - 1] as i32;
            h.start[l] = k;
            code = (code + h.count[l]) << 1;
            k += h.count[l];
        }
        h
    }
}

struct Bits<'a> {
    b: &'a [u8],
    i: usize,
    acc: u32,
    n: u32,
    /// A marker was reached: feed zeros from now on.
    hit_marker: bool,
}

impl<'a> Bits<'a> {
    fn fill(&mut self) {
        while self.n <= 24 {
            let mut byte = 0u32;
            if !self.hit_marker && self.i < self.b.len() {
                let v = self.b[self.i];
                if v == 0xFF {
                    let next = self.b.get(self.i + 1).copied().unwrap_or(0);
                    if next == 0 {
                        self.i += 2;
                        byte = 0xFF;
                    } else {
                        self.hit_marker = true;
                    }
                } else {
                    self.i += 1;
                    byte = v as u32;
                }
            }
            self.acc |= byte << (24 - self.n);
            self.n += 8;
        }
    }
    fn bits(&mut self, k: u32) -> i32 {
        if k == 0 {
            return 0;
        }
        self.fill();
        let v = self.acc >> (32 - k);
        self.acc <<= k;
        self.n -= k;
        v as i32
    }
    fn decode(&mut self, h: &Huff) -> Result<u8> {
        self.fill();
        let mut code = 0i32;
        for l in 1..=16 {
            code = (code << 1) | (self.acc >> 31) as i32;
            self.acc <<= 1;
            self.n -= 1;
            let d = code - h.first[l];
            if d < h.count[l] {
                return h.vals.get((h.start[l] + d) as usize).copied().ok_or("the JPEG data is damaged");
            }
        }
        Err("the JPEG data is damaged")
    }
    /// Skips to just past the next RSTn marker and starts over.
    fn restart(&mut self) {
        while self.i + 1 < self.b.len() && !(self.b[self.i] == 0xFF && (0xD0..=0xD7).contains(&self.b[self.i + 1])) {
            self.i += 1;
        }
        self.i = (self.i + 2).min(self.b.len());
        (self.acc, self.n, self.hit_marker) = (0, 0, false);
    }
}

fn extend(v: i32, s: u32) -> i32 {
    if s == 0 { 0 } else if v < (1 << (s - 1)) { v - (1 << s) + 1 } else { v }
}

/// Integer 8x8 inverse DCT (the LLM factorisation with 12-bit constants) writing clamped samples.
fn idct(c: &[i32; 64], out: &mut [u8], stride: usize) {
    let mut v = [0i32; 64];
    macro_rules! idct_1d {
        ($s0:expr, $s1:expr, $s2:expr, $s3:expr, $s4:expr, $s5:expr, $s6:expr, $s7:expr) => {{
            let (p2, p3) = ($s2, $s6);
            let p1 = (p2 + p3) * 2217;
            let t2 = p1 + p3 * -7568;
            let t3 = p1 + p2 * 3135;
            let (p2, p3) = ($s0, $s4);
            let t0 = (p2 + p3) * 4096;
            let t1 = (p2 - p3) * 4096;
            let (x0, x3, x1, x2) = (t0 + t3, t0 - t3, t1 + t2, t1 - t2);
            let (mut t0, mut t1, mut t2, mut t3) = ($s7, $s5, $s3, $s1);
            let (mut p3, mut p4, mut p1, mut p2) = (t0 + t2, t1 + t3, t0 + t3, t1 + t2);
            let p5 = (p3 + p4) * 4816;
            t0 *= 1223;
            t1 *= 8410;
            t2 *= 12586;
            t3 *= 6149;
            p1 = p5 + p1 * -3686;
            p2 = p5 + p2 * -10498;
            p3 *= -8035;
            p4 *= -1598;
            t3 += p1 + p4;
            t2 += p2 + p3;
            t1 += p2 + p4;
            t0 += p1 + p3;
            (x0, x1, x2, x3, t0, t1, t2, t3)
        }};
    }
    for i in 0..8 {
        let (x0, x1, x2, x3, t0, t1, t2, t3) = idct_1d!(c[i], c[i + 8], c[i + 16], c[i + 24], c[i + 32], c[i + 40], c[i + 48], c[i + 56]);
        let (x0, x1, x2, x3) = (x0 + 512, x1 + 512, x2 + 512, x3 + 512);
        v[i] = (x0 + t3) >> 10;
        v[i + 56] = (x0 - t3) >> 10;
        v[i + 8] = (x1 + t2) >> 10;
        v[i + 48] = (x1 - t2) >> 10;
        v[i + 16] = (x2 + t1) >> 10;
        v[i + 40] = (x2 - t1) >> 10;
        v[i + 24] = (x3 + t0) >> 10;
        v[i + 32] = (x3 - t0) >> 10;
    }
    for r in 0..8 {
        let s = &v[r * 8..r * 8 + 8];
        let (x0, x1, x2, x3, t0, t1, t2, t3) = idct_1d!(s[0], s[1], s[2], s[3], s[4], s[5], s[6], s[7]);
        let bias = 65536 + (128 << 17);
        let (x0, x1, x2, x3) = (x0 + bias, x1 + bias, x2 + bias, x3 + bias);
        let o = &mut out[r * stride..r * stride + 8];
        let cl = |x: i32| (x >> 17).clamp(0, 255) as u8;
        o[0] = cl(x0 + t3);
        o[7] = cl(x0 - t3);
        o[1] = cl(x1 + t2);
        o[6] = cl(x1 - t2);
        o[2] = cl(x2 + t1);
        o[5] = cl(x2 - t1);
        o[3] = cl(x3 + t0);
        o[4] = cl(x3 - t0);
    }
}

#[derive(Clone, Default)]
struct Comp {
    id: u8,
    h: usize,
    v: usize,
    tq: usize,
    td: usize,
    ta: usize,
    /// Blocks across and down in this component's plane.
    bw: usize,
    bh: usize,
    /// Quantized coefficients, 64 per block in natural order; kept across scans (progressive files refine them).
    coef: Vec<i16>,
    pred: i32,
}

/// One scan's parameters: spectral range and successive-approximation bits.
#[derive(Clone, Copy)]
struct ScanP {
    ss: usize,
    se: usize,
    ah: u32,
    al: u32,
}

fn jpeg(b: &[u8]) -> Result<Image> {
    let mut q = [[0i32; 64]; 4];
    let mut dc: [Huff; 4] = Default::default();
    let mut ac: [Huff; 4] = Default::default();
    let mut comps: Vec<Comp> = Vec::new();
    let (mut w, mut h, mut hmax, mut vmax, mut restart) = (0usize, 0usize, 1usize, 1usize, 0usize);
    let mut progressive = false;
    let mut i = 2;
    let mut scans = 0;
    while i + 4 <= b.len() {
        if b[i] != 0xFF {
            i += 1;
            continue;
        }
        let m = b[i + 1];
        if m == 0xD8 || m == 0x01 || (0xD0..=0xD7).contains(&m) || m == 0xFF {
            i += if m == 0xFF { 1 } else { 2 };
            continue;
        }
        if m == 0xD9 {
            break;
        }
        let len = ((b[i + 2] as usize) << 8) | b[i + 3] as usize;
        let Some(seg) = b.get(i + 4..i + 2 + len) else { return Err("the JPEG is cut short") };
        match m {
            0xC0 | 0xC1 | 0xC2 => {
                progressive = m == 0xC2;
                if seg[0] != 8 {
                    return Err("only 8-bit JPEG pictures are supported");
                }
                h = ((seg[1] as usize) << 8) | seg[2] as usize;
                w = ((seg[3] as usize) << 8) | seg[4] as usize;
                check(w as u32, h as u32)?;
                let n = seg[5] as usize;
                if !(n == 1 || n == 3) || seg.len() < 6 + 3 * n {
                    return Err("only greyscale and colour JPEG pictures are supported");
                }
                for k in 0..n {
                    let c = &seg[6 + 3 * k..9 + 3 * k];
                    let (hs, vs) = ((c[1] >> 4) as usize, (c[1] & 15) as usize);
                    if !(1..=4).contains(&hs) || !(1..=4).contains(&vs) {
                        return Err("the JPEG data is damaged");
                    }
                    comps.push(Comp { id: c[0], h: hs, v: vs, tq: (c[2] & 3) as usize, ..Default::default() });
                }
                hmax = comps.iter().map(|c| c.h).max().unwrap_or(1);
                vmax = comps.iter().map(|c| c.v).max().unwrap_or(1);
                let (mx, my) = (w.div_ceil(8 * hmax), h.div_ceil(8 * vmax));
                for c in comps.iter_mut() {
                    (c.bw, c.bh) = (mx * c.h, my * c.v);
                    c.coef = vec![0; c.bw * c.bh * 64];
                }
            }
            0xC3 | 0xC5..=0xC7 | 0xC9..=0xCB | 0xCD..=0xCF => return Err("lossless and arithmetic-coded JPEG pictures are not supported"),
            0xDB => {
                let mut k = 0;
                while k < seg.len() {
                    let (pq, tq) = (seg[k] >> 4, (seg[k] & 3) as usize);
                    for z in 0..64 {
                        let v = if pq == 0 { seg.get(k + 1 + z).map(|&v| v as i32) } else { seg.get(k + 2 + 2 * z).map(|&lo| ((seg[k + 1 + 2 * z] as i32) << 8) | lo as i32) };
                        q[tq][ZIGZAG[z] as usize] = v.ok_or("the JPEG data is damaged")?;
                    }
                    k += 1 + 64 * if pq == 0 { 1 } else { 2 };
                }
            }
            0xC4 => {
                let mut k = 0;
                while k + 17 <= seg.len() {
                    let (tc, th) = (seg[k] >> 4, (seg[k] & 3) as usize);
                    let counts = &seg[k + 1..k + 17];
                    let n: usize = counts.iter().map(|&c| c as usize).sum();
                    let Some(vals) = seg.get(k + 17..k + 17 + n) else { return Err("the JPEG data is damaged") };
                    let t = Huff::new(counts, vals);
                    if tc == 0 { dc[th] = t } else { ac[th] = t }
                    k += 17 + n;
                }
            }
            0xDD => restart = ((seg[0] as usize) << 8) | seg[1] as usize,
            0xDA => {
                if comps.is_empty() {
                    return Err("the JPEG data is damaged");
                }
                let ns = seg[0] as usize;
                if seg.len() < 4 + 2 * ns {
                    return Err("the JPEG data is damaged");
                }
                let mut sc = Vec::new();
                for k in 0..ns {
                    let (id, t) = (seg[1 + 2 * k], seg[2 + 2 * k]);
                    let ci = comps.iter().position(|c| c.id == id).ok_or("the JPEG data is damaged")?;
                    comps[ci].td = (t >> 4) as usize & 3;
                    comps[ci].ta = (t & 3) as usize;
                    sc.push(ci);
                }
                let t = &seg[1 + 2 * ns..];
                let p = if progressive {
                    ScanP { ss: t[0] as usize, se: (t[1] as usize).min(63), ah: (t[2] >> 4) as u32, al: (t[2] & 15) as u32 }
                } else {
                    ScanP { ss: 0, se: 63, ah: 0, al: 0 }
                };
                if p.ss > p.se || (p.ss == 0 && p.se != 0 && progressive) || (p.ss > 0 && ns != 1) {
                    return Err("the JPEG data is damaged");
                }
                let data = &b[i + 2 + len..];
                let used = scan(data, &mut comps, &sc, p, &dc, &ac, restart, w, h, hmax, vmax)?;
                scans += 1;
                i += 2 + len + used;
                continue;
            }
            _ => {}
        }
        i += 2 + len;
    }
    if scans == 0 {
        return Err("the JPEG has no picture data");
    }
    // dequantize and transform every block into its plane
    let planes: Vec<Vec<u8>> = comps
        .iter()
        .map(|c| {
            let stride = c.bw * 8;
            let mut plane = vec![0u8; stride * c.bh * 8];
            let qt = &q[c.tq];
            let mut blk = [0i32; 64];
            for by in 0..c.bh {
                for bx in 0..c.bw {
                    let src = &c.coef[(by * c.bw + bx) * 64..][..64];
                    for k in 0..64 {
                        blk[k] = src[k] as i32 * qt[k];
                    }
                    idct(&blk, &mut plane[by * 8 * stride + bx * 8..], stride);
                }
            }
            plane
        })
        .collect();
    let mut px = vec![0u32; w * h];
    for y in 0..h {
        for x in 0..w {
            let s = |k: usize| {
                let c = &comps[k];
                planes[k][(y * c.v / vmax) * c.bw * 8 + x * c.h / hmax] as i32
            };
            px[y * w + x] = if comps.len() == 1 {
                let g = s(0) as u8;
                rgb(g, g, g)
            } else {
                let (yy, cb, cr) = (s(0) << 16, s(1) - 128, s(2) - 128);
                let r = (yy + 91_881 * cr + 32768) >> 16;
                let g = (yy - 22_554 * cb - 46_802 * cr + 32768) >> 16;
                let bl = (yy + 116_130 * cb + 32768) >> 16;
                rgb(r.clamp(0, 255) as u8, g.clamp(0, 255) as u8, bl.clamp(0, 255) as u8)
            };
        }
    }
    Ok(Image { w: w as i32, h: h as i32, px })
}

/// Decodes one block's share of a scan into its coefficients (baseline is one scan of `0..=63`, `ah = al = 0`).
fn block(bits: &mut Bits, c: &mut Comp, dc: &[Huff; 4], ac: &[Huff; 4], p: ScanP, eobrun: &mut u32, bx: usize, by: usize) -> Result<()> {
    if bx >= c.bw || by >= c.bh {
        return Ok(());
    }
    let base = (by * c.bw + bx) * 64;
    let coef = &mut c.coef[base..base + 64];
    if p.ss == 0 {
        if p.ah == 0 {
            let s = bits.decode(&dc[c.td])? as u32;
            c.pred += extend(bits.bits(s), s);
            coef[0] = (c.pred << p.al) as i16;
        } else if bits.bits(1) == 1 {
            coef[0] |= (1 << p.al) as i16;
        }
        if p.se == 0 {
            return Ok(());
        }
    }
    let ss = p.ss.max(1);
    if p.ah == 0 {
        // first pass over these frequencies
        if *eobrun > 0 {
            *eobrun -= 1;
            return Ok(());
        }
        let mut k = ss;
        while k <= p.se {
            let rs = bits.decode(&ac[c.ta])?;
            let (r, s) = ((rs >> 4) as u32, (rs & 15) as u32);
            if s == 0 {
                if r < 15 {
                    *eobrun = (1 << r) - 1 + bits.bits(r) as u32;
                    break;
                }
                k += 16;
                continue;
            }
            k += r as usize;
            if k > 63 {
                return Err("the JPEG data is damaged");
            }
            coef[ZIGZAG[k] as usize] = (extend(bits.bits(s), s) << p.al) as i16;
            k += 1;
        }
        return Ok(());
    }
    // refinement: one more bit for coefficients already non-zero, new ones of magnitude 1
    let (p1, m1) = (1i16 << p.al, -1i16 << p.al);
    let mut refine = |bits: &mut Bits, v: &mut i16| {
        if bits.bits(1) == 1 && (*v & p1) == 0 {
            *v += if *v >= 0 { p1 } else { m1 };
        }
    };
    let mut k = ss;
    if *eobrun == 0 {
        while k <= p.se {
            let rs = bits.decode(&ac[c.ta])?;
            let (mut r, s) = ((rs >> 4) as i32, (rs & 15) as u32);
            let mut val = 0i16;
            if s == 0 {
                if r < 15 {
                    *eobrun = (1 << r) + bits.bits(r as u32) as u32;
                    break;
                }
            } else {
                val = if bits.bits(1) == 1 { p1 } else { m1 };
            }
            while k <= p.se {
                let z = ZIGZAG[k] as usize;
                if coef[z] != 0 {
                    refine(bits, &mut coef[z]);
                } else {
                    if r == 0 {
                        if val != 0 {
                            coef[z] = val;
                        }
                        k += 1;
                        break;
                    }
                    r -= 1;
                }
                k += 1;
            }
        }
    }
    if *eobrun > 0 {
        while k <= p.se {
            let z = ZIGZAG[k] as usize;
            if coef[z] != 0 {
                refine(bits, &mut coef[z]);
            }
            k += 1;
        }
        *eobrun -= 1;
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn scan(
    data: &[u8], comps: &mut [Comp], sc: &[usize], p: ScanP, dc: &[Huff; 4], ac: &[Huff; 4], restart: usize, w: usize, h: usize, hmax: usize,
    vmax: usize,
) -> Result<usize> {
    let mut bits = Bits { b: data, i: 0, acc: 0, n: 0, hit_marker: false };
    let mut eobrun = 0u32;
    for &ci in sc {
        comps[ci].pred = 0;
    }
    let mut done = 0usize;
    let mut next = |bits: &mut Bits, comps: &mut [Comp], eobrun: &mut u32| {
        done += 1;
        if restart != 0 && done % restart == 0 {
            bits.restart();
            *eobrun = 0;
            for &ci in sc {
                comps[ci].pred = 0;
            }
        }
    };
    if sc.len() == 1 {
        // one component alone: its blocks in raster order, only those covering the picture
        let ci = sc[0];
        let (cw, chh) = ((w * comps[ci].h).div_ceil(hmax), (h * comps[ci].v).div_ceil(vmax));
        for by in 0..chh.div_ceil(8) {
            for bx in 0..cw.div_ceil(8) {
                block(&mut bits, &mut comps[ci], dc, ac, p, &mut eobrun, bx, by)?;
                next(&mut bits, comps, &mut eobrun);
            }
        }
    } else {
        let (mx, my) = (w.div_ceil(8 * hmax), h.div_ceil(8 * vmax));
        for my_ in 0..my {
            for mx_ in 0..mx {
                for &ci in sc {
                    let (hs, vs) = (comps[ci].h, comps[ci].v);
                    for v in 0..vs {
                        for hh in 0..hs {
                            block(&mut bits, &mut comps[ci], dc, ac, p, &mut eobrun, mx_ * hs + hh, my_ * vs + v)?;
                        }
                    }
                }
                next(&mut bits, comps, &mut eobrun);
            }
        }
    }
    // past the entropy-coded data, to the next marker
    let mut i = bits.i;
    while i + 1 < data.len() && !(data[i] == 0xFF && data[i + 1] != 0 && !(0xD0..=0xD7).contains(&data[i + 1])) {
        i += 1;
    }
    Ok(i)
}

// ---------------------------------------------------------------- fitting onto the screen

pub const FIT_FILL: i32 = 0;
pub const FIT_FIT: i32 = 1;
pub const FIT_STRETCH: i32 = 2;
pub const FIT_CENTER: i32 = 3;
pub const FIT_TILE: i32 = 4;
pub const FIT_NAMES: [&str; 5] = ["Fill", "Fit", "Stretch", "Center", "Tile"];

/// The picture on a `dw` x `dh` screen in `mode` (`FIT_*`), `bg` where it does not reach. Downscaling averages
/// the source pixels each screen pixel covers; upscaling interpolates.
pub fn fit(img: &Image, dw: i32, dh: i32, mode: i32, bg: u32) -> Vec<u32> {
    let mut out = vec![bg | 0xFF00_0000; (dw.max(0) * dh.max(0)) as usize];
    let (sw, sh) = (img.w as i64, img.h as i64);
    let (dw64, dh64) = (dw as i64, dh as i64);
    match mode {
        FIT_TILE => {
            for y in 0..dh {
                for x in 0..dw {
                    out[(y * dw + x) as usize] = img.px[((y % img.h) * img.w + x % img.w) as usize];
                }
            }
        }
        FIT_CENTER => {
            let (ox, oy) = ((dw - img.w) / 2, (dh - img.h) / 2);
            for y in 0..dh {
                let sy = y - oy;
                if sy < 0 || sy >= img.h {
                    continue;
                }
                for x in 0..dw {
                    let sx = x - ox;
                    if sx >= 0 && sx < img.w {
                        out[(y * dw + x) as usize] = img.px[(sy * img.w + sx) as usize];
                    }
                }
            }
        }
        _ => {
            // source crop (fill) or destination box (fit), in whole pixels
            let (mut src, mut dst) = ((0, 0, sw, sh), (0, 0, dw64, dh64));
            if mode == FIT_FILL {
                if sw * dh64 > sh * dw64 {
                    let cw = sh * dw64 / dh64;
                    src = ((sw - cw) / 2, 0, cw.max(1), sh);
                } else {
                    let ch = sw * dh64 / dw64;
                    src = (0, (sh - ch) / 2, sw, ch.max(1));
                }
            } else if mode == FIT_FIT {
                if sw * dh64 > sh * dw64 {
                    let h = (sh * dw64 / sw).max(1);
                    dst = (0, (dh64 - h) / 2, dw64, h);
                } else {
                    let w = (sw * dh64 / sh).max(1);
                    dst = ((dw64 - w) / 2, 0, w, dh64);
                }
            }
            resample(img, src, dst, &mut out, dw as usize);
        }
    }
    out
}

fn resample(img: &Image, src: (i64, i64, i64, i64), dst: (i64, i64, i64, i64), out: &mut [u32], stride: usize) {
    let (sx0, sy0, sw, sh) = src;
    let (dx0, dy0, dw, dh) = dst;
    let px = |x: i64, y: i64| img.px[(y.clamp(0, img.h as i64 - 1) * img.w as i64 + x.clamp(0, img.w as i64 - 1)) as usize];
    let ch = |p: u32, s: u32| ((p >> s) & 255) as i64;
    for y in 0..dh {
        for x in 0..dw {
            let v = if sw >= dw && sh >= dh {
                // box: the source pixels this screen pixel covers
                let (xa, xb) = (sx0 + x * sw / dw, sx0 + ((x + 1) * sw / dw).max(x * sw / dw + 1));
                let (ya, yb) = (sy0 + y * sh / dh, sy0 + ((y + 1) * sh / dh).max(y * sh / dh + 1));
                let (mut r, mut g, mut b, mut n) = (0i64, 0i64, 0i64, 0i64);
                for yy in ya..yb {
                    for xx in xa..xb {
                        let p = px(xx, yy);
                        r += ch(p, 16);
                        g += ch(p, 8);
                        b += ch(p, 0);
                        n += 1;
                    }
                }
                0xFF00_0000 | ((r / n) << 16 | (g / n) << 8 | b / n) as u32
            } else {
                // bilinear, 8-bit weights, sampling pixel centres
                let fx = ((2 * x + 1) * sw * 256 / (2 * dw) - 128).max(0);
                let fy = ((2 * y + 1) * sh * 256 / (2 * dh) - 128).max(0);
                let (ix, iy, wx, wy) = (sx0 + fx / 256, sy0 + fy / 256, fx % 256, fy % 256);
                let (a, b2, c, d) = (px(ix, iy), px(ix + 1, iy), px(ix, iy + 1), px(ix + 1, iy + 1));
                let mix = |s: u32| {
                    let top = ch(a, s) * (256 - wx) + ch(b2, s) * wx;
                    let bot = ch(c, s) * (256 - wx) + ch(d, s) * wx;
                    ((top * (256 - wy) + bot * wy) >> 16) as u32
                };
                0xFF00_0000 | mix(16) << 16 | mix(8) << 8 | mix(0)
            };
            out[((dy0 + y) as usize) * stride + (dx0 + x) as usize] = v;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn png_bytes(w: u32, h: u32, ctype: u8, depth: u8, rows: &[Vec<u8>], interlace: u8, extra: &[(&[u8; 4], Vec<u8>)]) -> Vec<u8> {
        let chunk = |out: &mut Vec<u8>, k: &[u8; 4], d: &[u8]| {
            out.extend_from_slice(&(d.len() as u32).to_be_bytes());
            out.extend_from_slice(k);
            out.extend_from_slice(d);
            out.extend_from_slice(&[0; 4]); // the CRC is not checked
        };
        let mut o = b"\x89PNG\r\n\x1a\n".to_vec();
        let mut ih = Vec::new();
        ih.extend_from_slice(&w.to_be_bytes());
        ih.extend_from_slice(&h.to_be_bytes());
        ih.extend_from_slice(&[depth, ctype, 0, 0, interlace]);
        chunk(&mut o, b"IHDR", &ih);
        for (k, d) in extra {
            chunk(&mut o, k, d);
        }
        let raw: Vec<u8> = rows.concat();
        chunk(&mut o, b"IDAT", &miniz_oxide::deflate::compress_to_vec_zlib(&raw, 6));
        chunk(&mut o, b"IEND", &[]);
        o
    }

    #[test]
    fn png_rgb_with_every_filter() {
        // 3x5 RGB, one row per filter type; filters applied by hand from known pixels
        let pix = |x: usize, y: usize| [(x * 80) as u8, (y * 50) as u8, (x * 10 + y * 7) as u8];
        let (w, h) = (3usize, 5usize);
        let mut rows = Vec::new();
        let raw_row = |y: usize| (0..w).flat_map(|x| pix(x, y)).collect::<Vec<u8>>();
        for y in 0..h {
            let cur = raw_row(y);
            let prev = if y > 0 { raw_row(y - 1) } else { vec![0; w * 3] };
            let mut r = vec![y as u8];
            for i in 0..cur.len() {
                let a = if i >= 3 { cur[i - 3] } else { 0 };
                let b = prev[i];
                let c = if i >= 3 { prev[i - 3] } else { 0 };
                let pred = match y {
                    0 => 0,
                    1 => a,
                    2 => b,
                    3 => ((a as u16 + b as u16) / 2) as u8,
                    _ => {
                        let p = a as i16 + b as i16 - c as i16;
                        let (pa, pb, pc) = ((p - a as i16).abs(), (p - b as i16).abs(), (p - c as i16).abs());
                        if pa <= pb && pa <= pc { a } else if pb <= pc { b } else { c }
                    }
                };
                r.push(cur[i].wrapping_sub(pred));
            }
            rows.push(r);
        }
        let img = decode(&png_bytes(w as u32, h as u32, 2, 8, &rows, 0, &[])).unwrap();
        for y in 0..h {
            for x in 0..w {
                let [r, g, b] = pix(x, y);
                assert_eq!(img.px[y * w + x], rgb(r, g, b), "{x},{y}");
            }
        }
    }

    #[test]
    fn png_palette_grey_16bit_and_interlaced() {
        let pal = vec![255, 0, 0, 0, 255, 0, 0, 0, 255, 9, 9, 9];
        let img = decode(&png_bytes(4, 1, 3, 2, &[vec![0, 0b00_01_10_11]], 0, &[(b"PLTE", pal)])).unwrap();
        assert_eq!(img.px, vec![0xFFFF0000, 0xFF00FF00, 0xFF0000FF, 0xFF090909]);
        let img = decode(&png_bytes(2, 1, 0, 1, &[vec![0, 0b1000_0000]], 0, &[])).unwrap();
        assert_eq!(img.px, vec![0xFFFFFFFF, 0xFF000000]);
        let img = decode(&png_bytes(1, 1, 6, 16, &[vec![0, 0x12, 0x34, 0x56, 0x78, 0x9A, 0xBC, 0xFF, 0xFF]], 0, &[])).unwrap();
        assert_eq!(img.px, vec![0xFF12569A]);
        // Adam7, 3x3 greyscale: passes 1 (0,0), 4 (2,0), 5 (0,2)(2,2), 6 (1,0)(1,2), 7 (0..3, 1)
        let g = |x: u8, y: u8| x * 10 + y * 100;
        let rows = vec![vec![0, g(0, 0)], vec![0, g(2, 0)], vec![0, g(0, 2), g(2, 2)], vec![0, g(1, 0)], vec![0, g(1, 2)], vec![0, g(0, 1), g(1, 1), g(2, 1)]];
        let img = decode(&png_bytes(3, 3, 0, 8, &rows, 1, &[])).unwrap();
        for y in 0..3u8 {
            for x in 0..3u8 {
                let v = g(x, y);
                assert_eq!(img.px[(y * 3 + x) as usize], rgb(v, v, v), "{x},{y}");
            }
        }
    }

    #[test]
    fn bmp_bottom_up_24_and_bad_input() {
        let mut b = vec![0u8; 54];
        b[0..2].copy_from_slice(b"BM");
        b[10] = 54;
        b[14] = 40;
        b[18] = 2;
        b[22] = 2;
        b[28] = 24;
        // bottom row first, rows padded to 8 bytes
        b.extend_from_slice(&[1, 2, 3, 4, 5, 6, 0, 0, 7, 8, 9, 10, 11, 12, 0, 0]);
        let img = decode(&b).unwrap();
        assert_eq!(img.px, vec![0xFF090807, 0xFF0C0B0A, 0xFF030201, 0xFF060504]);
        assert!(decode(b"GIF89a").is_err());
        assert!(decode(&b[..40]).is_err());
    }

    #[test]
    fn jpeg_matches_a_reference_decoder() {
        // made by ImageMagick (`magick -size 48x32 gradient:... -quality 90`, 4:2:0 and greyscale);
        // the .rgb files are ImageMagick's own decode of them
        for (jpg, rgbf) in [
            (&include_bytes!("../testdata/grad420.jpg")[..], &include_bytes!("../testdata/grad420.rgb")[..]),
            (&include_bytes!("../testdata/grey.jpg")[..], &include_bytes!("../testdata/grey.rgb")[..]),
            (&include_bytes!("../testdata/restart444.jpg")[..], &include_bytes!("../testdata/restart444.rgb")[..]),
            (&include_bytes!("../testdata/progressive.jpg")[..], &include_bytes!("../testdata/progressive.rgb")[..]),
        ] {
            let img = decode(jpg).unwrap();
            assert_eq!(img.px.len() * 3, rgbf.len());
            let mut worst = 0;
            for (p, want) in img.px.iter().zip(rgbf.chunks_exact(3)) {
                for (k, s) in [16u32, 8, 0].iter().enumerate() {
                    worst = worst.max((((p >> s) & 255) as i32 - want[k] as i32).abs());
                }
            }
            // chroma is upsampled by nearest neighbour here and smoothly by ImageMagick
            assert!(worst <= 24, "max channel error {worst}");
        }

    }

    #[test]
    fn fit_modes_place_the_picture() {
        let img = Image { w: 4, h: 2, px: (0..8).map(|i| 0xFF00_0000 | i * 30).collect() };
        // fill on a square crops the sides; fit letterboxes; stretch covers; center and tile repeat or pad
        let o = fit(&img, 2, 2, FIT_FILL, 0);
        assert_eq!(o, vec![0xFF00_0000 | 30, 0xFF00_0000 | 60, 0xFF00_0000 | 150, 0xFF00_0000 | 180]);
        let o = fit(&img, 4, 4, FIT_FIT, 0x123456);
        assert_eq!(o[0], 0xFF12_3456);
        assert_eq!(o[4], 0xFF00_0000);
        let o = fit(&img, 8, 2, FIT_TILE, 0);
        assert_eq!(o[4], img.px[0]);
        let o = fit(&img, 6, 4, FIT_CENTER, 0x010203);
        assert_eq!((o[0], o[6 + 1]), (0xFF01_0203, img.px[0]));
        let o = fit(&img, 8, 4, FIT_STRETCH, 0);
        assert!(o.iter().all(|&p| p >> 24 == 0xFF));
        // a big picture shrinks by averaging
        let big = Image { w: 400, h: 400, px: (0..160_000).map(|i| if (i / 400 + i % 400) % 2 == 0 { 0xFFFF_FFFF } else { 0xFF00_0000 }).collect() };
        let o = fit(&big, 10, 10, FIT_STRETCH, 0);
        assert!(o.iter().all(|&p| (p & 255) > 100 && (p & 255) < 155), "a checkerboard averages to grey");
    }
}
