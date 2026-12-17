<template>
    <DocumentThumbnailList
        ref="list"
        :source="source"
        :current-page="currentPage"
        :defer-slot-shape-sampling="deferSlotShapeSampling"
        :focus-page="rovingFocusPage"
        :is-active="isActive"
        :is-resizing="isResizing"
        :selected-pages="selectedPageLookup"
        :page-revision="pageRevision"
        item-tag="div"
        tabindex="-1"
        :aria-label="t('sidebar.pages')"
        class="pdf-thumbnails"
        :class="{
            'is-reorder-dragging': isDragging,
            'is-external-drag': isExternalDragOver,
        }"
        @go-to-page="(page, event) => handleThumbnailClick(event, page)"
        @mousedown="handleRowMouseDown"
        @contextmenu="handleRowContextMenu"
        @pointercancel="handleDragPointerCancel"
        @lostpointercapture="handleDragPointerCancel"
        @dragenter="handleExternalDragEnter"
        @dragover="handleExternalDragOver"
        @dragleave="handleExternalDragLeave"
        @drop="handleExternalDrop"
        @focusin="handleContainerFocusIn"
        @keydown="handleContainerKeyDown"
    >
        <template #overlay="{ pageNumber }">
            <span
                v-if="dropInsertIndex === pageNumber - 1"
                class="pdf-thumbnail-drop pdf-thumbnail-drop--before"
            />
            <span
                v-if="pageNumber === totalPages && dropInsertIndex === totalPages"
                class="pdf-thumbnail-drop pdf-thumbnail-drop--after"
            />
            <span
                v-if="isDragging && draggedPageSet.has(pageNumber)"
                class="pdf-thumbnail-dragged"
                hidden
            />
            <span
                role="gridcell"
                class="pdf-thumbnail-selection-cell"
            >
                <AppTooltip
                    :text="getThumbnailSelectionTooltip(pageNumber)"
                    :delay-duration="400"
                >
                    <button
                        type="button"
                        :aria-pressed="isSelected(pageNumber)"
                        :aria-label="getThumbnailSelectionLabel(pageNumber)"
                        class="pdf-thumbnail-selection-toggle"
                        :class="{ 'is-selected': isSelected(pageNumber) }"
                        @mousedown.stop
                        @click.stop="toggleSinglePageSelection(pageNumber)"
                    >
                        <AppIcon
                            v-if="isSelected(pageNumber)"
                            name="i-ph-check"
                            class="pdf-thumbnail-selection-icon"
                        />
                    </button>
                </AppTooltip>
            </span>
            <AppTooltip
                v-if="openingPage !== null && openingPage === pageNumber"
                :text="t('pageNumbering.openingPageBadge')"
                :delay-duration="400"
            >
                <span
                    class="pdf-thumbnail-opening-badge"
                    data-opening-page="true"
                    :aria-label="t('pageNumbering.openingPageBadge')"
                >
                    <AppIcon
                        name="i-ph-book-open"
                        class="pdf-thumbnail-opening-icon"
                    />
                </span>
            </AppTooltip>
        </template>
        <template #label="{ pageNumber }">{{ formatPageIndicatorWithOptions(pageNumber, pageLabels ?? null) }}</template>
    </DocumentThumbnailList>
</template>

<script setup lang="ts">
import { groupBy } from 'es-toolkit/array';
import { formatPageIndicatorWithOptions } from '@app/modules/document-viewer/public/pageLabels';
import DocumentThumbnailList from '@app/components/document-viewer/DocumentThumbnailList.vue';
import { usePageDragDrop } from '@app/modules/pdf-viewer/runtime/composables/pdf/usePageDragDrop';
import { usePdfThumbnailSelection } from '@app/modules/pdf-viewer/thumbnails/usePdfThumbnailSelection';
import {
    createEditedTextMarkupThumbnailVisualSignature,
    createHiddenAnnotationIdsSignature,
    getEditedTextMarkupThumbnailComments,
} from '@app/modules/pdf-viewer/thumbnails/pdfThumbnailTextMarkupVisuals';
import { pdfDocumentAnnotationsKey } from '@app/modules/pdf-viewer/runtime/sessions/createPdfDocumentAnnotations';
import { normalizePdfAnnotationId } from '@app/utils/pdfAnnotationRefs';
import type { IPdfThumbnailsEmits, IPdfThumbnailsProps } from '@app/modules/pdf-viewer/thumbnails/pdfThumbnailComponentContract';
import type { TPageMoveOperation, TPageSelection } from '@contracts/pageNumbers';

