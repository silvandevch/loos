#!/usr/bin/env python3
"""Generate all animated LoOS UI clips as PNG sequences."""
import math, os, random, sys
from PIL import Image, ImageDraw, ImageFilter, ImageFont
from ui_lib import *

ROOT = "/tmp/opencode/loosv"
OUT = os.path.join(ROOT, "ui")

APPS = [
    ("Ps", "Photoshop", (49, 168, 255)), ("St", "Steam", (102, 192, 244)),
    ("Bl", "Blender", (234, 118, 0)), ("W", "Word", (43, 87, 154)),
    ("X", "Excel", (33, 115, 70)), ("Sp", "Spotify", (29, 185, 84)),
    ("D", "Discord", (88, 101, 242)), ("OBS", "OBS Studio", (120, 120, 128)),
    ("F", "Figma", (242, 78, 30)), ("VS", "VS Code", (0, 122, 204)),
    ("C", "Chrome", (66, 133, 244)), ("Pr", "Premiere", (153, 102, 255)),
]

FILES = ["hero.blend", "shot_01.png", "audio.wav", "notes.md", "render.mp4", "assets"]


def chip(d, x, y, label, color=BLUE, fg=None, size=17, bg=None):
    f = FS(size)
    tw = d.textlength(label, font=f)
    w = tw + 24
    d.rounded_rectangle((x, y, x + w, y + size + 16), radius=7,
                        fill=bg or mix((18, 24, 36), color, 0.18), outline=mix((18, 24, 36), color, 0.5), width=1)
    d.text((x + 12, y + 8), label, font=f, fill=fg or color, anchor="la")
    return w


def stat_block(im, x, y, label, value, color=TEXT, size=100, sub=None, align="left"):
    d = ImageDraw.Draw(im)
    tracked(d, x, y, label.upper(), FS(17), DIM, 4)
    f = FB(size)
    tw = d.textlength(value, font=f)
    tx = x if align == "left" else x - tw / 2
    d.text((tx, y + 28), value, font=f, fill=color, anchor="la")
    if sub:
        d.text((tx, y + 34 + size), sub, font=FR(18), fill=DIM, anchor="la")
    return tw


# --------------------------------------------------------------------------- sync (hook screen)
def clip_sync(i, n=168):
    w, h = 1280, 800
    im = base_bg(w, h).copy()
    d = ImageDraw.Draw(im)
    p = i / (n - 1)
    # top bar
    ring_logo(d, 62, 58, 18, BLUE, 3)
    d.text((90, 40), "CLOUD SYNC", font=FB(28), fill=TEXT, anchor="la")
    pill(d, 1010, 42, "LIVE", RED, (49, 18, 22), 16, 12, 7, dot=RED)
    d.line((44, 92, w - 44, 92), fill=LINE, width=2)

    # counter
    val = 0.02 + 4.70 * ease_out(p * 1.08, 1.7)
    if i > 150:
        val += random.uniform(-0.05, 0.05)
    tracked(d, 56, 130, "DATA OUT", FS(18), RED, 5)
    d.text((50, 168), fmt_gb(val), font=FB(108), fill=(255, 150, 148), anchor="la")
    d.text((56, 300), "this session · 12 min · 41 apps", font=FR(19), fill=MUTED, anchor="la")

    # upload rows
    rows = [("Documents", 0.42, "2.1 GB"), ("Photos", 0.31, "1.4 GB"),
            ("Keystrokes", 0.18, "612 MB"), ("Location", 0.09, "404 MB")]
    cy = 130
    for k, (nm, frac, sz) in enumerate(rows):
        d.rounded_rectangle((668, cy, 1236, cy + 82), radius=14, fill=CARD, outline=LINE, width=2)
        d.text((694, cy + 14), nm, font=FS(20), fill=TEXT, anchor="la")
        d.text((1212, cy + 14), sz, font=FR(16), fill=MUTED, anchor="ra")
        bar(d, (694, cy + 48, 1208, cy + 58), clamp(p * 1.5 - k * 0.18), RED, (36, 24, 30), 5)
        cy += 92

    # graph
    gx0, gy0, gx1, gy1 = 56, 356, 1236, 590
    d.rounded_rectangle((gx0, gy0, gx1, gy1), radius=18, fill=(13, 17, 26), outline=LINE, width=2)
    d.text((gx0 + 22, gy0 + 16), "UPLOAD RATE", font=FS(15), fill=DIM, anchor="la")
    d.text((gx1 - 22, gy0 + 12), "3.4 MB/s", font=FB(22), fill=RED, anchor="ra")
    pts = []
    for k in range(60):
        x = gx0 + 24 + (gx1 - gx0 - 48) * k / 59
        base = gy1 - 34 - (gy1 - gy0 - 70) * (0.10 + 0.72 * (k / 59))
        noise = math.sin(k * 0.9 + i * 0.5) * 7 + math.sin(k * 0.23 + i * 0.13) * 5
        pts.append((x, base + noise))
    d.line(pts, fill=RED, width=4, joint="curve")
    for k in range(0, 59, 3):
        d.polygon([pts[k], pts[k + 1], (pts[k + 1][0], gy1 - 16), (pts[k][0], gy1 - 16)],
                  fill=(38, 20, 26))
    d.line(pts, fill=RED, width=4, joint="curve")

    # warning
    d.rounded_rectangle((56, 618, 1236, 700), radius=14, fill=(48, 19, 24), outline=(120, 45, 52), width=2)
    d.polygon([(84, 672), (98, 646), (112, 672)], fill=RED)
    d.text((100, 664), "!", font=FB(17), fill=(30, 8, 10), anchor="mm")
    d.text((130, 646), "TELEMETRY ENABLED", font=FB(21), fill=(255, 160, 158), anchor="la")
    d.text((330, 649), "— nothing stays on this device", font=FR(19), fill=(200, 130, 132), anchor="la")

    # footer ticks
    d.text((56, 726), "sync.os.vendor  ·  ads.tracker.net  ·  cloud.io", font=FM(16), fill=(120, 70, 74), anchor="la")
    d.text((1224, 726), "ENCRYPTED · TRUST US", font=FS(14), fill=(120, 70, 74), anchor="ra")

    # glitch at end
    if i > n - 24:
        t = (i - (n - 24)) / 24
        arr = im.copy()
        r, g, b, a = arr.split()
        sh = int(3 + 9 * t)
        arr = Image.merge("RGBA", (r.transform(r.size, Image.AFFINE, (1, 0, sh, 0, 1, 0)),
                                   g, b.transform(b.size, Image.AFFINE, (1, 0, -sh, 0, 1, 0)), a))
        d2 = ImageDraw.Draw(arr)
        for _ in range(int(4 + 10 * t)):
            yy = random.randint(0, h - 20)
            hh = random.randint(3, 18)
            dx = random.randint(-40, 40)
            strip = arr.crop((0, yy, w, yy + hh)).transform((w, hh), Image.AFFINE, (1, 0, dx, 0, 1, 0))
            arr.paste(strip, (0, yy))
            d2.rectangle((0, yy, w, yy + hh), fill=(255, 40, 40, int(20 + 40 * t)))
        im = arr
    return finish(im)


