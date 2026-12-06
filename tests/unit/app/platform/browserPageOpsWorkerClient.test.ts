import {wasmJobTelemetryRing} from '@wasm-runtime/wasmJobTelemetry';
import {Window} from 'happy-dom';
import {getBrowserPageOpsWorkerRequestId} from '@contracts/browserPageOpsWorker';
import {PDF_OCR_TEXT_VISIBILITY_FORMAT, PDF_OCR_TEXT_VISIBILITY_SCHEMA_VERSION} from '@contracts/pdfOcrTextVisibility';
import {normalizePdfNativeTextBoxAppearanceRequest} from '@contracts/nativePdfMutations';
import {afterEach, beforeEach, describe, expect, it, onTestFinished, vi} from 'vitest';
import {effectScope, ref} from 'vue';
import {runBrowserPageOpsWorkerRequest} from '@app/platform/browser-api/browserPageOpsWorkerClient';
import {browserHeavyWorkerAdmission} from '@app/platform/browser-api/browserWorkerAdmission';
import {WASM_REQUEST_ALLOCATION_ABI_VERSION} from '@contracts/getCheckedWasmMemoryView';
import {cast} from '@tests/helpers/cast';
import {requireDocumentRef} from '@contracts/documentRef';
import {useWorkspacePrint} from '@app/modules/workspace-shell/composables/useWorkspacePrint';

const failureReceipt = vi.hoisted(() => ({
    eventId: '0123456789abcdef0123456789abcdef',
    code: 'RENDERER_PDF_PAGE_OPERATION_FAILED',
    occurredAt: 1,
    severity: 'error',
}));
const failureReporter = vi.hoisted(() => ({capture: vi.fn(() => failureReceipt)}));

function appearanceRequest() {
    return normalizePdfNativeTextBoxAppearanceRequest({
        page: {
            view: [0, 0, 200, 100],
            rotation: 0,
            userUnit: 1,
        },
        textBoxes: [
            {
                textBox: {
                    stableKey: 'worker-text-box',
                    pageIndex: 0,
                    text: 'Text',
                    rect: [10, 40, 130, 70],
                    rotation: 0,
                    fontSize: 12,
                    color: [0, 0, 0],
                },
            },
        ],
    });
}

vi.mock('@app/utils/failureReporter', () => ({captureRendererFailure: failureReporter.capture}));
// A test can hold the browser yield that page operations take before they start.
const browserYield = vi.hoisted(() => ({held: null as Promise<unknown> | null}));
vi.mock('@app/utils/yieldToBrowser', () => ({
    yieldToBrowser: async () => {
        await browserYield.held;
    },
}));

class FakeWorker {
    public static lastInstance: FakeWorker | null = null;
    public static instances: FakeWorker[] = [];
    public static autoRespond = true;
    public static onPostMessage: ((worker: FakeWorker) => void) | null = null;

    public readonly postMessageCalls: Array<{
        message: unknown;
        transfer: Transferable[];
    }> = [];
    public terminated = false;

    private readonly messageHandlers = new Set<(event: MessageEvent) => void>();
    private readonly errorHandlers = new Set<(event: ErrorEvent) => void>();

    public constructor() {
        FakeWorker.lastInstance = this;
        FakeWorker.instances.push(this);
    }

    public addEventListener(type: string, handler: EventListenerOrEventListenerObject | null) {
        if (typeof handler !== 'function') {
            return;
        }
        if (type === 'message') {
            this.messageHandlers.add(handler as (event: MessageEvent) => void);
        } else if (type === 'error') {
            this.errorHandlers.add(handler as (event: ErrorEvent) => void);
        }
    }

    public removeEventListener(type: string, handler: EventListenerOrEventListenerObject | null) {
        if (typeof handler !== 'function') {
            return;
        }
        if (type === 'message') {
            this.messageHandlers.delete(handler as (event: MessageEvent) => void);
        } else if (type === 'error') {
            this.errorHandlers.delete(handler as (event: ErrorEvent) => void);
        }
    }

    public postMessage(message: unknown, transfer: Transferable[] = []) {
        this.postMessageCalls.push({
            message: structuredClone(message, {transfer}),
            transfer,
        });
        FakeWorker.onPostMessage?.(this);
        if (!FakeWorker.autoRespond) {
            return;
        }
        const request = message as {
            id?: number;
            type: string;
        };
        if (typeof request.id !== 'number') {
            return;
        }
        const requestId = request.id;
        queueMicrotask(() =>
            this.dispatchMessage({
                id: requestId,
                type: request.type,
                ok: true,
                data:
                    request.type === 'decrypt'
                        ? {
                              format: 'evb-pdf-decrypt',
                              schemaVersion: 1,
                              outcome: 'opened',
                              wasEncrypted: false,
                              revision: null,
                          }
                        : request.type === 'printAppearances'
                          ? {
                                data: new Uint8Array(0),
                                pageCount: 1,
                                report: {
                                    omittedAnnotationCount: 0,
                                    warnings: [],
                                },
                            }
                          : {
                                data: new Uint8Array([2]),
                                pageCount: 1,
                            },
            }),
        );
    }

    public dispatchMessage(data: unknown) {
        const event = {data} as MessageEvent;
        this.messageHandlers.forEach((handler) => handler(event));
    }

    public dispatchError(error: Error) {
        const event = {
            error,
            message: error.message,
        } as ErrorEvent;
        this.errorHandlers.forEach((handler) => handler(event));
    }

    public terminate() {
        this.terminated = true;
    }
}

/** An exact P6 page raster as `renderScanCleanupRasterFile` writes and reports it. */
function framedP6Raster(width: number, height: number) {
    const header = new TextEncoder().encode(`P6\n${String(width)} ${String(height)}\n255\n`);
    const data = new Uint8Array(header.byteLength + width * height * 3);
    data.set(header);
    for (let index = header.byteLength; index < data.byteLength; index += 1) {
        data[index] = (index * 17) & 0xff;
    }
    return {
        data,
        report: {
            status: 'rendered' as const,
            format: 'ppm' as const,
            width,
            height,
            compatibility: 'exact' as const,
            byteLength: data.byteLength,
        },
    };
}

function workerRequestId(worker: FakeWorker) {
    const id = getBrowserPageOpsWorkerRequestId(worker.postMessageCalls.at(-1)?.message);
    if (id === null) {
        throw new Error('Worker request has no protocol id');
    }
    return id;
}

function createParseResponse(worker: FakeWorker, data: Uint8Array) {
    const id = workerRequestId(worker);
    return {
        id,
        type: 'parseAnnotations',
        ok: true,
        data: {data},
    };
}

