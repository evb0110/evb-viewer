import { isRecord, isSafeWorkerRequestId } from '@contracts/runtimeGuards';
import { isNativeErrorEnvelope } from '@contracts/nativeErrors';
import type { INativeErrorEnvelope } from '@contracts/nativeErrors';
import * as v from 'valibot';

// WASM32 Rust allocations must fit isize; actual available memory is checked
// by the allocator. This is an ABI boundary, not a document-size policy.
export const BROWSER_PDF_COMBINE_MAX_REQUEST_BYTES = 0x7fff_ffff;
// The per-image pixel limit desktop's image combiner applies by default.
export const BROWSER_PDF_COMBINE_MAX_IMAGE_PIXELS = 80_000_000;

/**
 * Images the file-backed combine (`evb-pdf-image-combine-host.wasm`) builds pages from as they are stored: it
 * reads each by range and writes the PDF into a store file, as desktop does. Images the worker must first draw
 * through a canvas (BMP, GIF, WebP) stay on the in-memory combine.
 */
const FILE_COMBINE_IMAGE_EXTENSIONS = new Set(['.jpeg', '.jpg', '.jp2', '.png', '.tif', '.tiff']);

function fileExtension(fileName: string) {
    const lastDot = fileName.lastIndexOf('.');
    return lastDot >= 0 ? fileName.slice(lastDot).toLowerCase() : '';
}

/** Whether the file-backed combine takes every one of these images. */
export function canCombineImageFilesFromStore(fileNames: readonly string[]) {
    return fileNames.length > 0 && fileNames.every((fileName) => FILE_COMBINE_IMAGE_EXTENSIONS.has(fileExtension(fileName)));
}

const requestIdSchema = v.pipe(v.number(), v.safeInteger(), v.minValue(0));
const byteArraySchema = v.custom<Uint8Array>((value) => value instanceof Uint8Array);
const pdfBytesSchema = v.pipe(
    byteArraySchema,
    v.check((value) => value.byteLength >= 8 && new TextDecoder().decode(value.subarray(0, 5)) === '%PDF-'),
);
const jpegQualitySchema = v.pipe(v.number(), v.safeInteger(), v.minValue(1), v.maxValue(100));
const ppiCapSchema = v.pipe(v.number(), v.safeInteger(), v.minValue(0), v.maxValue(1200));
const rgbChannelSchema = v.pipe(v.number(), v.safeInteger(), v.minValue(0), v.maxValue(255));
const positiveFiniteNumber = v.pipe(
    v.number(),
    v.finite(),
    v.check((value) => value > 0),
);

const inputSchema = v.object({
    fileName: v.pipe(
        v.string(),
        v.check((value) => value.trim().length > 0),
    ),
    data: byteArraySchema,
});

const pageSizeSchema = v.object({
    widthPoints: positiveFiniteNumber,
    heightPoints: positiveFiniteNumber,
});

const pageSpecShared = {
    pageSize: pageSizeSchema,
    jpegQuality: v.optional(jpegQualitySchema),
    ppiCap: v.optional(ppiCapSchema),
    rotationDegrees: v.optional(v.picklist([0, 90, 180, 270, 360, 450, 540, 630])),
    foregroundColor: v.optional(v.strictTuple([rgbChannelSchema, rgbChannelSchema, rgbChannelSchema])),
    image: v.optional(inputSchema),
    background: v.optional(inputSchema),
    mask: v.optional(inputSchema),
};

const pageSpecSchemas = [
    v.object({
        ...pageSpecShared,
        kind: v.literal('image'),
        image: inputSchema,
    }),
    v.object({
        ...pageSpecShared,
        kind: v.literal('mask'),
        mask: inputSchema,
    }),
    v.object({
        ...pageSpecShared,
        kind: v.literal('layered'),
        background: inputSchema,
        mask: inputSchema,
    }),
    v.object({
        ...pageSpecShared,
        kind: v.literal('layered-color'),
        background: inputSchema,
        mask: inputSchema,
        foregroundColor: v.strictTuple([rgbChannelSchema, rgbChannelSchema, rgbChannelSchema]),
    }),
    // Desktop Optimize's `image-bw` page: its shared black-and-white route.
    v.object({
        ...pageSpecShared,
        kind: v.literal('image-bw'),
        image: inputSchema,
        jpegQuality: v.optional(v.never()),
        ppiCap: v.optional(v.literal(0)),
    }),
    // Desktop Optimize's `image-jpeg` page: JPEG, or Flate when that is smaller.
    v.object({
        ...pageSpecShared,
        kind: v.literal('image-jpeg-with-flate-fallback'),
        image: inputSchema,
        jpegQuality: jpegQualitySchema,
        ppiCap: v.optional(v.literal(0)),
    }),
] as const;