const {
    annotationComments = undefined,
    annotationSettings = undefined,
    currentPage,
    deferSlotShapeSampling = false,
    hiddenAnnotationIds = undefined,
    invalidationRequest = undefined,
    isActive = true,
    isResizing = false,
    openingPage = null,
    pageGeometry = undefined,
    pageLabels = undefined,
    selectedPages = undefined,
    selectedPageSelection = undefined,
    source,
    totalPages,
} = defineProps<IPdfThumbnailsProps>();
const emit = defineEmits<IPdfThumbnailsEmits>();
const { t } = useTypedI18n();
const hasPageSelectionModel = computed(() => selectedPageSelection !== undefined);
const list = useTemplateRef<InstanceType<typeof DocumentThumbnailList>>('list');
const containerRef = computed<HTMLElement | null>(() => list.value?.scrollRoot ?? null);

// A page re-renders when its key changes and keeps its thumbnail until the
// new one lands: edited markup and deleted annotations, the presented
// rotation, and page contents a page operation rewrote.
const pageEpochs = new Map<number, number>();
const pageEpochVersion = ref(0);
let pendingRewrittenPages: number[] = [];
const documentAnnotations = inject(pdfDocumentAnnotationsKey, null);
// Remember which page each annotation belonged to so deleting it only
// invalidates that page's thumbnail instead of every page in the rail.
const rememberedAnnotationPageById = new Map<string, number>();

function recordAnnotationPage(id: string | null | undefined, pageNumber: number) {
    if (!id || !Number.isInteger(pageNumber) || pageNumber < 1) {
        return;
    }
    rememberedAnnotationPageById.set(id, pageNumber);
    const normalized = normalizePdfAnnotationId(id);
    if (normalized) {
        rememberedAnnotationPageById.set(normalized, pageNumber);
    }
}

function recordCurrentAnnotationPages() {
    for (const comment of annotationComments ?? []) {
        const page = Math.floor(comment.pageNumber);
        recordAnnotationPage(comment.annotationId, page);
        recordAnnotationPage(comment.appAnnotationId, page);
        recordAnnotationPage(comment.id, page);
    }
    for (const entity of documentAnnotations?.entities.value ?? []) {
        const page = entity.pageIndex + 1;
        recordAnnotationPage(entity.identity.id, page);
        if (entity.identity.pdfRef) {
            recordAnnotationPage(entity.identity.pdfRef, page);
        }
    }
}

watch([() => annotationComments, () => documentAnnotations?.entities.value], recordCurrentAnnotationPages, {
    immediate: true,
    flush: 'sync',
});

