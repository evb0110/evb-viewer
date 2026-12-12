import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

const failureReceipt = {
    eventId: '0123456789abcdef0123456789abcdef',
    code: 'RENDERER_SEARCH_WORKER_FAILED',
    occurredAt: 1,
    severity: 'error',
};
const failureReporter = { capture: vi.fn(() => failureReceipt) };

vi.mock('@app/utils/failureReporter', () => ({ captureRendererFailure: failureReporter.capture }));

class FakeWorker {
    public static lastInstance: FakeWorker | null = null;
    public static instances: FakeWorker[] = [];
    public static responder:
        | ((
              worker: FakeWorker,
              request: {
                  id: number;
                  type: string;
                  payload: Record<string, unknown>;
              },
          ) => void)
        | null = null;

    public readonly postMessageCalls: unknown[] = [];

    private readonly messageHandlers = new Set<(event: MessageEvent) => void>();

    private readonly errorHandlers = new Set<(event: ErrorEvent) => void>();

    public constructor(_scriptUrl: string | URL, _options?: WorkerOptions) {
        FakeWorker.lastInstance = this;
        FakeWorker.instances.push(this);
    }

    public addEventListener(type: string, handler: EventListenerOrEventListenerObject | null) {
        if (typeof handler !== 'function') {
            return;
        }
        if (type === 'message') {
            this.messageHandlers.add(handler as (event: MessageEvent) => void);
        }
        if (type === 'error') {
            this.errorHandlers.add(handler);
        }
    }

    public removeEventListener(type: string, handler: EventListenerOrEventListenerObject | null) {
        if (typeof handler !== 'function') {
            return;
        }
        if (type === 'message') {
            this.messageHandlers.delete(handler as (event: MessageEvent) => void);
        }
        if (type === 'error') {
            this.errorHandlers.delete(handler);
        }
    }

