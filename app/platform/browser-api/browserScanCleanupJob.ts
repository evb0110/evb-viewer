import type {IPdfDocument} from '@app/types/pdfDocument';
import {AnnotationMode} from '@app/services/pdfjs/runtimeLib';
import {resolvePdfDefaultOptionalContentConfig} from '@app/platform/pdf-raster/layerPolicy';
import {createBrowserPdfBoxRaster, renderBrowserPdfRaster} from '@app/platform/browser-api/browserPdfRaster';
import {
    estimateBrowserScanCleanupEngineBytes,
    runBrowserScanCleanupWorkerRequest,
    warmBrowserRasterIoPngWasm,
} from '@app/platform/browser-api/browserScanCleanupWorkerClient';
import {resolveBrowserPageLanes} from '@app/platform/browser-api/browserWorkerClient';
import type {TBrowserHeavyWorkerPriority} from '@app/platform/browser-api/browserWorkerAdmission';
import {BrowserPageOpsWorkerUnavailableError, runBrowserPageOpsWorkerRequest} from '@app/platform/browser-api/browserPageOpsWorkerClient';
import {
    browserScanCleanupRasterCache,
    buildScanCleanupRasterCacheKey,
    isCacheableScanCleanupRaster,
} from '@app/platform/browser-api/browserScanCleanupRasterCache';
import {isBrowserPageOpsWasmFailure} from '@contracts/browserPageOpsWorker';
import {toTransferableUint8Array} from '@app/platform/browser/toTransferableUint8Array';
import type {
    IScanCleanupDocumentCanvasPlan,
    IScanCleanupPreviewRequest,
    IScanCleanupRawPreviewEvent,
    TScanCleanupPreviewWireResult,
} from '@contracts/scan-cleanup/electronApiScanCleanup';
import {resolveScanCleanupEffectiveOutputMode} from '@contracts/scan-cleanup/electronApiScanCleanup';
import {attachScanCleanupPageOverrideDefaults, getScanCleanupPageOverride} from '@contracts/scan-cleanup/scanCleanupPageOverrides';
import {
    decodeNativeScanCleanupPreviewOutputMetadataJson,
    decodeNativeScanCleanupPreviewPageMetadataJson,
    validateScanCleanupAnalysisJobs,
    type TNativeScanCleanupPreviewOutputArtifactMetadataV3,
} from '@contracts/scan-cleanup/nativeArtifactCodecs';
import type {
    IScanCleanupWasmAnalyzeResult,
    IScanCleanupWasmPageResult,
    IScanCleanupWasmRenderPreviewRequest,
    IScanCleanupWasmSubPageProgress,
    TScanCleanupEncodedRaster,
} from '@contracts/scan-cleanup/browserScanCleanupWasm';
import type {
    AnalysisJob,
    CanvasScope,
    DocumentCanvas,
    RenderMode,
    WasmAnalysisPageV3,
    WasmAnalyzePageRequestV2,
    WasmPageAnalysisV3,
} from '@contracts/scan-cleanup/nativeWire.generated';
import type {TScanCleanupWasmOutcome} from '@contracts/scan-cleanup/browserScanCleanupWorker';
import {SCAN_CLEANUP_MAX_DIMENSION_PX} from '@contracts/scan-cleanup/inputLimits';
import type {TScanCleanupWarningEvent} from '@contracts/scan-cleanup/nativeProtocolV3';
import {
    buildScanCleanupPdfPageGeometry,
    detectPageRasterFromPageSize,
    type IDetectedPageRaster,
    type IPdfPageSize,
    type IScanCleanupDetectionResultStore,
} from '@evb/scan-cleanup/core/types';
import {
    buildScanCleanupCanvasAccumulator,
    resolveScanCleanupPreviewCanvasLeafEvidence,
} from '@evb/scan-cleanup/core/scanCleanupConversionPlan';
import {
    PREVIEW_DPI,
    resolvePagePreviewDpi,
    resolvePreviewProcessingDpi,
    resolveScanCleanupPreviewAnalysisDpi,
    SCAN_CLEANUP_PREVIEW_MAX_DIMENSION_PX,
    SCAN_CLEANUP_PREVIEW_MAX_PIXELS,
} from '@evb/scan-cleanup/core/policy/scanCleanupRasterPolicy';
import {
    createScanCleanupPreviewDocumentFacts,
    DEFAULT_SOURCE_DPI,
    isBasePreviewEnlargedForDetail,
    isBasePreviewOutputEnlarged,
    planScanCleanupDetailPreview,
    projectScanCleanupDetailOutputMetadata,
    projectScanCleanupLosslessPreview,
    projectScanCleanupPreviewOutputMetadata,
    projectScanCleanupPreviewPageMetadata,
    resolveFallbackDetailDpi,
    resolveScanCleanupPreviewPageFacts,
    scanCleanupPageNeedsMatchedResample,
    type TScanCleanupPreviewBaseOutputs,
} from '@evb/scan-cleanup/core/policy/scanCleanupPreviewPolicy';
import {
    resolveScanCleanupManifestPageOptions,
    serializeScanCleanupManifestDocumentPrior,
    type IScanCleanupManifestPageFacts,
} from '@evb/scan-cleanup/core/policy/scanCleanupManifestPagePolicy';
import {
    resolveScanCleanupMatchedSizeReviewFromAccumulator,
    resolveScanCleanupPreviewCanvasPlan,
    type IScanCleanupDocumentCanvasAccumulator,
} from '@evb/scan-cleanup/core/policy/documentCanvas';
import {createScanCleanupMatchedSizeSignature} from '@contracts/scan-cleanup/createScanCleanupDetectionSignature';
import {resolveReusablePagePlan} from '@evb/scan-cleanup/core/policy/effectiveOptions';
import {runBoundedRasterProducerConsumer} from '@evb/scan-cleanup/core/streamingRasterHandoff';
import {
    resolveSourceMrcReuseRejection,
    shouldExtractTrustedMrcForeground,
} from '@evb/scan-cleanup/core/policy/scanCleanupRepresentationPolicy';
import {extractBrowserPreviewMrcLayers, type IBrowserSourceMrcLayers} from '@app/platform/browser-api/browserScanCleanupMrcLayers';
import type {TBrowserScanCleanupEngineRole} from '@app/platform/browser-api/browserScanCleanupWorkerClient';
import type {IPageRasterDetectionResult} from '@evb/scan-cleanup/core/sourceRasterFacts';

/**
 * One immutable revision of a source document, opened once for every page a
 * cleanup operation reads: its page records, the ones desktop's page-size
 * sidecar writes, and the PDF.js document its rasters are painted from.
 */
