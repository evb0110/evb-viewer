import { PDF_NATIVE_ANNOTATION_DELETE_EFFECTS_SCHEMA } from '@contracts/nativePdfSaveReport';
import {
    PDF_PRINT_LAYOUT_MAX_WARNING_SAMPLES,
    type IPdfPrintLayoutReportWire,
    type TPdfPrintAnnotationOmissionReasonWire,
} from '@contracts/pdfPageOpsWire.generated';
import {
    FILE_STAT_RESULT_SCHEMA,
    type IDocumentDirectOpenRequest,
    MANAGED_TEMP_FILE_HANDLE_SCHEMA,
    OPEN_BATCH_PROGRESS_SCHEMA,
    PDF_OPTIMIZE_MAX_CHANGED_PAGE_NUMBERS,
    PDF_OPTIMIZE_PRESET_SCHEMA,
    PDF_OPTIMIZE_DRAFT_MAX_DIMENSION,
    PDF_OPTIMIZE_PREVIEW_MAX_BYTES,
    PDF_OPTIMIZE_PREVIEW_MAX_DIMENSION,
    PDF_OPTIMIZE_PROGRESS_SCHEMA,
    PDF_OPTIMIZE_SETTINGS_OVERRIDES_SCHEMA,
} from '@contracts/electronApiDocuments';
import { INSPECT_PDF_OPTIMIZE_REPORT_SCHEMA } from '@contracts/browserPageOpsWriters';
import { parseDocumentRef, type TDocumentRef } from '@contracts/documentRef';
import { parseDocumentRevisionToken } from '@contracts/documentRevision';
import { isPdfDecryptPassword, PDF_DECRYPT_PASSWORD_MAX_BYTES } from '@contracts/pdfDecryptSchemas';
import {
    PDF_OPENING_GEOMETRY_SCHEMA,
    PDF_NATIVE_PAGE_GEOMETRY_SCHEMA,
    PDF_NATIVE_PAGE_SIZES_EXACT_OPTIONS_SCHEMA,
    PDF_PAGE_DISPLAY_LIST_OPTIONS_SCHEMA,
    PDF_PAGE_DISPLAY_LIST_RESULT_SCHEMA,
    PDF_PAGE_IMAGE_OPTIONS_SCHEMA,
    PDF_VIEWER_DATA_OPTIONS_SCHEMA,
} from '@contracts/documentsPlatformFeatureNativePageSchemas';
import { PDF_PAGE_IMAGE_RESULT_SCHEMA } from '@contracts/pdfPageImage';
import { PDF_VIEWER_DATA_SCHEMA } from '@contracts/pdfViewerData';
import {
    normalizePdfNativeAnnotationIdentityBindings,
    normalizePdfNativeModifiedAt,
    normalizePdfNativeMutationSet,
} from '@contracts/nativePdfMutations';
import { PDF_PAGE_LABEL_STYLE_VALUES } from '@contracts/pdfPageLabels';
import { OPEN_FILE_RESULT_SCHEMA } from '@contracts/pdfOpenFileSchemas';
import { PDF_VALIDATION_RESULT_SCHEMA } from '@contracts/pdfConformance';
import { PDF_DATA_PRINT_OPTIONS_SCHEMA, PDF_PATH_PRINT_OPTIONS_SCHEMA } from '@contracts/pdfPathPrintOptions';
import { PDF_VALIDATION_PATH_ARGS_SCHEMA } from '@contracts/pdfValidationPathArgs';
import {
    PDF_REVISION_OPTIONS_SCHEMA,
    PDF_SAVE_AS_OPTIONS_SCHEMA,
    PDF_NATIVE_STAGED_COMMIT_OPTIONS_SCHEMA,
} from '@contracts/documentsPersistenceSchemas';
import { TYPED_STAGED_ARTIFACT_SCHEMA } from '@contracts/stagedArtifacts';
import { isNativeErrorEnvelope } from '@contracts/nativeErrors';
import type { INativeErrorEnvelope } from '@contracts/nativeErrors';
import { parseLeaseId, parseRequestId, type TRequestId } from '@contracts/shared';
import { parseEpochMs } from '@contracts/timestamps';
import * as v from 'valibot';
import { isPlainObject } from 'es-toolkit/predicate';

function fail(message: string): never {
    throw new Error(message);
}

