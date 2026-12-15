import type { TPdfPagePainter } from '@app/modules/pdf-viewer/runtime/rendering/createPdfPagePainter';
import type { IUsePdfPageRendererOptions } from '@app/modules/pdf-viewer/runtime/rendering/pdfRendererTypes';
import type { IPdfPage } from '@app/types/pdfDocument';
import { requirePageNumber } from '@contracts/pageNumbers';
import { AnnotationMode } from '@app/types/pdfDocument';
import type { IPdfPageRasterScheduler } from '@app/modules/pdf-viewer/engine/pdf-page-raster-scheduler/pdfPageRasterScheduler';
import { toPdfHiddenAnnotationIds } from '@app/modules/pdf-viewer/engine/toPdfHiddenAnnotationIds';
import type {
    IWorkspaceSurfaceBudgetController,
    IDocumentPageRenderRequest,
    IDocumentRenderLease,
} from '@app/modules/document-viewer/public';
import { resolveBoundedRasterDimensions } from '@app/modules/document-viewer/public';
import {
    isCanvasContextLost,
    isNativeCanvas2dContextLost,
    watchCanvasContextLoss,
} from '@app/modules/pdf-viewer/runtime/composables/pdf/usePdfCanvasRenderer';

const PDF_THUMBNAIL_MAX_PIXELS = 4 * 1024 * 1024;

interface IPreparedPdfThumbnail {
    canvas: HTMLCanvasElement;
    context: CanvasRenderingContext2D;
    viewport: ReturnType<IPdfPage['getViewport']>;
    stopContextWatch: () => void;
    isInitiallyLost: boolean;
}

/**
 * A thumbnail is one raster request on the viewer's scheduler, so it queues
 * behind the pages on screen. It draws the annotations the page shows,
 * leaves out deleted annotations and follows the rotation the page geometry
 * presents, which a rotation preview changes before the rewritten file exists.
 */
