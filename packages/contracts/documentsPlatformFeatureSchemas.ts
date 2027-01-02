import type { TNativeAnnotationDeleteEffects } from '@contracts/nativePdfSaveReport';
import {
    PDF_PRINT_LAYOUT_MAX_WARNING_SAMPLES,
    type IPdfPrintLayoutReportWire,
    type TPdfPrintAnnotationOmissionReasonWire,
} from '@contracts/pdfPageOpsWire.generated';
import type { IPdfNativeAnnotationIdentityBinding, IPdfOptimizeSettings, TPdfOptimizePreset } from '@contracts/electronApiDocuments';
import type { IInspectPdfOptimizeReport } from '@contracts/browserPageOpsWriters';
import { parseDocumentRef, type TDocumentRef } from '@contracts/documentRef';
import { parseDocumentRevisionToken, type IDocumentRevisionInfo } from '@contracts/documentRevision';
import type { IPdfValidationResult } from '@contracts/pdfConformance';
import type { ITypedStagedArtifact } from '@contracts/stagedArtifacts';
import type { INativeErrorEnvelope } from '@contracts/nativeErrors';
import { parseRequestId, type TRequestId } from '@contracts/shared';
import * as v from 'valibot';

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
const documentRevisionTokenSchema = v.pipe(
    v.string('expectedDocumentRevisionToken must be valid'),
    v.check((value) => parseDocumentRevisionToken(value) !== null, 'expectedDocumentRevisionToken must be valid'),
    v.transform((value) => parseDocumentRevisionToken(value) ?? fail('expectedDocumentRevisionToken must be valid')),
);
const nonNegativeSafeInteger = v.pipe(v.number(), v.safeInteger(), v.minValue(0));
const positiveSafeInteger = v.pipe(v.number(), v.safeInteger(), v.minValue(1));