export interface IBrowserScanCleanupSource {
    ref: string;
    revision: string;
    pageSizes: readonly IPdfPageSize[];
    /** The page-ops module that inspected this source, as its worker identified it. */
    pageOpsEngineSha256: string | null;
    /** Pages whose images the inventory could not all measure. */
    incompleteRasterPages: ReadonlySet<number>;
    /** Verifies this source's pinned revision instance and byte epoch are still current. */
    assertCurrent?: () => Promise<void>;
    /** The whole document's raster facts, as desktop reduces its pdfimages listing. */
    rasterFacts: IPageRasterDetectionResult;
    /** Pages carrying any annotation, links and widgets included. */
    annotatedPages: ReadonlySet<number>;
    /** The revision's Blob, which the page-ops engine reads by range and rasterizes as pdftoppm does. */
    source?: Blob;
    /** Refreshes `source` after verifying the borrowed revision is still current (recovers from stale OPFS File handles). */
    refreshSource?: () => Promise<Blob>;
    /** The page-ops session this revision's inspection parsed it under, which its rasters reuse; absent once closed. */
    readonly sessionId?: number | undefined;
    /** Paints the pages the page-ops engine does not rasterize. */
    pdf: IPdfDocument;
}

/** A page raster the engine reads: a binary PPM and its size and resolution. */
export interface IPageRaster {
    ppm: Uint8Array<ArrayBuffer>;
    width: number;
    height: number;
    dpi: number;
}

/**
 * What a detail render of this base needs: the base's source raster and each
 * output's metadata and cleaned composite, as desktop keeps them on disk.
 */
export interface IBrowserScanCleanupPreviewBase {
    /** The page view the base rendered, so a detail renders the same pixels. */
    pageSize: IPdfPageSize;
    /** The displayed original's size and resolution. */
    raw: Omit<IPageRaster, 'ppm'>;
    /** The cleanup input the base rendered at its render resolution. */
    source: IPageRaster;
    sourceDpiCandidate: number | undefined;
    sourceRasterDetected: boolean;
    outputMode: TNativeScanCleanupPreviewOutputArtifactMetadataV3['outputMode'] | undefined;
    outputs: TScanCleanupPreviewBaseOutputs;
    metadataJsonByHalf: Partial<Record<string, string>>;
    cleanedByHalf: Partial<Record<string, Uint8Array>>;
    pageMetadata: Extract<TScanCleanupPreviewWireResult, {pageMetadata: unknown}>['pageMetadata'];
    totalPages: number;
}

export class BrowserScanCleanupEngineError extends Error {
    public constructor(
        public readonly code: string,
        message: string,
    ) {
        super(message);
        this.name = 'BrowserScanCleanupEngineError';
    }
}

export function unwrapBrowserScanCleanupOutcome<TResult>(outcome: TScanCleanupWasmOutcome<TResult>): TResult {
    if (outcome.status === 'failed') {
        throw new BrowserScanCleanupEngineError(outcome.error.code, outcome.error.message);
    }
    return outcome.result;
}

/** Renders a cleanup raster (page-ops first, PDF.js fallback). */
export async function renderPageRaster(
    source: IBrowserScanCleanupSource,
    pageSize: IPdfPageSize,
    dpi: number,
    maxPixels: number,
    signal: AbortSignal,
    region?: {x: number; y: number; width: number; height: number},
    onEngineIdentity?: (sha256: string) => void,
    admissionPriority: TBrowserHeavyWorkerPriority = 'interactive',
): Promise<IPageRaster> {
    const cacheKey = isCacheableScanCleanupRaster(dpi, region)
        ? buildScanCleanupRasterCacheKey({ref: source.ref, revision: source.revision, pageSize, dpi})
        : null;
    const tooLarge = (width: number, height: number) =>
        new BrowserScanCleanupEngineError(
            'too-large',
            `Scan cleanup page raster ${String(width)}x${String(height)} exceeds the engine's limits`,
        );
    const cached = cacheKey === null ? null : browserScanCleanupRasterCache.get(cacheKey);
    if (cached !== null) {
        const {width, height} = cached.raster;
        if (width > SCAN_CLEANUP_MAX_DIMENSION_PX || height > SCAN_CLEANUP_MAX_DIMENSION_PX || width * height > maxPixels) {
            throw tooLarge(width, height);
        }
        if (cached.pageOpsEngineSha256 !== null) {
            onEngineIdentity?.(cached.pageOpsEngineSha256);
        }
        return cached.raster;
    }
    let engineSha256: string | null = null;
    const cacheRaster = (raster: IPageRaster) => {
        if (cacheKey !== null) {
            browserScanCleanupRasterCache.set(cacheKey, raster, engineSha256);
        }
        return raster;
    };
    const runRaster = (blob: Blob) =>
        runBrowserPageOpsWorkerRequest(
            'renderScanCleanupRaster',
            {
                source: blob,
                ...(source.sessionId === undefined ? {} : {sessionId: source.sessionId}),
                request: {
                    pageNumber: pageSize.pageNumber,
                    dpi,
                    renderBox: pageSize.renderBox === 'mediabox' ? ('mediaBox' as const) : ('cropBox' as const),
                    ...(region === undefined ? {} : {slice: region}),
                    maxPixels,
                },
            },
            {
                signal,
                requireWorker: true,
                admissionPriority,
                onEngineIdentity: (sha256) => {
                    engineSha256 = sha256;
                    onEngineIdentity?.(sha256);
                },
            },
        ).catch((error: unknown) => {
            // Without a page-ops worker, PDF.js paints the page.
            if (error instanceof BrowserPageOpsWorkerUnavailableError) {
                return null;
            }
            throw error;
        });
    // A source without its Blob is painted by PDF.js.
    const rendered =
        source.source === undefined
            ? null
            : await runRaster(source.source).catch(async (error: unknown) => {
                  // Refresh a stale OPFS File handle once if the revision is still current.
                  const isStale =
                      error instanceof Error &&
                      (error.name === 'NotReadableError' ||
                          Reflect.get(error, 'code') === 'NotReadableError' ||
                          error.message.includes('NotReadableError'));
                  if (isStale && source.refreshSource && !signal.aborted) {
                      return runRaster(await source.refreshSource());
                  }
                  throw error;
              });
    // The wire schema holds a rendered page's bytes to its P6 header and size; only an exact one replaces PDF.js.
    if (
        rendered !== null &&
        !isBrowserPageOpsWasmFailure(rendered) &&
        rendered.report.status === 'rendered' &&
        rendered.report.compatibility === 'exact'
    ) {
        const {width, height} = rendered.report;
        if (width > SCAN_CLEANUP_MAX_DIMENSION_PX || height > SCAN_CLEANUP_MAX_DIMENSION_PX) {
            throw tooLarge(width, height);
        }
        return cacheRaster({ppm: toTransferableUint8Array(rendered.data), width, height, dpi});
    }
    signal.throwIfAborted();
    const page = await source.pdf.getPage(pageSize.pageNumber);
    try {
        const optionalContentConfigPromise = resolvePdfDefaultOptionalContentConfig(source.pdf, 'display')
            .then((config) => config)
            .catch(() => undefined);
        const resolvedOcg = await optionalContentConfigPromise;
        signal.throwIfAborted();
        const {viewport, ...box} = createBrowserPdfBoxRaster(page, pageSize, dpi, region);
        const painted = await renderBrowserPdfRaster(page, viewport, signal, {
            intent: 'display',
            annotationMode: AnnotationMode.DISABLE,
            ...(resolvedOcg === undefined ? {} : {optionalContentConfigPromise: Promise.resolve(resolvedOcg)}),
            maxPixels,
            maxDimensionPx: SCAN_CLEANUP_MAX_DIMENSION_PX,
            region: box,
            tooLarge,
        });
        const ppm =
            painted.image instanceof Uint8Array
                ? toTransferableUint8Array(painted.image)
                : (await runBrowserScanCleanupWorkerRequest('assemble-raster', {image: painted.image}, signal)).ppm;
        return cacheRaster({ppm, width: box.width, height: box.height, dpi});
    } finally {
        page.cleanup();
    }
}

