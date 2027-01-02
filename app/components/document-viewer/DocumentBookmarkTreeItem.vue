<template>
    <div
        class="document-bookmark-item__row"
        :class="{
            'pdf-bookmark-item-row': editMode,
            'is-active': isActive,
            'is-selected': editMode && isSelected,
            'is-editing': isEditing,
            'is-dragging': isDragging,
            'is-drop-before': dropPosition === 'before',
            'is-drop-after': dropPosition === 'after',
            'is-drop-child': dropPosition === 'child',
        }"
        :data-bookmark-id="item.id"
        :style="rowCssVars"
        tabindex="0"
        role="button"
        :aria-current="isActive ? 'location' : undefined"
        :draggable="editMode && !isEditing"
        @click="activate"
        @keydown.enter.exact.prevent="activate"
        @keydown.space.exact.prevent="activate"
        @keydown="handleRowKeydown"
        @contextmenu="openActionsFromPointer"
        @dragstart="handleDragStart"
        @dragover.prevent="handleDragOver"
        @drop.prevent.stop="handleDrop"
        @dragend="emit('drag-end')"
    >
        <span
            v-if="editMode"
            class="pdf-bookmark-item-drag-handle"
            aria-hidden="true"
        >
            <AppIcon
                name="i-ph-dots-six-vertical"
                class="document-bookmark-item__grip-icon"
            />
        </span>
        <button
            v-if="item.children.length > 0"
            type="button"
            class="document-bookmark-item__toggle"
            :class="{ 'pdf-bookmark-item-toggle': editMode }"
            :aria-label="isExpanded ? t('bookmarks.collapse') : t('bookmarks.expand')"
            :aria-expanded="isExpanded"
            @click.stop="emit('toggle-expand', item.id)"
            @keydown.enter.stop
            @keydown.space.stop
            ><AppIcon
                :name="isExpanded ? 'i-ph-caret-down' : 'i-ph-caret-right'"
                class="document-bookmark-item__icon"
        /></button>
        <span
            v-else
            class="document-bookmark-item__spacer"
        />
        <input
            v-if="isEditing"
            ref="titleInputRef"
            v-model="editingTitle"
            type="text"
            dir="auto"
            class="pdf-bookmark-item-input"
            :class="{
                'is-bold': item.bold,
                'is-italic': item.italic,
            }"
            @click.stop
            @keydown.stop
            @keydown.enter.prevent="commitEdit"
            @keydown.escape.prevent="emit('cancel-edit')"
            @blur="commitEdit"
        />
        <AppTooltip
            v-else
            :text="tooltipText"
            :delay-duration="800"
        >
            <span
                class="document-bookmark-item__title"
                :class="{
                    'is-bold': item.bold,
                    'is-italic': item.italic,
                }"
                dir="auto"
                :style="titleColorStyle"
                >{{ displayTitle }}</span
            >
        </AppTooltip>
        <AppTooltip
            v-if="editMode"
            :text="t('bookmarks.actions')"
            :delay-duration="800"
        >
            <button
                type="button"
                class="pdf-bookmark-item-actions-trigger"
                :aria-label="t('bookmarks.actions')"
                @click.stop="openActionsFromButton"
                @keydown.enter.stop
                @keydown.space.stop
                ><AppIcon
                    name="i-ph-dots-three"
                    class="document-bookmark-item__icon"
            /></button>
        </AppTooltip>
    </div>
</template>

<script setup lang="ts">
import { whenever } from '@vueuse/core';
import type { IDocumentBookmarkTreeItem } from '@app/modules/document-viewer/public';
import type { IBookmarkDropPayload, IBookmarkMenuPayload, TBookmarkDropPosition } from '@app/types/pdfOutline';
import { getEventCurrentTarget } from '@app/utils/getEventCurrentTarget';

const {
    item,
    depth,
    isExpanded,
    isActive,
    editMode = false,
    contextMenu = false,
    isSelected,
    isEditing = false,
    isDragging,
    dropPosition,
    canDrop = false,
} = defineProps<{
    item: IDocumentBookmarkTreeItem;
    depth: number;
    isExpanded: boolean;
    isActive: boolean;
    editMode?: boolean;
    contextMenu?: boolean;
    isSelected?: boolean | undefined;
    isEditing?: boolean;
    isDragging?: boolean | undefined;
    dropPosition?: TBookmarkDropPosition | undefined;
    canDrop?: boolean;
}>();
const emit = defineEmits<{
    activate: [id: string, event: MouseEvent | KeyboardEvent];
    'toggle-expand': [id: string];
    'open-actions': [payload: IBookmarkMenuPayload];
    'save-edit': [
        payload: {
            id: string;
            title: string;
        },
    ];
    'cancel-edit': [];
    'drag-start': [payload: { id: string }];
    'drag-hover': [payload: IBookmarkDropPayload];
    'drop-bookmark': [payload: IBookmarkDropPayload];
    'drag-end': [];
}>();
const { t } = useTypedI18n();
const BOOKMARK_DROP_EDGE_ZONE_RATIO = 0.28;
const titleInputRef = useTemplateRef<HTMLInputElement>('titleInputRef');
const editingTitle = ref('');
const displayTitle = computed(() => item.title || t('bookmarks.untitled'));
const tooltipText = computed(() => item.tooltip?.trim() || displayTitle.value);
const rowCssVars = computed(() => ({ '--bookmark-depth': String(depth) }));
const titleColorStyle = computed(() => (item.color ? { '--bookmark-color': item.color } : undefined));

