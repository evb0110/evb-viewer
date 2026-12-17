<template>
    <component
        :is="variant === 'card' ? 'label' : 'div'"
        :for="variant === 'card' ? field.id.value : undefined"
        class="app-checkbox"
        :class="[...sizeClasses, `app-checkbox--${variant}`, `app-checkbox--${color}`, { 'is-disabled': disabled }, rootClass]"
        :data-state="state"
        data-slot="root"
    >
        <div
            class="app-checkbox__container"
            data-slot="container"
        >
            <button
                :id="field.id.value"
                type="button"
                role="checkbox"
                :aria-checked="ariaChecked"
                :aria-labelledby="
                    attrs['aria-label']
                        ? undefined
                        : variant === 'card' && (label || slots.label)
                          ? `${field.id.value}-label`
                          : field.labelledBy.value
                "
                :aria-describedby="
                    [field.describedBy.value, description ? `${field.id.value}-description` : undefined].filter(Boolean).join(' ') ||
                    undefined
                "
                :data-state="state"
                :data-disabled="disabled ? '' : undefined"
                :disabled="disabled"
                class="app-checkbox__base"
                data-slot="base"
                v-bind="$attrs"
                @click="toggle"
                @keydown.enter.prevent
            >
                <span
                    v-if="modelValue !== false"
                    class="app-checkbox__indicator"
                    :data-state="state"
                    :data-disabled="disabled ? '' : undefined"
                    data-slot="indicator"
                >
                    <AppIcon
                        :name="modelValue === 'indeterminate' ? 'i-ph-minus' : 'i-ph-check'"
                        class="app-checkbox__icon"
                        data-slot="icon"
                    />
                </span>
            </button>
        </div>
        <div
            v-if="label || slots.label || description"
            class="app-checkbox__wrapper"
            data-slot="wrapper"
        >
            <component
                :is="variant === 'card' ? 'span' : 'label'"
                v-if="label || slots.label"
                :id="`${field.id.value}-label`"
                :for="variant === 'card' ? undefined : field.id.value"
                class="app-checkbox__label"
                data-slot="label"
            >
                <slot name="label">{{ label }}</slot>
            </component>
            <p
                v-if="description"
                :id="`${field.id.value}-description`"
                class="app-checkbox__description"
                data-slot="description"
            >
                {{ description }}
            </p>
        </div>
    </component>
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
    color = 'primary',
    variant = 'list',
    disabled = false,
    id = undefined,
    class: rootClass = undefined,
} = defineProps<{
    modelValue?: boolean | 'indeterminate';
    label?: string | undefined;
    description?: string | undefined;
    size?: 'xs' | 'sm' | 'md';
    /** `neutral` fills the checked box with the text colour instead of the accent. */
    color?: 'primary' | 'neutral';
    /** `card` frames the whole row as one large target, for touch. */
    variant?: 'list' | 'card';
    disabled?: boolean;
    id?: string | undefined;
    /** Classes the row takes; other attributes go to the checkbox button. */
    class?: TClassValue;
}>();

const emit = defineEmits<{ 'update:modelValue': [value: boolean | 'indeterminate'] }>();
const attrs = useAttrs();
const slots = useSlots();
const field = useAppFormField(() => id);
// xs shares sm's row and type and shrinks the box.
const sizeClasses = computed(() => (size === 'xs' ? ['app-checkbox--sm', 'app-checkbox--xs'] : [`app-checkbox--${size}`]));
const state = computed<'checked' | 'unchecked' | 'indeterminate'>(() =>
    modelValue === 'indeterminate' ? 'indeterminate' : modelValue ? 'checked' : 'unchecked',
);
const ariaChecked = computed<'mixed' | boolean>(() => (modelValue === 'indeterminate' ? 'mixed' : modelValue));

function toggle() {
    if (disabled) {
        return;
    }
    emit('update:modelValue', modelValue === 'indeterminate' ? true : !modelValue);
}
</script>

