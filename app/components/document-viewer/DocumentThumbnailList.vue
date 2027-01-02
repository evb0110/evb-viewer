<template>
    <DocumentThumbnailRail
        :set-root="setScrollRoot"
        :scroll-suppressed="userScrollSuppressed"
        :role="selectedPages !== undefined ? 'grid' : undefined"
        :aria-multiselectable="selectedPages !== undefined ? true : undefined"
        :aria-rowcount="selectedPages !== undefined ? source?.pageCount : undefined"
        class="document-thumbnail-list"
        :class="{ 'document-thumbnail-list--inline': inlineLabels }"
        data-testid="document-thumbnail-list"
        @scroll.passive="handleScroll"
        @wheel="handleWheel"
        @pointerdown="handlePointerDown"
        @touchstart.passive="handleTouchStart"
        @keydown="handleKeyDown"
    >
        <div
            class="document-thumbnail-list__content"
            :data-thumbnail-scroll-segment="activeScrollSegmentIndex"
            :style="{
                height: contentHeight,
                '--document-thumbnail-preview-width': inlineLabels ? `${cssWidth}px` : undefined,
                ...slotPatternStyle,
            }"
        >
            <span
                v-if="slotPatternStyle"
                class="document-thumbnail-list__slots"
                aria-hidden="true"
            />
            <span
                v-for="row in mountedRows"
                :key="row.pageNumber"
                class="document-thumbnail-list__underlay"
                :style="row.placementStyle"
                aria-hidden="true"
            />
            <DocumentThumbnailItem
                v-for="row in mountedRows"
                :key="row.pageNumber"
                class="document-thumbnail-list__item"
                :class="{ 'is-inline': inlineLabels }"
                :current="row.current"
                :aria-disabled="disabled || undefined"
                :selected="row.selected"
                :tag="itemTag"
                :role="row.role"
                :aria-selected="row.ariaSelected"
                :aria-rowindex="row.selected !== undefined ? row.pageNumber : undefined"
                :tabindex="row.tabindex"
                :aspect-ratio="row.aspectRatio"
                :style="row.placementStyle"
                :aria-label="row.ariaLabel"
                :aria-description="row.description"
                :data-thumbnail-page="row.pageNumber"
                :data-thumbnail-render-error="row.renderErrorAttr"
                :data-thumbnail-request-width="row.requestWidthAttr"
                :disabled="disabled"
                @click="handleItemClick(row.pageNumber, $event)"
            >
                <template #overlay>
                    <slot
                        name="overlay"
                        :page-number="row.pageNumber"
                    />
                </template>
                <img
                    v-if="row.imageSrc !== undefined"
                    class="document-thumbnail-list__image"
                    :src="row.imageSrc"
                    :style="row.surfaceStyle"
                    alt=""
                    draggable="false"
                />
                <span
                    v-else-if="row.hasCanvasSurface"
                    :ref="(element) => setCanvasHost(row.pageNumber, element)"
                    class="document-thumbnail-list__canvas-host"
                    :style="row.surfaceStyle"
                />
                <span
                    v-else
                    class="document-thumbnail-list__placeholder"
                />
                <template #label>
                    <slot
                        name="label"
                        :page-number="row.pageNumber"
                    >
                        <template v-if="inlineLabels">
                            <span class="document-thumbnail-list__number">
                                <span class="document-thumbnail-list__page-prefix">{{ t('annotations.page') }}</span> {{ row.displayPage }}
                            </span>
                            <span
                                v-if="row.label"
                                class="document-thumbnail-list__detail"
                                :title="row.label"
                                >{{ row.label }}</span
                            >
                            <span
                                v-if="row.section"
                                class="document-thumbnail-list__detail"
                                :title="row.section"
                                dir="auto"
                                >{{ row.section }}</span
                            >
                        </template>
                        <template v-else>{{ row.pageNumber }}</template>
                    </slot>
                    <span
                        v-if="row.showsRenderError"
                        class="document-thumbnail-list__error"
                        aria-hidden="true"
                    >
                        <AppIcon name="i-ph-warning-circle" />
                        <span class="app-visually-hidden document-thumbnail-list__error-text">{{ t('common.pageRenderFailed') }}</span>
                    </span>
                </template>
            </DocumentThumbnailItem>
        </div>
    </DocumentThumbnailRail>
