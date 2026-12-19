import type { Ref } from 'vue';
import type { TPageNumber } from '@contracts/pageNumbers';
import type { TPdfViewRotation } from '@contracts/shared';
import type {
    IPdfPageRasterScheduler,
    IPdfRasterDemand,
    IPdfRasterRenderTarget,
} from '@app/modules/pdf-viewer/engine/pdf-page-raster-scheduler/pdfPageRasterScheduler';
import {
    isCanvasContextLost,
    isNativeCanvas2dContextLost,
    watchCanvasContextLoss,
    watchCanvasContextRestore,
    type IPdfPageRegion,
    type usePdfCanvasRenderer,
} from '@app/modules/pdf-viewer/runtime/composables/pdf/usePdfCanvasRenderer';
import type { TPdfPageResources } from '@app/modules/pdf-viewer/runtime/rendering/pdfPageResources';
import { DEFAULT_MAX_RASTER_DIMENSION, resolveBoundedRasterDimensions } from '@app/modules/document-viewer/public';
import { resolvePdfPagePixelGrid, resolvePdfRegionPixelDimensions } from '@app/modules/pdf-viewer/engine/pdf-page-scale/pdfPageScale';
import type { IPdfLayerRenderResult } from '@app/modules/pdf-viewer/runtime/rendering/pdfRendererTypes';
import { coveredWindow, intersects, missingRegion, uncoveredRegions } from './pdfRasterCoverage';
import { logPdfRenderTrace } from '@app/utils/pdfRenderTrace';

const SCALE_RELATIVE_TOLERANCE = 0.000_1;
// A foreground pan draws at most four times the visible area.
const MAX_MARGIN_FRACTION = 0.5;
// A complex page is expensive even off screen. Keep a little overdraw for
// small pans while staying close to the cost of just the visible pixels.
const SLOW_PAGE_MARGIN_FRACTION = 1 / 12;
const MAX_REGIONS = 10;
// A detail raster is made only where it is clearly sharper than the page.
const MIN_DENSITY_GAIN = 1 / 0.9;
// Unclamped pages below 4 MP paint fast in a single whole-page pass; running a
// high-priority detail strip for an edge sliver would pre-empt primary pages
// and decode the page twice.
const DETAIL_FIRST_MIN_PAGE_PIXELS = 4 * 1024 * 1024;

type TCanvasRenderer = ReturnType<typeof usePdfCanvasRenderer>;
type TPreparedCanvas = NonNullable<Awaited<ReturnType<TCanvasRenderer['prepareCanvasRender']>>>;

interface IDetailContent {
    readonly document: unknown;
    readonly signature: string;
    readonly rotation: TPdfViewRotation;
}

const isSameContent = (left: IDetailContent, right: IDetailContent) =>
    left.document === right.document && left.signature === right.signature && left.rotation === right.rotation;

interface IDetailJob {
    readonly pageNumber: TPageNumber;
    readonly area: IPdfPageRegion;
    readonly scale: number;
    readonly outputScale: number;
    readonly revalidationVersion: number;
    readonly base: IPdfLayerRenderResult | undefined;
    readonly content: IDetailContent;
    readonly demand: IPdfRasterDemand;
    readonly strip: boolean;
    drawing?: boolean;
}

interface IShownDetail extends IDetailJob {
    readonly render: TPreparedCanvas;
    readonly unwatch: () => void;
    visible: boolean;
}

interface IPreparedDetail {
    job: IDetailJob;
    render: TPreparedCanvas;
}

// Chromium treats a scroll offset within about 0.1px of a range end as the
// end itself, where the coverage keyframes hide the layer.
const SCROLL_RANGE_SLACK = 0.25;

// A page edge can pass through the viewport without exposing any more
// paper. Keep endpoint scroll offsets inside the range, including zero.
function scrollRange(start: number, end: number, origin: number, size: number, viewport: number) {
    const from = start === 0 ? -1 : origin + start * size - SCROLL_RANGE_SLACK;
    const to = end === 1 ? 'calc(100% + 1px)' : `${origin + end * size - viewport + SCROLL_RANGE_SLACK}px`;
    return `${from}px ${to}`;
}

const UNGATED_SCROLL_RANGE = scrollRange(0, 1, 0, 0, 0);

