import {copyFile, mkdir, mkdtemp, open as fsOpen, readFile, rename, rm, stat, writeFile, readdir} from 'node:fs/promises';
import {tmpdir} from 'node:os';
import {join} from 'node:path';
import {afterEach, describe, expect, it, vi} from 'vitest';
import {
    runScanCleanupDetection as runScanCleanupDetectionCore,
    type IScanCleanupDetectionRetention,
    type IScanCleanupRetainedRasterInput,
} from '@evb/scan-cleanup/core/detection';
import type {IScanCleanupDetectionRequest} from '@contracts/scan-cleanup/electronApiScanCleanup';
import type {TScanCleanupLayoutClassification} from '@contracts/scan-cleanup/domain';
import {requirePageNumber} from '@contracts/pageNumbers';
import type {
    INativeScanCleanupManifestV3,
    INativeScanCleanupPageV3,
    INativeScanCleanupSplitDiagnosticsV3,
    TNativeScanCleanupProgressV3,
} from '@contracts/scan-cleanup/nativeProtocolV3';
import {decodeNativeScanCleanupPageMetadata} from '@contracts/scan-cleanup/nativeArtifactCodecs';
import {createScanCleanupMatchedSizeSignature} from '@contracts/scan-cleanup/createScanCleanupDetectionSignature';
import {compactScanCleanupDetectionVerdicts} from '@scripts/scanCleanupCliAdapters';
import {isPathWithinRoot} from '@tests/helpers/isPathWithinRoot';
import {SCAN_CLEANUP_NATIVE_MANIFEST_MAX_PAGES} from '@evb/scan-cleanup/core/pageBatches';
import {createArrayBackedPdfPageSizeStore, type IPdfPageSizeStore} from '@evb/scan-cleanup/core/pdfPageSizes';
import type {IScanCleanupPageRasterSource} from '@evb/scan-cleanup/core/types';

const dirs: string[] = [];
const resultStores: Array<{close: () => Promise<void>}> = [];
const MIB = 1024 * 1024;

function rasterSource(detected: boolean): IScanCleanupPageRasterSource {
    return {
        detected,
        getPageRaster: () => undefined,
    };
}

const fileSystem = {
    copyFile,
    mkdir: async (path: string, options?: {recursive?: boolean}) => {
        await mkdir(path, options);
        return undefined;
    },
    open: async (path: string, flags: 'r' | 'w+') => fsOpen(path, flags),
    readFile: async (path: string, encoding: 'utf8') => readFile(path, encoding),
    rename,
    mkdtemp,
    readdir,
    rm: async (
        path: string,
        options: {
            force: boolean;
            recursive?: boolean;
        },
    ) => rm(path, options),
    stat: async (path: string) => {
        const info = await stat(path);
        return {
            isFile: () => info.isFile(),
            size: info.size,
        };
    },
    writeFile: async (path: string, data: string | Uint8Array) => {
        await writeFile(path, data);
    },
};

function runScanCleanupDetection<TDocument>(...args: Parameters<typeof runScanCleanupDetectionCore<TDocument>>) {
    return runScanCleanupDetectionCore<TDocument>(
        args[0],
        args[1],
        args[2],
        {
            ...args[3],
            fileSystem: args[3].fileSystem ?? fileSystem,
            getAvailableScratchBytes: args[3].getAvailableScratchBytes ?? (async () => null),
        },
        args[4],
        args[5],
        args[6],
    );
}

function splitDiagnostics(): INativeScanCleanupSplitDiagnosticsV3 {
    return {
        analysisDpi: 150,
        deskewAngleDegrees: 0,
        deskewConfidence: 1,
        cutterSlope: 0,
        leftDeskewAngleDegrees: 0,
        rightDeskewAngleDegrees: 0,
        leftDeskewConfidence: 1,
        rightDeskewConfidence: 1,
        whitespaceX: 1075,
        foldX: 1142,
        decisionX: 1198,
        whitespaceScore: 0.98,
        bilateralScore: 1,
        leftPageScore: 1,
        rightPageScore: 1,
        leftContentScore: 1,
        rightContentScore: 1,
        leftSurfaceScore: 1,
        rightSurfaceScore: 1,
        leftInkPixels: 31_717,
        rightInkPixels: 20_784,
        outerMarginScore: 1,
        leftOuterMarginScore: 1,
        rightOuterMarginScore: 1,
        gutterScore: 1,
        agreementScore: 1,
        foldScore: 0.086,
        gutterDarknessScore: 0,
        softGutterScore: 0,
        softGutterCoverage: 0,
        softGutterContinuity: 0,
        softGutterMeanDepression: 0,
        sparseGutterScore: 1,
        sparseGutterCoverage: 1,
        sparseGutterContinuity: 1,
        sparseGutterMeanDepression: 24.64,
        aspectRatio: 1.4,
        aspectSpreadScore: 1,
        aspectSingleScore: 0,
        independentSpreadCues: 3,
        offcutBoundaryScore: 0,
        offcutEmptyScore: 0,
        offcutPopulatedScore: 0,
        offcutWidthScore: 0,
        offcutNoTextRowsScore: 0,
        alternativeProduct: 0,
        evidenceProduct: 0.699,
        whitespaceGatePassed: true,
        centralPositionGatePassed: true,
        bilateralGatePassed: true,
        outerMarginGatePassed: true,
        gutterGatePassed: true,
        independentGutterGatePassed: true,
        aspectSupportGatePassed: true,
        evidenceAgreementGatePassed: true,
        outerMarginRecovery: false,
        outerMarginWeakEdge: null,
        sparseSpreadRecovered: true,
        abstained: false,
        foldBand: {
            status: 'unmeasured',
            reason: 'fold-evidence-unquantified',
            nominalHalfWidthPx: 6,
        },
    };
}

const PNG_1X1 = Buffer.from('iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=', 'base64');

function createLazyPageSizeStore(pageCount: number, chunkPages = 1_024) {
    let closed = false;
    let largestReadRange = 0;
    let largestChunk = 0;
    const makePage = (pageNumber: number) => ({
        pageNumber,
        xPoints: 0,
        yPoints: 0,
        widthPoints: 72,
        heightPoints: 72,
        rotation: 0,
    });
    const assertOpen = () => {
        if (closed) {
            throw new Error('lazy page-size store is closed');
        }
    };
    const assertPage = (pageNumber: number) => {
        if (!Number.isSafeInteger(pageNumber) || pageNumber < 1 || pageNumber > pageCount) {
            throw new RangeError(`invalid synthetic page ${String(pageNumber)}`);
        }
    };
    const close = vi.fn(async () => {
        closed = true;
    });
    const store: IPdfPageSizeStore & {close: typeof close} = {
        pageCount,
        getPage: vi.fn(async (pageNumber) => {
            assertOpen();
            assertPage(pageNumber);
            return makePage(pageNumber);
        }),
        readRange: vi.fn(async (firstPageNumber, lastPageNumberExclusive) => {
            assertOpen();
            assertPage(firstPageNumber);
            if (
                !Number.isSafeInteger(lastPageNumberExclusive) ||
                lastPageNumberExclusive < firstPageNumber ||
                lastPageNumberExclusive > pageCount + 1
            ) {
                throw new RangeError('invalid synthetic page range');
            }
            const length = lastPageNumberExclusive - firstPageNumber;
            if (length > chunkPages) {
                throw new RangeError(`synthetic page range exceeds ${String(chunkPages)} pages`);
            }
            largestReadRange = Math.max(largestReadRange, length);
            const pages = [] as Array<ReturnType<typeof makePage>>;
            for (let pageNumber = firstPageNumber; pageNumber < lastPageNumberExclusive; pageNumber += 1) {
                pages.push(makePage(pageNumber));
            }
            return pages;
        }),
        forEachChunk: vi.fn(async (onChunk) => {
            assertOpen();
            let chunkIndex = 0;
            for (let firstPageNumber = 1; firstPageNumber <= pageCount; firstPageNumber += chunkPages) {
                const lastPageNumberExclusive = Math.min(pageCount + 1, firstPageNumber + chunkPages);
                const pages = [] as Array<ReturnType<typeof makePage>>;
                for (let pageNumber = firstPageNumber; pageNumber < lastPageNumberExclusive; pageNumber += 1) {
                    pages.push(makePage(pageNumber));
                }
                largestChunk = Math.max(largestChunk, pages.length);
                await onChunk({
                    pageCount,
                    chunkIndex,
                    firstPageNumber,
                    offset: 0,
                    byteLength: 0,
                    pages,
                });
                chunkIndex += 1;
            }
        }),
        close,
    };
    return {
        store,
        largestChunk: () => largestChunk,
        largestReadRange: () => largestReadRange,
    };
}

interface IStagedManifestPages {
    pages: Array<Pick<INativeScanCleanupPageV3, 'inputPath' | 'sourcePageIndex' | 'pageMetadataPath' | 'options'>>;
}

type IRetryManifest = Pick<INativeScanCleanupManifestV3, 'pages'>;

/**
 * The part of the real manifest this fake reads, derived from the protocol type
 * so a renamed field fails to compile here instead of silently parsing as
 * `undefined` and taking the fallback path.
 */
type TStagedManifest = Pick<INativeScanCleanupManifestV3, 'stagedInputWindow' | 'stagedInputPeakPixels' | 'hostMemoryBytes'> &
    IStagedManifestPages;

/**
 * A sidecar that speaks the staged-input lease protocol.
 *
 * It mirrors what the Rust binary does: announce `page-input-required`, block
 * until the producer publishes that raster, read it, classify, then announce
 * `page-input-released`. Nothing here is allowed to read an input it has not
 * leased, which is what makes the residency assertions meaningful.
 */
