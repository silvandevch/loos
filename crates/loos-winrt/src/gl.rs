//! Software OpenGL 1.x subset (`opengl32`/`glu32`/`wgl`, plus the GDI pixel-format and `SwapBuffers` calls): immediate-mode
//! primitives, matrix stack, Gouraud shading, a depth buffer, homogeneous near-plane clipping, per-fragment linear/exp fog,
//! alpha blending, back/front-face culling and configurable depth func/mask, rasterised on the CPU into the window's
//! client bitmap. Float arguments arrive in XMM registers on x64; the kernel passes `xmm0..3` in [`Process::xmm`].

use crate::{Process, Ret};
use alloc::boxed::Box;
use alloc::collections::BTreeMap;
use alloc::format;
use alloc::rc::Rc;
use alloc::string::String;
use alloc::string::ToString;
use alloc::vec;
use alloc::vec::Vec;
use loos_win32k::Win32k;

/// First syscall number of this table.
pub const GL_BASE: u32 = 0xa00;
const PI: f64 = 3.141_592_653_589_793;

type M = [f64; 16];

fn sin(x: f64) -> f64 {
    let k = (x / (2.0 * PI)) as i64;
    let mut x = x - k as f64 * 2.0 * PI;
    if x > PI {
        x -= 2.0 * PI;
    } else if x < -PI {
        x += 2.0 * PI;
    }
    let x2 = x * x;
    let mut term = x;
    let mut sum = x;
    for n in 1..8 {
        term *= -x2 / ((2 * n) as f64 * (2 * n + 1) as f64);
        sum += term;
    }
    sum
}
fn cos(x: f64) -> f64 {
    sin(x + PI / 2.0)
}
fn sqrt(x: f64) -> f64 {
    if x <= 0.0 {
        return 0.0;
    }
    let mut g = f64::from_bits((x.to_bits() >> 1) + 0x1ff7_a3be_a91d_9b1b);
    for _ in 0..5 {
        g = 0.5 * (g + x / g);
    }
    g
}
fn tan(x: f64) -> f64 {
    sin(x) / cos(x)
}

/// `e^x` for fog falloff, via range reduction + Taylor (core has no exp).
fn floor_g(x: f64) -> f64 {
    let i = x as i64;
    if x < 0.0 && i as f64 != x { i as f64 - 1.0 } else { i as f64 }
}

fn exp_g(x: f64) -> f64 {
    if x < -60.0 {
        return 0.0;
    }
    if x > 60.0 {
        return f64::INFINITY;
    }
    let ln2 = 0.6931471805599453;
    let ni = floor_g(x / ln2) as i64;
    let r = x - ni as f64 * ln2;
    let (mut term, mut sum) = (1.0f64, 1.0f64);
    for k in 1..14 {
        term *= r / k as f64;
        sum += term;
    }
    let mut p = 1.0f64;
    if ni >= 0 {
        for _ in 0..ni {
            p *= 2.0;
        }
    } else {
        for _ in 0..-ni {
            p *= 0.5;
        }
    }
    sum * p
}

const IDENT: M = [1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0];

/// Column-major `a * b`.
fn mul(a: &M, b: &M) -> M {
    let mut r = [0.0; 16];
    for c in 0..4 {
        for row in 0..4 {
            r[c * 4 + row] = (0..4).map(|k| a[k * 4 + row] * b[c * 4 + k]).sum();
        }
    }
    r
}

fn xform(m: &M, v: [f64; 4]) -> [f64; 4] {
    let mut r = [0.0; 4];
    for (row, o) in r.iter_mut().enumerate() {
        *o = (0..4).map(|k| m[k * 4 + row] * v[k]).sum();
    }
    r
}

#[derive(Clone, Copy)]
struct Vtx {
    p: [f64; 4],   // clip-space position (projected later, after clipping)
    c: [f64; 4],
    d: f64,        // eye-space depth, positive in front of the camera
    vary: [f64; 16], // flattened shader varyings (fixed-function path: zero)
}

/// A vertex after projection to window coordinates.
#[derive(Clone, Copy)]
struct PVtx {
    x: f64,
    y: f64,
    z: f64,        // window depth, 0 = near, 1 = far
    c: [f64; 4],
    d: f64,
    vary: [f64; 16],
}

/// Signed distance to clip plane `plane` (0 = left, 1 = right, 2 = bottom,
/// 3 = top, 4 = near, 5 = far); inside is `>= 0`.
fn plane_dist(v: &Vtx, plane: usize) -> f64 {
    match plane {
        0 => v.p[0] + v.p[3],
        1 => v.p[3] - v.p[0],
        2 => v.p[1] + v.p[3],
        3 => v.p[3] - v.p[1],
        4 => v.p[2] + v.p[3],
        _ => v.p[3] - v.p[2],
    }
}

fn lerp_v(a: &Vtx, b: &Vtx, t: f64) -> Vtx {
    Vtx {
        p: [0, 1, 2, 3].map(|i| a.p[i] + (b.p[i] - a.p[i]) * t),
        c: [0, 1, 2, 3].map(|i| a.c[i] + (b.c[i] - a.c[i]) * t),
        d: a.d + (b.d - a.d) * t,
        vary: [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15].map(|i| a.vary[i] + (b.vary[i] - a.vary[i]) * t),
    }
}

/// Sutherland–Hodgman clip of a polygon against the view frustum in
/// homogeneous space, so geometry crossing the near plane (or the eye)
/// is cut correctly instead of vanishing.
fn clip_poly(poly: Vec<Vtx>) -> Vec<Vtx> {
    let mut out = poly;
    for plane in 0..6 {
        if out.is_empty() {
            break;
        }
        let inp = core::mem::take(&mut out);
        let mut prev = *inp.last().unwrap();
        let mut pd = plane_dist(&prev, plane);
        for cur in inp.iter() {
            let cd = plane_dist(cur, plane);
            match (cd >= 0.0, pd >= 0.0) {
                (true, false) => {
                    out.push(lerp_v(&prev, cur, pd / (pd - cd)));
                    out.push(*cur);
                }
                (false, true) => out.push(lerp_v(&prev, cur, pd / (pd - cd))),
                (true, true) => out.push(*cur),
                _ => {}
            }
            prev = *cur;
            pd = cd;
        }
    }
    out
}

/// One blending factor for one channel.
fn blend_fac(code: u32, s: f64, sa: f64, d: f64, da: f64) -> f64 {
    match code {
        0 => 0.0,
        1 => 1.0,
        0x0300 => s,
        0x0301 => 1.0 - s,
        0x0302 => d,
        0x0303 => 1.0 - d,
        0x0304 => sa,
        0x0305 => 1.0 - sa,
        0x0306 => da,
        0x0307 => 1.0 - da,
        0x0308 => sa.min(1.0 - da),
        _ => 1.0,
    }
}

/// One GL context: framebuffer, depth buffer, matrix stacks and the current immediate-mode batch.
pub struct Gl {
    w: i32,
    h: i32,
    color: Vec<u32>,
    depth: Vec<f32>,
    clear: [f64; 4],
    clear_depth: f64,
    mode: u32,
    mv: Vec<M>,
    proj: Vec<M>,
    matrix_mode: u32,
    cur: [f64; 4],
    batch: Option<u32>,
    verts: Vec<Vtx>,
    viewport: (i32, i32, i32, i32),
    depth_test: bool,
    blend: bool,
    blend_s: u32,
    blend_d: u32,
    fog: bool,
    fog_mode: u32,
    fog_density: f64,
    fog_start: f64,
    fog_end: f64,
    fog_color: [f64; 4],
    cull: bool,
    cull_mode: u32,
    front_ccw: bool,
    depth_func: u32,
    depth_mask: bool,
    flat: bool,
    point_size: f64,
    buffers: Vec<Option<GlBuffer>>,
    array_buffer: u32,
    vaos: Vec<Option<GlVao>>,
    vao0: GlVao,
    vao_cur: u32,
    textures: Vec<Option<GlTex>>,
    tex2d: u32,
    shaders: Vec<Option<GlShader>>,
    programs: Vec<Option<GlProgram>>,
    program_cur: u32,
    fs_snap: Option<FsSnap>,
    fbos: Vec<Option<GlFbo>>,
    fb_cur: u32,
    win_w: i32,
    win_h: i32,
    scissor_on: bool,
    sc_x: i32,
    sc_y: i32,
    sc_w: i32,
    sc_h: i32,
    hdc: u32,
}

impl Gl {
    fn new(w: i32, h: i32) -> Gl {
        Gl { w, h, color: alloc::vec![0xff00_0000; (w * h) as usize], depth: alloc::vec![1.0; (w * h) as usize], clear: [0.0, 0.0, 0.0, 1.0], clear_depth: 1.0, mode: 0x1700, mv: alloc::vec![IDENT], proj: alloc::vec![IDENT], matrix_mode: 0x1700, cur: [1.0; 4], batch: None, verts: Vec::new(), viewport: (0, 0, w, h), depth_test: false, blend: false, blend_s: 1, blend_d: 0, fog: false, fog_mode: 0x2601, fog_density: 1.0, fog_start: 0.0, fog_end: 1.0, fog_color: [0.0, 0.0, 0.0, 1.0], cull: false, cull_mode: 0x0405, front_ccw: true, depth_func: 0x0203, depth_mask: true, flat: false, point_size: 1.0, buffers: Vec::new(), array_buffer: 0, vaos: Vec::new(), vao0: Default::default(), vao_cur: 0, textures: Vec::new(), tex2d: 0, shaders: Vec::new(), programs: Vec::new(), program_cur: 0, fs_snap: None, fbos: Vec::new(), fb_cur: 0, win_w: w, win_h: h, scissor_on: false, sc_x: 0, sc_y: 0, sc_w: 0, sc_h: 0, hdc: 0 }
    }

    fn top(&mut self) -> &mut M {
        let s = if self.matrix_mode == 0x1701 { &mut self.proj } else { &mut self.mv };
        s.last_mut().unwrap()
    }

    fn apply(&mut self, m: &M) {
        let t = *self.top();
        *self.top() = mul(&t, m);
    }

    fn vertex(&mut self, x: f64, y: f64, z: f64) {
        let eye = xform(self.mv.last().unwrap(), [x, y, z, 1.0]);
        let clip = xform(self.proj.last().unwrap(), eye);
        self.verts.push(Vtx { p: clip, c: self.cur, d: -eye[2], vary: [0.0; 16] });
    }

    /// Clip-space vertex -> window coordinates (after frustum clipping).
    fn project(&self, v: &Vtx) -> Option<PVtx> {
        if v.p[3] <= 1e-9 {
            return None;
        }
        let (vx, vy, vw, vh) = self.viewport;
        let (nx, ny, nz) = (v.p[0] / v.p[3], v.p[1] / v.p[3], v.p[2] / v.p[3]);
        Some(PVtx {
            x: f64::from(vx) + (nx + 1.0) * 0.5 * f64::from(vw),
            y: f64::from(vy) + (1.0 - (ny + 1.0) * 0.5) * f64::from(vh),
            z: (nz + 1.0) * 0.5,
            c: v.c,
            d: v.d,
            vary: v.vary,
        })
    }

    /// Fog blend amount (0 = unfogged, 1 = fog colour) at eye depth `d`.
    fn fog_amt(&self, d: f64) -> f64 {
        let d = d.max(0.0);
        match self.fog_mode {
            0x0800 => 1.0 - exp_g(-(self.fog_density * d).min(60.0)),
            0x0801 => {
                let t = (self.fog_density * d).min(8.0);
                1.0 - exp_g(-t * t)
            }
            _ => {
                let span = self.fog_end - self.fog_start;
                if span <= 0.0 {
                    if d >= self.fog_end { 1.0 } else { 0.0 }
                } else {
                    ((d - self.fog_start) / span).clamp(0.0, 1.0)
                }
            }
        }
    }

    fn put(&mut self, x: i32, y: i32, z: f64, c0: [f64; 4], d: f64) {
        if x < 0 || y < 0 || x >= self.w || y >= self.h {
            return;
        }
        let i = (y * self.w + x) as usize;
        if self.scissor_on {
            let gy = self.h - 1 - y;
            if x < self.sc_x || x >= self.sc_x + self.sc_w || gy < self.sc_y || gy >= self.sc_y + self.sc_h {
                return;
            }
        }
        if self.depth_test {
            let dep = self.depth[i] as f64;
            let pass = match self.depth_func {
                0x0200 => false,
                0x0201 => z < dep,
                0x0202 => (z - dep).abs() < 1e-12,
                0x0204 => z > dep,
                0x0205 => (z - dep).abs() >= 1e-12,
                0x0207 => true,
                _ => z <= dep,
            };
            if !pass {
                return;
            }
            if self.depth_mask {
                self.depth[i] = z as f32;
            }
        }
        let mut c = c0;
        if self.fog {
            let amt = self.fog_amt(d);
            if amt > 0.0 {
                for k in 0..3 {
                    c[k] += (self.fog_color[k] - c[k]) * amt;
                }
            }
        }
        let q = |v: f64| (v.clamp(0.0, 1.0) * 255.0 + 0.5) as u32;
        if self.blend {
            let dst = self.color[i];
            let dc = [
                f64::from((dst >> 16) & 0xff) / 255.0,
                f64::from((dst >> 8) & 0xff) / 255.0,
                f64::from(dst & 0xff) / 255.0,
                f64::from((dst >> 24) & 0xff) / 255.0,
            ];
            let mut out = [0.0; 4];
            for k in 0..3 {
                out[k] = c[k] * blend_fac(self.blend_s, c[k], c[3], dc[k], dc[3])
                    + dc[k] * blend_fac(self.blend_d, c[k], c[3], dc[k], dc[3]);
            }
            self.color[i] = 0xff00_0000 | q(out[0]) << 16 | q(out[1]) << 8 | q(out[2]);
        } else {
            self.color[i] = 0xff00_0000 | q(c[0]) << 16 | q(c[1]) << 8 | q(c[2]);
        }
    }

