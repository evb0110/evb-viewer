import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { readFile } from 'node:fs/promises';
import { resolve } from 'node:path';
import { DOMMatrix, ImageData, Path2D, createCanvas, type Canvas } from '@napi-rs/canvas';
import { browserWasmPath } from '@app/platform/browser/browserWasmAssets';
import { createNativeWasmToolLoader } from '@app/platform/browser/nativeWasmTool';
import type { TRangePdfWorkerToMainMessage } from '@app/platform/browser-api/rangePdfProtocol';
import { engineError, readEngineEvent, type IEngineOptions, type IEngineResult } from '@contracts/engine';
import type { Job, Request as TEngineRequest } from '@contracts/engine.generated';
import { fillCheckedWasmCryptoRandom } from '@contracts/getCheckedWasmMemoryView';

const NativeWebAssembly = WebAssembly;

const engineRunnerRef = vi.hoisted(() => ({
    run: null as null | ((job: Job, inputs: readonly Blob[], options?: IEngineOptions) => Promise<IEngineResult<Job['kind'], Blob>>),
}));

vi.mock('@app/platform/browser-api/runBrowserEngine', () => ({
    runBrowserEngine: (job: Job, inputs: readonly Blob[], options?: IEngineOptions) => {
        if (!engineRunnerRef.run) {
            throw new Error('In-process evb-engine.wasm runner was not initialized');
        }
        return engineRunnerRef.run(job, inputs, options);
    },
}));

function toArrayBuffer(data: Uint8Array): ArrayBuffer {
    const copy = new ArrayBuffer(data.byteLength);
    new Uint8Array(copy).set(data);
    return copy;
}

function concatUint8Arrays(chunks: readonly Uint8Array[]): Uint8Array<ArrayBuffer> {
    const total = chunks.reduce((sum, chunk) => sum + chunk.byteLength, 0);
    const out = new Uint8Array(new ArrayBuffer(total));
    let offset = 0;
    for (const chunk of chunks) {
        out.set(chunk, offset);
        offset += chunk.byteLength;
    }
    return out;
}

class RangeBlob extends Blob {
    public readonly log: { slices: Array<{ start: number; end: number }>; wholeReads: number };
    private readonly length: number;
    private readonly readAt: (start: number, end: number) => Uint8Array;
    private readonly offset: number;

    public constructor(
        length: number,
        readAt: (start: number, end: number) => Uint8Array,
        log: { slices: Array<{ start: number; end: number }>; wholeReads: number } = { slices: [], wholeReads: 0 },
        offset = 0,
    ) {
        super([]);
        this.length = length;
        this.readAt = readAt;
        this.log = log;
        this.offset = offset;
    }

    public override get size() {
        return this.length;
    }

    public override slice(start = 0, end = this.length) {
        const from = Math.max(0, Math.min(this.length, start));
        const to = Math.max(from, Math.min(this.length, end));
        this.log.slices.push({ start: this.offset + from, end: this.offset + to });
        return new RangeBlob(to - from, this.readAt, this.log, this.offset + from);
    }

    public read(): ArrayBuffer {
        return toArrayBuffer(this.readAt(this.offset, this.offset + this.length));
    }

    public override arrayBuffer(): Promise<ArrayBuffer> {
        this.log.wholeReads += 1;
        return Promise.reject(new Error('JBIG2 consumer must read the PDF by range, never whole'));
    }
}

interface IDecodedPbm {
    readonly width: number;
    readonly height: number;
    readonly pixels: Uint8Array;
    readonly bitmap: Uint8Array;
}

function decodePbm(bytes: Uint8Array): IDecodedPbm {
    let offset = 0;
    const tokens: string[] = [];
    while (tokens.length < 3) {
        while (offset < bytes.length && /\s/u.test(String.fromCharCode(bytes[offset]!))) {
            offset += 1;
        }
        if (bytes[offset] === 0x23) {
            while (offset < bytes.length && bytes[offset] !== 0x0a) {
                offset += 1;
            }
            continue;
        }
        const start = offset;
        while (offset < bytes.length && !/\s/u.test(String.fromCharCode(bytes[offset]!))) {
            offset += 1;
        }
        tokens.push(new TextDecoder().decode(bytes.subarray(start, offset)));
    }
    while (offset < bytes.length && /\s/u.test(String.fromCharCode(bytes[offset]!))) {
        offset += 1;
    }
    const [magic, widthText, heightText] = tokens;
    if (magic !== 'P4') {
        throw new Error('Expected a binary PBM fixture');
    }
    const width = Number(widthText);
    const height = Number(heightText);
    const stride = Math.ceil(width / 8);
    const bitmap = bytes.subarray(offset, offset + stride * height);
    const pixels = new Uint8Array(width * height);
    for (let y = 0; y < height; y += 1) {
        for (let x = 0; x < width; x += 1) {
            pixels[y * width + x] = (bitmap[y * stride + (x >> 3)]! >> (7 - (x & 7))) & 1;
        }
    }
    return {
        height,
        pixels,
        width,
        bitmap,
    };
}

