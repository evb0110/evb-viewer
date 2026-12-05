import {EventEmitter} from 'node:events';
import type * as TFsModule from 'node:fs';
import type * as TWasmRunnerModule from '@node-runtime/pdfPageOpsWasmRunner';
import type * as TQpdfRunnerModule from '@node-runtime/qpdfWasmRunner';
import type * as TJobBrokerModule from '@electron/resources/jobBroker';
import type {IWasmLinearMemorySample} from '@contracts/wasmLinearMemory';
import {afterEach, beforeEach, describe, expect, it, vi} from 'vitest';

interface IMockWorkerRecord {
    emitter: EventEmitter;
    messages: Array<{
        id: number;
        args: string[];
    }>;
    terminateCalls: number;
    terminateImpl?: () => Promise<number>;
    reply: (id: number, stdout?: string, linearMemoryBytes?: number, sample?: IWasmLinearMemorySample) => void;
}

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
                reply: (id: number, stdout = '{}', linearMemoryBytes?: number, sample?: IWasmLinearMemorySample) => {
                    this.emit('message', {
                        id,
                        ok: true,
                        ...(linearMemoryBytes === undefined ? {} : {linearMemoryBytes}),
                        ...sample,
                        data: {
                            stdout,
                            stderr: '',
                            exitCode: 0,
                        },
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

        postMessage(message: {id: number; args: string[]}) {
            this.record.messages.push(message);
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

        const taskA = runDesktopPageOpsWasm(wasmPath, [
            'ocr-text-visibility',
            '--session-id',
            '42',
            '--input',
            '/fake/a.pdf',
            '--pages',
            '1',
        ]);
        const taskB = runDesktopPageOpsWasm(wasmPath, ['page-geometry', '--input', '/fake/b.pdf', '--page', '1']);

        await vi.advanceTimersByTimeAsync(0);
        expect(mocks.workers).toHaveLength(2);
        const workerA = mocks.workers[0]!;
        const workerB = mocks.workers[1]!;
        expect(workerA.messages).toHaveLength(1);
        expect(workerB.messages).toHaveLength(1);

        const closeA = runDesktopPageOpsWasm(wasmPath, ['ocr-text-visibility', '--close-session', '42']);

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

    it('acquires a leaf broker lease before taking a worker slot for unleased page-ops and qpdf calls', async () => {
        const {JobBroker} = await import('@electron/resources/jobBroker');
        const {runDesktopPageOpsWasm} = await import('@electron/native-tools/pdfPageOpsWorkerClient');
        const {runDesktopQpdfWasm} = await import('@electron/native-tools/qpdfWasmWorkerClient');
        const broker = new JobBroker({
            cpuTokens: 2,
            estimatedResidentBytes: 512 * 1024 * 1024,
            nativeProcesses: 1,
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
                nativeProcesses: 1,
                ioWeight: 1,
            },
        });

        const pageOpsTask = runDesktopPageOpsWasm('/fake/evb-pdf-page-ops.wasm', [
            'page-geometry',
            '--input',
            '/fake/a.pdf',
            '--page',
            '1',
        ]);
        const qpdfTask = runDesktopQpdfWasm({command: 'page-count', inputPath: '/fake/a.pdf'});
        await Promise.resolve();
        await Promise.resolve();

        // Broker must gate admission BEFORE any worker slot is allocated.
        expect(mocks.workers).toHaveLength(0);
        expect(broker.getSnapshot()).toMatchObject({active: 1, queued: 2});

        blockingLeaf.release();
        await vi.waitFor(() => expect(mocks.workers).toHaveLength(1));
        expect(broker.getSnapshot()).toMatchObject({active: 1, queued: 1});
        mocks.workers[0]!.reply(mocks.workers[0]!.messages[0]!.id, '{"ok":true}');
        await expect(pageOpsTask).resolves.toMatchObject({exitCode: 0});

        await vi.waitFor(() => expect(mocks.workers).toHaveLength(2));
        mocks.workers[1]!.reply(mocks.workers[1]!.messages[0]!.id, '1\n');
        await expect(qpdfTask).resolves.toMatchObject({stdout: '1\n'});
        expect(broker.getSnapshot()).toMatchObject({active: 0, queued: 0});
    });

    it('runs under the exact active parent brokerRun without taking a second lease on page-ops and qpdf', async () => {
        const {JobBroker} = await import('@electron/resources/jobBroker');
        const {runDesktopPageOpsWasm} = await import('@electron/native-tools/pdfPageOpsWorkerClient');
        const {runDesktopQpdfWasm} = await import('@electron/native-tools/qpdfWasmWorkerClient');
        const broker = new JobBroker({
            cpuTokens: 2,
            estimatedResidentBytes: 512 * 1024 * 1024,
            nativeProcesses: 1,
            ioWeight: 2,
        });
        mocks.configuredBroker = broker;

        await broker.run(
            {
                ownerId: 'parent-job',
                kind: 'pdf-conformance',
                priority: 'user',
                resources: {
                    cpuTokens: 2,
                    estimatedResidentBytes: 512 * 1024 * 1024,
                    nativeProcesses: 1,
                    ioWeight: 2,
                },
            },
            async (brokerRun) => {
                const pageOpsPromise = runDesktopPageOpsWasm('/fake/evb-pdf-page-ops.wasm', ['pdf-conformance', '--input', '/fake/a.pdf'], {
                    brokerRun,
                });
                await vi.waitFor(() => expect(mocks.workers).toHaveLength(1));
                expect(broker.getSnapshot()).toMatchObject({active: 1, queued: 0});
                mocks.workers[0]!.reply(mocks.workers[0]!.messages[0]!.id, '{}');
                await pageOpsPromise;

                const qpdfPromise = runDesktopQpdfWasm({command: 'page-count', inputPath: '/fake/a.pdf'}, {brokerRun});
                await vi.waitFor(() => expect(mocks.workers).toHaveLength(2));
                expect(broker.getSnapshot()).toMatchObject({active: 1, queued: 0});
                mocks.workers[1]!.reply(mocks.workers[1]!.messages[0]!.id, '3\n');
                await qpdfPromise;
            },
        );
        expect(broker.getSnapshot()).toMatchObject({active: 0, queued: 0});
    });

    it('retains broker charges until worker termination settles and permanently on failed termination proof', async () => {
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
            ['page-geometry', '--input', '/fake/a.pdf', '--page', '1'],
            {signal: pageOpsAbort.signal},
        );
        await vi.waitFor(() => expect(mocks.workers).toHaveLength(1));
        pageOpsAbort.abort(new DOMException('canceled', 'AbortError'));
        await Promise.resolve();
        // Worker termination is still pending, so the leaf broker charge stays active.
        expect(broker.getSnapshot()).toMatchObject({active: 1, used: {nativeProcesses: 1}});

        terminateGate.resolve(0);
        await expect(pageOpsPromise).rejects.toThrow('canceled');
        await vi.waitFor(() => expect(broker.getSnapshot()).toMatchObject({active: 0, used: {nativeProcesses: 0}}));

        // When worker termination fails to prove exit, the broker retains the charge.
        mocks.nextTerminateImpl = () => Promise.reject(new Error('terminate failed'));
        const qpdfAbort = new AbortController();
        const qpdfPromise = runDesktopQpdfWasm({command: 'check', inputPath: '/fake/a.pdf'}, {signal: qpdfAbort.signal});
        await vi.waitFor(() => expect(mocks.workers).toHaveLength(2));
        qpdfAbort.abort(new DOMException('aborted', 'AbortError'));
        await expect(qpdfPromise).rejects.toThrow('aborted');
        await Promise.resolve();
        expect(broker.getSnapshot()).toMatchObject({active: 1, used: {nativeProcesses: 1}});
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
                cpuTokens: 1,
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
                    cpuTokens: 1,
                    estimatedResidentBytes: 128 * 1024 * 1024,
                    nativeProcesses: 1,
                    ioWeight: 1,
                },
            });
            try {
                const task = runDesktopPageOpsWasm(
                    '/fake/evb-pdf-page-ops.wasm',
                    ['page-geometry', '--input', '/fake/a.pdf', '--page', '1'],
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

    it('closes multiple visibility-session holders sequentially so the lease stays charged until every holder settles', async () => {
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
        const openA = runDesktopPageOpsWasm(wasmPath, [
            'ocr-text-visibility',
            '--session-id',
            '99',
            '--input',
            '/fake/a.pdf',
            '--pages',
            '1',
        ]);
        const openB = runDesktopPageOpsWasm(wasmPath, [
            'ocr-text-visibility',
            '--session-id',
            '99',
            '--input',
            '/fake/b.pdf',
            '--pages',
            '1',
        ]);
        await vi.waitFor(() => expect(mocks.workers).toHaveLength(2));
        const workerA = mocks.workers[0]!;
        const workerB = mocks.workers[1]!;
        workerA.reply(workerA.messages[0]!.id);
        workerB.reply(workerB.messages[0]!.id);
        await Promise.all([openA, openB]);
        expect(broker.getSnapshot()).toMatchObject({active: 0, queued: 0});

        // Close session 99: holder A errors, then holder B runs under the same still-active lease.
        const closePromise = runDesktopPageOpsWasm(wasmPath, ['ocr-text-visibility', '--close-session', '99']);
        await vi.waitFor(() => expect(workerA.messages).toHaveLength(2));
        // Only holder A is dispatched first; holder B waits sequentially.
        expect(workerB.messages).toHaveLength(1);
        expect(broker.getSnapshot()).toMatchObject({active: 1, used: {nativeProcesses: 1}});

        workerA.emitter.emit('message', {
            id: workerA.messages[1]!.id,
            ok: false,
            error: 'close holder A failed',
        });

        // Holder B must now receive its close while the lease is STILL held!
        await vi.waitFor(() => expect(workerB.messages).toHaveLength(2));
        expect(broker.getSnapshot()).toMatchObject({active: 1, used: {nativeProcesses: 1}});

        // Fail holder B's termination proof via unexpected exit -> lease stays retained.
        workerB.terminateImpl = () => Promise.reject(new Error('terminate failed'));
        workerB.emitter.emit('exit', 1);

        await expect(closePromise).rejects.toThrow('close holder A failed');
        await Promise.resolve();
        expect(broker.getSnapshot()).toMatchObject({active: 1, used: {nativeProcesses: 1}});
    });

    it('stops dispatching subsequent visibility-session holders once the absolute deadline has elapsed', async () => {
        vi.useFakeTimers();
        try {
            vi.setSystemTime(1_000);
            const {runDesktopPageOpsWasm} = await import('@electron/native-tools/pdfPageOpsWorkerClient');
            const wasmPath = '/fake/evb-pdf-page-ops.wasm';

            const openA = runDesktopPageOpsWasm(wasmPath, [
                'ocr-text-visibility',
                '--session-id',
                '100',
                '--input',
                '/fake/a.pdf',
                '--pages',
                '1',
            ]);
            const openB = runDesktopPageOpsWasm(wasmPath, [
                'ocr-text-visibility',
                '--session-id',
                '100',
                '--input',
                '/fake/b.pdf',
                '--pages',
                '1',
            ]);
            await vi.advanceTimersByTimeAsync(0);
            expect(mocks.workers).toHaveLength(2);
            const workerA = mocks.workers[0]!;
            const workerB = mocks.workers[1]!;
            workerA.reply(workerA.messages[0]!.id);
            workerB.reply(workerB.messages[0]!.id);
            await Promise.all([openA, openB]);

            const closePromise = runDesktopPageOpsWasm(wasmPath, ['ocr-text-visibility', '--close-session', '100'], {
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
                ['save-mutations', '--input', inputPath, '--output', outputPath, '--append'],
                {signal: abortController.signal},
            );
            await vi.waitFor(() => expect(mocks.workers).toHaveLength(1));
            const msg = mocks.workers[0]!.messages[0] as {id: number; args: string[]; stagedOutputPath?: string};
            expect(msg.stagedOutputPath).toBeTruthy();
            const cloneDir = getCloneStagingDirPath(msg.stagedOutputPath!);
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
        const ocrOpen = runDesktopPageOpsWasm(wasmPath, [
            'ocr-text-visibility',
            '--session-id',
            '42',
            '--input',
            '/fake/ocr.pdf',
            '--pages',
            '1',
        ]);
        const inspectWindow1 = runDesktopPageOpsWasm(wasmPath, [
            'inspect-scan-cleanup-pdf',
            '--session-id',
            '42',
            '--input',
            '/fake/scan.pdf',
            '--pages',
            '1,2',
        ]);
        await vi.waitFor(() => expect(mocks.workers).toHaveLength(2));
        const worker0 = mocks.workers[0]!;
        const worker1 = mocks.workers[1]!;
        worker0.reply(worker0.messages[0]!.id);
        worker1.reply(worker1.messages[0]!.id);
        await Promise.all([ocrOpen, inspectWindow1]);

        // Both workers are idle now; next inspect-scan-cleanup-pdf window with session 42 must pin to worker1 (NOT worker0).
        const inspectWindow2 = runDesktopPageOpsWasm(wasmPath, [
            'inspect-scan-cleanup-pdf',
            '--session-id',
            '42',
            '--input',
            '/fake/scan.pdf',
            '--pages',
            '3,4',
        ]);
        await vi.waitFor(() => expect(worker1.messages).toHaveLength(2));
        expect(worker0.messages).toHaveLength(1);

        // While worker1 is busy with window2, a concurrent inspect-scan-cleanup-pdf window3 spills onto worker0.
        const inspectWindow3 = runDesktopPageOpsWasm(wasmPath, [
            'inspect-scan-cleanup-pdf',
            '--session-id',
            '42',
            '--input',
            '/fake/scan.pdf',
            '--pages',
            '5,6',
        ]);
        await vi.waitFor(() => expect(worker0.messages).toHaveLength(2));
        worker1.reply(worker1.messages[1]!.id);
        worker0.reply(worker0.messages[1]!.id);
        await Promise.all([inspectWindow2, inspectWindow3]);

        // Closing inspect-scan-cleanup-pdf session 42 must close BOTH holders (worker0 and worker1) without touching ocr-text-visibility:42.
        const closeInspect = runDesktopPageOpsWasm(wasmPath, ['inspect-scan-cleanup-pdf', '--close-session', '42']);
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
        const closeOcr = runDesktopPageOpsWasm(wasmPath, ['ocr-text-visibility', '--close-session', '42']);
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
        const op47LargeArgs = [
            'render-scan-cleanup-raster',
            '--input',
            '/fake/scan.pdf',
            '--output',
            '/fake/scan.ppm',
            '--request-json',
            JSON.stringify({pageNumber: 1, dpi: 72, renderBox: 'cropBox', maxPixels: 48_000_000}),
        ];
        const op47LargeResources = resolvePageOpsWasmResources(op47LargeArgs);
        expect(op47LargeResources.estimatedResidentBytes).toBeGreaterThanOrEqual(400 * MIB);

        // Op 48 decoded MRC at 48 MP must also reserve >= 400 MiB, while single-layer foreground stays at 128 MiB.
        const op48LargeArgs = [
            'extract-mrc-decoded',
            '--input',
            '/fake/mrc.pdf',
            '--page',
            '1',
            '--background-output',
            '/fake/bg.png',
            '--foreground-output',
            '/fake/fg.jp2',
            '--selection-mask-output',
            '/fake/mask.png',
            '--request-json',
            JSON.stringify({pageNumber: 1, maxPixels: 48_000_000}),
        ];
        expect(resolvePageOpsWasmResources(op48LargeArgs).estimatedResidentBytes).toBeGreaterThanOrEqual(400 * MIB);
        expect(
            resolvePageOpsWasmResources([
                'extract-mrc-decoded',
                '--input',
                '/fake/mrc.pdf',
                '--output',
                '/fake/fg.jp2',
                '--request-json',
                JSON.stringify({pageNumber: 1, layer: 'foreground'}),
            ]).estimatedResidentBytes,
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
        expect(broker.getSnapshot().used.estimatedResidentBytes).toBe(0);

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
                    /insufficient for render-scan-cleanup-raster/u,
                );
                await expect(runDesktopPageOpsWasm(wasmPath, op48LargeArgs, {brokerRun})).rejects.toThrow(
                    /insufficient for extract-mrc-decoded/u,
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
                await expect(task).resolves.toMatchObject({exitCode: 0});
            },
        );
    });

    it.each([
        {replyFormat: 'legacy reply', withSample: false},
        {replyFormat: 'reply with a request sample', withSample: true},
    ])('retires above 256 MiB after awaiting exit and marks unproven retirement failure (S2, $replyFormat)', async ({withSample}) => {
        const {JobBroker} = await import('@electron/resources/jobBroker');
        const {getUnprovenNativeTerminationDetail} = await import('@electron/utils/nativeTerminationProof');
        const {runDesktopPageOpsWasm} = await import('@electron/native-tools/pdfPageOpsWorkerClient');
        const MIB = 1024 * 1024;
        const wasmPath = '/fake/evb-pdf-page-ops.wasm';
        const smallRequest = ['page-geometry', '--input', '/fake/a.pdf', '--page', '1'];
        const sample = (peak: number, retained: number): IWasmLinearMemorySample | undefined =>
            withSample ? {scope: 'page-ops', generation: 1, peakLinearBytes: peak * MIB, retainedLinearBytes: retained * MIB} : undefined;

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
        const atLimit = runDesktopPageOpsWasm(wasmPath, smallRequest);
        await vi.waitFor(() => expect(mocks.workers[0]?.messages).toHaveLength(1));
        const worker0 = mocks.workers[0]!;
        // Deliberately disagree with the legacy field to catch accidental
        // retirement on a new telemetry field.
        worker0.reply(worker0.messages[0]!.id, '{}', 256 * MIB, sample(320, 320));
        await expect(atLimit).resolves.toMatchObject({stdout: '{}', exitCode: 0});
        expect(worker0.terminateCalls).toBe(0);

        const highWaterTask = runDesktopPageOpsWasm(wasmPath, [
            'render-scan-cleanup-raster',
            '--input',
            '/fake/huge.pdf',
            '--output',
            '/fake/huge.ppm',
            '--request-json',
            JSON.stringify({pageNumber: 1, dpi: 72, renderBox: 'cropBox', maxPixels: 48_000_000}),
        ]);
        await vi.waitFor(() => expect(worker0.messages).toHaveLength(2));
        let highWaterResolved = false;
        void highWaterTask.then(() => {
            highWaterResolved = true;
        });

        worker0.reply(worker0.messages[1]!.id, '{"status":"rendered"}', 324 * MIB, sample(64, 64));
        await Promise.resolve();
        await Promise.resolve();
        expect(worker0.terminateCalls).toBe(1);
        expect(highWaterResolved).toBe(false);
        expect(broker.getSnapshot().active).toBe(1);

        terminateGate.resolve(0);
        await expect(highWaterTask).resolves.toMatchObject({stdout: '{"status":"rendered"}', exitCode: 0});
        await vi.waitFor(() => expect(broker.getSnapshot().active).toBe(0));

        // Next call must spawn a brand-new worker (worker0 was retired).
        const followUp = runDesktopPageOpsWasm(wasmPath, smallRequest);
        await vi.waitFor(() => expect(mocks.workers).toHaveLength(2));
        mocks.workers[1]!.reply(mocks.workers[1]!.messages[0]!.id, '{}', 64 * MIB, sample(64, 64));
        await expect(followUp).resolves.toMatchObject({stdout: '{}', exitCode: 0});

        // 2. Failed high-water retirement termination rejects with unproven termination marker and retains broker charge.
        mocks.workers[1]!.terminateImpl = () => Promise.reject(new Error('retirement terminate failed'));
        const failedRetireTask = runDesktopPageOpsWasm(wasmPath, ['page-geometry', '--input', '/fake/b.pdf', '--page', '1']);
        await vi.waitFor(() => expect(mocks.workers[1]!.messages).toHaveLength(2));
        mocks.workers[1]!.reply(mocks.workers[1]!.messages[1]!.id, '{}', 300 * MIB, sample(300, 0));

        let caught: unknown;
        try {
            await failedRetireTask;
        } catch (error) {
            caught = error;
        }
        expect(caught).toBeInstanceOf(Error);
        expect(getUnprovenNativeTerminationDetail(caught)).toBeDefined();
        await Promise.resolve();
        expect(broker.getSnapshot()).toMatchObject({active: 1, used: {nativeProcesses: 1}});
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
                [
                    'extract-mrc-decoded',
                    '--input',
                    join(tempDir, 'in.pdf'),
                    '--page',
                    '1',
                    '--background-output',
                    join(tempDir, 'bg.png'),
                    '--foreground-output',
                    join(tempDir, 'fg.jp2'),
                    '--selection-mask-output',
                    join(tempDir, 'mask.png'),
                ],
                {signal: abortController.signal},
            );
            await vi.waitFor(() => expect(mocks.workers).toHaveLength(1));
            const msg = mocks.workers[0]!.messages[0] as {id: number; args: string[]; stagedOutputPaths?: string[]};
            expect(msg.stagedOutputPaths).toHaveLength(3);
            await writeFile(msg.stagedOutputPaths![0]!, 'partial-in-flight', 'utf8');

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
            await expect(stat(msg.stagedOutputPaths![0]!)).resolves.toBeTruthy();
        } finally {
            await rm(tempDir, {recursive: true, force: true});
        }
    });

    it('sizes >256 KiB --instructions-file sidecars identically to inline --request-json and refuses under-sized leases (S2 R2)', async () => {
        const {mkdtemp, rm, writeFile} = await import('node:fs/promises');
        const {tmpdir} = await import('node:os');
        const {join} = await import('node:path');
        const {JobBroker} = await import('@electron/resources/jobBroker');
        const {resolvePageOpsWasmResources, runDesktopPageOpsWasm} = await import('@electron/native-tools/pdfPageOpsWorkerClient');
        const MIB = 1024 * 1024;
        const wasmPath = '/fake/evb-pdf-page-ops.wasm';
        const tempDir = await mkdtemp(join(tmpdir(), 'evb-sidecar-s2-'));
        try {
            const payloadObj = {pageNumber: 1, dpi: 72, renderBox: 'cropBox', maxPixels: 80_000_000};
            const inlineJson = JSON.stringify(payloadObj);
            const paddedSidecarPath = join(tempDir, 'large-request.json');
            const paddedJson = `${' '.repeat(300 * 1024)}${inlineJson}`;
            await writeFile(paddedSidecarPath, paddedJson, 'utf8');

            const inlineArgs = [
                'render-scan-cleanup-raster',
                '--input',
                '/fake/scan.pdf',
                '--output',
                '/fake/scan.ppm',
                '--request-json',
                inlineJson,
            ];
            const sidecarArgs = [
                'render-scan-cleanup-raster',
                '--input',
                '/fake/scan.pdf',
                '--output',
                '/fake/scan.ppm',
                '--instructions-file',
                paddedSidecarPath,
            ];

            const inlineRes = resolvePageOpsWasmResources(inlineArgs);
            const sidecarRes = resolvePageOpsWasmResources(sidecarArgs);
            expect(inlineRes.estimatedResidentBytes).toBe(787_108_864);
            expect(sidecarRes.estimatedResidentBytes).toBe(787_108_864);

            const broker = new JobBroker({
                cpuTokens: 2,
                estimatedResidentBytes: 2048 * MIB,
                nativeProcesses: 2,
                ioWeight: 2,
            });
            mocks.configuredBroker = broker;

            // A 512 MiB enclosing lease must refuse the >256 KiB sidecar request without dispatching a worker.
            await broker.run(
                {
                    ownerId: 'lease-512m',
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
                    await expect(runDesktopPageOpsWasm(wasmPath, sidecarArgs, {brokerRun})).rejects.toThrow(
                        /insufficient for render-scan-cleanup-raster/u,
                    );
                    expect(mocks.workers).toHaveLength(0);
                },
            );

            // Standalone run reserves the exact 787,108,864 bytes and dispatches the normalized inline snapshot.
            const task = runDesktopPageOpsWasm(wasmPath, sidecarArgs);
            await vi.waitFor(() => expect(mocks.workers).toHaveLength(1));
            expect(broker.getSnapshot().used.estimatedResidentBytes).toBe(787_108_864);
            const dispatchedArgs = mocks.workers[0]!.messages[0]!.args;
            expect(dispatchedArgs).not.toContain('--instructions-file');
            expect(dispatchedArgs).toContain('--request-json');
            mocks.workers[0]!.reply(mocks.workers[0]!.messages[0]!.id, '{"status":"rendered"}', 128 * MIB);
            await expect(task).resolves.toMatchObject({exitCode: 0});
            expect(broker.getSnapshot().used.estimatedResidentBytes).toBe(0);

            // Invalid JSON sidecar fails consistently before worker dispatch.
            const badSidecarPath = join(tempDir, 'bad-request.json');
            await writeFile(badSidecarPath, '{not-json', 'utf8');
            await expect(
                runDesktopPageOpsWasm(wasmPath, [
                    'render-scan-cleanup-raster',
                    '--input',
                    '/fake/scan.pdf',
                    '--output',
                    '/fake/scan.ppm',
                    '--instructions-file',
                    badSidecarPath,
                ]),
            ).rejects.toThrow(/Invalid scan raster request JSON/u);
            expect(mocks.workers[0]!.messages).toHaveLength(1);
        } finally {
            await rm(tempDir, {recursive: true, force: true});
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
                [
                    'extract-mrc-decoded',
                    '--input',
                    join(tempDir, 'in1.pdf'),
                    '--page',
                    '1',
                    '--background-output',
                    join(tempDir, 'bg1.png'),
                    '--foreground-output',
                    join(tempDir, 'fg1.jp2'),
                    '--selection-mask-output',
                    join(tempDir, 'mask1.png'),
                ],
                {signal: ac1.signal},
            );
            await vi.waitFor(() => expect(mocks.workers).toHaveLength(1));
            const msg1 = mocks.workers[0]!.messages[0] as {id: number; args: string[]; stagedOutputPaths?: string[]};
            await writeFile(msg1.stagedOutputPaths![0]!, 'owned-partial-1', 'utf8');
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
            await expect(stat(msg1.stagedOutputPaths![0]!)).rejects.toThrow();
            await vi.waitFor(() => expect(broker.getSnapshot().active).toBe(0));

            // 2. Deadline timeout during high-water retirement rejects and cleans call-owned partials.
            vi.useFakeTimers();
            try {
                const gate2 = Promise.withResolvers<number>();
                mocks.nextTerminateImpl = () => gate2.promise;
                const task2 = runDesktopPageOpsWasm(
                    wasmPath,
                    [
                        'render-scan-cleanup-raster',
                        '--input',
                        join(tempDir, 'in2.pdf'),
                        '--output',
                        join(tempDir, 'out2.ppm'),
                        '--keep-partials',
                        '--request-json',
                        JSON.stringify({pageNumber: 1, dpi: 72, renderBox: 'cropBox', maxPixels: 1_000_000}),
                    ],
                    {timeoutMs: 40, commandLabel: 'op47-retire-timeout'},
                );
                await vi.advanceTimersByTimeAsync(0);
                expect(mocks.workers).toHaveLength(2);
                const msg2 = mocks.workers[1]!.messages[0] as {id: number; args: string[]; stagedOutputPath?: string};
                await writeFile(msg2.stagedOutputPath!, 'owned-partial-2', 'utf8');
                mocks.workers[1]!.reply(msg2.id, '{"status":"rendered"}', 300 * MIB);
                await vi.advanceTimersByTimeAsync(45);
                gate2.resolve(0);
                await expect(task2).rejects.toThrow(/op47-retire-timeout timed out after 40ms/u);
                await expect(stat(msg2.stagedOutputPath!)).rejects.toThrow();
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
                [
                    'extract-mrc-decoded',
                    '--input',
                    join(tempDir, 'in3.pdf'),
                    '--page',
                    '1',
                    '--background-output',
                    join(tempDir, 'bg3.png'),
                    '--foreground-output',
                    join(tempDir, 'fg3.jp2'),
                    '--selection-mask-output',
                    join(tempDir, 'mask3.png'),
                ],
                {signal: ac3.signal},
            );
            await vi.waitFor(() => expect(mocks.workers).toHaveLength(3));
            const msg3 = mocks.workers[2]!.messages[0] as {id: number; args: string[]; stagedOutputPaths?: string[]};
            await writeFile(msg3.stagedOutputPaths![0]!, 'owned-partial-3', 'utf8');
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
            await expect(stat(msg3.stagedOutputPaths![0]!)).resolves.toBeTruthy();
            expect(broker.getSnapshot()).toMatchObject({active: 1, used: {nativeProcesses: 1}});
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
                [
                    'render-scan-cleanup-raster',
                    '--input',
                    join(tempDir, 'in-abort.pdf'),
                    '--output',
                    outAbort,
                    '--request-json',
                    JSON.stringify({pageNumber: 1, dpi: 72, renderBox: 'cropBox', maxPixels: 1_000_000}),
                ],
                {signal: ac.signal},
            );
            await vi.waitFor(() => expect(mocks.workers).toHaveLength(1));
            const msgAbort = mocks.workers[0]!.messages[0] as {id: number; args: string[]; stagedOutputPath?: string};
            expect(msgAbort.args).toContain('--keep-partials');
            await writeFile(msgAbort.stagedOutputPath!, 'replacement-must-not-publish', 'utf8');
            mocks.workers[0]!.reply(msgAbort.id, '{"compatibility":"exact"}', 300 * MIB);
            await Promise.resolve();
            await Promise.resolve();
            ac.abort(new DOMException('abort during op47 retirement', 'AbortError'));
            gateAbort.resolve(0);

            await expect(taskAbort).rejects.toThrow(/abort during op47 retirement/u);
            expect(await readFile(outAbort, 'utf8')).toBe('original-content-preserved');
            await expect(stat(msgAbort.stagedOutputPath!)).rejects.toThrow();

            // 2. Clean high-water retirement publishes staged output to --output after exit proof succeeds.
            const outCommit = join(tempDir, 'existing-commit.ppm');
            await writeFile(outCommit, 'old-content', 'utf8');
            const gateCommit = Promise.withResolvers<number>();
            mocks.nextTerminateImpl = () => gateCommit.promise;
            const taskCommit = runDesktopPageOpsWasm(wasmPath, [
                'render-scan-cleanup-raster',
                '--input',
                join(tempDir, 'in-commit.pdf'),
                '--output',
                outCommit,
                '--request-json',
                JSON.stringify({pageNumber: 1, dpi: 72, renderBox: 'cropBox', maxPixels: 1_000_000}),
            ]);
            await vi.waitFor(() => expect(mocks.workers).toHaveLength(2));
            const msgCommit = mocks.workers[1]!.messages[0] as {id: number; args: string[]; stagedOutputPath?: string};
            expect(msgCommit.args).toContain('--keep-partials');
            await writeFile(msgCommit.stagedOutputPath!, 'fresh-committed-content', 'utf8');
            mocks.workers[1]!.reply(msgCommit.id, '{"compatibility":"exact"}', 300 * MIB);
            await Promise.resolve();
            await Promise.resolve();
            // Output is still not replaced before worker retirement exit is proven.
            expect(await readFile(outCommit, 'utf8')).toBe('old-content');
            gateCommit.resolve(0);

            const resCommit = await taskCommit;
            expect(resCommit.stdout).toBe('{"compatibility":"exact"}');
            expect(await readFile(outCommit, 'utf8')).toBe('fresh-committed-content');
            await expect(stat(msgCommit.stagedOutputPath!)).rejects.toThrow();
            await vi.waitFor(() => expect(broker.getSnapshot().active).toBe(0));
        } finally {
            await rm(tempDir, {recursive: true, force: true});
        }
    });
});
