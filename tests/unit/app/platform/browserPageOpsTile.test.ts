import { readFile } from 'node:fs/promises';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { PDF_PAGE_IMAGE_MAX_PIXELS, PDF_VIEWER_SLICE_MAX_BYTES, type TPdfPageTileRequest } from '@contracts/pdfPageImage';

const NativeWebAssembly = WebAssembly;
const TILE_WASM_PATH = '/wasm/by-content/0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef/evb-pdf-tile.wasm';

const engineRun = vi.hoisted(() => vi.fn());
vi.mock('@app/platform/browser-api/runBrowserEngine', () => ({ runBrowserEngine: engineRun }));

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

function sliceEngineResult(sliceBytes: Uint8Array | null) {
    return {
        output: sliceBytes ? new Blob([sliceBytes as Uint8Array<ArrayBuffer>], { type: 'application/pdf' }) : null,
        report: { pageCount: sliceBytes ? 1 : 0, bytes: sliceBytes?.byteLength ?? 0, data: null, appended: false },
    };
}

function installFakeTileWasmEnvironment(options: { tileFetch?: (url: string) => Promise<Response> } = {}) {
    const fetchedUrls: string[] = [];
    const tileModule = { __brand: 'tile-module' } as unknown as WebAssembly.Module;
    const tileWasmBytes = new Uint8Array([0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00, 0x01]);

    vi.stubGlobal('location', { href: 'https://viewer.test/workspace' });
    vi.stubGlobal(
        'fetch',
        vi.fn(async (input: string | URL | Request) => {
            const url = typeof input === 'string' ? input : input instanceof URL ? input.toString() : input.url;
            fetchedUrls.push(url);
            if (options.tileFetch) {
                return options.tileFetch(url);
            }
            return new Response(tileWasmBytes);
        }),
    );

    const compileMock = vi.fn(async () => tileModule);
    vi.stubGlobal('WebAssembly', {
        Memory: NativeWebAssembly.Memory,
        RuntimeError: NativeWebAssembly.RuntimeError,
        compile: compileMock,
        instantiate: NativeWebAssembly.instantiate,
    });

    return { fetchedUrls, tileModule, compileMock };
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
        engineRun.mockReset();
        mockTileAssetPath();
    });

    afterEach(() => {
        vi.doUnmock('@app/platform/browser/browserWasmAssets');
        vi.doUnmock('@wasm-runtime/pdfPageTile');
        vi.unstubAllGlobals();
    });

    it('uses one readViewerSlice pass for a multi-region print and releases it before a later render', async () => {
        const fixtureBytes = await readFile('tests/fixtures/optimize-typeset-photo.pdf');
        const source = new Blob([fixtureBytes], { type: 'application/pdf' });
        const tile = await readFile('public/wasm/evb-pdf-tile.wasm');
        vi.stubGlobal('location', { href: 'https://viewer.test/workspace' });
        vi.stubGlobal('fetch', async () => new Response(new Uint8Array(tile)));
        engineRun.mockImplementation(async () => sliceEngineResult(fixtureBytes));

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
        expect(engineRun).toHaveBeenCalledTimes(rows.length);
        engineRun.mockClear();

        for (const [index, y] of rows.entries()) {
            expect((await read(y, 42)).equals(expected[index]!)).toBe(true);
        }
        expect(engineRun).toHaveBeenCalledTimes(1);
        releaseTileRender(42);
        await read(0, 43);
        releaseTileRender(42);
        await read(264, 43);
        expect(engineRun).toHaveBeenCalledTimes(2);
        releaseTileRender(43);
    });

    it('keeps the next page ready when an earlier tile pass ends during preparation', async () => {
        const slice = new Blob([await readFile('tests/fixtures/optimize-typeset-photo.pdf')]);
        const tile = await readFile('public/wasm/evb-pdf-tile.wasm');
        vi.stubGlobal('location', { href: 'https://viewer.test/workspace' });
        vi.stubGlobal('fetch', async () => new Response(new Uint8Array(tile)));
        const { createBrowserPdfTileWorkerController } = await import('@app/platform/browser-api/browserPdfTile.worker');
        const replies: string[] = [];
        const worker = createBrowserPdfTileWorkerController((reply) => replies.push(reply.status));
        const render = { type: 'render', request: { ...SAMPLE_TILE_REQUEST, pageNumber: 1 }, retain: { id: 6, key: 'id:6:1' } };
        const opening = worker.handleMessage({ ...render, requestId: 1, slice });
        await worker.handleMessage({ type: 'release', id: 5 });
        await opening;
        await worker.handleMessage({ ...render, requestId: 2 });
        await worker.handleMessage({ type: 'release', id: 6 });
        await worker.handleMessage({ ...render, requestId: 3 });
        expect(replies).toEqual(['ok', 'ok', 'miss']);
    });

    it('reuses expensive drawing geometry across independent zooms only for identical source, page and slice options', async () => {
        const source = new Blob([new TextEncoder().encode('%PDF-1.7')]);
        let slices = 0;
        installFakeTileWasmEnvironment();
        engineRun.mockImplementation(async () => {
            slices++;
            return sliceEngineResult(new Uint8Array([slices]));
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
        const source = new Blob([new TextEncoder().encode('%PDF-1.7')]);
        const requested = Promise.withResolvers<void>();
        const moduleResponse = Promise.withResolvers<Response>();
        let slices = 0;
        installFakeTileWasmEnvironment({
            tileFetch: () => {
                requested.resolve();
                return moduleResponse.promise;
            },
        });
        engineRun.mockImplementation(async () => {
            slices++;
            return sliceEngineResult(new Uint8Array([1, 2, 3]));
        });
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
        moduleResponse.resolve(new Response(new Uint8Array([0, 97, 115, 109, 1, 0, 0, 0, 1])));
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

    it('dispatches readViewerSlice through evb-engine, lazily loads evb-pdf-tile.wasm once, and returns straight RGBA8 pixels', async () => {
        const source = new Blob([new TextEncoder().encode('%PDF-1.7\n%tile-source\n%%EOF\n')]);
        const sliceBytes = new TextEncoder().encode('%PDF-1.7\n%single-page-slice\n%%EOF\n');
        const expectedPixels = new Uint8Array([255, 0, 0, 255, 0, 255, 0, 255, 0, 0, 255, 255, 255, 255, 255, 128]);

        const harness = installFakeTileWasmEnvironment();
        engineRun.mockImplementation(async () => sliceEngineResult(sliceBytes));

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
        expect(engineRun).toHaveBeenCalledTimes(2);
        expect(engineRun.mock.calls[0]).toEqual([
            {
                kind: 'pdf-operation',
                options: {
                    operation: 'readViewerSlice',
                    pages: [3],
                    afterPage: 0,
                    payload: {
                        intent: 'display',
                        box: 'view',
                        hiddenAnnotationIds: ['annot-1'],
                        annotationId: 'annot-2',
                    },
                },
            },
            [source],
            undefined,
        ]);
        expect(harness.fetchedUrls).toEqual([`https://viewer.test${TILE_WASM_PATH}`]);
        expect(renderSpy).toHaveBeenCalledTimes(2);
        expect(renderSpy.mock.calls[0]![0]).toBe(harness.tileModule);
        expect(new Uint8Array(renderSpy.mock.calls[0]![1])).toEqual(sliceBytes);
        expect(renderSpy.mock.calls[0]![2]).toEqual(SAMPLE_TILE_REQUEST);
    });

    it('preserves image resource decode without fetching or compiling evb-pdf-tile.wasm', async () => {
        const source = new Blob([new TextEncoder().encode('%PDF-1.7\n%image-source\n%%EOF\n')]);
        const rgba = new Uint8Array([1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16]);
        const harness = installFakeTileWasmEnvironment();
        engineRun.mockResolvedValueOnce({
            output: new Blob([rgba]),
            report: {
                pageCount: 1,
                bytes: 16,
                data: {
                    status: 'decoded',
                    format: 'rgba8',
                    width: 2,
                    height: 2,
                    byteLength: 16,
                    isMask: false,
                    hasAlpha: false,
                    interpolate: false,
                    compatibility: 'exact',
                },
                appended: false,
            },
        });

        const { tryRunBrowserPageOpsWithWasm } = await import('@app/platform/browser-api/tryRunBrowserPageOpsWithWasm');
        const result = await tryRunBrowserPageOpsWithWasm('decodePageImage', {
            source,
            request: { pageNumber: 1, resource: 'Im0', width: 2, height: 2 },
        });

        expect(result).toEqual({ pixels: rgba });
        expect(harness.fetchedUrls).toEqual([]);
        expect(harness.compileMock).not.toHaveBeenCalled();
    });

    it('rejects invalid tile requests before calling evb-engine or loading tile WASM', async () => {
        const source = new Blob([new TextEncoder().encode('%PDF-1.7\n%%EOF\n')]);
        const harness = installFakeTileWasmEnvironment();
        const { tryRunBrowserPageOpsWithWasm } = await import('@app/platform/browser-api/tryRunBrowserPageOpsWithWasm');

        const singular = await tryRunBrowserPageOpsWithWasm('decodePageImage', {
            source,
            request: { ...SAMPLE_TILE_REQUEST, matrix: [1, 2, 2, 4, 0, 0] },
        });
        expect(singular).toMatchObject({ status: 'failed', error: { code: 'invalid-request' } });

        const oversized = await tryRunBrowserPageOpsWithWasm('decodePageImage', {
            source,
            request: { ...SAMPLE_TILE_REQUEST, width: 4097, height: Math.ceil(PDF_PAGE_IMAGE_MAX_PIXELS / 4096) },
        });
        expect(oversized).toMatchObject({ status: 'failed', error: { code: 'invalid-request' } });

        expect(engineRun).not.toHaveBeenCalled();
        expect(harness.fetchedUrls).toEqual([]);
    });

    it('caps slice responses at PDF_VIEWER_SLICE_MAX_BYTES and rejects empty or failed replies', async () => {
        const source = new Blob([new TextEncoder().encode('%PDF-1.7\n%%EOF\n')]);
        const oversizedBlob = new Blob([new Uint8Array([1])]);
        Object.defineProperty(oversizedBlob, 'size', { value: PDF_VIEWER_SLICE_MAX_BYTES + 1 });

        const harness = installFakeTileWasmEnvironment();
        engineRun
            .mockResolvedValueOnce({
                output: oversizedBlob,
                report: { pageCount: 1, bytes: PDF_VIEWER_SLICE_MAX_BYTES + 1, data: null, appended: false },
            })
            .mockRejectedValueOnce(Object.assign(new Error('broken cross-reference'), { code: 'corrupt-xref' }))
            .mockResolvedValueOnce(sliceEngineResult(null))
            .mockResolvedValueOnce(sliceEngineResult(new Uint8Array(0)));

        const { tryRunBrowserPageOpsWithWasm } = await import('@app/platform/browser-api/tryRunBrowserPageOpsWithWasm');

        expect(await tryRunBrowserPageOpsWithWasm('decodePageImage', { source, request: SAMPLE_TILE_REQUEST })).toMatchObject({
            status: 'failed',
            error: { code: 'too-large' },
        });
        expect(await tryRunBrowserPageOpsWithWasm('decodePageImage', { source, request: SAMPLE_TILE_REQUEST })).toEqual({
            status: 'failed',
            error: { code: 'corrupt-xref', message: 'broken cross-reference' },
        });
        for (let i = 0; i < 2; i++) {
            expect(await tryRunBrowserPageOpsWithWasm('decodePageImage', { source, request: SAMPLE_TILE_REQUEST })).toMatchObject({
                status: 'failed',
                error: { code: 'invalid-request' },
            });
        }
        expect(harness.fetchedUrls).toEqual([]);
    });

    it('surfaces tile WASM load failures, retries after eviction, and maps render failures and bad lengths', async () => {
        const source = new Blob([new TextEncoder().encode('%PDF-1.7\n%%EOF\n')]);
        const sliceBytes = new TextEncoder().encode('%PDF-1.7\n%slice\n%%EOF\n');
        const expectedPixels = new Uint8Array(SAMPLE_TILE_REQUEST.width * SAMPLE_TILE_REQUEST.height * 4).fill(42);
        let tileFetchAttempt = 0;

        installFakeTileWasmEnvironment({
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
        engineRun.mockImplementation(async () => sliceEngineResult(sliceBytes));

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

        expect(await tryRunBrowserPageOpsWithWasm('decodePageImage', { source, request: SAMPLE_TILE_REQUEST })).toMatchObject({
            status: 'failed',
            error: { code: 'io' },
        });
        expect(await tryRunBrowserPageOpsWithWasm('decodePageImage', { source, request: SAMPLE_TILE_REQUEST })).toMatchObject({
            status: 'failed',
            error: { code: 'timeout' },
        });
        expect(await tryRunBrowserPageOpsWithWasm('decodePageImage', { source, request: SAMPLE_TILE_REQUEST })).toEqual({
            pixels: expectedPixels,
        });
        expect(await tryRunBrowserPageOpsWithWasm('decodePageImage', { source, request: SAMPLE_TILE_REQUEST })).toMatchObject({
            status: 'failed',
            error: { code: 'native-failure' },
        });
        expect(await tryRunBrowserPageOpsWithWasm('decodePageImage', { source, request: SAMPLE_TILE_REQUEST })).toMatchObject({
            status: 'failed',
            error: { code: 'too-large' },
        });
        expect(await tryRunBrowserPageOpsWithWasm('decodePageImage', { source, request: SAMPLE_TILE_REQUEST })).toMatchObject({
            status: 'failed',
            error: { code: 'invalid-request' },
        });
        expect(tileFetchAttempt).toBe(3);
    });

    it('dispatches browser tile renders and prepared-page hits to the tile worker and honors requireWorker:true', async () => {
        const source = new Blob([new TextEncoder().encode('%PDF-1.7\n%worker-tile\n%%EOF\n')]);
        const sliceBytes = new TextEncoder().encode('%PDF-1.7\n%slice\n%%EOF\n');
        const expectedPixels = new Uint8Array(SAMPLE_TILE_REQUEST.width * SAMPLE_TILE_REQUEST.height * 4).fill(99);
        const harness = installFakeTileWasmEnvironment();
        const renderSpy = vi.fn(() => expectedPixels.slice());
        vi.doMock('@wasm-runtime/pdfPageTile', async (importOriginal) => ({
            ...(await importOriginal<typeof import('@wasm-runtime/pdfPageTile')>()),
            renderPdfPageTile: renderSpy,
            openPdfPageTileSession: renderSpy,
        }));

        // 1. Without Worker available, requireWorker: true throws BrowserPageOpsWorkerUnavailableError instead of painting on window.
        const { BrowserPageOpsWorkerUnavailableError, runBrowserPageOpsWorkerRequest } =
            await import('@app/platform/browser-api/browserPageOpsWorkerClient');
        await expect(
            runBrowserPageOpsWorkerRequest('decodePageImage', { source, request: SAMPLE_TILE_REQUEST }, { requireWorker: true }),
        ).rejects.toBeInstanceOf(BrowserPageOpsWorkerUnavailableError);
        expect(engineRun).not.toHaveBeenCalled();
        expect(harness.fetchedUrls).toEqual([]);
        expect(renderSpy).not.toHaveBeenCalled();

        // 2. With window + Worker available, both initial slice paint and prepared-page hit run in the tile Worker, and abort terminates it.
        const postedMessages: unknown[] = [];
        let terminatedCount = 0;
        let holdNextRequest = false;
        class FakeTileWorker extends EventTarget {
            public postMessage(message: Record<string, unknown>) {
                postedMessages.push(message);
                if (message.type !== 'render' || holdNextRequest) {
                    return;
                }
                const requestId = message.requestId as number;
                queueMicrotask(() => {
                    this.dispatchEvent(
                        new MessageEvent('message', {
                            data: { requestId, status: 'ok', pixels: expectedPixels.slice(), retained: Boolean(message.retain) },
                        }),
                    );
                });
            }

            public terminate() {
                terminatedCount += 1;
            }
        }
        vi.stubGlobal('window', new EventTarget());
        vi.stubGlobal('Worker', FakeTileWorker);
        engineRun.mockImplementation(async () => sliceEngineResult(sliceBytes));

        const controller = new AbortController();
        const first = await runBrowserPageOpsWorkerRequest(
            'decodePageImage',
            { source, request: SAMPLE_TILE_REQUEST },
            { requireWorker: true, multiRegion: true, signal: controller.signal },
        );
        const second = await runBrowserPageOpsWorkerRequest(
            'decodePageImage',
            { source, request: { ...SAMPLE_TILE_REQUEST, matrix: [1, 0, 0, -1, 0, 4] } },
            { requireWorker: true, multiRegion: true, signal: controller.signal },
        );
        expect(first).toEqual({ pixels: expectedPixels });
        expect(second).toEqual({ pixels: expectedPixels });
        expect(engineRun).toHaveBeenCalledTimes(1);
        expect(harness.fetchedUrls).toEqual([]);
        expect(renderSpy).not.toHaveBeenCalled();
        const renderMessages = postedMessages.filter(
            (msg): msg is Record<string, unknown> =>
                typeof msg === 'object' && msg !== null && (msg as { type?: unknown }).type === 'render',
        );
        expect(renderMessages).toHaveLength(2);
        expect(renderMessages[0]?.slice).toBeInstanceOf(Blob);
        expect(renderMessages[1]?.slice).toBeUndefined();

        controller.abort(new DOMException('aborted', 'AbortError'));
        expect(
            postedMessages.some((msg) => typeof msg === 'object' && msg !== null && (msg as { type?: unknown }).type === 'release'),
        ).toBe(true);

        // Aborting an in-flight tile paint terminates the worker immediately instead of waiting on synchronous WASM.
        holdNextRequest = true;
        const abortInFlight = new AbortController();
        const pending = runBrowserPageOpsWorkerRequest(
            'decodePageImage',
            { source, request: SAMPLE_TILE_REQUEST },
            { requireWorker: true, signal: abortInFlight.signal },
        );
        await vi.waitFor(() =>
            expect(
                postedMessages.filter((msg) => typeof msg === 'object' && msg !== null && (msg as { type?: unknown }).type === 'render'),
            ).toHaveLength(3),
        );
        abortInFlight.abort(new DOMException('canceled tile', 'AbortError'));
        await expect(pending).rejects.toMatchObject({ name: 'AbortError' });
        expect(terminatedCount).toBe(1);
    });
});
