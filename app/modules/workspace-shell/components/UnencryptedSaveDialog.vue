<template>
    <AppModal
        :open="open"
        :title="t('errors.save.unencryptedTitle')"
        content-class="unencrypted-save-dialog"
        @update:open="handleOpenUpdate"
    >
        <template #description>
            <span class="app-visually-hidden">
                {{ t('errors.save.unencryptedDescription') }}
            </span>
        </template>

        <template #body>
            <div class="unencrypted-save-body">
                <p class="unencrypted-save-text">
                    {{ t('errors.save.unencryptedDescription') }}
                </p>
                <AppCheckbox
                    data-testid="unencrypted-save-dont-show-again"
                    :model-value="dontShowAgain"
                    :label="t('errors.save.unencryptedDontShowAgain')"
                    @update:model-value="handleDontShowAgainUpdate"
                />
            </div>
        </template>

        <template #footer>
            <AppButton
                data-testid="unencrypted-save-cancel"
                :label="t('common.cancel')"
                color="neutral"
                variant="outline"
                @click="emit('cancel')"
            />
            <AppButton
                data-testid="unencrypted-save-continue"
                :label="t('errors.save.unencryptedContinue')"
                color="primary"
                @click="emit('continue')"
            />
        </template>
    </AppModal>
</template>

<script setup lang="ts">
defineProps<{
    open: boolean;
    dontShowAgain: boolean;
}>();

const emit = defineEmits<{
    'update:open': [open: boolean];
    'update:dont-show-again': [value: boolean];
    continue: [];
    cancel: [];
}>();

const { t } = useTypedI18n();

function handleOpenUpdate(open: boolean) {
    emit('update:open', open);
}

function handleDontShowAgainUpdate(value: boolean | 'indeterminate') {
    emit('update:dont-show-again', value === true);
}
</script>

<style scoped>
.unencrypted-save-text {
    color: var(--app-text-muted);
    font-size: var(--app-font-size-sm);
    line-height: var(--app-line-height-sm);
}

.unencrypted-save-body {
    display: flex;
    flex-direction: column;
    gap: var(--app-space-12xl);
}
</style>
