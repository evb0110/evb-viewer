import {rm, stat, writeFile} from 'fs/promises';
import {dirname, join} from 'path';
import {app} from 'electron';
import * as v from 'valibot';
import type {
    IPdfOptimizeDiagnostics,
    IPdfOptimizeOptions,
    IPdfOptimizeProgress,
    IPdfOptimizeResult,
    TPdfOptimizePreset,
} from '@contracts/electronApiDocuments';
import {
    PDF_OPTIMIZE_MAX_CHANGED_PAGE_NUMBERS,
    PDF_OPTIMIZE_PRESET_SCHEMA,
    PDF_OPTIMIZE_SETTINGS_OVERRIDES_SCHEMA,
} from '@contracts/electronApiDocuments';
import type {IRecompressImagesInstructions} from '@contracts/browserPageOpsWriters';
import type {IPdfValidationResult} from '@contracts/pdfConformance';
import {
    PDF_RASTER_LIMIT_PRESETS,
    type IPdfRasterBox,
    type TPdfRasterChannels,
    type TPdfRasterFailureCode,
    type TPdfRasterQuarterRotation,
} from '@contracts/pdfRasterJob';
import {isErrnoException} from '@contracts/runtimeGuards';
import {computePnmByteLength} from '@ocr-core/ppmRaster';
import {createPdfDerivedView, PdfDerivedViewError, type IPdfDerivedView} from '@electron/pdf/pdfDerivedView';
import {
    estimatePdfRasterPageResources,
    estimatePdfRasterScratchBytes,
    openPdfRasterJob,
    PDF_RASTER_DEFAULT_MAX_SCRATCH_BYTES,
    PdfRasterHostError,
    resolvePdfRasterOpenLimits,
    type IPdfRasterJob,
    type IPdfRasterPageComplexity,
} from '@electron/pdf/pdfRasterHost';
import {assertNonEmptyPdfOutput, getPdfPageCount, resolveNativePageOpsPath} from '@electron/features/page-ops/public';
import {createPdfPageSizeStore, type IPdfPageSize} from '@electron/pdf/pdfPageSizes';
import {isAbortError} from '@electron/utils/abort';
import {createLogger} from '@electron/utils/createLogger';
import {getErrorMessage} from '@electron/utils/error';
import {readFileIdentity, type IFileIdentity} from '@electron/utils/fileIdentity';
import {getUnprovenNativeTerminationDetail} from '@electron/utils/nativeTerminationProof';
import {writePdfWithNativeImageCombineManifest} from '@electron/image/tryCreatePdfWithNativeImageCombiner';
import {resolvePdfImageCombineLeaseResources} from '@electron/native-tools/pdfImageCombineBudget';
import {mainJobBroker} from '@electron/resources/jobBroker';
import {rewritePdfForOptimize} from '@electron/features/documents/main/pdfSaveAsOptimization';
import {atomicReplace, makeSiblingTempPath, moveFileToMissingPath} from '@electron/utils/atomicReplace';
import {assertDestinationWritable} from '@electron/file-access/documentPublication';
import {parseDocumentRef} from '@contracts/documentRef';
import type {TRequestId} from '@contracts/shared';
import {getAppTempDir} from '@electron/utils/appTempDir';
import {usingManagedScratchScope} from '@electron/utils/managedScratchTemp';
import {runtimeConfig} from '@electron/runtimeConfig';
import {
    classifyPageImages,
    OptimizeAppendChain,
    recompressImages,
    replacePageImages,
    type IClassifiedPage,
    type IRecompressImagesReport,
    type IReplacementPage,
} from '@electron/features/documents/main/pdfOptimizationPasses';
import {analyzePdfConformanceFile, validatePdfFile} from '@electron/features/documents/main/pdfConformance';
import {
    LOSSLESS_MAX_BYTE_RATIO,
    PDF_OPTIMIZE_DPI_BOUNDS,
    PDF_OPTIMIZE_RENDER_TIMEOUT_MS,
    resolveEffectiveRenderDpi,
    resolvePdfOptimizePercent,
    resolvePdfOptimizeSettings,
    type IPdfOptimizePageWork,
    type IResolvedPdfOptimizeSettings,
    type TRasterPageEncoding,
} from '@pdf-core/pdfOptimization';
import {getPdfLosslessOptimizationSkipReason} from '@pdf-core/pdfConformanceHelpers';
import {resolvePdfRasterDimensions, resolvePopplerPageRenderPlan, type IPopplerPageRenderPlan} from '@pdf-core/popplerPageGeometry';

const logger = createLogger('documents-pdfOptimization');
const PDF_OPTIMIZE_RENDER_CHUNK_PAGES = 10;
const PDF_OPTIMIZE_CLASSIFY_WINDOW_PAGES = 100;
const BOX_EQUALITY_EPSILON = 1e-4;

const OPTIMIZE_SKIPPABLE_PDF_RASTER_HOST_CODES: ReadonlySet<TPdfRasterFailureCode> = new Set([
    'DIMENSION_MISMATCH',
    'RANGE_LIMIT_EXCEEDED',
    'RASTER_TOO_LARGE',
    'DOCUMENT_OPEN_FAILED',
    'RENDER_FAILED',
    'COMPLEXITY_BUDGET_EXCEEDED',
    'STAGING_DISK_BUDGET',
    'LAYER_POLICY_UNAVAILABLE',
    'PAGE_OUT_OF_RANGE',
]);

const DOCUMENT_LEVEL_SKIP_CODES: ReadonlySet<TPdfRasterFailureCode> = new Set(['RANGE_LIMIT_EXCEEDED', 'DOCUMENT_OPEN_FAILED']);
const OPTIMIZE_RASTER_OPEN_LIMITS = resolvePdfRasterOpenLimits(PDF_RASTER_LIMIT_PRESETS.optimize);

function buildOptimizeRasterPageComplexity(pagePixels: number): IPdfRasterPageComplexity {
    return {
        pagePixels,
        hasTransparencyGroup: true,
        inventoryComplete: false,
        largestImagesDecodedBytes: [0, 0],
    };
}

export type TOptimizePdfRasterProbeReason = 'unprovable-user-unit' | 'unprovable-box';
export type TOptimizePdfRasterSkipReason = 'raster-too-large';

export type TOptimizePdfRasterPagePlan =
    | {
          kind: 'render';
          pageNumber: number;
          plan: IPopplerPageRenderPlan;
          box: IPdfRasterBox;
          rotation: TPdfRasterQuarterRotation;
          userUnit: number;
          widthPx: number;
          heightPx: number;
          requiresRemoveCrop: boolean;
      }
    | {
          kind: 'probe';
          probeReason: TOptimizePdfRasterProbeReason;
          pageNumber: number;
          plan: IPopplerPageRenderPlan;
      }
    | {
          kind: 'skip';
          skipReason: TOptimizePdfRasterSkipReason;
          pageNumber: number;
          plan: IPopplerPageRenderPlan;
      };

interface IPdfOptimizePageRange {
    firstPage: number;
    lastPage: number;
}

interface IOptimizeProgressContext {
    cancelGroup?: string;
    requestId: TRequestId;
    preset: TPdfOptimizePreset;
    signal?: AbortSignal;
    emit?: (progress: IPdfOptimizeProgress) => void;
    pages?: IPdfOptimizePageWork;
}

