import { wasmJobTelemetryRing } from '@wasm-runtime/wasmJobTelemetry';
import type { TDesktopPageOpsRequest } from '@contracts/desktopPdfPageOps';
import type { IDesktopPageOpsHostOptions } from '@node-runtime/pdfPageOpsHost';
import { EventEmitter } from 'node:events';
import type * as TFsModule from 'node:fs';
import * as fsPromises from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { openCommandCancellationScope } from '@electron/native-tools/commandCancellationScope';
import {
    setDesktopWasmOpenLaneForTests,
    type IDesktopWasmLaneHandle,
    type TDesktopWasmEngineFamily,
} from '@electron/native-tools/desktopWasmWorkerPool';
import {
    DESKTOP_ENGINE_HOST_SERVICE_NAMES,
    DesktopEngineHostExitError,
    isBoundedDesktopEnginePlainData,
    type IDesktopEngineLaneStartDescriptor,
} from '@electron/utils/desktopEngineHostProtocol';
import type * as TQpdfRunnerModule from '@node-runtime/qpdfWasmRunner';
import type * as TJobBrokerModule from '@electron/resources/jobBroker';
import type { IWasmLinearMemorySample } from '@contracts/wasmLinearMemory';
import { PDF_OCR_TEXT_VISIBILITY_FORMAT, PDF_OCR_TEXT_VISIBILITY_SCHEMA_VERSION } from '@contracts/pdfOcrTextVisibility';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

const EMPTY_VISIBILITY_REPORT = {
    format: PDF_OCR_TEXT_VISIBILITY_FORMAT,
    schemaVersion: PDF_OCR_TEXT_VISIBILITY_SCHEMA_VERSION,
    pages: [],
};

interface IMockWorkerHostOptions extends IDesktopPageOpsHostOptions {
    passwordFilePath?: string;
    passwordByteLength?: number;
    passwordEmpty?: boolean;
    textBoxAppearanceOutputPath?: string;
}

interface IMockWorkerMessage {
    id: number;
    kind?: TDesktopPageOpsRequest['kind'];
    request?: TDesktopPageOpsRequest;
    requestJsonPath?: string;
    requestJsonByteLength?: number;
    host: IMockWorkerHostOptions;
    /** qpdf requests carry their execute options instead of `host`. */
    options?: { stagedOutputPath?: string; stagedStdoutPath?: string; stagedStderrPath?: string };
}

interface IMockWorkerRecord {
    family: TDesktopWasmEngineFamily;
    start: IDesktopEngineLaneStartDescriptor;
    emitter: EventEmitter;
    messages: IMockWorkerMessage[];
    terminateCalls: number;
    terminateImpl?: () => Promise<number>;
    failure?: Error;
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

vi.mock('@node-runtime/qpdfWasmRunner', async (importOriginal) => ({
    ...(await importOriginal<typeof TQpdfRunnerModule>()),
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

function installFakeHostedLanes() {
    setDesktopWasmOpenLaneForTests((family, start): IDesktopWasmLaneHandle => {
        const emitter = new EventEmitter();
        const terminateImpl = mocks.nextTerminateImpl ?? undefined;
        mocks.nextTerminateImpl = null;
        const exitDeferred = Promise.withResolvers<number>();
        let exited = false;

        emitter.on('exit', (code: number) => {
            if (!exited) {
                exited = true;
                exitDeferred.resolve(code);
            }
        });

        const record: IMockWorkerRecord = {
            family,
            start,
            emitter,
            messages: [],
            terminateCalls: 0,
            ...(terminateImpl ? { terminateImpl } : {}),
            reply: (
                id: number,
                stdout = '{}',
                retainedBytes = 5 * 1024 * 1024,
                sample?: IWasmLinearMemorySample,
                retirementLimitBytes = 256 * 1024 * 1024,
            ) => {
                const posted = record.messages.find((message) => message.id === id);
                const pageOpsKind = posted?.request?.kind ?? posted?.kind;
                // The worker forwards a visibility report as JSON text chunks; a '{}' filler stands for an empty report.
                const data =
                    pageOpsKind === undefined
                        ? { stdout, stderr: '', exitCode: 0 }
                        : pageOpsKind === 'ocrTextVisibility'
                          ? { reportJsonChunks: [stdout === '{}' ? JSON.stringify(EMPTY_VISIBILITY_REPORT) : stdout] }
                          : JSON.parse(stdout);
                emitter.emit('message', {
                    id,
                    ok: true,
                    kind: pageOpsKind,
                    ...(sample ?? {
                        scope: pageOpsKind === undefined ? 'qpdf' : 'page-ops',
                        generation: 1,
                        peakLinearBytes: retainedBytes,
                        retainedLinearBytes: pageOpsKind === undefined ? 0 : retainedBytes,
                    }),
                    retirementLimitBytes,
                    data,
                });
            },
        };
        mocks.workers.push(record);

        const handle: IDesktopWasmLaneHandle = {
            ready: Promise.resolve(),
            get failure() {
                return record.failure;
            },
            get exited() {
                return exited;
            },
            exitProof: exitDeferred.promise,
            postMessage(message: unknown) {
                const typed = message as IMockWorkerMessage;
                workerHooks.beforePost?.(typed);
                record.messages.push(typed);
            },
            terminate() {
                record.terminateCalls += 1;
                if (record.terminateImpl) {
                    return record.terminateImpl().then((code) => {
                        if (!exited) {
                            exited = true;
                            exitDeferred.resolve(code);
                        }
                        return code;
                    });
                }
                if (!exited) {
                    exited = true;
                    exitDeferred.resolve(0);
                }
                return Promise.resolve(0);
            },
            on(event, listener) {
                emitter.on(event, listener);
                return handle;
            },
            once(event, listener) {
                emitter.once(event, listener);
                return handle;
            },
            off(event, listener) {
                emitter.off(event, listener);
                return handle;
            },
            removeAllListeners(event) {
                emitter.removeAllListeners(event);
                return handle;
            },
        };
        return handle;
    });
}

describe('WASM worker JobBroker admission and settlement', () => {
    beforeEach(() => {
        mocks.workers.length = 0;
        mocks.configuredBroker = null;
        mocks.nextTerminateImpl = null;
        installFakeHostedLanes();
    });

    afterEach(async () => {
        const { shutdownPdfPageOpsWorkers } = await import('@electron/native-tools/pdfPageOpsWorkerClient');
        const { shutdownQpdfWasmWorkers } = await import('@electron/native-tools/qpdfWasmWorkerClient');
        await Promise.all([shutdownPdfPageOpsWorkers(), shutdownQpdfWasmWorkers()]);
        setDesktopWasmOpenLaneForTests(null);
        mocks.configuredBroker = null;
        mocks.nextTerminateImpl = null;
    });

    it('waits for admission before starting workers and parks both engines with zero native slots', async () => {
        const { JobBroker } = await import('@electron/resources/jobBroker');
        const { runDesktopPageOpsWasm } = await import('@electron/native-tools/pdfPageOpsWorkerClient');
        const { runDesktopQpdfWasm } = await import('@electron/native-tools/qpdfWasmWorkerClient');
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
            memoryAdmissionTimeoutMs: null,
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
        const qpdfTask = runDesktopQpdfWasm({ command: 'page-count', inputPath: '/fake/a.pdf' });
        await Promise.resolve();
        await Promise.resolve();

        // Admission must complete before a reserved slot starts a worker.
        expect(mocks.workers).toHaveLength(0);
        expect(broker.getSnapshot()).toMatchObject({ active: 1, queued: 2 });

        blockingLeaf.release();
        await vi.waitFor(() => expect(mocks.workers).toHaveLength(1));
        expect(broker.getSnapshot()).toMatchObject({ active: 1, queued: 1, used: { nativeProcesses: 0 } });
        mocks.workers[0]!.reply(mocks.workers[0]!.messages[0]!.id, '{"ok":true}');
        await expect(pageOpsTask).resolves.toEqual({ ok: true });
        expect(broker.getSnapshot().parked).toMatchObject({ standaloneBytes: 64 * 1024 * 1024 });

        await vi.waitFor(() => expect(mocks.workers).toHaveLength(2));
        mocks.workers[1]!.reply(mocks.workers[1]!.messages[0]!.id, '1\n', 96 * 1024 * 1024);
        await expect(qpdfTask).resolves.toMatchObject({ stdout: '1\n' });
        expect(broker.getSnapshot()).toMatchObject({
            active: 2,
            queued: 0,
            parked: { standaloneBytes: 160 * 1024 * 1024 },
            used: { cpuTokens: 0, ioWeight: 0, nativeProcesses: 0, estimatedResidentBytes: 160 * 1024 * 1024 },
        });
        const { shutdownQpdfWasmWorkers } = await import('@electron/native-tools/qpdfWasmWorkerClient');
        const { shutdownPdfPageOpsWorkers } = await import('@electron/native-tools/pdfPageOpsWorkerClient');
        await Promise.all([shutdownPdfPageOpsWorkers(), shutdownQpdfWasmWorkers()]);
        await vi.waitFor(() => expect(broker.getSnapshot().active).toBe(0));
    });

    it('holds idle qpdf memory under pressure until the evicted worker exits', async () => {
        const { JobBroker } = await import('@electron/resources/jobBroker');
        const { runDesktopQpdfWasm } = await import('@electron/native-tools/qpdfWasmWorkerClient');
        const MiB = 1024 * 1024;
        const capacity = { cpuTokens: 1, estimatedResidentBytes: 192 * MiB, nativeProcesses: 0, ioWeight: 1 };
        const broker = new JobBroker(capacity);
        mocks.configuredBroker = broker;
        const run = () => runDesktopQpdfWasm({ command: 'page-count', inputPath: '/fake/a.pdf' });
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
        const batch = broker.acquire({
            ownerId: 'bulk',
            kind: 'bulk',
            priority: 'background',
            memoryAdmissionTimeoutMs: null,
            resources: capacity,
        });
        expect(worker.terminateCalls).toBe(1);
        expect(broker.getSnapshot()).toMatchObject({
            queued: 1,
            parked: { standaloneBytes: 96 * MiB },
            used: { cpuTokens: 0, nativeProcesses: 0, ioWeight: 0 },
        });
        await Promise.resolve();
        expect(broker.getSnapshot().queued).toBe(1);
        worker.emitter.emit('exit', 0);

        (await batch).release();
        expect(broker.getSnapshot()).toMatchObject({ active: 0, queued: 0, parked: { standaloneBytes: 0 } });
    });

    it('reselects a cold qpdf worker if the warm lane exits while admission is queued', async () => {
        const { JobBroker } = await import('@electron/resources/jobBroker');
        const { runDesktopQpdfWasm } = await import('@electron/native-tools/qpdfWasmWorkerClient');
        const MiB = 1024 * 1024;
        const broker = new JobBroker({ cpuTokens: 1, estimatedResidentBytes: 256 * MiB, nativeProcesses: 0, ioWeight: 1 });
        mocks.configuredBroker = broker;
        const run = () => runDesktopQpdfWasm({ command: 'page-count', inputPath: '/fake/a.pdf' });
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
            memoryAdmissionTimeoutMs: null,
            resources: { cpuTokens: 1, estimatedResidentBytes: 64 * MiB, nativeProcesses: 0, ioWeight: 1 },
        });
        const next = run();
        expect(broker.getSnapshot()).toMatchObject({ queued: 1, parked: { standaloneBytes: 64 * MiB } });
        worker.emitter.emit('exit', 0);
        expect(broker.getSnapshot()).toMatchObject({ queued: 1, parked: { standaloneBytes: 0 } });
        blocker.release();

        await vi.waitFor(() => expect(mocks.workers[1]?.messages).toHaveLength(1));
        expect(worker.messages).toHaveLength(1);
        const replacement = mocks.workers[1]!;
        replacement.reply(replacement.messages[0]!.id, '2');
        await expect(next).resolves.toMatchObject({ stdout: '2' });
    });

    it('runs under the exact active parent brokerRun with zero native slots and without a second charge for PageOps or qpdf', async () => {
        const { JobBroker } = await import('@electron/resources/jobBroker');
        const { runDesktopPageOpsWasm } = await import('@electron/native-tools/pdfPageOpsWorkerClient');
        const { runDesktopQpdfWasm } = await import('@electron/native-tools/qpdfWasmWorkerClient');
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
                memoryAdmissionTimeoutMs: null,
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
                    { kind: 'conformance', inputPath: '/fake/a.pdf' } as const,
                    {
                        brokerRun,
                    },
                );
                await vi.waitFor(() => expect(mocks.workers).toHaveLength(1));
                expect(broker.getSnapshot()).toMatchObject({
                    active: 1,
                    queued: 0,
                    used: { nativeProcesses: 0, cpuTokens: 2, estimatedResidentBytes: 512 * 1024 * 1024 },
                });
                mocks.workers[0]!.reply(mocks.workers[0]!.messages[0]!.id, '{}');
                await pageOpsPromise;
                expect(broker.getSnapshot().parked).toMatchObject({ attachedBytes: 64 * 1024 * 1024, standaloneBytes: 0 });

                const qpdfPromise = runDesktopQpdfWasm({ command: 'page-count', inputPath: '/fake/a.pdf' }, { brokerRun });
                await vi.waitFor(() => expect(mocks.workers).toHaveLength(2));
                expect(broker.getSnapshot()).toMatchObject({
                    active: 1,
                    queued: 0,
                    used: { nativeProcesses: 0, cpuTokens: 2, estimatedResidentBytes: 512 * 1024 * 1024 },
                });
                mocks.workers[1]!.reply(mocks.workers[1]!.messages[0]!.id, '3\n');
                await qpdfPromise;
            },
        );
        expect(broker.getSnapshot()).toMatchObject({
            active: 2,
            queued: 0,
            parked: { standaloneBytes: 128 * 1024 * 1024, attachedBytes: 0 },
        });
    });

