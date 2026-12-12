import { randomUUID } from 'node:crypto';
import { rm } from 'node:fs/promises';
import { join } from 'node:path';
import { assertNever } from '@contracts/assertNever';
import { getUnprovenNativeTerminationDetail } from '@contracts/nativeErrors';
import {
    SCAN_CLEANUP_HOST_RASTER_SENTINEL,
    scaleScanCleanupDpiForPoppler,
    type IPdfPageSize,
    type IScanCleanupRasterRenderLimits,
    type IScanCleanupRasterRenderResult,
    type IScanCleanupSourceWitness,
    type TScanCleanupLog,
    type TScanCleanupProbePageGeometry,
    type TScanCleanupRasterBackend,
    type TScanCleanupRasterLimitPreset,
    type TScanCleanupRenderPage,
    type TScanCleanupRenderPageStructured,
    type TScanCleanupRunQpdf,
} from '@evb/scan-cleanup/core/types';
import type { IQpdfRotation } from '@contracts/qpdfCommand';
import { readPngDimensions, readPpmDimensions } from '@evb/scan-cleanup/core/rasterLayerDimensions';
import type { IPdfPageSizeStore } from '@evb/scan-cleanup/core/pdfPageSizes';
import type { TScanCleanupPageScope } from '@evb/scan-cleanup/core/pageScope';
import {
    composeScanCleanupHostRasterRoi,
    resolveScanCleanupHostPageGeometry,
    resolveScanCleanupPhysicalPageSize,
    SCAN_CLEANUP_RASTER_MAX_PIXELS,
    type IScanCleanupHostPageGeometryPlan,
} from '@evb/scan-cleanup/core/policy/scanCleanupRasterPolicy';
import { SCAN_CLEANUP_MAX_DIMENSION_PX } from '@contracts/scan-cleanup/inputLimits';

export { composeScanCleanupHostRasterRoi, resolveScanCleanupHostPageGeometry, type IScanCleanupHostPageGeometryPlan };

const BOX_EQUALITY_EPSILON = 1e-4;
const INTEGER_PIXEL_OFFSET_EPSILON = 1e-3;
const QPDF_OUTPUT_SUCCESS_EXIT_CODES = [0, 3] as const;

type TQuarterRotation = 0 | 90 | 180 | 270;

function normalizeQuarterRotation(rotation: number): TQuarterRotation {
    return ((((Math.round(rotation / 90) % 4) + 4) % 4) * 90) as TQuarterRotation;
}

function normalizePopplerRotation(rotation: number): TQuarterRotation {
    if (!Number.isFinite(rotation)) {
        return 0;
    }
    const mod = ((Math.trunc(rotation) % 360) + 360) % 360;
    return mod === 90 || mod === 180 || mod === 270 ? mod : 0;
}

function formatPageRanges(pageNumbers: readonly number[]): string {
    const sorted = [...new Set(pageNumbers)].sort((left, right) => left - right);
    const ranges: string[] = [];
    let start = sorted[0];
    let end = start;
    for (let index = 1; index < sorted.length; index += 1) {
        const pageNumber = sorted[index]!;
        if (end !== undefined && pageNumber === end + 1) {
            end = pageNumber;
        } else {
            if (start !== undefined && end !== undefined) {
                ranges.push(start === end ? String(start) : `${start}-${end}`);
            }
            start = pageNumber;
            end = pageNumber;
        }
    }
    if (start !== undefined && end !== undefined) {
        ranges.push(start === end ? String(start) : `${start}-${end}`);
    }
    return ranges.join(',');
}

function buildCanonicalRotationsFromGeometry(
    pages: ReadonlyArray<{ pageNumber: number; rotation: number; popplerRotation?: number | null | undefined }>,
): IQpdfRotation[] {
    const pagesByRotation = new Map<TQuarterRotation, number[]>();
    for (const page of pages) {
        if (page.popplerRotation === undefined) {
            continue;
        }
        const expected = normalizeQuarterRotation(page.rotation);
        const matchesPoppler = page.popplerRotation !== null && normalizePopplerRotation(page.popplerRotation) === expected;
        if (matchesPoppler) {
            continue;
        }
        const existing = pagesByRotation.get(expected);
        if (existing !== undefined) {
            existing.push(page.pageNumber);
        } else {
            pagesByRotation.set(expected, [page.pageNumber]);
        }
    }
    const rotations: IQpdfRotation[] = [];
    for (const degrees of [0, 90, 180, 270] as const) {
        const mismatched = pagesByRotation.get(degrees);
        if (mismatched !== undefined && mismatched.length > 0) {
            rotations.push({ degrees, range: formatPageRanges(mismatched) });
        }
    }
    return rotations;
}

