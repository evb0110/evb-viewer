import { PdfEngineError, awaitWithAbort } from './errors';
import { PDF_PAGE_IMAGE_MAX_PIXELS, type TPdfPageImageResult, type TPdfPageTileRequest } from './schemas';
import type {
    IPdfNativeAnnotationAppearance,
    IPdfRenderTask,
    IPdfRenderToRgbaOptions,
    IPdfRgbaImage,
    TPdfMatrix,
    TPdfPageRenderOptions,
} from './types';

export type TPdfTileReader = (request: TPdfPageTileRequest, signal: AbortSignal, multiRegion?: boolean) => Promise<TPdfPageImageResult>;

type TEdits = NonNullable<TPdfPageTileRequest['edits']>;

function toMatrix(values: readonly number[], label: string): TPdfMatrix {
    if (values.length !== 6) {
        throw new RangeError(`${label} must have 6 numeric elements`);
    }
    const [a, b, c, d, e, f] = values;
    if (
        a === undefined ||
        b === undefined ||
        c === undefined ||
        d === undefined ||
        e === undefined ||
        f === undefined ||
        !Number.isFinite(a) ||
        !Number.isFinite(b) ||
        !Number.isFinite(c) ||
        !Number.isFinite(d) ||
        !Number.isFinite(e) ||
        !Number.isFinite(f)
    ) {
        throw new RangeError(`${label} must contain 6 finite numbers`);
    }
    return [a, b, c, d, e, f];
}

function concatMatrix(left: TPdfMatrix, right: TPdfMatrix): TPdfMatrix {
    const [a, b, c, d, e, f] = left;
    const [u, v, w, x, y, z] = right;
    return [a * u + c * v, b * u + d * v, a * w + c * x, b * w + d * x, a * y + c * z + e, b * y + d * z + f];
}

const encodedDocuments = new WeakMap<Uint8Array, string>();

function encodeDocumentBase64(bytes: Uint8Array): string {
    const cached = encodedDocuments.get(bytes);
    if (cached !== undefined) {
        return cached;
    }
    let encoded = '';
    const chunk = 24 * 1024;
    for (let start = 0; start < bytes.length; start += chunk) {
        encoded += btoa(String.fromCharCode(...bytes.subarray(start, start + chunk)));
    }
    encodedDocuments.set(bytes, encoded);
    return encoded;
}

function captureEdits(plan: IPdfNativeAnnotationAppearance | null | undefined): TEdits | undefined {
    if (!plan?.annotations.length) {
        return undefined;
    }
    const pdfs = plan.pdf instanceof Uint8Array ? [plan.pdf] : (plan.pdf ?? []);
    return {
        documents: pdfs.map(encodeDocumentBase64),
        entries: plan.annotations.map((entry) =>
            'appearanceIndex' in entry ? { ...entry, appearanceDocument: entry.appearanceDocument ?? 0 } : { ...entry },
        ),
    };
}

/**
 * Renders one PDF page into a 2D Canvas or headless `rasterTarget` by dividing
 * oversized outputs into bounded regions while translating the PDF-to-device
 * transform for each region.
 */
