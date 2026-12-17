// ============================================================================
//  CircleCraft — a circle-block sandbox for LoOS, in Rust.
//
//  A Minecraft-style first-person world of balls: every block is a shaded
//  SPHERE.  The map is infinite — terrain is a pure function of (x, z) and
//  the world seed, trees are derived per column, and only the player's own
//  edits are stored (a hash map).  Modes: Creative (free building) and
//  Survival (block drops, inventory, crafting, health/hunger/air, death).
//
//  Shooting: LMB fires the gun (Minecraft-style held pixel gun).  Hits damage
//  blocks (stone/brick take 3 hits) and break them into collectible drops.
//  In survival, shots consume BULLET items; craft more at the crafting panel.
//
//  Rendering uses the LoOS OpenGL subset with its newer core-style features:
//  immediate mode plus per-fragment fog (glFog*), blending (glBlendFunc),
//  face culling (glCullFace) and depth masking — no textures/lighting/shaders
//  required by the game itself.  Local only: no file, network or telemetry.
//
//  Controls
//    mouse        look (click to capture), LMB fire gun, RMB place block
//    W A S D      move            space  jump / swim up / fly up
//    shift        fly down/sprint F      toggle fly
//    G/C/L/N/T    grenade/rainbow/low-g/time-skip/flashlight
//    1 .. 9       pick block      K / J  fire / place (keyboard fallback)
//    E            crafting panel (1..6 craft while open)
//    Q            eat an apple    M      toggle Creative / Survival
//    R            new world       ESC    release mouse, then quit
// ============================================================================

#![windows_subsystem = "windows"]

use std::collections::{HashMap, HashSet};
use std::ffi::c_void;

type HWND = *mut c_void;
type HDC = *mut c_void;
type HGLRC = *mut c_void;
type HINSTANCE = *mut c_void;
type HCURSOR = *mut c_void;
type HBRUSH = *mut c_void;
type WPARAM = usize;
type LPARAM = isize;
type LRESULT = isize;
type BOOL = i32;

#[repr(C)]
struct RECT {
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
}
#[repr(C)]
struct POINT {
    x: i32,
    y: i32,
}
#[repr(C)]
struct MSG {
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    time: u32,
    pt: POINT,
    lprivate: u32,
}
#[repr(C)]
struct WNDCLASSW {
    style: u32,
    wndproc: usize,
    cb_cls_extra: i32,
    cb_wnd_extra: i32,
    instance: HINSTANCE,
    icon: *mut c_void,
    cursor: HCURSOR,
    background: HBRUSH,
    menu_name: *const u16,
    class_name: *const u16,
}
#[repr(C)]
struct PAINTSTRUCT {
    hdc: HDC,
    erase: BOOL,
    paint: RECT,
    restore: BOOL,
    inc_update: BOOL,
    reserved: [u8; 32],
}
#[repr(C)]
struct PIXELFORMATDESCRIPTOR {
    size: u16,
    version: u16,
    flags: u32,
    pixel_type: u8,
    color_bits: u8,
    reserved_alpha: u8,
    depth_bits: u8,
    reserved_stencil: u8,
    aux_buffers: u8,
    layer_type: u8,
    reserved: u8,
    layer_mask: u32,
    visible_mask: u32,
    damage_mask: u32,
}

extern "system" {
    fn RegisterClassW(wc: *const WNDCLASSW) -> u16;
    fn CreateWindowExW(ex_style: u32, class: *const u16, title: *const u16, style: u32, x: i32, y: i32, w: i32, h: i32, parent: HWND, menu: *mut c_void, inst: HINSTANCE, param: *const c_void) -> HWND;
    fn ShowWindow(hwnd: HWND, cmd: i32) -> BOOL;
    fn UpdateWindow(hwnd: HWND) -> BOOL;
    fn DestroyWindow(hwnd: HWND) -> BOOL;
    fn PostQuitMessage(code: i32);
    fn DefWindowProcW(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT;
    fn PeekMessageW(msg: *mut MSG, hwnd: HWND, min: u32, max: u32, remove: u32) -> BOOL;
    fn GetMessageW(msg: *mut MSG, hwnd: HWND, min: u32, max: u32) -> BOOL;
    fn SetTimer(hwnd: HWND, id: usize, elapse: u32, timerproc: usize) -> usize;
    fn SetCursorPos(x: i32, y: i32) -> BOOL;
    fn ClientToScreen(hwnd: HWND, pt: *mut POINT) -> BOOL;
    fn ShowCursor(show: BOOL) -> i32;
    fn TranslateMessage(msg: *const MSG) -> BOOL;
    fn DispatchMessageW(msg: *const MSG) -> LRESULT;
    fn BeginPaint(hwnd: HWND, ps: *mut PAINTSTRUCT) -> HDC;
    fn EndPaint(hwnd: HWND, ps: *const PAINTSTRUCT) -> BOOL;
    fn GetDC(hwnd: HWND) -> HDC;
    fn ReleaseDC(hwnd: HWND, dc: HDC) -> i32;
    fn LoadCursorW(inst: HINSTANCE, name: *const u16) -> HCURSOR;
    fn CreateSolidBrush(color: u32) -> HBRUSH;
    fn AdjustWindowRect(rc: *mut RECT, style: u32, menu: BOOL) -> BOOL;
    fn SetWindowTextW(hwnd: HWND, text: *const u16) -> BOOL;
    fn MessageBoxW(hwnd: HWND, text: *const u16, caption: *const u16, kind: u32) -> i32;
    fn SetCapture(hwnd: HWND) -> HWND;
    fn ReleaseCapture() -> BOOL;
    fn SetFocus(hwnd: HWND) -> HWND;
    fn GetTickCount() -> u32;
    fn GetModuleHandleW(name: *const u16) -> HINSTANCE;
    fn Sleep(ms: u32);
    fn ChoosePixelFormat(dc: HDC, pfd: *const PIXELFORMATDESCRIPTOR) -> i32;
    fn SetPixelFormat(dc: HDC, fmt: i32, pfd: *const PIXELFORMATDESCRIPTOR) -> BOOL;
    fn wglCreateContext(dc: HDC) -> HGLRC;
    fn wglMakeCurrent(dc: HDC, rc: HGLRC) -> BOOL;
    fn wglDeleteContext(rc: HGLRC) -> BOOL;
    fn SwapBuffers(dc: HDC) -> BOOL;
    fn glViewport(x: i32, y: i32, w: i32, h: i32);
    fn glClearColor(r: f32, g: f32, b: f32, a: f32);
    fn glClear(mask: u32);
    fn glEnable(cap: u32);
    fn glDisable(cap: u32);
    fn glMatrixMode(mode: u32);
    fn glLoadIdentity();
    fn glFrustum(l: f64, r: f64, b: f64, t: f64, n: f64, f: f64);
    fn glOrtho(l: f64, r: f64, b: f64, t: f64, n: f64, f: f64);
    fn glRotatef(angle: f32, x: f32, y: f32, z: f32);
    fn glTranslatef(x: f32, y: f32, z: f32);
    fn glBegin(mode: u32);
    fn glEnd();
    fn glVertex2f(x: f32, y: f32);
    fn glVertex3f(x: f32, y: f32, z: f32);
    fn glColor3f(r: f32, g: f32, b: f32);
    fn glColor4f(r: f32, g: f32, b: f32, a: f32);
    fn glLineWidth(width: f32);
    fn glPointSize(size: f32);
    fn glCullFace(mode: u32);
    fn glFrontFace(mode: u32);
    fn glBlendFunc(sf: u32, df: u32);
    fn glDepthMask(flag: u8);
    fn glFogf(pname: u32, param: f32);
    fn glFogfv(pname: u32, params: *const f32);
    fn glGetString(name: u32) -> *const u8;
    fn wglGetProcAddress(name: *const u8) -> usize;
    fn glDrawArrays(mode: u32, first: i32, count: i32);
}
// GL constants
const GL_POINTS: u32 = 0x0000;
const GL_LINES: u32 = 0x0001;
const GL_LINE_LOOP: u32 = 0x0002;
const GL_TRIANGLES: u32 = 0x0004;
const GL_TRIANGLE_FAN: u32 = 0x0006;
const GL_QUADS: u32 = 0x0007;
const GL_COLOR_BUFFER_BIT: u32 = 0x4000;
const GL_DEPTH_BUFFER_BIT: u32 = 0x0100;
const GL_DEPTH_TEST: u32 = 0x0B71;
const GL_CULL_FACE: u32 = 0x0B44;
const GL_BLEND: u32 = 0x0BE2;
const GL_FOG: u32 = 0x0B60;
const GL_BACK: u32 = 0x0405;
const GL_CCW: u32 = 0x0901;
const GL_SRC_ALPHA: u32 = 0x0304;
const GL_ONE_MINUS_SRC_ALPHA: u32 = 0x0305;
const GL_PROJECTION: u32 = 0x1701;
const GL_MODELVIEW: u32 = 0x1700;
const GL_FOG_MODE: u32 = 0x0B65;
const GL_FOG_COLOR: u32 = 0x0B66;
const GL_FOG_START: u32 = 0x0B63;
const GL_FOG_END: u32 = 0x0B64;
const GL_LINEAR: u32 = 0x2601;
const GL_ARRAY_BUFFER: u32 = 0x8892;
const GL_STATIC_DRAW: u32 = 0x88E4;
const GL_FLOAT: u32 = 0x1406;
const GL_VERTEX_SHADER: u32 = 0x8B31;
const GL_FRAGMENT_SHADER: u32 = 0x8B30;
const GL_COMPILE_STATUS: u32 = 0x8B81;
const GL_LINK_STATUS: u32 = 0x8B82;
const GL_VERSION: u32 = 0x1F02;

// Win32 constants
const WS_OVERLAPPED: u32 = 0x0000_0000;
const WS_CAPTION: u32 = 0x00C0_0000;
const WS_SYSMENU: u32 = 0x0008_0000;
const WS_MINIMIZEBOX: u32 = 0x0002_0000;
const CW_USEDEFAULT: i32 = -2147483648;
const PM_REMOVE: u32 = 0x0001;
const WM_DESTROY: u32 = 0x0002;
const WM_PAINT: u32 = 0x000F;
const WM_ERASEBKGND: u32 = 0x0014;
const WM_KILLFOCUS: u32 = 0x0008;
const WM_KEYDOWN: u32 = 0x0100;
const WM_KEYUP: u32 = 0x0101;
const WM_MOUSEMOVE: u32 = 0x0200;
const WM_LBUTTONDOWN: u32 = 0x0201;
const WM_LBUTTONUP: u32 = 0x0202;
const WM_RBUTTONDOWN: u32 = 0x0204;
const WM_RBUTTONUP: u32 = 0x0205;
const WM_QUIT: u32 = 0x0012;
const WM_TIMER: u32 = 0x0113;
const MB_YESNO: u32 = 0x0004;
const MB_ICONQUESTION: u32 = 0x0020;
const IDYES: i32 = 6;
const VK_ESCAPE: usize = 0x1B;
const VK_SPACE: usize = 0x20;
const VK_SHIFT: usize = 0x10;
const VK_LEFT: usize = 0x25;
const VK_UP: usize = 0x26;
const VK_RIGHT: usize = 0x27;
const VK_DOWN: usize = 0x28;
const PFD_DRAW_TO_WINDOW: u32 = 0x0000_0004;
const PFD_SUPPORT_OPENGL: u32 = 0x0000_0020;
const PFD_DOUBLEBUFFER: u32 = 0x0000_0001;
const PFD_TYPE_RGBA: u8 = 0;
const IDC_ARROW: usize = 32512;
const BRAND_ACCENT: (f32, f32, f32) = (0x3B as f32 / 255.0, 0x82 as f32 / 255.0, 0xF6 as f32 / 255.0);
const BRAND_SURFACE: u32 = (0x12u32) | (0x18u32 << 8) | (0x24u32 << 16);

// ---- tuning ------------------------------------------------------------------
const WIN_W: i32 = 1024;
const WIN_H: i32 = 720;
const WY: i32 = 48;
const WATER_LVL: i32 = 13;
const VIEW_DIST: f32 = 13.0;
const EYE_H: f32 = 1.62;
const PLAYER_HW: f32 = 0.30;
const PLAYER_H: f32 = 1.80;
const FOV_Y: f32 = 70.0;
const REACH: f32 = 6.0;
const GUN_REACH: f32 = 40.0;
const FIRE_CD: f32 = 0.14;
const PLACE_CD: f32 = 0.18;
const GRAVITY: f32 = 22.0;
const JUMP_V: f32 = 8.4;
const WALK_SPEED: f32 = 5.4;
const FLY_SPEED: f32 = 9.0;
const LOOK_SENS: f32 = 0.0034;
const SUN_DIR: [f32; 3] = [0.40, 0.78, 0.48];
const SKY: [f32; 3] = [0.47, 0.66, 0.90];
const FOG_COL: [f32; 4] = [0.55, 0.72, 0.93, 1.0];

// Ball shading shader (used when the host GL provides real shaders; on the
// LoOS runtime, whose glGetString returns null, the game falls back to the
// immediate-mode path below with identical math).
const VS_SRC: &str = r#"
uniform vec3 u_center;
uniform float u_radius;
uniform vec3 u_base;
uniform vec3 u_eye;
uniform vec3 u_sun;
uniform float u_light;
uniform float u_flash;
uniform vec3 u_fwd;
attribute vec3 a_pos;
attribute vec3 a_norm;
varying vec4 v_col;
varying float v_depth;
void main() {
    vec3 wp = u_center + a_pos * u_radius;
    vec3 toEye = normalize(u_eye - wp);
    vec3 hv = normalize(u_sun + toEye);
    float d = clamp((dot(a_norm, u_sun) + 0.2) / 1.2, 0.0, 1.0);
    float diff = 0.32 + 0.70 * d * sqrt(d);
    float shade = 0.10 + (diff - 0.10) * u_light;
    float s = clamp(dot(a_norm, hv), 0.0, 1.0);
    vec3 col = u_base * shade + vec3(1.0, 0.98, 0.92) * pow(s, 14.0) * 0.45 * u_light;
    vec3 dv = wp - u_eye;
    float dist = length(dv);
    float cone = smoothstep(0.86, 0.97, dot(normalize(dv), u_fwd));
    float atten = clamp(1.0 - dist / 16.0, 0.0, 1.0);
    col += u_base * (cone * atten * u_flash * 0.55);
    v_col = vec4(col, 1.0);
    vec4 ev = gl_ModelViewMatrix * vec4(wp, 1.0);
    v_depth = -ev.z;
    gl_Position = gl_ProjectionMatrix * ev;
}
"#;
const FS_SRC: &str = r#"
uniform vec4 u_fog_color;
uniform vec2 u_fog_range;
varying vec4 v_col;
varying float v_depth;
void main() {
    float f = clamp((v_depth - u_fog_range.x) / (u_fog_range.y - u_fog_range.x), 0.0, 1.0);
    gl_FragColor = vec4(mix(v_col.rgb, u_fog_color.rgb, f), v_col.a);
}
"#;

// ---- blocks & things -----------------------------------------------------------
const AIR: u8 = 0;
const GRASS: u8 = 1;
const DIRT: u8 = 2;
const STONE: u8 = 3;
const SAND: u8 = 4;
const WOOD: u8 = 5;
const LEAF: u8 = 6;
const BRICK: u8 = 7;
const SNOW: u8 = 8;
const WATER: u8 = 9;
const PLANKS: u8 = 10;
const TORCH: u8 = 11;
const TNTB: u8 = 12;
const COALB: u8 = 13;
const GOLDB: u8 = 14;
const TNT: usize = 12;
const COAL: usize = 13;
const GOLD: usize = 14;
const APPLE: usize = 15;
const STICK: usize = 16;
const BULLET: usize = 17;
const GRENADE: usize = 18;
const NTHING: usize = 19;
const HOTBAR_N: usize = 9;
const HOTBAR: [usize; HOTBAR_N] = [GRASS as usize, DIRT as usize, STONE as usize, WOOD as usize, PLANKS as usize, BRICK as usize, SNOW as usize, TORCH as usize, TNT];

const BLOCK_RGB: [[f32; 3]; 15] = [
    [0.00, 0.00, 0.00],
    [0.33, 0.65, 0.25],
    [0.48, 0.32, 0.19],
    [0.54, 0.55, 0.58],
    [0.87, 0.80, 0.56],
    [0.45, 0.32, 0.17],
    [0.20, 0.52, 0.22],
    [0.70, 0.28, 0.22],
    [0.93, 0.95, 0.98],
    [0.20, 0.42, 0.80],
    [0.72, 0.55, 0.32],
    [1.00, 0.72, 0.25],
    [0.85, 0.25, 0.15],
    [0.22, 0.22, 0.25],
    [0.95, 0.75, 0.25],
];
const THING_RGB: [[f32; 3]; NTHING] = [
    BLOCK_RGB[0], BLOCK_RGB[1], BLOCK_RGB[2], BLOCK_RGB[3], BLOCK_RGB[4], BLOCK_RGB[5], BLOCK_RGB[6], BLOCK_RGB[7], BLOCK_RGB[8], BLOCK_RGB[9], BLOCK_RGB[10], BLOCK_RGB[11], BLOCK_RGB[12], BLOCK_RGB[13], BLOCK_RGB[14],
    [0.85, 0.22, 0.18],
    [0.55, 0.38, 0.20],
    [0.90, 0.70, 0.30],
    [0.25, 0.42, 0.20],
];
const THING_NAME: [&str; NTHING] = [
    "Air", "Grass", "Dirt", "Stone", "Sand", "Wood", "Leaf", "Brick", "Snow", "Water", "Planks", "Torch", "TNT", "Coal Ore", "Gold Ore", "Apple", "Stick", "Bullet", "Grenade",
];

const RECIPES: [(&str, &[(usize, u32)], (usize, u32)); 7] = [
    ("PLANKS", &[(WOOD as usize, 1)], (PLANKS as usize, 4)),
    ("STICK", &[(PLANKS as usize, 2)], (STICK, 4)),
    ("BRICK", &[(STONE as usize, 4)], (BRICK as usize, 2)),
    ("TORCH", &[(WOOD as usize, 1), (STICK, 1)], (TORCH as usize, 2)),
    ("BULLETS", &[(STONE as usize, 1)], (BULLET, 6)),
    ("TNT", &[(STONE as usize, 2), (WOOD as usize, 1)], (TNT, 1)),
    ("GRENADE", &[(TNT, 1), (STONE as usize, 1)], (GRENADE, 2)),
];

fn thing_rgb(t: usize) -> [f32; 3] {
    THING_RGB[t.min(NTHING - 1)]
}
fn block_hp_of(t: u8) -> i32 {
    match t {
        STONE | BRICK | COALB | GOLDB => 3,
        WOOD | PLANKS | DIRT => 2,
        _ => 1,
    }
}

// ---- deterministic infinite world (pure fns of seed + coords) ------------------
#[inline]
fn hash3(seed: u32, x: i32, y: i32, z: i32, salt: u32) -> u32 {
    let mut h = seed ^ 0x9E37_79B9u32 ^ salt;
    h ^= (x as u32).wrapping_mul(0x85EB_CA6B);
    h = h.rotate_left(13);
    h ^= (y as u32).wrapping_mul(0x27D4_EB2F);
    h = h.rotate_left(13);
    h ^= (z as u32).wrapping_mul(0x9E37_79B1);
    h ^= h >> 16;
    h
}
fn rnd01(seed: u32, x: i32, z: i32) -> f32 {
    (hash3(seed, x, 0, z, 0) & 0xFF_FFFF) as f32 / 16777215.0
}
fn sstep(t: f32) -> f32 {
    t * t * (3.0 - 2.0 * t)
}
fn vnoise(seed: u32, x: f32, z: f32) -> f32 {
    let x0 = x.floor() as i32;
    let z0 = z.floor() as i32;
    let fx = sstep(x - x0 as f32);
    let fz = sstep(z - z0 as f32);
    let a = rnd01(seed, x0, z0);
    let b = rnd01(seed, x0 + 1, z0);
    let c = rnd01(seed, x0, z0 + 1);
    let d = rnd01(seed, x0 + 1, z0 + 1);
    a + (b - a) * fx + (c - a) * fz + (a - b - c + d) * fx * fz
}
fn terrain_height(seed: u32, x: f32, z: f32) -> f32 {
    let (mut n, mut amp, mut freq, mut total) = (0.0f32, 1.0f32, 1.0f32, 0.0f32);
    for _ in 0..4 {
        n += vnoise(seed, x * freq / 26.0, z * freq / 26.0) * amp;
        total += amp;
        amp *= 0.5;
        freq *= 2.0;
    }
    8.0 + (n / total) * 26.0
}
fn column_h(seed: u32, x: i32, z: i32) -> i32 {
    (terrain_height(seed, x as f32, z as f32) as i32).clamp(4, WY - 10)
}
fn surface_block(seed: u32, x: i32, z: i32, h: i32) -> u8 {
    if h <= WATER_LVL + 1 {
        return SAND;
    }
    if h >= 32 {
        return SNOW;
    }
    let hf = terrain_height(seed, x as f32, z as f32);
    let mut slope = 0.0f32;
    for (dx, dz) in [(-1, 0), (1, 0), (0, -1), (0, 1)] {
        let s = (terrain_height(seed, (x + dx) as f32, (z + dz) as f32) - hf).abs();
        if s > slope {
            slope = s;
        }
    }
    if slope >= 4.0 {
        STONE
    } else if slope >= 2.2 {
        DIRT
    } else {
        GRASS
    }
}
fn terrain_col(seed: u32, x: i32, h: i32, surf: u8, y: i32, z: i32) -> u8 {
    if y < 0 || y >= WY {
        return AIR;
    }
    if y == 0 {
        return STONE;
    }
    if y == h {
        return surf;
    }
    if y > h {
        return if y <= WATER_LVL { WATER } else { AIR };
    }
    if y >= h - 3 {
        return DIRT;
    }
    // deep stone hosts coal (→ bullets) and gold (→ score) veins
    let r = hash3(seed, x, y, z, 0x0E57) % 1000;
    if r < 12 {
        COALB
    } else if r < 17 {
        GOLDB
    } else {
        STONE
    }
}
/// (base_y, trunk_top_y) if a tree grows rooted at column (x, z).
fn tree_at(seed: u32, x: i32, z: i32) -> Option<(i32, i32)> {
    if hash3(seed, x, 7, z, 0xA11E) % 101 >= 3 {
        return None;
    }
    let h = column_h(seed, x, z);
    if h <= WATER_LVL + 1 || h >= 30 {
        return None;
    }
    if surface_block(seed, x, z, h) != GRASS {
        return None;
    }
    let trunk = 4 + (hash3(seed, x, 3, z, 0x51ED) % 2) as i32;
    let base = h + 1;
    Some((base, base + trunk))
}
fn tree_override(seed: u32, x: i32, y: i32, z: i32) -> Option<u8> {
    for tx in x - 2..=x + 2 {
        for tz in z - 2..=z + 2 {
            let Some((base, top)) = tree_at(seed, tx, tz) else { continue };
            if x == tx && z == tz && (base..=top).contains(&y) {
                return Some(WOOD);
            }
            let layer = y - (top + 1);
            if !(0..3).contains(&layer) {
                continue;
            }
            let rad = if layer == 2 { 1 } else { 2 };
            let (dx, dz) = (x - tx, z - tz);
            if dx.abs() > rad || dz.abs() > rad {
                continue;
            }
            if layer == 2 && dx != 0 && dz != 0 {
                continue;
            }
            let corner = dx.abs() == rad && dz.abs() == rad;
            if corner && hash3(seed, x, y, z, 0xCAFE) % 10 < 5 {
                continue;
            }
            if hash3(seed, x, y, z, 0xBEEF) % 13 == 0 {
                continue;
            }
            return Some(LEAF);
        }
    }
    None
}

// ---- game state -----------------------------------------------------------------
struct Particle {
    x: f32, y: f32, z: f32,
    vx: f32, vy: f32, vz: f32,
    life: f32, maxlife: f32, size: f32,
    r: f32, g: f32, b: f32,
}
struct ItemDrop {
    x: f32, y: f32, z: f32,
    vx: f32, vy: f32, vz: f32,
    thing: usize,
    age: f32,
    rest: bool,
}

#[derive(Default)]
struct FxHasher(u64);
impl std::hash::Hasher for FxHasher {
    fn finish(&self) -> u64 {
        self.0
    }
    fn write(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.0 = (self.0.rotate_left(5) ^ b as u64).wrapping_mul(0x517c_c1b7_2722_0a25);
        }
    }
    fn write_u32(&mut self, i: u32) {
        self.0 = (self.0.rotate_left(5) ^ i as u64).wrapping_mul(0x517c_c1b7_2722_0a25);
    }
    fn write_i32(&mut self, i: i32) {
        self.write_u32(i as u32);
    }
    fn write_u64(&mut self, i: u64) {
        self.0 = (self.0.rotate_left(5) ^ i).wrapping_mul(0x517c_c1b7_2722_0a25);
    }
    fn write_usize(&mut self, i: usize) {
        self.write_u64(i as u64);
    }
}
type EditMap = HashMap<(i32, i32, i32), u8, std::hash::BuildHasherDefault<FxHasher>>;
type FxSet = HashSet<(i32, i32, i32), std::hash::BuildHasherDefault<FxHasher>>;

