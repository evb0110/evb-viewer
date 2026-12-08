import type {IPdfDocument, IPdfPage} from '@app/types/pdfDocument';
import pdfjsLib, {AnnotationMode, createPdfjsDocumentOptions, preparePdfjsBrowserRuntime} from '@app/services/pdfjs/runtimeLib';
import {createBrowserPdfBoxRaster, renderBrowserPdfRaster} from '@app/platform/browser-api/browserPdfRaster';
import {
    BrowserScanCleanupEngineError,
    type IPageRaster,
    type IScanCleanupPreviewPageInput,
} from '@app/platform/browser-api/browserScanCleanupJob';
import type {IBrowserSourceMrcLayers} from '@app/platform/browser-api/browserScanCleanupMrcLayers';
import {
    buildScanCleanupRasterCacheKey,
    createBrowserScanCleanupRasterCache,
    isCacheableScanCleanupRaster,
} from '@app/platform/browser-api/browserScanCleanupRasterCache';
import {
    retireIdleBrowserScanCleanupWorkers,
    runBrowserScanCleanupWorkerRequest,
} from '@app/platform/browser-api/browserScanCleanupWorkerClient';
import {
    createScanCleanupRendererPreview,
    type IScanCleanupRendererPreviewOwner,
} from '@app/platform/browser-api/createScanCleanupRendererPreview';
import {runWithRendererHeavyWork, type IRendererHeavyWorkHold} from '@app/platform/browser-api/rendererHeavyWork';
import {toTransferableUint8Array} from '@app/platform/browser/toTransferableUint8Array';
import {resolvePdfDefaultOptionalContentConfig} from '@app/platform/pdf-raster/layerPolicy';
import {
    PDF_RASTER_DEFAULT_MAX_AGGREGATE_READ_BYTES,
    PDF_RASTER_DEFAULT_MAX_SINGLE_RANGE_SPAN_BYTES,
    PDF_RASTER_DEFAULT_MAX_UNIQUE_RANGE_BYTES,
    PDF_RASTER_MAX_RANGE_READ_BYTES,
} from '@contracts/pdfRasterJob';
import type {
    IScanCleanupPlatformCapability,
    IScanCleanupPreviewDerivedMediaViewDescriptor,
    IScanCleanupPreviewPageFactsRequest,
    IScanCleanupPreviewRequest,
    TScanCleanupReadPreviewSourcePlaneRequest,
} from '@contracts/scan-cleanup/electronApiScanCleanup';
import {
    SCAN_CLEANUP_PREVIEW_MAX_DIMENSION_PX,
    SCAN_CLEANUP_PREVIEW_MAX_PIXELS,
    SCAN_CLEANUP_PREVIEW_MAX_PPM_BYTES,
} from '@contracts/scan-cleanup/previewPageInput';
import {deserializeScanCleanupDocumentCanvasAccumulator} from '@evb/scan-cleanup/core/policy/documentCanvas';
import {composeScanCleanupHostRasterRoi, resolveScanCleanupHostPageGeometry} from '@evb/scan-cleanup/core/policy/scanCleanupRasterPolicy';
import {resolveSourceMrcLayerRejection} from '@evb/scan-cleanup/core/policy/scanCleanupRepresentationPolicy';
import type {IPdfPageSize} from '@evb/scan-cleanup/core/types';
import {normalizePdfPageRotation, normalizePdfUserUnit} from '@pdf-core/popplerPageGeometry';

import {
    getDesktopScanCleanupPdfPageBorrow,
    registerDesktopScanCleanupPdfPageBorrow,
    type IScanCleanupBorrowedPdfPage,
    type IScanCleanupPdfPageBorrow,
} from '@app/utils/desktopScanCleanupPdfPageBorrow';
export {registerDesktopScanCleanupPdfPageBorrow, type IScanCleanupBorrowedPdfPage, type IScanCleanupPdfPageBorrow};

// Keep at most the selected page's working inputs (~24 MiB = two 4 MP P6 rasters).
const DESKTOP_SELECTED_PAGE_RASTER_CACHE_BYTES = 2 * SCAN_CLEANUP_PREVIEW_MAX_PPM_BYTES;
const TRANSIENT_MEDIA_VIEW_CHUNK_BYTES = Math.min(256 * 1024, PDF_RASTER_MAX_RANGE_READ_BYTES);

