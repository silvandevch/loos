/* What a game does, measured: thousands of draw calls a frame, each with its own constants, a texture written by the
 * processor every frame, four worker threads that are handed work with events, sound, and Present.
 *   gamebench.exe d3d11|d3d9 [seconds per phase] [draws] [width height]     width 0: the whole screen, without a border
 * Phases: vsync (Present waits for the screen), free (it does not). Prints one line for each:
 *   bench <api> <phase> fps <n> ms p50 <n> p95 <n> p99 <n> max <n> late <frames over 1.5 screen periods>
 * Build: x86_64-w64-mingw32-gcc -O2 -mwindows -o gamebench.exe gamebench.c -ld3d11 -ld3d9 -ld3dcompiler_47 -ldxguid -lwinmm */
#define COBJMACROS
#define INITGUID
#include <windows.h>
#include <d3d11.h>
#include <d3d9.h>
#include <d3dcompiler.h>
#include <mmsystem.h>
#include <math.h>
#include <stdio.h>
#include <stdlib.h>

static int W = 1280, H = 720, draws = 2000, quit;
static double freq;
static double now(void) { LARGE_INTEGER t; QueryPerformanceCounter(&t); return t.QuadPart * 1000.0 / freq; }
static void say(const char *f, ...) {
    char b[512]; va_list v; va_start(v, f); int n = vsnprintf(b, sizeof b, f, v); va_end(v);
    DWORD d; WriteFile(GetStdHandle(STD_OUTPUT_HANDLE), b, n, &d, 0);
}
#define CHECK(x) do { HRESULT r_ = (x); if (FAILED(r_)) { say("bench failed: %s = %08lx\n", #x, r_); exit(1); } } while (0)

static LRESULT CALLBACK proc(HWND h, UINT m, WPARAM w, LPARAM l) {
    if (m == WM_DESTROY) quit = 1;
    if (m == WM_KEYDOWN) say("bench key %u\n", (unsigned)w);
    return DefWindowProcA(h, m, w, l);
}

/* ---- workers: a job system in small */
enum { WORKERS = 4, ITEMS = 4096 };
static HANDLE go[WORKERS], done[WORKERS];
static float pos[ITEMS][4], phase_t;
static DWORD WINAPI __attribute__((noreturn)) worker(void *a) {
    int k = (int)(INT_PTR)a;
    for (;;) {
        WaitForSingleObject(go[k], INFINITE);
        for (int i = k * ITEMS / WORKERS; i < (k + 1) * ITEMS / WORKERS; i++) {
            float x = i * 0.37f + phase_t;
            pos[i][0] = sinf(x) * 0.95f; pos[i][1] = cosf(x * 1.3f) * 0.95f; pos[i][2] = 0.5f + 0.4f * sinf(x * 0.7f); pos[i][3] = 0.02f;
        }
        SetEvent(done[k]);
    }
}
static void simulate(void) {
    phase_t += 0.01f;
    for (int i = 0; i < WORKERS; i++) SetEvent(go[i]);
    WaitForMultipleObjects(WORKERS, done, TRUE, INFINITE);
}

/* ---- sound: a 440 Hz tone in 10 ms pieces; counts how often the card had played everything before we came */
enum { RATE = 48000, PIECE = 480, PIECES = 6 };
static volatile LONG pieces, dry; static volatile int sound_on = 1;
static DWORD WINAPI sound(void *a) {
    (void)a; static short data[PIECES][PIECE * 2]; WAVEHDR h[PIECES] = {0}; HWAVEOUT o; unsigned t = 0;
    WAVEFORMATEX f = { WAVE_FORMAT_PCM, 2, RATE, RATE * 4, 4, 16, 0 };
    HANDLE ev = CreateEventA(0, 0, 0, 0);
    MMRESULT r = waveOutOpen(&o, WAVE_MAPPER, &f, (DWORD_PTR)ev, 0, CALLBACK_EVENT);
    if (r) { say("bench sound: none (%u, %u devices)\n", r, waveOutGetNumDevs()); return 0; }
    for (int i = 0; i < PIECES; i++) { h[i].lpData = (char *)data[i]; h[i].dwBufferLength = sizeof data[i]; waveOutPrepareHeader(o, &h[i], sizeof h[i]); h[i].dwFlags |= WHDR_DONE; }
    double began = now();
    while (sound_on) {
        int free_ = 0;
        for (int i = 0; i < PIECES; i++) free_ += !!(h[i].dwFlags & WHDR_DONE);
        if (free_ == PIECES && pieces) InterlockedIncrement(&dry);
        for (int i = 0; i < PIECES; i++) if (h[i].dwFlags & WHDR_DONE) {
            for (int k = 0; k < PIECE; k++, t++) data[i][2 * k] = data[i][2 * k + 1] = (short)(8000 * sin(t * 2 * 3.14159265358979 * 440 / RATE));
            waveOutWrite(o, &h[i], sizeof h[i]); InterlockedIncrement(&pieces);
        }
        WaitForSingleObject(ev, 100);
    }
    MMTIME p = { TIME_SAMPLES }; waveOutGetPosition(o, &p, sizeof p);
    say("bench sound: played %.2f s in %.2f s, ran dry %ld times\n", p.u.sample / (double)RATE, (now() - began) / 1000, dry);
    waveOutReset(o);
    return 0;
}

