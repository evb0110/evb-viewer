import { PdfEngineError } from './errors';
import { PDF_VIEWER_DATA_MAX_JSON_BYTES, PDF_VIEWER_SLICE_MAX_BYTES, type TPdfPageTileRequest, type TPdfViewerQuery } from './schemas';

/**
 * Binary wire layout for `evb-pdf-page-ops.wasm` (and `pdf-reader.wasm`)
 * file-request v6 frames (ops 54/55). All numeric fields are little-endian.
 */
export const PDF_READER_WIRE = {
    requestMagic: 'EPPO',
    requestVersionFiles: 6,
    u32Bytes: 4,
    maxU32: 0xffff_ffff,
    maxBufferBytes: 0x7fff_ffff,
    responseJson: 5,
    responseViewerSlice: 12,
    operationReadViewerData: 54,
    operationReadViewerSlice: 55,
    fileRequestHeader: {
        magic: 0,
        version: 4,
        operation: 8,
        sourceCount: 12,
        afterPage: 16,
        pageCount: 20,
        bytes: 24,
    },
    bytesHeader: {
        kind: 0,
        dataLength: 4,
        bytes: 8,
    },
} as const satisfies {
    readonly requestMagic: string;
    readonly requestVersionFiles: number;
    readonly u32Bytes: number;
    readonly maxU32: number;
    readonly maxBufferBytes: number;
    readonly responseJson: number;
    readonly responseViewerSlice: number;
    readonly operationReadViewerData: number;
    readonly operationReadViewerSlice: number;
    readonly fileRequestHeader: Readonly<Record<string, number>>;
    readonly bytesHeader: Readonly<Record<string, number>>;
};

/**
 * Binary wire layout for `evb-pdf-tile.wasm` (`EVPT` v1 frames).
 */
export const PDF_TILE_WIRE = {
    magicBytes: [69, 86, 80, 84] as readonly [number, number, number, number], // EVPT
    version: 1,
    headerBytes: 12,
    renderFrameBytes: 72,
    opOpen: 1,
    opRender: 2,
    opClose: 3,
} as const satisfies {
    readonly magicBytes: readonly [number, number, number, number];
    readonly version: number;
    readonly headerBytes: number;
    readonly renderFrameBytes: number;
    readonly opOpen: number;
    readonly opRender: number;
    readonly opClose: number;
};

const REQUEST_MAGIC_BYTES = new TextEncoder().encode(PDF_READER_WIRE.requestMagic);
const CLOSE_SESSION_PAYLOAD = new TextEncoder().encode('close');

export interface IReaderFileRequest {
    readonly operation: number;
    readonly sourceCount: number;
    readonly sessionId?: number | undefined;
    readonly pages?: readonly number[] | undefined;
    readonly payload?: Uint8Array | undefined;
}

function assertWasmU32(value: number, fieldName: string): number {
    if (!Number.isInteger(value) || value < 0 || value > PDF_READER_WIRE.maxU32) {
        throw new PdfEngineError('invalid-request', `Invalid WASM u32 field "${fieldName}": ${String(value)}`);
    }
    return value;
}

/** Encodes a v6 file-request frame (`EPPO` header + optional u32 pages + tail payload). */
export function buildReaderFileRequestFrame(request: IReaderFileRequest): Uint8Array<ArrayBuffer> {
    const pages = request.pages ?? [];
    const payload = request.payload ?? new Uint8Array(0);
    const header = PDF_READER_WIRE.fileRequestHeader;
    const totalBytes = header.bytes + pages.length * PDF_READER_WIRE.u32Bytes + payload.byteLength;
    const frame = new Uint8Array(totalBytes);
    const view = new DataView(frame.buffer);
    frame.set(REQUEST_MAGIC_BYTES, header.magic);
    view.setUint32(header.version, PDF_READER_WIRE.requestVersionFiles, true);
    view.setUint32(header.operation, assertWasmU32(request.operation, 'operation'), true);
    view.setUint32(header.sourceCount, assertWasmU32(request.sourceCount, 'sourceCount'), true);
    view.setUint32(header.afterPage, assertWasmU32(request.sessionId ?? 0, 'sessionId'), true);
    view.setUint32(header.pageCount, assertWasmU32(pages.length, 'pageCount'), true);
    let offset = header.bytes;
    for (const page of pages) {
        view.setUint32(offset, assertWasmU32(page, 'page'), true);
        offset += PDF_READER_WIRE.u32Bytes;
    }
    frame.set(payload, offset);
    return frame;
}

