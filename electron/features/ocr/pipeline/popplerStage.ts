import {app} from 'electron';
import {
    PDF_RASTER_LIMIT_PRESETS,
    type IPdfRasterBox,
    type TPdfRasterFailureCode,
    type TPdfRasterQuarterRotation,
} from '@contracts/pdfRasterJob';
import {computePnmByteLength} from '@ocr-core/ppmRaster';
import type {IOcrPageSizeInches} from '@electron/features/ocr/pipeline/pdfPageSizeProbe';
import type {TWorkerLog} from '@electron/features/ocr/pipeline/types';
import type {IPdfDerivedView} from '@electron/pdf/pdfDerivedView';
import {
    estimatePdfRasterScratchBytes,
    openPdfRasterJob,
    PDF_RASTER_DEFAULT_MAX_SCRATCH_BYTES,
    PdfRasterHostError,
    type IPdfRasterJob,
} from '@electron/pdf/pdfRasterHost';
import {abortErrorFromSignal, isAbortError} from '@electron/utils/abort';
import {getErrorMessage} from '@electron/utils/error';
import type {IFileIdentity} from '@electron/utils/fileIdentity';
import {getUnprovenNativeTerminationDetail} from '@electron/utils/nativeTerminationProof';
import type {IJobBrokerRunContext, JobBroker} from '@electron/resources/jobBroker';
import type {IScanCleanupRasterRenderLimits} from '@evb/scan-cleanup/core/types';
import {
    resolvePdfRasterDimensions,
    resolvePopplerPageRenderPlan,
    scalePdfDpiForPoppler,
    type IPopplerPixelSlice,
} from '@pdf-core/popplerPageGeometry';

const OCR_RASTER_PAGE_TIMEOUT_MS = 2 * 60 * 1000;
const OCR_MAX_RASTER_PIXELS = PDF_RASTER_LIMIT_PRESETS.ocr.maxPixels;
const OCR_MAX_RASTER_DIMENSION_PX = PDF_RASTER_LIMIT_PRESETS.ocr.maxDimensionPx;
const BOX_EQUALITY_EPSILON = 1e-4;
const PPM_RGB_CHANNELS = 3;

export const OCR_RASTER_POLICY_VERSION = 1;
export const OCR_RASTER_PAINT_OPTIONS = {
    intent: 'display',
    annotations: 'enable',
    channels: PPM_RGB_CHANNELS,
} as const;

const OCR_PAGE_FAILURE_HOST_CODES: ReadonlySet<TPdfRasterFailureCode> = new Set([
    'DIMENSION_MISMATCH',
    'RANGE_LIMIT_EXCEEDED',
    'RASTER_TOO_LARGE',
    'DOCUMENT_OPEN_FAILED',
    'RENDER_FAILED',
    'COMPLEXITY_BUDGET_EXCEEDED',
    'SCRATCH_BUDGET_EXCEEDED',
    'STAGING_DISK_BUDGET',
    'LAYER_POLICY_UNAVAILABLE',
    'PAGE_OUT_OF_RANGE',
]);

const DOCUMENT_LEVEL_FAILURE_CODES: ReadonlySet<TPdfRasterFailureCode> = new Set(['RANGE_LIMIT_EXCEEDED', 'DOCUMENT_OPEN_FAILED']);

export type TOcrPdfRasterProbeReason = 'missing-geometry' | 'unprovable-user-unit' | 'unprovable-box';
export type TOcrPdfRasterRefusalReason = 'raster-too-large';

export interface IOcrPdfRasterHostPagePlan {
    /** Physical target DPI (never Poppler's `dpi * userUnit`). */
    dpi: number;
    box: IPdfRasterBox;
    rotation: TPdfRasterQuarterRotation;
    userUnit: number;
    widthPx: number;
    heightPx: number;
    pnmBytes: number;
    /** True when the requested MediaBox extends beyond an intersecting CropBox and requires a D20 `remove-crop` view. */
    requiresRemoveCrop: boolean;
}

export function canUsePdfRasterHost() {
    return typeof app?.isReady === 'function' && app.isReady();
}

function isOcrPageFailureHostError(error: unknown, signal?: AbortSignal): error is PdfRasterHostError {
    if (signal?.aborted || isAbortError(error) || getUnprovenNativeTerminationDetail(error) !== undefined) {
        return false;
    }
    return error instanceof PdfRasterHostError && OCR_PAGE_FAILURE_HOST_CODES.has(error.code);
}

