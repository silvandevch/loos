/* ============================================================================
 *  CircleCraft — a circle-block sandbox for LoOS.
 *
 *  A Minecraft-style first-person world in which every block is a shaded
 *  CIRCLE: each cell is drawn as a camera-facing disc (a billboarded ball)
 *  with a per-vertex radial/directional gradient, so the terrain reads as a
 *  field of balls instead of cubes.
 *
 *  Rendering uses only the LoOS OpenGL 1.x subset — immediate mode,
 *  per-vertex colour (Gouraud), depth test, SwapBuffers — with no textures,
 *  lighting, extensions or display lists. The world is procedural, runs
 *  entirely in memory and never touches the file system, registry or
 *  network: local only, no telemetry.
 *
 *  Controls
 *    mouse        look (click once to capture), LMB mine, RMB place
 *    arrow keys   look (keyboard fallback)
 *    W A S D      move            space  jump / swim up / fly up
 *    shift        fly down        F      toggle fly
 *    1 .. 8       pick block      K / J  mine / place (keyboard fallback)
 *    R            new world       ESC    release mouse, then quit
 * ========================================================================== */

#define WIN32_LEAN_AND_MEAN
#include <windows.h>
#include <GL/gl.h>
#include <math.h>
#include <string.h>
#include <wchar.h>
#include "../../branding/brand.h"

#ifndef M_PI
#define M_PI 3.14159265358979323846
#endif

/* ---- tuning ---------------------------------------------------------------- */
#define WIN_W        1024
#define WIN_H        720
#define WX           96              /* world cells in x                         */
#define WY           48              /* world cells in y (height)                */
#define WZ           96              /* world cells in z                         */
#define WATER_LVL    13              /* flat water level                         */
#define VIEW_DIST    13.0f           /* ball render radius around the eye        */
#define BALL_R       0.50f           /* ball radius in cells (1.0 cell grid)     */
#define FILL_R       0.26f           /* small ball plugging the corner gaps      */
#define RING_SEG     14              /* segments per ball rim                    */
#define FILL_SEG     10              /* segments per gap-filler rim              */
#define ICON_SEG     12              /* segments per hotbar icon                 */
#define REACH        6.0f            /* mine / place reach                       */
#define EYE_H        1.62f           /* eye height above the feet                */
#define PLAYER_HW    0.30f           /* player half width                        */
#define PLAYER_H     1.80f           /* player height                            */
#define FOV_Y        70.0f           /* vertical field of view, degrees          */
#define MINE_TIME    0.35f           /* seconds to break one circle              */
#define PLACE_CD     0.18f           /* seconds between placed circles           */
#define GRAVITY      22.0f
#define JUMP_V       8.4f
#define WALK_SPEED   5.4f
#define FLY_SPEED    9.0f
#define LOOK_SENS    0.0034f
#define AMBIENT      0.34f
#define DIFFUSE      0.66f

/* ---- blocks ---------------------------------------------------------------- */
enum { AIR = 0, GRASS, DIRT, STONE, SAND, WOOD, LEAF, BRICK, SNOW, WATER, NBLOCK };
enum { HOTBAR_N = 8 };

static const float block_rgb[NBLOCK][3] = {
    { 0.00f, 0.00f, 0.00f },   /* AIR    */
    { 0.33f, 0.65f, 0.25f },   /* GRASS  */
    { 0.48f, 0.32f, 0.19f },   /* DIRT   */
    { 0.54f, 0.55f, 0.58f },   /* STONE  */
    { 0.87f, 0.80f, 0.56f },   /* SAND   */
    { 0.45f, 0.32f, 0.17f },   /* WOOD   */
    { 0.20f, 0.52f, 0.22f },   /* LEAF   */
    { 0.70f, 0.28f, 0.22f },   /* BRICK  */
    { 0.93f, 0.95f, 0.98f },   /* SNOW   */
    { 0.20f, 0.42f, 0.80f }    /* WATER  */
};

static const wchar_t *block_name[NBLOCK] = {
    L"Air", L"Grass", L"Dirt", L"Stone", L"Sand", L"Wood", L"Leaf",
    L"Brick", L"Snow", L"Water"
};

static const unsigned char hotbar[HOTBAR_N] = {
    GRASS, DIRT, STONE, SAND, WOOD, LEAF, BRICK, SNOW
};

/* ---- state ----------------------------------------------------------------- */
static unsigned char world[WX][WY][WZ];
static unsigned world_seed = 1337;

static HWND   g_hwnd;
static HDC    g_dc;
static HGLRC  g_rc;
static int    g_w = WIN_W, g_h = WIN_H;
static int    g_running = 1;
static int    g_keys[256];
static int    g_mouse_l, g_mouse_r;
static int    g_captured, g_have_mouse, g_mx, g_my;

