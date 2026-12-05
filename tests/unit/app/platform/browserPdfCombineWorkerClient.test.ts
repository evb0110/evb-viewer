import {beforeEach, describe, expect, it, vi} from 'vitest';
import {parseBrowserPdfCombineWorkerRequest} from '@contracts/browserPdfCombineWorker';

const failureReceipt = {
    eventId: '0123456789abcdef0123456789abcdef',
    code: 'RENDERER_PDF_COMBINE_OPERATION_FAILED',
    occurredAt: 1,
    severity: 'error',
};
const failureReporter = {capture: vi.fn(() => failureReceipt)};

vi.mock('@app/utils/failureReporter', () => ({captureRendererFailure: failureReporter.capture}));

class FakeWorker {
    public static lastInstance: FakeWorker | null = null;
    public static instances: FakeWorker[] = [];
    public static responder:
        | ((
              worker: FakeWorker,
              request: {
                  id: number;
                  type: string;
              },
          ) => void)
        | null = null;

    public readonly postMessageCalls: Array<{
        message: unknown;
        transfer: Transferable[];
    }> = [];

    private readonly messageHandlers = new Set<(event: MessageEvent) => void>();
    private readonly errorHandlers = new Set<(event: ErrorEvent) => void>();

    public constructor(_scriptUrl: string | URL, _options?: WorkerOptions) {
        FakeWorker.lastInstance = this;
        FakeWorker.instances.push(this);
    }

    public addEventListener(type: string, handler: EventListenerOrEventListenerObject | null) {
        if (type !== 'message' || typeof handler !== 'function') {
            if (type === 'error' && typeof handler === 'function') {
                this.errorHandlers.add(handler as (event: ErrorEvent) => void);
            }
            return;
        }
        this.messageHandlers.add(handler as (event: MessageEvent) => void);
    }

    public removeEventListener(type: string, handler: EventListenerOrEventListenerObject | null) {
        if (type !== 'message' || typeof handler !== 'function') {
            if (type === 'error' && typeof handler === 'function') {
                this.errorHandlers.delete(handler as (event: ErrorEvent) => void);
            }
            return;
        }
        this.messageHandlers.delete(handler as (event: MessageEvent) => void);
    }

