import { BrowserLogger } from '@app/utils/browserLogger';
import { shallowReactive } from 'vue';
import type { TDocumentRef } from '@contracts/documentRef';

export interface IManagedPdf {
    ref: TDocumentRef;
    name: string;
    size: number;
}

export interface IManagedDocuments {
    manages(ref: TDocumentRef): boolean;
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

export interface ISavedPdf {
    name?: string;
    location?: 'downloads';
    updated?: boolean;
}

const savedListeners = new Set<(file: ISavedPdf) => void>();

export function onPdfSaved(listener: (file: ISavedPdf) => void) {
    savedListeners.add(listener);
    return () => savedListeners.delete(listener);
}

export function reportSavedPdf(file: ISavedPdf) {
    for (const listener of savedListeners) {
        try {
            listener(file);
        } catch (error) {
            BrowserLogger.warn('documents', 'Could not display a verified PDF receipt', { error });
        }
    }
}

/** What a host could not do with documents handed to it, for the shell to tell the reader. */
export type TDocumentNotice =
    /** Some shared files have a format EVB cannot open; the rest can be opened on request. */
    | { kind: 'unsupported'; names: string[]; supportedCount: number; openSupported?: () => Promise<void> }
    /** The shared files could not be read. */
    | { kind: 'unreadable' }
    /** The system closed EVB while a file picker was open, so the chosen files never arrived. */
    | { kind: 'pick-interrupted' }
    /** The system closed EVB after Save As created `name` but before anything was written to it. */
    | { kind: 'save-interrupted'; name: string; retry?: () => Promise<void> }
    /** A finished result could not be stored. Its host keeps it until `retry` succeeds or the reader discards it. */
    | { kind: 'result-unsaved'; retry: () => void; discard: () => Promise<void> };

const noticeListeners = new Set<(notice: TDocumentNotice) => void>();

export function onDocumentNotice(listener: (notice: TDocumentNotice) => void) {
    noticeListeners.add(listener);
    return () => noticeListeners.delete(listener);
}

export function reportDocumentNotice(notice: TDocumentNotice) {
    if (!noticeListeners.size) {
        BrowserLogger.warn('documents', 'No shell is listening for a document notice', { kind: notice.kind });
    }
    for (const listener of noticeListeners) {
        try {
            listener(notice);
        } catch (error) {
            BrowserLogger.warn('documents', 'Could not display a document notice', { error });
        }
    }
}

const searchableCopies = shallowReactive(new Set<TDocumentRef>());

export function markSearchablePdf(ref: TDocumentRef, searchable: boolean) {
    if (!library) {
        return;
    }
    if (searchable) {
        searchableCopies.add(ref);
    } else {
        searchableCopies.delete(ref);
    }
}

const MAX_SAF_STEM_CHARS = 48;

export function localPdfSaveKey(source: TDocumentRef | null, _working: TDocumentRef | null) {
    if (!library) {
        return undefined;
    }
    if (source && library.manages(source)) {
        return 'localPdf.saveManaged';
    }
    return undefined;
}

export function pdfCopyName(name: string, working: TDocumentRef) {
    if (!library) {
        return name;
    }
    const suffix = searchableCopies.has(working) ? ' – OCR' : ' – copy';
    const stem = name.replace(/(?: – (?:OCR|copy)(?: ?\(\d+\))?)?\.pdf$/iu, '');
    const maxBase = Math.max(1, MAX_SAF_STEM_CHARS - suffix.length);
    const base =
        stem.length > maxBase
            ? stem
                  .slice(0, maxBase)
                  .replace(/[\s\-_–—]+$/u, '')
                  .trim() || stem.slice(0, maxBase)
            : stem;
    return base + suffix + '.pdf';
}
