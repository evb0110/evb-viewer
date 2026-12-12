import type { IPdfDocument } from '@app/types/pdfDocument';
import { runBrowserPageOpsWorkerRequest } from '@app/platform/browser-api/browserPageOpsWorkerClient';
import { openBrowserPdfRevision, type TBrowserPdfRevision } from '@app/platform/browser-api/browserPdfRevision';
import { loadBrowserPdfDocument } from '@app/platform/browser-api/loadBrowserPdfDocument';
import { getPdfPageWithAbort } from '@app/platform/browser-api/pdfPageAbort';
import { awaitWithAbort } from '@app/utils/asyncHelpers';
import { yieldToBrowser } from '@app/utils/yieldToBrowser';
import { extractBrowserSearchPageData, type IBrowserSearchPageData } from '@app/platform/browser-api/extractBrowserSearchPageText';
import { isBrowserPageOpsWasmFailure } from '@contracts/browserPageOpsWorker';
import { SEARCH_MAX_NORMALIZED_PAGE_TEXT_BYTES } from '@contracts/search';
import type { TPdfPageCropStatus } from '@pdf-core/pdfPageText';
import { createEvbLayerTextReader, EVB_LAYER_WINDOW_PAGES } from '@app/platform/browser-api/browserOcrTextCatalog';
import { range } from 'es-toolkit/math';

export const RECENT_WORD_GEOMETRY_MAX_PAGES = 32;
export const RECENT_WORD_GEOMETRY_MAX_WORDS = 32_768;
export const RECENT_WORD_GEOMETRY_MAX_BYTES = SEARCH_MAX_NORMALIZED_PAGE_TEXT_BYTES;
const WORD_GEOMETRY_ENTRY_OVERHEAD_BYTES = 32;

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

function measureWordGeometryBytes(page: IExtractedBrowserSearchPage): number {
    let bytes = measureUtf8Bytes(page.text);
    if (page.words !== undefined) {
        for (const word of page.words) {
            bytes += measureUtf8Bytes(word.text) + WORD_GEOMETRY_ENTRY_OVERHEAD_BYTES;
        }
    }
    return bytes;
}

function createBrowserSearchCanceledError() {
    return new Error('ERR_BROWSER_SEARCH_CANCELED');
}

function createDestroyedError() {
    return new Error('Browser search document has already been destroyed');
}

function toError(error: unknown) {
    return error instanceof Error ? error : new Error(String(error));
}

function combineSignals(...signals: Array<AbortSignal | undefined>): AbortSignal | undefined {
    const active: AbortSignal[] = [];
    for (const signal of signals) {
        if (signal !== undefined && !active.includes(signal)) {
            active.push(signal);
        }
    }
    if (active.length === 0) {
        return undefined;
    }
    if (active.length === 1) {
        return active[0];
    }
    return AbortSignal.any(active);
}

interface IExtractBrowserSearchDocumentTextOptions {
    shouldContinue?: () => Promise<boolean> | boolean;
    /** Aborts work the extraction started outside its own steps. */
    signal?: AbortSignal;
    /** Requests positioned text-item word boxes only when the caller needs highlight geometry. */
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
    ...signals: Array<AbortSignal | undefined>
) {
    if (signals.some((signal) => signal?.aborted) || (await shouldContinue?.()) === false) {
        throw createBrowserSearchCanceledError();
    }
}

async function openPinnedSearchRevision(pdfPath: string, signal?: AbortSignal) {
    try {
        return await awaitWithAbort(openBrowserPdfRevision(pdfPath), signal);
    } catch (error) {
        if (signal?.aborted) {
            throw createBrowserSearchCanceledError();
        }
        throw error;
    }
}

interface IBrowserPageCropStatusReaderOptions {
    pinnedRevision: TBrowserPdfRevision;
    assertRevisionCurrent: (signal?: AbortSignal) => Promise<void>;
    stopSignal: AbortSignal;
}

/**
 * Read crop statuses in the same bounded windows as OCR layer text. If a
 * page has a crop or the crop is unknown, extract visible text from the page.
 */