interface IOptimizePdfToFileOptions {
    cancelGroup?: string;
    requestId: TRequestId;
    signal?: AbortSignal;
    onProgress?: (progress: IPdfOptimizeProgress) => void;
    /**
     * The append-extent pilot (`EVB_OPTIMIZE_APPEND_EXTENTS` by default): `pilot` lets the image passes write
     * file-backed tails after a forced-clone capability miss; `simulate-clone-miss` takes that route everywhere.
     */
    appendExtents?: (typeof runtimeConfig)['optimizeAppendExtents'];
}

/** The DPI a group of scan pages renders at, and how they are stored again. */
interface IOptimizeRasterSettings {
    dpi: number;
    encoding: TRasterPageEncoding;
}

function requireDocumentRef(value: unknown) {
    const documentRef = parseDocumentRef(value);
    if (documentRef === null) {
        throw new Error('Expected an absolute document ref');
    }
    return documentRef;
}

const PDF_OPTIMIZE_OPTIONS_SCHEMA = v.object({
    preset: PDF_OPTIMIZE_PRESET_SCHEMA,
    settings: v.optional(PDF_OPTIMIZE_SETTINGS_OVERRIDES_SCHEMA),
});

/**
 * Checks Optimize options as they cross IPC: a preset, and optionally the
 * reader's overrides of its settings. `resolvePdfOptimizeSettings` owns what
 * they mean and how far they may go.
 */
export function normalizePdfOptimizeOptions(value: unknown): IPdfOptimizeOptions {
    const parsed = v.safeParse(PDF_OPTIMIZE_OPTIONS_SCHEMA, value);
    if (!parsed.success) {
        throw new Error('Invalid PDF optimize options');
    }
    const {preset, settings} = parsed.output;
    return settings === undefined ? {preset} : {preset, settings};
}

export function* createPageRanges(pageCount: number, chunkPages = PDF_OPTIMIZE_RENDER_CHUNK_PAGES): Generator<IPdfOptimizePageRange> {
    if (!Number.isSafeInteger(pageCount) || pageCount < 1) {
        throw new Error('pageCount must be a positive safe integer');
    }
    if (!Number.isSafeInteger(chunkPages) || chunkPages < 1) {
        throw new Error('chunkPages must be a positive safe integer');
    }

    let firstPage = 1;
    while (firstPage <= pageCount) {
        const pageSpan = Math.min(chunkPages, pageCount - firstPage + 1);
        const lastPage = firstPage + pageSpan - 1;
        yield {
            firstPage,
            lastPage,
        };
        if (lastPage === pageCount) {
            return;
        }
        firstPage = lastPage + 1;
    }
}

function clampProgress(processed: number, total: number) {
    const normalizedTotal = Math.max(1, Math.trunc(total));
    const normalizedProcessed = Math.max(0, Math.min(normalizedTotal, Math.trunc(processed)));
    return {
        processed: normalizedProcessed,
        total: normalizedTotal,
    };
}

function emitProgress(context: IOptimizeProgressContext, phase: IPdfOptimizeProgress['phase'], processed: number, total: number) {
    const progress = clampProgress(processed, total);
    if (context.pages !== undefined) {
        if (phase === 'rendering') {
            context.pages.rendered = Math.max(context.pages.rendered, progress.processed);
        } else if (phase === 'assembling') {
            context.pages.assembled = Math.max(context.pages.assembled, progress.processed);
        }
    }
    context.emit?.({
        requestId: context.requestId,
        preset: context.preset,
        phase,
        ...progress,
        percent: resolvePdfOptimizePercent(phase, context.pages),
    });
}

function signalOptions(context: IOptimizeProgressContext) {
    return {
        ...(context.signal ? {signal: context.signal} : {}),
        ...(context.cancelGroup ? {cancelGroup: context.cancelGroup} : {}),
    };
}

interface IRenderedOptimizePage {
    pageNumber: number;
    path: string;
    plan: IPopplerPageRenderPlan;
}

function hasFinitePositiveBox(
    x: number | undefined,
    y: number | undefined,
    width: number | undefined,
    height: number | undefined,
): boolean {
    return (
        typeof x === 'number' &&
        typeof y === 'number' &&
        typeof width === 'number' &&
        typeof height === 'number' &&
        Number.isFinite(x) &&
        Number.isFinite(y) &&
        Number.isFinite(width) &&
        Number.isFinite(height) &&
        width > 0 &&
        height > 0
    );
}

function isWithinOptimizeRasterLimits(widthPx: number, heightPx: number) {
    const limits = PDF_RASTER_LIMIT_PRESETS.optimize;
    const pixels = widthPx * heightPx;
    return (
        Number.isSafeInteger(pixels) &&
        pixels > 0 &&
        widthPx <= limits.maxDimensionPx &&
        heightPx <= limits.maxDimensionPx &&
        pixels <= limits.maxPixels
    );
}

/**
 * Resolves how an Optimize page runs on the isolated hidden-renderer PDF.js
 * raster host under D26: direct render (optionally via a job-scoped
 * `remove-crop` derived view for off-crop MediaBox pages), bounded `probePage`
 * geometry probe for unprovable UserUnit/box, or skip (leaving original page
 * content intact) when above the Optimize preset limits (80 MP / 40,000 px).
 */
