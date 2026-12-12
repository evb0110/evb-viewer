<template>
    <PdfSidebar
        v-if="renderedSidebar === 'pdf'"
        :active-tab="sidebarTabs.effectiveTab.value"
        :available-tabs="sidebarTabs.availableTabs.value"
        v-model:search-query="search.searchQuery.value"
        :submitted-search-query="search.submittedSearchQuery.value"
        :search-options="search.searchOptions.value"
        :document-opening="documentOpening"
        :is-open="isOpen"
        :is-overlay="search.isSidebarOverlay.value"
        :is-active="isActive"
        :is-resizing="search.isPointerResizingSidebar.value"
        :pdf-document="view.pdfDocument.value"
        :page-source="view.documentPageSource.value"
        :page-geometry="thumbnailPageGeometry"
        :current-page="view.currentPage.value"
        :total-pages="view.totalPages.value"
        :page-labels="pageLabels"
        :page-label-ranges="pageLabelState.pageLabelRanges.value"
        :search-results="search.results.value"
        :current-result-index="search.currentResultIndex.value"
        :current-result-navigation-id="search.currentResultNavigationId.value"
        :is-searching="search.isSearching.value"
        :search-error="search.searchError.value"
        :search-focus-request="search.searchFocusRequest.value"
        :search-progress="search.searchProgress.value"
        :is-truncated="search.isTruncated.value"
        :min-query-length="search.minQueryLength"
        :width="search.sidebarContentWidth.value"
        :annotation-tool="annotationTool"
        :annotation-keep-active="annotations.annotationKeepActive.value"
        :annotation-settings="annotations.annotationSettings.value"
        :annotation-comments="annotations.annotationComments.value"
        :annotation-comments-status="annotations.annotationCommentsStatus.value"
        :annotation-inventory="annotations.annotationInventory.value"
        :selected-annotations="context.selectedAnnotations.value"
        :can-rotate-annotations="pdfViewer?.canRotateSelectedAnnotations"
        :bookmark-edit-mode="bookmarkState.bookmarkEditMode.value"
        :bookmark-items="bookmarkState.bookmarksResolved.value ? bookmarkState.bookmarkItems.value : undefined"
        :bookmarks-dirty="bookmarkState.bookmarksDirty.value"
        :is-page-operation-in-progress="pageOps.isPageOperationInProgress.value || view.isSelectionRevisionPending.value"
        :is-djvu-mode="file.isDjvuMode.value"
        :selected-thumbnail-pages="view.selectedThumbnailPages.value"
        :selected-page-selection="view.selectedPageSelection.value"
        :thumbnail-invalidation-request="view.thumbnailInvalidationRequest.value"
        :thumbnail-hidden-annotation-ids="annotations.thumbnailHiddenAnnotationIds.value"
        @update:active-tab="sidebarTabs.select"
        @search="searchWhenDocumentReady"
        @cancel-search="search.cancelSearch"
        @next="search.handleSearchNext"
        @previous="search.handleSearchPrevious"
        @update:search-options="search.searchOptions.value = $event"
        @go-to-page="navigation.handleGoToPage"
        @go-to-result="goToResult"
        @update:page-label-ranges="pageLabelState.handlePageLabelRangesUpdate"
        @update:annotation-tool="handleSidebarAnnotationToolChange"
        @update:annotation-keep-active="annotations.annotationKeepActive.value = $event"
        @annotation-setting="annotations.handleAnnotationSettingChange"
        @annotation-edit-text-box="editTextBox"
        @annotation-properties="handleAnnotationProperties"
        @update:selected-page-selection="view.setSelectedPageSelection"
        @annotation-focus-comment="annotationActions.handleAnnotationFocusComment"
        @annotation-open-note="annotationActions.handleOpenAnnotationNote"
        @annotation-delete-comment="handleDeleteAnnotationComment"
        @bookmarks-change="bookmarkState.handleBookmarksChange"
        @update:bookmark-edit-mode="bookmarkState.bookmarkEditMode.value = $event"
        @page-context-menu="handlePageContextMenu"
        @page-rotate-cw="pageOps.handlePageRotate($event, 90)"
        @page-rotate-ccw="pageOps.handlePageRotate($event, 270)"
        @page-extract="pageOps.pageOpsExtract($event)"
        @page-export="document.exportWorkflow.handleExportImages($event)"
        @page-delete="pageOps.pageOpsDelete($event, view.totalPages.value)"
        @page-reorder="handlePageReorder"
        @page-move="handlePageMove"
        @page-file-drop="pageOps.handlePageFileDrop"
    >
        <template #text>
            <WorkspaceTextReview :viewer-host="viewerHost" />
        </template>
    </PdfSidebar>
    <DocumentSourceSidebar
        v-else-if="renderedSidebar === 'source'"
        :active-tab="sidebarTabs.effectiveTab.value"
        :available-tabs="sidebarTabs.availableTabs.value"
        :document-opening="documentOpening"
        :is-active="isActive"
        :source="view.documentPageSource.value"
        :current-page="view.currentPage.value"
        :is-resizing="isSourceResizing"
        :search-session="context.sourceSearch"
        :search-focus-request="search.searchFocusRequest.value"
        @go-to-page="
            navigation.handleGoToPage($event, {
                navigationSource: sidebarTabs.effectiveTab.value === 'bookmarks' ? 'bookmark' : 'thumbnail',
            })
        "
        @update:active-tab="sidebarTabs.select"
    />
</template>

