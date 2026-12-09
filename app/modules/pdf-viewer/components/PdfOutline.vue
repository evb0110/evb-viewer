<template>
    <div class="pdf-bookmarks flex flex-col gap-3">
        <DocumentBookmarkToolbar
            v-if="isBookmarkToolbarVisible"
            :display-mode="displayMode"
            :editable="bookmarkStatus !== 'unpersistable'"
            :is-edit-mode="isEditMode"
            :selected-delete-count="selectedBookmarkDeleteCount"
            @set-display-mode="setDisplayMode"
            @toggle-edit-mode="toggleEditMode"
            @add-root-bookmark="addRootBookmark"
            @remove-selected-bookmarks="removeBookmark()"
        />

        <template v-if="bookmarkStatus === 'loading'">
            <div
                v-if="isLoadingIndicatorVisible"
                class="pdf-bookmarks-loading"
            >
                <AppSpinner
                    size="md"
                    tone="muted"
                />
                <span>{{ t('bookmarks.loading') }}</span>
            </div>
        </template>

        <DocumentPanelEmptyState
            v-else-if="bookmarkStatus === 'error'"
            icon="i-ph-warning"
            :title="t('bookmarks.unavailable')"
        />

        <DocumentPanelEmptyState
            v-else-if="bookmarkStatus === 'empty'"
            icon="i-ph-book-open"
            :title="t('bookmarks.noBookmarks')"
        >
            <template
                v-if="isEditMode"
                #action
            >
                <UButton
                    type="button"
                    icon="i-ph-plus"
                    size="xs"
                    variant="soft"
                    color="neutral"
                    :label="t('bookmarks.addFirst')"
                    :aria-label="t('bookmarks.addFirst')"
                    @click="addRootBookmark"
                />
            </template>
        </DocumentPanelEmptyState>

        <div
            v-if="bookmarkStatus === 'unpersistable'"
            class="pdf-bookmarks-persistence-refusal"
            data-bookmark-persistence-refusal
            :data-bookmark-persistence-reason="outlinePersistenceRefusal?.reason"
            role="status"
        >
            {{ outlinePersistenceRefusalMessage }}
        </div>

        <!-- A loading outline shows no rows: they are not in their final layout yet. -->
        <DocumentBookmarkTree
            v-else-if="bookmarkStatus !== 'loading'"
            ref="bookmarkTreeRef"
            :class="{'pdf-bookmarks-tree': isEditMode}"
            :items="sharedBookmarkItems"
            :active-id="activeItemId"
            :display-mode="displayMode"
            :expanded-ids="expandedBookmarkIds"
            :active-path-ids="activePathBookmarkIds"
            :edit-mode="isEditMode"
            :editing-id="editing.editingItemId.value"
            :selected-ids="selection.selectedBookmarkIds.value"
            :dragging-ids="dragDrop.draggingBookmarkIds.value"
            :drop-target="dragDrop.bookmarkDropTarget.value"
            @click="closeBookmarkContextMenu"
            @activate="activateSharedBookmark"
            @toggle-expand="toggleExpanded"
            @open-actions="openBookmarkContextMenu"
            @save-edit="renameBookmark"
            @cancel-edit="cancelEditingBookmark"
            @drag-start="handleBookmarkDragStart"
            @drag-hover="handleBookmarkDragHover"
            @drop-bookmark="handleBookmarkDrop"
            @drag-end="handleBookmarkDragEnd"
        >
            <template
                v-if="isEditMode"
                #after
            >
                <div
                    class="pdf-bookmarks-drop-end"
                    :class="{'is-active': dragDrop.isRootAppendDropTarget.value}"
                    @dragover.prevent="handleTreeEndDragOver"
                    @drop.prevent="handleTreeEndDrop"
                />
            </template>
        </DocumentBookmarkTree>

        <PdfOutlineContextMenu
            :visible="bookmarkContextMenu.visible"
            :x="bookmarkContextMenu.x"
            :y="bookmarkContextMenu.y"
            :bookmark="selectedContextBookmark"
            :style-summary="contextStyleSummary"
            :remove-label="contextRemoveBookmarkLabel"
            @edit="startEditingBookmark"
            @add-sibling-above="addSiblingAbove"
            @add-sibling-below="addSiblingBelow"
            @add-child="addChildBookmark"
            @toggle-bold="toggleBookmarkBold"
            @toggle-italic="toggleBookmarkItalic"
            @set-color="setBookmarkColor"
            @remove="removeBookmark"
        />
    </div>
