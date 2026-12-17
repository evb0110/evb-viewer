<template>
    <div
        class="scan-cleanup-setting-label"
        :class="{
            'has-affordances': hasAffordances(),
            'has-single-reset': hasSingleResetAffordance(),
        }"
    >
        <div
            class="scan-cleanup-setting-label-text"
            :class="{ 'reserves-override-marker': Boolean(control && !overridden) }"
        >
            <h3
                v-if="asHeading"
                :id="labelId"
                class="app-inspector-title scan-cleanup-setting-label-title"
            >
                {{ label }}
            </h3>
            <span
                v-else
                :id="labelId"
                class="scan-cleanup-setting-label-name"
                >{{ label }}</span
            >
            <span
                v-if="overridden"
                class="scan-cleanup-setting-label-dot"
                role="img"
                :data-override-marker="control"
                :aria-label="t('scanCleanup.settings.override')"
            />
        </div>
        <span
            v-if="hasAffordances()"
            class="scan-cleanup-setting-label-affordances"
        >
            <span
                v-if="mixed"
                class="scan-cleanup-setting-label-mixed"
                >{{ t('scanCleanup.settings.mixed') }}</span
            >
            <!-- Reset keeps its slot while there is nothing to reset, and any
                 slotted control stays last, so an override appearing never
                 moves the control the pointer is on. -->
            <AppTooltip
                v-if="overridden"
                :text="t('scanCleanup.settings.resetToDocument')"
                usefulness="always"
            >
                <AppButton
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
            <span
                v-else-if="control"
                class="scan-cleanup-setting-label-reset-slot"
                aria-hidden="true"
                data-reset-slot
            />
            <slot />
        </span>
    </div>
</template>

<script setup lang="ts">
const {
    asHeading = false,
    control,
    label,
    labelId,
    mixed = false,
    overridden = false,
} = defineProps<{
    /** Renders the label as a section heading (`.app-inspector-title`) instead of a row label. */
    asHeading?: boolean;
    /** Names a control that can carry a page override, and so has a Reset slot. */
    control?: string;
    label: string;
    /** Optional DOM id placed on the label text, for `aria-labelledby` on custom triggers. */
    labelId?: string;
    mixed?: boolean;
    overridden?: boolean;
}>();
const emit = defineEmits<{ reset: [] }>();
const slots = useSlots();
const { t } = useTypedI18n();

function hasAffordances() {
    return Boolean(mixed || overridden || control || slots.default);
}

function hasSingleResetAffordance() {
    return Boolean((control || overridden) && !mixed && !slots.default);
}
</script>

<style scoped>
/* A field's name on the left, its affordances (mixed, reset, optional slot) on
   the right; wraps cleanly inside narrow label columns and long translations. */
.scan-cleanup-setting-label {
    display: flex;
    min-width: 0;
    flex-wrap: wrap;
    align-items: center;
    justify-content: space-between;
    gap: var(--app-space-3xs) var(--app-space-sm);
    color: var(--app-text-toned);
    font-size: var(--app-text-size-secondary);
    font-weight: var(--app-font-weight-medium);
    line-height: var(--app-line-height-text);
}

.scan-cleanup-setting-label.has-affordances {
    min-height: var(--app-control-height-xs);
}

/* Keep a standalone reset slot or button beside wrapped labels instead of
   dropping onto an orphan line, while wider mixed/slotted affordances still
   wrap below instead of squeezing narrow labels. */
.scan-cleanup-setting-label.has-single-reset {
    flex-wrap: nowrap;
}

.scan-cleanup-setting-label-text,
.scan-cleanup-setting-label-affordances {
    display: inline-flex;
    min-width: 0;
    align-items: center;
    gap: var(--app-space-sm);
}

.scan-cleanup-setting-label-text {
    flex: 1 1 auto;
}

/* Reserve the override dot and its gap before an override exists so toggling
   the marker never changes how the label wraps. */
.scan-cleanup-setting-label-text.reserves-override-marker {
    box-sizing: border-box;
    padding-inline-end: calc(var(--app-space-md) + var(--app-space-sm));
}

.scan-cleanup-setting-label-name,
.scan-cleanup-setting-label-title {
    min-width: 0;
    overflow-wrap: break-word;
}

.scan-cleanup-setting-label-title {
    margin: 0;
}

.scan-cleanup-setting-label-affordances {
    flex: none;
    max-width: 100%;
}

/* An empty Reset slot is the size of the xs square button it stands for. */
.scan-cleanup-setting-label-reset-slot {
    width: var(--app-control-height-xs);
    height: var(--app-control-height-xs);
    flex: none;
}

.scan-cleanup-setting-label-dot {
    width: var(--app-space-md);
    height: var(--app-space-md);
    flex: none;
    border-radius: var(--app-radius-full);
    background: var(--app-primary);
}

.scan-cleanup-setting-label-mixed {
    color: var(--app-text-dimmed);
    font-size: var(--app-text-size-caption);
    font-weight: var(--app-font-weight-medium);
    overflow-wrap: break-word;
}
</style>
