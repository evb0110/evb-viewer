# Third-Party Notices

EVB Viewer bundles the following third-party tools as platform
resources. Each component remains under its own license; the full license
texts are included in the `licenses/` directory alongside this file.

## Tesseract OCR

- Upstream: https://github.com/tesseract-ocr/tesseract and https://github.com/DanBloomberg/leptonica
- License: Apache License 2.0 (`licenses/Apache-2.0.txt`); Leptonica (`licenses/Leptonica.txt`)
- Bundled as: `evb-tesseract.wasm` and `evb-tesseract.mjs` in the application archive, Tesseract 5.5.3 and Leptonica 1.82.0 compiled to WebAssembly with Emscripten (`licenses/Emscripten.txt`), statically including zlib (`licenses/zlib.txt`) and Tesseract's glyphless PDF font.
- Tesseract 5.5.3's glyphless PDF font (`pdf.ttf`, Apache License 2.0) is also compiled unmodified into the page tool engine `evb-pdf-page-ops.wasm`, which embeds it, with the `CIDToGIDMap` stream Tesseract's PDF renderer writes, in the searchable text layers OCR saves into PDFs.

## Tesseract language models (tessdata_best)

- Upstream: https://github.com/tesseract-ocr/tessdata_best
- License: Apache License 2.0 (`licenses/Apache-2.0.txt`)
- Bundled as: `tesseract/tessdata/*.traineddata`.

## qpdf

- Upstream: https://github.com/qpdf/qpdf
- License: Apache License 2.0 (`licenses/Apache-2.0.txt`)
- Bundled as: `qpdf/<platform>-<arch>` binaries and support libraries.

## Poppler

- Upstream: https://poppler.freedesktop.org/
- License: GNU General Public License, version 2 or version 3
  (`licenses/GPL-2.0.txt`, `licenses/GPL-3.0.txt`)
- Bundled as: `poppler/<platform>-<arch>` binaries, support libraries, and
  the CMap/encoding data under `poppler/<platform>-<arch>/share`.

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

Poppler and DjVuLibre are distributed under the GNU GPL. EVB Viewer bundles
unmodified upstream builds of Poppler invoked as separate processes, and builds
the DjVuLibre WebAssembly engine with the patch and build script in the EVB
Viewer repository (`scripts/build-djvulibre-wasm.sh` and
`scripts/patches/djvulibre-3.5.30-emscripten-nothreads.patch`). Their complete
corresponding source code is available from the upstream project pages listed
above. Requests about the exact source of the bundled builds can be filed at
https://github.com/evb0110/evb-viewer.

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
