/* Kernel host for the portable shell desktop: PS/2 input in, back buffer to the framebuffer out. */
#include "kernel.h"
#include "shellabi.h"
#include "diskfmt.h"
#include <string.h>

/* Task Manager: real process + socket snapshot from the kernel (crates/kffi). */
extern void loos_install_kernel_ps(shell_desktop *d);
/* Settings → Devices & drivers: boot-scan reports + one-click fix (crates/kffi drivers.rs). */
extern void loos_install_drivers_backend(shell_desktop *d);
/* Measured busy/present spans for PID 1's CPU and display percentages (microseconds). */
extern void loos_kernel_cpu_add_us(uint64_t us);
extern void loos_gpu_add_us(uint64_t us);

#define DESK (desktop_instance())                    /* ~1 MB of state, owned by the Rust shell (.bss) */

static void *host_alloc(size_t n, void *aux) { (void)aux; return kalloc(n, 4096); }
static void host_log(const char *line, void *aux) { (void)aux; serial_puts(line); serial_puts("\n"); }

static void on_input(const struct kin *e, uint32_t *buttons)
{
    (void)buttons;
    if (e->type == KIN_MOUSE) { *buttons = e->buttons; desktop_pointer(DESK, e->dx, e->dy, e->buttons); return; }
    desktop_key(DESK, e->key, e->ch, e->mods, e->down);
}

static const char *g_accounts_text;

static void feed_inputs(void)
{
    struct kin e; uint32_t buttons = 0;
    for (int n = 0; n < 48 && ps2_poll(&e); n++) on_input(&e, &buttons);
}

static void snd_volume_cb(int volume, bool muted) { snd_volume(volume, muted); }

/* one frame of the main loop: sound, input, apps, repaint of what changed */
static void host_frame(struct video *v, uint32_t *last_clock, int *h, int *m)
{
    snd_poll();
    feed_inputs();
    uint32_t now = time_ms();
    if (now - *last_clock > 1000) {
        *last_clock = now; int s; rtc_time(h, m, &s);
        int64_t z = (int64_t)(rtc_unix() / 86400) + 719468, era = z / 146097;      /* civil date from days (Howard Hinnant) */
        unsigned doe = (unsigned)(z - era * 146097), yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
        unsigned doy = doe - (365 * yoe + yoe / 4 - yoe / 100), mp = (5 * doy + 2) / 153;
        int mon = (int)(mp < 10 ? mp + 3 : mp - 9);
        desktop_set_date(DESK, (int)(doy - (153 * mp + 2) / 5 + 1), mon, (int)(yoe + era * 400 + (mon <= 2)));
    }
    desktop_tick(DESK, now, *h, *m);
    shell_rect r = desktop_render(DESK);
    if (r.w > 0) {
        uint64_t t0 = time_us();
        video_present(v, r.x, r.y, r.w, r.h);
        loos_gpu_add_us(time_us() - t0);
    }
}

/* Input, sound and the NIC are polled, so sleep in short steps between frames: about 1 ms while the user is typing or
 * moving the mouse (the controller hands over one byte at a time), 8 ms otherwise (the sound ring runs 85 ms ahead). */
static void host_idle(void) { cpu_idle_us(time_ms() - ps2_last_input_ms() < 200 ? 1000 : 8000); }

static void report(const struct video *v, const char *what)
{
    uint64_t drawn = 0;
    for (int i = 0; i < v->w * v->h; i++) drawn += v->back[i] != desktop_theme_desktop(DESK);
    serial_puts(what); serial_puts(": "); serial_dec((uint64_t)desktop_window_count(DESK)); serial_puts(" windows at "); serial_dec((uint64_t)v->w);
    serial_puts("x"); serial_dec((uint64_t)v->h); serial_puts(", UI scale "); serial_dec(desktop_scale_pct(DESK)); serial_puts("%, ");
    serial_dec(drawn * 100 / ((uint64_t)v->w * (uint64_t)v->h)); serial_puts("% of the screen drawn\n");
}

static void settle(struct video *v)
{
    int h = 12, m = 0;
    desktop_tick(DESK, 0, h, m); desktop_render_all(DESK);
    desktop_tick(DESK, 0, h, m); desktop_render_all(DESK);
    (void)v;
}

/* Settings changed (GUI, Quick Settings, shortcuts): write the [shell] slot of the config area. */
static void save_settings(void)
{
    static char text[2048];
    int64_t n = desktop_take_config(DESK, text, sizeof text);
    if (n <= 0) return;
    int st = install_write_settings(text, (size_t)n);
    serial_puts(st == 0 ? "config: settings saved\n" : st == -1 ? "config: live system, settings kept for this session\n" : "config: settings NOT saved, status "); if (st < -1) { serial_dec((uint64_t)-st); serial_puts(" (2 too large, 3 machine text too long, 4 config area not found, 5 write failed)\n"); }
}

