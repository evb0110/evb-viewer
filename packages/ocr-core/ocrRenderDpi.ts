const OCR_DEFAULT_RENDER_DPI = 300;
const OCR_MIN_RENDER_DPI = 72;
const OCR_MAX_RENDER_DPI = 1200;
const OCR_LOW_SOURCE_DPI_THRESHOLD = 100;
const OCR_LOW_SOURCE_UPSAMPLE_DPI = 200;
const OCR_LOW_SOURCE_MAX_PIXELS = 20_000_000;
const OCR_LOW_SOURCE_MAX_DIMENSION_PX = 6000;

/**
 * Lifts nominal 72-PPI / sub-100-DPI scanned pages (commonly produced when an
 * image is embedded at 1 px = 1 PDF point) up to 200 DPI so Tesseract LSTM
 * receives legible glyph heights instead of ~9 px characters. Bounded by
 * page geometry so huge posters never blow past raster memory limits.
 */
export function normalizeOcrSourceDpi(sourceDpi: number | null | undefined, pageSizeInches?: {width: number; height: number} | undefined) {
    if (sourceDpi === null || sourceDpi === undefined || !Number.isFinite(sourceDpi) || sourceDpi <= 0) {
        return sourceDpi;
    }
    if (sourceDpi >= OCR_LOW_SOURCE_DPI_THRESHOLD) {
        return sourceDpi;
    }
    let targetDpi = OCR_LOW_SOURCE_UPSAMPLE_DPI;
    if (pageSizeInches && pageSizeInches.width > 0 && pageSizeInches.height > 0) {
        const area = pageSizeInches.width * pageSizeInches.height;
        const maxSide = Math.max(pageSizeInches.width, pageSizeInches.height);
        const byArea = Math.floor(Math.sqrt(OCR_LOW_SOURCE_MAX_PIXELS / area));
        const bySide = Math.floor(OCR_LOW_SOURCE_MAX_DIMENSION_PX / maxSide);
        targetDpi = Math.min(targetDpi, byArea, bySide);
    }
    return Math.max(sourceDpi, targetDpi);
}

/**
 * The resolution an OCR job renders at: the document's source resolution
 * (its finest page image) or the one the caller asked for, else 300 DPI,
 * kept within 72 to 1200.
 */
export function resolveOcrExtractionDpi(dpi: number | null | undefined) {
    if (dpi === null || dpi === undefined || !Number.isFinite(dpi)) {
        return OCR_DEFAULT_RENDER_DPI;
    }
    return Math.min(Math.max(Math.round(dpi), OCR_MIN_RENDER_DPI), OCR_MAX_RENDER_DPI);
}

/** A page renders no finer than its own image, so recognition never reads an upscaled scan. */
export function resolveOcrPageDpi(extractionDpi: number, pageSourceDpi: number | undefined) {
    return Math.min(extractionDpi, pageSourceDpi ?? extractionDpi);
}
