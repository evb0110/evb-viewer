<template>
    <div class="combine-option">
        <AppSwitch
            :model-value="modelValue"
            size="sm"
            :label="t('combinePdf.matchImagePageWidths')"
            :description="t('combinePdf.matchImagePageWidthsHint')"
            :disabled="disabled"
            data-combine-match-image-widths
            @update:model-value="emit('update:modelValue', $event)"
        />
        <p
            v-if="showHint"
            class="combine-actions-note"
            >{{ t('combinePdf.outputHint') }}</p
        >
    </div>
</template>

<script setup lang="ts">
defineProps<{ modelValue: boolean; disabled: boolean; showHint?: boolean }>();
const emit = defineEmits<{ 'update:modelValue': [value: boolean] }>();
const { t } = useTypedI18n();
</script>

<style scoped>
.combine-option {
    flex-shrink: 0;
    border-top: 1px solid var(--app-start-row-divider);
    padding: var(--app-start-footer-padding);
}

.combine-actions-note {
    margin: var(--app-space-3xl) 0 0;
    color: var(--app-text-muted);
    font-size: var(--app-text-size-kicker);
    line-height: var(--app-line-height-body);
}

/* stylelint-disable-next-line media-feature-range-notation -- Support Safari versions without media range syntax. */
@media (max-width: 640px), (pointer: coarse) {
    html[data-shell-runtime='browser'] .combine-option {
        & :deep(label[data-slot='label']) {
            display: flex;
            min-block-size: var(--app-compact-touch-target);
            align-items: center;
        }
    }
}
</style>
