#!/usr/bin/env python3
"""Generate LoOS promo textures: laptop screen + generic app icons."""
import os, math
from PIL import Image, ImageDraw, ImageFilter, ImageFont, ImageChops

OUT = "/tmp/opencode/loosv/tex"
os.makedirs(OUT, exist_ok=True)
FONT_DIR = "/run/media/silvan/DATA/LoOS/branding/assets/fonts"
BOLD = os.path.join(FONT_DIR, "Inter-Bold.ttf")
SEMI = os.path.join(FONT_DIR, "Inter-SemiBold.ttf")
REG = os.path.join(FONT_DIR, "Inter-Regular.ttf")

BLUE = (59, 130, 246)
BLUE_L = (147, 197, 253)
WHITE = (243, 244, 246)
MUTED = (148, 163, 184)
BG = (10, 14, 22)


def rr(d, box, r, fill=None, outline=None, width=1):
    d.rounded_rectangle(box, radius=r, fill=fill, outline=outline, width=width)


# ---------------------------------------------------------------- screen
W, H = 1152, 720
img = Image.new("RGB", (W, H), BG)
d = ImageDraw.Draw(img)
# vertical ambient gradient
for y in range(H):
    t = y / H
    c = (int(10 + 6 * t), int(14 + 9 * t), int(22 + 16 * t))
    d.line([(0, y), (W, y)], fill=c)

# soft blue glow upper-right (additive)
glow = Image.new("RGB", (W, H), (0, 0, 0))
gd = ImageDraw.Draw(glow)
gd.ellipse([W - 420, -260, W + 260, 320], fill=(26, 60, 120))
glow = glow.filter(ImageFilter.GaussianBlur(110))
img = ImageChops.add(img, glow)
# panel top bar
d = ImageDraw.Draw(img)
d.rectangle([0, 0, W, 46], fill=(14, 19, 30))
d.text((28, 14), "LoOS", font=ImageFont.truetype(BOLD, 20), fill=WHITE)
d.text((92, 17), "local only", font=ImageFont.truetype(REG, 14), fill=MUTED)
d.text((W - 118, 16), "09:41", font=ImageFont.truetype(SEMI, 15), fill=MUTED)
for i in range(3):
    x = W - 66 + i * 14
    d.ellipse([x, 19, x + 7, 26], fill=(70, 82, 100))

# desktop icon grid (left)
icons = ["term", "files", "music", "photo"]
for i, name in enumerate(icons):
    x, y = 34, 84 + i * 104
    rr(d, [x, y, x + 58, y + 58], 14, fill=(23, 32, 48), outline=(45, 60, 84), width=1)
    # glyphs
    cx, cy = x + 29, y + 29
    if name == "term":
        d.text((x + 14, y + 15), ">_", font=ImageFont.truetype(BOLD, 22), fill=BLUE_L)
    elif name == "files":
        d.polygon([(cx - 13, cy - 9), (cx - 2, cy - 9), (cx + 2, cy - 5), (cx + 13, cy - 5),
                   (cx + 13, cy + 11), (cx - 13, cy + 11)], fill=BLUE_L)
    elif name == "music":
        d.ellipse([cx - 11, cy + 2, cx - 1, cy + 11], fill=BLUE_L)
        d.rectangle([cx - 2, cy - 12, cx + 1, cy + 7], fill=BLUE_L)
        d.polygon([(cx - 2, cy - 12), (cx + 11, cy - 15), (cx + 11, cy - 8), (cx - 2, cy - 5)], fill=BLUE_L)
    else:
        d.rectangle([cx - 12, cy - 10, cx + 12, cy + 10], outline=BLUE_L, width=2)
        d.ellipse([cx - 6, cy - 5, cx - 1, cy], fill=BLUE_L)
        d.polygon([(cx - 9, cy + 8), (cx - 2, cy), (cx + 4, cy + 8)], fill=BLUE_L)

# central hero card
rr(d, [178, 118, W - 150, H - 84], 20, fill=(16, 23, 36), outline=(38, 51, 72), width=1)
# ring mark
mx, my = 310, 300
d.ellipse([mx - 78, my - 78, mx + 78, my + 78], outline=(96, 140, 210), width=15)
d.ellipse([mx - 52, my - 52, mx + 52, my + 52], fill=(20, 30, 46))
d.line([mx + 18, my - 50, mx + 50, my + 32], fill=(210, 228, 255), width=13)
d.text((mx - 52, my + 100), "LoOS", font=ImageFont.truetype(BOLD, 40), fill=WHITE)
d.text((mx - 52, my + 148), "Local only.", font=ImageFont.truetype(REG, 18), fill=BLUE_L)

# right column: privacy rows
x0 = 520
rows = [("Telemetry", "0 bytes", (110, 210, 170)),
        ("Cloud calls", "blocked", (110, 210, 170)),
        ("Apps", "your machine", (190, 200, 214)),
        ("Files", "btrfs", (190, 200, 214))]
d.text((x0, 150), "THIS MACHINE", font=ImageFont.truetype(SEMI, 15), fill=MUTED)
for i, (k, v, col) in enumerate(rows):
    y = 190 + i * 62
    d.text((x0, y), k, font=ImageFont.truetype(REG, 19), fill=(160, 172, 190))
    d.text((W - 170 - d.textlength(v, font=ImageFont.truetype(SEMI, 19)), y), v,
           font=ImageFont.truetype(SEMI, 19), fill=col)
    d.line([x0, y + 34, W - 170, y + 34], fill=(30, 41, 58))
# bottom pill
rr(d, [178, H - 60, 178 + 210, H - 24], 18, fill=(24, 40, 66))
d.text((196, H - 52), "0 telemetry  ·  100% local", font=ImageFont.truetype(SEMI, 15), fill=BLUE_L)

