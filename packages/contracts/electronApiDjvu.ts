import type { TDjvuPdfExportStrategy } from '@contracts/djvuConversionPolicy';
import type { TDocumentOpenErrorEnvelope } from '@contracts/documentOpenErrors';
import type { TDocumentRef } from '@contracts/documentRef';
import type { IExpectedOutcome, IFailureReceipt } from '@contracts/diagnostics/failureReceipt';
import type { TPageNumber } from '@contracts/pageNumbers';
import type { TSearchResultOffset } from '@contracts/search';
import type { TJobId, TRequestId } from '@contracts/shared';
import type { TEpochMs } from '@contracts/timestamps';

export type { TDjvuPdfExportStrategy } from '@contracts/djvuConversionPolicy';

export interface IDjvuPageSize {
    width: number;
    height: number;
    dpi: number;
}

export interface IDjvuPageSourceInfo {
    pageCount: number;
    pageNumber: TPageNumber;
    pageSize: IDjvuPageSize;
    sourceSize?: number;
    sourceModifiedAt?: TEpochMs;
}

export interface IDjvuPagePreview {
    bytes: Uint8Array;
    width: number;
    height: number;
}

export interface IDjvuPagePreviewOptions {
    previewPriority?: number;
    previewRequestId?: TRequestId;
    subsample?: number;
    targetWidthPx?: number;
    targetHeightPx?: number;
}

export interface IDjvuTextSearchOptions {
    resultOffset?: TSearchResultOffset;
    requestId: TRequestId;
    pageCount: number;
    matchCase?: boolean;
    wholeWord?: boolean;
    useRegex?: boolean;
}

export interface IDjvuConvertOptions {
    jobId?: TJobId;
    subsample?: number;
    preserveBookmarks?: boolean;
    pdfStrategy?: TDjvuPdfExportStrategy;
    requestId?: TRequestId;
    documentRef?: TDocumentRef;
    hostTier?: 'low' | 'medium' | 'high';
}

export interface IDjvuPrintOptions {
    fileName?: string;
    pageNumbers?: TPageNumber[];
    viewMode: 'single' | 'facing' | 'facing-first-single';
    orientation: 'auto' | 'portrait' | 'landscape';
    requestId?: TRequestId;
    subsample?: number;
    pdfStrategy?: TDjvuPdfExportStrategy;
}

export interface IDjvuInfo {
    pageCount: number;
    sourceDpi: number;
    hasBookmarks: boolean;
    hasText: boolean;
    metadata: Record<string, string>;
}

export interface IDjvuSizeEstimate {
    subsample: number;
    label: string;
    description: string;
    resultingDpi: number;
    estimatedBytes: number;
}

export interface IDjvuOutlineItem {
    title: string;
    pageNumber: TPageNumber | null;
    children: IDjvuOutlineItem[];
}

export interface IDjvuProgress {
    jobId: TJobId;
    requestId?: TRequestId;
    documentRef?: TDocumentRef;
    phase: 'converting' | 'assembling' | 'bookmarks' | 'optimizing' | 'loading' | 'printing';
    status?: 'running' | 'success' | 'canceled' | 'failed';
    current?: number;
    total?: number;
    percent: number;
    error?: string;
}

export interface IDjvuOpenResult {
    success: boolean;
    pageCount?: number;
    pageSourceInfo?: IDjvuPageSourceInfo;
    source?: {
        sourceSize: number;
        sourceModifiedAt: TEpochMs;
    };
    jobId?: TJobId;
    requestId?: TRequestId;
    error?: string;
    // Why the open was refused, for the renderer to localize; `error` keeps the diagnostic text.
    errorEnvelope?: TDocumentOpenErrorEnvelope;
    failure?: IFailureReceipt;
    expected?: IExpectedOutcome;
}

export interface IDjvuConvertResult {
    success: boolean;
    pdfPath?: TDocumentRef;
    jobId?: TJobId;
    requestId?: TRequestId;
    documentRef?: TDocumentRef;
    // The source page sizes the conversion read, so its PDF opens without reading them again.
    // Unusable sizes leave the open without this profile; the export itself stands.
    pageSizes?: IDjvuPageSize[];
    notice?: 'source-text-not-preserved';
    error?: string;
    failure?: IFailureReceipt;
    expected?: IExpectedOutcome;
}

export interface IDjvuPrintResult {
    success: boolean;
    canceled?: boolean;
    jobId?: TJobId;
    error?: string;
    // A platform without a print dialog of its own (the browser) returns the
    // prepared PDF for the workspace to print; desktop prints it itself.
    printablePdfPath?: TDocumentRef;
}

export interface IDjvuJobStartHandle {
    jobId: TJobId;
    requestId: TRequestId;
}

type TDjvuDocumentOutputOperation = 'djvu-convert' | 'djvu-open' | 'djvu-print';

export type TDocumentOutputJobState =
    | {
          jobId: TJobId;
          operation: TDjvuDocumentOutputOperation;
          status: 'queued' | 'running';
          progress: IDjvuProgress;
          updatedAtMs: TEpochMs;
      }
    | {
          jobId: TJobId;
          operation: TDjvuDocumentOutputOperation;
          status: 'handoff';
          artifactPath: TDocumentRef;
          progress: IDjvuProgress;
          updatedAtMs: TEpochMs;
      }
    | {
          jobId: TJobId;
          operation: TDjvuDocumentOutputOperation;
          status: 'completed';
          artifactPath?: TDocumentRef;
          progress: IDjvuProgress;
          updatedAtMs: TEpochMs;
      }
    | {
          jobId: TJobId;
          operation: TDjvuDocumentOutputOperation;
          status: 'canceled' | 'failed';
          error?: string;
          failure?: IFailureReceipt;
          expected?: IExpectedOutcome;
          progress: IDjvuProgress;
          updatedAtMs: TEpochMs;
      };