    fn tri(&mut self, a: Vtx, b: Vtx, c: Vtx) {
        let poly = clip_poly(alloc::vec![a, b, c]);
        if poly.len() < 3 {
            return;
        }
        let Some(p0) = self.project(&poly[0]) else { return };
        for i in 1..poly.len() - 1 {
            if let (Some(p1), Some(p2)) = (self.project(&poly[i]), self.project(&poly[i + 1])) {
                self.raster(p0, p1, p2);
            }
        }
    }

    fn raster(&mut self, a: PVtx, b: PVtx, c: PVtx) {
        let edge = |p: &PVtx, q: &PVtx, x: f64, y: f64| (q.x - p.x) * (y - p.y) - (q.y - p.y) * (x - p.x);
        let area = edge(&a, &b, c.x, c.y);
        if area.abs() < 1e-9 {
            return;
        }
        if self.cull {
            // Window y grows downward, so a GL counter-clockwise front face
            // has positive signed area here.
            let front = if self.front_ccw { area > 0.0 } else { area < 0.0 };
            match self.cull_mode {
                0x0405 => {
                    if front {
                        return;
                    }
                }
                0x0404 => {
                    if !front {
                        return;
                    }
                }
                0x0408 => return,
                _ => {}
            }
        }
        let min_x = (a.x.min(b.x).min(c.x) as i32).max(0);
        let max_x = (a.x.max(b.x).max(c.x) as i32 + 1).min(self.w - 1);
        let min_y = (a.y.min(b.y).min(c.y) as i32).max(0);
        let max_y = (a.y.max(b.y).max(c.y) as i32 + 1).min(self.h - 1);
        for y in min_y..=max_y {
            for x in min_x..=max_x {
                let (px, py) = (f64::from(x) + 0.5, f64::from(y) + 0.5);
                let (w0, w1, w2) = (edge(&b, &c, px, py) / area, edge(&c, &a, px, py) / area, edge(&a, &b, px, py) / area);
                if w0 < 0.0 || w1 < 0.0 || w2 < 0.0 {
                    continue;
                }
                let z = w0 * a.z + w1 * b.z + w2 * c.z;
                let mut col = if self.flat {
                    a.c
                } else {
                    [0, 1, 2, 3].map(|k| w0 * a.c[k] + w1 * b.c[k] + w2 * c.c[k])
                };
                if self.fs_snap.is_some() {
                    let vary: [f64; 16] = core::array::from_fn(|k| w0 * a.vary[k] + w1 * b.vary[k] + w2 * c.vary[k]);
                    let fscol = {
                        let snap = self.fs_snap.as_ref().unwrap();
                        eval_fragment(snap, &vary, px, f64::from(self.h) - py, z)
                    };
                    if let Some(fc) = fscol {
                        col = fc;
                    }
                }
                self.put(x, y, z, col, w0 * a.d + w1 * b.d + w2 * c.d);
            }
        }
    }

    fn line(&mut self, a: PVtx, b: PVtx) {
        let n = (b.x - a.x).abs().max((b.y - a.y).abs()).max(1.0) as i32;
        for i in 0..=n {
            let t = f64::from(i) / f64::from(n);
            let col = [0, 1, 2, 3].map(|k| a.c[k] + (b.c[k] - a.c[k]) * t);
            self.put((a.x + (b.x - a.x) * t) as i32, (a.y + (b.y - a.y) * t) as i32, a.z + (b.z - a.z) * t, col, a.d + (b.d - a.d) * t);
        }
    }

    fn end(&mut self) {
        let Some(mode) = self.batch.take() else { return };
        let v = core::mem::take(&mut self.verts);
        self.emit(v, mode);
    }

    fn emit(&mut self, v: Vec<Vtx>, mode: u32) {
        match mode {
            0 => {
                let s = (floor_g(self.point_size + 0.5) as i32).clamp(1, 64);
                let h = s / 2;
                for p in &v {
                    if let Some(q) = self.project(p) {
                        for dy in -h..s - h {
                            for dx in -h..s - h {
                                self.put(q.x as i32 + dx, q.y as i32 + dy, q.z, q.c, q.d);
                            }
                        }
                    }
                }
            }
            1 => {
                for pair in v.chunks_exact(2) {
                    if let (Some(a), Some(b)) = (self.project(&pair[0]), self.project(&pair[1])) {
                        self.line(a, b);
                    }
                }
            }
            2 | 3 => {
                for i in 1..v.len() {
                    if let (Some(a), Some(b)) = (self.project(&v[i - 1]), self.project(&v[i])) {
                        self.line(a, b);
                    }
                }
                if mode == 2 && v.len() > 2 {
                    if let (Some(a), Some(b)) = (self.project(&v[v.len() - 1]), self.project(&v[0])) {
                        self.line(a, b);
                    }
                }
            }
            4 => v.chunks_exact(3).for_each(|t| self.tri(t[0], t[1], t[2])),
            5 => {
                for i in 2..v.len() {
                    if i % 2 == 0 { self.tri(v[i - 2], v[i - 1], v[i]) } else { self.tri(v[i - 1], v[i - 2], v[i]) }
                }
            }
            6 | 9 => {
                for i in 2..v.len() {
                    self.tri(v[0], v[i - 1], v[i]);
                }
            }
            7 => v.chunks_exact(4).for_each(|q| {
                self.tri(q[0], q[1], q[2]);
                self.tri(q[0], q[2], q[3]);
            }),
            8 => {
                for q in v.windows(4).step_by(2) {
                    self.tri(q[0], q[1], q[2]);
                    self.tri(q[1], q[3], q[2]);
                }
            }
            _ => {}
        }
    }
}

// ---- OpenGL 4.6-style core state: buffers, VAOs, textures, shaders, ----
// ---- programs, framebuffers.  Immediate mode above still works.      ----

struct GlBuffer {
    data: Vec<u8>,
}

#[derive(Clone, Copy)]
struct Attrib {
    enabled: bool,
    buffer: u32,
    size: i32,
    ty: u32,
    normalized: bool,
    stride: usize,
    offset: usize,
}

impl Default for Attrib {
    fn default() -> Self {
        Attrib { enabled: false, buffer: 0, size: 4, ty: 0x1406, normalized: false, stride: 0, offset: 0 }
    }
}

struct GlVao {
    attribs: [Attrib; 16],
    element_buffer: u32,
}

impl Default for GlVao {
    fn default() -> Self {
        GlVao { attribs: [Attrib::default(); 16], element_buffer: 0 }
    }
}

struct GlTex {
    w: i32,
    h: i32,
    data: Rc<Vec<u32>>,
    linear: bool,
}

#[derive(Clone)]
struct TexSnap {
    w: i32,
    h: i32,
    data: Rc<Vec<u32>>,
    linear: bool,
}

struct GlFbo {
    tex: u32,
    color: Vec<u32>,
    depth: Vec<f32>,
    w: i32,
    h: i32,
}

struct GlShader {
    kind: u32,
    source: String,
    ast: Option<Rc<ShaderAst>>,
    ok: bool,
    log: String,
}

struct GlProgram {
    vs: Option<usize>,
    fs: Option<usize>,
    vs_ast: Option<Rc<ShaderAst>>,
    fs_ast: Option<Rc<ShaderAst>>,
    linked: bool,
    log: String,
    uniforms: BTreeMap<String, Vec<f64>>,
    loc_names: Vec<String>,
    out_offsets: BTreeMap<String, usize>,
}

#[derive(Clone)]
struct ProgSnap {
    vs: Rc<ShaderAst>,
    fs: Option<Rc<ShaderAst>>,
    uniforms: BTreeMap<String, Vec<f64>>,
    out_offsets: BTreeMap<String, usize>,
}

#[derive(Clone)]
struct FsSnap {
    ast: Rc<ShaderAst>,
    uniforms: BTreeMap<String, Vec<f64>>,
    tex: Option<Rc<TexSnap>>,
    out_offsets: BTreeMap<String, usize>,
}

#[derive(Clone)]
struct Decl {
    name: String,
    ncomp: usize,
    loc: Option<i32>,
    is_mat: bool,
}

struct FuncDef {
    params: Vec<(String, usize)>,
    body: Vec<Stmt>,
}

struct ShaderAst {
    ins: Vec<Decl>,
    outs: Vec<Decl>,
    uniforms: Vec<Decl>,
    funcs: BTreeMap<String, FuncDef>,
    main: Vec<Stmt>,
}

enum Expr {
    Num(f64),
    Var(String),
    Swizzle(Box<Expr>, String),
    Index(Box<Expr>, Box<Expr>),
    Ctor(String, Vec<Expr>),
    Call(String, Vec<Expr>),
    Un(String, Box<Expr>),
    Bin(String, Box<Expr>, Box<Expr>),
    Cond(Box<Expr>, Box<Expr>, Box<Expr>),
    PostInc(Box<Expr>, f64),
}

enum Stmt {
    Block(Vec<Stmt>),
    Decl(String, usize, Option<Expr>),
    Assign(Expr, String, Expr),
    Expr(Expr),
    If(Expr, Box<Stmt>, Option<Box<Stmt>>),
    For(Option<Box<Stmt>>, Expr, Option<Expr>, Box<Stmt>),
    While(Expr, Box<Stmt>),
    Return(Option<Expr>),
    Discard,
    Break,
    Continue,
}

// ---- mini GLSL: lexer -------------------------------------------------------

#[derive(Clone, PartialEq)]
enum Tok {
    Id(String),
    Num(f64),
    P(String),
}

fn lex(src: &str) -> Vec<Tok> {
    let cs: Vec<char> = src.chars().collect();
    let mut out = Vec::new();
    let mut i = 0usize;
    while i < cs.len() {
        let c = cs[i];
        if c.is_whitespace() {
            i += 1;
            continue;
        }
        if c == '#' {
            while i < cs.len() && cs[i] != '\n' {
                i += 1;
            }
            continue;
        }
        if c == '/' && i + 1 < cs.len() && cs[i + 1] == '/' {
            while i < cs.len() && cs[i] != '\n' {
                i += 1;
            }
            continue;
        }
        if c == '/' && i + 1 < cs.len() && cs[i + 1] == '*' {
            i += 2;
            while i + 1 < cs.len() && !(cs[i] == '*' && cs[i + 1] == '/') {
                i += 1;
            }
            i = (i + 2).min(cs.len());
            continue;
        }
        if c.is_ascii_alphabetic() || c == '_' {
            let s = i;
            while i < cs.len() && (cs[i].is_ascii_alphanumeric() || cs[i] == '_') {
                i += 1;
            }
            out.push(Tok::Id(cs[s..i].iter().collect()));
            continue;
        }
        if c.is_ascii_digit() || (c == '.' && i + 1 < cs.len() && cs[i + 1].is_ascii_digit()) {
            let s = i;
            let mut seen_exp = false;
            while i < cs.len() {
                let d = cs[i];
                if d.is_ascii_digit() || d == '.' {
                    i += 1;
                } else if (d == 'e' || d == 'E') && !seen_exp {
                    seen_exp = true;
                    i += 1;
                    if i < cs.len() && (cs[i] == '+' || cs[i] == '-') {
                        i += 1;
                    }
                } else {
                    break;
                }
            }
            let txt: String = cs[s..i].iter().collect();
            out.push(Tok::Num(txt.parse::<f64>().unwrap_or(0.0)));
            continue;
        }
        let two: String = cs[i..(i + 2).min(cs.len())].iter().collect();
        if ["++", "--", "+=", "-=", "*=", "/=", "==", "!=", "<=", ">=", "&&", "||"].contains(&two.as_str()) {
            out.push(Tok::P(two));
            i += 2;
            continue;
        }
        out.push(Tok::P(String::from(c)));
        i += 1;
    }
    out
}

fn type_ncomp(s: &str) -> Option<usize> {
    Some(match s {
        "float" | "int" | "uint" | "bool" | "sampler2D" | "sampler" | "void" => 1,
        "vec2" | "ivec2" | "uvec2" | "bvec2" => 2,
        "vec3" | "ivec3" | "uvec3" | "bvec3" => 3,
        "vec4" | "ivec4" | "uvec4" | "bvec4" => 4,
        "mat2" => 4,
        "mat3" => 9,
        "mat4" => 16,
        _ => return None,
    })
}

// ---- mini GLSL: parser ------------------------------------------------------

struct GsP {
    t: Vec<Tok>,
    i: usize,
}

impl GsP {
    fn at_eof(&self) -> bool {
        self.i >= self.t.len()
    }
    fn peek(&self) -> Option<&Tok> {
        self.t.get(self.i)
    }
    fn tok_at(&self, n: usize) -> Option<&Tok> {
        self.t.get(self.i + n)
    }
    fn is_tok(&self, s: &str) -> bool {
        matches!(self.peek(), Some(Tok::Id(x)) if x == s) || matches!(self.peek(), Some(Tok::P(x)) if x == s)
    }
    fn eat(&mut self, s: &str) -> bool {
        if self.is_tok(s) {
            self.i += 1;
            true
        } else {
            false
        }
    }
    fn next_id(&mut self) -> String {
        match self.peek().cloned() {
            Some(Tok::Id(s)) => {
                self.i += 1;
                s
            }
            _ => {
                self.i += 1;
                String::new()
            }
        }
    }
    fn next_num(&mut self) -> f64 {
        match self.peek().cloned() {
            Some(Tok::Num(n)) => {
                self.i += 1;
                n
            }
            _ => {
                self.i += 1;
                0.0
            }
        }
    }
    fn skip_to(&mut self, s: &str) {
        while !self.at_eof() && !self.is_tok(s) {
            self.i += 1;
        }
    }
    fn is_decl_start(&self) -> bool {
        let ty_ok = matches!(self.peek(), Some(Tok::Id(x)) if type_ncomp(x).is_some() && x != "void");
        let name_ok = matches!(self.tok_at(1), Some(Tok::Id(_)));
        ty_ok && name_ok
    }

