import {existsSync} from 'node:fs';
import {mkdtemp, readFile, rm, writeFile} from 'node:fs/promises';
import {tmpdir} from 'node:os';
import {join, resolve} from 'node:path';
import {Worker} from 'node:worker_threads';
import esbuild from 'esbuild';
import {afterAll, afterEach, beforeAll, beforeEach, describe, expect, it, vi} from 'vitest';
import {getUnprovenNativeTerminationDetail, markUnprovenNativeTermination} from '@electron/utils/nativeTerminationProof';

const mocks = vi.hoisted(() => ({
    runDjvuEngine: vi.fn(),
    runNativeCommand: vi.fn(),
    cancelNativeCommandGroup: vi.fn(),
    runPdfImageCombineHostInWorker: vi.fn(),
    tryResolvePdfImageCombineHostWasmPath: vi.fn(),
    runPageStructureCommand: vi.fn(),
    hostTier: 'high' as 'low' | 'medium' | 'high',
    logicalCpus: 8,
}));

vi.mock('electron', () => ({
    app: {
        getPath: () => tmpdir(),
        isPackaged: false,
    },
}));
vi.mock('@electron/features/djvu/main/djvuEnginePool', () => ({runDjvuEngine: mocks.runDjvuEngine}));
vi.mock('@electron/native-tools/runNativeCommand', () => ({
    runNativeCommand: mocks.runNativeCommand,
    cancelNativeCommandGroup: mocks.cancelNativeCommandGroup,
}));
vi.mock('@node-runtime/pdfImageCombineHostWasmRunner', async (importOriginal) => {
    const actual = await importOriginal<typeof import('@node-runtime/pdfImageCombineHostWasmRunner')>();
    return {
        ...actual,
        runPdfImageCombineHostInWorker: mocks.runPdfImageCombineHostInWorker,
        tryResolvePdfImageCombineHostWasmPath: mocks.tryResolvePdfImageCombineHostWasmPath,
    };
});
vi.mock('@electron/features/page-ops/publicNative', () => ({runPageStructureCommand: mocks.runPageStructureCommand}));
vi.mock('@electron/resources/hostResourceProfile', () => ({
    getHostResourceProfileSnapshot: () => ({
        tier: mocks.hostTier,
        logicalCpus: mocks.logicalCpus,
        totalRamBytes: 8 * 1024 ** 3,
        safeMode: false,
        detectedTier: mocks.hostTier,
        performanceMode: 'auto',
    }),
}));

const {cancelConversion, convertDjvuToPdfFile, renderDjvuPageToImage, runRegisteredDjvuProcess} =
    await import('@electron/features/djvu/main/ddjvuConversion');