    public postMessage(message: unknown, transfer: Transferable[]) {
        this.postMessageCalls.push({
            message,
            transfer,
        });

        const request = message as {
            id: number;
            type: string;
        };

        if (FakeWorker.responder) {
            FakeWorker.responder(this, request);
            return;
        }

        queueMicrotask(() => {
            const data = new Uint8Array([0x25, 0x50, 0x44, 0x46, 0x2d, 0x31, 0x2e, 0x37]);
            const event = {
                data: {
                    id: request.id,
                    type: request.type,
                    ok: true,
                    data,
                },
            } as MessageEvent;
            this.messageHandlers.forEach((handler) => handler(event));
        });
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

    public dispatchEvent(_event: Event) {
        return false;
    }

    public terminate() {}
}

describe('browserPdfCombineWorkerClient', () => {
    beforeEach(() => {
        vi.resetModules();
        vi.unstubAllGlobals();
        vi.useRealTimers();
        FakeWorker.lastInstance = null;
        FakeWorker.instances = [];
        FakeWorker.responder = null;
        failureReporter.capture.mockClear();
        vi.stubGlobal('window', {});
        vi.stubGlobal('navigator', {hardwareConcurrency: 4});
        vi.stubGlobal('Worker', FakeWorker);
    });

    it('waits for weighted admission before copying input and parks one charge per completed combine', async () => {
        vi.stubGlobal('navigator', {hardwareConcurrency: 2, deviceMemory: 4});
        const {browserHeavyWorkerAdmission: admission} = await import('@app/platform/browser-api/browserWorkerAdmission');
        const {runBrowserPdfCombineWorkerRequest} = await import('@app/platform/browser-api/browserPdfCombineWorkerClient');
        const releaseOcr = await admission.acquire({category: 'ocr', priority: 'batch'});
        const mib = 1024 ** 2;
        const input = Uint8Array.of(0, 1, 2, 0).subarray(1, 3);
        const copy = vi.spyOn(input, 'slice');
        FakeWorker.responder = () => {};
        const payload = {inputs: [{fileName: 'sample.pdf', data: input}]};
        const first = runBrowserPdfCombineWorkerRequest('combinePdfs', payload);
        expect(admission.snapshot()).toMatchObject({active: 1, queuedBatch: 1, activeResidentBytes: 0});
        expect(FakeWorker.instances).toHaveLength(0);
        expect(copy).not.toHaveBeenCalled();

        releaseOcr();
        await vi.waitFor(() => expect(FakeWorker.lastInstance?.postMessageCalls).toHaveLength(1));
        const worker = FakeWorker.lastInstance!;
        const data = new TextEncoder().encode('%PDF-combined');
        const reply = (index: number, peakMiB: number) => {
            const request = worker.postMessageCalls[index]?.message as {id: number; type: string};
            worker.dispatchMessage({
                id: request.id,
                type: request.type,
                ok: true,
                data,
                memory: {scope: 'image-combine', generation: 1, peakLinearBytes: peakMiB * mib, retainedLinearBytes: 0},
            });
        };
        expect(admission.snapshot()).toMatchObject({active: 1, activeByCategory: {'pdf-image-combine': 1}, activeResidentBytes: 256 * mib});
        reply(0, 160);
        await expect(first).resolves.toEqual({data});
        expect(admission.snapshot()).toMatchObject({active: 0, parkedLanes: 1, parkedResidentBytes: 160 * mib});

        const second = runBrowserPdfCombineWorkerRequest('combinePdfs', payload);
        expect(worker.postMessageCalls).toHaveLength(2);
        expect(FakeWorker.instances).toHaveLength(1);
        expect(admission.snapshot()).toMatchObject({active: 1, parkedLanes: 0, activeResidentBytes: 256 * mib});
        reply(1, 96);
        await expect(second).resolves.toEqual({data});
        expect(admission.snapshot()).toMatchObject({active: 0, parkedLanes: 1, parkedResidentBytes: 160 * mib});
    });

    it('starts a fresh batch lane when the previous peak alone exceeds its ceiling', async () => {
        vi.stubGlobal('navigator', {hardwareConcurrency: 2, deviceMemory: 4});
        const {browserHeavyWorkerAdmission: admission} = await import('@app/platform/browser-api/browserWorkerAdmission');
        const {runBrowserPdfCombineWorkerRequest} = await import('@app/platform/browser-api/browserPdfCombineWorkerClient');
        const mib = 1024 ** 2;
        const payload = {inputs: [{fileName: 'oversized.pdf', data: Uint8Array.of(1)}]};
        const data = new TextEncoder().encode('%PDF-combined');
        FakeWorker.responder = (worker, {id, type}) =>
            queueMicrotask(() =>
                worker.dispatchMessage({
                    id,
                    type,
                    ok: true,
                    data,
                    memory: {
                        scope: 'image-combine',
                        generation: 1,
                        peakLinearBytes: (FakeWorker.instances.length === 1 ? 300 : 96) * mib,
                        retainedLinearBytes: 0,
                    },
                }),
            );
        await expect(runBrowserPdfCombineWorkerRequest('combinePdfs', payload)).resolves.toEqual({data});
        expect(admission.snapshot()).toMatchObject({active: 0, parkedResidentBytes: 300 * mib});
        const terminate = vi.spyOn(FakeWorker.lastInstance!, 'terminate');
        const controller = new AbortController();
        const next = runBrowserPdfCombineWorkerRequest('combinePdfs', payload, controller.signal);
        void next.catch(() => undefined);
        try {
            expect(terminate).toHaveBeenCalledOnce();
            await expect(next).resolves.toEqual({data});
            expect(FakeWorker.instances).toHaveLength(2);
            expect(admission.snapshot()).toMatchObject({active: 0, queuedBatch: 0, parkedResidentBytes: 96 * mib});
        } finally {
            controller.abort();
        }
    });

    it('expires a queued combine at its caller deadline before spawning or transferring', async () => {
        vi.useFakeTimers();
        try {
            vi.stubGlobal('navigator', {hardwareConcurrency: 2, deviceMemory: 4});
            const {browserHeavyWorkerAdmission: admission} = await import('@app/platform/browser-api/browserWorkerAdmission');
            const {runBrowserPdfCombineWorkerRequest} = await import('@app/platform/browser-api/browserPdfCombineWorkerClient');
            const releaseOcr = await admission.acquire({category: 'ocr', priority: 'batch'});
            try {
                const input = Uint8Array.of(0, 1, 0).subarray(1, 2);
                const copy = vi.spyOn(input, 'slice');
                const run = runBrowserPdfCombineWorkerRequest(
                    'combinePdfs',
                    {
                        inputs: [{fileName: 'sample.pdf', data: input}],
                    },
                    undefined,
                    {timeoutMs: 100},
                );
                const settled = vi.fn();
                void run.then(() => settled('resolved'), settled);
                expect(admission.snapshot().queuedBatch).toBe(1);
                await vi.advanceTimersByTimeAsync(100);
                expect(settled).toHaveBeenCalledWith(expect.objectContaining({message: expect.stringContaining('after 100ms')}));
                expect(admission.snapshot()).toMatchObject({active: 1, queuedBatch: 0, activeResidentBytes: 0});
                expect(FakeWorker.instances).toHaveLength(0);
                expect(copy).not.toHaveBeenCalled();
            } finally {
                releaseOcr();
            }
        } finally {
            vi.useRealTimers();
        }
    });

    it('posts cloned PDF buffers to the worker and returns the combined result', async () => {
        const {cloneCombineWorkerInput, runBrowserPdfCombineWorkerRequest} =
            await import('@app/platform/browser-api/browserPdfCombineWorkerClient');

        const firstSource = new Uint8Array([0, 1, 2, 3, 4]);
        const secondSource = new Uint8Array([0, 4, 5, 6, 7]);
        const first = firstSource.subarray(1, 4);
        const second = secondSource.subarray(1, 4);
        const result = await runBrowserPdfCombineWorkerRequest('combinePdfs', {
            inputs: [cloneCombineWorkerInput('first.pdf', first), cloneCombineWorkerInput('second.pdf', second)],
        });

        expect(result.data).toEqual(new Uint8Array([0x25, 0x50, 0x44, 0x46, 0x2d, 0x31, 0x2e, 0x37]));
        const worker = FakeWorker.lastInstance;
        expect(worker?.postMessageCalls).toHaveLength(1);
        const firstCall = worker?.postMessageCalls[0];
        expect(firstCall?.transfer).toHaveLength(2);
        const request = firstCall?.message as {payload: {inputs: Array<{data: Uint8Array}>}};
        expect(request.payload.inputs[0]?.data.buffer).not.toBe(first.buffer);
        expect(request.payload.inputs[1]?.data.buffer).not.toBe(second.buffer);
    });

    it('admits transferable compact page specs without duplicating them as file inputs', async () => {
        const data = new TextEncoder().encode('P6\n1 1\n255\nRGB');
        const payload = {
            inputs: [],
            wasmImagePreprocessing: {
                pageSpecs: [
                    {
                        kind: 'image' as const,
                        pageSize: {
                            widthPoints: 72,
                            heightPoints: 36,
                        },
                        jpegQuality: 85,
                        ppiCap: 300,
                        image: {
                            fileName: 'page.ppm',
                            data,
                        },
                    },
                ],
            },
        };
        expect(
            parseBrowserPdfCombineWorkerRequest({
                id: 1,
                type: 'combinePdfs',
                payload,
            }),
        ).toEqual({
            id: 1,
            type: 'combinePdfs',
            payload,
        });
        expect(
            parseBrowserPdfCombineWorkerRequest({
                id: 1,
                type: 'combinePdfs',
                payload: {inputs: []},
            }),
        ).toBeNull();

        const {runBrowserPdfCombineWorkerRequest} = await import('@app/platform/browser-api/browserPdfCombineWorkerClient');
        await expect(runBrowserPdfCombineWorkerRequest('combinePdfs', payload)).resolves.toMatchObject({
            data: new TextEncoder().encode('%PDF-1.7'),
        });
        const posted = FakeWorker.lastInstance?.postMessageCalls[0];
        if (!posted) {
            throw new Error('Compact page specs were not sent to the worker');
        }
        const received = parseBrowserPdfCombineWorkerRequest(structuredClone(posted.message, {transfer: posted.transfer}));
        expect(received?.payload).toMatchObject({
            inputs: [],
            wasmImagePreprocessing: {
                pageSpecs: [
                    {
                        pageSize: {
                            widthPoints: 72,
                            heightPoints: 36,
                        },
                        image: {data: new TextEncoder().encode('P6\n1 1\n255\nRGB')},
                    },
                ],
            },
        });
        expect(data.byteLength).toBe(0);
    });

    it('rejects a matching-id success response with invalid combined data', async () => {
        FakeWorker.responder = (worker, request) => {
            queueMicrotask(() => {
                worker.dispatchMessage({
                    id: request.id,
                    type: request.type,
                    ok: true,
                    data: 'not-bytes',
                });
            });
        };
        const {cloneCombineWorkerInput, runBrowserPdfCombineWorkerRequest} =
            await import('@app/platform/browser-api/browserPdfCombineWorkerClient');

        await expect(
            runBrowserPdfCombineWorkerRequest('combinePdfs', {inputs: [cloneCombineWorkerInput('first.pdf', new Uint8Array([1]))]}),
        ).rejects.toThrow('Browser worker returned an invalid result');
    });

    it('reconstructs typed native errors from worker failure responses', async () => {
        FakeWorker.responder = (worker, request) => {
            queueMicrotask(() => {
                worker.dispatchMessage({
                    id: request.id,
                    ok: false,
                    error: 'Image combine WASM request exceeds the admission ceiling',
                    errorEnvelope: {
                        code: 'too-large',
                        message: 'Image combine WASM request exceeds the admission ceiling',
                    },
                });
            });
        };
        const {runBrowserPdfCombineWorkerRequest} = await import('@app/platform/browser-api/browserPdfCombineWorkerClient');

        await expect(
            runBrowserPdfCombineWorkerRequest('combinePdfs', {
                inputs: [
                    {
                        fileName: 'first.png',
                        data: new Uint8Array([1]),
                    },
                ],
            }),
        ).rejects.toMatchObject({
            code: 'too-large',
            errorEnvelope: {
                code: 'too-large',
                message: 'Image combine WASM request exceeds the admission ceiling',
            },
        });
        expect(failureReporter.capture).not.toHaveBeenCalled();
    });

    it.each(['ERR_BROWSER_PDF_COMBINE_WASM_UNAVAILABLE', 'ERR_BROWSER_PDF_COMBINE_WORKER_UNSUPPORTED_INPUT'])(
        'returns the expected capability refusal %s without a defect receipt',
        async (error) => {
            FakeWorker.responder = (worker, request) => {
                queueMicrotask(() =>
                    worker.dispatchMessage({
                        id: request.id,
                        ok: false,
                        error,
                    }),
                );
            };
            const {runBrowserPdfCombineWorkerRequest} = await import('@app/platform/browser-api/browserPdfCombineWorkerClient');
            await expect(
                runBrowserPdfCombineWorkerRequest('combinePdfs', {
                    inputs: [],
                    wasmImagePreprocessing: {
                        pageSpecs: [
                            {
                                kind: 'image',
                                pageSize: {
                                    widthPoints: 72,
                                    heightPoints: 36,
                                },
                                image: {
                                    fileName: 'page.ppm',
                                    data: new Uint8Array([1]),
                                },
                            },
                        ],
                    },
                }),
            ).rejects.toThrow(error);
            expect(failureReporter.capture).not.toHaveBeenCalled();
        },
    );

    it('rejects malformed worker error envelopes as invalid responses', async () => {
        FakeWorker.responder = (worker, request) => {
            queueMicrotask(() => {
                worker.dispatchMessage({
                    id: request.id,
                    ok: false,
                    error: 'malformed failure',
                    errorEnvelope: {
                        code: '',
                        message: false,
                    },
                });
            });
        };
        const {runBrowserPdfCombineWorkerRequest} = await import('@app/platform/browser-api/browserPdfCombineWorkerClient');

        await expect(
            runBrowserPdfCombineWorkerRequest('combinePdfs', {
                inputs: [
                    {
                        fileName: 'first.png',
                        data: new Uint8Array([1]),
                    },
                ],
            }),
        ).rejects.toThrow('Browser worker returned an invalid response');
    });

    it('rejects unknown native worker error codes as invalid responses', async () => {
        FakeWorker.responder = (worker, request) => {
            queueMicrotask(() => {
                worker.dispatchMessage({
                    id: request.id,
                    ok: false,
                    error: 'unknown native failure',
                    errorEnvelope: {
                        code: 'future-native-code',
                        message: 'unknown native failure',
                    },
                });
            });
        };
        const {runBrowserPdfCombineWorkerRequest} = await import('@app/platform/browser-api/browserPdfCombineWorkerClient');

        await expect(
            runBrowserPdfCombineWorkerRequest('combinePdfs', {
                inputs: [
                    {
                        fileName: 'first.png',
                        data: new Uint8Array([1]),
                    },
                ],
            }),
        ).rejects.toThrow('Browser worker returned an invalid response');
    });

    it('terminates the idle worker after the TTL elapses', async () => {
        vi.useFakeTimers();
        const terminateSpy = vi.spyOn(FakeWorker.prototype, 'terminate');
        const {cloneCombineWorkerInput, runBrowserPdfCombineWorkerRequest} =
            await import('@app/platform/browser-api/browserPdfCombineWorkerClient');

        await runBrowserPdfCombineWorkerRequest('combinePdfs', {inputs: [cloneCombineWorkerInput('first.pdf', new Uint8Array([1]))]});
        vi.runAllTicks();
        expect(terminateSpy).not.toHaveBeenCalled();

        await vi.advanceTimersByTimeAsync(15_000);
        expect(terminateSpy).toHaveBeenCalledTimes(1);
        expect(failureReporter.capture).not.toHaveBeenCalled();
    });

    it('owns an unexpected worker failure and carries one receipt through rejection', async () => {
        FakeWorker.responder = () => undefined;
        const {cloneCombineWorkerInput, runBrowserPdfCombineWorkerRequest} =
            await import('@app/platform/browser-api/browserPdfCombineWorkerClient');
        const request = runBrowserPdfCombineWorkerRequest('combinePdfs', {
            inputs: [cloneCombineWorkerInput('first.pdf', new Uint8Array([1]))],
        });
        const worker = FakeWorker.lastInstance;
        if (!worker) {
            throw new Error('Expected a browser PDF combine worker');
        }

        worker.dispatchError(new Error('combine worker crashed'));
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
            expect.objectContaining({local: expect.objectContaining({source: 'browser-pdf-combine-worker-parent'})}),
        );
        expect(error.failure).toBe(failureReceipt);
        expect({failure: error.failure}.failure).toBe(failureReceipt);
    });

    it('returns the other document output after canceling a concurrent combine', async () => {
        const posted: Array<{
            worker: FakeWorker;
            id: number;
            type: string;
        }> = [];
        FakeWorker.responder = (worker, request) =>
            posted.push({
                worker,
                ...request,
            });
        const {runBrowserPdfCombineWorkerRequest} = await import('@app/platform/browser-api/browserPdfCombineWorkerClient');
        const controller = new AbortController();
        const first = runBrowserPdfCombineWorkerRequest(
            'combinePdfs',
            {
                inputs: [
                    {
                        fileName: 'first.pdf',
                        data: new Uint8Array([1]),
                    },
                ],
            },
            controller.signal,
        );
        const firstOutcome = first.catch((error) => error as Error);
        const second = runBrowserPdfCombineWorkerRequest('combinePdfs', {
            inputs: [
                {
                    fileName: 'second.pdf',
                    data: new Uint8Array([2]),
                },
            ],
        });
        const secondOutcome = second.catch((error) => error as Error);
        controller.abort(new DOMException('Canceled first document', 'AbortError'));
        const data = new TextEncoder().encode('%PDF-second-document');
        posted[1]!.worker.dispatchMessage({
            id: posted[1]!.id,
            type: posted[1]!.type,
            ok: true,
            data,
        });
        expect(await firstOutcome).toMatchObject({name: 'AbortError'});
        expect(await secondOutcome).toEqual({data});
        expect(failureReporter.capture).not.toHaveBeenCalled();
    });

    it('terminates active work when the request is aborted', async () => {
        FakeWorker.responder = () => undefined;
        const terminateSpy = vi.spyOn(FakeWorker.prototype, 'terminate');
        const {runBrowserPdfCombineWorkerRequest} = await import('@app/platform/browser-api/browserPdfCombineWorkerClient');
        const controller = new AbortController();
        const pending = runBrowserPdfCombineWorkerRequest(
            'combinePdfs',
            {
                inputs: [
                    {
                        fileName: 'first.pdf',
                        data: new Uint8Array([1]),
                    },
                ],
            },
            controller.signal,
        );

        controller.abort(new DOMException('Canceled', 'AbortError'));

        await expect(pending).rejects.toMatchObject({name: 'AbortError'});
        expect(terminateSpy).toHaveBeenCalled();
        expect(failureReporter.capture).not.toHaveBeenCalled();
    });
    it('returns the reason of a caller that aborted with its own failure, unreported', async () => {
        FakeWorker.responder = () => undefined;
        const {runBrowserPdfCombineWorkerRequest} = await import('@app/platform/browser-api/browserPdfCombineWorkerClient');
        const controller = new AbortController();
        const pending = runBrowserPdfCombineWorkerRequest(
            'combinePdfs',
            {
                inputs: [
                    {
                        fileName: 'first.pdf',
                        data: new Uint8Array([1]),
                    },
                ],
            },
            controller.signal,
        );
        const siblingFailure = new Error('Another page failed');

        controller.abort(siblingFailure);

        await expect(pending).rejects.toBe(siblingFailure);
        expect(failureReporter.capture).not.toHaveBeenCalled();
        expect(siblingFailure).not.toHaveProperty('failure');
    });
    it('ends a signaled combine at its explicit deadline and ignores a late result', async () => {
        vi.useFakeTimers();
        const workers: FakeWorker[] = [];
        FakeWorker.responder = (worker) => workers.push(worker);
        const terminateSpy = vi.spyOn(FakeWorker.prototype, 'terminate');
        const {runBrowserPdfCombineWorkerRequest} = await import('@app/platform/browser-api/browserPdfCombineWorkerClient');
        const pending = runBrowserPdfCombineWorkerRequest(
            'combinePdfs',
            {
                inputs: [
                    {
                        fileName: 'first.pdf',
                        data: new Uint8Array([1]),
                    },
                ],
            },
            new AbortController().signal,
            {timeoutMs: 300_000},
        );
        const outcome = pending.then(
            () => 'resolved',
            (error: unknown) => error,
        );

        await vi.advanceTimersByTimeAsync(299_999);
        expect(terminateSpy).not.toHaveBeenCalled();
        await vi.advanceTimersByTimeAsync(1);

        expect(await outcome).toMatchObject({message: expect.stringContaining('timed out after 300000ms')});
        expect(terminateSpy).toHaveBeenCalled();
        workers[0]?.dispatchMessage({
            id: 1,
            type: 'combinePdfs',
            ok: true,
            data: new TextEncoder().encode('%PDF-1.7'),
        });
        expect(await outcome).not.toBe('resolved');
    });

    it('bounds combines and cancels waiting input without transferring its bytes', async () => {
        const posted: Array<{
            worker: FakeWorker;
            id: number;
            type: string;
        }> = [];
        FakeWorker.responder = (worker, request) =>
            posted.push({
                worker,
                ...request,
            });
        const {runBrowserPdfCombineWorkerRequest} = await import('@app/platform/browser-api/browserPdfCombineWorkerClient');
        const controller = new AbortController();
        const waitingBytes = new Uint8Array([7, 8, 9]);
        const requests = Array.from({length: 8}, (_, index) =>
            runBrowserPdfCombineWorkerRequest(
                'combinePdfs',
                {
                    inputs: [
                        {
                            fileName: `${index}.pdf`,
                            data: index === 7 ? waitingBytes : new Uint8Array([index]),
                        },
                    ],
                },
                index === 7 ? controller.signal : undefined,
            ),
        );
        const rejected = expect(requests[7]).rejects.toMatchObject({name: 'AbortError'});
        controller.abort();
        await rejected;
        const peak = FakeWorker.instances.length;
        const data = new TextEncoder().encode('%PDF-independent-result');
        for (let index = 0; index < 7; index += 1) {
            const request = posted[index]!;
            request.worker.dispatchMessage({
                id: request.id,
                type: request.type,
                ok: true,
                data,
            });
            await expect(requests[index]).resolves.toEqual({data});
        }
        expect(peak).toBeLessThanOrEqual(2);
        expect(posted).toHaveLength(7);
        expect(waitingBytes).toEqual(new Uint8Array([7, 8, 9]));
        expect(failureReporter.capture).not.toHaveBeenCalled();
    });
});