function formatOcrRasterTooLargeMessage(widthPx: number, heightPx: number) {
    return `OCR raster ${widthPx}x${heightPx} exceeds limits (${OCR_MAX_RASTER_PIXELS} pixels, ${OCR_MAX_RASTER_DIMENSION_PX} px max dimension)`;
}

function isWithinOcrRasterLimits(widthPx: number, heightPx: number) {
    const pixels = widthPx * heightPx;
    return (
        Number.isSafeInteger(pixels) &&
        pixels > 0 &&
        widthPx <= OCR_MAX_RASTER_DIMENSION_PX &&
        heightPx <= OCR_MAX_RASTER_DIMENSION_PX &&
        pixels <= OCR_MAX_RASTER_PIXELS
    );
}

export function createOcrRasterRenderLimits(pageSize: IOcrPageSizeInches, dpi: number): IScanCleanupRasterRenderLimits {
    return {
        expectedWidthPx: Math.max(1, Math.ceil(pageSize.width * dpi)),
        expectedHeightPx: Math.max(1, Math.ceil(pageSize.height * dpi)),
        maxPixels: OCR_MAX_RASTER_PIXELS,
        maxDimensionPx: OCR_MAX_RASTER_DIMENSION_PX,
    };
}

export function resolveOcrRasterRenderKey(
    limits: IScanCleanupRasterRenderLimits | undefined,
    dpi: number,
    renderBox?: 'auto' | 'cropbox' | 'mediabox',
) {
    if (
        limits === undefined ||
        limits.scaleToFitPx !== undefined ||
        limits.expectedWidthPx > limits.maxDimensionPx ||
        limits.expectedHeightPx > limits.maxDimensionPx ||
        limits.expectedWidthPx * limits.expectedHeightPx > limits.maxPixels
    ) {
        return null;
    }
    return `${renderBox === 'mediabox' ? 'mediabox' : 'cropbox'}:${String(dpi)}`;
}