export interface IScanCleanupPopplerPixelSlice {
    x: number;
    y: number;
    width: number;
    height: number;
}

export interface IScanCleanupPopplerPageRender {
    popplerDpi: number;
    renderBox: 'cropbox' | 'mediabox';
    crop?: IScanCleanupPopplerPixelSlice | undefined;
}

function hasMediaBox(page: IPdfPageSize): page is IPdfPageSize & {
    mediaXPoints: number;
    mediaYPoints: number;
    mediaWidthPoints: number;
    mediaHeightPoints: number;
} {
    return (
        typeof page.mediaXPoints === 'number' &&
        typeof page.mediaYPoints === 'number' &&
        typeof page.mediaWidthPoints === 'number' &&
        typeof page.mediaHeightPoints === 'number' &&
        Number.isFinite(page.mediaXPoints) &&
        Number.isFinite(page.mediaYPoints) &&
        Number.isFinite(page.mediaWidthPoints) &&
        Number.isFinite(page.mediaHeightPoints) &&
        page.mediaWidthPoints > 0 &&
        page.mediaHeightPoints > 0
    );
}

function boxesEqual(ax0: number, ay0: number, ax1: number, ay1: number, bx0: number, by0: number, bx1: number, by1: number): boolean {
    return (
        Math.abs(ax0 - bx0) <= BOX_EQUALITY_EPSILON &&
        Math.abs(ay0 - by0) <= BOX_EQUALITY_EPSILON &&
        Math.abs(ax1 - bx1) <= BOX_EQUALITY_EPSILON &&
        Math.abs(ay1 - by1) <= BOX_EQUALITY_EPSILON
    );
}

/**
 * Stages a `qpdf --rotate` copy only when `evb-pdf-page-ops` geometry reports
 * that Poppler 26.02.0's effective integer `/Rotate` disagrees with canonical
 * rotation or is statically unknown (`null`) — such as Real `/Rotate 90.0` or
 * Real `/Rotate 0.0` overriding an inherited `/Rotate 90`.
 */
export async function prepareScanCleanupPopplerRotationPdf(input: {
    sourcePdfPath: string;
    scratchDir: string;
    pages: ReadonlyArray<{ pageNumber: number; rotation: number; popplerRotation?: number | null | undefined }>;
    pdftoppmBinary?: string | undefined;
    qpdfBinary: string;
    runQpdf: TScanCleanupRunQpdf;
    signal: AbortSignal;
    log: TScanCleanupLog;
}): Promise<string> {
    if (input.pages.length === 0) {
        return input.sourcePdfPath;
    }
    const rotations = buildCanonicalRotationsFromGeometry(input.pages);
    if (rotations.length === 0) {
        return input.sourcePdfPath;
    }
    const stagedPdfPath = join(input.scratchDir, `canonical-rotation-${randomUUID()}.pdf`);
    try {
        await input.runQpdf(
            input.qpdfBinary,
            { command: 'rotate', inputPath: input.sourcePdfPath, outputPath: stagedPdfPath, rotations },
            {
                signal: input.signal,
                allowedExitCodes: [...QPDF_OUTPUT_SUCCESS_EXIT_CODES],
                commandLabel: 'qpdf(scan-cleanup-canonical-rotation)',
            },
        );
        return stagedPdfPath;
    } catch (error) {
        if (getUnprovenNativeTerminationDetail(error) === undefined) {
            await rm(stagedPdfPath, { force: true }).catch(() => undefined);
        }
        throw error;
    }
}