# --------------------------------------------------------------------------- boot
def clip_boot(i, n=50):
    w, h = 1280, 800
    im = Image.new("RGBA", (w, h), (3, 5, 9, 255))
    d = ImageDraw.Draw(im)
    cx, cy = w / 2, h / 2 - 40
    prog = ease_out(clamp(i / 26), 2)
    paste_glow(im, cx, cy, 190, BLUE, 60)
    d = ImageDraw.Draw(im)
    # ring draws
    r = 96
    d.arc((cx - r, cy - r, cx + r, cy + r), -90, -90 + 360 * prog, fill=BLUE, width=9)
    # slash grows
    if i > 12:
        sp = ease_out((i - 12) / 16, 2)
        d.line((cx - r * 0.9 * sp, cy + r * 0.9 * sp, cx + r * 0.9 * sp, cy - r * 0.9 * sp),
               fill=WHITE, width=9)
    if i > 24:
        t = ease_out((i - 24) / 14, 2)
        f = FB(62)
        tw = d.textlength("LoOS", font=f)
        d.text((cx - tw / 2, cy + 118), "LoOS", font=f, fill=mix((8, 10, 14), TEXT, t), anchor="la")
    if i > 30:
        t = ease_out((i - 30) / 12, 2)
        tracked(d, cx - 74, cy + 200, "LOCAL ONLY.", FS(16), mix((6, 8, 12), BLUE_L, t), 6)
    if i > 20:
        d.rectangle((cx - 90, cy + 246, cx - 90 + 180 * prog, cy + 248), fill=(30, 60, 110))
    return im


# --------------------------------------------------------------------------- desktop (hero screen)
def make_desktop():
    w, h = 1280, 800
    im = Image.new("RGBA", (w, h), (6, 9, 16, 255))
    # wallpaper radial
    for k in range(16):
        rr = 900 - k * 52
        col = mix((11, 26, 55), (5, 8, 15), k / 15)
        ImageDraw.Draw(im).ellipse((w / 2 - rr, h * 0.62 - rr * 0.72, w / 2 + rr, h * 0.62 + rr * 0.72), fill=(*col, 255))
    im = im.filter(ImageFilter.GaussianBlur(3))
    d = ImageDraw.Draw(im)
    paste_glow(im, w * 0.5, h * 0.58, 300, (30, 90, 220), 55)
    d = ImageDraw.Draw(im)
    # big soft rings
    for rr, al in [(330, 26), (430, 16), (540, 9)]:
        d.arc((w / 2 - rr, h * 0.60 - rr, w / 2 + rr, h * 0.60 + rr), 0, 360, fill=(90, 150, 255, al), width=2)

    # top bar
    d.rectangle((0, 0, w, 44), fill=(5, 8, 14, 235))
    ring_logo(d, 32, 22, 11, BLUE, 2)
    d.text((52, 12), "LoOS", font=FB(17), fill=TEXT, anchor="la")
    d.text((104, 14), "Local only.", font=FR(13), fill=MUTED, anchor="la")
    d.text((w - 118, 13), "09:41  Mon", font=FS(14), fill=(210, 218, 232), anchor="la")
    d.ellipse((w - 34, 16, w - 22, 28), fill=GREEN)

    # clock widget
    d.text((90, 120), "09:41", font=FB(96), fill=(238, 244, 255), anchor="la")
    d.text((94, 228), "Monday, November 30", font=FR(18), fill=(150, 168, 196), anchor="la")

    # local widget
    d.rounded_rectangle((90, 300, 420, 460), radius=20, fill=(12, 18, 30, 230), outline=(30, 44, 66), width=2)
    ring_logo(d, 130, 340, 15, BLUE, 3)
    d.text((156, 324), "PRIVACY", font=FS(14), fill=BLUE_L, anchor="la")
    d.text((120, 366), "0 B", font=FB(52), fill=WHITE, anchor="la")
    d.text((122, 424), "outbound today", font=FR(15), fill=MUTED, anchor="la")

    d.rounded_rectangle((440, 300, 770, 460), radius=20, fill=(12, 18, 30, 230), outline=(30, 44, 66), width=2)
    d.text((470, 320), "SNAPSHOTS", font=FS(14), fill=GREEN, anchor="la")
    d.text((468, 352), "3", font=FB(52), fill=WHITE, anchor="la")
    d.text((470, 424), "restore points ready", font=FR(15), fill=MUTED, anchor="la")

    # dock
    dock = APPS[:8]
    dw = 78
    total = len(dock) * dw + (len(dock) - 1) * 14
    x = (w - total) / 2
    y = h - 108
    d.rounded_rectangle((x - 18, y - 14, x + total + 18, y + 78), radius=24, fill=(9, 13, 22, 225),
                        outline=(34, 46, 64), width=2)
    for k, (mono, name, col) in enumerate(dock):
        xx = x + k * (dw + 14)
        d.rounded_rectangle((xx, y, xx + dw, y + 64), radius=16, fill=mix((18, 24, 36), col, 0.12), outline=mix((30, 40, 56), col, 0.4), width=2)
        d.text((xx + dw / 2, y + 32), mono, font=FB(26 if len(mono) < 3 else 18), fill=col, anchor="mm")
    return finish(im, 28)


