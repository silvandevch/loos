//! A spinning cube drawn by a 32-bit Windows program, through each of the ways games use: Direct3D 9, Direct3D 11, OpenGL.
//! Says who draws it and how many frames a second there are.
//!   cube32.exe [d3d9|d3d11|gl|all] [seconds each] [free]       free: as fast as it goes
//! Built by boot/win32_3d_test.sh, with nothing but the Rust compiler.
#![no_std]
#![no_main]
#![allow(non_snake_case, clippy::missing_safety_doc)]
use core::ffi::c_void;
use core::mem::{transmute, zeroed};
use core::ptr::{null, null_mut};

type P = *mut c_void;
#[repr(C)]
struct WndClass { style: u32, proc: unsafe extern "system" fn(P, u32, usize, isize) -> isize, extra: [i32; 2], inst: P, icon: P, cursor: P, brush: P, menu: *const u8, name: *const u8 }

#[link(name = "kernel32", kind = "raw-dylib", import_name_type = "undecorated")]
extern "system" {
    fn GetTickCount() -> u32;
    fn GetStdHandle(n: u32) -> P;
    fn WriteFile(h: P, b: *const u8, n: u32, done: *mut u32, o: P) -> i32;
    fn ExitProcess(c: u32) -> !;
    fn GetCommandLineA() -> *const u8;
    fn GetModuleHandleA(n: *const u8) -> P;
}
#[link(name = "user32", kind = "raw-dylib", import_name_type = "undecorated")]
extern "system" {
    fn RegisterClassA(c: *const WndClass) -> u16;
    fn CreateWindowExA(ex: u32, c: *const u8, t: *const u8, style: u32, x: i32, y: i32, w: i32, h: i32, p: P, m: P, i: P, a: P) -> P;
    fn DefWindowProcA(w: P, m: u32, a: usize, b: isize) -> isize;
    fn PeekMessageA(m: *mut [u32; 8], w: P, a: u32, b: u32, r: u32) -> i32;
    fn DispatchMessageA(m: *const [u32; 8]) -> isize;
    fn DestroyWindow(w: P) -> i32;
    fn GetDC(w: P) -> P;
}
#[link(name = "gdi32", kind = "raw-dylib", import_name_type = "undecorated")]
extern "system" {
    fn ChoosePixelFormat(d: P, f: *const [u32; 10]) -> i32;
    fn SetPixelFormat(d: P, n: i32, f: *const [u32; 10]) -> i32;
    fn SwapBuffers(d: P) -> i32;
}
#[link(name = "d3d9", kind = "raw-dylib", import_name_type = "undecorated")]
extern "system" {
    fn Direct3DCreate9(v: u32) -> P;
}
#[link(name = "d3d11", kind = "raw-dylib", import_name_type = "undecorated")]
extern "system" {
    fn D3D11CreateDeviceAndSwapChain(a: P, t: u32, s: P, f: u32, l: P, n: u32, v: u32, d: *const [u32; 15], sc: *mut P, dev: *mut P, got: *mut u32, ctx: *mut P) -> i32;
}
#[link(name = "d3dcompiler_47", kind = "raw-dylib", import_name_type = "undecorated")]
extern "system" {
    fn D3DCompile(s: *const u8, n: usize, f: *const u8, d: P, i: P, e: *const u8, t: *const u8, a: u32, b: u32, out: *mut P, err: *mut P) -> i32;
}
#[link(name = "opengl32", kind = "raw-dylib", import_name_type = "undecorated")]
extern "system" {
    fn wglCreateContext(d: P) -> P;
    fn wglMakeCurrent(d: P, c: P) -> i32;
    fn wglDeleteContext(c: P) -> i32;
    fn wglGetProcAddress(n: *const u8) -> P;
    fn glGetString(n: u32) -> *const u8;
    fn glClearColor(r: f32, g: f32, b: f32, a: f32);
    fn glClear(m: u32);
    fn glEnable(c: u32);
    fn glMatrixMode(m: u32);
    fn glLoadMatrixf(m: *const f32);
    fn glEnableClientState(a: u32);
    fn glVertexPointer(n: i32, t: u32, s: i32, p: *const c_void);
    fn glColorPointer(n: i32, t: u32, s: i32, p: *const c_void);
    fn glDrawArrays(m: u32, f: i32, n: i32);
}
#[link(name = "msvcrt", kind = "raw-dylib", import_name_type = "undecorated")]
extern "C" {
    fn sin(x: f64) -> f64;
}
#[no_mangle]
static _fltused: i32 = 0;
#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    fail(b"panic")
}