export async function prepareScanCleanupBatchPopplerPdf(input: {
    sourcePdfPath: string;
    scratchDir: string;
    pageNumbers: TScanCleanupPageScope;
    pageSizeStore: IPdfPageSizeStore;
    pdftoppmBinary?: string | undefined;
    skipPopplerRotationCorrection?: boolean | undefined;
    qpdfBinary: string;
    runQpdf: TScanCleanupRunQpdf;
    signal: AbortSignal;
    log: TScanCleanupLog;
}): Promise<string> {
    if (input.skipPopplerRotationCorrection === true || input.pdftoppmBinary === SCAN_CLEANUP_HOST_RASTER_SENTINEL) {
        return input.sourcePdfPath;
    }
    const pages: Array<{ pageNumber: number; rotation: number; popplerRotation?: number | null | undefined }> = [];
    for (const pageNumber of input.pageNumbers) {
        input.signal.throwIfAborted();
        const page = await input.pageSizeStore.getPage(pageNumber);
        pages.push({ pageNumber: page.pageNumber, rotation: page.rotation, popplerRotation: page.popplerRotation });
    }
    return prepareScanCleanupPopplerRotationPdf({
        sourcePdfPath: input.sourcePdfPath,
        scratchDir: input.scratchDir,
        pages,
        qpdfBinary: input.qpdfBinary,
        runQpdf: input.runQpdf,
        signal: input.signal,
        log: input.log,
    });
}

/**
 * Resolves Poppler render switches for a Scan Cleanup page from its canonical
 * `CropBox ∩ MediaBox` geometry, mirroring `resolvePopplerPageRenderPlan`.
 * Never combines `-cropbox` with `-x -y -W -H`.
 */
