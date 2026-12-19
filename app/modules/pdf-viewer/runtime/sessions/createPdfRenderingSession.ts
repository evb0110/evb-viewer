import type { TPdfViewRotation, TPdfViewMode } from '@contracts/shared';
import { getErrorMessage } from '@app/utils/error';
import { pageNumberToPageIndex, requirePageNumber } from '@contracts/pageNumbers';
import type { TPageNumber } from '@contracts/pageNumbers';
import type { ComputedRef, Ref } from 'vue';
import type { TDocumentRevisionToken } from '@contracts/documentRevision';
import type { TDocumentRef } from '@contracts/documentRef';
import type { TPdfRasterDisplayProfile } from '@app/types/pdfRasterDisplayProfile';
import type * as PdfUi from '@app/types/pdfUi';
import { createNativeDocumentRefValue, parseDocumentRef } from '@contracts/documentRef';
import { createPdfPageSource, projectPdfPageMetricForView, resolveBoundedRasterDimensions } from '@app/modules/document-viewer/public';
import type { IDocumentOpenSurfaceRenderOwner } from '@app/modules/document-viewer/public/openSurface';
import type { IDocumentViewerRuntime } from '@app/modules/document-viewer/public/viewerRuntime';
import { createPdfPagePainter } from '@app/modules/pdf-viewer/runtime/rendering/createPdfPagePainter';
import { createPdfPageRasterCache } from '@app/modules/pdf-viewer/runtime/rendering/pdfPageRasterCache';
import { pdfViewportScrollActivity } from '@app/modules/pdf-viewer/runtime/composables/pdf/pdfViewportScrollActivity';
import { renderPdfDocumentThumbnail } from '@app/modules/pdf-viewer/runtime/renderPdfDocumentThumbnail';
import type { IPdfRenderPerformancePolicy } from '@app/modules/pdf-viewer/engine/pdf-render-performance/resolvePdfRenderPerformancePolicy';
import { usePdfPageRenderer } from '@app/modules/pdf-viewer/runtime/rendering/usePdfPageRenderer';
import type { IPdfLayerRenderResult, IRenderVisiblePagesOptions } from '@app/modules/pdf-viewer/runtime/rendering/pdfRendererTypes';
import {
    isCanvasContextLost,
    isNativeCanvas2dContextLost,
    LARGE_CONTENT_BACKDROP_PIXELS,
    usePdfCanvasRenderer,
    watchCanvasContextLoss,
    watchCanvasContextRestore,
} from '@app/modules/pdf-viewer/runtime/composables/pdf/usePdfCanvasRenderer';
import {
    createPdfPageResources,
    resolvePdfCommittedRasterQuality,
    type IPdfShownRaster,
    type IPdfRasterJob,
    type TPdfPageRasterState,
} from '@app/modules/pdf-viewer/runtime/rendering/pdfPageResources';
import type { TPdfRasterPublication } from '@app/modules/pdf-viewer/runtime/rendering/usePdfPageRenderer';
import { getPageContainer } from '@app/modules/pdf-viewer/engine/pdf-page-buffer-manager/getPageContainer';
import type {
    IPdfPageRasterScheduler,
    IPdfRasterDemand,
    IPdfRasterRenderTarget,
    TPdfRasterLane,
} from '@app/modules/pdf-viewer/engine/pdf-page-raster-scheduler/pdfPageRasterScheduler';
import { bindPdfOpenSurfaceRenderContext } from '@app/modules/pdf-viewer/engine/pdf-page-render-pipeline/bindPdfOpenSurfaceRenderContext';
import { resolvePdfRasterSourceMaxPixels } from '@app/types/pdfRasterDisplayProfile';
import { getPerformanceProfile } from '@app/utils/performanceProfile';
import { usePdfViewerRenderStallRecovery } from '@app/modules/pdf-viewer/runtime/composables/usePdfViewerRenderStallRecovery';
import { createPdfInitialVisualCommit } from '@app/modules/pdf-viewer/runtime/lifecycle/createPdfInitialVisualCommit';
import { createPdfRasterQualityRefineGate } from '@app/modules/pdf-viewer/runtime/sessions/createPdfRasterQualityRefineGate';
import { createPdfDetailRaster } from '@app/modules/pdf-viewer/runtime/sessions/createPdfDetailRaster';
import { resolvePdfPagePixelGrid } from '@app/modules/pdf-viewer/engine/pdf-page-scale/pdfPageScale';
import { getParsedPageAnnotations } from '@app/modules/pdf-viewer/runtime/rendering/usePdfAnnotationLayerRenderer';
import { withPageStageTimeout } from '@app/modules/pdf-viewer/engine/pdf-page-render-timeout/withPageStageTimeout';
import { resolvePdfPageRenderTimeoutMs, resolvePdfPageTextLayerTimeoutMs } from '@app/constants/timeouts';
import { resolvePdfRasterJobPages } from '@app/modules/pdf-viewer/runtime/sessions/resolvePdfRasterJobPages';
import type { TPdfDocumentView } from '@app/modules/pdf-viewer/runtime/sessions/pdfDocumentSession';
import type { TPdfViewportSession } from '@app/modules/pdf-viewer/runtime/sessions/createPdfViewportSession';
interface IPreparedViewportRaster {
    job: IPdfRasterJob;
    container: HTMLElement;
    canvasHost: HTMLDivElement;
    signal: AbortSignal;
    render: NonNullable<Awaited<ReturnType<ReturnType<typeof usePdfCanvasRenderer>['prepareCanvasRender']>>>;
    /** The committed raster whose canvas `render` shares until it commits. */
    reusedRender?: IPdfLayerRenderResult | undefined;
    /** True when workspace overlap forced a smaller bounded replacement grant. */
    budgetDowngraded?: boolean | undefined;
    /** Workspace surface headroom available when this replacement was planned. */
    availableBytesBeforeRender?: number | undefined;
}
const PDF_RASTER_SCALE_RELATIVE_TOLERANCE = 0.000_1;
// Reuse a full-resolution committed raster when the target display shrinks
// modestly (e.g. toggling the docked sidebar in Fit Width) so the canvas stays
// at or above 100% native device-pixel density without re-rasterizing.
const PDF_RASTER_SUPERSAMPLE_REUSE_MAX_RATIO = 1.35;
const PDF_ANNOTATION_FLAG_NO_ZOOM = 0x08;
// When 3+ pages fit simultaneously in the viewport (zoomed-out multi-page
// overview), hydrate text-layer DOM only for the active/interacted/searched
// page instead of creating thousands of Blink LayoutNGBlockFlows across all
// overview pages at once. Normal reading zooms (1-2 visible pages) still
// hydrate every visible page automatically.
const MULTI_PAGE_OVERVIEW_TEXT_THRESHOLD = 3;
// Chromium hibernates 2D canvases shortly after a tab hides and can discard
// their backing store on backgrounded/mobile tabs without firing `contextlost`.
const BACKGROUND_CANVAS_REVALIDATE_MS = 5_000;
const singlePageRange = (pageNumber: number) => ({
    start: pageNumber,
    end: pageNumber,
});
export interface ICreatePdfRenderingSessionOptions {
    document: TPdfDocumentView;
    viewport: TPdfViewportSession;
    chassisAuthority: IDocumentViewerRuntime | null;
    openSurfaceRenderOwner: IDocumentOpenSurfaceRenderOwner | undefined;
    performancePolicy: IPdfRenderPerformancePolicy;
    viewerContainer: Ref<HTMLElement | null>;
    isActive: ComputedRef<boolean>;
    isResizing: ComputedRef<boolean>;
    viewMode: ComputedRef<TPdfViewMode>;
    viewRotation?: ComputedRef<TPdfViewRotation>;
    equalizePageWidths?: ComputedRef<boolean>;
    outputScale: Ref<number>;
    rasterDisplayProfile: ComputedRef<TPdfRasterDisplayProfile | null>;
    bufferPages: ComputedRef<number>;
    searchPageMatches: ComputedRef<Map<number, PdfUi.IPdfPageMatches>>;
    currentSearchMatch: ComputedRef<PdfUi.IPdfSearchMatch | null>;
    currentSearchMatchNavigationId: ComputedRef<number>;
    workingCopyPath: ComputedRef<TDocumentRef | null>;
    documentRevisionToken: ComputedRef<TDocumentRevisionToken | null>;
    emitInitialVisualReady: (payload: { pageNumber: TPageNumber }) => void;
    emitLoadError: (error: unknown) => void;
}
export const createPdfRenderingSession = (options: ICreatePdfRenderingSessionOptions) => {
    const documentSession = options.document;
    const viewport = options.viewport;
    // Linked views share one raster scheduler; each view's rasters and
    // thumbnails are its own source and target there.
    const rasterConsumerId = crypto.randomUUID();
    const viewportRasterSourceId = `pdf-viewport:${rasterConsumerId}`;
    const thumbnailRasterSourceId = `pdf-thumbnails:${rasterConsumerId}`;
    const renderedPageStateVersion = ref(0);
    const documentPageStateVersion = ref(0);
    const pageStateVersions = shallowReactive(new Map<TPageNumber, number>());
    function markPageStateChanged(pageNumber?: TPageNumber) {
        renderedPageStateVersion.value += 1;
        if (pageNumber !== undefined) {
            pageStateVersions.set(pageNumber, (pageStateVersions.get(pageNumber) ?? 0) + 1);
            return;
        }
        documentPageStateVersion.value += 1;
    }
    function deletePageStateVersion(pageNumber: TPageNumber) {
        renderedPageStateVersion.value += 1;
        pageStateVersions.delete(pageNumber);
    }
    const initialVisual = createPdfInitialVisualCommit({
        chassisAuthority: options.chassisAuthority,
        openSurfaceRenderOwner: options.openSurfaceRenderOwner,
        viewport,
        viewerContainer: options.viewerContainer,
        renderedPageStateVersion,
        markPageStateChanged,
        getCommittedVisualRequestId: (pageNumber) => {
            const resource = pageResources.get(pageNumber);
            if (isCommittedVisual(pageNumber)) {
                return resource.shown?.requestId ?? null;
            }
            return detailRaster.hasCurrentCoverage(pageNumber) ? (resource.job?.requestId ?? null) : null;
        },
        queueFrame: () => queueFrame(),
        emitInitialVisualReady: options.emitInitialVisualReady,
    });
    const rasterOperational = computed(() => options.isActive.value || viewport.demand.value.mandatoryRaster !== null);
    const toPageNumber = (candidate: number) => requirePageNumber(candidate, documentSession.numPages.value);
    const performanceProfile = getPerformanceProfile();
    const isConstrainedOrSoftwareGpu = performanceProfile.tier === 'low' || performanceProfile.softwareGpu;
    const paintPage = createPdfPagePainter(() => ({
        document: documentSession.pdfDocument.value,
        source: documentSession.acceptedSource.value,
        path: options.workingCopyPath.value,
        revision: options.documentRevisionToken.value,
    }));
    const canvasRenderer = usePdfCanvasRenderer({
        paintPage,
        outputScale: options.outputScale,
        ...(options.viewRotation === undefined ? {} : { viewRotation: options.viewRotation }),
        defaultMaxCanvasPixels: performanceProfile.settledMaxCanvasPixels,
        defaultMaxCanvasDimension: performanceProfile.settledMaxCanvasDimension,
        prepareAnnotations: (page, coordination) =>
            pageRenderer.prepareCanvasAnnotations(
                page,
                coordination?.captureSettlement,
                coordination?.signal,
                coordination?.reserveAppearanceBytes,
            ),
    });
    // What each page of this view wants and shows; the scheduler owns the work.
    const pageResources = createPdfPageResources();
    const rasterCache = createPdfPageRasterCache(
        viewportRasterSourceId,
        performanceProfile.settledMaxCanvasPixels / 2,
        canvasRenderer.cleanupCanvas,
    );
    let hadSearchHighlights = false;
    let pointerInteractedPage: TPageNumber | null = null;
    const jobEqualizePageWidths = new WeakMap<IPdfRasterJob, boolean>();
    let activeRasterScheduler: IPdfPageRasterScheduler | null = null;
    let subscribedHeadroomScheduler: IPdfPageRasterScheduler | null = null;
    let unsubscribeSchedulerHeadroom: (() => void) | null = null;
    const budgetDowngradedWatermarkByPage = new Map<TPageNumber, number>();
    const readAvailableSurfaceBytes = () => activeRasterScheduler?.availableSurfaceBytes?.() ?? 0;
    function syncHeadroomSubscription(scheduler: IPdfPageRasterScheduler | null) {
        if (subscribedHeadroomScheduler === scheduler) {
            return;
        }
        unsubscribeSchedulerHeadroom?.();
        unsubscribeSchedulerHeadroom = null;
        subscribedHeadroomScheduler = scheduler;
        if (!scheduler || disposed) {
            return;
        }
        unsubscribeSchedulerHeadroom =
            scheduler.subscribeHeadroomChange?.(() => {
                if (disposed || !options.isActive.value || budgetDowngradedWatermarkByPage.size === 0 || isStretchAndSettleActive()) {
                    return;
                }
                const availableBytes = readAvailableSurfaceBytes();
                for (const watermark of budgetDowngradedWatermarkByPage.values()) {
                    if (availableBytes > watermark) {
                        queueFrame();
                        return;
                    }
                }
            }) ?? null;
    }
    let renderVersion = 0;
    let visibleRenderRequestId = 0;
    const rotationPreviewCanvases = new Map<
        TPageNumber,
        {
            canvas: HTMLCanvasElement;
            container: HTMLElement;
            canvasStyle: string | null;
            previousPreview: string | null;
        }
    >();
    const isAwaitingRotationRevision = (pageNumber: number) => {
        const pending = documentSession.pendingPageMutationRevisionSwap;
        const plan = documentSession.activeLoadPlan;
        const expectedRevision =
            pending?.revision ?? (plan?.rotationDelta === undefined ? null : String(options.documentRevisionToken.value ?? ''));
        const affectedPages =
            pending?.invalidatedPages ?? (plan?.isSelectiveReload && plan.rotationDelta !== undefined ? plan.pagesToInvalidate : null);
        const preservesDerivedMetrics = pending?.preservePageMetrics ?? plan?.preservePageMetrics === true;
        return (
            expectedRevision !== null &&
            preservesDerivedMetrics &&
            affectedPages?.includes(pageNumber) === true &&
            (String(options.documentRevisionToken.value ?? '') !== expectedRevision ||
                documentSession.openSurfaceRevision !== expectedRevision ||
                documentSession.isLoading.value)
        );
    };
    const getRenderDocumentToken = () =>
        `${String(options.workingCopyPath.value ?? '')}\0${String(options.documentRevisionToken.value ?? '')}`;
    function retainedRasterKey(page: TPageNumber, scale: number, outputScale: number) {
        return JSON.stringify([
            getRenderDocumentToken(),
            renderVersion,
            options.viewRotation?.value ?? 0,
            scale,
            outputScale,
            pageRenderer.annotationPaintIdentity(page),
        ]);
    }

    function retainPage(page: TPageNumber, shown: IPdfShownRaster) {
        const { render, quality } = shown;
        const budget = documentSession.rasterScheduler?.surfaceBudget;
        return Boolean(
            budget &&
            !disposed &&
            documentSession.pdfDocument.value &&
            shown.documentToken === getRenderDocumentToken() &&
            shown.version === renderVersion &&
            shown.targetViewRotation === (options.viewRotation?.value ?? 0) &&
            quality.intent === 'settled' &&
            quality.paintsAnnotations &&
            !quality.wasClamped &&
            render.paintCompleted &&
            render.hasNoZoomAnnotations === false &&
            !render.annotationInput?.nativeAnnotationAppearance &&
            pageRenderer.isAnnotationInputCurrent(page, render.annotationInput) &&
            !rotationPreviewCanvases.has(page) &&
            !isCanvasContextLost(render.canvas) &&
            rasterCache.retain(budget, page, retainedRasterKey(page, shown.targetScale, shown.targetOutputScale), render.canvas),
        );
    }
    const mountedRasterTargets = new Map<
        TPageNumber,
        {
            container: HTMLElement;
            canvasHost: HTMLDivElement;
            detailHost: HTMLDivElement | null;
        }
    >();
    const getMountedRasterTarget = (pageNumber: TPageNumber) => {
        const root = options.viewerContainer.value;
        if (!root) {
            mountedRasterTargets.clear();
            return null;
        }
        const cached = mountedRasterTargets.get(pageNumber);
        if (
            cached &&
            cached.container.isConnected &&
            cached.container.dataset.page === String(pageNumber) &&
            cached.canvasHost.isConnected &&
            root.contains(cached.container) &&
            (cached.detailHost === null || cached.detailHost.isConnected)
        ) {
            return cached;
        }
        const container = getPageContainer(root, pageNumberToPageIndex(pageNumber));
        const canvasHost = container?.querySelector<HTMLDivElement>('.page_canvas__render-layer') ?? null;
        if (!container || !canvasHost) {
            mountedRasterTargets.delete(pageNumber);
            return null;
        }
        const entry = {
            container,
            canvasHost,
            detailHost: container.querySelector<HTMLDivElement>('.page_canvas__detail-layer'),
        };
        mountedRasterTargets.set(pageNumber, entry);
        return entry;
    };
    function isPageInTextHydrationScope(pageNumber: TPageNumber, visibleRange: PdfUi.IPageRange) {
        if (pageNumber < visibleRange.start || pageNumber > visibleRange.end) {
            return false;
        }
        const visibleCount = visibleRange.end - visibleRange.start + 1;
        if (visibleCount < MULTI_PAGE_OVERVIEW_TEXT_THRESHOLD) {
            return true;
        }
        const pageIndex = pageNumber - 1;
        if (options.searchPageMatches.value.has(pageIndex) || options.currentSearchMatch.value?.pageIndex === pageIndex) {
            return true;
        }
        if (pointerInteractedPage === pageNumber || pageResources.get(pageNumber).textFirst) {
            return true;
        }
        return pageNumber === viewport.currentPage.value;
    }
    function pruneOutOfScopeTextLayers(visibleRange: PdfUi.IPageRange) {
        const activeSearchPage = options.currentSearchMatch.value ? options.currentSearchMatch.value.pageIndex + 1 : null;
        for (const pageNumber of [...pageResources.resources.keys()]) {
            if (pageNumber !== activeSearchPage && !isPageInTextHydrationScope(pageNumber, visibleRange)) {
                pageRenderer.releasePageTextLayer(pageNumber);
            }
        }
    }
    function applySearchHighlightsIfNeeded() {
        const hasMatches = options.searchPageMatches.value.size > 0;
        if (!hasMatches && !hadSearchHighlights) {
            return;
        }
        hadSearchHighlights = hasMatches;
        pageRenderer?.applySearchHighlights();
    }
    const isTextLayerReady = (pageNumber: TPageNumber) => pageResources.get(pageNumber).text?.isConnected === true;
    const textLayerWaits = new Set<() => void>();
    // Resolves true once the page's text layer is ready, false on timeout or disposal.
    function waitForPageTextLayerReady(pageNumber: TPageNumber, signal: AbortSignal) {
        const cancelled = () => new DOMException('PDF text layer readiness wait was cancelled', 'AbortError');
        if (isTextLayerReady(pageNumber)) {
            return Promise.resolve(true);
        }
        if (signal.aborted) {
            return Promise.reject(cancelled());
        }
        return new Promise<boolean>((resolve, reject) => {
            const finish = (settle: () => void) => {
                stop();
                window.clearTimeout(timeoutId);
                signal.removeEventListener('abort', onAbort);
                textLayerWaits.delete(giveUp);
                settle();
            };
            const giveUp = () => finish(() => resolve(false));
            const onAbort = () => finish(() => reject(cancelled()));
            const stop = watch(
                renderedPageStateVersion,
                () => {
                    if (isTextLayerReady(pageNumber)) {
                        finish(() => resolve(true));
                    }
                },
                { flush: 'sync' },
            );
            const timeoutId = window.setTimeout(giveUp, resolvePdfPageTextLayerTimeoutMs());
            signal.addEventListener('abort', onAbort, { once: true });
            textLayerWaits.add(giveUp);
        });
    }
    function isRasterScaleCurrent(targetScale: number, currentScale: number) {
        return Math.abs(targetScale - currentScale) <= Math.max(1, Math.abs(currentScale)) * PDF_RASTER_SCALE_RELATIVE_TOLERANCE;
    }
    function isRasterTargetCurrent(
        target: Pick<IPdfRasterJob, 'targetScale' | 'targetOutputScale' | 'targetViewRotation'>,
        pageNumber: TPageNumber,
    ) {
        return (
            target.targetViewRotation === (options.viewRotation?.value ?? 0) &&
            isRasterScaleCurrent(target.targetScale, viewport.getPageRenderScale(pageNumber)) &&
            isRasterScaleCurrent(target.targetOutputScale, options.outputScale.value)
        );
    }
    function isStretchAndSettleActive() {
        return options.isResizing.value || viewport.isZoomGestureActive?.value === true;
    }
    // While resizing or pinching, keep already-painted pages on screen and let
    // blank required pages finish first paint; suspend replacement and buffer
    // rasters so they never commit, evict neighbors, or churn DOM mid-gesture.
    function isForegroundRaster(job: IPdfRasterJob) {
        return Boolean(job.renderOptions.annotationCommit) || job.demand.lane === 'navigation-target';
    }
    function isStretchSuspendedJob(pageNumber: TPageNumber, job: IPdfRasterJob) {
        return (
            isStretchAndSettleActive() &&
            viewport.demand.value.mandatoryRaster === null &&
            !isForegroundRaster(job) &&
            (isPagePainted(pageNumber) || !viewport.demand.value.requiredPages.includes(pageNumber))
        );
    }
    function isSameSchedulerDocumentFence(left: IPdfRasterDemand['documentFence'], right: IPdfRasterDemand['documentFence']) {
        return (
            left.loadToken === right.loadToken &&
            left.documentVersion === right.documentVersion &&
            left.documentRevision === right.documentRevision
        );
    }
    function isStretchFirstPaintReusable(pageNumber: TPageNumber, job: IPdfRasterJob | null): job is IPdfRasterJob {
        const scheduler = documentSession.rasterScheduler;
        return (
            job !== null &&
            isStretchAndSettleActive() &&
            !isPagePainted(pageNumber) &&
            job.rasterState === 'in-flight' &&
            !isAwaitingRotationRevision(pageNumber) &&
            scheduler !== null &&
            isSameSchedulerDocumentFence(job.demand.documentFence, scheduler.documentFence) &&
            job.demand.consumerGeneration === renderVersion &&
            job.targetViewRotation === (options.viewRotation?.value ?? 0) &&
            jobEqualizePageWidths.get(job) === (options.equalizePageWidths?.value === true) &&
            isRasterScaleCurrent(job.targetOutputScale, options.outputScale.value) &&
            (job.renderOptions.annotationCommit?.isCurrent() ?? true)
        );
    }
    function isPagePainted(pageNumber: TPageNumber) {
        void documentPageStateVersion.value;
        void pageStateVersions.get(pageNumber);
        const target = getMountedRasterTarget(pageNumber);
        const shown = pageResources.get(pageNumber).shown;
        if (!target || !shown) {
            return false;
        }
        const { canvas } = shown.render;
        const layout = shown.render.layoutViewport ?? shown.render.viewport;
        const metric = documentSession.pageMetrics.value[pageNumber - 1];
        const geometry = metric && projectPdfPageMetricForView(metric, options.viewRotation?.value ?? 0);
        return (
            shown.container === target.container &&
            target.canvasHost.contains(canvas) &&
            canvas.isConnected &&
            canvas.width > 0 &&
            canvas.height > 0 &&
            !isCanvasContextLost(shown.render.canvas) &&
            (!geometry ||
                rotationPreviewCanvases.has(pageNumber) ||
                (isRasterScaleCurrent(geometry.width * shown.targetScale, layout.width) &&
                    isRasterScaleCurrent(geometry.height * shown.targetScale, layout.height)))
        );
    }
    function targetPixelGrid(pageNumber: TPageNumber) {
        const scale = viewport.getPageRenderScale(pageNumber);
        const metric = documentSession.pageMetrics.value[pageNumber - 1];
        const geometry = metric && projectPdfPageMetricForView(metric, options.viewRotation?.value ?? 0);
        const estimated = geometry
            ? { width: geometry.width * scale, height: geometry.height * scale }
            : viewport.getPageEstimatedCssDimensions(pageNumber);
        return resolvePdfPagePixelGrid(estimated.width, estimated.height, options.outputScale.value);
    }
    function exceedsSupersampleLimit(canvas: HTMLCanvasElement, grid: ReturnType<typeof targetPixelGrid>) {
        return (
            canvas.width > Math.ceil(grid.pixelWidth * PDF_RASTER_SUPERSAMPLE_REUSE_MAX_RATIO) ||
            canvas.height > Math.ceil(grid.pixelHeight * PDF_RASTER_SUPERSAMPLE_REUSE_MAX_RATIO)
        );
    }
    function isCommittedRasterSupersampledForTarget(shown: IPdfShownRaster, pageNumber: TPageNumber) {
        const currentScale = viewport.getPageRenderScale(pageNumber);
        if (
            shown.targetViewRotation !== (options.viewRotation?.value ?? 0) ||
            !isRasterScaleCurrent(shown.targetOutputScale, options.outputScale.value) ||
            shown.quality.intent !== 'settled' ||
            shown.quality.wasClamped ||
            !shown.quality.paintsAnnotations ||
            shown.render.hasNoZoomAnnotations !== false ||
            shown.render.paintCompleted !== true ||
            Boolean(shown.render.annotationInput?.nativeAnnotationAppearance) ||
            rotationPreviewCanvases.has(pageNumber) ||
            isAwaitingRotationRevision(pageNumber)
        ) {
            return false;
        }
        if (
            !Number.isFinite(currentScale) ||
            currentScale <= 0 ||
            shown.targetScale < currentScale * (1 - PDF_RASTER_SCALE_RELATIVE_TOLERANCE) ||
            shown.targetScale > currentScale * PDF_RASTER_SUPERSAMPLE_REUSE_MAX_RATIO
        ) {
            return false;
        }
        const grid = targetPixelGrid(pageNumber);
        const canvas = shown.render.canvas;
        return canvas.width >= grid.pixelWidth && canvas.height >= grid.pixelHeight && !exceedsSupersampleLimit(canvas, grid);
    }
    function isCommittedVisual(pageNumber: TPageNumber) {
        const shown = pageResources.get(pageNumber).shown;
        return (
            shown !== null &&
            isPagePainted(pageNumber) &&
            pageRenderer.isAnnotationInputCurrent(pageNumber, shown.render.annotationInput) &&
            shown.documentToken === getRenderDocumentToken() &&
            shown.version === renderVersion &&
            (isRasterTargetCurrent(shown, pageNumber) || isCommittedRasterSupersampledForTarget(shown, pageNumber))
        );
    }
    function getCommittedRender(pageNumber: TPageNumber) {
        return isCommittedVisual(pageNumber) ? (pageResources.get(pageNumber).shown?.render ?? null) : null;
    }
    // Share or downsample the committed page when only its zoom changed.
    function resolveReusableCommittedRender(pageNumber: TPageNumber, renderOptions: IRenderVisiblePagesOptions, outputScale: number) {
        const shown = pageResources.get(pageNumber).shown;
        const render = shown?.render;
        const intent = renderOptions.contentIntent;
        if (
            !shown ||
            !render ||
            shown.quality.intent !== 'settled' ||
            (!shown.quality.wasClamped && !render.preferDetail) ||
            !shown.quality.paintsAnnotations ||
            (intent !== undefined && intent !== 'full-visible') ||
            renderOptions.annotationCommit ||
            renderOptions.forceRerender === true ||
            // A NoZoom appearance stays fixed on screen. A failed annotation
            // read also rules out sharing until the next successful paint.
            render.hasNoZoomAnnotations !== false ||
            render.paintCompleted !== true ||
            render.annotationInput?.nativeAnnotationAppearance ||
            rotationPreviewCanvases.has(pageNumber) ||
            isAwaitingRotationRevision(pageNumber) ||
            !isPagePainted(pageNumber) ||
            shown.documentToken !== getRenderDocumentToken() ||
            shown.version !== renderVersion ||
            shown.targetViewRotation !== (options.viewRotation?.value ?? 0) ||
            !isRasterScaleCurrent(outputScale, shown.targetOutputScale) ||
            !pageRenderer.isAnnotationInputCurrent(pageNumber, render.annotationInput)
        ) {
            return null;
        }
        // Shrinking far enough to release the oversized backing store still
        // permits copying its pixels into the new, smaller grant.
        return render.preferDetail && exceedsSupersampleLimit(render.canvas, targetPixelGrid(pageNumber))
            ? { downsampleCanvasOf: render }
            : { reuseCanvasOf: render };
    }
    function getPageRasterState(pageNumber: TPageNumber): TPdfPageRasterState {
        const { job, shown } = pageResources.get(pageNumber);
        if (job?.rasterState === 'in-flight' || job?.rasterState === 'failed') {
            return isRasterTargetCurrent(job, pageNumber) ? job.rasterState : 'stale-scale';
        }
        if (isCommittedVisual(pageNumber)) {
            return 'current';
        }
        return shown ? 'stale-scale' : 'absent';
    }
    function isViewportRasterDemanded(pageNumber: TPageNumber, lane?: TPdfRasterLane) {
        const demand = viewport.demand.value;
        const mandatory = demand.mandatoryRaster?.range;
        return (
            demand.operational &&
            (demand.currentPage === pageNumber ||
                demand.residentPages.includes(pageNumber) ||
                Boolean(mandatory && pageNumber >= mandatory.start && pageNumber <= mandatory.end) ||
                lane === 'navigation-target')
        );
    }
    function isPreparedRasterCurrent(prepared: IPreparedViewportRaster) {
        const pageNumber = prepared.job.demand.pageNumber;
        const { job, shown } = pageResources.get(pageNumber);
        // A wanted job implies its render version: a new version clears every job.
        return (
            !prepared.signal.aborted &&
            job === prepared.job &&
            !isStretchSuspendedJob(pageNumber, prepared.job) &&
            // A reused canvas must still be that raster, unturned by a rotation preview.
            (!prepared.reusedRender ||
                ((shown?.render === prepared.reusedRender || shown?.render === prepared.render) &&
                    !rotationPreviewCanvases.has(pageNumber) &&
                    !isAwaitingRotationRevision(pageNumber))) &&
            (isRasterTargetCurrent(prepared.job, pageNumber) || isStretchFirstPaintReusable(pageNumber, prepared.job)) &&
            documentSession.pdfDocument.value !== null &&
            (prepared.job.renderOptions.annotationCommit?.isCurrent() ??
                pageRenderer.isAnnotationInputCurrent(prepared.job.demand.pageNumber, prepared.render.annotationInput)) &&
            activeRasterScheduler === documentSession.rasterScheduler &&
            prepared.job.demand.documentFence === activeRasterScheduler?.documentFence &&
            prepared.container.isConnected !== false &&
            prepared.container.dataset.page === String(prepared.job.demand.pageNumber) &&
            prepared.canvasHost.closest('.page_container') === prepared.container &&
            !isCanvasContextLost(prepared.render.canvas) &&
            isViewportRasterDemanded(prepared.job.demand.pageNumber, prepared.job.demand.lane)
        );
    }
    const canvasFence = (job: IPdfRasterJob, demand: IPdfRasterDemand) => ({
        openSurfaceGeneration: job.renderOptions.openSurfaceGeneration ?? 0,
        documentRevision: job.renderOptions.openSurfaceRevision ?? documentSession.openSurfaceRevision,
        requestId: job.requestId,
        pageNumber: demand.pageNumber,
    });
    const viewportRasterTarget: IPdfRasterRenderTarget<IPreparedViewportRaster> = {
        id: viewportRasterSourceId,
        acceptsBoundedGrant: isConstrainedOrSoftwareGpu,
        async prepare(demand, page, signal, captureSettlement, reserveAdditionalBytes, prepareContext) {
            const job = pageResources.get(demand.pageNumber).job;
            const target = getMountedRasterTarget(demand.pageNumber);
            if (job?.demand.renderKey !== demand.renderKey || !target || documentSession.pdfDocument.value === null) {
                return null;
            }
            const shouldContinue = () =>
                !signal.aborted &&
                pageResources.get(demand.pageNumber).job === job &&
                !isStretchSuspendedJob(demand.pageNumber, job) &&
                (isRasterTargetCurrent(job, demand.pageNumber) || isStretchFirstPaintReusable(demand.pageNumber, job)) &&
                (job.renderOptions.annotationCommit?.isCurrent() ?? true) &&
                isViewportRasterDemanded(demand.pageNumber, job.demand.lane);
            // Declined up front on everything a start would check, so a
            // cancellation the scheduler sees later is a coordinator pre-emption.
            if (!shouldContinue()) {
                return null;
            }
            pageResources.beginRaster(demand.pageNumber, job, target.container);
            const sourceMaxPixels = resolvePdfRasterSourceMaxPixels(options.rasterDisplayProfile.value, demand.pageNumber);
            let reservedAppearanceBytes = 0;
            const reserveAppearanceBytes = (bytes: number) => {
                const charged = Math.max(0, Math.ceil(3 * bytes));
                reservedAppearanceBytes = Math.max(reservedAppearanceBytes, charged);
                reserveAdditionalBytes(charged);
            };
            const metric = documentSession.pageMetrics.value[demand.pageNumber - 1];
            const layoutViewport =
                metric &&
                projectPdfPageMetricForView(
                    {
                        width: metric.width * job.targetScale,
                        height: metric.height * job.targetScale,
                    },
                    job.targetViewRotation,
                );
            const reusable = resolveReusableCommittedRender(demand.pageNumber, job.renderOptions, job.targetOutputScale);
            const effectiveMaxCanvasPixels =
                prepareContext?.maxGrantedPixels === undefined
                    ? job.renderOptions.maxCanvasPixels
                    : job.renderOptions.maxCanvasPixels === undefined
                      ? prepareContext.maxGrantedPixels
                      : Math.min(job.renderOptions.maxCanvasPixels, prepareContext.maxGrantedPixels);
            const hasReplacementGrant =
                prepareContext?.readReplacementGrantBytes !== undefined || prepareContext?.replacementGrantBytes !== undefined;
            let postAnnotationBudgetDowngraded = false;
            const resolvePostAnnotationMaxCanvasPixels = !hasReplacementGrant
                ? undefined
                : () => {
                      if (reservedAppearanceBytes <= 0) {
                          return effectiveMaxCanvasPixels;
                      }
                      const activeGrantBytes = prepareContext.readReplacementGrantBytes?.() ?? prepareContext.replacementGrantBytes!;
                      const remainingBasePixels = Math.max(1, Math.floor((activeGrantBytes - reservedAppearanceBytes) / 4));
                      const nextMaxPixels =
                          effectiveMaxCanvasPixels === undefined
                              ? remainingBasePixels
                              : Math.min(effectiveMaxCanvasPixels, remainingBasePixels);
                      if (nextMaxPixels < Math.ceil(job.demand.estimatedPixels)) {
                          postAnnotationBudgetDowngraded = true;
                      }
                      return nextMaxPixels;
                  };
            const annotationCommit = job.renderOptions.annotationCommit;
            const render = await canvasRenderer.prepareCanvasRender(page, job.targetScale, {
                ...job.renderOptions,
                ...(effectiveMaxCanvasPixels === undefined ? {} : { maxCanvasPixels: effectiveMaxCanvasPixels }),
                ...(resolvePostAnnotationMaxCanvasPixels === undefined ? {} : { resolvePostAnnotationMaxCanvasPixels }),
                ...reusable,
                ...(!annotationCommit && !job.renderOptions.forceRerender && job.renderOptions.contentIntent !== 'canvas-only-refine'
                    ? {
                          restoreCanvas: (width: number, height: number) =>
                              rasterCache.take(
                                  demand.pageNumber,
                                  retainedRasterKey(demand.pageNumber, job.targetScale, job.targetOutputScale),
                                  width,
                                  height,
                              ),
                      }
                    : {}),
                ...(annotationCommit
                    ? {
                          annotationInput: () => annotationCommit.prepare(page, captureSettlement, signal, reserveAppearanceBytes),
                      }
                    : {}),
                hiddenAnnotationIds: () => pageRenderer.canvasHiddenAnnotationIds.value,
                ...(sourceMaxPixels === null ? {} : { sourceMaxPixels }),
                onContextLost: (canvas) => watchPendingContextRestore(demand.pageNumber, canvas),
                onRenderStall: (payload) => handlePageRenderStall(payload),
                pageRenderCoordination: {
                    owner: viewportRasterSourceId,
                    priority: 100,
                    signal,
                    shouldStart: shouldContinue,
                    shouldContinue,
                    captureSettlement,
                    reserveAppearanceBytes,
                },
            });
            // A reused render owns nothing until it commits.
            const reusedRender = render && render.canvas === reusable?.reuseCanvasOf?.canvas ? reusable.reuseCanvasOf : undefined;
            if (!render || !shouldContinue()) {
                if (render && !reusedRender) {
                    canvasRenderer.cleanupCanvasRenderResult(render);
                }
                return null;
            }
            const fullBackdropGrant = render.preferDetail && (prepareContext?.maxGrantedPixels ?? 0) >= LARGE_CONTENT_BACKDROP_PIXELS;
            const isBudgetDowngraded =
                !reusedRender && ((prepareContext?.budgetDowngraded === true && !fullBackdropGrant) || postAnnotationBudgetDowngraded);
            const currentShownRender = pageResources.get(demand.pageNumber).shown?.render;
            if (
                job.renderOptions.contentIntent === 'canvas-only-refine' &&
                isBudgetDowngraded &&
                currentShownRender &&
                render.canvas.width * render.canvas.height <= currentShownRender.canvas.width * currentShownRender.canvas.height
            ) {
                if (prepareContext?.availableBytesBeforeRender !== undefined) {
                    budgetDowngradedWatermarkByPage.set(
                        demand.pageNumber,
                        Math.max(budgetDowngradedWatermarkByPage.get(demand.pageNumber) ?? 0, prepareContext.availableBytesBeforeRender),
                    );
                }
                if (!reusedRender) {
                    canvasRenderer.cleanupCanvasRenderResult(render);
                }
                return null;
            }
            render.layoutViewport = layoutViewport;
            if (render.hasNoZoomAnnotations === undefined) {
                const parsedAnnotations = await withPageStageTimeout(
                    getParsedPageAnnotations(page),
                    {
                        pageNumber: demand.pageNumber,
                        stage: 'canvas-prepare',
                        timeoutMs: resolvePdfPageRenderTimeoutMs(),
                    },
                    shouldContinue,
                    undefined,
                    (payload) => handlePageRenderStall(payload),
                    undefined,
                    signal,
                ).catch(() => null);
                render.hasNoZoomAnnotations =
                    parsedAnnotations === null
                        ? undefined
                        : parsedAnnotations.some((annotation) => ((annotation.annotationFlags ?? 0) & PDF_ANNOTATION_FLAG_NO_ZOOM) !== 0);
            }
            return {
                job,
                ...target,
                signal,
                render,
                reusedRender,
                ...(isBudgetDowngraded ? { budgetDowngraded: true } : {}),
                ...(prepareContext?.availableBytesBeforeRender === undefined
                    ? {}
                    : { availableBytesBeforeRender: prepareContext.availableBytesBeforeRender }),
            };
        },
        reusesRaster: (prepared) => prepared.render.paintCompleted === true,
        start: (prepared) => prepared.render.startRender(),
        additionalResourceBytes: (prepared) => prepared.render.additionalResourceBytes,
        grantedPixels: (prepared) => prepared.render.grantedPixels,
        onRenderStall: (payload) => handlePageRenderStall(payload),
        // A failed render stays failed, keeping any old canvas, until the next
        // demand change or the user's Retry; a declined one waits for the
        // change that made it stale, such as a mount, a zoom or a new revision.
        onRenderUncommitted(outcome) {
            const demand = outcome.demand;
            const pageNumber = demand.pageNumber;
            const job = pageResources.get(pageNumber).job;
            if (job?.demand.renderKey !== demand.renderKey) {
                return;
            }
            pageResources.setJobState(pageNumber, job, outcome.status === 'failed' ? 'failed' : 'absent');
            markPageStateChanged(pageNumber);
            if (outcome.status !== 'failed') {
                return;
            }
            initialVisual.handlePageRasterFailed(canvasFence(job, demand), getErrorMessage(outcome.error));
            pageRenderer.presentPageRenderFailure(
                pageNumber,
                outcome.error,
                () => cancelInFlightRenders().then(() => renderVisiblePages(singlePageRange(pageNumber), { bufferOverride: 0 })),
                () =>
                    demand.lane === 'navigation-target' ||
                    (viewport.viewportWork.activeWorkKind.value !== 'navigation' &&
                        viewport.demand.value.requiredPages.includes(pageNumber)),
            );
        },
        async commit(prepared, demand, commitRaster) {
            if (!isPreparedRasterCurrent(prepared) || prepared.job.demand !== demand) {
                if (isCanvasContextLost(prepared.render.canvas)) {
                    scheduleRecoveryAfterInFlightContextLoss(demand.pageNumber, prepared.render);
                }
                return false;
            }
            const pageNumber = demand.pageNumber;
            if (rotationPreviewCanvases.has(pageNumber)) {
                const pageRect = prepared.container.getBoundingClientRect();
                const canvasAspect = prepared.render.canvas.width / prepared.render.canvas.height;
                const pageAspect = pageRect.width / pageRect.height;
                if (
                    !Number.isFinite(canvasAspect) ||
                    !Number.isFinite(pageAspect) ||
                    canvasAspect <= 0 ||
                    pageAspect <= 0 ||
                    Math.abs(Math.log(canvasAspect / pageAspect)) > 0.08
                ) {
                    // The source may still be the pre-mutation PDF while the
                    // new page metrics and Fit Width scale are already active.
                    // Keep the rotated old raster in place until an
                    // aspect-correct raster from the replacement revision is
                    // ready; never expose the interim stretched canvas.
                    return false;
                }
            }
            const previous = pageResources.get(pageNumber).shown;
            const previousRender = previous?.render;
            // The one accepted publication: raster, layer state and residency together.
            const publishRaster: TPdfRasterPublication = (layers) => {
                if (!isPreparedRasterCurrent(prepared)) {
                    return false;
                }
                const annotationCommit = prepared.job.renderOptions.annotationCommit;
                if (annotationCommit) {
                    annotationCommit.commit();
                    delete prepared.job.renderOptions.annotationCommit;
                }
                const isBudgetDowngradedReplacement = prepared.budgetDowngraded === true && prepared.render.wasClamped;
                if (
                    !pageResources.publish(pageNumber, prepared.job, {
                        render: prepared.render,
                        quality: resolvePdfCommittedRasterQuality(
                            prepared.render,
                            isBudgetDowngradedReplacement ? 'budget-limited' : 'settled',
                        ),
                        container: prepared.container,
                        documentToken: getRenderDocumentToken(),
                        version: renderVersion,
                        layers,
                    })
                ) {
                    return false;
                }
                detailRaster.handleBaseCommit(pageNumber, prepared.render);
                canvasRenderer.applyContainerUserUnit(prepared.container, prepared.render.userUnit);
                canvasRenderer.mountCanvas(prepared.canvasHost, prepared.render.canvas, previousRender?.canvas);
                if (!commitRaster()) {
                    return false;
                }
                pageRenderer.clearPageRenderFailure(pageNumber);
                retriedContextLostPages.delete(pageNumber);
                clearPendingContextRestore(pageNumber);
                watchShownPageCanvases(pageNumber, prepared.render);
                // Background pages must not displace a scale the reader just saw.
                const invalidated = annotationCommit || prepared.job.renderOptions.forceRerender;
                if (invalidated) {
                    rasterCache.delete(pageNumber);
                }
                if (
                    previous &&
                    previous.render.canvas !== prepared.render.canvas &&
                    (invalidated || pageNumber !== viewport.currentPage.value || !retainPage(pageNumber, previous))
                ) {
                    canvasRenderer.cleanupCanvasRenderResult(previous.render);
                }
                if (isBudgetDowngradedReplacement) {
                    const watermark = prepared.availableBytesBeforeRender ?? readAvailableSurfaceBytes();
                    budgetDowngradedWatermarkByPage.set(pageNumber, watermark);
                    if (readAvailableSurfaceBytes() > watermark) {
                        queueFrame();
                    }
                } else {
                    budgetDowngradedWatermarkByPage.delete(pageNumber);
                }
                if (prepared.job.renderOptions.contentIntent === 'canvas-only-refine') {
                    queueFrame();
                }
                clearPageRotationPreview(pageNumber, false);
                if (!prepared.render.wasClamped) {
                    viewport.zoomPresentation.painted(pageNumber);
                }
                reportMountedVisual(prepared.job);
                return true;
            };
            await pageRenderer.renderCommittedPageLayers(
                {
                    pageNumber,
                    container: prepared.container,
                    renderResult: prepared.render,
                    signal: prepared.signal,
                    renderOptions: prepared.job.renderOptions,
                },
                publishRaster,
            );
            // Accepted only through its publication receipt.
            const accepted = pageResources.get(pageNumber).shown?.render === prepared.render;
            if (!accepted && isCanvasContextLost(prepared.render.canvas)) {
                scheduleRecoveryAfterInFlightContextLoss(pageNumber, prepared.render);
            }
            return accepted;
        },
        discard(prepared) {
            if (pageResources.get(prepared.job.demand.pageNumber).shown?.render === prepared.render) {
                return;
            }
            if (!prepared.reusedRender) {
                canvasRenderer.cleanupCanvasRenderResult(prepared.render);
            }
        },
        release(pageNumber, reason) {
            if (
                reason === 'surface-budget-eviction' ||
                reason === 'source-released' ||
                reason === 'scheduler-disposed' ||
                (!isStretchAndSettleActive() && !isViewportRasterDemanded(pageNumber))
            ) {
                clearAuthoritativePage(pageNumber, false, {
                    retainPixels: reason !== 'surface-budget-eviction',
                });
            }
        },
        retains: (pageNumber) =>
            isViewportRasterDemanded(pageNumber) ||
            (isStretchAndSettleActive() && viewport.demand.value.operational && pageResources.get(pageNumber).shown !== null),
    };
    function buildViewportRasterJobs(
        range: PdfUi.IPageRange,
        renderOptions: IRenderVisiblePagesOptions,
        scheduler: IPdfPageRasterScheduler,
        preserveStretchFirstPaint = false,
    ) {
        const buffer = renderOptions.bufferOverride ?? options.bufferPages.value;
        const override = renderOptions.renderWindowOverride;
        const start = Math.max(1, Math.min(range.start, range.start - buffer, override?.start ?? range.start));
        const end = Math.min(documentSession.numPages.value, Math.max(range.end, range.end + buffer, override?.end ?? range.end));
        const outputScale = options.outputScale.value;
        const jobs: IPdfRasterJob[] = [];
        const pageNumbers = resolvePdfRasterJobPages({
            start,
            end,
            totalPages: documentSession.numPages.value,
            explicitPages: renderOptions.rasterDemandPages,
        }).map(toPageNumber);
        const destinationPage = viewport.demand.value.destinationPage;
        const anchorStart =
            destinationPage !== null && destinationPage >= range.start && destinationPage <= range.end ? destinationPage : range.start;
        const resolveJobOrdinal = (pageNumber: TPageNumber, visible: boolean, distance: number) =>
            visible
                ? pageNumber >= anchorStart
                    ? pageNumber - anchorStart
                    : range.end - anchorStart + 1 + (anchorStart - pageNumber)
                : distance;
        for (const pageNumber of pageNumbers) {
            if (isAwaitingRotationRevision(pageNumber)) {
                continue;
            }
            const scale = viewport.getPageRenderScale(pageNumber);
            const estimatedCssDimensions = viewport.getPageEstimatedCssDimensions(pageNumber);
            const visible = pageNumber >= range.start && pageNumber <= range.end;
            const distance = Math.min(Math.abs(pageNumber - range.start), Math.abs(pageNumber - range.end));
            const lane: TPdfRasterLane = visible
                ? renderOptions.authoritativeRaster === true
                    ? 'navigation-target'
                    : 'viewport-visible'
                : viewport.demand.value.requiredPages.includes(pageNumber)
                  ? 'viewport-visible'
                  : distance <= 1
                    ? 'viewport-nearby'
                    : 'prefetch';
            const rasterKey = (intent: string, opts: IRenderVisiblePagesOptions) =>
                `${renderVersion}:${pageNumber}:${outputScale}:${options.viewRotation?.value ?? 0}:${getRenderDocumentToken()}:${intent}:${opts.maxCanvasPixels ?? ''}:${opts.openSurfaceGeneration ?? ''}:${opts.openSurfaceRevision ?? ''}:${opts.annotationCommit?.signature ?? pageRenderer.annotationPaintIdentity(pageNumber)}`;
            const wantedJob = pageResources.get(pageNumber).job;
            const isFirstPaint = (intent: string) => intent === 'canvas-only-buffer' || intent === 'full-visible';
            const wantedIntent = wantedJob?.renderOptions.contentIntent ?? 'full-visible';
            const reuseInFlightFirstPaint =
                wantedJob?.rasterState === 'in-flight' &&
                !isPagePainted(pageNumber) &&
                isFirstPaint(wantedIntent) &&
                isFirstPaint(renderOptions.contentIntent ?? 'full-visible') &&
                !renderOptions.forceRerender &&
                !renderOptions.prioritizeTextLayer &&
                !renderOptions.annotationCommit &&
                wantedJob.rasterIdentity === rasterKey(wantedIntent, renderOptions) &&
                isRasterTargetCurrent(wantedJob, pageNumber) &&
                isSameSchedulerDocumentFence(wantedJob.demand.documentFence, scheduler.documentFence) &&
                (wantedJob.renderOptions.annotationCommit?.isCurrent() ?? true);
            if ((preserveStretchFirstPaint && isStretchFirstPaintReusable(pageNumber, wantedJob)) || reuseInFlightFirstPaint) {
                wantedJob!.demand = {
                    ...wantedJob!.demand,
                    lane,
                    ordinal: resolveJobOrdinal(pageNumber, visible, distance),
                };
                pageResources.want(pageNumber, wantedJob);
                jobs.push(wantedJob!);
                continue;
            }
            const deferOverviewTextLayer =
                lane === 'viewport-visible' &&
                !renderOptions.prioritizeTextLayer &&
                renderOptions.authoritativeRaster !== true &&
                !renderOptions.annotationCommit &&
                renderOptions.contentIntent === undefined &&
                !isPageInTextHydrationScope(pageNumber, range);
            const pageRenderOptions =
                lane === 'viewport-nearby' || lane === 'prefetch' || deferOverviewTextLayer
                    ? {
                          ...renderOptions,
                          contentIntent: 'canvas-only-buffer' as const,
                      }
                    : !renderOptions.annotationCommit &&
                        wantedJob?.renderOptions.annotationCommit?.isCurrent() &&
                        isRasterTargetCurrent(wantedJob, pageNumber)
                      ? wantedJob.renderOptions
                      : renderOptions;
            const committedRasterState = getPageRasterState(pageNumber);
            // A forced rerender replaces current pixels after content changes; it and a
            // deliberate navigation target also retry a page whose earlier raster failed.
            const rasterState =
                ((committedRasterState === 'current' || committedRasterState === 'failed') &&
                    (renderOptions.forceRerender === true || renderOptions.annotationCommit)) ||
                (committedRasterState === 'failed' && lane === 'navigation-target')
                    ? 'stale-scale'
                    : committedRasterState;
            const rasterIdentity = rasterKey(pageRenderOptions.contentIntent ?? 'full-visible', pageRenderOptions);
            // An in-flight raster is already scale-current within tolerance.
            // Keep its key so float drift in a recomputed fit cannot orphan it,
            // and keep a retained shown raster's key after deactivation so
            // returning to a warm tab promotes its existing resident instead of
            // scheduling a duplicate render.
            const shown = pageResources.get(pageNumber).shown;
            const retainedJob =
                wantedJob &&
                (rasterState === 'in-flight'
                    ? wantedJob.rasterIdentity === rasterIdentity
                    : rasterState === 'current' && renderOptions.contentIntent !== 'canvas-only-refine')
                    ? wantedJob
                    : undefined;
            const retainedShown =
                !retainedJob &&
                shown &&
                rasterState === 'current' &&
                renderOptions.contentIntent !== 'canvas-only-refine' &&
                isSameSchedulerDocumentFence(shown.demand.documentFence, scheduler.documentFence)
                    ? shown
                    : null;
            const requestId = retainedJob?.requestId ?? retainedShown?.requestId ?? ++visibleRenderRequestId;
            const sourceMaxPixels = resolvePdfRasterSourceMaxPixels(options.rasterDisplayProfile.value, pageNumber);
            const renderMaxPixels = pageRenderOptions.maxCanvasPixels ?? performanceProfile.settledMaxCanvasPixels;
            const effectiveMaxPixels = sourceMaxPixels === null ? renderMaxPixels : Math.min(renderMaxPixels, sourceMaxPixels);
            const boundedDimensions = resolveBoundedRasterDimensions({
                width: estimatedCssDimensions.width * outputScale,
                height: estimatedCssDimensions.height * outputScale,
                maxPixels: effectiveMaxPixels,
                maxDimension: performanceProfile.settledMaxCanvasDimension,
            });
            // Reserve the backdrop we intend to keep. Charging the full
            // zoomed sheet here can evict useful pages before preparation
            // reconciles the grant against the unchanged canvas.
            const backdrop =
                !retainedJob && !retainedShown && shown?.render.preferDetail
                    ? resolveReusableCommittedRender(pageNumber, pageRenderOptions, outputScale)?.reuseCanvasOf?.canvas
                    : undefined;
            const demand: IPdfRasterDemand = {
                consumerGeneration: renderVersion,
                documentFence: scheduler.documentFence,
                estimatedPixels:
                    retainedJob?.demand.estimatedPixels ??
                    retainedShown?.demand.estimatedPixels ??
                    (backdrop ? Math.min(effectiveMaxPixels, backdrop.width * backdrop.height) : boundedDimensions.pixels),
                lane,
                ordinal: resolveJobOrdinal(pageNumber, visible, distance),
                pageNumber,
                renderKey:
                    retainedJob?.demand.renderKey ?? retainedShown?.demand.renderKey ?? `${rasterIdentity}:${String(scale)}:${requestId}`,
                retention: 'render-cache',
            };
            const existing =
                rasterState === 'in-flight' || (rasterState === 'current' && pageRenderOptions.contentIntent !== 'canvas-only-refine')
                    ? retainedJob
                    : undefined;
            const job: IPdfRasterJob = existing ?? {
                requestId,
                demand,
                rasterIdentity,
                rasterState: rasterState === 'in-flight' ? 'absent' : rasterState,
                renderOptions: pageRenderOptions,
                targetOutputScale: outputScale,
                targetScale: scale,
                targetViewRotation: options.viewRotation?.value ?? 0,
            };
            if (!existing) {
                jobEqualizePageWidths.set(job, options.equalizePageWidths?.value === true);
            }
            Object.assign(job.demand, demand);
            job.renderOptions = pageRenderOptions;
            job.targetOutputScale = outputScale;
            job.targetScale = scale;
            if (rasterState !== 'in-flight') {
                job.rasterState = rasterState;
            }
            pageResources.want(pageNumber, job);
            jobs.push(job);
        }
        return jobs;
    }
    function renderVisiblePages(
        range: PdfUi.IPageRange,
        options: IRenderVisiblePagesOptions & { annotationCommit: NonNullable<IRenderVisiblePagesOptions['annotationCommit']> },
    ): Promise<Array<Awaited<ReturnType<IPdfPageRasterScheduler['request']>>> | undefined>;
    function renderVisiblePages(range: PdfUi.IPageRange, options?: IRenderVisiblePagesOptions): Promise<void>;
    function renderVisiblePages(range: PdfUi.IPageRange, requestedRenderOptions: IRenderVisiblePagesOptions = {}) {
        return runVisiblePageRender(range, requestedRenderOptions, false);
    }
    async function runVisiblePageRender(
        range: PdfUi.IPageRange,
        requestedRenderOptions: IRenderVisiblePagesOptions = {},
        abortIfStretchActive = false,
    ) {
        await pendingRasterCancellation;
        if (abortIfStretchActive && isStretchAndSettleActive()) {
            return;
        }
        const renderOptions =
            bindPdfOpenSurfaceRenderContext(requestedRenderOptions, {
                openSurfaceGeneration: documentSession.openSurfaceGeneration,
                openSurfaceRevision: documentSession.openSurfaceRevision,
            }) ?? {};
        if (renderOptions.contentIntent === 'layers-only-promotion') {
            return pageRenderer.renderLayerPromotions(range, renderOptions);
        }
        const document = documentSession.pdfDocument.value;
        if (!document || !rasterOperational.value) {
            return;
        }
        const didHydrateMetrics = await documentSession.ensurePageMetricsInRange(range.start, range.end);
        if (document !== documentSession.pdfDocument.value || !rasterOperational.value) {
            return;
        }
        if (didHydrateMetrics) {
            viewport.setupPagePlaceholders();
        }
        if (abortIfStretchActive && isStretchAndSettleActive()) {
            return;
        }
        const scheduler = documentSession.rasterScheduler;
        if (!scheduler || document !== documentSession.pdfDocument.value) {
            return;
        }
        activeRasterScheduler = scheduler;
        syncHeadroomSubscription(scheduler);
        const demand = viewport.demand.value;
        // The requested pages are built first, so each page has one wanted job.
        const requestedJobs = buildViewportRasterJobs(range, renderOptions, scheduler);
        const requestedPages = new Set(requestedJobs.map((job) => job.demand.pageNumber));
        const residentPages = demand.residentPages.filter((pageNumber) => !requestedPages.has(toPageNumber(pageNumber)));
        const residentJobs =
            renderOptions.suppressResidentRasterDemand !== true && demand.operational && residentPages.length
                ? buildViewportRasterJobs(
                      demand.visibleRange,
                      {
                          openSurfaceGeneration: documentSession.openSurfaceGeneration,
                          openSurfaceRevision: documentSession.openSurfaceRevision,
                          rasterDemandPages: residentPages,
                          renderWindowOverride: {
                              start: Math.min(...demand.residentPages),
                              end: Math.max(...demand.residentPages),
                          },
                      },
                      scheduler,
                  )
                : [];
        const builtPages = new Set([...requestedPages, ...residentJobs.map((job) => job.demand.pageNumber)]);
        const preservedRenderedJobs =
            renderOptions.preserveRenderedPages === true
                ? [...pageResources.resources]
                      .filter(([pageNumber, resource]) => resource.shown && !builtPages.has(pageNumber))
                      .flatMap(([pageNumber]) =>
                          buildViewportRasterJobs(
                              singlePageRange(pageNumber),
                              {
                                  ...renderOptions,
                                  bufferOverride: 0,
                                  rasterDemandPages: [pageNumber],
                                  renderWindowOverride: singlePageRange(pageNumber),
                              },
                              scheduler,
                          ),
                      )
                : [];
        const jobs = [
            ...residentJobs.filter(
                (job) =>
                    !renderOptions.retainOnlyCurrentResidentRaster ||
                    job.rasterState === 'current' ||
                    job.demand.lane === 'viewport-visible' ||
                    (job.rasterState === 'in-flight' && job.demand.lane === 'navigation-target'),
            ),
            ...preservedRenderedJobs.filter(
                (job) =>
                    !renderOptions.retainOnlyCurrentResidentRaster ||
                    job.rasterState === 'current' ||
                    (job.rasterState === 'in-flight' &&
                        (job.demand.lane === 'viewport-visible' || job.demand.lane === 'navigation-target')),
            ),
            ...requestedJobs,
        ];
        dropJobs(new Set(jobs));
        const schedulableJobs = jobs.filter((job) => job.rasterState !== 'failed');
        schedulableJobs
            .filter(
                (job) =>
                    job.rasterState === 'absent' ||
                    job.rasterState === 'stale-scale' ||
                    job.renderOptions.contentIntent === 'canvas-only-refine',
            )
            .forEach((job) => pageResources.setJobState(job.demand.pageNumber, job, 'in-flight'));
        if (!isStretchAndSettleActive() && !renderOptions.annotationCommit) {
            detailRaster.reconcile(demand.requiredPages.map(toPageNumber), true);
        }
        scheduler.setDemand({
            sourceId: viewportRasterSourceId,
            input: schedulableJobs.map((job) => job.demand),
            policy: {
                expand: (input: readonly IPdfRasterDemand[]) => input,
                compareWithinLane: (left: IPdfRasterDemand, right: IPdfRasterDemand) => left.ordinal - right.ordinal,
            },
            target: viewportRasterTarget,
        });
        const outcomes = await Promise.all(
            schedulableJobs
                .filter((job) => requestedPages.has(job.demand.pageNumber))
                .map((job) =>
                    scheduler.request({
                        sourceId: viewportRasterSourceId,
                        demand: job.demand,
                        target: viewportRasterTarget,
                    }),
                ),
        );
        const failed = outcomes.find((outcome) => outcome.status === 'failed');
        if (requestedRenderOptions.annotationCommit && failed?.status === 'failed') {
            throw failed.error;
        }
        if (renderOptions.prioritizeTextLayer === true) {
            await pageRenderer.promoteTextLayers([...requestedPages].filter((page) => page >= range.start && page <= range.end));
        }
        // The committed canvas is mounted synchronously, but the page
        // container's rendered class controls its visibility through Vue.
        // Do not release navigation readiness until that projection has
        // reached the DOM, otherwise scroll can expose the hidden canvas for
        // one compositor frame.
        await nextTick();
        return outcomes;
    }
    const pageRenderer = usePdfPageRenderer({
        container: options.viewerContainer,
        document: documentSession,
        viewport,
        isActive: rasterOperational,
        searchPageMatches: options.searchPageMatches,
        currentSearchMatch: options.currentSearchMatch,
        currentSearchMatchNavigationId: options.currentSearchMatchNavigationId,
        workingCopyPath: options.workingCopyPath,
        documentRevisionToken: options.documentRevisionToken,
        onRenderedPageStateChanged: (pageNumber) => {
            markPageStateChanged(pageNumber);
            // Reconcile search marks when a target text layer commits. The
            // renderer preserves the outgoing current mark while this target
            // is still hydrating, then clears it in the same refresh that paints
            // the target mark.
            applySearchHighlightsIfNeeded();
            queueFrame();
        },
        pageResources,
        getCommittedRender,
    });
    function bumpRenderVersion(
        reauthorizeCommittedCanvases = true,
        excludedPages: readonly number[] = documentSession.pendingPageMutationRevisionSwap?.invalidatedPages ??
            (documentSession.activeLoadPlan.isSelectiveReload && documentSession.activeLoadPlan.preserveVisibleContent
                ? (documentSession.activeLoadPlan.pagesToInvalidate ?? [])
                : []),
    ) {
        const previousVersion = renderVersion;
        renderVersion += 1;
        rasterCache.clear();
        pageResources.reauthorize(
            renderVersion,
            getRenderDocumentToken(),
            new Set(excludedPages.map((page) => requirePageNumber(page))),
            reauthorizeCommittedCanvases,
            previousVersion,
        );
        markPageStateChanged();
    }
    function dropJobs(keep: ReadonlySet<IPdfRasterJob> = new Set()) {
        for (const [pageNumber, resource] of [...pageResources.resources]) {
            if (resource.job && !keep.has(resource.job)) {
                pageResources.want(pageNumber, null);
            }
        }
    }
    async function cancelRasterDemand(cancelOptions?: { demoteResidents?: boolean }) {
        dropJobs();
        await Promise.all([activeRasterScheduler?.cancelSource(viewportRasterSourceId, cancelOptions), detailRaster.cancel(cancelOptions)]);
    }
    async function cancelInFlightRenders(cancelOptions?: { demoteResidents?: boolean }) {
        const cancellation = cancelRasterDemand(cancelOptions);
        bumpRenderVersion();
        await cancellation;
    }
    let pendingRasterCancellation = Promise.resolve();
    // A page this view holds repaints when its annotations do; any other page paints them when it mounts.
    const stopAnnotationPaintWatch = watch(
        () => [...pageResources.resources.keys()].map(pageRenderer.annotationPaintIdentity).join('\n'),
        queueFrame,
        { flush: 'post' },
    );
    // Persist-only revisions reauthorize pixels; replacement documents do not.
    // The load path nulls the document first, so authority tracks the last loaded document instead of the watcher's previous value.
    let canvasAuthority = {
        document: documentSession.pdfDocument.value,
        token: getRenderDocumentToken(),
    };
    const stopRevisionReauthorizationWatch = watch(
        [getRenderDocumentToken, documentSession.pdfDocument],
        ([token, document]) => {
            if (document === null) {
                return;
            }
            const previous = canvasAuthority;
            canvasAuthority = {
                document,
                token,
            };
            if (document === previous.document) {
                if (token !== previous.token) {
                    bumpRenderVersion(true, documentSession.pendingPageMutationRevisionSwap?.invalidatedPages ?? []);
                }
            } else if (previous.document !== null) {
                const plan = documentSession.activeLoadPlan;
                const preserved = plan.isSelectiveReload && plan.preserveVisibleContent;
                bumpRenderVersion(preserved, preserved ? (plan.pagesToInvalidate ?? []) : []);
            }
        },
        { flush: 'post' },
    );
    function clearPageRotationPreview(pageNumber: TPageNumber, restoreCanvasStyle: boolean) {
        const preview = rotationPreviewCanvases.get(pageNumber);
        if (!preview) {
            return;
        }
        if (restoreCanvasStyle && preview.canvas.isConnected) {
            if (preview.canvasStyle === null) {
                preview.canvas.removeAttribute('style');
            } else {
                preview.canvas.setAttribute('style', preview.canvasStyle);
            }
        }
        if (preview.container.dataset.pageMutationPreview === 'rotation') {
            if (preview.previousPreview === null) {
                delete preview.container.dataset.pageMutationPreview;
            } else {
                preview.container.dataset.pageMutationPreview = preview.previousPreview;
            }
        }
        rotationPreviewCanvases.delete(pageNumber);
    }
    function preparePageRotationPreview(pages: readonly number[], rotationDelta: 90 | 180 | 270) {
        const isQuarterTurn = rotationDelta === 90 || rotationDelta === 270;
        let preparedCount = 0;
        for (const candidate of pages) {
            if (!Number.isSafeInteger(candidate) || candidate < 1 || candidate > documentSession.numPages.value) {
                continue;
            }
            const pageNumber = requirePageNumber(candidate, documentSession.numPages.value);
            if (rotationPreviewCanvases.has(pageNumber)) {
                preparedCount += 1;
                continue;
            }
            const canvas = pageResources.get(pageNumber).shown?.render.canvas;
            const target = getMountedRasterTarget(pageNumber);
            if (!canvas || !target || !canvas.isConnected || !target.canvasHost.contains(canvas)) {
                continue;
            }
            const pageRect = target.container.getBoundingClientRect();
            if (pageRect.width <= 0 || pageRect.height <= 0) {
                continue;
            }
            detailRaster.clear(pageNumber);
            rotationPreviewCanvases.set(pageNumber, {
                canvas,
                container: target.container,
                canvasStyle: canvas.getAttribute('style'),
                previousPreview: target.container.dataset.pageMutationPreview ?? null,
            });
            Object.entries({
                position: 'absolute',
                left: '50%',
                top: '50%',
                width: `${isQuarterTurn ? pageRect.height : pageRect.width}px`,
                height: `${isQuarterTurn ? pageRect.width : pageRect.height}px`,
                transform: `translate(-50%, -50%) rotate(${rotationDelta}deg)`,
                'transform-origin': 'center center',
            }).forEach((entry) => canvas.style.setProperty(...entry, 'important'));
            target.container.dataset.pageMutationPreview = 'rotation';
            markPageStateChanged(pageNumber);
            preparedCount += 1;
        }
        if (preparedCount > 0) {
            queueFrame();
        }
        return preparedCount > 0;
    }
    function cancelPageRotationPreview(pages: readonly number[]) {
        let didCancel = false;
        for (const pageNumber of pages) {
            if (!Number.isSafeInteger(pageNumber) || pageNumber < 1) {
                continue;
            }
            const brandedPageNumber = requirePageNumber(pageNumber);
            if (!rotationPreviewCanvases.has(brandedPageNumber)) {
                continue;
            }
            clearPageRotationPreview(brandedPageNumber, true);
            markPageStateChanged(brandedPageNumber);
            didCancel = true;
        }
        if (didCancel) {
            queueFrame();
        }
        return didCancel;
    }
    function clearAuthoritativePage(
        pageNumber: TPageNumber,
        invalidateScheduler = true,
        clearOptions?: { retainPixels?: boolean; evictPageProxy?: boolean },
    ) {
        const retainPixels = clearOptions?.retainPixels ?? true;
        const evictPageProxy = clearOptions?.evictPageProxy ?? false;
        if (!retainPixels) {
            rasterCache.delete(pageNumber);
        }
        unwatchShownPageCanvases(pageNumber);
        clearPendingContextRestore(pageNumber);
        clearPageRotationPreview(pageNumber, true);
        detailRaster.clear(pageNumber);
        if (invalidateScheduler) {
            activeRasterScheduler?.invalidate({
                pages: [pageNumber],
                reason: 'viewport-page-released',
                sourceId: viewportRasterSourceId,
            });
        }
        const shown = pageResources.get(pageNumber).shown;
        if (shown && (!retainPixels || !retainPage(pageNumber, shown))) {
            canvasRenderer.cleanupCanvasRenderResult(shown.render);
        }
        pageRenderer.releasePageLayers(pageNumber);
        pageResources.release(pageNumber);
        budgetDowngradedWatermarkByPage.delete(pageNumber);
        getMountedRasterTarget(pageNumber)?.canvasHost.replaceChildren();
        if (evictPageProxy) {
            documentSession.evictPage(pageNumber);
        }
        deletePageStateVersion(pageNumber);
    }
    // Drops every page this view shows, with its rasters on the scheduler;
    // another view keeps its own, and the document owns the page cache.
    async function cleanupRenderedPages() {
        const release = activeRasterScheduler?.releaseSource(viewportRasterSourceId);
        mountedRasterTargets.clear();
        hadSearchHighlights = false;
        pointerInteractedPage = null;
        pageStateVersions.clear();
        retriedContextLostPages.clear();
        budgetDowngradedWatermarkByPage.clear();
        bumpRenderVersion();
        [...pageResources.resources.keys()].forEach((pageNumber) =>
            clearAuthoritativePage(pageNumber, false, { retainPixels: false, evictPageProxy: true }),
        );
        await Promise.all([release, detailRaster.release(), pageRenderer.cleanupAllLayers()]);
    }
    function isPageRenderFailed(pageNumber: TPageNumber) {
        void documentPageStateVersion.value;
        void pageStateVersions.get(pageNumber);
        const job = pageResources.get(pageNumber).job;
        return job?.rasterState === 'failed' && job.demand.consumerGeneration === renderVersion;
    }
    function isPageVisualReady(pageNumber: TPageNumber) {
        return isCommittedVisual(pageNumber) || detailRaster.hasCurrentCoverage(pageNumber);
    }
    function reportMountedVisual(job: IPdfRasterJob) {
        initialVisual.handlePageCanvasMounted(canvasFence(job, job.demand));
        const mandatory = viewport.demand.value.mandatoryRaster;
        if (mandatory && isMandatoryRasterSettled(mandatory.range, renderVersion)) {
            viewport.settleMandatoryRaster(mandatory.id, true);
        }
    }
    // Unsettled only while a range page this pass could paint (mounted, given a job, not failed) has no
    // pixels at the current scale, as when Fit Width moved the scale under it; a retired version settles.
    function isMandatoryRasterSettled(range: PdfUi.IPageRange, version: number) {
        const pages = Array.from(
            { length: Math.max(0, Math.min(range.end, documentSession.numPages.value) - range.start + 1) },
            (_, index) => toPageNumber(range.start + index),
        );
        return (
            version !== renderVersion ||
            pages.every(
                (page) =>
                    !getMountedRasterTarget(page) ||
                    isPageVisualReady(page) ||
                    isPageRenderFailed(page) ||
                    isAwaitingRotationRevision(page),
            )
        );
    }
    let frameId: number | null = null;
    let movingClipFrames = 0;
    let pendingFrameKind: 'none' | 'detail' | 'demand' = 'none';
    let disposed = false;
    let mandatoryDemandTaskId: number | null = null;
    let promotionScrollSettleController: AbortController | null = null;
    function cancelPromotionScrollSettleWait() {
        promotionScrollSettleController?.abort();
        promotionScrollSettleController = null;
    }
    const shownCanvasContextDisposers = new Map<TPageNumber, () => void>();
    const pendingContextRestoreDisposers = new Map<TPageNumber, () => void>();
    const retriedContextLostPages = new Set<TPageNumber>();
    let hiddenSinceMs: number | null = typeof document !== 'undefined' && document.visibilityState === 'hidden' ? Date.now() : null;
    let wasFrozen = false;
    let pendingVisibilityReconcile = false;
    function unwatchShownPageCanvases(pageNumber: TPageNumber) {
        shownCanvasContextDisposers.get(pageNumber)?.();
        shownCanvasContextDisposers.delete(pageNumber);
    }
    function clearPendingContextRestore(pageNumber: TPageNumber) {
        pendingContextRestoreDisposers.get(pageNumber)?.();
        pendingContextRestoreDisposers.delete(pageNumber);
    }
    function watchPendingContextRestore(pageNumber: TPageNumber, canvas: HTMLCanvasElement) {
        if (disposed) {
            return;
        }
        if (typeof document !== 'undefined' && document.visibilityState === 'hidden') {
            pendingVisibilityReconcile = true;
            return;
        }
        clearPendingContextRestore(pageNumber);
        const dispose = watchCanvasContextRestore(canvas, () => {
            if (disposed) {
                return;
            }
            clearPendingContextRestore(pageNumber);
            if (typeof document !== 'undefined' && document.visibilityState === 'hidden') {
                pendingVisibilityReconcile = true;
                return;
            }
            queueFrame();
        });
        pendingContextRestoreDisposers.set(pageNumber, dispose);
    }
    function scheduleRecoveryAfterInFlightContextLoss(pageNumber: TPageNumber, render: IPdfLayerRenderResult) {
        if (disposed) {
            return;
        }
        if (typeof document !== 'undefined' && document.visibilityState === 'hidden') {
            pendingVisibilityReconcile = true;
            return;
        }
        if (isNativeCanvas2dContextLost(render.canvas)) {
            watchPendingContextRestore(pageNumber, render.canvas);
            return;
        }
        if (!retriedContextLostPages.has(pageNumber)) {
            retriedContextLostPages.add(pageNumber);
            queueFrame();
        }
    }
    function watchShownPageCanvases(pageNumber: TPageNumber, render: IPdfLayerRenderResult) {
        unwatchShownPageCanvases(pageNumber);
        const dispose = watchCanvasContextLoss(render.canvas, () => {
            if (disposed || pageResources.get(pageNumber).shown?.render !== render) {
                return;
            }
            markPageStateChanged(pageNumber);
            clearAuthoritativePage(pageNumber, true, { retainPixels: false, evictPageProxy: false });
            if (typeof document !== 'undefined' && document.visibilityState === 'hidden') {
                pendingVisibilityReconcile = true;
                return;
            }
            queueFrame();
        });
        shownCanvasContextDisposers.set(pageNumber, dispose);
    }
    function recoverAfterDocumentResume(forceRevalidate: boolean) {
        if (disposed) {
            return;
        }
        if (typeof document !== 'undefined' && document.visibilityState === 'hidden') {
            hiddenSinceMs ??= Date.now();
            if (forceRevalidate) {
                wasFrozen = true;
            }
            return;
        }
        const hiddenDurationMs = hiddenSinceMs === null ? 0 : Date.now() - hiddenSinceMs;
        hiddenSinceMs = null;
        const shouldRevalidateShown = forceRevalidate || wasFrozen || hiddenDurationMs >= BACKGROUND_CANVAS_REVALIDATE_MS;
        wasFrozen = false;
        retriedContextLostPages.clear();

        let needsReconcile = pendingVisibilityReconcile;
        pendingVisibilityReconcile = false;
        if (pendingContextRestoreDisposers.size > 0) {
            [...pendingContextRestoreDisposers.keys()].forEach(clearPendingContextRestore);
            needsReconcile = true;
        }

        for (const [pageNumber, resource] of [...pageResources.resources]) {
            if (resource.shown && isCanvasContextLost(resource.shown.render.canvas)) {
                markPageStateChanged(pageNumber);
                clearAuthoritativePage(pageNumber, true, { retainPixels: false, evictPageProxy: false });
                needsReconcile = true;
            }
        }

        const hasShownRaster = [...pageResources.resources.values()].some((resource) => resource.shown !== null);
        if (shouldRevalidateShown && !hasShownRaster) {
            rasterCache.clear();
        }
        if (shouldRevalidateShown && hasShownRaster) {
            detailRaster.revalidateAll();
            bumpRenderVersion(false);
            needsReconcile = true;
        }

        if (needsReconcile) {
            queueFrame();
        }
    }
    const handleVisibilityChange = () => {
        if (typeof document === 'undefined') {
            return;
        }
        if (document.visibilityState === 'hidden') {
            hiddenSinceMs ??= Date.now();
            return;
        }
        recoverAfterDocumentResume(false);
    };
    const handleDocumentFreeze = () => {
        wasFrozen = true;
    };
    const handleDocumentResume = () => {
        recoverAfterDocumentResume(true);
    };
    const handlePageShow = (event: PageTransitionEvent) => {
        if (event.persisted) {
            recoverAfterDocumentResume(true);
        }
    };
    if (typeof document !== 'undefined') {
        document.addEventListener('visibilitychange', handleVisibilityChange);
        document.addEventListener('freeze', handleDocumentFreeze);
        document.addEventListener('resume', handleDocumentResume);
    }
    if (typeof window !== 'undefined') {
        window.addEventListener('pageshow', handlePageShow);
    }
    function queueMandatoryDemandTask() {
        if (disposed || mandatoryDemandTaskId !== null) {
            return;
        }
        mandatoryDemandTaskId = window.setTimeout(() => {
            mandatoryDemandTaskId = null;
            if (!disposed) {
                reconcileDemand();
            }
        }, 0);
    }
    const qualityRefineGate = createPdfRasterQualityRefineGate({
        getClampedVisibleRefineMode: () => options.performancePolicy.clampedVisibleRefineMode,
        getInteractionEpoch: () => viewport.viewportWritePort.getInteractionEpoch(),
        isZoomGestureActive: () => viewport.isZoomGestureActive?.value === true,
        hasActiveTransaction: () => viewport.viewportWork.activeWorkKind.value !== null,
        isScrollMotionActive: () => pdfViewportScrollActivity.isMotionActive(options.viewerContainer.value),
        waitForScrollSettle: (signal) => pdfViewportScrollActivity.waitUntilSettled(options.viewerContainer.value, signal),
        requestReconcileFrame: () => queueFrame(),
    });
    // Deep zoom clamps the whole-page canvas; this adds full-resolution pixels
    // for the part of each visible page in view.
    const detailRaster = createPdfDetailRaster({
        sourceId: `pdf-viewport-detail:${rasterConsumerId}`,
        budgetPixels: performanceProfile.settledMaxCanvasPixels / 2,
        settledMaxCanvasPixels: performanceProfile.settledMaxCanvasPixels,
        maxCanvasDimension: performanceProfile.settledMaxCanvasDimension,
        canvasRenderer,
        pageResources,
        viewerContainer: options.viewerContainer,
        isActive: options.isActive,
        getScheduler: () => documentSession.rasterScheduler,
        getDocument: () => documentSession.pdfDocument.value,
        getAnnotationSignature: pageRenderer.annotationPaintIdentity,
        canPaintFirst(pageNumber) {
            const { job } = pageResources.get(pageNumber);
            return (
                job?.rasterState === 'in-flight' &&
                isRasterTargetCurrent(job, pageNumber) &&
                !job.renderOptions.forceRerender &&
                !job.renderOptions.annotationCommit &&
                !rotationPreviewCanvases.has(pageNumber) &&
                !isAwaitingRotationRevision(pageNumber) &&
                !rasterCache.has(pageNumber, retainedRasterKey(pageNumber, job.targetScale, job.targetOutputScale))
            );
        },
        onPresented(pageNumber, beforeBase) {
            viewport.zoomPresentation.painted(pageNumber);
            const { job } = pageResources.get(pageNumber);
            if (beforeBase && job && isRasterTargetCurrent(job, pageNumber)) {
                reportMountedVisual(job);
            }
        },
        getMountedTarget: getMountedRasterTarget,
        getScale: (pageNumber) => viewport.getPageRenderScale(pageNumber),
        getOutputScale: () => options.outputScale.value,
        getRotation: () => options.viewRotation?.value ?? 0,
        getHiddenAnnotationIds: () => pageRenderer.canvasHiddenAnnotationIds.value,
        getSourceMaxPixels: (pageNumber) => resolvePdfRasterSourceMaxPixels(options.rasterDisplayProfile.value, pageNumber),
        // A rotation preview turns the old raster; a detail of it would not.
        isCommittedVisual: (pageNumber) => !rotationPreviewCanvases.has(pageNumber) && isCommittedVisual(pageNumber),
        canExtendCoverage: () =>
            performanceProfile.tier === 'high' &&
            options.performancePolicy.clampedVisibleRefineMode === 'immediate' &&
            !viewport.zoomPresentation.pending &&
            !viewport.viewportWork.activeWorkKind.value &&
            qualityRefineGate.canRefineVisibleRaster(),
        canStartWork(strip) {
            if (options.performancePolicy.clampedVisibleRefineMode !== 'immediate') {
                return qualityRefineGate.canRefineVisibleRaster();
            }
            // A strip stays useful through a pan. Start a full replacement
            // after two stationary frames, even when wheel momentum continues
            // against a scroll limit. No separate timer or motion tracker.
            if (!strip && movingClipFrames > 0 && !viewport.zoomPresentation.pending) {
                queueDetailReconcileFrame();
                return false;
            }
            return true;
        },
        requestReconcileFrame: queueDetailReconcileFrame,
        onCanvasContextLost: () => {
            if (typeof document !== 'undefined' && document.visibilityState === 'hidden') {
                pendingVisibilityReconcile = true;
                return;
            }
            queueDetailReconcileFrame();
        },
    });
    function cancelReconcileFrame() {
        if (frameId !== null) {
            window.cancelAnimationFrame(frameId);
            frameId = null;
            pendingFrameKind = 'none';
        }
    }
    function scheduleReconcileFrame(kind: 'detail' | 'demand') {
        if (disposed) {
            return;
        }
        if (kind === 'demand' || pendingFrameKind === 'none') {
            pendingFrameKind = kind;
        }
        if (frameId !== null) {
            return;
        }
        frameId = window.requestAnimationFrame(() => {
            if (movingClipFrames > 0) {
                movingClipFrames -= 1;
            }
            const scheduledKind = pendingFrameKind;
            pendingFrameKind = 'none';
            frameId = null;
            if (scheduledKind !== 'none') {
                reconcileDemand(scheduledKind);
            }
        });
    }
    function queueFrame() {
        scheduleReconcileFrame('demand');
    }
    function queueDetailReconcileFrame() {
        scheduleReconcileFrame('detail');
    }
    function abortSuspendedHydrations(requiredPageSet: ReadonlySet<TPageNumber>, currentMatchPage: number | null, stretchActive: boolean) {
        for (const [pageNumber, resource] of pageResources.resources) {
            if (
                resource.hydration &&
                !resource.textFirst &&
                (stretchActive
                    ? !resource.job || !isForegroundRaster(resource.job)
                    : !requiredPageSet.has(pageNumber) && pageNumber !== currentMatchPage)
            ) {
                resource.hydration.controller.abort();
            }
        }
    }
    function reconcileStretchSchedulerDemand(
        requiredPages: readonly TPageNumber[],
        scheduler: IPdfPageRasterScheduler,
        firstPaints: readonly IPdfRasterJob[] = [],
    ) {
        const requiredSet = new Set(requiredPages);
        const keep = new Set(firstPaints);
        const scheduled = firstPaints.filter((job) => job.rasterState !== 'failed');
        let hasSuspendedActiveJobs = false;
        for (const [pageNumber, resource] of pageResources.resources) {
            const job = resource.job;
            if (!job || keep.has(job)) {
                continue;
            }
            if (job.rasterState === 'failed' || job.rasterState === 'current') {
                keep.add(job);
                continue;
            }
            if (isForegroundRaster(job) || (requiredSet.has(pageNumber) && isStretchFirstPaintReusable(pageNumber, job))) {
                keep.add(job);
                scheduled.push(job);
                continue;
            }
            hasSuspendedActiveJobs = true;
        }
        const keptPages = new Set(scheduled.map((job) => job.demand.pageNumber));
        const snapshot = scheduler.snapshot();
        const residents = snapshot.residentPages.filter(
            (entry) => entry.sourceId === viewportRasterSourceId && entry.targetId === viewportRasterSourceId,
        );
        const needsVisiblePromotion = residents.some(
            (entry) => requiredSet.has(entry.pageNumber) && entry.lane !== 'viewport-visible' && entry.lane !== 'navigation-target',
        );
        const hasSuspendedInFlight = snapshot.inFlightPages.some(
            (entry) =>
                entry.sourceId === viewportRasterSourceId &&
                entry.targetId === viewportRasterSourceId &&
                entry.lane !== 'navigation-target' &&
                !keptPages.has(entry.pageNumber),
        );
        if (!firstPaints.length && !hasSuspendedActiveJobs && !needsVisiblePromotion && !hasSuspendedInFlight) {
            return;
        }
        // Keep budget protection for shown pages that have no new paint job.
        const residentPages = new Set(residents.map((entry) => entry.pageNumber));
        const protectedShownDemands: IPdfRasterDemand[] = [];
        requiredPages.forEach((pageNumber, ordinal) => {
            if (keptPages.has(pageNumber) || !residentPages.has(pageNumber) || !isPagePainted(pageNumber)) {
                return;
            }
            const demand = pageResources.get(pageNumber).shown?.demand;
            if (demand && isSameSchedulerDocumentFence(demand.documentFence, scheduler.documentFence)) {
                protectedShownDemands.push({ ...demand, lane: 'viewport-visible', ordinal });
            }
        });
        dropJobs(keep);
        for (const job of scheduled) {
            if (job.rasterState === 'absent' || job.rasterState === 'stale-scale') {
                pageResources.setJobState(job.demand.pageNumber, job, 'in-flight');
            }
        }
        activeRasterScheduler = scheduler;
        syncHeadroomSubscription(scheduler);
        scheduler.setDemand({
            sourceId: viewportRasterSourceId,
            input: [...protectedShownDemands, ...scheduled.map((job) => job.demand)],
            policy: {
                expand: (input: readonly IPdfRasterDemand[]) => input,
                compareWithinLane: (left: IPdfRasterDemand, right: IPdfRasterDemand) => left.ordinal - right.ordinal,
            },
            target: viewportRasterTarget,
        });
    }
    function pauseBackgroundRendering() {
        const demand = viewport.demand.value;
        if (!demand.operational || demand.mandatoryRaster !== null) {
            return;
        }
        cancelPromotionScrollSettleWait();
        qualityRefineGate.clearIdleTimer();
        const requiredPages = demand.requiredPages.map(toPageNumber);
        const searchMatch = toValue(options.currentSearchMatch);
        const currentMatchPage = searchMatch ? searchMatch.pageIndex + 1 : null;
        abortSuspendedHydrations(new Set(requiredPages), currentMatchPage, true);
        detailRaster.reconcile(requiredPages, false);
        const scheduler = documentSession.rasterScheduler;
        if (scheduler) {
            reconcileStretchSchedulerDemand(requiredPages, scheduler);
        }
    }
    async function reconcileStretchDemand(initialRequiredPages: readonly TPageNumber[]) {
        const currentScheduler = documentSession.rasterScheduler;
        // Promote newly visible shown buffer pages and cancel superseded
        // replacement/buffer work synchronously before any await so live
        // gestures never contend with stale rasters or evictions.
        if (currentScheduler) {
            reconcileStretchSchedulerDemand(initialRequiredPages, currentScheduler);
        }
        const initialMissing = initialRequiredPages.filter((page) => !isPagePainted(page) && getPageRasterState(page) !== 'failed');
        if (initialMissing.length === 0) {
            return;
        }
        await pendingRasterCancellation;
        const document = documentSession.pdfDocument.value;
        const version = renderVersion;
        if (
            disposed ||
            !document ||
            !rasterOperational.value ||
            !isStretchAndSettleActive() ||
            viewport.demand.value.mandatoryRaster !== null
        ) {
            return;
        }
        const initialRange = {
            start: Math.min(...initialMissing),
            end: Math.max(...initialMissing),
        };
        const didHydrateMetrics = await documentSession.ensurePageMetricsInRange(initialRange.start, initialRange.end);
        if (
            disposed ||
            document !== documentSession.pdfDocument.value ||
            !rasterOperational.value ||
            version !== renderVersion ||
            !isStretchAndSettleActive() ||
            viewport.demand.value.mandatoryRaster !== null
        ) {
            return;
        }
        if (didHydrateMetrics) {
            viewport.setupPagePlaceholders();
        }
        const scheduler = documentSession.rasterScheduler;
        if (!scheduler || document !== documentSession.pdfDocument.value) {
            return;
        }
        const liveRequiredPages = viewport.demand.value.requiredPages.map(toPageNumber);
        const liveMissing = liveRequiredPages.filter((page) => !isPagePainted(page) && getPageRasterState(page) !== 'failed');
        const liveMissingRange =
            liveMissing.length > 0
                ? {
                      start: Math.min(...liveMissing),
                      end: Math.max(...liveMissing),
                  }
                : null;
        const requestedJobs = liveMissingRange
            ? buildViewportRasterJobs(
                  liveMissingRange,
                  bindPdfOpenSurfaceRenderContext(
                      {
                          bufferOverride: 0,
                          contentIntent: 'canvas-only-buffer',
                          rasterDemandPages: liveMissing,
                          renderWindowOverride: liveMissingRange,
                      },
                      {
                          openSurfaceGeneration: documentSession.openSurfaceGeneration,
                          openSurfaceRevision: documentSession.openSurfaceRevision,
                      },
                  ) ?? {},
                  scheduler,
                  true,
              )
            : [];
        reconcileStretchSchedulerDemand(liveRequiredPages, scheduler, requestedJobs);
    }
    function reconcileDemand(kind: 'demand' | 'detail' = 'demand') {
        qualityRefineGate.synchronizeViewportInteractionEpoch();
        const demand = viewport.demand.value;
        if (kind === 'detail' && (!demand.operational || demand.mandatoryRaster)) {
            return;
        }
        if (!demand.operational) {
            if (options.isActive.value) {
                detailRaster.reconcile([], false);
            }
            if (demand.mandatoryRaster) {
                viewport.settleMandatoryRaster(demand.mandatoryRaster.id, true);
            }
            void cancelRasterDemand({ demoteResidents: !options.isActive.value });
            return;
        }
        const mandatory = demand.mandatoryRaster;
        if (mandatory) {
            detailRaster.reconcile(demand.requiredPages.map(toPageNumber), false);
            const version = renderVersion;
            void renderVisiblePages(mandatory.range, mandatory.options).finally(() =>
                viewport.settleMandatoryRaster(mandatory.id, isMandatoryRasterSettled(mandatory.range, version)),
            );
            return;
        }
        const requiredPages = demand.requiredPages.map(toPageNumber);
        const requiredPageSet = new Set(requiredPages);
        const searchMatch = toValue(options.currentSearchMatch);
        const currentMatchPage = searchMatch ? searchMatch.pageIndex + 1 : null;
        const stretchAndSettleActive = isStretchAndSettleActive();
        abortSuspendedHydrations(requiredPageSet, currentMatchPage, stretchAndSettleActive);
        if (!stretchAndSettleActive) {
            pruneOutOfScopeTextLayers(demand.visibleRange);
        }
        const requiredStates = requiredPages.map(getPageRasterState);
        detailRaster.reconcile(requiredPages, !stretchAndSettleActive);
        if (kind === 'detail') {
            return;
        }
        // Resize and zoom stretch the shown canvases. Only newly visible
        // blank pages need a first paint before the gesture settles.
        if (stretchAndSettleActive) {
            cancelPromotionScrollSettleWait();
            qualityRefineGate.clearIdleTimer();
            void reconcileStretchDemand(requiredPages);
            return;
        }
        // A detail paint can be waiting for idle. Neither refining another
        // page nor promoting text layers guarantees a subsequent frame, so
        // leave the gate's wake-up scheduled across both operations.
        const repairPages = requiredPages.filter((_, index) => requiredStates[index] === 'stale-scale');
        const allRequiredSettled =
            repairPages.length === 0 &&
            !requiredStates.includes('absent') &&
            !requiredStates.some((state) => state === 'in-flight' || state === 'failed');
        if (allRequiredSettled) {
            const currentPageNumber = demand.currentPage;
            const refineCandidates =
                requiredPages.length > 1
                    ? [...requiredPages].sort(
                          (left, right) => Math.abs(left - currentPageNumber) - Math.abs(right - currentPageNumber) || left - right,
                      )
                    : requiredPages;
            const refinePage = refineCandidates.find((page) => {
                const resource = pageResources.get(page);
                if (
                    resource.job?.rasterState === 'in-flight' ||
                    resource.shown?.quality.wasClamped !== true ||
                    resource.shown.quality.intent !== 'budget-limited'
                ) {
                    return false;
                }
                const watermark = budgetDowngradedWatermarkByPage.get(page);
                if (watermark !== undefined && readAvailableSurfaceBytes() <= watermark) {
                    return false;
                }
                return true;
            });
            if (refinePage !== undefined && qualityRefineGate.canRefineVisibleRaster()) {
                void runVisiblePageRender(
                    singlePageRange(refinePage),
                    {
                        bufferOverride: 0,
                        contentIntent: 'canvas-only-refine',
                        forceRerender: true,
                        rasterDemandPages: [refinePage],
                    },
                    true,
                );
                return;
            }
        }
        const rasterPages = repairPages.length ? repairPages : demand.residentPages;
        const rasterRange = repairPages.length
            ? {
                  start: Math.min(...repairPages),
                  end: Math.max(...repairPages),
              }
            : demand.visibleRange;
        void runVisiblePageRender(
            rasterRange,
            {
                rasterDemandPages: rasterPages,
                ...(repairPages.length
                    ? {
                          retainOnlyCurrentResidentRaster: true,
                          renderWindowOverride: rasterRange,
                      }
                    : {}),
            },
            true,
        );
        if (!allRequiredSettled) {
            return;
        }
        const textHydrationPages = requiredPages.filter((page) => isPageInTextHydrationScope(page, demand.visibleRange));
        const promotion = pageRenderer.resolveLayerPromotionDemand(textHydrationPages);
        if (promotion) {
            const viewportEl = options.viewerContainer.value;
            const includesCurrentMatch =
                currentMatchPage !== null && (promotion.options.rasterDemandPages?.some((page) => page === currentMatchPage) ?? false);
            // Defer non-search layer promotions while scroll motion is active so
            // offscreen scrolled-past pages never acquire reader page leases or
            // extract page text ahead of visible canvas rasters.
            if (!includesCurrentMatch && viewportEl && pdfViewportScrollActivity.isMotionActive(viewportEl)) {
                if (!promotionScrollSettleController) {
                    const controller = new AbortController();
                    promotionScrollSettleController = controller;
                    const finish = (settled: boolean) => {
                        if (promotionScrollSettleController === controller) {
                            promotionScrollSettleController = null;
                            if (settled && !disposed) {
                                queueFrame();
                            }
                        }
                    };
                    void pdfViewportScrollActivity.waitUntilSettled(viewportEl, controller.signal).then(
                        () => finish(true),
                        () => finish(false),
                    );
                }
                return;
            }
            cancelPromotionScrollSettleWait();
            void runVisiblePageRender(promotion.range, promotion.options, true);
        }
    }
    const stopPointerTextPromotionWatch = watch(
        options.viewerContainer,
        (container, _previous, onCleanup) => {
            if (!container) {
                return;
            }
            const promoteInteractedPage = (event: Event) => {
                if (disposed || !(event.target instanceof Element)) {
                    return;
                }
                const pageElement = event.target.closest<HTMLElement>('.page_container[data-page]');
                const rawPage = Number.parseInt(pageElement?.dataset.page ?? '', 10);
                if (!Number.isSafeInteger(rawPage) || rawPage < 1 || rawPage > documentSession.numPages.value) {
                    return;
                }
                const pageNumber = toPageNumber(rawPage);
                if (pointerInteractedPage === pageNumber) {
                    return;
                }
                pointerInteractedPage = pageNumber;
                const resource = pageResources.get(pageNumber);
                if (resource.shown && resource.layers === 'canvas-only' && !isStretchAndSettleActive()) {
                    queueFrame();
                }
            };
            container.addEventListener('pointerover', promoteInteractedPage, { passive: true });
            container.addEventListener('pointerdown', promoteInteractedPage, { passive: true });
            container.addEventListener('focusin', promoteInteractedPage, { passive: true });
            onCleanup(() => {
                container.removeEventListener('pointerover', promoteInteractedPage);
                container.removeEventListener('pointerdown', promoteInteractedPage);
                container.removeEventListener('focusin', promoteInteractedPage);
            });
        },
        { immediate: true },
    );
    const stopStretchSuspensionWatch = watch(
        isStretchAndSettleActive,
        (active, wasActive) => {
            if (disposed || active === wasActive) {
                return;
            }
            if (active) {
                pauseBackgroundRendering();
            } else {
                queueFrame();
            }
        },
        { flush: 'sync' },
    );
    // A discrete zoom already has a post-layout flush. Start its paint
    // there so a cache hit can be displayed in the same animation frame.
    const stopScaleWatch = watch(
        viewport.scale.layoutScaleKey,
        () => {
            if (viewport.zoomPresentation.pending && viewport.demand.value.operational && !viewport.demand.value.mandatoryRaster) {
                cancelReconcileFrame();
                reconcileDemand();
            }
        },
        { flush: 'post' },
    );
    const stopDemandWatch = watch(
        viewport.demand,
        (demand) => {
            if (demand.mandatoryRaster) {
                cancelReconcileFrame();
                queueMandatoryDemandTask();
                return;
            }
            queueFrame();
        },
        {
            flush: 'sync',
            immediate: true,
        },
    );
    const stopScrollClipWatch = watch(
        () => viewport.scrollClipRevision?.value,
        () => {
            movingClipFrames = 3;
            detailRaster.synchronizeVisibility();
            queueDetailReconcileFrame();
        },
        { flush: 'sync' },
    );
    // The viewport hands superseded work's rasters over; renders requested
    // after the handoff start once the cancellation has settled.
    function cancelSupersededRasters() {
        if (!disposed) {
            pendingRasterCancellation = pendingRasterCancellation.then(() => cancelInFlightRenders());
        }
    }
    const stopActiveContextCheckWatch = watch(options.isActive, (active, wasActive) => {
        if (!active || wasActive) {
            return;
        }
        let cleared = false;
        for (const [pageNumber, resource] of [...pageResources.resources]) {
            if (resource.shown && isCanvasContextLost(resource.shown.render.canvas)) {
                markPageStateChanged(pageNumber);
                clearAuthoritativePage(pageNumber, true, { retainPixels: false, evictPageProxy: false });
                cleared = true;
            }
        }
        if (cleared) {
            queueFrame();
        }
    });
    const chassisOpenSurface = options.chassisAuthority?.openSurface;
    const stopOpenSurfaceResidentAdoptionWatch = chassisOpenSurface
        ? watch(
              [
                  () => chassisOpenSurface.snapshot.value.generation,
                  () => chassisOpenSurface.viewportSession.value.requestedPage,
                  renderedPageStateVersion,
                  options.viewerContainer,
                  options.isActive,
              ],
              () => {
                  const snapshot = chassisOpenSurface.snapshot.value;
                  if (snapshot.committedRender === null && (snapshot.phase === 'pending' || snapshot.phase === 'geometry-committed')) {
                      initialVisual.adoptResidentCanvas(requirePageNumber(chassisOpenSurface.viewportSession.value.requestedPage));
                  } else if (snapshot.committedRender !== null) {
                      initialVisual.reconcileInitialVisual();
                  }
              },
              {
                  flush: 'post',
                  immediate: true,
              },
          )
        : () => {};
    const { handlePageRenderStall } = usePdfViewerRenderStallRecovery({
        src: computed(() => documentSession.acceptedSource.value),
        numPages: documentSession.numPages,
        currentPage: viewport.currentPage,
        visibleRange: viewport.visibleRange,
        viewerContainer: options.viewerContainer,
        summarizeViewerMetricsForLog: viewport.summarizeViewerMetricsForLog,
    });
    const pendingLoadedDocumentWaits = new Set<() => void>();
    function waitForLoadedDocument(signal: AbortSignal) {
        const isLoaded = () => documentSession.pdfDocument.value !== null && !documentSession.isLoading.value;
        if (isLoaded()) {
            return Promise.resolve();
        }
        if (disposed) {
            return Promise.reject(new DOMException('The PDF document closed', 'AbortError'));
        }
        if (signal.aborted) {
            return Promise.reject(signal.reason ?? new DOMException('Aborted', 'AbortError'));
        }
        return new Promise<void>((resolve, reject) => {
            let settled = false;
            let stop: (() => void) | null = null;
            const cleanup = () => {
                settled = true;
                pendingLoadedDocumentWaits.delete(disposeWait);
                signal.removeEventListener('abort', abort);
                stop?.();
                stop = null;
            };
            const abort = () => {
                if (settled) {
                    return;
                }
                cleanup();
                reject(signal.reason ?? new DOMException('Aborted', 'AbortError'));
            };
            const disposeWait = () => {
                if (settled) {
                    return;
                }
                cleanup();
                reject(new DOMException('The PDF document closed', 'AbortError'));
            };
            pendingLoadedDocumentWaits.add(disposeWait);
            signal.addEventListener('abort', abort, { once: true });
            stop = watch(isLoaded, (loaded) => {
                if (loaded && !settled) {
                    cleanup();
                    resolve();
                }
            });
            if (isLoaded() && !settled) {
                cleanup();
                resolve();
            }
        });
    }
    // The chassis page source. A reload of the same document keeps the bound
    // source until its successor is ready, so the rail keeps its thumbnails
    // through a save.
    const stopPageSourceWatch = watch(
        [documentSession.pdfDocument, documentSession.acceptedSource, options.workingCopyPath],
        ([document, source, documentRef], _previous, onCleanup) => {
            const authority = options.chassisAuthority;
            if (!authority || !document) {
                if (!source && authority?.source.value?.kind === 'pdf') {
                    authority.bindSource(null);
                }
                return;
            }
            // The source outlives its document while a reload runs; a page it
            // asks for then belongs to no document, which is no render failure.
            const refuseReplaced = () => {
                if (documentSession.pdfDocument.value !== document) {
                    throw new DOMException('The PDF document was replaced', 'AbortError');
                }
            };
            const pageSource = createPdfPageSource({
                documentRef:
                    documentRef ??
                    (typeof source === 'string' ? parseDocumentRef(source) : null) ??
                    createNativeDocumentRefValue('/memory/pdf').path,
                pdfDocument: document,
                getPage: (pageNumber) => {
                    refuseReplaced();
                    return documentSession.getPage(requirePageNumber(pageNumber, document.numPages));
                },
                // The page geometry, including a rotation preview. Read uncached
                // sample pages via transient background leases so rail sampling
                // never evicts active main-viewport entries from the LRU cache.
                getPageMetrics: async (pageNumber, signal) => {
                    await documentSession.ensurePageMetricsInRange(pageNumber, pageNumber, {
                        retention: 'transient-background',
                        signal,
                    });
                    const metric = documentSession.pageMetrics.value[pageNumber - 1];
                    return (
                        metric && {
                            widthPoints: metric.width,
                            heightPoints: metric.height,
                            rotation: ((((Math.round((metric.rotation ?? 0) / 90) * 90) % 360) + 360) % 360) as 0 | 90 | 180 | 270,
                        }
                    );
                },
                renderThumbnail: async (request) => {
                    refuseReplaced();
                    await waitForLoadedDocument(request.signal);
                    const scheduler = documentSession.rasterScheduler;
                    if (!scheduler) {
                        throw new DOMException('The PDF document closed', 'AbortError');
                    }
                    return renderPdfDocumentThumbnail({
                        paintPage,
                        getCommittedRender,
                        surfaceBudget: authority.surfaceBudget,
                        scheduler,
                        sourceId: thumbnailRasterSourceId,
                        request,
                        rotation: documentSession.pageMetrics.value[request.pageNumber - 1]?.rotation,
                        hiddenAnnotationIds: pageRenderer.thumbnailHiddenAnnotationIds.value,
                    });
                },
            });
            authority.bindSource(pageSource);
            onCleanup(() => pageSource.dispose());
        },
        { immediate: true },
    );
    const unsubscribeDocumentTransitions = documentSession.subscribe(async (transition) => {
        if (!transition.isCurrent()) {
            return;
        }
        if (transition.phase === 'loading') {
            initialVisual.setPendingReadyToken(transition.fence.loadToken);
            initialVisual.reconcileInitialVisual();
            if (transition.plan.isSelectiveReload && transition.plan.pagesToInvalidate) {
                for (const pageNumber of transition.plan.pagesToInvalidate) {
                    const brandedPage = requirePageNumber(pageNumber);
                    rasterCache.delete(brandedPage);
                    if (!transition.plan.preserveVisibleContent) {
                        clearAuthoritativePage(brandedPage, true, { retainPixels: false, evictPageProxy: true });
                    }
                }
            } else if (!transition.plan.preserveVisibleContent) {
                await cleanupRenderedPages();
            }
        } else if (transition.phase === 'invalidated') {
            initialVisual.setPendingReadyToken(null);
            pageRenderer.cancelPendingSearchScroll();
            // Renders requested from here start once this cancellation settles.
            const cancellation = cancelInFlightRenders({
                demoteResidents: transition.reason === 'deactivated' || !options.isActive.value,
            });
            pendingRasterCancellation = pendingRasterCancellation.then(() => cancellation);
            await cancellation;
            if (!transition.isSameDocumentRewrite && transition.reason !== 'deactivated') {
                await cleanupRenderedPages();
            }
        } else if (transition.phase === 'settled') {
            await nextTick();
            if (transition.isCurrent()) {
                applySearchHighlightsIfNeeded();
            }
        }
    });
    documentSession.registerDisposable(async () => {
        disposed = true;
        if (typeof document !== 'undefined') {
            document.removeEventListener('visibilitychange', handleVisibilityChange);
            document.removeEventListener('freeze', handleDocumentFreeze);
            document.removeEventListener('resume', handleDocumentResume);
        }
        if (typeof window !== 'undefined') {
            window.removeEventListener('pageshow', handlePageShow);
        }
        [...shownCanvasContextDisposers.keys()].forEach(unwatchShownPageCanvases);
        [...pendingContextRestoreDisposers.keys()].forEach(clearPendingContextRestore);
        if (options.chassisAuthority?.source.value?.kind === 'pdf') {
            options.chassisAuthority.bindSource(null);
        }
        unsubscribeDocumentTransitions();
        syncHeadroomSubscription(null);
        stopStretchSuspensionWatch();
        stopScaleWatch();
        stopDemandWatch();
        stopPointerTextPromotionWatch();
        stopScrollClipWatch();
        stopActiveContextCheckWatch();
        stopOpenSurfaceResidentAdoptionWatch();
        stopRevisionReauthorizationWatch();
        stopAnnotationPaintWatch();
        stopPageSourceWatch();
        [...pendingLoadedDocumentWaits].forEach((giveUp) => giveUp());
        cancelReconcileFrame();
        if (mandatoryDemandTaskId !== null) {
            window.clearTimeout(mandatoryDemandTaskId);
        }
        cancelPromotionScrollSettleWait();
        qualityRefineGate.clearIdleTimer();
        initialVisual.setPendingReadyToken(null);
        await cancelRasterDemand();
        [...textLayerWaits].forEach((giveUp) => giveUp());
        await cleanupRenderedPages();
        mountedRasterTargets.clear();
        pageRenderer.dispose();
    });
    return {
        ...pageRenderer,
        renderVisiblePages,
        async publishAnnotationPaint(
            pageNumber: TPageNumber,
            annotationCommit: NonNullable<IRenderVisiblePagesOptions['annotationCommit']>,
        ) {
            if (!rasterOperational.value || !getMountedRasterTarget(pageNumber) || !isViewportRasterDemanded(pageNumber)) {
                return false;
            }
            const outcomes = await renderVisiblePages(singlePageRange(pageNumber), {
                bufferOverride: 0,
                annotationCommit,
            });
            if (!outcomes?.some((outcome) => outcome.demand.pageNumber === pageNumber && outcome.status === 'committed')) {
                throw new DOMException('The accepted annotation paint was not published', 'AbortError');
            }
            return true;
        },
        cancelInFlightRenders,
        cancelSupersededRasters,
        adoptResidentCanvas: (pageNumber: TPageNumber) => {
            if (!disposed) {
                initialVisual.adoptResidentCanvas(pageNumber);
            }
        },
        reconcileCommittedVisual: () => {
            if (!disposed) {
                initialVisual.reconcileInitialVisual();
            }
        },
        preparePageRotationPreview,
        cancelPageRotationPreview,
        releaseUnmountedPage: (pageNumber: TPageNumber) => clearAuthoritativePage(pageNumber),
        waitForPageTextLayerReady,
        renderedPageStateVersion,
        isPageVisualReady,
        getCommittedPageScale: (pageNumber: TPageNumber) =>
            isPagePainted(pageNumber) ? (pageResources.get(pageNumber).shown?.targetScale ?? null) : null,
        isPagePainted,
        isPageRenderedForClass: (pageNumber: TPageNumber) => {
            const resource = pageResources.get(pageNumber);
            return (
                isPagePainted(pageNumber) &&
                (!viewport.demand.value.requiredPages.includes(pageNumber) ||
                    isTextLayerReady(pageNumber) ||
                    ((resource.layers === 'canvas-only' || resource.layers === 'hydrating') &&
                        resource.job?.rasterState !== 'in-flight' &&
                        resource.shown?.quality.intent === 'settled'))
            );
        },
        isOriginalAppearance: pageResources.isOriginalAppearance,
        getCommittedAnnotationInput: (pageNumber: TPageNumber) => pageResources.get(pageNumber).shown?.render.annotationInput,
        isNativeTextBoxAppearance: pageResources.isNativeTextBoxAppearance,
        isPageRenderFailed,
        handlePageRenderStall,
    };
};
export type TPdfRenderingSession = ReturnType<typeof createPdfRenderingSession>;
