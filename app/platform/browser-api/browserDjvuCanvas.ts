export type TDjvuCanvas = OffscreenCanvas | HTMLCanvasElement;

export class DjvuCanvasAllocationError extends Error {
    constructor(message: string, options?: { cause?: unknown }) {
        super(message, options);
        this.name = 'DjvuCanvasAllocationError';
    }
}

function isRecoverableCanvasEncodeError(error: unknown): boolean {
    if (error instanceof DjvuCanvasAllocationError) {
        return true;
    }
    if (typeof error === 'object' && error !== null && 'name' in error) {
        const name = String((error as { name?: unknown }).name ?? '');
        if (name === 'EncodingError' || name === 'InvalidStateError' || name === 'RangeError' || name === 'QuotaExceededError') {
            return true;
        }
    }
    return false;
}

export function createDjvuCanvas(width: number, height: number) {
    if (typeof OffscreenCanvas !== 'undefined') {
        return new OffscreenCanvas(width, height);
    }
    if (typeof document === 'undefined') {
        throw new Error('Canvas is unavailable in the current runtime');
    }
    const canvas = document.createElement('canvas');
    canvas.width = width;
    canvas.height = height;
    return canvas;
}

export function getDjvuCanvas2dContext(canvas: TDjvuCanvas): OffscreenCanvasRenderingContext2D | CanvasRenderingContext2D | null {
    if (typeof HTMLCanvasElement !== 'undefined' && canvas instanceof HTMLCanvasElement) {
        return canvas.getContext('2d');
    }
    // An HTMLCanvasElement cannot exist in a runtime whose constructor is undefined,
    // so the remaining case is always OffscreenCanvas.
    return (canvas as OffscreenCanvas).getContext('2d');
}

export function toOwnedArrayBuffer(bytes: Uint8Array) {
    if (bytes.buffer instanceof ArrayBuffer && bytes.byteOffset === 0 && bytes.byteLength === bytes.buffer.byteLength) {
        return bytes.buffer;
    }
    return bytes.slice().buffer;
}

export type TDjvuCanvasMimeType = 'image/jpeg' | 'image/png' | 'image/webp';

export async function encodeDjvuCanvasBlob(canvas: TDjvuCanvas, type: TDjvuCanvasMimeType, quality?: number): Promise<Blob> {
    if (typeof OffscreenCanvas !== 'undefined' && canvas instanceof OffscreenCanvas) {
        const encodeOptions: ImageEncodeOptions = { type };
        if (quality !== undefined) {
            encodeOptions.quality = quality;
        }
        try {
            return await canvas.convertToBlob(encodeOptions);
        } catch (error) {
            if (isRecoverableCanvasEncodeError(error)) {
                throw new DjvuCanvasAllocationError(`Failed to encode canvas as ${type}`, { cause: error });
            }
            throw error;
        }
    }
    return new Promise<Blob>((resolve, reject) => {
        (canvas as HTMLCanvasElement).toBlob(
            (nextBlob: Blob | null) => {
                if (!nextBlob) {
                    reject(new DjvuCanvasAllocationError(`Failed to encode canvas as ${type}`));
                    return;
                }
                resolve(nextBlob);
            },
            type,
            quality,
        );
    });
}

export async function encodeDjvuCanvas(canvas: TDjvuCanvas, type: TDjvuCanvasMimeType, quality?: number) {
    const blob = await encodeDjvuCanvasBlob(canvas, type, quality);
    return new Uint8Array(await blob.arrayBuffer());
}

export function releaseDjvuCanvas(canvas: TDjvuCanvas) {
    canvas.width = 0;
    canvas.height = 0;
}

export function createDjvuImageData(rgba: Uint8Array, width: number, height: number) {
    const clamped: Uint8ClampedArray<ArrayBuffer> =
        rgba.buffer instanceof ArrayBuffer
            ? new Uint8ClampedArray(rgba.buffer, rgba.byteOffset, rgba.byteLength)
            : new Uint8ClampedArray(rgba);
    return new ImageData(clamped, width, height);
}

export function putDjvuImageDataOnCanvas(imageData: ImageData) {
    const canvas = createDjvuCanvas(imageData.width, imageData.height);
    try {
        const canvasContext = getDjvuCanvas2dContext(canvas);
        if (!canvasContext) {
            throw new DjvuCanvasAllocationError('Canvas 2D context is unavailable');
        }
        canvasContext.putImageData(imageData, 0, 0);
        return canvas;
    } catch (error) {
        releaseDjvuCanvas(canvas);
        throw error;
    }
}

// Static conservative browser canvas bounds (Chrome 128+, Firefox, desktop Safari)
// so admission never allocates or reads back a full-size probe canvas before decode.
export const MAX_BROWSER_DJVU_CANVAS_PIXELS = 268_435_456;
export const MAX_BROWSER_DJVU_CANVAS_EDGE = 65_535;
// Firefox caps each 2D canvas axis at 32,767 (`gfx.canvas.max-size`).
export const MAX_FIREFOX_DJVU_CANVAS_EDGE = 32_767;
// iOS/iPadOS WebKit caps 2D canvas backing stores at 8,192^2 pixels (CanvasBase.cpp).
export const MAX_IOS_WEBKIT_DJVU_CANVAS_PIXELS = 67_108_864;
export const MAX_IOS_WEBKIT_DJVU_CANVAS_EDGE = 16_384;
// Tiles of a raster larger than one 4,096 px tile; each is drawn scaled.
const DJVU_TILE_EDGE = 4096;
// Each tile is drawn with this much of its neighbours, so smoothing at a tile
// edge samples real pixels instead of the transparent canvas border.
const DJVU_TILE_OVERLAP = 2;

