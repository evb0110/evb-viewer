import {
    normalizePdfNativeTextBoxAppearanceRequest,
    normalizePdfNativeTextBoxAppearanceMetadata,
    PDF_NATIVE_TEXT_BOX_APPEARANCE_LIMITS,
} from '@contracts/nativePdfMutations';
import {PDF_DECRYPT_PASSWORD_SCHEMA} from '@contracts/pdfDecryptSchemas';
import {PDF_DECRYPT_OUTCOME_FORMAT, PDF_DECRYPT_OUTCOME_SCHEMA_VERSION} from '@contracts/pdfPageOpsWire.generated';
import {NATIVE_ERROR_ENVELOPE_SCHEMA} from '@contracts/nativeErrors';
import {PDF_APPEND_ADMISSION_SCHEMA} from '@contracts/pdfAppendAdmission';
import type {ICropMargins} from '@contracts/shared';
import {PAGE_GEOMETRY_SCHEMA} from '@contracts/decodePageGeometry';
import {PDF_NATIVE_PAGE_GEOMETRY_PAGE_SCHEMA} from '@contracts/documentsPlatformFeatureNativePageSchemas';
import {PDF_PRINT_LAYOUT_REPORT_SCHEMA} from '@contracts/documentsPlatformFeatureSchemas';
import {decodeBrowserPdfCatalog} from '@contracts/browserPdfCatalog';
import type {IBrowserPdfCatalog, IBrowserPdfCatalogBookmark, IBrowserPdfCatalogPageLabelRange} from '@contracts/browserPdfCatalog';
import {isRecord, isSafeWorkerRequestId} from '@contracts/runtimeGuards';
import {PDF_OCR_TEXT_VISIBILITY_REPORT_SCHEMA, PDF_OCR_TEXT_VISIBILITY_WORKER_REQUEST_SCHEMA} from '@contracts/pdfOcrTextVisibility';
import {
    CLASSIFY_PAGE_IMAGES_REPORT_SCHEMA,
    INSPECT_PDF_OPTIMIZE_REPORT_SCHEMA,
    OVERLAY_TEXT_INSTRUCTIONS_SCHEMA,
    RECOMPRESS_IMAGES_INSTRUCTIONS_SCHEMA,
    RECOMPRESS_IMAGES_REPORT_SCHEMA,
    REPLACE_PAGE_IMAGES_INSTRUCTIONS_SCHEMA,
    REPLACE_PAGE_IMAGES_REPORT_SCHEMA,
    SCAN_CLEANUP_PAGE_OPS_REPORT_SCHEMA,
    SPLIT_PAGES_INSTRUCTIONS_SCHEMA,
} from '@contracts/browserPageOpsWriters';
import * as v from 'valibot';

const workerRequestIdSchema = v.pipe(v.number(), v.safeInteger(), v.minValue(0));
const positiveIntegerSchema = v.pipe(v.number(), v.safeInteger(), v.minValue(1));
const nonNegativeIntegerSchema = v.pipe(v.number(), v.safeInteger(), v.minValue(0));
const pdfBytesSchema = v.custom<Uint8Array>((value) => value instanceof Uint8Array);

interface IBrowserWorkerSuccessEnvelope {
    id: number;
    ok: true;
    type: string;
    data: unknown;
}

interface IBrowserWorkerFailureEnvelope {
    id: number;
    ok: false;
    error: string;
    errorEnvelope?: unknown;
}

type TBrowserWorkerResponseEnvelope = IBrowserWorkerSuccessEnvelope | IBrowserWorkerFailureEnvelope;

// The worker message is already a structured clone. Validate its envelope
// without building another representation; the owner decodes data/errors.
export function isBrowserWorkerResponseEnvelope(value: unknown): value is TBrowserWorkerResponseEnvelope {
    return (
        isRecord(value) &&
        isSafeWorkerRequestId(value.id) &&
        ((value.ok === true && typeof value.type === 'string' && 'data' in value) ||
            (value.ok === false && typeof value.error === 'string'))
    );
}

