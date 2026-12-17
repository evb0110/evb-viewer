export type {
    IDocumentViewerExpose,
    IPdfViewerAnnotationCommandExpose,
    IPdfViewerAnnotationCommentExpose,
    IPdfViewerCropExpose,
    IPdfViewerExpose,
    IPdfViewerSaveExpose,
    IPdfViewerShapeExpose,
    TAgentTextMarkupKind,
    TPdfSidebarTab,
} from '@app/modules/pdf-viewer/runtime/contracts/pdfViewerExpose.types';
export type { IAnnotationCreationFailureReport } from '@app/modules/pdf-viewer/engine/annotations/annotationCreationOutcome';
export type { IScrollToPageOptions } from '@app/modules/pdf-viewer/runtime/composables/pdf/usePdfScroll';
export type { IPdfSemanticAnchor } from '@contracts/recentReadingView';
export type { IPdfThumbnailPageGeometry } from '@app/modules/pdf-viewer/thumbnails/pdfThumbnailComponentContract';
