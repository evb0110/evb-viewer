import type {Ref} from 'vue';
import type {TDocumentRef} from '@contracts/documentRef';
import type {IDocumentRevisionInfo, TDocumentRevisionToken} from '@contracts/documentRevision';
import {usePdfSearch} from '@app/modules/pdf-viewer/public';
import {usePageSearch, type IPageSearchSidebarTabs} from '@app/modules/workspace-shell/composables/usePageSearch';
import {useSidebarResize} from '@app/modules/workspace-shell/composables/useSidebarResize';
import type {TPdfSidebarTab} from '@app/modules/workspace-shell/types/workspaceOrchestration.types';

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
    initialSidebarWidth?: number | undefined;
}

export const useWorkspaceSearchSidebar = (options: IWorkspaceSearchSidebarOptions) => {
    const {isPdfDocument, workingCopyPath, documentRevisionToken, documentRevisionInfo, showSidebar, sidebarTab, dragMode, totalPages} =
        options;

    const {
        searchQuery,
        submittedSearchQuery,
        searchOptions,
        results,
        pageMatches,
        currentResultIndex,
        currentResultNavigationId,
        currentResult,
        isSearching,
        searchError,
        totalMatches,
        search,
        goToResult,
        setResultIndex,
        cancelSearch,
        clearSearch,
        searchProgress,
        resetSearchCache,
        adoptPageRotation,
        isTruncated,
        minQueryLength,
    } = usePdfSearch({documentRevisionToken});

    const {
        openSearch,
        searchFocusRequest,
        openAnnotations,
        closeSearch,
        handleSearch,
        handleSearchNext,
        handleSearchPrevious,
        handleGoToResult,
    } = usePageSearch({
        sidebarTabs: options.sidebarTabs,
        isPdfDocument,
        showSidebar,
        sidebarTab,
        dragMode,
        workingCopyPath,
        documentRevisionToken,
        documentRevisionInfo,
        totalPages,
        searchQuery,
        searchOptions,
        search,
        goToResult,
        setResultIndex,
        clearSearch,
    });

    const {
        sidebarWidth,
        sidebarContentWidth,
        sidebarWrapperStyle,
        isSidebarOverlay,
        isResizingSidebar,
        isPointerResizingSidebar,
        isSlidingSidebar,
        effectiveMaxWidth: sidebarMaxWidth,
        startSidebarResize,
        resizeSidebarBy,
        setSidebarContainerWidth,
        cleanupSidebarResizeListeners,
    } = useSidebarResize({
        showSidebar,
        initialWidth: options.initialSidebarWidth,
    });

    return {
        searchQuery,
        submittedSearchQuery,
        searchOptions,
        results,
        pageMatches,
        currentResultIndex,
        currentResultNavigationId,
        currentResult,
        isSearching,
        searchError,
        totalMatches,
        searchProgress,
        isTruncated,
        minQueryLength,
        cancelSearch,
        openSearch,
        searchFocusRequest,
        openAnnotations,
        closeSearch,
        handleSearch,
        handleSearchNext,
        handleSearchPrevious,
        handleGoToResult,
        resetSearchCache,
        adoptPageRotation,
        sidebarWidth,
        sidebarContentWidth,
        sidebarWrapperStyle,
        isSidebarOverlay,
        isResizingSidebar,
        isPointerResizingSidebar,
        isSlidingSidebar,
        sidebarMaxWidth,
        startSidebarResize,
        resizeSidebarBy,
        setSidebarContainerWidth,
        cleanupSidebarResizeListeners,
    };
};