static float  px, py, pz;            /* feet position                            */
static float  yaw, pitch;            /* camera                                   */
static float  vy;
static int    on_ground, fly;
static int    selected;              /* hotbar index                             */
static int    has_target;
static int    tx, ty, tz;            /* targeted circle cell                     */
static int    axc, ayc, azc;         /* placement cell (next to the target)      */
static float  mine_progress;
static int    mine_x = -1, mine_y = -1, mine_z = -1;
static float  place_cd;

static float  cam_right[3], cam_up[3], cam_fwd[3];
static float  ring_c[RING_SEG + 1], ring_s[RING_SEG + 1];
static float  fill_c[FILL_SEG + 1], fill_s[FILL_SEG + 1];

static int    fps_frames, fps_shown;
static unsigned char seen[WX + 1][WY + 1][WZ + 1];  /* filler-ball dedupe */

/* ---- world helpers --------------------------------------------------------- */

static unsigned hash3(int x, int y, int z, unsigned salt)
{
    unsigned h = world_seed ^ 0x9E3779B9u ^ salt;
    h ^= (unsigned)x * 0x85EBCA6Bu; h = (h << 13) | (h >> 19); h *= 0xC2B2AE35u;
    h ^= (unsigned)y * 0x27D4EB2Fu; h = (h << 13) | (h >> 19); h *= 0x165667B1u;
    h ^= (unsigned)z * 0x9E3779B1u; h = (h << 13) | (h >> 19);
    h ^= h >> 16; h *= 0x7FEB352Du; h ^= h >> 15;
    return h;
}

static float rnd01(int x, int z)
{
    return (hash3(x, 0, z, 0) & 0xFFFFFFu) / 16777215.0f;
}

static float smoothstep(float t)
{
    return t * t * (3.0f - 2.0f * t);
}

static float vnoise(float x, float z)
{
    int x0 = (int)floorf(x), z0 = (int)floorf(z);
    float fx = smoothstep(x - (float)x0);
    float fz = smoothstep(z - (float)z0);
    float a = rnd01(x0, z0);
    float b = rnd01(x0 + 1, z0);
    float c = rnd01(x0, z0 + 1);
    float d = rnd01(x0 + 1, z0 + 1);
    return a + (b - a) * fx + (c - a) * fz + (a - b - c + d) * fx * fz;
}

static float terrain_height(float x, float z)
{
    float n = 0.0f, amp = 1.0f, freq = 1.0f, total = 0.0f;
    int o;
    for (o = 0; o < 4; ++o) {
        n += vnoise(x * freq / 26.0f, z * freq / 26.0f) * amp;
        total += amp;
        amp *= 0.5f;
        freq *= 2.0f;
    }
    n /= total;
    return 8.0f + n * 26.0f;
}

static void put_tree(int x, int y, int z)
{
    int trunk = 4 + (int)(hash3(x, y, z, 0x51EDu) % 3u);
    int top = y + trunk;
    int i, j, k;
    if (top + 3 >= WY) return;
    for (i = y; i <= top; ++i)
        world[x][i][z] = WOOD;
    for (i = -2; i <= 2; ++i)
        for (j = -2; j <= 2; ++j)
            for (k = -2; k <= 2; ++k) {
                int cx = x + i, cy = top + 1 + j, cz = z + k;
                if (cx < 0 || cx >= WX || cz < 0 || cz >= WZ || cy < 0 || cy >= WY)
                    continue;
                if (i * i + j * j + k * k > 5) continue;
                if (world[cx][cy][cz] == AIR)
                    world[cx][cy][cz] = LEAF;
            }
}

static void generate_world(void)
{
    int x, z, y;
    memset(world, 0, sizeof world);
    for (x = 0; x < WX; ++x) {
        for (z = 0; z < WZ; ++z) {
            float hf = terrain_height((float)x, (float)z);
            int h = (int)hf;
            if (h < 4) h = 4;
            if (h > WY - 10) h = WY - 10;
            for (y = 0; y <= h; ++y) {
                if (y == 0)
                    world[x][y][z] = STONE;                 /* bedrock */
                else if (y == h)
                    world[x][y][z] = (h <= WATER_LVL + 1) ? SAND
                                     : (h >= 32 ? SNOW : GRASS);
                else if (y >= h - 3)
                    world[x][y][z] = DIRT;
                else
                    world[x][y][z] = STONE;
            }
            for (y = h + 1; y <= WATER_LVL; ++y)
                world[x][y][z] = WATER;
        }
    }
    /* trees on grass, above the water line, below the snow line */
    for (x = 3; x < WX - 3; ++x) {
        for (z = 3; z < WZ - 3; ++z) {
            int h = -1;
            for (y = WY - 1; y >= 0; --y)
                if (world[x][y][z] != AIR && world[x][y][z] != WATER) { h = y; break; }
            if (h <= WATER_LVL + 1 || h >= 30) continue;
            if (world[x][h][z] != GRASS) continue;
            if (hash3(x, 7, z, 0xA11Eu) % 101u < 3u)
                put_tree(x, h + 1, z);
        }
    }
}