    fn parse_expr(&mut self) -> Expr {
        self.parse_ternary()
    }
    fn parse_ternary(&mut self) -> Expr {
        let c = self.parse_or();
        if self.eat("?") {
            let a = self.parse_expr();
            self.eat(":");
            let b = self.parse_expr();
            return Expr::Cond(Box::new(c), Box::new(a), Box::new(b));
        }
        c
    }
    fn bin_level(&mut self, sub: fn(&mut Self) -> Expr, ops: &[&str]) -> Expr {
        let mut l = sub(self);
        loop {
            let mut hit = None;
            for op in ops {
                if self.is_tok(op) {
                    hit = Some(*op);
                    break;
                }
            }
            match hit {
                Some(op) => {
                    self.i += 1;
                    let r = sub(self);
                    l = Expr::Bin(op.to_string(), Box::new(l), Box::new(r));
                }
                None => break,
            }
        }
        l
    }
    fn parse_or(&mut self) -> Expr {
        self.bin_level(Self::parse_and, &["||"])
    }
    fn parse_and(&mut self) -> Expr {
        self.bin_level(Self::parse_eq, &["&&"])
    }
    fn parse_eq(&mut self) -> Expr {
        self.bin_level(Self::parse_rel, &["==", "!="])
    }
    fn parse_rel(&mut self) -> Expr {
        self.bin_level(Self::parse_add, &["<=", ">=", "<", ">"])
    }
    fn parse_add(&mut self) -> Expr {
        self.bin_level(Self::parse_mul, &["+", "-"])
    }
    fn parse_mul(&mut self) -> Expr {
        self.bin_level(Self::parse_unary, &["*", "/", "%"])
    }
    fn parse_unary(&mut self) -> Expr {
        for op in ["-", "!", "+"] {
            if self.is_tok(op) {
                self.i += 1;
                let e = self.parse_unary();
                return Expr::Un(op.to_string(), Box::new(e));
            }
        }
        self.parse_postfix()
    }
    fn parse_postfix(&mut self) -> Expr {
        let mut e = self.parse_primary();
        loop {
            if self.eat(".") {
                let s = self.next_id();
                e = Expr::Swizzle(Box::new(e), s);
            } else if self.eat("[") {
                let idx = self.parse_expr();
                self.eat("]");
                e = Expr::Index(Box::new(e), Box::new(idx));
            } else if self.eat("++") {
                e = Expr::PostInc(Box::new(e), 1.0);
            } else if self.eat("--") {
                e = Expr::PostInc(Box::new(e), -1.0);
            } else {
                break;
            }
        }
        e
    }
    fn parse_primary(&mut self) -> Expr {
        match self.peek().cloned() {
            Some(Tok::Num(n)) => {
                self.i += 1;
                Expr::Num(n)
            }
            Some(Tok::P(p)) if p == "(" => {
                self.eat("(");
                let e = self.parse_expr();
                self.eat(")");
                e
            }
            Some(Tok::Id(name)) => {
                self.i += 1;
                if self.eat("(") {
                    let mut args = Vec::new();
                    if !self.eat(")") {
                        loop {
                            args.push(self.parse_expr());
                            if !self.eat(",") {
                                break;
                            }
                        }
                        self.eat(")");
                    }
                    if type_ncomp(&name).is_some() && name != "void" {
                        Expr::Ctor(name, args)
                    } else {
                        Expr::Call(name, args)
                    }
                } else {
                    Expr::Var(name)
                }
            }
            _ => {
                self.i += 1;
                Expr::Num(0.0)
            }
        }
    }

    fn parse_decl_stmt(&mut self) -> Stmt {
        let ty = self.next_id();
        let ncomp = type_ncomp(&ty).unwrap_or(1);
        let name = self.next_id();
        if self.eat("[") {
            self.skip_to("]");
            self.eat("]");
        }
        let init = if self.eat("=") { Some(self.parse_expr()) } else { None };
        self.eat(";");
        Stmt::Decl(name, ncomp, init)
    }

    fn parse_stmt(&mut self) -> Stmt {
        if self.eat("{") {
            let mut v = Vec::new();
            while !self.at_eof() && !self.eat("}") {
                v.push(self.parse_stmt());
            }
            return Stmt::Block(v);
        }
        if self.eat("if") {
            self.eat("(");
            let c = self.parse_expr();
            self.eat(")");
            let t = self.parse_stmt();
            let e = if self.eat("else") { Some(Box::new(self.parse_stmt())) } else { None };
            return Stmt::If(c, Box::new(t), e);
        }
        if self.eat("for") {
            self.eat("(");
            let init = if self.eat(";") {
                None
            } else if self.is_decl_start() {
                Some(Box::new(self.parse_decl_stmt()))
            } else {
                let e = self.parse_expr();
                self.eat(";");
                Some(Box::new(Stmt::Expr(e)))
            };
            let cond = self.parse_expr();
            self.eat(";");
            let inc = if self.is_tok(")") { None } else { Some(self.parse_expr()) };
            self.eat(")");
            let body = self.parse_stmt();
            return Stmt::For(init, cond, inc, Box::new(body));
        }
        if self.eat("while") {
            self.eat("(");
            let c = self.parse_expr();
            self.eat(")");
            let b = self.parse_stmt();
            return Stmt::While(c, Box::new(b));
        }
        if self.eat("return") {
            if self.eat(";") {
                return Stmt::Return(None);
            }
            let e = self.parse_expr();
            self.eat(";");
            return Stmt::Return(Some(e));
        }
        if self.eat("discard") {
            self.eat(";");
            return Stmt::Discard;
        }
        if self.eat("break") {
            self.eat(";");
            return Stmt::Break;
        }
        if self.eat("continue") {
            self.eat(";");
            return Stmt::Continue;
        }
        if self.is_decl_start() {
            return self.parse_decl_stmt();
        }
        let e = self.parse_expr();
        for op in ["+=", "-=", "*=", "/=", "="] {
            if self.is_tok(op) {
                self.i += 1;
                let r = self.parse_expr();
                self.eat(";");
                return Stmt::Assign(e, op.to_string(), r);
            }
        }
        self.eat(";");
        Stmt::Expr(e)
    }

    fn parse_params(&mut self) -> Vec<(String, usize)> {
        // '(' already consumed
        let mut out = Vec::new();
        if self.eat(")") {
            return out;
        }
        if self.is_tok("void") && matches!(self.tok_at(1), Some(Tok::P(x)) if x == ")") {
            self.i += 2;
            return out;
        }
        loop {
            for q in ["in", "out", "inout", "const"] {
                self.eat(q);
            }
            let ty = self.next_id();
            let ncomp = type_ncomp(&ty).unwrap_or(1);
            let name = if matches!(self.peek(), Some(Tok::Id(_))) { self.next_id() } else { String::new() };
            if self.eat("[") {
                self.skip_to("]");
                self.eat("]");
            }
            if !name.is_empty() {
                out.push((name, ncomp));
            }
            if self.eat(",") {
                continue;
            }
            break;
        }
        self.eat(")");
        out
    }
}

fn parse_shader(src: &str) -> Result<ShaderAst, String> {
    let mut p = GsP { t: lex(src), i: 0 };
    let mut ast = ShaderAst { ins: Vec::new(), outs: Vec::new(), uniforms: Vec::new(), funcs: BTreeMap::new(), main: Vec::new() };
    let mut have_main = false;
    while !p.at_eof() {
        if p.eat("precision") {
            p.skip_to(";");
            p.eat(";");
            continue;
        }
        let mut storage = "";
        let mut loc: Option<i32> = None;
        loop {
            if p.eat("layout") {
                p.eat("(");
                loop {
                    if p.at_eof() || p.eat(")") {
                        break;
                    }
                    if p.eat("location") {
                        p.eat("=");
                        loc = Some(p.next_num() as i32);
                    } else if p.eat("[") {
                        p.skip_to("]");
                        p.eat("]");
                    } else {
                        p.i += 1;
                    }
                }
                continue;
            }
            let mut matched = true;
            match p.peek().cloned() {
                Some(Tok::Id(s)) => match s.as_str() {
                    "in" => storage = "in",
                    "out" => storage = "out",
                    "uniform" => storage = "uniform",
                    "attribute" => storage = "in",
                    "varying" => {
                        storage = if storage.is_empty() { "in" } else { storage };
                    }
                    "const" | "invariant" | "highp" | "mediump" | "lowp" | "flat" | "smooth" | "centroid" | "noperspective" => {}
                    _ => matched = false,
                },
                _ => matched = false,
            }
            if matched {
                p.i += 1;
            } else {
                break;
            }
        }
        if p.at_eof() {
            break;
        }
        let ty = match p.peek().cloned() {
            Some(Tok::Id(s)) if type_ncomp(&s).is_some() || s == "void" => {
                p.i += 1;
                s
            }
            _ => {
                p.i += 1;
                continue;
            }
        };
        if ty == "void" {
            continue;
        }
        let mut name = p.next_id();
        if name.is_empty() {
            continue;
        }
        if p.eat("(") {
            let params = p.parse_params();
            if p.eat("{") {
                let mut body = Vec::new();
                while !p.at_eof() && !p.eat("}") {
                    body.push(p.parse_stmt());
                }
                if name == "main" {
                    ast.main = body;
                    have_main = true;
                } else {
                    ast.funcs.insert(name, FuncDef { params, body });
                }
            }
            continue;
        }
        let ncomp = type_ncomp(&ty).unwrap_or(1);
        let is_mat = ty.starts_with("mat");
        loop {
            let mut is_array = false;
            if p.eat("[") {
                p.skip_to("]");
                p.eat("]");
                is_array = true;
            }
            if p.eat("=") {
                let _ = p.parse_expr();
            }
            if !is_array {
                let d = Decl { name: name.clone(), ncomp, loc, is_mat };
                match storage {
                    "in" => ast.ins.push(d),
                    "out" => ast.outs.push(d),
                    "uniform" => ast.uniforms.push(d),
                    _ => {}
                }
            }
            if p.eat(",") {
                name = p.next_id();
                continue;
            }
            break;
        }
        p.eat(";");
    }
    if have_main {
        Ok(ast)
    } else {
        Err("no main() found".to_string())
    }
}

// ---- mini GLSL: evaluator ----------------------------------------------------

type Vars = BTreeMap<String, Vec<f64>>;

enum Flow {
    Norm,
    Ret(Option<Vec<f64>>),
    Discard,
    Break,
    Continue,
}

struct EvalCtx<'a> {
    uniforms: &'a BTreeMap<String, Vec<f64>>,
    tex: Option<&'a TexSnap>,
    funcs: &'a BTreeMap<String, FuncDef>,
    depth: u32,
}

fn pad(mut v: Vec<f64>, n: usize) -> Vec<f64> {
    if v.len() > n {
        v.truncate(n);
    }
    while v.len() < n {
        let f = if n == 4 && v.len() == 3 { 1.0 } else { 0.0 };
        v.push(f);
    }
    v
}

fn pad4(v: &[f64]) -> [f64; 4] {
    let p = pad(v.to_vec(), 4);
    [p[0], p[1], p[2], p[3]]
}

fn truthy(v: &[f64]) -> bool {
    v.first().copied().unwrap_or(0.0) != 0.0
}

fn swz_idx(c: char) -> Option<usize> {
    Some(match c {
        'x' | 'r' | 's' => 0,
        'y' | 'g' | 't' => 1,
        'z' | 'b' | 'p' => 2,
        'w' | 'a' | 'q' => 3,
        _ => return None,
    })
}

fn log_g(x: f64) -> f64 {
    if !(x > 0.0) {
        return 0.0;
    }
    let bits = x.to_bits();
    let e = ((bits >> 52) & 0x7ff) as i64 - 1023;
    let m = f64::from_bits((bits & !(0x7ffu64 << 52)) | (1023u64 << 52));
    let z = (m - 1.0) / (m + 1.0);
    let z2 = z * z;
    let (mut term, mut sum) = (z, z);
    for k in 1..12 {
        term *= z2;
        sum += term / (2 * k + 1) as f64;
    }
    e as f64 * 0.6931471805599453 + 2.0 * sum
}

fn comp2(l: &[f64], r: &[f64], f: impl Fn(f64, f64) -> f64) -> Vec<f64> {
    let n = l.len().max(r.len()).max(1);
    (0..n)
        .map(|i| {
            let a = l.get(i).copied().unwrap_or_else(|| l.first().copied().unwrap_or(0.0));
            let b = r.get(i).copied().unwrap_or_else(|| r.first().copied().unwrap_or(0.0));
            f(a, b)
        })
        .collect()
}