export function planOptimizePdfRasterPage(pageSize: IPdfPageSize, dpi: number): TOptimizePdfRasterPagePlan {
    const plan = resolvePopplerPageRenderPlan(pageSize, dpi);
    if (typeof pageSize.userUnit !== 'number' || !Number.isFinite(pageSize.userUnit) || pageSize.userUnit <= 0) {
        return {
            kind: 'probe',
            probeReason: 'unprovable-user-unit',
            pageNumber: pageSize.pageNumber,
            plan,
        };
    }
    if (
        !hasFinitePositiveBox(pageSize.xPoints, pageSize.yPoints, pageSize.widthPoints, pageSize.heightPoints) ||
        !Number.isFinite(pageSize.rotation)
    ) {
        return {
            kind: 'probe',
            probeReason: 'unprovable-box',
            pageNumber: pageSize.pageNumber,
            plan,
        };
    }

    const hasMediaBox = hasFinitePositiveBox(
        pageSize.mediaXPoints,
        pageSize.mediaYPoints,
        pageSize.mediaWidthPoints,
        pageSize.mediaHeightPoints,
    );
    const hasCropBox = hasFinitePositiveBox(
        pageSize.cropXPoints,
        pageSize.cropYPoints,
        pageSize.cropWidthPoints,
        pageSize.cropHeightPoints,
    );

    let effectiveBox: IPdfRasterBox;
    if (pageSize.renderBox === 'mediabox') {
        if (!hasMediaBox) {
            return {
                kind: 'probe',
                probeReason: 'unprovable-box',
                pageNumber: pageSize.pageNumber,
                plan,
            };
        }
        effectiveBox = {
            xPoints: pageSize.mediaXPoints!,
            yPoints: pageSize.mediaYPoints!,
            widthPoints: pageSize.mediaWidthPoints!,
            heightPoints: pageSize.mediaHeightPoints!,
        };
    } else if (hasMediaBox) {
        const mx0 = pageSize.mediaXPoints!;
        const my0 = pageSize.mediaYPoints!;
        const mx1 = mx0 + pageSize.mediaWidthPoints!;
        const my1 = my0 + pageSize.mediaHeightPoints!;
        const cx0 = Math.max(mx0, pageSize.xPoints);
        const cy0 = Math.max(my0, pageSize.yPoints);
        const cx1 = Math.min(mx1, pageSize.xPoints + pageSize.widthPoints);
        const cy1 = Math.min(my1, pageSize.yPoints + pageSize.heightPoints);
        if (cx1 <= cx0 + BOX_EQUALITY_EPSILON || cy1 <= cy0 + BOX_EQUALITY_EPSILON) {
            // Disjoint CropBox falls back to MediaBox in both page-ops and PDF.js.
            effectiveBox = {
                xPoints: mx0,
                yPoints: my0,
                widthPoints: pageSize.mediaWidthPoints!,
                heightPoints: pageSize.mediaHeightPoints!,
            };
        } else {
            effectiveBox = {
                xPoints: cx0,
                yPoints: cy0,
                widthPoints: cx1 - cx0,
                heightPoints: cy1 - cy0,
            };
        }
    } else {
        effectiveBox = {
            xPoints: pageSize.xPoints,
            yPoints: pageSize.yPoints,
            widthPoints: pageSize.widthPoints,
            heightPoints: pageSize.heightPoints,
        };
    }

    // PDF.js clips page drawing to CropBox ∩ MediaBox; any request extending outside
    // a valid intersecting CropBox renders through a job-scoped D20 `remove-crop` view.
    let requiresRemoveCrop = false;
    if (hasCropBox) {
        let cropX0 = pageSize.cropXPoints!;
        let cropY0 = pageSize.cropYPoints!;
        let cropX1 = cropX0 + pageSize.cropWidthPoints!;
        let cropY1 = cropY0 + pageSize.cropHeightPoints!;
        let cropIntersectsMedia = true;
        if (hasMediaBox) {
            cropX0 = Math.max(cropX0, pageSize.mediaXPoints!);
            cropY0 = Math.max(cropY0, pageSize.mediaYPoints!);
            cropX1 = Math.min(cropX1, pageSize.mediaXPoints! + pageSize.mediaWidthPoints!);
            cropY1 = Math.min(cropY1, pageSize.mediaYPoints! + pageSize.mediaHeightPoints!);
            cropIntersectsMedia = cropX1 > cropX0 + BOX_EQUALITY_EPSILON && cropY1 > cropY0 + BOX_EQUALITY_EPSILON;
        }
        if (cropIntersectsMedia) {
            const reqX0 = effectiveBox.xPoints;
            const reqY0 = effectiveBox.yPoints;
            const reqX1 = reqX0 + effectiveBox.widthPoints;
            const reqY1 = reqY0 + effectiveBox.heightPoints;
            if (
                reqX0 < cropX0 - BOX_EQUALITY_EPSILON ||
                reqY0 < cropY0 - BOX_EQUALITY_EPSILON ||
                reqX1 > cropX1 + BOX_EQUALITY_EPSILON ||
                reqY1 > cropY1 + BOX_EQUALITY_EPSILON
            ) {
                requiresRemoveCrop = true;
            }
        }
    }

    const hostDimensions = resolvePdfRasterDimensions(
        {
            widthPoints: effectiveBox.widthPoints,
            heightPoints: effectiveBox.heightPoints,
            rotation: plan.rotation,
            userUnit: plan.userUnit,
        },
        dpi,
    );
    if (!isWithinOptimizeRasterLimits(hostDimensions.widthPx, hostDimensions.heightPx)) {
        return {
            kind: 'skip',
            skipReason: 'raster-too-large',
            pageNumber: pageSize.pageNumber,
            plan,
        };
    }

    return {
        kind: 'render',
        pageNumber: pageSize.pageNumber,
        plan,
        box: effectiveBox,
        rotation: plan.rotation,
        userUnit: plan.userUnit,
        widthPx: hostDimensions.widthPx,
        heightPx: hostDimensions.heightPx,
        requiresRemoveCrop,
    };
}

export interface IOptimizePdfPlannedChunk {
    range: IPdfOptimizePageRange;
    plannedPages: TOptimizePdfRasterPagePlan[];
}

/**
 * Splits a contiguous planned Optimize page range into sub-chunks so the sum of
 * retained host-rendered P5/P6 files plus the next page's double-copy scratch
 * and session overhead never exceeds `maxScratchBytes`, always keeping at least
 * one page per chunk.
 */
export function splitOptimizeRasterPageChunks(
    plannedPages: readonly TOptimizePdfRasterPagePlan[],
    dpi: number,
    channels: TPdfRasterChannels,
    maxScratchBytes = PDF_RASTER_DEFAULT_MAX_SCRATCH_BYTES,
): IOptimizePdfPlannedChunk[] {
    if (plannedPages.length === 0) {
        return [];
    }
    const chunks: IOptimizePdfPlannedChunk[] = [];
    let currentPages: TOptimizePdfRasterPagePlan[] = [];
    let retainedHostBytes = 0;

    for (const planned of plannedPages) {
        let nextPageBytes = 0;
        if (planned.kind === 'render') {
            const dims = resolvePdfRasterDimensions(
                {
                    widthPoints: planned.box.widthPoints,
                    heightPoints: planned.box.heightPoints,
                    rotation: planned.rotation,
                    userUnit: planned.userUnit,
                },
                dpi,
            );
            nextPageBytes = computePnmByteLength(dims.widthPx, dims.heightPx, channels).totalBytes;
            if (
                currentPages.length > 0 &&
                retainedHostBytes > 0 &&
                estimatePdfRasterScratchBytes(nextPageBytes, retainedHostBytes) > maxScratchBytes
            ) {
                chunks.push({
                    range: {
                        firstPage: currentPages[0]!.pageNumber,
                        lastPage: currentPages.at(-1)!.pageNumber,
                    },
                    plannedPages: currentPages,
                });
                currentPages = [];
                retainedHostBytes = 0;
            }
        }
        currentPages.push(planned);
        retainedHostBytes += nextPageBytes;
    }

    if (currentPages.length > 0) {
        chunks.push({
            range: {
                firstPage: currentPages[0]!.pageNumber,
                lastPage: currentPages.at(-1)!.pageNumber,
            },
            plannedPages: currentPages,
        });
    }
    return chunks;
}

/**
 * Only bounded host/geometry refusals allow an Optimize page to keep its
 * original content; cancellation, deadline expiry, revision replacement,
 * scratch/host integrity faults, and unproven K1 termination stay fatal.
 */
function isOptimizeSkippableHostError(error: unknown, signal?: AbortSignal): error is PdfRasterHostError {
    if (signal?.aborted || isAbortError(error) || getUnprovenNativeTerminationDetail(error) !== undefined) {
        return false;
    }
    return error instanceof PdfRasterHostError && OPTIMIZE_SKIPPABLE_PDF_RASTER_HOST_CODES.has(error.code);
}

function isDerivedViewFatalError(error: unknown, signal?: AbortSignal): boolean {
    if (signal?.aborted || isAbortError(error) || getUnprovenNativeTerminationDetail(error) !== undefined) {
        return true;
    }
    return (
        error instanceof PdfDerivedViewError &&
        (error.code === 'CANCELED' || error.code === 'SOURCE_REPLACED' || error.code === 'TERMINATION_UNPROVEN')
    );
}

function canUsePdfRasterHost() {
    return typeof app?.isReady === 'function' && app.isReady();
}

interface IRenderedOptimizeRange {
    pages: IRenderedOptimizePage[];
    cleanup?: () => Promise<void>;
}

