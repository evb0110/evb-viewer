# Development

Setup, commands, packaging, checks, and the architecture boundaries enforced
in CI. Start at [CONTRIBUTING.md](../../CONTRIBUTING.md) for what is welcome;
this page is how to build and verify.

## Desktop Packaging

The Electron app is configured to package:

- macOS: DMG and ZIP (the ZIP is the updater payload)
- Windows: NSIS installer
- Linux: DEB

The GitHub release workflow builds:

- macOS arm64
- Windows x64 and arm64 (both required before the release is promoted)
- Linux x64 and arm64

Microsoft Store AppX packages are built only when `store-appx.yml` is
dispatched by hand for a release tag.

Linux has no in-app update feed. The updater runs only on macOS arm64 and the
standalone Windows installers; on Linux the manual update check reports that
in-app updates are unsupported, and users install the newer `.deb` from the
download page.

Desktop releases bundle native tools for OCR, image export, page operations, and DjVu handling. The packaging and verification scripts live under `scripts/`, and platform resources are assembled into `resources/`.

## Repository Layout

```text
app/        Shared Nuxt viewer UI, PDF/DjVu components, workspace shell
electron/   Electron main/preload code and native-tool-backed features
server/     SSR routes for the root web build (sitemap, robots)
landing/    Separate Nuxt landing/download/docs site
packages/   Shared contracts, i18n core/messages, release-selection logic
resources/  Bundled native binaries and OCR language data
scripts/    Build, packaging, resource-bundling, and release helpers
tests/      Unit, integration, and Electron E2E coverage
docs/       Project-specific implementation and release notes
```

## Tech Stack

- Electron 42
- Nuxt 4 + Vue 3 + TypeScript 6 (TypeScript 7 native compiler for plain-TypeScript checks)
- Nuxt UI 4 + Tailwind CSS 4
- The pinned EVB PDF.js fork for rendering
- `pdf-lib` as a PDF object parser in the renderer
- WebAssembly engines in `public/wasm` and `resources/wasm` (`evb-pdf-page-ops.wasm`, `evb-scan-cleanup.wasm` / `evb-scan-cleanup-threads.wasm`, `evb-pdf-image-combine.wasm` / `evb-pdf-image-combine-host.wasm`, `evb-pdf-search.wasm`, `evb-qpdf.wasm`, `evb-djvulibre.wasm`, and `evb-tesseract.wasm`) shared across desktop and browser workflows
- Vitest, Playwright, and Puppeteer-based Electron E2E coverage

## Getting Started

### Requirements

- Node.js latest LTS, currently `26.x`
- `pnpm` `10.x`
- Rust through `rustup`, with the WebAssembly targets that `pnpm dev`, `pnpm build`
  and `pnpm test:unit` use to build the browser WASM tools:
  `rustup target add wasm32-unknown-unknown wasm32-wasip1-threads`

### Root App Setup

```bash
pnpm install
```

The install prepare step fetches the pinned native tools for the host. Run
`pnpm run fetch:runtime-binaries` to refresh them. The complete Linux host setup
is `bash scripts/setup-linux-dev-host.sh`; it already fetches these archives.

### Root App Commands

```bash
# Default desktop development flow (Nuxt dev server + Electron)
pnpm dev

# Web workspace only
pnpm dev:web

# Nuxt SSR web build
pnpm build

# Nuxt build + Electron bundles
pnpm build:desktop

# Run the built desktop app locally
# Best used after: pnpm build:desktop
pnpm start

# Package installers for the current host, or for a selected electron-builder target
pnpm dist
pnpm dist --mac
pnpm dist --win
pnpm dist --linux
```

### Landing Site Setup

The landing site is a separate Nuxt app with its own lockfile:

```bash
cd landing
pnpm install
pnpm dev
```

Its runtime release API uses:

- `NUXT_GITHUB_OWNER`
- `NUXT_GITHUB_REPO`
- `NUXT_GITHUB_API_BASE`
- `NUXT_GITHUB_TOKEN` (optional)

Copy `.env.example` files when you need local environment overrides. Do not commit filled-in `.env` files.

## Testing And Verification

### Useful tests

Test observable behavior with the smallest fixture that reproduces the defect.
Use real collaborators when they clarify the behavior, and mocks when they make
the test smaller and deterministic. Mock counts and allowlists are not quality
checks. Remove tests that only freeze source text, file layout, or test inventories.

```bash
# Root app lint and fast static checks
pnpm lint
pnpm run format:check
pnpm run format

# Web deploy source check, split out from lint
pnpm run check:static:assets

# Type checks
pnpm typecheck

# Unit tests
pnpm run test:unit

# Optional coverage diagnostic
pnpm run test:coverage

# Heavy generated Electron bundle static-integrity check
pnpm run test:electron-bundle-static-integrity

# No-build static integrity against an existing dist-electron/
pnpm run test:electron-bundle-static-integrity:no-build

# Fast release/local policy loop
pnpm exec vitest run --project unit-policy tests/unit/scripts/releasePolicy.test.ts

# One Electron E2E lane (see the lane table in docs/contributing/ci.md)
pnpm run test:e2e e2e-smoke

# Root lint, typecheck, and unit suite
pnpm lint
pnpm typecheck
pnpm run test:unit

# Refresh pinned native-resource archives for this host
pnpm run fetch:runtime-binaries

# Host-side release verification
pnpm run release:verify
```

Electron E2E sessions set `EVB_BUILT_RENDERER=1`, so Electron serves
`nuxt-output/public` through the `evb-viewer://app` protocol as the packaged
app does, and no Nuxt server starts. The Vitest setup refuses to run when that
build is missing or older than `app/`, `packages/` or `nuxt.config.ts`. An
agent session can use the same renderer with
`EVB_BUILT_RENDERER=1 pnpm electron:run start`. Session boot is a suite
hook, so a filtered command such as `vitest ... -t 'specific journey'` does not
need to include a synthetic infrastructure-test title.

