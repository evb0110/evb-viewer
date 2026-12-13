import * as v from 'valibot';
import { PDF_ENGINE_ERROR_CODES } from './errors';
import {
    PDF_PAGE_IMAGE_MAX_PIXELS,
    PDF_PAGE_IMAGE_RESULT_SCHEMA,
    PDF_PAGE_TILE_REQUEST_SCHEMA,
    PDF_VIEWER_DATA_SCHEMA,
    PDF_VIEWER_QUERY_SCHEMA,
} from './schemas';
import type { TWasmBinarySource } from './types';

const positiveSafeInteger = v.pipe(v.number(), v.integer(), v.minValue(1), v.maxValue(Number.MAX_SAFE_INTEGER));
const nonNegativeSafeInteger = v.pipe(v.number(), v.integer(), v.minValue(0), v.maxValue(Number.MAX_SAFE_INTEGER));
const boundedErrorMessage = v.pipe(v.string(), v.minLength(1), v.maxLength(4096));

const ownedUint8ArraySchema = v.custom<Uint8Array<ArrayBuffer>>(
    (value) => value instanceof Uint8Array && value.buffer instanceof ArrayBuffer,
);

const blobSchema = v.custom<Blob>((value) => typeof Blob !== 'undefined' && value instanceof Blob);

const wasmBinarySourceSchema = v.custom<TWasmBinarySource>(
    (value) =>
        (typeof WebAssembly !== 'undefined' && value instanceof WebAssembly.Module) ||
        value instanceof Uint8Array ||
        value instanceof ArrayBuffer ||
        value instanceof URL ||
        (typeof value === 'string' && value.length > 0 && value.length <= 4096),
);

const wasmInitFields = {
    readerWasm: wasmBinarySourceSchema,
    tileWasm: wasmBinarySourceSchema,
    password: v.exactOptional(v.pipe(v.string(), v.maxLength(4096))),
    wasmHighWaterBytes: v.exactOptional(positiveSafeInteger),
};

export const PDF_ENGINE_WORKER_MAIN_TO_WORKER_SCHEMA = v.variant('type', [
    v.strictObject({
        type: v.literal('init-range'),
        length: positiveSafeInteger,
        maxRangeBytes: positiveSafeInteger,
        ...wasmInitFields,
    }),
    v.strictObject({
        type: v.literal('init-blob'),
        blob: blobSchema,
        ...wasmInitFields,
    }),
    v.strictObject({
        type: v.literal('init-bytes'),
        data: ownedUint8ArraySchema,
        ...wasmInitFields,
    }),
    v.strictObject({
        type: v.literal('query'),
        id: positiveSafeInteger,
        query: PDF_VIEWER_QUERY_SCHEMA,
    }),
    v.strictObject({
        type: v.literal('tile'),
        id: positiveSafeInteger,
        request: PDF_PAGE_TILE_REQUEST_SCHEMA,
    }),
    v.strictObject({
        type: v.literal('cancel'),
        id: positiveSafeInteger,
    }),
    v.strictObject({
        type: v.literal('cleanup'),
        id: positiveSafeInteger,
        pageNumber: v.exactOptional(positiveSafeInteger),
    }),
    v.strictObject({
        type: v.literal('dispose'),
    }),
    v.strictObject({
        type: v.literal('range-result'),
        rangeId: positiveSafeInteger,
        ok: v.literal(true),
        data: ownedUint8ArraySchema,
    }),
    v.strictObject({
        type: v.literal('range-result'),
        rangeId: positiveSafeInteger,
        ok: v.literal(false),
        aborted: v.boolean(),
        error: boundedErrorMessage,
    }),
]);

export type TPdfEngineWorkerMainToWorkerMessage = v.InferOutput<typeof PDF_ENGINE_WORKER_MAIN_TO_WORKER_SCHEMA>;

const tilePixelsResultSchema = v.pipe(
    v.custom<Uint8Array<ArrayBuffer>>(
        (value) =>
            value instanceof Uint8Array &&
            value.buffer instanceof ArrayBuffer &&
            value.byteLength > 0 &&
            value.byteLength <= PDF_PAGE_IMAGE_MAX_PIXELS * 4 &&
            value.byteLength % 4 === 0,
    ),
    v.check((pixels) => v.is(PDF_PAGE_IMAGE_RESULT_SCHEMA, { pixels })),
);

const engineErrorCodeSchema = v.picklist(PDF_ENGINE_ERROR_CODES);

export const PDF_ENGINE_WORKER_TO_MAIN_SCHEMA = v.variant('type', [
    v.strictObject({
        type: v.literal('range-request'),
        rangeId: positiveSafeInteger,
        offset: nonNegativeSafeInteger,
        length: positiveSafeInteger,
    }),
    v.strictObject({
        type: v.literal('query-result'),
        id: positiveSafeInteger,
        ok: v.literal(true),
        data: PDF_VIEWER_DATA_SCHEMA,
    }),
    v.strictObject({
        type: v.literal('query-result'),
        id: positiveSafeInteger,
        ok: v.literal(false),
        error: boundedErrorMessage,
        code: v.optional(engineErrorCodeSchema),
        aborted: v.optional(v.boolean()),
    }),
    v.strictObject({
        type: v.literal('tile-result'),
        id: positiveSafeInteger,
        ok: v.literal(true),
        pixels: tilePixelsResultSchema,
    }),
    v.strictObject({
        type: v.literal('tile-result'),
        id: positiveSafeInteger,
        ok: v.literal(false),
        error: boundedErrorMessage,
        code: v.optional(engineErrorCodeSchema),
        aborted: v.optional(v.boolean()),
    }),
    v.strictObject({
        type: v.literal('cleanup-result'),
        id: positiveSafeInteger,
        ok: v.literal(true),
    }),
]);

export type TPdfEngineWorkerToMainMessage = v.InferOutput<typeof PDF_ENGINE_WORKER_TO_MAIN_SCHEMA>;

export function parsePdfEngineWorkerMainToWorkerMessage(raw: unknown): TPdfEngineWorkerMainToWorkerMessage | null {
    const parsed = v.safeParse(PDF_ENGINE_WORKER_MAIN_TO_WORKER_SCHEMA, raw, { abortEarly: true });
    return parsed.success ? parsed.output : null;
}

export function parsePdfEngineWorkerToMainMessage(raw: unknown): TPdfEngineWorkerToMainMessage | null {
    const parsed = v.safeParse(PDF_ENGINE_WORKER_TO_MAIN_SCHEMA, raw, { abortEarly: true });
    return parsed.success ? parsed.output : null;
}
