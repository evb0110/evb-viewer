<template>
    <div
        class="app-input"
        :class="[`app-input--${size}`, `app-input--${color}`, { 'app-input--highlight': highlight }, rootClass]"
        data-slot="root"
    >
        <input
            :id="field.id.value"
            ref="inputRef"
            :value="modelValue"
            :type="type"
            :disabled="disabled"
            :aria-describedby="field.describedBy.value"
            :aria-invalid="field.invalid.value || undefined"
            class="app-input__base"
            :class="{ 'app-input__base--leading': Boolean(icon), 'app-input__base--trailing': Boolean(slots.trailing) }"
            data-slot="base"
            v-bind="$attrs"
            @input="onInput"
        />
        <span
            v-if="icon"
            class="app-input__leading"
            data-slot="leading"
        >
            <AppIcon
                :name="icon"
                class="app-input__icon"
                data-slot="leadingIcon"
            />
        </span>
        <span
            v-if="slots.trailing"
            class="app-input__trailing"
            data-slot="trailing"
        >
            <slot name="trailing" />
        </span>
    </div>
</template>

<script setup lang="ts">
import type { TClassValue, TControlColor } from '@app/types/controls';
import { useAppFormField } from '@app/composables/useAppFormField';

defineOptions({ inheritAttrs: false });

const {
    id = undefined,
    type = 'text',
    size = 'md',
    color = 'primary',
    highlight = false,
    icon = undefined,
    disabled = false,
    autofocus = false,
    class: rootClass = undefined,
} = defineProps<{
    /** Classes the wrapper takes; other attributes go to the `<input>`. */
    class?: TClassValue;
    id?: string | undefined;
    type?: string;
    size?: 'xs' | 'sm' | 'md' | 'xl';
    color?: TControlColor;
    /** Rings the field in its tone, as an invalid value does. */
    highlight?: boolean;
    icon?: string | undefined;
    disabled?: boolean;
    /**
     * Focuses the field once it mounts. The native attribute only works on
     * page load, not in a dialog or panel that opens later.
     */
    autofocus?: boolean;
}>();

const modelValue = defineModel<string>({ required: true });
const slots = useSlots();
const field = useAppFormField(() => id);
const inputRef = useTemplateRef<HTMLInputElement>('inputRef');

onMounted(() => {
    if (autofocus) {
        inputRef.value?.focus();
    }
});

function onInput(event: Event) {
    if (event.target instanceof HTMLInputElement) {
        modelValue.value = event.target.value;
    }
}

defineExpose({ inputRef });
</script>

<style scoped>
@layer app-primitives {
    .app-input {
        --app-input-tone: var(--app-primary);

        position: relative;
        display: inline-flex;
        align-items: center;
    }

    .app-input--error {
        --app-input-tone: var(--app-error);
    }

    .app-input--neutral {
        --app-input-tone: var(--app-border-inverted);
    }

    .app-input__base {
        width: 100%;
        min-inline-size: var(--app-input-min-width, 0);
        min-block-size: var(--app-input-min-height, auto);
        appearance: none;
        border: 0;
        border-radius: var(--app-radius-md);
        background-color: var(--app-bg);
        box-shadow: inset 0 0 0 var(--app-hairline-height) var(--app-border-accented);
        color: var(--app-text-highlighted);
        outline-color: color-mix(in oklab, var(--app-input-tone) 25%, transparent);
        transition-property: color, background-color, border-color, box-shadow;
        transition-duration: var(--app-duration-standard);
        transition-timing-function: var(--app-ease-standard);
    }

    .app-input__base::placeholder {
        color: var(--app-text-dimmed);
    }

    .app-input__base:focus-visible {
        outline-style: solid;
        outline-width: var(--app-focus-ring-width);
        box-shadow: inset 0 0 0 var(--app-hairline-height) var(--app-input-tone);
    }

    .app-input--highlight .app-input__base {
        box-shadow: inset 0 0 0 var(--app-hairline-height) var(--app-input-tone);
    }

    .app-input__base:disabled {
        cursor: not-allowed;
        opacity: var(--app-input-disabled-opacity, 0.75);
        background-color: var(--app-input-disabled-bg, var(--app-bg));
        color: var(--app-input-disabled-color, var(--app-text-highlighted));
    }

    .app-input--xs .app-input__base {
        padding: var(--app-space-sm) var(--app-space-3xl);
        font-size: var(--app-input-font-size, var(--app-font-size-sm));
        line-height: var(--app-control-line-height-xs);
    }

    .app-input--sm .app-input__base,
    .app-input--md .app-input__base {
        padding: var(--app-space-lg) var(--app-space-6xl);
    }

    .app-input--sm .app-input__base {
        font-size: var(--app-input-font-size, var(--app-font-size-sm));
        line-height: var(--app-control-line-height-xs);
    }

    .app-input--md .app-input__base {
        font-size: var(--app-input-font-size, var(--app-font-size-base));
        line-height: var(--app-control-line-height-sm);
    }

    .app-input--xl .app-input__base {
        padding: var(--app-space-3xl) var(--app-space-9xl);
        font-size: var(--app-input-font-size, var(--app-font-size-base));
        line-height: var(--app-line-height-base);
    }

    @media (width >= 48rem) {
        .app-input--xs .app-input__base,
        .app-input--sm .app-input__base {
            font-size: var(--app-input-font-size, var(--app-font-size-xs));
            line-height: var(--app-line-height-xs);
        }

        .app-input--md .app-input__base {
            font-size: var(--app-input-font-size, var(--app-font-size-sm));
            line-height: var(--app-line-height-sm);
        }
    }

    .app-input--xs .app-input__base--leading {
        padding-inline-start: var(--app-space-17xl);
    }

    .app-input--sm .app-input__base--leading {
        padding-inline-start: var(--app-space-18xl);
    }

    .app-input--md .app-input__base--leading {
        padding-inline-start: var(--app-space-19xl);
    }

    .app-input--xs .app-input__base--trailing {
        padding-inline-end: var(--app-input-padding-inline-end, var(--app-space-17xl));
    }

    .app-input--sm .app-input__base--trailing {
        padding-inline-end: var(--app-input-padding-inline-end, var(--app-space-18xl));
    }

    .app-input--md .app-input__base--trailing {
        padding-inline-end: var(--app-input-padding-inline-end, var(--app-space-19xl));
    }

    .app-input__base:placeholder-shown {
        padding-inline-end: var(--app-input-placeholder-padding-inline-end, var(--app-input-padding-inline-end, revert-layer));
        text-overflow: var(--app-input-placeholder-text-overflow, clip);
    }

    .app-input__leading,
    .app-input__trailing {
        position: absolute;
        inset-block: 0;
        display: flex;
        align-items: center;
    }

    .app-input__leading {
        inset-inline-start: 0;
        padding-inline-start: var(--app-space-6xl);
    }

    .app-input__trailing {
        inset-inline-end: 0;
        padding-inline-end: var(--app-input-trailing-padding-inline-end, var(--app-space-6xl));
    }

    .app-input--xs .app-input__leading {
        padding-inline-start: var(--app-space-3xl);
    }

    .app-input--xs .app-input__trailing {
        padding-inline-end: var(--app-input-trailing-padding-inline-end, var(--app-space-3xl));
    }

    .app-input__icon {
        flex-shrink: 0;
        width: var(--app-control-icon-sm);
        height: var(--app-control-icon-sm);
        color: var(--app-text-dimmed);
    }

    .app-input--md .app-input__icon {
        width: var(--app-control-icon-md);
        height: var(--app-control-icon-md);
    }
}
</style>
