import type { IPdfPage, TPdfPagePaintAnnotations } from '@app/types/pdfDocument';
import { renderBrowserPdfRaster } from '@app/platform/browser-api/browserPdfRaster';
import { BROWSER_OCR_MAX_RASTER_PIXELS, BROWSER_OCR_MAX_RASTER_DIMENSION_PX, type TBrowserOcrImage } from '@contracts/browserOcrEngine';

// Poppler paints every annotation's appearance into an OCR raster.
export const BROWSER_OCR_ANNOTATIONS: TPdfPagePaintAnnotations = 'include';

/** Transfer painted tiles; workers perform readback and RGB packing. */
export interface IBrowserOcrRaster {
    image: TBrowserOcrImage;
}

export class BrowserOcrRasterTooLargeError extends Error {
    public constructor(width: number, height: number, maxPixels = BROWSER_OCR_MAX_RASTER_PIXELS) {
        super(`The page renders to ${width} x ${height} pixels, above the limit of ${maxPixels} pixels`);
        this.name = 'BrowserOcrRasterTooLargeError';
    }
}

/**
 * The physical resolution of a page's scan: its largest image, or the covering
 * finer bilevel mask drawn over it, accounting for `/UserUnit`. Undefined for a
 * page without an image.
 */
export async function readBrowserOcrPageSourceDpi(page: IPdfPage): Promise<number | undefined> {
    return page.getSourceDpi();
}

/**
 * Renders the page view (crop box, rotation, and `/UserUnit`) at physical `dpi`
 * the way desktop's Poppler renders it for OCR: RGB on white, annotations included.
 * Large pages render in tiles and are assembled into one raster, since recognizing
 * tiles separately would change Tesseract's layout analysis.
 */
function getBrowserOcrViewport(page: IPdfPage, dpi: number) {
    return page.getViewport({ scale: dpi / 72 });
}

function getViewportRasterSize(viewport: { width: number; height: number }) {
    return {
        width: Math.max(1, Math.ceil(viewport.width)),
        height: Math.max(1, Math.ceil(viewport.height)),
    };
}

/** The pixel size of the raster OCR reads at `dpi`, which its word rectangles are measured in. */
export function getBrowserOcrRasterSize(page: IPdfPage, dpi: number) {
    return getViewportRasterSize(getBrowserOcrViewport(page, dpi));
}

export function renderBrowserOcrRaster(page: IPdfPage, dpi: number, signal: AbortSignal): Promise<IBrowserOcrRaster> {
    const viewport = getBrowserOcrViewport(page, dpi);
    return renderBrowserPdfRaster(page, viewport, signal, {
        region: {
            x: 0,
            y: 0,
            ...getViewportRasterSize(viewport),
        },
        annotations: BROWSER_OCR_ANNOTATIONS,
        maxPixels: BROWSER_OCR_MAX_RASTER_PIXELS,
        maxDimensionPx: BROWSER_OCR_MAX_RASTER_DIMENSION_PX,
        tooLarge: (width, height) => new BrowserOcrRasterTooLargeError(width, height),
    });
}