/**
 * What the Rust OCR writer appends for each recognized page: the target page
 * and the index of its serialized structured layer
 * (`@contracts/ocrStructuredPageLayer`) among the request's page layers.
 */
const OCR_TEXT_LAYER_INSTRUCTIONS_SCHEMA = v.object({
    pages: v.pipe(
        v.array(
            v.object({
                pageNumber: positiveIntegerSchema,
                source: nonNegativeIntegerSchema,
            }),
        ),
        v.minLength(1),
    ),
});
export type IOcrTextLayerInstructions = v.InferOutput<typeof OCR_TEXT_LAYER_INSTRUCTIONS_SCHEMA>;

/** A Scan Cleanup source raster, requested as desktop asks `pdftoppm` for one. */
export const SCAN_CLEANUP_RASTER_REQUEST_SCHEMA = v.strictObject({
    pageNumber: positiveIntegerSchema,
    dpi: v.pipe(v.number(), v.finite(), v.minValue(1)),
    renderBox: v.picklist(['cropBox', 'mediaBox']),
    slice: v.optional(
        v.strictObject({
            x: nonNegativeIntegerSchema,
            y: nonNegativeIntegerSchema,
            width: nonNegativeIntegerSchema,
            height: nonNegativeIntegerSchema,
        }),
    ),
    maxPixels: positiveIntegerSchema,
});

/**
 * What `renderScanCleanupRasterFile` reports, as desktop reads it: the P6 PPM it wrote with its size and how
 * closely its samples match desktop's, or why the page has no scan raster.
 */
const SCAN_CLEANUP_RASTER_REPORT_SCHEMA = v.variant('status', [
    v.strictObject({
        status: v.literal('rendered'),
        format: v.literal('ppm'),
        width: positiveIntegerSchema,
        height: positiveIntegerSchema,
        compatibility: v.picklist(['exact', 'near']),
        byteLength: positiveIntegerSchema,
    }),
    v.strictObject({
        status: v.literal('unsupported'),
        unsupported: v.string(),
        reason: v.string(),
    }),
]);

/** A rendered page is exactly its P6 header and RGB rows; an unsupported one has no bytes. */
function isFramedScanCleanupRaster(value: {data: Uint8Array; report: v.InferOutput<typeof SCAN_CLEANUP_RASTER_REPORT_SCHEMA>}) {
    if (value.report.status === 'unsupported') {
        return value.data.byteLength === 0;
    }
    const {width, height, byteLength} = value.report;
    const header = new TextEncoder().encode(`P6\n${String(width)} ${String(height)}\n255\n`);
    return (
        byteLength === header.byteLength + width * height * 3 &&
        value.data.byteLength === byteLength &&
        header.every((byte, index) => value.data[index] === byte)
    );
}

const blobSourceSchema = v.object({source: v.instance(Blob)});

