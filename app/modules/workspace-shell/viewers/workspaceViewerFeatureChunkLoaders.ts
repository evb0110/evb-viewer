import { loadDocumentPageSourceRenderer } from '@app/modules/document-viewer/public';

export type TWorkspaceViewerFeatureChunkTarget = 'pdf' | 'page-source';

export type TWorkspaceViewerChunkLoader = () => Promise<unknown>;

/** Async boundaries mounted inside DocumentViewerChassis. */
export const workspaceViewerFeatureChunkLoaders = {
    pdf: () => import('@app/modules/pdf-viewer/public/component-exports/pdfViewer'),
    'page-source': loadDocumentPageSourceRenderer,
} satisfies Record<TWorkspaceViewerFeatureChunkTarget, TWorkspaceViewerChunkLoader>;
