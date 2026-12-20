import type { IPdfDocument } from '@app/types/pdfDocument';
import type { IPdfAnnotationParseResult } from '@contracts/pdfAnnotationParseTypes';
import type { TDocumentRef } from '@contracts/documentRef';

interface IPdfOriginalAnnotationSource {
    readonly ref: TDocumentRef;
    release: () => Promise<void>;
}

interface ITextBoxHistory {
    readonly annotations: IPdfAnnotationParseResult;
    source?: Promise<IPdfOriginalAnnotationSource>;
}

// An immutable Blob may outlive a working-copy save. Record its original
// revision once, even when another view joins after the save.
// A view can still present a retired reader until the replacement is ready.
// Its revision belongs to the document for its lifetime, even after teardown.
const loadedRevisions = new WeakMap<IPdfDocument, string | null>();
const originalAnnotations = new WeakMap<
    IPdfDocument,
    {
        annotations: IPdfAnnotationParseResult | null;
        history?: ITextBoxHistory;
    }
>();

export function recordPdfDocumentLoadedRevision(document: IPdfDocument, revision: string | null, history?: ITextBoxHistory) {
    const raw = toRaw(document);
    // A later view cannot establish different bytes, including when the first load's revision was unknown.
    if (!loadedRevisions.has(raw)) {
        loadedRevisions.set(raw, revision);
        originalAnnotations.set(raw, {
            annotations: null,
            ...(history && { history }),
        });
    }
}

/** The working-copy revision of the loaded document, or null when unknown. */
export function readPdfDocumentLoadedRevision(document: IPdfDocument) {
    // A reactive ref hands out a proxy of the document; the record is on the document itself.
    return loadedRevisions.get(toRaw(document)) ?? null;
}

function freezeParsedInput<T>(value: T): T {
    if (value !== null && typeof value === 'object') {
        Object.values(value).forEach(freezeParsedInput);
        Object.freeze(value);
    }
    return value;
}

/** The native parse of these loaded bytes, never the store's later saved baseline. */
export async function recordPdfDocumentOriginalAnnotations(
    document: IPdfDocument,
    result: IPdfAnnotationParseResult,
    preserveOriginalSource?: () => Promise<IPdfOriginalAnnotationSource>,
) {
    const loaded = originalAnnotations.get(toRaw(document));
    if (loaded && readPdfDocumentLoadedRevision(document) === result.documentRevisionToken) {
        loaded.annotations ??= freezeParsedInput(structuredClone(result));
        if (!loaded.history) {
            const entities = loaded.annotations.entities.filter((entry) => entry.kind === 'text-box' && !entry.readOnly);
            if (entities.length) {
                loaded.history = { annotations: { ...loaded.annotations, entities, foreign: [] } };
            }
        }
        const history = loaded.history;
        if (
            history &&
            history.annotations.documentRevisionToken === result.documentRevisionToken &&
            !history.source &&
            preserveOriginalSource &&
            history.annotations.entities.some((entry) => entry.kind === 'text-box' && !entry.recoveryData)
        ) {
            const source = preserveOriginalSource();
            history.source = source;
            void source.catch(() => {
                if (history.source === source) {
                    delete history.source;
                }
            });
        }
    }
    await loaded?.history?.source;
}

export function readPdfDocumentOriginalAnnotations(document: IPdfDocument) {
    return originalAnnotations.get(toRaw(document))?.annotations ?? null;
}

/** Undo can restore an imported box after Save has replaced the reader and its current parse. */
export function readPdfTextBoxHistory(document: IPdfDocument) {
    return originalAnnotations.get(toRaw(document))?.history?.annotations ?? null;
}

/** Transfer ownership before the old reader retires. No page or reader state follows it. */
export function takePdfTextBoxHistory(document: IPdfDocument) {
    const loaded = originalAnnotations.get(toRaw(document));
    const history = loaded?.history;
    if (loaded) {
        delete loaded.history;
    }
    return history;
}

/** The managed immutable source retained when an original graph exceeds inline recovery. */
export function readPdfDocumentOriginalAnnotationSource(document: IPdfDocument) {
    return originalAnnotations.get(toRaw(document))?.history?.source?.then((source) => source.ref) ?? Promise.resolve(null);
}

export async function releasePdfTextBoxHistory(history: ITextBoxHistory | undefined) {
    // A rejected capture already releases its allocation at the source boundary.
    const source = await history?.source?.catch(() => null);
    await source?.release();
}

/** The document owner releases these immutable bytes after the last view releases the document. */
export async function releasePdfDocumentOriginalAnnotations(document: IPdfDocument) {
    const raw = toRaw(document);
    const loaded = originalAnnotations.get(raw);
    originalAnnotations.delete(raw);
    await releasePdfTextBoxHistory(loaded?.history);
}
