import { openBrowserPdfRevision, type TBrowserPdfRevision } from '@app/platform/browser-api/browserPdfRevision';
import { runBrowserPageOpsWorkerRequest } from '@app/platform/browser-api/browserPageOpsWorkerClient';
import { loadBrowserPdfDocument } from '@app/platform/browser-api/loadBrowserPdfDocument';
import { getPdfPageWithAbort } from '@app/platform/browser-api/pdfPageAbort';
import { awaitWithAbort } from '@app/utils/asyncHelpers';
import { isBrowserPageOpsWasmFailure } from '@contracts/browserPageOpsWorker';
import type { TDocumentRef } from '@contracts/documentRef';
import type { TDocumentRevisionToken } from '@contracts/documentRevision';
import {
    MAX_DOCUMENT_TEXT_CATALOG_WINDOW_PAGES,
    MAX_DOCUMENT_TEXT_CATALOG_WINDOW_TOTAL_TEXT_LENGTH,
    MAX_DOCUMENT_TEXT_SNAPSHOT_TOTAL_TEXT_LENGTH,
    type IDocumentTextCatalogPage,
    type IDocumentTextCatalogWindow,
    type IDocumentTextSnapshot,
    type IDocumentTextPageLayout,
} from '@contracts/documentTextCatalog';
import { requirePageNumber } from '@contracts/pageNumbers';
import type { IPdfOcrPageTextVisibility } from '@contracts/pdfOcrTextVisibility';
import { isPureEvbOcrVisibility, readPdfPageText, type IPdfPageTextEvbLayer, type IPdfPageTextSource } from '@pdf-core/pdfPageText';
import { normalizeExtractedPageText } from '@pdf-core/pdfSearchAlgorithms';
import { readOcrLayerLayout } from '@ocr-core/readOcrLayerLayout';
import { range } from 'es-toolkit/math';

// The PDF text layer is the document's only text; OCR writes into it. These
// pages follow desktop's catalog (electron/features/ocr/main/documentText.ts):
// an EVB OCR layer reads in recognition order with its layout, any other page
// reads whole-page MediaBox + ActualText via the shared `readPdfPageText`
// owner.

async function digest(parts: readonly string[]) {
    const bytes = new TextEncoder().encode(parts.map((part) => `${part}\0`).join(''));
    const hash = new Uint8Array(await crypto.subtle.digest('SHA-256', bytes));
    return Array.from(hash, (byte) => byte.toString(16).padStart(2, '0')).join('');
}

interface IBrowserCatalogVisibilityEntry {
    visibility: IPdfOcrPageTextVisibility;
    evbLayer?: IPdfPageTextEvbLayer;
}

const UNUSED_EVB_PAGE_SOURCE: IPdfPageTextSource = {
    getTextContent: async () => {
        throw new Error('Pure EVB OCR catalog page should not invoke page text extraction');
    },
};

async function readWindowVisibility(
    revision: TBrowserPdfRevision,
    pageNumbers: number[],
    signal?: AbortSignal,
    evbOcrTextOnly = false,
): Promise<Map<number, IBrowserCatalogVisibilityEntry>> {
    const entries = new Map<number, IBrowserCatalogVisibilityEntry>();
    if (pageNumbers.length === 0) {
        return entries;
    }
    const report = await revision
        .withBlob(
            (source) =>
                runBrowserPageOpsWorkerRequest(
                    'ocrTextVisibility',
                    {
                        source,
                        pages: pageNumbers,
                        withEvbOcrText: true,
                        ...(evbOcrTextOnly ? { evbOcrTextOnly: true } : {}),
                    },
                    signal === undefined ? {} : { signal },
                ),
            signal,
        )
        .catch(() => null);
    if (report === null || isBrowserPageOpsWasmFailure(report)) {
        return entries;
    }
    for (const page of report.pages) {
        const evbLayer: IPdfPageTextEvbLayer | undefined =
            isPureEvbOcrVisibility(page) && page.evbOcrLines !== null
                ? {
                      text: normalizeExtractedPageText(page.evbOcrLines.map((line) => line.text).join('\n')),
                      layout: readOcrLayerLayout(page.evbOcrLines),
                  }
                : undefined;
        entries.set(page.pageNumber, {
            visibility: page,
            ...(evbLayer === undefined ? {} : { evbLayer }),
        });
    }
    return entries;
}

// One EVB layer read inspects this many pages, as desktop's visibility load does.
export const EVB_LAYER_WINDOW_PAGES = 2048;

/**
 * Search's reader of EVB layer text: a window of pages at a time, read only
 * for a window that asks, and only the current window kept. A layer that
 * cannot be read leaves search on the page text.
 */
