import type { TDocumentRef } from '@contracts/documentRef';
import type { TRequestId } from '@contracts/shared';
import type { TDocumentRevisionToken } from '@contracts/documentRevision';
import type {
    IOcrDiagnostic,
    TOcrCompletionOutcome,
    TOcrErrorCode,
    TOcrProgressPhase,
    IOcrModelDownloadProgress,
    TOcrPreprocessingMode,
    TOcrQualityProfile,
    TOcrTextSupersessionPolicy,
} from '@contracts/electronApiOcr';

export type TOcrPageRange = 'all' | 'current' | 'custom';

export interface IOcrSettings {
    pageRange: TOcrPageRange;
    customRange: string;
    selectedLanguages: string[];
    qualityProfile: TOcrQualityProfile;
    preprocessingMode: TOcrPreprocessingMode;
    pageSegmentationMode: number | null;
    supersessionPolicy: TOcrTextSupersessionPolicy;
}

export interface IOcrUiProgress {
    isRunning: boolean;
    status?: 'idle' | 'running' | 'cancel-requested' | 'cancelled';
    /** The running job's stage; `null` once no run is active. */
    phase: TOcrProgressPhase | null;
    currentPage: number;
    totalPages: number;
    processedCount: number;
    phaseProgress: number | null;
    modelDownload?: IOcrModelDownloadProgress | undefined;
}

export interface IOcrSearchablePdfResult {
    requestId: TRequestId;
    pdfPath: TDocumentRef;
    sourceDocumentRevisionToken: TDocumentRevisionToken;
    requiresCleanupAck: boolean;
}

export interface IOcrResults {
    pages: Map<number, string>;
    languages: string[];
    completedAt: number | null;
    searchablePdfResult: IOcrSearchablePdfResult | null;
}

/** How many errors and how many diagnostics a run report keeps; the rest are counted. */
export const MAX_OCR_RUN_REPORT_ITEMS = 50;

/**
 * The last finished run as the backend reported it: its counts and its
 * errors and diagnostics, bounded. `useOcr` owns it and clears it when the
 * next run starts; the OCR panel presenter clears it through `useOcr` when
 * the working-copy path changes. The assistant's `ocr.status` snapshot reads it whole from
 * `useOcr`, through the OCR panel presenter, as `lastRun` (`outcome`, counts,
 * bounded `errors` and `diagnostics`, `omittedCount`) beside the model
 * download counters of `IOcrUiProgress.modelDownload`.
 */
export interface IOcrRunReport {
    requestId: TRequestId;
    success: boolean;
    outcome: TOcrCompletionOutcome | null;
    errorCode: TOcrErrorCode | null;
    processedCount: number;
    totalPages: number;
    errors: string[];
    diagnostics: IOcrDiagnostic[];
    /** Errors and diagnostics past the bound, not kept. */
    omittedCount: number;
}
