# Third-Party Notices

This file is a practical index of the major third-party components and assets that EVB Viewer bundles or vendors. It is not a substitute for the upstream license files; keep those files with the assets when refreshing dependencies.

## Bundled Web Assets

- PDF.js is built from the exact EVB fork commit `6922bee2b3dd047c954d5717a533a2d701559c17` of `https://github.com/evb0110/pdf.js` and committed as the local tarball under `vendor/pdfjs-dist/`. The receipt, sorted manifest, and `scripts/verify-pdfjs-provenance.mjs` bind its bytes and contents. Builds copy only runtime assets under `public/pdf/`; the complete package never ships wholesale. No npm package is published. Upstream license files for CMaps, ICC profiles, standard fonts, and WebAssembly helpers remain in the package and copied assets. Human legal review is required for the fork's modification notices and bundled third-party inventory.
- The DjVuLibre engine, `public/wasm/evb-djvulibre.wasm` and its module `evb-djvulibre.mjs`, which the browser and the desktop app both run, is DjVuLibre 3.5.30 (GPL-2.0-or-later) compiled to WebAssembly with Emscripten 6.0.12 (MIT or NCSA), statically including Emscripten's Independent JPEG Group libjpeg 9f port. This software is based in part on the work of the Independent JPEG Group. `scripts/build-djvulibre-wasm.sh` builds it from the release tarball pinned by SHA-256 there with the single-threaded Emscripten patch `scripts/patches/djvulibre-3.5.30-emscripten-nothreads.patch`; builds fetch the published files by SHA-256 (`scripts/wasm-artifacts.mjs`). License texts: `resources/third-party-notices/licenses/GPL-2.0.txt`, `Emscripten.txt`, and `IJG-libjpeg.txt`.
- The OCR engine, `public/wasm/evb-tesseract.wasm` and its module `evb-tesseract.mjs`, which the browser and the desktop app both run, is Tesseract 5.5.3 (Apache-2.0) and Leptonica 1.82.0 (BSD-2-Clause) compiled to WebAssembly with Emscripten 6.0.12 (MIT or NCSA), statically including Emscripten's zlib port and Tesseract's glyphless `pdf.ttf`. `scripts/build-tesseract-wasm.sh` builds it from the pinned tarballs in `scripts/tesseract-source-pins.sh` with the one patch `scripts/patches/tesseract-5.5.3-simddetect-emscripten.patch`; builds fetch the published files by SHA-256 (`scripts/wasm-artifacts.mjs`). License texts: `resources/third-party-notices/licenses/Apache-2.0.txt`, `Leptonica.txt`, `Emscripten.txt` and `zlib.txt`. Its language models are the pinned upstream `tessdata_best` files (Apache-2.0): the browser fetches them from the upstream repository, and the desktop app bundles its default languages under `resources/tesseract/tessdata/`.
- The qpdf engine, `public/wasm/evb-qpdf.wasm` and its module `evb-qpdf.mjs`, which both the browser and the desktop app run, is qpdf 12.3.2 (Apache-2.0) compiled to WebAssembly with Emscripten 6.0.12 (MIT or NCSA), statically including Emscripten's zlib 1.3.2 port (zlib license) and Independent JPEG Group libjpeg 9f port. This software is based in part on the work of the Independent JPEG Group. `scripts/build-qpdf-wasm.sh` builds it from the release tarball pinned by SHA-256 there, unmodified; builds fetch the published files by SHA-256 (`scripts/wasm-artifacts.mjs`). License texts: `resources/third-party-notices/licenses/Apache-2.0.txt`, `Emscripten.txt`, `zlib.txt` and `IJG-libjpeg.txt`.

- The page tool engine, `public/wasm/evb-pdf-page-ops.wasm`, which the browser and the desktop app both run, compiles in Tesseract 5.5.3's glyphless `pdf.ttf` (Apache-2.0), vendored unmodified at `native/pdf-page-ops/src/tesseract/pdf.ttf` (SHA-256 `c7845420925a23d88ed830a63957b8af85a66a8daf8d9fc90e843673b2ef1a59`, the file in the pinned Tesseract source tarball), together with the 210-byte `CIDToGIDMap` stream the pinned OCR engine's PDF renderer writes beside it. The OCR text-layer writer embeds both in the searchable layers it saves into PDFs ([ADR 0011](docs/architecture/adr/0011-structured-ocr-text-layer.md)). License text: `resources/third-party-notices/licenses/Apache-2.0.txt`.

- The browser page tool engine, `public/wasm/evb-pdf-page-ops.wasm`, statically includes the 8-bit decompressor of libjpeg-turbo 3.1.2 (IJG and Modified BSD licenses), which it decodes scanned pages' JPEG images with. This software is based in part on the work of the Independent JPEG Group. `scripts/build-libjpeg-wasm32.sh` compiles it from the release tarball pinned by SHA-256 there, unmodified, into `native/pdf-image-combine/src/jpeg_wasm/libevb_jpeg.a`, whose receipt is `SOURCE.json` beside it. License texts: `resources/third-party-notices/licenses/libjpeg-turbo-3.1.2.txt` and `libjpeg-turbo-3.1.2-README.ijg.txt`.

- The browser page tool engine also statically includes the decoder of OpenJPEG 2.5.4 (BSD-2-Clause), the release the desktop's bundled Poppler links, which it decodes scanned pages' JPEG 2000 images with, together with the wasi-libc 27 members `strcmp`, `atoi`, `lrintf`, `qsort` and `fmaf` (MIT; musl, MIT). `scripts/build-openjpeg-wasm32.sh` compiles it from the release tarball pinned by SHA-256 there, with one change, `native/pdf-image-combine/src/jpx_wasm/openjpeg-2.5.4-dwt-fma.patch` (fused rounding in the inverse 9/7 wavelet step), into `native/pdf-image-combine/src/jpx_wasm/libevb_jpx.a`, whose receipt is `SOURCE.json` beside it. License texts: `resources/third-party-notices/licenses/OpenJPEG-2.5.4.txt`, `wasi-libc.txt` and `musl.txt`.

## Desktop Native Resources

- The `tessdata_best` language models are bundled under `resources/tesseract/tessdata/`.
- Poppler binaries and poppler-data resources are bundled under `resources/poppler/`; Windows poppler-data license files are retained under `resources/poppler/win32-x64/share/poppler/`.
- On Windows, the Microsoft Visual C++ runtime DLLs are bundled unmodified beside each native tool that imports them, copied at packaging time from the build host's installed redistributable.

## Annotation font

The annotation editor and native PDF writer use the unchanged DejaVu Sans 2.37
font from https://github.com/dejavu-fonts/dejavu-fonts/releases/tag/version_2_37.
The font and full redistribution license are in `public/fonts/annotation/`.
The source receipt is `resources/third-party-notices/DejaVu-source.txt`. Desktop
resources also include the license at
`resources/third-party-notices/licenses/DejaVu.txt`. The writer embeds the font
in saved PDFs so text does not depend on installed system fonts.

## Package Dependencies

Application and development dependencies are declared in `package.json`, workspace package manifests, and `landing/package.json`. Refresh this notice whenever bundled native resources, vendored browser assets, or license-carrying package artifacts change.
