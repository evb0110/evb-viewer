import { createHash } from 'node:crypto';
import { EventEmitter } from 'node:events';
import { existsSync } from 'node:fs';
import { mkdir, mkdtemp, readdir, readFile, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { dirname, join } from 'node:path';
import { Worker } from 'node:worker_threads';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { createOcrScanCleanupOptions } from '@contracts/scan-cleanup/ocrPreprocessing';
import { WORKER_BUNDLES_BY_ID } from '@electron-worker-bundles/electronWorkerBundles.js';
import {
    estimateScanCleanupEnginePageResidentBytes,
    resolveScanCleanupEngineLayeredRenderResources,
    resolveScanCleanupEngineOcrPreprocessResources,
    SCAN_CLEANUP_ENGINE_MAX_THREADS,
    SCAN_CLEANUP_ENGINE_THREAD_RESIDENT_BYTES,
    SCAN_CLEANUP_FINAL_LAYERED_BASE_RESIDENT_BYTES,
    SCAN_CLEANUP_FINAL_LAYERED_BYTES_PER_PIXEL,
    SCAN_CLEANUP_OCR_PREPROCESS_BASE_RESIDENT_BYTES,
    SCAN_CLEANUP_OCR_PREPROCESS_BYTES_PER_PIXEL,
} from '@electron/features/scan-cleanup/engine/scanCleanupEngineBudget';
import {
    getScanCleanupEngineStatsForTests,
    resetScanCleanupEngineStatsForTests,
    runScanCleanupEngineCall,
    selectScanCleanupEngineVariant,
    setScanCleanupEngineLaneOpenerForTests,
    setScanCleanupEngineThreadsTestOptionsForTests,
    shutdownScanCleanupEngineClient,
    withScanCleanupEngineSession,
} from '@electron/features/scan-cleanup/engine/scanCleanupEngineClient';
import {
    createScanCleanupEngineHostAdapter,
    type IScanCleanupEngineHostAdapterOptions,
} from '@electron/features/scan-cleanup/engine/scanCleanupEngineHostAdapter';
import {
    clearScanCleanupEngineIdentityCacheForTests,
    getScanCleanupEngineIdentity,
    getScanCleanupEngineIdentitySync,
    resolveScanCleanupThreadsWasmPath,
    SCAN_CLEANUP_ENGINE_RUNNER_REVISION,
    setScanCleanupEngineThreadsWasmPathOverrideForTests,
    setScanCleanupEngineWasmPathOverrideForTests,
} from '@electron/features/scan-cleanup/engine/scanCleanupEngineModule';
import {
    createScanCleanupEnginePartialPath,
    isScanCleanupEngineError,
    type IScanCleanupEngineThreadsControllerWorkerData,
    type IScanCleanupEngineThreadWorkerData,
    type IScanCleanupEngineWorkerCallMessage,
    type TScanCleanupEngineThreadsControllerReply,
    type TScanCleanupEngineThreadWorkerReply,
} from '@electron/features/scan-cleanup/engine/scanCleanupEngineProtocol';
import { JobBroker } from '@electron/resources/jobBroker';
import {
    createDesktopEngineHostController,
    type IDesktopEngineHostController,
    type IDesktopEngineUtilityProcess,
} from '@electron/utils/desktopEngineHostClient';
import {
    decodeDesktopEngineHostEvent,
    decodeDesktopEngineHostRequest,
    serializeDesktopEngineError,
    type IDesktopEngineGroupAdapter,
    type IDesktopEngineGroupLaneInstance,
    type TDesktopEngineHostEvent,
} from '@electron/utils/desktopEngineHostProtocol';
import { getUnprovenNativeTerminationDetail } from '@electron/utils/nativeTerminationProof';

const MIB = 1024 * 1024;
const GIB = 1024 * MIB;

class FakeWorker extends EventEmitter {
    public readonly postedMessages: unknown[] = [];
    public terminateCalls = 0;
    private readonly onPost: (message: unknown, worker: FakeWorker) => void;
    private readonly onTerminate: (worker: FakeWorker) => Promise<number>;

    public constructor(
        onPost: (message: unknown, worker: FakeWorker) => void = () => undefined,
        onTerminate: (worker: FakeWorker) => Promise<number> = async (self) => {
            self.emit('exit', 1);
            return 1;
        },
    ) {
        super();
        this.onPost = onPost;
        this.onTerminate = onTerminate;
    }

    public postMessage(message: unknown): void {
        this.postedMessages.push(message);
        this.onPost(message, this);
    }

    public terminate(): Promise<number> {
        this.terminateCalls += 1;
        return this.onTerminate(this);
    }
}

class InProcessScanCleanupUtilityChild extends EventEmitter implements IDesktopEngineUtilityProcess {
    readonly pid = 42_000;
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
                void Promise.allSettled(pending).finally(() => this.finishExit(0));
                return;
            }
        }
    }

    finishExit(code: number): void {
        if (this.exited) {
            return;
        }
        this.exited = true;
        this.lanes.clear();
        this.emit('exit', code);
    }

    kill(): boolean {
        const pending = Array.from(this.lanes.values(), (entry) => entry.controller.terminate());
        void Promise.allSettled(pending).finally(() => this.finishExit(15));
        return true;
    }
}

