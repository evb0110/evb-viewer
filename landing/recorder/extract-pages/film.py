# /// script
# requires-python = ">=3.10"
# dependencies = ["pillow==12.2.0"]
# ///
"""Build silent, captioned, tightly framed EVB tutorials from real app captures."""

import json
import os
import subprocess
import sys
from itertools import pairwise
from pathlib import Path

from PIL import Image, ImageDraw, ImageFilter, ImageFont

ROOT = Path(".devkit/extract-pages")
OUT = Path("landing/public/films/extract-pages")
OUT.mkdir(exist_ok=True, parents=True)
FONT = os.getenv("FILM_FONT", "/System/Library/Fonts/Supplemental/Arial Bold.ttf")
FPS = 24
TEXT = {
    "en": [
        "Open the sidebar",
        "Pages",
        "Hover over a thumbnail",
        "Check pages 2, 3 and 5",
        "Extract to New PDF",
        "A separate PDF",
    ],
    "ru": [
        "Откройте боковую панель",
        "Страницы",
        "Наведите курсор на миниатюру",
        "Отметьте страницы 2, 3 и 5",
        "Извлечь в новый PDF",
        "Отдельный PDF",
    ],
    "fr": [
        "Ouvrez le panneau latéral",
        "Pages",
        "Survolez une vignette",
        "Cochez les pages 2, 3 et 5",
        "Extraire vers un nouveau PDF",
        "Un PDF distinct",
    ],
    "it": [
        "Apri la barra laterale",
        "Pagine",
        "Passa il mouse sulla miniatura",
        "Seleziona le pagine 2, 3 e 5",
        "Estrai in nuovo PDF",
        "Un PDF separato",
    ],
    "nl": [
        "Open de zijbalk",
        "Pagina’s",
        "Wijs een miniatuur aan",
        "Vink pagina’s 2, 3 en 5 aan",
        "Extraheren naar nieuwe PDF",
        "Een apart pdf-bestand",
    ],
    "es": [
        "Abre el panel lateral",
        "Páginas",
        "Pasa el cursor por la miniatura",
        "Marca las páginas 2, 3 y 5",
        "Extraer a nuevo PDF",
        "Un PDF aparte",
    ],
    "de": [
        "Seitenleiste öffnen",
        "Seiten",
        "Mauszeiger auf ein Vorschaubild bewegen",
        "Seiten 2, 3 und 5 markieren",
        "In neue PDF extrahieren",
        "Eine separate PDF",
    ],
    "pt": [
        "Abra o painel lateral",
        "Páginas",
        "Passe o rato sobre a miniatura",
        "Marque as páginas 2, 3 e 5",
        "Extrair para Novo PDF",
        "Um PDF separado",
    ],
    "pt-BR": [
        "Abra o painel lateral",
        "Páginas",
        "Passe o mouse sobre a miniatura",
        "Marque as páginas 2, 3 e 5",
        "Extrair para Novo PDF",
        "Um PDF separado",
    ],
}
CUES = [0, 2.5, 4.5, 7, 14, 18, 22]
CLICKS = [2.2, 7.5, 9.9, 12.85, 17.55]
COLOR = "#81DEDE"


def ease(t, a, b):
    u = max(0, min(1, (t - a) / (b - a)))
    return u * u * (3 - 2 * u)


def captions(lang):
    def stamp(t):
        return f"00:00:{t:06.3f}"

    cues = [f"{stamp(a)} --> {stamp(b)}\n{text}" for a, b, text in zip(CUES, CUES[1:], TEXT[lang])]
    (OUT / f"{lang}.vtt").write_text("WEBVTT\n\n" + "\n\n".join(cues) + "\n", encoding="utf-8")


def title(frame, text, phase):
    draw = ImageDraw.Draw(frame)
    # The guide has three steps; the last shot is the resulting file.
    step = (1, 1, 2, 2, 3, 3)[phase]
    for k in range(3):
        x = 704 + k * 69
        draw.rounded_rectangle((x, 78, x + 56, 85), radius=3, fill=COLOR if k < step else "#3A5268")
    for size in range(60, 41, -1):
        font = ImageFont.truetype(FONT, size)
        lines = [""]
        for word in text.split():
            next_line = (lines[-1] + " " + word).strip()
            if font.getlength(next_line) > 534:
                lines.append(word)
            else:
                lines[-1] = next_line
        if len(lines) <= 3 and max(map(font.getlength, lines)) <= 534:
            break
    draw.multiline_text((702, 125), "\n".join(lines), font=font, spacing=10, fill="#FFFFFF", anchor="la")


def sheet(n):
    page = Image.open(ROOT / f"art{n}.webp").convert("RGBA")
    page = page.crop(page.getbbox()).resize((435, 250), Image.Resampling.LANCZOS)
    # The projected shadow follows the sheet, rather than a rectangular frame.
    layer = Image.new("RGBA", (545, 360))
    layer.paste((0, 8, 21, 180), (55, 74, 490, 324), page.getchannel("A"))
    layer = layer.filter(ImageFilter.GaussianBlur(14))
    layer.alpha_composite(page, (55, 55))
    return layer


def cursor(frame, x, y, t):
    click = min(CLICKS, key=lambda c: abs(t - c))
    if t >= 18:
        return
    draw = ImageDraw.Draw(frame)
    if -0.52 < t - click < 0.4:
        r = 43 + int(18 * ease(t, click, click + 0.4))
        draw.ellipse((x - r, y - r, x + r, y + r), outline="#F3A526", width=7)
    # White edged, black pointer. Keep checkmarks visible once pressed.
    dx = round(36 * ease(t, click, click + 0.25) * (1 - ease(t, click + 0.25, click + 0.6)))
    points = [
        (x + dx + i, y + dx + j)
        for i, j in [(1, 0), (1, 48), (13, 37), (22, 57), (32, 52), (22, 33), (39, 32), (1, 0)]
    ]
    draw.polygon(points, fill="#0A223A")
    draw.line(points, fill="white", width=3, joint="curve")