export function resolveScanCleanupPopplerPageRender(page: IPdfPageSize | undefined, physicalDpi: number): IScanCleanupPopplerPageRender {
    if (page === undefined) {
        return {
            popplerDpi: physicalDpi,
            renderBox: 'cropbox',
        };
    }

    const physical = resolveScanCleanupPhysicalPageSize(page);
    const popplerDpi = scaleScanCleanupDpiForPoppler(physicalDpi, physical.userUnit);
    if (page.renderBox === 'mediabox') {
        return {
            popplerDpi,
            renderBox: 'mediabox',
        };
    }
    if (!hasMediaBox(page)) {
        return {
            popplerDpi,
            renderBox: 'cropbox',
        };
    }

    const mx0 = page.mediaXPoints;
    const my0 = page.mediaYPoints;
    const mx1 = mx0 + page.mediaWidthPoints;
    const my1 = my0 + page.mediaHeightPoints;
    const rawCx0 = page.xPoints;
    const rawCy0 = page.yPoints;
    const rawCx1 = rawCx0 + page.widthPoints;
    const rawCy1 = rawCy0 + page.heightPoints;
    const cx0 = Math.max(mx0, rawCx0);
    const cy0 = Math.max(my0, rawCy0);
    const cx1 = Math.min(mx1, rawCx1);
    const cy1 = Math.min(my1, rawCy1);

    if (cx1 <= cx0 + BOX_EQUALITY_EPSILON || cy1 <= cy0 + BOX_EQUALITY_EPSILON || boxesEqual(cx0, cy0, cx1, cy1, mx0, my0, mx1, my1)) {
        return {
            popplerDpi,
            renderBox: 'mediabox',
        };
    }

    const rotation = normalizeQuarterRotation(page.rotation);
    let offsetXRaw: number;
    let offsetYRaw: number;
    switch (rotation) {
        case 0:
            offsetXRaw = cx0 - mx0;
            offsetYRaw = my1 - cy1;
            break;
        case 90:
            offsetXRaw = cy0 - my0;
            offsetYRaw = cx0 - mx0;
            break;
        case 180:
            offsetXRaw = mx1 - cx1;
            offsetYRaw = cy0 - my0;
            break;
        case 270:
            offsetXRaw = my1 - cy1;
            offsetYRaw = mx1 - cx1;
            break;
        default:
            return assertNever(rotation);
    }

    const effectivePhysical = resolveScanCleanupPhysicalPageSize({
        widthPoints: cx1 - cx0,
        heightPoints: cy1 - cy0,
        rotation,
        userUnit: physical.userUnit,
    });
    const effectiveWidthPx = Math.max(1, Math.ceil((effectivePhysical.widthPoints * physicalDpi) / 72));
    const effectiveHeightPx = Math.max(1, Math.ceil((effectivePhysical.heightPoints * physicalDpi) / 72));
    const mediaWidthPx = Math.max(1, Math.ceil(((physical.swapsAxes ? page.mediaHeightPoints : page.mediaWidthPoints) * popplerDpi) / 72));
    const mediaHeightPx = Math.max(1, Math.ceil(((physical.swapsAxes ? page.mediaWidthPoints : page.mediaHeightPoints) * popplerDpi) / 72));
    const effectiveRawWidth = physical.swapsAxes ? cy1 - cy0 : cx1 - cx0;
    const effectiveRawHeight = physical.swapsAxes ? cx1 - cx0 : cy1 - cy0;

    const scale = popplerDpi / 72;
    const exactX = offsetXRaw * scale;
    const exactY = offsetYRaw * scale;
    const exactEndX = (offsetXRaw + effectiveRawWidth) * scale;
    const exactEndY = (offsetYRaw + effectiveRawHeight) * scale;
    const roundedX = Math.max(0, Math.round(exactX));
    const roundedY = Math.max(0, Math.round(exactY));
    const roundedEndX = Math.max(0, Math.round(exactEndX));
    const roundedEndY = Math.max(0, Math.round(exactEndY));
    const isIntegerX = Math.abs(exactX - roundedX) <= INTEGER_PIXEL_OFFSET_EPSILON;
    const isIntegerY = Math.abs(exactY - roundedY) <= INTEGER_PIXEL_OFFSET_EPSILON;
    const isIntegerEndX = Math.abs(exactEndX - roundedEndX) <= INTEGER_PIXEL_OFFSET_EPSILON;
    const isIntegerEndY = Math.abs(exactEndY - roundedEndY) <= INTEGER_PIXEL_OFFSET_EPSILON;
    const isExactIntegerSlice = isIntegerX && isIntegerY && isIntegerEndX && isIntegerEndY;
    const strictlyInsideMediaBox =
        cx0 > mx0 + BOX_EQUALITY_EPSILON &&
        cy0 > my0 + BOX_EQUALITY_EPSILON &&
        cx1 < mx1 - BOX_EQUALITY_EPSILON &&
        cy1 < my1 - BOX_EQUALITY_EPSILON;

    // When a fractional CropBox is strictly inside MediaBox on all sides, raw
    // CropBox cannot have extended outside MediaBox, so Poppler's native
    // `-cropbox` clips fractional boundaries cleanly without leaking border pixels.
    if (!isExactIntegerSlice && strictlyInsideMediaBox) {
        return {
            popplerDpi,
            renderBox: 'cropbox',
        };
    }

    // For integer slices (including pre-clamped CropBox ∩ MediaBox like
    // rotated-intersection.pdf) or fractional slices where an edge touches or
    // extends outside MediaBox, slice MediaBox strictly inward so pixels outside
    // canonical CropBox ∩ MediaBox are never included.
    const x = Math.min(
        Math.max(0, mediaWidthPx - 1),
        isIntegerX ? roundedX : Math.max(0, Math.ceil(exactX - INTEGER_PIXEL_OFFSET_EPSILON)),
    );
    const y = Math.min(
        Math.max(0, mediaHeightPx - 1),
        isIntegerY ? roundedY : Math.max(0, Math.ceil(exactY - INTEGER_PIXEL_OFFSET_EPSILON)),
    );
    const endX = Math.min(mediaWidthPx, isIntegerEndX ? roundedEndX : Math.floor(exactEndX + INTEGER_PIXEL_OFFSET_EPSILON));
    const endY = Math.min(mediaHeightPx, isIntegerEndY ? roundedEndY : Math.floor(exactEndY + INTEGER_PIXEL_OFFSET_EPSILON));

    return {
        popplerDpi,
        renderBox: 'mediabox',
        crop: {
            x,
            y,
            width: Math.max(1, Math.min(effectiveWidthPx, endX - x, mediaWidthPx - x)),
            height: Math.max(1, Math.min(effectiveHeightPx, endY - y, mediaHeightPx - y)),
        },
    };
}

export function formatScanCleanupPopplerBatchRunKey(render: IScanCleanupPopplerPageRender, scaleToFitPx: number | undefined): string {
    const cropKey = render.crop === undefined ? '' : `${render.crop.x},${render.crop.y},${render.crop.width},${render.crop.height}`;
    return `${String(render.popplerDpi)}:${render.renderBox}:${cropKey}:${String(scaleToFitPx ?? '')}`;
}

