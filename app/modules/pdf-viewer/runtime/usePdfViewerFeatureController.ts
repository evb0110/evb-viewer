import { parsePageNumber, requirePageNumber } from '@contracts/pageNumbers';
import type { TPageNumber } from '@contracts/pageNumbers';

import { resolveBoundedRasterDimensions, type IDocumentViewerRuntime } from '@app/modules/document-viewer/public';
import { resolvePdfRasterSourceMaxPixels } from '@app/types/pdfRasterDisplayProfile';
import { getPerformanceProfile } from '@app/utils/performanceProfile';
import { resolvePdfRenderPerformancePolicy } from '@app/modules/pdf-viewer/engine/pdf-render-performance/resolvePdfRenderPerformancePolicy';
import { summarizeViewerMetrics } from '@app/modules/pdf-viewer/engine/summarizeViewerMetrics';
import { isStandaloneSpreadPage } from '@app/utils/pdfViewMode';
import { usePdfRenderViewModel } from '@app/modules/pdf-viewer/runtime/rendering/usePdfRenderViewModel';
import { createPdfDocumentSession } from '@app/modules/pdf-viewer/runtime/sessions/pdfDocumentSession';
import { pdfDocumentSessionSlotKey } from '@app/modules/pdf-viewer/runtime/sessions/pdfDocumentSessionSlot';
import { createPdfViewportSession, type TPdfViewportSession } from '@app/modules/pdf-viewer/runtime/sessions/createPdfViewportSession';
import { createPdfRenderingSession, type TPdfRenderingSession } from '@app/modules/pdf-viewer/runtime/sessions/createPdfRenderingSession';
import {
    createPdfAnnotationSession,
    type TPdfAnnotationSession,
} from '@app/modules/pdf-viewer/runtime/sessions/createPdfAnnotationSession';
import { usePdfViewerPublicApiController } from '@app/modules/pdf-viewer/runtime/usePdfViewerPublicApiController';
import type { IBrowserPrintDocument } from '@app/utils/pdfPrintShared';
import { usePdfViewerNavigationDiagnostics } from '@app/modules/pdf-viewer/runtime/lifecycle/usePdfViewerNavigationDiagnostics';
import { usePdfViewerMouseInteractions } from '@app/modules/pdf-viewer/runtime/composables/usePdfViewerMouseInteractions';
import { usePdfViewerWheelZoom } from '@app/modules/pdf-viewer/runtime/composables/usePdfViewerWheelZoom';
import { usePdfViewerOutputScale } from '@app/modules/pdf-viewer/runtime/composables/usePdfViewerOutputScale';
import { usePdfCropSelection } from '@app/modules/pdf-viewer/runtime/composables/pdf/usePdfCropSelection';
import { usePdfImagePlacement } from '@app/modules/pdf-viewer/runtime/composables/pdf/usePdfImagePlacement';
import { usePdfRegionSnip } from '@app/modules/pdf-viewer/runtime/composables/pdf/usePdfRegionSnip';
import { usePdfViewerSelectionToolState } from '@app/modules/pdf-viewer/tools/public';
import { usePdfViewerPropModel } from '@app/modules/pdf-viewer/runtime/contracts/usePdfViewerPropModel';
import type { IPdfViewerProps, IPdfViewerEmit } from '@app/modules/pdf-viewer/runtime/contracts/pdfViewerComponent.types';