function createStagedSidecar(
    options: {
        /** Pages leased at once. Never more than the declared window. */
        concurrency?: number;
        /** Extra lease taken after every page, as document reconciliation does. */
        reconcilePages?: readonly number[];
        onAnalyzed?: (pageNumber: number) => void;
        onManifest?: (manifest: TStagedManifest) => void;
        onLease?: (event: 'acquired' | 'released', pageNumber: number) => void;
        /** Extra native fields on each page's final verdict. */
        pageComplete?: (pageNumber: number) => Partial<TNativeScanCleanupProgressV3>;
        /** A layout reconciliation rewrites into the page's metadata before its final verdict. */
        reconciledLayout?: TScanCleanupLayoutClassification;
        /** Extra fields reconciliation writes into the page's final metadata. */
        finalMetadata?: (pageNumber: number) => Record<string, unknown>;
    } = {},
) {
    const leaseHistory: Array<{
        event: 'acquired' | 'released';
        pageNumber: number;
    }> = [];
    const readInputs = new Map<number, string>();
    const runSidecar = vi.fn(
        async (
            _binary: string,
            manifestPath: string,
            signal: AbortSignal,
            _log: unknown,
            onProgress: (progress: TNativeScanCleanupProgressV3) => void | Promise<void>,
        ) => {
            const manifest = JSON.parse(await readFile(manifestPath, 'utf8')) as TStagedManifest;
            options.onManifest?.(manifest);
            const totalPages = manifest.pages.length;
            const lease = async (pageNumber: number, inputPath: string) => {
                leaseHistory.push({
                    event: 'acquired',
                    pageNumber,
                });
                options.onLease?.('acquired', pageNumber);
                await onProgress({
                    stage: 'page-input-required' as const,
                    completedPages: 0,
                    totalPages,
                    pageNumber: requirePageNumber(pageNumber),
                });
                const deadline = Date.now() + 5_000;
                for (;;) {
                    signal.throwIfAborted();
                    try {
                        readInputs.set(pageNumber, (await readFile(inputPath)).toString('base64'));
                        return;
                    } catch (error) {
                        if (Date.now() > deadline) {
                            throw error;
                        }
                        await new Promise((resolve) => setTimeout(resolve, 1));
                    }
                }
            };
            const release = async (pageNumber: number) => {
                leaseHistory.push({
                    event: 'released',
                    pageNumber,
                });
                options.onLease?.('released', pageNumber);
                await onProgress({
                    stage: 'page-input-released' as const,
                    completedPages: 0,
                    totalPages,
                    pageNumber: requirePageNumber(pageNumber),
                });
            };
            let completedPages = 0;
            let nextIndex = 0;
            const workers = Array.from(
                {length: Math.min(options.concurrency ?? 1, manifest.stagedInputWindow ?? 1, totalPages)},
                async () => {
                    while (nextIndex < totalPages) {
                        const page = manifest.pages[nextIndex]!;
                        nextIndex += 1;
                        await lease(page.sourcePageIndex + 1, page.inputPath);
                        await writeFile(
                            page.pageMetadataPath,
                            JSON.stringify({
                                layoutClassification: 'single-uncut-page',
                                cutterXPx: null,
                                rotationDegrees: 0,
                                canvasScope: 'page',
                                excluded: false,
                                blankOutputsSkipped: 0,
                                outputCount: 0,
                            }),
                        );
                        completedPages += 1;
                        await onProgress({
                            stage: 'page-analyzed' as const,
                            completedPages,
                            totalPages,
                            pageNumber: requirePageNumber(page.sourcePageIndex + 1),
                            classification: 'single-uncut-page',
                            confidence: 0.9,
                        });
                        options.onAnalyzed?.(page.sourcePageIndex + 1);
                        await release(page.sourcePageIndex + 1);
                    }
                },
            );
            await Promise.all(workers);
            // Document reconciliation revisits pages the window may already have
            // dropped, which is exactly the replay the lease protocol exists for.
            for (const pageNumber of options.reconcilePages ?? []) {
                const page = manifest.pages.find((candidate) => candidate.sourcePageIndex + 1 === pageNumber)!;
                await lease(pageNumber, page.inputPath);
                await release(pageNumber);
            }
            for (const page of manifest.pages) {
                if (options.reconciledLayout !== undefined || options.finalMetadata !== undefined) {
                    const metadata = JSON.parse(await readFile(page.pageMetadataPath, 'utf8')) as Record<string, unknown>;
                    await writeFile(
                        page.pageMetadataPath,
                        JSON.stringify({
                            ...metadata,
                            ...(options.reconciledLayout === undefined ? {} : {layoutClassification: options.reconciledLayout}),
                            ...options.finalMetadata?.(page.sourcePageIndex + 1),
                        }),
                    );
                }
                await onProgress({
                    stage: 'page-complete' as const,
                    completedPages: totalPages,
                    totalPages,
                    pageNumber: requirePageNumber(page.sourcePageIndex + 1),
                    classification: 'single-uncut-page',
                    confidence: 0.9,
                    reconciled: true,
                    clusterAgreement: 1,
                    ...options.pageComplete?.(page.sourcePageIndex + 1),
                });
            }
        },
    );
    return {
        runSidecar,
        leaseHistory,
        readInputs,
    };
}

function createRequest(): IScanCleanupDetectionRequest {
    return {
        ownerId: 'owner',
        sourcePdfPath: '/tmp/input.pdf',
        documentRevision: 'revision',
        options: {
            preserveOriginalQuality: false,
            layoutMode: 'auto',
            outputMode: 'auto',
            readingOrder: 'ltr',
            thickness: 0,
            crop: true,
            matchPageSize: true,
            pageAlignment: 'top-center',
            marginsMm: {
                leftMm: 0,
                topMm: 0,
                rightMm: 0,
                bottomMm: 0,
            },
            skipBlankPages: false,
            pageOverrides: {},
        },
    };
}

function createSinglePageDetectionHarness(
    tempDir: string,
    pageSizeSource: ReturnType<typeof createLazyPageSizeStore>,
    sidecarOptions: Parameters<typeof createStagedSidecar>[0] = {},
) {
    const publishedPath = join(tempDir, 'published.png');
    const retention = {
        openDocument: vi.fn(async () => ({id: 'document'})),
        pageCount: vi.fn(async () => 1),
        pageSizeStore: vi.fn(async () => pageSizeSource.store),
        rasterPages: vi.fn(async () => ({
            detected: false,
            getPageRaster: () => undefined,
        })),
        retainedPaths: vi.fn(async () => new Map()),
        rasterScratchPath: vi.fn(async () => `${publishedPath}.part`),
        stagedRasterPath: vi.fn(async () => publishedPath),
        retain: vi.fn(async (input) => {
            await rename(input.scratchPath, publishedPath);
            return {
                dpi: input.dpi,
                height: input.height,
                pageNumber: input.pageNumber,
                path: publishedPath,
                sizeBytes: input.sizeBytes,
                width: input.width,
            };
        }),
        releaseRaster: vi.fn(async () => undefined),
        release: vi.fn(async () => undefined),
    } satisfies IScanCleanupDetectionRetention<{id: string}>;
    const sidecar = createStagedSidecar(sidecarOptions);
    return {
        retention,
        dependencies: {
            getTempDir: () => tempDir,
            getPdftoppmBinary: () => 'pdftoppm',
            resolveBinary: () => 'evb-scan-cleanup',
            renderPage: vi.fn(async (_paths, _log, _pageNumber, _source, outputPath) => {
                await writeFile(outputPath, PNG_1X1);
            }),
            renderPagePpm: vi.fn(),
            runSidecar: sidecar.runSidecar,
        },
    };
}

afterEach(async () => {
    await Promise.all(resultStores.splice(0).map((store) => store.close()));
    await Promise.all(
        dirs.splice(0).map((dir) =>
            rm(dir, {
                force: true,
                recursive: true,
            }),
        ),
    );
});

