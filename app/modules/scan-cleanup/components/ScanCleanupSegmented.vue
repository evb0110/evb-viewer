<template>
    <div
        ref="group"
        class="scan-cleanup-segmented"
        role="radiogroup"
        :aria-label="groupLabel"
    >
        <button
            v-for="(item, index) in items"
            :key="item.value"
            type="button"
            class="scan-cleanup-segmented-option"
            :class="{ 'is-selected': item.value === modelValue }"
            role="radio"
            :aria-label="item.ariaLabel ?? item.label"
            :aria-checked="item.value === modelValue"
            :disabled="disabled"
            :tabindex="item.value === modelValue || (!hasSelectedItem && index === 0) ? 0 : -1"
            v-bind="item.attrs"
            @click="select(item.value)"
            @keydown="handleKeydown($event, index)"
        >
            {{ item.label }}
        </button>
    </div>
</template>

<script setup lang="ts">
interface IScanCleanupSegmentedItem {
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
} = defineProps<{
    disabled?: boolean;
    groupLabel: string;
    items: readonly IScanCleanupSegmentedItem[];
    modelValue: string;
}>();

const emit = defineEmits<{ 'update:modelValue': [value: string] }>();
const group = useTemplateRef<HTMLElement>('group');
const hasSelectedItem = computed(() => items.some((item) => item.value === modelValue));

function select(value: string) {
    if (disabled) {
        return;
    }
    emit('update:modelValue', value);
}

function focusOption(index: number) {
    const count = items.length;
    if (count === 0) {
        return;
    }
    const boundedIndex = (index + count) % count;
    const item = items[boundedIndex];
    if (!item) {
        return;
    }
    select(item.value);
    void nextTick(() => group.value?.querySelectorAll<HTMLButtonElement>('[role="radio"]')[boundedIndex]?.focus());
}

function handleKeydown(event: KeyboardEvent, index: number) {
    if (disabled) {
        return;
    }
    if (event.key === 'ArrowLeft' || event.key === 'ArrowUp') {
        event.preventDefault();
        focusOption(index - 1);
    } else if (event.key === 'ArrowRight' || event.key === 'ArrowDown') {
        event.preventDefault();
        focusOption(index + 1);
    } else if (event.key === 'Home') {
        event.preventDefault();
        focusOption(0);
    } else if (event.key === 'End') {
        event.preventDefault();
        focusOption(items.length - 1);
    }
}
</script>

<style lang="scss" scoped>
/* Options share one row while they fit and wrap rather than clip, so every
   choice stays visible in a narrow rail or a longer language. The track has the
   height and fill of the zoom group beside it in the preview header. */
.scan-cleanup-segmented {
    display: flex;
    box-sizing: border-box;
    min-height: calc(var(--app-control-height-sm) + 2 * var(--app-hairline-height));
    flex-wrap: wrap;
    gap: var(--app-space-3xs);
    border: var(--app-hairline-height) solid var(--app-toolbar-group-border);
    border-radius: var(--app-toolbar-segmented-radius);
    background: var(--app-toolbar-group-bg);
    padding: var(--app-space-3xs);
}

.scan-cleanup-segmented-option {
    min-width: 0;
    flex: 1 0 auto;
    border: 0;
    border-radius: var(--app-radius-md);
    background: transparent;
    padding: var(--app-space-xs) var(--app-space-3xl);
    color: var(--app-toolbar-control-inactive-fg);
    font-size: var(--app-text-size-body-sm);
    font-weight: var(--app-font-weight-medium);
    font-variant-numeric: tabular-nums;
    line-height: var(--app-line-height-text);
    white-space: nowrap;
    cursor: pointer;
    transition:
        background-color var(--app-transition-fast),
        box-shadow var(--app-transition-fast),
        color var(--app-transition-fast);
}

.scan-cleanup-segmented-option:hover:not(:disabled, .is-selected) {
    background: var(--app-toolbar-control-hover-bg);
    color: var(--ui-text);
}

/* The selected option is pressed in, as every grouped choice is (`.app-choice`);
   an inset ring keeps the option's size. */
.scan-cleanup-segmented-option.is-selected {
    background: var(--app-choice-selected-bg);
    box-shadow: inset 0 0 0 var(--app-hairline-height) var(--app-choice-selected-border);
    color: var(--ui-text-highlighted);
}

.scan-cleanup-segmented-option:focus-visible {
    outline: var(--app-hairline-height) solid var(--ui-primary);
    outline-offset: var(--app-hairline-height);

    @include app.focus-ring-forced-colors(var(--app-hairline-height));
}

.scan-cleanup-segmented-option:disabled {
    cursor: not-allowed;
    opacity: var(--app-opacity-disabled);
}
</style>