`pnpm dev` prints one line format for the main process, the renderer console
and Electron's own output. [Logging](logging.md) describes the record, the
levels, where each sink writes, and `pnpm electron:run logs --app` for reading
the structured app log.

Failed fixture-backed E2E tests retain their bounded session log, diagnostics,
and an automatic renderer screenshot under `.devkit/sessions/e2e-*/`. Set
`EVB_E2E_PRESERVE_ARTIFACTS=1` to retain the same diagnostics for successful
local runs. CI enables retention and uploads session logs and screenshots
with `if: always()`; Electron browser profile data is
intentionally excluded from the upload.

Root app checks are intentionally scoped to the browser/Electron app and shared
packages. The landing site is checked from `landing/` with its own dependency
install and build commands.

`pnpm run release:verify` is the full host-side release proof. Its checks phase
produces one strict build and a source/toolchain/target-fingerprinted receipt;
the package phase reuses those exact outputs only while both the inputs and
artifact hashes still match. Standalone package verification builds normally.
Select coverage reports and stress tests only when they answer
a concrete question. Run native and
platform checks when the changed behavior requires them. For local iteration, use file-scoped loops
such as `pnpm exec oxlint app/path/to/change.ts --deny-warnings --report-unused-disable-directives`,
`pnpm exec vitest run --project unit-policy tests/unit/scripts/releasePolicy.test.ts`, or
`pnpm run test:electron-bundle-static-integrity:no-build` after
`dist-electron/` already exists. Select
`node scripts/run-all-gates.mjs` when full local release verification is needed. Every pull request, every
push to `main`, and every integration-candidate push runs the hosted checks;
the release cutter trusts only the exact-SHA push run. The dormant Python page-processor was
removed after the native scan-cleanup pipeline superseded it and remains
recoverable from git history. CI selects the relevant Electron behavior lanes by changed area. Broader
PDF tab diagnostics remain available through their dedicated workflow.

Electron E2E lanes are the directories of `tests/e2e/electron`;
[the CI guide](./ci.md#electron-e2e-lanes) lists them. They run against the
production renderer build, not the Nuxt dev server. Run one with
`pnpm run test:e2e <lane>`, or reuse an existing build with
`bash scripts/test-electron-e2e-headless.sh --no-build <lane>`; after editing
`app/`, rebuild with `pnpm build` first, or the lane tests the old renderer.
The generated-fixture nightly lanes run the same way: `e2e-large-pdf` (set
`EVB_E2E_REQUIRE_LARGE_PDF_FIXTURE=1`) and `e2e-search` (run
`node scripts/build-wasm-tool.mjs pdf-search` first). The exact-fixture lane runs only on a
machine with the private PDFs staged; set `EVB_EXACT_FIXTURE_PROFILE` to the
manifest profile and set `EVB_E2E_LARGE_PDF_FIXTURE` to the staged 882-page PDF
for `localZaliznyak882`. Run `pnpm run test:e2e e2e-exact-pdf` there. The
2,646-page acceptance also needs `EVB_E2E_XLARGE_PDF_FIXTURE` set to its staged
fixture path.
To replay a captured PDF, set `EVB_SEARCH_SCROLL_PDF` and override its query,
result count, target group, target viewer page, or target match with the
corresponding `EVB_SEARCH_SCROLL_*` variables before running the named project.
The manually dispatched macOS `pnpm run test:e2e:visible-window` lane deliberately
uses the real show/maximize/focus lifecycle. Unlike the default hidden lanes,
running it locally can bring the development app to the foreground.

Broader regressions such as page operations, DOCX/image export, browser/desktop page extraction, recent-files persistence, and external-open routing are covered by fast unit tests so releases do not depend on long serial UI automation.

## OCR Tuning

The desktop OCR pipeline supports two common concurrency knobs:

| Variable          | Default    | Description                     |
| ----------------- | ---------- | ------------------------------- |
| `OCR_CONCURRENCY` | `cpuCount` | Max pages processed in parallel |

Release and stress runs can set `EVB_OCR_MODEL_DOWNLOAD_CONCURRENCY` from 1 to 8; unset or `0` uses the tier default of 1 for low-tier machines and 3 otherwise.

The OCR quality corpus harness (`scripts/test-ocr-quality-corpus.mjs`, invoked by
`pnpm run test:ocr:quality:required`) measures faithful Unicode character and word
error rates for raw recognition, saved-PDF text, and degraded pages with external
Poppler on `PATH` as an independent text-extraction oracle. Note: its production
PDF stage is currently blocked in plain Node because `runOcrJob` rasterizes via
Electron's `pdfRasterHost` (`BrowserWindow`) and requires migration to a hidden
Electron harness. To compare against the dev-only native `evb-scan-cleanup` CLI
once migrated, build it with `pnpm run build:scan-cleanup` and pass
`EVB_SCAN_CLEANUP_PATH`.

Tesseract remains the default OCR backend. Improve wrapper profiles, language
ordering, rendering, and preprocessing first; treat PaddleOCR or vision models
as future optional backends only after they have a repeatable quality, packaging,
privacy, and searchable-PDF story.

## Architecture Notes

The root app is a shared Nuxt codebase used by both the browser workspace and the Electron shell:

- `/` is the browser workspace
- `/electron` is the desktop-only shell route
- `/workspace` is a compatibility redirect

Architecture boundaries are enforced in CI and local validation:

- `electron/**` must not import `app/**`
- `landing/**` must not import `app/**`
- `app/services/**` must not import `app/composables/**`
- cross-feature boundaries are checked by `pnpm run check:architecture`
