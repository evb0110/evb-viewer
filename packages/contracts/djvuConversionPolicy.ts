export interface IDjvuConversionPageMetrics {
    /** Pixels as rendered, turned for the page's orientation. */
    width: number;
    height: number;
    /** The page's own resolution, where it was read. */
    dpi?: number;
}

export interface IDjvuPdfConversionMetrics {
    pageCount: number;
    sourceDpi: number;
    pageSizes?: readonly IDjvuConversionPageMetrics[] | null;
}

export interface IDjvuPdfConversionPolicyDecision {
    subsample: number;
    recommendedSubsample: number;
    effectivePixels: number;
    isAllowed: boolean;
}

export type TDjvuPdfExportStrategy = 'direct' | 'compact-djvu-aware' | 'auto';

export type TDjvuPdfResolvedExportStrategy = 'direct' | 'compact-djvu-aware';

export const DJVU_PDF_CONVERSION_PRESET_SUBSAMPLES = [1, 2, 4] as const;

export const DJVU_PDF_DIRECT_CONVERSION_EFFECTIVE_PIXEL_LIMIT = 8_000_000_000;

const FALLBACK_BOOK_PAGE_AREA_SQUARE_INCHES = 8.5 * 11;
export const DEFAULT_DJVU_SOURCE_DPI = 300;

function normalizePositiveInteger(value: number, fallback: number) {
    return Number.isFinite(value) && value > 0 ? Math.max(1, Math.trunc(value)) : fallback;
}

export function normalizeDjvuPdfSubsample(value: number | undefined) {
    return normalizePositiveInteger(value ?? 1, 1);
}

export function resolveDjvuPdfExportStrategy(strategy: TDjvuPdfExportStrategy | undefined): TDjvuPdfResolvedExportStrategy {
    switch (strategy ?? 'direct') {
        case 'auto':
        case 'direct':
            return 'direct';
        case 'compact-djvu-aware':
            return 'compact-djvu-aware';
    }
}

function estimateSourcePixels(metrics: IDjvuPdfConversionMetrics) {
    const pagePixels = (metrics.pageSizes ?? [])
        .filter((size) => Number.isFinite(size.width) && size.width > 0 && Number.isFinite(size.height) && size.height > 0)
        .reduce((total, size) => total + Math.trunc(size.width) * Math.trunc(size.height), 0);
    if (pagePixels > 0) {
        return pagePixels;
    }

    const pageCount = normalizePositiveInteger(metrics.pageCount, 1);
    const dpi = normalizePositiveInteger(metrics.sourceDpi, DEFAULT_DJVU_SOURCE_DPI);
    return pageCount * dpi * dpi * FALLBACK_BOOK_PAGE_AREA_SQUARE_INCHES;
}

function estimateEffectivePixels(sourcePixels: number, subsample: number) {
    return Math.ceil(sourcePixels / (subsample * subsample));
}

/** The source-pixel aggregate of one metrics snapshot; every subsample decision derives from it. */
export interface IDjvuPdfConversionSourceEstimate {
    sourcePixels: number;
    recommendedSubsample: number;
}

export function estimateDjvuPdfConversionSource(metrics: IDjvuPdfConversionMetrics): IDjvuPdfConversionSourceEstimate {
    const sourcePixels = estimateSourcePixels(metrics);
    return {
        sourcePixels,
        recommendedSubsample:
            DJVU_PDF_CONVERSION_PRESET_SUBSAMPLES.find(
                (subsample) => estimateEffectivePixels(sourcePixels, subsample) <= DJVU_PDF_DIRECT_CONVERSION_EFFECTIVE_PIXEL_LIMIT,
            ) ?? DJVU_PDF_CONVERSION_PRESET_SUBSAMPLES.at(-1)!,
    };
}

export function evaluateDjvuPdfConversionPolicy(
    source: IDjvuPdfConversionSourceEstimate,
    subsample: number | undefined,
): IDjvuPdfConversionPolicyDecision {
    const normalizedSubsample = normalizeDjvuPdfSubsample(subsample);
    const effectivePixels = estimateEffectivePixels(source.sourcePixels, normalizedSubsample);

    return {
        subsample: normalizedSubsample,
        recommendedSubsample: source.recommendedSubsample,
        effectivePixels,
        isAllowed:
            normalizedSubsample >= source.recommendedSubsample || effectivePixels <= DJVU_PDF_DIRECT_CONVERSION_EFFECTIVE_PIXEL_LIMIT,
    };
}

/** A JB2 mask chunk smaller than this carries no real foreground. */
export const DJVU_COMPACT_REAL_MASK_MIN_BYTES = 128;
/** Sampling step of the foreground layer when it has no resolution of its own. */
export const DJVU_COMPACT_FOREGROUND_SUBSAMPLE = 12;

export interface IDjvuCompactForegroundColor {
    dominantColor: [number, number, number];
    colorRatio: number;
}

const FOREGROUND_COLOR_RATIO_MIN = 0.05;
const FOREGROUND_COLOR_SATURATION_MIN = 24;
const FOREGROUND_NEAR_BLACK_MAX = 80;
/** Foreground pixels this light or lighter do not count toward its dominant color. */
export const DJVU_COMPACT_FOREGROUND_DOMINANT_NON_WHITE_MAX = 230;

export function hasDjvuCompactForegroundColor(analysis: IDjvuCompactForegroundColor) {
    const spread = Math.max(...analysis.dominantColor) - Math.min(...analysis.dominantColor);
    const maxChannel = Math.max(...analysis.dominantColor);
    return (
        analysis.colorRatio > FOREGROUND_COLOR_RATIO_MIN &&
        spread > FOREGROUND_COLOR_SATURATION_MIN &&
        maxChannel >= FOREGROUND_NEAR_BLACK_MAX
    );
}
