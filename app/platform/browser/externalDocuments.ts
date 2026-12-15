import type { IStorePort } from '@document-store/storePort';
import type { IPublicationPort } from '@document-store/documentDirectory';
import type { TDocumentRef } from '@contracts/documentRef';
import type { IDocumentsPdfCapability } from '@contracts/electronApiDocuments';

/** The host owns grants; the browser owns the imported document, working copy and Recent entries. */
export interface IExternalDocuments {
    publication: IPublicationPort;
    publicationForStore?: (port: IStorePort) => IPublicationPort;
    requireDurableStorage: boolean;
    pickFiles: (accept: string, multiple: boolean) => Promise<File[]>;
    pickSources: (accept: string) => Promise<TDocumentRef[]>;
    subscribe: (receive: (refs: TDocumentRef[]) => void) => () => void;
    /** `source` is the document being saved, so an interrupted export can offer to save it again. */
    exportPdf?: (name: string, blob: Blob, signal?: AbortSignal, source?: TDocumentRef) => Promise<string | undefined>;
    saveCopy: (fileName: string, blob: Blob, signal?: AbortSignal) => Promise<void>;
    printBlob: (blob: Blob, title: string, signal?: AbortSignal) => Promise<void>;
    printPdfData: IDocumentsPdfCapability['printPdfData'];
    /** A live, detached PDF. Check its revision again before opening the system chooser. */
    sharePdf?: (name: string, blob: Blob, beforeHandoff: () => Promise<void>, signal: AbortSignal) => Promise<void>;
    share: (ref: TDocumentRef) => Promise<boolean>;
}

let host: IExternalDocuments | undefined;

// Installed once, before any stores open. The output adapters are also used
// outside the document capabilities (e.g. streamed DOCX and image export).
export function installExternalDocuments(documents: IExternalDocuments) {
    host = documents;
}

export function getBrowserHostPrinter() {
    return host?.printBlob;
}

export function getExternalDocuments() {
    return host;
}
