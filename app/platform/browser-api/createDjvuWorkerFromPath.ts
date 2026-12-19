import type { TBrowserHeavyWorkerPriority } from '@app/platform/browser-api/browserWorkerAdmission';
import { resolveInteractiveWorkerPoolSize } from '@app/platform/browser-api/browserWorkerClient';
import { rendererHeavyWorkClient } from '@app/platform/browser-api/rendererHeavyWork';
import type { TDocumentRef } from '@contracts/documentRef';
import { requirePageNumber } from '@contracts/pageNumbers';
import type { IDjvuPagePreviewOptions } from '@contracts/electronApiDjvu';
import type { IDocumentsFileIoCapability } from '@contracts/electronApiDocuments';
import { browserDocumentStore, isBrowserDocumentRef } from '@app/platform/browserDocumentStore';
import {
    createBrowserDjvuWorker,
    isDjvuWorkerReclaimedError,
    type IDjvuComponentDirectory,
    type IDjvuComponentRequest,
    type IDjvuOutlineRawItem,
    type IDjvuPageSize,
    type IDjvuPageTextRaw,
    type IDjvuWorker,
} from '@app/platform/browser-api/browserDjvuWorkerClient';
import { isAbortError } from '@contracts/isAbortError';
import type { IDjvuTextRawZone } from '@djvu-core/djvuTypes';
import { awaitWithAbort } from '@app/utils/asyncHelpers';
import { djvuSearchPageGeometry, djvuSearchWord, hasUsableDjvuRawBox, type IDjvuSearchPageGeometry } from '@djvu-core/djvuSearchGeometry';
import {
    getDjvuWorkerPageSizes,
    isIndirectDjvuHeader,
    parseDjvuPageHead,
    readBrowserDjvuSourceLayout,
    setDjvuWorkerPageSizes,
    type IBrowserDjvuSourceLayout,
    type TDjvuRangeReader,
} from '@app/platform/browser-api/browserDjvuSource';
import {
    createBrowserDjvuComponentSession,
    createDjvuComponentReader,
    readValidatedDjvuComponentDirectory,
} from '@app/platform/browser-api/browserDjvuComponents';
import type { IPagePreviewOutlineItem } from '@app/modules/document-viewer/public';
import { getRawElectronPlatformApi } from '@app/utils/electronPlatformBridge';
import { yieldToBrowser } from '@app/utils/yieldToBrowser';
import {
    SEARCH_EXCERPT_CONTEXT_CHARS,
    SEARCH_REGEX_MAX_EXECUTION_MS,
    SEARCH_RESULT_LIMIT,
    type IPdfSearchProgress,
    type IPdfSearchResponse,
    type TSearchResultOffset,
} from '@contracts/search';
import {
    assembleSearchablePageTextItems,
    buildPdfSearchExcerpt,
    PDF_SEARCH_PROGRESS_RESULT_BATCH_LIMIT,
    validateSearchQuery,
    type IResolvedSearchMatchOptions,
} from '@pdf-core/pdfSearchCore';
import { matchBrowserSearchPageWindow } from '@app/platform/browser-api/matchBrowserSearchPageWindow';
import { createRequestId, parseRequestId, type IOcrWord, type TRequestId } from '@contracts/shared';
import { createNativeDjvuTextSearchBridge } from '@app/platform/browser-api/createNativeDjvuTextSearchBridge';
import {
    resolveDjvuEffectivePreviewDimensions,
    resolveDjvuPreviewCaps,
    resolveDjvuPreviewResolutionPlan,
} from '@app/utils/djvuPreviewResolution';
import { renderDjvuPagePreviewBlob } from '@app/platform/browser-api/browserDjvuRasterizer';
import { PdfCombineCapabilityError } from '@contracts/pdfCombineErrors';
import {
    DESKTOP_DJVUJS_PREVIEW_MAX_PAGES,
    DJVU_PREVIEW_MAX_OUTPUT_PIXELS,
    DJVU_OUTLINE_MAX_DEPTH,
    DJVU_OUTLINE_MAX_NODES,
    DJVU_OUTLINE_MAX_TITLE_CHARS,
    DJVU_SEARCH_MAX_PAGE_TEXT_CHARS,
    DJVU_SEARCH_MAX_PAGE_ZONES,
} from '@contracts/djvuResourceLimits';

const DJVU_DESKTOP_DJVUJS_PREVIEW_MAX_BYTES = 96 * 1024 * 1024;
// DIRM component flags: the low six bits mark a page.
const DJVU_DIRM_PAGE_FLAG = 1;
const DJVU_DIRM_TYPE_MASK = 0x3f;
const DJVU_PAGE_TABLE_CACHE_ENTRIES = 8;

interface IDjvuDocumentWitness {
    readonly size: number;
    readonly modifiedAt?: number | undefined;
    readonly bytesDigest: string;
}

class DjvuDocumentRevisionMismatchError extends Error {
    public readonly code = 'DJVU_DOCUMENT_CHANGED' as const;

    public constructor(message = 'DjVu document changed on disk since it was opened') {
        super(message);
        this.name = 'DjvuDocumentRevisionMismatchError';
    }
}

function digestDjvuBytes(bytes: Uint8Array): string {
    // Two independent 32-bit rolling hashes over all bytes (zero allocation,
    // synchronous) so even same-size, same-mtime replacements are detected.
    let h1 = 0x811c9dc5;
    let h2 = 0x9e3779b1;
    for (let index = 0; index < bytes.length; index += 1) {
        const value = bytes[index]!;
        h1 = Math.imul(h1 ^ value, 0x01000193);
        h2 = Math.imul(h2 ^ ((value + index) & 0xff), 0x85ebca6b);
        h2 = (h2 << 13) | (h2 >>> 19);
    }
    return `${(h1 >>> 0).toString(16).padStart(8, '0')}${(h2 >>> 0).toString(16).padStart(8, '0')}`;
}

interface IDjvuWorkerReadOptions {
    onIndirectComponents?: (components: Array<{ id: string; file: File }>) => void;
    signal?: AbortSignal;
    /** Conversion and export run as `batch`; viewing stays `interactive`. */
    priority?: TBrowserHeavyWorkerPriority;
    /** Called when global memory pressure reclaims an idle desktop decoder worker. */
    onReclaimed?: () => void;
    /** Expected desktop document witness when reopening an evicted worker. */
    expectedWitness?: IDjvuDocumentWitness;
    /** Captures the initial desktop document witness for later reopen verification. */
    onWitness?: (witness: IDjvuDocumentWitness) => void;
}

type TBrowserDjvuWorker = Awaited<ReturnType<typeof createDjvuWorkerFromPath>>;

interface IDjvuWorkerTextSearchOptions {
    resultOffset?: TSearchResultOffset;
    matchOptions: IResolvedSearchMatchOptions;
    onProgress?: ((progress: IPdfSearchProgress) => void) | undefined;
    pageCount: number;
    query: string;
    requestId: TRequestId;
    signal: AbortSignal;
}

interface ISharedBrowserDjvuWorker {
    refs: number;
    worker: Promise<TBrowserDjvuWorker>;
}