struct Grenade {
    x: f32, y: f32, z: f32,
    vx: f32, vy: f32, vz: f32,
    fuse: f32,
}
struct Balloon {
    x: f32, y: f32, z: f32,
    base_y: f32,
    phase: f32,
}
struct Crate {
    x: i32, y: i32, z: i32,
    hp: i32,
}

fn balloon_color(phase: f32) -> [f32; 3] {
    match ((phase * 1.6) as usize) % 6 {
        0 => [0.90, 0.25, 0.25],
        1 => [0.95, 0.60, 0.15],
        2 => [0.95, 0.85, 0.20],
        3 => [0.30, 0.80, 0.35],
        4 => [0.30, 0.60, 0.95],
        _ => [0.75, 0.40, 0.95],
    }
}

fn hsv_rgb(h: f32) -> [f32; 3] {
    let h6 = (h - h.floor()) * 6.0;
    let x = 1.0 - (h6 % 2.0 - 1.0).abs();
    match h6 as i32 % 6 {
        0 => [1.0, x, 0.0],
        1 => [x, 1.0, 0.0],
        2 => [0.0, 1.0, x],
        3 => [0.0, x, 1.0],
        4 => [x, 0.0, 1.0],
        _ => [1.0, 0.0, x],
    }
}

struct Game {
    hwnd: usize,
    dc: usize,
    rc: usize,
    seed: u32,
    edits: EditMap,
    px: f32, py: f32, pz: f32,
    spawn: (f32, f32, f32),
    vy: f32,
    yaw: f32,
    pitch: f32,
    on_ground: bool,
    fly: bool,
    survival: bool,
    health: i32,
    hunger: i32,
    air: f32,
    hunger_timer: f32,
    regen_timer: f32,
    starve_timer: f32,
    drown_timer: f32,
    dead: bool,
    dead_timer: f32,
    selected: usize,
    inv: [u32; NTHING],
    keys: [bool; 256],
    mouse_l: bool,
    mouse_r: bool,
    captured: bool,
    have_mouse: bool,
    mx: i32,
    my: i32,
    running: bool,
    has_target: bool,
    tx: i32, ty: i32, tz: i32,
    axc: i32, ayc: i32, azc: i32,
    target_cell: (i32, i32, i32),
    target_hp: i32,
    place_cd: f32,
    fire_cd: f32,
    recoil: f32,
    flash_t: f32,
    bob_phase: f32,
    bob_amt: f32,
    time: f32,
    tr_a: [f32; 3],
    tr_b: [f32; 3],
    tr_life: f32,
    ammo_warn: f32,
    panel_open: bool,
    rng: u32,
    parts: Vec<Particle>,
    items: Vec<ItemDrop>,
    sphere: Vec<[f32; 6]>,
    sphere_low: Vec<[f32; 6]>,
    vbo_ready: bool,
    vbo_ok: bool,
    vbo_dbg: &'static str,
    prog: u32,
    vao_near: u32,
    vao_low: u32,
    last_vao: u32,
    loc_center: i32,
    loc_radius: i32,
    loc_base: i32,
    loc_eye: i32,
    loc_sun: i32,
    loc_fog_color: i32,
    loc_fog_range: i32,
    ext: ExtAddrs,
    snap_x: i32,
    snap_y: i32,
    snap_ok: bool,
    cursor_hidden: bool,
    kvx: f32,
    kvy: f32,
    kvz: f32,
    shake: f32,
    fov_cur: f32,
    pending_booms: Vec<((i32, i32, i32), f32)>,
    grenades: Vec<Grenade>,
    balloons: Vec<Balloon>,
    crates: Vec<Crate>,
    score: i32,
    combo: i32,
    combo_timer: f32,
    balloon_timer: f32,
    crate_timer: f32,
    jumps_left: i32,
    prev_space: bool,
    low_g: bool,
    rainbow: bool,
    warn_grenade: bool,
    tr_cr: f32,
    tr_cg: f32,
    tr_cb: f32,
    tod: f32,
    flash_on: bool,
    star_dirs: Vec<[f32; 3]>,
    loc_light: i32,
    loc_flash: i32,
    loc_fwd: i32,
    fps_frames: i32,
    fps_shown: i32,
    fps_clock: f32,
}

fn build_sphere(lon: usize, lats: &[f32]) -> Vec<[f32; 6]> {
    let mut rings: Vec<Vec<[f32; 3]>> = Vec::new();
    for &lat in lats {
        let phi = lat.to_radians();
        let mut ring = Vec::new();
        for j in 0..lon {
            let th = j as f32 * 2.0 * std::f32::consts::PI / lon as f32;
            ring.push([phi.sin() * th.cos(), phi.cos(), phi.sin() * th.sin()]);
        }
        rings.push(ring);
    }
    let mut tris = Vec::new();
    for i in 0..rings.len() - 1 {
        for j in 0..lon {
            let j1 = (j + 1) % lon;
            let (a, b, c, d) = (rings[i][j], rings[i][j1], rings[i + 1][j1], rings[i + 1][j]);
            for v in [a, b, d, b, c, d] {
                tris.push([v[0], v[1], v[2], v[0], v[1], v[2]]);
            }
        }
    }
    tris
}

fn find_spawn(seed: u32) -> (f32, f32, f32) {
    let mut best: Option<(i32, i32, i32)> = None;
    let mut bestd = i64::MAX;
    for x in -24..=24 {
        for z in -24..=24 {
            let h = column_h(seed, x, z);
            if h <= WATER_LVL + 1 || surface_block(seed, x, z, h) != GRASS {
                continue;
            }
            let mut near = false;
            for tx in x - 5..=x + 5 {
                for tz in z - 5..=z + 5 {
                    if tree_at(seed, tx, tz).is_some() {
                        near = true;
                    }
                }
            }
            if near {
                continue;
            }
            let mut flat = true;
            for (dx, dz) in [(-1, 0), (1, 0), (0, -1), (0, 1)] {
                if (column_h(seed, x + dx, z + dz) - h).abs() > 1 {
                    flat = false;
                }
            }
            if !flat {
                continue;
            }
            let d = (x as i64) * (x as i64) + (z as i64) * (z as i64);
            if d < bestd {
                bestd = d;
                best = Some((x, h, z));
            }
        }
    }
    match best {
        Some((x, h, z)) => (x as f32 + 0.5, h as f32 + 1.0, z as f32 + 0.5),
        None => (0.5, 42.0, 0.5),
    }
}

#[derive(Default, Clone, Copy)]
struct ExtAddrs {
    gen_buffers: usize,
    bind_buffer: usize,
    buffer_data: usize,
    gen_vertex_arrays: usize,
    bind_vertex_array: usize,
    vertex_attrib_pointer: usize,
    enable_vertex_attrib_array: usize,
    draw_arrays: usize,
    create_shader: usize,
    shader_source: usize,
    compile_shader: usize,
    get_shaderiv: usize,
    create_program: usize,
    attach_shader: usize,
    link_program: usize,
    get_programiv: usize,
    use_program: usize,
    get_uniform_location: usize,
    uniform1f: usize,
    uniform2f: usize,
    uniform3f: usize,
    uniform4f: usize,
}

macro_rules! extcall {
    ($ext:expr, $field:ident, $ty:ty, $($args:expr),*) => {{
        let f: $ty = unsafe { std::mem::transmute::<usize, $ty>($ext.$field) };
        unsafe { f($($args),*) }
    }};
}

impl Game {
    fn new() -> Game {
        let seed = 1337u32;
        let spawn = find_spawn(seed);
        let mut star_dirs: Vec<[f32; 3]> = Vec::new();
        for i in 0..260 {
            let y = rnd01(seed, i * 7 + 1, 99) * 0.92 + 0.04;
            let th = rnd01(seed, 31, i * 13 + 5) * 6.283185307;
            let rr = (1.0 - y * y).max(0.0).sqrt();
            star_dirs.push([rr * th.cos(), y, rr * th.sin()]);
        }
        let mut inv = [0u32; NTHING];
        inv[BULLET] = 12;
        inv[APPLE] = 2;
        Game {
            hwnd: 0,
            dc: 0,
            rc: 0,
            seed,
            edits: EditMap::default(),
            px: spawn.0,
            py: spawn.1,
            pz: spawn.2,
            spawn,
            vy: 0.0,
            yaw: 0.6,
            pitch: -0.12,
            on_ground: false,
            fly: false,
            survival: true,
            health: 20,
            hunger: 20,
            air: 10.0,
            hunger_timer: 16.0,
            regen_timer: 4.0,
            starve_timer: 0.0,
            drown_timer: 0.0,
            dead: false,
            dead_timer: 0.0,
            selected: 0,
            inv,
            keys: [false; 256],
            mouse_l: false,
            mouse_r: false,
            captured: false,
            have_mouse: false,
            mx: 0,
            my: 0,
            running: true,
            has_target: false,
            tx: 0, ty: 0, tz: 0,
            axc: 0, ayc: 0, azc: 0,
            target_cell: (i32::MIN, 0, 0),
            target_hp: 0,
            place_cd: 0.0,
            fire_cd: 0.0,
            recoil: 0.0,
            flash_t: 0.0,
            bob_phase: 0.0,
            bob_amt: 0.0,
            time: 0.0,
            tr_a: [0.0; 3],
            tr_b: [0.0; 3],
            tr_life: 0.0,
            ammo_warn: 0.0,
            panel_open: false,
            rng: 0x51F1_5EED,
            parts: Vec::new(),
            items: Vec::new(),
            sphere: build_sphere(8, &[0.0, 45.0, 90.0, 135.0, 180.0]),
            sphere_low: build_sphere(6, &[0.0, 60.0, 120.0, 180.0]),
            vbo_ready: false,
            vbo_ok: false,
            vbo_dbg: "",
            prog: 0,
            vao_near: 0,
            vao_low: 0,
            last_vao: 0,
            loc_center: -1,
            loc_radius: -1,
            loc_base: -1,
            loc_eye: -1,
            loc_sun: -1,
            loc_fog_color: -1,
            loc_fog_range: -1,
            ext: ExtAddrs::default(),
            snap_x: 0,
            snap_y: 0,
            snap_ok: false,
            cursor_hidden: false,
            kvx: 0.0,
            kvy: 0.0,
            kvz: 0.0,
            shake: 0.0,
            fov_cur: 70.0,
            pending_booms: Vec::new(),
            grenades: Vec::new(),
            balloons: Vec::new(),
            crates: Vec::new(),
            score: 0,
            combo: 0,
            combo_timer: 0.0,
            balloon_timer: 1.0,
            crate_timer: 25.0,
            jumps_left: 2,
            prev_space: false,
            low_g: false,
            rainbow: false,
            warn_grenade: false,
            tr_cr: 1.0,
            tr_cg: 0.85,
            tr_cb: 0.4,
            tod: 0.16,
            flash_on: true,
            star_dirs,
            loc_light: -1,
            loc_flash: -1,
            loc_fwd: -1,
            fps_frames: 0,
            fps_shown: 0,
            fps_clock: 0.0,
        }
    }

