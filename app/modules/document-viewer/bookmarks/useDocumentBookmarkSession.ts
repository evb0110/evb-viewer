import { getErrorMessage } from '@app/utils/error';
import type { Ref } from 'vue';
import type { IDocumentPageSource } from '@app/modules/document-viewer/source/documentPageSource';
import {
    createDocumentBookmarkTree,
    findDocumentBookmark,
    getDocumentBookmarkActivePath,
    toggleDocumentBookmarkExpansion,
    type IDocumentBookmarkTreeItem,
    type TDocumentBookmarkDisplayMode,
    type TDocumentBookmarkStatus,
} from '@app/modules/document-viewer/bookmarks/documentBookmarks';

interface IUseDocumentBookmarkSessionOptions {
    source: Readonly<Ref<IDocumentPageSource | null>>;
    currentPage: Readonly<Ref<number>>;
    isActive: Readonly<Ref<boolean>>;
}

function collectBranchIds(items: readonly IDocumentBookmarkTreeItem[]) {
    const ids: string[] = [];
    const pending = [...items];
    while (pending.length > 0) {
        const item = pending.pop();
        if (item && item.children.length > 0) {
            ids.push(item.id);
            pending.push(...item.children);
        }
    }
    return ids;
}

export const useDocumentBookmarkSession = (options: IUseDocumentBookmarkSessionOptions) => {
    const items = shallowRef<IDocumentBookmarkTreeItem[]>([]);
    const isLoading = ref(false);
    const error = ref<string | null>(null);
    const displayMode = ref<TDocumentBookmarkDisplayMode>('current-expanded');
    const expandedIds = shallowRef<Set<string>>(new Set());
    let controller: AbortController | null = null;
    // The source whose outline settled (ready or empty). Reactivating the panel
    // keeps that outline instead of reloading it, so the tree neither flashes
    // the loading state nor loses its scroll position.
    let settledSource: IDocumentPageSource | null = null;

    const status = computed<TDocumentBookmarkStatus>(() => {
        if (isLoading.value) {
            return 'loading';
        }
        if (error.value !== null) {
            return 'error';
        }
        return items.value.length === 0 ? 'empty' : 'ready';
    });
    const activePath = computed(() => getDocumentBookmarkActivePath(items.value, options.currentPage.value));
    const activeId = computed(() => activePath.value.at(-1) ?? null);
    const activePathIds = computed(() => new Set(activePath.value));

    function cancel() {
        controller?.abort();
        controller = null;
        isLoading.value = false;
    }

    async function load() {
        const source = options.source.value;
        const provider = source?.outlineProvider;
        if (!source || !provider || !options.isActive.value || settledSource === source) {
            return;
        }

        cancel();
        const runController = new AbortController();
        controller = runController;
        isLoading.value = true;
        error.value = null;
        try {
            const outline = await provider.getOutline(runController.signal);
            // The outline belongs to the source it was read from, whichever loaded last.
            if (options.source.value === source && !runController.signal.aborted) {
                items.value = createDocumentBookmarkTree(outline);
                settledSource = source;
            }
        } catch (reason) {
            if (!runController.signal.aborted) {
                error.value = getErrorMessage(reason);
            }
        } finally {
            if (controller === runController) {
                controller = null;
                isLoading.value = false;
            }
        }
    }

    function setDisplayMode(mode: TDocumentBookmarkDisplayMode) {
        displayMode.value = mode;
        if (mode === 'top-level') {
            expandedIds.value = new Set();
        }
    }

    function toggleExpanded(id: string) {
        const next = toggleDocumentBookmarkExpansion(
            id,
            {
                displayMode: displayMode.value,
                expandedIds: expandedIds.value,
                activePathIds: activePathIds.value,
            },
            collectBranchIds(items.value),
        );
        displayMode.value = next.displayMode;
        expandedIds.value = next.expandedIds;
    }

    function getPageNumber(id: string) {
        return findDocumentBookmark(items.value, id)?.pageNumber ?? null;
    }

    // A retiring source takes its outline with it; the accepted one loads its own.
    watch(
        options.source,
        () => {
            cancel();
            settledSource = null;
            items.value = [];
            error.value = null;
            expandedIds.value = new Set();
            void load();
        },
        { flush: 'post' },
    );
    watch(
        options.isActive,
        (active) => {
            if (active) {
                void load();
            } else {
                cancel();
            }
        },
        { immediate: true },
    );
    onScopeDispose(cancel);

    return {
        activeId,
        activePathIds,
        displayMode,
        error,
        expandedIds,
        getPageNumber,
        isLoading,
        items,
        load,
        setDisplayMode,
        status,
        toggleExpanded,
    };
};
