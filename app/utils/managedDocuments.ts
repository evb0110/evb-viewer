import type { TDocumentRef } from '@contracts/documentRef';

export interface IManagedPdf {
    ref: TDocumentRef;
    name: string;
    size: number;
}

export interface IManagedDocuments {
    list(): Promise<IManagedPdf[]>;
    importPdf(): Promise<IManagedPdf | null>;
    open(ref: TDocumentRef): Promise<void>;
    exportPdf(ref: TDocumentRef): Promise<void>;
    sharePdf(ref: TDocumentRef): Promise<void>;
    /** Rejects with InvalidStateError while the document is open. */
    remove(ref: TDocumentRef): Promise<void>;
}

let library: IManagedDocuments | undefined;

export function installManagedDocuments(documents: IManagedDocuments) {
    library = documents;
}

export function getManagedDocuments() {
    return library;
}
