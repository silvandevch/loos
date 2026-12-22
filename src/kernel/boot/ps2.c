/* PS/2 keyboard (scancode set 1, as translated by the i8042) and mouse, polled. No interrupts yet. */
#include "kernel.h"

#define PS2_DATA 0x60
#define PS2_CMD  0x64

static int wait_write(void) { for (int i = 0; i < 100000; i++) if (!(inb(PS2_CMD) & 2)) return 1; return 0; }
static int wait_read(void) { for (int i = 0; i < 100000; i++) if (inb(PS2_CMD) & 1) return 1; return 0; }

static int mouse_cmd(uint8_t b)
{
    if (!wait_write()) return 0;
    outb(PS2_CMD, 0xd4);
    if (!wait_write()) return 0;
    outb(PS2_DATA, b);
    for (int tries = 0; tries < 8; tries++) {               /* skip stray keyboard/mouse bytes until the ACK */
        if (!wait_read()) return 0;
        uint8_t r = inb(PS2_DATA);
        if (r == 0xfa) return 1;
        if (r == 0xfe) return 0;                             /* resend request */
    }
    return 0;
}

static int have_mouse;
static uint8_t pkt[3]; static int pkt_n;
static int ext;                                              /* saw 0xE0 */
static uint32_t last_input_ms;

void ps2_init(void)
{
    while (inb(PS2_CMD) & 1) (void)inb(PS2_DATA);            /* drain */
    if (wait_write()) outb(PS2_CMD, 0xa8);                   /* enable the aux port */
    if (wait_write()) outb(PS2_CMD, 0x20);
    uint8_t cfg = wait_read() ? inb(PS2_DATA) : 0;
    cfg = (uint8_t)((cfg & ~0x20) | 0x01 | 0x02);            /* aux clock on; keep IRQ enables set (unused while polling) */
    if (wait_write()) outb(PS2_CMD, 0x60);
    if (wait_write()) outb(PS2_DATA, cfg);
    have_mouse = 0;                                          /* defaults, then enable reporting (retried: the first */
    for (int i = 0; i < 3 && !have_mouse; i++) {             /* command after enabling the aux port is often lost) */
        mouse_cmd(0xf6);
        have_mouse = mouse_cmd(0xf4);
    }
    pkt_n = 0;
    while (inb(PS2_CMD) & 1) (void)inb(PS2_DATA);
}

/* scancode set 1 -> ASCII for the make codes 0x02..0x39 (US layout) */
static const char plain[] = "\0\0331234567890-=\b\tqwertyuiop[]\r\0asdfghjkl;'`\0\\zxcvbnm,./\0*\0 ";
static const char shifted[] = "\0\033!@#$%^&*()_+\b\tQWERTYUIOP{}\r\0ASDFGHJKL:\"~\0|ZXCVBNM<>?\0*\0 ";

/* Extended (E0) make codes -> shell keys (crates/loos-shell/src/compositor.rs KEY_*). */
static const uint16_t ext_keys[][2] = {
    {0x48, 0x100}, {0x50, 0x101}, {0x4b, 0x102}, {0x4d, 0x103}, {0x47, 0x104}, {0x4f, 0x105}, {0x49, 0x106}, {0x51, 0x107},
    {0x52, 0x108}, {0x53, 127}, {0x1c, 13}, {0x5b, 0x140}, {0x5c, 0x140}, {0x5d, 0x142}, {0x37, 0x143},
    {0x20, 0x150}, {0x2e, 0x151}, {0x30, 0x152}, {0x22, 0x153}, {0x24, 0x154}, {0x10, 0x155}, {0x19, 0x156},
    {0x21, 0x157}, {0x6b, 0x158}, {0x65, 0x159}, {0x32, 0x15a}, {0x6a, 0x15b}, {0x69, 0x15c}, {0x6c, 0x15d},
    {0x5e, 0x15e}, {0x5f, 0x15f},
};
/* Keypad 0x47..0x53 with Num Lock off: Home Up PgUp - Left 5 Right + End Down PgDn Ins Del. */
static const uint16_t pad_nav[13] = { 0x104, 0x100, 0x106, '-', 0x102, 0, 0x103, '+', 0x105, 0x101, 0x107, 0x108, 127 };
static const char pad_num[] = "789-456+1230.";