const hiddenAnnotationSignatures = computed(() => {
    const entityPageById = new Map<string, number>();
    const recordLocalAnnotationPage = (id: string | null | undefined, pageNumber: number) => {
        if (!id || !Number.isInteger(pageNumber) || pageNumber < 1) {
            return;
        }
        entityPageById.set(id, pageNumber);
        const normalized = normalizePdfAnnotationId(id);
        if (normalized) {
            entityPageById.set(normalized, pageNumber);
        }
    };
    for (const comment of annotationComments ?? []) {
        const page = Math.floor(comment.pageNumber);
        recordLocalAnnotationPage(comment.annotationId, page);
        recordLocalAnnotationPage(comment.appAnnotationId, page);
        recordLocalAnnotationPage(comment.id, page);
    }
    for (const entity of documentAnnotations?.entities.value ?? []) {
        const page = entity.pageIndex + 1;
        recordLocalAnnotationPage(entity.identity.id, page);
        if (entity.identity.pdfRef) {
            recordLocalAnnotationPage(entity.identity.pdfRef, page);
        }
    }
    const globalHidden = new Set<string>();
    const byPage = new Map<number, Set<string>>();
    for (const id of hiddenAnnotationIds ?? []) {
        const normalized = normalizePdfAnnotationId(id);
        const page =
            entityPageById.get(id) ??
            (normalized ? entityPageById.get(normalized) : undefined) ??
            rememberedAnnotationPageById.get(id) ??
            (normalized ? rememberedAnnotationPageById.get(normalized) : undefined);
        if (page !== undefined) {
            let pageIds = byPage.get(page);
            if (!pageIds) {
                pageIds = new Set<string>();
                byPage.set(page, pageIds);
            }
            pageIds.add(id);
        } else {
            globalHidden.add(id);
        }
    }
    const fallbackSignature = createHiddenAnnotationIdsSignature(globalHidden);
    const perPage = new Map<number, string>();
    for (const [page, pageIds] of byPage) {
        const combined = globalHidden.size > 0 ? new Set([...globalHidden, ...pageIds]) : pageIds;
        perPage.set(page, createHiddenAnnotationIdsSignature(combined));
    }
    return {
        fallbackSignature,
        perPage,
    };
});
const editedMarkupsByPage = computed(() =>
    groupBy(getEditedTextMarkupThumbnailComments(annotationComments ?? []), (comment) => Math.floor(comment.pageNumber)),
);
const pageRevision = computed(() => {
    void pageEpochVersion.value;
    void pageGeometry?.version;
    const { fallbackSignature, perPage } = hiddenAnnotationSignatures.value;
    const markups = editedMarkupsByPage.value;
    const settings = annotationSettings;
    const metrics = pageGeometry?.metrics;
    return (page: number) =>
        [
            pageEpochs.get(page) ?? 0,
            metrics?.[page - 1]?.rotation ?? 0,
            perPage.get(page) ?? fallbackSignature,
            createEditedTextMarkupThumbnailVisualSignature(markups[page] ?? [], settings),
        ].join('\u0002');
});

function bumpPages(pages: readonly number[]) {
    for (const page of pages) {
        pageEpochs.set(page, (pageEpochs.get(page) ?? 0) + 1);
    }
    pageEpochVersion.value += 1;
}

// Rotation is part of the key already. Rewritten pages wait for the source
// of the revision that carries them; until then they keep their thumbnail.
watch(
    () => invalidationRequest?.id,
    () => {
        const request = invalidationRequest;
        if (!request?.pages.length || request.rotationOnly) {
            return;
        }
        if (request.expectedDocumentRevision) {
            pendingRewrittenPages.push(...request.pages);
        } else {
            bumpPages(request.pages);
        }
    },
    { flush: 'sync' },
);
watch(
    () => source,
    (nextSource, previousSource) => {
        if (nextSource?.documentRef !== previousSource?.documentRef) {
            rememberedAnnotationPageById.clear();
            recordCurrentAnnotationPages();
        }
        if (pendingRewrittenPages.length > 0) {
            bumpPages(pendingRewrittenPages);
            pendingRewrittenPages = [];
        }
    },
);

function resolveRowPage(target: EventTarget | null) {
    const page = Number((target as Element | null)?.closest?.<HTMLElement>('[data-thumbnail-page]')?.dataset.thumbnailPage);
    return Number.isInteger(page) && page >= 1 ? page : null;
}