static int in_bounds(int x, int y, int z)
{
    return x >= 0 && x < WX && y >= 0 && y < WY && z >= 0 && z < WZ;
}

/* solid for collision: world walls are solid, water is not */
static int solid_at(int x, int y, int z)
{
    if (x < 0 || x >= WX || z < 0 || z >= WZ) return 1;
    if (y < 0) return 1;
    if (y >= WY) return 0;
    return world[x][y][z] != AIR && world[x][y][z] != WATER;
}

/* a neighbour counts as open air for circle visibility */
static int air_at(int x, int y, int z)
{
    if (x < 0 || x >= WX || z < 0 || z >= WZ) return 1;
    if (y < 0) return 0;
    if (y >= WY) return 1;
    return world[x][y][z] == AIR;
}

static int exposed(int x, int y, int z)
{
    return air_at(x - 1, y, z) || air_at(x + 1, y, z)
        || air_at(x, y - 1, z) || air_at(x, y + 1, z)
        || air_at(x, y, z - 1) || air_at(x, y, z + 1);
}

/* spawn on dry land near the middle of the world, clear of trees */
static void spawn_player(void)
{
    static unsigned char treecol[WX][WZ];
    int x, z, y, bx = WX / 2, bz = WZ / 2, best = -1;

    /* mark columns that contain any part of a tree */
    memset(treecol, 0, sizeof treecol);
    for (x = 0; x < WX; ++x) {
        for (z = 0; z < WZ; ++z) {
            for (y = 0; y < WY; ++y) {
                unsigned char t = world[x][y][z];
                if (t == WOOD || t == LEAF) { treecol[x][z] = 1; break; }
            }
        }
    }

    for (x = 3; x < WX - 3; ++x) {
        for (z = 3; z < WZ - 3; ++z) {
            int top = -1, tree = 0, d, ox, oz;
            for (y = WY - 1; y >= 0; --y) {
                unsigned char t = world[x][y][z];
                if (t == AIR) continue;
                if (t == WOOD || t == LEAF) { tree = 1; break; }
                top = y;
                break;
            }
            if (tree || top <= WATER_LVL + 1) continue;   /* underwater or wooded */
            for (ox = -3; ox <= 3 && !tree; ++ox)          /* keep a clearing      */
                for (oz = -3; oz <= 3 && !tree; ++oz)
                    if (treecol[x + ox][z + oz]) tree = 1;
            if (tree) continue;
            d = (x - WX / 2) * (x - WX / 2) + (z - WZ / 2) * (z - WZ / 2);
            if (best < 0 || d < best) { best = d; bx = x; bz = z; }
        }
    }

    for (y = WY - 1; y >= 0; --y)
        if (world[bx][y][bz] != AIR) break;
    px = (float)bx + 0.5f;
    pz = (float)bz + 0.5f;
    py = (float)(y + 1);
    vy = 0.0f;
    on_ground = 0;
    yaw = 0.6f;
    pitch = -0.15f;
    mine_progress = 0.0f;
    place_cd = 0.0f;
}

/* ---- physics --------------------------------------------------------------- */

static int collides(float x, float y, float z)
{
    int x0 = (int)floorf(x - PLAYER_HW), x1 = (int)floorf(x + PLAYER_HW);
    int y0 = (int)floorf(y),             y1 = (int)floorf(y + PLAYER_H);
    int z0 = (int)floorf(z - PLAYER_HW), z1 = (int)floorf(z + PLAYER_HW);
    int i, j, k;
    for (i = x0; i <= x1; ++i)
        for (j = y0; j <= y1; ++j)
            for (k = z0; k <= z1; ++k)
                if (solid_at(i, j, k)) return 1;
    return 0;
}

static int cell_hits_player(int cx, int cy, int cz)
{
    return (float)cx < px + PLAYER_HW && (float)(cx + 1) > px - PLAYER_HW
        && (float)cy < py + PLAYER_H  && (float)(cy + 1) > py
        && (float)cz < pz + PLAYER_HW && (float)(cz + 1) > pz - PLAYER_HW;
}

/* DDA-ish march: returns 1 on a hit, fills the hit cell and the open cell in front */
static int raycast(float ox, float oy, float oz,
                   float dx, float dy, float dz,
                   int *hx, int *hy, int *hz, int *ix, int *iy, int *iz)
{
    float t;
    int lx = (int)floorf(ox), ly = (int)floorf(oy), lz = (int)floorf(oz);
    for (t = 0.0f; t <= REACH; t += 0.04f) {
        int cx = (int)floorf(ox + dx * t);
        int cy = (int)floorf(oy + dy * t);
        int cz = (int)floorf(oz + dz * t);
        if (cx == lx && cy == ly && cz == lz) continue;
        lx = cx; ly = cy; lz = cz;
        if (!in_bounds(cx, cy, cz)) return 0;
        if (world[cx][cy][cz] != AIR && world[cx][cy][cz] != WATER) {
            *hx = cx; *hy = cy; *hz = cz;
            *ix = (int)floorf(ox + dx * (t - 0.04f));
            *iy = (int)floorf(oy + dy * (t - 0.04f));
            *iz = (int)floorf(oz + dz * (t - 0.04f));
            return 1;
        }
    }
    return 0;
}