interface IPdfDataRangeTransportInstance {
    requestDataRange: (begin: number, end: number) => void;
    onDataRange: (begin: number, chunk: Uint8Array, isLast?: boolean) => void;
    abort?: () => void;
}

type TPdfDataRangeTransportCtor = new (
    length: number,
    initialData: Uint8Array | null,
    progressiveDone?: boolean,
) => IPdfDataRangeTransportInstance;

function createAbortError(message: string) {
    return new DOMException(message, 'AbortError');
}

function createTooLargeError(width: number, height: number) {
    return new BrowserScanCleanupEngineError(
        'too-large',
        `Scan cleanup page raster ${String(width)}x${String(height)} exceeds the preview limit`,
    );
}

async function probeBorrowedPdfPageSize(input: {
    pdfBorrow: IScanCleanupPdfPageBorrow | null;
    sourcePdfPath: string;
    documentRevision: string;
    pageNumber: number;
    renderBox: 'cropbox' | 'mediabox';
    signal: AbortSignal;
    onStale: () => void;
}): Promise<IPdfPageSize> {
    if (input.pdfBorrow === null) {
        throw createAbortError('Active PDF viewer borrow is unavailable for desktop scan-cleanup preview');
    }
    const borrowed = await input.pdfBorrow.borrowPage(input.sourcePdfPath, input.documentRevision, input.pageNumber, input.signal);
    try {
        input.signal.throwIfAborted();
        if (!borrowed.isCurrent()) {
            input.onStale();
            throw createAbortError('Borrowed PDF viewer document became stale');
        }
        const rawView =
            Array.isArray(borrowed.page.view) && borrowed.page.view.length === 4
                ? borrowed.page.view
                : borrowed.page.getViewport({scale: 1}).viewBox;
        if (
            !Array.isArray(rawView) ||
            rawView.length !== 4 ||
            !rawView.every((coord) => typeof coord === 'number' && Number.isFinite(coord))
        ) {
            throw new Error(`Borrowed PDF page ${String(input.pageNumber)} exposed invalid view geometry`);
        }
        const xPoints = Math.min(rawView[0]!, rawView[2]!);
        const yPoints = Math.min(rawView[1]!, rawView[3]!);
        const widthPoints = Math.abs(rawView[2]! - rawView[0]!);
        const heightPoints = Math.abs(rawView[3]! - rawView[1]!);
        if (widthPoints <= 0 || heightPoints <= 0) {
            throw new Error(`Borrowed PDF page ${String(input.pageNumber)} exposed empty view geometry`);
        }
        const rawUserUnit =
            typeof borrowed.page.userUnit === 'number' && Number.isFinite(borrowed.page.userUnit) && borrowed.page.userUnit > 0
                ? borrowed.page.userUnit
                : borrowed.page.getViewport({scale: 1}).userUnit;
        return {
            pageNumber: input.pageNumber,
            xPoints,
            yPoints,
            widthPoints,
            heightPoints,
            rotation: normalizePdfPageRotation(borrowed.page.rotate),
            userUnit: normalizePdfUserUnit(rawUserUnit),
            renderBox: input.renderBox,
        };
    } finally {
        borrowed.release();
    }
}

interface IRangeInterval {
    start: number;
    end: number;
}

export interface IDesktopMediaViewRangeLimits {
    maxRangeReadBytes?: number;
    maxAggregateReadBytes?: number;
    maxUniqueRangeBytes?: number;
    maxSingleRangeSpanBytes?: number;
}

function addUniqueByteInterval(intervals: IRangeInterval[], start: number, end: number): number {
    if (end <= start) {
        return 0;
    }
    let added = 0;
    let cursor = start;
    for (const existing of intervals) {
        if (existing.end <= cursor) {
            continue;
        }
        if (existing.start >= end) {
            break;
        }
        if (existing.start > cursor) {
            added += existing.start - cursor;
        }
        cursor = Math.max(cursor, existing.end);
        if (cursor >= end) {
            break;
        }
    }
    if (cursor < end) {
        added += end - cursor;
    }
    if (added === 0) {
        return 0;
    }
    intervals.push({start, end});
    intervals.sort((left, right) => left.start - right.start);
    const merged: IRangeInterval[] = [];
    for (const interval of intervals) {
        const last = merged[merged.length - 1];
        if (!last || interval.start > last.end) {
            merged.push({...interval});
        } else {
            last.end = Math.max(last.end, interval.end);
        }
    }
    intervals.splice(0, intervals.length, ...merged);
    return added;
}