export interface IOcrPageRasterPlan {
    popplerDpi: number;
    limits: IScanCleanupRasterRenderLimits | undefined;
    crop: IPopplerPixelSlice | undefined;
    renderBox: 'cropbox' | 'mediabox' | undefined;
    renderKey: string | null;
    rasterBytes: number;
    /** Present when the page's geometry renders directly on the isolated PDF.js raster host. */
    hostPlan?: IOcrPdfRasterHostPagePlan;
    /** Present when geometry is missing/unprovable and must be resolved via bounded `job.probePage`. */
    hostProbeReason?: TOcrPdfRasterProbeReason;
    /** Present when the page exceeds OCR's 45 MP / 40,000 px caps and must fail with its diagnostic. */
    hostRefusal?: {
        reason: TOcrPdfRasterRefusalReason;
        widthPx: number;
        heightPx: number;
        message: string;
    };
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

/**
 * Resolves how an OCR page runs on the isolated hidden-renderer PDF.js raster
 * host under D26: direct render (optionally via a job-scoped D20 `remove-crop`
 * derived view for off-crop MediaBox pages), bounded `probePage` geometry probe
 * for missing/unprovable geometry, or typed page refusal above OCR's 45 MP /
 * 40,000 px caps (never lowering DPI silently).
 */
export function resolveOcrPdfRasterHostPagePlan(
    pageSize: IOcrPageSizeInches | undefined,
    dpi: number,
):
    | {kind: 'render'; hostPlan: IOcrPdfRasterHostPagePlan}
    | {kind: 'probe'; probeReason: TOcrPdfRasterProbeReason}
    | {kind: 'refuse'; refusalReason: TOcrPdfRasterRefusalReason; widthPx: number; heightPx: number; message: string} {
    const geom = pageSize?.geometry;
    if (geom === undefined) {
        return {kind: 'probe', probeReason: 'missing-geometry'};
    }
    if (typeof geom.userUnit !== 'number' || !Number.isFinite(geom.userUnit) || geom.userUnit <= 0) {
        return {kind: 'probe', probeReason: 'unprovable-user-unit'};
    }
    if (!hasFinitePositiveBox(geom.xPoints, geom.yPoints, geom.widthPoints, geom.heightPoints) || !Number.isFinite(geom.rotation)) {
        return {kind: 'probe', probeReason: 'unprovable-box'};
    }

    const hasMediaBox = hasFinitePositiveBox(geom.mediaXPoints, geom.mediaYPoints, geom.mediaWidthPoints, geom.mediaHeightPoints);
    const hasCropBox = hasFinitePositiveBox(geom.cropXPoints, geom.cropYPoints, geom.cropWidthPoints, geom.cropHeightPoints);

    let effectiveBox: IPdfRasterBox;
    if (geom.renderBox === 'mediabox') {
        if (!hasMediaBox) {
            return {kind: 'probe', probeReason: 'unprovable-box'};
        }
        effectiveBox = {
            xPoints: geom.mediaXPoints!,
            yPoints: geom.mediaYPoints!,
            widthPoints: geom.mediaWidthPoints!,
            heightPoints: geom.mediaHeightPoints!,
        };
    } else if (hasMediaBox) {
        const mx0 = geom.mediaXPoints!;
        const my0 = geom.mediaYPoints!;
        const mx1 = mx0 + geom.mediaWidthPoints!;
        const my1 = my0 + geom.mediaHeightPoints!;
        const cx0 = Math.max(mx0, geom.xPoints);
        const cy0 = Math.max(my0, geom.yPoints);
        const cx1 = Math.min(mx1, geom.xPoints + geom.widthPoints);
        const cy1 = Math.min(my1, geom.yPoints + geom.heightPoints);
        if (cx1 <= cx0 + BOX_EQUALITY_EPSILON || cy1 <= cy0 + BOX_EQUALITY_EPSILON) {
            // Disjoint CropBox falls back to MediaBox in both page-ops and PDF.js.
            effectiveBox = {
                xPoints: mx0,
                yPoints: my0,
                widthPoints: geom.mediaWidthPoints!,
                heightPoints: geom.mediaHeightPoints!,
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
            xPoints: geom.xPoints,
            yPoints: geom.yPoints,
            widthPoints: geom.widthPoints,
            heightPoints: geom.heightPoints,
        };
    }

    // PDF.js clips page drawing to CropBox ∩ MediaBox; any request extending outside
    // a valid intersecting CropBox renders through a job-scoped D20 `remove-crop` view.
    let requiresRemoveCrop = false;
    if (hasCropBox) {
        let cropX0 = geom.cropXPoints!;
        let cropY0 = geom.cropYPoints!;
        let cropX1 = cropX0 + geom.cropWidthPoints!;
        let cropY1 = cropY0 + geom.cropHeightPoints!;
        let cropIntersectsMedia = true;
        if (hasMediaBox) {
            cropX0 = Math.max(cropX0, geom.mediaXPoints!);
            cropY0 = Math.max(cropY0, geom.mediaYPoints!);
            cropX1 = Math.min(cropX1, geom.mediaXPoints! + geom.mediaWidthPoints!);
            cropY1 = Math.min(cropY1, geom.mediaYPoints! + geom.mediaHeightPoints!);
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
            rotation: geom.rotation,
            userUnit: geom.userUnit,
        },
        dpi,
    );
    if (!isWithinOcrRasterLimits(hostDimensions.widthPx, hostDimensions.heightPx)) {
        return {
            kind: 'refuse',
            refusalReason: 'raster-too-large',
            widthPx: hostDimensions.widthPx,
            heightPx: hostDimensions.heightPx,
            message: formatOcrRasterTooLargeMessage(hostDimensions.widthPx, hostDimensions.heightPx),
        };
    }

    const pnmBytes = computePnmByteLength(hostDimensions.widthPx, hostDimensions.heightPx, PPM_RGB_CHANNELS).totalBytes;
    return {
        kind: 'render',
        hostPlan: {
            dpi,
            box: effectiveBox,
            rotation: hostDimensions.rotation,
            userUnit: hostDimensions.userUnit,
            widthPx: hostDimensions.widthPx,
            heightPx: hostDimensions.heightPx,
            pnmBytes,
            requiresRemoveCrop,
        },
    };
}

/**
 * Resolves the raster limits, scratch estimate, and PDF raster host D26 plan
 * for one OCR page at physical `dpi`.
 */
export function planOcrPageRaster(pageSize: IOcrPageSizeInches | undefined, dpi: number): IOcrPageRasterPlan {
    if (pageSize === undefined) {
        return {
            popplerDpi: dpi,
            limits: undefined,
            crop: undefined,
            renderBox: undefined,
            renderKey: null,
            rasterBytes: OCR_UNMEASURED_RASTER_BYTES,
            hostProbeReason: 'missing-geometry',
        };
    }
    if (pageSize.geometry !== undefined) {
        const plan = resolvePopplerPageRenderPlan(pageSize.geometry, dpi);
        const limits: IScanCleanupRasterRenderLimits = {
            expectedWidthPx: plan.widthPx,
            expectedHeightPx: plan.heightPx,
            maxPixels: OCR_MAX_RASTER_PIXELS,
            maxDimensionPx: OCR_MAX_RASTER_DIMENSION_PX,
        };
        const rasterBytes = estimateOcrRasterBytes(limits);
        const hostDecision = resolveOcrPdfRasterHostPagePlan(pageSize, dpi);
        const hostFields =
            hostDecision.kind === 'render'
                ? {hostPlan: hostDecision.hostPlan}
                : hostDecision.kind === 'probe'
                  ? {hostProbeReason: hostDecision.probeReason}
                  : {
                        hostRefusal: {
                            reason: hostDecision.refusalReason,
                            widthPx: hostDecision.widthPx,
                            heightPx: hostDecision.heightPx,
                            message: hostDecision.message,
                        },
                    };
        if (plan.kind === 'media-slice' || plan.kind === 'fractional-crop') {
            return {
                popplerDpi: plan.popplerDpi,
                limits,
                crop: plan.kind === 'media-slice' ? plan.slice : plan.fallbackSlice,
                renderBox: 'mediabox',
                renderKey: null,
                rasterBytes,
                ...hostFields,
            };
        }
        const renderBox = plan.kind === 'mediabox' ? 'mediabox' : 'cropbox';
        return {
            popplerDpi: plan.popplerDpi,
            limits,
            crop: undefined,
            renderBox,
            renderKey: resolveOcrRasterRenderKey(limits, plan.popplerDpi, renderBox),
            rasterBytes,
            ...hostFields,
        };
    }
    const popplerDpi = scalePdfDpiForPoppler(dpi, pageSize.userUnit);
    const limits = createOcrRasterRenderLimits(pageSize, dpi);
    if (!isWithinOcrRasterLimits(limits.expectedWidthPx, limits.expectedHeightPx)) {
        return {
            popplerDpi,
            limits,
            crop: undefined,
            renderBox: undefined,
            renderKey: null,
            rasterBytes: estimateOcrRasterBytes(limits),
            hostRefusal: {
                reason: 'raster-too-large',
                widthPx: limits.expectedWidthPx,
                heightPx: limits.expectedHeightPx,
                message: formatOcrRasterTooLargeMessage(limits.expectedWidthPx, limits.expectedHeightPx),
            },
        };
    }
    return {
        popplerDpi,
        limits,
        crop: undefined,
        renderBox: undefined,
        renderKey: resolveOcrRasterRenderKey(limits, popplerDpi),
        rasterBytes: estimateOcrRasterBytes(limits),
        hostProbeReason: 'missing-geometry',
    };
}

function resolvePlannedHostPageBytes(page: {
    hostPlan?: IOcrPdfRasterHostPagePlan;
    hostProbeReason?: TOcrPdfRasterProbeReason;
    rasterBytes?: number;
}) {
    if (page.hostPlan !== undefined) {
        const dims = resolvePdfRasterDimensions(
            {
                widthPoints: page.hostPlan.box.widthPoints,
                heightPoints: page.hostPlan.box.heightPoints,
                rotation: page.hostPlan.rotation,
                userUnit: page.hostPlan.userUnit,
            },
            page.hostPlan.dpi,
        );
        return computePnmByteLength(dims.widthPx, dims.heightPx, PPM_RGB_CHANNELS).totalBytes;
    }
    if (page.hostProbeReason !== undefined) {
        return page.rasterBytes ?? OCR_UNMEASURED_RASTER_BYTES;
    }
    return 0;
}

/**
 * Dynamically splits a planned batch of OCR pages so adding the next
 * host-rendered page never pushes `estimatePdfRasterScratchBytes` (OPFS spool
 * + staged download + session overhead + retained earlier batch pages) past
 * `maxScratchBytes`, always keeping at least one page per batch.
 */
export function splitOcrHostRasterBatches<
    TPage extends {
        pageNumber: number;
        hostPlan?: IOcrPdfRasterHostPagePlan;
        hostProbeReason?: TOcrPdfRasterProbeReason;
        rasterBytes?: number;
    },
>(batch: readonly TPage[], maxScratchBytes = PDF_RASTER_DEFAULT_MAX_SCRATCH_BYTES): TPage[][] {
    if (batch.length === 0) {
        return [];
    }
    const chunks: TPage[][] = [];
    let current: TPage[] = [];
    let retainedHostBytes = 0;

    for (const page of batch) {
        const nextPageBytes = resolvePlannedHostPageBytes(page);
        if (
            nextPageBytes > 0 &&
            current.length > 0 &&
            retainedHostBytes > 0 &&
            estimatePdfRasterScratchBytes(nextPageBytes, retainedHostBytes) > maxScratchBytes
        ) {
            chunks.push(current);
            current = [];
            retainedHostBytes = 0;
        }
        current.push(page);
        retainedHostBytes += nextPageBytes;
    }

    if (current.length > 0) {
        chunks.push(current);
    }
    return chunks;
}

/** Peak scratch reserved while `pdfRasterHost` renders a batch of OCR pages. */
export function estimateOcrHostBatchPeakScratchBytes(
    batch: readonly {hostPlan?: IOcrPdfRasterHostPagePlan; hostProbeReason?: TOcrPdfRasterProbeReason; rasterBytes?: number}[],
): number {
    let retainedHostBytes = 0;
    let peakBytes = 0;
    for (const page of batch) {
        const nextPageBytes = resolvePlannedHostPageBytes(page);
        if (nextPageBytes <= 0) {
            continue;
        }
        peakBytes = Math.max(peakBytes, estimatePdfRasterScratchBytes(nextPageBytes, retainedHostBytes));
        retainedHostBytes += nextPageBytes;
    }
    return peakBytes;
}

export type TOcrHostRasterTarget =
    | {
          kind: 'render';
          pageNumber: number;
          hostPlan: IOcrPdfRasterHostPagePlan;
      }
    | {
          kind: 'probe';
          pageNumber: number;
          dpi: number;
          probeReason: TOcrPdfRasterProbeReason;
      };

export interface IOcrHostRasterPageFailure {
    pageNumber: number;
    code: TPdfRasterFailureCode | 'UNPROVABLE_GEOMETRY';
    message: string;
}

export interface IRenderOcrPagesWithPdfRasterHostInput {
    sourcePdfPath: string;
    derivedView?: IPdfDerivedView | null;
    expectedSourceWitness?: IFileIdentity | null;
    scratchRoot: string;
    targets: readonly TOcrHostRasterTarget[];
    brokerOwnerId: string;
    broker?: JobBroker;
    brokerRun?: IJobBrokerRunContext;
    maxScratchBytes?: number;
    /** Optional raster-host opener override for plain-Node unit harnesses. */
    openRasterJob?: typeof openPdfRasterJob;
    onUnprovenTermination: (error: unknown) => void;
    log: TWorkerLog;
    signal: AbortSignal;
}

export interface IOcrHostRasterRenderedPage {
    pageNumber: number;
    outputPath: string;
    bytes: number;
    width: number;
    height: number;
}

export interface IOcrHostRasterBatchResult {
    renderedPages: IOcrHostRasterRenderedPage[];
    failedPages: IOcrHostRasterPageFailure[];
    stagedDir?: string;
    cleanupStagedOutputs?: () => Promise<void>;
}

let pdfRasterHostQueue: Promise<void> = Promise.resolve();

/**
 * Serializes `pdfRasterHost` renderer lifecycles so parallel OCR recognition
 * lanes never spawn overlapping hidden `BrowserWindow` instances (which
 * Chromium could coalesce onto one shared renderer PID, violating K1
 * exclusivity). Aborting while queued rejects immediately without opening a
 * renderer.
 */
async function withSerializedPdfRasterHost<T>(signal: AbortSignal, fn: () => Promise<T>): Promise<T> {
    signal.throwIfAborted();
    let releaseTurn!: () => void;
    const myTurn = new Promise<void>((resolve) => {
        releaseTurn = resolve;
    });
    const previous = pdfRasterHostQueue;
    pdfRasterHostQueue = previous.then(() => myTurn);

    let onAbort: (() => void) | undefined;
    try {
        await Promise.race([
            previous,
            new Promise<never>((_resolve, reject) => {
                if (signal.aborted) {
                    reject(abortErrorFromSignal(signal));
                    return;
                }
                onAbort = () => reject(abortErrorFromSignal(signal));
                signal.addEventListener('abort', onAbort, {once: true});
            }),
        ]);
    } catch (waitError) {
        void previous.finally(() => releaseTurn());
        throw waitError;
    } finally {
        if (onAbort !== undefined) {
            signal.removeEventListener('abort', onAbort);
        }
    }

    try {
        signal.throwIfAborted();
        return await fn();
    } finally {
        releaseTurn();
    }
}

/**
 * Renders one or more OCR pages through the isolated hidden-renderer PDF.js
 * raster host (`intent: 'display'`, `annotations: 'enable'`, `channels: 3`)
 * under D26: uses a job-scoped D20 `remove-crop` derived view for off-crop
 * MediaBox pages, runs bounded `probePage` for missing/unprovable geometry,
 * records per-page diagnostics for bounded refusals, and proves K1 OS renderer
 * exit before returning staged PPM paths.
 */
export async function renderOcrPagesWithPdfRasterHost(input: IRenderOcrPagesWithPdfRasterHostInput): Promise<IOcrHostRasterBatchResult> {
    if (input.targets.length === 0) {
        return {
            renderedPages: [],
            failedPages: [],
        };
    }
    return withSerializedPdfRasterHost(input.signal, async () => {
        const renderedPages: IOcrHostRasterRenderedPage[] = [];
        const failedPages: IOcrHostRasterPageFailure[] = [];
        let hostJob: IPdfRasterJob | null = null;
        const openJob = input.openRasterJob ?? openPdfRasterJob;
        const usesDerivedView =
            input.derivedView != null && input.targets.some((target) => target.kind === 'render' && target.hostPlan.requiresRemoveCrop);

        try {
            hostJob = await openJob({
                sourcePath: usesDerivedView ? input.derivedView!.path : input.sourcePdfPath,
                ...(usesDerivedView
                    ? {derivedView: input.derivedView!}
                    : input.expectedSourceWitness
                      ? {expectedSourceWitness: input.expectedSourceWitness}
                      : {}),
                limitPreset: 'ocr',
                scratchRoot: input.scratchRoot,
                ownerId: input.brokerOwnerId,
                priority: 'user',
                ...(input.broker === undefined ? {} : {broker: input.broker}),
                ...(input.brokerRun === undefined ? {} : {brokerRun: input.brokerRun}),
                ...(input.maxScratchBytes === undefined ? {} : {maxScratchBytes: input.maxScratchBytes}),
                signal: input.signal,
            });
            let retainedCallerPagesBytes = 0;
            for (let index = 0; index < input.targets.length; index += 1) {
                const target = input.targets[index]!;
                try {
                    let targetBox: IPdfRasterBox;
                    let targetRotation: TPdfRasterQuarterRotation;
                    let targetUserUnit: number;
                    let targetDpi: number;

                    if (target.kind === 'probe') {
                        if (typeof hostJob.probePage !== 'function') {
                            failedPages.push({
                                pageNumber: target.pageNumber,
                                code: 'UNPROVABLE_GEOMETRY',
                                message: `Cannot probe page ${target.pageNumber} geometry (${target.probeReason})`,
                            });
                            continue;
                        }
                        const probed = await hostJob.probePage({
                            page: target.pageNumber,
                            timeoutMs: OCR_RASTER_PAGE_TIMEOUT_MS,
                            signal: input.signal,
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
                            failedPages.push({
                                pageNumber: target.pageNumber,
                                code: 'UNPROVABLE_GEOMETRY',
                                message: `Page ${target.pageNumber} geometry remains unprovable after probe (${target.probeReason})`,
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
                            target.dpi,
                        );
                        if (!isWithinOcrRasterLimits(probedDims.widthPx, probedDims.heightPx)) {
                            failedPages.push({
                                pageNumber: target.pageNumber,
                                code: 'RASTER_TOO_LARGE',
                                message: formatOcrRasterTooLargeMessage(probedDims.widthPx, probedDims.heightPx),
                            });
                            continue;
                        }
                        targetBox = {xPoints, yPoints, widthPoints, heightPoints};
                        targetRotation = probed.rotate;
                        targetUserUnit = probed.userUnit;
                        targetDpi = target.dpi;
                    } else {
                        targetBox = target.hostPlan.box;
                        targetRotation = target.hostPlan.rotation;
                        targetUserUnit = target.hostPlan.userUnit;
                        targetDpi = target.hostPlan.dpi;
                    }

                    const rendered = await hostJob.renderPage({
                        page: target.pageNumber,
                        box: targetBox,
                        rotation: targetRotation,
                        userUnit: targetUserUnit,
                        dpi: targetDpi,
                        intent: OCR_RASTER_PAINT_OPTIONS.intent,
                        annotations: OCR_RASTER_PAINT_OPTIONS.annotations,
                        channels: OCR_RASTER_PAINT_OPTIONS.channels,
                        timeoutMs: OCR_RASTER_PAGE_TIMEOUT_MS,
                        retainedCallerPagesBytes,
                        signal: input.signal,
                    });
                    retainedCallerPagesBytes += rendered.bytes;
                    renderedPages.push({
                        pageNumber: target.pageNumber,
                        outputPath: rendered.outputPath,
                        bytes: rendered.bytes,
                        width: rendered.width,
                        height: rendered.height,
                    });
                } catch (pageError) {
                    if (!isOcrPageFailureHostError(pageError, input.signal)) {
                        throw pageError;
                    }
                    input.log('warn', 'OCR page failed on PDF raster host', {
                        pageNumber: target.pageNumber,
                        code: pageError.code,
                        stage: pageError.stage,
                        reason: pageError.message,
                    });
                    failedPages.push({
                        pageNumber: target.pageNumber,
                        code: pageError.code,
                        message: pageError.message,
                    });
                    if (DOCUMENT_LEVEL_FAILURE_CODES.has(pageError.code)) {
                        for (let rest = index + 1; rest < input.targets.length; rest += 1) {
                            failedPages.push({
                                pageNumber: input.targets[rest]!.pageNumber,
                                code: pageError.code,
                                message: pageError.message,
                            });
                        }
                        break;
                    }
                }
            }
            const keepStagedOutputs = renderedPages.length > 0;
            const activeJob = hostJob;
            hostJob = null;
            // Prove K1 renderer exit and release the raster broker lease BEFORE
            // feeding staged PPMs to preprocessing/Tesseract.
            await activeJob.close({
                keepStagedOutputs,
                reason: keepStagedOutputs ? 'OCR raster batch rendered' : 'OCR raster batch failed on all pages',
            });
            return {
                renderedPages,
                failedPages,
                ...(keepStagedOutputs ? {stagedDir: activeJob.stagedDir, cleanupStagedOutputs: activeJob.cleanupStagedOutputs} : {}),
            };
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
            const terminationFailure = closeError ?? hostError;
            if (getUnprovenNativeTerminationDetail(terminationFailure) !== undefined) {
                // Abort the job's queued runs before this window releases its FIFO turn.
                input.onUnprovenTermination(terminationFailure);
                throw terminationFailure;
            }
            if (closeError !== undefined) {
                throw closeError;
            }
            if (isOcrPageFailureHostError(hostError, input.signal)) {
                input.log('warn', 'OCR raster batch failed on PDF raster host', {
                    firstPage: input.targets[0]!.pageNumber,
                    lastPage: input.targets.at(-1)!.pageNumber,
                    code: hostError.code,
                    stage: hostError.stage,
                    reason: hostError.message,
                });
                return {
                    renderedPages: [],
                    failedPages: input.targets.map((target) => ({
                        pageNumber: target.pageNumber,
                        code: hostError.code,
                        message: hostError.message,
                    })),
                };
            }
            throw hostError;
        }
    });
}

/** The bytes of a page's RGB PPM, for scratch and memory admission. */
export function estimateOcrRasterBytes(limits: Pick<IScanCleanupRasterRenderLimits, 'expectedWidthPx' | 'expectedHeightPx'>) {
    return limits.expectedWidthPx * limits.expectedHeightPx * PPM_RGB_CHANNELS + 64;
}

/**
 * The scratch a page of unknown size may take: the renderer refuses any
 * raster past `OCR_MAX_RASTER_PIXELS`, so no page's PPM is larger.
 */
export const OCR_UNMEASURED_RASTER_BYTES = estimateOcrRasterBytes({expectedWidthPx: OCR_MAX_RASTER_PIXELS, expectedHeightPx: 1});
