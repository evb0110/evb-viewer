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

<style lang="scss" scoped>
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

    @include transition-properties($ease-standard, background-color, border-color);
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
    --document-thumbnail-page-shadow: 0 0 0 2px var(--ui-text), var(--app-document-page-shadow);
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
    --document-thumbnail-page-shadow: 0 0 0 2px var(--ui-primary), var(--app-document-page-shadow);

    background: color-mix(in oklab, var(--ui-bg) 65%, var(--ui-primary) 12%);
}

.document-thumbnail-item.is-disabled:hover {
    --document-thumbnail-action-opacity: var(--app-opacity-disabled);
    --document-thumbnail-action-active-opacity: var(--app-opacity-disabled);
}

.document-thumbnail-item__frame {
    display: grid;

    /* Size the cell from the slot, not the raster's intrinsic dimensions.
       Allow shrinking within the fixed row height while a sidebar resize drag
       defers thumbnail relayout until pointer release. */
    grid-template: minmax(0, 1fr) / minmax(0, 1fr);
    box-sizing: border-box;
    width: 100%;
    min-height: 0;
    flex: 0 1 auto;
    place-items: center;
}

.document-thumbnail-item__label {
    display: block;
    min-height: var(--app-thumbnail-min-label-height);
    flex: 0 0 auto;
    color: var(--ui-text-muted);
    white-space: nowrap;
    font-size: var(--app-sidebar-caption-font-size);
    line-height: var(--app-thumbnail-min-label-height);
    font-variant-numeric: tabular-nums;
}

.document-thumbnail-item.is-current .document-thumbnail-item__label,
.document-thumbnail-item.is-selected .document-thumbnail-item__label {
    color: var(--ui-text);
}

.document-thumbnail-item.is-current .document-thumbnail-item__label {
    font-weight: 600;
}
</style>
