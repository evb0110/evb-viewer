import {BYTES_HEADER, RESPONSE_VIEWER_SLICE} from '@contracts/browserPageOpsWasm.generated';
import {PDF_PAGE_IMAGE_MAX_PIXELS, PDF_VIEWER_SLICE_MAX_BYTES, type TPdfPageTileRequest} from '@contracts/pdfPageImage';
import {
    callNativeWasmToolWithWriter,
    callNativeWasmToolWithWriterAndConsumer,
    instantiateNativeWasmTool,
    type INativeWasmTool,
} from './nativeWasmTool';

const HEADER = 12;
const RENDER_SIZE = 72;
const MAX_DIMENSION = 32_768;
const MAX_SUBTILE_PIXELS = 4_000_000;
const GUTTER = 2;
const OPEN = 1;
const RENDER = 2;
const CLOSE = 3;

/** Minimize page interpretations, then overlapping seam length. A row of the
 * full width always fits, so no grid with more columns than that first
 * candidate's tile count can improve the result. */
function chooseSubtileGrid(width: number, height: number) {
    let best = {innerWidth: width, innerHeight: height, total: Infinity, seamPixels: Infinity};
    for (let cols = 1; cols <= Math.min(width, best.total); cols += 1) {
        const innerWidth = Math.ceil(width / cols);
        const subWidth = Math.min(width, innerWidth + (cols > 1 ? 2 * GUTTER : 0));
        const maxHeight = Math.floor(MAX_SUBTILE_PIXELS / subWidth);
        const rows = height <= maxHeight ? 1 : Math.ceil(height / (maxHeight - 2 * GUTTER));
        const total = cols * rows;
        const seamPixels = (cols - 1) * height + (rows - 1) * width;
        if (total < best.total || (total === best.total && seamPixels < best.seamPixels)) {
            best = {innerWidth, innerHeight: Math.ceil(height / rows), total, seamPixels};
        }
    }
    return best;
}

export type TPdfPageTileRenderRequest = Pick<TPdfPageTileRequest, 'width' | 'height' | 'opaque' | 'matrix'>;

export interface IPdfPageTileSession {
    render(request: TPdfPageTileRenderRequest): Uint8Array<ArrayBuffer>;
    close(): void;
    readonly memory: WebAssembly.Memory | null;
    readonly closed: boolean;
}

export function encodePdfViewerSliceOptions({
    intent,
    box,
    layerPolicy,
    layerIntent,
    hiddenAnnotationIds,
    annotationId,
    stamp,
    edits,
}: TPdfPageTileRequest) {
    return new TextEncoder().encode(
        JSON.stringify({intent, box, layerPolicy, layerIntent, hiddenAnnotationIds, annotationId, stamp, edits}),
    );
}

export function decodePdfViewerSliceResponse(bytes: Uint8Array) {
    if (bytes.length <= BYTES_HEADER.bytes || bytes.length > PDF_VIEWER_SLICE_MAX_BYTES + BYTES_HEADER.bytes) {
        throw new Error('PDF page slice exceeds its bounds or is empty');
    }
    const header = new DataView(bytes.buffer, bytes.byteOffset, BYTES_HEADER.bytes);
    const length = header.getUint32(BYTES_HEADER.dataLength, true);
    if (header.getUint32(BYTES_HEADER.kind, true) !== RESPONSE_VIEWER_SLICE || length !== bytes.length - BYTES_HEADER.bytes) {
        throw new Error('Unexpected PDF page slice response');
    }
    return bytes.subarray(BYTES_HEADER.bytes);
}

function writeEnvelopeHeader(bytes: Uint8Array, operation: number, write?: (target: Uint8Array, view: DataView) => void) {
    bytes.set([69, 86, 80, 84]); // EVPT
    const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
    view.setUint32(4, 1, true);
    view.setUint32(8, operation, true);
    write?.(bytes, view);
}