/** The page's compact-layer facts, as desktop reads them from pdfimages. */
export function sourceLayerFacts(source: IBrowserScanCleanupSource, pageNumber: number) {
    const raster = source.rasterFacts.rasterByPage.get(pageNumber);
    return {
        sourceHasBilevelLayer: raster?.hasBilevelLayer === true,
        ...(raster?.backgroundDpi === undefined ? {} : {sourceBackgroundDpi: raster.backgroundDpi}),
    };
}

/** A copy for the worker, which takes over every buffer it is sent. */
function copy(bytes: Uint8Array): Uint8Array<ArrayBuffer> {
    return new Uint8Array(bytes);
}

/** The document facts a preview of one recorded page starts from, as desktop measures them. */
function readDocumentFacts(source: IBrowserScanCleanupSource, pageSize: IPdfPageSize | undefined) {
    const facts = createScanCleanupPreviewDocumentFacts();
    for (const page of source.pageSizes) {
        facts.add(page);
    }
    return resolveScanCleanupPreviewPageFacts(facts.seal(), pageSize);
}

/**
 * Thin host-agnostic source adapter for a single previewed page: both browser
 * (Blob-backed) and desktop (native page-input + active viewer borrow) supply
 * this shape so the preview pipeline has one shared implementation.
 */
export interface IScanCleanupPreviewPageInput {
    readonly totalPages: number;
    readonly pageSize: IPdfPageSize;
    readonly previewDpi: number;
    readonly pageSourceDpi: number | undefined;
    readonly facingPair: boolean;
    readonly sourceDpiCandidate: number | undefined;
    readonly sourceRasterDetected: boolean;
    readonly sourceHasBilevelLayer: boolean;
    readonly sourceBackgroundDpi: number | undefined;
    readonly dominantRaster: IDetectedPageRaster | undefined;
    readonly accumulator: IScanCleanupDocumentCanvasAccumulator | null;
    readonly rasterizedByMatching: boolean;
    readonly warningEvents: readonly TScanCleanupWarningEvent[];
    readonly renderRaster: (
        pageSize: IPdfPageSize,
        dpi: number,
        maxPixels: number,
        signal: AbortSignal,
        region?: {x: number; y: number; width: number; height: number},
    ) => Promise<IPageRaster>;
    readonly extractPreviewMrc?: ((pageSize: IPdfPageSize, signal: AbortSignal) => Promise<IBrowserSourceMrcLayers | null>) | undefined;
    readonly assertCurrent?: (() => Promise<void>) | undefined;
    /** Desktop preview serializes raw PNG encode before cleanup to stay inside its single coarse heavy lane. */
    readonly serializeRawEncode?: boolean | undefined;
    /** Desktop preview disables warm worker drain on cancellation so aborted workers terminate promptly. */
    readonly keepWarmOnCancel?: boolean | undefined;
}

export interface IRenderBrowserScanCleanupPreviewInput {
    request: IScanCleanupPreviewRequest;
    /** Browser callers supply `source`; shared/desktop callers supply `pageInput`. */
    source?: IBrowserScanCleanupSource | undefined;
    pageInput?: IScanCleanupPreviewPageInput | undefined;
    signal: AbortSignal;
    /** The base preview of this page under the same identity, for a detail request. */
    base: IBrowserScanCleanupPreviewBase | null;
    detectionResultStore?: IScanCleanupDetectionResultStore;
    emitRaw: (event: IScanCleanupRawPreviewEvent) => void;
}

export interface IBrowserScanCleanupPreviewRendering {
    result: TScanCleanupPreviewWireResult;
    /** Set when this render is a base a later detail can refine. */
    base: IBrowserScanCleanupPreviewBase | null;
}

