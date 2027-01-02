import type { TDocumentRef } from '@contracts/documentRef';
import type { TDocumentRevisionToken } from '@contracts/documentRevision';
import type { TOcrModelCode } from '@contracts/ocrLanguages';
import type { TPageNumber } from '@contracts/pageNumbers';
import { SERIALIZABLE_ERROR_ENVELOPE_SCHEMA } from '@contracts/serializableError';
import type { TJobId, TRequestId } from '@contracts/shared';
import { isEpochMs, type TEpochMs } from '@contracts/timestamps';
import * as v from 'valibot';

export const OCR_ERROR_CODES = [
    'OCR_INVALID_PAYLOAD',
    'OCR_INTERNAL_ERROR',
    'OCR_QUEUE_BACKPRESSURE',
    'OCR_WORKER_UNAVAILABLE',
    'OCR_WORKER_MESSAGE_ERROR',
    'OCR_TOOLS_VALIDATION_FAILED',
    // The browser workspace's OCR: the browser lacks what the engine needs, the
    // document is above the browser's limit, a language model failed to
    // download, or the site's storage is full.
    'OCR_BROWSER_UNSUPPORTED',
    'OCR_DOCUMENT_TOO_LARGE',
    'OCR_MODEL_DOWNLOAD_FAILED',
    'OCR_STORAGE_QUOTA_EXCEEDED',
] as const;

export type TOcrErrorCode = (typeof OCR_ERROR_CODES)[number];

const epochMsSchema = v.custom<TEpochMs>(isEpochMs);

const ocrErrorDetailsSchema = v.object({
    timestamp: epochMsSchema,
    details: v.optional(v.string()),
});

export const OCR_ERROR_ENVELOPE_SCHEMA = v.object({
    ...SERIALIZABLE_ERROR_ENVELOPE_SCHEMA.entries,
    code: v.picklist(OCR_ERROR_CODES),
    message: v.string(),
    retryable: v.boolean(),
    details: ocrErrorDetailsSchema,
});
export type IOcrErrorEnvelope = v.InferOutput<typeof OCR_ERROR_ENVELOPE_SCHEMA>;

export type TOcrDiagnosticCode =
    | 'OCR_PREPROCESSING_UNAVAILABLE'
    | 'OCR_PREPROCESSING_FAILED'
    | 'OCR_PREPROCESSING_GEOMETRY_CHANGED'
    | 'OCR_SOURCE_DPI_LIMITED'
    | 'OCR_EXISTING_TEXT_SKIPPED'
    | 'OCR_EARLY_PRINT_UNAVAILABLE'
    | 'OCR_NO_TEXT_RECOGNIZED';

export interface IOcrDiagnostic {
    code: TOcrDiagnosticCode;
    severity: 'info' | 'warning';
    message: string;
    pageNumber?: TPageNumber;
}

export type TOcrCompletionOutcome = 'no-pages-to-process';

/** A single page request for an OCR job. */
export interface IOcrSearchablePdfPage {
    pageNumber: TPageNumber;
    languages: string[];
}

/** A scalar contiguous page span. The span is expanded only in bounded worker batches. */
export interface IOcrSearchablePdfPageRange {
    firstPage: number;
    lastPage: number;
}

export interface IOcrSearchablePdfAllPagesSelection {
    kind: 'all';
    pageCount: number;
    languages: string[];
}

export interface IOcrSearchablePdfRangeSelection {
    kind: 'range';
    firstPage: number;
    lastPage: number;
    languages: string[];
}

export interface IOcrSearchablePdfRangesSelection {
    kind: 'ranges';
    ranges: IOcrSearchablePdfPageRange[];
    languages: string[];
}

export interface IOcrSearchablePdfPagesSelection {
    kind: 'pages';
    pages: IOcrSearchablePdfPage[];
}

export type TOcrSearchablePdfPageSelection =
    | IOcrSearchablePdfAllPagesSelection
    | IOcrSearchablePdfRangeSelection
    | IOcrSearchablePdfRangesSelection
    | IOcrSearchablePdfPagesSelection;

/**
 * The legacy array form remains valid for current/sparse selections. New
 * all-page and contiguous-range requests use the scalar forms above.
 */
export type TOcrSearchablePdfPages = IOcrSearchablePdfPage[] | TOcrSearchablePdfPageSelection;

