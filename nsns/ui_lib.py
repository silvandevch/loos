#!/usr/bin/env python3
"""LoOS promo UI toolkit — dark product-UI renderer for Pillow."""
import math, os
from functools import lru_cache
from PIL import Image, ImageDraw, ImageFilter, ImageFont

ROOT = "/tmp/opencode/loosv"
FONT_DIR = "/run/media/silvan/DATA/LoOS/branding/assets/fonts"
FB_PATH = os.path.join(FONT_DIR, "Inter-Bold.ttf")
FS_PATH = os.path.join(FONT_DIR, "Inter-SemiBold.ttf")
FR_PATH = os.path.join(FONT_DIR, "Inter-Regular.ttf")
FM_PATH = os.path.join(FONT_DIR, "LiberationMono-Regular.ttf")

TEXT = (243, 244, 246)
MUTED = (154, 163, 178)
DIM = (95, 105, 122)
FAINT = (58, 67, 82)
BLUE = (59, 130, 246)
BLUE_L = (96, 165, 250)
CYAN = (34, 211, 238)
GREEN = (52, 211, 153)
RED = (248, 113, 113)
AMBER = (251, 191, 36)
WHITE = (255, 255, 255)
BG0 = (7, 10, 16)
BG1 = (12, 17, 26)
CARD = (15, 21, 32)
CARD2 = (19, 26, 39)
LINE = (31, 41, 57)

W, H = 1000, 1250


@lru_cache(maxsize=64)
def font(path, size):
    return ImageFont.truetype(path, size)


def FB(s):
    return font(FB_PATH, s)


def FS(s):
    return font(FS_PATH, s)


def FR(s):
    return font(FR_PATH, s)


def FM(s):
    return font(FM_PATH, s)


def clamp(x, a=0.0, b=1.0):
    return max(a, min(b, x))


def lerp(a, b, t):
    return a + (b - a) * t


def smooth(t):
    t = clamp(t)
    return t * t * (3 - 2 * t)


def ease_out(t, p=3):
    t = clamp(t)
    return 1 - (1 - t) ** p


def ease_in(t, p=3):
    t = clamp(t)
    return t ** p


def spring(t):
    t = clamp(t, 0, 1.4)
    return 1 - math.exp(-5.5 * t) * math.cos(11.0 * t)


def lerp_col(a, b, t):
    return tuple(int(lerp(a[i], b[i], clamp(t))) for i in range(3))


def mix(a, b, t):
    return tuple(int(lerp(a[i], b[i], clamp(t))) for i in range(3))


def fmt_gb(v):
    if v < 0.001:
        return "0 B"
    if v < 1:
        return f"{int(v * 1024)} MB"
    return f"{v:.2f} GB"


def tracked_width(d, s, f, tracking):
    return sum(d.textlength(c, font=f) + tracking for c in s) - tracking


def tracked(d, x, y, s, f, fill, tracking=3, anchor_top=True):
    for c in s:
        d.text((x, y), c, font=f, fill=fill, anchor="la")
        x += d.textlength(c, font=f) + tracking


def wrap(d, s, f, maxw):
    words, lines, cur = s.split(), [], ""
    for w in words:
        t = (cur + " " + w).strip()
        if d.textlength(t, font=f) <= maxw:
            cur = t
        else:
            if cur:
                lines.append(cur)
            cur = w
    if cur:
        lines.append(cur)
    return lines


def text(d, xy, s, size=26, fill=TEXT, f=None, anchor="la", tracking=0):
    f = f or FR(size)
    if tracking:
        tracked(d, xy[0], xy[1], s, f, fill, tracking)
    else:
        d.text(xy, s, font=f, fill=fill, anchor=anchor)


def ring_logo(d, cx, cy, r, color, w=5, gap=True):
    d.ellipse((cx - r, cy - r, cx + r, cy + r), outline=color, width=w)
    if gap:
        # slash cutting the ring, 45 deg
        x0, y0 = cx - r * 0.92, cy + r * 0.92
        x1, y1 = cx + r * 0.92, cy - r * 0.92
        ang = math.atan2(y1 - y0, x1 - x0)
        # clear a band then draw the slash
        nx, ny = -math.sin(ang), math.cos(ang)
        pad = r * 0.22
        d.line((x0 + nx * pad, y0 + ny * pad, x1 + nx * pad, y1 + ny * pad),
               fill=color, width=w)
    d.line((cx - r * 0.92, cy + r * 0.92, cx + r * 0.92, cy - r * 0.92),
           fill=color, width=w)


