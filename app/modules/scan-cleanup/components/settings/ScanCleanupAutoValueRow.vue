<template>
    <div
        class="scan-cleanup-auto-value-row"
        :class="slots.entry ? 'is-editable' : 'scan-cleanup-auto-value-summary'"
    >
        <span class="scan-cleanup-auto-value-label">{{ label }}</span>
        <div class="scan-cleanup-auto-value-controls">
            <div
                v-if="slots.entry"
                class="scan-cleanup-auto-value-entry"
            >
                <slot name="entry" />
            </div>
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
                        <AppIcon
                            name="i-ph-x"
                            aria-hidden="true"
                        />
                    </button>
                </AppTooltip>
            </span>
        </div>
    </div>
</template>

<script setup lang="ts">
const { label, state, valueText } = defineProps<{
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
    min-width: 0;
}

.scan-cleanup-auto-value-row.is-editable {
    display: grid;
    grid-template-columns: minmax(0, 1fr);
    gap: var(--app-space-md);
}

.scan-cleanup-auto-value-summary {
    display: flex;
    box-sizing: border-box;
    min-height: var(--app-scan-settings-affordance-height);
    flex-wrap: wrap;
    align-items: center;
    justify-content: space-between;
    gap: var(--app-space-sm);
}

.scan-cleanup-auto-value-label {
    min-width: 0;
    color: var(--app-text-toned);
    font-size: var(--app-text-size-secondary);
    font-weight: var(--app-font-weight-medium);
    line-height: var(--app-line-height-text);
    overflow-wrap: break-word;
}

.scan-cleanup-auto-value-controls {
    display: flex;
    min-width: 0;
    flex: none;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--app-space-sm) var(--app-space-3xl);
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
    color: var(--app-primary);
    font-size: var(--app-text-size-caption);
    font-weight: var(--app-font-weight-semibold);
    font-variant-numeric: tabular-nums;
}

/* Automatic is the quiet default: plain text, no chip. */
.scan-cleanup-auto-value-state.is-auto {
    background: transparent;
    padding-inline: 0;
    color: var(--app-text-dimmed);
    font-weight: var(--app-font-weight-medium);
}

.scan-cleanup-auto-value-state.is-mixed {
    background: var(--app-bg-elevated);
    color: var(--app-text-muted);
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
    outline: var(--app-hairline-height) solid var(--app-primary);
    outline-offset: var(--app-space-xs);

    @media (forced-colors: active) {
        outline: 2px solid Highlight;
        outline-offset: var(--app-space-xs);
    }
}

/* Compact stepper that shares the row with its state tag when space permits. */
.scan-cleanup-auto-value-entry {
    display: grid;
    min-width: min(100%, var(--app-crop-dialog-input-width));
    max-width: calc(var(--app-control-height-sm) * 5);
    flex: 1 1 var(--app-crop-dialog-input-width);
}

/* stylelint-disable-next-line media-feature-range-notation -- Support Safari versions without media range syntax. */
@media (max-width: 640px), (pointer: coarse) and (max-height: 500px) {
    html[data-shell-runtime='browser'] .scan-cleanup-auto-value-entry {
        min-width: 100%;
        max-width: none;
        flex-basis: 100%;
    }

    html[data-shell-runtime='browser'] .scan-cleanup-auto-value-state {
        height: auto;
        min-block-size: var(--app-compact-touch-target);
    }

    html[data-shell-runtime='browser'] .scan-cleanup-auto-value-reset {
        width: var(--app-compact-touch-target);
        height: var(--app-compact-touch-target);
    }
}
</style>
