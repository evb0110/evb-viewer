import type { TPdfPagePainter } from '@app/modules/pdf-viewer/runtime/rendering/createPdfPagePainter';
import type { IPdfPage, IPdfRenderTask, TPdfPageRenderOptions } from '@app/types/pdfDocument';
import type {
    ICancelableRenderTask,
    IPdfAnnotationRenderInput,
    IPdfLayerRenderResult,
} from '@app/modules/pdf-viewer/runtime/rendering/pdfRendererTypes';
import { DEFAULT_MAX_RASTER_DIMENSION, resolveBoundedRasterDimensions } from '@app/modules/document-viewer/public';
import { RGBA_BYTES_PER_PIXEL } from '@app/modules/document-viewer/public/memoryBudget';
import { requirePageNumber } from '@contracts/pageNumbers';
import type { TPdfPageRenderContentIntent } from '@app/modules/pdf-viewer/engine/pdf-page-render-pipeline/bindPdfOpenSurfaceRenderContext';
import type { MaybeRefOrGetter } from 'vue';
import { AnnotationMode } from '@app/types/pdfDocument';
import { toPdfHiddenAnnotationIds } from '@app/modules/pdf-viewer/engine/toPdfHiddenAnnotationIds';
import { formatCompactPdfAnnotationRef } from '@app/utils/pdfAnnotationRefs';
import { resolvePdfPageRenderTimeoutMs } from '@app/constants/timeouts';
import { withPageStageTimeout } from '@app/modules/pdf-viewer/engine/pdf-page-render-timeout/withPageStageTimeout';
import type { IPageRenderStallPayload } from '@app/modules/pdf-viewer/engine/pdf-page-render-timeout/pdfPageRenderTimeoutTypes';
import {
    PDF_PAGE_SCALE_CSS_VARS,
    resolvePdfPagePixelGrid,
    resolvePdfRegionPixelDimensions,
} from '@app/modules/pdf-viewer/engine/pdf-page-scale/pdfPageScale';
import type { TPdfPageOperationSettlementCapture } from '@app/modules/pdf-viewer/engine/pdf-page-render-coordinator/coordinatedPdfPageRender';
import { isAbortError } from '@contracts/isAbortError';
import type { TPdfViewRotation } from '@contracts/shared';
import { resolvePdfPageViewportRotation } from '@app/utils/pdfViewRotation';

const lostCanvases = new WeakSet<HTMLCanvasElement>();
const canvasContextWatchers = new WeakMap<HTMLCanvasElement, () => void>();
const awaitingContextRestore = new WeakSet<HTMLCanvasElement>();
// A second full paint of a complex sheet would leave the reader waiting at
// every zoom. Time only the paint, excluding the scheduler queue and setup.
const SLOW_PAGE_PAINT_MS = 500;
// A saved high zoom can otherwise allocate a 256 MiB backdrop before the
// first paint. Only the backdrop is bounded here. Detail keeps its own grant.
export const LARGE_CONTENT_BACKDROP_PIXELS = 2 ** 24;

export function isNativeCanvas2dContextLost(canvas: HTMLCanvasElement) {
    const context = canvas.getContext('2d');
    return typeof context?.isContextLost === 'function' && context.isContextLost();
}

export function isCanvasContextLost(canvas: HTMLCanvasElement) {
    return lostCanvases.has(canvas) || isNativeCanvas2dContextLost(canvas);
}

/** Shrink a current, unannotated whole drawing into an independently budgeted surface. */
export function tryDownsamplePdfDrawing(
    page: IPdfPage,
    source: IPdfLayerRenderResult | null | undefined,
    target: TPdfPageRenderOptions,
): IPdfRenderTask | null {
    const { canvas } = target;
    if (
        !source ||
        !canvas ||
        !page.largeContentSpan ||
        page.hasAnnotations !== false ||
        source.viewport.rotation !== target.viewport.rotation ||
        target.nativeAnnotationAppearance ||
        source.annotationInput?.nativeAnnotationAppearance ||
        source.annotationInput?.semanticInputs.length ||
        source.annotationInput?.nativeTextBoxInputs?.length ||
        source.annotationOutput?.ownCanvases.length !== 0 ||
        source.canvas.width < canvas.width ||
        source.canvas.height < canvas.height ||
        isCanvasContextLost(source.canvas)
    ) {
        return null;
    }
    const context = target.canvasContext ?? canvas.getContext('2d', { alpha: false });
    if (!context) {
        return null;
    }
    context.imageSmoothingQuality = 'high';
    context.drawImage(source.canvas, 0, 0, canvas.width, canvas.height);
    return { cancel() {}, promise: Promise.resolve() };
}