export async function resolveBrowserPreviewPageInput(
    request: IScanCleanupPreviewRequest,
    source: IBrowserScanCleanupSource,
    detectionResultStore: IScanCleanupDetectionResultStore | undefined,
    signal: AbortSignal,
): Promise<IScanCleanupPreviewPageInput> {
    const totalPages = source.pageSizes.length;
    const recordedPageSize = source.pageSizes[request.pageNumber - 1];
    if (recordedPageSize === undefined) {
        throw new RangeError(`Scan cleanup preview page ${String(request.pageNumber)} is outside the document`);
    }
    const pageSize: IPdfPageSize =
        request.sourcePageMetadata?.renderBox === 'mediabox'
            ? {
                  ...recordedPageSize,
                  xPoints: request.sourcePageMetadata.xPoints,
                  yPoints: request.sourcePageMetadata.yPoints,
                  widthPoints: request.sourcePageMetadata.widthPoints,
                  heightPoints: request.sourcePageMetadata.heightPoints,
                  renderBox: 'mediabox',
              }
            : recordedPageSize;
    const facts = readDocumentFacts(source, recordedPageSize);
    const pageRaster = detectPageRasterFromPageSize(pageSize);
    const dominantRaster = source.rasterFacts.rasterByPage.get(request.pageNumber) ?? pageRaster;
    const sourceDpiCandidate = dominantRaster?.dpi;
    let previewDpi = facts.previewDpi;
    let pageSourceDpi = facts.pageSourceDpi;
    if (!request.options.matchPageSize && sourceDpiCandidate !== undefined) {
        previewDpi = Math.min(PREVIEW_DPI, sourceDpiCandidate);
        pageSourceDpi = sourceDpiCandidate;
    }
    const accumulator = request.options.matchPageSize
        ? await buildScanCleanupCanvasAccumulator(
              source.pageSizes,
              resolveScanCleanupPreviewCanvasLeafEvidence(request, detectionResultStore !== undefined),
              detectionResultStore,
              signal,
          )
        : null;
    const canvasPlan = resolveScanCleanupPreviewCanvasPlan({
        accumulator,
        previewDpi,
        pagePreviewRenderDpi: resolvePagePreviewDpi(pageSize, Math.min(PREVIEW_DPI, pageSourceDpi ?? previewDpi)),
        options: request.options,
        layoutEvidenceComplete: request.layoutDetectionComplete === true,
        rasterMaxPixels: SCAN_CLEANUP_PREVIEW_MAX_PIXELS,
    });
    const rasterizedByMatching =
        canvasPlan.matchingCanvas !== null &&
        source.pageSizes.some((page) =>
            scanCleanupPageNeedsMatchedResample({
                page,
                carriesRaster: detectPageRasterFromPageSize(page) !== undefined,
                canvas: canvasPlan.matchingCanvas!,
                options: request.options,
                layoutByPage: request.layoutByPage,
            }),
        );
    const layerFacts = sourceLayerFacts(source, request.pageNumber);
    return {
        totalPages,
        pageSize,
        previewDpi,
        pageSourceDpi,
        facingPair: facts.facingPair,
        sourceDpiCandidate,
        sourceRasterDetected: dominantRaster !== undefined,
        sourceHasBilevelLayer: layerFacts.sourceHasBilevelLayer,
        sourceBackgroundDpi: layerFacts.sourceBackgroundDpi,
        dominantRaster,
        accumulator,
        rasterizedByMatching,
        warningEvents: [],
        renderRaster: (targetPageSize, dpi, maxPixels, rasterSignal, region) =>
            renderPageRaster(source, targetPageSize, dpi, Math.min(maxPixels, SCAN_CLEANUP_PREVIEW_MAX_PIXELS), rasterSignal, region),
        extractPreviewMrc: (targetPageSize, mrcSignal) => extractBrowserPreviewMrcLayers(source, targetPageSize, mrcSignal),
        ...(source.assertCurrent === undefined ? {} : {assertCurrent: source.assertCurrent}),
    };
}

/** Renders one workspace preview page or detail tile using the shared preview policy. */
export async function renderBrowserScanCleanupWorkspacePreview(
    input: IRenderBrowserScanCleanupPreviewInput,
): Promise<IBrowserScanCleanupPreviewRendering> {
    const {request, signal} = input;
    attachScanCleanupPageOverrideDefaults(request.options.pageOverrides, request.options.pageOverrideDefaults, request.options.marginsMm);
    const pageInput =
        input.pageInput ??
        (input.source !== undefined
            ? await resolveBrowserPreviewPageInput(request, input.source, input.detectionResultStore, signal)
            : (() => {
                  throw new Error('Scan cleanup preview requires a page input or browser source');
              })());
    if (request.detail === undefined && pageInput.serializeRawEncode !== true) {
        warmBrowserRasterIoPngWasm?.();
    }
    await pageInput.assertCurrent?.();
    signal.throwIfAborted();
    const {totalPages, pageSize, previewDpi, pageSourceDpi, sourceDpiCandidate, accumulator, rasterizedByMatching} = pageInput;
    const pagePreviewRenderDpi = resolvePagePreviewDpi(pageSize, Math.min(PREVIEW_DPI, pageSourceDpi ?? previewDpi));
    const canvasPlan = resolveScanCleanupPreviewCanvasPlan({
        accumulator,
        previewDpi,
        pagePreviewRenderDpi,
        options: request.options,
        layoutEvidenceComplete: request.layoutDetectionComplete === true,
        rasterMaxPixels: SCAN_CLEANUP_PREVIEW_MAX_PIXELS,
    });
    const {documentCanvas, basePreviewDpi} = canvasPlan;
    if (request.detail !== undefined) {
        return renderDetail(input, pageInput, pageSize, documentCanvas, sourceDpiCandidate, pageInput.facingPair);
    }
    const baseRaw = await pageInput.renderRaster(pageSize, basePreviewDpi, SCAN_CLEANUP_PREVIEW_MAX_PIXELS, signal);
    await pageInput.assertCurrent?.();
    signal.throwIfAborted();
    const lossless = request.options.preserveOriginalQuality && !rasterizedByMatching;
    const sourceDpi = sourceDpiCandidate ?? pageSourceDpi ?? previewDpi;
    const pageOverride = getScanCleanupPageOverride(request.options.pageOverrides, request.pageNumber);
    const outputMode = resolveScanCleanupEffectiveOutputMode({
        options: request.options,
        pageOverride,
        detectedOutputMode: request.outputModeRecommendation,
    });
    const requestedProcessingDpi = resolvePreviewProcessingDpi({
        displayDpi: basePreviewDpi,
        outputMode,
        sourceDpi,
        pageSize,
        maxPixels: SCAN_CLEANUP_PREVIEW_MAX_PIXELS,
    });
    const renderDpi = resolvePagePreviewDpi(pageSize, canvasPlan.resolveProcessingDpi(requestedProcessingDpi));
    const analysisDpi = resolveScanCleanupPreviewAnalysisDpi(pageSize, SCAN_CLEANUP_PREVIEW_MAX_PIXELS);
    const baseRawReused = baseRaw.dpi === analysisDpi || (!lossless && baseRaw.dpi === renderDpi);
    const workerOptions = pageInput.keepWarmOnCancel === undefined ? undefined : {keepWarmOnCancel: pageInput.keepWarmOnCancel};
    const encodeAndEmitRaw = async () => {
        const {png} = await runBrowserScanCleanupWorkerRequest(
            'encode-png',
            {ppm: baseRawReused ? copy(baseRaw.ppm) : baseRaw.ppm},
            signal,
            undefined,
            undefined,
            undefined,
            workerOptions,
        );
        await pageInput.assertCurrent?.();
        signal.throwIfAborted();
        input.emitRaw({
            ownerId: request.ownerId,
            documentRevision: request.documentRevision,
            requestId: request.requestId,
            pageNumber: request.pageNumber,
            totalPages,
            rawImageData: png,
            rawWidthPx: baseRaw.width,
            rawHeightPx: baseRaw.height,
        });
        return png;
    };
    const basePlan: Omit<IBaseRenderPlan, 'rawPng'> = {
        raw: {
            width: baseRaw.width,
            height: baseRaw.height,
            dpi: baseRaw.dpi,
        },
        rendered: baseRawReused ? [baseRaw] : [],
        renderDpi,
        sourceDpi,
        sourceDpiCandidate,
        documentCanvas,
        lossless,
        facingPair: pageInput.facingPair,
        resolvedOutputMode: request.outputModeRecommendation,
        retainBase: true,
    };
    // The base preview replans the matched canvas under the current request,
    // so it publishes what causes that size; detail tiles never do.
    const matchedSizeReview =
        accumulator === null
            ? null
            : resolveScanCleanupMatchedSizeReviewFromAccumulator({
                  accumulator,
                  renderDpi: previewDpi,
                  options: request.options,
                  layoutEvidenceComplete: request.layoutDetectionComplete === true,
                  provisional: true,
                  identity: {
                      ownerId: request.ownerId,
                      documentRevision: request.documentRevision,
                      matchedSizeSignature: createScanCleanupMatchedSizeSignature(request.options),
                  },
                  rasterMaxPixels: SCAN_CLEANUP_PREVIEW_MAX_PIXELS,
              });
    const withMatchedSizeReview = (rendering: IBrowserScanCleanupPreviewRendering): IBrowserScanCleanupPreviewRendering =>
        matchedSizeReview === null || rendering.result.canceled === true
            ? rendering
            : {...rendering, result: {...rendering.result, matchedSizeReview}};
    if (lossless) {
        const rawPng = await encodeAndEmitRaw();
        return withMatchedSizeReview(
            await renderBase(input, pageInput, pageSize, {
                ...basePlan,
                rawPng,
            }),
        );
    }
    if (pageInput.serializeRawEncode === true) {
        await encodeAndEmitRaw();
        return withMatchedSizeReview(await renderBase(input, pageInput, pageSize, basePlan));
    }
    // Settle BOTH raw and cleanup branches after cancel or failure before
    // relinquishing resources, never returning on an early Promise.all reject.
    const [cleanupOutcome, rawOutcome] = await Promise.allSettled([renderBase(input, pageInput, pageSize, basePlan), encodeAndEmitRaw()]);
    if (cleanupOutcome.status === 'rejected') {
        throw cleanupOutcome.reason;
    }
    if (rawOutcome.status === 'rejected') {
        throw rawOutcome.reason;
    }
    return withMatchedSizeReview(cleanupOutcome.value);
}