describe('ddjvuConversion (DjVuLibre WASM + host-I/O Wasm image combine)', () => {
    let tempDir = '';

    beforeEach(async () => {
        vi.clearAllMocks();
        mocks.hostTier = 'high';
        mocks.logicalCpus = 8;
        mocks.tryResolvePdfImageCombineHostWasmPath.mockReturnValue('/wasm/evb-pdf-image-combine-host.wasm');
        tempDir = await mkdtemp(join(tmpdir(), 'djvu-conversion-test-'));
    });

    afterEach(async () => {
        if (tempDir) {
            await rm(tempDir, {
                recursive: true,
                force: true,
            });
        }
    });

    it('renders requested DjVu page modes through the DjVuLibre WASM engine pool', async () => {
        const outputPath = join(tempDir, 'mask.pbm');
        mocks.runDjvuEngine.mockImplementationOnce(async (request: {type: string; outputPath: string}) => {
            expect(request).toMatchObject({
                type: 'renderPageToFile',
                djvuPath: '/tmp/book.djvu',
                pageNumber: 3,
                outputPath,
                options: {
                    format: 'pbm',
                    mode: 'mask',
                    subsample: 2,
                },
            });
            await writeFile(request.outputPath, Buffer.from('P4\n8 1\n\xff', 'binary'));
            return {
                width: 8,
                height: 1,
                present: true,
            };
        });

        const result = await renderDjvuPageToImage('/tmp/book.djvu', outputPath, 3, 'job-render', {
            format: 'pbm',
            mode: 'mask',
            subsample: 2,
        });

        expect(result).toEqual({
            success: true,
            outputPath,
            fileSize: 8,
        });
    });

    it('converts selected pages via DjVuLibre WASM rasters and native evb-pdf-image-combine', async () => {
        const outputPath = join(tempDir, 'direct.pdf');
        const progressValues: number[] = [];
        let capturedManifest = '';

        mocks.runDjvuEngine.mockImplementation(async (request: {type: string; pageNumber?: number; outputPath?: string}) => {
            if (request.type === 'getDocInfo') {
                return {
                    pageCount: 5,
                    sourceDpi: 300,
                    isIndirect: false,
                    files: [],
                };
            }
            if (request.type === 'getPageSizes') {
                return [
                    {
                        width: 600,
                        height: 900,
                        dpi: 300,
                    },
                    {
                        width: 1200,
                        height: 1600,
                        dpi: 150,
                    },
                ];
            }
            if (request.type === 'renderPageToFile') {
                await writeFile(request.outputPath!, Buffer.from('P6\n2 2\n255\n0123456789ab', 'binary'));
                return {
                    width: 2,
                    height: 2,
                    present: true,
                };
            }
            throw new Error(`Unexpected request: ${request.type}`);
        });

        mocks.runPdfImageCombineHostInWorker.mockImplementationOnce(
            async (options: {
                compactManifestPath?: string;
                outputPath: string;
                onProgress?: (progress: {
                    type: 'progress';
                    processed: number;
                    total: number;
                    percent: number;
                    elapsedMs: number;
                    estimatedRemainingMs: number | null;
                }) => void;
            }) => {
                capturedManifest = await readFile(options.compactManifestPath!, 'utf8');
                options.onProgress?.({
                    type: 'progress',
                    processed: 2,
                    total: 2,
                    percent: 100,
                    elapsedMs: 1,
                    estimatedRemainingMs: 0,
                });
                await writeFile(options.outputPath, '%PDF-1.4\n%%EOF\n', 'utf8');
                return {
                    outputPath: options.outputPath,
                    bytesWritten: 15,
                    pageCount: 2,
                    workerCount: 1,
                    wasmLinearMemoryBytes: 0,
                };
            },
        );

        const result = await convertDjvuToPdfFile('/tmp/book.djvu', outputPath, 'job-direct', {
            pages: '2,4',
            subsample: 2,
            onProgress: (percent) => progressValues.push(percent),
        });

        expect(result).toMatchObject({
            success: true,
            outputPath,
        });
        expect(result.fileSize).toBeGreaterThan(0);
        const lines = capturedManifest.trim().split('\n');
        expect(lines).toHaveLength(3);
        expect(JSON.parse(lines[0]!)).toMatchObject({pageCount: 2});
        expect(lines[1]).toContain('image-jpeg\t144.0000\t216.0000\t92\t');
        expect(lines[2]).toContain('image-jpeg\t576.0000\t768.0000\t92\t');
        expect(progressValues.at(-1)).toBe(94);
    });

    it('uses lossless image manifest entries for Full Quality (subsample 1) and batches large exports to release scratch PPMs', async () => {
        const outputPath = join(tempDir, 'batched-full.pdf');
        const capturedManifests: string[] = [];
        const batchPpmPaths: string[][] = [];

        mocks.runDjvuEngine.mockImplementation(async (request: {type: string; pageNumber?: number; outputPath?: string}) => {
            if (request.type === 'getDocInfo') {
                return {
                    pageCount: 26,
                    sourceDpi: 300,
                    isIndirect: false,
                    files: [],
                };
            }
            if (request.type === 'getPageSizes') {
                return Array.from({length: 26}, () => ({
                    width: 600,
                    height: 900,
                    dpi: 300,
                }));
            }
            if (request.type === 'renderPageToFile') {
                await writeFile(request.outputPath!, Buffer.from('P6\n2 2\n255\n0123456789ab', 'binary'));
                return {
                    width: 2,
                    height: 2,
                    present: true,
                };
            }
            throw new Error(`Unexpected request: ${request.type}`);
        });

        mocks.runPdfImageCombineHostInWorker.mockImplementation(async (options: {compactManifestPath?: string; outputPath: string}) => {
            const manifest = await readFile(options.compactManifestPath!, 'utf8');
            capturedManifests.push(manifest);
            const ppmPaths = manifest
                .trim()
                .split('\n')
                .slice(1)
                .map((line) => line.split('\t').at(-1)!);
            batchPpmPaths.push(ppmPaths);
            if (batchPpmPaths.length === 2) {
                // Batch 1 PPMs must already be unlinked before batch 2 combines.
                const {existsSync} = await import('node:fs');
                expect(batchPpmPaths[0]!.every((ppm) => !existsSync(ppm))).toBe(true);
            }
            await writeFile(options.outputPath, '%PDF-1.4\n%%EOF\n', 'utf8');
            return {
                outputPath: options.outputPath,
                bytesWritten: 15,
                pageCount: ppmPaths.length,
                workerCount: 1,
                wasmLinearMemoryBytes: 0,
            };
        });

        mocks.runPageStructureCommand.mockImplementationOnce(
            async (command: string, firstChunk: string, finalOutput: string, args: {sources?: string[]}) => {
                expect(command).toBe('merge-pages');
                expect(firstChunk).toContain('direct-chunk-0001.pdf');
                expect(args.sources).toHaveLength(1);
                expect(args.sources?.[0]).toContain('direct-chunk-0002.pdf');
                await writeFile(finalOutput, '%PDF-1.4\n%merged\n%%EOF\n', 'utf8');
            },
        );

        const result = await convertDjvuToPdfFile('/tmp/book.djvu', outputPath, 'job-batched', {
            subsample: 1,
        });

        expect(result).toMatchObject({
            success: true,
            outputPath,
        });
        expect(capturedManifests).toHaveLength(2);
        const batch1Lines = capturedManifests[0]!.trim().split('\n');
        const batch2Lines = capturedManifests[1]!.trim().split('\n');
        expect(JSON.parse(batch1Lines[0]!)).toMatchObject({pageCount: 24});
        expect(JSON.parse(batch2Lines[0]!)).toMatchObject({pageCount: 2});
        expect(batch1Lines[1]).toMatch(/^image\t144\.0000\t216\.0000\t/);
        expect(batch2Lines[1]).toMatch(/^image\t144\.0000\t216\.0000\t/);
        expect(mocks.runPageStructureCommand).toHaveBeenCalledTimes(1);
    });

    it('forwards onTerminationProof from renderDjvuPageToImage into runDjvuEngine', async () => {
        const outputPath = join(tempDir, 'leased.ppm');
        const onTerminationProof = vi.fn();
        mocks.runDjvuEngine.mockImplementationOnce(
            async (request: {outputPath: string}, engineOptions?: {onTerminationProof?: unknown; signal?: AbortSignal}) => {
                expect(engineOptions?.onTerminationProof).toBe(onTerminationProof);
                await writeFile(request.outputPath, Buffer.from('P6\n1 1\n255\n\x00\x00\x00', 'binary'));
                return {
                    width: 1,
                    height: 1,
                    present: true,
                };
            },
        );

        const result = await renderDjvuPageToImage('/tmp/book.djvu', outputPath, 1, 'job-leased', {
            format: 'ppm',
            onTerminationProof,
        });

        expect(result).toEqual({
            success: true,
            outputPath,
            fileSize: 14,
        });
    });

    it('cancels active WASM conversion jobs and registered child processes by parent job prefix', async () => {
        const started = Promise.withResolvers<undefined>();
        let observedSignal: AbortSignal | undefined;

        mocks.runDjvuEngine.mockImplementationOnce(async (_request: unknown, options?: {signal?: AbortSignal}) => {
            observedSignal = options?.signal;
            started.resolve(undefined);
            await new Promise((_resolve, reject) => {
                options?.signal?.addEventListener('abort', () => reject(new DOMException('aborted', 'AbortError')), {once: true});
            });
        });

        const renderPromise = renderDjvuPageToImage('/tmp/book.djvu', join(tempDir, 'canceled.ppm'), 1, 'job-parent-page-1');
        await started.promise;

        const processStarted = Promise.withResolvers<undefined>();
        const releaseProcess = Promise.withResolvers<undefined>();
        mocks.runNativeCommand.mockImplementationOnce(async () => {
            processStarted.resolve(undefined);
            await releaseProcess.promise;
            throw new Error('killed');
        });
        const procPromise = runRegisteredDjvuProcess('job-parent-combine', '/tools/evb-pdf-image-combine', []);
        await processStarted.promise;

        const canceled = await cancelConversion('job-parent');
        releaseProcess.resolve(undefined);

        expect(canceled).toBe(true);
        expect(observedSignal?.aborted).toBe(true);
        expect(mocks.cancelNativeCommandGroup).toHaveBeenCalledWith('job-parent-combine');
        await expect(renderPromise).resolves.toMatchObject({
            success: false,
            error: 'DjVu conversion canceled',
        });
        await expect(procPromise).resolves.toMatchObject({
            success: false,
            error: 'DjVu conversion canceled',
        });
    });

    it('S3 & S7: runs direct DjVu combine under an admitted broker lease with lease-derived maxWorkers, onTerminationProof, and monitored stagedOutputPath', async () => {
        const {mainJobBroker} = await import('@electron/resources/jobBroker');
        const outputPath = join(tempDir, 'direct-leased.pdf');
        let snapshotDuringCombine: ReturnType<typeof mainJobBroker.getSnapshot> | null = null;
        const capturedCalls: Array<{
            maxWorkers: number | undefined;
            onTerminationProof: unknown;
            stagedOutputPath: string | undefined;
        }> = [];

        mocks.runDjvuEngine.mockImplementation(async (request: {type: string; outputPath?: string}) => {
            if (request.type === 'getDocInfo') {
                return {pageCount: 6, sourceDpi: 300, isIndirect: false, files: []};
            }
            if (request.type === 'getPageSizes') {
                return Array.from({length: 6}, () => ({width: 600, height: 900, dpi: 300}));
            }
            if (request.type === 'renderPageToFile') {
                await writeFile(request.outputPath!, Buffer.from('P6\n1 1\n255\n\x10\x20\x30', 'binary'));
                return {width: 1, height: 1, present: true};
            }
            throw new Error(`Unexpected DjVu request: ${request.type}`);
        });

        mocks.runPdfImageCombineHostInWorker.mockImplementationOnce(
            async (options: {outputPath: string; maxWorkers?: number; onTerminationProof?: unknown; stagedOutputPath?: string}) => {
                snapshotDuringCombine = mainJobBroker.getSnapshot();
                capturedCalls.push({
                    maxWorkers: options.maxWorkers,
                    onTerminationProof: options.onTerminationProof,
                    stagedOutputPath: options.stagedOutputPath,
                });
                await writeFile(options.outputPath, Buffer.from('%PDF-1.7\n%%EOF\n', 'ascii'));
                return {outputPath: options.outputPath, pageCount: 6};
            },
        );

        const result = await convertDjvuToPdfFile('/tmp/book.djvu', outputPath, 'job-direct-s3', {});
        expect(result.success).toBe(true);
        expect(snapshotDuringCombine).toMatchObject({
            active: 1,
            used: {
                cpuTokens: 1,
                nativeProcesses: 1,
            },
        });
        expect(capturedCalls).toHaveLength(1);
        expect(typeof capturedCalls[0]?.onTerminationProof).toBe('function');
        expect(capturedCalls[0]?.maxWorkers).toBe(1);
        expect(typeof capturedCalls[0]?.stagedOutputPath).toBe('string');
        expect(capturedCalls[0]?.stagedOutputPath).toContain(tempDir);
        expect(mainJobBroker.getSnapshot().active).toBe(0);
    });

    it('K1: skips cleanupPartialOutput and rethrows marked unproven termination errors from renderDjvuPageToImage and convertDjvuToPdfFile', async () => {
        const imageOut = join(tempDir, 'unproven-page.ppm');
        await writeFile(imageOut, 'sentinel-ppm');
        const unprovenRenderErr = markUnprovenNativeTermination(new Error('worker stuck'), 'djvu worker alive');
        mocks.runDjvuEngine.mockRejectedValueOnce(unprovenRenderErr);

        const thrownRender = await renderDjvuPageToImage('/tmp/book.djvu', imageOut, 1, 'job-unproven-page').catch((err: unknown) => err);
        expect(thrownRender).toBe(unprovenRenderErr);
        expect(getUnprovenNativeTerminationDetail(thrownRender)).toBe('djvu worker alive');
        expect(existsSync(imageOut)).toBe(true);
        expect(await readFile(imageOut, 'utf8')).toBe('sentinel-ppm');

        const pdfOut = join(tempDir, 'unproven.pdf');
        await writeFile(pdfOut, 'sentinel-pdf');
        const unprovenCombineErr = markUnprovenNativeTermination(new Error('combiner stuck'), 'combine worker alive');
        mocks.runDjvuEngine.mockImplementation(async (request: {type: string; outputPath?: string}) => {
            if (request.type === 'getDocInfo') {
                return {pageCount: 1, sourceDpi: 300, isIndirect: false, files: []};
            }
            if (request.type === 'getPageSizes') {
                return [{width: 600, height: 900, dpi: 300}];
            }
            if (request.type === 'renderPageToFile') {
                await writeFile(request.outputPath!, Buffer.from('P6\n1 1\n255\n\x00\x00\x00', 'binary'));
                return {width: 1, height: 1, present: true};
            }
            throw new Error(`Unexpected DjVu request: ${request.type}`);
        });
        mocks.runPdfImageCombineHostInWorker.mockRejectedValueOnce(unprovenCombineErr);

        const thrownPdf = await convertDjvuToPdfFile('/tmp/book.djvu', pdfOut, 'job-unproven-pdf', {}).catch((err: unknown) => err);
        expect(thrownPdf).toBe(unprovenCombineErr);
        expect(getUnprovenNativeTerminationDetail(thrownPdf)).toBe('combine worker alive');
        expect(existsSync(pdfOut)).toBe(true);
        expect(await readFile(pdfOut, 'utf8')).toBe('sentinel-pdf');
    });
});

