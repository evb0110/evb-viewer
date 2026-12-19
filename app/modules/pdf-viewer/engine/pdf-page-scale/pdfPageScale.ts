import { snapLayoutDimension } from '@app/utils/snapLayoutDimension';

export const PDF_PAGE_SCALE_CSS_VARS = Object.freeze({
    scaleFactor: '--scale-factor',
    userUnit: '--user-unit',
    totalScaleFactor: '--total-scale-factor',
    scaleRoundX: '--scale-round-x',
    scaleRoundY: '--scale-round-y',
});

export interface IPdfPageScale {
    scaleFactor: number;
    userUnit: number;
    totalScaleFactor: number;
    scaleRoundX: number;
    scaleRoundY: number;
}

export interface IPdfPageScaleRounding {
    readonly scaleRoundX: number;
    readonly scaleRoundY: number;
}

export interface IPdfPagePixelGrid {
    readonly cssWidth: number;
    readonly cssHeight: number;
    readonly pixelWidth: number;
    readonly pixelHeight: number;
    readonly scaleRoundX: number;
    readonly scaleRoundY: number;
}

function normalizePositiveScale(value: number | null | undefined) {
    return typeof value === 'number' && Number.isFinite(value) && value > 0 ? value : 1;
}

function normalizeFiniteCssNumber(value: number) {
    if (!Number.isFinite(value)) {
        throw new TypeError('PDF CSS length must be finite');
    }
    return Object.is(value, -0) ? 0 : value;
}

/**
 * Derives detail-region backing pixel dimensions from the snapped page pixel
 * grid. Region bounds snapped to that grid span whole device pixels.
 */
export function resolvePdfRegionPixelDimensions(
    pageGrid: IPdfPagePixelGrid,
    region: { readonly x0: number; readonly y0: number; readonly x1: number; readonly y1: number },
): { readonly pixelWidth: number; readonly pixelHeight: number } {
    return {
        pixelWidth: Math.max(1, Math.round((region.x1 - region.x0) * pageGrid.pixelWidth)),
        pixelHeight: Math.max(1, Math.round((region.y1 - region.y0) * pageGrid.pixelHeight)),
    };
}

/** Page boxes snap to one device pixel, so a zoom moves an edge by less than a pixel. */
export function resolvePdfPageScaleRounding(outputScale: number | null | undefined = 1): IPdfPageScaleRounding {
    const step = 1 / normalizePositiveScale(outputScale);
    return { scaleRoundX: step, scaleRoundY: step };
}

/**
 * Computes the single pixel-grid sizing decision shared by `.page_container`,
 * text and annotation layers, layout rows, and canvas backing stores.
 */
export function resolvePdfPagePixelGrid(
    rawWidth: number,
    rawHeight: number,
    outputScale: number | null | undefined = 1,
): IPdfPagePixelGrid {
    const normalizedOutputScale = normalizePositiveScale(outputScale);
    const { scaleRoundX, scaleRoundY } = resolvePdfPageScaleRounding(normalizedOutputScale);
    const cssWidth = snapLayoutDimension(rawWidth, scaleRoundX);
    const cssHeight = snapLayoutDimension(rawHeight, scaleRoundY);
    return {
        cssWidth,
        cssHeight,
        pixelWidth: Math.max(1, Math.round(cssWidth * normalizedOutputScale)),
        pixelHeight: Math.max(1, Math.round(cssHeight * normalizedOutputScale)),
        scaleRoundX,
        scaleRoundY,
    };
}

export function createPdfPageScale(
    scaleFactor: number | null | undefined,
    userUnit: number | null | undefined,
    outputScale: number | null | undefined = 1,
): IPdfPageScale {
    const normalizedScaleFactor = normalizePositiveScale(scaleFactor);
    const normalizedUserUnit = normalizePositiveScale(userUnit);
    const { scaleRoundX, scaleRoundY } = resolvePdfPageScaleRounding(outputScale);
    return {
        scaleFactor: normalizedScaleFactor,
        userUnit: normalizedUserUnit,
        totalScaleFactor: normalizedScaleFactor * normalizedUserUnit,
        scaleRoundX,
        scaleRoundY,
    };
}

export function buildPdfPageScaleStyle(scale: IPdfPageScale): Record<string, string> {
    const scaleRoundX = normalizePositiveScale(scale.scaleRoundX);
    const scaleRoundY = normalizePositiveScale(scale.scaleRoundY);
    return {
        [PDF_PAGE_SCALE_CSS_VARS.scaleFactor]: String(scale.scaleFactor),
        [PDF_PAGE_SCALE_CSS_VARS.userUnit]: String(scale.userUnit),
        [PDF_PAGE_SCALE_CSS_VARS.totalScaleFactor]: `calc(var(${PDF_PAGE_SCALE_CSS_VARS.scaleFactor}, 1) * var(${PDF_PAGE_SCALE_CSS_VARS.userUnit}, 1))`,
        [PDF_PAGE_SCALE_CSS_VARS.scaleRoundX]: `${String(scaleRoundX)}px`,
        [PDF_PAGE_SCALE_CSS_VARS.scaleRoundY]: `${String(scaleRoundY)}px`,
    };
}

export function toPdfScaledCssLength(pdfUnits: number, additionalCssPixels = 0) {
    const normalizedPdfUnits = normalizeFiniteCssNumber(pdfUnits);
    const normalizedAdditionalPixels = normalizeFiniteCssNumber(additionalCssPixels);
    const scaledLength = `var(${PDF_PAGE_SCALE_CSS_VARS.totalScaleFactor}, 1) * ${String(normalizedPdfUnits)}px`;
    return normalizedAdditionalPixels === 0 ? `calc(${scaledLength})` : `calc(${scaledLength} + ${String(normalizedAdditionalPixels)}px)`;
}