const documentRefSchema = v.pipe(
    v.string('path must be an absolute document reference'),
    v.check((value) => parseDocumentRef(value) !== null, 'path must be an absolute document reference'),
    v.transform((value) => parseDocumentRef(value) ?? fail('path must be an absolute document reference')),
);
const requestIdSchema = v.pipe(
    v.string('requestId must be a non-empty request ID'),
    v.check((value) => parseRequestId(value) !== null, 'requestId must be a non-empty request ID'),
    v.transform((value) => parseRequestId(value) ?? fail('requestId must be a non-empty request ID')),
);
const leaseIdSchema = v.pipe(
    v.string('leaseId must be a non-empty lease ID'),
    v.check((value) => parseLeaseId(value) !== null, 'leaseId must be a non-empty lease ID'),
    v.transform((value) => parseLeaseId(value) ?? fail('leaseId must be a non-empty lease ID')),
);
const documentRevisionTokenSchema = v.pipe(
    v.string('expectedDocumentRevisionToken must be valid'),
    v.check((value) => parseDocumentRevisionToken(value) !== null, 'expectedDocumentRevisionToken must be valid'),
    v.transform((value) => parseDocumentRevisionToken(value) ?? fail('expectedDocumentRevisionToken must be valid')),
);
const epochMsSchema = v.pipe(
    v.number(),
    v.safeInteger(),
    v.minValue(0),
    v.transform((value) => parseEpochMs(value) ?? fail('invalid timestamp')),
);
const positiveEpochMsSchema = v.pipe(
    v.number(),
    v.safeInteger(),
    v.minValue(1),
    v.transform((value) => parseEpochMs(value) ?? fail('invalid timestamp')),
);
const nonNegativeSafeInteger = v.pipe(v.number(), v.safeInteger(), v.minValue(0));
const positiveSafeInteger = v.pipe(v.number(), v.safeInteger(), v.minValue(1));
const finiteNumber = v.pipe(v.number(), v.finite());
const uint8ArraySchema = v.custom<Uint8Array>((value): value is Uint8Array => value instanceof Uint8Array);
const recentFileSchema = v.message(
    v.object({
        originalPath: documentRefSchema,
        backend: v.exactOptional(v.picklist(['electron', 'browser'])),
        fileName: v.string(),
        timestamp: epochMsSchema,
        fileSize: v.exactOptional(v.pipe(finiteNumber, v.minValue(0))),
        modifiedAt: v.exactOptional(epochMsSchema),
        unavailable: v.exactOptional(v.boolean()),
    }),
    'invalid recent file',
);

const pdfPathSchema = v.strictTuple([documentRefSchema]);
const requestIdArgs = v.strictTuple([requestIdSchema]);
const leaseIdArgs = v.strictTuple([leaseIdSchema]);
const optionalDocumentRefSchema = v.optional(
    v.pipe(
        v.nullish(documentRefSchema),
        v.transform((value) => value ?? undefined),
    ),
);
const optionalRequestIdSchema = v.optional(
    v.pipe(
        v.nullish(requestIdSchema),
        v.transform((value) => value ?? undefined),
    ),
);
const optionalRevisionOptionsSchema = v.optional(
    v.pipe(
        v.nullish(PDF_REVISION_OPTIONS_SCHEMA),
        v.transform((value) => value ?? undefined),
    ),
);
const pdfDecryptPasswordSchema = v.pipe(
    v.string(),
    v.check((value: string) => isPdfDecryptPassword(value), `password exceeds the ${PDF_DECRYPT_PASSWORD_MAX_BYTES}-byte limit`),
);
const optionalPasswordSchema = v.optional(
    v.pipe(
        v.nullish(pdfDecryptPasswordSchema),
        v.transform((value) => value ?? undefined),
    ),
);
const optionalFileNameSchema = v.optional(
    v.pipe(
        v.nullish(v.string()),
        v.transform((value) => value ?? undefined),
    ),
);
const saveAsOptionsOrUndefinedSchema = v.pipe(
    v.nullish(PDF_SAVE_AS_OPTIONS_SCHEMA),
    v.transform((value) => value ?? undefined),
);
const optionalNativeStagedCommitOptionsSchema = v.optional(
    v.pipe(
        v.nullish(PDF_NATIVE_STAGED_COMMIT_OPTIONS_SCHEMA),
        v.transform((value) => value ?? undefined),
    ),
);
const optionalDataPrintOptionsSchema = v.optional(
    v.pipe(
        v.nullish(PDF_DATA_PRINT_OPTIONS_SCHEMA),
        v.transform((value) => value ?? undefined),
    ),
);
const optionalPathPrintOptionsSchema = v.optional(
    v.pipe(
        v.nullish(PDF_PATH_PRINT_OPTIONS_SCHEMA),
        v.transform((value) => value ?? undefined),
    ),
);
const optionsForceCombineSchema = v.object({
    forceCombine: v.exactOptional(v.boolean()),
    matchImagePageWidths: v.exactOptional(v.boolean()),
});

