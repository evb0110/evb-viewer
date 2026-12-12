import { assertNever } from '@contracts/assertNever';
import { PDF_POINTS_PER_INCH } from '@pdf-core/imageExportResolution';

const BOX_EQUALITY_EPSILON = 1e-4;
const INTEGER_PIXEL_OFFSET_EPSILON = 1e-3;
const DPI_INTEGER_SNAP_EPSILON = 1e-9;

export type TPdfPageQuarterRotation = 0 | 90 | 180 | 270;

export interface IPdfPageBoxGeometry {
    xPoints: number;
    yPoints: number;
    widthPoints: number;
    heightPoints: number;
    rotation?: number | undefined;
    popplerRotation?: number | null | undefined;
    userUnit?: number | undefined;
    mediaXPoints?: number | undefined;
    mediaYPoints?: number | undefined;
    mediaWidthPoints?: number | undefined;
    mediaHeightPoints?: number | undefined;
    cropXPoints?: number | undefined;
    cropYPoints?: number | undefined;
    cropWidthPoints?: number | undefined;
    cropHeightPoints?: number | undefined;
    renderBox?: 'cropbox' | 'mediabox' | undefined;
}

export interface IPdfPhysicalPageSize {
    widthPts: number;
    heightPts: number;
    widthInches: number;
    heightInches: number;
    rotation: TPdfPageQuarterRotation;
    userUnit: number;
    swapsAxes: boolean;
}

export interface IPdfRasterDimensions {
    widthPx: number;
    heightPx: number;
    widthPts: number;
    heightPts: number;
    popplerDpi: number;
    userUnit: number;
    rotation: TPdfPageQuarterRotation;
}

export interface IPopplerPixelSlice {
    x: number;
    y: number;
    width: number;
    height: number;
}

export interface IPdfRawCropMargins {
    top: number;
    bottom: number;
    left: number;
    right: number;
}

export type TPopplerPageRenderKind = 'mediabox' | 'cropbox' | 'media-slice' | 'fractional-crop';

export interface IPopplerPageRenderPlan {
    kind: TPopplerPageRenderKind;
    physicalDpi: number;
    popplerDpi: number;
    widthPx: number;
    heightPx: number;
    widthPts: number;
    heightPts: number;
    userUnit: number;
    rotation: TPdfPageQuarterRotation;
    popplerRotation?: TPdfPageQuarterRotation | null | undefined;
    slice?: IPopplerPixelSlice;
    fallbackSlice?: IPopplerPixelSlice;
    cropMargins?: IPdfRawCropMargins;
}

function normalizePopplerQuarterRotation(rawRotation: number): TPdfPageQuarterRotation {
    if (!Number.isFinite(rawRotation)) {
        return 0;
    }
    const mod = ((Math.trunc(rawRotation) % 360) + 360) % 360;
    return mod === 90 || mod === 180 || mod === 270 ? mod : 0;
}

export function normalizePdfPageRotation(rotation = 0): TPdfPageQuarterRotation {
    if (!Number.isFinite(rotation)) {
        return 0;
    }
    return ((((Math.round(rotation / 90) % 4) + 4) % 4) * 90) as TPdfPageQuarterRotation;
}

export function normalizePdfUserUnit(userUnit?: number): number {
    return typeof userUnit === 'number' && Number.isFinite(userUnit) && userUnit > 0 ? userUnit : 1;
}

/**
 * Effective Poppler `-r` argument for a physical target DPI. Poppler ignores
 * `/UserUnit`, so multiplying by `userUnit` restores the physical pixel grid.
 */
export function scalePdfDpiForPoppler(physicalDpi: number, userUnit?: number): number {
    const scaled = physicalDpi * normalizePdfUserUnit(userUnit);
    const rounded = Math.round(scaled);
    return Math.abs(scaled - rounded) <= DPI_INTEGER_SNAP_EPSILON ? rounded : scaled;
}

/**
 * Converts a source image DPI reported in default user-space units (`pdfimages`,
 * image CTM or native dominant-image points) into physical DPI.
 */
export function scalePdfSourceDpiForUserUnit(rawDpi: number, userUnit?: number): number {
    if (!Number.isFinite(rawDpi) || rawDpi <= 0) {
        return rawDpi;
    }
    const unit = normalizePdfUserUnit(userUnit);
    return unit === 1 ? rawDpi : Math.max(1, Math.round(rawDpi / unit));
}

