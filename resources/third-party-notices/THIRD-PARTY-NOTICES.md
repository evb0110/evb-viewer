# Third-Party Notices

EVB Viewer bundles the following third-party tools as platform
resources. Each component remains under its own license; the full license
texts are included in the `licenses/` directory alongside this file.

## PDF tile rasterizer (Hayro 0.10.0)

- Upstream: https://github.com/LaurenzV/hayro (`hayro` 0.10.0, `hayro-interpret` 0.10.0,
  `hayro-syntax` 0.10.0, `hayro-font` 0.6.0, `hayro-cmap` 0.1.2,
  `hayro-jpeg2000` 0.6.0, `hayro-jbig2` 0.5.0, `hayro-ccitt` 0.6.0,
  `hayro-postscript` 0.2.0)
- License: Apache License 2.0 or MIT (`licenses/Apache-2.0.txt`,
  `licenses/Hayro-and-Rust-PDF-Crates.txt`)
- Bundled as: `evb-pdf-tile.wasm` in the application archive, consumed from
  `evb0110/evb-pdf-rs` (`v0.1.2`, commit `0766ac38dc818b852c7ad187e510f4999e1dea9b`)
  with Hayro features `embed-fonts` and `embed-cmaps`.
- Embedded third-party assets compiled into `evb-pdf-tile.wasm`:
  - **PDFium / Foxit Standard 14 Type 1 fonts** (`hayro-font` 0.6.0 `embed-fonts`:
    `FoxitSans*.pfb`, `FoxitFixed*.pfb`, `FoxitSerif*.pfb`, `FoxitSymbol.pfb`,
    `FoxitDingbats.pfb`): Copyright 2014 PDFium Authors. Original code copyright
    2014 Foxit Software Inc. Licensed under BSD-3-Clause
    (`licenses/Foxit-PDFium-BSD-3-Clause.txt`).
  - **Adobe CMap resources** (`hayro-cmap` 0.1.2 `embed-cmaps`:
    `assets/cmaps.brotli`, generated from Adobe `cmap-resources` via
    https://github.com/LaurenzV/cmap-resources/tree/hayro): Copyright 1990-2023
    Adobe. Licensed under BSD-3-Clause (`licenses/Adobe-CMap-BSD-3-Clause.txt`).
  - **ICC color profiles** (`hayro-interpret` 0.10.0 and `hayro-jpeg2000` 0.6.0 /
    0.3.5: `CGATS001Compat-v2-micro.icc` and `ProPhoto-v2-micro.icc` from
    https://github.com/saucecontrol/Compact-ICC-Profiles, and `LAB.icc` generated
    with LCMS2): CC0 1.0 Universal (`licenses/CC0-1.0.txt`).
- Key statically linked transitive Rust crates in `evb-pdf-tile.wasm`:
  - [zune-jpeg 0.5.16-rc4 and zune-core 0.5.4](https://github.com/etemesi254/zune-image/tree/8fa2e50c31750f50768bd2eb919f4b7fc0c9e745),
    also used in the PDF tools. Copyright (c) zune-image developers.
    MIT license (`licenses/Hayro-and-Rust-PDF-Crates.txt`).
  - `brotli` 8.0.4 (with `brotli-decompressor` 5.0.3, `alloc-no-stdlib` 2.0.4,
    `alloc-stdlib` 0.2.4): BSD-3-Clause AND MIT (`licenses/Brotli-BSD-3-Clause-MIT.txt`).
  - `yoke` 0.8.4, `yoke-derive` 0.8.4, `zerofrom` 0.1.8, `zerofrom-derive` 0.1.8
    (ICU4X): Unicode License v3 (`licenses/Unicode-3.0.txt`).
  - `vello_cpu` 0.4.0, `vello_common` 0.4.0, `glifo` 0.5.0, `kurbo` 0.13.1,
    `polycool` 0.4.0, `peniko` 0.6.1, `color` 0.3.3, `fearless_simd` 1.3.0,
    `fearless_simd_macros` 0.1.0, `linebender_resource_handle` 0.1.1 (Apache-2.0 OR MIT);
    `moxcms` 0.8.2, `pic-scale` 0.7.16, `pxfm` 0.2.1 (BSD-3-Clause OR Apache-2.0);
    `ab_glyph_rasterizer` 0.1.10 (Apache-2.0); `phf` 0.13.1 crates (MIT);
    `foldhash` 0.2.0 and `zlib-rs` 0.6.9 (Zlib); `font-types` 0.12.7, `read-fonts` 0.46.0 & 0.47.0,
    `skrifa` 0.49.0 & 0.50.0, `euclid` 0.22.14, `guillotiere` 0.7.0,
    `siphasher` 1.0.5, `arrayvec` 0.7.9, `num-traits` 0.2.19, `fastrand` 2.5.0,
    `stable_deref_trait` 1.2.1 (MIT OR Apache-2.0). Copyright and permission
    notices: `licenses/Hayro-and-Rust-PDF-Crates.txt` and `licenses/Apache-2.0.txt`.

## Standard fallback fonts and Rust PDF crates (page tool engine)

- Both Rust renderers use the same 14 PDFium / Foxit fonts supplied by
  `hayro-font` 0.6.0. Copyright 2014 PDFium Authors, original code copyright
  2014 Foxit Software Inc. See `licenses/Foxit-PDFium-BSD-3-Clause.txt`.
- The page tool uses multi-character mappings from the Adobe Glyph List 2.0
  (https://github.com/adobe-type-tools/agl-aglfn), copyright 2002-2019 Adobe.
  See `licenses/Adobe-Glyph-List.txt` for the BSD-3-Clause license.
- Both engines embed the Adobe CMap resources described above via
  `hayro-cmap` 0.1.2. The page tool engine uses them for CJK text extraction.
- `evb-pdf-page-ops.wasm` also statically links `subsetter` 0.2.6 (MIT OR
  Apache-2.0; upstream `NOTICE` acknowledges MIT-licensed code adapted from
  `ttf-parser` and `fonttools`, reproduced in `licenses/Hayro-and-Rust-PDF-Crates.txt`),
  `hayro-jpeg2000` 0.3.5 (Apache-2.0 OR MIT, with CC0-1.0 ICC profiles),
  `unicode-linebreak` 0.1.5 (Apache-2.0), and `yoke` / `zerofrom` (Unicode-3.0).

## PDF page layer CSS and font tables (adapted from Mozilla PDF.js)

- Upstream: https://github.com/mozilla/pdf.js
- License: Apache License 2.0 (`licenses/Apache-2.0.txt`)
- Notice: Portions of `app/assets/css/pdf-layers.scss` (compiled into the
  application stylesheet) are adapted from Mozilla PDF.js, Copyright 2014
  Mozilla Foundation. EVB Viewer modified these layer styles for its
  independent Rust/DOM viewer and does not ship the PDF.js worker or runtime
  asset trees.
- The Rust page engine in `evb-pdf-page-ops.wasm` also uses adapted standard
  font metrics, encodings and glyph mappings (Copyright 2012 Mozilla
  Foundation) and standard font aliases (Copyright 2015 Mozilla Foundation)
  from Mozilla PDF.js under the same Apache License 2.0.

## Tesseract OCR

- Upstream: https://github.com/tesseract-ocr/tesseract and https://github.com/DanBloomberg/leptonica
- License: Apache License 2.0 (`licenses/Apache-2.0.txt`); Leptonica (`licenses/Leptonica.txt`)
- Bundled as: `evb-tesseract.wasm` and `evb-tesseract.mjs` in the application archive, Tesseract 5.5.3 and Leptonica 1.82.0 compiled to WebAssembly with Emscripten (`licenses/Emscripten.txt`), statically including zlib (`licenses/zlib.txt`) and Tesseract's glyphless PDF font.
- Tesseract 5.5.3's glyphless PDF font (`pdf.ttf`, Apache License 2.0) is also compiled unmodified into the page tool engine `evb-pdf-page-ops.wasm`, which embeds it, with the `CIDToGIDMap` stream Tesseract's PDF renderer writes, in the searchable text layers OCR saves into PDFs.

## Tesseract language models (tessdata_best)

- Upstream: https://github.com/tesseract-ocr/tessdata_best
- Modified: LSTM weights stored as float32; distributed from https://github.com/evb0110/evb-ocr-models
- License: Apache License 2.0 (`licenses/Apache-2.0.txt`)
- Bundled as: `tesseract/tessdata/*.traineddata`.

## qpdf

- Upstream: https://github.com/qpdf/qpdf
- License: Apache License 2.0 (`licenses/Apache-2.0.txt`)
- Bundled as: `evb-qpdf.wasm` and `evb-qpdf.mjs` in the application archive.

## DjVuLibre

- Upstream: https://djvu.sourceforge.net/
- License: GNU General Public License, version 2 or later
  (`licenses/GPL-2.0.txt`)
- Bundled as: `evb-djvulibre.wasm` and `evb-djvulibre.mjs` in the application
  archive, DjVuLibre 3.5.30 compiled to WebAssembly with Emscripten
  (`licenses/Emscripten.txt`), statically including Emscripten's Independent
  JPEG Group libjpeg port (`licenses/IJG-libjpeg.txt`). Built with the
  single-threaded Emscripten patch
  `scripts/patches/djvulibre-3.5.30-emscripten-nothreads.patch` by
  `scripts/build-djvulibre-wasm.sh`.
- This software is based in part on the work of the Independent JPEG Group.

## libjpeg-turbo 3.1.2 (browser page tool engine)

- Upstream: https://libjpeg-turbo.org/
- License: IJG and Modified (3-clause) BSD licenses
  (`licenses/libjpeg-turbo-3.1.2.txt`, `licenses/libjpeg-turbo-3.1.2-README.ijg.txt`)
- Bundled as: its 8-bit decompressor, statically linked into the page tool
  WebAssembly engine `evb-pdf-page-ops.wasm`, unmodified.
- This software is based in part on the work of the Independent JPEG Group.

## OpenJPEG 2.5.4 and wasi-libc (browser page tool engine)

- Upstream: https://www.openjpeg.org/, https://github.com/WebAssembly/wasi-libc
- License: BSD 2-Clause (`licenses/OpenJPEG-2.5.4.txt`); wasi-libc under
  MIT (`licenses/wasi-libc.txt`), its musl parts under MIT
  (`licenses/musl.txt`).
- Bundled as: OpenJPEG's decoder and the wasi-libc members `strcmp`, `atoi`,
  `lrintf`, `qsort` and `fmaf`, statically linked into the page tool
  WebAssembly engine `evb-pdf-page-ops.wasm`. OpenJPEG carries one change, the
  patch `native/pdf-image-combine/src/jpx_wasm/openjpeg-2.5.4-dwt-fma.patch`
  in the EVB Viewer repository.

## Microsoft Visual C++ runtime (Windows)

- Upstream: https://learn.microsoft.com/cpp/windows/latest-supported-vc-redist
- License: Microsoft Visual C++ Redistributable terms; redistributed
  unmodified as permitted for application-local deployment.
- Bundled as: `msvcp140*.dll`, `vcruntime140*.dll`, and `concrt140.dll` beside
  each Windows native tool that imports them.

## DejaVu Sans 2.37

- Upstream: https://github.com/dejavu-fonts/dejavu-fonts
- License: Bitstream Vera font license and DejaVu public-domain changes.
  The complete notice is in `licenses/DejaVu.txt`.
- Bundled as: the annotation editor font and font bytes in the native PDF writer.

## Source availability

DjVuLibre is distributed under the GNU GPL (GPL-2.0-or-later). EVB Viewer
builds the DjVuLibre WebAssembly engine with the patch and build script in the
EVB Viewer repository (`scripts/build-djvulibre-wasm.sh` and
`scripts/patches/djvulibre-3.5.30-emscripten-nothreads.patch`). Its complete
corresponding source code is available from the upstream project page listed
above.

Requests about the exact source of any bundled GPL-covered build can be filed
at https://github.com/evb0110/evb-viewer.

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
