import { getUnprovenNativeTerminationDetail } from '@contracts/nativeErrors';

import { randomUUID } from 'node:crypto';
import type { FileHandle } from 'node:fs/promises';
import { join } from 'node:path';
import type {
    IScanCleanupDetectionRequest,
    IScanCleanupDetectionResult,
    TScanCleanupProgress,
} from '@contracts/scan-cleanup/electronApiScanCleanup';
import type { TNativeScanCleanupProgressV3 } from '@contracts/scan-cleanup/nativeProtocolV3';
import { decodeNativeScanCleanupPageMetadataJson } from '@contracts/scan-cleanup/nativeArtifactCodecs';
import { getErrorMessage } from '@contracts/getErrorMessage';
import type { IScanCleanupRuntimePolicy } from '@contracts/resourcePolicies';
import { SCAN_CLEANUP_MAX_STAGED_INPUT_WINDOW } from '@contracts/scan-cleanup/stagedInputWindow';
import { buildRunnableNativeScanCleanupManifest } from '@evb/scan-cleanup/core/policy/buildRunnableNativeScanCleanupManifest';
import {
    ScanCleanupContractError,
    ScanCleanupInsufficientScratchError,
    ScanCleanupNativeToolUnavailableError,
} from '@evb/scan-cleanup/core/errors';
import { preserveScanCleanupJsonEvidence } from '@evb/scan-cleanup/core/preserveScanCleanupJsonEvidence';
import {
    SCAN_CLEANUP_BATCH_MAX_RETAINED_P6_BYTES,
    detectPageRasterFromPageSize,
    isScanCleanupCompactLayeredRaster,
    scaleScanCleanupDpiForPoppler,
    type IDetectedPageRaster,
    type IPdfPageSize,
    type IScanCleanupDetectionResultStore,
    type IScanCleanupPageRasterSource,
    type IScanCleanupRasterRenderLimits,
    type TScanCleanupLog,
    type TScanCleanupRenderPage,
    type TScanCleanupRunQpdf,
    type TScanCleanupRunSidecar,
} from '@evb/scan-cleanup/core/types';
import type { IPdfPageSizeStore } from '@evb/scan-cleanup/core/pdfPageSizes';
import { type readAvailableScratchBytes, resolveStagedRasterWindow } from '@evb/scan-cleanup/core/resolveRasterHandoff';
import { createStagedRasterWindow } from '@evb/scan-cleanup/core/createStagedRasterWindow';
import { renderScanCleanupRasterToDisk as renderRasterToDisk } from '@evb/scan-cleanup/core/rasterValidation';
import {
    DETECTION_DPI,
    PREVIEW_DPI,
    resolvePagePreviewDpi,
    resolvePreviewProcessingDpi,
    resolvePreviewRasterPlan,
    resolveScanCleanupAnalysisDpi,
    resolveScanCleanupPagePreviewDpi,
    resolveScanCleanupRasterRenderLimits as resolveRasterRenderLimits,
    SCAN_CLEANUP_RASTER_MAX_PIXELS,
    toCropBoxPageSize,
    describeScanCleanupAlternateView,
} from '@evb/scan-cleanup/core/policy/scanCleanupRasterPolicy';
import {
    formatScanCleanupPopplerBatchRunKey,
    prepareScanCleanupPopplerRotationPdf,
    resolveScanCleanupPopplerPageRender,
    type IScanCleanupPopplerPixelSlice,
} from '@evb/scan-cleanup/core/policy/scanCleanupPopplerRenderPlan';
import { collectScanCleanupPageScopeBatch, SCAN_CLEANUP_STREAMING_BATCH_PAGES } from '@evb/scan-cleanup/core/pageBatches';
import { resolveScanCleanupPageScopeLazy, type TScanCleanupPageScope } from '@evb/scan-cleanup/core/pageScope';
import { createFileBackedScanCleanupDetectionResultStore } from '@evb/scan-cleanup/core/fileBackedResultStore';
import { splitContiguousPageRuns } from '@evb/scan-cleanup/core/splitContiguousPageRuns';
import {
    createScanCleanupDetectionRecorder,
    type IScanCleanupDetectionRecorder,
} from '@evb/scan-cleanup/core/createScanCleanupDetectionRecorder';

export {
    DETECTION_DPI,
    PREVIEW_DPI,
    resolvePagePreviewDpi,
    resolvePreviewProcessingDpi,
    resolvePreviewRasterPlan,
    resolveScanCleanupAnalysisDpi,
    resolveScanCleanupPagePreviewDpi,
};

/**
 * Splits contiguous same-key page runs into sub-batches whose cumulative P6
 * payload fits within the host raster batch byte ceiling (1 GiB by default),
 * while always admitting at least one page per batch.
 */
export function partitionScanCleanupBatchRunsByByteCeiling(
    pageNumbers: readonly number[],
    keyOf: (pageNumber: number) => string,
    pageBytesOf: (pageNumber: number) => number,
    maxBatchBytes: number = SCAN_CLEANUP_BATCH_MAX_RETAINED_P6_BYTES,
): number[][] {
    const partitioned: number[][] = [];
    for (const contiguousRun of splitContiguousPageRuns(pageNumbers, keyOf)) {
        let current: number[] = [];
        let currentBytes = 0;
        for (const pageNumber of contiguousRun) {
            const pageBytes = Math.max(0, pageBytesOf(pageNumber));
            if (current.length > 0 && currentBytes + pageBytes > maxBatchBytes) {
                partitioned.push(current);
                current = [pageNumber];
                currentBytes = pageBytes;
            } else {
                current.push(pageNumber);
                currentBytes += pageBytes;
            }
        }
        if (current.length > 0) {
            partitioned.push(current);
        }
    }
    return partitioned;
}

function getPageRaster(source: IScanCleanupPageRasterSource, pageNumber: number) {
    return source.getPageRaster(pageNumber);
}

function getRasterDocumentDpi(source: IScanCleanupPageRasterSource) {
    return Number.isFinite(source.documentDpi) && (source.documentDpi ?? 0) > 0 ? source.documentDpi! : undefined;
}

function resolveRasterPageDpi(source: IScanCleanupPageRasterSource, page: IPdfPageSize, raster: IDetectedPageRaster | undefined) {
    const rasterDpi = raster?.dpi;
    if (Number.isFinite(rasterDpi) && (rasterDpi ?? 0) > 0) {
        return rasterDpi;
    }
    return resolvePageGeometrySourceDpi(page, undefined) ?? getRasterDocumentDpi(source);
}

export function createScanCleanupDocumentRasterPages(
    detected: boolean,
    rasterByPage: ReadonlyMap<number, IDetectedPageRaster>,
): IScanCleanupPageRasterSource {
    let documentDpi = 0;
    let compactLayeredPageCount = 0;
    for (const raster of rasterByPage.values()) {
        documentDpi = Math.max(documentDpi, raster.dpi);
        if (isScanCleanupCompactLayeredRaster(raster)) {
            compactLayeredPageCount += 1;
        }
    }
    return {
        detected,
        documentDpi: documentDpi > 0 ? documentDpi : null,
        compactLayeredPageCount,
        compactLayeredPageCountComplete: true,
        getPageRaster: (pageNumber) => rasterByPage.get(pageNumber),
    };
}

