<template>
    <div
        v-if="leafNode"
        :ref="bindLeafPaneSlot"
        class="editor-pane-slot"
        :data-editor-pane-slot="leafNode.paneId"
    />

    <div
        v-else-if="splitNode"
        ref="splitContainerRef"
        class="editor-split"
        :class="[
            splitNode.orientation === 'horizontal' ? 'is-horizontal' : 'is-vertical',
            { 'is-ultra-compact': splitRatioBounds.ultraCompact },
        ]"
    >
        <div
            v-if="!zenMode || nodeContainsPane(splitNode.first, zenActivePaneId)"
            :id="`editor-split-primary-${splitNode.id}`"
            class="editor-split-pane editor-split-pane-first"
            :data-contains-active="activePaneId ? nodeContainsPane(splitNode.first, activePaneId) : undefined"
            :class="{ 'is-zen-pane': zenMode }"
            :style="firstPaneStyle"
        >
            <EditorPanesGrid
                :node="splitNode.first"
                :active-pane-id="activePaneId"
                :zen-mode="zenMode"
                :zen-active-pane-id="zenActivePaneId"
                @set-pane-slot="forwardPaneSlot"
                @update-split-ratio="(splitId, ratio) => emit('update-split-ratio', splitId, ratio)"
                @update-layout-resizing="emit('update-layout-resizing', $event)"
            />
        </div>

        <div
            v-if="!zenMode"
            ref="sashRef"
            class="editor-sash"
            :class="splitNode.orientation === 'horizontal' ? 'is-vertical-line' : 'is-horizontal-line'"
            role="separator"
            tabindex="0"
            :aria-label="t('menu.resizeEditorPanes')"
            :aria-controls="`editor-split-primary-${splitNode.id}`"
            :aria-valuemin="splitRatioBounds.minRatio * 100"
            :aria-valuemax="splitRatioBounds.maxRatio * 100"
            :aria-valuenow="splitRatio * 100"
            :aria-orientation="splitNode.orientation === 'horizontal' ? 'vertical' : 'horizontal'"
            @pointerdown.prevent="handleSplitResizePointerDown"
            @keydown="handleSplitResizeKeyDown"
            @keyup="finishKeyboardResize"
            @blur="finishKeyboardResize"
        />

        <div
            v-if="!zenMode || nodeContainsPane(splitNode.second, zenActivePaneId)"
            class="editor-split-pane editor-split-pane-second"
            :data-contains-active="activePaneId ? nodeContainsPane(splitNode.second, activePaneId) : undefined"
        >
            <EditorPanesGrid
                :node="splitNode.second"
                :active-pane-id="activePaneId"
                :zen-mode="zenMode"
                :zen-active-pane-id="zenActivePaneId"
                @set-pane-slot="forwardPaneSlot"
                @update-split-ratio="(splitId, ratio) => emit('update-split-ratio', splitId, ratio)"
                @update-layout-resizing="emit('update-layout-resizing', $event)"
            />
        </div>
    </div>
</template>

<script setup lang="ts">
import type { ComponentPublicInstance } from 'vue';
import { useElementSize, useEventListener, useResizeObserver } from '@vueuse/core';
import { clamp } from 'es-toolkit/math';
import type { IEditorLayoutSplitNode, TEditorLayoutNode, TPaneOrientation } from '@contracts/editorPanes';
import { createRafCoalescedCallback } from '@app/utils/createRafCoalescedCallback';
import { resolveEditorPaneSplitBounds } from '@app/modules/workspace-shell/layout/resolveEditorPaneSplitBounds';

defineOptions({ name: 'EditorPanesGrid' });

const {
    node,
    activePaneId = null,
    zenActivePaneId,
    zenMode,
} = defineProps<{
    node: TEditorLayoutNode;
    activePaneId?: string | null;
    zenMode: boolean;
    zenActivePaneId: string | null;
}>();

const emit = defineEmits<{
    'set-pane-slot': [paneId: string, element: HTMLElement | null];
    'update-split-ratio': [splitId: string, ratio: number];
    'update-layout-resizing': [value: boolean];
}>();

const { t } = useTypedI18n();

const PANE_SPLIT_KEYBOARD_STEP_RATIO = 0.02;

