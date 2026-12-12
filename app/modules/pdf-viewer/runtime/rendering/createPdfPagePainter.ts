import type {IPdfDocument, IPdfPage, IPdfRenderTask, TPdfPageRenderOptions} from '@app/types/pdfDocument';
import type {TPdfSource} from '@app/types/pdfUi';
import type {TDocumentRef} from '@contracts/documentRef';
import type {TDocumentRevisionToken} from '@contracts/documentRevision';
import type {TPdfPageDisplayList} from '@contracts/pdfPageDisplayList';
import type {IPdfAnnotationRenderInput} from '@app/modules/pdf-viewer/runtime/rendering/pdfRendererTypes';
import {isPathPdfSource} from '@app/modules/pdf-viewer/engine/pdf-document-source/isPathPdfSource';
import {readPdfDocumentLoadedRevision} from '@app/modules/pdf-viewer/engine/pdf-document-source/pdfDocumentLoadedRevision';
import {readPdfPageDocumentTeardownSignal} from '@app/modules/pdf-viewer/engine/pdf-document-source/pdfDocumentSource';
import {getDocumentFilesCapability} from '@app/utils/platformDocuments';
import {awaitWithAbort} from '@app/utils/asyncHelpers';
import {isAbortError} from '@contracts/isAbortError';
import {paintPdfDisplayList} from '@app/modules/pdf-viewer/runtime/rendering/paintPdfDisplayList';

interface IPdfPaintSource {
    document: IPdfDocument | null;
    source: TPdfSource | null;
    path: TDocumentRef | null;
    revision: TDocumentRevisionToken | null;
}

export type TPdfPagePainter = (page: IPdfPage, options: TPdfPageRenderOptions, annotations?: IPdfAnnotationRenderInput) => IPdfRenderTask;

// One cache for linked views, bounded even when a thumbnail sweep visits
// thousands of pages. Never share an in-flight read or its cancellation.
const displayLists = new WeakMap<IPdfDocument, Map<number, TPdfPageDisplayList | null>>();
const MAX_CACHED_PAGES = 8;

const MAX_CACHED_IMAGE_BITMAP_BYTES = 64 * 1024 * 1024;
const MAX_CONCURRENT_IMAGE_FETCHES = 3;

interface ICachedImageBitmapEntry {
    readonly key: string;
    readonly bitmap: ImageBitmap;
    readonly bytes: number;
    refCount: number;
    evicted: boolean;
}

interface IDocumentImageBitmapCache {
    readonly entries: Map<string, ICachedImageBitmapEntry>;
    totalBytes: number;
    disposed: boolean;
}

const documentImageCaches = new WeakMap<IPdfDocument, IDocumentImageBitmapCache>();
const teardownSubscribedDocuments = new WeakSet<IPdfDocument>();

function closeBitmapEntryIfUnused(entry: ICachedImageBitmapEntry) {
    if (entry.evicted && entry.refCount === 0) {
        entry.bitmap.close();
    }
}

function evictImageCacheEntry(cache: IDocumentImageBitmapCache, key: string) {
    const entry = cache.entries.get(key);
    if (!entry) {
        return;
    }
    cache.entries.delete(key);
    cache.totalBytes = Math.max(0, cache.totalBytes - entry.bytes);
    entry.evicted = true;
    closeBitmapEntryIfUnused(entry);
}

function disposeDocumentImageCache(document: IPdfDocument) {
    const cache = documentImageCaches.get(document);
    if (!cache) {
        return;
    }
    cache.disposed = true;
    for (const key of [...cache.entries.keys()]) {
        evictImageCacheEntry(cache, key);
    }
    displayLists.delete(document);
}

function getDocumentImageCache(document: IPdfDocument, page: IPdfPage): IDocumentImageBitmapCache {
    let cache = documentImageCaches.get(document);
    if (!cache) {
        cache = {entries: new Map(), totalBytes: 0, disposed: false};
        documentImageCaches.set(document, cache);
    }
    if (!teardownSubscribedDocuments.has(document)) {
        const teardownSignal = readPdfPageDocumentTeardownSignal(page);
        if (teardownSignal) {
            teardownSubscribedDocuments.add(document);
            if (teardownSignal.aborted) {
                disposeDocumentImageCache(document);
            } else {
                teardownSignal.addEventListener('abort', () => disposeDocumentImageCache(document), {once: true});
            }
        }
    }
    return cache;
}

function acquireCachedImageBitmap(cache: IDocumentImageBitmapCache, key: string): ICachedImageBitmapEntry | null {
    if (cache.disposed) {
        return null;
    }
    const entry = cache.entries.get(key);
    if (!entry || entry.evicted) {
        return null;
    }
    // Touch LRU order.
    cache.entries.delete(key);
    cache.entries.set(key, entry);
    entry.refCount += 1;
    return entry;
}

