# Formats, runtimes, and languages

What EVB Viewer opens, what it writes, which languages it reads, and which
capabilities need the desktop app.

## Runtime Matrix

| Capability                 | Desktop                                                                                                    | Browser (`/`)                                          |
| -------------------------- | ---------------------------------------------------------------------------------------------------------- | ------------------------------------------------------ |
| PDF viewing/editing        | Yes                                                                                                        | Yes                                                    |
| PDF + image combine        | Yes                                                                                                        | Yes                                                    |
| DjVu viewing/conversion    | Yes                                                                                                        | Yes                                                    |
| Scan cleanup               | Yes                                                                                                        | Yes                                                    |
| OCR + searchable PDF       | Yes                                                                                                        | Yes, with the limits under [Browser OCR](#browser-ocr) |
| Auto-updates               | macOS (Apple Silicon), Windows 10 1803+ / 11 (x64/ARM64), and Linux `.deb` (polkit + systemd; manual fallback) | No                                                     |
| Tabs, splits, recent files | Yes                                                                                                        | Yes                                                    |

The Android app packages the same browser workspace for interactive viewing and
edits while running long document jobs (images to PDF, Optimize PDF, scan
cleanup, DjVu to PDF, and OCR) in its native Rust background service. See
[EVB Viewer for Android](../../android/README.md) for Android saving,
background processing, and update details.

## Supported Formats

### Open / Import

- PDF: `.pdf`
- DjVu: `.djvu`, `.djv`
- Image-to-PDF inputs: `.png`, `.jpg`, `.jpeg`, `.jp2`, `.tif`, `.tiff`, `.bmp`, `.webp`, `.gif`
- JPEG 2000 (`.jp2`): 8-bit grayscale or RGB without transparency. Original compressed bytes are preserved in the PDF.
- Desktop image insertion also supports file and clipboard-based image workflows through the app menu

### Export and Save Behavior

- PDF
- DOCX
- PNG
- JPG
- TIFF / multi-page TIFF

Save writes validated PDF bytes back to the open file. Save As and Optimize PDF
use the Rust document engine (`evb-engine`) for lossless structural rewrites
(compressed object streams and cross-reference streams) and image optimization,
keeping a rewritten copy only when it stays structurally valid and is strictly
smaller than the source. PDF linearization (Fast Web View) is not produced by
Save As or Optimize PDF.

DjVu-to-PDF conversion maps DjVu bookmarks to output pages and falls back from
compact layered encoding to direct JPEG when a page's compact output exceeds the
size limit. Conversion keeps the DjVu's text as an invisible layer in the same places,
so the PDF can be searched and its text copied. When the text of some pages could
not be kept, a message says so; run OCR on those pages.

### OCR Languages

Open **Scan & OCR → Recognize text (OCR) → Languages**. On a phone, start
from **More tools**. Search by language or code and choose up to four. The first
selection is **Primary** and guides layout and reading order. Choose **Make primary**
on another selected language to change it without clearing the others. Select
only the languages on the pages. Extra writing systems add recognition passes,
and extra same-script models give the recognizer more ways to misread a word.

Pages that mix several right-to-left scripts are the weakest case. Arabic, Hebrew
and Syriac selected together measured about 5% character error on clean
synthetic pages, against under 1.3% for any single language. Recognizing such a
document one script at a time gives better text.

Every language model downloads on demand, on desktop, in the browser and on
Android. The language picker groups models available to download. The main
dialog shows how many packs are needed and offers **Download & start OCR**. Each model is
verified against its pinned digest, downloaded once, and then used offline.
The supported languages are:

- English
- French
- Spanish
- Portuguese
- Italian
- Dutch
- German
- Polish
- Czech
- Slovak
- Hungarian
- Romanian
- Lithuanian
- Latvian
- Swedish
- Danish
- Norwegian
- Finnish
- Icelandic
- Croatian
- Albanian
- Indonesian
- Vietnamese
- Turkish
- Greek
- Ancient Greek
- Kurdish (Kurmanji)
- Georgian
- Russian
- Ukrainian
- Bulgarian
- Serbian (Cyrillic)
- Arabic
- Hebrew
- Syriac
- Latin

Books printed before about 1800 use the long s (ſ), the æ and œ ligatures and
a ct ligature, which modern models misread. Choose the language of the text as
usual: when a page in a Latin-script language reads like early print, OCR reads
it again with early-print models and the language's dictionary, and writes ſ,
æ, œ and ct as printed. Those models download the first time a page needs
them, and such a page takes about four times as long. The text keeps the long
s; search matches it with an ordinary s, so `festum` finds `feſtum`.

DOCX export keeps the layout of an OCR'd page: a page set in two columns
exports as two columns side by side, in a borderless table, with the lines of
each paragraph joined.

### Browser OCR

The browser workspace runs the same Rust document engine, language models, and
OCR settings as the desktop and Android apps, compiled to WebAssembly inside the
page; the document never leaves the device. Its differences:

- Languages: every language listed above, as in the desktop app.
- Each language model (2.2 to 10.6 MB; Latin is about 95 MB) downloads from
  EVB's pinned `evb-ocr-models` repository on GitHub (verified by size and
  SHA-256) the first time a page that needs recognition is read in it, which
  tells GitHub which language was chosen, and stays in browser storage
  afterwards (or app storage on Android). A run whose pages all keep their own
  text downloads nothing.
- Large jobs depend on available browser memory, storage, and page raster limits.
- Image cleanup works as in the desktop app: inverted (light on dark) pages
  are turned dark on light first, and Clean scan straightens and cleans the
  page before recognition. Scan cleanup uses `evb-engine-threads.wasm` across
  multiple cores (up to 4 workers) in supported 64-bit, cross-origin-isolated
  browsers, falling back to single-threaded `evb-engine.wasm` when threading is
  unavailable. Browser OCR runs in the single-threaded `evb-engine.wasm` worker.
- Early-print reading (ſ, æ, œ) works as in the desktop app; its three extra
  models (`ita_old`, `fra`, `lat_dictionary`, about 14.5 MB total) download the
  first time a page needs them.
- Desktop, browser, and Android all render pages for OCR inside the same Rust
  document engine (`evb-engine`), without using a separate browser renderer for
  rasterization: desktop runs the native `evb-engine` executable, Android runs
  `libevb_engine.so` in its private `:engine` service, and the browser runs
  `evb-engine.wasm` in a dedicated Web Worker.
- The browser needs WebAssembly SIMD (Chrome 91, Firefox 89, Safari 16.4 or
  later) and storage for the models; a private window may not allow it.

### UI Locales

- English
- Russian
- French
- German
- Spanish
- Italian
- Portuguese
- Portuguese (Brazil) (`pt-BR`)
- Dutch