    fn rnd(&mut self) -> f32 {
        self.rng ^= self.rng << 13;
        self.rng ^= self.rng >> 17;
        self.rng ^= self.rng << 5;
        (self.rng & 0xFF_FFFF) as f32 / 16777215.0
    }

    fn world_get(&self, x: i32, y: i32, z: i32) -> u8 {
        if let Some(&t) = self.edits.get(&(x, y, z)) {
            return t;
        }
        if y < 0 || y >= WY {
            return AIR;
        }
        if let Some(t) = tree_override(self.seed, x, y, z) {
            return t;
        }
        let h = column_h(self.seed, x, z);
        let surf = if y == h { surface_block(self.seed, x, z, h) } else { GRASS };
        terrain_col(self.seed, x, h, surf, y, z)
    }

    fn set_block(&mut self, x: i32, y: i32, z: i32, t: u8) {
        self.edits.insert((x, y, z), t);
    }

    fn solid_at(&self, x: i32, y: i32, z: i32) -> bool {
        if y < 0 {
            return true;
        }
        if y >= WY {
            return false;
        }
        let b = self.world_get(x, y, z);
        b != AIR && b != WATER
    }

    fn collides(&self, x: f32, y: f32, z: f32) -> bool {
        let x0 = (x - PLAYER_HW).floor() as i32;
        let x1 = (x + PLAYER_HW).floor() as i32;
        let y0 = y.floor() as i32;
        let y1 = (y + PLAYER_H).floor() as i32;
        let z0 = (z - PLAYER_HW).floor() as i32;
        let z1 = (z + PLAYER_HW).floor() as i32;
        for i in x0..=x1 {
            for j in y0..=y1 {
                for k in z0..=z1 {
                    if self.solid_at(i, j, k) {
                        return true;
                    }
                }
            }
        }
        false
    }

    fn cell_hits_player(&self, cx: i32, cy: i32, cz: i32) -> bool {
        (cx as f32) < self.px + PLAYER_HW
            && (cx as f32 + 1.0) > self.px - PLAYER_HW
            && (cy as f32) < self.py + PLAYER_H
            && (cy as f32 + 1.0) > self.py
            && (cz as f32) < self.pz + PLAYER_HW
            && (cz as f32 + 1.0) > self.pz - PLAYER_HW
    }

    fn raycast(&self, o: [f32; 3], d: [f32; 3], maxd: f32) -> Option<((i32, i32, i32), (i32, i32, i32), f32)> {
        let mut t = 0.0f32;
        let mut last = (o[0].floor() as i32, o[1].floor() as i32, o[2].floor() as i32);
        while t <= maxd {
            let cx = (o[0] + d[0] * t).floor() as i32;
            let cy = (o[1] + d[1] * t).floor() as i32;
            let cz = (o[2] + d[2] * t).floor() as i32;
            if (cx, cy, cz) != last {
                let b = self.world_get(cx, cy, cz);
                if b != AIR && b != WATER {
                    return Some(((cx, cy, cz), last, t));
                }
                last = (cx, cy, cz);
            }
            t += 0.05;
        }
        None
    }

    fn spawn_burst(&mut self, c: [f32; 3], rgb: [f32; 3], n: usize, speed: f32) {
        for _ in 0..n {
            if self.parts.len() >= 320 {
                break;
            }
            let maxlife = 0.35 + self.rnd() * 0.45;
            let j = 0.75 + self.rnd() * 0.45;
            let (rx, ry, rz) = (self.rnd(), self.rnd(), self.rnd());
            let (vx, vy, vz) = (self.rnd(), self.rnd(), self.rnd());
            let size = 0.05 + self.rnd() * 0.07;
            self.parts.push(Particle {
                x: c[0] + (rx - 0.5) * 0.7,
                y: c[1] + (ry - 0.5) * 0.7,
                z: c[2] + (rz - 0.5) * 0.7,
                vx: (vx - 0.5) * 2.0 * speed,
                vy: vy * speed * 1.4,
                vz: (vz - 0.5) * 2.0 * speed,
                life: maxlife,
                maxlife,
                size,
                r: rgb[0] * j,
                g: rgb[1] * j,
                b: rgb[2] * j,
            });
        }
    }

    fn spawn_item(&mut self, x: f32, y: f32, z: f32, thing: usize) {
        if self.items.len() >= 256 {
            self.items.remove(0);
        }
        let (vx, vy, vz) = ((self.rnd() - 0.5) * 1.6, 2.2 + self.rnd() * 1.4, (self.rnd() - 0.5) * 1.6);
        self.items.push(ItemDrop {
            x,
            y,
            z,
            vx,
            vy,
            vz,
            thing,
            age: 0.0,
            rest: false,
        });
    }

    fn hurt(&mut self, dmg: i32) {
        if !self.survival || self.dead {
            return;
        }
        self.health -= dmg;
        if self.health <= 0 {
            self.health = 0;
            self.dead = true;
            self.dead_timer = 1.6;
            self.panel_open = false;
            // drop carried inventory where you fell
            let (fx, fy, fz) = (self.px, self.py + 1.0, self.pz);
            for t in 1..NTHING {
                let cnt = self.inv[t].min(24);
                for _ in 0..cnt {
                    let (ox, oz) = ((self.rnd() - 0.5) * 1.6, (self.rnd() - 0.5) * 1.6);
                    self.spawn_item(fx + ox, fy, fz + oz, t);
                }
            }
            self.inv = [0; NTHING];
        }
    }

    fn respawn(&mut self) {
        self.px = self.spawn.0;
        self.py = self.spawn.1;
        self.pz = self.spawn.2;
        self.vy = 0.0;
        self.yaw = 0.6;
        self.pitch = -0.12;
        self.health = 20;
        self.hunger = 20;
        self.air = 10.0;
        self.dead = false;
        self.dead_timer = 0.0;
    }

    fn eat_apple(&mut self) {
        if self.dead {
            return;
        }
        if self.inv[APPLE] > 0 && (self.hunger < 20 || self.health < 20) {
            self.inv[APPLE] -= 1;
            self.hunger = (self.hunger + 6).min(20);
            self.health = (self.health + 2).min(20);
        }
    }

    fn can_afford(&self, idx: usize) -> bool {
        if !self.survival {
            return true;
        }
        RECIPES[idx].1.iter().all(|&(t, c)| self.inv[t] >= c)
    }

    fn craft(&mut self, idx: usize) {
        if idx >= RECIPES.len() || self.dead {
            return;
        }
        if !self.can_afford(idx) {
            return;
        }
        if self.survival {
            for &(t, c) in RECIPES[idx].1 {
                self.inv[t] -= c;
            }
        }
        let out = RECIPES[idx].2;
        self.inv[out.0] += out.1;
    }