/**
 * Detection's share of the runtime policy. Host memory is optional because
 * only the desktop host measures it; without it the native tool assumes a
 * small machine and analyzes one page at a time.
 */
type TScanCleanupDetectionPolicy = Pick<IScanCleanupRuntimePolicy, 'rasterConcurrency' | 'rasterMaxPixels'> &
    Partial<Pick<IScanCleanupRuntimePolicy, 'totalRamBytes'>> & {
        /** Broker-partitioned thread cap for concurrent `evb-scan-cleanup` sidecar work. */
        sidecarThreads?: number;
    };

export interface IScanCleanupRetainedRaster {
    dpi: number;
    height: number;
    pageNumber: number;
    path: string;
    sizeBytes: number;
    width: number;
}

export interface IScanCleanupRetainedRasterInput<TDocument> {
    document: TDocument;
    dpi: number;
    height: number;
    pageNumber: number;
    scratchPath: string;
    sizeBytes: number;
    width: number;
}

export interface IScanCleanupDetectionRetention<TDocument> {
    openDocument: (request: Pick<IScanCleanupDetectionRequest, 'sourcePdfPath' | 'documentRevision'>) => Promise<TDocument>;
    pageCount: (document: TDocument, signal: AbortSignal) => Promise<number>;
    /** Production retention opens one bounded native-backed geometry store. */
    pageSizeStore: (document: TDocument, signal: AbortSignal) => Promise<IPdfPageSizeStore>;
    rasterPages: (document: TDocument, signal: AbortSignal) => Promise<IScanCleanupPageRasterSource>;
    retainedPaths: (document: TDocument, pageNumbers: readonly number[], dpi: number) => Promise<Map<number, IScanCleanupRetainedRaster>>;
    claimRaster?: (document: TDocument, pageNumber: number, dpi: number) => boolean;
    rasterScratchPath: (document: TDocument, pageNumber: number, dpi: number) => Promise<string>;
    /**
     * Where `retain` will publish this page's raster, before it is rendered.
     *
     * Detection writes the Analyze manifest before it stages a single page, so
     * it has to name each input up front. The path is a function of the
     * document, the page and the DPI alone, which is also why re-rendering a
     * released page republishes exactly the same file.
     */
    stagedRasterPath: (document: TDocument, pageNumber: number, dpi: number) => Promise<string>;
    retain: (rendered: IScanCleanupRetainedRasterInput<TDocument>) => Promise<IScanCleanupRetainedRaster>;
    /**
     * Drop one staged raster and its cache entry. The bounded window calls this
     * when it needs the slot back and when a failed run rolls its staging back,
     * so a page released here must be re-renderable at the same path.
     */
    releaseRaster: (document: TDocument, pageNumber: number, dpi: number) => Promise<void>;
    release: (document: TDocument) => Promise<void>;
}

export interface IScanCleanupDetectionDependencies {
    evidenceDirectory?: string | undefined;
    onResultStoreReady?: (store: IScanCleanupDetectionResultStore) => void;
    /**
     * Optional teardown hook invoked after batched detection finishes (whether
     * it succeeded or failed) and before `runScanCleanupDetection` releases the
     * document claim or removes its scratch directory. Any unproven native
     * termination thrown here prevents premature document/scratch release.
     */
    finalizeRasterSession?: (() => Promise<void>) | undefined;
    fileSystem?: {
        copyFile: (source: string, destination: string) => Promise<void>;
        mkdir: (path: string, options?: { recursive?: boolean }) => Promise<string | undefined>;
        mkdtemp: (prefix: string) => Promise<string>;
        open: (path: string, flags: 'r' | 'w+') => Promise<FileHandle>;
        readFile: (path: string, encoding: 'utf8') => Promise<string>;
        rename: (source: string, destination: string) => Promise<void>;
        readdir: (
            path: string,
            options: { withFileTypes: true },
        ) => Promise<
            ReadonlyArray<{
                isFile: () => boolean;
                name: string;
            }>
        >;
        rm: (
            path: string,
            options: {
                force: boolean;
                recursive?: boolean;
            },
        ) => Promise<void>;
        stat: (path: string) => Promise<{
            size: number;
            isFile: () => boolean;
        }>;
        writeFile: (path: string, data: string | Uint8Array) => Promise<void>;
    };
    getTempDir: () => string;
    /**
     * Testable override for the filesystem-space probe used by the non-stream
     * fallback.  On Windows the complete detection manifest is retained before
     * native starts reading it, so it must fit the same scratch budget as the
     * retained-raster cache.
     */
    getAvailableScratchBytes?: typeof readAvailableScratchBytes;
    getPdftoppmBinary: () => string;
    getQpdfBinary?: () => string;
    runQpdf?: TScanCleanupRunQpdf;
    resolveBinary: () => string | null;
    renderPage: TScanCleanupRenderPage;
    renderPagePpm: TScanCleanupRenderPage;
    renderPageBatch?: (input: {
        dpi: number;
        renderBox?: 'auto' | 'cropbox' | 'mediabox';
        crop?: IScanCleanupPopplerPixelSlice;
        log: TScanCleanupLog;
        pdftoppmBinary: string;
        signal: AbortSignal;
        sourcePdfPath: string;
        targets: ReadonlyArray<{
            limits: IScanCleanupRasterRenderLimits;
            outputPath: string;
            pageNumber: number;
        }>;
        onPageRendered?: (pageNumber: number) => void;
        onTerminationProof?: (proof: Promise<boolean>) => void;
    }) => Promise<
        ReadonlyArray<{
            height: number;
            pageNumber: number;
            width: number;
        }>
    >;
    runSidecar: TScanCleanupRunSidecar;
}

async function readDetectionPageSizeBatch(pageSizeStore: IPdfPageSizeStore, pageNumbers: readonly number[]) {
    if (pageNumbers.length === 0) {
        return [] as Array<{
            raw: IPdfPageSize;
            page: IPdfPageSize;
        }>;
    }
    // Detection advances through pages in document order. Keep the store's
    // forward cursor alive across batches instead of opening a range reader,
    // which must scan from page 1 for every window on streaming sources.
    const rawPages = await Promise.all(pageNumbers.map((pageNumber) => pageSizeStore.getPage(pageNumber)));
    if (rawPages.length !== pageNumbers.length) {
        throw new Error(
            `Scan cleanup page-size store returned ${String(rawPages.length)} pages for ${String(pageNumbers.length)} requested pages`,
        );
    }
    return rawPages.map((raw, index) => {
        const expectedPageNumber = pageNumbers[index]!;
        if (raw.pageNumber !== expectedPageNumber) {
            throw new Error(
                `Scan cleanup page-size store returned page ${String(raw.pageNumber)} for requested page ${String(expectedPageNumber)}`,
            );
        }
        return {
            raw,
            page: toCropBoxPageSize(raw),
        };
    });
}

