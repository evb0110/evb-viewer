import { readFile } from 'node:fs/promises';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import {
    BYTES_HEADER,
    FILE_REQUEST_HEADER,
    OPERATION_CODES,
    REQUEST_MAGIC,
    REQUEST_VERSION_FILES,
    RESPONSE_WRITTEN,
    RESPONSE_VIEWER_SLICE,
    U32_BYTES,
    WRITTEN_HEADER,
} from '@contracts/browserPageOpsWasm.generated';
import { PDF_PAGE_IMAGE_MAX_PIXELS, PDF_VIEWER_SLICE_MAX_BYTES, type TPdfPageTileRequest } from '@contracts/pdfPageImage';
import { stubFileReaderSync } from '@tests/helpers/browserStoreFakes';

const NativeWebAssembly = WebAssembly;
const TILE_WASM_PATH = '/wasm/by-content/0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef/evb-pdf-tile.wasm';

interface IHostImports {
    evb_host: {
        evb_host_source_len(source: number): number;
        evb_host_source_read(source: number, at: number, ptr: number, len: number): number;
        evb_host_source_copy(source: number, from: number, length: number, at: number): number;
        evb_host_sink_write(at: number, ptr: number, len: number): number;
        evb_host_sink_read(at: number, ptr: number, len: number): number;
    };
}

interface IRangeLog {
    slices: Array<{ start: number; end: number }>;
    wholeReads: number;
}

class RangeTrackingBlob extends Blob {
    private readonly sourceBytes: Uint8Array;
    public readonly log: IRangeLog;
    private readonly offset: number;
    private readonly length: number;

    public constructor(
        sourceBytes: Uint8Array,
        log: IRangeLog = { slices: [], wholeReads: 0 },
        offset = 0,
        length = sourceBytes.byteLength,
    ) {
        super([]);
        this.sourceBytes = sourceBytes;
        this.log = log;
        this.offset = offset;
        this.length = length;
    }

    public override get size() {
        return this.length;
    }

    public override slice(start = 0, end = this.length) {
        const from = Math.max(0, Math.min(this.length, start));
        const to = Math.max(from, Math.min(this.length, end));
        this.log.slices.push({ start: this.offset + from, end: this.offset + to });
        return new RangeTrackingBlob(this.sourceBytes, this.log, this.offset + from, to - from);
    }

    public read() {
        return this.sourceBytes.slice(this.offset, this.offset + this.length);
    }

    public override arrayBuffer(): Promise<ArrayBuffer> {
        this.log.wholeReads += 1;
        return Promise.reject(new Error('decodePageImage tile path must not read its source Blob whole'));
    }
}

function encodeSliceFrame(payload: Uint8Array, kind = RESPONSE_VIEWER_SLICE, declaredLength = payload.byteLength) {
    const frame = new Uint8Array(BYTES_HEADER.bytes + payload.byteLength);
    const view = new DataView(frame.buffer);
    view.setUint32(BYTES_HEADER.kind, kind, true);
    view.setUint32(BYTES_HEADER.dataLength, declaredLength, true);
    frame.set(payload, BYTES_HEADER.bytes);
    return frame;
}

function encodeWrittenFrame(options: { pageCount: number; length: number; reportText: string }) {
    const tail = new TextEncoder().encode(options.reportText);
    const frame = new Uint8Array(WRITTEN_HEADER.bytes + tail.byteLength);
    const view = new DataView(frame.buffer);
    view.setUint32(WRITTEN_HEADER.kind, RESPONSE_WRITTEN, true);
    view.setUint32(WRITTEN_HEADER.pageCount, options.pageCount, true);
    view.setFloat64(WRITTEN_HEADER.length, options.length, true);
    frame.set(tail, WRITTEN_HEADER.bytes);
    return frame;
}

interface IFakeWasmResponder {
    (context: {
        request: Uint8Array;
        host: IHostImports['evb_host'];
        memory: WebAssembly.Memory;
    }): { status: 'ok'; output: Uint8Array } | { status: 'error'; code: number; envelope: { code: string; message: string } };
}

