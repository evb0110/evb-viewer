import type {PDFDataRangeTransport} from 'pdfjs-dist';
import pdfjsLib, {configurePdfjsWorkerSrc, createPdfjsDocumentOptions, preparePdfjsBrowserRuntime} from '@app/services/pdfjs/runtimeLib';
import {BrowserLogger} from '@app/utils/browserLogger';
import {getDocumentFilesCapability} from '@app/utils/platformDocuments';
import {logPdfRenderTrace} from '@app/utils/pdfRenderTrace';
import {getPerformanceProfile} from '@app/utils/performanceProfile';
import {pdfjsDocumentTeardownCoordinator} from '@app/modules/pdf-viewer/engine/pdf-document-source/pdfjsDocumentTeardownCoordinator';
import {
    createPdfRangeRequestBridge,
    type IPdfPreloadedRange,
} from '@app/modules/pdf-viewer/engine/pdf-document-source/createPdfRangeRequestBridge';
import {createPdfEngineDocument} from './createPdfEngineDocument';
import {awaitWithAbort} from '@app/utils/asyncHelpers';
import {isStaleRevisionError, createStaleRevisionError} from '@contracts/documentMutationErrors';
import type {TPdfViewerQuery, TPdfViewerData} from '@contracts/pdfViewerData';
import type {TDocumentRevisionToken} from '@contracts/documentRevision';
import type {TDocumentRef} from '@contracts/documentRef';
import type {IPdfDocument, IPdfDocumentPageLease, IPdfPage, TPdfDocumentPageLeaseRetention} from '@app/types/pdfDocument';

export const maxCachedPdfPages = getPerformanceProfile().maxCachedPdfPages;

type TPdfSource =
    | Blob
    | {
          kind: 'path';
          path: TDocumentRef;
          size: number;
      };

interface IPdfRevisionSource {
    path: TDocumentRef;
    revision: TDocumentRevisionToken;
}

interface IPdfCachedPageEntry {
    page: IPdfPage;
    pageNumber: number;
    leases: number;
    pendingEviction: boolean;
    cleaned: boolean;
}

interface IPdfTransientPageLeaseEntry {
    page: IPdfPage;
    pageNumber: number;
    leases: number;
    cleanupOnRelease: boolean;
    cleaned: boolean;
    adoptedBy: IPdfCachedPageEntry | null;
}

interface ICreatePdfDocumentPageCacheOptions {
    getDocument: () => IPdfDocument | null;
    getRenderVersion: () => number;
    maxCachedPages?: number | undefined;
}

async function waitForPdfPageRequest(request: Promise<IPdfPage>, signal: AbortSignal | undefined, onLatePage: (page: IPdfPage) => void) {
    if (!signal) {
        return request;
    }
    signal.throwIfAborted();
    let aborted = false;
    let removeAbortListener = () => {};
    const abortPromise = new Promise<never>((_resolve, reject) => {
        const abort = () => {
            aborted = true;
            reject(createStalePdfDocumentError('Rendering cancelled: PDF page request was aborted'));
        };
        signal.addEventListener('abort', abort, {once: true});
        removeAbortListener = () => signal.removeEventListener('abort', abort);
        if (signal.aborted) {
            abort();
        }
    });
    void request.then(
        (page) => {
            if (aborted || signal.aborted) {
                onLatePage?.(page);
            }
        },
        () => undefined,
    );
    try {
        return await Promise.race([request, abortPromise]);
    } finally {
        removeAbortListener();
    }
}

// PDF.js never settles work on a destroyed document, so work holding one of
// its pages must be told when the cache gives that document up.
const pageDocumentTeardownSignals = new WeakMap<IPdfPage, AbortSignal>();

/** Aborts when the page cache gives up the document this page came from. */
export function readPdfPageDocumentTeardownSignal(page: IPdfPage) {
    return pageDocumentTeardownSignals.get(page);
}

export function createStalePdfDocumentError(message: string) {
    const error = new Error(message);
    error.name = 'RenderingCancelledException';
    return error;
}

/**
 * Bounded owner of live PDF page handles for one document session.
 *
 * Leases keep a page alive across an in-flight PDF.js render; eviction is
 * deferred until the last lease releases, which is what preserves the
 * settle-before-release invariant shared with `runCoordinatedPdfPageRender`.
 */
