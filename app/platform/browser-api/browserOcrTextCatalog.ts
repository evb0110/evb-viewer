import type {IPdfDocument} from '@app/types/pdfDocument';
import {runBrowserPageOpsWorkerRequest} from '@app/platform/browser-api/browserPageOpsWorkerClient';
import {loadBrowserPdfjsDocument} from '@app/platform/browser-api/loadBrowserPdfjsDocument';
import {getPdfPageWithAbort} from '@app/platform/browser-api/pdfjsAbort';
import {browserDocumentStore} from '@app/platform/browserDocumentStore';
import {awaitWithAbort} from '@app/utils/asyncHelpers';
import {isBrowserPageOpsWasmFailure} from '@contracts/browserPageOpsWorker';
import {parseDocumentRef, type TDocumentRef} from '@contracts/documentRef';
import type {TDocumentRevisionToken} from '@contracts/documentRevision';
import {
    MAX_DOCUMENT_TEXT_CATALOG_WINDOW_PAGES,
    MAX_DOCUMENT_TEXT_CATALOG_WINDOW_TOTAL_TEXT_LENGTH,
    MAX_DOCUMENT_TEXT_SNAPSHOT_TOTAL_TEXT_LENGTH,
    type IDocumentTextCatalogPage,
    type IDocumentTextCatalogWindow,
    type IDocumentTextSnapshot,
    type IDocumentTextPageLayout,
} from '@contracts/documentTextCatalog';
import {requirePageNumber} from '@contracts/pageNumbers';
import type {IPdfOcrPageTextVisibility} from '@contracts/pdfOcrTextVisibility';
import {isPureEvbOcrVisibility, readPdfjsPageText, type IPdfjsPageTextEvbLayer, type IPdfjsPageTextSource} from '@pdf-core/pdfjsPageText';
import {normalizeExtractedPageText} from '@pdf-core/pdfSearchAlgorithms';
import {readOcrLayerLayout} from '@ocr-core/readOcrLayerLayout';
import {range} from 'es-toolkit/math';

// The PDF text layer is the document's only text; OCR writes into it. These
// pages follow desktop's catalog (electron/features/ocr/main/documentText.ts):
// an EVB OCR layer reads in recognition order with its layout, any other page
// reads whole-page MediaBox + ActualText via the shared `readPdfjsPageText`
// owner.

async function digest(parts: readonly string[]) {
    const bytes = new TextEncoder().encode(parts.map((part) => `${part}\0`).join(''));
    const hash = new Uint8Array(await crypto.subtle.digest('SHA-256', bytes));
    return Array.from(hash, (byte) => byte.toString(16).padStart(2, '0')).join('');
}

interface IBrowserCatalogVisibilityEntry {
    visibility: IPdfOcrPageTextVisibility;
    evbLayer?: IPdfjsPageTextEvbLayer;
}

const UNUSED_EVB_PAGE_SOURCE: IPdfjsPageTextSource = {
    getTextContent: async () => {
        throw new Error('Pure EVB OCR catalog page should not invoke PDF.js text extraction');
    },
};

async function readWindowVisibility(
    ref: TDocumentRef,
    pageNumbers: number[],
    signal?: AbortSignal,
): Promise<Map<number, IBrowserCatalogVisibilityEntry>> {
    const entries = new Map<number, IBrowserCatalogVisibilityEntry>();
    if (pageNumbers.length === 0) {
        return entries;
    }
    const report = await runBrowserPageOpsWorkerRequest(
        'ocrTextVisibility',
        {
            source: await browserDocumentStore.readableBlob(ref),
            pages: pageNumbers,
            withEvbOcrText: true,
        },
        signal === undefined ? {} : {signal},
    ).catch(() => null);
    if (report === null || isBrowserPageOpsWasmFailure(report)) {
        return entries;
    }
    for (const page of report.pages) {
        const evbLayer: IPdfjsPageTextEvbLayer | undefined =
            isPureEvbOcrVisibility(page) && page.evbOcrLines !== null
                ? {
                      text: normalizeExtractedPageText(page.evbOcrLines.map((line) => line.text).join('\n')),
                      layout: readOcrLayerLayout(page.evbOcrLines),
                  }
                : undefined;
        entries.set(page.pageNumber, {
            visibility: page,
            ...(evbLayer === undefined ? {} : {evbLayer}),
        });
    }
    return entries;
}

/**
 * The EVB layer lines of the pages that have one, read by range: the logical
 * text desktop reads from an EVB OCR layer, for the text catalog and search
 * alike.
 */
