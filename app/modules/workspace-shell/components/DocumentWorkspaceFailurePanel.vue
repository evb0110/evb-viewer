<template>
    <div
        class="workspace-host__loading"
        role="alert"
        aria-live="assertive"
    >
        <div class="failure-panel-content">
            <span class="failure-panel-title">
                {{ t('errors.workspace.loadTitle') }}
            </span>
            <p class="failure-panel-text">
                {{ description }}
            </p>
            <div class="failure-panel-actions">
                <AppButton
                    color="neutral"
                    variant="outline"
                    :label="t('common.retry')"
                    @click="emit('retry')"
                />
                <AppButton
                    color="neutral"
                    variant="outline"
                    :label="t('common.close')"
                    @click="emit('close')"
                />
            </div>
        </div>
    </div>
</template>

<script setup lang="ts">
defineProps<{ description: string }>();
const emit = defineEmits<{
    close: [];
    retry: [];
}>();
const { t } = useTypedI18n();
</script>

<style scoped>
.failure-panel-actions {
    display: flex;
    align-items: center;
    gap: var(--app-space-3xl);
}

.failure-panel-text {
    color: var(--app-text-muted);
    font-size: var(--app-font-size-sm);
    line-height: var(--app-line-height-sm);
}

.failure-panel-title {
    color: var(--app-text-highlighted);
    font-size: var(--app-font-size-sm);
    font-weight: var(--app-font-weight-medium);
    line-height: var(--app-line-height-sm);
}

.failure-panel-content {
    display: flex;
    flex-direction: column;
    align-items: center;
    gap: var(--app-space-9xl);
    max-width: var(--app-content-width-sm);
    padding-inline: var(--app-space-12xl);
    text-align: center;
}
</style>
