import type { IHocrPage } from '@ocr-core/hocrReading';

const OCR_DEFAULT_RENDER_DPI = 300;
const OCR_MIN_RENDER_DPI = 72;
const OCR_MAX_RENDER_DPI = 1200;
const SMALL_TEXT_LOW_DPI_THRESHOLD = 100;
const SMALL_TEXT_MIN_WORDS = 10;
const SMALL_TEXT_MAX_MEDIAN_WORD_HEIGHT_PX = 18;
const SMALL_TEXT_TARGET_WORD_HEIGHT_PX = 42;
const SMALL_TEXT_MAX_UPSAMPLE_DPI = 200;
const SMALL_TEXT_MAX_RASTER_PIXELS = 20_000_000;
const SMALL_TEXT_MAX_RASTER_SIDE_PX = 6000;
const SMALL_TEXT_MIN_LIFT_RATIO = 1.25;

/** True when a page's initial DPI is low enough that small-text upsampling may re-render it. */
export function canUpsampleOcrDpi(dpi: number): boolean {
    return dpi > 0 && dpi < SMALL_TEXT_LOW_DPI_THRESHOLD;
}

/**
 * Computes a lifted render DPI when a sub-100-DPI scan (for example a 72-PPI
 * two-page spread) measures tiny word heights in its first pass. Scans
 * embedded at 72 PPI with already-legible glyphs stay at native resolution.
 */
export function resolveSmallTextUpsampleDpi(
    dpi: number,
    raster: { width: number; height: number },
    pages: readonly IHocrPage[],
): number | null {
    if (!canUpsampleOcrDpi(dpi) || raster.width <= 0 || raster.height <= 0) {
        return null;
    }
    const heights: number[] = [];
    for (const page of pages) {
        for (const block of page.blocks) {
            for (const paragraph of block.paragraphs) {
                for (const line of paragraph.lines) {
                    for (const word of line.words) {
                        if (word.text.trim().length < 2) {
                            continue;
                        }
                        const height = word.box[3] - word.box[1];
                        if (height > 0) {
                            heights.push(height);
                        }
                    }
                }
            }
        }
    }
    if (heights.length < SMALL_TEXT_MIN_WORDS) {
        return null;
    }
    heights.sort((a, b) => a - b);
    const medianHeight = heights[Math.floor(heights.length / 2)]!;
    if (medianHeight > SMALL_TEXT_MAX_MEDIAN_WORD_HEIGHT_PX) {
        return null;
    }
    const scaleByHeight = SMALL_TEXT_TARGET_WORD_HEIGHT_PX / medianHeight;
    const scaleByDpi = SMALL_TEXT_MAX_UPSAMPLE_DPI / dpi;
    const scaleByArea = Math.sqrt(SMALL_TEXT_MAX_RASTER_PIXELS / (raster.width * raster.height));
    const scaleBySide = SMALL_TEXT_MAX_RASTER_SIDE_PX / Math.max(raster.width, raster.height);
    const scale = Math.min(scaleByHeight, scaleByDpi, scaleByArea, scaleBySide);
    const targetDpi = Math.floor(dpi * scale);
    return targetDpi >= Math.round(dpi * SMALL_TEXT_MIN_LIFT_RATIO) ? targetDpi : null;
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
