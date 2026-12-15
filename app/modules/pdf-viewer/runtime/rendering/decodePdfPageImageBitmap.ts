import type {
    IPdfPageImageBitmapWorkerRequest,
    IPdfPageImageBitmapWorkerResponse,
    TPdfStencilTintMode,
} from '@app/modules/pdf-viewer/runtime/rendering/pdfPageImageBitmap.worker';

export type TPdfStencilBitmapRgb = 'white' | 'black';

const stencilBitmapRgb = new WeakMap<ImageBitmap, TPdfStencilBitmapRgb>();

interface IPendingDecode {
    resolve: (bitmap: ImageBitmap) => void;
    reject: (error: Error) => void;
}

let worker: Worker | null = null;
let workerFailed = false;
let nextRequestId = 1;
const pending = new Map<number, IPendingDecode>();

function failAllPending(error: Error) {
    const entries = [...pending.values()];
    pending.clear();
    for (const entry of entries) {
        entry.reject(error);
    }
}

function getWorker(): Worker | null {
    if (workerFailed || typeof Worker === 'undefined' || typeof ImageData === 'undefined' || typeof createImageBitmap !== 'function') {
        return null;
    }
    if (worker) {
        return worker;
    }
    try {
        const created = new Worker(new URL('./pdfPageImageBitmap.worker.ts', import.meta.url), { type: 'module' });
        created.onmessage = (event: MessageEvent<IPdfPageImageBitmapWorkerResponse>) => {
            const { id, bitmap, error } = event.data;
            const entry = pending.get(id);
            pending.delete(id);
            if (!entry) {
                bitmap?.close();
                return;
            }
            if (bitmap) {
                entry.resolve(bitmap);
                return;
            }
            entry.reject(new Error(error ?? 'Failed to decode PDF page image bitmap'));
        };
        created.onerror = (event) => {
            workerFailed = true;
            worker = null;
            created.terminate();
            failAllPending(new Error(event.message || 'PDF page image bitmap worker failed'));
        };
        worker = created;
        return created;
    } catch {
        workerFailed = true;
        return null;
    }
}

export function getStencilBitmapRgb(bitmap: ImageBitmap | OffscreenCanvas): TPdfStencilBitmapRgb | undefined {
    return typeof ImageBitmap !== 'undefined' && bitmap instanceof ImageBitmap ? stencilBitmapRgb.get(bitmap) : undefined;
}

/**
 * Decodes raw RGBA8 PDF image bytes into an `ImageBitmap`, running on a
 * dedicated worker thread when available so large scans do not stall the UI
 * thread. Native stencil masks arrive as `[255, 255, 255, alpha]`; leaving them
 * white or zeroing RGB to black in the worker lets `paintPdfPageImage` draw
 * matching opaque white/black stencils directly without allocating a full-size
 * OffscreenCanvas tint buffer on the main thread.
 */
export async function decodePdfPageImageBitmap(
    pixels: Uint8Array,
    width: number,
    height: number,
    stencilRgb?: TPdfStencilBitmapRgb,
): Promise<ImageBitmap> {
    if (!(pixels.buffer instanceof ArrayBuffer)) {
        throw new Error('PDF page image pixels must be backed by an ArrayBuffer');
    }
    const activeWorker = getWorker();
    if (!activeWorker) {
        const rgba = new Uint8ClampedArray(pixels.buffer, pixels.byteOffset, pixels.byteLength);
        return createImageBitmap(new ImageData(rgba, width, height));
    }

    const ownsFullBuffer = pixels.byteOffset === 0 && pixels.byteLength === pixels.buffer.byteLength;
    const buffer = ownsFullBuffer ? pixels.buffer : pixels.slice().buffer;
    const byteOffset = ownsFullBuffer ? pixels.byteOffset : 0;
    const byteLength = pixels.byteLength;
    const tintMode: TPdfStencilTintMode = stencilRgb === 'black' ? 'black' : 'none';
    const id = nextRequestId;
    nextRequestId += 1;

    const { promise, resolve, reject } = Promise.withResolvers<ImageBitmap>();
    pending.set(id, { resolve, reject });
    try {
        activeWorker.postMessage(
            {
                id,
                buffer,
                byteOffset,
                byteLength,
                width,
                height,
                tintMode,
            } satisfies IPdfPageImageBitmapWorkerRequest,
            [buffer],
        );
    } catch {
        pending.delete(id);
        const rgba = new Uint8ClampedArray(buffer, byteOffset, byteLength);
        return createImageBitmap(new ImageData(rgba, width, height));
    }
    const bitmap = await promise;
    if (stencilRgb) {
        stencilBitmapRgb.set(bitmap, stencilRgb);
    }
    return bitmap;
}