export async function renderPdfDocumentThumbnail(options: {
    scheduler: IPdfPageRasterScheduler;
    paintPage?: TPdfPagePainter;
    getCommittedRender?: IUsePdfPageRendererOptions['getCommittedRender'];
    /** The view's own thumbnail source on the scheduler its linked views share. */
    sourceId: string;
    request: IDocumentPageRenderRequest;
    surfaceBudget: IWorkspaceSurfaceBudgetController;
    rotation: number | undefined;
    hiddenAnnotationIds: ReadonlySet<string>;
}): Promise<IDocumentRenderLease> {
    const { scheduler, sourceId, request } = options;
    const pageNumber = requirePageNumber(request.pageNumber);
    let lease: IDocumentRenderLease | null = null;
    let priority = request.priority;
    let invalidate: (() => void) | undefined;
    let budgetLease: ReturnType<IWorkspaceSurfaceBudgetController['reserve']> | null = null;
    let stopVisibilityWatch: (() => void) | null = null;
    let cancelled = false;
    const clearVisibilityWatch = () => {
        stopVisibilityWatch?.();
        stopVisibilityWatch = null;
    };
    const watchVisibilityForInvalidation = () => {
        if (typeof document === 'undefined' || stopVisibilityWatch) {
            return;
        }
        const onVisible = () => {
            if (document.visibilityState !== 'hidden') {
                clearVisibilityWatch();
                invalidate?.();
            }
        };
        document.addEventListener('visibilitychange', onVisible);
        stopVisibilityWatch = () => document.removeEventListener('visibilitychange', onVisible);
    };
    const notifyInvalidatedWhenVisible = (canvas: HTMLCanvasElement) => {
        if (!invalidate) {
            return;
        }
        if (typeof document !== 'undefined' && document.visibilityState === 'hidden') {
            watchVisibilityForInvalidation();
            return;
        }
        if (!isNativeCanvas2dContextLost(canvas)) {
            invalidate();
        } else {
            watchVisibilityForInvalidation();
        }
    };
    const cancel = () => {
        if (cancelled) {
            return;
        }
        cancelled = true;
        scheduler.invalidate({
            pages: [pageNumber],
            reason: 'thumbnail-demand-cancelled',
            sourceId,
        });
    };
    request.signal.addEventListener('abort', cancel, { once: true });
    try {
        const outcome = await scheduler.request<IPreparedPdfThumbnail>({
            sourceId,
            demand: {
                pageNumber,
                renderKey: `${String(pageNumber)}:${String(request.widthPx)}`,
                lane: 'thumbnail-visible',
                ordinal: 0,
                estimatedPixels: request.widthPx * request.widthPx * 2,
                retention: 'transient-render',
                documentFence: scheduler.documentFence,
                consumerGeneration: 0,
            },
            target: {
                id: sourceId,
                prepare(_demand, page) {
                    const rotation = options.rotation === undefined ? {} : { rotation: options.rotation };
                    const baseViewport = page.getViewport({
                        scale: 1,
                        ...rotation,
                    });
                    const requestedScale = request.widthPx / Math.max(1, baseViewport.width);
                    const dimensions = resolveBoundedRasterDimensions({
                        width: baseViewport.width * requestedScale,
                        height: baseViewport.height * requestedScale,
                        maxPixels: PDF_THUMBNAIL_MAX_PIXELS,
                    });
                    const canvas = window.document.createElement('canvas');
                    canvas.width = dimensions.width;
                    canvas.height = dimensions.height;
                    const context = canvas.getContext('2d');
                    if (!context) {
                        canvas.width = 0;
                        canvas.height = 0;
                        return Promise.resolve(null);
                    }
                    const isInitiallyLost = isNativeCanvas2dContextLost(canvas);
                    const stopContextWatch = watchCanvasContextLoss(canvas, (state) => {
                        if (!lease) {
                            return;
                        }
                        if (state === 'restored' || (typeof document !== 'undefined' && document.visibilityState === 'hidden')) {
                            notifyInvalidatedWhenVisible(canvas);
                        }
                    });
                    return Promise.resolve({
                        canvas,
                        context,
                        stopContextWatch,
                        isInitiallyLost,
                        viewport: page.getViewport({
                            scale: requestedScale * dimensions.scale,
                            ...rotation,
                        }),
                    });
                },
                start(prepared, page) {
                    if (prepared.isInitiallyLost || isCanvasContextLost(prepared.canvas)) {
                        return {
                            cancel() {},
                            promise: Promise.resolve(),
                        };
                    }
                    // Replaying an entire drawing for a small thumbnail can
                    // take seconds. Only copy a current, annotation-free base
                    // raster, and keep the thumbnail's own lease and budget.
                    const source = page.largeContentSpan && page.hasAnnotations === false ? options.getCommittedRender?.(pageNumber) : null;
                    if (
                        source &&
                        source.viewport.rotation === prepared.viewport.rotation &&
                        !source.annotationInput?.nativeAnnotationAppearance &&
                        source.annotationOutput?.ownCanvases.length === 0 &&
                        source.canvas.width >= prepared.canvas.width &&
                        source.canvas.height >= prepared.canvas.height
                    ) {
                        prepared.context.imageSmoothingQuality = 'high';
                        prepared.context.drawImage(source.canvas, 0, 0, prepared.canvas.width, prepared.canvas.height);
                        return {
                            cancel() {},
                            promise: Promise.resolve(),
                        };
                    }
                    const hiddenAnnotationIds = toPdfHiddenAnnotationIds(options.hiddenAnnotationIds);
                    const renderOptions = {
                        annotationMode: AnnotationMode.ENABLE_STORAGE,
                        canvas: prepared.canvas,
                        canvasContext: prepared.context,
                        viewport: prepared.viewport,
                        ...(hiddenAnnotationIds ? { hiddenAnnotationIds } : {}),
                    };
                    return options.paintPage?.(page, renderOptions) ?? page.render(renderOptions);
                },
                commit(prepared) {
                    const { canvas, stopContextWatch } = prepared;
                    lease = {
                        widthPx: canvas.width,
                        heightPx: canvas.height,
                        bytes: canvas.width * canvas.height * 4,
                        surface: canvas,
                        onInvalidated(listener) {
                            invalidate = listener;
                            if (isCanvasContextLost(canvas)) {
                                if (typeof document !== 'undefined' && document.visibilityState === 'hidden') {
                                    notifyInvalidatedWhenVisible(canvas);
                                } else if (!isNativeCanvas2dContextLost(canvas)) {
                                    queueMicrotask(() => notifyInvalidatedWhenVisible(canvas));
                                } else {
                                    watchVisibilityForInvalidation();
                                }
                            }
                            return () => {
                                invalidate = undefined;
                            };
                        },
                        setPriority(nextPriority) {
                            priority = nextPriority;
                            budgetLease?.setPriority?.(nextPriority === 'visible' ? 100 : nextPriority === 'thumbnail' ? 20 : 0);
                        },
                        release() {
                            stopContextWatch();
                            clearVisibilityWatch();
                            invalidate = undefined;
                            budgetLease?.release();
                            canvas.width = 0;
                            canvas.height = 0;
                        },
                    };
                    return true;
                },
                discard(prepared) {
                    prepared.stopContextWatch();
                    prepared.canvas.width = 0;
                    prepared.canvas.height = 0;
                },
                release() {},
            },
        });
        if (outcome.status === 'failed') {
            throw outcome.error;
        }
        if (outcome.status !== 'committed' || !lease) {
            throw new DOMException('Thumbnail render was cancelled', 'AbortError');
        }
        // Transfer the temporary raster reservation to the rail's retained
        // lease before publication. Keeping a scheduler resident as well would
        // duplicate ownership; releasing an old canvas must not invalidate a
        // newer request for the same page.
        cancel();
        const reservation = {
            scopeId: 'pdf-thumbnails',
            category: 'pdf-thumbnail-canvas',
            bytes: (lease as IDocumentRenderLease).bytes,
            priority: priority === 'visible' ? 100 : 20,
            canEvict: () => priority !== 'visible',
            evict: () => {
                invalidate?.();
                lease?.release();
            },
        } as const;
        budgetLease = priority === 'visible' ? options.surfaceBudget.reserve(reservation) : options.surfaceBudget.tryReserve(reservation);
        if (!budgetLease) {
            (lease as IDocumentRenderLease).release();
            throw new RangeError('PDF thumbnail exceeds the available workspace surface budget');
        }
        return lease;
    } finally {
        request.signal.removeEventListener('abort', cancel);
        cancel();
    }
}