async function paintBorrowedPdfPage(input: {
    pdfDocument: IPdfDocument;
    page: IPdfPage;
    pageSize: IPdfPageSize;
    dpi: number;
    maxPixels: number;
    signal: AbortSignal;
    region?: {x: number; y: number; width: number; height: number} | undefined;
    assertCurrent: () => void;
}): Promise<IPageRaster> {
    input.signal.throwIfAborted();
    input.assertCurrent();
    const resolvedOcg = await resolvePdfDefaultOptionalContentConfig(input.pdfDocument, 'display').catch(() => undefined);
    input.signal.throwIfAborted();
    input.assertCurrent();
    const renderBox = input.pageSize.renderBox === 'mediabox' ? 'mediabox' : 'cropbox';
    const plan = resolveScanCleanupHostPageGeometry(input.pageSize, input.dpi, renderBox);
    const composed = composeScanCleanupHostRasterRoi(plan, input.region);
    const {viewport, ...box} = createBrowserPdfBoxRaster(
        input.page,
        {
            ...plan.box,
            rotation: plan.rotation,
            userUnit: plan.userUnit,
        },
        plan.physicalDpi,
        composed.region,
    );
    if (box.width !== composed.expectedWidthPx || box.height !== composed.expectedHeightPx) {
        throw new Error(
            `Scan cleanup PDF.js fallback dimensions ${String(box.width)}x${String(box.height)} did not match host plan ${String(composed.expectedWidthPx)}x${String(composed.expectedHeightPx)}`,
        );
    }
    const painted = await renderBrowserPdfRaster(input.page, viewport, input.signal, {
        intent: 'display',
        annotationMode: AnnotationMode.DISABLE,
        ...(resolvedOcg === undefined ? {} : {optionalContentConfigPromise: Promise.resolve(resolvedOcg)}),
        maxPixels: Math.min(input.maxPixels, SCAN_CLEANUP_PREVIEW_MAX_PIXELS),
        maxDimensionPx: SCAN_CLEANUP_PREVIEW_MAX_DIMENSION_PX,
        region: box,
        tooLarge: createTooLargeError,
    });
    input.assertCurrent();
    input.signal.throwIfAborted();
    const ppm =
        painted.image instanceof Uint8Array
            ? toTransferableUint8Array(painted.image)
            : (
                  await runBrowserScanCleanupWorkerRequest(
                      'assemble-raster',
                      {image: painted.image},
                      input.signal,
                      undefined,
                      undefined,
                      undefined,
                      {keepWarmOnCancel: false},
                  )
              ).ppm;
    input.assertCurrent();
    return {ppm, width: box.width, height: box.height, dpi: plan.physicalDpi};
}

/**
 * Loads a transient range-only PDF.js document over a generation-bound
 * `remove-crop` derived view, paints the single requested page/ROI, and always
 * destroys the transient loading task before returning.
 */