export const OCR_QUALITY_PROFILES = ['balanced', 'accurate', 'poor-scan'] as const;
export type TOcrQualityProfile = (typeof OCR_QUALITY_PROFILES)[number];
export const OCR_PREPROCESSING_MODES = ['off', 'clean'] as const;
export type TOcrPreprocessingMode = (typeof OCR_PREPROCESSING_MODES)[number];
export const OCR_TEXT_SUPERSESSION_POLICIES = ['missing-only', 'replace-evb', 'replace-all'] as const;
export type TOcrTextSupersessionPolicy = (typeof OCR_TEXT_SUPERSESSION_POLICIES)[number];

/** Replacing other apps' text needs an explicit acknowledgement at every OCR entry point. */
export const OCR_REPLACE_ALL_UNACKNOWLEDGED_PROBLEM = 'replace-all OCR requires replaceAllAcknowledged=true';

export function isOcrSupersessionAcknowledged(supersessionPolicy: unknown, replaceAllAcknowledged: unknown) {
    return supersessionPolicy !== 'replace-all' || replaceAllAcknowledged === true;
}

/**
 * Recognition options of one request. `normalizeOcrSearchablePdfOptions` in
 * `@contracts/ocrRequestValidation` is their one validator.
 */
export interface IOcrSearchablePdfOptions {
    renderDpi?: number;
    qualityProfile?: TOcrQualityProfile;
    preprocessingMode?: TOcrPreprocessingMode;
    pageSegmentationMode?: number;
    supersessionPolicy?: TOcrTextSupersessionPolicy;
    replaceAllAcknowledged?: boolean;
}

/** Recognition options a new OCR run starts with in the popup: automatic layout, no preprocessing. */
export const DEFAULT_OCR_RECOGNITION_OPTIONS = {
    qualityProfile: 'balanced',
    preprocessingMode: 'off',
} as const satisfies IOcrSearchablePdfOptions;

/** Recognition options the popup switches to when the Poor scan profile is chosen. */
export const POOR_SCAN_OCR_RECOGNITION_OPTIONS = {
    qualityProfile: 'poor-scan',
    preprocessingMode: 'clean',
} as const satisfies IOcrSearchablePdfOptions;

export type TOcrProgressPhase =
    'preparing' | 'model-prep' | 'pdf-prep' | 'dpi-inspection' | 'page-size-probing' | 'processing' | 'stopping' | 'merging' | 'indexing';

export interface IOcrModelDownloadProgress {
    languageCode: TOcrModelCode;
    receivedBytes: number;
    totalBytes: number;
    attempt: number;
    maxAttempts: number;
    retrying: boolean;
}

export interface IOcrProgress {
    requestId: TRequestId;
    currentPage: number;
    processedCount: number;
    totalPages: number;
    phase?: TOcrProgressPhase | undefined;
    phaseProgress?: number | undefined;
    activePages?: number[] | undefined;
    languageCode?: string | undefined;
    modelDownload?: IOcrModelDownloadProgress | undefined;
    status?: 'running' | 'success' | 'canceled' | 'failed' | undefined;
    error?: string | undefined;
}

export interface IOcrJobStartResult {
    started: boolean;
    jobId: TJobId;
    error?: string;
    installed?: string[];
    errors?: string[];
    errorEnvelope?: IOcrErrorEnvelope;
}

export interface IOcrCancelResult {
    canceled: boolean;
    stopping?: boolean;
    reason?: 'invalid-request' | 'not-found' | 'failed';
    error?: string;
    errorEnvelope?: IOcrErrorEnvelope;
}

export interface IOcrResultFileAckResult {
    cleaned: boolean;
    error?: string;
    errorEnvelope?: IOcrErrorEnvelope;
}

export type IOcrCompleteResult =
    | {
          requestId: TRequestId;
          success: false;
          errors: string[];
          outcome?: TOcrCompletionOutcome;
          pdfPath?: TDocumentRef;
          sourceDocumentRevisionToken?: TDocumentRevisionToken;
          resultSha256?: string;
          requiresCleanupAck?: boolean;
          diagnostics?: IOcrDiagnostic[];
          omittedCount?: number;
          errorEnvelope?: IOcrErrorEnvelope;
      }
    | {
          requestId: TRequestId;
          success: true;
          pdfPath: TDocumentRef;
          sourceDocumentRevisionToken: TDocumentRevisionToken;
          resultSha256: string;
          requiresCleanupAck: boolean;
          errors: string[];
          stopped?: { done: number; total: number };
          outcome?: TOcrCompletionOutcome;
          diagnostics?: IOcrDiagnostic[];
          omittedCount?: number;
          errorEnvelope?: IOcrErrorEnvelope;
      };