// A strict object alone admits an array or a Map: every key is optional.
export const DOCUMENT_DIRECT_OPEN_REQUEST_SCHEMA = v.pipe(
    v.custom<Record<string, unknown>>(isPlainObject, 'open request must be a plain object'),
    v.strictObject({
        password: v.exactOptional(pdfDecryptPasswordSchema),
        recordRecent: v.exactOptional(v.boolean()),
    }),
);
const openDocumentDirectArgs = v.pipe(
    v.strictTuple([documentRefSchema, v.optional(DOCUMENT_DIRECT_OPEN_REQUEST_SCHEMA)]),
    v.transform((args) => (args[1] === undefined ? ([args[0]] as [TDocumentRef]) : (args as [TDocumentRef, IDocumentDirectOpenRequest]))),
);
const openDocumentDirectBatchArgs = v.pipe(
    v.strictTuple([v.array(documentRefSchema), optionalRequestIdSchema, v.optional(optionsForceCombineSchema)]),
    v.transform(
        (args) =>
            args as [TDocumentRef[], (TRequestId | undefined)?, ({ forceCombine?: boolean; matchImagePageWidths?: boolean } | undefined)?],
    ),
);
const createWorkingCopyFromDataArgs = v.strictTuple([v.string(), uint8ArraySchema, optionalDocumentRefSchema, optionalPasswordSchema]);
const createWorkingCopyFromPathArgs = v.strictTuple([documentRefSchema, optionalDocumentRefSchema, optionalPasswordSchema]);
const cancelOpenBatchArgs = requestIdArgs;
const cancelRequestArgs = requestIdArgs;
const keptOriginalArgs = pdfPathSchema;

const savePdfAsArgs = v.strictTuple([documentRefSchema, saveAsOptionsOrUndefinedSchema, optionalRevisionOptionsSchema]);
const savePdfDialogArgs = v.strictTuple([v.string()]);
const pathArgs = (_fieldName: string) => pdfPathSchema;
const readFileArgs = pdfPathSchema;
const statFileArgs = pdfPathSchema;
const readFileRangeArgs = v.strictTuple([documentRefSchema, nonNegativeSafeInteger, nonNegativeSafeInteger]);
const managedHandleArgs = pdfPathSchema;
const releaseManagedHandleArgs = leaseIdArgs;
const openingGeometryArgs = pdfPathSchema;
const pageSizesArgs = v.strictTuple([documentRefSchema, PDF_NATIVE_PAGE_SIZES_EXACT_OPTIONS_SCHEMA]);
const pageDisplayListArgs = v.strictTuple([documentRefSchema, PDF_PAGE_DISPLAY_LIST_OPTIONS_SCHEMA]);
const pageImageArgs = v.strictTuple([documentRefSchema, PDF_PAGE_IMAGE_OPTIONS_SCHEMA]);
const writeFileArgs = v.strictTuple([documentRefSchema, uint8ArraySchema, optionalRevisionOptionsSchema]);
const restoreDocumentRevisionArgs = v.strictTuple([documentRefSchema, documentRevisionTokenSchema, optionalRevisionOptionsSchema]);
const retainDocumentRevisionsArgs = v.strictTuple([documentRefSchema, v.pipe(v.array(documentRevisionTokenSchema), v.maxLength(256))]);
const pinDocumentRevisionArgs = v.strictTuple([documentRefSchema, documentRevisionTokenSchema]);
const releasePinnedDocumentRevisionArgs = v.strictTuple([documentRefSchema]);
const replaceWorkingCopyArgs = v.strictTuple([documentRefSchema, documentRefSchema, optionalRevisionOptionsSchema]);
const saveFileStructuredArgs = v.strictTuple([documentRefSchema, optionalRevisionOptionsSchema]);
const repairPdfArgs = saveFileStructuredArgs;
const optimizeInteractionArgs = saveFileStructuredArgs;
const optimizeOptionsSchema = v.object({
    preset: PDF_OPTIMIZE_PRESET_SCHEMA,
    settings: v.exactOptional(PDF_OPTIMIZE_SETTINGS_OVERRIDES_SCHEMA),
    /** Explicitly acknowledge and remove PDF/A conformance when optimizing a PDF/A archive. */
    removePdfa: v.exactOptional(v.boolean()),
});
const optimizeAsCopyArgs = v.strictTuple([
    documentRefSchema,
    optimizeOptionsSchema,
    optionalRequestIdSchema,
    optionalRevisionOptionsSchema,
]);
// Main keeps candidates in a map by this id; it never names a file.
const optimizeCandidateIdSchema = v.pipe(
    v.string('candidateId must be a non-empty candidate ID'),
    v.minLength(1, 'candidateId must be a non-empty candidate ID'),
    v.maxLength(128, 'candidateId must be a non-empty candidate ID'),
);
const inspectOptimizationArgs = saveFileStructuredArgs;
const prepareOptimizedCandidateArgs = optimizeAsCopyArgs;
const saveOptimizedCandidateArgs = v.strictTuple([documentRefSchema, optimizeCandidateIdSchema, optionalRevisionOptionsSchema]);
const discardOptimizedCandidateArgs = v.strictTuple([optimizeCandidateIdSchema]);
const captureOptimizeDraftSampleArgs = v.strictTuple([
    documentRefSchema,
    positiveSafeInteger,
    requestIdSchema,
    documentRevisionTokenSchema,
]);
const renderOptimizedPreviewPairArgs = v.strictTuple([documentRefSchema, optimizeCandidateIdSchema, positiveSafeInteger]);