@lru_cache(maxsize=48)
def glow(r, color, alpha=110):
    d = int(r * 2.6)
    im = Image.new("RGBA", (d, d), (0, 0, 0, 0))
    dr = ImageDraw.Draw(im)
    for i in range(6, 0, -1):
        rr = r * i / 6
        a = int(alpha * (1 - i / 7.5))
        dr.ellipse((d / 2 - rr, d / 2 - rr, d / 2 + rr, d / 2 + rr), fill=(*color, a))
    return im.filter(ImageFilter.GaussianBlur(r * 0.35))


def paste_glow(im, cx, cy, r, color, alpha=110):
    g = glow(int(r), tuple(color), alpha)
    im.alpha_composite(g, (int(cx - g.width / 2), int(cy - g.height / 2)))


@lru_cache(maxsize=32)
def shadow(w, h, r=28, blur=26, alpha=150):
    pad = blur * 2
    im = Image.new("RGBA", (w + pad * 2, h + pad * 2), (0, 0, 0, 0))
    d = ImageDraw.Draw(im)
    d.rounded_rectangle((pad, pad, pad + w, pad + h), radius=r, fill=(0, 0, 0, alpha))
    return im.filter(ImageFilter.GaussianBlur(blur))


def card(im, box, r=28, fill=CARD, outline=LINE, ow=2, sh=True, sh_alpha=140):
    d = ImageDraw.Draw(im)
    x0, y0, x1, y1 = box
    if sh:
        s = shadow(int(x1 - x0), int(y1 - y0), r, 24, sh_alpha)
        im.alpha_composite(s, (int(x0 - 48), int(y0 - 44)))
        d = ImageDraw.Draw(im)
    d.rounded_rectangle(box, radius=r, fill=fill, outline=outline, width=ow)


def pill(d, x, y, label, fg, bg, size=19, padx=14, pady=8, r=999, dot=None, f=None):
    f = f or FS(size)
    tw = d.textlength(label, font=f)
    h = size + pady * 2
    w = tw + padx * 2 + (16 if dot else 0)
    d.rounded_rectangle((x, y, x + w, y + h), radius=r if r != 999 else h / 2, fill=bg)
    tx = x + padx + (14 if dot else 0)
    if dot:
        d.ellipse((x + padx, y + h / 2 - 3, x + padx + 7, y + h / 2 + 4), fill=dot)
    d.text((tx, y + h / 2), label, font=f, fill=fg, anchor="lm")
    return w


def switch(d, x, y, w, h, t, on=BLUE):
    """t=1 on (blue, knob right), t=0 off (grey, knob left)."""
    t = clamp(t)
    bg = mix((43, 52, 68), on, t)
    d.rounded_rectangle((x, y, x + w, y + h), radius=h / 2, fill=bg)
    kx = lerp(x + h / 2 + 2, x + w - h / 2 - 2, t)
    d.ellipse((kx - h / 2 + 5, y + 5, kx + h / 2 - 5, y + h - 5), fill=WHITE if t > 0.5 else (210, 216, 226))


def bar(d, box, t, color=BLUE, bg=(30, 38, 52), r=6):
    x0, y0, x1, y1 = box
    d.rounded_rectangle(box, radius=r, fill=bg)
    w = (x1 - x0) * clamp(t)
    if w > 2:
        d.rounded_rectangle((x0, y0, x0 + w, y1), radius=r, fill=color)


def cross(d, box, color=RED, w=3):
    x0, y0, x1, y1 = box
    d.line((x0, y0, x1, y1), fill=color, width=w)
    d.line((x0, y1, x1, y0), fill=color, width=w)


def check(d, cx, cy, s, color=GREEN, w=4):
    d.line((cx - s * 0.5, cy, cx - s * 0.08, cy + s * 0.42), fill=color, width=w)
    d.line((cx - s * 0.08, cy + s * 0.42, cx + s * 0.55, cy - s * 0.45), fill=color, width=w)


