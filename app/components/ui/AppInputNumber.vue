<template>
    <NumberFieldRoot
        :id="field.id.value"
        v-bind="rootValueProps"
        :step="step"
        :locale="locale"
        :disabled="disabled"
        class="app-input-number"
        :class="[
            `app-input-number--${size}`,
            { 'app-input-number--compact': density === 'compact', 'app-input-number--plain': !increment && !decrement },
            rootClass,
        ]"
        data-slot="root"
        @update:model-value="emit('update:modelValue', Number.isNaN($event) ? null : $event)"
    >
        <NumberFieldInput
            class="app-input-number__base"
            :aria-describedby="field.describedBy.value"
            :aria-invalid="field.invalid.value || undefined"
            :placeholder="placeholder"
            data-slot="base"
            v-bind="$attrs"
        />
        <div
            v-if="increment"
            class="app-input-number__step app-input-number__step--increment"
            data-slot="increment"
        >
            <NumberFieldIncrement
                as-child
                :disabled="disabled || incrementDisabled"
            >
                <AppButton
                    icon="i-ph-plus"
                    color="neutral"
                    variant="link"
                    :size="size"
                    class="app-input-number__button"
                    :aria-label="t('common.increment')"
                />
            </NumberFieldIncrement>
        </div>
        <div
            v-if="decrement"
            class="app-input-number__step app-input-number__step--decrement"
            data-slot="decrement"
        >
            <NumberFieldDecrement
                as-child
                :disabled="disabled || decrementDisabled"
            >
                <AppButton
                    icon="i-ph-minus"
                    color="neutral"
                    variant="link"
                    :size="size"
                    class="app-input-number__button"
                    :aria-label="t('common.decrement')"
                />
            </NumberFieldDecrement>
        </div>
    </NumberFieldRoot>
</template>

<script setup lang="ts">
import type { TClassValue } from '@app/types/controls';
import { NumberFieldDecrement, NumberFieldIncrement, NumberFieldInput, NumberFieldRoot } from 'reka-ui';
import { useAppFormField } from '@app/composables/useAppFormField';

defineOptions({ inheritAttrs: false });

const {
    modelValue = undefined,
    min = undefined,
    max = undefined,
    step = 1,
    formatOptions = undefined,
    placeholder = undefined,
    size = 'md',
    density = 'default',
    disabled = false,
    increment = true,
    decrement = true,
    incrementDisabled = false,
    decrementDisabled = false,
    id = undefined,
    class: rootClass = undefined,
} = defineProps<{
    modelValue?: number | null | undefined;
    min?: number | undefined;
    max?: number | undefined;
    step?: number;
    formatOptions?: Intl.NumberFormatOptions | undefined;
    placeholder?: string | undefined;
    size?: 'xs' | 'sm' | 'md';
    /** Tightens stepper buttons and icons for dense inspector grids. */
    density?: 'default' | 'compact';
    disabled?: boolean;
    /** Shows the + and − steppers; a field without them takes typed values only. */
    increment?: boolean;
    decrement?: boolean;
    incrementDisabled?: boolean;
    decrementDisabled?: boolean;
    id?: string | undefined;
    /** Classes the field takes; other attributes go to the `<input>`. */
    class?: TClassValue;
}>();

const emit = defineEmits<{ 'update:modelValue': [value: number | null] }>();
const { t, locale } = useTypedI18n();
const field = useAppFormField(() => id);

const rootValueProps = computed(() => ({
    ...(modelValue === undefined || modelValue === null ? {} : { modelValue }),
    ...(min === undefined ? {} : { min }),
    ...(max === undefined ? {} : { max }),
    ...(formatOptions === undefined ? {} : { formatOptions }),
}));
</script>