const sharedViewingWorkers = new Map<TDocumentRef, ISharedBrowserDjvuWorker>();

type TDjvuDocumentFileReader = Pick<IDocumentsFileIoCapability, 'statFile' | 'readFile' | 'readFileRange'>;

function nativeDjvuCapabilityError(operation: string, message: string, cause?: unknown) {
    return new PdfCombineCapabilityError('native-unavailable', message, {
        operation,
        ...(cause === undefined ? {} : { cause }),
    });
}

interface IDjvuRenderedPageObjectUrl {
    objectUrl: string;
    renderedPx: number;
    renderedHeightPx?: number;
    encodedBytes?: number;
}

interface IDjvuSourceReader {
    fileSize: number;
    /** Set for a browser document: when the stored snapshot was written. */
    modifiedAt?: number;
    /** Identifies this version of the file, so its page table can be reused. */
    versionKey: string;
    readRange: TDjvuRangeReader;
}

async function openBrowserDjvuSourceReader(path: TDocumentRef): Promise<IDjvuSourceReader> {
    const { size, modifiedAt } = await browserDocumentStore.stat(path);
    return {
        fileSize: size,
        modifiedAt,
        versionKey: `${path}\u0000${size}\u0000${modifiedAt}`,
        readRange: async (offset, length) => {
            const bytes = await browserDocumentStore.readRange(path, offset, length);
            if (bytes.byteLength !== length) {
                throw new Error(`Browser DjVu source returned ${bytes.byteLength} bytes for requested ${length} byte range`);
            }
            return bytes;
        },
    };
}

async function openDesktopDjvuSourceReader(path: TDocumentRef): Promise<IDjvuSourceReader> {
    const documents = getDesktopDocumentsCapability(path);
    const { size, modifiedAt } = await documents.statFile(path);
    return {
        fileSize: size,
        ...(modifiedAt === undefined ? {} : { modifiedAt }),
        // Desktop previews are short-lived; their page table is not reused.
        versionKey: '',
        readRange: async (offset, length) => {
            const bytes = await documents.readFileRange(path, offset, length);
            if (bytes.byteLength !== length) {
                throw new Error(`DjVu source returned ${bytes.byteLength} bytes for requested ${length} byte range`);
            }
            return bytes;
        },
    };
}

function getDesktopDocumentsCapability(path: TDocumentRef) {
    const platform = getRawElectronPlatformApi();
    if (!platform) {
        throw nativeDjvuCapabilityError('djvu-read', `Native DjVu document file capability is unavailable for desktop path: ${path}`);
    }

    return platform.documentFiles satisfies TDjvuDocumentFileReader;
}

function getDesktopDjvuPreviewCapability(path: TDocumentRef) {
    if (isBrowserDocumentRef(path)) {
        return null;
    }

    const platform = getRawElectronPlatformApi();
    if (!platform) {
        throw nativeDjvuCapabilityError('djvu-preview', `Native DjVu preview capability is unavailable for desktop path: ${path}`);
    }
    const djvu = platform.djvu;
    if (
        typeof djvu.getInfo !== 'function' ||
        typeof djvu.getPageSourceInfo !== 'function' ||
        typeof djvu.getPageSizes !== 'function' ||
        typeof djvu.renderPagePreview !== 'function' ||
        typeof djvu.cancelPagePreview !== 'function'
    ) {
        throw nativeDjvuCapabilityError('djvu-preview', `Native DjVu preview capability is unavailable for desktop path: ${path}`);
    }
    return djvu;
}

async function shouldUseNativeDesktopDjvuPreview(path: TDocumentRef, signal?: AbortSignal) {
    throwIfCanceled(signal);
    const nativeDjvu = getDesktopDjvuPreviewCapability(path);
    if (!nativeDjvu) {
        return null;
    }

    try {
        const documents = getDesktopDocumentsCapability(path);

        const { size } = await documents.statFile(path);
        throwIfCanceled(signal);
        if (
            size > DJVU_DESKTOP_DJVUJS_PREVIEW_MAX_BYTES ||
            (size >= 25 && isIndirectDjvuHeader(await documents.readFileRange(path, 0, 25)))
        ) {
            throwIfCanceled(signal);
            return nativeDjvu;
        }
        throwIfCanceled(signal);

        // File size is not a safe proxy for DjVu complexity. A tiny bundled
        // document may still have more pages than the browser renderer can
        // represent, so obtain the scalar native page count before allowing
        // the compatibility decoder to load the source bytes.
        const info = await nativeDjvu.getInfo(path);
        throwIfCanceled(signal);
        return info.pageCount > DESKTOP_DJVUJS_PREVIEW_MAX_PAGES ? nativeDjvu : null;
    } catch (error) {
        if (signal?.aborted) {
            throw new Error('DjVu conversion canceled', { cause: error });
        }
        if (error instanceof PdfCombineCapabilityError) {
            throw error;
        }
        return nativeDjvu;
    }
}

function throwIfCanceled(signal?: AbortSignal) {
    if (signal?.aborted) {
        throw new Error('DjVu conversion canceled');
    }
}

interface ICachedDjvuPageTableEntry {
    promise: Promise<IDjvuPageSize[]>;
    controller: AbortController | null;
    waiters: number;
    settled: boolean;
}

const pageTableCache = new Map<string, ICachedDjvuPageTableEntry>();

export { getDjvuWorkerPageSizes };

/**
 * Reads every page size from the INFO chunk at the start of its component.
 * DjVu.js does not hold the sizes of pages it has not loaded, and reading a
 * few header bytes per page keeps the whole table cheap for any page count.
 */
async function readDjvuPageTable(
    layout: IBrowserDjvuSourceLayout,
    directory: IDjvuComponentDirectory | null,
    signal?: AbortSignal,
): Promise<IDjvuPageSize[]> {
    throwIfCanceled(signal);
    const pageRequests: IDjvuComponentRequest[] = directory
        ? directory.flags.flatMap((flags, index) =>
              (flags & DJVU_DIRM_TYPE_MASK) === DJVU_DIRM_PAGE_FLAG
                  ? [
                        {
                            index,
                            name: directory.names[index] ?? '',
                        },
                    ]
                  : [],
          )
        : [
              {
                  index: 0,
                  name: '',
              },
          ];
    if (pageRequests.length === 0) {
        return [];
    }
    const heads = await layout.readComponentHeads(pageRequests, signal).catch((error: unknown) => {
        throwIfCanceled(signal);
        throw error;
    });
    throwIfCanceled(signal);
    return heads.map((head, pageIndex) => parseDjvuPageHead(head, pageIndex + 1));
}