whenever(
    () => isEditing,
    async () => {
        editingTitle.value = item.title;
        await nextTick();
        titleInputRef.value?.focus();
        titleInputRef.value?.select();
    },
    { immediate: true },
);

function activate(event: MouseEvent | KeyboardEvent) {
    if (!isEditing && !(event instanceof MouseEvent && event.button !== 0)) {
        emit('activate', item.id, event);
    }
}

function openActionsFromPointer(event: MouseEvent) {
    if (editMode || contextMenu) {
        event.preventDefault();
        event.stopPropagation();
        emit('open-actions', {
            id: item.id,
            x: event.clientX,
            y: event.clientY,
        });
    }
}

function handleRowKeydown(event: KeyboardEvent) {
    if (!(editMode || contextMenu) || isEditing || event.target !== event.currentTarget) {
        return;
    }
    if (event.key !== 'ContextMenu' && !(event.shiftKey && event.key === 'F10')) {
        return;
    }
    const rect = getEventCurrentTarget(event, HTMLElement)?.getBoundingClientRect();
    event.preventDefault();
    emit('open-actions', {
        id: item.id,
        x: rect?.left ?? 0,
        y: rect?.bottom ?? 0,
    });
}

function openActionsFromButton(event: MouseEvent) {
    const rect = getEventCurrentTarget(event, HTMLElement)?.getBoundingClientRect();
    emit('open-actions', {
        id: item.id,
        x: rect?.right ?? event.clientX,
        y: rect?.bottom ?? event.clientY,
    });
}

function commitEdit() {
    if (!isEditing) {
        return;
    }
    emit('save-edit', {
        id: item.id,
        title: editingTitle.value,
    });
}

function detectDropPosition(event: DragEvent): TBookmarkDropPosition {
    const rect = getEventCurrentTarget(event, HTMLElement)?.getBoundingClientRect();
    const ratio = rect && rect.height > 0 ? (event.clientY - rect.top) / rect.height : 0.5;
    if (ratio < BOOKMARK_DROP_EDGE_ZONE_RATIO) {
        return 'before';
    }
    return ratio > 1 - BOOKMARK_DROP_EDGE_ZONE_RATIO ? 'after' : 'child';
}

function handleDragStart(event: DragEvent) {
    if (!editMode || isEditing) {
        event.preventDefault();
        return;
    }
    event.dataTransfer?.setData('text/plain', item.id);
    if (event.dataTransfer) {
        event.dataTransfer.effectAllowed = 'move';
    }
    emit('drag-start', { id: item.id });
}

function handleDragOver(event: DragEvent) {
    if (!canDrop) {
        return;
    }
    if (event.dataTransfer) {
        event.dataTransfer.dropEffect = 'move';
    }
    emit('drag-hover', {
        targetId: item.id,
        position: detectDropPosition(event),
    });
}

function handleDrop(event: DragEvent) {
    if (canDrop) {
        emit('drop-bookmark', {
            targetId: item.id,
            position: detectDropPosition(event),
        });
    }
}
</script>

<style scoped>
.document-bookmark-item__grip-icon {
    width: var(--app-icon-size-xs);
    height: var(--app-icon-size-xs);
}

.document-bookmark-item__icon {
    width: var(--app-control-icon-sm);
    height: var(--app-control-icon-sm);
}

.document-bookmark-item__row {
    position: relative;
    box-sizing: border-box;
    scroll-margin-block: var(--app-space-xs);
    height: var(--bookmark-row-height);
    margin-inline-start: min(35%, calc(var(--bookmark-depth, 0) * var(--app-space-12xl)));
    display: flex;
    align-items: center;
    gap: var(--app-sidebar-row-gap);
    padding: var(--app-sidebar-row-padding-block) var(--app-space-sm);
    border-radius: var(--app-control-radius);
    cursor: pointer;
    border: 1px solid transparent;
    border-inline-start-width: var(--app-focus-ring-width);
    transition:
        background-color var(--app-transition-standard),
        border-color var(--app-transition-standard),
        color var(--app-transition-standard);
    user-select: none;
    outline: none;
}

.document-bookmark-item__row:hover {
    background: var(--app-sidebar-control-hover-bg);
}

.document-bookmark-item__row:focus-visible {
    outline: 2px solid var(--app-toolbar-focus-ring);
    outline-offset: -4px;
}

.document-bookmark-item__row.is-selected {
    border-color: var(--app-choice-selected-border);
    background: var(--app-choice-selected-bg);
}

.document-bookmark-item__row.is-editing {
    border-color: var(--app-control-active-border);
    background: var(--app-control-active-bg);
}

.document-bookmark-item__row.is-active {
    border-inline-start-color: var(--app-primary);
    color: var(--app-primary);
}