function createSyntheticTextPpm(width: number, height: number, spread = false): Buffer {
    const header = Buffer.from(`P6\n${width} ${height}\n255\n`, 'ascii');
    const rowStride = width * 3;
    const pixels = Buffer.alloc(height * rowStride, 245);
    const makeRow = (ranges: Array<[number, number]>, gutter?: [number, number]) => {
        const row = Buffer.alloc(rowStride, 245);
        for (const [xStart, xEnd] of ranges) {
            for (let x = xStart; x < xEnd; x += 1) {
                if (x % 11 < 6) {
                    const offset = x * 3;
                    row[offset] = 22;
                    row[offset + 1] = 22;
                    row[offset + 2] = 22;
                }
            }
        }
        if (gutter) {
            row.fill(190, gutter[0] * 3, gutter[1] * 3);
        }
        return row;
    };
    const gutter: [number, number] | undefined = spread ? [Math.floor(width * 0.48), Math.floor(width * 0.52)] : undefined;
    const textRow = spread
        ? makeRow(
              [
                  [Math.floor(width * 0.08), Math.floor(width * 0.44)],
                  [Math.floor(width * 0.56), Math.floor(width * 0.92)],
              ],
              gutter,
          )
        : makeRow([[Math.floor(width * 0.1), Math.floor(width * 0.9)]]);
    const blankRow = gutter ? makeRow([], gutter) : null;
    const yMin = Math.floor(height * 0.14);
    const yMax = Math.floor(height * 0.86);
    for (let y = 0; y < height; y += 1) {
        const isTextBand = y >= yMin && y < yMax && y % 26 >= 4 && y % 26 <= 13;
        if (isTextBand) {
            textRow.copy(pixels, y * rowStride);
        } else if (blankRow) {
            blankRow.copy(pixels, y * rowStride);
        }
    }
    return Buffer.concat([header, pixels]);
}

function createTestBroker(cpuTokens = 6) {
    return new JobBroker({
        cpuTokens,
        estimatedResidentBytes: 8 * GIB,
        nativeProcesses: 2,
        ioWeight: 4,
    });
}

function sha256(bytes: Uint8Array): string {
    return createHash('sha256').update(bytes).digest('hex');
}