function invoke(
    tool: INativeWasmTool,
    operation: number,
    size: number,
    expected: number,
    write?: (target: Uint8Array, view: DataView) => void,
) {
    const result = callNativeWasmToolWithWriter(
        tool,
        {label: 'PDF tile', maxRequestBytes: PDF_VIEWER_SLICE_MAX_BYTES + HEADER, maxOutputBytes: expected},
        size,
        (bytes) => writeEnvelopeHeader(bytes, operation, write),
    );
    if (result.status === 'failed') {
        throw new Error(result.error.message);
    }
    if (result.output.length !== expected) {
        throw new Error('Unexpected PDF tile length');
    }
    return result.output;
}

function invokeWithConsumer(
    tool: INativeWasmTool,
    operation: number,
    size: number,
    expected: number,
    write: (target: Uint8Array, view: DataView) => void,
    consume: (view: Uint8Array) => void,
) {
    const result = callNativeWasmToolWithWriterAndConsumer(
        tool,
        {label: 'PDF tile', maxRequestBytes: PDF_VIEWER_SLICE_MAX_BYTES + HEADER, maxOutputBytes: expected},
        size,
        (bytes) => writeEnvelopeHeader(bytes, operation, write),
        (view) => {
            if (view.byteLength !== expected) {
                throw new Error('Unexpected PDF tile length');
            }
            consume(view);
        },
    );
    if (result.status === 'failed') {
        throw new Error(result.error.message);
    }
}

function writeRenderRequest(
    view: DataView,
    opaque: boolean,
    matrix: TPdfPageTileRequest['matrix'],
    x: number,
    y: number,
    w: number,
    h: number,
) {
    view.setUint32(12, w, true);
    view.setUint32(16, h, true);
    view.setUint32(20, Number(opaque), true);
    for (let i = 0; i < matrix.length; i++) {
        const origin = i === 4 ? x : i === 5 ? y : 0;
        view.setFloat64(24 + i * 8, matrix[i]! - origin, true);
    }
}

function renderSubtile(
    tool: INativeWasmTool,
    opaque: boolean,
    matrix: TPdfPageTileRequest['matrix'],
    x: number,
    y: number,
    w: number,
    h: number,
) {
    return invoke(tool, RENDER, RENDER_SIZE, w * h * 4, (_, view) => writeRenderRequest(view, opaque, matrix, x, y, w, h));
}

function renderFromTool(tool: INativeWasmTool, {width, height, opaque, matrix}: TPdfPageTileRenderRequest): Uint8Array<ArrayBuffer> {
    if (
        !Number.isSafeInteger(width) ||
        !Number.isSafeInteger(height) ||
        width < 1 ||
        height < 1 ||
        width > MAX_DIMENSION ||
        height > MAX_DIMENSION ||
        width * height > PDF_PAGE_IMAGE_MAX_PIXELS
    ) {
        throw new Error('Invalid PDF tile dimensions');
    }
    if (matrix.length !== 6 || matrix.some((value) => !Number.isFinite(value))) {
        throw new Error('Invalid PDF tile matrix');
    }

    if (width * height <= MAX_SUBTILE_PIXELS) {
        return renderSubtile(tool, opaque, matrix, 0, 0, width, height);
    }

    // Preserve antialiasing at internal edges by cropping a small overlap.
    // Copy each subtile directly out of WASM linear memory into `pixels` to avoid
    // allocating a temporary ~16 MiB JS copy per subtile.
    const {innerWidth, innerHeight} = chooseSubtileGrid(width, height);
    const pixels = new Uint8Array(width * height * 4);
    for (let y = 0; y < height; y += innerHeight) {
        const top = Math.max(0, y - GUTTER);
        const bottom = Math.min(height, y + innerHeight + GUTTER);
        const outHeight = Math.min(height - y, innerHeight);
        for (let x = 0; x < width; x += innerWidth) {
            const left = Math.max(0, x - GUTTER);
            const right = Math.min(width, x + innerWidth + GUTTER);
            const w = right - left;
            const h = bottom - top;
            invokeWithConsumer(
                tool,
                RENDER,
                RENDER_SIZE,
                w * h * 4,
                (_, view) => writeRenderRequest(view, opaque, matrix, left, top, w, h),
                (tile) => {
                    if (innerWidth === width) {
                        const start = (y - top) * width * 4;
                        pixels.set(tile.subarray(start, start + outHeight * width * 4), y * width * 4);
                    } else {
                        const lineLength = Math.min(width - x, innerWidth) * 4;
                        for (let row = y; row < y + outHeight; row++) {
                            const start = ((row - top) * w + x - left) * 4;
                            pixels.set(tile.subarray(start, start + lineLength), (row * width + x) * 4);
                        }
                    }
                },
            );
        }
    }
    return pixels;
}

