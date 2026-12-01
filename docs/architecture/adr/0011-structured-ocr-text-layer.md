# ADR 0011: OCR writes its text layer from a structured page layer

- Status: accepted

## Context

Each OCR pass used to ask Tesseract for three outputs of one page: its
text-only PDF, its TSV and, for early print, its hOCR. The writer copied the
PDF's text into the document, then patched it: early-print word edits were
located by the order of `TJ` operators, and each word was refitted to the
TSV's ink box by pairing operators with TSV rows. Both patches depended on
Tesseract writing exactly one operator per non-empty TSV word, which it does
not for a word whose baseline has no length, and the pairing silently gave up
when the counts differed. Greek micro-sign repair rewrote every `µ` on a page
recognized with a Greek model, including units such as `10 µm`. A checkpoint
kept the page PDF, its TSV-derived words and the edits to reapply.

The hOCR alone carries everything the writer needs: blocks, paragraphs, lines
with their baseline or text angle, and words with their boxes and reading
direction (W3.1 PR A proved it holds the TSV's words, boxes and grouping on
the shipped engine).

## Decision

Every OCR pass writes hOCR and nothing else (`IOcrPassPlan.runtime` has no
output switches; `hocrCharBoxes` adds character boxes, which only the
early-print passes request, with `lstm_choice_mode` at Init). Recognition reads
the hOCR (`readHocrPages`) and builds one `OcrStructuredPageLayer` per page
(`packages/ocr-core/ocrPageLayer.ts`): the raster size, an optional
preprocessing inverse and blocks of lines of words. Early-print edits replace
word text by the word's place in hOCR order before the layer exists, and the
micro sign becomes μ only in a run of letters whose other letters, marks aside,
are all Greek, or that is the sign alone in a word a Greek model read: `µέτρο`
reads `μέτρο`, while `µm`, `3Ω/µm` and `мµ` keep the sign.

### Wire contract

`@contracts/ocrStructuredPageLayer` and `native/pdf-page-ops/src/ocr_layer.rs`
define the same shape and refuse the same layers:

- `rasterWidthPx`, `rasterHeightPx`: at least one pixel, at most 10^9;
- `preprocessInverse`: optional `[a, b, c, d, e, f]` mapping the recognized
  raster's pixels to the rendered raster's (`x' = a x + c y + e`,
  `y' = b x + d y + f`), finite and invertible;
- `blocks[].lines[]`: `bbox`, `direction` (`ltr` or `rtl`), and `baseline`
  (`slope`, `intercept`) or `textAngle` in degrees, never both;
- `lines[].words[]`: `text` (non-empty, no Unicode `White_Space` at either
  end, no control characters), `bbox`, `direction`, `spaceAfter`.

Every box is exactly four numbers and lies within the raster with positive
extent, and the inverse is exactly six; unknown fields, `null` for an optional
field, empty lines and empty blocks are refused (while a top-level `blocks: []`
list is accepted as a zero-word page no-op), and no list holds more than
100,000 items. The bytes are UTF-8 without a byte order mark, so malformed
UTF-8 and lone surrogates are refused. `native/protocol-fixtures/pdf-page-ops-ocr-structured-layer.json`
and the edits of it each side must refuse or accept,
`pdf-page-ops-ocr-structured-layer-cases.json`, are read by both test suites. Text-layer instructions name each page's layer
(`{pageNumber, source}`): a file path on desktop, an index among the request's
page layers in the browser, so both hosts keep their existing file transport.

### Font

The writer draws every word in Tesseract 5.5.3's glyphless `pdf.ttf`, vendored
at `native/pdf-page-ops/src/tesseract/pdf.ttf` (572 bytes, SHA-256
`c7845420925a23d88ed830a63957b8af85a66a8daf8d9fc90e843673b2ef1a59`, identical to
the copy in the pinned source tarball and in the tessdata archive) and compiled
in with `include_bytes!`. It adds the object graph Tesseract's PDF renderer
writes: Type0 `GlyphLessFont`, Identity-H, a CIDFontType2 with `DW 500`, a
FontDescriptor (ascent 1000, descent -1, FontBBox `0 0 500 1000`), the font file
unfiltered with `Length1 572`, the same ToUnicode CMap, and the `CIDToGIDMap`
sending every code to glyph 1, as the pinned engine's zlib deflated it (210
bytes, kept as a constant). Its dictionaries, values and stream bytes are
Tesseract's, so `font_graph_fingerprint` gives a direct-written layer and a
layer copied from a Tesseract page PDF one fingerprint: a document that already
holds the font from earlier layers reuses that object, a page that already
names it keeps its name, and a font only the replaced EVB layer selected leaves
the page's resources with it. When seeding the shared font cache,
`seed_ocr_font_cache` scans the append base's reachable objects for Type0
`GlyphLessFont` dictionaries and fingerprints at most 16
(`MAX_SHARED_FONT_CANDIDATES`) candidates, reusing the first match across
every page of the write. Within that candidate bound, pages written in any
order, in any number of revisions, share one font.

### Content