@lru_cache(maxsize=8)
def base_bg(w=W, h=H, accent=BLUE):
    im = Image.new("RGBA", (w, h), (*BG1, 255))
    d = ImageDraw.Draw(im)
    top = (13, 20, 33)
    bot = (5, 7, 12)
    for y in range(h):
        t = y / h
        c = mix(top, bot, smooth(t * 1.15))
        d.line((0, y, w, y), fill=(*c, 255))
    # dot grid
    for yy in range(0, h, 44):
        for xx in range(0, w, 44):
            d.point((xx, yy), fill=(255, 255, 255, 9))
    # top accent wash
    im.alpha_composite(glow(int(w * 0.75), accent, 26), (int(w * 0.18), int(-h * 0.30)))
    # side accent glows
    im.alpha_composite(glow(int(w * 0.55), (30, 90, 220), 30), (int(-w * 0.35), int(h * 0.45)))
    # vignette
    v = Image.new("L", (w // 4, h // 4), 0)
    vd = ImageDraw.Draw(v)
    vd.ellipse((-w * 0.18, -h * 0.12, w * 0.82 + w * 0.18, h * 0.82 + h * 0.12), fill=255)
    v = v.resize((w, h), Image.LANCZOS).filter(ImageFilter.GaussianBlur(40))
    dark = Image.new("RGBA", (w, h), (0, 0, 0, 120))
    im = Image.composite(im, Image.alpha_composite(im, dark), v)
    return im


@lru_cache(maxsize=8)
def panel_bg(w=W, h=H):
    im = base_bg(w, h).copy()
    d = ImageDraw.Draw(im)
    # faint schematic rings, top right
    d.arc((w - 360, -150, w + 190, 400), 0, 360, fill=(255, 255, 255, 8), width=2)
    d.arc((w - 440, -230, w + 270, 480), 0, 360, fill=(255, 255, 255, 6), width=2)
    return im


def finish(im, r=44):
    w, h = im.size
    mask = Image.new("L", (w, h), 0)
    ImageDraw.Draw(mask).rounded_rectangle((0, 0, w - 1, h - 1), radius=r, fill=255)
    out = Image.new("RGBA", (w, h), (0, 0, 0, 0))
    out.paste(im, (0, 0), mask)
    d = ImageDraw.Draw(out)
    d.rounded_rectangle((1, 1, w - 2, h - 2), radius=r, outline=(255, 255, 255, 22), width=2)
    d.rounded_rectangle((0, 0, w - 1, 32), radius=r, outline=None)
    # top sheen
    sheen = Image.new("RGBA", (w, 130), (0, 0, 0, 0))
    sd = ImageDraw.Draw(sheen)
    for y in range(130):
        sd.line((0, y, w, y), fill=(255, 255, 255, int(10 * (1 - y / 130))))
    out.alpha_composite(sheen, (0, 0))
    # re-mask sheen corners
    out.paste(Image.new("RGBA", (w, h), (0, 0, 0, 0)), (0, 0), Image.eval(mask, lambda v: 255 - v))
    return out


def header(im, eyebrow, right=None, dot=GREEN, page=None):
    d = ImageDraw.Draw(im)
    ring_logo(d, 78, 74, 22, BLUE, 4)
    d.text((112, 54), "LoOS", font=FB(34), fill=TEXT, anchor="la")
    if page:
        d.text((112 + d.textlength("LoOS", font=FB(34)) + 16, 66), page, font=FR(15), fill=DIM, anchor="la")
    pill(d, W - 56 - 118, 54, right or "LOCAL", GREEN, (18, 40, 33), 16, 13, 7, dot=dot)
    d.line((56, 116, W - 56, 116), fill=LINE, width=2)
    tracked(d, 56, 140, eyebrow.upper(), FS(19), BLUE_L, 5)
    return d


def frame_noise(seed, n=40):
    import random
    rnd = random.Random(seed)
    return [(rnd.randint(0, 1000), rnd.randint(0, 1250), rnd.randint(6, 40)) for _ in range(n)]