static void update(float dt)
{
    float fx, fz, rx, rz, mf, ms, wx, wz, wl;
    float speed, nx, nz, ny;
    int swimming;

    /* keyboard look */
    if (g_keys[VK_LEFT])  yaw += 2.0f * dt;
    if (g_keys[VK_RIGHT]) yaw -= 2.0f * dt;
    if (g_keys[VK_UP])    pitch += 1.5f * dt;
    if (g_keys[VK_DOWN])  pitch -= 1.5f * dt;
    if (pitch > 1.55f) pitch = 1.55f;
    if (pitch < -1.55f) pitch = -1.55f;

    /* walk / swim / fly */
    fx = -sinf(yaw);
    fz = -cosf(yaw);
    rx = cosf(yaw);
    rz = -sinf(yaw);
    mf = (g_keys['W'] ? 1.0f : 0.0f) - (g_keys['S'] ? 1.0f : 0.0f);
    ms = (g_keys['D'] ? 1.0f : 0.0f) - (g_keys['A'] ? 1.0f : 0.0f);
    wx = fx * mf + rx * ms;
    wz = fz * mf + rz * ms;
    wl = sqrtf(wx * wx + wz * wz);
    if (wl > 1.0f) { wx /= wl; wz /= wl; }

    {
        int fx0 = (int)floorf(px), fy0 = (int)floorf(py), fz0 = (int)floorf(pz);
        unsigned char ftype;
        if (fx0 < 0) fx0 = 0; else if (fx0 >= WX) fx0 = WX - 1;
        if (fy0 < 0) fy0 = 0; else if (fy0 >= WY) fy0 = WY - 1;
        if (fz0 < 0) fz0 = 0; else if (fz0 >= WZ) fz0 = WZ - 1;
        ftype = world[fx0][fy0][fz0];
        swimming = (ftype == WATER) && !fly;
    }

    speed = fly ? FLY_SPEED : WALK_SPEED;
    if (swimming) speed *= 0.6f;

    nx = px + wx * speed * dt;
    if (!collides(nx, py, pz)) px = nx;
    nz = pz + wz * speed * dt;
    if (!collides(px, py, nz)) pz = nz;

    if (fly) {
        vy = ((g_keys[VK_SPACE] ? 1.0f : 0.0f) - (g_keys[VK_SHIFT] ? 1.0f : 0.0f)) * 8.0f;
        ny = py + vy * dt;
        if (!collides(px, ny, pz)) py = ny; else vy = 0.0f;
        on_ground = 0;
    } else if (swimming) {
        vy -= 7.0f * dt;
        if (g_keys[VK_SPACE]) vy = 3.6f;
        if (vy < -3.5f) vy = -3.5f;
        ny = py + vy * dt;
        if (!collides(px, ny, pz)) { py = ny; on_ground = 0; }
        else { if (vy < 0.0f) on_ground = 1; vy = 0.0f; }
    } else {
        if (g_keys[VK_SPACE] && on_ground) { vy = JUMP_V; on_ground = 0; }
        vy -= GRAVITY * dt;
        if (vy < -30.0f) vy = -30.0f;
        ny = py + vy * dt;
        if (!collides(px, ny, pz)) { py = ny; on_ground = 0; }
        else { if (vy < 0.0f) on_ground = 1; vy = 0.0f; }
    }

    if (py < -6.0f) spawn_player();          /* fell out of the world */

    /* targeting, mining, placing */
    {
        float ex = px, ey = py + EYE_H, ez = pz;
        float dx = -sinf(yaw) * cosf(pitch);
        float dy = sinf(pitch);
        float dz = -cosf(yaw) * cosf(pitch);
        int hit = raycast(ex, ey, ez, dx, dy, dz, &tx, &ty, &tz, &axc, &ayc, &azc);
        int want_mine = g_mouse_l || g_keys['K'];
        int want_place = g_mouse_r || g_keys['J'];

        has_target = hit;

        if (want_mine && hit && ty > 0) {
            if (tx != mine_x || ty != mine_y || tz != mine_z) {
                mine_x = tx; mine_y = ty; mine_z = tz;
                mine_progress = 0.0f;
            }
            mine_progress += dt / MINE_TIME;
            if (mine_progress >= 1.0f) {
                world[tx][ty][tz] = AIR;
                mine_progress = 0.0f;
                mine_x = mine_y = mine_z = -1;
                has_target = 0;
            }
        } else {
            mine_progress = 0.0f;
            mine_x = mine_y = mine_z = -1;
        }

        place_cd -= dt;
        if (want_place && hit && place_cd <= 0.0f) {
            if (in_bounds(axc, ayc, azc)
                && (world[axc][ayc][azc] == AIR || world[axc][ayc][azc] == WATER)
                && !cell_hits_player(axc, ayc, azc)) {
                world[axc][ayc][azc] = hotbar[selected];
                place_cd = PLACE_CD;
            } else {
                place_cd = 0.05f;
            }
        }
        if (!want_place) place_cd = 0.0f;
    }
}