</template>

<script setup lang="ts">
import type {IPdfBookmarkEntry} from '@contracts/pdfBookmarkEntry';
import {useTimeoutFn} from '@vueuse/core';
import type {IPdfDocument} from '@app/types/pdfDocument';
import {BOOKMARK_INITIAL_SELECTION_BUDGET_MS, BOOKMARK_LOADING_INDICATOR_DELAY_MS} from '@app/constants/timeouts';

import type {IBookmarkItem, IBookmarkDropPayload, IBookmarkIdentityInput, TBookmarkDisplayMode} from '@app/types/pdfOutline';
import type {IPdfBookmarkChangePayload} from '@app/types/pdfUi';
import type {
    IDocumentBookmarkTreeItem,
    TDocumentBookmarkPersistenceRefusal,
    TDocumentBookmarkStatus,
} from '@app/modules/document-viewer/public';
import {toggleDocumentBookmarkExpansion} from '@app/modules/document-viewer/public';
import type {IScrollToPageOptions} from '@app/modules/pdf-viewer/runtime/composables/pdf/usePdfScroll';
import {isPdfDocumentOperational} from '@app/services/pdfjs/isPdfDocumentOperational';
import {
    buildOutlineFromBookmarkEntries,
    createBookmarkPageIndex,
    flattenBookmarks,
    type IBookmarkPageIndex,
    type IResolvedBookmarkPageTarget,
    resolveActiveBookmarkFromPageIndex,
    resolveBookmarkPageTargets,
    resolveMaxBookmarkDepth,
} from '@app/utils/pdfOutlineHelpers';
import {usePdfOutlineSelection} from '@app/modules/pdf-viewer/runtime/composables/pdf/usePdfOutlineSelection';
import {BrowserLogger} from '@app/utils/browserLogger';
import {usePdfOutlineDragDrop} from '@app/modules/pdf-viewer/runtime/composables/pdf/usePdfOutlineDragDrop';
import {usePdfOutlineEditing} from '@app/modules/pdf-viewer/runtime/composables/pdf/usePdfOutlineEditing';
import {usePdfOutlineContextMenu} from '@app/modules/pdf-viewer/runtime/composables/pdf/usePdfOutlineContextMenu';
import AppSpinner from '@app/components/AppSpinner.vue';
import PdfOutlineContextMenu from '@app/modules/pdf-viewer/components/PdfOutlineContextMenu.vue';
import DocumentPanelEmptyState from '@app/components/document-viewer/DocumentPanelEmptyState.vue';
import DocumentBookmarkToolbar from '@app/components/document-viewer/DocumentBookmarkToolbar.vue';
import DocumentBookmarkTree from '@app/components/document-viewer/DocumentBookmarkTree.vue';
import {
    navigateToBookmarkDestination,
    resolveBookmarkExternalAction,
} from '@app/modules/pdf-viewer/engine/pdf-outline-navigation/navigateToBookmarkDestination';
import {getShellCapability} from '@app/utils/getShellCapability';
import {createBookmarkIdentityFactory} from '@app/modules/pdf-viewer/engine/pdf-outline-identity/createBookmarkIdentityFactory';
import {areBookmarkEntriesEqual} from '@app/modules/pdf-viewer/engine/pdf-outline-tree/areBookmarkEntriesEqual';
import {requirePageIndex} from '@contracts/pageNumbers';
import {PDF_NATIVE_MUTATION_LIMITS} from '@contracts/nativePdfMutations';
import type {TDocumentRef} from '@contracts/documentRef';
import {getPageOpsCapability} from '@app/utils/platformDocuments';

interface IProps {
    pdfDocument: IPdfDocument | null;
    /** The bytes `pdfDocument` was opened from; the outline is read there. */
    documentRef?: TDocumentRef | null | undefined;
    currentPage: number;
    isEditMode: boolean;
    bookmarkItems?: IPdfBookmarkEntry[] | undefined;
    bookmarksDirty?: boolean | undefined;
}

const {pdfDocument, documentRef, currentPage, isEditMode: isEditModeProp, bookmarkItems, bookmarksDirty} = defineProps<IProps>();

const emit = defineEmits<{
    goToPage: [page: number, options?: IScrollToPageOptions];
    'bookmarks-change': [payload: IPdfBookmarkChangePayload];
    'update:isEditMode': [value: boolean];
}>();

function toggleEditMode() {
    isEditMode.value = !isEditMode.value;
}