def movie(lang):
    coords = json.loads((ROOT / f"{lang}.json").read_text())
    back = Image.new("RGB", (1280, 960), "#0B243D")
    mask = Image.new("L", (630, 840))
    ImageDraw.Draw(mask).rounded_rectangle((0, 0, 629, 839), radius=18, fill=255)
    pages = {n: sheet(n) for n in [1, 2, 3, 5]}
    layers = []
    for i, words in enumerate(TEXT[lang]):
        bg = back.copy()
        title(bg, words, i)
        layers.append(bg)
    frames = {}
    details = {}
    for state in ("open", "sidebar", "hover2", "s2", "hover3", "s3", "hover5", "s5", "ready", "result"):
        im = Image.open(ROOT / f"{lang}-{state}.png").convert("RGB")
        if state in ("open", "result", "s5", "ready"):
            details[state] = im
        frames[state] = im.crop((0, 0, 560, 2400)).resize((630, 2700), Image.Resampling.LANCZOS)

    def paint(t):
        phase = sum(t >= a for a in CUES[1:-1])
        frame = layers[phase].copy()
        idx = sum(t >= a for a in [2.2, 5.65, 7.5, 9.25, 9.9, 12.2, 12.85, 15.2, 18])
        state = list(frames)[idx]
        pan = round(
            2.25
            * (
                211 * ease(t, 4.6, 5.65)
                + 150 * ease(t, 8.35, 9.25)
                + 334 * ease(t, 10.85, 12.2)
                + 131 * ease(t, 13.75, 14.7)
            )
        )
        if t >= 18:
            pan = 0
        zoom = 1 - ease(t, 0.25, 1.2) if t < 2 else ease(t, 19.1, 20.25)
        # The longest localized tooltips extend beyond the edge of the sidebar.
        widen = ease(t, 13.75, 14.7) if lang in ("fr", "nl") and 13.75 <= t < 18 else 0
        source_width = round(560 + 720 * zoom + 40 * widen)
        if zoom or widen:
            # Keep the camera inside the captured frame while pulling back.
            pan = min(pan, round(2400 * 630 / source_width) - 840)
            top = round(pan * source_width / 630)
            view = (
                details[state]
                .crop((0, top, source_width, top + round(source_width * 4 / 3)))
                .resize((630, 840), Image.Resampling.LANCZOS)
            )
        else:
            view = frames[state].crop((0, pan, 630, pan + 840))
        frame.paste(view, (34, 56), mask)
        # Track actual click positions; scroll the crop, never the thumbnail list.
        at = [
            (0, (225, 167)),
            (1.4, coords["sidebar"]),
            (2.6, coords["sidebar"]),
            (3.2, (104, 114)),
            (4.45, (104, 114)),
            (5.7, (120, 390)),
            (6.5, coords["page2"]),
            (7.5, coords["page2"]),
            (8.25, (98, 401)),
            (9.25, coords["page3"]),
            (9.9, coords["page3"]),
            (10.6, (130, 590)),
            (12.2, coords["page5"]),
            (12.85, coords["page5"]),
            (13.65, (133, 940)),
            (15.2, coords["extract"]),
            (18, coords["extract"]),
        ]
        for (a, p), (b, q) in pairwise(at):
            if a <= t < b:
                x, y = (
                    round((u + (v - u) * ease(t, a, b)) * 1260 / (560 + 720 * zoom + 40 * widen))
                    for u, v in zip(p, q)
                )
                cursor(frame, 34 + x, 56 + y - pan, t)
                break
        if 3.1 <= t < 4.5:
            ImageDraw.Draw(frame).rounded_rectangle((189, 272, 339, 351), radius=18, outline="#F3A526", width=6)
        if 18 <= t < 19.1:
            ImageDraw.Draw(frame).rounded_rectangle((253, 187, 560, 263), radius=8, outline="#F3A526", width=6)
        progress = [ease(t, k, k + 0.60) for k in CLICKS[1:4]]
        if t < 8.1:
            frame.paste(pages[1], (698 + round(progress[0] * 610), 418), pages[1])
        for i, n in reversed(list(enumerate([2, 3, 5]))):
            q = progress[i]
            if q == 0:
                continue
            # A vertical fan leaves the identifying page number on every sheet exposed.
            y = 418 + round(155 * (i * 2 - sum(progress[1:])) / 2)
            x = 698 + round(16 * (i - 1) + 600 * (1 - q))
            frame.paste(pages[n], (x, y), pages[n])
        return frame

    paint(16.75).save(OUT / f"{lang}.webp", quality=90)
    captions(lang)
    proc = subprocess.Popen(
        [
            "ffmpeg",
            "-loglevel",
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
            "-c:v",
            "libx264",
            "-threads",
            "3",
            "-preset",
            "fast",
            "-crf",
            "22",
            "-pix_fmt",
            "yuv420p",
            "-movflags",
            "+faststart",
            "-an",
            str(OUT / f"{lang}.mp4"),
        ],
        stdin=subprocess.PIPE,
    )
    with proc.stdin:
        for i in range(FPS * CUES[-1]):
            proc.stdin.write(paint(i / FPS).tobytes())
    if proc.wait():
        raise RuntimeError("ffmpeg failed")


for locale in sys.argv[1:] or TEXT:
    movie(locale)
