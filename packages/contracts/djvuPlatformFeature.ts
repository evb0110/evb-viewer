import type { TDocumentRef } from '@contracts/documentRef';
import type {
    IDjvuConvertOptions,
    IDjvuConvertResult,
    IDjvuInfo,
    IDjvuJobStartHandle,
    IDjvuOpenResult,
    IDjvuOutlineItem,
    IDjvuPagePreview,
    IDjvuPagePreviewOptions,
    IDjvuPageSize,
    IDjvuPageSourceInfo,
    IDjvuPrintOptions,
    IDjvuPrintResult,
    IDjvuProgress,
    IDjvuSizeEstimate,
    IDjvuTextSearchOptions,
    TDocumentOutputJobState,
} from '@contracts/electronApiDjvu';
import type { TPageNumber } from '@contracts/pageNumbers';
import type { IPdfSearchProgress, IPdfSearchResponse } from '@contracts/search';
import type { TJobId, TRequestId } from '@contracts/shared';

export interface IDjvuCapability {
    startOpenForViewing: (path: TDocumentRef, requestId: TRequestId) => Promise<IDjvuJobStartHandle>;
    releaseViewingPath: (path: TDocumentRef) => Promise<void>;
    startConvertToPdf: (source: TDocumentRef, output: TDocumentRef, options: IDjvuConvertOptions) => Promise<IDjvuJobStartHandle>;
    printDjvuPath: (path: TDocumentRef, options: IDjvuPrintOptions) => Promise<IDjvuPrintResult>;
    cancel: (jobId: TJobId) => Promise<{ canceled: boolean }>;
    getJobState: (jobId: TJobId) => Promise<TDocumentOutputJobState | null>;
    cancelPagePreview: (requestId: TRequestId) => Promise<{ canceled: boolean }>;
    searchText: (path: TDocumentRef, query: string, options: IDjvuTextSearchOptions) => Promise<IPdfSearchResponse>;
    cancelTextSearch: (requestId: TRequestId) => Promise<{ canceled: boolean }>;
    getInfo: (path: TDocumentRef) => Promise<IDjvuInfo>;
    getPageSourceInfo: (path: TDocumentRef, pageNumber: number) => Promise<IDjvuPageSourceInfo>;
    getPageSizes: (path: TDocumentRef) => Promise<IDjvuPageSize[]>;
    getPageText?: (path: TDocumentRef, pageNumber: number) => Promise<string>;
    getOutline?: (path: TDocumentRef) => Promise<IDjvuOutlineItem[]>;
    renderPagePreview: (path: TDocumentRef, page: TPageNumber, options?: IDjvuPagePreviewOptions) => Promise<IDjvuPagePreview>;
    estimateSizes: (path: TDocumentRef) => Promise<IDjvuSizeEstimate[]>;
    cleanupTemp: (path: TDocumentRef) => Promise<void>;
    onProgress: (callback: (payload: IDjvuProgress) => void) => () => void;
    onConvertComplete: (callback: (payload: IDjvuConvertResult) => void) => () => void;
    onOpenComplete: (callback: (payload: IDjvuOpenResult) => void) => () => void;
    onTextSearchProgress: (callback: (payload: IPdfSearchProgress) => void) => () => void;
    onMenuConvertToPdf: (callback: () => void) => () => void;
}