const {t} = useTypedI18n();

const bookmarkTreeRef = useTemplateRef<InstanceType<typeof DocumentBookmarkTree>>('bookmarkTreeRef');
const bookmarks = ref<IBookmarkItem[]>([]);
const isLoading = ref(false);
const isLoadingIndicatorVisible = ref(false);
const outlineError = ref(false);
const activeItemId = ref<string | null>(null);
const displayMode = ref<TBookmarkDisplayMode>('current-expanded');
const expandedBookmarkIds = ref<Set<string>>(new Set());
const nativeBookmarkDepthLimit = PDF_NATIVE_MUTATION_LIMITS.bookmarkDepth;
const flatBookmarks = computed(() => flattenBookmarks(bookmarks.value));
const outlinePersistenceRefusal = computed<{
    count: number;
    limit: number;
    reason: TDocumentBookmarkPersistenceRefusal;
} | null>(() => {
    const count = flatBookmarks.value.length;
    if (resolveMaxBookmarkDepth(bookmarks.value) >= nativeBookmarkDepthLimit) {
        return {
            count,
            limit: nativeBookmarkDepthLimit,
            reason: 'depth',
        };
    }
    return null;
});
const outlinePersistenceBlocked = computed(() => outlinePersistenceRefusal.value !== null);
const outlinePersistenceRefusalMessage = computed(() => {
    const refusal = outlinePersistenceRefusal.value;
    if (!refusal) {
        return '';
    }
    return t('bookmarks.persistenceRefusalDepth', {
        count: refusal.count,
        limit: refusal.limit,
    });
});

const bookmarkStatus = computed<TDocumentBookmarkStatus>(() => {
    if (isLoading.value) {
        return 'loading';
    }
    if (outlineError.value) {
        return 'error';
    }
    if (outlinePersistenceBlocked.value) {
        return 'unpersistable';
    }
    return bookmarks.value.length === 0 ? 'empty' : 'ready';
});
const isBookmarkToolbarVisible = computed(
    () => bookmarkStatus.value === 'ready' || bookmarkStatus.value === 'empty' || bookmarkStatus.value === 'unpersistable',
);

watch(
    outlinePersistenceBlocked,
    (blocked) => {
        if (blocked && isEditModeProp) {
            emit('update:isEditMode', false);
        }
    },
    {flush: 'post'},
);

const isEditMode = computed({
    get: () => isEditModeProp && !outlinePersistenceBlocked.value,
    set: (value: boolean) => {
        if (value && outlinePersistenceBlocked.value) {
            BrowserLogger.warn('pdfOutline', 'Refused bookmark editing outside native persistence limits', {
                itemCount: flatBookmarks.value.length,
                maxDepth: nativeBookmarkDepthLimit,
                reason: outlinePersistenceRefusal.value?.reason,
            });
            emit('update:isEditMode', false);
            return;
        }
        emit('update:isEditMode', value);
    },
});

const currentPageRef = computed(() => currentPage);

const parentBookmarkIdMap = computed(() => {
    const map = new Map<string, string | null>();

    function visit(items: IBookmarkItem[], parentId: string | null) {
        for (const item of items) {
            map.set(item.id, parentId);
            visit(item.items, item.id);
        }
    }

    visit(bookmarks.value, null);
    return map;
});

const activePathBookmarkIds = computed(() => {
    const ids = new Set<string>();
    const map = parentBookmarkIdMap.value;
    let cursor = activeItemId.value;

    while (cursor) {
        ids.add(cursor);
        cursor = map.get(cursor) ?? null;
    }

    return ids;
});

/**
 * Bookmark ids are derived from each bookmark's content path, so an outline
 * rebuilt from the same entries reproduces the ids that selection, expansion,
 * row keys, and drag state are held under. A rebuild starts a fresh factory
 * because duplicate-sibling counters belong to one tree.
 */
function createBookmarkIdentity() {
    return createBookmarkIdentityFactory({untitledLabel: t('bookmarks.untitled')});
}

let bookmarkIdentity = createBookmarkIdentity();

const {start: startLoadingIndicatorDelay, stop: cancelLoadingIndicatorDelay} = useTimeoutFn(
    () => {
        if (isLoading.value) {
            isLoadingIndicatorVisible.value = true;
        }
    },
    BOOKMARK_LOADING_INDICATOR_DELAY_MS,
    {immediate: false},
);