export function resolveScanCleanupStreamingRenderLimits(
    guardrail: { dpi: number; width: number; height: number },
    planDpi: number,
    analysisDpi: number,
    pipelineMaxPixels: number,
): {
    limits: IScanCleanupRasterRenderLimits;
    analysisLimits: IScanCleanupRasterRenderLimits;
} {
    return {
        limits: {
            expectedWidthPx: Math.max(1, Math.ceil((guardrail.width * planDpi) / guardrail.dpi)),
            expectedHeightPx: Math.max(1, Math.ceil((guardrail.height * planDpi) / guardrail.dpi)),
            maxPixels: pipelineMaxPixels,
            maxDimensionPx: SCAN_CLEANUP_MAX_DIMENSION_PX,
        },
        analysisLimits: {
            expectedWidthPx: Math.max(1, Math.ceil((guardrail.width * analysisDpi) / guardrail.dpi)),
            expectedHeightPx: Math.max(1, Math.ceil((guardrail.height * analysisDpi) / guardrail.dpi)),
            maxPixels: Math.min(pipelineMaxPixels, SCAN_CLEANUP_RASTER_MAX_PIXELS),
            maxDimensionPx: SCAN_CLEANUP_MAX_DIMENSION_PX,
        },
    };
}

export async function renderScanCleanupPageWithPoppler(
    renderer: TScanCleanupRenderPage,
    input: {
        paths: Parameters<TScanCleanupRenderPage>[0];
        log: TScanCleanupLog;
        pageNumber: number;
        sourcePdfPath: string;
        sourceRevision?: string | undefined;
        sourceWitness?: IScanCleanupSourceWitness | undefined;
        outputPath: string;
        format?: 'ppm' | 'png' | undefined;
        physicalDpi: number;
        pageGeometry: IPdfPageSize | undefined;
        signal: AbortSignal;
        limits?: IScanCleanupRasterRenderLimits | undefined;
        limitPreset?: TScanCleanupRasterLimitPreset | undefined;
        renderScanPage?: TScanCleanupRenderPageStructured | undefined;
        onRecoveryPending?: Parameters<TScanCleanupRenderPage>[12];
    },
): Promise<IScanCleanupRasterRenderResult | undefined> {
    const structuredRenderer = input.renderScanPage;
    if (structuredRenderer !== undefined) {
        const format = input.format ?? (input.outputPath.toLowerCase().endsWith('.ppm') ? 'ppm' : 'png');
        const renderBox = input.pageGeometry?.renderBox === 'mediabox' ? ('mediabox' as const) : ('cropbox' as const);
        return structuredRenderer({
            sourcePdfPath: input.sourcePdfPath,
            ...(input.sourceRevision === undefined ? {} : { sourceRevision: input.sourceRevision }),
            ...(input.sourceWitness === undefined ? {} : { sourceWitness: input.sourceWitness }),
            pageNumber: input.pageNumber,
            outputPath: input.outputPath,
            format,
            physicalDpi: input.physicalDpi,
            renderBox,
            ...(input.pageGeometry === undefined ? {} : { pageGeometry: input.pageGeometry }),
            ...(input.limits === undefined ? {} : { limits: input.limits }),
            ...(input.limitPreset === undefined ? {} : { limitPreset: input.limitPreset }),
            whiteRgb: [255, 255, 255],
            annotations: 'exclude',
            signal: input.signal,
            log: input.log,
            ...(input.onRecoveryPending === undefined ? {} : { onTerminationProof: input.onRecoveryPending }),
        });
    }
    const render = resolveScanCleanupPopplerPageRender(input.pageGeometry, input.physicalDpi);
    await renderer(
        input.paths,
        input.log,
        input.pageNumber,
        input.sourcePdfPath,
        input.outputPath,
        render.popplerDpi,
        undefined,
        input.signal,
        render.crop,
        input.limits,
        render.renderBox,
        'exclude',
        input.onRecoveryPending,
    );
    return undefined;
}