function readCachedDjvuPageTable(versionKey: string, read: (signal?: AbortSignal) => Promise<IDjvuPageSize[]>, signal?: AbortSignal) {
    throwIfCanceled(signal);
    if (!versionKey) {
        return read(signal);
    }
    let entry = pageTableCache.get(versionKey);
    if (entry) {
        pageTableCache.delete(versionKey);
        pageTableCache.set(versionKey, entry);
    } else {
        const controller = new AbortController();
        const created: ICachedDjvuPageTableEntry = {
            promise: Promise.resolve([]),
            controller,
            waiters: 0,
            settled: false,
        };
        created.promise = read(controller.signal).finally(() => {
            created.settled = true;
            created.controller = null;
        });
        created.promise.catch(() => {
            if (pageTableCache.get(versionKey) === created) {
                pageTableCache.delete(versionKey);
            }
        });
        entry = created;
        pageTableCache.set(versionKey, created);
        for (const key of pageTableCache.keys()) {
            if (pageTableCache.size <= DJVU_PAGE_TABLE_CACHE_ENTRIES) {
                break;
            }
            pageTableCache.delete(key);
        }
    }
    if (entry.settled) {
        return entry.promise;
    }
    const activeEntry = entry;
    activeEntry.waiters += 1;
    let released = false;
    const releaseWaiter = () => {
        if (released) {
            return;
        }
        released = true;
        activeEntry.waiters = Math.max(0, activeEntry.waiters - 1);
    };
    return new Promise<IDjvuPageSize[]>((resolve, reject) => {
        const onAbort = () => {
            releaseWaiter();
            if (activeEntry.waiters === 0 && !activeEntry.settled) {
                if (pageTableCache.get(versionKey) === activeEntry) {
                    pageTableCache.delete(versionKey);
                }
                activeEntry.controller?.abort();
            }
            reject(new Error('DjVu conversion canceled'));
        };
        signal?.addEventListener('abort', onAbort, { once: true });
        activeEntry.promise.then(
            (value) => {
                signal?.removeEventListener('abort', onAbort);
                releaseWaiter();
                resolve(value);
            },
            (error: unknown) => {
                signal?.removeEventListener('abort', onAbort);
                releaseWaiter();
                reject(error);
            },
        );
    });
}

function buildBrowserDjvuSearchPage(pageText: IDjvuPageTextRaw) {
    if (pageText.text.length > DJVU_SEARCH_MAX_PAGE_TEXT_CHARS) {
        throw new Error(`DjVu page text exceeds the ${DJVU_SEARCH_MAX_PAGE_TEXT_CHARS}-character search limit`);
    }
    const zones = pageText.zones?.filter((zone) => Boolean(zone.text)) ?? [];
    if (zones.length === 0) {
        return {
            text: pageText.text,
            zoneSpans: [] as Array<{
                startOffset: number;
                endOffset: number;
                zone: IDjvuTextRawZone;
            }>,
        };
    }
    if (zones.length > DJVU_SEARCH_MAX_PAGE_ZONES) {
        throw new Error(`DjVu page text zones exceed the ${DJVU_SEARCH_MAX_PAGE_ZONES}-zone search limit`);
    }
    let zoneTextChars = 0;
    for (const zone of zones) {
        zoneTextChars += zone.text.length;
        if (zoneTextChars > DJVU_SEARCH_MAX_PAGE_TEXT_CHARS) {
            throw new Error(`DjVu page text zones exceed the ${DJVU_SEARCH_MAX_PAGE_TEXT_CHARS}-character search limit`);
        }
    }
    const assembled = assembleSearchablePageTextItems(
        zones.map((zone, index) => {
            const currentLineId = zone.lineId;
            const nextLineId = zones[index + 1]?.lineId ?? -1;
            const separatorAfter =
                index + 1 < zones.length
                    ? currentLineId >= 0 && nextLineId >= 0 && currentLineId !== nextLineId
                        ? ('line' as const)
                        : ('space' as const)
                    : ('none' as const);
            return {
                text: zone.text,
                separatorAfter,
                origin: {
                    x: zone.xmin,
                    y: zone.ymax,
                },
            };
        }),
    );
    const zoneSpans: Array<{
        startOffset: number;
        endOffset: number;
        zone: IDjvuTextRawZone;
    }> = [];
    for (let index = 0; index < assembled.itemOffsets.length; index += 1) {
        const offset = assembled.itemOffsets[index];
        const zone = zones[index];
        if (offset && zone && offset.endOffset > offset.startOffset && hasUsableDjvuRawBox(zone)) {
            zoneSpans.push({
                startOffset: offset.startOffset,
                endOffset: offset.endOffset,
                zone,
            });
        }
    }
    return {
        text: assembled.text,
        zoneSpans,
    };
}

function getSearchMatchWords(
    searchable: ReturnType<typeof buildBrowserDjvuSearchPage>,
    geometry: IDjvuSearchPageGeometry,
    startOffset: number,
    endOffset: number,
) {
    const { zoneSpans } = searchable;
    let low = 0;
    let high = zoneSpans.length;
    while (low < high) {
        const middle = Math.floor((low + high) / 2);
        const span = zoneSpans[middle];
        if (span && span.endOffset <= startOffset) {
            low = middle + 1;
        } else {
            high = middle;
        }
    }
    const words: IOcrWord[] = [];
    for (let index = low; index < zoneSpans.length && words.length < 256; index += 1) {
        const span = zoneSpans[index];
        if (!span || span.startOffset >= endOffset) {
            break;
        }
        const word = djvuSearchWord(span.zone, geometry);
        if (word) {
            words.push(word);
        }
    }
    return words;
}

