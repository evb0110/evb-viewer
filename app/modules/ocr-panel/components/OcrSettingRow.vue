<template>
    <div class="ocr-setting">
        <div class="ocr-setting-row">
            <label :for="id">{{ label }}</label>
            <AppSelect
                :id="id"
                v-model="model"
                class="ocr-choice"
                content-class="ocr-choice-menu"
                :aria-label="label"
                :aria-describedby="help ? descriptionId : undefined"
                :items="items"
                :content="content"
                wrap-value
            />
        </div>
        <p
            v-if="help"
            :id="descriptionId"
            class="ocr-setting-help"
        >
            {{ help }}
        </p>
    </div>
</template>

<script setup lang="ts" generic="TValue extends string">
const { label, items, content } = defineProps<{
    label: string;
    items: readonly { readonly value: TValue; readonly label: string; readonly help?: string }[];
    content?: Record<string, unknown>;
}>();
const model = defineModel<TValue>({ required: true });
const id = useId();
const descriptionId = useId();
const help = computed(() => items.find((item) => item.value === model.value)?.help);
</script>

<style scoped>
.ocr-setting {
    border-block-start: var(--app-hairline-height) solid var(--app-border);
}

.ocr-setting-row {
    position: relative;
    display: flex;
    align-items: stretch;
    min-block-size: var(--app-compact-list-row-height);
    font-size: var(--app-text-size-body);
    color: var(--app-text-highlighted);
}

.ocr-setting-row label {
    display: flex;
    align-items: center;
    flex: 1 1 auto;
    min-inline-size: min-content;
    padding-inline-end: var(--app-space-6xl);
    font-weight: var(--app-font-weight-semibold);
    cursor: pointer;
}

.ocr-setting-row :deep(.ocr-choice) {
    position: static;
    flex: 0 1 auto;
    max-inline-size: 69%;
    min-inline-size: 0;
    padding: var(--app-space-3xl) var(--app-space-17xl) var(--app-space-3xl) 0;
    border-radius: 0;
    background: transparent;
    box-shadow: none;
    font-size: inherit;
    cursor: pointer;
}

/* Reka opens on pointer events, which an associated label does not forward. */
.ocr-setting-row :deep(.ocr-choice::before) {
    content: '';
    position: absolute;
    inset: 0;
}

.ocr-setting-row :deep(.ocr-choice [data-slot='value']) {
    text-align: end;
    overflow-wrap: anywhere;
}

.ocr-setting-row :deep(.ocr-choice .app-select__trailing) {
    padding-inline-end: 0;
    color: var(--app-text-muted);
}

.ocr-setting-row :deep(.ocr-choice .app-select__icon) {
    inline-size: var(--app-icon-size-sm);
    block-size: var(--app-icon-size-sm);
}

.ocr-setting-row:has(:focus-visible) {
    outline: var(--app-drop-indicator-height) solid var(--app-primary);
    outline-offset: calc(-1 * var(--app-drop-indicator-height));
}

.ocr-setting-row :deep(.ocr-choice:focus-visible) {
    outline: none;
}

.ocr-setting-row:hover,
.ocr-setting-row:has([data-state='open']) {
    background: var(--app-chrome-subtle-hover);
}

/* Short values such as "Off" must not constrain the other choices. */
:global(.ocr-choice-menu) {
    width: max-content;
    min-width: var(--reka-select-trigger-width);
    max-width: min(var(--app-ocr-dialog-max-width), var(--app-overlay-viewport-width));
}

:global(.ocr-choice-menu .app-select-content__item-label) {
    white-space: normal;
    overflow-wrap: anywhere;
}

.ocr-setting-help {
    margin: calc(-1 * var(--app-space-sm)) 0 var(--app-space-12xl);
    color: var(--app-text-muted);
    font-size: var(--app-text-size-meta);
    line-height: var(--app-line-height-base);
    overflow-wrap: anywhere;
}

@container ocr-dialog (width <= 25rem) {
    .ocr-setting-row {
        font-size: var(--app-text-size-body-sm);
    }

    .ocr-setting-row label {
        min-inline-size: min(40%, 7em);
        overflow-wrap: anywhere;
    }

    .ocr-setting-row :deep(.ocr-choice) {
        min-inline-size: var(--app-compact-touch-target);
        max-inline-size: 64%;
        padding-inline-end: var(--app-space-15xl);
    }
}
</style>
