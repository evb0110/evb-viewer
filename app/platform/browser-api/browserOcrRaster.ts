const DEFAULT_MAX_RASTER_PIXELS = 40_000_000;

export class BrowserOcrRasterTooLargeError extends Error {
    public constructor(width: number, height: number, maxPixels = DEFAULT_MAX_RASTER_PIXELS) {
        super(`The page renders to ${width} x ${height} pixels, above the limit of ${maxPixels} pixels`);
        this.name = 'BrowserOcrRasterTooLargeError';
    }
}