/** Page-grid-aligned paint window, bounded by the useful density and the surface budget. */
export function resolvePdfDetailArea(input: {
    visible: IPdfPageRegion;
    pageWidth: number;
    pageHeight: number;
    outputScale: number;
    budgetPixels: number;
    maxDimension?: number | undefined;
    maxUsefulDensity?: number | undefined;
    baseDensity: number;
    preferDetail?: boolean | undefined;
    extendMargin?: boolean;
}): IPdfPageRegion | null {
    const { visible } = input;
    const pageGrid = resolvePdfPagePixelGrid(input.pageWidth, input.pageHeight, input.outputScale);
    const visibleWidthFraction = visible.x1 - visible.x0;
    const visibleHeightFraction = visible.y1 - visible.y0;
    const visibleDeviceWidth = Math.max(1, visibleWidthFraction * pageGrid.pixelWidth);
    const visibleDeviceHeight = Math.max(1, visibleHeightFraction * pageGrid.pixelHeight);
    const visiblePixels = visibleDeviceWidth * visibleDeviceHeight;
    const maxDimension =
        typeof input.maxDimension === 'number' && Number.isFinite(input.maxDimension) && input.maxDimension > 0
            ? input.maxDimension
            : DEFAULT_MAX_RASTER_DIMENSION;
    const headroom = Math.max(0, (Math.sqrt(input.budgetPixels / visiblePixels) - 1) / 2);
    const margin = input.preferDetail ? SLOW_PAGE_MARGIN_FRACTION : MAX_MARGIN_FRACTION;
    // At rest, use spare capacity on the shorter axis too. A wheel movement
    // travels the same distance in CSS pixels regardless of the page shape.
    const extent = input.extendMargin ? Math.max(visibleDeviceWidth, visibleDeviceHeight) : 0;
    const marginXLimit = Math.max(0, (maxDimension / visibleDeviceWidth - 1) / 2);
    const marginYLimit = Math.max(0, (maxDimension / visibleDeviceHeight - 1) / 2);
    const marginX = visibleWidthFraction * Math.min(headroom, marginXLimit, 1, margin * Math.max(1, extent / visibleDeviceWidth));
    const marginY = visibleHeightFraction * Math.min(headroom, marginYLimit, 1, margin * Math.max(1, extent / visibleDeviceHeight));
    const snapAxisToPixelGrid = (
        rawStart: number,
        rawEnd: number,
        visibleStart: number,
        visibleEnd: number,
        pageCssSpan: number,
        pagePixelSpan: number,
        stepCss: number,
    ): readonly [number, number] => {
        const totalSteps = Math.max(1, Math.round(pageCssSpan / stepCss));
        const pixelsPerStep = pagePixelSpan / totalSteps;
        let startStep = Math.max(0, Math.min(totalSteps - 1, Math.floor((rawStart * pageCssSpan) / stepCss + 1e-9)));
        let endStep = Math.max(startStep + 1, Math.min(totalSteps, Math.ceil((rawEnd * pageCssSpan) / stepCss - 1e-9)));
        const maxSteps = Math.max(1, Math.floor(maxDimension / pixelsPerStep));
        if (endStep - startStep > maxSteps) {
            const visibleStartStep = Math.max(0, Math.min(totalSteps - 1, Math.floor((visibleStart * pageCssSpan) / stepCss + 1e-9)));
            const visibleEndStep = Math.max(
                visibleStartStep + 1,
                Math.min(totalSteps, Math.ceil((visibleEnd * pageCssSpan) / stepCss - 1e-9)),
            );
            if (visibleEndStep - visibleStartStep <= maxSteps) {
                const extraSteps = maxSteps - (visibleEndStep - visibleStartStep);
                const desiredBefore = Math.max(0, visibleStartStep - startStep);
                const desiredAfter = Math.max(0, endStep - visibleEndStep);
                let beforeSteps = Math.min(desiredBefore, Math.floor(extraSteps / 2));
                let afterSteps = Math.min(desiredAfter, extraSteps - beforeSteps);
                const remaining = extraSteps - beforeSteps - afterSteps;
                if (remaining > 0) {
                    const addBefore = Math.min(desiredBefore - beforeSteps, remaining);
                    beforeSteps += addBefore;
                    afterSteps += Math.min(desiredAfter - afterSteps, remaining - addBefore);
                }
                startStep = visibleStartStep - beforeSteps;
                endStep = visibleEndStep + afterSteps;
            }
        }
        return [startStep / totalSteps, endStep / totalSteps];
    };
    const [x0, x1] = snapAxisToPixelGrid(
        Math.max(0, visible.x0 - marginX),
        Math.min(1, visible.x1 + marginX),
        visible.x0,
        visible.x1,
        pageGrid.cssWidth,
        pageGrid.pixelWidth,
        pageGrid.scaleRoundX,
    );
    const [y0, y1] = snapAxisToPixelGrid(
        Math.max(0, visible.y0 - marginY),
        Math.min(1, visible.y1 + marginY),
        visible.y0,
        visible.y1,
        pageGrid.cssHeight,
        pageGrid.pixelHeight,
        pageGrid.scaleRoundY,
    );
    const area = {
        x0,
        y0,
        x1,
        y1,
    };
    const areaPixels = resolvePdfRegionPixelDimensions(pageGrid, area);
    const bounded = resolveBoundedRasterDimensions({
        width: areaPixels.pixelWidth,
        height: areaPixels.pixelHeight,
        maxPixels: input.budgetPixels,
        maxDimension,
    });
    const densityCap =
        typeof input.maxUsefulDensity === 'number' && Number.isFinite(input.maxUsefulDensity) && input.maxUsefulDensity > 0
            ? Math.min(1, input.maxUsefulDensity)
            : 1;
    const density = Math.min(bounded.scale, densityCap);
    return density > input.baseDensity * (input.preferDetail ? 1 : MIN_DENSITY_GAIN) ? area : null;
}

