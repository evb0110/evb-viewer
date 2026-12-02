import {
    scaleScanCleanupDpiForPoppler,
    type IPdfPageSize,
    type IScanCleanupRasterRenderLimits,
    type TScanCleanupLog,
    type TScanCleanupRenderPage,
} from '@evb/scan-cleanup/core/types';
import {resolveScanCleanupPhysicalPageSize, SCAN_CLEANUP_RASTER_MAX_PIXELS} from '@evb/scan-cleanup/core/policy/scanCleanupRasterPolicy';
import {SCAN_CLEANUP_MAX_DIMENSION_PX} from '@contracts/scan-cleanup/inputLimits';

const BOX_EQUALITY_EPSILON = 1e-4;
const INTEGER_PIXEL_OFFSET_EPSILON = 1e-3;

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
    const cx0 = Math.max(mx0, page.xPoints);
    const cy0 = Math.max(my0, page.yPoints);
    const cx1 = Math.min(mx1, page.xPoints + page.widthPoints);
    const cy1 = Math.min(my1, page.yPoints + page.heightPoints);

    if (cx1 <= cx0 + BOX_EQUALITY_EPSILON || cy1 <= cy0 + BOX_EQUALITY_EPSILON || boxesEqual(cx0, cy0, cx1, cy1, mx0, my0, mx1, my1)) {
        return {
            popplerDpi,
            renderBox: 'mediabox',
        };
    }

    const rotation = ((((Math.round(page.rotation / 90) % 4) + 4) % 4) * 90) as 0 | 90 | 180 | 270;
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

    const scale = popplerDpi / 72;
    const exactX = offsetXRaw * scale;
    const exactY = offsetYRaw * scale;
    const roundedX = Math.max(0, Math.round(exactX));
    const roundedY = Math.max(0, Math.round(exactY));
    const isIntegerOffset =
        Math.abs(exactX - roundedX) <= INTEGER_PIXEL_OFFSET_EPSILON && Math.abs(exactY - roundedY) <= INTEGER_PIXEL_OFFSET_EPSILON;
    const x = isIntegerOffset ? roundedX : Math.max(0, Math.floor(exactX));
    const y = isIntegerOffset ? roundedY : Math.max(0, Math.floor(exactY));

    return {
        popplerDpi,
        renderBox: 'mediabox',
        crop: {
            x,
            y,
            width: Math.min(effectiveWidthPx, Math.max(1, mediaWidthPx - x)),
            height: Math.min(effectiveHeightPx, Math.max(1, mediaHeightPx - y)),
        },
    };
}

export function formatScanCleanupPopplerBatchRunKey(render: IScanCleanupPopplerPageRender, scaleToFitPx: number | undefined): string {
    const cropKey = render.crop === undefined ? '' : `${render.crop.x},${render.crop.y},${render.crop.width},${render.crop.height}`;
    return `${String(render.popplerDpi)}:${render.renderBox}:${cropKey}:${String(scaleToFitPx ?? '')}`;
}

export function resolveScanCleanupStreamingRenderLimits(
    guardrail: {dpi: number; width: number; height: number},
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

export function renderScanCleanupPageWithPoppler(
    renderer: TScanCleanupRenderPage,
    input: {
        paths: Parameters<TScanCleanupRenderPage>[0];
        log: TScanCleanupLog;
        pageNumber: number;
        sourcePdfPath: string;
        outputPath: string;
        physicalDpi: number;
        pageGeometry: IPdfPageSize | undefined;
        signal: AbortSignal;
        limits?: IScanCleanupRasterRenderLimits | undefined;
        onRecoveryPending?: Parameters<TScanCleanupRenderPage>[12];
    },
) {
    const render = resolveScanCleanupPopplerPageRender(input.pageGeometry, input.physicalDpi);
    return renderer(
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
}
