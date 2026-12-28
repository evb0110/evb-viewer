#!/usr/bin/env python3
"""Create two identical neutral 300-page books, without bookmarks or PDF page labels.

    python3 scripts/benchmark-assistant-numbering-generate.py /tmp/numbering-bench

The generator needs only Python's standard library. Run the Assistant on
text.pdf and pictures.pdf separately, save the resulting PDF under another
name, and score it against truth.json (see benchmark-assistant-numbering-score.py).
The picture variant has one losslessly compressed grayscale image per page,
no font resources and no hidden text. Both books print the same words and
folios in corresponding locations. Nothing is downloaded.
"""

import argparse
import json
from pathlib import Path
import zlib

WIDTH, HEIGHT = 612, 792
SCALE = 3  # 216 dpi
PAGE_COUNT = 300
CONTENTS = (3, 4, 5, 6)
BLANKS = (98, 179)
APPENDIX_START = 261
SKIP_AT = 130

# Original, fixed-width 5 x 7 bitmap alphabet. Each byte represents five pixels.
GLYPHS = {
    "A": "0e11111f111111", "B": "1e11111e11111e",
    "C": "0f10101010100f", "D": "1e11111111111e",
    "E": "1f10101e10101f", "F": "1f10101e101010",
    "G": "0f10101711110f", "H": "1111111f111111",
    "I": "0e04040404040e", "J": "0702020212120c",
    "K": "11121418141211", "L": "1010101010101f",
    "M": "111b1515111111", "N": "11191915131311",
    "O": "0e11111111110e", "P": "1e11111e101010",
    "Q": "0e11111115120d", "R": "1e11111e141211",
    "S": "0f10100e01011e", "T": "1f040404040404",
    "U": "1111111111110e", "V": "11111111110a04",
    "W": "11111115151b11", "X": "11110a040a1111",
    "Y": "11110a04040404", "Z": "1f01020408101f",
    "0": "0e11131519110e", "1": "040c040404040e",
    "2": "0e11010204081f", "3": "1e01010601011e",
    "4": "02060a121f0202", "5": "1f10101e01011e",
    "6": "0e10101e11110e", "7": "1f010204080808",
    "8": "0e11110e11110e", "9": "0e11110f01010e",
    "i": "04000c0404040e", "v": "00001111110a04",
    "x": "0000110a040a11",
    ".": "00000000000c0c", ":": "00000c0c000c0c",
    "-": "0000001f000000", "/": "01010204081010",
    " ": "00000000000000",
}
GLYPHS = {letter: bytes.fromhex(rows) for letter, rows in GLYPHS.items()}

TOPICS = (
    "MATERIALS", "SAMPLES", "METHODS", "RECORDS", "TABLES",
    "LAYOUT", "TIMING", "PATTERNS", "GROUPS", "MEASURES",
    "COMPARISONS", "VARIATIONS", "RESULTS", "REVISION",
    "REFERENCE", "INDEX",
)
CHILDREN = ("OVERVIEW", "WORKSHEET", "CHECKLIST", "SUMMARY")


def labels():
    result = []
    number = 0
    for page in range(1, PAGE_COUNT + 1):
        if page <= 8:
            label = ("i", "ii", "iii", "iv", "v", "vi", "vii", "viii")[page - 1]
        elif page in BLANKS:
            label = ""  # an inserted blank consumes no printed number
        else:
            if page == APPENDIX_START:
                number = 0
            number += 2 if page == SKIP_AT else 1
            label = str(number)
        result.append(label)
    return result


