import {createHash} from 'node:crypto';
import {EventEmitter} from 'node:events';
import {existsSync} from 'node:fs';
import {mkdtemp, readdir, readFile, rm, writeFile} from 'node:fs/promises';
import {tmpdir} from 'node:os';
import {join} from 'node:path';
import {Worker} from 'node:worker_threads';
import {afterAll, afterEach, beforeAll, beforeEach, describe, expect, it, vi} from 'vitest';
import {createOcrScanCleanupOptions} from '@contracts/scan-cleanup/ocrPreprocessing';
import {
    resolveScanCleanupEngineLayeredRenderResources,
    resolveScanCleanupEngineOcrPreprocessResources,
    SCAN_CLEANUP_ENGINE_HIGH_WATER_LINEAR_MEMORY_BYTES,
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
    withScanCleanupEngineSession,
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
    createScanCleanupEnginePartialPath,
    isScanCleanupEngineError,
    type IScanCleanupEngineProgress,
    type IScanCleanupEngineRequest,
    type IScanCleanupEngineThreadsControllerWorkerData,
    type IScanCleanupEngineThreadWorkerData,
    type TScanCleanupEngineThreadsControllerReply,
} from '@electron/features/scan-cleanup/engine/scanCleanupEngineProtocol';
import {prepareOcrPageRasterFile} from '@electron/features/ocr/pipeline/tryPreprocessOcrImage';
import {JobBroker} from '@electron/resources/jobBroker';
import {isAbortError} from '@electron/utils/abort';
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

    it('produces byte-identical outputs to Host A at 1 thread and 4 threads and selects Host A vs Host B per D04', async () => {
        const dir = await makeTempDir();
        const singleInput = join(dir, 'page.ppm');
        const spreadInput = join(dir, 'spread.ppm');
        await writeFile(singleInput, createSyntheticTextPpm(280, 360, false));
        await writeFile(spreadInput, createSyntheticTextPpm(520, 320, true));

        const broker = createTestBroker();
        await broker.run(
            {
                ownerId: 'test:parity',
                kind: 'ocr-preprocess',
                priority: 'user',
                resources: {cpuTokens: 4, estimatedResidentBytes: 512 * MIB, nativeProcesses: 0, ioWeight: 1},
            },
            async (brokerRun) => {
                const cases: Array<{
                    name: string;
                    makeRequest: (outPrefix: string) => IScanCleanupEngineRequest;
                    outputFiles: (outPrefix: string) => string[];
                }> = [
                    {
                        name: 'ocr-clean-pnm',
                        makeRequest: (prefix) => ({
                            operation: 'render-page',
                            planesMode: 'raw',
                            requestJson: JSON.stringify({
                                options: createOcrScanCleanupOptions('clean', 300),
                                sourcePageIndex: 0,
                                canvasScope: 'page',
                                renderMode: 'preview',
                            }),
                            attachments: [{role: 'input', path: singleInput}],
                            outputs: [{outputIndex: 0, role: 'composite', path: `${prefix}.pnm`, encoding: 'pnm'}],
                        }),
                        outputFiles: (prefix) => [`${prefix}.pnm`],
                    },
                    {
                        name: 'ocr-polarity-only-pnm',
                        makeRequest: (prefix) => ({
                            operation: 'render-page',
                            planesMode: 'raw',
                            requestJson: JSON.stringify({
                                options: createOcrScanCleanupOptions('polarity-only', 300),
                                sourcePageIndex: 0,
                                canvasScope: 'page',
                                renderMode: 'preview',
                            }),
                            attachments: [{role: 'input', path: singleInput}],
                            outputs: [{outputIndex: 0, role: 'composite', path: `${prefix}.pnm`, encoding: 'pnm'}],
                        }),
                        outputFiles: (prefix) => [`${prefix}.pnm`],
                    },
                    {
                        name: 'spread-encoded-png',
                        makeRequest: (prefix) => ({
                            operation: 'render-page',
                            planesMode: 'encoded',
                            requestJson: JSON.stringify({
                                options: {
                                    ...createOcrScanCleanupOptions('clean', 300),
                                    ocrMode: false,
                                    matchPageSize: false,
                                    layout: 'force-two-page',
                                    outputMode: 'bw',
                                },
                                sourcePageIndex: 0,
                                canvasScope: 'page',
                                renderMode: 'preview',
                            }),
                            attachments: [{role: 'input', path: spreadInput}],
                            outputs: [
                                {outputIndex: 0, role: 'composite', path: `${prefix}-left.png`, encoding: 'png'},
                                {outputIndex: 1, role: 'composite', path: `${prefix}-right.png`, encoding: 'png'},
                            ],
                        }),
                        outputFiles: (prefix) => [`${prefix}-left.png`, `${prefix}-right.png`],
                    },
                    {
                        name: 'analyze-page',
                        makeRequest: () => ({
                            operation: 'analyze-page',
                            planesMode: 'raw',
                            requestJson: JSON.stringify({
                                options: {
                                    ...createOcrScanCleanupOptions('clean', 300),
                                    ocrMode: false,
                                },
                                sourcePageIndex: 0,
                                canvasScope: 'page',
                                analysisPurpose: 'page-plan',
                            }),
                            attachments: [{role: 'input', path: singleInput}],
                        }),
                        outputFiles: () => [],
                    },
                ];

                for (const testCase of cases) {
                    const hostAPrefix = join(dir, `${testCase.name}-host-a`);
                    const hostB1Prefix = join(dir, `${testCase.name}-host-b-1`);
                    const hostB4Prefix = join(dir, `${testCase.name}-host-b-4`);

                    // Host A (exclusivePage: false with 4 tokens must still choose Host A per D04).
                    const hostAResult = await runScanCleanupEngineCall(testCase.makeRequest(hostAPrefix), {
                        brokerRun,
                        cpuTokens: 4,
                        exclusivePage: false,
                        signal: new AbortController().signal,
                    });
                    expect(hostAResult.variant).toBe('single');

                    // Host B at 1 thread (via test override) for 1-thread parity verification.
                    setScanCleanupEngineThreadsTestOptionsForTests({forceThreads: 1});
                    const hostB1Result = await runScanCleanupEngineCall(testCase.makeRequest(hostB1Prefix), {
                        brokerRun,
                        cpuTokens: 4,
                        exclusivePage: true,
                        signal: new AbortController().signal,
                    });
                    setScanCleanupEngineThreadsTestOptionsForTests(null);
                    expect(hostB1Result.variant).toBe('threads');

                    // Host B at 4 threads (production D04 selection: exclusivePage=true, cpuTokens=4).
                    const stages: IScanCleanupEngineProgress['stage'][] = [];
                    const hostB4Result = await runScanCleanupEngineCall(testCase.makeRequest(hostB4Prefix), {
                        brokerRun,
                        cpuTokens: 4,
                        exclusivePage: true,
                        signal: new AbortController().signal,
                        onProgress: (progress) => {
                            stages.push(progress.stage);
                        },
                    });
                    expect(hostB4Result.variant).toBe('threads');
                    expect(stages.length).toBeGreaterThan(0);

                    // Byte-identical outputs and metadata JSON across Host A, Host B (1 thread), and Host B (4 threads).
                    expect(hostB1Result.pageMetadataJson).toBe(hostAResult.pageMetadataJson);
                    expect(hostB4Result.pageMetadataJson).toBe(hostAResult.pageMetadataJson);
                    expect(hostB1Result.detailsJson).toBe(hostAResult.detailsJson);
                    expect(hostB4Result.detailsJson).toBe(hostAResult.detailsJson);
                    expect(hostB1Result.outputs.map((o) => o.metadataJson)).toEqual(hostAResult.outputs.map((o) => o.metadataJson));
                    expect(hostB4Result.outputs.map((o) => o.metadataJson)).toEqual(hostAResult.outputs.map((o) => o.metadataJson));

                    const filesA = testCase.outputFiles(hostAPrefix);
                    const filesB1 = testCase.outputFiles(hostB1Prefix);
                    const filesB4 = testCase.outputFiles(hostB4Prefix);
                    for (let i = 0; i < filesA.length; i += 1) {
                        const bytesA = await readFile(filesA[i]!);
                        const bytesB1 = await readFile(filesB1[i]!);
                        const bytesB4 = await readFile(filesB4[i]!);
                        expect(bytesB1.equals(bytesA), `${testCase.name} 1-thread output ${i}`).toBe(true);
                        expect(bytesB4.equals(bytesA), `${testCase.name} 4-thread output ${i}`).toBe(true);
                    }
                }
            },
        );
        expect(getScanCleanupEngineStatsForTests().liveWorkers).toBe(0);
        expect(broker.getSnapshot().active).toBe(0);
    });

    it('fails cleanly without hanging on constrained-memory thread fault and exits all 5 workers', async () => {
        const dir = await makeTempDir();
        const inputPath = join(dir, 'oom-page.ppm');
        const outputPath = join(dir, 'oom-out.pnm');
        // 1,600 x 2,000 RGB needs ~30+ MiB during clean; 16 MiB (256 pages) forces a pool thread OOM trap.
        await writeFile(inputPath, createSyntheticTextPpm(1_600, 2_000));

        const spawnedWorkers: Array<{role: 'controller' | 'thread'; exited: boolean}> = [];
        setScanCleanupEngineThreadsWorkerFactoriesForTests({
            controller: (workerPath: string, workerData: IScanCleanupEngineThreadsControllerWorkerData) => {
                const w = new Worker(workerPath, {workerData});
                const record = {role: 'controller' as const, exited: false};
                spawnedWorkers.push(record);
                w.once('exit', () => {
                    record.exited = true;
                });
                return w;
            },
            thread: (workerPath: string, workerData: IScanCleanupEngineThreadWorkerData) => {
                const w = new Worker(workerPath, {workerData});
                const record = {role: 'thread' as const, exited: false};
                spawnedWorkers.push(record);
                w.once('exit', () => {
                    record.exited = true;
                });
                return w;
            },
        });
        setScanCleanupEngineThreadsTestOptionsForTests({maximumMemoryPages: 256});

        const broker = createTestBroker();
        await broker.run(
            {
                ownerId: 'test:thread-fault-oom',
                kind: 'ocr-preprocess',
                priority: 'user',
                resources: {cpuTokens: 4, estimatedResidentBytes: 512 * MIB, nativeProcesses: 0, ioWeight: 1},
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
                            outputs: [{outputIndex: 0, role: 'composite', path: outputPath, encoding: 'pnm'}],
                        },
                        {
                            brokerRun,
                            cpuTokens: 4,
                            exclusivePage: true,
                            signal: new AbortController().signal,
                            timeoutMs: 10_000,
                        },
                    );
                } catch (error) {
                    thrown = error;
                }
                expect(isScanCleanupEngineError(thrown)).toBe(true);
                expect((thrown as Error).message).toMatch(/RuntimeError|faulted|allocate/u);
                expect(getUnprovenNativeTerminationDetail(thrown)).toBeUndefined();
                expect(spawnedWorkers).toHaveLength(5);
                expect(spawnedWorkers.every((entry) => entry.exited)).toBe(true);
                expect(getScanCleanupEngineStatsForTests().liveWorkers).toBe(0);
                expect(existsSync(outputPath)).toBe(false);
            },
        );
        expect(broker.getSnapshot().active).toBe(0);
    });

    it('K1: abort mid-compute and 100 ms deadline each prove all 5 exits (1 controller + 4 threads) and clean partials', async () => {
        const dir = await makeTempDir();
        const inputPath = join(dir, 'heavy.ppm');
        const outputPath = join(dir, 'heavy-out.pnm');
        const preExistingOutputPath = join(dir, 'existing-out.pnm');
        const originalBytes = Buffer.from('PRESERVE_ME');
        await writeFile(inputPath, createSyntheticTextPpm(2_400, 3_200));
        await writeFile(preExistingOutputPath, originalBytes);

        const trackSpawns = () => {
            const entries: Array<{role: 'controller' | 'thread'; exited: boolean}> = [];
            setScanCleanupEngineThreadsWorkerFactoriesForTests({
                controller: (workerPath: string, workerData: IScanCleanupEngineThreadsControllerWorkerData) => {
                    const w = new Worker(workerPath, {workerData});
                    const rec = {role: 'controller' as const, exited: false};
                    entries.push(rec);
                    w.once('exit', () => {
                        rec.exited = true;
                    });
                    return w;
                },
                thread: (workerPath: string, workerData: IScanCleanupEngineThreadWorkerData) => {
                    const w = new Worker(workerPath, {workerData});
                    const rec = {role: 'thread' as const, exited: false};
                    entries.push(rec);
                    w.once('exit', () => {
                        rec.exited = true;
                    });
                    return w;
                },
            });
            return entries;
        };

        const broker = createTestBroker();

        // 1) Abort mid-compute on first progress event.
        const abortEntries = trackSpawns();
        const abortController = new AbortController();
        await broker.run(
            {
                ownerId: 'test:k1-abort',
                kind: 'ocr-preprocess',
                priority: 'user',
                resources: {cpuTokens: 4, estimatedResidentBytes: 1 * GIB, nativeProcesses: 0, ioWeight: 1},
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
                            outputs: [{outputIndex: 0, role: 'composite', path: preExistingOutputPath, encoding: 'pnm'}],
                        },
                        {
                            brokerRun,
                            cpuTokens: 4,
                            exclusivePage: true,
                            signal: abortController.signal,
                            onProgress: () => {
                                abortController.abort(new DOMException('mid-compute abort', 'AbortError'));
                            },
                        },
                    );
                } catch (error) {
                    thrown = error;
                }
                expect(isAbortError(thrown)).toBe(true);
                expect(getUnprovenNativeTerminationDetail(thrown)).toBeUndefined();
                expect(abortEntries).toHaveLength(5);
                expect(abortEntries.filter((e) => e.role === 'controller')).toHaveLength(1);
                expect(abortEntries.filter((e) => e.role === 'thread')).toHaveLength(4);
                expect(abortEntries.every((e) => e.exited)).toBe(true);
                expect(getScanCleanupEngineStatsForTests().liveWorkers).toBe(0);
            },
        );
        expect(broker.getSnapshot().active).toBe(0);
        // Pre-existing destination must be completely untouched and zero partials left behind.
        expect((await readFile(preExistingOutputPath)).equals(originalBytes)).toBe(true);
        expect((await readdir(dir)).filter((name) => name.includes('.partial-'))).toEqual([]);

        // 2) 100 ms deadline mid-compute.
        const deadlineEntries = trackSpawns();
        await broker.run(
            {
                ownerId: 'test:k1-deadline',
                kind: 'ocr-preprocess',
                priority: 'user',
                resources: {cpuTokens: 4, estimatedResidentBytes: 1 * GIB, nativeProcesses: 0, ioWeight: 1},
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
                            outputs: [{outputIndex: 0, role: 'composite', path: outputPath, encoding: 'pnm'}],
                        },
                        {
                            brokerRun,
                            cpuTokens: 4,
                            exclusivePage: true,
                            signal: new AbortController().signal,
                            timeoutMs: 100,
                        },
                    );
                } catch (error) {
                    thrown = error;
                }
                expect(thrown).toBeInstanceOf(Error);
                expect((thrown as Error).message).toMatch(/timed out/u);
                expect(getUnprovenNativeTerminationDetail(thrown)).toBeUndefined();
                expect(deadlineEntries).toHaveLength(5);
                expect(deadlineEntries.every((e) => e.exited)).toBe(true);
                expect(getScanCleanupEngineStatsForTests().liveWorkers).toBe(0);
            },
        );
        expect(broker.getSnapshot().active).toBe(0);
        expect(existsSync(outputPath)).toBe(false);
        expect((await readdir(dir)).filter((name) => name.includes('.partial-'))).toEqual([]);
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

    it('reuses warm <=256 MiB Host B sessions without respawning workers', async () => {
        const dir = await makeTempDir();
        const smallInput = join(dir, 'small.ppm');
        await writeFile(smallInput, createSyntheticTextPpm(320, 420));

        const broker = createTestBroker();
        await broker.run(
            {
                ownerId: 'test:d05-session',
                kind: 'ocr-preprocess',
                priority: 'user',
                resources: {cpuTokens: 4, estimatedResidentBytes: 1 * GIB, nativeProcesses: 0, ioWeight: 1},
            },
            async (brokerRun) => {
                await withScanCleanupEngineSession(brokerRun, async (sessionRun) => {
                    const out1 = join(dir, 'small-1.pnm');
                    const out2 = join(dir, 'small-2.pnm');
                    const makeReq = (outPath: string): IScanCleanupEngineRequest => ({
                        operation: 'render-page',
                        planesMode: 'raw',
                        requestJson: JSON.stringify({
                            options: createOcrScanCleanupOptions('clean', 300),
                            sourcePageIndex: 0,
                            canvasScope: 'page',
                            renderMode: 'preview',
                        }),
                        attachments: [{role: 'input', path: smallInput}],
                        outputs: [{outputIndex: 0, role: 'composite', path: outPath, encoding: 'pnm'}],
                    });

                    const res1 = await runScanCleanupEngineCall(makeReq(out1), {
                        brokerRun: sessionRun,
                        cpuTokens: 4,
                        exclusivePage: true,
                        signal: new AbortController().signal,
                    });
                    expect(res1.variant).toBe('threads');
                    expect(res1.linearMemoryBytes).toBeLessThanOrEqual(SCAN_CLEANUP_ENGINE_HIGH_WATER_LINEAR_MEMORY_BYTES);
                    expect(getScanCleanupEngineStatsForTests()).toEqual({
                        liveWorkers: 5,
                        totalWorkersSpawned: 5,
                        totalWorkersRecycled: 0,
                    });

                    const res2 = await runScanCleanupEngineCall(makeReq(out2), {
                        brokerRun: sessionRun,
                        cpuTokens: 4,
                        exclusivePage: true,
                        signal: new AbortController().signal,
                    });
                    expect(res2.variant).toBe('threads');
                    // Reused the same 5-worker group without spawning new workers.
                    expect(getScanCleanupEngineStatsForTests()).toEqual({
                        liveWorkers: 5,
                        totalWorkersSpawned: 5,
                        totalWorkersRecycled: 0,
                    });
                });
                // Closing the session terminates all 5 workers cleanly.
                expect(getScanCleanupEngineStatsForTests().liveWorkers).toBe(0);
            },
        );
        expect(broker.getSnapshot().active).toBe(0);
    });

    describe('D05 >256 MiB high-water recycling', () => {
        let recycleDir = '';
        let largeInput = '';

        beforeAll(async () => {
            recycleDir = await mkdtemp(join(tmpdir(), 'evb-sc-d05-recycle-'));
            largeInput = join(recycleDir, 'large.ppm');
            // Polarity-only render on a large raster crosses > 256 MiB shared linear memory without heavy clean-pass morphology.
            await writeFile(largeInput, createSyntheticTextPpm(4_600, 5_600));
        });

        afterAll(async () => {
            if (recycleDir) {
                await rm(recycleDir, {recursive: true, force: true});
            }
        });

        it('applies D05 >256 MiB high-water recycling to Host B shared linear memory', async () => {
            const broker = createTestBroker();
            // Verify > 256 MiB shared linear memory recycles all 5 workers immediately inside a session.
            resetScanCleanupEngineStatsForTests();
            await broker.run(
                {
                    ownerId: 'test:d05-recycle',
                    kind: 'ocr-preprocess',
                    priority: 'user',
                    resources: {cpuTokens: 4, estimatedResidentBytes: 2 * GIB, nativeProcesses: 0, ioWeight: 1},
                },
                async (brokerRun) => {
                    await withScanCleanupEngineSession(brokerRun, async (sessionRun) => {
                        const outLarge = join(recycleDir, 'large-out.pnm');
                        const resLarge = await runScanCleanupEngineCall(
                            {
                                operation: 'render-page',
                                planesMode: 'raw',
                                requestJson: JSON.stringify({
                                    options: createOcrScanCleanupOptions('polarity-only', 150),
                                    sourcePageIndex: 0,
                                    canvasScope: 'page',
                                    renderMode: 'preview',
                                }),
                                attachments: [{role: 'input', path: largeInput}],
                                outputs: [{outputIndex: 0, role: 'composite', path: outLarge, encoding: 'pnm'}],
                            },
                            {
                                brokerRun: sessionRun,
                                cpuTokens: 4,
                                exclusivePage: true,
                                signal: new AbortController().signal,
                            },
                        );
                        expect(resLarge.variant).toBe('threads');
                        expect(resLarge.linearMemoryBytes).toBeGreaterThan(SCAN_CLEANUP_ENGINE_HIGH_WATER_LINEAR_MEMORY_BYTES);
                        expect(getScanCleanupEngineStatsForTests().totalWorkersRecycled).toBe(1);
                        expect(getScanCleanupEngineStatsForTests().liveWorkers).toBe(0);
                        expect(existsSync(outLarge)).toBe(true);
                    });
                },
            );
            expect(broker.getSnapshot().active).toBe(0);
        });
    });

    it('preserves S12 partial rollback on Host B multi-output commit failure without deleting pre-existing destinations', async () => {
        const dir = await makeTempDir();
        const spreadInput = join(dir, 'spread-s12.ppm');
        await writeFile(spreadInput, createSyntheticTextPpm(640, 420, true));

        const newFirstOut = join(dir, 'left-new.png');
        const badSecondOut = join(dir, 'missing-subdir', 'right.png');
        const broker = createTestBroker();

        await broker.run(
            {
                ownerId: 'test:s12-host-b',
                kind: 'ocr-preprocess',
                priority: 'user',
                resources: {cpuTokens: 4, estimatedResidentBytes: 512 * MIB, nativeProcesses: 0, ioWeight: 1},
            },
            async (brokerRun) => {
                const secondDestDir = join(dir, 'second-is-a-directory');
                await import('node:fs/promises').then(({mkdir}) => mkdir(secondDestDir));

                // Case A: newly created first destination + second destination is an existing directory (commit rename fails EISDIR).
                let thrown: unknown;
                try {
                    await runScanCleanupEngineCall(
                        {
                            operation: 'render-page',
                            planesMode: 'encoded',
                            requestJson: JSON.stringify({
                                options: {
                                    ...createOcrScanCleanupOptions('clean', 300),
                                    ocrMode: false,
                                    matchPageSize: false,
                                    layout: 'force-two-page',
                                    outputMode: 'bw',
                                },
                                sourcePageIndex: 0,
                                canvasScope: 'page',
                                renderMode: 'preview',
                            }),
                            attachments: [{role: 'input', path: spreadInput}],
                            outputs: [
                                {outputIndex: 0, role: 'composite', path: newFirstOut, encoding: 'png'},
                                {outputIndex: 1, role: 'composite', path: secondDestDir, encoding: 'png'},
                            ],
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
                expect(thrown).toBeInstanceOf(Error);
                expect((thrown as NodeJS.ErrnoException).code).toMatch(/EISDIR|EPERM|EACCES|ENOTEMPTY/u);
                // Newly created first output was rolled back!
                expect(existsSync(newFirstOut)).toBe(false);
                // No stray partials remain!
                expect((await readdir(dir)).filter((name) => name.includes('.partial-'))).toEqual([]);
                expect(existsSync(badSecondOut)).toBe(false);
                expect(getScanCleanupEngineStatsForTests().liveWorkers).toBe(0);

                // Case B: pre-existing first destination stays untouched when second destination commit fails.
                const preExistingFirst = join(dir, 'left-existing.png');
                const originalBytes = Buffer.from('KEEP_PRE_EXISTING_FIRST');
                await writeFile(preExistingFirst, originalBytes);
                let thrown2: unknown;
                try {
                    await runScanCleanupEngineCall(
                        {
                            operation: 'render-page',
                            planesMode: 'encoded',
                            requestJson: JSON.stringify({
                                options: {
                                    ...createOcrScanCleanupOptions('clean', 300),
                                    ocrMode: false,
                                    matchPageSize: false,
                                    layout: 'force-two-page',
                                    outputMode: 'bw',
                                },
                                sourcePageIndex: 0,
                                canvasScope: 'page',
                                renderMode: 'preview',
                            }),
                            attachments: [{role: 'input', path: spreadInput}],
                            outputs: [
                                {outputIndex: 0, role: 'composite', path: preExistingFirst, encoding: 'png'},
                                {outputIndex: 1, role: 'composite', path: secondDestDir, encoding: 'png'},
                            ],
                        },
                        {
                            brokerRun,
                            cpuTokens: 4,
                            exclusivePage: true,
                            signal: new AbortController().signal,
                        },
                    );
                } catch (error) {
                    thrown2 = error;
                }
                expect(thrown2).toBeInstanceOf(Error);
                // Pre-existing destination was NOT unlinked by rollback.
                expect(existsSync(preExistingFirst)).toBe(true);
                expect((await readdir(dir)).filter((name) => name.includes('.partial-'))).toEqual([]);
                expect(getScanCleanupEngineStatsForTests().liveWorkers).toBe(0);
            },
        );
        expect(broker.getSnapshot().active).toBe(0);
    });

    it('routes single-lane clean OCR preprocessing through Host B and multi-lane through Host A with variant diagnostics', async () => {
        const dir = await makeTempDir();
        const singleLaneInput = join(dir, 'ocr-single.ppm');
        const multiLaneInput = join(dir, 'ocr-multi.ppm');
        const pageBytes = createSyntheticTextPpm(420, 560);
        await writeFile(singleLaneInput, pageBytes);
        await writeFile(multiLaneInput, pageBytes);

        const broker = createTestBroker(6);
        const singleLogs: string[] = [];
        const singlePrepared = await prepareOcrPageRasterFile({
            renderedPath: singleLaneInput,
            pageNumber: 1,
            dpi: 300,
            cleanupMode: 'clean',
            cleanupThreads: 4,
            broker,
            brokerOwnerId: 'ocr:single-lane',
            log: (_level, message) => singleLogs.push(message),
            signal: new AbortController().signal,
        });
        expect(singlePrepared.preprocessVariant).toBe('threads');
        expect(singlePrepared.diagnostic).toBeUndefined();
        expect(singleLogs.some((line) => line.includes('variant=threads'))).toBe(true);

        const multiLogs: string[] = [];
        const multiPrepared = await prepareOcrPageRasterFile({
            renderedPath: multiLaneInput,
            pageNumber: 1,
            dpi: 300,
            cleanupMode: 'clean',
            cleanupThreads: 1,
            broker,
            brokerOwnerId: 'ocr:multi-lane',
            log: (_level, message) => multiLogs.push(message),
            signal: new AbortController().signal,
        });
        expect(multiPrepared.preprocessVariant).toBe('single');
        expect(multiPrepared.diagnostic).toBeUndefined();
        expect(multiLogs.some((line) => line.includes('variant=single'))).toBe(true);

        // Cleaned pixels from Host B and Host A are byte-identical.
        const singleCleanBytes = await readFile(singlePrepared.image.path);
        const multiCleanBytes = await readFile(multiPrepared.image.path);
        expect(singleCleanBytes.equals(multiCleanBytes)).toBe(true);
        expect(getScanCleanupEngineStatsForTests().liveWorkers).toBe(0);
        expect(broker.getSnapshot().active).toBe(0);
    });

    it('keeps partial path helper deterministic for Host B call staging', () => {
        expect(createScanCleanupEnginePartialPath('/tmp/out.pnm', 42)).toBe('/tmp/out.pnm.partial-42');
    });

    it('S1: joins warm Host B teardown on idle controller or Rayon exit and propagates unproven termination at session close', async () => {
        const dir = await makeTempDir();
        const inputPath = join(dir, 's1-input.ppm');
        await writeFile(inputPath, createSyntheticTextPpm(320, 420));

        // Probe 1: Terminating an idle controller triggers full N+1 teardown and session close joins all 4 Rayon workers.
        {
            const broker = createTestBroker();
            let controllerWorker: Worker | null = null;
            const spawned: Array<{role: 'controller' | 'thread'; exited: boolean}> = [];
            setScanCleanupEngineThreadsWorkerFactoriesForTests({
                controller: (workerPath: string, workerData: IScanCleanupEngineThreadsControllerWorkerData) => {
                    const w = new Worker(workerPath, {workerData});
                    controllerWorker = w;
                    const rec = {role: 'controller' as const, exited: false};
                    spawned.push(rec);
                    w.once('exit', () => {
                        rec.exited = true;
                    });
                    return w;
                },
                thread: (workerPath: string, workerData: IScanCleanupEngineThreadWorkerData) => {
                    const w = new Worker(workerPath, {workerData});
                    const rec = {role: 'thread' as const, exited: false};
                    spawned.push(rec);
                    w.once('exit', () => {
                        rec.exited = true;
                    });
                    return w;
                },
            });

            await broker.run(
                {
                    ownerId: 'test:s1-idle-controller-exit',
                    kind: 'ocr-preprocess',
                    priority: 'user',
                    resources: {cpuTokens: 4, estimatedResidentBytes: 1 * GIB, nativeProcesses: 0, ioWeight: 1},
                },
                async (brokerRun) => {
                    await withScanCleanupEngineSession(brokerRun, async (sessionRun) => {
                        const res = await runScanCleanupEngineCall(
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
                                outputs: [{outputIndex: 0, role: 'composite', path: join(dir, 's1-p1.pnm'), encoding: 'pnm'}],
                            },
                            {brokerRun: sessionRun, cpuTokens: 4, exclusivePage: true, signal: new AbortController().signal},
                        );
                        expect(res.variant).toBe('threads');
                        expect(controllerWorker).not.toBeNull();
                        await controllerWorker!.terminate();
                    });
                },
            );
            expect(spawned).toHaveLength(5);
            expect(spawned.every((entry) => entry.exited)).toBe(true);
            expect(getScanCleanupEngineStatsForTests().liveWorkers).toBe(0);
            expect(broker.getSnapshot().active).toBe(0);
        }

        // Probe 2: Idle Rayon worker exit triggers teardown; if controller termination fails, session close rejects with unproven termination.
        {
            const broker = createTestBroker();
            let originalControllerTerminate: (() => Promise<number>) | null = null;
            let firstThreadWorker: Worker | null = null;
            let failControllerTerminate = false;
            setScanCleanupEngineThreadsWorkerFactoriesForTests({
                controller: (workerPath: string, workerData: IScanCleanupEngineThreadsControllerWorkerData) => {
                    const w = new Worker(workerPath, {workerData});
                    originalControllerTerminate = w.terminate.bind(w);
                    w.terminate = async () => {
                        if (failControllerTerminate) {
                            throw new Error('injected controller terminate failure');
                        }
                        return originalControllerTerminate!();
                    };
                    return w;
                },
                thread: (workerPath: string, workerData: IScanCleanupEngineThreadWorkerData) => {
                    const w = new Worker(workerPath, {workerData});
                    firstThreadWorker ??= w;
                    return w;
                },
            });

            let thrown: unknown;
            try {
                await broker.run(
                    {
                        ownerId: 'test:s1-idle-rayon-unproven',
                        kind: 'ocr-preprocess',
                        priority: 'user',
                        resources: {cpuTokens: 4, estimatedResidentBytes: 1 * GIB, nativeProcesses: 0, ioWeight: 1},
                    },
                    async (brokerRun) => {
                        await withScanCleanupEngineSession(brokerRun, async (sessionRun) => {
                            const res = await runScanCleanupEngineCall(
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
                                    outputs: [{outputIndex: 0, role: 'composite', path: join(dir, 's1-p2.pnm'), encoding: 'pnm'}],
                                },
                                {brokerRun: sessionRun, cpuTokens: 4, exclusivePage: true, signal: new AbortController().signal},
                            );
                            expect(res.variant).toBe('threads');
                            failControllerTerminate = true;
                            await firstThreadWorker!.terminate();
                        });
                    },
                );
            } catch (error) {
                thrown = error;
            }
            expect(thrown).toBeInstanceOf(Error);
            expect(getUnprovenNativeTerminationDetail(thrown)).toBeDefined();
            // Lease remains held until the stuck controller actually exits!
            expect(broker.getSnapshot().active).toBe(1);
            await originalControllerTerminate!();
            await vi.waitFor(() => {
                expect(getScanCleanupEngineStatsForTests().liveWorkers).toBe(0);
                expect(broker.getSnapshot().active).toBe(0);
            });
        }
    });
});