/**
 * Tracks 2D canvas context loss and restoration. A browser that restores a lost
 * 2D context clears its backing store to transparent pixels and resets
 * `isContextLost()` to `false`, so once either event fires the canvas stays
 * marked lost for its lifetime.
 */
export function watchCanvasContextLoss(canvas: HTMLCanvasElement, onLost?: (state: 'lost' | 'restored') => void) {
    if (typeof canvas.addEventListener !== 'function' || typeof canvas.removeEventListener !== 'function') {
        return () => {};
    }
    const handleContextLost = () => {
        lostCanvases.add(canvas);
        onLost?.(isNativeCanvas2dContextLost(canvas) ? 'lost' : 'restored');
    };
    const handleContextRestored = () => {
        lostCanvases.add(canvas);
        onLost?.('restored');
    };
    canvas.addEventListener('contextlost', handleContextLost);
    canvas.addEventListener('contextrestored', handleContextRestored);
    return () => {
        canvas.removeEventListener('contextlost', handleContextLost);
        canvas.removeEventListener('contextrestored', handleContextRestored);
    };
}

/**
 * Keeps a lost canvas at a minimal non-empty 1x1 size while awaiting
 * `contextrestored` so Chromium's resource-provider restoration can succeed
 * instead of stalling on a 0x0 canvas, then zeroes detached canvases on dispose.
 */
export function watchCanvasContextRestore(canvas: HTMLCanvasElement, onRestored: () => void) {
    awaitingContextRestore.add(canvas);
    let active = true;
    const stop = watchCanvasContextLoss(canvas, (state) => {
        if (active && state === 'restored') {
            onRestored();
        }
    });
    return () => {
        if (!active) {
            return;
        }
        active = false;
        stop();
        awaitingContextRestore.delete(canvas);
        if (!canvas.isConnected) {
            canvas.width = 0;
            canvas.height = 0;
        }
    };
}

interface ICanvasRenderResult extends IPdfLayerRenderResult {
    additionalResourceBytes: number;
    paintsAnnotations: boolean;
    requestedPixels: number;
    grantedPixels: number;
    pixelScaleFactor: number;
    wasClamped: boolean;
    surfaceReservation?: { release: () => void } | undefined;
}

interface IPreparedCanvasRender extends ICanvasRenderResult {
    startRender: () => ICancelableRenderTask;
}

/** A part of the displayed page box, each edge a fraction of its width or height. */
export interface IPdfPageRegion {
    x0: number;
    y0: number;
    x1: number;
    y1: number;
}

interface IRenderCanvasOptions {
    /**
     * Paints only this part of the page, repeating the annotation state of the
     * committed whole-page raster it lies on.
     */
    region?:
        | {
              area: IPdfPageRegion;
              base: IPdfLayerRenderResult;
          }
        | undefined;
    annotationInput?: IPdfAnnotationRenderInput | (() => Promise<IPdfAnnotationRenderInput>);
    /** The committed raster, checked by the session for content and zoom-dependent annotations. */
    reuseCanvasOf?: IPdfLayerRenderResult | undefined;
    downsampleCanvasOf?: IPdfLayerRenderResult | undefined;
    maxCanvasPixels?: number;
    maxCanvasDimension?: number;
    sourceMaxPixels?: number;
    /** Optional post-annotation pixel cap so base + native appearance copies stay inside one bounded replacement grant. */
    resolvePostAnnotationMaxCanvasPixels?: (() => number | undefined) | undefined;
    hiddenAnnotationIds?: MaybeRefOrGetter<ReadonlySet<string>>;
    onRenderStall?: (payload: IPageRenderStallPayload) => void;
    contentIntent?: TPdfPageRenderContentIntent;
    reserveSurface?: ((bytes: number) => { release: () => void } | null) | undefined;
    onContextLost?: ((canvas: HTMLCanvasElement) => void) | undefined;
    pageRenderCoordination?: {
        owner: string;
        priority: number;
        signal?: AbortSignal | undefined;
        shouldStart?: (() => boolean) | undefined;
        shouldContinue?: (() => boolean) | undefined;
        captureSettlement?: TPdfPageOperationSettlementCapture | undefined;
        reserveAppearanceBytes?: ((bytes: number) => void) | undefined;
    };
}

