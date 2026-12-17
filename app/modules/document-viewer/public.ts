export {
    createPageNavigationRequest,
    type IDocumentNavigationRequest,
    type IDocumentNavigationTicket,
    type IDocumentTextAnchorNavigationOptions,
    type TDocumentNavigationReport,
    type TDocumentNavigationTarget,
} from '@app/modules/document-viewer/navigation/documentNavigationRequest';
export { default as DocumentViewportHost } from '@app/modules/document-viewer/runtime/DocumentViewportHost.vue';
export * from '@app/modules/document-viewer/thumbnails/documentThumbnailRenderMetrics';
export {
    applyPageLabelRange,
    applySparsePageLabelUpdates,
    buildPageLabelSegments,
    buildPageLabelsFromRanges,
    buildWholeDocumentPageLabelRanges,
    createPageLabelModel,
    derivePageLabelRangesFromLabels,
    findPageByPageLabelInput,
    formatPageIndicatorWithOptions,
    formatPageRange,
    getPageIndicatorLayoutMetrics,
    getPageLabelWindow,
    getVisiblePageLabel,
    isImplicitDefaultPageLabels,
    materializePageLabelsForCompatibility,
    normalizePageLabelRanges,
    PAGE_LABEL_DENSE_READ_MAX_PAGES,
    PAGE_LABEL_SMALL_COMPATIBILITY_MAX_PAGES,
    parsePageRangeInput,
    type IDocumentPageLabelModel,
    type TDocumentPageLabelLookup,
} from '@app/modules/document-viewer/pageLabels';
export {
    canScrollWithinPageBounds,
    resolveWheelDirection,
    resolveWheelTargetPage,
} from '@app/modules/document-viewer/single-page-wheel/singlePageWheelNavigation';
export { captureDocumentViewportResizeAnchor } from '@app/modules/document-viewer/runtime/captureDocumentViewportResizeAnchor';
export {
    clampClientPointToRect,
    clampKeyboardSelection,
    createKeyboardSelection,
    getRectHeight,
    getRectWidth,
    intersectClientRects,
    normalizeClientRect,
    toClientRect,
    toLocalRect,
    unionClientRects,
    updateKeyboardSelection,
    type IClientPoint,
    type IClientRect,
    type ILocalRect,
    type IOverlayRect,
} from '@app/modules/document-viewer/regionGeometry';
export {
    clampDocumentFitScale,
    clampDocumentManualZoom,
    stepDocumentZoom,
    type IDocumentZoomLimits,
} from '@app/modules/document-viewer/zoomPolicy';
export {
    createDocumentOpenSurfaceSession,
    documentOpenSurfaceSessionKey,
    hasCommittedDocumentOpeningLayout,
    injectDocumentOpenSurfaceSession,
    isDocumentOpenEmptySurfaceTransition,
    resolveDocumentOpenSurfaceViewportPolicy,
    resolveDocumentViewportCurrentPage,
    type IDocumentOpenSurfaceRenderOwner,
    type IDocumentOpenSurfaceSession,
    type IDocumentOpenSurfaceSnapshot,
    type TDocumentOpenSurfacePhase,
    type TDocumentViewportVisualOwner,
    whenDocumentOpeningPlaced,
} from '@app/modules/document-viewer/runtime/documentOpenSurfaceSession';
export { createAnchorPageWindow } from '@app/modules/document-viewer/virtualization/pageVirtualization';
export { createDocumentOpenGenerationErrorLatch } from '@app/modules/document-viewer/runtime/createDocumentOpenGenerationErrorLatch';
export { createDocumentOpeningPageFrame } from '@app/modules/document-viewer/runtime/documentOpeningPageFrame';
export { createDocumentPageSourceSearchBackend } from '@app/modules/document-viewer/search/createDocumentPageSourceSearchBackend';
export {
    createDocumentProjectionSession,
    ensurePdfProjection,
    type IDocumentProjectionSession,
    type TPdfProjectionReason,
} from '@app/modules/document-viewer/session/documentProjectionSession';
export { type IDocumentPageRange } from '@app/modules/document-viewer/documentPageRange';
export {
    createDocumentTransitionChannel,
    type IDocumentTransition,
} from '@app/modules/document-viewer/lifecycle/createDocumentTransitionChannel';
export {
    createDocumentViewerRuntime,
    documentViewerRuntimeKey,
    injectDocumentViewerRuntime,
    type IDocumentViewerRuntime,
    type TDocumentLivePagePaintMode,
} from '@app/modules/document-viewer/runtime/documentViewerRuntime';
export type { IDocumentViewportFlingBackdrop } from '@app/modules/document-viewer/runtime/documentViewportFlingBackdrop';
export {
    clearDocumentViewportPaneRelocationScrollFence,
    consumeDocumentViewportPaneRelocationScrollFence,
    fenceDocumentViewportPaneRelocationScroll,
    observeDocumentViewportWheelInteraction,
    type IDocumentViewportWrite,
    type IDocumentViewportWritePort,
} from '@app/modules/document-viewer/runtime/documentViewportWritePort';
export {
    createDocumentWheelZoomHandler,
    DOCUMENT_WHEEL_ZOOM_GESTURE_GRACE_MS,
    resolveDocumentPinchZoomDeltaPx,
    resolveDocumentWheelInteraction,
    resolveDocumentWheelZoomTarget,
    type IDocumentWheelInteraction,
    type IDocumentWheelSourceEvent,
} from '@app/modules/document-viewer/input/documentWheelInteraction';
export { createDocumentPageSlotRegistry } from '@app/modules/document-viewer/page-slots/createDocumentPageSlotRegistry';
export { createPdfPageSource } from '@app/modules/document-viewer/source/createPdfPageSource';
export { createWheelFlipGate } from '@app/modules/document-viewer/single-page-wheel/createWheelFlipGate';
export {
    DEFAULT_DOCUMENT_SEARCH_OPTIONS,
    getDocumentSearchQueryError,
    resolveDocumentSearchQuery,
    type IDocumentSearchMatch,
} from '@app/modules/document-viewer/providers/documentSearch';
export { DOCUMENT_PAGE_GUTTER_PX } from '@app/modules/document-viewer/layout/documentPageGutterPx';
export { readDocumentNavigationTopInset } from '@app/modules/document-viewer/layout/readDocumentNavigationTopInset';
export { readScrollbarGutterThickness } from '@app/modules/document-viewer/layout/readScrollbarGutterThickness';
export { formatDocumentSearchResultsSummary } from '@app/modules/document-viewer/providers/formatDocumentSearchResultsSummary';
export {
    getDocumentBookmarkVisibleRows,
    isDocumentBookmarkExpanded,
    resolveDocumentBookmarkRevealRowIndex,
    toggleDocumentBookmarkExpansion,
    type IDocumentBookmarkTreeItem,
    type TDocumentBookmarkDisplayMode,
    type TDocumentBookmarkPersistenceRefusal,
    type TDocumentBookmarkStatus,
} from '@app/modules/document-viewer/bookmarks/documentBookmarks';
export { type IPagePreviewOutlineItem, type IPagePreviewSource } from '@app/modules/document-viewer/pagePreviewSource';
export {
    PDF_SOURCE_CAPABILITIES,
    type IDocumentPageMetrics,
    type IDocumentPageRenderRequest,
    type IDocumentPageSource,
    type IDocumentSourceCapabilities,
    type IDocumentRenderLease,
    type TDocumentPageSourceKind,
} from '@app/modules/document-viewer/source/documentPageSource';
export {
    resolveDocumentRasterResidencyPlan,
    type IDocumentRasterResidencyPlan,
} from '@app/modules/document-viewer/rendering/resolveDocumentRasterResidencyPlan';
export {
    type IDocumentSearchBackend,
    type IDocumentSearchProgress,
    type IDocumentSearchSession,
    type TDocumentSearchDirection,
} from '@app/modules/document-viewer/search/documentSearch';
export { type IDocumentThumbnailListEmits } from '@app/modules/document-viewer/thumbnails/documentThumbnailListEmits';
/** The page-source renderer stays its own async chunk; only the chassis mounts it. */
export const loadDocumentPageSourceRenderer = () =>
    import('@app/modules/document-viewer/page-source-renderer/DocumentPageSourceFeaturePack.vue');
