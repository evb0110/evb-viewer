# `@evb/pdf-engine`

Headless Rust/WASM PDF reading, text extraction, metadata, outline, and tiled rendering engine with a pdf.js-shaped TypeScript API.

`@evb/pdf-engine` is a standalone, framework-agnostic document engine. It is **not** a drop-in full pdf.js UI viewer (it does not bundle viewer chrome, DOM text/annotation layers, XFA, or interactive PDF form scripting). It owns the binary PDF parsing, sparse range reading, bounded decryption, text extraction, outline/metadata/label/annotation inspection, viewport math, and headless RGBA or Canvas 2D tiled rasterization layers, with `valibot` as its sole npm runtime dependency.

## Quick Start

### Browser: `Uint8Array` (universal baseline, no JSPI or Worker required)

```ts
import { openDocument } from '@evb/pdf-engine';

const doc = await openDocument({
  data: pdfBytes,
  readerWasm: '/wasm/evb-pdf-reader.wasm',
  tileWasm: '/wasm/evb-pdf-tile.wasm',
  password: optionalPassword, // omit for unencrypted or owner-locked PDFs
});

try {
  const [metadata, outline, labels] = await Promise.all([
    doc.getMetadata(),
    doc.getOutline(),
    doc.getPageLabels(),
  ]);

  const page = await doc.getPage(1);
  const viewport = page.getViewport({ scale: 1.5 });
  const text = await page.getTextContent();
  const rgba = await page.renderToRGBA({ viewport });
  console.log({ pages: doc.numPages, metadata, outline, labels, text, rgba });
} finally {
  await doc.loadingTask.destroy();
}
```

### Browser: `Blob` in a Dedicated Worker (`FileReaderSync`, no JSPI required)

```ts
import { openDocument } from '@evb/pdf-engine';

const doc = await openDocument({
  blob: fileInput.files[0]!,
  readerWasm: '/wasm/evb-pdf-reader.wasm',
  tileWasm: '/wasm/evb-pdf-tile.wasm',
  workerUrl: new URL('@evb/pdf-engine/rangeWorker', import.meta.url),
});
```

### Browser: Sparse HTTP `Range` Streaming via WebAssembly JSPI

```ts
import { openDocument, PdfRangeJspiUnavailableError } from '@evb/pdf-engine';

const doc = await openDocument({
  range: {
    length: contentLength,
    maxRangeBytes: 256 * 1024,
    allowMaterializeFallback: false, // opt in to bounded full fetch when JSPI is absent
    async readRange(offset, length, signal) {
      const end = offset + length - 1;
      const res = await fetch(pdfUrl, {
        headers: { Range: `bytes=${offset}-${end}` },
        signal,
      });
      if (!res.ok) throw new Error(`HTTP ${res.status}`);
      return new Uint8Array(await res.arrayBuffer());
    },
  },
  readerWasm: '/wasm/evb-pdf-reader.wasm',
  tileWasm: '/wasm/evb-pdf-tile.wasm',
});
```

### Node.js (`@evb/pdf-engine/node`)

Positional `fs.openSync` / `fs.readSync` with a bounded 1 MiB LRU block cache (never buffers whole files into RAM):

```ts
import { openFile, openBytes, openRange } from '@evb/pdf-engine/node';

const doc = await openFile('/path/to/document.pdf', {
  readerWasm: './public/wasm/evb-pdf-reader.wasm',
  tileWasm: './public/wasm/evb-pdf-tile.wasm',
  password: optionalPassword,
});

try {
  const page = await doc.getPage(1);
  const rgba = await page.renderToRGBA({ viewport: page.getViewport({ scale: 1 }) });
  console.log(`${rgba.width}x${rgba.height} (${rgba.data.byteLength} bytes)`);
} finally {
  await doc.loadingTask.destroy();
}
```

### Password-Protected Documents

- **Owner-locked PDFs (empty user password)** decrypt automatically on `evb-pdf-reader.wasm` without supplying `password`.
- **User-password PDFs** throw `PdfEngineError` with `error.code === 'needs-password'` when `password` is omitted or incorrect. Retry `openDocument` / `openFile` with the user password.
- Unsupported crypt filters throw `PdfEngineError` with `error.code === 'unsupported-filter'`.
- Passwords are never logged and are scrubbed from temporary request buffers and WASM linear memory after each call.

## Measured WASM Footprint

