<template>
    <PopoverRoot
        v-bind="open === undefined ? {} : { open }"
        :default-open="defaultOpen"
        :modal="modal"
        @update:open="emit('update:open', $event)"
    >
        <PopoverTrigger
            v-if="slots.default"
            as-child
        >
            <slot :open="open" />
        </PopoverTrigger>
        <PopoverPortal :disabled="!portal">
            <PopoverContent
                class="app-popover"
                :class="contentClass"
                data-slot="content"
                v-bind="contentOptions"
            >
                <slot name="content" />
            </PopoverContent>
        </PopoverPortal>
    </PopoverRoot>
</template>

<script setup lang="ts">
import type { TClassValue } from '@app/types/controls';
import { PopoverContent, PopoverPortal, PopoverRoot, PopoverTrigger, type PopoverContentProps } from 'reka-ui';

const {
    open = undefined,
    defaultOpen = false,
    modal = false,
    portal = true,
    content = undefined,
    contentClass = undefined,
} = defineProps<{
    open?: boolean | undefined;
    defaultOpen?: boolean | undefined;
    modal?: boolean | undefined;
    portal?: boolean | undefined;
    /** Placement and focus hooks forwarded to reka-ui `PopoverContent`. */
    content?: (PopoverContentProps & Record<string, unknown>) | undefined;
    contentClass?: TClassValue;
}>();

const emit = defineEmits<{ 'update:open': [value: boolean] }>();
const slots = useSlots();

const contentOptions = computed(() => ({ side: 'bottom' as const, sideOffset: 8, collisionPadding: 8, ...content }));
</script>

<style scoped>
@layer app-primitives {
    /* Reka wraps popper content in a positioning div that takes this
       component's scope attribute, so rules for the content root are global. */
    :global(.app-popover) {
        transform-origin: var(--reka-popover-content-transform-origin);
        border-radius: var(--app-radius-md);
        background-color: var(--app-bg);
        box-shadow:
            0 0 0 var(--app-hairline-height) var(--app-border),
            var(--app-shadow-lg);
        pointer-events: auto;
    }

    :global(.app-popover:focus) {
        outline: none;
    }

    :global(.app-popover[data-state='open']) {
        animation: app-scale-in var(--app-duration-menu) var(--app-ease-out);
    }

    :global(.app-popover[data-state='closed']) {
        animation: app-scale-out var(--app-duration-menu) var(--app-ease-out);
    }
}
</style>