fn binop(op: &str, l: Vec<f64>, r: Vec<f64>) -> Vec<f64> {
    match op {
        "&&" => vec![if truthy(&l) && truthy(&r) { 1.0 } else { 0.0 }],
        "||" => vec![if truthy(&l) || truthy(&r) { 1.0 } else { 0.0 }],
        "==" | "!=" | "<" | "<=" | ">" | ">=" => {
            let a = l.first().copied().unwrap_or(0.0);
            let b = r.first().copied().unwrap_or(0.0);
            let t = match op {
                "==" => a == b,
                "!=" => a != b,
                "<" => a < b,
                "<=" => a <= b,
                ">" => a > b,
                _ => a >= b,
            };
            vec![if t { 1.0 } else { 0.0 }]
        }
        "*" if l.len() == 16 && r.len() == 16 => (0..16)
            .map(|i| {
                let (col, row) = (i / 4, i % 4);
                (0..4).map(|k| l[k * 4 + row] * r[col * 4 + k]).sum()
            })
            .collect(),
        "*" if l.len() == 16 && r.len() >= 4 => (0..4)
            .map(|row| (0..4).map(|k| l[k * 4 + row] * r[k]).sum())
            .collect(),
        "*" if r.len() == 16 && l.len() >= 4 => (0..4)
            .map(|col| (0..4).map(|k| l[k] * r[col * 4 + k]).sum())
            .collect(),
        "*" if l.len() == 16 && r.len() == 1 => l.iter().map(|x| x * r[0]).collect(),
        "*" if r.len() == 16 && l.len() == 1 => r.iter().map(|x| x * l[0]).collect(),
        "+" => comp2(&l, &r, |a, b| a + b),
        "-" => comp2(&l, &r, |a, b| a - b),
        "*" => comp2(&l, &r, |a, b| a * b),
        "/" => comp2(&l, &r, |a, b| a / b),
        "%" => comp2(&l, &r, |a, b| if b == 0.0 { 0.0 } else { a - b * floor_g(a / b) }),
        _ => vec![0.0],
    }
}

fn get_var(vars: &Vars, ctx: &EvalCtx, name: &str) -> Vec<f64> {
    if let Some(v) = vars.get(name) {
        return v.clone();
    }
    if let Some(v) = ctx.uniforms.get(name) {
        return v.clone();
    }
    vec![0.0]
}

fn write_target(t: &Expr, val: Vec<f64>, vars: &mut Vars, ctx: &mut EvalCtx) {
    match t {
        Expr::Var(name) => {
            let len = vars.get(name).map(|v| v.len()).unwrap_or(val.len()).max(1);
            vars.insert(name.clone(), pad(val, len));
        }
        Expr::Swizzle(base, pat) => {
            if let Expr::Var(name) = &**base {
                let mut cur = pad(vars.get(name).cloned().unwrap_or_default(), 4);
                for (k, ch) in pat.chars().enumerate() {
                    if let Some(idx) = swz_idx(ch) {
                        cur[idx] = val.get(k).copied().unwrap_or_else(|| val.first().copied().unwrap_or(0.0));
                    }
                }
                vars.insert(name.clone(), cur);
            }
        }
        Expr::Index(base, idxe) => {
            if let Expr::Var(name) = &**base {
                let i = eval(idxe, vars, ctx).first().copied().unwrap_or(0.0) as usize;
                let mut cur = vars.get(name).cloned().unwrap_or_default();
                if cur.len() == 16 {
                    for k in 0..4 {
                        let j = i * 4 + k;
                        if j < 16 {
                            cur[j] = val.get(k).copied().unwrap_or(0.0);
                        }
                    }
                } else {
                    if i >= cur.len() {
                        cur.resize(i + 1, 0.0);
                    }
                    cur[i] = val.first().copied().unwrap_or(0.0);
                }
                vars.insert(name.clone(), cur);
            }
        }
        _ => {}
    }
}

fn sample_texture(tex: Option<&TexSnap>, uv: &[f64]) -> Vec<f64> {
    let Some(t) = tex else {
        return vec![1.0, 0.0, 1.0, 1.0];
    };
    if t.w <= 0 || t.h <= 0 {
        return vec![0.0, 0.0, 0.0, 1.0];
    }
    let (u, v) = (uv.first().copied().unwrap_or(0.0), uv.get(1).copied().unwrap_or(0.0));
    let px = t.data.as_ref();
    let fetch = |x: i32, y: i32| -> Vec<f64> {
        let x = ((x % t.w) + t.w) % t.w;
        let y = ((y % t.h) + t.h) % t.h;
        let c = px.get((y * t.w + x) as usize).copied().unwrap_or(0xff00_0000);
        vec![
            f64::from((c >> 16) & 0xff) / 255.0,
            f64::from((c >> 8) & 0xff) / 255.0,
            f64::from(c & 0xff) / 255.0,
            f64::from((c >> 24) & 0xff) / 255.0,
        ]
    };
    if t.linear {
        let fx = u * f64::from(t.w) - 0.5;
        let fy = v * f64::from(t.h) - 0.5;
        let x0 = floor_g(fx) as i32;
        let y0 = floor_g(fy) as i32;
        let (tx, ty) = (fx - x0 as f64, fy - y0 as f64);
        let (c00, c10, c01, c11) = (fetch(x0, y0), fetch(x0 + 1, y0), fetch(x0, y0 + 1), fetch(x0 + 1, y0 + 1));
        (0..4)
            .map(|k| c00[k] * (1.0 - tx) * (1.0 - ty) + c10[k] * tx * (1.0 - ty) + c01[k] * (1.0 - tx) * ty + c11[k] * tx * ty)
            .collect()
    } else {
        let fu = u - floor_g(u);
        let fv = v - floor_g(v);
        fetch((fu * f64::from(t.w)) as i32, (fv * f64::from(t.h)) as i32)
    }
}

fn eval_call(name: &str, args: Vec<Vec<f64>>, vars: &mut Vars, ctx: &mut EvalCtx) -> Vec<f64> {
    let a = |i: usize| args.get(i).cloned().unwrap_or_default();
    let sc = |i: usize| args.get(i).and_then(|v| v.first()).copied().unwrap_or(0.0);
    let uni = |v: Vec<f64>| v;
    match name {
        "dot" => vec![a(0).iter().zip(a(1).iter()).map(|(x, y)| x * y).sum()],
        "cross" => {
            let x = pad(a(0), 3);
            let y = pad(a(1), 3);
            vec![x[1] * y[2] - x[2] * y[1], x[2] * y[0] - x[0] * y[2], x[0] * y[1] - x[1] * y[0]]
        }
        "length" => {
            let v = a(0);
            vec![sqrt(v.iter().map(|x| x * x).sum())]
        }
        "normalize" => {
            let v = a(0);
            let l = sqrt(v.iter().map(|x| x * x).sum());
            if l > 0.0 {
                v.iter().map(|x| x / l).collect()
            } else {
                v
            }
        }
        "mix" => comp2(&a(0), &a(1), |x, y| x).iter().enumerate().map(|(i, _)| {
            let t = a(2).get(i).copied().unwrap_or_else(|| a(2).first().copied().unwrap_or(0.0));
            a(0).get(i).copied().unwrap_or(0.0) + (a(1).get(i).copied().unwrap_or(0.0) - a(0).get(i).copied().unwrap_or(0.0)) * t
        }).collect(),
        "clamp" => comp2(&a(0), &a(1).iter().zip(a(2).iter()).map(|(x, _)| *x).collect::<Vec<_>>(), |x, lo| {
            x.max(lo)
        })
        .iter()
        .enumerate()
        .map(|(i, v)| v.min(a(2).get(i).copied().unwrap_or_else(|| a(2).first().copied().unwrap_or(0.0))))
        .collect(),
        "min" => comp2(&a(0), &a(1), |x, y| x.min(y)),
        "max" => comp2(&a(0), &a(1), |x, y| x.max(y)),
        "abs" => uni(a(0).iter().map(|x| x.abs()).collect()),
        "sign" => uni(a(0).iter().map(|x| if *x > 0.0 { 1.0 } else if *x < 0.0 { -1.0 } else { 0.0 }).collect()),
        "floor" => uni(a(0).iter().map(|x| floor_g(*x)).collect()),
        "ceil" => uni(a(0).iter().map(|x| -floor_g(-*x)).collect()),
        "fract" => uni(a(0).iter().map(|x| x - floor_g(*x)).collect()),
        "mod" => binop("%", a(0), a(1)),
        "pow" => comp2(&a(0), &a(1), |x, y| exp_g(y * log_g(x.max(0.0)))),
        "exp" => uni(a(0).iter().map(|x| exp_g(*x)).collect()),
        "exp2" => uni(a(0).iter().map(|x| exp_g(*x * 0.6931471805599453)).collect()),
        "log" => uni(a(0).iter().map(|x| log_g(*x)).collect()),
        "log2" => uni(a(0).iter().map(|x| log_g(*x) / 0.6931471805599453).collect()),
        "sqrt" => uni(a(0).iter().map(|x| sqrt(*x)).collect()),
        "inversesqrt" => uni(a(0).iter().map(|x| if *x > 0.0 { 1.0 / sqrt(*x) } else { 0.0 }).collect()),
        "sin" => uni(a(0).iter().map(|x| sin(*x)).collect()),
        "cos" => uni(a(0).iter().map(|x| cos(*x)).collect()),
        "tan" => uni(a(0).iter().map(|x| tan(*x)).collect()),
        "asin" => uni(a(0).iter().map(|x| asin_g(*x)).collect()),
        "acos" => uni(a(0).iter().map(|x| PI / 2.0 - asin_g(*x)).collect()),
        "atan" => {
            if args.len() >= 2 {
                uni(a(0).iter().zip(a(1).iter()).map(|(y, x)| atan2_g(*y, *x)).collect())
            } else {
                uni(a(0).iter().map(|x| atan2_g(*x, 1.0)).collect())
            }
        }
        "sinh" => uni(a(0).iter().map(|x| (exp_g(*x) - exp_g(-*x)) * 0.5).collect()),
        "cosh" => uni(a(0).iter().map(|x| (exp_g(*x) + exp_g(-*x)) * 0.5).collect()),
        "step" => comp2(&a(1), &a(0), |x, e| if x >= e { 1.0 } else { 0.0 }),
        "smoothstep" => {
            let (e0, e1, x) = (a(0), a(1), a(2));
            let n = x.len().max(e0.len()).max(e1.len()).max(1);
            (0..n)
                .map(|i| {
                    let (lo, hi, xv) = (
                        e0.get(i).copied().unwrap_or_else(|| e0.first().copied().unwrap_or(0.0)),
                        e1.get(i).copied().unwrap_or_else(|| e1.first().copied().unwrap_or(0.0)),
                        x.get(i).copied().unwrap_or_else(|| x.first().copied().unwrap_or(0.0)),
                    );
                    let span = hi - lo;
                    let t = if span == 0.0 { 0.0 } else { ((xv - lo) / span).clamp(0.0, 1.0) };
                    t * t * (3.0 - 2.0 * t)
                })
                .collect()
        }
        "reflect" => {
            let (i, n) = (a(0), a(1));
            let d: f64 = i.iter().zip(n.iter()).map(|(x, y)| x * y).sum();
            comp2(&i, &n.iter().map(|x| x * (2.0 * d)).collect::<Vec<_>>(), |x, y| x - y)
        }
        "texture" | "texture2D" | "textureLod" => sample_texture(ctx.tex, &a(1)),
        "texelFetch" => {
            let (uv, lod) = (a(1), sc(2));
            let _ = lod;
            sample_texture(ctx.tex, &uv.iter().map(|x| (x + 0.5) / f64::from(ctx.tex.map(|t| t.w).unwrap_or(1).max(1))).collect::<Vec<_>>())
        }
        _ => {
            if let Some(f) = ctx.funcs.get(name) {
                if ctx.depth >= 24 {
                    return vec![0.0];
                }
                let mut local: Vars = BTreeMap::new();
                for (idx, (pname, pn)) in f.params.iter().enumerate() {
                    local.insert(pname.clone(), pad(a(idx), *pn));
                }
                ctx.depth += 1;
                let flow = exec(&f.body, &mut local, ctx);
                ctx.depth -= 1;
                match flow {
                    Flow::Ret(Some(v)) => v,
                    _ => vec![0.0],
                }
            } else {
                vec![0.0]
            }
        }
    }
}

fn asin_g(x: f64) -> f64 {
    let x = x.clamp(-1.0, 1.0);
    // atan2(x, sqrt(1-x^2)) with a polynomial atan below.
    atan2_g(x, sqrt(1.0 - x * x))
}

fn atan2_g(y: f64, x: f64) -> f64 {
    if x > 0.0 {
        atan_g(y / x)
    } else if x < 0.0 {
        if y >= 0.0 {
            atan_g(y / x) + PI
        } else {
            atan_g(y / x) - PI
        }
    } else if y > 0.0 {
        PI / 2.0
    } else if y < 0.0 {
        -PI / 2.0
    } else {
        0.0
    }
}

fn atan_g(x: f64) -> f64 {
    // Argument reduction + Taylor series.
    let (sign, x) = if x < 0.0 { (-1.0, -x) } else { (1.0, x) };
    let (mut base, mut x) = (0.0f64, x);
    if x > 1.0 {
        base = PI / 2.0;
        x = 1.0 / x;
    }
    // atan(x) = PI/4 +/- atan((x-1)/(x+1)) style reduction for speed.
    let mut adj = 0.0;
    if x > 0.41421356 {
        adj = PI / 4.0;
        x = (x - 1.0) / (x + 1.0);
    }
    let x2 = x * x;
    let (mut term, mut sum) = (x, x);
    let mut s = 1.0;
    for k in 1..16 {
        term *= x2;
        s = -s;
        sum += s * term / (2 * k + 1) as f64;
    }
    sign * (base + adj + if base > 0.0 { -sum } else { sum })
}