static int caps, num = 1, scroll;
static int pause_skip;                                       /* bytes left of the E1 1D 45 E1 9D C5 Pause sequence */

static void set_leds(void)
{
    if (wait_write()) outb(PS2_DATA, 0xed);                  /* the 0xFA acks arrive as scan bytes and are ignored */
    if (wait_write()) outb(PS2_DATA, (uint8_t)((scroll ? 1 : 0) | (num ? 2 : 0) | (caps ? 4 : 0)));
}

int ps2_poll(struct kin *out)
{
    static int shift, ctrl, alt, super;
    for (int guard = 0; guard < 64 && (inb(PS2_CMD) & 1); guard++) {
        uint8_t st = inb(PS2_CMD), b = inb(PS2_DATA);
        last_input_ms = time_ms();
        if (st & 0x20) {                                     /* mouse byte */
            if (pkt_n == 0 && !(b & 8)) continue;            /* out of sync */
            pkt[pkt_n++] = b;
            if (pkt_n < 3) continue;
            pkt_n = 0;
            if (pkt[0] & 0xc0) continue;                     /* overflow */
            out->type = KIN_MOUSE;
            out->dx = (int)pkt[1] - ((pkt[0] & 0x10) ? 256 : 0);
            out->dy = -((int)pkt[2] - ((pkt[0] & 0x20) ? 256 : 0));
            out->buttons = pkt[0] & 7;
            return 1;
        }
        if (b == 0xfa || b == 0xfe) continue;                /* acks for set_leds */
        uint32_t key = 0, ch = 0;
        int down;
        if (pause_skip) { pause_skip--; continue; }
        if (b == 0xe1) { pause_skip = 5; key = 0x144; down = 1; goto emit; }   /* Pause has no break code */
        if (b == 0xe0) { ext = 1; continue; }
        down = !(b & 0x80); uint8_t code = b & 0x7f;
        int e = ext; ext = 0;
        if (e && (code == 0x2a || code == 0x36)) continue;  /* fake shifts around E0 keys */
        if (!e && (code == 0x2a || code == 0x36)) { shift = down; continue; }
        if (code == 0x1d) { ctrl = down; continue; }          /* both ctrl keys (right one is E0 1D) */
        if (code == 0x38) { alt = down; key = 0x141; }        /* Alt is reported too: the window switcher acts on its release */
        else if (e && code == 0x35) { key = '/'; ch = down ? '/' : 0; }   /* keypad / */
        else if (e) {
            for (unsigned i = 0; i < sizeof ext_keys / sizeof ext_keys[0]; i++) if (ext_keys[i][0] == code) key = ext_keys[i][1];
            if (!key) continue;
            if (key == 0x140) super = down;
        }
        else if (code == 0x3a) { key = 0x145; if (down) { caps = !caps; set_leds(); } }
        else if (code == 0x45) { key = 0x146; if (down) { num = !num; set_leds(); } }
        else if (code == 0x46) { key = 0x147; if (down) { scroll = !scroll; set_leds(); } }
        else if (code == 0x37) { key = '*'; ch = '*'; }        /* keypad * */
        else if (code >= 0x47 && code <= 0x53) {               /* keypad */
            int i = code - 0x47;
            if (num && !shift) { key = ch = (uint8_t)pad_num[i]; }
            else if (pad_nav[i]) { key = pad_nav[i]; if (key == '-' || key == '+') ch = key; }
            else continue;
        }
        else if (code >= 0x3b && code <= 0x44) key = 0x120u + (code - 0x3b);
        else if (code == 0x57 || code == 0x58) key = 0x120u + 10 + (code - 0x57);
        else if (code >= 0x02 && code <= 0x39) {
            int up = shift;
            if (caps && plain[code] >= 'a' && plain[code] <= 'z') up = !up;   /* Caps Lock flips letters only */
            char c = up ? shifted[code] : plain[code];
            if (!c) continue;
            ch = (uint8_t)c;
            key = (uint8_t)plain[code];                   /* key events carry the unshifted symbol */
            if (key == '\r') key = 13;
            if (ch == '\r' || ch == '\b' || ch == '\t' || ch == 27) ch = 0;   /* editing keys are keys, not characters */
        } else continue;
    emit:
        out->type = KIN_KEY; out->key = key; out->ch = ch; out->down = down;
        out->mods = (shift ? 1u : 0) | (ctrl ? 2u : 0) | (alt ? 4u : 0) | (super ? 8u : 0);
        return 1;
    }
    return 0;
}