    fn update(&mut self, dt: f32) {
        self.time += dt;
        self.tod = (self.tod + dt / 480.0) % 1.0;
        // particles always simulate
        for p in self.parts.iter_mut() {
            if p.life > 0.0 {
                p.life -= dt;
                p.vy -= 9.0 * dt;
                p.x += p.vx * dt;
                p.y += p.vy * dt;
                p.z += p.vz * dt;
            }
        }
        self.parts.retain(|p| p.life > 0.0);

        if self.dead {
            self.dead_timer -= dt;
            if self.dead_timer <= 0.0 {
                self.respawn();
            }
            return;
        }

        if self.keys[VK_LEFT] {
            self.yaw += 2.0 * dt;
        }
        if self.keys[VK_RIGHT] {
            self.yaw -= 2.0 * dt;
        }
        if self.keys[VK_UP] {
            self.pitch += 1.5 * dt;
        }
        if self.keys[VK_DOWN] {
            self.pitch -= 1.5 * dt;
        }
        self.pitch = self.pitch.clamp(-1.55, 1.55);

        let fx = -self.yaw.sin();
        let fz = -self.yaw.cos();
        let rx = self.yaw.cos();
        let rz = -self.yaw.sin();
        let mf = (self.keys[b'W' as usize] as i32 - self.keys[b'S' as usize] as i32) as f32;
        let ms = (self.keys[b'D' as usize] as i32 - self.keys[b'A' as usize] as i32) as f32;
        let (mut wx, mut wz) = (fx * mf + rx * ms, fz * mf + rz * ms);
        let wl = (wx * wx + wz * wz).sqrt();
        if wl > 1.0 {
            wx /= wl;
            wz /= wl;
        }
        let moving = wl > 0.05;

        let feet_block = self.world_get(self.px.floor() as i32, self.py.floor() as i32, self.pz.floor() as i32);
        let swimming = feet_block == WATER && !self.fly;
        let sprinting = self.keys[VK_SHIFT] && !self.fly && wl > 0.1;
        let gf: f32 = if self.low_g { 0.35 } else { 1.0 };
        let mut speed = if self.fly { FLY_SPEED } else { WALK_SPEED };
        if sprinting {
            speed *= 1.55;
        }
        if swimming {
            speed *= 0.6;
        }

        let nx = self.px + wx * speed * dt;
        if !self.collides(nx, self.py, self.pz) {
            self.px = nx;
        }
        let nz = self.pz + wz * speed * dt;
        if !self.collides(self.px, self.py, nz) {
            self.pz = nz;
        }

        if self.fly {
            self.vy = ((self.keys[VK_SPACE] as i32 - self.keys[VK_SHIFT] as i32) as f32) * 8.0;
            let ny = self.py + self.vy * dt;
            if !self.collides(self.px, ny, self.pz) {
                self.py = ny;
            }
            self.on_ground = false;
        } else if swimming {
            self.vy -= 7.0 * dt;
            if self.keys[VK_SPACE] {
                self.vy = 3.6;
            }
            self.vy = self.vy.max(-3.5);
            let ny = self.py + self.vy * dt;
            if !self.collides(self.px, ny, self.pz) {
                self.py = ny;
                self.on_ground = false;
            } else {
                if self.vy < 0.0 {
                    self.on_ground = true;
                }
                self.vy = 0.0;
            }
        } else {
            if self.keys[VK_SPACE] && !self.prev_space && !self.on_ground && self.jumps_left > 0 {
                self.vy = JUMP_V * 0.92;
                self.jumps_left -= 1;
                let feet = [self.px, self.py + 0.2, self.pz];
                self.spawn_burst(feet, [0.9, 0.9, 0.9], 8, 1.2);
            }
            if self.keys[VK_SPACE] && self.on_ground {
                self.vy = JUMP_V;
                self.on_ground = false;
            }
            self.vy -= GRAVITY * gf * dt;
            self.vy = self.vy.max(-30.0);
            let vy_before = self.vy;
            let ny = self.py + self.vy * dt;
            if !self.collides(self.px, ny, self.pz) {
                self.py = ny;
                self.on_ground = false;
            } else {
                if vy_before < -13.5 {
                    self.shake = (self.shake + 0.35).min(1.0);
                    let dmg = (((-vy_before) - 12.0) / 2.5) as i32;
                    self.hurt(dmg.clamp(1, 10));
                }
                if vy_before < 0.0 {
                    self.on_ground = true;
                }
                self.vy = 0.0;
            }
        }

        self.prev_space = self.keys[VK_SPACE];
        if self.on_ground {
            self.jumps_left = 2;
        }
        if self.py < -10.0 {
            self.respawn();
        }

        // survival vitals
        if self.survival {
            self.hunger_timer -= dt;
            if self.hunger_timer <= 0.0 {
                if self.hunger > 0 {
                    self.hunger -= 1;
                }
                self.hunger_timer = if moving { 16.0 } else { 40.0 };
            }
            if self.hunger >= 16 && self.health < 20 {
                self.regen_timer -= dt;
                if self.regen_timer <= 0.0 {
                    self.health += 1;
                    self.regen_timer = 4.0;
                }
            } else {
                self.regen_timer = 4.0;
            }
            if self.hunger == 0 {
                self.starve_timer += dt;
                if self.starve_timer >= 4.0 {
                    self.starve_timer = 0.0;
                    if self.health > 1 {
                        self.health -= 1;
                    }
                }
            } else {
                self.starve_timer = 0.0;
            }
            let eye_block = self.world_get(self.px.floor() as i32, (self.py + EYE_H).floor() as i32, self.pz.floor() as i32);
            if eye_block == WATER && !self.fly {
                self.air -= dt;
                if self.air <= 0.0 {
                    self.air = 0.0;
                    self.drown_timer += dt;
                    if self.drown_timer >= 0.9 {
                        self.drown_timer = 0.0;
                        self.hurt(1);
                    }
                }
            } else {
                self.air = (self.air + dt * 3.0).min(10.0);
                self.drown_timer = 0.0;
            }
            if self.dead {
                return;
            }
        }

        // camera basis for shooting
        let (sy, cy) = (self.yaw.sin(), self.yaw.cos());
        let (sp, cp) = (self.pitch.sin(), self.pitch.cos());
        let fwd = [-sy * cp, sp, -cy * cp];
        let right = [cy, 0.0, -sy];
        let up = [sy * sp, cp, cy * sp];
        let eye = [self.px, self.py + EYE_H, self.pz];

        match self.raycast(eye, fwd, REACH) {
            Some((hit, front, _)) => {
                self.has_target = true;
                self.tx = hit.0;
                self.ty = hit.1;
                self.tz = hit.2;
                self.axc = front.0;
                self.ayc = front.1;
                self.azc = front.2;
                if hit != self.target_cell {
                    self.target_cell = hit;
                    self.target_hp = block_hp_of(self.world_get(hit.0, hit.1, hit.2));
                }
            }
            None => {
                self.has_target = false;
                self.target_cell = (i32::MIN, 0, 0);
                self.target_hp = 0;
            }
        }

        // gun feel timers + bob
        self.fire_cd -= dt;
        self.recoil = (self.recoil - dt * 5.0).max(0.0);
        self.flash_t -= dt;
        self.tr_life -= dt;
        self.ammo_warn -= dt;
        let bob_target = if moving && (self.on_ground || self.fly) { 1.0 } else { 0.0 };
        self.bob_amt += (bob_target - self.bob_amt) * (dt * 8.0).min(1.0);
        if self.bob_amt > 0.03 {
            self.bob_phase += dt * 9.0 * self.bob_amt;
        }
        // sprint FOV kick, knockback decay, screen shake, TNT chain reactions
        let fov_target = if sprinting { 76.0 } else { 70.0 };
        self.fov_cur += (fov_target - self.fov_cur) * (dt * 6.0).min(1.0);
        self.shake = (self.shake - dt * 1.8).max(0.0);
        if self.combo_timer > 0.0 {
            self.combo_timer -= dt;
            if self.combo_timer <= 0.0 {
                self.combo = 0;
            }
        }
        {
            let dec = (-dt * 3.5).exp();
            self.kvx *= dec;
            self.kvy *= dec;
            self.kvz *= dec;
            if self.kvx.abs() > 0.01 || self.kvy.abs() > 0.01 || self.kvz.abs() > 0.01 {
                let nx2 = self.px + self.kvx * dt;
                if !self.collides(nx2, self.py, self.pz) {
                    self.px = nx2;
                } else {
                    self.kvx = 0.0;
                }
                let nz2 = self.pz + self.kvz * dt;
                if !self.collides(self.px, self.py, nz2) {
                    self.pz = nz2;
                } else {
                    self.kvz = 0.0;
                }
                let ny2 = self.py + self.kvy * dt;
                if !self.collides(self.px, ny2, self.pz) {
                    self.py = ny2;
                } else {
                    self.kvy = 0.0;
                }
            }
        }
        {
            let mut i = 0;
            while i < self.pending_booms.len() {
                self.pending_booms[i].1 -= dt;
                if self.pending_booms[i].1 <= 0.0 {
                    let (cell, _) = self.pending_booms.remove(i);
                    if self.world_get(cell.0, cell.1, cell.2) == TNTB {
                        self.set_block(cell.0, cell.1, cell.2, AIR);
                        let cc = [cell.0 as f32 + 0.5, cell.1 as f32 + 0.5, cell.2 as f32 + 0.5];
                        self.explode(cc, 3.0);
                    }
                } else {
                    i += 1;
                }
            }
        }

        // thrown grenades: arc, then boom on impact or fuse expiry
        {
            let mut gi = 0;
            while gi < self.grenades.len() {
                let (mut gx, mut gy, mut gz, mut gvx, mut gvy, mut gvz) = {
                    let g = &self.grenades[gi];
                    (g.x, g.y, g.z, g.vx, g.vy, g.vz)
                };
                self.grenades[gi].fuse -= dt;
                let fuse = self.grenades[gi].fuse;
                gvy -= GRAVITY * gf * dt;
                gx += gvx * dt;
                gy += gvy * dt;
                gz += gvz * dt;
                let hit_ground = self.solid_at(gx.floor() as i32, gy.floor() as i32, gz.floor() as i32)
                    || self.solid_at(gx.floor() as i32, (gy - 0.3).floor() as i32, gz.floor() as i32);
                if fuse <= 0.0 || hit_ground {
                    self.grenades.remove(gi);
                    self.explode([gx, gy, gz], 2.8);
                } else {
                    let g = &mut self.grenades[gi];
                    g.x = gx;
                    g.y = gy;
                    g.z = gz;
                    g.vx = gvx;
                    g.vy = gvy;
                    g.vz = gvz;
                    gi += 1;
                }
            }
        }
        // target balloons drifting around the player
        self.balloon_timer -= dt;
        if self.balloon_timer <= 0.0 {
            self.balloon_timer = 2.5;
            if self.balloons.len() < 6 {
                let a = self.rnd() * 6.283185307;
                let d = 8.0 + self.rnd() * 8.0;
                let bx = self.px + a.cos() * d;
                let bz = self.pz + a.sin() * d;
                let top = column_h(self.seed, bx.floor() as i32, bz.floor() as i32);
                let by = top as f32 + 2.5 + self.rnd() * 2.0;
                let phase = self.rnd() * 6.283185307;
                self.balloons.push(Balloon { x: bx, y: by, z: bz, base_y: by, phase });
            }
        }
        {
            let mut bi = 0;
            while bi < self.balloons.len() {
                let (bx, bz) = {
                    let b = &mut self.balloons[bi];
                    b.y = b.base_y + (self.time * 1.6 + b.phase).sin() * 0.35;
                    (b.x, b.z)
                };
                let dx = bx - self.px;
                let dz = bz - self.pz;
                if dx * dx + dz * dz > 2500.0 {
                    self.balloons.remove(bi);
                } else {
                    bi += 1;
                }
            }
        }
        // supply crates with loot, appearing around the world
        self.crate_timer -= dt;
        if self.crate_timer <= 0.0 && self.crates.is_empty() {
            self.crate_timer = 75.0;
            let a = self.rnd() * 6.283185307;
            let d = 18.0 + self.rnd() * 10.0;
            let cx = (self.px + a.cos() * d).floor() as i32;
            let cz = (self.pz + a.sin() * d).floor() as i32;
            let top = column_h(self.seed, cx, cz);
            if top > WATER_LVL {
                self.crates.push(Crate { x: cx, y: top + 1, z: cz, hp: 2 });
            }
        }
        if let Some(idx) = self.crates.iter().position(|c| {
            let dx = c.x as f32 + 0.5 - self.px;
            let dy = c.y as f32 + 0.6 - (self.py + 0.9);
            let dz = c.z as f32 + 0.5 - self.pz;
            dx * dx + dy * dy + dz * dz < 3.24
        }) {
            self.open_crate(idx);
        }

        // item entities: fall, rest, pick up
        let pickup_r: f32 = if self.survival { 1.35 } else { 2.1 };
        let mut i = 0;
        while i < self.items.len() {
            let (mut ix, mut iy, mut iz, mut ivx, mut ivy, mut ivz, mut rest, mut age, thing) = {
                let it = &self.items[i];
                (it.x, it.y, it.z, it.vx, it.vy, it.vz, it.rest, it.age, it.thing)
            };
            age += dt;
            if !rest {
                ivy -= 12.0 * dt;
                ix += ivx * dt;
                iy += ivy * dt;
                iz += ivz * dt;
                let below_y = (iy - 0.25).floor() as i32;
                let solid = self.solid_at(ix.floor() as i32, below_y, iz.floor() as i32);
                if solid && ivy <= 0.0 {
                    iy = below_y as f32 + 1.25;
                    ivx = 0.0;
                    ivy = 0.0;
                    ivz = 0.0;
                    rest = true;
                }
            }
            // magnetic pickup: nearby drops fly to the player
            if age > 0.35 {
                let mdx = self.px - ix;
                let mdy = (self.py + 0.9) - iy;
                let mdz = self.pz - iz;
                let md2 = mdx * mdx + mdy * mdy + mdz * mdz;
                let mag_r: f32 = if self.survival { 3.2 } else { 4.5 };
                if md2 < mag_r * mag_r && md2 > 0.01 {
                    let d = md2.sqrt();
                    let pull = 22.0 * (1.0 - d / mag_r) + 6.0;
                    ivx += mdx / d * pull * dt;
                    ivy += mdy / d * pull * dt;
                    ivz += mdz / d * pull * dt;
                    let sp2 = ivx * ivx + ivy * ivy + ivz * ivz;
                    if sp2 > 64.0 {
                        let sc = 8.0 / sp2.sqrt();
                        ivx *= sc;
                        ivy *= sc;
                        ivz *= sc;
                    }
                    rest = false;
                    ix += ivx * dt;
                    iy += ivy * dt;
                    iz += ivz * dt;
                }
            }
            let dx = ix - self.px;
            let dy = iy - (self.py + 0.9);
            let dz = iz - self.pz;
            let take = age > 0.35 && dx * dx + dy * dy + dz * dz < pickup_r * pickup_r;
            if take {
                self.inv[thing] += 1;
                self.items.remove(i);
            } else if age > 90.0 {
                self.items.remove(i);
            } else {
                let it = &mut self.items[i];
                it.x = ix;
                it.y = iy;
                it.z = iz;
                it.vx = ivx;
                it.vy = ivy;
                it.vz = ivz;
                it.rest = rest;
                it.age = age;
                i += 1;
            }
        }

        // firing
        let want_fire = (self.mouse_l || self.keys[b'K' as usize]) && !self.panel_open;
        if want_fire && self.fire_cd <= 0.0 {
            if self.survival && self.inv[BULLET] == 0 {
                self.ammo_warn = 0.9;
                self.warn_grenade = false;
                self.fire_cd = 0.18;
            } else {
                if self.survival {
                    self.inv[BULLET] -= 1;
                }
                self.fire_cd = FIRE_CD;
                self.recoil = 1.0;
                self.flash_t = 0.055;
                self.pitch = (self.pitch + 0.005).min(1.55);
                self.tr_a = [
                    eye[0] + right[0] * 0.38 - up[0] * 0.30 + fwd[0] * 0.7,
                    eye[1] - up[1] * 0.30 + fwd[1] * 0.7,
                    eye[2] + right[2] * 0.38 - up[2] * 0.30 + fwd[2] * 0.7,
                ];
                // nearest balloon / crate along the ray beats the block behind it
                let mut bal_hit: Option<(usize, f32)> = None;
                for (idx, b) in self.balloons.iter().enumerate() {
                    let rel = [b.x - eye[0], b.y - eye[1], b.z - eye[2]];
                    let t = rel[0] * fwd[0] + rel[1] * fwd[1] + rel[2] * fwd[2];
                    if t > 0.5 && t < GUN_REACH {
                        let cx = eye[0] + fwd[0] * t - b.x;
                        let cy = eye[1] + fwd[1] * t - b.y;
                        let cz = eye[2] + fwd[2] * t - b.z;
                        if cx * cx + cy * cy + cz * cz < 0.30 && bal_hit.map_or(true, |(_, bt)| t < bt) {
                            bal_hit = Some((idx, t));
                        }
                    }
                }
                let mut crate_hit: Option<(usize, f32)> = None;
                for (idx, c) in self.crates.iter().enumerate() {
                    let cc = [c.x as f32 + 0.5, c.y as f32 + 0.6, c.z as f32 + 0.5];
                    let rel = [cc[0] - eye[0], cc[1] - eye[1], cc[2] - eye[2]];
                    let t = rel[0] * fwd[0] + rel[1] * fwd[1] + rel[2] * fwd[2];
                    if t > 0.5 && t < GUN_REACH {
                        let cx = eye[0] + fwd[0] * t - cc[0];
                        let cy = eye[1] + fwd[1] * t - cc[1];
                        let cz = eye[2] + fwd[2] * t - cc[2];
                        if cx * cx + cy * cy + cz * cz < 0.72 && crate_hit.map_or(true, |(_, ct)| t < ct) {
                            crate_hit = Some((idx, t));
                        }
                    }
                }
                if self.rainbow {
                    let col = hsv_rgb(self.time * 0.7);
                    self.tr_cr = col[0];
                    self.tr_cg = col[1];
                    self.tr_cb = col[2];
                } else {
                    self.tr_cr = 1.0;
                    self.tr_cg = 0.85;
                    self.tr_cb = 0.4;
                }
                let ray = self.raycast(eye, fwd, GUN_REACH);
                let block_dist = ray.as_ref().map(|r| r.2).unwrap_or(f32::INFINITY);
                let mut handled = false;
                if let Some((bidx, _bt)) = bal_hit.filter(|&(_, t)| t < block_dist) {
                    let b = self.balloons.remove(bidx);
                    let bc = [b.x, b.y, b.z];
                    self.tr_b = bc;
                    self.spawn_burst(bc, balloon_color(b.phase), 20, 3.0);
                    self.combo_add();
                    self.score += 10 * (1 + self.combo.min(7));
                    if self.rnd() < 0.4 {
                        let loot = [APPLE, BULLET, GRENADE];
                        let li = (self.rnd() * 3.0) as usize % 3;
                        self.spawn_item(bc[0], bc[1], bc[2], loot[li]);
                    }
                    handled = true;
                } else if let Some((cidx, ct)) = crate_hit.filter(|&(_, t)| t < block_dist) {
                    let cc = {
                        let c = &self.crates[cidx];
                        [c.x as f32 + 0.5, c.y as f32 + 0.6, c.z as f32 + 0.5]
                    };
                    self.tr_b = [eye[0] + fwd[0] * ct, eye[1] + fwd[1] * ct, eye[2] + fwd[2] * ct];
                    self.crates[cidx].hp -= 1;
                    self.spawn_burst(cc, [0.55, 0.38, 0.2], 14, 2.2);
                    if self.crates[cidx].hp <= 0 {
                        self.open_crate(cidx);
                    }
                    handled = true;
                }
                if !handled {
                    match ray {
                        Some((hit, _, dist)) => {
                            self.tr_b = [eye[0] + fwd[0] * dist, eye[1] + fwd[1] * dist, eye[2] + fwd[2] * dist];
                            let bt = self.world_get(hit.0, hit.1, hit.2);
                            let rgb = thing_rgb(bt as usize);
                            let impact = [
                                eye[0] + fwd[0] * (dist - 0.05).max(0.0),
                                eye[1] + fwd[1] * (dist - 0.05).max(0.0),
                                eye[2] + fwd[2] * (dist - 0.05).max(0.0),
                            ];
                            if hit.1 > 0 {
                                if hit != self.target_cell {
                                    self.target_cell = hit;
                                    self.target_hp = block_hp_of(bt);
                                }
                                self.target_hp -= 1;
                                self.spawn_burst(impact, rgb, 5, 1.7);
                                if self.target_hp <= 0 {
                                    let center = [hit.0 as f32 + 0.5, hit.1 as f32 + 0.5, hit.2 as f32 + 0.5];
                                    self.set_block(hit.0, hit.1, hit.2, AIR);
                                    if bt == TNTB {
                                        self.explode(center, 3.5);
                                    } else {
                                        self.spawn_burst(center, rgb, 26, 2.8);
                                        self.drop_for(bt, center);
                                        self.combo_add();
                                        self.score += 1;
                                    }
                                    self.target_cell = (i32::MIN, 0, 0);
                                    self.target_hp = 0;
                                    self.has_target = false;
                                }
                            } else {
                                self.spawn_burst(impact, rgb, 4, 1.5);
                            }
                        }
                        None => {
                            self.tr_b = [eye[0] + fwd[0] * 36.0, eye[1] + fwd[1] * 36.0, eye[2] + fwd[2] * 36.0];
                        }
                    }
                }
                self.tr_life = 0.09;
                // ejected brass casings (tiny, flung right/up from the muzzle)
                for _ in 0..2 {
                    if self.parts.len() < 320 {
                        let (rv, uv) = (self.rnd() - 0.5, self.rnd());
                        self.parts.push(Particle {
                            x: self.tr_a[0],
                            y: self.tr_a[1],
                            z: self.tr_a[2],
                            vx: right[0] * 1.4 + up[0] * (1.2 + uv) + fwd[0] * 0.5,
                            vy: right[1] * 1.4 + up[1] * (1.2 + uv) + fwd[1] * 0.5,
                            vz: right[2] * 1.4 + up[2] * (1.2 + uv) + fwd[2] * 0.5,
                            life: 0.7,
                            maxlife: 0.7,
                            size: 0.018 + rv.abs() * 0.012,
                            r: 1.0,
                            g: 0.78,
                            b: 0.32,
                        });
                    }
                }
            }
        }

        // placing
        self.place_cd -= dt;
        let want_place = (self.mouse_r || self.keys[b'J' as usize]) && !self.panel_open;
        if want_place && self.has_target && self.place_cd <= 0.0 {
            let thing = HOTBAR[self.selected];
            let cur = self.world_get(self.axc, self.ayc, self.azc);
            if (cur == AIR || cur == WATER)
                && !self.cell_hits_player(self.axc, self.ayc, self.azc)
                && (!self.survival || self.inv[thing] > 0)
            {
                self.set_block(self.axc, self.ayc, self.azc, thing as u8);
                if self.survival {
                    self.inv[thing] -= 1;
                }
                self.place_cd = PLACE_CD;
            } else {
                self.place_cd = 0.05;
            }
        }
        if !want_place {
            self.place_cd = 0.0;
        }
    }

    fn drop_for(&mut self, bt: u8, center: [f32; 3]) {
        match bt {
            LEAF => {
                if (self.rnd() * 100.0) < 25.0 {
                    self.spawn_item(center[0], center[1], center[2], APPLE);
                }
            }
            GRASS => self.spawn_item(center[0], center[1], center[2], DIRT as usize),
            COALB => {
                self.spawn_item(center[0], center[1], center[2], BULLET);
                self.spawn_item(center[0], center[1], center[2], BULLET);
            }
            GOLDB => {
                self.score += 25;
            }
            WATER | AIR | TNTB => {}
            t => self.spawn_item(center[0], center[1], center[2], t as usize),
        }
    }

    fn combo_add(&mut self) {
        self.combo = (self.combo + 1).min(99);
        self.combo_timer = 2.5;
    }

    fn throw_grenade(&mut self) {
        if self.dead || self.panel_open {
            return;
        }
        if self.survival {
            if self.inv[GRENADE] == 0 {
                self.ammo_warn = 0.9;
                self.warn_grenade = true;
                return;
            }
            self.inv[GRENADE] -= 1;
        }
        let (fwd, _right, up) = self.cam_basis();
        let eye = [self.px, self.py + EYE_H, self.pz];
        self.grenades.push(Grenade {
            x: eye[0] + fwd[0] * 0.6,
            y: eye[1] + fwd[1] * 0.6 - 0.1,
            z: eye[2] + fwd[2] * 0.6,
            vx: fwd[0] * 17.0 + up[0] * 3.5,
            vy: fwd[1] * 17.0 + up[1] * 3.5,
            vz: fwd[2] * 17.0 + up[2] * 3.5,
            fuse: 2.2,
        });
        self.recoil = 0.6;
    }

    fn open_crate(&mut self, idx: usize) {
        let c = self.crates.remove(idx);
        let center = [c.x as f32 + 0.5, c.y as f32 + 0.6, c.z as f32 + 0.5];
        self.spawn_burst(center, [0.55, 0.38, 0.2], 18, 2.5);
        for _ in 0..3 {
            self.spawn_item(center[0], center[1] + 0.3, center[2], BULLET);
        }
        self.spawn_item(center[0], center[1] + 0.3, center[2], APPLE);
        self.spawn_item(center[0], center[1] + 0.3, center[2], GRENADE);
        self.spawn_item(center[0], center[1] + 0.3, center[2], TNT);
        self.score += 50;
        self.combo_add();
    }

    fn explode(&mut self, c: [f32; 3], radius: f32) {
        let r = radius.ceil() as i32;
        let (cx, cy, cz) = (c[0].floor() as i32, c[1].floor() as i32, c[2].floor() as i32);
        for x in cx - r..=cx + r {
            for y in cy - r..=cy + r {
                for z in cz - r..=cz + r {
                    let dx = x as f32 + 0.5 - c[0];
                    let dy = y as f32 + 0.5 - c[1];
                    let dz = z as f32 + 0.5 - c[2];
                    if dx * dx + dy * dy + dz * dz > radius * radius {
                        continue;
                    }
                    let bt = self.world_get(x, y, z);
                    if bt == AIR || bt == WATER || y <= 0 {
                        continue;
                    }
                    if bt == TNTB {
                        if (x, y, z) != (cx, cy, cz) {
                            let fuse = 0.2 + self.rnd() * 0.4;
                            self.pending_booms.push(((x, y, z), fuse));
                        }
                        continue;
                    }
                    self.set_block(x, y, z, AIR);
                    if self.rnd() < 0.55 {
                        let cc = [x as f32 + 0.5, y as f32 + 0.5, z as f32 + 0.5];
                        self.drop_for(bt, cc);
                    }
                }
            }
        }
        self.spawn_burst(c, [1.0, 0.55, 0.15], 42, 5.0);
        self.spawn_burst(c, [0.9, 0.3, 0.1], 26, 3.5);
        self.spawn_burst(c, [0.35, 0.35, 0.35], 30, 2.2);
        self.shake = (self.shake + 0.55).min(1.0);
        // knockback + damage to the player
        let pc = [self.px, self.py + 0.9, self.pz];
        let (dx, dy, dz) = (pc[0] - c[0], pc[1] - c[1], pc[2] - c[2]);
        let dist = (dx * dx + dy * dy + dz * dz).sqrt();
        let reach = radius + 3.0;
        if dist < reach && dist > 0.001 {
            let f = 1.0 - dist / reach;
            let inv = 1.0 / dist.max(0.4);
            self.kvx += dx * inv * f * 16.0;
            self.kvy += dy * inv * f * 16.0 + f * 7.0;
            self.kvz += dz * inv * f * 16.0;
            if self.survival && f > 0.22 {
                self.hurt((f * 12.0) as i32 + 1);
            }
            self.shake = (self.shake + f * 0.5).min(1.0);
        }
    }
}

