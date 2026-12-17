<template>
    <RadioGroupRoot
        v-bind="rootValueProps"
        :orientation="orientation"
        :disabled="disabled"
        class="app-radio-group"
        :class="[
            `app-radio-group--${variant}`,
            `app-radio-group--${orientation}`,
            ...sizeClasses,
            `app-radio-group--indicator-${indicator}`,
            { 'app-radio-group--block': block, 'app-radio-group--compact': compact },
        ]"
        data-slot="root"
        @update:model-value="select"
    >
        <fieldset
            class="app-radio-group__fieldset"
            data-slot="fieldset"
        >
            <legend
                v-if="legend || slots.legend"
                class="app-radio-group__legend"
                :class="[legendClass, { 'app-visually-hidden': hideLegend }]"
                data-slot="legend"
            >
                <slot name="legend">{{ legend }}</slot>
            </legend>
            <component
                :is="variant === 'list' ? 'div' : 'label'"
                v-for="item in normalizedItems"
                :key="item.key"
                class="app-radio-group__item"
                :class="[itemClass, item.class, { 'is-disabled': item.disabled || disabled }]"
                :data-state="item.value === modelValue ? 'checked' : 'unchecked'"
                :data-disabled="item.disabled === true || disabled ? '' : undefined"
                data-slot="item"
            >
                <div
                    class="app-radio-group__container"
                    data-slot="container"
                >
                    <!-- A card or table item is one big <label>; naming the radio by its
                         label alone keeps the description out of its name. -->
                    <RadioGroupItem
                        :id="item.id"
                        :value="item.value"
                        :aria-labelledby="item.label || slots.label ? `${item.id}-label` : undefined"
                        :aria-describedby="item.description || slots.description ? `${item.id}-description` : undefined"
                        :disabled="item.disabled === true || disabled"
                        class="app-radio-group__base"
                        :class="{ 'app-radio': indicator !== 'hidden' }"
                        data-slot="base"
                    >
                        <RadioGroupIndicator
                            class="app-radio-group__indicator"
                            data-slot="indicator"
                        />
                    </RadioGroupItem>
                </div>
                <div
                    v-if="item.icon || item.label || slots.label || item.description || slots.description"
                    class="app-radio-group__wrapper"
                    data-slot="wrapper"
                >
                    <AppIcon
                        v-if="item.icon"
                        :name="item.icon"
                        class="app-radio-group__icon"
                        data-slot="icon"
                    />
                    <component
                        :is="variant === 'list' ? 'label' : 'span'"
                        v-if="item.label || slots.label"
                        :id="`${item.id}-label`"
                        :for="variant === 'list' ? item.id : undefined"
                        class="app-radio-group__label"
                        data-slot="label"
                    >
                        <slot
                            name="label"
                            :item="item"
                            :model-value="modelValue"
                            >{{ item.label }}</slot
                        >
                    </component>
                    <p
                        v-if="item.description || slots.description"
                        :id="`${item.id}-description`"
                        class="app-radio-group__description"
                        data-slot="description"
                    >
                        <slot
                            name="description"
                            :item="item"
                            :model-value="modelValue"
                            >{{ item.description }}</slot
                        >
                    </p>
                </div>
            </component>
        </fieldset>
    </RadioGroupRoot>
</template>

<script setup lang="ts" generic="TItem extends IAppChoiceItem">
import { RadioGroupIndicator, RadioGroupItem, RadioGroupRoot } from 'reka-ui';
import type { IAppChoiceItem } from '@app/types/controls';

const {
    items,
    modelValue = undefined,
    legend = undefined,
    legendClass = undefined,
    hideLegend = false,
    variant = 'list',
    orientation = 'vertical',
    indicator = 'start',
    size = 'md',
    block = false,
    compact = false,
    name = undefined,
    disabled = false,
} = defineProps<{
    items: readonly TItem[];
    modelValue?: TItem['value'] | undefined;
    legend?: string | undefined;
    /** Styles the legend as a section heading, such as `app-inspector-title`. */
    legendClass?: string | undefined;
    /** Keeps the legend accessible to screen readers without taking visual space. */
    hideLegend?: boolean;
    /** `list` stacks dots and labels; `card` and `table` make each choice a framed surface. */
    variant?: 'list' | 'card' | 'table';
    orientation?: 'vertical' | 'horizontal';
    /** `hidden` drops the dot: the selected surface itself shows the choice. */
    indicator?: 'start' | 'end' | 'hidden';
    size?: 'xs' | 'sm' | 'md';
    /** Stretches a segmented/table group across its container with equal-width wrapping options. */
    block?: boolean;
    /** Gives each option a touch-sized target and wrapping label. */
    compact?: boolean;
    name?: string | undefined;
    disabled?: boolean;
}>();