export async function probeScanCleanupPopplerPageGuardrail(
    renderer: TScanCleanupRenderPage,
    input: {
        paths: Parameters<TScanCleanupRenderPage>[0];
        log: TScanCleanupLog;
        pageNumber: number;
        sourcePdfPath: string;
        sourceRevision?: string | undefined;
        sourceWitness?: IScanCleanupSourceWitness | undefined;
        scratchDir: string;
        probeDpi: number;
        pageGeometry: IPdfPageSize | undefined;
        signal: AbortSignal;
        renderScanPage?: TScanCleanupRenderPageStructured | undefined;
        probeScanPageGeometry?: TScanCleanupProbePageGeometry | undefined;
        onRecoveryPending?: Parameters<TScanCleanupRenderPage>[12];
    },
) {
    const structuredRenderer = input.renderScanPage;
    const probeGeometry = input.probeScanPageGeometry;
    if (structuredRenderer !== undefined) {
        if (input.pageGeometry !== undefined) {
            const plan = resolveScanCleanupHostPageGeometry(input.pageGeometry, input.probeDpi);
            return {
                dpi: input.probeDpi,
                width: plan.expectedWidthPx,
                height: plan.expectedHeightPx,
            };
        }
        if (probeGeometry !== undefined) {
            const probed = await probeGeometry({
                sourcePdfPath: input.sourcePdfPath,
                ...(input.sourceRevision === undefined ? {} : { sourceRevision: input.sourceRevision }),
                ...(input.sourceWitness === undefined ? {} : { sourceWitness: input.sourceWitness }),
                pageNumber: input.pageNumber,
                signal: input.signal,
                log: input.log,
            });
            const physical = resolveScanCleanupPhysicalPageSize({
                widthPoints: probed.box.widthPoints,
                heightPoints: probed.box.heightPoints,
                rotation: probed.rotation,
                userUnit: probed.userUnit,
            });
            return {
                dpi: input.probeDpi,
                width: Math.max(1, Math.ceil((physical.widthPoints * input.probeDpi) / 72)),
                height: Math.max(1, Math.ceil((physical.heightPoints * input.probeDpi) / 72)),
            };
        }
    }
    const probePath = join(input.scratchDir, `size-probe-${input.pageNumber}.png`);
    const rendered = await renderScanCleanupPageWithPoppler(renderer, {
        paths: input.paths,
        log: input.log,
        pageNumber: input.pageNumber,
        sourcePdfPath: input.sourcePdfPath,
        ...(input.sourceRevision === undefined ? {} : { sourceRevision: input.sourceRevision }),
        ...(input.sourceWitness === undefined ? {} : { sourceWitness: input.sourceWitness }),
        outputPath: probePath,
        format: 'png',
        physicalDpi: input.probeDpi,
        pageGeometry: input.pageGeometry,
        signal: input.signal,
        ...(input.renderScanPage === undefined ? {} : { renderScanPage: input.renderScanPage }),
        onRecoveryPending: input.onRecoveryPending,
    });
    const guardrail =
        rendered !== undefined
            ? { dpi: input.probeDpi, width: rendered.width, height: rendered.height }
            : { dpi: input.probeDpi, ...(await readPngDimensions(probePath)) };
    await rm(probePath, { force: true }).catch(() => undefined);
    return guardrail;
}

export interface IScanCleanupClaimRetainedAnalysisRasterInput {
    sourcePdfPath: string;
    sourceRevision?: string | undefined;
    sourceWitness?: IScanCleanupSourceWitness | undefined;
    rasterRecipeDigest?: string | undefined;
    pageNumber: number;
    physicalDpi: number;
    pageGeometry: IPdfPageSize | undefined;
    limits: IScanCleanupRasterRenderLimits;
    format: 'ppm' | 'png';
    annotations?: 'exclude' | 'include' | undefined;
    targetPath: string;
    signal: AbortSignal;
    resolveExpectedBackend?: (() => Promise<TScanCleanupRasterBackend | null> | TScanCleanupRasterBackend | null) | undefined;
}

export interface IScanCleanupClaimedRetainedAnalysisRaster {
    readonly result: IScanCleanupRasterRenderResult;
    /** Idempotent release of the retained raster claim (never deletes the retained original or scratch alias). */
    readonly release: () => Promise<void>;
}

export type TScanCleanupClaimRetainedAnalysisRaster = (
    input: IScanCleanupClaimRetainedAnalysisRasterInput,
) => Promise<IScanCleanupClaimedRetainedAnalysisRaster | null>;