/* ---- rendering ------------------------------------------------------------- */

static void init_ring(void)
{
    int i;
    for (i = 0; i <= RING_SEG; ++i) {
        float a = (float)i * (float)(2.0 * M_PI / RING_SEG);
        ring_c[i] = cosf(a);
        ring_s[i] = sinf(a);
    }
    for (i = 0; i <= FILL_SEG; ++i) {
        float a = (float)i * (float)(2.0 * M_PI / FILL_SEG);
        fill_c[i] = cosf(a);
        fill_s[i] = sinf(a);
    }
}

static float shade_of(float nx, float ny, float nz, const float *L)
{
    float d = nx * L[0] + ny * L[1] + nz * L[2];
    if (d < 0.0f) d = 0.0f;
    return AMBIENT + DIFFUSE * d;
}

/* one camera-facing circle with a ball-like light gradient */
static void draw_ball(float cx, float cy, float cz, float r,
                      float br, float bg, float bb, const float *L,
                      int seg, const float *rc, const float *rs)
{
    int i;
    float c0 = shade_of(cam_fwd[0], cam_fwd[1], cam_fwd[2], L);
    glBegin(GL_TRIANGLE_FAN);
    glColor3f(br * c0, bg * c0, bb * c0);
    glVertex3f(cx, cy, cz);
    for (i = 0; i <= seg; ++i) {
        float ca = rc[i], sa = rs[i];
        float ox = cam_right[0] * ca + cam_up[0] * sa;
        float oy = cam_right[1] * ca + cam_up[1] * sa;
        float oz = cam_right[2] * ca + cam_up[2] * sa;
        float sh = shade_of(ox, oy, oz, L);
        glColor3f(br * sh, bg * sh, bb * sh);
        glVertex3f(cx + ox * r, cy + oy * r, cz + oz * r);
    }
    glEnd();
}

static void draw_world(const float *L)
{
    float ex = px, ey = py + EYE_H, ez = pz;
    float sy = sinf(yaw), cy = cosf(yaw);
    float sp = sinf(pitch), cp = cosf(pitch);
    float view2 = VIEW_DIST * VIEW_DIST;
    float br, bg, bb;
    int x, y, z, k;
    int x0, x1, y0, y1, z0, z1;

    cam_fwd[0] = -sy * cp; cam_fwd[1] = sp;  cam_fwd[2] = -cy * cp;
    cam_right[0] = cy;     cam_right[1] = 0.0f; cam_right[2] = -sy;
    cam_up[0] = sy * sp;   cam_up[1] = cp;    cam_up[2] = cy * sp;

    x0 = (int)floorf(ex - VIEW_DIST); x1 = (int)ceilf(ex + VIEW_DIST);
    y0 = (int)floorf(ey - VIEW_DIST); y1 = (int)ceilf(ey + VIEW_DIST);
    z0 = (int)floorf(ez - VIEW_DIST); z1 = (int)ceilf(ez + VIEW_DIST);
    if (x0 < 0) x0 = 0;
    if (x1 >= WX) x1 = WX - 1;
    if (y0 < 0) y0 = 0;
    if (y1 >= WY) y1 = WY - 1;
    if (z0 < 0) z0 = 0;
    if (z1 >= WZ) z1 = WZ - 1;
    memset(seen, 0, sizeof seen);

    for (x = x0; x <= x1; ++x) {
        for (y = y0; y <= y1; ++y) {
            for (z = z0; z <= z1; ++z) {
                unsigned char t = world[x][y][z];
                float dx, dy, dz, d2, jitter;
                const float *rgb;
                if (t == AIR) continue;
                if (!exposed(x, y, z)) continue;
                dx = (float)x + 0.5f - ex;
                dy = (float)y + 0.5f - ey;
                dz = (float)z + 0.5f - ez;
                d2 = dx * dx + dy * dy + dz * dz;
                if (d2 > view2) continue;
                if (dx * cam_fwd[0] + dy * cam_fwd[1] + dz * cam_fwd[2] < -1.0f)
                    continue;                          /* behind the camera */
                rgb = block_rgb[t];
                jitter = 0.90f + 0.18f * ((hash3(x, y, z, 0x77u) >> 11) & 0xFFu) / 255.0f;
                br = rgb[0] * jitter;
                bg = rgb[1] * jitter;
                bb = rgb[2] * jitter;
                draw_ball((float)x + 0.5f, (float)y + 0.5f, (float)z + 0.5f,
                          BALL_R, br, bg, bb, L, RING_SEG, ring_c, ring_s);

                /* plug void at corners buried inside packed blocks: only when
                   4..7 of the 8 cells around the corner are solid, so flat-ground
                   holes get sealed but canopy edges against open sky do not */
                for (k = 0; k < 8; ++k) {
                    int fx = x + (k & 1), fy = y + ((k >> 1) & 1), fz = z + ((k >> 2) & 1);
                    int gx, gy, gz, n = 0;
                    if (fx > WX || fy > WY || fz > WZ) continue;
                    if (seen[fx][fy][fz]) continue;
                    seen[fx][fy][fz] = 1;
                    for (gx = 0; gx < 2; ++gx)
                        for (gy = 0; gy < 2; ++gy)
                            for (gz = 0; gz < 2; ++gz) {
                                int ax = fx - 1 + gx, ay = fy - 1 + gy, az = fz - 1 + gz;
                                if (ax < 0 || ax >= WX || ay < 0 || ay >= WY ||
                                    az < 0 || az >= WZ)
                                    continue;          /* world edge: treat as solid */
                                if (world[ax][ay][az] != AIR)
                                    ++n;
                            }
                    if (n < 4 || n > 7) continue;
                    draw_ball((float)fx, (float)fy, (float)fz,
                              FILL_R, br * 1.05f, bg * 1.05f, bb * 1.05f, L,
                              FILL_SEG, fill_c, fill_s);
                }
            }
        }
    }
}