One marked stream (`% EVB_VIEWER_OCR_LAYER_BEGIN` ... `END`) per page, first in
the page's contents: `q`, one `cm` placing the layer's text space in the page,
one `BT 3 Tr ... ET` per block, `T*` before each later line, and per word `Tf`,
`Tz`, `Tm` and a show of its UTF-16 codes plus a trailing space when
`spaceAfter`. A layer draws at most 1,000,000 operations in at most 32 MiB,
half of the 64 MiB its readers decode; the writer encodes it one operation at a
time and refuses a layer past either bound before it is built whole.

- **Text space.** The layer draws in the displayed page's points, y up: word
  boxes are the raster's pixels scaled to the page view, as Tesseract's page
  PDFs drew them at the raster's resolution. The `cm` then only turns and
  offsets the view (CropBox or MediaBox, `/Rotate` 0, 90, 180 or 270) and, when
  present, applies the preprocessing inverse conjugated into those points; it
  never scales. PDF.js measures the space it makes from a combining mark's
  advance without the `cm`, so a scaling `cm` (raster pixels at 300 DPI need
  0.24) made pointed Hebrew read as separate letters in EVB's PDF.js text.
  `/UserUnit` scales paper, not the view the raster was rendered from, so it
  does not enter.
- **Lines.** An upright line stays axis-aligned: each word's glyph box
  (descent to ascent) is exactly its ink box, as the fitted layers drew it.
  hOCR's baseline slope is Tesseract's fit to the line's ink; turning words by
  it, one by one or all along the baseline as Tesseract's own PDFs set them,
  made PDF.js put each word of a 3° line on a line of its own and Poppler split
  words, where the upright words read as written. Only a text angle turns the
  text matrix; the word is then the turned rectangle whose bounding box is its
  ink box, so a quarter-turned word runs along its box. When no such
  rectangle keeps a quarter of the box's extent each way, the one that keeps
  it shrinks about the box's centre until its bounding box fits the word's box. The baseline
  stays in the layer as recognition read it.
- **`Tz`.** Each UTF-16 code is one CID of one 500-unit advance, so `Tz`
  stretches the word's code count, trailing space excluded, over the run: a
  surrogate pair counts two, as the show draws two codes. `Tf` and `Tz` are at
  least 0.001, so a box too thin or too low to measure never writes `0 Tf` or
  `0 Tz`.
- **Right to left.** A right-to-left word mirrors its text matrix from the
  run's right end and keeps its codes in logical order, as Tesseract writes
  it. When it holds right-to-left letters each character is shown at its own
  origin after a sub-point size step that makes PDF.js start a run (not before
  a combining mark), since PDF.js joins adjacent shows before its bidi pass:
  the shape earlier layers reached after the overlay repair. A character
  beyond the Basic Multilingual Plane is one show of its surrogate pair,
  advancing two codes, so every show decodes as valid UTF-16.
- **Zero words.** A layer without words is not a reading of the page: the
  page is left as it is, its earlier layer included.

### Checkpoints

A desktop checkpoint (`CHECKPOINT_VERSION` 6) is `page-N.layer.json`, the bytes
the writer reads, and `page-N.json`, the record with the layer's SHA-256 and the
page's diagnostics. Restoring or writing a page reads the layer back, refuses
it unless its digest and the contract both hold, and recognizes the page again
otherwise. Browser checkpoints (version 2) store the same pair in OPFS and
verify the digest when finalization reads a page back. The recipe version in
the desktop job fingerprint moved to 6, so no earlier checkpoint is resumed.

### Kept permanently

Saved PDFs keep every layer earlier versions wrote. The visibility scan,
`evb_ocr_layer_lines` (which reads `BT`, `T*`, `Td` steps and per-glyph `Tm`),
`ocr-text-visibility`, legacy `EVBOcr_` fonts and line-wide ActualText repair
stay, so those layers remain readable, searchable and replaceable; they are
not compatibility code with a removal condition.

### Deleted

`tesseractTsv.ts`, the hOCR/TSV parity check and its WASM test, the PDF and
TSV output switches, `apply_ocr_word_edits`, `fit_ocr_word_geometry`, the
`wordEdits`, `wordGeometry` and page-level `preprocessInverse` instruction
fields (Greek micro-sign normalization moved from the writer instruction flag
to `normalizeGreekMicroSign` in `packages/ocr-core/ocrPageLayer.ts`),
`OcrFontMetrics`, the overlay writer's OCR font cache and marker plumbing,
checkpoint PDF sidecars and `pdfSha256`.
The engine binary still embeds `pdf.ttf` and its `-r3` CLI still resets the PDF
and TSV switches per call; both belong to the pinned engine artifact, and the
tessdata archive keeps its `pdf.ttf` so its pinned checksum holds.

## Consequences

- A word's position, text and font no longer depend on matching Tesseract's
  operators to its TSV; the layer the checkpoint stores is the layer written.
- On the same Tesseract passes (English, unpointed and pointed Hebrew,
  vocalized Arabic, a page skewed 3°), the fitted layers and this writer's
  read the same in EVB's PDF.js text, Poppler (`pdftotext`, `-layout`, `-raw`)
  and PDFKit. A letter carrying two marks (shadda and a vowel) separates from
  the next in EVB's PDF.js text in both, since every code takes one advance.
- Changing the font graph changes the fingerprint and stops sharing the font
  with earlier layers; the fixture test against a legacy layer guards it.
