import { PdfEngineError, UnsupportedPdfPageTextError, awaitWithAbort } from './errors';
import { renderPdfPageTiles, renderPdfPageToRgba, type TPdfTileReader } from './renderTiles';
import { PDF_PAGE_IMAGE_MAX_PIXELS, type TPdfViewerAnnotation, type TPdfViewerData, type TPdfViewerQuery } from './schemas';
import type { IPdfDocument, IPdfPage, IPdfTextContentChunk } from './types';
import { createPdfPageViewport } from './viewport';

// Bound metadata retained for one page across repeated indirect references.
const MAX_ANNOTATION_BATCHES = 32;

type TDocumentData = Extract<TPdfViewerData, { kind: 'document' }>;
type TPageData = Extract<TPdfViewerData, { kind: 'page' }>;

export interface IPdfEngineDocumentOptions {
    readonly info: TDocumentData;
    readonly controller: AbortController;
    readonly read: (query: TPdfViewerQuery) => Promise<TPdfViewerData>;
    readonly readTile: TPdfTileReader;
    readonly onPageCleanup?: ((pageNumber: number) => void) | undefined;
    readonly onCleanup?: (() => Promise<void> | void) | undefined;
    readonly onDestroy?: (() => Promise<void> | void) | undefined;
}

export async function openPdfEngineDocument(options: Omit<IPdfEngineDocumentOptions, 'info'>): Promise<IPdfDocument> {
    const { signal } = options.controller;
    signal.throwIfAborted();
    const info = await awaitWithAbort(options.read({ kind: 'document' }), signal);
    signal.throwIfAborted();
    if (info.kind !== 'document') {
        throw new PdfEngineError('invalid-request', 'Cannot read the PDF page tree');
    }
    return createPdfEngineDocument({ ...options, info });
}

