import { getDocumentFilesCapability } from '@app/utils/platformDocuments';
import { logPdfRenderTrace } from '@app/utils/pdfRenderTrace';
import { getPerformanceProfile } from '@app/utils/performanceProfile';
import { openPdfEngineDocument } from './createPdfEngineDocument';
import { awaitWithAbort } from '@app/utils/asyncHelpers';
import { isStaleRevisionError } from '@contracts/documentMutationErrors';
import type { TDocumentRevisionToken } from '@contracts/documentRevision';
import { createOpaqueTraceSourceId } from '@contracts/pdfDiagnostics';
import type { TPdfSource } from '@app/types/pdfUi';
import type { IPdfDocument, IPdfDocumentPageLease, IPdfPage, TPdfDocumentPageLeaseRetention } from '@app/types/pdfDocument';

export const maxCachedPdfPages = getPerformanceProfile().maxCachedPdfPages;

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
        signal.addEventListener('abort', abort, { once: true });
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

// Notify page holders as soon as the cache retires their document.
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
 * Leases keep a page alive across an in-flight render. Eviction is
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

        // A visible render may have claimed the same page handle while the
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
        // A metadata read can share a handle with a visible render. It
        // never owns a prepared raster session to release.
        return acquireTransientLease(pageNumber, false, signal);
    }

    function leaseTransientRenderPage(pageNumber: number, signal?: AbortSignal): Promise<IPdfDocumentPageLease> {
        // Rail-only thumbnail renders never enter or evict the shared viewport
        // LRU. Release render data once the last uncached lease settles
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

interface ICreatePdfDocumentSourceLoaderOptions {
    getRenderVersion: () => number;
    /** A session replacing this revision can retire the read as a cancellation. */
    onRangeReadFailure: (error: unknown, version: number) => Error | undefined;
}

/** Owns pending opens only. The accepted document owns all subsequent worker reads. */
export function createPdfDocumentSourceLoader(options: ICreatePdfDocumentSourceLoaderOptions) {
    let pending: AbortController | undefined;

    function cancelPendingOpen() {
        pending?.abort();
        pending = undefined;
    }

    async function open(src: TPdfSource, version: number, pinned?: TDocumentRevisionToken | null): Promise<IPdfDocument | null> {
        const readMonotonicNow = () => (typeof performance === 'undefined' ? Date.now() : performance.now());
        const sourceKind = src instanceof Blob ? 'blob' : 'path';
        const sourceId = createOpaqueTraceSourceId(src);
        const declaredSizeBytes =
            src instanceof Blob ? src.size : typeof src.size === 'number' && Number.isSafeInteger(src.size) ? src.size : null;
        let resolvedRevision: TDocumentRevisionToken | null = pinned ?? null;
        if (version !== options.getRenderVersion()) {
            logPdfRenderTrace('pdf-document-engine-open-aborted', {
                version,
                sourceKind,
                sourceId,
                revision: resolvedRevision,
                declaredSizeBytes,
                reason: 'superseded',
                elapsedMs: 0,
            });
            return null;
        }
        cancelPendingOpen();
        const controller = new AbortController();
        const { signal } = controller;
        pending = controller;
        const submittedAtMs = readMonotonicNow();
        logPdfRenderTrace('pdf-document-engine-submit', {
            version,
            sourceKind,
            sourceId,
            revision: resolvedRevision,
            declaredSizeBytes,
        });

        async function load() {
            // A snapshot stays readable across saves to its working copy. Only
            // path sources need to fence each read against the current revision.
            if (src instanceof Blob) {
                const { loadBrowserPdfDocument } = await import('@app/platform/browser-api/public');
                return loadBrowserPdfDocument(src, {
                    signal,
                    onRangeReadFailure: (error) => options.onRangeReadFailure(error, version),
                });
            }
            const files = getDocumentFilesCapability();
            const { path } = src;
            const revision = pinned ?? (await awaitWithAbort(files.getDocumentRevision(path), signal)).token;
            resolvedRevision = revision;
            signal.throwIfAborted();
            async function observe<T>(result: Promise<T>, active: AbortSignal) {
                try {
                    return await awaitWithAbort(result, active);
                } catch (error) {
                    if (!active.aborted && isStaleRevisionError(error)) {
                        const reason = options.onRangeReadFailure(error, version) ?? error;
                        controller.abort(reason);
                        throw reason;
                    }
                    throw error;
                }
            }
            return openPdfEngineDocument({
                controller,
                read: (query) =>
                    observe(
                        files.getPdfViewerData(path, {
                            query,
                            expectedDocumentRevisionToken: revision,
                            signal,
                        }),
                        signal,
                    ),
                readTile: (request, active) =>
                    observe(
                        files.getPdfPageImage(path, {
                            request: request.opaque && request.intent === 'display' ? { ...request, acceptPixelRuns: true } : request,
                            expectedDocumentRevisionToken: revision,
                            signal: active,
                        }),
                        active,
                    ),
            });
        }

        try {
            const document = await load();
            if (version !== options.getRenderVersion() || signal.aborted) {
                logPdfRenderTrace('pdf-document-engine-open-aborted', {
                    version,
                    sourceKind,
                    sourceId,
                    revision: resolvedRevision,
                    declaredSizeBytes,
                    reason: signal.aborted ? 'aborted' : 'superseded',
                    elapsedMs: readMonotonicNow() - submittedAtMs,
                });
                await document.loadingTask.destroy();
                return null;
            }
            logPdfRenderTrace('pdf-document-engine-open', {
                version,
                numPages: document.numPages,
                sourceKind,
                sourceId,
                revision: resolvedRevision,
                declaredSizeBytes,
                elapsedMs: readMonotonicNow() - submittedAtMs,
            });
            return document;
        } catch (error) {
            const stale = pending !== controller || version !== options.getRenderVersion();
            logPdfRenderTrace('pdf-document-engine-open-failed', {
                version,
                sourceKind,
                sourceId,
                revision: resolvedRevision,
                declaredSizeBytes,
                stale,
                aborted: signal.aborted,
                elapsedMs: readMonotonicNow() - submittedAtMs,
            });
            if (stale) {
                return null;
            }
            controller.abort(error);
            throw error;
        } finally {
            if (pending === controller) {
                pending = undefined;
            }
        }
    }
    return { open, cancelPendingOpen };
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
