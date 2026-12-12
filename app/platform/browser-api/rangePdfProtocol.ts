import { NATIVE_ERROR_CODES } from '@contracts/nativeErrors';
import {
    PDF_PAGE_IMAGE_MAX_PIXELS,
    PDF_PAGE_IMAGE_REQUEST_SCHEMA,
    PDF_PAGE_IMAGE_RESULT_SCHEMA,
    type TPdfPageTileRequest,
} from '@contracts/pdfPageImage';
import { PDF_VIEWER_DATA_SCHEMA, PDF_VIEWER_QUERY_SCHEMA } from '@contracts/pdfViewerData';
import * as v from 'valibot';

export interface IWasmJspiApi {
    readonly Suspending: new <TArgs extends readonly unknown[], TResult>(fn: (...args: TArgs) => Promise<TResult>) => unknown;
    readonly promising: <TArgs extends readonly unknown[], TResult>(
        fn: (...args: TArgs) => TResult,
    ) => (...args: TArgs) => Promise<TResult>;
}

/**
 * Reads Chromium/V8 WebAssembly JSPI primitives (`WebAssembly.Suspending` and
 * `WebAssembly.promising`) if supported in the current runtime.
 */
export function readWasmJspiApi(): IWasmJspiApi | null {
    if (typeof WebAssembly === 'undefined') {
        return null;
    }
    const suspending: unknown = Reflect.get(WebAssembly, 'Suspending');
    const promising: unknown = Reflect.get(WebAssembly, 'promising');
    if (typeof suspending !== 'function' || typeof promising !== 'function') {
        return null;
    }
    return {
        Suspending: suspending as IWasmJspiApi['Suspending'],
        promising: promising as IWasmJspiApi['promising'],
    };
}

export class RangePdfJspiUnavailableError extends Error {
    public constructor(message = 'Range-backed PDF loading requires WebAssembly JSPI (WebAssembly.Suspending and WebAssembly.promising)') {
        super(message);
        this.name = 'RangePdfJspiUnavailableError';
    }
}

export function requireWasmJspiApi(): IWasmJspiApi {
    const api = readWasmJspiApi();
    if (api === null) {
        throw new RangePdfJspiUnavailableError();
    }
    return api;
}

const positiveSafeInteger = v.pipe(v.number(), v.integer(), v.minValue(1), v.maxValue(Number.MAX_SAFE_INTEGER));

const nonNegativeSafeInteger = v.pipe(v.number(), v.integer(), v.minValue(0), v.maxValue(Number.MAX_SAFE_INTEGER));

const boundedErrorMessage = v.pipe(v.string(), v.minLength(1), v.maxLength(4096));

export const RANGE_PDF_TILE_REQUEST_SCHEMA = v.pipe(
    PDF_PAGE_IMAGE_REQUEST_SCHEMA,
    v.check((request) => !('resource' in request)),
    v.transform((request) => request as TPdfPageTileRequest),
);

const ownedUint8Array = v.custom<Uint8Array<ArrayBuffer>>((value) => value instanceof Uint8Array && value.buffer instanceof ArrayBuffer);

export const RANGE_PDF_MAIN_TO_WORKER_SCHEMA = v.variant('type', [
    v.strictObject({
        type: v.literal('init'),
        length: positiveSafeInteger,
        maxRangeBytes: positiveSafeInteger,
    }),
    v.strictObject({
        type: v.literal('query'),
        id: positiveSafeInteger,
        query: PDF_VIEWER_QUERY_SCHEMA,
    }),
    v.strictObject({
        type: v.literal('tile'),
        id: positiveSafeInteger,
        request: RANGE_PDF_TILE_REQUEST_SCHEMA,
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
        type: v.literal('range-result'),
        rangeId: positiveSafeInteger,
        ok: v.literal(true),
        data: ownedUint8Array,
    }),
    v.strictObject({
        type: v.literal('range-result'),
        rangeId: positiveSafeInteger,
        ok: v.literal(false),
        aborted: v.boolean(),
        error: boundedErrorMessage,
    }),
]);

export type TRangePdfMainToWorkerMessage = v.InferOutput<typeof RANGE_PDF_MAIN_TO_WORKER_SCHEMA>;

const tilePixelsResult = v.pipe(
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

const nativeErrorCodeSchema = v.picklist(NATIVE_ERROR_CODES);

export const RANGE_PDF_WORKER_TO_MAIN_SCHEMA = v.variant('type', [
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
        code: v.optional(nativeErrorCodeSchema),
        aborted: v.optional(v.boolean()),
    }),
    v.strictObject({
        type: v.literal('tile-result'),
        id: positiveSafeInteger,
        ok: v.literal(true),
        pixels: tilePixelsResult,
    }),
    v.strictObject({
        type: v.literal('tile-result'),
        id: positiveSafeInteger,
        ok: v.literal(false),
        error: boundedErrorMessage,
        code: v.optional(nativeErrorCodeSchema),
        aborted: v.optional(v.boolean()),
    }),
    v.strictObject({
        type: v.literal('cleanup-result'),
        id: positiveSafeInteger,
        ok: v.literal(true),
    }),
]);

export type TRangePdfWorkerToMainMessage = v.InferOutput<typeof RANGE_PDF_WORKER_TO_MAIN_SCHEMA>;

export function parseRangePdfMainToWorkerMessage(raw: unknown): TRangePdfMainToWorkerMessage | null {
    const parsed = v.safeParse(RANGE_PDF_MAIN_TO_WORKER_SCHEMA, raw, { abortEarly: true });
    return parsed.success ? parsed.output : null;
}

export function parseRangePdfWorkerToMainMessage(raw: unknown): TRangePdfWorkerToMainMessage | null {
    const parsed = v.safeParse(RANGE_PDF_WORKER_TO_MAIN_SCHEMA, raw, { abortEarly: true });
    return parsed.success ? parsed.output : null;
}

export function createRangePdfAbortError(reason?: unknown): Error {
    if (reason instanceof Error) {
        return reason;
    }
    return new DOMException(typeof reason === 'string' && reason.length > 0 ? reason : 'The operation was canceled', 'AbortError');
}

export function isAbortLikeError(error: unknown): boolean {
    return (
        (error instanceof DOMException && error.name === 'AbortError') ||
        (error instanceof Error && (error.name === 'AbortError' || error.name === 'RenderingCancelledException'))
    );
}
