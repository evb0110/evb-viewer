# /// script
# requires-python = ">=3.10"
# dependencies = ["pillow==12.2.0"]
# ///
"""Tightly framed, silent demos with localized WebVTT and Atlas paper miniatures."""

from pathlib import Path
import json
import re
import sys
import subprocess
from PIL import Image, ImageDraw, ImageFilter

ROOT = Path(".devkit/films")
FPS = 20
W, H = 960, 720
SIDE = (0, 0, 288, 218)
BAR = (0, 657, 280, 860)
SAVE = (84, 0, 414, 230)
SAVE_AS = [(2, "save", SAVE), (3, "save-as", SAVE)]
# Four groups map one-to-one to the guide's four captions. The optional last
# field is the arrangement of the rendered sheets (negative = rotated).
LABEL = (524, 155, 880, 397)
IMAGE = (368, 100, 840, 433)
STORY = {
    "print-pages": [
        [(2.1, "print", (0, 0, 475, 342), "1234"), (2.5, "print", (87, 0, 348, 178))],
        [
            (2.4, "range", (274, 174, 583, 409)),
            (2.9, "typed", (277, 235, 561, 425), "23"),
        ],
        [(2.6, "facing", (284, 391, 647, 589)), (3.0, "spread", (287, 391, 647, 589))],
        [(2.7, "proceed", (591, 626, 860, 795)), (4.0, "sheet.png", None)],
    ],
    "add-text-arrow": [
        [(2.4, "sidebar", SIDE, "1"), (2.2, "annotations", SIDE)],
        [
            (2.2, "text", (0, 85, 279, 294)),
            (2.3, "place-text", LABEL),
            (2.1, "entered", LABEL),
        ],
        [
            (2.3, "arrow", (0, 85, 279, 294)),
            (2.5, "tail", LABEL),
            (2.1, "marked", LABEL),
        ],
        SAVE_AS,
    ],
    "insert-image": [
        [(2.4, "location", (287, 70, 953, 562), "1"), (2.5, "location", IMAGE)],
        [(2.4, "insert", (439, 163, 899, 484)), (2.3, "insert", (514, 199, 857, 443))],
        [
            (2.4, "position", IMAGE),
            (2.4, "smaller", IMAGE),
            (2.4, "place-image", IMAGE),
            (1.6, "applied-image", IMAGE),
        ],
        SAVE_AS,
    ],
    "combine-pdfs": [
        [
            (2.7, "start", (7, 82, 324, 314), "31"),
            (3.3, "choose", (494, 190, 898, 474), "31"),
        ],
        [
            (2.2, "move", (325, 219, 658, 447)),
            (2.5, "move", (806, 200, 1118, 422)),
            (1.8, "order", (325, 219, 658, 447), "13"),
        ],
        [
            (2.7, "merge", (749, 646, 1119, 880)),
            (2.6, "merged", (0, 0, 586, 425), "1234"),
        ],
        SAVE_AS,
    ],
    "organize-pages": [
        [(2.5, "sidebar", SIDE, "132"), (2, "begin", (0, 73, 277, 545))],
        [
            (1.5, "from", (0, 281, 278, 715)),
            (2.7, "to", (0, 281, 278, 715)),
            (1.8, "ordered", (0, 281, 278, 715), "123"),
        ],
        [
            (2.5, "check", (0, 268, 276, 486)),
            (2.5, "rotate", BAR),
            (1.6, "rotated", (0, 281, 278, 715)),
        ],
        SAVE_AS,
    ],
    "annotate-pdf": [
        [(2.4, "sidebar", SIDE, "1"), (2.2, "annotations", SIDE)],
        [
            (2.5, "highlight", (0, 85, 279, 294)),
            (2.3, "word", (314, 76, 646, 300)),
            (1.6, "marked", (314, 76, 646, 300)),
        ],
        [
            (2.3, "note", (0, 85, 279, 294)),
            (2.1, "place", (314, 76, 646, 300)),
            (3.3, "written", (245, 77, 715, 426)),
            (1.6, "final-note", (314, 76, 646, 300)),
        ],
        SAVE_AS,
    ],
    "insert-pages": [
        [(2.3, "sidebar", SIDE, "134"), (2.2, "thumbs", (0, 72, 286, 590))],
        [(2.8, "before", (0, 217, 278, 522)), (3.2, "context", (110, 360, 394, 726))],
        [
            (2.5, "context", (110, 360, 394, 726), "2"),
            (3.5, "inserted", (0, 101, 283, 667), "1234"),
        ],
        SAVE_AS,
    ],
    "number-pages": [
        [(2.5, "sidebar", SIDE, "12"), (2.7, "numbers", (0, 649, 277, 894))],
        [(2.5, "form", (0, 422, 279, 660)), (3, "apply", (0, 616, 279, 897))],
        [(2.5, "apply", (0, 686, 279, 897)), (3.3, "applied", (0, 143, 277, 341))],
        SAVE_AS,
    ],
    "export-pages": [
        [(2.4, "sidebar", SIDE, "12"), (2.8, "check", (0, 82, 278, 312))],
        [(2, "export", (0, 88, 278, 331), "1"), (3.2, "export", BAR)],
        [
            (3, "export-modal", (291, 253, 662, 534)),
            (2.7, "export-modal", (478, 425, 828, 676)),
        ],
        [(2.5, "format", (690, 593, 1119, 899)), (2.8, "image", None)],
    ],
}


