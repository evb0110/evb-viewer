export * from '@app/modules/document-viewer/public/navigation';
export * from '@app/modules/document-viewer/thumbnails/documentThumbnailRenderMetrics';
export * from '@app/modules/document-viewer/public/pageLabels';
export {
    canScrollWithinPageBounds,
    resolveWheelDirection,
    resolveWheelTargetPage,
} from '@app/modules/document-viewer/single-page-wheel/singlePageWheelNavigation';
export { captureDocumentViewportResizeAnchor } from '@app/modules/document-viewer/runtime/captureDocumentViewportResizeAnchor';
export * from '@app/modules/document-viewer/public/regionGeometry';
export * from '@app/modules/document-viewer/public/zoom';
export * from '@app/modules/document-viewer/public/openSurface';
export { createAnchorPageWindow } from '@app/modules/document-viewer/virtualization/pageVirtualization';
export { createDocumentOpenGenerationErrorLatch } from '@app/modules/document-viewer/runtime/createDocumentOpenGenerationErrorLatch';
export * from '@app/modules/document-viewer/public/viewerRuntime';
export * from '@app/modules/document-viewer/public/search';
export * from '@app/modules/document-viewer/public/projection';
export * from '@app/modules/document-viewer/public/pageSource';
export {
    createDocumentTransitionChannel,
    type IDocumentTransition,
} from '@app/modules/document-viewer/lifecycle/createDocumentTransitionChannel';
export type { IDocumentViewportFlingBackdrop } from '@app/modules/document-viewer/runtime/documentViewportFlingBackdrop';
export * from '@app/modules/document-viewer/public/viewportWritePort';
export { createDocumentPageSlotRegistry } from '@app/modules/document-viewer/page-slots/createDocumentPageSlotRegistry';
export { createPdfPageSource } from '@app/modules/document-viewer/source/createPdfPageSource';
export { createWheelFlipGate } from '@app/modules/document-viewer/single-page-wheel/createWheelFlipGate';
export { DOCUMENT_PAGE_GUTTER_PX } from '@app/modules/document-viewer/layout/documentPageGutterPx';
export { readDocumentNavigationTopInset } from '@app/modules/document-viewer/layout/readDocumentNavigationTopInset';
export { readScrollbarGutterThickness } from '@app/modules/document-viewer/layout/readScrollbarGutterThickness';
export { formatDocumentSearchResultsSummary } from '@app/modules/document-viewer/providers/formatDocumentSearchResultsSummary';
export * from '@app/modules/document-viewer/public/bookmarks';
export { type IPagePreviewOutlineItem, type IPagePreviewSource } from '@app/modules/document-viewer/pagePreviewSource';
export {
    resolveDocumentRasterResidencyPlan,
    type IDocumentRasterResidencyPlan,
} from '@app/modules/document-viewer/rendering/resolveDocumentRasterResidencyPlan';
export { type IDocumentThumbnailListEmits } from '@app/modules/document-viewer/thumbnails/documentThumbnailListEmits';
export * from '@app/modules/document-viewer/public/memoryBudget';
export * from '@app/modules/document-viewer/public/sidebar';
export {
    DEFAULT_MAX_RASTER_DIMENSION,
    resolveBoundedRasterDimensions,
    type IBoundedRasterDimensions,
} from '@app/modules/document-viewer/resolveBoundedRasterDimensions';
export {
    readArrivedViewportClientSize,
    resolveDocumentPageSourceOpeningFrame,
} from '@app/modules/document-viewer/layout/resolveDocumentPageSourceOpeningFrame';
export { resolveVirtualRowRevealScrollTop } from '@app/modules/document-viewer/virtualization/resolveVirtualRowRevealScrollTop';
export { reportDocumentViewportPlacement } from '@app/modules/document-viewer/runtime/reportDocumentViewportPlacement';
export * from '@app/modules/document-viewer/public/thumbnails';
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
export * from '@app/modules/document-viewer/public/layout';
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
