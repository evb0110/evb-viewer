<template>
    <SelectRoot
        v-bind="modelValue === undefined ? {} : { modelValue }"
        :disabled="disabled"
        @update:model-value="select"
        @update:open="emit('update:open', $event)"
    >
        <SelectTrigger
            :id="field.id.value"
            class="app-select"
            :class="[`app-select--${size}`, { 'app-select--leading': Boolean(icon), 'app-select--wrap': wrapValue }]"
            :aria-describedby="field.describedBy.value"
            :aria-invalid="field.invalid.value || undefined"
            data-slot="base"
            v-bind="$attrs"
        >
            <span
                v-if="icon"
                class="app-select__leading"
                data-slot="leading"
            >
                <AppIcon
                    :name="icon"
                    class="app-select__icon"
                    data-slot="leadingIcon"
                />
            </span>
            <SelectValue
                :data-slot="selectedLabel !== undefined ? 'value' : 'placeholder'"
                :class="selectedLabel !== undefined ? 'app-select__value' : 'app-select__placeholder'"
            >
                {{ selectedLabel ?? placeholder ?? '\u00a0' }}
            </SelectValue>
            <span
                class="app-select__trailing"
                data-slot="trailing"
            >
                <AppIcon
                    name="i-ph-caret-down"
                    class="app-select__icon"
                    data-slot="trailingIcon"
                />
            </span>
        </SelectTrigger>
        <SelectPortal>
            <SelectContent
                class="app-select-content"
                :class="[`app-select-content--${size}`, contentClass]"
                data-slot="content"
                position="popper"
                side="bottom"
                :side-offset="8"
                :collision-padding="8"
                v-bind="content"
            >
                <div
                    role="presentation"
                    class="app-select-content__viewport app-scrollbar app-scroll-region--balanced"
                    data-slot="viewport"
                >
                    <SelectGroup
                        class="app-select-content__group"
                        data-slot="group"
                    >
                        <SelectItem
                            v-for="item in items"
                            :key="String(item.value)"
                            :value="item.value"
                            :disabled="item.disabled === true"
                            class="app-select-content__item"
                            :class="item.class"
                            data-slot="item"
                        >
                            <AppIcon
                                v-if="item.icon"
                                :name="item.icon"
                                class="app-select-content__item-icon"
                                data-slot="itemLeadingIcon"
                            />
                            <span
                                class="app-select-content__item-wrapper"
                                data-slot="itemWrapper"
                            >
                                <SelectItemText
                                    class="app-select-content__item-label"
                                    data-slot="itemLabel"
                                    >{{ item.label }}</SelectItemText
                                >
                                <span
                                    v-if="item.description"
                                    class="app-select-content__item-description"
                                    data-slot="itemDescription"
                                    >{{ item.description }}</span
                                >
                            </span>
                            <span
                                class="app-select-content__item-trailing"
                                data-slot="itemTrailing"
                            >
                                <SelectItemIndicator as-child>
                                    <AppIcon
                                        name="i-ph-check"
                                        class="app-select-content__item-icon app-select-content__item-check"
                                        data-slot="itemTrailingIcon"
                                    />
                                </SelectItemIndicator>
                            </span>
                        </SelectItem>
                    </SelectGroup>
                </div>
            </SelectContent>
        </SelectPortal>
    </SelectRoot>
</template>

<script setup lang="ts" generic="TItem extends IAppChoiceItem">
import type { IAppChoiceItem, TClassValue } from '@app/types/controls';
import {
    SelectContent,
    SelectGroup,
    SelectItem,
    SelectItemIndicator,
    SelectItemText,
    SelectPortal,
    SelectRoot,
    SelectTrigger,
    SelectValue,
} from 'reka-ui';
import { useAppFormField } from '@app/composables/useAppFormField';

defineOptions({ inheritAttrs: false });