// ---- small text font (3x5 pixels) -----------------------------------------------
fn glyph(c: char) -> [u8; 5] {
    match c.to_ascii_uppercase() {
        'A' => [2, 5, 7, 5, 5],
        'B' => [6, 5, 6, 5, 6],
        'C' => [3, 4, 4, 4, 3],
        'D' => [6, 5, 5, 5, 6],
        'E' => [7, 4, 6, 4, 7],
        'F' => [7, 4, 6, 4, 4],
        'G' => [3, 4, 5, 5, 3],
        'H' => [5, 5, 7, 5, 5],
        'I' => [7, 2, 2, 2, 7],
        'J' => [1, 1, 1, 5, 2],
        'K' => [5, 6, 4, 6, 5],
        'L' => [4, 4, 4, 4, 7],
        'M' => [5, 7, 7, 5, 5],
        'N' => [5, 7, 7, 7, 5],
        'O' => [2, 5, 5, 5, 2],
        'P' => [6, 5, 6, 4, 4],
        'Q' => [2, 5, 5, 6, 3],
        'R' => [6, 5, 6, 5, 5],
        'S' => [3, 4, 2, 1, 6],
        'T' => [7, 2, 2, 2, 2],
        'U' => [5, 5, 5, 5, 7],
        'V' => [5, 5, 5, 5, 2],
        'W' => [5, 5, 7, 7, 5],
        'X' => [5, 5, 2, 5, 5],
        'Y' => [5, 5, 2, 2, 2],
        'Z' => [7, 1, 2, 4, 7],
        '0' => [3, 5, 5, 5, 6],
        '1' => [2, 6, 2, 2, 7],
        '2' => [6, 1, 2, 4, 7],
        '3' => [6, 1, 2, 1, 6],
        '4' => [5, 5, 7, 1, 1],
        '5' => [7, 4, 6, 1, 6],
        '6' => [3, 4, 6, 5, 2],
        '7' => [7, 1, 1, 2, 2],
        '8' => [2, 5, 2, 5, 2],
        '9' => [2, 5, 3, 1, 6],
        '.' => [0, 0, 0, 0, 2],
        ':' => [0, 2, 0, 2, 0],
        '+' => [0, 2, 7, 2, 0],
        '-' => [0, 0, 7, 0, 0],
        '/' => [1, 1, 2, 4, 4],
        '>' => [4, 2, 1, 2, 4],
        '%' => [5, 1, 2, 4, 5],
        '!' => [2, 2, 2, 0, 2],
        '?' => [6, 1, 2, 0, 2],
        '\'' => [2, 2, 0, 0, 0],
        _ => [0, 0, 0, 0, 0],
    }
}

fn quad2d(x: f32, y: f32, w: f32, h: f32) {
    unsafe {
        glBegin(GL_QUADS);
        glVertex2f(x, y);
        glVertex2f(x + w, y);
        glVertex2f(x + w, y + h);
        glVertex2f(x, y + h);
        glEnd();
    }
}

fn draw_text(x: f32, y: f32, s: &str, r: f32, g: f32, b: f32, scale: f32) {
    unsafe { glColor3f(r, g, b) };
    for (i, ch) in s.chars().enumerate() {
        if ch == ' ' {
            continue;
        }
        let gl = glyph(ch);
        let gx = x + i as f32 * 4.0 * scale;
        for row in 0..5 {
            for col in 0..3 {
                if gl[row] & (1 << (2 - col)) != 0 {
                    quad2d(gx + col as f32 * scale, y + row as f32 * scale, scale, scale);
                }
            }
        }
    }
}

fn text_w(s: &str, scale: f32) -> f32 {
    (s.chars().count() as f32) * 4.0 * scale - scale
}

// ---- rendering --------------------------------------------------------------------