function resolvePageGeometrySourceDpi(page: IPdfPageSize, sourceDpiByPage: ReadonlyMap<number, number> | undefined) {
    const suppliedDpi = sourceDpiByPage?.get(page.pageNumber);
    if (Number.isFinite(suppliedDpi) && (suppliedDpi ?? 0) > 0) {
        return suppliedDpi;
    }
    return detectPageRasterFromPageSize(page)?.dpi;
}

/**
 * Analyze manifests are bounded transport units, not document units. Keep the
 * long-document path separate from the ordinary one so the latter retains its
 * existing progress cadence and cache behavior while a million-page source
 * never needs one path or manifest record per page in this function.
 */
async function runBatchedScanCleanupDetection<TDocument>(
    request: IScanCleanupDetectionRequest,
    signal: AbortSignal,
    retention: IScanCleanupDetectionRetention<TDocument>,
    pageSizeStore: IPdfPageSizeStore,
    recorder: IScanCleanupDetectionRecorder,
    dependencies: IScanCleanupDetectionDependencies,
    policy: TScanCleanupDetectionPolicy,
    log: TScanCleanupLog,
    document: TDocument,
    pageScope: TScanCleanupPageScope,
    totalPages: number,
    scratch: string,
) {
    const fileSystem = dependencies.fileSystem;
    if (!fileSystem) {
        throw new Error('Scan cleanup detection requires injected filesystem capabilities');
    }
    const getAvailableScratchBytes = dependencies.getAvailableScratchBytes;
    if (!getAvailableScratchBytes) {
        throw new Error('Scan cleanup detection requires injected scratch-budget capability');
    }
    let sourceRasterStructure: IScanCleanupPageRasterSource | undefined;
    let geometryPages = 0;
    let expectedGeometryPageNumber = 1;
    await pageSizeStore.forEachChunk(async (chunk) => {
        signal.throwIfAborted();
        if (chunk.pageCount !== totalPages) {
            throw new Error(
                `Scan cleanup page-size store reported ${String(chunk.pageCount)} pages for ${String(totalPages)} document pages`,
            );
        }
        for (const rawPage of chunk.pages) {
            signal.throwIfAborted();
            if (rawPage.pageNumber !== expectedGeometryPageNumber) {
                throw new Error(
                    `Scan cleanup page-size store returned page ${String(rawPage.pageNumber)} where page ${String(expectedGeometryPageNumber)} was expected`,
                );
            }
            expectedGeometryPageNumber += 1;
            geometryPages += 1;
        }
        if (sourceRasterStructure === undefined) {
            sourceRasterStructure = await retention.rasterPages(document, signal);
        }
        const chunkSourceRasterStructure = sourceRasterStructure;
        for (const rawPage of chunk.pages) {
            signal.throwIfAborted();
            const page = toCropBoxPageSize(rawPage);
            recorder.addGeometryPage(
                page,
                resolvePageGeometrySourceDpi(page, undefined) ?? getRasterDocumentDpi(chunkSourceRasterStructure),
            );
        }
    });
    if (geometryPages !== totalPages) {
        throw new Error(`Scan cleanup page-size store returned ${String(geometryPages)} pages for ${String(totalPages)} document pages`);
    }
    if (sourceRasterStructure === undefined) {
        sourceRasterStructure = await retention.rasterPages(document, signal);
    }
    const resolvedSourceRasterStructure = sourceRasterStructure;
    if (resolvedSourceRasterStructure === undefined) {
        throw new Error('Scan cleanup detection could not resolve source raster facts');
    }
    const binary = dependencies.resolveBinary();
    if (!binary) {
        throw new ScanCleanupNativeToolUnavailableError('evb-scan-cleanup');
    }

    recorder.sealGeometry();

    const serializeStages = (policy as TScanCleanupDetectionPolicy & { serializeStages?: boolean }).serializeStages === true;
    // On a 1-process lease (`serializeStages === true`), cap each detection
    // batch to the staged-window maximum so every batch fits in pre-staging
    // and finishes all Poppler work before launching the sidecar.
    const detectionBatchPages = serializeStages
        ? Math.min(SCAN_CLEANUP_STREAMING_BATCH_PAGES, SCAN_CLEANUP_MAX_STAGED_INPUT_WINDOW)
        : SCAN_CLEANUP_STREAMING_BATCH_PAGES;

    let startOffset = 0;
    for (let batchIndex = 0; startOffset < pageScope.length; batchIndex += 1) {
        const batch = { batchIndex, startOffset, endOffsetExclusive: Math.min(pageScope.length, startOffset + detectionBatchPages) };
        signal.throwIfAborted();
        const batchPageNumbers = collectScanCleanupPageScopeBatch(pageScope, batch);
        const batchPageSet = new Set(batchPageNumbers);
        const batchPageRecords = await readDetectionPageSizeBatch(pageSizeStore, batchPageNumbers);
        const batchPageByNumber = new Map(batchPageRecords.map((record) => [record.page.pageNumber, record.page]));
        const analysisDpiByPage = new Map(
            batchPageNumbers.map((pageNumber) => [pageNumber, resolveScanCleanupAnalysisDpi(batchPageByNumber.get(pageNumber))]),
        );
        const analysisDpi = (pageNumber: number) => analysisDpiByPage.get(pageNumber)!;
        const previouslyBroadenedPages = new Set(
            batchPageRecords.filter((record) => record.raw.renderBox === 'mediabox').map((record) => record.page.pageNumber),
        );
        const retained = new Map<number, IScanCleanupRetainedRaster>();
        for (const dpi of new Set(analysisDpiByPage.values())) {
            const pagesAtDpi = batchPageNumbers.filter((pageNumber) => analysisDpi(pageNumber) === dpi);
            for (const [pageNumber, raster] of await retention.retainedPaths(document, pagesAtDpi, dpi)) {
                // A preview opened before detection may have cached the
                // compatibility MediaBox render. It cannot be reused for the
                // CropBox-first pass.
                if (!previouslyBroadenedPages.has(pageNumber) && batchPageSet.has(pageNumber)) {
                    const claimed = retention.claimRaster?.(document, pageNumber, dpi) ?? true;
                    if (claimed) {
                        retained.set(pageNumber, raster);
                    }
                }
            }
        }
        const rasterScope = batchPageNumbers.filter((pageNumber) => !retained.has(pageNumber));
        const rasterLimitsByPage = new Map(
            batchPageNumbers.map((pageNumber) => [
                pageNumber,
                resolveRasterRenderLimits(
                    batchPageByNumber.get(pageNumber),
                    analysisDpi(pageNumber),
                    Math.min(policy.rasterMaxPixels ?? SCAN_CLEANUP_RASTER_MAX_PIXELS, SCAN_CLEANUP_RASTER_MAX_PIXELS),
                ),
            ]),
        );
        const popplerRenderByPage = new Map(
            batchPageNumbers.map((pageNumber) => [
                pageNumber,
                resolveScanCleanupPopplerPageRender(batchPageByNumber.get(pageNumber), analysisDpi(pageNumber)),
            ]),
        );
        // One Poppler run renders at one effective DPI, box/slice, and `-scale-to`
        // bound (the bound pages of unknown geometry carry).
        const batchRunKey = (pageNumber: number) =>
            formatScanCleanupPopplerBatchRunKey(popplerRenderByPage.get(pageNumber)!, rasterLimitsByPage.get(pageNumber)?.scaleToFitPx);
        const plannedP6Bytes = (pageNumber: number) => {
            const limits = rasterLimitsByPage.get(pageNumber)!;
            return limits.expectedWidthPx * limits.expectedHeightPx * 3 + 64;
        };
        const stagingPlans = rasterScope.map((pageNumber) => {
            const limits = rasterLimitsByPage.get(pageNumber)!;
            return {
                renderDpi: analysisDpi(pageNumber),
                renderCopies: 2,
                raster: {
                    dpi: analysisDpi(pageNumber),
                    width: limits.expectedWidthPx,
                    height: limits.expectedHeightPx,
                },
            };
        });
        const requestedWindowPages =
            dependencies.renderPageBatch === undefined
                ? Math.min(SCAN_CLEANUP_MAX_STAGED_INPUT_WINDOW, Math.max(2, Math.max(1, policy.rasterConcurrency) * 2))
                : SCAN_CLEANUP_MAX_STAGED_INPUT_WINDOW;
        const admission = await resolveStagedRasterWindow(stagingPlans, requestedWindowPages, scratch, getAvailableScratchBytes);
        if (!admission.admitted) {
            throw new ScanCleanupInsufficientScratchError(admission.availableBytes, admission.requiredBytes);
        }
        // A serialized lease cannot refill a staging window during analysis.
        // Split at the first unstaged page, keeping cached pages in source order.
        if (serializeStages && rasterScope.length > admission.windowPages) {
            const split = batchPageNumbers.indexOf(rasterScope[admission.windowPages]!);
            for (const deferred of batchPageNumbers.splice(split)) {
                retained.delete(deferred);
                rasterLimitsByPage.delete(deferred);
            }
            rasterScope.length = admission.windowPages;
            batch.endOffsetExclusive = startOffset + split;
        }
        startOffset = batch.endOffsetExclusive;
        const batchRecorder = recorder.beginBatch(batch);
        const popplerSourcePdfPath =
            dependencies.runQpdf !== undefined && dependencies.getQpdfBinary !== undefined
                ? await prepareScanCleanupPopplerRotationPdf({
                      sourcePdfPath: request.sourcePdfPath,
                      scratchDir: scratch,
                      pages: batchPageRecords.slice(0, batchPageNumbers.length).map((record) => ({
                          pageNumber: record.page.pageNumber,
                          rotation: record.page.rotation,
                          popplerRotation: record.page.popplerRotation,
                      })),
                      qpdfBinary: dependencies.getQpdfBinary(),
                      runQpdf: dependencies.runQpdf,
                      signal,
                      log,
                  })
                : request.sourcePdfPath;
        const batchRasterByNumber = new Map(
            await Promise.all(
                batchPageNumbers.map(
                    async (pageNumber) => [pageNumber, await getPageRaster(resolvedSourceRasterStructure, pageNumber)] as const,
                ),
            ),
        );
        let stagedInputPeakPixels = 1;
        for (const limits of rasterLimitsByPage.values()) {
            stagedInputPeakPixels = Math.max(stagedInputPeakPixels, limits.expectedWidthPx * limits.expectedHeightPx);
        }
        const boundedWindowPages = Math.max(1, Math.min(SCAN_CLEANUP_MAX_STAGED_INPUT_WINDOW, admission.windowPages));
        const renderConcurrency = Math.max(1, Math.min(policy.rasterConcurrency, boundedWindowPages));
        log(
            'debug',
            'Scan cleanup detection staged raster admission ' +
                JSON.stringify({
                    pages: batchPageNumbers.length,
                    stagedPages: rasterScope.length,
                    retainedPages: retained.size,
                    freeScratchBytes: admission.availableBytes,
                    budgetBytes: admission.budgetBytes,
                    wholeDocumentBytes: admission.wholeDocumentBytes,
                    windowPages: boundedWindowPages,
                    windowBytes: admission.windowBytes,
                    renderConcurrency,
                    admitted: admission.admitted,
                }),
        );
        const stagedPathByPage = new Map(
            await Promise.all(
                batchPageNumbers.map(
                    async (pageNumber) =>
                        [
                            pageNumber,
                            retained.get(pageNumber)?.path ??
                                (await retention.stagedRasterPath(document, pageNumber, analysisDpi(pageNumber))),
                        ] as const,
                ),
            ),
        );
        const stagingAbort = new AbortController();
        const operationSignal = AbortSignal.any([signal, stagingAbort.signal]);
        let stagingError: unknown;
        let activeRenders = 0;
        let sidecarActive = false;
        const waitingRenders: Array<() => void> = [];
        const renderLimitWaiters: Array<() => void> = [];
        const currentRenderLimit = () => (sidecarActive ? Math.max(1, renderConcurrency - 1) : renderConcurrency);
        const notifyRenderLimitWaiters = () => {
            if (activeRenders <= currentRenderLimit() && renderLimitWaiters.length > 0) {
                const waiters = renderLimitWaiters.splice(0);
                for (const wake of waiters) {
                    wake();
                }
            }
        };
        const drainWaitingRenders = () => {
            while (activeRenders < currentRenderLimit() && waitingRenders.length > 0) {
                activeRenders += 1;
                waitingRenders.shift()!();
            }
            notifyRenderLimitWaiters();
        };
        const waitForRenderConcurrencyWithinSidecarLimit = async () => {
            if (activeRenders <= currentRenderLimit()) {
                return;
            }
            await new Promise<void>((resolve) => {
                renderLimitWaiters.push(resolve);
            });
        };
        const renderSlot = async <T>(render: () => Promise<T>) => {
            if (activeRenders >= currentRenderLimit()) {
                await new Promise<void>((resolve) => waitingRenders.push(resolve));
            } else {
                activeRenders += 1;
            }
            try {
                return await render();
            } finally {
                activeRenders -= 1;
                drainWaitingRenders();
            }
        };
        batchRecorder.addRetainedRasters(retained.keys());
        const recordRasterizedPage = (pageNumber: number) => batchRecorder.markRasterized(pageNumber);
        const batchRenderer = dependencies.renderPageBatch;
        // The detector's resident window is bounded by admission.windowPages.
        // Batch pre-staging is safe only when the entire requested set fits
        // inside that window. A large manifest may fit the scratch estimate
        // while still being too large for one Poppler process and one burst of
        // retained rasters, so long documents must use the staged windows.
        // On a 1-process lease (`serializeStages === true`), also pre-stage a
        // bounded batch before launching the sidecar so Poppler and the sidecar
        // never overlap.
        const canPrestageBatch =
            rasterScope.length > 0 &&
            (serializeStages ||
                (batchRenderer !== undefined &&
                    totalPages > SCAN_CLEANUP_STREAMING_BATCH_PAGES &&
                    rasterScope.length <= boundedWindowPages &&
                    admission.wholeDocumentBytes !== null &&
                    admission.wholeDocumentBytes <= admission.budgetBytes));
        const preStagePageNumbers = canPrestageBatch ? rasterScope : [];
        const preStagedPages = new Set<number>();
        const releasePreStaged = async (keep: ReadonlySet<number>) => {
            const pages = [...preStagedPages].filter((pageNumber) => !keep.has(pageNumber));
            await Promise.all(
                pages.map(async (pageNumber) => {
                    try {
                        await retention.releaseRaster(document, pageNumber, analysisDpi(pageNumber));
                    } catch (error) {
                        log(
                            'warn',
                            `Scan cleanup could not drop pre-staged detection raster for page ${String(pageNumber)}: ${getErrorMessage(error)}`,
                        );
                    } finally {
                        preStagedPages.delete(pageNumber);
                    }
                }),
            );
        };
        const renderAndRetainBatch = async (pageNumbers: readonly number[]) => {
            if (batchRenderer === undefined) {
                throw new Error('Scan cleanup Poppler batch renderer is unavailable');
            }
            const scratchPathByPage = new Map(
                await Promise.all(
                    pageNumbers.map(
                        async (pageNumber) =>
                            [pageNumber, await retention.rasterScratchPath(document, pageNumber, analysisDpi(pageNumber))] as const,
                    ),
                ),
            );
            try {
                const rendered = [];
                for (const run of partitionScanCleanupBatchRunsByByteCeiling(
                    pageNumbers,
                    batchRunKey,
                    plannedP6Bytes,
                    SCAN_CLEANUP_BATCH_MAX_RETAINED_P6_BYTES,
                )) {
                    operationSignal.throwIfAborted();
                    const runRender = popplerRenderByPage.get(run[0]!)!;
                    rendered.push(
                        ...(await batchRenderer({
                            dpi: runRender.popplerDpi,
                            ...(runRender.renderBox === 'mediabox' ? { renderBox: 'mediabox' as const } : {}),
                            ...(runRender.crop === undefined ? {} : { crop: runRender.crop }),
                            log,
                            onPageRendered: (pageNumber) => {
                                recordRasterizedPage(pageNumber);
                                recorder.markProgress();
                            },
                            pdftoppmBinary: dependencies.getPdftoppmBinary(),
                            signal: operationSignal,
                            sourcePdfPath: popplerSourcePdfPath,
                            targets: run.map((pageNumber) => ({
                                limits: rasterLimitsByPage.get(pageNumber)!,
                                outputPath: scratchPathByPage.get(pageNumber)!,
                                pageNumber,
                            })),
                        })),
                    );
                }
                const dimensionsByPage = new Map(rendered.map((result) => [result.pageNumber, result]));
                if (dimensionsByPage.size !== pageNumbers.length) {
                    throw new Error('Poppler raster batch returned an incomplete page window');
                }
                for (const pageNumber of pageNumbers) {
                    const dimensions = dimensionsByPage.get(pageNumber);
                    if (dimensions === undefined) {
                        throw new Error(`Poppler raster batch omitted page ${String(pageNumber)}`);
                    }
                    const scratchPath = scratchPathByPage.get(pageNumber)!;
                    const raster = await retention.retain({
                        document,
                        dpi: analysisDpi(pageNumber),
                        height: dimensions.height,
                        pageNumber,
                        scratchPath,
                        sizeBytes: (await fileSystem.stat(scratchPath)).size,
                        width: dimensions.width,
                    });
                    if (raster.path !== stagedPathByPage.get(pageNumber)) {
                        throw new ScanCleanupContractError(
                            `page ${String(pageNumber)} was staged at ${raster.path} instead of its manifest input path`,
                        );
                    }
                }
            } catch (error) {
                if (getUnprovenNativeTerminationDetail(error) === undefined) {
                    await Promise.allSettled(
                        pageNumbers.flatMap((pageNumber) => [
                            fileSystem.rm(scratchPathByPage.get(pageNumber)!, { force: true }),
                            retention.releaseRaster(document, pageNumber, analysisDpi(pageNumber)),
                        ]),
                    );
                }
                throw error;
            }
        };
        const stagedWindow = createStagedRasterWindow({
            pages: rasterScope,
            alreadyStaged: [...retained.keys(), ...preStagePageNumbers],
            window: boundedWindowPages,
            log,
            stage: (pageNumber) =>
                renderSlot(async () => {
                    operationSignal.throwIfAborted();
                    if (batchRenderer !== undefined) {
                        // Staged renders use independent page ranges. The window's
                        // admitted render concurrency therefore reaches Poppler,
                        // and each page becomes readable as soon as its process
                        // finishes instead of waiting for one large range.
                        await renderAndRetainBatch([pageNumber]);
                        return;
                    }
                    const scratchPath = await retention.rasterScratchPath(document, pageNumber, analysisDpi(pageNumber));
                    const pageRender = popplerRenderByPage.get(pageNumber)!;
                    try {
                        const dimensions = await renderRasterToDisk(
                            popplerSourcePdfPath,
                            pageNumber,
                            scratchPath,
                            operationSignal,
                            {
                                ...dependencies,
                                fileSystem,
                            },
                            log,
                            pageRender.popplerDpi,
                            undefined,
                            pageRender.crop,
                            'png',
                            rasterLimitsByPage.get(pageNumber),
                            'detection raster',
                            'detection',
                            pageRender.renderBox,
                        );
                        const raster = await retention.retain({
                            document,
                            dpi: analysisDpi(pageNumber),
                            height: dimensions.height,
                            pageNumber,
                            scratchPath,
                            sizeBytes: (await fileSystem.stat(scratchPath)).size,
                            width: dimensions.width,
                        });
                        if (raster.path !== stagedPathByPage.get(pageNumber)) {
                            throw new ScanCleanupContractError(
                                `page ${String(pageNumber)} was staged at ${raster.path} instead of its manifest input path`,
                            );
                        }
                    } catch (error) {
                        if (getUnprovenNativeTerminationDetail(error) === undefined) {
                            await fileSystem.rm(scratchPath, { force: true }).catch((cleanupError: unknown) => {
                                log(
                                    'warn',
                                    `Scan cleanup could not drop the partial detection raster at ${scratchPath}: ${getErrorMessage(cleanupError)}`,
                                );
                            });
                        }
                        throw error;
                    }
                }),
            unstage: (pageNumber) => retention.releaseRaster(document, pageNumber, analysisDpi(pageNumber)),
            isStaged: async (pageNumber) => {
                try {
                    return (await fileSystem.stat(stagedPathByPage.get(pageNumber)!)).isFile();
                } catch {
                    return false;
                }
            },
            onStaged: (pageNumber) => {
                recordRasterizedPage(pageNumber);
                if (batchRecorder.awaitingFirstVerdict) {
                    recorder.markProgress();
                }
            },
        });
        let batchCompleted = false;
        const alternateMediaByPage = new Map<number, IPdfPageSize>();
        const manifestPages = batchPageNumbers.map((pageNumber) => {
            const sourcePage = batchPageByNumber.get(pageNumber);
            const sourceRaster = batchRasterByNumber.get(pageNumber);
            const sourceBackgroundDpi = sourceRaster?.backgroundDpi;
            const sourceDpi =
                sourcePage === undefined ? undefined : resolveRasterPageDpi(resolvedSourceRasterStructure, sourcePage, sourceRaster);
            const facts = {
                pageNumber,
                dpi: analysisDpi(pageNumber),
                sourceDpi: sourceDpi ?? analysisDpi(pageNumber),
                sourceHasBilevelLayer: sourceRaster?.hasBilevelLayer ?? false,
                ...(sourceBackgroundDpi === undefined ? {} : { sourceBackgroundDpi }),
                facingPairGeometry: sourcePage !== undefined && recorder.isFacingPair(sourcePage),
            };
            const alternate = sourcePage === undefined ? undefined : describeScanCleanupAlternateView(sourcePage, facts);
            if (alternate !== undefined) {
                alternateMediaByPage.set(pageNumber, alternate.media);
            }
            return {
                inputPath: stagedPathByPage.get(pageNumber)!,
                ...facts,
                pageMetadataPath: join(scratch, `page-${pageNumber}.json`),
                ...(alternate === undefined
                    ? {}
                    : {
                          alternateInputPath: join(scratch, `alternate-${pageNumber}.png`),
                          alternateView: alternate.input,
                      }),
            };
        });
        const alternateMaxPixels = Math.min(policy.rasterMaxPixels ?? SCAN_CLEANUP_RASTER_MAX_PIXELS, SCAN_CLEANUP_RASTER_MAX_PIXELS);
        /**
         * Publishes the MediaBox raster the engine asked for at its alternate
         * path, or an empty file there when it cannot be rendered: that view is
         * optional, and declining it keeps the CropBox analysis.
         */
        const preStagedAlternates = new Set<string>();
        const stageAlternate = async (manifestPage: (typeof manifestPages)[number]) => {
            const path = manifestPage.alternateInputPath!;
            if (preStagedAlternates.has(path)) {
                return;
            }
            const scratchPath = `${path}.partial.png`;
            await renderSlot(async () => {
                try {
                    await renderRasterToDisk(
                        popplerSourcePdfPath,
                        manifestPage.pageNumber,
                        scratchPath,
                        operationSignal,
                        {
                            ...dependencies,
                            fileSystem,
                        },
                        log,
                        scaleScanCleanupDpiForPoppler(
                            manifestPage.alternateView!.page.dpi,
                            alternateMediaByPage.get(manifestPage.pageNumber)?.userUnit,
                        ),
                        undefined,
                        undefined,
                        'png',
                        resolveRasterRenderLimits(
                            alternateMediaByPage.get(manifestPage.pageNumber),
                            manifestPage.alternateView!.page.dpi,
                            alternateMaxPixels,
                        ),
                        'MediaBox raster',
                        'MediaBox view',
                        'mediabox',
                    );
                } catch (error) {
                    if (operationSignal.aborted || getUnprovenNativeTerminationDetail(error) !== undefined) {
                        throw error;
                    }
                    log(
                        'warn',
                        `Scan cleanup kept the first-pass classification for page ${String(manifestPage.pageNumber)} because its MediaBox view failed: ${getErrorMessage(error)}`,
                    );
                    await fileSystem.writeFile(scratchPath, '');
                }
                await fileSystem.rename(scratchPath, path);
            });
        };
        const sourcePageByManifestIndex = new Map(manifestPages.map((page, index) => [index + 1, page.pageNumber]));
        const manifestPath = join(scratch, 'classify-manifest.json');
        const manifest = buildRunnableNativeScanCleanupManifest({
            operation: 'analyze',
            analysisPurpose: 'page-plan',
            renderMode: 'preview',
            canvasScope: 'page',
            qualityPath: request.options.preserveOriginalQuality ? 'lossless' : 'raster',
            options: request.options,
            ...(policy.rasterMaxPixels === undefined ? {} : { rasterMaxPixels: policy.rasterMaxPixels }),
            ...(policy.totalRamBytes === undefined ? {} : { hostMemoryBytes: policy.totalRamBytes }),
            experimental: {
                autoDewarp: request.options.autoDewarp ?? false,
                ...(request.options.autoDewarpDepth === undefined ? {} : { autoDewarpDepth: request.options.autoDewarpDepth }),
            },
            pages: manifestPages,
            ...(rasterScope.length === 0
                ? {}
                : {
                      stagedInputWindow: boundedWindowPages,
                      stagedInputPeakPixels,
                  }),
            allowedPathRoot: dependencies.getTempDir(),
        });
        await fileSystem.writeFile(manifestPath, JSON.stringify(manifest));
        if (preStagePageNumbers.length > 0) {
            try {
                if (batchRenderer !== undefined) {
                    for (const run of partitionScanCleanupBatchRunsByByteCeiling(
                        preStagePageNumbers,
                        batchRunKey,
                        plannedP6Bytes,
                        SCAN_CLEANUP_BATCH_MAX_RETAINED_P6_BYTES,
                    )) {
                        await renderAndRetainBatch(run);
                        for (const pageNumber of run) {
                            preStagedPages.add(pageNumber);
                            recordRasterizedPage(pageNumber);
                        }
                    }
                } else {
                    for (const pageNumber of preStagePageNumbers) {
                        operationSignal.throwIfAborted();
                        const scratchPath = await retention.rasterScratchPath(document, pageNumber, analysisDpi(pageNumber));
                        const pageRender = popplerRenderByPage.get(pageNumber)!;
                        try {
                            const dimensions = await renderRasterToDisk(
                                popplerSourcePdfPath,
                                pageNumber,
                                scratchPath,
                                operationSignal,
                                {
                                    ...dependencies,
                                    fileSystem,
                                },
                                log,
                                pageRender.popplerDpi,
                                undefined,
                                pageRender.crop,
                                'png',
                                rasterLimitsByPage.get(pageNumber),
                                'detection raster',
                                'detection',
                                pageRender.renderBox,
                            );
                            const raster = await retention.retain({
                                document,
                                dpi: analysisDpi(pageNumber),
                                height: dimensions.height,
                                pageNumber,
                                scratchPath,
                                sizeBytes: (await fileSystem.stat(scratchPath)).size,
                                width: dimensions.width,
                            });
                            if (raster.path !== stagedPathByPage.get(pageNumber)) {
                                throw new ScanCleanupContractError(
                                    `page ${String(pageNumber)} was staged at ${raster.path} instead of its manifest input path`,
                                );
                            }
                        } catch (error) {
                            if (getUnprovenNativeTerminationDetail(error) === undefined) {
                                await fileSystem.rm(scratchPath, { force: true }).catch(() => undefined);
                            }
                            throw error;
                        }
                        preStagedPages.add(pageNumber);
                        recordRasterizedPage(pageNumber);
                    }
                }
            } catch (error) {
                await stagedWindow.dispose({ retainStaged: getUnprovenNativeTerminationDetail(error) !== undefined });
                if (getUnprovenNativeTerminationDetail(error) === undefined) {
                    await releasePreStaged(new Set());
                }
                throw error;
            }
            recorder.markProgress();
            log('debug', 'Scan cleanup pre-staged Poppler batch ' + JSON.stringify({ pages: preStagePageNumbers.length }));
        }
        if (serializeStages) {
            // Also pre-stage any candidate MediaBox alternate views before
            // launching the sidecar so a 1-process lease never spawns
            // Poppler while `evb-scan-cleanup` is live (even when CropBox
            // rasters were already retained from cache).
            for (const manifestPage of manifestPages) {
                if (manifestPage.alternateInputPath !== undefined) {
                    await stageAlternate(manifestPage);
                    preStagedAlternates.add(manifestPage.alternateInputPath);
                }
            }
        }
        const resolveSourcePageNumber = (pageNumber: number | undefined) => {
            if (pageNumber === undefined) {
                return undefined;
            }
            return sourcePageByManifestIndex.get(pageNumber);
        };
        const readAnalyzedPage = async (nativeProgress: TNativeScanCleanupProgressV3, sourcePageNumber: number) => {
            const manifestPage = nativeProgress.pageNumber !== undefined ? manifestPages[nativeProgress.pageNumber - 1] : undefined;
            if (manifestPage === undefined) {
                throw new ScanCleanupContractError(
                    `Scan cleanup detection reported invalid manifest page ${String(nativeProgress.pageNumber)}`,
                );
            }
            const metadata = decodeNativeScanCleanupPageMetadataJson(await fileSystem.readFile(manifestPage.pageMetadataPath, 'utf8'));
            // An accepted wider view replaces the page's geometry with its MediaBox.
            const sourcePage =
                metadata.alternateView === true ? alternateMediaByPage.get(sourcePageNumber) : batchPageByNumber.get(sourcePageNumber);
            if (sourcePage === undefined) {
                throw new ScanCleanupContractError(
                    `Scan cleanup detection reported page ${String(sourcePageNumber)} outside its geometry batch`,
                );
            }
            const sourceDpi = resolveRasterPageDpi(resolvedSourceRasterStructure, sourcePage, batchRasterByNumber.get(sourcePageNumber));
            return {
                sourcePage,
                // A MediaBox view is only reproducible with its geometry recorded.
                sourceDpi: metadata.alternateView === true ? (sourceDpi ?? DETECTION_DPI) : sourceDpi,
                metadata,
            };
        };
        let batchFailure: unknown;
        try {
            await stagedWindow.prime();
            sidecarActive = true;
            await waitForRenderConcurrencyWithinSidecarLimit();
            await dependencies.runSidecar(
                binary,
                manifestPath,
                operationSignal,
                log,
                async (nativeProgress) => {
                    if (nativeProgress.totalPages !== manifestPages.length) {
                        throw new ScanCleanupContractError(
                            `Scan cleanup detection reported ${String(nativeProgress.totalPages)} pages for ${String(manifestPages.length)} submitted pages`,
                        );
                    }
                    const alternatePage =
                        nativeProgress.alternateView === true && nativeProgress.pageNumber !== undefined
                            ? manifestPages[nativeProgress.pageNumber - 1]
                            : undefined;
                    if (nativeProgress.alternateView === true) {
                        if (alternatePage?.alternateInputPath === undefined) {
                            throw new ScanCleanupContractError(
                                `Scan cleanup detection leased an alternate view page ${String(nativeProgress.pageNumber)} does not have`,
                            );
                        }
                        if (nativeProgress.stage === 'page-input-required') {
                            batchRecorder.noteInputRequired();
                            void stageAlternate(alternatePage).catch((error: unknown) => {
                                stagingError ??= error;
                                stagingAbort.abort(error);
                            });
                        } else if (nativeProgress.stage === 'page-input-released') {
                            preStagedAlternates.delete(alternatePage.alternateInputPath);
                            await fileSystem.rm(alternatePage.alternateInputPath, { force: true });
                        }
                        return;
                    }
                    if (nativeProgress.stage === 'page-input-required' && nativeProgress.pageNumber !== undefined) {
                        const sourcePageNumber = resolveSourcePageNumber(nativeProgress.pageNumber);
                        if (sourcePageNumber === undefined) {
                            throw new ScanCleanupContractError(
                                `Scan cleanup detection requested unknown page ${String(nativeProgress.pageNumber)}`,
                            );
                        }
                        batchRecorder.noteInputRequired();
                        void stagedWindow.acquire(sourcePageNumber).catch((error: unknown) => {
                            stagingError ??= error;
                            stagingAbort.abort(error);
                        });
                        return;
                    }
                    if (nativeProgress.stage === 'page-input-released' && nativeProgress.pageNumber !== undefined) {
                        const sourcePageNumber = resolveSourcePageNumber(nativeProgress.pageNumber);
                        if (sourcePageNumber === undefined) {
                            throw new ScanCleanupContractError(
                                `Scan cleanup detection released unknown page ${String(nativeProgress.pageNumber)}`,
                            );
                        }
                        stagedWindow.release(sourcePageNumber);
                        return;
                    }
                    if (nativeProgress.stage === 'page-started' && nativeProgress.pageNumber !== undefined) {
                        const sourcePageNumber = resolveSourcePageNumber(nativeProgress.pageNumber);
                        if (sourcePageNumber !== undefined) {
                            batchRecorder.markPageStarted(sourcePageNumber);
                        }
                        return;
                    }
                    if (
                        nativeProgress.stage === 'page-stage' &&
                        nativeProgress.pageNumber !== undefined &&
                        nativeProgress.subPageStage !== undefined
                    ) {
                        const sourcePageNumber = resolveSourcePageNumber(nativeProgress.pageNumber);
                        if (sourcePageNumber !== undefined) {
                            batchRecorder.markPageStage(sourcePageNumber, nativeProgress.subPageStage);
                        }
                        return;
                    }
                    if (
                        (nativeProgress.stage === 'page-analyzed' || nativeProgress.stage === 'page-complete') &&
                        nativeProgress.pageNumber !== undefined
                    ) {
                        const sourcePageNumber = resolveSourcePageNumber(nativeProgress.pageNumber);
                        if (sourcePageNumber === undefined) {
                            throw new ScanCleanupContractError(
                                `Scan cleanup detection reported unknown page ${String(nativeProgress.pageNumber)}`,
                            );
                        }
                        const verdict = {
                            sourcePageNumber,
                            verdict: nativeProgress,
                            completedPages: nativeProgress.completedPages,
                            read: () => readAnalyzedPage(nativeProgress, sourcePageNumber),
                        };
                        await (nativeProgress.stage === 'page-analyzed'
                            ? batchRecorder.recordAnalyzed(verdict)
                            : batchRecorder.recordComplete(verdict));
                    }
                },
                {
                    priority: 'background',
                    allowedPathRoot: dependencies.getTempDir(),
                    disposableScratchPublication: true,
                    disposableScratchRoot: scratch,
                    maxThreads:
                        canPrestageBatch || rasterScope.length === 0
                            ? Math.max(
                                  1,
                                  Math.floor(
                                      (policy as TScanCleanupDetectionPolicy & { cpuTokens?: number }).cpuTokens ??
                                          policy.sidecarThreads ??
                                          policy.rasterConcurrency,
                                  ),
                              )
                            : Math.max(1, Math.floor(policy.sidecarThreads ?? policy.rasterConcurrency)),
                },
            );
            batchRecorder.end();
            await Promise.all(manifestPages.map((page) => fileSystem.rm(page.pageMetadataPath, { force: true })));
            batchCompleted = true;
        } catch (error) {
            batchFailure = stagingError === undefined ? error : new AggregateError([stagingError, error], getErrorMessage(stagingError));
            throw batchFailure;
        } finally {
            sidecarActive = false;
            drainWaitingRenders();
            // Detection results do not need to keep every source raster in the
            // preview cache. Only the final successful batch hands its window
            // to the cache. Releasing earlier batches keeps both file and
            // in-memory raster residency bounded across the whole document.
            const unproven = getUnprovenNativeTerminationDetail(batchFailure) !== undefined;
            const retainPreStaged = unproven || (batchCompleted && batch.endOffsetExclusive >= pageScope.length);
            await stagedWindow.dispose({ retainStaged: retainPreStaged });
            const cachePreStagedPages = retainPreStaged
                ? new Set(rasterScope.slice(-Math.max(1, admission.windowPages)))
                : new Set<number>();
            if (!unproven) {
                await releasePreStaged(cachePreStagedPages);
                await Promise.allSettled([...preStagedAlternates].map((path) => fileSystem.rm(path, { force: true })));
                if (popplerSourcePdfPath !== request.sourcePdfPath) {
                    await fileSystem.rm(popplerSourcePdfPath, { force: true }).catch(() => undefined);
                }
            }
        }
    }

    recorder.assertComplete('evb-scan-cleanup');
    return recorder.finish();
}