// Native mutation normalizers canonicalize PDF dates, identities, and cross-field mutation semantics.
const applyNativeMutationsArgs = v.strictTuple([
    documentRefSchema,
    v.pipe(
        v.unknown(),
        v.transform((value) => normalizePdfNativeMutationSet(value, 'mutations')),
    ),
    v.pipe(
        v.string(),
        v.transform((value) => normalizePdfNativeModifiedAt(value, 'modifiedAt')),
    ),
    v.pipe(
        v.nullish(PDF_REVISION_OPTIONS_SCHEMA),
        v.transform((value) => value ?? fail('applyPdfNativeMutationsToWorkingCopy requires revisionOptions')),
    ),
]);
const stagedArtifactSchema = v.message(TYPED_STAGED_ARTIFACT_SCHEMA, 'stagedOutput must be a typed staged artifact');
const commitNativeMutationsArgs = v.pipe(
    v.strictTuple([documentRefSchema, stagedArtifactSchema, optionalNativeStagedCommitOptionsSchema]),
    v.transform(
        (args) =>
            (args[2] === undefined ? [args[0], args[1]] : args) as [
                TDocumentRef,
                v.InferOutput<typeof stagedArtifactSchema>,
                (v.InferOutput<typeof PDF_NATIVE_STAGED_COMMIT_OPTIONS_SCHEMA> | undefined)?,
            ],
    ),
);
const cloneStagedNativeMutationArgs = v.strictTuple([stagedArtifactSchema, optionalDocumentRefSchema]);
const replaceWorkingCopyFromStagedNativeMutationArgs = v.strictTuple([
    documentRefSchema,
    stagedArtifactSchema,
    v.pipe(
        v.nullish(PDF_REVISION_OPTIONS_SCHEMA),
        v.transform((value) => value ?? fail('replaceWorkingCopyFromStagedPdfNativeMutation requires revisionOptions')),
    ),
]);

const printPdfDataArgs = v.strictTuple([uint8ArraySchema, optionalFileNameSchema, optionalDataPrintOptionsSchema]);
const pdfConformanceOptionsSchema = v.object({ purpose: v.exactOptional(v.picklist(['full', 'save-restrictions'])) });
const optionalPdfConformanceOptionsSchema = v.optional(
    v.pipe(
        v.nullish(pdfConformanceOptionsSchema),
        v.transform((value) => value ?? undefined),
    ),
);
const pdfPathArgs = v.strictTuple([documentRefSchema, optionalPdfConformanceOptionsSchema]);
const printPdfPathArgs = v.strictTuple([documentRefSchema, optionalFileNameSchema, optionalPathPrintOptionsSchema]);

const revisionInfoSchema = v.object({
    version: v.literal(1),
    token: documentRevisionTokenSchema,
    documentRef: documentRefSchema,
    authority: v.picklist(['electron-working-copy', 'browser-document-store']),
    contentRevision: nonNegativeSafeInteger,
    mintedAt: positiveEpochMsSchema,
});
const documentRevisionEventSchema = v.object({
    ...revisionInfoSchema.entries,
    previousToken: v.exactOptional(documentRevisionTokenSchema),
    reason: v.picklist([
        'open',
        'write',
        'replace-working-copy',
        'page-ops',
        'ocr-apply',
        'save-sync',
        'native-mutation',
        'browser-handle-refresh',
        'unknown',
    ]),
});
const menuDocumentStateSchema = v.union([
    v.boolean(),
    v.looseObject({
        hasDocument: v.boolean('state must include boolean hasDocument and canSave fields'),
        interactive: v.exactOptional(v.boolean()),
        canSave: v.boolean('state must include boolean hasDocument and canSave fields'),
        supportsSaveAs: v.exactOptional(v.boolean()),
        canSaveAs: v.exactOptional(v.boolean()),
        supportsRepairSave: v.exactOptional(v.boolean()),
        canRepairSave: v.exactOptional(v.boolean()),
        supportsOptimizePdf: v.exactOptional(v.boolean()),
        canOptimizePdf: v.exactOptional(v.boolean()),
        supportsPrint: v.exactOptional(v.boolean()),
        canPrint: v.exactOptional(v.boolean()),
        supportsExportDocx: v.exactOptional(v.boolean()),
        canExportDocx: v.exactOptional(v.boolean()),
        isExportingDocx: v.exactOptional(v.boolean()),
        supportsRasterExport: v.exactOptional(v.boolean()),
        canExportRaster: v.exactOptional(v.boolean()),
        canUndo: v.exactOptional(v.boolean()),
        canRedo: v.exactOptional(v.boolean()),
        canNavigateBack: v.exactOptional(v.boolean()),
        canNavigateForward: v.exactOptional(v.boolean()),
        supportsPdfMutation: v.exactOptional(v.boolean()),
        canMutatePages: v.exactOptional(v.boolean()),
        selectedPageCount: v.exactOptional(nonNegativeSafeInteger),
        totalPages: v.exactOptional(nonNegativeSafeInteger),
        canOpenOcr: v.exactOptional(v.boolean()),
        canOpenScanCleanup: v.exactOptional(v.boolean()),
        supportsTextReview: v.exactOptional(v.boolean()),
        showTextReview: v.exactOptional(v.boolean()),
        supportsContinuousScroll: v.exactOptional(v.boolean()),
        canContinuousScroll: v.exactOptional(v.boolean()),
        continuousScroll: v.exactOptional(v.boolean()),
        supportsViewMode: v.exactOptional(v.boolean()),
        viewMode: v.exactOptional(v.picklist(['single', 'facing', 'facing-first-single'])),
        supportsViewRotation: v.exactOptional(v.boolean()),
        viewRotation: v.exactOptional(v.picklist([0, 90, 180, 270])),
        isActualSizeActive: v.exactOptional(v.boolean()),
        isFitWidthActive: v.exactOptional(v.boolean()),
        isFitHeightActive: v.exactOptional(v.boolean()),
        canToggleAssistant: v.exactOptional(v.boolean()),
        canCreatePane: v.exactOptional(v.boolean()),
        canMaximizePane: v.exactOptional(v.boolean()),
        isPaneMaximized: v.exactOptional(v.boolean()),
        penTabletMode: v.exactOptional(v.boolean()),
        canCloseTab: v.exactOptional(v.boolean()),
        canTransferActiveTab: v.exactOptional(v.boolean()),
    }),
]);
const nonNegativeInteger = v.pipe(v.number(), v.safeInteger(), v.minValue(0));

