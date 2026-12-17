<template>
    <AppIcon
        name="i-ph-circle-notch"
        class="app-spinner app-spin"
        :class="[`app-spinner--${size}`, `app-spinner--${tone}`]"
        aria-hidden="true"
    />
</template>

<script setup lang="ts">
type TSpinnerSize = 'xs' | 'sm' | 'md' | 'lg';
type TSpinnerTone = 'muted' | 'primary' | 'inherit';

interface IAppSpinnerProps {
    size?: TSpinnerSize;
    tone?: TSpinnerTone;
}

const { size = 'md', tone = 'muted' } = defineProps<IAppSpinnerProps>();
</script>

<style scoped>
/* Defaults a caller's class can resize or recolor. */
@layer app-primitives {
    .app-spinner--xs {
        width: var(--app-icon-size-xs);
        height: var(--app-icon-size-xs);
    }

    .app-spinner--sm {
        width: var(--app-control-icon-sm);
        height: var(--app-control-icon-sm);
    }

    .app-spinner--md {
        width: var(--app-control-icon-md);
        height: var(--app-control-icon-md);
    }

    .app-spinner--lg {
        width: var(--app-space-18xl);
        height: var(--app-space-18xl);
    }

    .app-spinner--primary {
        color: var(--app-primary);
    }

    .app-spinner--muted {
        color: var(--app-text-muted);
    }
}
</style>