fn eval(e: &Expr, vars: &mut Vars, ctx: &mut EvalCtx) -> Vec<f64> {
    match e {
        Expr::Num(n) => vec![*n],
        Expr::Var(name) => get_var(vars, ctx, name),
        Expr::Swizzle(base, pat) => {
            let b = eval(base, vars, ctx);
            pat.chars()
                .map(|c| swz_idx(c).and_then(|i| b.get(i).copied()).unwrap_or(0.0))
                .collect()
        }
        Expr::Index(base, idx) => {
            let b = eval(base, vars, ctx);
            let i = eval(idx, vars, ctx).first().copied().unwrap_or(0.0) as usize;
            if b.len() == 16 {
                (0..4).map(|k| b.get(i * 4 + k).copied().unwrap_or(0.0)).collect()
            } else {
                vec![b.get(i).copied().unwrap_or(0.0)]
            }
        }
        Expr::Un(op, inner) => {
            let v = eval(inner, vars, ctx);
            match op.as_str() {
                "-" => v.iter().map(|x| -x).collect(),
                "!" => vec![if truthy(&v) { 0.0 } else { 1.0 }],
                _ => v,
            }
        }
        Expr::Bin(op, l, r) => {
            let lv = eval(l, vars, ctx);
            let rv = eval(r, vars, ctx);
            binop(op, lv, rv)
        }
        Expr::Cond(c, a, b) => {
            if truthy(&eval(c, vars, ctx)) {
                eval(a, vars, ctx)
            } else {
                eval(b, vars, ctx)
            }
        }
        Expr::PostInc(target, delta) => {
            let old = eval(target, vars, ctx);
            let nv = comp2(&old, &[*delta], |x, y| x + y);
            write_target(target, nv, vars, ctx);
            old
        }
        Expr::Ctor(name, args) => {
            let mut flat: Vec<f64> = Vec::new();
            for a in args {
                flat.extend(eval(a, vars, ctx));
            }
            match name.as_str() {
                "mat4" => {
                    if flat.len() >= 16 {
                        flat.truncate(16);
                        flat
                    } else if flat.len() == 1 {
                        let s = flat[0];
                        (0..16).map(|i| if i % 5 == 0 { s } else { 0.0 }).collect()
                    } else {
                        pad(flat, 16)
                    }
                }
                "mat3" => pad(flat, 9),
                "mat2" => pad(flat, 4),
                "vec2" | "ivec2" | "uvec2" | "bvec2" => pad(flat, 2),
                "vec3" | "ivec3" | "uvec3" | "bvec3" => pad(flat, 3),
                "vec4" | "ivec4" | "uvec4" | "bvec4" => pad(flat, 4),
                "int" | "uint" => vec![floor_g(flat.first().copied().unwrap_or(0.0))],
                _ => flat,
            }
        }
        Expr::Call(name, args) => {
            let mut vals = Vec::new();
            for a in args {
                vals.push(eval(a, vars, ctx));
            }
            eval_call(name, vals, vars, ctx)
        }
    }
}

fn exec(stmts: &[Stmt], vars: &mut Vars, ctx: &mut EvalCtx) -> Flow {
    for s in stmts {
        let f = exec_one(s, vars, ctx);
        match f {
            Flow::Norm => {}
            other => return other,
        }
    }
    Flow::Norm
}

fn exec_one(s: &Stmt, vars: &mut Vars, ctx: &mut EvalCtx) -> Flow {
    match s {
        Stmt::Block(v) => exec(v, vars, ctx),
        Stmt::Decl(name, ncomp, init) => {
            let v = init.as_ref().map(|e| eval(e, vars, ctx)).unwrap_or_default();
            vars.insert(name.clone(), pad(v, *ncomp));
            Flow::Norm
        }
        Stmt::Assign(target, op, rhs) => {
            let rv = eval(rhs, vars, ctx);
            let val = if op == "=" {
                rv
            } else {
                let cur = eval(target, vars, ctx);
                binop(&op[..1], cur, rv)
            };
            write_target(target, val, vars, ctx);
            Flow::Norm
        }
        Stmt::Expr(e) => {
            eval(e, vars, ctx);
            Flow::Norm
        }
        Stmt::If(c, t, els) => {
            if truthy(&eval(c, vars, ctx)) {
                exec_one(t, vars, ctx)
            } else if let Some(e) = els {
                exec_one(e, vars, ctx)
            } else {
                Flow::Norm
            }
        }
        Stmt::While(c, body) => {
            let mut guard = 0u32;
            while guard < 100_000 && truthy(&eval(c, vars, ctx)) {
                guard += 1;
                match exec_one(body, vars, ctx) {
                    Flow::Norm | Flow::Continue => {}
                    Flow::Break => break,
                    other => return other,
                }
            }
            Flow::Norm
        }
        Stmt::For(init, cond, inc, body) => {
            if let Some(i) = init {
                match exec_one(i, vars, ctx) {
                    Flow::Norm => {}
                    other => return other,
                }
            }
            let mut guard = 0u32;
            while guard < 100_000 {
                guard += 1;
                if !truthy(&eval(cond, vars, ctx)) {
                    break;
                }
                match exec_one(body, vars, ctx) {
                    Flow::Norm | Flow::Continue => {}
                    Flow::Break => break,
                    other => return other,
                }
                if let Some(ie) = inc {
                    eval(ie, vars, ctx);
                }
            }
            Flow::Norm
        }
        Stmt::Return(e) => Flow::Ret(e.as_ref().map(|x| eval(x, vars, ctx))),
        Stmt::Discard => Flow::Discard,
        Stmt::Break => Flow::Break,
        Stmt::Continue => Flow::Continue,
    }
}

fn run_vs(ast: &ShaderAst, uniforms: &BTreeMap<String, Vec<f64>>, attribs: &BTreeMap<i32, Vec<f64>>, vertex_id: u32, mv: &M, proj: &M) -> (Vec<f64>, Vars) {
    let mut vars: Vars = BTreeMap::new();
    for (idx, d) in ast.ins.iter().enumerate() {
        let loc = d.loc.unwrap_or(idx as i32);
        let v = attribs.get(&loc).cloned();
        let val = match v {
            Some(v) => pad(v, d.ncomp),
            None => {
                if d.ncomp == 4 {
                    vec![0.0, 0.0, 0.0, 1.0]
                } else {
                    pad(Vec::new(), d.ncomp)
                }
            }
        };
        vars.insert(d.name.clone(), val);
    }
    for d in &ast.uniforms {
        let v = uniforms.get(&d.name).cloned().unwrap_or_default();
        vars.insert(d.name.clone(), pad(v, d.ncomp));
    }
    vars.insert("gl_Position".to_string(), vec![0.0, 0.0, 0.0, 1.0]);
    vars.insert("gl_VertexID".to_string(), vec![vertex_id as f64]);
    vars.insert("gl_ModelViewMatrix".to_string(), mv.to_vec());
    vars.insert("gl_ProjectionMatrix".to_string(), proj.to_vec());
    vars.insert("gl_ModelViewProjectionMatrix".to_string(), mul(proj, mv).to_vec());
    let mut ctx = EvalCtx { uniforms, tex: None, funcs: &ast.funcs, depth: 0 };
    exec(&ast.main, &mut vars, &mut ctx);
    let clip = vars.get("gl_Position").cloned().unwrap_or_default();
    (clip, vars)
}

fn eval_fragment(snap: &FsSnap, vary: &[f64; 16], fx: f64, fy: f64, z: f64) -> Option<[f64; 4]> {
    let ast = &snap.ast;
    let mut vars: Vars = BTreeMap::new();
    for d in &ast.ins {
        let val = match snap.out_offsets.get(&d.name) {
            Some(&off) => (0..d.ncomp).map(|k| vary.get(off + k).copied().unwrap_or(0.0)).collect(),
            None => pad(Vec::new(), d.ncomp),
        };
        vars.insert(d.name.clone(), val);
    }
    for d in &ast.uniforms {
        let v = snap.uniforms.get(&d.name).cloned().unwrap_or_default();
        vars.insert(d.name.clone(), pad(v, d.ncomp));
    }
    vars.insert("gl_FragColor".to_string(), vec![0.0, 0.0, 0.0, 1.0]);
    vars.insert("gl_FragCoord".to_string(), vec![fx, fy, z, 1.0]);
    let mut ctx = EvalCtx { uniforms: &snap.uniforms, tex: snap.tex.as_deref(), funcs: &ast.funcs, depth: 0 };
    match exec(&ast.main, &mut vars, &mut ctx) {
        Flow::Discard => None,
        _ => {
            let c = match ast.outs.first() {
                Some(d) => vars.get(&d.name).cloned().unwrap_or_default(),
                None => vars.get("gl_FragColor").cloned().unwrap_or_default(),
            };
            Some(pad4(&c))
        }
    }
}

impl Gl {
    fn cur_vao(&self) -> &GlVao {
        if self.vao_cur == 0 {
            &self.vao0
        } else {
            self.vaos.get((self.vao_cur - 1) as usize).and_then(|o| o.as_ref()).unwrap_or(&self.vao0)
        }
    }

    fn cur_vao_mut(&mut self) -> &mut GlVao {
        if self.vao_cur == 0 {
            &mut self.vao0
        } else {
            let ix = (self.vao_cur - 1) as usize;
            if ix >= self.vaos.len() {
                self.vaos.resize_with(ix + 1, || None);
            }
            if self.vaos[ix].is_none() {
                self.vaos[ix] = Some(GlVao::default());
            }
            self.vaos[ix].as_mut().unwrap()
        }
    }

    fn tex_snapshot(&self) -> Option<Rc<TexSnap>> {
        if self.tex2d == 0 {
            return None;
        }
        self.textures.get((self.tex2d - 1) as usize).and_then(|o| o.as_ref()).map(|t| {
            Rc::new(TexSnap { w: t.w, h: t.h, data: t.data.clone(), linear: t.linear })
        })
    }

    fn set_framebuffer(&mut self, id: u32) {
        if id == self.fb_cur {
            return;
        }
        match self.fb_cur {
            0 => {}
            old => {
                let ix = (old - 1) as usize;
                let texid = self.fbos.get(ix).and_then(|o| o.as_ref()).map(|f| f.tex).unwrap_or(0);
                if texid != 0 {
                    let data = Rc::new(self.color.clone());
                    if let Some(t) = self.textures.get_mut((texid - 1) as usize).and_then(|o| o.as_mut()) {
                        t.data = data;
                    }
                }
                if let Some(f) = self.fbos.get_mut(ix).and_then(|o| o.as_mut()) {
                    core::mem::swap(&mut self.color, &mut f.color);
                    core::mem::swap(&mut self.depth, &mut f.depth);
                    f.w = self.w;
                    f.h = self.h;
                }
            }
        }
        match id {
            0 => {
                self.w = self.win_w;
                self.h = self.win_h;
            }
            nid => {
                let ix = (nid - 1) as usize;
                if ix >= self.fbos.len() {
                    self.fbos.resize_with(ix + 1, || None);
                }
                if self.fbos[ix].is_none() {
                    self.fbos[ix] = Some(GlFbo { tex: 0, color: Vec::new(), depth: Vec::new(), w: 0, h: 0 });
                }
                let texid = self.fbos[ix].as_ref().unwrap().tex;
                {
                    let f = self.fbos[ix].as_mut().unwrap();
                    core::mem::swap(&mut self.color, &mut f.color);
                    core::mem::swap(&mut self.depth, &mut f.depth);
                    self.w = f.w;
                    self.h = f.h;
                }
                if texid != 0 {
                    if let Some(t) = self.textures.get((texid - 1) as usize).and_then(|o| o.as_ref()) {
                        if t.w > 0 && self.color.is_empty() {
                            self.color = t.data.as_ref().clone();
                            self.w = t.w;
                            self.h = t.h;
                            self.depth = alloc::vec![1.0; (self.w * self.h).max(0) as usize];
                        }
                    }
                }
                if self.color.is_empty() && self.w > 0 && self.h > 0 {
                    self.color = alloc::vec![0xff00_0000; (self.w * self.h) as usize];
                }
                if self.depth.len() != (self.w * self.h).max(0) as usize {
                    self.depth = alloc::vec![1.0; (self.w * self.h).max(0) as usize];
                }
            }
        }
        self.fb_cur = id;
    }

    fn attrib_value(&self, loc: usize, vi: u32) -> [f64; 4] {
        let mut out = [0.0, 0.0, 0.0, 1.0];
        if loc >= 16 {
            return out;
        }
        let att = self.cur_vao().attribs[loc];
        if att.buffer == 0 {
            return out;
        }
        let buf = match self.buffers.get((att.buffer - 1) as usize) {
            Some(Some(b)) => b,
            _ => return out,
        };
        let cs = match att.ty {
            0x1400 | 0x1401 => 1usize,
            0x1402 | 0x1403 => 2usize,
            _ => 4usize,
        };
        let stride = if att.stride == 0 { (att.size.max(1) as usize) * cs } else { att.stride };
        let base = att.offset + vi as usize * stride;
        let rd = |o: usize, n: usize| -> u64 {
            let mut v = 0u64;
            for k in 0..n {
                v |= (buf.data.get(base + o + k).copied().unwrap_or(0) as u64) << (8 * k);
            }
            v
        };
        for c in 0..(att.size.clamp(0, 4) as usize) {
            let o = c * cs;
            out[c] = match att.ty {
                0x1406 => f64::from(f32::from_bits(rd(o, 4) as u32)),
                0x1401 => {
                    let v = rd(o, 1) as f64;
                    if att.normalized { v / 255.0 } else { v }
                }
                0x1400 => {
                    let v = rd(o, 1) as i8 as f64;
                    if att.normalized { (v / 127.0).clamp(-1.0, 1.0) } else { v }
                }
                0x1403 => {
                    let v = rd(o, 2) as f64;
                    if att.normalized { v / 65535.0 } else { v }
                }
                0x1402 => {
                    let v = rd(o, 2) as u16 as i16 as f64;
                    if att.normalized { (v / 32767.0).clamp(-1.0, 1.0) } else { v }
                }
                0x1405 => rd(o, 4) as f64,
                _ => rd(o, 4) as u32 as i32 as f64,
            };
        }
        out
    }