/**
 * Wraps raw PBM P4 bilevel rows (1 = black ink, 0 = white background) in an uncompressed
 * 1-bit WhiteIsZero 72-DPI TIFF so `evb-engine` `images-to-pdf` encodes the exact bitmap
 * with `BilevelStream::encode` (`/Filter /JBIG2Decode`) at 1 pixel = 1 PDF point.
 */
function wrapBilevelPbmAsTiff(width: number, height: number, bitmap: Uint8Array): Uint8Array<ArrayBuffer> {
    const entryCount = 12;
    const ifdOffset = 8;
    const xResOffset = ifdOffset + 2 + entryCount * 12 + 4;
    const yResOffset = xResOffset + 8;
    const dataOffset = yResOffset + 8;
    const buffer = new ArrayBuffer(dataOffset + bitmap.byteLength);
    const bytes = new Uint8Array(buffer);
    const view = new DataView(buffer);

    bytes[0] = 0x49;
    bytes[1] = 0x49;
    view.setUint16(2, 42, true);
    view.setUint32(4, ifdOffset, true);
    view.setUint16(ifdOffset, entryCount, true);

    let cursor = ifdOffset + 2;
    const writeEntry = (tag: number, type: number, count: number, value: number) => {
        view.setUint16(cursor, tag, true);
        view.setUint16(cursor + 2, type, true);
        view.setUint32(cursor + 4, count, true);
        if (type === 3 && count === 1) {
            view.setUint16(cursor + 8, value, true);
            view.setUint16(cursor + 10, 0, true);
        } else {
            view.setUint32(cursor + 8, value, true);
        }
        cursor += 12;
    };

    writeEntry(256, 4, 1, width); // ImageWidth
    writeEntry(257, 4, 1, height); // ImageLength
    writeEntry(258, 3, 1, 1); // BitsPerSample
    writeEntry(259, 3, 1, 1); // Compression: None
    writeEntry(262, 3, 1, 0); // PhotometricInterpretation: WhiteIsZero
    writeEntry(273, 4, 1, dataOffset); // StripOffsets
    writeEntry(277, 3, 1, 1); // SamplesPerPixel
    writeEntry(278, 4, 1, height); // RowsPerStrip
    writeEntry(279, 4, 1, bitmap.byteLength); // StripByteCounts
    writeEntry(282, 5, 1, xResOffset); // XResolution
    writeEntry(283, 5, 1, yResOffset); // YResolution
    writeEntry(296, 3, 1, 2); // ResolutionUnit: inches
    view.setUint32(cursor, 0, true); // Next IFD offset

    view.setUint32(xResOffset, 72, true);
    view.setUint32(xResOffset + 4, 1, true);
    view.setUint32(yResOffset, 72, true);
    view.setUint32(yResOffset + 4, 1, true);

    bytes.set(bitmap, dataOffset);
    return bytes;
}

