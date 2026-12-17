import { createHash } from 'node:crypto';
import { chmod, mkdir, mkdtemp, open, readFile, readdir, rename, rm, stat, symlink, utimes, writeFile } from 'node:fs/promises';
import { existsSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
import { Worker } from 'node:worker_threads';
import { build as buildWithEsbuild } from 'esbuild';
import { encodePng } from '@scripts/lib/raster-io-codec.mjs';
import { afterEach, describe, expect, it, vi } from 'vitest';
import type { IScanCleanupOptions, TScanCleanupProgress } from '@contracts/scan-cleanup/electronApiScanCleanup';
import { getUnprovenNativeTerminationDetail } from '@contracts/nativeErrors';
import type { IScanCleanupRuntimePolicy } from '@contracts/resourcePolicies';
import { requirePageNumber } from '@contracts/pageNumbers';
import { markUnprovenNativeTermination } from '@electron/utils/nativeTerminationProof';
import { JobBroker } from '@electron/resources/jobBroker';
import {
    computeScanCleanupCheckpointWitness,
    computeScanCleanupRasterRecipeDigest,
    computeScanCleanupRenderPlanSignature,
    openScanCleanupConversionCheckpoint,
    reclaimScanCleanupCheckpointOwner,
    resolveScanCleanupCheckpointNativeToolIdentity,
} from '@evb/scan-cleanup/core/conversionCheckpoint';
import { createFileBackedScanCleanupDetectionResultStore } from '@evb/scan-cleanup/core/fileBackedResultStore';
import { createArrayBackedPdfPageSizeStore } from '@evb/scan-cleanup/core/pdfPageSizes';
import { resolveStreamingRasterHandoffBudget } from '@evb/scan-cleanup/core/resolveRasterHandoff';
import {
    publishValidatedScanCleanupPdf,
    registerScanCleanupRetainedAnalysisRasterClaimer,
    runScanCleanupConversion,
    type IRunScanCleanupPipelineDependencies,
    type IScanCleanupWorkerPaths,
} from '@evb/scan-cleanup/core/runScanCleanupConversion';
import { runBoundedRasterProducerConsumer } from '@evb/scan-cleanup/core/streamingRasterHandoff';
import {
    SCAN_CLEANUP_HOST_RASTER_SENTINEL,
    type IPdfPageSize,
    type IScanCleanupRasterProducerIdentity,
    type IScanCleanupStreamingHandoffLimits,
} from '@evb/scan-cleanup/core/types';
import {
    claimRetainedAnalysisRasterFromRetention,
    retainScanCleanupRasterWithReceipt,
    scanCleanupRasterRetention,
} from '@electron/features/scan-cleanup/scanCleanupRasterRetention';
import { resolveScanCleanupHostRasterProducerIdentity } from '@electron/features/scan-cleanup/scanCleanupHostRaster';
import { readFileIdentity } from '@electron/utils/fileIdentity';
import { createScanCleanupDetectionTestContext } from '@tests/unit/electron/scanCleanupDetectionTestHarness';
import { type TPageOpsTestDouble, pageOpsPort, writingPageOps, writingQpdf } from '@tests/helpers/scanCleanupTestPorts';
import { loadScanCleanupPipelineWithBatchPages } from '@tests/helpers/loadScanCleanupPipelineWithBatchPages';

const roots: string[] = [];

const PNG = Buffer.from(
    encodePng({
        width: 1,
        height: 1,
        data: new Uint8Array(3),
        channels: 3,
        depth: 8,
    }),
);

function makePpm(width: number, height: number) {
    const header = Buffer.from(`P6\n${String(width)} ${String(height)}\n255\n`, 'ascii');
    const pixels = Buffer.alloc(width * height * 3, 0x80);
    return Buffer.concat([header, pixels]);
}

const SMALL_PPM = makePpm(1, 1);

const baseOptions: IScanCleanupOptions = {
    preserveOriginalQuality: false,
    layoutMode: 'auto',
    outputMode: 'color',
    readingOrder: 'ltr',
    thickness: 0,
    crop: false,
    matchPageSize: false,
    pageAlignment: 'top-center',
    marginsMm: {
        leftMm: 0,
        topMm: 0,
        rightMm: 0,
        bottomMm: 0,
    },
    despeckle: true,
    skipBlankPages: false,
    pageOverrides: {},
};

const basePolicy: IScanCleanupRuntimePolicy = {
    rasterConcurrency: 2,
    logicalCpus: 8,
    totalRamBytes: 8 * 1024 ** 3,
};

function pageGeometry(pageNumber: number): IPdfPageSize {
    return {
        pageNumber,
        xPoints: 0,
        yPoints: 0,
        widthPoints: 72,
        heightPoints: 72,
        rotation: 0,
    };
}

function outputMetadata(half: 'full' | 'left' | 'right' = 'full') {
    return {
        inputWidthPx: 1,
        inputHeightPx: 1,
        outputWidthPx: 1,
        outputHeightPx: 1,
        canvasWidthPx: 1,
        canvasHeightPx: 1,
        matchedCanvasContentWidthPx: null,
        matchedCanvasContentHeightPx: null,
        placementOffsetXPx: 0,
        placementOffsetYPx: 0,
        forwardTransform: null,
        dewarpMapping: null,
        rotationDegrees: 0,
        renderDpi: 300,
        layoutClassification: half === 'full' ? 'single-uncut-page' : 'two-page-spread',
        skewApplied: true,
        bilevelWritten: false,
        layeredWritten: false,
        half,
        outputMode: 'color',
        sourceRegion: {
            xPx: 0,
            yPx: 0,
            widthPx: 1,
            heightPx: 1,
        },
        cropRect: {
            xPx: 0,
            yPx: 0,
            widthPx: 1,
            heightPx: 1,
        },
        contentBox: {
            xPx: 0,
            yPx: 0,
            widthPx: 1,
            heightPx: 1,
        },
        warnings: [],
        warningEvents: [],
    };
}

function pageMetadata(
    overrides: {
        excluded?: boolean;
        layoutClassification?: 'single-uncut-page' | 'two-page-spread';
        outputCount?: number;
    } = {},
) {
    return {
        layoutClassification: overrides.layoutClassification ?? 'single-uncut-page',
        cutterXPx: overrides.layoutClassification === 'two-page-spread' ? 0.5 : null,
        rotationDegrees: 0,
        canvasScope: 'document',
        excluded: overrides.excluded ?? false,
        blankOutputsSkipped: 0,
        outputCount: overrides.outputCount ?? (overrides.excluded ? 0 : 1),
    };
}

async function resolveStoredPageArtifactPath(entryDir: string, pageNumber: number, logicalFileName: string) {
    const manifestPath = join(entryDir, 'checkpoint.json');
    const manifest = JSON.parse(await readFile(manifestPath, 'utf8')) as {
        completedPages: Record<
            string,
            {
                artifacts: Array<{
                    fileName: string;
                    storedFileName?: string;
                }>;
            }
        >;
    };
    const artifact = manifest.completedPages[String(pageNumber)]?.artifacts.find((entry) => entry.fileName === logicalFileName);
    if (artifact === undefined) {
        throw new Error(`Missing checkpoint artifact ${logicalFileName} for page ${String(pageNumber)}`);
    }
    return join(entryDir, 'artifacts', `page-${String(pageNumber)}`, artifact.storedFileName ?? artifact.fileName);
}

interface ITestManifestPage {
    sourcePageIndex: number;
    inputPath: string;
    analysisInputPath?: string;
    pageMetadataPath: string;
    options: { excluded: boolean };
    outputs: Array<{
        outputPath: string;
        metadataPath: string;
    }>;
}

async function createStreamingFixture(config: {
    pageCount: number;
    ppmBytes?: Buffer;
    rasterWidth?: number;
    rasterHeight?: number;
    useScratchDir?: boolean;
    useCheckpointDir?: boolean;
    streamingHandoff?: IScanCleanupStreamingHandoffLimits;
    availableScratchBytes?: number | null;
}) {
    const root = await mkdtemp(join(tmpdir(), 'scan-cleanup-streaming-test-'));
    roots.push(root);
    const sourcePdfPath = join(root, 'source.pdf');
    const outputPdfPath = join(root, 'output.pdf');
    const scratchDir = config.useScratchDir === false ? undefined : join(root, 'scratch');
    const checkpointDir = config.useCheckpointDir ? join(root, 'checkpoints') : undefined;
    if (scratchDir !== undefined) {
        await mkdir(scratchDir, { recursive: true });
    }
    await writeFile(sourcePdfPath, '%PDF-1.7-streaming-source-bytes');

    const ppmPayload = config.ppmBytes ?? SMALL_PPM;
    const rasterWidth = config.rasterWidth ?? 1;
    const rasterHeight = config.rasterHeight ?? 1;
    const pageSizes = Array.from({ length: config.pageCount }, (_, index) => pageGeometry(index + 1));

    const writeDefaultSidecarOutputs = async (
        manifest: { pages: ITestManifestPage[] },
        onProgress: Parameters<IRunScanCleanupPipelineDependencies['runSidecar']>[4],
        options: {
            spreadPages?: ReadonlySet<number>;
        } = {},
    ) => {
        for (const [index, page] of manifest.pages.entries()) {
            const sourcePage = page.sourcePageIndex + 1;
            const excluded = page.options.excluded;
            const isSpread = !excluded && (options.spreadPages?.has(sourcePage) ?? false);
            await writeFile(
                page.pageMetadataPath,
                JSON.stringify(
                    pageMetadata({
                        excluded,
                        layoutClassification: isSpread ? 'two-page-spread' : 'single-uncut-page',
                        outputCount: excluded ? 0 : isSpread ? 2 : 1,
                    }),
                ),
            );
            if (!excluded) {
                if (isSpread) {
                    await writeFile(page.outputs[0]!.outputPath, `cleaned-page-${String(sourcePage)}-left`);
                    await writeFile(page.outputs[0]!.metadataPath, JSON.stringify(outputMetadata('left')));
                    await writeFile(page.outputs[1]!.outputPath, `cleaned-page-${String(sourcePage)}-right`);
                    await writeFile(page.outputs[1]!.metadataPath, JSON.stringify(outputMetadata('right')));
                } else {
                    await writeFile(page.outputs[0]!.outputPath, `cleaned-page-${String(sourcePage)}-full`);
                    await writeFile(page.outputs[0]!.metadataPath, JSON.stringify(outputMetadata('full')));
                }
            }
            await onProgress({
                stage: 'page-complete',
                pageNumber: requirePageNumber(index + 1),
                completedPages: index + 1,
                totalPages: manifest.pages.length,
            });
        }
    };

    const dependencies: IRunScanCleanupPipelineDependencies = {
        getPageCount: vi.fn(async () => config.pageCount),
        getPageSizeStore: vi.fn(async () => createArrayBackedPdfPageSizeStore(pageSizes)),
        detectSourceDpi: vi.fn(async () => ({
            detected: true,
            documentDpi: 300,
            compactLayeredPageCount: 0,
            compactLayeredPageCountComplete: true,
            getPageRaster: () => ({
                dpi: 300,
                width: rasterWidth,
                height: rasterHeight,
            }),
        })),
        getAvailableScratchBytes: vi.fn(async () => config.availableScratchBytes ?? null),
        hashNativeBinary: vi.fn(async () => 'a'.repeat(64)),
        renderPage: vi.fn(async (_paths, _log, _pageNumber, _source, outputPath) => {
            await writeFile(outputPath, PNG);
        }),
        renderPagePpm: vi.fn(async (_paths, _log, _pageNumber, _source, outputPath) => {
            await writeFile(outputPath, ppmPayload);
        }),
        runSidecar: vi.fn(async (_binary, manifestPath, _signal, _log, onProgress) => {
            const manifest = JSON.parse(await readFile(manifestPath, 'utf8')) as { pages: ITestManifestPage[] };
            await writeDefaultSidecarOutputs(manifest, onProgress);
        }),
        runCommand: vi.fn<IRunScanCleanupPipelineDependencies['runCommand']>(async (_binary, args) => {
            const outputIndex = args.indexOf('--output');
            const output = outputIndex >= 0 ? args[outputIndex + 1]! : args.at(-1)!;
            await writeFile(output, '%PDF-1.7\n%%EOF\n');
            return {
                exitCode: 0,
                stdout: '',
                stderr: '',
            };
        }),
        runPageOps: pageOpsPort(vi.fn<TPageOpsTestDouble>(writingPageOps())),
        runQpdf: vi.fn<IRunScanCleanupPipelineDependencies['runQpdf']>(writingQpdf),
        ...(config.streamingHandoff === undefined ? {} : { streamingHandoff: config.streamingHandoff }),
    };

    const workerPaths: IScanCleanupWorkerPaths = {
        qpdfBinary: '/qpdf',
        pdftoppmBinary: '/pdftoppm',
        scanCleanupBinary: '/scan-cleanup',
        pdfImageCombineBinary: '/pdf-image-combine',
        pdfPageOpsBinary: '/pdf-page-ops.wasm',
        tempDir: root,
        provenanceStampSupport: false,
        ...(scratchDir === undefined ? {} : { scratchDir }),
        ...(checkpointDir === undefined ? {} : { checkpointDir }),
    };

    return {
        root,
        sourcePdfPath,
        outputPdfPath,
        scratchDir,
        checkpointDir,
        dependencies,
        workerPaths,
        writeDefaultSidecarOutputs,
    };
}

afterEach(async () => {
    await Promise.all(
        roots.splice(0).map((root) =>
            rm(root, {
                force: true,
                recursive: true,
            }),
        ),
    );
});

describe('scan-cleanup bounded streaming handoff and witness-bound checkpoints', () => {
    it('preserves exact page order, output integrity, and monotonic progress when producer finishes out of order', async () => {
        const pageCount = 12;
        const fixture = await createStreamingFixture({
            pageCount,
            streamingHandoff: {
                maxInFlightPages: 6,
                maxChunkPages: 3,
            },
        });
        const spreadPages = new Set([4]);
        const excludedPage = 7;
        const progressEvents: TScanCleanupProgress[] = [];
        const sidecarBatches: number[][] = [];
        let combineManifestTsv = '';

        // Hold each odd page until its paired even page completes its primary
        // render so producer completion is deterministically out of order.
        const evenPageRendered = new Map<
            number,
            {
                promise: Promise<void>;
                resolve: () => void;
            }
        >();
        for (let page = 2; page <= pageCount; page += 2) {
            let resolve!: () => void;
            const promise = new Promise<void>((done) => {
                resolve = done;
            });
            evenPageRendered.set(page, {
                promise,
                resolve,
            });
        }
        fixture.dependencies.renderPagePpm = vi.fn(async (_paths, _log, pageNumber, _source, outputPath) => {
            if (pageNumber % 2 === 1 && !outputPath.includes('-analysis-')) {
                await evenPageRendered.get(pageNumber + 1)?.promise;
            }
            await writeFile(outputPath, SMALL_PPM);
            if (pageNumber % 2 === 0 && !outputPath.includes('-analysis-')) {
                evenPageRendered.get(pageNumber)?.resolve();
            }
        });
        fixture.dependencies.runSidecar = vi.fn(async (_binary, manifestPath, _signal, _log, onProgress) => {
            const manifest = JSON.parse(await readFile(manifestPath, 'utf8')) as { pages: ITestManifestPage[] };
            sidecarBatches.push(manifest.pages.map((page) => page.sourcePageIndex + 1));
            await fixture.writeDefaultSidecarOutputs(manifest, onProgress, { spreadPages });
        });
        const baseRunCommand = fixture.dependencies.runCommand;
        fixture.dependencies.runCommand = vi.fn(async (binary, args, commandOptions) => {
            const manifestFlagIndex = args.indexOf('--compact-manifest');
            if (manifestFlagIndex >= 0) {
                combineManifestTsv = await readFile(args[manifestFlagIndex + 1]!, 'utf8');
            }
            return baseRunCommand(binary, args, commandOptions);
        });

        const summary = await runScanCleanupConversion(
            {
                sourcePdfPath: fixture.sourcePdfPath,
                outputPdfPath: fixture.outputPdfPath,
                options: {
                    ...baseOptions,
                    pageOverrides: {
                        [String(excludedPage)]: {
                            rotationDegrees: 0,
                            layoutOverride: 'auto',
                            excluded: true,
                            manualSplit: null,
                        },
                    },
                },
            },
            fixture.workerPaths,
            new AbortController().signal,
            (progress) => progressEvents.push(progress),
            {
                ...basePolicy,
                rasterConcurrency: 3,
            },
            () => undefined,
            fixture.dependencies,
        );

        // 12 input pages - 1 excluded + 1 spread split = 12 output pages.
        expect(summary).toMatchObject({
            inputPages: 12,
            outputPages: 12,
            spreadsSplit: 1,
            excludedPages: 1,
        });
        expect(sidecarBatches).toEqual([
            [1, 2, 3],
            [4, 5, 6],
            [7, 8, 9],
            [10, 11, 12],
        ]);
        const combinedOutputFiles = combineManifestTsv
            .trim()
            .split('\n')
            .map((line) => line.split('\t').at(-1)!);
        expect(combinedOutputFiles.map((path) => path.slice(path.lastIndexOf('/') + 1))).toEqual([
            'clean-1-0.png',
            'clean-2-0.png',
            'clean-3-0.png',
            'clean-4-0.png',
            'clean-4-1.png',
            'clean-5-0.png',
            'clean-6-0.png',
            'clean-8-0.png',
            'clean-9-0.png',
            'clean-10-0.png',
            'clean-11-0.png',
            'clean-12-0.png',
        ]);
        // Every output payload matches its exact page and half.
        const expectedPayloads = [
            'cleaned-page-1-full',
            'cleaned-page-2-full',
            'cleaned-page-3-full',
            'cleaned-page-4-left',
            'cleaned-page-4-right',
            'cleaned-page-5-full',
            'cleaned-page-6-full',
            'cleaned-page-8-full',
            'cleaned-page-9-full',
            'cleaned-page-10-full',
            'cleaned-page-11-full',
            'cleaned-page-12-full',
        ];
        expect(await Promise.all(combinedOutputFiles.map((file) => readFile(file, 'utf8')))).toEqual(expectedPayloads);

        // Progress never rewinds from rendering back to rasterizing and percent is monotonic.
        let sawRendering = false;
        let lastPercent = 0;
        for (const event of progressEvents) {
            expect(event.percent).toBeGreaterThanOrEqual(lastPercent);
            lastPercent = event.percent;
            expect(event.completedUnits).toBeLessThanOrEqual(event.totalUnits);
            if (event.stage === 'rendering') {
                sawRendering = true;
            }
            if (sawRendering) {
                expect(event.stage).not.toBe('rasterizing');
            }
        }
        expect(sawRendering).toBe(true);
        expect(progressEvents.at(-1)).toMatchObject({
            stage: 'handoff',
            completedUnits: 12,
            totalUnits: 12,
            percent: 100,
        });
    });

    it('completes and aborts cleanly under a single-slot JobBroker with zero deadlock and zero leaked temp files', async () => {
        const singleSlotResources = {
            cpuTokens: 1,
            estimatedResidentBytes: 1024 * 1024,
            nativeProcesses: 1,
            ioWeight: 1,
        };
        const broker = new JobBroker(singleSlotResources);

        // 1. Full multi-chunk streaming conversion under a 1-slot broker must not deadlock.
        const fixture = await createStreamingFixture({
            pageCount: 10,
            streamingHandoff: {
                maxInFlightPages: 4,
                maxChunkPages: 2,
            },
        });
        fixture.dependencies.renderPagePpm = vi.fn(async (_paths, _log, _pageNumber, _source, outputPath, _dpi, _env, signal) => {
            await broker.run(
                {
                    ownerId: 'scan-cleanup-owner',
                    kind: 'scan-cleanup-op',
                    priority: 'user',
                    perOwnerLimit: 1,
                    memoryAdmissionTimeoutMs: null,
                    resources: singleSlotResources,
                    ...(signal === undefined ? {} : { signal }),
                },
                async () => {
                    await new Promise<void>((resolve) => setImmediate(resolve));
                    await writeFile(outputPath, SMALL_PPM);
                },
            );
        });
        fixture.dependencies.runSidecar = vi.fn(async (_binary, manifestPath, signal, _log, onProgress) => {
            await broker.run(
                {
                    ownerId: 'scan-cleanup-owner',
                    kind: 'scan-cleanup-op',
                    priority: 'user',
                    perOwnerLimit: 1,
                    memoryAdmissionTimeoutMs: null,
                    resources: singleSlotResources,
                    signal,
                },
                async () => {
                    await new Promise<void>((resolve) => setImmediate(resolve));
                    const manifest = JSON.parse(await readFile(manifestPath, 'utf8')) as { pages: ITestManifestPage[] };
                    await fixture.writeDefaultSidecarOutputs(manifest, onProgress);
                },
            );
        });

        const summary = await runScanCleanupConversion(
            {
                sourcePdfPath: fixture.sourcePdfPath,
                outputPdfPath: fixture.outputPdfPath,
                options: baseOptions,
            },
            fixture.workerPaths,
            new AbortController().signal,
            () => undefined,
            basePolicy,
            () => undefined,
            fixture.dependencies,
        );
        expect(summary.outputPages).toBe(10);
        expect(broker.getSnapshot()).toMatchObject({
            active: 0,
            queued: 0,
        });

        // 2. Cancellation mid-stream under the same 1-slot broker aborts
        // promptly without deadlock, releases all broker leases, and leaves
        // zero temp/scratch files behind.
        const cancelFixture = await createStreamingFixture({
            pageCount: 10,
            useScratchDir: false,
            streamingHandoff: {
                maxInFlightPages: 4,
                maxChunkPages: 2,
            },
        });
        const abortController = new AbortController();
        let sidecarChunkCount = 0;

        cancelFixture.dependencies.renderPagePpm = vi.fn(async (_paths, _log, _pageNumber, _source, outputPath, _dpi, _env, signal) => {
            await broker.run(
                {
                    ownerId: 'scan-cleanup-cancel-owner',
                    kind: 'scan-cleanup-op',
                    priority: 'user',
                    perOwnerLimit: 1,
                    memoryAdmissionTimeoutMs: null,
                    resources: singleSlotResources,
                    ...(signal === undefined ? {} : { signal }),
                },
                async () => {
                    signal?.throwIfAborted();
                    await writeFile(outputPath, SMALL_PPM);
                },
            );
        });
        cancelFixture.dependencies.runSidecar = vi.fn(async (_binary, manifestPath, signal, _log, onProgress) => {
            await broker.run(
                {
                    ownerId: 'scan-cleanup-cancel-owner',
                    kind: 'scan-cleanup-op',
                    priority: 'user',
                    perOwnerLimit: 1,
                    memoryAdmissionTimeoutMs: null,
                    resources: singleSlotResources,
                    signal,
                },
                async () => {
                    sidecarChunkCount += 1;
                    if (sidecarChunkCount === 2) {
                        abortController.abort(new DOMException('User canceled conversion', 'AbortError'));
                        signal.throwIfAborted();
                    }
                    const manifest = JSON.parse(await readFile(manifestPath, 'utf8')) as { pages: ITestManifestPage[] };
                    await cancelFixture.writeDefaultSidecarOutputs(manifest, onProgress);
                },
            );
        });

        await expect(
            runScanCleanupConversion(
                {
                    sourcePdfPath: cancelFixture.sourcePdfPath,
                    outputPdfPath: cancelFixture.outputPdfPath,
                    options: baseOptions,
                },
                cancelFixture.workerPaths,
                abortController.signal,
                () => undefined,
                basePolicy,
                () => undefined,
                cancelFixture.dependencies,
            ),
        ).rejects.toThrow('User canceled conversion');

        expect(broker.getSnapshot()).toMatchObject({
            active: 0,
            queued: 0,
        });
        expect(existsSync(cancelFixture.outputPdfPath)).toBe(false);
        expect(await readdir(cancelFixture.root)).toEqual(['source.pdf']);
    });

    it('resumes completed pages from witness-bound checkpoints when source and options match, and cleans up on completion', async () => {
        const fixture = await createStreamingFixture({
            pageCount: 8,
            useScratchDir: false,
            useCheckpointDir: true,
            streamingHandoff: {
                maxInFlightPages: 4,
                maxChunkPages: 2,
            },
        });
        const abortRun1 = new AbortController();
        const run1RenderedPages: number[] = [];
        const run1SidecarPages: number[] = [];
        let run1Chunks = 0;

        fixture.dependencies.renderPagePpm = vi.fn(async (_paths, _log, pageNumber, _source, outputPath) => {
            run1RenderedPages.push(pageNumber);
            await writeFile(outputPath, SMALL_PPM);
        });
        fixture.dependencies.runSidecar = vi.fn(async (_binary, manifestPath, signal, _log, onProgress) => {
            const manifest = JSON.parse(await readFile(manifestPath, 'utf8')) as { pages: ITestManifestPage[] };
            run1Chunks += 1;
            if (run1Chunks === 3) {
                abortRun1.abort(new DOMException('Interrupted after chunk 2', 'AbortError'));
                signal.throwIfAborted();
            }
            for (const page of manifest.pages) {
                run1SidecarPages.push(page.sourcePageIndex + 1);
            }
            await fixture.writeDefaultSidecarOutputs(manifest, onProgress);
        });

        await expect(
            runScanCleanupConversion(
                {
                    sourcePdfPath: fixture.sourcePdfPath,
                    outputPdfPath: fixture.outputPdfPath,
                    options: baseOptions,
                },
                fixture.workerPaths,
                abortRun1.signal,
                () => undefined,
                basePolicy,
                () => undefined,
                fixture.dependencies,
            ),
        ).rejects.toThrow('Interrupted after chunk 2');

        expect(run1SidecarPages).toEqual([1, 2, 3, 4]);
        expect(existsSync(fixture.outputPdfPath)).toBe(false);
        // Checkpoint persisted in checkpointDir while scratch was cleaned up.
        const checkpointEntriesAfterInterrupt = await readdir(fixture.checkpointDir!);
        expect(checkpointEntriesAfterInterrupt).toHaveLength(1);

        // Run 2 with identical source bytes and identical options must resume
        // pages 1..4 from checkpoint without re-rasterizing or re-running sidecar.
        const run2RenderedPages: number[] = [];
        const run2SidecarPages: number[] = [];
        let run2CombineManifest = '';
        fixture.dependencies.renderPagePpm = vi.fn(async (_paths, _log, pageNumber, _source, outputPath) => {
            run2RenderedPages.push(pageNumber);
            await writeFile(outputPath, SMALL_PPM);
        });
        fixture.dependencies.runSidecar = vi.fn(async (_binary, manifestPath, _signal, _log, onProgress) => {
            const manifest = JSON.parse(await readFile(manifestPath, 'utf8')) as { pages: ITestManifestPage[] };
            for (const page of manifest.pages) {
                run2SidecarPages.push(page.sourcePageIndex + 1);
            }
            await fixture.writeDefaultSidecarOutputs(manifest, onProgress);
        });
        const baseRunCommand = fixture.dependencies.runCommand;
        fixture.dependencies.runCommand = vi.fn(async (binary, args, commandOptions) => {
            const manifestFlagIndex = args.indexOf('--compact-manifest');
            if (manifestFlagIndex >= 0) {
                run2CombineManifest = await readFile(args[manifestFlagIndex + 1]!, 'utf8');
            }
            return baseRunCommand(binary, args, commandOptions);
        });

        const summary = await runScanCleanupConversion(
            {
                sourcePdfPath: fixture.sourcePdfPath,
                outputPdfPath: fixture.outputPdfPath,
                options: baseOptions,
            },
            fixture.workerPaths,
            new AbortController().signal,
            () => undefined,
            basePolicy,
            () => undefined,
            fixture.dependencies,
        );

        expect(summary).toMatchObject({
            inputPages: 8,
            outputPages: 8,
        });
        expect(run2SidecarPages).toEqual([5, 6, 7, 8]);
        expect([...new Set(run2RenderedPages)].sort((left, right) => left - right)).toEqual([5, 6, 7, 8]);
        expect(run2CombineManifest.trim().split('\n')).toHaveLength(8);
        expect(await readFile(fixture.outputPdfPath, 'utf8')).toContain('%PDF-1.7');
        // Completed checkpoint is removed cleanly after publication.
        expect(await readdir(fixture.checkpointDir!)).toEqual([]);
    });

    it.each(['source bytes changed', 'options changed'] as const)(
        'invalidates stale checkpoint artifacts and cleans up temp files when %s',
        async (scenario) => {
            const fixture = await createStreamingFixture({
                pageCount: 6,
                useScratchDir: false,
                useCheckpointDir: true,
                streamingHandoff: {
                    maxInFlightPages: 4,
                    maxChunkPages: 2,
                },
            });
            const abortRun1 = new AbortController();
            let run1Chunks = 0;

            fixture.dependencies.runSidecar = vi.fn(async (_binary, manifestPath, signal, _log, onProgress) => {
                const manifest = JSON.parse(await readFile(manifestPath, 'utf8')) as { pages: ITestManifestPage[] };
                run1Chunks += 1;
                if (run1Chunks === 2) {
                    abortRun1.abort(new DOMException('Interrupted mid-conversion', 'AbortError'));
                    signal.throwIfAborted();
                }
                await fixture.writeDefaultSidecarOutputs(manifest, onProgress);
            });

            await expect(
                runScanCleanupConversion(
                    {
                        sourcePdfPath: fixture.sourcePdfPath,
                        outputPdfPath: fixture.outputPdfPath,
                        options: baseOptions,
                    },
                    fixture.workerPaths,
                    abortRun1.signal,
                    () => undefined,
                    basePolicy,
                    () => undefined,
                    fixture.dependencies,
                ),
            ).rejects.toThrow('Interrupted mid-conversion');

            const staleEntries = await readdir(fixture.checkpointDir!);
            expect(staleEntries).toHaveLength(1);
            const staleEntryName = staleEntries[0]!;
            // Plant an orphan temporary file in checkpointDir to verify temp cleanup too.
            await writeFile(join(fixture.checkpointDir!, 'orphan.tmp'), 'stale');

            if (scenario === 'source bytes changed') {
                await writeFile(fixture.sourcePdfPath, '%PDF-1.7-modified-source-bytes');
            }
            const run2Options: IScanCleanupOptions =
                scenario === 'options changed'
                    ? {
                          ...baseOptions,
                          crop: true,
                      }
                    : baseOptions;

            const run2SidecarPages: number[] = [];
            let observedStaleEntryStillPresent = false;
            fixture.dependencies.runSidecar = vi.fn(async (_binary, manifestPath, _signal, _log, onProgress) => {
                const currentEntries = await readdir(fixture.checkpointDir!);
                if (currentEntries.includes(staleEntryName) || currentEntries.includes('orphan.tmp')) {
                    observedStaleEntryStillPresent = true;
                }
                const manifest = JSON.parse(await readFile(manifestPath, 'utf8')) as { pages: ITestManifestPage[] };
                for (const page of manifest.pages) {
                    run2SidecarPages.push(page.sourcePageIndex + 1);
                }
                await fixture.writeDefaultSidecarOutputs(manifest, onProgress);
            });

            const summary = await runScanCleanupConversion(
                {
                    sourcePdfPath: fixture.sourcePdfPath,
                    outputPdfPath: fixture.outputPdfPath,
                    options: run2Options,
                },
                fixture.workerPaths,
                new AbortController().signal,
                () => undefined,
                basePolicy,
                () => undefined,
                fixture.dependencies,
            );

            expect(observedStaleEntryStillPresent).toBe(false);
            expect(summary.outputPages).toBe(6);
            // Every page was re-processed because the stale witness was invalidated.
            expect(run2SidecarPages).toEqual([1, 2, 3, 4, 5, 6]);
            expect(await readdir(fixture.checkpointDir!)).toEqual([]);
        },
    );

    it('preserves a late consumer unproven-termination error and retains staged inputs when masked by an earlier producer failure', async () => {
        const consumerEntered = Promise.withResolvers<void>();
        const releaseConsumer = Promise.withResolvers<void>();
        const producerFailed = Promise.withResolvers<void>();
        const cleanedItems: number[] = [];

        const runPromise = runBoundedRasterProducerConsumer<number, number>({
            items: [1, 2, 3, 4],
            budget: {
                producerConcurrency: 2,
                maxChunkPages: 1,
                maxInFlightPages: 3,
                maxInFlightBytes: 1024 * 1024,
            },
            signal: new AbortController().signal,
            estimateItemBytes: () => 1024,
            produce: async (item) => {
                if (item === 2) {
                    await consumerEntered.promise;
                    producerFailed.resolve();
                    throw new Error('producer pdftoppm failed on page 2');
                }
                return {
                    staged: item,
                    actualBytes: 1024,
                };
            },
            consumeChunk: async (chunk, _chunkIndex, operationSignal) => {
                expect(chunk).toEqual([1]);
                consumerEntered.resolve();
                await producerFailed.promise;
                await releaseConsumer.promise;
                expect(operationSignal.aborted).toBe(true);
                throw markUnprovenNativeTermination(
                    new Error('evb-scan-cleanup did not exit'),
                    'evb-scan-cleanup process tree (pid=98765) was not proven dead; its inputs may still be open',
                );
            },
            cleanupStaged: async (staged) => {
                cleanedItems.push(...staged);
            },
        });

        await producerFailed.promise;
        await new Promise<void>((resolve) => setImmediate(resolve));
        releaseConsumer.resolve();

        let caught: unknown;
        try {
            await runPromise;
        } catch (error) {
            caught = error;
        }
        expect(caught).toBeDefined();
        expect(getUnprovenNativeTerminationDetail(caught)).toContain('pid=98765');
        // Active chunk and any ready staged inputs must be retained when
        // termination was not proven.
        expect(cleanedItems).toEqual([]);
    });

    it('serializes concurrent checkpoint commits without lost updates and preserves active entries against competing opens', async () => {
        const root = await mkdtemp(join(tmpdir(), 'scan-cleanup-ckpt-concurrency-'));
        roots.push(root);
        const checkpointDir = join(root, 'checkpoints');
        const scratchA = join(root, 'scratch-a');
        const scratchB = join(root, 'scratch-b');
        const scratchRestore = join(root, 'scratch-restore');
        await Promise.all([
            mkdir(scratchA, { recursive: true }),
            mkdir(scratchB, { recursive: true }),
            mkdir(scratchRestore, { recursive: true }),
        ]);
        const sourcePdfPath = join(root, 'source.pdf');
        await writeFile(sourcePdfPath, '%PDF-1.7-concurrent');

        const sourceSha256 = createHash('sha256').update('%PDF-1.7-concurrent').digest('hex');
        const witnessA = computeScanCleanupCheckpointWitness({
            sourceSha256,
            request: {
                sourcePdfPath,
                outputPdfPath: join(root, 'out-a.pdf'),
                options: baseOptions,
            },
            resolvedOptions: baseOptions,
            pageScope: [1, 2],
            documentPageCount: 2,
            documentCanvas: null,
            losslessRun: false,
        });
        const witnessDifferentOptions = computeScanCleanupCheckpointWitness({
            sourceSha256,
            request: {
                sourcePdfPath,
                outputPdfPath: join(root, 'out-b.pdf'),
                options: {
                    ...baseOptions,
                    crop: true,
                },
            },
            resolvedOptions: {
                ...baseOptions,
                crop: true,
            },
            pageScope: [1, 2],
            documentPageCount: 2,
            documentCanvas: null,
            losslessRun: false,
        });
        const planSignature = computeScanCleanupRenderPlanSignature({
            documentCanvas: null,
            rasterFormat: 'ppm',
            pages: [],
        });

        const handleA = await openScanCleanupConversionCheckpoint({
            checkpointDir,
            sourcePdfPath,
            witness: witnessA,
            documentPageCount: 2,
            mode: 'batch',
            log: () => undefined,
        });
        const handleB = await openScanCleanupConversionCheckpoint({
            checkpointDir,
            sourcePdfPath,
            witness: witnessA,
            documentPageCount: 2,
            mode: 'batch',
            log: () => undefined,
        });

        // Full 64-hex witness entry name prevents prefix collisions.
        expect(handleA.entryDir.endsWith(`entry-${witnessA.witnessId}`)).toBe(true);

        // Competing changed-options open for the same sourcePdfPath must NOT
        // delete the actively leased checkpoint entry.
        const handleCompeting = await openScanCleanupConversionCheckpoint({
            checkpointDir,
            sourcePdfPath,
            witness: witnessDifferentOptions,
            documentPageCount: 2,
            mode: 'batch',
            log: () => undefined,
        });
        expect(existsSync(handleA.entryDir)).toBe(true);

        const writePageScratch = async (dir: string, pageNumber: number) => {
            const pageMetaPath = join(dir, `clean-${String(pageNumber)}-page.json`);
            const outMetaPath = join(dir, `clean-${String(pageNumber)}-0.json`);
            const outPngPath = join(dir, `clean-${String(pageNumber)}-0.png`);
            await writeFile(pageMetaPath, JSON.stringify(pageMetadata()));
            await writeFile(outMetaPath, JSON.stringify(outputMetadata()));
            await writeFile(outPngPath, PNG);
            return [
                {
                    scratchPath: pageMetaPath,
                    fileName: `clean-${String(pageNumber)}-page.json`,
                },
                {
                    scratchPath: outMetaPath,
                    fileName: `clean-${String(pageNumber)}-0.json`,
                },
                {
                    scratchPath: outPngPath,
                    fileName: `clean-${String(pageNumber)}-0.png`,
                },
            ];
        };

        const [artifacts1, artifacts2] = await Promise.all([writePageScratch(scratchA, 1), writePageScratch(scratchB, 2)]);

        // Concurrent commits from two handles must merge cleanly without losing either page.
        await Promise.all([
            handleA.commitCompletedPages(
                [
                    {
                        pageNumber: 1,
                        artifacts: artifacts1,
                    },
                ],
                planSignature,
            ),
            handleB.commitCompletedPages(
                [
                    {
                        pageNumber: 2,
                        artifacts: artifacts2,
                    },
                ],
                planSignature,
            ),
        ]);
        await Promise.all([handleA.close(), handleB.close(), handleCompeting.close()]);

        const verifyHandle = await openScanCleanupConversionCheckpoint({
            checkpointDir,
            sourcePdfPath,
            witness: witnessA,
            documentPageCount: 2,
            mode: 'batch',
            log: () => undefined,
        });
        const restored = await verifyHandle.restoreCompletedPages(scratchRestore, [1, 2], planSignature);
        expect([...restored].sort((left, right) => left - right)).toEqual([1, 2]);
        await verifyHandle.complete();
    });

    it('invalidates checkpoints when caller provenance.sourceSha256 is spoofed, native tool identity changes, or detection-store recommendations change', async () => {
        // 1. Spoofed provenance.sourceSha256 must never bypass on-disk hashing.
        const spoofFixture = await createStreamingFixture({
            pageCount: 4,
            useScratchDir: false,
            useCheckpointDir: true,
            streamingHandoff: {
                maxInFlightPages: 4,
                maxChunkPages: 2,
            },
        });
        const originalSourceDigest = createHash('sha256')
            .update(await readFile(spoofFixture.sourcePdfPath))
            .digest('hex');
        const abort1 = new AbortController();
        let chunks1 = 0;
        spoofFixture.dependencies.runSidecar = vi.fn(async (_binary, manifestPath, sig, _log, onProgress) => {
            chunks1 += 1;
            if (chunks1 === 2) {
                abort1.abort(new DOMException('Stop after chunk 0', 'AbortError'));
                sig.throwIfAborted();
            }
            const manifest = JSON.parse(await readFile(manifestPath, 'utf8')) as { pages: ITestManifestPage[] };
            await spoofFixture.writeDefaultSidecarOutputs(manifest, onProgress);
        });
        await expect(
            runScanCleanupConversion(
                {
                    sourcePdfPath: spoofFixture.sourcePdfPath,
                    outputPdfPath: spoofFixture.outputPdfPath,
                    options: baseOptions,
                    provenance: {
                        sourceSha256: originalSourceDigest,
                        nativeBinarySha256s: {},
                    },
                },
                spoofFixture.workerPaths,
                abort1.signal,
                () => undefined,
                basePolicy,
                () => undefined,
                spoofFixture.dependencies,
            ),
        ).rejects.toThrow('Stop after chunk 0');

        // Mutate the on-disk PDF while still passing the stale provenance digest.
        await writeFile(spoofFixture.sourcePdfPath, '%PDF-1.7-mutated-on-disk');
        const spoofRun2Pages: number[] = [];
        spoofFixture.dependencies.runSidecar = vi.fn(async (_binary, manifestPath, _sig, _log, onProgress) => {
            const manifest = JSON.parse(await readFile(manifestPath, 'utf8')) as { pages: ITestManifestPage[] };
            spoofRun2Pages.push(...manifest.pages.map((page) => page.sourcePageIndex + 1));
            await spoofFixture.writeDefaultSidecarOutputs(manifest, onProgress);
        });
        await runScanCleanupConversion(
            {
                sourcePdfPath: spoofFixture.sourcePdfPath,
                outputPdfPath: spoofFixture.outputPdfPath,
                options: baseOptions,
                provenance: {
                    sourceSha256: originalSourceDigest,
                    nativeBinarySha256s: {},
                },
            },
            spoofFixture.workerPaths,
            new AbortController().signal,
            () => undefined,
            basePolicy,
            () => undefined,
            spoofFixture.dependencies,
        );
        expect(spoofRun2Pages).toEqual([1, 2, 3, 4]);

        // 2. Native tool identity change invalidates checkpoint.
        const toolFixture = await createStreamingFixture({
            pageCount: 4,
            useScratchDir: false,
            useCheckpointDir: true,
            streamingHandoff: {
                maxInFlightPages: 4,
                maxChunkPages: 2,
            },
        });
        const abortTool = new AbortController();
        let toolChunks = 0;
        toolFixture.dependencies.hashNativeBinary = vi.fn(async () => '1'.repeat(64));
        toolFixture.dependencies.runSidecar = vi.fn(async (_binary, manifestPath, sig, _log, onProgress) => {
            toolChunks += 1;
            if (toolChunks === 2) {
                abortTool.abort(new DOMException('Stop tool run', 'AbortError'));
                sig.throwIfAborted();
            }
            const manifest = JSON.parse(await readFile(manifestPath, 'utf8')) as { pages: ITestManifestPage[] };
            await toolFixture.writeDefaultSidecarOutputs(manifest, onProgress);
        });
        await expect(
            runScanCleanupConversion(
                {
                    sourcePdfPath: toolFixture.sourcePdfPath,
                    outputPdfPath: toolFixture.outputPdfPath,
                    options: baseOptions,
                },
                toolFixture.workerPaths,
                abortTool.signal,
                () => undefined,
                basePolicy,
                () => undefined,
                toolFixture.dependencies,
            ),
        ).rejects.toThrow('Stop tool run');

        toolFixture.dependencies.hashNativeBinary = vi.fn(async () => '2'.repeat(64));
        const toolRun2Pages: number[] = [];
        toolFixture.dependencies.runSidecar = vi.fn(async (_binary, manifestPath, _sig, _log, onProgress) => {
            const manifest = JSON.parse(await readFile(manifestPath, 'utf8')) as { pages: ITestManifestPage[] };
            toolRun2Pages.push(...manifest.pages.map((page) => page.sourcePageIndex + 1));
            await toolFixture.writeDefaultSidecarOutputs(manifest, onProgress);
        });
        await runScanCleanupConversion(
            {
                sourcePdfPath: toolFixture.sourcePdfPath,
                outputPdfPath: toolFixture.outputPdfPath,
                options: baseOptions,
            },
            toolFixture.workerPaths,
            new AbortController().signal,
            () => undefined,
            basePolicy,
            () => undefined,
            toolFixture.dependencies,
        );
        expect(toolRun2Pages).toEqual([1, 2, 3, 4]);

        // 3. Detection-store recommendation change invalidates checkpoint.
        const detectFixture = await createStreamingFixture({
            pageCount: 4,
            useScratchDir: false,
            useCheckpointDir: true,
            streamingHandoff: {
                maxInFlightPages: 4,
                maxChunkPages: 2,
            },
        });
        const makeDetectionStore = async (recommendedMode: 'bw' | 'grayscale') => {
            const store = await createFileBackedScanCleanupDetectionResultStore({
                rootDir: detectFixture.root,
                pageCount: 4,
            });
            for (let pageNumber = 1; pageNumber <= 4; pageNumber += 1) {
                await store.append({
                    pageNumber: requirePageNumber(pageNumber),
                    classification: 'single-uncut-page',
                    confidence: 0.99,
                    cutterXPx: null,
                    tier1Verdict: 'single-uncut-page',
                    reconciled: false,
                    clusterAgreement: 1,
                    documentPrior: null,
                    recommendedOutputMode: recommendedMode,
                    recommendedOutputModeConfidence: 0.99,
                    recommendedOutputModeReason: 'bimodal-text',
                });
            }
            return store;
        };
        const autoOptions: IScanCleanupOptions = {
            ...baseOptions,
            outputMode: 'auto',
        };
        const abortDetect = new AbortController();
        let detectChunks = 0;
        detectFixture.dependencies.runSidecar = vi.fn(async (_binary, manifestPath, sig, _log, onProgress) => {
            detectChunks += 1;
            if (detectChunks === 2) {
                abortDetect.abort(new DOMException('Stop detect run', 'AbortError'));
                sig.throwIfAborted();
            }
            const manifest = JSON.parse(await readFile(manifestPath, 'utf8')) as { pages: ITestManifestPage[] };
            await detectFixture.writeDefaultSidecarOutputs(manifest, onProgress);
        });
        const storeRun1 = await makeDetectionStore('bw');
        try {
            await expect(
                runScanCleanupConversion(
                    {
                        sourcePdfPath: detectFixture.sourcePdfPath,
                        outputPdfPath: detectFixture.outputPdfPath,
                        options: autoOptions,
                        detectionResultStore: storeRun1,
                    },
                    detectFixture.workerPaths,
                    abortDetect.signal,
                    () => undefined,
                    basePolicy,
                    () => undefined,
                    detectFixture.dependencies,
                ),
            ).rejects.toThrow('Stop detect run');
        } finally {
            await storeRun1.close();
        }

        const storeRun2 = await makeDetectionStore('grayscale');
        try {
            const detectRun2Pages: number[] = [];
            detectFixture.dependencies.runSidecar = vi.fn(async (_binary, manifestPath, _sig, _log, onProgress) => {
                const manifest = JSON.parse(await readFile(manifestPath, 'utf8')) as { pages: ITestManifestPage[] };
                detectRun2Pages.push(...manifest.pages.map((page) => page.sourcePageIndex + 1));
                await detectFixture.writeDefaultSidecarOutputs(manifest, onProgress);
            });
            await runScanCleanupConversion(
                {
                    sourcePdfPath: detectFixture.sourcePdfPath,
                    outputPdfPath: detectFixture.outputPdfPath,
                    options: autoOptions,
                    detectionResultStore: storeRun2,
                },
                detectFixture.workerPaths,
                new AbortController().signal,
                () => undefined,
                basePolicy,
                () => undefined,
                detectFixture.dependencies,
            );
            expect(detectRun2Pages).toEqual([1, 2, 3, 4]);
        } finally {
            await storeRun2.close();
        }
    });

    it('detects same-size byte corruption, missing required output artifacts, and malformed batch checkpoint state', async () => {
        const fixture = await createStreamingFixture({
            pageCount: 6,
            useScratchDir: false,
            useCheckpointDir: true,
            streamingHandoff: {
                maxInFlightPages: 4,
                maxChunkPages: 2,
            },
        });
        const abortRun1 = new AbortController();
        let chunks1 = 0;
        fixture.dependencies.runSidecar = vi.fn(async (_binary, manifestPath, sig, _log, onProgress) => {
            chunks1 += 1;
            if (chunks1 === 3) {
                abortRun1.abort(new DOMException('Stop before chunk 3', 'AbortError'));
                sig.throwIfAborted();
            }
            const manifest = JSON.parse(await readFile(manifestPath, 'utf8')) as { pages: ITestManifestPage[] };
            await fixture.writeDefaultSidecarOutputs(manifest, onProgress);
        });
        await expect(
            runScanCleanupConversion(
                {
                    sourcePdfPath: fixture.sourcePdfPath,
                    outputPdfPath: fixture.outputPdfPath,
                    options: baseOptions,
                },
                fixture.workerPaths,
                abortRun1.signal,
                () => undefined,
                basePolicy,
                () => undefined,
                fixture.dependencies,
            ),
        ).rejects.toThrow('Stop before chunk 3');

        const [entryName] = await readdir(fixture.checkpointDir!);
        const entryDir = join(fixture.checkpointDir!, entryName!);

        // 1. Same-size byte corruption on page 2's output raster.
        const page2PngPath = await resolveStoredPageArtifactPath(entryDir, 2, 'clean-2-0.png');
        const originalPage2Bytes = await readFile(page2PngPath);
        const flipped = Buffer.from(originalPage2Bytes);
        flipped[0] = (flipped[0]! ^ 0xff) & 0xff;
        expect(flipped.byteLength).toBe(originalPage2Bytes.byteLength);
        await writeFile(page2PngPath, flipped);

        // 2. Missing required output raster on page 3 (even removed from the
        // manifest's artifact list so only metadata completeness catches it).
        const page3PngPath = await resolveStoredPageArtifactPath(entryDir, 3, 'clean-3-0.png');
        await rm(page3PngPath, { force: true });
        const manifestPath = join(entryDir, 'checkpoint.json');
        const manifestObj = JSON.parse(await readFile(manifestPath, 'utf8')) as {
            completedPages: Record<string, { artifacts: Array<{ fileName: string }> }>;
        };
        manifestObj.completedPages['3']!.artifacts = manifestObj.completedPages['3']!.artifacts.filter(
            (artifact) => artifact.fileName !== 'clean-3-0.png',
        );
        await writeFile(manifestPath, `${JSON.stringify(manifestObj, null, 2)}\n`);

        const run2Pages: number[] = [];
        fixture.dependencies.runSidecar = vi.fn(async (_binary, mPath, _sig, _log, onProgress) => {
            const manifest = JSON.parse(await readFile(mPath, 'utf8')) as { pages: ITestManifestPage[] };
            run2Pages.push(...manifest.pages.map((page) => page.sourcePageIndex + 1));
            await fixture.writeDefaultSidecarOutputs(manifest, onProgress);
        });
        const summary = await runScanCleanupConversion(
            {
                sourcePdfPath: fixture.sourcePdfPath,
                outputPdfPath: fixture.outputPdfPath,
                options: baseOptions,
            },
            fixture.workerPaths,
            new AbortController().signal,
            () => undefined,
            basePolicy,
            () => undefined,
            fixture.dependencies,
        );
        expect(summary.outputPages).toBe(6);
        // Pages 1 and 4 resumed; corrupted page 2, incomplete page 3, and unrun pages 5, 6 executed.
        expect(run2Pages).toEqual([2, 3, 5, 6]);

        // 3. Malformed batch state JSON (valid digest, invalid summary schema)
        // must be rejected as a cache miss and recomputed cleanly.
        const pipeline = await loadScanCleanupPipelineWithBatchPages(2);
        const batchFixture = await createStreamingFixture({
            pageCount: 3,
            useScratchDir: false,
            useCheckpointDir: true,
        });
        const abortBatch = new AbortController();
        batchFixture.dependencies.runSidecar = vi.fn(async (_binary, mPath, sig, _log, onProgress) => {
            const manifest = JSON.parse(await readFile(mPath, 'utf8')) as { pages: ITestManifestPage[] };
            const pages = manifest.pages.map((page) => page.sourcePageIndex + 1);
            if (pages.includes(3)) {
                abortBatch.abort(new DOMException('Stop before batch 1', 'AbortError'));
                sig.throwIfAborted();
            }
            await batchFixture.writeDefaultSidecarOutputs(manifest, onProgress);
        });
        await expect(
            pipeline.runScanCleanupConversion(
                {
                    sourcePdfPath: batchFixture.sourcePdfPath,
                    outputPdfPath: batchFixture.outputPdfPath,
                    options: baseOptions,
                },
                batchFixture.workerPaths,
                abortBatch.signal,
                () => undefined,
                basePolicy,
                () => undefined,
                batchFixture.dependencies,
            ),
        ).rejects.toThrow('Stop before batch 1');

        const [batchEntryName] = await readdir(batchFixture.checkpointDir!);
        const batchEntryDir = join(batchFixture.checkpointDir!, batchEntryName!);
        const batchManifestPath = join(batchEntryDir, 'checkpoint.json');
        const batchManifest = JSON.parse(await readFile(batchManifestPath, 'utf8')) as {
            completedBatches: Record<
                string,
                {
                    stateFileName: string;
                    stateSizeBytes: number;
                    stateSha256: string;
                }
            >;
        };
        const batch0Record = batchManifest.completedBatches['0']!;
        const batch0StatePath = join(batchEntryDir, 'artifacts', 'batch-0', batch0Record.stateFileName);
        const batch0State = JSON.parse(await readFile(batch0StatePath, 'utf8')) as {
            summary: Record<string, unknown>;
        };
        batch0State.summary.outputPages = 'corrupt-not-a-number';
        const malformedText = `${JSON.stringify(batch0State, null, 2)}\n`;
        await writeFile(batch0StatePath, malformedText);
        batch0Record.stateSizeBytes = Buffer.byteLength(malformedText, 'utf8');
        batch0Record.stateSha256 = createHash('sha256').update(malformedText).digest('hex');
        await writeFile(batchManifestPath, `${JSON.stringify(batchManifest, null, 2)}\n`);

        const batchRun2Pages: number[] = [];
        batchFixture.dependencies.runSidecar = vi.fn(async (_binary, mPath, _sig, _log, onProgress) => {
            const manifest = JSON.parse(await readFile(mPath, 'utf8')) as { pages: ITestManifestPage[] };
            batchRun2Pages.push(...manifest.pages.map((page) => page.sourcePageIndex + 1));
            await batchFixture.writeDefaultSidecarOutputs(manifest, onProgress);
        });
        const repairedSummary = await pipeline.runScanCleanupConversion(
            {
                sourcePdfPath: batchFixture.sourcePdfPath,
                outputPdfPath: batchFixture.outputPdfPath,
                options: baseOptions,
            },
            batchFixture.workerPaths,
            new AbortController().signal,
            () => undefined,
            basePolicy,
            () => undefined,
            batchFixture.dependencies,
        );
        expect(repairedSummary.outputPages).toBe(3);
        expect(batchRun2Pages).toEqual([1, 2, 3]);
    });

    it('rejects symlinked entry, artifacts, page, and leaf paths without traversing outside checkpointDir', async () => {
        const root = await mkdtemp(join(tmpdir(), 'scan-cleanup-ckpt-symlink-'));
        roots.push(root);
        const outsideDir = join(root, 'outside');
        const sentinelPath = join(outsideDir, 'sentinel.txt');
        await mkdir(outsideDir, { recursive: true });
        await writeFile(sentinelPath, 'outside-secret-payload');

        const sourcePdfPath = join(root, 'source.pdf');
        await writeFile(sourcePdfPath, '%PDF-1.7-symlink');
        const sourceSha256 = createHash('sha256').update('%PDF-1.7-symlink').digest('hex');
        const witness = computeScanCleanupCheckpointWitness({
            sourceSha256,
            request: {
                sourcePdfPath,
                outputPdfPath: join(root, 'out.pdf'),
                options: baseOptions,
            },
            resolvedOptions: baseOptions,
            pageScope: [1],
            documentPageCount: 1,
            documentCanvas: null,
            losslessRun: false,
        });
        const planSignature = computeScanCleanupRenderPlanSignature({
            documentCanvas: null,
            rasterFormat: 'ppm',
            pages: [],
        });

        // Case 1: Symlinked entry directory.
        const ckpt1 = join(root, 'ckpt-1');
        await mkdir(ckpt1, { recursive: true });
        await symlink(outsideDir, join(ckpt1, `entry-${witness.witnessId}`));
        await expect(
            openScanCleanupConversionCheckpoint({
                checkpointDir: ckpt1,
                sourcePdfPath,
                witness,
                documentPageCount: 1,
                mode: 'batch',
                log: () => undefined,
            }),
        ).rejects.toThrow(/symbolic link/u);
        expect(await readFile(sentinelPath, 'utf8')).toBe('outside-secret-payload');

        // Case 2: Symlinked artifacts directory inside an existing valid entry.
        const ckpt2 = join(root, 'ckpt-2');
        const initialHandle2 = await openScanCleanupConversionCheckpoint({
            checkpointDir: ckpt2,
            sourcePdfPath,
            witness,
            documentPageCount: 1,
            mode: 'batch',
            log: () => undefined,
        });
        const entry2Artifacts = join(initialHandle2.entryDir, 'artifacts');
        await initialHandle2.close();
        await rm(entry2Artifacts, {
            recursive: true,
            force: true,
        });
        await symlink(outsideDir, entry2Artifacts);
        await expect(
            openScanCleanupConversionCheckpoint({
                checkpointDir: ckpt2,
                sourcePdfPath,
                witness,
                documentPageCount: 1,
                mode: 'batch',
                log: () => undefined,
            }),
        ).rejects.toThrow(/symbolic link/u);
        expect(await readFile(sentinelPath, 'utf8')).toBe('outside-secret-payload');

        // Case 3 & 4: Symlinked page-1 directory and symlinked leaf file.
        const ckpt3 = join(root, 'ckpt-3');
        const scratch3 = join(root, 'scratch-3');
        const restoreScratch3 = join(root, 'restore-3');
        await Promise.all([mkdir(scratch3, { recursive: true }), mkdir(restoreScratch3, { recursive: true })]);
        const handle3 = await openScanCleanupConversionCheckpoint({
            checkpointDir: ckpt3,
            sourcePdfPath,
            witness,
            documentPageCount: 1,
            mode: 'batch',
            log: () => undefined,
        });
        const pageMetaPath = join(scratch3, 'clean-1-page.json');
        const outMetaPath = join(scratch3, 'clean-1-0.json');
        const outPngPath = join(scratch3, 'clean-1-0.png');
        await writeFile(pageMetaPath, JSON.stringify(pageMetadata()));
        await writeFile(outMetaPath, JSON.stringify(outputMetadata()));
        await writeFile(outPngPath, PNG);
        await handle3.commitCompletedPages(
            [
                {
                    pageNumber: 1,
                    artifacts: [
                        {
                            scratchPath: pageMetaPath,
                            fileName: 'clean-1-page.json',
                        },
                        {
                            scratchPath: outMetaPath,
                            fileName: 'clean-1-0.json',
                        },
                        {
                            scratchPath: outPngPath,
                            fileName: 'clean-1-0.png',
                        },
                    ],
                },
            ],
            planSignature,
        );

        // Case 4: Replace leaf clean-1-0.png with a symlink to an unreadable sentinelPath.
        // Making sentinelPath 0o000 verifies restore rejects via O_NOFOLLOW without
        // opening/reading the symlink target or writing anything to restoreScratch3.
        const storedPngPath = await resolveStoredPageArtifactPath(handle3.entryDir, 1, 'clean-1-0.png');
        await rm(storedPngPath, { force: true });
        await symlink(sentinelPath, storedPngPath);
        await chmod(sentinelPath, 0o000);
        try {
            const restoredLeaf = await handle3.restoreCompletedPages(restoreScratch3, [1], planSignature);
            expect(restoredLeaf.size).toBe(0);
            expect(await readdir(restoreScratch3)).toEqual([]);
        } finally {
            await chmod(sentinelPath, 0o644);
        }
        expect(await readFile(sentinelPath, 'utf8')).toBe('outside-secret-payload');

        // Case 3: Re-commit page 1, then replace page-1 dir with a symlink to outsideDir.
        await handle3.commitCompletedPages(
            [
                {
                    pageNumber: 1,
                    artifacts: [
                        {
                            scratchPath: pageMetaPath,
                            fileName: 'clean-1-page.json',
                        },
                        {
                            scratchPath: outMetaPath,
                            fileName: 'clean-1-0.json',
                        },
                        {
                            scratchPath: outPngPath,
                            fileName: 'clean-1-0.png',
                        },
                    ],
                },
            ],
            planSignature,
        );
        const storedPageDir = join(handle3.entryDir, 'artifacts', 'page-1');
        await rm(storedPageDir, {
            recursive: true,
            force: true,
        });
        await symlink(outsideDir, storedPageDir);
        await chmod(sentinelPath, 0o000);
        try {
            const restoredPageDir = await handle3.restoreCompletedPages(restoreScratch3, [1], planSignature);
            expect(restoredPageDir.size).toBe(0);
            expect(await readdir(restoreScratch3)).toEqual([]);
        } finally {
            await chmod(sentinelPath, 0o644);
        }
        expect(await readFile(sentinelPath, 'utf8')).toBe('outside-secret-payload');
        await handle3.complete();
        expect(await readFile(sentinelPath, 'utf8')).toBe('outside-secret-payload');
    });

    it('rejects a symlinked .checkpoint.lock without following or modifying its target', async () => {
        const root = await mkdtemp(join(tmpdir(), 'scan-cleanup-ckpt-symlink-lock-'));
        roots.push(root);
        const outsideDir = join(root, 'outside');
        const sentinelPath = join(outsideDir, 'sentinel.txt');
        await mkdir(outsideDir, { recursive: true });
        await writeFile(sentinelPath, 'outside-lock-sentinel');

        const ckptDir = join(root, 'checkpoints');
        await mkdir(ckptDir, { recursive: true });
        await symlink(sentinelPath, join(ckptDir, '.checkpoint.lock'));

        const sourcePdfPath = join(root, 'source.pdf');
        await writeFile(sourcePdfPath, '%PDF-1.7-symlink-lock');
        const sourceSha256 = createHash('sha256').update('%PDF-1.7-symlink-lock').digest('hex');
        const witness = computeScanCleanupCheckpointWitness({
            sourceSha256,
            request: {
                sourcePdfPath,
                outputPdfPath: join(root, 'out.pdf'),
                options: baseOptions,
            },
            resolvedOptions: baseOptions,
            pageScope: [1],
            documentPageCount: 1,
            documentCanvas: null,
            losslessRun: false,
        });

        await expect(
            openScanCleanupConversionCheckpoint({
                checkpointDir: ckptDir,
                sourcePdfPath,
                witness,
                documentPageCount: 1,
                mode: 'batch',
                log: () => undefined,
            }),
        ).rejects.toThrow(/symbolic link/u);
        expect(await readFile(sentinelPath, 'utf8')).toBe('outside-lock-sentinel');
    });

    it('reclaims checkpoint lock and entry lease owned by a force-terminated Node worker sharing process.pid', async () => {
        const root = await mkdtemp(join(tmpdir(), 'scan-cleanup-worker-owner-reclaim-'));
        roots.push(root);
        const checkpointDir = join(root, 'checkpoints');
        const sourcePdfPath = join(root, 'source.pdf');
        await writeFile(sourcePdfPath, '%PDF-1.7-worker-force-term');
        const sourceSha256 = createHash('sha256').update('%PDF-1.7-worker-force-term').digest('hex');
        const witnessA = computeScanCleanupCheckpointWitness({
            sourceSha256,
            request: {
                sourcePdfPath,
                outputPdfPath: join(root, 'out-a.pdf'),
                options: baseOptions,
            },
            resolvedOptions: baseOptions,
            pageScope: [1],
            documentPageCount: 1,
            documentCanvas: null,
            losslessRun: false,
        });
        const witnessB = computeScanCleanupCheckpointWitness({
            sourceSha256,
            request: {
                sourcePdfPath,
                outputPdfPath: join(root, 'out-b.pdf'),
                options: {
                    ...baseOptions,
                    crop: true,
                },
            },
            resolvedOptions: {
                ...baseOptions,
                crop: true,
            },
            pageScope: [1],
            documentPageCount: 1,
            documentCanvas: null,
            losslessRun: false,
        });

        const workerSource = `
            import {rename} from 'node:fs/promises';
            import {parentPort, workerData} from 'node:worker_threads';
            import {openScanCleanupConversionCheckpoint} from '@evb/scan-cleanup/core/conversionCheckpoint';

            const data = workerData as {
                checkpointDir: string;
                sourcePdfPath: string;
                witness: {sourceSha256: string; optionsSignature: string; witnessId: string};
                ownerId: string;
            };
            void openScanCleanupConversionCheckpoint({
                checkpointDir: data.checkpointDir,
                sourcePdfPath: data.sourcePdfPath,
                witness: data.witness,
                documentPageCount: 1,
                mode: 'batch',
                ownerId: data.ownerId,
                log: () => undefined,
                fileSystem: {
                    rename: async (oldPath, newPath) => {
                        if (String(newPath).endsWith('checkpoint.json')) {
                            parentPort?.postMessage({kind: 'holding-lock-and-lease'});
                            await new Promise(() => undefined);
                        }
                        await rename(oldPath, newPath);
                    },
                },
            });
        `;
        const built = await buildWithEsbuild({
            bundle: true,
            format: 'cjs',
            platform: 'node',
            target: 'node22',
            tsconfig: resolve(process.cwd(), 'tsconfig.base.json'),
            write: false,
            stdin: {
                contents: workerSource,
                loader: 'ts',
                resolveDir: process.cwd(),
                sourcefile: 'checkpoint-owner-force-term-worker.ts',
            },
        });
        const workerCode = built.outputFiles[0]!.text;
        const ownerId = 'worker-job-force-term-1';
        const worker = new Worker(workerCode, {
            eval: true,
            workerData: {
                checkpointDir,
                sourcePdfPath,
                witness: witnessA,
                ownerId,
            },
        });

        try {
            const holding = Promise.withResolvers<void>();
            worker.on('message', (message: { kind?: string }) => {
                if (message.kind === 'holding-lock-and-lease') {
                    holding.resolve();
                }
            });
            worker.on('error', (error) => holding.reject(error));
            await holding.promise;

            // Worker shares process.pid and currently holds BOTH .checkpoint.lock
            // and .lease-* inside entry-<witnessId>.
            const lockPath = join(checkpointDir, '.checkpoint.lock');
            const lockData = JSON.parse(await readFile(lockPath, 'utf8')) as {
                pid: number;
                ownerId: string;
            };
            expect(lockData.pid).toBe(process.pid);
            expect(lockData.ownerId).toBe(ownerId);

            const entryDir = join(checkpointDir, `entry-${witnessA.witnessId}`);
            const entryFilesBefore = await readdir(entryDir);
            expect(entryFilesBefore.filter((name) => name.startsWith('.lease-'))).toHaveLength(1);

            await expect(
                openScanCleanupConversionCheckpoint({
                    checkpointDir,
                    sourcePdfPath,
                    witness: witnessB,
                    documentPageCount: 1,
                    mode: 'batch',
                    log: () => undefined,
                    lockTimeoutMs: 50,
                }),
            ).rejects.toThrow(/Timed out waiting for scan cleanup checkpoint lock/u);

            // Force-terminate the worker thread and wait for confirmed exit.
            await worker.terminate();

            // Because the worker shared process.pid with main, the lock is still
            // on disk until owner reclamation runs post-exit.
            expect(existsSync(lockPath)).toBe(true);

            const reclaimed = await reclaimScanCleanupCheckpointOwner(checkpointDir, ownerId);
            expect(reclaimed.reclaimedDirLock).toBe(true);
            expect(reclaimed.reclaimedLeases).toBe(1);
            expect(existsSync(lockPath)).toBe(false);
            const entryFilesAfter = await readdir(entryDir);
            expect(entryFilesAfter.filter((name) => name.startsWith('.lease-'))).toEqual([]);

            // Next open succeeds immediately and reclaims the unleased abandoned entry.
            const nextHandle = await openScanCleanupConversionCheckpoint({
                checkpointDir,
                sourcePdfPath,
                witness: witnessB,
                documentPageCount: 1,
                mode: 'batch',
                log: () => undefined,
                lockTimeoutMs: 500,
            });
            expect(existsSync(entryDir)).toBe(false);
            await nextHandle.complete();
        } finally {
            await worker.terminate().catch(() => undefined);
        }
    });

    const createContenderWorkerHarness = async () => {
        const workerSource = `
            import {rename} from 'node:fs/promises';
            import {parentPort, workerData} from 'node:worker_threads';
            import {openScanCleanupConversionCheckpoint} from '@evb/scan-cleanup/core/conversionCheckpoint';

            const data = workerData as {
                checkpointDir: string;
                sourcePdfPath: string;
                witness: {sourceSha256: string; optionsSignature: string; witnessId: string};
                ownerId: string;
                pauseAtLockLstatHit?: number;
                pauseAfterLockOpenBeforeWrite?: boolean;
                pauseBeforeReclaim?: boolean;
                pauseAtUnlink?: boolean;
                pauseAtRename?: boolean;
            };
            const waiters = new Map<string, () => void>();
            parentPort?.on('message', (message: {release?: string}) => {
                if (typeof message.release === 'string') {
                    const resolver = waiters.get(message.release);
                    waiters.delete(message.release);
                    resolver?.();
                }
            });
            const waitForRelease = (stage: string, extra: Record<string, unknown> = {}) => new Promise<void>(resolveStage => {
                waiters.set(stage, resolveStage);
                parentPort?.postMessage({kind: stage, ...extra});
            });
            let lstatHits = 0;
            let pausedOpenOnce = false;
            let pausedReclaimOnce = false;
            let pausedUnlinkOnce = false;
            let pausedRenameOnce = false;

            void (async () => {
                try {
                    const handle = await openScanCleanupConversionCheckpoint({
                        checkpointDir: data.checkpointDir,
                        sourcePdfPath: data.sourcePdfPath,
                        witness: data.witness,
                        documentPageCount: 1,
                        mode: 'batch',
                        ownerId: data.ownerId,
                        log: () => undefined,
                        fileSystem: {
                            afterLockLstat: async info => {
                                lstatHits += 1;
                                parentPort?.postMessage({kind: \`lstatHit-\${String(lstatHits)}\`, ...info});
                                if (lstatHits === data.pauseAtLockLstatHit) {
                                    await waitForRelease('afterLockLstat', info);
                                }
                            },
                            ...(data.pauseAfterLockOpenBeforeWrite
                                ? {
                                    afterLockOpenBeforeWrite: async info => {
                                        if (!pausedOpenOnce) {
                                            pausedOpenOnce = true;
                                            await waitForRelease('afterLockOpenBeforeWrite', info);
                                        }
                                    },
                                }
                                : {}),
                            beforeStaleLockReclaim: async info => {
                                parentPort?.postMessage({kind: 'sawStaleLock', ...info});
                                parentPort?.postMessage({kind: 'enteredReclaim', ...info});
                                if (data.pauseBeforeReclaim && !pausedReclaimOnce) {
                                    pausedReclaimOnce = true;
                                    await waitForRelease('beforeStaleLockReclaim', info);
                                }
                            },
                            beforeStaleLockUnlink: async info => {
                                if (data.pauseAtUnlink && !pausedUnlinkOnce) {
                                    pausedUnlinkOnce = true;
                                    await waitForRelease('beforeStaleLockUnlink', info);
                                }
                            },
                            rename: async (oldPath, newPath) => {
                                if (data.pauseAtRename && !pausedRenameOnce && String(newPath).endsWith('checkpoint.json')) {
                                    pausedRenameOnce = true;
                                    await waitForRelease('atRename');
                                }
                                await rename(oldPath, newPath);
                            },
                        },
                    });
                    await handle.close();
                    parentPort?.postMessage({kind: 'done'});
                } catch (error) {
                    parentPort?.postMessage({
                        kind: 'error',
                        message: error instanceof Error ? error.message : String(error),
                    });
                }
            })();
        `;
        const built = await buildWithEsbuild({
            bundle: true,
            format: 'cjs',
            platform: 'node',
            target: 'node22',
            tsconfig: resolve(process.cwd(), 'tsconfig.base.json'),
            write: false,
            stdin: {
                contents: workerSource,
                loader: 'ts',
                resolveDir: process.cwd(),
                sourcefile: 'checkpoint-contender-harness-worker.ts',
            },
        });
        const workerCode = built.outputFiles[0]!.text;

        return (workerData: Record<string, unknown>) => {
            const worker = new Worker(workerCode, {
                eval: true,
                workerData,
            });
            const events = new Map<string, PromiseWithResolvers<Record<string, unknown>>>();
            const received = new Map<string, Record<string, unknown>>();
            let doneFlag = false;
            let terminalFailure: Error | null = null;
            const done = Promise.withResolvers<void>();
            const failAllPending = (error: Error) => {
                terminalFailure ??= error;
                done.reject(error);
                for (const waiter of events.values()) {
                    waiter.reject(error);
                }
                events.clear();
            };
            worker.on('message', (message: Record<string, unknown>) => {
                const kind = String(message.kind ?? '');
                if (kind === 'done') {
                    doneFlag = true;
                    done.resolve();
                    for (const [stage, waiter] of events) {
                        waiter.reject(new Error(`Contender worker finished before reaching stage "${stage}"`));
                    }
                    events.clear();
                    return;
                }
                if (kind === 'error') {
                    failAllPending(new Error(String(message.message ?? 'worker error')));
                    return;
                }
                received.set(kind, message);
                events.get(kind)?.resolve(message);
                events.delete(kind);
            });
            worker.on('error', (error) => {
                failAllPending(error instanceof Error ? error : new Error(String(error)));
            });
            worker.on('exit', (code) => {
                if (!doneFlag) {
                    failAllPending(new Error(`Contender worker exited early with code ${String(code)}`));
                }
            });
            return {
                worker,
                done: done.promise,
                isDone: () => doneFlag,
                sawEvent: (stage: string) => received.has(stage),
                waitFor(stage: string) {
                    const existing = received.get(stage);
                    if (existing !== undefined) {
                        return Promise.resolve(existing);
                    }
                    if (terminalFailure !== null) {
                        return Promise.reject(terminalFailure);
                    }
                    if (doneFlag) {
                        return Promise.reject(new Error(`Contender worker already finished before stage "${stage}"`));
                    }
                    let waiter = events.get(stage);
                    if (waiter === undefined) {
                        waiter = Promise.withResolvers<Record<string, unknown>>();
                        events.set(stage, waiter);
                    }
                    return waiter.promise;
                },
                release(stage: string) {
                    worker.postMessage({ release: stage });
                },
            };
        };
    };

    it('never unlinks a live successor fresh 0-byte .checkpoint.lock when a contender pauses between lstat and read or enters reclaim on a stale snapshot', async () => {
        const spawnContender = await createContenderWorkerHarness();

        const root = await mkdtemp(join(tmpdir(), 'scan-cleanup-s14-fresh-zero-byte-'));
        roots.push(root);
        const sourcePdfPath = join(root, 'source.pdf');
        await writeFile(sourcePdfPath, '%PDF-1.7-s14-fresh-zero-byte');
        const sourceSha256 = createHash('sha256').update('%PDF-1.7-s14-fresh-zero-byte').digest('hex');
        const witnessA = computeScanCleanupCheckpointWitness({
            sourceSha256,
            request: {
                sourcePdfPath,
                outputPdfPath: join(root, 'out-a.pdf'),
                options: baseOptions,
            },
            resolvedOptions: baseOptions,
            pageScope: [1],
            documentPageCount: 1,
            documentCanvas: null,
            losslessRun: false,
        });
        const witnessB = computeScanCleanupCheckpointWitness({
            sourceSha256,
            request: {
                sourcePdfPath,
                outputPdfPath: join(root, 'out-b.pdf'),
                options: {
                    ...baseOptions,
                    crop: true,
                },
            },
            resolvedOptions: {
                ...baseOptions,
                crop: true,
            },
            pageScope: [1],
            documentPageCount: 1,
            documentCanvas: null,
            losslessRun: false,
        });

        // Race 1: Contender 1 pauses after `lstat` on an old lock (>10s old),
        // Contender 2 reclaims it and holds a fresh 0-byte `.checkpoint.lock`
        // right after `open(..., O_CREAT | O_EXCL)`, then Contender 1 resumes.
        const ckptDir1 = join(root, 'ckpt-race-lstat-vs-fresh-zero');
        await mkdir(ckptDir1, { recursive: true });
        const lockPath1 = join(ckptDir1, '.checkpoint.lock');
        await writeFile(
            lockPath1,
            JSON.stringify({
                pid: 999_999_999,
                ownerId: 'dead-old-owner',
                token: 'olddeadtoken11111111111111111111',
                acquiredAtMs: Date.now() - 15_000,
            }),
        );
        const oldDate = new Date(Date.now() - 15_000);
        await utimes(lockPath1, oldDate, oldDate);

        const contender1 = spawnContender({
            checkpointDir: ckptDir1,
            sourcePdfPath,
            witness: witnessA,
            ownerId: 'contender-s14-1',
            pauseAtLockLstatHit: 1,
        });
        let contender2: ReturnType<typeof spawnContender> | null = null;
        try {
            // Contender 1 observed the 15s-old `mtimeMs` via `lstat` and paused.
            await contender1.waitFor('afterLockLstat');

            // Contender 2 reclaims the old lock and creates a brand-new 0-byte
            // `.checkpoint.lock`, pausing before writing metadata.
            contender2 = spawnContender({
                checkpointDir: ckptDir1,
                sourcePdfPath,
                witness: witnessB,
                ownerId: 'contender-s14-2',
                pauseAfterLockOpenBeforeWrite: true,
                pauseAtRename: true,
            });
            await contender2.waitFor('afterLockOpenBeforeWrite');

            const freshZeroStatsBefore = await stat(lockPath1);
            expect(freshZeroStatsBefore.size).toBe(0);

            // Resume Contender 1: it reads the fresh 0-byte lock via
            // `readRegularFileNoFollow` and MUST use the fd's fresh `mtimeMs`
            // (not the stale `lstat` mtime), so it never enters reclaim and
            // never unlinks Contender 2's fresh 0-byte lock.
            contender1.release('afterLockLstat');
            await contender1.waitFor('lstatHit-2');

            const freshZeroStatsAfter = await stat(lockPath1);
            expect(freshZeroStatsAfter.dev).toBe(freshZeroStatsBefore.dev);
            expect(freshZeroStatsAfter.ino).toBe(freshZeroStatsBefore.ino);
            expect(freshZeroStatsAfter.size).toBe(0);
            expect(contender1.sawEvent('enteredReclaim')).toBe(false);
            expect(contender1.isDone()).toBe(false);

            // Let Contender 2 finish writing its lock metadata and reach rename.
            contender2.release('afterLockOpenBeforeWrite');
            await contender2.waitFor('atRename');

            const liveLock = JSON.parse(await readFile(lockPath1, 'utf8')) as {
                pid: number;
                ownerId: string;
            };
            expect(liveLock.pid).toBe(process.pid);
            expect(liveLock.ownerId).toBe('contender-s14-2');
            expect(contender1.isDone()).toBe(false);

            // Release Contender 2: both contenders serialize cleanly and complete.
            contender2.release('atRename');
            await Promise.all([contender1.done, contender2.done]);
            expect((await readdir(ckptDir1)).filter((name) => name.startsWith('.checkpoint.'))).toEqual([]);
        } finally {
            await Promise.all([
                contender1.worker.terminate().catch(() => undefined),
                contender2?.worker.terminate().catch(() => undefined),
            ]);
        }

        // Race 2: Even when a contender already entered `tryReclaimLockFileSerialized`
        // for an old corrupt 0-byte lock (`staleToken === null`), rechecking
        // `currentTarget.mtimeMs` under the exclusive reclaim lock prevents
        // unlinking a live successor's fresh 0-byte lock.
        const ckptDir2 = join(root, 'ckpt-race-reclaim-corrupt-recheck');
        await mkdir(ckptDir2, { recursive: true });
        const lockPath2 = join(ckptDir2, '.checkpoint.lock');
        await writeFile(lockPath2, '');
        await utimes(lockPath2, oldDate, oldDate);

        const contender3 = spawnContender({
            checkpointDir: ckptDir2,
            sourcePdfPath,
            witness: witnessA,
            ownerId: 'contender-s14-3',
            pauseBeforeReclaim: true,
            pauseAtUnlink: true,
        });
        let contender4: ReturnType<typeof spawnContender> | null = null;
        try {
            await contender3.waitFor('beforeStaleLockReclaim');

            // Contender 4 reclaims the old corrupt 0-byte lock and opens a
            // fresh 0-byte `.checkpoint.lock`, pausing before writing metadata.
            contender4 = spawnContender({
                checkpointDir: ckptDir2,
                sourcePdfPath,
                witness: witnessB,
                ownerId: 'contender-s14-4',
                pauseAfterLockOpenBeforeWrite: true,
                pauseAtRename: true,
            });
            await contender4.waitFor('afterLockOpenBeforeWrite');

            const freshStatsBefore2 = await stat(lockPath2);
            expect(freshStatsBefore2.size).toBe(0);

            // Wake Contender 3 so it acquires its reclaim lock and runs the
            // under-reclaim-lock verification against Contender 4's fresh 0-byte lock.
            contender3.release('beforeStaleLockReclaim');
            await contender3.waitFor('beforeStaleLockUnlink');
            contender3.release('beforeStaleLockUnlink');

            await expect
                .poll(async () => (await readdir(ckptDir2)).filter((name) => name.startsWith('.checkpoint.reclaim-')).length)
                .toBe(0);

            const freshStatsAfter2 = await stat(lockPath2);
            expect(freshStatsAfter2.dev).toBe(freshStatsBefore2.dev);
            expect(freshStatsAfter2.ino).toBe(freshStatsBefore2.ino);
            expect(freshStatsAfter2.size).toBe(0);
            expect(contender3.isDone()).toBe(false);

            contender4.release('afterLockOpenBeforeWrite');
            await contender4.waitFor('atRename');
            expect(contender3.isDone()).toBe(false);

            contender4.release('atRename');
            await Promise.all([contender3.done, contender4.done]);
            expect((await readdir(ckptDir2)).filter((name) => name.startsWith('.checkpoint.'))).toEqual([]);
        } finally {
            await Promise.all([
                contender3.worker.terminate().catch(() => undefined),
                contender4?.worker.terminate().catch(() => undefined),
            ]);
        }
    });

    it('preserves previously committed page and batch generations if a replacement commit fails during manifest rename', async () => {
        const root = await mkdtemp(join(tmpdir(), 'scan-cleanup-cr5-cr9-generations-'));
        roots.push(root);
        const checkpointDir = join(root, 'checkpoints');
        const scratchV1 = join(root, 'scratch-v1');
        const scratchV2 = join(root, 'scratch-v2');
        const restoreScratch = join(root, 'restore');
        await Promise.all([
            mkdir(scratchV1, { recursive: true }),
            mkdir(scratchV2, { recursive: true }),
            mkdir(restoreScratch, { recursive: true }),
        ]);
        const sourcePdfPath = join(root, 'source.pdf');
        await writeFile(sourcePdfPath, '%PDF-1.7-generations');
        const sourceSha256 = createHash('sha256').update('%PDF-1.7-generations').digest('hex');
        const witness = computeScanCleanupCheckpointWitness({
            sourceSha256,
            request: {
                sourcePdfPath,
                outputPdfPath: join(root, 'out.pdf'),
                options: baseOptions,
            },
            resolvedOptions: baseOptions,
            pageScope: [1],
            documentPageCount: 1,
            documentCanvas: null,
            losslessRun: false,
        });
        const planSignature = computeScanCleanupRenderPlanSignature({
            documentCanvas: null,
            rasterFormat: 'ppm',
            pages: [],
        });

        let failManifestRename = false;
        const handle = await openScanCleanupConversionCheckpoint({
            checkpointDir,
            sourcePdfPath,
            witness,
            documentPageCount: 1,
            mode: 'streaming',
            log: () => undefined,
            fileSystem: {
                rename: async (oldPath, newPath) => {
                    if (failManifestRename && String(newPath).endsWith('checkpoint.json')) {
                        throw Object.assign(new Error('Simulated replacement manifest rename failure'), { code: 'EIO' });
                    }
                    await rename(oldPath, newPath);
                },
            },
        });

        const writePageSet = async (dir: string, payloadText: string) => {
            const pMeta = join(dir, 'clean-1-page.json');
            const oMeta = join(dir, 'clean-1-0.json');
            const oPng = join(dir, 'clean-1-0.png');
            await writeFile(pMeta, JSON.stringify(pageMetadata()));
            await writeFile(oMeta, JSON.stringify(outputMetadata()));
            await writeFile(oPng, payloadText);
            return [
                {
                    scratchPath: pMeta,
                    fileName: 'clean-1-page.json',
                },
                {
                    scratchPath: oMeta,
                    fileName: 'clean-1-0.json',
                },
                {
                    scratchPath: oPng,
                    fileName: 'clean-1-0.png',
                },
            ];
        };

        // 1. Commit v1 page artifacts, then fail a v2 replacement commit on manifest rename.
        await handle.commitCompletedPages(
            [
                {
                    pageNumber: 1,
                    artifacts: await writePageSet(scratchV1, 'generation-v1-png-payload'),
                },
            ],
            planSignature,
        );

        failManifestRename = true;
        await expect(
            handle.commitCompletedPages(
                [
                    {
                        pageNumber: 1,
                        artifacts: await writePageSet(scratchV2, 'generation-v2-png-payload'),
                    },
                ],
                planSignature,
            ),
        ).rejects.toThrow('Simulated replacement manifest rename failure');

        // v1 artifacts must still restore cleanly with v1 bytes intact!
        failManifestRename = false;
        const restoredPages = await handle.restoreCompletedPages(restoreScratch, [1], planSignature);
        expect([...restoredPages]).toEqual([1]);
        expect(await readFile(join(restoreScratch, 'clean-1-0.png'), 'utf8')).toBe('generation-v1-png-payload');

        // 2. Commit v1 batch checkpoint (0-output empty batch for clean schema),
        // then fail a v2 replacement batch commit on manifest rename.
        const batchSigV1 = 'b'.repeat(64);
        await handle.commitCompletedBatch({
            batchIndex: 0,
            firstPageNumber: 1,
            batchSignature: batchSigV1,
            batchPdfPath: null,
            summary: {
                inputPages: 1,
                outputPages: 0,
                spreadsSplit: 0,
                offcutsDiscarded: 0,
                deskewSkipped: 0,
                cropSkipped: 0,
                excludedPages: 1,
                blankPagesSkipped: 0,
                accessibilityTagsRemoved: false,
                warnings: ['v1-warning'],
            },
            representationReport: null,
            provenanceStamp: null,
            sourceTextPages: [],
            skippedNonAffine: [],
        });

        failManifestRename = true;
        await expect(
            handle.commitCompletedBatch({
                batchIndex: 0,
                firstPageNumber: 1,
                batchSignature: batchSigV1,
                batchPdfPath: null,
                summary: {
                    inputPages: 1,
                    outputPages: 0,
                    spreadsSplit: 0,
                    offcutsDiscarded: 0,
                    deskewSkipped: 0,
                    cropSkipped: 0,
                    excludedPages: 1,
                    blankPagesSkipped: 0,
                    accessibilityTagsRemoved: false,
                    warnings: ['v2-warning'],
                },
                representationReport: null,
                provenanceStamp: null,
                sourceTextPages: [],
                skippedNonAffine: [],
            }),
        ).rejects.toThrow('Simulated replacement manifest rename failure');

        // v1 batch state must remain intact and restorable!
        failManifestRename = false;
        const restoredBatch = await handle.restoreCompletedBatch(0, batchSigV1, [1], join(restoreScratch, 'batch-0.pdf'));
        expect(restoredBatch?.summary.warnings).toEqual(['v1-warning']);
        await handle.complete();
    });

    it('preserves unreadable checkpoints on non-ENOENT read errors instead of deleting or overwriting committed records', async () => {
        const root = await mkdtemp(join(tmpdir(), 'evb-scan-checkpoint-unreadable-'));
        roots.push(root);
        const checkpointDir = join(root, 'checkpoints');
        const scratchP1 = join(root, 'scratch-p1');
        const scratchP2 = join(root, 'scratch-p2');
        const restoreScratch = join(root, 'restore');
        await Promise.all([
            mkdir(checkpointDir, { recursive: true }),
            mkdir(scratchP1, { recursive: true }),
            mkdir(scratchP2, { recursive: true }),
            mkdir(restoreScratch, { recursive: true }),
        ]);
        const sourcePdfPath = join(root, 'source.pdf');
        await writeFile(sourcePdfPath, '%PDF-1.7-unreadable-checkpoint');
        const sourceSha256 = createHash('sha256').update('%PDF-1.7-unreadable-checkpoint').digest('hex');
        const witnessA = computeScanCleanupCheckpointWitness({
            sourceSha256,
            request: { sourcePdfPath, outputPdfPath: join(root, 'out-a.pdf'), options: baseOptions },
            resolvedOptions: baseOptions,
            pageScope: [1, 2],
            documentPageCount: 2,
            documentCanvas: null,
            losslessRun: false,
        });
        const witnessB = computeScanCleanupCheckpointWitness({
            sourceSha256,
            request: { sourcePdfPath, outputPdfPath: join(root, 'out-b.pdf'), options: { ...baseOptions, thickness: 1 } },
            resolvedOptions: { ...baseOptions, thickness: 1 },
            pageScope: [1, 2],
            documentPageCount: 2,
            documentCanvas: null,
            losslessRun: false,
        });
        const planSignature = computeScanCleanupRenderPlanSignature({
            documentCanvas: null,
            rasterFormat: 'ppm',
            pages: [],
        });

        const writePageSet = async (dir: string, pageNumber: number, payloadText: string) => {
            const pMeta = join(dir, `clean-${pageNumber}-page.json`);
            const oMeta = join(dir, `clean-${pageNumber}-0.json`);
            const oPng = join(dir, `clean-${pageNumber}-0.png`);
            await writeFile(pMeta, JSON.stringify(pageMetadata()));
            await writeFile(oMeta, JSON.stringify(outputMetadata()));
            await writeFile(oPng, payloadText);
            return [
                { scratchPath: pMeta, fileName: `clean-${pageNumber}-page.json` },
                { scratchPath: oMeta, fileName: `clean-${pageNumber}-0.json` },
                { scratchPath: oPng, fileName: `clean-${pageNumber}-0.png` },
            ];
        };

        // Commit page 1 into witnessA.
        let failManifestOpenCode: string | null = null;
        const manifestOpenHook: typeof open = async (targetPath, flags, mode) => {
            if (failManifestOpenCode !== null && String(targetPath).endsWith('checkpoint.json')) {
                throw Object.assign(new Error(`Simulated ${failManifestOpenCode}`), { code: failManifestOpenCode });
            }
            return open(targetPath, flags, mode);
        };

        const handleA = await openScanCleanupConversionCheckpoint({
            checkpointDir,
            sourcePdfPath,
            witness: witnessA,
            documentPageCount: 2,
            mode: 'streaming',
            log: () => undefined,
            fileSystem: { open: manifestOpenHook },
        });
        await handleA.commitCompletedPages(
            [{ pageNumber: 1, artifacts: await writePageSet(scratchP1, 1, 'page-1-committed') }],
            planSignature,
        );

        // 1. Manifest merge refuses to overwrite committed page 1 when checkpoint.json open fails with EBUSY.
        failManifestOpenCode = 'EBUSY';
        await expect(
            handleA.commitCompletedPages([{ pageNumber: 2, artifacts: await writePageSet(scratchP2, 2, 'page-2-blocked') }], planSignature),
        ).rejects.toThrow('Scan cleanup checkpoint manifest is unreadable');
        failManifestOpenCode = null;

        // Verify page 1 is still intact in witnessA's manifest and restorable.
        const restoredAfterBlockedMerge = await handleA.restoreCompletedPages(restoreScratch, [1, 2], planSignature);
        expect([...restoredAfterBlockedMerge]).toEqual([1]);
        await handleA.close();

        // 1b. Transient read locks on page JSON or page raster propagate out of restoreCompletedPages without deleting committed artifacts.
        let failArtifactSuffix: string | null = 'clean-1-page.json';
        const artifactOpenHook: typeof open = async (targetPath, flags, mode) => {
            if (failArtifactSuffix !== null && String(targetPath).includes(failArtifactSuffix)) {
                throw Object.assign(new Error('Simulated artifact lock'), { code: 'EBUSY' });
            }
            return open(targetPath, flags, mode);
        };
        const handleLockedRestore = await openScanCleanupConversionCheckpoint({
            checkpointDir,
            sourcePdfPath,
            witness: witnessA,
            documentPageCount: 2,
            mode: 'streaming',
            log: () => undefined,
            fileSystem: { open: artifactOpenHook },
        });
        await expect(handleLockedRestore.restoreCompletedPages(restoreScratch, [1, 2], planSignature)).rejects.toThrow(
            'Scan cleanup checkpoint artifact is unreadable for page 1',
        );
        failArtifactSuffix = '.png';
        await expect(handleLockedRestore.restoreCompletedPages(restoreScratch, [1, 2], planSignature)).rejects.toThrow(
            'Scan cleanup checkpoint artifact is unreadable for page 1',
        );
        failArtifactSuffix = null;
        const restoredAfterLockClears = await handleLockedRestore.restoreCompletedPages(restoreScratch, [1, 2], planSignature);
        expect([...restoredAfterLockClears]).toEqual([1]);
        await handleLockedRestore.close();

        // 2. Opening another witness while witnessA's manifest open fails with EACCES must NOT delete witnessA.
        failManifestOpenCode = 'EACCES';
        const handleB = await openScanCleanupConversionCheckpoint({
            checkpointDir,
            sourcePdfPath,
            witness: witnessB,
            documentPageCount: 2,
            mode: 'streaming',
            log: () => undefined,
            fileSystem: { open: manifestOpenHook },
        });
        expect(existsSync(join(handleA.entryDir, 'checkpoint.json'))).toBe(true);
        await handleB.complete();

        // 3. Opening witnessA itself while its own manifest open fails with EIO must throw instead of overwriting it.
        failManifestOpenCode = 'EIO';
        await expect(
            openScanCleanupConversionCheckpoint({
                checkpointDir,
                sourcePdfPath,
                witness: witnessA,
                documentPageCount: 2,
                mode: 'streaming',
                log: () => undefined,
                fileSystem: { open: manifestOpenHook },
            }),
        ).rejects.toThrow('Scan cleanup checkpoint manifest is unreadable');
        expect(existsSync(join(handleA.entryDir, 'checkpoint.json'))).toBe(true);

        // Once the transient lock clears, witnessA resumes cleanly with page 1 intact.
        failManifestOpenCode = null;
        const resumedA = await openScanCleanupConversionCheckpoint({
            checkpointDir,
            sourcePdfPath,
            witness: witnessA,
            documentPageCount: 2,
            mode: 'streaming',
            log: () => undefined,
        });
        expect(resumedA.resumed).toBe(true);
        expect([...(await resumedA.listRestorableCompletedPages([1, 2], planSignature))]).toEqual([1]);
        await resumedA.complete();
    });

    it('copies and verifies checkpoint artifacts in a single pass, writes compact JSON, and reads legacy pretty-printed checkpoints', async () => {
        const root = await mkdtemp(join(tmpdir(), 'evb-scan-checkpoint-single-pass-'));
        roots.push(root);
        const checkpointDir = join(root, 'checkpoints');
        const scratchCommit = join(root, 'scratch-commit');
        const scratchRestore1 = join(root, 'scratch-restore-1');
        const scratchRestore2 = join(root, 'scratch-restore-2');
        await Promise.all([
            mkdir(checkpointDir, { recursive: true }),
            mkdir(scratchCommit, { recursive: true }),
            mkdir(scratchRestore1, { recursive: true }),
            mkdir(scratchRestore2, { recursive: true }),
        ]);
        const sourcePdfPath = join(root, 'source.pdf');
        await writeFile(sourcePdfPath, '%PDF-1.7-single-pass');
        const sourceSha256 = createHash('sha256').update('%PDF-1.7-single-pass').digest('hex');
        const witness = computeScanCleanupCheckpointWitness({
            sourceSha256,
            request: { sourcePdfPath, outputPdfPath: join(root, 'out.pdf'), options: baseOptions },
            resolvedOptions: baseOptions,
            pageScope: [1, 2],
            documentPageCount: 2,
            documentCanvas: null,
            losslessRun: false,
        });
        const planSignature = computeScanCleanupRenderPlanSignature({
            documentCanvas: null,
            rasterFormat: 'ppm',
            pages: [],
        });

        const pngBytesPage1 = Buffer.from('A'.repeat(300 * 1024));
        const pngBytesPage2 = Buffer.from('B'.repeat(300 * 1024));
        const writePageFiles = async (pageNumber: number, payload: Buffer) => {
            const pMeta = join(scratchCommit, `clean-${pageNumber}-page.json`);
            const oMeta = join(scratchCommit, `clean-${pageNumber}-0.json`);
            const oPng = join(scratchCommit, `clean-${pageNumber}-0.png`);
            await Promise.all([
                writeFile(pMeta, JSON.stringify(pageMetadata())),
                writeFile(oMeta, JSON.stringify(outputMetadata())),
                writeFile(oPng, payload),
            ]);
            return [
                { scratchPath: pMeta, fileName: `clean-${pageNumber}-page.json` },
                { scratchPath: oMeta, fileName: `clean-${pageNumber}-0.json` },
                { scratchPath: oPng, fileName: `clean-${pageNumber}-0.png` },
            ];
        };

        const openCounts = new Map<string, number>();
        const countingOpen: typeof open = async (targetPath, flags, mode) => {
            const key = String(targetPath);
            openCounts.set(key, (openCounts.get(key) ?? 0) + 1);
            return open(targetPath, flags, mode);
        };

        const cpWrite = await openScanCleanupConversionCheckpoint({
            checkpointDir,
            sourcePdfPath,
            witness,
            documentPageCount: 2,
            mode: 'streaming',
            log: () => undefined,
            fileSystem: { open: countingOpen },
        });
        const page1Artifacts = await writePageFiles(1, pngBytesPage1);
        const page2Artifacts = await writePageFiles(2, pngBytesPage2);
        openCounts.clear();
        await cpWrite.commitCompletedPages(
            [
                { pageNumber: 1, artifacts: page1Artifacts },
                { pageNumber: 2, artifacts: page2Artifacts },
            ],
            planSignature,
        );
        // Single-pass commit: each source artifact is opened exactly ONCE (no second open to hash).
        expect(openCounts.get(join(scratchCommit, 'clean-1-0.png'))).toBe(1);
        expect(openCounts.get(join(scratchCommit, 'clean-2-0.png'))).toBe(1);

        // Compact checkpoint JSON on disk (no pretty-printed indentation newlines).
        const manifestPath = join(cpWrite.entryDir, 'checkpoint.json');
        const rawCompactManifest = await readFile(manifestPath, 'utf8');
        expect(rawCompactManifest.includes('\n')).toBe(false);
        const parsedManifest = JSON.parse(rawCompactManifest) as Record<string, unknown>;
        await cpWrite.close();

        // Single-pass restore: each stored JSON and binary artifact is opened ONCE (no double-hashing).
        const cpRestore1 = await openScanCleanupConversionCheckpoint({
            checkpointDir,
            sourcePdfPath,
            witness,
            documentPageCount: 2,
            mode: 'streaming',
            log: () => undefined,
            fileSystem: { open: countingOpen },
        });
        openCounts.clear();
        const restored1 = await cpRestore1.restoreCompletedPages(scratchRestore1, [1, 2], planSignature);
        expect([...restored1]).toEqual([1, 2]);
        expect(await readFile(join(scratchRestore1, 'clean-1-0.png'))).toEqual(pngBytesPage1);
        expect(await readFile(join(scratchRestore1, 'clean-2-0.png'))).toEqual(pngBytesPage2);
        const storedPage1Png = await resolveStoredPageArtifactPath(cpRestore1.entryDir, 1, 'clean-1-0.png');
        const storedPage1Meta = await resolveStoredPageArtifactPath(cpRestore1.entryDir, 1, 'clean-1-page.json');
        expect(openCounts.get(storedPage1Png)).toBe(1);
        expect(openCounts.get(storedPage1Meta)).toBe(1);
        await cpRestore1.close();

        // Backward compatibility with legacy pretty-printed checkpoint.json + same-size tamper discard on restore.
        await writeFile(manifestPath, `${JSON.stringify(parsedManifest, null, 2)}\n`, 'utf8');
        const storedPage2Png = await resolveStoredPageArtifactPath(cpWrite.entryDir, 2, 'clean-2-0.png');
        const tampered = Buffer.from(pngBytesPage2);
        tampered[128] = (tampered[128]! ^ 0xff) & 0xff;
        await writeFile(storedPage2Png, tampered);

        const cpRestore2 = await openScanCleanupConversionCheckpoint({
            checkpointDir,
            sourcePdfPath,
            witness,
            documentPageCount: 2,
            mode: 'streaming',
            log: () => undefined,
        });
        expect(cpRestore2.resumed).toBe(true);
        const restored2 = await cpRestore2.restoreCompletedPages(scratchRestore2, [1, 2], planSignature);
        expect([...restored2]).toEqual([1]);
        expect(existsSync(join(scratchRestore2, 'clean-1-0.png'))).toBe(true);
        // Corrupted page 2 must have ALL its staged scratch artifacts atomically discarded (including JSON).
        expect(existsSync(join(scratchRestore2, 'clean-2-page.json'))).toBe(false);
        expect(existsSync(join(scratchRestore2, 'clean-2-0.json'))).toBe(false);
        expect(existsSync(join(scratchRestore2, 'clean-2-0.png'))).toBe(false);
        await cpRestore2.complete();
    });

    it('uses zero-copy same-volume final PDF handoff only when opted in, preserves permission inheritance by default/setgid, falls back on EPERM and EXDEV, and preserves stagedPdfPath on failure', async () => {
        const root = await mkdtemp(join(tmpdir(), 'evb-scan-handoff-'));
        roots.push(root);
        const payload = Buffer.from('%PDF-1.7-validated-handoff-bytes');

        // 0. Default (user-selected/CLI) path uses destination-local copyFile + rename to preserve GID/ACL inheritance.
        const staged0 = join(root, 'staged-0.pdf');
        const temp0 = join(root, '.handoff-0.tmp');
        const out0 = join(root, 'out-0.pdf');
        await writeFile(staged0, payload);
        const linkSpy0 = vi.fn(async () => {
            throw new Error('link must not run without explicit allowSameVolumeHandoff opt-in');
        });
        const mode0 = await publishValidatedScanCleanupPdf(staged0, temp0, out0, new AbortController().signal, {
            fileSystem: {
                link: linkSpy0 as unknown as typeof import('node:fs/promises').link,
            },
        });
        expect(mode0).toBe('cross-volume-copy');
        expect(linkSpy0).not.toHaveBeenCalled();
        expect(await readFile(out0)).toEqual(payload);
        expect(existsSync(temp0)).toBe(false);

        // 0b. Even with allowSameVolumeHandoff=true, a POSIX setgid destination directory falls back to copy+rename.
        if (process.platform !== 'win32') {
            const stagedSetgid = join(root, 'staged-setgid.pdf');
            const tempSetgid = join(root, '.handoff-setgid.tmp');
            const outSetgid = join(root, 'out-setgid.pdf');
            await writeFile(stagedSetgid, payload);
            const linkSpySetgid = vi.fn(async () => {
                throw new Error('link must not run for setgid destination directories');
            });
            const modeSetgid = await publishValidatedScanCleanupPdf(stagedSetgid, tempSetgid, outSetgid, new AbortController().signal, {
                allowSameVolumeHandoff: true,
                fileSystem: {
                    link: linkSpySetgid as unknown as typeof import('node:fs/promises').link,
                    stat: vi.fn(async () => ({ mode: 0o042775 })) as unknown as typeof import('node:fs/promises').stat,
                },
            });
            expect(modeSetgid).toBe('cross-volume-copy');
            expect(linkSpySetgid).not.toHaveBeenCalled();
            expect(await readFile(outSetgid)).toEqual(payload);
        }

        // 1. Same-volume fast path uses hard-link staging + atomic rename with zero copyFile calls.
        const staged1 = join(root, 'staged-1.pdf');
        const temp1 = join(root, '.handoff-1.tmp');
        const out1 = join(root, 'out-1.pdf');
        await writeFile(staged1, payload);
        const copySpy1 = vi.fn(async () => {
            throw new Error('copyFile must not run on same-volume link handoff');
        });
        const mode1 = await publishValidatedScanCleanupPdf(staged1, temp1, out1, new AbortController().signal, {
            allowSameVolumeHandoff: true,
            fileSystem: {
                copyFile: copySpy1 as unknown as typeof import('node:fs/promises').copyFile,
            },
        });
        expect(mode1).toBe('same-volume-link');
        expect(copySpy1).not.toHaveBeenCalled();
        expect(await readFile(out1)).toEqual(payload);
        expect(existsSync(staged1)).toBe(true);
        expect(existsSync(temp1)).toBe(false);

        // 2. When hard links are unsupported (EPERM), falls back to direct same-volume atomic rename without copying.
        const staged2 = join(root, 'staged-2.pdf');
        const temp2 = join(root, '.handoff-2.tmp');
        const out2 = join(root, 'out-2.pdf');
        await writeFile(staged2, payload);
        const copySpy2 = vi.fn(async () => {
            throw new Error('copyFile must not run on same-volume rename handoff');
        });
        const mode2 = await publishValidatedScanCleanupPdf(staged2, temp2, out2, new AbortController().signal, {
            allowSameVolumeHandoff: true,
            fileSystem: {
                link: vi.fn(async () => {
                    throw Object.assign(new Error('operation not permitted'), { code: 'EPERM' });
                }),
                copyFile: copySpy2 as unknown as typeof import('node:fs/promises').copyFile,
            },
        });
        expect(mode2).toBe('same-volume-rename');
        expect(copySpy2).not.toHaveBeenCalled();
        expect(await readFile(out2)).toEqual(payload);

        // 3. Cross-volume EXDEV falls back to atomic copyFile + rename and cleans up publishTempPath.
        const staged3 = join(root, 'staged-3.pdf');
        const temp3 = join(root, '.handoff-3.tmp');
        const out3 = join(root, 'out-3.pdf');
        await writeFile(staged3, payload);
        const mode3 = await publishValidatedScanCleanupPdf(staged3, temp3, out3, new AbortController().signal, {
            allowSameVolumeHandoff: true,
            fileSystem: {
                link: vi.fn(async () => {
                    throw Object.assign(new Error('cross-device link'), { code: 'EXDEV' });
                }),
            },
        });
        expect(mode3).toBe('cross-volume-copy');
        expect(await readFile(out3)).toEqual(payload);
        expect(existsSync(temp3)).toBe(false);
        expect(existsSync(staged3)).toBe(true);

        // 4. Failed destination replacement preserves stagedPdfPath intact and cleans up publishTempPath.
        const staged4 = join(root, 'staged-4.pdf');
        const temp4 = join(root, '.handoff-4.tmp');
        const out4 = join(root, 'out-4.pdf');
        await writeFile(staged4, payload);
        await writeFile(out4, 'existing-locked-destination');
        await expect(
            publishValidatedScanCleanupPdf(staged4, temp4, out4, new AbortController().signal, {
                allowSameVolumeHandoff: true,
                fileSystem: {
                    rename: vi.fn(async () => {
                        throw Object.assign(new Error('resource busy'), { code: 'EBUSY' });
                    }),
                },
            }),
        ).rejects.toThrow('resource busy');
        expect(await readFile(staged4)).toEqual(payload);
        expect(await readFile(out4, 'utf8')).toBe('existing-locked-destination');
        expect(existsSync(temp4)).toBe(false);
    });

    it('bounds default streaming chunks to 4-8 pages and eagerly dispatches ready prefixes while coalescing available pages up to maxChunkPages', async () => {
        const defaultConc4 = resolveStreamingRasterHandoffBudget({
            availableScratchBytes: 4 * 1024 * 1024 * 1024,
            rasterConcurrency: 4,
            totalPages: 24,
        });
        expect(defaultConc4.maxChunkPages).toBe(8);
        expect(defaultConc4.minChunkPages).toBe(4);
        expect(defaultConc4.maxInFlightPages).toBe(16);

        const defaultConc2 = resolveStreamingRasterHandoffBudget({
            availableScratchBytes: 4 * 1024 * 1024 * 1024,
            rasterConcurrency: 2,
            totalPages: 24,
        });
        expect(defaultConc2.maxChunkPages).toBe(4);
        expect(defaultConc2.minChunkPages).toBe(2);

        const consumerScaled = resolveStreamingRasterHandoffBudget({
            availableScratchBytes: 4 * 1024 * 1024 * 1024,
            rasterConcurrency: 2,
            consumerConcurrency: 5,
            totalPages: 64,
        });
        expect(consumerScaled.maxChunkPages).toBe(15);
        expect(consumerScaled.minChunkPages).toBe(2);
        expect(consumerScaled.maxInFlightPages).toBe(30);

        const serialized = resolveStreamingRasterHandoffBudget({
            availableScratchBytes: 4 * 1024 * 1024 * 1024,
            rasterConcurrency: 4,
            totalPages: 24,
            serializeStages: true,
        });
        expect(serialized.minChunkPages).toBeUndefined();

        const explicitOverride = resolveStreamingRasterHandoffBudget({
            availableScratchBytes: 4 * 1024 * 1024 * 1024,
            rasterConcurrency: 4,
            totalPages: 24,
            overrides: { maxChunkPages: 6 },
        });
        expect(explicitOverride.maxChunkPages).toBe(6);
        expect(explicitOverride.minChunkPages).toBeUndefined();

        // Eager dispatch: when pages 1..2 are ready and page 3 stalls, consumer
        // immediately dispatches [1, 2] at minChunkPages=2 instead of stalling for maxChunkPages=6.
        // While [1, 2] runs, pages 3..8 finish so the next chunk coalesces to full maxChunkPages=6.
        const releasePage3 = Promise.withResolvers<void>();
        const releaseChunk0 = Promise.withResolvers<void>();
        const chunk0Started = Promise.withResolvers<void>();
        const page8Produced = Promise.withResolvers<void>();
        const consumedChunks: number[][] = [];
        let producedCount = 0;

        const runPromise = runBoundedRasterProducerConsumer<number, number>({
            items: [1, 2, 3, 4, 5, 6, 7, 8],
            budget: {
                producerConcurrency: 3,
                minChunkPages: 2,
                maxChunkPages: 6,
                maxInFlightPages: 8,
                maxInFlightBytes: 1024 * 1024,
            },
            signal: new AbortController().signal,
            estimateItemBytes: () => 1024,
            produce: async (item) => {
                if (item === 3) {
                    await releasePage3.promise;
                }
                producedCount += 1;
                if (producedCount === 8) {
                    page8Produced.resolve();
                }
                return { staged: item, actualBytes: 1024 };
            },
            consumeChunk: async (chunk, chunkIndex) => {
                consumedChunks.push([...chunk]);
                if (chunkIndex === 0) {
                    chunk0Started.resolve();
                    await releaseChunk0.promise;
                }
            },
            cleanupStaged: async () => undefined,
        });

        await chunk0Started.promise;
        expect(consumedChunks).toEqual([[1, 2]]);
        releasePage3.resolve();
        await page8Produced.promise;
        releaseChunk0.resolve();
        await runPromise;

        expect(consumedChunks).toEqual([
            [1, 2],
            [3, 4, 5, 6, 7, 8],
        ]);
    });

    it('claims matching retained 150-DPI analysis rasters via hard-link during conversion, skips the second render, preserves retained files, and releases claims on success and failure', async () => {
        const fixture = await createStreamingFixture({ pageCount: 1, rasterWidth: 300, rasterHeight: 300 });
        const { deps: retentionDeps } = await createScanCleanupDetectionTestContext(roots);
        const producerIdentity: IScanCleanupRasterProducerIdentity = {
            recipeVersion: 3,
            policyVersion: 2,
            rasterProtocolVersion: 1,
            rasterHostBundleDigest: 'b'.repeat(64),
            pageOpsWasmSha256: 'c'.repeat(64),
            tileWasmSha256: 'e'.repeat(64),
            paintPolicy: {
                intent: 'display',
                annotations: 'disable',
                layerPolicy: 'pdf-default',
                channels: 3,
                whiteRgb: [255, 255, 255],
            },
        };
        const recipeDigest = computeScanCleanupRasterRecipeDigest(producerIdentity);
        retentionDeps.getRasterRecipeDigest = async () => recipeDigest;
        const retention = scanCleanupRasterRetention(retentionDeps);
        try {
            const sourceWitness = (await readFileIdentity(fixture.sourcePdfPath))!;
            const doc = await retention.openDocument(
                {
                    sourcePdfPath: fixture.sourcePdfPath,
                    documentRevision: 'rev-conv-1',
                },
                'detect-owner',
            );
            const analysisPpm = makePpm(150, 150);
            const primaryPpm = makePpm(300, 300);
            const retainScratch = await retention.rasterScratchPath(doc, 1, 150);
            await writeFile(retainScratch, analysisPpm);
            const retained = await retainScanCleanupRasterWithReceipt(
                retention,
                {
                    document: doc,
                    dpi: 150,
                    height: 150,
                    pageNumber: 1,
                    scratchPath: retainScratch,
                    sizeBytes: analysisPpm.byteLength,
                    width: 150,
                },
                {
                    sourcePdfPath: fixture.sourcePdfPath,
                    sourceRevision: 'rev-conv-1',
                    sourceWitness,
                    rasterRecipeDigest: recipeDigest,
                    backend: 'exact-scan',
                    pageNumber: 1,
                    grid: 'cropbox',
                    box: { xPoints: 0, yPoints: 0, widthPoints: 72, heightPoints: 72 },
                    rotation: 0,
                    userUnit: 1,
                    physicalDpi: 150,
                    width: 150,
                    height: 150,
                    annotations: 'exclude',
                    maxPixels: 10_000_000,
                    maxDimensionPx: 10_000,
                },
                'detect-owner',
            );
            await retention.release(doc, 'detect-owner');
            expect(doc.pinned).toBe(0);

            const renderedDpis: number[] = [];
            const renderScanPage = vi.fn(async (req: Parameters<NonNullable<IRunScanCleanupPipelineDependencies['renderScanPage']>>[0]) => {
                renderedDpis.push(req.physicalDpi);
                const payload = req.physicalDpi === 150 ? analysisPpm : primaryPpm;
                const dim = req.physicalDpi === 150 ? 150 : 300;
                await writeFile(req.outputPath, payload);
                return {
                    width: dim,
                    height: dim,
                    backend: 'exact-scan' as const,
                    grid: 'cropbox' as const,
                    box: { xPoints: 0, yPoints: 0, widthPoints: 72, heightPoints: 72 },
                    rotation: 0 as const,
                    userUnit: 1,
                    physicalDpi: req.physicalDpi,
                };
            });
            let observedPinnedDuringSidecar = -1;
            let expectedBackend: 'exact-scan' | 'host' = 'exact-scan';
            fixture.dependencies.renderScanPage = renderScanPage;
            fixture.dependencies.resolveRasterProducerIdentity = async () => producerIdentity;
            fixture.dependencies.resolveExpectedRasterBackend = async () => expectedBackend;
            fixture.dependencies.runSidecar = vi.fn(async (_binary, manifestPath, _signal, _log, onProgress) => {
                observedPinnedDuringSidecar = doc.pinned;
                const manifest = JSON.parse(await readFile(manifestPath, 'utf8')) as { pages: ITestManifestPage[] };
                expect(await readFile(manifest.pages[0]!.analysisInputPath!)).toEqual(analysisPpm);
                await fixture.writeDefaultSidecarOutputs(manifest, onProgress);
            });
            const hostPaths: IScanCleanupWorkerPaths = {
                ...fixture.workerPaths,
                rasterBackend: 'host',
                pdftoppmBinary: SCAN_CLEANUP_HOST_RASTER_SENTINEL,
            };

            // 1. Matching receipt hits via hard-link, skips 150-DPI render, preserves retained file, releases claim on success.
            const unregisterSuccess = registerScanCleanupRetainedAnalysisRasterClaimer(fixture.scratchDir!, (claimInput) =>
                claimRetainedAnalysisRasterFromRetention(retention, claimInput),
            );
            try {
                const summary = await runScanCleanupConversion(
                    {
                        sourcePdfPath: fixture.sourcePdfPath,
                        sourceRevision: 'rev-conv-1',
                        sourceWitness,
                        outputPdfPath: fixture.outputPdfPath,
                        options: baseOptions,
                    },
                    hostPaths,
                    new AbortController().signal,
                    () => undefined,
                    basePolicy,
                    () => undefined,
                    fixture.dependencies,
                );
                expect(summary.outputPages).toBe(1);
            } finally {
                unregisterSuccess();
            }
            expect(renderedDpis).toEqual([300]);
            expect(observedPinnedDuringSidecar).toBe(1);
            expect(doc.pinned).toBe(0);
            expect(existsSync(retained.path)).toBe(true);
            expect(await readFile(retained.path)).toEqual(analysisPpm);

            // 2. Claim is also released when sidecar fails after hard-link claim.
            renderedDpis.length = 0;
            fixture.dependencies.runSidecar = vi.fn(async () => {
                expect(doc.pinned).toBe(1);
                throw new Error('simulated sidecar failure');
            });
            const unregisterFail = registerScanCleanupRetainedAnalysisRasterClaimer(fixture.scratchDir!, (claimInput) =>
                claimRetainedAnalysisRasterFromRetention(retention, claimInput),
            );
            try {
                await expect(
                    runScanCleanupConversion(
                        {
                            sourcePdfPath: fixture.sourcePdfPath,
                            sourceRevision: 'rev-conv-1',
                            sourceWitness,
                            outputPdfPath: fixture.outputPdfPath,
                            options: baseOptions,
                        },
                        hostPaths,
                        new AbortController().signal,
                        () => undefined,
                        basePolicy,
                        () => undefined,
                        fixture.dependencies,
                    ),
                ).rejects.toThrow('simulated sidecar failure');
            } finally {
                unregisterFail();
            }
            expect(renderedDpis).toEqual([300]);
            expect(doc.pinned).toBe(0);
            expect(existsSync(retained.path)).toBe(true);

            // 3. Mismatched expected backend misses cache and renders 150-DPI normally.
            renderedDpis.length = 0;
            expectedBackend = 'host';
            fixture.dependencies.runSidecar = vi.fn(async (_binary, manifestPath, _signal, _log, onProgress) => {
                const manifest = JSON.parse(await readFile(manifestPath, 'utf8')) as { pages: ITestManifestPage[] };
                await fixture.writeDefaultSidecarOutputs(manifest, onProgress);
            });
            await runScanCleanupConversion(
                {
                    sourcePdfPath: fixture.sourcePdfPath,
                    sourceRevision: 'rev-conv-1',
                    sourceWitness,
                    outputPdfPath: fixture.outputPdfPath,
                    options: baseOptions,
                },
                hostPaths,
                new AbortController().signal,
                () => undefined,
                basePolicy,
                () => undefined,
                {
                    ...fixture.dependencies,
                    claimRetainedAnalysisRaster: (claimInput) => claimRetainedAnalysisRasterFromRetention(retention, claimInput),
                },
            );
            expect(renderedDpis).toEqual([300, 150]);
            expect(doc.pinned).toBe(0);
        } finally {
            await retention.dispose();
        }
    });

    it('binds Rust page-ops + tile WASM digests and the isolated renderer bundle into durable scan-cleanup identity and invalidates on tile-only or bundle changes', async () => {
        const dir = await mkdtemp(join(tmpdir(), 'evb-scan-cleanup-raster-id-'));
        roots.push(dir);
        const bundleDir = join(dir, 'pdf-raster');
        const wasmDir = join(dir, 'wasm');
        await mkdir(bundleDir, { recursive: true });
        await mkdir(wasmDir, { recursive: true });
        await writeFile(join(bundleDir, 'entry.js'), 'entry-v1');
        await writeFile(join(bundleDir, 'rangePdf.worker.js'), 'range-worker-v1');
        await writeFile(join(bundleDir, 'sink.worker.js'), 'sink-worker-v1');
        await writeFile(join(bundleDir, 'preload.cjs'), 'preload-v1');
        const pageOpsPath = join(wasmDir, 'evb-pdf-page-ops.wasm');
        const tilePathA = join(wasmDir, 'evb-pdf-tile.wasm');
        const tilePathB = join(wasmDir, 'evb-pdf-tile-v2.wasm');
        await writeFile(pageOpsPath, Buffer.from('page-ops-wasm-v1'));
        await writeFile(tilePathA, Buffer.from('tile-wasm-v1'));
        await writeFile(tilePathB, Buffer.from('tile-wasm-v2'));

        const base = await resolveScanCleanupHostRasterProducerIdentity({
            pageOpsWasmPath: pageOpsPath,
            rasterAssetsDir: bundleDir,
        });
        expect(base.recipeVersion).toBe(3);
        expect(base.pageOpsWasmSha256).toBe(createHash('sha256').update('page-ops-wasm-v1').digest('hex'));
        expect(base.tileWasmSha256).toBe(createHash('sha256').update('tile-wasm-v1').digest('hex'));
        expect(base.rasterHostBundleDigest).toMatch(/^[a-f0-9]{64}$/u);

        // Tile-only change invalidates recipe digest and checkpoint tool identity.
        const tileChanged = await resolveScanCleanupHostRasterProducerIdentity({
            pageOpsWasmPath: pageOpsPath,
            tileWasmPath: tilePathB,
            rasterAssetsDir: bundleDir,
        });
        expect(tileChanged.pageOpsWasmSha256).toBe(base.pageOpsWasmSha256);
        expect(tileChanged.rasterHostBundleDigest).toBe(base.rasterHostBundleDigest);
        expect(tileChanged.tileWasmSha256).toBe(createHash('sha256').update('tile-wasm-v2').digest('hex'));
        expect(computeScanCleanupRasterRecipeDigest(tileChanged)).not.toBe(computeScanCleanupRasterRecipeDigest(base));

        const fixture = await createStreamingFixture({ pageCount: 1, rasterWidth: 100, rasterHeight: 100 });
        const hostPaths: IScanCleanupWorkerPaths = {
            ...fixture.workerPaths,
            rasterBackend: 'host',
            pdftoppmBinary: SCAN_CLEANUP_HOST_RASTER_SENTINEL,
        };
        const hashNativeBinary = async () => '1'.repeat(64);
        const toolIdBase = await resolveScanCleanupCheckpointNativeToolIdentity(hostPaths, hashNativeBinary, base);
        const toolIdTileChanged = await resolveScanCleanupCheckpointNativeToolIdentity(hostPaths, hashNativeBinary, tileChanged);
        expect(toolIdBase?.tileWasm).toBe(`wasm-sha256:${base.tileWasmSha256}`);
        expect(toolIdTileChanged?.tileWasm).toBe(`wasm-sha256:${tileChanged.tileWasmSha256}`);
        expect(toolIdTileChanged?.rasterRecipe).not.toBe(toolIdBase?.rasterRecipe);

        // Changing rangePdf.worker.js or adding optional index.html invalidates bundle digest.
        await writeFile(join(bundleDir, 'rangePdf.worker.js'), 'range-worker-v2');
        const workerChanged = await resolveScanCleanupHostRasterProducerIdentity({
            pageOpsWasmPath: pageOpsPath,
            rasterAssetsDir: bundleDir,
        });
        expect(workerChanged.rasterHostBundleDigest).not.toBe(base.rasterHostBundleDigest);

        await writeFile(join(bundleDir, 'index.html'), '<!doctype html><script type="module" src="/entry.js"></script>');
        const withIndexHtml = await resolveScanCleanupHostRasterProducerIdentity({
            pageOpsWasmPath: pageOpsPath,
            rasterAssetsDir: bundleDir,
        });
        expect(withIndexHtml.rasterHostBundleDigest).not.toBe(workerChanged.rasterHostBundleDigest);
    });
});