interface IBaseRenderPlan {
    /** The displayed original's size and resolution. */
    raw: Omit<IPageRaster, 'ppm'>;
    /** The original as PNG, which a preserve-quality preview shows as each output. */
    rawPng?: Uint8Array;
    /** Rasters of this page already painted, reused at their own resolution. */
    rendered: readonly IPageRaster[];
    renderDpi: number;
    sourceDpi: number;
    sourceDpiCandidate: number | undefined;
    documentCanvas: IScanCleanupDocumentCanvasPlan | null;
    lossless: boolean;
    /** The page is two of the document's pages side by side. */
    facingPair: boolean;
    resolvedOutputMode: IScanCleanupPreviewRequest['outputModeRecommendation'];
    /** A fallback detail renders a base it does not keep. */
    retainBase: boolean;
}

/**
 * Whether a preview shows the page through its own compact MRC layers: the
 * settings leave its source foreground intact and its geometry proves the
 * layers show it, the rule desktop's preview and conversion share.
 */
function previewReusesSourceMrc(request: IScanCleanupPreviewRequest, pageInput: IScanCleanupPreviewPageInput, pageSize: IPdfPageSize) {
    const pageOverride = getScanCleanupPageOverride(request.options.pageOverrides, request.pageNumber);
    return (
        shouldExtractTrustedMrcForeground(request.options.outputMode, pageOverride.outputModeOverride) &&
        request.options.thickness === 0 &&
        request.options.autoDewarp !== true &&
        pageOverride.rotationDegrees === 0 &&
        (pageOverride.manualZones?.picture.length ?? 0) === 0 &&
        (pageOverride.manualZones?.fill.length ?? 0) === 0 &&
        pageInput.sourceHasBilevelLayer &&
        pageInput.extractPreviewMrc !== undefined &&
        resolveSourceMrcReuseRejection(pageSize, pageInput.dominantRaster) === undefined
    );
}

