# Contributing

Bug reports, feature requests, translation corrections, and documentation
fixes are welcome. Use the issue templates and describe what you expected,
what happened, and how to reproduce it. For scan cleanup or OCR problems,
include a representative page you can share and describe its source.
See [what scans work](docs/user/what-scans-work.md).

Open an issue and agree on the approach with the maintainer before submitting
a code change. Small, obvious fixes such as a typo or a broken link can go
straight to a pull request. The `good first issue` label marks work available
for contributors.

Keep pull requests focused. Explain the user-visible change and how you
verified it. Include screenshots or a recording for UI changes.

## Development setup

Prerequisites:

- Node.js `26.x`
- `pnpm` `10.x`
- Rust via `rustup` with WebAssembly targets: `rustup target add wasm32-unknown-unknown wasm32-wasip1-threads`

Common commands:

- `pnpm install` — install web/tooling dependencies and prepare Nuxt
- `cd desktop && cargo run -p evb-desktop` — run the native desktop app locally
- `pnpm run dev:web` — run the browser app locally (`pnpm run dev` and `pnpm run build:desktop` target the legacy Electron shell)
- `pnpm run lint`, `pnpm run typecheck`, `pnpm run test:unit` (or `pnpm exec vitest run --project unit-*`) — verify changes
- `pnpm run visual:review` captures [named viewer states for visual review](docs/visual-review.md) in headless Chromium

## PDF runtime and oracle

Desktop, browser, and extension builds use the Rust page tool in
`native/pdf-page-ops`, the standalone PDF reader and tile renderer from
`evb0110/evb-pdf-rs`, and the search index in `native/pdf-search`. The pinned PDF.js fork in `vendor/pdfjs-dist/`
is a development dependency. Tests compare Rust results against it, and
product builds exclude its runtime and worker.

Run `pnpm run test:rust`, `pnpm run test:unit`, and
`pnpm run test:integration:wasm` to exercise the engines and comparisons.
Use `pnpm run verify:pdfjs-provenance` to check the reference package.

Follow the [Code of Conduct](CODE_OF_CONDUCT.md). Report security issues
privately through the [security policy](SECURITY.md).
