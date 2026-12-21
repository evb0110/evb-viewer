# Third-Party Notices

EVB Viewer bundles the following third-party components and platform
resources. Each component remains under its own license; the full license
texts are included in the `licenses/` directory alongside this file.

## PDF reader and tile rasterizer (`evb-pdf-rs` v0.1.5 / Hayro 0.10.0)

- Upstream: https://github.com/evb0110/evb-pdf-rs (`v0.1.5`, commit
  `c16c253596251b1d65ea27da9a38a6744c0cbcde`, MIT) and
  https://github.com/LaurenzV/hayro (`hayro` 0.10.0, `hayro-interpret` 0.10.0,
  `hayro-syntax` 0.10.0, `hayro-font` 0.6.0, `hayro-cmap` 0.1.2,
  `hayro-jpeg2000` 0.6.0, `hayro-jbig2` 0.5.0, `hayro-ccitt` 0.6.0,
  `hayro-postscript` 0.2.0)
- License: Apache License 2.0 or MIT (`licenses/Apache-2.0.txt`,
  `licenses/Hayro-and-Rust-PDF-Crates.txt`)
- Bundled as: `evb-pdf-reader.wasm` and `evb-pdf-tile.wasm` in the application
  archive (and statically linked via the `evb-pdf-reader` and `evb-pdf-tile`
  crates into `evb-engine`), built with Hayro features `embed-fonts` and
  `embed-cmaps`.