export function resolvePdfPhysicalPageSize(
    page: Pick<IPdfPageBoxGeometry, 'widthPoints' | 'heightPoints' | 'rotation' | 'userUnit'>,
): IPdfPhysicalPageSize {
    const rotation = normalizePdfPageRotation(page.rotation);
    const userUnit = normalizePdfUserUnit(page.userUnit);
    const swapsAxes = rotation === 90 || rotation === 270;
    const widthPts = (swapsAxes ? page.heightPoints : page.widthPoints) * userUnit;
    const heightPts = (swapsAxes ? page.widthPoints : page.heightPoints) * userUnit;
    return {
        widthPts,
        heightPts,
        widthInches: widthPts / PDF_POINTS_PER_INCH,
        heightInches: heightPts / PDF_POINTS_PER_INCH,
        rotation,
        userUnit,
        swapsAxes,
    };
}

export function resolvePdfRasterDimensions(
    page: Pick<IPdfPageBoxGeometry, 'widthPoints' | 'heightPoints' | 'rotation' | 'userUnit'>,
    physicalDpi: number,
): IPdfRasterDimensions {
    const physical = resolvePdfPhysicalPageSize(page);
    return {
        widthPx: Math.max(1, Math.ceil((physical.widthPts * physicalDpi) / PDF_POINTS_PER_INCH)),
        heightPx: Math.max(1, Math.ceil((physical.heightPts * physicalDpi) / PDF_POINTS_PER_INCH)),
        widthPts: physical.widthPts,
        heightPts: physical.heightPts,
        popplerDpi: scalePdfDpiForPoppler(physicalDpi, physical.userUnit),
        userUnit: physical.userUnit,
        rotation: physical.rotation,
    };
}