int ps2_has_mouse(void) { return have_mouse; }
uint32_t ps2_last_input_ms(void) { return last_input_ms; }

/* Raw events for the Linux layer: keys as Linux evdev codes (set 1 make codes, E0 keys mapped), modifiers
 * included; mouse packets as relative motion plus the left/right/middle button bits. */
int ps2_poll_raw(struct kraw *out)
{
    for (int guard = 0; guard < 64 && (inb(PS2_CMD) & 1); guard++) {
        uint8_t st = inb(PS2_CMD), b = inb(PS2_DATA);
        if (st & 0x20) {
            if (pkt_n == 0 && !(b & 8)) continue;
            pkt[pkt_n++] = b;
            if (pkt_n < 3) continue;
            pkt_n = 0;
            if (pkt[0] & 0xc0) continue;
            out->type = KIN_MOUSE;
            out->dx = (int)pkt[1] - ((pkt[0] & 0x10) ? 256 : 0);
            out->dy = -((int)pkt[2] - ((pkt[0] & 0x20) ? 256 : 0));
            out->buttons = pkt[0] & 7;
            return 1;
        }
        if (b == 0xe0) { ext = 1; continue; }
        if (b == 0xfa || b == 0xfe) continue;                   /* acks for set_leds */
        if (pause_skip) { pause_skip--; continue; }
        if (b == 0xe1) { pause_skip = 5; out->type = KIN_KEY; out->key = 119; out->down = 1; return 1; }   /* Pause */
        int e = ext; ext = 0;
        uint8_t code = b & 0x7f;
        uint32_t ev = code;
        if (e) {
            static const uint8_t emap[][2] = { {0x1c, 96}, {0x1d, 97}, {0x35, 98}, {0x38, 100}, {0x47, 102}, {0x48, 103}, {0x49, 104},
                {0x4b, 105}, {0x4d, 106}, {0x4f, 107}, {0x50, 108}, {0x51, 109}, {0x52, 110}, {0x53, 111}, {0x5b, 125}, {0x5c, 126}, {0x5d, 127},
                {0x37, 99}, {0x20, 113}, {0x2e, 114}, {0x30, 115}, {0x22, 164}, {0x24, 166}, {0x10, 165}, {0x19, 163}, {0x21, 140},
                {0x6b, 157}, {0x65, 217}, {0x32, 172}, {0x6a, 158}, {0x69, 159}, {0x6c, 155}, {0x5e, 116}, {0x5f, 142} };
            ev = 0;
            for (unsigned i = 0; i < sizeof emap / sizeof emap[0]; i++) if (emap[i][0] == code) ev = emap[i][1];
            if (!ev) continue;                                   /* fake shifts (E0 2A) and unknown keys */
        }
        out->type = KIN_KEY; out->key = ev; out->down = !(b & 0x80);
        return 1;
    }
    return 0;
}
