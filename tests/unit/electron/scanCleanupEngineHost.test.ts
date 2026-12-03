import {EventEmitter} from 'node:events';
import {existsSync} from 'node:fs';
import {link, mkdir, mkdtemp, readdir, readFile, rm, symlink, writeFile} from 'node:fs/promises';
import {tmpdir} from 'node:os';
import {join} from 'node:path';
import {Worker} from 'node:worker_threads';
import {afterEach, beforeEach, describe, expect, it, vi} from 'vitest';
import {readPnmSize} from '@ocr-core/ppmRaster';
import {decodeNativeScanCleanupOutputMetadataJson} from '@contracts/scan-cleanup/nativeArtifactCodecs';
import {createOcrScanCleanupOptions, readOcrScanCleanupGeometry} from '@contracts/scan-cleanup/ocrPreprocessing';
import {
    assertScanCleanupEngineLinearMemoryWithinBound,
    predictScanCleanupEngineLinearMemoryBytes,
    resolveScanCleanupEngineLayeredRenderResources,
    resolveScanCleanupEngineOcrPreprocessResources,
    SCAN_CLEANUP_ENGINE_HIGH_WATER_LINEAR_MEMORY_BYTES,
    SCAN_CLEANUP_ENGINE_MAX_LINEAR_MEMORY_BYTES,
    SCAN_CLEANUP_FINAL_LAYERED_BASE_RESIDENT_BYTES,
    SCAN_CLEANUP_FINAL_LAYERED_BYTES_PER_PIXEL,
    SCAN_CLEANUP_OCR_PREPROCESS_BASE_RESIDENT_BYTES,
    SCAN_CLEANUP_OCR_PREPROCESS_BYTES_PER_PIXEL,
} from '@electron/features/scan-cleanup/engine/scanCleanupEngineBudget';
import {
    getScanCleanupEngineStatsForTests,
    probeScanCleanupRasterPixelCount,
    resetScanCleanupEngineStatsForTests,
    runScanCleanupEngineCall,
    setScanCleanupEngineWorkerFactoryForTests,
    shutdownScanCleanupEngineClient,
    withScanCleanupEngineSession,
} from '@electron/features/scan-cleanup/engine/scanCleanupEngineClient';
import {
    clearScanCleanupEngineIdentityCacheForTests,
    getScanCleanupEngineIdentity,
    getScanCleanupEngineIdentitySync,
    SCAN_CLEANUP_ENGINE_RUNNER_REVISION,
    setScanCleanupEngineWasmPathOverrideForTests,
} from '@electron/features/scan-cleanup/engine/scanCleanupEngineModule';
import {
    createScanCleanupEnginePartialPath,
    isScanCleanupEngineError,
    type IScanCleanupEngineProgress,
    type IScanCleanupEngineWorkerCallMessage,
    type IScanCleanupEngineWorkerData,
    type TScanCleanupEngineWorkerReply,
} from '@electron/features/scan-cleanup/engine/scanCleanupEngineProtocol';
import {prepareOcrPageRasterFile} from '@electron/features/ocr/pipeline/tryPreprocessOcrImage';
import {JobBroker} from '@electron/resources/jobBroker';
import {isAbortError} from '@electron/utils/abort';
import {getUnprovenNativeTerminationDetail} from '@electron/utils/nativeTerminationProof';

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

    async function makeTempDir() {
        const dir = await mkdtemp(join(tmpdir(), 'evb-scan-cleanup-host-a-'));
        tempDirs.push(dir);
        return dir;
    }

    beforeEach(() => {
        setScanCleanupEngineWorkerFactoryForTests(null);
        setScanCleanupEngineWasmPathOverrideForTests(undefined);
        clearScanCleanupEngineIdentityCacheForTests();
        resetScanCleanupEngineStatsForTests();
    });

    afterEach(async () => {
        setScanCleanupEngineWorkerFactoryForTests(null);
        setScanCleanupEngineWasmPathOverrideForTests(undefined);
        clearScanCleanupEngineIdentityCacheForTests();
        await shutdownScanCleanupEngineClient();
        await Promise.all(tempDirs.splice(0).map((dir) => rm(dir, {recursive: true, force: true})));
    });

    it('resolves matching async and sync Wasm module identities and returns null when unavailable', async () => {
        const asyncIdentity = await getScanCleanupEngineIdentity();
        const syncIdentity = getScanCleanupEngineIdentitySync();
        expect(asyncIdentity).not.toBeNull();
        expect(syncIdentity).toEqual(asyncIdentity);
        expect(asyncIdentity).toEqual({
            engine: 'wasm',
            modules: {
                single: expect.stringMatching(/^[\da-f]{64}$/u),
                threads: expect.stringMatching(/^[\da-f]{64}$/u),
            },
            runner: SCAN_CLEANUP_ENGINE_RUNNER_REVISION,
        });

        setScanCleanupEngineWasmPathOverrideForTests(null);
        expect(await getScanCleanupEngineIdentity()).toBeNull();
        expect(getScanCleanupEngineIdentitySync()).toBeNull();
    });

    it('enforces D06 3 GiB linear memory bound before dispatch and sizes K7 broker budgets with 0 native processes', async () => {
        expect(
            predictScanCleanupEngineLinearMemoryBytes({
                pixelCount: 45_000_000,
                layeredFinalOutput: false,
                attachmentBytes: 135_000_018,
            }),
        ).toBe(45_000_000 * 16 + 135_000_018);

        expect(
            predictScanCleanupEngineLinearMemoryBytes({
                pixelCount: 45_000_000,
                layeredFinalOutput: true,
                attachmentBytes: 135_000_018,
            }),
        ).toBe(45_000_000 * 29 + 135_000_018);

        expect(() =>
            assertScanCleanupEngineLinearMemoryWithinBound({
                pixelCount: 250_000_000,
                layeredFinalOutput: false,
            }),
        ).toThrowError(/exceeds/u);

        const capacity = {
            cpuTokens: 4,
            estimatedResidentBytes: 8 * GIB,
            nativeProcesses: 2,
            ioWeight: 4,
        };
        expect(
            resolveScanCleanupEngineOcrPreprocessResources({
                pixelCount: 10_000_000,
                mode: 'clean',
                cleanupThreads: 4,
                capacity,
            }),
        ).toEqual({
            cpuTokens: 4,
            estimatedResidentBytes:
                SCAN_CLEANUP_OCR_PREPROCESS_BASE_RESIDENT_BYTES +
                10_000_000 * SCAN_CLEANUP_OCR_PREPROCESS_BYTES_PER_PIXEL.clean +
                4 * 32 * MIB,
            nativeProcesses: 0,
            ioWeight: 1,
        });

        expect(
            resolveScanCleanupEngineLayeredRenderResources({
                pixelCount: 45_000_000,
                threads: 4,
                capacity,
            }),
        ).toEqual({
            cpuTokens: 4,
            estimatedResidentBytes:
                SCAN_CLEANUP_FINAL_LAYERED_BASE_RESIDENT_BYTES + 45_000_000 * SCAN_CLEANUP_FINAL_LAYERED_BYTES_PER_PIXEL + 4 * 32 * MIB,
            nativeProcesses: 0,
            ioWeight: 1,
        });

        // Pre-dispatch D06 rejection must not spawn any worker.
        const dir = await makeTempDir();
        const inputPath = join(dir, 'tiny.ppm');
        await writeFile(inputPath, createSyntheticTextPpm(32, 32));
        const broker = createTestBroker();
        await broker.run(
            {
                ownerId: 'test:d06',
                kind: 'ocr-preprocess',
                priority: 'user',
                resources: {cpuTokens: 1, estimatedResidentBytes: 128 * MIB, nativeProcesses: 0, ioWeight: 1},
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
                            memoryHint: {
                                pixelCount: Math.ceil(SCAN_CLEANUP_ENGINE_MAX_LINEAR_MEMORY_BYTES / 16) + 1,
                                layeredFinalOutput: false,
                            },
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
                expect(isScanCleanupEngineError(thrown) && thrown.code === 'ENGINE_MEMORY_BOUND').toBe(true);
                expect(getScanCleanupEngineStatsForTests().totalWorkersSpawned).toBe(0);
            },
        );
    });

    it('rejects with ENGINE_UNAVAILABLE when worker compiled digest mismatches main hashFileSha256 (D02)', async () => {
        const dir = await makeTempDir();
        const inputPath = join(dir, 'tiny.ppm');
        await writeFile(inputPath, createSyntheticTextPpm(32, 32));
        setScanCleanupEngineWorkerFactoryForTests((_workerPath, _workerData: IScanCleanupEngineWorkerData) => {
            const fake = new FakeEngineWorker(() => undefined);
            queueMicrotask(() => {
                fake.emit('message', {
                    type: 'ready',
                    moduleSha256: 'f'.repeat(64),
                    linearMemoryBytes: 0,
                } satisfies TScanCleanupEngineWorkerReply);
            });
            return fake as unknown as Worker;
        });

        const broker = createTestBroker();
        await broker.run(
            {
                ownerId: 'test:d02',
                kind: 'ocr-preprocess',
                priority: 'user',
                resources: {cpuTokens: 1, estimatedResidentBytes: 64 * MIB, nativeProcesses: 0, ioWeight: 1},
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
                resources: {cpuTokens: 1, estimatedResidentBytes: 128 * MIB, nativeProcesses: 0, ioWeight: 1},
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
                            attachments: [{role: 'input', path: inputPath}],
                            outputs: [{outputIndex: 0, role: 'composite', path: cleanOut, encoding: 'pnm'}],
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
                    expect(readPnmSize(await readFile(cleanOut))).toEqual({width: 320, height: 240});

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
                            attachments: [{role: 'input', path: inputPath}],
                            outputs: [{outputIndex: 0, role: 'composite', path: skewOut, encoding: 'pnm'}],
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
                            attachments: [{role: 'input', path: inputPath}],
                            outputs: [{outputIndex: 0, role: 'composite', path: polarityOut, encoding: 'pnm'}],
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

    it('recycles workers immediately after a reply exceeding 256 MiB linear memory (D05)', async () => {
        const dir = await makeTempDir();
        const inputPath = join(dir, 'tiny.ppm');
        await writeFile(inputPath, createSyntheticTextPpm(32, 32));
        const identity = (await getScanCleanupEngineIdentity())!;

        setScanCleanupEngineWorkerFactoryForTests((_workerPath, workerData) => {
            const fake = new FakeEngineWorker(async (rawMessage, self) => {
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
                        linearMemoryBytes: SCAN_CLEANUP_ENGINE_HIGH_WATER_LINEAR_MEMORY_BYTES + 1,
                        timings: {totalMs: 1, ioReadMs: 0, wasmRunMs: 1, ioWriteMs: 0},
                    },
                } satisfies TScanCleanupEngineWorkerReply);
            });
            queueMicrotask(() => {
                fake.emit('message', {
                    type: 'ready',
                    moduleSha256: workerData.expectedSha256,
                    linearMemoryBytes: 4 * MIB,
                } satisfies TScanCleanupEngineWorkerReply);
            });
            return fake as unknown as Worker;
        });

        const broker = createTestBroker();
        await broker.run(
            {
                ownerId: 'test:recycle',
                kind: 'ocr-preprocess',
                priority: 'user',
                resources: {cpuTokens: 1, estimatedResidentBytes: 512 * MIB, nativeProcesses: 0, ioWeight: 1},
            },
            async (brokerRun) => {
                for (let cycle = 1; cycle <= 3; cycle += 1) {
                    await runScanCleanupEngineCall(
                        {
                            operation: 'render-page',
                            planesMode: 'raw',
                            requestJson: '{}',
                            attachments: [{role: 'input', path: inputPath}],
                            outputs: [{outputIndex: 0, role: 'composite', path: join(dir, `cycle-${cycle}.pnm`), encoding: 'pnm'}],
                        },
                        {
                            brokerRun,
                            cpuTokens: 1,
                            exclusivePage: true,
                            signal: new AbortController().signal,
                        },
                    );
                    expect(getScanCleanupEngineStatsForTests().liveWorkers).toBe(0);
                    expect(getScanCleanupEngineStatsForTests().totalWorkersRecycled).toBe(cycle);
                    expect(getScanCleanupEngineStatsForTests().totalWorkersSpawned).toBe(cycle);
                }
            },
        );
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
                resources: {cpuTokens: 1, estimatedResidentBytes: 512 * MIB, nativeProcesses: 0, ioWeight: 1},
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
                            attachments: [{role: 'input', path: largeInputPath}],
                            outputs: [{outputIndex: 0, role: 'composite', path: abortOutPath, encoding: 'pnm'}],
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
                resources: {cpuTokens: 1, estimatedResidentBytes: 512 * MIB, nativeProcesses: 0, ioWeight: 1},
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
                            attachments: [{role: 'input', path: largeInputPath}],
                            outputs: [{outputIndex: 0, role: 'composite', path: timeoutOutPath, encoding: 'pnm'}],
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

        setScanCleanupEngineWorkerFactoryForTests((_workerPath, workerData) => {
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
                    moduleSha256: workerData.expectedSha256,
                    linearMemoryBytes: 4 * MIB,
                } satisfies TScanCleanupEngineWorkerReply);
            });
            return fake as unknown as Worker;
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
        setScanCleanupEngineWorkerFactoryForTests((_workerPath, workerData) => {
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
                            timings: {totalMs: 1, ioReadMs: 0, wasmRunMs: 1, ioWriteMs: 0},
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
                    moduleSha256: workerData.expectedSha256,
                    linearMemoryBytes: 4 * MIB,
                } satisfies TScanCleanupEngineWorkerReply);
            });
            return fake as unknown as Worker;
        });

        const broker = createTestBroker();
        let brokerRunFinished = false;
        const standaloneRun = broker
            .run(
                {
                    ownerId: 'test:s1-held-exit',
                    kind: 'ocr-preprocess',
                    priority: 'user',
                    resources: {cpuTokens: 1, estimatedResidentBytes: 64 * MIB, nativeProcesses: 0, ioWeight: 1},
                },
                async (brokerRun) =>
                    runScanCleanupEngineCall(
                        {
                            operation: 'render-page',
                            planesMode: 'raw',
                            requestJson: '{}',
                            attachments: [{role: 'input', path: inputPath}],
                            outputs: [{outputIndex: 0, role: 'composite', path: join(dir, 's1-out.pnm'), encoding: 'pnm'}],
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
        setScanCleanupEngineWorkerFactoryForTests((_workerPath, workerData) => {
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
                            timings: {totalMs: 1, ioReadMs: 0, wasmRunMs: 1, ioWriteMs: 0},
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
                    moduleSha256: workerData.expectedSha256,
                    linearMemoryBytes: 4 * MIB,
                } satisfies TScanCleanupEngineWorkerReply);
            });
            return fake as unknown as Worker;
        });

        let unprovenError: unknown;
        try {
            await broker.run(
                {
                    ownerId: 'test:s1-unproven',
                    kind: 'ocr-preprocess',
                    priority: 'user',
                    resources: {cpuTokens: 1, estimatedResidentBytes: 64 * MIB, nativeProcesses: 0, ioWeight: 1},
                },
                async (brokerRun) =>
                    runScanCleanupEngineCall(
                        {
                            operation: 'render-page',
                            planesMode: 'raw',
                            requestJson: '{}',
                            attachments: [{role: 'input', path: inputPath}],
                            outputs: [{outputIndex: 0, role: 'composite', path: join(dir, 's1-unproven.pnm'), encoding: 'pnm'}],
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

    it('bounds concurrent calls under a 1-token lease to 1 in-flight worker and starts timeoutMs only after slot grant (S2/S10)', async () => {
        const dir = await makeTempDir();
        const inputPath = join(dir, 'tiny.ppm');
        await writeFile(inputPath, createSyntheticTextPpm(32, 32));
        const identity = (await getScanCleanupEngineIdentity())!;

        let currentInFlight = 0;
        let maxInFlight = 0;
        let callCount = 0;
        let secondDispatched = false;
        const firstDispatched = Promise.withResolvers<void>();
        const releaseFirstWorker = Promise.withResolvers<void>();

        setScanCleanupEngineWorkerFactoryForTests((_workerPath, workerData) => {
            const fake = new FakeEngineWorker(async (rawMessage, self) => {
                const msg = rawMessage as IScanCleanupEngineWorkerCallMessage;
                callCount += 1;
                const thisCall = callCount;
                currentInFlight += 1;
                maxInFlight = Math.max(maxInFlight, currentInFlight);
                if (thisCall === 1) {
                    firstDispatched.resolve();
                    await releaseFirstWorker.promise;
                } else {
                    secondDispatched = true;
                    await new Promise((resolveDelay) => setTimeout(resolveDelay, 10));
                }
                const destPath = msg.request.outputs![0]!.path;
                const partialPath = createScanCleanupEnginePartialPath(destPath, msg.callId);
                await writeFile(partialPath, 'P5\n32 32\n255\n' + 'c'.repeat(32 * 32));
                currentInFlight -= 1;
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
                        timings: {totalMs: 10, ioReadMs: 0, wasmRunMs: 10, ioWriteMs: 0},
                    },
                } satisfies TScanCleanupEngineWorkerReply);
            });
            queueMicrotask(() => {
                fake.emit('message', {
                    type: 'ready',
                    moduleSha256: workerData.expectedSha256,
                    linearMemoryBytes: 4 * MIB,
                } satisfies TScanCleanupEngineWorkerReply);
            });
            return fake as unknown as Worker;
        });

        const broker = createTestBroker();
        await broker.run(
            {
                ownerId: 'test:s2-concurrency',
                kind: 'ocr-preprocess',
                priority: 'user',
                resources: {cpuTokens: 1, estimatedResidentBytes: 64 * MIB, nativeProcesses: 0, ioWeight: 1},
            },
            async (brokerRun) => {
                // Start call 1 first and wait until it is confirmed dispatched and holding the 1-token slot.
                const firstPromise = runScanCleanupEngineCall(
                    {
                        operation: 'render-page',
                        planesMode: 'raw',
                        requestJson: '{}',
                        attachments: [{role: 'input', path: inputPath}],
                        outputs: [{outputIndex: 0, role: 'composite', path: join(dir, 's2-1.pnm'), encoding: 'pnm'}],
                    },
                    {
                        brokerRun,
                        cpuTokens: 1,
                        exclusivePage: false,
                        signal: new AbortController().signal,
                        timeoutMs: 1_000,
                    },
                );
                await firstDispatched.promise;

                // Start call 2 with an 80ms timeout and keep call 1 held for 120ms (> 80ms) to prove
                // queue waiting consumes none of call 2's execution timeout.
                const secondPromise = runScanCleanupEngineCall(
                    {
                        operation: 'render-page',
                        planesMode: 'raw',
                        requestJson: '{}',
                        attachments: [{role: 'input', path: inputPath}],
                        outputs: [{outputIndex: 0, role: 'composite', path: join(dir, 's2-2.pnm'), encoding: 'pnm'}],
                    },
                    {
                        brokerRun,
                        cpuTokens: 1,
                        exclusivePage: false,
                        signal: new AbortController().signal,
                        timeoutMs: 80,
                    },
                );
                await new Promise((resolveWait) => setTimeout(resolveWait, 120));
                expect(secondDispatched).toBe(false);
                expect(maxInFlight).toBe(1);

                releaseFirstWorker.resolve();
                const [first, second] = await Promise.all([firstPromise, secondPromise]);
                expect(first.outputs[0]!.planes[0]!.path).toBe(join(dir, 's2-1.pnm'));
                expect(second.outputs[0]!.planes[0]!.path).toBe(join(dir, 's2-2.pnm'));
                expect(existsSync(join(dir, 's2-1.pnm'))).toBe(true);
                expect(existsSync(join(dir, 's2-2.pnm'))).toBe(true);
            },
        );
        expect(maxInFlight).toBe(1);
        expect(secondDispatched).toBe(true);
        expect(getScanCleanupEngineStatsForTests().liveWorkers).toBe(0);
        expect(broker.getSnapshot().active).toBe(0);
    });

    it('rejects with AbortError and removes call-owned outputs when aborted during high-water recycling (S3)', async () => {
        const dir = await makeTempDir();
        const inputPath = join(dir, 'tiny.ppm');
        const outPath = join(dir, 's3-recycled.pnm');
        await writeFile(inputPath, createSyntheticTextPpm(32, 32));
        const identity = (await getScanCleanupEngineIdentity())!;

        let recyclingWorker: FakeEngineWorker | null = null;
        let terminateStarted = false;
        let stagedPartialPath = '';
        setScanCleanupEngineWorkerFactoryForTests((_workerPath, workerData) => {
            const fake = new FakeEngineWorker(
                async (rawMessage, self) => {
                    const msg = rawMessage as IScanCleanupEngineWorkerCallMessage;
                    const destPath = msg.request.outputs![0]!.path;
                    stagedPartialPath = createScanCleanupEnginePartialPath(destPath, msg.callId);
                    await writeFile(stagedPartialPath, 'P5\n32 32\n255\n' + 'r'.repeat(32 * 32));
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
                            linearMemoryBytes: SCAN_CLEANUP_ENGINE_HIGH_WATER_LINEAR_MEMORY_BYTES + 1,
                            timings: {totalMs: 1, ioReadMs: 0, wasmRunMs: 1, ioWriteMs: 0},
                        },
                    } satisfies TScanCleanupEngineWorkerReply);
                },
                async () => {
                    terminateStarted = true;
                    return 0;
                },
            );
            recyclingWorker = fake;
            queueMicrotask(() => {
                fake.emit('message', {
                    type: 'ready',
                    moduleSha256: workerData.expectedSha256,
                    linearMemoryBytes: 4 * MIB,
                } satisfies TScanCleanupEngineWorkerReply);
            });
            return fake as unknown as Worker;
        });

        const broker = createTestBroker();
        const abortController = new AbortController();
        let thrown: unknown;
        const runPromise = broker
            .run(
                {
                    ownerId: 'test:s3-abort-recycle',
                    kind: 'ocr-preprocess',
                    priority: 'user',
                    resources: {cpuTokens: 1, estimatedResidentBytes: 512 * MIB, nativeProcesses: 0, ioWeight: 1},
                },
                async (brokerRun) =>
                    runScanCleanupEngineCall(
                        {
                            operation: 'render-page',
                            planesMode: 'raw',
                            requestJson: '{}',
                            attachments: [{role: 'input', path: inputPath}],
                            outputs: [{outputIndex: 0, role: 'composite', path: outPath, encoding: 'pnm'}],
                        },
                        {
                            brokerRun,
                            cpuTokens: 1,
                            exclusivePage: true,
                            signal: abortController.signal,
                        },
                    ),
            )
            .catch((error: unknown) => {
                thrown = error;
            });

        await vi.waitFor(() => expect(terminateStarted).toBe(true));
        expect(stagedPartialPath).not.toBe('');
        expect(existsSync(stagedPartialPath)).toBe(true);
        expect(existsSync(outPath)).toBe(false);
        // Abort while worker exit for high-water recycling is still pending.
        abortController.abort(new DOMException('aborted during high-water recycle', 'AbortError'));
        recyclingWorker!.emit('exit', 0);
        await runPromise;

        expect(isAbortError(thrown)).toBe(true);
        expect(getUnprovenNativeTerminationDetail(thrown)).toBeUndefined();
        expect(existsSync(stagedPartialPath)).toBe(false);
        expect(existsSync(outPath)).toBe(false);
        expect(getScanCleanupEngineStatsForTests().liveWorkers).toBe(0);
        expect(broker.getSnapshot().active).toBe(0);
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
                resources: {cpuTokens: 1, estimatedResidentBytes: 64 * MIB, nativeProcesses: 0, ioWeight: 1},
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
                                attachments: [{role: 'input', path: inputPath}],
                                outputs: [{outputIndex: 0, role: 'composite', path: aliasPath, encoding: 'pnm'}],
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

        setScanCleanupEngineWorkerFactoryForTests((_workerPath, workerData) => {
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
                    moduleSha256: workerData.expectedSha256,
                    linearMemoryBytes: 4 * MIB,
                } satisfies TScanCleanupEngineWorkerReply);
            });
            return fake as unknown as Worker;
        });

        await broker.run(
            {
                ownerId: 'test:s4-preserve-preexisting',
                kind: 'ocr-preprocess',
                priority: 'user',
                resources: {cpuTokens: 1, estimatedResidentBytes: 64 * MIB, nativeProcesses: 0, ioWeight: 1},
            },
            async (brokerRun) => {
                let thrown: unknown;
                try {
                    await runScanCleanupEngineCall(
                        {
                            operation: 'render-page',
                            planesMode: 'raw',
                            requestJson: '{}',
                            attachments: [{role: 'input', path: inputPath}],
                            outputs: [{outputIndex: 0, role: 'composite', path: preExistingDest, encoding: 'pnm'}],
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
                resources: {cpuTokens: 1, estimatedResidentBytes: 128 * MIB, nativeProcesses: 0, ioWeight: 1},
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
                                {role: 'input', path: commentedP6Path},
                                {role: 'analysis', path: analysisP5Path},
                            ],
                            outputs: [{outputIndex: 0, role: 'composite', path: join(dir, 'out-1.pnm'), encoding: 'pnm'}],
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
                            attachments: [{role: 'input', path: corruptRasterPath}],
                            outputs: [{outputIndex: 0, role: 'composite', path: join(dir, 'out-2.pnm'), encoding: 'pnm'}],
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
                                attachments: [{role: 'input', path: hugeRasterPath}],
                                outputs: [{outputIndex: 0, role: 'composite', path: join(dir, 'out-3.pnm'), encoding: 'pnm'}],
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

    it('keeps a pre-existing destination intact and cleans up its partial when aborted during real Wasm worker teardown/recycling (S4)', async () => {
        const dir = await makeTempDir();
        const inputPath = join(dir, 'input-real.ppm');
        const destPath = join(dir, 'pre-existing-real.pnm');
        const originalDestBytes = Buffer.from('ORIGINAL-PRE-EXISTING-DESTINATION-BYTES\n', 'utf8');
        await writeFile(inputPath, createSyntheticTextPpm(160, 120));
        await writeFile(destPath, originalDestBytes);

        const abortController = new AbortController();
        let sawTeardownAbort = false;
        let sawPartialBeforeAbort = false;
        let destBytesAtTeardown: Buffer | null = null;

        // Run the REAL compiled Wasm worker and abort during worker completion/teardown (before main-thread commit).
        setScanCleanupEngineWorkerFactoryForTests((workerPath, workerData) => {
            const realWorker = new Worker(workerPath, {workerData});
            const originalTerminate = realWorker.terminate.bind(realWorker);
            realWorker.terminate = async () => {
                if (!sawTeardownAbort) {
                    sawTeardownAbort = true;
                    const entries = await readdir(dir);
                    sawPartialBeforeAbort = entries.some((name) => name.startsWith('pre-existing-real.pnm.partial-'));
                    destBytesAtTeardown = await readFile(destPath);
                    abortController.abort(new DOMException('aborted during real worker completion teardown', 'AbortError'));
                }
                return originalTerminate();
            };
            return realWorker;
        });

        const broker = createTestBroker();
        let thrown: unknown;
        try {
            await broker.run(
                {
                    ownerId: 'test:s4-real-wasm-abort',
                    kind: 'ocr-preprocess',
                    priority: 'user',
                    resources: {cpuTokens: 1, estimatedResidentBytes: 128 * MIB, nativeProcesses: 0, ioWeight: 1},
                },
                async (brokerRun) =>
                    runScanCleanupEngineCall(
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
                            outputs: [{outputIndex: 0, role: 'composite', path: destPath, encoding: 'pnm'}],
                        },
                        {
                            brokerRun,
                            cpuTokens: 1,
                            exclusivePage: true,
                            signal: abortController.signal,
                            timeoutMs: 30_000,
                        },
                    ),
            );
        } catch (error) {
            thrown = error;
        }

        expect(sawTeardownAbort).toBe(true);
        expect(sawPartialBeforeAbort).toBe(true);
        expect(destBytesAtTeardown).toEqual(originalDestBytes);
        expect(isAbortError(thrown)).toBe(true);
        expect(getUnprovenNativeTerminationDetail(thrown)).toBeUndefined();
        expect(existsSync(destPath)).toBe(true);
        expect(await readFile(destPath)).toEqual(originalDestBytes);
        const remainingEntries = await readdir(dir);
        expect(remainingEntries.some((name) => name.includes('.partial-'))).toBe(false);
        expect(getScanCleanupEngineStatsForTests().liveWorkers).toBe(0);
        expect(broker.getSnapshot().active).toBe(0);
    });

    it('keeps broker lease active while a spawned worker is alive if a queued sibling aborts Promise.all (S9)', async () => {
        const dir = await makeTempDir();
        const inputPath = join(dir, 'tiny.ppm');
        await writeFile(inputPath, createSyntheticTextPpm(32, 32));
        const identity = (await getScanCleanupEngineIdentity())!;

        const firstDispatched = Promise.withResolvers<void>();
        const releaseFirstWorker = Promise.withResolvers<void>();
        let emitFirstProgress: (() => void) | null = null;
        let firstCallPromise: Promise<unknown> | null = null;

        setScanCleanupEngineWorkerFactoryForTests((_workerPath, workerData) => {
            const fake = new FakeEngineWorker(async (rawMessage, self) => {
                const msg = rawMessage as IScanCleanupEngineWorkerCallMessage;
                emitFirstProgress = () => {
                    self.emit('message', {
                        type: 'progress',
                        callId: msg.callId,
                        stage: 'decode',
                        completed: 0,
                        total: 1,
                    } satisfies TScanCleanupEngineWorkerReply);
                };
                firstDispatched.resolve();
                await releaseFirstWorker.promise;
                const destPath = msg.request.outputs![0]!.path;
                const partialPath = createScanCleanupEnginePartialPath(destPath, msg.callId);
                await writeFile(partialPath, 'P5\n32 32\n255\n' + 's'.repeat(32 * 32));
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
                        timings: {totalMs: 1, ioReadMs: 0, wasmRunMs: 1, ioWriteMs: 0},
                    },
                } satisfies TScanCleanupEngineWorkerReply);
            });
            queueMicrotask(() => {
                fake.emit('message', {
                    type: 'ready',
                    moduleSha256: workerData.expectedSha256,
                    linearMemoryBytes: 4 * MIB,
                } satisfies TScanCleanupEngineWorkerReply);
            });
            return fake as unknown as Worker;
        });

        const broker = createTestBroker();
        const queuedAbort = new AbortController();
        let brokerRunError: unknown;
        try {
            await broker.run(
                {
                    ownerId: 'test:s9-spawn-proof',
                    kind: 'ocr-preprocess',
                    priority: 'user',
                    resources: {cpuTokens: 1, estimatedResidentBytes: 64 * MIB, nativeProcesses: 0, ioWeight: 1},
                },
                async (brokerRun) => {
                    const call1 = runScanCleanupEngineCall(
                        {
                            operation: 'render-page',
                            planesMode: 'raw',
                            requestJson: '{}',
                            attachments: [{role: 'input', path: inputPath}],
                            outputs: [{outputIndex: 0, role: 'composite', path: join(dir, 's9-1.pnm'), encoding: 'pnm'}],
                        },
                        {
                            brokerRun,
                            cpuTokens: 1,
                            exclusivePage: false,
                            signal: new AbortController().signal,
                            onProgress: () => {
                                queuedAbort.abort(new DOMException('cancel queued sibling on progress', 'AbortError'));
                            },
                        },
                    );
                    firstCallPromise = call1;
                    await firstDispatched.promise;

                    const call2 = runScanCleanupEngineCall(
                        {
                            operation: 'render-page',
                            planesMode: 'raw',
                            requestJson: '{}',
                            attachments: [{role: 'input', path: inputPath}],
                            outputs: [{outputIndex: 0, role: 'composite', path: join(dir, 's9-2.pnm'), encoding: 'pnm'}],
                        },
                        {
                            brokerRun,
                            cpuTokens: 1,
                            exclusivePage: false,
                            signal: queuedAbort.signal,
                        },
                    );
                    // Wait a tick for call 2 to finish preflight and queue on the 1-token slot, then emit progress.
                    await new Promise((resolveTick) => setTimeout(resolveTick, 20));
                    emitFirstProgress!();
                    await Promise.all([call1, call2]);
                },
            );
        } catch (error) {
            brokerRunError = error;
        }

        // `broker.run` rejected from call 2's abort, but MUST keep the lease active while worker 1 is still alive!
        expect(isAbortError(brokerRunError)).toBe(true);
        await new Promise((resolveTick) => setTimeout(resolveTick, 20));
        expect(getScanCleanupEngineStatsForTests().liveWorkers).toBe(1);
        expect(broker.getSnapshot().active).toBe(1);

        // Once worker 1 finishes and exits, the retained broker lease releases cleanly.
        releaseFirstWorker.resolve();
        await firstCallPromise;
        await vi.waitFor(() => expect(broker.getSnapshot().active).toBe(0));
        expect(getScanCleanupEngineStatsForTests().liveWorkers).toBe(0);

        // Also verify `withScanCleanupEngineSession` terminates and joins an active worker before
        // throwing when a queued sibling aborts `Promise.all`.
        const sessionFirstDispatched = Promise.withResolvers<void>();
        let emitSessionProgress: (() => void) | null = null;
        let sessionWorkerTerminated = false;
        setScanCleanupEngineWorkerFactoryForTests((_workerPath, workerData) => {
            const fake = new FakeEngineWorker(
                async (rawMessage, self) => {
                    const msg = rawMessage as IScanCleanupEngineWorkerCallMessage;
                    emitSessionProgress = () => {
                        self.emit('message', {
                            type: 'progress',
                            callId: msg.callId,
                            stage: 'decode',
                            completed: 0,
                            total: 1,
                        } satisfies TScanCleanupEngineWorkerReply);
                    };
                    sessionFirstDispatched.resolve();
                },
                async (self) => {
                    sessionWorkerTerminated = true;
                    self.emit('exit', 1);
                    return 1;
                },
            );
            queueMicrotask(() => {
                fake.emit('message', {
                    type: 'ready',
                    moduleSha256: workerData.expectedSha256,
                    linearMemoryBytes: 4 * MIB,
                } satisfies TScanCleanupEngineWorkerReply);
            });
            return fake as unknown as Worker;
        });

        const sessionQueuedAbort = new AbortController();
        let sessionError: unknown;
        try {
            await broker.run(
                {
                    ownerId: 'test:s9-session-teardown',
                    kind: 'ocr-preprocess',
                    priority: 'user',
                    resources: {cpuTokens: 1, estimatedResidentBytes: 64 * MIB, nativeProcesses: 0, ioWeight: 1},
                },
                async (brokerRun) =>
                    withScanCleanupEngineSession(brokerRun, async (sessionBrokerRun) => {
                        const call1 = runScanCleanupEngineCall(
                            {
                                operation: 'render-page',
                                planesMode: 'raw',
                                requestJson: '{}',
                                attachments: [{role: 'input', path: inputPath}],
                                outputs: [{outputIndex: 0, role: 'composite', path: join(dir, 's9-s1.pnm'), encoding: 'pnm'}],
                            },
                            {
                                brokerRun: sessionBrokerRun,
                                cpuTokens: 1,
                                exclusivePage: false,
                                signal: new AbortController().signal,
                                onProgress: () => {
                                    sessionQueuedAbort.abort(new DOMException('cancel session sibling', 'AbortError'));
                                },
                            },
                        );
                        await sessionFirstDispatched.promise;
                        const call2 = runScanCleanupEngineCall(
                            {
                                operation: 'render-page',
                                planesMode: 'raw',
                                requestJson: '{}',
                                attachments: [{role: 'input', path: inputPath}],
                                outputs: [{outputIndex: 0, role: 'composite', path: join(dir, 's9-s2.pnm'), encoding: 'pnm'}],
                            },
                            {
                                brokerRun: sessionBrokerRun,
                                cpuTokens: 1,
                                exclusivePage: false,
                                signal: sessionQueuedAbort.signal,
                            },
                        );
                        await new Promise((resolveTick) => setTimeout(resolveTick, 20));
                        emitSessionProgress!();
                        await Promise.all([call1, call2]);
                    }),
            );
        } catch (error) {
            sessionError = error;
        }
        expect(isAbortError(sessionError)).toBe(true);
        expect(sessionWorkerTerminated).toBe(true);
        expect(getScanCleanupEngineStatsForTests().liveWorkers).toBe(0);
        expect(broker.getSnapshot().active).toBe(0);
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
                    resources: {cpuTokens: 1, estimatedResidentBytes: 128 * MIB, nativeProcesses: 0, ioWeight: 1},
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
                            attachments: [{role: 'input', path: inputPath}],
                            outputs: [
                                {outputIndex: 0, role: 'composite', path: leftNewPath, encoding: 'pnm'},
                                {outputIndex: 1, role: 'composite', path: rightDirPath, encoding: 'pnm'},
                            ],
                        },
                        {brokerRun, cpuTokens: 1, exclusivePage: true, signal: new AbortController().signal, timeoutMs: 30_000},
                    ),
            ),
        ).rejects.toMatchObject({code: 'EISDIR'});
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
                    resources: {cpuTokens: 1, estimatedResidentBytes: 128 * MIB, nativeProcesses: 0, ioWeight: 1},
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
                            attachments: [{role: 'input', path: inputPath}],
                            outputs: [
                                {outputIndex: 0, role: 'composite', path: leftPreExistingPath, encoding: 'pnm'},
                                {outputIndex: 1, role: 'composite', path: rightDirPath, encoding: 'pnm'},
                            ],
                        },
                        {brokerRun, cpuTokens: 1, exclusivePage: true, signal: new AbortController().signal, timeoutMs: 30_000},
                    ),
            ),
        ).rejects.toMatchObject({code: 'EISDIR'});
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
});
