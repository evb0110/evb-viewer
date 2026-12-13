# Third-Party Notices for `@evb/pdf-engine`

This file documents the third-party software and embedded data assets included
in the standalone `@evb/pdf-engine` TypeScript package and its two companion
WebAssembly artifacts (`evb-pdf-reader.wasm` built from `native/pdf-reader`,
and `evb-pdf-tile.wasm` built from `native/pdf-tile`, sharing
`native/pdf-wasm-support`).

Non-extracted EVB Viewer application components are intentionally excluded from
this package and from its WASM artifacts. In particular, `@evb/pdf-engine` does
**not** include DjVuLibre, Tesseract OCR, Leptonica, qpdf, libjpeg-turbo,
OpenJPEG, wasi-libc C decoders, DejaVu / Noto annotation fonts, `harfrust`, or
`subsetter`.

## 1. Embedded Third-Party Data Compiled into WASM Artifacts

### PDFium / Foxit Standard 14 Type 1 Fallback Fonts

- **Artifacts**: `evb-pdf-reader.wasm` and `evb-pdf-tile.wasm` (via `hayro-font` 0.6.0 `embed-fonts`)
- **Files**: `FoxitSans*.pfb`, `FoxitFixed*.pfb`, `FoxitSerif*.pfb`, `FoxitSymbol.pfb`, `FoxitDingbats.pfb`
- **Copyright**: Copyright 2014 PDFium Authors. Original code copyright 2014 Foxit Software Inc.
- **License**: BSD-3-Clause (see [Foxit-PDFium-BSD-3-Clause.txt](../../resources/third-party-notices/licenses/Foxit-PDFium-BSD-3-Clause.txt))

### Predefined Adobe CMap Resources

- **Artifacts**: `evb-pdf-reader.wasm` and `evb-pdf-tile.wasm` (via `hayro-cmap` 0.1.2 `embed-cmaps`)
- **Upstream**: https://github.com/LaurenzV/cmap-resources/tree/hayro (derived from Adobe `cmap-resources`)
- **Copyright**: Copyright 1990-2023 Adobe. All rights reserved.
- **License**: BSD-3-Clause (see [Adobe-CMap-BSD-3-Clause.txt](../../resources/third-party-notices/licenses/Adobe-CMap-BSD-3-Clause.txt))

### Adobe Glyph List 2.0

- **Artifact**: `evb-pdf-reader.wasm` (`native/pdf-reader/src/viewer_text/fonts.rs`)
- **Upstream**: https://github.com/adobe-type-tools/agl-aglfn
- **Copyright**: Copyright 2002-2019 Adobe.
- **License**: BSD-3-Clause (see [Adobe-Glyph-List.txt](../../resources/third-party-notices/licenses/Adobe-Glyph-List.txt))

### Compact ICC Color Profiles

- **Artifact**: `evb-pdf-tile.wasm` (via `hayro-interpret` 0.10.0 and `hayro-jpeg2000` 0.6.0)
- **Files**: `CGATS001Compat-v2-micro.icc` and `ProPhoto-v2-micro.icc` from https://github.com/saucecontrol/Compact-ICC-Profiles, plus `LAB.icc` generated with LCMS2
- **License**: CC0 1.0 Universal (see [CC0-1.0.txt](../../resources/third-party-notices/licenses/CC0-1.0.txt))

## 2. Adapted Source Files (Apache-2.0 Section 4(b) Notices)

### Mozilla PDF.js Standard Font Metrics and Alias Tables

- **Artifact**: `evb-pdf-reader.wasm`
- **Upstream**: https://github.com/mozilla/pdf.js
- **License**: Apache License 2.0 (see [Apache-2.0.txt](../../resources/third-party-notices/licenses/Apache-2.0.txt))
- **Modified files**:
  - `native/pdf-reader/src/standard_type1_metrics.rs`: Standard Type 1 font metrics, encodings, and glyph mappings adapted from Mozilla PDF.js (Copyright 2012 Mozilla Foundation) and converted into static Rust tables.
  - `native/pdf-reader/src/viewer_text/metric_aliases.rs`: Standard font alias mappings (`getStdFontMap`) adapted from Mozilla PDF.js 6.3.323 (Copyright 2015 Mozilla Foundation) and rewritten as Rust lookup logic for viewer text measurement.

No Mozilla PDF.js runtime scripts, workers, or CSS ship in `@evb/pdf-engine`.

## 3. Statically Linked Rust Crates (`evb-pdf-reader.wasm` and `evb-pdf-tile.wasm`)

Versions reflect `native/Cargo.lock`. Full permission texts are archived in
[Hayro-and-Rust-PDF-Crates.txt](../../resources/third-party-notices/licenses/Hayro-and-Rust-PDF-Crates.txt),
[Apache-2.0.txt](../../resources/third-party-notices/licenses/Apache-2.0.txt),
[Brotli-BSD-3-Clause-MIT.txt](../../resources/third-party-notices/licenses/Brotli-BSD-3-Clause-MIT.txt),
and [Unicode-3.0.txt](../../resources/third-party-notices/licenses/Unicode-3.0.txt).

### Hayro PDF Stack