export function renderPdfPageTiles(
    pageNumber: number,
    options: TPdfPageRenderOptions,
    read: TPdfTileReader,
    lifetime: AbortSignal,
): IPdfRenderTask {
    const cancelled = new AbortController();
    const signal = AbortSignal.any([lifetime, cancelled.signal]);
    const hiddenAnnotationIds = options.hiddenAnnotationIds ? Array.from(options.hiddenAnnotationIds) : undefined;
    const intent = options.annotationMode === 0 ? 'none' : options.intent === 'print' ? 'print' : 'display';
    const { box, layerPolicy, rasterTarget } = options;
    const layerIntent = intent === 'none' && options.intent === 'print' ? 'print' : undefined;
    const viewportMatrix = toMatrix(options.viewport.transform, 'viewport.transform');
    const matrix = options.transform ? concatMatrix(toMatrix(options.transform, 'transform'), viewportMatrix) : viewportMatrix;
    const context = options.canvasContext ?? options.canvas?.getContext('2d', { alpha: false });
    const edits = captureEdits(options.nativeAnnotationAppearance);

    async function paint(): Promise<void> {
        signal.throwIfAborted();
        const target = rasterTarget ?? context?.canvas;
        if (!target) {
            throw new PdfEngineError('invalid-request', 'PDF rendering requires a 2D canvas or raster target');
        }
        const { width, height } = target;
        if (!(width > 0 && height > 0)) {
            return;
        }
        const regionWidth = Math.min(width, 32_768);
        const regionHeight = Math.min(32_768, Math.floor(PDF_PAGE_IMAGE_MAX_PIXELS / regionWidth));
        const multiRegion = width > regionWidth || height > regionHeight;
        if (rasterTarget && multiRegion) {
            throw new RangeError('PDF raster target exceeds the tile transfer limit');
        }
        for (let y = 0; y < height; y += regionHeight) {
            for (let x = 0; x < width; x += regionWidth) {
                signal.throwIfAborted();
                const continueRender = task.onContinue;
                if (continueRender) {
                    await awaitWithAbort(new Promise<void>((resume) => continueRender(resume)), signal);
                    signal.throwIfAborted();
                }
                const request: TPdfPageTileRequest = {
                    pageNumber,
                    width: Math.min(regionWidth, width - x),
                    height: Math.min(regionHeight, height - y),
                    matrix: [matrix[0], matrix[1], matrix[2], matrix[3], matrix[4] - x, matrix[5] - y],
                    opaque: true,
                    intent,
                    ...(layerPolicy ? { layerPolicy } : {}),
                    ...(layerIntent ? { layerIntent } : {}),
                    ...(box ? { box } : {}),
                    ...(hiddenAnnotationIds?.length ? { hiddenAnnotationIds } : {}),
                    ...(edits ? { edits } : {}),
                };
                const { pixels } = await awaitWithAbort(read(request, signal, multiRegion), signal);
                signal.throwIfAborted();
                if (!pixels || !(pixels.buffer instanceof ArrayBuffer) || pixels.byteLength !== request.width * request.height * 4) {
                    throw new PdfEngineError('native-failure', 'Incomplete PDF page tile');
                }
                const rgba = new Uint8ClampedArray(pixels.buffer, pixels.byteOffset, pixels.byteLength);
                if (rasterTarget) {
                    await rasterTarget.write(rgba);
                    signal.throwIfAborted();
                } else {
                    context!.putImageData(new ImageData(rgba, request.width, request.height), x, y);
                }
            }
        }
    }

    const task: IPdfRenderTask = {
        promise: Promise.resolve()
            .then(paint)
            .finally(() => cancelled.abort()),
        separateAnnots: false,
        cancel() {
            cancelled.abort();
        },
        onContinue: undefined,
    };
    return task;
}

/**
 * Headless RGBA renderer: renders a PDF page directly into an RGBA
 * `Uint8ClampedArray` without requiring DOM `HTMLCanvasElement` or `ImageData`.
 */
export async function renderPdfPageToRgba(
    pageNumber: number,
    options: IPdfRenderToRgbaOptions,
    read: TPdfTileReader,
    lifetime: AbortSignal,
): Promise<IPdfRgbaImage> {
    const signal = options.signal ? AbortSignal.any([lifetime, options.signal]) : lifetime;
    signal.throwIfAborted();

    const width = options.width ?? Math.max(1, Math.round(options.viewport.width));
    const height = options.height ?? Math.max(1, Math.round(options.viewport.height));
    if (!Number.isSafeInteger(width) || !Number.isSafeInteger(height) || width < 1 || height < 1) {
        throw new RangeError('PDF RGBA render dimensions must be positive integers');
    }
    if (width > 32_768 || height > 32_768 || width * height > PDF_PAGE_IMAGE_MAX_PIXELS) {
        throw new PdfEngineError('too-large', 'PDF RGBA render dimensions exceed the single-image pixel ceiling');
    }

    const hiddenAnnotationIds = options.hiddenAnnotationIds ? Array.from(options.hiddenAnnotationIds) : undefined;
    const intent = options.annotationMode === 0 ? 'none' : options.intent === 'print' ? 'print' : 'display';
    const layerIntent = intent === 'none' && options.intent === 'print' ? 'print' : undefined;
    const viewportMatrix = toMatrix(options.viewport.transform, 'viewport.transform');
    const matrix = options.transform ? concatMatrix(toMatrix(options.transform, 'transform'), viewportMatrix) : viewportMatrix;
    const edits = captureEdits(options.nativeAnnotationAppearance);

    const request: TPdfPageTileRequest = {
        pageNumber,
        width,
        height,
        matrix,
        opaque: options.opaque ?? true,
        intent,
        ...(options.layerPolicy ? { layerPolicy: options.layerPolicy } : {}),
        ...(layerIntent ? { layerIntent } : {}),
        ...(options.box ? { box: options.box } : {}),
        ...(hiddenAnnotationIds?.length ? { hiddenAnnotationIds } : {}),
        ...(edits ? { edits } : {}),
    };

    const { pixels } = await awaitWithAbort(read(request, signal, false), signal);
    signal.throwIfAborted();
    if (!pixels || !(pixels.buffer instanceof ArrayBuffer) || pixels.byteLength !== width * height * 4) {
        throw new PdfEngineError('native-failure', 'Incomplete PDF page tile');
    }
    return {
        width,
        height,
        data: new Uint8ClampedArray(pixels.buffer, pixels.byteOffset, pixels.byteLength),
    };
}