export async function searchDjvuWorkerText(worker: TBrowserDjvuWorker, options: IDjvuWorkerTextSearchOptions): Promise<IPdfSearchResponse> {
    validateSearchQuery(options.query, options.matchOptions);
    const pageSizes = await getDjvuWorkerPageSizes(worker);
    const pageCount = Math.min(options.pageCount, pageSizes.length);
    const results: Array<IPdfSearchResponse['results'][number]> = [];
    let truncated = false;
    let progressResultsStartIndex = 0;
    const resultOffset = options.resultOffset ?? 0;
    let matchIndex = 0;

    for (let pageNumber = 1; pageNumber <= pageCount; pageNumber += 1) {
        options.signal.throwIfAborted();
        let pageText;
        try {
            pageText = await worker.getPageText(pageNumber, { includeZones: true });
        } catch (error) {
            options.signal.throwIfAborted();
            if (isAbortError(error)) {
                throw error;
            }
            pageText = await worker.getPageText(pageNumber, { includeZones: false });
        }
        options.signal.throwIfAborted();
        const searchable = buildBrowserDjvuSearchPage(pageText);
        // Each page has its own regex budget, as the page-by-page scan did before
        // matching moved to the worker.
        const pageWindow = await matchBrowserSearchPageWindow(
            searchable.text,
            options.query,
            options.matchOptions,
            resultOffset === 'last' ? SEARCH_RESULT_LIMIT : SEARCH_RESULT_LIMIT - results.length + 1,
            resultOffset === 'last' ? 'last' : Math.max(0, resultOffset - matchIndex),
            { remainingMs: SEARCH_REGEX_MAX_EXECUTION_MS },
            options.signal,
        ).catch((error: unknown) => {
            // A search canceled during a regex match reports the abort, as its other steps do.
            options.signal.throwIfAborted();
            throw error;
        });
        options.signal.throwIfAborted();
        let pageGeometry: IDjvuSearchPageGeometry | null | undefined;
        const getPageGeometry = async (): Promise<IDjvuSearchPageGeometry | null> => {
            if (pageGeometry !== undefined) {
                return pageGeometry;
            }
            if (searchable.zoneSpans.length === 0) {
                pageGeometry = null;
                return null;
            }
            options.signal.throwIfAborted();
            try {
                const info = await awaitWithAbort(worker.getPageInfo(pageNumber), options.signal);
                options.signal.throwIfAborted();
                pageGeometry = djvuSearchPageGeometry(info);
            } catch (error) {
                options.signal.throwIfAborted();
                if (isAbortError(error)) {
                    throw error;
                }
                pageGeometry = null;
            }
            return pageGeometry;
        };
        const progressResults: Array<IPdfSearchResponse['results'][number]> = [];
        for (const match of pageWindow.matches) {
            const currentMatchIndex = matchIndex + match.pageMatchIndex;
            if (resultOffset !== 'last' && results.length >= SEARCH_RESULT_LIMIT) {
                truncated = true;
                break;
            }
            const geometry = await getPageGeometry();
            const words = geometry ? getSearchMatchWords(searchable, geometry, match.startOffset, match.endOffset) : [];
            const result: IPdfSearchResponse['results'][number] = {
                pageNumber: pageNumber as IPdfSearchResponse['results'][number]['pageNumber'],
                pageMatchIndex: match.pageMatchIndex,
                matchIndex: currentMatchIndex,
                startOffset: match.startOffset,
                endOffset: match.endOffset,
                excerpt: buildPdfSearchExcerpt(searchable.text, match.startOffset, match.endOffset, SEARCH_EXCERPT_CONTEXT_CHARS),
                ...(geometry && words.length > 0
                    ? {
                          words,
                          pageWidth: geometry.pageWidth,
                          pageHeight: geometry.pageHeight,
                          rotation: geometry.rotation,
                      }
                    : {}),
            };
            if (resultOffset === 'last') {
                results[currentMatchIndex % SEARCH_RESULT_LIMIT] = result;
            } else {
                results.push(result);
                progressResults.push(result);
            }
        }
        matchIndex += pageWindow.matchCount;
        if (progressResults.length === 0) {
            options.onProgress?.({
                requestId: options.requestId,
                processed: pageNumber,
                total: pageCount,
                results: [],
                resultsStartIndex: progressResultsStartIndex,
                truncated,
                status: 'running',
            });
        } else {
            for (let resultOffset = 0; resultOffset < progressResults.length; resultOffset += PDF_SEARCH_PROGRESS_RESULT_BATCH_LIMIT) {
                options.onProgress?.({
                    requestId: options.requestId,
                    processed: pageNumber,
                    total: pageCount,
                    results: progressResults.slice(resultOffset, resultOffset + PDF_SEARCH_PROGRESS_RESULT_BATCH_LIMIT),
                    resultsStartIndex: progressResultsStartIndex + resultOffset,
                    truncated,
                    status: 'running',
                });
            }
        }
        progressResultsStartIndex = results.length;
        if (truncated) {
            break;
        }
        await yieldToBrowser();
    }

    results.sort((first, second) => first.matchIndex - second.matchIndex);
    return {
        results,
        truncated,
    };
}

const workerSources = new WeakMap<
    IDjvuWorker,
    {
        size: number;
        modifiedAt: number;
    }
>();

/**
 * The size and time of the stored file a browser worker opened. Every later
 * read follows that snapshot, so these describe the pages the worker shows.
 */
export function getBrowserDjvuWorkerSource(worker: IDjvuWorker) {
    return workerSources.get(worker);
}

export async function createDjvuWorkerFromPath(djvuPath: TDocumentRef, options: IDjvuWorkerReadOptions = {}) {
    throwIfCanceled(options.signal);
    const isBrowserRef = isBrowserDocumentRef(djvuPath);
    // A native document ref must never reach the browser decoder when the
    // desktop file bridge is absent. Check the bridge before loading DjVu.js,
    // so the caller gets the typed capability error without creating a worker
    // or attempting a weaker source read.
    if (!isBrowserRef) {
        getDesktopDocumentsCapability(djvuPath);
    }
    throwIfCanceled(options.signal);
    const desktopHold = !isBrowserRef
        ? await rendererHeavyWorkClient.acquire('djvu-decode', {
              signal: options.signal,
              createAbortError: () => new Error('DjVu conversion canceled'),
          })
        : null;
    let worker: IDjvuWorker | null = null;
    const components = isBrowserRef ? createBrowserDjvuComponentSession(djvuPath) : null;
    let abortHandler: (() => void) | null = null;

    try {
        throwIfCanceled(options.signal);
        const source = isBrowserRef ? await openBrowserDjvuSourceReader(djvuPath) : await openDesktopDjvuSourceReader(djvuPath);
        throwIfCanceled(options.signal);
        if (!isBrowserRef && options.expectedWitness !== undefined) {
            if (
                source.fileSize !== options.expectedWitness.size ||
                (options.expectedWitness.modifiedAt !== undefined && source.modifiedAt !== options.expectedWitness.modifiedAt)
            ) {
                throw new DjvuDocumentRevisionMismatchError();
            }
        }
        const layout = await readBrowserDjvuSourceLayout({
            fileSize: source.fileSize,
            readRange: source.readRange,
            componentFiles: components?.componentFiles ?? null,
            signal: options.signal,
        });
        throwIfCanceled(options.signal);
        if (!isBrowserRef && (options.expectedWitness !== undefined || options.onWitness !== undefined)) {
            const witness: IDjvuDocumentWitness = {
                size: source.fileSize,
                ...(source.modifiedAt === undefined ? {} : { modifiedAt: source.modifiedAt }),
                bytesDigest: digestDjvuBytes(layout.documentBytes),
            };
            if (options.expectedWitness !== undefined && witness.bytesDigest !== options.expectedWitness.bytesDigest) {
                throw new DjvuDocumentRevisionMismatchError();
            }
            options.onWitness?.(witness);
        }
        if (components && layout.isIndirect) {
            await components.hydrate(layout.documentBytes, options.signal);
            throwIfCanceled(options.signal);
        }
        const reader = createDjvuComponentReader(layout);
        const openedWorker = createBrowserDjvuWorker(layout.hasComponents ? reader.readComponent : undefined, {
            priority: options.priority,
            ...(isBrowserRef
                ? {
                      desktopLease: null,
                      reopen: () => ({ initBytes: layout.documentBytes.slice().buffer, hasComponents: layout.hasComponents }),
                  }
                : {
                      desktopLease: rendererHeavyWorkClient,
                      ...(options.onReclaimed ? { onReclaimed: options.onReclaimed } : {}),
                  }),
        });
        components?.attachToWorker(openedWorker);
        worker = openedWorker;
        if (options.signal) {
            abortHandler = () => {
                openedWorker.terminate();
            };
            options.signal.addEventListener('abort', abortHandler, { once: true });
        }
        await openedWorker.open(layout.documentBytes.slice().buffer, layout.hasComponents);
        throwIfCanceled(options.signal);
        const directory = layout.hasComponents
            ? await readValidatedDjvuComponentDirectory(openedWorker, isBrowserRef && layout.isIndirect)
            : null;
        reader.setDirectory(directory);
        if (components && layout.isIndirect && directory) {
            options.onIndirectComponents?.(components.engineInputs(directory));
        }
        throwIfCanceled(options.signal);
        const pageTable = await readCachedDjvuPageTable(
            components ? components.versionKey(source.versionKey) : source.versionKey,
            (sharedSignal) => readDjvuPageTable(layout, directory, sharedSignal),
            options.signal,
        );
        throwIfCanceled(options.signal);
        setDjvuWorkerPageSizes(openedWorker, pageTable);
        if (source.modifiedAt !== undefined) {
            workerSources.set(openedWorker, {
                size: source.fileSize,
                modifiedAt: source.modifiedAt,
            });
        }
        return openedWorker;
    } catch (error) {
        worker?.terminate();
        components?.release();
        throw error;
    } finally {
        // The store entry stays loaded: it holds the file snapshot every later
        // component read must come from, so pages cannot mix file versions.
        if (options.signal && abortHandler) {
            options.signal.removeEventListener('abort', abortHandler);
        }
        await desktopHold?.release();
    }
}

