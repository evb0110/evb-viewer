import {wasmJobTelemetryRing} from '@wasm-runtime/wasmJobTelemetry';
import type {TDesktopPageOpsRequest} from '@contracts/desktopPdfPageOps';
import type {IDesktopPageOpsHostOptions} from '@node-runtime/pdfPageOpsWasmRunner';
import {EventEmitter} from 'node:events';
import type * as TFsModule from 'node:fs';
import * as fsPromises from 'node:fs/promises';
import {tmpdir} from 'node:os';
import {join} from 'node:path';
import {openCommandCancellationScope} from '@electron/native-tools/commandCancellationScope';
import type * as TWasmRunnerModule from '@node-runtime/pdfPageOpsWasmRunner';
import type * as TQpdfRunnerModule from '@node-runtime/qpdfWasmRunner';
import type * as TJobBrokerModule from '@electron/resources/jobBroker';
import type {IWasmLinearMemorySample} from '@contracts/wasmLinearMemory';
import {afterEach, beforeEach, describe, expect, it, vi} from 'vitest';

interface IMockWorkerMessage {
    id: number;
    request?: TDesktopPageOpsRequest;
    host: IDesktopPageOpsHostOptions;
    transfer?: readonly ArrayBuffer[];
}

interface IMockWorkerRecord {
    emitter: EventEmitter;
    messages: IMockWorkerMessage[];
    terminateCalls: number;
    terminateImpl?: () => Promise<number>;
    reply: (id: number, stdout?: string, retainedBytes?: number, sample?: IWasmLinearMemorySample, retirementLimitBytes?: number) => void;
}

const workerHooks = vi.hoisted(() => ({
    beforeLstat: undefined as ((path: string) => void) | undefined,
    beforePost: undefined as ((message: IMockWorkerMessage) => void) | undefined,
}));

const mocks = vi.hoisted<{
    workers: IMockWorkerRecord[];
    configuredBroker: TJobBrokerModule.JobBroker | null;
    nextTerminateImpl: (() => Promise<number>) | null;
}>(() => ({
    workers: [],
    configuredBroker: null,
    nextTerminateImpl: null,
}));

vi.mock('node:fs', async (importOriginal) => ({
    ...(await importOriginal<typeof TFsModule>()),
    existsSync: () => true,
}));

vi.mock('node:fs/promises', async (importOriginal) => {
    const actual = await importOriginal<typeof fsPromises>();
    return {
        ...actual,
        lstat: (path: string) => {
            workerHooks.beforeLstat?.(path);
            return actual.lstat(path);
        },
    };
});

vi.mock('@node-runtime/pdfPageOpsWasmRunner', async (importOriginal) => ({
    ...(await importOriginal<typeof TWasmRunnerModule>()),
    loadPdfPageOpsWasmModule: vi.fn(async () => ({}) as WebAssembly.Module),
}));

vi.mock('@node-runtime/qpdfWasmRunner', async (importOriginal) => ({
    ...(await importOriginal<typeof TQpdfRunnerModule>()),
    loadQpdfWasmModule: vi.fn(async () => ({}) as WebAssembly.Module),
    resolveDesktopQpdfWasmPath: () => '/fake/evb-qpdf.wasm',
    resolveDesktopQpdfMjsPath: () => '/fake/evb-qpdf.mjs',
}));

vi.mock('@electron/resources/jobBroker', async (importOriginal) => {
    const actual = await importOriginal<typeof TJobBrokerModule>();
    return {
        ...actual,
        getConfiguredMainJobBroker: () => mocks.configuredBroker,
    };
});

vi.mock('node:worker_threads', () => ({
    Worker: class MockWorker extends EventEmitter {
        private readonly record: IMockWorkerRecord;

        constructor() {
            super();
            const terminateImpl = mocks.nextTerminateImpl ?? undefined;
            mocks.nextTerminateImpl = null;
            this.record = {
                emitter: this,
                messages: [],
                terminateCalls: 0,
                ...(terminateImpl ? {terminateImpl} : {}),
                reply: (
                    id: number,
                    stdout = '{}',
                    retainedBytes = 5 * 1024 * 1024,
                    sample?: IWasmLinearMemorySample,
                    retirementLimitBytes = 256 * 1024 * 1024,
                ) => {
                    const request = this.record.messages.find((message) => message.id === id)?.request;
                    const data = request === undefined ? {stdout, stderr: '', exitCode: 0} : JSON.parse(stdout);
                    this.emit('message', {
                        id,
                        ok: true,
                        kind: request?.kind,
                        ...(sample ?? {
                            scope: request === undefined ? 'qpdf' : 'page-ops',
                            generation: 1,
                            peakLinearBytes: retainedBytes,
                            retainedLinearBytes: request === undefined ? 0 : retainedBytes,
                        }),
                        retirementLimitBytes,
                        data,
                    });
                },
            };
            mocks.workers.push(this.record);
        }

        ref() {
            return this;
        }

        unref() {
            return this;
        }

        postMessage(message: IMockWorkerMessage, transfer?: readonly ArrayBuffer[]) {
            workerHooks.beforePost?.(message);
            this.record.messages.push({...message, ...(transfer === undefined ? {} : {transfer})});
        }

        terminate() {
            this.record.terminateCalls += 1;
            return this.record.terminateImpl ? this.record.terminateImpl() : Promise.resolve(0);
        }
    },
}));

describe('pdfPageOpsWorkerClient idle eviction', () => {
    beforeEach(() => {
        mocks.workers.length = 0;
        mocks.configuredBroker = null;
        mocks.nextTerminateImpl = null;
        vi.useFakeTimers();
    });

    afterEach(async () => {
        const {shutdownPdfPageOpsWorkers} = await import('@electron/native-tools/pdfPageOpsWorkerClient');
        shutdownPdfPageOpsWorkers();
        mocks.configuredBroker = null;
        mocks.nextTerminateImpl = null;
        vi.useRealTimers();
    });

    it('arms idle eviction for an unrelated worker that finishes while a targeted session close waits in the queue', async () => {
        const {runDesktopPageOpsWasm} = await import('@electron/native-tools/pdfPageOpsWorkerClient');
        const wasmPath = '/fake/evb-pdf-page-ops.wasm';

        const taskA = runDesktopPageOpsWasm(wasmPath, {
            kind: 'ocrTextVisibility',
            inputPath: '/fake/a.pdf',
            sessionId: 42,
            pages: [1],
        } as const);
        const taskB = runDesktopPageOpsWasm(wasmPath, {kind: 'pageGeometry', inputPath: '/fake/b.pdf', pageNumber: 1} as const);

        await vi.advanceTimersByTimeAsync(0);
        expect(mocks.workers).toHaveLength(2);
        const workerA = mocks.workers[0]!;
        const workerB = mocks.workers[1]!;
        expect(workerA.messages).toHaveLength(1);
        expect(workerB.messages).toHaveLength(1);

        const closeA = runDesktopPageOpsWasm(wasmPath, {kind: 'closeOcrTextVisibilitySession', sessionId: 42} as const);

        // Worker B finishes while worker A is still busy and the targeted close
        // for session 42 remains queued for worker A.
        workerB.reply(workerB.messages[0]!.id);
        await taskB;

        // Finish worker A's visibility request; worker A then drains its close.
        workerA.reply(workerA.messages[0]!.id);
        await taskA;
        expect(workerA.messages).toHaveLength(2);
        workerA.reply(workerA.messages[1]!.id);
        await closeA;

        // Both idle workers must be evicted once the idle TTL elapses.
        await vi.advanceTimersByTimeAsync(30_000);
        expect(workerA.terminateCalls).toBe(1);
        expect(workerB.terminateCalls).toBe(1);
    });
});