const workerRequestPayloadSchemas = {
    textBoxAppearance: v.pipe(
        v.unknown(),
        v.transform((value) => normalizePdfNativeTextBoxAppearanceRequest(value)),
    ),
    /**
     * A page-structure edit the engine reads from `sources` by range and writes to the new file at the store
     * path `output`, or returns as bytes when `output` is null (a document the browser keeps in memory).
     * Delete, extract and reorder edit the first source; insert puts the second after `afterPage` of the
     * first; merge joins every source.
     */
    pageStructure: v.object({
        edit: v.variant('kind', [
            v.object({
                kind: v.picklist(['delete', 'extract', 'reorder']),
                pages: v.pipe(v.array(positiveIntegerSchema), v.minLength(1)),
            }),
            v.object({
                kind: v.literal('insert'),
                afterPage: nonNegativeIntegerSchema,
            }),
            v.object({kind: v.literal('merge')}),
        ]),
        sources: v.pipe(v.array(v.instance(Blob)), v.minLength(1)),
        output: v.nullable(v.string()),
    }),
    getPageGeometry: v.object({
        source: v.instance(Blob),
        pageNumber: positiveIntegerSchema,
    }),
    readPageCropStatuses: v.object({
        source: v.instance(Blob),
        pages: v.pipe(v.array(positiveIntegerSchema), v.minLength(1)),
    }),
    /** Reads and incremental passes take their document as a Blob the engine reads by range. */
    readPageSizes: blobSourceSchema,
    appendAdmission: blobSourceSchema,
    repairPageTree: blobSourceSchema,
    parseAnnotations: blobSourceSchema,
    readCatalog: blobSourceSchema,
    conformance: blobSourceSchema,
    printAppearances: blobSourceSchema,
    decrypt: v.object({
        source: v.instance(Blob),
        password: PDF_DECRYPT_PASSWORD_SCHEMA,
    }),
    printLayout: v.object({
        data: pdfBytesSchema,
        pageNumbers: v.array(positiveIntegerSchema),
        viewMode: v.picklist(['single', 'facing', 'facing-first-single']),
        orientation: v.picklist(['auto', 'portrait', 'landscape']),
    }),
    ocrTextVisibility: PDF_OCR_TEXT_VISIBILITY_WORKER_REQUEST_SCHEMA,
    /** No pages lists every page. When `source` is provided, inspects by bounded Blob ranges (`inspectScanCleanupPdfFile`). */
    inspectScanCleanupPdf: v.object({
        source: v.optional(v.instance(Blob)),
        data: pdfBytesSchema,
        pages: v.array(positiveIntegerSchema),
        pageRange: v.optional(
            v.pipe(
                v.object({
                    firstPage: positiveIntegerSchema,
                    lastPage: positiveIntegerSchema,
                }),
                v.check((value) => value.lastPage >= value.firstPage),
            ),
        ),
        sessionId: v.optional(positiveIntegerSchema),
        closeSession: v.optional(positiveIntegerSchema),
    }),
    /**
     * One page's scan raster, read from `source` by range (`renderScanCleanupRasterFile`). `sessionId` reuses the
     * parsed source an `inspectScanCleanupPdf` session of the same revision opened; its `closeSession` ends both.
     */
    renderScanCleanupRaster: v.object({
        source: v.instance(Blob),
        request: SCAN_CLEANUP_RASTER_REQUEST_SCHEMA,
        sessionId: v.optional(positiveIntegerSchema),
    }),
    splitPages: v.object({
        data: pdfBytesSchema,
        instructions: SPLIT_PAGES_INSTRUCTIONS_SCHEMA,
    }),
    // `data` is the staged output; `sourceData` the document its text comes from.
    overlayText: v.object({
        data: pdfBytesSchema,
        sourceData: pdfBytesSchema,
        instructions: OVERLAY_TEXT_INSTRUCTIONS_SCHEMA,
    }),
    recompressImages: v.object({
        data: pdfBytesSchema,
        instructions: RECOMPRESS_IMAGES_INSTRUCTIONS_SCHEMA,
    }),
    replacePageImages: v.object({
        data: pdfBytesSchema,
        instructions: REPLACE_PAGE_IMAGES_INSTRUCTIONS_SCHEMA,
        replacementPdfs: v.array(pdfBytesSchema),
    }),
    /** No pages classifies every page. */
    classifyPageImages: v.object({
        source: v.instance(Blob),
        pages: v.array(positiveIntegerSchema),
    }),
    /** Optimize PDF's inspection, read from the document by range. */
    inspectPdfOptimize: blobSourceSchema,
    /** The plain SHA-256 of the whole document, read by range in bounded chunks. */
    sha256SourceFile: blobSourceSchema,
    /** Composed print (op 40) read from `source` by range, written to the store path `output` or returned when null. */
    printLayoutFile: v.object({
        source: v.instance(Blob),
        pageNumbers: v.array(positiveIntegerSchema),
        viewMode: v.picklist(['single', 'facing', 'facing-first-single']),
        orientation: v.picklist(['auto', 'portrait', 'landscape']),
        output: v.nullable(v.string()),
    }),
};

const workerRequestSchema = v.variant(
    'type',
    (Object.keys(workerRequestPayloadSchemas) as TBrowserPageOpsWorkerRequestType[]).map((type) =>
        v.object({
            id: workerRequestIdSchema,
            type: v.literal(type),
            payload: workerRequestPayloadSchemas[type],
        }),
    ),
);