fn normalize3(v: [f32; 3]) -> [f32; 3] {
    let l = (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt();
    if l < 1e-9 {
        [0.0, 1.0, 0.0]
    } else {
        [v[0] / l, v[1] / l, v[2] / l]
    }
}

fn ball_color(base: [f32; 3], n: [f32; 3], hvec: [f32; 3], sun: [f32; 3], light: f32) -> [f32; 3] {
    let d = n[0] * sun[0] + n[1] * sun[1] + n[2] * sun[2];
    let t = ((d + 0.2) / 1.2).clamp(0.0, 1.0);
    let diff = 0.32 + 0.70 * t * t.sqrt();
    let shade = 0.10 + (diff - 0.10) * light;
    let s = (n[0] * hvec[0] + n[1] * hvec[1] + n[2] * hvec[2]).max(0.0);
    let s2 = s * s;
    let s4 = s2 * s2;
    let spec = s4 * s4 * s2 * s * 0.45 * light;
    [
        (base[0] * shade + spec).min(1.0),
        (base[1] * shade + spec * 0.98).min(1.0),
        (base[2] * shade + spec * 0.92).min(1.0),
    ]
}

fn draw_sphere(tpl: &[[f32; 6]], c: [f32; 3], radius: f32, base: [f32; 3], eye: [f32; 3], sun: [f32; 3], light: f32) {
    let to_eye = normalize3([eye[0] - c[0], eye[1] - c[1], eye[2] - c[2]]);
    let hvec = normalize3([sun[0] + to_eye[0], sun[1] + to_eye[1], sun[2] + to_eye[2]]);
    unsafe {
        glBegin(GL_TRIANGLES);
        for v in tpl {
            let col = ball_color(base, [v[3], v[4], v[5]], hvec, sun, light);
            glColor3f(col[0], col[1], col[2]);
            glVertex3f(c[0] + v[0] * radius, c[1] + v[1] * radius, c[2] + v[2] * radius);
        }
        glEnd();
    }
}

struct Vol {
    x0: i32,
    y0: i32,
    z0: i32,
    sx: usize,
    sy: usize,
    sz: usize,
    data: Vec<u8>,
}

impl Vol {
    fn get(&self, x: i32, y: i32, z: i32) -> Option<u8> {
        let (lx, ly, lz) = (x - self.x0, y - self.y0, z - self.z0);
        if lx < 0 || ly < 0 || lz < 0 || lx as usize >= self.sx || ly as usize >= self.sy || lz as usize >= self.sz {
            return None;
        }
        Some(self.data[(lx as usize * self.sy + ly as usize) * self.sz + lz as usize])
    }
}

fn fill_volume(g: &Game, ex: f32, ey: f32, ez: f32) -> Vol {
    let x0 = (ex - VIEW_DIST).floor() as i32 - 1;
    let x1 = (ex + VIEW_DIST).ceil() as i32 + 1;
    let y0 = (ey - VIEW_DIST).floor() as i32 - 1;
    let y1 = (ey + VIEW_DIST).ceil() as i32 + 1;
    let z0 = (ez - VIEW_DIST).floor() as i32 - 1;
    let z1 = (ez + VIEW_DIST).ceil() as i32 + 1;
    let (sx, sy, sz) = ((x1 - x0 + 1) as usize, (y1 - y0 + 1) as usize, (z1 - z0 + 1) as usize);
    let mut data = vec![AIR; sx * sy * sz];
    for lx in 0..sx {
        let wx = x0 + lx as i32;
        for lz in 0..sz {
            let wz = z0 + lz as i32;
            let h = column_h(g.seed, wx, wz);
            let surf = surface_block(g.seed, wx, wz, h);
            let mut trees: Vec<(i32, i32, i32, i32)> = Vec::new();
            for tx in wx - 2..=wx + 2 {
                for tz in wz - 2..=wz + 2 {
                    if let Some((base, top)) = tree_at(g.seed, tx, tz) {
                        trees.push((tx, tz, base, top));
                    }
                }
            }
            for ly in 0..sy {
                let wy = y0 + ly as i32;
                let mut t = match g.edits.get(&(wx, wy, wz)) {
                    Some(&e) => e,
                    None => {
                        let mut t = terrain_col(g.seed, wx, h, surf, wy, wz);
                        for &(tx, tz, base, top) in &trees {
                            if wx == tx && wz == tz && (base..=top).contains(&wy) {
                                t = WOOD;
                                break;
                            }
                            let layer = wy - (top + 1);
                            if (0..3).contains(&layer) {
                                let rad = if layer == 2 { 1 } else { 2 };
                                let (dx, dz) = (wx - tx, wz - tz);
                                if dx.abs() <= rad && dz.abs() <= rad
                                    && !(layer == 2 && dx != 0 && dz != 0)
                                {
                                    let corner = dx.abs() == rad && dz.abs() == rad;
                                    if !(corner && hash3(g.seed, wx, wy, wz, 0xCAFE) % 10 < 5)
                                        && hash3(g.seed, wx, wy, wz, 0xBEEF) % 13 != 0
                                    {
                                        t = LEAF;
                                    }
                                }
                            }
                        }
                        t
                    }
                };
                if t == TORCH {
                    // stays a block; glow applied at draw time
                }
                data[(lx * sy + ly) * sz + lz] = t;
            }
        }
    }
    Vol { x0, y0, z0, sx, sy, sz, data }
}

impl Game {
    fn sun_now(&self) -> [f32; 3] {
        let a = self.tod * 6.283185307;
        normalize3([a.cos() * 0.55, a.sin(), 0.45])
    }

    fn light_now(&self) -> f32 {
        (self.sun_now()[1] * 1.7 + 0.28).clamp(0.10, 1.0)
    }

    fn day_colors(&self) -> ([f32; 3], [f32; 4]) {
        const STOPS: [(f32, [f32; 3], [f32; 4]); 7] = [
            (0.00, [0.55, 0.62, 0.85], [0.62, 0.66, 0.88, 1.0]),
            (0.06, [0.95, 0.62, 0.38], [0.92, 0.62, 0.42, 1.0]),
            (0.14, [0.47, 0.66, 0.90], [0.55, 0.72, 0.93, 1.0]),
            (0.45, [0.47, 0.66, 0.90], [0.55, 0.72, 0.93, 1.0]),
            (0.55, [0.98, 0.55, 0.32], [0.95, 0.58, 0.38, 1.0]),
            (0.65, [0.04, 0.06, 0.14], [0.08, 0.10, 0.20, 1.0]),
            (0.92, [0.04, 0.06, 0.14], [0.08, 0.10, 0.20, 1.0]),
        ];
        let t = self.tod;
        for w in STOPS.windows(2) {
            let (t0, s0, f0) = w[0];
            let (t1, s1, f1) = w[1];
            if t >= t0 && t <= t1 {
                let m = if t1 > t0 { (t - t0) / (t1 - t0) } else { 0.0 };
                let sky = [s0[0] + (s1[0] - s0[0]) * m, s0[1] + (s1[1] - s0[1]) * m, s0[2] + (s1[2] - s0[2]) * m];
                let fog = [f0[0] + (f1[0] - f0[0]) * m, f0[1] + (f1[1] - f0[1]) * m, f0[2] + (f1[2] - f0[2]) * m, 1.0];
                return (sky, fog);
            }
        }
        (STOPS[0].1, STOPS[0].2)
    }

    fn cam_basis(&self) -> ([f32; 3], [f32; 3], [f32; 3]) {
        let (sy, cy) = (self.yaw.sin(), self.yaw.cos());
        let (sp, cp) = (self.pitch.sin(), self.pitch.cos());
        ([-sy * cp, sp, -cy * cp], [cy, 0.0, -sy], [sy * sp, cp, cy * sp])
    }

    fn mk_shader(ext: &ExtAddrs, kind: u32, src: &str) -> u32 {
        unsafe {
            let sh = extcall!(ext, create_shader, unsafe extern "system" fn(u32) -> u32, kind);
            let ptr = src.as_ptr();
            let len = src.len() as i32;
            extcall!(ext, shader_source, unsafe extern "system" fn(u32, i32, *const *const u8, *const i32), sh, 1, &ptr, &len);
            extcall!(ext, compile_shader, unsafe extern "system" fn(u32), sh);
            let mut ok = 0i32;
            extcall!(ext, get_shaderiv, unsafe extern "system" fn(u32, u32, *mut i32), sh, GL_COMPILE_STATUS, &mut ok);
            if ok != 0 { sh } else { 0 }
        }
    }

    fn make_vao_ext(ext: &ExtAddrs, tpl: &[[f32; 6]]) -> u32 {
        unsafe {
            let mut vbo = 0u32;
            let mut vao = 0u32;
            extcall!(ext, gen_buffers, unsafe extern "system" fn(i32, *mut u32), 1, &mut vbo);
            extcall!(ext, gen_vertex_arrays, unsafe extern "system" fn(i32, *mut u32), 1, &mut vao);
            extcall!(ext, bind_vertex_array, unsafe extern "system" fn(u32), vao);
            extcall!(ext, bind_buffer, unsafe extern "system" fn(u32, u32), GL_ARRAY_BUFFER, vbo);
            let mut data: Vec<f32> = Vec::with_capacity(tpl.len() * 6);
            for v in tpl {
                data.extend_from_slice(v);
            }
            extcall!(ext, buffer_data, unsafe extern "system" fn(u32, isize, *const c_void, u32), GL_ARRAY_BUFFER, (data.len() * 4) as isize, data.as_ptr() as *const c_void, GL_STATIC_DRAW);
            extcall!(ext, vertex_attrib_pointer, unsafe extern "system" fn(u32, i32, u32, u8, usize, usize), 0, 3, GL_FLOAT, 0, 24, 0);
            extcall!(ext, vertex_attrib_pointer, unsafe extern "system" fn(u32, i32, u32, u8, usize, usize), 1, 3, GL_FLOAT, 0, 24, 12);
            extcall!(ext, enable_vertex_attrib_array, unsafe extern "system" fn(u32), 0);
            extcall!(ext, enable_vertex_attrib_array, unsafe extern "system" fn(u32), 1);
            vao
        }
    }

    fn ensure_vbo(&mut self) {
        if self.vbo_ready {
            return;
        }
        self.vbo_ready = true;
        unsafe {
            // Host GL (Wine/Windows) returns a version string; the LoOS
            // software runtime returns null -> stay on immediate mode there.
            // Modern entry points are not in the legacy opengl32 import
            // library, so resolve them through wglGetProcAddress.
            if glGetString(GL_VERSION).is_null() {
                self.vbo_dbg = "NOSTR";
                return;
            }
            let load = |name: &str, slot: &mut usize| {
                let cname = format!("{}\0", name);
                *slot = wglGetProcAddress(cname.as_ptr());
            };
            load("glGenBuffers", &mut self.ext.gen_buffers);
            load("glBindBuffer", &mut self.ext.bind_buffer);
            load("glBufferData", &mut self.ext.buffer_data);
            load("glGenVertexArrays", &mut self.ext.gen_vertex_arrays);
            load("glBindVertexArray", &mut self.ext.bind_vertex_array);
            load("glVertexAttribPointer", &mut self.ext.vertex_attrib_pointer);
            load("glEnableVertexAttribArray", &mut self.ext.enable_vertex_attrib_array);
            load("glDrawArrays", &mut self.ext.draw_arrays);
            load("glCreateShader", &mut self.ext.create_shader);
            load("glShaderSource", &mut self.ext.shader_source);
            load("glCompileShader", &mut self.ext.compile_shader);
            load("glGetShaderiv", &mut self.ext.get_shaderiv);
            load("glCreateProgram", &mut self.ext.create_program);
            load("glAttachShader", &mut self.ext.attach_shader);
            load("glLinkProgram", &mut self.ext.link_program);
            load("glGetProgramiv", &mut self.ext.get_programiv);
            load("glUseProgram", &mut self.ext.use_program);
            load("glGetUniformLocation", &mut self.ext.get_uniform_location);
            load("glUniform1f", &mut self.ext.uniform1f);
            load("glUniform2f", &mut self.ext.uniform2f);
            load("glUniform3f", &mut self.ext.uniform3f);
            load("glUniform4f", &mut self.ext.uniform4f);
            if self.ext.gen_buffers == 0
                || self.ext.create_shader == 0
                || self.ext.use_program == 0
            {
                self.vbo_dbg = if self.ext.gen_buffers == 0 {
                    "NOPROC-GB"
                } else if self.ext.create_shader == 0 {
                    "NOPROC-CS"
                } else {
                    "NOPROC-UP"
                };
                return;
            }
            let vs = Self::mk_shader(&self.ext, GL_VERTEX_SHADER, VS_SRC);
            let fs = Self::mk_shader(&self.ext, GL_FRAGMENT_SHADER, FS_SRC);
            if vs == 0 {
                self.vbo_dbg = "VSFAIL";
                return;
            }
            if fs == 0 {
                self.vbo_dbg = "FSFAIL";
                return;
            }
            let prog = extcall!(self.ext, create_program, unsafe extern "system" fn() -> u32,);
            extcall!(self.ext, attach_shader, unsafe extern "system" fn(u32, u32), prog, vs);
            extcall!(self.ext, attach_shader, unsafe extern "system" fn(u32, u32), prog, fs);
            extcall!(self.ext, link_program, unsafe extern "system" fn(u32), prog);
            let mut linked = 0i32;
            extcall!(self.ext, get_programiv, unsafe extern "system" fn(u32, u32, *mut i32), prog, GL_LINK_STATUS, &mut linked);
            if linked == 0 {
                self.vbo_dbg = "LINKFAIL";
                return;
            }
            self.vao_near = Self::make_vao_ext(&self.ext, &self.sphere.clone());
            self.vao_low = Self::make_vao_ext(&self.ext, &self.sphere_low.clone());
            extcall!(self.ext, bind_vertex_array, unsafe extern "system" fn(u32), 0);
            extcall!(self.ext, bind_buffer, unsafe extern "system" fn(u32, u32), GL_ARRAY_BUFFER, 0);
            self.prog = prog;
            self.loc_center = extcall!(self.ext, get_uniform_location, unsafe extern "system" fn(u32, *const u8) -> i32, prog, "u_center\0".as_ptr());
            self.loc_radius = extcall!(self.ext, get_uniform_location, unsafe extern "system" fn(u32, *const u8) -> i32, prog, "u_radius\0".as_ptr());
            self.loc_base = extcall!(self.ext, get_uniform_location, unsafe extern "system" fn(u32, *const u8) -> i32, prog, "u_base\0".as_ptr());
            self.loc_eye = extcall!(self.ext, get_uniform_location, unsafe extern "system" fn(u32, *const u8) -> i32, prog, "u_eye\0".as_ptr());
            self.loc_sun = extcall!(self.ext, get_uniform_location, unsafe extern "system" fn(u32, *const u8) -> i32, prog, "u_sun\0".as_ptr());
            self.loc_fog_color = extcall!(self.ext, get_uniform_location, unsafe extern "system" fn(u32, *const u8) -> i32, prog, "u_fog_color\0".as_ptr());
            self.loc_fog_range = extcall!(self.ext, get_uniform_location, unsafe extern "system" fn(u32, *const u8) -> i32, prog, "u_fog_range\0".as_ptr());
            self.loc_light = extcall!(self.ext, get_uniform_location, unsafe extern "system" fn(u32, *const u8) -> i32, prog, "u_light\0".as_ptr());
            self.loc_flash = extcall!(self.ext, get_uniform_location, unsafe extern "system" fn(u32, *const u8) -> i32, prog, "u_flash\0".as_ptr());
            self.loc_fwd = extcall!(self.ext, get_uniform_location, unsafe extern "system" fn(u32, *const u8) -> i32, prog, "u_fwd\0".as_ptr());
            self.vbo_ok = true;
        }
    }

    fn draw_ball_sphere(&mut self, near: bool, c: [f32; 3], radius: f32, base: [f32; 3], eye: [f32; 3]) {
        if self.vbo_ok {
            unsafe {
                let vao = if near { self.vao_near } else { self.vao_low };
                if vao != self.last_vao {
                    extcall!(self.ext, bind_vertex_array, unsafe extern "system" fn(u32), vao);
                    self.last_vao = vao;
                }
                extcall!(self.ext, uniform3f, unsafe extern "system" fn(i32, f32, f32, f32), self.loc_center, c[0], c[1], c[2]);
                extcall!(self.ext, uniform1f, unsafe extern "system" fn(i32, f32), self.loc_radius, radius);
                extcall!(self.ext, uniform3f, unsafe extern "system" fn(i32, f32, f32, f32), self.loc_base, base[0], base[1], base[2]);
                let count = if near { self.sphere.len() } else { self.sphere_low.len() };
                glDrawArrays(GL_TRIANGLES, 0, count as i32);
            }
        } else {
            let tpl = if near { &self.sphere } else { &self.sphere_low };
            draw_sphere(tpl, c, radius, base, eye, self.sun_now(), self.light_now());
        }
    }

    fn draw_world(&mut self) {
        let eye = [self.px, self.py + EYE_H, self.pz];
        let (fwd, right, up) = self.cam_basis();
        self.ensure_vbo();
        self.last_vao = 0;
        let sun = self.sun_now();
        if self.vbo_ok {
            unsafe {
                let fog_c = self.day_colors().1;
                extcall!(self.ext, use_program, unsafe extern "system" fn(u32), self.prog);
                extcall!(self.ext, uniform3f, unsafe extern "system" fn(i32, f32, f32, f32), self.loc_eye, eye[0], eye[1], eye[2]);
                extcall!(self.ext, uniform3f, unsafe extern "system" fn(i32, f32, f32, f32), self.loc_sun, sun[0], sun[1], sun[2]);
                extcall!(self.ext, uniform4f, unsafe extern "system" fn(i32, f32, f32, f32, f32), self.loc_fog_color, fog_c[0], fog_c[1], fog_c[2], fog_c[3]);
                extcall!(self.ext, uniform2f, unsafe extern "system" fn(i32, f32, f32), self.loc_fog_range, 5.0, 18.0);
                extcall!(self.ext, uniform1f, unsafe extern "system" fn(i32, f32), self.loc_light, self.light_now());
                extcall!(self.ext, uniform1f, unsafe extern "system" fn(i32, f32), self.loc_flash, if self.flash_on { 1.0 } else { 0.0 });
                extcall!(self.ext, uniform3f, unsafe extern "system" fn(i32, f32, f32, f32), self.loc_fwd, fwd[0], fwd[1], fwd[2]);
            }
        }
        let vol = fill_volume(self, eye[0], eye[1], eye[2]);
        let vd2 = (VIEW_DIST - 0.3) * (VIEW_DIST - 0.3);
        let mut seen: FxSet = FxSet::default();
        let mut water_quads: Vec<(i32, i32, i32, [f32; 3])> = Vec::new();

        for lx in 0..vol.sx {
            let x = vol.x0 + lx as i32;
            for ly in 0..vol.sy {
                let y = vol.y0 + ly as i32;
                for lz in 0..vol.sz {
                    let z = vol.z0 + lz as i32;
                    let t = vol.data[(lx * vol.sy + ly) * vol.sz + lz];
                    if t == AIR {
                        continue;
                    }
                    // exposed?
                    let exposed = [(1, 0, 0), (-1, 0, 0), (0, 1, 0), (0, -1, 0), (0, 0, 1), (0, 0, -1)]
                        .iter()
                        .any(|&(dx, dy, dz)| match vol.get(x + dx, y + dy, z + dz) {
                            None => true,
                            Some(AIR) => true,
                            _ => false,
                        });
                    if !exposed {
                        continue;
                    }
                    let c = [x as f32 + 0.5, y as f32 + 0.5, z as f32 + 0.5];
                    let dx = c[0] - eye[0];
                    let dy = c[1] - eye[1];
                    let dz = c[2] - eye[2];
                    let d2 = dx * dx + dy * dy + dz * dz;
                    if d2 > vd2 {
                        continue;
                    }
                    if dx * fwd[0] + dy * fwd[1] + dz * fwd[2] < -1.0 {
                        continue;
                    }
                    let mut base = thing_rgb(t as usize);
                    let jitter = 0.90 + 0.18 * ((hash3(self.seed, x, y, z, 0x77) >> 11) & 0xFF) as f32 / 255.0;
                    base = [base[0] * jitter, base[1] * jitter, base[2] * jitter];
                    if t == GRASS {
                        let patch = vnoise(self.seed, x as f32 * 0.09 + 100.0, z as f32 * 0.09 + 100.0);
                        let (mix_to, m) = if patch < 0.38 {
                            ([0.58, 0.60, 0.24], (0.38 - patch) / 0.38 * 0.55)
                        } else if patch > 0.62 {
                            ([0.17, 0.46, 0.15], (patch - 0.62) / 0.38 * 0.50)
                        } else {
                            (base, 0.0)
                        };
                        for k in 0..3 {
                            base[k] += (mix_to[k] - base[k]) * m;
                        }
                    }
                    // torch glow: brighten balls touching a torch
                    if t != TORCH {
                        let near_torch = [(1, 0, 0), (-1, 0, 0), (0, 1, 0), (0, -1, 0), (0, 0, 1), (0, 0, -1)]
                            .iter()
                            .any(|&(ox, oy, oz)| vol.get(x + ox, y + oy, z + oz) == Some(TORCH));
                        if near_torch {
                            base = [
                                (base[0] + 0.38).min(1.0),
                                (base[1] + 0.22).min(1.0),
                                (base[2] + 0.05).min(1.0),
                            ];
                        }
                    }
                    if t == TORCH {
                        base = [1.0, 0.78, 0.32];
                    }
                    if t == GOLDB {
                        base = [1.0, 0.85, 0.35];
                    }
                    if self.flash_on {
                        let vd = d2.sqrt();
                        if vd > 0.01 && vd < 16.0 {
                            let align = (dx * fwd[0] + dy * fwd[1] + dz * fwd[2]) / vd;
                            let mut cone = ((align - 0.86) / 0.11).clamp(0.0, 1.0);
                            cone = cone * cone * (3.0 - 2.0 * cone);
                            let boost = cone * (1.0 - vd / 16.0) * 0.55;
                            if boost > 0.0 {
                                base = [
                                    (base[0] * (1.0 + boost)).min(1.0),
                                    (base[1] * (1.0 + boost)).min(1.0),
                                    (base[2] * (1.0 + boost)).min(1.0),
                                ];
                            }
                        }
                    }
                    let radius = match t {
                        WOOD => 0.62,
                        LEAF => 0.50 * (0.94 + 0.10 * ((hash3(self.seed, x, y, z, 0x1EAF) >> 13) & 0xFF) as f32 / 255.0),
                        STONE | BRICK | PLANKS => 0.57,
                        _ => 0.60 * (0.97 + 0.05 * ((hash3(self.seed, x, y, z, 0x77) >> 11) & 0xFF) as f32 / 255.0),
                    };

                    if t == WATER && vol.get(x, y + 1, z) == Some(AIR) {
                        water_quads.push((x, y, z, base));
                        continue;
                    }
                    self.draw_ball_sphere(d2 < 49.0, c, radius, base, eye);
                    // plug the pinch between stacked trunk balls
                    if t == WOOD && vol.get(x, y + 1, z) == Some(WOOD) {
                        self.draw_ball_sphere(false, [c[0], c[1] + 0.5, c[2]], 0.38, base, eye);
                    }

                    // corner fillers: seal the saddle holes between tangent
                    // spheres on surfaces (ground types only, so canopy and
                    // trunk silhouettes stay clean)
                    if matches!(t, GRASS | DIRT | STONE | SAND | SNOW | BRICK | PLANKS) {
                        for k in 0..8 {
                            let fx = x + (k & 1);
                            let fy = y + ((k >> 1) & 1);
                            let fz = z + ((k >> 2) & 1);
                            if seen.contains(&(fx, fy, fz)) {
                                continue;
                            }
                            seen.insert((fx, fy, fz));
                            let mut n = 0i32;
                            let mut inside = true;
                            for gx in 0..2 {
                                for gy in 0..2 {
                                    for gz in 0..2 {
                                        match vol.get(fx - 1 + gx, fy - 1 + gy, fz - 1 + gz) {
                                            Some(AIR) | None => {
                                                if vol.get(fx - 1 + gx, fy - 1 + gy, fz - 1 + gz).is_none() {
                                                    inside = false;
                                                }
                                            }
                                            Some(_) => n += 1,
                                        }
                                    }
                                }
                            }
                            if !inside {
                                continue;
                            }
                            let above_air = [(fx - 1, fz - 1), (fx, fz - 1), (fx - 1, fz), (fx, fz)]
                                .iter()
                                .any(|&(ax, az)| vol.get(ax, fy + 1, az).map(|v| v == AIR).unwrap_or(true));
                            if (3..=7).contains(&n) || (n == 8 && above_air) {
                                let fc = [base[0] * 1.05, base[1] * 1.05, base[2] * 1.05];
                                self.draw_ball_sphere(false, [fx as f32, fy as f32, fz as f32], 0.34, fc, eye);
                            }
                        }
                    }

                    // meadow decor: flowers and grass tufts on exposed grass tops
                    if t == GRASS && vol.get(x, y + 1, z) == Some(AIR) {
                        let hv = hash3(self.seed, x, 0xDEC0, z, 0xF10A);
                        let pick = hv % 100;
                        let ox = (((hv >> 8) & 0xFF) as f32 / 255.0 - 0.5) * 0.55;
                        let oz = (((hv >> 16) & 0xFF) as f32 / 255.0 - 0.5) * 0.55;
                        if pick < 5 {
                            let fc = match (hv >> 20) % 4 {
                                0 => [0.88, 0.22, 0.22],
                                1 => [0.96, 0.82, 0.22],
                                2 => [0.96, 0.55, 0.72],
                                _ => [0.96, 0.96, 0.96],
                            };
                            self.draw_ball_sphere(false, [x as f32 + 0.5 + ox, y as f32 + 1.02, z as f32 + 0.5 + oz], 0.11, fc, eye);
                        } else if pick < 15 {
                            self.draw_ball_sphere(false, [x as f32 + 0.5 + ox, y as f32 + 1.0, z as f32 + 0.5 + oz], 0.16, [0.38, 0.74, 0.30], eye);
                        }
                    }
                }
            }
        }

        // items + particles (opaque small spheres)
        for idx in 0..self.items.len() {
            let (ix, iy, iz, thing, age) = {
                let it = &self.items[idx];
                (it.x, it.y, it.z, it.thing, it.age)
            };
            if age > 85.0 && (self.time * 4.0) % 1.0 < 0.5 {
                continue; // about to despawn: blink
            }
            let bob = (self.time * 3.0 + ix * 1.7 + iz * 2.3).sin() * 0.06;
            let c = [ix, iy + 0.35 + bob, iz];
            self.draw_ball_sphere(false, c, 0.17, thing_rgb(thing), eye);
        }
        // thrown grenades (blink red on a short fuse), target balloons, loot crates
        for gi in 0..self.grenades.len() {
            let (gx, gy, gz, fuse) = {
                let g = &self.grenades[gi];
                (g.x, g.y, g.z, g.fuse)
            };
            let col = if fuse < 0.5 && (self.time * 12.0) % 1.0 < 0.5 {
                [0.95, 0.25, 0.15]
            } else {
                [0.22, 0.38, 0.18]
            };
            self.draw_ball_sphere(false, [gx, gy, gz], 0.16, col, eye);
        }
        for bi in 0..self.balloons.len() {
            let (bx, by, bz, ph) = {
                let b = &self.balloons[bi];
                (b.x, b.y, b.z, b.phase)
            };
            self.draw_ball_sphere(false, [bx, by, bz], 0.42, balloon_color(ph), eye);
            self.draw_ball_sphere(false, [bx, by - 0.52, bz], 0.08, [0.6, 0.45, 0.3], eye);
        }
        for ci in 0..self.crates.len() {
            let (cx, cy, cz) = {
                let c = &self.crates[ci];
                (c.x, c.y, c.z)
            };
            let cc = [cx as f32 + 0.5, cy as f32 + 0.6, cz as f32 + 0.5];
            self.draw_ball_sphere(false, cc, 0.55, [0.55, 0.38, 0.2], eye);
            self.draw_ball_sphere(false, [cc[0], cc[1] + 0.45, cc[2]], 0.17, [0.95, 0.8, 0.3], eye);
        }
        if self.vbo_ok {
            unsafe { extcall!(self.ext, use_program, unsafe extern "system" fn(u32), 0); };
        }
        for p in &self.parts {
            let dx = p.x - eye[0];
            let dy = p.y - eye[1];
            let dz = p.z - eye[2];
            if dx * dx + dy * dy + dz * dz > (VIEW_DIST + 4.0) * (VIEW_DIST + 4.0) {
                continue;
            }
            if dx * fwd[0] + dy * fwd[1] + dz * fwd[2] < -1.0 {
                continue;
            }
            let shrink = if p.maxlife > 0.0 { p.life / p.maxlife } else { 0.0 };
            let pr = p.size * (0.5 + 0.8 * shrink);
            unsafe {
                glColor3f(p.r, p.g, p.b);
                glBegin(GL_TRIANGLE_FAN);
                glVertex3f(p.x, p.y, p.z);
                for k in 0..=8 {
                    let a = k as f32 * std::f32::consts::PI / 4.0;
                    let (ca, sa) = (a.cos(), a.sin());
                    glVertex3f(
                        p.x + (right[0] * ca + up[0] * sa) * pr,
                        p.y + (right[1] * ca + up[1] * sa) * pr,
                        p.z + (right[2] * ca + up[2] * sa) * pr,
                    );
                }
                glEnd();
            }
        }

        // ---- transparent pass: sun, clouds, water surface, tracer ----
        unsafe {
            glDepthMask(0);
            // square Minecraft sun + moon (two nested billboards each)
            for (dir, ho, hi, co, ci) in [
                (sun, 7.0f32, 4.2f32, [1.0, 0.93, 0.52, 0.95], [1.0, 0.98, 0.78, 1.0]),
                ([-sun[0], -sun[1], -sun[2]], 5.0f32, 3.0f32, [0.80, 0.85, 0.95, 0.95], [0.95, 0.97, 1.0, 1.0]),
            ] {
                for (dist, half, col) in [(115.0f32, ho, co), (114.0f32, hi, ci)] {
                    let c = [eye[0] + dir[0] * dist, eye[1] + dir[1] * dist, eye[2] + dir[2] * dist];
                    glColor4f(col[0], col[1], col[2], col[3]);
                    glBegin(GL_QUADS);
                    for (a, b) in [(-1.0, -1.0), (1.0, -1.0), (1.0, 1.0), (-1.0, 1.0)] {
                        glVertex3f(
                            c[0] + (right[0] * a + up[0] * b) * half,
                            c[1] + (right[1] * a + up[1] * b) * half,
                            c[2] + (right[2] * a + up[2] * b) * half,
                        );
                    }
                    glEnd();
                }
            }
            // stars fade in as the sun sets
            {
                let night = (0.35 - sun[1]).clamp(0.0, 1.0);
                if night > 0.02 {
                    glPointSize(2.0);
                    glColor4f(1.0, 1.0, 1.0, night);
                    glBegin(GL_POINTS);
                    for d in &self.star_dirs {
                        glVertex3f(eye[0] + d[0] * 118.0, eye[1] + d[1] * 118.0, eye[2] + d[2] * 118.0);
                    }
                    glEnd();
                    glPointSize(1.0);
                }
            }
            // chunky drifting clouds (deterministic per 16-cell patch, infinite)
            let sky_c = self.day_colors().0;
            let cl = 0.25 + 0.75 * self.light_now();
            let drift = (self.time * 1.1) % 16.0;
            let cx0 = ((eye[0] - 64.0) / 16.0).floor() as i32;
            let cx1 = ((eye[0] + 64.0) / 16.0).floor() as i32;
            let cz0 = ((eye[2] - 64.0) / 16.0).floor() as i32;
            let cz1 = ((eye[2] + 64.0) / 16.0).floor() as i32;
            for cx in cx0..=cx1 {
                for cz in cz0..=cz1 {
                    let h = hash3(self.seed, cx, 0xC10D, cz, 0x77);
                    if h % 4 != 0 {
                        continue;
                    }
                    let ox = cx as f32 * 16.0 + ((h >> 8) % 8) as f32 + drift;
                    let oz = cz as f32 * 16.0 + ((h >> 16) % 10) as f32;
                    let w = 5.0 + ((h >> 4) % 7) as f32;
                    let d = 4.0 + ((h >> 12) % 5) as f32;
                    let dx = ox + w * 0.5 - eye[0];
                    let dz = oz + d * 0.5 - eye[2];
                    let dist2 = dx * dx + dz * dz;
                    if dist2 > 80.0 * 80.0 {
                        continue;
                    }
                    let dist = dist2.sqrt();
                    let ff = ((dist - 20.0) / 50.0).clamp(0.0, 0.7);
                    let (r, gg, b) = (
                        (0.95 + (sky_c[0] - 0.95) * ff) * cl,
                        (0.97 + (sky_c[1] - 0.97) * ff) * cl,
                        (1.00 + (sky_c[2] - 1.00) * ff) * cl,
                    );
                    glColor4f(r, gg, b, 0.92);
                    glBegin(GL_QUADS);
                    // top + bottom slabs
                    glVertex3f(ox, 43.6, oz);
                    glVertex3f(ox + w, 43.6, oz);
                    glVertex3f(ox + w, 43.6, oz + d);
                    glVertex3f(ox, 43.6, oz + d);
                    glVertex3f(ox, 43.0, oz);
                    glVertex3f(ox + w, 43.0, oz);
                    glVertex3f(ox + w, 43.0, oz + d);
                    glVertex3f(ox, 43.0, oz + d);
                    glEnd();
                }
            }
            // lake surfaces
            for &(x, y, z, base) in &water_quads {
                let yt = y as f32 + 0.82;
                glColor4f(base[0], base[1], base[2], 0.78);
                glBegin(GL_QUADS);
                glVertex3f(x as f32, yt, z as f32);
                glVertex3f(x as f32 + 1.0, yt, z as f32);
                glVertex3f(x as f32 + 1.0, yt, z as f32 + 1.0);
                glVertex3f(x as f32, yt, z as f32 + 1.0);
                glEnd();
            }
            // tracer
            if self.tr_life > 0.0 {
                let a = (self.tr_life / 0.09).clamp(0.0, 1.0);
                glLineWidth(2.0);
                glColor4f(self.tr_cr, self.tr_cg, self.tr_cb, a);
                glBegin(GL_LINES);
                glVertex3f(self.tr_a[0], self.tr_a[1], self.tr_a[2]);
                glVertex3f(self.tr_b[0], self.tr_b[1], self.tr_b[2]);
                glEnd();
                glLineWidth(1.0);
            }
            glDepthMask(1);
        }
    }

    fn draw_highlight(&self) {
        if !self.has_target {
            return;
        }
        let total = block_hp_of(self.world_get(self.tx, self.ty, self.tz)) as f32;
        let frac = if total > 0.0 && self.target_cell == (self.tx, self.ty, self.tz) {
            (1.0 - self.target_hp as f32 / total).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let r = 0.60 - 0.08 * frac;
        let (pr, pg, pb) = (1.0, 1.0 - 0.75 * frac, 1.0 - 0.8 * frac);
        let (fwd, right, up) = self.cam_basis();
        let _ = fwd;
        unsafe {
            glLineWidth(2.0);
            glColor3f(pr, pg, pb);
            glBegin(GL_LINE_LOOP);
            for i in 0..14 {
                let a = i as f32 * 2.0 * std::f32::consts::PI / 14.0;
                let (ca, sa) = (a.cos(), a.sin());
                glVertex3f(
                    self.tx as f32 + 0.5 + (right[0] * ca + up[0] * sa) * r,
                    self.ty as f32 + 0.5 + (right[1] * ca + up[1] * sa) * r,
                    self.tz as f32 + 0.5 + (right[2] * ca + up[2] * sa) * r,
                );
            }
            glEnd();
            glLineWidth(1.0);
        }
    }

    fn draw_disc_icon(&self, cx: f32, cy: f32, r: f32, thing: usize) {
        let c = thing_rgb(thing);
        unsafe {
            glColor3f((c[0] * 1.35).min(1.0), (c[1] * 1.35).min(1.0), (c[2] * 1.35).min(1.0));
            glBegin(GL_TRIANGLE_FAN);
            glVertex2f(cx, cy);
            glColor3f(c[0] * 0.62, c[1] * 0.62, c[2] * 0.62);
            for i in 0..=12 {
                let a = i as f32 * 2.0 * std::f32::consts::PI / 12.0;
                glVertex2f(cx + a.cos() * r, cy + a.sin() * r);
            }
            glEnd();
        }
    }

    fn gun_px(ch: char) -> (f32, f32, f32) {
        match ch {
            'K' => (0.10, 0.10, 0.12),
            'B' => (0.07, 0.07, 0.09),
            'G' => (0.30, 0.32, 0.37),
            'g' => (0.52, 0.55, 0.60),
            'D' => (0.18, 0.19, 0.23),
            'd' => (0.24, 0.25, 0.28),
            'W' => (0.52, 0.35, 0.18),
            'w' => (0.35, 0.22, 0.12),
            'S' => (0.85, 0.62, 0.44),
            's' => (0.68, 0.46, 0.31),
            'T' => (0.09, 0.34, 0.37),
            'E' => (0.15, 0.47, 0.50),
            'R' => (0.85, 0.25, 0.20),
            'Y' => (0.88, 0.68, 0.28),
            _ => (1.0, 0.0, 1.0),
        }
    }

    fn draw_gun(&self) {
        const ROWS: [&str; 16] = [
            "....K.........KKKKKKK...............",
            "....K........KDDDDDDDK..............",
            ".K..K........KRD....K...............",
            ".KKKKKKKKKKKKKDDDDDDKKKKKKKK........",
            "KBBGGGGGGGGGGGGGGGGGGGGGGGGKKKKK....",
            "KBBBBBBBBBBBBBBBBBBBBBBBBBKWWK......",
            ".KKGgGGgGGgGGgGGgGGgGGGKKWWwWK......",
            ".KGGGGGGGGGGGGGGGGGGGGGGKWWwWK......",
            "...KDDKddKDKDDKDDKDDKKKKKKKK........",
            "....KKKKKKKKKKKKKKKKKKKKK...........",
            "..........KYYYYKK......KWWK.........",
            "..........KYYYKK......KSsSK.........",
            "..........KDDDK.......KSSSSK........",
            "...........KKK.......KSSsSK.........",
            ".....................KSSSSK.........",
            "......................KKKK..........",
        ];
        let p = 9.0f32;
        let (pivx, pivy) = (25.5 * p, 12.5 * p);
        let ang = self.recoil * 0.055;
        let (ca, sa) = (ang.cos(), ang.sin());
        let bobx = (self.bob_phase * 0.5).cos() * 3.0 * self.bob_amt;
        let boby = -self.bob_phase.sin().abs() * 5.0 * self.bob_amt;
        // muzzle (col 0, row 5 centre) anchored at 66% W, 60% H
        let mx = WIN_W as f32 * 0.66;
        let my = WIN_H as f32 * 0.60;
        let ox = mx - 0.5 * p + self.recoil * 18.0 + bobx;
        let oy = my - 5.5 * p - self.recoil * 12.0 + boby;
        let xform = |lx: f32, ly: f32| -> (f32, f32) {
            let dx = lx - pivx;
            let dy = ly - pivy;
            (ox + pivx + dx * ca - dy * sa, oy + pivy + dx * sa + dy * ca)
        };
        // forearm from the grip toward the bottom-right corner (skin + sleeve)
        let (gx, gy) = xform(pivx, pivy);
        let (tx, ty) = (WIN_W as f32 + 60.0, WIN_H as f32 + 60.0);
        let arm_quad = |t0: f32, t1: f32, half_w: f32, col: (f32, f32, f32)| {
            let (dx, dy) = (tx - gx, ty - gy);
            let len = (dx * dx + dy * dy).sqrt().max(0.001);
            let (nx, ny) = (-dy / len * half_w, dx / len * half_w);
            let (ax, ay) = (gx + dx * t0, gy + dy * t0);
            let (bx, by) = (gx + dx * t1, gy + dy * t1);
            unsafe {
                glColor3f(col.0, col.1, col.2);
                glBegin(GL_QUADS);
                glVertex2f(ax - nx, ay - ny);
                glVertex2f(ax + nx, ay + ny);
                glVertex2f(bx + nx, by + ny);
                glVertex2f(bx - nx, by - ny);
                glEnd();
            }
        };
        arm_quad(0.0, 0.45, 15.0, (0.85, 0.62, 0.44));
        arm_quad(0.38, 1.05, 20.0, (0.09, 0.34, 0.37));

        for (r, row) in ROWS.iter().enumerate() {
            for (c, ch) in row.chars().enumerate() {
                if ch == '.' {
                    continue;
                }
                let (cr, cg, cb) = Self::gun_px(ch);
                let (sx, sy) = xform((c as f32 + 0.5) * p, (r as f32 + 0.5) * p);
                unsafe { glColor3f(cr, cg, cb) };
                quad2d(sx - p * 0.5, sy - p * 0.5, p, p);
            }
        }

        if self.flash_t > 0.0 {
            let (mxp, myp) = xform(0.5 * p, 5.5 * p);
            let seed = ((self.time * 60.0) as i32 & 7) as f32;
            unsafe {
                for k in 0..8 {
                    let a = k as f32 * std::f32::consts::PI / 4.0 + seed * 0.35;
                    let len = if k & 1 == 0 { 34.0 } else { 19.0 };
                    let (px2, py2) = (-a.sin() * 5.0, a.cos() * 5.0);
                    glBegin(GL_TRIANGLES);
                    glColor3f(1.0, 0.93, 0.55);
                    glVertex2f(mxp + px2, myp + py2);
                    glVertex2f(mxp - px2, myp - py2);
                    glColor3f(1.0, 0.55, 0.12);
                    glVertex2f(mxp + a.cos() * len, myp + a.sin() * len);
                    glEnd();
                }
                glColor3f(1.0, 0.97, 0.80);
            }
            quad2d(mxp - 8.0, myp - 8.0, 16.0, 16.0);
        }
    }

    fn draw_hud(&self) {
        let (w, h) = (WIN_W as f32, WIN_H as f32);
        let (cx, cy) = (w * 0.5, h * 0.5);
        unsafe {
            glDisable(GL_DEPTH_TEST);
            glDisable(GL_CULL_FACE);
            glDisable(GL_FOG);
            glMatrixMode(GL_PROJECTION);
            glLoadIdentity();
            glOrtho(0.0, w as f64, h as f64, 0.0, -1.0, 1.0);
            glMatrixMode(GL_MODELVIEW);
            glLoadIdentity();
        }

        // underwater tint
        let eye_block = self.world_get(self.px.floor() as i32, (self.py + EYE_H).floor() as i32, self.pz.floor() as i32);
        if eye_block == WATER {
            unsafe { glColor4f(0.10, 0.30, 0.70, 0.35) };
            quad2d(0.0, 0.0, w, h);
        }

        // crosshair with centre gap (expands while firing)
        let gap = 5.0 + if self.flash_t > 0.0 { 3.0 } else { 0.0 };
        let len = gap + 9.0;
        unsafe { glColor3f(0.0, 0.0, 0.0) };
        quad2d(cx - len, cy - 1.5, len - gap, 3.0);
        quad2d(cx + gap, cy - 1.5, len - gap, 3.0);
        quad2d(cx - 1.5, cy - len, 3.0, len - gap);
        quad2d(cx - 1.5, cy + gap, 3.0, len - gap);
        unsafe { glColor3f(1.0, 1.0, 1.0) };
        quad2d(cx - len + 1.0, cy - 1.0, len - gap - 1.0, 2.0);
        quad2d(cx + gap, cy - 1.0, len - gap - 1.0, 2.0);
        quad2d(cx - 1.0, cy - len + 1.0, 2.0, len - gap - 1.0);
        quad2d(cx - 1.0, cy + gap, 2.0, len - gap - 1.0);

        // hotbar (9 slots)
        let slot = 44.0f32;
        let gap_s = 6.0f32;
        let total = HOTBAR_N as f32 * slot + (HOTBAR_N as f32 - 1.0) * gap_s;
        let x0 = (w - total) * 0.5;
        let y0 = h - slot - 14.0;
        unsafe { glColor3f(0.07, 0.08, 0.10) };
        quad2d(x0 - 8.0, y0 - 8.0, total + 16.0, slot + 16.0);
        for i in 0..HOTBAR_N {
            let sx = x0 + i as f32 * (slot + gap_s);
            let thing = HOTBAR[i];
            unsafe { glColor3f(0.16, 0.17, 0.20) };
            quad2d(sx, y0, slot, slot);
            self.draw_disc_icon(sx + slot * 0.5, y0 + slot * 0.5, 14.0, thing);
            if self.survival {
                let cnt = format!("{}", self.inv[thing]);
                let tw = text_w(&cnt, 2.0);
                draw_text(sx + slot - tw - 3.0, y0 + slot - 13.0, &cnt, 0.95, 0.95, 0.95, 2.0);
            }
            if i == self.selected {
                let (ar, ag, ab) = BRAND_ACCENT;
                unsafe {
                    glColor3f(ar, ag, ab);
                    glLineWidth(2.0);
                    glBegin(GL_LINE_LOOP);
                    glVertex2f(sx - 1.0, y0 - 1.0);
                    glVertex2f(sx + slot + 1.0, y0 - 1.0);
                    glVertex2f(sx + slot + 1.0, y0 + slot + 1.0);
                    glVertex2f(sx - 1.0, y0 + slot + 1.0);
                    glEnd();
                    glLineWidth(1.0);
                }
            }
        }
        let sel_name = THING_NAME[HOTBAR[self.selected]].to_uppercase();
        draw_text(cx - text_w(&sel_name, 2.0) * 0.5, y0 - 16.0, &sel_name, 1.0, 1.0, 1.0, 2.0);

        if self.ammo_warn > 0.0 {
            let s = if self.warn_grenade { "NO GRENADES - CRAFT (E)" } else { "NO AMMO - CRAFT BULLETS (E)" };
            draw_text(cx - text_w(s, 2.0) * 0.5, y0 - 44.0, s, 1.0, 0.35, 0.25, 2.0);
        }

        if self.score > 0 {
            let s = format!("SCORE {}", self.score);
            draw_text(cx - text_w(&s, 2.0) * 0.5, 12.0, &s, 1.0, 0.95, 0.6, 2.0);
        }
        if self.combo >= 3 {
            let s = format!("COMBO X{}", self.combo);
            let sc = 2.0 + (self.combo_timer / 2.5) * 1.5;
            draw_text(cx - text_w(&s, sc) * 0.5, 36.0, &s, 1.0, 0.75, 0.3, sc);
        }

        if self.survival {
            let s = format!("AMMO {}", self.inv[BULLET]);
            draw_text(w - text_w(&s, 2.0) - 14.0, h * 0.60 - 78.0, &s, 0.95, 0.90, 0.75, 2.0);
        }

        if self.survival && !self.dead {
            // hearts
            const HEART: [&str; 6] = [".XX.XX.", "XXXXXXX", "XXXXXXX", ".XXXXX.", "..XXX..", "...X..."];
            for i in 0..10 {
                let remain = self.health - i * 2;
                let (full, half) = (remain >= 2, remain == 1);
                for (r, row) in HEART.iter().enumerate() {
                    for (c, ch) in row.chars().enumerate() {
                        if ch != 'X' {
                            continue;
                        }
                        let col = if full {
                            (0.90, 0.15, 0.20)
                        } else if half && c < 3 {
                            (0.90, 0.15, 0.20)
                        } else {
                            (0.28, 0.10, 0.12)
                        };
                        unsafe { glColor3f(col.0, col.1, col.2) };
                        quad2d(10.0 + i as f32 * 24.0 + c as f32 * 3.0, 10.0 + r as f32 * 3.0, 3.0, 3.0);
                    }
                }
            }
            // hunger drumsticks
            const DRUM: [&str; 7] = [
                "..MMMM..",
                ".MMMMMM.",
                "MMMMMMMM",
                "MMMMMMWW",
                ".MMMM.W.",
                "..MM..WW",
                "...M..W.",
            ];
            for i in 0..10 {
                let remain = self.hunger - i * 2;
                let (full, half) = (remain >= 2, remain == 1);
                for (r, row) in DRUM.iter().enumerate() {
                    for (c, ch) in row.chars().enumerate() {
                        if ch == '.' {
                            continue;
                        }
                        let col = if ch == 'W' {
                            if full || half { (0.92, 0.90, 0.82) } else { (0.45, 0.43, 0.38) }
                        } else if full {
                            (0.80, 0.55, 0.30)
                        } else if half && c < 4 {
                            (0.80, 0.55, 0.30)
                        } else {
                            (0.32, 0.30, 0.26)
                        };
                        unsafe { glColor3f(col.0, col.1, col.2) };
                        quad2d(10.0 + i as f32 * 18.0 + c as f32 * 2.0, 34.0 + r as f32 * 2.0, 2.0, 2.0);
                    }
                }
            }
            // air bubbles when underwater
            if eye_block == WATER {
                let n = ((self.air / 1.2).ceil() as i32).clamp(0, 10);
                for i in 0..n {
                    self.draw_disc_icon(16.0 + i as f32 * 14.0, 62.0, 4.0, 8);
                }
            }
        }

        if !self.dead {
            self.draw_gun();
        }

        if self.panel_open && !self.dead {
            self.draw_craft_panel();
        }

        if self.dead {
            unsafe { glColor4f(0.25, 0.03, 0.03, 0.55) };
            quad2d(0.0, 0.0, w, h);
            let s = "YOU DIED";
            draw_text(cx - text_w(s, 6.0) * 0.5, h * 0.38, s, 1.0, 0.30, 0.25, 6.0);
            let s2 = "RESPAWNING AT SPAWN...";
            draw_text(cx - text_w(s2, 2.0) * 0.5, h * 0.38 + 52.0, s2, 0.95, 0.85, 0.80, 2.0);
        }

        unsafe {
            glEnable(GL_DEPTH_TEST);
            glEnable(GL_CULL_FACE);
            glEnable(GL_FOG);
        }
    }

    fn draw_craft_panel(&self) {
        let (w, h) = (WIN_W as f32, WIN_H as f32);
        let pw = 620.0f32;
        let ph = 488.0f32;
        let x0 = (w - pw) * 0.5;
        let y0 = (h - ph) * 0.5;
        unsafe { glColor4f(0.04, 0.04, 0.06, 0.55) };
        quad2d(0.0, 0.0, w, h);
        unsafe { glColor4f(0.09, 0.09, 0.12, 0.96) };
        quad2d(x0, y0, pw, ph);
        let (ar, ag, ab) = BRAND_ACCENT;
        unsafe {
            glColor3f(ar, ag, ab);
            glLineWidth(2.0);
            glBegin(GL_LINE_LOOP);
            glVertex2f(x0, y0);
            glVertex2f(x0 + pw, y0);
            glVertex2f(x0 + pw, y0 + ph);
            glVertex2f(x0, y0 + ph);
            glEnd();
            glLineWidth(1.0);
        }
        let title = "CRAFTING";
        draw_text(x0 + pw * 0.5 - text_w(title, 3.0) * 0.5, y0 + 14.0, title, 1.0, 1.0, 1.0, 3.0);
        for (i, (name, costs, (out_thing, out_n))) in RECIPES.iter().enumerate() {
            let ry = y0 + 58.0 + i as f32 * 56.0;
            let afford = self.can_afford(i);
            if afford {
                unsafe { glColor3f(ar * 0.7, ag * 0.7, ab * 0.7) };
                quad2d(x0 + 10.0, ry - 6.0, pw - 20.0, 48.0);
                unsafe { glColor4f(0.16, 0.16, 0.20, 1.0) };
                quad2d(x0 + 12.0, ry - 4.0, pw - 24.0, 44.0);
            } else {
                unsafe { glColor4f(0.13, 0.13, 0.16, 1.0) };
                quad2d(x0 + 12.0, ry - 4.0, pw - 24.0, 44.0);
            }
            let key = format!("[{}]", i + 1);
            draw_text(x0 + 20.0, ry + 12.0, &key, 0.85, 0.85, 0.85, 2.0);
            self.draw_disc_icon(x0 + 78.0, ry + 18.0, 15.0, *out_thing);
            let label = format!("{} X{}", name, out_n);
            let (r, g, b) = if afford { (0.95, 0.95, 0.95) } else { (0.45, 0.45, 0.48) };
            draw_text(x0 + 106.0, ry + 4.0, &label, r, g, b, 2.0);
            let mut cost_s = String::new();
            for (j, &(ct, cn)) in costs.iter().enumerate() {
                if j > 0 {
                    cost_s.push_str(" + ");
                }
                cost_s.push_str(&format!("{} {}", cn, THING_NAME[ct].to_uppercase()));
            }
            draw_text(x0 + 106.0, ry + 22.0, &cost_s, 0.62, 0.62, 0.66, 2.0);
        }
        let foot = "PRESS 1-7 TO CRAFT - E TO CLOSE";
        draw_text(x0 + pw * 0.5 - text_w(foot, 2.0) * 0.5, y0 + ph - 22.0, foot, 0.55, 0.55, 0.60, 2.0);
    }

    fn render(&mut self) {
        let l = normalize3(SUN_DIR);
        let th = (self.fov_cur * std::f32::consts::PI / 180.0 * 0.5).tan() * 0.1;
        let aspect = WIN_W as f32 / WIN_H as f32;
        unsafe {
            glViewport(0, 0, WIN_W, WIN_H);
            glEnable(GL_DEPTH_TEST);
            glEnable(GL_CULL_FACE);
            glCullFace(GL_BACK);
            glFrontFace(GL_CCW);
            glEnable(GL_BLEND);
            glBlendFunc(GL_SRC_ALPHA, GL_ONE_MINUS_SRC_ALPHA);
            let (sky_c, fog_c) = self.day_colors();
            if !self.vbo_ok {
                glEnable(GL_FOG);
                glFogf(GL_FOG_MODE, GL_LINEAR as f32);
                glFogf(GL_FOG_START, 5.0);
                glFogf(GL_FOG_END, 18.0);
                glFogfv(GL_FOG_COLOR, fog_c.as_ptr());
            }
            glClearColor(sky_c[0], sky_c[1], sky_c[2], 1.0);
            glClear(GL_COLOR_BUFFER_BIT | GL_DEPTH_BUFFER_BIT);
            glMatrixMode(GL_PROJECTION);
            glLoadIdentity();
            glFrustum(-(th * aspect) as f64, (th * aspect) as f64, -th as f64, th as f64, 0.1, 160.0);
            glMatrixMode(GL_MODELVIEW);
            glLoadIdentity();
            let sh_yaw = self.yaw + (self.time * 71.0).sin() * self.shake * 0.03;
            let sh_pitch = self.pitch + (self.time * 63.0).cos() * self.shake * 0.03;
            glRotatef(-sh_pitch * 180.0 / std::f32::consts::PI, 1.0, 0.0, 0.0);
            glRotatef(-sh_yaw * 180.0 / std::f32::consts::PI, 0.0, 1.0, 0.0);
            glTranslatef(-self.px, -(self.py + EYE_H), -self.pz);
        }
        let _ = l;
        self.draw_world();
        self.draw_highlight();
        self.draw_hud();
        unsafe {
            SwapBuffers(self.dc as HDC);
        }
    }

    fn update_title(&self) {
        let mode = if self.survival { "Survival" } else { "Creative" };
        let sel = THING_NAME[HOTBAR[self.selected]];
        let mut suffix = if self.vbo_ok {
            " - VBO".to_string()
        } else if self.vbo_ready && !self.vbo_dbg.is_empty() {
            format!(" - {}", self.vbo_dbg)
        } else {
            " - IMM".to_string()
        };
        if self.low_g {
            suffix += " - LOW-G";
        }
        if self.rainbow {
            suffix += " - RAINBOW";
        }
        let txt = format!("CircleCraft - {} - {} - {} fps{}", mode, sel, self.fps_shown, suffix);
        let wide: Vec<u16> = txt.encode_utf16().chain(std::iter::once(0)).collect();
        unsafe {
            SetWindowTextW(self.hwnd as HWND, wide.as_ptr());
        }
    }

    fn capture_mouse(&mut self, on: bool) {
        unsafe {
            if on && !self.captured {
                SetCapture(self.hwnd as HWND);
                self.captured = true;
                self.have_mouse = false;
                // Pointer lock: hide the cursor and snap it to the centre.
                let mut pt = POINT { x: WIN_W / 2, y: WIN_H / 2 };
                ClientToScreen(self.hwnd as HWND, &mut pt);
                self.snap_x = pt.x;
                self.snap_y = pt.y;
                self.snap_ok = SetCursorPos(self.snap_x, self.snap_y) != 0;
                if !self.cursor_hidden {
                    ShowCursor(0);
                    self.cursor_hidden = true;
                }
            } else if !on && self.captured {
                ReleaseCapture();
                self.captured = false;
                if self.cursor_hidden {
                    ShowCursor(1);
                    self.cursor_hidden = false;
                }
            }
        }
    }
}

static mut GAME: Option<Box<Game>> = None;

fn game() -> &'static mut Game {
    unsafe { (*core::ptr::addr_of_mut!(GAME)).as_mut().expect("game initialized") }
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn confirm_quit(hwnd: HWND) -> bool {
    let q = wide("Leave the circle world?");
    let t = wide("CircleCraft");
    unsafe { MessageBoxW(hwnd, q.as_ptr(), t.as_ptr(), MB_YESNO | MB_ICONQUESTION) == IDYES }
}

extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            WM_DESTROY => {
                game().running = false;
                PostQuitMessage(0);
                0
            }
            WM_PAINT => {
                let mut ps = PAINTSTRUCT { hdc: std::ptr::null_mut(), erase: 0, paint: RECT { left: 0, top: 0, right: 0, bottom: 0 }, restore: 0, inc_update: 0, reserved: [0; 32] };
                BeginPaint(hwnd, &mut ps);
                EndPaint(hwnd, &ps);
                0
            }
            WM_ERASEBKGND => 1,
            WM_KILLFOCUS => {
                {
                    let g = game();
                    g.keys = [false; 256];
                    g.mouse_l = false;
                    g.mouse_r = false;
                    g.capture_mouse(false);
                }
                0
            }
            WM_KEYDOWN => {
                if wp < 256 {
                    game().keys[wp] = true;
                }
                if lp & (1 << 30) == 0 {
                    // first press, not autorepeat
                    if wp == VK_ESCAPE {
                        let mut action = 0;
                        {
                            let g = game();
                            if g.panel_open {
                                g.panel_open = false;
                            } else if g.captured {
                                g.capture_mouse(false);
                            } else {
                                action = 1;
                            }
                        }
                        if action == 1 && confirm_quit(hwnd) {
                            game().running = false;
                            DestroyWindow(hwnd);
                        }
                    } else {
                        {
                            let g = game();
                            if g.panel_open {
                                if let b'1'..=b'7' = wp as u8 {
                                    let idx = (wp as u8 - b'1') as usize;
                                    g.craft(idx);
                                } else if wp == b'E' as usize {
                                    g.panel_open = false;
                                }
                            } else {
                            match wp {
                                x if x == b'E' as usize => {
                                    if !g.dead {
                                        g.panel_open = true;
                                    }
                                }
                                x if x == b'M' as usize => {
                                    g.survival = !g.survival;
                                    if g.survival && g.health <= 0 {
                                        g.health = 20;
                                        g.hunger = 20;
                                    }
                                    g.update_title();
                                }
                                x if x == b'F' as usize => {
                                    g.fly = !g.fly;
                                    g.vy = 0.0;
                                    g.update_title();
                                }
                                x if x == b'R' as usize => {
                                    g.seed = GetTickCount() | 1;
                                    g.edits.clear();
                                    g.items.clear();
                                    g.parts.clear();
                                    g.spawn = find_spawn(g.seed);
                                    g.respawn();
                                    g.update_title();
                                }
                                x if x == b'G' as usize => g.throw_grenade(),
                                x if x == b'C' as usize => {
                                    g.rainbow = !g.rainbow;
                                    g.update_title();
                                }
                                x if x == b'L' as usize => {
                                    g.low_g = !g.low_g;
                                    g.update_title();
                                }
                                x if x == b'N' as usize => {
                                    g.tod = (g.tod + 0.25) % 1.0;
                                }
                                x if x == b'T' as usize => {
                                    g.flash_on = !g.flash_on;
                                }
                                x if x == b'Q' as usize => g.eat_apple(),
                                x if (b'1' as usize..=b'9' as usize).contains(&x) => {
                                    g.selected = x - b'1' as usize;
                                    g.update_title();
                                }
                                _ => {}
                            }
                            }
                        }
                    }
                }
                0
            }
            WM_KEYUP => {
                if wp < 256 {
                    game().keys[wp] = false;
                }
                0
            }
            WM_MOUSEMOVE => {
                let x = (lp & 0xFFFF) as i16 as i32;
                let y = ((lp >> 16) & 0xFFFF) as i16 as i32;
                {
                    let g = game();
                    if g.captured {
                        if g.have_mouse {
                            let (dx, dy) = if g.snap_ok {
                                (x - WIN_W / 2, y - WIN_H / 2)
                            } else {
                                (x - g.mx, y - g.my)
                            };
                            g.yaw += dx as f32 * LOOK_SENS;
                            g.pitch = (g.pitch - dy as f32 * LOOK_SENS).clamp(-1.55, 1.55);
                        }
                        g.have_mouse = true;
                        if g.snap_ok && (x != WIN_W / 2 || y != WIN_H / 2) {
                            SetCursorPos(g.snap_x, g.snap_y);
                        }
                    }
                    g.mx = x;
                    g.my = y;
                }
                0
            }
            WM_LBUTTONDOWN => {
                {
                    let g = game();
                    if !g.captured {
                        g.capture_mouse(true);
                    } else {
                        g.mouse_l = true;
                    }
                }
                0
            }
            WM_LBUTTONUP => {
                game().mouse_l = false;
                0
            }
            WM_RBUTTONDOWN => {
                {
                    let g = game();
                    if !g.captured {
                        g.capture_mouse(true);
                    } else {
                        g.mouse_r = true;
                    }
                }
                0
            }
            WM_RBUTTONUP => {
                game().mouse_r = false;
                0
            }
            _ => DefWindowProcW(hwnd, msg, wp, lp),
        }
    }
}