    it('retires an enclosed lane whose reply arrives after its parent lease settled', async () => {
        const { JobBroker } = await import('@electron/resources/jobBroker');
        const { runDesktopPageOpsWasm } = await import('@electron/native-tools/pdfPageOpsWorkerClient');
        const broker = new JobBroker({
            cpuTokens: 2,
            estimatedResidentBytes: 512 * 1024 * 1024,
            nativeProcesses: 0,
            ioWeight: 2,
        });
        mocks.configuredBroker = broker;

        let pageOpsPromise: Promise<unknown> | undefined;
        // A restarted scan-cleanup detection settles its lease while a PageOps
        // leaf it started is still in flight.
        await broker.run(
            {
                ownerId: 'scan-cleanup',
                kind: 'scan-cleanup',
                priority: 'user',
                memoryAdmissionTimeoutMs: null,
                resources: {
                    cpuTokens: 2,
                    estimatedResidentBytes: 512 * 1024 * 1024,
                    nativeProcesses: 0,
                    ioWeight: 2,
                },
            },
            async (brokerRun) => {
                pageOpsPromise = runDesktopPageOpsWasm(
                    '/fake/evb-pdf-page-ops.wasm',
                    { kind: 'conformance', inputPath: '/fake/a.pdf' } as const,
                    { brokerRun },
                );
                pageOpsPromise.catch(() => undefined);
                await vi.waitFor(() => expect(mocks.workers).toHaveLength(1));
            },
        );

        // The late reply must not charge the settled lease. Throwing here ran
        // inside the utility-process message handler and crashed the main process.
        expect(() => mocks.workers[0]!.reply(mocks.workers[0]!.messages[0]!.id, '{}')).not.toThrow();
        await pageOpsPromise;
        await vi.waitFor(() => expect(mocks.workers[0]!.terminateCalls).toBe(1));
        await vi.waitFor(() => expect(broker.getSnapshot().parked).toMatchObject({ attachedBytes: 0, standaloneBytes: 0 }));
    });

    it('reuses a warm enclosed lane against the full parent lease budget alongside sibling attached lanes', async () => {
        const { JobBroker } = await import('@electron/resources/jobBroker');
        const { runDesktopPageOpsWasm } = await import('@electron/native-tools/pdfPageOpsWorkerClient');
        const MIB = 1024 * 1024;
        const broker = new JobBroker({
            cpuTokens: 4,
            estimatedResidentBytes: 2048 * MIB,
            nativeProcesses: 2,
            ioWeight: 2,
        });
        mocks.configuredBroker = broker;
        await broker.run(
            {
                ownerId: 'enclosed-siblings',
                kind: 'scan-cleanup-detect-all',
                priority: 'user',
                memoryAdmissionTimeoutMs: null,
                resources: {
                    cpuTokens: 4,
                    estimatedResidentBytes: 1024 * MIB,
                    nativeProcesses: 1,
                    ioWeight: 2,
                },
            },
            async (brokerRun) => {
                // Attach 512 MiB of sibling engine lanes to the same parent lease before reusing an Op 47 session lane.
                broker.attachLaneMemory(brokerRun.lease, {
                    laneId: 'scan-cleanup-sibling-1',
                    coveredBudgetBytes: 1024 * MIB,
                    bytes: 256 * MIB,
                });
                broker.attachLaneMemory(brokerRun.lease, {
                    laneId: 'scan-cleanup-sibling-2',
                    coveredBudgetBytes: 1024 * MIB,
                    bytes: 256 * MIB,
                });
                const first = runDesktopPageOpsWasm(
                    '/fake/evb-pdf-page-ops.wasm',
                    {
                        kind: 'ocrTextVisibility',
                        inputPath: '/fake/a.pdf',
                        sessionId: 77,
                        pages: [1],
                    },
                    { brokerRun },
                );
                await vi.waitFor(() => expect(mocks.workers).toHaveLength(1));
                mocks.workers[0]!.reply(mocks.workers[0]!.messages[0]!.id, JSON.stringify(EMPTY_VISIBILITY_REPORT));
                await first;

                // Second call on the same warm session must reuse the lane without spurious over-budget eviction.
                const second = runDesktopPageOpsWasm(
                    '/fake/evb-pdf-page-ops.wasm',
                    {
                        kind: 'ocrTextVisibility',
                        inputPath: '/fake/a.pdf',
                        sessionId: 77,
                        pages: [2],
                    },
                    { brokerRun },
                );
                await vi.waitFor(() => expect(mocks.workers[0]!.messages).toHaveLength(2));
                expect(mocks.workers).toHaveLength(1);
                mocks.workers[0]!.reply(mocks.workers[0]!.messages[1]!.id, JSON.stringify(EMPTY_VISIBILITY_REPORT));
                await second;
            },
        );
    });