function storeAndAcquireImageBitmap(
    cache: IDocumentImageBitmapCache,
    key: string,
    bitmap: ImageBitmap,
    bytes: number,
): ICachedImageBitmapEntry {
    // Images that exceed the full cache budget or belong to a torn-down document
    // are used for the current draw and closed immediately on release.
    if (cache.disposed || bytes > MAX_CACHED_IMAGE_BITMAP_BYTES) {
        return {key, bitmap, bytes, refCount: 1, evicted: true};
    }
    const existing = cache.entries.get(key);
    if (existing && !existing.evicted) {
        bitmap.close();
        cache.entries.delete(key);
        cache.entries.set(key, existing);
        existing.refCount += 1;
        return existing;
    }
    while (cache.totalBytes + bytes > MAX_CACHED_IMAGE_BITMAP_BYTES && cache.entries.size > 0) {
        const oldestKey = cache.entries.keys().next().value;
        if (oldestKey === undefined) {
            break;
        }
        evictImageCacheEntry(cache, oldestKey);
    }
    const entry: ICachedImageBitmapEntry = {key, bitmap, bytes, refCount: 1, evicted: false};
    cache.entries.set(key, entry);
    cache.totalBytes += bytes;
    return entry;
}

function releaseImageBitmapLease(entry: ICachedImageBitmapEntry) {
    if (entry.refCount > 0) {
        entry.refCount -= 1;
    }
    closeBitmapEntryIfUnused(entry);
}

function resolveSource({document, source, path, revision}: IPdfPaintSource) {
    if (!document || !source || !path || !revision || readPdfDocumentLoadedRevision(document) !== revision) {
        return null;
    }
    if (isPathPdfSource(source) && (source.path !== path || (source.revision && source.revision !== revision))) {
        return null;
    }
    return {document, path, revision};
}