const pageMutationResultSchema = v.object({
    data: pdfBytesSchema,
    pageCount: v.pipe(
        v.number(),
        v.check((value: number) => Number.isInteger(value)),
        v.minValue(1),
    ),
});
const annotationParseResultSchema = v.object({data: pdfBytesSchema});
// Whole rewritten PDF or incremental revision (`data` empty when unchanged) plus its CLI report.
const reportedPdfResultSchema = <TReport extends v.GenericSchema>(report: TReport) =>
    v.object({
        ...pageMutationResultSchema.entries,
        report,
    });
const pdfaMetadataReasonSchema = v.picklist(['present', 'absent', 'no-claim', 'too-large', 'malformed']);
const conformanceFactsSchema = v.object({
    isSigned: v.boolean(),
    isEncrypted: v.boolean(),
    isTagged: v.boolean(),
    hasAcroForm: v.boolean(),
    hasXfa: v.boolean(),
    needsRendering: v.nullable(v.boolean()),
    pdfaLevel: v.nullable(v.string()),
    pdfaMetadataReason: pdfaMetadataReasonSchema,
});
const sha256SourceFileResultSchema = v.object({
    sha256: v.pipe(v.string(), v.regex(/^[0-9a-f]{64}$/u)),
    byteLength: nonNegativeIntegerSchema,
});
const decryptFileResultSchema = v.union([
    v.object({
        format: v.literal(PDF_DECRYPT_OUTCOME_FORMAT),
        schemaVersion: v.literal(PDF_DECRYPT_OUTCOME_SCHEMA_VERSION),
        outcome: v.literal('opened'),
        wasEncrypted: v.literal(false),
        revision: v.null(),
    }),
    v.object({
        format: v.literal(PDF_DECRYPT_OUTCOME_FORMAT),
        schemaVersion: v.literal(PDF_DECRYPT_OUTCOME_SCHEMA_VERSION),
        outcome: v.literal('rewritten'),
        wasEncrypted: v.literal(true),
        revision: v.nullable(v.pipe(v.number(), v.safeInteger())),
        data: pdfBytesSchema,
    }),
]);
// The shared decoder enforces recursive bookmark depth and aggregate item budgets.
const catalogResultSchema = v.pipe(
    v.unknown(),
    v.transform((value) => decodeBrowserPdfCatalog(value)),
    v.check((value) => value !== null),
    v.transform((value) => value as IBrowserPdfCatalog),
);

const pageSizesTableSchema = v.pipe(
    v.object({
        pageCount: positiveIntegerSchema,
        pages: v.array(PDF_NATIVE_PAGE_GEOMETRY_PAGE_SCHEMA),
    }),
    v.check((value) => value.pages.length === value.pageCount),
    v.check((value) => value.pages.every((page, index) => page.pageNumber === index + 1)),
);

export const BROWSER_PAGE_OPS_WASM_FAILURE_SCHEMA = v.object({
    status: v.literal('failed'),
    error: NATIVE_ERROR_ENVELOPE_SCHEMA,
});
export type IBrowserPageOpsWasmFailure = v.InferOutput<typeof BROWSER_PAGE_OPS_WASM_FAILURE_SCHEMA>;
export function isBrowserPageOpsWasmFailure(value: unknown): value is IBrowserPageOpsWasmFailure {
    return (
        isRecord(value) && value.status === 'failed' && v.safeParse(BROWSER_PAGE_OPS_WASM_FAILURE_SCHEMA, value, {abortEarly: true}).success
    );
}

