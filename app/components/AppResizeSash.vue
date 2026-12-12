<template>
    <div
        class="app-resize-sash"
        :class="{ 'is-active': active }"
        role="separator"
        tabindex="0"
        aria-orientation="vertical"
        :aria-label="label"
        :aria-valuemin="Math.round(valueMin)"
        :aria-valuemax="Math.round(valueMax)"
        :aria-valuenow="Math.round(valueNow)"
        @pointerdown.prevent="emit('resize-start', $event)"
        @keydown="handleKeyDown"
    />
</template>

<script setup lang="ts">
import type { TResizablePanelEdge } from '@app/composables/useResizablePanelWidth';
import { SIDEBAR } from '@app/constants/pdfLayout';

// The sash of a panel the user resizes: it stands on the panel `edge` given
// and reports width changes, so the arrow pointing away from the panel widens
// it whichever side of the window the panel is docked on.
const { edge, valueMax, valueMin, valueNow } = defineProps<{
    edge: TResizablePanelEdge;
    label: string;
    active: boolean;
    valueNow: number;
    valueMin: number;
    valueMax: number;
}>();

const emit = defineEmits<{
    'resize-start': [event: PointerEvent];
    'resize-by': [delta: number];
}>();

function resolveKeyDelta(key: string) {
    const outward = edge === 'end' ? 'ArrowRight' : 'ArrowLeft';
    const inward = edge === 'end' ? 'ArrowLeft' : 'ArrowRight';
    // Arrows step the width as a drag would; Home and End reach its bounds.
    switch (key) {
        case outward:
            return SIDEBAR.KEYBOARD_STEP;
        case inward:
            return -SIDEBAR.KEYBOARD_STEP;
        case 'Home':
            return Number.NEGATIVE_INFINITY;
        case 'End':
            return Number.POSITIVE_INFINITY;
        default:
            return undefined;
    }
}

function handleKeyDown(event: KeyboardEvent) {
    const delta = resolveKeyDelta(event.key);
    if (delta === undefined || event.altKey || event.ctrlKey || event.metaKey) {
        return;
    }
    event.preventDefault();
    emit('resize-by', delta);
}
</script>

<style scoped>
.app-resize-sash {
    width: var(--app-editor-sash-width);
    flex: none;
    cursor: col-resize;
    user-select: none;
    touch-action: none;
    background: var(--app-editor-sash-bg);
    transition: background-color var(--app-transition-quick);
}

.app-resize-sash:hover,
.app-resize-sash:focus-visible,
.app-resize-sash.is-active {
    background: var(--app-editor-sash-bg-hover);
    outline: none;
}

/* A drag paints every frame; the hover fade would lag behind the pointer. */
.app-resize-sash.is-active {
    transition: none;
}

@media (forced-colors: active) {
    .app-resize-sash:focus-visible {
        outline: 2px solid Highlight;
        outline-offset: -2px;
    }
}
</style>