async function renderBase(
    input: IRenderBrowserScanCleanupPreviewInput,
    pageInput: IScanCleanupPreviewPageInput,
    pageSize: IPdfPageSize,
    plan: IBaseRenderPlan,
): Promise<IBrowserScanCleanupPreviewRendering> {
    const {request, signal} = input;
    const totalPages = pageInput.totalPages;
    const workerOptions = pageInput.keepWarmOnCancel === undefined ? undefined : {keepWarmOnCancel: pageInput.keepWarmOnCancel};
    const wantsMrc = !plan.lossless && previewReusesSourceMrc(request, pageInput, pageSize);
    // In serialized desktop mode, extract MRC after rasters so native leaves stay serial under the coarse lease.
    const sourceMrcPromise =
        wantsMrc && pageInput.serializeRawEncode !== true ? pageInput.extractPreviewMrc!(pageSize, signal) : Promise.resolve(null);
    sourceMrcPromise.catch(() => undefined);
    const rasterAt = async (dpi: number, rendered: readonly IPageRaster[]) =>
        rendered.find((candidate) => candidate.dpi === dpi) ??
        pageInput.renderRaster(pageSize, dpi, SCAN_CLEANUP_PREVIEW_MAX_PIXELS, signal);
    const raster = plan.lossless ? null : await rasterAt(plan.renderDpi, plan.rendered);
    const analysisDpi = resolveScanCleanupPreviewAnalysisDpi(pageSize, SCAN_CLEANUP_PREVIEW_MAX_PIXELS);
    const canonical = await rasterAt(analysisDpi, raster === null ? plan.rendered : [raster, ...plan.rendered]);
    const matchedCanvas = plan.documentCanvas ?? undefined;
    const effectiveOptions =
        matchedCanvas === undefined && request.options.matchPageSize
            ? {
                  ...request.options,
                  matchPageSize: false,
              }
            : request.options;
    const facts: IScanCleanupManifestPageFacts = {
        pageNumber: request.pageNumber,
        dpi: plan.lossless ? analysisDpi : plan.renderDpi,
        sourceDpi: plan.sourceDpi,
        sourceHasBilevelLayer: pageInput.sourceHasBilevelLayer,
        ...(pageInput.sourceBackgroundDpi === undefined ? {} : {sourceBackgroundDpi: pageInput.sourceBackgroundDpi}),
        facingPairGeometry: plan.facingPair,
        requestedRenderDpi: plan.renderDpi,
        ...(plan.resolvedOutputMode === undefined ? {} : {resolvedOutputMode: plan.resolvedOutputMode}),
        ...(request.softAlphaForegroundRecommendation === undefined
            ? {}
            : {preferSoftAlphaForeground: request.softAlphaForegroundRecommendation}),
        ...(request.layoutByPage?.[String(request.pageNumber)] === undefined
            ? {}
            : {observedLayout: request.layoutByPage[String(request.pageNumber)]!}),
        ...resolveReusablePagePlan(
            request.options,
            request.layoutByPage,
            request.pagePlanEvidence === undefined ? undefined : {[String(request.pageNumber)]: request.pagePlanEvidence},
            request.pageNumber,
        ),
        ...(request.placementAnchors === undefined ? {} : {placementAnchors: request.placementAnchors}),
    };
    const options = resolveScanCleanupManifestPageOptions({
        options: effectiveOptions,
        qualityPath: plan.lossless ? 'lossless' : 'raster',
        experimental: {
            autoDewarp: request.options.autoDewarp ?? false,
            ...(request.options.autoDewarpDepth === undefined ? {} : {autoDewarpDepth: request.options.autoDewarpDepth}),
        },
        rasterMaxPixels: SCAN_CLEANUP_PREVIEW_MAX_PIXELS,
        rasterMaxDimensionPx: SCAN_CLEANUP_PREVIEW_MAX_DIMENSION_PX,
        page: facts,
    });
    const documentPrior =
        request.documentPrior === undefined ? {} : {documentPrior: serializeScanCleanupManifestDocumentPrior(request.documentPrior)};
    if (plan.lossless) {
        const [finished] = await runBrowserScanCleanupAnalysis({
            pages: [
                {
                    options,
                    sourcePageIndex: request.pageNumber - 1,
                    ...documentPrior,
                    pdfPage: buildScanCleanupPdfPageGeometry(pageSize, plan.sourceDpi),
                },
            ],
            canvasScope: 'page',
            renderMode: 'preview',
            ...(matchedCanvas === undefined ? {} : {documentCanvas: matchedCanvas}),
            signal,
            estimatePixels: () => canonical.width * canonical.height,
            rasterize: () => Promise.resolve(copy(canonical.ppm)),
            ...(pageInput.keepWarmOnCancel === undefined ? {} : {keepWarmOnCancel: pageInput.keepWarmOnCancel}),
        });
        await pageInput.assertCurrent?.();
        signal.throwIfAborted();
        if (plan.rawPng === undefined) {
            throw new Error('Scan cleanup preserve-quality preview has no original');
        }
        return {
            result: projectScanCleanupLosslessPreview({
                pageNumber: request.pageNumber,
                totalPages,
                raw: {
                    width: plan.raw.width,
                    height: plan.raw.height,
                    bytes: plan.rawPng,
                },
                pageMetadata: decodeNativeScanCleanupPreviewPageMetadataJson(finished!.pageMetadataJson),
                previewWarningEvents: pageInput.warningEvents,
                matchedCanvas,
                sourceDpi: plan.sourceDpi,
                renderDpi: plan.renderDpi,
                requestedRenderDpi: plan.renderDpi,
            }),
            base: null,
        };
    }
    const activeRaster = raster!;
    const sourceMrc =
        wantsMrc && pageInput.serializeRawEncode === true ? await pageInput.extractPreviewMrc!(pageSize, signal) : await sourceMrcPromise;
    await pageInput.assertCurrent?.();
    signal.throwIfAborted();
    const engineRequest: IScanCleanupWasmRenderPreviewRequest = {
        input: plan.retainBase || plan.rendered.includes(activeRaster) ? copy(activeRaster.ppm) : activeRaster.ppm,
        page: {
            options,
            sourcePageIndex: request.pageNumber - 1,
            canvasScope: 'page',
            ...documentPrior,
            ...(matchedCanvas === undefined ? {} : {documentCanvas: matchedCanvas}),
        },
        analysisPlane:
            canonical === activeRaster
                ? {
                      source: 'input',
                      dpi: analysisDpi,
                  }
                : {
                      source: 'raster',
                      raster: !plan.retainBase && plan.rendered.includes(canonical) ? copy(canonical.ppm) : canonical.ppm,
                      dpi: analysisDpi,
                  },
        ...(sourceMrc === null ? {} : {trustedMrc: sourceMrc.trustedMrc}),
        planeEncoding: 'png',
    };
    // A preview runs alone: on a threaded engine it takes the spare cores.
    const rendered = unwrapBrowserScanCleanupOutcome(
        await runBrowserScanCleanupWorkerRequest('render-preview', engineRequest, signal, undefined, 1, undefined, workerOptions),
    );
    await pageInput.assertCurrent?.();
    signal.throwIfAborted();
    const pageMetadata = decodeNativeScanCleanupPreviewPageMetadataJson(rendered.pageMetadataJson);
    const outputs: Extract<TScanCleanupPreviewWireResult, {pageMetadata: unknown}>['outputs'] = [];
    const nativeOutputs: TScanCleanupPreviewBaseOutputs = {};
    const metadataJsonByHalf: Partial<Record<string, string>> = {};
    const cleanedByHalf: Partial<Record<string, Uint8Array>> = {};
    for (const output of rendered.outputs) {
        const nativeMetadata = decodeNativeScanCleanupPreviewOutputMetadataJson(output.metadataJson);
        nativeOutputs[nativeMetadata.half] = nativeMetadata;
        metadataJsonByHalf[nativeMetadata.half] = output.metadataJson;
        cleanedByHalf[nativeMetadata.half] = output.plane.data;
        outputs.push({
            imageData: output.plane.data,
            metadata: projectScanCleanupPreviewOutputMetadata(nativeMetadata, pageInput.warningEvents),
        });
    }
    const result = {
        pageNumber: request.pageNumber,
        totalPages,
        rawWidthPx: plan.raw.width,
        rawHeightPx: plan.raw.height,
        pageMetadata: projectScanCleanupPreviewPageMetadata(pageMetadata, outputs, request.options.autoDewarp === true),
        outputs,
    } satisfies TScanCleanupPreviewWireResult;
    return {
        result,
        base: plan.retainBase
            ? {
                  pageSize,
                  raw: plan.raw,
                  source: activeRaster,
                  sourceDpiCandidate: plan.sourceDpiCandidate,
                  sourceRasterDetected: pageInput.sourceRasterDetected,
                  outputMode: outputs[0]?.metadata.outputMode,
                  outputs: nativeOutputs,
                  metadataJsonByHalf,
                  cleanedByHalf,
                  pageMetadata: result.pageMetadata,
                  totalPages,
              }
            : null,
    };
}