fn say(parts: &[&[u8]]) {
    let mut line = [0u8; 256];
    let mut n = 0;
    for b in [b"cube32: ".as_slice()].iter().chain(parts).chain(&[b"\n".as_slice()]).flat_map(|p| p.iter()) {
        if let Some(c) = line.get_mut(n) {
            *c = *b;
            n += 1;
        }
    }
    unsafe { WriteFile(GetStdHandle(-11i32 as u32), line.as_ptr(), n as u32, &mut 0, null_mut()) };
}
fn fail(what: &[u8]) -> ! {
    say(&[b"FAILED: ", what]);
    unsafe { ExitProcess(1) }
}
fn text<'a>(p: *const u8) -> &'a [u8] {
    let mut n = 0;
    unsafe {
        while !p.is_null() && *p.add(n) != 0 {
            n += 1;
        }
        if n == 0 { b"?" } else { core::slice::from_raw_parts(p, n) }
    }
}
fn number(mut v: u32, b: &mut [u8; 10]) -> &[u8] {
    let mut i = b.len();
    loop {
        i -= 1;
        b[i] = b'0' + (v % 10) as u8;
        v /= 10;
        if v == 0 || i == 0 {
            return &b[i..];
        }
    }
}

/// Method `n` of a COM object, as the function type asked for.
macro_rules! com {
    ($o:expr, $n:expr, ($($t:ty),*), $($a:expr),*) => {{
        let o: P = $o;
        let f: unsafe extern "system" fn(P $(, $t)*) -> i32 = unsafe { transmute(*(*(o as *const *const usize)).add($n)) };
        unsafe { f(o $(, $a)*) }
    }};
}
fn ok(r: i32, what: &[u8]) {
    if r < 0 {
        fail(what)
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Vertex { at: [f32; 3], color: u32 }
const W: i32 = 640;
const H: i32 = 480;

fn cube() -> [Vertex; 36] {
    let mut v = [Vertex { at: [0.0; 3], color: 0 }; 36];
    let colors = [0xffe05050u32, 0xff50c060, 0xff4070e8, 0xfff0c040, 0xffb060e0, 0xff40c8d0];
    for (i, v) in v.iter_mut().enumerate() {
        let (face, corner) = (i / 6, [0usize, 1, 2, 2, 1, 3][i % 6]);
        let side = if face % 2 == 0 { -1.0 } else { 1.0 };
        let (a, b) = (if corner & 1 == 0 { -1.0 } else { 1.0 }, if corner & 2 == 0 { -1.0 } else { 1.0 });
        v.at = match face / 2 { 0 => [side, a, b], 1 => [a, side, b], _ => [a, b, side] };
        v.color = if corner == 0 { 0xffffffff } else { colors[face] };
    }
    v
}
type M = [[f32; 4]; 4];
fn mul(a: &M, b: &M) -> M {
    let mut m = [[0.0; 4]; 4];
    for (r, row) in m.iter_mut().enumerate() {
        for (c, x) in row.iter_mut().enumerate() {
            *x = a[r][0] * b[0][c] + a[r][1] * b[1][c] + a[r][2] * b[2][c] + a[r][3] * b[3][c];
        }
    }
    m
}
/// Turned by the time, moved away, and seen in perspective.
fn view(ms: u32) -> M {
    let t = f64::from(ms) / 1000.0;
    let (s, c, p, q) = unsafe { (sin(t) as f32, sin(t + 1.5707963) as f32, sin(t * 0.7) as f32, sin(t * 0.7 + 1.5707963) as f32) };
    let y = [[c, 0.0, -s, 0.0], [0.0, 1.0, 0.0, 0.0], [s, 0.0, c, 0.0], [0.0, 0.0, 0.0, 1.0]];
    let x = [[1.0, 0.0, 0.0, 0.0], [0.0, q, p, 0.0], [0.0, -p, q, 0.0], [0.0, 0.0, 5.0, 1.0]];
    let (near, far) = (1.0, 20.0);
    let eye = [[1.8 * H as f32 / W as f32, 0.0, 0.0, 0.0], [0.0, 1.8, 0.0, 0.0], [0.0, 0.0, far / (far - near), 1.0], [0.0, 0.0, -near * far / (far - near), 0.0]];
    mul(&mul(&y, &x), &eye)
}

unsafe extern "system" fn on_message(w: P, m: u32, a: usize, b: isize) -> isize {
    if m == 0x10 {
        ExitProcess(0); // WM_CLOSE
    }
    if m == 0x112 && a & 0xfff0 == 0xf100 {
        return 0; // Alt would open the window's menu, and everything stands still until it closes
    }
    DefWindowProcA(w, m, a, b)
}
fn window(title: &[u8]) -> P {
    unsafe {
        let c = WndClass { style: 0x20, proc: on_message, extra: [0; 2], inst: GetModuleHandleA(null()), icon: null_mut(), cursor: null_mut(), brush: null_mut(), menu: null(), name: c"cube32".as_ptr().cast() };
        RegisterClassA(&c);
        let w = CreateWindowExA(0, c.name, title.as_ptr(), 0x10CF_0000, 60, 60, W + 16, H + 39, null_mut(), null_mut(), c.inst, null_mut());
        if w.is_null() { fail(b"window") } else { w }
    }
}
/// Shows frames for a while and counts them.
fn run(api: &[u8], seconds: u32, mut frame: impl FnMut(u32)) {
    let start = unsafe { GetTickCount() };
    let (mut last, mut frames, mut b) = (start, 0, [0; 10]);
    loop {
        let mut m = [0; 8];
        unsafe {
            while PeekMessageA(&mut m, null_mut(), 0, 0, 1) != 0 {
                DispatchMessageA(&m);
            }
        }
        frame(unsafe { GetTickCount() } - start);
        frames += 1;
        let now = unsafe { GetTickCount() };
        if now - last >= 2000 {
            say(&[api, b" ", number(frames * 1000 / (now - last), &mut b), b" fps"]);
            (last, frames) = (now, 0);
        }
        if seconds != 0 && now - start >= seconds * 1000 {
            return;
        }
    }
}

fn d3d9(seconds: u32, free: bool) {
    let w = window(b"32-bit Direct3D 9\0");
    let d = unsafe { Direct3DCreate9(32) };
    if d.is_null() {
        fail(b"Direct3DCreate9");
    }
    let mut id = [0u8; 1200];
    com!(d, 5, (u32, u32, *mut u8), 0, 0, id.as_mut_ptr());
    say(&[b"d3d9 on ", text(&id[512])]);
    let mut pp = [W as u32, H as u32, 22, 1, 0, 0, 1, w as u32, 1, 1, 75, 0, 0, if free { 0x8000_0000 } else { 1 }];
    let (mut dev, mut vb) = (null_mut(), null_mut());
    ok(com!(d, 16, (u32, u32, P, u32, *mut u32, *mut P), 0, 1, w, 0x40, pp.as_mut_ptr(), &mut dev), b"d3d9 device");
    let v = cube();
    let size = size_of_val(&v);
    ok(com!(dev, 26, (u32, u32, u32, u32, *mut P, P), size as u32, 0x208, 0x42, 0, &mut vb, null_mut()), b"d3d9 vertex buffer");
    for (state, value) in [(137, 0), (22, 1), (7, 1)] {
        com!(dev, 57, (u32, u32), state, value); // no lighting, both sides, depth
    }
    let one: M = [[1.0, 0.0, 0.0, 0.0], [0.0, 1.0, 0.0, 0.0], [0.0, 0.0, 1.0, 0.0], [0.0, 0.0, 0.0, 1.0]];
    com!(dev, 44, (u32, *const M), 2, &one);
    com!(dev, 44, (u32, *const M), 256, &one);
    run(b"d3d9", seconds, |t| {
        let mut at: *mut Vertex = null_mut();
        ok(com!(vb, 11, (u32, u32, *mut *mut Vertex, u32), 0, 0, &mut at, 0x2000), b"d3d9 lock");
        unsafe { at.copy_from_nonoverlapping(v.as_ptr(), v.len()) };
        com!(vb, 12, (), );
        com!(dev, 43, (u32, P, u32, u32, f32, u32), 0, null_mut(), 3, 0xff20_2838, 1.0, 0);
        com!(dev, 41, (), );
        com!(dev, 44, (u32, *const M), 3, &view(t));
        com!(dev, 100, (u32, P, u32, u32), 0, vb, 0, 16);
        com!(dev, 89, (u32), 0x42);
        com!(dev, 81, (u32, u32, u32), 4, 0, 12);
        com!(dev, 42, (), );
        ok(com!(dev, 17, (P, P, P, P), null_mut(), null_mut(), null_mut(), null_mut()), b"d3d9 present");
    });
    for o in [vb, dev, d] {
        com!(o, 2, (), );
    }
    unsafe { DestroyWindow(w) };
}

fn shader(entry: &[u8], target: &[u8]) -> (P, *const u8, usize) {
    const HLSL: &[u8] = b"cbuffer C { row_major float4x4 m; }; struct V { float4 at : SV_Position; float4 color : COLOR; };\
        V vs(float3 at : POSITION, float4 color : COLOR) { V v; v.at = mul(float4(at, 1), m); v.color = color; return v; }\
        float4 ps(V v) : SV_Target { return v.color; }";
    let (mut b, mut e) = (null_mut(), null_mut());
    ok(unsafe { D3DCompile(HLSL.as_ptr(), HLSL.len(), null(), null_mut(), null_mut(), entry.as_ptr(), target.as_ptr(), 0, 0, &mut b, &mut e) }, b"shader");
    (b, com!(b, 3, (), ) as *const u8, com!(b, 4, (), ) as usize)
}

fn d3d11(seconds: u32, free: bool) {
    let w = window(b"32-bit Direct3D 11\0");
    let swap = [W as u32, H as u32, 0, 1, 28, 0, 0, 1, 0, 0x20, 2, w as u32, 1, 0, 0];
    let (mut sc, mut dev, mut ctx, mut level) = (null_mut(), null_mut(), null_mut(), 0);
    ok(unsafe { D3D11CreateDeviceAndSwapChain(null_mut(), 1, null_mut(), 0, null_mut(), 0, 7, &swap, &mut sc, &mut dev, &mut level, &mut ctx) }, b"d3d11 device");
    say(&[b"d3d11 feature level ", number(level >> 12, &mut [0; 10]), b".", number(level >> 8 & 15, &mut [0; 10])]);
    let texture = [0x6f15aaf2u32, 0x4e89d208, 0x9548b49a, 0x9c4fd335];
    let (mut back, mut target, mut depth, mut dsv) = (null_mut(), null_mut(), null_mut(), null_mut());
    ok(com!(sc, 9, (u32, *const u32, *mut P), 0, texture.as_ptr(), &mut back), b"d3d11 back buffer");
    ok(com!(dev, 9, (P, P, *mut P), back, null_mut(), &mut target), b"d3d11 target");
    let z = [W as u32, H as u32, 1, 1, 40, 1, 0, 0, 0x40, 0, 0];
    ok(com!(dev, 5, (*const u32, P, *mut P), z.as_ptr(), null_mut(), &mut depth), b"d3d11 depth");
    ok(com!(dev, 10, (P, P, *mut P), depth, null_mut(), &mut dsv), b"d3d11 depth view");
    let v = cube();
    let (mut vb, mut cb, mut vs, mut ps, mut layout, mut rs) = (null_mut(), null_mut(), null_mut(), null_mut(), null_mut(), null_mut());
    for (size, bind, out) in [(size_of_val(&v) as u32, 1, &mut vb), (64, 4, &mut cb)] {
        ok(com!(dev, 3, (*const u32, P, *mut P), [size, 2, bind, 0x1_0000, 0, 0].as_ptr(), null_mut(), out), b"d3d11 buffer");
    }
    let (_, code, n) = shader(b"vs\0", b"vs_4_0\0");
    ok(com!(dev, 12, (*const u8, usize, P, *mut P), code, n, null_mut(), &mut vs), b"d3d11 vertex shader");
    let parts = [[c"POSITION".as_ptr() as u32, 0, 6, 0, 0, 0, 0], [c"COLOR".as_ptr() as u32, 0, 87, 0, 12, 0, 0]];
    ok(com!(dev, 11, (*const [u32; 7], u32, *const u8, usize, *mut P), parts.as_ptr(), 2, code, n, &mut layout), b"d3d11 layout");
    let (_, code, n) = shader(b"ps\0", b"ps_4_0\0");
    ok(com!(dev, 15, (*const u8, usize, P, *mut P), code, n, null_mut(), &mut ps), b"d3d11 pixel shader");
    ok(com!(dev, 22, (*const u32, *mut P), [3, 1, 0, 0, 0, 0, 1, 0, 0, 0].as_ptr(), &mut rs), b"d3d11 rasterizer");
    let fill = |b: P, from: *const u8, n: usize| {
        let mut m: [usize; 3] = unsafe { zeroed() };
        ok(com!(ctx, 14, (P, u32, u32, u32, *mut usize), b, 0, 4, 0, m.as_mut_ptr()), b"d3d11 map");
        unsafe { (m[0] as *mut u8).copy_from_nonoverlapping(from, n) };
        com!(ctx, 15, (P, u32), b, 0);
    };
    run(b"d3d11", seconds, |t| {
        fill(vb, v.as_ptr().cast(), size_of_val(&v));
        fill(cb, view(t).as_ptr().cast(), 64);
        com!(ctx, 33, (u32, *const P, P), 1, &target, dsv);
        com!(ctx, 50, (P, *const f32), target, [0.13, 0.22, 0.16, 1.0].as_ptr());
        com!(ctx, 53, (P, u32, f32, u32), dsv, 1, 1.0, 0);
        com!(ctx, 44, (u32, *const f32), 1, [0.0, 0.0, W as f32, H as f32, 0.0, 1.0].as_ptr());
        com!(ctx, 43, (P), rs);
        com!(ctx, 17, (P), layout);
        com!(ctx, 18, (u32, u32, *const P, *const u32, *const u32), 0, 1, &vb, &16, &0);
        com!(ctx, 24, (u32), 4);
        com!(ctx, 7, (u32, u32, *const P), 0, 1, &cb);
        com!(ctx, 11, (P, P, u32), vs, null_mut(), 0);
        com!(ctx, 9, (P, P, u32), ps, null_mut(), 0);
        com!(ctx, 13, (u32, u32), 36, 0);
        ok(com!(sc, 8, (u32, u32), u32::from(!free), 0), b"d3d11 present");
    });
    for o in [rs, layout, ps, vs, cb, vb, dsv, depth, target, back, sc, ctx, dev] {
        com!(o, 2, (), );
    }
    unsafe { DestroyWindow(w) };
}

fn gl(seconds: u32, free: bool) {
    let w = window(b"32-bit OpenGL\0");
    let mut v = cube();
    v.iter_mut().for_each(|v| v.color = v.color & 0xff00_ff00 | v.color >> 16 & 0xff | (v.color & 0xff) << 16);
    unsafe {
        let dc = GetDC(w);
        // PIXELFORMATDESCRIPTOR: draws to a window through OpenGL, double buffered, 32 bits of color, 24 of depth
        let mut pf = [0u32; 10];
        [pf[0], pf[1], pf[2], pf[5]] = [40 | 1 << 16, 0x25, 32 << 8, 24 << 24];
        let n = ChoosePixelFormat(dc, &pf);
        if n == 0 || SetPixelFormat(dc, n, &pf) == 0 {
            fail(b"gl pixel format");
        }
        let c = wglCreateContext(dc);
        if c.is_null() || wglMakeCurrent(dc, c) == 0 {
            fail(b"gl context");
        }
        say(&[b"gl ", text(glGetString(0x1F02)), b" on ", text(glGetString(0x1F01))]);
        let interval = wglGetProcAddress(c"wglSwapIntervalEXT".as_ptr().cast());
        if !interval.is_null() {
            transmute::<P, unsafe extern "system" fn(i32) -> i32>(interval)(i32::from(!free));
        }
        glEnable(0x0B71);
        glClearColor(0.24, 0.16, 0.13, 1.0);
        glMatrixMode(0x1701);
        glEnableClientState(0x8074);
        glEnableClientState(0x8076);
        glVertexPointer(3, 0x1406, 16, v.as_ptr().cast());
        glColorPointer(4, 0x1401, 16, (&raw const v[0].color).cast());
        run(b"gl", seconds, |t| {
            glClear(0x4100);
            glLoadMatrixf(view(t).as_ptr().cast());
            glDrawArrays(4, 0, 36);
            SwapBuffers(dc);
        });
        wglMakeCurrent(null_mut(), null_mut());
        wglDeleteContext(c);
        DestroyWindow(w);
    }
}

#[no_mangle]
extern "C" fn mainCRTStartup() -> ! {
    let line = text(unsafe { GetCommandLineA() });
    let word = |w: &[u8]| line.windows(w.len()).any(|x| x == w);
    let seconds = line.split(|c| *c == b' ').filter(|w| !w.is_empty() && w.iter().all(u8::is_ascii_digit)).flat_map(|w| w.iter()).fold(0, |n, d| n * 10 + u32::from(d - b'0'));
    let (all, free) = (word(b" all"), word(b" free"));
    let seconds = if all && seconds == 0 { 10 } else { seconds };
    if all || word(b" d3d11") {
        d3d11(seconds, free);
    }
    if all || word(b" gl") {
        gl(seconds, free);
    }
    if all || !word(b" d3d11") && !word(b" gl") {
        d3d9(seconds, free);
    }
    say(&[b"done"]);
    unsafe { ExitProcess(0) }
}