function stopOutlineLoading() {
    cancelLoadingIndicatorDelay();
    isLoading.value = false;
    isLoadingIndicatorVisible.value = false;
}

function beginOutlineLoading() {
    cancelLoadingIndicatorDelay();
    isLoading.value = true;
    isLoadingIndicatorVisible.value = false;
    startLoadingIndicatorDelay();
}

function resetBookmarkIdentity() {
    bookmarkIdentity = createBookmarkIdentity();
}

function createBookmarkId(input: IBookmarkIdentityInput) {
    return bookmarkIdentity.createBookmarkId(input);
}

function createDraftBookmarkId() {
    return bookmarkIdentity.createDraftBookmarkId();
}

function isBookmarkGrowthRefused() {
    const refusal = outlinePersistenceRefusal.value;
    if (!refusal) {
        return false;
    }

    BrowserLogger.warn('pdfOutline', 'Refused bookmark mutation outside the native persistence limits', {
        itemCount: flatBookmarks.value.length,
        maxDepth: nativeBookmarkDepthLimit,
        reason: refusal.reason,
    });
    return true;
}

function resolveBookmarkTooltip(item: IBookmarkItem): string | null {
    if (item.dest || (typeof item.pageIndex === 'number' && Number.isFinite(item.pageIndex))) {
        return null;
    }
    const action = resolveBookmarkExternalAction(item.originalAction);
    if (!action) {
        return null;
    }
    if (action.kind === 'uri') {
        return action.url;
    }
    if (action.kind === 'gotor') {
        return action.target ? t('bookmarks.remoteDocumentTarget', {target: action.target}) : null;
    }
    return action.target ? t('bookmarks.launchTarget', {target: action.target}) : null;
}

const sharedBookmarkItems = computed<IDocumentBookmarkTreeItem[]>(() => {
    function mapItems(items: readonly IBookmarkItem[]): IDocumentBookmarkTreeItem[] {
        return items.map((item) => {
            const tooltip = resolveBookmarkTooltip(item);
            return {
                id: item.id,
                title: item.title,
                pageNumber: item.pageIndex === null ? null : item.pageIndex + 1,
                children: mapItems(item.items),
                bold: item.bold,
                italic: item.italic,
                color: item.color,
                ...(tooltip ? {tooltip} : {}),
            };
        });
    }

    return mapItems(bookmarks.value);
});

const bookmarkOrderIndexMap = computed(() => {
    const map = new Map<string, number>();
    for (const [index, item] of flatBookmarks.value.entries()) {
        map.set(item.id, index);
    }
    return map;
});

const selection = usePdfOutlineSelection(bookmarks, activeItemId, displayMode, expandedBookmarkIds, activePathBookmarkIds);

const contextMenuApi = usePdfOutlineContextMenu(bookmarks, isEditMode, () => {
    editing.cancelEditingBookmark();
    dragDrop.resetDragState();
});

const {bookmarkContextMenu, selectedContextBookmark, openBookmarkContextMenu, closeBookmarkContextMenu} = contextMenuApi;

const dragDrop = usePdfOutlineDragDrop(
    bookmarks,
    expandedBookmarkIds,
    isEditMode,
    selection.selectedBookmarkIds,
    parentBookmarkIdMap,
    bookmarkOrderIndexMap,
    selection.applySingleSelection,
    closeBookmarkContextMenu,
);

const editing = usePdfOutlineEditing(
    bookmarks,
    activeItemId,
    expandedBookmarkIds,
    displayMode,
    parentBookmarkIdMap,
    bookmarkOrderIndexMap,
    selection.selectedBookmarkIds,
    selection.selectionAnchorBookmarkId,
    dragDrop.draggingBookmarkIds,
    selection.applySingleSelection,
    closeBookmarkContextMenu,
    dragDrop.resetDragState,
    currentPageRef,
    emitBookmarksChange,
    createDraftBookmarkId,
);

function addRootBookmark() {
    if (isBookmarkGrowthRefused()) {
        return;
    }
    editing.addRootBookmark();
}

function renameBookmark(payload: {id: string; title: string}) {
    editing.renameBookmark(payload);
}

function cancelEditingBookmark() {
    editing.cancelEditingBookmark();
}

function handleBookmarkDragStart(payload: {id: string}) {
    dragDrop.handleBookmarkDragStart(payload);
}

function handleBookmarkDragHover(payload: IBookmarkDropPayload) {
    dragDrop.handleBookmarkDragHover(payload);
}