async function renderOffCropMediaViewPage(input: {
    mediaView: IScanCleanupPreviewDerivedMediaViewDescriptor;
    readRange: (offset: number, length: number, signal: AbortSignal) => Promise<Uint8Array>;
    pageSize: IPdfPageSize;
    dpi: number;
    maxPixels: number;
    signal: AbortSignal;
    region?: {x: number; y: number; width: number; height: number} | undefined;
    assertCurrent: () => void;
    rangeLimits?: IDesktopMediaViewRangeLimits | undefined;
}): Promise<IPageRaster> {
    input.signal.throwIfAborted();
    await preparePdfjsBrowserRuntime();
    input.signal.throwIfAborted();
    const pdfjsWithTransport = pdfjsLib as typeof pdfjsLib & {PDFDataRangeTransport?: TPdfDataRangeTransportCtor};
    const Transport = pdfjsWithTransport.PDFDataRangeTransport;
    if (!Transport) {
        throw new Error('PDF.js range transport API is unavailable');
    }
    const maxRangeReadBytes = Math.min(
        input.rangeLimits?.maxRangeReadBytes ?? PDF_RASTER_MAX_RANGE_READ_BYTES,
        PDF_RASTER_MAX_RANGE_READ_BYTES,
    );
    const maxAggregateReadBytes = input.rangeLimits?.maxAggregateReadBytes ?? PDF_RASTER_DEFAULT_MAX_AGGREGATE_READ_BYTES;
    const maxUniqueRangeBytes = input.rangeLimits?.maxUniqueRangeBytes ?? PDF_RASTER_DEFAULT_MAX_UNIQUE_RANGE_BYTES;
    const maxSingleRangeSpanBytes = input.rangeLimits?.maxSingleRangeSpanBytes ?? PDF_RASTER_DEFAULT_MAX_SINGLE_RANGE_SPAN_BYTES;

    const {byteLength} = input.mediaView;
    const initialLength = Math.min(TRANSIENT_MEDIA_VIEW_CHUNK_BYTES, maxRangeReadBytes, byteLength);
    let aggregateReadBytes = 0;
    let uniqueReadBytes = 0;
    const uniqueIntervals: IRangeInterval[] = [];

    const checkAndCommitRangeBudget = (offset: number, length: number) => {
        if (aggregateReadBytes + length > maxAggregateReadBytes) {
            throw new RangeError(
                `Derived media-view aggregate read bytes (${String(aggregateReadBytes + length)}) exceeded cap (${String(maxAggregateReadBytes)})`,
            );
        }
        const provisional = uniqueIntervals.map((interval) => ({...interval}));
        const uniqueDelta = addUniqueByteInterval(provisional, offset, offset + length);
        if (uniqueReadBytes + uniqueDelta > maxUniqueRangeBytes) {
            throw new RangeError(
                `Derived media-view unique read bytes (${String(uniqueReadBytes + uniqueDelta)}) exceeded cap (${String(maxUniqueRangeBytes)})`,
            );
        }
        aggregateReadBytes += length;
        uniqueReadBytes += addUniqueByteInterval(uniqueIntervals, offset, offset + length);
    };

    checkAndCommitRangeBudget(0, initialLength);
    const initialData = await input.readRange(0, initialLength, input.signal);
    input.signal.throwIfAborted();

    const transport = new Transport(byteLength, initialData, false);
    const renderAbort = new AbortController();
    let rangeQueue = Promise.resolve();
    let failedError: Error | null = null;
    let rejectFailure: ((error: Error) => void) | null = null;
    let loadingTask: ReturnType<typeof pdfjsLib.getDocument> | null = null;
    const failurePromise = new Promise<never>((_resolve, reject) => {
        rejectFailure = reject;
    });
    failurePromise.catch(() => undefined);

    const failTransport = (error: unknown) => {
        if (failedError !== null) {
            return;
        }
        const err = error instanceof Error ? error : new Error(String(error));
        failedError = err;
        if (!renderAbort.signal.aborted) {
            renderAbort.abort(err);
        }
        transport.abort?.();
        rejectFailure?.(err);
        if (loadingTask !== null) {
            void loadingTask.destroy().catch(() => undefined);
        }
    };

    transport.requestDataRange = (begin: number, end: number) => {
        const previous = rangeQueue;
        let releaseSlot!: () => void;
        rangeQueue = new Promise<void>((resolve) => {
            releaseSlot = resolve;
        });
        void (async () => {
            try {
                await previous;
                if (renderAbort.signal.aborted || failedError !== null) {
                    return;
                }
                if (
                    !Number.isSafeInteger(begin) ||
                    !Number.isSafeInteger(end) ||
                    begin < 0 ||
                    end <= begin ||
                    end > byteLength ||
                    end - begin > maxSingleRangeSpanBytes
                ) {
                    throw new RangeError(
                        `Derived media-view range ${String(begin)}..${String(end)} is out of bounds or exceeds span cap ${String(maxSingleRangeSpanBytes)}`,
                    );
                }
                let cursor = begin;
                while (cursor < end) {
                    if (renderAbort.signal.aborted || failedError !== null) {
                        return;
                    }
                    const chunkStart = cursor;
                    const chunkLen = Math.min(maxRangeReadBytes, end - chunkStart);
                    checkAndCommitRangeBudget(chunkStart, chunkLen);
                    const chunk = await input.readRange(chunkStart, chunkLen, renderAbort.signal);
                    if (renderAbort.signal.aborted || failedError !== null) {
                        return;
                    }
                    if (chunk.byteLength === 0) {
                        throw new Error(`Derived media-view range read returned empty bytes at offset ${String(chunkStart)}`);
                    }
                    cursor = chunkStart + chunk.byteLength;
                    transport.onDataRange(begin, chunk, cursor >= end);
                }
            } catch (error) {
                failTransport(error);
            } finally {
                releaseSlot();
            }
        })();
    };

    loadingTask = pdfjsLib.getDocument({
        range: transport,
        rangeChunkSize: Math.min(TRANSIENT_MEDIA_VIEW_CHUNK_BYTES, maxRangeReadBytes),
        disableAutoFetch: true,
        disableStream: true,
        ...createPdfjsDocumentOptions(),
    });
    let rejectAbort: ((error: Error) => void) | null = null;
    const abortPromise = new Promise<never>((_resolve, reject) => {
        rejectAbort = reject;
    });
    abortPromise.catch(() => undefined);
    const onAbort = () => {
        const abortError =
            input.signal.reason instanceof Error ? input.signal.reason : createAbortError('Derived media-view render was aborted');
        if (!renderAbort.signal.aborted) {
            renderAbort.abort(abortError);
        }
        transport.abort?.();
        rejectAbort?.(abortError);
        void loadingTask?.destroy().catch(() => undefined);
    };
    if (input.signal.aborted) {
        onAbort();
    } else {
        input.signal.addEventListener('abort', onAbort, {once: true});
    }
    try {
        const pdfDocument = (await Promise.race([loadingTask.promise, failurePromise, abortPromise])) as IPdfDocument;
        if (failedError !== null) {
            throw failedError;
        }
        input.signal.throwIfAborted();
        const page = await Promise.race([pdfDocument.getPage(input.pageSize.pageNumber), failurePromise, abortPromise]);
        if (failedError !== null) {
            throw failedError;
        }
        try {
            return await Promise.race([
                paintBorrowedPdfPage({
                    pdfDocument,
                    page,
                    pageSize: input.pageSize,
                    dpi: input.dpi,
                    maxPixels: input.maxPixels,
                    signal: renderAbort.signal,
                    region: input.region,
                    assertCurrent: input.assertCurrent,
                }),
                failurePromise,
                abortPromise,
            ]);
        } finally {
            page.cleanup();
        }
    } finally {
        input.signal.removeEventListener('abort', onAbort);
        if (!renderAbort.signal.aborted) {
            renderAbort.abort(createAbortError('Derived media-view render finished'));
        }
        transport.abort?.();
        await loadingTask.destroy().catch(() => undefined);
        await rangeQueue.catch(() => undefined);
    }
}

