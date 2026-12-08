import type {IPdfPage, IPdfViewport, TPdfPageRenderOptions} from '@app/types/pdfDocument';
import {yieldToBrowser} from '@app/utils/yieldToBrowser';
import {createPpmRaster, writePpmTile} from '@ocr-core/ppmRaster';
import {BROWSER_PDF_RENDER_TILE_PX as RENDER_TILE_PX, type IBrowserPdfRasterTiles} from '@contracts/browserPdfRaster';
import {PDF_POINTS_PER_INCH} from '@pdf-core/imageExportResolution';
import {normalizePdfPageRotation, normalizePdfUserUnit, resolvePdfRasterDimensions} from '@pdf-core/popplerPageGeometry';

export interface IBrowserPdfRasterTileInfo {
    tileIndex: number;
    left: number;
    top: number;
    tileWidth: number;
    tileHeight: number;
    width: number;
    height: number;
}

export interface IStreamBrowserPdfRasterTilesOptions {
    annotationMode: number;
    intent?: 'display' | 'print';
    /** Optional frozen optional-content configuration passed to every tile render. */
    optionalContentConfigPromise?: TPdfPageRenderOptions['optionalContentConfigPromise'];
    maxPixels: number;
    maxDimensionPx: number;
    /** Maximum tile edge in pixels; defaults to `BROWSER_PDF_RENDER_TILE_PX` (4096). */
    tileSizePx?: number;
    /** Output channels used for safe-integer byte-length bounds; defaults to 3 (RGB). */
    channels?: 1 | 3;
    /** Hint for the 2D canvas readback path; defaults to true. */
    willReadFrequently?: boolean;
    /** The rectangle of the full viewport raster to paint; all of it by default. */
    region?: {
        x: number;
        y: number;
        width: number;
        height: number;
    };
    tooLarge: (width: number, height: number) => Error;
    onTile: (tile: IBrowserPdfRasterTileInfo, canvas: HTMLCanvasElement, context: CanvasRenderingContext2D) => Promise<void> | void;
}

export interface IBrowserPdfRasterOptions {
    annotationMode: number;
    intent?: 'display' | 'print';
    /** Optional frozen optional-content configuration passed to every tile render. */
    optionalContentConfigPromise?: TPdfPageRenderOptions['optionalContentConfigPromise'];
    maxPixels: number;
    maxDimensionPx: number;
    /** The rectangle of the full viewport raster to paint; all of it by default. */
    region?: {
        x: number;
        y: number;
        width: number;
        height: number;
    };
    tooLarge: (width: number, height: number) => Error;
    /**
     * Assemble a Netpbm image on this thread instead of transferring tiles, as
     * Optimize hands desktop's image combiner: gray (P5) or RGB (P6).
     */
    netpbm?: 'gray' | 'rgb';
}

/**
 * A page rendered on white, as painted tiles for the consuming worker to read
 * back, or as an assembled binary PPM where tiles cannot be transferred.
 */
export interface IBrowserPdfRaster {
    image: IBrowserPdfRasterTiles | Uint8Array;
}

/** A page box painted at a resolution: the viewport, and where the box lies in it. */
export interface IBrowserPdfBoxRaster {
    viewport: IPdfViewport;
    x: number;
    y: number;
    width: number;
    height: number;
}

/**
 * A page box in PDF user space at physical `dpi`, under the page's rotation and
 * `/UserUnit`: the physical raster Poppler renders with effective DPI `dpi * userUnit`.
 * PDF.js applies `/UserUnit` inside `getViewport({scale: dpi / 72, rotation})`, and the
 * optional detail `region` is translated relative to the chosen box origin.
 */
export function createBrowserPdfBoxRaster(
    page: IPdfPage,
    box: {
        xPoints: number;
        yPoints: number;
        widthPoints: number;
        heightPoints: number;
        userUnit?: number;
        rotation?: number;
    },
    dpi: number,
    region?: {
        x: number;
        y: number;
        width: number;
        height: number;
    },
): IBrowserPdfBoxRaster {
    const viewportOptions =
        box.rotation === undefined
            ? {scale: dpi / PDF_POINTS_PER_INCH}
            : {scale: dpi / PDF_POINTS_PER_INCH, rotation: normalizePdfPageRotation(box.rotation)};
    const viewport = page.getViewport(viewportOptions);
    const userUnit = normalizePdfUserUnit(box.userUnit ?? viewport.userUnit);
    const corners = [
        [box.xPoints, box.yPoints],
        [box.xPoints + box.widthPoints, box.yPoints + box.heightPoints],
    ].map(([x, y]) => viewport.convertToViewportPoint(x!, y!));
    const xs = corners.map((point) => point[0]!);
    const ys = corners.map((point) => point[1]!);
    const originX = Math.round(Math.min(...xs));
    const originY = Math.round(Math.min(...ys));
    if (region !== undefined) {
        return {
            viewport,
            x: originX + region.x,
            y: originY + region.y,
            width: region.width,
            height: region.height,
        };
    }
    const {widthPx, heightPx} = resolvePdfRasterDimensions(
        {
            widthPoints: box.widthPoints,
            heightPoints: box.heightPoints,
            rotation: viewport.rotation,
            userUnit,
        },
        dpi,
    );
    return {
        viewport,
        x: originX,
        y: originY,
        width: widthPx,
        height: heightPx,
    };
}

/**
 * Shared row-major tiled paint loop on white using one reusable canvas.
 * Awaits `options.onTile` after each tile so streaming sinks can enforce
 * one-outstanding-tile backpressure without retaining full-page pixel buffers.
 */