</template>

<script setup lang="ts">
import type { ComponentPublicInstance } from 'vue';
import type { IDocumentThumbnailListEmits } from '@app/modules/document-viewer/public';
import type { IDocumentPageSource } from '@app/modules/document-viewer/public/pageSource';
import { getVisiblePageLabel, type TDocumentPageLabelLookup } from '@app/modules/document-viewer/public/pageLabels';
import { useDocumentThumbnailController } from '@app/modules/document-viewer/public/thumbnails';
import DocumentThumbnailItem from '@app/components/document-viewer/DocumentThumbnailItem.vue';
import DocumentThumbnailRail from '@app/components/document-viewer/DocumentThumbnailRail.vue';

const {
    source,
    currentPage,
    inlineLabels = false,
    pageLabels = undefined,
    sectionTitle = undefined,
    deferSlotShapeSampling,
    isActive,
    isResizing,
    itemMetricsKey,
    itemTag,
    selectedPages,
    focusPage,
    pageRevision,
    documentPage,
    disabled,
} = defineProps<{
    source: IDocumentPageSource | null;
    currentPage: number;
    /** Reader rows display metadata beside a preview. Cleanup keeps a full-width preview. */
    inlineLabels?: boolean;
    pageLabels?: TDocumentPageLabelLookup | undefined;
    sectionTitle?: ((page: number) => string | undefined) | undefined;
    deferSlotShapeSampling?: boolean;
    isActive?: boolean;
    isResizing?: boolean;
    itemMetricsKey?: unknown;
    itemTag?: 'button' | 'div';
    selectedPages?: Pick<ReadonlySet<number>, 'has'>;
    /** The row that holds the tab stop; the current page by default. */
    focusPage?: number | null;
    pageRevision?: (pageNumber: number) => string;
    /** The document page a row names, when rows are not in page order. */
    documentPage?: (pageNumber: number) => number;
    disabled?: boolean;
}>();
const labelPage = (pageNumber: number) => documentPage?.(pageNumber) ?? pageNumber;
const emit = defineEmits<IDocumentThumbnailListEmits>();
const { t } = useTypedI18n();
const scrollRoot = shallowRef<HTMLElement | null>(null);
function setScrollRoot(element: HTMLElement | null) {
    scrollRoot.value = element;
}
const {
    activeScrollSegmentIndex = ref(0),
    contentHeight,
    cssWidth,
    handleKeyDown = () => {},
    handlePointerDown,
    handleScroll,
    handleTouchStart = () => {},
    handleWheel,
    slotPatternStyle,
    userScrollSuppressed,
    outputScale,
    renderErrors,
    retryRender,
    revealPage,
    scrollToRequestedOffset,
    states,
    virtualItems,
} = useDocumentThumbnailController({
    currentPage: toRef(() => currentPage),
    inlineLabels,
    deferSlotShapeSampling: computed(() => Boolean(deferSlotShapeSampling)),
    isActive: computed(() => isActive),
    isResizing: computed(() => isResizing),
    itemMetricsKey: toRef(() => itemMetricsKey),
    pageRevision: toRef(() => pageRevision),
    scrollRoot,
    source: toRef(() => source),
});
// One tab stop among the mounted rows, so the rail stays reachable by Tab
// after the focused row scrolls out of the virtual window.
const resolvedVirtualItems = computed(() => unref(virtualItems) ?? []);
const tabStopPage = computed(() => {
    const items = resolvedVirtualItems.value;
    const first = items[0]?.pageNumber ?? 0;
    const last = items.at(-1)?.pageNumber ?? 0;
    return Math.min(Math.max(focusPage ?? currentPage, first), last);
});
defineExpose({
    retryRender,
    revealPage,
    scrollRoot,
    scrollToRequestedOffset,
});

