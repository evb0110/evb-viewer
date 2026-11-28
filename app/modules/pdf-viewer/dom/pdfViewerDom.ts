import type {TPageNumber} from '@contracts/pageNumbers';

export const pdfViewerDomClasses = {
    pageContainer: 'page_container',
    renderedPageContainer: 'page_container--rendered',
    pageCanvas: 'page_canvas',
    textLayer: 'text-layer',
    textLayerPdfjs: 'textLayer',
    annotationLayer: 'annotation-layer',
    annotationLayerPdfjs: 'annotationLayer',
    annotationEditorLayer: 'annotation-editor-layer',
    annotationEditorLayerPdfjs: 'annotationEditorLayer',
    pageSkeleton: 'document-page-skeleton',
} as const;

export const pdfViewerDomSelectors = {
    pageContainer: `.${pdfViewerDomClasses.pageContainer}`,
    renderedPageContainer: `.${pdfViewerDomClasses.renderedPageContainer}`,
    pageCanvas: `.${pdfViewerDomClasses.pageCanvas}`,
    pageCanvasElement: `.${pdfViewerDomClasses.pageCanvas} canvas`,
    textLayer: `.${pdfViewerDomClasses.textLayer}`,
    textLayerAny: `.${pdfViewerDomClasses.textLayer}, .${pdfViewerDomClasses.textLayerPdfjs}`,
    annotationLayer: `.${pdfViewerDomClasses.annotationLayer}`,
    annotationLayerAny: `.${pdfViewerDomClasses.annotationLayer}, .${pdfViewerDomClasses.annotationLayerPdfjs}`,
    annotationEditorLayer: `.${pdfViewerDomClasses.annotationEditorLayer}`,
    annotationEditorLayerAny: `.${pdfViewerDomClasses.annotationEditorLayer}, .${pdfViewerDomClasses.annotationEditorLayerPdfjs}`,
    pageSkeleton: `.${pdfViewerDomClasses.pageSkeleton}`,
} as const;

function getPdfPageContainerSelector(pageNumber: TPageNumber) {
    return `${pdfViewerDomSelectors.pageContainer}[data-page="${pageNumber}"]`;
}

export function findPdfPageContainer(root: ParentNode | null | undefined, pageNumber: TPageNumber) {
    return root?.querySelector<HTMLElement>(getPdfPageContainerSelector(pageNumber)) ?? null;
}
