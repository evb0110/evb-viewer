<template>
    <div
        class="app-switch"
        :class="[`app-switch--${size}`, { 'is-disabled': disabled }, rootClass]"
        data-slot="root"
    >
        <div
            class="app-switch__container"
            data-slot="container"
        >
            <button
                :id="field.id.value"
                type="button"
                role="switch"
                :aria-checked="modelValue"
                :aria-labelledby="attrs['aria-label'] ? undefined : field.labelledBy.value"
                :aria-describedby="describedBy"
                :data-state="state"
                :data-disabled="disabled ? '' : undefined"
                :disabled="disabled"
                class="app-switch__base"
                data-slot="base"
                v-bind="$attrs"
                @click="toggle"
                @keydown.enter.prevent="toggle"
            >
                <span
                    class="app-switch__thumb"
                    :data-state="state"
                    :data-disabled="disabled ? '' : undefined"
                    data-slot="thumb"
                />
            </button>
        </div>
        <div
            v-if="label || slots.label || description"
            class="app-switch__wrapper"
            data-slot="wrapper"
        >
            <label
                v-if="label || slots.label"
                :for="field.id.value"
                class="app-switch__label"
                data-slot="label"
            >
                <slot name="label">{{ label }}</slot>
            </label>
            <p
                v-if="description"
                :id="`${field.id.value}-description`"
                class="app-switch__description"
                data-slot="description"
            >
                {{ description }}
            </p>
        </div>
    </div>
</template>

<script setup lang="ts">
import type { TClassValue } from '@app/types/controls';
import { useAppFormField } from '@app/composables/useAppFormField';

defineOptions({ inheritAttrs: false });

const {
    modelValue = false,
    label = undefined,
    description = undefined,
    size = 'md',
    disabled = false,
    id = undefined,
    class: rootClass = undefined,
} = defineProps<{
    modelValue?: boolean;
    label?: string | undefined;
    description?: string | undefined;
    size?: 'xs' | 'sm' | 'md';
    disabled?: boolean;
    id?: string | undefined;
    /** Classes the row takes; other attributes go to the switch button. */
    class?: TClassValue;
}>();

const emit = defineEmits<{ 'update:modelValue': [value: boolean] }>();
const attrs = useAttrs();
const slots = useSlots();
const field = useAppFormField(() => id);
const state = computed<'checked' | 'unchecked'>(() => (modelValue ? 'checked' : 'unchecked'));
const describedBy = computed(
    () => [field.describedBy.value, description ? `${field.id.value}-description` : undefined].filter(Boolean).join(' ') || undefined,
);

function toggle() {
    if (disabled) {
        return;
    }
    emit('update:modelValue', !modelValue);
}
</script>

<style scoped>
@layer app-primitives {
    .app-switch {
        position: relative;
        display: flex;
        align-items: flex-start;
    }

    .app-switch.is-disabled {
        opacity: 0.75;
    }

    .app-switch__container {
        display: flex;
        align-items: center;
        height: var(--app-control-icon-md);
    }

    .app-switch--xs .app-switch__container,
    .app-switch--sm .app-switch__container {
        height: var(--app-control-icon-sm);
    }

    .app-switch__base {
        display: inline-flex;
        flex-shrink: 0;
        align-items: center;
        width: var(--app-switch-width-md);
        border: var(--app-drop-indicator-height) solid transparent;
        border-radius: var(--app-radius-full);
        outline-color: color-mix(in oklab, var(--app-primary) 25%, transparent);
        transition: background var(--app-duration-overlay) var(--app-ease-out);
    }

    .app-switch--xs .app-switch__base {
        width: var(--app-switch-width-xs);
    }

    .app-switch--sm .app-switch__base {
        width: var(--app-switch-width-sm);
    }

    .app-switch__base[data-state='unchecked'] {
        background-color: var(--app-bg-accented);
    }

    .app-switch__base[data-state='checked'] {
        background-color: var(--app-primary);
    }

    .app-switch__base:focus-visible {
        outline-style: solid;
        outline-width: var(--app-focus-ring-width);
    }

    .app-switch__base:disabled {
        cursor: not-allowed;
    }

    .app-switch__thumb {
        --app-switch-thumb-size: var(--app-control-icon-sm);

        display: flex;
        align-items: center;
        justify-content: center;
        width: var(--app-switch-thumb-size);
        height: var(--app-switch-thumb-size);
        border-radius: var(--app-radius-full);
        background-color: var(--app-bg);
        box-shadow: var(--app-shadow-lg);
        pointer-events: none;
        transition: translate var(--app-duration-overlay) var(--app-ease-out);
    }

    .app-switch--xs .app-switch__thumb {
        --app-switch-thumb-size: var(--app-control-icon-xs);
    }

    .app-switch--sm .app-switch__thumb {
        --app-switch-thumb-size: var(--app-icon-size-xs);
    }

    .app-switch__thumb[data-state='checked'] {
        translate: var(--app-switch-thumb-size) 0;
    }

    .app-switch__thumb[data-state='checked']:dir(rtl) {
        translate: calc(-1 * var(--app-switch-thumb-size)) 0;
    }

    @media (prefers-reduced-motion: reduce) {
        .app-switch__thumb {
            transition: none;
        }
    }

    .app-switch__wrapper {
        margin-inline-start: var(--app-space-3xl);
        font-size: var(--app-font-size-sm);
        line-height: var(--app-line-height-sm);
    }

    .app-switch--xs .app-switch__wrapper,
    .app-switch--sm .app-switch__wrapper {
        font-size: var(--app-font-size-xs);
        line-height: var(--app-line-height-xs);
    }

    .app-switch__label {
        display: block;
        color: var(--app-text);
        font-size: var(--app-switch-label-size, inherit);
        font-weight: var(--app-font-weight-medium);
        line-height: var(--app-switch-label-line-height, inherit);
    }

    html[data-shell-layout='compact'] .app-switch__label {
        display: flex;
        align-items: center;
        min-block-size: var(--app-compact-touch-target);
    }

    @media (pointer: coarse) {
        html[data-shell-runtime='browser'] .app-switch__label {
            display: flex;
            align-items: center;
            min-block-size: var(--app-compact-touch-target);
        }
    }

    .app-switch.is-disabled .app-switch__label {
        cursor: not-allowed;
    }

    .app-switch__description {
        color: var(--app-text-muted);
    }
}
</style>