    public postMessage(message: unknown) {
        this.postMessageCalls.push(message);
        const request = message as {
            id: number;
            type: string;
            payload: Record<string, unknown>;
        };

        if (FakeWorker.responder) {
            FakeWorker.responder(this, request);
            return;
        }

        queueMicrotask(() => {
            this.dispatchMessage({
                id: request.id,
                type: request.type,
                ok: true,
                data: {
                    matches: [
                        {
                            pageMatchIndex: 0,
                            startOffset: 0,
                            endOffset: 5,
                        },
                    ],
                    truncated: false,
                    matchCount: 1,
                    matchingMs: 0,
                },
            });
        });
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

    public dispatchEvent(_event: Event) {
        return false;
    }

    public terminate() {}
}

describe('browserSearchWorkerClient', () => {
    beforeEach(() => {
        vi.restoreAllMocks();
        vi.resetModules();
        vi.useRealTimers();
        FakeWorker.lastInstance = null;
        FakeWorker.instances = [];
        FakeWorker.responder = null;
        failureReporter.capture.mockClear();
        vi.unstubAllGlobals();
        vi.stubGlobal('window', {});
        vi.stubGlobal('navigator', { hardwareConcurrency: 4 });
        vi.stubGlobal('Worker', FakeWorker);
    });

    afterEach(() => {
        vi.useRealTimers();
    });

    function pageMatchRequest(text: string, query = 'alpha') {
        return {
            text,
            query,
            options: {
                matchCase: true,
                wholeWord: false,
                useRegex: false,
            },
            maxMatches: 2,
        };
    }

    it('accepts only the current terminal Search telemetry and keeps it out of the result', async () => {
        const { createBrowserSearchWorkerRequest } = await import('@app/platform/browser-api/browserSearchWorkerClient');
        const { wasmJobTelemetryRing } = await import('@wasm-runtime/wasmJobTelemetry');
        const data = { matches: [], truncated: false, matchCount: 0, matchingMs: 0 };
        FakeWorker.responder = (worker, { id, type }) =>
            queueMicrotask(() => {
                worker.dispatchMessage({
                    id: id - 1,
                    type,
                    ok: false,
                    error: 'stale private search',
                    telemetry: { phases: { executeMs: 900 }, trapped: true, trap: { functionIndex: 1, moduleOffset: 1 } },
                });
                worker.dispatchMessage({ id, started: true });
                worker.dispatchMessage({
                    id,
                    type,
                    ok: true,
                    data,
                    generation: 1,
                    scope: 'search',
                    peakLinearBytes: 65536,
                    retainedLinearBytes: 65536,
                    telemetry: { phases: { executeMs: 2, compileReadyMs: 0 }, searchText: 'private search' },
                });
            });

        await expect(createBrowserSearchWorkerRequest('matchPageText', pageMatchRequest('private search')).promise).resolves.toEqual(data);
        expect(wasmJobTelemetryRing.snapshot()).toMatchObject([
            {
                engine: 'search',
                host: 'browser',
                outcome: 'ok',
                trap: null,
                phases: { queueMs: expect.any(Number), compileReadyMs: 0, executeMs: 2, releaseMs: expect.any(Number) },
            },
        ]);
        expect(JSON.stringify(wasmJobTelemetryRing.snapshot())).not.toContain('private search');
        expect(failureReporter.capture).not.toHaveBeenCalled();
    });

    it('rejects a matching-id success response with invalid result data', async () => {
        FakeWorker.responder = (worker, request) => {
            queueMicrotask(() => {
                worker.dispatchMessage({
                    id: request.id,
                    type: request.type,
                    ok: true,
                    data: {
                        matches: [
                            {
                                pageMatchIndex: 0,
                                startOffset: 5,
                                endOffset: 5,
                            },
                        ],
                        truncated: false,
                        matchCount: 1,
                        matchingMs: 0,
                    },
                });
            });
        };
        const { createBrowserSearchWorkerRequest } = await import('@app/platform/browser-api/browserSearchWorkerClient');

        await expect(createBrowserSearchWorkerRequest('matchPageText', pageMatchRequest('alpha')).promise).rejects.toThrow(
            'Browser search worker returned an invalid result',
        );
    });

    it('returns worker page matches and preserves the regex-limit error type', async () => {
        FakeWorker.responder = (worker, request) => {
            queueMicrotask(() => {
                if (request.type === 'matchPageText' && request.payload.query === 'needle') {
                    worker.dispatchMessage({
                        id: request.id,
                        type: request.type,
                        ok: true,
                        data: {
                            matches: [
                                {
                                    pageMatchIndex: 0,
                                    startOffset: 3,
                                    endOffset: 9,
                                },
                            ],
                            truncated: false,
                            matchCount: 1,
                            matchingMs: 0,
                        },
                    });
                    return;
                }
                worker.dispatchMessage({
                    id: request.id,
                    ok: false,
                    error: 'Invalid search regex: pattern is too complex for document search',
                    errorCode: 'SEARCH_REGEX_LIMIT',
                });
            });
        };
        const { createBrowserSearchWorkerRequest } = await import('@app/platform/browser-api/browserSearchWorkerClient');

        await expect(
            createBrowserSearchWorkerRequest('matchPageText', {
                text: '😀 needle',
                query: 'needle',
                options: {
                    matchCase: true,
                    wholeWord: false,
                    useRegex: true,
                },
                maxMatches: 2,
            }).promise,
        ).resolves.toEqual({
            matches: [
                {
                    pageMatchIndex: 0,
                    startOffset: 3,
                    endOffset: 9,
                },
            ],
            truncated: false,
            matchCount: 1,
            matchingMs: 0,
        });

        const failedRequest = createBrowserSearchWorkerRequest('matchPageText', {
            text: 'aaaa',
            query: '(a+)+$',
            options: {
                matchCase: true,
                wholeWord: false,
                useRegex: true,
            },
            maxMatches: 2,
        }).promise;
        await expect(failedRequest).rejects.toMatchObject({
            name: 'SearchRegexLimitError',
            code: 'SEARCH_REGEX_LIMIT',
        });
        expect(failureReporter.capture).not.toHaveBeenCalled();
    });

    it('ignores a late result from a canceled request before resolving its replacement', async () => {
        FakeWorker.responder = () => {};
        const { cancelBrowserSearchWorkerRequest, createBrowserSearchWorkerRequest } =
            await import('@app/platform/browser-api/browserSearchWorkerClient');
        const staleRequest = createBrowserSearchWorkerRequest('matchPageText', {
            text: 'stale',
            query: 'stale',
            options: {
                matchCase: true,
                wholeWord: false,
                useRegex: false,
            },
            maxMatches: 2,
        });
        const staleFailure = expect(staleRequest.promise).rejects.toThrow('ERR_BROWSER_SEARCH_CANCELED');
        cancelBrowserSearchWorkerRequest(staleRequest.requestId);
        await staleFailure;

        const replacementRequest = createBrowserSearchWorkerRequest('matchPageText', {
            text: 'replacement',
            query: 'replacement',
            options: {
                matchCase: true,
                wholeWord: false,
                useRegex: false,
            },
            maxMatches: 2,
        });
        const worker = FakeWorker.lastInstance;
        if (!worker) {
            throw new Error('Expected a browser search worker');
        }
        worker.dispatchMessage({
            id: staleRequest.requestId,
            type: 'matchPageText',
            ok: true,
            data: {
                matches: [
                    {
                        pageMatchIndex: 0,
                        startOffset: 0,
                        endOffset: 5,
                    },
                ],
                truncated: false,
                matchCount: 1,
                matchingMs: 0,
            },
        });
        worker.dispatchMessage({
            id: replacementRequest.requestId,
            type: 'matchPageText',
            ok: true,
            data: {
                matches: [
                    {
                        pageMatchIndex: 0,
                        startOffset: 0,
                        endOffset: 11,
                    },
                ],
                truncated: false,
                matchCount: 1,
                matchingMs: 0,
            },
        });

        await expect(replacementRequest.promise).resolves.toEqual({
            matches: [
                {
                    pageMatchIndex: 0,
                    startOffset: 0,
                    endOffset: 11,
                },
            ],
            truncated: false,
            matchCount: 1,
            matchingMs: 0,
        });
    });

    it('rejects admitted and waiting requests on a page reset and admits a later search', async () => {
        const target = new EventTarget();
        vi.stubGlobal('window', target);
        FakeWorker.responder = () => {};
        const { createBrowserSearchWorkerRequest } = await import('@app/platform/browser-api/browserSearchWorkerClient');
        const requests = Array.from({ length: 4 }, () => createBrowserSearchWorkerRequest('matchPageText', pageMatchRequest('waiting')));
        const outcomes = requests.map((request) => request.promise.catch((error) => error));
        target.dispatchEvent(Object.assign(new Event('pagehide'), { persisted: false }));
        for (const outcome of outcomes) {
            expect(await outcome).toMatchObject({
                name: 'AbortError',
                code: 'BROWSER_WORKER_RESET',
            });
        }
        expect(FakeWorker.instances).toHaveLength(2);
        const later = createBrowserSearchWorkerRequest('matchPageText', pageMatchRequest('later'));
        FakeWorker.lastInstance?.dispatchMessage({
            id: later.requestId,
            type: 'matchPageText',
            ok: true,
            data: {
                matches: [],
                truncated: false,
                matchCount: 0,
                matchingMs: 0,
            },
        });
        await expect(later.promise).resolves.toMatchObject({ matchCount: 0 });
    });

    it('strips documentKey from a queued search request at dispatch time if eviction occurred while waiting', async () => {
        vi.stubGlobal('navigator', { hardwareConcurrency: 2 });
        FakeWorker.responder = () => {};
        const { createBrowserSearchWorkerRequest, evictBrowserSearchWorkerCache } =
            await import('@app/platform/browser-api/browserSearchWorkerClient');

        // Saturate the single-worker pool so the search request waits in BrowserWorkerRequestOwner's queue.
        const busy = createBrowserSearchWorkerRequest('matchPageText', pageMatchRequest('busy'));
        expect(FakeWorker.instances).toHaveLength(1);
        const worker = FakeWorker.instances[0]!;

        const queuedSearch = createBrowserSearchWorkerRequest(
            'search',
            {
                documentKey: 'browser://doc/queued',
                indexBytes: new Uint8Array([1, 2, 3, 4]),
                documentRevision: 'rev-1',
                query: 'needle',
                options: { matchCase: false, wholeWord: false, useRegex: false },
                limit: 50,
                contextChars: 20,
            },
            { affinityKey: 'browser://doc/queued' },
        );
        // Queued search has not yet been posted to the worker.
        expect(worker.postMessageCalls.some((msg) => (msg as { id?: number }).id === queuedSearch.requestId)).toBe(false);

        // Eviction arrives while queuedSearch is still waiting for the busy worker.
        evictBrowserSearchWorkerCache('browser://doc/queued');

        // Complete the busy request so queuedSearch is dispatched.
        worker.dispatchMessage({
            id: busy.requestId,
            type: 'matchPageText',
            ok: true,
            data: { matches: [], truncated: false, matchCount: 0, matchingMs: 0 },
        });
        await busy.promise;

        const dispatchedSearch = worker.postMessageCalls.find((msg) => (msg as { id?: number }).id === queuedSearch.requestId) as
            { id: number; payload: { documentKey?: string; indexBytes?: Uint8Array } } | undefined;
        expect(dispatchedSearch).toBeDefined();
        expect(dispatchedSearch!.payload.documentKey).toBeUndefined();
        expect(dispatchedSearch!.payload.indexBytes).toBeInstanceOf(Uint8Array);

        worker.dispatchMessage({
            id: queuedSearch.requestId,
            type: 'search',
            ok: true,
            data: {
                results: [],
                truncated: false,
                pageCount: 1,
                coverage: { pageCount: 1, pagesScanned: 1, pagesWritten: 1, truncated: false, missingTextPageSample: [] },
            },
        });
        await expect(queuedSearch.promise).resolves.toMatchObject({ results: [], truncated: false });
    });
});