interface ICanvasPixelSize {
    pixelWidth: number;
    pixelHeight: number;
    requestedPixels: number;
    grantedPixels: number;
    pixelScaleFactor: number;
    wasClamped: boolean;
}

export const usePdfCanvasRenderer = (deps: {
    paintPage?: TPdfPagePainter;
    outputScale: MaybeRefOrGetter<number>;
    viewRotation?: MaybeRefOrGetter<TPdfViewRotation>;
    defaultMaxCanvasPixels?: number | undefined;
    defaultMaxCanvasDimension?: number | undefined;
    prepareAnnotations?: (
        page: IPdfPage,
        coordination: IRenderCanvasOptions['pageRenderCoordination'],
    ) => Promise<IPdfAnnotationRenderInput | undefined>;
}) => {
    const { outputScale, viewRotation, defaultMaxCanvasPixels, defaultMaxCanvasDimension } = deps;
    const effectiveViewRotation = viewRotation ?? (() => 0);

    function getOutputScale() {
        const value = toValue(outputScale);
        return typeof value === 'number' && Number.isFinite(value) && value > 0 ? value : 1;
    }

    function cleanupCanvas(canvas: HTMLCanvasElement) {
        canvasContextWatchers.get(canvas)?.();
        canvasContextWatchers.delete(canvas);
        if (awaitingContextRestore.has(canvas)) {
            canvas.width = 1;
            canvas.height = 1;
        } else {
            canvas.width = 0;
            canvas.height = 0;
        }
        canvas.remove();
    }

    function cleanupCanvasRenderResult(
        renderResult: Pick<ICanvasRenderResult, 'canvas' | 'annotationCanvasMap' | 'annotationOutput' | 'surfaceReservation'>,
    ) {
        renderResult.surfaceReservation?.release();
        const canvases = new Set(
            [
                ...(renderResult.annotationCanvasMap?.values() ?? []),
                ...(renderResult.annotationOutput?.ownCanvases.map(([, canvas]) => canvas) ?? []),
            ].flat(),
        );
        canvases.add(renderResult.canvas);
        canvases.forEach(cleanupCanvas);
        renderResult.annotationCanvasMap?.clear();
    }

    function isValidViewportSize(width: number, height: number) {
        return Number.isFinite(width) && Number.isFinite(height) && width > 0 && height > 0;
    }

    function normalizeMaxCanvasPixels(value: number | undefined) {
        return typeof value === 'number' && Number.isFinite(value) && value > 0 ? Math.max(1, Math.round(value)) : null;
    }

    function getMaxCanvasPixels(options?: IRenderCanvasOptions) {
        const renderMaxPixels = normalizeMaxCanvasPixels(options?.maxCanvasPixels) ?? normalizeMaxCanvasPixels(defaultMaxCanvasPixels);
        const sourceMaxPixels = normalizeMaxCanvasPixels(options?.sourceMaxPixels);
        if (sourceMaxPixels === null) {
            return renderMaxPixels;
        }
        return renderMaxPixels === null ? sourceMaxPixels : Math.min(renderMaxPixels, sourceMaxPixels);
    }

    function getMaxCanvasDimension(options?: IRenderCanvasOptions) {
        return normalizeMaxCanvasPixels(options?.maxCanvasDimension) ?? normalizeMaxCanvasPixels(defaultMaxCanvasDimension);
    }

    function calculateCanvasPixelSize(
        rawCssWidth: number,
        rawCssHeight: number,
        options?: IRenderCanvasOptions,
        region?: IPdfPageRegion,
    ): ICanvasPixelSize {
        const currentOutputScale = getOutputScale();
        const maxCanvasPixels = getMaxCanvasPixels(options);
        const maxCanvasDimension = getMaxCanvasDimension(options);
        const maxPixels = maxCanvasPixels ?? Number.POSITIVE_INFINITY;
        const maxDimension = maxCanvasDimension ?? DEFAULT_MAX_RASTER_DIMENSION;
        const pageGrid = resolvePdfPagePixelGrid(rawCssWidth, rawCssHeight, currentOutputScale);
        const regionPixels = region ? resolvePdfRegionPixelDimensions(pageGrid, region) : null;
        const targetWidth = regionPixels ? regionPixels.pixelWidth : pageGrid.pixelWidth;
        const targetHeight = regionPixels ? regionPixels.pixelHeight : pageGrid.pixelHeight;
        const targetPixels = targetWidth * targetHeight;
        if (
            Number.isFinite(targetWidth) &&
            Number.isFinite(targetHeight) &&
            Number.isFinite(targetPixels) &&
            targetPixels <= maxPixels &&
            targetWidth <= maxDimension &&
            targetHeight <= maxDimension
        ) {
            return {
                pixelWidth: targetWidth,
                pixelHeight: targetHeight,
                requestedPixels: targetPixels,
                grantedPixels: targetPixels,
                pixelScaleFactor: 1,
                wasClamped: false,
            };
        }
        const clampInputWidth = regionPixels ? regionPixels.pixelWidth : rawCssWidth * currentOutputScale;
        const clampInputHeight = regionPixels ? regionPixels.pixelHeight : rawCssHeight * currentOutputScale;
        const dimensions = resolveBoundedRasterDimensions({
            width: clampInputWidth,
            height: clampInputHeight,
            maxPixels,
            ...(maxCanvasDimension === null ? {} : { maxDimension: maxCanvasDimension }),
        });
        return {
            pixelWidth: dimensions.width,
            pixelHeight: dimensions.height,
            requestedPixels: dimensions.requestedPixels,
            grantedPixels: dimensions.pixels,
            pixelScaleFactor: dimensions.scale,
            wasClamped: dimensions.wasClamped,
        };
    }

    function estimateRequestedPixels(cssWidth: number, cssHeight: number) {
        return calculateCanvasPixelSize(cssWidth, cssHeight).requestedPixels;
    }

    function setupCanvas(canvas: HTMLCanvasElement, pixelSize: ICanvasPixelSize, region: IPdfPageRegion | undefined) {
        canvas.width = pixelSize.pixelWidth;
        canvas.height = pixelSize.pixelHeight;
        if (region) {
            // Percentages of the page box keep the region on its page content
            // while a zoom stretches the page before the next raster.
            canvas.style.left = `${String(region.x0 * 100)}%`;
            canvas.style.top = `${String(region.y0 * 100)}%`;
            canvas.style.width = `${String((region.x1 - region.x0) * 100)}%`;
            canvas.style.height = `${String((region.y1 - region.y0) * 100)}%`;
            canvas.setAttribute('aria-hidden', 'true');
            return;
        }
        canvas.style.display = 'block';
        canvas.style.margin = '0';
    }

    function createTrackedAnnotationCanvasMap() {
        const map = new Map<string, HTMLCanvasElement>();
        const originalSet = map.set.bind(map);
        map.set = (key, value) => {
            for (const canvas of [value].flat()) {
                if (!canvasContextWatchers.has(canvas)) {
                    canvasContextWatchers.set(canvas, watchCanvasContextLoss(canvas));
                }
            }
            return originalSet(key, value);
        };
        return map;
    }

    async function createAnnotationRenderOptions(pdfPage: IPdfPage, options?: IRenderCanvasOptions) {
        if (options?.region) {
            const { annotationInput, annotationOutput } = options.region.base;
            // Annotations the whole-page raster drew into the annotation
            // layer's own canvases are already on screen above the region.
            const excludedIds = new Set([
                ...(annotationInput?.excludedIds ?? toValue(options.hiddenAnnotationIds) ?? []),
                ...(annotationOutput?.ownCanvases.map(([id]) => id) ?? []),
            ]);
            return {
                annotationInput,
                annotationCanvasMap: null,
                annotationMode: AnnotationMode.ENABLE,
                hiddenAnnotationIds: toPdfHiddenAnnotationIds(excludedIds),
            };
        }
        const input = await (typeof options?.annotationInput === 'function'
            ? options.annotationInput()
            : (options?.annotationInput ?? deps.prepareAnnotations?.(pdfPage, options?.pageRenderCoordination)));
        const hiddenAnnotationIds = toPdfHiddenAnnotationIds(input?.excludedIds ?? toValue(options?.hiddenAnnotationIds));
        return {
            annotationInput: input
                ? Object.freeze({
                      ...input,
                      excludedIds: hiddenAnnotationIds ?? new Set<string>(),
                  })
                : undefined,
            annotationCanvasMap:
                input?.nativeTextBoxInputs?.length ||
                options?.contentIntent === 'canvas-only-buffer' ||
                options?.contentIntent === 'canvas-only-refine' ||
                input?.original?.entities.some(
                    (original) =>
                        original.kind === 'text-box' &&
                        original.pageIndex + 1 === pdfPage.pageNumber &&
                        input.semanticInputs.some(
                            (entity) => entity.ref === formatCompactPdfAnnotationRef(original) && !hiddenAnnotationIds?.has(entity.ref),
                        ),
                )
                    ? null
                    : createTrackedAnnotationCanvasMap(),
            annotationMode: AnnotationMode.ENABLE,
            hiddenAnnotationIds,
        };
    }

    function shouldContinueCanvasPreparation(options?: IRenderCanvasOptions) {
        const coordination = options?.pageRenderCoordination;
        return coordination?.signal?.aborted !== true && coordination?.shouldContinue?.() !== false;
    }

    async function prepareCanvasRender(
        pdfPage: IPdfPage,
        scale: number,
        options?: IRenderCanvasOptions,
    ): Promise<IPreparedCanvasRender | null> {
        const viewport = pdfPage.getViewport({
            scale,
            rotation: resolvePdfPageViewportRotation(pdfPage.rotate, toValue(effectiveViewRotation)),
        });
        const userUnit = viewport.userUnit ?? 1;
        const rawDims = viewport.rawDims as {
            pageWidth: number;
            pageHeight: number;
        };

        const region = options?.region?.area;
        const rawRegionWidth = viewport.width * (region ? region.x1 - region.x0 : 1);
        const rawRegionHeight = viewport.height * (region ? region.y1 - region.y0 : 1);
        if (!isValidViewportSize(viewport.width, viewport.height) || !isValidViewportSize(rawRegionWidth, rawRegionHeight)) {
            throw new RangeError(`PDF page ${pdfPage.pageNumber} has invalid viewport size ${rawRegionWidth}x${rawRegionHeight}`);
        }

        const largeBackdrop = pdfPage.largeContentSpan === true && !region && !options?.sourceMaxPixels;
        const pixelOptions = largeBackdrop
            ? { ...options, maxCanvasPixels: Math.min(LARGE_CONTENT_BACKDROP_PIXELS, getMaxCanvasPixels(options) ?? Infinity) }
            : options;
        let pixelSize = calculateCanvasPixelSize(viewport.width, viewport.height, pixelOptions, region);
        let canvasScale = {
            scaleX: pixelSize.pixelWidth / rawRegionWidth,
            scaleY: pixelSize.pixelHeight / rawRegionHeight,
        };
        if (
            !Number.isFinite(canvasScale.scaleX) ||
            !Number.isFinite(canvasScale.scaleY) ||
            canvasScale.scaleX <= 0 ||
            canvasScale.scaleY <= 0
        ) {
            throw new RangeError(`PDF page ${pdfPage.pageNumber} has invalid canvas scale ${canvasScale.scaleX}x${canvasScale.scaleY}`);
        }

        if (!shouldContinueCanvasPreparation(options)) {
            return null;
        }
        // Equal clamped sizes paint the same pixels at any zoom. A slow page
        // can also keep its original backdrop and sharpen just the region in
        // view. Charge the actual canvas and respect a tighter replacement cap.
        const reusable = options?.reuseCanvasOf;
        if (
            reusable &&
            !region &&
            !options.reserveSurface &&
            !isCanvasContextLost(reusable.canvas) &&
            !reusable.annotationOutput?.ownCanvases.some(([, annotationCanvas]) => isCanvasContextLost(annotationCanvas)) &&
            reusable.userUnit === userUnit &&
            reusable.rawDims.pageWidth === rawDims.pageWidth &&
            reusable.rawDims.pageHeight === rawDims.pageHeight &&
            ((pixelSize.wasClamped && reusable.canvas.width === pixelSize.pixelWidth && reusable.canvas.height === pixelSize.pixelHeight) ||
                (reusable.preferDetail &&
                    reusable.canvas.width > 0 &&
                    reusable.canvas.height > 0 &&
                    reusable.canvas.width * reusable.canvas.height <= (getMaxCanvasPixels(pixelOptions) ?? Infinity) &&
                    Math.max(reusable.canvas.width, reusable.canvas.height) <=
                        (getMaxCanvasDimension(options) ?? DEFAULT_MAX_RASTER_DIMENSION)))
        ) {
            const { width, height } = reusable.canvas;
            const grid = resolvePdfPagePixelGrid(viewport.width, viewport.height, getOutputScale());
            const density = Math.min(1, width / grid.pixelWidth, height / grid.pixelHeight);
            const reused: IPreparedCanvasRender = {
                canvas: reusable.canvas,
                preferDetail: reusable.preferDetail,
                hasNoZoomAnnotations: reusable.hasNoZoomAnnotations,
                viewport,
                annotationCanvasMap: reusable.annotationCanvasMap,
                annotationInput: reusable.annotationInput,
                annotationOutput: reusable.annotationOutput,
                additionalResourceBytes: 0,
                paintsAnnotations: true,
                scaleX: width / rawRegionWidth,
                scaleY: height / rawRegionHeight,
                rawDims,
                requestedPixels: pixelSize.requestedPixels,
                grantedPixels: width * height,
                pixelScaleFactor: density,
                wasClamped: density < 1,
                userUnit,
                totalScaleFactor: scale * userUnit,
                startRender: () => ({
                    cancel() {},
                    promise: Promise.resolve(),
                }),
            };
            return reused;
        }
        const annotationOptions = await withPageStageTimeout(
            createAnnotationRenderOptions(pdfPage, options),
            {
                pageNumber: requirePageNumber(pdfPage.pageNumber),
                stage: 'canvas-prepare',
                timeoutMs: resolvePdfPageRenderTimeoutMs(),
            },
            () => shouldContinueCanvasPreparation(options),
            undefined,
            options?.onRenderStall,
            undefined,
            options?.pageRenderCoordination?.signal,
        ).catch((error: unknown) => {
            if (isAbortError(error)) {
                return null;
            }
            throw error;
        });
        if (!annotationOptions) {
            return null;
        }
        if (!shouldContinueCanvasPreparation(options)) {
            return null;
        }
        const postAnnotationMaxPixels = options?.resolvePostAnnotationMaxCanvasPixels?.();
        if (
            typeof postAnnotationMaxPixels === 'number' &&
            Number.isFinite(postAnnotationMaxPixels) &&
            postAnnotationMaxPixels > 0 &&
            postAnnotationMaxPixels < pixelSize.grantedPixels
        ) {
            pixelSize = calculateCanvasPixelSize(
                viewport.width,
                viewport.height,
                {
                    ...options,
                    maxCanvasPixels: postAnnotationMaxPixels,
                },
                region,
            );
            canvasScale = {
                scaleX: pixelSize.pixelWidth / rawRegionWidth,
                scaleY: pixelSize.pixelHeight / rawRegionHeight,
            };
        }
        const surfaceReservation = options?.reserveSurface?.(pixelSize.grantedPixels * RGBA_BYTES_PER_PIXEL);
        if (options?.reserveSurface && !surfaceReservation) {
            throw new RangeError(`PDF page ${pdfPage.pageNumber} canvas exceeds the available workspace surface budget`);
        }
        const canvas = document.createElement('canvas');
        // Context attributes are fixed on first acquisition. Let the page
        // painter choose them once it has the display list.
        const context = deps.paintPage ? undefined : canvas.getContext('2d', { alpha: false });
        if (context === null) {
            surfaceReservation?.release();
            throw new Error(`PDF page ${pdfPage.pageNumber} has no 2D context`);
        }
        if (context?.isContextLost?.()) {
            lostCanvases.add(canvas);
            surfaceReservation?.release();
            options?.onContextLost?.(canvas);
            if (awaitingContextRestore.has(canvas)) {
                canvas.width = 1;
                canvas.height = 1;
            } else {
                canvas.width = 0;
                canvas.height = 0;
            }
            return null;
        }
        canvasContextWatchers.set(canvas, watchCanvasContextLoss(canvas));
        try {
            setupCanvas(canvas, pixelSize, region);
        } catch (error) {
            cleanupCanvas(canvas);
            surfaceReservation?.release();
            throw error;
        }

        const renderContext = {
            canvasContext: context,
            canvas,
            transform:
                canvasScale.scaleX !== 1 || canvasScale.scaleY !== 1 || region
                    ? [
                          canvasScale.scaleX,
                          0,
                          0,
                          canvasScale.scaleY,
                          region ? -region.x0 * viewport.width * canvasScale.scaleX : 0,
                          region ? -region.y0 * viewport.height * canvasScale.scaleY : 0,
                      ]
                    : undefined,
            viewport,
            annotationMode: annotationOptions.annotationMode,
            nativeAnnotationAppearance: annotationOptions.annotationInput?.nativeAnnotationAppearance,
            ...(annotationOptions.annotationCanvasMap ? { annotationCanvasMap: annotationOptions.annotationCanvasMap } : {}),
            ...(annotationOptions.hiddenAnnotationIds ? { hiddenAnnotationIds: annotationOptions.hiddenAnnotationIds } : {}),
        };

        const result: IPreparedCanvasRender = {
            canvas,
            preferDetail: largeBackdrop,
            viewport,
            annotationCanvasMap: annotationOptions.annotationCanvasMap,
            annotationInput: annotationOptions.annotationInput,
            // Captured input, encoded request and worker transfer buffers.
            additionalResourceBytes:
                3 *
                (() => {
                    const pdf = annotationOptions.annotationInput?.nativeAnnotationAppearance?.pdf;
                    return pdf instanceof Uint8Array ? pdf.byteLength : (pdf?.reduce((bytes, child) => bytes + child.byteLength, 0) ?? 0);
                })(),
            paintsAnnotations: true,
            scaleX: canvasScale.scaleX,
            scaleY: canvasScale.scaleY,
            rawDims,
            requestedPixels: pixelSize.requestedPixels,
            grantedPixels: pixelSize.grantedPixels,
            pixelScaleFactor: pixelSize.pixelScaleFactor,
            wasClamped: pixelSize.wasClamped,
            userUnit,
            totalScaleFactor: scale * userUnit,
            surfaceReservation: surfaceReservation ?? undefined,
            startRender() {
                const startedAt = performance.now();
                const task =
                    (largeBackdrop ? tryDownsamplePdfDrawing(pdfPage, options?.downsampleCanvasOf, renderContext) : null) ??
                    deps.paintPage?.(pdfPage, renderContext, annotationOptions.annotationInput) ??
                    pdfPage.render(renderContext);
                return {
                    cancel: () => task.cancel(),
                    get onContinue() {
                        return task.onContinue;
                    },
                    set onContinue(value) {
                        task.onContinue = value;
                    },
                    promise: task.promise.then(() => {
                        if (!region && !options?.sourceMaxPixels && performance.now() - startedAt >= SLOW_PAGE_PAINT_MS) {
                            result.preferDetail = true;
                        }
                        result.annotationOutput = Object.freeze({
                            annotationMode: annotationOptions.annotationMode,
                            requestedSeparateCanvas: annotationOptions.annotationCanvasMap !== null,
                            separateAnnots: task.separateAnnots,
                            ownCanvases: Object.freeze(
                                [...(annotationOptions.annotationCanvasMap?.entries() ?? [])].flatMap(([id, canvases]) =>
                                    [canvases].flat().map((canvas) => Object.freeze([id, canvas] as const)),
                                ),
                            ),
                        });
                    }),
                };
            },
        };
        return result;
    }

    async function renderCanvas(pdfPage: IPdfPage, scale: number, options?: IRenderCanvasOptions): Promise<ICanvasRenderResult | null> {
        const preparedRender = await prepareCanvasRender(pdfPage, scale, options);
        if (!preparedRender) {
            return null;
        }

        const renderTask = preparedRender.startRender();
        try {
            await renderTask.promise;
            return preparedRender;
        } catch (error) {
            cleanupCanvasRenderResult(preparedRender);
            throw error;
        }
    }

    function applyContainerUserUnit(container: HTMLElement, userUnit: number) {
        // The layout owner writes width, height, and mutable scale for every
        // mounted page synchronously. The renderer contributes only immutable
        // PDF metadata discovered from the concrete page proxy.
        container.style.setProperty(PDF_PAGE_SCALE_CSS_VARS.userUnit, String(userUnit));
    }

    function mountCanvas(canvasHost: HTMLElement, canvas: HTMLCanvasElement, previousCanvas?: HTMLCanvasElement | null) {
        if (previousCanvas === canvas && canvas.parentElement === canvasHost) {
            return;
        }
        if (previousCanvas?.parentElement === canvasHost) {
            previousCanvas.replaceWith(canvas);
        } else {
            canvasHost.prepend(canvas);
        }
    }

    return {
        cleanupCanvas,
        cleanupCanvasRenderResult,
        estimateRequestedPixels,
        prepareCanvasRender,
        renderCanvas,
        applyContainerUserUnit,
        mountCanvas,
    };
};
