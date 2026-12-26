#!/usr/bin/env python3
"""Converts Stable's UI font into the TrueType faces EVB Viewer Next embeds.

Stable declares 'EVB Noto Sans' in app/assets/css/main.css as an alias family:
one variable WOFF2 subset of Noto Sans per unicode-range, for the normal and
the italic style. GPUI reads neither WOFF2 nor variations and picks one face
per family, weight and style, so each Next face is one static TrueType file:
every subset instanced at that weight, cut to the unicode-range Stable gives
it (a later @font-face wins where ranges overlap, as in the browser), merged,
and named 'EVB Noto Sans'.

    python3 -I desktop/scripts/ui-font.py OUTPUT_DIR

Needs fonttools[woff]==4.61.1 (fontTools and brotli). The output is
deterministic; desktop/assets/fonts/EVBNotoSans-NOTICE.txt records the source
and output digests that desktop/scripts/notices.mjs checks.
"""
import hashlib
import re
import sys
import tempfile
from pathlib import Path

from fontTools import merge, subset
from fontTools.pens.ttGlyphPen import TTGlyphPen
from fontTools.ttLib import TTFont
from fontTools.varLib import instancer

ROOT = Path(__file__).resolve().parents[2]
CSS = ROOT / "app/assets/css/main.css"
FAMILY = "EVB Noto Sans"
# Next's weights (400, 600, 700) and Stable's medium (500); one italic.
STYLES = [
    ("Regular", "normal", 400),
    ("Medium", "normal", 500),
    ("SemiBold", "normal", 600),
    ("Bold", "normal", 700),
    ("Italic", "italic", 400),
]


def faces():
    """(style, woff2 path, codepoints) for each EVB Noto Sans @font-face, in CSS order."""
    found = []
    for block in re.findall(r"@font-face\s*\{(.*?)\}", CSS.read_text(encoding="utf-8"), re.S):
        if f"font-family: '{FAMILY}'" not in block:
            continue
        style = re.search(r"font-style:\s*(\w+)", block).group(1)
        src = re.search(r"url\('/(fonts/[^']+\.woff2)'\)", block).group(1)
        points = set()
        for part in re.search(r"unicode-range:([^;]+);", block).group(1).split(","):
            low, _, high = part.strip()[2:].partition("-")
            points.update(range(int(low, 16), int(high or low, 16) + 1))
        found.append((style, ROOT / "public" / src, points))
    return found


def build(name, style, weight, sources):
    parts = []
    taken = set()
    # The browser takes the last matching @font-face first.
    for path, points in reversed([(p, s) for st, p, s in sources if st == style]):
        font = TTFont(path, recalcTimestamp=False)
        font = instancer.instantiateVariableFont(font, {"wght": weight}, updateFontNames=False)
        keep = (points & set(font.getBestCmap())) - taken
        taken |= keep
        options = subset.Options()
        options.layout_features = ["*"]
        options.name_IDs = ["*"]
        options.name_languages = ["*"]
        options.notdef_outline = True
        options.glyph_names = True
        options.recalc_timestamp = False
        subsetter = subset.Subsetter(options)
        subsetter.populate(unicodes=sorted(keep))
        subsetter.subset(font)
        parts.append(font)
    merger = merge.Merger(options=merge.Options(drop_tables=["STAT", "MVAR", "HVAR", "avar", "fvar", "gvar"]))
    with tempfile.TemporaryDirectory() as scratch:
        files = []
        for index, part in enumerate(parts):
            files.append(Path(scratch) / f"{index}.ttf")
            part.save(files[-1])
        merged = merger.merge([str(file) for file in files])
    merged.recalcTimestamp = False
    ensure_notdef_outline(merged)
    # Some shapers pass these controls and fillers through to .notdef.
    # Keep tab expansion and existing whitespace mappings intact.
    invisible = [
        *range(9), *range(10, 32), *range(0x7F, 0xA0),
        0x115F, 0x1160, 0x180F, 0x3164, 0xFFA0, *range(0x1BCA0, 0x1BCA4),
    ]
    empty = merged.getBestCmap()[0]
    for table in merged["cmap"].tables:
        if table.isUnicode():
            for point in invisible:
                if point <= 0xFFFF or table.format == 12:
                    table.cmap.setdefault(point, empty)
    head = parts[0]["head"]
    merged["head"].created, merged["head"].modified = head.created, head.modified
    italic = style == "italic"
    ribbi = name in ("Regular", "Bold", "Italic")
    names = merged["name"]
    copyright_ = parts[0]["name"].getDebugName(0)
    version = parts[0]["name"].getDebugName(5)
    names.names = []
    for name_id, value in [
        (0, copyright_),
        (1, FAMILY if ribbi else f"{FAMILY} {name}"),
        (2, name if ribbi else "Regular"),
        (3, f"{version};EVB;{FAMILY.replace(' ', '')}-{name}"),
        (4, f"{FAMILY} {name}"),
        (5, version),
        (6, f"{FAMILY.replace(' ', '')}-{name}"),
        (13, "This Font Software is licensed under the SIL Open Font License, Version 1.1."),
        (14, "https://openfontlicense.org"),
        (16, FAMILY),
        (17, name),
    ]:
        names.setName(value, name_id, 3, 1, 0x409)
    os2 = merged["OS/2"]
    os2.usWeightClass = weight
    os2.fsSelection = (os2.fsSelection & ~0b1100001) | (1 if italic else 0) | (0b100000 if name == "Bold" else 0) | (
        0b1000000 if name == "Regular" else 0
    )
    merged["head"].macStyle = (2 if italic else 0) | (1 if name == "Bold" else 0)
    merged["post"].italicAngle = parts[0]["post"].italicAngle
    return merged


def ensure_notdef_outline(font):
    """Restores Noto Sans's .notdef box when the source WOFF2 subsets omit it."""
    glyf = font["glyf"]
    if ".notdef" not in glyf or glyf[".notdef"].numberOfContours != 0:
        return
    pen = TTGlyphPen(None)
    # Outer clockwise rectangle, inner counter-clockwise cutout (adv=600, lsb=94, cap=714).
    pen.moveTo((94, 714))
    pen.lineTo((505, 714))
    pen.lineTo((505, 0))
    pen.lineTo((94, 0))
    pen.closePath()
    pen.moveTo((454, 51))
    pen.lineTo((454, 663))
    pen.lineTo((145, 663))
    pen.lineTo((145, 51))
    pen.closePath()
    glyf[".notdef"] = pen.glyph()
    font["hmtx"][".notdef"] = (600, 94)


def main():
    out = Path(sys.argv[1])
    out.mkdir(parents=True, exist_ok=True)
    sources = faces()
    for name, style, weight in STYLES:
        path = out / f"EVBNotoSans-{name}.ttf"
        build(name, style, weight, sources).save(path, reorderTables=True)
        print(f"{path.name} {path.stat().st_size} {hashlib.sha256(path.read_bytes()).hexdigest()}")
    for _, path, _ in sources:
        print(f"source {path.relative_to(ROOT)} {hashlib.sha256(path.read_bytes()).hexdigest()}")


main()
