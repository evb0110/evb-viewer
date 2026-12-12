import type { TPageNumber } from '@contracts/pageNumbers';

// Preserve existing DOM IDs used by the text, structure and annotation layers.
export const PDF_ANNOTATION_ELEMENT_ID_PREFIX = 'pdfjs_internal_id_';

export const pdfViewerDomClasses = {
    pageContainer: 'page_container',
    renderedPageContainer: 'page_container--rendered',
    pageCanvas: 'page_canvas',
    textLayer: 'text-layer',
    textLayerLegacy: 'textLayer',
    annotationLayer: 'annotation-layer',
    annotationLayerLegacy: 'annotationLayer',
    pageSkeleton: 'document-page-skeleton',
} as const;

export const pdfViewerDomSelectors = {
    pageContainer: `.${pdfViewerDomClasses.pageContainer}`,
    renderedPageContainer: `.${pdfViewerDomClasses.renderedPageContainer}`,
    pageCanvas: `.${pdfViewerDomClasses.pageCanvas}`,
    pageCanvasElement: `.${pdfViewerDomClasses.pageCanvas} canvas`,
    textLayer: `.${pdfViewerDomClasses.textLayer}`,
    textLayerAny: `.${pdfViewerDomClasses.textLayer}, .${pdfViewerDomClasses.textLayerLegacy}`,
    annotationLayer: `.${pdfViewerDomClasses.annotationLayer}`,
    annotationLayerAny: `.${pdfViewerDomClasses.annotationLayer}, .${pdfViewerDomClasses.annotationLayerLegacy}`,
    pageSkeleton: `.${pdfViewerDomClasses.pageSkeleton}`,
} as const;

function getPdfPageContainerSelector(pageNumber: TPageNumber) {
    return `${pdfViewerDomSelectors.pageContainer}[data-page="${pageNumber}"]`;
}

export function findPdfPageContainer(root: ParentNode | null | undefined, pageNumber: TPageNumber) {
    return root?.querySelector<HTMLElement>(getPdfPageContainerSelector(pageNumber)) ?? null;
}
