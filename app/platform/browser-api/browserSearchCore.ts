import type {IPdfDocument} from '@app/types/pdfDocument';
import pdfjsLib from '@app/services/pdfjs/runtimeLib';
import {runBrowserPageOpsWorkerRequest} from '@app/platform/browser-api/browserPageOpsWorkerClient';
import {loadBrowserPdfjsDocument} from '@app/platform/browser-api/loadBrowserPdfjsDocument';
import {getPdfPageWithAbort} from '@app/platform/browser-api/pdfjsAbort';
import {browserDocumentStore} from '@app/platform/browserDocumentStore';
import {yieldToBrowser} from '@app/utils/yieldToBrowser';
import {extractBrowserSearchPageData, type IBrowserSearchPageData} from '@app/platform/browser-api/extractBrowserSearchPageText';
import {isBrowserPageOpsWasmFailure} from '@contracts/browserPageOpsWorker';
import {parseDocumentRef} from '@contracts/documentRef';
import {SEARCH_MAX_NORMALIZED_PAGE_TEXT_BYTES} from '@contracts/search';
import type {TPdfjsPageCropStatus} from '@pdf-core/pdfjsPageText';
import {createEvbLayerTextReader} from '@app/platform/browser-api/browserOcrTextCatalog';
import {range} from 'es-toolkit/math';

export const BACKGROUND_SEARCH_PDF_MAX_PAGES_PER_TASK = 32;
/**
 * Bounds idle range-chunk retention on large range-backed scans (e.g. externally
 * OCRed books) without discarding PDF.js's font cache after every page on small
 * and medium vector PDFs.
 */
export const BACKGROUND_SEARCH_PDF_RANGE_CLEANUP_BYTES = 16 * 1024 * 1024;

function measureUtf8Bytes(value: string): number {
    let bytes = 0;
    for (let index = 0; index < value.length; index += 1) {
        const code = value.charCodeAt(index);
        if (code <= 0x7f) {
            bytes += 1;
        } else if (code <= 0x7ff) {
            bytes += 2;
        } else if (code >= 0xd800 && code <= 0xdbff && index + 1 < value.length) {
            const next = value.charCodeAt(index + 1);
            if (next >= 0xdc00 && next <= 0xdfff) {
                bytes += 4;
                index += 1;
            } else {
                bytes += 3;
            }
        } else {
            bytes += 3;
        }
    }
    return bytes;
}

interface IExtractBrowserSearchDocumentTextOptions {
    shouldContinue?: () => Promise<boolean> | boolean;
    /** Aborts work the extraction started outside its own steps. */
    signal?: AbortSignal;
    /** Requests operator-list word boxes only when the caller needs highlight geometry. */
    includeWordBoxes?: boolean;
    /** Optional UTF-8 byte ceiling enforced incrementally while streaming text chunks. */
    maxOutputBytes?: number;
}

interface ILoadBrowserSearchDocumentOptions {
    signal?: AbortSignal;
}

export interface IExtractedBrowserSearchPage extends IBrowserSearchPageData {
    pageNumber: number;
}

export interface IBrowserSearchDocumentPageRecord extends IExtractedBrowserSearchPage {
    pageCount: number;
}

async function throwIfBrowserSearchCanceled(
    shouldContinue?: IExtractBrowserSearchDocumentTextOptions['shouldContinue'],
    signal?: AbortSignal,
) {
    if (signal?.aborted || (await shouldContinue?.()) === false) {
        throw new Error('ERR_BROWSER_SEARCH_CANCELED');
    }
}

async function cleanupBackgroundPdfDocument(pdfDocument: IPdfDocument) {
    if (typeof pdfDocument.cleanup !== 'function') {
        return;
    }
    try {
        await pdfDocument.cleanup();
    } catch {
        // Dedicated background document cache cleanup is a best-effort memory hint.
    }
}

