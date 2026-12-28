#!/usr/bin/env python3
"""Score a saved Assistant numbering/bookmarks result against synthetic truth.

    python3 -m pip install pypdf  # already used by desktop/tests/pilot_edit/readback.py
    python3 scripts/benchmark-assistant-numbering-score.py result.pdf /tmp/numbering-bench/truth.json
    python3 scripts/benchmark-assistant-numbering-score.py result.pdf truth.json --output score.json

The independent pypdf parser resolves indirect objects, destination page references,
named destinations and outline hierarchy. No app/product code or private documents
are required. The scorer does not OCR or change the result PDF. A missing Y (e.g. a
page-fit bookmark) is wrong, not silently treated as the top. The default 12-point
tolerance accounts for a model using glyph top versus line top; detailed exact
distances are also emitted. Set --y-tolerance 0 for exact points.

Exit status 0 = labels, tree order, geometry and all locations pass; 1 = score
has mismatches; 2 = unable to parse/score (not a pass).
"""

import argparse
from collections import Counter
import json
import math
from pathlib import Path
import sys


def occurrence(parent, title, counts):
    counts[title] += 1
    return parent + ((title, counts[title]),)


def path_json(key):
    return [{"title": title, "occurrence": number} for title, number in key]


def expected_outline(nodes, parent=()):
    counts = Counter()
    for node in nodes:
        key = occurrence(parent, node["title"], counts)
        if node["level"] != len(key):
            raise ValueError(f"Inconsistent truth level: {node['title']}")
        yield key, node
        yield from expected_outline(node["children"], key)


def finite_number(value):
    try:
        number = float(value)
    except (TypeError, ValueError):
        return None
    return number if math.isfinite(number) else None


def geometry(page):
    crop = page.cropbox
    unit = float(page.get("/UserUnit", 1))
    return {
        "widthPt": float(crop.width) * unit,
        "heightPt": float(crop.height) * unit,
        "rotation": int(page.get("/Rotate", 0)) % 360,
    }


def actual_outline(reader, nodes, parent=()):
    counts = Counter()
    previous = None
    for node in nodes:
        if isinstance(node, list):
            if previous is None:
                raise ValueError("Outline children without a parent")
            yield from actual_outline(reader, node, previous)
            continue
        title = str(node.title)
        key = occurrence(parent, title, counts)
        previous = key
        number = reader.get_destination_page_number(node)
        top = finite_number(node.get("/Top"))
        y = None
        physical_page = None
        if number is not None and 0 <= number < len(reader.pages):
            physical_page = number + 1
            page = reader.pages[number]
            if top is not None and geometry(page)["rotation"] == 0:
                # Destinations are PDF user-space, bottom-up, with absolute
                # coordinates. Compare points down from the visible crop top.
                y = (float(page.cropbox.top) - top) * float(page.get("/UserUnit", 1))
        yield key, {
            "title": title,
            "level": len(key),
            "physicalPage": physical_page,
            "headingY": y,
            "destinationType": str(node.get("/Type", "")),
        }


