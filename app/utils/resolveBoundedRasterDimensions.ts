export const DEFAULT_MAX_RASTER_DIMENSION = 16_384;

export interface IBoundedRasterDimensions {
    readonly width: number;
    readonly height: number;
    readonly pixels: number;
    readonly requestedWidth: number;
    readonly requestedHeight: number;
    readonly requestedPixels: number;
    readonly scale: number;
    readonly wasClamped: boolean;
}

export function resolveBoundedRasterDimensions(options: {
    width: number;
    height: number;
    maxPixels: number;
    maxDimension?: number | undefined;
}): IBoundedRasterDimensions {
    const maxDimension =
        typeof options.maxDimension === 'number' && Number.isFinite(options.maxDimension) && options.maxDimension > 0
            ? Math.max(1, Math.floor(options.maxDimension))
            : DEFAULT_MAX_RASTER_DIMENSION;
    const maxPixels = options.maxPixels;
    const requestedWidth = Math.max(1, Math.round(options.width));
    const requestedHeight = Math.max(1, Math.round(options.height));
    const requestedPixels = requestedWidth * requestedHeight;
    // Bound the unrounded shape so capped dimensions stay equal across zooms.
    const scale = Math.min(
        1,
        Math.sqrt(maxPixels / (options.width * options.height)),
        maxDimension / options.width,
        maxDimension / options.height,
    );
    let width = Math.max(1, Math.min(maxDimension, Math.round(options.width * scale)));
    let height = Math.max(1, Math.min(maxDimension, Math.round(options.height * scale)));
    // Correct rounding on the longer axis to retain the strict area budget.
    if (width * height > maxPixels) {
        if (height >= width) {
            height = Math.max(1, Math.floor(maxPixels / width));
        } else {
            width = Math.max(1, Math.floor(maxPixels / height));
        }
    }
    const pixels = width * height;
    const wasClamped = scale < 1 || pixels < requestedPixels || width < requestedWidth || height < requestedHeight;
    return {
        width,
        height,
        pixels,
        requestedWidth,
        requestedHeight,
        requestedPixels,
        scale,
        wasClamped,
    };
}