describe('WASM worker JobBroker admission and settlement', () => {
    beforeEach(() => {
        mocks.workers.length = 0;
        mocks.configuredBroker = null;
        mocks.nextTerminateImpl = null;
    });

    afterEach(async () => {
        const {shutdownPdfPageOpsWorkers} = await import('@electron/native-tools/pdfPageOpsWorkerClient');
        const {shutdownQpdfWasmWorkers} = await import('@electron/native-tools/qpdfWasmWorkerClient');
        shutdownPdfPageOpsWorkers();
        await shutdownQpdfWasmWorkers();
        mocks.configuredBroker = null;
        mocks.nextTerminateImpl = null;
    });

    it('waits for admission before starting workers and parks both engines with zero native slots', async () => {
        const {JobBroker} = await import('@electron/resources/jobBroker');
        const {runDesktopPageOpsWasm} = await import('@electron/native-tools/pdfPageOpsWorkerClient');
        const {runDesktopQpdfWasm} = await import('@electron/native-tools/qpdfWasmWorkerClient');
        const broker = new JobBroker({
            cpuTokens: 1,
            estimatedResidentBytes: 512 * 1024 * 1024,
            nativeProcesses: 0,
            ioWeight: 2,
        });
        mocks.configuredBroker = broker;

        // Hold an active leaf lease so no second leaf can escape while capacity is full.
        const blockingLeaf = await broker.acquire({
            ownerId: 'existing-leaf',
            kind: 'native-command',
            priority: 'user',
            admissionClass: 'leaf',
            resources: {
                cpuTokens: 1,
                estimatedResidentBytes: 128 * 1024 * 1024,
                nativeProcesses: 0,
                ioWeight: 1,
            },
        });

        const pageOpsTask = runDesktopPageOpsWasm('/fake/evb-pdf-page-ops.wasm', {
            kind: 'pageGeometry',
            inputPath: '/fake/a.pdf',
            pageNumber: 1,
        } as const);
        const qpdfTask = runDesktopQpdfWasm({command: 'page-count', inputPath: '/fake/a.pdf'});
        await Promise.resolve();
        await Promise.resolve();

        // Admission must complete before a reserved slot starts a worker.
        expect(mocks.workers).toHaveLength(0);
        expect(broker.getSnapshot()).toMatchObject({active: 1, queued: 2});

        blockingLeaf.release();
        await vi.waitFor(() => expect(mocks.workers).toHaveLength(1));
        expect(broker.getSnapshot()).toMatchObject({active: 1, queued: 1, used: {nativeProcesses: 0}});
        mocks.workers[0]!.reply(mocks.workers[0]!.messages[0]!.id, '{"ok":true}');
        await expect(pageOpsTask).resolves.toEqual({ok: true});
        expect(broker.getSnapshot().parked).toMatchObject({standaloneBytes: 64 * 1024 * 1024});

        await vi.waitFor(() => expect(mocks.workers).toHaveLength(2));
        mocks.workers[1]!.reply(mocks.workers[1]!.messages[0]!.id, '1\n', 96 * 1024 * 1024);
        await expect(qpdfTask).resolves.toMatchObject({stdout: '1\n'});
        expect(broker.getSnapshot()).toMatchObject({
            active: 2,
            queued: 0,
            parked: {standaloneBytes: 160 * 1024 * 1024},
            used: {cpuTokens: 0, ioWeight: 0, nativeProcesses: 0, estimatedResidentBytes: 160 * 1024 * 1024},
        });
        const {shutdownQpdfWasmWorkers} = await import('@electron/native-tools/qpdfWasmWorkerClient');
        const {shutdownPdfPageOpsWorkers} = await import('@electron/native-tools/pdfPageOpsWorkerClient');
        shutdownPdfPageOpsWorkers();
        await shutdownQpdfWasmWorkers();
        await vi.waitFor(() => expect(broker.getSnapshot().active).toBe(0));
    });

    it('holds idle qpdf memory under pressure until the evicted worker exits', async () => {
        const {JobBroker} = await import('@electron/resources/jobBroker');
        const {runDesktopQpdfWasm} = await import('@electron/native-tools/qpdfWasmWorkerClient');
        const MiB = 1024 * 1024;
        const capacity = {cpuTokens: 1, estimatedResidentBytes: 192 * MiB, nativeProcesses: 0, ioWeight: 1};
        const broker = new JobBroker(capacity);
        mocks.configuredBroker = broker;
        const run = () => runDesktopQpdfWasm({command: 'page-count', inputPath: '/fake/a.pdf'});
        const large = run();
        await vi.waitFor(() => expect(mocks.workers[0]?.messages).toHaveLength(1));
        const worker = mocks.workers[0]!;
        worker.reply(worker.messages[0]!.id, '1', 96 * MiB);
        await large;
        const small = run();
        await vi.waitFor(() => expect(worker.messages).toHaveLength(2));
        worker.reply(worker.messages[1]!.id, '1', 8 * MiB);
        await small;

        worker.terminateImpl = () => Promise.reject(new Error('exit proof pending'));
        const batch = broker.acquire({ownerId: 'bulk', kind: 'bulk', priority: 'background', resources: capacity});
        expect(worker.terminateCalls).toBe(1);
        expect(broker.getSnapshot()).toMatchObject({
            queued: 1,
            parked: {standaloneBytes: 96 * MiB},
            used: {cpuTokens: 0, nativeProcesses: 0, ioWeight: 0},
        });
        await Promise.resolve();
        expect(broker.getSnapshot().queued).toBe(1);
        worker.emitter.emit('exit', 0);

        (await batch).release();
        expect(broker.getSnapshot()).toMatchObject({active: 0, queued: 0, parked: {standaloneBytes: 0}});
    });

    it('reselects a cold qpdf worker if the warm lane exits while admission is queued', async () => {
        const {JobBroker} = await import('@electron/resources/jobBroker');
        const {runDesktopQpdfWasm} = await import('@electron/native-tools/qpdfWasmWorkerClient');
        const MiB = 1024 * 1024;
        const broker = new JobBroker({cpuTokens: 1, estimatedResidentBytes: 256 * MiB, nativeProcesses: 0, ioWeight: 1});
        mocks.configuredBroker = broker;
        const run = () => runDesktopQpdfWasm({command: 'page-count', inputPath: '/fake/a.pdf'});
        const first = run();
        await vi.waitFor(() => expect(mocks.workers[0]?.messages).toHaveLength(1));
        const worker = mocks.workers[0]!;
        worker.reply(worker.messages[0]!.id, '1');
        await first;

        const blocker = await broker.acquire({
            ownerId: 'blocker',
            kind: 'blocker',
            priority: 'user',
            admissionClass: 'leaf',
            resources: {cpuTokens: 1, estimatedResidentBytes: 64 * MiB, nativeProcesses: 0, ioWeight: 1},
        });
        const next = run();
        expect(broker.getSnapshot()).toMatchObject({queued: 1, parked: {standaloneBytes: 64 * MiB}});
        worker.emitter.emit('exit', 0);
        expect(broker.getSnapshot()).toMatchObject({queued: 1, parked: {standaloneBytes: 0}});
        blocker.release();

        await vi.waitFor(() => expect(mocks.workers[1]?.messages).toHaveLength(1));
        expect(worker.messages).toHaveLength(1);
        const replacement = mocks.workers[1]!;
        replacement.reply(replacement.messages[0]!.id, '2');
        await expect(next).resolves.toMatchObject({stdout: '2'});
    });

    it('runs under the exact active parent brokerRun with zero native slots and without a second charge for PageOps or qpdf', async () => {
        const {JobBroker} = await import('@electron/resources/jobBroker');
        const {runDesktopPageOpsWasm} = await import('@electron/native-tools/pdfPageOpsWorkerClient');
        const {runDesktopQpdfWasm} = await import('@electron/native-tools/qpdfWasmWorkerClient');
        const broker = new JobBroker({
            cpuTokens: 2,
            estimatedResidentBytes: 512 * 1024 * 1024,
            nativeProcesses: 0,
            ioWeight: 2,
        });
        mocks.configuredBroker = broker;

        await broker.run(
            {
                ownerId: 'scan-cleanup',
                kind: 'scan-cleanup',
                priority: 'user',
                resources: {
                    cpuTokens: 2,
                    estimatedResidentBytes: 512 * 1024 * 1024,
                    nativeProcesses: 0,
                    ioWeight: 2,
                },
            },
            async (brokerRun) => {
                const pageOpsPromise = runDesktopPageOpsWasm(
                    '/fake/evb-pdf-page-ops.wasm',
                    {kind: 'conformance', inputPath: '/fake/a.pdf'} as const,
                    {
                        brokerRun,
                    },
                );
                await vi.waitFor(() => expect(mocks.workers).toHaveLength(1));
                expect(broker.getSnapshot()).toMatchObject({
                    active: 1,
                    queued: 0,
                    used: {nativeProcesses: 0, cpuTokens: 2, estimatedResidentBytes: 512 * 1024 * 1024},
                });
                mocks.workers[0]!.reply(mocks.workers[0]!.messages[0]!.id, '{}');
                await pageOpsPromise;
                expect(broker.getSnapshot().parked).toMatchObject({attachedBytes: 64 * 1024 * 1024, standaloneBytes: 0});

                const qpdfPromise = runDesktopQpdfWasm({command: 'page-count', inputPath: '/fake/a.pdf'}, {brokerRun});
                await vi.waitFor(() => expect(mocks.workers).toHaveLength(2));
                expect(broker.getSnapshot()).toMatchObject({
                    active: 1,
                    queued: 0,
                    used: {nativeProcesses: 0, cpuTokens: 2, estimatedResidentBytes: 512 * 1024 * 1024},
                });
                mocks.workers[1]!.reply(mocks.workers[1]!.messages[0]!.id, '3\n');
                await qpdfPromise;
            },
        );
        expect(broker.getSnapshot()).toMatchObject({
            active: 2,
            queued: 0,
            parked: {standaloneBytes: 128 * 1024 * 1024, attachedBytes: 0},
        });
    });

    it('retains broker charges until worker termination settles and permanently on failed termination proof', async () => {
        wasmJobTelemetryRing.clear();
        const {JobBroker} = await import('@electron/resources/jobBroker');
        const {runDesktopPageOpsWasm} = await import('@electron/native-tools/pdfPageOpsWorkerClient');
        const {runDesktopQpdfWasm} = await import('@electron/native-tools/qpdfWasmWorkerClient');
        const broker = new JobBroker({
            cpuTokens: 2,
            estimatedResidentBytes: 512 * 1024 * 1024,
            nativeProcesses: 2,
            ioWeight: 2,
        });
        mocks.configuredBroker = broker;

        const terminateGate = Promise.withResolvers<number>();
        mocks.nextTerminateImpl = () => terminateGate.promise;
        const pageOpsAbort = new AbortController();
        const pageOpsPromise = runDesktopPageOpsWasm(
            '/fake/evb-pdf-page-ops.wasm',
            {kind: 'pageGeometry', inputPath: '/fake/a.pdf', pageNumber: 1} as const,
            {signal: pageOpsAbort.signal},
        );
        await vi.waitFor(() => expect(mocks.workers).toHaveLength(1));
        pageOpsAbort.abort(new DOMException('canceled', 'AbortError'));
        await Promise.resolve();
        // Worker termination is still pending, so the leaf broker charge stays active.
        expect(broker.getSnapshot()).toMatchObject({active: 1, used: {nativeProcesses: 0}});
        expect(wasmJobTelemetryRing.snapshot()).toEqual([]);

        terminateGate.resolve(0);
        await expect(pageOpsPromise).rejects.toThrow('canceled');
        await vi.waitFor(() => expect(broker.getSnapshot()).toMatchObject({active: 0, used: {nativeProcesses: 0}}));
        expect(wasmJobTelemetryRing.snapshot()).toMatchObject([
            {
                engine: 'page-ops',
                host: 'desktop',
                outcome: 'canceled',
                phases: {queueMs: expect.any(Number), releaseMs: expect.any(Number), executeMs: null},
                io: null,
            },
        ]);

        // When worker termination fails to prove exit, the broker retains the charge.
        mocks.nextTerminateImpl = () => Promise.reject(new Error('terminate failed'));
        const qpdfAbort = new AbortController();
        const qpdfPromise = runDesktopQpdfWasm({command: 'check', inputPath: '/fake/a.pdf'}, {signal: qpdfAbort.signal});
        await vi.waitFor(() => expect(mocks.workers).toHaveLength(2));
        qpdfAbort.abort(new DOMException('aborted', 'AbortError'));
        await expect(qpdfPromise).rejects.toThrow('aborted');
        await Promise.resolve();
        expect(broker.getSnapshot()).toMatchObject({active: 1, used: {nativeProcesses: 0}});
        expect(wasmJobTelemetryRing.snapshot()).toHaveLength(2);
        expect(wasmJobTelemetryRing.snapshot().at(-1)).toMatchObject({
            engine: 'qpdf',
            host: 'desktop',
            outcome: 'canceled',
            phases: {queueMs: expect.any(Number), releaseMs: null, executeMs: null},
            io: null,
        });
    });

    it('cancels a task waiting on broker admission via cancelGroup without spawning a worker', async () => {
        const {JobBroker} = await import('@electron/resources/jobBroker');
        const {cancelDesktopQpdfWasmGroupAndWait, runDesktopQpdfWasm} = await import('@electron/native-tools/qpdfWasmWorkerClient');
        const broker = new JobBroker({
            cpuTokens: 2,
            estimatedResidentBytes: 512 * 1024 * 1024,
            nativeProcesses: 1,
            ioWeight: 2,
        });
        mocks.configuredBroker = broker;

        const blockingLeaf = await broker.acquire({
            ownerId: 'existing-leaf',
            kind: 'native-command',
            priority: 'user',
            admissionClass: 'leaf',
            resources: {
                cpuTokens: 2,
                estimatedResidentBytes: 128 * 1024 * 1024,
                nativeProcesses: 1,
                ioWeight: 1,
            },
        });
        try {
            const task = runDesktopQpdfWasm({command: 'check', inputPath: '/fake/a.pdf'}, {cancelGroup: 'qpdf-wait-group'});
            await Promise.resolve();
            expect(mocks.workers).toHaveLength(0);
            expect(broker.getSnapshot().queued).toBe(1);

            await expect(cancelDesktopQpdfWasmGroupAndWait('qpdf-wait-group')).resolves.toBe(true);
            await expect(task).rejects.toThrow('Operation canceled');
            expect(mocks.workers).toHaveLength(0);
            expect(broker.getSnapshot().queued).toBe(0);
        } finally {
            blockingLeaf.release();
        }
    });

    it('enforces a single deadline across broker admission for page-ops calls', async () => {
        vi.useFakeTimers();
        try {
            const {JobBroker} = await import('@electron/resources/jobBroker');
            const {runDesktopPageOpsWasm} = await import('@electron/native-tools/pdfPageOpsWorkerClient');
            const broker = new JobBroker({
                cpuTokens: 2,
                estimatedResidentBytes: 512 * 1024 * 1024,
                nativeProcesses: 1,
                ioWeight: 2,
            });
            mocks.configuredBroker = broker;

            const blockingLeaf = await broker.acquire({
                ownerId: 'existing-leaf',
                kind: 'native-command',
                priority: 'user',
                admissionClass: 'leaf',
                resources: {
                    cpuTokens: 2,
                    estimatedResidentBytes: 128 * 1024 * 1024,
                    nativeProcesses: 1,
                    ioWeight: 1,
                },
            });
            try {
                const task = runDesktopPageOpsWasm(
                    '/fake/evb-pdf-page-ops.wasm',
                    {kind: 'pageGeometry', inputPath: '/fake/a.pdf', pageNumber: 1} as const,
                    {timeoutMs: 20, commandLabel: 'page-ops(deadline)'},
                );
                const settled = task.catch((error: unknown) => error);
                await vi.advanceTimersByTimeAsync(25);
                const error = await settled;
                expect(error).toBeInstanceOf(Error);
                expect((error as Error).message).toBe('page-ops(deadline) timed out after 20ms');
                expect(mocks.workers).toHaveLength(0);
                expect(broker.getSnapshot().queued).toBe(0);
            } finally {
                blockingLeaf.release();
            }
        } finally {
            vi.useRealTimers();
        }
    });

    it('closes multiple visibility-session holders sequentially and collects exit proofs from every holder', async () => {
        const {JobBroker} = await import('@electron/resources/jobBroker');
        const {runDesktopPageOpsWasm} = await import('@electron/native-tools/pdfPageOpsWorkerClient');
        const broker = new JobBroker({
            cpuTokens: 2,
            estimatedResidentBytes: 512 * 1024 * 1024,
            nativeProcesses: 2,
            ioWeight: 2,
        });
        mocks.configuredBroker = broker;
        const wasmPath = '/fake/evb-pdf-page-ops.wasm';

        // Seed two warm workers that both hold visibility session 99.
        const openA = runDesktopPageOpsWasm(wasmPath, {
            kind: 'ocrTextVisibility',
            inputPath: '/fake/a.pdf',
            sessionId: 99,
            pages: [1],
        } as const);
        const openB = runDesktopPageOpsWasm(wasmPath, {
            kind: 'ocrTextVisibility',
            inputPath: '/fake/b.pdf',
            sessionId: 99,
            pages: [1],
        } as const);
        await vi.waitFor(() => expect(mocks.workers).toHaveLength(2));
        const workerA = mocks.workers[0]!;
        const workerB = mocks.workers[1]!;
        workerA.reply(workerA.messages[0]!.id);
        workerB.reply(workerB.messages[0]!.id);
        await Promise.all([openA, openB]);
        expect(broker.getSnapshot()).toMatchObject({active: 2, queued: 0});

        // Close session 99: holder A errors, then holder B runs with its own memory covered.
        const closePromise = runDesktopPageOpsWasm(wasmPath, {kind: 'closeOcrTextVisibilitySession', sessionId: 99} as const);
        await vi.waitFor(() => expect(workerA.messages).toHaveLength(2));
        // Holder A is dispatched first.
        expect(workerB.messages).toHaveLength(1);
        expect(broker.getSnapshot()).toMatchObject({active: 2, used: {nativeProcesses: 0}});

        workerA.emitter.emit('message', {
            id: workerA.messages[1]!.id,
            ok: false,
            kind: 'closeOcrTextVisibilitySession',
            error: 'close holder A failed',
            scope: 'page-ops',
            generation: 1,
            peakLinearBytes: 64 * 1024,
            retainedLinearBytes: 64 * 1024,
            retirementLimitBytes: 256 * 1024 * 1024,
        });

        // Holder B's close resumes under a working reservation.
        await vi.waitFor(() => expect(workerB.messages).toHaveLength(2));
        expect(broker.getSnapshot()).toMatchObject({active: 2, used: {nativeProcesses: 0}});

        // Fail holder B's termination proof via unexpected exit -> lease stays retained.
        workerB.terminateImpl = () => Promise.reject(new Error('terminate failed'));
        workerB.emitter.emit('exit', 1);

        const failure = await closePromise.catch((error: unknown) => error);
        const {getUnprovenNativeTerminationDetail} = await import('@electron/utils/nativeTerminationProof');
        expect(failure).toMatchObject({message: 'close holder A failed'});
        expect(getUnprovenNativeTerminationDetail(failure)).toBeDefined();
        await Promise.resolve();
        expect(broker.getSnapshot()).toMatchObject({active: 2, used: {nativeProcesses: 0}});
    });

    it('stops dispatching subsequent visibility-session holders once the absolute deadline has elapsed', async () => {
        vi.useFakeTimers();
        try {
            vi.setSystemTime(1_000);
            const {runDesktopPageOpsWasm} = await import('@electron/native-tools/pdfPageOpsWorkerClient');
            const wasmPath = '/fake/evb-pdf-page-ops.wasm';

            const openA = runDesktopPageOpsWasm(wasmPath, {
                kind: 'ocrTextVisibility',
                inputPath: '/fake/a.pdf',
                sessionId: 100,
                pages: [1],
            } as const);
            const openB = runDesktopPageOpsWasm(wasmPath, {
                kind: 'ocrTextVisibility',
                inputPath: '/fake/b.pdf',
                sessionId: 100,
                pages: [1],
            } as const);
            await vi.advanceTimersByTimeAsync(0);
            expect(mocks.workers).toHaveLength(2);
            const workerA = mocks.workers[0]!;
            const workerB = mocks.workers[1]!;
            workerA.reply(workerA.messages[0]!.id);
            workerB.reply(workerB.messages[0]!.id);
            await Promise.all([openA, openB]);

            const closePromise = runDesktopPageOpsWasm(wasmPath, {kind: 'closeOcrTextVisibilitySession', sessionId: 100} as const, {
                timeoutMs: 30,
                commandLabel: 'page-ops(close-deadline)',
            });
            const closeOutcome = closePromise.catch((error: unknown) => error);
            await vi.advanceTimersByTimeAsync(0);
            expect(workerA.messages).toHaveLength(2);
            // Advance system clock past the 30 ms deadline without firing the deadline timer.
            vi.setSystemTime(1_085);
            workerA.reply(workerA.messages[1]!.id);

            const error = await closeOutcome;
            expect(error).toBeInstanceOf(Error);
            expect((error as Error).message).toBe('page-ops(close-deadline) timed out after 30ms');
            expect(workerB.messages).toHaveLength(1);
        } finally {
            vi.useRealTimers();
        }
    });

    it('removes the deterministic clone staging directory on aborted staged write rollback', async () => {
        const {mkdir, mkdtemp, rm, stat, writeFile} = await import('node:fs/promises');
        const {tmpdir} = await import('node:os');
        const {join} = await import('node:path');
        const {getCloneStagingDirPath} = await import('@node-runtime/pdfPageOpsWasmRunner');
        const {runDesktopPageOpsWasm} = await import('@electron/native-tools/pdfPageOpsWorkerClient');
        const tempDir = await mkdtemp(join(tmpdir(), 'evb-clone-rollback-'));
        try {
            const inputPath = join(tempDir, 'input.pdf');
            const outputPath = join(tempDir, 'output.pdf');
            const abortController = new AbortController();
            const task = runDesktopPageOpsWasm(
                '/fake/evb-pdf-page-ops.wasm',
                {
                    kind: 'saveMutations',
                    inputPath: inputPath,
                    outputPath: outputPath,
                    mode: 'staged',
                    modifiedAt: 'D:20260101000000Z',
                    mutations: {},
                } as const,
                {signal: abortController.signal},
            );
            await vi.waitFor(() => expect(mocks.workers).toHaveLength(1));
            const msg = mocks.workers[0]!.messages[0]!;
            expect(msg.host.stagedOutputPath).toBeTruthy();
            const cloneDir = getCloneStagingDirPath(msg.host.stagedOutputPath!);
            await mkdir(cloneDir, {recursive: true});
            await writeFile(join(cloneDir, 'copy'), 'cloned-bytes', 'utf8');

            abortController.abort(new DOMException('aborted', 'AbortError'));
            await expect(task).rejects.toThrow('aborted');
            await expect(stat(cloneDir)).rejects.toMatchObject({code: 'ENOENT'});
        } finally {
            await rm(tempDir, {recursive: true, force: true});
        }
    });

    it('pins inspect-scan-cleanup-pdf sessions separately from ocr-text-visibility and closes all concurrent holders (S8)', async () => {
        const {runDesktopPageOpsWasm} = await import('@electron/native-tools/pdfPageOpsWorkerClient');
        const wasmPath = '/fake/evb-pdf-page-ops.wasm';

        // Worker 0 opens ocr-text-visibility session 42; Worker 1 opens inspect-scan-cleanup-pdf session 42.
        const ocrOpen = runDesktopPageOpsWasm(wasmPath, {
            kind: 'ocrTextVisibility',
            inputPath: '/fake/ocr.pdf',
            sessionId: 42,
            pages: [1],
        } as const);
        const inspectWindow1 = runDesktopPageOpsWasm(wasmPath, {
            kind: 'inspectScanCleanupPdf',
            inputPath: '/fake/scan.pdf',
            sessionId: 42,
            selector: {kind: 'pages', pages: [1, 2]},
        } as const);
        await vi.waitFor(() => expect(mocks.workers).toHaveLength(2));
        const worker0 = mocks.workers[0]!;
        const worker1 = mocks.workers[1]!;
        worker0.reply(worker0.messages[0]!.id);
        worker1.reply(worker1.messages[0]!.id);
        await Promise.all([ocrOpen, inspectWindow1]);

        // Both workers are idle now; next inspect-scan-cleanup-pdf window with session 42 must pin to worker1 (NOT worker0).
        const inspectWindow2 = runDesktopPageOpsWasm(wasmPath, {
            kind: 'inspectScanCleanupPdf',
            inputPath: '/fake/scan.pdf',
            sessionId: 42,
            selector: {kind: 'pages', pages: [3, 4]},
        } as const);
        await vi.waitFor(() => expect(worker1.messages).toHaveLength(2));
        expect(worker0.messages).toHaveLength(1);

        // While worker1 is busy with window2, a concurrent inspect-scan-cleanup-pdf window3 spills onto worker0.
        const inspectWindow3 = runDesktopPageOpsWasm(wasmPath, {
            kind: 'inspectScanCleanupPdf',
            inputPath: '/fake/scan.pdf',
            sessionId: 42,
            selector: {kind: 'pages', pages: [5, 6]},
        } as const);
        await vi.waitFor(() => expect(worker0.messages).toHaveLength(2));
        worker1.reply(worker1.messages[1]!.id);
        worker0.reply(worker0.messages[1]!.id);
        await Promise.all([inspectWindow2, inspectWindow3]);

        // Closing inspect-scan-cleanup-pdf session 42 must close BOTH holders (worker0 and worker1) without touching ocr-text-visibility:42.
        const closeInspect = runDesktopPageOpsWasm(wasmPath, {kind: 'closeScanCleanupSession', sessionId: 42} as const);
        await vi.waitFor(() => expect(worker0.messages.length + worker1.messages.length).toBe(5));
        if (worker0.messages.length === 3) {
            worker0.reply(worker0.messages[2]!.id);
            await vi.waitFor(() => expect(worker1.messages).toHaveLength(3));
            worker1.reply(worker1.messages[2]!.id);
        } else {
            worker1.reply(worker1.messages[2]!.id);
            await vi.waitFor(() => expect(worker0.messages).toHaveLength(3));
            worker0.reply(worker0.messages[2]!.id);
        }
        await closeInspect;

        // ocr-text-visibility session 42 on worker0 must STILL be tracked and closed on its own close command!
        const closeOcr = runDesktopPageOpsWasm(wasmPath, {kind: 'closeOcrTextVisibilitySession', sessionId: 42} as const);
        await vi.waitFor(() => expect(worker0.messages).toHaveLength(4));
        worker0.reply(worker0.messages[3]!.id);
        await closeOcr;
        expect(worker1.messages).toHaveLength(3);
    });

    it('sizes broker admission for Op 47 and Op 48 from bounded pixels/memory and refuses insufficient enclosing leases (S2)', async () => {
        const {JobBroker} = await import('@electron/resources/jobBroker');
        const {resolvePageOpsWasmResources, runDesktopPageOpsWasm} = await import('@electron/native-tools/pdfPageOpsWorkerClient');
        const MIB = 1024 * 1024;
        const wasmPath = '/fake/evb-pdf-page-ops.wasm';

        // 8,000 x 6,000 = 48,000,000 px Op 47 render must reserve >= 400 MiB.
        const op47LargeArgs = {
            kind: 'renderScanCleanupRaster',
            inputPath: '/fake/scan.pdf',
            outputPath: '/fake/scan.ppm',
            instructions: {pageNumber: 1, dpi: 72, renderBox: 'cropBox', maxPixels: 48_000_000},
        } as const;
        const op47LargeResources = resolvePageOpsWasmResources(op47LargeArgs);
        expect(op47LargeResources.estimatedResidentBytes).toBeGreaterThanOrEqual(400 * MIB);

        // Op 48 decoded MRC at 48 MP must also reserve >= 400 MiB, while single-layer foreground stays at 128 MiB.
        const op48LargeArgs = {
            kind: 'extractMrcDecodedTuple',
            inputPath: '/fake/mrc.pdf',
            pageNumber: 1,
            backgroundOutputPath: '/fake/bg.png',
            foregroundOutputPath: '/fake/fg.jp2',
            selectionMaskOutputPath: '/fake/mask.png',
            instructions: {maxPixels: 48_000_000},
        } as const;
        expect(resolvePageOpsWasmResources(op48LargeArgs).estimatedResidentBytes).toBeGreaterThanOrEqual(400 * MIB);
        expect(
            resolvePageOpsWasmResources({
                kind: 'extractMrcDecoded',
                inputPath: '/fake/mrc.pdf',
                outputPath: '/fake/fg.jp2',
                instructions: {pageNumber: 1, layer: 'foreground'},
            } as const).estimatedResidentBytes,
        ).toBe(128 * MIB);

        const broker = new JobBroker({
            cpuTokens: 2,
            estimatedResidentBytes: 1024 * MIB,
            nativeProcesses: 2,
            ioWeight: 2,
        });
        mocks.configuredBroker = broker;

        // Standalone admission must charge the sized resident bytes on the broker.
        const standaloneTask = runDesktopPageOpsWasm(wasmPath, op47LargeArgs);
        await vi.waitFor(() => expect(mocks.workers).toHaveLength(1));
        expect(broker.getSnapshot().used.estimatedResidentBytes).toBe(op47LargeResources.estimatedResidentBytes);
        expect(broker.getSnapshot().used.estimatedResidentBytes).toBeGreaterThanOrEqual(400 * MIB);
        mocks.workers[0]!.reply(mocks.workers[0]!.messages[0]!.id, '{"status":"rendered"}', 128 * MIB);
        await standaloneTask;
        expect(broker.getSnapshot().used.estimatedResidentBytes).toBe(128 * MIB);

        // An enclosing brokerRun lease with only 128 MiB must be refused cleanly without dispatching a worker.
        await broker.run(
            {
                ownerId: 'under-sized-parent',
                kind: 'scan-cleanup',
                priority: 'user',
                resources: {
                    cpuTokens: 1,
                    estimatedResidentBytes: 128 * MIB,
                    nativeProcesses: 1,
                    ioWeight: 1,
                },
            },
            async (brokerRun) => {
                await expect(runDesktopPageOpsWasm(wasmPath, op47LargeArgs, {brokerRun})).rejects.toThrow(
                    /insufficient for renderScanCleanupRaster/u,
                );
                await expect(runDesktopPageOpsWasm(wasmPath, op48LargeArgs, {brokerRun})).rejects.toThrow(
                    /insufficient for extractMrcDecodedTuple/u,
                );
                expect(mocks.workers[0]!.messages).toHaveLength(1);
            },
        );

        // An enclosing brokerRun lease covering the required resident bytes is admitted and dispatched.
        await broker.run(
            {
                ownerId: 'sized-parent',
                kind: 'scan-cleanup',
                priority: 'user',
                resources: {
                    cpuTokens: 1,
                    estimatedResidentBytes: 512 * MIB,
                    nativeProcesses: 1,
                    ioWeight: 1,
                },
            },
            async (brokerRun) => {
                const task = runDesktopPageOpsWasm(wasmPath, op47LargeArgs, {brokerRun});
                await vi.waitFor(() => expect(mocks.workers[0]!.messages).toHaveLength(2));
                mocks.workers[0]!.reply(mocks.workers[0]!.messages[1]!.id, '{"status":"rendered"}', 128 * MIB);
                await expect(task).resolves.toEqual({status: 'rendered'});
            },
        );
    });

    it('reuses a live session below the runner limit and retires on retained bytes above it', async () => {
        const {JobBroker} = await import('@electron/resources/jobBroker');
        const {getUnprovenNativeTerminationDetail} = await import('@electron/utils/nativeTerminationProof');
        const {runDesktopPageOpsWasm} = await import('@electron/native-tools/pdfPageOpsWorkerClient');
        const MIB = 1024 * 1024;
        const wasmPath = '/fake/evb-pdf-page-ops.wasm';
        const smallRequest = {kind: 'pageGeometry', inputPath: '/fake/a.pdf', pageNumber: 1} as const;
        const sample = (peak: number, retained: number): IWasmLinearMemorySample => ({
            scope: 'page-ops',
            generation: 1,
            peakLinearBytes: peak * MIB,
            retainedLinearBytes: retained * MIB,
        });

        const broker = new JobBroker({
            cpuTokens: 2,
            estimatedResidentBytes: 1024 * MIB,
            nativeProcesses: 2,
            ioWeight: 2,
        });
        mocks.configuredBroker = broker;

        // 1. Successful high-water retirement: task waits for terminate() to resolve before settling,
        // and the subsequent request spawns a fresh worker.
        const terminateGate = Promise.withResolvers<number>();
        mocks.nextTerminateImpl = () => terminateGate.promise;
        const sessionRequest = {
            kind: 'ocrTextVisibility',
            inputPath: '/fake/a.pdf',
            sessionId: 15,
            pages: [1],
        } as const;
        const atLimit = runDesktopPageOpsWasm(wasmPath, sessionRequest);
        await vi.waitFor(() => expect(mocks.workers[0]?.messages).toHaveLength(1));
        const worker0 = mocks.workers[0]!;
        worker0.reply(worker0.messages[0]!.id, '{}', undefined, sample(640, 4), 512 * MIB);
        await expect(atLimit).resolves.toEqual({});
        expect(worker0.terminateCalls).toBe(0);

        const large = runDesktopPageOpsWasm(wasmPath, {...sessionRequest, pages: [2]});
        await vi.waitFor(() => expect(worker0.messages).toHaveLength(2));
        worker0.reply(worker0.messages[1]!.id, '{}', undefined, sample(300, 300), 512 * MIB);
        await large;
        const small = runDesktopPageOpsWasm(wasmPath, {...sessionRequest, pages: [3]});
        await vi.waitFor(() => expect(worker0.messages).toHaveLength(3));
        worker0.reply(worker0.messages[2]!.id, '{}', undefined, sample(300, 300), 512 * MIB);
        await small;
        expect(worker0.terminateCalls).toBe(0);
        expect(broker.getSnapshot().parked.standaloneBytes).toBe(300 * MIB);
        const highWaterTask = runDesktopPageOpsWasm(wasmPath, {...sessionRequest, pages: [4]});
        await vi.waitFor(() => expect(worker0.messages).toHaveLength(4));
        let highWaterResolved = false;
        void highWaterTask.then(() => {
            highWaterResolved = true;
        });

        worker0.reply(worker0.messages[3]!.id, '{}', undefined, sample(513, 513), 512 * MIB);
        await Promise.resolve();
        await Promise.resolve();
        expect(worker0.terminateCalls).toBe(1);
        expect(highWaterResolved).toBe(false);
        expect(broker.getSnapshot().active).toBe(1);

        terminateGate.resolve(0);
        await expect(highWaterTask).resolves.toEqual({});
        await vi.waitFor(() => expect(broker.getSnapshot().active).toBe(0));

        // Next call must spawn a brand-new worker (worker0 was retired).
        const followUp = runDesktopPageOpsWasm(wasmPath, smallRequest);
        await vi.waitFor(() => expect(mocks.workers).toHaveLength(2));
        mocks.workers[1]!.reply(mocks.workers[1]!.messages[0]!.id, '{}', 64 * MIB, sample(64, 64));
        await expect(followUp).resolves.toEqual({});

        // 2. Failed high-water retirement termination rejects with unproven termination marker and retains broker charge.
        mocks.workers[1]!.terminateImpl = () => Promise.reject(new Error('retirement terminate failed'));
        const failedRetireTask = runDesktopPageOpsWasm(wasmPath, {kind: 'pageGeometry', inputPath: '/fake/b.pdf', pageNumber: 1} as const);
        await vi.waitFor(() => expect(mocks.workers[1]!.messages).toHaveLength(2));
        mocks.workers[1]!.reply(mocks.workers[1]!.messages[1]!.id, '{}', 300 * MIB, sample(300, 300));

        let caught: unknown;
        try {
            await failedRetireTask;
        } catch (error) {
            caught = error;
        }
        expect(caught).toBeInstanceOf(Error);
        expect(getUnprovenNativeTerminationDetail(caught)).toBeDefined();
        await Promise.resolve();
        expect(broker.getSnapshot()).toMatchObject({active: 1, used: {nativeProcesses: 0}});
    });

    it('attaches unproven termination marker and retains staging partials when abort termination proof fails (S3)', async () => {
        const {mkdtemp, rm, stat, writeFile} = await import('node:fs/promises');
        const {tmpdir} = await import('node:os');
        const {join} = await import('node:path');
        const {getUnprovenNativeTerminationDetail} = await import('@electron/utils/nativeTerminationProof');
        const {runDesktopPageOpsWasm} = await import('@electron/native-tools/pdfPageOpsWorkerClient');
        const tempDir = await mkdtemp(join(tmpdir(), 'evb-unproven-term-s3-'));
        try {
            mocks.nextTerminateImpl = () => Promise.reject(new Error('terminate hung'));
            const abortController = new AbortController();
            const task = runDesktopPageOpsWasm(
                '/fake/evb-pdf-page-ops.wasm',
                {
                    kind: 'extractMrcDecodedTuple',
                    inputPath: join(tempDir, 'in.pdf'),
                    pageNumber: 1,
                    backgroundOutputPath: join(tempDir, 'bg.png'),
                    foregroundOutputPath: join(tempDir, 'fg.jp2'),
                    selectionMaskOutputPath: join(tempDir, 'mask.png'),
                } as const,
                {signal: abortController.signal},
            );
            await vi.waitFor(() => expect(mocks.workers).toHaveLength(1));
            const msg = mocks.workers[0]!.messages[0]!;
            expect(msg.host.stagedOutputPaths).toHaveLength(3);
            await writeFile(msg.host.stagedOutputPaths![0]!, 'partial-in-flight', 'utf8');

            abortController.abort(new DOMException('aborted', 'AbortError'));
            let caught: unknown;
            try {
                await task;
            } catch (error) {
                caught = error;
            }
            expect(caught).toBeInstanceOf(Error);
            expect((caught as Error).message).toContain('aborted');
            expect(getUnprovenNativeTerminationDetail(caught)).toBeDefined();
            // Partial file must be retained because worker termination was unproven!
            await expect(stat(msg.host.stagedOutputPaths![0]!)).resolves.toBeTruthy();
        } finally {
            await rm(tempDir, {recursive: true, force: true});
        }
    });

    it('sizes a padded legacy raster sidecar as a typed request before broker admission', async () => {
        const {JobBroker} = await import('@electron/resources/jobBroker');
        const {runDesktopPageOpsWasm} = await import('@electron/native-tools/pdfPageOpsWorkerClient');
        const root = await fsPromises.mkdtemp(join(tmpdir(), 'page-ops-legacy-resources-'));
        const wasmPath = '/fake/evb-pdf-page-ops.wasm';
        const instructions = {pageNumber: 1, dpi: 72, renderBox: 'cropBox', maxPixels: 80_000_000};
        const sidecar = join(root, 'raster.json');
        const mib = 1024 * 1024;
        const args = [
            'render-scan-cleanup-raster',
            '--input',
            join(root, 'input.pdf'),
            '--output',
            join(root, 'output.ppm'),
            '--instructions-file',
            sidecar,
        ];
        const broker = new JobBroker({cpuTokens: 2, estimatedResidentBytes: 2048 * mib, nativeProcesses: 2, ioWeight: 2});
        mocks.configuredBroker = broker;
        try {
            await fsPromises.writeFile(sidecar, ` ${' '.repeat(300 * 1024)}${JSON.stringify(instructions)}`);
            await broker.run(
                {
                    ownerId: 'small-parent',
                    kind: 'scan-cleanup',
                    priority: 'user',
                    resources: {cpuTokens: 1, estimatedResidentBytes: 512 * mib, nativeProcesses: 1, ioWeight: 1},
                },
                async (brokerRun) => {
                    await expect(runDesktopPageOpsWasm(wasmPath, args, {brokerRun})).rejects.toThrow(
                        /insufficient for renderScanCleanupRaster/u,
                    );
                    expect(mocks.workers).toHaveLength(0);
                },
            );

            const result = runDesktopPageOpsWasm(wasmPath, args);
            await vi.waitFor(() => expect(mocks.workers[0]?.messages).toHaveLength(1));
            const worker = mocks.workers[0]!;
            const {id, request} = worker.messages[0]!;
            expect(request).toMatchObject({kind: 'renderScanCleanupRaster', instructions});
            expect(broker.getSnapshot().used.estimatedResidentBytes).toBe(787_108_864);
            worker.reply(id, '{"written":true,"report":{"status":"rendered"}}');
            await expect(result).resolves.toMatchObject({stdout: '{"status":"rendered"}'});
            expect(broker.getSnapshot().used.estimatedResidentBytes).toBe(64 * 1024 * 1024);

            await fsPromises.writeFile(sidecar, '{not-json');
            await expect(runDesktopPageOpsWasm(wasmPath, args)).rejects.toThrow(/Invalid scan raster request JSON/u);
            expect(worker.messages).toHaveLength(1);
        } finally {
            await fsPromises.rm(root, {recursive: true, force: true});
        }
    });

    it('honors abort and timeout during high-water retirement while keeping unproven exit primary (S9 R2)', async () => {
        const {mkdtemp, rm, stat, writeFile} = await import('node:fs/promises');
        const {tmpdir} = await import('node:os');
        const {join} = await import('node:path');
        const {JobBroker} = await import('@electron/resources/jobBroker');
        const {getUnprovenNativeTerminationDetail} = await import('@electron/utils/nativeTerminationProof');
        const {runDesktopPageOpsWasm} = await import('@electron/native-tools/pdfPageOpsWorkerClient');
        const MIB = 1024 * 1024;
        const wasmPath = '/fake/evb-pdf-page-ops.wasm';
        const tempDir = await mkdtemp(join(tmpdir(), 'evb-retire-s9-'));
        try {
            const broker = new JobBroker({
                cpuTokens: 2,
                estimatedResidentBytes: 2048 * MIB,
                nativeProcesses: 2,
                ioWeight: 2,
            });
            mocks.configuredBroker = broker;

            // 1. Abort during high-water retirement rejects (never resolves success) and cleans call-owned partials.
            const gate1 = Promise.withResolvers<number>();
            mocks.nextTerminateImpl = () => gate1.promise;
            const ac1 = new AbortController();
            const task1 = runDesktopPageOpsWasm(
                wasmPath,
                {
                    kind: 'extractMrcDecodedTuple',
                    inputPath: join(tempDir, 'in1.pdf'),
                    pageNumber: 1,
                    backgroundOutputPath: join(tempDir, 'bg1.png'),
                    foregroundOutputPath: join(tempDir, 'fg1.jp2'),
                    selectionMaskOutputPath: join(tempDir, 'mask1.png'),
                } as const,
                {signal: ac1.signal},
            );
            await vi.waitFor(() => expect(mocks.workers).toHaveLength(1));
            const msg1 = mocks.workers[0]!.messages[0]!;
            await writeFile(msg1.host.stagedOutputPaths![0]!, 'owned-partial-1', 'utf8');
            let task1Settled = false;
            const task1Observed = task1.then(
                () => {
                    task1Settled = true;
                    return 'resolved';
                },
                (err: unknown) => {
                    task1Settled = true;
                    return err;
                },
            );

            mocks.workers[0]!.reply(msg1.id, '{"status":"extracted"}', 300 * MIB);
            await Promise.resolve();
            await Promise.resolve();
            expect(mocks.workers[0]!.terminateCalls).toBe(1);
            ac1.abort(new DOMException('aborted during retirement', 'AbortError'));
            await Promise.resolve();
            expect(task1Settled).toBe(false);

            gate1.resolve(0);
            const result1 = await task1Observed;
            expect(result1).toBeInstanceOf(Error);
            expect((result1 as Error).message).toContain('aborted during retirement');
            expect(getUnprovenNativeTerminationDetail(result1)).toBeUndefined();
            await expect(stat(msg1.host.stagedOutputPaths![0]!)).rejects.toThrow();
            await vi.waitFor(() => expect(broker.getSnapshot().active).toBe(0));

            // 2. Deadline timeout during high-water retirement rejects and cleans call-owned partials.
            vi.useFakeTimers();
            try {
                const gate2 = Promise.withResolvers<number>();
                mocks.nextTerminateImpl = () => gate2.promise;
                const task2 = runDesktopPageOpsWasm(
                    wasmPath,
                    {
                        kind: 'renderScanCleanupRaster',
                        inputPath: join(tempDir, 'in2.pdf'),
                        outputPath: join(tempDir, 'out2.ppm'),
                        instructions: {pageNumber: 1, dpi: 72, renderBox: 'cropBox', maxPixels: 1_000_000},
                        keepPartials: true,
                    } as const,
                    {timeoutMs: 40, commandLabel: 'op47-retire-timeout'},
                );
                await vi.advanceTimersByTimeAsync(0);
                expect(mocks.workers).toHaveLength(2);
                const msg2 = mocks.workers[1]!.messages[0]!;
                await writeFile(msg2.host.stagedOutputPath!, 'owned-partial-2', 'utf8');
                mocks.workers[1]!.reply(msg2.id, '{"status":"rendered"}', 300 * MIB);
                await vi.advanceTimersByTimeAsync(45);
                gate2.resolve(0);
                await expect(task2).rejects.toThrow(/op47-retire-timeout timed out after 40ms/u);
                await expect(stat(msg2.host.stagedOutputPath!)).rejects.toThrow();
                expect(broker.getSnapshot().active).toBe(0);
            } finally {
                vi.useRealTimers();
            }

            // 3. Abort during retirement + failed exit proof: unproven exit remains primary and retains partial files!
            const gate3 = Promise.withResolvers<number>();
            mocks.nextTerminateImpl = () => gate3.promise;
            const ac3 = new AbortController();
            const task3 = runDesktopPageOpsWasm(
                wasmPath,
                {
                    kind: 'extractMrcDecodedTuple',
                    inputPath: join(tempDir, 'in3.pdf'),
                    pageNumber: 1,
                    backgroundOutputPath: join(tempDir, 'bg3.png'),
                    foregroundOutputPath: join(tempDir, 'fg3.jp2'),
                    selectionMaskOutputPath: join(tempDir, 'mask3.png'),
                } as const,
                {signal: ac3.signal},
            );
            await vi.waitFor(() => expect(mocks.workers).toHaveLength(3));
            const msg3 = mocks.workers[2]!.messages[0]!;
            await writeFile(msg3.host.stagedOutputPaths![0]!, 'owned-partial-3', 'utf8');
            mocks.workers[2]!.reply(msg3.id, '{"status":"extracted"}', 300 * MIB);
            await Promise.resolve();
            await Promise.resolve();
            ac3.abort(new DOMException('aborted before failed exit', 'AbortError'));
            gate3.reject(new Error('retirement exit hung'));

            let caught3: unknown;
            try {
                await task3;
            } catch (error) {
                caught3 = error;
            }
            expect(caught3).toBeInstanceOf(Error);
            expect((caught3 as Error).message).toContain('high-water retirement termination could not be confirmed');
            expect(getUnprovenNativeTerminationDetail(caught3)).toBeDefined();
            await expect(stat(msg3.host.stagedOutputPaths![0]!)).resolves.toBeTruthy();
            expect(broker.getSnapshot()).toMatchObject({active: 1, used: {nativeProcesses: 0}});
        } finally {
            await rm(tempDir, {recursive: true, force: true});
        }
    });

    it('keeps non-keep-partials Op 47 output staged until high-water retirement and cancel checks pass (S11 R3)', async () => {
        const {mkdtemp, readFile, rm, stat, writeFile} = await import('node:fs/promises');
        const {tmpdir} = await import('node:os');
        const {join} = await import('node:path');
        const {JobBroker} = await import('@electron/resources/jobBroker');
        const {runDesktopPageOpsWasm} = await import('@electron/native-tools/pdfPageOpsWorkerClient');
        const MIB = 1024 * 1024;
        const wasmPath = '/fake/evb-pdf-page-ops.wasm';
        const tempDir = await mkdtemp(join(tmpdir(), 'evb-retire-s11-'));
        try {
            const broker = new JobBroker({
                cpuTokens: 2,
                estimatedResidentBytes: 2048 * MIB,
                nativeProcesses: 2,
                ioWeight: 2,
            });
            mocks.configuredBroker = broker;

            // 1. Abort during high-water retirement preserves existing --output and unlinks staged partial.
            const outAbort = join(tempDir, 'existing-abort.ppm');
            await writeFile(outAbort, 'original-content-preserved', 'utf8');
            const gateAbort = Promise.withResolvers<number>();
            mocks.nextTerminateImpl = () => gateAbort.promise;
            const ac = new AbortController();
            const taskAbort = runDesktopPageOpsWasm(
                wasmPath,
                {
                    kind: 'renderScanCleanupRaster',
                    inputPath: join(tempDir, 'in-abort.pdf'),
                    outputPath: outAbort,
                    instructions: {pageNumber: 1, dpi: 72, renderBox: 'cropBox', maxPixels: 1_000_000},
                } as const,
                {signal: ac.signal},
            );
            await vi.waitFor(() => expect(mocks.workers).toHaveLength(1));
            const msgAbort = mocks.workers[0]!.messages[0]!;
            expect(msgAbort.request).toMatchObject({keepPartials: true});
            await writeFile(msgAbort.host.stagedOutputPath!, 'replacement-must-not-publish', 'utf8');
            mocks.workers[0]!.reply(msgAbort.id, '{"compatibility":"exact"}', 300 * MIB);
            await Promise.resolve();
            await Promise.resolve();
            ac.abort(new DOMException('abort during op47 retirement', 'AbortError'));
            gateAbort.resolve(0);

            await expect(taskAbort).rejects.toThrow(/abort during op47 retirement/u);
            expect(await readFile(outAbort, 'utf8')).toBe('original-content-preserved');
            await expect(stat(msgAbort.host.stagedOutputPath!)).rejects.toThrow();

            // 2. Clean high-water retirement publishes staged output to --output after exit proof succeeds.
            const outCommit = join(tempDir, 'existing-commit.ppm');
            await writeFile(outCommit, 'old-content', 'utf8');
            const gateCommit = Promise.withResolvers<number>();
            mocks.nextTerminateImpl = () => gateCommit.promise;
            const taskCommit = runDesktopPageOpsWasm(wasmPath, {
                kind: 'renderScanCleanupRaster',
                inputPath: join(tempDir, 'in-commit.pdf'),
                outputPath: outCommit,
                instructions: {pageNumber: 1, dpi: 72, renderBox: 'cropBox', maxPixels: 1_000_000},
            } as const);
            await vi.waitFor(() => expect(mocks.workers).toHaveLength(2));
            const msgCommit = mocks.workers[1]!.messages[0]!;
            expect(msgCommit.request).toMatchObject({keepPartials: true});
            await writeFile(msgCommit.host.stagedOutputPath!, 'fresh-committed-content', 'utf8');
            mocks.workers[1]!.reply(msgCommit.id, '{"compatibility":"exact"}', 300 * MIB);
            await Promise.resolve();
            await Promise.resolve();
            // Output is still not replaced before worker retirement exit is proven.
            expect(await readFile(outCommit, 'utf8')).toBe('old-content');
            gateCommit.resolve(0);

            const resCommit = await taskCommit;
            expect(resCommit).toEqual({compatibility: 'exact'});
            expect(await readFile(outCommit, 'utf8')).toBe('fresh-committed-content');
            await expect(stat(msgCommit.host.stagedOutputPath!)).rejects.toThrow();
            await vi.waitFor(() => expect(broker.getSnapshot().active).toBe(0));
        } finally {
            await rm(tempDir, {recursive: true, force: true});
        }
    });
    it('cancels a running decrypt and qpdf together and refuses later stages in the same scope', async () => {
        const {runDesktopPageOpsWasm} = await import('@electron/native-tools/pdfPageOpsWorkerClient');
        const {runDesktopQpdfWasm} = await import('@electron/native-tools/qpdfWasmWorkerClient');
        const scope = openCommandCancellationScope();
        const wasmPath = '/fake/evb-pdf-page-ops.wasm';
        const bytes = Uint8Array.of(0xc3, 0xa9, 0, 10, 13);
        const request = {kind: 'decrypt', inputPath: '/fake/a.pdf', outputPath: '/fake/decrypted.pdf', passwordBytes: bytes} as const;
        const options = {cancelGroup: scope.name};
        try {
            const earlier = runDesktopQpdfWasm({command: 'check', inputPath: request.inputPath}, options);
            await vi.waitFor(() => expect(mocks.workers[0]?.messages).toHaveLength(1));
            mocks.workers[0]!.reply(mocks.workers[0]!.messages[0]!.id, 'first stage');
            await expect(earlier).resolves.toMatchObject({stdout: 'first stage'});

            const firstExit = Promise.withResolvers<number>();
            mocks.workers[0]!.terminateImpl = () => firstExit.promise;
            const qpdf = runDesktopQpdfWasm({command: 'page-count', inputPath: request.inputPath}, options);
            const pageOps = runDesktopPageOpsWasm(wasmPath, request, options);
            const settled = Promise.allSettled([qpdf, pageOps]);
            await vi.waitFor(() => expect(mocks.workers[1]?.messages).toHaveLength(1));
            const posted = mocks.workers[1]!.messages[0]!;
            expect(posted.request).toEqual(request);
            const transferred = posted.request?.kind === 'decrypt' ? posted.request.passwordBytes : undefined;
            expect(transferred).not.toBe(bytes);
            expect(posted.transfer).toEqual([transferred?.buffer]);
            expect(posted.transfer?.[0]).not.toBe(bytes.buffer);
            mocks.workers[1]!.terminateImpl = () => Promise.reject(new Error('worker exit not confirmed'));

            const canceled = scope.cancelAndWait();
            expect(scope.canceled).toBe(true);
            await expect(runDesktopPageOpsWasm(wasmPath, request, options)).rejects.toMatchObject({name: 'AbortError'});
            await expect(runDesktopQpdfWasm({command: 'check', inputPath: request.inputPath}, options)).rejects.toMatchObject({
                name: 'AbortError',
            });
            expect(mocks.workers).toHaveLength(2);
            expect(mocks.workers.map((worker) => worker.terminateCalls)).toEqual([1, 1]);

            firstExit.resolve(0);
            await expect(canceled).resolves.toBe(false);
            expect((await settled).map((result) => result.status)).toEqual(['rejected', 'rejected']);
        } finally {
            scope.close();
            bytes.fill(0);
        }
    });

    it('proves an admission-queued decrypt used no child and never posts its password', async () => {
        const {JobBroker} = await import('@electron/resources/jobBroker');
        const {runDesktopPageOpsWasm} = await import('@electron/native-tools/pdfPageOpsWorkerClient');
        const scope = openCommandCancellationScope();
        const broker = new JobBroker({cpuTokens: 1, estimatedResidentBytes: 512 * 1024 * 1024, nativeProcesses: 1, ioWeight: 1});
        mocks.configuredBroker = broker;
        const blocker = await broker.acquire({
            ownerId: 'blocker',
            kind: 'native-command',
            priority: 'user',
            admissionClass: 'leaf',
            resources: {cpuTokens: 1, estimatedResidentBytes: 1, nativeProcesses: 1, ioWeight: 1},
        });
        const proof = vi.fn();
        try {
            const pending = runDesktopPageOpsWasm(
                '/fake/evb-pdf-page-ops.wasm',
                {
                    kind: 'decrypt',
                    inputPath: '/fake/a.pdf',
                    outputPath: '/fake/decrypted.pdf',
                    passwordBytes: Uint8Array.of(1),
                },
                {cancelGroup: scope.name, onTerminationProof: proof},
            );
            const rejected = expect(pending).rejects.toMatchObject({name: 'AbortError'});
            expect(broker.getSnapshot()).toMatchObject({active: 1, queued: 1});
            await expect(scope.cancelAndWait()).resolves.toBe(true);
            await rejected;
            expect(proof).toHaveBeenCalledOnce();
            await expect(proof.mock.calls[0]?.[0]).resolves.toBe(true);
            expect(mocks.workers).toHaveLength(0);
        } finally {
            blocker.release();
            scope.close();
        }
    });

    it('wipes the worker copy if posting fails and preserves the caller-owned bytes', async () => {
        const {runDesktopPageOpsWasm} = await import('@electron/native-tools/pdfPageOpsWorkerClient');
        const passwordBytes = Uint8Array.of(0xce, 0xbb, 0, 13);
        let attempted: Uint8Array | undefined;
        workerHooks.beforePost = ({request}) => {
            if (request?.kind === 'decrypt') {
                attempted = request.passwordBytes;
            }
            throw new Error('post failed');
        };
        try {
            await expect(
                runDesktopPageOpsWasm('/fake/evb-pdf-page-ops.wasm', {
                    kind: 'decrypt',
                    inputPath: '/fake/a.pdf',
                    outputPath: '/fake/decrypted.pdf',
                    passwordBytes,
                }),
            ).rejects.toThrow('post failed');
            expect(attempted).toEqual(new Uint8Array(4));
            expect(passwordBytes).toEqual(Uint8Array.of(0xce, 0xbb, 0, 13));
            expect(mocks.workers[0]?.terminateCalls).toBe(1);
        } finally {
            workerHooks.beforePost = undefined;
            passwordBytes.fill(0);
        }
    });

    it('rolls back an interrupted in-place append after worker exit is proven', async () => {
        const {runDesktopPageOpsWasm} = await import('@electron/native-tools/pdfPageOpsWorkerClient');
        const root = await fsPromises.mkdtemp(join(tmpdir(), 'page-ops-in-place-rollback-'));
        const inputPath = join(root, 'input.pdf');
        const controller = new AbortController();
        const exit = Promise.withResolvers<number>();
        mocks.nextTerminateImpl = () => exit.promise;
        try {
            await fsPromises.writeFile(inputPath, 'original PDF');
            const task = runDesktopPageOpsWasm(
                '/fake/evb-pdf-page-ops.wasm',
                {
                    kind: 'saveMutations',
                    inputPath,
                    outputPath: inputPath,
                    mode: 'in-place',
                    modifiedAt: 'D:20261001000000Z',
                    mutations: {},
                },
                {signal: controller.signal},
            );
            const rejected = expect(task).rejects.toMatchObject({name: 'AbortError'});
            await vi.waitFor(() => expect(mocks.workers[0]?.messages).toHaveLength(1));
            await fsPromises.appendFile(inputPath, ' interrupted revision');
            controller.abort();
            expect(await fsPromises.readFile(inputPath, 'utf8')).toBe('original PDF interrupted revision');
            exit.resolve(0);
            await rejected;
            expect(await fsPromises.readFile(inputPath, 'utf8')).toBe('original PDF');
        } finally {
            exit.resolve(0);
            await fsPromises.rm(root, {recursive: true, force: true});
        }
    });

    it('times out after the write but before rename, then completes a fresh request', async () => {
        const {runDesktopPageOpsWasm} = await import('@electron/native-tools/pdfPageOpsWorkerClient');
        const root = await fsPromises.mkdtemp(join(tmpdir(), 'page-ops-publish-deadline-'));
        const wasmPath = '/fake/evb-pdf-page-ops.wasm';
        const outputPath = join(root, 'out.ppm');
        const request = {
            kind: 'renderScanCleanupRaster',
            inputPath: join(root, 'input.pdf'),
            outputPath,
            instructions: {pageNumber: 1, maxPixels: 1_000_000, dpi: 72, renderBox: 'cropBox'},
        } as const;
        await fsPromises.writeFile(outputPath, 'existing output');
        vi.useFakeTimers();
        try {
            const pending = runDesktopPageOpsWasm(wasmPath, request, {timeoutMs: 100, commandLabel: 'publish'});
            const settled = pending.catch((error: unknown) => error);
            await vi.advanceTimersByTimeAsync(0);
            const worker = mocks.workers[0]!;
            const {id, host} = worker.messages[0]!;
            await fsPromises.writeFile(host.stagedOutputPath!, 'must not publish');
            workerHooks.beforeLstat = (path) => {
                if (path === outputPath) {
                    vi.setSystemTime(Date.now() + 101);
                }
            };
            worker.reply(id, '{"written":true,"report":{"status":"rendered"}}');
            expect(await settled).toMatchObject({message: 'publish timed out after 100ms'});
            expect(await fsPromises.readFile(outputPath, 'utf8')).toBe('existing output');
            await expect(fsPromises.stat(host.stagedOutputPath!)).rejects.toMatchObject({code: 'ENOENT'});

            workerHooks.beforeLstat = undefined;
            const fresh = runDesktopPageOpsWasm(wasmPath, request);
            await vi.advanceTimersByTimeAsync(0);
            const next = worker.messages[1]!;
            await fsPromises.writeFile(next.host.stagedOutputPath!, 'fresh output');
            worker.reply(next.id, '{"written":true,"report":{"status":"rendered"}}');
            await expect(fresh).resolves.toEqual({written: true, report: {status: 'rendered'}});
            expect(await fsPromises.readFile(outputPath, 'utf8')).toBe('fresh output');
        } finally {
            workerHooks.beforeLstat = undefined;
            vi.useRealTimers();
            await fsPromises.rm(root, {force: true, recursive: true});
        }
    });
});
