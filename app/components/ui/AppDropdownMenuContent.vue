<template>
    <DropdownMenuPortal
        :disabled="portal === false"
        v-bind="typeof portal === 'string' ? { to: portal } : {}"
    >
        <component
            :is="sub ? DropdownMenuSubContent : DropdownMenuContent"
            class="app-dropdown"
            :class="contentClass"
            v-bind="contentOptions"
        >
            <div
                role="presentation"
                class="app-dropdown__viewport app-scrollbar app-scroll-region--balanced"
            >
                <DropdownMenuGroup
                    v-for="(group, groupIndex) in groups"
                    :key="`group-${groupIndex}`"
                    class="app-dropdown__group"
                >
                    <template
                        v-for="(item, index) in group"
                        :key="`group-${groupIndex}-${index}`"
                    >
                        <DropdownMenuLabel
                            v-if="item.type === 'label'"
                            class="app-dropdown__label"
                            :class="item.class"
                        >
                            <AppDropdownMenuItemBody
                                :item="item"
                                :index="index"
                            >
                                <template
                                    v-for="name in slotNames()"
                                    :key="name"
                                    #[name]="slotData"
                                >
                                    <slot
                                        :name="name"
                                        v-bind="slotData"
                                    />
                                </template>
                            </AppDropdownMenuItemBody>
                        </DropdownMenuLabel>
                        <DropdownMenuSeparator
                            v-else-if="item.type === 'separator'"
                            class="app-dropdown__separator"
                            :class="item.class"
                        />
                        <DropdownMenuSub v-else-if="item.children?.length">
                            <DropdownMenuSubTrigger
                                as="button"
                                type="button"
                                class="app-dropdown__item"
                                :class="[item.color && `app-dropdown__item--${item.color}`, item.class]"
                                :disabled="item.disabled === true"
                                v-bind="{ ...item.attributes, ...(item.label === undefined ? {} : { textValue: item.label }) }"
                                data-slot="item"
                            >
                                <AppDropdownMenuItemBody
                                    :item="item"
                                    :index="index"
                                    :has-children="true"
                                >
                                    <template
                                        v-for="name in slotNames()"
                                        :key="name"
                                        #[name]="slotData"
                                    >
                                        <slot
                                            :name="name"
                                            v-bind="slotData"
                                        />
                                    </template>
                                </AppDropdownMenuItemBody>
                            </DropdownMenuSubTrigger>
                            <AppDropdownMenuContent
                                sub
                                :items="item.children"
                                :portal="portal"
                                :content-class="contentClass"
                                :content="{ align: 'start', alignOffset: -4, sideOffset: 3 }"
                            >
                                <template
                                    v-for="name in slotNames()"
                                    :key="name"
                                    #[name]="slotData"
                                >
                                    <slot
                                        :name="name"
                                        v-bind="slotData"
                                    />
                                </template>
                            </AppDropdownMenuContent>
                        </DropdownMenuSub>
                        <DropdownMenuCheckboxItem
                            v-else-if="item.type === 'checkbox'"
                            as="button"
                            type="button"
                            class="app-dropdown__item"
                            :class="[item.color && `app-dropdown__item--${item.color}`, item.class]"
                            :model-value="item.checked === true"
                            :disabled="item.disabled === true"
                            v-bind="{ ...item.attributes, ...(item.label === undefined ? {} : { textValue: item.label }) }"
                            data-slot="item"
                            @update:model-value="item.onUpdateChecked?.($event === true)"
                            @select="item.onSelect?.($event)"
                        >
                            <AppDropdownMenuItemBody
                                :item="item"
                                :index="index"
                                :checkable="true"
                            >
                                <template
                                    v-for="name in slotNames()"
                                    :key="name"
                                    #[name]="slotData"
                                >
                                    <slot
                                        :name="name"
                                        v-bind="slotData"
                                    />
                                </template>
                            </AppDropdownMenuItemBody>
                        </DropdownMenuCheckboxItem>
                        <DropdownMenuItem
                            v-else
                            as="button"
                            type="button"
                            class="app-dropdown__item"
                            :class="[item.color && `app-dropdown__item--${item.color}`, item.class]"
                            :disabled="item.disabled === true"
                            v-bind="{ ...item.attributes, ...(item.label === undefined ? {} : { textValue: item.label }) }"
                            data-slot="item"
                            @select="item.onSelect?.($event)"
                        >
                            <AppDropdownMenuItemBody
                                :item="item"
                                :index="index"
                            >
                                <template
                                    v-for="name in slotNames()"
                                    :key="name"
                                    #[name]="slotData"
                                >
                                    <slot
                                        :name="name"
                                        v-bind="slotData"
                                    />
                                </template>
                            </AppDropdownMenuItemBody>
                        </DropdownMenuItem>
                    </template>
                </DropdownMenuGroup>
            </div>
        </component>
    </DropdownMenuPortal>
</template>

<script setup lang="ts">
import type { IAppMenuItem, TClassValue } from '@app/types/controls';
import {
    DropdownMenuCheckboxItem,
    DropdownMenuContent,
    DropdownMenuGroup,
    DropdownMenuItem,
    DropdownMenuLabel,
    DropdownMenuPortal,
    DropdownMenuSeparator,
    DropdownMenuSub,
    DropdownMenuSubContent,
    DropdownMenuSubTrigger,
} from 'reka-ui';
import AppDropdownMenuItemBody from '@app/components/ui/AppDropdownMenuItemBody.vue';
type TMenuItems = readonly IAppMenuItem[] | readonly (readonly IAppMenuItem[])[];