    it('closes multiple visibility-session holders sequentially and collects exit proofs from every holder', async () => {
        const { JobBroker } = await import('@electron/resources/jobBroker');
        const { runDesktopPageOpsWasm } = await import('@electron/native-tools/pdfPageOpsWorkerClient');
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
        expect(broker.getSnapshot()).toMatchObject({ active: 2, queued: 0 });

        // Close session 99: holder A errors, then holder B runs with its own memory covered.
        const closePromise = runDesktopPageOpsWasm(wasmPath, { kind: 'closeOcrTextVisibilitySession', sessionId: 99 } as const);
        await vi.waitFor(() => expect(workerA.messages).toHaveLength(2));
        // Holder A is dispatched first.
        expect(workerB.messages).toHaveLength(1);
        expect(broker.getSnapshot()).toMatchObject({ active: 2, used: { nativeProcesses: 0 } });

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
        expect(broker.getSnapshot()).toMatchObject({ active: 2, used: { nativeProcesses: 0 } });

        // Fail holder B's termination proof via unexpected exit -> lease stays retained.
        workerB.terminateImpl = () => Promise.reject(new Error('terminate failed'));
        workerB.emitter.emit('exit', 1);

        const failure = await closePromise.catch((error: unknown) => error);
        const { getUnprovenNativeTerminationDetail } = await import('@electron/utils/nativeTerminationProof');
        expect(failure).toMatchObject({ message: 'close holder A failed' });
        expect(getUnprovenNativeTerminationDetail(failure)).toBeDefined();
        await Promise.resolve();
        expect(broker.getSnapshot()).toMatchObject({ active: 2, used: { nativeProcesses: 0 } });
    });

