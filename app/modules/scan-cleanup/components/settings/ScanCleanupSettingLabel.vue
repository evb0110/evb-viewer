<template>
    <div class="scan-cleanup-setting-label">
        <span class="scan-cleanup-setting-label-text">
            <span>{{ label }}</span>
            <span
                v-if="overridden"
                class="scan-cleanup-setting-label-dot"
                role="img"
                :data-override-marker="control"
                :aria-label="t('scanCleanup.settings.override')"
            />
        </span>
        <span class="scan-cleanup-setting-label-affordances">
            <span
                v-if="mixed"
                class="scan-cleanup-setting-label-mixed"
                >{{ t('scanCleanup.settings.mixed') }}</span
            >
            <slot />
            <AppTooltip
                v-if="overridden"
                :text="t('scanCleanup.settings.resetToDocument')"
                usefulness="always"
            >
                <UButton
                    type="button"
                    color="neutral"
                    variant="ghost"
                    size="xs"
                    square
                    icon="i-ph-arrow-u-up-left"
                    :data-reset-override="control"
                    :aria-label="t('scanCleanup.settings.resetToDocument')"
                    @click="emit('reset')"
                />
            </AppTooltip>
        </span>
    </div>
</template>

<script setup lang="ts">
defineProps<{
    control?: string;
    label: string;
    mixed?: boolean;
    overridden?: boolean;
}>();
const emit = defineEmits<{reset: []}>();
const {t} = useTypedI18n();
</script>

<style scoped>
/* A field's name on the left, its affordances (mixed, link, reset) on the
   right; the row keeps the height of those buttons whether or not they show. */
.scan-cleanup-setting-label {
    display: flex;
    min-width: 0;
    min-height: var(--app-control-height-xs);
    align-items: center;
    justify-content: space-between;
    gap: var(--app-space-sm);
    color: var(--ui-text-toned);
    font-size: var(--app-text-size-secondary);
    font-weight: var(--app-font-weight-medium);
    line-height: var(--app-line-height-text);
}

.scan-cleanup-setting-label-text,
.scan-cleanup-setting-label-affordances {
    display: inline-flex;
    min-width: 0;
    align-items: center;
    gap: var(--app-space-sm);
}

.scan-cleanup-setting-label-affordances {
    flex: none;
}

.scan-cleanup-setting-label-dot {
    width: var(--app-space-md);
    height: var(--app-space-md);
    flex: none;
    border-radius: var(--app-radius-full);
    background: var(--ui-primary);
}

.scan-cleanup-setting-label-mixed {
    color: var(--ui-text-dimmed);
    font-size: var(--app-text-size-caption);
    font-weight: var(--app-font-weight-medium);
}
</style>
