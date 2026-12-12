import { requireDocumentRevisionToken } from '@contracts/documentRevision';
import { isBrowserPageOpsWasmFailure } from '@contracts/browserPageOpsWorker';
import * as v from 'valibot';
import { decodePdfPageSizeRecord, toPhysicalScanCleanupRasterRow } from '@evb/scan-cleanup/core/policy/scanCleanupRasterPolicy';
import { reduceScanCleanupRasterRows, type IScanCleanupRasterRow } from '@evb/scan-cleanup/core/sourceRasterFacts';
import type { IDetectedPageRaster, IPdfPageSize } from '@evb/scan-cleanup/core/types';
import { browserDocumentStore } from '@app/platform/browserDocumentStore';
import { BROWSER_DOCUMENT_FULL_READ_TOO_LARGE, BrowserDocumentReadError } from '@app/platform/browser/browserDocumentReadError';
import { loadBrowserPdfDocument } from '@app/platform/browser-api/loadBrowserPdfDocument';
import { runBrowserPageOpsWorkerRequest } from '@app/platform/browser-api/browserPageOpsWorkerClient';
import type { IBrowserScanCleanupSource } from '@app/platform/browser-api/browserScanCleanupJob';

export const BROWSER_SCAN_CLEANUP_INSPECT_WINDOW_PAGES = 128;

// The page-ops engine knows a session only by its ID and its source's length, so each opened revision gets
// an ID no other revision has used.
let nextScanCleanupSessionId = 1;
function allocateScanCleanupSessionId(): number {
    const id = nextScanCleanupSessionId;
    nextScanCleanupSessionId = (nextScanCleanupSessionId % 0x7fff_fffe) + 1;
    return id;
}

interface IOpenedSource {
    source: IBrowserScanCleanupSource;
    /** Ends the source's page-ops session in every worker holding it. */
    closeSession: () => Promise<void>;
}

interface ISourceEntry {
    borrowers: number;
    controller: AbortController;
    opened: Promise<IOpenedSource>;
    promise: Promise<IBrowserScanCleanupSource>;
}

const sources = new Map<string, ISourceEntry>();
const retire = (key: string, entry: ISourceEntry) => {
    if (sources.get(key) === entry) {
        sources.delete(key);
    }
};

const count = v.pipe(v.number(), v.safeInteger(), v.minValue(0));
/** What browser inspection adds to a page record: the facts desktop reads from pdfimages and the annotation index. */
const INSPECTED_PAGE_FACTS_SCHEMA = v.object({
    rasterUses: v.array(
        v.object({
            kind: v.picklist(['image', 'stencil', 'mask', 'smask']),
            widthPx: count,
            heightPx: count,
            bitsPerComponent: count,
            objectNumber: count,
            xPpi: count,
            yPpi: count,
        }),
    ),
    rasterInventoryComplete: v.boolean(),
    hasAnnotations: v.boolean(),
});

export async function readBoundedRevisionBlobBytes(blob: Blob, maxBytes: number, ref: string): Promise<Uint8Array> {
    if (blob.size > maxBytes) {
        throw new BrowserDocumentReadError(
            BROWSER_DOCUMENT_FULL_READ_TOO_LARGE,
            `Browser document is too large to load fully into memory (${ref}: ` +
                `${Math.floor(blob.size / (1024 * 1024))}MB > ${Math.round(maxBytes / (1024 * 1024))}MB limit)`,
            { maxBytes },
        );
    }
    return new Uint8Array(await blob.arrayBuffer());
}

/**
 * Opens one revision of a source: its page records, read in bounded page
 * windows via range-backed `inspectScanCleanupPdfFile` over the revision-pinned
 * Blob (never buffering the whole PDF into JS or WASM linear memory), and its
 * viewer document. The page-ops session that inspection parsed the revision
 * under stays open for the revision's rasters until the source closes; a failed
 * open closes it at once.
 */
