<template>
    <div
        v-bind="containerProps"
        class="combine-file-list app-scrollbar app-scroll-region--balanced"
        :class="{ 'is-reordering': isReordering }"
    >
        <div
            :style="wrapperProps.style"
            role="list"
        >
            <div
                v-for="row in mountedRows"
                :key="row.id"
                class="combine-file-row"
                :class="{ 'is-row-dragging': reorderDragIndex === row.visibleIndex }"
                data-combine-row
                :data-combine-row-index="row.index"
                role="listitem"
                :aria-posinset="row.position"
                :aria-setsize="files.length"
            >
                <AppTooltip
                    :text="t('combinePdf.dragToReorder')"
                    :delay-duration="600"
                >
                    <span
                        class="combine-drag-handle"
                        aria-hidden="true"
                        @pointerdown="startReorder($event, row.visibleIndex)"
                    >
                        <AppIcon
                            name="i-ph-dots-six-vertical"
                            class="combine-file-grip-icon"
                        />
                    </span>
                </AppTooltip>
                <span class="combine-file-index">{{ row.position }}</span>
                <FileTypeIcon
                    :kind="row.kind"
                    class="combine-file-icon"
                />
                <span class="combine-file-copy">
                    <AppTooltip
                        :text="row.name"
                        usefulness="overflow"
                    >
                        <strong>{{ row.name }}</strong>
                    </AppTooltip>
                    <span>{{ row.sizeLabel }}</span>
                </span>
                <span class="combine-row-actions">
                    <AppTooltip
                        :text="t('combinePdf.moveUp')"
                        :delay-duration="600"
                    >
                        <AppButton
                            color="neutral"
                            variant="ghost"
                            size="xs"
                            icon="i-ph-caret-up"
                            :aria-label="t('combinePdf.moveUp')"
                            :disabled="!row.canMoveUp"
                            @click="emit('move-file', row.index, -1)"
                        />
                    </AppTooltip>
                    <AppTooltip
                        :text="t('combinePdf.moveDown')"
                        :delay-duration="600"
                    >
                        <AppButton
                            color="neutral"
                            variant="ghost"
                            size="xs"
                            icon="i-ph-caret-down"
                            :aria-label="t('combinePdf.moveDown')"
                            :disabled="!row.canMoveDown"
                            @click="emit('move-file', row.index, 1)"
                        />
                    </AppTooltip>
                    <AppTooltip
                        :text="t('combinePdf.removeFile')"
                        :delay-duration="600"
                    >
                        <AppButton
                            color="neutral"
                            variant="ghost"
                            size="xs"
                            icon="i-ph-x"
                            :aria-label="t('combinePdf.removeFile')"
                            :disabled="queueMutationLocked"
                            @click="emit('remove-file', row.index)"
                        />
                    </AppTooltip>
                </span>
            </div>
        </div>
        <slot name="after-list" />
    </div>
</template>

<script setup lang="ts">
import { useEventListener, useResizeObserver, useVirtualList } from '@vueuse/core';
import FileTypeIcon from '@app/components/icons/FileTypeIcon.vue';
import type { ICombineFile } from '@app/modules/combine/combineFile';
import { formatBytes } from '@app/utils/formatters';

const { files, queueMutationLocked } = defineProps<{
    files: readonly ICombineFile[];
    queueMutationLocked: boolean;
}>();
const emit = defineEmits<{
    'move-file': [index: number, delta: -1 | 1];
    'remove-file': [index: number];
    reorder: [fromIndex: number, toIndex: number];
}>();

const { t, locale } = useTypedI18n();
const DEFAULT_ROW_STRIDE_PX = 52;
const rowStridePx = ref(DEFAULT_ROW_STRIDE_PX);
const fileList = computed(() => files);

const {
    list: virtualRows,
    containerProps,
    wrapperProps,
} = useVirtualList(fileList, {
    itemHeight: () => rowStridePx.value,
    overscan: 12,
});
const listRef = containerProps.ref;
const mountedRows = computed(() => {
    const lastIndex = files.length - 1;
    const locked = queueMutationLocked;
    return virtualRows.value.map((row, visibleIndex) => ({
        id: row.data.id,
        index: row.index,
        visibleIndex,
        position: row.index + 1,
        kind: row.data.kind,
        name: row.data.name,
        sizeLabel: formatBytes(row.data.size, {
            t,
            locale,
        }),
        canMoveUp: row.index > 0 && !locked,
        canMoveDown: row.index < lastIndex && !locked,
    }));
});

function measureRowStride() {
    const row = listRef.value?.querySelector<HTMLElement>('[data-combine-row]');
    if (!row) {
        return;
    }

    const rowHeight = row.getBoundingClientRect().height;
    if (rowHeight <= 0) {
        return;
    }

    const marginBottom = Number.parseFloat(getComputedStyle(row).marginBottom) || 0;
    const nextStride = Math.max(1, Math.round(rowHeight + marginBottom));
    if (nextStride !== rowStridePx.value) {
        rowStridePx.value = nextStride;
    }
}

watch(
    () => virtualRows.value.length > 0,
    (hasRows) => {
        if (hasRows) {
            measureRowStride();
        }
    },
    { flush: 'post' },
);
onMounted(() => {
    void nextTick(measureRowStride);
});
useResizeObserver(listRef, measureRowStride);
useEventListener(import.meta.client ? window : undefined, 'resize', measureRowStride);

