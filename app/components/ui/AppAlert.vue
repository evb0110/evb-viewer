<template>
    <div
        class="app-alert"
        :class="`app-alert--${color}`"
        data-slot="root"
    >
        <AppIcon
            v-if="icon"
            :name="icon"
            class="app-alert__icon"
            data-slot="icon"
        />
        <div
            class="app-alert__wrapper"
            data-slot="wrapper"
        >
            <div
                v-if="title || slots.title"
                class="app-alert__title"
                data-slot="title"
            >
                <slot name="title">{{ title }}</slot>
            </div>
            <div
                v-if="description || slots.description"
                class="app-alert__description"
                :class="{ 'app-alert__description--after-title': title || slots.title }"
                data-slot="description"
            >
                <slot name="description">{{ description }}</slot>
            </div>
            <div
                v-if="slots.actions"
                class="app-alert__actions"
                data-slot="actions"
            >
                <slot name="actions" />
            </div>
        </div>
    </div>
</template>

<script setup lang="ts">
import type { TControlColor } from '@app/types/controls';

/** A soft tinted notice inside a surface; it never takes focus. */
const {
    color = 'primary',
    icon = undefined,
    title = undefined,
    description = undefined,
} = defineProps<{
    color?: TControlColor;
    icon?: string | undefined;
    title?: string | undefined;
    description?: string | undefined;
}>();

const slots = useSlots();
</script>

<style scoped>
@layer app-primitives {
    .app-alert {
        --app-alert-tone: var(--app-primary);

        position: relative;
        display: flex;
        align-items: flex-start;
        gap: var(--app-space-6xl);
        width: 100%;
        overflow: hidden;
        padding: var(--app-space-12xl);
        border-radius: var(--app-radius-2xl);
        background-color: color-mix(in oklab, var(--app-alert-tone) 10%, transparent);
        color: var(--app-alert-tone);
    }

    .app-alert--success {
        --app-alert-tone: var(--app-success);
    }

    .app-alert--info {
        --app-alert-tone: var(--app-info);
    }

    .app-alert--warning {
        --app-alert-tone: var(--app-warning);
    }

    .app-alert--error {
        --app-alert-tone: var(--app-error);
    }

    .app-alert--neutral {
        background-color: color-mix(in oklab, var(--app-bg-elevated) 50%, transparent);
        color: var(--app-text-highlighted);
    }

    .app-alert__icon {
        flex-shrink: 0;
        width: var(--app-control-icon-md);
        height: var(--app-control-icon-md);
    }

    .app-alert__wrapper {
        display: flex;
        flex: 1;
        flex-direction: column;
        min-width: 0;
    }

    .app-alert__title {
        font-size: var(--app-font-size-sm);
        font-weight: var(--app-font-weight-medium);
        line-height: var(--app-line-height-sm);
    }

    .app-alert__description {
        font-size: var(--app-font-size-sm);
        line-height: var(--app-line-height-sm);
        opacity: 0.9;
    }

    .app-alert__description--after-title {
        margin-top: var(--app-space-sm);
    }

    .app-alert__actions {
        display: flex;
        flex-shrink: 0;
        flex-wrap: wrap;
        align-items: flex-start;
        gap: var(--app-space-lg);
        margin-top: var(--app-space-6xl);
    }
}
</style>
