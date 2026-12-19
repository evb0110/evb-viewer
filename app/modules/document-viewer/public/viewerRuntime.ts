export { createDocumentOpeningPageFrame } from '@app/modules/document-viewer/runtime/documentOpeningPageFrame';
export { readScrollbarGutterThickness } from '@app/modules/document-viewer/layout/readScrollbarGutterThickness';
export {
    createDocumentViewerRuntime,
    documentViewerRuntimeKey,
    injectDocumentViewerRuntime,
    type IDocumentViewerRuntime,
    type TDocumentLivePagePaintMode,
} from '@app/modules/document-viewer/runtime/documentViewerRuntime';
export {
    createDocumentWheelZoomHandler,
    DOCUMENT_WHEEL_ZOOM_GESTURE_GRACE_MS,
    resolveDocumentPinchZoomDeltaPx,
    resolveDocumentWheelInteraction,
    resolveDocumentWheelZoomTarget,
    type IDocumentWheelInteraction,
    type IDocumentWheelSourceEvent,
} from '@app/modules/document-viewer/input/documentWheelInteraction';
export { default as DocumentViewportHost } from '@app/modules/document-viewer/runtime/DocumentViewportHost.vue';
export {
    readDocumentViewportClientBox,
    resolveDocumentAreaZoomTarget,
    type IDocumentAreaZoomTarget,
} from '@app/modules/document-viewer/input/documentAreaZoom';
export { useDocumentAreaZoomGesture } from '@app/modules/document-viewer/input/useDocumentAreaZoomGesture';