export { type TMemoryPressureLevel } from '@app/utils/viewerResidencyPolicy';
export { resolveWorkspaceMemoryBudget } from '@app/modules/document-viewer/runtime/workspaceMemoryBudget';
export {
    RGBA_BYTES_PER_PIXEL,
    workspaceSurfaceBudgetController,
    type IWorkspaceSurfaceBudgetController,
    type IWorkspaceSurfaceLease,
    type IWorkspaceSurfaceBudgetSnapshot,
} from '@app/modules/document-viewer/runtime/workspaceSurfaceBudgetController';
export { reconcileDocumentSidebarTab, type TDocumentSidebarTab } from '@app/modules/document-viewer/sidebar/documentSidebarTabs';
export {
    DEFAULT_MAX_RASTER_DIMENSION,
    resolveBoundedRasterDimensions,
    type IBoundedRasterDimensions,
} from '@app/modules/document-viewer/resolveBoundedRasterDimensions';
export { resolveDjvuPageSizeInPoints } from '@app/modules/document-viewer/source/resolveDjvuPageSizeInPoints';
export {
    readArrivedViewportClientSize,
    resolveDocumentPageSourceOpeningFrame,
} from '@app/modules/document-viewer/layout/resolveDocumentPageSourceOpeningFrame';
export { resolveVirtualRowRevealScrollTop } from '@app/modules/document-viewer/virtualization/resolveVirtualRowRevealScrollTop';
export { reportDocumentViewportPlacement } from '@app/modules/document-viewer/runtime/reportDocumentViewportPlacement';
export { useDocumentBookmarkSession } from '@app/modules/document-viewer/bookmarks/useDocumentBookmarkSession';
export { useDocumentSidebarCapabilitySession } from '@app/modules/document-viewer/sidebar/useDocumentSidebarCapabilitySession';
export {
    placeDocumentThumbnailRailsWithin,
    useDocumentThumbnailController,
} from '@app/modules/document-viewer/thumbnails/useDocumentThumbnailController';
export {
    PDF_PAGE_METRICS_DENSE_LIMIT,
    cloneSparsePageMetrics,
    forEachKnownPageMetric,
    getIndexedValue,
    getPageMetricMaximum,
    isExplicitSparsePageMetrics,
    markSparsePageMetrics,
    normalizePageMetrics,
    projectPdfPageMetricForView,
    type IPdfLazyIndexedCollection,
} from '@app/modules/document-viewer/layout/normalizePageMetrics';
export { buildPageLayoutMetrics } from '@app/modules/document-viewer/layout/buildPageLayoutMetrics';
export {
    PDF_VIEWER_SCROLL_SEGMENT_MAX_HEIGHT,
    createLayoutPhysicalScrollSession,
    getLayoutContentHeight,
    getLayoutContentWidth,
    getLayoutPageHeight,
    getLayoutPageScale,
    getLayoutPageTop,
    getLayoutPageWidth,
    getLayoutPhysicalScrollSegment,
    resolveLayoutPhysicalScrollOrigin,
    getLayoutRowHeight,
    getLayoutRowScale,
    getLayoutRowTop,
    type IPdfPageLayoutMetrics,
    type TPdfLayoutRowScaleMode,
} from '@app/modules/document-viewer/layout/pdfPageLayoutMetrics';
export {
    doesPdfFitHeightReserveHorizontalScrollbar,
    doesSingleRowFitHeightOverflowWidth,
    resolveFitAvailableHeight,
    resolveFitAvailableWidth,
    resolveFitHeightRowScale,
    resolvePdfFitHeightTrackOverflowSummary,
    resolveWholePageRowFit,
    type IPdfFitHeightTrackOverflowSummary,
} from '@app/modules/document-viewer/layout/resolveFitLayout';
export { getPageRowBoundsForViewMode } from '@app/modules/document-viewer/layout/getPageRowBoundsForViewMode';
export { resolveCurrentSpreadBaseWidth } from '@app/modules/document-viewer/layout/resolveCurrentSpreadBaseWidth';
export {
    resolvePdfFitWidthDimensions,
    resolvePdfFitWidthRowWidths,
} from '@app/modules/document-viewer/layout/resolvePdfFitWidthDimensions';
export {
    createDocumentViewportScrollActivityTracker,
    documentViewportScrollActivity,
    type IDocumentViewportScrollActivity,
} from '@app/modules/document-viewer/runtime/documentViewportScrollActivity';
export {
    createPdfViewportGeometryFromLayout,
    resolvePageIndicatorFromScroll,
    resolveAnchorFromScroll,
    resolveRetainedAnchorFromScroll,
    resolveScrollForAnchor,
    resolveScrollForPageRect,
    type IPdfSemanticAnchor,
    type IPdfViewportGeometry,
} from '@app/modules/document-viewer/layout/pdfViewportGeometry';
export { holdPageEdges, readPageEdgeHold, type IPageEdgeHold } from '@app/modules/document-viewer/layout/pageEdgeHold';