/**
 * Keep page-space regions for pan reversals. Only present the overlay when
 * it covers the entire visible intersection at the same density.
 */
export function createPdfDetailRaster(options: {
    sourceId: string;
    budgetPixels: number;
    settledMaxCanvasPixels: number;
    maxCanvasDimension?: number | undefined;
    canvasRenderer: TCanvasRenderer;
    pageResources: TPdfPageResources;
    viewerContainer: Readonly<Ref<HTMLElement | null>>;
    isActive: Readonly<Ref<boolean>>;
    getScheduler: () => IPdfPageRasterScheduler | null;
    getDocument: () => unknown;
    getAnnotationSignature: (pageNumber: TPageNumber) => string;
    canPaintFirst: (pageNumber: TPageNumber) => boolean;
    onPresented: (pageNumber: TPageNumber, beforeBase: boolean) => void;
    getMountedTarget: (pageNumber: TPageNumber) => {
        container: HTMLElement;
        detailHost: HTMLElement | null;
    } | null;
    getScale: (pageNumber: TPageNumber) => number;
    getOutputScale: () => number;
    getRotation: () => TPdfViewRotation;
    getHiddenAnnotationIds: () => ReadonlySet<string>;
    getSourceMaxPixels: (pageNumber: TPageNumber) => number | null;
    isCommittedVisual: (pageNumber: TPageNumber) => boolean;
    canExtendCoverage?: () => boolean;
    canStartWork: (strip: boolean) => boolean;
    requestReconcileFrame: () => void;
    onCanvasContextLost?: (() => void) | undefined;
}) {
    const shown = new Map<TPageNumber, IShownDetail[]>();
    const pendingRestoreDisposers = new Map<TPageNumber, () => void>();
    const contextLostKeys = new Set<string>();
    const retriedContextLostKeys = new Set<string>();
    const jobs = new Map<TPageNumber, IDetailJob>();
    let revalidationVersion = 0;
    // Render keys that failed every attempt, per page;
    // asking again while the page stays in view would only repeat that.
    const refused = new Map<TPageNumber, Set<string>>();
    const refuse = (pageNumber: TPageNumber, renderKey: string) => {
        refused.set(pageNumber, (refused.get(pageNumber) ?? new Set<string>()).add(renderKey));
    };
    let scheduler: IPdfPageRasterScheduler | null = null;

    function clearPendingRestore(pageNumber: TPageNumber) {
        pendingRestoreDisposers.get(pageNumber)?.();
        pendingRestoreDisposers.delete(pageNumber);
    }

    function watchPendingRestore(pageNumber: TPageNumber, canvas: HTMLCanvasElement) {
        if (typeof document !== 'undefined' && document.visibilityState === 'hidden') {
            options.onCanvasContextLost?.();
            return;
        }
        clearPendingRestore(pageNumber);
        pendingRestoreDisposers.set(
            pageNumber,
            watchCanvasContextRestore(canvas, () => {
                clearPendingRestore(pageNumber);
                options.onCanvasContextLost?.();
            }),
        );
    }

    const isSameScale = (left: number, right: number) => Math.abs(left - right) <= Math.max(1, Math.abs(right)) * SCALE_RELATIVE_TOLERANCE;

    function readContent(pageNumber: TPageNumber): IDetailContent {
        return {
            document: options.getDocument(),
            signature: options.getAnnotationSignature(pageNumber),
            rotation: options.getRotation(),
        };
    }

    function isContentCurrent(pageNumber: TPageNumber, content: IDetailContent) {
        return isSameContent(readContent(pageNumber), content);
    }

    function disposeRegion(detail: IShownDetail) {
        detail.unwatch();
        options.canvasRenderer.cleanupCanvasRenderResult(detail.render);
    }

    function removeShown(pageNumber: TPageNumber) {
        const regions = shown.get(pageNumber);
        if (regions) {
            shown.delete(pageNumber);
            regions.forEach(disposeRegion);
        }
    }

    function sameView(job: IDetailJob, pageNumber: TPageNumber) {
        return (
            job.revalidationVersion === revalidationVersion &&
            isSameScale(job.scale, options.getScale(pageNumber)) &&
            isSameScale(job.outputScale, options.getOutputScale()) &&
            isContentCurrent(pageNumber, job.content)
        );
    }

    // Reveal all the high-density pixels together. A page must never have a
    // sharp island on top of a softer base while the next strip is in flight.
    // Without any page raster underneath, sharp pixels beat bare paper.
    function present(pageNumber: TPageNumber, visible: ReturnType<typeof readVisibleArea>) {
        const regions = shown.get(pageNumber);
        if (!regions) {
            return;
        }
        const host = options.getMountedTarget(pageNumber)?.detailHost;
        const hasBase = !!options.pageResources.get(pageNumber).shown;
        const coverage =
            visible &&
            coveredWindow(
                visible,
                regions.map((entry) => entry.area),
            );
        for (const entry of regions) {
            entry.visible = !!visible && intersects(entry.area, visible);
        }
        if (host) {
            if (!hasBase) {
                host.style.animationRange = `${UNGATED_SCROLL_RANGE}, ${UNGATED_SCROLL_RANGE}`;
            } else if (coverage && visible) {
                const x = scrollRange(coverage.x0, coverage.x1, visible.left, visible.width, visible.clipWidth);
                const y = scrollRange(coverage.y0, coverage.y1, visible.top, visible.height, visible.clipHeight);
                host.style.animationRange = `${x}, ${y}`;
            }
            const visibility = coverage || !hasBase ? '' : 'hidden';
            if (host.style.visibility !== visibility) {
                host.style.visibility = visibility;
            }
        }
        return !!coverage;
    }

    function synchronizeVisibility() {
        if (shown.size === 0) {
            return;
        }
        const clip = readViewerClipRect();
        for (const page of shown.keys()) {
            present(
                page,
                readVisibleArea(page, () => clip),
            );
        }
    }

    function nextRegions(current: IShownDetail[], incoming: IShownDetail, visible: IPdfPageRegion | null) {
        const regions = [incoming];
        let pixels = incoming.render.grantedPixels;
        for (const region of current) {
            region.visible = !!visible && intersects(region.area, visible);
        }
        // Keep the visible parts, then recently used pixels for reversals.
        for (const region of current.toSorted((a, b) => Number(b.visible) - Number(a.visible))) {
            if (
                regions.length >= MAX_REGIONS ||
                pixels + region.render.grantedPixels > options.budgetPixels ||
                !sameView(region, incoming.pageNumber) ||
                region.render.wasClamped ||
                incoming.render.wasClamped ||
                !missingRegion(
                    region.area,
                    regions.map((part) => part.area),
                )
            ) {
                continue;
            }
            pixels += region.render.grantedPixels;
            regions.push(region);
        }
        return regions;
    }

    function isJobCurrent(job: IDetailJob) {
        return (
            jobs.get(job.pageNumber) === job &&
            options.getMountedTarget(job.pageNumber)?.detailHost != null &&
            isContentCurrent(job.pageNumber, job.content)
        );
    }

    const target: IPdfRasterRenderTarget<IPreparedDetail> = {
        id: options.sourceId,
        async prepare(demand, page, signal, captureSettlement, reserveAdditionalBytes) {
            const job = jobs.get(demand.pageNumber);
            if (!job || job.demand.renderKey !== demand.renderKey || !isJobCurrent(job)) {
                return null;
            }
            const shouldContinue = () => !signal.aborted && isJobCurrent(job);
            const render = await options.canvasRenderer.prepareCanvasRender(page, job.scale, {
                region: {
                    area: job.area,
                    base: job.base,
                },
                maxCanvasPixels: options.budgetPixels,
                ...(options.maxCanvasDimension === undefined ? {} : { maxCanvasDimension: options.maxCanvasDimension }),
                hiddenAnnotationIds: options.getHiddenAnnotationIds,
                onContextLost: (canvas) => {
                    contextLostKeys.add(job.demand.renderKey);
                    watchPendingRestore(job.pageNumber, canvas);
                },
                pageRenderCoordination: {
                    owner: options.sourceId,
                    priority: job.demand.lane === 'viewport-nearby' ? 50 : 110,
                    signal,
                    shouldStart: shouldContinue,
                    shouldContinue,
                    captureSettlement,
                    reserveAppearanceBytes: (bytes) => reserveAdditionalBytes(bytes * 3),
                },
            });
            if (render && !shouldContinue()) {
                options.canvasRenderer.cleanupCanvasRenderResult(render);
                return null;
            }
            return render
                ? {
                      job,
                      render,
                  }
                : null;
        },
        start({ job, render }) {
            job.drawing = true;
            return render.startRender();
        },
        additionalResourceBytes: (prepared) => prepared.render.additionalResourceBytes,
        grantedPixels: (prepared) => prepared.render.grantedPixels,
        commit(prepared, _demand, commitRaster) {
            const { job, render } = prepared;
            const host = options.getMountedTarget(job.pageNumber)?.detailHost;
            if (!host || !isJobCurrent(job) || !sameView(job, job.pageNumber)) {
                return false;
            }
            if (isCanvasContextLost(render.canvas)) {
                if (isNativeCanvas2dContextLost(render.canvas)) {
                    contextLostKeys.add(job.demand.renderKey);
                    watchPendingRestore(job.pageNumber, render.canvas);
                } else if (!retriedContextLostKeys.has(job.demand.renderKey)) {
                    contextLostKeys.add(job.demand.renderKey);
                    retriedContextLostKeys.add(job.demand.renderKey);
                    options.onCanvasContextLost?.();
                }
                return false;
            }
            const page = job.pageNumber;
            const previous = shown.get(page) ?? [];
            const visible = readVisibleArea(page, readViewerClipRect);
            const region: IShownDetail = {
                ...job,
                render,
                visible: !!visible && intersects(job.area, visible),
                unwatch: watchCanvasContextLoss(render.canvas, (state) => {
                    if (state === 'lost' && document.visibilityState !== 'hidden') {
                        watchPendingRestore(page, render.canvas);
                        clear(page, true);
                    } else {
                        clear(page);
                        options.onCanvasContextLost?.();
                    }
                }),
            };
            const regions = nextRegions(previous, region, visible);
            shown.set(page, regions);
            if (!commitRaster()) {
                region.unwatch();
                if (previous.length) {
                    shown.set(page, previous);
                } else {
                    shown.delete(page);
                }
                return false;
            }
            for (const old of previous) {
                if (!regions.includes(old)) {
                    disposeRegion(old);
                }
            }
            host.append(render.canvas);
            const presented = present(page, visible);
            retriedContextLostKeys.delete(job.demand.renderKey);
            clearPendingRestore(page);
            jobs.delete(page);
            if (presented) {
                options.onPresented(page, !job.base);
            }
            options.requestReconcileFrame();
            return true;
        },
        discard({ job, render }) {
            if (!shown.get(job.pageNumber)?.some((part) => part.render === render)) {
                options.canvasRenderer.cleanupCanvasRenderResult(render);
            }
        },
        regionRetention(demand) {
            const region = shown.get(demand.pageNumber)?.find((part) => part.demand.renderKey === demand.renderKey);
            return region && (region.visible ? 'visible' : 'cached');
        },
        release(page, reason, key) {
            if (reason === 'raster-replaced') {
                return;
            }
            const regions = shown.get(page);
            const index = regions?.findIndex((region) => region.demand.renderKey === key) ?? -1;
            if (!regions || index === -1) {
                return;
            }
            disposeRegion(regions.splice(index, 1)[0]!);
            if (!regions.length) {
                shown.delete(page);
            }
            if (reason === 'surface-budget-eviction' && options.isActive.value) {
                options.requestReconcileFrame();
            }
        },
        onRenderUncommitted(outcome) {
            const job = jobs.get(outcome.demand.pageNumber);
            if (job?.demand.renderKey !== outcome.demand.renderKey) {
                return;
            }
            jobs.delete(job.pageNumber);
            const wasContextLoss = contextLostKeys.delete(outcome.demand.renderKey);
            if (!sameView(job, job.pageNumber)) {
                options.requestReconcileFrame();
                return;
            }
            if (!wasContextLoss) {
                refuse(outcome.demand.pageNumber, outcome.demand.renderKey);
            }
            logPdfRenderTrace('renderer-detail-raster-exhausted', {
                pageNumber: outcome.demand.pageNumber,
                status: outcome.status,
            });
        },
    };

    interface IViewerClipRect {
        left: number;
        top: number;
        right: number;
        bottom: number;
        scrollLeft: number;
        scrollTop: number;
    }

    function readViewerClipRect(): IViewerClipRect | null {
        const viewer = options.viewerContainer.value;
        if (!viewer) {
            return null;
        }
        const box = viewer.getBoundingClientRect();
        const left = box.left + viewer.clientLeft;
        const top = box.top + viewer.clientTop;
        return {
            left,
            top,
            right: left + viewer.clientWidth,
            bottom: top + viewer.clientHeight,
            scrollLeft: viewer.scrollLeft,
            scrollTop: viewer.scrollTop,
        };
    }

    function readVisibleArea(pageNumber: TPageNumber, getViewerClipRect: () => IViewerClipRect | null) {
        // A discrete zoom may still show the previous reading frame inside
        // this box. Paint for the already placed layout, never its preview.
        const surface = options.getMountedTarget(pageNumber)?.container;
        const viewerClip = surface ? getViewerClipRect() : null;
        if (!surface || !viewerClip) {
            return null;
        }
        const page = surface.getBoundingClientRect();
        const left = Math.max(page.left, viewerClip.left);
        const top = Math.max(page.top, viewerClip.top);
        const right = Math.min(page.right, viewerClip.right);
        const bottom = Math.min(page.bottom, viewerClip.bottom);
        if (right - left < 1 || bottom - top < 1) {
            return null;
        }
        return {
            x0: (left - page.left) / page.width,
            y0: (top - page.top) / page.height,
            x1: (right - page.left) / page.width,
            y1: (bottom - page.top) / page.height,
            width: page.width,
            height: page.height,
            left: page.left - viewerClip.left + viewerClip.scrollLeft,
            top: page.top - viewerClip.top + viewerClip.scrollTop,
            clipWidth: viewerClip.right - viewerClip.left,
            clipHeight: viewerClip.bottom - viewerClip.top,
        };
    }

    /** The job a page needs now, `'keep'` for its shown detail, or `'drop'`. */
    function planPage(
        pageNumber: TPageNumber,
        ordinal: number,
        activeScheduler: IPdfPageRasterScheduler,
        getViewerClipRect: () => IViewerClipRect | null,
    ): IDetailJob | 'keep' | 'drop' {
        const resource = options.pageResources.get(pageNumber);
        const committed = options.isCommittedVisual(pageNumber) ? resource.shown : null;
        const base = committed?.render;
        const quality = committed?.quality;
        const sourceMaxPixels = options.getSourceMaxPixels(pageNumber);
        if (!base && !options.canPaintFirst(pageNumber)) {
            return 'keep';
        }
        if (
            quality &&
            (quality.intent !== 'settled' || !quality.wasClamped || (sourceMaxPixels !== null && quality.grantedPixels >= sourceMaxPixels))
        ) {
            return 'drop';
        }
        const visible = readVisibleArea(pageNumber, getViewerClipRect);
        if (!visible) {
            return 'keep';
        }
        const scale = options.getScale(pageNumber);
        const outputScale = options.getOutputScale();
        const rotation = options.getRotation();
        const current = (shown.get(pageNumber) ?? []).filter((part) => sameView(part, pageNumber));
        const painted = current.map((region) => region.area);
        const covered = !missingRegion(visible, painted);
        if (covered && (!base?.preferDetail || current.length >= MAX_REGIONS || !options.canExtendCoverage?.())) {
            return 'keep';
        }
        // The page box spans whole device pixels; layout units read back a hair off.
        const toGrid = (length: number) => Math.round(length * outputScale) / outputScale;
        const pageGrid = resolvePdfPagePixelGrid(toGrid(visible.width), toGrid(visible.height), outputScale);
        const pageDevicePixels = Math.max(1, pageGrid.pixelWidth * pageGrid.pixelHeight);
        if (!base) {
            // Do not start a second pass for a small page or for a zoom-out
            // covered by a denser canvas. Prioritise the window when it
            // saves a substantial part of the whole-page paint.
            const previous = resource.shown?.render.canvas;
            const visiblePixels = (visible.x1 - visible.x0) * (visible.y1 - visible.y0) * pageDevicePixels;
            const fullPixels = Math.min(pageDevicePixels, options.settledMaxCanvasPixels);
            if (
                (previous && previous.width >= pageGrid.pixelWidth && previous.height >= pageGrid.pixelHeight) ||
                (pageDevicePixels <= fullPixels && (visiblePixels > fullPixels * 0.6 || pageDevicePixels < DETAIL_FIRST_MIN_PAGE_PIXELS)) ||
                (sourceMaxPixels !== null && sourceMaxPixels <= fullPixels)
            ) {
                return 'keep';
            }
        }
        const maxUsefulDensity = sourceMaxPixels !== null ? Math.min(1, Math.sqrt(sourceMaxPixels / pageDevicePixels)) : undefined;
        const window = resolvePdfDetailArea({
            visible,
            pageWidth: pageGrid.cssWidth,
            pageHeight: pageGrid.cssHeight,
            outputScale,
            budgetPixels: options.budgetPixels,
            maxDimension: options.maxCanvasDimension,
            maxUsefulDensity,
            baseDensity: quality?.pixelScaleFactor ?? 0,
            preferDetail: !covered && (!base || base.preferDetail),
            extendMargin: covered,
        });
        if (!window) {
            return covered ? 'keep' : 'drop';
        }
        // A strip must fit alongside every region on which it depends. If
        // there is no headroom, replace the entire visible area in one paint.
        let area = window;
        const live = current.filter((part) => intersects(part.area, visible));
        if (covered) {
            // After the visible paint, fill one adjacent strip at a time.
            // Never displace a previously painted region to warm the margins.
            const gap = uncoveredRegions(window, painted)[0];
            if (!gap || current.some((part) => part.render.wasClamped)) {
                return 'keep';
            }
            const size = resolvePdfRegionPixelDimensions(pageGrid, gap);
            const extraPixels = size.pixelWidth * size.pixelHeight;
            const budget = activeScheduler.surfaceBudget?.getSnapshot();
            if (
                !budget ||
                budget.reservedBytes + 4 * extraPixels > budget.effectiveMaxBytes ||
                current.reduce((n, part) => n + part.render.grantedPixels, extraPixels) > options.budgetPixels
            ) {
                return 'keep';
            }
            area = gap;
        } else if (live.length > 0 && live.length < MAX_REGIONS && live.every((part) => !part.render.wasClamped)) {
            const missing = missingRegion(window, painted);
            if (missing) {
                const size = resolvePdfRegionPixelDimensions(pageGrid, missing);
                if (live.reduce((n, part) => n + part.render.grantedPixels, size.pixelWidth * size.pixelHeight) <= options.budgetPixels) {
                    area = missing;
                }
            }
        }
        const renderKey = [revalidationVersion, pageNumber, scale, outputScale, rotation, area.x0, area.y0, area.x1, area.y1].join(':');
        if (refused.get(pageNumber)?.has(renderKey)) {
            return 'keep';
        }
        const pending = jobs.get(pageNumber);
        if (pending?.demand.renderKey === renderKey) {
            return pending;
        }
        const detailPixels = resolvePdfRegionPixelDimensions(pageGrid, area);
        const boundedDetail = resolveBoundedRasterDimensions({
            width: detailPixels.pixelWidth,
            height: detailPixels.pixelHeight,
            maxPixels: options.budgetPixels,
            maxDimension: options.maxCanvasDimension,
        });
        return {
            pageNumber,
            area,
            scale,
            outputScale,
            revalidationVersion,
            base,
            content: readContent(pageNumber),
            strip: area.x0 !== window.x0 || area.x1 !== window.x1 || area.y0 !== window.y0 || area.y1 !== window.y1,
            demand: {
                pageNumber,
                renderKey,
                lane: covered ? 'viewport-nearby' : 'viewport-detail',
                ordinal,
                estimatedPixels: boundedDetail.pixels,
                retention: 'render-cache',
                documentFence: activeScheduler.documentFence,
                consumerGeneration: 0,
            },
        };
    }

    /** A live pinch may move the existing pixels, but must not start a new paint. */
    function reconcile(requiredPages: readonly TPageNumber[], canStart: boolean) {
        const activeScheduler = options.getScheduler();
        if (activeScheduler !== scheduler) {
            void scheduler?.releaseSource(options.sourceId);
            [...shown.keys()].forEach(removeShown);
            [...pendingRestoreDisposers.keys()].forEach(clearPendingRestore);
            jobs.clear();
            contextLostKeys.clear();
            retriedContextLostKeys.clear();
            refused.clear();
            scheduler = activeScheduler;
        }
        if (!activeScheduler) {
            return;
        }
        const required = new Set(requiredPages);
        for (const pageNumber of refused.keys()) {
            if (!required.has(pageNumber)) {
                refused.delete(pageNumber);
            }
        }
        for (const [pageNumber, regions] of shown) {
            if (!required.has(pageNumber) || regions.some((detail) => !isContentCurrent(pageNumber, detail.content))) {
                clear(pageNumber);
            }
        }
        const demands: IPdfRasterDemand[] = [];
        let cachedViewerClipRect: IViewerClipRect | null | undefined;
        const getViewerClipRect = () => {
            if (cachedViewerClipRect === undefined) {
                cachedViewerClipRect = readViewerClipRect();
            }
            return cachedViewerClipRect;
        };
        requiredPages.forEach((pageNumber, ordinal) => {
            if (shown.has(pageNumber)) {
                present(pageNumber, readVisibleArea(pageNumber, getViewerClipRect));
            }
            const plan = canStart ? planPage(pageNumber, ordinal, activeScheduler, getViewerClipRect) : 'keep';
            const pending = jobs.get(pageNumber);
            if (plan === 'drop') {
                clear(pageNumber);
            } else if (pending?.drawing && pending.revalidationVersion === revalidationVersion && isJobCurrent(pending)) {
                // Panning does not invalidate pixels. Finish the running
                // strip, then plan any remaining uncovered area.
                demands.push(pending.demand);
            } else if (plan !== 'keep' && (!plan.base || options.canStartWork(plan.strip))) {
                jobs.set(pageNumber, plan);
                demands.push(plan.demand);
            } else {
                const detail = shown.get(pageNumber)?.[0];
                if (detail) {
                    demands.push(detail.demand);
                }
            }
        });
        const demandKeys = new Set(demands.map((demand) => demand.renderKey));
        for (const [pageNumber, job] of jobs) {
            if (!demandKeys.has(job.demand.renderKey)) {
                jobs.delete(pageNumber);
            }
        }
        activeScheduler.setDemand({
            sourceId: options.sourceId,
            input: demands,
            policy: {
                expand: (input: readonly IPdfRasterDemand[]) => input,
                compareWithinLane: (left: IPdfRasterDemand, right: IPdfRasterDemand) => left.ordinal - right.ordinal,
            },
            target,
        });
    }

    /** Drops a page's detail raster and any work for it. */
    function clear(pageNumber: TPageNumber, preservePendingRestore = false) {
        if (!preservePendingRestore) {
            clearPendingRestore(pageNumber);
        }
        removeShown(pageNumber);
        const job = jobs.get(pageNumber);
        if (job) {
            jobs.delete(pageNumber);
            contextLostKeys.delete(job.demand.renderKey);
            retriedContextLostKeys.delete(job.demand.renderKey);
        }
        scheduler?.invalidate({
            pages: [pageNumber],
            reason: 'detail-page-cleared',
            sourceId: options.sourceId,
        });
    }

    return {
        reconcile,
        synchronizeVisibility,
        // A window is a complete visual for navigation only while the mounted
        // viewport is covered. It never stands in for the page in a capture.
        hasCurrentCoverage(pageNumber: TPageNumber) {
            const regions = shown.get(pageNumber);
            if (!regions?.length) {
                return false;
            }
            const host = options.getMountedTarget(pageNumber)?.detailHost;
            const visible = host?.isConnected && readVisibleArea(pageNumber, readViewerClipRect);
            return (
                !!visible &&
                !missingRegion(
                    visible,
                    regions
                        .filter(
                            (entry) =>
                                sameView(entry, pageNumber) &&
                                entry.render.canvas.parentElement === host &&
                                !isCanvasContextLost(entry.render.canvas),
                        )
                        .map((entry) => entry.area),
                )
            );
        },
        clear,
        /**
         * Drops any detail canvas whose context was lost and forces healthy
         * shown details to repaint and swap atomically without an interim blur.
         */
        revalidateAll() {
            for (const [pageNumber, regions] of [...shown]) {
                if (regions.some((detail) => isCanvasContextLost(detail.render.canvas))) {
                    clear(pageNumber);
                }
            }
            [...pendingRestoreDisposers.keys()].forEach(clearPendingRestore);
            contextLostKeys.clear();
            retriedContextLostKeys.clear();
            refused.clear();
            revalidationVersion += 1;
        },
        /** Called as a new whole-page raster is published; other content ends the detail. */
        handleBaseCommit(pageNumber: TPageNumber, render: TPreparedCanvas) {
            const content = readContent(pageNumber);
            if (!shown.has(pageNumber) && !jobs.has(pageNumber)) {
                return;
            }
            if (
                !render.wasClamped ||
                [shown.get(pageNumber)?.[0], jobs.get(pageNumber)].some((detail) => detail && !isSameContent(detail.content, content))
            ) {
                clear(pageNumber);
            } else {
                // The new base is what an uncovered pan reveals from now on.
                present(pageNumber, readVisibleArea(pageNumber, readViewerClipRect));
            }
        },
        cancel(cancelOptions?: { demoteResidents?: boolean }) {
            jobs.clear();
            if (cancelOptions?.demoteResidents) {
                // A tab switch can otherwise force a full drawing to be
                // parsed again. Keep its detail charged and first to evict.
                refused.clear();
                for (const [pageNumber, regions] of shown) {
                    if (
                        !options.pageResources.get(pageNumber).shown?.render.preferDetail ||
                        regions.some((detail) => !isContentCurrent(pageNumber, detail.content))
                    ) {
                        clear(pageNumber);
                    }
                }
            }
            return scheduler?.cancelSource(options.sourceId, cancelOptions) ?? Promise.resolve();
        },
        release() {
            const release = scheduler?.releaseSource(options.sourceId) ?? Promise.resolve();
            [...shown.keys()].forEach(removeShown);
            [...pendingRestoreDisposers.keys()].forEach(clearPendingRestore);
            jobs.clear();
            contextLostKeys.clear();
            retriedContextLostKeys.clear();
            refused.clear();
            return release;
        },
    };
}