<style scoped>
@layer app-primitives {
    .app-checkbox {
        position: relative;
        display: flex;
        align-items: flex-start;
    }

    .app-checkbox.is-disabled {
        opacity: 0.75;
    }

    .app-checkbox--card {
        padding: var(--app-space-10xl);
        border: var(--app-hairline-height) solid var(--app-border);
        border-radius: var(--app-radius-2xl);
        outline-color: color-mix(in oklab, var(--app-primary) 25%, transparent);
        transition-property: background-color, border-color;
        transition-duration: var(--app-duration-standard);
        transition-timing-function: var(--app-ease-standard);
    }

    .app-checkbox--card:hover:not(.is-disabled, [data-state='checked'], :has(:focus-visible)) {
        border-color: var(--app-border-accented);
        background-color: color-mix(in oklab, var(--app-bg-elevated) 50%, transparent);
    }

    .app-checkbox--card[data-state='checked'] {
        border-color: color-mix(in oklab, var(--app-primary) 50%, transparent);
        background-color: color-mix(in oklab, var(--app-primary) 10%, transparent);
    }

    .app-checkbox--card:has(:focus-visible) {
        z-index: var(--app-z-local-raised);
        outline-style: solid;
        outline-width: var(--app-focus-ring-width);
    }

    .app-checkbox--card:not(.is-disabled):has(:focus-visible) {
        border-color: var(--app-primary);
    }

    .app-checkbox__container {
        display: flex;
        align-items: center;
        height: var(--app-checkbox-container-height, var(--app-control-icon-md));
    }

    .app-checkbox--sm .app-checkbox__container {
        height: var(--app-checkbox-container-height, var(--app-control-icon-sm));
    }

    .app-checkbox__base {
        width: var(--app-control-icon-sm);
        height: var(--app-control-icon-sm);
        overflow: hidden;
        border-radius: var(--app-radius-xs);
        box-shadow: inset 0 0 0 var(--app-hairline-height) var(--app-border-accented);
        outline-color: color-mix(in oklab, var(--app-primary) 25%, transparent);
    }

    .app-checkbox--sm .app-checkbox__base {
        width: var(--app-icon-size-xs);
        height: var(--app-icon-size-xs);
    }

    .app-checkbox--list .app-checkbox__base:focus-visible {
        outline-style: solid;
        outline-width: var(--app-focus-ring-width);
        box-shadow: inset 0 0 0 var(--app-hairline-height) var(--app-primary);
    }

    .app-checkbox__base:disabled {
        cursor: not-allowed;
    }

    .app-checkbox__indicator {
        display: flex;
        align-items: center;
        justify-content: center;
        width: 100%;
        height: 100%;
        background-color: var(--app-primary);
        color: var(--app-text-inverted);
    }

    .app-checkbox--neutral .app-checkbox__base {
        outline-color: color-mix(in oklab, var(--app-border-inverted) 25%, transparent);
    }

    .app-checkbox--neutral.app-checkbox--list .app-checkbox__base:focus-visible {
        box-shadow: inset 0 0 0 var(--app-hairline-height) var(--app-border-inverted);
    }

    .app-checkbox--neutral .app-checkbox__indicator {
        background-color: var(--app-bg-inverted);
    }

    .app-checkbox--xs .app-checkbox__base {
        width: var(--app-control-icon-xs);
        height: var(--app-control-icon-xs);
    }

    .app-checkbox__icon {
        flex-shrink: 0;
        width: var(--app-icon-size-xs);
        height: var(--app-icon-size-xs);
    }

    .app-checkbox--sm .app-checkbox__icon {
        width: var(--app-control-icon-xs);
        height: var(--app-control-icon-xs);
    }

    .app-checkbox--xs .app-checkbox__icon {
        width: var(--app-control-icon-2xs);
        height: var(--app-control-icon-2xs);
    }

    .app-checkbox__wrapper {
        width: 100%;
        margin-inline-start: var(--app-checkbox-wrapper-margin-start, var(--app-space-3xl));
        font-size: var(--app-font-size-sm);
        line-height: var(--app-line-height-sm);
    }

    .app-checkbox--sm .app-checkbox__wrapper {
        font-size: var(--app-font-size-xs);
        line-height: var(--app-line-height-xs);
    }

    .app-checkbox__label {
        display: var(--app-checkbox-label-display, block);
        align-items: center;
        min-inline-size: var(--app-checkbox-label-min-width, auto);
        min-block-size: var(--app-checkbox-label-min-height, auto);
        color: var(--app-text);
        font-size: var(--app-checkbox-label-size, inherit);
        font-weight: var(--app-checkbox-label-weight, var(--app-font-weight-medium));
        line-height: var(--app-checkbox-label-line-height, inherit);
    }

    .app-checkbox.is-disabled .app-checkbox__label {
        cursor: not-allowed;
    }

    .app-checkbox__description {
        margin-block-start: var(--app-checkbox-description-margin-top, 0);
        color: var(--app-text-muted);
        font-size: var(--app-checkbox-description-size, inherit);
        line-height: var(--app-checkbox-description-line-height, inherit);
    }
}
</style>