# subtle scanlines
px = img.load()
for y in range(H):
    if y % 3 == 0:
        for x in range(0, W, 1):
            r, g, b = px[x, y]
            px[x, y] = (max(0, r - 4), max(0, g - 4), max(0, b - 5))
img.save(os.path.join(OUT, "screen.png"))
print("screen.png", img.size)

# ---------------------------------------------------------------- icons
ICONS = {
    "terminal": ("#0E1725", "#3B82F6", "term"),
    "files":    ("#132033", "#60A5FA", "folder"),
    "music":    ("#1A1430", "#A78BFA", "music"),
    "photo":    ("#0F2229", "#34D399", "photo"),
    "game":     ("#241324", "#F472B6", "gamepad"),
    "sheet":    ("#10241B", "#4ADE80", "grid"),
    "browser":  ("#0E1D2C", "#38BDF8", "globe"),
    "code":     ("#1D1A10", "#FBBF24", "code"),
    "mail":     ("#241318", "#FB7185", "mail"),
    "settings": ("#161B26", "#94A3B8", "gear"),
}


def icon(name, bg_hex, fg_hex, glyph):
    S = 256
    im = Image.new("RGBA", (S, S), (0, 0, 0, 0))
    dd = ImageDraw.Draw(im)
    bg = tuple(int(bg_hex[i:i + 2], 16) for i in (1, 3, 5)) + (255,)
    fg = tuple(int(fg_hex[i:i + 2], 16) for i in (1, 3, 5)) + (255,)
    dd.rounded_rectangle([8, 8, S - 8, S - 8], radius=56, fill=bg,
                         outline=(255, 255, 255, 22), width=2)
    # top sheen
    sheen = Image.new("RGBA", (S, S), (0, 0, 0, 0))
    sd = ImageDraw.Draw(sheen)
    sd.rounded_rectangle([8, 8, S - 8, 118], radius=56, fill=(255, 255, 255, 12))
    im = Image.alpha_composite(im, sheen)
    dd = ImageDraw.Draw(im)
    c = S // 2
    if glyph == "term":
        dd.line([(64, 86), (104, 128), (64, 170)], fill=fg, width=16, joint="curve")
        dd.line([(120, 174), (180, 174)], fill=fg, width=16)
    elif glyph == "folder":
        dd.polygon([(58, 92), (106, 92), (122, 112), (198, 112), (198, 182), (58, 182)], fill=fg)
        dd.rectangle([58, 128, 198, 182], fill=fg)
        dd.line([(58, 140), (198, 140)], fill=(0, 0, 0, 40), width=3)
    elif glyph == "music":
        dd.ellipse([72, 150, 116, 190], fill=fg)
        dd.rectangle([108, 86, 120, 170], fill=fg)
        dd.polygon([(108, 86), (168, 72), (168, 98), (108, 112)], fill=fg)
        dd.ellipse([142, 160, 178, 192], outline=fg, width=12)
    elif glyph == "photo":
        dd.rounded_rectangle([54, 66, 202, 190], radius=16, outline=fg, width=9)
        dd.ellipse([92, 92, 122, 122], fill=fg)
        dd.polygon([(62, 186), (116, 128), (152, 170), (176, 146), (198, 186)], fill=fg)
    elif glyph == "gamepad":
        dd.rounded_rectangle([54, 96, 202, 168], radius=36, outline=fg, width=10)
        dd.line([(88, 118), (88, 146)], fill=fg, width=10)
        dd.line([(74, 132), (102, 132)], fill=fg, width=10)
        dd.ellipse([152, 120, 168, 136], fill=fg)
        dd.ellipse([172, 140, 188, 156], fill=fg)
    elif glyph == "grid":
        for i in range(3):
            for j in range(3):
                dd.rounded_rectangle([64 + i * 46, 88 + j * 38, 98 + i * 46, 114 + j * 38],
                                     radius=5, fill=fg if (i + j) % 2 == 0 else (255, 255, 255, 60))
    elif glyph == "globe":
        dd.ellipse([62, 62, 194, 194], outline=fg, width=9)
        dd.ellipse([104, 62, 152, 194], outline=fg, width=8)
        dd.line([(62, 128), (194, 128)], fill=fg, width=8)
    elif glyph == "code":
        dd.line([(100, 82), (66, 128), (100, 174)], fill=fg, width=14, joint="curve")
        dd.line([(156, 82), (190, 128), (156, 174)], fill=fg, width=14, joint="curve")
        dd.line([(140, 74), (116, 182)], fill=fg, width=12)
    elif glyph == "mail":
        dd.rounded_rectangle([52, 78, 204, 178], radius=16, outline=fg, width=9)
        dd.line([(56, 86), (128, 136), (200, 86)], fill=fg, width=9, joint="curve")
    elif glyph == "gear":
        inner = Image.new("RGBA", (S, S), (0, 0, 0, 0))
        idr = ImageDraw.Draw(inner)
        for k in range(8):
            a = k * math.pi / 4
            x = c + math.cos(a) * 52
            y = c + math.sin(a) * 52
            idr.rounded_rectangle([x - 12, y - 12, x + 12, y + 12], radius=6, fill=fg)
        im = Image.alpha_composite(im, inner)
        dd = ImageDraw.Draw(im)
        dd.ellipse([c - 48, c - 48, c + 48, c + 48], outline=fg, width=14)
        dd.ellipse([c - 16, c - 16, c + 16, c + 16], fill=fg)
    im.save(os.path.join(OUT, f"app_{name}.png"))


for name, (bg, fg, glyph) in ICONS.items():
    icon(name, bg, fg, glyph)
print("icons", len(ICONS))