function handleBookmarkDragEnd() {
    dragDrop.handleBookmarkDragEnd();
}

function handleTreeEndDragOver() {
    dragDrop.handleTreeEndDragOver();
}

function startEditingBookmark(id: string) {
    editing.startEditingBookmark(id);
}

function addSiblingAbove(id: string) {
    if (isBookmarkGrowthRefused()) {
        return;
    }
    editing.addSiblingAbove(id);
}

function addSiblingBelow(id: string) {
    if (isBookmarkGrowthRefused()) {
        return;
    }
    editing.addSiblingBelow(id);
}

function addChildBookmark(id: string) {
    if (isBookmarkGrowthRefused()) {
        return;
    }
    let depth = 0;
    for (let parent = parentBookmarkIdMap.value.get(id); parent; parent = parentBookmarkIdMap.value.get(parent)) {
        depth += 1;
    }
    if (depth + 1 < nativeBookmarkDepthLimit) {
        editing.addChildBookmark(id);
    }
}

function toggleBookmarkBold(id: string) {
    editing.toggleBookmarkBold(id);
}

function toggleBookmarkItalic(id: string) {
    editing.toggleBookmarkItalic(id);
}

function setBookmarkColor(payload: {id: string; color: string | null}) {
    editing.setBookmarkColor(payload.id, payload.color);
}

async function removeBookmark(id?: string) {
    if (id) {
        activeItemId.value = id;
        editing.removeBookmark(id);
    } else {
        editing.removeSelectedBookmarks();
    }
    await nextTick();
    await bookmarkTreeRef.value?.focusActiveRow();
}

const selectedBookmarkDeleteCount = computed(() => editing.resolveRootBookmarkIds(selection.selectedBookmarkIds.value).length);

const contextStyleSummary = computed(() => editing.resolveBookmarkStyleSummary(selectedContextBookmark.value?.id ?? ''));

const contextRemoveBookmarkLabel = computed(() => {
    const contextBookmark = selectedContextBookmark.value;
    if (!contextBookmark) {
        return t('bookmarks.removeBookmark');
    }

    const count = editing.resolveBookmarkRemovalTargetIds(contextBookmark.id).length;
    if (count <= 1) {
        return t('bookmarks.removeBookmark');
    }

    return t('bookmarks.removeSelectedBookmarks', {count});
});

let outlineRunId = 0;
let outlinePageIndexRevision = 0;
let cachedOutlinePageIndex: {
    pdfDocument: IPdfDocument | null;
    items: readonly IBookmarkItem[];
    revision: number;
    index: IBookmarkPageIndex;
} | null = null;
const initialBookmarkEntries = shallowRef<IPdfBookmarkEntry[]>([]);
const bookmarkDestinationCache = new Map<string, unknown[] | null>();
const bookmarkPageRefCache = new Map<string, number | null>();
let activeItemResolution: AbortController | null = null;

function invalidateOutlinePageIndex() {
    outlinePageIndexRevision += 1;
    cachedOutlinePageIndex = null;
}

function cancelActiveItemResolution() {
    activeItemResolution?.abort();
    activeItemResolution = null;
}

function emitBookmarksChange() {
    cancelActiveItemResolution();
    invalidateOutlinePageIndex();
    const persisted = editing.mapBookmarksForPersistence(bookmarks.value);
    emit('bookmarks-change', {
        bookmarks: persisted,
        dirty: !areBookmarkEntriesEqual(persisted, initialBookmarkEntries.value),
        history: 'record',
    });
}

function setBookmarkBaseline() {
    const persisted = editing.mapBookmarksForPersistence(bookmarks.value);
    // The emitted payload belongs to the parent from here on, so the baseline
    // maps its own copy instead of aliasing what was handed out.
    syncBookmarkBaselineFromCurrentItems();
    emit('bookmarks-change', {
        bookmarks: persisted,
        dirty: false,
        history: 'reset',
    });
}

function applyResolvedActiveBookmark(active: IBookmarkItem | null) {
    activeItemId.value = active?.id ?? null;
    if (!isEditMode.value) {
        if (activeItemId.value) {
            selection.applySingleSelection(activeItemId.value);
        } else {
            selection.clearSelection();
        }
    }
}