describe('runScanCleanupDetection non-stream raster admission', () => {
    it('publishes the analyzed page plan before the sidecar completes', async () => {
        const tempDir = await mkdtemp(join(tmpdir(), 'scan-cleanup-provisional-plan-'));
        dirs.push(tempDir);
        const publish = vi.fn();
        const harness = createSinglePageDetectionHarness(tempDir, createLazyPageSizeStore(1), {
            onAnalyzed: () => {
                expect(publish.mock.calls.flatMap((call) => call[0])).toContainEqual(
                    expect.objectContaining({
                        pageNumber: 1,
                        pagePlanEvidence: {
                            pageNumber: 1,
                            rotationDegrees: 0,
                            layoutClassification: 'single-uncut-page',
                            outputs: {},
                        },
                    }),
                );
            },
        });
        const outcome = await runScanCleanupDetection(
            createRequest(),
            new AbortController().signal,
            harness.retention,
            harness.dependencies,
            {rasterConcurrency: 1},
            publish,
        );
        resultStores.push(outcome.resultStore);
    });

    /* Legacy FIFO Analyze transport coverage was removed when Analyze became
     * retained-PNG-only; Render conversion keeps its independent stream path. */

    it('leaves the shared page-size store open for its retention owner', async () => {
        const tempDir = await mkdtemp(join(tmpdir(), 'scan-cleanup-detection-finalization-test-'));
        dirs.push(tempDir);
        const pageSizeSource = createLazyPageSizeStore(1);
        const harness = createSinglePageDetectionHarness(tempDir, pageSizeSource);

        const detection = await runScanCleanupDetection(
            createRequest(),
            new AbortController().signal,
            harness.retention,
            harness.dependencies,
            {rasterConcurrency: 1},
            () => undefined,
        );
        resultStores.push(detection.resultStore);

        expect(pageSizeSource.store.close).not.toHaveBeenCalled();
        expect((await readdir(tempDir)).filter((name) => name.startsWith('scan-cleanup-results-'))).toHaveLength(1);
    });

    it('preserves a successful result when document release fails after publication', async () => {
        const tempDir = await mkdtemp(join(tmpdir(), 'scan-cleanup-detection-release-test-'));
        dirs.push(tempDir);
        const pageSizeSource = createLazyPageSizeStore(1);
        const harness = createSinglePageDetectionHarness(tempDir, pageSizeSource);
        harness.retention.release.mockRejectedValueOnce(new Error('document release failed'));

        const detection = await runScanCleanupDetection(
            createRequest(),
            new AbortController().signal,
            harness.retention,
            harness.dependencies,
            {rasterConcurrency: 1},
            () => undefined,
        );
        resultStores.push(detection.resultStore);

        expect(await detection.resultStore.getPage(1)).toMatchObject({pageNumber: 1});
        expect(detection.results).toHaveLength(1);
    });

    it('counts the pages recommended as blank among its final results', async () => {
        const tempDir = await mkdtemp(join(tmpdir(), 'scan-cleanup-detection-blank-count-test-'));
        dirs.push(tempDir);
        const harness = createSinglePageDetectionHarness(tempDir, createLazyPageSizeStore(1), {
            pageComplete: () => ({
                recommendedOutputMode: 'bw',
                recommendedOutputModeConfidence: 0.95,
                recommendedOutputModeReason: 'blank',
            }),
        });

        const detection = await runScanCleanupDetection(
            createRequest(),
            new AbortController().signal,
            harness.retention,
            harness.dependencies,
            {rasterConcurrency: 1},
            () => undefined,
        );
        resultStores.push(detection.resultStore);

        expect(detection.blankPageCount).toBe(1);
    });

    it('carries a whole-sheet fallback and its cohort conflict into results, review evidence and the size review', async () => {
        const tempDir = await mkdtemp(join(tmpdir(), 'scan-cleanup-detection-fallback-test-'));
        dirs.push(tempDir);
        const cohortConflict = {
            expectedClassification: 'spread',
            supportCount: 51,
            consideredCount: 52,
            reason: 'ambiguous-layout',
            verifiedSafeCutterRatio: 0.52,
        } as const;
        const harness = createSinglePageDetectionHarness(tempDir, createLazyPageSizeStore(1), {
            finalMetadata: () => ({
                layoutConfidence: 0.0003,
                layoutDecisionBasis: 'abstention-fallback',
                firstPassConfidence: 0.0003,
                cohortConflict,
                suggestedKeepHalf: {side: 'left', cutterRatio: 0.55},
            }),
        });
        const request = createRequest();
        const detection = await runScanCleanupDetection(
            request,
            new AbortController().signal,
            harness.retention,
            harness.dependencies,
            {rasterConcurrency: 1},
            () => undefined,
        );
        resultStores.push(detection.resultStore);

        expect(detection.results[0]).toMatchObject({
            layoutDecisionBasis: 'abstention-fallback',
            firstPassConfidence: 0.0003,
            cohortConflict,
            suggestedKeepHalf: {side: 'left', cutterRatio: 0.55},
        });
        expect(detection.reviewEvidence).toEqual([
            {
                pageNumber: 1,
                confidence: 0.0003,
                classification: 'single-uncut-page',
                decisionBasis: 'abstention-fallback',
                cohortConflict,
                suggestedKeepHalf: {side: 'left', cutterRatio: 0.55},
            },
        ]);
        // The settled size review names the request it describes.
        expect(detection.matchedSizeReview).toMatchObject({
            identity: {
                ownerId: request.ownerId,
                documentRevision: request.documentRevision,
                matchedSizeSignature: createScanCleanupMatchedSizeSignature(request.options),
            },
            settled: true,
            entries: [],
            totalCount: 0,
        });
    });

    it('publishes the matched canvas of the reconciled layout, not the first pass', async () => {
        const finalCanvasSignature = async (reconciledLayout?: TScanCleanupLayoutClassification) => {
            const tempDir = await mkdtemp(join(tmpdir(), 'scan-cleanup-detection-canvas-test-'));
            dirs.push(tempDir);
            const harness = createSinglePageDetectionHarness(
                tempDir,
                createLazyPageSizeStore(1),
                reconciledLayout === undefined ? {} : {reconciledLayout},
            );
            const publish = vi.fn<(results: unknown, progress: unknown, documentCanvasSignature: string) => void>();
            const detection = await runScanCleanupDetection(
                createRequest(),
                new AbortController().signal,
                harness.retention,
                harness.dependencies,
                {rasterConcurrency: 1},
                publish,
            );
            resultStores.push(detection.resultStore);
            return publish.mock.calls.at(-1)?.[2];
        };

        // The first pass calls the page single; reconciliation finds a spread.
        const spread = await finalCanvasSignature('two-page-spread');
        const single = await finalCanvasSignature();

        expect(spread).not.toBe(single);
    });

    it('preserves a successful result when scratch removal fails after publication', async () => {
        const tempDir = await mkdtemp(join(tmpdir(), 'scan-cleanup-detection-scratch-test-'));
        dirs.push(tempDir);
        const pageSizeSource = createLazyPageSizeStore(1);
        const harness = createSinglePageDetectionHarness(tempDir, pageSizeSource);
        const log = vi.fn();
        const rmSpy = vi.spyOn(fileSystem, 'rm').mockImplementation(async (path, options) => {
            if (options.recursive === true && path.includes('scan-cleanup-rasters-')) {
                throw new Error('scratch removal failed');
            }
            await rm(path, options);
        });

        try {
            const detection = await runScanCleanupDetection(
                createRequest(),
                new AbortController().signal,
                harness.retention,
                harness.dependencies,
                {rasterConcurrency: 1},
                () => undefined,
                log,
            );
            resultStores.push(detection.resultStore);

            expect(await detection.resultStore.getPage(1)).toMatchObject({pageNumber: 1});
            expect(log).toHaveBeenCalledWith('warn', expect.stringContaining('scratch removal failed'));
        } finally {
            rmSpy.mockRestore();
        }
    });

    it('keeps large detection manifests inside the admitted Poppler raster window', async () => {
        const tempDir = await mkdtemp(join(tmpdir(), 'scan-cleanup-detection-long-test-'));
        dirs.push(tempDir);
        const pageCount = SCAN_CLEANUP_NATIVE_MANIFEST_MAX_PAGES + 1;
        const controller = new AbortController();
        const manifests: number[] = [];
        const publish = vi.fn();
        let fakeNow = 100_000;
        const dateNow = vi.spyOn(Date, 'now').mockImplementation(() => {
            fakeNow += 100;
            return fakeNow;
        });
        const pageSizeSource = createLazyPageSizeStore(pageCount);
        const renderPage = vi.fn();
        // The classifier fixture reports identical metadata for every page.
        // Keep its 2,048 progress events without 1,024 synthetic file writes.
        const pageMetadata = JSON.stringify({
            layoutClassification: 'single-uncut-page',
            cutterXPx: null,
            rotationDegrees: 0,
            canvasScope: 'page',
            excluded: false,
            blankOutputsSkipped: 0,
            outputCount: 0,
        });
        const renderPageBatch = vi.fn(
            async (input: {
                targets: ReadonlyArray<{
                    outputPath: string;
                    pageNumber: number;
                }>;
            }) => {
                await Promise.all(input.targets.map((target) => writeFile(target.outputPath, PNG_1X1)));
                return input.targets.map((target) => ({
                    height: 1,
                    pageNumber: target.pageNumber,
                    width: 1,
                }));
            },
        );
        const retention: IScanCleanupDetectionRetention<{id: string}> = {
            openDocument: vi.fn(async () => ({id: 'document'})),
            pageCount: vi.fn(async () => pageCount),
            pageSizeStore: vi.fn(async () => pageSizeSource.store),
            rasterPages: vi.fn(async () => ({
                detected: false,
                getPageRaster: () => undefined,
            })),
            retainedPaths: vi.fn(async () => new Map()),
            rasterScratchPath: vi.fn(async (_document, pageNumber) => join(tempDir, `scratch-${String(pageNumber)}.png`)),
            stagedRasterPath: vi.fn(async (_document, pageNumber) => join(tempDir, `staged-${String(pageNumber)}.png`)),
            retain: vi.fn(async (input) => {
                const path = join(tempDir, `staged-${String(input.pageNumber)}.png`);
                await rename(input.scratchPath, path);
                return {
                    dpi: input.dpi,
                    height: input.height,
                    pageNumber: input.pageNumber,
                    path,
                    sizeBytes: input.sizeBytes,
                    width: input.width,
                };
            }),
            releaseRaster: vi.fn(async (_document, pageNumber) => {
                await rm(join(tempDir, `staged-${String(pageNumber)}.png`), {force: true});
            }),
            release: vi.fn(async () => undefined),
        };
        try {
            const result = runScanCleanupDetection(
                {
                    ...createRequest(),
                    options: {
                        ...createRequest().options,
                        matchPageSize: false,
                    },
                },
                controller.signal,
                retention,
                {
                    fileSystem: {
                        ...fileSystem,
                        readFile: (path, encoding) =>
                            /[/\\]page-\d+\.json$/u.test(path) ? Promise.resolve(pageMetadata) : fileSystem.readFile(path, encoding),
                    },
                    getAvailableScratchBytes: vi.fn(async () => null),
                    getTempDir: () => tempDir,
                    getPdftoppmBinary: () => 'pdftoppm',
                    resolveBinary: () => 'evb-scan-cleanup',
                    renderPage,
                    renderPageBatch,
                    renderPagePpm: vi.fn(),
                    runSidecar: vi.fn(async (_binary, manifestPath, _signal, _log, onProgress) => {
                        const manifest = JSON.parse(await readFile(manifestPath, 'utf8')) as {pages: Array<{pageMetadataPath: string}>};
                        manifests.push(manifest.pages.length);
                        if (manifests.length === 1) {
                            for (const [index] of manifest.pages.entries()) {
                                await onProgress({
                                    stage: 'page-complete',
                                    completedPages: index + 1,
                                    totalPages: manifest.pages.length,
                                    pageNumber: index + 1,
                                    classification: 'single-uncut-page',
                                    confidence: 0.9,
                                });
                            }
                            return;
                        }
                        controller.abort(new DOMException('Canceled', 'AbortError'));
                    }),
                },
                {rasterConcurrency: 2},
                publish,
            );
            await expect(result).rejects.toThrow('Canceled');
        } finally {
            dateNow.mockRestore();
        }
        expect(manifests).toEqual([1_024, 1_024]);
        expect(renderPage).not.toHaveBeenCalled();
        // Each page renders on its own so the admitted concurrency reaches
        // Poppler; the window still bounds how many a manifest stages ahead
        // of a sidecar that never leases one.
        const renderedPages = renderPageBatch.mock.calls.flatMap(([input]) => input.targets.map((target) => target.pageNumber));
        expect(renderPageBatch.mock.calls.every(([input]) => input.targets.length === 1)).toBe(true);
        expect(renderedPages.filter((pageNumber) => pageNumber <= 1_024).length).toBeLessThanOrEqual(16);
        const detectingPublishes = publish.mock.calls.filter(([_results, progress]) => progress.stage === 'detecting');
        expect(detectingPublishes.length).toBeGreaterThan(0);
        // The old 100 ms cadence emitted almost one renderer frame per native
        // page in this controlled 100 ms/page stream. Large progress is a
        // status sample now, so one manifest stays near one hundred frames.
        expect(detectingPublishes.length).toBeLessThanOrEqual(110);
        expect(pageSizeSource.largestChunk()).toBeLessThanOrEqual(1_024);
        expect(pageSizeSource.largestReadRange()).toBeLessThanOrEqual(1_024);
        expect(pageSizeSource.store.readRange).not.toHaveBeenCalled();
        expect(pageSizeSource.store.getPage).toHaveBeenCalledTimes(2_048);
        expect(pageSizeSource.store.close).not.toHaveBeenCalled();
    }, 15_000);

    it('starts a million-page detection from bounded ranges and cancels between invocations', async () => {
        const tempDir = await mkdtemp(join(tmpdir(), 'scan-cleanup-detection-million-test-'));
        dirs.push(tempDir);
        const pageCount = 1_000_000;
        const controller = new AbortController();
        const manifests: number[] = [];
        const pageSizeSource = createLazyPageSizeStore(pageCount);
        const renderPage = vi.fn(async (_paths, _log, _pageNumber, _source, outputPath) => {
            await writeFile(outputPath, PNG_1X1);
        });
        const retention: IScanCleanupDetectionRetention<{id: string}> = {
            openDocument: vi.fn(async () => ({id: 'document'})),
            pageCount: vi.fn(async () => pageCount),
            pageSizeStore: vi.fn(async () => pageSizeSource.store),
            rasterPages: vi.fn(async () => ({
                detected: false,
                getPageRaster: () => undefined,
            })),
            retainedPaths: vi.fn(async () => new Map()),
            rasterScratchPath: vi.fn(async (_document, pageNumber) => join(tempDir, `scratch-${String(pageNumber)}.png`)),
            stagedRasterPath: vi.fn(async (_document, pageNumber) => join(tempDir, `staged-${String(pageNumber)}.png`)),
            retain: vi.fn(async (input) => {
                const path = join(tempDir, `staged-${String(input.pageNumber)}.png`);
                await rename(input.scratchPath, path);
                return {
                    dpi: input.dpi,
                    height: input.height,
                    pageNumber: input.pageNumber,
                    path,
                    sizeBytes: input.sizeBytes,
                    width: input.width,
                };
            }),
            releaseRaster: vi.fn(async (_document, pageNumber) => {
                await rm(join(tempDir, `staged-${String(pageNumber)}.png`), {force: true});
            }),
            release: vi.fn(async () => undefined),
        };
        const result = runScanCleanupDetection(
            {
                ...createRequest(),
                options: {
                    ...createRequest().options,
                    matchPageSize: false,
                },
            },
            controller.signal,
            retention,
            {
                fileSystem,
                getAvailableScratchBytes: vi.fn(async () => null),
                getTempDir: () => tempDir,
                getPdftoppmBinary: () => 'pdftoppm',
                resolveBinary: () => 'evb-scan-cleanup',
                renderPage,
                renderPagePpm: vi.fn(),
                runSidecar: vi.fn(async (_binary, manifestPath, _signal, _log, onProgress) => {
                    const manifest = JSON.parse(await readFile(manifestPath, 'utf8')) as {pages: Array<{pageMetadataPath: string}>};
                    manifests.push(manifest.pages.length);
                    if (manifests.length === 1) {
                        await writeFile(
                            manifest.pages[0]!.pageMetadataPath,
                            JSON.stringify({
                                layoutClassification: 'single-uncut-page',
                                cutterXPx: null,
                                rotationDegrees: 0,
                                canvasScope: 'page',
                                excluded: false,
                                blankOutputsSkipped: 0,
                                outputCount: 0,
                            }),
                        );
                        await onProgress({
                            stage: 'page-complete',
                            completedPages: 1,
                            totalPages: manifest.pages.length,
                            pageNumber: 1,
                            classification: 'single-uncut-page',
                            confidence: 0.9,
                        });
                        return;
                    }
                    controller.abort(new DOMException('Canceled', 'AbortError'));
                }),
            },
            {rasterConcurrency: 2},
            vi.fn(),
        );

        await expect(result).rejects.toThrow('Canceled');
        expect(manifests).toEqual([1_024, 1_024]);
        expect(pageSizeSource.largestChunk()).toBeLessThanOrEqual(1_024);
        expect(pageSizeSource.largestReadRange()).toBeLessThanOrEqual(1_024);
        expect(pageSizeSource.store.close).not.toHaveBeenCalled();
    }, 30_000);

    it.each([
        ['low scratch', 1_024 * MIB],
        ['high scratch', 4_096 * MIB],
    ])('uses retained PNG Analyze inputs under $0 regardless of scratch capacity', async (_label, availableScratchBytes) => {
        const tempDir = await mkdtemp(join(tmpdir(), 'scan-cleanup-detection-test-'));
        dirs.push(tempDir);
        const pageCount = 2;
        const png = Buffer.from('iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=', 'base64');
        const rastersReady = Promise.withResolvers<undefined>();
        const secondRasterAllowed = Promise.withResolvers<undefined>();
        const publish = vi.fn<Parameters<typeof runScanCleanupDetection>[5]>((_results, progress) => {
            if (progress.stage === 'rasterizing' && progress.rasterizedUnits === pageCount) {
                rastersReady.resolve(undefined);
            }
        });
        const sidecarRoots: Array<string | undefined> = [];
        const manifests: Array<{
            pages: Array<{
                inputPath: string;
                pageMetadataPath: string;
            }>;
        }> = [];
        const renderPage = vi.fn(async (_paths, _log, _pageNumber, _source, outputPath) => {
            // Keep page 2 in flight when the first-page prime starts analysis.
            if (_pageNumber === 2) {
                await secondRasterAllowed.promise;
            }
            await writeFile(outputPath, png);
        });
        const retention: IScanCleanupDetectionRetention<{id: string}> = {
            openDocument: vi.fn(async () => ({id: 'document'})),
            pageCount: vi.fn(async () => pageCount),
            pageSizeStore: vi.fn(async () =>
                createArrayBackedPdfPageSizeStore(
                    Array.from({length: pageCount}, (_, index) => ({
                        pageNumber: index + 1,
                        xPoints: 0,
                        yPoints: 0,
                        widthPoints: 72,
                        heightPoints: 72,
                        rotation: 0,
                    })),
                ),
            ),
            rasterPages: vi.fn(async () => rasterSource(false)),
            retainedPaths: vi.fn(async () => new Map()),
            rasterScratchPath: vi.fn(async (_document, pageNumber) => join(tempDir, `analysis-${String(pageNumber)}.part.png`)),
            stagedRasterPath: vi.fn(async (_document, pageNumber) => join(tempDir, `analysis-${String(pageNumber)}.png`)),
            // Publication is a rename, exactly as production retention does it:
            // the sidecar only ever sees a complete raster at the input path.
            retain: vi.fn(async (input) => {
                const path = join(tempDir, `analysis-${String(input.pageNumber)}.png`);
                await rename(input.scratchPath, path);
                return {
                    dpi: input.dpi,
                    height: input.height,
                    pageNumber: input.pageNumber,
                    path,
                    sizeBytes: input.sizeBytes,
                    width: input.width,
                };
            }),
            releaseRaster: vi.fn(async (_document, pageNumber) => {
                await rm(join(tempDir, `analysis-${String(pageNumber)}.png`), {force: true});
            }),
            release: vi.fn(async () => undefined),
        };
        const result = await runScanCleanupDetection(
            createRequest(),
            new AbortController().signal,
            retention,
            {
                fileSystem,
                getAvailableScratchBytes: vi.fn(async () => availableScratchBytes),
                getTempDir: () => tempDir,
                getPdftoppmBinary: () => 'pdftoppm',
                resolveBinary: () => 'evb-scan-cleanup',
                renderPage,
                renderPagePpm: vi.fn(),
                runSidecar: vi.fn(async (_binary, manifestPath, _signal, _log, onProgress, sidecarOptions) => {
                    const manifest = JSON.parse(await readFile(manifestPath, 'utf8')) as (typeof manifests)[number];
                    manifests.push(manifest);
                    sidecarRoots.push(sidecarOptions?.allowedPathRoot);
                    await Promise.all(
                        manifest.pages.map((page) =>
                            writeFile(
                                page.pageMetadataPath,
                                JSON.stringify({
                                    layoutClassification: 'single-uncut-page',
                                    cutterXPx: null,
                                    rotationDegrees: 0,
                                    canvasScope: 'page',
                                    excluded: false,
                                    blankOutputsSkipped: 0,
                                    outputCount: 0,
                                }),
                            ),
                        ),
                    );
                    secondRasterAllowed.resolve(undefined);
                    // This case asserts a fully rasterized Analyze frame. Native
                    // startup alone only guarantees the first input is ready.
                    await rastersReady.promise;
                    for (const page of manifest.pages) {
                        expect(await readFile(page.inputPath)).toEqual(png);
                    }
                    for (const [index] of manifest.pages.entries()) {
                        await onProgress({
                            stage: 'page-analyzed',
                            completedPages: index,
                            totalPages: pageCount,
                            pageNumber: index + 1,
                            classification: 'single-uncut-page',
                            confidence: 0.9,
                        });
                        await onProgress({
                            stage: 'page-complete',
                            completedPages: index + 1,
                            totalPages: pageCount,
                            pageNumber: index + 1,
                            classification: 'single-uncut-page',
                            confidence: 0.9,
                        });
                    }
                }),
            },
            {rasterConcurrency: 2},
            publish,
        );

        resultStores.push(result.resultStore);
        expect(result.results).toHaveLength(pageCount);
        expect(manifests).toHaveLength(1);
        expect(manifests[0]!.pages.every((page) => page.inputPath.endsWith('.png'))).toBe(true);
        // The Analyze manifest and the native invocation that consumes it are
        // constrained to the same injected temp root.
        expect(sidecarRoots).toEqual([tempDir]);
        expect(
            manifests[0]!.pages
                .flatMap((page) => [page.inputPath, page.pageMetadataPath])
                .filter((path) => !isPathWithinRoot(path, tempDir)),
        ).toEqual([]);
        expect(renderPage).toHaveBeenCalledTimes(pageCount);
        expect(retention.release).toHaveBeenCalledOnce();
        expect(publish.mock.calls.map(([, progress]) => progress).filter((progress) => progress.stage === 'detecting')).toEqual([
            {
                stage: 'detecting',
                completedUnits: 0,
                totalUnits: 2,
                percent: 0,
                rasterizedUnits: 2,
                recheckedUnits: 0,
                completedPageNumbers: [1],
                completedPageNumbersTruncated: true,
            },
            {
                stage: 'detecting',
                completedUnits: 1,
                totalUnits: 2,
                percent: 50,
                rasterizedUnits: 2,
                recheckedUnits: 0,
                completedPageNumbers: [1],
            },
            {
                stage: 'detecting',
                completedUnits: 1,
                totalUnits: 2,
                percent: 50,
                rasterizedUnits: 2,
                recheckedUnits: 0,
                completedPageNumbers: [1, 2],
                completedPageNumbersTruncated: true,
            },
            {
                stage: 'detecting',
                completedUnits: 2,
                totalUnits: 2,
                percent: 100,
                rasterizedUnits: 2,
                recheckedUnits: 0,
                completedPageNumbers: [1, 2],
            },
        ]);
    });

    it('classifies malformed native page metadata as a native protocol failure', async () => {
        const tempDir = await mkdtemp(join(tmpdir(), 'scan-cleanup-detection-test-'));
        dirs.push(tempDir);
        const retention: IScanCleanupDetectionRetention<{id: string}> = {
            openDocument: vi.fn(async () => ({id: 'document'})),
            pageCount: vi.fn(async () => 1),
            pageSizeStore: vi.fn(async () =>
                createArrayBackedPdfPageSizeStore([
                    {
                        pageNumber: 1,
                        xPoints: 0,
                        yPoints: 0,
                        widthPoints: 100,
                        heightPoints: 200,
                        rotation: 0,
                    },
                ]),
            ),
            rasterPages: vi.fn(async () => rasterSource(true)),
            retainedPaths: vi.fn(
                async () =>
                    new Map([
                        [
                            1,
                            {
                                dpi: 150,
                                height: 200,
                                pageNumber: 1,
                                path: join(tempDir, 'retained.png'),
                                sizeBytes: 100,
                                width: 100,
                            },
                        ],
                    ]),
            ),
            rasterScratchPath: vi.fn(async () => join(tempDir, 'unexpected.png')),
            stagedRasterPath: vi.fn(async (_document, pageNumber, dpi) => join(tempDir, `staged-${String(pageNumber)}-${String(dpi)}.png`)),
            releaseRaster: vi.fn(async () => undefined),
            retain: vi.fn(),
            release: vi.fn(async () => undefined),
        };
        const request: IScanCleanupDetectionRequest = {
            ownerId: 'owner',
            sourcePdfPath: '/tmp/input.pdf',
            documentRevision: 'revision',
            options: {
                preserveOriginalQuality: false,
                layoutMode: 'auto',
                outputMode: 'auto',
                readingOrder: 'ltr',
                thickness: 0,
                crop: true,
                matchPageSize: false,
                pageAlignment: 'top-center',
                marginsMm: {
                    leftMm: 0,
                    topMm: 0,
                    rightMm: 0,
                    bottomMm: 0,
                },
                skipBlankPages: false,
                pageOverrides: {},
            },
        };

        await expect(
            runScanCleanupDetection(
                request,
                new AbortController().signal,
                retention,
                {
                    getTempDir: () => tempDir,
                    getPdftoppmBinary: () => 'pdftoppm',
                    resolveBinary: () => 'evb-scan-cleanup',
                    renderPage: vi.fn(),
                    renderPagePpm: vi.fn(),
                    runSidecar: vi.fn(async (_binary, manifestPath, _signal, _log, onProgress) => {
                        const manifest = JSON.parse(await readFile(manifestPath, 'utf8')) as {pages: Array<{pageMetadataPath: string}>};
                        await writeFile(
                            manifest.pages[0]!.pageMetadataPath,
                            JSON.stringify({
                                layoutClassification: 42,
                                cutterXPx: null,
                                rotationDegrees: 0,
                                canvasScope: 'page',
                                excluded: false,
                                blankOutputsSkipped: 0,
                                outputCount: 0,
                            }),
                        );
                        await onProgress({
                            stage: 'page-analyzed',
                            completedPages: 1,
                            totalPages: 1,
                            pageNumber: 1,
                            classification: 'single-uncut-page',
                            confidence: 0.9,
                        });
                    }),
                },
                {rasterConcurrency: 1},
                () => undefined,
            ),
        ).rejects.toMatchObject({
            code: 'native-failure',
            artifact: 'page metadata',
        });

        expect(retention.release).toHaveBeenCalledOnce();
    });

    it('retains native split diagnostics through detection, IPC decoding, and compact evidence', async () => {
        const tempDir = await mkdtemp(join(tmpdir(), 'scan-cleanup-detection-test-'));
        dirs.push(tempDir);
        const diagnostics = splitDiagnostics();
        const nativeMetadata = {
            layoutClassification: 'two-page-spread' as const,
            layoutConfidence: 0.71,
            cutterXPx: 100,
            rotationDegrees: 0 as const,
            canvasScope: 'page' as const,
            excluded: false,
            blankOutputsSkipped: 0,
            outputCount: 2,
            outputs: [
                {
                    half: 'left' as const,
                    sourceRegion: {
                        xPx: 0,
                        yPx: 0,
                        widthPx: 100,
                        heightPx: 120,
                    },
                    cropRect: {
                        xPx: 0,
                        yPx: 0,
                        widthPx: 100,
                        heightPx: 120,
                    },
                    inputWidthPx: 200,
                    inputHeightPx: 120,
                },
                {
                    half: 'right' as const,
                    sourceRegion: {
                        xPx: 100,
                        yPx: 0,
                        widthPx: 100,
                        heightPx: 120,
                    },
                    cropRect: {
                        xPx: 0,
                        yPx: 0,
                        widthPx: 100,
                        heightPx: 120,
                    },
                    inputWidthPx: 200,
                    inputHeightPx: 120,
                },
            ],
            splitDiagnostics: diagnostics,
        };
        expect(decodeNativeScanCleanupPageMetadata(nativeMetadata).splitDiagnostics).toEqual(diagnostics);
        expect(() =>
            decodeNativeScanCleanupPageMetadata({
                ...nativeMetadata,
                splitDiagnostics: {
                    ...diagnostics,
                    sparseGutterCoverage: 'complete',
                },
            }),
        ).toThrow('splitDiagnostics.sparseGutterCoverage must be finite');

        const retention: IScanCleanupDetectionRetention<{id: string}> = {
            openDocument: vi.fn(async () => ({id: 'document'})),
            pageCount: vi.fn(async () => 1),
            pageSizeStore: vi.fn(async () =>
                createArrayBackedPdfPageSizeStore([
                    {
                        pageNumber: 1,
                        xPoints: 0,
                        yPoints: 0,
                        widthPoints: 200,
                        heightPoints: 120,
                        rotation: 0,
                    },
                ]),
            ),
            rasterPages: vi.fn(async () => rasterSource(true)),
            retainedPaths: vi.fn(
                async () =>
                    new Map([
                        [
                            1,
                            {
                                dpi: 150,
                                height: 120,
                                pageNumber: 1,
                                path: join(tempDir, 'retained.png'),
                                sizeBytes: 100,
                                width: 200,
                            },
                        ],
                    ]),
            ),
            rasterScratchPath: vi.fn(async () => join(tempDir, 'unexpected.png')),
            stagedRasterPath: vi.fn(async (_document, pageNumber, dpi) => join(tempDir, `staged-${String(pageNumber)}-${String(dpi)}.png`)),
            releaseRaster: vi.fn(async () => undefined),
            retain: vi.fn(),
            release: vi.fn(async () => undefined),
        };
        const detection = await runScanCleanupDetection(
            createRequest(),
            new AbortController().signal,
            retention,
            {
                getTempDir: () => tempDir,
                getPdftoppmBinary: () => 'pdftoppm',
                resolveBinary: () => 'evb-scan-cleanup',
                renderPage: vi.fn(),
                renderPagePpm: vi.fn(),
                runSidecar: vi.fn(async (_binary, manifestPath, _signal, _log, onProgress) => {
                    const manifest = JSON.parse(await readFile(manifestPath, 'utf8')) as {pages: Array<{pageMetadataPath: string}>};
                    await writeFile(manifest.pages[0]!.pageMetadataPath, JSON.stringify(nativeMetadata));
                    await onProgress({
                        stage: 'page-complete',
                        completedPages: 1,
                        totalPages: 1,
                        pageNumber: 1,
                        classification: 'two-page-spread',
                        confidence: 0.71,
                        cutterXPx: 100,
                        tier1Verdict: 'single-uncut-page',
                        reconciled: true,
                        clusterAgreement: 0.94,
                    });
                }),
            },
            {rasterConcurrency: 1},
            () => undefined,
        );
        resultStores.push(detection.resultStore);
        expect(detection.results[0]!.splitDiagnostics).toEqual(diagnostics);

        expect(compactScanCleanupDetectionVerdicts(detection.results)[0]!.splitDiagnostics).toEqual(diagnostics);
    });

    it('refuses only when not even one page raster fits, with the figures to act on', async () => {
        const tempDir = await mkdtemp(join(tmpdir(), 'scan-cleanup-detection-test-'));
        dirs.push(tempDir);
        const pageCount = 30;
        const renderPage = vi.fn();
        const retention: IScanCleanupDetectionRetention<{id: string}> = {
            openDocument: vi.fn(async () => ({id: 'document'})),
            pageCount: vi.fn(async () => pageCount),
            pageSizeStore: vi.fn(async () =>
                createArrayBackedPdfPageSizeStore(
                    Array.from({length: pageCount}, (_, index) => ({
                        pageNumber: index + 1,
                        xPoints: 0,
                        yPoints: 0,
                        // 3,000 × 3,000 at 150 DPI. One byte of free scratch cannot
                        // hold a single one of them, which is the only condition left
                        // that refuses a document outright.
                        widthPoints: 1_440,
                        heightPoints: 1_440,
                        rotation: 0,
                    })),
                ),
            ),
            rasterPages: vi.fn(async () => rasterSource(false)),
            retainedPaths: vi.fn(async () => new Map()),
            rasterScratchPath: vi.fn(async () => join(tempDir, 'unexpected.png')),
            stagedRasterPath: vi.fn(async (_document, pageNumber, dpi) => join(tempDir, `staged-${String(pageNumber)}-${String(dpi)}.png`)),
            releaseRaster: vi.fn(async () => undefined),
            retain: vi.fn(),
            release: vi.fn(async () => undefined),
        };
        await expect(
            runScanCleanupDetection(
                createRequest(),
                new AbortController().signal,
                retention,
                {
                    getTempDir: () => tempDir,
                    fileSystem,
                    getAvailableScratchBytes: vi.fn(async () => 1),
                    getPdftoppmBinary: () => 'pdftoppm',
                    resolveBinary: () => 'evb-scan-cleanup',
                    renderPage,
                    renderPagePpm: vi.fn(),
                    runSidecar: vi.fn(),
                },
                {rasterConcurrency: 2},
                () => undefined,
            ),
        ).rejects.toMatchObject({
            code: 'insufficient-scratch',
            availableBytes: 1,
            // One 3,000 × 3,000 page costs a producer copy and a native copy.
            // Below the 512-MiB floor the binding constraint is the reserve
            // the run refuses to spend, so that is what the figure asks for.
            requiredBytes: 2 * (3_000 * 3_000 * 3 + Math.ceil(3_000 * 3_000 * 3 * 0.01)) + 512 * MIB,
        });

        expect(renderPage).not.toHaveBeenCalled();
        expect(retention.retain).not.toHaveBeenCalled();
        expect(retention.release).toHaveBeenCalledOnce();
    });

    it('never charges an already-retained raster to the staged window', async () => {
        const tempDir = await mkdtemp(join(tmpdir(), 'scan-cleanup-detection-test-'));
        dirs.push(tempDir);
        const retainedPath = join(tempDir, 'retained-page-1.png');
        await writeFile(retainedPath, PNG_1X1);
        const retainedRaster = {
            dpi: 150,
            height: 1_000,
            pageNumber: 1,
            path: retainedPath,
            sizeBytes: 6 * MIB,
            width: 1_000,
        };
        const stagedPath = (pageNumber: number) => join(tempDir, `staged-${String(pageNumber)}.png`);
        const renderPage = vi.fn(async (_paths, _log, _pageNumber, _source, outputPath: string) => {
            await writeFile(outputPath, PNG_1X1);
        });
        const retention: IScanCleanupDetectionRetention<{id: string}> = {
            openDocument: vi.fn(async () => ({id: 'document'})),
            pageCount: vi.fn(async () => 2),
            pageSizeStore: vi.fn(async () =>
                createArrayBackedPdfPageSizeStore(
                    Array.from({length: 2}, (_, index) => ({
                        pageNumber: index + 1,
                        xPoints: 0,
                        yPoints: 0,
                        // 1,000 × 1,000 pixels at the 150-DPI detection ceiling.
                        widthPoints: 480,
                        heightPoints: 480,
                        rotation: 0,
                    })),
                ),
            ),
            rasterPages: vi.fn(async () => rasterSource(false)),
            retainedPaths: vi.fn(async () => new Map([[1, retainedRaster]])),
            rasterScratchPath: vi.fn(async (_document, pageNumber) => `${stagedPath(pageNumber)}.part`),
            stagedRasterPath: vi.fn(async (_document, pageNumber) => stagedPath(pageNumber)),
            retain: vi.fn(async (input) => {
                await rename(input.scratchPath, stagedPath(input.pageNumber));
                return {
                    dpi: input.dpi,
                    height: input.height,
                    pageNumber: input.pageNumber,
                    path: stagedPath(input.pageNumber),
                    sizeBytes: input.sizeBytes,
                    width: input.width,
                };
            }),
            releaseRaster: vi.fn(async (_document, pageNumber) => {
                await rm(stagedPath(pageNumber), {force: true});
            }),
            release: vi.fn(async () => undefined),
        };
        const sidecar = createStagedSidecar();

        const detection = await runScanCleanupDetection(
            createRequest(),
            new AbortController().signal,
            retention,
            {
                getTempDir: () => tempDir,
                // 520 MiB free leaves an 8-MiB budget after the reserve. One
                // staged page and its native copy fit; the retained page was
                // already on disk when that space was measured, so charging it
                // again would refuse a document that fits.
                fileSystem,
                getAvailableScratchBytes: vi.fn(async () => 520 * MIB),
                getPdftoppmBinary: () => 'pdftoppm',
                resolveBinary: () => 'evb-scan-cleanup',
                renderPage,
                renderPagePpm: vi.fn(),
                runSidecar: sidecar.runSidecar,
            },
            {rasterConcurrency: 2},
            () => undefined,
        );

        resultStores.push(detection.resultStore);
        expect(detection.results.map((result) => result.pageNumber)).toEqual([1, 2]);
        // Page 1 is read straight from the cache entry and never re-rendered;
        // only page 2 occupies the one-page window.
        expect(renderPage).toHaveBeenCalledOnce();
        expect(retention.releaseRaster).not.toHaveBeenCalledWith(expect.anything(), 1, expect.anything());
        expect(sidecar.leaseHistory.filter((entry) => entry.event === 'acquired').map((entry) => entry.pageNumber)).toEqual([1, 2]);
        expect(retention.release).toHaveBeenCalledOnce();
    });

    it('rerenders when a retained raster claim is rejected', async () => {
        const tempDir = await mkdtemp(join(tmpdir(), 'scan-cleanup-detection-claim-test-'));
        dirs.push(tempDir);
        const retainedPath = join(tempDir, 'retained-page-1.png');
        const renderedPath = join(tempDir, 'staged-page-1.png');
        await writeFile(retainedPath, PNG_1X1);
        const manifestInputs: string[] = [];
        const renderPage = vi.fn(async (_paths, _log, _pageNumber, _source, outputPath: string) => {
            await writeFile(outputPath, PNG_1X1);
        });
        const claimRaster = vi.fn(() => false);
        const releaseRaster = vi.fn(async () => {
            await rm(renderedPath, {force: true});
        });
        const retention: IScanCleanupDetectionRetention<{id: string}> = {
            openDocument: vi.fn(async () => ({id: 'document'})),
            pageCount: vi.fn(async () => 1),
            pageSizeStore: vi.fn(async () =>
                createArrayBackedPdfPageSizeStore([
                    {
                        pageNumber: 1,
                        xPoints: 0,
                        yPoints: 0,
                        widthPoints: 72,
                        heightPoints: 72,
                        rotation: 0,
                    },
                ]),
            ),
            rasterPages: vi.fn(async () => rasterSource(false)),
            retainedPaths: vi.fn(
                async () =>
                    new Map([
                        [
                            1,
                            {
                                dpi: 150,
                                height: 1,
                                pageNumber: 1,
                                path: retainedPath,
                                sizeBytes: PNG_1X1.byteLength,
                                width: 1,
                            },
                        ],
                    ]),
            ),
            claimRaster,
            rasterScratchPath: vi.fn(async () => `${renderedPath}.part`),
            stagedRasterPath: vi.fn(async () => renderedPath),
            retain: vi.fn(async (input) => {
                await rename(input.scratchPath, renderedPath);
                return {
                    dpi: input.dpi,
                    height: input.height,
                    pageNumber: input.pageNumber,
                    path: renderedPath,
                    sizeBytes: input.sizeBytes,
                    width: input.width,
                };
            }),
            releaseRaster,
            release: vi.fn(async () => {
                await rm(retainedPath, {force: true});
                await rm(renderedPath, {force: true});
            }),
        };
        const sidecar = createStagedSidecar({
            onManifest: (manifest) => {
                manifestInputs.push(...manifest.pages.map((page) => page.inputPath));
            },
        });

        const detection = await runScanCleanupDetection(
            createRequest(),
            new AbortController().signal,
            retention,
            {
                getTempDir: () => tempDir,
                getPdftoppmBinary: () => 'pdftoppm',
                resolveBinary: () => 'evb-scan-cleanup',
                renderPage,
                renderPagePpm: vi.fn(),
                runSidecar: sidecar.runSidecar,
            },
            {rasterConcurrency: 1},
            () => undefined,
        );
        resultStores.push(detection.resultStore);

        expect(claimRaster).toHaveBeenCalledWith({id: 'document'}, 1, 150);
        expect(renderPage).toHaveBeenCalledOnce();
        expect(manifestInputs).toEqual([renderedPath]);
        expect(manifestInputs).not.toContain(retainedPath);
        await detection.resultStore.close();
        expect(retention.release).toHaveBeenCalledOnce();
        await expect(stat(renderedPath)).rejects.toMatchObject({code: 'ENOENT'});
        await expect(stat(retainedPath)).rejects.toMatchObject({code: 'ENOENT'});
    });

    // A scan stored at one pixel per point declares a page over a metre tall.
    // At a fixed 150 DPI its 2912x4368 image became 6067x9100 interpolated
    // pixels: 4.3x the rendering and analysis work, and over the cap preview
    // later reads the same retained raster with.
    it('analyzes a coarse scan on its own pixel grid', async () => {
        const tempDir = await mkdtemp(join(tmpdir(), 'scan-cleanup-detection-plane-test-'));
        dirs.push(tempDir);
        const renderedPath = join(tempDir, 'staged-page-1.png');
        const renderDpis: number[] = [];
        const nativeOptions: Array<{
            dpi: number;
            sourceDpi: number | null | undefined;
        }> = [];
        const hostMemory: Array<number | null | undefined> = [];
        const retain = vi.fn(async (input: IScanCleanupRetainedRasterInput<{id: string}>) => {
            await rename(input.scratchPath, renderedPath);
            return {
                dpi: input.dpi,
                height: input.height,
                pageNumber: input.pageNumber,
                path: renderedPath,
                sizeBytes: input.sizeBytes,
                width: input.width,
            };
        });
        const retention: IScanCleanupDetectionRetention<{id: string}> = {
            openDocument: vi.fn(async () => ({id: 'document'})),
            pageCount: vi.fn(async () => 1),
            pageSizeStore: vi.fn(async () =>
                createArrayBackedPdfPageSizeStore([
                    {
                        pageNumber: 1,
                        xPoints: 0,
                        yPoints: 0,
                        widthPoints: 2912,
                        heightPoints: 4368,
                        rotation: 0,
                        dominantImageWidthPx: 2912,
                        dominantImageHeightPx: 4368,
                        dominantImageWidthPoints: 2912,
                        dominantImageHeightPoints: 4368,
                    },
                ]),
            ),
            rasterPages: vi.fn(async () => ({
                detected: true,
                documentDpi: 72,
                getPageRaster: () => ({
                    dpi: 72,
                    width: 2912,
                    height: 4368,
                }),
            })),
            retainedPaths: vi.fn(async () => new Map()),
            rasterScratchPath: vi.fn(async () => `${renderedPath}.part`),
            stagedRasterPath: vi.fn(async () => renderedPath),
            retain,
            releaseRaster: vi.fn(async () => undefined),
            release: vi.fn(async () => {
                await rm(renderedPath, {force: true});
            }),
        };
        const sidecar = createStagedSidecar({
            onManifest: (manifest) => {
                hostMemory.push(manifest.hostMemoryBytes);
                nativeOptions.push(
                    ...manifest.pages.map((page) => ({
                        dpi: page.options.dpi,
                        sourceDpi: page.options.sourceDpi,
                    })),
                );
            },
        });

        const detection = await runScanCleanupDetection(
            createRequest(),
            new AbortController().signal,
            retention,
            {
                getTempDir: () => tempDir,
                getPdftoppmBinary: () => 'pdftoppm',
                resolveBinary: () => 'evb-scan-cleanup',
                renderPage: vi.fn(async (_paths, _log, _pageNumber, _source, outputPath: string, dpi: number) => {
                    renderDpis.push(dpi);
                    await writeFile(outputPath, PNG_1X1);
                }),
                renderPagePpm: vi.fn(),
                runSidecar: sidecar.runSidecar,
            },
            {
                rasterConcurrency: 1,
                rasterMaxPixels: 160_000_000,
                totalRamBytes: 36 * 1024 * MIB,
            },
            () => undefined,
        );
        resultStores.push(detection.resultStore);

        expect(renderDpis).toEqual([72]);
        // Native sizes its page workers from host memory; without it, it
        // assumes a 4 GiB machine and analyzes one page at a time.
        expect(hostMemory).toEqual([36 * 1024 * MIB]);
        expect(nativeOptions).toEqual([
            {
                dpi: 72,
                sourceDpi: 72,
            },
        ]);
        expect(retain).toHaveBeenCalledWith(expect.objectContaining({dpi: 72}));
        await detection.resultStore.close();
    });

    it('rejects retained page geometry that is not in document order', async () => {
        const tempDir = await mkdtemp(join(tmpdir(), 'scan-cleanup-detection-test-'));
        dirs.push(tempDir);
        const renderPage = vi.fn();
        const outOfOrderPages = [3, 1, 2].map((pageNumber) => ({
            pageNumber,
            xPoints: 0,
            yPoints: 0,
            widthPoints: 480,
            heightPoints: 480,
            rotation: 0,
        }));
        const pageSizeStore: IPdfPageSizeStore = {
            pageCount: 3,
            getPage: vi.fn(async (pageNumber) => outOfOrderPages[pageNumber - 1]!),
            readRange: vi.fn(async () => outOfOrderPages),
            forEachChunk: vi.fn(async (onChunk) =>
                onChunk({
                    pageCount: 3,
                    chunkIndex: 0,
                    firstPageNumber: 1,
                    offset: 0,
                    byteLength: 0,
                    pages: outOfOrderPages,
                }),
            ),
            close: vi.fn(async () => undefined),
        };
        const retention: IScanCleanupDetectionRetention<{id: string}> = {
            openDocument: vi.fn(async () => ({id: 'document'})),
            pageCount: vi.fn(async () => 3),
            // Full-length geometry for the same document, in the wrong order:
            // detection reads a native page number as a source page number, so
            // page 2 would be classified against page 3's paper.
            pageSizeStore: vi.fn(async () => pageSizeStore),
            rasterPages: vi.fn(async () => rasterSource(false)),
            retainedPaths: vi.fn(async () => new Map()),
            rasterScratchPath: vi.fn(async () => join(tempDir, 'unexpected.png')),
            stagedRasterPath: vi.fn(async (_document, pageNumber, dpi) => join(tempDir, `staged-${String(pageNumber)}-${String(dpi)}.png`)),
            releaseRaster: vi.fn(async () => undefined),
            retain: vi.fn(),
            release: vi.fn(async () => undefined),
        };

        await expect(
            runScanCleanupDetection(
                createRequest(),
                new AbortController().signal,
                retention,
                {
                    getTempDir: () => tempDir,
                    fileSystem,
                    getAvailableScratchBytes: vi.fn(async () => null),
                    getPdftoppmBinary: () => 'pdftoppm',
                    resolveBinary: () => 'evb-scan-cleanup',
                    renderPage,
                    renderPagePpm: vi.fn(),
                    runSidecar: vi.fn(),
                },
                {rasterConcurrency: 2},
                () => undefined,
            ),
        ).rejects.toThrow('Scan cleanup page-size store returned page 3 where page 1 was expected');

        expect(retention.rasterPages).not.toHaveBeenCalled();
        expect(renderPage).not.toHaveBeenCalled();
        expect(retention.retain).not.toHaveBeenCalled();
        expect(retention.release).toHaveBeenCalledOnce();
    });

    it.each([false, true])('retries suspicious single pages with MediaBox (source overrides: %s)', async (withOverrides) => {
        const tempDir = await mkdtemp(join(tmpdir(), 'scan-cleanup-mediabox-retry-test-'));
        dirs.push(tempDir);
        const renderBoxes: Array<{renderBox: unknown; hasCrop: boolean}> = [];
        const renderPage = vi.fn(async (...args: unknown[]) => {
            renderBoxes.push({
                renderBox: args[10],
                hasCrop: args[8] !== undefined,
            });
            await writeFile(String(args[4]), PNG_1X1);
        });
        const pageSizes = [
            [1, 358.8, 425.6],
            [2, 616.7, 452.8],
            [3, 702.1, 493.2],
        ].map(([pageNumber, widthPoints, heightPoints]) => ({
            pageNumber: pageNumber!,
            xPoints: 0,
            yPoints: 0,
            widthPoints: widthPoints!,
            heightPoints: heightPoints!,
            rotation: 0,
            mediaXPoints: 0,
            mediaYPoints: 0,
            mediaWidthPoints: 841.89,
            mediaHeightPoints: 633.89,
        }));
        if (withOverrides) {
            // Page 1 keeps no wider view, and its authored rotation must not
            // reach page 2's alternate options.
            pageSizes[0]!.mediaWidthPoints = pageSizes[0]!.widthPoints;
            pageSizes[0]!.mediaHeightPoints = pageSizes[0]!.heightPoints;
        }
        const retryPages: IRetryManifest['pages'] = [];
        const retention: IScanCleanupDetectionRetention<{id: string}> = {
            openDocument: vi.fn(async () => ({id: 'document'})),
            pageCount: vi.fn(async () => pageSizes.length),
            pageSizeStore: vi.fn(async () => createArrayBackedPdfPageSizeStore(pageSizes)),
            rasterPages: vi.fn(async () => rasterSource(false)),
            retainedPaths: vi.fn(async () => new Map()),
            rasterScratchPath: vi.fn(async (_document, pageNumber) => join(tempDir, `scratch-${String(pageNumber)}.png`)),
            stagedRasterPath: vi.fn(async (_document, pageNumber) => join(tempDir, `staged-${String(pageNumber)}.png`)),
            retain: vi.fn(async (input) => {
                await rename(input.scratchPath, join(tempDir, `staged-${String(input.pageNumber)}.png`));
                return {
                    dpi: input.dpi,
                    height: input.height,
                    pageNumber: input.pageNumber,
                    path: join(tempDir, `staged-${String(input.pageNumber)}.png`),
                    sizeBytes: input.sizeBytes,
                    width: input.width,
                };
            }),
            releaseRaster: vi.fn(async () => undefined),
            release: vi.fn(async () => undefined),
        };
        // The engine asks for the MediaBox view of every page that has one and
        // accepts it where the owner published a raster.
        const runSidecar = vi.fn(
            async (
                _binary: string,
                manifestPath: string,
                _signal: AbortSignal,
                _log: unknown,
                onProgress: (progress: TNativeScanCleanupProgressV3) => void | Promise<void>,
            ) => {
                const manifest = JSON.parse(await readFile(manifestPath, 'utf8')) as IRetryManifest;
                retryPages.push(...manifest.pages.filter((page) => page.alternateView != null));
                for (const [index, page] of manifest.pages.entries()) {
                    const pageNumber = requirePageNumber(index + 1);
                    let accepted = false;
                    if (page.alternateInputPath != null) {
                        await onProgress({
                            stage: 'page-input-required',
                            completedPages: 0,
                            totalPages: manifest.pages.length,
                            pageNumber,
                            alternateView: true,
                        });
                        await vi.waitFor(async () => {
                            accepted = (await stat(page.alternateInputPath!)).size > 0;
                        });
                        await onProgress({
                            stage: 'page-input-released',
                            completedPages: 0,
                            totalPages: manifest.pages.length,
                            pageNumber,
                            alternateView: true,
                        });
                    }
                    const diagnostics = splitDiagnostics();
                    diagnostics.decisionX = 0.5;
                    await writeFile(
                        page.pageMetadataPath,
                        JSON.stringify({
                            layoutClassification: accepted ? 'two-page-spread' : 'single-uncut-page',
                            layoutConfidence: accepted ? 0.9 : 0.5,
                            cutterXPx: accepted ? 0.5 : null,
                            rotationDegrees: 0,
                            canvasScope: 'page',
                            excluded: false,
                            blankOutputsSkipped: 0,
                            outputCount: 0,
                            splitDiagnostics: diagnostics,
                            ...(accepted ? {alternateView: true} : {}),
                        }),
                    );
                    await onProgress({
                        stage: 'page-complete',
                        completedPages: index + 1,
                        totalPages: manifest.pages.length,
                        pageNumber,
                        classification: accepted ? 'two-page-spread' : 'single-uncut-page',
                        confidence: accepted ? 0.9 : 0.5,
                        ...(accepted ? {cutterXPx: 0.5} : {}),
                        tier1Verdict: accepted ? 'two-page-spread' : 'single-uncut-page',
                        reconciled: false,
                    });
                }
            },
        );

        const request = createRequest();
        if (withOverrides) {
            request.options.pageOverrides = {
                '1': {
                    rotationDegrees: 90,
                    layoutOverride: 'auto',
                    excluded: false,
                    manualSplit: null,
                },
                '2': {
                    rotationDegrees: 0,
                    layoutOverride: 'auto',
                    excluded: false,
                    manualSplit: null,
                },
            };
        }
        const detection = await runScanCleanupDetection(
            request,
            new AbortController().signal,
            retention,
            {
                fileSystem,
                getAvailableScratchBytes: vi.fn(async () => 4 * 1024 * 1024 * 1024),
                getTempDir: () => tempDir,
                getPdftoppmBinary: () => 'pdftoppm',
                resolveBinary: () => 'evb-scan-cleanup',
                renderPage,
                renderPagePpm: vi.fn(),
                runSidecar,
            },
            {rasterConcurrency: 3},
            () => undefined,
        );

        resultStores.push(detection.resultStore);
        if (withOverrides) {
            // Page 1 has no wider view; page 2's alternate options are its own.
            expect(retryPages).toMatchObject([
                {
                    sourcePageIndex: 1,
                    alternateView: {options: {rotationDegrees: 0}},
                },
                {sourcePageIndex: 2},
            ]);
            expect(detection.results[1]?.sourcePageMetadata?.renderBox).toBe('mediabox');
            return;
        }
        expect(runSidecar).toHaveBeenCalledOnce();
        expect(renderBoxes).toEqual([
            {renderBox: 'mediabox', hasCrop: true},
            {renderBox: 'mediabox', hasCrop: true},
            {renderBox: 'mediabox', hasCrop: true},
            {renderBox: 'mediabox', hasCrop: false},
            {renderBox: 'mediabox', hasCrop: false},
            {renderBox: 'mediabox', hasCrop: false},
        ]);
        expect(detection.results.map((result) => result.classification)).toEqual(['two-page-spread', 'two-page-spread', 'two-page-spread']);
        expect(detection.results.map((result) => result.sourcePageMetadata?.renderBox)).toEqual(['mediabox', 'mediabox', 'mediabox']);
    });

    it('batches contiguous same-DPI runs when pre-staging under serializeStages instead of spawning one pdftoppm per page', async () => {
        const tempDir = await mkdtemp(join(tmpdir(), 'scan-cleanup-serialize-batch-'));
        dirs.push(tempDir);
        const retainedPage4Path = join(tempDir, 'page-4-150.png');
        await writeFile(retainedPage4Path, PNG_1X1);

        // Pages 1-6 are standard A4 (150 DPI); pages 7-8 are oversized sheets whose
        // analysis DPI is capped below 150 DPI so splitContiguousPageRuns splits by DPI.
        const pageSizes = [1, 2, 3, 4, 5, 6, 7, 8].map((pageNumber) => ({
            pageNumber,
            xPoints: 0,
            yPoints: 0,
            widthPoints: pageNumber >= 7 ? 4_800 : 595,
            heightPoints: pageNumber >= 7 ? 4_800 : 842,
            rotation: 0,
        }));
        const stagedPath = (pageNumber: number, dpi: number) => join(tempDir, `page-${String(pageNumber)}-${String(dpi)}.png`);
        const retention: IScanCleanupDetectionRetention<{id: string}> = {
            openDocument: vi.fn(async () => ({id: 'doc'})),
            pageCount: vi.fn(async () => pageSizes.length),
            pageSizeStore: vi.fn(async () => createArrayBackedPdfPageSizeStore(pageSizes)),
            rasterPages: vi.fn(async () => rasterSource(false)),
            retainedPaths: vi.fn(async (_doc, pageNumbers, dpi) => {
                const map = new Map();
                if (dpi === 150 && pageNumbers.includes(4)) {
                    map.set(4, {dpi: 150, height: 1, pageNumber: 4, path: retainedPage4Path, sizeBytes: PNG_1X1.length, width: 1});
                }
                return map;
            }),
            rasterScratchPath: vi.fn(async (_doc, pageNumber, dpi) => `${stagedPath(pageNumber, dpi)}.part`),
            stagedRasterPath: vi.fn(async (_doc, pageNumber, dpi) => stagedPath(pageNumber, dpi)),
            retain: vi.fn(async (input: IScanCleanupRetainedRasterInput<{id: string}>) => {
                const path = stagedPath(input.pageNumber, input.dpi);
                await rename(input.scratchPath, path);
                return {
                    dpi: input.dpi,
                    height: input.height,
                    pageNumber: input.pageNumber,
                    path,
                    sizeBytes: input.sizeBytes,
                    width: input.width,
                };
            }),
            releaseRaster: vi.fn(async (_doc, pageNumber, dpi) => {
                await rm(stagedPath(pageNumber, dpi), {force: true});
            }),
            release: vi.fn(async () => undefined),
        };

        let sidecarStarted = false;
        let renderDuringSidecar = false;
        const batchRuns: Array<{dpi: number; pages: number[]}> = [];
        const renderPage = vi.fn();
        const renderPageBatch = vi.fn(
            async (input: {
                dpi: number;
                targets: ReadonlyArray<{outputPath: string; pageNumber: number}>;
                onPageRendered?: (pageNumber: number) => void;
            }) => {
                if (sidecarStarted) {
                    renderDuringSidecar = true;
                }
                batchRuns.push({dpi: input.dpi, pages: input.targets.map((target) => target.pageNumber)});
                for (const target of input.targets) {
                    await writeFile(target.outputPath, PNG_1X1);
                    input.onPageRendered?.(target.pageNumber);
                }
                return input.targets.map((target) => ({pageNumber: target.pageNumber, width: 1, height: 1}));
            },
        );
        const runSidecar = vi.fn(async (_binary, manifestPath, _signal, _log, onProgress) => {
            sidecarStarted = true;
            const manifest = JSON.parse(await readFile(manifestPath, 'utf8')) as {
                pages: Array<{pageMetadataPath: string; sourcePageIndex: number}>;
            };
            for (const [index, page] of manifest.pages.entries()) {
                await writeFile(
                    page.pageMetadataPath,
                    JSON.stringify({
                        layoutClassification: 'single-uncut-page',
                        cutterXPx: null,
                        rotationDegrees: 0,
                        canvasScope: 'page',
                        excluded: false,
                        blankOutputsSkipped: 0,
                        outputCount: 0,
                    }),
                );
                await onProgress({
                    stage: 'page-complete',
                    completedPages: index + 1,
                    totalPages: manifest.pages.length,
                    pageNumber: requirePageNumber(index + 1),
                    classification: 'single-uncut-page',
                    confidence: 1,
                    tier1Verdict: 'single-uncut-page',
                    reconciled: false,
                });
            }
        });

        const detection = await runScanCleanupDetection(
            {
                ownerId: 'owner',
                sourcePdfPath: '/tmp/serialize-batch.pdf',
                documentRevision: 'rev',
                options: {
                    preserveOriginalQuality: false,
                    layoutMode: 'auto',
                    outputMode: 'auto',
                    readingOrder: 'ltr',
                    thickness: 0,
                    crop: true,
                    matchPageSize: false,
                    pageAlignment: 'top-center',
                    marginsMm: {leftMm: 0, topMm: 0, rightMm: 0, bottomMm: 0},
                    skipBlankPages: false,
                    pageOverrides: {},
                },
            },
            new AbortController().signal,
            retention,
            {
                fileSystem,
                getAvailableScratchBytes: vi.fn(async () => 4 * 1024 * 1024 * 1024),
                getTempDir: () => tempDir,
                getPdftoppmBinary: () => 'pdftoppm',
                resolveBinary: () => 'evb-scan-cleanup',
                renderPage,
                renderPageBatch,
                renderPagePpm: vi.fn(),
                runSidecar,
            },
            {rasterConcurrency: 1, serializeStages: true} as Parameters<typeof runScanCleanupDetection>[4],
            () => undefined,
        );
        resultStores.push(detection.resultStore);

        expect(renderPage).not.toHaveBeenCalled();
        expect(renderDuringSidecar).toBe(false);
        expect(batchRuns).toHaveLength(3);
        expect(batchRuns[0]).toEqual({dpi: 150, pages: [1, 2, 3]});
        expect(batchRuns[1]).toEqual({dpi: 150, pages: [5, 6]});
        expect(batchRuns[2]?.pages).toEqual([7, 8]);
        expect(batchRuns[2]?.dpi).toBeLessThan(150);
        expect(detection.results).toHaveLength(8);
    });

    it.each(['batch', 'single'] as const)(
        'rasterizes canonical CropBox ∩ MediaBox slice on rotated-intersection.pdf in %s detection mode',
        async (mode) => {
            const tempDir = await mkdtemp(join(tmpdir(), `scan-cleanup-rotated-intersection-${mode}-`));
            dirs.push(tempDir);
            // Exact geometry of rotated-intersection.pdf:
            // MediaBox [-30, -20, 170, 80] (200x100), CropBox [-60, 0, 135, 140],
            // canonical intersection [-30, 0, 135, 80] (165x80), Rotate -90 (270), UserUnit 2.
            // Dominant image at 72 physical DPI (144 raw DPI) sets analysisDpi = 72, popplerDpi = 144.
            const rotatedIntersectionPage = {
                pageNumber: 1,
                xPoints: -30,
                yPoints: 0,
                widthPoints: 165,
                heightPoints: 80,
                rotation: 270,
                userUnit: 2,
                mediaXPoints: -30,
                mediaYPoints: -20,
                mediaWidthPoints: 200,
                mediaHeightPoints: 100,
                cropXPoints: -30,
                cropYPoints: 0,
                cropWidthPoints: 165,
                cropHeightPoints: 80,
                dominantImageWidthPx: 330,
                dominantImageHeightPx: 160,
                dominantImageWidthPoints: 165,
                dominantImageHeightPoints: 80,
            };
            const retention: IScanCleanupDetectionRetention<{id: string}> = {
                openDocument: vi.fn(async () => ({id: 'rotated-intersection'})),
                pageCount: vi.fn(async () => 1),
                pageSizeStore: vi.fn(async () => createArrayBackedPdfPageSizeStore([rotatedIntersectionPage])),
                rasterPages: vi.fn(async () => rasterSource(false)),
                retainedPaths: vi.fn(async () => new Map()),
                rasterScratchPath: vi.fn(async (_doc, pageNumber) => join(tempDir, `scratch-${pageNumber}.png`)),
                stagedRasterPath: vi.fn(async (_doc, pageNumber) => join(tempDir, `staged-${pageNumber}.png`)),
                retain: vi.fn(async (input) => {
                    const stagedPath = join(tempDir, `staged-${input.pageNumber}.png`);
                    await rename(input.scratchPath, stagedPath);
                    return {
                        dpi: input.dpi,
                        height: input.height,
                        pageNumber: input.pageNumber,
                        path: stagedPath,
                        sizeBytes: input.sizeBytes,
                        width: input.width,
                    };
                }),
                releaseRaster: vi.fn(async () => undefined),
                release: vi.fn(async () => undefined),
            };

            const observedBatchCalls: Array<{dpi: number; renderBox?: string | undefined; crop?: unknown}> = [];
            const observedSingleCalls: Array<{dpi: number; renderBox?: string | undefined; crop?: unknown}> = [];
            const renderPage = vi.fn(async (...args: unknown[]) => {
                observedSingleCalls.push({
                    dpi: Number(args[5]),
                    crop: args[8],
                    renderBox: args[10] as string | undefined,
                });
                await writeFile(String(args[4]), PNG_1X1);
            });
            const renderPageBatch = vi.fn(
                async (input: {
                    dpi: number;
                    renderBox?: string;
                    crop?: unknown;
                    targets: ReadonlyArray<{outputPath: string; pageNumber: number}>;
                }) => {
                    observedBatchCalls.push({dpi: input.dpi, renderBox: input.renderBox, crop: input.crop});
                    for (const target of input.targets) {
                        await writeFile(target.outputPath, PNG_1X1);
                    }
                    return input.targets.map((target) => ({pageNumber: target.pageNumber, width: 160, height: 330}));
                },
            );
            const runSidecar = vi.fn(
                async (
                    _binary: string,
                    manifestPath: string,
                    _signal: AbortSignal,
                    _log: unknown,
                    onProgress: (progress: TNativeScanCleanupProgressV3) => void | Promise<void>,
                ) => {
                    const manifest = JSON.parse(await readFile(manifestPath, 'utf8')) as {
                        pages: Array<{pageMetadataPath: string}>;
                    };
                    await onProgress({
                        stage: 'page-input-required',
                        completedPages: 0,
                        totalPages: 1,
                        pageNumber: requirePageNumber(1),
                    });
                    await writeFile(
                        manifest.pages[0]!.pageMetadataPath,
                        JSON.stringify({
                            layoutClassification: 'single-uncut-page',
                            layoutConfidence: 0.9,
                            cutterXPx: null,
                            rotationDegrees: 0,
                            canvasScope: 'page',
                            excluded: false,
                            blankOutputsSkipped: 0,
                            outputCount: 0,
                            splitDiagnostics: splitDiagnostics(),
                        }),
                    );
                    await onProgress({
                        stage: 'page-complete',
                        completedPages: 1,
                        totalPages: 1,
                        pageNumber: requirePageNumber(1),
                        classification: 'single-uncut-page',
                        confidence: 0.9,
                        tier1Verdict: 'single-uncut-page',
                        reconciled: false,
                    });
                },
            );

            const detection = await runScanCleanupDetection(
                createRequest(),
                new AbortController().signal,
                retention,
                {
                    fileSystem,
                    getAvailableScratchBytes: vi.fn(async () => 4 * 1024 * 1024 * 1024),
                    getTempDir: () => tempDir,
                    getPdftoppmBinary: () => 'pdftoppm',
                    resolveBinary: () => 'evb-scan-cleanup',
                    renderPage,
                    ...(mode === 'batch' ? {renderPageBatch} : {}),
                    renderPagePpm: vi.fn(),
                    runSidecar,
                },
                {rasterConcurrency: 1},
                () => undefined,
            );
            resultStores.push(detection.resultStore);

            const expectedCall = {
                dpi: 144,
                renderBox: 'mediabox',
                crop: {x: 0, y: 70, width: 160, height: 330},
            };
            if (mode === 'batch') {
                expect(observedBatchCalls).toEqual([expectedCall]);
            } else {
                expect(observedSingleCalls).toEqual([expectedCall]);
            }
        },
    );
});
