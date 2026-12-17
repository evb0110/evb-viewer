<template>
    <slot
        :name="item.slot || 'item'"
        :item="item"
        :index="index"
    >
        <slot
            :name="item.slot ? `${item.slot}-leading` : 'item-leading'"
            :item="item"
            :index="index"
        >
            <AppIcon
                v-if="item.loading"
                name="i-ph-circle-notch"
                class="app-dropdown-item__leading-icon app-spin"
                data-slot="itemLeadingIcon"
            />
            <AppIcon
                v-else-if="item.icon"
                :name="item.icon"
                class="app-dropdown-item__leading-icon"
                data-slot="itemLeadingIcon"
            />
        </slot>

        <span
            v-if="item.label || slots[item.slot ? `${item.slot}-label` : 'item-label']"
            class="app-dropdown-item__wrapper"
            data-slot="itemWrapper"
        >
            <span
                class="app-dropdown-item__label"
                data-slot="itemLabel"
            >
                <slot
                    :name="item.slot ? `${item.slot}-label` : 'item-label'"
                    :item="item"
                    :index="index"
                    >{{ item.label }}</slot
                >
            </span>
        </span>

        <span
            class="app-dropdown-item__trailing"
            data-slot="itemTrailing"
        >
            <slot
                :name="item.slot ? `${item.slot}-trailing` : 'item-trailing'"
                :item="item"
                :index="index"
            >
                <AppIcon
                    v-if="hasChildren"
                    name="i-ph-caret-right"
                    class="app-dropdown-item__trailing-icon"
                    data-slot="itemTrailingIcon"
                />
                <span
                    v-else-if="item.kbds?.length"
                    class="app-dropdown-item__kbds"
                    data-slot="itemTrailingKbds"
                >
                    <AppKbd
                        v-for="kbd in item.kbds"
                        :key="kbd"
                    >
                        {{ kbd }}
                    </AppKbd>
                </span>
                <AppIcon
                    v-else-if="item.trailingIcon"
                    :name="item.trailingIcon"
                    class="app-dropdown-item__trailing-icon"
                    data-slot="itemTrailingIcon"
                />
            </slot>
            <DropdownMenuItemIndicator
                v-if="checkable"
                as-child
            >
                <AppIcon
                    name="i-ph-check"
                    class="app-dropdown-item__trailing-icon"
                    data-slot="itemTrailingIcon"
                />
            </DropdownMenuItemIndicator>
        </span>
    </slot>
</template>

<script setup lang="ts">
import { DropdownMenuItemIndicator } from 'reka-ui';
import type { IAppMenuItem } from '@app/types/controls';

const {
    item,
    index,
    hasChildren = false,
    checkable = false,
} = defineProps<{
    item: IAppMenuItem;
    index: number;
    hasChildren?: boolean;
    checkable?: boolean;
}>();

const slots = defineSlots<Record<string, (props: { item: IAppMenuItem; index: number }) => unknown>>();
</script>

<style scoped>
@layer app-primitives {
    .app-dropdown-item__leading-icon {
        flex-shrink: 0;
        width: var(--app-control-icon-md);
        height: var(--app-control-icon-md);
        color: var(--app-text-dimmed);
        transition: color var(--app-duration-standard) var(--app-ease-standard);
    }

    :is([data-highlighted], [data-state='open']) > .app-dropdown-item__leading-icon {
        color: var(--app-text);
    }

    .app-dropdown__item--primary > .app-dropdown-item__leading-icon {
        color: color-mix(in oklab, var(--app-primary) 75%, transparent);
    }

    .app-dropdown__item--error > .app-dropdown-item__leading-icon {
        color: color-mix(in oklab, var(--app-error) 75%, transparent);
    }

    .app-dropdown__item--primary:is([data-highlighted], [data-state='open']) > .app-dropdown-item__leading-icon {
        color: var(--app-primary);
    }

    .app-dropdown__item--error:is([data-highlighted], [data-state='open']) > .app-dropdown-item__leading-icon {
        color: var(--app-error);
    }

    .app-dropdown-item__wrapper {
        display: flex;
        flex: 1;
        flex-direction: column;
        min-width: 0;
        text-align: start;
    }

    .app-dropdown-item__label {
        overflow: hidden;
        text-overflow: ellipsis;
        white-space: nowrap;
    }

    .app-dropdown-item__trailing {
        display: inline-flex;
        align-items: center;
        gap: var(--app-space-lg);
        margin-inline-start: auto;
    }

    .app-dropdown-item__trailing-icon {
        flex-shrink: 0;
        width: var(--app-control-icon-md);
        height: var(--app-control-icon-md);
    }

    .app-dropdown-item__kbds {
        display: none;
        flex-shrink: 0;
        align-items: center;
        gap: var(--app-space-3xs);
    }

    @media (width >= 64rem) {
        .app-dropdown-item__kbds {
            display: inline-flex;
        }
    }
}
</style>