async function updateActiveItemFromCurrentPage() {
    cancelActiveItemResolution();
    const targetPdfDocument = pdfDocument;
    const targetCurrentPage = currentPage;
    const items = flatBookmarks.value;
    const revision = outlinePageIndexRevision;
    if (
        cachedOutlinePageIndex &&
        cachedOutlinePageIndex.pdfDocument === targetPdfDocument &&
        cachedOutlinePageIndex.items === items &&
        cachedOutlinePageIndex.revision === revision
    ) {
        applyResolvedActiveBookmark(
            resolveActiveBookmarkFromPageIndex(cachedOutlinePageIndex.index, targetCurrentPage, activeItemId.value),
        );
        return;
    }

    const needsDestinationResolution =
        targetPdfDocument !== null && items.some((item) => (item.pageIndex === null || item.pageIndex === undefined) && Boolean(item.dest));
    if (!needsDestinationResolution) {
        const index = createBookmarkPageIndex(items);
        cachedOutlinePageIndex = {
            pdfDocument: targetPdfDocument,
            items,
            revision,
            index,
        };
        applyResolvedActiveBookmark(resolveActiveBookmarkFromPageIndex(index, targetCurrentPage, activeItemId.value));
        return;
    }

    const controller = new AbortController();
    activeItemResolution = controller;
    let targets: Map<IBookmarkItem, IResolvedBookmarkPageTarget | null> | null;
    try {
        targets = await resolveBookmarkPageTargets(
            targetPdfDocument,
            items,
            bookmarkDestinationCache,
            bookmarkPageRefCache,
            controller.signal,
        );
        if (!targets) {
            return;
        }
    } catch (error) {
        if (controller.signal.aborted) {
            return;
        }
        throw error;
    }
    if (!targets) {
        return;
    }
    if (
        controller.signal.aborted ||
        currentPage !== targetCurrentPage ||
        pdfDocument !== targetPdfDocument ||
        flatBookmarks.value !== items ||
        outlinePageIndexRevision !== revision
    ) {
        return;
    }
    activeItemResolution = null;
    // The vertical anchor is saved with the page; without it an unrelated edit
    // would rewrite the bookmark to the top of its page.
    for (const [item, target] of targets) {
        if (!target) {
            continue;
        }
        item.pageIndex ??= requirePageIndex(target.pageIndex);
        item.pageYRatio ??= target.pageYRatio;
    }
    const index = createBookmarkPageIndex(items, (item) => targets.get(item)?.pageIndex ?? null);
    cachedOutlinePageIndex = {
        pdfDocument: targetPdfDocument,
        items,
        revision,
        index,
    };
    applyResolvedActiveBookmark(resolveActiveBookmarkFromPageIndex(index, targetCurrentPage, activeItemId.value));
}

// The document's bookmarks, once it has them for the bytes in hand, outrank
// this panel's read of its own outline, which may hold older bytes.
function getPendingBookmarkEntries() {
    return bookmarkItems ?? null;
}

function syncBookmarkBaselineFromCurrentItems() {
    initialBookmarkEntries.value = editing.mapBookmarksForPersistence(bookmarks.value);
}

function applyPendingBookmarkItems(entries: IPdfBookmarkEntry[], options: {syncBaseline?: boolean} = {}) {
    outlineError.value = false;
    if (areBookmarkEntriesEqual(entries, editing.mapBookmarksForPersistence(bookmarks.value))) {
        if (options.syncBaseline) {
            syncBookmarkBaselineFromCurrentItems();
        }
        return;
    }

    resetBookmarkIdentity();
    invalidateOutlinePageIndex();
    bookmarks.value = buildOutlineFromBookmarkEntries(entries, createBookmarkId);
    closeBookmarkContextMenu();
    editing.cancelEditingBookmark();
    dragDrop.resetDragState();
    selection.clearSelection();
    expandedBookmarkIds.value = new Set();
    activeItemId.value = null;
    void updateActiveItemFromCurrentPage();
    if (options.syncBaseline) {
        syncBookmarkBaselineFromCurrentItems();
    }
}

function applyDocumentBookmarkItems() {
    const pendingBookmarkEntries = getPendingBookmarkEntries();
    if (!pendingBookmarkEntries) {
        return false;
    }

    stopOutlineLoading();
    applyPendingBookmarkItems(pendingBookmarkEntries, {syncBaseline: !bookmarksDirty});
    return true;
}

function resetOutlineInteractionState() {
    cancelActiveItemResolution();
    closeBookmarkContextMenu();
    editing.cancelEditingBookmark();
    dragDrop.resetDragState();
    selection.clearSelection();
    expandedBookmarkIds.value = new Set();
}