- Embedded third-party assets compiled into `evb-pdf-tile.wasm`,
  `evb-pdf-reader.wasm`, and `evb-engine`:
  - **PDFium / Foxit Standard 14 Type 1 fonts** (`hayro-font` 0.6.0 `embed-fonts`:
    `FoxitSans*.pfb`, `FoxitFixed*.pfb`, `FoxitSerif*.pfb`, `FoxitSymbol.pfb`,
    `FoxitDingbats.pfb`): Copyright 2014 PDFium Authors. Original code copyright
    2014 Foxit Software Inc. Licensed under BSD-3-Clause
    (`licenses/Foxit-PDFium-BSD-3-Clause.txt`).
  - **Adobe CMap resources** (`hayro-cmap` 0.1.2 `embed-cmaps`:
    `assets/cmaps.brotli`, generated from Adobe `cmap-resources` via
    https://github.com/LaurenzV/cmap-resources/tree/hayro): Copyright 1990-2023
    Adobe. Licensed under BSD-3-Clause (`licenses/Adobe-CMap-BSD-3-Clause.txt`).
  - **ICC color profiles** (`hayro-interpret` 0.10.0 and `hayro-jpeg2000` 0.6.0:
    `CGATS001Compat-v2-micro.icc` and `ProPhoto-v2-micro.icc` from
    https://github.com/saucecontrol/Compact-ICC-Profiles, and `LAB.icc` generated
    with LCMS2): CC0 1.0 Universal (`licenses/CC0-1.0.txt`).
- Key statically linked transitive Rust crates in `evb-pdf-rs` `v0.1.5`
  (`evb-pdf-tile.wasm`, `evb-pdf-reader.wasm`) and `evb-engine`:
  - [zune-jpeg 0.5.16-rc4 and zune-core 0.5.4](https://github.com/etemesi254/zune-image/tree/8fa2e50c31750f50768bd2eb919f4b7fc0c9e745),
    used by Hayro, `evb-image-codecs`, and `evb-engine`. Copyright (c) zune-image
    developers. MIT license (`licenses/Hayro-and-Rust-PDF-Crates.txt`).
  - `brotli` 8.0.4 (with `brotli-decompressor` 5.0.3, `alloc-no-stdlib` 2.0.4,
    `alloc-stdlib` 0.2.4): BSD-3-Clause AND MIT (`licenses/Brotli-BSD-3-Clause-MIT.txt`).
  - `yoke` 0.8.4, `yoke-derive` 0.8.4, `zerofrom` 0.1.8, `zerofrom-derive` 0.1.8
    (ICU4X): Unicode License v3 (`licenses/Unicode-3.0.txt`).
  - `vello_cpu` 0.4.0, `vello_common` 0.4.0, `glifo` 0.5.0, `kurbo` 0.13.1,
    `polycool` 0.4.0, `peniko` 0.6.1, `color` 0.3.3, `fearless_simd` 1.3.0,
    `fearless_simd_macros` 0.1.0, `linebender_resource_handle` 0.1.1 (Apache-2.0 OR MIT);
    `moxcms` 0.8.2, `pic-scale` 0.7.16 & 0.7.17, `pxfm` 0.2.1 & 0.2.2 (BSD-3-Clause OR Apache-2.0);
    `ab_glyph_rasterizer` 0.1.10 (Apache-2.0); `phf` 0.13.1 crates and `synstructure` 0.14.0 (MIT);
    `foldhash` 0.2.0 and `zlib-rs` 0.6.8 & 0.6.9 (Zlib); `font-types` 0.12.7,
    `read-fonts` 0.46.0 & 0.47.0, `skrifa` 0.49.0 & 0.50.0, `euclid` 0.22.14,
    `guillotiere` 0.7.0, `siphasher` 1.0.5, `arrayvec` 0.7.9, `num-traits` 0.2.19,
    `fastrand` 2.5.0, `stable_deref_trait` 1.2.1, `autocfg` 1.5.1 (MIT OR Apache-2.0).
    Copyright and permission notices: `licenses/Hayro-and-Rust-PDF-Crates.txt` and
    `licenses/Apache-2.0.txt`.

## Shared Rust document engine (`evb-engine`)

EVB Viewer ships a pure-Rust document engine (native desktop `evb-engine`,
Android `libevb_engine.so`, and browser `evb-engine.wasm` /
`evb-engine-threads.wasm`) linking `native/pdf-page-ops` and the Rust document
crates; no C or C++ PDF, OCR, DjVu, or image libraries ship.

- Uses the same 14 PDFium / Foxit fonts supplied by `hayro-font` 0.6.0.
  Copyright 2014 PDFium Authors, original code copyright 2014 Foxit Software
  Inc. See `licenses/Foxit-PDFium-BSD-3-Clause.txt`.
- Uses multi-character mappings from the Adobe Glyph List 2.0
  (https://github.com/adobe-type-tools/agl-aglfn), copyright 2002-2019 Adobe.
  See `licenses/Adobe-Glyph-List.txt` for the BSD-3-Clause license.
- Embeds the predefined Adobe CMap resources described above via
  `hayro-cmap` 0.1.2 for CJK search and text extraction. See
  `licenses/Adobe-CMap-BSD-3-Clause.txt`.
- Embeds Tesseract 5.5.3's unmodified glyphless PDF font (`pdf.ttf`,
  Apache-2.0, Copyright 2020 Google Inc., SHA-256
  `c7845420925a23d88ed830a63957b8af85a66a8daf8d9fc90e843673b2ef1a59`) together
  with its 210-byte `CIDToGIDMap` stream for searchable OCR PDF text layers.
  See `licenses/Apache-2.0.txt`.
- Statically links:
  - `subsetter` 0.2.6 (MIT OR Apache-2.0; upstream `NOTICE` attributes
    MIT-licensed code adapted from `ttf-parser` and `fonttools`, reproduced in
    `licenses/Hayro-and-Rust-PDF-Crates.txt`).
  - `hayro-jpeg2000` 0.6.0 (Apache-2.0 OR MIT, Copyright (c) The Hayro Authors,
    https://github.com/LaurenzV/hayro, with CC0-1.0 ICC profiles), locally
    patched at `native/hayro-jpeg2000` for Poppler/OpenJPEG 2.5.4 9/7 rounding
    parity, raw-component Poppler decoding, 64-bit SWAR branchless MQ decoding,
    and WASM SIMD128 acceleration (`licenses/Apache-2.0.txt`,
    `licenses/Hayro-and-Rust-PDF-Crates.txt`, `licenses/CC0-1.0.txt`).
  - `zune-jpeg` 0.5.16-rc4 / `zune-core` 0.5.4 (MIT,
    `licenses/Hayro-and-Rust-PDF-Crates.txt`).
  - `jpeg-encoder` 0.7.1 (`https://github.com/vstroebel/jpeg-encoder`,
    (MIT OR Apache-2.0) AND IJG; Copyright (c) 2021 Volker Ströbel; IJG-derived
    FDCT portions governed by the IJG terms in `licenses/IJG-libjpeg.txt`).
    This software is based in part on the work of the Independent JPEG Group.
  - `unicode-linebreak` 0.1.5 (Apache-2.0), `zlib-rs` 0.6.8 & 0.6.9 (Zlib,
    `licenses/Hayro-and-Rust-PDF-Crates.txt`), and ICU4X `yoke` / `zerofrom`
    crates (Unicode-3.0, `licenses/Unicode-3.0.txt`).
  - **wasi-libc and musl** (`https://github.com/WebAssembly/wasi-libc`,
    `crt1-reactor.o` and `libc.a` from the pinned Rust `wasm32-wasip1-threads`
    sysroot, statically linked into the threaded browser module
    `evb-engine-threads.wasm` for reactor initialization and WASI thread
    support): Apache-2.0 WITH LLVM-exception, Apache-2.0, and MIT
    (`licenses/wasi-libc.txt`, `licenses/Apache-2.0.txt`), with `musl`
    portions under MIT (`licenses/musl.txt`).

## PDF page layer CSS and font tables (adapted from Mozilla PDF.js)

- Upstream: https://github.com/mozilla/pdf.js
- License: Apache License 2.0 (`licenses/Apache-2.0.txt`)
- Notice: Portions of `app/assets/css/pdf-layers.css` (compiled into the
  application stylesheet) are adapted from Mozilla PDF.js, Copyright 2014
  Mozilla Foundation. EVB Viewer modified these layer styles for its
  independent Rust/DOM viewer and does not ship the PDF.js worker or runtime
  asset trees.
- `evb-pdf-reader` (shipped in `evb-pdf-reader.wasm` and linked into
  `evb-engine`) also uses adapted standard font metrics, encodings and glyph
  mappings (Copyright 2012 Mozilla Foundation) and standard font aliases
  (Copyright 2015 Mozilla Foundation) from Mozilla PDF.js under the same
  Apache License 2.0.

## OCR engine (`tesseroxide` 0.1.0 / Tesseract 5.5.3 / Leptonica 1.87.0)

- Upstream: https://github.com/cafercangundogdu/tesseroxide/tree/73fcacee1ab95792df9aa6c8bf56deaa6177908f
  (`tesseroxide` 0.1.0, crates.io archive SHA-256
  `293c925d4c49f485b8457e3440c280a1e192fecdc155cc5fb8c38392a2e446e3`,
  Copyright 2026 The tesseroxide Authors), derived from
  https://github.com/tesseract-ocr/tesseract and
  https://github.com/DanBloomberg/leptonica.
- Bundled as: pure-Rust OCR recognizer (`native/evb-ocr` and
  `native/evb-ocr-inference`) compiled into `evb-engine` (desktop `evb-engine`,
  Android `libevb_engine.so`, and browser `evb-engine.wasm` /
  `evb-engine-threads.wasm`). EVB keeps the model reader, page layout analysis,
  LSTM inference, and result modules (omitting upstream CLI, image file codecs,
  output renderers, Python bindings, fixtures, and thread pool) and adds
  float32 weight reading, configurable word-spacing thresholds, consistent
  `libc++` layout ordering, and WASM SIMD128 kernels.
- License and retained upstream notices:
  - **tesseroxide 0.1.0 & Tesseract OCR 5.5.3** (with 5.5.3 to 5.5.4 changes):
    Apache License 2.0 (`licenses/Apache-2.0.txt`,
    `licenses/tesseroxide-NOTICE.txt`).
  - **Leptonica 1.87.0**: BSD-2-Clause; Copyright (C) 2001-2020 Leptonica;
    Copyright (C) 2017 Milner Technologies, Inc. (`licenses/Leptonica.txt`).
  - **C++ standard library sorting algorithms** (`cxxsort.rs`, `page/sort.rs`):
    LLVM `libc++` and Microsoft STL (Apache-2.0 WITH LLVM-exception;
    Copyright (c) Microsoft Corporation) and HP/SGI STL 3.x (Copyright (c) 1994
    Hewlett-Packard Company; Copyright (c) 1996, 1997 Silicon Graphics Computer
    Systems, Inc.). Full retained notices: `licenses/tesseroxide-NOTICE.txt`.

## OCR language models (`tessdata_best`)

- Upstream: https://github.com/tesseract-ocr/tessdata_best
- Modified: float32 re-encodings of the pinned upstream `tessdata_best` models
  and EVB's Syriac model, hosted at https://github.com/evb0110/evb-ocr-models
  (commit `2fa989c591b7ea28b54d956878ab3a995a319912`).
- License: Apache License 2.0 (`licenses/Apache-2.0.txt`)
- Distributed as: verified on-demand downloads on desktop, browser and
  Android; no build packages a model.

## djvu-rs 0.46.0

The application bundles `djvu-rs` 0.46.0 and its BZZ, IFF, IW44, and JB2 codecs
in `evb-djvu.wasm` and `evb-engine`. The local `djvu-iw44` 0.46.0 patch at
`native/evb-djvu/vendor/djvu-iw44` (upstream commit
`c8e86c93214f9f10093c2c696945cfef0c9e500d`) adjusts the grayscale plane
admission check for large grayscale images. The local `djvu-jb2` 0.46.0 patch
at `native/evb-djvu/vendor/djvu-jb2` (same upstream commit) scales the page
record limit with page area for dense pages.
Upstream: https://github.com/matyushkin/djvu-rs
MIT license, Copyright (c) 2026 Lev Matyushkin.
See `licenses/djvu-rs-MIT.txt`.

## Microsoft Visual C++ runtime (Windows)

- Upstream: https://learn.microsoft.com/cpp/windows/latest-supported-vc-redist
- License: Microsoft Visual C++ Redistributable terms; redistributed
  unmodified as permitted for application-local deployment.
- Bundled as: `msvcp140*.dll`, `vcruntime140*.dll`, and `concrt140.dll` beside
  each Windows native executable (`evb-engine.exe`,
  `evb-windows-job-launcher.exe`) that imports them.

## Annotation and UI fonts

The annotation editor and native PDF writer embed unchanged font programs from
`public/fonts/annotation/`:

- **DejaVu Sans 2.37**
  (https://github.com/dejavu-fonts/dejavu-fonts/releases/tag/version_2_37):
  Bitstream Vera font license and DejaVu public-domain changes. The complete
  notice is in `licenses/DejaVu.txt` (and `public/fonts/annotation/LICENSE.txt`);
  source receipt in `DejaVu-source.txt`.
- **Noto Sans Hebrew Regular 3.001** (Copyright 2022 The Noto Project Authors):
  SIL Open Font License 1.1 (`public/fonts/annotation/NotoSansHebrew-OFL.txt`
  and `public/fonts/annotation/NotoSansHebrew-NOTICE.txt`).
- **Noto Sans Syriac Regular** (Copyright 2018 Google Inc.): SIL Open Font
  License 1.1 (`public/fonts/annotation/NotoSansSyriac-OFL.txt` and
  `public/fonts/annotation/NotoSansSyriac-NOTICE.txt`).

The UI also bundles Noto Sans variable WOFF2 webfonts under
`public/fonts/noto-sans/` (SIL Open Font License 1.1,
`public/fonts/noto-sans/OFL.txt`).

## T3 Code provider handling and chat UI

- Upstream: https://github.com/pingdotgg/t3code
- Revision: `1feecb371338c3fc3bbb3f0d859d837f5b0ed020`.
- License: MIT, Copyright (c) 2026 T3 Tools Inc.
  Full text: `licenses/T3-Code-MIT.txt`.
- Adapted modules: `packages/provider-core/src/server/{failure,instanceEnvironment,pathExpansion}.ts`,
  `packages/shared/src/{cliArgs,shell}.ts`, `apps/desktop/src/shell/DesktopShellEnvironment.ts`,
  `apps/server/src/provider/{CodexProvider,ClaudeProvider,ProviderInstanceRegistryHydration,model-manifest.json}`,
  `apps/server/src/provider/Drivers/{ClaudeExecutable,ClaudeHome,CodexHomeLayout}.ts`,
  `apps/server/src/{codexModelOptions,claudeModelOptions}.ts`,
  `packages/client-runtime/src/{providerInstanceIds.ts,state/providerInstanceDisplay.ts}`,
  `packages/provider-pi/src/{client.ts,server/{rpc,status,modelCapabilities,adapter,mcpInjection,mcpExtensionSource}.ts}`, and
  `apps/web/src/components/settings/{ProviderSettingsPanel.tsx,ProviderInstanceCard.tsx,AddProviderInstanceDialog.tsx,ProviderModelsSection.tsx,providerStatus.ts}`.
- Claude message identity and tool completion adapt `assistantTextFromSdkMessage`,
  `emitAssistantTextArtifacts`, `claudeToolResultEntriesFromMessage` and `settleToolCall`
  in `apps/server/src/orchestration-v2/Adapters/ClaudeAdapterV2.ts` at that revision.
- `electron/features/agent/t3ModelManifest.json` is copied unchanged from
  upstream `apps/server/src/provider/model-manifest.json` and is also embedded
  into the native desktop assistant (`desktop/src/assistant/models.rs`). The
  native assistant (`desktop/src/assistant/`) also follows the same provider
  instance ordering and Pi MCP extension contract
  (`scripts/evb-pi-mcp-extension.mjs`, `desktop/src/assistant/mcp/contract.json`).
- EVB uses installed provider executables, preserves its own app-server transport,
  document tools and lifecycle, and keeps provider configuration independent in EVB's own settings.
- Adapted chat UI areas, rewritten as Vue in `app/modules/agent-panel`: work-log
  state labels and group summaries (`packages/client-runtime/src/work-log/presentation.ts`),
  timeline follow and new-turn anchoring (`apps/web/src/components/chat/{timelineViewport,useTimelineFollow}.ts`),
  model, effort and speed picker layout and keyboard movement
  (`apps/web/src/components/chat/{ProviderModelPicker,ComposerModelEffort}.tsx`),
  and Markdown table and inline-code styling (`apps/web/src/components/{ChatMarkdown.tsx,chat/MarkdownTable.tsx}`,
  `apps/web/src/index.css`).

## entities

- Upstream: https://github.com/fb55/entities
- Version: `7.0.1`, BSD-2-Clause. Decodes Markdown character references before rendering text or validating link destinations.

Copyright (c) Felix Böhm
All rights reserved.

Redistribution and use in source and binary forms, with or without modification, are permitted provided that the following conditions are met:

Redistributions of source code must retain the above copyright notice, this list of conditions and the following disclaimer.

Redistributions in binary form must reproduce the above copyright notice, this list of conditions and the following disclaimer in the documentation and/or other materials provided with the distribution.

THIS IS PROVIDED BY THE COPYRIGHT HOLDERS AND CONTRIBUTORS "AS IS" AND ANY EXPRESS OR IMPLIED WARRANTIES, INCLUDING, BUT NOT LIMITED TO, THE IMPLIED WARRANTIES OF MERCHANTABILITY AND FITNESS FOR A PARTICULAR PURPOSE ARE DISCLAIMED. IN NO EVENT SHALL THE COPYRIGHT HOLDER OR CONTRIBUTORS BE LIABLE FOR ANY DIRECT, INDIRECT, INCIDENTAL, SPECIAL, EXEMPLARY, OR CONSEQUENTIAL DAMAGES (INCLUDING, BUT NOT LIMITED TO, PROCUREMENT OF SUBSTITUTE GOODS OR SERVICES; LOSS OF USE, DATA, OR PROFITS; OR BUSINESS INTERRUPTION) HOWEVER CAUSED AND ON ANY THEORY OF LIABILITY, WHETHER IN CONTRACT, STRICT LIABILITY, OR TORT (INCLUDING NEGLIGENCE OR OTHERWISE) ARISING IN ANY WAY OUT OF THE USE OF THIS,
EVEN IF ADVISED OF THE POSSIBILITY OF SUCH DAMAGE.