def sheet(n):
    img = Image.open(f".devkit/extract-pages/art{n}.webp").convert("RGBA")
    img = img.crop(img.getbbox())
    img.thumbnail((246, 145), Image.Resampling.LANCZOS)
    layer = Image.new("RGBA", (285, 188))
    layer.paste((1, 10, 25, 170), (17, 30), img.getchannel("A"))
    layer = layer.filter(ImageFilter.GaussianBlur(7))
    layer.alpha_composite(img, (17, 17))
    return layer


PAPER = {str(n): sheet(n) for n in range(1, 5)}


def stamp(t):
    return f"00:00:{t:06.3f}"


def make(slug):
    src = ROOT / slug
    out = Path("landing/public/films") / slug
    out.mkdir(parents=True, exist_ok=True)
    targets = json.loads((src / "targets.json").read_text())
    story = STORY[slug]
    times = [0]
    for group in story:
        times.append(times[-1] + sum(item[0] for item in group))
    data = Path("landing/app/tutorials", slug + ".json")
    for lang, lesson in json.loads(data.read_text()).items():
        cues = []
        for i, step in enumerate(lesson["steps"]):
            start, end = times[i : i + 2]
            # The demo uses a desktop browser. The phone alternative stays
            # in the written guide, not over an unrelated desktop frame.
            text = step["text"]
            if i == 3 and slug not in ("export-pages", "print-pages"):
                text = text.split(". ")[0] + "."
            if slug == "export-pages" and i == 0:
                text = text.rsplit(". ", 1)[0] + "."
            # Split longer directions at a sentence boundary for narrow players.
            boundaries = [m.end() for m in re.finditer(r"[.?!…] ", text)]
            if len(text) > 63 and boundaries:
                cut = min(boundaries, key=lambda n: abs(n - len(text) / 2))
                mid = start + (end - start) * min(0.66, max(0.34, cut / len(text)))
                cues.append(f"{stamp(start)} --> {stamp(mid)}\n{text[:cut].strip()}")
                start, text = mid, text[cut:]
            cues.append(f"{stamp(start)} --> {stamp(end)}\n{text}")
        (out / f"{lang}.vtt").write_text("WEBVTT\n\n" + "\n\n".join(cues) + "\n")
    if "--text" in sys.argv:
        return
    command = [
        "ffmpeg",
        "-hide_banner",
        "-loglevel",
        "error",
        "-y",
        "-f",
        "rawvideo",
        "-pix_fmt",
        "rgb24",
        "-s",
        f"{W}x{H}",
        "-r",
        str(FPS),
        "-i",
        "-",
        "-an",
        "-c:v",
        "libx264",
        "-threads",
        "3",
        "-crf",
        "21",
        "-preset",
        "fast",
        "-pix_fmt",
        "yuv420p",
        "-movflags",
        "+faststart",
        str(out / "demo.mp4"),
    ]
    cast = ""
    with subprocess.Popen(command, stdin=subprocess.PIPE) as proc:
        for i, group in enumerate(story):
            for seg, row in enumerate(group):
                duration, name, crop, *stack = row
                cast = stack[0] if stack else cast
                base = Image.new("RGB", (W, H), "#0B2237")
                draw = ImageDraw.Draw(base)
                for k in range(len(story)):
                    draw.rounded_rectangle(
                        (40 + 222 * k, 28, 244 + 222 * k, 34),
                        3,
                        "#77E3D3" if k <= i else "#324A5D",
                    )
                im = Image.open(src / (name + ".png" if crop else name)).convert("RGB")
                if crop:
                    im = im.crop(tuple(round(1.5 * x) for x in crop))
                ratio = min(594 / im.width, 462 / im.height)
                im = im.resize(
                    (round(im.width * ratio), round(im.height * ratio)),
                    Image.Resampling.LANCZOS,
                )
                x = (655 - im.width) // 2
                y = 300 - im.height // 2
                mask = Image.new("L", im.size)
                ImageDraw.Draw(mask).rounded_rectangle(
                    (0, 0, im.width - 1, im.height - 1), 14, 255
                )
                base.paste(im, (x, y), mask)
                for j, n in enumerate(cast):
                    paper = PAPER[n]
                    if (
                        slug == "organize-pages"
                        and n == "2"
                        and name not in ("rotated", "save", "save-as")
                    ):
                        paper = paper.rotate(
                            90, expand=True, resample=Image.Resampling.BICUBIC
                        ).resize((126, 187))
                    yy = 202 + int(102 * (j - (len(cast) - 1) / 2))
                    base.paste(paper, (796 - paper.width // 2, yy), paper)
                # Keep the lowermost 25% clear for native controls and subtitles.
                target = targets.get(name)
                if name == "apply" and i == 1:
                    target = [89, 730]
                if name == "applied":
                    target = None
                if name == "export-modal" and seg == 0:
                    target = [338, 435]
                if name == "context" and i == 2:
                    target = None
                count = round(duration * FPS)
                for f in range(count):
                    frame = base.copy()
                    if (
                        target
                        and crop
                        and crop[0] <= target[0] <= crop[2]
                        and crop[1] <= target[1] <= crop[3]
                    ):
                        t = min(1, max(0, (f / count - 0.17) * 1.65))
                        eased = t * t * (3 - 2 * t)
                        mx, my = target
                        if name == "to":
                            my = targets["from"][1] + (my - targets["from"][1]) * eased
                        if name == "word":
                            mx += 80 * eased
                        if name == "tail":
                            mx += 113 * eased
                            my += 38 * eased
                        if name == "position":
                            mx -= 70 * eased
                            my -= 49 * eased
                        if name == "smaller":
                            mx += 70 * eased
                            my += 61 * eased
                        px = round(x + (mx - crop[0]) * 1.5 * ratio)
                        py = round(y + (my - crop[1]) * 1.5 * ratio)
                        draw = ImageDraw.Draw(frame)
                        if f >= count * 0.45 or name in (
                            "to",
                            "word",
                            "tail",
                            "position",
                            "smaller",
                        ):
                            radius = 24 + int(4 * eased)
                            draw.ellipse(
                                (px - radius, py - radius, px + radius, py + radius),
                                outline="#E88116",
                                width=5,
                            )
                        pts = [
                            (px + dx, py + dy)
                            for dx, dy in [
                                (3, 3),
                                (3, 35),
                                (11, 28),
                                (18, 43),
                                (25, 40),
                                (18, 25),
                                (30, 25),
                                (3, 3),
                            ]
                        ]
                        draw.polygon(pts, fill="#0B2237")
                        draw.line(pts, fill="white", width=2, joint="curve")
                    preview = (
                        name == "marked"
                        if slug == "add-text-arrow"
                        else name == "sheet.png"
                        if slug == "print-pages"
                        else name == "place-image"
                        if slug == "insert-image"
                        else i == 1 and seg == 0
                    )
                    if preview and f == count - 1:
                        frame.save(out / "demo.webp", quality=87)
                    proc.stdin.write(frame.tobytes())
        proc.stdin.close()
        if proc.wait():
            raise RuntimeError(slug)
    print(slug, times, (out / "demo.mp4").stat().st_size, flush=True)


for task in [a for a in sys.argv[1:] if a != "--text"] or STORY:
    make(task)