# --------------------------------------------------------------------------- p1 telemetry
def clip_telemetry(i, n=169):
    im = panel_bg().copy()
    d = header(im, "SYSTEM / TELEMETRY", "LOCAL", page="01")

    f = i
    # big stat
    off = smooth((f - 36) / 10)
    val = 4.72 * (1 - ease_out(clamp((f - 44) / 30), 2.2))
    if f < 30:
        txt = "4.72 GB"
    elif f < 44:
        rnd = random.Random(f // 2)
        txt = f"{rnd.randint(2, 7)}.{rnd.randint(10, 99)} GB"
    else:
        txt = fmt_gb(val) if val > 0.02 else "0 B"
    col = mix((255, 130, 128), WHITE, smooth((f - 56) / 24))

    tracked(d, 56, 176, "OUTBOUND DATA · THIS SESSION", FS(18), DIM, 4)
    fbig = FB(148)
    d.text((52, 206), txt, font=fbig, fill=col, anchor="la")
    # status pill next to number
    if f > 34:
        sx = 56 + d.textlength(txt, font=fbig) + 18
        if sx < 760:
            if off < 1:
                pill(d, sx, 250, "CUTTING", AMBER, (44, 34, 14), 17, 13, 8, dot=AMBER)
            else:
                pill(d, sx, 250, "0 TRACKERS", GREEN, (16, 40, 31), 17, 13, 8, dot=GREEN)

    # toggle card
    y = 400
    d.rounded_rectangle((56, y, W - 56, y + 104), radius=20, fill=CARD, outline=LINE, width=2)
    d.text((86, y + 20), "OUTBOUND TELEMETRY", font=FS(23), fill=TEXT, anchor="la")
    d.text((86, y + 56), "send usage, files and searches to the mothership", font=FR(16), fill=MUTED, anchor="la")
    switch(d, W - 56 - 118, y + 26, 92, 52, 1 - off, BLUE)
    d.text((W - 56 - 128, y + 40), "ON" if off < 0.5 else "OFF", font=FS(15),
           fill=RED if off < 0.5 else GREEN, anchor="ra")

    # graph card
    gy = 530
    d.rounded_rectangle((56, gy, W - 56, gy + 250), radius=20, fill=(13, 18, 27), outline=LINE, width=2)
    d.text((80, gy + 16), "DATA LEAVING THIS MACHINE", font=FS(14), fill=DIM, anchor="la")
    d.text((W - 80, gy + 12), "LAST 60S", font=FR(13), fill=FAINT, anchor="ra")
    pts = []
    flat = smooth((f - 44) / 22)
    for k in range(64):
        x = 84 + (W - 168) * k / 63
        rise = 0.12 + 0.74 * (k / 63)
        ny = 0.05 * math.sin(k * 0.8 + i * 0.6) + 0.03 * math.sin(k * 0.19 + i * 0.21)
        v = lerp(rise + ny, 0.02, flat)
        pts.append((x, gy + 220 - v * 150))
    if f > 6:
        d.polygon(pts + [(pts[-1][0], gy + 226), (pts[0][0], gy + 226)],
                  fill=(24, 20, 30) if off < 0.5 else (12, 28, 34))
        d.line(pts, fill=lerp_col(RED, GREEN, flat), width=5, joint="curve")
    if flat > 0.9:
        d.text((W - 84, gy + 196), "FLATLINE", font=FS(14), fill=GREEN, anchor="ra")

    # endpoints
    eps = [("telemetry.os.vendor", "2.1 GB"), ("ads.tracker.net", "1.4 GB"),
           ("sync.cloud.io", "1.2 GB")]
    ey = 804
    for k, (host, sz) in enumerate(eps):
        yy = ey + k * 52
        killed = f > 58 + k * 7
        d.text((64, yy), "●", font=FR(12), fill=RED if not killed else (40, 60, 52), anchor="la")
        d.text((86, yy - 4), host, font=FM(18), fill=TEXT if not killed else (70, 86, 96), anchor="la")
        d.text((W - 64, yy - 4), sz, font=FM(16), fill=MUTED if not killed else (60, 74, 84), anchor="ra")
        if killed:
            wlen = d.textlength(host, font=FM(18))
            progress = ease_out((f - (58 + k * 7)) / 8, 2)
            d.line((86, yy + 6, 86 + wlen * progress, yy + 6), fill=RED, width=3)
            d.text((W - 124, yy - 4), "BLOCKED", font=FS(13), fill=GREEN, anchor="ra")
        d.line((56, yy + 34, W - 56, yy + 34), fill=(22, 29, 42), width=1)

    # stat chips
    cy = 1000
    labels = [("TRACKERS", "0"), ("ACCOUNTS", "0"), ("CLOUD", "NONE")]
    cw = (W - 112 - 32) / 3
    for k, (lab, v) in enumerate(labels):
        t = ease_out(clamp((f - 86 - k * 6) / 14), 2)
        if t <= 0:
            continue
        x = 56 + k * (cw + 16)
        d.rounded_rectangle((x, cy + (1 - t) * 18, x + cw, cy + 118 + (1 - t) * 18), radius=18,
                            fill=CARD, outline=LINE, width=2)
        d.text((x + 20, cy + 16 + (1 - t) * 18), lab, font=FS(14), fill=DIM, anchor="la")
        d.text((x + 18, cy + 42 + (1 - t) * 18), v, font=FB(44), fill=GREEN if t > 0.6 else MUTED, anchor="la")

    # footer
    if f > 120:
        t = ease_out((f - 120) / 16, 2)
        d.rounded_rectangle((56, 1150, W - 56, 1204), radius=12,
                            fill=mix((10, 14, 22), (15, 38, 31), t), outline=mix(LINE, (30, 80, 62), t), width=2)
        check(d, 84, 1177, 18, GREEN)
        tracked(d, 106, 1167, "NOTHING LEAVES THIS MACHINE", FS(17), mix(DIM, GREEN, t), 3)
    return finish(im)


# --------------------------------------------------------------------------- p2 apps
def clip_apps(i, n=169):
    im = panel_bg().copy()
    d = header(im, "SYSTEM / APPLICATIONS", "12 NATIVE", page="02")
    f = i

    tracked(d, 56, 164, "WINDOWS APPS", FS(16), DIM, 4)
    d.text((52, 186), "Full speed. No VM.", font=FB(52), fill=TEXT, anchor="la")
    d.text((56, 246), "your .exe files, running on metal", font=FR(19), fill=MUTED, anchor="la")

    # grid
    gx, gy = 218, 300
    tw, gap = 176, 18
    step = tw + gap
    expand = ease_out(clamp((f - 96) / 20), 2)
    dim = 1 - 0.82 * expand

    overlay = None
    if expand > 0:
        overlay = Image.new("RGBA", im.size, (3, 5, 9, int(210 * expand)))
        im.alpha_composite(overlay)
        d = ImageDraw.Draw(im)

    for k, (mono, name, col) in enumerate(APPS):
        col_i, row = k % 3, k // 3
        t = spring(clamp((f - 6 - k * 4) / 16))
        if t <= 0.01:
            continue
        s = 0.55 + 0.45 * t
        cx = gx + col_i * step + tw / 2
        cy = gy + row * (tw + 20) + tw / 2
        cw = tw * s
        alpha = clamp(t * 1.4)
        fillc = mix((9, 13, 20), CARD2, alpha)
        if expand > 0:
            fillc = mix(fillc, (10, 14, 22), expand)
        box = (cx - cw / 2, cy - cw / 2, cx + cw / 2, cy + cw / 2)
        d.rounded_rectangle(box, radius=32 * s, fill=fillc, outline=mix((26, 34, 48), col, 0.45 * alpha), width=2)
        if k == 0 and expand > 0:
            continue
        d.text((cx, cy - 10 * s), mono, font=FB(int(50 * s) if len(mono) < 3 else int(30 * s)),
               fill=mix((20, 26, 38), col, alpha), anchor="mm")
        d.text((cx, cy + 40 * s), name, font=FS(int(14 * s)), fill=mix((20, 26, 38), MUTED, alpha), anchor="mm")
        if t > 0.85:
            bw = 58
            d.rounded_rectangle((cx - bw / 2, cy - cw / 2 + 10, cx + bw / 2, cy - cw / 2 + 30),
                                radius=6, fill=(13, 32, 27))
            d.text((cx, cy - cw / 2 + 15), "NATIVE", font=FS(9), fill=GREEN, anchor="ma")

    # bottom claim
    if expand < 0.5:
        a = clamp((f - 90) / 12) * (1 - expand)
        tracked(d, 56, 1150, "NO VIRTUAL MACHINE  ·  NO TRANSLATION LAYER", FS(16), mix((20, 26, 38), BLUE_L, a), 3)

    # expanded Photoshop window
    if expand > 0.02:
        wx0, wy0, wx1, wy1 = 76, 300, 924, 1090
        s = 0.9 + 0.1 * expand
        cx, cy = (wx0 + wx1) / 2, (wy0 + wy1) / 2
        box = (cx - (wx1 - wx0) * s / 2, cy - (wy1 - wy0) * s / 2,
               cx + (wx1 - wx0) * s / 2, cy + (wy1 - wy0) * s / 2)
        s0 = shadow(int(box[2] - box[0]), int(box[3] - box[1]), 24, 30, 200)
        im.alpha_composite(s0, (int(box[0] - 60), int(box[1] - 56)))
        d = ImageDraw.Draw(im)
        d.rounded_rectangle(box, radius=22, fill=(20, 24, 33), outline=(52, 60, 78), width=2)
        tb = box[1] + 44
        d.rounded_rectangle((box[0], box[1], box[2], tb), radius=22, fill=(28, 33, 44))
        d.rectangle((box[0], tb - 22, box[2], tb), fill=(28, 33, 44))
        for k, cc in enumerate([(255, 95, 86), (255, 189, 46), (39, 201, 63)]):
            d.ellipse((box[0] + 18 + k * 20, box[1] + 16, box[0] + 32 + k * 20, box[1] + 30), fill=cc)
        d.text((box[0] + 90, box[1] + 12), "Photoshop — native", font=FS(16), fill=(200, 208, 222), anchor="la")
        d.text((box[2] - 150, box[1] + 12), "0 ms translation", font=FR(13), fill=GREEN, anchor="la")
        # canvas
        cv = (box[0] + 76, tb + 22, box[2] - 210, box[3] - 44)
        d.rectangle(cv, fill=(24, 27, 34))
        # branded poster canvas
        art = Image.new("RGBA", (int(cv[2] - cv[0]), int(cv[3] - cv[1])), (8, 12, 20, 255))
        ad = ImageDraw.Draw(art)
        aw, ah = art.size
        for yy in range(ah):
            cc = mix((18, 40, 78), (5, 8, 15), smooth(yy / ah))
            ad.line((0, yy, aw, yy), fill=cc)
        ad.arc((aw/2-150, ah*0.20-150, aw/2+150, ah*0.20+150), 0, 360, fill=(59,130,246,180), width=7)
        ad.line((aw/2-106, ah*0.20+106, aw/2+106, ah*0.20-106), fill=(240,246,255,220), width=7)
        ad.text((aw/2, ah*0.52), "LOCAL", font=FB(46), fill=(240,246,255), anchor="ma")
        ad.text((aw/2, ah*0.52+58), "ONLY.", font=FB(46), fill=(59,130,246), anchor="ma")
        ad.text((aw/2, ah*0.52+126), "NO CLOUD. NO TRACKING.", font=FS(13), fill=(150,170,200), anchor="ma")
        ad.rectangle((0, ah-52, aw, ah), fill=(4,6,10,230))
        ad.text((18, ah-38), "shot_01.png", font=FM(14), fill=(190,200,215))
        ad.text((aw-18, ah-38), "RGB · 100%", font=FM(13), fill=(100,115,135), anchor="ra")
        art = art.filter(ImageFilter.GaussianBlur(0.6))
        art = art.filter(ImageFilter.GaussianBlur(6))
        im.paste(art, (int(cv[0]), int(cv[1])))
        d = ImageDraw.Draw(im)
        d.rectangle(cv, outline=(60, 70, 90), width=2)
        # side panel
        px = box[2] - 196
        d.rectangle((px, tb + 22, box[2] - 14, box[3] - 44), fill=(24, 28, 38))
        d.text((px + 14, tb + 32), "Layers", font=FS(14), fill=(180, 190, 206), anchor="la")
        for k, (nm, cc) in enumerate([("Artwork", BLUE), ("Glow", CYAN), ("Text", (230, 236, 248))]):
            yy = tb + 64 + k * 44
            d.rectangle((px + 12, yy, px + 150, yy + 32), fill=(33, 39, 52))
            d.ellipse((px + 20, yy + 10, px + 32, yy + 22), fill=cc)
            d.text((px + 42, yy + 8), nm, font=FR(13), fill=(190, 198, 214), anchor="la")
        # toolbar
        d.rectangle((box[0], tb, box[0] + 62, box[3]), fill=(28, 33, 44))
        for k in range(6):
            d.rounded_rectangle((box[0] + 16, tb + 20 + k * 44, box[0] + 46, tb + 50 + k * 44), radius=7,
                                fill=(44, 52, 68))
        d.text((box[0] + 10, box[3] - 30), "100%", font=FR(11), fill=DIM, anchor="la")

    # big native badge
    if f > 140:
        t = ease_out((f - 140) / 14, 2)
        pw = 300
        x = (W - pw) / 2
        d.rounded_rectangle((x, 1116, x + pw, 1176), radius=30, fill=mix((10, 14, 22), (15, 40, 31), t),
                            outline=mix(LINE, (36, 96, 74), t), width=2)
        check(d, x + 34, 1146, 18, GREEN)
        d.text((x + 60, 1136), "12 / 12 RUN NATIVE", font=FS(18), fill=mix(DIM, GREEN, t), anchor="la")
    return finish(im)


# --------------------------------------------------------------------------- p3 packages
def clip_packages(i, n=169):
    im = panel_bg().copy()
    d = header(im, "SYSTEM / PACKAGES", "LOCAL", page="03")
    f = i
    tracked(d, 56, 164, "PACKAGE MANAGER", FS(16), DIM, 4)
    d.text((52, 186), "One command.", font=FB(52), fill=TEXT, anchor="la")
    d.text((56, 246), "anything you need, installed in seconds", font=FR(19), fill=MUTED, anchor="la")

    # terminal window
    tx0, ty0, tx1, ty1 = 56, 300, 944, 1000
    s0 = shadow(tx1 - tx0, ty1 - ty0, 24, 28, 180)
    im.alpha_composite(s0, (tx0 - 56, ty0 - 52))
    d = ImageDraw.Draw(im)
    d.rounded_rectangle((tx0, ty0, tx1, ty1), radius=22, fill=(5, 8, 13), outline=(32, 41, 55), width=2)
    d.rounded_rectangle((tx0, ty0, tx1, ty0 + 52), radius=22, fill=(14, 19, 28))
    d.rectangle((tx0, ty0 + 30, tx1, ty0 + 52), fill=(14, 19, 28))
    for k, cc in enumerate([(255, 95, 86), (255, 189, 46), (39, 201, 63)]):
        d.ellipse((tx0 + 20 + k * 22, ty0 + 19, tx0 + 34 + k * 22, ty0 + 33), fill=cc)
    d.text((tx0 + 100, ty0 + 16), "loos — zsh", font=FM(15), fill=(140, 150, 166), anchor="la")
    pill(d, tx1 - 104, ty0 + 12, "LOCAL", GREEN, (14, 32, 27), 12, 10, 5, dot=GREEN)

    mono = FM(24)
    x, y = tx0 + 30, ty0 + 84
    lh = 46

    def line(s, color=TEXT, dy=0):
        nonlocal y
        d.text((x, y + dy), s, font=mono, fill=color, anchor="la")
        y += lh

    # command typing
    cmd = "loos install blender"
    typed = clamp((f - 8) / 3.2, 0, len(cmd))
    cursor = "_" if (f // 8) % 2 == 0 else " "
    if f >= 8:
        s = cmd[:int(typed)]
        prompt = "loos@local ~ % "
        d.text((x, y), prompt, font=mono, fill=GREEN, anchor="la")
        pw = d.textlength(prompt, font=mono)
        d.text((x + pw, y), s + (cursor if f < 56 else ""), font=mono, fill=WHITE, anchor="la")
        y += lh

    if f > 52:
        dots = "." * (1 + (f // 6) % 3)
        line(f"→ resolving dependencies{dots}", (130, 144, 162))
    if f > 62:
        sz = int(120 * clamp((f - 62) / 46))
        line(f"  {sz} / 120 packages", (110, 124, 142))
        bar(d, (x + 4, y - 6, x + 420, y + 8), (f - 62) / 46, BLUE, (22, 30, 42), 5)
        pct = int(100 * clamp((f - 62) / 46))
        d.text((x + 438, y - 14), f"{pct}%", font=FM(18), fill=BLUE_L, anchor="la")
        y += lh + 8
    if f > 110:
        line("✓ blender 4.5.2  ·  1.2 GB  ·  6.2s", GREEN)
        line("  → installed to ~/.loos/pkg  ·  signed", (90, 120, 110))
    if f > 120:
        line("  → 0 cloud calls  ·  0 accounts", (90, 120, 110))
        # speed watermark
        t = ease_out((f - 120) / 16, 2)
        d.text((912, 940), "6.2s", font=FB(64), fill=mix((8, 11, 18), (28, 44, 70), t), anchor="ra")
    if f > 128:
        line("loos@local ~ % loos install steam", (200, 208, 220))
    if f > 140:
        line("✓ steam  ·  cached locally  ·  0.4s", GREEN)
    if f > 152:
        d.text((x, y), "loos@local ~ %" + (cursor if (f // 8) % 2 == 0 else ""), font=mono, fill=GREEN, anchor="la")

    if f > 142:
        t = ease_out((f - 142) / 14, 2)
        d.rounded_rectangle((x, 872, 914, 936), radius=12, fill=(9, 14, 22), outline=(26, 36, 50), width=1)
        d.text((x + 18, 884), "INSTALLED LOCALLY", font=FS(12), fill=DIM, anchor="la")
        pk = [("blender 4.5.2", GREEN), ("ffmpeg 7.1", BLUE_L), ("python 3.13", BLUE_L), ("+117 more", MUTED)]
        cx2 = x + 18
        for nm, cc in pk:
            wpx = d.textlength(nm, font=FM(14)) + 22
            d.rounded_rectangle((cx2, 906, cx2 + wpx, 930), radius=6, fill=(16, 23, 34), outline=mix((16,23,34), cc, t*0.5), width=1)
            d.text((cx2 + 11, 909), nm, font=FM(14), fill=mix(DIM, cc, t), anchor="la")
            cx2 += wpx + 8

    # bottom stats
    cy = 1036
    labels = ["SANDBOXED", "SIGNED", "ROLLBACK READY"]
    cw = (W - 112 - 32) / 3
    for k, lab in enumerate(labels):
        t = ease_out(clamp((f - 118 - k * 8) / 14), 2)
        if t <= 0.01:
            continue
        x2 = 56 + k * (cw + 16)
        d.rounded_rectangle((x2, cy + (1 - t) * 16, x2 + cw, cy + 86 + (1 - t) * 16), radius=16,
                            fill=CARD, outline=LINE, width=2)
        check(d, x2 + 28, cy + 43 + (1 - t) * 16, 15, GREEN)
        d.text((x2 + 50, cy + 30 + (1 - t) * 16), lab, font=FS(15), fill=mix(DIM, TEXT, t), anchor="la")

    tracked(d, 56, 1150, "EVERY PACKAGE. ONE COMMAND. ZERO CLOUD.", FS(16), BLUE_L, 3)
    return finish(im)


# --------------------------------------------------------------------------- p4 snapshots
def clip_snapshots(i, n=169):
    im = panel_bg().copy()
    d = header(im, "SYSTEM / SNAPSHOTS", "ON", page="04")
    f = i
    tracked(d, 56, 160, "SNAPSHOTS", FS(16), DIM, 4)
    d.text((52, 182), "Undo anything.", font=FB(52), fill=TEXT, anchor="la")
    d.text((56, 242), "whole-system restore points, taken automatically", font=FR(18), fill=MUTED, anchor="la")

    # file window
    wx0, wy0, wx1, wy1 = 56, 292, 944, 858
    s0 = shadow(wx1 - wx0, wy1 - wy0, 22, 26, 170)
    im.alpha_composite(s0, (wx0 - 50, wy0 - 46))
    d = ImageDraw.Draw(im)
    d.rounded_rectangle((wx0, wy0, wx1, wy1), radius=20, fill=(11, 16, 25), outline=(34, 44, 60), width=2)
    # sidebar
    d.rounded_rectangle((wx0, wy0, wx0 + 190, wy1), radius=20, fill=(14, 20, 31))
    d.rectangle((wx0 + 160, wy0, wx0 + 190, wy1), fill=(14, 20, 31))
    d.text((wx0 + 24, wy0 + 20), "FILES", font=FS(13), fill=DIM, anchor="la")
    for k, nm in enumerate(["Home", "Projects", "Downloads", "Pictures", "Trash"]):
        yy = wy0 + 52 + k * 42
        if k == 1:
            d.rounded_rectangle((wx0 + 12, yy - 4, wx0 + 178, yy + 28), radius=8, fill=(22, 31, 46))
        d.text((wx0 + 28, yy), nm, font=FR(15), fill=TEXT if k == 1 else MUTED, anchor="la")
    # header
    d.text((wx0 + 220, wy0 + 26), "home / project_final", font=FS(15), fill=(180, 190, 206), anchor="la")
    pill(d, wx1 - 154, wy0 + 18, "LOCAL DISK", BLUE, (17, 26, 44), 12, 10, 5, dot=BLUE)
    d.line((wx0 + 210, wy0 + 62, wx1 - 16, wy0 + 62), fill=(28, 37, 51), width=1)

    # files
    fx, fy = wx0 + 222, wy0 + 84
    cw, ch, gap = 196, 136, 18
    killed = f > 58
    for k, nm in enumerate(FILES):
        col, row = k % 3, k // 3
        if f <= 108:
            gone = clamp((f - 58 - k * 5) / 6)
        else:
            gone = 1 - clamp((f - 110 - k * 3) / 8)
        if gone >= 1:
            continue
        t = spring(clamp((f - 10 - k * 3) / 14))
        if t <= 0.01:
            continue
        if f > 108:
            t = max(t, spring(clamp((f - 108 - k * 4) / 12)))
        s = (0.4 + 0.6 * t) * (1 - gone)
        cx = fx + col * (cw + gap) + cw / 2
        cy = fy + row * (ch + gap) + ch / 2
        w2, h2 = cw * s, ch * s
        bbox = (cx - w2 / 2, cy - h2 / 2, cx + w2 / 2, cy + h2 / 2)
        restored = f > 108
        d.rounded_rectangle(bbox, radius=12, fill=(18, 24, 36), outline=(30, 40, 55) if not restored else (40, 110, 84), width=2)
        d.rounded_rectangle((bbox[0] + 14, bbox[1] + 16, bbox[0] + 48, bbox[1] + 50), radius=7,
                            fill=mix((26, 34, 50), BLUE, 0.5))
        d.text((bbox[0] + 14, bbox[1] + 62), nm, font=FR(int(14 * s) + 1), fill=(190, 198, 214), anchor="la")
        d.text((bbox[0] + 14, bbox[1] + 86), "12 MB" if k % 2 else "4 MB", font=FR(int(11 * s) + 1), fill=DIM, anchor="la")

    # deletion overlay
    if 58 < f < 112:
        a = clamp((f - 58) / 6) * (1 - clamp((f - 100) / 8))
        ov = Image.new("RGBA", im.size, (30, 6, 8, int(70 * a)))
        im.alpha_composite(ov)
        d = ImageDraw.Draw(im)
        cx, cy = (wx0 + wx1) / 2 + 40, (wy0 + wy1) / 2
        d.text((cx, cy - 30), "6 FILES DELETED", font=FB(46), fill=(255, 120, 118) if a > 0.5 else TEXT, anchor="mm")
        d.text((cx, cy + 26), "rm -rf ./project_final", font=FM(20), fill=(210, 150, 150), anchor="mm")

    # restored toast
    if f > 112:
        t = ease_out((f - 112) / 12, 2)
        d.rounded_rectangle((wx1 - 280, wy1 - 66, wx1 - 16, wy1 - 14), radius=12,
                            fill=mix((10, 14, 22), (15, 40, 31), t), outline=mix(LINE, (40, 100, 78), t), width=2)
        check(d, wx1 - 254, wy1 - 40, 14, GREEN)
        d.text((wx1 - 232, wy1 - 52), "RESTORED · 09:41", font=FS(15), fill=GREEN, anchor="la")

    # timeline
    ty = 906
    d.rounded_rectangle((56, ty, 944, ty + 218), radius=20, fill=CARD, outline=LINE, width=2)
    d.text((80, ty + 18), "TIMELINE", font=FS(13), fill=DIM, anchor="la")
    d.text((920, ty + 16), "7 SNAPSHOTS", font=FR(12), fill=FAINT, anchor="ra")
    track_y = ty + 98
    d.line((96, track_y, 904, track_y), fill=(36, 46, 62), width=3)
    # played portion
    nodes = [(0.10, "08:10"), (0.24, "08:44"), (0.40, "09:02"), (0.56, "09:18"),
             (0.72, "09:41"), (0.86, "10:02"), (0.96, "10:15")]
    # scrub position
    if f < 88:
        ph = 0.96
    elif f < 118:
        ph = lerp(0.96, 0.72, ease_out((f - 88) / 30, 2))
    else:
        ph = 0.72
    px = 96 + (904 - 96) * ph
    d.line((96, track_y, px, track_y), fill=mix(BLUE, GREEN, clamp((f - 118) / 10)), width=4)
    for k, (pos, lab) in enumerate(nodes):
        nx = 96 + (904 - 96) * pos
        active = pos <= ph + 0.001
        d.ellipse((nx - 7, track_y - 7, nx + 7, track_y + 7),
                  fill=BLUE if active else (34, 43, 58), outline=(10, 14, 22), width=3)
        d.text((nx, track_y + 20), lab, font=FM(12), fill=MUTED if active else FAINT, anchor="ma")
    # playhead
    d.polygon([(px - 11, track_y - 34), (px + 11, track_y - 34), (px, track_y - 18)], fill=WHITE)
    d.line((px, track_y - 18, px, track_y + 8), fill=WHITE, width=3)
    # current snapshot label
    d.text((96, ty + 158), "RESTORE POINT", font=FS(12), fill=DIM, anchor="la")
    d.text((96, ty + 178), "before_delete  —  09:41", font=FM(17), fill=TEXT, anchor="la")
    if f > 120:
        d.text((904, ty + 178), "0 BYTES LOST", font=FS(17), fill=GREEN, anchor="ra")

    tracked(d, 56, 1152, "SAVE THE MACHINE, NOT JUST THE FILE", FS(15), BLUE_L, 3)
    return finish(im)


# --------------------------------------------------------------------------- p5 privacy
def clip_privacy(i, n=169):
    im = panel_bg().copy()
    d = header(im, "SYSTEM / PRIVACY", "LOCKED", page="05")
    f = i
    tracked(d, 56, 160, "PRIVACY", FS(16), DIM, 4)
    d.text((52, 182), "Yours. Only yours.", font=FB(52), fill=TEXT, anchor="la")
    d.text((56, 242), "every switch off by default", font=FR(19), fill=MUTED, anchor="la")

    # shield
    cx, cy = 250, 500
    t = ease_out(clamp((f - 6) / 22), 2)
    sc = 0.75 + 0.25 * t
    pts = [(cx, cy - 118 * sc), (cx + 98 * sc, cy - 84 * sc), (cx + 104 * sc, cy + 8 * sc),
           (cx, cy + 132 * sc), (cx - 104 * sc, cy + 8 * sc), (cx - 98 * sc, cy - 84 * sc)]
    paste_glow(im, cx, cy, 170, BLUE, 60)
    d = ImageDraw.Draw(im)
    d.polygon(pts, fill=(12, 20, 36))
    d.line(pts + [pts[0]], fill=BLUE, width=4, joint="curve")
    ring_logo(d, cx, cy - 4, 42 * sc, BLUE_L, 8)
    d.text((cx, cy + 84), "LOCAL", font=FS(14), fill=(110, 150, 210), anchor="mm")

    # stats right
    stats = [("TRACKERS", "0"), ("ACCOUNTS", "0"), ("CLOUD", "NONE")]
    for k, (lab, v) in enumerate(stats):
        y = 330 + k * 90
        tt = ease_out(clamp((f - 18 - k * 8) / 16), 2)
        d.text((470, y), lab, font=FS(14), fill=DIM, anchor="la")
        d.text((470, y + 16), v, font=FB(42), fill=mix((30, 40, 56), GREEN, tt), anchor="la")
        d.line((470, y + 66, 920, y + 66), fill=(24, 31, 44), width=1)

    # settings list
    rows = [("Telemetry", "usage + diagnostics"), ("Crash reports", "send stack traces"),
            ("Advertising ID", "cross-app tracking"), ("Cloud sync", "upload my files"),
            ("Usage analytics", "behavior profiling")]
    sy = 664
    for k, (nm, sub) in enumerate(rows):
        y = sy + k * 84
        flip_start = 24 + k * 11
        tt = smooth((f - flip_start) / 9)
        d.rounded_rectangle((56, y, 944, y + 74), radius=14, fill=CARD, outline=LINE, width=2)
        d.text((82, y + 14), nm, font=FS(19), fill=TEXT, anchor="la")
        d.text((82, y + 42), sub, font=FR(14), fill=DIM, anchor="la")
        switch(d, 862, y + 12, 62, 34, 1 - tt, BLUE)
        if tt > 0.6:
            d.text((840, y + 26), "OFF", font=FS(13), fill=GREEN, anchor="ra")

    # banner
    if f > 92:
        t = ease_out((f - 92) / 14, 2)
        d.rounded_rectangle((56, 1094, 944, 1162), radius=14,
                            fill=mix((10, 14, 22), (15, 40, 31), t), outline=mix(LINE, (40, 100, 78), t), width=2)
        # lock icon
        d.rounded_rectangle((84, 1116, 106, 1138), radius=4, fill=GREEN, outline=GREEN)
        d.arc((87, 1106, 103, 1126), 180, 360, fill=GREEN, width=3)
        d.text((122, 1114), "NOTHING LEAVES THIS MACHINE", font=FS(19), fill=mix(DIM, GREEN, t), anchor="la")
        d.text((920, 1116), "0 B OUT", font=FM(16), fill=GREEN, anchor="ra")
    return finish(im)


# --------------------------------------------------------------------------- export
CLIPS = {
    "sync": (clip_sync, 168, (1280, 800)),
    "boot": (clip_boot, 50, (1280, 800)),
    "p1_telemetry": (clip_telemetry, 169, (1000, 1250)),
    "p2_apps": (clip_apps, 169, (1000, 1250)),
    "p3_packages": (clip_packages, 169, (1000, 1250)),
    "p4_snapshots": (clip_snapshots, 169, (1000, 1250)),
    "p5_privacy": (clip_privacy, 169, (1000, 1250)),
}


def main():
    only = [a for a in sys.argv[1:] if not a.startswith("-")]
    os.makedirs(OUT, exist_ok=True)
    for name, (fn, n, size) in CLIPS.items():
        if only and name not in only:
            continue
        d = os.path.join(OUT, name)
        os.makedirs(d, exist_ok=True)
        for i in range(n):
            im = fn(i, n).convert("RGBA")
            im.save(os.path.join(d, f"f{i + 1:04d}.png"), optimize=False, compress_level=3)
        print("CLIP", name, n, flush=True)
        # hero frame
        fn(n - 1, n).convert("RGBA").save(os.path.join(OUT, f"mini_{name}.png"))
    if not only:
        make_desktop().save(os.path.join(OUT, "desktop.png"))
        print("desktop")
    print("DONE")


if __name__ == "__main__":
    main()
