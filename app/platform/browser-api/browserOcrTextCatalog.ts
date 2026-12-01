import type {IPdfPage} from '@app/types/pdfDocument';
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
import {normalizeExtractedPageText} from '@pdf-core/pdfSearchAlgorithms';
import {readOcrLayerLayout} from '@ocr-core/readOcrLayerLayout';
import {range} from 'es-toolkit/math';

// The PDF text layer is the document's only text; OCR writes into it. These
// pages follow desktop's catalog (electron/features/ocr/main/documentText.ts):
// an EVB OCR layer reads in recognition order with its layout, any other page
// as its text layer reads.

async function digest(parts: readonly string[]) {
    const bytes = new TextEncoder().encode(parts.map((part) => `${part}\0`).join(''));
    const hash = new Uint8Array(await crypto.subtle.digest('SHA-256', bytes));
    return Array.from(hash, (byte) => byte.toString(16).padStart(2, '0')).join('');
}

async function readPdfjsPageText(page: IPdfPage) {
    const content = await page.getTextContent();
    return normalizeExtractedPageText(content.items.map((item) => ('str' in item ? `${item.str}${item.hasEOL ? '\n' : ''}` : '')).join(''));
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
    if (pageNumbers.length === 0) {
        return layers;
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
        return layers;
    }
    for (const page of report.pages) {
        if (page.paintedText || !page.evbOcrLayer || page.evbOcrLines === null) {
            continue;
        }
        layers.set(page.pageNumber, {
            text: normalizeExtractedPageText(page.evbOcrLines.map((line) => line.text).join('\n')),
            layout: readOcrLayerLayout(page.evbOcrLines),
        });
    }
    return layers;
}

// One EVB layer read inspects this many pages, as desktop's visibility load does.
const EVB_LAYER_WINDOW_PAGES = 2048;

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

/**
 * The catalog pages of `range`, read a window of pages at a time: each
 * window's PDF.js text and EVB layer text count toward `maxTextLength` before
 * the next window is read, so a document over the bound fails once it is
 * over, without its whole text in memory.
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
    const pdf = await loadBrowserPdfjsDocument(ref);
    try {
        const lastPage = Math.min(range.lastPage ?? pdf.numPages, pdf.numPages);
        const readSignal = signal ?? new AbortController().signal;
        let textLength = 0;
        const pages: IDocumentTextCatalogPage[] = [];
        for (let windowFirst = range.firstPage; windowFirst <= lastPage; windowFirst += CATALOG_READ_WINDOW_PAGES) {
            const windowLast = Math.min(windowFirst + CATALOG_READ_WINDOW_PAGES - 1, lastPage);
            const texts = new Map<number, string>();
            for (let pageNumber = windowFirst; pageNumber <= windowLast; pageNumber += 1) {
                readSignal.throwIfAborted();
                const page = await getPdfPageWithAbort(pdf, pageNumber, readSignal);
                // A canceled read stops waiting for the page's text and never
                // awaits it again: once the loading task below is destroyed,
                // PDF.js neither closes nor fails a text stream it has stopped.
                // Cleaning the page up meanwhile is safe, since the text stream
                // holds none of the page state cleanup frees.
                try {
                    texts.set(pageNumber, await awaitWithAbort(readPdfjsPageText(page), readSignal));
                } finally {
                    page.cleanup();
                }
            }
            const layers = await readEvbLayerLines(
                ref,
                [...texts].filter(([, text]) => text.length > 0).map(([pageNumber]) => pageNumber),
                signal,
            );
            readSignal.throwIfAborted();
            for (const [pageNumber, pdfText] of texts) {
                const layer = layers.get(pageNumber);
                const text = layer?.text ?? pdfText;
                if (!text.trim()) {
                    continue;
                }
                textLength +=
                    text.length +
                    (layer?.layout.regions
                        .flatMap((region) => region.columns.flat())
                        .reduce((length, paragraph) => length + paragraph.length, 0) ?? 0);
                if (textLength > maxTextLength) {
                    throw new RangeError(`Document text exceeds ${maxTextLength} characters; export it in page windows`);
                }
                pages.push({
                    pageNumber: requirePageNumber(pageNumber),
                    text,
                    source: 'pdf-native',
                    ...(layer === undefined ? {} : {layout: layer.layout}),
                    contentDigest: await digest([String(pageNumber), text]),
                });
            }
        }
        await browserDocumentStore.assertDocumentRevisionCurrent(ref, documentRevision);
        return {
            pageCount: pdf.numPages,
            pages,
        };
    } finally {
        // PDF.js answers a destroy once its worker has stopped every task, so
        // a canceled read rejects now and lets the destroy finish on its own.
        const destroyed = pdf.loadingTask.destroy().catch(() => {});
        if (!signal?.aborted) {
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
