"""Independent readback of the synthetic process test outputs with pypdf."""
import os
from pathlib import Path
from pypdf import PdfReader

root = Path(os.environ["PILOT_EDIT_DIR"])


def read(name):
    pdf = PdfReader(root / f"{name}.pdf", strict=True)
    assert len(pdf.pages) == 2
    fields = {key: field["/V"] for key, field in pdf.get_fields().items()}
    assert len(fields) == 2
    widgets = []
    edits = {}
    for page_index, page in enumerate(pdf.pages):
        for ref in page["/Annots"]:
            annot = ref.get_object()
            subtype = annot["/Subtype"]
            ap = annot["/AP"]["/N"]
            assert ap.get_data()
            if subtype == "/Widget":
                widgets.append((page_index, annot["/Parent"]["/T"], annot["/Rect"], ap.get_data()))
                continue
            assert page_index == 0 and subtype not in edits
            edits[subtype] = annot["/NM"]
            if subtype == "/Highlight":
                assert annot["/QuadPoints"] == [
                    20, 180, 100, 180, 20, 166, 100, 166,
                    20, 160, 130, 160, 20, 146, 130, 146,
                ]
                assert annot["/CA"] == 0.5
            elif subtype == "/FreeText":
                assert annot["/Contents"] == "ܫܠܳܡܳܐ · שלום · café"
                assert b" Tj" in ap.get_data() or b" TJ" in ap.get_data()
                fonts = ap["/Resources"]["/Font"]
                assert len(fonts) >= 3
                for font in fonts.values():
                    font = font.get_object()
                    assert font["/ToUnicode"].get_data()
                    face = font["/DescendantFonts"][0].get_object()
                    assert face["/FontDescriptor"]["/FontFile2"].get_data()
            else:
                raise AssertionError(subtype)
    assert len(widgets) == 2
    return (fields, widgets), edits


baseline, empty = read("original")
assert not empty
fields, both = read("edit")
assert fields == baseline and set(both) == {"/Highlight", "/FreeText"}
assert len(set(both.values())) == 2
for name, expected in [
    ("undo", {"/Highlight": both["/Highlight"]}),
    ("redo", both),
    ("clear", {}),
    ("restore", both),
]:
    fields, edits = read(name)
    assert fields == baseline and edits == expected
print("pypdf: both fields, widget appearances, quads, note text, embedded fonts and identities verified")
