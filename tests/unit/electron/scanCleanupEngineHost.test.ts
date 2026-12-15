import { EventEmitter } from 'node:events';
import { existsSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { link, mkdir, mkdtemp, readdir, readFile, rm, stat, symlink, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import type { Worker } from 'node:worker_threads';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import {
    getScanCleanupScratchOwnerPid,
    SCAN_CLEANUP_IPC_PREFIX,
    sweepStaleScanCleanupScratchDirs,
} from '@evb/scan-cleanup/core/scratchCleanup';
import { readPnmSize } from '@ocr-core/ppmRaster';
import { decodeNativeScanCleanupOutputMetadataJson } from '@contracts/scan-cleanup/nativeArtifactCodecs';
import { createOcrScanCleanupOptions, readOcrScanCleanupGeometry } from '@contracts/scan-cleanup/ocrPreprocessing';
import { WORKER_BUNDLES_BY_ID } from '@electron-worker-bundles/electronWorkerBundles.js';
import {
    assertScanCleanupEngineLinearMemoryWithinBound,
    decideScanCleanupEngineWorkerRecycling,
    predictScanCleanupEngineLinearMemoryBytes,
    SCAN_CLEANUP_ENGINE_HIGH_WATER_LINEAR_MEMORY_BYTES,
    SCAN_CLEANUP_ENGINE_WARM_OUTLIER_LINEAR_MEMORY_BYTES,
} from '@electron/features/scan-cleanup/engine/scanCleanupEngineBudget';
import {
    getScanCleanupEngineStatsForTests,
    probeScanCleanupRasterPixelCount,
    releaseScanCleanupEngineLeaseWorkers,
    resetScanCleanupEngineStatsForTests,
    resolveScanCleanupWarmPoolIdleTtlMs,
    runScanCleanupEngineCall,
    setScanCleanupEngineLaneOpenerForTests,
    setScanCleanupEngineSystemMemoryInfoReaderForTests,
    shutdownScanCleanupEngineClient,
    withScanCleanupEngineSession,
} from '@electron/features/scan-cleanup/engine/scanCleanupEngineClient';
import { getAppTempDir } from '@electron/utils/appTempDir';
import {
    createScanCleanupEngineHostAdapter,
    type IScanCleanupEngineHostAdapterWorkerFactories,
} from '@electron/features/scan-cleanup/engine/scanCleanupEngineHostAdapter';
import {
    clearScanCleanupEngineIdentityCacheForTests,
    getScanCleanupEngineIdentity,
    setScanCleanupEngineWasmPathOverrideForTests,
} from '@electron/features/scan-cleanup/engine/scanCleanupEngineModule';
import {
    createScanCleanupEnginePartialPath,
    isScanCleanupEngineError,
    SCAN_CLEANUP_ENGINE_IPC_INLINE_JSON_MAX_CHARS,
    type IScanCleanupEngineProgress,
    type IScanCleanupEngineWorkerCallMessage,
    type IScanCleanupEngineWorkerData,
    type TScanCleanupEngineWorkerReply,
} from '@electron/features/scan-cleanup/engine/scanCleanupEngineProtocol';
import { prepareOcrPageRasterFile } from '@electron/features/ocr/pipeline/tryPreprocessOcrImage';
import { JobBroker } from '@electron/resources/jobBroker';
import { isAbortError } from '@electron/utils/abort';
import {
    createDesktopEngineHostController,
    type IDesktopEngineHostController,
    type IDesktopEngineUtilityProcess,
} from '@electron/utils/desktopEngineHostClient';
import {
    decodeDesktopEngineHostEvent,
    decodeDesktopEngineHostRequest,
    DesktopEngineHostDisplacedError,
    DesktopEngineHostExitError,
    serializeDesktopEngineError,
    type IDesktopEngineGroupAdapter,
    type IDesktopEngineGroupLaneInstance,
    type TDesktopEngineHostEvent,
} from '@electron/utils/desktopEngineHostProtocol';
import { getUnprovenNativeTerminationDetail } from '@electron/utils/nativeTerminationProof';

const MIB = 1024 * 1024;
const GIB = 1024 * MIB;

class FakeEngineWorker extends EventEmitter {
    public readonly postedMessages: unknown[] = [];
    public terminateCalls = 0;
    private readonly onPost: (message: unknown, worker: FakeEngineWorker) => void;
    private readonly onTerminate: (worker: FakeEngineWorker) => Promise<number>;

    constructor(
        onPost: (message: unknown, worker: FakeEngineWorker) => void,
        onTerminate: (worker: FakeEngineWorker) => Promise<number> = async (self) => {
            self.emit('exit', 1);
            return 1;
        },
    ) {
        super();
        this.onPost = onPost;
        this.onTerminate = onTerminate;
    }

    postMessage(message: unknown) {
        this.postedMessages.push(message);
        this.onPost(message, this);
    }

    terminate() {
        this.terminateCalls += 1;
        return this.onTerminate(this);
    }
}

class InProcessScanCleanupUtilityChild extends EventEmitter implements IDesktopEngineUtilityProcess {
    readonly pid = 41_000;
    private readonly lanes = new Map<number, { controller: IDesktopEngineGroupLaneInstance; exited: boolean }>();
    private exited = false;
    private readonly adapter: IDesktopEngineGroupAdapter;
    private readonly bundleDir: string;

    constructor(adapter: IDesktopEngineGroupAdapter, bundleDir: string) {
        super();
        this.adapter = adapter;
        this.bundleDir = bundleDir;
    }

    private emitEvent(event: TDesktopEngineHostEvent): void {
        if (this.exited) {
            return;
        }
        const decoded = decodeDesktopEngineHostEvent(event);
        if (!decoded) {
            throw new Error(`Invalid host event emitted by scan-cleanup adapter: ${JSON.stringify(event)}`);
        }
        this.emit('message', decoded);
    }

    postMessage(rawRequest: unknown): void {
        if (this.exited) {
            return;
        }
        const request = decodeDesktopEngineHostRequest(rawRequest);
        if (!request) {
            throw new Error('Invalid host request sent to scan-cleanup adapter');
        }
        switch (request.type) {
            case 'start': {
                const laneId = request.lane;
                const entry = {
                    controller: null as unknown as IDesktopEngineGroupLaneInstance,
                    exited: false,
                };
                try {
                    const instance = this.adapter.startLane({
                        family: 'scan-cleanup',
                        lane: laneId,
                        start: request.start,
                        hostDir: this.bundleDir,
                        resolveWorkerPath: (bundleId) => join(this.bundleDir, WORKER_BUNDLES_BY_ID[bundleId].fileName),
                        callbacks: {
                            emitReady: (details) => {
                                if (!entry.exited) {
                                    this.emitEvent({ type: 'ready', lane: laneId, ...(details !== undefined ? { details } : {}) });
                                }
                            },
                            emitReply: (message, opts) => {
                                if (!entry.exited) {
                                    this.emitEvent({
                                        type: 'reply',
                                        lane: laneId,
                                        ...(opts?.requestId !== undefined ? { requestId: opts.requestId } : {}),
                                        ...(opts?.progress !== undefined ? { progress: opts.progress } : {}),
                                        message,
                                    });
                                }
                            },
                            emitError: (error, opts) => {
                                if (!entry.exited) {
                                    this.emitEvent({
                                        type: 'error',
                                        lane: laneId,
                                        ...(opts?.requestId !== undefined ? { requestId: opts.requestId } : {}),
                                        error: serializeDesktopEngineError(error),
                                    });
                                }
                            },
                            emitExited: (code) => {
                                if (entry.exited) {
                                    return;
                                }
                                entry.exited = true;
                                this.lanes.delete(laneId);
                                this.emitEvent({ type: 'exited', lane: laneId, code });
                            },
                        },
                    });
                    if (instance instanceof Promise) {
                        throw new Error('Scan-cleanup adapter startLane should return synchronously');
                    }
                    entry.controller = instance;
                    this.lanes.set(laneId, entry);
                } catch (error) {
                    this.emitEvent({ type: 'error', lane: laneId, error: serializeDesktopEngineError(error) });
                    this.emitEvent({ type: 'exited', lane: laneId, code: 1 });
                }
                return;
            }
            case 'run': {
                const entry = this.lanes.get(request.lane);
                if (entry && !entry.exited) {
                    entry.controller.run(request.message, request.requestId !== undefined ? { requestId: request.requestId } : undefined);
                }
                return;
            }
            case 'cancel': {
                const entry = this.lanes.get(request.lane);
                if (entry && !entry.exited) {
                    entry.controller.cancel?.({
                        ...(request.requestId !== undefined ? { requestId: request.requestId } : {}),
                        ...(request.reason !== undefined ? { reason: request.reason } : {}),
                        ...(request.message !== undefined ? { message: request.message } : {}),
                    });
                }
                return;
            }
            case 'end': {
                const entry = this.lanes.get(request.lane);
                if (!entry) {
                    this.emitEvent({ type: 'exited', lane: request.lane, code: 1 });
                    return;
                }
                void entry.controller.terminate();
                return;
            }
            case 'shutdown': {
                const pending = Array.from(this.lanes.values(), (entry) => entry.controller.terminate());
                void Promise.allSettled(pending).finally(() => this.crash(0));
                return;
            }
        }
    }

    crash(code: number): void {
        if (this.exited) {
            return;
        }
        this.exited = true;
        this.lanes.clear();
        this.emit('exit', code);
    }

    kill(): boolean {
        const pending = Array.from(this.lanes.values(), (entry) => entry.controller.terminate());
        void Promise.allSettled(pending).finally(() => this.crash(15));
        return true;
    }
}

function createSyntheticTextPpm(width: number, height: number): Buffer {
    const header = Buffer.from(`P6\n${width} ${height}\n255\n`, 'ascii');
    const pixels = Buffer.alloc(width * height * 3, 245);
    // Paint horizontal dark stripes simulating text lines so cleanup has real ink content.
    for (let y = Math.floor(height * 0.15); y < Math.floor(height * 0.85); y += 1) {
        const lineBand = y % 28;
        if (lineBand >= 4 && lineBand <= 14) {
            for (let x = Math.floor(width * 0.1); x < Math.floor(width * 0.9); x += 1) {
                if (x % 12 < 7) {
                    const offset = (y * width + x) * 3;
                    pixels[offset] = 24;
                    pixels[offset + 1] = 24;
                    pixels[offset + 2] = 24;
                }
            }
        }
    }
    return Buffer.concat([header, pixels]);
}

function createTestBroker() {
    return new JobBroker({
        cpuTokens: 4,
        estimatedResidentBytes: 4 * GIB,
        nativeProcesses: 2,
        ioWeight: 4,
    });
}

describe('scan-cleanup Wasm engine Host A', () => {
    const tempDirs: string[] = [];
    const activeControllers: IDesktopEngineHostController[] = [];

    function installAdapterTransport(workerFactories?: IScanCleanupEngineHostAdapterWorkerFactories) {
        const adapter = createScanCleanupEngineHostAdapter(workerFactories ? { workerFactories } : {});
        const bundleDir = join(process.cwd(), 'dist-electron');
        const children: InProcessScanCleanupUtilityChild[] = [];
        const controller = createDesktopEngineHostController({
            family: 'scan-cleanup',
            hostPath: join(bundleDir, WORKER_BUNDLES_BY_ID['desktop-engine-host'].fileName),
            fork() {
                const child = new InProcessScanCleanupUtilityChild(adapter, bundleDir);
                children.push(child);
                queueMicrotask(() => child.emit('spawn'));
                return child;
            },
        });
        activeControllers.push(controller);
        setScanCleanupEngineLaneOpenerForTests((start, options) => controller.openLane(start, options));
        return { controller, children };
    }

    async function makeTempDir() {
        const dir = await mkdtemp(join(tmpdir(), 'evb-scan-cleanup-host-a-'));
        tempDirs.push(dir);
        return dir;
    }

    beforeEach(() => {
        installAdapterTransport();
        setScanCleanupEngineWasmPathOverrideForTests(undefined);
        clearScanCleanupEngineIdentityCacheForTests();
        resetScanCleanupEngineStatsForTests();
    });

    afterEach(async () => {
        await shutdownScanCleanupEngineClient();
        await Promise.all(activeControllers.splice(0).map((controller) => controller.shutdown()));
        setScanCleanupEngineLaneOpenerForTests(null);
        setScanCleanupEngineSystemMemoryInfoReaderForTests(null);
        setScanCleanupEngineWasmPathOverrideForTests(undefined);
        clearScanCleanupEngineIdentityCacheForTests();
        await Promise.all(tempDirs.splice(0).map((dir) => rm(dir, { recursive: true, force: true })));
    });

    it('rejects with ENGINE_UNAVAILABLE when worker compiled digest mismatches main hashFileSha256 (D02)', async () => {
        const dir = await makeTempDir();
        const inputPath = join(dir, 'tiny.ppm');
        await writeFile(inputPath, createSyntheticTextPpm(32, 32));
        installAdapterTransport({
            single: (_workerPath, _workerData: IScanCleanupEngineWorkerData) => {
                const fake = new FakeEngineWorker(() => undefined);
                queueMicrotask(() => {
                    fake.emit('message', {
                        type: 'ready',
                        moduleSha256: 'f'.repeat(64),
                        linearMemoryBytes: 0,
                    } satisfies TScanCleanupEngineWorkerReply);
                });
                return fake as unknown as Worker;
            },
        });

        const broker = createTestBroker();
        await broker.run(
            {
                ownerId: 'test:d02',
                kind: 'ocr-preprocess',
                priority: 'user',
                memoryAdmissionTimeoutMs: null,
                resources: { cpuTokens: 1, estimatedResidentBytes: 64 * MIB, nativeProcesses: 0, ioWeight: 1 },
            },
            async (brokerRun) => {
                let thrown: unknown;
                try {
                    await runScanCleanupEngineCall(
                        {
                            operation: 'render-page',
                            planesMode: 'raw',
                            requestJson: JSON.stringify({
                                options: createOcrScanCleanupOptions('clean', 300),
                                sourcePageIndex: 0,
                                canvasScope: 'page',
                                renderMode: 'preview',
                            }),
                            attachments: [{ role: 'input', path: inputPath }],
                            outputs: [{ outputIndex: 0, role: 'composite', path: join(dir, 'out.pnm'), encoding: 'pnm' }],
                        },
                        {
                            brokerRun,
                            cpuTokens: 1,
                            exclusivePage: true,
                            signal: new AbortController().signal,
                        },
                    );
                } catch (error) {
                    thrown = error;
                }
                expect(isScanCleanupEngineError(thrown) && thrown.code === 'ENGINE_UNAVAILABLE').toBe(true);
            },
        );
        expect(getScanCleanupEngineStatsForTests().liveWorkers).toBe(0);
        expect(broker.getSnapshot().active).toBe(0);

        // Unexpected utility host exit during execution preserves DesktopEngineHostExitError as ScanCleanupEngineError.cause.
        const hostExitTransport = installAdapterTransport({
            single: (_workerPath, workerData: IScanCleanupEngineWorkerData) => {
                const fake = new FakeEngineWorker(() => {
                    hostExitTransport.children[0]!.crash(137);
                });
                queueMicrotask(() => {
                    fake.emit('message', {
                        type: 'ready',
                        moduleSha256: workerData.moduleSha256,
                        linearMemoryBytes: 4 * MIB,
                    } satisfies TScanCleanupEngineWorkerReply);
                });
                return fake as unknown as Worker;
            },
        });
        await broker.run(
            {
                ownerId: 'test:host-exit-cause',
                kind: 'ocr-preprocess',
                priority: 'user',
                memoryAdmissionTimeoutMs: null,
                resources: { cpuTokens: 1, estimatedResidentBytes: 64 * MIB, nativeProcesses: 0, ioWeight: 1 },
            },
            async (brokerRun) => {
                let hostThrown: unknown;
                try {
                    await runScanCleanupEngineCall(
                        {
                            operation: 'render-page',
                            planesMode: 'raw',
                            requestJson: '{}',
                            attachments: [{ role: 'input', path: inputPath }],
                            outputs: [{ outputIndex: 0, role: 'composite', path: join(dir, 'host-exit.pnm'), encoding: 'pnm' }],
                        },
                        {
                            brokerRun,
                            cpuTokens: 1,
                            exclusivePage: true,
                            signal: new AbortController().signal,
                        },
                    );
                } catch (error) {
                    hostThrown = error;
                }
                expect(isScanCleanupEngineError(hostThrown) && hostThrown.code === 'ENGINE_FAILED').toBe(true);
                expect((hostThrown as Error).cause).toBeInstanceOf(DesktopEngineHostExitError);
            },
        );
        expect(getScanCleanupEngineStatsForTests().liveWorkers).toBe(0);
        expect(broker.getSnapshot().active).toBe(0);

        // Oversized requestJson (>128 KiB) and spilled reportFile round-trip cleanly across bounded host IPC.
        const largeRequestJson = JSON.stringify({ padding: 'x'.repeat(SCAN_CLEANUP_ENGINE_IPC_INLINE_JSON_MAX_CHARS + 512) });
        const largeDetailsJson = JSON.stringify({ report: 'y'.repeat(SCAN_CLEANUP_ENGINE_IPC_INLINE_JSON_MAX_CHARS + 512) });
        let observedSpillRequestPath: string | undefined;
        let observedSpillReportPath: string | undefined;
        installAdapterTransport({
            single: (_workerPath, workerData: IScanCleanupEngineWorkerData) => {
                const fake = new FakeEngineWorker(async (rawMessage, self) => {
                    const msg = rawMessage as IScanCleanupEngineWorkerCallMessage;
                    observedSpillRequestPath = msg.requestJsonPath;
                    observedSpillReportPath = msg.reportStagePath;
                    expect(msg.request.requestJson).toBe('');
                    expect(msg.requestJsonPath).toBeDefined();
                    expect(await readFile(msg.requestJsonPath!, 'utf8')).toBe(largeRequestJson);
                    const reportPayload = JSON.stringify({
                        pageMetadataJson: '{"page":1}',
                        detailsJson: largeDetailsJson,
                        outputMetadataJsons: [],
                    });
                    await writeFile(msg.reportStagePath!, reportPayload, 'utf8');
                    self.emit('message', {
                        type: 'call-result',
                        callId: msg.callId,
                        ok: true,
                        result: {
                            variant: 'single',
                            moduleSha256: workerData.moduleSha256,
                            pageMetadataJson: '',
                            detailsJson: '',
                            outputs: [],
                            reportFile: {
                                path: msg.reportStagePath!,
                                bytesWritten: Buffer.byteLength(reportPayload, 'utf8'),
                            },
                            linearMemoryBytes: 4 * MIB,
                            timings: { totalMs: 1, ioReadMs: 0, wasmRunMs: 1, ioWriteMs: 0 },
                        },
                    } satisfies TScanCleanupEngineWorkerReply);
                });
                queueMicrotask(() => {
                    fake.emit('message', {
                        type: 'ready',
                        moduleSha256: workerData.moduleSha256,
                        linearMemoryBytes: 4 * MIB,
                    } satisfies TScanCleanupEngineWorkerReply);
                });
                return fake as unknown as Worker;
            },
        });
        await broker.run(
            {
                ownerId: 'test:ipc-spill',
                kind: 'ocr-preprocess',
                priority: 'user',
                memoryAdmissionTimeoutMs: null,
                resources: { cpuTokens: 1, estimatedResidentBytes: 64 * MIB, nativeProcesses: 0, ioWeight: 1 },
            },
            async (brokerRun) => {
                const spillResult = await runScanCleanupEngineCall(
                    {
                        operation: 'plan-analysis',
                        requestJson: largeRequestJson,
                    },
                    {
                        brokerRun,
                        cpuTokens: 1,
                        exclusivePage: false,
                        signal: new AbortController().signal,
                    },
                );
                expect(spillResult.pageMetadataJson).toBe('{"page":1}');
                expect(spillResult.detailsJson).toBe(largeDetailsJson);
                expect(existsSync(observedSpillRequestPath!)).toBe(false);
                expect(existsSync(observedSpillReportPath!)).toBe(false);
            },
        );

        // Displaced utility host error is preserved as ScanCleanupEngineError.cause.
        const displacedError = new DesktopEngineHostDisplacedError('scan-cleanup', 1, 'sibling lane wedged');
        setScanCleanupEngineLaneOpenerForTests(() => {
            const fakeLane = new EventEmitter() as unknown as ReturnType<typeof createDesktopEngineHostController>['openLane'] extends (
                ...args: never[]
            ) => infer R
                ? R
                : never;
            const exitDeferred = Promise.withResolvers<number>();
            Object.assign(fakeLane, {
                id: 1,
                family: 'scan-cleanup',
                kind: 'scan-cleanup-serial',
                ready: Promise.reject(displacedError),
                failure: displacedError,
                exited: true,
                exitProof: exitDeferred.promise,
                postMessage: () => undefined,
                cancel: () => undefined,
                terminate: () => exitDeferred.promise,
            });
            exitDeferred.resolve(15);
            return fakeLane;
        });
        await broker.run(
            {
                ownerId: 'test:host-displaced-cause',
                kind: 'ocr-preprocess',
                priority: 'user',
                memoryAdmissionTimeoutMs: null,
                resources: { cpuTokens: 1, estimatedResidentBytes: 64 * MIB, nativeProcesses: 0, ioWeight: 1 },
            },
            async (brokerRun) => {
                let displacedThrown: unknown;
                try {
                    await runScanCleanupEngineCall(
                        {
                            operation: 'plan-analysis',
                            requestJson: '{}',
                        },
                        {
                            brokerRun,
                            cpuTokens: 1,
                            exclusivePage: false,
                            signal: new AbortController().signal,
                        },
                    );
                } catch (error) {
                    displacedThrown = error;
                }
                expect(isScanCleanupEngineError(displacedThrown) && displacedThrown.code === 'ENGINE_UNAVAILABLE').toBe(true);
                expect((displacedThrown as Error).cause).toBe(displacedError);
            },
        );
    });

    it('runs real direct-I/O Wasm OCR clean, polarity-only, and manual 2-degree skew, reusing warm workers within a lease session', async () => {
        const dir = await makeTempDir();
        const inputPath = join(dir, 'scan.ppm');
        await writeFile(inputPath, createSyntheticTextPpm(320, 240));
        const broker = createTestBroker();

        await broker.run(
            {
                ownerId: 'test:real-ocr',
                kind: 'ocr-preprocess',
                priority: 'user',
                memoryAdmissionTimeoutMs: null,
                resources: { cpuTokens: 1, estimatedResidentBytes: 128 * MIB, nativeProcesses: 0, ioWeight: 1 },
            },
            async (brokerRun) => {
                await withScanCleanupEngineSession(brokerRun, async (sessionBrokerRun) => {
                    const cleanOut = join(dir, 'clean.pnm');
                    const progressStages: IScanCleanupEngineProgress[] = [];
                    const cleanResult = await runScanCleanupEngineCall(
                        {
                            operation: 'render-page',
                            planesMode: 'raw',
                            requestJson: JSON.stringify({
                                options: createOcrScanCleanupOptions('clean', 300),
                                sourcePageIndex: 0,
                                canvasScope: 'page',
                                renderMode: 'preview',
                            }),
                            attachments: [{ role: 'input', path: inputPath }],
                            outputs: [{ outputIndex: 0, role: 'composite', path: cleanOut, encoding: 'pnm' }],
                        },
                        {
                            brokerRun: sessionBrokerRun,
                            cpuTokens: 1,
                            exclusivePage: true,
                            signal: new AbortController().signal,
                            timeoutMs: 30_000,
                            onProgress: (progress) => progressStages.push(progress),
                        },
                    );

                    expect(cleanResult.variant).toBe('single');
                    expect(cleanResult.outputs).toHaveLength(1);
                    expect(cleanResult.outputs[0]!.planes).toHaveLength(1);
                    expect(cleanResult.outputs[0]!.planes[0]!.width).toBe(320);
                    expect(cleanResult.outputs[0]!.planes[0]!.height).toBe(240);
                    expect(cleanResult.linearMemoryBytes).toBeGreaterThan(0);
                    expect(cleanResult.linearMemoryBytes).toBeLessThanOrEqual(SCAN_CLEANUP_ENGINE_HIGH_WATER_LINEAR_MEMORY_BYTES);
                    expect(progressStages.length).toBeGreaterThan(0);
                    expect(readPnmSize(await readFile(cleanOut))).toEqual({ width: 320, height: 240 });

                    // Second call inside the same session with linear memory <= 256 MiB reuses the warm worker.
                    const skewOut = join(dir, 'skew.pnm');
                    const skewResult = await runScanCleanupEngineCall(
                        {
                            operation: 'render-page',
                            planesMode: 'raw',
                            requestJson: JSON.stringify({
                                options: {
                                    ...createOcrScanCleanupOptions('clean', 300),
                                    manualSkewDegrees: 2,
                                },
                                sourcePageIndex: 0,
                                canvasScope: 'page',
                                renderMode: 'preview',
                            }),
                            attachments: [{ role: 'input', path: inputPath }],
                            outputs: [{ outputIndex: 0, role: 'composite', path: skewOut, encoding: 'pnm' }],
                        },
                        {
                            brokerRun: sessionBrokerRun,
                            cpuTokens: 1,
                            exclusivePage: true,
                            signal: new AbortController().signal,
                            timeoutMs: 30_000,
                        },
                    );
                    expect(getScanCleanupEngineStatsForTests().totalWorkersSpawned).toBe(1);
                    const skewMetadata = decodeNativeScanCleanupOutputMetadataJson(skewResult.outputs[0]!.metadataJson);
                    const skewGeometry = readOcrScanCleanupGeometry(skewMetadata);
                    expect(skewGeometry.inverseTransform).toBeDefined();

                    // Polarity-only mode also reuses the warm worker.
                    const polarityOut = join(dir, 'polarity.pnm');
                    const polarityResult = await runScanCleanupEngineCall(
                        {
                            operation: 'render-page',
                            planesMode: 'raw',
                            requestJson: JSON.stringify({
                                options: createOcrScanCleanupOptions('polarity-only', 300),
                                sourcePageIndex: 0,
                                canvasScope: 'page',
                                renderMode: 'preview',
                            }),
                            attachments: [{ role: 'input', path: inputPath }],
                            outputs: [{ outputIndex: 0, role: 'composite', path: polarityOut, encoding: 'pnm' }],
                        },
                        {
                            brokerRun: sessionBrokerRun,
                            cpuTokens: 1,
                            exclusivePage: true,
                            signal: new AbortController().signal,
                            timeoutMs: 30_000,
                        },
                    );
                    expect(polarityResult.outputs[0]!.planes[0]!.width).toBe(320);
                    expect(getScanCleanupEngineStatsForTests().totalWorkersSpawned).toBe(1);
                });
                // Session close deterministically terminated and awaited all warm workers.
                expect(getScanCleanupEngineStatsForTests().liveWorkers).toBe(0);
            },
        );
        expect(broker.getSnapshot().active).toBe(0);
    });

    it('terminates with proven exit and removes outputs on abort-on-first-progress and on 100 ms deadline (K1)', async () => {
        const dir = await makeTempDir();
        const largeInputPath = join(dir, 'large.ppm');
        // 3000x2000 (~18 MB P6) takes ~500-900 ms in single-threaded Wasm, giving ample window for progress abort and 100 ms deadline.
        await writeFile(largeInputPath, createSyntheticTextPpm(3000, 2000));
        const broker = createTestBroker();

        // 1. Abort on first progress event.
        const abortOutPath = join(dir, 'aborted.pnm');
        const abortController = new AbortController();
        let progressSeen = false;
        await broker.run(
            {
                ownerId: 'test:k1-abort',
                kind: 'ocr-preprocess',
                priority: 'user',
                memoryAdmissionTimeoutMs: null,
                resources: { cpuTokens: 1, estimatedResidentBytes: 512 * MIB, nativeProcesses: 0, ioWeight: 1 },
            },
            async (brokerRun) => {
                let thrown: unknown;
                try {
                    await runScanCleanupEngineCall(
                        {
                            operation: 'render-page',
                            planesMode: 'raw',
                            requestJson: JSON.stringify({
                                options: createOcrScanCleanupOptions('clean', 300),
                                sourcePageIndex: 0,
                                canvasScope: 'page',
                                renderMode: 'preview',
                            }),
                            attachments: [{ role: 'input', path: largeInputPath }],
                            outputs: [{ outputIndex: 0, role: 'composite', path: abortOutPath, encoding: 'pnm' }],
                        },
                        {
                            brokerRun,
                            cpuTokens: 1,
                            exclusivePage: true,
                            signal: abortController.signal,
                            timeoutMs: 30_000,
                            onProgress: () => {
                                if (!progressSeen) {
                                    progressSeen = true;
                                    abortController.abort(new DOMException('aborted on first progress', 'AbortError'));
                                }
                            },
                        },
                    );
                } catch (error) {
                    thrown = error;
                }
                expect(progressSeen).toBe(true);
                expect(isAbortError(thrown)).toBe(true);
                expect(getUnprovenNativeTerminationDetail(thrown)).toBeUndefined();
                expect(existsSync(abortOutPath)).toBe(false);
                expect(existsSync(`${abortOutPath}.json`)).toBe(false);
                expect(getScanCleanupEngineStatsForTests().liveWorkers).toBe(0);
            },
        );
        expect(broker.getSnapshot().active).toBe(0);

        // 2. 100 ms deadline.
        const timeoutOutPath = join(dir, 'timeout.pnm');
        await broker.run(
            {
                ownerId: 'test:k1-timeout',
                kind: 'ocr-preprocess',
                priority: 'user',
                memoryAdmissionTimeoutMs: null,
                resources: { cpuTokens: 1, estimatedResidentBytes: 512 * MIB, nativeProcesses: 0, ioWeight: 1 },
            },
            async (brokerRun) => {
                let thrown: unknown;
                try {
                    await runScanCleanupEngineCall(
                        {
                            operation: 'render-page',
                            planesMode: 'raw',
                            requestJson: JSON.stringify({
                                options: createOcrScanCleanupOptions('clean', 300),
                                sourcePageIndex: 0,
                                canvasScope: 'page',
                                renderMode: 'preview',
                            }),
                            attachments: [{ role: 'input', path: largeInputPath }],
                            outputs: [{ outputIndex: 0, role: 'composite', path: timeoutOutPath, encoding: 'pnm' }],
                        },
                        {
                            brokerRun,
                            cpuTokens: 1,
                            exclusivePage: true,
                            signal: new AbortController().signal,
                            timeoutMs: 100,
                        },
                    );
                } catch (error) {
                    thrown = error;
                }
                expect(thrown).toBeInstanceOf(Error);
                expect(isAbortError(thrown)).toBe(false);
                expect((thrown as Error).message).toMatch(/timed out/u);
                expect(getUnprovenNativeTerminationDetail(thrown)).toBeUndefined();
                expect(existsSync(timeoutOutPath)).toBe(false);
                expect(existsSync(`${timeoutOutPath}.json`)).toBe(false);
                expect(getScanCleanupEngineStatsForTests().liveWorkers).toBe(0);
            },
        );
        expect(broker.getSnapshot().active).toBe(0);
    });

    it('keeps broker lease, keeps partial files, and fails OCR preprocessing without fallback on injected failed termination (K1)', async () => {
        const dir = await makeTempDir();
        const renderedPath = join(dir, 'page-1.ppm');
        const cleanedPath = `${renderedPath}-clean.pnm`;
        await writeFile(renderedPath, createSyntheticTextPpm(64, 64));

        let activeFakeWorker: FakeEngineWorker | null = null;
        let partialFilePath = '';
        const abortController = new AbortController();

        installAdapterTransport({
            single: (_workerPath, workerData) => {
                const fake = new FakeEngineWorker(
                    async (rawMessage) => {
                        const msg = rawMessage as IScanCleanupEngineWorkerCallMessage;
                        partialFilePath = createScanCleanupEnginePartialPath(msg.request.outputs![0]!.path, msg.callId);
                        await writeFile(partialFilePath, 'partial-in-flight-bytes');
                        // Trigger abort while the worker holds the partial file open.
                        abortController.abort(new DOMException('cancel mid-write', 'AbortError'));
                    },
                    async () => {
                        // Inject failed termination WITHOUT emitting 'exit'.
                        throw new Error('injected terminate() failure');
                    },
                );
                activeFakeWorker = fake;
                queueMicrotask(() => {
                    fake.emit('message', {
                        type: 'ready',
                        moduleSha256: workerData.moduleSha256,
                        linearMemoryBytes: 4 * MIB,
                    } satisfies TScanCleanupEngineWorkerReply);
                });
                return fake as unknown as Worker;
            },
        });

        const broker = createTestBroker();
        let thrown: unknown;
        try {
            await prepareOcrPageRasterFile({
                renderedPath,
                pageNumber: 1,
                dpi: 300,
                cleanupMode: 'clean',
                broker,
                brokerOwnerId: 'test:k1-unproven',
                log: () => undefined,
                signal: abortController.signal,
            });
        } catch (error) {
            thrown = error;
        }

        // Unproven termination outranks raw fallback, keeps the broker lease charged, and keeps files on disk.
        expect(getUnprovenNativeTerminationDetail(thrown)).toBeDefined();
        expect(broker.getSnapshot().active).toBe(1);
        expect(partialFilePath).not.toBe('');
        expect(existsSync(partialFilePath)).toBe(true);
        expect(existsSync(renderedPath)).toBe(true);
        expect(existsSync(cleanedPath)).toBe(false);

        // Once the wedged worker eventually emits exit, the retained broker lease releases cleanly.
        activeFakeWorker!.emit('exit', 1);
        await vi.waitFor(() => expect(broker.getSnapshot().active).toBe(0));
    });

    it('never lets a standalone worker outlive its broker lease and rejects unproven exit before lease release (S1)', async () => {
        const dir = await makeTempDir();
        const inputPath = join(dir, 'tiny.ppm');
        await writeFile(inputPath, createSyntheticTextPpm(32, 32));
        const identity = (await getScanCleanupEngineIdentity())!;

        // 1. Held exit event on standalone call: broker lease stays active until exit fires, then returns with 0 live workers.
        let heldWorker: FakeEngineWorker | null = null;
        let terminateStarted = false;
        installAdapterTransport({
            single: (_workerPath, workerData) => {
                const fake = new FakeEngineWorker(
                    async (rawMessage, self) => {
                        const msg = rawMessage as IScanCleanupEngineWorkerCallMessage;
                        const destPath = msg.request.outputs![0]!.path;
                        const partialPath = createScanCleanupEnginePartialPath(destPath, msg.callId);
                        await writeFile(partialPath, 'P5\n32 32\n255\n' + 'a'.repeat(32 * 32));
                        self.emit('message', {
                            type: 'call-result',
                            callId: msg.callId,
                            ok: true,
                            result: {
                                variant: 'single',
                                moduleSha256: identity.modules.single,
                                pageMetadataJson: '{}',
                                detailsJson: '{}',
                                outputs: [
                                    {
                                        outputIndex: 0,
                                        metadataJson: '{}',
                                        planes: [
                                            {
                                                role: 'composite',
                                                kind: 'gray8',
                                                encoding: 'pnm',
                                                width: 32,
                                                height: 32,
                                                path: destPath,
                                                bytesWritten: 1040,
                                            },
                                        ],
                                    },
                                ],
                                linearMemoryBytes: 8 * MIB,
                                timings: { totalMs: 1, ioReadMs: 0, wasmRunMs: 1, ioWriteMs: 0 },
                            },
                        } satisfies TScanCleanupEngineWorkerReply);
                    },
                    async () => {
                        terminateStarted = true;
                        // Hold 'exit' event to verify broker lease remains active until exit is observed.
                        return 0;
                    },
                );
                heldWorker = fake;
                queueMicrotask(() => {
                    fake.emit('message', {
                        type: 'ready',
                        moduleSha256: workerData.moduleSha256,
                        linearMemoryBytes: 4 * MIB,
                    } satisfies TScanCleanupEngineWorkerReply);
                });
                return fake as unknown as Worker;
            },
        });

        const broker = createTestBroker();
        let brokerRunFinished = false;
        const standaloneRun = broker
            .run(
                {
                    ownerId: 'test:s1-held-exit',
                    kind: 'ocr-preprocess',
                    priority: 'user',
                    memoryAdmissionTimeoutMs: null,
                    resources: { cpuTokens: 1, estimatedResidentBytes: 64 * MIB, nativeProcesses: 0, ioWeight: 1 },
                },
                async (brokerRun) =>
                    runScanCleanupEngineCall(
                        {
                            operation: 'render-page',
                            planesMode: 'raw',
                            requestJson: '{}',
                            attachments: [{ role: 'input', path: inputPath }],
                            outputs: [{ outputIndex: 0, role: 'composite', path: join(dir, 's1-out.pnm'), encoding: 'pnm' }],
                        },
                        {
                            brokerRun,
                            cpuTokens: 1,
                            exclusivePage: true,
                            signal: new AbortController().signal,
                        },
                    ),
            )
            .finally(() => {
                brokerRunFinished = true;
            });

        await vi.waitFor(() => expect(terminateStarted).toBe(true));
        await new Promise((resolveDelay) => setTimeout(resolveDelay, 20));
        expect(brokerRunFinished).toBe(false);
        expect(broker.getSnapshot().active).toBe(1);
        expect(getScanCleanupEngineStatsForTests().liveWorkers).toBe(1);

        heldWorker!.emit('exit', 0);
        await standaloneRun;
        expect(brokerRunFinished).toBe(true);
        expect(broker.getSnapshot().active).toBe(0);
        expect(getScanCleanupEngineStatsForTests().liveWorkers).toBe(0);

        // 2. Unproven exit on standalone call rejects with marked unproven termination and keeps broker lease active until late exit.
        let wedgedWorker: FakeEngineWorker | null = null;
        installAdapterTransport({
            single: (_workerPath, workerData) => {
                const fake = new FakeEngineWorker(
                    async (rawMessage, self) => {
                        const msg = rawMessage as IScanCleanupEngineWorkerCallMessage;
                        const destPath = msg.request.outputs![0]!.path;
                        const partialPath = createScanCleanupEnginePartialPath(destPath, msg.callId);
                        await writeFile(partialPath, 'P5\n32 32\n255\n' + 'b'.repeat(32 * 32));
                        self.emit('message', {
                            type: 'call-result',
                            callId: msg.callId,
                            ok: true,
                            result: {
                                variant: 'single',
                                moduleSha256: identity.modules.single,
                                pageMetadataJson: '{}',
                                detailsJson: '{}',
                                outputs: [
                                    {
                                        outputIndex: 0,
                                        metadataJson: '{}',
                                        planes: [
                                            {
                                                role: 'composite',
                                                kind: 'gray8',
                                                encoding: 'pnm',
                                                width: 32,
                                                height: 32,
                                                path: destPath,
                                                bytesWritten: 1040,
                                            },
                                        ],
                                    },
                                ],
                                linearMemoryBytes: 8 * MIB,
                                timings: { totalMs: 1, ioReadMs: 0, wasmRunMs: 1, ioWriteMs: 0 },
                            },
                        } satisfies TScanCleanupEngineWorkerReply);
                    },
                    async () => {
                        throw new Error('injected terminate() failure on standalone teardown');
                    },
                );
                wedgedWorker = fake;
                queueMicrotask(() => {
                    fake.emit('message', {
                        type: 'ready',
                        moduleSha256: workerData.moduleSha256,
                        linearMemoryBytes: 4 * MIB,
                    } satisfies TScanCleanupEngineWorkerReply);
                });
                return fake as unknown as Worker;
            },
        });

        let unprovenError: unknown;
        try {
            await broker.run(
                {
                    ownerId: 'test:s1-unproven',
                    kind: 'ocr-preprocess',
                    priority: 'user',
                    memoryAdmissionTimeoutMs: null,
                    resources: { cpuTokens: 1, estimatedResidentBytes: 64 * MIB, nativeProcesses: 0, ioWeight: 1 },
                },
                async (brokerRun) =>
                    runScanCleanupEngineCall(
                        {
                            operation: 'render-page',
                            planesMode: 'raw',
                            requestJson: '{}',
                            attachments: [{ role: 'input', path: inputPath }],
                            outputs: [{ outputIndex: 0, role: 'composite', path: join(dir, 's1-unproven.pnm'), encoding: 'pnm' }],
                        },
                        {
                            brokerRun,
                            cpuTokens: 1,
                            exclusivePage: true,
                            signal: new AbortController().signal,
                        },
                    ),
            );
        } catch (error) {
            unprovenError = error;
        }
        expect(getUnprovenNativeTerminationDetail(unprovenError)).toBeDefined();
        expect(broker.getSnapshot().active).toBe(1);
        wedgedWorker!.emit('exit', 1);
        await vi.waitFor(() => expect(broker.getSnapshot().active).toBe(0));
        expect(getScanCleanupEngineStatsForTests().liveWorkers).toBe(0);
    });

    it('rejects output destinations aliasing input via same path, hard link, or symlink, and keeps pre-existing destination intact on failure (S4)', async () => {
        const dir = await makeTempDir();
        const inputPath = join(dir, 'input.ppm');
        const originalInputBytes = createSyntheticTextPpm(32, 32);
        await writeFile(inputPath, originalInputBytes);

        const hardLinkPath = join(dir, 'input-hardlink.ppm');
        const symlinkPath = join(dir, 'input-symlink.ppm');
        await link(inputPath, hardLinkPath);
        await symlink(inputPath, symlinkPath);

        const broker = createTestBroker();

        // (a) Same-path, hard-link, and symlink output aliases are rejected before spawning or touching input.
        await broker.run(
            {
                ownerId: 'test:s4-alias',
                kind: 'ocr-preprocess',
                priority: 'user',
                memoryAdmissionTimeoutMs: null,
                resources: { cpuTokens: 1, estimatedResidentBytes: 64 * MIB, nativeProcesses: 0, ioWeight: 1 },
            },
            async (brokerRun) => {
                for (const aliasPath of [inputPath, hardLinkPath, symlinkPath]) {
                    let thrown: unknown;
                    try {
                        await runScanCleanupEngineCall(
                            {
                                operation: 'render-page',
                                planesMode: 'raw',
                                requestJson: '{}',
                                attachments: [{ role: 'input', path: inputPath }],
                                outputs: [{ outputIndex: 0, role: 'composite', path: aliasPath, encoding: 'pnm' }],
                            },
                            {
                                brokerRun,
                                cpuTokens: 1,
                                exclusivePage: true,
                                signal: new AbortController().signal,
                            },
                        );
                    } catch (error) {
                        thrown = error;
                    }
                    expect(isScanCleanupEngineError(thrown) && thrown.code === 'ENGINE_INVALID_REQUEST').toBe(true);
                }
            },
        );
        expect(getScanCleanupEngineStatsForTests().totalWorkersSpawned).toBe(0);
        expect(await readFile(inputPath)).toEqual(originalInputBytes);

        // (b) Failed call leaves an existing pre-call destination file intact while cleaning up its own partial file.
        const preExistingDest = join(dir, 'pre-existing.pnm');
        const preExistingContent = 'pre-existing-destination-contents';
        await writeFile(preExistingDest, preExistingContent, 'utf8');
        let createdPartialPath = '';

        installAdapterTransport({
            single: (_workerPath, workerData) => {
                const fake = new FakeEngineWorker(async (rawMessage, self) => {
                    const msg = rawMessage as IScanCleanupEngineWorkerCallMessage;
                    createdPartialPath = createScanCleanupEnginePartialPath(msg.request.outputs![0]!.path, msg.callId);
                    await writeFile(createdPartialPath, 'partial-staged-data', 'utf8');
                    self.emit('message', {
                        type: 'call-result',
                        callId: msg.callId,
                        ok: false,
                        code: 'ENGINE_FAILED',
                        error: 'simulated Wasm failure before commit',
                    } satisfies TScanCleanupEngineWorkerReply);
                });
                queueMicrotask(() => {
                    fake.emit('message', {
                        type: 'ready',
                        moduleSha256: workerData.moduleSha256,
                        linearMemoryBytes: 4 * MIB,
                    } satisfies TScanCleanupEngineWorkerReply);
                });
                return fake as unknown as Worker;
            },
        });

        await broker.run(
            {
                ownerId: 'test:s4-preserve-preexisting',
                kind: 'ocr-preprocess',
                priority: 'user',
                memoryAdmissionTimeoutMs: null,
                resources: { cpuTokens: 1, estimatedResidentBytes: 64 * MIB, nativeProcesses: 0, ioWeight: 1 },
            },
            async (brokerRun) => {
                let thrown: unknown;
                try {
                    await runScanCleanupEngineCall(
                        {
                            operation: 'render-page',
                            planesMode: 'raw',
                            requestJson: '{}',
                            attachments: [{ role: 'input', path: inputPath }],
                            outputs: [{ outputIndex: 0, role: 'composite', path: preExistingDest, encoding: 'pnm' }],
                        },
                        {
                            brokerRun,
                            cpuTokens: 1,
                            exclusivePage: true,
                            signal: new AbortController().signal,
                        },
                    );
                } catch (error) {
                    thrown = error;
                }
                expect(isScanCleanupEngineError(thrown) && thrown.code === 'ENGINE_FAILED').toBe(true);
            },
        );
        expect(createdPartialPath).not.toBe('');
        expect(existsSync(createdPartialPath)).toBe(false);
        expect(existsSync(preExistingDest)).toBe(true);
        expect(await readFile(preExistingDest, 'utf8')).toBe(preExistingContent);
    });

    it('parses commented P6/P5 headers and sums all raster attachments to enforce D06 before dispatch, refusing unknown headers (S5)', async () => {
        const dir = await makeTempDir();
        // Commented 160 MP P6 input (16000 x 10000 = 160 MP; alone 2.38 GiB < 3 GiB)
        const commentedP6Path = join(dir, 'commented-160mp.ppm');
        await writeFile(
            commentedP6Path,
            Buffer.from(
                `P6\n# Comment line exceeding 64 bytes: ${'x'.repeat(96)}\n# Another comment\n16000 10000\n# Maxval comment\n255\n000`,
                'ascii',
            ),
        );
        // Commented 170 MP P5 analysis attachment (17000 x 10000 = 170 MP; primary 160 MP * 16 + aux 170 MP * 4 = 3.24 GB > 3 GiB)
        const analysisP5Path = join(dir, 'analysis-170mp.pgm');
        await writeFile(analysisP5Path, Buffer.from('P5\n# Analysis plane\n17000 10000\n255\n0', 'ascii'));

        // Valid 300 DPI A0 B&W primary (9933 x 14043 = 139.5 MP) + 150 DPI analysis (4967 x 7022 = 34.9 MP):
        // primary * 16 + aux * 4 + both RGB PPM file sizes (~523 MB) = ~2.70 GiB <= 3 GiB -> MUST be admitted (S2).
        const a0PrimaryPixels = 9933 * 14043;
        const a0AnalysisPixels = 4967 * 7022;
        const a0CombinedAttachmentBytes = a0PrimaryPixels * 3 + 17 + (a0AnalysisPixels * 3 + 17);
        const a0PredictedBytes = predictScanCleanupEngineLinearMemoryBytes({
            pixelCount: a0PrimaryPixels,
            auxiliaryPixelCount: a0AnalysisPixels,
            layeredFinalOutput: false,
            attachmentBytes: a0CombinedAttachmentBytes,
        });
        expect(a0PredictedBytes).toBeLessThanOrEqual(3 * GIB);
        expect(() =>
            assertScanCleanupEngineLinearMemoryWithinBound({
                pixelCount: a0PrimaryPixels,
                auxiliaryPixelCount: a0AnalysisPixels,
                layeredFinalOutput: false,
                attachmentBytes: a0CombinedAttachmentBytes,
            }),
        ).not.toThrow();

        // Unparseable raster header (must refuse with ENGINE_MEMORY_BOUND instead of substituting 0 pixels)
        const corruptRasterPath = join(dir, 'corrupt.ppm');
        await writeFile(corruptRasterPath, Buffer.from('NOT_A_VALID_RASTER_HEADER', 'ascii'));

        // Minimal JPEG SOF0 header claiming 20000 x 12000 = 240 MP (> 3 GiB)
        const hugeJpegPath = join(dir, 'huge-240mp.jpg');
        await writeFile(
            hugeJpegPath,
            Buffer.from([
                0xff,
                0xd8, // SOI
                0xff,
                0xe0,
                0x00,
                0x04,
                0x00,
                0x00, // APP0 dummy segment
                0xff,
                0xc0,
                0x00,
                0x0b,
                0x08, // SOF0, len=11, precision=8
                0x2e,
                0xe0, // height = 12000
                0x4e,
                0x20, // width = 20000
                0x01,
                0x01,
                0x11,
                0x00,
                0xff,
                0xd9, // EOI
            ]),
        );

        // Minimal little-endian TIFF header claiming 20000 x 12000 = 240 MP (> 3 GiB)
        const hugeTiffPath = join(dir, 'huge-240mp.tif');
        const tiffBuf = Buffer.alloc(8 + 2 + 2 * 12 + 4);
        tiffBuf.write('II', 0, 'ascii');
        tiffBuf.writeUInt16LE(42, 2);
        tiffBuf.writeUInt32LE(8, 4); // IFD0 offset
        tiffBuf.writeUInt16LE(2, 8); // 2 entries
        // Entry 0: ImageWidth (256), LONG (4), count=1, value=20000
        tiffBuf.writeUInt16LE(256, 10);
        tiffBuf.writeUInt16LE(4, 12);
        tiffBuf.writeUInt32LE(1, 14);
        tiffBuf.writeUInt32LE(20000, 18);
        // Entry 1: ImageLength (257), LONG (4), count=1, value=12000
        tiffBuf.writeUInt16LE(257, 22);
        tiffBuf.writeUInt16LE(4, 24);
        tiffBuf.writeUInt32LE(1, 26);
        tiffBuf.writeUInt32LE(12000, 30);
        await writeFile(hugeTiffPath, tiffBuf);

        const broker = createTestBroker();
        await broker.run(
            {
                ownerId: 'test:s5-headers',
                kind: 'ocr-preprocess',
                priority: 'user',
                memoryAdmissionTimeoutMs: null,
                resources: { cpuTokens: 1, estimatedResidentBytes: 128 * MIB, nativeProcesses: 0, ioWeight: 1 },
            },
            async (brokerRun) => {
                // 1. Commented 160 MP P6 + 90 MP analysis attachment refused before dispatch.
                let thrownCombined: unknown;
                try {
                    await runScanCleanupEngineCall(
                        {
                            operation: 'render-page',
                            planesMode: 'raw',
                            requestJson: '{}',
                            attachments: [
                                { role: 'input', path: commentedP6Path },
                                { role: 'analysis', path: analysisP5Path },
                            ],
                            outputs: [{ outputIndex: 0, role: 'composite', path: join(dir, 'out-1.pnm'), encoding: 'pnm' }],
                        },
                        {
                            brokerRun,
                            cpuTokens: 1,
                            exclusivePage: true,
                            signal: new AbortController().signal,
                        },
                    );
                } catch (error) {
                    thrownCombined = error;
                }
                expect(isScanCleanupEngineError(thrownCombined) && thrownCombined.code === 'ENGINE_MEMORY_BOUND').toBe(true);

                // 2. Corrupt/unknown raster header refused with typed ENGINE_MEMORY_BOUND / INVALID_RASTER_DIMENSIONS.
                let thrownCorrupt: unknown;
                try {
                    await runScanCleanupEngineCall(
                        {
                            operation: 'render-page',
                            planesMode: 'raw',
                            requestJson: '{}',
                            attachments: [{ role: 'input', path: corruptRasterPath }],
                            outputs: [{ outputIndex: 0, role: 'composite', path: join(dir, 'out-2.pnm'), encoding: 'pnm' }],
                        },
                        {
                            brokerRun,
                            cpuTokens: 1,
                            exclusivePage: true,
                            signal: new AbortController().signal,
                        },
                    );
                } catch (error) {
                    thrownCorrupt = error;
                }
                expect(isScanCleanupEngineError(thrownCorrupt) && thrownCorrupt.code === 'ENGINE_MEMORY_BOUND').toBe(true);
                expect((thrownCorrupt as Error).message).toContain('INVALID_RASTER_DIMENSIONS');

                // 3. JPEG and TIFF 240 MP headers also refused before dispatch.
                for (const hugeRasterPath of [hugeJpegPath, hugeTiffPath]) {
                    let thrownHuge: unknown;
                    try {
                        await runScanCleanupEngineCall(
                            {
                                operation: 'render-page',
                                planesMode: 'raw',
                                requestJson: '{}',
                                attachments: [{ role: 'input', path: hugeRasterPath }],
                                outputs: [{ outputIndex: 0, role: 'composite', path: join(dir, 'out-3.pnm'), encoding: 'pnm' }],
                            },
                            {
                                brokerRun,
                                cpuTokens: 1,
                                exclusivePage: true,
                                signal: new AbortController().signal,
                            },
                        );
                    } catch (error) {
                        thrownHuge = error;
                    }
                    expect(isScanCleanupEngineError(thrownHuge) && thrownHuge.code === 'ENGINE_MEMORY_BOUND').toBe(true);
                }
            },
        );
        expect(getScanCleanupEngineStatsForTests().totalWorkersSpawned).toBe(0);
    });

    it('rolls back newly published outputs on partial commit failure without deleting pre-existing destinations (S12)', async () => {
        const dir = await makeTempDir();
        const inputPath = join(dir, 'spread.ppm');
        await writeFile(inputPath, createSyntheticTextPpm(240, 140));
        const leftNewPath = join(dir, 'left-new.pgm');
        const rightDirPath = join(dir, 'right-dir.pgm');
        await mkdir(rightDirPath);

        const spreadOptions = {
            ...createOcrScanCleanupOptions('clean', 300),
            ocrMode: false,
            matchPageSize: false,
            layout: 'force-two-page' as const,
        };
        const broker = createTestBroker();
        await expect(
            broker.run(
                {
                    ownerId: 'test:s12-rollback-new',
                    kind: 'ocr-preprocess',
                    priority: 'user',
                    memoryAdmissionTimeoutMs: null,
                    resources: { cpuTokens: 1, estimatedResidentBytes: 128 * MIB, nativeProcesses: 0, ioWeight: 1 },
                },
                async (brokerRun) =>
                    runScanCleanupEngineCall(
                        {
                            operation: 'render-page',
                            planesMode: 'raw',
                            requestJson: JSON.stringify({
                                options: spreadOptions,
                                sourcePageIndex: 0,
                                canvasScope: 'page',
                                renderMode: 'preview',
                            }),
                            attachments: [{ role: 'input', path: inputPath }],
                            outputs: [
                                { outputIndex: 0, role: 'composite', path: leftNewPath, encoding: 'pnm' },
                                { outputIndex: 1, role: 'composite', path: rightDirPath, encoding: 'pnm' },
                            ],
                        },
                        { brokerRun, cpuTokens: 1, exclusivePage: true, signal: new AbortController().signal, timeoutMs: 30_000 },
                    ),
            ),
        ).rejects.toMatchObject({ code: 'EISDIR' });
        expect(existsSync(leftNewPath)).toBe(false);
        expect((await readdir(dir)).some((name) => name.includes('.partial-'))).toBe(false);
        expect(broker.getSnapshot().active).toBe(0);

        // Pre-existing destination is never unlinked on a subsequent commit failure.
        const leftPreExistingPath = join(dir, 'left-existing.pgm');
        await writeFile(leftPreExistingPath, Buffer.from('PRE-EXISTING', 'utf8'));
        await expect(
            broker.run(
                {
                    ownerId: 'test:s12-preserve-existing',
                    kind: 'ocr-preprocess',
                    priority: 'user',
                    memoryAdmissionTimeoutMs: null,
                    resources: { cpuTokens: 1, estimatedResidentBytes: 128 * MIB, nativeProcesses: 0, ioWeight: 1 },
                },
                async (brokerRun) =>
                    runScanCleanupEngineCall(
                        {
                            operation: 'render-page',
                            planesMode: 'raw',
                            requestJson: JSON.stringify({
                                options: spreadOptions,
                                sourcePageIndex: 0,
                                canvasScope: 'page',
                                renderMode: 'preview',
                            }),
                            attachments: [{ role: 'input', path: inputPath }],
                            outputs: [
                                { outputIndex: 0, role: 'composite', path: leftPreExistingPath, encoding: 'pnm' },
                                { outputIndex: 1, role: 'composite', path: rightDirPath, encoding: 'pnm' },
                            ],
                        },
                        { brokerRun, cpuTokens: 1, exclusivePage: true, signal: new AbortController().signal, timeoutMs: 30_000 },
                    ),
            ),
        ).rejects.toMatchObject({ code: 'EISDIR' });
        expect(existsSync(leftPreExistingPath)).toBe(true);
        expect(broker.getSnapshot().active).toBe(0);
    });

    it('probes embedded PDF JBIG2 (.jb2e) Page Information segment dimensions for compact MRC admission', async () => {
        const dir = await makeTempDir();
        const jb2ePath = join(dir, 'mask.jb2e');
        const header = Buffer.alloc(30);
        header.writeUInt32BE(0, 0); // segment 0
        header[4] = 48; // Page Information segment type
        header[5] = 0; // 0 referred segments
        header[6] = 1; // page 1
        header.writeUInt32BE(19, 7); // Page Information data length = 19
        header.writeUInt32BE(2550, 11); // width = 2550
        header.writeUInt32BE(3300, 15); // height = 3300
        await writeFile(jb2ePath, header);

        expect(await probeScanCleanupRasterPixelCount(jb2ePath)).toBe(2550 * 3300);

        const corruptJb2ePath = join(dir, 'corrupt.jb2e');
        await writeFile(corruptJb2ePath, Buffer.from([0, 0, 0, 0, 99, 0, 1, 0, 0, 0, 19, 0, 0, 1, 0, 0, 0, 1, 0]));
        expect(await probeScanCleanupRasterPixelCount(corruptJb2ePath)).toBeNull();
    });

    it('uses per-call managed IPC spill dirs, cleans up on eventual exit proof, and rechecks abort on plan-analysis (B2, B3, B4)', async () => {
        const dir = await makeTempDir();
        const inputPath = join(dir, 'tiny.ppm');
        await writeFile(inputPath, createSyntheticTextPpm(32, 32));
        const identity = await getScanCleanupEngineIdentity();
        expect(identity).not.toBeNull();
        const expectedSha256 = identity!.modules.single;

        // B2: managed IPC spill dir naming is recognized by scratchCleanup for dead-owner sweeps.
        expect(getScanCleanupScratchOwnerPid(`${SCAN_CLEANUP_IPC_PREFIX}999999-abc123`)).toBe(999999);
        const orphanRoot = await makeTempDir();
        const orphanDir = join(orphanRoot, `${SCAN_CLEANUP_IPC_PREFIX}999999-orphan`);
        await mkdir(orphanDir, { recursive: true });
        await writeFile(join(orphanDir, 'report.json'), '{}');
        const swept = await sweepStaleScanCleanupScratchDirs(orphanRoot, {
            isProcessAlive: () => false,
            maxAgeMs: 1,
            now: () => Date.now() + 10_000,
        });
        expect(swept).toBe(1);
        expect(existsSync(orphanDir)).toBe(false);

        // B2 + B3: late cancellation during unproven termination retains spill file until eventual exitProof,
        // cleans up the per-call spill file on exitProof, and cleans up the lazy PID-owned spill root on shutdown;
        // abort during spilled plan-analysis report read rejects instead of accepting.
        let capturedSpillDir = '';
        let capturedRequestJsonPath = '';
        let lateExitWorker: FakeEngineWorker | null = null;
        const callDispatched = Promise.withResolvers<void>();
        installAdapterTransport({
            single: () => {
                const fake = new FakeEngineWorker(
                    (message: unknown) => {
                        const msg = message as IScanCleanupEngineWorkerCallMessage & { reportStagePath?: string };
                        if (msg.type === 'call' && typeof msg.reportStagePath === 'string') {
                            capturedSpillDir = dirname(msg.reportStagePath);
                            capturedRequestJsonPath = msg.requestJsonPath ?? '';
                            callDispatched.resolve();
                        }
                    },
                    async () => {
                        throw new Error('simulated unproven termination');
                    },
                );
                lateExitWorker = fake;
                queueMicrotask(() => {
                    fake.emit('message', {
                        type: 'ready',
                        moduleSha256: expectedSha256,
                        linearMemoryBytes: 64 * 1024,
                    } satisfies TScanCleanupEngineWorkerReply);
                });
                return fake as unknown as Worker;
            },
        });

        const broker = createTestBroker();
        const abortB2 = new AbortController();
        const b2Proofs: Array<Promise<boolean>> = [];
        await expect(
            broker.run(
                {
                    ownerId: 'test:b2-unproven-spill',
                    kind: 'ocr-preprocess',
                    priority: 'user',
                    memoryAdmissionTimeoutMs: null,
                    resources: { cpuTokens: 1, estimatedResidentBytes: 64 * MIB, nativeProcesses: 0, ioWeight: 1 },
                },
                async (brokerRun) => {
                    const wrappedBrokerRun = {
                        ...brokerRun,
                        onTerminationProof: (proof: Promise<boolean>) => {
                            b2Proofs.push(proof);
                            brokerRun.onTerminationProof(proof);
                        },
                    };
                    const callPromise = runScanCleanupEngineCall(
                        {
                            operation: 'plan-analysis',
                            planesMode: 'raw',
                            requestJson: JSON.stringify({ pad: 'x'.repeat(SCAN_CLEANUP_ENGINE_IPC_INLINE_JSON_MAX_CHARS + 16) }),
                            attachments: [{ role: 'input', path: inputPath }],
                        },
                        { brokerRun: wrappedBrokerRun, cpuTokens: 1, exclusivePage: false, signal: abortB2.signal },
                    );
                    await callDispatched.promise;
                    expect(capturedSpillDir).toContain(`${SCAN_CLEANUP_IPC_PREFIX}${process.pid}-`);
                    expect(capturedRequestJsonPath).not.toBe('');
                    abortB2.abort(new DOMException('late cancel', 'AbortError'));
                    await expect(callPromise).rejects.toSatisfy((err: unknown) => isAbortError(err));
                    expect(existsSync(capturedSpillDir)).toBe(true);
                    expect(existsSync(capturedRequestJsonPath)).toBe(true);
                    lateExitWorker!.emit('exit', 1);
                    await Promise.all(b2Proofs);
                    await vi.waitFor(() => expect(existsSync(capturedRequestJsonPath)).toBe(false));
                },
            ),
        ).resolves.toBeUndefined();
        await shutdownScanCleanupEngineClient();
        expect(existsSync(capturedSpillDir)).toBe(false);

        // B3: abort arriving after call-result on no-output plan-analysis rejects instead of returning.
        const abortB3 = new AbortController();
        installAdapterTransport({
            single: () => {
                const fake = new FakeEngineWorker((message: unknown, self) => {
                    const msg = message as IScanCleanupEngineWorkerCallMessage & { reportStagePath?: string };
                    if (msg.type === 'call' && typeof msg.reportStagePath === 'string') {
                        const reportJson = JSON.stringify({ pageMetadataJson: '{}', detailsJson: '{}', outputMetadataJsons: [] });
                        void mkdir(dirname(msg.reportStagePath), { recursive: true, mode: 0o700 })
                            .then(() => writeFile(msg.reportStagePath!, reportJson, 'utf8'))
                            .then(() => {
                                self.emit('message', {
                                    type: 'call-result',
                                    callId: msg.callId,
                                    ok: true,
                                    result: {
                                        variant: 'single',
                                        moduleSha256: expectedSha256,
                                        pageMetadataJson: '',
                                        detailsJson: '',
                                        outputs: [],
                                        linearMemoryBytes: 64 * 1024,
                                        timings: { totalMs: 1, ioReadMs: 0, wasmRunMs: 1, ioWriteMs: 0 },
                                        reportFile: { path: msg.reportStagePath!, bytesWritten: Buffer.byteLength(reportJson, 'utf8') },
                                    },
                                } satisfies TScanCleanupEngineWorkerReply);
                                // Abort immediately after reply so the signal is aborted before no-output commit returns.
                                abortB3.abort(new DOMException('aborted during report read', 'AbortError'));
                            });
                    }
                });
                queueMicrotask(() => {
                    fake.emit('message', {
                        type: 'ready',
                        moduleSha256: expectedSha256,
                        linearMemoryBytes: 64 * 1024,
                    } satisfies TScanCleanupEngineWorkerReply);
                });
                return fake as unknown as Worker;
            },
        });
        await broker.run(
            {
                ownerId: 'test:b3-plan-abort',
                kind: 'ocr-preprocess',
                priority: 'user',
                memoryAdmissionTimeoutMs: null,
                resources: { cpuTokens: 1, estimatedResidentBytes: 64 * MIB, nativeProcesses: 0, ioWeight: 1 },
            },
            async (brokerRun) =>
                withScanCleanupEngineSession(brokerRun, async (sessionRun) => {
                    await expect(
                        runScanCleanupEngineCall(
                            {
                                operation: 'plan-analysis',
                                planesMode: 'raw',
                                requestJson: '{}',
                                attachments: [{ role: 'input', path: inputPath }],
                            },
                            { brokerRun: sessionRun, cpuTokens: 1, exclusivePage: false, signal: abortB3.signal },
                        ),
                    ).rejects.toSatisfy((err: unknown) => isAbortError(err));
                }),
        );

        // B4: shutdownScanCleanupEngineClient() during spill preparation prevents opening any lane after shutdown.
        let openedAfterShutdown = 0;
        setScanCleanupEngineLaneOpenerForTests(() => {
            openedAfterShutdown += 1;
            throw new Error('lane must not open after shutdown');
        });
        const b4Signal = new AbortController().signal;
        await broker.run(
            {
                ownerId: 'test:b4-shutdown-race',
                kind: 'ocr-preprocess',
                priority: 'user',
                memoryAdmissionTimeoutMs: null,
                resources: { cpuTokens: 1, estimatedResidentBytes: 64 * MIB, nativeProcesses: 0, ioWeight: 1 },
            },
            async (brokerRun) => {
                const callPromise = runScanCleanupEngineCall(
                    {
                        operation: 'plan-analysis',
                        planesMode: 'raw',
                        requestJson: JSON.stringify({ pad: 'z'.repeat(SCAN_CLEANUP_ENGINE_IPC_INLINE_JSON_MAX_CHARS + 16) }),
                        attachments: [{ role: 'input', path: inputPath }],
                    },
                    { brokerRun, cpuTokens: 1, exclusivePage: false, signal: b4Signal },
                );
                await shutdownScanCleanupEngineClient();
                await expect(callPromise).rejects.toMatchObject({ code: 'ENGINE_UNAVAILABLE' });
            },
        );
        expect(openedAfterShutdown).toBe(0);
    });

    it('creates the PID-owned IPC spill root lazily only when a call spills and reuses it across spilled calls', async () => {
        const dir = await makeTempDir();
        const inputPath = join(dir, 'inline.ppm');
        await writeFile(inputPath, createSyntheticTextPpm(32, 32));
        const identity = await getScanCleanupEngineIdentity();
        expect(identity).not.toBeNull();
        const expectedSha256 = identity!.modules.single;

        const observedSpillDirs: string[] = [];
        installAdapterTransport({
            single: () => {
                const fake = new FakeEngineWorker((rawMessage, self) => {
                    const msg = rawMessage as IScanCleanupEngineWorkerCallMessage & { reportStagePath?: string };
                    if (msg.type === 'call') {
                        if (typeof msg.reportStagePath === 'string') {
                            observedSpillDirs.push(dirname(msg.reportStagePath));
                        }
                        self.emit('message', {
                            type: 'call-result',
                            callId: msg.callId,
                            ok: true,
                            result: {
                                variant: 'single',
                                moduleSha256: expectedSha256,
                                pageMetadataJson: '{"ok":true}',
                                detailsJson: '{}',
                                outputs: [],
                                linearMemoryBytes: 8 * MIB,
                                timings: { totalMs: 1, ioReadMs: 0, wasmRunMs: 1, ioWriteMs: 0 },
                            },
                        } satisfies TScanCleanupEngineWorkerReply);
                    }
                });
                queueMicrotask(() => {
                    fake.emit('message', {
                        type: 'ready',
                        moduleSha256: expectedSha256,
                        linearMemoryBytes: 8 * MIB,
                    } satisfies TScanCleanupEngineWorkerReply);
                });
                return fake as unknown as Worker;
            },
        });

        await shutdownScanCleanupEngineClient();
        const appTempDir = getAppTempDir();
        const listPidIpcDirs = async () =>
            (await readdir(appTempDir).catch(() => [])).filter((name) => name.startsWith(`${SCAN_CLEANUP_IPC_PREFIX}${process.pid}-`));

        const beforeDirs = await listPidIpcDirs();
        const broker = createTestBroker();
        await broker.run(
            {
                ownerId: 'test:lazy-ipc-spill',
                kind: 'scan-cleanup',
                priority: 'user',
                memoryAdmissionTimeoutMs: null,
                resources: { cpuTokens: 1, estimatedResidentBytes: 128 * MIB, nativeProcesses: 0, ioWeight: 1 },
            },
            async (brokerRun) =>
                withScanCleanupEngineSession(brokerRun, async (sessionRun) => {
                    // Two inline calls must create ZERO IPC spill directories on disk.
                    for (let i = 0; i < 2; i += 1) {
                        await runScanCleanupEngineCall(
                            {
                                operation: 'plan-analysis',
                                requestJson: JSON.stringify({ inline: i }),
                                attachments: [{ role: 'input', path: inputPath }],
                            },
                            { brokerRun: sessionRun, cpuTokens: 1, exclusivePage: false, signal: new AbortController().signal },
                        );
                    }
                    expect(await listPidIpcDirs()).toEqual(beforeDirs);

                    // Oversized requests lazily create ONE private 0o700 PID-owned root and reuse it.
                    const largeJson = JSON.stringify({ pad: 'a'.repeat(SCAN_CLEANUP_ENGINE_IPC_INLINE_JSON_MAX_CHARS + 64) });
                    await runScanCleanupEngineCall(
                        { operation: 'plan-analysis', requestJson: largeJson },
                        { brokerRun: sessionRun, cpuTokens: 1, exclusivePage: false, signal: new AbortController().signal },
                    );
                    const dirsAfterFirstSpill = await listPidIpcDirs();
                    expect(dirsAfterFirstSpill.length).toBe(beforeDirs.length + 1);
                    const spillRoot = observedSpillDirs.at(-1)!;
                    expect(existsSync(spillRoot)).toBe(true);
                    if (process.platform !== 'win32') {
                        const rootStat = await stat(spillRoot);
                        expect(rootStat.mode & 0o777).toBe(0o700);
                    }
                    // Per-call spill file was unlinked on clean completion, leaving root empty.
                    expect(await readdir(spillRoot)).toEqual([]);

                    await runScanCleanupEngineCall(
                        { operation: 'plan-analysis', requestJson: largeJson },
                        { brokerRun: sessionRun, cpuTokens: 1, exclusivePage: false, signal: new AbortController().signal },
                    );
                    // Same PID-owned spill root reused across calls (no second directory created).
                    expect(observedSpillDirs.at(-1)).toBe(spillRoot);
                    expect(await listPidIpcDirs()).toEqual(dirsAfterFirstSpill);
                    expect(await readdir(spillRoot)).toEqual([]);
                }),
        );

        const spillRoot = observedSpillDirs.at(-1)!;
        await shutdownScanCleanupEngineClient();
        expect(existsSync(spillRoot)).toBe(false);
    });

    it('recycles grown WASM workers based on headroom, outliers, memory pressure, and phase boundaries while accounting for retained memory in the broker', async () => {
        const grownBytes = 530 * MIB;
        const outlierBytes = SCAN_CLEANUP_ENGINE_WARM_OUTLIER_LINEAR_MEMORY_BYTES + 128 * MIB;

        // 1. Pure decision matrix across 4 GiB / 2 GiB / 16 GiB headroom, outlier, pressure, and phase boundary.
        expect(
            decideScanCleanupEngineWorkerRecycling({
                linearMemoryBytes: grownBytes,
                inSession: true,
                faulted: false,
                hasMoreWorkInChunk: true,
                underMemoryPressure: false,
                systemMemoryInfo: { totalBytes: 4 * GIB, availableBytes: 1800 * MIB, freeBytes: 1800 * MIB },
            }),
        ).toMatchObject({ recycle: false, reason: 'keep-warm' });

        expect(
            decideScanCleanupEngineWorkerRecycling({
                linearMemoryBytes: grownBytes,
                inSession: true,
                faulted: false,
                hasMoreWorkInChunk: true,
                underMemoryPressure: false,
                systemMemoryInfo: { totalBytes: 4 * GIB, availableBytes: 900 * MIB, freeBytes: 900 * MIB },
            }),
        ).toMatchObject({ recycle: true, reason: 'insufficient-headroom' });

        expect(
            decideScanCleanupEngineWorkerRecycling({
                linearMemoryBytes: outlierBytes,
                inSession: true,
                faulted: false,
                hasMoreWorkInChunk: true,
                underMemoryPressure: false,
                systemMemoryInfo: { totalBytes: 16 * GIB, availableBytes: 10 * GIB, freeBytes: 10 * GIB },
            }),
        ).toMatchObject({ recycle: true, reason: 'outlier' });

        expect(
            decideScanCleanupEngineWorkerRecycling({
                linearMemoryBytes: grownBytes,
                inSession: true,
                faulted: false,
                hasMoreWorkInChunk: false,
                underMemoryPressure: false,
                systemMemoryInfo: { totalBytes: 16 * GIB, availableBytes: 10 * GIB, freeBytes: 10 * GIB },
            }),
        ).toMatchObject({ recycle: true, reason: 'no-more-work' });

        expect(
            decideScanCleanupEngineWorkerRecycling({
                linearMemoryBytes: grownBytes,
                inSession: true,
                faulted: false,
                hasMoreWorkInChunk: true,
                atPhaseBoundary: true,
                underMemoryPressure: false,
                systemMemoryInfo: { totalBytes: 16 * GIB, availableBytes: 10 * GIB, freeBytes: 10 * GIB },
            }),
        ).toMatchObject({ recycle: true, reason: 'phase-boundary' });

        expect(
            decideScanCleanupEngineWorkerRecycling({
                linearMemoryBytes: 128 * MIB,
                inSession: true,
                faulted: false,
                hasMoreWorkInChunk: true,
                underMemoryPressure: true,
                systemMemoryInfo: { totalBytes: 16 * GIB, availableBytes: 10 * GIB, freeBytes: 10 * GIB },
            }),
        ).toMatchObject({ recycle: true, reason: 'memory-pressure' });

        expect(
            decideScanCleanupEngineWorkerRecycling({
                linearMemoryBytes: grownBytes,
                inSession: true,
                faulted: false,
                hasMoreWorkInChunk: true,
                underMemoryPressure: false,
                systemMemoryInfo: null,
            }),
        ).toMatchObject({ recycle: true, reason: 'unknown-headroom' });

        // 2. End-to-end warm reuse within chunk, broker parked-memory accounting, phase-boundary retirement,
        //    low-headroom retirement, outlier retirement, and broker memory-pressure eviction.
        const identity = await getScanCleanupEngineIdentity();
        expect(identity).not.toBeNull();
        const expectedSha256 = identity!.modules.single;
        let reportedLinearMemoryBytes = grownBytes;
        installAdapterTransport({
            single: () => {
                const fake = new FakeEngineWorker((rawMessage, self) => {
                    const msg = rawMessage as IScanCleanupEngineWorkerCallMessage;
                    if (msg.type === 'call') {
                        self.emit('message', {
                            type: 'call-result',
                            callId: msg.callId,
                            ok: true,
                            result: {
                                variant: 'single',
                                moduleSha256: expectedSha256,
                                pageMetadataJson: '{"ok":true}',
                                detailsJson: '{}',
                                outputs: [],
                                linearMemoryBytes: reportedLinearMemoryBytes,
                                timings: { totalMs: 1, ioReadMs: 0, wasmRunMs: 1, ioWriteMs: 0 },
                            },
                        } satisfies TScanCleanupEngineWorkerReply);
                    }
                });
                queueMicrotask(() => {
                    fake.emit('message', {
                        type: 'ready',
                        moduleSha256: expectedSha256,
                        linearMemoryBytes: 16 * MIB,
                    } satisfies TScanCleanupEngineWorkerReply);
                });
                return fake as unknown as Worker;
            },
        });

        setScanCleanupEngineSystemMemoryInfoReaderForTests(() => ({
            totalBytes: 4 * GIB,
            availableBytes: 2 * GIB,
            freeBytes: 2 * GIB,
        }));
        resetScanCleanupEngineStatsForTests();
        const broker = new JobBroker({
            cpuTokens: 4,
            estimatedResidentBytes: 2 * GIB,
            nativeProcesses: 2,
            ioWeight: 4,
        });

        await broker.run(
            {
                ownerId: 'test:headroom-warm-reuse',
                kind: 'scan-cleanup',
                priority: 'user',
                memoryAdmissionTimeoutMs: null,
                resources: { cpuTokens: 1, estimatedResidentBytes: 1 * GIB, nativeProcesses: 0, ioWeight: 1 },
            },
            async (brokerRun) =>
                withScanCleanupEngineSession(brokerRun, async (sessionRun) => {
                    // Page 1 grows to 530 MiB with ample headroom and more pages in chunk -> stays warm & attached in broker.
                    await runScanCleanupEngineCall(
                        { operation: 'plan-analysis', requestJson: '{}' },
                        {
                            brokerRun: sessionRun,
                            cpuTokens: 1,
                            exclusivePage: false,
                            signal: new AbortController().signal,
                            hasMoreWorkInChunk: () => true,
                        },
                    );
                    expect(getScanCleanupEngineStatsForTests().totalWorkersSpawned).toBe(1);
                    expect(getScanCleanupEngineStatsForTests().liveWorkers).toBe(1);
                    expect(broker.getSnapshot().parked.attachedBytes).toBe(grownBytes);

                    // Page 2 reuses the exact warm 530 MiB worker (no respawn!).
                    await runScanCleanupEngineCall(
                        { operation: 'plan-analysis', requestJson: '{}' },
                        {
                            brokerRun: sessionRun,
                            cpuTokens: 1,
                            exclusivePage: false,
                            signal: new AbortController().signal,
                            hasMoreWorkInChunk: () => true,
                        },
                    );
                    expect(getScanCleanupEngineStatsForTests().totalWorkersSpawned).toBe(1);
                    expect(getScanCleanupEngineStatsForTests().totalWorkersRecycled).toBe(0);

                    // Explicit phase boundary before PDF.js raster production retires the grown worker and frees broker accounting.
                    await releaseScanCleanupEngineLeaseWorkers(sessionRun, { grownOnly: true });
                    expect(getScanCleanupEngineStatsForTests().liveWorkers).toBe(0);
                    expect(broker.getSnapshot().parked.tokens).toBe(0);

                    // Tight headroom on a 4 GiB host recycles the 530 MiB worker immediately.
                    setScanCleanupEngineSystemMemoryInfoReaderForTests(() => ({
                        totalBytes: 4 * GIB,
                        availableBytes: 800 * MIB,
                        freeBytes: 800 * MIB,
                    }));
                    await runScanCleanupEngineCall(
                        { operation: 'plan-analysis', requestJson: '{}' },
                        {
                            brokerRun: sessionRun,
                            cpuTokens: 1,
                            exclusivePage: false,
                            signal: new AbortController().signal,
                            hasMoreWorkInChunk: () => true,
                        },
                    );
                    expect(getScanCleanupEngineStatsForTests().liveWorkers).toBe(0);
                    expect(getScanCleanupEngineStatsForTests().totalWorkersRecycled).toBe(1);

                    // Extreme outlier (>1 GiB) recycles immediately even with 10 GiB available.
                    setScanCleanupEngineSystemMemoryInfoReaderForTests(() => ({
                        totalBytes: 16 * GIB,
                        availableBytes: 10 * GIB,
                        freeBytes: 10 * GIB,
                    }));
                    reportedLinearMemoryBytes = outlierBytes;
                    await runScanCleanupEngineCall(
                        { operation: 'plan-analysis', requestJson: '{}' },
                        {
                            brokerRun: sessionRun,
                            cpuTokens: 1,
                            exclusivePage: false,
                            signal: new AbortController().signal,
                            hasMoreWorkInChunk: () => true,
                        },
                    );
                    expect(getScanCleanupEngineStatsForTests().liveWorkers).toBe(0);
                    expect(getScanCleanupEngineStatsForTests().totalWorkersRecycled).toBe(2);

                    // Broker memory pressure (competing job waiting on memory) evicts idle warm workers.
                    reportedLinearMemoryBytes = grownBytes;
                    await runScanCleanupEngineCall(
                        { operation: 'plan-analysis', requestJson: '{}' },
                        {
                            brokerRun: sessionRun,
                            cpuTokens: 1,
                            exclusivePage: false,
                            signal: new AbortController().signal,
                            hasMoreWorkInChunk: () => true,
                        },
                    );
                    expect(getScanCleanupEngineStatsForTests().liveWorkers).toBe(1);
                    const pressureAbort = new AbortController();
                    const competing = broker
                        .run(
                            {
                                ownerId: 'test:competing-memory-pressure',
                                kind: 'competing-heavy',
                                priority: 'user',
                                memoryAdmissionTimeoutMs: null,
                                resources: { cpuTokens: 1, estimatedResidentBytes: 1536 * MIB, nativeProcesses: 0, ioWeight: 1 },
                                signal: pressureAbort.signal,
                            },
                            async () => undefined,
                        )
                        .catch(() => undefined);
                    await vi.waitFor(() => expect(getScanCleanupEngineStatsForTests().liveWorkers).toBe(0));
                    pressureAbort.abort();
                    await competing;
                }),
        );
        expect(broker.getSnapshot().active).toBe(0);
        expect(broker.getSnapshot().parked.tokens).toBe(0);
    });

    it('holds the lease slot during idle memory-pressure eviction until worker exit proof settles and joins active spill cleanup on shutdown', async () => {
        const identity = await getScanCleanupEngineIdentity();
        expect(identity).not.toBeNull();
        const expectedSha256 = identity!.modules.single;
        const broker = new JobBroker({
            cpuTokens: 2,
            estimatedResidentBytes: 2048 * MIB,
            nativeProcesses: 2,
            ioWeight: 4,
        });
        setScanCleanupEngineSystemMemoryInfoReaderForTests(() => ({
            totalBytes: 16 * GIB,
            availableBytes: 10 * GIB,
            freeBytes: 10 * GIB,
        }));
        resetScanCleanupEngineStatsForTests();

        const firstExitGate = Promise.withResolvers<void>();
        const firstTerminateStarted = Promise.withResolvers<void>();
        const secondExitGate = Promise.withResolvers<void>();
        const secondTerminateStarted = Promise.withResolvers<void>();
        let workerIndex = 0;
        installAdapterTransport({
            single: () => {
                const idx = ++workerIndex;
                const fake = new FakeEngineWorker(
                    (rawMessage, self) => {
                        const msg = rawMessage as IScanCleanupEngineWorkerCallMessage;
                        if (msg.type !== 'call') {
                            return;
                        }
                        self.emit('message', {
                            type: 'call-result',
                            callId: msg.callId,
                            ok: true,
                            result: {
                                variant: 'single',
                                moduleSha256: expectedSha256,
                                pageMetadataJson: '{}',
                                detailsJson: '{}',
                                outputs: [],
                                linearMemoryBytes: 530 * MIB,
                                timings: { totalMs: 1, ioReadMs: 0, wasmRunMs: 1, ioWriteMs: 0 },
                            },
                        } satisfies TScanCleanupEngineWorkerReply);
                    },
                    idx === 1
                        ? async (self) => {
                              firstTerminateStarted.resolve();
                              await firstExitGate.promise;
                              self.emit('exit', 0);
                              return 0;
                          }
                        : idx === 2
                          ? async (self) => {
                                secondTerminateStarted.resolve();
                                await secondExitGate.promise;
                                self.emit('exit', 0);
                                return 0;
                            }
                          : undefined,
                );
                queueMicrotask(() => {
                    fake.emit('message', {
                        type: 'ready',
                        moduleSha256: expectedSha256,
                        linearMemoryBytes: 64 * 1024,
                    } satisfies TScanCleanupEngineWorkerReply);
                });
                return fake as unknown as Worker;
            },
        });

        await broker.run(
            {
                ownerId: 'test:idle-eviction-slot-hold',
                kind: 'scan-cleanup',
                priority: 'user',
                memoryAdmissionTimeoutMs: null,
                resources: { cpuTokens: 1, estimatedResidentBytes: 1024 * MIB, nativeProcesses: 0, ioWeight: 1 },
            },
            async (brokerRun) =>
                withScanCleanupEngineSession(brokerRun, async (sessionRun) => {
                    await runScanCleanupEngineCall(
                        { operation: 'plan-analysis', requestJson: '{}' },
                        { brokerRun: sessionRun, cpuTokens: 1, exclusivePage: false, signal: new AbortController().signal },
                    );
                    expect(workerIndex).toBe(1);

                    // Case 1: Broker memory pressure begins BEFORE next call acquires its slot.
                    const pressureAbort = new AbortController();
                    const competing = broker
                        .run(
                            {
                                ownerId: 'test:competing-slot-hold',
                                kind: 'competing-heavy',
                                priority: 'user',
                                memoryAdmissionTimeoutMs: null,
                                resources: { cpuTokens: 1, estimatedResidentBytes: 1536 * MIB, nativeProcesses: 0, ioWeight: 1 },
                                signal: pressureAbort.signal,
                            },
                            async () => undefined,
                        )
                        .catch(() => undefined);
                    await firstTerminateStarted.promise;
                    pressureAbort.abort();
                    await competing;

                    const nextCall = runScanCleanupEngineCall(
                        { operation: 'plan-analysis', requestJson: '{}' },
                        { brokerRun: sessionRun, cpuTokens: 1, exclusivePage: false, signal: new AbortController().signal },
                    );
                    await new Promise<void>((resolve) => setImmediate(resolve));
                    await new Promise<void>((resolve) => setImmediate(resolve));
                    expect(workerIndex).toBe(1);

                    firstExitGate.resolve();
                    await nextCall;
                    expect(workerIndex).toBe(2);

                    // Case 2: Next call acquires its slot FIRST while worker #2 is idle, then broker
                    // memory pressure arrives during preflight checks before replacement lane startup.
                    const pressureAbort2 = new AbortController();
                    let competing2: Promise<unknown> = Promise.resolve();
                    const preflightCall = runScanCleanupEngineCall(
                        { operation: 'plan-analysis', requestJson: '{}' },
                        {
                            brokerRun: sessionRun,
                            cpuTokens: 1,
                            exclusivePage: false,
                            signal: new AbortController().signal,
                            onSlotAdmitted: () => {
                                competing2 = broker
                                    .run(
                                        {
                                            ownerId: 'test:competing-preflight-eviction',
                                            kind: 'competing-heavy',
                                            priority: 'user',
                                            memoryAdmissionTimeoutMs: null,
                                            resources: {
                                                cpuTokens: 1,
                                                estimatedResidentBytes: 1536 * MIB,
                                                nativeProcesses: 0,
                                                ioWeight: 1,
                                            },
                                            signal: pressureAbort2.signal,
                                        },
                                        async () => undefined,
                                    )
                                    .catch(() => undefined);
                            },
                        },
                    );
                    await secondTerminateStarted.promise;
                    pressureAbort2.abort();
                    await competing2;
                    await new Promise<void>((resolve) => setImmediate(resolve));
                    await new Promise<void>((resolve) => setImmediate(resolve));
                    expect(workerIndex).toBe(2);

                    secondExitGate.resolve();
                    await preflightCall;
                    expect(workerIndex).toBe(3);
                }),
        );

        // Also verify shutdown joins active spilled call cleanup when exit is proven normally.
        const dir = await makeTempDir();
        const inputPath = join(dir, 'shutdown-spill.ppm');
        await writeFile(inputPath, createSyntheticTextPpm(16, 16));
        const callDispatched = Promise.withResolvers<void>();
        let capturedSpillDir = '';
        let capturedRequestPath = '';
        installAdapterTransport({
            single: () => {
                const fake = new FakeEngineWorker((rawMessage) => {
                    const msg = rawMessage as IScanCleanupEngineWorkerCallMessage & { reportStagePath?: string };
                    if (msg.type === 'call' && typeof msg.reportStagePath === 'string') {
                        capturedSpillDir = dirname(msg.reportStagePath);
                        capturedRequestPath = msg.requestJsonPath ?? '';
                        callDispatched.resolve();
                    }
                });
                queueMicrotask(() => {
                    fake.emit('message', {
                        type: 'ready',
                        moduleSha256: expectedSha256,
                        linearMemoryBytes: 64 * 1024,
                    } satisfies TScanCleanupEngineWorkerReply);
                });
                return fake as unknown as Worker;
            },
        });
        await broker.run(
            {
                ownerId: 'test:shutdown-active-spill',
                kind: 'ocr-preprocess',
                priority: 'user',
                memoryAdmissionTimeoutMs: null,
                resources: { cpuTokens: 1, estimatedResidentBytes: 64 * MIB, nativeProcesses: 0, ioWeight: 1 },
            },
            async (brokerRun) => {
                const callPromise = runScanCleanupEngineCall(
                    {
                        operation: 'plan-analysis',
                        planesMode: 'raw',
                        requestJson: JSON.stringify({ pad: 's'.repeat(SCAN_CLEANUP_ENGINE_IPC_INLINE_JSON_MAX_CHARS + 16) }),
                        attachments: [{ role: 'input', path: inputPath }],
                    },
                    { brokerRun, cpuTokens: 1, exclusivePage: false, signal: new AbortController().signal },
                );
                await callDispatched.promise;
                expect(existsSync(capturedSpillDir)).toBe(true);
                expect(existsSync(capturedRequestPath)).toBe(true);
                await shutdownScanCleanupEngineClient();
                expect(existsSync(capturedRequestPath)).toBe(false);
                expect(existsSync(capturedSpillDir)).toBe(false);
                await expect(callPromise).rejects.toThrow();
            },
        );
    });

    it('derives warm-pool idle TTL from physical RAM retention bands without widening >8 GiB hosts', () => {
        const GIB = 1024 ** 3;
        expect(resolveScanCleanupWarmPoolIdleTtlMs(2 * GIB)).toBe(5_000);
        expect(resolveScanCleanupWarmPoolIdleTtlMs(4 * GIB)).toBe(10_000);
        expect(resolveScanCleanupWarmPoolIdleTtlMs(8 * GIB)).toBe(10_000);
        expect(resolveScanCleanupWarmPoolIdleTtlMs(16 * GIB)).toBe(30_000);
        expect(resolveScanCleanupWarmPoolIdleTtlMs(0)).toBe(30_000);
    });
});