<style scoped>
@layer app-primitives {
    .app-input-number {
        position: relative;
        display: inline-flex;
        align-items: center;
    }

    .app-input-number__base {
        width: 100%;
        min-inline-size: var(--app-input-number-min-width, 0);
        min-block-size: var(--app-input-number-min-height, auto);
        border: 0;
        border-radius: var(--app-radius-md);
        background-color: var(--app-bg);
        box-shadow: inset 0 0 0 var(--app-hairline-height) var(--app-border-accented);
        color: var(--app-text-highlighted);
        font-variant-numeric: tabular-nums;
        text-align: center;
        outline-color: color-mix(in oklab, var(--app-primary) 25%, transparent);
        transition-property: color, background-color, box-shadow;
        transition-duration: var(--app-duration-standard);
        transition-timing-function: var(--app-ease-standard);
    }

    .app-input-number__base::placeholder {
        color: var(--app-text-dimmed);
    }

    .app-input-number__base:focus-visible {
        outline-style: solid;
        outline-width: var(--app-focus-ring-width);
        box-shadow: inset 0 0 0 var(--app-hairline-height) var(--app-primary);
    }

    .app-input-number__base[aria-invalid='true'] {
        box-shadow: inset 0 0 0 var(--app-hairline-height) var(--app-error);
    }

    .app-input-number__base:disabled {
        cursor: not-allowed;
        opacity: var(--app-input-disabled-opacity, 0.75);
        background-color: var(--app-input-disabled-bg, var(--app-bg));
        color: var(--app-input-disabled-color, var(--app-text-highlighted));
    }

    /* The app's fields are dense: a md number field is a 2rem row of 13px text. */
    .app-input-number--md .app-input-number__base {
        min-block-size: var(--app-input-number-min-height, var(--app-control-height-sm));
        padding-block: var(--app-space-sm);
        padding-inline: var(--app-input-number-padding-inline, var(--app-space-19xl));
        border-radius: var(--app-control-radius);
        font-size: var(--app-input-number-font-size, var(--app-text-size-body-sm));
        line-height: var(--app-line-height-control);
    }

    .app-input-number--sm .app-input-number__base {
        padding-block: var(--app-space-lg);
        padding-inline: var(--app-input-number-padding-inline, var(--app-space-18xl));
        font-size: var(--app-input-number-font-size, var(--app-font-size-sm));
        line-height: var(--app-control-line-height-xs);
    }

    .app-input-number--xs .app-input-number__base {
        padding-block: var(--app-space-sm);
        padding-inline: var(--app-input-number-padding-inline, var(--app-space-17xl));
        font-size: var(--app-input-number-font-size, var(--app-font-size-sm));
        line-height: var(--app-control-line-height-xs);
    }

    @media (width >= 48rem) {
        .app-input-number--sm .app-input-number__base,
        .app-input-number--xs .app-input-number__base {
            font-size: var(--app-input-number-font-size, var(--app-font-size-xs));
        }
    }

    .app-input-number--plain .app-input-number__base {
        padding-inline: var(--app-input-number-padding-inline, var(--app-space-6xl));
        text-align: start;
    }

    .app-input-number__step {
        position: absolute;
        inset-block: 0;
        display: flex;
        align-items: center;
    }

    .app-input-number__step--increment {
        inset-inline-end: 0;
        padding-inline-end: var(--app-input-number-step-padding, var(--app-space-sm));
    }

    .app-input-number__step--decrement {
        inset-inline-start: 0;
        padding-inline-start: var(--app-input-number-step-padding, var(--app-space-sm));
    }

    .app-input-number--compact .app-input-number__step--increment,
    .app-input-number--compact .app-input-number__step--decrement {
        padding-inline: var(--app-input-number-step-padding, var(--app-space-3xs));
    }

    .app-input-number .app-input-number__step .app-input-number__button {
        color: var(--app-text-toned);
        min-inline-size: var(--app-input-number-button-size, auto);
        min-block-size: var(--app-input-number-button-size, auto);
        justify-content: center;
    }

    .app-input-number--compact .app-input-number__step .app-input-number__button {
        width: var(--app-input-number-button-size, var(--app-control-height-xs));
        height: var(--app-input-number-button-size, var(--app-control-height-xs));
        padding: 0;

        --app-button-icon-size: var(--app-input-number-icon-size, var(--app-icon-size-xs));
    }

    .app-input-number .app-input-number__step .app-input-number__button:hover:enabled {
        color: var(--app-text-highlighted);
    }
}
</style>
