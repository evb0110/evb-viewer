<template>
    <USlider
        v-thumb-disabled="disabled"
        class="app-slider"
        color="neutral"
        size="sm"
        :min="min"
        :max="max"
        :step="step"
        :disabled="disabled"
        :model-value="modelValue"
        @update:model-value="setValue"
    />
</template>

<script setup lang="ts">
import type { DirectiveBinding, ObjectDirective } from 'vue';

const {
    disabled = false,
    max,
    min,
    modelValue,
    step = 1,
} = defineProps<{
    disabled?: boolean;
    max: number;
    min: number;
    modelValue: number;
    step?: number;
}>();

const emit = defineEmits<{ 'update:modelValue': [value: number] }>();

function syncThumbDisabled(el: HTMLElement, binding: DirectiveBinding<boolean>) {
    for (const thumb of el.querySelectorAll('[role="slider"]')) {
        if (binding.value) {
            thumb.setAttribute('aria-disabled', 'true');
        } else {
            thumb.removeAttribute('aria-disabled');
        }
    }
}

const vThumbDisabled: ObjectDirective<HTMLElement, boolean> = {
    mounted: syncThumbDisabled,
    updated: syncThumbDisabled,
};

function setValue(value: number | number[] | undefined) {
    if (disabled) {
        return;
    }
    const next = Array.isArray(value) ? value[0] : value;
    if (typeof next === 'number' && Number.isFinite(next)) {
        emit('update:modelValue', next);
    }
}
</script>

<style scoped>
.app-slider {
    min-inline-size: 0;
    min-block-size: var(--app-control-height-xs);
}

.app-slider :deep([data-slot='track']) {
    height: var(--app-range-track-height);
    background: var(--ui-border);
}

.app-slider :deep([data-slot='range']) {
    background: var(--ui-text);
}

.app-slider :deep([data-slot='thumb']) {
    width: var(--app-icon-size-md);
    height: var(--app-icon-size-md);
    border: var(--app-drop-indicator-height) solid var(--ui-bg);
    background: var(--ui-text);
    box-shadow: none;
    cursor: pointer;
    transition: background-color var(--app-transition-fast);
}

.app-slider :deep([data-slot='thumb']:hover:not([data-disabled], [aria-disabled='true'])) {
    background: var(--ui-text-highlighted);
}

.app-slider :deep([data-slot='thumb']:focus-visible) {
    outline: var(--app-drop-indicator-height) solid var(--ui-primary);
    outline-offset: var(--app-hairline-height);

    @media (forced-colors: active) {
        outline: 2px solid Highlight;
        outline-offset: var(--app-hairline-height);
    }
}

.app-slider[data-disabled],
.app-slider[aria-disabled='true'] {
    opacity: 1;
    cursor: not-allowed;
}

.app-slider[data-disabled] :deep([data-slot='range']),
.app-slider[data-disabled] :deep([data-slot='thumb']),
.app-slider[aria-disabled='true'] :deep([data-slot='range']),
.app-slider[aria-disabled='true'] :deep([data-slot='thumb']) {
    background: var(--ui-text-muted);
}

.app-slider[data-disabled] :deep([data-slot='thumb']),
.app-slider[aria-disabled='true'] :deep([data-slot='thumb']) {
    cursor: not-allowed;
}

@media (pointer: coarse) {
    .app-slider {
        min-block-size: var(--app-control-height-sm);
    }

    .app-slider :deep([data-slot='thumb']) {
        width: var(--app-control-height-xs);
        height: var(--app-control-height-xs);
    }
}

@media (forced-colors: active) {
    .app-slider :deep([data-slot='track']),
    .app-slider :deep([data-slot='range']) {
        border: var(--app-hairline-height) solid currentcolor;
    }

    .app-slider :deep([data-slot='thumb']) {
        border: var(--app-drop-indicator-height) solid currentcolor;
    }
}

@media (prefers-reduced-motion: reduce) {
    .app-slider :deep([data-slot='thumb']) {
        transition: none;
    }
}
</style>
