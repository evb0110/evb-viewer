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

    display: grid;
    grid-template-columns: auto minmax(0, 1fr);
    flex: 1 1 auto;
    min-height: 0;
    align-content: start;
    gap: var(--app-space-3xl);
    padding: var(--app-space-12xl) var(--app-sidebar-row-padding-inline);
    text-align: start;
    color: var(--app-text-muted);
    overflow-wrap: anywhere;
    overflow-y: auto;
}

.document-panel-empty-state__icon {
    width: var(--app-toolbar-icon-size);
    height: var(--app-toolbar-icon-size);
    color: var(--app-primary);
}

.document-panel-empty-state__title {
    margin: 0;
    font-size: var(--app-text-size-body);
    font-weight: var(--app-font-weight-medium);
    line-height: 1.4;
    color: var(--app-text);
}

.document-panel-empty-state__description {
    grid-column: 2;
    margin: 0;
    max-width: var(--app-panel-empty-max-width);
    font-size: var(--app-text-size-body-sm);
    line-height: 1.45;
}

.document-panel-empty-state__action {
    grid-column: 2;
    margin-top: var(--app-space-sm);
}
</style>
