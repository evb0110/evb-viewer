<template>
    <CollapsibleRoot
        v-slot="{ open: isOpen }"
        v-bind="open === undefined ? {} : { open }"
        :default-open="defaultOpen"
        :unmount-on-hide="unmountOnHide"
        class="app-collapsible"
        data-slot="root"
        @update:open="emit('update:open', $event)"
    >
        <CollapsibleTrigger
            v-if="slots.default"
            as-child
        >
            <slot :open="isOpen" />
        </CollapsibleTrigger>
        <CollapsibleContent
            class="app-collapsible__content"
            data-slot="content"
        >
            <slot name="content" />
        </CollapsibleContent>
    </CollapsibleRoot>
</template>

<script setup lang="ts">
import { CollapsibleContent, CollapsibleRoot, CollapsibleTrigger } from 'reka-ui';

const {
    open = undefined,
    defaultOpen = false,
    unmountOnHide = true,
} = defineProps<{
    open?: boolean | undefined;
    defaultOpen?: boolean;
    /** Keep hidden content mounted (and its state alive) when false. */
    unmountOnHide?: boolean;
}>();

const emit = defineEmits<{ 'update:open': [value: boolean] }>();
const slots = useSlots();
</script>

<style scoped>
@layer app-primitives {
    .app-collapsible__content[data-state='open'] {
        animation: app-collapsible-down var(--app-duration-overlay) var(--app-ease-out);
    }

    .app-collapsible__content[data-state='closed'] {
        overflow: hidden;
        animation: app-collapsible-up var(--app-duration-overlay) var(--app-ease-out);
    }

    @media (prefers-reduced-motion: reduce) {
        .app-collapsible__content[data-state] {
            animation: none;
        }
    }
}
</style>
