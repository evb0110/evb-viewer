# EVB PDF.js artifact

This directory contains the complete generated `pdfjs-dist@6.3.323` package
from the public EVB fork at
`https://github.com/evb0110/pdf.js`, commit
`f9756ac9b35476f01bc135c5c9e60e9909e400be`, tree
`4759f8eb533ab58239c0f24f1a384a1c13540c1d`, branch
`evb-fix-rotated-tz-selection`, based on the idle range-chunk purge pin at
`0c9205710b`. The fork rebases the EVB changes onto upstream `v6.3.289`.

The generated fork metadata keeps `sourceVersion: 5.7.284` to identify the
original EVB fork base. The upstream rebase is identified separately by the
receipt in `provenance.json` and the generated source commit and tree fields.

The tarball is installed only through the `file:` dependency in the root
`package.json`. It is not published to npm. The complete package stays here so
its bytes and generated contents can be reviewed. Product builds copy only the
worker and runtime assets they need into `public/pdf/` and `dist-electron/`.

Run `pnpm install --frozen-lockfile`, `pnpm run verify:pdfjs-provenance`, and
`pnpm run copy:pdfjs` after updating the artifact. Rebuild it from a clean,
full-history fork checkout with the commands recorded in `provenance.json`.
The receipt and sorted manifest must be regenerated with every artifact update.
The fork's license and bundled third-party inventory remain in the package.
Human legal review is still required for modification notices and third-party
license sufficiency.

The OCR repair preserves encoded spaces between touching word boxes and keeps
selection aligned with horizontally reflected text. The source tests cover
overlap, rotation and vertical-font controls.

`page.render()` accepts `hiddenAnnotationIds`, a `Set` of annotation ids as
`getAnnotations()` reports them. PDF.js leaves those annotations' appearances
out of the canvas and keeps every other annotation, so the viewer and its
thumbnails can draw editable annotations from the EVB store without reading
the render task's private operator list.

`page.render({useRequestAnimationFrame: false})` uses the existing promise
scheduler for offscreen OCR rasters. Display content and annotation visibility
stay the same; rendering can continue when hidden tabs receive no animation
callbacks. Default viewer rendering still follows animation frames.

This pin backports upstream [PR 22164](https://github.com/mozilla/pdf.js/pull/22164).
Aborting a range-backed load preserves the request rejection, while a separate
observer handles discarded background promises. Worker termination yields to
those rejections before cleanup, so replacing a document can await its teardown.

`XRef.readXRefStream()` decodes cross-reference stream entry offsets using
base-256 arithmetic with `Number.isSafeInteger()` validation instead of 32-bit
bitwise shifts, allowing range-backed PDF 1.5+ files with >2 GiB, >4 GiB, and
>10 GiB cross-reference stream offsets to open without truncation.

`page.getTextContent()` and `page.streamTextContent()` accept request-scoped
`textBox: 'view' | 'media'` (default `'view'`), `applyActualText?: boolean`
(default `false`), and `includeAnnotationText?: boolean` (default `false`).
Passing `textBox: 'media'` evaluates against the page's resolved inherited
MediaBox (propagating into nested Form XObjects) without mutating `page.view`,
viewport, render, or concurrent requests. Passing `applyActualText: true` honors
inline and named `/Properties` `/ActualText` replacement scopes, emits
replacement text once per admitted span in logical Unicode order, suppresses
covered glyph text, marks replacement items with `actualText: true`, and sets
`hasUnsupportedActualText: true` when a non-empty or malformed `/ActualText`
replacement cannot be associated with a source span. Passing
`includeAnnotationText: true` also extracts text from visible/printable
annotation normal appearance streams (`/AP /N`), skipping Hidden and NoView
annotations while honoring `textBox` and `applyActualText`. Form XObjects are
only cached as empty when proven to contain no source text operators.

`Font.charsToGlyphs(chars, remember = true)` accepts an optional `remember`
flag guarding only `this.#charsCache.set(chars, glyphs)`. Both calls inside
`PartialEvaluator.getTextContent()` (normal text and active `/ActualText`) pass
`false` so dense text extraction stays within bounded worker heap limits while
canvas rendering keeps the default whole-string cache and unchanged pixels.

`PartialEvaluator.getTextContent()` resolves named `/Properties` resources when
handling `OPS.beginMarkedContentProps` so indirect property lists emit their
`/MCID`-derived `id` identically to inline marked-content property dictionaries.

`PDFDocumentProxy.cleanup()` releases the range chunks of a document opened
with `disableAutoFetch` when the worker has no running task, image decode,
font translation or range request. The progressive prefix and the parsed XRef
sections and trailers stay resident, so an open range-backed document returns
to its post-open footprint at each idle cleanup. Later reads fetch released
chunks again through PDF.js `MissingDataException` boundaries. Cached
annotation appearances and generated widget fonts load their bytes before use.
`ObjectLoader` skips an unreadable object in range-backed files above 32 MiB
instead of loading the whole file.

`PartialEvaluator.getTextContent()` normalizes both orthogonal axes in
`applyInverseRotation()` instead of dividing both coordinates by the horizontal
scale alone, preventing rotated or deskewed text layers with per-word horizontal
scaling (`Tz`) from splitting words into spurious end-of-line chunks.
