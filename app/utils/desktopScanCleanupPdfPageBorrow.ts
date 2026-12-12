import type { IPdfDocument, IPdfPage } from '@app/types/pdfDocument';

export interface IScanCleanupBorrowedPdfPage {
    readonly pdfDocument: IPdfDocument;
    readonly page: IPdfPage;
    readonly isCurrent: () => boolean;
    release(): void;
}

export interface IScanCleanupPdfPageBorrow {
    borrowPage(sourcePath: string, documentRevision: string, pageNumber: number, signal: AbortSignal): Promise<IScanCleanupBorrowedPdfPage>;
}

const pdfPageBorrowsByOwner = new Map<string, IScanCleanupPdfPageBorrow>();

/**
 * Registers the active PDF viewer's narrow page borrow for a Scan Cleanup
 * workspace owner so desktop renderer preview can render pages the scan fast path declined
 * without opening a second loading task or reading the whole working copy.
 */
export function registerDesktopScanCleanupPdfPageBorrow(ownerId: string, borrow: IScanCleanupPdfPageBorrow): () => void {
    pdfPageBorrowsByOwner.set(ownerId, borrow);
    return () => {
        if (pdfPageBorrowsByOwner.get(ownerId) === borrow) {
            pdfPageBorrowsByOwner.delete(ownerId);
        }
    };
}

export function getDesktopScanCleanupPdfPageBorrow(ownerId: string): IScanCleanupPdfPageBorrow | undefined {
    return pdfPageBorrowsByOwner.get(ownerId);
}