const workerResultSchemas = {
    textBoxAppearance: v.union([
        v.pipe(
            v.object({
                data: v.pipe(
                    pdfBytesSchema,
                    v.check((value) => value.byteLength > 0 && value.byteLength <= PDF_NATIVE_TEXT_BOX_APPEARANCE_LIMITS.outputBytes),
                ),
                textBoxes: v.unknown(),
            }),
            v.transform((value) => ({
                ...normalizePdfNativeTextBoxAppearanceMetadata({textBoxes: value.textBoxes}),
                data: value.data,
            })),
        ),
        BROWSER_PAGE_OPS_WASM_FAILURE_SCHEMA,
    ]),
    decrypt: v.union([decryptFileResultSchema, BROWSER_PAGE_OPS_WASM_FAILURE_SCHEMA]),
    printLayout: v.union([reportedPdfResultSchema(PDF_PRINT_LAYOUT_REPORT_SCHEMA), BROWSER_PAGE_OPS_WASM_FAILURE_SCHEMA]),
    printAppearances: v.union([reportedPdfResultSchema(PDF_PRINT_LAYOUT_REPORT_SCHEMA), BROWSER_PAGE_OPS_WASM_FAILURE_SCHEMA]),
    // `written`: the output's page count and length, and its bytes when the request named no file.
    pageStructure: v.union([
        v.object({
            status: v.literal('written'),
            pageCount: v.pipe(v.number(), v.integer(), v.minValue(1)),
            length: nonNegativeIntegerSchema,
            data: v.optional(pdfBytesSchema),
        }),
        v.object({status: v.literal('storage-full')}),
        BROWSER_PAGE_OPS_WASM_FAILURE_SCHEMA,
    ]),
    getPageGeometry: PAGE_GEOMETRY_SCHEMA,
    readPageCropStatuses: v.union([
        v.object({
            pages: v.array(
                v.object({
                    pageNumber: positiveIntegerSchema,
                    cropStatus: v.picklist(['uncropped', 'cropped', 'unknown']),
                }),
            ),
        }),
        BROWSER_PAGE_OPS_WASM_FAILURE_SCHEMA,
    ]),
    readPageSizes: v.union([pageSizesTableSchema, BROWSER_PAGE_OPS_WASM_FAILURE_SCHEMA]),
    appendAdmission: v.union([PDF_APPEND_ADMISSION_SCHEMA, BROWSER_PAGE_OPS_WASM_FAILURE_SCHEMA]),
    repairPageTree: v.union([pageMutationResultSchema, BROWSER_PAGE_OPS_WASM_FAILURE_SCHEMA]),
    parseAnnotations: annotationParseResultSchema,
    readCatalog: catalogResultSchema,
    conformance: conformanceFactsSchema,
    ocrTextVisibility: v.union([PDF_OCR_TEXT_VISIBILITY_REPORT_SCHEMA, BROWSER_PAGE_OPS_WASM_FAILURE_SCHEMA]),
    // Each record is the desktop page-size sidecar's; its reader decodes it.
    inspectScanCleanupPdf: v.union([
        v.object({
            pageCount: nonNegativeIntegerSchema,
            pages: v.array(v.custom<Record<string, unknown>>(isRecord)),
        }),
        BROWSER_PAGE_OPS_WASM_FAILURE_SCHEMA,
    ]),
    // `data` is the page's P6 PPM, header included, empty when it has no scan raster.
    renderScanCleanupRaster: v.union([
        v.pipe(
            v.object({
                data: pdfBytesSchema,
                report: SCAN_CLEANUP_RASTER_REPORT_SCHEMA,
            }),
            v.check(isFramedScanCleanupRaster),
        ),
        BROWSER_PAGE_OPS_WASM_FAILURE_SCHEMA,
    ]),
    splitPages: v.union([reportedPdfResultSchema(SCAN_CLEANUP_PAGE_OPS_REPORT_SCHEMA), BROWSER_PAGE_OPS_WASM_FAILURE_SCHEMA]),
    overlayText: v.union([reportedPdfResultSchema(SCAN_CLEANUP_PAGE_OPS_REPORT_SCHEMA), BROWSER_PAGE_OPS_WASM_FAILURE_SCHEMA]),
    recompressImages: v.union([reportedPdfResultSchema(RECOMPRESS_IMAGES_REPORT_SCHEMA), BROWSER_PAGE_OPS_WASM_FAILURE_SCHEMA]),
    replacePageImages: v.union([reportedPdfResultSchema(REPLACE_PAGE_IMAGES_REPORT_SCHEMA), BROWSER_PAGE_OPS_WASM_FAILURE_SCHEMA]),
    classifyPageImages: v.union([CLASSIFY_PAGE_IMAGES_REPORT_SCHEMA, BROWSER_PAGE_OPS_WASM_FAILURE_SCHEMA]),
    inspectPdfOptimize: v.union([INSPECT_PDF_OPTIMIZE_REPORT_SCHEMA, BROWSER_PAGE_OPS_WASM_FAILURE_SCHEMA]),
    sha256SourceFile: v.union([sha256SourceFileResultSchema, BROWSER_PAGE_OPS_WASM_FAILURE_SCHEMA]),
    printLayoutFile: v.union([
        v.object({
            status: v.literal('written'),
            pageCount: v.pipe(v.number(), v.integer(), v.minValue(1)),
            length: nonNegativeIntegerSchema,
            report: PDF_PRINT_LAYOUT_REPORT_SCHEMA,
            data: v.optional(pdfBytesSchema),
        }),
        v.object({status: v.literal('storage-full')}),
        BROWSER_PAGE_OPS_WASM_FAILURE_SCHEMA,
    ]),
};
type IBrowserPageOpsWorkerRequestMap = {
    [K in keyof typeof workerRequestPayloadSchemas]: v.InferOutput<(typeof workerRequestPayloadSchemas)[K]>;
};