async function renderDetail(
    input: IRenderBrowserScanCleanupPreviewInput,
    pageInput: IScanCleanupPreviewPageInput,
    pageSize: IPdfPageSize,
    documentCanvas: IScanCleanupDocumentCanvasPlan | null,
    sourceDpiCandidate: number | undefined,
    facingPair: boolean,
): Promise<IBrowserScanCleanupPreviewRendering> {
    const {signal} = input;
    const base = input.base!;
    const request = input.request as IScanCleanupPreviewRequest & {detail: NonNullable<IScanCleanupPreviewRequest['detail']>};
    const workerOptions = pageInput.keepWarmOnCancel === undefined ? undefined : {keepWarmOnCancel: pageInput.keepWarmOnCancel};
    const pageOverride = getScanCleanupPageOverride(request.options.pageOverrides, request.pageNumber);
    const hasManualZones = (pageOverride.manualZones?.picture.length ?? 0) > 0 || (pageOverride.manualZones?.fill.length ?? 0) > 0;
    const emptyResult = {
        pageNumber: request.pageNumber,
        totalPages: base.totalPages,
        rawWidthPx: base.raw.width,
        rawHeightPx: base.raw.height,
        pageMetadata: base.pageMetadata,
        outputs: [],
    } satisfies TScanCleanupPreviewWireResult;
    if (isBasePreviewEnlargedForDetail(request.detail.viewports, base.outputs, base.source.dpi)) {
        return {result: emptyResult, base: null};
    }
    if (request.detail.outputMode === 'mixed' || hasManualZones) {
        // Like desktop, a mixed page or one with manual zones refines by
        // cleaning the whole page again at the detail resolution.
        const sourceDpi = sourceDpiCandidate ?? DEFAULT_SOURCE_DPI;
        const fallback = resolveFallbackDetailDpi(
            request,
            base.raw,
            sourceDpi,
            base.sourceRasterDetected,
            documentCanvas,
            base.source.dpi,
            pageSize,
        );
        if (fallback === null) {
            return {result: emptyResult, base: null};
        }
        const rendered = await renderBase(input, pageInput, pageSize, {
            raw: base.raw,
            rendered: [base.source],
            renderDpi: fallback.renderDpi,
            sourceDpi,
            sourceDpiCandidate,
            documentCanvas,
            lossless: false,
            facingPair,
            resolvedOutputMode: request.detail.outputMode,
            retainBase: false,
        });
        if ('canceled' in rendered.result) {
            return rendered;
        }
        return {
            ...rendered,
            result: {
                ...rendered.result,
                outputs: rendered.result.outputs.filter(
                    (entry) => !isBasePreviewOutputEnlarged(base.outputs[entry.metadata.half], base.source.dpi),
                ),
            },
        };
    }
    const plan = planScanCleanupDetailPreview({
        request,
        baseRaw: base.raw,
        baseOutputs: base.outputs,
        baseRenderDpi: base.source.dpi,
        sourceDpiCandidate,
        sourceRasterDetected: base.sourceRasterDetected,
        rasterMaxPixels: SCAN_CLEANUP_PREVIEW_MAX_PIXELS,
        pageSize: base.pageSize,
    });
    if (plan.kind === 'base-suffices') {
        return {result: emptyResult, base: null};
    }
    const effectiveOptions = request.options.matchPageSize
        ? {
              ...request.options,
              matchPageSize: false,
          }
        : request.options;
    const options = resolveScanCleanupManifestPageOptions({
        options: effectiveOptions,
        qualityPath: 'raster',
        experimental: {autoDewarp: false},
        rasterMaxPixels: SCAN_CLEANUP_PREVIEW_MAX_PIXELS,
        rasterMaxDimensionPx: SCAN_CLEANUP_PREVIEW_MAX_DIMENSION_PX,
        page: {
            pageNumber: request.pageNumber,
            dpi: plan.renderDpi,
            sourceDpi: plan.sourceDpi,
            requestedRenderDpi: plan.requestedRenderDpi,
            resolvedOutputMode: request.detail.outputMode,
        },
    });
    const outputs: Extract<TScanCleanupPreviewWireResult, {pageMetadata: unknown}>['outputs'] = [];
    for (const half of plan.halves) {
        const tile = await pageInput.renderRaster(
            base.pageSize,
            plan.renderDpi,
            Math.min(plan.maxSourcePixels, SCAN_CLEANUP_PREVIEW_MAX_PIXELS),
            signal,
            half.sourceCrop,
        );
        if (
            tile.width > SCAN_CLEANUP_PREVIEW_MAX_DIMENSION_PX ||
            tile.height > SCAN_CLEANUP_PREVIEW_MAX_DIMENSION_PX ||
            tile.width * tile.height > SCAN_CLEANUP_PREVIEW_MAX_PIXELS
        ) {
            throw new BrowserScanCleanupEngineError(
                'too-large',
                `Scan cleanup detail raster ${String(tile.width)}x${String(tile.height)} exceeds the preview limit`,
            );
        }
        const baseMetadataJson = base.metadataJsonByHalf[half.half];
        const baseCleaned = base.cleanedByHalf[half.half];
        if (baseMetadataJson === undefined || baseCleaned === undefined) {
            throw new Error(`Scan cleanup detail has no canonical ${half.half} base raster`);
        }
        const rendered = unwrapBrowserScanCleanupOutcome(
            await runBrowserScanCleanupWorkerRequest(
                'render-preview',
                {
                    input: tile.ppm,
                    page: {
                        options,
                        sourcePageIndex: request.pageNumber - 1,
                        canvasScope: 'page',
                    },
                    detail: {
                        geometry: {
                            sourceCrop: {
                                xPx: half.sourceCrop.x,
                                yPx: half.sourceCrop.y,
                                widthPx: tile.width,
                                heightPx: tile.height,
                            },
                            fullSourceWidthPx: plan.fullSourceWidthPx,
                            fullSourceHeightPx: plan.fullSourceHeightPx,
                            scale: plan.renderScale,
                            renderRegion: half.renderRegion,
                            sampledRegion: half.sampledRegion,
                        },
                        baseMetadataJson,
                        baseSource: copy(base.source.ppm),
                        baseCleaned: copy(baseCleaned),
                    },
                    planeEncoding: 'png',
                },
                signal,
                undefined,
                1,
                undefined,
                workerOptions,
            ),
        );
        await pageInput.assertCurrent?.();
        signal.throwIfAborted();
        const [output] = rendered.outputs;
        if (output === undefined || rendered.outputs.length !== 1) {
            throw new Error('Scan cleanup detail render produced no single output');
        }
        outputs.push({
            imageData: output.plane.data,
            metadata: projectScanCleanupDetailOutputMetadata(decodeNativeScanCleanupPreviewOutputMetadataJson(output.metadataJson)),
        });
    }
    return {
        result: {
            ...emptyResult,
            outputs,
        },
        base: null,
    };
}