function clearLoadedOutline() {
    if (applyDocumentBookmarkItems()) {
        return;
    }

    stopOutlineLoading();
    invalidateOutlinePageIndex();
    outlineError.value = false;
    bookmarks.value = [];
    activeItemId.value = null;
    selection.clearSelection();
    setBookmarkBaseline();
}

function isStaleOutlineRun(runId: number, expectedPdfDocument: IPdfDocument) {
    return runId !== outlineRunId || pdfDocument !== expectedPdfDocument || !isPdfDocumentOperational(expectedPdfDocument);
}

// The native catalog reader owns the outline: it keeps a source name as the
// target and an action other than GoTo as it is, so Save writes an untouched
// entry back unchanged after other entries are edited.
async function resolveBookmarksFromDocument(documentRef: TDocumentRef) {
    const entries = await getPageOpsCapability().readOutline(documentRef);
    resetBookmarkIdentity();
    return buildOutlineFromBookmarkEntries(entries, createBookmarkId);
}

async function applyLoadedBookmarks(resolved: IBookmarkItem[]) {
    if (applyDocumentBookmarkItems()) {
        return;
    }

    outlineError.value = false;
    invalidateOutlinePageIndex();
    bookmarks.value = resolved;
    activeItemId.value = null;
    const initialSelection = updateActiveItemFromCurrentPage().catch((error: unknown) => {
        // Passive selection is a convenience; its failure must not hide the outline.
        BrowserLogger.debug('pdfOutline', 'Initial bookmark selection failed', error);
    });
    setBookmarkBaseline();
    let budgetTimer: ReturnType<typeof setTimeout> | null = null;
    await Promise.race([
        initialSelection,
        new Promise<void>((resolve) => {
            budgetTimer = setTimeout(resolve, BOOKMARK_INITIAL_SELECTION_BUDGET_MS);
        }),
    ]);
    if (budgetTimer !== null) {
        clearTimeout(budgetTimer);
    }
}

function handleOutlineLoadError(error: unknown, runId: number, pdfDocument: IPdfDocument) {
    if (isStaleOutlineRun(runId, pdfDocument)) {
        return;
    }

    if (applyDocumentBookmarkItems()) {
        return;
    }

    BrowserLogger.error('pdfOutline', 'Failed to load bookmarks', error, {code: 'RENDERER_PDF_OUTLINE_LOAD_FAILED'});
    outlineError.value = true;
    bookmarks.value = [];
    activeItemId.value = null;
    selection.clearSelection();
}

function finishOutlineLoading(runId: number) {
    if (runId === outlineRunId) {
        stopOutlineLoading();
    }
}

async function loadUsableOutline(pdfDocument: IPdfDocument, documentRef: TDocumentRef, runId: number) {
    beginOutlineLoading();
    outlineError.value = false;
    try {
        const resolved = await resolveBookmarksFromDocument(documentRef);
        if (!isStaleOutlineRun(runId, pdfDocument)) {
            // Rows stay behind the loading state until the passive selection
            // for the current page is known. In the current-expanded mode that
            // selection expands its section; publishing the rows first moved
            // them under the reader's first click.
            await applyLoadedBookmarks(resolved);
        }
    } catch (error) {
        handleOutlineLoadError(error, runId, pdfDocument);
    } finally {
        finishOutlineLoading(runId);
    }
}

async function loadOutline() {
    bookmarkDestinationCache.clear();
    bookmarkPageRefCache.clear();
    invalidateOutlinePageIndex();
    const targetPdfDocument = pdfDocument;
    const targetDocumentRef = documentRef;
    outlineRunId += 1;
    const runId = outlineRunId;
    resetOutlineInteractionState();

    if (applyDocumentBookmarkItems()) {
        return;
    }

    if (!targetPdfDocument || !targetDocumentRef || !isPdfDocumentOperational(targetPdfDocument)) {
        clearLoadedOutline();
        return;
    }

    await loadUsableOutline(targetPdfDocument, targetDocumentRef, runId);
}

function setDisplayMode(mode: TBookmarkDisplayMode) {
    displayMode.value = mode;

    if (mode === 'top-level') {
        expandedBookmarkIds.value = new Set();
    }
}

function isBookmarkUserActivationEvent(event?: MouseEvent | KeyboardEvent) {
    if (event instanceof MouseEvent) {
        return event.type === 'click' && event.button === 0;
    }
    if (event instanceof KeyboardEvent) {
        return event.key === 'Enter' || event.key === ' ' || event.key === 'Spacebar';
    }
    return false;
}