function buildProbedOptimizePlan(
    basePlan: IPopplerPageRenderPlan,
    box: IPdfRasterBox,
    rotation: TPdfRasterQuarterRotation,
    userUnit: number,
    widthPx: number,
    heightPx: number,
): IPopplerPageRenderPlan {
    const swaps = rotation === 90 || rotation === 270;
    const widthPts = (swaps ? box.heightPoints : box.widthPoints) * userUnit;
    const heightPts = (swaps ? box.widthPoints : box.heightPoints) * userUnit;
    return {
        ...basePlan,
        rotation,
        userUnit,
        widthPts,
        heightPts,
        widthPx,
        heightPx,
    };
}

async function renderPdfRange(
    inputPath: string,
    derivedView: IPdfDerivedView | null,
    renderDir: string,
    range: IPdfOptimizePageRange,
    plannedPages: readonly TOptimizePdfRasterPagePlan[],
    raster: IOptimizeRasterSettings,
    expectedSourceWitness: IFileIdentity | null,
    context: IOptimizeProgressContext,
    onPageRendered: (processedCount: number) => void,
): Promise<IRenderedOptimizeRange> {
    const grayscale = raster.encoding.kind === 'black-and-white' || raster.encoding.grayscale;
    if (plannedPages.length === 0) {
        return {pages: []};
    }

    const brokerCapacityBytes = mainJobBroker.getSnapshot().capacity.estimatedResidentBytes;
    const hostPages: Array<Extract<TOptimizePdfRasterPagePlan, {kind: 'render' | 'probe'}>> = [];
    let initialMaxPagePixels = 0;
    for (const planned of plannedPages) {
        if (planned.kind === 'skip') {
            logger.debug('Optimize page skipped to keep original content', {
                pageNumber: planned.pageNumber,
                skipReason: planned.skipReason,
            });
            continue;
        }
        if (planned.kind === 'render' && planned.requiresRemoveCrop && derivedView === null) {
            logger.debug('Optimize off-crop page skipped because remove-crop derived view is unavailable', {
                pageNumber: planned.pageNumber,
            });
            continue;
        }
        if (planned.kind === 'render') {
            const pagePixels = planned.widthPx * planned.heightPx;
            const pageResources = estimatePdfRasterPageResources(
                OPTIMIZE_RASTER_OPEN_LIMITS,
                buildOptimizeRasterPageComplexity(pagePixels),
            );
            if (pageResources.estimatedResidentBytes > brokerCapacityBytes) {
                logger.warn('Keeping original content for Optimize page: estimated raster memory exceeds broker capacity', {
                    pageNumber: planned.pageNumber,
                    pagePixels,
                    estimatedResidentBytes: pageResources.estimatedResidentBytes,
                    brokerCapacityBytes,
                });
                continue;
            }
            if (pagePixels > initialMaxPagePixels) {
                initialMaxPagePixels = pagePixels;
            }
        }
        hostPages.push(planned);
    }

    if (hostPages.length === 0) {
        return {pages: []};
    }

    if (!canUsePdfRasterHost()) {
        throw new PdfRasterHostError('open', 'INVALID_STATE', 'PDF raster host is unavailable before Electron app is ready');
    }

    const renderedPages: IRenderedOptimizePage[] = [];
    const renderedPageNumbers = new Set<number>();
    const markPageRendered = (pageNumber: number) => {
        if (!renderedPageNumbers.has(pageNumber)) {
            renderedPageNumbers.add(pageNumber);
            onPageRendered(renderedPageNumbers.size);
        }
    };

    const usesDerivedView = derivedView !== null && hostPages.some((page) => page.kind === 'render' && page.requiresRemoveCrop);
    const openChunkHostJob = (complexity: IPdfRasterPageComplexity) =>
        openPdfRasterJob({
            sourcePath: usesDerivedView ? derivedView.path : inputPath,
            ...(usesDerivedView ? {derivedView} : expectedSourceWitness === null ? {} : {expectedSourceWitness}),
            limitPreset: 'optimize',
            complexity,
            scratchRoot: renderDir,
            ownerId: `pdf-optimize:${context.requestId}`,
            priority: 'user',
            ...(context.signal === undefined ? {} : {signal: context.signal}),
        });
    const cleanupHostOutputsList: Array<() => Promise<void>> = [];
    let hostJob: IPdfRasterJob | null = null;
    try {
        let activeComplexity = buildOptimizeRasterPageComplexity(initialMaxPagePixels);
        let activeLeaseBytes = estimatePdfRasterPageResources(OPTIMIZE_RASTER_OPEN_LIMITS, activeComplexity).estimatedResidentBytes;
        hostJob = await openChunkHostJob(activeComplexity);
        let renderedInCurrentJob = 0;
        let retainedCallerPagesBytes = 0;
        for (const entry of hostPages) {
            try {
                if (hostJob === null) {
                    hostJob = await openChunkHostJob(activeComplexity);
                    renderedInCurrentJob = 0;
                }
                let targetBox: IPdfRasterBox;
                let targetRotation: TPdfRasterQuarterRotation;
                let targetUserUnit: number;
                let targetPlan = entry.plan;
                let targetPagePixels: number;

                if (entry.kind === 'probe') {
                    if (typeof hostJob.probePage !== 'function') {
                        logger.warn('Optimize page skipped: PDF raster host does not support geometry probing', {
                            pageNumber: entry.pageNumber,
                            probeReason: entry.probeReason,
                        });
                        continue;
                    }
                    const probed = await hostJob.probePage({
                        page: entry.pageNumber,
                        timeoutMs: PDF_OPTIMIZE_RENDER_TIMEOUT_MS,
                        ...(context.signal === undefined ? {} : {signal: context.signal}),
                    });
                    const xPoints = probed.view[0];
                    const yPoints = probed.view[1];
                    const widthPoints = probed.view[2] - probed.view[0];
                    const heightPoints = probed.view[3] - probed.view[1];
                    if (
                        !hasFinitePositiveBox(xPoints, yPoints, widthPoints, heightPoints) ||
                        !Number.isFinite(probed.userUnit) ||
                        probed.userUnit <= 0
                    ) {
                        logger.warn('Optimize page skipped: probed page geometry remains unprovable', {
                            pageNumber: entry.pageNumber,
                            probeReason: entry.probeReason,
                        });
                        continue;
                    }
                    const probedDims = resolvePdfRasterDimensions(
                        {
                            widthPoints,
                            heightPoints,
                            rotation: probed.rotate,
                            userUnit: probed.userUnit,
                        },
                        raster.dpi,
                    );
                    if (!isWithinOptimizeRasterLimits(probedDims.widthPx, probedDims.heightPx)) {
                        logger.warn('Optimize page skipped: probed raster exceeds Optimize preset limits', {
                            pageNumber: entry.pageNumber,
                            widthPx: probedDims.widthPx,
                            heightPx: probedDims.heightPx,
                        });
                        continue;
                    }
                    targetPagePixels = probedDims.widthPx * probedDims.heightPx;
                    const probedComplexity = buildOptimizeRasterPageComplexity(targetPagePixels);
                    const probedResources = estimatePdfRasterPageResources(OPTIMIZE_RASTER_OPEN_LIMITS, probedComplexity);
                    const currentBrokerCapacityBytes = mainJobBroker.getSnapshot().capacity.estimatedResidentBytes;
                    if (probedResources.estimatedResidentBytes > currentBrokerCapacityBytes) {
                        logger.warn('Keeping original content for Optimize probed page: estimated raster memory exceeds broker capacity', {
                            pageNumber: entry.pageNumber,
                            pagePixels: targetPagePixels,
                            estimatedResidentBytes: probedResources.estimatedResidentBytes,
                            brokerCapacityBytes: currentBrokerCapacityBytes,
                        });
                        continue;
                    }
                    if (probedResources.estimatedResidentBytes > activeLeaseBytes) {
                        const closingJob = hostJob;
                        const keepCurrentOutputs = renderedInCurrentJob > 0;
                        hostJob = null;
                        await closingJob.close({
                            keepStagedOutputs: keepCurrentOutputs,
                            reason: 'Resizing optimize raster lease after probe',
                        });
                        if (keepCurrentOutputs) {
                            cleanupHostOutputsList.push(closingJob.cleanupStagedOutputs);
                        }
                        renderedInCurrentJob = 0;
                        hostJob = await openChunkHostJob(probedComplexity);
                        activeComplexity = probedComplexity;
                        activeLeaseBytes = probedResources.estimatedResidentBytes;
                    }
                    targetBox = {xPoints, yPoints, widthPoints, heightPoints};
                    targetRotation = probed.rotate;
                    targetUserUnit = probed.userUnit;
                    targetPlan = buildProbedOptimizePlan(
                        entry.plan,
                        targetBox,
                        targetRotation,
                        targetUserUnit,
                        probedDims.widthPx,
                        probedDims.heightPx,
                    );
                } else {
                    targetBox = entry.box;
                    targetRotation = entry.rotation;
                    targetUserUnit = entry.userUnit;
                    targetPagePixels = entry.widthPx * entry.heightPx;
                }

                // Display intent on white with annotations disabled: annotations stay live on
                // the page dictionary and are never baked into the replacement raster.
                const rendered = await hostJob.renderPage({
                    page: entry.pageNumber,
                    box: targetBox,
                    rotation: targetRotation,
                    userUnit: targetUserUnit,
                    dpi: raster.dpi,
                    intent: 'display',
                    annotations: 'disable',
                    channels: grayscale ? 1 : 3,
                    complexity: buildOptimizeRasterPageComplexity(targetPagePixels),
                    timeoutMs: PDF_OPTIMIZE_RENDER_TIMEOUT_MS,
                    retainedCallerPagesBytes,
                    ...(context.signal === undefined ? {} : {signal: context.signal}),
                });
                renderedInCurrentJob += 1;
                retainedCallerPagesBytes += rendered.bytes;
                renderedPages.push({
                    pageNumber: entry.pageNumber,
                    path: rendered.outputPath,
                    plan: targetPlan,
                });
                markPageRendered(entry.pageNumber);
            } catch (pageError) {
                if (!isOptimizeSkippableHostError(pageError, context.signal)) {
                    throw pageError;
                }
                logger.warn('Keeping original content for Optimize page after PDF raster host refusal', {
                    pageNumber: entry.pageNumber,
                    code: pageError.code,
                    stage: pageError.stage,
                    reason: pageError.message,
                });
                if (DOCUMENT_LEVEL_SKIP_CODES.has(pageError.code)) {
                    break;
                }
            }
        }
        if (hostJob !== null) {
            const keepStagedOutputs = renderedInCurrentJob > 0;
            // Prove K1 renderer exit and release the raster broker lease BEFORE image assembly.
            await hostJob.close({
                keepStagedOutputs,
                reason: keepStagedOutputs ? 'Optimize chunk rendered' : 'Optimize chunk skipped all pages',
            });
            if (keepStagedOutputs) {
                cleanupHostOutputsList.push(hostJob.cleanupStagedOutputs);
            }
            hostJob = null;
        }
    } catch (hostError) {
        let closeError: unknown;
        if (hostJob !== null) {
            try {
                await hostJob.close({
                    keepStagedOutputs: false,
                    reason: getErrorMessage(hostError),
                });
            } catch (teardownError) {
                closeError = teardownError;
            }
            hostJob = null;
        }
        // K1: Unproven renderer termination takes precedence; never continue or delete scratch.
        if (closeError !== undefined) {
            throw closeError;
        }
        if (getUnprovenNativeTerminationDetail(hostError) === undefined) {
            for (const cleanupOutputs of cleanupHostOutputsList) {
                await cleanupOutputs().catch(() => undefined);
            }
        }
        if (isOptimizeSkippableHostError(hostError, context.signal)) {
            logger.warn('Keeping original content for Optimize chunk after PDF raster host refusal', {
                firstPage: range.firstPage,
                lastPage: range.lastPage,
                code: hostError.code,
                stage: hostError.stage,
                reason: hostError.message,
            });
            return {pages: []};
        }
        throw hostError;
    }

    renderedPages.sort((left, right) => left.pageNumber - right.pageNumber);
    const cleanupHostOutputs =
        cleanupHostOutputsList.length === 0
            ? undefined
            : async () => {
                  for (const cleanupOutputs of cleanupHostOutputsList) {
                      await cleanupOutputs();
                  }
              };
    return {
        pages: renderedPages,
        ...(cleanupHostOutputs === undefined ? {} : {cleanup: cleanupHostOutputs}),
    };
}

