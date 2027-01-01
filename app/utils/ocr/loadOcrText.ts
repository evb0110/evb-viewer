import { createAllPageSelection, isPageSelected, iteratePageSelectionRanges, type TPageSelection } from '@pdf-core/pdfPageSelection';
import type { TDocxTextPage } from '@app/utils/docxStreaming';
import type { TDocumentRef } from '@contracts/documentRef';
import { createRequestId, type TRequestId } from '@contracts/shared';
import { BrowserLogger } from '@app/utils/browserLogger';
import type { IDocumentTextCatalogPage, IDocumentTextCatalogWindow } from '@contracts/documentTextCatalog';
import { getOcrCapability } from '@app/utils/getOcrCapability';
import { parseDocumentRevisionToken, type TDocumentRevisionToken } from '@contracts/documentRevision';

function throwIfAborted(signal?: AbortSignal) {
    signal?.throwIfAborted();
}

function abortErrorFromSignal(signal: AbortSignal) {
    return signal.reason instanceof Error ? signal.reason : new DOMException('DOCX export was canceled.', 'AbortError');
}

function createCatalogRequestId() {
    return createRequestId('ocr-catalog');
}

async function withAbort<T>(
    start: (requestId?: TRequestId) => Promise<T>,
    cancelRequest: ((requestId: TRequestId) => Promise<unknown>) | undefined,
    signal?: AbortSignal,
) {
    if (!signal) {
        return start();
    }
    throwIfAborted(signal);
    return new Promise<T>((resolve, reject) => {
        const requestId = createCatalogRequestId();
        let settled = false;
        let cancelPromise: Promise<unknown> | null = null;
        const cancelOnce = () => {
            if (cancelPromise === null) {
                if (!cancelRequest) {
                    cancelPromise = Promise.resolve();
                } else {
                    try {
                        cancelPromise = Promise.resolve(cancelRequest(requestId)).catch(() => undefined);
                    } catch {
                        cancelPromise = Promise.resolve();
                    }
                }
            }
            return cancelPromise;
        };
        const handleAbort = () => {
            settled = true;
            void cancelOnce();
            cleanup();
            reject(abortErrorFromSignal(signal));
        };
        const cleanup = () => signal.removeEventListener('abort', handleAbort);
        signal.addEventListener('abort', handleAbort, { once: true });
        let promise: Promise<T>;
        try {
            promise = start(requestId);
        } catch (error) {
            cleanup();
            reject(error);
            return;
        }
        promise.then(
            (value) => {
                cleanup();
                if (!settled) {
                    resolve(value);
                }
            },
            (error) => {
                cleanup();
                if (!settled) {
                    reject(error);
                }
            },
        );
    });
}

export function loadDocumentTextCatalogWindow(
    capability: ReturnType<typeof getOcrCapability>,
    workingCopyPath: TDocumentRef,
    revision: TDocumentRevisionToken,
    firstPage: number,
    lastPage: number,
    pageCount: number,
    signal?: AbortSignal,
): Promise<IDocumentTextCatalogWindow> {
    return withAbort(
        (requestId) => {
            if (signal === undefined) {
                return capability.resolveDocumentTextCatalogWindow(workingCopyPath, revision, firstPage, lastPage, pageCount);
            }
            if (requestId === undefined) {
                throw new Error('OCR catalog request ID was not allocated');
            }
            return capability.resolveDocumentTextCatalogWindow(workingCopyPath, revision, firstPage, lastPage, pageCount, requestId);
        },
        typeof capability.cancel === 'function' ? (requestId) => capability.cancel(requestId) : undefined,
        signal,
    );
}

/**
 * Reads the revision-keyed DocumentTextCatalog used by viewer and search.
 * Export deliberately has no search-index or legacy fallback: a stale or
 * malformed catalog is absence, never text for the current document.
 */
export async function loadOcrText(workingCopyPath: TDocumentRef, documentRevisionToken: string, signal?: AbortSignal) {
    const pages = await loadDocumentTextCatalogPages(workingCopyPath, documentRevisionToken, undefined, signal);
    if (!pages) {
        return null;
    }
    const merged = pages
        .map((page) => page.text.trim())
        .filter(Boolean)
        .join('\n\n');
    return merged.length > 0 ? merged : null;
}

