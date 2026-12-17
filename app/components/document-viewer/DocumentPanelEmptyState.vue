<template>
    <div
        class="document-panel-empty-state"
        :class="{ 'has-action': Boolean(slots.action) }"
    >
        <AppIcon
            :name="icon"
            class="document-panel-empty-state__icon"
        />
        <p class="document-panel-empty-state__title">
            {{ title }}
        </p>
        <p
            v-if="description"
            class="document-panel-empty-state__description"
        >
            {{ description }}
        </p>
        <div
            v-if="slots.action"
            class="document-panel-empty-state__action"
        >
            <slot name="action" />
        </div>
    </div>
</template>

<script setup lang="ts">
defineProps<{
    icon: string;
    title: string;
    description?: string;
}>();
const slots = useSlots();
</script>

<style scoped>
.document-panel-empty-state {
    --app-panel-empty-max-width: 22rem;
}

.document-panel-empty-state {
    display: flex;
    flex: 1 1 auto;
    min-height: 0;
    flex-direction: column;
    align-items: center;
    justify-content: center;
    gap: var(--app-space-3xl);
    padding: var(--app-space-16xl);
    text-align: center;
    color: var(--app-text-muted);
}

.document-panel-empty-state__icon {
    width: var(--app-control-height-xs);
    height: var(--app-control-height-xs);
    color: var(--app-text-dimmed);
}

.document-panel-empty-state__title {
    margin: 0;
    font-size: var(--app-text-size-panel-title);
    font-weight: 600;
    color: var(--app-text);
}

.document-panel-empty-state__description {
    margin: 0;
    max-width: var(--app-panel-empty-max-width);
    font-size: var(--app-text-size-body-sm);
    line-height: 1.45;
}

.document-panel-empty-state__action {
    margin-top: var(--app-space-sm);
}
</style>