const emit = defineEmits<{ 'update:modelValue': [value: TItem['value']] }>();
const slots = useSlots();
const groupId = useId();

const rootValueProps = computed(() => ({
    ...(modelValue === undefined ? {} : { modelValue }),
    ...(name === undefined ? {} : { name }),
}));

// reka-ui reports the raw value; hand back the item's own typed value.
function select(value: unknown) {
    const item = items.find((candidate) => candidate.value === value);
    if (item) {
        emit('update:modelValue', item.value);
    }
}

// xs shares sm's type and spacing and shrinks the dot.
const sizeClasses = computed(() => (size === 'xs' ? ['app-radio-group--sm', 'app-radio-group--xs'] : [`app-radio-group--${size}`]));

const normalizedItems = computed(() => items.map((item) => ({ ...item, key: String(item.value), id: `${groupId}:${String(item.value)}` })));

// The shared choice surfaces in main.css (`.app-choice`, `.app-choice--table`,
// `.app-choice--segment`) give framed options their neutral selected look.
const itemClass = computed(() => [
    variant === 'card' && 'app-choice',
    variant === 'table' && 'app-choice app-choice--table',
    indicator === 'hidden' && 'app-choice--segment',
]);
</script>

<style scoped>
@layer app-primitives {
    .app-radio-group__fieldset {
        display: flex;
        align-items: var(--app-radio-fieldset-align, stretch);
        gap: var(--app-radio-fieldset-gap, var(--app-space-sm) var(--app-space-3xl));
        padding-block-start: var(--app-radio-fieldset-padding-block-start, 0);
    }

    .app-radio-group--block .app-radio-group__fieldset {
        inline-size: 100%;
    }

    .app-radio-group--sm .app-radio-group__fieldset {
        gap: var(--app-radio-fieldset-gap, var(--app-space-3xs) var(--app-space-3xl));
    }

    .app-radio-group--horizontal .app-radio-group__fieldset {
        flex-direction: row;
    }

    .app-radio-group--vertical .app-radio-group__fieldset {
        flex-direction: column;
    }

    .app-radio-group--list .app-radio-group__fieldset,
    .app-radio-group--card .app-radio-group__fieldset {
        flex-wrap: var(--app-radio-fieldset-wrap, wrap);
    }

    .app-radio-group--table .app-radio-group__fieldset {
        flex-wrap: var(--app-radio-fieldset-wrap, nowrap);
        gap: var(--app-radio-fieldset-gap, 0);
    }

    .app-radio-group__legend {
        display: block;
        margin: var(--app-radio-legend-margin, 0 0 var(--app-space-sm));
        color: var(--app-radio-legend-color, var(--app-text));
        font-size: var(--app-radio-legend-size, var(--app-font-size-sm));
        font-weight: var(--app-radio-legend-weight, var(--app-font-weight-medium));
        line-height: var(--app-radio-legend-line-height, var(--app-line-height-sm));
    }

    .app-radio-group--sm .app-radio-group__legend {
        font-size: var(--app-radio-legend-size, var(--app-font-size-xs));
        line-height: var(--app-radio-legend-line-height, var(--app-line-height-xs));
    }

    .app-radio-group__item {
        display: flex;
        align-items: var(--app-radio-item-align, flex-start);
        min-block-size: var(--app-radio-item-min-height, auto);
        font-size: var(--app-font-size-sm);
        line-height: var(--app-line-height-sm);
        cursor: var(--app-radio-item-cursor, auto);
    }

    .app-radio-group--block .app-radio-group__item {
        flex: var(--app-radio-item-flex, 1 1 0%);
        min-inline-size: 0;
        max-inline-size: 100%;
        align-items: center;
        justify-content: center;
        margin-block-start: var(--app-radio-item-margin-block-start, 0);
        overflow-wrap: var(--app-radio-label-overflow-wrap, anywhere);
    }

    .app-radio-group--compact .app-radio-group__item {
        min-block-size: var(--app-compact-touch-target);
    }

    .app-radio-group--sm .app-radio-group__item {
        font-size: var(--app-font-size-xs);
        line-height: var(--app-line-height-xs);
    }

    .app-radio-group--indicator-end .app-radio-group__item {
        flex-direction: row-reverse;
    }

    .app-radio-group__item.is-disabled {
        opacity: 0.75;
    }

    .app-radio-group--card .app-radio-group__item,
    .app-radio-group--table .app-radio-group__item {
        border: var(--app-hairline-height) solid var(--app-border);
        padding: var(--app-radio-item-padding, var(--app-space-10xl));
        transition-property: color, background-color, border-color;
        transition-duration: var(--app-duration-standard);
        transition-timing-function: var(--app-ease-standard);
    }

    .app-radio-group--sm.app-radio-group--card .app-radio-group__item,
    .app-radio-group--sm.app-radio-group--table .app-radio-group__item {
        padding: var(--app-radio-item-padding, var(--app-space-9xl));
    }

    .app-radio-group--card .app-radio-group__item {
        border-radius: var(--app-radio-item-radius, var(--app-radius-2xl));
    }

    :is(.app-radio-group--card, .app-radio-group--table)
        .app-radio-group__item:hover:not(.is-disabled, [data-state='checked'], :has(:focus-visible)) {
        border-color: var(--app-border-accented);
        background-color: color-mix(in oklab, var(--app-bg-elevated) 50%, transparent);
    }

    :is(.app-radio-group--card, .app-radio-group--table) .app-radio-group__item:has(:focus-visible) {
        z-index: var(--app-z-local-raised);
        outline: var(--app-focus-ring-width) solid color-mix(in oklab, var(--app-primary) 25%, transparent);
    }

    :is(.app-radio-group--card, .app-radio-group--table) .app-radio-group__item:not(.is-disabled):has(:focus-visible) {
        border-color: var(--app-primary);
    }

    /* A flat table is one bordered strip: neighbours share a hairline and only
       the outer cells round. The app's md tables are dense 2rem rows. */
    .app-radio-group--table .app-radio-group__item {
        border-color: var(--app-field-border);
    }

    .app-radio-group--table.app-radio-group--md .app-radio-group__item {
        align-items: var(--app-radio-item-align, center);
        min-block-size: var(--app-radio-item-min-height, var(--app-control-height-sm));
        padding: var(--app-radio-item-padding, var(--app-space-sm) var(--app-space-6xl));
        font-size: var(--app-text-size-body-sm);
        line-height: var(--app-line-height-control);
    }

    .app-radio-group--table.app-radio-group--indicator-hidden .app-radio-group__item {
        justify-content: center;
    }

    .app-radio-group--table.app-radio-group--horizontal .app-radio-group__item + .app-radio-group__item {
        margin-inline-start: calc(-1 * var(--app-hairline-height));
    }

    .app-radio-group--table.app-radio-group--vertical .app-radio-group__item + .app-radio-group__item {
        margin-block-start: calc(-1 * var(--app-hairline-height));
    }

    .app-radio-group--table.app-radio-group--horizontal .app-radio-group__item:first-of-type {
        border-start-start-radius: var(--app-control-radius);
        border-end-start-radius: var(--app-control-radius);
    }

    .app-radio-group--table.app-radio-group--horizontal .app-radio-group__item:last-of-type {
        border-start-end-radius: var(--app-control-radius);
        border-end-end-radius: var(--app-control-radius);
    }

    .app-radio-group--table.app-radio-group--vertical .app-radio-group__item:first-of-type {
        border-start-start-radius: var(--app-control-radius);
        border-start-end-radius: var(--app-control-radius);
    }

    .app-radio-group--table.app-radio-group--vertical .app-radio-group__item:last-of-type {
        border-end-start-radius: var(--app-control-radius);
        border-end-end-radius: var(--app-control-radius);
    }

    .app-radio-group__container {
        display: flex;
        align-items: center;
        height: var(--app-control-icon-md);
        margin-block-start: var(--app-radio-container-margin-top, 0);
    }

    .app-radio-group--sm .app-radio-group__container {
        height: var(--app-control-icon-sm);
    }

    .app-radio-group--indicator-hidden .app-radio-group__container {
        height: auto;
    }

    .app-radio-group__base {
        width: var(--app-control-icon-sm);
        height: var(--app-control-icon-sm);
        overflow: hidden;
        border-radius: var(--app-radius-full);
        box-shadow: inset 0 0 0 var(--app-hairline-height) var(--app-border-accented);
        outline-color: color-mix(in oklab, var(--app-primary) 25%, transparent);
    }

    .app-radio-group--sm .app-radio-group__base {
        width: var(--app-icon-size-xs);
        height: var(--app-icon-size-xs);
    }

    .app-radio-group--xs .app-radio-group__base {
        width: var(--app-control-icon-xs);
        height: var(--app-control-icon-xs);
    }

    .app-radio-group--xs:is(.app-radio-group--card, .app-radio-group--table) .app-radio-group__item {
        padding: var(--app-radio-item-padding, var(--app-space-6xl));
    }

    .app-radio-group--list:not(.app-radio-group--indicator-hidden) .app-radio-group__base:focus-visible {
        outline-style: solid;
        outline-width: var(--app-focus-ring-width);
        box-shadow: inset 0 0 0 var(--app-hairline-height) var(--app-primary);
    }

    .app-radio-group__base:disabled {
        cursor: not-allowed;
    }

    .app-radio-group--indicator-hidden .app-radio-group__base {
        position: absolute;
        width: var(--app-hairline-height);
        height: var(--app-hairline-height);
        margin: calc(-1 * var(--app-hairline-height));
        overflow: hidden;
        clip-path: inset(50%);
        white-space: nowrap;
    }

    .app-radio-group__indicator {
        display: flex;
        align-items: center;
        justify-content: center;
        width: 100%;
        height: 100%;
        background-color: var(--app-primary);
    }

    .app-radio-group__indicator::after {
        width: var(--app-space-lg);
        height: var(--app-space-lg);
        content: '';
        border-radius: var(--app-radius-full);
        background-color: var(--app-bg);
    }

    .app-radio-group--sm .app-radio-group__indicator::after {
        width: var(--app-space-sm);
        height: var(--app-space-sm);
    }

    .app-radio-group__wrapper {
        width: 100%;
        min-inline-size: 0;
    }

    .app-radio-group--compact .app-radio-group__wrapper {
        display: flex;
        flex: 1;
    }

    .app-radio-group--indicator-start .app-radio-group__wrapper {
        margin-inline-start: var(--app-radio-wrapper-margin-start, var(--app-space-3xl));
    }

    .app-radio-group--indicator-end .app-radio-group__wrapper {
        margin-inline-end: var(--app-radio-wrapper-margin-start, var(--app-space-3xl));
    }

    .app-radio-group--indicator-hidden .app-radio-group__wrapper {
        display: flex;
        flex-direction: var(--app-radio-wrapper-direction, column);
        align-items: center;
        justify-content: center;
        gap: var(--app-radio-wrapper-gap, var(--app-space-sm));
        text-align: center;
    }

    .app-radio-group__icon {
        flex-shrink: 0;
        width: var(--app-control-icon-sm);
        height: var(--app-control-icon-sm);
    }

    .app-radio-group--sm .app-radio-group__icon {
        width: var(--app-icon-size-xs);
        height: var(--app-icon-size-xs);
    }

    .app-radio-group__label {
        display: block;
        min-inline-size: 0;
        color: var(--app-text);
        font-size: var(--app-radio-label-size, inherit);
        font-weight: var(--app-radio-label-weight, var(--app-font-weight-medium));
        line-height: var(--app-radio-label-line-height, inherit);
        white-space: var(--app-radio-label-white-space, normal);
        overflow-wrap: var(--app-radio-label-overflow-wrap, normal);
    }

    .app-radio-group--block .app-radio-group__label {
        text-align: center;
        white-space: normal;
        overflow-wrap: var(--app-radio-label-overflow-wrap, anywhere);
        font-size: var(--app-radio-label-size, var(--app-text-size-body-sm));
        font-variant-numeric: tabular-nums;
        line-height: var(--app-radio-label-line-height, var(--app-line-height-text));
    }

    .app-radio-group--compact .app-radio-group__label {
        display: flex;
        flex: 1;
        align-items: center;
        min-block-size: var(--app-compact-touch-target);
        white-space: normal;
    }

    .app-radio-group__item.is-disabled :is(.app-radio-group__label, .app-radio-group__description) {
        cursor: not-allowed;
    }

    .app-radio-group__description {
        color: var(--app-text-muted);
        font-size: var(--app-radio-description-size, inherit);
        line-height: var(--app-radio-description-line-height, inherit);
    }

    @media (pointer: coarse) {
        .app-radio-group--block .app-radio-group__item {
            min-block-size: var(--app-compact-touch-target);
        }
    }
}
</style>