export function isFinitePositivePdfBox(
    x: number | undefined,
    y: number | undefined,
    width: number | undefined,
    height: number | undefined,
) {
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

function hasMediaBox(page: IPdfPageBoxGeometry): page is IPdfPageBoxGeometry & {
    mediaXPoints: number;
    mediaYPoints: number;
    mediaWidthPoints: number;
    mediaHeightPoints: number;
} {
    return isFinitePositivePdfBox(page.mediaXPoints, page.mediaYPoints, page.mediaWidthPoints, page.mediaHeightPoints);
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
 * Computes the canonical Poppler render plan from native `page-sizes` geometry.
 *
 * - Whole-media views (including disjoint CropBoxes where native fell back to
 *   MediaBox) render from MediaBox with no `-cropbox` and no slice flags.
 * - Partial views whose rotated MediaBox pixel offset lands on the integer grid
 *   render from MediaBox with `-x -y -W -H` (never combined with `-cropbox`).
 * - Partial views with fractional rotated pixel offsets report raw MediaBox
 *   margins so callers can stage a contained CropBox in scratch PDF and render
 *   whole `-cropbox` with exact subpixel sampling phase, plus a bounded integer
 *   `fallbackSlice` when staging is unavailable.
 */
export function resolvePopplerPageRenderPlan(page: IPdfPageBoxGeometry, physicalDpi: number): IPopplerPageRenderPlan {
    const physical = resolvePdfPhysicalPageSize(page);
    const popplerDpi = scalePdfDpiForPoppler(physicalDpi, physical.userUnit);
    const widthPx = Math.max(1, Math.ceil((physical.widthPts * physicalDpi) / PDF_POINTS_PER_INCH));
    const heightPx = Math.max(1, Math.ceil((physical.heightPts * physicalDpi) / PDF_POINTS_PER_INCH));
    const popplerRotation =
        page.popplerRotation === undefined
            ? undefined
            : page.popplerRotation === null
              ? null
              : normalizePopplerQuarterRotation(page.popplerRotation);
    const base = {
        physicalDpi,
        popplerDpi,
        widthPx,
        heightPx,
        widthPts: physical.widthPts,
        heightPts: physical.heightPts,
        userUnit: physical.userUnit,
        rotation: physical.rotation,
        ...(popplerRotation === undefined ? {} : { popplerRotation }),
    };

    if (page.renderBox === 'mediabox') {
        return {
            ...base,
            kind: 'mediabox',
        };
    }

    if (!hasMediaBox(page)) {
        return {
            ...base,
            kind: 'cropbox',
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
    const clampedCx0 = Math.max(mx0, rawCx0);
    const clampedCy0 = Math.max(my0, rawCy0);
    const clampedCx1 = Math.min(mx1, rawCx1);
    const clampedCy1 = Math.min(my1, rawCy1);

    if (clampedCx1 <= clampedCx0 + BOX_EQUALITY_EPSILON || clampedCy1 <= clampedCy0 + BOX_EQUALITY_EPSILON) {
        const mediaPhysical = resolvePdfPhysicalPageSize({
            widthPoints: page.mediaWidthPoints,
            heightPoints: page.mediaHeightPoints,
            rotation: physical.rotation,
            userUnit: physical.userUnit,
        });
        return {
            ...base,
            widthPts: mediaPhysical.widthPts,
            heightPts: mediaPhysical.heightPts,
            widthPx: Math.max(1, Math.ceil((mediaPhysical.widthPts * physicalDpi) / PDF_POINTS_PER_INCH)),
            heightPx: Math.max(1, Math.ceil((mediaPhysical.heightPts * physicalDpi) / PDF_POINTS_PER_INCH)),
            kind: 'mediabox',
        };
    }

    const cx0 = clampedCx0;
    const cy0 = clampedCy0;
    const cx1 = clampedCx1;
    const cy1 = clampedCy1;
    const effectivePhysical = resolvePdfPhysicalPageSize({
        widthPoints: cx1 - cx0,
        heightPoints: cy1 - cy0,
        rotation: physical.rotation,
        userUnit: physical.userUnit,
    });
    const effectiveWidthPx = Math.max(1, Math.ceil((effectivePhysical.widthPts * physicalDpi) / PDF_POINTS_PER_INCH));
    const effectiveHeightPx = Math.max(1, Math.ceil((effectivePhysical.heightPts * physicalDpi) / PDF_POINTS_PER_INCH));
    const effectiveBase = {
        ...base,
        widthPts: effectivePhysical.widthPts,
        heightPts: effectivePhysical.heightPts,
        widthPx: effectiveWidthPx,
        heightPx: effectiveHeightPx,
    };

    if (boxesEqual(cx0, cy0, cx1, cy1, mx0, my0, mx1, my1)) {
        return {
            ...effectiveBase,
            kind: 'mediabox',
        };
    }

    let offsetXRaw: number;
    let offsetYRaw: number;
    switch (physical.rotation) {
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
            return assertNever(physical.rotation);
    }

    const scale = popplerDpi / PDF_POINTS_PER_INCH;
    const exactX = offsetXRaw * scale;
    const exactY = offsetYRaw * scale;
    const mediaWidthPx = Math.max(
        1,
        Math.ceil(((physical.swapsAxes ? page.mediaHeightPoints : page.mediaWidthPoints) * popplerDpi) / PDF_POINTS_PER_INCH),
    );
    const mediaHeightPx = Math.max(
        1,
        Math.ceil(((physical.swapsAxes ? page.mediaWidthPoints : page.mediaHeightPoints) * popplerDpi) / PDF_POINTS_PER_INCH),
    );

    const cropMargins: IPdfRawCropMargins = {
        left: Math.max(0, cx0 - mx0),
        bottom: Math.max(0, cy0 - my0),
        right: Math.max(0, mx1 - cx1),
        top: Math.max(0, my1 - cy1),
    };

    const roundedX = Math.max(0, Math.round(exactX));
    const roundedY = Math.max(0, Math.round(exactY));
    const isIntegerOffset =
        Math.abs(exactX - roundedX) <= INTEGER_PIXEL_OFFSET_EPSILON && Math.abs(exactY - roundedY) <= INTEGER_PIXEL_OFFSET_EPSILON;

    if (isIntegerOffset) {
        return {
            ...effectiveBase,
            kind: 'media-slice',
            slice: {
                x: roundedX,
                y: roundedY,
                width: Math.min(effectiveWidthPx, Math.max(1, mediaWidthPx - roundedX)),
                height: Math.min(effectiveHeightPx, Math.max(1, mediaHeightPx - roundedY)),
            },
            cropMargins,
        };
    }

    const flooredX = Math.max(0, Math.floor(exactX));
    const flooredY = Math.max(0, Math.floor(exactY));
    return {
        ...effectiveBase,
        kind: 'fractional-crop',
        cropMargins,
        fallbackSlice: {
            x: flooredX,
            y: flooredY,
            width: Math.min(effectiveWidthPx, Math.max(1, mediaWidthPx - flooredX)),
            height: Math.min(effectiveHeightPx, Math.max(1, mediaHeightPx - flooredY)),
        },
    };
}

export interface IPdfRasterRequestBox {
    xPoints: number;
    yPoints: number;
    widthPoints: number;
    heightPoints: number;
}

export interface IPdfRasterRequest {
    box: IPdfRasterRequestBox;
    /** True when the box extends past an intersecting CropBox, so the raster host uses a `remove-crop` derived view. */
    requiresRemoveCrop: boolean;
}

export type TPdfRasterRequestProbeReason = 'unprovable-user-unit' | 'unprovable-box';

export type TPdfRasterRequestPlan =
    | (IPdfRasterRequest & {
          kind: 'render';
          rotation: TPdfPageQuarterRotation;
          userUnit: number;
          widthPx: number;
          heightPx: number;
      })
    | { kind: 'probe'; probeReason: TPdfRasterRequestProbeReason };

/**
 * The page box the PDF raster host draws: MediaBox for a MediaBox render,
 * otherwise `CropBox ∩ MediaBox`, falling back to MediaBox for a disjoint
 * CropBox as in page-ops. Null when a MediaBox render has no
 * MediaBox.
 */
export function resolvePdfRasterRequest(page: IPdfPageBoxGeometry): IPdfRasterRequest | null {
    let box: IPdfRasterRequestBox = {
        xPoints: page.xPoints,
        yPoints: page.yPoints,
        widthPoints: page.widthPoints,
        heightPoints: page.heightPoints,
    };
    if (hasMediaBox(page)) {
        const media = {
            xPoints: page.mediaXPoints,
            yPoints: page.mediaYPoints,
            widthPoints: page.mediaWidthPoints,
            heightPoints: page.mediaHeightPoints,
        };
        const x0 = Math.max(media.xPoints, page.xPoints);
        const y0 = Math.max(media.yPoints, page.yPoints);
        const x1 = Math.min(media.xPoints + media.widthPoints, page.xPoints + page.widthPoints);
        const y1 = Math.min(media.yPoints + media.heightPoints, page.yPoints + page.heightPoints);
        const disjoint = x1 <= x0 + BOX_EQUALITY_EPSILON || y1 <= y0 + BOX_EQUALITY_EPSILON;
        box = page.renderBox === 'mediabox' || disjoint ? media : { xPoints: x0, yPoints: y0, widthPoints: x1 - x0, heightPoints: y1 - y0 };
    } else if (page.renderBox === 'mediabox') {
        return null;
    }

    // The default view clips to CropBox ∩ MediaBox. A request extending past
    // an intersecting CropBox renders through a job-scoped `remove-crop` view.
    let requiresRemoveCrop = false;
    if (isFinitePositivePdfBox(page.cropXPoints, page.cropYPoints, page.cropWidthPoints, page.cropHeightPoints)) {
        let cropX0 = page.cropXPoints!;
        let cropY0 = page.cropYPoints!;
        let cropX1 = cropX0 + page.cropWidthPoints!;
        let cropY1 = cropY0 + page.cropHeightPoints!;
        if (hasMediaBox(page)) {
            cropX0 = Math.max(cropX0, page.mediaXPoints);
            cropY0 = Math.max(cropY0, page.mediaYPoints);
            cropX1 = Math.min(cropX1, page.mediaXPoints + page.mediaWidthPoints);
            cropY1 = Math.min(cropY1, page.mediaYPoints + page.mediaHeightPoints);
        }
        const cropIntersectsMedia =
            !hasMediaBox(page) || (cropX1 > cropX0 + BOX_EQUALITY_EPSILON && cropY1 > cropY0 + BOX_EQUALITY_EPSILON);
        requiresRemoveCrop =
            cropIntersectsMedia &&
            (box.xPoints < cropX0 - BOX_EQUALITY_EPSILON ||
                box.yPoints < cropY0 - BOX_EQUALITY_EPSILON ||
                box.xPoints + box.widthPoints > cropX1 + BOX_EQUALITY_EPSILON ||
                box.yPoints + box.heightPoints > cropY1 + BOX_EQUALITY_EPSILON);
    }
    return { box, requiresRemoveCrop };
}

/**
 * Plans one page on the isolated PDF raster host at physical `physicalDpi`:
 * the request box and its rotated, UserUnit-scaled pixel size, or a bounded
 * geometry probe when the page's UserUnit or boxes cannot be proven.
 */
export function planPdfRasterRequest(page: IPdfPageBoxGeometry, physicalDpi: number): TPdfRasterRequestPlan {
    if (typeof page.userUnit !== 'number' || !Number.isFinite(page.userUnit) || page.userUnit <= 0) {
        return { kind: 'probe', probeReason: 'unprovable-user-unit' };
    }
    const request =
        isFinitePositivePdfBox(page.xPoints, page.yPoints, page.widthPoints, page.heightPoints) && Number.isFinite(page.rotation)
            ? resolvePdfRasterRequest(page)
            : null;
    if (request === null) {
        return { kind: 'probe', probeReason: 'unprovable-box' };
    }
    const dimensions = resolvePdfRasterDimensions({ ...request.box, rotation: page.rotation, userUnit: page.userUnit }, physicalDpi);
    return {
        kind: 'render',
        ...request,
        rotation: dimensions.rotation,
        userUnit: dimensions.userUnit,
        widthPx: dimensions.widthPx,
        heightPx: dimensions.heightPx,
    };
}

export function isPdfRasterWithinLimits(widthPx: number, heightPx: number, limits: { maxPixels: number; maxDimensionPx: number }) {
    const pixels = widthPx * heightPx;
    return (
        Number.isSafeInteger(pixels) &&
        pixels > 0 &&
        widthPx <= limits.maxDimensionPx &&
        heightPx <= limits.maxDimensionPx &&
        pixels <= limits.maxPixels
    );
}