const documentSaveFailureReasons = [
    'user-canceled',
    'validation-failed',
    'working-copy-missing',
    'original-changed',
    // The document as it was opened, which a write such as restoring original text-box appearances reads, is gone.
    'source-unavailable',
    'write-failed',
    'refresh-failed',
    'unsupported',
    'stale',
    'unknown',
] as const;
const unsupportedReasons = [
    'unsupported-backend',
    'missing-browser-permission',
    'user-canceled',
    'not-implemented',
    'requires-native-backend',
] as const;
const documentSaveWarningSchema = v.object({
    reason: v.literal('refresh-failed'),
    message: v.string(),
});
const documentSaveResultSchema = v.variant('ok', [
    v.object({
        ok: v.literal(true),
        externalWriteCommitted: v.boolean(),
        workingCopyRefreshed: v.boolean(),
        documentRevision: v.exactOptional(revisionInfoSchema),
        validation: v.exactOptional(v.nullable(PDF_VALIDATION_RESULT_SCHEMA)),
        warning: v.exactOptional(documentSaveWarningSchema),
    }),
    v.object({
        ok: v.literal(false),
        reason: v.picklist(documentSaveFailureReasons),
        keptFilePath: v.exactOptional(v.string()),
        message: v.exactOptional(v.string()),
        externalWriteCommitted: v.exactOptional(v.nullable(v.boolean())),
        validation: v.exactOptional(v.nullable(PDF_VALIDATION_RESULT_SCHEMA)),
    }),
]);
export const PDF_PRINT_ANNOTATION_OMISSION_REASONS = [
    'unsupported-widget',
    'ambiguous-widget-state',
    'unsupported-annotation',
    'invalid-geometry',
    'invalid-appearance',
] as const satisfies readonly TPdfPrintAnnotationOmissionReasonWire[];

export const PDF_PRINT_LAYOUT_WARNING_SCHEMA = v.strictObject({
    code: v.literal('annotation-appearance-omitted'),
    pageNumber: positiveSafeInteger,
    annotationIndex: positiveSafeInteger,
    reason: v.picklist(PDF_PRINT_ANNOTATION_OMISSION_REASONS),
});

export const PDF_PRINT_LAYOUT_REPORT_SCHEMA = v.pipe(
    v.strictObject({
        omittedAnnotationCount: nonNegativeSafeInteger,
        warnings: v.pipe(v.array(PDF_PRINT_LAYOUT_WARNING_SCHEMA), v.maxLength(PDF_PRINT_LAYOUT_MAX_WARNING_SAMPLES)),
    }),
    v.check((value) => value.warnings.length <= value.omittedAnnotationCount),
);
export const PDF_PRINT_LAYOUT_REPORT_EVENT_SCHEMA = v.object(
    {
        requestId: v.pipe(
            v.string('print layout report event requestId must be a non-empty bounded string'),
            v.minLength(1, 'print layout report event requestId must be a non-empty bounded string'),
            v.maxLength(128, 'print layout report event requestId must be a non-empty bounded string'),
            v.check((value) => parseRequestId(value) !== null, 'print layout report event requestId must be a non-empty bounded string'),
            v.transform((value) => parseRequestId(value) as TRequestId),
        ),
        layoutReport: PDF_PRINT_LAYOUT_REPORT_SCHEMA,
    },
    'print layout report event must be an object',
);
export type TPdfPrintAnnotationOmissionReason = TPdfPrintAnnotationOmissionReasonWire;
export type TPdfPrintLayoutWarning = v.InferOutput<typeof PDF_PRINT_LAYOUT_WARNING_SCHEMA>;
export type IPdfPrintLayoutReport = v.InferOutput<typeof PDF_PRINT_LAYOUT_REPORT_SCHEMA> & IPdfPrintLayoutReportWire;
export type IPdfPrintLayoutReportEvent = v.InferOutput<typeof PDF_PRINT_LAYOUT_REPORT_EVENT_SCHEMA>;