interface IFakeWasmHarnessOptions {
    initialPages?: number;
    tileFetch?: (url: string) => Promise<Response>;
}

const SAMPLE_TILE_REQUEST: TPdfPageTileRequest = {
    pageNumber: 3,
    width: 2,
    height: 2,
    matrix: [1, 0, 0, -1, 0, 2],
    opaque: true,
    intent: 'display',
    box: 'view',
    hiddenAnnotationIds: ['annot-1'],
    annotationId: 'annot-2',
};

function installFakeWasmEnvironment(responder: IFakeWasmResponder, options: IFakeWasmHarnessOptions = {}) {
    const fetchedUrls: string[] = [];
    const tileModule = { __brand: 'tile-module' } as unknown as WebAssembly.Module;
    const pageOpsModule = { __brand: 'page-ops-module' } as unknown as WebAssembly.Module;
    const tileWasmBytes = new Uint8Array([0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00, 0x01]);
    const pageOpsWasmBytes = new Uint8Array([0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00]);
    const compiledUrls: string[] = [];

    vi.stubGlobal('location', { href: 'https://viewer.test/workspace' });
    vi.stubGlobal(
        'fetch',
        vi.fn(async (input: string | URL | Request) => {
            const url = typeof input === 'string' ? input : input instanceof URL ? input.toString() : input.url;
            fetchedUrls.push(url);
            if (url.includes('evb-pdf-tile.wasm')) {
                if (options.tileFetch) {
                    return options.tileFetch(url);
                }
                return new Response(tileWasmBytes);
            }
            return new Response(pageOpsWasmBytes);
        }),
    );

    const compileMock = vi.fn(async (bytes: BufferSource) => {
        const len = bytes instanceof ArrayBuffer ? bytes.byteLength : bytes.byteLength;
        const isTile = len === tileWasmBytes.byteLength;
        compiledUrls.push(isTile ? 'evb-pdf-tile.wasm' : 'evb-pdf-page-ops.wasm');
        return isTile ? tileModule : pageOpsModule;
    });

    const instantiateMock = vi.fn(async (_module: unknown, imports?: WebAssembly.Imports) => {
        const memory = new NativeWebAssembly.Memory({ initial: options.initialPages ?? 4 });
        const host = (imports as unknown as IHostImports).evb_host;
        const requestPtr = 1024;
        const errorPtr = 16384;
        const outputPtr = 65536;
        let outputLen = 0;
        let errorLen = 0;
        return {
            exports: {
                memory,
                evb_wasm_request_allocation_abi_version: () => 1,
                evb_pdf_page_ops_alloc: (_byteLength: number) => requestPtr,
                evb_pdf_page_ops_free: (_ptr: number, _byteLength: number) => undefined,
                evb_pdf_page_ops_run: (ptr: number, len: number) => {
                    outputLen = 0;
                    errorLen = 0;
                    const request = new Uint8Array(memory.buffer, ptr, len).slice();
                    const reply = responder({ request, host, memory });
                    if (reply.status === 'ok') {
                        new Uint8Array(memory.buffer, outputPtr, reply.output.byteLength).set(reply.output);
                        outputLen = reply.output.byteLength;
                        return 0;
                    }
                    const encoded = new TextEncoder().encode(JSON.stringify(reply.envelope));
                    new Uint8Array(memory.buffer, errorPtr, encoded.byteLength).set(encoded);
                    errorLen = encoded.byteLength;
                    return reply.code;
                },
                evb_pdf_page_ops_output_ptr: () => outputPtr,
                evb_pdf_page_ops_output_len: () => outputLen,
                evb_pdf_page_ops_error_ptr: () => errorPtr,
                evb_pdf_page_ops_error_len: () => errorLen,
            },
        };
    });

    vi.stubGlobal('WebAssembly', {
        Memory: NativeWebAssembly.Memory,
        RuntimeError: NativeWebAssembly.RuntimeError,
        compile: compileMock,
        instantiate: instantiateMock,
    });

    return { fetchedUrls, compiledUrls, tileModule, compileMock };
}

