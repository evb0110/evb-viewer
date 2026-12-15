import type { IPdfDocument, IPdfPage, IPdfRenderTask, TPdfPageRenderOptions } from '@app/types/pdfDocument';
import type { TPdfSource } from '@app/types/pdfUi';
import type { TDocumentRef } from '@contracts/documentRef';
import type { TDocumentRevisionToken } from '@contracts/documentRevision';
import type { TPdfPageDisplayList, TPdfPageImageCommand } from '@contracts/pdfPageDisplayList';
import type { IPdfAnnotationRenderInput } from '@app/modules/pdf-viewer/runtime/rendering/pdfRendererTypes';
import { isPathPdfSource } from '@app/modules/pdf-viewer/engine/pdf-document-source/isPathPdfSource';
import { readPdfDocumentLoadedRevision } from '@app/modules/pdf-viewer/engine/pdf-document-source/pdfDocumentLoadedRevision';
import { readPdfPageDocumentTeardownSignal } from '@app/modules/pdf-viewer/engine/pdf-document-source/pdfDocumentSource';
import { getDocumentFilesCapability } from '@app/utils/platformDocuments';
import { awaitWithAbort } from '@app/utils/asyncHelpers';
import { isAbortError } from '@contracts/isAbortError';
import { decodePdfPageImageBitmap, type TPdfStencilBitmapRgb } from '@app/modules/pdf-viewer/runtime/rendering/decodePdfPageImageBitmap';
import { paintPdfDisplayList } from '@app/modules/pdf-viewer/runtime/rendering/paintPdfDisplayList';
import {
    acquirePdfPageImage,
    storePdfPageImage,
    type IPdfPageImageLease,
} from '@app/modules/pdf-viewer/runtime/rendering/pdfPageImageBitmapCache';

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
// Rail thumbnails of scanned pages decode 100-280 image pixels per canvas pixel.
const MAX_DECODED_PIXELS_PER_CANVAS_PIXEL = 16;

// Resource names are local to a page's resource dictionary.
function imageKey(pageNumber: number, { resource, width, height }: TPdfPageImageCommand) {
    return `${String(pageNumber)}:${resource}:${String(width)}x${String(height)}`;
}

// Determine whether a stencil image resource is painted in opaque black or
// opaque white so its decoded bitmap RGB matches the fill color directly.
function resolveStencilResourceRgb(commands: TPdfPageDisplayList, resource: string): TPdfStencilBitmapRgb {
    let currentRgb: readonly [number, number, number] = [0, 0, 0];
    const stack: Array<readonly [number, number, number]> = [];
    let resolved: TPdfStencilBitmapRgb | null = null;
    for (const item of commands) {
        if (item.op === 'save') {
            stack.push(currentRgb);
        } else if (item.op === 'restore') {
            currentRgb = stack.pop() ?? [0, 0, 0];
        } else if (item.op === 'setFillColor') {
            currentRgb = item.rgb;
        } else if (item.op === 'image' && item.mask === true && item.resource === resource) {
            if (currentRgb[0] === 0 && currentRgb[1] === 0 && currentRgb[2] === 0) {
                resolved = resolved === 'white' ? 'white' : 'black';
            } else {
                return 'white';
            }
        }
    }
    return resolved ?? 'white';
}

function resolveSource({ document, source, path, revision }: IPdfPaintSource) {
    if (!document || !source || !path || !revision || readPdfDocumentLoadedRevision(document) !== revision) {
        return null;
    }
    if (isPathPdfSource(source) && (source.path !== path || (source.revision && source.revision !== revision))) {
        return null;
    }
    return { document, path, revision };
}