async function writeChunkManifest(renderedPages: readonly IRenderedOptimizePage[], manifestPath: string, raster: IOptimizeRasterSettings) {
    const lines: string[] = [];
    for (const renderedPage of renderedPages) {
        const pageSize = [renderedPage.plan.widthPts.toFixed(6), renderedPage.plan.heightPts.toFixed(6)];
        lines.push(
            raster.encoding.kind === 'black-and-white'
                ? ['image-bw', ...pageSize, renderedPage.path].join('\t')
                : ['image-jpeg', ...pageSize, String(raster.encoding.quality), renderedPage.path].join('\t'),
        );
    }
    await writeFile(manifestPath, `${lines.join('\n')}\n`, 'utf8');
}

async function assembleRenderedChunk(
    renderedPages: readonly IRenderedOptimizePage[],
    renderDir: string,
    chunkPath: string,
    assembledBeforeChunk: number,
    pageCount: number,
    raster: IOptimizeRasterSettings,
    context: IOptimizeProgressContext,
) {
    const manifestPath = join(renderDir, 'pages.tsv');
    await writeChunkManifest(renderedPages, manifestPath, raster);
    // Chunks stay files until the pages are placed, so they are not held to
    // the cap on bytes returned into memory. Admit the combine phase through
    // mainJobBroker so host-I/O WASM workers stay within broker CPU/memory
    // budgets and report K1 termination proofs to the active lease.
    const capacity = mainJobBroker.getSnapshot().capacity;
    const {workerCount, resources} = resolvePdfImageCombineLeaseResources({
        capacity,
        pageCount: renderedPages.length,
    });
    const ok = await mainJobBroker.run(
        {
            ownerId: `pdf-optimize:${context.requestId}`,
            kind: 'pdf-image-combine',
            priority: 'user',
            resources,
            ...(context.signal ? {signal: context.signal} : {}),
        },
        (brokerRun) =>
            writePdfWithNativeImageCombineManifest(manifestPath, chunkPath, {
                brokerRun,
                combineThreads: workerCount,
                maxPages: renderedPages.length,
                outputMode: 'file-backed',
                onProgress: (progress) => emitProgress(context, 'assembling', assembledBeforeChunk + progress.processed, pageCount),
                ...(context.signal ? {signal: context.signal} : {}),
            }),
    );
    if (!ok) {
        throw new Error('Native PDF image assembler failed to write the re-encoded pages');
    }

    await assertNonEmptyPdfOutput(chunkPath, 'Optimizing scanned PDF chunk');
}