function mockTileAssetPath() {
    vi.doMock('@app/platform/browser/browserWasmAssets', async (importOriginal) => {
        const actual = await importOriginal<typeof import('@app/platform/browser/browserWasmAssets')>();
        return {
            ...actual,
            browserWasmPath: (name: string) =>
                name === 'evb-pdf-tile.wasm'
                    ? TILE_WASM_PATH
                    : actual.browserWasmPath(name as Parameters<typeof actual.browserWasmPath>[0]),
        };
    });
}

describe('browserPageOps decodePageImage tile branch', () => {
    beforeEach(() => {
        vi.resetModules();
        vi.unstubAllGlobals();
        stubFileReaderSync();
        mockTileAssetPath();
    });

    afterEach(() => {
        vi.doUnmock('@app/platform/browser/browserWasmAssets');
        vi.doUnmock('@wasm-runtime/pdfPageTile');
        vi.unstubAllGlobals();
    });

    it('uses one range read pass for a multi-region print and releases it before a later render', async () => {
        const source = new RangeTrackingBlob(await readFile('tests/fixtures/optimize-typeset-photo.pdf'));
        const pageOps = await readFile('public/wasm/evb-pdf-page-ops.wasm');
        const tile = await readFile('public/wasm/evb-pdf-tile.wasm');
        vi.stubGlobal('location', { href: 'https://viewer.test/workspace' });
        vi.stubGlobal(
            'fetch',
            async (url: string) => new Response(new Uint8Array(String(url).includes('evb-pdf-tile.wasm') ? tile : pageOps)),
        );
        vi.stubGlobal(
            'FileReaderSync',
            class {
                public readAsArrayBuffer(part: RangeTrackingBlob) {
                    const bytes = part.read();
                    return bytes.buffer.slice(bytes.byteOffset, bytes.byteOffset + bytes.byteLength);
                }
            },
        );
        const { tryRunBrowserPageOpsWithWasm, releaseTileRender } = await import('@app/platform/browser-api/tryRunBrowserPageOpsWithWasm');
        const read = async (y: number, id?: number) => {
            const request: TPdfPageTileRequest = {
                pageNumber: 1,
                width: 612,
                height: 264,
                matrix: [1, 0, 0, -1, 0, 792 - y],
                opaque: true,
                intent: 'print',
            };
            const result = await tryRunBrowserPageOpsWithWasm('decodePageImage', { source, request }, undefined, undefined, id);
            if ('status' in result || !result.pixels) {
                throw new Error('Failed to paint public print fixture');
            }
            return Buffer.from(result.pixels);
        };
        const rows = [0, 264, 528];
        const expected = [];
        for (const y of rows) {
            expected.push(await read(y));
        }
        const separateReads = source.log.slices.length;
        source.log.slices.length = 0;
        for (const [index, y] of rows.entries()) {
            expect((await read(y, 42)).equals(expected[index]!)).toBe(true);
        }
        expect(source.log.slices.length * rows.length).toBe(separateReads);
        expect(source.log.wholeReads).toBe(0);
        releaseTileRender(42);
        await read(0, 43);
        releaseTileRender(42);
        await read(264, 43);
        expect(source.log.slices.length * rows.length).toBe(2 * separateReads);
        releaseTileRender(43);
    });

    it('reuses expensive drawing geometry across independent zooms only for identical source, page and slice options', async () => {
        const source = new RangeTrackingBlob(new TextEncoder().encode('%PDF-1.7'));
        let slices = 0;
        installFakeWasmEnvironment(({ request }) => {
            if (
                new DataView(request.buffer, request.byteOffset).getUint32(FILE_REQUEST_HEADER.operation, true) ===
                OPERATION_CODES.readViewerSlice
            ) {
                slices++;
            }
            return { status: 'ok', output: encodeSliceFrame(new Uint8Array([slices])) };
        });
        let preparedMiB = 80;
        let paintedMiB = 200;
        const close = vi.fn();
        vi.doMock('@wasm-runtime/pdfPageTile', async (importOriginal) => ({
            ...(await importOriginal<typeof import('@wasm-runtime/pdfPageTile')>()),
            renderPdfPageTile: (_module: WebAssembly.Module, slice: Uint8Array) => new Uint8Array(16).fill(slice[0]!),
            openPdfPageTileSession: (_module: WebAssembly.Module, slice: Uint8Array) => {
                let memoryMiB = preparedMiB;
                return {
                    get memory() {
                        return { buffer: { byteLength: memoryMiB * 1024 * 1024 } };
                    },
                    render() {
                        memoryMiB = paintedMiB;
                        return new Uint8Array(16).fill(slice[0]!);
                    },
                    close,
                };
            },
        }));
        const { tryRunBrowserPageOpsWithWasm, releaseTileRender } = await import('@app/platform/browser-api/tryRunBrowserPageOpsWithWasm');
        const paint = async (sourceId: number, patch: Partial<TPdfPageTileRequest> = {}) => {
            const request = { ...SAMPLE_TILE_REQUEST, ...patch };
            const result = await tryRunBrowserPageOpsWithWasm(
                'decodePageImage',
                { source, request },
                undefined,
                undefined,
                undefined,
                sourceId,
            );
            if ('status' in result || !result.pixels) {
                throw new Error('Failed to paint drawing');
            }
            return result.pixels[0];
        };
        expect(await paint(41)).toBe(1);
        expect(await paint(41, { matrix: [2, 0, 0, -2, -1, 3] })).toBe(1);
        expect(await paint(42)).toBe(2);
        expect(await paint(42, { pageNumber: 4 })).toBe(3);
        expect(await paint(42, { pageNumber: 4, hiddenAnnotationIds: ['annot-2'] })).toBe(4);
        releaseTileRender();
        expect(close).toHaveBeenCalledTimes(4);

        // A large raster scratch allocation alone does not justify keeping the page.
        preparedMiB = 4;
        expect(await paint(41)).toBe(5);
        expect(await paint(41)).toBe(6);
        preparedMiB = 80;
        expect(await paint(41)).toBe(7);
        paintedMiB = 513;
        expect(await paint(41)).toBe(7);
        expect(await paint(41)).toBe(8);
        paintedMiB = 200;
        expect(await paint(41, { intent: 'print' })).toBe(9);
        expect(await paint(41, { intent: 'print' })).toBe(10);
    });

    it('never keeps a prepared page after release during load or after a render error', async () => {
        const source = new RangeTrackingBlob(new TextEncoder().encode('%PDF-1.7'));
        const frame = encodeSliceFrame(new Uint8Array([1, 2, 3]));
        const requested = Promise.withResolvers<void>();
        const module = Promise.withResolvers<Response>();
        let slices = 0;
        installFakeWasmEnvironment(
            () => {
                slices++;
                return { status: 'ok', output: frame };
            },
            {
                tileFetch: () => {
                    requested.resolve();
                    return module.promise;
                },
            },
        );
        const pixels = new Uint8Array(16);
        const close = vi.fn();
        const render = vi.fn(() => pixels.slice());
        vi.doMock('@wasm-runtime/pdfPageTile', async (importOriginal) => ({
            ...(await importOriginal<typeof import('@wasm-runtime/pdfPageTile')>()),
            renderPdfPageTile: render,
            openPdfPageTileSession: () => ({ render, close }),
        }));
        const { tryRunBrowserPageOpsWithWasm, releaseTileRender } = await import('@app/platform/browser-api/tryRunBrowserPageOpsWithWasm');
        const read = () =>
            tryRunBrowserPageOpsWithWasm('decodePageImage', { source, request: SAMPLE_TILE_REQUEST }, undefined, undefined, 12);
        const first = read();
        await requested.promise;
        releaseTileRender(12);
        module.resolve(new Response(new Uint8Array([0, 97, 115, 109, 1, 0, 0, 0, 1])));
        await expect(first).resolves.toEqual({ pixels });
        await expect(read()).resolves.toEqual({ pixels });
        expect(slices).toBe(2);
        render.mockImplementationOnce(() => {
            throw new NativeWebAssembly.RuntimeError('trap');
        });
        await expect(read()).resolves.toMatchObject({ status: 'failed', error: { code: 'too-large' } });
        expect(close).toHaveBeenCalledOnce();
        await expect(read()).resolves.toEqual({ pixels });
        expect(slices).toBe(3);
        releaseTileRender(12);
    });

    it('frames op55 with positional range Blob reads and no sink, lazily loads evb-pdf-tile.wasm once, and returns straight RGBA8 pixels', async () => {
        const pdfBytes = new TextEncoder().encode('%PDF-1.7\n%tile-source\n%%EOF\n');
        const source = new RangeTrackingBlob(pdfBytes);
        const sliceBytes = new TextEncoder().encode('%PDF-1.7\n%single-page-slice\n%%EOF\n');
        const expectedPixels = new Uint8Array([255, 0, 0, 255, 0, 255, 0, 255, 0, 0, 255, 255, 255, 255, 255, 128]);

        const seenFrames: Array<{
            magic: string;
            version: number;
            operation: number;
            sourceCount: number;
            afterPage: number;
            pages: number[];
            tail: string;
            readPrefix: string;
        }> = [];

        const harness = installFakeWasmEnvironment(({ request, host, memory }) => {
            const view = new DataView(request.buffer, request.byteOffset, request.byteLength);
            const pageCount = view.getUint32(FILE_REQUEST_HEADER.pageCount, true);
            const pages: number[] = [];
            for (let i = 0; i < pageCount; i++) {
                pages.push(view.getUint32(FILE_REQUEST_HEADER.bytes + i * U32_BYTES, true));
            }
            const tailOffset = FILE_REQUEST_HEADER.bytes + pageCount * U32_BYTES;
            const tail = new TextDecoder().decode(request.subarray(tailOffset));

            expect(host.evb_host_source_len(0)).toBe(pdfBytes.byteLength);
            const scratchPtr = 32768;
            expect(host.evb_host_source_read(0, 0, scratchPtr, 8)).toBe(0);
            const readPrefix = new TextDecoder().decode(new Uint8Array(memory.buffer, scratchPtr, 8));

            seenFrames.push({
                magic: new TextDecoder().decode(request.subarray(0, 4)),
                version: view.getUint32(FILE_REQUEST_HEADER.version, true),
                operation: view.getUint32(FILE_REQUEST_HEADER.operation, true),
                sourceCount: view.getUint32(FILE_REQUEST_HEADER.sourceCount, true),
                afterPage: view.getUint32(FILE_REQUEST_HEADER.afterPage, true),
                pages,
                tail,
                readPrefix,
            });
            return { status: 'ok', output: encodeSliceFrame(sliceBytes) };
        });

        const renderSpy = vi.fn((_module: WebAssembly.Module, _slice: Uint8Array, _request: TPdfPageTileRequest) => expectedPixels.slice());
        vi.doMock('@wasm-runtime/pdfPageTile', async (importOriginal) => {
            const actual = await importOriginal<typeof import('@wasm-runtime/pdfPageTile')>();
            return {
                ...actual,
                renderPdfPageTile: renderSpy,
            };
        });

        const { tryRunBrowserPageOpsWithWasm } = await import('@app/platform/browser-api/tryRunBrowserPageOpsWithWasm');

        const first = await tryRunBrowserPageOpsWithWasm('decodePageImage', { source, request: SAMPLE_TILE_REQUEST });
        const second = await tryRunBrowserPageOpsWithWasm('decodePageImage', { source, request: SAMPLE_TILE_REQUEST });

        expect(first).toEqual({ pixels: expectedPixels });
        expect(second).toEqual({ pixels: expectedPixels });
        expect(seenFrames).toHaveLength(2);
        expect(seenFrames[0]).toEqual({
            magic: REQUEST_MAGIC,
            version: REQUEST_VERSION_FILES,
            operation: OPERATION_CODES.readViewerSlice,
            sourceCount: 1,
            afterPage: 0,
            pages: [3],
            tail: JSON.stringify({
                intent: 'display',
                box: 'view',
                hiddenAnnotationIds: ['annot-1'],
                annotationId: 'annot-2',
            }),
            readPrefix: '%PDF-1.7',
        });
        expect(source.log.wholeReads).toBe(0);
        expect(source.log.slices.length).toBeGreaterThan(0);

        const tileFetches = harness.fetchedUrls.filter((url) => url.includes('evb-pdf-tile.wasm'));
        expect(tileFetches).toEqual([`https://viewer.test${TILE_WASM_PATH}`]);
        expect(renderSpy).toHaveBeenCalledTimes(2);
        expect(renderSpy.mock.calls[0]![0]).toBe(harness.tileModule);
        expect(new Uint8Array(renderSpy.mock.calls[0]![1])).toEqual(sliceBytes);
        expect(renderSpy.mock.calls[0]![2]).toEqual(SAMPLE_TILE_REQUEST);
    });

    it('rejects host sink writes and reads during op55 readViewerSlice', async () => {
        const source = new RangeTrackingBlob(new TextEncoder().encode('%PDF-1.7\n%%EOF\n'));
        let sinkWriteResult = 0;
        let sinkReadResult = 0;
        installFakeWasmEnvironment(({ host }) => {
            sinkWriteResult = host.evb_host_sink_write(0, 32768, 4);
            sinkReadResult = host.evb_host_sink_read(0, 32768, 4);
            return { status: 'ok', output: encodeSliceFrame(new Uint8Array([1, 2, 3])) };
        });

        const { tryRunBrowserPageOpsWithWasm } = await import('@app/platform/browser-api/tryRunBrowserPageOpsWithWasm');
        await expect(tryRunBrowserPageOpsWithWasm('decodePageImage', { source, request: SAMPLE_TILE_REQUEST })).rejects.toThrow(
            'A read writes nothing',
        );
        expect(sinkWriteResult).toBe(-1);
        expect(sinkReadResult).toBe(-1);
    });

    it('preserves op53 image resource decode without fetching or compiling evb-pdf-tile.wasm', async () => {
        const pdfBytes = new TextEncoder().encode('%PDF-1.7\n%image-source\n%%EOF\n');
        const source = new RangeTrackingBlob(pdfBytes);
        const rgba = new Uint8Array([1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16]);
        let seenOp = -1;

        const harness = installFakeWasmEnvironment(({ request, host, memory }) => {
            const view = new DataView(request.buffer, request.byteOffset, request.byteLength);
            seenOp = view.getUint32(FILE_REQUEST_HEADER.operation, true);
            const scratchPtr = 32768;
            new Uint8Array(memory.buffer, scratchPtr, rgba.byteLength).set(rgba);
            expect(host.evb_host_sink_write(0, scratchPtr, rgba.byteLength)).toBe(0);
            return {
                status: 'ok',
                output: encodeWrittenFrame({
                    pageCount: 1,
                    length: rgba.byteLength,
                    reportText: JSON.stringify({
                        status: 'decoded',
                        format: 'rgba8',
                        width: 2,
                        height: 2,
                        byteLength: 16,
                        isMask: false,
                        hasAlpha: false,
                        interpolate: false,
                        compatibility: 'exact',
                    }),
                }),
            };
        });

        const { tryRunBrowserPageOpsWithWasm } = await import('@app/platform/browser-api/tryRunBrowserPageOpsWithWasm');
        const result = await tryRunBrowserPageOpsWithWasm('decodePageImage', {
            source,
            request: { pageNumber: 1, resource: 'Im0', width: 2, height: 2 },
        });

        expect(seenOp).toBe(OPERATION_CODES.decodePageImageFile);
        expect(result).toEqual({ pixels: rgba });
        expect(harness.fetchedUrls.some((url) => url.includes('evb-pdf-tile.wasm'))).toBe(false);
        expect(harness.compiledUrls).not.toContain('evb-pdf-tile.wasm');
    });

    it('rejects tile requests without FileReaderSync and rejects invalid tile requests before loading tile WASM', async () => {
        const source = new RangeTrackingBlob(new TextEncoder().encode('%PDF-1.7\n%%EOF\n'));
        const responder = vi.fn<IFakeWasmResponder>(() => ({ status: 'ok', output: encodeSliceFrame(new Uint8Array([1])) }));
        const harness = installFakeWasmEnvironment(responder);
        const { tryRunBrowserPageOpsWithWasm } = await import('@app/platform/browser-api/tryRunBrowserPageOpsWithWasm');

        // Singular matrix (determinant === 0)
        const singular = await tryRunBrowserPageOpsWithWasm('decodePageImage', {
            source,
            request: { ...SAMPLE_TILE_REQUEST, matrix: [1, 2, 2, 4, 0, 0] },
        });
        expect(singular).toMatchObject({ status: 'failed', error: { code: 'invalid-request' } });

        // Exceeds PDF_PAGE_IMAGE_MAX_PIXELS
        const oversized = await tryRunBrowserPageOpsWithWasm('decodePageImage', {
            source,
            request: { ...SAMPLE_TILE_REQUEST, width: 4097, height: Math.ceil(PDF_PAGE_IMAGE_MAX_PIXELS / 4096) },
        });
        expect(oversized).toMatchObject({ status: 'failed', error: { code: 'invalid-request' } });

        // Missing FileReaderSync (non-worker)
        vi.stubGlobal('FileReaderSync', undefined);
        const noWorker = await tryRunBrowserPageOpsWithWasm('decodePageImage', { source, request: SAMPLE_TILE_REQUEST });
        expect(noWorker).toMatchObject({ status: 'failed', error: { code: 'invalid-request' } });

        expect(responder).not.toHaveBeenCalled();
        expect(source.log.wholeReads).toBe(0);
        expect(harness.fetchedUrls.some((url) => url.includes('evb-pdf-tile.wasm'))).toBe(false);
    });

    it('caps framed slice responses at PDF_VIEWER_SLICE_MAX_BYTES + BYTES_HEADER.bytes and rejects malformed or failed replies', async () => {
        const source = new RangeTrackingBlob(new TextEncoder().encode('%PDF-1.7\n%%EOF\n'));
        const oversizedFrame = new Uint8Array(PDF_VIEWER_SLICE_MAX_BYTES + BYTES_HEADER.bytes + 1);
        const oversizedView = new DataView(oversizedFrame.buffer);
        oversizedView.setUint32(BYTES_HEADER.kind, RESPONSE_VIEWER_SLICE, true);
        oversizedView.setUint32(BYTES_HEADER.dataLength, PDF_VIEWER_SLICE_MAX_BYTES + 1, true);

        const queue: Array<ReturnType<IFakeWasmResponder>> = [
            // Over 64 MiB + header cap
            { status: 'ok', output: oversizedFrame },
            // Native failure envelope preserved
            { status: 'error', code: -3, envelope: { code: 'corrupt-xref', message: 'broken cross-reference' } },
            // Wrong response kind
            { status: 'ok', output: encodeSliceFrame(new Uint8Array([1, 2, 3]), RESPONSE_WRITTEN) },
            // Length mismatch
            { status: 'ok', output: encodeSliceFrame(new Uint8Array([1, 2, 3]), RESPONSE_VIEWER_SLICE, 999) },
            // Empty slice payload
            { status: 'ok', output: encodeSliceFrame(new Uint8Array(0)) },
        ];

        const harness = installFakeWasmEnvironment(() => queue.shift()!, { initialPages: 1030 });
        const { tryRunBrowserPageOpsWithWasm } = await import('@app/platform/browser-api/tryRunBrowserPageOpsWithWasm');

        expect(await tryRunBrowserPageOpsWithWasm('decodePageImage', { source, request: SAMPLE_TILE_REQUEST })).toMatchObject({
            status: 'failed',
            error: { code: 'too-large' },
        });
        expect(await tryRunBrowserPageOpsWithWasm('decodePageImage', { source, request: SAMPLE_TILE_REQUEST })).toEqual({
            status: 'failed',
            error: { code: 'corrupt-xref', message: 'broken cross-reference' },
        });
        for (let i = 0; i < 3; i++) {
            expect(await tryRunBrowserPageOpsWithWasm('decodePageImage', { source, request: SAMPLE_TILE_REQUEST })).toMatchObject({
                status: 'failed',
                error: { code: 'invalid-request' },
            });
        }
        expect(harness.fetchedUrls.some((url) => url.includes('evb-pdf-tile.wasm'))).toBe(false);
    });

    it('surfaces tile WASM load failures, retries after eviction, and maps render failures and bad lengths', async () => {
        const source = new RangeTrackingBlob(new TextEncoder().encode('%PDF-1.7\n%%EOF\n'));
        const sliceBytes = new TextEncoder().encode('%PDF-1.7\n%slice\n%%EOF\n');
        const expectedPixels = new Uint8Array(SAMPLE_TILE_REQUEST.width * SAMPLE_TILE_REQUEST.height * 4).fill(42);
        let tileFetchAttempt = 0;

        installFakeWasmEnvironment(() => ({ status: 'ok', output: encodeSliceFrame(sliceBytes) }), {
            tileFetch: async () => {
                tileFetchAttempt += 1;
                if (tileFetchAttempt === 1) {
                    return new Response('unavailable', { status: 503 });
                }
                if (tileFetchAttempt === 2) {
                    const timeoutError = new Error('stalled');
                    timeoutError.name = 'TimeoutError';
                    throw timeoutError;
                }
                return new Response(new Uint8Array([0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00, 0x01]));
            },
        });

        const renderOutcomes: Array<() => Uint8Array<ArrayBuffer>> = [
            () => expectedPixels.slice(),
            () => {
                throw new Error('unsupported shading');
            },
            () => {
                throw new NativeWebAssembly.RuntimeError('memory access out of bounds');
            },
            () => new Uint8Array(4),
        ];

        vi.doMock('@wasm-runtime/pdfPageTile', async (importOriginal) => {
            const actual = await importOriginal<typeof import('@wasm-runtime/pdfPageTile')>();
            return {
                ...actual,
                renderPdfPageTile: vi.fn(() => renderOutcomes.shift()!()),
            };
        });

        const { tryRunBrowserPageOpsWithWasm } = await import('@app/platform/browser-api/tryRunBrowserPageOpsWithWasm');

        // 1st attempt: HTTP 503 -> io failure (evicted from cache)
        expect(await tryRunBrowserPageOpsWithWasm('decodePageImage', { source, request: SAMPLE_TILE_REQUEST })).toMatchObject({
            status: 'failed',
            error: { code: 'io' },
        });
        // 2nd attempt: TimeoutError -> timeout failure (evicted from cache)
        expect(await tryRunBrowserPageOpsWithWasm('decodePageImage', { source, request: SAMPLE_TILE_REQUEST })).toMatchObject({
            status: 'failed',
            error: { code: 'timeout' },
        });
        // 3rd attempt: recovers and renders
        expect(await tryRunBrowserPageOpsWithWasm('decodePageImage', { source, request: SAMPLE_TILE_REQUEST })).toEqual({
            pixels: expectedPixels,
        });
        // 4th: regular Error -> native-failure
        expect(await tryRunBrowserPageOpsWithWasm('decodePageImage', { source, request: SAMPLE_TILE_REQUEST })).toMatchObject({
            status: 'failed',
            error: { code: 'native-failure' },
        });
        // 5th: WebAssembly.RuntimeError -> too-large
        expect(await tryRunBrowserPageOpsWithWasm('decodePageImage', { source, request: SAMPLE_TILE_REQUEST })).toMatchObject({
            status: 'failed',
            error: { code: 'too-large' },
        });
        // 6th: wrong pixel byte length -> invalid-request
        expect(await tryRunBrowserPageOpsWithWasm('decodePageImage', { source, request: SAMPLE_TILE_REQUEST })).toMatchObject({
            status: 'failed',
            error: { code: 'invalid-request' },
        });
        expect(tileFetchAttempt).toBe(3);
    });
});