export const cancelRequestArgs = v.strictTuple([requestIdSchema]);
export const captureOptimizeDraftSampleArgs = v.strictTuple([
    documentRefSchema,
    positiveSafeInteger,
    requestIdSchema,
    documentRevisionTokenSchema,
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

export type TPdfPrintAnnotationOmissionReason = TPdfPrintAnnotationOmissionReasonWire;
export type TPdfPrintLayoutWarning = v.InferOutput<typeof PDF_PRINT_LAYOUT_WARNING_SCHEMA>;
export type IPdfPrintLayoutReport = v.InferOutput<typeof PDF_PRINT_LAYOUT_REPORT_SCHEMA> & IPdfPrintLayoutReportWire;

export interface IPdfPrintLayoutReportEvent {
    requestId: TRequestId;
    layoutReport: IPdfPrintLayoutReport;
}

export interface IApplicationMenuDocumentState {
    hasDocument: boolean;
    interactive?: boolean;
    canSave: boolean;
    supportsSaveAs?: boolean;
    canSaveAs?: boolean;
    supportsRepairSave?: boolean;
    canRepairSave?: boolean;
    supportsOptimizePdf?: boolean;
    canOptimizePdf?: boolean;
    supportsPrint?: boolean;
    canPrint?: boolean;
    supportsExportDocx?: boolean;
    canExportDocx?: boolean;
    isExportingDocx?: boolean;
    supportsRasterExport?: boolean;
    canExportRaster?: boolean;
    canUndo?: boolean;
    canRedo?: boolean;
    canNavigateBack?: boolean;
    canNavigateForward?: boolean;
    supportsPdfMutation?: boolean;
    canMutatePages?: boolean;
    selectedPageCount?: number;
    totalPages?: number;
    canOpenOcr?: boolean;
    canOpenScanCleanup?: boolean;
    supportsTextReview?: boolean;
    showTextReview?: boolean;
    supportsContinuousScroll?: boolean;
    canContinuousScroll?: boolean;
    continuousScroll?: boolean;
    supportsViewMode?: boolean;
    viewMode?: 'single' | 'facing' | 'facing-first-single';
    supportsViewRotation?: boolean;
    viewRotation?: 0 | 90 | 180 | 270;
    isActualSizeActive?: boolean;
    isFitWidthActive?: boolean;
    isFitHeightActive?: boolean;
    canToggleAssistant?: boolean;
    canCreatePane?: boolean;
    canMaximizePane?: boolean;
    isPaneMaximized?: boolean;
    penTabletMode?: boolean;
    canCloseTab?: boolean;
    canTransferActiveTab?: boolean;
}

export type TProtectedOriginalReason = 'signed-original' | 'incomplete-original';

export type TDocumentSaveFailureReason =
    | 'user-canceled'
    | 'validation-failed'
    | 'working-copy-missing'
    | 'original-changed'
    | TProtectedOriginalReason
    // The document as it was opened, which a write such as restoring original text-box appearances reads, is gone.
    | 'source-unavailable'
    | 'write-failed'
    | 'refresh-failed'
    | 'unsupported'
    | 'stale'
    | 'unknown';

export interface IDocumentSaveSuccessResult {
    ok: true;
    externalWriteCommitted: boolean;
    workingCopyRefreshed: boolean;
    documentRevision?: IDocumentRevisionInfo;
    validation?: IPdfValidationResult | null;
    warning?: {
        reason: 'refresh-failed';
        message: string;
    };
}

export interface IDocumentSaveFailureResult {
    ok: false;
    reason: TDocumentSaveFailureReason;
    keptFilePath?: string;
    message?: string;
    externalWriteCommitted?: boolean | null;
    validation?: IPdfValidationResult | null;
}

export type TDocumentSaveResult = IDocumentSaveSuccessResult | IDocumentSaveFailureResult;

/**
 * `not-smaller`: the best copy the preset could make was not smaller than the
 * document, so nothing was written; `optimizedBytes` is that copy's size.
 */
export type TPdfOptimizeOutcome = 'saved' | 'not-smaller' | 'invalid' | 'cancelled';

export interface IPdfOptimizeOptions {
    preset: TPdfOptimizePreset;
    settings?: Partial<IPdfOptimizeSettings>;
    /** Explicitly acknowledge and remove PDF/A conformance when optimizing a PDF/A archive. */
    removePdfa?: boolean;
}

/** What an optimization changed, by kind of rewrite. */
export interface IPdfOptimizeDiagnostics {
    replacedPages: number;
    recompressedImages: number;
    flateConvertedImages: number;
    losslessJpegStripped: number;
    losslessBilevelReencoded: number;
    thumbnailsStripped: number;
    /** The first changed one-based pages, for choosing a preview page. */
    changedPageNumbers: number[];
}

interface IPdfOptimizeSizes {
    preset: TPdfOptimizePreset;
    originalBytes: number | null;
    optimizedBytes: number | null;
    /** Pages whose images were re-encoded; the rest kept their own content. */
    optimizedPages: number | null;
    pageCount: number | null;
    diagnostics?: IPdfOptimizeDiagnostics;
}

export interface IPdfOptimizeResult extends IPdfOptimizeSizes {
    outcome: TPdfOptimizeOutcome;
    path: TDocumentRef | null;
    validation: IPdfValidationResult | null;
    /**
     * The copy was saved at `path`, but opening it in place of the document
     * failed; the document stays as it was.
     */
    adoptionFailed?: boolean;
}

/**
 * A prepared optimization. Only `ready` stages a candidate: a valid copy
 * strictly smaller than the document, which `saveOptimizedPdfCandidate`
 * saves and `discardOptimizedPdfCandidate` removes.
 */
export type IPdfOptimizeCandidateResult =
    | ({
          outcome: 'ready';
          candidateId: string;
          validation: IPdfValidationResult;
      } & IPdfOptimizeSizes)
    | ({
          outcome: 'not-smaller' | 'invalid' | 'cancelled';
          validation: IPdfValidationResult | null;
      } & IPdfOptimizeSizes);

/** The document read for choosing a preset: the page-ops inspection, and its size. */
export interface IPdfOptimizeInspection extends Omit<IInspectPdfOptimizeReport, 'format'> {
    fileBytes: number;
    /** Detected PDF/A conformance level when the source declares one, or null. */
    pdfaLevel?: string | null;
}

/** One page of the document and of its candidate, rendered at the same size. */
export interface IPdfOptimizePreviewPair {
    pageNumber: number;
    width: number;
    height: number;
    originalPng: Uint8Array;
    optimizedPng: Uint8Array;
}

export interface IPdfOptimizeDraftSample {
    pageNumber: number;
    dpi: number;
    width: number;
    height: number;
    png: Uint8Array;
}

export interface IPdfNativeNoteTextSaveResult {
    applied: boolean;
    documentRevision?: IDocumentRevisionInfo;
    validation: IPdfValidationResult | null;
    reason?: 'original-changed' | 'source-unavailable' | TProtectedOriginalReason;
    keptFilePath?: string;
    // As in a structured save result: whether the file was written.
    externalWriteCommitted?: boolean | null;
    nativeMutationPostconditionsVerified?: true;
    identityBindings?: IPdfNativeAnnotationIdentityBinding[];
    error?: INativeErrorEnvelope;
    stagedOutput?: ITypedStagedArtifact;
    annotationDeleteEffects?: TNativeAnnotationDeleteEffects;
}

export type IPdfNativeSaveResult = IPdfNativeNoteTextSaveResult;
