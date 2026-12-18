import {
    normalizePdfNativeTextBoxAppearanceRequest,
    normalizePdfNativeTextBoxAppearanceMetadata,
    PDF_NATIVE_TEXT_BOX_APPEARANCE_LIMITS,
} from '@contracts/nativePdfMutations';
import { PDF_DECRYPT_PASSWORD_SCHEMA } from '@contracts/pdfDecryptSchemas';
import { PDF_DECRYPT_OUTCOME_FORMAT, PDF_DECRYPT_OUTCOME_SCHEMA_VERSION } from '@contracts/pdfPageOpsWire.generated';
import { NATIVE_ERROR_ENVELOPE_SCHEMA } from '@contracts/nativeErrors';
import { PDF_APPEND_ADMISSION_SCHEMA } from '@contracts/pdfAppendAdmission';
import type { ICropMargins } from '@contracts/shared';
import { PAGE_GEOMETRY_SCHEMA } from '@contracts/decodePageGeometry';
import { PDF_NATIVE_PAGE_GEOMETRY_PAGE_SCHEMA } from '@contracts/documentsPlatformFeatureNativePageSchemas';
import { PDF_PRINT_LAYOUT_REPORT_SCHEMA } from '@contracts/documentsPlatformFeatureSchemas';
import { decodeBrowserPdfCatalog } from '@contracts/browserPdfCatalog';
import type { IBrowserPdfCatalog } from '@contracts/browserPdfCatalog';
import { isRecord } from '@contracts/runtimeGuards';
import { PDF_OCR_TEXT_VISIBILITY_REPORT_SCHEMA, PDF_OCR_TEXT_VISIBILITY_WORKER_REQUEST_SCHEMA } from '@contracts/pdfOcrTextVisibility';
import { PDF_PAGE_DISPLAY_LIST_SCHEMA } from '@contracts/pdfPageDisplayList';
import { PDF_PAGE_IMAGE_REQUEST_SCHEMA, PDF_PAGE_IMAGE_RESULT_SCHEMA } from '@contracts/pdfPageImage';
import { PDF_VIEWER_DATA_SCHEMA, PDF_VIEWER_QUERY_SCHEMA } from '@contracts/pdfViewerData';
import * as v from 'valibot';

const positiveIntegerSchema = v.pipe(v.number(), v.safeInteger(), v.minValue(1));
const nonNegativeIntegerSchema = v.pipe(v.number(), v.safeInteger(), v.minValue(0));
const pdfBytesSchema = v.custom<Uint8Array>((value) => value instanceof Uint8Array);
const blobSourceSchema = v.object({ source: v.instance(Blob) });

const workerRequestPayloadSchemas = {
    textBoxAppearance: v.pipe(
        v.unknown(),
        v.transform((value) => normalizePdfNativeTextBoxAppearanceRequest(value)),
    ),
    /**
     * A page-structure edit the engine reads from `sources` by range and writes to the new file at the store
     * path `output`, or returns as bytes when `output` is null (a document the browser keeps in memory).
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
            v.object({ kind: v.literal('merge') }),
        ]),
        sources: v.pipe(v.array(v.instance(Blob)), v.minLength(1)),
        output: v.nullable(v.string()),
    }),
    getPageGeometry: v.object({
        source: v.instance(Blob),
        pageNumber: positiveIntegerSchema,
    }),
    /** One page's Rust PDF display list, read from `source` by range (`readPageDisplayList`). */
    readPageDisplayList: v.strictObject({
        source: v.instance(Blob),
        pageNumber: positiveIntegerSchema,
    }),
    /** One page `/Image` XObject decoded to straight-alpha RGBA8 by range (`decodePageImageFile`). */
    decodePageImage: v.strictObject({
        source: v.instance(Blob),
        request: PDF_PAGE_IMAGE_REQUEST_SCHEMA,
    }),
    /** One viewer metadata or text query, read from `source` by range (`readViewerData`). */
    readViewerData: v.strictObject({
        source: v.instance(Blob),
        query: PDF_VIEWER_QUERY_SCHEMA,
    }),
    /** Reads and incremental passes take their document as a Blob the engine reads by range. */
    readPageSizes: blobSourceSchema,
    appendAdmission: blobSourceSchema,
    repairPageTree: blobSourceSchema,
    parseAnnotations: blobSourceSchema,
    readCatalog: blobSourceSchema,
    conformance: blobSourceSchema,
    decrypt: v.object({
        source: v.instance(Blob),
        password: PDF_DECRYPT_PASSWORD_SCHEMA,
    }),
    ocrTextVisibility: PDF_OCR_TEXT_VISIBILITY_WORKER_REQUEST_SCHEMA,
    /** Composed print read from `source` by range, written to the store path `output` or returned when null. */
    printLayoutFile: v.object({
        source: v.instance(Blob),
        pageNumbers: v.array(positiveIntegerSchema),
        viewMode: v.picklist(['single', 'facing', 'facing-first-single']),
        orientation: v.picklist(['auto', 'portrait', 'landscape']),
        output: v.nullable(v.string()),
    }),
};