async function pinBrowserSearchSourceRevision(pdfPath: string) {
    if (
        typeof browserDocumentStore.readableRevision === 'function' &&
        typeof browserDocumentStore.assertDocumentRevisionCurrent === 'function'
    ) {
        const {token, byteRevision, instance} = await browserDocumentStore.readableRevision(pdfPath);
        return () =>
            browserDocumentStore.assertDocumentRevisionCurrent(pdfPath, token, {
                strict: true,
                expectedInstance: instance,
                ...(byteRevision === undefined ? {} : {expectedByteRevision: byteRevision}),
            });
    }
    return async () => undefined;
}

/**
 * Resolves effective CropBox vs MediaBox for bounded page windows via one
 * range-backed browser page-ops lookup per window (instead of reopening the
 * document per page), so visible search never substitutes unpositioned full
 * EVB OCR lines when an effective crop is active or crop geometry cannot be
 * proven.
 */
function createBrowserPageCropStatusReader(path: string, pageCount: number) {
    const ref = parseDocumentRef(path);
    // S7: `OP_READ_PAGE_SIZES_SIDECAR` reads page-size/crop metadata for the whole
    // document in one range-backed pass, so reuse that single document-wide pass
    // instead of rescanning the document once per EVB visibility window.
    let cached:
        | {
              statuses: Promise<Map<number, TPdfjsPageCropStatus>>;
              signal: AbortSignal | undefined;
          }
        | undefined;
    const readStatus = async (pageNumber: number, signal?: AbortSignal): Promise<TPdfjsPageCropStatus> => {
        if (ref === null) {
            return 'unknown';
        }
        if (cached === undefined) {
            const pages = range(1, pageCount + 1);
            cached = {
                signal,
                statuses: (async () => {
                    try {
                        const source = await browserDocumentStore.readableBlob(ref);
                        const report = await runBrowserPageOpsWorkerRequest(
                            'readPageCropStatuses',
                            {
                                source,
                                pages,
                            },
                            signal === undefined ? {} : {signal},
                        );
                        if (isBrowserPageOpsWasmFailure(report)) {
                            return new Map<number, TPdfjsPageCropStatus>();
                        }
                        return new Map(report.pages.map((entry) => [entry.pageNumber, entry.cropStatus]));
                    } catch {
                        return new Map<number, TPdfjsPageCropStatus>();
                    }
                })(),
            };
        }
        const entry = cached;
        const statuses = await entry.statuses;
        if (entry.signal?.aborted) {
            if (cached === entry) {
                cached = undefined;
            }
            signal?.throwIfAborted();
            return readStatus(pageNumber, signal);
        }
        return statuses.get(pageNumber) ?? 'unknown';
    };
    return readStatus;
}