static void draw_highlight(void)
{
    int i;
    float r, pr, pg, pb;
    if (!has_target) return;
    pr = pg = pb = 1.0f;
    r = 0.55f;
    if (mine_progress > 0.0f) {
        pr = 1.0f - 0.64f * mine_progress;
        pg = 1.0f - 0.19f * mine_progress;
        pb = 1.0f;
        r = 0.55f - 0.07f * mine_progress;
    }
    glLineWidth(2.0f);
    glColor3f(pr, pg, pb);
    glBegin(GL_LINE_LOOP);
    for (i = 0; i < RING_SEG; ++i) {
        float ca = ring_c[i], sa = ring_s[i];
        float ox = cam_right[0] * ca + cam_up[0] * sa;
        float oy = cam_right[1] * ca + cam_up[1] * sa;
        float oz = cam_right[2] * ca + cam_up[2] * sa;
        glVertex3f((float)tx + 0.5f + ox * r,
                   (float)ty + 0.5f + oy * r,
                   (float)tz + 0.5f + oz * r);
    }
    glEnd();
    glLineWidth(1.0f);
}

static void quad(float x, float y, float w, float h)
{
    glBegin(GL_QUADS);
    glVertex2f(x, y);
    glVertex2f(x + w, y);
    glVertex2f(x + w, y + h);
    glVertex2f(x, y + h);
    glEnd();
}

static void draw_icon(float cx, float cy, float r, int type)
{
    const float *rgb = block_rgb[type];
    int i;
    glBegin(GL_TRIANGLE_FAN);
    glColor3f(fminf(rgb[0] * 1.35f, 1.0f), fminf(rgb[1] * 1.35f, 1.0f), fminf(rgb[2] * 1.35f, 1.0f));
    glVertex2f(cx, cy);
    glColor3f(rgb[0] * 0.62f, rgb[1] * 0.62f, rgb[2] * 0.62f);
    for (i = 0; i <= ICON_SEG; ++i) {
        float a = (float)i * (float)(2.0 * M_PI / ICON_SEG);
        glVertex2f(cx + cosf(a) * r, cy + sinf(a) * r);
    }
    glEnd();
}

static void draw_hud(void)
{
    const float accent_r = LOOS_BRAND_ACCENT_R / 255.0f;
    const float accent_g = LOOS_BRAND_ACCENT_G / 255.0f;
    const float accent_b = LOOS_BRAND_ACCENT_B / 255.0f;
    float cx = (float)g_w * 0.5f, cy = (float)g_h * 0.5f;
    float slot = 44.0f, gap = 6.0f;
    float total = HOTBAR_N * slot + (HOTBAR_N - 1) * gap;
    float x0 = ((float)g_w - total) * 0.5f;
    float y0 = (float)g_h - slot - 14.0f;
    int i;

    glDisable(GL_DEPTH_TEST);
    glMatrixMode(GL_PROJECTION);
    glLoadIdentity();
    glOrtho(0.0, (double)g_w, (double)g_h, 0.0, -1.0, 1.0);
    glMatrixMode(GL_MODELVIEW);
    glLoadIdentity();

    /* crosshair: dark halo then white */
    glLineWidth(3.0f);
    glColor3f(0.0f, 0.0f, 0.0f);
    glBegin(GL_LINES);
    glVertex2f(cx - 9.0f, cy); glVertex2f(cx + 9.0f, cy);
    glVertex2f(cx, cy - 9.0f); glVertex2f(cx, cy + 9.0f);
    glEnd();
    glLineWidth(1.0f);
    glColor3f(1.0f, 1.0f, 1.0f);
    glBegin(GL_LINES);
    glVertex2f(cx - 8.0f, cy); glVertex2f(cx + 8.0f, cy);
    glVertex2f(cx, cy - 8.0f); glVertex2f(cx, cy + 8.0f);
    glEnd();

    /* hotbar */
    glColor3f(0.07f, 0.08f, 0.10f);
    quad(x0 - 8.0f, y0 - 8.0f, total + 16.0f, slot + 16.0f);
    for (i = 0; i < HOTBAR_N; ++i) {
        float sx = x0 + i * (slot + gap);
        float icx = sx + slot * 0.5f, icy = y0 + slot * 0.5f;
        glColor3f(0.16f, 0.17f, 0.20f);
        quad(sx, y0, slot, slot);
        draw_icon(icx, icy, 14.0f, hotbar[i]);
        if (i == selected) {
            glColor3f(accent_r, accent_g, accent_b);
            glLineWidth(2.0f);
            glBegin(GL_LINE_LOOP);
            glVertex2f(sx - 1.0f, y0 - 1.0f);
            glVertex2f(sx + slot + 1.0f, y0 - 1.0f);
            glVertex2f(sx + slot + 1.0f, y0 + slot + 1.0f);
            glVertex2f(sx - 1.0f, y0 + slot + 1.0f);
            glEnd();
            glLineWidth(1.0f);
        }
    }

    glEnable(GL_DEPTH_TEST);
}