/** Builds the explicit viewer-session close request frame for a monotonic session ID. */
export function buildCloseViewerSessionFrame(sessionId: number): Uint8Array<ArrayBuffer> {
    return buildReaderFileRequestFrame({
        operation: PDF_READER_WIRE.operationReadViewerData,
        sourceCount: 0,
        sessionId: assertWasmU32(sessionId, 'sessionId'),
        payload: CLOSE_SESSION_PAYLOAD,
    });
}

/** Decodes a framed `RESPONSE_JSON` output envelope into an unvalidated `unknown` value. */
export function parseViewerDataJsonFrame(output: Uint8Array): { readonly ok: true; readonly value: unknown } | { readonly ok: false } {
    const header = PDF_READER_WIRE.bytesHeader;
    if (output.byteLength < header.bytes) {
        return { ok: false };
    }
    const view = new DataView(output.buffer, output.byteOffset, output.byteLength);
    if (view.getUint32(header.kind, true) !== PDF_READER_WIRE.responseJson) {
        return { ok: false };
    }
    const dataLength = view.getUint32(header.dataLength, true);
    if (dataLength !== output.byteLength - header.bytes || dataLength > PDF_VIEWER_DATA_MAX_JSON_BYTES) {
        return { ok: false };
    }
    try {
        return { ok: true, value: JSON.parse(new TextDecoder().decode(output.subarray(header.bytes))) as unknown };
    } catch {
        return { ok: false };
    }
}

/**
 * Encodes a viewer data query payload for `readViewerData` (op 54), optionally
 * attaching a top-level `"password"` field for `evb-pdf-reader.wasm`.
 */
export function encodePdfViewerQueryPayload(query: TPdfViewerQuery, password?: string): Uint8Array {
    return new TextEncoder().encode(JSON.stringify(password === undefined ? query : { ...query, password }));
}

/**
 * Encodes the JSON slice options tail for `readViewerSlice` (op 55), optionally
 * attaching `"password"` for `evb-pdf-reader.wasm`.
 */
export function encodePdfViewerSliceOptions(
    { intent, box, layerPolicy, layerIntent, hiddenAnnotationIds, annotationId, stamp, edits }: TPdfPageTileRequest,
    password?: string,
): Uint8Array {
    return new TextEncoder().encode(
        JSON.stringify({
            intent,
            box,
            layerPolicy,
            layerIntent,
            hiddenAnnotationIds,
            annotationId,
            stamp,
            edits,
            ...(password === undefined ? {} : { password }),
        }),
    );
}

/** Validates and extracts the slice payload from a `RESPONSE_VIEWER_SLICE` frame. */
export function decodePdfViewerSliceResponse(bytes: Uint8Array): Uint8Array {
    const header = PDF_READER_WIRE.bytesHeader;
    if (bytes.byteLength <= header.bytes || bytes.byteLength > PDF_VIEWER_SLICE_MAX_BYTES + header.bytes) {
        throw new PdfEngineError('too-large', 'PDF page slice exceeds its bounds or is empty');
    }
    const view = new DataView(bytes.buffer, bytes.byteOffset, header.bytes);
    const length = view.getUint32(header.dataLength, true);
    if (view.getUint32(header.kind, true) !== PDF_READER_WIRE.responseViewerSlice || length !== bytes.byteLength - header.bytes) {
        throw new PdfEngineError('invalid-request', 'Unexpected PDF page slice response');
    }
    return bytes.subarray(header.bytes);
}

/** Copies or unwraps a Uint8Array so its buffer is an exact-size transferable ArrayBuffer. */
export function toTransferableUint8Array(bytes: Uint8Array): Uint8Array<ArrayBuffer> {
    if (bytes.buffer instanceof ArrayBuffer && bytes.byteOffset === 0 && bytes.byteLength === bytes.buffer.byteLength) {
        return new Uint8Array(bytes.buffer, 0, bytes.byteLength);
    }
    const copy = new Uint8Array(bytes.byteLength);
    copy.set(bytes);
    return copy;
}