static int system_volume(uint64_t *total, uint64_t *used);
int shellhost_run(const struct loos_bootinfo *bi, struct video *v, int test_mode, int scale_pct)
{
    desktop_set_log(DESK, host_log, 0);
    if (!desktop_init(DESK, v->back, v->w, v->h, scale_pct, host_alloc, 0)) return -1;
    loos_install_kernel_ps(DESK);                          /* processes + sockets: real kernel snapshot, nothing invented */
    loos_install_drivers_backend(DESK);                    /* Devices & drivers: the boot scan's reports, nothing invented */
    time_init();
    if (g_accounts_text) desktop_apply_config(DESK, g_accounts_text);
    { static char slot[2048]; if (install_read_settings(slot, sizeof slot) > 0) { serial_puts("config: settings slot:\n"); serial_puts(slot); desktop_apply_config(DESK, slot); } }   /* the user's [shell] settings win */
    save_settings();                                  /* records the boot baseline: nothing applied so far is rewritten */
    { const char *t = 0; for (const char *q = bi->cmdline; *q; q++) if ((q == bi->cmdline || q[-1] == ' ') && !strncmp(q, "loos.settest=", 13)) { t = q + 13; break; }
      if (t) {   /* boot test: change one setting as Settings would, then save */
        char kv[96]; int n = 0; while (t[n] && t[n] != ' ' && n < 94) { kv[n] = t[n]; n++; } kv[n++] = '\n'; kv[n] = 0;
        desktop_apply_config(DESK, kv); save_settings(); } }
    { uint64_t total, used; if (system_volume(&total, &used)) desktop_set_system_volume(DESK, total, used); }
    if (snd_present()) desktop_set_audio(DESK, snd_name(), snd_volume_cb, snd_chime);
    for (const char *p = bi->cmdline; *p; p++) {                /* loos.look=<id> and loos.night=<0-100> (./loos qemu --look tiler) */
        if (p != bi->cmdline && p[-1] != ' ') continue;
        char id[32]; int n = 0;
        if (!strncmp(p, "loos.look=", 10)) { for (p += 10; *p && *p != ' ' && n < 31; p++) id[n++] = *p; id[n] = 0; desktop_apply_look(DESK, id); p--; }
        else if (!strncmp(p, "loos.night=", 11)) { char cfg[32] = "ui.night="; int k = 9; for (p += 11; *p >= '0' && *p <= '9' && k < 30; p++) cfg[k++] = *p; cfg[k] = 0; desktop_apply_config(DESK, cfg); p--; }
    }
    settle(v);
    report(v, "desktop");
    return test_mode ? 0 : 1;                          /* 1 = caller should fade in, then call shellhost_loop() */
}

void shellhost_set_config(const char *text) { g_accounts_text = text; }

/* The installed system partition: the first GPT "Linux data" partition that carries a btrfs superblock (sizes are exact). */
static int system_volume(uint64_t *total, uint64_t *used)
{
    static uint8_t sec[4096];
    for (int d = 0; d < blk_count(); d++) {
        struct blkdev *b = blk_get(d);
        if (b->read(b, 1, 1, sec) != 0 || memcmp(sec, "EFI PART", 8) != 0) continue;
        uint64_t ents = *(uint64_t *)(sec + 72); uint32_t n = *(uint32_t *)(sec + 80), sz = *(uint32_t *)(sec + 84);
        if (sz < 128 || sz > 512 || n > 128) continue;
        for (uint32_t i = 0; i < n; i++) {
            uint64_t off = (uint64_t)i * sz, lba = ents + off / 512;
            if (b->read(b, lba, 1, sec) != 0) break;
            const uint8_t *e = sec + off % 512;
            if (memcmp(e, GPT_TYPE_LINUX_DATA, 16) != 0) continue;
            uint64_t first = *(const uint64_t *)(e + 32);
            if (b->read(b, first + 128, 1, sec) != 0 || memcmp(sec + 64, "_BHRfS_M", 8) != 0) continue;   /* superblock at 64 KiB */
            *total = *(uint64_t *)(sec + 0x70); *used = *(uint64_t *)(sec + 0x78);
            return 1;
        }
    }
    return 0;
}

extern void loos_net_poll(uint64_t now_ms);

/* The compat runtime (Linux layer, Wine, Prism) as part of the desktop: its root file system is the
 * "Programs" volume in Files, and a double-clicked program there runs full screen until it exits. */
static const uint8_t *g_compat; static size_t g_compat_len;
void shellhost_set_compat(const uint8_t *initrd, size_t len) { g_compat = initrd; g_compat_len = len; }

static int g_compat_mounted;
static void mount_compat(void)
{
    if (g_compat_mounted) return;
    g_compat_mounted = 1;
    const shell_backend *be = loos_compat_init(g_compat, g_compat_len);
    if (!be) { serial_puts("compat: no runtime module, programs cannot start from Files\n"); return; }
    if (desktop_mount_compat(DESK, "/programs", "Programs (Windows, Linux, macOS)", be, (uint64_t)g_compat_len, 0))
        serial_puts("compat: Programs volume mounted at /programs\n");
}

