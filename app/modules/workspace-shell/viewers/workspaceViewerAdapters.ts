import type { Component } from 'vue';
import { createDefaultWorkspaceViewerCapabilities, type IWorkspaceViewerCapabilities } from '@app/types/workspaceExpose';
import type {
    IWorkspaceViewerAdapter,
    IWorkspaceViewerResolveContext,
    TWorkspaceViewerAdapterId,
    TWorkspaceViewerDocumentType,
} from '@app/modules/workspace-shell/viewers/workspaceViewerAdapterTypes';
import { workspaceViewerChunkLoaders } from '@app/modules/workspace-shell/viewers/workspaceViewerChunkLoaders';
import type { TPdfViewMode } from '@contracts/shared';

const DocumentViewerChassis = defineAsyncComponent(() =>
    workspaceViewerChunkLoaders.chassis().then((componentModule) => componentModule.default),
) as Component;

const PDF_VIEWER_CAPABILITIES = {
    ...createDefaultWorkspaceViewerCapabilities(),
    closeableDocument: true,
    crop: true,
    equalizePageWidths: true,
    optimizePdf: true,
    pdfDocument: true,
    pdfMutationActions: true,
    print: true,
    regionCapture: true,
    repairSave: true,
    save: true,
    saveAs: true,
    sidebar: true,
    continuousScroll: true,
    viewMode: true,
    viewRotation: true,
} as const satisfies IWorkspaceViewerCapabilities;

const DJVU_VIEWER_CAPABILITIES = {
    ...createDefaultWorkspaceViewerCapabilities(),
    closeableDocument: true,
    conversionBanner: true,
    conversionDialog: true,
    pdfMutationActions: true,
    print: true,
    saveAs: true,
    sidebar: true,
    continuousScroll: true,
    viewMode: false,
    viewRotation: false,
} as const satisfies IWorkspaceViewerCapabilities;

export function resolveWorkspaceViewerViewMode(
    capabilities: Pick<IWorkspaceViewerCapabilities, 'viewMode'> | undefined,
    storedViewMode: TPdfViewMode,
): TPdfViewMode {
    return capabilities?.viewMode === true ? storedViewMode : 'single';
}

const WORKSPACE_VIEWER_ADAPTERS = [
    {
        id: 'pdf',
        driverProfile: {
            id: 'pdf',
            isDjvu: false,
            isPdf: true,
            rendererKind: 'pdf',
            sourceKind: 'pdf',
        },
        component: DocumentViewerChassis,
        documentTypes: ['pdf', 'image'],
        capabilities: PDF_VIEWER_CAPABILITIES,
    },
    {
        id: 'djvu',
        driverProfile: {
            id: 'djvu',
            isDjvu: true,
            isPdf: false,
            rendererKind: 'page-source',
            sourceKind: 'djvu',
        },
        component: DocumentViewerChassis,
        documentTypes: ['djvu'],
        capabilities: DJVU_VIEWER_CAPABILITIES,
    },
] as const satisfies readonly IWorkspaceViewerAdapter[];

export function getWorkspaceViewerAdapter(adapterId: TWorkspaceViewerAdapterId): IWorkspaceViewerAdapter {
    const adapter = WORKSPACE_VIEWER_ADAPTERS.find((candidate) => candidate.id === adapterId);
    if (!adapter) {
        throw new Error(`Workspace viewer adapter "${adapterId}" is not registered.`);
    }
    return adapter;
}

export function resolveWorkspaceViewerAdapter(context: IWorkspaceViewerResolveContext): IWorkspaceViewerAdapter | null {
    if (context.isDjvuMode && context.djvuSourcePath && !context.pdfSourcePath) {
        return getWorkspaceViewerAdapter('djvu');
    }

    if (context.pdfSourcePath) {
        return getWorkspaceViewerAdapter('pdf');
    }

    return null;
}

// Pending/pre-mount records seed from the document type's adapter; the mounted
// workspace overwrites capabilities with the resolved adapter's set.
const DEFAULT_VIEWER_ADAPTER_ID_BY_DOCUMENT_TYPE: Record<TWorkspaceViewerDocumentType, TWorkspaceViewerAdapterId> = {
    pdf: 'pdf',
    image: 'pdf',
    djvu: 'djvu',
};

export function getWorkspaceViewerAdapterForDocumentType(documentType: TWorkspaceViewerDocumentType): IWorkspaceViewerAdapter {
    return getWorkspaceViewerAdapter(DEFAULT_VIEWER_ADAPTER_ID_BY_DOCUMENT_TYPE[documentType]);
}

export function hasWorkspaceViewerDocumentCapabilities(capabilities: IWorkspaceViewerCapabilities | undefined) {
    return capabilities?.closeableDocument === true;
}
