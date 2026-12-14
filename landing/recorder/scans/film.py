# /// script
# requires-python = ">=3.10"
# dependencies = ["pillow==12.2.0"]
# ///
"""Frame real app captures and add a procedural pointer and four-step folio."""

import json
import subprocess
import sys
from pathlib import Path

from PIL import Image, ImageDraw

WORK = Path(".devkit/scans")
FPS = 24
SIZE = (1280, 960)
POSTERS = {"searchable-pdf": 8, "clean-scans": 4, "crop-pages": 3, "review-to-docx": 5}


def stage(shot):
    frame = Image.new("RGB", SIZE, "#0a243c")
    pen = ImageDraw.Draw(frame)
    step = shot["step"]
    with Image.open(WORK / f"folio{step}.png") as src:
        folio = src.convert("RGBA").resize((324, 392), Image.Resampling.LANCZOS)
    frame.paste(folio, (22, 157), folio)
    for i in range(4):
        x = 61 + 64 * i
        pen.rounded_rectangle(
            (x, 583, x + 52, 594), 5, fill="#ffbd44" if i == step - 1 else "#52cbc2" if i < step else "#335069"
        )
    left, top, w, h = shot["rect"]
    with Image.open(WORK / shot["file"]) as src:
        assert src.width >= 2 * (left + w) and src.height >= 2 * (top + h) and min(left, top) >= 0
        view = src.crop((left * 2, top * 2, (left + w) * 2, (top + h) * 2))
    ratio = min(860 / w, 636 / h)
    view = view.resize((round(w * ratio), round(h * ratio)), Image.Resampling.LANCZOS)
    x, y = 808 - view.width // 2, 379 - view.height // 2
    matte = Image.new("L", view.size)
    ImageDraw.Draw(matte).rounded_rectangle((0, 0, view.width - 1, view.height - 1), radius=21, fill=255)
    frame.paste(view, (x, y), matte)
    if shot["file"] in ("review-to-docx1.png", "review-to-docx2.png"):
        # Underline the actual error first and its replacement after the edit.
        fixed = shot["file"] == "review-to-docx2.png"
        line = 163 if fixed else 138
        pen.line((x + 528, y + 2 * line, x + 704, y + 2 * line), fill="#008781" if fixed else "#d87600", width=5)
    if not shot["point"] and not shot["file"].startswith("crop-pages"):
        return frame, None
    # Compact menu rows are full-width. Point to their labels, not the empty
    # space on the right. Trace the two live drag endpoints on the crop.
    tip = {
        "review-to-docx4.png": 561,
        "crop-pages1.png": 108,
        "crop-pages4.png": 40,
        "crop-pages6.png": 111,
        "clean-scans1.png": 108,
    }
    if shot["point"]:
        tx, ty = shot["point"]
        tx = tip.get(shot["file"], tx)
    else:
        tx, ty = (162, 279) if shot["file"] == "crop-pages2.png" else (359, 561)
    assert left <= tx <= left + w and top <= ty <= top + h
    return frame, (round(x + (tx - left) * ratio), round(y + (ty - top) * ratio))


def cursor(frame, point, u, touch):
    """Two-tone target visible on white paper and blue buttons."""
    result = frame.copy()
    x, y = point
    patch = Image.new("RGBA", (480, 480))
    pen = ImageDraw.Draw(patch)
    r = round((49 - 14 * u) * 3)
    for radius, width, color in ((r + 4, 24, "#082743"), (r, 15, "#ffc84d")):
        pen.ellipse((240 - radius, 240 - radius, 240 + radius, 240 + radius), outline=color, width=width)
    if not touch:
        d = round(52 - 22 * u) * 3
        arrow = [
            (240 + d + 3 * a, 240 + d + 3 * b)
            for a, b in [(0, 0), (8, 42), (16, 31), (26, 47), (36, 41), (26, 25), (40, 23), (0, 0)]
        ]
        pen.polygon(arrow, fill="#09233c")
        pen.line(arrow, fill="white", width=7, joint="curve")
    mark = patch.resize((160, 160), Image.Resampling.LANCZOS)
    result.paste(mark, (x - 80, y - 80), mark)
    return result


def stamp(seconds):
    return f"00:00:{seconds:06.3f}"


def film(slug):
    shots = json.loads((WORK / f"{slug}.json").read_text())
    lessons = json.loads(Path(f"landing/app/tutorials/{slug}.json").read_text())
    dest = Path("landing/public/films") / slug
    dest.mkdir(parents=True, exist_ok=True)
    cues = {}
    elapsed = 0
    cmd = [
        "ffmpeg",
        "-v",
        "error",
        "-y",
        "-f",
        "rawvideo",
        "-pix_fmt",
        "rgb24",
        "-s",
        "1280x960",
        "-r",
        str(FPS),
        "-i",
        "-",
        "-an",
        "-vf",
        "scale=out_color_matrix=bt709,format=yuv420p",
        "-colorspace",
        "bt709",
        "-c:v",
        "libx264",
        "-threads",
        "3",
        "-preset",
        "fast",
        "-crf",
        "23",
        "-movflags",
        "+faststart",
        str(dest / "demo.mp4"),
    ]
    with subprocess.Popen(cmd, stdin=subprocess.PIPE) as encoder:
        for i, shot in enumerate(shots):
            scene, point = stage(shot)
            step = shot["step"]
            cues.setdefault(step, elapsed)
            duration = 3.5 if sum(item["step"] == step for item in shots) == 1 else 2.5
            elapsed += duration
            raw = None
            for f in range(round(duration * FPS)):
                if not raw or (point and (f < 22 or f == 40)):
                    u = min(1, f / 21)
                    img = (
                        cursor(scene, point, u * u * (3 - 2 * u), slug in ("clean-scans", "crop-pages"))
                        if point and f < 40
                        else scene
                    )
                    raw = img.tobytes()
                    if i == POSTERS[slug] and (not point or u == 1):
                        img.save(dest / "demo.webp", quality=83)
                encoder.stdin.write(raw)
        encoder.stdin.close()
        if encoder.wait():
            raise RuntimeError(slug)
    for locale, lesson in lessons.items():
        assert list(cues) == list(range(1, len(lesson["steps"]) + 1))
        track = "WEBVTT\n"
        for step, start in cues.items():
            end = cues.get(step + 1, elapsed)
            title = lesson["steps"][step - 1]["title"]
            track += f"\n{stamp(start)} --> {stamp(end)}\n{title}\n"
        (dest / f"{locale}.vtt").write_text(track, encoding="utf-8")


for name in sys.argv[1:] or POSTERS:
    film(name)
