# EVB Viewer

EVB Viewer turns raw scans and DjVu files into clean, searchable, annotatable
PDFs: native scan cleanup, Tesseract OCR in 36 languages and for early printed
books, annotation, and export. It runs offline on macOS, Windows, and Linux, and
the same workspace
runs in a browser tab with nothing to install. It is free and the source is
MIT.

The document is also an AI workspace. An optional assistant, off by default,
can operate the open document for you, and the app runs a local MCP server so
Claude Code, Cursor, or any other MCP client can drive it too.

<!-- Replace with docs/media/hero-before-after.png (one scanned page, raw left,
     cleaned and OCR'd right) once that image exists. -->
![The EVB Viewer workspace](docs/screenshot.png)

[Workspace guide](docs/user/workspace.md) · [Formats and OCR languages](docs/user/formats-and-languages.md)

## Try it without installing

[web.evb-viewer.com](https://web.evb-viewer.com) runs the same workspace in a
browser tab, with no account and no install. Open a local PDF, DjVu file, or
image and you can read it, search it, annotate it, reorder, rotate, crop and
extract pages, and export the result. The document is opened by the page itself
and never uploaded, and the page operations run the same Rust code as the
desktop app, compiled to WebAssembly.

Scan cleanup and OCR run in the browser too, with every OCR language the desktop
app reads. Large browser jobs depend on the browser's memory and storage. The
assistant and local MCP server require the desktop app.

## Install

One codebase, four targets. The Windows and Linux builds are native on x64 and
ARM64; the macOS build targets Apple Silicon.

| Platform | Download |
| --- | --- |
| macOS | [DMG](https://github.com/evb0110/evb-viewer/releases/latest) (Apple Silicon) |
| Windows | [Installer](https://github.com/evb0110/evb-viewer/releases/latest) (x64 and ARM64) |
| Linux | [DEB](https://github.com/evb0110/evb-viewer/releases/latest) (x64 and ARM64) |
| Browser | [web.evb-viewer.com](https://web.evb-viewer.com) (no install) |

[evb-viewer.com](https://evb-viewer.com) offers the same builds and picks the
right installer for the machine you are on, alongside the feature pages and the
user guide. Every release ships `SHA256SUMS` and build provenance files.

### Update channels (Stable and Nightly)

Desktop builds ship on two tracks: **Stable** (recommended) and **Nightly**
(earlier, less-tested builds). On the native desktop app, Stable and Nightly
are separate installers rather than an in-app channel switch:

- **Stable** builds check for newer Stable releases.
- **Nightly** builds show a **Nightly** badge beside the version in
  **Settings → About** and check both tracks, so a newer Stable release
  overtakes Nightly automatically.
- Direct-download builds on macOS (Apple Silicon), Windows 10 1803+ / 11
  (x64 and ARM64), and supported Linux `.deb` installs (polkit + systemd)
  update in-app via **Settings → Updates** or **Check for Updates**. Microsoft
  Store builds update through Microsoft Store.

### Upgrading from 0.1.x (Electron)

Version 0.2.0 replaces the older Electron desktop app with a native Rust + GPUI
app. Key differences from 0.1.x:

- No Electron or Node runtime ships; the app runs a native `evb-engine` worker.
- Linux `.deb` installs now support in-app updates on systems with polkit and
  systemd (falling back to manual download otherwise).
- Stable and Nightly are separate installers instead of an in-app channel switch.
- Pen tablet mode uses fixed stroke widths (pen pressure sensitivity and the
  Pen pressure setting are not present in the native app).
- Clicking a direction icon in **Split view** immediately opens another view of
  the current document in that direction.
- Stdio MCP clients use `<evb-viewer-executable> --mcp-proxy` with
  `EVB_MCP_URL` and `EVB_MCP_TOKEN` instead of `scripts/evb-mcp-proxy.mjs`.
- Saved sensitive assistant environment variables need to be re-entered once in
  Settings so the native app stores them in your OS keychain.

## System requirements

| Platform | Minimum |
| --- | --- |
| macOS | macOS 14 Sonoma or later, Apple Silicon |
| Windows | Windows 10 (version 1803 or later) or Windows 11, x64 or ARM64 |
| Linux | glibc 2.35 or later (Ubuntu 22.04, Debian 12 or newer), x64 or ARM64 |
| Browser | Chrome or Edge 128, Firefox 115, Safari 17.4, or later |

The desktop app does not run on Windows 7, 8 and 8.1 or on Intel Macs. On
Windows 7, 8 and 8.1, use the web app in Firefox 115 ESR, the last Firefox for
those systems. The browser build needs WebAssembly and the origin private file
system. In browsers without the File System Access API, such as Firefox and
Safari, saving downloads a copy instead of writing to the opened file.

## What it does

The app is built around one workflow, from a shoebox of scans to a document you
can search.

- **Open** PDF, DjVu, and image batches. Combine loose page images into one PDF.
- **Clean** scanned pages: deskew, despeckle, binarize, crop, and split
  two-page spreads. This runs in a native Rust engine, not a filter chain.
- **OCR** the pages with Tesseract and `tessdata-best` models in 36 languages,
  including Ancient Greek, Hebrew, Arabic, Syriac and Latin. Each language
  model downloads once, when you first run OCR with it, and then works offline. Books printed
  before about 1800 keep their long s (ſ), æ, œ and ct in any Latin-script
  language.
- **Export** a searchable PDF, or DOCX (in the page's columns), PNG, JPG, and
  multi-page TIFF.
- **Annotate** with free text, ink, highlight, shapes, arrows, notes, and
  placed images. Edit bookmarks, page labels, and page order from the sidebar.
- **Work at scale** across tabs, split panes, and multiple windows, with tab
  transfer between windows.
- **Keyboard and screen-reader access** through native OS accessibility trees
  for the interface and visible PDF pages; see
  [working with documents](docs/user/workspace.md#screen-readers-and-keyboard-access)
  for current capabilities and limits.

## The AI assistant and the MCP server

The assistant works on the document you have open. It can rebuild a
book's outline from its printed table of contents, apply page labels from the
printed page numbers, find every mention of a term across a scanned volume, or
report where the OCR text layer is thin.

The assistant is off by default. When you enable it and sign in, the assistant
can send the document content it reads to your configured provider using your
own account. Cleanup, OCR, search, export, and annotation run locally. The hosted
browser build can send optional analytics and downloads OCR models on demand.

EVB Viewer looks for an installed Codex executable via `CODEX_CLI_PATH`, the
macOS Codex app, your `PATH`, or `~/.local/bin`. You can also set a binary path
in Settings. Claude uses the installed Claude Code CLI, and you can add an
installed Pi CLI as a provider in Settings. See
[the assistant](docs/user/assistant.md) for the setup and what to ask it.

The same capabilities are available to outside agents. With external MCP
enabled, the running app exposes a local Model Context Protocol server with
15 document tools plus resources and prompts, so Claude Code, Cursor, or any
MCP client can read pages, search, and drive the viewer. See
[connecting an MCP client](docs/user/mcp-clients.md).

## Why this exists

Cleaning and recognizing a scanned book is a solved problem only if you pay for
ABBYY FineReader or assemble a chain of ScanTailor, OCRmyPDF, and a separate
viewer. Neither path handles DjVu as a first-class input, and neither lets you
fix the result in the same window where you read it. EVB Viewer is for the
people who hit that wall: archivists, librarians, historians, philologists, and
anyone maintaining a personal library of scans.

## Engineering

EVB Viewer is written and maintained by one person. The desktop app is native
Rust and GPUI with a native `evb-engine` worker process; the web app, Chrome
extension, and Android UI run Nuxt and Vue with the same Rust engines compiled
to WebAssembly (or native shared libraries on Android).

- **Rust document and scan engines** for scan cleanup (the largest crate, with
  its own JBIG2 codec and raster IO), page operations, image combination, and
  PDF search. Desktop runs them natively in `evb-engine`; the browser runs them
  in WebAssembly.
- **Rust handles PDF display and editing.** The viewer paints bounded display
  lists and raster tiles. One writer owns document serialization, incremental
  saves, and multi-gigabyte documents.
- **A local MCP server** with a capability registry and three assistant drivers
  for the Codex app-server, Claude Code CLI (`--print` `stream-json`), and Pi
  RPC. Configurable provider instances use the user's own logins and are limited
  to EVB's tools. Each assistant request is bound to one window, tab, document,
  and revision, over a random port behind a bearer token.
- **Release engineering**: Developer ID signed and notarized macOS DMGs, signed
  Android APKs, Windows NSIS installers, Linux `.deb` packages, in-app updates
  on macOS, Windows, and supported Linux `.deb` installs, `SHA256SUMS`, and
  build provenance.
- **Opt-in diagnostics.** Crash reporting is consent-gated and off until you
  turn it on. On native desktop, crash reports are sent directly to Sentry over
  HTTPS with only allowlisted source locations, engine work kind, and process
  exit status (never panic messages, memory dumps, paths, file names, URLs, or
  document text). In the browser and Chrome extension, client-side scrubbing
  removes paths, file names, URLs, and quoted text before anything leaves the
  machine.

### How it is built

This repository is developed with a heavily gated AI-assisted workflow. Every
change, whoever or whatever writes it, goes through the same lint, type, unit,
integration, and packaged-app checks before it lands, and a commit that adds or
weakens a check is rejected unless a human asked for it. The commit count is
high for that reason. The repository-specific rules that workflow runs under are in
[AGENTS.md](AGENTS.md) (which also points to machine-local shared rules outside
this repository). The design decisions are mine.

## Status

Actively developed. Viewing, editing, annotation, OCR, scan cleanup, export,
and the release pipeline are stable and used daily. The assistant and the
external MCP server are opt-in and still moving. The hosted browser build
sends no server-side error reports.

## Docs

- [Project site](https://evb-viewer.com) and the
  [browser workspace](https://web.evb-viewer.com)
- [Formats, runtimes, and languages](docs/user/formats-and-languages.md)
- [The assistant](docs/user/assistant.md) and
  [connecting an MCP client](docs/user/mcp-clients.md)
- [Contributing](CONTRIBUTING.md) · [Security](SECURITY.md) · [Support](SUPPORT.md) · [Code of Conduct](CODE_OF_CONDUCT.md)
- [Third-party notices](THIRD_PARTY_NOTICES.md)

## License

[MIT](LICENSE) Copyright (c) 2026 Eugene Barsky