export async function readEvbLayerLines(ref: TDocumentRef, pageNumbers: number[], signal?: AbortSignal) {
    const layers = new Map<
        number,
        {
            text: string;
            layout: IDocumentTextPageLayout;
        }
    >();
    const entries = await readWindowVisibility(ref, pageNumbers, signal);
    for (const [pageNumber, entry] of entries) {
        if (entry.evbLayer?.layout !== undefined) {
            layers.set(pageNumber, {
                text: entry.evbLayer.text,
                layout: entry.evbLayer.layout,
            });
        }
    }
    return layers;
}

// One EVB layer read inspects this many pages, as desktop's visibility load does.
export const EVB_LAYER_WINDOW_PAGES = 2048;

/**
 * Search's reader of EVB layer text: a window of pages at a time, read only
 * for a window that asks, and only the current window kept. A layer that
 * cannot be read leaves search on the PDF.js text.
 */
export function createEvbLayerTextReader(path: string, pageCount: number) {
    const ref = parseDocumentRef(path);
    let current:
        | {
              firstPage: number;
              layers: ReturnType<typeof readEvbLayerLines>;
              signal: AbortSignal | undefined;
          }
        | undefined;
    const readText = async (pageNumber: number, signal?: AbortSignal): Promise<string | undefined> => {
        if (ref === null) {
            return undefined;
        }
        const firstPage = pageNumber - ((pageNumber - 1) % EVB_LAYER_WINDOW_PAGES);
        if (current?.firstPage !== firstPage) {
            const lastPage = Math.min(firstPage + EVB_LAYER_WINDOW_PAGES - 1, pageCount);
            current = {
                firstPage,
                layers: readEvbLayerLines(ref, range(firstPage, lastPage + 1), signal).catch(() => new Map()),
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
        return layers.get(pageNumber)?.text;
    };
    return readText;
}

// Pages read before their text counts toward the bound: at most this many
// pages' text is held beyond the pages already kept.
const CATALOG_READ_WINDOW_PAGES = MAX_DOCUMENT_TEXT_CATALOG_WINDOW_PAGES;
export const BACKGROUND_CATALOG_PDF_MAX_PAGES_PER_TASK = 32;

async function cleanupCatalogPdfDocument(pdfDocument: IPdfDocument) {
    if (typeof pdfDocument.cleanup !== 'function') {
        return;
    }
    try {
        await pdfDocument.cleanup();
    } catch {
        // Dedicated background document cache cleanup is a best-effort memory hint.
    }
}

/**
 * The catalog pages of `range`, read a window of pages at a time: each page's
 * PDF.js text or EVB layer text is bounded by `maxTextLength * 4` bytes and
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
    await browserDocumentStore.assertDocumentRevisionCurrent(ref, documentRevision);
    signal?.throwIfAborted();
    const readSignal = signal ?? new AbortController().signal;
    const maxPageOutputBytes = maxTextLength * 4;
    const createBudgetExceededError = () => new RangeError(`Document text exceeds ${maxTextLength} characters; export it in page windows`);

    const openCatalogPdf = async (): Promise<{pdf: IPdfDocument; rangeFailureSignal: AbortSignal}> => {
        await browserDocumentStore.assertDocumentRevisionCurrent(ref, documentRevision);
        readSignal.throwIfAborted();
        const rangeFailure = new AbortController();
        const opened = await loadBrowserPdfjsDocument(ref, {
            ...(signal === undefined ? {} : {signal}),
            onRangeReadFailure: (error) => {
                if (!rangeFailure.signal.aborted) {
                    rangeFailure.abort(error);
                }
            },
        });
        try {
            await browserDocumentStore.assertDocumentRevisionCurrent(ref, documentRevision);
        } catch (error) {
            await opened.loadingTask.destroy().catch(() => {});
            throw error;
        }
        if (rangeFailure.signal.aborted) {
            await opened.loadingTask.destroy().catch(() => {});
            throw rangeFailure.signal.reason;
        }
        return {
            pdf: opened,
            rangeFailureSignal: rangeFailure.signal,
        };
    };

    let pdfHandle: {pdf: IPdfDocument; rangeFailureSignal: AbortSignal} | null = await openCatalogPdf();
    const totalNumPages = pdfHandle.pdf.numPages;
    let requestedPagesInTask = 0;

    const destroyCatalogPdf = async (awaitDestroy: boolean) => {
        const current = pdfHandle;
        pdfHandle = null;
        requestedPagesInTask = 0;
        if (current === null) {
            return;
        }
        // PDF.js answers a destroy once its worker has stopped every task, so
        // a canceled or range-failed read rejects now and lets the destroy finish on its own.
        const destroyed = current.pdf.loadingTask.destroy().catch(() => {});
        if (awaitDestroy && !current.rangeFailureSignal.aborted) {
            await destroyed;
        }
    };

    const ensureCatalogPdf = async (): Promise<{pdf: IPdfDocument; rangeFailureSignal: AbortSignal}> => {
        if (pdfHandle !== null && pdfHandle.rangeFailureSignal.aborted) {
            throw pdfHandle.rangeFailureSignal.reason;
        }
        if (pdfHandle !== null && requestedPagesInTask < BACKGROUND_CATALOG_PDF_MAX_PAGES_PER_TASK) {
            return pdfHandle;
        }
        await destroyCatalogPdf(!readSignal.aborted);
        readSignal.throwIfAborted();
        pdfHandle = await openCatalogPdf();
        requestedPagesInTask = 0;
        return pdfHandle;
    };

    try {
        const lastPage = Math.min(range.lastPage ?? totalNumPages, totalNumPages);
        let textLength = 0;
        const pages: IDocumentTextCatalogPage[] = [];

        const recordCatalogPage = async (pageNumber: number, text: string, layout?: IDocumentTextPageLayout) => {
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
                ...(layout === undefined ? {} : {layout}),
                contentDigest: await digest([String(pageNumber), text]),
            });
        };

        for (let windowFirst = range.firstPage; windowFirst <= lastPage; windowFirst += CATALOG_READ_WINDOW_PAGES) {
            const windowLast = Math.min(windowFirst + CATALOG_READ_WINDOW_PAGES - 1, lastPage);
            readSignal.throwIfAborted();
            const visibilityByPage = await readWindowVisibility(
                ref,
                Array.from({length: windowLast - windowFirst + 1}, (_, index) => windowFirst + index),
                signal,
            );
            readSignal.throwIfAborted();
            for (let pageNumber = windowFirst; pageNumber <= windowLast; pageNumber += 1) {
                readSignal.throwIfAborted();
                const entry = visibilityByPage.get(pageNumber);
                visibilityByPage.delete(pageNumber);
                if (entry?.evbLayer !== undefined) {
                    const evbResult = await readPdfjsPageText(UNUSED_EVB_PAGE_SOURCE, {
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
                const {pdf: activePdf, rangeFailureSignal} = await ensureCatalogPdf();
                if (rangeFailureSignal.aborted) {
                    throw rangeFailureSignal.reason;
                }
                requestedPagesInTask += 1;
                const pageSignal = AbortSignal.any([readSignal, rangeFailureSignal]);
                const page = await getPdfPageWithAbort(activePdf, pageNumber, pageSignal);
                // A canceled or range-failed read stops waiting for the page's text
                // and never awaits it again: once the loading task below is destroyed,
                // PDF.js neither closes nor fails a text stream it has stopped.
                // Cleaning the page up meanwhile is safe, since the text stream
                // holds none of the page state cleanup frees.
                let pageText: string;
                let pageLayout: IDocumentTextPageLayout | undefined;
                try {
                    const result = await awaitWithAbort(
                        readPdfjsPageText(page as unknown as IPdfjsPageTextSource, {
                            purpose: 'catalog',
                            ...(entry === undefined ? {} : {visibility: entry.visibility}),
                            maxOutputBytes: maxPageOutputBytes,
                            signal: pageSignal,
                        }),
                        pageSignal,
                    );
                    if (rangeFailureSignal.aborted) {
                        throw rangeFailureSignal.reason;
                    }
                    if (result.status === 'unavailable') {
                        if (result.reason === 'output-budget-exceeded') {
                            throw createBudgetExceededError();
                        }
                        throw new Error(result.message);
                    }
                    pageText = result.text;
                    pageLayout = result.layout;
                } finally {
                    page.cleanup();
                    if (!pageSignal.aborted) {
                        await cleanupCatalogPdfDocument(activePdf);
                    }
                }
                await recordCatalogPage(pageNumber, pageText, pageLayout);
                readSignal.throwIfAborted();
            }
        }
        await browserDocumentStore.assertDocumentRevisionCurrent(ref, documentRevision);
        return {
            pageCount: totalNumPages,
            pages,
        };
    } finally {
        await destroyCatalogPdf(!signal?.aborted);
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