export async function retainBrowserDjvuViewingWorker(path: TDocumentRef) {
    if (!isBrowserDocumentRef(path)) {
        throw new Error('Shared DjVu viewing workers are only available for browser documents');
    }
    let entry = sharedViewingWorkers.get(path);
    if (!entry) {
        entry = {
            refs: 0,
            worker: createDjvuWorkerFromPath(path),
        };
        sharedViewingWorkers.set(path, entry);
    }
    entry.refs += 1;
    try {
        return await entry.worker;
    } catch (error) {
        releaseBrowserDjvuViewingWorker(path);
        throw error;
    }
}

export function releaseBrowserDjvuViewingWorker(path: TDocumentRef) {
    const entry = sharedViewingWorkers.get(path);
    if (!entry) {
        return;
    }
    entry.refs -= 1;
    if (entry.refs > 0) {
        return;
    }
    sharedViewingWorkers.delete(path);
    void entry.worker.then((worker) => worker.terminate()).catch(() => undefined);
}

function createPngObjectUrl(bytes: Uint8Array) {
    return URL.createObjectURL(new Blob([new Uint8Array(bytes)], { type: 'image/png' }));
}

/**
 * The width a preview renders at: the requested device width, or the native
 * width divided by the subsample, within the output budget desktop previews
 * also apply.
 */
export function resolveDjvuPreviewTargetWidth(
    pageSize: {
        width: number;
        height: number;
    },
    options: Pick<IDjvuPagePreviewOptions, 'subsample' | 'targetWidthPx'> | undefined,
) {
    const targetWidthPx = options?.targetWidthPx;
    const requestedWidth =
        Number.isFinite(targetWidthPx) && targetWidthPx !== undefined && targetWidthPx > 0
            ? resolveDjvuPreviewResolutionPlan({
                  nativeWidth: pageSize.width,
                  neededDevicePx: targetWidthPx,
                  headroom: 1,
              }).targetPx
            : Math.max(1, Math.round(pageSize.width / Math.max(1, Math.trunc(options?.subsample ?? 1))));
    const caps = resolveDjvuPreviewCaps();
    return resolveDjvuEffectivePreviewDimensions({
        pageSize,
        requestedWidthPx: requestedWidth,
        maxOutputPixels: Math.min(DJVU_PREVIEW_MAX_OUTPUT_PIXELS, caps.maxOutputPixels),
        maxDimension: caps.maxDimension,
    }).width;
}

