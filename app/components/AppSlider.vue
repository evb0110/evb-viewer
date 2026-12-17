<template>
    <SliderRoot
        v-thumb-disabled="disabled"
        class="app-slider"
        :min="min"
        :max="max"
        :step="step"
        :disabled="disabled"
        :model-value="[modelValue]"
        data-slot="root"
        v-bind="omit($attrs, THUMB_ATTRIBUTES)"
        @update:model-value="setValue"
    >
        <SliderTrack
            class="app-slider__track"
            data-slot="track"
        >
            <SliderRange
                class="app-slider__range"
                data-slot="range"
            />
        </SliderTrack>
        <SliderThumb
            class="app-slider__thumb"
            data-slot="thumb"
            v-bind="pick($attrs, THUMB_ATTRIBUTES)"
        />
    </SliderRoot>
</template>

<script setup lang="ts">
import { omit, pick } from 'es-toolkit/object';
import { SliderRange, SliderRoot, SliderThumb, SliderTrack } from 'reka-ui';
import type { DirectiveBinding, ObjectDirective } from 'vue';

// The thumb is the focusable slider, so its accessible name lands there;
// classes and other attributes stay on the root.
defineOptions({ inheritAttrs: false });
const THUMB_ATTRIBUTES = ['aria-label', 'aria-labelledby', 'aria-describedby', 'aria-valuetext'] as const satisfies readonly string[];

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
    position: relative;
    display: flex;
    align-items: center;
    user-select: none;
    touch-action: none;
    min-inline-size: 0;
    min-block-size: var(--app-control-height-xs);
}

.app-slider .app-slider__track {
    position: relative;
    flex-grow: 1;
    overflow: hidden;
    border-radius: var(--app-radius-full);
    height: var(--app-range-track-height);
    background: var(--app-border);
}

.app-slider .app-slider__range {
    position: absolute;
    height: 100%;
    border-radius: var(--app-radius-full);
    background: var(--app-text);
}

.app-slider .app-slider__thumb {
    display: block;
    border-radius: var(--app-radius-full);
    width: var(--app-icon-size-md);
    height: var(--app-icon-size-md);
    border: var(--app-drop-indicator-height) solid var(--app-bg);
    background: var(--app-text);
    box-shadow: none;
    cursor: pointer;
    transition: background-color var(--app-transition-fast);
}

.app-slider .app-slider__thumb:hover:not([data-disabled], [aria-disabled='true']) {
    background: var(--app-text-highlighted);
}

.app-slider .app-slider__thumb:focus-visible {
    outline: var(--app-drop-indicator-height) solid var(--app-primary);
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

.app-slider[data-disabled] .app-slider__range,
.app-slider[data-disabled] .app-slider__thumb,
.app-slider[aria-disabled='true'] .app-slider__range,
.app-slider[aria-disabled='true'] .app-slider__thumb {
    background: var(--app-text-muted);
}

.app-slider[data-disabled] .app-slider__thumb,
.app-slider[aria-disabled='true'] .app-slider__thumb {
    cursor: not-allowed;
}

@media (pointer: coarse) {
    .app-slider {
        min-block-size: var(--app-control-height-sm);
    }

    .app-slider .app-slider__thumb {
        width: var(--app-control-height-xs);
        height: var(--app-control-height-xs);
    }
}

@media (forced-colors: active) {
    .app-slider .app-slider__track,
    .app-slider .app-slider__range {
        border: var(--app-hairline-height) solid currentcolor;
    }

    .app-slider .app-slider__thumb {
        border: var(--app-drop-indicator-height) solid currentcolor;
    }
}

@media (prefers-reduced-motion: reduce) {
    .app-slider .app-slider__thumb {
        transition: none;
    }
}
</style>
