import {createHash} from 'node:crypto';
import {EventEmitter} from 'node:events';
import {existsSync} from 'node:fs';
import {mkdtemp, readdir, readFile, rm, writeFile} from 'node:fs/promises';
import {tmpdir} from 'node:os';
import {join} from 'node:path';
import {Worker} from 'node:worker_threads';
import {afterEach, beforeEach, describe, expect, it} from 'vitest';
import {createOcrScanCleanupOptions} from '@contracts/scan-cleanup/ocrPreprocessing';
import {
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
    setScanCleanupEngineThreadsTestOptionsForTests,
    setScanCleanupEngineThreadsWorkerFactoriesForTests,
    setScanCleanupEngineWorkerFactoryForTests,
    shutdownScanCleanupEngineClient,
} from '@electron/features/scan-cleanup/engine/scanCleanupEngineClient';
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
    isScanCleanupEngineError,
    type IScanCleanupEngineThreadsControllerWorkerData,
    type IScanCleanupEngineThreadWorkerData,
    type TScanCleanupEngineThreadsControllerReply,
} from '@electron/features/scan-cleanup/engine/scanCleanupEngineProtocol';
import {JobBroker} from '@electron/resources/jobBroker';
import {getUnprovenNativeTerminationDetail} from '@electron/utils/nativeTerminationProof';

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

    async function makeTempDir() {
        const dir = await mkdtemp(join(tmpdir(), 'evb-scan-cleanup-host-b-'));
        tempDirs.push(dir);
        return dir;
    }

    beforeEach(() => {
        setScanCleanupEngineWorkerFactoryForTests(null);
        setScanCleanupEngineThreadsWorkerFactoriesForTests(null);
        setScanCleanupEngineThreadsTestOptionsForTests(null);
        setScanCleanupEngineWasmPathOverrideForTests(undefined);
        setScanCleanupEngineThreadsWasmPathOverrideForTests(undefined);
        clearScanCleanupEngineIdentityCacheForTests();
        resetScanCleanupEngineStatsForTests();
    });

    afterEach(async () => {
        setScanCleanupEngineWorkerFactoryForTests(null);
        setScanCleanupEngineThreadsWorkerFactoriesForTests(null);
        setScanCleanupEngineThreadsTestOptionsForTests(null);
        setScanCleanupEngineWasmPathOverrideForTests(undefined);
        setScanCleanupEngineThreadsWasmPathOverrideForTests(undefined);
        clearScanCleanupEngineIdentityCacheForTests();
        await shutdownScanCleanupEngineClient();
        await Promise.all(tempDirs.splice(0).map((dir) => rm(dir, {recursive: true, force: true})));
    });

    it('implements the exact D04 selection rule with a 4-thread cap and K7 memory/CPU charges', () => {
        expect(SCAN_CLEANUP_ENGINE_MAX_THREADS).toBe(4);
        expect(SCAN_CLEANUP_ENGINE_THREAD_RESIDENT_BYTES).toBe(32 * MIB);

        expect(selectScanCleanupEngineVariant({exclusivePage: true, cpuTokens: 1})).toEqual({variant: 'single', threads: 1});
        expect(selectScanCleanupEngineVariant({exclusivePage: true, cpuTokens: 2})).toEqual({variant: 'threads', threads: 2});
        expect(selectScanCleanupEngineVariant({exclusivePage: true, cpuTokens: 3})).toEqual({variant: 'threads', threads: 3});
        expect(selectScanCleanupEngineVariant({exclusivePage: true, cpuTokens: 4})).toEqual({variant: 'threads', threads: 4});
        expect(selectScanCleanupEngineVariant({exclusivePage: true, cpuTokens: 16})).toEqual({variant: 'threads', threads: 4});
        expect(selectScanCleanupEngineVariant({exclusivePage: false, cpuTokens: 4})).toEqual({variant: 'single', threads: 1});
        expect(selectScanCleanupEngineVariant({exclusivePage: false, cpuTokens: 16})).toEqual({variant: 'single', threads: 1});
        expect(selectScanCleanupEngineVariant({exclusivePage: true, cpuTokens: Number.NaN})).toEqual({variant: 'single', threads: 1});

        const capacity = {
            cpuTokens: 8,
            estimatedResidentBytes: 16 * GIB,
            nativeProcesses: 4,
            ioWeight: 4,
        };
        const pixels = 10_000_000;
        // Host A (1 thread): no per-thread overhead.
        expect(resolveScanCleanupEngineOcrPreprocessResources({pixelCount: pixels, mode: 'clean', cleanupThreads: 1, capacity})).toEqual({
            cpuTokens: 1,
            estimatedResidentBytes:
                SCAN_CLEANUP_OCR_PREPROCESS_BASE_RESIDENT_BYTES + pixels * SCAN_CLEANUP_OCR_PREPROCESS_BYTES_PER_PIXEL.clean,
            nativeProcesses: 0,
            ioWeight: 1,
        });
        // Host B (4 threads): Host A + 32 MiB * 4, capped at 4 threads even if 8 requested.
        expect(resolveScanCleanupEngineOcrPreprocessResources({pixelCount: pixels, mode: 'clean', cleanupThreads: 8, capacity})).toEqual({
            cpuTokens: 4,
            estimatedResidentBytes:
                SCAN_CLEANUP_OCR_PREPROCESS_BASE_RESIDENT_BYTES + pixels * SCAN_CLEANUP_OCR_PREPROCESS_BYTES_PER_PIXEL.clean + 4 * 32 * MIB,
            nativeProcesses: 0,
            ioWeight: 1,
        });
        // Host B layered final render (3 threads): Host A + 32 MiB * 3.
        expect(resolveScanCleanupEngineLayeredRenderResources({pixelCount: pixels, threads: 3, capacity})).toEqual({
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
        setScanCleanupEngineThreadsWorkerFactoriesForTests({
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
        });

        const broker = createTestBroker();
        await broker.run(
            {
                ownerId: 'test:d02-threads',
                kind: 'ocr-preprocess',
                priority: 'user',
                resources: {cpuTokens: 4, estimatedResidentBytes: 256 * MIB, nativeProcesses: 0, ioWeight: 1},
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
                            attachments: [{role: 'input', path: inputPath}],
                            outputs: [{outputIndex: 0, role: 'composite', path: join(dir, 'out.pnm'), encoding: 'pnm'}],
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

        setScanCleanupEngineThreadsWorkerFactoriesForTests({
            controller: (workerPath: string, workerData: IScanCleanupEngineThreadsControllerWorkerData) => {
                const w = new Worker(workerPath, {workerData});
                w.once('exit', () => {
                    controllerExited = true;
                });
                return w;
            },
            thread: (workerPath: string, workerData: IScanCleanupEngineThreadWorkerData) => {
                const w = new Worker(workerPath, {workerData});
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
        });

        const broker = createTestBroker();
        let caughtError: unknown;
        try {
            await broker.run(
                {
                    ownerId: 'test:k1-unproven-thread',
                    kind: 'ocr-preprocess',
                    priority: 'user',
                    resources: {cpuTokens: 4, estimatedResidentBytes: 512 * MIB, nativeProcesses: 0, ioWeight: 1},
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
                            attachments: [{role: 'input', path: inputPath}],
                            outputs: [{outputIndex: 0, role: 'composite', path: outputPath, encoding: 'pnm'}],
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
});
