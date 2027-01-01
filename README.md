# EVB Viewer

EVB Viewer is a PDF and DjVu reader and PDF editor. You can open a book in
two panes, search across tabs, mark up pages and edit the outline. To make a
searchable PDF from scans, combine the images, split facing pages, straighten
the text and run optical character recognition (OCR).

[![EVB Viewer on Linux with the Pages sidebar open beside a USGS fact sheet on rivers and streams](docs/screenshot.png)](https://pubs.usgs.gov/publication/fs20183081)

[Open in a browser](https://web.evb-viewer.com) · [Download the app](https://github.com/evb0110/evb-viewer/releases/latest) · [Project site](https://evb-viewer.com)

Choose the DMG for Apple silicon, the Windows installer or Linux DEB for
x64 or ARM64, or the Android APK for ARM64. The browser opens local files.
On desktop, the optional assistant can send document content to the provider
you choose. Access for external Model Context Protocol (MCP) clients is a
separate setting.

Stable is the default release channel. On Apple silicon Macs, turn on
**Settings → Updates → Get Nightly versions** to try less-tested builds.

[Workspace](docs/user/workspace.md) · [Formats and languages](docs/user/formats-and-languages.md) · [Assistant](docs/user/assistant.md) · [MCP clients](docs/user/mcp-clients.md)

## How it is built

The [desktop app](desktop/ARCHITECTURE.md) in `desktop/` uses Rust and GPUI.
It owns windows, tabs, edits, undo and saving. Two panes can share one
document while keeping their own zoom and position. [evb-ui](desktop/crates/evb-ui/)
in `desktop/crates/evb-ui/` is our GPUI framework for controls, layout,
themes and interaction.
[Viewer-specific controls](desktop/src/ui/) connect it to the app.

The [Rust engine](native/evb-engine/) in `native/evb-engine/` runs as a
child process of the desktop app. When you turn a page, the app asks `evb-engine view` for
tiles over standard input. It reads a JSON header and the tile bytes from
standard output, then GPUI draws them. For a job such as OCR, the app starts
`evb-engine run`, sends one JSON request and reads progress and the result.
The app decides when to publish the output.

The [web app](app/) uses Nuxt and Vue. It runs Rust document operations
locally as WebAssembly. The [Chrome extension](packages/chrome-extension/)
opens the same workspace for PDF and DjVu links. [Android](android/) runs
that workspace in a WebView and calls the native Rust library through JNI
for background jobs.

### Where to find a document operation

The PDF reader and tile renderer come from [evb-pdf-rs](https://github.com/evb0110/evb-pdf-rs).
The table lists the local crates under [native](native/).

| Crate directory | Work |
| --- | --- |
| [pdf-page-ops](native/pdf-page-ops/) | Read and change PDF pages, structure and annotations. |
| [pdf-search](native/pdf-search/) | Index and search page text. |
| [pdf-image-combine](native/pdf-image-combine/) | Assemble images into a PDF. |
| [evb-djvu](native/evb-djvu/) | Decode DjVu pages and convert them to PDF. |
| [scan-job](native/scan-job/) | Run scan detection and conversion jobs. |
| [scan-cleanup](native/scan-cleanup/) | Find page content, deskew and clean scans. |
| [scan-primitives](native/scan-primitives/) | Store pixels and find connected regions. |
| [evb-ocr](native/evb-ocr/) | Recognize text and return lines, words and positions. |
| [evb-ocr-inference](native/evb-ocr-inference/) | Run the recognition models. |
| [ocr-policy](native/ocr-policy/) | Choose languages and arrange recognized text. |
| [evb-ml](native/evb-ml/) | Detect page orientation, layout and tables. |
| [evb-image-codecs](native/evb-image-codecs/) | Decode images for PDF operations. |
| [evb-raster-io](native/evb-raster-io/) | Read and write raster images. |
| [jbig2-codec](native/jbig2-codec/) | Compress black and white pages. |
| [evb-native-support](native/evb-native-support/) | Share file access, memory budgets and batch scheduling. |

## Build and test

Start at the repository root with rustup, Node.js and pnpm. See
[package.json](package.json) for the Node.js and pnpm versions. Run Cargo
inside each workspace so it picks up the right toolchain.

On macOS or Linux with the platform development libraries installed,
build both executables into the same directory and start the viewer.

```sh
(cd native && cargo build --locked -p evb-engine --bin evb-engine --target-dir ../desktop/target)
(cd desktop && cargo run --locked -p evb-desktop --bin evb-viewer-next)
```

On Windows, also build `evb-windows-job-launcher` from [native](native/windows-job-launcher/)
and put it beside the executables.

Run the engine library tests and the desktop tests separately.

```sh
(cd native && cargo test --locked -p evb-engine --lib)
cd desktop
cargo build --locked -p evb-desktop --example fake-provider
cargo test --locked -p evb-desktop --bin evb-viewer-next
```

For the web app, start again at the repository root. Run the tests in a
second terminal.

```sh
rustup target add wasm32-unknown-unknown wasm32-wasip1-threads
pnpm install
pnpm run dev:web
```

```sh
pnpm run test:unit
```

[MIT license](LICENSE)
