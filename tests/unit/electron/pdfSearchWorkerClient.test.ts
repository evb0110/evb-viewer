import {wasmJobTelemetryRing} from '@wasm-runtime/wasmJobTelemetry';
import {EventEmitter} from 'node:events';
import type * as TFsModule from 'node:fs';
import {existsSync, mkdtempSync, rmSync, writeFileSync} from 'node:fs';
import {tmpdir} from 'node:os';
import {join} from 'node:path';
import {afterEach, beforeEach, describe, expect, it, vi} from 'vitest';
import type {TPdfSearchWorkerCommand} from '@electron/features/search/pdfSearchWorkerOps';

interface IMockWorkerMessage {
    id: number;
    command: TPdfSearchWorkerCommand;
}

class FakeSearchWorker extends EventEmitter {
    readonly posted: IMockWorkerMessage[] = [];
    terminateCalls = 0;
    exited = false;

    constructor(
        private readonly onPost: (worker: FakeSearchWorker, message: IMockWorkerMessage) => void,
        private readonly onTerminate: (worker: FakeSearchWorker) => Promise<number>,
    ) {
        super();
    }

    postMessage(message: IMockWorkerMessage) {
        this.posted.push(message);
        this.onPost(this, message);
    }

    terminate(): Promise<number> {
        this.terminateCalls += 1;
        return this.onTerminate(this);
    }
}

const mockState = vi.hoisted(() => ({
    loadWasmImpl: null as (() => Promise<WebAssembly.Module>) | null,
    onPost: null as ((worker: FakeSearchWorker, message: IMockWorkerMessage) => void) | null,
    onTerminate: null as ((worker: FakeSearchWorker) => Promise<number>) | null,
    workers: [] as FakeSearchWorker[],
    liveWorkers: 0,
    peakLiveWorkers: 0,
}));

vi.mock('node:fs', async (importOriginal) => {
    const actual = await importOriginal<typeof TFsModule>();
    return {
        ...actual,
        existsSync: (path: TFsModule.PathLike) => String(path).includes('pdf-search') || actual.existsSync(path),
    };
});

vi.mock('node:worker_threads', () => ({
    Worker: class MockWorker extends FakeSearchWorker {
        constructor() {
            super(
                (worker, message) => {
                    mockState.onPost?.(worker, message);
                },
                (worker) => mockState.onTerminate?.(worker) ?? Promise.resolve(0),
            );
            mockState.workers.push(this);
            mockState.liveWorkers += 1;
            mockState.peakLiveWorkers = Math.max(mockState.peakLiveWorkers, mockState.liveWorkers);
        }
    },
}));

vi.mock('@electron/features/search/pdfSearchWasmRunner', async (importOriginal) => {
    const actual = await importOriginal<typeof import('@electron/features/search/pdfSearchWasmRunner')>();
    return {
        ...actual,
        loadPdfSearchWasmModule: () => (mockState.loadWasmImpl ? mockState.loadWasmImpl() : Promise.resolve({} as WebAssembly.Module)),
    };
});

const {runPdfSearchWorkerCommand, shutdownPdfSearchWorkers} = await import('@electron/features/search/pdfSearchWorkerClient');

function makeStatCommand(indexPath: string): TPdfSearchWorkerCommand {
    return {
        op: 'stat',
        indexPath,
        documentRevision: 'rev-1',
    };
}