const pageSpecSchema = v.union(pageSpecSchemas);
const imagePreprocessingSchema = v.object({
    jpegQuality: v.optional(jpegQualitySchema),
    ppiCap: v.optional(ppiCapSchema),
    pageSizes: v.optional(v.array(pageSizeSchema)),
    pageSpecs: v.optional(v.pipe(v.array(pageSpecSchema), v.minLength(1))),
    // Desktop compact manifest lines, one page each; their planes name inputs.
    compactManifestLines: v.optional(
        v.pipe(
            v.array(
                v.pipe(
                    v.string(),
                    v.minLength(1),
                    v.check((value) => !/[\r\n]/u.test(value)),
                ),
            ),
            v.minLength(1),
        ),
    ),
});
const combinePayloadSchema = v.pipe(
    v.object({
        inputs: v.array(inputSchema),
        wasmImagePreprocessing: v.optional(imagePreprocessingSchema),
        imagePageWidthPoints: v.optional(positiveFiniteNumber),
    }),
    v.check((value) => value.inputs.length > 0 || (value.wasmImagePreprocessing?.pageSpecs?.length ?? 0) > 0),
);

const fileInputSchema = v.object({
    fileName: v.pipe(
        v.string(),
        v.check((value) => value.trim().length > 0),
    ),
    blob: v.custom<Blob>((value) => typeof Blob !== 'undefined' && value instanceof Blob),
});

// A store path (`opfsFileHandle`): relative, slash-separated names, none empty or a parent reference.
const storePathSchema = v.pipe(
    v.string(),
    v.check((value) => value.split('/').every((name) => name.length > 0 && name !== '.' && name !== '..')),
);

const combineImageFilesPayloadSchema = v.object({
    inputs: v.pipe(
        v.array(fileInputSchema),
        v.minLength(1),
        v.check((inputs) => canCombineImageFilesFromStore(inputs.map((input) => input.fileName))),
    ),
    /** The store file the PDF is written into; this request is its one writer until it answers. */
    output: storePathSchema,
    imagePageWidthPoints: v.optional(positiveFiniteNumber),
});

const requestSchema = v.variant('type', [
    v.object({
        id: requestIdSchema,
        requireEngineIdentity: v.optional(v.boolean()),
        type: v.literal('combinePdfs'),
        payload: combinePayloadSchema,
    }),
    v.object({
        id: requestIdSchema,
        requireEngineIdentity: v.optional(v.boolean()),
        type: v.literal('combineImageFiles'),
        payload: combineImageFilesPayloadSchema,
    }),
]);

const countSchema = v.pipe(v.number(), v.safeInteger(), v.minValue(0));
/**
 * A file-backed combine's receipt. `written` names the length the engine wrote; `unavailable` means this
 * browser cannot run it (no synchronous store access, or no host engine), and the caller combines in memory.
 */
const combineImageFilesResultSchema = v.variant('status', [
    v.object({
        status: v.literal('written'),
        outputLength: v.pipe(countSchema, v.minValue(1)),
        pageCount: v.pipe(countSchema, v.minValue(1)),
        wasmMemoryBytes: countSchema,
    }),
    v.object({
        status: v.literal('unavailable'),
        reason: v.string(),
    }),
    v.object({ status: v.literal('storage-full') }),
]);

const resultSchemas = {
    combinePdfs: v.object({ data: pdfBytesSchema }),
    combineImageFiles: v.object({ data: combineImageFilesResultSchema }),
};

/** A file-backed combine's page progress, posted while the engine runs. */
const progressMessageSchema = v.object({
    id: requestIdSchema,
    type: v.literal('progress'),
    processed: countSchema,
    total: v.pipe(countSchema, v.minValue(1)),
});

