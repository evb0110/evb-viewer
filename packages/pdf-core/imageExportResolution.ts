import { uniq } from 'es-toolkit/array';
import { range } from 'es-toolkit/math';

export const PDF_POINTS_PER_INCH = 72;
const DEFAULT_EXPORT_RENDER_DPI = 300;
const PDF_EXPORT_DPI_PROBE_SAMPLE_PAGES = 8;
const PPM_HEADER_AND_ROUNDING_RESERVE_BYTES = 64 * 1024;
export const IMAGE_EXPORT_MAX_NETPBM_READ_BYTES = 192 * 1024 * 1024;
export const IMAGE_EXPORT_MAX_RENDER_DIMENSION = Math.floor(
    Math.sqrt((IMAGE_EXPORT_MAX_NETPBM_READ_BYTES - PPM_HEADER_AND_ROUNDING_RESERVE_BYTES) / 3),
);
export const IMAGE_EXPORT_MAX_RENDER_PIXELS = IMAGE_EXPORT_MAX_RENDER_DIMENSION * IMAGE_EXPORT_MAX_RENDER_DIMENSION;

export interface IExportPageSize {
    widthPts: number;
    heightPts: number;
}

export function selectDpiProbePages(pageCount: number) {
    const sampleCount = Math.min(pageCount, PDF_EXPORT_DPI_PROBE_SAMPLE_PAGES);
    if (sampleCount < 2) {
        return [1];
    }

    return uniq(range(0, sampleCount).map((index) => 1 + Math.round((index / (sampleCount - 1)) * (pageCount - 1))));
}

export function resolveExportRenderDpi(detectedDpi: number | null, pageSizes: readonly IExportPageSize[]) {
    const sourceDpi = detectedDpi ?? DEFAULT_EXPORT_RENDER_DPI;
    const requestedDpi = Number.isFinite(sourceDpi) ? Math.min(Math.max(Math.round(sourceDpi), 72), 1200) : DEFAULT_EXPORT_RENDER_DPI;
    let longestSidePts = 0;
    for (const pageSize of pageSizes) {
        longestSidePts = Math.max(longestSidePts, pageSize.widthPts, pageSize.heightPts);
    }

    if (longestSidePts <= 0) {
        return requestedDpi;
    }

    const dimensionLimitedDpi = Math.floor((IMAGE_EXPORT_MAX_RENDER_DIMENSION * PDF_POINTS_PER_INCH) / longestSidePts);
    let resolvedDpi = Math.max(1, Math.min(requestedDpi, dimensionLimitedDpi));
    while (resolvedDpi > 1 && Math.ceil((longestSidePts * resolvedDpi) / PDF_POINTS_PER_INCH) > IMAGE_EXPORT_MAX_RENDER_DIMENSION) {
        resolvedDpi -= 1;
    }
    return resolvedDpi;
}

export function assertExportRenderDimensionsWithinLimit(
    widthPx: number,
    heightPx: number,
    pageNumber?: number,
    maxDimensionPx = IMAGE_EXPORT_MAX_RENDER_DIMENSION,
    maxPixels = IMAGE_EXPORT_MAX_RENDER_PIXELS,
) {
    const pagePixels = widthPx * heightPx;
    if (
        !Number.isSafeInteger(widthPx) ||
        !Number.isSafeInteger(heightPx) ||
        widthPx < 1 ||
        heightPx < 1 ||
        !Number.isSafeInteger(pagePixels) ||
        widthPx > maxDimensionPx ||
        heightPx > maxDimensionPx ||
        pagePixels > maxPixels
    ) {
        const label = pageNumber === undefined ? 'Planned image export raster' : `Planned image export for page ${pageNumber}`;
        throw new RangeError(
            `${label} (${widthPx}x${heightPx}) exceeds the image export raster limit (${maxDimensionPx}px / ${maxPixels} pixels)`,
        );
    }
}

/** Match the browser canvas bounds without letting Poppler round DPI first. */
export function resolveExportRenderSize(size: IExportPageSize, dpi: number, rotated = false) {
    const width = Math.ceil((size.widthPts * dpi) / PDF_POINTS_PER_INCH);
    const height = Math.ceil((size.heightPts * dpi) / PDF_POINTS_PER_INCH);
    return rotated
        ? {
              width: height,
              height: width,
          }
        : {
              width,
              height,
          };
}