function readCanvasRuntimeUserAgent(options?: { userAgent?: string }): string {
    return options?.userAgent ?? (typeof navigator !== 'undefined' && typeof navigator.userAgent === 'string' ? navigator.userAgent : '');
}

function isIosWebKitCanvasRuntime(options?: { userAgent?: string; maxTouchPoints?: number }): boolean {
    const userAgent = readCanvasRuntimeUserAgent(options);
    if (!userAgent) {
        return false;
    }
    if (/iPhone|iPad|iPod/u.test(userAgent)) {
        return true;
    }
    const maxTouchPoints =
        options?.maxTouchPoints ??
        (typeof navigator !== 'undefined' && typeof navigator.maxTouchPoints === 'number' ? navigator.maxTouchPoints : 0);
    return /Macintosh/u.test(userAgent) && maxTouchPoints > 1;
}

function isFirefoxCanvasRuntime(options?: { userAgent?: string }): boolean {
    const userAgent = readCanvasRuntimeUserAgent(options);
    return /Firefox\//u.test(userAgent) && !/Seamonkey\//u.test(userAgent);
}

/**
 * Whether `width x height` fits within supported browser canvas bounds without
 * allocating or reading back a probe canvas.
 */
export function canAllocateDjvuCanvas(width: number, height: number, options?: { userAgent?: string; maxTouchPoints?: number }) {
    const iosWebKit = isIosWebKitCanvasRuntime(options);
    const maxEdge = iosWebKit
        ? MAX_IOS_WEBKIT_DJVU_CANVAS_EDGE
        : isFirefoxCanvasRuntime(options)
          ? MAX_FIREFOX_DJVU_CANVAS_EDGE
          : MAX_BROWSER_DJVU_CANVAS_EDGE;
    const maxPixels = iosWebKit ? MAX_IOS_WEBKIT_DJVU_CANVAS_PIXELS : MAX_BROWSER_DJVU_CANVAS_PIXELS;
    return (
        Number.isSafeInteger(width) &&
        Number.isSafeInteger(height) &&
        width > 0 &&
        height > 0 &&
        width <= maxEdge &&
        height <= maxEdge &&
        width * height <= maxPixels
    );
}

/**
 * Draws a decoded page scaled onto `context`. A page within one tile is drawn
 * through a single canvas; a larger one is drawn tile by tile so scaling never
 * allocates an oversized intermediate source canvas.
 */
export function drawDjvuImageDataScaled(
    context: OffscreenCanvasRenderingContext2D | CanvasRenderingContext2D,
    imageData: ImageData,
    targetWidth: number,
    targetHeight: number,
) {
    const scaleX = targetWidth / imageData.width;
    const scaleY = targetHeight / imageData.height;
    context.imageSmoothingEnabled = true;
    context.imageSmoothingQuality = 'high';
    if (imageData.width <= DJVU_TILE_EDGE && imageData.height <= DJVU_TILE_EDGE) {
        const source = createDjvuCanvas(imageData.width, imageData.height);
        try {
            const sourceContext = getDjvuCanvas2dContext(source);
            if (!sourceContext) {
                throw new DjvuCanvasAllocationError('Canvas 2D context is unavailable');
            }
            sourceContext.putImageData(imageData, 0, 0);
            context.drawImage(source, 0, 0, targetWidth, targetHeight);
        } finally {
            releaseDjvuCanvas(source);
        }
        return;
    }

    const tile = createDjvuCanvas(1, 1);
    try {
        const tileContext = getDjvuCanvas2dContext(tile);
        if (!tileContext) {
            throw new DjvuCanvasAllocationError('Canvas 2D context is unavailable');
        }
        for (let y = 0; y < imageData.height; y += DJVU_TILE_EDGE) {
            for (let x = 0; x < imageData.width; x += DJVU_TILE_EDGE) {
                // Each tile paints only its interior, on whole target pixels, so
                // neighbouring tiles neither leave a seam nor stack. Its source
                // covers that clip plus the overlap, and the tile holds exactly
                // those pixels, so resampling never reads an empty margin.
                const left = Math.round(x * scaleX);
                const top = Math.round(y * scaleY);
                const right = Math.round(Math.min(imageData.width, x + DJVU_TILE_EDGE) * scaleX);
                const bottom = Math.round(Math.min(imageData.height, y + DJVU_TILE_EDGE) * scaleY);
                const sourceX = Math.max(0, Math.floor(left / scaleX) - DJVU_TILE_OVERLAP);
                const sourceY = Math.max(0, Math.floor(top / scaleY) - DJVU_TILE_OVERLAP);
                const sourceWidth = Math.min(imageData.width, Math.ceil(right / scaleX) + DJVU_TILE_OVERLAP) - sourceX;
                const sourceHeight = Math.min(imageData.height, Math.ceil(bottom / scaleY) + DJVU_TILE_OVERLAP) - sourceY;
                tile.width = sourceWidth;
                tile.height = sourceHeight;
                tileContext.putImageData(imageData, -sourceX, -sourceY, sourceX, sourceY, sourceWidth, sourceHeight);
                context.save();
                context.beginPath();
                context.rect(left, top, right - left, bottom - top);
                context.clip();
                context.drawImage(tile, sourceX * scaleX, sourceY * scaleY, sourceWidth * scaleX, sourceHeight * scaleY);
                context.restore();
            }
        }
    } finally {
        releaseDjvuCanvas(tile);
    }
}