/** Runs shipped `evb-engine.wasm` in-process using the exact `evb_host` range-read imports as `engine.worker.ts`. */
async function runInProcessEngineWasm(
    job: Job,
    inputs: readonly Blob[],
    options: IEngineOptions = {},
): Promise<IEngineResult<Job['kind'], Blob>> {
    const reader = new FileReaderSync();
    const decoder = new TextDecoder();
    const handles = new Map<string, number>();
    const files = new Map<number, Uint8Array[]>();
    let nextHandle = inputs.length;

    const getVirtualFile = (index: number): Uint8Array<ArrayBuffer> | undefined => {
        const chunks = files.get(index);
        if (!chunks) {
            return undefined;
        }
        if (chunks.length !== 1) {
            const merged = concatUint8Arrays(chunks);
            files.set(index, [merged]);
            return merged;
        }
        const single = chunks[0]!;
        return single.buffer instanceof ArrayBuffer
            ? new Uint8Array(single.buffer, single.byteOffset, single.byteLength)
            : concatUint8Arrays([single]);
    };

    const imports = (memory: () => WebAssembly.Memory): WebAssembly.Imports => {
        const view = (ptr: number, len: number) => new Uint8Array(memory().buffer, ptr >>> 0, len >>> 0);
        const name = (ptr: number, len: number) => decoder.decode(view(ptr, len).slice());
        return {
            env: { evb_now_ms: () => performance.now() },
            evb_host: {
                evb_host_random_fill: (ptr: number, len: number) => fillCheckedWasmCryptoRandom(memory, ptr, len),
                evb_host_source_len(index: number) {
                    const virtual = getVirtualFile(index);
                    if (virtual) {
                        return virtual.byteLength;
                    }
                    return inputs[index]?.size ?? -1;
                },
                evb_host_source_read(index: number, offset: number, ptr: number, len: number) {
                    const virtual = getVirtualFile(index);
                    if (virtual) {
                        if (offset + len > virtual.byteLength) {
                            return -1;
                        }
                        view(ptr, len).set(virtual.subarray(offset, offset + len));
                        return 0;
                    }
                    const file = inputs[index];
                    if (!file || offset + len > file.size) {
                        return -1;
                    }
                    const target = view(ptr, len);
                    for (let at = 0; at < target.length; at += 1024 * 1024) {
                        const part = file.slice(offset + at, offset + Math.min(target.length, at + 1024 * 1024));
                        target.set(new Uint8Array(reader.readAsArrayBuffer(part)), at);
                    }
                    return 0;
                },
                evb_host_open(ptr: number, len: number, create: number) {
                    const path = name(ptr, len);
                    if (!create) {
                        return handles.get(path) ?? -1;
                    }
                    const index = handles.get(path) ?? nextHandle++;
                    handles.set(path, index);
                    if (create === 2 && inputs[0]) {
                        const base = inputs[0];
                        const chunks: Uint8Array[] = [];
                        for (let offset = 0; offset < base.size; offset += 1024 * 1024) {
                            chunks.push(new Uint8Array(reader.readAsArrayBuffer(base.slice(offset, offset + 1024 * 1024))));
                        }
                        files.set(index, chunks);
                    } else {
                        files.set(index, []);
                    }
                    return index;
                },
                evb_host_write(index: number, ptr: number, len: number) {
                    const file = files.get(index);
                    if (!file) {
                        return -1;
                    }
                    file.push(view(ptr, len).slice());
                    return 0;
                },
                evb_host_move(ptr: number, len: number, to: number, toLen: number) {
                    const from = name(ptr, len);
                    const index = handles.get(from);
                    handles.delete(from);
                    if (toLen === 0) {
                        if (index !== undefined) {
                            files.delete(index);
                        }
                        return 0;
                    }
                    if (index === undefined) {
                        return -1;
                    }
                    const dest = name(to, toLen);
                    const previous = handles.get(dest);
                    if (previous !== undefined) {
                        files.delete(previous);
                    }
                    handles.set(dest, index);
                    return 0;
                },
                evb_host_progress(completed: number, total: number) {
                    options.onProgress?.(completed, total);
                },
            },
        };
    };

    const loader = createNativeWasmToolLoader({
        prefix: 'evb_engine',
        runExport: 'run',
        label: 'document engine',
        path: browserWasmPath('evb-engine.wasm'),
        maxRequestBytes: 64 * 1024 * 1024,
        maxOutputBytes: 128 * 1024 * 1024,
        imports,
    });
    const request: TEngineRequest = { inputs: inputs.map((_, index) => String(index)), scratch: options.scratch ?? '', job, cores: 1 };
    try {
        const tool = await loader.load();
        const response = loader.callLoaded(tool, new TextEncoder().encode(JSON.stringify(request)), { rethrowNonTrapErrors: true });
        if (response.status === 'failed') {
            throw engineError({ type: 'error', code: response.error.code, message: response.error.message });
        }
        const event = readEngineEvent(decoder.decode(response.output));
        if (event.type === 'error') {
            throw engineError(event);
        }
        if (event.type !== 'result') {
            throw new Error(`Unexpected engine event: ${event.type}`);
        }
        const outputPath = event.result.output;
        let output: Blob | null = null;
        if (outputPath !== null) {
            const outputBytes = getVirtualFile(handles.get(outputPath) ?? -1);
            if (!outputBytes) {
                throw new Error('The engine did not finish its output file');
            }
            output = new Blob([outputBytes]);
        }
        return { output, report: event.result.report };
    } finally {
        loader.discard();
    }
}

type TRangeWorkerController = ReturnType<typeof import('@app/platform/browser-api/rangePdf.worker').createRangePdfWorkerController>;

class InMemoryRangePdfWorker extends EventTarget {
    public terminated = false;
    private controllerInstance: TRangeWorkerController | null = null;
    private readonly controllerPromise: Promise<TRangeWorkerController>;