export function createEvbLayerTextReader(revision: TBrowserPdfRevision, pageCount: number) {
    let current:
        | {
              firstPage: number;
              layers: ReturnType<typeof readWindowVisibility>;
              signal: AbortSignal | undefined;
          }
        | undefined;
    const readText = async (pageNumber: number, signal?: AbortSignal): Promise<string | undefined> => {
        const firstPage = pageNumber - ((pageNumber - 1) % EVB_LAYER_WINDOW_PAGES);
        if (current?.firstPage !== firstPage) {
            const lastPage = Math.min(firstPage + EVB_LAYER_WINDOW_PAGES - 1, pageCount);
            current = {
                firstPage,
                layers: readWindowVisibility(revision, range(firstPage, lastPage + 1), signal, true),
                signal,
            };
        }
        const window = current;
        const layers = await window.layers;
        // A canceled read leaves its window unread: the canceled search stops,
        // and another search reads the window again.
        if (window.signal?.aborted) {
            if (current === window) {
                current = undefined;
            }
            signal?.throwIfAborted();
            return readText(pageNumber, signal);
        }
        return layers.get(pageNumber)?.evbLayer?.text;
    };
    return readText;
}

// Pages read before their text counts toward the bound: at most this many
// pages' text is held beyond the pages already kept.
const CATALOG_READ_WINDOW_PAGES = MAX_DOCUMENT_TEXT_CATALOG_WINDOW_PAGES;

/**
 * The catalog pages of `range`, read a window of pages at a time: each page's
 * page text or EVB layer text is bounded by `maxTextLength * 4` bytes and
 * counted toward `maxTextLength` as soon as the page completes, so a document
 * over the bound fails immediately without buffering a full window in memory.
 */
async function readTextPages(
    ref: TDocumentRef,
    documentRevision: TDocumentRevisionToken,
    range: {
        firstPage: number;
        lastPage: number | undefined;
    },
    maxTextLength: number,
    signal?: AbortSignal,
) {
    signal?.throwIfAborted();
    const revision = await awaitWithAbort(openBrowserPdfRevision(ref, documentRevision), signal);
    const readSignal = signal ?? new AbortController().signal;
    const maxPageOutputBytes = maxTextLength * 4;
    const createBudgetExceededError = () => new RangeError(`Document text exceeds ${maxTextLength} characters; export it in page windows`);

    const rangeFailure = new AbortController();
    const pageSignal = AbortSignal.any([readSignal, rangeFailure.signal]);
    const activePdf = await loadBrowserPdfDocument(revision, {
        signal: readSignal,
        onRangeReadFailure: (error) => rangeFailure.abort(error),
    });
    const totalNumPages = activePdf.numPages;
    try {
        pageSignal.throwIfAborted();
        await revision.assertCurrent();
        const lastPage = Math.min(range.lastPage ?? totalNumPages, totalNumPages);
        let textLength = 0;
        const pages: IDocumentTextCatalogPage[] = [];

        const recordCatalogPage = async (pageNumber: number, text: string, layout?: IDocumentTextPageLayout, incompleteText?: true) => {
            if (!text.trim()) {
                return;
            }
            textLength +=
                text.length +
                (layout?.regions.flatMap((region) => region.columns.flat()).reduce((length, paragraph) => length + paragraph.length, 0) ??
                    0);
            if (textLength > maxTextLength) {
                throw createBudgetExceededError();
            }
            pages.push({
                pageNumber: requirePageNumber(pageNumber),
                text,
                source: 'pdf-native',
                ...(incompleteText ? { incompleteText: true } : {}),
                ...(layout === undefined ? {} : { layout }),
                contentDigest: await digest([String(pageNumber), text]),
            });
        };

        for (let windowFirst = range.firstPage; windowFirst <= lastPage; windowFirst += CATALOG_READ_WINDOW_PAGES) {
            const windowLast = Math.min(windowFirst + CATALOG_READ_WINDOW_PAGES - 1, lastPage);
            readSignal.throwIfAborted();
            const visibilityByPage = await readWindowVisibility(
                revision,
                Array.from({ length: windowLast - windowFirst + 1 }, (_, index) => windowFirst + index),
                signal,
            );
            readSignal.throwIfAborted();
            for (let pageNumber = windowFirst; pageNumber <= windowLast; pageNumber += 1) {
                readSignal.throwIfAborted();
                const entry = visibilityByPage.get(pageNumber);
                visibilityByPage.delete(pageNumber);
                if (entry?.evbLayer !== undefined) {
                    const evbResult = await readPdfPageText(UNUSED_EVB_PAGE_SOURCE, {
                        purpose: 'catalog',
                        visibility: entry.visibility,
                        evbLayer: entry.evbLayer,
                        maxOutputBytes: maxPageOutputBytes,
                        signal: readSignal,
                    });
                    if (evbResult.status === 'unavailable') {
                        if (evbResult.reason === 'output-budget-exceeded') {
                            throw createBudgetExceededError();
                        }
                        throw new Error(evbResult.message);
                    }
                    await recordCatalogPage(pageNumber, evbResult.text, evbResult.layout);
                    readSignal.throwIfAborted();
                    continue;
                }
                pageSignal.throwIfAborted();
                const page = await getPdfPageWithAbort(activePdf, pageNumber, pageSignal);
                let pageText: string;
                let pageLayout: IDocumentTextPageLayout | undefined;
                let pageIncompleteText: true | undefined;
                try {
                    const streamTextContent = page.streamTextContent;
                    const getStructTree = page.getStructTree;
                    const adaptedPage: IPdfPageTextSource = {
                        view: page.view,
                        getTextContent: (textOptions) => page.getTextContent(textOptions),
                        ...(typeof streamTextContent === 'function'
                            ? {
                                  streamTextContent: (textOptions) => streamTextContent.call(page, textOptions),
                              }
                            : {}),
                        ...(typeof getStructTree === 'function'
                            ? {
                                  getStructTree: () => getStructTree.call(page),
                              }
                            : {}),
                    };
                    const result = await awaitWithAbort(
                        readPdfPageText(adaptedPage, {
                            purpose: 'catalog',
                            ...(entry === undefined ? {} : { visibility: entry.visibility }),
                            maxOutputBytes: maxPageOutputBytes,
                            signal: pageSignal,
                        }),
                        pageSignal,
                    );
                    pageSignal.throwIfAborted();
                    if (result.status === 'unavailable') {
                        if (result.reason === 'output-budget-exceeded') {
                            throw createBudgetExceededError();
                        }
                        if (result.reason === 'extraction-failed') {
                            throw new Error(result.message);
                        }
                        pages.push({
                            pageNumber: requirePageNumber(pageNumber),
                            text: '',
                            textUnavailable: true,
                            source: 'pdf-native',
                            contentDigest: await digest([String(pageNumber), '']),
                        });
                        continue;
                    }
                    pageText = result.text;
                    pageLayout = result.layout;
                    pageIncompleteText = result.incompleteText;
                } finally {
                    page.cleanup();
                }
                await recordCatalogPage(pageNumber, pageText, pageLayout, pageIncompleteText);
                readSignal.throwIfAborted();
            }
        }
        pageSignal.throwIfAborted();
        await revision.assertCurrent();
        return {
            pageCount: totalNumPages,
            pages,
        };
    } finally {
        const destroyed = activePdf.loadingTask.destroy().catch(() => {});
        if (!pageSignal.aborted) {
            await destroyed;
        }
    }
}

