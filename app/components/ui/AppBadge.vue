<template>
    <span
        class="app-badge"
        :class="[`app-badge--${color}`, `app-badge--${variant}`, `app-badge--${size}`]"
        data-slot="base"
    >
        <slot>
            <span
                v-if="label"
                class="app-badge__label"
                data-slot="label"
                >{{ label }}</span
            >
        </slot>
    </span>
</template>

<script setup lang="ts">
import type { TControlColor } from '@app/types/controls';

const {
    label = undefined,
    color = 'primary',
    variant = 'solid',
    size = 'md',
} = defineProps<{
    label?: string | undefined;
    color?: TControlColor;
    variant?: 'solid' | 'outline' | 'soft' | 'subtle';
    size?: 'xs' | 'sm' | 'md';
}>();
</script>

<style scoped>
@layer app-primitives {
    .app-badge {
        --app-badge-tone: var(--app-primary);

        display: inline-flex;
        align-items: center;
        gap: var(--app-space-sm);
        font-weight: var(--app-font-weight-medium);
    }

    .app-badge__label {
        overflow: hidden;
        text-overflow: ellipsis;
        white-space: nowrap;
    }

    .app-badge--xs {
        padding: var(--app-space-3xs) var(--app-space-sm);
        border-radius: var(--app-radius-xs);
        font-size: var(--app-font-size-3xs);
        line-height: var(--app-control-icon-xs);
    }

    .app-badge--sm {
        padding: var(--app-space-sm) var(--app-space-lg);
        border-radius: var(--app-radius-xs);
        font-size: var(--app-font-size-2xs);
        line-height: var(--app-control-icon-xs);
    }

    .app-badge--md {
        padding: var(--app-space-sm) var(--app-space-3xl);
        border-radius: var(--app-radius-md);
        font-size: var(--app-font-size-xs);
        line-height: var(--app-line-height-xs);
    }

    .app-badge--success {
        --app-badge-tone: var(--app-success);
    }

    .app-badge--info {
        --app-badge-tone: var(--app-info);
    }

    .app-badge--warning {
        --app-badge-tone: var(--app-warning);
    }

    .app-badge--error {
        --app-badge-tone: var(--app-error);
    }

    .app-badge--solid:not(.app-badge--neutral) {
        background-color: var(--app-badge-tone);
        color: var(--app-text-inverted);
    }

    .app-badge--outline:not(.app-badge--neutral) {
        box-shadow: inset 0 0 0 var(--app-hairline-height) color-mix(in oklab, var(--app-badge-tone) 50%, transparent);
        color: var(--app-badge-tone);
    }

    .app-badge--soft:not(.app-badge--neutral),
    .app-badge--subtle:not(.app-badge--neutral) {
        background-color: color-mix(in oklab, var(--app-badge-tone) 10%, transparent);
        color: var(--app-badge-tone);
    }

    .app-badge--subtle:not(.app-badge--neutral) {
        box-shadow: inset 0 0 0 var(--app-hairline-height) color-mix(in oklab, var(--app-badge-tone) 25%, transparent);
    }

    .app-badge--neutral.app-badge--solid {
        background-color: var(--app-bg-inverted);
        color: var(--app-text-inverted);
    }

    .app-badge--neutral.app-badge--outline {
        background-color: var(--app-bg);
    }

    .app-badge--neutral.app-badge--soft,
    .app-badge--neutral.app-badge--subtle {
        background-color: var(--app-bg-elevated);
    }

    .app-badge--neutral:is(.app-badge--outline, .app-badge--subtle) {
        box-shadow: inset 0 0 0 var(--app-hairline-height) var(--app-border-accented);
    }

    .app-badge--neutral:not(.app-badge--solid) {
        color: var(--app-text);
    }
}
</style>