fn init_gl(g: &mut Game, hwnd: HWND) -> bool {
    unsafe {
        let dc = GetDC(hwnd);
        if dc.is_null() {
            return false;
        }
        let mut pfd = PIXELFORMATDESCRIPTOR {
            size: std::mem::size_of::<PIXELFORMATDESCRIPTOR>() as u16,
            version: 1,
            flags: PFD_DRAW_TO_WINDOW | PFD_SUPPORT_OPENGL | PFD_DOUBLEBUFFER,
            pixel_type: PFD_TYPE_RGBA,
            color_bits: 32,
            reserved_alpha: 0,
            depth_bits: 24,
            reserved_stencil: 0,
            aux_buffers: 0,
            layer_type: 0,
            reserved: 0,
            layer_mask: 0,
            visible_mask: 0,
            damage_mask: 0,
        };
        let fmt = ChoosePixelFormat(dc, &pfd);
        if fmt == 0 || SetPixelFormat(dc, fmt, &pfd) == 0 {
            return false;
        }
        let rc = wglCreateContext(dc);
        if rc.is_null() {
            return false;
        }
        if wglMakeCurrent(dc, rc) == 0 {
            return false;
        }
        g.dc = dc as usize;
        g.rc = rc as usize;
        let _ = &mut pfd;
        true
    }
}