- **Crates**: `hayro` 0.10.0, `hayro-interpret` 0.10.0, `hayro-syntax` 0.10.0, `hayro-font` 0.6.0, `hayro-cmap` 0.1.2, `hayro-jpeg2000` 0.6.0, `hayro-jbig2` 0.5.0, `hayro-ccitt` 0.6.0, `hayro-postscript` 0.2.0
- **Upstream**: https://github.com/LaurenzV/hayro
- **Copyright**: Copyright (c) The Hayro Authors
- **License**: Apache-2.0 OR MIT

### Vello / Linebender 2D Rendering Stack (`evb-pdf-tile.wasm`)

- **Crates**: `vello_cpu` 0.4.0, `vello_common` 0.4.0, `glifo` 0.5.0, `kurbo` 0.13.1, `polycool` 0.4.0, `peniko` 0.6.1, `color` 0.3.3, `fearless_simd` 1.3.0, `fearless_simd_macros` 0.1.0, `linebender_resource_handle` 0.1.1
- **Upstream**: https://github.com/linebender
- **Copyright**: Copyright 2020-2025 the Vello Authors; Copyright (c) 2018 Raph Levien; Copyright (c) 2026 The Fearless SIMD authors; Copyright (c) The Linebender Authors
- **License**: Apache-2.0 OR MIT

### Brotli Compression (`evb-pdf-reader.wasm` and `evb-pdf-tile.wasm`)

- **Crates**: `brotli` 8.0.4, `brotli-decompressor` 5.0.3, `alloc-no-stdlib` 2.0.4, `alloc-stdlib` 0.2.4
- **Upstream**: https://github.com/dropbox/rust-brotli
- **Copyright**: Copyright (c) 2016 Dropbox, Inc.; Copyright (c) 2009, 2010, 2013-2016 by the Brotli Authors
- **License**: BSD-3-Clause AND MIT

### ICU4X Zero-Copy Utilities

- **Crates**: `yoke` 0.8.4, `yoke-derive` 0.8.4, `zerofrom` 0.1.8, `zerofrom-derive` 0.1.8
- **Upstream**: https://github.com/unicode-org/icu4x
- **Copyright**: Copyright 2020-2024 Unicode, Inc. (portions adapted from ICU4C / ICU4J, Copyright 1995-2016 IBM and others)
- **License**: Unicode-3.0

### JPEG Decoding (`zune-jpeg`)

- **Crates**: `zune-jpeg` 0.5.16-rc4, `zune-core` 0.5.4
- **Upstream**: https://github.com/etemesi254/zune-image/tree/8fa2e50c31750f50768bd2eb919f4b7fc0c9e745
- **Copyright**: Copyright (c) zune-image developers
- **License**: MIT

### PDF Parsing, Cryptography, Text, and Core Support Crates

- **`lopdf` 0.47.0** (https://github.com/J-F-Liu/lopdf): MIT
- **`skrifa` 0.49.0 & 0.50.0, `read-fonts` 0.46.0 & 0.47.0, `font-types` 0.12.7** (https://github.com/googlefonts/fontations, Copyright (c) 2019 Fontations Developers): MIT OR Apache-2.0
- **`moxcms` 0.8.2, `pic-scale` 0.7.16, `pxfm` 0.2.1** (Copyright (c) Radzivon Bartoshyk): BSD-3-Clause OR Apache-2.0
- **`ab_glyph_rasterizer` 0.1.10** (https://github.com/alexheretic/ab-glyph): Apache-2.0
- **`self_cell` 1.3.0** (https://github.com/Voultapher/self_cell, Author: Lukas Bergdoll): Apache-2.0 OR GPL-2.0-only (distributed under Apache-2.0)
- **`foldhash` 0.2.0** (https://github.com/orlp/foldhash, Copyright (c) 2024 Orson Peters): Zlib
- **`phf` 0.13.1, `phf_generator` 0.13.1, `phf_macros` 0.13.1, `phf_shared` 0.13.1** (Copyright (c) 2014-2022 Steven Fackler, Yuki Okushi): MIT
- **`serde` 1.0.230, `serde_json` 1.0.157, `thiserror` 2.0.21, `sha2` 0.11.0, `miniz_oxide` 0.8.9 & 0.9.1, `bytemuck` 1.25.2, `rustc-hash` 2.1.3, `unicode-bidi` 0.3.18, `unicode-normalization` 0.1.25, `unicode-segmentation` 1.13.3, `euclid` 0.22.14, `guillotiere` 0.7.0, `siphasher` 1.0.5, `arrayvec` 0.7.9, `num-traits` 0.2.19, `fastrand` 2.5.0, `stable_deref_trait` 1.2.1**: MIT OR Apache-2.0 (or Zlib/MIT/Apache-2.0 for `miniz_oxide`, Zlib/Apache-2.0/MIT for `bytemuck`)

## 4. TypeScript Package Dependencies (`packages/pdf-engine`)

- **`valibot` 1.5.0** (https://github.com/fabian-hiller/valibot, Copyright (c) 2023 Fabian Hiller): MIT

`@evb/pdf-engine` has no other npm runtime dependencies.
