<template>
    <AppSidebarShell
        class="document-source-sidebar"
        data-testid="document-sidebar"
        :aria-label="t('documentSourceSidebar.navLabel')"
        :model-value="activeTab ?? ''"
        :tabs="availableShellTabs"
        :summary="activeTab === 'thumbnails' && source?.pageCount ? t('export.pageCount', source.pageCount) : undefined"
        @update:model-value="handleShellTabUpdate"
    >
        <DocumentSidebarPagesPanel
            v-if="source?.thumbnailProvider"
            v-show="activeTab === 'thumbnails'"
        >
            <DocumentThumbnailList
                inline-labels
                :source="source"
                :current-page="currentPage"
                :defer-slot-shape-sampling="documentOpening"
                :is-active="isActive && isOpen && activeTab === 'thumbnails'"
                :is-resizing="isResizing"
                :section-title="sectionTitle"
                @go-to-page="forwardThumbnailActivation"
                @contextmenu="handleThumbnailContextMenu"
            />
            <template #footer>
                <PdfSidebarPageNumbering
                    v-if="source.pageCount > 0"
                    :total-pages="source.pageCount"
                    :selected-page-selection="null"
                    is-djvu-mode
                />
            </template>
        </DocumentSidebarPagesPanel>

        <div
            v-show="activeTab === 'bookmarks'"
            class="document-source-sidebar__bookmarks"
        >
            <DocumentBookmarkToolbar
                v-if="isBookmarkToolbarVisible"
                :display-mode="bookmarkDisplayMode"
                @set-display-mode="setBookmarkDisplayMode"
            />
            <p
                v-if="outlineStatus === 'loading'"
                class="document-source-sidebar__status"
                >{{ t('documentSourceSidebar.loadingOutline') }}</p
            >
            <DocumentPanelEmptyState
                v-else-if="outlineStatus === 'error'"
                icon="i-ph-warning"
                :title="t('bookmarks.unavailable')"
                :description="outlineError ?? ''"
            />
            <DocumentPanelEmptyState
                v-else-if="outlineStatus === 'empty'"
                icon="i-ph-bookmark"
                :title="t('documentSourceSidebar.noOutline')"
            />
            <DocumentBookmarkTree
                v-else
                :items="outlineItems"
                :active-id="activeBookmarkId"
                :active-path-ids="activeBookmarkPathIds"
                :display-mode="bookmarkDisplayMode"
                :expanded-ids="expandedBookmarkIds"
                context-menu
                @click="closeBookmarkContextMenu"
                @activate="activateBookmark"
                @open-actions="openBookmarkContextMenu"
                @toggle-expand="toggleBookmarkExpanded"
            />
            <PdfOutlineContextMenu
                :visible="bookmarkContextMenu.visible"
                :x="bookmarkContextMenu.x"
                :y="bookmarkContextMenu.y"
                :bookmark="bookmarkContextMenu.itemId ? { id: bookmarkContextMenu.itemId } : null"
                disabled
            />
        </div>

        <DocumentSearchPanel
            v-show="activeTab === 'search'"
            :session="searchSession"
            :is-active="activeTab === 'search'"
            :focus-request="searchFocusRequest ?? 0"
        />
    </AppSidebarShell>
</template>

<script setup lang="ts">
import type { TPageSelection } from '@contracts/pageNumbers';
import type { IBookmarkMenuPayload } from '@app/types/pdfOutline';
import type { IDocumentPageSource } from '@app/modules/document-viewer/public/pageSource';
import type { IDocumentSearchSession } from '@app/modules/document-viewer/public/search';
import type { TDocumentSidebarTab } from '@app/modules/document-viewer/public/sidebar';
import { createDocumentSectionLookup, useDocumentBookmarkSession } from '@app/modules/document-viewer/public/bookmarks';
import { PdfOutlineContextMenu, PdfSidebarPageNumbering } from '@app/modules/pdf-viewer/public/component-exports/pdfSidebar';
import { usePositionedMenu } from '@app/composables/usePositionedMenu';
import AppSidebarShell from '@app/components/sidebar/AppSidebarShell.vue';
import DocumentPanelEmptyState from '@app/components/document-viewer/DocumentPanelEmptyState.vue';
import DocumentBookmarkToolbar from '@app/components/document-viewer/DocumentBookmarkToolbar.vue';
import DocumentBookmarkTree from '@app/components/document-viewer/DocumentBookmarkTree.vue';
import DocumentSearchPanel from '@app/components/document-viewer/DocumentSearchPanel.vue';
import DocumentThumbnailList from '@app/components/document-viewer/DocumentThumbnailList.vue';
import DocumentSidebarPagesPanel from '@app/components/document-viewer/DocumentSidebarPagesPanel.vue';

const { t } = useTypedI18n();
const { source, currentPage, documentOpening, isActive, isOpen, searchSession, isResizing, searchFocusRequest, activeTab, availableTabs } =
    defineProps<{
        source: IDocumentPageSource | null;
        currentPage: number;
        documentOpening?: boolean;
        isActive?: boolean;
        /** Whether the sidebar is shown; a closed rail renders no thumbnails. */
        isOpen?: boolean;
        searchSession: IDocumentSearchSession;
        isResizing?: boolean;
        searchFocusRequest?: number;
        /** The tab shown: the preference clamped to `availableTabs`, or none. */
        activeTab: TDocumentSidebarTab | null;
        availableTabs: readonly TDocumentSidebarTab[];
    }>();