export interface IRunBrowserScanCleanupAnalysisInput {
    pages: readonly WasmAnalysisPageV3[];
    canvasScope: CanvasScope;
    analysisPurpose?: WasmAnalyzePageRequestV2['analysisPurpose'];
    renderMode: RenderMode;
    documentCanvas?: DocumentCanvas;
    /**
     * The raster of the view a job names; null declines an alternate view.
     * `signal` also ends when another job of the run fails.
     */
    rasterize: (job: AnalysisJob, signal: AbortSignal) => Promise<TScanCleanupEncodedRaster | null>;
    /** The pixels of the raster a job names, which bound the analyses in flight. */
    estimatePixels: (job: AnalysisJob) => number;
    onPageStarted?: (job: AnalysisJob) => void;
    onPageStage?: (job: AnalysisJob, progress: IScanCleanupWasmSubPageProgress) => void;
    onAnalyzed?: (job: AnalysisJob, result: IScanCleanupWasmAnalyzeResult) => Promise<void> | void;
    signal: AbortSignal;
    onEngineIdentity?: (sha256: string, role: TBrowserScanCleanupEngineRole) => void;
    keepWarmOnCancel?: boolean | undefined;
}

export async function runBrowserScanCleanupAnalysis({
    pages,
    canvasScope,
    analysisPurpose,
    renderMode,
    documentCanvas,
    rasterize,
    estimatePixels,
    onPageStarted,
    onPageStage,
    onAnalyzed,
    signal,
    onEngineIdentity,
    keepWarmOnCancel,
}: IRunBrowserScanCleanupAnalysisInput): Promise<IScanCleanupWasmPageResult[]> {
    const workerOptions = keepWarmOnCancel === undefined ? undefined : {keepWarmOnCancel};
    const analyses: WasmPageAnalysisV3[] = [];
    const budget = resolveBrowserPageLanes();
    // The analyses a plan runs at once; its plan requests share their engines.
    const concurrency = Math.min(budget.producerConcurrency, pages.length);
    for (;;) {
        const plan = unwrapBrowserScanCleanupOutcome(
            await runBrowserScanCleanupWorkerRequest(
                'plan-analysis',
                {
                    renderMode,
                    ...(documentCanvas === undefined ? {} : {documentCanvas}),
                    pages: [...pages],
                    analyses,
                },
                signal,
                onEngineIdentity,
                concurrency,
                undefined,
                workerOptions,
            ),
        );
        if (plan.kind === 'finished') {
            if (plan.pages.length !== pages.length) {
                throw new BrowserScanCleanupEngineError(
                    'native-failure',
                    `Scan-cleanup analysis returned ${String(plan.pages.length)} finished pages for ${String(pages.length)} inputs`,
                );
            }
            return plan.pages;
        }
        validateScanCleanupAnalysisJobs(plan.jobs, {
            pageCount: pages.length,
            hasAlternateForIndex: (index) => pages[index]?.alternateView !== undefined,
        });
        let onAnalyzedChain = Promise.resolve();
        const notifyAnalyzed =
            onAnalyzed === undefined
                ? null
                : (job: AnalysisJob, result: IScanCleanupWasmAnalyzeResult, jobSignal: AbortSignal) => {
                      const next = onAnalyzedChain.then(async () => {
                          if (!jobSignal.aborted) {
                              await onAnalyzed(job, result);
                          }
                      });
                      onAnalyzedChain = next.catch(() => undefined);
                      return next;
                  };
        await runBoundedRasterProducerConsumer<
            AnalysisJob,
            {
                job: AnalysisJob;
                result: IScanCleanupWasmAnalyzeResult | null;
            }
        >({
            items: plan.jobs,
            budget,
            signal,
            estimateItemBytes: (job) => estimateBrowserScanCleanupEngineBytes(estimatePixels(job), true),
            produce: async (job, _index, jobSignal) => {
                const input = await rasterize(job, jobSignal);
                if (input === null) {
                    return {
                        staged: {
                            job,
                            result: null,
                        },
                        actualBytes: 0,
                    };
                }
                jobSignal.throwIfAborted();
                const page = pages[job.index]!;
                onPageStarted?.(job);
                const result = unwrapBrowserScanCleanupOutcome(
                    await runBrowserScanCleanupWorkerRequest(
                        'analyze-page',
                        {
                            input,
                            page: {
                                options: job.view === 'alternate' ? page.alternateView!.options : page.options,
                                sourcePageIndex: page.sourcePageIndex,
                                canvasScope,
                                ...(analysisPurpose === undefined ? {} : {analysisPurpose}),
                                ...(job.documentPrior == null ? {} : {documentPrior: job.documentPrior}),
                            },
                        },
                        jobSignal,
                        onEngineIdentity,
                        concurrency,
                        (progress) => {
                            if (!jobSignal.aborted) {
                                onPageStage?.(job, progress);
                            }
                        },
                        workerOptions,
                    ),
                );
                if (notifyAnalyzed !== null && !jobSignal.aborted) {
                    await notifyAnalyzed(job, result, jobSignal);
                }
                return {
                    staged: {
                        job,
                        result,
                    },
                    actualBytes: result.pageMetadataJson.length,
                };
            },
            consumeChunk: async (chunk) => {
                for (const {job, result} of chunk) {
                    if (result === null) {
                        analyses.push({job});
                        continue;
                    }
                    analyses.push({
                        job,
                        pageMetadataJson: result.pageMetadataJson,
                        reconciliation: result.reconciliation,
                    });
                }
            },
            // Nothing is staged outside memory.
            cleanupStaged: () => Promise.resolve(),
        });
    }
}