const workerResponseSchema = v.union([
    v.object({
        id: requestIdSchema,
        type: v.literal('combinePdfs'),
        ok: v.literal(true),
        data: pdfBytesSchema,
    }),
    v.object({
        id: requestIdSchema,
        type: v.literal('combineImageFiles'),
        ok: v.literal(true),
        data: combineImageFilesResultSchema,
    }),
    v.object({
        id: requestIdSchema,
        ok: v.literal(false),
        error: v.string(),
        errorEnvelope: v.optional(v.custom<INativeErrorEnvelope>(isNativeErrorEnvelope)),
    }),
]);

interface IBrowserPdfCombineWorkerRequestMap {
    combinePdfs: v.InferOutput<typeof combinePayloadSchema>;
    combineImageFiles: v.InferOutput<typeof combineImageFilesPayloadSchema>;
}
type IBrowserPdfCombineWorkerResultMap = {
    [K in keyof typeof resultSchemas]: v.InferOutput<(typeof resultSchemas)[K]>;
};
type TBrowserPdfCombineWorkerRequestType = keyof IBrowserPdfCombineWorkerRequestMap;
type TBrowserPdfCombineWorkerRequest = v.InferOutput<typeof requestSchema>;
type IBrowserPdfCombineWorkerRequest<K extends TBrowserPdfCombineWorkerRequestType = TBrowserPdfCombineWorkerRequestType> = Extract<
    TBrowserPdfCombineWorkerRequest,
    { type: K }
>;
type TBrowserPdfCombineWorkerResponse = v.InferOutput<typeof workerResponseSchema>;
type IBrowserPdfCombineInput = v.InferOutput<typeof inputSchema>;
type IBrowserPdfCombinePageSize = v.InferOutput<typeof pageSizeSchema>;
type IBrowserPdfCombineWasmPageSpec = v.InferOutput<typeof pageSpecSchema>;
type IBrowserPdfCombineWasmImagePreprocessing = v.InferOutput<typeof imagePreprocessingSchema>;
type IBrowserPdfCombinePayload = v.InferOutput<typeof combinePayloadSchema>;
type TBrowserPdfCombineWasmPageKind = IBrowserPdfCombineWasmPageSpec['kind'];
type TBrowserPdfCombineRgb = NonNullable<IBrowserPdfCombineWasmPageSpec['foregroundColor']>;
type IBrowserPdfCombineFileInput = v.InferOutput<typeof fileInputSchema>;
type TBrowserPdfCombineImageFilesResult = v.InferOutput<typeof combineImageFilesResultSchema>;
type TBrowserPdfCombineProgressMessage = v.InferOutput<typeof progressMessageSchema>;

export function getBrowserPdfCombineWorkerRequestId(value: unknown) {
    return isRecord(value) && isSafeWorkerRequestId(value.id) ? value.id : null;
}

export function parseBrowserPdfCombineWorkerRequest(value: unknown): TBrowserPdfCombineWorkerRequest | null {
    const result = v.safeParse(requestSchema, value, { abortEarly: true });
    return result.success ? result.output : null;
}

export function parseBrowserPdfCombineProgressMessage(value: unknown): TBrowserPdfCombineProgressMessage | null {
    const result = v.safeParse(progressMessageSchema, value, { abortEarly: true });
    return result.success ? result.output : null;
}

export { resultSchemas as BROWSER_PDF_COMBINE_WORKER_RESULT_SCHEMAS };

export type {
    IBrowserPdfCombineFileInput,
    IBrowserPdfCombineInput,
    IBrowserPdfCombinePageSize,
    IBrowserPdfCombinePayload,
    IBrowserPdfCombineWasmImagePreprocessing,
    IBrowserPdfCombineWasmPageSpec,
    IBrowserPdfCombineWorkerRequestMap,
    IBrowserPdfCombineWorkerResultMap,
    IBrowserPdfCombineWorkerRequest,
    TBrowserPdfCombineImageFilesResult,
    TBrowserPdfCombineProgressMessage,
    TBrowserPdfCombineRgb,
    TBrowserPdfCombineWasmPageKind,
    TBrowserPdfCombineWorkerRequest,
    TBrowserPdfCombineWorkerRequestType,
    TBrowserPdfCombineWorkerResponse,
};
