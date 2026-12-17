import type { Ref } from 'vue';
import type { TDocumentRef } from '@contracts/documentRef';
import type { IDocumentRevisionInfo, TDocumentRevisionToken } from '@contracts/documentRevision';
import type { IResolvedSearchMatchOptions, ISearchMatchOptions } from '@contracts/search';
import type { TPdfSidebarTab } from '@app/modules/workspace-shell/types/workspaceOrchestration.types';
import { reconcileDocumentSidebarTab } from '@app/modules/document-viewer/public/sidebar';
import { BrowserLogger } from '@app/utils/browserLogger';
import { getPerformanceProfile } from '@app/utils/performanceProfile';
import { getSearchCapability } from '@app/utils/getSearchCapability';
import { isDesktopPlatformActive } from '@app/utils/platform';

/**
 * The rendered sidebar's tabs. While they are not ready, shared callers keep
 * the historical PDF fallback; once ready, an empty list means the active
 * format has no sidebar capability.
 */
export interface IPageSearchOptions {
    revealSidebar?: boolean;
}

export interface IPageSearchSidebarTabs {
    ready: Readonly<Ref<boolean>>;
    availableTabs: Readonly<Ref<readonly TPdfSidebarTab[]>>;
}

interface IWarmIndexTarget {
    path: TDocumentRef;
    revision: TDocumentRevisionToken;
}

type TPageSearchRevisionInfo = Pick<IDocumentRevisionInfo, 'documentRef' | 'token'>;

interface IPageSearchDeps {
    sidebarTabs: IPageSearchSidebarTabs;
    isPdfDocument: Readonly<Ref<boolean>>;
    showSidebar: Ref<boolean>;
    sidebarTab: Ref<TPdfSidebarTab>;
    dragMode: Ref<boolean>;
    workingCopyPath: Ref<TDocumentRef | null>;
    documentRevisionToken: Ref<TDocumentRevisionToken | null>;
    documentRevisionInfo: Readonly<Ref<TPageSearchRevisionInfo | null>>;
    totalPages: Ref<number>;
    searchQuery: Ref<string>;
    searchOptions: Ref<IResolvedSearchMatchOptions>;
    search: (
        query: string,
        path: TDocumentRef,
        totalPages?: number,
        options?: ISearchMatchOptions,
        documentRevisionToken?: TDocumentRevisionToken | null,
    ) => Promise<boolean>;
    goToResult: (direction: 'next' | 'previous') => void | Promise<void>;
    setResultIndex: (index: number) => void;
    clearSearch: () => void;
}

export const usePageSearch = (deps: IPageSearchDeps) => {
    const {
        sidebarTabs,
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
    } = deps;

    const searchFocusRequest = ref(0);
    let lastWarmedTarget: IWarmIndexTarget | null = null;

    function canOpenSearchTab() {
        return !sidebarTabs.ready.value || sidebarTabs.availableTabs.value.includes('search');
    }

    function logWarmIndexFailure(
        path: TDocumentRef,
        pageCount: number | undefined,
        documentRevision: TDocumentRevisionToken | null,
        error: unknown,
    ) {
        BrowserLogger.debug('pdf-search', 'Failed to prewarm search index', {
            path,
            pageCount,
            documentRevision,
            error,
        });
    }

    function warmPdfSearchIndexIfEligible() {
        // On low-tier hosts, skip speculative Search-sidebar index warmup so
        // foreground renders and explicit queries (including in other tabs on
        // 2-core CPUs) never contend with an unrequested full-document extract.
        if (
            !isDesktopPlatformActive() ||
            getPerformanceProfile().tier === 'low' ||
            !isPdfDocument.value ||
            !showSidebar.value ||
            sidebarTab.value !== 'search' ||
            !canOpenSearchTab()
        ) {
            return;
        }
        const path = workingCopyPath.value;
        if (!path) {
            return;
        }
        const revisionInfo = documentRevisionInfo.value;
        if (!revisionInfo || revisionInfo.documentRef !== path) {
            return;
        }
        const revision = revisionInfo.token;
        if (lastWarmedTarget && lastWarmedTarget.path === path && lastWarmedTarget.revision === revision) {
            return;
        }
        lastWarmedTarget = { path, revision };

        const pageCount = totalPages.value > 0 ? totalPages.value : undefined;
        const warmOptions = {
            ...(pageCount === undefined ? {} : { pageCount }),
            documentRevision: revision,
        };
        try {
            void Promise.resolve(getSearchCapability().warmIndex(path, warmOptions)).catch((error: unknown) => {
                logWarmIndexFailure(path, pageCount, revision, error);
            });
        } catch (error: unknown) {
            logWarmIndexFailure(path, pageCount, revision, error);
        }
    }

    function openSearch(options?: IPageSearchOptions) {
        if (!canOpenSearchTab()) {
            return;
        }
        if (options?.revealSidebar !== false) {
            showSidebar.value = true;
            sidebarTab.value = 'search';
        }
        searchFocusRequest.value += 1;
        warmPdfSearchIndexIfEligible();
    }

    function openAnnotations() {
        if (showSidebar.value && sidebarTab.value === 'annotations') {
            showSidebar.value = false;
            return;
        }
        showSidebar.value = true;
        sidebarTab.value = 'annotations';
        dragMode.value = false;
    }

    function closeSearch() {
        clearSearch();
        if (!sidebarTabs.ready.value) {
            sidebarTab.value = 'thumbnails';
            return;
        }

        const nonSearchTabs = sidebarTabs.availableTabs.value.filter((tab) => tab !== 'search');
        const fallback = reconcileDocumentSidebarTab('thumbnails', nonSearchTabs);
        if (fallback) {
            sidebarTab.value = fallback;
            return;
        }

        showSidebar.value = false;
    }

    watch(workingCopyPath, clearSearch);

    watch(
        [showSidebar, sidebarTab, sidebarTabs.ready, sidebarTabs.availableTabs, isPdfDocument, workingCopyPath, documentRevisionInfo],
        ([, , , , , nextPath, nextRevisionInfo]) => {
            if (
                lastWarmedTarget &&
                (lastWarmedTarget.path !== nextPath ||
                    nextRevisionInfo === null ||
                    nextRevisionInfo.documentRef !== nextPath ||
                    lastWarmedTarget.revision !== nextRevisionInfo.token)
            ) {
                lastWarmedTarget = null;
            }
            warmPdfSearchIndexIfEligible();
        },
        { immediate: true },
    );

    async function handleSearch(options?: IPageSearchOptions) {
        if (workingCopyPath.value) {
            if (options?.revealSidebar !== false) {
                showSidebar.value = true;
                sidebarTab.value = 'search';
            }
            await search(
                searchQuery.value,
                workingCopyPath.value,
                totalPages.value > 0 ? totalPages.value : undefined,
                searchOptions.value,
                documentRevisionToken.value,
            );
        }
    }

    function handleSearchNext() {
        void goToResult('next');
    }

    function handleSearchPrevious() {
        void goToResult('previous');
    }

    function handleGoToResult(index: number) {
        setResultIndex(index);
    }

    return {
        openSearch,
        searchFocusRequest,
        openAnnotations,
        closeSearch,
        handleSearch,
        handleSearchNext,
        handleSearchPrevious,
        handleGoToResult,
    };
};
