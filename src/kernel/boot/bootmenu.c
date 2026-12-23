/* Startup menu: F8 during boot, "bootmenu" on the command line, or automatically after a crash. */
#include "kernel.h"
#include "shellgfx.h"
#include <string.h>

/* The first three entries are fixed; compatibility-layer demos follow when the media carries their file systems. */
/* An entry appears when its module is on the media and carries `file` (a USTAR member name). */
struct extra { const char *label, *module, *file, *cmd; };
static const struct extra extras[] = {
    { "Windows app: Hello (LoOS Windows layer)", "winroot", "Windows/System32/hello_gui.exe", "loos.gui=hello_gui.exe loos.net=1" },
    { "Windows app: Notepad", "winroot", "Windows/System32/notepad.exe", "loos.gui=notepad.exe loos.net=1" },
    { "Windows console: Command Prompt", "winroot", "Windows/System32/cmd.exe", "loos.gui=cmd.exe" },
    { "Windows app: network test", "winroot", "Windows/System32/nettest.exe", "loos.gui=nettest.exe loos.net=1" },
    { "Linux app: GUI demo (LoOS Linux layer)", "initrd", "bin/gui", "loos.lin=/bin/gui" },
    { "Linux app: syscall self-test", "initrd", "bin/lbox", "loos.lin=/bin/lbox,selftest" },
    { "macOS app: Foundation demo (LoOS Prism)", "initrd", "Applications/Found_x86_64.app/Contents/MacOS/found", "loos.lin=HOME=/tmp,/Applications/Found_x86_64.app" },
    { "macOS app: Apple Silicon hello (arm64 on Prism)", "initrd", "bin/mac_hello_arm64", "loos.lin=HOME=/tmp,/bin/mac_hello_arm64" },
};

/* Whether the USTAR archive at `p` holds a member called `name` (with or without a leading "./"). */
static int tar_has(const uint8_t *p, size_t len, const char *name)
{
    size_t nl = strlen(name);
    for (size_t off = 0; off + 512 <= len && p[off]; ) {
        const char *n = (const char *)p + off;
        if (n[0] == '.' && n[1] == '/') n += 2;
        if (!strncmp(n, name, nl) && (n[nl] == 0 || (n[nl] == '/' && n[nl + 1] == 0))) return 1;
        uint64_t sz = 0;
        for (int i = 124; i < 136 && p[off + i] >= '0' && p[off + i] <= '7'; i++) sz = sz * 8 + (uint64_t)(p[off + i] - '0');
        off += 512 + (size_t)((sz + 511) & ~511ull);
    }
    return 0;
}
#define N_BASE 4
#define MAX_ITEMS (N_BASE + (int)(sizeof extras / sizeof extras[0]))
static const char *items[MAX_ITEMS] = { "Start LoOS normally", "Safe mode (one CPU, basic display)", "Restart",
                                        "Allow unsigned drivers (test signing - UNSAFE)" };
static const char *item_cmd[MAX_ITEMS] = { 0, 0, 0, "loos.allow_unsigned=1" };
static int N_ITEMS = N_BASE;

static void collect_items(const struct loos_bootinfo *bi)
{
    N_ITEMS = N_BASE;
    for (size_t i = 0; i < sizeof extras / sizeof extras[0]; i++)
        for (uint32_t m = 0; m < bi->module_count; m++)
            if (!strncmp(bi->modules[m].name, extras[i].module, strlen(extras[i].module))
                && tar_has((const uint8_t *)(uintptr_t)bi->modules[m].phys, bi->modules[m].size, extras[i].file)) {
                items[N_ITEMS] = extras[i].label; item_cmd[N_ITEMS++] = extras[i].cmd;
                break;
            }
}