describe('K1 public-caller scratch retention with real DjVu pool and worker', () => {
    let harnessDir = '';
    let workerBundlePath = '';
    const hugeDjvuPath = resolve('tests/fixtures/djvu/sources/huge-page.djvu');

    beforeAll(async () => {
        harnessDir = await mkdtemp(join(tmpdir(), 'djvu-k1-public-caller-'));
        workerBundlePath = join(harnessDir, 'djvu-engine-worker.mjs');
        await esbuild.build({
            entryPoints: [resolve('electron/features/djvu/main/djvuEngineWorker.ts')],
            bundle: true,
            platform: 'node',
            format: 'esm',
            tsconfig: resolve('tsconfig.base.json'),
            outfile: workerBundlePath,
        });
    });

    afterAll(async () => {
        if (harnessDir) {
            await rm(harnessDir, {recursive: true, force: true});
        }
    });

    it('retains scratch and broker lease on failed Worker.terminate(), releases both after real exit, and cleans up on proven cancellation', async () => {
        vi.resetModules();
        vi.doUnmock('@electron/features/djvu/main/djvuEnginePool');
        vi.doMock('@electron/utils/workerTask', async (importOriginal) => {
            const actual = await importOriginal<typeof import('@electron/utils/workerTask')>();
            return {
                ...actual,
                resolveUnpackedWorkerPath: () => workerBundlePath,
            };
        });

        const jobBrokerModule = await import('@electron/resources/jobBroker');
        const {JobBroker, resolveMainJobBrokerCapacity} = jobBrokerModule;
        const testBroker = new JobBroker(
            resolveMainJobBrokerCapacity({
                logicalCpus: 2,
                totalRamBytes: 8 * 1024 ** 3,
                safeMode: false,
                detectedTier: 'low',
                performanceMode: 'auto',
                tier: 'low',
            }),
        );
        const brokerSpy = vi.spyOn(jobBrokerModule, 'getConfiguredMainJobBroker').mockReturnValue(testBroker);
        const realManagedScratch = await import('@electron/utils/managedScratchTemp');
        const realPool = await import('@electron/features/djvu/main/djvuEnginePool');
        const realConversion = await import('@electron/features/djvu/main/ddjvuConversion');

        const appTempRoot = join(harnessDir, 'app-temp');
        const originalTerminate = Worker.prototype.terminate;
        let capturedWorker: Worker | null = null;
        let failTerminateOnce = false;
        const terminateSpy = vi.spyOn(Worker.prototype, 'terminate').mockImplementation(function (this: Worker) {
            capturedWorker = this;
            if (failTerminateOnce) {
                failTerminateOnce = false;
                return Promise.reject(new Error('injected Worker.terminate() failure'));
            }
            return originalTerminate.call(this);
        });

        try {
            // Warm the real worker thread so abort lands inside the full 10,000x8,001 decode.
            await realPool.runDjvuEngine({type: 'getDocInfo', djvuPath: hugeDjvuPath});
            expect(testBroker.getSnapshot().active).toBe(0);

            // Case 1: Unproven termination (failed Worker.terminate()).
            const abortController = new AbortController();
            const abortTimer = setTimeout(() => abortController.abort(new DOMException('K1 abort', 'AbortError')), 35);
            failTerminateOnce = true;

            let scratchDirPath = '';
            let scratchOutputPath = '';
            let proofPromise: Promise<boolean> | null = null;
            let proofResolvedValue: boolean | null = null;
            let caughtError: unknown;

            try {
                await realManagedScratch.usingManagedScratchScope('djvu-export-', appTempRoot, async (scratchDir) => {
                    scratchDirPath = scratchDir;
                    scratchOutputPath = join(scratchDir, 'k1-unproven.ppm');
                    await writeFile(scratchOutputPath, 'task-owned scratch sentinel');
                    await realConversion.renderDjvuPageToImage(hugeDjvuPath, scratchOutputPath, 1, 'k1-unproven-case', {
                        signal: abortController.signal,
                        onTerminationProof: (proof) => {
                            proofPromise = proof.then((proven) => {
                                proofResolvedValue = proven;
                                return proven;
                            });
                        },
                    });
                });
            } catch (error) {
                caughtError = error;
            } finally {
                clearTimeout(abortTimer);
            }

            // At return: marked error, scratch file still exists, broker holds 1 active lease, no fallback ran.
            expect(getUnprovenNativeTerminationDetail(caughtError)).toBeDefined();
            expect(existsSync(scratchDirPath)).toBe(true);
            expect(existsSync(scratchOutputPath)).toBe(true);
            expect(await readFile(scratchOutputPath, 'utf8')).toBe('task-owned scratch sentinel');
            expect(testBroker.getSnapshot().active).toBe(1);
            expect(proofPromise).not.toBeNull();
            expect(proofResolvedValue).toBeNull();
            expect(capturedWorker).not.toBeNull();
            expect(mocks.runNativeCommand).not.toHaveBeenCalled();
            expect(mocks.runPdfImageCombineHostInWorker).not.toHaveBeenCalled();

            // Trigger real worker exit: lease drops to 0 AND the production scratch owner removes the retained scratch dir.
            await originalTerminate.call(capturedWorker!);
            await expect(proofPromise!).resolves.toBe(true);
            await vi.waitFor(() => expect(testBroker.getSnapshot().active).toBe(0));
            await vi.waitFor(() => expect(existsSync(scratchDirPath)).toBe(false));
            expect(existsSync(scratchOutputPath)).toBe(false);

            // Case 2: Proven cancellation cleans up scratch immediately and releases the lease.
            await realPool.runDjvuEngine({type: 'getDocInfo', djvuPath: hugeDjvuPath});
            const provenAbort = new AbortController();
            const provenTimer = setTimeout(() => provenAbort.abort(new DOMException('K1 proven cancel', 'AbortError')), 35);
            let provenScratchDir = '';
            let provenOutputPath = '';
            try {
                const provenResult = await realManagedScratch.usingManagedScratchScope('djvu-export-', appTempRoot, async (scratchDir) => {
                    provenScratchDir = scratchDir;
                    provenOutputPath = join(scratchDir, 'k1-proven.ppm');
                    await writeFile(provenOutputPath, 'proven-cancel-sentinel');
                    return realConversion.renderDjvuPageToImage(hugeDjvuPath, provenOutputPath, 1, 'k1-proven-case', {
                        signal: provenAbort.signal,
                    });
                });
                expect(provenResult.success).toBe(false);
                expect(provenResult.error).toBe('DjVu conversion canceled');
                expect(getUnprovenNativeTerminationDetail(provenResult.cause)).toBeUndefined();
            } finally {
                clearTimeout(provenTimer);
            }
            expect(existsSync(provenOutputPath)).toBe(false);
            expect(existsSync(provenScratchDir)).toBe(false);
            expect(testBroker.getSnapshot().active).toBe(0);
        } finally {
            realPool.shutdownDjvuEnginePool();
            terminateSpy.mockRestore();
            brokerSpy.mockRestore();
            vi.doUnmock('@electron/utils/workerTask');
        }
    });
});
