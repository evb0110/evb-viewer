import type { IPdfDocument, IPdfPage, IPdfTextContentChunk } from '@app/types/pdfDocument';
import type { IPdfPageLabelRange } from '@contracts/pdfPageLabels';
import type { TPdfViewerAnnotation } from '@contracts/pdfViewerAnnotations';
import type { TPdfViewerData, TPdfViewerQuery } from '@contracts/pdfViewerData';
import { PDF_PAGE_IMAGE_MAX_PIXELS } from '@contracts/pdfPageImage';
import { UnsupportedPdfPageTextError } from '@pdf-core/pdfPageText';
import { awaitWithAbort } from '@app/utils/asyncHelpers';
import { createPdfPageViewport } from '@app/modules/pdf-viewer/engine/pdf-page-scale/pdfPageViewport';
import { renderPdfPageTiles, type TPdfTileReader } from './renderPdfPageTiles';

// Bound the metadata retained for one page, including repeated indirect
// references. Each response is limited to 1 MiB at the WASM boundary.
const MAX_ANNOTATION_BATCHES = 32;

type TPageData = Extract<TPdfViewerData, { kind: 'page' }>;

interface IPdfEngineDocumentOptions {
    info: Extract<TPdfViewerData, { kind: 'document' }>;
    controller: AbortController;
    read: (query: TPdfViewerQuery) => Promise<TPdfViewerData>;
    readTile: TPdfTileReader;
    onPageCleanup?: (pageNumber: number) => void;
}

export async function openPdfEngineDocument(options: Omit<IPdfEngineDocumentOptions, 'info'>) {
    const { signal } = options.controller;
    signal.throwIfAborted();
    const info = await awaitWithAbort(options.read({ kind: 'document' }), signal);
    signal.throwIfAborted();
    if (info.kind !== 'document') {
        throw new Error('Cannot read the PDF page tree');
    }
    return createPdfEngineDocument({ ...options, info });
}

/** One immutable source revision. The page cache does not keep unused page handles alive. */
export function createPdfEngineDocument({ info, controller, read, readTile, onPageCleanup }: IPdfEngineDocumentOptions): IPdfDocument {
    const { signal } = controller;
    const pages = new Map<number, WeakRef<IPdfPage>>();
    const opening = new Map<number, Promise<IPdfPage>>();

    async function query(request: TPdfViewerQuery) {
        signal.throwIfAborted();
        const result = await awaitWithAbort(read(request), signal);
        signal.throwIfAborted();
        return result;
    }

    function makePage(data: TPageData): IPdfPage {
        const { pageNumber, view, rotation, userUnit } = data;
        const page: IPdfPage = {
            pageNumber,
            largeContentSpan: data.largeContentSpan,
            hasAnnotations: data.hasAnnotations,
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
                    throw new Error(`Unable to extract complete text from PDF page ${pageNumber}`);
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
                for (let batch = 0; batch < MAX_ANNOTATION_BATCHES; batch++) {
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
                    // The same indirect annotation can occur on both sides of a batch boundary.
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
                throw new Error(`Unable to read annotations on PDF page ${pageNumber}`);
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
                return pixels?.length === width * height * 4 ? { width, height, pixels } : null;
            },
            render(options) {
                return renderPdfPageTiles(pageNumber, options, readTile, signal);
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

    async function loadPage(pageNumber: number) {
        const data = await query({ kind: 'page', pageNumber });
        if (data.kind !== 'page') {
            throw new Error(`Unable to resolve PDF page ${pageNumber}`);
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
                controller.abort();
                opening.clear();
                pages.clear();
                return Promise.resolve();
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
        /**
         * Reads compact `/PageLabels` ranges on this immutable revision without
         * dense per-page expansion. Returns `null` when `/PageLabels` is absent,
         * `[]` for an empty tree, and throws on `'unsupported'` or read errors
         * so callers never confuse failure with absent labels.
         */
        async getPageLabelRanges() {
            signal.throwIfAborted();
            if (!info.hasLabels) {
                return null;
            }
            const result = await query({ kind: 'labelRanges' });
            if (result.kind !== 'labelRanges') {
                throw new Error('Unable to read PDF page label ranges');
            }
            return result.ranges === null
                ? null
                : result.ranges.map((range): IPdfPageLabelRange => ({
                      // Convert native zero-based page indexes to one-based startPage once here.
                      startPage: range.pageIndex + 1,
                      style: range.style ?? null,
                      prefix: range.prefix ?? '',
                      startNumber: range.start ?? 1,
                  }));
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
            // Existing leases keep their page identity while an inactive tab sheds stale keys.
            for (const [pageNumber, ref] of pages) {
                if (!ref.deref()) {
                    pages.delete(pageNumber);
                }
            }
        },
    };
}