/** The raster scheduler owns a single task from source selection through final paint. */
export function createPdfPagePainter(readSource: () => IPdfPaintSource): TPdfPagePainter {
    return (page, options, annotations) => {
        const canvas = options.canvasContext?.canvas ?? options.canvas;
        const source = resolveSource(readSource());
        if (
            !source ||
            !canvas ||
            options.nativeAnnotationAppearance ||
            annotations?.nativeTextBoxInputs?.length ||
            annotations?.semanticInputs.length ||
            (annotations && annotations.document !== source.document)
        ) {
            return page.render(options);
        }

        const { document, path, revision } = source;
        const { pageNumber } = page;
        const cache = displayLists.get(document) ?? new Map<number, TPdfPageDisplayList | null>();
        displayLists.set(document, cache);
        const cached = cache.get(pageNumber);
        if (cached === null) {
            return page.render(options);
        }

        const controller = new AbortController();
        const { signal } = controller;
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

        // Decode all resources before touching the visible canvas. A codec
        // that declines an image declines it for this revision, so the page
        // falls back to the tile renderer from then on.
        async function prepareImages(commands: TPdfPageDisplayList, canvas: HTMLCanvasElement, leases: IPdfPageImageLease[]) {
            const teardown = readPdfPageDocumentTeardownSignal(page);
            const images = new Map<string, ImageBitmap>();
            const missing: TPdfPageImageCommand[] = [];
            const seen = new Set<string>();
            let missingPixels = 0;
            for (const item of commands) {
                if (item.op !== 'image' || seen.has(item.resource)) {
                    continue;
                }
                seen.add(item.resource);
                const cached = acquirePdfPageImage(document, teardown, imageKey(pageNumber, item));
                if (cached) {
                    leases.push(cached);
                    images.set(item.resource, cached.bitmap);
                } else {
                    missing.push(item);
                    missingPixels += item.width * item.height;
                }
            }
            // A thumbnail or a far zoom-out would decode and transfer far more
            // pixels than it shows. The tile renderer samples them at device size.
            if (missingPixels > MAX_DECODED_PIXELS_PER_CANVAS_PIXEL * canvas.width * canvas.height) {
                return null;
            }
            for (const item of missing) {
                const { resource, width, height } = item;
                const { pixels } = await awaitWithAbort(
                    getDocumentFilesCapability().getPdfPageImage(path, {
                        expectedDocumentRevisionToken: revision,
                        request: { pageNumber, resource, width, height },
                        signal,
                    }),
                    signal,
                );
                signal.throwIfAborted();
                if (pixels === null) {
                    return 'declined';
                }
                if (pixels.byteLength !== width * height * 4 || !(pixels.buffer instanceof ArrayBuffer) || !isCurrent()) {
                    return null;
                }
                // This conversion cannot be cancelled. Take ownership before
                // checking cancellation so the bitmap is also released on abort.
                const stencilRgb = item.mask === true ? resolveStencilResourceRgb(commands, resource) : undefined;
                const bitmap = await decodePdfPageImageBitmap(pixels, width, height, stencilRgb);
                const decoded = storePdfPageImage(document, teardown, imageKey(pageNumber, item), bitmap);
                leases.push(decoded);
                images.set(resource, decoded.bitmap);
                signal.throwIfAborted();
            }
            return images;
        }

        async function run(canvas: HTMLCanvasElement) {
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
                    const leases: IPdfPageImageLease[] = [];
                    try {
                        const images = isCurrent() ? await prepareImages(commands, canvas, leases) : null;
                        if (images === 'declined') {
                            cache.set(pageNumber, null);
                        } else if (images && isCurrent()) {
                            signal.throwIfAborted();
                            paintPdfDisplayList(
                                options.canvasContext ?? canvas,
                                commands,
                                options.viewport.transform,
                                options.transform,
                                images,
                            );
                            return;
                        }
                    } catch (error) {
                        if (signal.aborted || isAbortError(error)) {
                            throw error;
                        }
                        // Unsupported browser canvas resources and temporary
                        // image worker failures may succeed on a later paint.
                    } finally {
                        for (const lease of leases) {
                            lease.release();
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
            promise: run(canvas),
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