    public constructor(
        createController: (
            postReply: (message: TRangePdfWorkerToMainMessage, transfer?: Transferable[]) => void,
        ) => Promise<TRangeWorkerController>,
    ) {
        super();
        this.controllerPromise = createController((message) => {
            if (this.terminated) {
                return;
            }
            queueMicrotask(() => {
                if (!this.terminated) {
                    this.dispatchEvent(new MessageEvent('message', { data: message }));
                }
            });
        }).then((controller) => {
            this.controllerInstance = controller;
            if (this.terminated) {
                controller.dispose();
            }
            return controller;
        });
    }

    public postMessage(message: unknown) {
        if (this.terminated) {
            return;
        }
        queueMicrotask(() => {
            if (this.terminated) {
                return;
            }
            void this.controllerPromise.then((controller) => {
                if (!this.terminated) {
                    return controller.handleMessage(message);
                }
                return undefined;
            });
        });
    }

    public terminate() {
        this.terminated = true;
        this.controllerInstance?.dispose();
    }
}

function assertRenderedMatchesPbm(canvas: Canvas, source: IDecodedPbm) {
    const context = canvas.getContext('2d');
    const rendered = context.getImageData(0, 0, canvas.width, canvas.height).data;
    let sourceInk = 0;
    let renderedInk = 0;
    let mismatches = 0;
    for (let pixel = 0; pixel < source.pixels.length; pixel += 1) {
        const sourceIsInk = source.pixels[pixel] === 1;
        const renderedIsInk = rendered[pixel * 4]! < 128;
        if (sourceIsInk) {
            sourceInk += 1;
        }
        if (renderedIsInk) {
            renderedInk += 1;
        }
        if (sourceIsInk !== renderedIsInk) {
            mismatches += 1;
        }
    }
    expect(canvas.width).toBe(source.width);
    expect(canvas.height).toBe(source.height);
    expect(renderedInk).toBeGreaterThan(0);
    expect(renderedInk / sourceInk).toBeCloseTo(1, 3);
    expect(mismatches).toBe(0);
}