describe('browserPageOpsWorkerClient', () => {
    beforeEach(() => {
        vi.useFakeTimers();
        vi.unstubAllGlobals();
        FakeWorker.lastInstance = null;
        FakeWorker.instances = [];
        FakeWorker.autoRespond = true;
        FakeWorker.onPostMessage = null;
        failureReporter.capture.mockClear();
        browserYield.held = null;
        vi.stubGlobal('window', {});
        vi.stubGlobal('Worker', FakeWorker);
    });

    afterEach(async () => {
        await vi.runOnlyPendingTimersAsync();
        vi.useRealTimers();
        vi.unstubAllGlobals();
    });

    it.each([true, false])('classifies a typed PageOps failure with trapped=%s without changing its data', async (trapped) => {
        wasmJobTelemetryRing.clear();
        FakeWorker.autoRespond = false;
        const data = {status: 'failed', error: {code: trapped ? 'panic' : 'corrupt-xref', message: 'private source'}};
        const trap = trapped ? {functionIndex: 2, moduleOffset: 64} : null;
        FakeWorker.onPostMessage = (worker) => {
            worker.dispatchMessage({
                id: workerRequestId(worker),
                type: 'pageStructure',
                ok: true,
                data,
                telemetry: {phases: {executeMs: 2}, trapped, trap},
            });
        };
        const result = runBrowserPageOpsWorkerRequest(
            'pageStructure',
            {
                edit: {kind: 'delete', pages: [1]},
                sources: [new Blob(['PDF'])],
                output: null,
            },
            {dedicated: true},
        );
        await vi.advanceTimersByTimeAsync(0);
        await expect(result).resolves.toEqual(data);
        expect(wasmJobTelemetryRing.snapshot()).toMatchObject([
            {
                engine: 'page-ops',
                host: 'browser',
                outcome: trapped ? 'trap' : 'native-error',
                trap,
                phases: {executeMs: 2, releaseMs: expect.any(Number)},
            },
        ]);
        expect(JSON.stringify(wasmJobTelemetryRing.snapshot())).not.toContain('private source');
    });

    it('lets strict conformance use its ten-minute bound and terminates it at that bound', async () => {
        FakeWorker.autoRespond = false;
        let failure: unknown;
        const pending = runBrowserPageOpsWorkerRequest(
            'conformance',
            {source: new Blob([Uint8Array.of(1)])},
            {
                dedicated: true,
                timeoutMs: 600_000,
            },
        ).catch((error) => {
            failure = error;
        });
        await vi.advanceTimersByTimeAsync(121_001);
        expect(failure).toBeUndefined();
        await vi.advanceTimersByTimeAsync(478_999);
        await pending;
        expect(failure).toMatchObject({message: expect.stringContaining('600000ms')});
        expect(FakeWorker.lastInstance?.terminated).toBe(true);
    });

    it('rejects malformed catalog bookmark fields through the shared codec', async () => {
        const {decodeBrowserPdfCatalog} = await import('@contracts/browserPdfCatalog');
        const baseBookmark = {
            title: 'Chapter',
            pageIndex: null,
            namedDest: null,
            bold: false,
            italic: false,
            color: null,
            items: [],
        };
        const missingPageIndex = Object.fromEntries(Object.entries(baseBookmark).filter(([key]) => key !== 'pageIndex'));
        const malformedCatalogs = [
            {
                bookmarks: [missingPageIndex],
                pageLabels: [],
            },
            {
                bookmarks: [
                    {
                        ...baseBookmark,
                        pageYRatio: 'bad',
                    },
                ],
                pageLabels: [],
            },
            {
                bookmarks: [
                    {
                        ...baseBookmark,
                        pageYRatio: Number.NaN,
                    },
                ],
                pageLabels: [],
            },
            {
                bookmarks: [
                    {
                        ...baseBookmark,
                        pageYRatio: Number.POSITIVE_INFINITY,
                    },
                ],
                pageLabels: [],
            },
            {
                bookmarks: [
                    {
                        ...baseBookmark,
                        items: [
                            {
                                ...baseBookmark,
                                pageIndex: undefined,
                            },
                        ],
                    },
                ],
                pageLabels: [],
            },
        ];
        for (const malformed of malformedCatalogs) {
            expect(decodeBrowserPdfCatalog(malformed)).toBeNull();
        }
        expect(
            decodeBrowserPdfCatalog({
                bookmarks: [
                    {
                        ...baseBookmark,
                        pageIndex: undefined,
                    },
                ],
                pageLabels: [],
            }),
        ).toBeNull();
        expect(
            decodeBrowserPdfCatalog({
                bookmarks: [
                    {
                        ...baseBookmark,
                        pageYRatio: 'bad',
                    },
                ],
                pageLabels: [],
            }),
        ).toBeNull();
        expect(
            decodeBrowserPdfCatalog({
                bookmarks: [
                    {
                        ...baseBookmark,
                        pageYRatio: 0.25,
                    },
                ],
                pageLabels: [
                    {
                        pageIndex: 0,
                        prefix: 'Page ',
                    },
                ],
            }),
        ).toEqual({
            bookmarks: [
                {
                    ...baseBookmark,
                    pageYRatio: 0.25,
                },
            ],
            pageLabels: [
                {
                    pageIndex: 0,
                    prefix: 'Page ',
                },
            ],
        });
        expect(
            decodeBrowserPdfCatalog({
                bookmarks: [
                    {
                        ...baseBookmark,
                        title: '章节 α',
                        pageYRatio: undefined,
                    },
                ],
                pageLabels: [
                    {
                        pageIndex: 0,
                        prefix: '頁',
                    },
                ],
            }),
        ).toMatchObject({
            bookmarks: [
                {
                    title: '章节 α',
                    pageIndex: null,
                },
            ],
            pageLabels: [
                {
                    pageIndex: 0,
                    prefix: '頁',
                },
            ],
        });
        expect(
            decodeBrowserPdfCatalog({
                bookmarks: [
                    {
                        ...baseBookmark,
                        pageYRatio: Number.NaN,
                    },
                ],
                pageLabels: [],
            }),
        ).toBeNull();
        expect(
            decodeBrowserPdfCatalog({
                bookmarks: [
                    {
                        ...baseBookmark,
                        pageYRatio: Number.POSITIVE_INFINITY,
                    },
                ],
                pageLabels: [],
            }),
        ).toBeNull();
        expect(
            decodeBrowserPdfCatalog({
                bookmarks: [
                    {
                        ...baseBookmark,
                        items: [
                            {
                                ...baseBookmark,
                                pageIndex: undefined,
                            },
                        ],
                    },
                ],
                pageLabels: [],
            }),
        ).toBeNull();
    });

    it('enforces the named reader budgets at the exact boundary and one over', async () => {
        const {
            decodeBrowserPdfCatalog,
            BROWSER_PDF_CATALOG_MAX_BOOKMARK_DEPTH,
            BROWSER_PDF_CATALOG_MAX_BOOKMARK_ITEMS,
            BROWSER_PDF_CATALOG_MAX_PAGE_LABELS,
        } = await import('@contracts/browserPdfCatalog');
        const bookmark = (items: unknown[] = []) => ({
            title: 'Chapter α',
            pageIndex: null,
            namedDest: null,
            bold: false,
            italic: false,
            color: null,
            items,
        });
        const labels = (count: number) => Array.from({length: count}, (_, pageIndex) => ({pageIndex}));
        const chain = (count: number) => {
            let value = bookmark();
            for (let index = 1; index < count; index += 1) {
                value = bookmark([value]);
            }
            return value;
        };

        expect(
            decodeBrowserPdfCatalog({
                bookmarks: Array.from({length: BROWSER_PDF_CATALOG_MAX_BOOKMARK_ITEMS}, () => bookmark()),
                pageLabels: labels(BROWSER_PDF_CATALOG_MAX_PAGE_LABELS),
            }),
        ).not.toBeNull();
        expect(
            decodeBrowserPdfCatalog({
                bookmarks: Array.from({length: BROWSER_PDF_CATALOG_MAX_BOOKMARK_ITEMS + 1}, () => bookmark()),
                pageLabels: [],
            }),
        ).toBeNull();
        expect(
            decodeBrowserPdfCatalog({
                bookmarks: [chain(BROWSER_PDF_CATALOG_MAX_BOOKMARK_DEPTH)],
                pageLabels: [],
            }),
        ).not.toBeNull();
        expect(
            decodeBrowserPdfCatalog({
                bookmarks: [chain(BROWSER_PDF_CATALOG_MAX_BOOKMARK_DEPTH + 1)],
                pageLabels: [],
            }),
        ).toBeNull();
        expect(
            decodeBrowserPdfCatalog({
                bookmarks: [],
                pageLabels: labels(BROWSER_PDF_CATALOG_MAX_PAGE_LABELS + 1),
            }),
        ).toBeNull();
    });

    it('owns an unexpected worker failure and carries one receipt through rejection', async () => {
        FakeWorker.autoRespond = false;
        const request = runBrowserPageOpsWorkerRequest('decrypt', {
            source: new Blob([new Uint8Array([1])]),
            password: '',
        });
        await vi.advanceTimersByTimeAsync(0);
        const worker = FakeWorker.lastInstance;
        if (!worker) {
            throw new Error('Expected a browser page operations worker');
        }

        worker.dispatchError(new Error('page operations worker crashed'));
        const error = await request.then(
            () => {
                throw new Error('Expected a worker failure');
            },
            (value) => {
                if (!(value instanceof Error)) {
                    throw new Error('Expected a worker failure');
                }
                return value as Error & {failure?: unknown};
            },
        );

        expect(failureReporter.capture).toHaveBeenCalledOnce();
        expect(failureReporter.capture).toHaveBeenCalledWith(
            expect.objectContaining({local: expect.objectContaining({source: 'browser-page-ops-worker-parent'})}),
        );
        expect(error.failure).toBe(failureReceipt);
        expect({failure: error.failure}.failure).toBe(failureReceipt);
    });

    it('returns saved annotation bytes while cold worker startup is unavailable', async () => {
        const input = Uint8Array.of(1);
        const opened = runBrowserPageOpsWorkerRequest('parseAnnotations', {source: new Blob([input])}, {dedicated: true});
        await vi.advanceTimersByTimeAsync(0);
        await expect(opened).resolves.toEqual({data: Uint8Array.of(2)});
        vi.stubGlobal('Worker', function () {
            throw new Error('Cold worker startup is unavailable');
        });
        const saved = runBrowserPageOpsWorkerRequest('parseAnnotations', {source: new Blob([input])}, {dedicated: true});
        await vi.advanceTimersByTimeAsync(0);
        await expect(saved).resolves.toEqual({data: Uint8Array.of(2)});
        expect(input).toEqual(Uint8Array.of(1));
    });

    it('reports unavailable native appearance generation when a worker cannot start', async () => {
        vi.stubGlobal('Worker', function () {
            throw new Error('Worker startup is unavailable');
        });
        const result = runBrowserPageOpsWorkerRequest('textBoxAppearance', appearanceRequest());
        await expect(result).rejects.toThrow('Text appearance generation requires a worker');
    });

    it('ends an uncancellable request only after a deadline that grows with its input, and never a cancellable one', async () => {
        FakeWorker.autoRespond = false;
        const settle = (request: Promise<unknown>) => {
            const state = {outcome: 'pending'};
            void request.then(
                () => {
                    state.outcome = 'resolved';
                },
                (error: unknown) => {
                    state.outcome = error instanceof Error ? error.message : String(error);
                },
            );
            return state;
        };
        // Desktop's two minutes plus a second per MiB: 130 s for 10 MiB.
        const uncancellable = settle(
            runBrowserPageOpsWorkerRequest('decrypt', {
                source: new Blob([new Uint8Array(10 * 1024 * 1024)]),
                password: '',
            }),
        );
        await vi.advanceTimersByTimeAsync(129_000);
        expect(uncancellable.outcome).toBe('pending');
        await vi.advanceTimersByTimeAsync(1_000);
        expect(uncancellable.outcome).toContain('timed out after 130000ms');

        const controller = new AbortController();
        const cancellable = settle(
            runBrowserPageOpsWorkerRequest(
                'decrypt',
                {
                    source: new Blob([new Uint8Array([1])]),
                    password: '',
                },
                {signal: controller.signal},
            ),
        );
        await vi.advanceTimersByTimeAsync(60 * 60 * 1000);
        expect(cancellable.outcome).toBe('pending');
        controller.abort(new Error('canceled by the user'));
        await vi.advanceTimersByTimeAsync(0);
        expect(cancellable.outcome).toBe('canceled by the user');
    });

    it('posts an image pass its document and replacement PDFs by reference, transferring nothing', async () => {
        FakeWorker.autoRespond = false;
        const source = new Blob(['%PDF-base']);
        const replacements = [new Blob(['%PDF-att']), new Blob(['achments'])];
        const controller = new AbortController();
        const request = runBrowserPageOpsWorkerRequest(
            'replacePageImages',
            {
                source,
                replacementPdfs: replacements,
                instructions: {
                    maxByteRatio: 0.9,
                    pages: [],
                },
                output: 'documents/scratch/1.pdf',
            },
            {signal: controller.signal},
        );
        const settled = request.catch((error: unknown) => error);
        await vi.advanceTimersByTimeAsync(0);

        const call = FakeWorker.instances.at(-1)?.postMessageCalls.at(-1);
        const payload = (call?.message as {payload: {source: Blob; replacementPdfs: Blob[]; output: string}}).payload;
        expect(payload.source).toBeInstanceOf(Blob);
        await expect(payload.source.text()).resolves.toBe('%PDF-base');
        await expect(Promise.all(payload.replacementPdfs.map((pdf) => pdf.text()))).resolves.toEqual(['%PDF-att', 'achments']);
        expect(payload.output).toBe('documents/scratch/1.pdf');
        expect(call?.transfer).toEqual([]);
        controller.abort(new Error('test finished'));
        await expect(settled).resolves.toMatchObject({message: 'test finished'});
    });

    it('refuses the main-thread engine for a pass that must stay cancellable', async () => {
        vi.stubGlobal('Worker', function () {
            throw new Error('Worker startup is unavailable');
        });
        const result = runBrowserPageOpsWorkerRequest(
            'recompressImages',
            {
                source: new Blob([Uint8Array.of(1)]),
                instructions: {
                    maxByteRatio: 0.9,
                    targetDpi: 200,
                    quality: 82,
                },
                output: null,
            },
            {
                signal: new AbortController().signal,
                requireWorker: true,
            },
        );
        await expect(result).rejects.toThrow('recompressImages requires a worker');
    });

    it('ends a signaled pass at its explicit deadline', async () => {
        FakeWorker.autoRespond = false;
        const outcome = runBrowserPageOpsWorkerRequest(
            'recompressImages',
            {
                source: new Blob([Uint8Array.of(1)]),
                instructions: {
                    maxByteRatio: 0.9,
                    targetDpi: 200,
                    quality: 82,
                },
                output: null,
            },
            {
                signal: new AbortController().signal,
                timeoutMs: 1_800_000,
            },
        ).then(
            () => 'resolved',
            (error: unknown) => (error instanceof Error ? error.message : String(error)),
        );
        await vi.advanceTimersByTimeAsync(1_799_999);
        expect(FakeWorker.instances.at(-1)?.terminated).toBe(false);
        await vi.advanceTimersByTimeAsync(1);
        await expect(outcome).resolves.toContain('timed out after 1800000ms');
        expect(FakeWorker.instances.at(-1)?.terminated).toBe(true);
    });

    it('does not report an idle worker termination', async () => {
        const result = runBrowserPageOpsWorkerRequest('decrypt', {
            source: new Blob([new Uint8Array([1])]),
            password: '',
        });
        const terminateSpy = vi.spyOn(FakeWorker.prototype, 'terminate');
        await result;
        await vi.advanceTimersByTimeAsync(15_000);
        expect(terminateSpy).toHaveBeenCalledOnce();
        expect(failureReporter.capture).not.toHaveBeenCalled();
    });

    it('cancels one dedicated parse without resetting an overlapping sibling', async () => {
        FakeWorker.autoRespond = false;
        const canceledController = new AbortController();
        const canceledInput = new Uint8Array([1, 2, 3]);
        const siblingInput = new Uint8Array([4, 5, 6]);
        const canceled = runBrowserPageOpsWorkerRequest(
            'parseAnnotations',
            {source: new Blob([canceledInput])},
            {
                dedicated: true,
                signal: canceledController.signal,
            },
        );
        const sibling = runBrowserPageOpsWorkerRequest('parseAnnotations', {source: new Blob([siblingInput])}, {dedicated: true});
        await vi.advanceTimersByTimeAsync(0);

        expect(FakeWorker.instances).toHaveLength(2);
        const canceledWorker = FakeWorker.instances[0];
        const siblingWorker = FakeWorker.instances[1];
        if (!canceledWorker || !siblingWorker) {
            throw new Error('Expected two dedicated annotation parse workers');
        }

        const cancelReason = new Error('parse replaced');
        canceledController.abort(cancelReason);
        await expect(canceled).rejects.toBe(cancelReason);

        const siblingResult = new Uint8Array([7, 8, 9, 10]);
        siblingWorker.dispatchMessage(createParseResponse(siblingWorker, siblingResult));
        await expect(sibling).resolves.toEqual({data: siblingResult});

        expect(canceledWorker.terminated).toBe(true);
        expect(siblingWorker.terminated).toBe(false);
        expect(canceledInput).toEqual(new Uint8Array([1, 2, 3]));
        expect(siblingInput).toEqual(new Uint8Array([4, 5, 6]));
    });

    it('starts no worker for an operation a page reset rejected while it yielded', async () => {
        const target = new EventTarget();
        vi.stubGlobal('window', target);
        const yielded = Promise.withResolvers<undefined>();
        browserYield.held = yielded.promise;
        const outcome = runBrowserPageOpsWorkerRequest('decrypt', {
            source: new Blob([Uint8Array.of(1)]),
            password: '',
        }).catch((error: unknown) => error);
        await vi.advanceTimersByTimeAsync(0);

        target.dispatchEvent(Object.assign(new Event('pagehide'), {persisted: false}));
        expect(await outcome).toMatchObject({
            name: 'AbortError',
            code: 'BROWSER_WORKER_RESET',
        });
        browserYield.held = null;
        yielded.resolve(undefined);
        await vi.advanceTimersByTimeAsync(0);

        expect(FakeWorker.instances).toEqual([]);
    });

    it('enters no direct engine for an operation a page reset rejected while its module loaded', async () => {
        const target = new EventTarget();
        vi.stubGlobal('window', target);
        vi.stubGlobal('Worker', undefined);
        vi.stubGlobal('location', {href: 'https://viewer.test/workspace'});
        const response = Promise.withResolvers<Response>();
        vi.stubGlobal(
            'fetch',
            vi.fn(() => response.promise),
        );
        const engineRuns = vi.fn((_pointer: number, _byteLength: number) => 1);
        const instantiate = vi.spyOn(WebAssembly, 'instantiate').mockResolvedValue(
            cast({
                instance: {
                    exports: {
                        memory: new WebAssembly.Memory({initial: 2}),
                        evb_wasm_request_allocation_abi_version: () => WASM_REQUEST_ALLOCATION_ABI_VERSION,
                        evb_pdf_page_ops_alloc: (_byteLength: number) => 8,
                        evb_pdf_page_ops_free: (_pointer: number, _byteLength: number) => undefined,
                        evb_pdf_page_ops_run: engineRuns,
                        evb_pdf_page_ops_output_ptr: () => 0,
                        evb_pdf_page_ops_output_len: () => 0,
                        evb_pdf_page_ops_error_ptr: () => 0,
                        evb_pdf_page_ops_error_len: () => 0,
                    },
                },
            }),
        );
        onTestFinished(() => instantiate.mockRestore());
        // A fresh module has not loaded the engine yet.
        vi.resetModules();
        const {runBrowserPageOpsWorkerRequest: runColdRequest} = await import('@app/platform/browser-api/browserPageOpsWorkerClient');
        const outcome = runColdRequest('decrypt', {
            source: new Blob([Uint8Array.of(1)]),
            password: '',
        }).catch((error: unknown) => error);
        await vi.advanceTimersByTimeAsync(0);

        target.dispatchEvent(Object.assign(new Event('pagehide'), {persisted: false}));
        expect(await outcome).toMatchObject({
            name: 'AbortError',
            code: 'BROWSER_WORKER_RESET',
        });
        response.resolve(new Response(Uint8Array.of(1), {headers: {'content-type': 'application/octet-stream'}}));
        await vi.advanceTimersByTimeAsync(0);

        expect(engineRuns).not.toHaveBeenCalled();
    });

    it('rejects admitted and waiting parses on a page reset and admits a later parse', async () => {
        const target = new EventTarget();
        vi.stubGlobal('window', target);
        FakeWorker.autoRespond = false;
        const outcomes = [1, 2, 3].map((byte) =>
            runBrowserPageOpsWorkerRequest('parseAnnotations', {source: new Blob([Uint8Array.of(byte)])}, {dedicated: true}).catch(
                (error: unknown) => error,
            ),
        );
        await vi.advanceTimersByTimeAsync(0);
        expect(FakeWorker.instances).toHaveLength(2);

        target.dispatchEvent(Object.assign(new Event('pagehide'), {persisted: false}));
        await vi.advanceTimersByTimeAsync(0);

        expect(FakeWorker.instances).toHaveLength(2);
        for (const outcome of outcomes) {
            expect(await outcome).toMatchObject({
                name: 'AbortError',
                code: 'BROWSER_WORKER_RESET',
            });
        }
        FakeWorker.autoRespond = true;
        await expect(
            runBrowserPageOpsWorkerRequest('parseAnnotations', {source: new Blob([Uint8Array.of(4)])}, {dedicated: true}),
        ).resolves.toEqual({data: Uint8Array.of(2)});
    });

    it('ignores a late result from a canceled dedicated parse generation', async () => {
        FakeWorker.autoRespond = false;
        const staleController = new AbortController();
        const stale = runBrowserPageOpsWorkerRequest(
            'parseAnnotations',
            {source: new Blob([new Uint8Array([1])])},
            {
                dedicated: true,
                signal: staleController.signal,
            },
        );
        await vi.advanceTimersByTimeAsync(0);
        const staleWorker = FakeWorker.instances[0];
        if (!staleWorker) {
            throw new Error('Expected a stale annotation parse worker');
        }

        const cancelReason = new Error('stale parse canceled');
        const staleRejection = expect(stale).rejects.toBe(cancelReason);
        staleController.abort(cancelReason);
        await staleRejection;

        const replacement = runBrowserPageOpsWorkerRequest(
            'parseAnnotations',
            {source: new Blob([new Uint8Array([2])])},
            {dedicated: true},
        );
        await vi.advanceTimersByTimeAsync(0);
        const replacementWorker = FakeWorker.instances[1];
        if (!replacementWorker) {
            throw new Error('Expected a replacement annotation parse worker');
        }

        let replacementOutcome: unknown;
        replacement.then(
            (value) => {
                replacementOutcome = value;
            },
            (error) => {
                replacementOutcome = error;
            },
        );
        staleWorker.dispatchMessage(createParseResponse(staleWorker, new Uint8Array([99])));
        await vi.advanceTimersByTimeAsync(0);
        expect(replacementOutcome).toBeUndefined();

        const replacementResult = new Uint8Array([11, 12, 13]);
        replacementWorker.dispatchMessage(createParseResponse(replacementWorker, replacementResult));
        await expect(replacement).resolves.toEqual({data: replacementResult});
        expect(staleWorker.terminated).toBe(true);
        expect(replacementWorker.terminated).toBe(false);
    });

    it('isolates a dedicated worker failure and posts its source by reference', async () => {
        FakeWorker.autoRespond = false;
        const failedSource = new Blob([new Uint8Array([13, 14, 15])]);
        const sibling = runBrowserPageOpsWorkerRequest('parseAnnotations', {source: new Blob([new Uint8Array([16])])}, {dedicated: true});
        const failed = runBrowserPageOpsWorkerRequest('parseAnnotations', {source: failedSource}, {dedicated: true});
        await vi.advanceTimersByTimeAsync(0);

        expect(FakeWorker.instances).toHaveLength(2);
        const siblingWorker = FakeWorker.instances[0];
        const failedWorker = FakeWorker.instances[1];
        if (!siblingWorker || !failedWorker) {
            throw new Error('Expected two dedicated annotation parse workers');
        }

        // The engine reads the document by range from the Blob: nothing is copied or transferred.
        const postedRequest = failedWorker.postMessageCalls[0]?.message as {payload: {source: Blob}} | undefined;
        expect(postedRequest?.payload.source).toBeInstanceOf(Blob);
        expect(postedRequest?.payload.source.size).toBe(failedSource.size);

        failedWorker.dispatchError(new Error('dedicated parse worker crashed'));
        await expect(failed).rejects.toThrow('dedicated parse worker crashed');

        const siblingResult = new Uint8Array([21, 22, 23, 24]);
        siblingWorker.dispatchMessage(createParseResponse(siblingWorker, siblingResult));
        await expect(sibling).resolves.toEqual({data: siblingResult});

        expect(failureReporter.capture).toHaveBeenCalledOnce();
        expect(failedWorker.terminated).toBe(true);
        expect(siblingWorker.terminated).toBe(false);
    });
    it.each(['textBoxAppearance', 'decrypt', 'printLayout'] as const)(
        'isolates cancellation of %s from an overlapping page operation',
        async (type) => {
            FakeWorker.autoRespond = false;
            const controller = new AbortController();
            const input = new Uint8Array([1, 2, 3]);
            const payload =
                type === 'textBoxAppearance'
                    ? appearanceRequest()
                    : type === 'decrypt'
                      ? {
                            source: new Blob([input]),
                            password: 'transient',
                        }
                      : {
                            data: input,
                            pageNumbers: [],
                            viewMode: 'facing' as const,
                            orientation: 'landscape' as const,
                        };
            const canceled = runBrowserPageOpsWorkerRequest(type, payload as never, {signal: controller.signal});
            await vi.advanceTimersByTimeAsync(0);
            const sibling = runBrowserPageOpsWorkerRequest('getPageGeometry', {
                source: new Blob([new Uint8Array([4])]),
                pageNumber: 1,
            });
            const reason = new Error('Document closed');
            const rejection = expect(canceled).rejects.toBe(reason);
            controller.abort(reason);
            await rejection;
            const siblingWorker = FakeWorker.lastInstance;
            if (!siblingWorker) {
                throw new Error('Missing sibling worker');
            }
            const siblingRequest = siblingWorker.postMessageCalls[0]?.message as {id: number};
            const geometry = {
                mediaBox: {
                    x: 0,
                    y: 0,
                    width: 200,
                    height: 100,
                },
                cropBox: null,
                rotation: 0,
                userUnit: 1,
            };
            siblingWorker.dispatchMessage({
                id: siblingRequest.id,
                type: 'getPageGeometry',
                ok: true,
                data: geometry,
            });
            await expect(sibling).resolves.toEqual(geometry);
            expect(input).toEqual(new Uint8Array([1, 2, 3]));
        },
    );

    it('removes the hidden print document when rendering prepared content fails before printing', async () => {
        vi.useRealTimers();
        const browserWindow = new Window({settings: {disableIframePageLoading: true}});
        vi.stubGlobal('window', browserWindow);
        vi.stubGlobal('document', browserWindow.document);
        const printHandoff = vi.fn();
        Reflect.set(browserWindow, 'print', printHandoff);
        const notices: unknown[] = [];
        vi.stubGlobal('useToast', () => ({
            add: (notice: unknown) => {
                notices.push(notice);
                return {id: 'print-notice'};
            },
            remove: () => undefined,
        }));
        vi.spyOn(console, 'error').mockImplementation(() => undefined);
        const append = browserWindow.document.body.append.bind(browserWindow.document.body);
        vi.spyOn(browserWindow.document.body, 'append').mockImplementation((...nodes) => {
            append(...nodes);
            // Supply the frame-load browser event; the real DOM owns its contents.
            queueMicrotask(() => {
                const frame = browserWindow.document.querySelector('iframe');
                if (frame?.contentWindow) {
                    Reflect.set(frame.contentWindow, 'print', printHandoff);
                }
                frame?.dispatchEvent(new browserWindow.Event('load'));
            });
        });
        let rendered = false;
        let disposed = false;
        vi.doMock('@app/utils/pdfPrint', async (original) => ({
            ...(await original<typeof import('@app/utils/pdfPrint')>()),
            renderPdfPagesForBrowserPrint: async (targetDocument: Document) => {
                rendered = true;
                expect(browserWindow.document.querySelectorAll('iframe[aria-hidden="true"]')).toHaveLength(1);
                const section = targetDocument.createElement('section');
                section.append(targetDocument.createElement('img'));
                targetDocument.querySelector('[data-browser-print-root]')?.append(section);
                throw new Error('The PDF page could not be rendered for print');
            },
        }));
        const scope = effectScope();
        try {
            const print = scope.run(() =>
                useWorkspacePrint({
                    totalPages: ref(1),
                    sourcePdf: ref(null),
                    workingCopyPath: ref(null),
                    fileName: ref('failed-print.pdf'),
                    hasPendingUnsavedChanges: ref(false),
                    getPrintableSourceData: async () => null,
                    createPrintableSourceBlob: async () => ({
                        blob: new Blob([Uint8Array.of(0x25, 0x50, 0x44, 0x46)], {type: 'application/pdf'}),
                        dispose: async () => {
                            disposed = true;
                        },
                    }),
                }),
            );
            if (!print) {
                throw new Error('Missing print owner');
            }
            await print.handlePrintDialogSubmit({
                pageNumbers: [1],
                viewMode: 'single',
                orientation: 'auto',
            });
            expect(rendered).toBe(true);
            expect(disposed).toBe(true);
            expect(printHandoff).not.toHaveBeenCalled();
            expect(print.isPreparingPrint.value).toBe(false);
            expect(notices).not.toEqual([]);
            expect(browserWindow.document.querySelectorAll('iframe')).toHaveLength(0);
        } finally {
            vi.doUnmock('@app/utils/pdfPrint');
            scope.stop();
            await browserWindow.happyDOM.close();
            vi.restoreAllMocks();
            vi.useFakeTimers();
        }
    });

    it('stops and releases a prepared print PDF when the dialog closes while it opens', async () => {
        const notices: unknown[] = [];
        vi.stubGlobal('useToast', () => ({
            add: (notice: unknown) => {
                notices.push(notice);
                return {id: 'print-notice'};
            },
            remove: () => undefined,
        }));
        const opening = Promise.withResolvers<undefined>();
        const continueOpen = Promise.withResolvers<undefined>();
        const render = vi.fn();
        let released = false;
        // A browser store PDF opens as a Blob read by range; the print never copies its bytes.
        vi.doMock('@app/platform/browser-api/public', () => ({
            openBrowserPrintableRevision: async () => {
                opening.resolve(undefined);
                await continueOpen.promise;
                return {blob: new Blob([Uint8Array.of(0x25, 0x50, 0x44, 0x46)]), assertCurrent: async () => undefined};
            },
        }));
        vi.doMock('@app/utils/pdfPrint', async (original) => ({
            ...(await original<typeof import('@app/utils/pdfPrint')>()),
            renderPdfPagesForBrowserPrint: render,
        }));
        const scope = effectScope();
        const print = scope.run(() =>
            useWorkspacePrint({
                totalPages: ref(2),
                sourcePdf: ref(null),
                workingCopyPath: ref(null),
                fileName: ref('cancel-prepared.djvu'),
                hasPendingUnsavedChanges: ref(false),
                getPrintableSourceData: async () => null,
                preparePrintSource: async () => ({
                    status: 'printable-pdf',
                    documentRef: requireDocumentRef('browser://documents/prepared-print.pdf'),
                    release: async () => {
                        released = true;
                    },
                }),
            }),
        );
        if (!print) {
            throw new Error('Missing print owner');
        }
        print.handlePrintDialogOpenChange(true);
        const preparation = print.handlePrintDialogSubmit({
            viewMode: 'single',
            orientation: 'auto',
        });
        try {
            await opening.promise;
            print.handlePrintDialogOpenChange(false);
            continueOpen.resolve(undefined);
            await preparation;
            expect(render).not.toHaveBeenCalled();
            expect(released).toBe(true);
            expect(print.isPreparingPrint.value).toBe(false);
            expect(notices).toEqual([]);
        } finally {
            continueOpen.resolve(undefined);
            await preparation;
            vi.doUnmock('@app/platform/browser-api/public');
            vi.doUnmock('@app/utils/pdfPrint');
            scope.stop();
        }
    });

    it('stops the isolated layout worker when the workspace print dialog closes', async () => {
        FakeWorker.autoRespond = false;
        const notices: unknown[] = [];
        vi.stubGlobal('useToast', () => ({
            add: (notice: unknown) => {
                notices.push(notice);
                return {id: 'print-notice'};
            },
            remove: () => undefined,
        }));
        const workerReady = new Promise<FakeWorker>((resolve) => {
            FakeWorker.onPostMessage = resolve;
        });
        const scope = effectScope();
        const input = new Uint8Array([1, 2, 3]);
        const print = scope.run(() =>
            useWorkspacePrint({
                totalPages: ref(2),
                sourcePdf: ref(null),
                workingCopyPath: ref(null),
                fileName: ref('cancel-print.pdf'),
                hasPendingUnsavedChanges: ref(false),
                getPrintableSourceData: async () => input,
            }),
        );
        if (!print) {
            throw new Error('Missing print owner');
        }
        print.handlePrintDialogOpenChange(true);
        const preparation = print.handlePrintDialogSubmit({
            viewMode: 'facing',
            orientation: 'landscape',
        });
        try {
            const worker = await workerReady;
            print.handlePrintDialogOpenChange(false);
            expect(worker.terminated).toBe(true);
            await preparation;
            expect(print.isPreparingPrint.value).toBe(false);
            expect(notices).toEqual([]);
            expect(input).toEqual(new Uint8Array([1, 2, 3]));
        } finally {
            scope.stop();
            // Release the pre-fix pending worker after the failing assertion.
            const worker = FakeWorker.lastInstance;
            const request = worker?.postMessageCalls[0]?.message;
            if (request && typeof request === 'object' && 'id' in request) {
                worker?.dispatchMessage({
                    id: request.id,
                    type: 'printLayout',
                    ok: true,
                    data: {
                        data: new Uint8Array([4]),
                        pageCount: 1,
                        report: {
                            omittedAnnotationCount: 0,
                            warnings: [],
                        },
                    },
                });
            }
            await preparation;
            FakeWorker.autoRespond = true;
            vi.unstubAllGlobals();
        }
    });

    it('preserves typed decrypt and WASM load failures across the worker boundary', async () => {
        FakeWorker.autoRespond = false;
        for (const result of [
            {
                status: 'failed',
                error: {
                    code: 'timeout',
                    message: 'The browser page tool could not be loaded: The WASM module download stalled: no data arrived for 30000ms',
                },
            },
            {
                status: 'failed',
                error: {
                    code: 'needs-password',
                    message: 'Password required',
                },
            },
        ]) {
            const request = runBrowserPageOpsWorkerRequest('decrypt', {
                source: new Blob([new Uint8Array([1])]),
                password: '',
            });
            await vi.advanceTimersByTimeAsync(0);
            FakeWorker.lastInstance?.dispatchMessage({
                id: workerRequestId(FakeWorker.lastInstance!),
                type: 'decrypt',
                ok: true,
                data: result,
            });
            await expect(request).resolves.toEqual(result);
        }
    });

    it('preserves NotReadableError and structured string error codes across browserPageOps.worker -> settleBrowserWorkerResult via errorEnvelope', async () => {
        const {settleBrowserWorkerResult} = await import('@app/platform/browser-api/settleBrowserWorkerResult');
        const workerListeners: Array<(event: MessageEvent<unknown>) => void> = [];
        const posted: unknown[] = [];
        let thrownError: Error = new DOMException(
            'The requested file could not be read, typically due to permission problems.',
            'NotReadableError',
        );
        vi.stubGlobal('self', {
            addEventListener: (type: string, listener: (event: MessageEvent<unknown>) => void) => {
                if (type === 'message') {
                    workerListeners.push(listener);
                }
            },
            postMessage: (message: unknown) => {
                posted.push(message);
            },
        });
        vi.resetModules();
        vi.doMock('@app/platform/browser-api/tryRunBrowserPageOpsWithWasm', async (original) => ({
            ...(await original<typeof import('@app/platform/browser-api/tryRunBrowserPageOpsWithWasm')>()),
            tryRunBrowserPageOpsWithWasm: async () => {
                throw thrownError;
            },
        }));
        await import('@app/platform/browser-api/browserPageOps.worker');
        expect(workerListeners.length).toBeGreaterThan(0);

        type TRejectedWorkerError = Error & {
            code?: unknown;
            errorEnvelope?: {code: string; details?: {name?: string}};
        };
        const dispatchRender = async (id: number): Promise<TRejectedWorkerError | null> => {
            await workerListeners.at(-1)!({
                data: {
                    id,
                    type: 'renderScanCleanupRaster',
                    payload: {
                        source: new Blob([Uint8Array.of(1, 2, 3)]),
                        request: {
                            pageNumber: 1,
                            dpi: 72,
                            renderBox: 'cropBox',
                            maxPixels: 1_000_000,
                        },
                    },
                },
            } as MessageEvent<unknown>);
            let rejected: TRejectedWorkerError | null = null;
            const pending = new Map([
                [
                    id,
                    {
                        requestType: 'renderScanCleanupRaster',
                        resolveData: () => true,
                        reject: (err: Error) => {
                            rejected = err as TRejectedWorkerError;
                        },
                    },
                ],
            ]);
            settleBrowserWorkerResult(pending, posted.at(-1), () => undefined);
            return rejected;
        };

        const notReadable = await dispatchRender(77);
        expect(notReadable).toBeInstanceOf(Error);
        expect(notReadable!.code).toBe('NotReadableError');
        expect(notReadable!.errorEnvelope).toMatchObject({
            code: 'NotReadableError',
            details: {name: 'NotReadableError'},
        });
        expect(notReadable!.message).not.toContain('NotReadableError');

        thrownError = Object.assign(new Error('Disk quota exhausted'), {code: 'QUOTA_EXCEEDED'});
        const coded = await dispatchRender(78);
        expect(coded).toBeInstanceOf(Error);
        expect(coded!.code).toBe('QUOTA_EXCEEDED');
        expect(coded!.errorEnvelope).toMatchObject({code: 'QUOTA_EXCEEDED'});
        vi.doUnmock('@app/platform/browser-api/tryRunBrowserPageOpsWithWasm');
    });

    it('transfers the P6 PPM the engine framed for renderScanCleanupRaster without repacking it', async () => {
        const workerListeners: Array<(event: MessageEvent<unknown>) => Promise<void> | void> = [];
        const posted: Array<{message: unknown; transfer?: Transferable[] | undefined}> = [];
        const framed = framedP6Raster(3, 2);
        let mockResult: unknown = framed;
        const runs: unknown[] = [];

        vi.stubGlobal('self', {
            addEventListener: (type: string, listener: (event: MessageEvent<unknown>) => Promise<void> | void) => {
                if (type === 'message') {
                    workerListeners.push(listener);
                }
            },
            postMessage: (message: unknown, transfer?: Transferable[]) => {
                posted.push({message, transfer});
            },
        });
        vi.resetModules();
        vi.doMock('@app/platform/browser-api/tryRunBrowserPageOpsWithWasm', async (original) => ({
            ...(await original<typeof import('@app/platform/browser-api/tryRunBrowserPageOpsWithWasm')>()),
            tryRunBrowserPageOpsWithWasm: async (type: string, payload: unknown) => {
                runs.push({type, payload});
                return mockResult;
            },
        }));
        await import('@app/platform/browser-api/browserPageOps.worker');
        const source = new Blob([Uint8Array.of(1, 2, 3)]);
        const request = {
            pageNumber: 1,
            dpi: 300,
            renderBox: 'cropBox',
            maxPixels: 1_000_000,
        } as const;

        await workerListeners.at(-1)!({
            data: {
                id: 91,
                type: 'renderScanCleanupRaster',
                payload: {source, sessionId: 5, request},
            },
        } as MessageEvent<unknown>);

        expect(runs.at(-1)).toEqual({type: 'renderScanCleanupRaster', payload: {source, sessionId: 5, request}});
        const p6Reply = posted.at(-1)!;
        const p6Message = p6Reply.message as {
            id: number;
            ok: boolean;
            data: typeof framed;
        };
        expect(p6Message.ok).toBe(true);
        expect(p6Message.data.data).toBe(framed.data);
        expect(p6Message.data.report).toEqual(framed.report);
        expect(p6Reply.transfer).toEqual([framed.data.buffer]);

        // An unsupported page keeps its empty payload and the engine's reason.
        mockResult = {
            data: new Uint8Array(0),
            report: {status: 'unsupported', unsupported: 'vector-content', reason: 'vector-content'},
        };
        await workerListeners.at(-1)!({
            data: {
                id: 92,
                type: 'renderScanCleanupRaster',
                payload: {source, request},
            },
        } as MessageEvent<unknown>);
        const unsupportedReply = posted.at(-1)!.message as {
            ok: boolean;
            data: {data: Uint8Array; report: unknown};
        };
        expect(unsupportedReply.ok).toBe(true);
        expect(unsupportedReply.data.data.byteLength).toBe(0);
        expect(unsupportedReply.data.report).toEqual({status: 'unsupported', unsupported: 'vector-content', reason: 'vector-content'});

        // The request carries its document as a Blob only: in-buffer bytes are refused at the worker boundary.
        await workerListeners.at(-1)!({
            data: {
                id: 93,
                type: 'renderScanCleanupRaster',
                payload: {data: Uint8Array.of(1, 2, 3), request},
            },
        } as MessageEvent<unknown>);
        expect(posted.at(-1)!.message).toMatchObject({id: 93, ok: false, error: 'Invalid browser page operation worker request'});

        vi.doUnmock('@app/platform/browser-api/tryRunBrowserPageOpsWithWasm');
    });

    it('streams multi-page fragments as Blobs in createOrderedPdfMerge and releases retained state on merge', async () => {
        vi.resetModules();
        const mergeCalls: Array<{sources: Blob[]; output: string | null}> = [];
        const mergedBytes = new Uint8Array([0x25, 0x50, 0x44, 0x46]);
        vi.doMock('@app/platform/browser-api/browserPageOpsWorkerClient', async (original) => ({
            ...(await original<typeof import('@app/platform/browser-api/browserPageOpsWorkerClient')>()),
            runBrowserPageOpsWorkerRequest: vi.fn(async (_type: string, payload: {sources: Blob[]; output: string | null}) => {
                mergeCalls.push(payload);
                return {status: 'written', pageCount: payload.sources.length, length: mergedBytes.byteLength, data: mergedBytes};
            }),
        }));
        const {createOrderedPdfMerge} = await import('@app/platform/browser-api/browserPageOpsCore');

        const single = createOrderedPdfMerge({
            signal: new AbortController().signal,
            createError: (reason) => new Error(reason),
        });
        expect(await single.merge()).toBeNull();
        const onlyPage = new Uint8Array([1, 2, 3]);
        expect(single.append(onlyPage)).toBe(1);
        expect(await single.merge()).toBe(onlyPage);
        expect(await single.merge()).toBeNull();
        expect(mergeCalls).toHaveLength(0);

        const multi = createOrderedPdfMerge({
            signal: new AbortController().signal,
            createError: (reason) => new Error(reason),
        });
        expect(multi.append(new Uint8Array([10, 20]))).toBe(1);
        expect(multi.append(new Uint8Array([30, 40, 50]))).toBe(2);
        expect(multi.append(new Uint8Array([60]))).toBe(3);
        expect(await multi.merge()).toBe(mergedBytes);
        expect(mergeCalls).toHaveLength(1);
        expect(mergeCalls[0]!.output).toBeNull();
        expect(mergeCalls[0]!.sources).toHaveLength(3);
        expect(await Promise.all(mergeCalls[0]!.sources.map(async (blob) => new Uint8Array(await blob.arrayBuffer())))).toEqual([
            new Uint8Array([10, 20]),
            new Uint8Array([30, 40, 50]),
            new Uint8Array([60]),
        ]);
        // Closure references were cleared at merge start.
        expect(await multi.merge()).toBeNull();

        vi.doUnmock('@app/platform/browser-api/browserPageOpsWorkerClient');
    });

    it('keeps locally queued page-ops requests from claiming aggregate admission slots ahead of interactive search', async () => {
        FakeWorker.autoRespond = false;
        vi.stubGlobal('navigator', {
            hardwareConcurrency: 4,
            deviceMemory: 8,
            userAgent: 'Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/135.0.0.0 Safari/537.36',
        });
        const flushMicrotasks = async () => {
            for (let step = 0; step < 8; step += 1) {
                await Promise.resolve();
            }
        };

        // On 4-core/8GiB Chromium the aggregate heavy-worker limit is 3, while
        // browserPageOpsWorkerClient has a local concurrency cap of 2.
        const requests = Array.from({length: 4}, () =>
            runBrowserPageOpsWorkerRequest('renderScanCleanupRaster', {
                source: new Blob([Uint8Array.of(1)]),
                request: {pageNumber: 1, dpi: 72, renderBox: 'cropBox', maxPixels: 100_000},
            }),
        );
        await flushMicrotasks();

        expect(FakeWorker.instances).toHaveLength(2);
        expect(browserHeavyWorkerAdmission.snapshot()).toMatchObject({
            active: 2,
            activeByCategory: {'page-ops': 2},
            queuedInteractive: 2,
            queuedBatch: 0,
            limit: 3,
        });

        // Because the 3rd and 4th page-ops requests wait on categoryLimit=2 rather than
        // claiming the 3rd aggregate slot, an interactive Search request runs immediately.
        let searchRan = false;
        await browserHeavyWorkerAdmission.run({category: 'search', priority: 'interactive', categoryLimit: 1}, async () => {
            searchRan = true;
            return 'ok';
        });
        expect(searchRan).toBe(true);

        // Drain the four in-flight/queued page-ops requests cleanly.
        const respondAll = async () => {
            for (let step = 0; step < 8; step += 1) {
                for (const worker of FakeWorker.instances) {
                    const lastCall = worker.postMessageCalls.at(-1);
                    const id = lastCall ? getBrowserPageOpsWorkerRequestId(lastCall.message) : null;
                    if (id !== null) {
                        worker.dispatchMessage({
                            id,
                            type: 'renderScanCleanupRaster',
                            ok: true,
                            data: framedP6Raster(1, 1),
                        });
                    }
                }
                await flushMicrotasks();
            }
        };
        await respondAll();
        await Promise.all(requests);
        expect(browserHeavyWorkerAdmission.snapshot().active).toBe(0);
    });

    it('lets interactive page-ops claims bypass queued batch page-ops work on constrained devices', async () => {
        FakeWorker.autoRespond = false;
        vi.stubGlobal('navigator', {
            hardwareConcurrency: 4,
            deviceMemory: 4,
            userAgent: 'Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/135.0.0.0 Safari/537.36',
        });
        const flushMicrotasks = async () => {
            for (let step = 0; step < 8; step += 1) {
                await Promise.resolve();
            }
        };

        // On a constrained 4 GiB device, aggregate limit is 2 (1 batch + 1 interactive reserve).
        const batchOne = runBrowserPageOpsWorkerRequest(
            'ocrTextVisibility',
            {source: new Blob([Uint8Array.of(1)]), pages: [1], withEvbOcrText: false},
            {admissionPriority: 'batch'},
        );
        const batchTwo = runBrowserPageOpsWorkerRequest(
            'ocrTextVisibility',
            {source: new Blob([Uint8Array.of(2)]), pages: [2], withEvbOcrText: false},
            {admissionPriority: 'batch'},
        );
        await flushMicrotasks();

        expect(FakeWorker.instances).toHaveLength(1);
        expect(browserHeavyWorkerAdmission.snapshot()).toMatchObject({
            active: 1,
            queuedBatch: 1,
            limit: 2,
        });

        // An interactive preview raster (default priority 'interactive') claims the reserved slot immediately.
        const interactivePreview = runBrowserPageOpsWorkerRequest('renderScanCleanupRaster', {
            source: new Blob([Uint8Array.of(3)]),
            request: {pageNumber: 1, dpi: 72, renderBox: 'cropBox', maxPixels: 100_000},
        });
        await flushMicrotasks();

        expect(FakeWorker.instances).toHaveLength(2);
        expect(browserHeavyWorkerAdmission.snapshot()).toMatchObject({
            active: 2,
            queuedBatch: 1,
            queuedInteractive: 0,
        });

        // Respond to interactive preview first, then batch jobs.
        const previewWorker = FakeWorker.instances[1]!;
        previewWorker.dispatchMessage({
            id: workerRequestId(previewWorker),
            type: 'renderScanCleanupRaster',
            ok: true,
            data: framedP6Raster(1, 1),
        });
        await interactivePreview;

        const batchWorker = FakeWorker.instances[0]!;
        batchWorker.dispatchMessage({
            id: workerRequestId(batchWorker),
            type: 'ocrTextVisibility',
            ok: true,
            data: {
                format: PDF_OCR_TEXT_VISIBILITY_FORMAT,
                schemaVersion: PDF_OCR_TEXT_VISIBILITY_SCHEMA_VERSION,
                pages: [],
            },
        });
        await batchOne;
        await flushMicrotasks();

        // Now batchTwo has been dispatched on one of the two warm workers.
        for (const worker of FakeWorker.instances) {
            const last = worker.postMessageCalls.at(-1)?.message as {id?: number; type?: string} | undefined;
            if (last?.type === 'ocrTextVisibility' && typeof last.id === 'number') {
                worker.dispatchMessage({
                    id: last.id,
                    type: 'ocrTextVisibility',
                    ok: true,
                    data: {
                        format: PDF_OCR_TEXT_VISIBILITY_FORMAT,
                        schemaVersion: PDF_OCR_TEXT_VISIBILITY_SCHEMA_VERSION,
                        pages: [],
                    },
                });
            }
        }
        await batchTwo;
        expect(browserHeavyWorkerAdmission.snapshot().active).toBe(0);
    });
});