const printResultSchema = v.object({
    success: v.boolean(),
    canceled: v.exactOptional(v.boolean()),
    error: v.exactOptional(v.string()),
    unsupportedReason: v.exactOptional(v.picklist(unsupportedReasons)),
    layoutReport: v.exactOptional(PDF_PRINT_LAYOUT_REPORT_SCHEMA),
});
const nullableCountSchema = v.nullable(nonNegativeSafeInteger);
/**
 * `not-smaller`: the best copy the preset could make was not smaller than the
 * document, so nothing was written; `optimizedBytes` is that copy's size.
 */
export const PDF_OPTIMIZE_OUTCOMES = ['saved', 'not-smaller', 'invalid', 'cancelled'] as const;
/** What an optimization changed, by kind of rewrite. */
const optimizeDiagnosticsSchema = v.object({
    replacedPages: nonNegativeSafeInteger,
    recompressedImages: nonNegativeSafeInteger,
    flateConvertedImages: nonNegativeSafeInteger,
    losslessJpegStripped: nonNegativeSafeInteger,
    losslessBilevelReencoded: nonNegativeSafeInteger,
    thumbnailsStripped: nonNegativeSafeInteger,
    /** The first changed one-based pages, for choosing a preview page. */
    changedPageNumbers: v.pipe(v.array(positiveSafeInteger), v.maxLength(PDF_OPTIMIZE_MAX_CHANGED_PAGE_NUMBERS)),
});
const optimizeSizesEntries = {
    preset: PDF_OPTIMIZE_PRESET_SCHEMA,
    originalBytes: nullableCountSchema,
    optimizedBytes: nullableCountSchema,
    /** Pages whose images were re-encoded; the rest kept their own content. */
    optimizedPages: nullableCountSchema,
    pageCount: nullableCountSchema,
    diagnostics: v.exactOptional(optimizeDiagnosticsSchema),
};
const optimizeResultSchema = v.object({
    outcome: v.picklist(PDF_OPTIMIZE_OUTCOMES),
    path: v.nullable(documentRefSchema),
    validation: v.nullable(PDF_VALIDATION_RESULT_SCHEMA),
    ...optimizeSizesEntries,
    /**
     * The copy was saved at `path`, but opening it in place of the document
     * failed; the document stays as it was.
     */
    adoptionFailed: v.exactOptional(v.boolean()),
});
/**
 * A prepared optimization. Only `ready` stages a candidate: a valid copy
 * strictly smaller than the document, which `saveOptimizedPdfCandidate`
 * saves and `discardOptimizedPdfCandidate` removes.
 */
const optimizeCandidateResultSchema = v.variant('outcome', [
    v.object({
        outcome: v.literal('ready'),
        candidateId: optimizeCandidateIdSchema,
        validation: PDF_VALIDATION_RESULT_SCHEMA,
        ...optimizeSizesEntries,
    }),
    v.object({
        outcome: v.picklist(['not-smaller', 'invalid', 'cancelled']),
        validation: v.nullable(PDF_VALIDATION_RESULT_SCHEMA),
        ...optimizeSizesEntries,
    }),
]);
/** The document read for choosing a preset: the page-ops inspection, and its size. */
const optimizeInspectionSchema = v.object({
    ...v.omit(INSPECT_PDF_OPTIMIZE_REPORT_SCHEMA, ['format']).entries,
    fileBytes: nonNegativeSafeInteger,
    /** Detected PDF/A conformance level when the source declares one, or null. */
    pdfaLevel: v.exactOptional(v.nullable(v.string())),
});
const previewDimensionSchema = v.pipe(positiveSafeInteger, v.maxValue(PDF_OPTIMIZE_PREVIEW_MAX_DIMENSION));
/** One page of the document and of its candidate, rendered at the same size. */
const optimizePreviewPairSchema = v.pipe(
    v.object({
        pageNumber: positiveSafeInteger,
        width: previewDimensionSchema,
        height: previewDimensionSchema,
        originalPng: uint8ArraySchema,
        optimizedPng: uint8ArraySchema,
    }),
    v.check(
        (pair) => pair.originalPng.byteLength + pair.optimizedPng.byteLength <= PDF_OPTIMIZE_PREVIEW_MAX_BYTES,
        `preview pair exceeds ${PDF_OPTIMIZE_PREVIEW_MAX_BYTES} bytes`,
    ),
);
const draftDimensionSchema = v.pipe(positiveSafeInteger, v.maxValue(PDF_OPTIMIZE_DRAFT_MAX_DIMENSION));
const optimizeDraftSampleSchema = v.strictObject({
    pageNumber: positiveSafeInteger,
    dpi: v.pipe(v.number(), v.finite(), v.gtValue(0)),
    width: draftDimensionSchema,
    height: draftDimensionSchema,
    png: v.pipe(uint8ArraySchema, v.minLength(1), v.maxLength(PDF_OPTIMIZE_PREVIEW_MAX_BYTES)),
});
const stagedOutputSchema = v.message(TYPED_STAGED_ARTIFACT_SCHEMA, 'invalid staged native PDF output');
/** Why a native write refused, when the refusal is the document's state rather than a writer failure. */
const NATIVE_SAVE_REFUSAL_REASONS = ['original-changed', 'source-unavailable'] as const satisfies ReadonlyArray<
    (typeof documentSaveFailureReasons)[number]