function openBookmarkExternalUrl(url: string) {
    void getShellCapability()
        .openExternal(url)
        .catch((error: unknown) => {
            BrowserLogger.warn('pdfOutline', 'Failed to open bookmark link', {url, error});
        });
}

function activateSharedBookmark(id: string, event?: MouseEvent | KeyboardEvent) {
    const item = flatBookmarks.value.find((candidate) => candidate.id === id);
    if (!item) {
        return;
    }
    const multiSelect = event instanceof MouseEvent && (event.metaKey || event.ctrlKey);
    const rangeSelect = event instanceof MouseEvent && event.shiftKey;
    cancelActiveItemResolution();
    activeItemId.value = id;
    if (isEditMode.value) {
        if (rangeSelect) {
            selection.applyRangeSelection(id);
        } else if (multiSelect) {
            const nextSelection = new Set(selection.selectedBookmarkIds.value);
            if (nextSelection.has(id)) {
                nextSelection.delete(id);
            } else {
                nextSelection.add(id);
            }
            selection.selectedBookmarkIds.value = nextSelection;
            selection.selectionAnchorBookmarkId.value = id;
        } else {
            selection.applySingleSelection(id);
        }
    } else {
        selection.applySingleSelection(id);
    }

    closeBookmarkContextMenu();
    if (isEditMode.value && (multiSelect || rangeSelect)) {
        return;
    }
    void navigateToBookmarkDestination({
        item,
        emitGoToPage: (page, options) => emit('goToPage', page, options),
        isUserActivation: !isEditMode.value && isBookmarkUserActivationEvent(event),
        openExternalUrl: openBookmarkExternalUrl,
    });
}

function toggleExpanded(id: string) {
    const next = toggleDocumentBookmarkExpansion(
        id,
        {
            displayMode: displayMode.value,
            expandedIds: expandedBookmarkIds.value,
            activePathIds: activePathBookmarkIds.value,
        },
        flatBookmarks.value.filter((item) => item.items.length > 0).map((item) => item.id),
    );
    displayMode.value = next.displayMode;
    expandedBookmarkIds.value = next.expandedIds;
}

function handleBookmarkDrop(payload: IBookmarkDropPayload) {
    dragDrop.handleBookmarkDrop(payload, activeItemId, emitBookmarksChange);
}

function handleTreeEndDrop() {
    dragDrop.handleTreeEndDrop(activeItemId, emitBookmarksChange);
}

watch([() => pdfDocument, () => documentRef], () => loadOutline(), {immediate: true});

watch(
    [() => bookmarksDirty, () => bookmarkItems],
    ([isDirty, externalItems]) => {
        if (externalItems) {
            applyPendingBookmarkItems(externalItems, {syncBaseline: !isDirty});
        }
    },
    {immediate: true},
);

watch(
    () => currentPage,
    () => updateActiveItemFromCurrentPage(),
);

watch(
    () => isEditMode.value,
    (value) => {
        if (!value) {
            editing.cancelEditingBookmark();
            closeBookmarkContextMenu();
            dragDrop.resetDragState();
            if (activeItemId.value) {
                selection.applySingleSelection(activeItemId.value);
            } else {
                selection.clearSelection();
            }
        }
    },
);

onBeforeUnmount(() => {
    cancelActiveItemResolution();
    outlineRunId += 1;
});
</script>

<style scoped>
.pdf-bookmarks {
    height: 100%;
    min-height: 0;
    padding: var(--app-sidebar-content-padding);
}

.pdf-bookmarks-loading {
    display: flex;
    flex-direction: column;
    align-items: center;
    justify-content: center;
    gap: var(--app-space-3xl);
    padding: var(--app-space-16xl);
    color: var(--ui-text-muted);
    text-align: center;
}

.pdf-bookmarks-persistence-refusal {
    color: var(--ui-text-muted);
    font-size: var(--app-sidebar-caption-font-size);
    line-height: 1.3;
    padding: 0 var(--app-space-3xl);
}

.pdf-bookmarks-drop-end {
    height: var(--app-outline-loading-icon-height);
    margin-top: var(--app-space-3xs);
    border-radius: var(--app-radius-md);
}

.pdf-bookmarks-drop-end.is-active {
    background: color-mix(in srgb, var(--ui-primary) 12%, transparent 88%);
    box-shadow: inset 0 -2px 0 color-mix(in srgb, var(--ui-primary) 72%, transparent 28%);
}
</style>
