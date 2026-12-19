import {
    assertBrowserDjvuDecodableDimensions,
    assertBrowserDjvuRasterDimensions,
    toBrowserDjvuDecodeError,
} from '@app/platform/browser-api/assertBrowserDjvuRasterDimensions';
import type { IDjvuWorker } from '@app/platform/browser-api/browserDjvuWorkerClient';
import { getDjvuWorkerPageSizes } from '@app/platform/browser-api/browserDjvuSource';
import {
    createDjvuImageData,
    encodeDjvuCanvas as canvasToImageBytes,
    encodeDjvuCanvasBlob,
    putDjvuImageDataOnCanvas,
    releaseDjvuCanvas as releaseCanvas,
    toOwnedArrayBuffer,
} from '@app/platform/browser-api/browserDjvuCanvas';
import { resolveDjvuEffectivePreviewDimensions, resolveDjvuPreviewCaps } from '@app/utils/djvuPreviewResolution';

export class DjvuCanceledError extends Error {
    constructor() {
        super('DjVu conversion canceled');
        this.name = 'DjvuCanceledError';
    }
}

export function throwIfDjvuCanceled(signal?: AbortSignal) {
    if (signal?.aborted) {
        throw new DjvuCanceledError();
    }
}

export interface IRenderedDjvuPage {
    bytes: Uint8Array;
    width: number;
    height: number;
    dpi: number;
}

async function requireDjvuPageSize(worker: IDjvuWorker, pageNumber: number, signal?: AbortSignal) {
    throwIfDjvuCanceled(signal);
    const pageSize = (await getDjvuWorkerPageSizes(worker))[pageNumber - 1];
    throwIfDjvuCanceled(signal);
    if (!pageSize) {
        throw new RangeError(`DjVu page ${pageNumber} is outside the document`);
    }
    return pageSize;
}

/**
 * Decodes one page as upright RGBA at full resolution (or a requested target
 * size when provided) using DjVu WASM's native scaler.
 */
export async function decodeDjvuPageImageData(
    worker: IDjvuWorker,
    pageNumber: number,
    signal?: AbortSignal,
    targetSize?: {
        width: number;
        height: number;
    },
) {
    const pageSize = await requireDjvuPageSize(worker, pageNumber, signal);
    const decodeWidth = targetSize?.width ?? pageSize.width;
    const decodeHeight = targetSize?.height ?? pageSize.height;
    const context = `DjVu page ${pageNumber}`;
    assertBrowserDjvuDecodableDimensions(decodeWidth, decodeHeight, context);
    try {
        const rendered = await worker.renderPage(pageNumber, {
            mode: 'color',
            pixelFormat: 'rgba',
            ...(targetSize
                ? {
                      targetWidth: targetSize.width,
                      targetHeight: targetSize.height,
                  }
                : {}),
        });
        throwIfDjvuCanceled(signal);
        return createDjvuImageData(rendered.bytes, rendered.width, rendered.height);
    } catch (error) {
        if (error instanceof DjvuCanceledError) {
            throw error;
        }
        throw toBrowserDjvuDecodeError(error, decodeWidth, decodeHeight, context);
    }
}

export async function renderDjvuPage(
    worker: IDjvuWorker,
    pageNumber: number,
    pageDpi: number,
    subsample: number,
    jpegQuality: number,
    signal?: AbortSignal,
): Promise<IRenderedDjvuPage> {
    const pageSize = await requireDjvuPageSize(worker, pageNumber, signal);
    const effectiveSubsample = Math.max(1, subsample);
    const targetWidth = Math.max(1, Math.round(pageSize.width / effectiveSubsample));
    const targetHeight = Math.max(1, Math.round(pageSize.height / effectiveSubsample));
    assertBrowserDjvuRasterDimensions(targetWidth, targetHeight, `DjVu page ${pageNumber} output`);
    const dpi = Math.max(1, Math.round(pageDpi / effectiveSubsample));
    let jpeg;
    try {
        jpeg = await worker.renderPageJpeg(pageNumber, targetWidth, targetHeight, jpegQuality);
    } catch (error) {
        throw toBrowserDjvuDecodeError(error, targetWidth, targetHeight, `DjVu page ${pageNumber}`);
    }
    throwIfDjvuCanceled(signal);
    if (jpeg) {
        return { ...jpeg, dpi };
    }
    const imageData = await decodeDjvuPageImageData(worker, pageNumber, signal, {
        width: targetWidth,
        height: targetHeight,
    });
    assertBrowserDjvuRasterDimensions(imageData.width, imageData.height, `DjVu page ${pageNumber} output`);
    const canvas = putDjvuImageDataOnCanvas(imageData);
    try {
        const bytes = await canvasToImageBytes(canvas, 'image/jpeg', jpegQuality);
        throwIfDjvuCanceled(signal);
        return {
            bytes,
            width: imageData.width,
            height: imageData.height,
            dpi,
        };
    } finally {
        releaseCanvas(canvas);
    }
}

