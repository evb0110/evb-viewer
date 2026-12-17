<template>
    <kbd
        class="app-kbd"
        :class="`app-kbd--${size}`"
    >
        <slot />
    </kbd>
</template>

<script setup lang="ts">
const { size = 'md' } = defineProps<{ size?: 'sm' | 'md' }>();
</script>

<style scoped>
@layer app-primitives {
    .app-kbd {
        display: inline-flex;
        align-items: center;
        justify-content: center;
        padding-inline: var(--app-space-sm);
        border-radius: var(--app-radius-xs);
        background-color: var(--app-bg);
        box-shadow: inset 0 0 0 var(--app-hairline-height) var(--app-border-accented);
        color: var(--app-text);
        font-family: var(--app-font-ui);
        font-weight: var(--app-font-weight-medium);
        text-transform: uppercase;
    }

    .app-kbd--sm {
        height: var(--app-control-icon-sm);
        min-width: var(--app-kbd-min-width-sm);
        font-size: var(--app-font-size-2xs);
    }

    .app-kbd--md {
        height: var(--app-control-icon-md);
        min-width: var(--app-kbd-min-width-md);
        font-size: var(--app-font-size-kbd-md);
    }
}
</style>