static const char vs_src[] =
    "cbuffer C : register(b0) { float4 at; float4 tint; };\n"
    "struct O { float4 p : SV_Position; float2 uv : TEXCOORD0; float4 c : COLOR0; };\n"
    "O main(float3 v : POSITION, float2 uv : TEXCOORD0) { O o; o.p = float4(v.xy * at.w * 4 + at.xy, at.z, 1); o.uv = uv; o.c = tint; return o; }\n";
static const char ps_src[] =
    "Texture2D t : register(t0); SamplerState s : register(s0);\n"
    "float4 main(float4 p : SV_Position, float2 uv : TEXCOORD0, float4 c : COLOR0) : SV_Target { return t.Sample(s, uv) * c; }\n";
static const char vs9_src[] =
    "float4 at : register(c0); float4 tint : register(c1);\n"
    "struct O { float4 p : POSITION; float2 uv : TEXCOORD0; float4 c : COLOR0; };\n"
    "O main(float3 v : POSITION, float2 uv : TEXCOORD0) { O o; o.p = float4(v.xy * at.w * 4 + at.xy, at.z, 1); o.uv = uv; o.c = tint; return o; }\n";
static const char ps9_src[] = "sampler2D t : register(s0); float4 main(float2 uv : TEXCOORD0, float4 c : COLOR0) : COLOR { return tex2D(t, uv) * c; }\n";
static const float quad[] = { -1, -1, 0, 0, 1, -1, 1, 0, 0, 0, 1, -1, 0, 1, 1, 1, 1, 0, 1, 0 };

static ID3DBlob *compile(const char *src, size_t n, const char *target) {
    ID3DBlob *b = 0, *e = 0; HRESULT r = D3DCompile(src, n, 0, 0, 0, "main", target, 0, 0, &b, &e);
    if (FAILED(r)) { say("bench failed: %s: %s\n", target, e ? (char *)ID3D10Blob_GetBufferPointer(e) : "?"); exit(1); }
    return b;
}
static void paint(BYTE *p, int pitch, int f) {
    for (int y = 0; y < 256; y++) for (int x = 0; x < 256; x++) ((DWORD *)(p + y * pitch))[x] = 0xff000000 | (DWORD)((x ^ y) + f) * 0x010305;
}