const pageMutationResultSchema = v.object({
    data: pdfBytesSchema,
    pageCount: v.pipe(
        v.number(),
        v.check((value: number) => Number.isInteger(value)),
        v.minValue(1),
    ),
});
const annotationParseResultSchema = v.object({ data: pdfBytesSchema });
const pdfaMetadataReasonSchema = v.picklist(['present', 'absent', 'no-claim', 'too-large', 'malformed']);
const conformanceFactsSchema = v.object({
    isSigned: v.boolean(),
    isEncrypted: v.boolean(),
    isTagged: v.boolean(),
    hasAcroForm: v.boolean(),
    hasXfa: v.boolean(),
    hasAcroFormFields: v.nullable(v.boolean()),
    needsRendering: v.nullable(v.boolean()),
    pdfaLevel: v.nullable(v.string()),
    pdfaMetadataReason: pdfaMetadataReasonSchema,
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

const readPageDisplayListResultSchema = v.strictObject({
    commands: v.nullable(PDF_PAGE_DISPLAY_LIST_SCHEMA),
});

export const BROWSER_PAGE_OPS_WASM_FAILURE_SCHEMA = v.object({
    status: v.literal('failed'),
    error: NATIVE_ERROR_ENVELOPE_SCHEMA,
});
export type IBrowserPageOpsWasmFailure = v.InferOutput<typeof BROWSER_PAGE_OPS_WASM_FAILURE_SCHEMA>;
export function isBrowserPageOpsWasmFailure(value: unknown): value is IBrowserPageOpsWasmFailure {
    return (
        isRecord(value) &&
        value.status === 'failed' &&
        v.safeParse(BROWSER_PAGE_OPS_WASM_FAILURE_SCHEMA, value, { abortEarly: true }).success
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
                ...normalizePdfNativeTextBoxAppearanceMetadata({ textBoxes: value.textBoxes }),
                data: value.data,
            })),
        ),
        BROWSER_PAGE_OPS_WASM_FAILURE_SCHEMA,
    ]),
    decrypt: v.union([decryptFileResultSchema, BROWSER_PAGE_OPS_WASM_FAILURE_SCHEMA]),
    // `written`: the output's page count and length, and its bytes when the request named no file.
    pageStructure: v.union([
        v.object({
            status: v.literal('written'),
            pageCount: v.pipe(v.number(), v.integer(), v.minValue(1)),
            length: nonNegativeIntegerSchema,
            data: v.optional(pdfBytesSchema),
        }),
        v.object({ status: v.literal('storage-full') }),
        BROWSER_PAGE_OPS_WASM_FAILURE_SCHEMA,
    ]),
    getPageGeometry: PAGE_GEOMETRY_SCHEMA,
    readPageSizes: v.union([pageSizesTableSchema, BROWSER_PAGE_OPS_WASM_FAILURE_SCHEMA]),
    readPageDisplayList: v.union([readPageDisplayListResultSchema, BROWSER_PAGE_OPS_WASM_FAILURE_SCHEMA]),
    decodePageImage: v.union([PDF_PAGE_IMAGE_RESULT_SCHEMA, BROWSER_PAGE_OPS_WASM_FAILURE_SCHEMA]),
    readViewerData: v.union([PDF_VIEWER_DATA_SCHEMA, BROWSER_PAGE_OPS_WASM_FAILURE_SCHEMA]),
    appendAdmission: v.union([PDF_APPEND_ADMISSION_SCHEMA, BROWSER_PAGE_OPS_WASM_FAILURE_SCHEMA]),
    repairPageTree: v.union([pageMutationResultSchema, BROWSER_PAGE_OPS_WASM_FAILURE_SCHEMA]),
    parseAnnotations: annotationParseResultSchema,
    readCatalog: catalogResultSchema,
    conformance: conformanceFactsSchema,
    ocrTextVisibility: v.union([PDF_OCR_TEXT_VISIBILITY_REPORT_SCHEMA, BROWSER_PAGE_OPS_WASM_FAILURE_SCHEMA]),
    printLayoutFile: v.union([
        v.object({
            status: v.literal('written'),
            pageCount: v.pipe(v.number(), v.integer(), v.minValue(1)),
            length: nonNegativeIntegerSchema,
            report: PDF_PRINT_LAYOUT_REPORT_SCHEMA,
            data: v.optional(pdfBytesSchema),
        }),
        v.object({ status: v.literal('storage-full') }),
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
type IBrowserPdfConformanceFacts = v.InferOutput<typeof conformanceFactsSchema>;

export { workerResultSchemas as BROWSER_PAGE_OPS_WORKER_RESULT_SCHEMAS };

export type {
    IBrowserPageOpsWorkerRequestMap,
    IBrowserPageOpsWorkerResultMap,
    IBrowserPdfCatalog as IBrowserPdfCombineCatalog,
    IBrowserPdfConformanceFacts,
    TBrowserPageOpsWorkerRequestType,
    ICropMargins,
};