fn main() {
    unsafe { GAME = Some(Box::new(Game::new())); }
    let class_name = wide("LoOSCircleCraftWindow");
    let title = wide("CircleCraft");
    unsafe {
        let instance = GetModuleHandleW(std::ptr::null());
        let wc = WNDCLASSW {
            style: 0,
            wndproc: wndproc as usize,
            cb_cls_extra: 0,
            cb_wnd_extra: 0,
            instance,
            icon: std::ptr::null_mut(),
            cursor: LoadCursorW(std::ptr::null_mut(), IDC_ARROW as *const u16),
            background: CreateSolidBrush(BRAND_SURFACE),
            menu_name: std::ptr::null(),
            class_name: class_name.as_ptr(),
        };
        if RegisterClassW(&wc) == 0 {
            return;
        }
        let style = WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX;
        let mut rc = RECT { left: 0, top: 0, right: WIN_W, bottom: WIN_H };
        AdjustWindowRect(&mut rc, style, 0);
        let hwnd = CreateWindowExW(
            0,
            class_name.as_ptr(),
            title.as_ptr(),
            style,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            rc.right - rc.left,
            rc.bottom - rc.top,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            instance,
            std::ptr::null(),
        );
        if hwnd.is_null() {
            return;
        }
        game().hwnd = hwnd as usize;
        let ok = init_gl(game(), hwnd);
        if !ok {
            let t = wide("CircleCraft could not start OpenGL.");
            let c = wide("CircleCraft");
            MessageBoxW(std::ptr::null_mut(), t.as_ptr(), c.as_ptr(), 0x10);
            return;
        }
        ShowWindow(hwnd, 1);
        UpdateWindow(hwnd);
        SetFocus(hwnd);
        game().update_title();

        // Frame pacing via WM_TIMER + blocking GetMessage: blocks idle
        // between frames (the LoOS compositor presents on idle).
        SetTimer(hwnd, 1, 16, 0);
        {
            let g = game();
            g.update(0.0);
            g.render();
        }
        let mut last = GetTickCount();
        loop {
            let mut msg = MSG { hwnd: std::ptr::null_mut(), message: 0, wparam: 0, lparam: 0, time: 0, pt: POINT { x: 0, y: 0 }, lprivate: 0 };
            let r = GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0);
            if r <= 0 || msg.message == WM_QUIT {
                break;
            }
            if msg.message == WM_TIMER {
                let now = GetTickCount();
                let mut dt = (now.wrapping_sub(last)) as f32 / 1000.0;
                last = now;
                if dt > 0.1 {
                    dt = 0.1;
                }
                if dt < 0.0 {
                    dt = 0.0;
                }
                {
                    let g = game();
                    g.update(dt);
                    g.render();
                    g.fps_frames += 1;
                    g.fps_clock += dt;
                    if g.fps_clock >= 0.5 {
                        g.fps_shown = (g.fps_frames as f32 / g.fps_clock + 0.5) as i32;
                        g.fps_frames = 0;
                        g.fps_clock = 0.0;
                        g.update_title();
                    }
                }
                if !game().running {
                    break;
                }
            } else {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        wglMakeCurrent(std::ptr::null_mut(), std::ptr::null_mut());
        let (rcv, dcv) = (game().rc, game().dc);
        if rcv != 0 {
            wglDeleteContext(rcv as HGLRC);
        }
        if dcv != 0 {
            ReleaseDC(hwnd, dcv as HDC);
        }
    }
}