/* ---- Direct3D 11 */
static ID3D11Device *d11; static ID3D11DeviceContext *c11; static IDXGISwapChain *sc;
static ID3D11RenderTargetView *rtv; static ID3D11DepthStencilView *dsv; static ID3D11Buffer *cb; static ID3D11Texture2D *tex;
static void init11(HWND w) {
    DXGI_SWAP_CHAIN_DESC d = { { W, H, { 60, 1 }, DXGI_FORMAT_R8G8B8A8_UNORM }, { 1, 0 }, DXGI_USAGE_RENDER_TARGET_OUTPUT, 2, w, TRUE, DXGI_SWAP_EFFECT_FLIP_DISCARD };
    CHECK(D3D11CreateDeviceAndSwapChain(0, D3D_DRIVER_TYPE_HARDWARE, 0, 0, 0, 0, D3D11_SDK_VERSION, &d, &sc, &d11, 0, &c11));
    ID3D11Texture2D *back, *z; CHECK(IDXGISwapChain_GetBuffer(sc, 0, &IID_ID3D11Texture2D, (void **)&back));
    CHECK(ID3D11Device_CreateRenderTargetView(d11, (ID3D11Resource *)back, 0, &rtv));
    D3D11_TEXTURE2D_DESC zd = { W, H, 1, 1, DXGI_FORMAT_D24_UNORM_S8_UINT, { 1, 0 }, D3D11_USAGE_DEFAULT, D3D11_BIND_DEPTH_STENCIL };
    CHECK(ID3D11Device_CreateTexture2D(d11, &zd, 0, &z)); CHECK(ID3D11Device_CreateDepthStencilView(d11, (ID3D11Resource *)z, 0, &dsv));
    ID3DBlob *v = compile(vs_src, sizeof vs_src - 1, "vs_4_0"), *p = compile(ps_src, sizeof ps_src - 1, "ps_4_0");
    ID3D11VertexShader *vs; ID3D11PixelShader *ps; ID3D11InputLayout *il; ID3D11Buffer *vb; ID3D11SamplerState *ss; ID3D11ShaderResourceView *srv;
    CHECK(ID3D11Device_CreateVertexShader(d11, ID3D10Blob_GetBufferPointer(v), ID3D10Blob_GetBufferSize(v), 0, &vs));
    CHECK(ID3D11Device_CreatePixelShader(d11, ID3D10Blob_GetBufferPointer(p), ID3D10Blob_GetBufferSize(p), 0, &ps));
    D3D11_INPUT_ELEMENT_DESC ie[] = { { "POSITION", 0, DXGI_FORMAT_R32G32B32_FLOAT, 0, 0 }, { "TEXCOORD", 0, DXGI_FORMAT_R32G32_FLOAT, 0, 12 } };
    CHECK(ID3D11Device_CreateInputLayout(d11, ie, 2, ID3D10Blob_GetBufferPointer(v), ID3D10Blob_GetBufferSize(v), &il));
    D3D11_BUFFER_DESC bd = { sizeof quad, D3D11_USAGE_IMMUTABLE, D3D11_BIND_VERTEX_BUFFER }; D3D11_SUBRESOURCE_DATA sd = { quad };
    CHECK(ID3D11Device_CreateBuffer(d11, &bd, &sd, &vb));
    D3D11_BUFFER_DESC cd = { 32, D3D11_USAGE_DYNAMIC, D3D11_BIND_CONSTANT_BUFFER, D3D11_CPU_ACCESS_WRITE };
    CHECK(ID3D11Device_CreateBuffer(d11, &cd, 0, &cb));
    D3D11_TEXTURE2D_DESC td = { 256, 256, 1, 1, DXGI_FORMAT_R8G8B8A8_UNORM, { 1, 0 }, D3D11_USAGE_DYNAMIC, D3D11_BIND_SHADER_RESOURCE, D3D11_CPU_ACCESS_WRITE };
    CHECK(ID3D11Device_CreateTexture2D(d11, &td, 0, &tex)); CHECK(ID3D11Device_CreateShaderResourceView(d11, (ID3D11Resource *)tex, 0, &srv));
    D3D11_SAMPLER_DESC sa = { D3D11_FILTER_MIN_MAG_MIP_LINEAR, 1, 1, 1, 0, 1, D3D11_COMPARISON_NEVER }; CHECK(ID3D11Device_CreateSamplerState(d11, &sa, &ss));
    UINT st = 20, of = 0; D3D11_VIEWPORT vp = { 0, 0, W, H, 0, 1 };
    ID3D11DeviceContext_IASetInputLayout(c11, il); ID3D11DeviceContext_IASetVertexBuffers(c11, 0, 1, &vb, &st, &of);
    ID3D11DeviceContext_IASetPrimitiveTopology(c11, D3D11_PRIMITIVE_TOPOLOGY_TRIANGLESTRIP);
    ID3D11DeviceContext_VSSetShader(c11, vs, 0, 0); ID3D11DeviceContext_PSSetShader(c11, ps, 0, 0); ID3D11DeviceContext_VSSetConstantBuffers(c11, 0, 1, &cb);
    ID3D11DeviceContext_PSSetShaderResources(c11, 0, 1, &srv); ID3D11DeviceContext_PSSetSamplers(c11, 0, 1, &ss); ID3D11DeviceContext_RSSetViewports(c11, 1, &vp);
}
static void frame11(int f, int vsync) {
    D3D11_MAPPED_SUBRESOURCE m; float bg[4] = { 0.05f, 0.1f, 0.2f, 1 };
    ID3D11DeviceContext_OMSetRenderTargets(c11, 1, &rtv, dsv);
    ID3D11DeviceContext_ClearRenderTargetView(c11, rtv, bg); ID3D11DeviceContext_ClearDepthStencilView(c11, dsv, D3D11_CLEAR_DEPTH, 1, 0);
    CHECK(ID3D11DeviceContext_Map(c11, (ID3D11Resource *)tex, 0, D3D11_MAP_WRITE_DISCARD, 0, &m)); paint(m.pData, m.RowPitch, f);
    ID3D11DeviceContext_Unmap(c11, (ID3D11Resource *)tex, 0);
    for (int i = 0; i < draws; i++) {
        CHECK(ID3D11DeviceContext_Map(c11, (ID3D11Resource *)cb, 0, D3D11_MAP_WRITE_DISCARD, 0, &m));
        float *c = m.pData; memcpy(c, pos[i % ITEMS], 16); c[4] = (i & 7) / 7.0f; c[5] = (i & 63) / 63.0f; c[6] = 1; c[7] = 1;
        ID3D11DeviceContext_Unmap(c11, (ID3D11Resource *)cb, 0); ID3D11DeviceContext_Draw(c11, 4, 0);
    }
    CHECK(IDXGISwapChain_Present(sc, vsync, 0));
}