export const usePdfViewerFeatureController = (props: IPdfViewerProps, emit: IPdfViewerEmit, chassisAuthority: IDocumentViewerRuntime) => {
    const openSurfaceRenderOwner = chassisAuthority.openSurface.claimRenderOwner();
    const {
        src,
        sourcePdfData,
        rasterDisplayProfile,
        bufferPages,
        isAnySaving,
        zoom,
        dragMode,
        fitMode,
        zoomMode,
        viewMode,
        viewRotation,
        equalizePageWidths,
        isResizing,
        annotationTool,
        annotationCursorMode,
        annotationKeepActive,
        annotationSettings,
        searchPageMatches,
        currentSearchMatch,
        currentSearchMatchNavigationId,
        workingCopyPath,
        documentRevisionToken,
        continuousScroll,
        isActive,
        authorName,
        readZoom,
    } = usePdfViewerPropModel(props);
    const { t } = useTypedI18n();
    const viewerContainer = shallowRef<HTMLElement | null>(null);
    const summarizeViewerStateForLog = () => summarizeViewerMetrics(viewerContainer.value);
    const performanceProfile = getPerformanceProfile();
    const performancePolicy = resolvePdfRenderPerformancePolicy(performanceProfile);
    const outputScale = usePdfViewerOutputScale(performancePolicy);
    const viewportWritePort = chassisAuthority.viewportWritePort;
    const cropSelection = usePdfCropSelection({
        viewerContainer,
        viewRotation,
        equalizePageWidths,
    });
    const viewportSessionRef = shallowRef<TPdfViewportSession | null>(null);
    const renderingSessionRef = shallowRef<TPdfRenderingSession | null>(null);
    const annotationSessionRef = shallowRef<TPdfAnnotationSession | null>(null);
    const viewerCurrentPage = computed(() => viewportSessionRef.value?.currentPage.value ?? 1);
    const viewerEffectiveScale = computed(() => viewportSessionRef.value?.scale.effectiveScale.value ?? 1);

    // All views share the host's document and paint to separate surfaces.
    const pdfDocumentSessionSlot = inject(pdfDocumentSessionSlotKey, null);
    if (!pdfDocumentSessionSlot) {
        throw new Error('PdfViewer needs the PDF document session slot of its document (pdfDocumentSessionSlotKey).');
    }
    const documentSession = pdfDocumentSessionSlot.resolve(createPdfDocumentSession).attachView({
        chassisAuthority,
        openSurfaceDocumentId: () => {
            const source = src.value;
            return (
                props.originalPath ??
                workingCopyPath.value ??
                (typeof source === 'object' && source !== null && 'path' in source ? source.path : 'pdf-open')
            );
        },
        originalDocumentId: computed(() => props.originalPath ?? null),
        currentPage: viewerCurrentPage,
        isActive,
        emitDocument: (document) => emit('update:document', document),
        emitTotalPages: (total) => emit('update:totalPages', total),
        emitLoadError: (error) => emit('load-error', error),
        onPageRotationGeometry: (pages, rotationDelta) => {
            if (rotationDelta === null) {
                renderingSession.cancelPageRotationPreview(pages);
            }
            updatePageMutationFitWidth(pages, rotationDelta);
            if (rotationDelta !== null) {
                void nextTick(() => renderingSession.preparePageRotationPreview(pages, rotationDelta));
            }
        },
    });

    const {
        pendingImagePlacement,
        isPendingImagePlacementFinalizing,
        startImagePlacement,
        updatePendingImagePlacementRect,
        requestPendingImagePlacementFinalize,
        clearPendingImagePlacement,
    } = usePdfImagePlacement({
        viewerContainer,
        currentPage: viewerCurrentPage,
        numPages: documentSession.numPages,
        effectiveScale: viewerEffectiveScale,
        getPageScale: (pageNumber) => viewportSessionRef.value?.getPageRenderScale(pageNumber) ?? viewerEffectiveScale.value,
        viewRotation,
        getPageDimensions: (pageNumber) => documentSession.pageMetrics.value[pageNumber - 1] ?? null,
        finalizePlacement: (payload) => annotationSessionRef.value?.finalizeImagePlacement(payload) ?? Promise.resolve(false),
    });

    const {
        isDragging,
        startDrag,
        onDrag,
        stopDrag,
        isViewerPanDragModeActive,
        isSelectionMarkupToolActive,
        isPlacementToolActive,
        isTextSelectionModeActive,
        selectionMarkupStyle,
    } = usePdfViewerSelectionToolState({
        dragMode,
        annotationTool,
        annotationCursorMode,
        annotationSettings,
        pendingImagePlacement,
        viewportWritePort,
    });

    const viewportSession = createPdfViewportSession({
        document: documentSession,
        chassisAuthority,
        performancePolicy,
        settledMaxCanvasPixels: performanceProfile.settledMaxCanvasPixels,
        settledMaxCanvasDimension: performanceProfile.settledMaxCanvasDimension,
        rasterDisplayProfile,
        viewerContainer,
        viewportWritePort,
        zoom,
        zoomMode,
        fitMode,
        viewMode,
        viewRotation,
        equalizePageWidths,
        continuousScroll,
        bufferPages,
        isActive,
        isResizing,
        outputScale,
        isPageFreshlyRenderedForNavigation: (pageNumber) => renderingSessionRef.value?.isPageVisualReady(pageNumber) ?? false,
        waitForPageTextLayerReady: (pageNumber, signal) =>
            renderingSessionRef.value?.waitForPageTextLayerReady(pageNumber, signal) ?? Promise.resolve(false),
        getCommittedPageScale: (pageNumber) => renderingSessionRef.value?.getCommittedPageScale(pageNumber) ?? null,
        cancelSupersededRasters: () => renderingSessionRef.value?.cancelSupersededRasters(),
        adoptResidentCanvas: (pageNumber) => renderingSessionRef.value?.adoptResidentCanvas(pageNumber),
        reconcileCommittedVisual: () => renderingSessionRef.value?.reconcileCommittedVisual(),
        selectionMarkupStyle,
        classState: {
            isDragging,
            isViewerPanDragModeActive,
            isSelectionMarkupToolActive,
            isPlacementToolActive,
            isTextSelectionModeActive,
            fitMode,
            zoomMode,
        },
        emitZoomState: (state) => readZoom().set(state),
        summarizeViewerStateForLog,
    });
    viewportSessionRef.value = viewportSession;

    const renderingSession = createPdfRenderingSession({
        document: documentSession,
        viewport: viewportSession,
        chassisAuthority,
        openSurfaceRenderOwner,
        performancePolicy,
        viewerContainer,
        isActive,
        isResizing,
        viewMode,
        viewRotation,
        equalizePageWidths,
        outputScale,
        rasterDisplayProfile,
        bufferPages,
        searchPageMatches,
        currentSearchMatch,
        currentSearchMatchNavigationId,
        workingCopyPath,
        documentRevisionToken,
        emitInitialVisualReady: (payload) => emit('initial-visual-ready', payload),
        emitLoadError: (error) => emit('load-error', error),
    });
    renderingSessionRef.value = renderingSession;

    const { handleViewerWheel } = usePdfViewerWheelZoom({
        viewerContainer,
        isReady: () => Boolean(src.value) && !documentSession.isLoading.value,
        effectiveScale: viewportSession.displayEffectiveScale,
        resolveScaleAtPoint: viewportSession.resolveReferenceZoomScale,
        readZoom,
        handlePagedWheel: viewportSession.singlePageScroll.handleWheel,
        cancelPendingSearchScroll: renderingSession.cancelPendingSearchScroll,
        markUserViewportInteraction: viewportSession.markUserViewportInteraction,
        markZoomGestureActivity: viewportSession.markZoomGestureActivity,
        captureRelayoutAnchor: viewportSession.singlePageScroll.captureRelayoutAnchor,
        relayout: viewportSession.singlePageScroll.relayout,
        isSnipActive: () => regionSnip.isActive.value || cropSelection.isSelecting.value,
    });

    const annotationSession = createPdfAnnotationSession({
        document: documentSession,
        viewport: viewportSession,
        rendering: renderingSession,
        viewerContainer,
        originalPath: computed(() => props.originalPath ?? null),
        src,
        sourcePdfData,
        workingCopyPath,
        documentRevisionToken,
        isAnySaving,
        isActive: computed(() => props.isInteractionActive ?? props.isActive ?? true),
        bufferPages,
        annotationTool,
        annotationCursorMode,
        annotationKeepActive,
        annotationSettings,
        authorName,
        clearPendingImagePlacement,
        emitAnnotationModified: (payload) => emit('annotation-modified', payload),
        emitAnnotationState: (state) => emit('annotation-state', state),
        emitAnnotationOpenNote: (comment) => emit('annotation-open-note', comment),
        emitAnnotationContextMenu: (payload) => emit('annotation-context-menu', payload),
        viewRotation,
        emitAnnotationToolAutoReset: () => emit('annotation-tool-auto-reset'),
        emitAnnotationToolCancel: () => emit('annotation-tool-cancel'),
        emitAnnotationSetting: (payload) => emit('annotation-setting', payload),
        emitAnnotationCommentClick: (comment) => emit('annotation-comment-click', comment),
        reportAnnotationFailure: (failure) => emit('annotation-failure', failure),
        emitShapeContextMenu: (payload) => emit('shape-context-menu', payload),
    });
    annotationSessionRef.value = annotationSession;
    async function settleVisibleRastersForCapture() {
        const container = viewerContainer.value;
        if (!container || outputScale.value <= 1) {
            return;
        }
        const candidates = viewportSession.demand.value.requiredPages.filter((page) => {
            const pageNumber = parsePageNumber(page, documentSession.numPages.value);
            if (pageNumber === null) {
                return false;
            }
            const canvas = container.querySelector<HTMLCanvasElement>(
                `.page_container[data-page="${String(pageNumber)}"] .page_canvas__render-layer > canvas`,
            );
            if (!canvas || canvas.width <= 0 || canvas.height <= 0) {
                return false;
            }
            const estimatedCss = viewportSession.getPageEstimatedCssDimensions(pageNumber);
            const cssPixels = Math.max(1, Math.ceil(estimatedCss.width) * Math.ceil(estimatedCss.height));
            const canvasPixels = canvas.width * canvas.height;
            if (canvasPixels > cssPixels * 1.05) {
                return false;
            }
            const sourceMaxPixels = resolvePdfRasterSourceMaxPixels(rasterDisplayProfile.value, pageNumber);
            const effectiveMaxPixels =
                sourceMaxPixels === null
                    ? performanceProfile.settledMaxCanvasPixels
                    : Math.min(performanceProfile.settledMaxCanvasPixels, sourceMaxPixels);
            const target = resolveBoundedRasterDimensions({
                width: estimatedCss.width * outputScale.value,
                height: estimatedCss.height * outputScale.value,
                maxPixels: effectiveMaxPixels,
                maxDimension: performanceProfile.settledMaxCanvasDimension,
            });
            return target.pixels > canvasPixels * 1.2;
        });
        if (candidates.length === 0) {
            return;
        }
        await renderingSession.renderVisiblePages(
            {
                start: Math.min(...candidates),
                end: Math.max(...candidates),
            },
            {
                bufferOverride: 0,
                contentIntent: 'canvas-only-refine',
                forceRerender: true,
                rasterDemandPages: candidates,
            },
        );
    }

    const regionSnip = usePdfRegionSnip({
        viewerContainer,
        document: documentSession,
        prepare: annotationSession.commitPdfEditorsForSave,
        settleSelection: settleVisibleRastersForCapture,
        viewState: props,
    });

    const pagePredicate = (predicate: (pageNumber: TPageNumber) => boolean) => (pageNumber: unknown) => {
        if (typeof pageNumber !== 'number') {
            return false;
        }
        const brandedPageNumber = parsePageNumber(pageNumber, documentSession.numPages.value);
        return brandedPageNumber !== null && predicate(brandedPageNumber);
    };
    const isPageBuffered = pagePredicate(viewportSession.viewModel.isPageBuffered);
    const isPageRenderedForClass = pagePredicate(renderingSession.isPageRenderedForClass);
    const isPagePainted = pagePredicate(renderingSession.isPagePainted);
    const isPageRenderFailed = pagePredicate(renderingSession.isPageRenderFailed);

    const renderViewModel = usePdfRenderViewModel({
        src,
        isLoading: documentSession.isLoading,
        pdfDocument: documentSession.pdfDocument,
        getPage: (pageNumber) => documentSession.getPage(requirePageNumber(pageNumber, documentSession.numPages.value)),
        openSurface: chassisAuthority.openSurface,
        isVisualReloadTransitionActive: viewportSession.reloadTransition.isVisualReloadTransitionActive,
        skeletonContentInsets: viewportSession.skeletonInsets.skeletonContentInsets,
        isPageBuffered,
        isPageRenderedForClass,
        isPageRenderFailed,
        shouldShowSkeleton: pagePredicate(isPageNearVisibleAndUnrendered),
        visibleRange: viewportSession.visibleRange,
        zoom,
        zoomMode,
        fitMode,
        continuousScroll,
        numPages: documentSession.numPages,
    });

    const SKELETON_BUFFER = 8;
    function isPageNearVisibleAndUnrendered(pageNumber: TPageNumber) {
        if (isPageRenderedForClass(pageNumber)) {
            return false;
        }
        const start = Math.max(1, viewportSession.visibleRange.value.start - SKELETON_BUFFER);
        const end = Math.min(documentSession.numPages.value, viewportSession.visibleRange.value.end + SKELETON_BUFFER);
        if (pageNumber >= start && pageNumber <= end) {
            return true;
        }
        if (viewportSession.viewModel.virtualizedContinuousMode.value) {
            const windowStart = viewportSession.viewModel.virtualWindowStart.value;
            const windowEnd = viewportSession.viewModel.virtualWindowEnd.value;
            if (pageNumber >= windowStart && pageNumber <= windowEnd) {
                return true;
            }
        }
        return false;
    }

    const {
        handleViewerMouseDown,
        handleViewerMouseMove,
        handleViewerMouseUp,
        handleViewerMouseLeave,
        handleSelectStart,
        handleViewerClick,
        handleViewerDblClick,
        handleViewerContextMenu,
    } = usePdfViewerMouseInteractions({
        isSnipActive: () => regionSnip.isActive.value || cropSelection.isSelecting.value,
        isViewerPanDragModeActive,
        markUserViewportInteraction: viewportSession.markUserViewportInteraction,
        cancelPendingSearchScroll: () => renderingSession.cancelPendingSearchScroll(),
        handleDragStart: (event) => startDrag(event, viewerContainer.value),
        handleDragMove: (event) => onDrag(event, viewerContainer.value),
        stopDrag,
        handleViewerClickAnnotation: (event) => annotationSession.commentCrud.handleAnnotationCommentClick(event),
        handleViewerDblClickAnnotation: (event) => annotationSession.commentCrud.handleAnnotationEditorDblClick(event),
        handleViewerContextMenuAnnotation: (event) => annotationSession.commentCrud.handleAnnotationCommentContextMenu(event),
    });

    usePdfViewerNavigationDiagnostics({
        currentPage: viewportSession.currentPage,
        visibleRange: viewportSession.visibleRange,
        isLoading: documentSession.isLoading,
        continuousScroll,
        fitMode,
        viewMode,
        zoom,
        navigationAnchorWindow: viewportSession.viewModel.navigationAnchorWindow,
        virtualizedContinuousMode: viewportSession.viewModel.virtualizedContinuousMode,
        virtualWindowStart: viewportSession.viewModel.virtualWindowStart,
        virtualWindowEnd: viewportSession.viewModel.virtualWindowEnd,
        searchNavigationTargetPage: viewportSession.singlePageScroll.searchNavigationTargetPage,
        searchNavigationState: viewportSession.singlePageScroll.searchNavigationState,
        getRasterSchedulerSnapshot: () => documentSession.rasterScheduler?.snapshot() ?? null,
        summarizeViewerStateForLog,
    });

    async function renderLoadedPdfPagesForBrowserPrint(
        targetDocument: IBrowserPrintDocument,
        pageNumbers: TPageNumber[],
        renderOptions?: { signal?: AbortSignal },
    ) {
        const pdfDocument = documentSession.pdfDocument.value;
        if (!pdfDocument) {
            throw new Error('Missing loaded PDF document');
        }
        const { renderPdfDocumentPagesForBrowserPrint } = await import('@app/utils/pdfPrint');
        await renderPdfDocumentPagesForBrowserPrint(targetDocument, pdfDocument, pageNumbers, renderOptions);
    }

    // Rotated pages change size (and Fit Width may change the scale) under
    // the reader, whose reading point turns with its page; the revision swap
    // then carries that point.
    function updatePageMutationFitWidth(pages?: readonly number[], rotationDelta?: 90 | 180 | 270 | null) {
        viewportSession.relayoutRotation(
            () => {
                if (zoomMode.value === 'fit-width' || zoomMode.value === 'fit-height') {
                    viewportSession.scale.invalidateScaleCache();
                    viewportSession.scale.computeFitWidthScale(viewerContainer.value, {
                        page: requirePageNumber(viewportSession.currentPage.value, documentSession.numPages.value),
                    });
                }
            },
            rotationDelta ?? 0,
            pages,
        );
    }

    // The rotation preview changes the geometry every view shares; the
    // document has each view keep its place and preview its own rasters.
    async function beginPageRotationPreview(input: { invalidatedPages: readonly number[]; rotationDelta: 90 | 180 | 270 }) {
        if (!documentSession.beginPageMutationRotationPreview(input.invalidatedPages, input.rotationDelta)) {
            return false;
        }
        await nextTick();
        return true;
    }

    function cancelPageRotationPreview(input: { invalidatedPages: readonly number[] }) {
        return documentSession.cancelPageMutationRotationPreview() || renderingSession.cancelPageRotationPreview(input.invalidatedPages);
    }

    const pdfViewerPublicApi = usePdfViewerPublicApiController({
        viewerContainer,
        documentSession,
        viewportSession,
        cancelPendingSearchScroll: () => renderingSession.cancelPendingSearchScroll(),
        annotationSession,
        waitForViewerLoadSettled: documentSession.waitForLoadSettled,
        renderVisiblePages: renderingSession.renderVisiblePages,
        renderLoadedPdfPagesForBrowserPrint,
        startImagePlacement,
        beginPageRotationPreview,
        cancelPageRotationPreview,
        preparePageMutationRevisionSwap: async (input) => {
            const didPrepare = documentSession.preparePageMutationRevisionSwap(
                String(input.documentRevision),
                input.invalidatedPages,
                input.pageNumber,
                input.rotationDelta,
                input.pageIdentityDelta,
            );
            if (!didPrepare) {
                return false;
            }
            if (
                input.rotationDelta !== undefined &&
                documentSession.pendingPageMutationRevisionSwap?.rotationDelta !== undefined &&
                documentSession.pendingPageMutationRevisionSwap.revision === String(input.documentRevision)
            ) {
                updatePageMutationFitWidth();
                await nextTick();
                renderingSession.preparePageRotationPreview(input.invalidatedPages, input.rotationDelta);
            }
            return true;
        },
        startCropSelection: cropSelection.startCropSelection,
        cancelCropSelection: cropSelection.cancelSelection,
        isCropSelecting: cropSelection.isSelecting,
    });

    return {
        t,
        viewerContainer,
        renderedPageStateVersion: readonly(renderingSession.renderedPageStateVersion),
        viewerClass: viewportSession.viewModel.viewerClass,
        containerStyle: viewportSession.viewModel.containerStyle,
        scaledMargin: viewportSession.scale.scaledMargin,
        openingVirtualExtentMinimumScrollHeight: viewportSession.openVirtualSurfaceGeometry.openingVirtualExtentMinimumScrollHeight,
        pagesToRender: viewportSession.viewModel.pagesToRender,
        virtualPageSegments: viewportSession.viewModel.virtualPageSegments,
        shouldShowPageSkeleton: renderViewModel.shouldShowPageSkeleton,
        isPageRenderFailed,
        isSpreadSingle: (page: number) => isStandaloneSpreadPage(page, viewMode.value, documentSession.numPages.value),
        isPageBuffered,
        isPageRendered: isPageRenderedForClass,
        // Pixels only; a painted page may still lack its text.
        pageRaster: (pageNumber: TPageNumber) =>
            !isPagePainted(pageNumber) ? null : renderingSession.isPageVisualReady(pageNumber) ? ('current' as const) : ('stale' as const),
        getPageScale: viewportSession.viewModel.getPageScale,
        getPagePlaceholderStyle: viewportSession.viewModel.getPagePlaceholderStyle,
        getExactPagePlaceholderStyle: viewportSession.openVirtualSurfaceGeometry.getExactPagePlaceholderStyle,
        topVirtualSpacerStyle: viewportSession.viewModel.topVirtualSpacerStyle,
        bottomVirtualSpacerStyle: viewportSession.openVirtualSurfaceGeometry.bottomVirtualSpacerStyle,
        flingBackdrop: viewportSession.flingBackdrop,
        pendingImagePlacement,
        isPendingImagePlacementFinalizing,
        handleViewportScroll: viewportSession.handleTrustedScroll,
        handleViewerWheel,
        handleViewerMouseDown,
        handleViewerMouseMove,
        handleViewerMouseUp,
        handleViewerMouseLeave,
        handleViewerClick,
        handleViewerDblClick,
        handleViewerContextMenu,
        handleSelectStart,
        handlePageContainerMounted: (pageNumber: TPageNumber) => viewportSession.markPageMounted(pageNumber),
        handlePageContainerUnmounted: (pageNumber: TPageNumber) => {
            viewportSession.markPageUnmounted(pageNumber);
            renderingSession.releaseUnmountedPage(pageNumber);
        },
        updatePendingImagePlacementRect,
        requestPendingImagePlacementFinalize,
        clearPendingImagePlacement,
        regionSnip,
        cropSelection,
        isViewerLoadingOverlayVisible: renderViewModel.isViewerLoadingOverlayVisible,
        handleViewerContainerRef: viewportSession.handleViewerContainerRef,
        pdfViewerPublicApi: Object.assign(pdfViewerPublicApi, regionSnip.captureApi, {
            isDocumentLoading: () => documentSession.isViewLoading.value,
        }),
    };
};
