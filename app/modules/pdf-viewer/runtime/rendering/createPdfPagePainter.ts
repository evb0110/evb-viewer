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
const MAX_CACHED_PAGES = 32;
// Guard against extreme cropped/clipped images requesting far more pixels than
// the target canvas after device-pixel downsampling.
const MAX_DECODED_PIXELS_PER_CANVAS_PIXEL = 4;
const IMAGE_DECODE_CONCURRENCY = 3;
const IDENTITY_TRANSFORM = [1, 0, 0, 1, 0, 0] as const;

function multiplyAffine(left: readonly number[], right: readonly number[]): readonly [number, number, number, number, number, number] {
    const a1 = left[0] ?? 1;
    const b1 = left[1] ?? 0;
    const c1 = left[2] ?? 0;
    const d1 = left[3] ?? 1;
    const e1 = left[4] ?? 0;
    const f1 = left[5] ?? 0;
    const a2 = right[0] ?? 1;
    const b2 = right[1] ?? 0;
    const c2 = right[2] ?? 0;
    const d2 = right[3] ?? 1;
    const e2 = right[4] ?? 0;
    const f2 = right[5] ?? 0;
    return [a1 * a2 + c1 * b2, b1 * a2 + d1 * b2, a1 * c2 + c1 * d2, b1 * c2 + d1 * d2, a1 * e2 + c1 * f2 + e1, b1 * e2 + d1 * f2 + f1];
}

export function computeImageTargetDimensions(
    item: { readonly width: number; readonly height: number; readonly matrix: readonly number[] },
    viewportTransform: readonly number[],
    deviceTransform?: readonly number[],
): { width: number; height: number } {
    const combined = multiplyAffine(multiplyAffine(deviceTransform ?? IDENTITY_TRANSFORM, viewportTransform), item.matrix);
    const targetW = Math.ceil(Math.hypot(combined[0], combined[1]));
    const targetH = Math.ceil(Math.hypot(combined[2], combined[3]));
    return {
        width: Math.min(item.width, Math.max(1, Number.isFinite(targetW) ? targetW : item.width)),
        height: Math.min(item.height, Math.max(1, Number.isFinite(targetH) ? targetH : item.height)),
    };
}

// Resource names are local to a page's resource dictionary.
function imageKey(pageNumber: number, resource: string, width: number, height: number) {
    return `${String(pageNumber)}:${resource}:${String(width)}x${String(height)}`;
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
            const required = new Map<
                string,
                { item: TPdfPageImageCommand; effectiveW: number; effectiveH: number; stencilRgb: TPdfStencilBitmapRgb | undefined }
            >();
            // Classify each stencil mask in the same pass as resource discovery:
            // prefer opaque black only when every draw of that resource uses
            // opaque black fill; any nonblack use permanently selects white.
            let fillIsBlack = true;
            const fillBlackStack: boolean[] = [];
            for (const item of commands) {
                if (item.op === 'save') {
                    fillBlackStack.push(fillIsBlack);
                } else if (item.op === 'restore') {
                    fillIsBlack = fillBlackStack.pop() ?? true;
                } else if (item.op === 'setFillColor') {
                    fillIsBlack = item.rgb[0] === 0 && item.rgb[1] === 0 && item.rgb[2] === 0;
                } else if (item.op === 'image') {
                    const target = computeImageTargetDimensions(item, options.viewport.transform, options.transform);
                    const drawStencilRgb: TPdfStencilBitmapRgb | undefined =
                        item.mask === true ? (fillIsBlack ? 'black' : 'white') : undefined;
                    const existing = required.get(item.resource);
                    if (existing) {
                        existing.effectiveW = Math.min(item.width, Math.max(existing.effectiveW, target.width));
                        existing.effectiveH = Math.min(item.height, Math.max(existing.effectiveH, target.height));
                        if (item.mask === true && existing.stencilRgb !== 'white') {
                            existing.stencilRgb = drawStencilRgb;
                        }
                    } else {
                        required.set(item.resource, {
                            item,
                            effectiveW: target.width,
                            effectiveH: target.height,
                            stencilRgb: drawStencilRgb,
                        });
                    }
                }
            }
            const missing: Array<{
                item: TPdfPageImageCommand;
                effectiveW: number;
                effectiveH: number;
                stencilRgb: TPdfStencilBitmapRgb | undefined;
            }> = [];
            let missingPixels = 0;
            for (const entry of required.values()) {
                const key = imageKey(pageNumber, entry.item.resource, entry.effectiveW, entry.effectiveH);
                const cachedImage = acquirePdfPageImage(document, teardown, key);
                if (cachedImage) {
                    leases.push(cachedImage);
                    images.set(entry.item.resource, cachedImage.bitmap);
                } else {
                    missing.push(entry);
                    missingPixels += entry.effectiveW * entry.effectiveH;
                }
            }
            // A thumbnail or a far zoom-out would decode and transfer far more
            // pixels than it shows. The tile renderer samples them at device size.
            if (missingPixels > MAX_DECODED_PIXELS_PER_CANVAS_PIXEL * canvas.width * canvas.height) {
                return null;
            }
            if (missing.length === 0) {
                return images;
            }
            const state: { outcome: 'ok' | 'declined' | 'fallback'; hasError: boolean } = {
                outcome: 'ok',
                hasError: false,
            };
            let nextIndex = 0;
            const workerCount = Math.min(IMAGE_DECODE_CONCURRENCY, missing.length);
            const workers = Array.from({ length: workerCount }, async () => {
                while (state.outcome === 'ok' && !state.hasError && nextIndex < missing.length) {
                    signal.throwIfAborted();
                    const { item, effectiveW, effectiveH, stencilRgb } = missing[nextIndex++]!;
                    const { resource, width, height } = item;
                    const needsDownsample = effectiveW < width || effectiveH < height;
                    const { pixels } = await awaitWithAbort(
                        getDocumentFilesCapability().getPdfPageImage(path, {
                            expectedDocumentRevisionToken: revision,
                            request: {
                                pageNumber,
                                resource,
                                width,
                                height,
                                ...(needsDownsample ? { targetWidth: effectiveW, targetHeight: effectiveH } : {}),
                            },
                            signal,
                        }),
                        signal,
                    );
                    signal.throwIfAborted();
                    if (state.outcome !== 'ok' || state.hasError) {
                        return;
                    }
                    if (pixels === null) {
                        state.outcome = 'declined';
                        return;
                    }
                    if (pixels.byteLength !== effectiveW * effectiveH * 4 || !(pixels.buffer instanceof ArrayBuffer) || !isCurrent()) {
                        state.outcome = 'fallback';
                        return;
                    }
                    // This conversion cannot be cancelled. Take ownership before
                    // checking cancellation so the bitmap is also released on abort.
                    const bitmap = await decodePdfPageImageBitmap(pixels, effectiveW, effectiveH, stencilRgb);
                    const decoded = storePdfPageImage(document, teardown, imageKey(pageNumber, resource, effectiveW, effectiveH), bitmap);
                    leases.push(decoded);
                    images.set(resource, decoded.bitmap);
                    signal.throwIfAborted();
                }
            });
            const settled = await Promise.allSettled(
                workers.map((worker) =>
                    worker.catch((error: unknown) => {
                        state.hasError = true;
                        throw error;
                    }),
                ),
            );
            for (const result of settled) {
                if (result.status === 'rejected') {
                    throw result.reason;
                }
            }
            if (state.outcome === 'declined') {
                return 'declined';
            }
            if (state.outcome !== 'ok') {
                return null;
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