    it('removes the deterministic clone staging directory on aborted staged write rollback', async () => {
        const { mkdir, mkdtemp, rm, stat, writeFile } = await import('node:fs/promises');
        const { tmpdir } = await import('node:os');
        const { join } = await import('node:path');
        const { getCloneStagingDirPath } = await import('@node-runtime/pdfPageOpsHost');
        const { runDesktopPageOpsWasm } = await import('@electron/native-tools/pdfPageOpsWorkerClient');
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
                { signal: abortController.signal },
            );
            await vi.waitFor(() => expect(mocks.workers).toHaveLength(1));
            const msg = mocks.workers[0]!.messages[0]!;
            expect(msg.host.stagedOutputPath).toBeTruthy();
            const cloneDir = getCloneStagingDirPath(msg.host.stagedOutputPath!);
            await mkdir(cloneDir, { recursive: true });
            await writeFile(join(cloneDir, 'copy'), 'cloned-bytes', 'utf8');

            abortController.abort(new DOMException('aborted', 'AbortError'));
            await expect(task).rejects.toThrow('aborted');
            await expect(stat(cloneDir)).rejects.toMatchObject({ code: 'ENOENT' });
        } finally {
            await rm(tempDir, { recursive: true, force: true });
        }
    });

    it('reuses a live session below the runner limit and retires on retained bytes above it', async () => {
        const { JobBroker } = await import('@electron/resources/jobBroker');
        const { getUnprovenNativeTerminationDetail } = await import('@electron/utils/nativeTerminationProof');
        const { runDesktopPageOpsWasm } = await import('@electron/native-tools/pdfPageOpsWorkerClient');
        const MIB = 1024 * 1024;
        const wasmPath = '/fake/evb-pdf-page-ops.wasm';
        const smallRequest = { kind: 'pageGeometry', inputPath: '/fake/a.pdf', pageNumber: 1 } as const;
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
        await expect(atLimit).resolves.toEqual(EMPTY_VISIBILITY_REPORT);
        expect(worker0.terminateCalls).toBe(0);

        const large = runDesktopPageOpsWasm(wasmPath, { ...sessionRequest, pages: [2] });
        await vi.waitFor(() => expect(worker0.messages).toHaveLength(2));
        worker0.reply(worker0.messages[1]!.id, '{}', undefined, sample(300, 300), 512 * MIB);
        await large;
        const small = runDesktopPageOpsWasm(wasmPath, { ...sessionRequest, pages: [3] });
        await vi.waitFor(() => expect(worker0.messages).toHaveLength(3));
        worker0.reply(worker0.messages[2]!.id, '{}', undefined, sample(300, 300), 512 * MIB);
        await small;
        expect(worker0.terminateCalls).toBe(0);
        expect(broker.getSnapshot().parked.standaloneBytes).toBe(300 * MIB);
        const highWaterTask = runDesktopPageOpsWasm(wasmPath, { ...sessionRequest, pages: [4] });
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
        await expect(highWaterTask).resolves.toEqual(EMPTY_VISIBILITY_REPORT);
        await vi.waitFor(() => expect(broker.getSnapshot().active).toBe(0));

        // Next call must spawn a brand-new worker (worker0 was retired).
        const followUp = runDesktopPageOpsWasm(wasmPath, smallRequest);
        await vi.waitFor(() => expect(mocks.workers).toHaveLength(2));
        mocks.workers[1]!.reply(mocks.workers[1]!.messages[0]!.id, '{}', 64 * MIB, sample(64, 64));
        await expect(followUp).resolves.toEqual({});

        // 2. Failed high-water retirement termination rejects with unproven termination marker and retains broker charge.
        mocks.workers[1]!.terminateImpl = () => Promise.reject(new Error('retirement terminate failed'));
        const failedRetireTask = runDesktopPageOpsWasm(wasmPath, {
            kind: 'pageGeometry',
            inputPath: '/fake/b.pdf',
            pageNumber: 1,
        } as const);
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
        expect(broker.getSnapshot()).toMatchObject({ active: 1, used: { nativeProcesses: 0 } });
    });

    it('sizes a typed raster request before broker admission', async () => {
        const { JobBroker } = await import('@electron/resources/jobBroker');
        const { runDesktopPageOpsWasm } = await import('@electron/native-tools/pdfPageOpsWorkerClient');
        const root = await fsPromises.mkdtemp(join(tmpdir(), 'page-ops-typed-resources-'));
        const wasmPath = '/fake/evb-pdf-page-ops.wasm';
        const instructions = { pageNumber: 1, dpi: 72, renderBox: 'cropBox' as const, maxPixels: 80_000_000 };
        const mib = 1024 * 1024;
        const request = {
            kind: 'renderScanCleanupRaster' as const,
            inputPath: join(root, 'input.pdf'),
            outputPath: join(root, 'output.ppm'),
            instructions,
        };
        const broker = new JobBroker({ cpuTokens: 2, estimatedResidentBytes: 2048 * mib, nativeProcesses: 2, ioWeight: 2 });
        mocks.configuredBroker = broker;
        try {
            await broker.run(
                {
                    ownerId: 'small-parent',
                    kind: 'scan-cleanup',
                    priority: 'user',
                    memoryAdmissionTimeoutMs: null,
                    resources: { cpuTokens: 1, estimatedResidentBytes: 512 * mib, nativeProcesses: 1, ioWeight: 1 },
                },
                async (brokerRun) => {
                    await expect(runDesktopPageOpsWasm(wasmPath, request, { brokerRun })).rejects.toThrow(
                        /insufficient for renderScanCleanupRaster/u,
                    );
                    expect(mocks.workers).toHaveLength(0);
                },
            );

            const result = runDesktopPageOpsWasm(wasmPath, request);
            await vi.waitFor(() => expect(mocks.workers[0]?.messages).toHaveLength(1));
            const worker = mocks.workers[0]!;
            const { id, request: posted } = worker.messages[0]!;
            expect(posted).toMatchObject({ kind: 'renderScanCleanupRaster', instructions });
            expect(broker.getSnapshot().used.estimatedResidentBytes).toBe(787_108_864);
            worker.reply(id, '{"written":true,"report":{"status":"rendered"}}');
            await expect(result).resolves.toMatchObject({ written: true, report: { status: 'rendered' } });
            expect(broker.getSnapshot().used.estimatedResidentBytes).toBe(64 * 1024 * 1024);
        } finally {
            await fsPromises.rm(root, { recursive: true, force: true });
        }
    });

    it('cancels a running decrypt and qpdf together and refuses later stages in the same scope', async () => {
        const { runDesktopPageOpsWasm } = await import('@electron/native-tools/pdfPageOpsWorkerClient');
        const { runDesktopQpdfWasm } = await import('@electron/native-tools/qpdfWasmWorkerClient');
        const scope = openCommandCancellationScope();
        const wasmPath = '/fake/evb-pdf-page-ops.wasm';
        const bytes = Uint8Array.of(0xc3, 0xa9, 0, 10, 13);
        const request = { kind: 'decrypt', inputPath: '/fake/a.pdf', outputPath: '/fake/decrypted.pdf', passwordBytes: bytes } as const;
        const options = { cancelGroup: scope.name };
        try {
            const earlier = runDesktopQpdfWasm({ command: 'check', inputPath: request.inputPath }, options);
            await vi.waitFor(() => expect(mocks.workers[0]?.messages).toHaveLength(1));
            mocks.workers[0]!.reply(mocks.workers[0]!.messages[0]!.id, 'first stage');
            await expect(earlier).resolves.toMatchObject({ stdout: 'first stage' });

            const firstExit = Promise.withResolvers<number>();
            mocks.workers[0]!.terminateImpl = () => firstExit.promise;
            const qpdf = runDesktopQpdfWasm({ command: 'page-count', inputPath: request.inputPath }, options);
            const pageOps = runDesktopPageOpsWasm(wasmPath, request, options);
            const settled = Promise.allSettled([qpdf, pageOps]);
            await vi.waitFor(() => expect(mocks.workers[1]?.messages).toHaveLength(1));
            const posted = mocks.workers[1]!.messages[0]!;
            expect(posted.request).toEqual({
                kind: 'decrypt',
                inputPath: request.inputPath,
                outputPath: request.outputPath,
            });
            expect('passwordBytes' in (posted.request ?? {})).toBe(false);
            expect(posted.host.passwordFilePath).toBeTruthy();
            expect(posted.host.passwordByteLength).toBe(bytes.byteLength);
            const carrierBytes = await fsPromises.readFile(posted.host.passwordFilePath!);
            expect(new Uint8Array(carrierBytes)).toEqual(bytes);
            if (process.platform !== 'win32') {
                const carrierStat = await fsPromises.lstat(posted.host.passwordFilePath!);
                expect(carrierStat.mode & 0o777).toBe(0o600);
            }
            expect(bytes).toEqual(Uint8Array.of(0xc3, 0xa9, 0, 10, 13));
            mocks.workers[1]!.terminateImpl = () => Promise.reject(new Error('worker exit not confirmed'));

            const canceled = scope.cancelAndWait();
            expect(scope.canceled).toBe(true);
            await expect(runDesktopPageOpsWasm(wasmPath, request, options)).rejects.toMatchObject({ name: 'AbortError' });
            await expect(runDesktopQpdfWasm({ command: 'check', inputPath: request.inputPath }, options)).rejects.toMatchObject({
                name: 'AbortError',
            });
            expect(mocks.workers).toHaveLength(2);
            expect(mocks.workers.map((worker) => worker.terminateCalls)).toEqual([1, 1]);

            firstExit.resolve(0);
            await expect(canceled).resolves.toBe(false);
            expect((await settled).map((result) => result.status)).toEqual(['rejected', 'rejected']);
            // Clean up the quarantined test carrier after confirming it was not removed before exit proof.
            await fsPromises.rm(join(posted.host.passwordFilePath!, '..'), { recursive: true, force: true });
        } finally {
            scope.close();
            bytes.fill(0);
        }
    });

    it('removes the private password carrier if posting fails and preserves the caller-owned bytes', async () => {
        const { runDesktopPageOpsWasm } = await import('@electron/native-tools/pdfPageOpsWorkerClient');
        const passwordBytes = Uint8Array.of(0xce, 0xbb, 0, 13);
        let attemptedCarrierPath: string | undefined;
        let carrierBytesBeforeFailure: Uint8Array | undefined;
        workerHooks.beforePost = ({ request, host }) => {
            if (request?.kind === 'decrypt') {
                expect('passwordBytes' in request).toBe(false);
                attemptedCarrierPath = host.passwordFilePath;
                if (attemptedCarrierPath) {
                    carrierBytesBeforeFailure = new Uint8Array(
                        (globalThis as unknown as { process: NodeJS.Process }).process
                            .getBuiltinModule('node:fs')
                            .readFileSync(attemptedCarrierPath),
                    );
                }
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
            expect(attemptedCarrierPath).toBeTruthy();
            expect(carrierBytesBeforeFailure).toEqual(Uint8Array.of(0xce, 0xbb, 0, 13));
            await expect(fsPromises.stat(attemptedCarrierPath!)).rejects.toMatchObject({ code: 'ENOENT' });
            expect(passwordBytes).toEqual(Uint8Array.of(0xce, 0xbb, 0, 13));
            expect(mocks.workers[0]?.terminateCalls).toBe(1);
        } finally {
            workerHooks.beforePost = undefined;
            passwordBytes.fill(0);
        }
    });

    it('rolls back an interrupted in-place append after worker exit is proven', async () => {
        const { runDesktopPageOpsWasm } = await import('@electron/native-tools/pdfPageOpsWorkerClient');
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
                { signal: controller.signal },
            );
            const rejected = expect(task).rejects.toMatchObject({ name: 'AbortError' });
            await vi.waitFor(() => expect(mocks.workers[0]?.messages).toHaveLength(1));
            await fsPromises.appendFile(inputPath, ' interrupted revision');
            controller.abort();
            expect(await fsPromises.readFile(inputPath, 'utf8')).toBe('original PDF interrupted revision');
            exit.resolve(0);
            await rejected;
            expect(await fsPromises.readFile(inputPath, 'utf8')).toBe('original PDF');
        } finally {
            exit.resolve(0);
            await fsPromises.rm(root, { recursive: true, force: true });
        }
    });

    it('times out after the write but before rename, then completes a fresh request', async () => {
        const { runDesktopPageOpsWasm } = await import('@electron/native-tools/pdfPageOpsWorkerClient');
        const root = await fsPromises.mkdtemp(join(tmpdir(), 'page-ops-publish-deadline-'));
        const wasmPath = '/fake/evb-pdf-page-ops.wasm';
        const outputPath = join(root, 'out.ppm');
        const request = {
            kind: 'renderScanCleanupRaster',
            inputPath: join(root, 'input.pdf'),
            outputPath,
            instructions: { pageNumber: 1, maxPixels: 1_000_000, dpi: 72, renderBox: 'cropBox' },
        } as const;
        await fsPromises.writeFile(outputPath, 'existing output');
        vi.useFakeTimers();
        try {
            const pending = runDesktopPageOpsWasm(wasmPath, request, { timeoutMs: 100, commandLabel: 'publish' });
            const settled = pending.catch((error: unknown) => error);
            await vi.advanceTimersByTimeAsync(0);
            const worker = mocks.workers[0]!;
            const { id, host } = worker.messages[0]!;
            await fsPromises.writeFile(host.stagedOutputPath!, 'must not publish');
            workerHooks.beforeLstat = (path) => {
                if (path === outputPath) {
                    vi.setSystemTime(Date.now() + 101);
                }
            };
            worker.reply(id, '{"written":true,"report":{"status":"rendered"}}');
            expect(await settled).toMatchObject({ message: 'publish timed out after 100ms' });
            expect(await fsPromises.readFile(outputPath, 'utf8')).toBe('existing output');
            await expect(fsPromises.stat(host.stagedOutputPath!)).rejects.toMatchObject({ code: 'ENOENT' });

            workerHooks.beforeLstat = undefined;
            const fresh = runDesktopPageOpsWasm(wasmPath, request);
            await vi.advanceTimersByTimeAsync(0);
            const next = worker.messages[1]!;
            await fsPromises.writeFile(next.host.stagedOutputPath!, 'fresh output');
            worker.reply(next.id, '{"written":true,"report":{"status":"rendered"}}');
            await expect(fresh).resolves.toEqual({ written: true, report: { status: 'rendered' } });
            expect(await fsPromises.readFile(outputPath, 'utf8')).toBe('fresh output');
        } finally {
            workerHooks.beforeLstat = undefined;
            vi.useRealTimers();
            await fsPromises.rm(root, { force: true, recursive: true });
        }
    });

    it('routes PageOps and QPDF to distinct families and prevents host loss from committing staged writes or reviving dead sessions', async () => {
        const { runDesktopPageOpsWasm } = await import('@electron/native-tools/pdfPageOpsWorkerClient');
        const { runDesktopQpdfWasm } = await import('@electron/native-tools/qpdfWasmWorkerClient');
        const root = await fsPromises.mkdtemp(join(tmpdir(), 'page-ops-qpdf-host-loss-'));
        const outputPath = join(root, 'out.ppm');
        const wasmPath = '/fake/evb-pdf-page-ops.wasm';
        await fsPromises.writeFile(outputPath, 'original output');
        try {
            const openSession = runDesktopPageOpsWasm(wasmPath, {
                kind: 'ocrTextVisibility',
                inputPath: join(root, 'a.pdf'),
                sessionId: 77,
                pages: [1],
            } as const);
            const qpdfWarm = runDesktopQpdfWasm({ command: 'page-count', inputPath: join(root, 'a.pdf') });
            await vi.waitFor(() => expect(mocks.workers).toHaveLength(2), { interval: 5 });
            const pageOpsWorker = mocks.workers[0]!;
            const qpdfWorker = mocks.workers[1]!;

            expect(pageOpsWorker.family).toBe('page-ops');
            expect(pageOpsWorker.start.kind).toBe('pdf-page-ops');
            expect(DESKTOP_ENGINE_HOST_SERVICE_NAMES[pageOpsWorker.family]).toBe('EVB PageOps engine');
            expect(qpdfWorker.family).toBe('qpdf');
            expect(qpdfWorker.start.kind).toBe('pdf-qpdf');
            expect(DESKTOP_ENGINE_HOST_SERVICE_NAMES[qpdfWorker.family]).toBe('EVB QPDF engine');

            pageOpsWorker.reply(pageOpsWorker.messages[0]!.id, '{}');
            qpdfWorker.reply(qpdfWorker.messages[0]!.id, '4\n');
            await expect(openSession).resolves.toEqual(EMPTY_VISIBILITY_REPORT);
            await expect(qpdfWarm).resolves.toMatchObject({ stdout: '4\n' });

            const stagedWrite = runDesktopPageOpsWasm(wasmPath, {
                kind: 'renderScanCleanupRaster',
                inputPath: join(root, 'a.pdf'),
                outputPath,
                instructions: { pageNumber: 1, dpi: 72, renderBox: 'cropBox', maxPixels: 1_000_000 },
            } as const);
            await vi.waitFor(() => expect(pageOpsWorker.messages).toHaveLength(2), { interval: 5 });
            const stagedPath = pageOpsWorker.messages[1]!.host.stagedOutputPath!;
            await fsPromises.writeFile(stagedPath, 'must not commit after host loss');

            const hostLoss = new DesktopEngineHostExitError({
                family: 'page-ops',
                generation: 1,
                pid: undefined,
                exitCode: 137,
                lanes: 1,
            });
            pageOpsWorker.failure = hostLoss;
            pageOpsWorker.emitter.emit('exit', 137);

            await expect(stagedWrite).rejects.toBe(hostLoss);
            expect(await fsPromises.readFile(outputPath, 'utf8')).toBe('original output');
            await expect(fsPromises.stat(stagedPath)).rejects.toMatchObject({ code: 'ENOENT' });

            // A follow-up request on the dead session must fail immediately without spawning a replacement lane.
            await expect(
                runDesktopPageOpsWasm(wasmPath, {
                    kind: 'ocrTextVisibility',
                    inputPath: join(root, 'a.pdf'),
                    sessionId: 77,
                    pages: [2],
                } as const),
            ).rejects.toBe(hostLoss);
            expect(mocks.workers).toHaveLength(2);

            // QPDF stays healthy on its isolated family while PageOps crashed.
            const qpdfFollowUp = runDesktopQpdfWasm({ command: 'page-count', inputPath: join(root, 'a.pdf') });
            await vi.waitFor(() => expect(qpdfWorker.messages).toHaveLength(2), { interval: 5 });
            qpdfWorker.reply(qpdfWorker.messages[1]!.id, '5\n');
            await expect(qpdfFollowUp).resolves.toMatchObject({ stdout: '5\n' });

            // Fresh stateless PageOps requests spawn a brand-new lane and recover.
            const freshStateless = runDesktopPageOpsWasm(wasmPath, {
                kind: 'pageGeometry',
                inputPath: join(root, 'a.pdf'),
                pageNumber: 1,
            } as const);
            await vi.waitFor(() => expect(mocks.workers).toHaveLength(3), { interval: 5 });
            expect(mocks.workers[2]!.family).toBe('page-ops');
            mocks.workers[2]!.reply(mocks.workers[2]!.messages[0]!.id, '{"ok":true}');
            await expect(freshStateless).resolves.toEqual({ ok: true });
        } finally {
            await fsPromises.rm(root, { force: true, recursive: true });
        }
    });
});

