import type { IPdfRenderTask, TPdfPageRenderOptions } from '@app/types/pdfDocument';
import { PDF_PAGE_IMAGE_MAX_PIXELS, type TPdfPageImageResult, type TPdfPageTileRequest } from '@contracts/pdfPageImage';
import { awaitWithAbort } from '@app/utils/asyncHelpers';

export type TPdfTileReader = (request: TPdfPageTileRequest, signal: AbortSignal, multiRegion?: boolean) => Promise<TPdfPageImageResult>;
type TMatrix = TPdfPageTileRequest['matrix'];
type TEdits = NonNullable<TPdfPageTileRequest['edits']>;

function concat(left: readonly number[], right: readonly number[]): TMatrix {
    const [a, b, c, d, e, f] = left as TMatrix;
    const [u, v, w, x, y, z] = right as TMatrix;
    return [a * u + c * v, b * u + d * v, a * w + c * x, b * w + d * x, a * y + c * z + e, b * y + d * z + f];
}

// Edits are immutable across zoom levels, detail tiles and linked views.
// The desktop utility-process protocol accepts bounded plain data only.
const documents = new WeakMap<Uint8Array, string>();
function encodeDocument(bytes: Uint8Array) {
    const cached = documents.get(bytes);
    if (cached !== undefined) {
        return cached;
    }
    let encoded = '';
    const chunk = 24 * 1024;
    for (let start = 0; start < bytes.length; start += chunk) {
        encoded += btoa(String.fromCharCode(...bytes.subarray(start, start + chunk)));
    }
    documents.set(bytes, encoded);
    return encoded;
}

function captureEdits(plan: TPdfPageRenderOptions['nativeAnnotationAppearance']): TEdits | undefined {
    if (!plan?.annotations.length) {
        return undefined;
    }
    const pdfs = plan.pdf instanceof Uint8Array ? [plan.pdf] : (plan.pdf ?? []);
    return {
        documents: pdfs.map(encodeDocument),
        entries: plan.annotations.map((entry) =>
            'appearanceIndex' in entry ? { ...entry, appearanceDocument: entry.appearanceDocument ?? 0 } : { ...entry },
        ),
    };
}

// Desktop can send solid color spans instead of cloning a mostly empty
// RGBA surface across processes. The request sets the allocation limit.
export function decodePdfPageTile({ pixels, encoding }: TPdfPageImageResult, size: number): Uint8ClampedArray<ArrayBuffer> {
    if (!pixels || !(pixels.buffer instanceof ArrayBuffer)) {
        throw new Error('Incomplete PDF page tile');
    }
    if (!encoding) {
        if (pixels.length !== size * 4) {
            throw new Error('Incomplete PDF page tile');
        }
        return new Uint8ClampedArray(pixels.buffer, pixels.byteOffset, pixels.byteLength);
    }
    const input = new Int32Array(pixels.buffer, pixels.byteOffset, pixels.byteLength / 4);
    const output = new Int32Array(size);
    let written = 0;
    let cursor = 0;
    while (cursor < input.length) {
        const count = input[cursor++]!;
        const end = written + Math.abs(count);
        if (!count || end > size || cursor + (count < 0 ? 1 : count) > input.length) {
            throw new Error('Invalid PDF tile run');
        }
        if (count < 0) {
            output.fill(input[cursor++]!, written, end);
        } else if (count <= 24) {
            // Inline short spans to avoid allocating a view per glyph edge.
            while (written < end) {
                output[written++] = input[cursor++]!;
            }
        } else {
            output.set(input.subarray(cursor, cursor + count), written);
            cursor += count;
        }
        written = end;
    }
    if (written !== size) {
        throw new Error('Incomplete PDF page tile');
    }
    return new Uint8ClampedArray(output.buffer);
}

/** Translate the same PDF-to-device matrix for each bounded transfer. The
 * worker subdivides these regions further while retaining the open page. */
export function renderPdfPageTiles(
    pageNumber: number,
    options: TPdfPageRenderOptions,
    read: TPdfTileReader,
    lifetime: AbortSignal,
): IPdfRenderTask {
    const cancelled = new AbortController();
    const signal = AbortSignal.any([lifetime, cancelled.signal]);
    const hiddenAnnotationIds = options.hiddenAnnotationIds ? Array.from(options.hiddenAnnotationIds) : undefined;
    const includeAnnotations = options.annotations !== 'exclude';
    const paintIntent = options.intent === 'print' ? 'print' : 'display';
    const intent = includeAnnotations ? paintIntent : 'none';
    const { box, layerPolicy, rasterTarget } = options;
    const layerIntent = !includeAnnotations && paintIntent === 'print' ? 'print' : undefined;
    const viewport = options.viewport.transform;
    const matrix = options.transform ? concat(options.transform, viewport) : ([...viewport] as TMatrix);
    const context = options.canvasContext ?? options.canvas?.getContext('2d', { alpha: false });
    const edits = captureEdits(options.nativeAnnotationAppearance);

    async function paint() {
        signal.throwIfAborted();
        const target = rasterTarget ?? context?.canvas;
        if (!target) {
            throw new Error('PDF rendering requires a 2D canvas or raster target');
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
                const result = await awaitWithAbort(read(request, signal, multiRegion), signal);
                signal.throwIfAborted();
                const rgba = decodePdfPageTile(result, request.width * request.height);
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
        // One signal scopes every transfer of this immutable render, including
        // any prepared page held between regions in the Blob worker.
        promise: Promise.resolve()
            .then(paint)
            .finally(() => cancelled.abort()),
        cancel() {
            cancelled.abort();
        },
        onContinue: undefined,
    };
    return task;
}