const {
    items,
    modelValue = undefined,
    placeholder = undefined,
    size = 'md',
    wrapValue = false,
    icon = undefined,
    disabled = false,
    id = undefined,
    content = undefined,
    contentClass = undefined,
} = defineProps<{
    items: readonly TItem[];
    modelValue?: TItem['value'] | undefined;
    placeholder?: string | undefined;
    size?: 'xs' | 'sm' | 'md';
    /** Lets long selected labels wrap across lines instead of truncating. */
    wrapValue?: boolean;
    /** Leading icon inside the trigger, such as the selected language's flag. */
    icon?: string | undefined;
    disabled?: boolean;
    id?: string | undefined;
    /** Placement options forwarded to reka-ui `SelectContent`. */
    content?: Record<string, unknown> | undefined;
    contentClass?: TClassValue;
}>();

const emit = defineEmits<{
    'update:modelValue': [value: TItem['value']];
    'update:open': [value: boolean];
}>();

const field = useAppFormField(() => id);
// reka-ui reports the raw value; hand back the item's own typed value.
function select(value: unknown) {
    const item = items.find((candidate) => candidate.value === value);
    if (item) {
        emit('update:modelValue', item.value);
    }
}

const selectedLabel = computed(() => items.find((item) => item.value === modelValue)?.label);
</script>