interface IEngineDriver {
    engine: 'page-ops' | 'qpdf';
    /** Starts a request that publishes `outputPath` from a staged sibling once its reply is accepted. */
    start: (outputPath: string, options?: IContractOptions) => Promise<unknown>;
    stagedPath: (message: IMockWorkerMessage) => string;
    /** Replies OK; `retire` makes the lane retire before the reply may publish. */
    reply: (worker: IMockWorkerRecord, message: IMockWorkerMessage, retire: boolean) => void;
}

interface IContractOptions {
    signal?: AbortSignal;
    cancelGroup?: string;
    onTerminationProof?: (proof: Promise<boolean>) => void;
}

const MiB = 1024 * 1024;

const pageOpsDriver: IEngineDriver = {
    engine: 'page-ops',
    start: async (outputPath, options = {}) => {
        const { runDesktopPageOpsWasm } = await import('@electron/native-tools/pdfPageOpsWorkerClient');
        const request = {
            kind: 'renderScanCleanupRaster',
            inputPath: join(outputPath, '..', 'in.pdf'),
            outputPath,
            instructions: { pageNumber: 1, dpi: 72, renderBox: 'cropBox', maxPixels: 1_000_000 },
        } as const;
        return runDesktopPageOpsWasm('/fake/evb-pdf-page-ops.wasm', request, options);
    },
    stagedPath: (message) => message.host.stagedOutputPath!,
    reply: (worker, message, retire) =>
        worker.emitter.emit('message', {
            id: message.id,
            ok: true,
            kind: 'renderScanCleanupRaster',
            scope: 'page-ops',
            generation: 1,
            peakLinearBytes: 5 * MiB,
            retainedLinearBytes: 5 * MiB,
            retirementLimitBytes: retire ? MiB : 256 * MiB,
            data: { written: true, report: { status: 'rendered' } },
        }),
};

const qpdfDriver: IEngineDriver = {
    engine: 'qpdf',
    start: async (outputPath, options = {}) => {
        const { runDesktopQpdfWasm } = await import('@electron/native-tools/qpdfWasmWorkerClient');
        return runDesktopQpdfWasm({ command: 'rewrite', inputPath: join(outputPath, '..', 'in.pdf'), outputPath }, options);
    },
    stagedPath: (message) => message.options!.stagedOutputPath!,
    // A qpdf reply without a memory sample retires its lane.
    reply: (worker, message, retire) =>
        worker.emitter.emit('message', {
            id: message.id,
            ok: true,
            ...(retire ? {} : { scope: 'qpdf', generation: 1, peakLinearBytes: 5 * MiB, retainedLinearBytes: 0 }),
            data: { stdout: '', stderr: '', exitCode: 0 },
        }),
};

