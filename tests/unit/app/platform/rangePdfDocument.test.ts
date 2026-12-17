import { readFileSync } from 'node:fs';
import { resolve } from 'node:path';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { browserWasmPath } from '@app/platform/browser/browserWasmAssets';
import type { TRangePdfMainToWorkerMessage, TRangePdfWorkerToMainMessage } from '@app/platform/browser-api/rangePdfProtocol';
import type { TPdfPageTileRequest } from '@contracts/pdfPageImage';

const READER_WASM_BYTES = new Uint8Array(readFileSync(resolve(process.cwd(), 'public/wasm/evb-pdf-reader.wasm')));
const TILE_WASM_BYTES = new Uint8Array(readFileSync(resolve(process.cwd(), 'public/wasm/evb-pdf-tile.wasm')));
const ENGINE_WASM_BYTES = new Uint8Array(readFileSync(resolve(process.cwd(), 'public/wasm/evb-engine.wasm')));
const COMPOUND_PAINT_PDF = new Uint8Array(readFileSync(resolve(process.cwd(), 'tests/fixtures/viewer/compound-paint.pdf')));
const COMPLEX49_PDF = new Uint8Array(readFileSync(resolve(process.cwd(), 'tests/fixtures/pdf-raster/complex49.pdf')));
const TYPESET_PHOTO_PDF = new Uint8Array(readFileSync(resolve(process.cwd(), 'tests/fixtures/optimize-typeset-photo.pdf')));

const NativeWebAssembly = WebAssembly;

interface ICanvasPutCall {
    data: Uint8ClampedArray;
    width: number;
    height: number;
    x: number;
    y: number;
}

function createMockCanvasContext(width: number, height: number) {
    const puts: ICanvasPutCall[] = [];
    const context = {
        canvas: { width, height },
        putImageData(imageData: ImageData, x: number, y: number) {
            puts.push({
                data: new Uint8ClampedArray(imageData.data),
                width: imageData.width,
                height: imageData.height,
                x,
                y,
            });
        },
    } as unknown as CanvasRenderingContext2D;
    return { context, puts };
}

type TRangeWorkerController = ReturnType<typeof import('@app/platform/browser-api/rangePdf.worker').createRangePdfWorkerController>;

class InMemoryRangePdfWorker extends EventTarget {
    public readonly url: string;
    public readonly options: WorkerOptions | undefined;
    public terminated = false;
    public readonly sentTransfers: Transferable[][] = [];
    public readonly receivedTransfers: Transferable[][] = [];
    private controllerInstance: TRangeWorkerController | null = null;
    private readonly controllerPromise: Promise<TRangeWorkerController>;

    public constructor(
        url: string | URL,
        options: WorkerOptions | undefined,
        createController: (
            postReply: (message: TRangePdfWorkerToMainMessage, transfer?: Transferable[]) => void,
        ) => Promise<TRangeWorkerController>,
    ) {
        super();
        this.url = typeof url === 'string' ? url : url.toString();
        this.options = options;
        this.controllerPromise = createController((message, transfer) => {
            if (this.terminated) {
                return;
            }
            if (transfer) {
                this.receivedTransfers.push(transfer);
            }
            queueMicrotask(() => {
                if (this.terminated) {
                    return;
                }
                this.dispatchEvent(new MessageEvent('message', { data: message }));
            });
        }).then((controller) => {
            this.controllerInstance = controller;
            if (this.terminated) {
                controller.dispose();
            }
            return controller;
        });
    }

    public getCacheStats() {
        return this.controllerInstance?.getCacheStats() ?? null;
    }

    public getPageSessionStats() {
        return this.controllerInstance?.getPageSessionStats() ?? null;
    }

