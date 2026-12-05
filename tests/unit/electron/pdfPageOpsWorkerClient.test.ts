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