<style scoped>
@layer app-primitives {
    .app-select {
        position: relative;
        display: inline-flex;
        align-items: center;
        border-radius: var(--app-radius-md);
        background-color: var(--app-bg);
        box-shadow: inset 0 0 0 var(--app-hairline-height) var(--app-border-accented);
        color: var(--app-text-highlighted);
        text-align: start;
        outline-color: color-mix(in oklab, var(--app-primary) 25%, transparent);
        transition-property: color, background-color, box-shadow;
        transition-duration: var(--app-duration-standard);
        transition-timing-function: var(--app-ease-standard);
    }

    .app-select:hover:enabled {
        background-color: var(--app-bg-elevated);
    }

    .app-select:focus-visible {
        outline-style: solid;
        outline-width: var(--app-focus-ring-width);
        box-shadow: inset 0 0 0 var(--app-hairline-height) var(--app-primary);
    }

    .app-select[aria-invalid='true'] {
        box-shadow: inset 0 0 0 var(--app-hairline-height) var(--app-error);
    }

    .app-select:disabled {
        cursor: not-allowed;
        opacity: 0.75;
    }

    /* The app's fields are dense: a md select is a 2rem row of 13px text. */
    .app-select--md {
        gap: var(--app-space-lg);
        min-block-size: var(--app-select-min-height, var(--app-control-height-sm));
        padding: var(--app-space-sm) var(--app-space-18xl) var(--app-space-sm) var(--app-space-6xl);
        border-radius: var(--app-control-radius);
        font-size: var(--app-select-font-size, var(--app-text-size-body-sm));
        line-height: var(--app-line-height-control);
    }

    .app-select--sm,
    .app-select--xs {
        gap: var(--app-space-lg);
        min-block-size: var(--app-select-min-height, auto);
        padding: var(--app-space-lg) var(--app-space-18xl) var(--app-space-lg) var(--app-space-6xl);
        font-size: var(--app-select-font-size, var(--app-font-size-sm));
        line-height: var(--app-control-line-height-xs);
    }

    .app-select--xs {
        gap: var(--app-space-sm);
        padding: var(--app-space-sm) var(--app-space-17xl) var(--app-space-sm) var(--app-space-3xl);
    }

    @media (width >= 48rem) {
        .app-select--sm,
        .app-select--xs {
            font-size: var(--app-select-font-size, var(--app-font-size-xs));
        }
    }

    .app-select--leading {
        padding-inline-start: var(--app-space-18xl);
    }

    .app-select--xs.app-select--leading {
        padding-inline-start: var(--app-space-17xl);
    }

    .app-select__value,
    .app-select__placeholder {
        overflow: hidden;
        text-overflow: ellipsis;
        white-space: nowrap;
        pointer-events: none;
    }

    .app-select--wrap .app-select__value {
        flex: 1;
        min-inline-size: 0;
        text-align: start;
        white-space: normal;
        overflow: visible;
        text-overflow: clip;
        overflow-wrap: break-word;
    }

    .app-select__placeholder {
        color: var(--app-text-dimmed);
    }

    .app-select__leading,
    .app-select__trailing {
        position: absolute;
        inset-block: 0;
        display: flex;
        align-items: center;
    }

    .app-select__leading {
        inset-inline-start: 0;
        padding-inline-start: var(--app-space-6xl);
    }

    .app-select__trailing {
        inset-inline-end: 0;
        padding-inline-end: var(--app-space-6xl);
    }

    .app-select--xs .app-select__leading {
        padding-inline-start: var(--app-space-3xl);
    }

    .app-select--xs .app-select__trailing {
        padding-inline-end: var(--app-space-3xl);
    }

    .app-select__icon {
        flex-shrink: 0;
        width: var(--app-control-icon-sm);
        height: var(--app-control-icon-sm);
        color: var(--app-text-dimmed);
    }

    /* Reka wraps popper content in a positioning div that takes this
       component's scope attribute, so rules for the content root are global. */
    :global(.app-select-content) {
        display: flex;
        flex-direction: column;
        width: var(--reka-select-trigger-width);
        max-height: min(
            var(--app-select-content-max-height),
            var(--reka-select-content-available-height, var(--app-select-content-max-height))
        );
        transform-origin: var(--reka-select-content-transform-origin);
        overflow: hidden;
        border-radius: var(--app-radius-md);
        background-color: var(--app-bg);
        box-shadow:
            0 0 0 var(--app-hairline-height) var(--app-border),
            var(--app-shadow-lg);
        pointer-events: auto;
    }

    :global(.app-select-content[data-state='open']) {
        animation: app-scale-in var(--app-duration-menu) var(--app-ease-out);
    }

    /* No exit animation: a select holds pointer events on the page until its
       list unmounts, so the click that follows a choice must not wait for it. */

    .app-select-content__viewport {
        position: relative;
        flex: 1;
        overflow-y: auto;
        scroll-padding-block: var(--app-space-sm);
    }

    .app-select-content__group {
        isolation: isolate;
        padding: var(--app-space-sm);
    }

    .app-select-content__item {
        position: relative;
        display: flex;
        align-items: flex-start;
        gap: var(--app-space-lg);
        width: 100%;
        padding: var(--app-space-lg);
        color: var(--app-text);
        font-size: var(--app-font-size-xs);
        line-height: var(--app-line-height-xs);
        user-select: none;
        outline: none;
        transition: color var(--app-duration-standard) var(--app-ease-standard);
    }

    .app-select-content--md .app-select-content__item {
        padding: var(--app-space-lg) var(--app-space-3xl);
        font-size: var(--app-text-size-body-sm);
        line-height: var(--app-line-height-control);
    }

    .app-select-content--xs .app-select-content__item {
        gap: var(--app-space-sm);
        padding: var(--app-space-sm);
    }

    .app-select-content__item::before {
        position: absolute;
        z-index: var(--app-z-local-behind);
        inset: var(--app-hairline-height);
        content: '';
        border-radius: var(--app-radius-md);
        transition: background-color var(--app-duration-standard) var(--app-ease-standard);
    }

    .app-select-content__item[data-highlighted]:not([data-disabled]) {
        color: var(--app-text-highlighted);
    }

    .app-select-content__item[data-highlighted]:not([data-disabled])::before {
        background-color: color-mix(in oklab, var(--app-bg-elevated) 50%, transparent);
    }

    .app-select-content__item[data-disabled] {
        cursor: not-allowed;
        opacity: 0.75;
    }

    .app-select-content__item-icon {
        flex-shrink: 0;
        width: var(--app-control-icon-sm);
        height: var(--app-control-icon-sm);
    }

    .app-select-content__item > .app-select-content__item-icon {
        color: var(--app-text-dimmed);
        transition: color var(--app-duration-standard) var(--app-ease-standard);
    }

    .app-select-content__item[data-highlighted]:not([data-disabled]) > .app-select-content__item-icon {
        color: var(--app-text);
    }

    .app-select-content__item-wrapper {
        display: flex;
        flex: 1;
        flex-direction: column;
        min-width: 0;
    }

    .app-select-content__item-label,
    .app-select-content__item-description {
        overflow: hidden;
        text-overflow: ellipsis;
        white-space: nowrap;
    }

    .app-select-content__item-description {
        color: var(--app-text-muted);
    }

    .app-select-content__item-trailing {
        display: inline-flex;
        align-items: center;
        gap: var(--app-space-lg);
        margin-inline-start: auto;
    }
}
</style>