export async function runScanCleanupDetection<TDocument>(
    request: IScanCleanupDetectionRequest,
    signal: AbortSignal,
    retention: IScanCleanupDetectionRetention<TDocument>,
    dependencies: IScanCleanupDetectionDependencies,
    policy: TScanCleanupDetectionPolicy,
    publish: (results: IScanCleanupDetectionResult[], progress: TScanCleanupProgress, documentCanvasSignature: string) => void,
    log: TScanCleanupLog = () => undefined,
) {
    const fileSystem = dependencies.fileSystem;
    if (!fileSystem) {
        throw new Error('Scan cleanup detection requires injected filesystem capabilities');
    }
    // The document opens first: a scratch directory created before it has
    // nothing to release if opening throws, and only this function removes it.
    const document = await retention.openDocument(request);
    let scratchDir: string | null = null;
    let failure: unknown;
    try {
        const scratch = join(dependencies.getTempDir(), `scan-cleanup-rasters-${randomUUID()}-${process.pid}`);
        await fileSystem.mkdir(scratch, { recursive: true });
        scratchDir = scratch;
        const totalPages = await retention.pageCount(document, signal);
        const pageScope = resolveScanCleanupPageScopeLazy(undefined, totalPages);
        const pageSizeStore = await retention.pageSizeStore(document, signal);
        let resultStore: IScanCleanupDetectionResultStore | null = null;
        let recorder: IScanCleanupDetectionRecorder | null = null;
        let resultStoreTransferred = false;
        try {
            resultStore = await createFileBackedScanCleanupDetectionResultStore({
                fileSystem,
                rootDir: dependencies.getTempDir(),
                pageCount: totalPages,
            });
            dependencies.onResultStoreReady?.(resultStore);
            recorder = createScanCleanupDetectionRecorder({
                request,
                totalPages,
                resultStore,
                signal,
                rasterMaxPixels: policy.rasterMaxPixels,
                publish,
            });
            let outcome: Awaited<ReturnType<typeof runBatchedScanCleanupDetection>> | undefined;
            let runError: unknown;
            let hasRunError = false;
            let finalizeError: unknown;
            let hasFinalizeError = false;
            try {
                outcome = await runBatchedScanCleanupDetection(
                    request,
                    signal,
                    retention,
                    pageSizeStore,
                    recorder,
                    dependencies,
                    policy,
                    log,
                    document,
                    pageScope,
                    totalPages,
                    scratch,
                );
            } catch (error) {
                runError = error;
                hasRunError = true;
            } finally {
                if (dependencies.finalizeRasterSession !== undefined) {
                    try {
                        await dependencies.finalizeRasterSession();
                    } catch (error) {
                        finalizeError = error;
                        hasFinalizeError = true;
                    }
                }
            }
            if (hasRunError) {
                if (
                    hasFinalizeError &&
                    getUnprovenNativeTerminationDetail(finalizeError) !== undefined &&
                    getUnprovenNativeTerminationDetail(runError) === undefined
                ) {
                    throw finalizeError;
                }
                throw runError;
            }
            if (hasFinalizeError) {
                throw finalizeError;
            }
            resultStoreTransferred = true;
            return outcome!;
        } finally {
            // A failed run must not leave a throttled progress frame pending.
            recorder?.dispose();
            if (!resultStoreTransferred && resultStore !== null) {
                await resultStore.close().catch((error) => {
                    log('warn', `Could not close unreturned scan-cleanup result store: ${getErrorMessage(error)}`);
                });
            }
        }
    } catch (error) {
        failure = error;
        throw error;
    } finally {
        if (getUnprovenNativeTerminationDetail(failure) === undefined) {
            await retention.release(document).catch((error) => {
                log('warn', `Could not release scan-cleanup document: ${getErrorMessage(error)}`);
            });
        }
        if (scratchDir !== null && getUnprovenNativeTerminationDetail(failure) === undefined) {
            await preserveScanCleanupJsonEvidence(scratchDir, log, dependencies.evidenceDirectory, fileSystem).catch((error) => {
                log('warn', `Could not preserve scan-cleanup detection evidence: ${getErrorMessage(error)}`);
            });
            await fileSystem
                .rm(scratchDir, {
                    recursive: true,
                    force: true,
                })
                .catch((error) => {
                    log('warn', `Could not remove scan-cleanup detection scratch directory: ${getErrorMessage(error)}`);
                });
        }
    }
}