export async function loadDocumentTextCatalogPages(
    workingCopyPath: TDocumentRef,
    documentRevisionToken: string,
    pageCount?: number,
    signal?: AbortSignal,
): Promise<readonly IDocumentTextCatalogPage[] | null> {
    try {
        throwIfAborted(signal);
        const revision = parseDocumentRevisionToken(documentRevisionToken);
        if (revision === null) {
            return null;
        }
        const capability = getOcrCapability();
        const snapshot = await withAbort(
            (requestId) => {
                if (signal === undefined) {
                    return pageCount === undefined
                        ? capability.resolveDocumentTextCatalog(workingCopyPath, revision)
                        : capability.resolveDocumentTextCatalog(workingCopyPath, revision, pageCount);
                }
                if (requestId === undefined) {
                    throw new Error('OCR catalog request ID was not allocated');
                }
                return pageCount === undefined
                    ? capability.resolveDocumentTextCatalog(workingCopyPath, revision, undefined, requestId)
                    : capability.resolveDocumentTextCatalog(workingCopyPath, revision, pageCount, requestId);
            },
            typeof capability.cancel === 'function' ? (requestId) => capability.cancel(requestId) : undefined,
            signal,
        );
        throwIfAborted(signal);
        return snapshot.pages;
    } catch (error) {
        if (signal?.aborted) {
            throw error;
        }
        BrowserLogger.warn('ocr', 'Failed to load DocumentTextCatalog for DOCX export', error);
        return null;
    }
}

const DOCUMENT_TEXT_CATALOG_PAGE_WINDOW = 64;

export interface ITextExportOptions {
    selection?: TPageSelection;
    reviewPage?: (page: IDocumentTextCatalogPage) => Exclude<TDocxTextPage, string>;
    onLanguages?: (languages: readonly string[]) => void;
}

function projectCatalogPage(
    page: IDocumentTextCatalogPage,
    onTextUnavailable: ((pageNumber: number) => void) | undefined,
    options: ITextExportOptions,
): Exclude<TDocxTextPage, string> | null {
    if (page.textUnavailable || page.incompleteText) {
        onTextUnavailable?.(page.pageNumber);
    }
    if (page.languages?.length) {
        options.onLanguages?.(page.languages);
    }
    const output = options.reviewPage?.(page) ?? page;
    const text = output.text.trim();
    if (!text) {
        return null;
    }
    return {
        text,
        pageNumber: page.pageNumber,
        ...(output.layout ? { layout: output.layout } : {}),
        ...('directions' in output ? { directions: output.directions } : {}),
    };
}

/** Stream only selected runs (or the whole catalog when pageCount is unknown). Prime through the first readable page before creating a file. */
export async function prepareDocumentTextCatalogTextPages(
    workingCopyPath: TDocumentRef,
    documentRevisionToken: string,
    pageCount: number | undefined,
    signal?: AbortSignal,
    onTextUnavailable?: (pageNumber: number) => void,
    options: ITextExportOptions = {},
): Promise<AsyncIterable<Exclude<TDocxTextPage, string>> | null> {
    throwIfAborted(signal);
    const revision = parseDocumentRevisionToken(documentRevisionToken);
    if (revision === null) {
        return null;
    }
    if (pageCount === undefined) {
        const catalogPages = await loadDocumentTextCatalogPages(workingCopyPath, documentRevisionToken, undefined, signal);
        if (!catalogPages) {
            return null;
        }
        const projected: Array<Exclude<TDocxTextPage, string>> = [];
        for (const page of catalogPages) {
            throwIfAborted(signal);
            if (options.selection && !isPageSelected(options.selection, page.pageNumber)) {
                continue;
            }
            const item = projectCatalogPage(page, onTextUnavailable, options);
            if (item) {
                projected.push(item);
            }
        }
        if (projected.length === 0) {
            return null;
        }
        return (async function* () {
            for (const page of projected) {
                throwIfAborted(signal);
                yield page;
            }
        })();
    }
    if (!Number.isSafeInteger(pageCount) || pageCount < 1) {
        return null;
    }
    const selection = options.selection ?? createAllPageSelection(pageCount);
    const capability = getOcrCapability();
    const stream = async function* (token: TDocumentRevisionToken) {
        for (const { startPage, endPage } of iteratePageSelectionRanges(selection)) {
            for (let first = startPage; first <= endPage; first += DOCUMENT_TEXT_CATALOG_PAGE_WINDOW) {
                throwIfAborted(signal);
                const last = Math.min(endPage, first + DOCUMENT_TEXT_CATALOG_PAGE_WINDOW - 1);
                const window = await loadDocumentTextCatalogWindow(capability, workingCopyPath, token, first, last, pageCount, signal);
                for (const page of window.pages) {
                    throwIfAborted(signal);
                    const item = projectCatalogPage(page, onTextUnavailable, options);
                    if (item) {
                        yield item;
                    }
                }
            }
        }
    };
    const pages = stream(revision);
    const first = await pages.next();
    if (first.done) {
        return null;
    }
    return (async function* () {
        yield first.value;
        yield* pages;
    })();
}