describe.each([pageOpsDriver, qpdfDriver])('one exit lease for the $engine engine', (driver) => {
    let root: string;
    let output: string;

    beforeEach(async () => {
        mocks.workers.length = 0;
        mocks.configuredBroker = null;
        mocks.nextTerminateImpl = null;
        installFakeHostedLanes();
        wasmJobTelemetryRing.clear();
        root = await fsPromises.mkdtemp(join(tmpdir(), 'desktop-wasm-lease-'));
        output = join(root, 'out.pdf');
        await fsPromises.writeFile(output, 'original output');
    });

    afterEach(async () => {
        const { shutdownPdfPageOpsWorkers } = await import('@electron/native-tools/pdfPageOpsWorkerClient');
        const { shutdownQpdfWasmWorkers } = await import('@electron/native-tools/qpdfWasmWorkerClient');
        await Promise.all([shutdownPdfPageOpsWorkers(), shutdownQpdfWasmWorkers()]);
        setDesktopWasmOpenLaneForTests(null);
        await fsPromises.rm(root, { recursive: true, force: true });
    });

    async function startBroker() {
        const { JobBroker } = await import('@electron/resources/jobBroker');
        const broker = new JobBroker({ cpuTokens: 3, estimatedResidentBytes: 1024 * MiB, nativeProcesses: 0, ioWeight: 3 });
        mocks.configuredBroker = broker;
        return broker;
    }

    async function replyOk(worker: IMockWorkerRecord, message: IMockWorkerMessage) {
        await fsPromises.writeFile(driver.stagedPath(message), 'staged bytes');
        driver.reply(worker, message, false);
    }

    async function dispatched(index = 0) {
        await vi.waitFor(() => expect(mocks.workers[index]?.messages).toHaveLength(1));
        const worker = mocks.workers[index]!;
        const message = worker.messages[0]!;
        await fsPromises.writeFile(driver.stagedPath(message), 'staged bytes');
        return { worker, message, staged: driver.stagedPath(message) };
    }

    it('cancels during admission without a worker and proves no child ran', async () => {
        const broker = await startBroker();
        const blocker = await broker.acquire({
            ownerId: 'blocker',
            kind: 'native-command',
            priority: 'user',
            admissionClass: 'leaf',
            memoryAdmissionTimeoutMs: null,
            resources: { cpuTokens: 3, estimatedResidentBytes: MiB, nativeProcesses: 0, ioWeight: 3 },
        });
        const scope = openCommandCancellationScope();
        const proof = vi.fn<(proof: Promise<boolean>) => void>();
        try {
            const pending = driver.start(output, { cancelGroup: scope.name, onTerminationProof: proof });
            const rejected = expect(pending).rejects.toMatchObject({ name: 'AbortError' });
            await vi.waitFor(() => expect(broker.getSnapshot()).toMatchObject({ active: 1, queued: 1 }));
            await expect(scope.cancelAndWait()).resolves.toBe(true);
            await rejected;
            expect(proof).toHaveBeenCalledOnce();
            await expect(proof.mock.calls[0]![0]).resolves.toBe(true);
            expect(mocks.workers).toHaveLength(0);
            expect(broker.getSnapshot()).toMatchObject({ active: 1, queued: 0 });
        } finally {
            blocker.release();
            scope.close();
        }
    });

    it('cancels a running request only after its worker exit is proven, then rolls back and releases the charge', async () => {
        const broker = await startBroker();
        const exit = Promise.withResolvers<number>();
        mocks.nextTerminateImpl = () => exit.promise;
        const controller = new AbortController();
        const pending = driver.start(output, { signal: controller.signal });
        const rejected = expect(pending).rejects.toMatchObject({ name: 'AbortError' });
        const { worker, staged } = await dispatched();

        controller.abort(new DOMException('canceled', 'AbortError'));
        await Promise.resolve();
        expect(worker.terminateCalls).toBe(1);
        expect(broker.getSnapshot().active).toBe(1);
        expect(await fsPromises.readFile(staged, 'utf8')).toBe('staged bytes');

        exit.resolve(0);
        await rejected;
        await expect(fsPromises.stat(staged)).rejects.toMatchObject({ code: 'ENOENT' });
        expect(await fsPromises.readFile(output, 'utf8')).toBe('original output');
        await vi.waitFor(() => expect(broker.getSnapshot()).toMatchObject({ active: 0, parked: { standaloneBytes: 0 } }));
        expect(wasmJobTelemetryRing.snapshot()).toMatchObject([
            { engine: driver.engine, outcome: 'canceled', phases: { releaseMs: expect.any(Number), executeMs: null } },
        ]);
    });

    it('quarantines a lane whose exit proof is lost: the stage, the broker charge and the pool slot stay held until it exits', async () => {
        const { getUnprovenNativeTerminationDetail } = await import('@electron/utils/nativeTerminationProof');
        const broker = await startBroker();
        mocks.nextTerminateImpl = () => Promise.reject(new Error('terminate hung'));
        const controller = new AbortController();
        const proof = vi.fn<(proof: Promise<boolean>) => void>();
        const pending = driver.start(output, { signal: controller.signal, onTerminationProof: proof });
        const { worker: lost, staged } = await dispatched();

        controller.abort(new DOMException('canceled', 'AbortError'));
        const error = await pending.catch((reason: unknown) => reason);
        expect(error).toMatchObject({ name: 'AbortError' });
        expect(getUnprovenNativeTerminationDetail(error)).toMatch(/termination could not be confirmed/u);
        await expect(proof.mock.calls[0]![0]).resolves.toBe(false);
        expect(await fsPromises.readFile(staged, 'utf8')).toBe('staged bytes');
        expect(broker.getSnapshot().active).toBe(1);
        expect(wasmJobTelemetryRing.snapshot()).toMatchObject([
            { engine: driver.engine, outcome: 'canceled', phases: { releaseMs: null } },
        ]);

        // One of the two pool slots stays charged to the lost lane.
        const first = driver.start(join(root, 'first.pdf'));
        const second = driver.start(join(root, 'second.pdf'));
        const next = await dispatched(1);
        driver.reply(next.worker, next.message, false);
        await expect(first).resolves.toBeDefined();
        // The second request waited for the one free slot instead of starting a third worker.
        await vi.waitFor(() => expect(next.worker.messages).toHaveLength(2));
        expect(mocks.workers).toHaveLength(2);
        await replyOk(next.worker, next.worker.messages[1]!);
        await expect(second).resolves.toBeDefined();
        expect(lost.messages).toHaveLength(1);

        // Its late exit frees the slot for a second concurrent lane.
        lost.emitter.emit('exit', 1);
        const busy = driver.start(join(root, 'busy.pdf'));
        const parallel = driver.start(join(root, 'parallel.pdf'));
        await vi.waitFor(() => expect(mocks.workers[2]?.messages).toHaveLength(1));
        await replyOk(next.worker, next.worker.messages[2]!);
        await replyOk(mocks.workers[2]!, mocks.workers[2]!.messages[0]!);
        await expect(Promise.all([busy, parallel])).resolves.toHaveLength(2);
    });

    it('cancels during commit: a retiring lane publishes nothing and removes its stage once exit is proven', async () => {
        await startBroker();
        const exit = Promise.withResolvers<number>();
        mocks.nextTerminateImpl = () => exit.promise;
        const controller = new AbortController();
        const pending = driver.start(output, { signal: controller.signal });
        const rejected = expect(pending).rejects.toThrow('canceled during commit');
        const { worker, message, staged } = await dispatched();

        driver.reply(worker, message, true);
        await Promise.resolve();
        expect(worker.terminateCalls).toBe(1);
        controller.abort(new DOMException('canceled during commit', 'AbortError'));
        exit.resolve(0);
        await rejected;
        expect(await fsPromises.readFile(output, 'utf8')).toBe('original output');
        await expect(fsPromises.stat(staged)).rejects.toMatchObject({ code: 'ENOENT' });
    });

    it('publishes a retiring reply only after exit is proven and never reuses the retired worker', async () => {
        const broker = await startBroker();
        const exit = Promise.withResolvers<number>();
        mocks.nextTerminateImpl = () => exit.promise;
        const pending = driver.start(output);
        const { worker, message } = await dispatched();

        driver.reply(worker, message, true);
        await vi.waitFor(() => expect(worker.terminateCalls).toBe(1));
        expect(await fsPromises.readFile(output, 'utf8')).toBe('original output');
        exit.resolve(0);
        await expect(pending).resolves.toBeDefined();
        expect(await fsPromises.readFile(output, 'utf8')).toBe('staged bytes');

        const next = driver.start(join(root, 'next.pdf'));
        const fresh = await dispatched(1);
        driver.reply(fresh.worker, fresh.message, false);
        await expect(next).resolves.toBeDefined();
        expect(worker.messages).toHaveLength(1);
        await vi.waitFor(() => expect(broker.getSnapshot().active).toBe(1));
    });
});