const emit = defineEmits<{
    // Optional because bookmark rows navigate without a selection event; see
    // IDocumentThumbnailListEmits for what the thumbnail rail hands over.
    'go-to-page': [pageNumber: number, event?: MouseEvent];
    'update:activeTab': [value: TDocumentSidebarTab];
    'page-context-menu': [
        payload: {
            clientX: number;
            clientY: number;
            clickedPage: number;
            pages: number[];
            selection: TPageSelection;
        },
    ];
}>();

interface IBookmarkContextMenuState {
    visible: boolean;
    x: number;
    y: number;
    itemId: string | null;
}

function createInitialBookmarkContextMenuState(): IBookmarkContextMenuState {
    return {
        visible: false,
        x: 0,
        y: 0,
        itemId: null,
    };
}

const {
    menu: bookmarkContextMenu,
    showPositionedMenu,
    resetMenu: closeBookmarkContextMenu,
} = usePositionedMenu<IBookmarkContextMenuState>('.bookmarks-context-menu', createInitialBookmarkContextMenuState, {
    autoDismiss: {
        onOutsideClick: true,
        onResize: true,
        onScroll: true,
    },
});

const bookmarkSession = useDocumentBookmarkSession({
    source: computed(() => source),
    currentPage: computed(() => currentPage),
    isActive: computed(() => activeTab === 'bookmarks'),
});
const {
    activeId: activeBookmarkId,
    activePathIds: activeBookmarkPathIds,
    displayMode: bookmarkDisplayMode,
    error: outlineError,
    expandedIds: expandedBookmarkIds,
    getPageNumber: getBookmarkPageNumber,
    items: outlineItems,
    setDisplayMode: setBookmarkDisplayMode,
    status: outlineStatus,
    toggleExpanded: toggleBookmarkExpanded,
} = bookmarkSession;

const sectionTitle = computed(() =>
    createDocumentSectionLookup(
        outlineItems.value,
        (item) => item.pageNumber,
        (item) => item.children,
    ),
);

/** Display modes are meaningless until there is a settled outline to arrange. */
const isBookmarkToolbarVisible = computed(() => outlineStatus.value === 'ready' || outlineStatus.value === 'empty');

const availableShellTabs = computed(() =>
    availableTabs.map((tab) => ({
        value: tab,
        label: getTabLabel(tab),
        title: getTabLabel(tab),
        icon: {
            annotations: 'i-ph-chat',
            thumbnails: 'i-ph-file',
            bookmarks: 'i-ph-bookmark',
            search: 'i-ph-magnifying-glass',
        }[tab],
    })),
);

function getTabLabel(tab: TDocumentSidebarTab) {
    return t(`sidebar.${tab === 'thumbnails' ? 'pages' : tab}`);
}

function handleShellTabUpdate(value: string) {
    const tab = /^\d+$/u.test(value) ? availableTabs[Number(value)] : (value as TDocumentSidebarTab);
    if (!tab || !availableTabs.includes(tab)) {
        return;
    }
    emit('update:activeTab', tab);
}

/**
 * Thumbnail rows hand over the click they were activated with, so a consumer
 * can act on its modifier keys; bookmark rows navigate without one.
 */
function forwardThumbnailActivation(pageNumber: number, event: MouseEvent) {
    emit('go-to-page', pageNumber, event);
}

function handleThumbnailContextMenu(event: MouseEvent) {
    const page = Number(
        (event.target instanceof Element ? event.target : null)?.closest<HTMLElement>('[data-thumbnail-page]')?.dataset.thumbnailPage,
    );
    if (!Number.isSafeInteger(page) || page < 1) {
        return;
    }
    event.preventDefault();
    emit('page-context-menu', {
        clientX: event.clientX,
        clientY: event.clientY,
        clickedPage: page,
        pages: [page],
        selection: {
            kind: 'explicit',
            pageCount: source?.pageCount ?? page,
            pages: [page],
        },
    });
}

function openBookmarkContextMenu(payload: IBookmarkMenuPayload) {
    showPositionedMenu({
        x: payload.x,
        y: payload.y,
        fallbackWidth: 320,
        fallbackHeight: 380,
        buildState: (position) => ({
            visible: true,
            x: position.x,
            y: position.y,
            itemId: payload.id,
        }),
    });
}

function activateBookmark(id: string) {
    const pageNumber = getBookmarkPageNumber(id);
    if (pageNumber !== null) {
        emit('go-to-page', pageNumber);
    }
}
</script>

<style scoped>
.document-source-sidebar {
    width: 100%;
    height: 100%;
    min-width: 0;
}

.document-source-sidebar__bookmarks {
    display: flex;
    flex-direction: column;
    gap: var(--app-space-3xl);
    padding: var(--app-sidebar-content-padding);
    min-height: 0;
    height: 100%;
}

.document-source-sidebar__status {
    flex: 1;
    display: grid;
    place-items: center;
    margin: 0;
    color: var(--app-text-muted);
    font-size: var(--app-sidebar-caption-font-size);
}
</style>
