import type { TDocumentRef } from '@contracts/documentRef';
import type { TDocumentRevisionToken } from '@contracts/documentRevision';
import type {
    IDocumentOcrAvailability,
    IDocumentOcrPageSnapshot,
    IDocumentTextCatalogWindow,
    IDocumentTextSnapshot,
} from '@contracts/documentTextCatalog';
import type {
    IOcrCancelResult,
    IOcrCompleteResult,
    IOcrJobStartResult,
    IOcrProgress,
    IOcrResultFileAckResult,
    IOcrSearchablePdfOptions,
    TOcrSearchablePdfPages,
} from '@contracts/electronApiOcr';
import type { IOcrLanguage, TRequestId } from '@contracts/shared';

export interface IOcrCapability {
    cancel: (requestId: TRequestId) => Promise<IOcrCancelResult>;
    getLanguages: () => Promise<IOcrLanguage[]>;
    resolveDocumentTextCatalog: (
        workingCopyPath: TDocumentRef,
        documentRevision: TDocumentRevisionToken,
        pageCount?: number,
        requestId?: TRequestId,
    ) => Promise<IDocumentTextSnapshot>;
    resolveDocumentTextCatalogWindow: (
        workingCopyPath: TDocumentRef,
        documentRevision: TDocumentRevisionToken,
        firstPage: number,
        lastPage: number,
        pageCount?: number,
        requestId?: TRequestId,
    ) => Promise<IDocumentTextCatalogWindow>;
    resolveDocumentOcrAvailability?: (
        workingCopyPath: TDocumentRef,
        documentRevision: TDocumentRevisionToken,
    ) => Promise<IDocumentOcrAvailability>;
    resolveDocumentOcrPage?: (
        workingCopyPath: TDocumentRef,
        documentRevision: TDocumentRevisionToken,
        pageNumber: number,
    ) => Promise<IDocumentOcrPageSnapshot>;
    acknowledgeResultFile: (
        requestId: TRequestId,
        pdfPath?: TDocumentRef,
        documentRef?: TDocumentRef,
        sourceDocumentRevisionToken?: TDocumentRevisionToken,
    ) => Promise<IOcrResultFileAckResult>;
    createSearchablePdf: (
        sourcePdfPath: TDocumentRef,
        pages: TOcrSearchablePdfPages,
        requestId: TRequestId,
        renderDpiOrOptions?: number | IOcrSearchablePdfOptions,
    ) => Promise<IOcrJobStartResult>;
    onProgress: (callback: (payload: IOcrProgress) => void) => () => void;
    onComplete: (callback: (payload: IOcrCompleteResult) => void) => () => void;
}