/** A direct image rewrite stands in for rendering a page whose image holds no more than this over the DPI cap. */
const DIRECT_RECOMPRESS_DPI_TOLERANCE = 1.2;

/**
 * The DPI to render an eligible scan page at, or null when the page is not
 * rendered: either `recompress-images` rewrites its one image in place
 * (cheaper, and it keeps the page's own image), or neither the page nor the
 * cap names a DPI.
 */
export function resolveOptimizePageRenderDpi(resolved: IResolvedPdfOptimizeSettings, page: IClassifiedPage): number | null {
    if (resolved.pageRaster === null) {
        return null;
    }
    const directImageFits =
        resolved.maxDpi === null || (page.sourceDpi !== null && page.sourceDpi <= resolved.maxDpi * DIRECT_RECOMPRESS_DPI_TOLERANCE);
    if (resolved.colorMode !== 'blackAndWhite' && resolved.recompressFlateImages && page.directRecompressEligible && directImageFits) {
        return null;
    }
    return resolveEffectiveRenderDpi(resolved.pageRaster.maxDpi, page.sourceDpi, resolved.imageScale);
}

/** Groups pages by the DPI they render at, keeping page order within each group. */
function groupPagesByDpi(pages: ReadonlyArray<{pageSize: IPdfPageSize; dpi: number}>) {
    const groups = new Map<number, IPdfPageSize[]>();
    for (const {pageSize, dpi} of pages) {
        const group = groups.get(dpi);
        if (group) {
            group.push(pageSize);
        } else {
            groups.set(dpi, [pageSize]);
        }
    }
    return groups;
}

/**
 * Renders the eligible scan pages of `inputPath` again, each at its own
 * effective DPI, and returns the re-encoded pages to put in their place.
 * Pages the host refuses keep their original content.
 */
async function renderScanPageReplacements(
    inputPath: string,
    tempDir: string,
    pageCount: number,
    resolved: IResolvedPdfOptimizeSettings & {pageRaster: NonNullable<IResolvedPdfOptimizeSettings['pageRaster']>},
    context: IOptimizeProgressContext,
): Promise<IReplacementPage[]> {
    const replacements: IReplacementPage[] = [];
    const {encoding} = resolved.pageRaster;
    const expectedSourceWitness = await readFileIdentity(inputPath);
    context.pages = {
        total: pageCount,
        rendered: 0,
        assembled: 0,
    };
    emitProgress(context, 'rendering', 0, pageCount);
    const pdfPageOpsBinary = resolveNativePageOpsPath();
    if (!pdfPageOpsBinary) {
        throw new Error('evb-pdf-page-ops is unavailable for PDF optimization');
    }
    const pageSizeStore = createPdfPageSizeStore(inputPath, {
        pdfPageOpsBinary,
        tempDir,
        nativeMetadataOnly: true,
        ...signalOptions(context),
    });
    let derivedView: IPdfDerivedView | null = null;
    let rasterError: unknown;
    let hasRasterError = false;
    let disposeError: unknown;
    try {
        // Whether a page needs the remove-crop view does not depend on DPI; the
        // lowest DPI skips only pages too large to render at any DPI.
        const offCropPages: number[] = [];
        let scannedPageCount = 0;
        await pageSizeStore.forEachChunk((chunk) => {
            for (const pageSize of chunk.pages) {
                scannedPageCount += 1;
                const planned = planOptimizePdfRasterPage(pageSize, PDF_OPTIMIZE_DPI_BOUNDS.min);
                if (planned.kind === 'render' && planned.requiresRemoveCrop) {
                    offCropPages.push(planned.pageNumber);
                }
            }
        });
        if (scannedPageCount !== pageCount) {
            throw new Error(`PDF optimization received ${scannedPageCount} page sizes, expected ${pageCount}`);
        }
        if (offCropPages.length > 0) {
            try {
                derivedView = await createPdfDerivedView({
                    kind: 'remove-crop',
                    sourcePath: inputPath,
                    ...(expectedSourceWitness === null ? {} : {sourceWitness: expectedSourceWitness}),
                    pages: offCropPages,
                    scratchRoot: tempDir,
                    ownerId: `pdf-optimize:${context.requestId}`,
                    priority: 'user',
                    pageOpsBinaryPath: pdfPageOpsBinary,
                    ...(context.signal === undefined ? {} : {signal: context.signal}),
                });
            } catch (viewError) {
                if (isDerivedViewFatalError(viewError, context.signal)) {
                    throw viewError;
                }
                logger.warn('Keeping original content for Optimize off-crop pages after remove-crop derived view refusal', {
                    pages: offCropPages,
                    error: getErrorMessage(viewError),
                });
                derivedView = null;
            }
        }

        const channels: TPdfRasterChannels = encoding.kind === 'black-and-white' || encoding.grayscale ? 1 : 3;
        let classifiedUpTo = 0;
        let classifiedWindow = new Map<number, IClassifiedPage>();
        let renderedPagesDone = 0;
        let assembledPagesDone = 0;
        for (const range of createPageRanges(pageCount)) {
            context.signal?.throwIfAborted();
            if (range.firstPage > classifiedUpTo) {
                const windowEnd = Math.min(pageCount, Math.max(range.lastPage, range.firstPage + PDF_OPTIMIZE_CLASSIFY_WINDOW_PAGES - 1));
                classifiedWindow = await classifyPageImages(inputPath, range.firstPage, windowEnd, signalOptions(context));
                classifiedUpTo = windowEnd;
            }
            const rangePageCount = range.lastPage - range.firstPage + 1;
            const renderDpiByPage = new Map<number, number>();
            for (let pageNumber = range.firstPage; pageNumber <= range.lastPage; pageNumber += 1) {
                const page = classifiedWindow.get(pageNumber);
                if (page?.outcome !== 'eligible') {
                    continue;
                }
                const dpi = resolveOptimizePageRenderDpi(resolved, page);
                if (dpi !== null) {
                    renderDpiByPage.set(pageNumber, dpi);
                }
            }
            const skippedInRange = rangePageCount - renderDpiByPage.size;
            if (skippedInRange > 0) {
                renderedPagesDone += skippedInRange;
                assembledPagesDone += skippedInRange;
                emitProgress(context, 'rendering', renderedPagesDone, pageCount);
                emitProgress(context, 'assembling', assembledPagesDone, pageCount);
            }
            if (renderDpiByPage.size === 0) {
                continue;
            }
            const rangePageSizes = (await pageSizeStore.readRange(range.firstPage, range.lastPage + 1)).filter((page) =>
                renderDpiByPage.has(page.pageNumber),
            );
            if (rangePageSizes.length !== renderDpiByPage.size) {
                throw new Error(`PDF optimization received ${rangePageSizes.length} page sizes, expected ${renderDpiByPage.size}`);
            }
            const groups = groupPagesByDpi(rangePageSizes.map((pageSize) => ({pageSize, dpi: renderDpiByPage.get(pageSize.pageNumber)!})));
            for (const [dpi, pageSizes] of groups) {
                const raster: IOptimizeRasterSettings = {dpi, encoding};
                const plannedPages = pageSizes.map((pageSize) => planOptimizePdfRasterPage(pageSize, dpi));
                for (const chunk of splitOptimizeRasterPageChunks(plannedPages, dpi, channels)) {
                    const chunkPath = join(tempDir, `chunk-${String(chunk.range.firstPage).padStart(6, '0')}.pdf`);
                    const chunkPageCount = chunk.plannedPages.length;
                    const renderedBeforeChunk = renderedPagesDone;
                    const assembledAfterChunk = assembledPagesDone + chunkPageCount;
                    await usingManagedScratchScope('pdfExport-', tempDir, async (renderDir) => {
                        const renderedRange = await renderPdfRange(
                            inputPath,
                            derivedView,
                            renderDir,
                            chunk.range,
                            chunk.plannedPages,
                            raster,
                            expectedSourceWitness,
                            context,
                            (renderedInChunk) => emitProgress(context, 'rendering', renderedBeforeChunk + renderedInChunk, pageCount),
                        );
                        let chunkError: unknown;
                        try {
                            renderedPagesDone = renderedBeforeChunk + chunkPageCount;
                            emitProgress(context, 'rendering', renderedPagesDone, pageCount);
                            if (renderedRange.pages.length > 0) {
                                await assembleRenderedChunk(
                                    renderedRange.pages,
                                    renderDir,
                                    chunkPath,
                                    assembledPagesDone,
                                    pageCount,
                                    raster,
                                    context,
                                );
                                for (const [index, renderedPage] of renderedRange.pages.entries()) {
                                    replacements.push({
                                        pageNumber: renderedPage.pageNumber,
                                        replacement: chunkPath,
                                        replacementPageNumber: index + 1,
                                    });
                                }
                            }
                            assembledPagesDone = assembledAfterChunk;
                            emitProgress(context, 'assembling', assembledPagesDone, pageCount);
                        } catch (error) {
                            chunkError = error;
                            throw error;
                        } finally {
                            if (getUnprovenNativeTerminationDetail(chunkError) === undefined) {
                                await renderedRange.cleanup?.().catch(() => undefined);
                            }
                        }
                    });
                }
            }
        }
    } catch (error) {
        rasterError = error;
        hasRasterError = true;
    } finally {
        if (derivedView !== null) {
            try {
                await derivedView.dispose();
            } catch (error) {
                disposeError = error;
            }
            derivedView = null;
        }
        await pageSizeStore.close().catch(() => undefined);
    }
    if (disposeError !== undefined && (getUnprovenNativeTerminationDetail(disposeError) !== undefined || !hasRasterError)) {
        throw disposeError;
    }
    if (hasRasterError) {
        throw rasterError;
    }
    replacements.sort((left, right) => left.pageNumber - right.pageNumber);
    return replacements;
}