function createBrowserPageCropStatusReader(pageCount: number, options: IBrowserPageCropStatusReaderOptions) {
    const { pinnedRevision, assertRevisionCurrent, stopSignal } = options;
    let cached:
        | {
              firstPage: number;
              statuses: Promise<Map<number, TPdfPageCropStatus>>;
              signal: AbortSignal | undefined;
          }
        | undefined;

    const clear = () => {
        cached = undefined;
    };

    const readStatus = async (pageNumber: number, signal?: AbortSignal): Promise<TPdfPageCropStatus> => {
        const firstPage = pageNumber - ((pageNumber - 1) % EVB_LAYER_WINDOW_PAGES);
        if (cached?.firstPage !== firstPage) {
            const pages = range(firstPage, Math.min(pageCount + 1, firstPage + EVB_LAYER_WINDOW_PAGES));
            const runCropRequest = async (source: Blob) => {
                const report = await awaitWithAbort(
                    runBrowserPageOpsWorkerRequest(
                        'readPageCropStatuses',
                        {
                            source,
                            pages,
                        },
                        signal === undefined ? {} : { signal },
                    ),
                    stopSignal,
                );
                if (isBrowserPageOpsWasmFailure(report)) {
                    return new Map<number, TPdfPageCropStatus>();
                }
                return new Map(report.pages.map((entry) => [entry.pageNumber, entry.cropStatus]));
            };
            const statuses = (async () => {
                await assertRevisionCurrent(signal);
                try {
                    return await pinnedRevision.withBlob(runCropRequest, combineSignals(stopSignal, signal));
                } catch (error) {
                    if (stopSignal.aborted || signal?.aborted) {
                        throw error;
                    }
                    return new Map<number, TPdfPageCropStatus>();
                } finally {
                    await assertRevisionCurrent(signal);
                }
            })();
            cached = { firstPage, signal, statuses };
        }
        const entry = cached;
        let statuses: Map<number, TPdfPageCropStatus>;
        try {
            statuses = await awaitWithAbort(entry.statuses, combineSignals(stopSignal, signal));
        } catch (error) {
            if (cached === entry && (entry.signal?.aborted || stopSignal.aborted)) {
                cached = undefined;
            }
            if (entry.signal?.aborted && !signal?.aborted && !stopSignal.aborted) {
                return readStatus(pageNumber, signal);
            }
            throw error;
        }
        if (entry.signal?.aborted) {
            if (cached === entry) {
                cached = undefined;
            }
            if (stopSignal.aborted) {
                throw stopSignal.reason;
            }
            if (signal?.aborted) {
                throw createBrowserSearchCanceledError();
            }
            return readStatus(pageNumber, signal);
        }
        return statuses.get(pageNumber) ?? 'unknown';
    };

    return {
        readStatus,
        clear,
    };
}

interface IRecentWordGeometryEntry {
    page: IExtractedBrowserSearchPage;
    wordCount: number;
    byteLength: number;
}