const {
    isDragging: isReordering,
    dragIndex: reorderDragIndex,
    onPointerDown: onReorderPointerDown,
    cancel: cancelReorder,
} = useListDragReorder(listRef, '[data-combine-row]', handleReorder);

watch(() => virtualRows.value[0]?.index, cancelReorder, { flush: 'sync' });

function handleReorder(fromVisibleIndex: number, toVisibleIndex: number) {
    const fromRow = virtualRows.value[fromVisibleIndex];
    const toRow = virtualRows.value[toVisibleIndex];
    if (!fromRow || !toRow) {
        return;
    }
    emit('reorder', fromRow.index, toRow.index);
}

function startReorder(event: PointerEvent, visibleIndex: number) {
    if (queueMutationLocked) {
        return;
    }
    onReorderPointerDown(event, visibleIndex);
}
</script>

<style scoped>
.combine-file-grip-icon {
    width: var(--app-control-icon-sm);
    height: var(--app-control-icon-sm);
}

.combine-file-list {
    flex: 1;
    min-height: 0;

    /* Where Start scrolls as one page, this list would otherwise take the
       height of every row: all of them mount and the actions end up far below. */
    max-height: var(--start-page-scroll-list-max-height, none);
    margin: 0;
    padding: 0;
    border-top: 1px solid var(--app-start-row-divider);
    overflow: auto;
    overscroll-behavior: contain;
    list-style: none;
}

/* stylelint-disable-next-line media-feature-range-notation -- Support Safari versions without media range syntax. */
@media (max-width: 640px), (pointer: coarse) and (max-height: 500px) {
    html[data-shell-runtime='browser'] .combine-file-list {
        max-height: none;
    }
}

/* Inset shadow draws the hairline divider without changing row height, so
   every row measures the same stride whether or not it is :last-child. */
.combine-file-row {
    display: grid;
    grid-template-columns: var(--app-combine-file-row-columns);
    align-items: center;
    gap: var(--app-combine-file-row-gap);
    min-height: var(--app-combine-file-row-min-height);
    padding-block: var(--app-space-2xl);
    padding-inline: var(--app-space-13xl) var(--app-space-8xl);
    border: 0;
    background: transparent;
    box-shadow: inset 0 -1px var(--app-start-row-divider);
    transition: background-color var(--app-transition-fast);
}

.combine-file-row:last-child {
    box-shadow: none;
}

@media (hover: hover) {
    .combine-file-row:hover:not(.is-row-dragging) {
        background: var(--app-start-row-hover-bg);
    }
}

.combine-file-row:focus-within:not(.is-row-dragging) {
    background: var(--app-start-row-hover-bg);
}

.combine-drag-handle {
    display: inline-flex;
    align-items: center;
    justify-content: center;
    color: var(--app-text-dimmed);
    cursor: grab;
    touch-action: none;
    user-select: none;
}

.combine-drag-handle:hover {
    color: var(--app-text-muted);
}

.combine-drag-handle:active {
    cursor: grabbing;
}

.combine-file-list.is-reordering {
    cursor: grabbing;
    user-select: none;
}

.combine-file-row.is-row-dragging {
    position: relative;
    z-index: var(--app-z-local-raised);
    border-radius: var(--app-control-radius);
    background: var(--app-bg-elevated);
    box-shadow:
        inset 0 0 0 var(--app-hairline-height) var(--app-primary),
        var(--app-shadow-popup);

    @media (forced-colors: active) {
        outline: 2px solid Highlight;
        outline-offset: -2px;
    }
}

.combine-file-index {
    color: var(--app-text-dimmed);
    font-size: var(--app-text-size-meta);
    font-variant-numeric: tabular-nums;
    text-align: center;
}

.combine-file-icon {
    width: var(--app-combine-file-icon-width);
    height: var(--app-combine-file-icon-height);
}

.combine-file-copy {
    display: flex;
    min-width: 0;
    flex-direction: column;
    gap: var(--app-combine-file-copy-gap);
}

.combine-file-copy strong {
    color: var(--app-text);
    font-size: var(--app-text-size-body);
    font-weight: var(--app-font-weight-semibold);
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
}

.combine-file-copy span {
    color: var(--app-text-muted);
    font-size: var(--app-text-size-meta);
    font-variant-numeric: tabular-nums;
    line-height: var(--app-line-height-text);
}

.combine-row-actions {
    display: flex;
    align-items: center;
    gap: var(--app-space-2xs);
}

/* stylelint-disable-next-line media-feature-range-notation -- Support Safari versions without media range syntax. */
@media (max-width: 640px), (pointer: coarse) {
    html[data-shell-runtime='browser'] .combine-file-list {
        .combine-row-actions :deep(button) {
            min-inline-size: var(--app-compact-touch-target);
            min-block-size: var(--app-compact-touch-target);
        }
    }
}

.combine-row-actions :deep(button:focus-visible) {
    outline: none;
    box-shadow: inset 0 0 0 var(--app-hairline-height) var(--app-toolbar-focus-ring);

    @media (forced-colors: active) {
        outline: 2px solid Highlight;
        outline-offset: -2px;
    }
}

@container (max-width: 520px) {
    .combine-file-row {
        grid-template-columns: var(--app-combine-small-row-columns);
        padding-inline: var(--app-space-9xl) var(--app-space-5xl);
    }

    .combine-row-actions {
        grid-column: 4;
        justify-self: end;
    }
}
</style>