async function openSource(ref: string, revision: string, signal: AbortSignal): Promise<IOpenedSource> {
    const token = requireDocumentRevisionToken(revision);
    const { blob: initialSource, instance, byteRevision } = await browserDocumentStore.readableRevision(ref, { token });
    let currentSource = initialSource;
    const assertCurrent = () =>
        browserDocumentStore.assertDocumentRevisionCurrent(ref, token, {
            strict: true,
            expectedInstance: instance,
            ...(byteRevision === undefined ? {} : { expectedByteRevision: byteRevision }),
        });
    const refreshSource = async () => {
        const refreshed = await browserDocumentStore.readableRevision(ref, { token });
        if (refreshed.instance !== instance || (byteRevision !== undefined && refreshed.byteRevision !== byteRevision)) {
            await assertCurrent();
        }
        currentSource = refreshed.blob;
        return currentSource;
    };
    const isStaleBlobError = (error: unknown) =>
        error instanceof Error &&
        (error.name === 'NotReadableError' ||
            Reflect.get(error, 'code') === 'NotReadableError' ||
            error.message.includes('NotReadableError'));

    await assertCurrent();
    let pageOpsEngineSha256: string | null = null;
    const sessionId = allocateScanCleanupSessionId();
    let sessionClosed = false;
    const closeSession = async () => {
        if (sessionClosed) {
            return;
        }
        sessionClosed = true;
        try {
            // Reaches only the workers that hold the session; none means nothing to close.
            await runBrowserPageOpsWorkerRequest(
                'inspectScanCleanupPdf',
                {
                    data: new Uint8Array(0),
                    pages: [],
                    closeSession: sessionId,
                },
                {
                    dedicated: true,
                    requireWorker: true,
                },
            );
        } catch {
            // Best-effort session teardown; the worker may already have exited or be unavailable.
        }
    };
    const inspectWindow = async (firstPage: number, lastPage: number) => {
        const runWindow = (blob: Blob) =>
            runBrowserPageOpsWorkerRequest(
                'inspectScanCleanupPdf',
                {
                    source: blob,
                    data: new Uint8Array(0),
                    pages: [],
                    pageRange: { firstPage, lastPage },
                    sessionId,
                },
                {
                    dedicated: true,
                    requireWorker: true,
                    signal,
                    onEngineIdentity: (sha256) => {
                        pageOpsEngineSha256 = sha256;
                    },
                },
            );
        try {
            return await runWindow(currentSource);
        } catch (error) {
            if (isStaleBlobError(error) && !signal.aborted) {
                return runWindow(await refreshSource());
            }
            throw error;
        }
    };

    const pageSizes: IPdfPageSize[] = [];
    const rasterByPage = new Map<number, IDetectedPageRaster>();
    let documentDpi = 0;
    const annotatedPages = new Set<number>();
    const incompleteRasterPages = new Set<number>();
    let totalPageCount: number | null = null;
    let nextPageNumber = 1;

    const inspectAndLoadPdf = async () => {
        while (totalPageCount === null || nextPageNumber <= totalPageCount) {
            signal.throwIfAborted();
            const windowEnd =
                totalPageCount === null
                    ? nextPageNumber + BROWSER_SCAN_CLEANUP_INSPECT_WINDOW_PAGES - 1
                    : Math.min(totalPageCount, nextPageNumber + BROWSER_SCAN_CLEANUP_INSPECT_WINDOW_PAGES - 1);
            const inspected = await inspectWindow(nextPageNumber, windowEnd);
            if (isBrowserPageOpsWasmFailure(inspected)) {
                throw new Error(`Scan cleanup could not read the page geometry: ${inspected.error.message}`);
            }
            await assertCurrent();
            if (totalPageCount === null) {
                totalPageCount = inspected.pageCount;
            } else if (inspected.pageCount !== totalPageCount) {
                throw new Error('Scan cleanup page count changed during windowed inspection');
            }
            if (totalPageCount === 0) {
                break;
            }
            const expectedWindowCount = Math.min(totalPageCount, windowEnd) - nextPageNumber + 1;
            if (inspected.pages.length !== expectedWindowCount) {
                throw new Error('Scan cleanup page geometry does not cover the document in page order');
            }
            const windowRasterRows: IScanCleanupRasterRow[] = [];
            for (const record of inspected.pages) {
                const expectedPageNumber = nextPageNumber;
                const pageSize = decodePdfPageSizeRecord(record, totalPageCount, `page ${String(expectedPageNumber)}`);
                if (pageSize.pageNumber !== expectedPageNumber) {
                    throw new Error('Scan cleanup page geometry does not cover the document in page order');
                }
                pageSizes.push(pageSize);
                const facts = v.parse(INSPECTED_PAGE_FACTS_SCHEMA, record);
                if (!facts.rasterInventoryComplete) {
                    incompleteRasterPages.add(expectedPageNumber);
                }
                if (facts.hasAnnotations) {
                    annotatedPages.add(expectedPageNumber);
                }
                for (const use of facts.rasterUses) {
                    windowRasterRows.push(toPhysicalScanCleanupRasterRow(expectedPageNumber, use, pageSize.userUnit));
                }
                nextPageNumber += 1;
            }
            // Reduce each window into bounded per-page raster facts immediately so raw
            // occurrence rows are never retained across windows or for the source's lifetime.
            if (windowRasterRows.length > 0) {
                const windowFacts = reduceScanCleanupRasterRows(windowRasterRows);
                for (const [pageNumber, raster] of windowFacts.rasterByPage) {
                    rasterByPage.set(pageNumber, raster);
                    documentDpi = Math.max(documentDpi, raster.dpi);
                }
            }
        }
        if (totalPageCount === null || pageSizes.length !== totalPageCount) {
            throw new Error('Scan cleanup page geometry does not cover the document in page order');
        }
        signal.throwIfAborted();
        const pdf = await loadBrowserPdfDocument(ref);
        try {
            signal.throwIfAborted();
            await assertCurrent();
        } catch (error) {
            await pdf.loadingTask.destroy();
            throw error;
        }
        return pdf;
    };
    let pdf: Awaited<ReturnType<typeof inspectAndLoadPdf>>;
    try {
        pdf = await inspectAndLoadPdf();
    } catch (error) {
        await closeSession();
        throw error;
    }
    return {
        source: {
            ref,
            revision,
            pageSizes,
            incompleteRasterPages,
            pageOpsEngineSha256,
            rasterFacts: {
                documentDpi: documentDpi > 0 ? documentDpi : null,
                rasterByPage,
            },
            annotatedPages,
            assertCurrent,
            get source() {
                return currentSource;
            },
            refreshSource,
            get sessionId() {
                return sessionClosed ? undefined : sessionId;
            },
            pdf,
        },
        closeSession,
    };
}