def score(reader, truth, y_tolerance):
    if truth["schema"] != 1 or len(truth["labels"]) != truth["pageCount"]:
        raise ValueError("Unknown or inconsistent truth schema")
    expected = dict(expected_outline(truth["tree"]))
    actual = dict(actual_outline(reader, reader.outline))
    labels = list(reader.page_labels)
    wanted = truth["labels"]

    label_mismatches = []
    for index in range(max(len(labels), len(wanted))):
        expected_label = wanted[index] if index < len(wanted) else None
        actual_label = labels[index] if index < len(labels) else None
        if expected_label != actual_label:
            label_mismatches.append({
                "physicalPage": index + 1,
                "expected": expected_label,
                "actual": actual_label,
            })

    width, height = truth["pageSizePt"]
    geometry_mismatches = []
    for index, page in enumerate(reader.pages, 1):
        info = geometry(page)
        if (
            not math.isclose(info["widthPt"], width, abs_tol=0.01)
            or not math.isclose(info["heightPt"], height, abs_tol=0.01)
            or info["rotation"] != 0
        ):
            geometry_mismatches.append({"physicalPage": index, **info})
    geometry_bad = {entry["physicalPage"] for entry in geometry_mismatches}

    matched, missing, extra = [], [], []
    for key, node in expected.items():
        found = actual.get(key)
        if found is None:
            missing.append({
                "path": path_json(key), "physicalPage": node["physicalPage"],
                "headingY": node["headingY"],
            })
            continue
        page, y = found["physicalPage"], found["headingY"]
        page_delta = page - node["physicalPage"] if page is not None else None
        y_delta = y - node["headingY"] if y is not None else None
        correct = (
            page_delta == 0
            and y_delta is not None
            and abs(y_delta) <= y_tolerance + 1e-6
            and page not in geometry_bad
        )
        matched.append({
            "path": path_json(key),
            "expectedPage": node["physicalPage"], "actualPage": page,
            "pageDelta": page_delta,
            "pageDistance": abs(page_delta) if page_delta is not None else None,
            "expectedY": node["headingY"], "actualY": y,
            "yDeltaPt": y_delta,
            "yDistancePt": abs(y_delta) if y_delta is not None else None,
            "destinationType": found["destinationType"],
            "correct": correct,
        })
    for key, node in actual.items():
        if key not in expected:
            extra.append({"path": path_json(key), **node})

    # Dict insertion order is traversal order. Compare title paths including
    # duplicate sibling occurrences. Wrong titles or levels appear as missing
    # expected and extra actual; repeated child titles in different chapters
    # are distinct matches, not conflated by title.
    order_exact = list(expected) == list(actual)
    correct_count = sum(item["correct"] for item in matched)
    wrong_count = len(matched) - correct_count
    page_count_exact = len(reader.pages) == truth["pageCount"]
    return {
        "passed": (
            page_count_exact and not label_mismatches and not geometry_mismatches
            and not wrong_count and not missing and not extra and order_exact
        ),
        "pageCountExpected": truth["pageCount"],
        "pageCountActual": len(reader.pages),
        "pageCountExact": page_count_exact,
        "labelsExpected": len(wanted),
        "labelsExact": sum(a == b for a, b in zip(wanted, labels)),
        "labelMismatches": label_mismatches,
        "geometryMismatches": geometry_mismatches,
        "treeOrderExact": order_exact,
        "entriesExpected": len(expected),
        "entriesActual": len(actual),
        "entriesFound": len(matched),
        "entriesCorrect": correct_count,
        "entriesWrong": wrong_count,
        "entriesMissing": len(missing),
        "entriesExtra": len(extra),
        "yTolerancePt": y_tolerance,
        "locations": matched,
        "missing": missing,
        "extra": extra,
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("pdf", type=Path, help="saved result PDF, not original input")
    parser.add_argument("truth", type=Path)
    parser.add_argument("--output", type=Path, help="also write JSON report")
    parser.add_argument("--y-tolerance", type=float, default=12.0)
    args = parser.parse_args()
    if not math.isfinite(args.y_tolerance) or args.y_tolerance < 0:
        parser.error("--y-tolerance must be finite and nonnegative")
    try:
        from pypdf import PdfReader
    except ImportError:
        parser.exit(2, "The scorer needs pypdf: python3 -m pip install pypdf\n")
    try:
        truth = json.loads(args.truth.read_text(encoding="utf-8"))
        result = score(PdfReader(args.pdf), truth, args.y_tolerance)
        output = json.dumps(result, indent=2, allow_nan=False) + "\n"
        if args.output:
            args.output.write_text(output, encoding="utf-8")
        sys.stdout.write(output)
    except Exception as error:
        parser.exit(2, f"Could not score PDF: {error}\n")
    return 0 if result["passed"] else 1


if __name__ == "__main__":
    raise SystemExit(main())
