<template>
    <div class="scan-cleanup-auto-value-row">
        <div class="scan-cleanup-auto-value-header">
            <span>{{ label }}</span>
            <span
                v-if="state === 'auto'"
                class="scan-cleanup-auto-value-state is-auto"
                data-auto-value-state="auto"
            >
                {{ t('scanCleanup.settings.automatic') }}
            </span>
            <span
                v-else
                class="scan-cleanup-auto-value-state"
                :class="{ 'is-mixed': state === 'mixed' }"
                :data-auto-value-state="state"
            >
                <span>{{ state === 'mixed' ? mixedLabel : (valueText ?? t('scanCleanup.settings.manual')) }}</span>
                <AppTooltip
                    v-if="state === 'manual'"
                    :text="t('scanCleanup.settings.returnToAutomatic')"
                    usefulness="always"
                >
                    <button
                        type="button"
                        class="scan-cleanup-auto-value-reset"
                        :aria-label="t('scanCleanup.settings.returnToAutomatic')"
                        @click="emit('reset')"
                    >
                        <UIcon
                            name="i-ph-x"
                            aria-hidden="true"
                        />
                    </button>
                </AppTooltip>
            </span>
        </div>
        <div
            v-if="slots.entry"
            class="scan-cleanup-auto-value-entry"
        >
            <slot name="entry" />
        </div>
    </div>
</template>

<script setup lang="ts">
defineProps<{
    label: string;
    state: 'auto' | 'manual' | 'mixed';
    valueText?: string | undefined;
}>();
const emit = defineEmits<{ reset: [] }>();
const slots = useSlots();
const { t } = useTypedI18n();
const mixedLabel = computed(() => t('scanCleanup.settings.mixed').replace(/^—\s*/, ''));
</script>

<style scoped>
.scan-cleanup-auto-value-row {
    display: grid;
    gap: var(--app-space-sm);
}

.scan-cleanup-auto-value-header {
    display: flex;
    box-sizing: border-box;
    min-width: 0;
    min-height: var(--app-scan-settings-affordance-height);
    align-items: center;
    justify-content: space-between;
    gap: var(--app-space-sm);
    color: var(--ui-text-toned);
    font-size: var(--app-text-size-secondary);
    font-weight: var(--app-font-weight-medium);
    line-height: var(--app-line-height-text);
}

/* The automatic and manual tags are the same box: only the manual one carries a
   reset button, and that must not make the row taller when deskew is set. */
.scan-cleanup-auto-value-state {
    display: inline-flex;
    box-sizing: border-box;
    min-width: 0;
    height: var(--app-scan-settings-affordance-height);
    flex: none;
    align-items: center;
    gap: var(--app-space-xs);
    border-radius: var(--app-radius-full);
    background: var(--app-accent-soft-bg);
    padding-inline: var(--app-space-3xl);
    color: var(--ui-primary);
    font-size: var(--app-text-size-caption);
    font-weight: var(--app-font-weight-semibold);
    font-variant-numeric: tabular-nums;
}

/* Automatic is the quiet default: plain text, no chip. */
.scan-cleanup-auto-value-state.is-auto {
    background: transparent;
    padding-inline: 0;
    color: var(--ui-text-dimmed);
    font-weight: var(--app-font-weight-medium);
}

.scan-cleanup-auto-value-state.is-mixed {
    background: var(--ui-bg-elevated);
    color: var(--ui-text-muted);
}

.scan-cleanup-auto-value-reset {
    display: inline-grid;
    width: var(--app-icon-size-xs);
    height: var(--app-icon-size-xs);
    place-items: center;
    border: 0;
    background: transparent;
    color: inherit;
    cursor: pointer;
    padding: 0;
}

.scan-cleanup-auto-value-reset:focus-visible {
    border-radius: var(--app-radius-full);
    outline: var(--app-hairline-height) solid var(--ui-primary);
    outline-offset: var(--app-space-xs);
}

/* The entry spans the row, like every other control in the rail. */
.scan-cleanup-auto-value-entry {
    display: grid;
    min-width: 0;
}
</style>