/** What the image passes changed, summed over passes. */
interface IOptimizeTally {
    changedPages: Set<number>;
    recompressedImages: number;
    flateConvertedImages: number;
    losslessJpegStripped: number;
    losslessBilevelReencoded: number;
    thumbnailsStripped: number;
}

function addRecompressReport(tally: IOptimizeTally, report: IRecompressImagesReport) {
    for (const pageNumber of report.pages) {
        tally.changedPages.add(pageNumber);
    }
    if (report.summary === undefined) {
        tally.recompressedImages += report.images.filter((image) => image.outcome === 'recompressed').length;
        return;
    }
    tally.recompressedImages += report.summary.jpegRecompressed;
    tally.flateConvertedImages += report.summary.flateConverted;
    tally.losslessJpegStripped += report.summary.losslessJpegStripped;
    tally.losslessBilevelReencoded += report.summary.losslessBilevelReencoded;
    tally.thumbnailsStripped += report.summary.thumbnailsStripped;
}

function buildDiagnostics(tally: IOptimizeTally, replacedPages: readonly number[], linearizeRequested: boolean): IPdfOptimizeDiagnostics {
    const changedPageNumbers = [...new Set([...replacedPages, ...tally.changedPages])].sort((left, right) => left - right);
    return {
        replacedPages: replacedPages.length,
        recompressedImages: tally.recompressedImages,
        flateConvertedImages: tally.flateConvertedImages,
        losslessJpegStripped: tally.losslessJpegStripped,
        losslessBilevelReencoded: tally.losslessBilevelReencoded,
        thumbnailsStripped: tally.thumbnailsStripped,
        linearizeRequested,
        changedPageNumbers: changedPageNumbers.slice(0, PDF_OPTIMIZE_MAX_CHANGED_PAGE_NUMBERS),
    };
}

async function pathExists(path: string) {
    try {
        await stat(path);
        return true;
    } catch (error) {
        if (isErrnoException(error) && error.code === 'ENOENT') {
            return false;
        }
        throw error;
    }
}

interface IOptimizePassesResult {
    validation: IPdfValidationResult;
    diagnostics: IPdfOptimizeDiagnostics;
    optimizedPages: number;
}

/**
 * Runs the optimization passes on `inputPath` and writes the compacted result
 * to `candidatePath`. Each image pass reads the previous pass's output and
 * appends a revision only when it changed something; the closing qpdf pass
 * always runs and must succeed, so superseded objects never reach the
 * candidate.
 */
async function runOptimizePasses(
    inputPath: string,
    candidatePath: string,
    tempDir: string,
    pageCount: number,
    resolved: IResolvedPdfOptimizeSettings,
    context: IOptimizeProgressContext,
    chain: OptimizeAppendChain | null,
): Promise<IOptimizePassesResult> {
    const cancellation = signalOptions(context);
    const tally: IOptimizeTally = {
        changedPages: new Set(),
        recompressedImages: 0,
        flateConvertedImages: 0,
        losslessJpegStripped: 0,
        losslessBilevelReencoded: 0,
        thumbnailsStripped: 0,
    };
    let current = inputPath;
    let replacedPages: number[] = [];
    const runRecompressPass = async (outputName: string, instructions: IRecompressImagesInstructions) => {
        const output = join(tempDir, outputName);
        const report = await recompressImages({input: current, output}, instructions, cancellation, chain ?? undefined);
        addRecompressReport(tally, report);
        if (chain) {
            current = chain.inputPath;
        } else if (await pathExists(output)) {
            current = output;
        }
    };

    if (resolved.mode === 'lossless') {
        if (resolved.losslessImageOptimization || resolved.stripThumbnails) {
            emitProgress(context, 'compressingImages', pageCount, pageCount);
            await runRecompressPass('lossless-images.pdf', {
                maxByteRatio: LOSSLESS_MAX_BYTE_RATIO,
                losslessOnly: true,
                stripThumbnails: resolved.stripThumbnails,
                // Thumbnails alone: every page's images stay as they are.
                ...(resolved.losslessImageOptimization ? {} : {skipPages: Array.from({length: pageCount}, (_, index) => index + 1)}),
            });
        }
    } else {
        const {pageRaster} = resolved;
        if (pageRaster !== null && pageCount > 0) {
            const replacements = await renderScanPageReplacements(inputPath, tempDir, pageCount, {...resolved, pageRaster}, context);
            emitProgress(context, 'compressingImages', pageCount, pageCount);
            if (replacements.length > 0) {
                const replacedPath = join(tempDir, 'replaced-pages.pdf');
                replacedPages = await replacePageImages(
                    {input: current, output: replacedPath},
                    replacements,
                    cancellation,
                    chain ?? undefined,
                );
                if (chain) {
                    current = chain.inputPath;
                } else if (replacedPages.length > 0) {
                    current = replacedPath;
                }
            }
        }
        emitProgress(context, 'compressingImages', pageCount, pageCount);
        await runRecompressPass('recompressed-images.pdf', {
            targetDpi: resolved.maxDpi,
            quality: resolved.jpegQuality,
            maxByteRatio: resolved.maxByteRatio,
            skipPages: replacedPages,
            colorMode: resolved.imageColorMode,
            recompressFlateImages: resolved.recompressFlateImages,
            ...(resolved.imageScale < 1 ? {imageScale: resolved.imageScale} : {}),
            stripThumbnails: resolved.stripThumbnails,
        });
        if (resolved.losslessImageOptimization) {
            await runRecompressPass('lossless-images.pdf', {
                maxByteRatio: LOSSLESS_MAX_BYTE_RATIO,
                losslessOnly: true,
                skipPages: replacedPages,
            });
        }
    }

    emitProgress(context, 'optimizing', pageCount, pageCount);
    await chain?.assertSourceUnchanged();
    await rewritePdfForOptimize(current, candidatePath, {
        compressStreams: resolved.qpdf.compressStreams,
        linearize: resolved.qpdf.linearize,
        ...cancellation,
        ...(chain ? {appendInput: chain.manifest} : {}),
    });
    emitProgress(context, 'validating', pageCount, pageCount);
    const validation = await validatePdfFile(candidatePath, cancellation);
    await chain?.assertSourceUnchanged();
    const diagnostics = buildDiagnostics(tally, replacedPages, resolved.linearize);
    return {
        validation,
        diagnostics,
        optimizedPages: new Set([...replacedPages, ...tally.changedPages]).size,
    };
}

