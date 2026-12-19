<template>
    <component
        :is="tag"
        class="document-thumbnail-item"
        data-document-thumbnail-item
        :class="{
            'is-current': current,
            'is-disabled': disabled,
            'is-selected': selected,
        }"
        :disabled="tag === 'button' ? disabled : undefined"
        :type="tag === 'button' ? 'button' : undefined"
        :aria-current="current ? 'page' : undefined"
    >
        <slot name="overlay" />
        <span
            class="document-thumbnail-item__frame"
            data-document-thumbnail-frame
            :style="aspectRatio === undefined ? undefined : { aspectRatio }"
        >
            <slot />
        </span>
        <span
            class="document-thumbnail-item__label"
            :role="selected !== undefined ? 'gridcell' : undefined"
            data-document-thumbnail-label
        >
            <slot name="label" />
        </span>
    </component>
</template>

<script setup lang="ts">
const {
    aspectRatio = undefined,
    current = false,
    selected = undefined,
    tag = 'button',
    disabled = false,
} = defineProps<{
    aspectRatio?: string | undefined;
    current?: boolean | undefined;
    selected?: boolean | undefined;
    tag?: 'button' | 'div' | undefined;
    disabled?: boolean | undefined;
}>();
</script>

<style scoped>
.document-thumbnail-item {
    --document-thumbnail-page-shadow: var(--app-document-page-shadow);
    --document-thumbnail-action-opacity: 0;

    position: relative;
    display: flex;
    box-sizing: border-box;
    width: 100%;
    flex-direction: column;
    gap: var(--app-thumbnail-row-gap);
    align-items: center;
    padding: var(--app-sidebar-row-padding-block);
    border: 1px solid transparent;
    border-radius: var(--app-thumbnail-row-radius);
    cursor: pointer;
    contain: layout paint;
    transition:
        background-color var(--app-transition-standard),
        border-color var(--app-transition-standard);
}

.document-thumbnail-item:hover {
    --document-thumbnail-action-opacity: 1;

    background: var(--app-sidebar-control-hover-bg);
}

@media (hover: none) {
    .document-thumbnail-item {
        --document-thumbnail-action-opacity: 1;
    }
}

.document-thumbnail-item.is-current {
    --document-thumbnail-page-shadow: 0 0 0 2px var(--app-text), var(--app-document-page-shadow);
}

.document-thumbnail-item.is-disabled {
    cursor: default;
    pointer-events: none;
}

.document-thumbnail-item.is-disabled:not(.is-selected):hover {
    background: transparent;
}

.document-thumbnail-item.is-selected {
    --document-thumbnail-action-opacity: 1;
    --document-thumbnail-page-shadow: 0 0 0 2px var(--app-primary), var(--app-document-page-shadow);

    background: color-mix(in oklab, var(--app-bg) 65%, var(--app-primary) 12%);
}

.document-thumbnail-item.is-disabled:hover {
    --document-thumbnail-action-opacity: var(--app-opacity-disabled);
    --document-thumbnail-action-active-opacity: var(--app-opacity-disabled);
}

.document-thumbnail-item__frame {
    display: grid;

    /* Size the cell from the slot, not the raster's intrinsic dimensions. */
    grid-template: minmax(0, 1fr) / minmax(0, 1fr);
    box-sizing: border-box;
    width: 100%;
    min-height: 0;
    flex: 0 0 auto;
    place-items: center;
}

.document-thumbnail-item__label {
    display: block;
    min-height: var(--app-thumbnail-min-label-height);
    flex: 0 0 auto;
    color: var(--app-text-muted);
    white-space: nowrap;
    font-size: var(--app-sidebar-caption-font-size);
    line-height: var(--app-thumbnail-min-label-height);
    font-variant-numeric: tabular-nums;
}

.document-thumbnail-item.is-current .document-thumbnail-item__label,
.document-thumbnail-item.is-selected .document-thumbnail-item__label {
    color: var(--app-text);
}

.document-thumbnail-item.is-current .document-thumbnail-item__label {
    font-weight: 600;
}

/* The reader places metadata alongside the page. Only the measured frame and
   a three-line minimum determine its stride, including before labels arrive. */
.document-thumbnail-item.is-inline {
    --document-thumbnail-page-shadow: var(--app-document-page-shadow);

    flex-direction: row;
    gap: 0 var(--app-space-6xl);
    min-height: calc(4rem + 2 * var(--app-space-6xl));
    padding: var(--app-space-6xl) var(--app-sidebar-content-padding);
    text-align: start;
    border-radius: var(--app-control-radius);
}

.document-thumbnail-item.is-inline .document-thumbnail-item__frame {
    width: var(--document-thumbnail-preview-width);
}

.document-thumbnail-item.is-inline .document-thumbnail-item__label {
    flex: 1 1 0%;
    container-type: inline-size;
    min-inline-size: 0;
    display: flex;
    flex-direction: column;
    gap: var(--app-space-3xs);
    line-height: 1.4;
}

.document-thumbnail-item.is-inline.is-selected {
    background: var(--app-choice-selected-bg);
}

.document-thumbnail-item.is-inline.is-current {
    --document-thumbnail-action-opacity: 1;

    background: var(--app-control-active-bg);
}

.document-thumbnail-item.is-inline.is-current::before {
    content: '';
    position: absolute;
    inset-block: 0;
    inset-inline-start: 0;
    border-inline-start: var(--app-focus-ring-width) solid var(--app-primary);
}

.document-thumbnail-item.is-inline:is(.is-current, .is-selected):hover {
    background: var(--app-control-active-hover-bg);
}

@media (forced-colors: active) {
    .document-thumbnail-item.is-inline.is-current::before {
        border-color: currentcolor;
    }

    .document-thumbnail-item.is-inline.is-selected {
        border: var(--app-hairline-height) dashed currentcolor;
    }
}
</style>