    fn make_vertex(&self, vi: u32, prog: &Option<ProgSnap>) -> Vtx {
        let pos = self.attrib_value(0, vi);
        let eye = xform(self.mv.last().unwrap(), [pos[0], pos[1], pos[2], 1.0]);
        let d = -eye[2];
        if let Some(p) = prog {
            let mut attribs_map: BTreeMap<i32, Vec<f64>> = BTreeMap::new();
            for loc in 0..16 {
                if self.cur_vao().attribs[loc].enabled {
                    attribs_map.insert(loc as i32, self.attrib_value(loc, vi).to_vec());
                }
            }
            let (clipv, vars) = run_vs(&p.vs, &p.uniforms, &attribs_map, vi, self.mv.last().unwrap(), self.proj.last().unwrap());
            let mut vary = [0.0; 16];
            for (name, off) in &p.out_offsets {
                if let Some(v) = vars.get(name) {
                    for k in 0..v.len().min(4) {
                        if off + k < 16 {
                            vary[off + k] = v[k];
                        }
                    }
                }
            }
            let color = match p.vs.outs.first() {
                Some(first) => vars.get(&first.name).map(|v| pad4(v)).unwrap_or(self.cur),
                None => {
                    if self.cur_vao().attribs[1].enabled {
                        self.attrib_value(1, vi)
                    } else {
                        self.cur
                    }
                }
            };
            Vtx { p: pad4(&clipv), c: color, d, vary }
        } else {
            let clip = xform(self.proj.last().unwrap(), eye);
            let color = if self.cur_vao().attribs[1].enabled { self.attrib_value(1, vi) } else { self.cur };
            Vtx { p: clip, c: color, d, vary: [0.0; 16] }
        }
    }

    fn draw_indexed(&mut self, mode: u32, indices: &[u32]) {
        let prog = if self.program_cur > 0 {
            self.programs
                .get((self.program_cur - 1) as usize)
                .and_then(|o| o.as_ref())
                .filter(|p| p.linked)
                .and_then(|p| {
                    p.vs_ast.clone().map(|vs| ProgSnap {
                        vs,
                        fs: p.fs_ast.clone(),
                        uniforms: p.uniforms.clone(),
                        out_offsets: p.out_offsets.clone(),
                    })
                })
        } else {
            None
        };
        if let Some(p) = &prog {
            if let Some(fs) = &p.fs {
                self.fs_snap = Some(FsSnap {
                    ast: fs.clone(),
                    uniforms: p.uniforms.clone(),
                    tex: self.tex_snapshot(),
                    out_offsets: p.out_offsets.clone(),
                });
            }
        }
        let mut verts = Vec::with_capacity(indices.len());
        for &vi in indices {
            verts.push(self.make_vertex(vi, &prog));
        }
        self.emit(verts, mode);
        self.fs_snap = None;
    }

    fn draw_arrays(&mut self, mode: u32, first: i32, count: i32) {
        if count <= 0 {
            return;
        }
        let idx: Vec<u32> = (0..count).map(|i| (first + i).max(0) as u32).collect();
        self.draw_indexed(mode, &idx);
    }
}

const NAMES: &[&str] = &[
    "wglCreateContext", "wglMakeCurrent", "wglDeleteContext", "wglGetCurrentContext", "wglGetProcAddress", "ChoosePixelFormat",
    "SetPixelFormat", "GetPixelFormat", "DescribePixelFormat", "SwapBuffers", "glClearColor", "glClear", "glClearDepth", "glViewport",
    "glMatrixMode", "glLoadIdentity", "glPushMatrix", "glPopMatrix", "glTranslatef", "glScalef", "glRotatef", "glOrtho", "glFrustum",
    "gluPerspective", "glBegin", "glEnd", "glVertex2f", "glVertex3f", "glVertex2d", "glVertex3d", "glVertex2i", "glVertex3i",
    "glVertex3fv", "glColor3f", "glColor4f", "glColor3ub", "glColor4ub", "glColor3fv", "glEnable", "glDisable", "glTranslated",
    "glRotated", "glScaled", "glColor3d", "glFlush", "glFinish", "glGetError", "glShadeModel", "glDepthFunc", "glHint", "glPolygonMode",
    "glCullFace", "glFrontFace", "glLineWidth", "glPointSize", "glBlendFunc", "glNormal3f", "glTexCoord2f", "glDepthMask",
    "glLightfv", "glMaterialfv", "glColorMaterial", "glLightModelfv", "glGetString", "glGetIntegerv", "gluLookAt", "glRectf",
    "glFogf", "glFogfv", "glFogiv",
    "glGenBuffers", "glBindBuffer", "glBufferData", "glBufferSubData", "glDeleteBuffers",
    "glGenVertexArrays", "glBindVertexArray", "glDeleteVertexArrays", "glVertexAttribPointer",
    "glEnableVertexAttribArray", "glDisableVertexAttribArray", "glDrawArrays", "glDrawElements",
    "glGenTextures", "glBindTexture", "glTexImage2D", "glTexParameteri", "glDeleteTextures",
    "glActiveTexture", "glCreateShader", "glShaderSource", "glCompileShader", "glCreateProgram",
    "glAttachShader", "glLinkProgram", "glUseProgram", "glGetUniformLocation", "glGetAttribLocation",
    "glUniform1f", "glUniform2f", "glUniform3f", "glUniform4f", "glUniform1i", "glUniform2i",
    "glUniform3i", "glUniform4i", "glUniformMatrix4fv", "glGetShaderiv", "glGetProgramiv",
    "glGetShaderInfoLog", "glGetProgramInfoLog", "glGenFramebuffers", "glBindFramebuffer",
    "glFramebufferTexture2D", "glCheckFramebufferStatus", "glReadPixels", "glDeleteFramebuffers", "glScissor",
];

/// Syscall number of an opengl32/glu32/wgl import.
pub fn lookup(name: &str) -> Option<u32> {
    NAMES.iter().position(|n| *n == name).map(|i| GL_BASE + i as u32)
}

impl Process {
    fn f32x(&self, i: usize) -> f64 {
        f64::from(f32::from_bits(u32::from_le_bytes(self.xmm[i][0..4].try_into().unwrap())))
    }
    fn f64x(&self, i: usize) -> f64 {
        f64::from_bits(u64::from_le_bytes(self.xmm[i][0..8].try_into().unwrap()))
    }
    fn cstr_at(&mut self, addr: u64, max: usize) -> String {
        let mut out: Vec<u8> = Vec::new();
        let mut off = 0usize;
        while off < max {
            let n = 256usize.min(max - off);
            match self.mem.read_vec(addr + off as u64, n) {
                Ok(chunk) => {
                    for b in &chunk {
                        if *b == 0 {
                            return String::from_utf8_lossy(&out).into_owned();
                        }
                        out.push(*b);
                    }
                    off += n;
                }
                Err(_) => break,
            }
        }
        String::from_utf8_lossy(&out).into_owned()
    }