static void run_launch(struct video *v)
{
    static char cmd[4096];
    int64_t n = desktop_take_launch(DESK, cmd, sizeof cmd);
    if (n <= 0) return;
    int st = loos_compat_run(cmd, v->back, v->w, v->h);
    serial_puts("compat: program ended, status "); serial_dec((uint64_t)(uint32_t)st); serial_puts("\n");
    ps2_init();                                              /* the session drove the i8042 itself */
    desktop_launch_finished(DESK, st);
    loos_compat_save();
    { uint64_t t0 = time_us(); video_present(v, 0, 0, v->w, v->h); loos_gpu_add_us(time_us() - t0); }
}

/* loos.open=<path>: open one file as a double-click would, once the desktop is up (boot tests, kiosks) */
void shellhost_open(struct video *v, const char *path)
{
    mount_compat();
    serial_puts("desktop: opening "); serial_puts(path); serial_puts("\n");
    desktop_open_path(DESK, path);
    run_launch(v);
}

/* Restart / Shut down from Start: settings are written first. Returns only if the machine did not turn off. */
static void power(int what)
{
    if (!what) return;
    save_settings();
    loos_compat_save();
    if (what == 1) {
        serial_puts("power: restarting\n");
        for (int i = 0; i < 100000 && (inb(0x64) & 2); i++) { }
        outb(0x64, 0xfe);                                          /* keyboard controller reset line */
        for (volatile int i = 0; i < 10000000; i++) { }
        struct { uint16_t l; uint64_t b; } __attribute__((packed)) z = { 0, 0 };
        __asm__ volatile("lidt %0; int3" : : "m"(z));                /* fallback: triple fault */
    }
    serial_puts("power: shutting down\n");
    acpi_poweroff();
    serial_puts("power: ACPI shutdown failed, still running\n");
}

/* boot test: run a Start target ("power:off") on the running desktop */
void shellhost_power_test(const char *target)
{
    desktop_run_target(DESK, target);
    power(desktop_take_power(DESK));
}

void shellhost_loop(struct video *v)
{
    if (!g_compat_mounted) mount_compat();
    ps2_init();
    serial_puts("desktop: running ("); serial_puts(ps2_has_mouse() ? "mouse+keyboard" : "keyboard only"); serial_puts(")\n");
    uint32_t last_clock = 0;
    int h = 0, m = 0, s = 0;
    rtc_time(&h, &m, &s);
    uint32_t last_save = time_ms();
    for (;;) {
        uint64_t t0 = time_us();   /* everything but the idle pause below is kernel (PID 1) CPU */
        host_frame(v, &last_clock, &h, &m); run_launch(v); loos_net_poll(time_ms());
        power(desktop_take_power(DESK));
        if (time_ms() - last_save >= 1000) { last_save = time_ms(); save_settings(); loos_compat_save(); }   /* at most one write a second */
        loos_kernel_cpu_add_us(time_us() - t0);
        host_idle();
    }
}

/* installer: returns 1 if the user asked to try LoOS live, 0 never (the installer ends by rebooting) */
int shellhost_installer(struct video *v, int scale_pct, int test_mode)
{
    desktop_set_log(DESK, host_log, 0);
    if (!desktop_init_installer(DESK, v->back, v->w, v->h, scale_pct, host_alloc, 0, install_backend())) return -1;
    settle(v);
    report(v, "installer");
    video_present(v, 0, 0, v->w, v->h);
    if (test_mode) return 0;
    ps2_init();
    uint32_t last_clock = 0; int h = 0, m = 0, s = 0;
    rtc_time(&h, &m, &s);
    while (!desktop_installer_wants_live(DESK)) { host_frame(v, &last_clock, &h, &m); loos_net_poll(time_ms()); host_idle(); }
    return 1;
}

/* login screen for an installed system; returns 0 once someone signed in (user name copied out) */
int shellhost_login(struct video *v, int scale_pct, const char *accounts_text, char *user, size_t cap, int test_mode)
{
    desktop_set_log(DESK, host_log, 0);
    if (!desktop_init_login(DESK, v->back, v->w, v->h, scale_pct, host_alloc, 0, accounts_text, 10000)) return -1;
    if (g_accounts_text) desktop_apply_config(DESK, g_accounts_text);
    { static char slot[2048]; if (install_read_settings(slot, sizeof slot) > 0) desktop_apply_config(DESK, slot); }   /* a look changed since setup */
    settle(v);
    report(v, "login");
    video_present(v, 0, 0, v->w, v->h);
    if (test_mode) return 0;
    ps2_init();
    uint32_t last_clock = 0; int h = 0, m = 0, s = 0;
    rtc_time(&h, &m, &s);
    while (!desktop_login_done(DESK, user, cap)) { host_frame(v, &last_clock, &h, &m); host_idle(); }
    return 0;
}

int shellhost_login_selftest(const char *user, const char *password)
{
    auth_result bad = desktop_login_try(DESK, user, "definitely-not-the-password", 1000);
    serial_puts(bad == AUTH_BAD_PASSWORD ? "login: wrong password rejected\n" : "login: WRONG PASSWORD ACCEPTED\n");
    auth_result good = desktop_login_try(DESK, user, password, 2000);
    if (good == AUTH_OK) { serial_puts("login: ok "); serial_puts(user); serial_puts("\n"); return 0; }
    serial_puts("login: correct password refused\n");
    return -1;
}