const splitContainerRef = useTemplateRef<HTMLElement>('splitContainerRef');
const sashRef = useTemplateRef<HTMLElement>('sashRef');
const { width: sashWidth, height: sashHeight } = useElementSize(sashRef);
const splitAxisSize = ref(0);
const leafNode = computed(() => (node.type === 'leaf' ? node : null));
const splitNode = computed<IEditorLayoutSplitNode | null>(() => (node.type === 'split' ? node : null));
const splitRatioBounds = computed(() =>
    resolveEditorPaneSplitBounds(
        splitAxisSize.value - (splitNode.value?.orientation === 'horizontal' ? sashWidth.value : sashHeight.value),
    ),
);

useResizeObserver(splitContainerRef, ([entry]) => {
    const split = splitNode.value;
    if (!entry || !split) {
        splitAxisSize.value = 0;
        return;
    }
    splitAxisSize.value = split.orientation === 'horizontal' ? entry.contentRect.width : entry.contentRect.height;
});

const splitRatio = computed(() => clamp(splitNode.value?.ratio ?? 0.5, splitRatioBounds.value.minRatio, splitRatioBounds.value.maxRatio));

const firstPaneStyle = computed(() => {
    if (!splitNode.value || zenMode) {
        return undefined;
    }
    return { flexBasis: `calc((100% - var(--app-editor-sash-size)) * ${splitRatio.value})` };
});

function nodeContainsPane(candidate: TEditorLayoutNode, paneId: string | null): boolean {
    if (!paneId) {
        return false;
    }
    if (candidate.type === 'leaf') {
        return candidate.paneId === paneId;
    }
    return nodeContainsPane(candidate.first, paneId) || nodeContainsPane(candidate.second, paneId);
}

let boundLeafPaneId: string | null = null;
function bindLeafPaneSlot(element: Element | ComponentPublicInstance | null) {
    if (element instanceof HTMLElement && leafNode.value) {
        boundLeafPaneId = leafNode.value.paneId;
        emit('set-pane-slot', boundLeafPaneId, element);
        return;
    }
    if (boundLeafPaneId) {
        emit('set-pane-slot', boundLeafPaneId, null);
        boundLeafPaneId = null;
    }
}

function forwardPaneSlot(paneId: string, element: HTMLElement | null) {
    emit('set-pane-slot', paneId, element);
}

let moveListener: ((event: PointerEvent) => void) | null = null;
let upListener: ((event: PointerEvent) => void) | null = null;
let isSplitResizing = false;
const resizeWindowTarget = shallowRef<Window | undefined>();
const coalescedResizeMove = createRafCoalescedCallback((event: PointerEvent) => {
    moveListener?.(event);
});

function clearResizeListeners() {
    coalescedResizeMove.cancel();
    resizeWindowTarget.value = undefined;
    moveListener = null;
    upListener = null;
    if (isSplitResizing) {
        isSplitResizing = false;
        emit('update-layout-resizing', false);
    }
}

function startResize(event: PointerEvent, splitId: string, orientation: TPaneOrientation) {
    const container = splitContainerRef.value;
    const sash = sashRef.value;
    if (!container || !sash) {
        return;
    }
    const isHorizontal = orientation === 'horizontal';
    const containerRect = container.getBoundingClientRect();
    const sashRect = sash.getBoundingClientRect();
    const availableSize = isHorizontal ? containerRect.width - sashRect.width : containerRect.height - sashRect.height;
    if (availableSize <= 0) {
        return;
    }
    const ratioBounds = resolveEditorPaneSplitBounds(availableSize);
    const startRatio = splitRatio.value;
    const startPosition = isHorizontal ? event.clientX : event.clientY;
    const direction = isHorizontal && getComputedStyle(container).direction === 'rtl' ? -1 : 1;
    let lastRatio = startRatio;
    isSplitResizing = true;
    emit('update-layout-resizing', true);
    moveListener = (nextEvent: PointerEvent) => {
        const position = isHorizontal ? nextEvent.clientX : nextEvent.clientY;
        const ratio = clamp(
            startRatio + (direction * (position - startPosition)) / availableSize,
            ratioBounds.minRatio,
            ratioBounds.maxRatio,
        );
        if (ratio !== lastRatio) {
            lastRatio = ratio;
            emit('update-split-ratio', splitId, ratio);
        }
    };
    upListener = clearResizeListeners;
    resizeWindowTarget.value = window;
    sash.focus();
    sash.setPointerCapture(event.pointerId);
}

function handleSplitResizePointerDown(event: PointerEvent) {
    const split = splitNode.value;
    if (split) {
        startResize(event, split.id, split.orientation);
    }
}