static void render(void)
{
    static const float L[3] = { 0.40f, 0.78f, 0.48f };
    /* half-height of the frustum at the near plane: tan(fov/2) * near */
    const float near_plane = 0.1f;
    float th = tanf(FOV_Y * (float)(M_PI / 180.0) * 0.5f) * near_plane;
    float aspect = (float)g_w / (float)g_h;

    glViewport(0, 0, g_w, g_h);
    glEnable(GL_DEPTH_TEST);
    glClearColor(0.47f, 0.66f, 0.90f, 1.0f);
    glClear(GL_COLOR_BUFFER_BIT | GL_DEPTH_BUFFER_BIT);

    glMatrixMode(GL_PROJECTION);
    glLoadIdentity();
    glFrustum(-th * aspect, th * aspect, -th, th, near_plane, 140.0f);
    glMatrixMode(GL_MODELVIEW);
    glLoadIdentity();
    glRotatef(-pitch * (float)(180.0 / M_PI), 1.0f, 0.0f, 0.0f);
    glRotatef(-yaw * (float)(180.0 / M_PI), 0.0f, 1.0f, 0.0f);
    glTranslatef(-px, -(py + EYE_H), -pz);

    draw_world(L);
    draw_highlight();
    draw_hud();

    SwapBuffers(g_dc);
}

/* ---- window ---------------------------------------------------------------- */

static void update_title(void)
{
    wchar_t buf[160];
    swprintf(buf, sizeof buf / sizeof buf[0],
             L"CircleCraft - %ls - %ls - %d fps",
             block_name[hotbar[selected]], fly ? L"Fly" : L"Walk", fps_shown);
    SetWindowTextW(g_hwnd, buf);
}

static int confirm_quit(void)
{
    return MessageBoxW(g_hwnd, L"Leave the circle world?", L"CircleCraft",
                       MB_YESNO | MB_ICONQUESTION) == IDYES;
}

static void capture_mouse(int on)
{
    if (on && !g_captured) {
        SetCapture(g_hwnd);
        g_captured = 1;
    } else if (!on && g_captured) {
        ReleaseCapture();
        g_captured = 0;
    }
}

static LRESULT CALLBACK wndproc(HWND w, UINT msg, WPARAM wp, LPARAM lp)
{
    switch (msg) {
    case WM_DESTROY:
        g_running = 0;
        PostQuitMessage(0);
        return 0;

    case WM_PAINT: {
        PAINTSTRUCT ps;
        BeginPaint(w, &ps);
        EndPaint(w, &ps);
        return 0;
    }

    case WM_ERASEBKGND:
        return 1;                       /* the GL swap chain owns the pixels */

    case WM_KILLFOCUS:
        memset(g_keys, 0, sizeof g_keys);
        g_mouse_l = g_mouse_r = 0;
        capture_mouse(0);
        return 0;

    case WM_KEYDOWN:
        if (wp < 256) g_keys[wp] = 1;
        if ((lp & (1 << 30)) == 0) {    /* first press, not autorepeat */
            if (wp == VK_ESCAPE) {
                if (g_captured) {
                    capture_mouse(0);
                } else if (confirm_quit()) {
                    g_running = 0;
                    DestroyWindow(w);
                }
            } else if (wp == 'F') {
                fly = !fly;
                vy = 0.0f;
                update_title();
            } else if (wp == 'R') {
                world_seed = (unsigned)GetTickCount() | 1u;
                generate_world();
                spawn_player();
                mine_progress = 0.0f;
            } else if (wp >= '1' && wp <= '8') {
                selected = (int)(wp - '1');
                update_title();
            }
        }
        return 0;

    case WM_KEYUP:
        if (wp < 256) g_keys[wp] = 0;
        return 0;

    case WM_MOUSEMOVE: {
        int x = (short)LOWORD(lp), y = (short)HIWORD(lp);
        if (g_captured && g_have_mouse) {
            yaw += (float)(x - g_mx) * LOOK_SENS;
            pitch -= (float)(y - g_my) * LOOK_SENS;
            if (pitch > 1.55f) pitch = 1.55f;
            if (pitch < -1.55f) pitch = -1.55f;
        }
        g_mx = x; g_my = y; g_have_mouse = 1;
        return 0;
    }

    case WM_LBUTTONDOWN:
        capture_mouse(1);
        g_mouse_l = 1;
        return 0;
    case WM_LBUTTONUP:
        g_mouse_l = 0;
        return 0;
    case WM_RBUTTONDOWN:
        capture_mouse(1);
        g_mouse_r = 1;
        return 0;
    case WM_RBUTTONUP:
        g_mouse_r = 0;
        return 0;

    case WM_CLOSE:
        if (confirm_quit()) {
            g_running = 0;
            DestroyWindow(w);
        }
        return 0;
    }
    return DefWindowProcW(w, msg, wp, lp);
}