/* ---- Direct3D 9 */
static IDirect3DDevice9 *d9; static IDirect3DTexture9 *tex9; static D3DPRESENT_PARAMETERS pp;
static IDirect3DVertexShader9 *vs9; static IDirect3DPixelShader9 *ps9; static IDirect3DVertexDeclaration9 *decl; static IDirect3DVertexBuffer9 *vb9;
static void init9(HWND w) {
    IDirect3D9 *d = Direct3DCreate9(D3D_SDK_VERSION); if (!d) { say("bench failed: no Direct3D 9\n"); exit(1); }
    pp = (D3DPRESENT_PARAMETERS){ W, H, D3DFMT_X8R8G8B8, 1, 0, 0, D3DSWAPEFFECT_DISCARD, w, TRUE, TRUE, D3DFMT_D24S8, 0, 0, D3DPRESENT_INTERVAL_ONE };
    CHECK(IDirect3D9_CreateDevice(d, 0, D3DDEVTYPE_HAL, w, D3DCREATE_HARDWARE_VERTEXPROCESSING, &pp, &d9));
    ID3DBlob *v = compile(vs9_src, sizeof vs9_src - 1, "vs_3_0"), *p = compile(ps9_src, sizeof ps9_src - 1, "ps_3_0");
    CHECK(IDirect3DDevice9_CreateVertexShader(d9, ID3D10Blob_GetBufferPointer(v), &vs9)); CHECK(IDirect3DDevice9_CreatePixelShader(d9, ID3D10Blob_GetBufferPointer(p), &ps9));
    D3DVERTEXELEMENT9 e[] = { { 0, 0, D3DDECLTYPE_FLOAT3, 0, D3DDECLUSAGE_POSITION, 0 }, { 0, 12, D3DDECLTYPE_FLOAT2, 0, D3DDECLUSAGE_TEXCOORD, 0 }, D3DDECL_END() };
    CHECK(IDirect3DDevice9_CreateVertexDeclaration(d9, e, &decl));
    void *q; CHECK(IDirect3DDevice9_CreateVertexBuffer(d9, sizeof quad, D3DUSAGE_WRITEONLY, 0, D3DPOOL_DEFAULT, &vb9, 0));
    CHECK(IDirect3DVertexBuffer9_Lock(vb9, 0, 0, &q, 0)); memcpy(q, quad, sizeof quad); IDirect3DVertexBuffer9_Unlock(vb9);
}
static void phase9(int vsync) {
    if (tex9) IDirect3DTexture9_Release(tex9);
    pp.PresentationInterval = vsync ? D3DPRESENT_INTERVAL_ONE : D3DPRESENT_INTERVAL_IMMEDIATE; IDirect3DVertexBuffer9_Release(vb9);
    CHECK(IDirect3DDevice9_Reset(d9, &pp)); void *q;
    CHECK(IDirect3DDevice9_CreateVertexBuffer(d9, sizeof quad, D3DUSAGE_WRITEONLY, 0, D3DPOOL_DEFAULT, &vb9, 0));
    CHECK(IDirect3DVertexBuffer9_Lock(vb9, 0, 0, &q, 0)); memcpy(q, quad, sizeof quad); IDirect3DVertexBuffer9_Unlock(vb9);
    CHECK(IDirect3DDevice9_CreateTexture(d9, 256, 256, 1, D3DUSAGE_DYNAMIC, D3DFMT_A8R8G8B8, D3DPOOL_DEFAULT, &tex9, 0));
}
static void frame9(int f) {
    D3DLOCKED_RECT l; CHECK(IDirect3DTexture9_LockRect(tex9, 0, &l, 0, D3DLOCK_DISCARD)); paint(l.pBits, l.Pitch, f); IDirect3DTexture9_UnlockRect(tex9, 0);
    IDirect3DDevice9_Clear(d9, 0, 0, D3DCLEAR_TARGET | D3DCLEAR_ZBUFFER, 0xff102040, 1, 0); IDirect3DDevice9_BeginScene(d9);
    IDirect3DDevice9_SetVertexShader(d9, vs9); IDirect3DDevice9_SetPixelShader(d9, ps9); IDirect3DDevice9_SetVertexDeclaration(d9, decl);
    IDirect3DDevice9_SetStreamSource(d9, 0, vb9, 0, 20); IDirect3DDevice9_SetTexture(d9, 0, (IDirect3DBaseTexture9 *)tex9);
    IDirect3DDevice9_SetRenderState(d9, D3DRS_CULLMODE, D3DCULL_NONE);
    for (int i = 0; i < draws; i++) {
        float t[4] = { (i & 7) / 7.0f, (i & 63) / 63.0f, 1, 1 };
        IDirect3DDevice9_SetVertexShaderConstantF(d9, 0, pos[i % ITEMS], 1); IDirect3DDevice9_SetVertexShaderConstantF(d9, 1, t, 1);
        IDirect3DDevice9_DrawPrimitive(d9, D3DPT_TRIANGLESTRIP, 0, 2);
    }
    IDirect3DDevice9_EndScene(d9); CHECK(IDirect3DDevice9_Present(d9, 0, 0, 0, 0));
}