export async function renderScanCleanupConversionPageRasters(
    renderer: TScanCleanupRenderPage,
    input: {
        paths: Parameters<TScanCleanupRenderPage>[0];
        log: TScanCleanupLog;
        pageNumber: number;
        sourcePdfPath: string;
        sourceRevision?: string | undefined;
        sourceWitness?: IScanCleanupSourceWitness | undefined;
        pageGeometry: IPdfPageSize | undefined;
        signal: AbortSignal;
        onRecoveryPending?: Parameters<TScanCleanupRenderPage>[12];
        renderScanPage?: TScanCleanupRenderPageStructured | undefined;
        claimRetainedAnalysisRaster?: TScanCleanupClaimRetainedAnalysisRaster | undefined;
        limitPreset?: TScanCleanupRasterLimitPreset | undefined;
        inputPath: string;
        analysisInputPath: string;
        planDpi: number;
        analysisDpi: number;
        limits: IScanCleanupRasterRenderLimits;
        analysisLimits: IScanCleanupRasterRenderLimits;
        format: 'ppm' | 'png';
    },
): Promise<{
    primaryResult?: IScanCleanupRasterRenderResult | undefined;
    analysisResult?: IScanCleanupRasterRenderResult | undefined;
    analysisRenderedSeparately: boolean;
    analysisInputPath: string;
    releaseAnalysisClaim?: (() => Promise<void>) | undefined;
}> {
    const renderInput = {
        paths: input.paths,
        log: input.log,
        pageNumber: input.pageNumber,
        sourcePdfPath: input.sourcePdfPath,
        ...(input.sourceRevision === undefined ? {} : { sourceRevision: input.sourceRevision }),
        ...(input.sourceWitness === undefined ? {} : { sourceWitness: input.sourceWitness }),
        pageGeometry: input.pageGeometry,
        signal: input.signal,
        onRecoveryPending: input.onRecoveryPending,
        ...(input.renderScanPage === undefined ? {} : { renderScanPage: input.renderScanPage }),
    };
    const primaryResult = await renderScanCleanupPageWithPoppler(renderer, {
        ...renderInput,
        outputPath: input.inputPath,
        format: input.format,
        physicalDpi: input.planDpi,
        limits: input.limits,
        ...(input.limitPreset === undefined ? {} : { limitPreset: input.limitPreset }),
    });
    const dimensions = input.format === 'ppm' ? await readPpmDimensions(input.inputPath) : await readPngDimensions(input.inputPath);
    if (
        dimensions.width > input.limits.maxDimensionPx ||
        dimensions.height > input.limits.maxDimensionPx ||
        dimensions.width * dimensions.height > input.limits.maxPixels
    ) {
        throw new Error(
            `Scan cleanup page ${String(input.pageNumber)} raster dimensions ${String(dimensions.width)}x${String(dimensions.height)} exceed limits`,
        );
    }
    let analysisResult: IScanCleanupRasterRenderResult | undefined;
    let analysisRenderedSeparately = false;
    let analysisInputPath = input.inputPath;
    let releaseAnalysisClaim: (() => Promise<void>) | undefined;
    if (
        input.analysisDpi === input.planDpi &&
        dimensions.width <= input.analysisLimits.maxDimensionPx &&
        dimensions.height <= input.analysisLimits.maxDimensionPx &&
        dimensions.width * dimensions.height <= input.analysisLimits.maxPixels
    ) {
        analysisResult = primaryResult;
    } else {
        analysisRenderedSeparately = true;
        analysisInputPath = input.analysisInputPath;
        const claimed =
            input.claimRetainedAnalysisRaster === undefined
                ? null
                : await input.claimRetainedAnalysisRaster({
                      sourcePdfPath: input.sourcePdfPath,
                      ...(input.sourceRevision === undefined ? {} : { sourceRevision: input.sourceRevision }),
                      ...(input.sourceWitness === undefined ? {} : { sourceWitness: input.sourceWitness }),
                      pageNumber: input.pageNumber,
                      physicalDpi: input.analysisDpi,
                      pageGeometry: input.pageGeometry,
                      limits: input.analysisLimits,
                      format: input.format,
                      annotations: 'exclude',
                      targetPath: input.analysisInputPath,
                      signal: input.signal,
                  });
        if (claimed !== null) {
            analysisResult = claimed.result;
            releaseAnalysisClaim = claimed.release;
        } else {
            analysisResult = await renderScanCleanupPageWithPoppler(renderer, {
                ...renderInput,
                outputPath: input.analysisInputPath,
                format: input.format,
                physicalDpi: input.analysisDpi,
                limits: input.analysisLimits,
            });
        }
    }
    return {
        primaryResult,
        analysisResult,
        analysisRenderedSeparately,
        analysisInputPath,
        ...(releaseAnalysisClaim === undefined ? {} : { releaseAnalysisClaim }),
    };
}
