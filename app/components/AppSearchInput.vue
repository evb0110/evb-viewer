<template>
    <UInput
        ref="inputRef"
        v-model="model"
        class="app-search-input"
        :style="{ '--app-search-input-button-count': String(actionCount + 1) }"
        :ui="{ trailing: 'app-search-input-trailing' }"
    >
        <template
            v-if="model.length > 0"
            #trailing
        >
            <div class="app-search-input-actions">
                <slot name="actions" />
                <UButton
                    icon="i-ph-x"
                    variant="ghost"
                    color="neutral"
                    size="xs"
                    class="app-search-input-clear"
                    :aria-label="t('search.clearSearchLabel')"
                    @click="clear"
                />
            </div>
        </template>
    </UInput>
</template>

<script setup lang="ts">
interface IAppSearchInputExpose {
    focus: () => void;
}

const { actionCount = 0 } = defineProps<{
    /** Buttons the `actions` slot renders before Clear; the input reserves room for all of them. */
    actionCount?: number;
}>();
const model = defineModel<string>({ required: true });
const emit = defineEmits<{ cleared: [] }>();

const { t } = useTypedI18n();
const inputRef = useTemplateRef<{ inputRef: HTMLInputElement | null }>('inputRef');

function focus() {
    inputRef.value?.inputRef?.focus();
}

function clear() {
    model.value = '';
    emit('cleared');
    focus();
}

defineExpose<IAppSearchInputExpose>({ focus });
</script>

<style scoped>
/* Every trailing button is one fixed square, so the input reserves the whole
   cluster (buttons, gaps, inset) whether or not it is showing. The text box
   keeps one width while typing and text never runs under the buttons. UInput
   forwards `style` to the input, which carries the button count. */
.app-search-input {
    --app-search-input-button-size: var(--app-control-height-xs);
    --app-search-input-button-gap: var(--app-space-3xs);
    --app-search-input-trailing-inset: var(--app-space-xs);
}

/* stylelint-disable-next-line media-feature-range-notation -- Support Safari versions without media range syntax. */
@media (max-width: 640px), (pointer: coarse) {
    html[data-shell-runtime='browser'] .app-search-input {
        --app-search-input-button-size: var(--app-compact-touch-target);
    }
}

.app-search-input :deep([data-slot='base']) {
    --app-search-input-button-track: calc(var(--app-search-input-button-size) + var(--app-search-input-button-gap));
    --app-search-input-cluster-size: calc(var(--app-search-input-button-count, 1) * var(--app-search-input-button-track));

    padding-inline-end: calc(
        var(--app-search-input-cluster-size) + 2 * var(--app-search-input-trailing-inset) - var(--app-search-input-button-gap)
    );
}

/* stylelint-disable-next-line media-feature-range-notation -- Support Safari versions without media range syntax. */
@media (max-width: 640px), (pointer: coarse) {
    html[data-shell-runtime='browser'] .app-search-input :deep([data-slot='base']) {
        min-block-size: var(--app-compact-touch-target);
    }
}

/* The buttons render only once there is a query, so an empty field gives the
   placeholder the whole width instead of clipping it on narrow phones. */
.app-search-input :deep([data-slot='base']:placeholder-shown) {
    padding-inline-end: var(--app-search-input-trailing-inset);
}

.app-search-input :deep(.app-search-input-trailing) {
    padding-inline-end: var(--app-search-input-trailing-inset);
}

.app-search-input-actions {
    display: flex;
    align-items: center;
    gap: var(--app-search-input-button-gap);
}

.app-search-input-actions :deep(button) {
    justify-content: center;
    inline-size: var(--app-search-input-button-size);
    min-inline-size: var(--app-search-input-button-size);
    padding-inline: 0;
}

/* stylelint-disable-next-line media-feature-range-notation -- Support Safari versions without media range syntax. */
@media (max-width: 640px), (pointer: coarse) {
    html[data-shell-runtime='browser'] .app-search-input-actions :deep(button) {
        min-block-size: var(--app-search-input-button-size);
    }
}
</style>