const {
    isDragging,
    isExternalDragOver,
    draggedPages,
    dropInsertIndex,
    handleMouseDown: handleDragMouseDown,
    handlePointerCancel: handleDragPointerCancel,
    consumeClickSkip,
    handleDragEnter: handleExternalDragEnter,
    handleDragOver: handleExternalDragOver,
    handleDragLeave: handleExternalDragLeave,
    handleExternalDrop,
} = usePageDragDrop({
    containerRef,
    getDocumentSource: () => source,
    totalPages: computed(() => totalPages),
    selectedPages: computed(() => selectedPages ?? []),
    selectedPageSelection: computed(() => selectedPageSelection ?? null),
    usePageSelectionModel: hasPageSelectionModel,
    onReorder: (newOrder) => emit('reorder', newOrder),
    onMove: (move: TPageMoveOperation) => emit('move', move),
    scrollRailTo: (top) => list.value?.scrollToRequestedOffset(top),
    onExternalFileDrop: (afterPage, filePaths) =>
        emit('file-drop', {
            afterPage,
            filePaths,
        }),
});
const draggedPageSet = computed(() => new Set(draggedPages.value));

async function revealPage(page: number) {
    await list.value?.revealPage(page);
    await nextTick();
}

const {
    handleContainerFocusIn,
    handleContainerKeyDown,
    handleThumbnailClick,
    handleThumbnailContextMenu,
    isSelected,
    rovingFocusPage,
    toggleSinglePageSelection,
} = usePdfThumbnailSelection({
    consumeClickSkip,
    currentPage: computed(() => currentPage),
    focusPageElement: (page) =>
        containerRef.value?.querySelector<HTMLElement>(`[data-thumbnail-page="${String(page)}"]`)?.focus({ preventScroll: true }),
    isDragging,
    isExternalDragOver,
    markUserInteraction: () => {},
    onContextMenu: (payload) => emit('page-context-menu', payload),
    onGoToPage: (page) => emit('go-to-page', page, { navigationSource: 'thumbnail' }),
    onMove: (move: TPageMoveOperation) => emit('move', move),
    onReorder: (newOrder) => emit('reorder', newOrder),
    onSelectedPagesChange: (pages) => emit('update:selected-pages', pages),
    onPageSelectionChange: (selection: TPageSelection) => emit('update:selected-page-selection', selection),
    scrollPageIntoKeyboardView: revealPage,
    selectedPages: computed(() => selectedPages ?? []),
    selectedPageSelection: computed<TPageSelection | null>(() => selectedPageSelection ?? null),
    usePageSelectionModel: hasPageSelectionModel,
    totalPages: computed(() => totalPages),
});
const selectedPageLookup = { has: isSelected };

function handleRowMouseDown(event: MouseEvent) {
    const page = resolveRowPage(event.target);
    if (page !== null) {
        handleDragMouseDown(event, page);
    }
}

function handleRowContextMenu(event: MouseEvent) {
    const page = resolveRowPage(event.target);
    if (page !== null) {
        event.preventDefault();
        handleThumbnailContextMenu(event, page);
    }
}

function getThumbnailSelectionTooltip(page: number) {
    return isSelected(page) ? t('pageOps.deselectPageTooltip') : t('pageOps.selectPageTooltip');
}

function getThumbnailSelectionLabel(page: number) {
    return isSelected(page) ? t('pageOps.deselectPage', { page }) : t('pageOps.selectPage', { page });
}
</script>
<style scoped src="./PdfThumbnails.css"></style>
<style scoped>
.pdf-thumbnails :deep([data-document-thumbnail-item]:hover .pdf-thumbnail-selection-toggle) {
    opacity: 1;
}

.pdf-thumbnails :deep([data-document-thumbnail-item]:has(> .pdf-thumbnail-dragged)) {
    opacity: 0.35;
}

.pdf-thumbnails.is-reorder-dragging :deep([data-document-thumbnail-item]) {
    cursor: grabbing;
}

.pdf-thumbnails :deep([data-document-thumbnail-item]:focus) {
    outline: none;
}

.pdf-thumbnails :deep([data-document-thumbnail-item]:focus-visible) {
    box-shadow: inset 0 0 0 2px var(--app-toolbar-focus-ring);
}

@media (forced-colors: active) {
    .pdf-thumbnails :deep([data-document-thumbnail-item]:focus-visible) {
        outline: 2px solid Highlight;
        outline-offset: -2px;
    }
}
</style>