export function createPdfDocumentPageCache(options: ICreatePdfDocumentPageCacheOptions) {
    const entriesByPageNumber = new Map<number, IPdfCachedPageEntry>();
    const entriesByProxy = new WeakMap<IPdfPage, IPdfCachedPageEntry>();
    const transientLeasesByProxy = new WeakMap<IPdfPage, IPdfTransientPageLeaseEntry>();
    const activeTransientLeases = new Set<IPdfTransientPageLeaseEntry>();
    let documentTeardown = new AbortController();

    function resolveMaxCachedPages() {
        return Math.max(1, Math.trunc(options.maxCachedPages ?? getPerformanceProfile().maxCachedPdfPages));
    }

    function touch(pageNumber: number, entry: IPdfCachedPageEntry) {
        entriesByPageNumber.delete(pageNumber);
        entriesByPageNumber.set(pageNumber, entry);
    }

    function cleanupEntry(pageNumber: number, entry: IPdfCachedPageEntry) {
        if (entry.cleaned) {
            return;
        }
        entry.cleaned = true;
        logPdfRenderTrace('pdf-document-page-cache-cleanup-page', {
            pageNumber,
            leases: entry.leases,
            pendingEviction: entry.pendingEviction,
            renderVersion: options.getRenderVersion(),
        });
        entry.page.cleanup();
    }

    function deferEviction(pageNumber: number, entry: IPdfCachedPageEntry) {
        entry.pendingEviction = true;
        if (entriesByPageNumber.get(pageNumber) === entry) {
            entriesByPageNumber.delete(pageNumber);
        }
    }

    function releaseEntry(entry: IPdfCachedPageEntry) {
        entry.leases = Math.max(0, entry.leases - 1);
        logPdfRenderTrace('pdf-document-page-lease-release', {
            pageNumber: entry.pageNumber,
            leases: entry.leases,
            pendingEviction: entry.pendingEviction,
            renderVersion: options.getRenderVersion(),
        });
        if (entry.leases === 0 && entry.pendingEviction) {
            cleanupEntry(entry.pageNumber, entry);
            if (entriesByPageNumber.get(entry.pageNumber) === entry) {
                entriesByPageNumber.delete(entry.pageNumber);
            }
        }
    }

    function evictPage(pageNumber: number) {
        const entry = entriesByPageNumber.get(pageNumber);
        if (!entry) {
            return;
        }
        logPdfRenderTrace('pdf-document-page-cache-evict', {
            pageNumber,
            cacheSize: entriesByPageNumber.size,
            leases: entry.leases,
        });
        if (entry.leases > 0) {
            deferEviction(pageNumber, entry);
            return;
        }
        cleanupEntry(pageNumber, entry);
        entriesByPageNumber.delete(pageNumber);
    }

    function enforceLimit() {
        const limit = resolveMaxCachedPages();
        for (const oldestPageNumber of [...entriesByPageNumber.keys()]) {
            if (entriesByPageNumber.size <= limit) {
                break;
            }
            evictPage(oldestPageNumber);
        }
    }

    function remember(pageNumber: number, page: IPdfPage) {
        const existingEntry = entriesByPageNumber.get(pageNumber);
        const proxyEntry = entriesByProxy.get(page);
        const entry =
            existingEntry?.page === page && !existingEntry.cleaned
                ? existingEntry
                : proxyEntry && !proxyEntry.cleaned
                  ? proxyEntry
                  : {
                        page,
                        pageNumber,
                        leases: 0,
                        pendingEviction: false,
                        cleaned: false,
                    };
        const transientEntry = transientLeasesByProxy.get(page);
        if (transientEntry && transientEntry.adoptedBy === null && !transientEntry.cleaned) {
            // A main-viewport render claimed a page while a rail/background
            // lease was still active: adopt its active leases so eviction stays
            // deferred until they settle and releasing them never cleans up the
            // newly cached viewport entry.
            entry.leases += transientEntry.leases;
            transientEntry.adoptedBy = entry;
            transientLeasesByProxy.delete(page);
            activeTransientLeases.delete(transientEntry);
        }
        entry.pageNumber = pageNumber;
        entry.pendingEviction = false;
        entriesByProxy.set(page, entry);
        pageDocumentTeardownSignals.set(page, documentTeardown.signal);
        touch(pageNumber, entry);
        enforceLimit();
        return entry;
    }

    function cleanupUnclaimedPage(page: IPdfPage) {
        if (!entriesByProxy.has(page) && !transientLeasesByProxy.has(page)) {
            page.cleanup();
        }
    }

    async function getPage(pageNumber: number, signal?: AbortSignal) {
        const document = options.getDocument();
        const version = options.getRenderVersion();

        if (!document) {
            throw new Error('No PDF document loaded');
        }

        const entry = entriesByPageNumber.get(pageNumber);
        let page = entry?.page;
        if (!page) {
            logPdfRenderTrace('pdf-document-page-cache-miss', {
                pageNumber,
                version,
                renderVersion: options.getRenderVersion(),
            });
            page = await waitForPdfPageRequest(document.getPage(pageNumber), signal, cleanupUnclaimedPage);
            if (version !== options.getRenderVersion() || document !== options.getDocument()) {
                logPdfRenderTrace('pdf-document-page-cache-stale-cleanup', {
                    pageNumber,
                    version,
                    renderVersion: options.getRenderVersion(),
                });
                page.cleanup();
                throw createStalePdfDocumentError('Rendering cancelled: PDF page request became stale');
            }
            remember(pageNumber, page);
            logPdfRenderTrace('pdf-document-page-cache-store', {
                pageNumber,
                cacheSize: entriesByPageNumber.size,
            });
        } else {
            logPdfRenderTrace('pdf-document-page-cache-hit', {
                pageNumber,
                cacheSize: entriesByPageNumber.size,
                leases: entry?.leases ?? 0,
                pendingEviction: entry?.pendingEviction ?? false,
            });
            if (entry) {
                touch(pageNumber, entry);
            }
        }
        return page;
    }

    async function leasePage(pageNumber: number, signal?: AbortSignal): Promise<IPdfDocumentPageLease> {
        const page = await getPage(pageNumber, signal);
        const entry = entriesByPageNumber.get(pageNumber);
        if (!entry || entry.page !== page) {
            throw createStalePdfDocumentError('Rendering cancelled: PDF page lease became stale');
        }
        entry.leases += 1;
        logPdfRenderTrace('pdf-document-page-lease-acquire', {
            pageNumber,
            leases: entry.leases,
            renderVersion: options.getRenderVersion(),
        });
        let released = false;
        return {
            page,
            release: () => {
                if (released) {
                    return;
                }
                released = true;
                releaseEntry(entry);
            },
        };
    }

    function createCachedEntryLease(entry: IPdfCachedPageEntry): IPdfDocumentPageLease {
        entry.leases += 1;
        logPdfRenderTrace('pdf-document-page-lease-acquire', {
            pageNumber: entry.pageNumber,
            leases: entry.leases,
            renderVersion: options.getRenderVersion(),
        });
        let released = false;
        return {
            page: entry.page,
            release: () => {
                if (released) {
                    return;
                }
                released = true;
                releaseEntry(entry);
            },
        };
    }

    function releaseTransientEntry(entry: IPdfTransientPageLeaseEntry) {
        if (entry.adoptedBy !== null) {
            releaseEntry(entry.adoptedBy);
            return;
        }
        entry.leases = Math.max(0, entry.leases - 1);
        if (entry.leases > 0) {
            return;
        }
        activeTransientLeases.delete(entry);
        if (transientLeasesByProxy.get(entry.page) === entry) {
            transientLeasesByProxy.delete(entry.page);
        }
        if (entry.cleanupOnRelease && !entry.cleaned) {
            const ownedByCache = entriesByProxy.get(entry.page);
            if (!ownedByCache || ownedByCache.cleaned) {
                entry.cleaned = true;
                logPdfRenderTrace('pdf-document-page-transient-cleanup', {
                    pageNumber: entry.pageNumber,
                    renderVersion: options.getRenderVersion(),
                });
                entry.page.cleanup();
            }
        }
    }

    async function acquireTransientLease(
        pageNumber: number,
        cleanupOnRelease: boolean,
        signal?: AbortSignal,
    ): Promise<IPdfDocumentPageLease> {
        const document = options.getDocument();
        const version = options.getRenderVersion();
        if (!document) {
            throw new Error('No PDF document loaded');
        }

        // Reuse an already-cached viewport entry without touching LRU order or
        // inserting rail-only pages into the shared render-cache LRU.
        const cached = entriesByPageNumber.get(pageNumber);
        if (cached && !cached.cleaned) {
            return createCachedEntryLease(cached);
        }

        const page = await waitForPdfPageRequest(
            document.getPage(pageNumber),
            signal,
            cleanupOnRelease ? cleanupUnclaimedPage : () => undefined,
        );
        if (version !== options.getRenderVersion() || document !== options.getDocument()) {
            if (cleanupOnRelease) {
                cleanupUnclaimedPage(page);
            }
            throw createStalePdfDocumentError('Background PDF page request became stale');
        }
        pageDocumentTeardownSignals.set(page, documentTeardown.signal);

        // A visible render may have claimed the same PDF.js proxy while the
        // transient request was in flight. Join that owner instead of cleaning
        // a page which is about to paint.
        const claimed = entriesByProxy.get(page);
        if (claimed && !claimed.cleaned) {
            return createCachedEntryLease(claimed);
        }

        const existingTransient = transientLeasesByProxy.get(page);
        const transientEntry: IPdfTransientPageLeaseEntry =
            existingTransient && !existingTransient.cleaned && existingTransient.adoptedBy === null
                ? existingTransient
                : {
                      page,
                      pageNumber,
                      leases: 0,
                      cleanupOnRelease: false,
                      cleaned: false,
                      adoptedBy: null,
                  };
        transientEntry.pageNumber = pageNumber;
        transientEntry.leases += 1;
        if (cleanupOnRelease) {
            transientEntry.cleanupOnRelease = true;
        }
        transientLeasesByProxy.set(page, transientEntry);
        activeTransientLeases.add(transientEntry);

        let released = false;
        return {
            page,
            release: () => {
                if (released) {
                    return;
                }
                released = true;
                releaseTransientEntry(transientEntry);
            },
        };
    }

    function leaseTransientBackgroundPage(pageNumber: number, signal?: AbortSignal): Promise<IPdfDocumentPageLease> {
        // Do not call page.cleanup() on release for metrics/annotation-only
        // background leases: PDF.js returns the same page to a later visible
        // render, and cleaning a metrics/annotation-only page has caused
        // scanned-page renders to stall.
        return acquireTransientLease(pageNumber, false, signal);
    }

    function leaseTransientRenderPage(pageNumber: number, signal?: AbortSignal): Promise<IPdfDocumentPageLease> {
        // Rail-only thumbnail renders never enter or evict the shared viewport
        // LRU; once the last uncached lease settles, release PDF.js render data
        // so long thumbnail sweeps maintain a flat retained-memory plateau.
        return acquireTransientLease(pageNumber, true, signal);
    }

    function cleanupAll() {
        documentTeardown.abort();
        documentTeardown = new AbortController();
        logPdfRenderTrace('pdf-document-page-cache-cleanup-all', {
            pageCount: entriesByPageNumber.size,
            pages: Array.from(entriesByPageNumber.keys()).slice(0, 40),
        });
        for (const [pageNumber, entry] of entriesByPageNumber) {
            if (entry.leases > 0) {
                deferEviction(pageNumber, entry);
                continue;
            }
            cleanupEntry(pageNumber, entry);
            entriesByPageNumber.delete(pageNumber);
        }
        for (const transientEntry of activeTransientLeases) {
            transientEntry.cleanupOnRelease = true;
        }
    }

    return {
        getPage,
        leasePage,
        leaseTransientBackgroundPage,
        leaseTransientRenderPage,
        evictPage,
        cleanupAll,
    };
}

