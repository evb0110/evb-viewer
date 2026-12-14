# /// script
# requires-python = ">=3.10"
# dependencies = ["pillow==12.2.0"]
# ///
"""Validate the actual downloads and publish full-window shot lists to the shared compositor."""
import json
from pathlib import Path
import sys

from PIL import Image, ImageChops, ImageStat

work = Path(".devkit/conversions")
source = Path(".devkit/extract-pages")


def verify_pdf(key, count):
    for n in range(1, count + 1):
        original = Image.open(source / f"page-{n}.ppm").convert("RGB")
        actual = Image.open(work / f"{key}-{n}.ppm").resize(original.size)
        delta = ImageStat.Stat(ImageChops.difference(actual, original)).mean
        print(key, n, delta)
        assert max(delta) < 9


def step(name, *shots):
    return dict(id=name, shots=shots)


def write(slug, steps, mac=False):
    width, height = (900, 635) if mac else (1320, 900)
    for group in steps:
        for shot in group['shots']:
            with Image.open(work / shot['file']) as frame:
                assert frame.size == (width * 4, height * 4), shot
            for key in ('focus', 'detail'):
                if key in shot:
                    x, y, w, h = shot[key]
                    assert 0 <= x < x + w <= width and 0 <= y < y + h <= height, shot
    data = dict(slug=slug, view='mac' if mac else 'computer', lang='en',
                width=width, height=height, steps=steps)
    path = work / f"{slug}.json"
    path.write_text(json.dumps(data, indent=2) + '\n')
    print(path, sum(s['seconds'] for group in steps for s in group['shots']))


def browser(key):
    targets = json.loads((work / f'{key}-targets.json').read_text())

    def view(name, seconds, **extra):
        return dict(file=f'{key}-{name}.png', seconds=seconds, **extra)

    def act(name, seconds, detail, focus=None):
        return view(name, seconds, focus=focus or targets[name], detail=detail)

    open_file = [1030, 113, 289, 109]
    pages = [350, 0, 286, 84]

    def save():
        return step('save', view('save', 1.5),
                    act('save', 2.6, [1, 0, 276, 60]),
                    act('saveas', 3, [165, 47, 235, 106], [175, 98, 198, 34]))

    def check(numbers, name='check'):
        shots = [act('again', 2.2, open_file), view('reopen', 1.6, detail=pages)]
        for n in numbers:
            shots.append(act(f'to{n}', 1.7, pages))
            shots.append(view(f'page{n}', 2.6 if n == numbers[-1] else 1.5, detail=pages))
        return step(name, *shots)

    if key == 'images':
        verify_pdf(key, 3)
        write('images-to-pdf', [
            step('combine', view('start', 1.5), act('combine', 3, [27, 134, 283, 123])),
            step('choose', view('choose', 1.2), act('choose', 3, [646, 302, 300, 134])),
            step('order', view('order', 3, focus=[331, 289, 216, 92], click=False,
                               detail=[315, 274, 276, 123]),
                 act('order', 3, [1031, 739, 286, 110])),
            save(), check([2, 3])
        ])
    elif key == 'djvu':
        verify_pdf(key, 2)
        write('djvu-to-pdf', [
            step('open', view('start', 1.5), act('open', 3, open_file)),
            step('banner', view('convert', 2.1, detail=[399, 80, 522, 73]),
                 act('convert', 3.2, [758, 79, 207, 76], [764, 105, 109, 24])),
            step('convert', view('dialog', 1.5),
                 view('dialog', 3.5, focus=[449, 420, 264, 23], detail=[436, 407, 312, 40], pointer=[723, 429], click=False),
                 act('dialog', 2.7, [627, 679, 272, 95])),
            save(), check([2])
        ])
    elif key == 'repair':
        verify_pdf(key, 6)
        write('repair-pdf', [
            step('copy', view('start', 2), act('open', 3.5, open_file)),
            step('check', view('menu', 1.2), view('menu', 3, detail=pages)),
            step('menu', act('menu', 3.1, [0, 0, 240, 99]), view('files', 1.3)),
            step('repair', act('files', 4.7, [11, 161, 291, 106], [28, 196, 255, 35])),
            check([6], 'verify')
        ])
    else:
        raise ValueError(key)


def screenshot():
    # Compare the same selected rectangle at the actual Retina clipboard density.
    expected = Image.open(work / 'native-start.png').convert('RGB').crop((1636, 732, 2928, 2076)).resize((646, 672))
    actual = Image.open(work / 'native-result.png').convert('RGB')
    delta = ImageStat.Stat(ImageChops.difference(expected, actual)).mean
    print('PNG', actual.size, delta)
    assert actual.size == expected.size and max(delta) < 9 and min(ImageStat.Stat(actual).stddev) > 20

    def frame(name, seconds, **extra):
        return dict(file=f'native-{name}.png', seconds=seconds, **extra)

    def point(i):
        return [round(408.5 + 323.7 * i / 12), round(182.4 + 337.44 * i / 12)]

    drag = [frame('drag'+str(i), 0.2, pointer=point(i), drag=True, click=False,
                  **{'from': point(i - 1)}) for i in range(1, 13)]
    write('copy-region', [
        step('more', frame('start', 2.4), frame('more', 3.1, focus=[852, 10, 36, 36], detail=[668, 0, 232, 75])),
        step('screenshot', frame('tool', 1.6), frame('tool', 3.4, focus=[636, 230, 230, 35], detail=[616, 202, 266, 102])),
        step('drag', frame('aim', 2.5, detail=[291, 86, 318, 72]), frame('aim', 1, pointer=point(0), click=False),
             *drag, frame('drag12', 1.4)),
        step('copy', frame('accept', 1.6), frame('accept', 3.1, focus=[349, 110, 137, 32], detail=[323, 85, 251, 80])),
        step('check', frame('copied', 4, detail=[427, 478, 276, 111]), frame('copied', 1.4))
    ], mac=True)


for job in sys.argv[1:] or ['images', 'djvu', 'repair', 'native']:
    if job == 'native':
        screenshot()
    else:
        browser(job)