describe('Rust PDF JBIG2 consumer compatibility', () => {
    beforeEach(() => {
        vi.resetModules();
        engineRunnerRef.run = runInProcessEngineWasm;
        vi.stubGlobal('location', { href: 'https://viewer.test/', origin: 'https://viewer.test' });
        vi.stubGlobal('WebAssembly', NativeWebAssembly);
        Object.assign(globalThis, {
            DOMMatrix,
            ImageData,
            Path2D,
        });
    });

    afterEach(() => {
        engineRunnerRef.run = null;
        vi.unstubAllGlobals();
    });

    it('renders the evb-engine JBIG2 PDF with source polarity, exact pixels, and no whole-file read', async () => {
        const fixtureBytes = new Uint8Array(
            await readFile(resolve(process.cwd(), 'native/jbig2-codec/tests/fixtures/scan-page-000-body.pbm')),
        );
        const [engineWasm, readerWasm, tileWasm] = await Promise.all([
            readFile(resolve(process.cwd(), 'public/wasm/evb-engine.wasm')),
            readFile(resolve(process.cwd(), 'public/wasm/evb-pdf-reader.wasm')),
            readFile(resolve(process.cwd(), 'public/wasm/evb-pdf-tile.wasm')),
        ]);
        const enginePath = browserWasmPath('evb-engine.wasm');
        const readerPath = browserWasmPath('evb-pdf-reader.wasm');
        const tilePath = browserWasmPath('evb-pdf-tile.wasm');
        const fetchedUrls: string[] = [];

        vi.stubGlobal(
            'fetch',
            vi.fn(async (input: string | URL | Request) => {
                const url = typeof input === 'string' ? input : input instanceof URL ? input.href : input.url;
                fetchedUrls.push(url);
                if (url.endsWith(enginePath)) {
                    return new Response(toArrayBuffer(engineWasm), { status: 200, headers: { 'content-type': 'application/wasm' } });
                }
                if (url.endsWith(readerPath)) {
                    return new Response(toArrayBuffer(readerWasm), { status: 200, headers: { 'content-type': 'application/wasm' } });
                }
                if (url.endsWith(tilePath)) {
                    return new Response(toArrayBuffer(tileWasm), { status: 200, headers: { 'content-type': 'application/wasm' } });
                }
                return new Response('Not found', { status: 404 });
            }),
        );
        vi.stubGlobal(
            'FileReaderSync',
            class {
                public readAsArrayBuffer(blob: Blob) {
                    if (!(blob instanceof RangeBlob)) {
                        throw new TypeError('Expected a RangeBlob slice');
                    }
                    return blob.read();
                }
            },
        );

        const source = decodePbm(fixtureBytes);
        const tiffBytes = wrapBilevelPbmAsTiff(source.width, source.height, source.bitmap);
        const tiffBlob = new RangeBlob(tiffBytes.byteLength, (start, end) => tiffBytes.slice(start, end));
        const combined = await runInProcessEngineWasm({ kind: 'images-to-pdf', options: { names: ['scan-page-000-body.tif'] } }, [
            tiffBlob,
        ]);
        expect(combined.output).not.toBeNull();
        const pdfBytes = new Uint8Array(await combined.output!.arrayBuffer());
        expect(new TextDecoder('latin1').decode(pdfBytes)).toContain('/JBIG2Decode');

        // 1. Browser document loader (`evb-engine.wasm` range reads + D9 `evb-pdf-tile.wasm` worker renderer).
        const { createBrowserPdfTileWorkerController } = await import('@app/platform/browser-api/browserPdfTile.worker');
        vi.stubGlobal('window', new EventTarget());
        vi.stubGlobal(
            'Worker',
            class MockTileWorker extends EventTarget {
                private readonly controller = createBrowserPdfTileWorkerController((reply) => {
                    queueMicrotask(() => {
                        this.dispatchEvent(new MessageEvent('message', { data: reply }));
                    });
                });

                public postMessage(data: unknown) {
                    void this.controller.handleMessage(data);
                }

                public terminate() {
                    this.controller.dispose();
                }
            },
        );
        const pdfBlob = new RangeBlob(pdfBytes.byteLength, (start, end) => pdfBytes.slice(start, end));
        const { loadBrowserPdfDocument } = await import('@app/platform/browser-api/loadBrowserPdfDocument');
        const document = await loadBrowserPdfDocument(pdfBlob);
        try {
            const page = await document.getPage(1);
            const viewport = page.getViewport({ scale: 1 });
            const canvas = createCanvas(Math.ceil(viewport.width), Math.ceil(viewport.height));
            const context = canvas.getContext('2d');
            await page.render({
                canvas: canvas as unknown as HTMLCanvasElement,
                canvasContext: context as unknown as CanvasRenderingContext2D,
                viewport,
            }).promise;
            assertRenderedMatchesPbm(canvas, source);
            expect(pdfBlob.log.slices.length).toBeGreaterThan(0);
            expect(pdfBlob.log.wholeReads).toBe(0);
        } finally {
            await document.loadingTask.destroy();
        }

        // 2. Pure D9 `evb-pdf-rs` range viewer (`evb-pdf-reader.wasm` + `evb-pdf-tile.wasm`).
        const { createRangePdfWorkerController } = await import('@app/platform/browser-api/rangePdf.worker');
        const { openRangePdfDocument } = await import('@app/platform/browser-api/openRangePdfDocument');
        vi.stubGlobal(
            'Worker',
            class MockWorker extends InMemoryRangePdfWorker {
                public constructor() {
                    super(async (postReply) => createRangePdfWorkerController(postReply));
                }
            },
        );
        const maxRangeBytes = Math.max(512, Math.min(4096, Math.floor(pdfBytes.byteLength / 2)));
        const rangeCalls: Array<{ offset: number; length: number }> = [];
        const rangeDocument = await openRangePdfDocument({
            length: pdfBytes.byteLength,
            maxRangeBytes,
            signal: new AbortController().signal,
            async readRange(offset, length, signal) {
                signal.throwIfAborted();
                rangeCalls.push({ offset, length });
                return pdfBytes.slice(offset, offset + length);
            },
        });
        try {
            const page = await rangeDocument.getPage(1);
            const viewport = page.getViewport({ scale: 1 });
            const canvas = createCanvas(Math.ceil(viewport.width), Math.ceil(viewport.height));
            const context = canvas.getContext('2d');
            await page.render({
                canvas: canvas as unknown as HTMLCanvasElement,
                canvasContext: context as unknown as CanvasRenderingContext2D,
                viewport,
            }).promise;
            assertRenderedMatchesPbm(canvas, source);
            expect(rangeCalls.length).toBeGreaterThan(0);
            for (const call of rangeCalls) {
                expect(call.length).toBeGreaterThan(0);
                expect(call.length).toBeLessThanOrEqual(maxRangeBytes);
                expect(call.length).toBeLessThan(pdfBytes.byteLength);
            }
        } finally {
            await rangeDocument.loadingTask.destroy();
        }
        expect(fetchedUrls.some((url) => url.endsWith(readerPath))).toBe(true);
        expect(fetchedUrls.some((url) => url.endsWith(tilePath))).toBe(true);
    });
});