    public postMessage(message: unknown, transfer?: Transferable[] | StructuredSerializeOptions) {
        if (this.terminated) {
            return;
        }
        const list = Array.isArray(transfer) ? transfer : (transfer?.transfer ?? []);
        if (list.length > 0) {
            this.sentTransfers.push(list);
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

class ScriptedWorker extends EventTarget {
    public readonly url: string;
    public terminated = false;
    public readonly posted: unknown[] = [];
    private readonly onPost: (worker: ScriptedWorker, message: unknown) => void;

    public constructor(url: string | URL, onPost: (worker: ScriptedWorker, message: unknown) => void) {
        super();
        this.url = typeof url === 'string' ? url : url.toString();
        this.onPost = onPost;
    }

    public postMessage(message: unknown) {
        if (this.terminated) {
            return;
        }
        this.posted.push(message);
        queueMicrotask(() => {
            if (!this.terminated) {
                this.onPost(this, message);
            }
        });
    }

    public emitMessage(data: unknown) {
        if (!this.terminated) {
            this.dispatchEvent(new MessageEvent('message', { data }));
        }
    }

    public terminate() {
        this.terminated = true;
    }
}

function stubWasmFetchAndGlobals() {
    const readerPath = browserWasmPath('evb-pdf-reader.wasm');
    const tilePath = browserWasmPath('evb-pdf-tile.wasm');
    const enginePath = browserWasmPath('evb-engine.wasm');
    const fetchedUrls: string[] = [];

    vi.stubGlobal('location', {
        href: 'https://viewer.test/index.html',
        origin: 'https://viewer.test',
    });

    if (typeof ImageData === 'undefined') {
        vi.stubGlobal(
            'ImageData',
            class MockImageData {
                public readonly data: Uint8ClampedArray;
                public readonly width: number;
                public readonly height: number;
                public constructor(data: Uint8ClampedArray, width: number, height?: number) {
                    this.data = data;
                    this.width = width;
                    this.height = height ?? data.byteLength / (width * 4);
                }
            },
        );
    }

    vi.stubGlobal(
        'fetch',
        vi.fn(async (input: string | URL | Request) => {
            const url = typeof input === 'string' ? input : input instanceof URL ? input.toString() : input.url;
            fetchedUrls.push(url);
            if (url.endsWith(readerPath)) {
                return new Response(READER_WASM_BYTES, { headers: { 'content-type': 'application/wasm' } });
            }
            if (url.endsWith(tilePath)) {
                return new Response(TILE_WASM_BYTES, { headers: { 'content-type': 'application/wasm' } });
            }
            if (url.endsWith(enginePath)) {
                return new Response(ENGINE_WASM_BYTES, { headers: { 'content-type': 'application/wasm' } });
            }
            return new Response('Not found', { status: 404 });
        }),
    );

    return { fetchedUrls };
}

describe('openRangePdfDocument (JSPI range worker transport)', () => {
    beforeEach(() => {
        vi.resetModules();
        vi.unstubAllGlobals();
    });

    afterEach(() => {
        vi.unstubAllGlobals();
    });

    it('opens, queries, and renders real public PDFs via shipped WASM + JSPI without whole-file reads', async () => {
        const { fetchedUrls } = stubWasmFetchAndGlobals();
        const createdWorkers: InMemoryRangePdfWorker[] = [];
        const { createRangePdfWorkerController } = await import('@app/platform/browser-api/rangePdf.worker');
        const { openRangePdfDocument } = await import('@app/platform/browser-api/openRangePdfDocument');

        vi.stubGlobal(
            'Worker',
            class MockWorker extends InMemoryRangePdfWorker {
                public constructor(url: string | URL, options?: WorkerOptions) {
                    super(url, options, async (postReply) => createRangePdfWorkerController(postReply));
                    createdWorkers.push(this);
                }
            },
        );

        const maxRangeBytes = 16_384;
        const rangeCalls: Array<{ offset: number; length: number }> = [];
        let activeReads = 0;
        let maxConcurrentReads = 0;
        const openAbort = new AbortController();

        const document = await openRangePdfDocument({
            length: COMPLEX49_PDF.byteLength,
            maxRangeBytes,
            signal: openAbort.signal,
            workerUrl: './rangePdf.worker.js',
            async readRange(offset, length, signal) {
                signal.throwIfAborted();
                activeReads += 1;
                maxConcurrentReads = Math.max(maxConcurrentReads, activeReads);
                rangeCalls.push({ offset, length });
                await Promise.resolve();
                signal.throwIfAborted();
                activeReads -= 1;
                return COMPLEX49_PDF.slice(offset, offset + length);
            },
        });

        try {
            expect(createdWorkers).toHaveLength(1);
            expect(createdWorkers[0]!.url).toBe('https://viewer.test/rangePdf.worker.js');
            expect(createdWorkers[0]!.options).toEqual({ type: 'module' });
            expect(document.numPages).toBeGreaterThanOrEqual(1);
            expect(document.destroyed).toBe(false);

            // Opening metadata alone must not read the entire 119 KiB file.
            const bytesAfterOpen = rangeCalls.reduce((sum, call) => sum + call.length, 0);
            expect(bytesAfterOpen).toBeLessThan(COMPLEX49_PDF.byteLength);

            const page = await document.getPage(1);
            const viewport = page.getViewport({ scale: 0.5 });
            const width = Math.max(1, Math.floor(viewport.width));
            const height = Math.max(1, Math.floor(viewport.height));
            const { context, puts } = createMockCanvasContext(width, height);

            const renderTask = page.render({
                canvas: null,
                canvasContext: context,
                viewport,
            });
            await renderTask.promise;

            expect(puts.length).toBeGreaterThan(0);
            const totalPixels = puts.reduce((sum, put) => sum + put.width * put.height, 0);
            expect(totalPixels).toBe(width * height);
            const hasVisibleColor = puts.some((put) => {
                for (let i = 0; i < put.data.length; i += 4) {
                    if (put.data[i]! < 250 || put.data[i + 1]! < 250 || put.data[i + 2]! < 250) {
                        return true;
                    }
                }
                return false;
            });
            expect(hasVisibleColor).toBe(true);

            // Tile RGBA ArrayBuffer must be transferred, not copied.
            expect(createdWorkers[0]!.receivedTransfers.length).toBeGreaterThanOrEqual(1);
            expect(createdWorkers[0]!.receivedTransfers[0]![0]).toBeInstanceOf(ArrayBuffer);
            expect((createdWorkers[0]!.receivedTransfers[0]![0] as ArrayBuffer).byteLength).toBe(width * height * 4);

            // Every range read must obey maxRangeBytes and <= 1 in-flight concurrency.
            expect(rangeCalls.length).toBeGreaterThan(0);
            expect(maxConcurrentReads).toBe(1);
            for (const call of rangeCalls) {
                expect(call.length).toBeGreaterThan(0);
                expect(call.length).toBeLessThanOrEqual(maxRangeBytes);
                expect(call.offset + call.length).toBeLessThanOrEqual(COMPLEX49_PDF.byteLength);
            }

            // Overlapping reads for text extraction and repeat render must hit the bounded block cache.
            const callsBeforeText = rangeCalls.length;
            const text = await page.getTextContent();
            expect(Array.isArray(text.items)).toBe(true);
            expect(rangeCalls.length).toBe(callsBeforeText);
            expect(createdWorkers[0]!.getCacheStats()?.cacheHits).toBeGreaterThan(0);

            await document.cleanup();
            expect(createdWorkers[0]!.getCacheStats()?.cachedBlocks).toBe(0);
            expect(document.destroyed).toBe(false);
        } finally {
            await document.loadingTask.destroy();
        }

        expect(document.destroyed).toBe(true);
        expect(createdWorkers[0]!.terminated).toBe(true);
        expect(fetchedUrls.some((url) => url.endsWith(browserWasmPath('evb-pdf-reader.wasm')))).toBe(true);
        expect(fetchedUrls.some((url) => url.endsWith(browserWasmPath('evb-pdf-tile.wasm')))).toBe(true);
        expect(fetchedUrls.some((url) => url.endsWith(browserWasmPath('evb-engine.wasm')))).toBe(false);
    });

    it('opens a larger PDF without reading the full file during metadata open and page inspection', async () => {
        stubWasmFetchAndGlobals();
        const { createRangePdfWorkerController } = await import('@app/platform/browser-api/rangePdf.worker');
        const { openRangePdfDocument } = await import('@app/platform/browser-api/openRangePdfDocument');

        vi.stubGlobal(
            'Worker',
            class MockWorker extends InMemoryRangePdfWorker {
                public constructor(url: string | URL, options?: WorkerOptions) {
                    super(url, options, async (postReply) => createRangePdfWorkerController(postReply));
                }
            },
        );

        const maxRangeBytes = 16_384;
        let totalReadBytes = 0;
        const doc = await openRangePdfDocument({
            length: TYPESET_PHOTO_PDF.byteLength,
            maxRangeBytes,
            signal: new AbortController().signal,
            async readRange(offset, length) {
                expect(length).toBeLessThanOrEqual(maxRangeBytes);
                totalReadBytes += length;
                return TYPESET_PHOTO_PDF.slice(offset, offset + length);
            },
        });
        try {
            expect(doc.numPages).toBeGreaterThanOrEqual(1);
            const page = await doc.getPage(1);
            expect(page.pageNumber).toBe(1);
            // Metadata + page geometry reads only xref/catalog/page objects, far below the 382 KiB image payload.
            expect(totalReadBytes).toBeLessThan(TYPESET_PHOTO_PDF.byteLength / 4);
        } finally {
            await doc.loadingTask.destroy();
        }
    });

    it('uses the default bundled module worker URL when workerUrl is omitted and handles multi-page compound-paint.pdf', async () => {
        stubWasmFetchAndGlobals();
        const createdWorkers: InMemoryRangePdfWorker[] = [];
        const { createRangePdfWorkerController } = await import('@app/platform/browser-api/rangePdf.worker');
        const { openRangePdfDocument } = await import('@app/platform/browser-api/openRangePdfDocument');

        vi.stubGlobal(
            'Worker',
            class MockWorker extends InMemoryRangePdfWorker {
                public constructor(url: string | URL, options?: WorkerOptions) {
                    super(url, options, async (postReply) => createRangePdfWorkerController(postReply));
                    createdWorkers.push(this);
                }
            },
        );

        const controller = new AbortController();
        const doc = await openRangePdfDocument({
            length: COMPOUND_PAINT_PDF.byteLength,
            maxRangeBytes: 4096,
            signal: controller.signal,
            async readRange(offset, length) {
                return COMPOUND_PAINT_PDF.slice(offset, offset + length);
            },
        });
        try {
            expect(createdWorkers).toHaveLength(1);
            expect(createdWorkers[0]!.url).toContain('rangePdf.worker.ts');
            expect(doc.numPages).toBe(5);
            const page = await doc.getPage(1);
            const viewport = page.getViewport({ scale: 1 });
            const { context, puts } = createMockCanvasContext(Math.ceil(viewport.width), Math.ceil(viewport.height));
            await page.render({ canvas: null, canvasContext: context, viewport }).promise;
            expect(puts.length).toBeGreaterThan(0);
        } finally {
            await doc.loadingTask.destroy();
        }
        expect(createdWorkers[0]!.terminated).toBe(true);
    });

    it('fails closed without whole-document fallback when WebAssembly JSPI is unavailable', async () => {
        stubWasmFetchAndGlobals();
        const readRange = vi.fn(async () => new Uint8Array(0));
        const workerCtor = vi.fn();
        vi.stubGlobal('Worker', workerCtor);
        vi.stubGlobal('WebAssembly', {
            Memory: NativeWebAssembly.Memory,
            Module: NativeWebAssembly.Module,
            Instance: NativeWebAssembly.Instance,
            RuntimeError: NativeWebAssembly.RuntimeError,
            compile: NativeWebAssembly.compile,
            instantiate: NativeWebAssembly.instantiate,
        });

        const { openRangePdfDocument } = await import('@app/platform/browser-api/openRangePdfDocument');
        const { RangePdfJspiUnavailableError } = await import('@app/platform/browser-api/rangePdfProtocol');

        await expect(
            openRangePdfDocument({
                length: COMPOUND_PAINT_PDF.byteLength,
                maxRangeBytes: 4096,
                signal: new AbortController().signal,
                readRange,
            }),
        ).rejects.toBeInstanceOf(RangePdfJspiUnavailableError);

        expect(workerCtor).not.toHaveBeenCalled();
        expect(readRange).not.toHaveBeenCalled();
    });

    it('rejects invalid options and cross-origin workerUrl without starting a worker', async () => {
        stubWasmFetchAndGlobals();
        const workerCtor = vi.fn();
        vi.stubGlobal('Worker', workerCtor);
        const { openRangePdfDocument } = await import('@app/platform/browser-api/openRangePdfDocument');
        const readRange = async () => new Uint8Array(0);

        await expect(
            openRangePdfDocument({ length: 0, maxRangeBytes: 4096, signal: new AbortController().signal, readRange }),
        ).rejects.toThrow(RangeError);
        await expect(
            openRangePdfDocument({ length: 100, maxRangeBytes: 0, signal: new AbortController().signal, readRange }),
        ).rejects.toThrow(RangeError);
        await expect(
            openRangePdfDocument({
                length: 100,
                maxRangeBytes: 64,
                signal: new AbortController().signal,
                workerUrl: 'https://evil.example/rangePdf.worker.js',
                readRange,
            }),
        ).rejects.toThrow('same-origin');

        const aborted = new AbortController();
        aborted.abort(new DOMException('pre-aborted', 'AbortError'));
        await expect(openRangePdfDocument({ length: 100, maxRangeBytes: 64, signal: aborted.signal, readRange })).rejects.toThrow(
            'pre-aborted',
        );
        expect(workerCtor).not.toHaveBeenCalled();
    });

    it('cancels in-flight range reads and terminates the worker on open abort and loadingTask.destroy()', async () => {
        stubWasmFetchAndGlobals();
        const workers: ScriptedWorker[] = [];
        vi.stubGlobal(
            'Worker',
            class MockScriptedWorker extends ScriptedWorker {
                public constructor(url: string | URL) {
                    super(url, (worker, message) => {
                        const msg = message as { type?: string; id?: number };
                        if (msg.type === 'query' && msg.id === 1) {
                            worker.emitMessage({ type: 'range-request', rangeId: 1, offset: 0, length: 64 });
                        }
                    });
                    workers.push(this);
                }
            },
        );

        const { openRangePdfDocument } = await import('@app/platform/browser-api/openRangePdfDocument');
        const abortController = new AbortController();
        let observedRangeSignal: AbortSignal | null = null;

        const openPromise = openRangePdfDocument({
            length: 4096,
            maxRangeBytes: 1024,
            signal: abortController.signal,
            readRange(_offset, _length, rangeSignal) {
                observedRangeSignal = rangeSignal;
                queueMicrotask(() => abortController.abort(new DOMException('user canceled', 'AbortError')));
                return new Promise<Uint8Array<ArrayBuffer>>((_resolve, reject) => {
                    rangeSignal.addEventListener('abort', () => reject(rangeSignal.reason), { once: true });
                });
            },
        });

        await expect(openPromise).rejects.toThrow('user canceled');
        expect(observedRangeSignal).not.toBeNull();
        expect(observedRangeSignal!.aborted).toBe(true);
        expect(workers).toHaveLength(1);
        expect(workers[0]!.terminated).toBe(true);
    });

    it('aborts an active render range read and terminates the worker on loadingTask.destroy()', async () => {
        stubWasmFetchAndGlobals();
        const workers: ScriptedWorker[] = [];
        vi.stubGlobal(
            'Worker',
            class MockScriptedWorker extends ScriptedWorker {
                public constructor(url: string | URL) {
                    super(url, (worker, message) => {
                        const msg = message as { type?: string; id?: number; query?: { kind: string } };
                        if (msg.type === 'query' && msg.query?.kind === 'document') {
                            worker.emitMessage({
                                type: 'query-result',
                                id: msg.id!,
                                ok: true,
                                data: { kind: 'document', pageCount: 1, hasLabels: false, hasDestinations: false },
                            });
                        } else if (msg.type === 'query' && msg.query?.kind === 'page') {
                            worker.emitMessage({
                                type: 'query-result',
                                id: msg.id!,
                                ok: true,
                                data: {
                                    kind: 'page',
                                    pageNumber: 1,
                                    ref: { num: 3, gen: 0 },
                                    view: [0, 0, 10, 10],
                                    rotation: 0,
                                    userUnit: 1,
                                    hasAnnotations: false,
                                    hasStructure: false,
                                },
                            });
                        } else if (msg.type === 'tile') {
                            worker.emitMessage({ type: 'range-request', rangeId: 1, offset: 0, length: 64 });
                        }
                    });
                    workers.push(this);
                }
            },
        );

        const { openRangePdfDocument } = await import('@app/platform/browser-api/openRangePdfDocument');
        let activeSignal: AbortSignal | null = null;
        let startedResolve: (() => void) | null = null;
        const started = new Promise<void>((resolve) => {
            startedResolve = resolve;
        });

        const doc = await openRangePdfDocument({
            length: 4096,
            maxRangeBytes: 1024,
            signal: new AbortController().signal,
            readRange(_offset, _length, signal) {
                activeSignal = signal;
                startedResolve?.();
                return new Promise<Uint8Array<ArrayBuffer>>((_resolve, reject) => {
                    signal.addEventListener('abort', () => reject(signal.reason), { once: true });
                });
            },
        });

        const page = await doc.getPage(1);
        const viewport = page.getViewport({ scale: 1 });
        const { context } = createMockCanvasContext(10, 10);
        const renderTask = page.render({ canvas: null, canvasContext: context, viewport });

        await started;
        await doc.loadingTask.destroy();

        await expect(renderTask.promise).rejects.toThrow();
        expect(activeSignal!.aborted).toBe(true);
        expect(doc.destroyed).toBe(true);
        expect(workers[0]!.terminated).toBe(true);
    });

    it('cancels an individual tile render without destroying the document or worker', async () => {
        stubWasmFetchAndGlobals();
        const workers: ScriptedWorker[] = [];
        let rangeId = 1;
        vi.stubGlobal(
            'Worker',
            class MockScriptedWorker extends ScriptedWorker {
                public constructor(url: string | URL) {
                    super(url, (worker, message) => {
                        const msg = message as {
                            type?: string;
                            id?: number;
                            query?: { kind: string; pageNumber?: number };
                            request?: { width: number; height: number };
                            rangeId?: number;
                            ok?: boolean;
                            aborted?: boolean;
                        };
                        if (msg.type === 'query' && msg.query?.kind === 'document') {
                            worker.emitMessage({
                                type: 'query-result',
                                id: msg.id!,
                                ok: true,
                                data: { kind: 'document', pageCount: 1, hasLabels: false, hasDestinations: false },
                            });
                        } else if (msg.type === 'query' && msg.query?.kind === 'page') {
                            worker.emitMessage({
                                type: 'query-result',
                                id: msg.id!,
                                ok: true,
                                data: {
                                    kind: 'page',
                                    pageNumber: 1,
                                    ref: { num: 3, gen: 0 },
                                    view: [0, 0, 10, 10],
                                    rotation: 0,
                                    userUnit: 1,
                                    hasAnnotations: false,
                                    hasStructure: false,
                                },
                            });
                        } else if (msg.type === 'tile') {
                            if (rangeId === 1) {
                                worker.emitMessage({ type: 'range-request', rangeId: rangeId++, offset: 0, length: 64 });
                            } else {
                                const pixels = new Uint8Array(msg.request!.width * msg.request!.height * 4).fill(128);
                                worker.emitMessage({ type: 'tile-result', id: msg.id!, ok: true, pixels });
                            }
                        } else if (msg.type === 'range-result' && !msg.ok) {
                            worker.emitMessage({
                                type: 'tile-result',
                                id: 3,
                                ok: false,
                                aborted: true,
                                error: 'Aborted',
                            });
                        }
                    });
                    workers.push(this);
                }
            },
        );

        const { openRangePdfDocument } = await import('@app/platform/browser-api/openRangePdfDocument');
        let rangeSignalRef: AbortSignal | null = null;
        let rangeStartedResolve: (() => void) | null = null;
        const rangeStarted = new Promise<void>((resolve) => {
            rangeStartedResolve = resolve;
        });

        const doc = await openRangePdfDocument({
            length: 4096,
            maxRangeBytes: 1024,
            signal: new AbortController().signal,
            readRange(_offset, _length, signal) {
                rangeSignalRef = signal;
                rangeStartedResolve?.();
                return new Promise<Uint8Array<ArrayBuffer>>((_resolve, reject) => {
                    signal.addEventListener('abort', () => reject(signal.reason), { once: true });
                });
            },
        });

        const page = await doc.getPage(1);
        const viewport = page.getViewport({ scale: 1 });
        const firstCanvas = createMockCanvasContext(10, 10);
        const task1 = page.render({ canvas: null, canvasContext: firstCanvas.context, viewport });

        await rangeStarted;
        task1.cancel();
        await expect(task1.promise).rejects.toThrow();
        expect(rangeSignalRef!.aborted).toBe(true);
        expect(doc.destroyed).toBe(false);
        expect(workers[0]!.terminated).toBe(false);

        // Subsequent render on the same document still succeeds cleanly.
        const secondCanvas = createMockCanvasContext(10, 10);
        await page.render({ canvas: null, canvasContext: secondCanvas.context, viewport }).promise;
        expect(secondCanvas.puts).toHaveLength(1);

        await doc.loadingTask.destroy();
        expect(workers[0]!.terminated).toBe(true);
    });

    it('rejects and terminates on invalid worker envelopes, oversized ranges, or concurrent range requests', async () => {
        stubWasmFetchAndGlobals();
        const cases: Array<{ name: string; emit: (worker: ScriptedWorker) => void }> = [
            {
                name: 'oversized range exceeding maxRangeBytes',
                emit: (worker) => worker.emitMessage({ type: 'range-request', rangeId: 1, offset: 0, length: 2048 }),
            },
            {
                name: 'range exceeding document length',
                emit: (worker) => worker.emitMessage({ type: 'range-request', rangeId: 1, offset: 4000, length: 512 }),
            },
            {
                name: 'concurrent second range request',
                emit: (worker) => {
                    worker.emitMessage({ type: 'range-request', rangeId: 1, offset: 0, length: 64 });
                    worker.emitMessage({ type: 'range-request', rangeId: 2, offset: 64, length: 64 });
                },
            },
            {
                name: 'malformed worker message envelope',
                emit: (worker) => worker.emitMessage({ type: 'bogus', id: 1 }),
            },
        ];

        for (const testCase of cases) {
            const workers: ScriptedWorker[] = [];
            vi.stubGlobal(
                'Worker',
                class MockFaultWorker extends ScriptedWorker {
                    public constructor(url: string | URL) {
                        super(url, (worker, message) => {
                            const msg = message as { type?: string };
                            if (msg.type === 'query') {
                                testCase.emit(worker);
                            }
                        });
                        workers.push(this);
                    }
                },
            );

            const { openRangePdfDocument } = await import('@app/platform/browser-api/openRangePdfDocument');
            await expect(
                openRangePdfDocument({
                    length: 4096,
                    maxRangeBytes: 1024,
                    signal: new AbortController().signal,
                    readRange(_offset, _length, signal) {
                        return new Promise<Uint8Array<ArrayBuffer>>((_resolve, reject) => {
                            signal.addEventListener('abort', () => reject(signal.reason), { once: true });
                        });
                    },
                }),
                testCase.name,
            ).rejects.toThrow();
            expect(workers[0]!.terminated, testCase.name).toBe(true);
        }
    });
});

function buildPdfFromObjects(objects: readonly (string | Uint8Array)[]): Uint8Array {
    const encoder = new TextEncoder();
    const parts: Uint8Array[] = [encoder.encode('%PDF-1.7\n')];
    let cursor = parts[0]!.byteLength;
    const offsets: number[] = [0];
    for (let index = 0; index < objects.length; index += 1) {
        offsets.push(cursor);
        const prefix = encoder.encode(`${index + 1} 0 obj\n`);
        const object = objects[index]!;
        const body = typeof object === 'string' ? encoder.encode(object) : object;
        const suffix = encoder.encode('\nendobj\n');
        parts.push(prefix, body, suffix);
        cursor += prefix.byteLength + body.byteLength + suffix.byteLength;
    }
    const xrefOffset = cursor;
    let trailer = `xref\n0 ${offsets.length}\n0000000000 65535 f \n`;
    for (let index = 1; index < offsets.length; index += 1) {
        trailer += `${String(offsets[index]).padStart(10, '0')} 00000 n \n`;
    }
    trailer += `trailer\n<< /Size ${offsets.length} /Root ${objects.length} 0 R >>\nstartxref\n${xrefOffset}\n%%EOF\n`;
    const trailerBytes = encoder.encode(trailer);
    parts.push(trailerBytes);
    cursor += trailerBytes.byteLength;

    const result = new Uint8Array(cursor);
    let pos = 0;
    for (const part of parts) {
        result.set(part, pos);
        pos += part.byteLength;
    }
    return result;
}

function buildStreamObject(dictBody: string, streamBytes: Uint8Array): Uint8Array {
    const encoder = new TextEncoder();
    const head = encoder.encode(`<< ${dictBody} /Length ${streamBytes.byteLength} >>\nstream\n`);
    const tail = encoder.encode('\nendstream');
    const combined = new Uint8Array(head.byteLength + streamBytes.byteLength + tail.byteLength);
    combined.set(head, 0);
    combined.set(streamBytes, head.byteLength);
    combined.set(tail, head.byteLength + streamBytes.byteLength);
    return combined;
}

/**
 * Builds a valid 2-page Letter PDF whose Page 1 embeds an uncompressed RGB Image XObject
 * larger than 1 MiB (exceeding both the 256 KiB direct-read threshold and the 1 MiB block cache).
 */
function buildLargeImageLetterPdf(imageWidth = 800, imageHeight = 800): Uint8Array {
    const rgb = new Uint8Array(imageWidth * imageHeight * 3);
    let offset = 0;
    for (let y = 0; y < imageHeight; y += 1) {
        for (let x = 0; x < imageWidth; x += 1) {
            rgb[offset] = (x * 7 + y * 3) & 0xff;
            rgb[offset + 1] = (y * 5 + 31) & 0xff;
            rgb[offset + 2] = ((x ^ y) * 11 + 17) & 0xff;
            offset += 3;
        }
    }
    const imageObj = buildStreamObject(
        `/Type /XObject /Subtype /Image /Width ${imageWidth} /Height ${imageHeight} /ColorSpace /DeviceRGB /BitsPerComponent 8`,
        rgb,
    );
    const page1Content = 'q 612 0 0 792 0 0 cm /Im0 Do Q\n0.95 0.1 0.1 rg 72 620 468 96 re f\n';
    const page2Content = '0.05 0.6 0.4 rg 0 0 612 792 re f\n';
    const encoder = new TextEncoder();
    return buildPdfFromObjects([
        // 1: image XObject (>1 MiB)
        imageObj,
        // 2: page 1 content stream
        buildStreamObject('', encoder.encode(page1Content)),
        // 3: page 1
        '<< /Type /Page /Parent 6 0 R /MediaBox [0 0 612 792] /Resources << /XObject << /Im0 1 0 R >> >> /Contents 2 0 R >>',
        // 4: page 2 content stream
        buildStreamObject('', encoder.encode(page2Content)),
        // 5: page 2
        '<< /Type /Page /Parent 6 0 R /MediaBox [0 0 612 792] /Resources << >> /Contents 4 0 R >>',
        // 6: pages
        '<< /Type /Pages /Kids [3 0 R 5 0 R] /Count 2 >>',
        // 7: catalog
        '<< /Type /Catalog /Pages 6 0 R >>',
    ]);
}

/**
 * Builds a valid 2-page PDF where Page 1 has CropBox != MediaBox and a visible Square annotation
 * (`5 0 R`, annotationId `5R`) with an appearance stream (`4 0 R`), and Page 2 is solid green.
 */
function buildAnnotatedCroppedMultiPagePdf(color = '0.1 0.25 0.85'): Uint8Array {
    const encoder = new TextEncoder();
    const page1Content = color + ' rg 0 0 200 200 re f\n0.95 0.95 0.1 rg 0 0 20 200 re f\n';
    const annotAppearance = '0.95 0.1 0.1 rg 0 0 80 80 re f\n';
    const page2Content = '0.1 0.75 0.25 rg 0 0 200 200 re f\n';
    return buildPdfFromObjects([
        // 1: page 1 content
        buildStreamObject('', encoder.encode(page1Content)),
        // 2: page 1
        '<< /Type /Page /Parent 8 0 R /MediaBox [0 0 200 200] /CropBox [20 20 180 180] /Resources << >> /Contents 1 0 R /Annots [5 0 R] >>',
        // 3: page 2 content
        buildStreamObject('', encoder.encode(page2Content)),
        // 4: annotation appearance Form XObject
        buildStreamObject('/Type /XObject /Subtype /Form /BBox [0 0 80 80] /Resources << >>', encoder.encode(annotAppearance)),
        // 5: annotation dict (id "5R")
        '<< /Type /Annot /Subtype /FreeText /Rect [60 60 140 140] /F 4 /AP << /N 4 0 R >> >>',
        // 6: page 2
        '<< /Type /Page /Parent 8 0 R /MediaBox [0 0 200 200] /Resources << >> /Contents 3 0 R >>',
        // 7: unused placeholder to keep root at end
        '<< /Type /ExtGState >>',
        // 8: pages
        '<< /Type /Pages /Kids [2 0 R 6 0 R] /Count 2 >>',
        // 9: catalog
        '<< /Type /Catalog /Pages 8 0 R >>',
    ]);
}

function buildPaddedAppearancePdfBase64(colorRgb: string, minRawBytes = 52_000): string {
    const encoder = new TextEncoder();
    const commentPad = `%${'A'.repeat(minRawBytes)}\n`;
    const formStream = `${commentPad}${colorRgb} rg 0 0 80 80 re f\n`;
    const pdf = buildPdfFromObjects([
        // 1: appearance Form XObject
        buildStreamObject('/Type /XObject /Subtype /Form /BBox [0 0 80 80] /Resources << >>', encoder.encode(formStream)),
        // 2: annotation carrying /AP /N
        '<< /Type /Annot /Subtype /FreeText /Rect [60 60 140 140] /F 4 /AP << /N 1 0 R >> >>',
        // 3: single page with /Annots [2 0 R]
        '<< /Type /Page /Parent 4 0 R /MediaBox [0 0 200 200] /Resources << >> /Annots [2 0 R] >>',
        // 4: pages
        '<< /Type /Pages /Kids [3 0 R] /Count 1 >>',
        // 5: catalog
        '<< /Type /Catalog /Pages 4 0 R >>',
    ]);
    return Buffer.from(pdf).toString('base64');
}

async function createDirectRangeWorkerHarness(
    pdfBytes: Uint8Array,
    maxRangeBytes: number,
    options?: {
        pageSessionIdleTimeoutMs?: number;
        highWaterPageSessionIdleTimeoutMs?: number;
        onRangeRequest?: (offset: number, length: number, rangeId: number) => Promise<Uint8Array<ArrayBuffer>> | Uint8Array<ArrayBuffer>;
    },
) {
    const { createRangePdfWorkerController } = await import('@app/platform/browser-api/rangePdf.worker');
    const rangeCalls: Array<{ offset: number; length: number }> = [];
    const tileResults = new Map<number, { resolve: (msg: Extract<TRangePdfWorkerToMainMessage, { type: 'tile-result' }>) => void }>();
    const cleanupResults = new Map<number, { resolve: () => void }>();
    let nextId = 1;

    const controller = createRangePdfWorkerController(
        (message) => {
            if (message.type === 'range-request') {
                rangeCalls.push({ offset: message.offset, length: message.length });
                void Promise.resolve()
                    .then(() =>
                        options?.onRangeRequest
                            ? options.onRangeRequest(message.offset, message.length, message.rangeId)
                            : pdfBytes.slice(message.offset, message.offset + message.length),
                    )
                    .then(
                        (data) => {
                            void controller.handleMessage({
                                type: 'range-result',
                                rangeId: message.rangeId,
                                ok: true,
                                data,
                            } satisfies TRangePdfMainToWorkerMessage);
                        },
                        (error: unknown) => {
                            const aborted = error instanceof Error && error.name === 'AbortError';
                            void controller.handleMessage({
                                type: 'range-result',
                                rangeId: message.rangeId,
                                ok: false,
                                aborted,
                                error: error instanceof Error ? error.message : String(error),
                            } satisfies TRangePdfMainToWorkerMessage);
                        },
                    );
                return;
            }
            if (message.type === 'tile-result') {
                const pending = tileResults.get(message.id);
                tileResults.delete(message.id);
                pending?.resolve(message);
                return;
            }
            if (message.type === 'cleanup-result') {
                const pending = cleanupResults.get(message.id);
                cleanupResults.delete(message.id);
                pending?.resolve();
            }
        },
        {
            pageSessionIdleTimeoutMs: options?.pageSessionIdleTimeoutMs,
            highWaterPageSessionIdleTimeoutMs: options?.highWaterPageSessionIdleTimeoutMs,
        },
    );

    await controller.handleMessage({
        type: 'init',
        length: pdfBytes.byteLength,
        maxRangeBytes,
    } satisfies TRangePdfMainToWorkerMessage);

    function sendTile(request: TPdfPageTileRequest): {
        id: number;
        processed: Promise<void>;
        promise: Promise<Extract<TRangePdfWorkerToMainMessage, { type: 'tile-result' }>>;
    } {
        const id = nextId;
        nextId += 1;
        const promise = new Promise<Extract<TRangePdfWorkerToMainMessage, { type: 'tile-result' }>>((resolve) => {
            tileResults.set(id, { resolve });
        });
        const processed = controller.handleMessage({ type: 'tile', id, request } satisfies TRangePdfMainToWorkerMessage);
        return { id, promise, processed };
    }

    function sendCleanup(): Promise<void> {
        const id = nextId;
        nextId += 1;
        const promise = new Promise<void>((resolve) => {
            cleanupResults.set(id, { resolve });
        });
        void controller.handleMessage({ type: 'cleanup', id } satisfies TRangePdfMainToWorkerMessage);
        return promise;
    }

    function sendCancel(id: number): void {
        void controller.handleMessage({ type: 'cancel', id } satisfies TRangePdfMainToWorkerMessage);
    }

    return {
        controller,
        rangeCalls,
        totalBytesRead: () => rangeCalls.reduce((sum, call) => sum + call.length, 0),
        sendTile,
        sendCleanup,
        sendCancel,
    };
}

async function renderFreshTileReference(pdfBytes: Uint8Array, request: TPdfPageTileRequest): Promise<Uint8Array<ArrayBuffer>> {
    const harness = await createDirectRangeWorkerHarness(pdfBytes, 256 * 1024);
    try {
        const reply = await harness.sendTile(request).promise;
        expect(reply.ok).toBe(true);
        if (!reply.ok) {
            throw new Error(reply.error);
        }
        return reply.pixels;
    } finally {
        harness.controller.dispose();
    }
}

describe('rangePdf.worker prepared Rust page session reuse', () => {
    beforeEach(() => {
        vi.resetModules();
        vi.unstubAllGlobals();
    });

    afterEach(() => {
        vi.doUnmock('@app/platform/browser-api/loadPdfTileWasm');
        vi.doUnmock('evb-pdf-rs');
        vi.unstubAllGlobals();
    });

    it('shares parsed ranges between a query and a tile only until the next document init', async () => {
        stubWasmFetchAndGlobals();
        const first = buildAnnotatedCroppedMultiPagePdf();
        const second = buildAnnotatedCroppedMultiPagePdf('0.9 0.25 0.15');
        expect(second.byteLength).toBe(first.byteLength);
        let source = first;
        const maxRangeBytes = 64 * 1024;
        const harness = await createDirectRangeWorkerHarness(first, maxRangeBytes, {
            onRangeRequest: (offset, length) => source.slice(offset, offset + length),
        });
        const request: TPdfPageTileRequest = {
            pageNumber: 1,
            width: 160,
            height: 160,
            matrix: [1, 0, 0, -1, -20, 180],
            opaque: true,
            intent: 'display',
        };
        try {
            await harness.controller.handleMessage({ type: 'query', id: 10, query: { kind: 'page', pageNumber: 1 } });
            const reads = harness.controller.getCacheStats();
            expect(reads?.fetchedRanges).toBeGreaterThan(0);
            const before = await harness.sendTile(request).promise;
            expect(before.ok).toBe(true);
            // The engine already holds this small document. No host reads, even from the JS block cache.
            expect(harness.controller.getCacheStats()).toEqual(reads);

            source = second;
            await harness.controller.handleMessage({ type: 'init', length: source.byteLength, maxRangeBytes });
            const after = await harness.sendTile(request).promise;
            expect(after.ok).toBe(true);
            if (before.ok && after.ok) {
                expect(Buffer.compare(before.pixels, after.pixels)).not.toBe(0);
                expect(Buffer.compare(after.pixels, await renderFreshTileReference(second, request))).toBe(0);
            }
            await harness.sendCleanup();
            expect(harness.controller.getPageSessionStats()).toMatchObject({ active: false, readerLinearMemoryBytes: 0 });
        } finally {
            harness.controller.dispose();
        }
    });

    it('reuses one prepared Rust page session across repeated 600 DPI translated subregions of a >1 MiB image page with zero extra range reads and exact pixels', async () => {
        stubWasmFetchAndGlobals();
        const largePdf = buildLargeImageLetterPdf(800, 800);
        expect(largePdf.byteLength).toBeGreaterThan(1_800_000);

        const createdWorkers: InMemoryRangePdfWorker[] = [];
        const { createRangePdfWorkerController } = await import('@app/platform/browser-api/rangePdf.worker');
        const { openRangePdfDocument } = await import('@app/platform/browser-api/openRangePdfDocument');

        vi.stubGlobal(
            'Worker',
            class MockWorker extends InMemoryRangePdfWorker {
                public constructor(url: string | URL, options?: WorkerOptions) {
                    super(url, options, async (postReply) => createRangePdfWorkerController(postReply));
                    createdWorkers.push(this);
                }
            },
        );

        const maxRangeBytes = 256 * 1024;
        const rangeCalls: Array<{ offset: number; length: number }> = [];
        const doc = await openRangePdfDocument({
            length: largePdf.byteLength,
            maxRangeBytes,
            signal: new AbortController().signal,
            async readRange(offset, length, signal) {
                signal.throwIfAborted();
                rangeCalls.push({ offset, length });
                return largePdf.slice(offset, offset + length);
            },
        });

        try {
            const page = await doc.getPage(1);
            const scale600Dpi = 600 / 72;
            const viewport = page.getViewport({ scale: scale600Dpi });
            const tileOffsets = [
                { x: 0, y: 0, w: 1024, h: 1024 },
                { x: 1024, y: 0, w: 1024, h: 1024 },
                { x: 2048, y: 0, w: 1024, h: 1024 },
                { x: 0, y: 1024, w: 1024, h: 1024 },
                { x: 1024, y: 1024, w: 1024, h: 1024 },
                { x: 4096, y: 5120, w: 1004, h: 1024 },
            ];

            const renderedTiles: Array<{ spec: (typeof tileOffsets)[number]; pixels: Uint8Array; elapsedMs: number }> = [];
            let callsAfterFirstTile = 0;
            let bytesAfterFirstTile = 0;

            for (let index = 0; index < tileOffsets.length; index += 1) {
                const spec = tileOffsets[index]!;
                const { context, puts } = createMockCanvasContext(spec.w, spec.h);
                const startedAt = performance.now();
                await page.render({
                    canvas: null,
                    canvasContext: context,
                    viewport,
                    transform: [1, 0, 0, 1, -spec.x, -spec.y],
                    annotations: 'include',
                    intent: 'display',
                }).promise;
                const elapsedMs = performance.now() - startedAt;

                expect(puts).toHaveLength(1);
                const pixels = new Uint8Array(puts[0]!.data.buffer, puts[0]!.data.byteOffset, puts[0]!.data.byteLength);
                renderedTiles.push({ spec, pixels, elapsedMs });

                if (index === 0) {
                    callsAfterFirstTile = rangeCalls.length;
                    bytesAfterFirstTile = rangeCalls.reduce((sum, call) => sum + call.length, 0);
                    expect(bytesAfterFirstTile).toBeGreaterThan(1_800_000);
                }
            }

            // Tiles 2..6 MUST perform zero extra range reads and zero extra range bytes.
            const totalCalls = rangeCalls.length;
            const totalBytes = rangeCalls.reduce((sum, call) => sum + call.length, 0);
            expect(totalCalls).toBe(callsAfterFirstTile);
            expect(totalBytes).toBe(bytesAfterFirstTile);
            // Total bytes stays ~1x the PDF size instead of 6x (~11.5 MiB).
            expect(totalBytes).toBeLessThan(largePdf.byteLength * 1.25);

            const sessionStats = createdWorkers[0]!.getPageSessionStats();
            expect(sessionStats).not.toBeNull();
            expect(sessionStats!.active).toBe(true);
            expect(sessionStats!.pageNumber).toBe(1);
            expect(sessionStats!.opens).toBe(1);
            expect(sessionStats!.misses).toBe(1);
            expect(sessionStats!.hits).toBe(tileOffsets.length - 1);
            expect(sessionStats!.linearMemoryBytes).toBeGreaterThan(0);

            // Different tiles must carry distinct image content and match fresh calls byte-for-byte.
            expect(Buffer.compare(renderedTiles[0]!.pixels, renderedTiles[1]!.pixels)).not.toBe(0);
            for (const idx of [0, 1, 4, 5]) {
                const { spec, pixels } = renderedTiles[idx]!;
                const fresh = await renderFreshTileReference(largePdf, {
                    pageNumber: 1,
                    width: spec.w,
                    height: spec.h,
                    matrix: [
                        viewport.transform[0]!,
                        viewport.transform[1]!,
                        viewport.transform[2]!,
                        viewport.transform[3]!,
                        viewport.transform[4]! - spec.x,
                        viewport.transform[5]! - spec.y,
                    ],
                    opaque: true,
                    intent: 'display',
                });
                expect(Buffer.compare(pixels, fresh)).toBe(0);
            }

            await doc.cleanup();
            const afterCleanup = createdWorkers[0]!.getPageSessionStats();
            expect(afterCleanup!.active).toBe(false);
            expect(afterCleanup!.linearMemoryBytes).toBe(0);
            expect(afterCleanup!.disposes).toBe(1);
        } finally {
            await doc.loadingTask.destroy();
        }
        expect(createdWorkers[0]!.terminated).toBe(true);
    });

    it('re-evaluates optional content when only layer intent or policy changes between tiles', async () => {
        stubWasmFetchAndGlobals();
        const pdf = new Uint8Array(readFileSync(resolve('tests/fixtures/pdf-raster/policy.pdf')));
        const harness = await createDirectRangeWorkerHarness(pdf, 64 * 1024);
        const white = [255, 255, 255, 255];
        const blue = [0, 0, 255, 255];
        try {
            for (const [layerPolicy, layerIntent, expected] of [
                ['intent-usage', 'display', white],
                ['intent-usage', 'print', blue],
                ['intent-usage', 'display', white],
                ['pdf-default', 'display', blue],
                ['intent-usage', 'display', white],
            ] as const) {
                const response = await harness.sendTile({
                    pageNumber: 1,
                    width: 100,
                    height: 40,
                    matrix: [1, 0, 0, -1, 0, 40],
                    opaque: true,
                    intent: 'none',
                    layerPolicy,
                    layerIntent,
                }).promise;
                if (!response.ok) {
                    throw new Error(response.error);
                }
                const offset = (30 * 100 + 10) * 4;
                expect(Array.from(response.pixels.subarray(offset, offset + 4))).toEqual(expected);
            }
        } finally {
            harness.controller.dispose();
        }
    });

    it('keys sessions by pageNumber and exact encoded slice options independent of matrix/size/backdrop, including >64 KiB edits digest', async () => {
        stubWasmFetchAndGlobals();
        const annotatedPdf = buildAnnotatedCroppedMultiPagePdf();
        const harness = await createDirectRangeWorkerHarness(annotatedPdf, 64 * 1024);

        try {
            const viewMatrix: TPdfPageTileRequest['matrix'] = [1, 0, 0, -1, -20, 180];
            const mediaMatrix: TPdfPageTileRequest['matrix'] = [1, 0, 0, -1, 0, 200];

            // 1. Open page 1 with box='view', intent='display', opaque=true.
            const req1: TPdfPageTileRequest = {
                pageNumber: 1,
                width: 160,
                height: 160,
                matrix: viewMatrix,
                opaque: true,
                intent: 'display',
                box: 'view',
            };
            const res1 = await harness.sendTile(req1).promise;
            expect(res1.ok).toBe(true);
            const callsAfter1 = harness.rangeCalls.length;
            expect(harness.controller.getPageSessionStats()).toMatchObject({
                active: true,
                pageNumber: 1,
                opens: 1,
                misses: 1,
                hits: 0,
                disposes: 0,
            });

            // 2. Same page + slice options with different matrix, size, and opaque=false -> cache HIT, 0 extra reads.
            const req2: TPdfPageTileRequest = {
                pageNumber: 1,
                width: 80,
                height: 60,
                matrix: [1, 0, 0, -1, -40, 160],
                opaque: false,
                intent: 'display',
                box: 'view',
            };
            const res2 = await harness.sendTile(req2).promise;
            expect(res2.ok).toBe(true);
            expect(harness.rangeCalls.length).toBe(callsAfter1);
            expect(harness.controller.getPageSessionStats()).toMatchObject({ opens: 1, hits: 1, disposes: 0 });
            if (res2.ok) {
                expect(Buffer.compare(res2.pixels, await renderFreshTileReference(annotatedPdf, req2))).toBe(0);
            }

            // 3. Changing box ('view' -> 'media') triggers fresh admission and changes rendered pixels.
            const req3: TPdfPageTileRequest = {
                pageNumber: 1,
                width: 160,
                height: 160,
                matrix: mediaMatrix,
                opaque: true,
                intent: 'display',
                box: 'media',
            };
            const res3 = await harness.sendTile(req3).promise;
            expect(res3.ok).toBe(true);
            expect(harness.controller.getPageSessionStats()).toMatchObject({ opens: 2, misses: 2, disposes: 1 });
            if (res1.ok && res3.ok) {
                expect(Buffer.compare(res1.pixels, res3.pixels)).not.toBe(0);
                expect(Buffer.compare(res3.pixels, await renderFreshTileReference(annotatedPdf, req3))).toBe(0);
            }

            // 4. Changing intent ('display' -> 'none') hides the annotation and triggers fresh admission.
            const req4: TPdfPageTileRequest = { ...req1, intent: 'none' };
            const res4 = await harness.sendTile(req4).promise;
            expect(res4.ok).toBe(true);
            expect(harness.controller.getPageSessionStats()).toMatchObject({ opens: 3, misses: 3, disposes: 2 });
            if (res1.ok && res4.ok) {
                expect(Buffer.compare(res1.pixels, res4.pixels)).not.toBe(0);
                expect(Buffer.compare(res4.pixels, await renderFreshTileReference(annotatedPdf, req4))).toBe(0);
            }

            // 5. Changing hiddenAnnotationIds triggers fresh admission and matches fresh call.
            const req5: TPdfPageTileRequest = { ...req1, hiddenAnnotationIds: ['5R'] };
            const res5 = await harness.sendTile(req5).promise;
            expect(res5.ok).toBe(true);
            expect(harness.controller.getPageSessionStats()).toMatchObject({ opens: 4, misses: 4, disposes: 3 });
            if (res4.ok && res5.ok) {
                expect(Buffer.compare(res5.pixels, res4.pixels)).toBe(0);
            }

            // 6. Changing annotationId isolates the annotation and triggers fresh admission.
            const req6: TPdfPageTileRequest = { ...req1, annotationId: '5R' };
            const res6 = await harness.sendTile(req6).promise;
            expect(res6.ok).toBe(true);
            expect(harness.controller.getPageSessionStats()).toMatchObject({ opens: 5, misses: 5, disposes: 4 });
            if (res1.ok && res6.ok) {
                expect(Buffer.compare(res6.pixels, res1.pixels)).not.toBe(0);
                expect(Buffer.compare(res6.pixels, await renderFreshTileReference(annotatedPdf, req6))).toBe(0);
            }

            // 7. Switching pageNumber (1 -> 2) disposes page 1 session and renders page 2.
            const req7: TPdfPageTileRequest = {
                pageNumber: 2,
                width: 64,
                height: 64,
                matrix: [1, 0, 0, -1, 0, 200],
                opaque: true,
                intent: 'display',
            };
            const res7 = await harness.sendTile(req7).promise;
            expect(res7.ok).toBe(true);
            expect(harness.controller.getPageSessionStats()).toMatchObject({
                active: true,
                pageNumber: 2,
                opens: 6,
                misses: 6,
                disposes: 5,
            });
            if (res7.ok) {
                expect(Buffer.compare(res7.pixels, await renderFreshTileReference(annotatedPdf, req7))).toBe(0);
            }

            // 8. Large (>64 KiB) edits payload uses SHA-256 digest keying: hits on repeat, misses when edit changes.
            const editDocA = buildPaddedAppearancePdfBase64('0.9 0.5 0.0', 52_000);
            const editDocB = buildPaddedAppearancePdfBase64('0.6 0.1 0.9', 52_000);
            expect(editDocA.length).toBeGreaterThan(64 * 1024);

            const req8a: TPdfPageTileRequest = {
                ...req1,
                edits: {
                    documents: [editDocA],
                    entries: [{ action: 'replace', id: '5R', appearanceDocument: 0, appearanceIndex: 0 }],
                },
            };
            const res8a = await harness.sendTile(req8a).promise;
            expect(res8a.ok).toBe(true);
            const callsAfter8a = harness.rangeCalls.length;
            expect(harness.controller.getPageSessionStats()).toMatchObject({ opens: 7, misses: 7, disposes: 6 });

            const req8b: TPdfPageTileRequest = {
                ...req8a,
                width: 80,
                height: 80,
                matrix: [1, 0, 0, -1, -40, 160],
            };
            const res8b = await harness.sendTile(req8b).promise;
            expect(res8b.ok).toBe(true);
            expect(harness.rangeCalls.length).toBe(callsAfter8a);
            expect(harness.controller.getPageSessionStats()).toMatchObject({ opens: 7, hits: 2 });

            const req8c: TPdfPageTileRequest = {
                ...req1,
                edits: {
                    documents: [editDocB],
                    entries: [{ action: 'replace', id: '5R', appearanceDocument: 0, appearanceIndex: 0 }],
                },
            };
            const res8c = await harness.sendTile(req8c).promise;
            expect(res8c.ok).toBe(true);
            expect(harness.controller.getPageSessionStats()).toMatchObject({ opens: 8, misses: 8, disposes: 7 });
            if (res8a.ok && res8c.ok) {
                expect(Buffer.compare(res8a.pixels, res8c.pixels)).not.toBe(0);
                expect(Buffer.compare(res8c.pixels, await renderFreshTileReference(annotatedPdf, req8c))).toBe(0);
            }
        } finally {
            harness.controller.dispose();
        }
        expect(harness.controller.getPageSessionStats()).toMatchObject({ active: false, linearMemoryBytes: 0 });
    });

    it('disposes prepared sessions on cleanup, idle expiration, per-tile cancel/expired load, and recovers after WASM trap', async () => {
        stubWasmFetchAndGlobals();
        const pdf = buildAnnotatedCroppedMultiPagePdf();
        const baseReq: TPdfPageTileRequest = {
            pageNumber: 1,
            width: 64,
            height: 64,
            matrix: [1, 0, 0, -1, -20, 180],
            opaque: true,
            intent: 'display',
            box: 'view',
        };

        // 1. Idle expiration disposes the retained session deterministically and next tile re-opens cleanly.
        const idleHarness = await createDirectRangeWorkerHarness(pdf, 64 * 1024, { pageSessionIdleTimeoutMs: 25 });
        vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] });
        try {
            const first = await idleHarness.sendTile(baseReq).promise;
            expect(first.ok).toBe(true);
            expect(idleHarness.controller.getPageSessionStats()).toMatchObject({ active: true, opens: 1, disposes: 0 });

            vi.advanceTimersByTime(24);
            expect(idleHarness.controller.getPageSessionStats()).toMatchObject({ active: true, disposes: 0 });
            vi.advanceTimersByTime(1);
            expect(idleHarness.controller.getPageSessionStats()).toMatchObject({
                active: false,
                linearMemoryBytes: 0,
                disposes: 1,
            });

            const second = await idleHarness.sendTile(baseReq).promise;
            expect(second.ok).toBe(true);
            expect(idleHarness.controller.getPageSessionStats()).toMatchObject({ active: true, opens: 2 });
            if (first.ok && second.ok) {
                expect(Buffer.compare(first.pixels, second.pixels)).toBe(0);
            }

            await idleHarness.sendCleanup();
            expect(idleHarness.controller.getPageSessionStats()).toMatchObject({
                active: false,
                linearMemoryBytes: 0,
                disposes: 2,
            });
        } finally {
            idleHarness.controller.dispose();
            vi.useRealTimers();
        }

        // 2. Per-tile cancellation mid-load aborts only that tile without installing a session or breaking the worker.
        const rangeStarted = Promise.withResolvers<void>();
        const pendingRange = Promise.withResolvers<Uint8Array<ArrayBuffer>>();
        let holdFirstRange = true;
        const cancelHarness = await createDirectRangeWorkerHarness(pdf, 4096, {
            onRangeRequest(offset, length) {
                if (holdFirstRange) {
                    holdFirstRange = false;
                    rangeStarted.resolve();
                    return pendingRange.promise;
                }
                return pdf.slice(offset, offset + length);
            },
        });
        try {
            const cancelled = cancelHarness.sendTile(baseReq);
            await rangeStarted.promise;
            cancelHarness.sendCancel(cancelled.id);
            pendingRange.reject(new DOMException('tile aborted', 'AbortError'));
            const cancelledReply = await cancelled.promise;
            expect(cancelledReply.ok).toBe(false);
            if (!cancelledReply.ok) {
                expect(cancelledReply.aborted).toBe(true);
            }
            expect(cancelHarness.controller.getPageSessionStats()).toMatchObject({
                active: false,
                opens: 0,
                expiredLoads: 1,
            });

            // Worker remains healthy and renders subsequent tiles cleanly.
            const recovered = await cancelHarness.sendTile(baseReq).promise;
            expect(recovered.ok).toBe(true);
            expect(cancelHarness.controller.getPageSessionStats()).toMatchObject({ active: true, opens: 1 });
        } finally {
            cancelHarness.controller.dispose();
        }

        // 3. Disposing the worker while an async load (loadPdfTileWasm) is in flight expires the load cleanly.
        const tileLoadStarted = Promise.withResolvers<void>();
        const tileModule = Promise.withResolvers<WebAssembly.Module>();
        const realTileModule = new WebAssembly.Module(TILE_WASM_BYTES);
        vi.resetModules();
        stubWasmFetchAndGlobals();
        vi.doMock('@app/platform/browser-api/loadPdfTileWasm', () => ({
            loadPdfTileWasm() {
                tileLoadStarted.resolve();
                return tileModule.promise;
            },
        }));
        const expiredHarness = await createDirectRangeWorkerHarness(pdf, 64 * 1024);
        const pendingTile = expiredHarness.sendTile(baseReq);
        await tileLoadStarted.promise;
        expiredHarness.controller.dispose();
        tileModule.resolve(realTileModule);
        await pendingTile.processed;
        expect(expiredHarness.controller.getPageSessionStats()).toMatchObject({
            active: false,
            opens: 0,
            expiredLoads: 1,
        });
        expect(pendingTile.id).toBe(1);
        vi.doUnmock('@app/platform/browser-api/loadPdfTileWasm');

        // 4. WASM trap during render on a retained session disposes the session and recovers on the next tile.
        vi.resetModules();
        stubWasmFetchAndGlobals();
        let renderCalls = 0;
        vi.doMock('evb-pdf-rs', async (importOriginal) => {
            const actual = await importOriginal<typeof import('evb-pdf-rs')>();
            return {
                ...actual,
                openPdfPageTileSession(module: WebAssembly.Module, slice: Uint8Array) {
                    const realSession = actual.openPdfPageTileSession(module, slice);
                    return {
                        render(request: Parameters<typeof realSession.render>[0]) {
                            renderCalls += 1;
                            if (renderCalls === 2) {
                                realSession.close();
                                throw new NativeWebAssembly.RuntimeError('synthetic tile OOM trap');
                            }
                            return realSession.render(request);
                        },
                        close: () => realSession.close(),
                        get memory() {
                            return realSession.memory;
                        },
                        get closed() {
                            return realSession.closed;
                        },
                    };
                },
            };
        });

        const trapHarness = await createDirectRangeWorkerHarness(pdf, 64 * 1024);
        try {
            const ok1 = await trapHarness.sendTile(baseReq).promise;
            expect(ok1.ok).toBe(true);
            expect(trapHarness.controller.getPageSessionStats()).toMatchObject({ active: true, opens: 1, disposes: 0 });

            // 2nd render hits the retained session and traps -> session disposed, code === 'too-large'.
            const trapped = await trapHarness.sendTile({ ...baseReq, width: 32, height: 32 }).promise;
            expect(trapped.ok).toBe(false);
            if (!trapped.ok) {
                expect(trapped.code).toBe('too-large');
            }
            expect(trapHarness.controller.getPageSessionStats()).toMatchObject({
                active: false,
                linearMemoryBytes: 0,
                opens: 1,
                hits: 1,
                disposes: 1,
            });

            // 3rd render re-opens a fresh session and produces exact pixels.
            const ok3 = await trapHarness.sendTile(baseReq).promise;
            expect(ok3.ok).toBe(true);
            expect(trapHarness.controller.getPageSessionStats()).toMatchObject({
                active: true,
                opens: 2,
                misses: 2,
            });
            if (ok1.ok && ok3.ok) {
                expect(Buffer.compare(ok1.pixels, ok3.pixels)).toBe(0);
            }
        } finally {
            trapHarness.controller.dispose();
        }
    });

    it.each([
        { imgH: 3072, retainReader: true },
        { imgH: 8704, retainReader: false },
    ])(
        'bounds reader WASM memory for a 2048×$imgH image and releases tile sessions on cleanup without evicting the xref cache',
        async ({ imgH, retainReader }) => {
            stubWasmFetchAndGlobals();
            const createdWorkers: InMemoryRangePdfWorker[] = [];
            const { createRangePdfWorkerController } = await import('@app/platform/browser-api/rangePdf.worker');
            const { openRangePdfDocument } = await import('@app/platform/browser-api/openRangePdfDocument');

            vi.stubGlobal(
                'Worker',
                class MockWorker extends InMemoryRangePdfWorker {
                    public constructor(url: string | URL, options?: WorkerOptions) {
                        super(url, options, async (postReply) => createRangePdfWorkerController(postReply));
                        createdWorkers.push(this);
                    }
                },
            );

            // Framing an 18 MiB image fits under the 48 MiB retention ceiling.
            // A 51 MiB image stays under the 64 MiB slice bound while exceeding the 48 MiB retention ceiling.
            const imgW = 2048;
            const rawRgb = new Uint8Array(imgW * imgH * 3);
            rawRgb.fill(0x7a);
            const enc = new TextEncoder();
            const chunks: Uint8Array[] = [enc.encode('%PDF-1.7\n')];
            let pos = chunks[0]!.byteLength;
            const offsets = [0];
            const pushObj = (idx: number, parts: Uint8Array[]) => {
                offsets.push(pos);
                const head = enc.encode(`${idx} 0 obj\n`);
                const tail = enc.encode('\nendobj\n');
                chunks.push(head, ...parts, tail);
                pos += head.byteLength + tail.byteLength + parts.reduce((sum, p) => sum + p.byteLength, 0);
            };
            pushObj(1, [enc.encode('<< /Type /Pages /Kids [3 0 R 6 0 R] /Count 2 >>')]);
            pushObj(2, [enc.encode('<< /Type /Catalog /Pages 1 0 R >>')]);
            pushObj(3, [
                enc.encode(
                    '<< /Type /Page /Parent 1 0 R /MediaBox [0 0 200 200] /Resources << /XObject << /Im0 4 0 R >> >> /Contents 5 0 R >>',
                ),
            ]);
            pushObj(4, [
                enc.encode(
                    `<< /Type /XObject /Subtype /Image /Width ${imgW} /Height ${imgH} /ColorSpace /DeviceRGB /BitsPerComponent 8 /Length ${rawRgb.byteLength} >>\nstream\n`,
                ),
                rawRgb,
                enc.encode('\nendstream'),
            ]);
            pushObj(5, [enc.encode('<< /Length 25 >>\nstream\nq 200 0 0 200 0 0 cm /Im0 Do Q\nendstream')]);
            pushObj(6, [enc.encode('<< /Type /Page /Parent 1 0 R /MediaBox [0 0 200 200] /Resources << >> /Contents 7 0 R >>')]);
            pushObj(7, [enc.encode('<< /Length 25 >>\nstream\n0.2 0.6 0.8 rg 0 0 200 200 re f\nendstream')]);
            const xrefPos = pos;
            let xref = `xref\n0 ${offsets.length}\n0000000000 65535 f \n`;
            for (let i = 1; i < offsets.length; i += 1) {
                xref += `${String(offsets[i]).padStart(10, '0')} 00000 n \n`;
            }
            xref += `trailer\n<< /Size ${offsets.length} /Root 2 0 R >>\nstartxref\n${xrefPos}\n%%EOF\n`;
            chunks.push(enc.encode(xref));
            const totalLen = chunks.reduce((sum, c) => sum + c.byteLength, 0);
            const largeTwoPagePdf = new Uint8Array(totalLen);
            let cursor = 0;
            for (const chunk of chunks) {
                largeTwoPagePdf.set(chunk, cursor);
                cursor += chunk.byteLength;
            }

            const doc = await openRangePdfDocument({
                length: largeTwoPagePdf.byteLength,
                maxRangeBytes: 1024 * 1024,
                signal: new AbortController().signal,
                workerUrl: './rangePdf.worker.js',
                async readRange(offset, length, signal) {
                    signal.throwIfAborted();
                    return largeTwoPagePdf.slice(offset, offset + length);
                },
            });
            try {
                const page1 = await doc.getPage(1);
                const vp1 = page1.getViewport({ scale: 0.5 });
                const { context: ctx1 } = createMockCanvasContext(100, 100);
                await page1.render({ canvas: null, canvasContext: ctx1, viewport: vp1 }).promise;

                const afterRender = createdWorkers[0]!.getPageSessionStats()!;
                expect(afterRender.active).toBe(true);
                expect(afterRender.pageNumber).toBe(1);
                expect(afterRender.linearMemoryBytes).toBeGreaterThan(0);

                const cacheBeforePageCleanup = createdWorkers[0]!.getCacheStats()!;
                expect(cacheBeforePageCleanup.cachedBlocks).toBeGreaterThan(0);

                // page.cleanup() must release the page tile session immediately while preserving the 1 MiB xref cache.
                page1.cleanup();
                await vi.waitFor(() => expect(createdWorkers[0]!.getPageSessionStats()!.active).toBe(false));
                const afterPageCleanup = createdWorkers[0]!.getPageSessionStats()!;
                expect(afterPageCleanup.active).toBe(false);
                expect(afterPageCleanup.linearMemoryBytes).toBe(0);
                expect(afterPageCleanup.disposes).toBe(1);
                if (retainReader) {
                    expect(afterRender.readerLinearMemoryBytes).toBeGreaterThan(0);
                    expect(afterRender.readerLinearMemoryBytes).toBeLessThanOrEqual(48 * 1024 * 1024);
                } else {
                    expect(afterRender.readerLinearMemoryBytes).toBe(0);
                }
                expect(createdWorkers[0]!.getCacheStats()!.cachedBlocks).toBe(cacheBeforePageCleanup.cachedBlocks);

                // The retained engine can serve page 2 directly. After a high-water discard,
                // the JS block cache still serves the xref without fetching the source again.
                const page2 = await doc.getPage(2);
                const { context: ctx2 } = createMockCanvasContext(64, 64);
                await page2.render({ canvas: null, canvasContext: ctx2, viewport: page2.getViewport({ scale: 0.32 }) }).promise;
                const afterPage2 = createdWorkers[0]!.getCacheStats()!;
                expect(afterPage2.fetchedRanges).toBe(cacheBeforePageCleanup.fetchedRanges);
                if (retainReader) {
                    expect(afterPage2.cacheHits).toBe(cacheBeforePageCleanup.cacheHits);
                } else {
                    expect(afterPage2.cacheHits).toBeGreaterThan(cacheBeforePageCleanup.cacheHits);
                }
                expect(createdWorkers[0]!.getPageSessionStats()!.pageNumber).toBe(2);
                page2.cleanup();
            } finally {
                await doc.loadingTask.destroy();
            }
        },
    );

    it('reads compact page-label ranges over the JSPI range worker on a 100,001-page sparse PDF without whole-file reads', async () => {
        stubWasmFetchAndGlobals();
        const { createRangePdfWorkerController } = await import('@app/platform/browser-api/rangePdf.worker');
        const { openRangePdfDocument } = await import('@app/platform/browser-api/openRangePdfDocument');

        vi.stubGlobal(
            'Worker',
            class MockWorker extends InMemoryRangePdfWorker {
                public constructor(url: string | URL, options?: WorkerOptions) {
                    super(url, options, async (postReply) => createRangePdfWorkerController(postReply));
                }
            },
        );

        const padding = 'X'.repeat(512 * 1024);
        const objects = [
            '<< /Type /Catalog /Pages 2 0 R /PageLabels << /Nums [0 << /P (i) >> 1 << /P (ii) >> 100000 << /S /D /P (Appendix ) /St 1 >>] >> >>',
            '<< /Type /Pages /Count 100001 /Kids [3 0 R] >>',
            '<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] >>',
            `<< /Length ${padding.length} >>\nstream\n${padding}\nendstream`,
        ];
        const parts: string[] = ['%PDF-1.7\n'];
        const offsets: number[] = [0];
        let byteOffset = parts[0]!.length;
        for (let i = 0; i < objects.length; i += 1) {
            offsets.push(byteOffset);
            const entry = `${i + 1} 0 obj\n${objects[i]}\nendobj\n`;
            parts.push(entry);
            byteOffset += entry.length;
        }
        const xrefOffset = byteOffset;
        parts.push(`xref\n0 ${objects.length + 1}\n0000000000 65535 f \n`);
        for (let i = 1; i <= objects.length; i += 1) {
            parts.push(`${String(offsets[i]).padStart(10, '0')} 00000 n \n`);
        }
        parts.push(`trailer\n<< /Size ${objects.length + 1} /Root 1 0 R >>\nstartxref\n${xrefOffset}\n%%EOF\n`);
        const sparsePdf = new TextEncoder().encode(parts.join(''));

        const rangeCalls: Array<{ offset: number; length: number }> = [];
        const doc = await openRangePdfDocument({
            length: sparsePdf.byteLength,
            maxRangeBytes: 16_384,
            signal: new AbortController().signal,
            workerUrl: './rangePdf.worker.js',
            async readRange(offset, length, signal) {
                signal.throwIfAborted();
                rangeCalls.push({ offset, length });
                return sparsePdf.slice(offset, offset + length);
            },
        });
        try {
            expect(doc.numPages).toBe(100_001);
            const ranges = await doc.getPageLabelRanges?.();
            expect(ranges).toEqual([
                { startPage: 1, style: null, prefix: 'i', startNumber: 1 },
                { startPage: 2, style: null, prefix: 'ii', startNumber: 1 },
                { startPage: 100_001, style: 'D', prefix: 'Appendix ', startNumber: 1 },
            ]);
            const totalRead = rangeCalls.reduce((sum, call) => sum + call.length, 0);
            expect(totalRead).toBeLessThan(sparsePdf.byteLength / 2);
        } finally {
            await doc.loadingTask.destroy();
        }
    });
});