const {
    items,
    sub = false,
    portal = true,
    content = undefined,
    contentClass = undefined,
} = defineProps<{
    items: TMenuItems;
    sub?: boolean;
    portal?: boolean | string;
    content?: Record<string, unknown> | undefined;
    contentClass?: TClassValue;
}>();

const slots = defineSlots<Record<string, (props: { item: IAppMenuItem; index: number }) => unknown>>();
// Slots are read on render; forwarding hands every item template down.
function slotNames() {
    return Object.keys(slots);
}

// A flat list is one group; a list of lists separates its groups.
const groups = computed((): (readonly IAppMenuItem[])[] => {
    const entries: readonly (IAppMenuItem | readonly IAppMenuItem[])[] = items;
    const nested = entries.filter((entry): entry is readonly IAppMenuItem[] => Array.isArray(entry));
    return nested.length > 0 ? nested : [entries.filter((entry): entry is IAppMenuItem => !Array.isArray(entry))];
});
const contentOptions = computed(() => (sub ? { ...content } : { side: 'bottom', sideOffset: 8, collisionPadding: 8, ...content }));
</script>

<style scoped>
@layer app-primitives {
    /* Reka wraps popper content in a positioning div that takes this
       component's scope attribute, so rules for the content root are global. */
    :global(.app-dropdown) {
        display: flex;
        flex-direction: column;
        min-width: var(--app-menu-min-width);
        max-height: var(--reka-dropdown-menu-content-available-height);
        transform-origin: var(--reka-dropdown-menu-content-transform-origin);
        overflow: hidden;
        border-radius: var(--app-radius-md);
        background-color: var(--app-surface-overlay);
        box-shadow:
            0 0 0 var(--app-hairline-height) var(--app-border),
            var(--app-shadow-popup);
    }

    :global(.app-dropdown[data-state='open']) {
        animation: app-scale-in var(--app-duration-menu) var(--app-ease-out);
    }

    :global(.app-dropdown[data-state='closed']) {
        animation: app-scale-out var(--app-duration-menu) var(--app-ease-out);
    }

    .app-dropdown__viewport {
        position: relative;
        flex: 1;
        overflow-y: auto;
        overscroll-behavior: contain;
        scroll-padding-block: var(--app-space-sm);
    }

    .app-dropdown__viewport > :not(:last-child) {
        border-block-end: var(--app-hairline-height) solid var(--app-border);
    }

    .app-dropdown__group {
        isolation: isolate;
        padding: var(--app-space-sm);
    }

    .app-dropdown__label {
        display: flex;
        align-items: center;
        gap: var(--app-space-lg);
        width: 100%;
        padding: var(--app-space-lg);
        color: var(--app-text-highlighted);
        font-size: var(--app-font-size-sm);
        font-weight: var(--app-font-weight-semibold);
        line-height: var(--app-line-height-sm);
    }

    .app-dropdown__separator {
        height: var(--app-hairline-height);
        margin: var(--app-space-sm) calc(-1 * var(--app-space-sm));
        background-color: var(--app-border);
    }

    .app-dropdown__item {
        position: relative;
        display: flex;
        align-items: flex-start;
        gap: var(--app-space-lg);
        width: 100%;
        padding: var(--app-space-lg);
        color: var(--app-text);
        font-size: var(--app-font-size-sm);
        line-height: var(--app-line-height-sm);
        user-select: none;
        outline: none;
        transition: color var(--app-duration-standard) var(--app-ease-standard);
    }

    .app-dropdown__item::before {
        position: absolute;
        z-index: var(--app-z-local-behind);
        inset: var(--app-hairline-height);
        content: '';
        border-radius: var(--app-radius-md);
        transition: background-color var(--app-duration-standard) var(--app-ease-standard);
    }

    .app-dropdown__item:is([data-highlighted], [data-state='open']) {
        color: var(--app-text-highlighted);
    }

    .app-dropdown__item:is([data-highlighted], [data-state='open'])::before {
        background-color: var(--app-accent-soft-bg);
    }

    @media (forced-colors: active) {
        .app-dropdown__item:is([data-highlighted], [data-state='open']) {
            outline: 2px solid Highlight;
            outline-offset: -2px;
        }
    }

    .app-dropdown__item[data-disabled] {
        cursor: not-allowed;
        opacity: var(--app-opacity-disabled);
    }

    .app-dropdown__item--primary,
    .app-dropdown__item--primary:is([data-highlighted], [data-state='open']) {
        color: var(--app-primary);
    }

    .app-dropdown__item--primary:is([data-highlighted], [data-state='open'])::before {
        background-color: color-mix(in oklab, var(--app-primary) 10%, transparent);
    }

    .app-dropdown__item--error,
    .app-dropdown__item--error:is([data-highlighted], [data-state='open']) {
        color: var(--app-error);
    }

    .app-dropdown__item--error:is([data-highlighted], [data-state='open'])::before {
        background-color: color-mix(in oklab, var(--app-error) 10%, transparent);
    }

    /* stylelint-disable-next-line media-feature-range-notation -- Support Safari versions without media range syntax. */
    @media (max-width: 640px), (pointer: coarse) {
        html[data-shell-runtime='browser'] .app-dropdown__item {
            min-block-size: var(--app-compact-touch-target);
            align-items: center;
        }
    }
}
</style>