const DJVU_INTERACTIVE_PREVIEW_WEBP_QUALITY = 0.92;

/**
 * Renders a page for display at `targetWidth` (and optional `targetHeight`),
 * never larger than the native page, decoding directly at the target dimensions
 * in DjVu WASM. Prefers worker-side encoding when OffscreenCanvas is available
 * so main-thread scrolling never stalls on image compression, and releases raw
 * buffers before returning the encoded blob.
 */
export async function renderDjvuPagePreviewBlob(
    worker: IDjvuWorker,
    pageNumber: number,
    targetWidth: number,
    signal?: AbortSignal,
    targetHeight?: number,
    mimeType: 'image/webp' | 'image/png' = 'image/webp',
) {
    const pageSize = await requireDjvuPageSize(worker, pageNumber, signal);
    const caps = resolveDjvuPreviewCaps();
    const effective = resolveDjvuEffectivePreviewDimensions({
        pageSize,
        requestedWidthPx: targetWidth,
        maxOutputPixels: caps.maxOutputPixels,
        maxDimension: caps.maxDimension,
    });
    const width = effective.width;
    const height =
        targetHeight !== undefined && Number.isFinite(targetHeight) && targetHeight >= 1
            ? Math.min(effective.height, Math.floor(targetHeight))
            : effective.height;
    assertBrowserDjvuRasterDimensions(width, height, `DjVu page ${pageNumber} preview`);
    const quality = mimeType === 'image/webp' ? DJVU_INTERACTIVE_PREVIEW_WEBP_QUALITY : undefined;
    if (typeof worker.renderPagePreview === 'function') {
        let encoded;
        try {
            encoded = await worker.renderPagePreview(pageNumber, width, height, mimeType, quality);
        } catch (error) {
            throw toBrowserDjvuDecodeError(error, width, height, `DjVu page ${pageNumber}`);
        }
        throwIfDjvuCanceled(signal);
        if (encoded) {
            assertBrowserDjvuRasterDimensions(encoded.width, encoded.height, `DjVu page ${pageNumber} preview`);
            return {
                blob: new Blob([toOwnedArrayBuffer(encoded.bytes)], { type: encoded.mimeType || mimeType }),
                width: encoded.width,
                height: encoded.height,
            };
        }
    }
    let imageData: ImageData | null = await decodeDjvuPageImageData(worker, pageNumber, signal, {
        width,
        height,
    });
    const decodedWidth = imageData.width;
    const decodedHeight = imageData.height;
    assertBrowserDjvuRasterDimensions(decodedWidth, decodedHeight, `DjVu page ${pageNumber} preview`);
    const canvas = putDjvuImageDataOnCanvas(imageData);
    imageData = null;
    try {
        const blob = await encodeDjvuCanvasBlob(canvas, mimeType, quality);
        throwIfDjvuCanceled(signal);
        return {
            blob,
            width: decodedWidth,
            height: decodedHeight,
        };
    } finally {
        releaseCanvas(canvas);
    }
}

/**
 * Renders a page for display at `targetWidth` (and optional `targetHeight`),
 * never larger than the native page, decoding directly at the target dimensions
 * in DjVu WASM.
 */
export async function renderDjvuPagePreviewPng(
    worker: IDjvuWorker,
    pageNumber: number,
    targetWidth: number,
    signal?: AbortSignal,
    targetHeight?: number,
) {
    const preview = await renderDjvuPagePreviewBlob(worker, pageNumber, targetWidth, signal, targetHeight, 'image/png');
    const bytes = new Uint8Array(await preview.blob.arrayBuffer());
    throwIfDjvuCanceled(signal);
    return {
        bytes,
        width: preview.width,
        height: preview.height,
    };
}