configurePdfjsWorkerSrc(pdfjsLib);

type TPdfDataRangeTransportCtor = new (length: number, initialData: Uint8Array, progressiveDone?: boolean) => PDFDataRangeTransport;

const RANGE_CHUNK_BYTES = 1024 * 1024;
// Blob loading is the explicit small-input compatibility route. Desktop
// path-backed documents use the range transport and never cross this boundary
// as one JavaScript value.
const PDFJS_BLOB_URL_MAX_BYTES = 16 * 1024 * 1024;

interface ICreatePdfjsDocumentSourceLoaderOptions {
    getRenderVersion: () => number;
    onRangeReadFailure: (error: unknown, version: number) => void;
}

/** Owns the PDF.js loading task, range transport, and object URL for a document session. */
export function createPdfjsDocumentSourceLoader(options: ICreatePdfjsDocumentSourceLoaderOptions) {
    let objectUrl: string | null = null;
    let loadingTask: ReturnType<typeof pdfjsLib.getDocument> | null = null;
    let rangeTransport: PDFDataRangeTransport | null = null;
    let loadingTaskLifecycleKey = '';
    let cancelPendingOpen: (() => void) | null = null;
    const {createRangeReadFailureHandler, attachRangeRequestHandler} = createPdfRangeRequestBridge({
        getRenderVersion: options.getRenderVersion,
        onRangeReadFailure: options.onRangeReadFailure,
    });

    async function getPdfjsDocumentOptions() {
        await preparePdfjsBrowserRuntime(pdfjsLib);
        return createPdfjsDocumentOptions(pdfjsLib);
    }

    function abortTransport(message: string) {
        if (!rangeTransport) {
            return;
        }
        try {
            rangeTransport.abort();
        } catch (error) {
            BrowserLogger.debug('pdf-document', message, error);
        } finally {
            rangeTransport = null;
        }
    }

    function destroyLoadingTask(rejectedMessage: string, thrownMessage: string, thrownLogLevel: 'debug' | 'warn' = 'debug') {
        if (!loadingTask) {
            return;
        }
        const task = loadingTask;
        loadingTask = null;
        // A queued PDF.js GetReader can still open the blob until destroy()
        // settles. Retire this URL with its task, independent of later opens.
        const taskUrl = objectUrl;
        objectUrl = null;
        pdfjsDocumentTeardownCoordinator.track(loadingTaskLifecycleKey, {
            message: rejectedMessage,
            run: async () => {
                try {
                    await task.destroy();
                } catch (error) {
                    BrowserLogger[thrownLogLevel]('pdf-document', thrownMessage, error);
                } finally {
                    if (taskUrl) {
                        URL.revokeObjectURL(taskUrl);
                    }
                }
            },
        });
    }

    function revokeObjectUrl() {
        if (!objectUrl) {
            return;
        }
        URL.revokeObjectURL(objectUrl);
        objectUrl = null;
    }

    function getBlobSizeError(src: Blob) {
        if (src.size <= PDFJS_BLOB_URL_MAX_BYTES) {
            return null;
        }
        return new RangeError(`Blob-backed PDF is ${src.size} bytes; PDF.js blob loading is capped at ${PDFJS_BLOB_URL_MAX_BYTES} bytes`);
    }

    function supersedeActiveOpen() {
        cancelPendingOpen?.();
        cancelPendingOpen = null;
        abortTransport('Failed to abort PDF range transport before opening a new document');
        destroyLoadingTask(
            'PDF loading task destroy rejected before opening a new document',
            'Failed to destroy PDF loading task before opening a new document',
        );
        revokeObjectUrl();
    }

    function createOpenCancellation() {
        let resolve!: () => void;
        const promise = new Promise<void>((resolvePromise) => {
            resolve = resolvePromise;
        });
        const controller = new AbortController();
        controller.signal.addEventListener('abort', () => resolve(), {once: true});
        const cancellation = {promise, controller, resolve: () => controller.abort()};
        cancelPendingOpen = cancellation.resolve;
        return cancellation;
    }

    async function openBlob(src: Blob, version: number, cancelled: Promise<void>) {
        if (version !== options.getRenderVersion()) {
            return null;
        }
        const optionsStartedAt = performance.now();
        logPdfRenderTrace('pdf-document-options-start', {
            version,
            sourceKind: 'blob',
            declaredSize: src.size,
        });
        const documentOptions = await Promise.race([getPdfjsDocumentOptions(), cancelled.then(() => null)]);
        if (!documentOptions) {
            return null;
        }
        logPdfRenderTrace('pdf-document-options-end', {
            version,
            sourceKind: 'blob',
            elapsedMs: performance.now() - optionsStartedAt,
        });
        if (version !== options.getRenderVersion()) {
            return null;
        }
        objectUrl = URL.createObjectURL(src);
        const startedAt = performance.now();
        logPdfRenderTrace('pdf-document-get-document-submit', {
            version,
            sourceKind: 'blob',
            declaredSize: src.size,
        });
        loadingTask = pdfjsLib.getDocument({
            url: objectUrl,
            ...documentOptions,
        });
        const task = loadingTask;
        const document = await Promise.race([task.promise, cancelled.then(() => null)]);
        if (!document) {
            return null;
        }
        if (loadingTask === task) {
            loadingTask = null;
        }
        logPdfRenderTrace('pdf-document-get-document-resolve', {
            version,
            sourceKind: 'blob',
            declaredSize: src.size,
            numPages: document.numPages,
            elapsedMs: performance.now() - startedAt,
        });
        return document;
    }

    async function openPath(src: Extract<TPdfSource, {kind: 'path'}>, version: number, cancelled: Promise<void>) {
        const length = src.size;
        const initialLength = Math.min(RANGE_CHUNK_BYTES, length);
        const tailStart = Math.max(initialLength, length - RANGE_CHUNK_BYTES);
        const documentFiles = getDocumentFilesCapability();
        const preloadStartedAt = performance.now();
        logPdfRenderTrace('pdf-document-range-preload-start', {
            version,
            sourceKind: 'path',
            path: src.path,
            declaredSize: length,
        });
        const [initialData, tailData] = (await Promise.race([
            Promise.all([
                documentFiles.readFileRange(src.path, 0, initialLength),
                tailStart > initialLength ? documentFiles.readFileRange(src.path, tailStart, length - tailStart) : Promise.resolve(null),
            ]),
            cancelled.then(() => null),
        ])) ?? [null, null];
        if (!initialData) {
            return null;
        }
        logPdfRenderTrace('pdf-document-range-preload-end', {
            version,
            sourceKind: 'path',
            path: src.path,
            declaredSize: length,
            bytesRead: initialData.byteLength + (tailData?.byteLength ?? 0),
            elapsedMs: performance.now() - preloadStartedAt,
        });
        if (version !== options.getRenderVersion()) {
            return null;
        }
        const optionsStartedAt = performance.now();
        const documentOptions = await Promise.race([getPdfjsDocumentOptions(), cancelled.then(() => null)]);
        if (!documentOptions) {
            return null;
        }
        logPdfRenderTrace('pdf-document-options-end', {
            version,
            sourceKind: 'path',
            path: src.path,
            elapsedMs: performance.now() - optionsStartedAt,
        });
        if (version !== options.getRenderVersion()) {
            return null;
        }
        const pdfjsWithRangeTransport = pdfjsLib as typeof pdfjsLib & {PDFDataRangeTransport?: TPdfDataRangeTransportCtor};
        const Transport = pdfjsWithRangeTransport.PDFDataRangeTransport;
        if (!Transport) {
            throw new Error('PDF.js range transport API is unavailable');
        }
        rangeTransport = new Transport(length, initialData, false);
        const transport = rangeTransport;
        const preloadedRanges: IPdfPreloadedRange[] = tailData
            ? [
                  {
                      begin: tailStart,
                      data: tailData,
                  },
              ]
            : [];
        const rangeFailure = createRangeReadFailureHandler();
        attachRangeRequestHandler(transport, src, version, rangeFailure, preloadedRanges);
        const startedAt = performance.now();
        logPdfRenderTrace('pdf-document-get-document-submit', {
            version,
            sourceKind: 'path',
            path: src.path,
            declaredSize: length,
        });
        loadingTask = pdfjsLib.getDocument({
            range: transport,
            rangeChunkSize: RANGE_CHUNK_BYTES,
            disableAutoFetch: true,
            disableStream: true,
            ...documentOptions,
        });
        const task = loadingTask;
        const document = await Promise.race([task.promise, rangeFailure.rangeReadFailure, cancelled.then(() => null)]);
        rangeFailure.complete();
        if (!document) {
            return null;
        }
        logPdfRenderTrace('pdf-document-get-document-resolve', {
            version,
            sourceKind: 'path',
            path: src.path,
            declaredSize: length,
            numPages: document.numPages,
            elapsedMs: performance.now() - startedAt,
        });
        return document;
    }

    async function openRevision(
        src: TPdfSource,
        version: number,
        {controller, promise}: ReturnType<typeof createOpenCancellation>,
        {path, revision}: IPdfRevisionSource,
    ) {
        const {signal} = controller;
        const files = getDocumentFilesCapability();
        const openCompatibility = () => (src instanceof Blob ? openBlob(src, version, promise) : openPath(src, version, promise));
        if (!files.getPdfViewerData) {
            return openCompatibility();
        }

        async function read(query: TPdfViewerQuery): Promise<TPdfViewerData> {
            try {
                return await awaitWithAbort(
                    files.getPdfViewerData(path, {
                        query,
                        expectedDocumentRevisionToken: revision,
                        signal,
                    }),
                    signal,
                );
            } catch (error) {
                if (signal.aborted || isStaleRevisionError(error)) {
                    throw error;
                }
                // Recovery-mode PDFs and formats the range parser cannot yet open.
                return {kind: 'unsupported'};
            }
        }

        try {
            const info = await read({kind: 'document'});
            if (version !== options.getRenderVersion() || signal.aborted) {
                return null;
            }
            if (info.kind !== 'document') {
                return openCompatibility();
            }
            logPdfRenderTrace('pdf-document-engine-open', {version, numPages: info.pageCount});
            return createPdfEngineDocument({
                info,
                controller,
                read,
                async openCompatibilityDocument() {
                    // An in-place rewrite can advance the path after open. Never
                    // combine that newer file with this document's page handles.
                    async function checkRevision() {
                        signal.throwIfAborted();
                        if (!(src instanceof Blob)) {
                            const current = await awaitWithAbort(files.getDocumentRevision(path), signal);
                            if (current.token !== revision) {
                                throw createStaleRevisionError({
                                    documentRef: path,
                                    expectedRevision: revision,
                                    actualRevision: current.token,
                                });
                            }
                        }
                        if (version !== options.getRenderVersion()) {
                            throw createStalePdfDocumentError('The document has been superseded');
                        }
                    }
                    await checkRevision();
                    const document = await openCompatibility();
                    if (!document) {
                        throw createStalePdfDocumentError('The document was closed during loading');
                    }
                    try {
                        await checkRevision();
                        if (document.numPages !== info.pageCount) {
                            throw new RangeError('Inconsistent PDF page count');
                        }
                        return document;
                    } catch (error) {
                        await document.loadingTask.destroy();
                        throw error;
                    }
                },
            });
        } catch (error) {
            if (signal.aborted) {
                return null;
            }
            throw error;
        }
    }

    return {
        setLifecycleKey(lifecycleKey: string) {
            loadingTaskLifecycleKey = lifecycleKey;
        },
        open(src: TPdfSource, version: number, source?: IPdfRevisionSource): Promise<IPdfDocument | null> {
            if (version !== options.getRenderVersion()) {
                return Promise.resolve(null);
            }
            const blobSizeError = src instanceof Blob ? getBlobSizeError(src) : null;
            if (blobSizeError) {
                return Promise.reject(blobSizeError);
            }
            supersedeActiveOpen();
            const cancellation = createOpenCancellation();
            const request = source
                ? openRevision(src, version, cancellation, source)
                : src instanceof Blob
                  ? openBlob(src, version, cancellation.promise)
                  : openPath(src, version, cancellation.promise);
            return request.finally(() => {
                if (cancelPendingOpen === cancellation.resolve) {
                    cancelPendingOpen = null;
                }
            });
        },
        cancelPendingOpen() {
            cancelPendingOpen?.();
            cancelPendingOpen = null;
        },
        abortTransport,
        destroyLoadingTask,
        revokeObjectUrl,
        clearLoadingTaskHandle() {
            loadingTask = null;
        },
    };
}

/**
 * Cross-component-tree access to the owning session's page leases.
 *
 * The registry keeps lease ownership at the document-source boundary while
 * consumers still receive a bare PDF document instead of the owning session.
 */
const pdfDocumentPageLeaseOwners = new WeakMap<
    IPdfDocument,
    (pageNumber: number, retention: TPdfDocumentPageLeaseRetention) => Promise<IPdfDocumentPageLease>
>();

export function registerPdfDocumentPageLeaseOwner(
    document: IPdfDocument,
    leasePage: (pageNumber: number, retention: TPdfDocumentPageLeaseRetention) => Promise<IPdfDocumentPageLease>,
) {
    pdfDocumentPageLeaseOwners.set(document, leasePage);
}
