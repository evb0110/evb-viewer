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
    readonly numerator: number;
    readonly denominator: number;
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
    readonly fractionNumerator: number;
    readonly fractionDenominator: number;
}

const FAREY_APPROXIMATION_LIMIT = 8;
const RATIONAL_SCALE_EPSILON = 1e-9;
const FLOOR_DIVIDE_EPSILON = 1e-6;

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
 * Approximates a positive scale factor as a reduced natural-number fraction
 * using the Farey sequence up to order 8 (matching upstream PDF.js).
 */
export function approximateFraction(value: number): readonly [number, number] {
    if (!Number.isFinite(value) || value <= 0) {
        return [1, 1];
    }
    if (Math.floor(value) === value) {
        return [value, 1];
    }
    if (value > FAREY_APPROXIMATION_LIMIT) {
        return [Math.round(value), 1];
    }
    for (let denominator = 2; denominator <= FAREY_APPROXIMATION_LIMIT; denominator += 1) {
        const numerator = Math.round(value * denominator);
        if (numerator >= 1 && Math.abs(value * denominator - numerator) <= RATIONAL_SCALE_EPSILON) {
            return [numerator, denominator];
        }
    }
    const inverse = 1 / value;
    if (inverse > FAREY_APPROXIMATION_LIMIT) {
        return [1, FAREY_APPROXIMATION_LIMIT];
    }
    if (Math.floor(inverse) === inverse) {
        return [1, inverse];
    }

    const x = value > 1 ? inverse : value;
    let a = 0;
    let b = 1;
    let c = 1;
    let d = 1;
    while (true) {
        const p = a + c;
        const q = b + d;
        if (q > FAREY_APPROXIMATION_LIMIT) {
            break;
        }
        if (x <= p / q) {
            c = p;
            d = q;
        } else {
            a = p;
            b = q;
        }
    }
    if (a > 0 && x - a / b < c / d - x) {
        return x === value ? [a, b] : [b, a];
    }
    return x === value ? [c, d] : [d, c];
}

/**
 * Floors a positive dimension down to a positive integer multiple of `divisor`,
 * avoiding zero-sized pages and floating-point modulo artifacts.
 */
export function floorToDivide(value: number, divisor: number): number {
    const normalizedDivisor = Number.isFinite(divisor) && divisor >= 1 ? Math.floor(divisor) : 1;
    if (!Number.isFinite(value) || value <= 0) {
        return normalizedDivisor;
    }
    return Math.max(normalizedDivisor, Math.floor(value / normalizedDivisor + FLOOR_DIVIDE_EPSILON) * normalizedDivisor);
}

/**
 * Derives detail-region backing pixel dimensions from the snapped page pixel
 * grid. On all exact rational DPRs (1, 1.25, 1.5, 1.75, 2, 2.25, 2.5, 2.75, 3),
 * snapped region bounds produce exact integer device-pixel spans independent
 * of viewport/sidebar offset.
 */
export function resolvePdfRegionPixelDimensions(
    pageGrid: IPdfPagePixelGrid,
    region: {readonly x0: number; readonly y0: number; readonly x1: number; readonly y1: number},
): {readonly pixelWidth: number; readonly pixelHeight: number} {
    return {
        pixelWidth: Math.max(1, Math.round((region.x1 - region.x0) * pageGrid.pixelWidth)),
        pixelHeight: Math.max(1, Math.round((region.y1 - region.y0) * pageGrid.pixelHeight)),
    };
}

export function resolvePdfPageScaleRounding(outputScale: number | null | undefined = 1): IPdfPageScaleRounding {
    const normalizedOutputScale = normalizePositiveScale(outputScale);
    const [numerator, denominator] = approximateFraction(normalizedOutputScale);
    return {
        numerator,
        denominator,
        scaleRoundX: denominator,
        scaleRoundY: denominator,
    };
}

/**
 * Computes the single pixel-grid sizing decision shared by `.page_container`,
 * PDF.js text/annotation layers (`--scale-round-x/y`), and canvas backing stores.
 */
export function resolvePdfPagePixelGrid(
    rawWidth: number,
    rawHeight: number,
    outputScale: number | null | undefined = 1,
): IPdfPagePixelGrid {
    const normalizedOutputScale = normalizePositiveScale(outputScale);
    const {numerator, denominator, scaleRoundX, scaleRoundY} = resolvePdfPageScaleRounding(normalizedOutputScale);
    const cssWidth = floorToDivide(rawWidth, denominator);
    const cssHeight = floorToDivide(rawHeight, denominator);
    const isExactRational = Math.abs(normalizedOutputScale - numerator / denominator) <= RATIONAL_SCALE_EPSILON;
    const pixelWidth = isExactRational
        ? Math.round((cssWidth / denominator) * numerator)
        : Math.max(1, Math.round(cssWidth * normalizedOutputScale));
    const pixelHeight = isExactRational
        ? Math.round((cssHeight / denominator) * numerator)
        : Math.max(1, Math.round(cssHeight * normalizedOutputScale));
    return {
        cssWidth,
        cssHeight,
        pixelWidth,
        pixelHeight,
        scaleRoundX,
        scaleRoundY,
        fractionNumerator: numerator,
        fractionDenominator: denominator,
    };
}

export function createPdfPageScale(
    scaleFactor: number | null | undefined,
    userUnit: number | null | undefined,
    outputScale: number | null | undefined = 1,
): IPdfPageScale {
    const normalizedScaleFactor = normalizePositiveScale(scaleFactor);
    const normalizedUserUnit = normalizePositiveScale(userUnit);
    const {scaleRoundX, scaleRoundY} = resolvePdfPageScaleRounding(outputScale);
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