.document-bookmark-item__row.is-active:not(.is-selected) {
    background: var(--app-control-active-bg);
}

@media (forced-colors: active) {
    .document-bookmark-item__row.is-active,
    .document-bookmark-item__row.is-selected {
        border-color: currentcolor;
    }

    .document-bookmark-item__row.is-selected {
        border-style: dashed;
    }

    .document-bookmark-item__row.is-active {
        border-inline-start-style: double;
    }
}

.document-bookmark-item__row.is-dragging {
    opacity: 0.55;
}

.document-bookmark-item__row.is-drop-before::before,
.document-bookmark-item__row.is-drop-after::after {
    content: '';
    position: absolute;
    left: var(--app-space-sm);
    right: var(--app-space-sm);
    height: var(--app-drop-indicator-height);
    border-radius: var(--app-radius-full);
    background: color-mix(in srgb, var(--app-primary) 72%, transparent 28%);
}

.document-bookmark-item__row.is-drop-before::before {
    top: calc(var(--app-drop-indicator-height) * -1);
}

.document-bookmark-item__row.is-drop-after::after {
    bottom: calc(var(--app-drop-indicator-height) * -1);
}

.document-bookmark-item__row.is-drop-child {
    box-shadow: inset 0 0 0 1px color-mix(in srgb, var(--app-primary) 45%, transparent 55%);
}

.pdf-bookmark-item-drag-handle {
    width: var(--app-space-9xl);
    flex-shrink: 0;
    display: inline-flex;
    align-items: center;
    justify-content: center;
    color: var(--app-text-dimmed);
    opacity: 0.8;
}

.document-bookmark-item__toggle {
    display: flex;
    flex-shrink: 0;
    align-items: center;
    justify-content: center;
    width: var(--app-sidebar-action-size);
    height: var(--app-sidebar-action-size);
    padding: 0;
    border: none;
    background: none;
    color: var(--app-text-muted);
    cursor: pointer;
    border-radius: var(--app-radius-xs);
}

.document-bookmark-item__toggle[aria-expanded='false']:dir(rtl) .document-bookmark-item__icon {
    transform: scaleX(-1);
}

.document-bookmark-item__toggle:hover {
    background: var(--app-control-active-hover-bg);
}

.document-bookmark-item__spacer {
    width: var(--app-sidebar-action-size);
    flex-shrink: 0;
}

.document-bookmark-item__title {
    flex: 1;
    min-width: 0;
    color: var(--bookmark-color, inherit);
    font-size: var(--app-sidebar-row-font-size);
    font-weight: var(--app-font-weight-medium);
    font-style: normal;
    line-height: 1.4;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
}

.document-bookmark-item__title.is-bold {
    font-weight: 600;
}

.document-bookmark-item__title.is-italic {
    font-style: italic;
}

/* Renaming keeps the title's typography, and the negative start margin cancels
   the border and inline padding so the text does not move when the input opens. */
.pdf-bookmark-item-input {
    --bookmark-input-border-width: 1px;
    --bookmark-input-padding-inline: var(--app-space-3xs);

    flex: 1;
    min-width: 0;
    margin-inline-start: calc(-1 * (var(--bookmark-input-border-width) + var(--bookmark-input-padding-inline)));
    border: var(--bookmark-input-border-width) solid color-mix(in srgb, var(--app-primary) 45%, var(--app-border) 55%);
    border-radius: var(--app-radius-xs);
    background: var(--app-bg);
    color: var(--app-text-highlighted);
    font-size: var(--app-sidebar-row-font-size);
    font-weight: 500;
    font-style: normal;
    line-height: 1.4;
    padding: var(--app-space-3xs) var(--bookmark-input-padding-inline);
}

.pdf-bookmark-item-input.is-bold {
    font-weight: 600;
}

.pdf-bookmark-item-input.is-italic {
    font-style: italic;
}

.pdf-bookmark-item-input:focus {
    outline: none;
    border-color: var(--app-primary);
}

.pdf-bookmark-item-actions-trigger {
    flex-shrink: 0;
    width: var(--app-sidebar-action-size);
    height: var(--app-sidebar-action-size);
    border: 1px solid transparent;
    border-radius: var(--app-radius-sm);
    background: transparent;
    color: var(--app-text-muted);
    display: inline-flex;
    align-items: center;
    justify-content: center;
    opacity: 0;
    pointer-events: none;
    transition: opacity var(--app-transition-standard);
}

.pdf-bookmark-item-actions-trigger:hover {
    color: var(--app-text-highlighted);
    border-color: var(--app-border);
    background: var(--app-bg-elevated);
}

.document-bookmark-item__row:hover .pdf-bookmark-item-actions-trigger,
.document-bookmark-item__row.is-active .pdf-bookmark-item-actions-trigger,
.document-bookmark-item__row:focus-within .pdf-bookmark-item-actions-trigger {
    opacity: 1;
    pointer-events: auto;
}

@media (hover: none) {
    .pdf-bookmark-item-actions-trigger {
        opacity: 1;
        pointer-events: auto;
    }
}
</style>