describe('Optimize append extents through the PageOps and qpdf clients', () => {
    let root: string;

    beforeEach(async () => {
        mocks.workers.length = 0;
        mocks.configuredBroker = null;
        mocks.nextTerminateImpl = null;
        installFakeHostedLanes();
        root = await fsPromises.mkdtemp(join(tmpdir(), 'page-ops-append-client-'));
    });

    afterEach(async () => {
        const { shutdownPdfPageOpsWorkers } = await import('@electron/native-tools/pdfPageOpsWorkerClient');
        const { shutdownQpdfWasmWorkers } = await import('@electron/native-tools/qpdfWasmWorkerClient');
        await Promise.all([shutdownPdfPageOpsWorkers(), shutdownQpdfWasmWorkers()]);
        setDesktopWasmOpenLaneForTests(null);
        mocks.nextTerminateImpl = null;
        await fsPromises.rm(root, { recursive: true, force: true });
    });

    async function startPass(onSealed: (segment: unknown) => void, signal?: AbortSignal) {
        const { readExtentWitness } = await import('@node-runtime/pdfAppendExtents');
        const { runDesktopPageOpsWasm } = await import('@electron/native-tools/pdfPageOpsWorkerClient');
        const inputPath = join(root, 'input.pdf');
        await fsPromises.writeFile(inputPath, '%PDF-1.7 base');
        const input = { segments: [{ path: inputPath, witness: readExtentWitness(inputPath) }] };
        const task = runDesktopPageOpsWasm(
            '/fake/evb-pdf-page-ops.wasm',
            { kind: 'recompressImages', inputPath, outputPath: join(root, 'recompressed.pdf'), instructions: { maxByteRatio: 0.9 } },
            { appendExtents: { input, allowTail: true, onSealed }, ...(signal ? { signal } : {}) },
        );
        await vi.waitFor(() => expect(mocks.workers[0]?.messages).toHaveLength(1));
        const worker = mocks.workers[0]!;
        const message = worker.messages[0]!;
        const tailPath = message.host.stagedOutputPath!;
        await fsPromises.writeFile(tailPath, 'appended revision', { mode: 0o600 });
        const reply = (appendExtent: unknown) =>
            worker.emitter.emit('message', {
                id: message.id,
                ok: true,
                kind: 'recompressImages',
                scope: 'page-ops',
                generation: 1,
                peakLinearBytes: 5 * 1024 * 1024,
                retainedLinearBytes: 5 * 1024 * 1024,
                retirementLimitBytes: 256 * 1024 * 1024,
                data: { written: true, report: { pages: [1], images: [] } },
                appendExtent,
            });
        return { task, message, tailPath, input, reply, witness: () => readExtentWitness(tailPath) };
    }

    it('posts the pilot without its callback and hands over a tail bound to the staged path before resolving', async () => {
        const onSealed = vi.fn();
        const pass = await startPass(onSealed);
        expect(pass.message.host.appendExtents).toEqual({ input: pass.input, allowTail: true });
        const witness = pass.witness();
        pass.reply({ path: pass.tailPath, witness });
        await expect(pass.task).resolves.toMatchObject({ written: true });
        expect(onSealed).toHaveBeenCalledExactlyOnceWith({ path: pass.tailPath, witness });
        expect(await fsPromises.readFile(pass.tailPath, 'utf8')).toBe('appended revision');
    });

    it.each([
        ['another path', (tailPath: string, witness: object) => ({ path: `${tailPath}.other`, witness })],
        ['a stale witness', (tailPath: string, witness: object) => ({ path: tailPath, witness: { ...witness, size: '1' } })],
    ])('rejects a tail reported at %s and removes the staged file', async (_case, forge) => {
        const onSealed = vi.fn();
        const pass = await startPass(onSealed);
        pass.reply(forge(pass.tailPath, pass.witness()));
        await expect(pass.task).rejects.toMatchObject({ code: 'io' });
        expect(onSealed).not.toHaveBeenCalled();
        await expect(fsPromises.stat(pass.tailPath)).rejects.toMatchObject({ code: 'ENOENT' });
    });

    it('discards a tail whose reply arrives after cancellation', async () => {
        const controller = new AbortController();
        const onSealed = vi.fn();
        const pass = await startPass(onSealed, controller.signal);
        pass.reply({ path: pass.tailPath, witness: pass.witness() });
        controller.abort(new DOMException('canceled after the reply', 'AbortError'));
        await expect(pass.task).rejects.toMatchObject({ name: 'AbortError' });
        expect(onSealed).not.toHaveBeenCalled();
        await expect(fsPromises.stat(pass.tailPath)).rejects.toMatchObject({ code: 'ENOENT' });
    });

    it('reposts a settled unsupported pass once and ignores replies from the abandoned attempt', async () => {
        const onSealed = vi.fn();
        const pass = await startPass(onSealed);
        const worker = mocks.workers[0]!;
        await fsPromises.unlink(pass.tailPath);
        worker.emitter.emit('message', {
            id: pass.message.id,
            kind: 'recompressImages',
            ok: false,
            appendReplayReady: true,
            scope: 'page-ops',
            generation: 1,
            peakLinearBytes: 5 * 1024 * 1024,
            retainedLinearBytes: 5 * 1024 * 1024,
            retirementLimitBytes: 256 * 1024 * 1024,
        });
        expect(worker.messages).toHaveLength(2);
        const replay = worker.messages[1]!;
        expect(replay.id).not.toBe(pass.message.id);
        expect(replay.request).toEqual(pass.message.request);
        expect(replay.host).toEqual({ ...pass.message.host, appendExtents: { input: pass.input, allowTail: false } });
        pass.reply({ path: pass.tailPath });
        worker.reply(replay.id, '{"written":false}');
        await expect(pass.task).resolves.toEqual({ written: false });
        expect(onSealed).not.toHaveBeenCalled();
    });

    it('refuses the pilot for requests that are not append passes', async () => {
        const { runDesktopPageOpsWasm } = await import('@electron/native-tools/pdfPageOpsWorkerClient');
        await expect(
            runDesktopPageOpsWasm(
                '/fake/evb-pdf-page-ops.wasm',
                { kind: 'deletePages', inputPath: join(root, 'in.pdf'), outputPath: join(root, 'out.pdf'), pages: [1] },
                { appendExtents: { input: { segments: [] }, allowTail: true, onSealed: () => undefined } },
            ),
        ).rejects.toMatchObject({ code: 'invalid-request' });
        expect(mocks.workers).toHaveLength(0);
    });

    it('blocks publication on host loss during async commit and frees dead busy lane slots for queued waiters (D1)', async () => {
        const { runDesktopPageOpsWasm } = await import('@electron/native-tools/pdfPageOpsWorkerClient');
        const inputPath = join(root, 'd1-in.pdf');
        const outputPath = join(root, 'd1-out.pdf');
        await fsPromises.writeFile(inputPath, 'source pdf');
        await fsPromises.writeFile(outputPath, 'original destination');

        const task1 = runDesktopPageOpsWasm('/fake/evb-pdf-page-ops.wasm', {
            kind: 'renderScanCleanupRaster',
            inputPath,
            outputPath,
            instructions: { pageNumber: 1, maxPixels: 1_000_000, dpi: 72, renderBox: 'cropBox' },
        });
        await vi.waitFor(() => expect(mocks.workers[0]?.messages).toHaveLength(1));
        const worker0 = mocks.workers[0]!;
        const msg0 = worker0.messages[0]!;
        const stagedPath = msg0.host.stagedOutputPath!;
        await fsPromises.writeFile(stagedPath, 'staged pdf bytes');

        // Fill the second pool slot and enqueue a third waiter to verify slot recovery.
        const task2 = runDesktopPageOpsWasm('/fake/evb-pdf-page-ops.wasm', {
            kind: 'pageGeometry',
            inputPath,
            pageNumber: 1,
        });
        await vi.waitFor(() => expect(mocks.workers[1]?.messages).toHaveLength(1));
        const task3 = runDesktopPageOpsWasm('/fake/evb-pdf-page-ops.wasm', {
            kind: 'pageGeometry',
            inputPath,
            pageNumber: 1,
        });
        await Promise.resolve();
        expect(mocks.workers).toHaveLength(2);

        const hostCrash = new DesktopEngineHostExitError({
            family: 'page-ops',
            generation: 1,
            pid: 55_555,
            exitCode: 137,
            lanes: 1,
        });
        // Trigger utility-host death right as commit's lstat runs (before renameSync).
        workerHooks.beforeLstat = () => {
            workerHooks.beforeLstat = undefined;
            worker0.failure = hostCrash;
            worker0.emitter.emit('error', hostCrash);
            worker0.emitter.emit('exit', 137);
        };

        worker0.reply(msg0.id, JSON.stringify({ written: true }));
        await expect(task1).rejects.toBe(hostCrash);
        expect(await fsPromises.readFile(outputPath, 'utf8')).toBe('original destination');
        await expect(fsPromises.stat(stagedPath)).rejects.toMatchObject({ code: 'ENOENT' });

        // Dead busy lane0 must have vacated its slot so queued task3 spawns a fresh lane immediately.
        await vi.waitFor(() => expect(mocks.workers).toHaveLength(3));
        const worker2 = mocks.workers[2]!;
        await vi.waitFor(() => expect(worker2.messages).toHaveLength(1));
        worker2.reply(worker2.messages[0]!.id, JSON.stringify({ pageNumber: 1 }));
        await expect(task3).resolves.toEqual({ pageNumber: 1 });

        const worker1 = mocks.workers[1]!;
        worker1.reply(worker1.messages[0]!.id, JSON.stringify({ pageNumber: 1 }));
        await expect(task2).resolves.toEqual({ pageNumber: 1 });
    });

    it('truncates permitted QPDF stdout capture on a valid UTF-8 boundary so staged stream reading never rejects (D7)', async () => {
        const { executeDesktopQpdfCommand } = await vi.importActual<typeof TQpdfRunnerModule>('@node-runtime/qpdfWasmRunner');
        const maxStdoutBytes = 131_072;
        const prefix = Buffer.alloc(maxStdoutBytes - 1, 0x61); // 'a' * 131071
        const multiByte = Buffer.from('\u2603', 'utf8'); // 3-byte UTF-8 sequence split at byte 131072
        const rawBytes = Buffer.concat([prefix, multiByte]);
        const fakeModule = {} as WebAssembly.Module;
        const fakeFactory = async (opts: { stdout: (b: number | null) => void }) => ({
            FS: {} as never,
            callMain: () => {
                for (const byte of rawBytes) {
                    opts.stdout(byte);
                }
                return 0;
            },
        });
        const result = await executeDesktopQpdfCommand(
            fakeModule,
            fakeFactory as never,
            { command: 'inspect', inspect: { kind: 'version' } },
            { maxStdoutBytes },
        );
        expect(Buffer.byteLength(result.stdout, 'utf8')).toBeLessThanOrEqual(maxStdoutBytes);
        expect(result.stdout).toBe('a'.repeat(maxStdoutBytes - 1));
    });

    it('spills large PageOps requests (>64 KiB / 10k rotations / 120k+ reorder) to private 0o600 scratch and cleans up on settlement (D4)', async () => {
        const { runDesktopPageOpsWasm } = await import('@electron/native-tools/pdfPageOpsWorkerClient');
        const wasmPath = '/fake/evb-pdf-page-ops.wasm';

        // Small request stays inline with zero spill file.
        const smallPending = runDesktopPageOpsWasm(wasmPath, {
            kind: 'pageGeometry',
            inputPath: '/tmp/small.pdf',
            pageNumber: 1,
        });
        await vi.waitFor(() => expect(mocks.workers[0]?.messages).toHaveLength(1));
        const smallMsg = mocks.workers[0]!.messages[0]!;
        expect(smallMsg.request).toEqual({ kind: 'pageGeometry', inputPath: '/tmp/small.pdf', pageNumber: 1 });
        expect(smallMsg.requestJsonPath).toBeUndefined();
        expect(isBoundedDesktopEnginePlainData(smallMsg)).toBe(true);
        mocks.workers[0]!.reply(smallMsg.id, JSON.stringify({ pageNumber: 1 }));
        await expect(smallPending).resolves.toEqual({ pageNumber: 1 });

        // 10,000 page rotations (~30k plain-data nodes) spills to private 0o600 JSON carrier.
        const rotations = Array.from({ length: 10_000 }, (_, index) => ({ pageIndex: index as never, angle: 90 as const }));
        const rotatePending = runDesktopPageOpsWasm(wasmPath, {
            kind: 'saveMutations',
            inputPath: '/tmp/rotate.pdf',
            outputPath: '/tmp/rotate.pdf',
            mutations: { pageRotations: rotations },
            modifiedAt: 'D:20261208000000Z',
            mode: 'in-place',
        });
        await vi.waitFor(() => expect(mocks.workers[0]?.messages).toHaveLength(2));
        const rotateMsg = mocks.workers[0]!.messages[1]!;
        expect(rotateMsg.request).toBeUndefined();
        expect(rotateMsg.kind).toBe('saveMutations');
        expect(typeof rotateMsg.requestJsonPath).toBe('string');
        expect(isBoundedDesktopEnginePlainData(rotateMsg)).toBe(true);
        const rotateCarrierStat = await fsPromises.lstat(rotateMsg.requestJsonPath!);
        expect(rotateCarrierStat.isFile()).toBe(true);
        if (process.platform !== 'win32') {
            expect(rotateCarrierStat.mode & 0o077).toBe(0);
        }
        const rotateCarrierJson = JSON.parse(await fsPromises.readFile(rotateMsg.requestJsonPath!, 'utf8')) as {
            kind: string;
            mutations: { pageRotations: Array<{ pageIndex: number; angle: number }> };
        };
        expect(rotateCarrierJson.kind).toBe('saveMutations');
        expect(rotateCarrierJson.mutations.pageRotations).toHaveLength(10_000);
        mocks.workers[0]!.reply(rotateMsg.id, JSON.stringify({ report: {} }));
        await expect(rotatePending).resolves.toEqual({ report: {} });
        await expect(fsPromises.stat(rotateMsg.requestJsonPath!)).rejects.toMatchObject({ code: 'ENOENT' });

        // 120,001-element reorderPages array exceeds the 120,000 numeric-array cap and spills cleanly.
        const hugeOrder = Array.from({ length: 120_001 }, (_, index) => index + 1);
        const reorderPending = runDesktopPageOpsWasm(wasmPath, {
            kind: 'reorderPages',
            inputPath: '/tmp/reorder-in.pdf',
            outputPath: '/tmp/reorder-out.pdf',
            pages: hugeOrder,
        });
        await vi.waitFor(() => expect(mocks.workers[0]?.messages).toHaveLength(3));
        const reorderMsg = mocks.workers[0]!.messages[2]!;
        expect(reorderMsg.request).toBeUndefined();
        expect(reorderMsg.kind).toBe('reorderPages');
        expect(typeof reorderMsg.requestJsonPath).toBe('string');
        expect(isBoundedDesktopEnginePlainData(reorderMsg)).toBe(true);
        const reorderCarrierJson = JSON.parse(await fsPromises.readFile(reorderMsg.requestJsonPath!, 'utf8')) as {
            kind: string;
            pages: number[];
        };
        expect(reorderCarrierJson.kind).toBe('reorderPages');
        expect(reorderCarrierJson.pages).toHaveLength(120_001);
        mocks.workers[0]!.reply(reorderMsg.id, JSON.stringify({ written: true }));
        await expect(reorderPending).resolves.toEqual({ written: true });
        await expect(fsPromises.stat(reorderMsg.requestJsonPath!)).rejects.toMatchObject({ code: 'ENOENT' });
    });

    it('keeps a live PageOps session lane alive past the constrained idle TTL and retires it after the session closes', async () => {
        const { setConfiguredHostTotalRamBytes } = await import('@electron/resources/hostMemoryPressureMonitor');
        const { runDesktopPageOpsWasm } = await import('@electron/native-tools/pdfPageOpsWorkerClient');
        const wasmPath = '/fake/evb-pdf-page-ops.wasm';
        setConfiguredHostTotalRamBytes(2 * 1024 ** 3);
        vi.useFakeTimers();
        try {
            const batch1 = runDesktopPageOpsWasm(wasmPath, {
                kind: 'ocrTextVisibility',
                inputPath: '/tmp/session-doc.pdf',
                sessionId: 501,
                pages: [1],
            } as const);
            await vi.advanceTimersByTimeAsync(0);
            const worker = mocks.workers[0]!;
            worker.reply(worker.messages[0]!.id, JSON.stringify(EMPTY_VISIBILITY_REPORT));
            await expect(batch1).resolves.toEqual(EMPTY_VISIBILITY_REPORT);

            // Wait well past the 10s constrained idle TTL while the session stays open between batches.
            await vi.advanceTimersByTimeAsync(25_000);
            expect(worker.terminateCalls).toBe(0);

            // Closing the session makes the lane eligible for idle eviction after the 10s TTL.
            const closeReq = runDesktopPageOpsWasm(wasmPath, {
                kind: 'closeOcrTextVisibilitySession',
                sessionId: 501,
            } as const);
            await vi.advanceTimersByTimeAsync(0);
            worker.reply(worker.messages[1]!.id, JSON.stringify({ closed: true }));
            await expect(closeReq).resolves.toEqual({ closed: true });

            await vi.advanceTimersByTimeAsync(9_999);
            expect(worker.terminateCalls).toBe(0);
            await vi.advanceTimersByTimeAsync(1);
            expect(worker.terminateCalls).toBe(1);
        } finally {
            vi.useRealTimers();
            setConfiguredHostTotalRamBytes(0);
        }
    });
});
