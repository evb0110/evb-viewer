export { type IDocumentPageRange } from '@app/modules/document-viewer/documentPageRange';
export {
    PDF_SOURCE_CAPABILITIES,
    type IDocumentPageMetrics,
    type IDocumentPageRenderRequest,
    type IDocumentPageSource,
    type IDocumentSourceCapabilities,
    type IDocumentRenderLease,
    type TDocumentPageSourceKind,
} from '@app/modules/document-viewer/source/documentPageSource';
export { resolveDjvuPageSizeInPoints } from '@app/modules/document-viewer/source/resolveDjvuPageSizeInPoints';

/** The page-source renderer stays its own async chunk; only the chassis mounts it. */
export const loadDocumentPageSourceRenderer = () =>
    import('@app/modules/document-viewer/page-source-renderer/DocumentPageSourceFeaturePack.vue');