export async function readBrowserDocumentTextSnapshot(
    ref: TDocumentRef,
    documentRevision: TDocumentRevisionToken,
    pageCount: number | undefined,
    signal?: AbortSignal,
): Promise<IDocumentTextSnapshot> {
    const read = await readTextPages(
        ref,
        documentRevision,
        {
            firstPage: 1,
            lastPage: pageCount,
        },
        MAX_DOCUMENT_TEXT_SNAPSHOT_TOTAL_TEXT_LENGTH,
        signal,
    );
    const contentDigest = await digest(read.pages.map((page) => page.contentDigest));
    // A cancel that arrived during the last awaits still cancels the read.
    signal?.throwIfAborted();
    return {
        documentRevision,
        pageCount: pageCount ?? read.pageCount,
        pages: read.pages,
        contentDigest,
    };
}

export async function readBrowserDocumentTextWindow(
    ref: TDocumentRef,
    documentRevision: TDocumentRevisionToken,
    window: {
        firstPage: number;
        lastPage: number;
        pageCount: number;
    },
    signal?: AbortSignal,
): Promise<IDocumentTextCatalogWindow> {
    const lastPage = Math.min(window.lastPage, window.pageCount);
    if (window.firstPage < 1 || lastPage - window.firstPage + 1 > MAX_DOCUMENT_TEXT_CATALOG_WINDOW_PAGES) {
        throw new RangeError(`Document text windows hold 1-${MAX_DOCUMENT_TEXT_CATALOG_WINDOW_PAGES} pages`);
    }
    const read = await readTextPages(
        ref,
        documentRevision,
        {
            firstPage: window.firstPage,
            lastPage,
        },
        MAX_DOCUMENT_TEXT_CATALOG_WINDOW_TOTAL_TEXT_LENGTH,
        signal,
    );
    const contentDigest = await digest(read.pages.map((page) => page.contentDigest));
    signal?.throwIfAborted();
    return {
        documentRevision,
        pageCount: window.pageCount,
        firstPage: window.firstPage,
        lastPage,
        pages: read.pages,
        contentDigest,
    };
}