| Artifact | Crate | Brotli Size | Host Imports | Purpose |
| --- | --- | ---: | ---: | --- |
| `evb-pdf-reader.wasm` | `native/pdf-reader` | 1.25 MB | 2 (`evb_host_source_len`, `evb_host_source_read`) | Sparse xref/page parsing, bounded decryption, text extraction, annotations, structure tree, outline, metadata, labels, page slicing |
| `evb-pdf-tile.wasm` | `native/pdf-tile` | 1.57 MB | 0 | Pure-compute Hayro 0.10.0 + Vello CPU tiled RGBA rasterization with embedded Foxit Type 1 fallback fonts and Adobe CMaps |
| **Combined** | | **2.81 MB** | **2** | Complete headless PDF read + text + render stack |

## Feature, Admission Limit, and Browser Compatibility Matrix

### Runtime and Browser Support

| Transport Tier | Runtime Requirement | Browser Floor |
| --- | --- | --- |
| `data: Uint8Array` | WebAssembly `+simd128` | Universal modern Chromium, Firefox, Safari/WebKit, Node 22+ |
| `blob: Blob` (Worker `FileReaderSync`) | Dedicated Worker + `FileReaderSync` + `+simd128` | Universal modern Chromium, Firefox, Safari/WebKit (no JSPI needed) |
| `range: IPdfRangeSource` (sparse streaming) | WebAssembly JSPI (`WebAssembly.Suspending` + `WebAssembly.promising`) + `+simd128` | Chrome / Edge 137+, Firefox 153+, Safari / iOS 27+, Node 24+ (or opt-in `allowMaterializeFallback: true` bounded download on older browsers) |
| Node `openFile` | `node:fs` positional reads + `+simd128` | Node 22+ |

### Capabilities and Explicit Non-Goals

| Area | Status | Bounds / Notes |
| --- | --- | --- |
| Sparse range reading | Supported | Reads only trailer, xref, catalog, and requested page subgraphs |
| Encryption (ISO 32000-1/2 RC4 / AES-128 / AES-256) | Supported (bounded) | Bounded decryption up to **512 MiB** source size; empty-password owner-locked PDFs unlock automatically; user-password PDFs require `password` |
| Text extraction (`getTextContent`, `streamTextContent`) | Supported | RTL/Semitic BiDi, CJK predefined Adobe CMaps, Type 1/TrueType/CID metrics, ActualText; limits: **1 MiB** JSON output, **4 MiB** content stream per page, **200,000** glyphs per page |
| Outline (`getOutline`) | Supported | Bounded up to **5,000** items and **64** nesting levels |
| Metadata (`getMetadata`) | Supported | `/Info` fields (`title`, `author`, `subject`, `keywords`, `creator`, `producer`, `creationDate`, `modDate`), `pdfVersion`, `isEncrypted` |
| Page labels, named destinations, annotations, struct tree | Supported | Bounded Valibot validation at every WASM/Worker trust boundary |
| Tiled RGBA & Canvas 2D rendering | Supported | Single tile cap **16,777,216** pixels (4096x4096 max per call), automatic subtile partitioning for `render()` |
| Interactive AcroForm editing, XFA forms, PDF JavaScript actions | Not supported | Read-only engine; annotations are inspected as data and rendered statically |
| `crates.io` publication | Deferred | `evb-pdf-tile` currently tracks `zune-jpeg` 0.5.16-rc4 via git revision; `crates.io` publishing is deferred until `zune-jpeg` 0.5.16+ is released as a stable crate |

## Standalone Extraction Map

`@evb/pdf-engine` is organized into four self-contained components with zero dependencies on EVB Viewer's app shell, Electron, OPFS, or non-`valibot` npm packages:

1. `native/pdf-wasm-support`: Shared WASM request allocation ABI, bounded JSON deserialization, `NativeErrorCode` envelopes, and catalog/bookmark wire types.
2. `native/pdf-reader`: Read-only sparse PDF reader, bounded decryptor, text/outline/metadata/annotation/structure extractor, and page slicer (`evb-pdf-reader.wasm`).
3. `native/pdf-tile`: Zero-import Hayro 0.10.0 + Vello CPU tiled RGBA renderer (`evb-pdf-tile.wasm`).
4. `packages/pdf-engine`: TypeScript API, Valibot wire schemas, viewport geometry, sync/Worker/JSPI/Node hosts, and documentation.

## License and Attribution

- Licensed under the MIT License ([LICENSE](./LICENSE)).
- See [NOTICE](./NOTICE) and [THIRD_PARTY_NOTICES.md](./THIRD_PARTY_NOTICES.md) for third-party copyright notices, embedded font/CMap/ICC resource terms, and Apache-2.0 Section 4(b) modification notices.
