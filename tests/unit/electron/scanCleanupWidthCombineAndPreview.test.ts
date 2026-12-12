import { mkdir, mkdtemp, readdir, readFile, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { afterEach, describe, expect, it, vi } from 'vitest';
import type * as TViHostWasmRunner from '@node-runtime/pdfImageCombineHostWasmRunner';

const hostWasmMocks = vi.hoisted(() => ({
    runPdfImageCombineHostInWorker: vi.fn<typeof TViHostWasmRunner.runPdfImageCombineHostInWorker>(),
}));

vi.mock('@electron/native-tools/pdfImageCombineHostClient', async () => {
    const actual = await vi.importActual<typeof TViHostWasmRunner>('@node-runtime/pdfImageCombineHostWasmRunner');
    hostWasmMocks.runPdfImageCombineHostInWorker.mockImplementation((options) => actual.runPdfImageCombineHostInWorker(options));
    return {
        runPdfImageCombineHostInWorker: hostWasmMocks.runPdfImageCombineHostInWorker,
    };
});
vi.mock('@node-runtime/pdfImageCombineHostWasmRunner', async (importOriginal) => {
    const actual = await importOriginal<typeof TViHostWasmRunner>();
    return {
        ...actual,
        runPdfImageCombineHostInWorker: hostWasmMocks.runPdfImageCombineHostInWorker,
    };
});
import type { IHostResourceProfileSnapshot } from '@contracts/hostResourceProfile';
import type { IScanCleanupOptions } from '@contracts/scan-cleanup/electronApiScanCleanup';
import { requirePageNumber } from '@contracts/pageNumbers';
import { requireRequestId } from '@contracts/shared';
import {
    JobBroker,
    JobBrokerLowMemoryAdmissionError,
    JOB_BROKER_LOW_MEMORY_ADMISSION_TIMEOUT_MS,
    MAIN_JOB_BROKER_INTERACTIVE_RESERVE,
    MAIN_JOB_BROKER_MAX_INTERACTIVE_JOB_RESOURCES,
    MAIN_JOB_BROKER_MAX_SINGLE_JOB_RESOURCES,
    mainJobBroker,
    resolveMainJobBrokerCapacity,
    type IJobBrokerLease,
    type IJobBrokerRunContext,
} from '@electron/resources/jobBroker';
import * as systemMemory from '@electron/resources/systemMemoryInfo';
import { classifyScanCleanupNativeError } from '@electron/features/scan-cleanup/scanCleanupNativeJobPolicy';
import { estimatePdfRasterPageResources, resolvePdfRasterOpenLimits } from '@electron/pdf/pdfRasterHost';
import { PDF_RASTER_LIMIT_PRESETS } from '@contracts/pdfRasterJob';
import { resolveScanCleanupConversionPlan } from '@electron/features/scan-cleanup/engine/scanCleanupEngineBudget';
import {
    createScanCleanupDetectionService,
    defaultScanCleanupDetectionDependencies,
} from '@electron/features/scan-cleanup/scanCleanupDetectionDependencies';
import { resolvePdfImageCombineLeaseResources, resolvePdfImageCombineThreads } from '@electron/native-tools/pdfImageCombineBudget';
import {
    resolveScanCleanupDetectionAdmissionPlan,
    resolveScanCleanupHostLeaseResidentBytes,
    resolveScanCleanupHostRasterAdmissionPolicy,
    resolveScanCleanupLiveBulkHeadroomBytes,
    resolveScanCleanupRasterAdmissionPolicy,
    resolveScanCleanupRasterSlotResidentBytes,
} from '@electron/features/scan-cleanup/scanCleanupRasterAdmission';
import { RENDERER_HEAVY_WORK_RESOURCES, RendererHeavyWorkController } from '@electron/resources/rendererHeavyWork';
import { getUnprovenNativeTerminationDetail, markUnprovenNativeTermination } from '@contracts/nativeErrors';
import { runBoundedRasterProducerConsumer } from '@evb/scan-cleanup/core/streamingRasterHandoff';
import {
    resolveScanCleanupCombineLeaseResources,
    runScanCleanupPipeline,
    runWithScanCleanupConversionPhaseBroker,
} from '@electron/features/scan-cleanup/worker/runScanCleanupPipeline';
import { createScanCleanupPageInputsService } from '@electron/features/scan-cleanup/scanCleanupPageInputs';
import { createArrayBackedPdfPageSizeStore } from '@evb/scan-cleanup/core/pdfPageSizes';
import { runScanCleanupConversion, type IRunScanCleanupPipelineDependencies } from '@evb/scan-cleanup/core/runScanCleanupConversion';
import { pageOpsPort, type TPageOpsTestDouble, writingPageOps, writingQpdf } from '@tests/helpers/scanCleanupTestPorts';
import {
    createScanCleanupDetectionTestContext,
    detectionRequest,
    lifecycleSender,
    PNG,
    ppmWithDimensions,
} from '@tests/unit/electron/scanCleanupDetectionTestHarness';

const GIB = 1024 ** 3;
const MIB = 1024 ** 2;

const tempDirs: string[] = [];

afterEach(async () => {
    await Promise.all(
        tempDirs.splice(0).map((dir) =>
            rm(dir, {
                recursive: true,
                force: true,
            }),
        ),
    );
});

function createHostProfile(
    overrides: Partial<IHostResourceProfileSnapshot> & Pick<IHostResourceProfileSnapshot, 'logicalCpus' | 'totalRamBytes'>,
): IHostResourceProfileSnapshot {
    return {
        safeMode: false,
        detectedTier: overrides.totalRamBytes <= 8 * GIB ? 'low' : overrides.logicalCpus >= 12 ? 'high' : 'medium',
        performanceMode: 'auto',
        tier: overrides.totalRamBytes <= 8 * GIB ? 'low' : overrides.logicalCpus >= 12 ? 'high' : 'medium',
        ...overrides,
    };
}

const baseCleanupOptions: IScanCleanupOptions = {
    preserveOriginalQuality: false,
    layoutMode: 'auto',
    outputMode: 'bw',
    readingOrder: 'ltr',
    thickness: 0,
    crop: false,
    matchPageSize: false,
    pageAlignment: 'top-center',
    marginsMm: {
        leftMm: 5,
        topMm: 5,
        rightMm: 5,
        bottomMm: 5,
    },
    despeckle: false,
    skipBlankPages: false,
    pageOverrides: {},
};

async function createConversionHarness(input: {
    pageCount: number;
    preserveOriginalQuality?: boolean;
    withOverlayText?: boolean;
    runWithCombineLease?: IRunScanCleanupPipelineDependencies['runWithCombineLease'];
}) {
    const dir = await mkdtemp(join(tmpdir(), 'scan-cleanup-o3-o10-'));
    tempDirs.push(dir);
    const sourcePdfPath = join(dir, 'source.pdf');
    const outputPdfPath = join(dir, 'cleaned.pdf');
    await writeFile(sourcePdfPath, Buffer.from('%PDF-1.4\n%test\n%%EOF\n'));

    const pageSizes = Array.from({ length: input.pageCount }, (_, index) => ({
        pageNumber: index + 1,
        xPoints: 0,
        yPoints: 0,
        widthPoints: 612,
        heightPoints: 792,
        rotation: 0,
    }));

    const qpdfChecks: string[] = [];
    const combineCalls: Array<{ args: string[]; command: string }> = [];
    const sidecarMaxThreadsCalls: Array<number | undefined> = [];

    const runCommand: IRunScanCleanupPipelineDependencies['runCommand'] = vi.fn(async (command, args) => {
        if (command === '/combine') {
            combineCalls.push({ command, args: [...args] });
            const outputIndex = args.indexOf('--output');
            if (outputIndex >= 0 && args[outputIndex + 1]) {
                await writeFile(args[outputIndex + 1]!, Buffer.from('%PDF-1.4\n%combined\n%%EOF\n'));
            }
            return { exitCode: 0, stdout: '', stderr: '' };
        }
        return { exitCode: 0, stdout: '', stderr: '' };
    });
    const runQpdf: IRunScanCleanupPipelineDependencies['runQpdf'] = vi.fn(async (qpdfBinary, command) => {
        if (qpdfBinary === '/qpdf' && command.command === 'check') {
            qpdfChecks.push(command.inputPath);
            return { exitCode: 0, stdout: '', stderr: '' };
        }
        return writingQpdf(qpdfBinary, command);
    });
    const runPageOps = vi.fn<TPageOpsTestDouble>(async (wasmPath, request, options) => {
        if (request.kind === 'annotationNameIndex') {
            await writeFile(
                request.outputPath,
                `${JSON.stringify({
                    format: 'evb-pdf-annotation-name-index',
                    schemaVersion: 1,
                    pageCount: input.pageCount,
                    chunkBytes: 65536,
                })}\n`,
            );
            return { written: true } as never;
        }
        return writingPageOps({ accessibilityTagsRemoved: false })(wasmPath, request, options);
    });

    const dependencies: IRunScanCleanupPipelineDependencies = {
        getPageCount: vi.fn(async () => input.pageCount),
        getPageSizeStore: vi.fn(async () => createArrayBackedPdfPageSizeStore(pageSizes)),
        detectSourceDpi: vi.fn(async () => ({
            detected: true,
            documentDpi: 300,
            getPageRaster: () => ({ dpi: 300, width: 2550, height: 3300 }),
        })),
        renderPage: vi.fn(async (_paths, _log, _page, _source, outputPath) => {
            await writeFile(outputPath, PNG);
        }),
        renderPagePpm: vi.fn(async (_paths, _log, _page, _source, outputPath) => {
            await writeFile(outputPath, ppmWithDimensions(1, 1));
        }),
        runSidecar: vi.fn(async (_binary, manifestPath, _signal, _log, _onProgress, sidecarOptions) => {
            sidecarMaxThreadsCalls.push(sidecarOptions?.maxThreads);
            const manifest = JSON.parse(await readFile(manifestPath, 'utf8')) as {
                operation: 'analyze' | 'render';
                pages: Array<{
                    sourcePageIndex: number;
                    pageMetadataPath: string;
                    outputs: Array<{ outputPath: string; metadataPath: string }>;
                }>;
            };
            for (const page of manifest.pages) {
                if (manifest.operation === 'analyze') {
                    await writeFile(
                        page.pageMetadataPath,
                        JSON.stringify({
                            canvasScope: 'document',
                            layoutClassification: 'single-uncut-page',
                            detectedSkewDegrees: 0,
                            skewConfidence: 0,
                            cutterXPx: null,
                            rotationDegrees: 0,
                            excluded: false,
                            blankOutputsSkipped: 0,
                            outputCount: 1,
                            outputs: [
                                {
                                    half: 'full',
                                    sourceRegion: { xPx: 0, yPx: 0, widthPx: 100, heightPx: 100 },
                                    cropRect: { xPx: 0, yPx: 0, widthPx: 100, heightPx: 100 },
                                    contentBox: { xPx: 0, yPx: 0, widthPx: 100, heightPx: 100 },
                                    inputWidthPx: 100,
                                    inputHeightPx: 100,
                                    pdfPlacement: {
                                        cropRect: { x: 0, y: 0, width: 612, height: 792 },
                                        contentScaled: false,
                                    },
                                },
                            ],
                        }),
                    );
                    continue;
                }
                await writeFile(
                    page.pageMetadataPath,
                    JSON.stringify({
                        canvasScope: 'document',
                        layoutClassification: 'single-uncut-page',
                        detectedSkewDegrees: 0,
                        skewConfidence: 0,
                        cutterXPx: null,
                        rotationDegrees: 0,
                        excluded: false,
                        blankOutputsSkipped: 0,
                        outputCount: 1,
                    }),
                );
                const output = page.outputs[0]!;
                await writeFile(output.outputPath, PNG);
                await writeFile(
                    output.metadataPath,
                    JSON.stringify({
                        canvasScope: 'document',
                        half: 'full',
                        layoutClassification: 'single-uncut-page',
                        layoutConfidence: 0.95,
                        detectedSkewDegrees: 0,
                        skewConfidence: 0,
                        skewApplied: true,
                        sourceRegion: { xPx: 0, yPx: 0, widthPx: 1, heightPx: 1 },
                        contentBox: { xPx: 0, yPx: 0, widthPx: 1, heightPx: 1 },
                        appliedMargins: { leftPx: 0, topPx: 0, rightPx: 0, bottomPx: 0 },
                        outputWidthPx: 1,
                        outputHeightPx: 1,
                        canvasWidthPx: 1,
                        canvasHeightPx: 1,
                        placementOffsetXPx: 0,
                        placementOffsetYPx: 0,
                        cutterXPx: null,
                        inputWidthPx: 1,
                        inputHeightPx: 1,
                        rotationDegrees: 0,
                        resamplePasses: 1,
                        outputMode: 'bw',
                        illuminationNormalized: false,
                        despeckleFallback: false,
                        warningEvents: [],
                        ...(input.withOverlayText
                            ? {
                                  forwardTransform: {
                                      matrix: [
                                          [1, 0, 0],
                                          [0, 1, 0],
                                          [0, 0, 1],
                                      ],
                                  },
                                  inverseTransform: {
                                      matrix: [
                                          [1, 0, 0],
                                          [0, 1, 0],
                                          [0, 0, 1],
                                      ],
                                  },
                              }
                            : {}),
                        warnings: [],
                    }),
                );
            }
        }),
        runCommand,
        runPageOps: pageOpsPort(runPageOps),
        runQpdf,
        getAvailableScratchBytes: vi.fn(async () => 16 * GIB),
        hashNativeBinary: vi.fn(async () => 'deadbeef'),
        ...(input.runWithCombineLease === undefined ? {} : { runWithCombineLease: input.runWithCombineLease }),
    };

    return {
        dir,
        sourcePdfPath,
        outputPdfPath,
        dependencies,
        qpdfChecks,
        combineCalls,
        sidecarMaxThreadsCalls,
        paths: {
            qpdfBinary: '/qpdf',
            pdftoppmBinary: '/pdftoppm',
            scanCleanupBinary: '/scan-cleanup',
            pdfImageCombineBinary: '/combine',
            pdfPageOpsBinary: '/page-ops.wasm',
            tempDir: dir,
        },
        options: {
            ...baseCleanupOptions,
            preserveOriginalQuality: input.preserveOriginalQuality === true,
        },
    };
}

describe('O-3: phase-boundary lease transition for multi-page evb-pdf-image-combine', () => {
    it('ends a memory-starved detection wait without starting a page below its raster floor', async () => {
        vi.useFakeTimers();
        const original = Object.getOwnPropertyDescriptor(process, 'getSystemMemoryInfo');
        const controller = new AbortController();
        try {
            Object.defineProperty(process, 'getSystemMemoryInfo', {
                configurable: true,
                value: () => ({ total: (8 * GIB) / 1024, free: (400 * MIB) / 1024 }),
            });
            const work = vi.fn(async () => true);
            const outcome = defaultScanCleanupDetectionDependencies.runWithDetectionLease!(
                'starved-detection',
                controller.signal,
                { rasterConcurrency: 1 },
                baseCleanupOptions,
                work,
            ).catch((error: unknown) => error);
            await vi.advanceTimersByTimeAsync(JOB_BROKER_LOW_MEMORY_ADMISSION_TIMEOUT_MS);
            expect(mainJobBroker.getSnapshot().queued).toBe(0);
            const error = await outcome;
            expect(error).toBeInstanceOf(JobBrokerLowMemoryAdmissionError);
            expect(classifyScanCleanupNativeError(error, false)).toBe('timeout');
            expect(work).not.toHaveBeenCalled();
        } finally {
            controller.abort();
            if (original) {
                Object.defineProperty(process, 'getSystemMemoryInfo', original);
            } else {
                Reflect.deleteProperty(process, 'getSystemMemoryInfo');
            }
            vi.useRealTimers();
        }
    });

    it('resizes conversion after memory drops during combine', async () => {
        const profile = createHostProfile({ logicalCpus: 16, totalRamBytes: 16 * GIB });
        const capacity = resolveMainJobBrokerCapacity(profile);
        const broker = new JobBroker(capacity);
        const signal = new AbortController().signal;
        let availableBytes = 8 * GIB;
        const memory = vi.spyOn(systemMemory, 'readSystemMemoryInfo').mockImplementation(() => ({
            totalBytes: profile.totalRamBytes,
            freeBytes: availableBytes,
            availableBytes,
        }));
        try {
            await runWithScanCleanupConversionPhaseBroker(
                {
                    broker,
                    ownerId: 'readmission',
                    logicalCpus: 16,
                    signal,
                    resolveConversionResources: (headroom) => ({
                        cpuTokens: 2,
                        nativeProcesses: 1,
                        ioWeight: 1,
                        estimatedResidentBytes: Math.min(3 * GIB, headroom ?? capacity.estimatedResidentBytes),
                    }),
                },
                async (phase) => {
                    expect(phase.getCurrentBrokerRun()?.lease.resources.estimatedResidentBytes).toBe(3 * GIB);
                    await phase.runWithCombineLease(10, signal, async () => {
                        availableBytes = 2 * GIB;
                    });
                    expect(phase.getCurrentBrokerRun()?.lease.resources.estimatedResidentBytes).toBe(960 * MIB);
                },
            );
            expect(broker.getSnapshot().active).toBe(0);
        } finally {
            memory.mockRestore();
        }
    });

    it('releases the conversion lease before acquiring a multi-thread combine lease without nesting', async () => {
        const profile = createHostProfile({ logicalCpus: 16, totalRamBytes: 32 * GIB });
        const capacity = resolveMainJobBrokerCapacity(profile);
        const broker = new JobBroker(capacity);
        const controller = new AbortController();

        const observed: Array<{
            phase: string;
            activeCount: number;
            usedCpuTokens: number;
            combineThreads?: number;
            conversionLeaseStillActive?: boolean;
        }> = [];
        let initialConversionLease: IJobBrokerLease | undefined;

        await runWithScanCleanupConversionPhaseBroker(
            {
                broker,
                ownerId: 'scan-cleanup:1:doc',
                resolveConversionResources: () => ({
                    cpuTokens: 12,
                    estimatedResidentBytes: 7 * 180 * MIB,
                    nativeProcesses: 7,
                    ioWeight: 4,
                }),
                logicalCpus: profile.logicalCpus,
                signal: controller.signal,
            },
            async (phaseBroker) => {
                const conversionRun = phaseBroker.getCurrentBrokerRun();
                expect(conversionRun).toBeDefined();
                initialConversionLease = conversionRun!.lease;
                observed.push({
                    phase: 'conversion-before-combine',
                    activeCount: broker.getSnapshot().active,
                    usedCpuTokens: broker.getSnapshot().used.cpuTokens,
                });

                await phaseBroker.runWithCombineLease(10, controller.signal, async (combineBrokerRun: IJobBrokerRunContext) => {
                    // Conversion lease MUST already be released — never nested!
                    expect(broker.isActive(initialConversionLease!)).toBe(false);
                    expect(broker.getSnapshot().active).toBe(1);
                    expect(phaseBroker.getCurrentBrokerRun()).toBeUndefined();
                    const combineThreads = resolvePdfImageCombineThreads(combineBrokerRun.lease.resources);
                    observed.push({
                        phase: 'combine',
                        activeCount: broker.getSnapshot().active,
                        usedCpuTokens: broker.getSnapshot().used.cpuTokens,
                        combineThreads,
                        conversionLeaseStillActive: broker.isActive(initialConversionLease!),
                    });
                });

                const restoredRun = phaseBroker.getCurrentBrokerRun();
                expect(restoredRun).toBeDefined();
                expect(broker.getSnapshot().active).toBe(1);
                observed.push({
                    phase: 'conversion-after-combine',
                    activeCount: broker.getSnapshot().active,
                    usedCpuTokens: broker.getSnapshot().used.cpuTokens,
                });
            },
        );

        expect(broker.getSnapshot().active).toBe(0);
        expect(observed).toEqual([
            { phase: 'conversion-before-combine', activeCount: 1, usedCpuTokens: 12 },
            { phase: 'combine', activeCount: 1, usedCpuTokens: 4, combineThreads: 4, conversionLeaseStillActive: false },
            { phase: 'conversion-after-combine', activeCount: 1, usedCpuTokens: 12 },
        ]);
    });

    it('uses combineCompactManifest, stamps host-wasm-pdf-image-combine, and isolates checkpoints from legacy CLI', async () => {
        const harness = await createConversionHarness({ pageCount: 2 });
        const checkpointDir = join(harness.paths.tempDir, 'checkpoints');
        await mkdir(checkpointDir, { recursive: true });
        const evidenceDir = join(harness.paths.tempDir, 'evidence-host-wasm');
        const hostCombineCalls: Array<{ wasmPath: string; outputPath: string; outputPageCount: number }> = [];
        const wasmCombinePath = '/wasm/evb-pdf-image-combine-host.wasm';

        // 1. Run once with legacy CLI binary path and defer checkpoint cleanup to record its witness directory.
        let cliCheckpointEntryDir: string | null = null;
        await runScanCleanupConversion(
            {
                sourcePdfPath: harness.sourcePdfPath,
                outputPdfPath: join(harness.paths.tempDir, 'cli-out.pdf'),
                options: harness.options,
            },
            {
                ...harness.paths,
                checkpointDir,
                deferCheckpointCleanup: true,
            },
            new AbortController().signal,
            () => undefined,
            { rasterConcurrency: 2, logicalCpus: 8, totalRamBytes: 16 * GIB },
            () => undefined,
            {
                ...harness.dependencies,
                hashNativeBinary: async () => 'b'.repeat(64),
                onCheckpointReadyForCleanup: (entryDir) => {
                    cliCheckpointEntryDir = entryDir;
                },
            },
        );
        expect(cliCheckpointEntryDir).not.toBeNull();

        // 2. Run again with host-I/O WASM path (same mock SHA-256 digest!) and verify:
        //    - combineCompactManifest is called (never runCommand for the combiner),
        //    - provenance stamp records assemblerBackend = 'host-wasm-pdf-image-combine',
        //    - a strictly distinct checkpoint entry witness is used so old CLI checkpoints never collide.
        const cliCallsBefore = harness.combineCalls.length;
        let wasmCheckpointEntryDir: string | null = null;
        await runScanCleanupConversion(
            {
                sourcePdfPath: harness.sourcePdfPath,
                outputPdfPath: harness.outputPdfPath,
                options: harness.options,
            },
            {
                ...harness.paths,
                pdfImageCombineBinary: wasmCombinePath,
                checkpointDir,
                deferCheckpointCleanup: true,
            },
            new AbortController().signal,
            () => undefined,
            { rasterConcurrency: 2, logicalCpus: 8, totalRamBytes: 16 * GIB },
            () => undefined,
            {
                ...harness.dependencies,
                evidenceDirectory: evidenceDir,
                hashNativeBinary: async () => 'b'.repeat(64),
                onCheckpointReadyForCleanup: (entryDir) => {
                    wasmCheckpointEntryDir = entryDir;
                },
                combineCompactManifest: async ({ wasmPath, outputPath, outputPageCount, onProgress }) => {
                    hostCombineCalls.push({ wasmPath, outputPath, outputPageCount });
                    await writeFile(outputPath, '%PDF-1.7\n%%EOF\n');
                    onProgress(outputPageCount, outputPageCount);
                },
            },
        );

        expect(hostCombineCalls).toHaveLength(1);
        expect(hostCombineCalls[0]?.wasmPath).toBe(wasmCombinePath);
        expect(hostCombineCalls[0]?.outputPageCount).toBe(2);
        expect(harness.combineCalls).toHaveLength(cliCallsBefore);

        const stamp = JSON.parse(await readFile(join(evidenceDir, 'scan-cleanup-provenance-stamp.json'), 'utf8')) as {
            buildIds: { assemblerBackend: string; nativeBinarySha256s: Record<string, string> };
        };
        expect(stamp.buildIds.assemblerBackend).toBe('host-wasm-pdf-image-combine');
        expect(stamp.buildIds.nativeBinarySha256s.pdfImageCombine).toBe('b'.repeat(64));

        expect(wasmCheckpointEntryDir).not.toBeNull();
        expect(wasmCheckpointEntryDir).not.toBe(cliCheckpointEntryDir);
        const remainingEntries = (await readdir(checkpointDir)).filter((name) => name.startsWith('entry-'));
        expect(remainingEntries.length).toBeGreaterThanOrEqual(1);
    });

    it('releases cleanly without leaking leases when aborted during phase transition or combine', async () => {
        const profile = createHostProfile({ logicalCpus: 8, totalRamBytes: 16 * GIB });
        const capacity = resolveMainJobBrokerCapacity(profile);
        const broker = new JobBroker(capacity);

        // 1. Abort while queued waiting for combine lease (after conversion lease released).
        const abortWhileWaitingForCombine = new AbortController();
        const blocker = await broker.acquire({
            ownerId: 'other-owner',
            kind: 'other-job',
            priority: 'user',
            memoryAdmissionTimeoutMs: null,
            resources: {
                cpuTokens: 3,
                estimatedResidentBytes: 512 * MIB,
                nativeProcesses: 1,
                ioWeight: 2,
            },
        });
        // Hold another blocker so conversion (cpuTokens: 1, ioWeight: 1) fits
        // while combine (cpuTokens: 4, ioWeight: 1) queues on CPU until aborted.
        const runPromise = runWithScanCleanupConversionPhaseBroker(
            {
                broker,
                ownerId: 'scan-cleanup:1:abort-transition',
                resolveConversionResources: () => ({
                    cpuTokens: 1,
                    estimatedResidentBytes: 180 * MIB,
                    nativeProcesses: 1,
                    ioWeight: 1,
                }),
                logicalCpus: profile.logicalCpus,
                signal: abortWhileWaitingForCombine.signal,
            },
            async (phaseBroker) => {
                const pendingCombine = phaseBroker.runWithCombineLease(6, abortWhileWaitingForCombine.signal, async () => {
                    throw new Error('combine should not start while blocked');
                });
                // Yield until conversion lease is released and combine is queued.
                await vi.waitFor(() => expect(broker.getSnapshot().active).toBe(1));
                expect(broker.getSnapshot().queued).toBe(1);
                abortWhileWaitingForCombine.abort(new DOMException('Canceled during transition', 'AbortError'));
                await pendingCombine;
            },
        );
        await expect(runPromise).rejects.toMatchObject({ name: 'AbortError', message: 'Canceled during transition' });
        blocker.release();
        expect(broker.getSnapshot().active).toBe(0);
        expect(broker.getSnapshot().queued).toBe(0);

        // 2. Abort inside combine execution.
        const abortInsideCombine = new AbortController();
        await expect(
            runWithScanCleanupConversionPhaseBroker(
                {
                    broker,
                    ownerId: 'scan-cleanup:1:abort-combine',
                    resolveConversionResources: () => ({
                        cpuTokens: 2,
                        estimatedResidentBytes: 360 * MIB,
                        nativeProcesses: 2,
                        ioWeight: 2,
                    }),
                    logicalCpus: profile.logicalCpus,
                    signal: abortInsideCombine.signal,
                },
                async (phaseBroker) => {
                    await phaseBroker.runWithCombineLease(6, abortInsideCombine.signal, async () => {
                        abortInsideCombine.abort(new DOMException('Canceled mid-combine', 'AbortError'));
                        abortInsideCombine.signal.throwIfAborted();
                    });
                },
            ),
        ).rejects.toThrow();
        expect(broker.getSnapshot().active).toBe(0);
        expect(broker.getSnapshot().queued).toBe(0);
    });
});

describe('O-10: preview PPM retention, sourceDpiCandidate reuse, and no-op qpdf --check skip', () => {
    it('preserves immediate visible preview, OCR raster, and save headroom across CPU, processes, memory, and I/O on every host profile in conversion, detection, and combine phases', async () => {
        const profiles = [
            createHostProfile({ logicalCpus: 2, totalRamBytes: 4 * GIB }),
            createHostProfile({ logicalCpus: 8, totalRamBytes: 8 * GIB }),
            createHostProfile({ logicalCpus: 8, totalRamBytes: 16 * GIB, tier: 'medium', detectedTier: 'medium' }),
            createHostProfile({ logicalCpus: 11, totalRamBytes: 36 * GIB, tier: 'high', detectedTier: 'high' }),
            createHostProfile({ logicalCpus: 16, totalRamBytes: 8 * GIB }),
            createHostProfile({ logicalCpus: 16, totalRamBytes: 12 * GIB, tier: 'medium', detectedTier: 'medium' }),
            createHostProfile({ logicalCpus: 16, totalRamBytes: 32 * GIB, performanceMode: 'low', tier: 'low' }),
            createHostProfile({ logicalCpus: 16, totalRamBytes: 32 * GIB }),
            createHostProfile({ logicalCpus: 32, totalRamBytes: 10 * GIB, tier: 'high', detectedTier: 'high' }),
        ];
        const ocrRasterResources = estimatePdfRasterPageResources(resolvePdfRasterOpenLimits(PDF_RASTER_LIMIT_PRESETS.ocr));
        const saveVerifyResources = {
            cpuTokens: 1,
            estimatedResidentBytes: 256 * MIB,
            nativeProcesses: 1,
            ioWeight: MAIN_JOB_BROKER_MAX_SINGLE_JOB_RESOURCES.ioWeight,
        };
        for (const profile of profiles) {
            const capacity = resolveMainJobBrokerCapacity(profile);
            const broker = new JobBroker(capacity, {
                maxInteractiveJobResources: MAIN_JOB_BROKER_MAX_INTERACTIVE_JOB_RESOURCES,
                interactiveReserve: MAIN_JOB_BROKER_INTERACTIVE_RESERVE,
            });
            const policy = resolveScanCleanupRasterAdmissionPolicy(capacity, baseCleanupOptions, profile.logicalCpus, {
                overlapSidecarProcess: true,
            });
            const slotBytes = resolveScanCleanupRasterSlotResidentBytes(baseCleanupOptions, policy.rasterMaxPixels);
            // Overlapping conversion leases must explicitly cover producers + sidecar.
            if (!policy.serializeStages) {
                expect(policy.nativeProcesses).toBe(policy.rasterConcurrency + 1);
            }
            const heavyWork = new RendererHeavyWorkController({
                broker,
            });
            const previewWindow = lifecycleSender(2);
            const assertConcurrentHeadroomAdmitted = async (phaseLabel: string, cycleId: string) => {
                const beforeSnapshot = broker.getSnapshot();
                // Memory and I/O must fit within bulk capacity on every profile;
                // hosts with >1 bulk CPU/process slot must also preserve bulk CPU/process headroom.
                expect(
                    beforeSnapshot.usedBulk.estimatedResidentBytes + RENDERER_HEAVY_WORK_RESOURCES.estimatedResidentBytes,
                ).toBeLessThanOrEqual(capacity.estimatedResidentBytes);
                expect(beforeSnapshot.usedBulk.ioWeight + 1).toBeLessThanOrEqual(capacity.ioWeight);
                if (capacity.cpuTokens > 1 && capacity.nativeProcesses > 1) {
                    expect(beforeSnapshot.usedBulk.cpuTokens + 1).toBeLessThanOrEqual(capacity.cpuTokens);
                    expect(beforeSnapshot.usedBulk.nativeProcesses + 1).toBeLessThanOrEqual(capacity.nativeProcesses);
                }
                const previewAbort = new AbortController();
                const acquirePromise = heavyWork.acquire(
                    previewWindow,
                    {
                        workload: 'scan-cleanup-preview',
                        cycleId,
                    },
                    { signal: previewAbort.signal },
                );
                // If the preview queued behind the phase lease, abort it immediately
                // so the test reports the failing phase instead of hanging.
                if (broker.getSnapshot().queued > 0) {
                    previewAbort.abort(new Error(`Visible preview queued during ${phaseLabel}`));
                }
                const granted = await acquirePromise;
                expect(granted.leaseId).toBeTruthy();
                expect(heavyWork.hasActiveWork('scan-cleanup-preview')).toBe(true);
                expect(broker.getSnapshot().usedBulk.estimatedResidentBytes).toBeLessThanOrEqual(capacity.estimatedResidentBytes);
                await heavyWork.release(previewWindow, {
                    cycleId,
                    leaseId: granted.leaseId,
                    retainDjvuDecoder: false,
                });
                expect(heavyWork.hasActiveWork('scan-cleanup-preview')).toBe(false);

                // Standalone OCR pdfRasterHost (ioWeight: 2) must admit immediately whenever
                // the host has >1 CPU/process slot and bulk memory headroom covers it.
                if (
                    capacity.cpuTokens > 1 &&
                    capacity.nativeProcesses > 1 &&
                    beforeSnapshot.usedBulk.estimatedResidentBytes + ocrRasterResources.estimatedResidentBytes <=
                        capacity.estimatedResidentBytes
                ) {
                    const ocrAbort = new AbortController();
                    const ocrPromise = broker.acquire({
                        ownerId: `ocr-concurrent:${cycleId}`,
                        kind: 'pdf-raster-host',
                        priority: 'user',
                        memoryAdmissionTimeoutMs: null,
                        resources: ocrRasterResources,
                        signal: ocrAbort.signal,
                    });
                    if (broker.getSnapshot().queued > 0) {
                        ocrAbort.abort(new Error(`OCR pdfRasterHost queued during ${phaseLabel}`));
                    }
                    const ocrLease = await ocrPromise;
                    ocrLease.release();
                }

                // Single-document save verification (ioWeight: 4) must admit immediately on
                // medium and high tiers without waiting for Scan Cleanup to finish.
                if (profile.tier !== 'low') {
                    const saveAbort = new AbortController();
                    const savePromise = broker.acquire({
                        ownerId: `save-concurrent:${cycleId}`,
                        kind: 'document-save-utility',
                        priority: 'user',
                        memoryAdmissionTimeoutMs: null,
                        resources: saveVerifyResources,
                        signal: saveAbort.signal,
                    });
                    if (broker.getSnapshot().queued > 0) {
                        saveAbort.abort(new Error(`Save verification queued during ${phaseLabel}`));
                    }
                    const saveLease = await savePromise;
                    saveLease.release();
                }
            };
            const conversionPlan = resolveScanCleanupConversionPlan({
                capacity,
                rasterConcurrency: policy.rasterConcurrency,
                rasterSlotResidentBytes: slotBytes,
                rasterMaxPixels: Math.min(80_000_000, policy.rasterMaxPixels ?? 80_000_000),
                wasmLanes: policy.sidecarThreads ?? 1,
                mayProduceLayeredFinalOutput: true,
                serializeStages: policy.serializeStages === true,
                pageCount: 24,
            });
            try {
                await runWithScanCleanupConversionPhaseBroker(
                    {
                        broker,
                        ownerId: 'scan-cleanup:1:conversion',
                        resolveConversionResources: () => ({
                            cpuTokens: policy.cpuTokens ?? policy.rasterConcurrency,
                            estimatedResidentBytes: conversionPlan.estimatedResidentBytes,
                            nativeProcesses: policy.nativeProcesses ?? policy.rasterConcurrency,
                            ioWeight: policy.ioWeight ?? 1,
                        }),
                        logicalCpus: profile.logicalCpus,
                        signal: new AbortController().signal,
                    },
                    async (phaseBroker) => {
                        await assertConcurrentHeadroomAdmitted(
                            `conversion (${profile.logicalCpus}c/${profile.totalRamBytes / GIB}GiB)`,
                            'cycle-conversion',
                        );
                        await phaseBroker.runWithCombineLease(10, new AbortController().signal, async () => {
                            await assertConcurrentHeadroomAdmitted(
                                `combine (${profile.logicalCpus}c/${profile.totalRamBytes / GIB}GiB)`,
                                'cycle-combine',
                            );
                        });
                    },
                );

                // Detection phase must also preserve visible preview, OCR raster, and save headroom.
                const requestedPolicy = resolveScanCleanupHostRasterAdmissionPolicy(
                    capacity,
                    baseCleanupOptions,
                    profile.logicalCpus,
                    profile.totalRamBytes,
                );
                const { estimatedResidentBytes: detectionResidentBytes, rasterPolicy: detectionPolicy } =
                    resolveScanCleanupDetectionAdmissionPlan({
                        capacity,
                        rasterPolicy: requestedPolicy,
                        options: baseCleanupOptions,
                    });
                await broker.run(
                    {
                        ownerId: 'scan-cleanup:1:detection',
                        kind: 'scan-cleanup-detect-all',
                        priority: 'user',
                        memoryAdmissionTimeoutMs: JOB_BROKER_LOW_MEMORY_ADMISSION_TIMEOUT_MS,
                        resources: {
                            cpuTokens: detectionPolicy.cpuTokens ?? detectionPolicy.rasterConcurrency,
                            estimatedResidentBytes: detectionResidentBytes,
                            nativeProcesses: detectionPolicy.nativeProcesses ?? detectionPolicy.rasterConcurrency,
                            ioWeight: Math.min(2, detectionPolicy.ioWeight ?? 1),
                        },
                        perOwnerLimit: 1,
                    },
                    async () => {
                        await assertConcurrentHeadroomAdmitted(
                            `detection (${profile.logicalCpus}c/${profile.totalRamBytes / GIB}GiB)`,
                            'cycle-detection',
                        );
                    },
                );
            } finally {
                heavyWork.dispose();
            }
        }
    });

    it('gates 2c/4GiB renderer preview heavy-work leases on live OS memory headroom during conversion and combine and flips Detect All yield state', async () => {
        const twoCoreProfile = createHostProfile({ logicalCpus: 2, totalRamBytes: 4 * GIB });
        const capacity = resolveMainJobBrokerCapacity(twoCoreProfile);
        const policy = resolveScanCleanupRasterAdmissionPolicy(capacity, baseCleanupOptions, twoCoreProfile.logicalCpus, {
            overlapSidecarProcess: true,
        });
        const slotBytes = resolveScanCleanupRasterSlotResidentBytes(baseCleanupOptions, policy.rasterMaxPixels);

        let availableBytes = 2 * GIB;
        const broker = new JobBroker(capacity, {
            maxInteractiveJobResources: MAIN_JOB_BROKER_MAX_INTERACTIVE_JOB_RESOURCES,
            interactiveReserve: MAIN_JOB_BROKER_INTERACTIVE_RESERVE,
            readSystemMemoryInfo: () => ({
                totalBytes: 4 * GIB,
                availableBytes,
                freeBytes: 512 * MIB,
            }),
            memoryPressurePollIntervalMs: 0,
        });
        const heavyWork = new RendererHeavyWorkController({
            broker,
        });
        const previewWindow = lifecycleSender(2);

        try {
            await runWithScanCleanupConversionPhaseBroker(
                {
                    broker,
                    ownerId: 'scan-cleanup:1:conversion',
                    resolveConversionResources: () => ({
                        cpuTokens: policy.cpuTokens ?? policy.rasterConcurrency,
                        estimatedResidentBytes: policy.rasterConcurrency * slotBytes,
                        nativeProcesses: policy.nativeProcesses ?? policy.rasterConcurrency,
                        ioWeight: policy.ioWeight ?? 3,
                    }),
                    logicalCpus: twoCoreProfile.logicalCpus,
                    signal: new AbortController().signal,
                },
                async (phaseBroker) => {
                    // Tight live OS RAM (950 MiB available: fits when idle,
                    // but blocked under the 512 MiB active bulk live floor)
                    // must gate visible preview leases during BOTH conversion and combine to prevent OOM.
                    availableBytes = 950 * MIB;
                    const oomConversionAbort = new AbortController();
                    const oomConversionPromise = heavyWork.acquire(
                        previewWindow,
                        {
                            workload: 'scan-cleanup-preview',
                            cycleId: 'oom-conversion',
                        },
                        { signal: oomConversionAbort.signal },
                    );
                    expect(broker.getSnapshot().queued).toBe(1);
                    expect(heavyWork.hasActiveWork('scan-cleanup-preview')).toBe(true);
                    oomConversionAbort.abort(new Error('expected visible preview to queue under low live RAM during conversion'));
                    await expect(oomConversionPromise).rejects.toThrow(
                        'expected visible preview to queue under low live RAM during conversion',
                    );
                    expect(heavyWork.hasActiveWork('scan-cleanup-preview')).toBe(false);

                    // Healthy live RAM admits the visible preview immediately during conversion.
                    availableBytes = 2 * GIB;
                    const conversionGrant = await heavyWork.acquire(previewWindow, {
                        workload: 'scan-cleanup-preview',
                        cycleId: 'healthy-conversion',
                    });
                    expect(conversionGrant.leaseId).toBeTruthy();
                    expect(heavyWork.hasActiveWork('scan-cleanup-preview')).toBe(true);
                    await heavyWork.release(previewWindow, {
                        cycleId: 'healthy-conversion',
                        leaseId: conversionGrant.leaseId,
                        retainDjvuDecoder: false,
                    });
                    expect(heavyWork.hasActiveWork('scan-cleanup-preview')).toBe(false);

                    await phaseBroker.runWithCombineLease(10, new AbortController().signal, async () => {
                        availableBytes = 950 * MIB;
                        const oomCombineAbort = new AbortController();
                        const oomCombinePromise = heavyWork.acquire(
                            previewWindow,
                            {
                                workload: 'scan-cleanup-preview',
                                cycleId: 'oom-combine',
                            },
                            { signal: oomCombineAbort.signal },
                        );
                        expect(broker.getSnapshot().queued).toBe(1);
                        oomCombineAbort.abort(new Error('expected visible preview to queue under low live RAM during combine'));
                        await expect(oomCombinePromise).rejects.toThrow(
                            'expected visible preview to queue under low live RAM during combine',
                        );

                        availableBytes = 2 * GIB;
                        const combineGrant = await heavyWork.acquire(previewWindow, {
                            workload: 'scan-cleanup-preview',
                            cycleId: 'healthy-combine',
                        });
                        expect(combineGrant.leaseId).toBeTruthy();
                        await heavyWork.release(previewWindow, {
                            cycleId: 'healthy-combine',
                            leaseId: combineGrant.leaseId,
                            retainDjvuDecoder: false,
                        });
                    });
                },
            );
        } finally {
            heavyWork.dispose();
        }
    });

    it('serializes producer and sidecar consumer stages when serializeStages is enabled on 1-token leases', async () => {
        let activeProduce = 0;
        let activeConsume = 0;
        let overlapObserved = false;
        const consumedChunks: number[][] = [];

        await runBoundedRasterProducerConsumer({
            items: [1, 2, 3, 4, 5],
            budget: {
                producerConcurrency: 1,
                maxChunkPages: 2,
                maxInFlightPages: 4,
                maxInFlightBytes: 1024 * 1024,
                serializeStages: true,
            },
            signal: new AbortController().signal,
            estimateItemBytes: () => 1024,
            produce: async (item) => {
                activeProduce += 1;
                if (activeConsume > 0) {
                    overlapObserved = true;
                }
                await Promise.resolve();
                await Promise.resolve();
                activeProduce -= 1;
                return { staged: item, actualBytes: 1024 };
            },
            consumeChunk: async (chunk) => {
                activeConsume += 1;
                if (activeProduce > 0) {
                    overlapObserved = true;
                }
                await Promise.resolve();
                await Promise.resolve();
                consumedChunks.push([...chunk]);
                activeConsume -= 1;
            },
            cleanupStaged: async () => undefined,
        });

        expect(overlapObserved).toBe(false);
        expect(consumedChunks).toEqual([[1, 2], [3, 4], [5]]);
    });

    it('propagates unproven native termination before combine transition instead of stranding behind a retained conversion lease', async () => {
        const broker = new JobBroker({
            cpuTokens: 8,
            estimatedResidentBytes: 8 * GIB,
            nativeProcesses: 8,
            ioWeight: 8,
        });
        const harness = await createConversionHarness({ pageCount: 2 });
        const unprovenError = markUnprovenNativeTermination(
            new Error('pdfimages timed out without termination proof'),
            'pdfimages process tree (pid=9001) was not proven dead',
        );
        // Inject an unproven-termination failure from MRC extraction on a multi-page conversion.
        harness.dependencies.extractMrcLayersBatch = vi.fn(async () => {
            throw unprovenError;
        });
        const phaseController = new AbortController();
        let combineCalled = false;

        await expect(
            runWithScanCleanupConversionPhaseBroker(
                {
                    broker,
                    ownerId: 'scan-cleanup:1:mrc-unproven',
                    resolveConversionResources: () => ({
                        cpuTokens: 2,
                        estimatedResidentBytes: 512 * MIB,
                        nativeProcesses: 2,
                        ioWeight: 3,
                    }),
                    logicalCpus: 8,
                    signal: phaseController.signal,
                },
                async (phaseBroker) => {
                    const activeRun = phaseBroker.getCurrentBrokerRun();
                    activeRun?.onTerminationProof(Promise.resolve(false));
                    // Verify direct phase-transition defense-in-depth: transitioning after an
                    // unproven conversion proof rejects cleanly instead of queuing on perOwnerLimit: 1.
                    await phaseBroker.runWithCombineLease(2, phaseController.signal, async () => {
                        combineCalled = true;
                    });
                },
            ),
        ).rejects.toSatisfy((error: unknown) => getUnprovenNativeTerminationDetail(error) !== undefined);
        expect(combineCalled).toBe(false);
        // The retained conversion lease stays charged on the broker.
        expect(broker.getSnapshot().active).toBe(1);

        // Also verify conversion MRC fallback rethrows marked unproven-termination errors instead of continuing.
        const mrcBroker = new JobBroker({
            cpuTokens: 8,
            estimatedResidentBytes: 8 * GIB,
            nativeProcesses: 8,
            ioWeight: 8,
        });
        const mrcHarness = await createConversionHarness({ pageCount: 2 });
        mrcHarness.dependencies.getPageSizeStore = vi.fn(async () =>
            createArrayBackedPdfPageSizeStore(
                [1, 2].map((pageNumber) => ({
                    pageNumber,
                    xPoints: 0,
                    yPoints: 0,
                    widthPoints: 612,
                    heightPoints: 792,
                    mediaXPoints: 0,
                    mediaYPoints: 0,
                    mediaWidthPoints: 612,
                    mediaHeightPoints: 792,
                    cropXPoints: 0,
                    cropYPoints: 0,
                    cropWidthPoints: 612,
                    cropHeightPoints: 792,
                    dominantImageWidthPoints: 612,
                    dominantImageHeightPoints: 792,
                    dominantImageWidthPx: 2550,
                    dominantImageHeightPx: 3300,
                    allImagesPageAligned: true,
                    rotation: 0,
                })),
            ),
        );
        mrcHarness.dependencies.detectSourceDpi = vi.fn(async () => ({
            detected: true,
            documentDpi: 300,
            getPageRaster: () => ({ dpi: 300, width: 2550, height: 3300, hasBilevelLayer: true, backgroundDpi: 150 }),
        }));
        mrcHarness.dependencies.extractMrcLayersBatch = vi.fn(async () => {
            throw unprovenError;
        });
        await expect(
            runWithScanCleanupConversionPhaseBroker(
                {
                    broker: mrcBroker,
                    ownerId: 'scan-cleanup:1:mrc-fallback',
                    resolveConversionResources: () => ({
                        cpuTokens: 2,
                        estimatedResidentBytes: 512 * MIB,
                        nativeProcesses: 2,
                        ioWeight: 3,
                    }),
                    logicalCpus: 8,
                    signal: new AbortController().signal,
                },
                async (phaseBroker) =>
                    runScanCleanupPipeline(
                        {
                            sourcePdfPath: mrcHarness.sourcePdfPath,
                            outputPdfPath: mrcHarness.outputPdfPath,
                            options: { ...mrcHarness.options, outputMode: 'bw' },
                        },
                        mrcHarness.paths,
                        new AbortController().signal,
                        () => undefined,
                        { rasterConcurrency: 2, logicalCpus: 8, totalRamBytes: 16 * GIB },
                        () => undefined,
                        mrcHarness.dependencies,
                        { phaseBroker },
                    ),
            ),
        ).rejects.toBe(unprovenError);
        expect(mrcHarness.dependencies.extractMrcLayersBatch).toHaveBeenCalledOnce();
        expect(mrcHarness.combineCalls).toHaveLength(0);
    });

    it('preserves the finer dominant bilevel mask DPI in preview page facts without running a duplicate detectSourceDpi probe', async () => {
        const dirs: string[] = [];
        const { deps } = await createScanCleanupDetectionTestContext(dirs);
        tempDirs.push(...dirs);
        // Geometry reports a 150-DPI full-page background image, while the batched
        // structure probe discovers a 300-DPI dominant 1-bit soft mask.
        deps.getPageSizes = vi.fn(async () => [
            {
                pageNumber: 1,
                xPoints: 0,
                yPoints: 0,
                widthPoints: 612,
                heightPoints: 792,
                dominantImageWidthPoints: 612,
                dominantImageHeightPoints: 792,
                dominantImageWidthPx: 1275,
                dominantImageHeightPx: 1650,
                rotation: 0,
            },
        ]);
        deps.detectRasterPages = vi.fn(async () => ({
            detected: true,
            documentDpi: 300,
            getPageRaster: (pageNumber: number) =>
                pageNumber === 1
                    ? {
                          dpi: 300,
                          width: 2550,
                          height: 3300,
                          hasBilevelLayer: true,
                          hasDominantBilevelLayer: true,
                          backgroundDpi: 150,
                      }
                    : undefined,
        }));
        deps.detectSourceDpi = vi.fn(async () => 300);

        const sourcePdfPath = join(dirs[0]!, 'source.pdf');
        await writeFile(sourcePdfPath, '%PDF-1.7\n');
        const detectionService = createScanCleanupDetectionService(deps);
        const activeLease = {
            cycleId: 'cycle-finer-dpi',
            leaseId: 'lease-finer-dpi',
            generation: 1,
            brokerRun: {
                onTerminationProof: () => undefined,
                lease: {} as IJobBrokerLease,
                broker: mainJobBroker,
            } satisfies IJobBrokerRunContext,
            signal: new AbortController().signal,
            isCurrent: () => true,
        };
        const pageInputs = createScanCleanupPageInputsService({
            detection: detectionService,
            nativeDependencies: deps,
            getActiveLease: () => activeLease,
            assertRevisionCurrent: async () => undefined,
            runWithReadBacking: async (path, work) => work(path, async () => undefined),
        });
        const windowSender = lifecycleSender(1);
        try {
            const facts = await pageInputs.getPreviewPageFacts(
                { sender: windowSender, senderId: windowSender.id },
                {
                    sourcePdfPath,
                    ownerId: detectionRequest.ownerId,
                    documentRevision: detectionRequest.documentRevision,
                    requestId: requireRequestId('masked-scan-finer-grid'),
                    leaseId: activeLease.leaseId,
                    leaseGeneration: activeLease.generation,
                    pageNumber: requirePageNumber(1),
                    options: {
                        ...detectionRequest.options,
                        outputMode: 'bw',
                        matchPageSize: false,
                    },
                    layoutByPage: { '1': 'single-uncut-page' },
                    layoutDetectionComplete: true,
                },
            );
            expect(facts.status).toBe('ok');
            if (facts.status === 'ok') {
                expect(facts.sourceDpiCandidate).toBe(300);
                expect(facts.dominantRaster?.dpi).toBe(300);
                expect(facts.dominantRaster?.hasBilevelLayer).toBe(true);
            }
            expect(deps.detectRasterPages).toHaveBeenCalledOnce();
            expect(deps.detectSourceDpi).not.toHaveBeenCalled();
        } finally {
            await pageInputs.dispose();
            await detectionService.dispose();
        }
    });

    it('OPT-09: caps desktop conversion producers at 2 on 6+ CPU hosts while preserving serialized, low-core, and overlapping-sidecar admission', () => {
        const twoCore = createHostProfile({ logicalCpus: 2, totalRamBytes: 4 * GIB });
        const twoCorePolicy = resolveScanCleanupRasterAdmissionPolicy(
            resolveMainJobBrokerCapacity(twoCore),
            baseCleanupOptions,
            twoCore.logicalCpus,
            { overlapSidecarProcess: false, preferComputeLanes: true },
        );
        expect(twoCorePolicy.serializeStages).toBe(true);
        expect(twoCorePolicy.rasterConcurrency).toBe(1);

        const cases = [
            {
                logicalCpus: 8,
                totalRamBytes: 16 * GIB,
                tier: 'medium' as const,
                expectedCpuTokens: 5,
                expectedProducers: 2,
                expectedWasm: 3,
            },
            {
                logicalCpus: 10,
                totalRamBytes: 16 * GIB,
                tier: 'high' as const,
                expectedCpuTokens: 6,
                expectedProducers: 2,
                expectedWasm: 4,
            },
            {
                logicalCpus: 11,
                totalRamBytes: 36 * GIB,
                tier: 'high' as const,
                expectedCpuTokens: 7,
                expectedProducers: 2,
                expectedWasm: 5,
            },
            {
                logicalCpus: 16,
                totalRamBytes: 32 * GIB,
                tier: 'high' as const,
                expectedCpuTokens: 11,
                expectedProducers: 2,
                expectedWasm: 9,
            },
        ];
        for (const testCase of cases) {
            const profile = createHostProfile({
                logicalCpus: testCase.logicalCpus,
                totalRamBytes: testCase.totalRamBytes,
                tier: testCase.tier,
                detectedTier: testCase.tier,
            });
            const capacity = resolveMainJobBrokerCapacity(profile);
            const conversionPolicy = resolveScanCleanupRasterAdmissionPolicy(capacity, baseCleanupOptions, profile.logicalCpus, {
                overlapSidecarProcess: false,
                preferComputeLanes: true,
            });
            expect(conversionPolicy.serializeStages).toBe(false);
            expect(conversionPolicy.rasterConcurrency).toBe(testCase.expectedProducers);
            expect(conversionPolicy.sidecarThreads).toBe(testCase.expectedWasm);
            expect(conversionPolicy.cpuTokens).toBe(testCase.expectedCpuTokens);
            expect(conversionPolicy.nativeProcesses).toBe(testCase.expectedProducers);
            // Preserves bulk CPU and process headroom for interactive work.
            expect(conversionPolicy.cpuTokens! + 1).toBeLessThanOrEqual(capacity.cpuTokens);
            expect(conversionPolicy.nativeProcesses! + 1).toBeLessThanOrEqual(capacity.nativeProcesses);
        }

        // Overlapping sidecar policy (detection) must keep its existing uncapped producer partition.
        const mac11 = createHostProfile({ logicalCpus: 11, totalRamBytes: 36 * GIB, tier: 'high', detectedTier: 'high' });
        const mac11Capacity = resolveMainJobBrokerCapacity(mac11);
        const overlapPolicy = resolveScanCleanupRasterAdmissionPolicy(mac11Capacity, baseCleanupOptions, mac11.logicalCpus, {
            overlapSidecarProcess: true,
        });
        expect(overlapPolicy.rasterConcurrency).toBeGreaterThanOrEqual(3);
        expect(overlapPolicy.nativeProcesses).toBe(overlapPolicy.rasterConcurrency + 1);
    });

    it('sizes detection, conversion, and combine leases to live OS memory so busy Windows-class hosts do not stall in queued state', async () => {
        // Reproduces 8c/8GiB and 16c/16GiB Windows 10 hosts with Chrome/Adobe apps open:
        // a multi-GiB worst-case detection lease would sit in `queued` ("Waiting to start")
        // indefinitely behind `memoryAdmissionTimeoutMs: null`, while reduced leases must
        // still cover a worst-case 45 MP PDF.js fallback page (S1) and survive live OS
        // memory jitter between sizing and broker admission (S2).
        const worstCaseDetectionPageBytes = estimatePdfRasterPageResources(
            resolvePdfRasterOpenLimits({ maxPixels: 45_000_000, maxDimensionPx: 20_000 }),
            {
                pagePixels: 45_000_000,
                hasTransparencyGroup: true,
                inventoryComplete: false,
                largestImagesDecodedBytes: [128 * MIB, 128 * MIB],
            },
        ).estimatedResidentBytes;
        const hostScenarios = [
            {
                label: '8c/8GiB with 2.0 GiB available RAM',
                profile: createHostProfile({ logicalCpus: 8, totalRamBytes: 8 * GIB }),
                availableBytes: 2 * GIB,
                dropBeforeAcquireBytes: 32 * MIB,
            },
            {
                label: '16c/16GiB with 3.0 GiB available RAM',
                profile: createHostProfile({ logicalCpus: 16, totalRamBytes: 16 * GIB, tier: 'high', detectedTier: 'high' }),
                availableBytes: 3 * GIB,
                dropBeforeAcquireBytes: 64 * MIB,
            },
            {
                label: '8c/8GiB under heavy load (1.0 GiB available; zero bulk headroom, fits idle)',
                profile: createHostProfile({ logicalCpus: 8, totalRamBytes: 8 * GIB }),
                availableBytes: 1 * GIB,
                dropBeforeAcquireBytes: 32 * MIB,
            },
        ];

        for (const scenario of hostScenarios) {
            const capacity = resolveMainJobBrokerCapacity(scenario.profile);
            const sampledMemoryInfo = {
                totalBytes: scenario.profile.totalRamBytes,
                availableBytes: scenario.availableBytes,
                freeBytes: scenario.availableBytes,
            };
            const acquireMemoryInfo = {
                totalBytes: scenario.profile.totalRamBytes,
                availableBytes: scenario.availableBytes - scenario.dropBeforeAcquireBytes,
                freeBytes: scenario.availableBytes - scenario.dropBeforeAcquireBytes,
            };
            const basePolicy = resolveScanCleanupHostRasterAdmissionPolicy(
                capacity,
                baseCleanupOptions,
                scenario.profile.logicalCpus,
                scenario.profile.totalRamBytes,
            );
            const totalCpuTokens = basePolicy.cpuTokens ?? basePolicy.rasterConcurrency;
            const requestedPolicy =
                basePolicy.serializeStages === true || totalCpuTokens <= 2
                    ? basePolicy
                    : {
                          ...basePolicy,
                          rasterConcurrency: Math.min(2, basePolicy.rasterConcurrency),
                          sidecarThreads: Math.max(basePolicy.sidecarThreads ?? 1, totalCpuTokens - 1),
                      };
            const { estimatedResidentBytes: detectionBytes, rasterPolicy: detectionPolicy } = resolveScanCleanupDetectionAdmissionPlan({
                capacity,
                rasterPolicy: requestedPolicy,
                options: baseCleanupOptions,
                liveMemoryInfo: sampledMemoryInfo,
            });
            // S1: Detection must never drop below the complexity-aware single-page host raster budget.
            expect(detectionBytes).toBeGreaterThanOrEqual(worstCaseDetectionPageBytes);

            const broker = new JobBroker(capacity, {
                maxInteractiveJobResources: MAIN_JOB_BROKER_MAX_INTERACTIVE_JOB_RESOURCES,
                interactiveReserve: MAIN_JOB_BROKER_INTERACTIVE_RESERVE,
                readSystemMemoryInfo: () => acquireMemoryInfo,
                memoryPressurePollIntervalMs: 0,
            });
            const controller = new AbortController();
            const leasePromise = broker.acquire({
                ownerId: `scan-cleanup:1:detect:${scenario.label}`,
                kind: 'scan-cleanup-detect-all',
                priority: 'user',
                memoryAdmissionTimeoutMs: JOB_BROKER_LOW_MEMORY_ADMISSION_TIMEOUT_MS,
                resources: {
                    cpuTokens: detectionPolicy.cpuTokens ?? detectionPolicy.rasterConcurrency,
                    estimatedResidentBytes: detectionBytes,
                    nativeProcesses: detectionPolicy.nativeProcesses ?? detectionPolicy.rasterConcurrency,
                    ioWeight: Math.min(2, detectionPolicy.ioWeight ?? 1),
                },
                perOwnerLimit: 1,
                signal: controller.signal,
            });
            if (broker.getSnapshot().queued > 0) {
                controller.abort(new Error(`Detection stalled in queued state on ${scenario.label} (requested ${detectionBytes} B)`));
            }
            const lease = await leasePromise;
            expect(lease.resources.estimatedResidentBytes).toBe(detectionBytes);
            lease.release();
        }

        // S1: Even when live RAM is severely constrained (800 MiB or 400 MiB available on 8 GiB),
        // detection preserves the single-page host-raster estimate instead of admitting an
        // under-budgeted lease that `pdfRasterHost` would reject with `COMPLEXITY_BUDGET_EXCEEDED`.
        const constrainedProfile = createHostProfile({ logicalCpus: 8, totalRamBytes: 8 * GIB });
        const constrainedCapacity = resolveMainJobBrokerCapacity(constrainedProfile);
        const constrainedPolicy = resolveScanCleanupHostRasterAdmissionPolicy(
            constrainedCapacity,
            baseCleanupOptions,
            constrainedProfile.logicalCpus,
            constrainedProfile.totalRamBytes,
        );
        const expectedDetectionSlotBytes = resolveScanCleanupHostLeaseResidentBytes({
            capacityBytes: constrainedCapacity.estimatedResidentBytes,
            options: baseCleanupOptions,
            rasterMaxPixels: 45_000_000,
        });
        expect(expectedDetectionSlotBytes).toBe(worstCaseDetectionPageBytes);
        for (const availableBytes of [800 * MIB, 400 * MIB]) {
            expect(
                resolveScanCleanupDetectionAdmissionPlan({
                    capacity: constrainedCapacity,
                    rasterPolicy: constrainedPolicy,
                    options: baseCleanupOptions,
                    liveMemoryInfo: { totalBytes: 8 * GIB, availableBytes, freeBytes: availableBytes },
                }).estimatedResidentBytes,
            ).toBe(expectedDetectionSlotBytes);
        }

        // S3: On a 16 GiB host with 1 GiB available RAM (zero bulk headroom, 768 MiB idle headroom),
        // a 300-DPI Letter conversion with a same-size soft mask must still reserve the shared
        // host-raster estimate so PDF.js fallback (~462.2 MiB, up to 654 MiB) does not fail with
        // `COMPLEXITY_BUDGET_EXCEEDED`, while still fitting in the idle broker (768 MiB).
        const highCapacity = resolveMainJobBrokerCapacity(
            createHostProfile({ logicalCpus: 16, totalRamBytes: 16 * GIB, tier: 'high', detectedTier: 'high' }),
        );
        const letter300Pixels = 2550 * 3300;
        const letter300HostSlotBytes = resolveScanCleanupHostLeaseResidentBytes({
            capacityBytes: highCapacity.estimatedResidentBytes,
            options: baseCleanupOptions,
            rasterMaxPixels: letter300Pixels,
        });
        const letterSoftMaskPdfjsBytes = estimatePdfRasterPageResources(
            resolvePdfRasterOpenLimits({ maxPixels: letter300Pixels, maxDimensionPx: 20_000 }),
            {
                pagePixels: letter300Pixels,
                hasTransparencyGroup: true,
                inventoryComplete: true,
                largestImagesDecodedBytes: [letter300Pixels * 4, letter300Pixels * 4],
            },
        ).estimatedResidentBytes;
        const staticPlan = resolveScanCleanupConversionPlan({
            capacity: highCapacity,
            rasterConcurrency: 2,
            rasterSlotResidentBytes: letter300HostSlotBytes,
            rasterMaxPixels: letter300Pixels,
            wasmLanes: 8,
            mayProduceLayeredFinalOutput: true,
            serializeStages: false,
            pageCount: 40,
        });
        const zeroBulkHeadroom = resolveScanCleanupLiveBulkHeadroomBytes({
            totalBytes: 16 * GIB,
            availableBytes: 1 * GIB,
            freeBytes: 1 * GIB,
        });
        expect(zeroBulkHeadroom).toBe(0);
        const constrainedPlan = resolveScanCleanupConversionPlan({
            capacity: highCapacity,
            rasterConcurrency: 2,
            rasterSlotResidentBytes: letter300HostSlotBytes,
            rasterMaxPixels: letter300Pixels,
            wasmLanes: 8,
            mayProduceLayeredFinalOutput: true,
            serializeStages: false,
            pageCount: 40,
            liveMemoryHeadroomBytes: zeroBulkHeadroom!,
        });
        expect(staticPlan).toMatchObject({
            rasterConcurrency: 2,
            serializeStages: false,
            overlappingProducerResidentBytes: 2 * letter300HostSlotBytes,
        });
        expect(constrainedPlan).toMatchObject({ rasterConcurrency: 1, serializeStages: true, overlappingProducerResidentBytes: 0 });
        const zeroHeadroomConversionBytes = constrainedPlan.estimatedResidentBytes;
        expect(zeroHeadroomConversionBytes).toBeLessThan(staticPlan.estimatedResidentBytes);
        expect(zeroHeadroomConversionBytes).toBeGreaterThanOrEqual(letterSoftMaskPdfjsBytes);
        expect(zeroHeadroomConversionBytes).toBe(letter300HostSlotBytes);
        expect(zeroHeadroomConversionBytes).toBeLessThanOrEqual(768 * MIB);

        // Combine must scale its worker count (and 512 MiB/worker lease) to live headroom
        // instead of stalling at 2 GiB on hosts with ~1.1 GiB or 0 MiB bulk headroom.
        const tightCombine = resolvePdfImageCombineLeaseResources({
            capacity: highCapacity,
            pageCount: 40,
            logicalCpus: 16,
            liveMemoryHeadroomBytes: 1100 * MIB,
        });
        expect(tightCombine.workerCount).toBe(2);
        expect(tightCombine.resources.estimatedResidentBytes).toBe(2 * 512 * MIB);

        const minimalCombine = resolveScanCleanupCombineLeaseResources(highCapacity, 40, 16, 0);
        expect(minimalCombine.estimatedResidentBytes).toBe(512 * MIB);
        expect(minimalCombine.cpuTokens).toBe(1);
    });
});