>;
const nativeErrorEnvelopeSchema: v.GenericSchema<unknown, INativeErrorEnvelope> = v.custom<INativeErrorEnvelope>(
    isNativeErrorEnvelope,
    'invalid native PDF save result',
);
const nativeSaveResultSchema = v.object({
    applied: v.boolean(),
    documentRevision: v.exactOptional(revisionInfoSchema),
    validation: v.nullable(PDF_VALIDATION_RESULT_SCHEMA),
    reason: v.exactOptional(v.picklist(NATIVE_SAVE_REFUSAL_REASONS)),
    keptFilePath: v.exactOptional(v.string()),
    // As in a structured save result: whether the file was written.
    externalWriteCommitted: v.exactOptional(v.nullable(v.boolean())),
    nativeMutationPostconditionsVerified: v.exactOptional(v.literal(true, 'invalid native PDF save result')),
    identityBindings: v.exactOptional(
        v.pipe(
            v.unknown(),
            v.transform((value) => normalizePdfNativeAnnotationIdentityBindings(value, 'identityBindings', { errorKind: 'error' })),
        ),
    ),
    error: v.exactOptional(nativeErrorEnvelopeSchema),
    stagedOutput: v.exactOptional(stagedOutputSchema),
    annotationDeleteEffects: v.exactOptional(PDF_NATIVE_ANNOTATION_DELETE_EFFECTS_SCHEMA),
});
const conformanceResultSchema = v.object({
    isSigned: v.boolean(),
    isEncrypted: v.boolean(),
    isTagged: v.boolean(),
    pdfaLevel: v.nullable(v.string()),
    hasAcroForm: v.boolean(),
    hasXfa: v.boolean(),
    hasAcroFormFields: v.exactOptional(v.nullable(v.boolean())),
    needsRendering: v.exactOptional(v.nullable(v.boolean())),
    canIncrementalSave: v.boolean(),
    saveRestrictions: v.array(v.string()),
});
const pdfPageLabelRangesResult = v.array(
    v.object({
        startPage: positiveSafeInteger,
        style: v.nullable(v.picklist(PDF_PAGE_LABEL_STYLE_VALUES)),
        prefix: v.string(),
        startNumber: positiveSafeInteger,
    }),
);

const cancellationResult = v.object({ canceled: v.boolean() });
const revisionResult = revisionInfoSchema;
const nullableDocumentRefResult = v.nullable(documentRefSchema);
const nullableStringResult = v.nullable(v.string());
const recentFilesResult = v.array(recentFileSchema);
const validationResult = PDF_VALIDATION_RESULT_SCHEMA;
const documentSaveResult = documentSaveResultSchema;
const optimizeResult = optimizeResultSchema;
const optimizeCandidateResult = optimizeCandidateResultSchema;
const optimizeInspectionResult = optimizeInspectionSchema;
const optimizeDraftSampleResult = v.nullable(optimizeDraftSampleSchema);
const optimizePreviewPairResult = v.nullable(optimizePreviewPairSchema);
const nativeSaveResult = nativeSaveResultSchema;
const openingGeometryResult = v.nullable(PDF_OPENING_GEOMETRY_SCHEMA);
const pageSizesResult = PDF_NATIVE_PAGE_GEOMETRY_SCHEMA;
const pageDisplayListResult = PDF_PAGE_DISPLAY_LIST_RESULT_SCHEMA;
const pageImageResult = PDF_PAGE_IMAGE_RESULT_SCHEMA;
const viewerDataArgs = v.strictTuple([documentRefSchema, PDF_VIEWER_DATA_OPTIONS_SCHEMA]);
const viewerDataResult = PDF_VIEWER_DATA_SCHEMA;
const managedHandleResult = MANAGED_TEMP_FILE_HANDLE_SCHEMA;
const fileStatResult = FILE_STAT_RESULT_SCHEMA;
const booleanResult = v.boolean();
const bytesResult = uint8ArraySchema;
const noPayload = v.undefined();
const menuStateArgs = v.strictTuple([menuDocumentStateSchema]);
const documentRevisionArgs = pdfPathSchema;
const documentRevisionEvent = documentRevisionEventSchema;
const optimizeProgress = PDF_OPTIMIZE_PROGRESS_SCHEMA;
const openBatchProgress = OPEN_BATCH_PROGRESS_SCHEMA;
const nonNegativeIntegerSchema = nonNegativeInteger;