function finishKeyboardResize(event: KeyboardEvent | FocusEvent) {
    if (moveListener) {
        return;
    }
    if (event instanceof KeyboardEvent) {
        const keys =
            splitNode.value?.orientation === 'horizontal'
                ? ['ArrowLeft', 'ArrowRight', 'Home', 'End']
                : ['ArrowUp', 'ArrowDown', 'Home', 'End'];
        if (!keys.includes(event.key)) {
            return;
        }
    }
    clearResizeListeners();
}

function handleSplitResizeKeyDown(event: KeyboardEvent) {
    const split = splitNode.value;
    if (!split || event.altKey || event.ctrlKey || event.metaKey) {
        return;
    }
    const decreaseKey = split.orientation === 'horizontal' ? 'ArrowLeft' : 'ArrowUp';
    const increaseKey = split.orientation === 'horizontal' ? 'ArrowRight' : 'ArrowDown';
    let ratio: number;
    switch (event.key) {
        case decreaseKey:
            ratio = splitRatio.value - PANE_SPLIT_KEYBOARD_STEP_RATIO;
            break;
        case increaseKey:
            ratio = splitRatio.value + PANE_SPLIT_KEYBOARD_STEP_RATIO;
            break;
        case 'Home':
            ratio = splitRatioBounds.value.minRatio;
            break;
        case 'End':
            ratio = splitRatioBounds.value.maxRatio;
            break;
        default:
            return;
    }
    event.preventDefault();
    event.stopPropagation();
    if (!isSplitResizing) {
        isSplitResizing = true;
        emit('update-layout-resizing', true);
    }
    emit('update-split-ratio', split.id, clamp(ratio, splitRatioBounds.value.minRatio, splitRatioBounds.value.maxRatio));
}

useEventListener(resizeWindowTarget, 'pointermove', (event: PointerEvent) => {
    coalescedResizeMove.schedule(event);
});
useEventListener(resizeWindowTarget, 'pointerup', (event: PointerEvent) => {
    coalescedResizeMove.flush(event);
    upListener?.(event);
});
useEventListener(resizeWindowTarget, 'pointercancel', (event: PointerEvent) => {
    coalescedResizeMove.flush(event);
    upListener?.(event);
});

onUnmounted(clearResizeListeners);
</script>

<style scoped>
.editor-pane-slot {
    display: flex;
    flex: 1;
    width: 100%;
    height: 100%;
    min-width: 0;
    min-height: 0;
}

.editor-split {
    display: flex;
    width: 100%;
    height: 100%;
    min-width: 0;
    min-height: 0;
    overflow: hidden;
    background: var(--app-editor-pane-grid-bg);
    box-sizing: border-box;
}

.editor-split.is-horizontal {
    flex-direction: row;
}

.editor-split.is-vertical {
    flex-direction: column;
}

.editor-split-pane {
    display: flex;
    flex: 1;
    min-width: 0;
    min-height: 0;
    box-sizing: border-box;
}

.editor-split-pane > * {
    flex: 1;
    min-width: 0;
    min-height: 0;
}

.editor-split-pane-first {
    flex-grow: 0;
    flex-shrink: 0;
}

.editor-split-pane-first.is-zen-pane {
    flex-basis: 100%;
}

.editor-sash {
    flex-shrink: 0;
    background: var(--app-editor-sash-bg);
    transition: background-color var(--app-transition-quick);
}

.editor-sash:hover,
.editor-sash:focus-visible {
    background: var(--app-editor-sash-bg-hover);
}

.editor-sash:focus-visible {
    outline: none;
    box-shadow: inset 0 0 0 var(--app-space-3xs) var(--app-primary);
}

.editor-sash.is-vertical-line {
    width: var(--app-editor-sash-size);
    cursor: col-resize;
}

.editor-sash.is-horizontal-line {
    height: var(--app-editor-sash-size);
    cursor: row-resize;
}

@media (forced-colors: active) {
    .editor-sash:focus-visible {
        outline: 2px solid Highlight;
        outline-offset: -2px;
    }
}

/* stylelint-disable-next-line media-feature-range-notation -- Support Safari versions without media range syntax. */
@media (max-width: 640px), (pointer: coarse) and (max-height: 500px) {
    html[data-shell-runtime='browser'] .editor-split-pane[data-contains-active='false'],
    html[data-shell-runtime='browser'] .editor-split:has(> [data-contains-active]) > .editor-sash {
        display: none;
    }

    html[data-shell-runtime='browser'] .editor-split-pane-first[data-contains-active='true'] {
        flex-grow: 1;
    }
}
</style>