/**
 * Opens a reusable `evb-pdf-tile` WASM instance by streaming slice bytes directly
 * into the tile module's linear memory via `writeInto` (e.g. directly from
 * `evb-pdf-page-ops` linear memory), avoiding an intermediate JS `Uint8Array` copy.
 */
export function openPdfPageTileSessionFromReader(
    module: WebAssembly.Module,
    byteLength: number,
    writeInto: (target: Uint8Array) => void,
): IPdfPageTileSession {
    if (!Number.isSafeInteger(byteLength) || byteLength < 0 || byteLength > PDF_VIEWER_SLICE_MAX_BYTES) {
        throw new Error('PDF page slice exceeds its bounds');
    }
    const instance = instantiateNativeWasmTool(module, {prefix: 'evb_pdf_tile', runExport: 'run'});
    if (!instance) {
        throw new Error('Incompatible PDF tile renderer');
    }
    invoke(instance, OPEN, HEADER + byteLength, 0, (bytes) => writeInto(bytes.subarray(HEADER, HEADER + byteLength)));

    let tool: INativeWasmTool | null = instance;

    function dropTool() {
        const current = tool;
        tool = null;
        current?.dispose?.();
    }

    function close() {
        const current = tool;
        if (current === null) {
            return;
        }
        tool = null;
        try {
            invoke(current, CLOSE, HEADER, 0);
        } catch {
            // Dropping the instance releases its linear memory even if CLOSE fails.
        } finally {
            current.dispose?.();
        }
    }

    function render(request: TPdfPageTileRenderRequest): Uint8Array<ArrayBuffer> {
        const current = tool;
        if (current === null) {
            throw new Error('PDF tile session is closed');
        }
        try {
            return renderFromTool(current, request);
        } catch (error) {
            // Discard the instance on any error or trap so poisoned/faulted state is never reused.
            dropTool();
            throw error;
        }
    }

    return {
        render,
        close,
        get memory() {
            return tool?.memory ?? null;
        },
        get closed() {
            return tool === null;
        },
    };
}

/**
 * Opens a reusable `evb-pdf-tile` WASM instance for one prepared page slice.
 * The caller can drop the JS `slice` bytes as soon as this returns; repeated
 * `render()` calls reuse the parsed page until `close()` or a render failure.
 * The renderer releases scratch buffers between tiles on large scans.
 */
export function openPdfPageTileSession(module: WebAssembly.Module, slice: Uint8Array): IPdfPageTileSession {
    return openPdfPageTileSessionFromReader(module, slice.byteLength, (target) => target.set(slice));
}

/**
 * One instance per page paint. Reuse the parsed page and decoded resources across tiles,
 * then release the entire instance, including any high-water linear memory, even on traps.
 */
export function renderPdfPageTile(module: WebAssembly.Module, slice: Uint8Array, request: TPdfPageTileRequest): Uint8Array<ArrayBuffer> {
    const session = openPdfPageTileSession(module, slice);
    try {
        return session.render(request);
    } finally {
        session.close();
    }
}