export function scanCleanupSourceKey(ref: string, revision: string) {
    return `${ref}\u0000${revision}`;
}

/**
 * Borrows one revision of a source. Preview and detection read the same
 * snapshot; it opens under its own signal, so canceling one borrower's work
 * never cancels another's open, and it closes when its last borrower releases
 * it. A failed open is not kept: the next borrow opens it again.
 */
export function borrowBrowserScanCleanupSource(ref: string, revision: string) {
    const key = scanCleanupSourceKey(ref, revision);
    let entry = sources.get(key);
    if (entry === undefined) {
        const controller = new AbortController();
        const opened = openSource(ref, revision, controller.signal);
        const promise = opened.then(({ source }) => source);
        const created: ISourceEntry = {
            borrowers: 0,
            controller,
            opened,
            promise,
        };
        promise.catch(() => retire(key, created));
        sources.set(key, created);
        entry = created;
    }
    entry.borrowers += 1;
    const borrowed = entry;
    let released = false;
    return {
        key,
        ref,
        opened: borrowed.promise,
        /** The snapshot failed to open, or was closed; borrow again for a fresh one. */
        get stale() {
            return sources.get(key) !== borrowed;
        },
        /** Lends no new borrower this snapshot. */
        retire: () => retire(key, borrowed),
        release() {
            if (released) {
                return;
            }
            released = true;
            borrowed.borrowers -= 1;
            if (borrowed.borrowers > 0) {
                return;
            }
            retire(key, borrowed);
            borrowed.controller.abort(new DOMException('Scan cleanup source was released.', 'AbortError'));
            void borrowed.opened
                .then(({ source, closeSession }) => Promise.all([closeSession(), source.pdf.loadingTask.destroy()]))
                .catch(() => undefined);
        },
    };
}

export type TBrowserScanCleanupSourceBorrow = ReturnType<typeof borrowBrowserScanCleanupSource>;
