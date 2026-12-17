import type { Ref } from 'vue';
import type { TDocumentRef } from '@contracts/documentRef';
import type { IDocumentRevisionInfo, TDocumentRevisionToken } from '@contracts/documentRevision';
import { usePdfSearch } from '@app/modules/pdf-viewer/public/viewerState';
import { usePageSearch, type IPageSearchSidebarTabs } from '@app/modules/workspace-shell/composables/usePageSearch';
import { useSidebarResize } from '@app/modules/workspace-shell/composables/useSidebarResize';
import type { TPdfSidebarTab } from '@app/modules/workspace-shell/types/workspaceOrchestration.types';

interface IWorkspaceSearchSidebarOptions {
    sidebarTabs: IPageSearchSidebarTabs;
    isPdfDocument: Readonly<Ref<boolean>>;
    workingCopyPath: Ref<TDocumentRef | null>;
    documentRevisionToken: Ref<TDocumentRevisionToken | null>;
    documentRevisionInfo: Readonly<Ref<IDocumentRevisionInfo | null>>;
    showSidebar: Ref<boolean>;
    sidebarTab: Ref<TPdfSidebarTab>;
    dragMode: Ref<boolean>;
    totalPages: Ref<number>;
    isCompactViewport?: Readonly<Ref<boolean>>;
    initialSidebarWidth?: number | undefined;
}

export const useWorkspaceSearchSidebar = (options: IWorkspaceSearchSidebarOptions) => {
    const { search, goToResult, setResultIndex, clearSearch, ...pdfSearch } = usePdfSearch({
        documentRevisionToken: options.documentRevisionToken,
    });

    const pageSearch = usePageSearch({
        sidebarTabs: options.sidebarTabs,
        isPdfDocument: options.isPdfDocument,
        showSidebar: options.showSidebar,
        sidebarTab: options.sidebarTab,
        dragMode: options.dragMode,
        workingCopyPath: options.workingCopyPath,
        documentRevisionToken: options.documentRevisionToken,
        documentRevisionInfo: options.documentRevisionInfo,
        totalPages: options.totalPages,
        searchQuery: pdfSearch.searchQuery,
        searchOptions: pdfSearch.searchOptions,
        search,
        goToResult,
        setResultIndex,
        clearSearch,
    });

    const { effectiveMaxWidth: sidebarMaxWidth, ...sidebarResize } = useSidebarResize({
        showSidebar: options.showSidebar,
        initialWidth: options.initialSidebarWidth,
        ...(options.isCompactViewport ? { isCompactViewport: options.isCompactViewport } : {}),
    });

    return {
        ...pdfSearch,
        clearSearch,
        ...pageSearch,
        ...sidebarResize,
        sidebarMaxWidth,
    };
};