/**
 * Rewriting a signed, encrypted, PDF/A or XFA document breaks what makes it
 * one, so Optimize refuses it before any work, as Save As skips it. A failed
 * analysis proves nothing and refuses too.
 */
export async function assertPdfOptimizationEligible(inputPath: string, signal: AbortSignal | undefined) {
    const skipReason = getPdfLosslessOptimizationSkipReason(await analyzePdfConformanceFile(inputPath, signal ? {signal} : {}));
    if (skipReason) {
        throw new Error(`Optimize PDF does not rewrite a ${skipReason}: it would no longer be one.`);
    }
}

/** An optimized copy written beside the caller's target, and what it saves. */
export interface IPdfOptimizeCandidateFile {
    /** `ready`: `candidatePath` holds a valid copy strictly smaller than the input. Otherwise nothing is left there. */
    outcome: 'ready' | 'not-smaller' | 'invalid';
    preset: TPdfOptimizePreset;
    originalBytes: number;
    optimizedBytes: number | null;
    optimizedPages: number;
    pageCount: number;
    validation: IPdfValidationResult;
    diagnostics: IPdfOptimizeDiagnostics;
}

/**
 * Writes an optimized copy of `inputPath` to `candidatePath` and keeps it only
 * when it is valid and strictly smaller. Lossless runs strip JPEG metadata,
 * re-encode one-bit images and drop thumbnails, as their settings ask; lossy
 * runs also render scan pages again at their effective DPI and recompress the
 * images other pages draw. Every run closes with a compacting qpdf rewrite.
 */
export async function optimizePdfCandidateFile(
    inputPath: string,
    candidatePath: string,
    options: IPdfOptimizeOptions,
    optimizeOptions: IOptimizePdfToFileOptions,
    publish?: (assertSourceCurrent: () => Promise<void>) => Promise<void>,
): Promise<IPdfOptimizeCandidateFile> {
    const resolved = resolvePdfOptimizeSettings(normalizePdfOptimizeOptions(options));
    const context: IOptimizeProgressContext = {
        ...(optimizeOptions.cancelGroup ? {cancelGroup: optimizeOptions.cancelGroup} : {}),
        requestId: optimizeOptions.requestId,
        preset: resolved.preset,
        ...(optimizeOptions.signal ? {signal: optimizeOptions.signal} : {}),
        ...(optimizeOptions.onProgress ? {emit: optimizeOptions.onProgress} : {}),
    };
    const appendExtents = optimizeOptions.appendExtents ?? runtimeConfig.optimizeAppendExtents;
    const scratchRoot = getAppTempDir();
    const simulateCloneMiss = appendExtents === 'simulate-clone-miss';
    const canUseExtents =
        (simulateCloneMiss || (appendExtents === 'pilot' && process.platform === 'linux')) &&
        (await stat(scratchRoot, {bigint: true})).dev === (await stat(dirname(candidatePath), {bigint: true})).dev;
    const chain = canUseExtents ? await OptimizeAppendChain.open(inputPath, simulateCloneMiss) : null;
    let keepCandidate = false;
    let ownsCandidate = chain === null;
    try {
        const originalBytes = (await stat(inputPath)).size;
        await assertPdfOptimizationEligible(inputPath, optimizeOptions.signal);
        emitProgress(context, 'preparing', 0, 1);
        const pageCount = await getPdfPageCount(inputPath, signalOptions(context));
        const assertSourceCurrent = async () => {
            await chain?.assertSourceUnchanged();
            optimizeOptions.signal?.throwIfAborted();
        };
        const {passes, optimizedBytes} = await usingManagedScratchScope('pdfExport-scope-', scratchRoot, async (tempDir) => {
            const validationPath = chain ? join(tempDir, 'optimized.pdf') : candidatePath;
            const passes = await runOptimizePasses(inputPath, validationPath, tempDir, pageCount, resolved, context, chain);
            if (!passes.validation.isValid) {
                return {passes, optimizedBytes: null};
            }
            const optimizedBytes = (await stat(validationPath)).size;
            if (chain && optimizedBytes < originalBytes) {
                await assertSourceCurrent();
                await moveFileToMissingPath(validationPath, candidatePath);
                ownsCandidate = true;
            }
            return {passes, optimizedBytes};
        });
        const result = {
            preset: resolved.preset,
            originalBytes,
            optimizedPages: passes.optimizedPages,
            pageCount,
            validation: passes.validation,
            diagnostics: passes.diagnostics,
        };
        if (optimizedBytes === null) {
            return {...result, outcome: 'invalid', optimizedBytes: null};
        }
        if (optimizedBytes >= originalBytes) {
            emitProgress(context, 'complete', 1, 1);
            return {...result, outcome: 'not-smaller', optimizedBytes};
        }
        await assertSourceCurrent();
        await publish?.(assertSourceCurrent);
        emitProgress(context, 'complete', 1, 1);
        keepCandidate = !publish;
        return {...result, outcome: 'ready', optimizedBytes};
    } finally {
        if (ownsCandidate && !keepCandidate) {
            await rm(candidatePath, {force: true}).catch(() => undefined);
        }
        await chain?.close();
    }
}

/**
 * Writes an optimized copy of `inputPath` to `outputPath` only when the copy
 * is smaller. Otherwise nothing is written and the result says so with the
 * size the best attempt reached.
 */
export async function optimizePdfToFile(
    inputPath: string,
    outputPath: string,
    options: IPdfOptimizeOptions,
    optimizeOptions: IOptimizePdfToFileOptions,
): Promise<IPdfOptimizeResult> {
    const candidatePath = makeSiblingTempPath(outputPath);
    const {outcome, validation, ...sizes} = await optimizePdfCandidateFile(
        inputPath,
        candidatePath,
        options,
        optimizeOptions,
        (assertSourceCurrent) =>
            atomicReplace(candidatePath, outputPath, {
                // A source change or cancellation found before the rename leaves the destination as it was.
                assertDestinationCurrent: async () => {
                    await assertDestinationWritable(outputPath);
                    await assertSourceCurrent();
                },
            }),
    );
    return outcome === 'ready'
        ? {...sizes, outcome: 'saved', path: requireDocumentRef(outputPath), validation}
        : {...sizes, outcome, path: null, validation};
}