async function openBrowserSearchDocument(
    pdfPath: string,
    loadOptions: ILoadBrowserSearchDocumentOptions,
    { retainWordGeometry }: { retainWordGeometry: boolean },
) {
    await throwIfBrowserSearchCanceled(undefined, loadOptions.signal);
    const pinnedRevision = await openPinnedSearchRevision(pdfPath, loadOptions.signal);
    await throwIfBrowserSearchCanceled(undefined, loadOptions.signal);

    let activeDocument: IPdfDocument | null = null;
    let destroyed = false;
    let destroyPromise: Promise<void> | null = null;
    const failureController = new AbortController();
    const failureSignal = failureController.signal;
    const destroyController = new AbortController();
    const stopSignal = AbortSignal.any([failureSignal, destroyController.signal]);

    const wordBoxSupport = new Map<number, boolean>();
    const recentWordGeometry = new Map<number, IRecentWordGeometryEntry>();
    let cachedWordCount = 0;
    let cachedGeometryBytes = 0;
    let evbLayerReader: ((pageNumber: number, signal?: AbortSignal) => Promise<string | undefined>) | null = null;
    let cropStatusReader: ReturnType<typeof createBrowserPageCropStatusReader> | null = null;

    const clearRetainedState = () => {
        recentWordGeometry.clear();
        cachedWordCount = 0;
        cachedGeometryBytes = 0;
        wordBoxSupport.clear();
        evbLayerReader = null;
        cropStatusReader?.clear();
        cropStatusReader = null;
    };

    const destroyActiveDocument = async (awaitDestroy: boolean) => {
        const current = activeDocument;
        activeDocument = null;
        if (current === null) {
            return;
        }
        const pending = current.loadingTask.destroy().catch(() => {});
        if (awaitDestroy && !failureSignal.aborted) {
            await pending;
        }
    };

    const recordFatalFailure = (error: unknown): Error => {
        const fatal = toError(error);
        if (!failureSignal.aborted) {
            failureController.abort(fatal);
        }
        clearRetainedState();
        void destroyActiveDocument(false);
        return failureSignal.reason instanceof Error ? failureSignal.reason : fatal;
    };

    const throwIfDestroyedOrFailed = () => {
        if (destroyed) {
            throw createDestroyedError();
        }
        if (failureSignal.aborted) {
            throw failureSignal.reason;
        }
    };

    const opened = await loadBrowserPdfDocument(pinnedRevision, {
        ...(loadOptions.signal === undefined ? {} : { signal: loadOptions.signal }),
        onRangeReadFailure: (error) => {
            recordFatalFailure(error);
        },
    }).catch((error: unknown) => {
        if (failureSignal.aborted) {
            throw failureSignal.reason;
        }
        if (loadOptions.signal?.aborted) {
            throw createBrowserSearchCanceledError();
        }
        throw error;
    });
    activeDocument = opened;
    if (failureSignal.aborted) {
        await destroyActiveDocument(false);
        throw failureSignal.reason;
    }
    if (loadOptions.signal?.aborted) {
        await destroyActiveDocument(true);
        throw createBrowserSearchCanceledError();
    }
    try {
        await awaitWithAbort(pinnedRevision.assertCurrent(), combineSignals(failureSignal, loadOptions.signal));
    } catch (error) {
        if (failureSignal.aborted) {
            await destroyActiveDocument(false);
            throw failureSignal.reason;
        }
        if (loadOptions.signal?.aborted) {
            await destroyActiveDocument(true);
            throw createBrowserSearchCanceledError();
        }
        await destroyActiveDocument(true);
        throw error;
    }
    if (loadOptions.signal?.aborted) {
        await destroyActiveDocument(true);
        throw createBrowserSearchCanceledError();
    }

    const pageCount = opened.numPages;

    const assertRevisionCurrent = async (
        signal?: AbortSignal,
        shouldContinue?: IExtractBrowserSearchDocumentTextOptions['shouldContinue'],
    ) => {
        throwIfDestroyedOrFailed();
        await throwIfBrowserSearchCanceled(shouldContinue, signal, loadOptions.signal);
        const checkSignal = combineSignals(stopSignal, loadOptions.signal, signal);
        try {
            await awaitWithAbort(pinnedRevision.assertCurrent(), checkSignal);
        } catch (error) {
            if (destroyed) {
                throw createDestroyedError();
            }
            if (failureSignal.aborted) {
                throw failureSignal.reason;
            }
            if (signal?.aborted || loadOptions.signal?.aborted) {
                throw createBrowserSearchCanceledError();
            }
            throw recordFatalFailure(error);
        }
        throwIfDestroyedOrFailed();
        await throwIfBrowserSearchCanceled(shouldContinue, signal, loadOptions.signal);
    };

    const evictCachedWordGeometry = (pageNumber: number) => {
        const existing = recentWordGeometry.get(pageNumber);
        if (existing === undefined) {
            return;
        }
        recentWordGeometry.delete(pageNumber);
        cachedWordCount -= existing.wordCount;
        cachedGeometryBytes -= existing.byteLength;
    };

    const rememberWordGeometry = (page: IExtractedBrowserSearchPage) => {
        const wordCount = page.words?.length ?? 0;
        if (wordCount === 0 || wordCount > RECENT_WORD_GEOMETRY_MAX_WORDS) {
            return;
        }
        const byteLength = measureWordGeometryBytes(page);
        if (byteLength > RECENT_WORD_GEOMETRY_MAX_BYTES) {
            return;
        }
        evictCachedWordGeometry(page.pageNumber);
        while (
            recentWordGeometry.size >= RECENT_WORD_GEOMETRY_MAX_PAGES ||
            cachedWordCount + wordCount > RECENT_WORD_GEOMETRY_MAX_WORDS ||
            cachedGeometryBytes + byteLength > RECENT_WORD_GEOMETRY_MAX_BYTES
        ) {
            const oldestPage = recentWordGeometry.keys().next().value;
            if (oldestPage === undefined) {
                break;
            }
            evictCachedWordGeometry(oldestPage);
        }
        recentWordGeometry.set(page.pageNumber, { page, wordCount, byteLength });
        cachedWordCount += wordCount;
        cachedGeometryBytes += byteLength;
    };

    const requireActiveDocument = (): IPdfDocument => {
        throwIfDestroyedOrFailed();
        if (activeDocument === null) {
            throw createDestroyedError();
        }
        return activeDocument;
    };

    // Pure EVB OCR pages read their decoded lines directly when proven uncropped,
    // resolving visibility and crop status in bounded passes.
    evbLayerReader = createEvbLayerTextReader(pinnedRevision, pageCount);
    cropStatusReader = createBrowserPageCropStatusReader(pageCount, {
        pinnedRevision,
        assertRevisionCurrent: (signal) => assertRevisionCurrent(signal),
        stopSignal,
    });

    const readEvbTextSafe = async (pageNumber: number, signal?: AbortSignal): Promise<string | undefined> => {
        const reader = evbLayerReader;
        if (reader === null) {
            throwIfDestroyedOrFailed();
            return undefined;
        }
        try {
            return await awaitWithAbort(reader(pageNumber, signal), combineSignals(stopSignal, loadOptions.signal, signal));
        } catch (error) {
            if (destroyed) {
                throw createDestroyedError();
            }
            if (failureSignal.aborted) {
                throw failureSignal.reason;
            }
            if (signal?.aborted || loadOptions.signal?.aborted) {
                throw createBrowserSearchCanceledError();
            }
            throw error;
        }
    };

    const readCropStatusSafe = async (pageNumber: number, signal?: AbortSignal): Promise<TPdfPageCropStatus> => {
        const reader = cropStatusReader;
        if (reader === null) {
            throwIfDestroyedOrFailed();
            return 'unknown';
        }
        try {
            return await reader.readStatus(pageNumber, signal);
        } catch (error) {
            if (destroyed) {
                throw createDestroyedError();
            }
            if (failureSignal.aborted) {
                throw failureSignal.reason;
            }
            if (signal?.aborted || loadOptions.signal?.aborted) {
                throw createBrowserSearchCanceledError();
            }
            throw error;
        }
    };

    const extractPage = async (
        pageNumber: number,
        options: IExtractBrowserSearchDocumentTextOptions = {},
    ): Promise<IExtractedBrowserSearchPage> => {
        throwIfDestroyedOrFailed();
        const maxOutputBytes = options.maxOutputBytes ?? SEARCH_MAX_NORMALIZED_PAGE_TEXT_BYTES;
        await throwIfBrowserSearchCanceled(options.shouldContinue, options.signal, loadOptions.signal);
        throwIfDestroyedOrFailed();

        if (options.includeWordBoxes === true && recentWordGeometry.has(pageNumber)) {
            await assertRevisionCurrent(options.signal, options.shouldContinue);
            const cachedGeometry = recentWordGeometry.get(pageNumber)?.page;
            if (cachedGeometry !== undefined) {
                evictCachedWordGeometry(pageNumber);
                if (measureUtf8Bytes(cachedGeometry.text) > maxOutputBytes) {
                    return {
                        pageNumber,
                        text: '',
                        overBudget: true,
                    };
                }
                return cachedGeometry;
            }
        }

        const effectiveCancelSignal = combineSignals(loadOptions.signal, options.signal);
        await assertRevisionCurrent(options.signal, options.shouldContinue);
        const evbText = await readEvbTextSafe(pageNumber, effectiveCancelSignal);
        throwIfDestroyedOrFailed();
        await throwIfBrowserSearchCanceled(options.shouldContinue, options.signal, loadOptions.signal);
        if (evbText !== undefined) {
            const cropStatus = await readCropStatusSafe(pageNumber, effectiveCancelSignal);
            throwIfDestroyedOrFailed();
            await throwIfBrowserSearchCanceled(options.shouldContinue, options.signal, loadOptions.signal);
            if (cropStatus === 'uncropped') {
                await assertRevisionCurrent(options.signal, options.shouldContinue);
                wordBoxSupport.set(pageNumber, false);
                if (measureUtf8Bytes(evbText) > maxOutputBytes) {
                    return {
                        pageNumber,
                        text: '',
                        overBudget: true,
                    };
                }
                // Pure-EVB uncropped pages bypass generic text extraction directly,
                // matching catalog and avoiding mismatched word boxes.
                return {
                    pageNumber,
                    text: evbText,
                };
            }
        }

        const pdfDocument = requireActiveDocument();
        const pageLoadSignal = combineSignals(stopSignal, effectiveCancelSignal)!;
        const page = await getPdfPageWithAbort(pdfDocument, pageNumber, pageLoadSignal).catch((error: unknown) => {
            if (destroyed) {
                throw createDestroyedError();
            }
            if (failureSignal.aborted) {
                throw failureSignal.reason;
            }
            if (effectiveCancelSignal?.aborted) {
                throw createBrowserSearchCanceledError();
            }
            throw error;
        });
        const wantWordBoxes = options.includeWordBoxes === true;
        let extractedWithPageCleanup = false;
        try {
            throwIfDestroyedOrFailed();
            await throwIfBrowserSearchCanceled(options.shouldContinue, options.signal, loadOptions.signal);
            extractedWithPageCleanup = true;
            const pageData = await extractBrowserSearchPageData(page, {
                ...(wantWordBoxes || retainWordGeometry ? { includeWordBoxes: true } : {}),
                ...(options.shouldContinue ? { shouldContinue: options.shouldContinue } : {}),
                ...(effectiveCancelSignal === undefined ? {} : { signal: effectiveCancelSignal }),
                failureSignal: stopSignal,
                maxOutputBytes,
            });
            throwIfDestroyedOrFailed();
            await throwIfBrowserSearchCanceled(options.shouldContinue, options.signal, loadOptions.signal);
            await assertRevisionCurrent(options.signal, options.shouldContinue);
            if (pageData.textUnavailable === true) {
                wordBoxSupport.set(pageNumber, false);
                return { pageNumber, text: '', textUnavailable: true };
            }
            if (pageData.overBudget === true) {
                wordBoxSupport.set(pageNumber, false);
                return {
                    pageNumber,
                    text: '',
                    overBudget: true,
                };
            }
            const hasWordBoxes =
                pageData.words !== undefined &&
                pageData.words.length > 0 &&
                pageData.pageWidth !== undefined &&
                pageData.pageHeight !== undefined;
            if (wantWordBoxes || retainWordGeometry) {
                wordBoxSupport.set(pageNumber, hasWordBoxes);
            }
            const extractedPage: IExtractedBrowserSearchPage = {
                pageNumber,
                ...pageData,
            };
            if (wantWordBoxes) {
                return extractedPage;
            }
            if (retainWordGeometry && hasWordBoxes) {
                rememberWordGeometry(extractedPage);
            }
            return {
                pageNumber,
                text: pageData.text,
                ...(pageData.incompleteText ? { incompleteText: true } : {}),
                ...(pageData.croppedText === undefined ? {} : { croppedText: pageData.croppedText }),
            };
        } finally {
            if (!extractedWithPageCleanup) {
                try {
                    page.cleanup?.();
                } catch {
                    // Best-effort page cleanup on early cancellation.
                }
            }
        }
    };

    return {
        pageCount,
        extractPage,
        canExtractWordBoxes: (pageNumber: number) => !destroyed && !failureSignal.aborted && wordBoxSupport.get(pageNumber) !== false,
        destroy: () => {
            if (destroyPromise !== null) {
                return destroyPromise;
            }
            destroyed = true;
            if (!destroyController.signal.aborted) {
                destroyController.abort(createDestroyedError());
            }
            clearRetainedState();
            destroyPromise = destroyActiveDocument(true);
            return destroyPromise;
        },
    };
}

export async function loadBrowserSearchDocument(pdfPath: string, loadOptions: ILoadBrowserSearchDocumentOptions = {}) {
    return openBrowserSearchDocument(pdfPath, loadOptions, { retainWordGeometry: true });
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
    await throwIfBrowserSearchCanceled(options.shouldContinue, options.signal);
    const document = await openBrowserSearchDocument(pdfPath, options.signal === undefined ? {} : { signal: options.signal }, {
        retainWordGeometry: false,
    });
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