static int init_gl(HWND w)
{
    PIXELFORMATDESCRIPTOR pfd;

    g_dc = GetDC(w);
    if (!g_dc) return 0;
    memset(&pfd, 0, sizeof pfd);
    pfd.nSize = sizeof pfd;
    pfd.nVersion = 1;
    pfd.dwFlags = PFD_DRAW_TO_WINDOW | PFD_SUPPORT_OPENGL | PFD_DOUBLEBUFFER;
    pfd.iPixelType = PFD_TYPE_RGBA;
    pfd.cColorBits = 32;
    pfd.cDepthBits = 24;
    if (!SetPixelFormat(g_dc, ChoosePixelFormat(g_dc, &pfd), &pfd)) return 0;
    g_rc = wglCreateContext(g_dc);
    if (!g_rc) return 0;
    if (!wglMakeCurrent(g_dc, g_rc)) return 0;
    return 1;
}

int WINAPI wWinMain(HINSTANCE instance, HINSTANCE previous, PWSTR command_line,
                    int show)
{
    WNDCLASSW wc;
    RECT rc;
    DWORD style;
    MSG msg;
    DWORD last, now;
    float fps_clock = 0.0f;
    (void)previous;
    (void)command_line;

    memset(&wc, 0, sizeof wc);
    wc.lpfnWndProc = wndproc;
    wc.hInstance = instance;
    wc.hCursor = LoadCursorW(NULL, MAKEINTRESOURCEW(IDC_ARROW));
    wc.hbrBackground = CreateSolidBrush(RGB(LOOS_BRAND_SURFACE_R,
                                            LOOS_BRAND_SURFACE_G,
                                            LOOS_BRAND_SURFACE_B));
    wc.lpszClassName = L"LoOSCircleCraftWindow";
    if (!RegisterClassW(&wc)) return 1;

    style = WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX;
    rc.left = 0; rc.top = 0; rc.right = WIN_W; rc.bottom = WIN_H;
    AdjustWindowRect(&rc, style, FALSE);

    g_hwnd = CreateWindowExW(0, wc.lpszClassName, L"CircleCraft",
                             style, CW_USEDEFAULT, CW_USEDEFAULT,
                             rc.right - rc.left, rc.bottom - rc.top,
                             NULL, NULL, instance, NULL);
    if (!g_hwnd) return 1;

    if (!init_gl(g_hwnd)) {
        MessageBoxW(NULL, L"CircleCraft could not start OpenGL.", L"CircleCraft",
                   MB_OK | MB_ICONERROR);
        return 1;
    }

    ShowWindow(g_hwnd, show);
    UpdateWindow(g_hwnd);
    SetFocus(g_hwnd);

    init_ring();
    generate_world();
    spawn_player();
    update_title();

    last = GetTickCount();
    while (g_running) {
        while (PeekMessageW(&msg, NULL, 0, 0, PM_REMOVE)) {
            if (msg.message == WM_QUIT) { g_running = 0; break; }
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        if (!g_running) break;

        now = GetTickCount();
        {
            float dt = (float)(now - last) / 1000.0f;
            last = now;
            if (dt > 0.1f) dt = 0.1f;
            if (dt < 0.0f) dt = 0.0f;
            update(dt);
            render();

            fps_frames++;
            fps_clock += dt;
            if (fps_clock >= 0.5f) {
                fps_shown = (int)((float)fps_frames / fps_clock + 0.5f);
                fps_frames = 0;
                fps_clock = 0.0f;
                update_title();
            }
        }

        Sleep(10);
    }

    wglMakeCurrent(NULL, NULL);
    if (g_rc) wglDeleteContext(g_rc);
    if (g_dc) ReleaseDC(g_hwnd, g_dc);
    return 0;
}
