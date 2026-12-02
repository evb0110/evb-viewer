import {mkdtemp, readFile, rm, stat, writeFile} from 'node:fs/promises';
import {tmpdir} from 'node:os';
import {join} from 'node:path';
import {afterEach, describe, expect, it, vi} from 'vitest';
import {markUnprovenNativeTermination} from '@electron/utils/nativeTerminationProof';
import {requirePageNumber} from '@contracts/pageNumbers';
import type {IScanCleanupOptions, TScanCleanupProgress} from '@contracts/scan-cleanup/electronApiScanCleanup';
import {resolveScanCleanupActivity} from '@app/modules/scan-cleanup/runtime/resolveScanCleanupActivity';
import {createScanCleanupProgressReporter, type TEmitScanCleanupProgress} from '@evb/scan-cleanup/core/createScanCleanupProgressReporter';
import type {IScanCleanupRuntimePolicy} from '@contracts/resourcePolicies';
import type {IPdfPageSize, IPdfPageSizeStore} from '@evb/scan-cleanup/core/pdfPageSizes';
import {runLosslessScanCleanup} from '@evb/scan-cleanup/core/runLosslessScanCleanup';
import {prepareScanCleanupPopplerRotationPdf} from '@evb/scan-cleanup/core/policy/scanCleanupPopplerRenderPlan';
import {runScanCleanupConversion} from '@evb/scan-cleanup/core/runScanCleanupConversion';
import {loadScanCleanupPipelineWithBatchPages} from '@tests/helpers/loadScanCleanupPipelineWithBatchPages';
import type {
    IRunScanCleanupPipelineDependencies,
    IScanCleanupPageRasterSource,
    IScanCleanupWorkerPaths,
    TScanCleanupLog,
} from '@evb/scan-cleanup/core/types';
import {isScanCleanupCompactLayeredRaster} from '@evb/scan-cleanup/core/types';
import {resolveScanCleanupPageScopeLazy} from '@evb/scan-cleanup/core/pageScope';

const roots: string[] = [];

const options: IScanCleanupOptions = {
    preserveOriginalQuality: true,
    layoutMode: 'auto',
    outputMode: 'auto',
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
    despeckle: false,
    skipBlankPages: false,
    pageOverrides: {},
};

const policy: IScanCleanupRuntimePolicy = {
    rasterConcurrency: 2,
    logicalCpus: 4,
    totalRamBytes: 8 * 1024 ** 3,
};

function pageGeometry(pageNumber: number): IPdfPageSize {
    return {
        pageNumber,
        xPoints: 0,
        yPoints: 0,
        widthPoints: 612,
        heightPoints: 792,
        rotation: 0,
    };
}

function paths(root: string): IScanCleanupWorkerPaths {
    return {
        qpdfBinary: '/qpdf',
        pdftoppmBinary: '/pdftoppm',
        pdfimagesBinary: '/pdfimages',
        scanCleanupBinary: '/scan-cleanup',
        pdfImageCombineBinary: '/pdf-image-combine',
        pdfPageOpsBinary: '/pdf-page-ops',
        provenanceStampSupport: false,
        tempDir: root,
    };
}

interface IPdfRect {
    x: number;
    y: number;
    width: number;
    height: number;
}

function analysisMetadata(placement?: {cropRect: IPdfRect; sourceClipRect?: IPdfRect}) {
    return {
        layoutClassification: 'single-uncut-page',
        cutterXPx: null,
        rotationDegrees: 0,
        canvasScope: 'document',
        excluded: false,
        blankOutputsSkipped: 0,
        outputCount: 1,
        outputs: [
            {
                half: 'full',
                sourceRegion: {
                    xPx: 0,
                    yPx: 0,
                    widthPx: 100,
                    heightPx: 100,
                },
                cropRect: {
                    xPx: 0,
                    yPx: 0,
                    widthPx: 100,
                    heightPx: 100,
                },
                contentBox: {
                    xPx: 0,
                    yPx: 0,
                    widthPx: 100,
                    heightPx: 100,
                },
                inputWidthPx: 100,
                inputHeightPx: 100,
                pdfPlacement: {
                    cropRect: {
                        x: 0,
                        y: 0,
                        width: 612,
                        height: 792,
                    },
                    ...placement,
                    contentScaled: false,
                },
            },
        ],
    };
}

afterEach(async () => {
    await Promise.all(
        roots.splice(0).map((root) =>
            rm(root, {
                recursive: true,
                force: true,
            }),
        ),
    );
});