/** One immutable source revision. The page cache uses WeakRefs so unused pages can be collected. */
export function createPdfEngineDocument({
    info,
    controller,
    read,
    readTile,
    onPageCleanup,
    onCleanup,
    onDestroy,
}: IPdfEngineDocumentOptions): IPdfDocument {
    const { signal } = controller;
    const pages = new Map<number, WeakRef<IPdfPage>>();
    const opening = new Map<number, Promise<IPdfPage>>();
    let destroyPromise: Promise<void> | null = null;

    async function query(request: TPdfViewerQuery): Promise<TPdfViewerData> {
        signal.throwIfAborted();
        const result = await awaitWithAbort(read(request), signal);
        signal.throwIfAborted();
        return result;
    }

    function makePage(data: TPageData): IPdfPage {
        const { pageNumber, view, rotation, userUnit } = data;
        const page: IPdfPage = {
            pageNumber,
            view,
            rotate: rotation,
            userUnit,
            getViewport(options) {
                return createPdfPageViewport({ viewBox: view, userUnit, scale: options.scale, rotation: options.rotation ?? rotation });
            },
            async getTextContent(options = {}) {
                const result = await query({ kind: 'text', pageNumber, options });
                if (result.kind === 'unsupported') {
                    throw new UnsupportedPdfPageTextError(pageNumber);
                }
                if (result.kind !== 'text') {
                    throw new PdfEngineError('native-failure', `Unable to extract complete text from PDF page ${String(pageNumber)}`);
                }
                return result.content;
            },
            streamTextContent(options) {
                return new ReadableStream<IPdfTextContentChunk>({
                    async pull(stream) {
                        const content = await page.getTextContent(options);
                        if (stream.desiredSize !== null && stream.desiredSize > 0) {
                            stream.enqueue({ ...content, last: true });
                            stream.close();
                        }
                    },
                });
            },
            async getAnnotations(options) {
                signal.throwIfAborted();
                if (!data.hasAnnotations) {
                    return [];
                }
                const intent = options?.intent ?? 'display';
                if (intent !== 'display' && intent !== 'print' && intent !== 'any') {
                    throw new RangeError('Unknown PDF annotation intent');
                }
                const annotations = new Map<string, TPdfViewerAnnotation>();
                let startIndex = 0;
                for (let batch = 0; batch < MAX_ANNOTATION_BATCHES; batch += 1) {
                    const result = await query({
                        kind: 'annotations',
                        pageNumber,
                        intent,
                        startIndex,
                        ...(intent === 'display' ? { includeLinkText: true } : {}),
                    });
                    if (result.kind !== 'annotations') {
                        break;
                    }
                    // Indirect annotations may appear across batch boundaries; deduplicate by id.
                    for (const annotation of result.annotations) {
                        annotations.set(annotation.id, annotation);
                    }
                    if (result.nextIndex === undefined) {
                        return Array.from(annotations.values());
                    }
                    if (result.nextIndex <= startIndex) {
                        break;
                    }
                    startIndex = result.nextIndex;
                }
                throw new PdfEngineError('native-failure', `Unable to read annotations on PDF page ${String(pageNumber)}`);
            },
            async getStructTree() {
                signal.throwIfAborted();
                if (!data.hasStructure) {
                    return null;
                }
                const result = await query({ kind: 'structure', pageNumber });
                return result.kind === 'structure' ? result.tree : null;
            },
            async getSourceDpi() {
                const result = await query({ kind: 'sourceDpi', pageNumber });
                return result.kind === 'sourceDpi' ? (result.dpi ?? undefined) : undefined;
            },
            async getStampImage(ref, cancellation) {
                const active = AbortSignal.any([signal, cancellation]);
                active.throwIfAborted();
                const stamp = { num: ref.num, gen: ref.gen };
                const size = await awaitWithAbort(query({ kind: 'stampSize', pageNumber, ref: stamp }), active);
                if (size.kind !== 'stampSize' || size.width * size.height > PDF_PAGE_IMAGE_MAX_PIXELS) {
                    return null;
                }
                const { width, height } = size;
                const { pixels } = await awaitWithAbort(
                    readTile(
                        {
                            pageNumber,
                            width,
                            height,
                            matrix: [1, 0, 0, -1, 0, height],
                            opaque: false,
                            intent: 'none',
                            stamp,
                        },
                        active,
                    ),
                    active,
                );
                return pixels?.byteLength === width * height * 4 ? { width, height, pixels } : null;
            },
            render(options) {
                return renderPdfPageTiles(pageNumber, options, readTile, signal);
            },
            renderToRGBA(options) {
                return renderPdfPageToRgba(pageNumber, options, readTile, signal);
            },
            cleanup() {
                if (pages.get(pageNumber)?.deref() === page) {
                    pages.delete(pageNumber);
                    onPageCleanup?.(pageNumber);
                }
            },
        };
        return page;
    }

    async function loadPage(pageNumber: number): Promise<IPdfPage> {
        const data = await query({ kind: 'page', pageNumber });
        if (data.kind !== 'page') {
            throw new PdfEngineError('native-failure', `Unable to resolve PDF page ${String(pageNumber)}`);
        }
        const page = makePage(data);
        pages.set(pageNumber, new WeakRef(page));
        return page;
    }

    return {
        numPages: info.pageCount,
        get destroyed() {
            return signal.aborted;
        },
        loadingTask: {
            destroy() {
                if (destroyPromise !== null) {
                    return destroyPromise;
                }
                controller.abort();
                opening.clear();
                pages.clear();
                destroyPromise = Promise.resolve().then(() => onDestroy?.());
                return destroyPromise;
            },
        },
        async getPage(pageNumber) {
            signal.throwIfAborted();
            if (!Number.isInteger(pageNumber) || pageNumber < 1 || pageNumber > info.pageCount) {
                throw new RangeError('PDF page is outside the document');
            }
            const cached = pages.get(pageNumber)?.deref() ?? opening.get(pageNumber);
            if (cached) {
                return cached;
            }
            const request = loadPage(pageNumber).finally(() => opening.delete(pageNumber));
            opening.set(pageNumber, request);
            return request;
        },
        async getPageLabels() {
            signal.throwIfAborted();
            if (!info.hasLabels) {
                return null;
            }
            const result = await query({ kind: 'labels' });
            return result.kind === 'labels' ? result.labels : null;
        },
        async getOutline() {
            signal.throwIfAborted();
            const result = await query({ kind: 'outline' });
            if (result.kind !== 'outline') {
                return null;
            }
            return result.items.length > 0 ? result.items : null;
        },
        async getMetadata() {
            signal.throwIfAborted();
            const result = await query({ kind: 'metadata' });
            if (result.kind !== 'metadata') {
                throw new PdfEngineError('native-failure', 'Unable to read PDF document metadata');
            }
            const { kind: _kind, ...metadata } = result;
            return metadata;
        },
        async getDestination(name) {
            signal.throwIfAborted();
            if (!info.hasDestinations) {
                return null;
            }
            const result = await query({ kind: 'destination', name });
            return result.kind === 'destination' ? result.destination : null;
        },
        async getPageIndex(ref) {
            const result = await query({ kind: 'pageIndex', ref: { num: ref.num, gen: ref.gen } });
            if (result.kind !== 'pageIndex' || result.pageIndex === null) {
                throw new RangeError('Reference does not identify a page in this PDF');
            }
            return result.pageIndex;
        },
        async cleanup() {
            for (const [pageNumber, ref] of pages) {
                if (!ref.deref()) {
                    pages.delete(pageNumber);
                }
            }
            if (!signal.aborted) {
                await onCleanup?.();
            }
        },
    };
}
