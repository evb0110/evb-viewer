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
    /** Whether `destination` is a host-managed or host-owned writable file that Save updates in place. */
    isWritableDestination?: (destination: string | null | undefined) => boolean;
    /** Encodes a fresh host-owned destination for a first direct Save (without opening a system picker). */
    newDirectDestination?: (fileName: string) => string;
    /** Saves a new PDF directly to the host's user-visible folder (e.g. Android Downloads/EVB Viewer) without a picker. */
    saveDirectPdf?: (name: string, blob: Blob, signal?: AbortSignal) => Promise<{ destination: string; name: string }>;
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