describe('pdfSearchWorkerClient pool limits and execution deadline', () => {
    beforeEach(() => {
        mockState.workers = [];
        mockState.liveWorkers = 0;
        mockState.peakLiveWorkers = 0;
        mockState.loadWasmImpl = () => Promise.resolve({} as WebAssembly.Module);
        mockState.onPost = (worker, message) => {
            queueMicrotask(() => {
                worker.emit('message', {
                    id: message.id,
                    ok: true,
                    data: {
                        echo: message.command.op === 'stat' ? message.command.indexPath : message.command.op,
                    },
                });
            });
        };
        mockState.onTerminate = (worker) => {
            if (!worker.exited) {
                worker.exited = true;
                mockState.liveWorkers = Math.max(0, mockState.liveWorkers - 1);
            }
            return Promise.resolve(0);
        };
    });

    afterEach(async () => {
        await shutdownPdfSearchWorkers();
        vi.useRealTimers();
    });

    it('ignores stale terminal telemetry and exposes only current Search data', async () => {
        wasmJobTelemetryRing.clear();
        mockState.onPost = (worker, {id}) => {
            worker.emit('message', {
                id: id - 1,
                ok: false,
                error: 'stale',
                telemetry: {phases: {executeMs: 999}, trapped: true, trap: {functionIndex: 1, moduleOffset: 2}},
            });
            worker.emit('message', {
                id,
                ok: true,
                data: {stale: true},
                scope: 'search',
                generation: 1,
                peakLinearBytes: 65536,
                retainedLinearBytes: 65536,
                telemetry: {phases: {executeMs: 1.25}, trap: null, payload: 'private'},
            });
        };

        await expect(runPdfSearchWorkerCommand(makeStatCommand('/tmp/pw02b-private.idx'))).resolves.toEqual({stale: true});
        expect(wasmJobTelemetryRing.snapshot()).toMatchObject([
            {
                engine: 'search',
                host: 'desktop',
                outcome: 'ok',
                phases: {executeMs: 1.25, queueMs: expect.any(Number), releaseMs: expect.any(Number)},
                trap: null,
            },
        ]);
        expect(JSON.stringify(wasmJobTelemetryRing.snapshot())).not.toContain('private');
    });

    it('records cancellation before admission without starting a worker or running phases', async () => {
        wasmJobTelemetryRing.clear();
        const controller = new AbortController();
        controller.abort();
        await expect(runPdfSearchWorkerCommand(makeStatCommand('/tmp/canceled.idx'), controller.signal)).rejects.toMatchObject({
            name: 'AbortError',
        });
        expect(mockState.workers).toHaveLength(0);
        expect(wasmJobTelemetryRing.snapshot()).toMatchObject([
            {
                engine: 'search',
                host: 'desktop',
                outcome: 'canceled',
                phases: {
                    queueMs: expect.any(Number),
                    compileReadyMs: null,
                    downloadMs: null,
                    instantiateMs: null,
                    executeMs: null,
                    releaseMs: null,
                },
                io: null,
                trap: null,
            },
        ]);
    });

    it('releases reserved startup slots when WASM compilation fails or a cold request aborts', async () => {
        wasmJobTelemetryRing.clear();
        const firstGate = Promise.withResolvers<WebAssembly.Module>();
        const secondGate = Promise.withResolvers<WebAssembly.Module>();
        let loadCalls = 0;
        mockState.loadWasmImpl = () => {
            loadCalls += 1;
            if (loadCalls === 1) {
                return firstGate.promise;
            }
            if (loadCalls === 2) {
                return secondGate.promise;
            }
            return Promise.resolve({} as WebAssembly.Module);
        };

        const abortController = new AbortController();
        const first = runPdfSearchWorkerCommand(makeStatCommand('/tmp/fail.idx'));
        const second = runPdfSearchWorkerCommand(makeStatCommand('/tmp/abort.idx'), abortController.signal);
        const third = runPdfSearchWorkerCommand(makeStatCommand('/tmp/queued-1.idx'));
        const fourth = runPdfSearchWorkerCommand(makeStatCommand('/tmp/queued-2.idx'));

        await Promise.resolve();
        expect(loadCalls).toBe(2);

        const abortError = new Error('aborted during startup');
        abortController.abort(abortError);
        firstGate.reject(new Error('wasm compile failed'));

        await expect(first).rejects.toThrow('wasm compile failed');
        await expect(second).rejects.toBe(abortError);
        expect(wasmJobTelemetryRing.snapshot()).toContainEqual(
            expect.objectContaining({
                outcome: 'startup-error',
                phases: expect.objectContaining({
                    compileReadyMs: expect.any(Number),
                    executeMs: null,
                    instantiateMs: null,
                    releaseMs: null,
                }),
                io: null,
            }),
        );
        await expect(Promise.all([third, fourth])).resolves.toEqual([{echo: '/tmp/queued-1.idx'}, {echo: '/tmp/queued-2.idx'}]);
        expect(mockState.workers.length).toBeLessThanOrEqual(2);
        expect(mockState.peakLiveWorkers).toBeLessThanOrEqual(2);
    });

    it('awaits pending worker exit and staged index cleanup during shutdownPdfSearchWorkers()', async () => {
        const tempDir = mkdtempSync(join(tmpdir(), 'evb-search-worker-shutdown-'));
        const terminateGate = Promise.withResolvers<number>();
        let createdStagedPath: string | null = null;
        try {
            mockState.onPost = (_worker, message) => {
                if (message.command.op === 'index') {
                    const stagedCandidate = (message.command as {stagedIndexPath?: unknown}).stagedIndexPath;
                    createdStagedPath = typeof stagedCandidate === 'string' ? stagedCandidate : null;
                    if (createdStagedPath) {
                        writeFileSync(createdStagedPath, Buffer.from('shutdown-partial'));
                    }
                }
            };
            mockState.onTerminate = (worker) =>
                terminateGate.promise.then((code) => {
                    if (!worker.exited) {
                        worker.exited = true;
                        mockState.liveWorkers = Math.max(0, mockState.liveWorkers - 1);
                    }
                    return code;
                });

            const indexPath = join(tempDir, 'doc.evb-search-index');
            const activeIndex = runPdfSearchWorkerCommand({
                op: 'index',
                indexPath,
                documentRevision: 'rev-1',
                maxPageTextBytes: 1024,
                maxTotalTextBytes: 4096,
                pagesBuffer: new Uint8Array([4, 5, 6]),
            });

            await vi.waitFor(() => {
                expect(createdStagedPath).not.toBeNull();
            });

            let shutdownSettled = false;
            const shutdownPromise = shutdownPdfSearchWorkers().then(() => {
                shutdownSettled = true;
            });
            await expect(activeIndex).rejects.toThrow('Search worker pool shut down');
            await Promise.resolve();
            expect(shutdownSettled).toBe(false);
            expect(existsSync(createdStagedPath!)).toBe(true);

            terminateGate.resolve(0);
            await shutdownPromise;
            expect(shutdownSettled).toBe(true);
            expect(existsSync(createdStagedPath!)).toBe(false);
        } finally {
            terminateGate.resolve(0);
            rmSync(tempDir, {
                force: true,
                recursive: true,
            });
        }
    });
});