static int less(const void *a, const void *b) { float x = *(float *)a, y = *(float *)b; return (x > y) - (x < y); }

int main(int argc, char **argv) {
    LARGE_INTEGER q; QueryPerformanceFrequency(&q); freq = q.QuadPart;
    const char *api = argc > 1 ? argv[1] : "d3d11"; double secs = argc > 2 ? atof(argv[2]) : 6;
    if (argc > 3) draws = atoi(argv[3]);
    if (argc > 5) W = atoi(argv[4]), H = atoi(argv[5]);
    int full = !W; if (full) W = GetSystemMetrics(SM_CXSCREEN), H = GetSystemMetrics(SM_CYSCREEN);
    int nine = !strcmp(api, "d3d9");
    WNDCLASSA c = { 0, proc, 0, 0, GetModuleHandleA(0), 0, LoadCursorA(0, IDC_ARROW), 0, 0, "gamebench" }; RegisterClassA(&c);
    DWORD style = full ? WS_POPUP : WS_OVERLAPPEDWINDOW;
    RECT r = { 0, 0, W, H }; AdjustWindowRect(&r, style, 0);
    HWND w = CreateWindowA("gamebench", "gamebench", style | WS_VISIBLE, 0, 0, r.right - r.left, r.bottom - r.top, 0, 0, c.hInstance, 0);
    for (int i = 0; i < WORKERS; i++) { go[i] = CreateEventA(0, 0, 0, 0); done[i] = CreateEventA(0, 0, 0, 0); CreateThread(0, 0, worker, (void *)(INT_PTR)i, 0, 0); }
    double t0 = now(); if (nine) init9(w); else init11(w);
    say("bench %s ready in %.0f ms, %d draws, %dx%d\n", api, now() - t0, draws, W, H);
    HANDLE s = CreateThread(0, 0, sound, 0, 0, 0);
    static float ms[1 << 20];
    for (int phase = 0; phase < 2 && !quit; phase++) {
        if (nine) phase9(!phase);
        int n = 0, late = 0, f = 0; double start = now() + 1500, last = 0; /* the first moments load shaders */
        for (;;) {
            MSG m; while (PeekMessageA(&m, 0, 0, 0, PM_REMOVE)) { TranslateMessage(&m); DispatchMessageA(&m); }
            simulate(); if (nine) frame9(f++); else frame11(f++, !phase);
            double t = now();
            if (last && t >= start && n < 1 << 20) { ms[n++] = (float)(t - last); late += t - last > 25; }
            last = t; if (quit || t > start + secs * 1000) break;
        }
        double sum = 0; for (int i = 0; i < n; i++) sum += ms[i];
        if (!n) break;
        qsort(ms, n, sizeof *ms, less);
        say("bench %s %s fps %.1f ms p50 %.1f p95 %.1f p99 %.1f max %.1f late %d\n", api, phase ? "free" : "vsync", n * 1000 / sum, ms[n / 2], ms[n * 95 / 100], ms[n * 99 / 100], ms[n - 1], late);
    }
    sound_on = 0; WaitForSingleObject(s, 3000);
    say("bench done\n");
    ExitProcess(0);
}
