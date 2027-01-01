# evb-engine

This Rust crate turns document requests into page data or output files.
The desktop app starts the executable next to it. The browser loads the
[WebAssembly build](src/wasm.rs). Android calls the [native library](src/android.rs)
through JNI.

## Follow a page turn

Start in the [desktop client](../../desktop/src/engine.rs) at `ViewProcess`.
A reader keeps an `evb-engine view` process open for a document revision.
Views of that revision can share the reader and the pages it has prepared.

[view.rs](src/view.rs) reads one JSON request per line from standard input.
After opening the document, the client can request a tile or text. Read one
JSON header line from standard output, then exactly `bytes` bytes of payload
before reading another header. A tile can contain newline bytes.
[DjVu](src/view/djvu.rs) uses the same framing.

## Follow a job

1. [main.rs](src/main.rs) reads one JSON line for `evb-engine run`, or a file
   for `evb-engine run job.json`. The `serve` command accepts successive jobs.
2. [protocol.rs](src/protocol.rs) defines `Request`, `Job` and `Event`.
   A request names immutable inputs, a private scratch directory, the job and
   optional resource limits. The `generated_typescript` test checks the
   [TypeScript contract](../../packages/contracts/engine.generated.ts).
3. [run_with_progress](src/lib.rs) dispatches the job. Standard output carries
   one JSON event per line, ending in a result or error. The caller decides
   whether to commit files from scratch to the document or export them.

## Below the dispatcher

- [PDF operations](../pdf-page-ops/) use the reader and renderer pinned in
  [Cargo.toml](Cargo.toml). [Search](../pdf-search/) has a desktop job and
  [image assembly](../pdf-image-combine/) builds new PDFs.
- [Scan jobs](../scan-job/) run [cleanup](../scan-cleanup/) over images
  supplied by the [host](../evb-native-support/).
- [OCR](src/ocr/) prepares page images, calls the [recognizer](../evb-ocr/)
  and applies [language and layout rules](../ocr-policy/).

See the [crate map](../../README.md#where-to-find-a-document-operation)
for codecs and shared image processing.