type IBrowserPageOpsWorkerResultMap = {
    [K in keyof typeof workerResultSchemas]: v.InferOutput<(typeof workerResultSchemas)[K]>;
};

type TBrowserPageOpsWorkerRequestType = keyof IBrowserPageOpsWorkerRequestMap;
type TBrowserPageOpsWorkerRequest = {
    [K in TBrowserPageOpsWorkerRequestType]: {
        id: number;
        type: K;
        payload: IBrowserPageOpsWorkerRequestMap[K];
    };
}[TBrowserPageOpsWorkerRequestType];
type IBrowserPageOpsWorkerRequest<K extends TBrowserPageOpsWorkerRequestType = TBrowserPageOpsWorkerRequestType> = Extract<
    TBrowserPageOpsWorkerRequest,
    {type: K}
>;
type IPageMutationWorkerResult = v.InferOutput<typeof pageMutationResultSchema>;
type IBrowserPdfConformanceFacts = v.InferOutput<typeof conformanceFactsSchema>;
type TBrowserPageOpsWorkerResponse =
    | {
          [K in TBrowserPageOpsWorkerRequestType]: {
              id: number;
              type: K;
              ok: true;
              data: IBrowserPageOpsWorkerResultMap[K];
          };
      }[TBrowserPageOpsWorkerRequestType]
    | {
          id: number;
          ok: false;
          error: string;
      };

export function getBrowserPageOpsWorkerRequestId(value: unknown) {
    return isRecord(value) && isSafeWorkerRequestId(value.id) ? value.id : null;
}

export function parseBrowserPageOpsWorkerRequest(value: unknown): TBrowserPageOpsWorkerRequest | null {
    try {
        const result = v.safeParse(workerRequestSchema, value, {abortEarly: true});
        return result.success ? (result.output as TBrowserPageOpsWorkerRequest) : null;
    } catch {
        // Native mutation normalizers reject cross-field semantics at this wire boundary.
        return null;
    }
}

export {workerResultSchemas as BROWSER_PAGE_OPS_WORKER_RESULT_SCHEMAS};

export type {
    IBrowserPageOpsWorkerRequest,
    IBrowserPageOpsWorkerRequestMap,
    IBrowserPageOpsWorkerResultMap,
    IPageMutationWorkerResult,
    IBrowserPdfCatalogBookmark as IBrowserPdfCombineBookmarkEntry,
    IBrowserPdfCatalogPageLabelRange as IBrowserPdfCombinePageLabelRange,
    IBrowserPdfCatalog as IBrowserPdfCombineCatalog,
    IBrowserPdfConformanceFacts,
    TBrowserPageOpsWorkerRequest,
    TBrowserPageOpsWorkerRequestType,
    TBrowserPageOpsWorkerResponse,
    ICropMargins,
};