// Keep any committed raster visible while a wider replacement renders so
// widening never flashes placeholders; cap only genuinely provider-capped
// small source images at their native density.
const mountedRows = computed(() => {
    const items = resolvedVirtualItems.value;
    if (!items.length) {
        return [];
    }
    const hasSelection = selectedPages !== undefined;
    const stopPage = itemTag === 'div' ? tabStopPage.value : 0;
    const scale = unref(outputScale) ?? 1;
    return items.map((item) => {
        const { pageNumber } = item;
        const committedState = states.get(pageNumber);
        const surface = committedState?.surface;
        // A committed surface wins over a render error everywhere in the row: the
        // failure semantics belong to a row that has nothing to show, so a page still
        // holding an older thumbnail keeps its plain name and no failure marker.
        const showsRenderError = renderErrors.has(pageNumber) && !surface;
        const selected = hasSelection ? selectedPages!.has(pageNumber) : undefined;
        const displayPage = labelPage(pageNumber);
        const logical = getVisiblePageLabel(displayPage, pageLabels ?? null);
        const label = logical && logical !== String(displayPage) ? t('sidebar.pageLabel', { label: logical }) : undefined;
        const section = sectionTitle?.(displayPage);
        let surfaceStyle: Record<string, string> | undefined;
        if (committedState && committedState.widthPx > 0 && committedState.heightPx > 0) {
            const slotRatio = Number(item.aspectRatio);
            const surfaceRatio = committedState.widthPx / committedState.heightPx;
            const widthBound = !Number.isFinite(slotRatio) || slotRatio <= 0 || surfaceRatio >= slotRatio;
            const isProviderCapped = committedState.widthPx < committedState.requestWidthPx - 1;
            surfaceStyle = {
                aspectRatio: `${String(committedState.widthPx)} / ${String(committedState.heightPx)}`,
                width: widthBound ? '100%' : 'auto',
                height: widthBound ? 'auto' : '100%',
                maxWidth: isProviderCapped ? `min(100%, ${String(committedState.widthPx / scale)}px)` : '100%',
                maxHeight: isProviderCapped ? `min(100%, ${String(committedState.heightPx / scale)}px)` : '100%',
            };
        }
        return {
            pageNumber,
            displayPage,
            label,
            section,
            description: label && section ? `${label}, ${section}` : (label ?? section),
            aspectRatio: item.aspectRatio,
            placementStyle: {
                height: `${String(item.height)}px`,
                transform: `translateY(${String(item.top)}px)`,
            },
            current: pageNumber === currentPage,
            selected,
            role: hasSelection ? 'row' : undefined,
            ariaSelected: selected,
            tabindex: itemTag === 'div' ? (disabled ? -1 : pageNumber === stopPage ? 0 : -1) : undefined,
            ariaLabel: showsRenderError
                ? t('documentSourceSidebar.goToPageRenderFailed', { page: displayPage })
                : t('documentSourceSidebar.goToPage', { page: displayPage }),
            showsRenderError,
            renderErrorAttr: showsRenderError ? '' : undefined,
            requestWidthAttr: committedState?.widthPx ?? '',
            imageSrc: typeof surface === 'string' ? surface : undefined,
            hasCanvasSurface: Boolean(surface && typeof surface !== 'string'),
            surfaceStyle,
        };
    });
});

function setCanvasHost(pageNumber: number, value: Element | ComponentPublicInstance | null) {
    const host = value instanceof HTMLElement ? value : value && '$el' in value && value.$el instanceof HTMLElement ? value.$el : null;
    if (!host) {
        return;
    }
    const surface = states.get(pageNumber)?.surface;
    if (surface && typeof surface !== 'string' && host.firstChild !== surface) {
        host.replaceChildren(surface);
    }
}

function handleItemClick(pageNumber: number, event: MouseEvent) {
    if (disabled) {
        return;
    }
    // Activating a row that failed to render also asks for it again; the call is
    // a no-op for every other row.
    retryRender(pageNumber);
    emit('go-to-page', pageNumber, event);
}
</script>

