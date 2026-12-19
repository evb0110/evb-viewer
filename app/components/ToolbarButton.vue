<template>
    <AppTooltip :delay-duration="1200">
        <AppButton
            type="button"
            class="toolbar-btn"
            :class="{
                'toolbar-btn--segmented': variant === 'segmented',
                'is-active': active,
                'is-loading': loading,
            }"
            :disabled="disabled"
            :icon="slots.default != null ? undefined : icon"
            :loading="loading"
            loading-icon="i-ph-circle-notch"
            variant="ghost"
            color="neutral"
            square
            :aria-label="tooltip"
            :aria-pressed="active"
            @click="handleClick"
        >
            <span
                v-if="slots.default != null && !loading"
                class="toolbar-btn__icon"
            >
                <slot />
            </span>
        </AppButton>

        <template #content>
            <span class="toolbar-tooltip-label">{{ tooltip }}</span>
            <span
                v-if="shortcutLabel"
                class="toolbar-tooltip-shortcut"
                aria-hidden="true"
            >
                {{ shortcutLabel }}
            </span>
        </template>
    </AppTooltip>
</template>

<script setup lang="ts">
const {
    icon,
    tooltip,
    shortcut = '',
    active = undefined,
    disabled = false,
    loading = false,
    variant = 'default',
} = defineProps<{
    /** Unused when the default slot draws the icon. */
    icon?: string;
    tooltip: string;
    shortcut?: string;
    active?: boolean;
    disabled?: boolean;
    loading?: boolean;
    variant?: 'default' | 'segmented';
}>();

const emit = defineEmits<{ click: [] }>();

const slots = useSlots();
const shortcutLabel = computed(() => shortcut.trim());

function handleClick() {
    emit('click');
}
</script>

<style scoped>
.toolbar-btn__icon {
    width: var(--app-toolbar-icon-size);
    height: var(--app-toolbar-icon-size);
}

.toolbar-btn {
    --app-button-icon-size: var(--app-toolbar-icon-size);

    display: flex;
    align-items: center;
    justify-content: center;
    width: var(--toolbar-control-height, var(--app-toolbar-control-size));
    height: var(--toolbar-control-height, var(--app-toolbar-control-size));
    padding: var(--app-toolbar-button-padding);
    border: 1px solid transparent;
    border-radius: var(--app-toolbar-button-radius);
    background: transparent;
    color: var(--app-toolbar-control-inactive-fg);
    cursor: pointer;
    transition:
        background-color var(--app-transition-fast),
        border-color var(--app-transition-fast),
        color var(--app-transition-fast),
        box-shadow var(--app-transition-fast);
}

.toolbar-btn--segmented {
    width: var(--toolbar-segmented-button-width, var(--toolbar-control-height, var(--app-toolbar-control-size)));
    min-width: var(--toolbar-segmented-button-width, auto);
    max-width: var(--toolbar-segmented-button-width, none);
    height: var(--toolbar-control-height, var(--app-toolbar-control-size));
    border-radius: 0;
    border-start-start-radius: var(--toolbar-segmented-radius-start, 0);
    border-end-start-radius: var(--toolbar-segmented-radius-start, 0);
    border-start-end-radius: var(--toolbar-segmented-radius-end, 0);
    border-end-end-radius: var(--toolbar-segmented-radius-end, 0);
}

.toolbar-btn:hover {
    background: var(--app-toolbar-control-hover-bg);
    border-color: var(--app-toolbar-control-hover-border);
    color: var(--app-toolbar-control-hover-fg);
}

.toolbar-btn.is-active {
    background: var(--app-toolbar-control-active-bg);
    border-color: var(--app-toolbar-control-active-border);
    box-shadow: var(--app-toolbar-control-active-shadow);
    color: var(--app-primary);
}

.toolbar-btn.is-active:hover {
    background: var(--app-toolbar-control-active-hover-bg);
    border-color: var(--app-toolbar-control-active-hover-border);
}

.toolbar-btn:focus {
    outline: none;
}

.toolbar-btn:focus-visible {
    position: relative;
    z-index: var(--app-z-local-raised);
    outline: none;
    box-shadow: inset 0 0 0 var(--app-hairline-height) var(--app-toolbar-focus-ring);

    @media (forced-colors: active) {
        outline: 2px solid Highlight;
        outline-offset: -2px;
    }
}

@media (forced-colors: active) {
    .toolbar-btn.is-active {
        border: 2px solid Highlight;
    }
}

.toolbar-btn:disabled {
    opacity: var(--app-toolbar-control-disabled-opacity);
    color: var(--app-toolbar-control-disabled-fg);
}

.toolbar-btn:disabled:hover {
    background: transparent;
    border-color: transparent;
    color: var(--app-toolbar-control-disabled-fg);
}

.toolbar-btn:disabled.is-active:hover {
    background: var(--app-toolbar-control-active-bg);
    border-color: var(--app-toolbar-control-active-border);
    box-shadow: var(--app-toolbar-control-active-shadow);
}

.toolbar-btn:disabled.is-loading {
    opacity: 1;
    color: var(--app-text-muted);
    cursor: wait;
}

.toolbar-tooltip-label {
    min-width: 0;
    white-space: normal;
    overflow-wrap: anywhere;
}

.toolbar-tooltip-shortcut {
    color: var(--app-text-muted);
    font-variant-numeric: tabular-nums;
    white-space: nowrap;
}
</style>