<script setup lang="ts">
import WorkspaceTextReview from '@app/modules/workspace-shell/components/WorkspaceTextReview.vue';
import { isAbortError } from '@contracts/isAbortError';
import { getFailureReceipt } from '@contracts/diagnostics/failureReceipt';
import { isFailurePresentation } from '@app/composables/useFailureToast';
import type { IAnnotationCommentSummary } from '@app/types/annotations';
import type { TPageMoveOperation } from '@contracts/pageNumbers';
import { PdfSidebar } from '@app/modules/pdf-viewer/public/component-exports/pdfSidebar';
import type { IPdfThumbnailPageGeometry } from '@app/modules/pdf-viewer/public';
import type { TDocumentPageLabelLookup } from '@app/modules/document-viewer/public';
import DocumentSourceSidebar from '@app/modules/workspace-shell/components/DocumentSourceSidebar.vue';
import { useScopedConditionWait } from '@app/modules/workspace-shell/composables/useScopedConditionWait';
import { useDocumentContext } from '@app/modules/workspace-shell/documentContext';
import { useDocumentViewContext } from '@app/modules/workspace-shell/documentViewContext';

const { documentOpening, isOpen, isActive, isSourceResizing, pageLabels } = defineProps<{
    viewerHost: HTMLElement | null;
    documentOpening: boolean;
    isOpen: boolean;
    isActive: boolean;
    isSourceResizing: boolean;
    pageLabels: TDocumentPageLabelLookup;
}>();

const document = useDocumentContext();
const context = useDocumentViewContext();
const {
    file,
    annotations,
    metadata: { pageLabelState, bookmarkState },
} = document;
const { view, renderedSidebar, sidebarTabs, search, navigation, pageOps, annotationActions, annotationTool, annotationToolState } = context;
const pdfViewer = computed(() => view.pdfViewerRef.value);
const thumbnailPageGeometry = computed<IPdfThumbnailPageGeometry | null>(() => {
    const viewer = pdfViewer.value;
    if (!viewer?.pageMetrics) {
        return null;
    }
    return {
        metrics: toRaw(viewer.pageMetrics),
        version: viewer.pageMetricsVersion ?? 0,
    };
});

function handleAnnotationProperties(
    payload: Parameters<NonNullable<NonNullable<typeof pdfViewer.value>['updateSelectedAnnotationProperties']>>[0],
) {
    if (document.isMutationLocked.value) {
        return;
    }
    pdfViewer.value?.updateSelectedAnnotationProperties?.(payload);
}

function handleDeleteAnnotationComment(comment: IAnnotationCommentSummary) {
    if (document.isMutationLocked.value) {
        return;
    }
    return annotationActions.handleDeleteAnnotationComment(comment);
}

async function handleSidebarAnnotationToolChange(tool: Parameters<typeof annotationToolState.handleAnnotationToolChange>[0]) {
    await annotationToolState.handleAnnotationToolChange(tool);
    if (search.isSidebarOverlay.value && tool !== 'none' && tool !== 'select' && annotationTool.value === tool) {
        view.showSidebar.value = false;
    }
}

async function editTextBox(comment: IAnnotationCommentSummary) {
    if (document.isMutationLocked.value || (await annotationToolState.handleAnnotationToolChange('select')) === false) {
        return;
    }
    if (search.isSidebarOverlay.value) {
        view.showSidebar.value = false;
    }
    try {
        await pdfViewer.value?.editAnnotationTextBox?.(comment);
    } catch (error) {
        if (isAbortError(error) || (isFailurePresentation(error) && getFailureReceipt(error))) {
            return;
        }
        throw error;
    }
}

function goToResult(index: number) {
    if (search.results.value[index]) {
        search.handleGoToResult(index);
    }
}

function handlePageContextMenu(payload: Parameters<typeof context.pageContextMenu.showPageContextMenu>[0]) {
    if (view.isSelectionRevisionPending.value) {
        return;
    }
    context.pageContextMenu.showPageContextMenu(payload);
}

function handlePageReorder(newOrder: number[]) {
    if (view.isSelectionRevisionPending.value) {
        return;
    }
    void pageOps.pageOpsReorder(newOrder);
}

function handlePageMove(move: TPageMoveOperation) {
    if (view.isSelectionRevisionPending.value) {
        return;
    }
    void pageOps.pageOpsMove(move);
}

const { isDisposed, waitForCondition } = useScopedConditionWait();
const searchDocumentReady = computed(() =>
    Boolean(file.workingCopyPath.value && view.pdfDocument.value && view.totalPages.value > 0 && !view.isLoading.value && !documentOpening),
);
let latestSearchRequest = 0;
let activeSearchWaitController: AbortController | null = null;
// A search typed while the document opens runs once it is searchable.
async function searchWhenDocumentReady() {
    activeSearchWaitController?.abort();
    const controller = new AbortController();
    activeSearchWaitController = controller;
    const request = ++latestSearchRequest;
    const identity = [file.workingCopyPath.value, file.documentRevisionToken.value];
    const query = search.searchQuery.value;
    const options = { ...search.searchOptions.value };
    try {
        if (!(await waitForCondition(() => searchDocumentReady.value, { signal: controller.signal }))) {
            return;
        }
    } finally {
        if (activeSearchWaitController === controller) {
            activeSearchWaitController = null;
        }
    }
    if (
        isDisposed() ||
        request !== latestSearchRequest ||
        identity[0] !== file.workingCopyPath.value ||
        identity[1] !== file.documentRevisionToken.value
    ) {
        return;
    }
    if (!search.searchQuery.value && query) {
        search.searchQuery.value = query;
        search.searchOptions.value = options;
    }
    await search.handleSearch();
}
</script>