static void draw(struct video *v, int sel, uint32_t crash, int secs)
{
    shell_fb fb = { v->back, v->w, v->h, v->w, v->w >= 2560 ? 150 : 100 };
    shell_rect s = { 0, 0, fb_lw(&fb), fb_lh(&fb) };
    shell_font title = { &loos_font_semibold, 30 }, body = { &loos_font_regular, 18 }, small = { &loos_font_regular, 14 };
    fb_gradient_v(&fb, s, s, 0xFF0B101Au, 0xFF05080Fu);
    int x = s.w / 2 - 260, y = s.h / 2 - 60 - N_ITEMS * 22;
    fb_text_ex(&fb, s, x, y, "Choose how to start LoOS", 0xFFF3F4F6u, title);
    if (crash) {
        char name[64], line[120] = "The last session stopped: ";
        size_t n = strlen(line);
        loos_kbugcheck_name(crash, name, sizeof name);
        strncpy(line + n, name, sizeof line - n - 1);
        fb_text_ex(&fb, s, x, y + 44, line, 0xFFFCA5A5u, small);
    }
    for (int i = 0; i < N_ITEMS; i++) {
        shell_rect r = { x - 12, y + 80 + i * 44, 544, 38 };
        if (i == sel) fb_fill_round(&fb, s, r, 8, 0xFF2563EBu);
        else fb_fill_round(&fb, s, r, 8, 0x22FFFFFFu);
        fb_text_ex(&fb, s, x + 6, r.y + 9, items[i], 0xFFFFFFFFu, body);
    }
    char hint[96] = "Up/Down to choose, Enter to start";
    if (secs >= 0) { size_t n = strlen(hint); memcpy(hint + n, " - automatic in  s", 19); hint[n + 16] = (char)('0' + secs % 10); }
    fb_text_ex(&fb, s, x, y + 80 + N_ITEMS * 44 + 16, hint, 0xFF9CA3AFu, small);
    if (sel == 3)
        fb_text_ex(&fb, s, x, y + 80 + N_ITEMS * 44 + 40,
                   "WARNING: unsigned drivers can be malware and seize the PC. Driver developers only.", 0xFFFCA5A5u, small);
    video_present(v, 0, 0, v->w, v->h);
}

static int f8_held(uint32_t ms)
{
    struct kin k;
    for (uint32_t t = time_ms(); time_ms() - t < ms; )
        while (ps2_poll(&k)) if (k.type == KIN_KEY && k.down && (k.key == 0x127 || k.key == 27)) return 1;
    return 0;
}

/* Returns 0 normal, 1 safe mode. `wait_ms` = F8 window; `force` shows it regardless; `auto_pick` >= 0 answers it (tests). */
int bootmenu_run(struct video *v, struct loos_bootinfo *bi, int force, uint32_t wait_ms, uint32_t crash, int auto_pick)
{
    if (!v) return 0;
    collect_items(bi);
    if (!force && !crash && !f8_held(wait_ms)) return 0;
    int sel = crash ? 1 : 0, secs = 9;
    if (auto_pick >= 0 && auto_pick < N_ITEMS) {                /* tests: answer the menu, then apply the pick like Enter does */
        sel = auto_pick; draw(v, sel, crash, -1); serial_puts("bootmenu: picked "); serial_puts(items[sel]); serial_puts("\n");
        if (sel == 2) return 0;                                  /* no restart from a test */
        goto apply;
    }
    uint32_t t0 = time_ms();
    draw(v, sel, crash, secs);
    for (;;) {
        struct kin k;
        while (ps2_poll(&k)) {
            if (k.type != KIN_KEY || !k.down) continue;
            secs = -1;
            if (k.key == 0x100) sel = (sel + N_ITEMS - 1) % N_ITEMS;
            else if (k.key == 0x101) sel = (sel + 1) % N_ITEMS;
            else if (k.key >= '1' && k.key < (uint32_t)('1' + N_ITEMS)) sel = (int)(k.key - '1');
            else if (k.key == 13) goto chosen;
            draw(v, sel, crash, secs);
        }
        if (secs >= 0) {
            int left = 9 - (int)((time_ms() - t0) / 1000);
            if (left < 0) goto chosen;
            if (left != secs) { secs = left; draw(v, sel, crash, secs); }
        }
        __asm__ volatile("pause");
    }
chosen:
    serial_puts("bootmenu: "); serial_puts(items[sel]); serial_puts("\n");
    if (sel == 2) { outb(0x64, 0xFE); for (;;) __asm__ volatile("hlt"); }
apply:
    if (sel != 1 && sel != 2 && item_cmd[sel]) {             /* unsigned-driver test signing or a demo: add its command-line word */
        size_t n = strlen(bi->cmdline), l = strlen(item_cmd[sel]);
        if (n + l + 2 < sizeof bi->cmdline) { bi->cmdline[n] = ' '; memcpy(bi->cmdline + n + 1, item_cmd[sel], l + 1); }
    }
    return sel == 1;
}