    /// OpenGL, WGL and pixel-format calls.
    pub(crate) fn gl_syscall(&mut self, nr: u32, a: [u64; 4], rsp: u64, w: &mut Win32k) -> Ret {
        let name = NAMES.get((nr - GL_BASE) as usize).copied().unwrap_or("");
        let v = |x: u64| Ret::Value(x);
        match name {
            "wglCreateContext" => {
                let (cw, ch) = w.dc_window(a[0] as u32).and_then(|h| w.get_client_rect(h).ok()).map_or((640, 480), |r| (r.right - r.left, r.bottom - r.top));
                self.gls.push(Some(Gl::new(cw.max(1), ch.max(1))));
                return v(0x40000 + (self.gls.len() as u64 - 1) * 4);
            }
            "wglMakeCurrent" => {
                let i = a[1].checked_sub(0x40000).map(|x| x as usize / 4);
                self.gl_cur = i.filter(|&i| self.gls.get(i).is_some_and(Option::is_some));
                if let Some(g) = self.gl_cur.and_then(|i| self.gls[i].as_mut()) {
                    g.hdc = a[0] as u32;
                }
                return v(1);
            }
            "wglDeleteContext" => {
                if let Some(i) = a[0].checked_sub(0x40000).map(|x| x as usize / 4) {
                    if let Some(s) = self.gls.get_mut(i) {
                        *s = None;
                    }
                }
                return v(1);
            }
            "wglGetCurrentContext" => return v(self.gl_cur.map_or(0, |i| 0x40000 + i as u64 * 4)),
            "ChoosePixelFormat" | "SetPixelFormat" | "GetPixelFormat" | "DescribePixelFormat" => return v(1),
            "SwapBuffers" => {
                let (Some(i), Some(hw)) = (self.gl_cur, w.dc_window(a[0] as u32)) else { return v(0) };
                if let Some(g) = self.gls[i].as_ref() {
                    w.present_pixels(hw, g.w, g.h, &g.color);
                }
                return v(1);
            }
            _ => {}
        }
        let (f, f64v) = (|i| self.f32x(i), |i| self.f64x(i));
        let Some(gi) = self.gl_cur else { return v(0) };
        let st = [self.f32x(0), self.f32x(1), self.f32x(2), self.f32x(3)];
        let dd = [f64v(0), f64v(1), f64v(2), f64v(3)];
        let _ = f;
        let (d5, d6) = (f64::from_bits(self.stack_arg(rsp, 5)), f64::from_bits(self.stack_arg(rsp, 6)));
        let g = self.gls[gi].as_mut().unwrap();
        let mat_translate = |x: f64, y: f64, z: f64| {
            let mut m = IDENT;
            (m[12], m[13], m[14]) = (x, y, z);
            m
        };
        match name {
            "glClearColor" => g.clear = st,
            "glClearDepth" => g.clear_depth = dd[0],
            "glClear" => {
                if a[0] & 0x4000 != 0 {
                    let c = g.clear;
                    let q = |v: f64| (v.clamp(0.0, 1.0) * 255.0 + 0.5) as u32;
                    g.color.fill(0xff00_0000 | q(c[0]) << 16 | q(c[1]) << 8 | q(c[2]));
                }
                if a[0] & 0x100 != 0 {
                    g.depth.fill(g.clear_depth as f32);
                }
            }
            "glViewport" => g.viewport = (a[0] as i32, a[1] as i32, a[2] as i32, a[3] as i32),
            "glMatrixMode" => g.matrix_mode = a[0] as u32,
            "glLoadIdentity" => *g.top() = IDENT,
            "glPushMatrix" => {
                let t = *g.top();
                if g.matrix_mode == 0x1701 { g.proj.push(t) } else { g.mv.push(t) }
            }
            "glPopMatrix" => {
                let s = if g.matrix_mode == 0x1701 { &mut g.proj } else { &mut g.mv };
                if s.len() > 1 {
                    s.pop();
                }
            }
            "glTranslatef" => g.apply(&mat_translate(st[0], st[1], st[2])),
            "glTranslated" => g.apply(&mat_translate(dd[0], dd[1], dd[2])),
            "glScalef" | "glScaled" => {
                let s = if name == "glScalef" { st } else { dd };
                let mut m = IDENT;
                (m[0], m[5], m[10]) = (s[0], s[1], s[2]);
                g.apply(&m);
            }
            "glRotatef" | "glRotated" => {
                let s = if name == "glRotatef" { st } else { dd };
                let (ang, mut x, mut y, mut z) = (s[0] * PI / 180.0, s[1], s[2], s[3]);
                let len = sqrt(x * x + y * y + z * z);
                if len > 0.0 {
                    (x, y, z) = (x / len, y / len, z / len);
                    let (c, sn) = (cos(ang), sin(ang));
                    let t = 1.0 - c;
                    let m = [t * x * x + c, t * x * y + sn * z, t * x * z - sn * y, 0.0, t * x * y - sn * z, t * y * y + c, t * y * z + sn * x, 0.0, t * x * z + sn * y, t * y * z - sn * x, t * z * z + c, 0.0, 0.0, 0.0, 0.0, 1.0];
                    g.apply(&m);
                }
            }
            "glOrtho" => {
                let (l, r, b, t, n, f) = (dd[0], dd[1], dd[2], dd[3], d5, d6);
                let mut m = IDENT;
                (m[0], m[5], m[10]) = (2.0 / (r - l), 2.0 / (t - b), -2.0 / (f - n));
                (m[12], m[13], m[14]) = (-(r + l) / (r - l), -(t + b) / (t - b), -(f + n) / (f - n));
                g.apply(&m);
            }
            "glFrustum" => {
                let (l, r, b, t, n, f) = (dd[0], dd[1], dd[2], dd[3], d5, d6);
                let mut m = [0.0; 16];
                (m[0], m[5], m[8], m[9]) = (2.0 * n / (r - l), 2.0 * n / (t - b), (r + l) / (r - l), (t + b) / (t - b));
                (m[10], m[11], m[14]) = (-(f + n) / (f - n), -1.0, -2.0 * f * n / (f - n));
                g.apply(&m);
            }
            "gluPerspective" => {
                let (fovy, aspect, n, f) = (dd[0], dd[1], dd[2], dd[3]);
                let t = 1.0 / tan(fovy * PI / 360.0);
                let mut m = [0.0; 16];
                (m[0], m[5], m[10], m[11], m[14]) = (t / aspect, t, (f + n) / (n - f), -1.0, 2.0 * f * n / (n - f));
                g.apply(&m);
            }
            "gluLookAt" => {} // not in this subset
            "glBegin" => {
                g.batch = Some(a[0] as u32);
                g.verts.clear();
            }
            "glEnd" => g.end(),
            "glVertex2f" => g.vertex(st[0], st[1], 0.0),
            "glVertex3f" => g.vertex(st[0], st[1], st[2]),
            "glVertex2d" => g.vertex(dd[0], dd[1], 0.0),
            "glVertex3d" => g.vertex(dd[0], dd[1], dd[2]),
            "glVertex2i" => g.vertex(a[0] as i32 as f64, a[1] as i32 as f64, 0.0),
            "glVertex3i" => g.vertex(a[0] as i32 as f64, a[1] as i32 as f64, a[2] as i32 as f64),
            "glVertex3fv" | "glColor3fv" => {
                let b = self.mem.read_vec(a[0], 12).unwrap_or_else(|_| alloc::vec![0; 12]);
                let f = |k: usize| f64::from(f32::from_bits(u32::from_le_bytes(b[k * 4..k * 4 + 4].try_into().unwrap())));
                let g = self.gls[gi].as_mut().unwrap();
                if name == "glVertex3fv" { g.vertex(f(0), f(1), f(2)) } else { g.cur = [f(0), f(1), f(2), 1.0] }
            }
            "glColor3f" => g.cur = [st[0], st[1], st[2], 1.0],
            "glColor3d" => g.cur = [dd[0], dd[1], dd[2], 1.0],
            "glColor4f" => g.cur = st,
            "glColor3ub" => g.cur = [f64::from(a[0] as u8) / 255.0, f64::from(a[1] as u8) / 255.0, f64::from(a[2] as u8) / 255.0, 1.0],
            "glColor4ub" => g.cur = [f64::from(a[0] as u8) / 255.0, f64::from(a[1] as u8) / 255.0, f64::from(a[2] as u8) / 255.0, f64::from(a[3] as u8) / 255.0],
            "glEnable" | "glDisable" => {
                let on = name == "glEnable";
                match a[0] as u32 {
                    0x0b71 => g.depth_test = on,
                    0x0be2 => g.blend = on,
                    0x0b60 => g.fog = on,
                    0x0b44 => g.cull = on,
                    0x0c11 => g.scissor_on = on,
                    _ => {}
                }
            }
            "glShadeModel" => g.flat = a[0] as u32 == 0x1d00,
            "glDepthFunc" => g.depth_func = a[0] as u32,
            "glDepthMask" => g.depth_mask = a[0] != 0,
            "glCullFace" => g.cull_mode = a[0] as u32,
            "glFrontFace" => g.front_ccw = a[0] as u32 == 0x0901,
            "glPointSize" => g.point_size = st[0],
            "glBlendFunc" => {
                g.blend_s = a[0] as u32;
                g.blend_d = a[1] as u32;
            }
            "glFogf" => {
                match a[0] as u32 {
                    0x0b62 => g.fog_density = st[1],
                    0x0b63 => g.fog_start = st[1],
                    0x0b64 => g.fog_end = st[1],
                    0x0b65 => g.fog_mode = st[1] as u32,
                    _ => {}
                }
            }
            "glFogiv" => {
                match a[0] as u32 {
                    0x0b65 => g.fog_mode = a[1] as u32,
                    0x0b62 => g.fog_density = a[1] as i32 as f64,
                    0x0b63 => g.fog_start = a[1] as i32 as f64,
                    0x0b64 => g.fog_end = a[1] as i32 as f64,
                    _ => {}
                }
            }
            "glFogfv" => {
                let b = self.mem.read_vec(a[1], 16).unwrap_or_else(|_| alloc::vec![0; 16]);
                let fv = |k: usize| f64::from(f32::from_bits(u32::from_le_bytes(b[k * 4..k * 4 + 4].try_into().unwrap())));
                match a[0] as u32 {
                    0x0b62 => g.fog_density = fv(0),
                    0x0b63 => g.fog_start = fv(0),
                    0x0b64 => g.fog_end = fv(0),
                    0x0b66 => g.fog_color = [fv(0), fv(1), fv(2), fv(3)],
                    0x0b65 => g.fog_mode = u32::from_le_bytes(b[0..4].try_into().unwrap()),
                    _ => {}
                }
            }
            "glRectf" => {
                g.batch = Some(7);
                g.verts.clear();
                g.vertex(st[0], st[1], 0.0);
                g.vertex(st[2], st[1], 0.0);
                g.vertex(st[2], st[3], 0.0);
                g.vertex(st[0], st[3], 0.0);
                g.end();
            }
            "glGenBuffers" | "glGenVertexArrays" | "glGenTextures" | "glGenFramebuffers" => {
                let n = a[0] as usize;
                let mut ids: Vec<u32> = Vec::new();
                {
                    let g = self.gls[gi].as_mut().unwrap();
                    for _ in 0..n {
                        match name {
                            "glGenBuffers" => {
                                g.buffers.push(Some(GlBuffer { data: Vec::new() }));
                                ids.push(g.buffers.len() as u32);
                            }
                            "glGenVertexArrays" => {
                                g.vaos.push(Some(GlVao::default()));
                                ids.push(g.vaos.len() as u32);
                            }
                            "glGenTextures" => {
                                g.textures.push(Some(GlTex { w: 0, h: 0, data: Rc::new(Vec::new()), linear: false }));
                                ids.push(g.textures.len() as u32);
                            }
                            _ => {
                                g.fbos.push(Some(GlFbo { tex: 0, color: Vec::new(), depth: Vec::new(), w: 0, h: 0 }));
                                ids.push(g.fbos.len() as u32);
                            }
                        }
                    }
                }
                let mut bytes = Vec::new();
                for id in &ids {
                    bytes.extend_from_slice(&id.to_le_bytes());
                }
                let _ = self.mem.write(a[1], &bytes);
            }
            "glBindBuffer" => {
                let id = a[1] as u32;
                match a[0] as u32 {
                    0x8892 => g.array_buffer = id,
                    0x8893 => g.cur_vao_mut().element_buffer = id,
                    _ => {}
                }
            }
            "glBufferData" => {
                let (target, size, ptr) = (a[0] as u32, a[1] as usize, a[2]);
                let data = if ptr != 0 {
                    self.mem.read_vec(ptr, size).unwrap_or_else(|_| alloc::vec![0; size])
                } else {
                    alloc::vec![0; size]
                };
                let g = self.gls[gi].as_mut().unwrap();
                let bid = match target {
                    0x8892 => g.array_buffer,
                    0x8893 => g.cur_vao_mut().element_buffer,
                    _ => 0,
                };
                if bid != 0 {
                    if let Some(b) = g.buffers.get_mut((bid - 1) as usize).and_then(|o| o.as_mut()) {
                        b.data = data;
                    }
                }
            }
            "glBufferSubData" => {
                let (target, off, size, ptr) = (a[0] as u32, a[1] as usize, a[2] as usize, a[3]);
                let data = self.mem.read_vec(ptr, size).unwrap_or_default();
                let g = self.gls[gi].as_mut().unwrap();
                let bid = match target {
                    0x8892 => g.array_buffer,
                    0x8893 => g.cur_vao_mut().element_buffer,
                    _ => 0,
                };
                if bid != 0 {
                    if let Some(b) = g.buffers.get_mut((bid - 1) as usize).and_then(|o| o.as_mut()) {
                        if b.data.len() < off + data.len() {
                            b.data.resize(off + data.len(), 0);
                        }
                        b.data[off..off + data.len()].copy_from_slice(&data);
                    }
                }
            }
            "glDeleteBuffers" | "glDeleteVertexArrays" | "glDeleteTextures" | "glDeleteFramebuffers" => {
                let n = a[0] as usize;
                let raw = self.mem.read_vec(a[1], n * 4).unwrap_or_default();
                let g = self.gls[gi].as_mut().unwrap();
                for i in 0..n {
                    let id = u32::from_le_bytes(raw.get(i * 4..i * 4 + 4).and_then(|s| s.try_into().ok()).unwrap_or([0; 4]));
                    if id == 0 {
                        continue;
                    }
                    let ix = (id - 1) as usize;
                    match name {
                        "glDeleteBuffers" => {
                            if ix < g.buffers.len() {
                                g.buffers[ix] = None;
                            }
                        }
                        "glDeleteVertexArrays" => {
                            if ix < g.vaos.len() {
                                g.vaos[ix] = None;
                            }
                            if g.vao_cur == id {
                                g.vao_cur = 0;
                            }
                        }
                        "glDeleteTextures" => {
                            if ix < g.textures.len() {
                                g.textures[ix] = None;
                            }
                            if g.tex2d == id {
                                g.tex2d = 0;
                            }
                        }
                        _ => {
                            if g.fb_cur == id {
                                g.set_framebuffer(0);
                            }
                            if ix < g.fbos.len() {
                                g.fbos[ix] = None;
                            }
                        }
                    }
                }
            }
            "glBindVertexArray" => g.vao_cur = a[0] as u32,
            "glVertexAttribPointer" => {
                let stride = self.stack_arg(rsp, 5) as usize;
                let offset = self.stack_arg(rsp, 6) as usize;
                let g = self.gls[gi].as_mut().unwrap();
                let (idx, buf) = (a[0] as usize, g.array_buffer);
                if idx < 16 {
                    let en = g.cur_vao().attribs[idx].enabled;
                    g.cur_vao_mut().attribs[idx] = Attrib {
                        enabled: en,
                        buffer: buf,
                        size: a[1] as i32,
                        ty: a[2] as u32,
                        normalized: a[3] != 0,
                        stride,
                        offset,
                    };
                }
            }
            "glEnableVertexAttribArray" | "glDisableVertexAttribArray" => {
                let idx = a[0] as usize;
                if idx < 16 {
                    g.cur_vao_mut().attribs[idx].enabled = name == "glEnableVertexAttribArray";
                }
            }
            "glDrawArrays" => g.draw_arrays(a[0] as u32, a[1] as i32, a[2] as i32),
            "glDrawElements" => {
                let mode = a[0] as u32;
                let count = a[1] as usize;
                let ty = a[2] as u32;
                let iptr = a[3];
                let esz = match ty {
                    0x1401 => 1usize,
                    0x1403 => 2usize,
                    _ => 4usize,
                };
                let elem_buf = g.cur_vao().element_buffer;
                let raw: Vec<u8> = if elem_buf != 0 {
                    g.buffers.get((elem_buf - 1) as usize).and_then(|o| o.as_ref()).map(|b| b.data.clone()).unwrap_or_default()
                } else if iptr != 0 {
                    self.mem.read_vec(iptr, count * esz).unwrap_or_default()
                } else {
                    Vec::new()
                };
                let indices: Vec<u32> = (0..count)
                    .map(|i| {
                        let o = i * esz;
                        match ty {
                            0x1401 => raw.get(o).copied().unwrap_or(0) as u32,
                            0x1403 => u16::from_le_bytes([raw.get(o).copied().unwrap_or(0), raw.get(o + 1).copied().unwrap_or(0)]) as u32,
                            _ => u32::from_le_bytes([
                                raw.get(o).copied().unwrap_or(0),
                                raw.get(o + 1).copied().unwrap_or(0),
                                raw.get(o + 2).copied().unwrap_or(0),
                                raw.get(o + 3).copied().unwrap_or(0),
                            ]),
                        }
                    })
                    .collect();
                let g = self.gls[gi].as_mut().unwrap();
                g.draw_indexed(mode, &indices);
            }
            "glBindTexture" => {
                if a[0] as u32 == 0x0de1 {
                    g.tex2d = a[1] as u32;
                }
            }
            "glActiveTexture" => {}
            "glTexImage2D" => {
                let hgt = self.stack_arg(rsp, 5) as i32;
                let format = self.stack_arg(rsp, 7) as u32;
                let ty = self.stack_arg(rsp, 8) as u32;
                let pixels = self.stack_arg(rsp, 9);
                let (w, h) = (a[3] as i32, hgt);
                let ncomp: usize = match format {
                    0x1906 => 3,
                    0x1903 => 1,
                    _ => 4,
                };
                let cs: usize = if ty == 0x1406 { 4 } else { 1 };
                let total = (w.max(0) * h.max(0)) as usize;
                let raw = if pixels != 0 {
                    self.mem.read_vec(pixels, total * ncomp * cs).unwrap_or_else(|_| alloc::vec![0; total * ncomp * cs])
                } else {
                    alloc::vec![0; total * ncomp * cs]
                };
                let comp = |idx: usize| -> f64 {
                    if ty == 0x1406 {
                        let o = idx * 4;
                        f64::from(f32::from_bits(u32::from_le_bytes([
                            raw.get(o).copied().unwrap_or(0),
                            raw.get(o + 1).copied().unwrap_or(0),
                            raw.get(o + 2).copied().unwrap_or(0),
                            raw.get(o + 3).copied().unwrap_or(0),
                        ])))
                    } else {
                        f64::from(raw.get(idx).copied().unwrap_or(0)) / 255.0
                    }
                };
                let q = |v: f64| (v.clamp(0.0, 1.0) * 255.0 + 0.5) as u32;
                let mut packed: Vec<u32> = Vec::with_capacity(total);
                for i in 0..total {
                    let o = i * ncomp;
                    let (r, gg, b, al) = match (format, ncomp) {
                        (0x80e1, _) => (comp(o + 2), comp(o + 1), comp(o), comp(o + 3)),
                        (_, 1) => {
                            let v = comp(o);
                            (v, v, v, 1.0)
                        }
                        (_, 3) => (comp(o), comp(o + 1), comp(o + 2), 1.0),
                        _ => (comp(o), comp(o + 1), comp(o + 2), comp(o + 3)),
                    };
                    packed.push(0xff00_0000 | q(r) << 16 | q(gg) << 8 | q(b) | (q(al) << 24) & 0xff00_0000);
                    let last = packed.len() - 1;
                    packed[last] = (q(al) << 24) | q(r) << 16 | q(gg) << 8 | q(b);
                }
                let g = self.gls[gi].as_mut().unwrap();
                if g.tex2d != 0 {
                    let ix = (g.tex2d - 1) as usize;
                    if ix >= g.textures.len() {
                        g.textures.resize_with(ix + 1, || None);
                    }
                    if g.textures[ix].is_none() {
                        g.textures[ix] = Some(GlTex { w: 0, h: 0, data: Rc::new(Vec::new()), linear: false });
                    }
                    let t = g.textures[ix].as_mut().unwrap();
                    t.w = w;
                    t.h = h;
                    t.data = Rc::new(packed);
                }
            }
            "glTexParameteri" => {
                if g.tex2d != 0 && (a[1] as u32 == 0x2800 || a[1] as u32 == 0x2801) {
                    let lin = a[2] as u32 == 0x2601;
                    if let Some(t) = g.textures.get_mut((g.tex2d - 1) as usize).and_then(|o| o.as_mut()) {
                        t.linear = lin;
                    }
                }
            }
            "glCreateShader" => {
                g.shaders.push(Some(GlShader { kind: a[0] as u32, source: String::new(), ast: None, ok: false, log: String::new() }));
                return v(g.shaders.len() as u64);
            }
            "glShaderSource" => {
                let (sh, count, strs, lens) = (a[0] as usize, a[1] as usize, a[2], a[3]);
                let ptrs = if count > 0 { self.mem.read_vec(strs, count * 8).unwrap_or_default() } else { Vec::new() };
                let mut lensv: Vec<i32> = Vec::new();
                if lens != 0 && count > 0 {
                    if let Ok(b) = self.mem.read_vec(lens, count * 4) {
                        for i in 0..count {
                            lensv.push(i32::from_le_bytes(b[i * 4..i * 4 + 4].try_into().unwrap_or([0; 4])));
                        }
                    }
                }
                let mut src = String::new();
                for i in 0..count {
                    let ptr = u64::from_le_bytes(ptrs.get(i * 8..i * 8 + 8).and_then(|s| s.try_into().ok()).unwrap_or([0; 8]));
                    if ptr == 0 {
                        continue;
                    }
                    if i < lensv.len() && lensv[i] > 0 {
                        let b = self.mem.read_vec(ptr, lensv[i] as usize).unwrap_or_default();
                        src.push_str(&String::from_utf8_lossy(&b));
                    } else {
                        src.push_str(&self.cstr_at(ptr, 65536));
                    }
                }
                let g = self.gls[gi].as_mut().unwrap();
                if sh > 0 {
                    if let Some(s) = g.shaders.get_mut(sh - 1).and_then(|o| o.as_mut()) {
                        s.source = src;
                        s.ast = None;
                        s.ok = false;
                        s.log = String::new();
                    }
                }
            }
            "glCompileShader" => {
                let sh = a[0] as usize;
                let g = self.gls[gi].as_mut().unwrap();
                if sh > 0 {
                    if let Some(s) = g.shaders.get_mut(sh - 1).and_then(|o| o.as_mut()) {
                        match parse_shader(&s.source.clone()) {
                            Ok(ast) => {
                                s.ast = Some(Rc::new(ast));
                                s.ok = true;
                                s.log = String::new();
                            }
                            Err(e) => {
                                s.ast = None;
                                s.ok = false;
                                s.log = format!("ERROR: 0:1: {}", e);
                            }
                        }
                    }
                }
            }
            "glCreateProgram" => {
                g.programs.push(Some(GlProgram {
                    vs: None,
                    fs: None,
                    vs_ast: None,
                    fs_ast: None,
                    linked: false,
                    log: String::new(),
                    uniforms: BTreeMap::new(),
                    loc_names: Vec::new(),
                    out_offsets: BTreeMap::new(),
                }));
                return v(g.programs.len() as u64);
            }
            "glAttachShader" => {
                let (prog, sh) = (a[0] as usize, a[1] as usize);
                if prog > 0 && sh > 0 {
                    let kind = g.shaders.get(sh - 1).and_then(|o| o.as_ref()).map(|s| s.kind).unwrap_or(0);
                    if let Some(p) = g.programs.get_mut(prog - 1).and_then(|o| o.as_mut()) {
                        match kind {
                            0x8b31 => p.vs = Some(sh - 1),
                            0x8b30 => p.fs = Some(sh - 1),
                            _ => {}
                        }
                    }
                }
            }
            "glLinkProgram" => {
                let prog = a[0] as usize;
                if prog > 0 {
                    if let Some(p) = g.programs.get_mut(prog - 1).and_then(|o| o.as_mut()) {
                        p.vs_ast = p.vs.and_then(|si| g.shaders.get(si).and_then(|o| o.as_ref()).and_then(|s| s.ast.clone()));
                        p.fs_ast = p.fs.and_then(|si| g.shaders.get(si).and_then(|o| o.as_ref()).and_then(|s| s.ast.clone()));
                        p.linked = p.vs_ast.is_some();
                        p.log = if p.linked { String::new() } else { String::from("ERROR: missing vertex shader") };
                        p.out_offsets = BTreeMap::new();
                        if let Some(vs) = &p.vs_ast {
                            let mut off = 0usize;
                            for o in &vs.outs {
                                p.out_offsets.insert(o.name.clone(), off);
                                off += o.ncomp.min(4);
                            }
                        }
                        p.loc_names = Vec::new();
                        for src_ast in [&p.vs_ast, &p.fs_ast] {
                            if let Some(ast) = src_ast {
                                for u in &ast.uniforms {
                                    if !p.loc_names.contains(&u.name) {
                                        p.loc_names.push(u.name.clone());
                                    }
                                }
                            }
                        }
                    }
                }
            }
            "glUseProgram" => g.program_cur = a[0] as u32,
            "glGetUniformLocation" => {
                let name = self.cstr_at(a[1], 256);
                let prog = a[0] as usize;
                let g = self.gls[gi].as_mut().unwrap();
                let loc: i64 = if prog > 0 {
                    g.programs
                        .get(prog - 1)
                        .and_then(|o| o.as_ref())
                        .and_then(|p| p.loc_names.iter().position(|n| *n == name))
                        .map(|i| i as i64)
                        .unwrap_or(-1)
                } else {
                    -1
                };
                return v(loc as u64);
            }
            "glGetAttribLocation" => {
                let name = self.cstr_at(a[1], 256);
                let prog = a[0] as usize;
                let g = self.gls[gi].as_mut().unwrap();
                let loc: i64 = g
                    .programs
                    .get(prog.saturating_sub(1))
                    .and_then(|o| o.as_ref())
                    .and_then(|p| p.vs_ast.as_ref())
                    .and_then(|ast| {
                        ast.ins.iter().position(|d| d.name == name).map(|i| {
                            ast.ins.get(i).and_then(|d| d.loc).unwrap_or(i as i32) as i64
                        })
                    })
                    .unwrap_or(-1);
                return v(loc as u64);
            }
            "glUniform1f" | "glUniform2f" | "glUniform3f" | "glUniform4f" | "glUniform1i" | "glUniform2i" | "glUniform3i" | "glUniform4i" => {
                let loc = a[0] as i32;
                let s5v = self.stack_arg(rsp, 5);
                let g = self.gls[gi].as_mut().unwrap();
                let is_f = name.ends_with('f');
                let n: usize = name.as_bytes()[7] as usize - b'0' as usize;
                let mut vals: Vec<f64> = Vec::new();
                if is_f {
                    for k in 0..n.min(3) {
                        vals.push(st[1 + k]);
                    }
                    if n == 4 {
                        vals.push(f64::from(f32::from_bits(s5v as u32)));
                    }
                } else {
                    for k in 0..n.min(3) {
                        vals.push(a[1 + k] as i32 as f64);
                    }
                    if n == 4 {
                        vals.push(s5v as i32 as f64);
                    }
                }
                if loc >= 0 && g.program_cur != 0 {
                    let id = g.program_cur as usize;
                    if let Some(p) = g.programs.get_mut(id - 1).and_then(|o| o.as_mut()) {
                        if let Some(uname) = p.loc_names.get(loc as usize).cloned() {
                            p.uniforms.insert(uname, vals);
                        }
                    }
                }
            }
            "glUniformMatrix4fv" => {
                let loc = a[0] as i32;
                let transpose = a[2] != 0;
                let raw = self.mem.read_vec(a[3], 64).unwrap_or_default();
                let mut m: Vec<f64> = (0..16)
                    .map(|i| {
                        f64::from(f32::from_bits(u32::from_le_bytes([
                            raw.get(i * 4).copied().unwrap_or(0),
                            raw.get(i * 4 + 1).copied().unwrap_or(0),
                            raw.get(i * 4 + 2).copied().unwrap_or(0),
                            raw.get(i * 4 + 3).copied().unwrap_or(0),
                        ])))
                    })
                    .collect();
                if transpose {
                    let orig = m.clone();
                    for col in 0..4 {
                        for row in 0..4 {
                            m[col * 4 + row] = orig[row * 4 + col];
                        }
                    }
                }
                if loc >= 0 && g.program_cur != 0 {
                    let id = g.program_cur as usize;
                    if let Some(p) = g.programs.get_mut(id - 1).and_then(|o| o.as_mut()) {
                        if let Some(uname) = p.loc_names.get(loc as usize).cloned() {
                            p.uniforms.insert(uname, m);
                        }
                    }
                }
            }
            "glGetShaderiv" => {
                let sh = a[0] as usize;
                let val: i32 = if sh > 0 {
                    match g.shaders.get(sh - 1).and_then(|o| o.as_ref()) {
                        Some(s) => match a[1] as u32 {
                            0x8b81 => s.ok as i32,
                            0x8b88 => s.kind as i32,
                            0x8b8f => s.source.len() as i32,
                            _ => 0,
                        },
                        None => 0,
                    }
                } else {
                    0
                };
                let _ = self.mem.write(a[2], &val.to_le_bytes());
            }
            "glGetProgramiv" => {
                let prog = a[0] as usize;
                let val: i32 = if prog > 0 {
                    match g.programs.get(prog - 1).and_then(|o| o.as_ref()) {
                        Some(p) => match a[1] as u32 {
                            0x8b82 | 0x8b8d => p.linked as i32,
                            0x8b8a => p.loc_names.len() as i32,
                            0x8b8b => p.vs_ast.as_ref().map(|a| a.ins.len() as i32).unwrap_or(0),
                            _ => 0,
                        },
                        None => 0,
                    }
                } else {
                    0
                };
                let _ = self.mem.write(a[2], &val.to_le_bytes());
            }
            "glGetShaderInfoLog" | "glGetProgramInfoLog" => {
                let id = a[0] as usize;
                let bufsize = a[1] as usize;
                let log = if id > 0 {
                    if name == "glGetShaderInfoLog" {
                        g.shaders
                            .get(id - 1)
                            .and_then(|o| o.as_ref())
                            .map(|s| s.log.clone())
                            .unwrap_or_default()
                    } else {
                        g.programs
                            .get(id - 1)
                            .and_then(|o| o.as_ref())
                            .map(|p| p.log.clone())
                            .unwrap_or_default()
                    }
                } else {
                    String::new()
                };
                let n = log.len().min(bufsize.saturating_sub(1));
                let mut bytes = log.as_bytes()[..n].to_vec();
                bytes.push(0);
                let _ = self.mem.write(a[3], &bytes);
                if a[2] != 0 {
                    let _ = self.mem.write(a[2], &(n as i32).to_le_bytes());
                }
            }
            "glBindFramebuffer" => {
                let id = a[1] as u32;
                g.set_framebuffer(id);
            }
            "glFramebufferTexture2D" => {
                let tex = a[3] as u32;
                if g.fb_cur != 0 {
                    let ix = (g.fb_cur - 1) as usize;
                    if let Some(f) = g.fbos.get_mut(ix).and_then(|o| o.as_mut()) {
                        f.tex = tex;
                        if tex != 0 {
                            if let Some(t) = g.textures.get((tex - 1) as usize).and_then(|o| o.as_ref()) {
                                if f.w == 0 && t.w > 0 {
                                    f.w = t.w;
                                    f.h = t.h;
                                }
                            }
                        }
                    }
                }
            }
            "glCheckFramebufferStatus" => return v(0x8cd5),
            "glScissor" => {
                g.sc_x = a[0] as i32;
                g.sc_y = a[1] as i32;
                g.sc_w = a[2] as i32;
                g.sc_h = a[3] as i32;
            }
            "glReadPixels" => {
                let format = self.stack_arg(rsp, 5) as u32;
                let pixels = self.stack_arg(rsp, 7);
                let g = self.gls[gi].as_mut().unwrap();
                let (x0, y0, w, h) = (a[0] as i32, a[1] as i32, a[2] as i32, a[3] as i32);
                let ncomp: usize = if format == 0x1906 { 3 } else { 4 };
                let mut bytes: Vec<u8> = Vec::new();
                for row in 0..h.max(0) {
                    let sy = g.h - 1 - (y0 + row);
                    for col in 0..w.max(0) {
                        let sx = x0 + col;
                        let c = if sx >= 0 && sy >= 0 && sx < g.w && sy < g.h {
                            g.color.get((sy * g.w + sx) as usize).copied().unwrap_or(0xff00_0000)
                        } else {
                            0xff00_0000
                        };
                        bytes.push(((c >> 16) & 0xff) as u8);
                        bytes.push(((c >> 8) & 0xff) as u8);
                        bytes.push((c & 0xff) as u8);
                        if ncomp == 4 {
                            bytes.push(((c >> 24) & 0xff) as u8);
                        }
                    }
                }
                let _ = self.mem.write(pixels, &bytes);
            }
            "glGetString" => return v(0),
            _ => {} // state calls the software path ignores (lighting, blending, culling, hints, ...)
        }
        v(0)
    }
}