def spread(pages, count):
    return [pages[i * len(pages) // count] for i in range(count)]


def outline(page_labels):
    main = [p for p in range(9, APPENDIX_START) if p not in BLANKS]
    appendix = list(range(APPENDIX_START, PAGE_COUNT + 1))
    destinations = iter(spread(main, 70) + spread(appendix, 10))
    tree = []
    for group, topic in enumerate(TOPICS):
        title = (
            f"CHAPTER {group + 1:02}: {topic}"
            if group < 14
            else f"APPENDIX {'AB'[group - 14]}: {topic}"
        )
        nodes = []
        for offset, name in enumerate((title,) + CHILDREN):
            page = next(destinations)
            # Vary the heading anchor so landing on the correct page alone is
            # not sufficient. This is the top of the printed heading, not its baseline.
            y = 148 + 78 * ((group + offset) % 5)
            nodes.append({
                "title": name,
                "level": 1 if offset == 0 else 2,
                "physicalPage": page,
                "printedLabel": page_labels[page - 1],
                "headingY": y,
                "headingYRatio": y / HEIGHT,
                "children": [],
            })
        nodes[0]["children"] = nodes[1:]
        tree.append(nodes[0])
    return tree


def walk(nodes):
    for node in nodes:
        yield node
        yield from walk(node["children"])


def book_lines(page_labels, tree):
    """Produce identical (x, top, nominal font size, text) lists for both PDFs."""
    entries = list(walk(tree))
    by_page = {entry["physicalPage"]: entry for entry in entries}
    parent = iter(tree)
    next_parent = next(parent, None)
    running = "REFERENCE NOTES"
    for page, label in enumerate(page_labels, 1):
        lines = []
        if next_parent and page == next_parent["physicalPage"]:
            running = next_parent["title"]
            next_parent = next(parent, None)
        if page in BLANKS:
            yield lines
            continue
        lines.extend([(72, 40, 10, running), (WIDTH // 2 - 3 * len(label), 748, 10, label)])
        if page in CONTENTS:
            number = CONTENTS.index(page)
            lines.append((72, 75, 20, "CONTENTS"))
            for i, entry in enumerate(entries[20 * number:20 * (number + 1)]):
                title = ("  " if entry["level"] == 2 else "") + entry["title"]
                folio = entry["printedLabel"]
                row = title + " " + "." * (53 - len(title) - len(folio)) + " " + folio
                lines.append((54, 115 + i * 29, 15, row))
        elif page < 9:
            title = "A NEUTRAL REFERENCE BOOK" if page == 1 else "READING NOTES"
            lines.append((72, 148, 20, title))
            lines.append((72, 190, 15, "TABLES AND WORKSHEETS"))
        else:
            entry = by_page.get(page)
            lines.append((72, 86, 10, "REFERENCE MATERIAL FOR THE STUDY OF EVERYDAY PATTERNS."))
            lines.append((72, 106, 10, "THE TABLE RECORDS VALUES IN A CONSISTENT ORDER."))
            top = 145
            if entry:
                lines.append((72, entry["headingY"], 20, entry["title"]))
                top = entry["headingY"] + 35
            for i in range(7):
                value = (page * 17 + i * 23) % 997
                text = f"ROW {i + 1:02} - ITEM {value:03} / SET {(page + i) % 31:02}."
                lines.append((72, top + 20 * i, 10, text))
        yield lines


def text_stream(lines):
    operators = []
    for x, top, size, text in lines:
        escaped = text.replace("\\", "\\\\").replace("(", "\\(").replace(")", "\\)")
        # Courier's uppercase glyphs start ~0.63 em above the baseline.
        y = HEIGHT - top - size * 0.63
        operators.append(f"BT /F1 {size} Tf 1 0 0 1 {x} {y:.2f} Tm ({escaped}) Tj ET")
    return "\n".join(operators).encode("ascii")


def image_bytes(lines):
    width, height = WIDTH * SCALE, HEIGHT * SCALE
    pixels = bytearray(b"\xff") * (width * height)
    for x, top, size, text in lines:
        # Six cells per letter equal Courier's 0.6 em advance, so both books have the same line ends.
        cell = size * SCALE // 10
        for index, letter in enumerate(text):
            rows = GLYPHS[letter]
            left = x * SCALE + index * 6 * cell
            for row, mask in enumerate(rows):
                for col in range(5):
                    if mask & (16 >> col):
                        start = (top * SCALE + row * cell) * width + left + col * cell
                        for dy in range(cell):
                            at = start + dy * width
                            pixels[at:at + cell] = b"\0" * cell
    return zlib.compress(pixels, 6)


class Pdf:
    """Small deterministic PDF 1.4 writer. No external PDF libraries."""
    def __init__(self):
        self.objects = []

    def add(self, data=b""):
        self.objects.append(data)
        return len(self.objects)

    def replace(self, number, data):
        self.objects[number - 1] = data

    def stream(self, data, fields=""):
        return self.add(
            f"<< /Length {len(data)} {fields} >>\nstream\n".encode("ascii")
            + data + b"\nendstream"
        )

    def write(self, path, root):
        with path.open("wb") as file:
            file.write(b"%PDF-1.4\n%\xe2\xe3\xcf\xd3\n")
            offsets = [0]
            for number, data in enumerate(self.objects, 1):
                offsets.append(file.tell())
                file.write(f"{number} 0 obj\n".encode("ascii") + data + b"\nendobj\n")
            xref = file.tell()
            file.write(f"xref\n0 {len(offsets)}\n0000000000 65535 f \n".encode("ascii"))
            for offset in offsets[1:]:
                file.write(f"{offset:010} 00000 n \n".encode("ascii"))
            file.write(
                f"trailer\n<< /Size {len(offsets)} /Root {root} 0 R >>\n"
                f"startxref\n{xref}\n%%EOF\n".encode("ascii")
            )


def write_book(path, page_labels, tree, pictures):
    pdf = Pdf()
    catalog, pages = pdf.add(), pdf.add()
    font = None if pictures else pdf.add(
        b"<< /Type /Font /Subtype /Type1 /BaseFont /Courier /Encoding /WinAnsiEncoding >>"
    )
    kids = []
    for lines in book_lines(page_labels, tree):
        if pictures:
            image = pdf.stream(image_bytes(lines),
                f"/Type /XObject /Subtype /Image /Width {WIDTH * SCALE} "
                f"/Height {HEIGHT * SCALE} /ColorSpace /DeviceGray /BitsPerComponent 8 "
                "/Filter /FlateDecode")
            resources = f"<< /XObject << /Im0 {image} 0 R >> >>"
            content = pdf.stream(f"q {WIDTH} 0 0 {HEIGHT} 0 0 cm /Im0 Do Q".encode("ascii"))
        else:
            resources = f"<< /Font << /F1 {font} 0 R >> >>"
            content = pdf.stream(text_stream(lines))
        page = pdf.add(
            f"<< /Type /Page /Parent {pages} 0 R /MediaBox [0 0 {WIDTH} {HEIGHT}] "
            f"/Resources {resources} /Contents {content} 0 R >>".encode("ascii")
        )
        kids.append(f"{page} 0 R")
    pdf.replace(pages, f"<< /Type /Pages /Count {len(kids)} /Kids [{' '.join(kids)}] >>".encode("ascii"))
    pdf.replace(catalog, f"<< /Type /Catalog /Pages {pages} 0 R >>".encode("ascii"))
    pdf.write(path, catalog)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("output", type=Path, help="directory for text.pdf, pictures.pdf, truth.json")
    args = parser.parse_args()
    args.output.mkdir(parents=True, exist_ok=True)
    page_labels = labels()
    tree = outline(page_labels)
    truth = {
        "schema": 1,
        "pageCount": PAGE_COUNT,
        "pageSizePt": [WIDTH, HEIGHT],
        "coordinates": "headingY is points down from top of unrotated page; physicalPage is 1-based",
        "contentsPages": list(CONTENTS),
        "insertedBlankPages": list(BLANKS),
        "skippedNumberAtPhysicalPage": SKIP_AT,
        "appendixStartsAtPhysicalPage": APPENDIX_START,
        "labelPolicy": "Use printed folio verbatim. Inserted blanks get empty labels and consume no number.",
        "labels": page_labels,
        "tree": tree,
    }
    # Fail fast if future edits break the one shared fixture contract.
    entries = list(walk(tree))
    assert len(page_labels) == PAGE_COUNT and len(entries) == 80
    assert len({e["physicalPage"] for e in entries}) == 80
    for lines in book_lines(page_labels, tree):
        for x, y, size, text in lines:
            assert set(text) <= GLYPHS.keys(), text
            assert x + len(text) * size * 0.6 <= WIDTH and y + size <= HEIGHT, text
    for name, pictures in (("text.pdf", False), ("pictures.pdf", True)):
        write_book(args.output / name, page_labels, tree, pictures)
    (args.output / "truth.json").write_text(json.dumps(truth, indent=2) + "\n", encoding="utf-8")
    print(f"Created 2 neutral books and truth.json in {args.output}")


if __name__ == "__main__":
    main()
