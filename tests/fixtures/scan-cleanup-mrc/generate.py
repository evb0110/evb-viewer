"""Regenerates the compact MRC layer streams in this directory.

Run from this directory, then encode with jbig2enc and OpenJPEG:

    python3 -I generate.py
    jbig2 -p mask-thick.pbm > mask-thick.jb2      # generic region, no globals
    jbig2 -p mask-thin.pbm > mask-thin.jb2
    jbig2 -s -p mask-thick.pbm                    # symbol mode: output.sym + output.0000
    mv output.sym globals.jb2g && mv output.0000 mask-with-globals.jb2
    opj_compress -i bg.ppm -o bg.jp2              # 150x150 paper background
    opj_compress -i fg.ppm -o fg.jp2              # 300x300 ink foreground

The masks draw desktop's ink-prior parity pages (scanCleanupPipeline.test.ts):
thick 8x6 glyph blocks, and thin 12x2 strokes for the outlier pages.
"""
import sys
W = H = 300
BW = BH = 150

def pbm(path, ink):
    rows = []
    for y in range(H):
        row = bytearray((W + 7) // 8)
        for x in range(W):
            if ink(x, y):
                row[x // 8] |= 0x80 >> (x % 8)
        rows.append(bytes(row))
    with open(path, 'wb') as f:
        f.write(f'P4\n{W} {H}\n'.encode())
        for r in rows:
            f.write(r)

def thick(x, y):
    # 19x16 grid of 8x6 glyph blocks (as desktop's ink-prior parity test draws them)
    for row in range(16):
        y0 = 8 + row * 18
        if y0 <= y < y0 + 6:
            for col in range(19):
                x0 = 8 + col * 15
                if x0 <= x < x0 + 8:
                    return True
    return False

def thin(x, y):
    # 18x35 grid of 12x2 thin strokes
    for row in range(35):
        y0 = 10 + row * 8
        if y0 <= y < y0 + 2:
            for col in range(18):
                x0 = 8 + col * 16
                if x0 <= x < x0 + 12:
                    return True
    return False

def ppm(path, w, h, color):
    with open(path, 'wb') as f:
        f.write(f'P6\n{w} {h}\n255\n'.encode())
        for y in range(h):
            for x in range(w):
                r, g, b = color(x, y)
                f.write(bytes((r, g, b)))

pbm('mask-thick.pbm', thick)
pbm('mask-thin.pbm', thin)
ppm('bg.ppm', BW, BH, lambda x, y: (236 - (x * 12) // BW, 230 - (y * 10) // BH, 214))
ppm('fg.ppm', W, H, lambda x, y: (24 + (x * 8) // W, 22, 30 + (y * 8) // H))