export async function loadBrowserSearchDocument(pdfPath: string, loadOptions: ILoadBrowserSearchDocumentOptions = {}) {
    const assertSourceRevisionCurrent = await pinBrowserSearchSourceRevision(pdfPath);
    interface IActiveBackgroundSearchDocument {
        pdfDocument: IPdfDocument;
        rangeFailureSignal: AbortSignal;
        getRangeBytesSinceCleanup: () => number;
        resetRangeBytesSinceCleanup: () => void;
    }

    const openBackgroundDocument = async (signal?: AbortSignal): Promise<IActiveBackgroundSearchDocument> => {
        await assertSourceRevisionCurrent();
        const rangeFailure = new AbortController();
        let rangeBytesSinceCleanup = 0;
        const opened = await loadBrowserPdfjsDocument(pdfPath, {
            ...(signal === undefined ? {} : {signal}),
            onRangeReadFailure: (error) => {
                if (!rangeFailure.signal.aborted) {
                    rangeFailure.abort(error);
                }
            },
            onRangeBytesLoaded: (byteLength) => {
                rangeBytesSinceCleanup += byteLength;
            },
        });
        try {
            await assertSourceRevisionCurrent();
        } catch (error) {
            await opened.loadingTask.destroy().catch(() => {});
            throw error;
        }
        if (rangeFailure.signal.aborted) {
            await opened.loadingTask.destroy().catch(() => {});
            throw rangeFailure.signal.reason;
        }
        return {
            pdfDocument: opened,
            rangeFailureSignal: rangeFailure.signal,
            getRangeBytesSinceCleanup: () => rangeBytesSinceCleanup,
            resetRangeBytesSinceCleanup: () => {
                rangeBytesSinceCleanup = 0;
            },
        };
    };

    let activeDocument: IActiveBackgroundSearchDocument | null = await openBackgroundDocument(loadOptions.signal);
    const pageCount = activeDocument.pdfDocument.numPages;
    let requestedPagesInTask = 0;
    let destroyed = false;
    const wordBoxSupport = new Map<number, boolean>();

    const destroyActiveDocument = async (awaitDestroy: boolean) => {
        const current = activeDocument;
        activeDocument = null;
        requestedPagesInTask = 0;
        if (current === null) {
            return;
        }
        const pending = current.pdfDocument.loadingTask.destroy().catch(() => {});
        if (awaitDestroy && !current.rangeFailureSignal.aborted) {
            await pending;
        }
    };

    const ensureActiveDocument = async (signal?: AbortSignal): Promise<IActiveBackgroundSearchDocument> => {
        if (destroyed) {
            throw new Error('Browser search document has already been destroyed');
        }
        if (activeDocument !== null && activeDocument.rangeFailureSignal.aborted) {
            throw activeDocument.rangeFailureSignal.reason;
        }
        if (activeDocument !== null && requestedPagesInTask < BACKGROUND_SEARCH_PDF_MAX_PAGES_PER_TASK) {
            return activeDocument;
        }
        await destroyActiveDocument(!signal?.aborted);
        if (signal?.aborted) {
            throw new Error('ERR_BROWSER_SEARCH_CANCELED');
        }
        const reopened = await openBackgroundDocument(signal);
        if (destroyed) {
            await reopened.pdfDocument.loadingTask.destroy().catch(() => {});
            throw new Error('Browser search document has already been destroyed');
        }
        activeDocument = reopened;
        requestedPagesInTask = 0;
        return reopened;
    };

    // Pure EVB OCR pages read their decoded lines directly when proven uncropped,
    // resolving visibility and crop status in aligned bounded page windows.
    const readEvbLayerText = createEvbLayerTextReader(pdfPath, pageCount);
    const readPageCropStatus = createBrowserPageCropStatusReader(pdfPath, pageCount);

    const extractPage = async (
        pageNumber: number,
        options: IExtractBrowserSearchDocumentTextOptions = {},
    ): Promise<IExtractedBrowserSearchPage> => {
        const maxOutputBytes = options.maxOutputBytes ?? SEARCH_MAX_NORMALIZED_PAGE_TEXT_BYTES;
        await throwIfBrowserSearchCanceled(options.shouldContinue, options.signal);
        const evbText = await readEvbLayerText(pageNumber, options.signal);
        await throwIfBrowserSearchCanceled(options.shouldContinue, options.signal);
        if (evbText !== undefined) {
            const cropStatus = await readPageCropStatus(pageNumber, options.signal);
            await throwIfBrowserSearchCanceled(options.shouldContinue, options.signal);
            if (cropStatus === 'uncropped') {
                wordBoxSupport.set(pageNumber, false);
                if (measureUtf8Bytes(evbText) > maxOutputBytes) {
                    return {
                        pageNumber,
                        text: '',
                        overBudget: true,
                    };
                }
                // Pure-EVB uncropped pages bypass generic PDF.js operator/text extraction
                // directly, matching catalog and avoiding mismatched word boxes.
                return {
                    pageNumber,
                    text: evbText,
                };
            }
        }
        const active = await ensureActiveDocument(options.signal);
        const {pdfDocument, rangeFailureSignal} = active;
        if (rangeFailureSignal.aborted) {
            throw rangeFailureSignal.reason;
        }
        requestedPagesInTask += 1;
        const pageLoadSignal = options.signal ? AbortSignal.any([options.signal, rangeFailureSignal]) : rangeFailureSignal;
        const page = await getPdfPageWithAbort(pdfDocument, pageNumber, pageLoadSignal).catch((error: unknown) => {
            if (options.signal?.aborted && !rangeFailureSignal.aborted) {
                throw new Error('ERR_BROWSER_SEARCH_CANCELED');
            }
            throw error;
        });
        wordBoxSupport.set(pageNumber, typeof page.getOperatorList === 'function');
        let extractedWithPageCleanup = false;
        try {
            if (rangeFailureSignal.aborted) {
                throw rangeFailureSignal.reason;
            }
            await throwIfBrowserSearchCanceled(options.shouldContinue, options.signal);
            extractedWithPageCleanup = true;
            const pageData = await extractBrowserSearchPageData(page, options.includeWordBoxes === true ? pdfjsLib.OPS : undefined, {
                ...(options.shouldContinue ? {shouldContinue: options.shouldContinue} : {}),
                ...(options.signal === undefined ? {} : {signal: options.signal}),
                failureSignal: rangeFailureSignal,
                maxOutputBytes,
            });
            if (rangeFailureSignal.aborted) {
                throw rangeFailureSignal.reason;
            }
            await throwIfBrowserSearchCanceled(options.shouldContinue, options.signal);
            if (pageData.overBudget === true) {
                return {
                    pageNumber,
                    text: '',
                    overBudget: true,
                };
            }
            return {
                pageNumber,
                ...pageData,
            };
        } finally {
            if (!extractedWithPageCleanup) {
                try {
                    page.cleanup?.();
                } catch {
                    // Best-effort page cleanup on early cancellation.
                }
            }
            if (
                active.getRangeBytesSinceCleanup() >= BACKGROUND_SEARCH_PDF_RANGE_CLEANUP_BYTES &&
                !rangeFailureSignal.aborted &&
                !options.signal?.aborted &&
                (await options.shouldContinue?.()) !== false
            ) {
                active.resetRangeBytesSinceCleanup();
                await cleanupBackgroundPdfDocument(pdfDocument);
            }
        }
    };

    return {
        pageCount,
        extractPage,
        canExtractWordBoxes: (pageNumber: number) => wordBoxSupport.get(pageNumber) !== false,
        destroy: async () => {
            destroyed = true;
            await destroyActiveDocument(true);
        },
    };
}