describe('runLosslessScanCleanup', () => {
    // Nine pages over an eight-page batch cross the same boundary as a 1,025-page book.
    it.each<{
        documentPageCount: number;
        batchPages?: number;
    }>([
        {documentPageCount: 1},
        {
            documentPageCount: 9,
            batchPages: 8,
        },
    ])('retains accessibility loss from split-pages for a $documentPageCount-page conversion', async ({documentPageCount, batchPages}) => {
        const convert =
            batchPages === undefined
                ? runScanCleanupConversion
                : (await loadScanCleanupPipelineWithBatchPages(batchPages)).runScanCleanupConversion;
        const root = await mkdtemp(join(tmpdir(), 'scan-cleanup-accessibility-test-'));
        roots.push(root);
        const sourcePdfPath = join(root, 'source.pdf');
        const outputPdfPath = join(root, 'output.pdf');
        await writeFile(sourcePdfPath, '%PDF-lossless-source');
        const pageSizeStore: IPdfPageSizeStore = {
            pageCount: documentPageCount,
            getPage: async (pageNumber) => pageGeometry(pageNumber),
            readRange: async (first, end) => Array.from({length: end - first}, (_, index) => pageGeometry(first + index)),
            forEachChunk: async (onChunk) =>
                onChunk({
                    pageCount: documentPageCount,
                    chunkIndex: 0,
                    firstPageNumber: 1,
                    offset: 0,
                    byteLength: 0,
                    pages: Array.from({length: documentPageCount}, (_, index) => pageGeometry(index + 1)),
                }),
            close: async () => undefined,
        };
        const renderRaster: IRunScanCleanupPipelineDependencies['renderPage'] = async (_paths, _log, _pageNumber, _source, outputPath) => {
            await writeFile(outputPath, 'P6\n1 1\n255\n\0\0\0');
        };
        const dependencies: IRunScanCleanupPipelineDependencies = {
            getPageCount: async () => documentPageCount,
            getPageSizeStore: async () => pageSizeStore,
            detectSourceDpi: async () => ({
                detected: true,
                documentDpi: 300,
                getPageRaster: () => ({
                    dpi: 300,
                    width: 2_550,
                    height: 3_300,
                }),
            }),
            renderPage: renderRaster,
            renderPagePpm: renderRaster,
            runSidecar: async (_binary, manifestPath) => {
                const manifest = JSON.parse(await readFile(manifestPath, 'utf8')) as {pages: Array<{pageMetadataPath: string}>};
                for (const page of manifest.pages) {
                    await writeFile(page.pageMetadataPath, JSON.stringify(analysisMetadata()));
                }
            },
            runCommand: async (_command, args) => {
                const outputIndex = args.indexOf('--output');
                if (outputIndex >= 0) {
                    await writeFile(args[outputIndex + 1]!, '%PDF-1.7\n%%EOF\n');
                }
                if (args[0] === '--empty') {
                    await writeFile(args.at(-1)!, '%PDF-1.7\n%%EOF\n');
                }
                return {
                    exitCode: 0,
                    stdout: args[0] === 'split-pages' ? JSON.stringify({accessibilityTagsRemoved: true}) : '',
                    stderr: '',
                };
            },
            getAvailableScratchBytes: async () => null,
            hashNativeBinary: async () => 'a'.repeat(64),
        };
        const summary = await convert(
            {
                sourcePdfPath,
                outputPdfPath,
                options: {
                    ...options,
                    outputMode: 'color',
                },
            },
            paths(root),
            new AbortController().signal,
            () => undefined,
            policy,
            () => undefined,
            dependencies,
        );
        expect(summary.accessibilityTagsRemoved).toBe(true);
        expect(await readFile(outputPdfPath, 'utf8')).toContain('%PDF-1.7');
    });

    it('publishes a bounded compact-source budget for a full run above one batch', async () => {
        const root = await mkdtemp(join(tmpdir(), 'scan-cleanup-lossless-budget-test-'));
        roots.push(root);
        const sourcePdfPath = join(root, 'source.pdf');
        const stagedPdfPath = join(root, 'staged.pdf');
        const outputPdfPath = join(root, 'output.pdf');
        const documentPageCount = 1_025;
        await writeFile(sourcePdfPath, '%PDF-lossless-source');

        const pageSizeStore: IPdfPageSizeStore = {
            pageCount: documentPageCount,
            getPage: vi.fn(async (pageNumber) => pageGeometry(pageNumber)),
            readRange: vi.fn(async (firstPageNumber, lastPageNumberExclusive) => {
                const pages: IPdfPageSize[] = [];
                for (let pageNumber = firstPageNumber; pageNumber < lastPageNumberExclusive; pageNumber += 1) {
                    pages.push(pageGeometry(pageNumber));
                }
                return pages;
            }),
            forEachChunk: vi.fn(async () => undefined),
            close: vi.fn(async () => undefined),
        };
        const observedPages = new Set<number>();
        const compactLayeredPages = new Set<number>();
        let compactLayeredPageCountComplete = false;
        const sourceDpi: IScanCleanupPageRasterSource = {
            detected: true,
            documentDpi: 300,
            compactLayeredPageCount: compactLayeredPages.size,
            getPageRaster: vi.fn((pageNumber: number) => ({
                dpi: 300,
                width: 2_550,
                height: 3_300,
                hasBilevelLayer: true,
                backgroundDpi: 120,
                pageNumber,
            })),
            recordPageRaster: (pageNumber, raster) => {
                if (observedPages.has(pageNumber)) {
                    return;
                }
                observedPages.add(pageNumber);
                if (isScanCleanupCompactLayeredRaster(raster)) {
                    compactLayeredPages.add(pageNumber);
                }
                compactLayeredPageCountComplete = observedPages.size === documentPageCount;
                sourceDpi.compactLayeredPageCount = compactLayeredPages.size;
            },
        };
        const runSidecar: IRunScanCleanupPipelineDependencies['runSidecar'] = vi.fn(
            async (_binaryPath, manifestPath, _signal, _log, onProgress) => {
                const manifest = JSON.parse(await readFile(manifestPath, 'utf8')) as {pages: Array<{pageMetadataPath: string}>};
                for (const [index, page] of manifest.pages.entries()) {
                    await writeFile(page.pageMetadataPath, JSON.stringify(analysisMetadata()));
                    onProgress({
                        stage: 'page-complete',
                        completedPages: index + 1,
                        totalPages: manifest.pages.length,
                        pageNumber: index + 1,
                    });
                }
            },
        );
        const renderRaster: IRunScanCleanupPipelineDependencies['renderPage'] = async (_paths, _log, _pageNumber, _source, outputPath) => {
            await writeFile(outputPath, 'P6\n1 1\n255\n\0\0\0');
        };
        const dependencies: IRunScanCleanupPipelineDependencies = {
            getPageCount: vi.fn(async () => documentPageCount),
            getPageSizeStore: vi.fn(async () => pageSizeStore),
            detectSourceDpi: vi.fn(async () => sourceDpi),
            renderPage: renderRaster,
            renderPagePpm: renderRaster,
            runSidecar,
            runCommand: vi.fn(async (_command, args) => {
                const outputPath = args[args.indexOf('--output') + 1]!;
                await writeFile(outputPath, '%PDF-1.7\n%%EOF\n');
                return {
                    exitCode: 0,
                    stdout: JSON.stringify({accessibilityTagsRemoved: true}),
                    stderr: '',
                };
            }),
            getAvailableScratchBytes: vi.fn(async () => null),
            hashNativeBinary: vi.fn(async () => 'a'.repeat(64)),
        };
        const summary = await runLosslessScanCleanup(
            {
                sourcePdfPath,
                outputPdfPath,
                options,
            },
            paths(root),
            sourcePdfPath,
            [],
            resolveScanCleanupPageScopeLazy(undefined, documentPageCount),
            pageSizeStore,
            sourceDpi,
            root,
            stagedPdfPath,
            new AbortController().signal,
            vi.fn<TEmitScanCleanupProgress>(),
            vi.fn<TScanCleanupLog>(),
            policy,
            dependencies,
        );

        expect(summary.accessibilityTagsRemoved).toBe(true);
        const report = JSON.parse(await readFile(join(root, 'scan-cleanup-representation-report.json'), 'utf8')) as {
            compactSourceBudget: {
                compactLayeredPages: number;
                maxOutputBytes: number;
            } | null;
        };
        expect(report.compactSourceBudget).toMatchObject({compactLayeredPages: documentPageCount});
        expect(report.compactSourceBudget?.maxOutputBytes).toBeGreaterThan(0);
        expect(observedPages.size).toBe(documentPageCount);
        expect(compactLayeredPages.size).toBe(documentPageCount);
        expect(compactLayeredPageCountComplete).toBe(true);
        expect(sourceDpi.compactLayeredPageCount).toBe(compactLayeredPages.size);
        expect(sourceDpi.compactLayeredPageCountComplete).toBeUndefined();
    }, 30_000);

    it('hands an unproven split-pages termination to the recovery owner and keeps its inputs', async () => {
        const root = await mkdtemp(join(tmpdir(), 'scan-cleanup-lossless-split-proof-test-'));
        roots.push(root);
        const sourcePdfPath = join(root, 'source.pdf');
        const stagedPdfPath = join(root, 'staged.pdf');
        await writeFile(sourcePdfPath, '%PDF-lossless-source');
        const pageSizeStore: IPdfPageSizeStore = {
            pageCount: 1,
            getPage: vi.fn(async (pageNumber) => pageGeometry(pageNumber)),
            readRange: vi.fn(async () => [pageGeometry(1)]),
            forEachChunk: vi.fn(async () => undefined),
            close: vi.fn(async () => undefined),
        };
        const sourceDpi: IScanCleanupPageRasterSource = {
            detected: true,
            documentDpi: 300,
            getPageRaster: vi.fn(() => ({
                dpi: 300,
                width: 2_550,
                height: 3_300,
            })),
        };
        const proof = Promise.withResolvers<boolean>();
        const onRecoveryPending = vi.fn();
        const renderRaster: IRunScanCleanupPipelineDependencies['renderPage'] = async (_paths, _log, _pageNumber, _source, outputPath) => {
            await writeFile(outputPath, 'P6\n1 1\n255\n\0\0\0');
        };
        const dependencies: IRunScanCleanupPipelineDependencies = {
            getPageCount: vi.fn(async () => 1),
            getPageSizeStore: vi.fn(async () => pageSizeStore),
            detectSourceDpi: vi.fn(async () => sourceDpi),
            renderPage: renderRaster,
            renderPagePpm: renderRaster,
            runSidecar: vi.fn(async (_binaryPath, manifestPath, _signal, _log, onProgress) => {
                const manifest = JSON.parse(await readFile(manifestPath, 'utf8')) as {pages: Array<{pageMetadataPath: string}>};
                await writeFile(manifest.pages[0]!.pageMetadataPath, JSON.stringify(analysisMetadata()));
                onProgress({
                    stage: 'page-complete',
                    completedPages: 1,
                    totalPages: 1,
                    pageNumber: 1,
                });
            }),
            runCommand: vi.fn(async (_command, args, commandOptions) => {
                if (args[0] === 'split-pages') {
                    commandOptions?.onTerminationProof?.(proof.promise);
                    throw markUnprovenNativeTermination(new Error('split-pages still alive'), 'pending proof');
                }
                await writeFile(args[args.indexOf('--output') + 1]!, '%PDF-1.7\n%%EOF\n');
                return {
                    exitCode: 0,
                    stdout: '',
                    stderr: '',
                };
            }),
            getAvailableScratchBytes: vi.fn(async () => null),
            hashNativeBinary: vi.fn(async () => 'a'.repeat(64)),
        };

        await expect(
            runLosslessScanCleanup(
                {
                    sourcePdfPath,
                    outputPdfPath: join(root, 'output.pdf'),
                    options,
                },
                paths(root),
                sourcePdfPath,
                [],
                resolveScanCleanupPageScopeLazy(undefined, 1),
                pageSizeStore,
                sourceDpi,
                root,
                stagedPdfPath,
                new AbortController().signal,
                vi.fn<TEmitScanCleanupProgress>(),
                vi.fn<TScanCleanupLog>(),
                policy,
                dependencies,
                {onRecoveryPending},
            ),
        ).rejects.toThrow('split-pages still alive');

        expect(onRecoveryPending).toHaveBeenCalledOnce();
        expect(onRecoveryPending.mock.calls[0]![0]).toBe(proof.promise);
        await expect(stat(join(root, 'split-pages.json'))).resolves.toBeDefined();
        await expect(stat(root)).resolves.toBeDefined();
    });

    // A leaf centred on a matched canvas gets a page box wider than its crop, so the facing leaf's paint shows in the margin unless the writer is told the crop.
    it.each<{
        name: string;
        placement: {cropRect: IPdfRect; sourceClipRect?: IPdfRect};
    }>([
        {
            name: 'the crop a widened page box owns as its source clip',
            placement: {
                cropRect: {
                    x: 7.5,
                    y: 0,
                    width: 100,
                    height: 100,
                },
                sourceClipRect: {
                    x: 20,
                    y: 0,
                    width: 75,
                    height: 100,
                },
            },
        },
        {
            name: 'no source clip for a page box that is the crop',
            placement: {
                cropRect: {
                    x: 20,
                    y: 0,
                    width: 75,
                    height: 100,
                },
            },
        },
    ])('sends split-pages $name', async ({placement}) => {
        const root = await mkdtemp(join(tmpdir(), 'scan-cleanup-lossless-clip-test-'));
        roots.push(root);
        const sourcePdfPath = join(root, 'source.pdf');
        await writeFile(sourcePdfPath, '%PDF-lossless-source');
        const pageSizeStore: IPdfPageSizeStore = {
            pageCount: 1,
            getPage: async (pageNumber) => pageGeometry(pageNumber),
            readRange: async () => [pageGeometry(1)],
            forEachChunk: async () => undefined,
            close: async () => undefined,
        };
        const sourceDpi: IScanCleanupPageRasterSource = {
            detected: true,
            documentDpi: 300,
            getPageRaster: () => ({
                dpi: 300,
                width: 2_550,
                height: 3_300,
            }),
        };
        const renderRaster: IRunScanCleanupPipelineDependencies['renderPage'] = async (_paths, _log, _pageNumber, _source, outputPath) => {
            await writeFile(outputPath, 'P6\n1 1\n255\n\0\0\0');
        };
        let splitInstructions: unknown;
        const dependencies: IRunScanCleanupPipelineDependencies = {
            getPageCount: async () => 1,
            getPageSizeStore: async () => pageSizeStore,
            detectSourceDpi: async () => sourceDpi,
            renderPage: renderRaster,
            renderPagePpm: renderRaster,
            runSidecar: async (_binary, manifestPath) => {
                const manifest = JSON.parse(await readFile(manifestPath, 'utf8')) as {pages: Array<{pageMetadataPath: string}>};
                await writeFile(manifest.pages[0]!.pageMetadataPath, JSON.stringify(analysisMetadata(placement)));
            },
            runCommand: async (_command, args) => {
                if (args[0] === 'split-pages') {
                    splitInstructions = JSON.parse(await readFile(args[args.indexOf('--instructions-file') + 1]!, 'utf8'));
                }
                const outputIndex = args.indexOf('--output');
                if (outputIndex >= 0) {
                    await writeFile(args[outputIndex + 1]!, '%PDF-1.7\n%%EOF\n');
                }
                return {
                    exitCode: 0,
                    stdout: '',
                    stderr: '',
                };
            },
            getAvailableScratchBytes: async () => null,
            hashNativeBinary: async () => 'a'.repeat(64),
        };

        await runLosslessScanCleanup(
            {
                sourcePdfPath,
                outputPdfPath: join(root, 'output.pdf'),
                options,
            },
            paths(root),
            sourcePdfPath,
            [],
            resolveScanCleanupPageScopeLazy(undefined, 1),
            pageSizeStore,
            sourceDpi,
            root,
            join(root, 'staged.pdf'),
            new AbortController().signal,
            vi.fn<TEmitScanCleanupProgress>(),
            vi.fn<TScanCleanupLog>(),
            policy,
            dependencies,
        );

        expect(splitInstructions).toEqual({
            pages: [
                {
                    sourcePageIndex: 0,
                    rotationQuarterTurns: 0,
                    outputs: [placement],
                },
            ],
        });
    });

    it('keeps cumulative rasterizedUnits on every lossless classification frame so the progress buffer never drops', async () => {
        const root = await mkdtemp(join(tmpdir(), 'scan-cleanup-lossless-buffer-test-'));
        roots.push(root);
        const sourcePdfPath = join(root, 'source.pdf');
        const stagedPdfPath = join(root, 'staged.pdf');
        const pageCount = 4;
        await writeFile(sourcePdfPath, '%PDF-lossless-source');

        const pageSizeStore: IPdfPageSizeStore = {
            pageCount,
            getPage: async (pageNumber) => pageGeometry(pageNumber),
            readRange: async (first, end) => Array.from({length: end - first}, (_, index) => pageGeometry(first + index)),
            forEachChunk: async () => undefined,
            close: async () => undefined,
        };
        const sourceDpi: IScanCleanupPageRasterSource = {
            detected: true,
            documentDpi: 300,
            getPageRaster: () => ({
                dpi: 300,
                width: 2_550,
                height: 3_300,
            }),
        };
        const renderRaster: IRunScanCleanupPipelineDependencies['renderPage'] = async (_paths, _log, _pageNumber, _source, outputPath) => {
            await writeFile(outputPath, 'P6\n1 1\n255\n\0\0\0');
        };
        const dependencies: IRunScanCleanupPipelineDependencies = {
            getPageCount: async () => pageCount,
            getPageSizeStore: async () => pageSizeStore,
            detectSourceDpi: async () => sourceDpi,
            renderPage: renderRaster,
            renderPagePpm: renderRaster,
            runSidecar: async (_binary, manifestPath, _signal, _log, onProgress) => {
                const manifest = JSON.parse(await readFile(manifestPath, 'utf8')) as {pages: Array<{pageMetadataPath: string}>};
                for (const [index, page] of manifest.pages.entries()) {
                    const pageNumber = requirePageNumber(index + 1);
                    onProgress({
                        stage: 'page-started',
                        completedPages: index,
                        totalPages: manifest.pages.length,
                        pageNumber,
                    });
                    onProgress({
                        stage: 'page-stage',
                        completedPages: index,
                        totalPages: manifest.pages.length,
                        pageNumber,
                        subPageStage: 'analyze',
                    });
                    onProgress({
                        stage: 'page-analyzed',
                        completedPages: index,
                        totalPages: manifest.pages.length,
                        pageNumber,
                    });
                    await writeFile(page.pageMetadataPath, JSON.stringify(analysisMetadata()));
                    onProgress({
                        stage: 'page-complete',
                        completedPages: index + 1,
                        totalPages: manifest.pages.length,
                        pageNumber,
                    });
                }
            },
            runCommand: async (_command, args) => {
                await writeFile(args[args.indexOf('--output') + 1]!, '%PDF-1.7\n%%EOF\n');
                return {
                    exitCode: 0,
                    stdout: '',
                    stderr: '',
                };
            },
            getAvailableScratchBytes: async () => null,
            hashNativeBinary: async () => 'a'.repeat(64),
        };

        const frames: TScanCleanupProgress[] = [];
        const emitProgress = createScanCleanupProgressReporter(
            (frame) => {
                frames.push(frame);
            },
            () => true,
        );

        await runLosslessScanCleanup(
            {
                sourcePdfPath,
                outputPdfPath: join(root, 'output.pdf'),
                options: {
                    ...options,
                    outputMode: 'color',
                },
            },
            paths(root),
            sourcePdfPath,
            [],
            resolveScanCleanupPageScopeLazy(undefined, pageCount),
            pageSizeStore,
            sourceDpi,
            root,
            stagedPdfPath,
            new AbortController().signal,
            emitProgress,
            () => undefined,
            policy,
            dependencies,
        );

        const classifyingFrames = frames.filter((frame) => frame.stage === 'classifying');
        expect(classifyingFrames.length).toBeGreaterThanOrEqual(pageCount * 3 + 1);
        for (const frame of classifyingFrames) {
            expect(frame.rasterizedUnits).toBe(pageCount);
            const activity = resolveScanCleanupActivity({
                detection: {
                    pending: false,
                    progress: null,
                    analyzedPages: 0,
                    totalPages: pageCount,
                    calibrating: false,
                },
                run: {
                    waitingForDetection: false,
                    starting: false,
                    progress: frame,
                    committing: false,
                },
            })!;
            expect(activity.bufferFraction).toBe(1);
            expect(activity.fraction).not.toBeNull();
        }
    });

    it('retains monotonic rasterizedUnits across streaming child stages and batch-completion frames', async () => {
        const {runScanCleanupConversion: convert} = await loadScanCleanupPipelineWithBatchPages(4);
        const root = await mkdtemp(join(tmpdir(), 'scan-cleanup-streaming-buffer-test-'));
        roots.push(root);
        const sourcePdfPath = join(root, 'source.pdf');
        const outputPdfPath = join(root, 'output.pdf');
        const documentPageCount = 9;
        await writeFile(sourcePdfPath, '%PDF-lossless-source');

        const pageSizeStore: IPdfPageSizeStore = {
            pageCount: documentPageCount,
            getPage: async (pageNumber) => pageGeometry(pageNumber),
            readRange: async (first, end) => Array.from({length: end - first}, (_, index) => pageGeometry(first + index)),
            forEachChunk: async (onChunk) =>
                onChunk({
                    pageCount: documentPageCount,
                    chunkIndex: 0,
                    firstPageNumber: 1,
                    offset: 0,
                    byteLength: 0,
                    pages: Array.from({length: documentPageCount}, (_, index) => pageGeometry(index + 1)),
                }),
            close: async () => undefined,
        };
        const renderRaster: IRunScanCleanupPipelineDependencies['renderPage'] = async (_paths, _log, _pageNumber, _source, outputPath) => {
            await writeFile(outputPath, 'P6\n1 1\n255\n\0\0\0');
        };
        const dependencies: IRunScanCleanupPipelineDependencies = {
            getPageCount: async () => documentPageCount,
            getPageSizeStore: async () => pageSizeStore,
            detectSourceDpi: async () => ({
                detected: true,
                documentDpi: 300,
                getPageRaster: () => ({
                    dpi: 300,
                    width: 2_550,
                    height: 3_300,
                }),
            }),
            renderPage: renderRaster,
            renderPagePpm: renderRaster,
            runSidecar: async (_binary, manifestPath, _signal, _log, onProgress) => {
                const manifest = JSON.parse(await readFile(manifestPath, 'utf8')) as {pages: Array<{pageMetadataPath: string}>};
                for (const [index, page] of manifest.pages.entries()) {
                    const pageNumber = requirePageNumber(index + 1);
                    onProgress({
                        stage: 'page-started',
                        completedPages: index,
                        totalPages: manifest.pages.length,
                        pageNumber,
                    });
                    await writeFile(page.pageMetadataPath, JSON.stringify(analysisMetadata()));
                    onProgress({
                        stage: 'page-complete',
                        completedPages: index + 1,
                        totalPages: manifest.pages.length,
                        pageNumber,
                    });
                }
            },
            runCommand: async (_command, args) => {
                const outputIndex = args.indexOf('--output');
                if (outputIndex >= 0) {
                    await writeFile(args[outputIndex + 1]!, '%PDF-1.7\n%%EOF\n');
                }
                if (args[0] === '--empty') {
                    await writeFile(args.at(-1)!, '%PDF-1.7\n%%EOF\n');
                }
                return {
                    exitCode: 0,
                    stdout: '',
                    stderr: '',
                };
            },
            getAvailableScratchBytes: async () => null,
            hashNativeBinary: async () => 'a'.repeat(64),
        };

        const frames: TScanCleanupProgress[] = [];
        await convert(
            {
                sourcePdfPath,
                outputPdfPath,
                options: {
                    ...options,
                    outputMode: 'color',
                },
            },
            paths(root),
            new AbortController().signal,
            (frame) => {
                frames.push(frame);
            },
            policy,
            () => undefined,
            dependencies,
        );

        const renderingFrames = frames.filter((frame) => frame.stage === 'rendering');
        expect(renderingFrames.length).toBeGreaterThan(documentPageCount);

        let highWaterRasterized = 0;
        let highWaterBuffer = 0;
        let sawPositiveBuffer = false;
        for (const frame of renderingFrames) {
            expect(frame.rasterizedUnits).toBeDefined();
            expect(frame.rasterizedUnits!).toBeGreaterThanOrEqual(highWaterRasterized);
            expect(frame.rasterizedUnits!).toBeGreaterThanOrEqual(frame.completedUnits);
            highWaterRasterized = frame.rasterizedUnits!;

            const activity = resolveScanCleanupActivity({
                detection: {
                    pending: false,
                    progress: null,
                    analyzedPages: 0,
                    totalPages: documentPageCount,
                    calibrating: false,
                },
                run: {
                    waitingForDetection: false,
                    starting: false,
                    progress: frame,
                    committing: false,
                },
            })!;
            expect(activity.bufferFraction).toBeGreaterThanOrEqual(highWaterBuffer);
            highWaterBuffer = activity.bufferFraction;
            if (sawPositiveBuffer) {
                expect(activity.bufferFraction).toBeGreaterThan(0);
                expect(activity.fraction).not.toBeNull();
            }
            if (activity.bufferFraction > 0) {
                sawPositiveBuffer = true;
            }
        }
        expect(highWaterRasterized).toBe(documentPageCount);
        expect(highWaterBuffer).toBe(1);
    });

    it('canonicalizes Poppler rotation for lossless analysis while preserving source input for split-pages and forwarding userUnit', async () => {
        const root = await mkdtemp(join(tmpdir(), 'scan-cleanup-lossless-rot-unit-'));
        roots.push(root);
        const sourcePdfPath = join(root, 'source.pdf');
        const stagedPdfPath = join(root, 'staged.pdf');
        await writeFile(sourcePdfPath, '%PDF-1.7\n%%EOF\n');

        const page: IPdfPageSize = {
            pageNumber: 1,
            xPoints: 0,
            yPoints: 0,
            widthPoints: 306,
            heightPoints: 396,
            rotation: 90,
            userUnit: 2,
        };
        const pageSizeStore: IPdfPageSizeStore = {
            pageCount: 1,
            getPage: async () => page,
            readRange: async () => [page],
            forEachChunk: async (onChunk) =>
                onChunk({pageCount: 1, chunkIndex: 0, firstPageNumber: 1, offset: 0, byteLength: 0, pages: [page]}),
            close: async () => undefined,
        };
        const renderedSources: string[] = [];
        let splitPagesInput: string | undefined;
        let submittedPdfPage: Record<string, unknown> | undefined;

        const sourceDpi: IScanCleanupPageRasterSource = {
            detected: true,
            documentDpi: 300,
            getPageRaster: async () => ({dpi: 300, width: 2550, height: 3300}),
        };
        const dependencies: IRunScanCleanupPipelineDependencies = {
            getPageCount: async () => 1,
            getPageSizeStore: async () => pageSizeStore,
            detectSourceDpi: async () => sourceDpi,
            renderPage: async (_paths, _log, _pageNumber, pdfPath, outputPath) => {
                renderedSources.push(pdfPath);
                await writeFile(outputPath, 'P6\n1 1\n255\n\0\0\0');
            },
            renderPagePpm: async (_paths, _log, _pageNumber, pdfPath, outputPath) => {
                renderedSources.push(pdfPath);
                await writeFile(outputPath, 'P6\n1 1\n255\n\0\0\0');
            },
            runSidecar: async (_binary, manifestPath) => {
                const manifest = JSON.parse(await readFile(manifestPath, 'utf8')) as {
                    pages: Array<{pageMetadataPath: string; pdfPage?: Record<string, unknown>}>;
                };
                submittedPdfPage = manifest.pages[0]!.pdfPage;
                await writeFile(manifest.pages[0]!.pageMetadataPath, JSON.stringify(analysisMetadata()));
            },
            runCommand: async (command, args) => {
                if (command.endsWith('pdfinfo')) {
                    return {exitCode: 0, stdout: 'Page    1 rot:  0\n', stderr: ''};
                }
                if (command.endsWith('qpdf')) {
                    const out = args.at(-1)!;
                    await writeFile(out, '%PDF-1.7\n%%EOF\n');
                    return {exitCode: 0, stdout: '', stderr: ''};
                }
                if (args[0] === 'split-pages') {
                    splitPagesInput = args[args.indexOf('--input') + 1];
                    await writeFile(args[args.indexOf('--output') + 1]!, '%PDF-1.7\n%%EOF\n');
                    return {exitCode: 0, stdout: JSON.stringify({accessibilityTagsRemoved: false}), stderr: ''};
                }
                return {exitCode: 0, stdout: '', stderr: ''};
            },
            getAvailableScratchBytes: async () => null,
            hashNativeBinary: async () => 'a'.repeat(64),
        };

        await runLosslessScanCleanup(
            {
                sourcePdfPath,
                outputPdfPath: join(root, 'output.pdf'),
                options: {...options, outputMode: 'color'},
            },
            {...paths(root), pdfinfoBinary: '/bin/pdfinfo'},
            sourcePdfPath,
            [],
            resolveScanCleanupPageScopeLazy(undefined, 1),
            pageSizeStore,
            sourceDpi,
            root,
            stagedPdfPath,
            new AbortController().signal,
            createScanCleanupProgressReporter(
                () => undefined,
                () => true,
            ),
            () => undefined,
            policy,
            dependencies,
        );

        expect(renderedSources).toHaveLength(1);
        expect(renderedSources[0]).not.toBe(sourcePdfPath);
        expect(renderedSources[0]).toContain('canonical-rotation-');
        expect(splitPagesInput).toBe(sourcePdfPath);
        expect(submittedPdfPage).toMatchObject({
            widthPoints: 306,
            heightPoints: 396,
            rotation: 90,
            userUnit: 2,
        });
    });

    it('fails closed instead of rendering mismatched rotations when qpdf canonicalization fails after a confirmed mismatch', async () => {
        const root = await mkdtemp(join(tmpdir(), 'scan-cleanup-lossless-rot-fail-'));
        roots.push(root);
        const sourcePdfPath = join(root, 'real90.pdf');
        const stagedPdfPath = join(root, 'staged.pdf');
        await writeFile(sourcePdfPath, '%PDF-1.7\n%%EOF\n');

        const page: IPdfPageSize = {
            pageNumber: 1,
            xPoints: 10,
            yPoints: 10,
            widthPoints: 170,
            heightPoints: 80,
            rotation: 90,
            mediaXPoints: 0,
            mediaYPoints: 0,
            mediaWidthPoints: 200,
            mediaHeightPoints: 100,
        };
        const pageSizeStore: IPdfPageSizeStore = {
            pageCount: 1,
            getPage: async () => page,
            readRange: async () => [page],
            forEachChunk: async (onChunk) =>
                onChunk({pageCount: 1, chunkIndex: 0, firstPageNumber: 1, offset: 0, byteLength: 0, pages: [page]}),
            close: async () => undefined,
        };
        const sourceDpi: IScanCleanupPageRasterSource = {
            detected: true,
            documentDpi: 300,
            getPageRaster: async () => ({dpi: 300, width: 2550, height: 3300}),
        };
        const renderPage = vi.fn();
        const renderPagePpm = vi.fn();
        let partialStagedPath: string | undefined;
        const dependencies: IRunScanCleanupPipelineDependencies = {
            getPageCount: async () => 1,
            getPageSizeStore: async () => pageSizeStore,
            detectSourceDpi: async () => sourceDpi,
            renderPage,
            renderPagePpm,
            runSidecar: vi.fn(),
            runCommand: async (command, args) => {
                if (command.endsWith('pdfinfo')) {
                    return {exitCode: 0, stdout: 'Page    1 rot:  0\n', stderr: ''};
                }
                if (command.endsWith('qpdf')) {
                    partialStagedPath = args.at(-1)!;
                    await writeFile(partialStagedPath, 'partial');
                    throw new Error('qpdf failed: disk full');
                }
                return {exitCode: 0, stdout: '', stderr: ''};
            },
            getAvailableScratchBytes: async () => null,
            hashNativeBinary: async () => 'a'.repeat(64),
        };

        await expect(
            runLosslessScanCleanup(
                {
                    sourcePdfPath,
                    outputPdfPath: join(root, 'output.pdf'),
                    options: {...options, outputMode: 'color'},
                },
                {...paths(root), pdfinfoBinary: '/bin/pdfinfo'},
                sourcePdfPath,
                [],
                resolveScanCleanupPageScopeLazy(undefined, 1),
                pageSizeStore,
                sourceDpi,
                root,
                stagedPdfPath,
                new AbortController().signal,
                createScanCleanupProgressReporter(
                    () => undefined,
                    () => true,
                ),
                () => undefined,
                policy,
                dependencies,
            ),
        ).rejects.toThrow('qpdf failed: disk full');
        expect(renderPage).not.toHaveBeenCalled();
        expect(renderPagePpm).not.toHaveBeenCalled();
        expect(partialStagedPath).toBeDefined();
        await expect(stat(partialStagedPath!)).rejects.toThrow();
    });

    it('probes sparse scan-cleanup page scopes in bounded pdfinfo chunks before one qpdf rewrite', async () => {
        const root = await mkdtemp(join(tmpdir(), 'scan-cleanup-rot-chunks-'));
        roots.push(root);
        const sourcePdfPath = join(root, 'large.pdf');
        await writeFile(sourcePdfPath, '%PDF-1.7\n%%EOF\n');
        const pdfinfoCalls: string[][] = [];
        const qpdfCalls: string[][] = [];

        const staged = await prepareScanCleanupPopplerRotationPdf({
            sourcePdfPath,
            scratchDir: root,
            pages: [
                {pageNumber: 5000, rotation: 90},
                {pageNumber: 1, rotation: 90},
            ],
            pdftoppmBinary: '/bin/pdftoppm',
            pdfinfoBinary: '/bin/pdfinfo',
            qpdfBinary: '/bin/qpdf',
            runCommand: async (command, args) => {
                if (command.endsWith('pdfinfo')) {
                    pdfinfoCalls.push([...args]);
                    const page = args[1];
                    return {exitCode: 0, stdout: `Page ${page} rot: 0\n`, stderr: ''};
                }
                qpdfCalls.push([...args]);
                await writeFile(args.at(-1)!, '%PDF-1.7\n%%EOF\n');
                return {exitCode: 0, stdout: '', stderr: ''};
            },
            signal: new AbortController().signal,
            log: () => undefined,
        });

        expect(staged).toContain('canonical-rotation-');
        expect(pdfinfoCalls).toEqual([
            ['-f', '1', '-l', '1', sourcePdfPath],
            ['-f', '5000', '-l', '5000', sourcePdfPath],
        ]);
        expect(qpdfCalls).toEqual([[sourcePdfPath, '--rotate=90:1,5000', staged]]);
    });
});
