#!/usr/bin/env python3
"""Generates src/console_font.bin: the kernel console's 8x16 bitmap font (ASCII 32..126, one byte per row, MSB left),
rasterised from Liberation Mono (SIL OFL 1.1, branding/assets/fonts). Run once; the result is committed."""
import pathlib
from PIL import Image, ImageDraw, ImageFont

here = pathlib.Path(__file__).resolve().parent
font = ImageFont.truetype(str(here / "../../../branding/assets/fonts/LiberationMono-Regular.ttf"), 13)
out = bytearray()
for c in range(32, 127):
    im = Image.new("1", (8, 16), 0)
    ImageDraw.Draw(im).text((0, 0), chr(c), fill=1, font=font)
    for y in range(16):
        out.append(sum(0x80 >> x for x in range(8) if im.getpixel((x, y))))
(here / "../src/console_font.bin").write_bytes(out)