export async function streamBrowserPdfRasterTiles(
    page: IPdfPage,
    viewport: IPdfViewport,
    signal: AbortSignal,
    options: IStreamBrowserPdfRasterTilesOptions,
): Promise<{width: number; height: number; tileCount: number}> {
    const region = options.region ?? {
        x: 0,
        y: 0,
        width: Math.max(1, Math.ceil(viewport.width)),
        height: Math.max(1, Math.ceil(viewport.height)),
    };
    const {width, height} = region;
    const channels = options.channels ?? 3;
    const tileSizePx = options.tileSizePx ?? RENDER_TILE_PX;
    if (!Number.isSafeInteger(tileSizePx) || tileSizePx < 1 || tileSizePx > RENDER_TILE_PX) {
        throw new RangeError(`Invalid raster tile size: ${tileSizePx}`);
    }
    if (
        !Number.isSafeInteger(width) ||
        !Number.isSafeInteger(height) ||
        width < 1 ||
        height < 1 ||
        width > options.maxDimensionPx ||
        height > options.maxDimensionPx ||
        width * height > options.maxPixels ||
        !Number.isSafeInteger(width * height * channels + 64)
    ) {
        throw options.tooLarge(width, height);
    }
    const canvas = document.createElement('canvas');
    let tileIndex = 0;
    try {
        for (let top = 0; top < height; top += tileSizePx) {
            for (let left = 0; left < width; left += tileSizePx) {
                signal.throwIfAborted();
                const tileWidth = Math.min(tileSizePx, width - left);
                const tileHeight = Math.min(tileSizePx, height - top);
                canvas.width = tileWidth;
                canvas.height = tileHeight;
                const context = canvas.getContext('2d', {willReadFrequently: options.willReadFrequently ?? true});
                if (!context) {
                    throw new Error('Canvas 2D context is unavailable');
                }
                const task = page.render({
                    canvas,
                    canvasContext: context,
                    // A raster for an engine does not paint the screen. Hidden
                    // tabs receive no animation frames.
                    useRequestAnimationFrame: false,
                    viewport,
                    transform: [1, 0, 0, 1, -(region.x + left), -(region.y + top)],
                    background: 'rgb(255,255,255)',
                    annotationMode: options.annotationMode,
                    ...(options.intent === undefined ? {} : {intent: options.intent}),
                    ...(options.optionalContentConfigPromise === undefined
                        ? {}
                        : {optionalContentConfigPromise: options.optionalContentConfigPromise}),
                });
                task.onContinue = (continueRender: () => void) => {
                    void yieldToBrowser().then(continueRender);
                };
                const cancel = () => task.cancel();
                signal.addEventListener('abort', cancel, {once: true});
                try {
                    await task.promise;
                } catch (error) {
                    // A render the signal canceled ends with the signal's reason, not PDF.js's.
                    signal.throwIfAborted();
                    throw error;
                } finally {
                    signal.removeEventListener('abort', cancel);
                }
                signal.throwIfAborted();
                await options.onTile(
                    {
                        tileIndex,
                        left,
                        top,
                        tileWidth,
                        tileHeight,
                        width,
                        height,
                    },
                    canvas,
                    context,
                );
                tileIndex += 1;
            }
        }
        signal.throwIfAborted();
    } finally {
        canvas.width = 0;
        canvas.height = 0;
    }
    return {
        width,
        height,
        tileCount: tileIndex,
    };
}

/**
 * Paints a viewport of the page, or a region of it, on white. Large rasters
 * render in tiles, which keeps each canvas under the browser's canvas limits;
 * the consuming worker assembles them into one raster. A canceled render
 * cancels the PDF.js task and closes every tile it painted.
 */
export async function renderBrowserPdfRaster(
    page: IPdfPage,
    viewport: IPdfViewport,
    signal: AbortSignal,
    options: IBrowserPdfRasterOptions,
): Promise<IBrowserPdfRaster> {
    const region = options.region ?? {
        x: 0,
        y: 0,
        width: Math.max(1, Math.ceil(viewport.width)),
        height: Math.max(1, Math.ceil(viewport.height)),
    };
    const {width, height} = region;
    const channels = options.netpbm === 'gray' ? 1 : 3;
    const transfer = !options.netpbm && typeof OffscreenCanvas !== 'undefined' && typeof createImageBitmap === 'function';
    const rasterState: {ppm: ReturnType<typeof createPpmRaster> | null} = {ppm: null};
    const tiles: ImageBitmap[] = [];
    try {
        await streamBrowserPdfRasterTiles(page, viewport, signal, {
            annotationMode: options.annotationMode,
            ...(options.intent === undefined ? {} : {intent: options.intent}),
            ...(options.optionalContentConfigPromise === undefined
                ? {}
                : {optionalContentConfigPromise: options.optionalContentConfigPromise}),
            maxPixels: options.maxPixels,
            maxDimensionPx: options.maxDimensionPx,
            channels,
            willReadFrequently: !transfer,
            region,
            tooLarge: options.tooLarge,
            onTile: async (tile, canvas, context) => {
                if (transfer) {
                    tiles.push(await createImageBitmap(canvas));
                    return;
                }
                rasterState.ppm ??= createPpmRaster(width, height, channels);
                writePpmTile(
                    rasterState.ppm,
                    width,
                    context.getImageData(0, 0, tile.tileWidth, tile.tileHeight).data,
                    tile.left,
                    tile.top,
                    tile.tileWidth,
                    tile.tileHeight,
                );
            },
        });
    } catch (error) {
        tiles.forEach((tile) => tile.close());
        throw error;
    }
    return {
        image: rasterState.ppm?.image ?? {
            width,
            height,
            tiles,
        },
    };
}