<style scoped>
.document-thumbnail-list__page-prefix,
.document-thumbnail-list__detail {
    display: block;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
}

.document-thumbnail-list__number {
    display: flex;
    gap: var(--app-space-sm);
    font-size: var(--app-text-size-body);
    font-weight: var(--app-font-weight-semibold);
    color: var(--app-text);
}

/* A narrow split or a larger UI can leave room only for the digits. Keep
   the physical page readable even when the localized prefix has to go. */
@container (max-width: 4.5rem) {
    .document-thumbnail-list__page-prefix {
        display: none;
    }
}

.document-thumbnail-list__item.is-current .document-thumbnail-list__number {
    color: var(--app-primary);
}

.document-thumbnail-list__detail {
    color: var(--app-text-muted);
    font-size: var(--app-text-size-meta);
    font-weight: var(--app-font-weight-medium);
}

.document-thumbnail-list__content {
    position: relative;
    width: 100%;
}

.document-thumbnail-list__item {
    position: absolute;
    top: 0;
    left: 0;
}

.document-thumbnail-list__placeholder {
    width: 100%;
    height: 100%;
    background: var(--app-bg-accented);
}

.document-thumbnail-list__canvas-host {
    display: block;
    max-width: 100%;
    max-height: 100%;
}

/* The page itself carries the edge, so any page shape keeps a tight outline
   inside the fixed slot. box-shadow stays untransitioned: animating
   it repaints every frame. */
.document-thumbnail-list__image {
    display: block;
    max-width: 100%;
    max-height: 100%;
    border-radius: var(--app-document-page-radius);
    box-shadow: var(--document-thumbnail-page-shadow, var(--app-document-page-shadow));
}

.document-thumbnail-list__canvas-host > :deep(canvas) {
    display: block;
    width: 100%;
    height: 100%;
    border-radius: var(--app-document-page-radius);
    box-shadow: var(--document-thumbnail-page-shadow, var(--app-document-page-shadow));
}

/* A row's surface is replaced when its raster lands. Keeping the row itself
   under the pointer lets a press that spans the swap still click the row. */
.document-thumbnail-list__item :is(img, .document-thumbnail-list__canvas-host, .document-thumbnail-list__placeholder) {
    pointer-events: none;
}

.document-thumbnail-list__slots,
.document-thumbnail-list__underlay {
    position: absolute;
    top: 0;
    left: 0;
    width: 100%;
    pointer-events: none;
}

.document-thumbnail-list__slots {
    top: calc(-1 * var(--document-thumbnail-slot-stride));
    height: var(--document-thumbnail-slot-cover);
    background: linear-gradient(var(--app-bg-accented) var(--document-thumbnail-slot-height), transparent 0)
        var(--document-thumbnail-slot-x) var(--document-thumbnail-slot-y) / var(--document-thumbnail-slot-width)
        var(--document-thumbnail-slot-stride) repeat-y;
    animation: document-thumbnail-slots both steps(var(--document-thumbnail-slot-steps), end);
    animation-range: 0 calc(var(--document-thumbnail-slot-steps) * var(--document-thumbnail-slot-stride));
    animation-timeline: scroll(nearest block);
}

.document-thumbnail-list--inline:dir(rtl) .document-thumbnail-list__slots {
    background-position-x: right var(--document-thumbnail-slot-x);
}

@keyframes document-thumbnail-slots {
    to {
        transform: translateY(calc(var(--document-thumbnail-slot-steps) * var(--document-thumbnail-slot-stride)));
    }
}

/* Each mounted row sits on the rail color, so the slots never show around a
   letterboxed page or under a row tint. One per row, not one for the whole
   range: a drawing that fills most of a layer becomes the color Chromium
   shows for its unrastered tiles, which would hide the slots again. */
.document-thumbnail-list__underlay {
    background: var(--app-document-thumbnails-background);
}
</style>
