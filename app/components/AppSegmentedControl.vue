<template>
    <div
        ref="group"
        class="app-segmented"
        :class="{
            'app-segmented--tabs': variant === 'tabs',
            'is-disabled': disabled,
        }"
        role="radiogroup"
        :aria-label="groupLabel"
        :aria-disabled="disabled ? 'true' : undefined"
    >
        <button
            v-for="(item, index) in items"
            :key="item.value"
            type="button"
            class="app-segmented-option"
            :class="{ 'is-selected': item.value === modelValue }"
            role="radio"
            :aria-label="item.ariaLabel ?? item.label"
            :aria-checked="item.value === modelValue"
            :disabled="disabled"
            :tabindex="item.value === modelValue || (!hasSelectedItem && index === 0) ? 0 : -1"
            v-bind="item.attrs"
            @click="select(item.value, $event.currentTarget)"
            @keydown="handleKeydown($event, index)"
        >
            {{ item.label }}
        </button>
    </div>
</template>

<script setup lang="ts">
import { handleRadioGroupKeydown, isElementDisabled } from '@app/utils/radioGroupKeyboard';

interface IAppSegmentedItem {
    ariaLabel?: string;
    /** Extra attributes for this option's button, such as a stable `data-*` hook. */
    attrs?: Record<string, string>;
    label: string;
    value: string;
}

const {
    disabled = false,
    groupLabel,
    items,
    modelValue,
    variant = 'group',
} = defineProps<{
    disabled?: boolean;
    groupLabel: string;
    items: readonly IAppSegmentedItem[];
    modelValue: string;
    variant?: 'group' | 'tabs';
}>();

const emit = defineEmits<{ 'update:modelValue': [value: string] }>();
const group = useTemplateRef<HTMLElement>('group');
const hasSelectedItem = computed(() => items.some((item) => item.value === modelValue));

function select(value: string, target?: EventTarget | null) {
    if (disabled || isElementDisabled(target)) {
        return;
    }
    emit('update:modelValue', value);
}

function handleKeydown(event: KeyboardEvent, index: number) {
    handleRadioGroupKeydown({
        count: items.length,
        disabled,
        event,
        group: group.value,
        index,
        onSelect: (nextIndex) => {
            const item = items[nextIndex];
            if (item) {
                select(item.value);
            }
        },
    });
}
</script>

<style lang="scss" scoped>
/* Scope changes the whole inspector. Mark it along the panel edge and
   reserve filled segments for values within the inspector. */
.app-segmented--tabs {
    border: 0;
    border-radius: 0;
    background: transparent;
}

.app-segmented--tabs .app-segmented-option {
    border-inline-start: 0;
    border-block-end: var(--app-drop-indicator-height) solid transparent;
    border-radius: 0;
}

.app-segmented--tabs .app-segmented-option:hover:not(:disabled, .is-selected) {
    border-block-end-color: var(--app-field-border);
    background: transparent;
}

.app-segmented--tabs .app-segmented-option.is-selected {
    border-block-end-color: var(--ui-primary);
    background: transparent;
}

.app-segmented--tabs .app-segmented-option.is-selected:disabled {
    border-block-end-color: var(--app-choice-selected-border);
}

@media (forced-colors: active) {
    .app-segmented--tabs .app-segmented-option {
        border-block-end: 0;
        padding-block-end: calc(var(--app-space-sm) + var(--app-drop-indicator-height));
    }

    .app-segmented--tabs .app-segmented-option.is-selected {
        border-block-end: var(--app-drop-indicator-height) solid currentcolor;
        padding-block-end: var(--app-space-sm);
    }

    .app-segmented--tabs .app-segmented-option.is-selected:disabled {
        border-block-end-color: currentcolor;
    }
}
</style>