export async function createDjvuPagePreviewSourceFromPath(djvuPath: TDocumentRef, openOptions?: { signal?: AbortSignal }) {
    throwIfCanceled(openOptions?.signal);
    const nativeDjvu = await shouldUseNativeDesktopDjvuPreview(djvuPath, openOptions?.signal);
    throwIfCanceled(openOptions?.signal);
    const nativeTextSearch = createNativeDjvuTextSearchBridge(djvuPath);
    if (nativeDjvu) {
        const { getOutline: getNativeOutline, getPageText: getNativePageText } = nativeDjvu;
        let terminated = false;
        let nextPreviewRequestId = 0;
        const activePreviewRequestIds = new Set<TRequestId>();
        const activePreviewRequestIdsByPage = new Map<number, Set<TRequestId>>();
        const canceledPreviewRequestIds = new Set<TRequestId>();
        const cancelPreviewRequest = (requestId: TRequestId) => {
            void nativeDjvu.cancelPagePreview(requestId).catch(() => undefined);
        };
        const createPreviewRequestId = (pageNumber: number, options: IDjvuPagePreviewOptions | undefined) => {
            const requestId = options?.previewRequestId;
            if (requestId) {
                return requestId;
            }
            nextPreviewRequestId += 1;
            return createRequestId(`native-preview-${pageNumber}-${nextPreviewRequestId}`);
        };
        return {
            cancelPagePreview(pageNumber: number, requestId?: string) {
                const pageRequestIds = activePreviewRequestIdsByPage.get(pageNumber);
                const parsedRequestId = requestId === undefined ? null : parseRequestId(requestId);
                const requestIds = parsedRequestId ? [parsedRequestId] : [...(pageRequestIds ?? [])];
                for (const activeRequestId of requestIds) {
                    if (!activePreviewRequestIds.has(activeRequestId) || canceledPreviewRequestIds.has(activeRequestId)) {
                        continue;
                    }
                    canceledPreviewRequestIds.add(activeRequestId);
                    cancelPreviewRequest(activeRequestId);
                }
            },
            getPageSizes: () => nativeDjvu.getPageSizes(djvuPath),
            getPageSize: async (pageNumber: number) =>
                (await nativeDjvu.getPageSourceInfo(djvuPath, requirePageNumber(pageNumber))).pageSize,
            getPageSourceInfo: (pageNumber: number) => nativeDjvu.getPageSourceInfo(djvuPath, requirePageNumber(pageNumber)),
            ...(nativeTextSearch ? { searchText: nativeTextSearch.searchText } : {}),
            // The sidebar's bookmarks and the text layer read these, as from djvu.js.
            ...(getNativeOutline ? { getOutline: () => getNativeOutline(djvuPath) } : {}),
            ...(getNativePageText
                ? { getPageText: (pageNumber: number) => getNativePageText(djvuPath, requirePageNumber(pageNumber)) }
                : {}),
            async renderPageObjectUrl(
                pageNumber: number,
                options?: IDjvuPagePreviewOptions & { signal?: AbortSignal },
            ): Promise<IDjvuRenderedPageObjectUrl> {
                if (terminated || options?.signal?.aborted) {
                    throw new Error('DjVu conversion canceled');
                }
                const { signal: requestSignal, ...ipcOptions } = options ?? {};
                const previewRequestId = createPreviewRequestId(pageNumber, ipcOptions);
                activePreviewRequestIds.add(previewRequestId);
                const pageRequestIds = activePreviewRequestIdsByPage.get(pageNumber) ?? new Set<TRequestId>();
                pageRequestIds.add(previewRequestId);
                activePreviewRequestIdsByPage.set(pageNumber, pageRequestIds);
                const onRequestAbort = () => {
                    if (activePreviewRequestIds.has(previewRequestId) && !canceledPreviewRequestIds.has(previewRequestId)) {
                        canceledPreviewRequestIds.add(previewRequestId);
                        cancelPreviewRequest(previewRequestId);
                    }
                };
                requestSignal?.addEventListener('abort', onRequestAbort, { once: true });
                const renderOptions: IDjvuPagePreviewOptions = {
                    ...ipcOptions,
                    previewRequestId,
                };
                let preview;
                try {
                    preview = await nativeDjvu.renderPagePreview(djvuPath, requirePageNumber(pageNumber), renderOptions);
                    if (terminated.valueOf() || requestSignal?.aborted || canceledPreviewRequestIds.has(previewRequestId)) {
                        throw new Error('DjVu conversion canceled');
                    }
                } catch (error) {
                    if (error instanceof Error && error.message.endsWith('DjVu preview request superseded')) {
                        throw new DOMException(error.message, 'AbortError');
                    }
                    throw error;
                } finally {
                    requestSignal?.removeEventListener('abort', onRequestAbort);
                    activePreviewRequestIds.delete(previewRequestId);
                    canceledPreviewRequestIds.delete(previewRequestId);
                    pageRequestIds.delete(previewRequestId);
                    if (pageRequestIds.size === 0) {
                        activePreviewRequestIdsByPage.delete(pageNumber);
                    }
                }
                return {
                    objectUrl: createPngObjectUrl(preview.bytes),
                    renderedPx: preview.width,
                    renderedHeightPx: preview.height,
                    encodedBytes: preview.bytes.byteLength,
                };
            },
            revokeObjectURL: (url: string) => URL.revokeObjectURL(url),
            terminate() {
                terminated = true;
                for (const requestId of activePreviewRequestIds) {
                    if (!canceledPreviewRequestIds.has(requestId)) {
                        canceledPreviewRequestIds.add(requestId);
                        cancelPreviewRequest(requestId);
                    }
                }
                activePreviewRequestIds.clear();
                activePreviewRequestIdsByPage.clear();
                canceledPreviewRequestIds.clear();
                nativeTextSearch?.dispose();
            },
        };
    }

    const isSharedBrowserWorker = isBrowserDocumentRef(djvuPath);
    let terminated = false;
    let invalidatedError: Error | null = null;
    let initialWitness: IDjvuDocumentWitness | undefined;
    let currentWorker: TBrowserDjvuWorker | null = null;
    let reopenWorkerPromise: Promise<TBrowserDjvuWorker> | null = null;

    let nextPreviewRequestId = 0;
    const maxRenderWorkers = isSharedBrowserWorker && typeof Worker === 'function' ? resolveInteractiveWorkerPoolSize(3) : 1;
    const auxiliaryRenderWorkers: TBrowserDjvuWorker[] = [];
    const auxiliaryWorkerOpens = new Set<Promise<TBrowserDjvuWorker | null>>();
    const busyRenderWorkers = new Set<TBrowserDjvuWorker>();
    let primaryRenderSlotBusy = false;
    let nextRenderWaiterSequence = 0;
    interface IQueuedRenderWaiter {
        priority: number;
        sequence: number;
        signal: AbortSignal;
        start: (worker: TBrowserDjvuWorker | null) => void;
        reject: (error: Error) => void;
        onAbort: () => void;
    }
    const pendingRenderWaiters: IQueuedRenderWaiter[] = [];
    const activePreviewRequestIds = new Set<TRequestId>();
    const activePreviewRequestIdsByPage = new Map<number, Set<TRequestId>>();
    const canceledPreviewRequestIds = new Set<TRequestId>();
    const activePreviewControllers = new Map<TRequestId, AbortController>();
    const fallbackWindowObjectUrls = new Set<string>();

    const terminateFallbackSource = () => {
        if (terminated) {
            return;
        }
        terminated = true;
        nativeTextSearch?.dispose();
        while (pendingRenderWaiters.length > 0) {
            const waiter = pendingRenderWaiters.pop();
            if (!waiter) {
                continue;
            }
            waiter.signal.removeEventListener('abort', waiter.onAbort);
            waiter.reject(new Error('DjVu conversion canceled'));
        }
        for (const controller of activePreviewControllers.values()) {
            controller.abort();
        }
        activePreviewControllers.clear();
        activePreviewRequestIds.clear();
        activePreviewRequestIdsByPage.clear();
        canceledPreviewRequestIds.clear();
        for (const url of fallbackWindowObjectUrls) {
            if (typeof URL !== 'undefined' && typeof URL.revokeObjectURL === 'function') {
                URL.revokeObjectURL(url);
            }
        }
        fallbackWindowObjectUrls.clear();
        for (const extraWorker of auxiliaryRenderWorkers) {
            extraWorker.terminate();
        }
        auxiliaryRenderWorkers.length = 0;
        busyRenderWorkers.clear();
        for (const pendingOpen of auxiliaryWorkerOpens) {
            void pendingOpen.then((opened) => opened?.terminate()).catch(() => undefined);
        }
        auxiliaryWorkerOpens.clear();
        if (isSharedBrowserWorker) {
            currentWorker = null;
            releaseBrowserDjvuViewingWorker(djvuPath);
        } else {
            const workerToClose = currentWorker;
            currentWorker = null;
            workerToClose?.terminate();
            if (reopenWorkerPromise !== null) {
                void reopenWorkerPromise.then((reopened) => reopened.terminate()).catch(() => undefined);
            }
        }
    };

    const openDesktopWorker = async (signal?: AbortSignal): Promise<TBrowserDjvuWorker> => {
        let opened: TBrowserDjvuWorker | null = null;
        let reclaimedDuringOpen = false;
        let created: TBrowserDjvuWorker;
        try {
            created = await createDjvuWorkerFromPath(djvuPath, {
                ...(signal ? { signal } : {}),
                ...(initialWitness !== undefined
                    ? { expectedWitness: initialWitness }
                    : {
                          onWitness: (witness) => {
                              initialWitness = witness;
                          },
                      }),
                onReclaimed: () => {
                    reclaimedDuringOpen = true;
                    if (opened !== null && currentWorker === opened) {
                        currentWorker = null;
                    }
                },
            });
        } catch (error) {
            if (error instanceof DjvuDocumentRevisionMismatchError) {
                invalidatedError = error;
                terminateFallbackSource();
            }
            throw error;
        }
        opened = created;
        if (terminated) {
            created.terminate();
            throw invalidatedError ?? new Error('DjVu conversion canceled');
        }
        if (!reclaimedDuringOpen) {
            currentWorker = created;
        }
        return created;
    };

    const initialWorker = isSharedBrowserWorker
        ? await retainBrowserDjvuViewingWorker(djvuPath)
        : await openDesktopWorker(openOptions?.signal);
    if (isSharedBrowserWorker) {
        currentWorker = initialWorker;
    }

    const ensureActiveWorker = async (signal?: AbortSignal): Promise<TBrowserDjvuWorker> => {
        if (invalidatedError !== null) {
            throw invalidatedError;
        }
        if (terminated || signal?.aborted) {
            throw new Error('DjVu conversion canceled');
        }
        if (currentWorker !== null) {
            return currentWorker;
        }
        if (isSharedBrowserWorker) {
            throw new Error('DjVu conversion canceled');
        }
        reopenWorkerPromise ??= openDesktopWorker().finally(() => {
            reopenWorkerPromise = null;
        });
        return signal ? awaitWithAbort(reopenWorkerPromise, signal) : reopenWorkerPromise;
    };

    const runWithActiveWorker = async <T>(
        signal: AbortSignal | undefined,
        work: (activeWorker: TBrowserDjvuWorker) => Promise<T>,
    ): Promise<T> => {
        for (let attempt = 0; attempt < 2; attempt += 1) {
            const activeWorker = await ensureActiveWorker(signal);
            try {
                return await work(activeWorker);
            } catch (error) {
                if (attempt === 0 && !isSharedBrowserWorker && !terminated && !signal?.aborted && isDjvuWorkerReclaimedError(error)) {
                    if (currentWorker === activeWorker) {
                        currentWorker = null;
                    }
                    continue;
                }
                throw error;
            }
        }
        throw new Error('DjVu conversion canceled');
    };

    const runWithDesktopLease = <T>(signal: AbortSignal | undefined, work: () => Promise<T>): Promise<T> => {
        if (isSharedBrowserWorker) {
            return work();
        }
        return rendererHeavyWorkClient.run(
            'djvu-decode',
            {
                signal,
                createAbortError: () => new Error('DjVu conversion canceled'),
            },
            work,
        );
    };

    const registerFallbackWindowObjectUrl = (url: string) => {
        fallbackWindowObjectUrls.add(url);
    };

    const revokeFallbackObjectUrl = (url: string) => {
        if (fallbackWindowObjectUrls.delete(url)) {
            if (typeof URL !== 'undefined' && typeof URL.revokeObjectURL === 'function') {
                URL.revokeObjectURL(url);
            }
        }
    };

    const createFallbackPreviewRequestId = (pageNumber: number, options: IDjvuPagePreviewOptions | undefined) => {
        const requestId = options?.previewRequestId;
        if (requestId) {
            return requestId;
        }
        nextPreviewRequestId += 1;
        return createRequestId(`browser-preview-${pageNumber}-${nextPreviewRequestId}`);
    };

    const takeNextRenderWaiter = () => {
        while (pendingRenderWaiters.length > 0) {
            let bestIndex = 0;
            for (let index = 1; index < pendingRenderWaiters.length; index += 1) {
                const candidate = pendingRenderWaiters[index];
                const best = pendingRenderWaiters[bestIndex];
                if (
                    candidate &&
                    best &&
                    (candidate.priority > best.priority || (candidate.priority === best.priority && candidate.sequence < best.sequence))
                ) {
                    bestIndex = index;
                }
            }
            const [waiter] = pendingRenderWaiters.splice(bestIndex, 1);
            if (!waiter) {
                return null;
            }
            waiter.signal.removeEventListener('abort', waiter.onAbort);
            if (terminated || waiter.signal.aborted) {
                waiter.reject(new Error('DjVu conversion canceled'));
                continue;
            }
            return waiter;
        }
        return null;
    };

    const maybeSpawnAuxiliaryRenderWorker = () => {
        if (
            terminated ||
            !isSharedBrowserWorker ||
            pendingRenderWaiters.length === 0 ||
            1 + auxiliaryRenderWorkers.length + auxiliaryWorkerOpens.size >= maxRenderWorkers
        ) {
            return;
        }
        const openPromise = createDjvuWorkerFromPath(djvuPath, { priority: 'interactive' })
            .then((opened) => {
                if (terminated) {
                    opened.terminate();
                    return null;
                }
                auxiliaryRenderWorkers.push(opened);
                return opened;
            })
            .catch(() => null)
            .finally(() => {
                auxiliaryWorkerOpens.delete(openPromise);
                pumpRenderQueue();
            });
        auxiliaryWorkerOpens.add(openPromise);
    };

    const pumpRenderQueue = () => {
        if (terminated) {
            return;
        }
        while (pendingRenderWaiters.length > 0) {
            if (!primaryRenderSlotBusy) {
                const waiter = takeNextRenderWaiter();
                if (!waiter) {
                    return;
                }
                primaryRenderSlotBusy = true;
                waiter.start(null);
                continue;
            }
            const idleAuxiliary = auxiliaryRenderWorkers.find((candidate) => !busyRenderWorkers.has(candidate));
            if (idleAuxiliary) {
                const waiter = takeNextRenderWaiter();
                if (!waiter) {
                    return;
                }
                busyRenderWorkers.add(idleAuxiliary);
                waiter.start(idleAuxiliary);
                continue;
            }
            maybeSpawnAuxiliaryRenderWorker();
            return;
        }
    };

    const enqueueFallbackRender = async <T>(
        signal: AbortSignal,
        priority: number,
        render: (assignedWorker: TBrowserDjvuWorker | null) => Promise<T>,
    ): Promise<T> => {
        if (terminated || signal.aborted) {
            throw new Error('DjVu conversion canceled');
        }
        const assignedWorker = await new Promise<TBrowserDjvuWorker | null>((resolve, reject) => {
            const waiter: IQueuedRenderWaiter = {
                priority,
                sequence: ++nextRenderWaiterSequence,
                signal,
                start: (worker) => resolve(worker),
                reject,
                onAbort: () => {
                    const index = pendingRenderWaiters.indexOf(waiter);
                    if (index !== -1) {
                        pendingRenderWaiters.splice(index, 1);
                    }
                    reject(new Error('DjVu conversion canceled'));
                },
            };
            signal.addEventListener('abort', waiter.onAbort, { once: true });
            pendingRenderWaiters.push(waiter);
            pumpRenderQueue();
        });
        try {
            if (terminated || signal.aborted) {
                throw new Error('DjVu conversion canceled');
            }
            return await render(assignedWorker);
        } finally {
            if (assignedWorker === null) {
                primaryRenderSlotBusy = false;
            } else {
                busyRenderWorkers.delete(assignedWorker);
            }
            pumpRenderQueue();
        }
    };

    const throwIfFallbackRenderCanceled = (pageNumber: number, previewRequestId: TRequestId) => {
        void pageNumber;
        if (terminated || canceledPreviewRequestIds.has(previewRequestId)) {
            throw new Error('DjVu conversion canceled');
        }
    };
    const mapOutline = async (
        activeWorker: TBrowserDjvuWorker,
        items: IDjvuOutlineRawItem[],
        signal?: AbortSignal,
    ): Promise<IPagePreviewOutlineItem[]> => {
        const result: IPagePreviewOutlineItem[] = [];
        const stack = items.toReversed().map((item) => ({
            depth: 1,
            item,
            target: result,
        }));
        let nodeCount = 0;
        let titleChars = 0;
        while (stack.length > 0) {
            if (terminated || signal?.aborted) {
                throw new Error('DjVu conversion canceled');
            }
            const entry = stack.pop();
            if (!entry) {
                break;
            }
            nodeCount += 1;
            titleChars += entry.item.title.length;
            if (entry.depth > DJVU_OUTLINE_MAX_DEPTH || nodeCount > DJVU_OUTLINE_MAX_NODES || titleChars > DJVU_OUTLINE_MAX_TITLE_CHARS) {
                throw new Error('DjVu outline exceeds the interactive structure limit');
            }
            const mapped: IPagePreviewOutlineItem = {
                title: entry.item.title,
                pageNumber: await activeWorker.getPageNumberByUrl(entry.item.url),
                children: [],
            };
            entry.target.push(mapped);
            const children = entry.item.children ?? [];
            for (let index = children.length - 1; index >= 0; index -= 1) {
                const child = children[index];
                if (!child) {
                    continue;
                }
                stack.push({
                    depth: entry.depth + 1,
                    item: child,
                    target: mapped.children,
                });
            }
            if (nodeCount % 64 === 0) {
                await yieldToBrowser();
                if (terminated || signal?.aborted) {
                    throw new Error('DjVu conversion canceled');
                }
            }
        }
        return result;
    };

    const pageSizesPromise = getDjvuWorkerPageSizes(initialWorker);
    // The load starts eagerly, so a stale transition can terminate the preview
    // before any accessor awaits it. Attach a detached handler to keep a
    // rejection from surfacing as an unhandled rejection; real consumers still
    // await pageSizesPromise and observe the error.
    pageSizesPromise.catch(() => undefined);

    return {
        fullResolutionDecodeBeforeScale: false,
        cancelPagePreview(pageNumber: number, requestId?: string) {
            const pageRequestIds = activePreviewRequestIdsByPage.get(pageNumber);
            const parsedRequestId = requestId === undefined ? null : parseRequestId(requestId);
            const requestIds = parsedRequestId ? [parsedRequestId] : [...(pageRequestIds ?? [])];
            for (const activeRequestId of requestIds) {
                if (activePreviewRequestIds.has(activeRequestId)) {
                    canceledPreviewRequestIds.add(activeRequestId);
                    activePreviewControllers.get(activeRequestId)?.abort();
                }
            }
        },
        getPageSizes: (): Promise<IDjvuPageSize[]> => (invalidatedError !== null ? Promise.reject(invalidatedError) : pageSizesPromise),
        async getPageSize(pageNumber: number) {
            if (invalidatedError !== null) {
                throw invalidatedError;
            }
            const sizes = await pageSizesPromise;
            const pageSize = sizes[pageNumber - 1];
            if (!pageSize) {
                throw new RangeError(`DjVu page ${pageNumber} is outside 1..${sizes.length}`);
            }
            return pageSize;
        },
        async getPageSourceInfo(pageNumber: number) {
            if (invalidatedError !== null) {
                throw invalidatedError;
            }
            const sizes = await pageSizesPromise;
            const pageSize = sizes[pageNumber - 1];
            if (!pageSize) {
                throw new RangeError(`DjVu page ${pageNumber} is outside 1..${sizes.length}`);
            }
            return {
                pageCount: sizes.length,
                pageNumber,
                pageSize,
            };
        },
        getPageText: (pageNumber: number, signal?: AbortSignal) =>
            runWithDesktopLease(signal, () =>
                runWithActiveWorker(
                    signal,
                    async (activeWorker) => (await activeWorker.getPageText(pageNumber, { includeZones: false })).text,
                ),
            ),
        searchText:
            nativeTextSearch?.searchText ??
            ((request: IDjvuWorkerTextSearchOptions) =>
                runWithDesktopLease(request.signal, () =>
                    runWithActiveWorker(request.signal, (activeWorker) => searchDjvuWorkerText(activeWorker, request)),
                )),
        getOutline: (signal?: AbortSignal) =>
            runWithDesktopLease(signal, () =>
                runWithActiveWorker(signal, async (activeWorker) => mapOutline(activeWorker, await activeWorker.getOutline(), signal)),
            ),
        async renderPageObjectUrl(
            pageNumber: number,
            options?: IDjvuPagePreviewOptions & { signal?: AbortSignal },
        ): Promise<IDjvuRenderedPageObjectUrl> {
            if (invalidatedError !== null) {
                throw invalidatedError;
            }
            if (terminated || options?.signal?.aborted) {
                throw new Error('DjVu conversion canceled');
            }
            const pageSize = (await pageSizesPromise)[pageNumber - 1];
            if (!pageSize) {
                throw new RangeError(`DjVu page ${pageNumber} is outside the document`);
            }
            if (terminated || options?.signal?.aborted) {
                throw new Error('DjVu conversion canceled');
            }
            const previewRequestId = createFallbackPreviewRequestId(pageNumber, options);
            const requestController = new AbortController();
            const forwardAbort = () => {
                canceledPreviewRequestIds.add(previewRequestId);
                requestController.abort();
            };
            options?.signal?.addEventListener('abort', forwardAbort, { once: true });
            activePreviewRequestIds.add(previewRequestId);
            activePreviewControllers.set(previewRequestId, requestController);
            const pageRequestIds = activePreviewRequestIdsByPage.get(pageNumber) ?? new Set<TRequestId>();
            pageRequestIds.add(previewRequestId);
            activePreviewRequestIdsByPage.set(pageNumber, pageRequestIds);
            try {
                const previewPriority =
                    typeof options?.previewPriority === 'number' && Number.isFinite(options.previewPriority) ? options.previewPriority : 0;
                const preview = await enqueueFallbackRender(requestController.signal, previewPriority, (assignedWorker) =>
                    runWithDesktopLease(requestController.signal, () => {
                        const renderWithWorker = (activeWorker: TBrowserDjvuWorker) => {
                            throwIfFallbackRenderCanceled(pageNumber, previewRequestId);
                            return renderDjvuPagePreviewBlob(
                                activeWorker,
                                pageNumber,
                                resolveDjvuPreviewTargetWidth(pageSize, options),
                                requestController.signal,
                                options?.targetHeightPx,
                            );
                        };
                        return assignedWorker !== null
                            ? renderWithWorker(assignedWorker)
                            : runWithActiveWorker(requestController.signal, renderWithWorker);
                    }),
                );
                throwIfFallbackRenderCanceled(pageNumber, previewRequestId);
                const objectUrl = URL.createObjectURL(preview.blob);
                registerFallbackWindowObjectUrl(objectUrl);
                return {
                    objectUrl,
                    renderedPx: preview.width,
                    renderedHeightPx: preview.height,
                    encodedBytes: preview.blob.size,
                };
            } finally {
                options?.signal?.removeEventListener('abort', forwardAbort);
                activePreviewControllers.delete(previewRequestId);
                activePreviewRequestIds.delete(previewRequestId);
                canceledPreviewRequestIds.delete(previewRequestId);
                pageRequestIds.delete(previewRequestId);
                if (pageRequestIds.size === 0) {
                    activePreviewRequestIdsByPage.delete(pageNumber);
                }
            }
        },
        revokeObjectURL: revokeFallbackObjectUrl,
        terminate: terminateFallbackSource,
    };
}