const readPdfPageLabelRangesArgs = pdfPathSchema;
const pdfOpeningPageResult = v.nullable(v.pipe(v.number(), v.safeInteger(), v.minValue(1)));

export {
    applyNativeMutationsArgs,
    booleanResult,
    bytesResult,
    cancelOpenBatchArgs,
    cancellationResult,
    cancelRequestArgs,
    captureOptimizeDraftSampleArgs,
    keptOriginalArgs,
    cloneStagedNativeMutationArgs,
    commitNativeMutationsArgs,
    conformanceResultSchema as conformanceResult,
    createWorkingCopyFromDataArgs,
    createWorkingCopyFromPathArgs,
    discardOptimizedCandidateArgs,
    documentRevisionArgs,
    documentRevisionEvent,
    documentSaveResult,
    fileStatResult,
    inspectOptimizationArgs,
    managedHandleArgs,
    managedHandleResult,
    menuStateArgs,
    nativeSaveResult,
    noPayload,
    nonNegativeIntegerSchema as nonNegativeInteger,
    nullableDocumentRefResult,
    nullableStringResult,
    openBatchProgress,
    openDocumentDirectArgs,
    openDocumentDirectBatchArgs,
    OPEN_FILE_RESULT_SCHEMA as openFileResult,
    optimizeAsCopyArgs,
    optimizeCandidateResult,
    optimizeInspectionResult,
    optimizeDraftSampleResult,
    optimizeInteractionArgs,
    optimizePreviewPairResult,
    optimizeProgress,
    optimizeResult,
    openingGeometryArgs,
    openingGeometryResult,
    pageDisplayListArgs,
    pageDisplayListResult,
    pageImageArgs,
    pageImageResult,
    viewerDataArgs,
    viewerDataResult,
    pageSizesArgs,
    pageSizesResult,
    pathArgs,
    pdfOpeningPageResult,
    pdfPageLabelRangesResult,
    pdfPathArgs,
    PDF_VALIDATION_PATH_ARGS_SCHEMA as pdfValidationPathArgs,
    pinDocumentRevisionArgs,
    prepareOptimizedCandidateArgs,
    printResultSchema as printResult,
    printPdfDataArgs,
    printPdfPathArgs,
    readFileArgs,
    readFileRangeArgs,
    readPdfPageLabelRangesArgs,
    recentFilesResult,
    releaseManagedHandleArgs,
    releasePinnedDocumentRevisionArgs,
    renderOptimizedPreviewPairArgs,
    repairPdfArgs,
    replaceWorkingCopyArgs,
    replaceWorkingCopyFromStagedNativeMutationArgs,
    restoreDocumentRevisionArgs,
    retainDocumentRevisionsArgs,
    revisionResult,
    saveFileStructuredArgs,
    saveOptimizedCandidateArgs,
    savePdfAsArgs,
    savePdfDialogArgs,
    statFileArgs,
    validationResult,
    writeFileArgs,
};

export type IPdfOptimizeResult = v.InferOutput<typeof optimizeResultSchema>;
export type IPdfOptimizeOptions = v.InferOutput<typeof optimizeOptionsSchema>;
export type IPdfOptimizeDiagnostics = v.InferOutput<typeof optimizeDiagnosticsSchema>;
export type IPdfOptimizeCandidateResult = v.InferOutput<typeof optimizeCandidateResultSchema>;
export type IPdfOptimizeInspection = v.InferOutput<typeof optimizeInspectionSchema>;
export type IPdfOptimizeDraftSample = v.InferOutput<typeof optimizeDraftSampleSchema>;
export type IPdfOptimizePreviewPair = v.InferOutput<typeof optimizePreviewPairSchema>;
export type IPdfNativeNoteTextSaveResult = v.InferOutput<typeof nativeSaveResultSchema>;
export type IPdfNativeSaveResult = IPdfNativeNoteTextSaveResult;
export type TDocumentSaveResult = v.InferOutput<typeof documentSaveResultSchema>;
export type TDocumentSaveFailureReason =
    v.InferOutput<typeof documentSaveResultSchema> extends infer TOutput
        ? TOutput extends {
              ok: false;
              reason: infer TReason;
          }
            ? TReason
            : never
        : never;
export type IDocumentSaveSuccessResult = Extract<TDocumentSaveResult, { ok: true }>;
export type IDocumentSaveFailureResult = Extract<TDocumentSaveResult, { ok: false }>;
export type IApplicationMenuDocumentState = Extract<v.InferOutput<typeof menuDocumentStateSchema>, Record<string, unknown>>;