export interface ICreateDesktopScanCleanupPreviewOptions {
    platform: IScanCleanupPlatformCapability;
    getPdfPageBorrow?: (ownerId: string) => IScanCleanupPdfPageBorrow | null;
    runHeavy?: <T>(signal: AbortSignal, work: (hold: IRendererHeavyWorkHold) => Promise<T>) => Promise<T>;
    mediaViewRangeLimits?: IDesktopMediaViewRangeLimits;
}

/**
 * Composes the shared renderer preview owner with desktop's thin native page-input
 * IPC (`getPreviewPageFacts` / `readPreviewSourcePlane`) and active PDF viewer
 * page borrow. Never reads a whole native working copy or touches browserDocumentStore.
 */
export function createDesktopScanCleanupRendererPreview(
    options: ICreateDesktopScanCleanupPreviewOptions,
): IScanCleanupRendererPreviewOwner {
    const selectedPageCache = createBrowserScanCleanupRasterCache(DESKTOP_SELECTED_PAGE_RASTER_CACHE_BYTES);
    let cachedPageIdentity: string | null = null;
    const getPdfPageBorrow = options.getPdfPageBorrow ?? ((ownerId: string) => getDesktopScanCleanupPdfPageBorrow(ownerId) ?? null);

    const dropSelectedPageCacheIfChanged = (nextIdentity: string) => {
        if (cachedPageIdentity !== nextIdentity) {
            selectedPageCache.clear();
            cachedPageIdentity = nextIdentity;
        }
    };

    return createScanCleanupRendererPreview({
        runHeavy: options.runHeavy ?? ((signal, work) => runWithRendererHeavyWork('scan-cleanup-preview', {signal}, work)),

        onInvalidateRef: (ref) => {
            selectedPageCache.invalidateByRef(ref);
            cachedPageIdentity = null;
        },

        onIdle: () => {
            selectedPageCache.clear();
            cachedPageIdentity = null;
            retireIdleBrowserScanCleanupWorkers();
        },

        async openPage(request: IScanCleanupPreviewRequest, signal: AbortSignal, hold: IRendererHeavyWorkHold) {
            const getPreviewPageFacts = options.platform.getPreviewPageFacts;
            const readPreviewSourcePlane = options.platform.readPreviewSourcePlane;
            if (typeof getPreviewPageFacts !== 'function' || typeof readPreviewSourcePlane !== 'function') {
                throw new BrowserScanCleanupEngineError('tools-unavailable', 'Native scan-cleanup preview inputs are unavailable');
            }
            if (!hold.isDesktopLeased || hold.leaseId === null || hold.generation === null) {
                throw createAbortError('Renderer heavy work lease is required for desktop preview');
            }
            const leaseId = hold.leaseId;
            const leaseGeneration = hold.generation;

            const pageIdentity = `${request.ownerId}\u0000${request.sourcePdfPath}\u0000${request.documentRevision}\u0000${String(request.pageNumber)}`;
            dropSelectedPageCacheIfChanged(pageIdentity);

            const factsRequest: IScanCleanupPreviewPageFactsRequest = {
                sourcePdfPath: request.sourcePdfPath,
                ownerId: request.ownerId,
                documentRevision: request.documentRevision,
                requestId: request.requestId,
                leaseId,
                leaseGeneration,
                pageNumber: request.pageNumber,
                options: request.options,
                ...(request.layoutByPage === undefined ? {} : {layoutByPage: request.layoutByPage}),
                ...(request.layoutDetectionComplete === undefined ? {} : {layoutDetectionComplete: request.layoutDetectionComplete}),
                ...(request.detectionResultStoreId === undefined ? {} : {detectionResultStoreId: request.detectionResultStoreId}),
                ...(request.pagePlanEvidenceByPage === undefined ? {} : {pagePlanEvidenceByPage: request.pagePlanEvidenceByPage}),
                ...(request.pagePlanEvidence === undefined ? {} : {pagePlanEvidence: request.pagePlanEvidence}),
                ...(request.sourcePageMetadata === undefined ? {} : {sourcePageMetadata: request.sourcePageMetadata}),
                ...(request.detail === undefined ? {} : {detail: true}),
            };

            const facts = await getPreviewPageFacts(factsRequest, {signal});
            signal.throwIfAborted();
            if (facts.status === 'unavailable') {
                if (facts.reason === 'tools-unavailable') {
                    throw new BrowserScanCleanupEngineError('tools-unavailable', facts.detail ?? 'Scan cleanup tools are unavailable');
                }
                if (facts.reason === 'source-stale') {
                    throw Object.assign(new Error(facts.detail ?? 'Scan cleanup preview source revision is stale'), {
                        code: 'SOURCE_STALE',
                    });
                }
                throw createAbortError(`Scan cleanup preview page facts unavailable: ${facts.reason}`);
            }

            const inputGeneration = facts.inputGeneration;
            let pageStale = false;
            const assertPageCurrent = () => {
                if (pageStale || signal.aborted) {
                    throw createAbortError('Scan cleanup preview page input became stale');
                }
            };

            const plannedRequest: IScanCleanupPreviewRequest = {
                ...request,
                ...(facts.pagePlanEvidence === undefined ? {} : {pagePlanEvidence: facts.pagePlanEvidence}),
                ...(facts.sourcePageMetadata === undefined ? {} : {sourcePageMetadata: facts.sourcePageMetadata}),
            };

            const pageSize: IPdfPageSize =
                facts.pageSize ??
                (await probeBorrowedPdfPageSize({
                    pdfBorrow: getPdfPageBorrow(request.ownerId),
                    sourcePdfPath: request.sourcePdfPath,
                    documentRevision: request.documentRevision,
                    pageNumber: request.pageNumber,
                    renderBox: facts.selectedBox,
                    signal,
                    onStale: () => {
                        pageStale = true;
                    },
                }));

            const accumulator =
                facts.canvasAccumulator === undefined ? null : deserializeScanCleanupDocumentCanvasAccumulator(facts.canvasAccumulator);

            const commonPlaneIdentity = {
                sourcePdfPath: request.sourcePdfPath,
                ownerId: request.ownerId,
                documentRevision: request.documentRevision,
                requestId: request.requestId,
                leaseId,
                leaseGeneration,
                inputGeneration,
                pageNumber: request.pageNumber,
            };

            const pageInput: IScanCleanupPreviewPageInput = {
                totalPages: facts.totalPages,
                pageSize,
                previewDpi: facts.previewDpi,
                pageSourceDpi: facts.pageSourceDpi,
                facingPair: facts.facingPair,
                sourceDpiCandidate: facts.sourceDpiCandidate ?? undefined,
                sourceRasterDetected: facts.sourceRasterDetected,
                sourceHasBilevelLayer: facts.dominantRaster?.hasBilevelLayer === true,
                sourceBackgroundDpi: facts.dominantRaster?.backgroundDpi,
                dominantRaster: facts.dominantRaster,
                accumulator,
                rasterizedByMatching: facts.rasterizedByMatching,
                warningEvents: facts.warningEvents,
                serializeRawEncode: true,
                keepWarmOnCancel: false,
                assertCurrent: async () => {
                    assertPageCurrent();
                },
                renderRaster: async (targetPageSize, dpi, maxPixels, rasterSignal, region) => {
                    rasterSignal.throwIfAborted();
                    assertPageCurrent();
                    const cappedMaxPixels = Math.min(maxPixels, SCAN_CLEANUP_PREVIEW_MAX_PIXELS);
                    const cacheKey = isCacheableScanCleanupRaster(dpi, region)
                        ? buildScanCleanupRasterCacheKey({
                              ref: request.sourcePdfPath,
                              revision: request.documentRevision,
                              pageSize: targetPageSize,
                              dpi,
                          })
                        : null;
                    const cached = cacheKey === null ? null : selectedPageCache.get(cacheKey);
                    if (cached !== null) {
                        const {width, height} = cached.raster;
                        if (
                            width > SCAN_CLEANUP_PREVIEW_MAX_DIMENSION_PX ||
                            height > SCAN_CLEANUP_PREVIEW_MAX_DIMENSION_PX ||
                            width * height > cappedMaxPixels
                        ) {
                            throw createTooLargeError(width, height);
                        }
                        return cached.raster;
                    }

                    const storeIfCacheable = (raster: IPageRaster) => {
                        if (cacheKey !== null) {
                            selectedPageCache.set(cacheKey, raster, null);
                        }
                        return raster;
                    };

                    // 1. Try bounded <=4 MP Op 47 exact P6 from main under the active window lease.
                    const exactRequest: TScanCleanupReadPreviewSourcePlaneRequest = {
                        kind: 'exactRaster',
                        ...commonPlaneIdentity,
                        physicalDpi: dpi,
                        renderBox: targetPageSize.renderBox === 'mediabox' ? 'mediabox' : 'cropbox',
                        ...(region === undefined ? {} : {roi: region}),
                    };
                    const exactResult = await readPreviewSourcePlane(exactRequest, {signal: rasterSignal});
                    rasterSignal.throwIfAborted();
                    if (exactResult.kind !== 'exactRaster') {
                        throw new Error('Unexpected scan-cleanup preview source-plane response kind');
                    }
                    if (exactResult.status === 'unavailable') {
                        pageStale = true;
                        throw createAbortError(`Exact raster input unavailable: ${exactResult.reason}`);
                    }
                    if (exactResult.status === 'rendered') {
                        if (
                            exactResult.width > SCAN_CLEANUP_PREVIEW_MAX_DIMENSION_PX ||
                            exactResult.height > SCAN_CLEANUP_PREVIEW_MAX_DIMENSION_PX ||
                            exactResult.width * exactResult.height > cappedMaxPixels ||
                            exactResult.ppm.byteLength > SCAN_CLEANUP_PREVIEW_MAX_PPM_BYTES
                        ) {
                            throw createTooLargeError(exactResult.width, exactResult.height);
                        }
                        return storeIfCacheable({
                            ppm: toTransferableUint8Array(exactResult.ppm),
                            width: exactResult.width,
                            height: exactResult.height,
                            dpi: exactResult.dpi,
                        });
                    }

                    // 2. Op 47 declined: paint via PDF.js in the visible renderer.
                    // Off-crop MediaBox uses a transient range-backed remove-crop derived view.
                    if (exactResult.mediaView !== undefined) {
                        const mediaView = exactResult.mediaView;
                        const rendered = await renderOffCropMediaViewPage({
                            mediaView,
                            readRange: async (offset, length, rangeSignal) => {
                                const rangeResult = await readPreviewSourcePlane(
                                    {
                                        kind: 'mediaViewRange',
                                        ...commonPlaneIdentity,
                                        viewId: mediaView.viewId,
                                        offset,
                                        length,
                                    },
                                    {signal: rangeSignal},
                                );
                                if (rangeResult.kind !== 'mediaViewRange') {
                                    throw new Error('Unexpected scan-cleanup media-view range response kind');
                                }
                                if (rangeResult.status === 'unavailable') {
                                    pageStale = true;
                                    throw createAbortError(`Derived media-view unavailable: ${rangeResult.reason}`);
                                }
                                return rangeResult.bytes;
                            },
                            pageSize: targetPageSize,
                            dpi,
                            maxPixels: cappedMaxPixels,
                            signal: rasterSignal,
                            region,
                            assertCurrent: assertPageCurrent,
                            rangeLimits: options.mediaViewRangeLimits,
                        });
                        return storeIfCacheable(rendered);
                    }

                    // Normal CropBox fallback: borrow the page transiently from the active PDF viewer.
                    const pdfBorrow = getPdfPageBorrow(request.ownerId);
                    if (pdfBorrow === null) {
                        throw createAbortError('Active PDF viewer borrow is unavailable for desktop scan-cleanup preview');
                    }
                    const borrowed = await pdfBorrow.borrowPage(
                        request.sourcePdfPath,
                        request.documentRevision,
                        targetPageSize.pageNumber,
                        rasterSignal,
                    );
                    try {
                        const rendered = await paintBorrowedPdfPage({
                            pdfDocument: borrowed.pdfDocument,
                            page: borrowed.page,
                            pageSize: targetPageSize,
                            dpi,
                            maxPixels: cappedMaxPixels,
                            signal: rasterSignal,
                            region,
                            assertCurrent: () => {
                                assertPageCurrent();
                                if (!borrowed.isCurrent()) {
                                    pageStale = true;
                                    throw createAbortError('Borrowed PDF viewer document became stale');
                                }
                            },
                        });
                        return storeIfCacheable(rendered);
                    } finally {
                        // Release the transient lease without calling page.cleanup() on the shared viewer proxy.
                        borrowed.release();
                    }
                },
                extractPreviewMrc: async (targetPageSize, mrcSignal) => {
                    mrcSignal.throwIfAborted();
                    assertPageCurrent();
                    const mrcResult = await readPreviewSourcePlane(
                        {
                            kind: 'mrc',
                            ...commonPlaneIdentity,
                            renderBox: targetPageSize.renderBox === 'mediabox' ? 'mediabox' : 'cropbox',
                        },
                        {signal: mrcSignal},
                    );
                    mrcSignal.throwIfAborted();
                    if (mrcResult.kind !== 'mrc') {
                        throw new Error('Unexpected scan-cleanup preview MRC response kind');
                    }
                    if (mrcResult.status === 'unavailable') {
                        pageStale = true;
                        throw createAbortError(`Preview MRC input unavailable: ${mrcResult.reason}`);
                    }
                    if (mrcResult.status === 'declined') {
                        return null;
                    }
                    const extracted: IBrowserSourceMrcLayers = {
                        backgroundDpi: mrcResult.backgroundDpi,
                        foregroundDpi: mrcResult.foregroundDpi,
                        foregroundWidth: mrcResult.foregroundWidth,
                        foregroundHeight: mrcResult.foregroundHeight,
                        selectionMaskDecode: mrcResult.selectionMaskDecode,
                        trustedMrc: {
                            selection: mrcResult.selection,
                            selectionEncoding: mrcResult.selectionEncoding,
                            background: mrcResult.background,
                        },
                        // Foreground stream bytes stay main-side; preview WASM only uses selection + background + geometry.
                        foreground: new Uint8Array(0),
                    };
                    return resolveSourceMrcLayerRejection(targetPageSize, extracted) === undefined ? extracted : null;
                },
            };

            return {
                plannedRequest,
                pageInput,
                release: () => {
                    pageStale = true;
                },
            };
        },
    });
}
