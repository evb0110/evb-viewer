import { wasmJobTelemetryRing } from '@wasm-runtime/wasmJobTelemetry';
import { Window } from 'happy-dom';
import { getBrowserPageOpsWorkerRequestId, parseBrowserPageOpsWorkerRequest } from '@contracts/browserPageOpsWorker';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { effectScope, ref } from 'vue';
import { BrowserPageOpsWorkerUnavailableError, runBrowserPageOpsWorkerRequest } from '@app/platform/browser-api/browserPageOpsWorkerClient';
import { requireDocumentRef } from '@contracts/documentRef';
import { useWorkspacePrint } from '@app/modules/workspace-shell/composables/useWorkspacePrint';

const failureReceipt = vi.hoisted(() => ({
    eventId: '0123456789abcdef0123456789abcdef',
    code: 'RENDERER_PDF_PAGE_OPERATION_FAILED',
    occurredAt: 1,
    severity: 'error',
}));
const failureReporter = vi.hoisted(() => ({ capture: vi.fn(() => failureReceipt) }));

vi.mock('@app/utils/failureReporter', () => ({ captureRendererFailure: failureReporter.capture }));
// A test can hold the browser yield that page operations take before they start.
const browserYield = vi.hoisted(() => ({ held: null as Promise<unknown> | null }));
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
            message: structuredClone(message, { transfer }),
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
        const event = { data } as MessageEvent;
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
        data: { data },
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

    it.each([8, 4])('keeps alternating Blob previews warm within the worker budget on a %i GiB browser', async (deviceMemory) => {
        vi.stubGlobal('navigator', { deviceMemory, hardwareConcurrency: 8, userAgent: 'Chrome' });
        FakeWorker.autoRespond = false;
        // Imitate the one-page cache in each worker. A new Blob on that worker needs a fresh slice.
        const previous = new Map<FakeWorker, number>();
        let preparations = 0;
        FakeWorker.onPostMessage = (worker) => {
            const request = parseBrowserPageOpsWorkerRequest(worker.postMessageCalls.at(-1)!.message);
            if (request?.type === 'decodePageImage' && request.viewerSourceId !== undefined) {
                if (previous.get(worker) !== request.viewerSourceId) {
                    previous.set(worker, request.viewerSourceId);
                    preparations++;
                }
                worker.dispatchMessage({ id: request.id, type: request.type, ok: true, data: { pixels: new Uint8Array(4) } });
            }
        };
        const first = new Blob(['A']);
        const second = new Blob(['B']);
        for (const source of [first, second, first, second]) {
            await runBrowserPageOpsWorkerRequest(
                'decodePageImage',
                {
                    source,
                    request: { pageNumber: 1, width: 1, height: 1, matrix: [1, 0, 0, -1, 0, 1], opaque: true, intent: 'display' },
                },
                { requireWorker: true },
            );
        }
        expect(previous.size).toBe(deviceMemory > 4 ? 2 : 1);
        expect(preparations).toBe(deviceMemory > 4 ? 2 : 4);
    });

    it('shares a tile only for the exact Blob and active render, releasing each session at its boundary', async () => {
        FakeWorker.autoRespond = false;
        const wires: Array<number | undefined> = [];
        const releases: number[] = [];
        FakeWorker.onPostMessage = (worker) => {
            const raw = worker.postMessageCalls.at(-1)!.message;
            const request = parseBrowserPageOpsWorkerRequest(raw);
            if (request?.type === 'decodePageImage') {
                wires.push(request.tileRenderId);
                worker.dispatchMessage({ id: request.id, type: request.type, ok: true, data: { pixels: new Uint8Array(4) } });
            } else if (raw && typeof raw === 'object' && 'type' in raw && raw.type === 'releaseTileRender' && 'id' in raw) {
                releases.push(Number(raw.id));
            }
        };
        const first = new AbortController();
        const second = new AbortController();
        const blob = new Blob(['A']);
        const read = (source: Blob, { signal }: AbortController, multiRegion = true) =>
            runBrowserPageOpsWorkerRequest(
                'decodePageImage',
                {
                    source,
                    request: { pageNumber: 1, width: 1, height: 1, matrix: [1, 0, 0, 1, 0, 0], opaque: true, intent: 'print' },
                },
                { requireWorker: true, signal, multiRegion },
            );
        await read(blob, first);
        await read(blob, first);
        await read(new Blob(['B']), first);
        expect(wires[0]).toEqual(expect.any(Number));
        expect(wires[1]).toBe(wires[0]);
        expect(wires[2]).not.toBe(wires[0]);
        expect(releases).toEqual([wires[0]]);
        first.abort();
        await read(blob, second);
        await read(blob, new AbortController(), false);
        second.abort();
        expect(wires[3]).not.toBe(wires[0]);
        expect(wires[4]).toBeUndefined();
        expect(releases).toEqual([wires[0], wires[2], wires[3]]);
    });

    it.each([true, false])('classifies a typed PageOps failure with trapped=%s without changing its data', async (trapped) => {
        wasmJobTelemetryRing.clear();
        FakeWorker.autoRespond = false;
        const data = { status: 'failed', error: { code: trapped ? 'panic' : 'corrupt-xref', message: 'private source' } };
        const trap = trapped ? { functionIndex: 2, moduleOffset: 64 } : null;
        FakeWorker.onPostMessage = (worker) => {
            worker.dispatchMessage({
                id: workerRequestId(worker),
                type: 'pageStructure',
                ok: true,
                data,
                telemetry: { phases: { executeMs: 2 }, trapped, trap },
            });
        };
        const result = runBrowserPageOpsWorkerRequest(
            'pageStructure',
            {
                edit: { kind: 'delete', pages: [1] },
                sources: [new Blob(['PDF'])],
                output: null,
            },
            { dedicated: true },
        );
        await vi.advanceTimersByTimeAsync(0);
        await expect(result).resolves.toEqual(data);
        expect(wasmJobTelemetryRing.snapshot()).toMatchObject([
            {
                engine: 'page-ops',
                host: 'browser',
                outcome: trapped ? 'trap' : 'native-error',
                trap,
                phases: { executeMs: 2, releaseMs: expect.any(Number) },
            },
        ]);
        expect(JSON.stringify(wasmJobTelemetryRing.snapshot())).not.toContain('private source');
    });

    it('rejects malformed catalog bookmark fields through the shared codec', async () => {
        const { decodeBrowserPdfCatalog } = await import('@contracts/browserPdfCatalog');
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
                return value as Error & { failure?: unknown };
            },
        );

        expect(failureReporter.capture).toHaveBeenCalledOnce();
        expect(failureReporter.capture).toHaveBeenCalledWith(
            expect.objectContaining({ local: expect.objectContaining({ source: 'browser-page-ops-worker-parent' }) }),
        );
        expect(error.failure).toBe(failureReceipt);
        expect({ failure: error.failure }.failure).toBe(failureReceipt);
    });

    it('returns saved annotation bytes while cold worker startup is unavailable', async () => {
        const input = Uint8Array.of(1);
        const opened = runBrowserPageOpsWorkerRequest('parseAnnotations', { source: new Blob([input]) }, { dedicated: true });
        await vi.advanceTimersByTimeAsync(0);
        await expect(opened).resolves.toEqual({ data: Uint8Array.of(2) });
        vi.stubGlobal('Worker', function () {
            throw new Error('Cold worker startup is unavailable');
        });
        const saved = runBrowserPageOpsWorkerRequest('parseAnnotations', { source: new Blob([input]) }, { dedicated: true });
        await vi.advanceTimersByTimeAsync(0);
        await expect(saved).resolves.toEqual({ data: Uint8Array.of(2) });
        expect(input).toEqual(Uint8Array.of(1));
    });

    it('cancels one dedicated parse without resetting an overlapping sibling', async () => {
        FakeWorker.autoRespond = false;
        const canceledController = new AbortController();
        const canceledInput = new Uint8Array([1, 2, 3]);
        const siblingInput = new Uint8Array([4, 5, 6]);
        const canceled = runBrowserPageOpsWorkerRequest(
            'parseAnnotations',
            { source: new Blob([canceledInput]) },
            {
                dedicated: true,
                signal: canceledController.signal,
            },
        );
        const sibling = runBrowserPageOpsWorkerRequest('parseAnnotations', { source: new Blob([siblingInput]) }, { dedicated: true });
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
        await expect(sibling).resolves.toEqual({ data: siblingResult });

        expect(canceledWorker.terminated).toBe(true);
        expect(siblingWorker.terminated).toBe(false);
        expect(canceledInput).toEqual(new Uint8Array([1, 2, 3]));
        expect(siblingInput).toEqual(new Uint8Array([4, 5, 6]));
    });

    it('rejects admitted and waiting parses on a page reset and admits a later parse', async () => {
        const target = new EventTarget();
        vi.stubGlobal('window', target);
        FakeWorker.autoRespond = false;
        const outcomes = [1, 2, 3].map((byte) =>
            runBrowserPageOpsWorkerRequest('parseAnnotations', { source: new Blob([Uint8Array.of(byte)]) }, { dedicated: true }).catch(
                (error: unknown) => error,
            ),
        );
        await vi.advanceTimersByTimeAsync(0);
        expect(FakeWorker.instances).toHaveLength(2);

        target.dispatchEvent(Object.assign(new Event('pagehide'), { persisted: false }));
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
            runBrowserPageOpsWorkerRequest('parseAnnotations', { source: new Blob([Uint8Array.of(4)]) }, { dedicated: true }),
        ).resolves.toEqual({ data: Uint8Array.of(2) });
    });

    it('ignores a late result from a canceled dedicated parse generation', async () => {
        FakeWorker.autoRespond = false;
        const staleController = new AbortController();
        const stale = runBrowserPageOpsWorkerRequest(
            'parseAnnotations',
            { source: new Blob([new Uint8Array([1])]) },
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
            { source: new Blob([new Uint8Array([2])]) },
            { dedicated: true },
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
        await expect(replacement).resolves.toEqual({ data: replacementResult });
        expect(staleWorker.terminated).toBe(true);
        expect(replacementWorker.terminated).toBe(false);
    });

    it('isolates a dedicated worker failure and posts its source by reference', async () => {
        FakeWorker.autoRespond = false;
        const failedSource = new Blob([new Uint8Array([13, 14, 15])]);
        const sibling = runBrowserPageOpsWorkerRequest(
            'parseAnnotations',
            { source: new Blob([new Uint8Array([16])]) },
            { dedicated: true },
        );
        const failed = runBrowserPageOpsWorkerRequest('parseAnnotations', { source: failedSource }, { dedicated: true });
        await vi.advanceTimersByTimeAsync(0);

        expect(FakeWorker.instances).toHaveLength(2);
        const siblingWorker = FakeWorker.instances[0];
        const failedWorker = FakeWorker.instances[1];
        if (!siblingWorker || !failedWorker) {
            throw new Error('Expected two dedicated annotation parse workers');
        }

        // The engine reads the document by range from the Blob: nothing is copied or transferred.
        const postedRequest = failedWorker.postMessageCalls[0]?.message as { payload: { source: Blob } } | undefined;
        expect(postedRequest?.payload.source).toBeInstanceOf(Blob);
        expect(postedRequest?.payload.source.size).toBe(failedSource.size);

        failedWorker.dispatchError(new Error('dedicated parse worker crashed'));
        await expect(failed).rejects.toThrow('dedicated parse worker crashed');

        const siblingResult = new Uint8Array([21, 22, 23, 24]);
        siblingWorker.dispatchMessage(createParseResponse(siblingWorker, siblingResult));
        await expect(sibling).resolves.toEqual({ data: siblingResult });

        expect(failureReporter.capture).toHaveBeenCalledOnce();
        expect(failedWorker.terminated).toBe(true);
        expect(siblingWorker.terminated).toBe(false);
    });

    it('removes the hidden print document when rendering prepared content fails before printing', async () => {
        vi.useRealTimers();
        const browserWindow = new Window({ settings: { disableIframePageLoading: true } });
        vi.stubGlobal('window', browserWindow);
        vi.stubGlobal('document', browserWindow.document);
        const printHandoff = vi.fn();
        Reflect.set(browserWindow, 'print', printHandoff);
        const notices: unknown[] = [];
        vi.stubGlobal('useToast', () => ({
            add: (notice: unknown) => {
                notices.push(notice);
                return { id: 'print-notice' };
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
                        blob: new Blob([Uint8Array.of(0x25, 0x50, 0x44, 0x46)], { type: 'application/pdf' }),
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
                return { id: 'print-notice' };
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
                return { blob: new Blob([Uint8Array.of(0x25, 0x50, 0x44, 0x46)]), assertCurrent: async () => undefined };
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
                return { id: 'print-notice' };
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
        const { settleBrowserWorkerResult } = await import('@app/platform/browser-api/settleBrowserWorkerResult');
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
            errorEnvelope?: { code: string; details?: { name?: string } };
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
            details: { name: 'NotReadableError' },
        });
        expect(notReadable!.message).not.toContain('NotReadableError');

        thrownError = Object.assign(new Error('Disk quota exhausted'), { code: 'QUOTA_EXCEEDED' });
        const coded = await dispatchRender(78);
        expect(coded).toBeInstanceOf(Error);
        expect(coded!.code).toBe('QUOTA_EXCEEDED');
        expect(coded!.errorEnvelope).toMatchObject({ code: 'QUOTA_EXCEEDED' });
        vi.doUnmock('@app/platform/browser-api/tryRunBrowserPageOpsWithWasm');
    });

    it('posts readPageDisplayList source by reference and validates commands, null, typed failures and malformed payloads', async () => {
        wasmJobTelemetryRing.clear();
        FakeWorker.autoRespond = false;
        const source = new Blob([Uint8Array.of(0x25, 0x50, 0x44, 0x46)]);

        for (const reply of [
            { commands: [] },
            { commands: null },
            { status: 'failed', error: { code: 'corrupt-xref', message: 'broken xref' } },
        ]) {
            const request = runBrowserPageOpsWorkerRequest('readPageDisplayList', { source, pageNumber: 3 });
            await vi.advanceTimersByTimeAsync(0);
            const worker = FakeWorker.lastInstance!;
            const posted = worker.postMessageCalls.at(-1)!;
            expect(posted.transfer).toEqual([]);
            expect(posted.message).toMatchObject({
                type: 'readPageDisplayList',
                payload: { pageNumber: 3 },
            });
            expect((posted.message as { payload: { source: unknown } }).payload.source).toBeInstanceOf(Blob);
            worker.dispatchMessage({
                id: workerRequestId(worker),
                type: 'readPageDisplayList',
                ok: true,
                data: reply,
            });
            await expect(request).resolves.toEqual(reply);
        }

        // The existing reusable page-ops worker handles all sequential requests without spawning extra workers.
        expect(FakeWorker.instances).toHaveLength(1);
        expect(wasmJobTelemetryRing.snapshot().map((entry) => entry.outcome)).toEqual(['ok', 'ok', 'native-error']);

        for (const malformed of [null, [], { commands: 'bad' }, { commands: null, extra: 1 }]) {
            const request = runBrowserPageOpsWorkerRequest('readPageDisplayList', { source, pageNumber: 1 });
            await vi.advanceTimersByTimeAsync(0);
            const worker = FakeWorker.lastInstance!;
            worker.dispatchMessage({
                id: workerRequestId(worker),
                type: 'readPageDisplayList',
                ok: true,
                data: malformed,
            });
            await expect(request).rejects.toThrow('Browser worker returned an invalid result');
        }
    });

    it('honors readPageDisplayList cancellation and worker admission without spawning beyond the pool', async () => {
        FakeWorker.autoRespond = false;
        const source = new Blob([Uint8Array.of(1, 2, 3)]);

        const preAborted = new AbortController();
        const preAbortReason = new Error('page changed before dispatch');
        preAborted.abort(preAbortReason);
        await expect(
            runBrowserPageOpsWorkerRequest('readPageDisplayList', { source, pageNumber: 1 }, { signal: preAborted.signal }),
        ).rejects.toBe(preAbortReason);
        expect(FakeWorker.instances).toHaveLength(0);

        const canceledController = new AbortController();
        const canceled = runBrowserPageOpsWorkerRequest(
            'readPageDisplayList',
            { source, pageNumber: 1 },
            { signal: canceledController.signal, admissionPriority: 'interactive' },
        );
        const sibling = runBrowserPageOpsWorkerRequest('readPageDisplayList', { source, pageNumber: 2 }, { admissionPriority: 'batch' });
        const queued = runBrowserPageOpsWorkerRequest('readPageDisplayList', { source, pageNumber: 3 }, { admissionPriority: 'batch' });
        await vi.advanceTimersByTimeAsync(0);

        // Two reusable workers admit the first two requests; the third waits for admission.
        expect(FakeWorker.instances).toHaveLength(2);
        const canceledWorker = FakeWorker.instances[0]!;
        const siblingWorker = FakeWorker.instances[1]!;

        const cancelReason = new Error('navigation canceled display list');
        canceledController.abort(cancelReason);
        await expect(canceled).rejects.toBe(cancelReason);
        expect(canceledWorker.terminated).toBe(true);
        expect(siblingWorker.terminated).toBe(false);

        // Late reply from the canceled worker is ignored.
        canceledWorker.dispatchMessage({
            id: workerRequestId(canceledWorker),
            type: 'readPageDisplayList',
            ok: true,
            data: { commands: [] },
        });

        await vi.advanceTimersByTimeAsync(0);
        // The freed slot admits the queued third request onto a replacement worker for the terminated slot.
        expect(FakeWorker.instances).toHaveLength(3);
        const queuedWorker = FakeWorker.instances[2]!;

        siblingWorker.dispatchMessage({
            id: workerRequestId(siblingWorker),
            type: 'readPageDisplayList',
            ok: true,
            data: { commands: null },
        });
        queuedWorker.dispatchMessage({
            id: workerRequestId(queuedWorker),
            type: 'readPageDisplayList',
            ok: true,
            data: { commands: [] },
        });

        await expect(sibling).resolves.toEqual({ commands: null });
        await expect(queued).resolves.toEqual({ commands: [] });
        expect(siblingWorker.terminated).toBe(false);
        expect(queuedWorker.terminated).toBe(false);
    });

    it('refuses main-thread fallback for readPageDisplayList when workers are unavailable so the source is never copied whole', async () => {
        vi.stubGlobal('Worker', undefined);
        const wholeRead = vi.fn(() => Promise.reject(new Error('must never read document whole')));
        const source = Object.assign(new Blob([Uint8Array.of(1, 2, 3, 4)]), { arrayBuffer: wholeRead });

        await expect(runBrowserPageOpsWorkerRequest('readPageDisplayList', { source, pageNumber: 1 })).rejects.toBeInstanceOf(
            BrowserPageOpsWorkerUnavailableError,
        );
        expect(wholeRead).not.toHaveBeenCalled();
    });

    it('posts decodePageImage source by reference and validates pixels, null, typed failures and malformed payloads', async () => {
        wasmJobTelemetryRing.clear();
        FakeWorker.autoRespond = false;
        const source = new Blob([Uint8Array.of(0x25, 0x50, 0x44, 0x46)]);
        const imageRequest = { pageNumber: 3, resource: 'Im0', width: 2, height: 2 };
        const pixels = Uint8Array.from({ length: 16 }, (_, i) => i);

        for (const reply of [
            { pixels },
            { pixels: null },
            { status: 'failed', error: { code: 'too-large', message: 'image exceeds budget' } },
        ]) {
            const pending = runBrowserPageOpsWorkerRequest('decodePageImage', { source, request: imageRequest });
            await vi.advanceTimersByTimeAsync(0);
            const worker = FakeWorker.lastInstance!;
            const posted = worker.postMessageCalls.at(-1)!;
            expect(posted.transfer).toEqual([]);
            expect(posted.message).toMatchObject({
                type: 'decodePageImage',
                payload: { request: imageRequest },
            });
            expect((posted.message as { payload: { source: unknown } }).payload.source).toBeInstanceOf(Blob);
            worker.dispatchMessage({
                id: workerRequestId(worker),
                type: 'decodePageImage',
                ok: true,
                data: reply,
            });
            await expect(pending).resolves.toEqual(reply);
        }

        expect(FakeWorker.instances).toHaveLength(1);
        expect(wasmJobTelemetryRing.snapshot().map((entry) => entry.outcome)).toEqual(['ok', 'ok', 'native-error']);

        for (const malformed of [
            null,
            [],
            {},
            { pixels: new Uint8Array(0) },
            { pixels: new Uint8Array(3) },
            { pixels: 'not-bytes' },
            { pixels: null, extra: 1 },
        ]) {
            const pending = runBrowserPageOpsWorkerRequest('decodePageImage', { source, request: imageRequest });
            await vi.advanceTimersByTimeAsync(0);
            const worker = FakeWorker.lastInstance!;
            worker.dispatchMessage({
                id: workerRequestId(worker),
                type: 'decodePageImage',
                ok: true,
                data: malformed,
            });
            await expect(pending).rejects.toThrow('Browser worker returned an invalid result');
        }
    });

    it('honors decodePageImage cancellation and worker admission without spawning beyond the pool', async () => {
        FakeWorker.autoRespond = false;
        const source = new Blob([Uint8Array.of(1, 2, 3)]);
        const imageRequest = (pageNumber: number) => ({ pageNumber, resource: 'Im0', width: 1, height: 1 });

        const preAborted = new AbortController();
        const preAbortReason = new Error('page changed before decode dispatch');
        preAborted.abort(preAbortReason);
        await expect(
            runBrowserPageOpsWorkerRequest('decodePageImage', { source, request: imageRequest(1) }, { signal: preAborted.signal }),
        ).rejects.toBe(preAbortReason);
        expect(FakeWorker.instances).toHaveLength(0);

        const canceledController = new AbortController();
        const canceled = runBrowserPageOpsWorkerRequest(
            'decodePageImage',
            { source, request: imageRequest(1) },
            { signal: canceledController.signal, admissionPriority: 'interactive' },
        );
        const sibling = runBrowserPageOpsWorkerRequest(
            'decodePageImage',
            { source, request: imageRequest(2) },
            { admissionPriority: 'batch' },
        );
        const queued = runBrowserPageOpsWorkerRequest(
            'decodePageImage',
            { source, request: imageRequest(3) },
            { admissionPriority: 'batch' },
        );
        await vi.advanceTimersByTimeAsync(0);

        expect(FakeWorker.instances).toHaveLength(2);
        const canceledWorker = FakeWorker.instances[0]!;
        const siblingWorker = FakeWorker.instances[1]!;

        const cancelReason = new Error('navigation canceled image decode');
        canceledController.abort(cancelReason);
        await expect(canceled).rejects.toBe(cancelReason);
        expect(canceledWorker.terminated).toBe(true);
        expect(siblingWorker.terminated).toBe(false);

        canceledWorker.dispatchMessage({
            id: workerRequestId(canceledWorker),
            type: 'decodePageImage',
            ok: true,
            data: { pixels: new Uint8Array([1, 2, 3, 4]) },
        });

        await vi.advanceTimersByTimeAsync(0);
        expect(FakeWorker.instances).toHaveLength(3);
        const queuedWorker = FakeWorker.instances[2]!;

        const queuedPixels = new Uint8Array([9, 8, 7, 6]);
        siblingWorker.dispatchMessage({
            id: workerRequestId(siblingWorker),
            type: 'decodePageImage',
            ok: true,
            data: { pixels: null },
        });
        queuedWorker.dispatchMessage({
            id: workerRequestId(queuedWorker),
            type: 'decodePageImage',
            ok: true,
            data: { pixels: queuedPixels },
        });

        await expect(sibling).resolves.toEqual({ pixels: null });
        await expect(queued).resolves.toEqual({ pixels: queuedPixels });
        expect(siblingWorker.terminated).toBe(false);
        expect(queuedWorker.terminated).toBe(false);
    });

    it('refuses main-thread fallback for decodePageImage when workers are unavailable so the source is never copied whole', async () => {
        vi.stubGlobal('Worker', undefined);
        const wholeRead = vi.fn(() => Promise.reject(new Error('must never read document whole')));
        const source = Object.assign(new Blob([Uint8Array.of(1, 2, 3, 4)]), { arrayBuffer: wholeRead });

        await expect(
            runBrowserPageOpsWorkerRequest('decodePageImage', {
                source,
                request: { pageNumber: 1, resource: 'Im0', width: 2, height: 2 },
            }),
        ).rejects.toBeInstanceOf(BrowserPageOpsWorkerUnavailableError);
        expect(wholeRead).not.toHaveBeenCalled();
    });

    it('posts readViewerData source by reference, validates matching/unsupported/failure replies, and rejects malformed or mismatched payloads', async () => {
        wasmJobTelemetryRing.clear();
        FakeWorker.autoRespond = false;
        const source = new Blob([Uint8Array.of(0x25, 0x50, 0x44, 0x46)]);
        const query = { kind: 'page' as const, pageNumber: 3 };
        const pageReply = {
            kind: 'page' as const,
            pageNumber: 3,
            ref: { num: 9, gen: 0 },
            view: [0, 0, 612, 792] as [number, number, number, number],
            rotation: 0 as const,
            userUnit: 1,
            hasAnnotations: false,
            hasStructure: false,
        };

        for (const reply of [
            pageReply,
            { kind: 'unsupported' as const },
            { status: 'failed' as const, error: { code: 'too-large', message: 'viewer data exceeds budget' } },
        ]) {
            const pending = runBrowserPageOpsWorkerRequest('readViewerData', { source, query });
            await vi.advanceTimersByTimeAsync(0);
            const worker = FakeWorker.lastInstance!;
            const posted = worker.postMessageCalls.at(-1)!;
            expect(posted.transfer).toEqual([]);
            expect(posted.message).toMatchObject({
                type: 'readViewerData',
                payload: { query },
            });
            expect((posted.message as { payload: { source: unknown } }).payload.source).toBeInstanceOf(Blob);
            worker.dispatchMessage({
                id: workerRequestId(worker),
                type: 'readViewerData',
                ok: true,
                data: reply,
            });
            await expect(pending).resolves.toEqual(reply);
        }

        expect(FakeWorker.instances).toHaveLength(1);
        expect(wasmJobTelemetryRing.snapshot().map((entry) => entry.outcome)).toEqual(['ok', 'ok', 'native-error']);

        for (const invalid of [
            null,
            {},
            { kind: 'labels', labels: null },
            { ...pageReply, pageNumber: 4 },
            { kind: 'unsupported', extra: 1 },
        ]) {
            const pending = runBrowserPageOpsWorkerRequest('readViewerData', { source, query });
            await vi.advanceTimersByTimeAsync(0);
            const worker = FakeWorker.lastInstance!;
            worker.dispatchMessage({
                id: workerRequestId(worker),
                type: 'readViewerData',
                ok: true,
                data: invalid,
            });
            await expect(pending).rejects.toThrow('Browser worker returned an invalid result');
        }
    });

    it('honors readViewerData cancellation and refuses main-thread fallback when workers are unavailable', async () => {
        FakeWorker.autoRespond = false;
        const source = new Blob([Uint8Array.of(1, 2, 3)]);
        const preAborted = new AbortController();
        const preAbortReason = new Error('page changed before viewer data dispatch');
        preAborted.abort(preAbortReason);
        await expect(
            runBrowserPageOpsWorkerRequest('readViewerData', { source, query: { kind: 'document' } }, { signal: preAborted.signal }),
        ).rejects.toBe(preAbortReason);
        expect(FakeWorker.instances).toHaveLength(0);

        const controller = new AbortController();
        const pending = runBrowserPageOpsWorkerRequest(
            'readViewerData',
            { source, query: { kind: 'document' } },
            { signal: controller.signal },
        );
        await vi.advanceTimersByTimeAsync(0);
        const worker = FakeWorker.lastInstance!;
        const cancelReason = new Error('navigation canceled viewer data');
        controller.abort(cancelReason);
        await expect(pending).rejects.toBe(cancelReason);
        expect(worker.terminated).toBe(true);

        vi.stubGlobal('Worker', undefined);
        const wholeRead = vi.fn(() => Promise.reject(new Error('must never read document whole')));
        const trackedSource = Object.assign(new Blob([Uint8Array.of(1, 2, 3, 4)]), { arrayBuffer: wholeRead });
        await expect(
            runBrowserPageOpsWorkerRequest('readViewerData', { source: trackedSource, query: { kind: 'document' } }),
        ).rejects.toBeInstanceOf(BrowserPageOpsWorkerUnavailableError);
        expect(wholeRead).not.toHaveBeenCalled();
    });
});