/**
 * Extracts one page record per iterator step. The next PDF page is not read
 * until the caller asks for the next record, which gives large searches
 * bounded memory and natural backpressure.
 */
export async function* streamBrowserSearchDocumentPages(
    pdfPath: string,
    options: IExtractBrowserSearchDocumentTextOptions = {},
): AsyncGenerator<IBrowserSearchDocumentPageRecord, void, void> {
    const document = await loadBrowserSearchDocument(pdfPath, options.signal === undefined ? {} : {signal: options.signal});
    try {
        for (let pageNumber = 1; pageNumber <= document.pageCount; pageNumber += 1) {
            const page = await document.extractPage(pageNumber, options);
            yield {
                ...page,
                pageCount: document.pageCount,
            };
            if (page.overBudget === true) {
                break;
            }
            await yieldToBrowser();
            await throwIfBrowserSearchCanceled(options.shouldContinue, options.signal);
        }
    } finally {
        await document.destroy();
    }
}

export async function iterateBrowserSearchDocumentPages(
    pdfPath: string,
    onPage: (page: IExtractedBrowserSearchPage, pageCount: number) => Promise<void> | void,
    options: IExtractBrowserSearchDocumentTextOptions = {},
) {
    let pageCount = 0;
    for await (const page of streamBrowserSearchDocumentPages(pdfPath, options)) {
        const {pageCount: totalPages, ...pageData} = page;
        pageCount = totalPages;
        await onPage(pageData, totalPages);
    }
    return pageCount;
}
