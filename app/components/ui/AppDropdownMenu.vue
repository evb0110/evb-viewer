<template>
    <DropdownMenuRoot
        v-bind="open === undefined ? {} : { open }"
        :modal="modal"
        @update:open="emit('update:open', $event)"
    >
        <DropdownMenuTrigger
            v-if="slots.default"
            as-child
            :disabled="disabled"
        >
            <slot :open="open" />
        </DropdownMenuTrigger>
        <AppDropdownMenuContent
            :items="items"
            :portal="portal"
            :content="content"
            :content-class="contentClass"
        >
            <template
                v-for="name in itemSlotNames()"
                #[name]="slotData"
                :key="name"
            >
                <slot
                    :name="name"
                    v-bind="slotData"
                />
            </template>
        </AppDropdownMenuContent>
    </DropdownMenuRoot>
</template>

<script setup lang="ts">
import type { IAppMenuItem, TClassValue } from '@app/types/controls';
import { DropdownMenuRoot, DropdownMenuTrigger } from 'reka-ui';
import AppDropdownMenuContent from '@app/components/ui/AppDropdownMenuContent.vue';

const {
    items,
    open = undefined,
    modal = true,
    portal = true,
    disabled = false,
    content = undefined,
    contentClass = undefined,
} = defineProps<{
    /** Items, or groups of items that render with separators between them. */
    items: readonly IAppMenuItem[] | readonly (readonly IAppMenuItem[])[];
    open?: boolean | undefined;
    modal?: boolean;
    /** `false` renders in place; a selector string portals into that element. */
    portal?: boolean | string;
    disabled?: boolean;
    /** Placement and focus hooks forwarded to reka-ui `DropdownMenuContent`. */
    content?: Record<string, unknown> | undefined;
    contentClass?: TClassValue;
}>();

const emit = defineEmits<{ 'update:open': [value: boolean] }>();
const slots = useSlots();

// Every named slot except the trigger renders menu items; slots are read on render.
function itemSlotNames() {
    return Object.keys(slots).filter((name) => name !== 'default');
}
</script>