describe('scan-cleanup Wasm engine Rayon Host B (P2-12)', () => {
    const tempDirs: string[] = [];
    const activeControllers: IDesktopEngineHostController[] = [];

    function installAdapterTransport(adapterOptions: IScanCleanupEngineHostAdapterOptions = {}) {
        const adapter = createScanCleanupEngineHostAdapter(adapterOptions);
        const bundleDir = join(process.cwd(), 'dist-electron');
        const controller = createDesktopEngineHostController({
            family: 'scan-cleanup',
            hostPath: join(bundleDir, WORKER_BUNDLES_BY_ID['desktop-engine-host'].fileName),
            fork() {
                const child = new InProcessScanCleanupUtilityChild(adapter, bundleDir);
                queueMicrotask(() => child.emit('spawn'));
                return child;
            },
        });
        activeControllers.push(controller);
        setScanCleanupEngineLaneOpenerForTests((start, options) => controller.openLane(start, options));
        return controller;
    }

    async function makeTempDir() {
        const dir = await mkdtemp(join(tmpdir(), 'evb-scan-cleanup-host-b-'));
        tempDirs.push(dir);
        return dir;
    }

    beforeEach(() => {
        installAdapterTransport();
        setScanCleanupEngineThreadsTestOptionsForTests(null);
        setScanCleanupEngineWasmPathOverrideForTests(undefined);
        setScanCleanupEngineThreadsWasmPathOverrideForTests(undefined);
        clearScanCleanupEngineIdentityCacheForTests();
        resetScanCleanupEngineStatsForTests();
    });

    afterEach(async () => {
        await shutdownScanCleanupEngineClient();
        await Promise.all(activeControllers.splice(0).map((controller) => controller.shutdown()));
        setScanCleanupEngineLaneOpenerForTests(null);
        setScanCleanupEngineThreadsTestOptionsForTests(null);
        setScanCleanupEngineWasmPathOverrideForTests(undefined);
        setScanCleanupEngineThreadsWasmPathOverrideForTests(undefined);
        clearScanCleanupEngineIdentityCacheForTests();
        await Promise.all(tempDirs.splice(0).map((dir) => rm(dir, { recursive: true, force: true })));
    });

    it('implements the exact D04 selection rule with a 4-thread cap and K7 memory/CPU charges', () => {
        expect(SCAN_CLEANUP_ENGINE_MAX_THREADS).toBe(4);
        expect(SCAN_CLEANUP_ENGINE_THREAD_RESIDENT_BYTES).toBe(32 * MIB);

        expect(selectScanCleanupEngineVariant({ exclusivePage: true, cpuTokens: 1 })).toEqual({ variant: 'single', threads: 1 });
        expect(selectScanCleanupEngineVariant({ exclusivePage: true, cpuTokens: 2 })).toEqual({ variant: 'threads', threads: 2 });
        expect(selectScanCleanupEngineVariant({ exclusivePage: true, cpuTokens: 3 })).toEqual({ variant: 'threads', threads: 3 });
        expect(selectScanCleanupEngineVariant({ exclusivePage: true, cpuTokens: 4 })).toEqual({ variant: 'threads', threads: 4 });
        expect(selectScanCleanupEngineVariant({ exclusivePage: true, cpuTokens: 16 })).toEqual({ variant: 'threads', threads: 4 });
        expect(selectScanCleanupEngineVariant({ exclusivePage: false, cpuTokens: 4 })).toEqual({ variant: 'single', threads: 1 });
        expect(selectScanCleanupEngineVariant({ exclusivePage: false, cpuTokens: 16 })).toEqual({ variant: 'single', threads: 1 });
        expect(selectScanCleanupEngineVariant({ exclusivePage: true, cpuTokens: Number.NaN })).toEqual({ variant: 'single', threads: 1 });

        const capacity = {
            cpuTokens: 8,
            estimatedResidentBytes: 16 * GIB,
            nativeProcesses: 4,
            ioWeight: 4,
        };
        const pixels = 10_000_000;
        // Host A (1 thread): no per-thread overhead.
        expect(resolveScanCleanupEngineOcrPreprocessResources({ pixelCount: pixels, mode: 'clean', cleanupThreads: 1, capacity })).toEqual({
            cpuTokens: 1,
            estimatedResidentBytes:
                SCAN_CLEANUP_OCR_PREPROCESS_BASE_RESIDENT_BYTES + pixels * SCAN_CLEANUP_OCR_PREPROCESS_BYTES_PER_PIXEL.clean,
            nativeProcesses: 0,
            ioWeight: 1,
        });
        // Host B (4 threads): Host A + 32 MiB * 4, capped at 4 threads even if 8 requested.
        expect(resolveScanCleanupEngineOcrPreprocessResources({ pixelCount: pixels, mode: 'clean', cleanupThreads: 8, capacity })).toEqual({
            cpuTokens: 4,
            estimatedResidentBytes:
                SCAN_CLEANUP_OCR_PREPROCESS_BASE_RESIDENT_BYTES + pixels * SCAN_CLEANUP_OCR_PREPROCESS_BYTES_PER_PIXEL.clean + 4 * 32 * MIB,
            nativeProcesses: 0,
            ioWeight: 1,
        });
        // Host B layered final render (3 threads): Host A + 32 MiB * 3.
        expect(resolveScanCleanupEngineLayeredRenderResources({ pixelCount: pixels, threads: 3, capacity })).toEqual({
            cpuTokens: 3,
            estimatedResidentBytes:
                SCAN_CLEANUP_FINAL_LAYERED_BASE_RESIDENT_BYTES + pixels * SCAN_CLEANUP_FINAL_LAYERED_BYTES_PER_PIXEL + 3 * 32 * MIB,
            nativeProcesses: 0,
            ioWeight: 1,
        });
    });

    it('reports the threaded WASM SHA-256 in engine identity and enforces D02 digest match on Host B', async () => {
        const threadsWasmPath = resolveScanCleanupThreadsWasmPath();
        expect(threadsWasmPath).not.toBeNull();
        const expectedThreadsDigest = sha256(await readFile(threadsWasmPath!));

        const asyncIdentity = await getScanCleanupEngineIdentity();
        const syncIdentity = getScanCleanupEngineIdentitySync();
        expect(asyncIdentity).toEqual({
            engine: 'wasm',
            modules: {
                single: expect.stringMatching(/^[\da-f]{64}$/u),
                threads: expectedThreadsDigest,
            },
            runner: SCAN_CLEANUP_ENGINE_RUNNER_REVISION,
        });
        expect(syncIdentity).toEqual(asyncIdentity);

        const dir = await makeTempDir();
        const inputPath = join(dir, 'tiny.ppm');
        await writeFile(inputPath, createSyntheticTextPpm(64, 64));

        // Controller reporting a mismatched SHA-256 must be rejected with ENGINE_UNAVAILABLE (D02).
        installAdapterTransport({
            workerFactories: {
                controller: () => {
                    const fake = new FakeWorker();
                    queueMicrotask(() => {
                        fake.emit('message', {
                            type: 'ready',
                            moduleSha256: '0'.repeat(64),
                            linearMemoryBytes: 0,
                        } satisfies TScanCleanupEngineThreadsControllerReply);
                    });
                    return fake as unknown as Worker;
                },
            },
        });

        const broker = createTestBroker();
        await broker.run(
            {
                ownerId: 'test:d02-threads',
                kind: 'ocr-preprocess',
                priority: 'user',
                memoryAdmissionTimeoutMs: null,
                resources: { cpuTokens: 4, estimatedResidentBytes: 256 * MIB, nativeProcesses: 0, ioWeight: 1 },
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
                            cpuTokens: 4,
                            exclusivePage: true,
                            signal: new AbortController().signal,
                        },
                    );
                } catch (error) {
                    thrown = error;
                }
                expect(isScanCleanupEngineError(thrown) && thrown.code === 'ENGINE_UNAVAILABLE').toBe(true);
                expect(getScanCleanupEngineStatsForTests().liveWorkers).toBe(0);
            },
        );
        expect(broker.getSnapshot().active).toBe(0);
    });

    it('K1: injected termination failure on 1 thread worker keeps broker lease and partial files even when controller and other 3 threads exit', async () => {
        const dir = await makeTempDir();
        const inputPath = join(dir, 'k1-inject.ppm');
        const outputPath = join(dir, 'k1-inject-out.pnm');
        await writeFile(inputPath, createSyntheticTextPpm(600, 800));

        let realStuckThreadWorker: Worker | null = null;
        let stuckOriginalTerminate: (() => Promise<number>) | null = null;
        let controllerExited = false;
        let cleanThreadExits = 0;

        installAdapterTransport({
            workerFactories: {
                controller: (workerPath: string, workerData: IScanCleanupEngineThreadsControllerWorkerData) => {
                    const w = new Worker(workerPath, { workerData });
                    w.once('exit', () => {
                        controllerExited = true;
                    });
                    return w;
                },
                thread: (workerPath: string, workerData: IScanCleanupEngineThreadWorkerData) => {
                    const w = new Worker(workerPath, { workerData });
                    if (workerData.threadId === 2) {
                        realStuckThreadWorker = w;
                        stuckOriginalTerminate = w.terminate.bind(w);
                        // Inject termination failure on thread worker #2 only: reject terminate() without exiting.
                        w.terminate = async () => {
                            throw new Error('Injected thread worker #2 termination failure');
                        };
                    } else {
                        w.once('exit', () => {
                            cleanThreadExits += 1;
                        });
                    }
                    return w;
                },
            },
        });

        const broker = createTestBroker();
        let caughtError: unknown;
        try {
            await broker.run(
                {
                    ownerId: 'test:k1-unproven-thread',
                    kind: 'ocr-preprocess',
                    priority: 'user',
                    memoryAdmissionTimeoutMs: null,
                    resources: { cpuTokens: 4, estimatedResidentBytes: 512 * MIB, nativeProcesses: 0, ioWeight: 1 },
                },
                async (brokerRun) => {
                    // Standalone call (outside session) terminates all 5 workers AFTER staging the partial
                    // and BEFORE committing partial -> outputPath. Thread #2 fails termination!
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
                            outputs: [{ outputIndex: 0, role: 'composite', path: outputPath, encoding: 'pnm' }],
                        },
                        {
                            brokerRun,
                            cpuTokens: 4,
                            exclusivePage: true,
                            signal: new AbortController().signal,
                        },
                    );
                },
            );
        } catch (error) {
            caughtError = error;
        }

        // Controller and the other 3 threads exited, yet exit is UNPROVEN because thread #2 is still alive!
        expect(controllerExited).toBe(true);
        expect(cleanThreadExits).toBe(3);
        expect(getUnprovenNativeTerminationDetail(caughtError)).toBeDefined();
        expect(broker.getSnapshot().active).toBe(1);
        expect(getScanCleanupEngineStatsForTests().liveWorkers).toBe(1);
        // Output was NOT committed, and the staged partial file is PRESERVED (K1).
        expect(existsSync(outputPath)).toBe(false);
        const partialsWhileStuck = (await readdir(dir)).filter((name) => name.includes('.partial-'));
        expect(partialsWhileStuck).toHaveLength(1);

        // Now allow the stuck thread worker #2 to actually exit -> broker lease releases to 0!
        expect(realStuckThreadWorker).not.toBeNull();
        const exitPromise = new Promise<void>((resolveExit) => {
            realStuckThreadWorker!.once('exit', () => resolveExit());
        });
        await stuckOriginalTerminate!();
        await exitPromise;
        await new Promise((resolveTick) => setTimeout(resolveTick, 20));
        expect(broker.getSnapshot().active).toBe(0);
        expect(getScanCleanupEngineStatsForTests().liveWorkers).toBe(0);
    });

    it('holds exit proof, slot release, and partial publication when controller exits while an auxiliary still holds shared memory', async () => {
        const dir = await makeTempDir();
        const inputPath = join(dir, 'tiny.ppm');
        const outputPath = join(dir, 'controller-exit-out.pnm');
        await writeFile(inputPath, createSyntheticTextPpm(32, 32));

        const emptyWasmModule = new WebAssembly.Module(new Uint8Array([0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00]));
        const sharedMemory = new WebAssembly.Memory({ initial: 32, maximum: 32, shared: true });
        const faultPointer = 16;

        let fakeController: FakeWorker | null = null;
        const fakeThreads = new Map<number, FakeWorker>();
        let partialPath = '';
        let firstCallDispatched = false;
        let secondCallDispatched = false;
        const firstCallEntered = Promise.withResolvers<void>();

        installAdapterTransport({
            loadWasmModule: async ({ expectedSha256 }) => ({
                module: emptyWasmModule,
                sha256: expectedSha256 ?? '0'.repeat(64),
            }),
            workerFactories: {
                controller: (_workerPath, workerData) => {
                    const isFirst = !firstCallDispatched;
                    const ctrl = new FakeWorker(async (rawMessage) => {
                        const msg = rawMessage as IScanCleanupEngineWorkerCallMessage;
                        if (isFirst) {
                            firstCallDispatched = true;
                            partialPath = createScanCleanupEnginePartialPath(msg.request.outputs![0]!.path, msg.callId);
                            await writeFile(partialPath, 'staged-partial-bytes');
                            firstCallEntered.resolve();
                        } else {
                            secondCallDispatched = true;
                        }
                    });
                    if (isFirst) {
                        fakeController = ctrl;
                    }
                    queueMicrotask(() => {
                        ctrl.emit('message', {
                            type: 'spawn-threads',
                            moduleSha256: workerData.moduleSha256,
                            module: workerData.module,
                            memory: sharedMemory,
                            faultPointer,
                            spawns: [
                                { threadId: 1, startArg: 101 },
                                { threadId: 2, startArg: 102 },
                            ],
                            linearMemoryBytes: sharedMemory.buffer.byteLength,
                        } satisfies TScanCleanupEngineThreadsControllerReply);
                    });
                    return ctrl as unknown as Worker;
                },
                thread: (_workerPath, workerData) => {
                    // Thread #2 holds its exit even after terminate() is called to simulate an auxiliary still holding shared memory.
                    const thread = new FakeWorker(
                        () => undefined,
                        workerData.threadId === 2
                            ? async () => 0
                            : async (self) => {
                                  self.emit('exit', 1);
                                  return 1;
                              },
                    );
                    fakeThreads.set(workerData.threadId, thread);
                    queueMicrotask(() => {
                        thread.emit('message', {
                            type: 'started',
                            threadId: workerData.threadId,
                        } satisfies TScanCleanupEngineThreadWorkerReply);
                    });
                    return thread as unknown as Worker;
                },
            },
        });

        const broker = createTestBroker(2);
        let firstSettled = false;
        let firstError: unknown;
        let secondError: unknown;
        const secondAbort = new AbortController();

        await broker.run(
            {
                ownerId: 'test:controller-exit-held-aux',
                kind: 'ocr-preprocess',
                priority: 'user',
                memoryAdmissionTimeoutMs: null,
                resources: { cpuTokens: 2, estimatedResidentBytes: 128 * MIB, nativeProcesses: 0, ioWeight: 1 },
            },
            async (brokerRun) => {
                const firstCall = runScanCleanupEngineCall(
                    {
                        operation: 'render-page',
                        planesMode: 'raw',
                        requestJson: '{}',
                        attachments: [{ role: 'input', path: inputPath }],
                        outputs: [{ outputIndex: 0, role: 'composite', path: outputPath, encoding: 'pnm' }],
                    },
                    {
                        brokerRun,
                        cpuTokens: 2,
                        exclusivePage: true,
                        signal: new AbortController().signal,
                    },
                )
                    .catch((error: unknown) => {
                        firstError = error;
                    })
                    .finally(() => {
                        firstSettled = true;
                    });

                await firstCallEntered.promise;

                // Queue a second call on the same 2-token lease so slot release is directly observable.
                const secondCall = runScanCleanupEngineCall(
                    {
                        operation: 'render-page',
                        planesMode: 'raw',
                        requestJson: '{}',
                        attachments: [{ role: 'input', path: inputPath }],
                        outputs: [{ outputIndex: 0, role: 'composite', path: join(dir, 'second-out.pnm'), encoding: 'pnm' }],
                    },
                    {
                        brokerRun,
                        cpuTokens: 2,
                        exclusivePage: true,
                        signal: secondAbort.signal,
                    },
                ).catch((error: unknown) => {
                    secondError = error;
                });

                // Controller exits unexpectedly while auxiliary thread #2 still holds shared memory.
                fakeController!.emit('exit', 1);
                await new Promise((resolveTick) => setImmediate(resolveTick));
                await new Promise((resolveTick) => setImmediate(resolveTick));

                // Fault cell was notified, thread #2 received terminate(), but NO exit proof, slot release, or publication occurred.
                expect(Atomics.load(new Int32Array(sharedMemory.buffer), faultPointer >>> 2)).toBe(1);
                expect(fakeThreads.get(2)!.terminateCalls).toBe(1);
                expect(firstSettled).toBe(false);
                expect(secondCallDispatched).toBe(false);
                expect(getScanCleanupEngineStatsForTests().liveWorkers).toBe(1);
                expect(existsSync(outputPath)).toBe(false);
                expect(existsSync(partialPath)).toBe(true);

                // Cancel the queued second call before releasing the final auxiliary so it never starts a new lane.
                secondAbort.abort(new DOMException('cancel queued waiter', 'AbortError'));
                await secondCall;
                expect(secondError).toBeInstanceOf(Error);

                // Once the final auxiliary thread exits, exit proof resolves, partial is cleaned up, and the lane settles.
                fakeThreads.get(2)!.emit('exit', 1);
                await firstCall;
            },
        );

        expect(isScanCleanupEngineError(firstError) && firstError.code === 'ENGINE_FAILED').toBe(true);
        expect(getUnprovenNativeTerminationDetail(firstError)).toBeUndefined();
        expect(existsSync(outputPath)).toBe(false);
        expect(existsSync(partialPath)).toBe(false);
        expect(getScanCleanupEngineStatsForTests().liveWorkers).toBe(0);
        expect(broker.getSnapshot().active).toBe(0);
    });

    it('keeps a warm threaded group in retirement and holds its slot when an auxiliary exits right after reply (B1)', async () => {
        const dir = await makeTempDir();
        const inputPath = join(dir, 'b1-input.ppm');
        await writeFile(inputPath, createSyntheticTextPpm(64, 64, false));

        const sharedMemory = new WebAssembly.Memory({ initial: 2, maximum: 4, shared: true });
        const faultPointer = 64;
        const fakeThreads = new Map<number, FakeWorker>();
        let fakeController: FakeWorker | null = null;
        let controllerSpawnCount = 0;

        installAdapterTransport({
            workerFactories: {
                controller: (_workerPath, workerData) => {
                    controllerSpawnCount += 1;
                    const fake = new FakeWorker(
                        (message: unknown) => {
                            const msg = message as { type?: string; callId?: number; reportStagePath?: string };
                            if (msg.type === 'call' && msg.callId !== undefined && typeof msg.reportStagePath === 'string') {
                                const reportJson = JSON.stringify({
                                    pageMetadataJson: '{"ok":true}',
                                    detailsJson: '{}',
                                    outputMetadataJsons: [],
                                });
                                void mkdir(dirname(msg.reportStagePath), { recursive: true, mode: 0o700 })
                                    .then(() => writeFile(msg.reportStagePath!, reportJson, 'utf8'))
                                    .then(() => {
                                        fake.emit('message', {
                                            type: 'call-result',
                                            callId: msg.callId,
                                            ok: true,
                                            result: {
                                                variant: 'threads',
                                                moduleSha256: workerData.moduleSha256,
                                                pageMetadataJson: '',
                                                detailsJson: '',
                                                outputs: [],
                                                linearMemoryBytes: 64 * 1024,
                                                timings: { totalMs: 1, ioReadMs: 0, wasmRunMs: 1, ioWriteMs: 0 },
                                                reportFile: {
                                                    path: msg.reportStagePath!,
                                                    bytesWritten: Buffer.byteLength(reportJson, 'utf8'),
                                                },
                                            },
                                        });
                                        // Immediately after reply, auxiliary thread #1 exits unexpectedly while thread #2 is still alive.
                                        fakeThreads.get(1)!.emit('exit', 1);
                                    });
                            }
                        },
                        async () => {
                            fake.emit('exit', 1);
                            return 1;
                        },
                    );
                    fakeController = fake;
                    queueMicrotask(() => {
                        fake.emit('message', {
                            type: 'spawn-threads',
                            module: workerData.module,
                            moduleSha256: workerData.moduleSha256,
                            memory: sharedMemory,
                            linearMemoryBytes: 64 * 1024,
                            faultPointer,
                            spawns: [
                                { threadId: 1, startArg: 101 },
                                { threadId: 2, startArg: 102 },
                            ],
                        } satisfies TScanCleanupEngineThreadsControllerReply);
                    });
                    return fake as unknown as Worker;
                },
                thread: (_workerPath, workerData) => {
                    const fake = new FakeWorker(
                        () => undefined,
                        // Thread #2 delays exit until test explicitly proves all-workers exit.
                        async () => 0,
                    );
                    fakeThreads.set(workerData.threadId, fake);
                    queueMicrotask(() => {
                        fake.emit('message', {
                            type: 'started',
                            threadId: workerData.threadId,
                        } satisfies TScanCleanupEngineThreadWorkerReply);
                    });
                    return fake as unknown as Worker;
                },
            },
        });

        const broker = createTestBroker(2);
        let firstSettled = false;
        let secondStarted = false;
        await broker.run(
            {
                ownerId: 'test:b1-post-reply-aux-fault',
                kind: 'ocr-preprocess',
                priority: 'user',
                memoryAdmissionTimeoutMs: null,
                resources: { cpuTokens: 2, estimatedResidentBytes: 256 * MIB, nativeProcesses: 0, ioWeight: 1 },
            },
            async (brokerRun) =>
                withScanCleanupEngineSession(brokerRun, async (sessionRun) => {
                    const firstCall = runScanCleanupEngineCall(
                        {
                            operation: 'plan-analysis',
                            planesMode: 'raw',
                            requestJson: '{}',
                            attachments: [{ role: 'input', path: inputPath }],
                        },
                        { brokerRun: sessionRun, cpuTokens: 2, exclusivePage: true, signal: new AbortController().signal },
                    ).finally(() => {
                        firstSettled = true;
                    });

                    // Wait for controller reply + auxiliary #1 exit to fire while thread #2 is still live.
                    await vi.waitFor(() => expect(fakeThreads.get(2)?.terminateCalls).toBe(1));
                    const secondAbort = new AbortController();
                    const secondCall = runScanCleanupEngineCall(
                        {
                            operation: 'plan-analysis',
                            planesMode: 'raw',
                            requestJson: '{}',
                            attachments: [{ role: 'input', path: inputPath }],
                        },
                        { brokerRun: sessionRun, cpuTokens: 2, exclusivePage: true, signal: secondAbort.signal },
                    ).then(
                        () => {
                            secondStarted = true;
                        },
                        () => undefined,
                    );
                    await new Promise((resolveTick) => setImmediate(resolveTick));
                    await new Promise((resolveTick) => setImmediate(resolveTick));

                    // First call must NOT release its slot or settle while thread #2 is still alive.
                    expect(firstSettled).toBe(false);
                    expect(secondStarted).toBe(false);
                    expect(controllerSpawnCount).toBe(1);
                    expect(fakeController).not.toBeNull();

                    secondAbort.abort(new DOMException('cancel queued waiter', 'AbortError'));
                    await secondCall;

                    // Once thread #2 exits, all-workers exit proof settles and the first call completes cleanly.
                    fakeThreads.get(2)!.emit('exit', 0);
                    await expect(firstCall).resolves.toMatchObject({ pageMetadataJson: '{"ok":true}' });
                }),
        );

        expect(getScanCleanupEngineStatsForTests().liveWorkers).toBe(0);
        expect(broker.getSnapshot().active).toBe(0);
    });

    it('OPT-08: admits Host B with exact K7 fit predicate, steps down threads, stays on Host A when over-budget or 0-available, and retires incompatible groups', async () => {
        const dir = await makeTempDir();
        const inputPath = join(dir, 'opt08-input.ppm');
        const ppmBytes = createSyntheticTextPpm(64, 64, false);
        await writeFile(inputPath, ppmBytes);

        const actualPageBytes = estimateScanCleanupEnginePageResidentBytes({
            pixelCount: 64 * 64,
            attachmentBytes: ppmBytes.byteLength,
            layeredFinalOutput: false,
        });

        const launchedEvents: Array<{ variant: 'single' | 'threads'; threads: number }> = [];
        const terminatedEvents: Array<{ variant: 'single' | 'threads'; threads: number }> = [];
        const sharedMemory = new WebAssembly.Memory({ initial: 2, maximum: 4, shared: true });
        const faultPointer = 64;

        installAdapterTransport({
            workerFactories: {
                single: (_workerPath, workerData) => {
                    launchedEvents.push({ variant: 'single', threads: 1 });
                    const fake = new FakeWorker(
                        (message: unknown) => {
                            const msg = message as { type?: string; callId?: number };
                            if (msg.type === 'call' && msg.callId !== undefined) {
                                fake.emit('message', {
                                    type: 'call-result',
                                    callId: msg.callId,
                                    ok: true,
                                    result: {
                                        variant: 'single',
                                        moduleSha256: workerData.moduleSha256,
                                        pageMetadataJson: '{"variant":"single"}',
                                        detailsJson: '{}',
                                        outputs: [],
                                        linearMemoryBytes: 64 * 1024,
                                        timings: { totalMs: 1, ioReadMs: 0, wasmRunMs: 1, ioWriteMs: 0 },
                                    },
                                });
                            }
                        },
                        async (self) => {
                            terminatedEvents.push({ variant: 'single', threads: 1 });
                            self.emit('exit', 0);
                            return 0;
                        },
                    );
                    queueMicrotask(() => {
                        fake.emit('message', {
                            type: 'ready',
                            moduleSha256: workerData.moduleSha256,
                            linearMemoryBytes: 64 * 1024,
                        });
                    });
                    return fake as unknown as Worker;
                },
                controller: (_workerPath, workerData) => {
                    const threads = workerData.threads;
                    launchedEvents.push({ variant: 'threads', threads });
                    const fake = new FakeWorker(
                        (message: unknown) => {
                            const msg = message as { type?: string; callId?: number };
                            if (msg.type === 'call' && msg.callId !== undefined) {
                                fake.emit('message', {
                                    type: 'call-result',
                                    callId: msg.callId,
                                    ok: true,
                                    result: {
                                        variant: 'threads',
                                        moduleSha256: workerData.moduleSha256,
                                        pageMetadataJson: JSON.stringify({ variant: 'threads', threads }),
                                        detailsJson: '{}',
                                        outputs: [],
                                        linearMemoryBytes: 64 * 1024,
                                        timings: { totalMs: 1, ioReadMs: 0, wasmRunMs: 1, ioWriteMs: 0 },
                                    },
                                });
                            }
                        },
                        async (self) => {
                            terminatedEvents.push({ variant: 'threads', threads });
                            self.emit('exit', 0);
                            return 0;
                        },
                    );
                    queueMicrotask(() => {
                        fake.emit('message', {
                            type: 'spawn-threads',
                            module: workerData.module,
                            moduleSha256: workerData.moduleSha256,
                            memory: sharedMemory,
                            linearMemoryBytes: 64 * 1024,
                            faultPointer,
                            spawns: Array.from({ length: threads }, (_, idx) => ({ threadId: idx + 1, startArg: 100 + idx })),
                        } satisfies TScanCleanupEngineThreadsControllerReply);
                    });
                    return fake as unknown as Worker;
                },
                thread: (_workerPath, workerData) => {
                    const fake = new FakeWorker();
                    queueMicrotask(() => {
                        fake.emit('message', {
                            type: 'started',
                            threadId: workerData.threadId,
                        } satisfies TScanCleanupEngineThreadWorkerReply);
                    });
                    return fake as unknown as Worker;
                },
            },
        });

        const broker = createTestBroker(4);
        const producerReserve = 64 * MIB;
        // Exact budget for 4 threads: actualPageBytes + producerReserve + 4 * 32 MiB.
        const exactFourThreadBudget = actualPageBytes + producerReserve + 4 * SCAN_CLEANUP_ENGINE_THREAD_RESIDENT_BYTES;

        await broker.run(
            {
                ownerId: 'test:opt08-exact-k7',
                kind: 'scan-cleanup',
                priority: 'user',
                resources: { cpuTokens: 4, estimatedResidentBytes: exactFourThreadBudget, nativeProcesses: 0, ioWeight: 1 },
                memoryAdmissionTimeoutMs: null,
            },
            async (brokerRun) =>
                withScanCleanupEngineSession(brokerRun, async (sessionRun) => {
                    const call = (reservedProducerResidentBytes: number) =>
                        runScanCleanupEngineCall(
                            {
                                operation: 'render-page',
                                planesMode: 'raw',
                                requestJson: '{}',
                                attachments: [{ role: 'input', path: inputPath }],
                            },
                            {
                                brokerRun: sessionRun,
                                cpuTokens: 4,
                                exclusivePage: false,
                                allowThreadedInSingleFlightBand: true,
                                reservedProducerResidentBytes,
                                signal: new AbortController().signal,
                            },
                        );

                    // 1. Exact fit admits Host B (4 threads), and a second call reuses the warm 4-thread group.
                    const r1 = await call(producerReserve);
                    const r2 = await call(producerReserve);
                    expect(r1.variant).toBe('threads');
                    expect(JSON.parse(r1.pageMetadataJson)).toEqual({ variant: 'threads', threads: 4 });
                    expect(r2.variant).toBe('threads');
                    expect(launchedEvents).toEqual([{ variant: 'threads', threads: 4 }]);

                    // 2. Increasing producerReserve by 1 byte breaks 4 threads -> retires 4-thread group and steps down to 3 threads.
                    const r3 = await call(producerReserve + 1);
                    expect(r3.variant).toBe('threads');
                    expect(JSON.parse(r3.pageMetadataJson)).toEqual({ variant: 'threads', threads: 3 });
                    expect(terminatedEvents).toEqual([{ variant: 'threads', threads: 4 }]);
                    expect(launchedEvents).toEqual([
                        { variant: 'threads', threads: 4 },
                        { variant: 'threads', threads: 3 },
                    ]);

                    // 3. Over-budget / 0-available-bytes (producerReserve >= leaseResidentBytes) retires 3-thread group and stays on Host A.
                    const r4 = await call(exactFourThreadBudget);
                    expect(r4.variant).toBe('single');
                    expect(terminatedEvents).toEqual([
                        { variant: 'threads', threads: 4 },
                        { variant: 'threads', threads: 3 },
                    ]);
                    expect(launchedEvents).toEqual([
                        { variant: 'threads', threads: 4 },
                        { variant: 'threads', threads: 3 },
                        { variant: 'single', threads: 1 },
                    ]);
                }),
        );

        expect(getScanCleanupEngineStatsForTests().liveWorkers).toBe(0);
        expect(broker.getSnapshot().active).toBe(0);
    });

    it('OPT-08 K1: propagates unproven N+1 thread exit proof and blocks replacement when retiring an incompatible Host B group', async () => {
        const dir = await makeTempDir();
        const inputPath = join(dir, 'opt08-k1-input.ppm');
        const ppmBytes = createSyntheticTextPpm(64, 64, false);
        await writeFile(inputPath, ppmBytes);

        const actualPageBytes = estimateScanCleanupEnginePageResidentBytes({
            pixelCount: 64 * 64,
            attachmentBytes: ppmBytes.byteLength,
            layeredFinalOutput: false,
        });

        const sharedMemory = new WebAssembly.Memory({ initial: 2, maximum: 4, shared: true });
        const faultPointer = 64;
        const fakeThreads = new Map<number, FakeWorker>();
        let singleSpawns = 0;

        installAdapterTransport({
            workerFactories: {
                single: (_workerPath, workerData) => {
                    singleSpawns += 1;
                    const fake = new FakeWorker();
                    queueMicrotask(() => {
                        fake.emit('message', {
                            type: 'ready',
                            moduleSha256: workerData.moduleSha256,
                            linearMemoryBytes: 64 * 1024,
                        });
                    });
                    return fake as unknown as Worker;
                },
                controller: (_workerPath, workerData) => {
                    const fake = new FakeWorker(
                        (message: unknown) => {
                            const msg = message as { type?: string; callId?: number };
                            if (msg.type === 'call' && msg.callId !== undefined) {
                                fake.emit('message', {
                                    type: 'call-result',
                                    callId: msg.callId,
                                    ok: true,
                                    result: {
                                        variant: 'threads',
                                        moduleSha256: workerData.moduleSha256,
                                        pageMetadataJson: '{"ok":true}',
                                        detailsJson: '{}',
                                        outputs: [],
                                        linearMemoryBytes: 64 * 1024,
                                        timings: { totalMs: 1, ioReadMs: 0, wasmRunMs: 1, ioWriteMs: 0 },
                                    },
                                });
                            }
                        },
                        async (self) => {
                            self.emit('exit', 0);
                            return 0;
                        },
                    );
                    queueMicrotask(() => {
                        fake.emit('message', {
                            type: 'spawn-threads',
                            module: workerData.module,
                            moduleSha256: workerData.moduleSha256,
                            memory: sharedMemory,
                            linearMemoryBytes: 64 * 1024,
                            faultPointer,
                            spawns: [
                                { threadId: 1, startArg: 101 },
                                { threadId: 2, startArg: 102 },
                            ],
                        } satisfies TScanCleanupEngineThreadsControllerReply);
                    });
                    return fake as unknown as Worker;
                },
                thread: (_workerPath, workerData) => {
                    // Thread #2 refuses termination so N+1 exit proof stays unproven.
                    const fake = new FakeWorker(
                        () => undefined,
                        workerData.threadId === 2
                            ? async () => {
                                  throw new Error('Injected thread #2 termination refusal');
                              }
                            : async (self) => {
                                  self.emit('exit', 0);
                                  return 0;
                              },
                    );
                    fakeThreads.set(workerData.threadId, fake);
                    queueMicrotask(() => {
                        fake.emit('message', {
                            type: 'started',
                            threadId: workerData.threadId,
                        } satisfies TScanCleanupEngineThreadWorkerReply);
                    });
                    return fake as unknown as Worker;
                },
            },
        });

        const broker = createTestBroker(2);
        const leaseBudget = actualPageBytes + 2 * SCAN_CLEANUP_ENGINE_THREAD_RESIDENT_BYTES;
        let caughtError: unknown;

        try {
            await broker.run(
                {
                    ownerId: 'test:opt08-k1-unproven',
                    kind: 'scan-cleanup',
                    priority: 'user',
                    resources: { cpuTokens: 2, estimatedResidentBytes: leaseBudget, nativeProcesses: 0, ioWeight: 1 },
                    memoryAdmissionTimeoutMs: null,
                },
                async (brokerRun) =>
                    withScanCleanupEngineSession(brokerRun, async (sessionRun) => {
                        // Call 1 admits Host B (2 threads) and keeps it warm in session.
                        const first = await runScanCleanupEngineCall(
                            {
                                operation: 'render-page',
                                planesMode: 'raw',
                                requestJson: '{}',
                                attachments: [{ role: 'input', path: inputPath }],
                            },
                            {
                                brokerRun: sessionRun,
                                cpuTokens: 2,
                                exclusivePage: false,
                                allowThreadedInSingleFlightBand: true,
                                reservedProducerResidentBytes: 0,
                                signal: new AbortController().signal,
                            },
                        );
                        expect(first.variant).toBe('threads');

                        // Call 2 has 0 available bytes -> must retire the warm Host B group before falling back to Host A.
                        // Thread #2 refuses termination, so Call 2 must fail with unproven termination and spawn NO Host A replacement!
                        await runScanCleanupEngineCall(
                            {
                                operation: 'render-page',
                                planesMode: 'raw',
                                requestJson: '{}',
                                attachments: [{ role: 'input', path: inputPath }],
                            },
                            {
                                brokerRun: sessionRun,
                                cpuTokens: 2,
                                exclusivePage: false,
                                allowThreadedInSingleFlightBand: true,
                                reservedProducerResidentBytes: leaseBudget,
                                signal: new AbortController().signal,
                            },
                        );
                    }),
            );
        } catch (error) {
            caughtError = error;
        }

        expect(getUnprovenNativeTerminationDetail(caughtError)).toBeDefined();
        expect(singleSpawns).toBe(0);
        expect(broker.getSnapshot().active).toBe(1);

        // Once stuck thread #2 finally exits, the held broker lease releases cleanly.
        fakeThreads.get(2)!.emit('exit', 1);
        await vi.waitFor(() => expect(broker.getSnapshot().active).toBe(0));
        expect(getScanCleanupEngineStatsForTests().liveWorkers).toBe(0);
    });
});