/** The raster scheduler owns a single task from source selection through final paint. */
export function createPdfPagePainter(readSource: () => IPdfPaintSource): TPdfPagePainter {
    return (page, options, annotations) => {
        const context = options.canvasContext;
        const source = resolveSource(readSource());
        if (
            !source ||
            !context ||
            options.nativeAnnotationAppearance ||
            annotations?.nativeTextBoxInputs?.length ||
            annotations?.semanticInputs.length ||
            (annotations && annotations.document !== source.document)
        ) {
            return page.render(options);
        }

        const {document, path, revision} = source;
        const {pageNumber} = page;
        const cache = displayLists.get(document) ?? new Map<number, TPdfPageDisplayList | null>();
        displayLists.set(document, cache);
        const cached = cache.get(pageNumber);
        if (cached === null) {
            return page.render(options);
        }

        const controller = new AbortController();
        const {signal} = controller;
        let fallback: IPdfRenderTask | undefined;
        let onContinue: IPdfRenderTask['onContinue'];

        function isCurrent() {
            const current = resolveSource(readSource());
            return current?.document === document && current.path === path && current.revision === revision;
        }

        async function readCommands() {
            if (cached !== undefined) {
                return cached;
            }
            try {
                const result = await awaitWithAbort(
                    getDocumentFilesCapability().getPdfPageDisplayList(path, {
                        pageNumber,
                        expectedDocumentRevisionToken: revision,
                        signal,
                    }),
                    signal,
                );
                return result.commands;
            } catch (error) {
                if (signal.aborted || isAbortError(error)) {
                    throw error;
                }
                // A worker may be temporarily unavailable. Retry on the next render.
                return undefined;
            }
        }

        // Decode all resources before touching the visible canvas using bounded
        // concurrency and the per-document LRU ImageBitmap cache. A deterministic
        // `pixels === null` codec decline negative-caches the page so future redraws
        // go straight to fallback.
        async function prepareImages(
            commands: TPdfPageDisplayList,
            images: Map<string, ImageBitmap>,
            leases: ICachedImageBitmapEntry[],
            imageCache: IDocumentImageBitmapCache,
        ): Promise<'ready' | 'declined' | 'transient'> {
            const uniqueItems: Array<{resource: string; width: number; height: number; cacheKey: string}> = [];
            const seen = new Set<string>();
            for (const item of commands) {
                if (item.op !== 'image' || seen.has(item.resource)) {
                    continue;
                }
                seen.add(item.resource);
                const cacheKey = `${String(pageNumber)}:${item.resource}:${String(item.width)}x${String(item.height)}`;
                const hit = acquireCachedImageBitmap(imageCache, cacheKey);
                if (hit) {
                    leases.push(hit);
                    images.set(item.resource, hit.bitmap);
                } else {
                    uniqueItems.push({resource: item.resource, width: item.width, height: item.height, cacheKey});
                }
            }
            if (uniqueItems.length === 0) {
                return 'ready';
            }

            const fetchController = new AbortController();
            const onOuterAbort = () => fetchController.abort(signal.reason);
            signal.addEventListener('abort', onOuterAbort, {once: true});
            const fetchSignal = fetchController.signal;
            let nextIndex = 0;
            let outcome: 'ready' | 'declined' | 'transient' = 'ready';
            let firstAbortError: unknown;

            const worker = async () => {
                while (outcome === 'ready' && !signal.aborted && !fetchSignal.aborted) {
                    const index = nextIndex;
                    if (index >= uniqueItems.length) {
                        return;
                    }
                    nextIndex = index + 1;
                    const {resource, width, height, cacheKey} = uniqueItems[index]!;
                    let pixels: Uint8Array | null;
                    try {
                        ({pixels} = await awaitWithAbort(
                            getDocumentFilesCapability().getPdfPageImage(path, {
                                expectedDocumentRevisionToken: revision,
                                request: {pageNumber, resource, width, height},
                                signal: fetchSignal,
                            }),
                            fetchSignal,
                        ));
                    } catch (error) {
                        if (signal.aborted) {
                            firstAbortError ??= error;
                            return;
                        }
                        if (fetchSignal.aborted) {
                            return;
                        }
                        outcome = 'transient';
                        fetchController.abort();
                        return;
                    }
                    if (signal.aborted) {
                        return;
                    }
                    if (!isCurrent()) {
                        outcome = 'transient';
                        fetchController.abort();
                        return;
                    }
                    if (pixels === null) {
                        outcome = 'declined';
                        fetchController.abort();
                        return;
                    }
                    const expectedBytes = width * height * 4;
                    if (pixels.byteLength !== expectedBytes || !(pixels.buffer instanceof ArrayBuffer)) {
                        outcome = 'transient';
                        fetchController.abort();
                        return;
                    }
                    const rgba = new Uint8ClampedArray(pixels.buffer, pixels.byteOffset, pixels.byteLength);
                    // This conversion cannot be cancelled. Take ownership before
                    // checking cancellation so the bitmap is always closed on abort.
                    let bitmap: ImageBitmap;
                    try {
                        bitmap = await createImageBitmap(new ImageData(rgba, width, height));
                    } catch (error) {
                        if (signal.aborted) {
                            firstAbortError ??= error;
                            return;
                        }
                        outcome = 'transient';
                        fetchController.abort();
                        return;
                    }
                    if (signal.aborted || fetchSignal.aborted || !isCurrent()) {
                        bitmap.close();
                        return;
                    }
                    const lease = storeAndAcquireImageBitmap(imageCache, cacheKey, bitmap, expectedBytes);
                    leases.push(lease);
                    images.set(resource, lease.bitmap);
                }
            };

            try {
                const concurrency = Math.min(MAX_CONCURRENT_IMAGE_FETCHES, uniqueItems.length);
                await Promise.all(Array.from({length: concurrency}, () => worker()));
            } finally {
                signal.removeEventListener('abort', onOuterAbort);
            }
            if (signal.aborted) {
                if (firstAbortError !== undefined && isAbortError(firstAbortError)) {
                    throw firstAbortError;
                }
                signal.throwIfAborted();
            }
            return outcome;
        }

        async function run(canvas: CanvasRenderingContext2D) {
            const commands = await readCommands();
            signal.throwIfAborted();
            if (commands !== undefined && isCurrent()) {
                cache.delete(pageNumber);
                cache.set(pageNumber, commands);
                if (cache.size > MAX_CACHED_PAGES) {
                    cache.delete(cache.keys().next().value!);
                }
                if (commands !== null) {
                    if (onContinue) {
                        await awaitWithAbort(new Promise<void>((resume) => onContinue!(resume)), signal);
                        signal.throwIfAborted();
                    }
                    const images = new Map<string, ImageBitmap>();
                    const leases: ICachedImageBitmapEntry[] = [];
                    const imageCache = getDocumentImageCache(document, page);
                    try {
                        if (isCurrent()) {
                            const imageStatus = await prepareImages(commands, images, leases, imageCache);
                            if (imageStatus === 'declined' && isCurrent()) {
                                // Negative-cache deterministic codec declines so future redraws skip doomed decodes.
                                cache.set(pageNumber, null);
                            } else if (imageStatus === 'ready' && isCurrent()) {
                                signal.throwIfAborted();
                                paintPdfDisplayList(canvas, commands, options.viewport.transform, options.transform, images);
                                return;
                            }
                        }
                    } catch (error) {
                        if (signal.aborted || isAbortError(error)) {
                            throw error;
                        }
                        // Unsupported browser canvas resources and temporary
                        // image worker failures may succeed on a later paint.
                    } finally {
                        for (const lease of leases) {
                            releaseImageBitmapLease(lease);
                        }
                    }
                }
            }

            signal.throwIfAborted();
            // An in-place save can move the working copy ahead of this view.
            // Its leased page still represents exactly the bytes on screen.
            fallback = page.render(options);
            if (onContinue) {
                fallback.onContinue = onContinue;
            }
            await fallback.promise;
        }

        return {
            promise: run(context),
            cancel(extraDelay) {
                if (!signal.aborted) {
                    controller.abort();
                    fallback?.cancel(extraDelay);
                }
            },
            get separateAnnots() {
                return fallback?.separateAnnots ?? false;
            },
            get onContinue() {
                return onContinue;
            },
            set onContinue(value) {
                onContinue = value;
                if (fallback) {
                    fallback.onContinue = value;
                }
            },
        };
    };
}
