# OCR

EVB Viewer recognizes text with one engine on every platform: the pinned
Tesseract and Leptonica compiled to WebAssembly (`public/wasm/evb-tesseract.*`,
built by `scripts/build-tesseract-wasm.sh`), reading pinned `tessdata_best`
models. The desktop app and the browser run the same OCR job code, so the same
raster and options produce the same words, boxes and text layer.

`packages/ocr-core` holds the job: `recognizeOcrPages` renders each page
once through the host's raster port, sends it to the host's engine pool with
the typed pass plans (`IOcrPassPlan`, `packages/contracts/browserOcrEngine.ts`)
that `tesseractRecipe` builds (running a single pass for one script, or
streaming one pass per script in warm-engine ping-pong order across each lane
when a selection spans multiple scripts and fusing the per-script hOCR
trees with `multilingualFusion.ts`), rereads all-Latin early print from the
same raster, releases the raster when the page settles or on cancel, and hands
each recognized page's single structured layer to the host's text-layer writer;
`createTesseractEngine` is the engine worker body, which builds each pass's
command line from its plan and keeps one warm instance per `initKey` (see
[Engine](#engine)).
It also holds hOCR reading, Stage 1 multi-script fusion (`multilingualFusion.ts`),
the structured page layer built from it (`ocrPageLayer.ts`), the existing-text
classifier, early-print reading and the dictionary decoder. A host supplies the
ports:

| Port              | Desktop                                                                                       | Browser                                                                                |
| ----------------- | --------------------------------------------------------------------------------------------- | -------------------------------------------------------------------------------------- |
| Page raster       | Poppler `pdftoppm` PPM, cleaned by native `evb-scan-cleanup`                                  | PDF.js tiles, cleaned by the scan-cleanup WASM                                         |
| Engine pool       | worker threads in one Electron utility process (`ocrEnginePool.ts`, `ocrEngineHostClient.ts`) | Web Workers (`browserOcrEngineClient.ts`)                                              |
| Text-layer writer | page layer checkpoints, then `pdf-page-ops ocr-text-layer`                                    | page layer checkpoints in OPFS or memory, then a page-ops append in the storage worker |

A desktop job runs in the main process on the shared job registry; the
engine never runs in the main process. Each engine lane is a worker thread in
one dedicated utility process (`ocrEngineHost.ts`), so Tesseract's WebAssembly
heaps and any crash stay out of main. The process starts with the first lane
and exits once its last lane has ended, which returns all of its memory to the
system; the next lane starts a fresh one. If it dies on its own, every page it
was recognizing fails with its exit code and the next page starts a new one.
Main keeps the pool and its broker charges. Its pool has desktop's OCR page slots,
which scale with cores and memory (one on hosts with at most 4 GiB); a job
recognizes as many pages at once as the slots allow within the job broker's
CPU tokens. The pool charges the main broker for each worker: a pass needs
`2.5 * modelBytes + wasmHeap`, the installed sizes of the models it loads and
192 MiB plus 12 bytes per page pixel, plus the bytes of the other models its
engine still keeps. A worker holds the most any of its passes needed, since
WebAssembly memory never shrinks and loaded models stay, plus one CPU token
while a pass runs. Its memory stays charged while it waits warm and is
released once it has exited; work waiting for memory ends idle workers, and
warm workers that are themselves waiting for more, whose pass then starts
again on a fresh worker. A lane that does not fit waits for memory other work
holds. A pass goes to an idle worker whose warm instance has its `initKey`
before any other idle worker, so pages in one recipe skip instantiation and
model mounting. Workers report the linear memory their instance retains and
the most any of their instances reached, and the pool charges the larger.
Canceling, or a pass past three minutes, ends the busy
worker from the utility process, since a worker inside Tesseract cannot read
messages; idle workers end after a minute, and the utility process with the
last of them. Every recognized page is checkpointed as its structured layer
with the layer's SHA-256, so an interrupted job resumes after the pages it
finished (see [Text layer](#text-layer)).

Page selection runs before any model is installed: each checkpoint batch first
classifies its pages and validates the checkpoints of an earlier run, then
installs only the models of the languages that the pages left to recognize
require (`prepareLanguageModels`), so a job whose pages all keep their text or restore
from checkpoints downloads nothing. `ocr-text-visibility` (schema version 4;
visibility-only reads run in bounded 256-page windows on desktop through a
reusable WASM session and in bounded 256-page windows in browser, while desktop
`withEvbOcrText: true` requests run in a single pass) measures `imageCoverage`
(qualifying drawn raster images, including 1-bit `ImageMask` scans and images
inside Form XObjects, excluding tiny fills, clipped thumbnails, optional `/OC`
images, and strongly sheared transforms), `bitonalImageCoverage`
(qualifying 1-bit monochrome scans), and `rotation` (`0`, `90`, `180`, or `270`).
A page whose only visible painted text is a page number or short header/stamp
(`<= 40` non-whitespace characters beside `>= 15%` 1-bit monochrome scan
coverage, so ordinary small/medium captioned photos `< 45%` stay `native-text`)
or sparse painted text beside a dominant raster (`<= 300` non-whitespace
characters beside `>= 45%` image coverage, covering color/grayscale scans and
full-page figure plates) is recognized while keeping its original visible text
untouched; both desktop and browser require usable painted-text boxes before
scheduling a hybrid page (skipping it with a warning diagnostic if the geometry
probe is unavailable). On repeat runs over an existing EVB layer, both pipelines
probe a zero-copy PDF view overlaid with an incremental append that omits marked
EVB OCR streams (`--strip-evb-ocr-increment`), so painted folios and footnotes
are extracted directly even if an earlier EVB layer overlapped them, and OCR
words whose normalized displayed-page boxes overlap painted text are dropped
before writing so folios, headers and footnotes are never duplicated. The renderer learns that the job started
once those models are ready, or once the job ended without needing any; a job
that fails or is canceled before then, in its text probe for instance, reports
that failure and its error code as its start result.

Poppler renders pages in batches. After selection, checkpoint validation and
page-size probing, the pages left to render are grouped into runs of
consecutive pages whose resolved `pdftoppm` switches are equal (resolution,
crop box, annotations included, no crop window or scaling) and that share a
planned Primary-first script pass key (`getMultilingualPassPlanKey`), at most
`OCR_RASTER_BATCH_CHUNK_SIZE` pages (`packages/ocr-core/ocrRasterBatches.ts`).
Lanes take pages grouped by planned script pass key, so a run's pages are read
one after another and none waits on disk while another language set runs.
A run renders in one `pdftoppm` process when a lane first needs one of its
pages, with the switches single-page renders use
(`buildPdftoppmRenderArgs`, shared with Scan Cleanup; OCR renders annotations,
Scan Cleanup hides them), so each page's PPM is byte-identical to a single-page render.
Each output is checked against its own page's limits. The run holds one broker
lease, with memory for its largest page (`w * h * 3` plus 64 MiB). Its summed
rasters, with those of every page raster still on disk (batched or rendered
alone, from the start of its render until its file is deleted), must fit the
free-scratch budget Scan Cleanup uses; otherwise its pages render one at a
time. A page with unknown or oversized geometry renders alone; while its
raster is on disk, an unknown-size page counts as the largest raster the
renderer accepts (45 megapixels of RGB). A failed
run removes the pages it already published and renders each of its pages
alone, with the qpdf repair a single page may use. One
`pdf-page-ops ocr-text-layer` call writes the searchable layer for the whole
document. Saved PDFs, search, selection and DOCX export consume the resulting
logical text.

## Browser OCR

The browser workspace runs the same job and engine as desktop. Pages are
rendered by PDF.js (`browserOcrRaster.ts`) at the resolution desktop's rule
picks (`ocrRenderDpi`), in RGB on white with annotations, tiled below browser
canvas limits and assembled into one raster. PDF.js and Poppler resample scans
slightly differently, so difficult pages can read a few words differently;
measured against reference text, the two rasters recognize equally well
overall. Neither supersampling the PDF.js raster nor reading the embedded
image directly improved on it.

OCR rasters use the renderer's promise scheduler, with
`useRequestAnimationFrame: false`, so hidden tabs do not wait for a repaint.
Render continuations yield through the shared task queue between operator
chunks, allowing input and cancellation events to run before a tile finishes.
Rendering intent stays `display`, preserving visible content and annotations.
The browser may still freeze or discard the entire page, and system sleep
stops browser work.

Recognition runs in a pool of engine workers sized from the device's cores and
memory (`browserOcrEngineClient.ts`); canceling ends a busy worker, since a
worker inside Tesseract cannot read messages. Each lane is sized from the
largest page the job recognizes at its own resolution (`area * dpi^2` per
page, not the job's finest resolution over the largest page) and books its
models (including every sub-language closure via `withOcrModelSublanguages`),
the early-print rereading models when an all-Latin page may need them, and the
lane's one page-owned raster kept across passes. A page owns its raster from render until it settles: each
engine request takes a copy, and the page's own raster is released (its tiles
closed) when its final pass finishes or on cancel, so early-print rereads and
multi-script passes read the same pixels without rendering or cleaning the page
again. Models download, after page selection and only for the pages left to
recognize, from the pinned tessdata_best revision on GitHub into Cache Storage,
are checked against the registry digests on arrival and when a worker loads
them, and one download serves every caller in the tab and across tabs
(`browserOcrModels.ts`). The browser offers every language in the registry, as
desktop does.

Page selection uses the shared `selectOcrPagesByExistingText` with the page-ops
WASM visibility report and PDF.js text. Visibility and layer catalog reads use
the stored PDF by range. The job holds a Blob for raster ranges and a source
revision token, rather than a whole-PDF buffer. Its recognized page layers are
appended to the document's own file by page-ops in the storage worker. Applying
the result commits the receipt with `extend` only while its source revision
still matches; releasing an uncommitted receipt cuts the tail. No whole-PDF
request budget limits recognition or this append.

Early print reads as on desktop: a page with the long-s signature runs `ita_old`
first on the page's own raster; only when `ita_old` confirms geometrically aligned
`ſ` under base in-word `f` does it download and run the character-level reread and
`fra` (omitting `fra` when the selected language is already `fra`), with the same
dictionary (`readEarlyPrintDictionary`), and applies the planned word edits to the
page's layer before it is checkpointed.

Preprocessing runs as on desktop, with the scan-cleanup WASM engine in the
same engine worker before Tesseract: a `preprocess` request cleans the
assembled raster with the shared pinned options
(`packages/contracts/scan-cleanup/ocrPreprocessing.ts`), so "Off" still
normalizes polarity and "Clean scan" runs full cleanup. The cleaned page
returns as PGM or PPM, which Leptonica decodes to the same image as desktop's
8-bit PNG; on the same raster both produce the same pixels and words. Output
of another size or with an unusable inverse transform is recognized from the
rendered page with an `OCR_PREPROCESSING_FAILED` diagnostic, as is a cleanup
that stops or exceeds the three-minute pass limit (desktop allows its
multithreaded engine 30 seconds). The preprocessing worker
(`browserOcrEngineClient.ts`) runs the engine `scanCleanupEngineVariant.ts`
picks: the threaded `evb-scan-cleanup-threads.wasm` on a cross-origin
isolated page with `SharedArrayBuffer` in a 64-bit browser with at least two
cores and no low-memory profile, otherwise the single-threaded engine, which took up to 14 seconds on
a 300 DPI letter page. The inverse transform travels with the
recognized page in its structured layer as `preprocessInverse`, including for
an early-print reread of the same cleaned raster. Lane admission
counts the cleanup engine's memory (16 bytes per pixel for polarity, 40 for
clean) beside Tesseract's, since WASM memory never shrinks.

## Language models

Select 1 to 4 languages present in the document (`OCR_MAX_LANGUAGES_PER_PAGE = 4`).
Desktop IPC, the browser capability, the OCR popup and the assistant's `ocr.start`
schema all share `validateOcrLanguageSelection` (`packages/contracts/ocrLanguages.ts`),
accepting 1 to 4 distinct registry codes in order (first = **Primary**) and
rejecting empty lists, duplicates, invalid codes or requests with more than 4
languages before mutating draft settings or starting OCR. In the searchable
picker (`OcrPopup.vue`, `useOcrPopupPresenter.ts`), the first selected language
carries a **Primary** badge, secondary selected languages offer a one-click
**Make primary** promotion control that moves them to index `0` while keeping
the remaining order, selecting more than one language shows a non-blocking note
explaining Primary layout ownership and that each additional writing system adds
a recognition pass, and existing draft multi-language selections normalize cleanly
once platform language inventory loads (pruning unavailable or invalid entries
before applying the 4-language cap and falling back to an available default if
none remain, without blocking OCR). Missing models and
their sub-language closures (`withOcrModelSublanguages`) download once page
selection has found pages that need recognition, only for those pages'
languages. Single-language and multilingual recognition use the same pipeline
and text-layer writer.

English and Russian are bundled for offline use. Other languages in
`packages/contracts/ocrLanguages.ts` download from the pinned `tessdata_best`
revision on first use. Downloads must match the registry's SHA-256 digest before
atomic publication into the profile's tessdata directory. Concurrent requests
share a download; canceling one request does not abort other waiters.

The registry gives each language its script (Latin, Cyrillic, Greek, Georgian,
Hebrew, Arabic or Syriac), its reading direction and its `tessdata_best`
source. The page-text classifier and right-to-left handling read those fields
instead of keeping their own lists. An existing EVB layer does not record the
language it was recognized in, so under `missing-only` the classifier keeps
readable text whose letters belong to any offered script, whichever language
runs now: Arabic OCR over a document keeps its Hebrew pages. Digits and marks
several scripts share, such as the Arabic tatweel, count for no script.
Georgian, Lithuanian, Latvian, Icelandic and
Albanian were added after the clean-page benchmark (MLOCR-02). Lithuanian,
Latvian, Icelandic and Albanian read back from recognition and the PDF.js text
layer with no character or word error; Georgian read with 0.09% character and
1.48% word error. Biblical Hebrew (`hbo`, upstream `script/Hebrew`) measured
10.97% character error in a clean-page probe and is not offered. A new model also needs a new
`tesseract-tessdata` runtime archive pinned in `scripts/runtimeBinaryManifest.ts`,
because the resource generator rejects a registry model missing from it.

In the browser, a full site store ends the run with `OCR_STORAGE_QUOTA_EXCEEDED`:
a model the page, an early-print reread or an engine worker's repair cannot
store, and page checkpoints once the store is full and their bounded memory
fallback is spent. It is not retried, since downloading again cannot free
space. The OPFS worker reports every engine's full-store error, such as
Firefox's `NS_ERROR_DOM_QUOTA_REACHED`, as `QuotaExceededError`.

Latin keeps the selection code `lat` but recognizes with upstream
`script/Latin`, whose character set includes æ, Æ, œ and Œ. Its pinned data is
101.4 MB rather than `lat`'s 9.7 MB. On the 39 transcribed lines of the 1835
missal fixture, faithful character error fell from 1.87% to 0.06%; the
single-thread production recognizer took 3.8 seconds instead of 2.3 seconds.
Recognition quality takes priority over the larger first download and slower run.
In a hidden real-app run of the same page, saved-layer character error fell
from 1.68% to 0.13%, with all 14 æ and both œ retained instead of none.

The packaged app seeds and repairs its models from bundled resources.
Development uses the repository's resources directory. Neither the model directory nor download origin is a
supported environment override in the app.

A model's own config can ask Tesseract to load other models beside it
(`tessedit_load_sublangs`). Tesseract reads them from the same directory and,
when one is absent, silently recognizes without it. `OCR_MODEL_SUBLANGUAGES`
in `packages/contracts/ocrLanguages.ts` records each pinned model's sub-languages, and every model
download, installed state, bundle and engine mount uses its closure
(`withOcrModelSublanguages`); the `-l` list stays the user's selection. Modern
Greek loads Ancient Greek: without `grc`, `ell` read `και` as `καὶ` and `Ο` as
`0`, roughly doubling word error on the quality corpus. Serbian is advertised
as Cyrillic, so its `srp_latn` is kept out with `-l srp+~srp_latn`; four clean
Serbian pages had zero faithful character error with or without the Latin
model.

Model changes must update the registry, pinned digests, sub-languages,
development resources and packaging selection together. The resource generator
checks those inputs, including each model's `tessedit_load_sublangs`.
Portuguese uses the upstream shared Portuguese model, including Brazilian
Portuguese.

### Multi-script recognition and fusion

The first selected language is **Primary** and governs column and paragraph
layout direction (`resolveTesseractLanguageConfig` preserves Primary-first
selection order rather than hoisting RTL languages ahead of LTR ones).
`planMultilingualScriptPasses` (`packages/ocr-core/multilingualFusion.ts`)
groups a page's selection by registry `script`, Primary's script first, omitting
languages whose model closure an earlier language of the same script already
mounts (`ell+grc` runs as `ell`).

- **Single-script selections** (one language or several languages in one script,
  such as `['eng', 'fra']`) run a single Tesseract pass with zero fusion
  overhead. Early-print rereads (`canReadEarlyPrintForSelection`) remain gated
  strictly to all-Latin selections.
- **Multi-script selections** (more than one script pass, such as
  `['eng', 'heb']`, `['heb', 'eng']`, or `['eng', 'rus', 'ell']`) stream
  per-page across all lanes without cross-page chunk barriers (still checking
  `restorePage` first so restored checkpoints are never rasterized). On the
  normal path, each page renders once and keeps its page-owned raster across
  all script passes (if browser scan preprocessing fails, `browserOcrJob` falls
  back to a raw re-render before recognition). Each lane orders a page's script
  passes in warm-engine ping-pong order (continuing from its last warm
  `initKey`, with odd lanes starting reversed so half the pool warms each
  script immediately), while `ocrEnginePool` prefers idle workers matching the
  requested `initKey`. After a page's final pass, `fuseMultilingualHocrPages`
  fuses the per-script `IHocrPage[]` readings in canonical Primary-first order
  on Primary's layout skeleton (see
  [ADR 0012](adr/0012-multilingual-ocr-fusion.md)), `buildOcrPageLayer` builds
  one `OcrStructuredPageLayer` (applying Greek-only `µ -> μ` per word and
  enforcing the 16 MiB serialized byte ceiling), `acceptPage` persists only
  that single fused checkpoint per page, the raster is released, and progress
  advances immediately. Intermediate per-language checkpoints are never
  written. Canceling (`signal.aborted`) during recognition discards only the
  in-flight page(s) without accepting partial readings and releases every held
  raster; any completed desktop fused checkpoints already accepted remain
  resumable on a subsequent run.
- Because each lane holds at most one page-owned raster across all script
  passes, multi-script runs require no extra chunk-raster reservation on
  desktop scratch or browser memory beyond normal per-lane sizing and desktop's
  scratch-bounded Poppler prefetch batches.
- Checkpoint fingerprints (`ocrPageCheckpoints.ts`, recipe version 7) record
  the planned Primary-first script passes and `MULTILINGUAL_FUSION_RECIPE_REVISION`
  (revision 2, with own-script span scoring, edge-sliver suppression, symmetric
  line-coherence smoothing, and non-flanking neutral-token suppression), so
  changing language order (`['eng', 'heb']` vs `['heb', 'eng']`) or fusion
  logic invalidates stale checkpoints.
- When a sub-100-DPI scan renders with tiny measured glyphs (at least 10
  recognized words of length >= 2 with median word height <= 18 px, such as a
  1262x1036 72-PPI two-page spread), `recognizeOcrPages` releases the native
  raster and re-renders that page once at a lifted resolution (up to 200 DPI,
  bounded by 20 MP and 6000 px per side) so Tesseract LSTM receives legible
  glyph heights; 72-PPI scans whose glyphs are already legible stay at native
  resolution with zero upscaling overhead.

On the five `MLOCR-03` mixed cohorts run through `runProductionOcrQualityCase`
with default recognition options, Stage 1 fusion compared to single-pass `-l`
eliminated all clean errors on `mixed-latin-cyrillic-greek` (`0.79% -> 0.00%`
CER, `4.88% -> 0.00%` WER), reduced errors on `mixed-rtl-scripts` (`6.35% -> 5.56%`
clean CER, `17.39% -> 13.04%` clean WER; `5.29% -> 4.29%` degraded CER,
`13.91% -> 11.88%` degraded WER across all 15 degradation profiles), matched
`mixed-same-script-latin` (`eng+fra`, single pass) with zero fusion overhead,
and matched `mixed-rtl-ltr` and `mixed-columns-and-notes` with zero added
missing lines, duplicate lines or reading-order failures (overall clean WER
`18.26% -> 16.42%`, overall 15-profile degraded WER `14.16% -> 13.72%`).

### Early print

Books printed before about 1800 set the long s (ſ), the æ and œ ligatures and
a ct ligature that no Latin-script language model has seen: Latin reads ſ as f
or l, æ as z or x, and ct as é, & or a lone c. Two other pinned models read
what it misses: `ita_old` reads ſ and grave accents, `fra` reads æ and œ.
Every ſ, æ and œ they read on the 1677 breviary that prompted this was right.

A page whose languages are all Latin-script is read with the selected models
first. When it contains at least 30 combined in-word `f` and `s` characters and
at least 45% of them are `f` (61% to 99% on the
breviary, 8% to 27% on modern German and English scans), the runner prepares
and runs `ita_old` first (with character boxes and `lstm_choice_mode=2`) on the
same page raster. Unless `ita_old` reads at least one ſ per five in-word f in
the base reading (20%, matching `planEarlyPrintWordEdits`) and aligns at least
one ſ one-to-one as a substitution for a base in-word f with positive
horizontal overlap on an overlapping line (checking every overlapping `ita_old`
line candidate against the base words in its horizontal span), the runner
returns early and keeps the first reading without preparing or running `fra`,
`lat_dictionary` or the character-level base reread. When `ita_old` confirms
early print, the runner reads the same raster again with the
selected models writing hOCR with each letter's box and alternatives and, unless
the selected language set is exactly `[fra]`, with `fra` for æ and œ. Because `fra`
only supplies ligatures and letter votes, its pass omits `lstm_choice_mode=2`
and `hocr_char_boxes`, sharing the standard warm `fra` `initKey`; when the
selected language set is exactly `[fra]`, the runner skips the duplicate `fra` pass
and reuses the first reading's hOCR (`initialPages`) directly rather than the
character-reread base pass. `earlyPrintReading` aligns each of
their lines with the character reading's and:

- writes ſ where `ita_old` read it, or ranked it second at 40 or more (59-85
  under a printed ſ it read as f, at most 23 under a printed f);
- writes æ and œ where `fra` read them, and a grave where `ita_old` read one
  over a letter the selected model saw accented or in a word of four letters
  or more (`ita_old` puts graves on bare short words: `Sì` for `Si`);
- in a word outside the dictionary, changes a letter both other models read
  otherwise; they share some misreadings (`codem` for `eodem`), so a word the
  dictionary knows keeps its letters;
- decodes a word outside the dictionary from the selected model's own letter
  alternatives and the known confusions (ct for é or &, æ for z), at most
  three letters;
- restores a word space where a capital follows a small letter, or where the
  print shows a gap and every part, at most three, is a dictionary word.

The dictionary is the selected languages' own: their models' LSTM word lists,
read from the `.traineddata` files and cached once per language set across an
entire job (including across desktop's 5,000-page checkpoint batches, then
cleared when the job settles). Latin retains upstream `lat` as the pinned
`lat_dictionary` model, downloaded only when `ita_old` confirms early print on
a Latin page. The script recognizer's multilingual dictionary exceeds the
bounded reader and is not used. Latin's list is web text that holds OCR of old
books, so words with an f no Latin word has (`fefto`, `poft`) are dropped from
it. The page keeps its first reading unless `ita_old` reads at least one ſ per
five base in-word f and aligns at least one ſ one-to-one as a substitution
under a base in-word f with positive horizontal overlap, so a misjudged modern
page is left alone.

Against a hand transcription of two breviary pages, `lat` alone read 72% and
70% of the words; the three models read 92% on both, losing one word `lat` had
right on each against 197 and 73 gained. Words with ſ went from none to 92% and
95%, with æ or œ from none to 89% and 100%, with ct from about a third to 91%
and 83%. Character error fell from 7.9% to 3.6%. An affected page takes
about four times as long: the selected model twice, then `ita_old` and `fra`.
With `script/Latin` as the recognizer and the same Latin dictionary and
early-print readings, faithful character error on the fixture's 26 transcribed
lines fell from 3.91% to 3.21%, retaining the long s.

Edits name words by their place in hOCR order, which the character reading
and the hierarchy share (the reread fails when they list different words), and
replace those words' text in the page's structured layer. A word that gains or
loses glyphs keeps its box: the writer stretches whatever codes a word holds
over it. The edited layer is what the page checkpoint stores. The models
download the first time a page needs them; when they cannot, the page keeps
its first reading and reports `OCR_EARLY_PRINT_UNAVAILABLE`. Digests, downloads
and installed state are per model.

### Page layout

`ocr-text-visibility --with-evb-ocr-text` returns an EVB layer's lines with
their text block, first and last glyph origins, baseline and size.
`readOcrLayerLayout` sets a page from them: blocks that span the gutter run across
the page, blocks on one side of it read in the same stretch form columns, and
blocks narrower than a tenth of the text are asides (the edge of a facing
page). A column's lines join into paragraphs: a block, an indent past the
neighbouring lines and the line before, or a line after a short one starts a
paragraph, and a line-end hyphen joins its word. DOCX export writes text
across the page as paragraphs and each run of columns as a borderless table of
one row, a cell per column: Quick Look and Pages ignore Word's section columns,
and a cell keeps each column's text beside the column it faces in print.

## Recognition options

- `balanced` applies the EVB spacing settings and disables dictionaries for
  non-RTL recognition.
- `accurate`, displayed as "Use dictionaries", preserves Tesseract dictionaries.
  RTL models retain their native dictionary configuration in either profile.
- `poor-scan` selects clean preprocessing and Sauvola adaptive thresholding.
  The engine applies Sauvola only to a raster that is not already bilevel: a
  page the cleanup binarized (a PGM of black and white only) is read as it is,
  while a gray or color page, or a raw render after a cleanup fallback, is
  thresholded.

Text layout defaults to Tesseract's automatic page layout. The popup also offers
single-block and sparse-text recognition. The shared agent contract rejects
segmentation modes that produce no recognized text or require an unbundled
orientation model.

Clean preprocessing uses `evb-scan-cleanup` with fixed pixel options. The pipeline
requires the original image dimensions and an invertible transform for deskewed
word positions. Unusable output falls back to the original raster and records a
per-page diagnostic. There is no unpaper fallback because its output cannot
supply the geometry needed to place selectable text over the original page.

## Text layer

Every pass writes hOCR only. `readHocrPages` reads its blocks, lines (with
baseline or text angle when available) and words (with box and direction), and
`buildOcrPageLayer` turns them into the page's `OcrStructuredPageLayer`
(`@contracts/ocrStructuredPageLayer`), the one representation the checkpoint
stores and the writer reads. A micro sign becomes μ only in a run of Greek
letters: its other letters are all Greek, or it stands alone in a word a Greek
model read. `10 µm`, `3Ω/µm` and `мµ` keep the sign.

`pdf-page-ops ocr-text-layer` draws each layer as one invisible marked stream
in Tesseract 5.5.3's glyphless font, the same object graph Tesseract's own page
PDFs carried, so one font object serves layers this writer appends and layers
earlier versions copied from Tesseract. It draws in the displayed page's
points, so its `cm` never scales (PDF.js measures a combining mark's advance
without it). Each word fills its ink box: upright lines stay axis-aligned
whatever baseline slope Tesseract fitted, which reads best in PDF.js, Poppler
and PDFKit; only a text angle turns the text matrix. `Tz` stretches the word's
UTF-16 codes over the box, and right-to-left words are mirrored and shown one
code at a time for PDF.js. A page read without words keeps its earlier layer. [ADR 0011](adr/0011-structured-ocr-text-layer.md)
records the wire contract, the font graph and the geometry.

A desktop checkpoint is `page-N.layer.json` beside a record naming its
SHA-256 (checkpoint version 6); the instructions file names each layer file,
so finalization never holds every page in memory. The browser keeps the same
pair in OPFS (version 2) and verifies the digest as it reads pages back.

## Engine

The engine is Tesseract 5.5.3 and Leptonica 1.82.0 from checksum-pinned
source, compiled to WebAssembly with SIMD128 (Tesseract's SSE4.1 path) and
single-threaded; builds fetch it by digest (`scripts/wasm-artifacts.mjs`). The
packaged desktop app carries it unpacked beside the application archive, so
the OCR utility process's worker threads import and compile it by path.

The build (`5.5.3-r3`) patches the command-line program so one instance serves
many calls: its `TessBaseAPI` stays initialized, and every call sets a closed
list of per-call parameters (resolution, page segmentation, thresholding, the
PDF, TSV and hOCR switches, of which OCR passes now set only hOCR and its
character boxes) to that call's value or Tesseract's default, then
clears the page, adaptive classifier and document dictionary. A call that
cannot set one of them fails. Everything else is read once, by Init, and
`SetVariable` would not reach a sub-language (`ell` reads `grc` too), so a pass
plan separates them: `runtime` holds the per-call parameters and the
languages, mounted models and Init variables (`lstm_choice_mode` for the
early-print character readings included) make its `initKey`. A worker keeps its instance across passes with
one key and starts a fresh one for another. Alternating two recipes with one
key on a warm instance writes byte-identical outputs to fresh instances, on
English and on Greek with `grc` (`tests/unit/electron/tesseractEngineWasm.test.ts`).

## Quality evidence

Run the production quality corpus with the app's engine and native tools:

```sh
pnpm run build:scan-cleanup
EVB_OCR_QUALITY_REQUIRED=1 EVB_SCAN_CLEANUP_PATH="$PWD/native/target/release/evb-scan-cleanup" node scripts/test-ocr-quality-corpus.mjs
```

Required mode includes degraded pages. Without `EVB_OCR_QUALITY_REQUIRED=1`,
set `EVB_OCR_QUALITY_DEGRADED=1` to include them. The language and degraded
corpora use the popup's default recognition options; set
`EVB_OCR_QUALITY_OPTIONS=poor-scan` to measure the Poor scan preset instead. Both
presets come from `packages/contracts/electronApiOcr.ts`, so the benchmark cannot
drift from what the popup runs. The benchmark reports faithful
NFC character and word error separately from compatibility normalization, and
measures raw recognition, PDF.js and Poppler extraction. On the clean language
pages (MLOCR-02) the report lists every non-zero score, and the run fails when a
page goes unscored, when the PDF.js text layer reads worse than raw recognition,
or when any language's faithful error rises above its ceiling in
`MLOCR_02_BASELINE_MAX_ERRORS`. Those ceilings are the measured rates rounded up
to four decimals, so a measured zero stays zero and one more wrong character or
word on any language fails the run.
Search, DOCX export and the assistant read page text with `pdftotext`. A page
whose only text is an invisible OCR layer is read in recognition order instead:
column by column, one recognized line per line. On a skewed scan each OCR line
has a rotated baseline that Poppler's layout analysis breaks into short, often
reversed fragments, and only recent Poppler releases keep such lines whole in
`-raw` mode. So `pdf-page-ops ocr-text-visibility --with-evb-ocr-text` decodes
EVB's own layer from its operators (a text object per block, `T*` or a `Td`
step per line), whichever version wrote it, and another tool's layer is
reread with `-raw`. Painted text keeps the layout order, because
some producers omit word spaces and leave them to the gaps the analysis
measures; `-raw` would join those words.

Confidence alone does not establish recognition quality. Inspect saved-PDF
text and real-app search and copying before accepting changes to text order.
