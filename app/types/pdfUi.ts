import type { IPdfValidationResult, TPdfSaveMode } from '@contracts/pdfConformance';
import type { IPdfSearchExcerpt, IPdfSearchResult, ISearchMatchOptions } from '@contracts/search';
import type { IPdfBookmarkEntry } from '@contracts/pdfBookmarkEntry';
import type { IOcrWord } from '@contracts/shared';
import type { TNativeAnnotationDeleteEffects } from '@contracts/nativePdfSaveReport';
import type { TDocumentRef } from '@contracts/documentRef';
import type { IDocumentRevisionInfo, TDocumentRevisionToken } from '@contracts/documentRevision';
import type { TDocumentSaveFailureReason, IPdfNativeAnnotationIdentityBinding } from '@contracts/electronApiDocuments';
import type { TOcrIndexRotation } from '@contracts/ocrIndex';
import { pageNumberToPageIndex, type TPageIndex } from '@contracts/pageNumbers';
import type { IDocumentPageRange } from '@app/modules/document-viewer/public/pageSource';

export type TPdfBookmarkChangeHistoryMode = 'record' | 'reset';

export interface IPdfBookmarkChangePayload {
    bookmarks: IPdfBookmarkEntry[];
    dirty: boolean;
    history?: TPdfBookmarkChangeHistoryMode;
}

export interface IContentInsets {
    top: number;
    right: number;
    bottom: number;
    left: number;
}

export interface IPdfPageMetric {
    width: number;
    height: number;
    rotation?: number;
    userUnit?: number;
    viewScale?: number;
}

export type IPageRange = IDocumentPageRange;

export interface IPdfPathSource {
    kind: 'path';
    path: TDocumentRef;
    size: number;
    revision?: TDocumentRevisionToken;
}

export type TPdfSource = Blob | IPdfPathSource;

export interface IPdfUiSearchMatch {
    pageIndex: TPageIndex;
    pageMatchIndex?: number;
    matchIndex: number;
    startOffset: number;
    endOffset: number;
    excerpt?: IPdfSearchExcerpt;
    words?: readonly IOcrWord[];
    pageWidth?: number;
    pageHeight?: number;
    rotation?: TOcrIndexRotation;
}

export type IPdfSearchMatch = IPdfUiSearchMatch;

export interface IPdfUiPageMatchEntry {
    pageMatchIndex?: number;
    matchIndex: number;
    start: number;
    end: number;
    words?: readonly IOcrWord[];
    pageWidth?: number;
    pageHeight?: number;
    rotation?: TOcrIndexRotation;
}

export interface IPdfUiPageMatches {
    pageIndex: TPageIndex;
    pageText: string;
    searchQuery: string;
    signatureToken?: string;
    searchOptions?: ISearchMatchOptions;
    matches: IPdfUiPageMatchEntry[];
}

export type IPdfPageMatches = IPdfUiPageMatches;

export type TPdfUiSearchDirection = 'next' | 'previous';
export type TSearchDirection = TPdfUiSearchDirection;

export interface IPdfUiPageRange {
    startPage: number;
    endPage: number;
}

export type IPdfPageRange = IPdfUiPageRange;

export interface IPdfRawDims {
    pageWidth: number;
    pageHeight: number;
}

export interface IPdfSaveResult {
    finalBytes: Uint8Array;
    saveMode: TPdfSaveMode;
    warnings: string[];
    validation: IPdfValidationResult;
}

export interface IPdfPersistFailure {
    channel: string;
    operation: string;
    phase: string;
    reason: TDocumentSaveFailureReason;
    keptFilePath?: string;
    message?: string;
    cause?: unknown;
    validation?: IPdfValidationResult | null;
    /** From the save result: whether the file was written (null: unknown). */
    externalWriteCommitted?: boolean | null;
}

export interface IPdfPersistResult {
    success: boolean;
    outPath: TDocumentRef | null;
    saveMode: TPdfSaveMode;
    didSaveAs: boolean;
    /** The revision returned by this write, never a later observation. */
    documentRevision?: IDocumentRevisionInfo;
    /** How the source this write published for its revision ended, which a Save's lease waits for. */
    adoption?: Promise<TPdfSourceJobOutcome>;
    /** Native incremental saves may bind newly authored app identities to PDF refs. */
    materializedIdentityBindings?: readonly IPdfNativeAnnotationIdentityBinding[];
    annotationDeleteEffects?: TNativeAnnotationDeleteEffects;
    /**
     * Why a `success: false` result stopped when nothing went wrong:
     * `cancelled` for a dismissed Save As dialog, `stale` for a document that
     * was replaced before the write completed. Absent means the write was
     * attempted and refused.
     */
    abortReason?: 'cancelled' | 'stale' | undefined;
    /** Typed persistence cause retained for the workspace failure record. */
    failure?: IPdfPersistFailure;
    /** The native writer refused the edits before writing anything. */
    nativeRefusalCode?: 'too-large';
}

/** How a published PDF source ended: its views presented it or failed, or a later source or a close took its place. */
export type TPdfSourceJobOutcome = { status: 'presented' } | { status: 'failed'; error: unknown } | { status: 'superseded' | 'released' };

export function mapPdfSearchResultToUiMatch(result: IPdfSearchResult): IPdfUiSearchMatch {
    return {
        pageIndex: pageNumberToPageIndex(result.pageNumber),
        pageMatchIndex: result.pageMatchIndex,
        matchIndex: result.matchIndex,
        startOffset: result.startOffset,
        endOffset: result.endOffset,
        excerpt: result.excerpt,
        ...(result.words !== undefined ? { words: result.words } : {}),
        ...(result.pageWidth !== undefined ? { pageWidth: result.pageWidth } : {}),
        ...(result.pageHeight !== undefined ? { pageHeight: result.pageHeight } : {}),
        ...(result.rotation !== undefined ? { rotation: result.rotation } : {}),
    };
}

export function mapPdfSearchResultToUiPageMatchEntry(result: IPdfSearchResult): IPdfUiPageMatchEntry {
    return {
        pageMatchIndex: result.pageMatchIndex,
        matchIndex: result.matchIndex,
        start: result.startOffset,
        end: result.endOffset,
        ...(result.words !== undefined ? { words: result.words } : {}),
        ...(result.pageWidth !== undefined ? { pageWidth: result.pageWidth } : {}),
        ...(result.pageHeight !== undefined ? { pageHeight: result.pageHeight } : {}),
        ...(result.rotation !== undefined ? { rotation: result.rotation } : {}),
    };
}
