<template>
    <button
        :type="type"
        class="app-button"
        :class="[
            `app-button--${color}`,
            `app-button--${variant}`,
            `app-button--${size}`,
            { 'app-button--square': isSquare(), 'app-button--block': block, 'app-button--wrap': wrapLabel },
        ]"
        :disabled="disabled || loading"
    >
        <slot name="leading">
            <AppIcon
                v-if="leadingIconName"
                :name="leadingIconName"
                class="app-button__icon"
                :class="[iconClass, { 'app-spin': loading }]"
            />
        </slot>
        <slot>
            <span
                v-if="label !== undefined && label !== null"
                class="app-button__label"
                data-slot="label"
                >{{ label }}</span
            >
        </slot>
        <slot name="trailing">
            <AppIcon
                v-if="trailingIconName"
                :name="trailingIconName"
                class="app-button__icon app-button__icon--trailing"
                :class="[iconClass, { 'app-spin': loading && !leadingIconName }]"
            />
        </slot>
    </button>
</template>

<script setup lang="ts">
import type { TControlColor, TControlSize, TControlVariant } from '@app/types/controls';

const {
    label = undefined,
    icon = undefined,
    trailingIcon = undefined,
    iconClass = undefined,
    trailing = false,
    color = 'primary',
    variant = 'solid',
    size = 'md',
    square = false,
    block = false,
    wrapLabel = false,
    loading = false,
    loadingIcon = 'i-ph-circle-notch',
    disabled = false,
    type = 'button',
} = defineProps<{
    label?: string | null | undefined;
    /** Leading icon, or the trailing one with `trailing`. */
    icon?: string | undefined;
    trailingIcon?: string | undefined;
    /** A shared icon role such as `compact-topbar-icon`, sizing the icon with its peers. */
    iconClass?: string | undefined;
    trailing?: boolean | undefined;
    color?: TControlColor | undefined;
    variant?: TControlVariant | undefined;
    size?: TControlSize | undefined;
    /** Equal padding on every side; implied for an icon-only button. */
    square?: boolean | undefined;
    block?: boolean | undefined;
    /** Wraps the button label across lines instead of truncating with an ellipsis. */
    wrapLabel?: boolean | undefined;
    /** Disables the button and spins `loadingIcon` in place of its icon. */
    loading?: boolean | undefined;
    loadingIcon?: string | undefined;
    disabled?: boolean | undefined;
    type?: 'button' | 'submit' | 'reset' | undefined;
}>();

const slots = useSlots();

// Slots are read on render: an icon-only button pads equally on every side.
function isSquare() {
    return square === true || (!slots.default && (label === undefined || label === null));
}
const leadingIconName = computed(() => {
    if (trailing && !trailingIcon) {
        return undefined;
    }
    return loading ? loadingIcon : trailing ? undefined : icon;
});
const trailingIconName = computed(() => {
    if (loading && !leadingIconName.value) {
        return loadingIcon;
    }
    return trailingIcon ?? (trailing ? icon : undefined);
});
</script>

<style scoped>
@layer app-primitives {
    .app-button {
        --app-button-tone: var(--app-primary);

        display: inline-flex;
        align-items: center;
        border-radius: var(--app-control-radius);
        font-weight: var(--app-font-weight-medium);
        outline-color: color-mix(in oklab, var(--app-button-tone) 25%, transparent);
        transition-property: color, background-color, border-color, box-shadow;
        transition-duration: var(--app-duration-standard);
        transition-timing-function: var(--app-ease-standard);
    }

    .app-button:focus-visible {
        outline-style: solid;
        outline-width: var(--app-focus-ring-width);
    }

    .app-button:disabled {
        cursor: not-allowed;
        opacity: var(--app-toolbar-control-disabled-opacity);
    }

    .app-button__label {
        display: var(--app-button-label-display, inline);
        min-inline-size: 0;
        overflow: var(--app-button-label-overflow, hidden);
        text-overflow: var(--app-button-label-text-overflow, ellipsis);
        white-space: var(--app-button-label-white-space, nowrap);
        overflow-wrap: var(--app-button-label-overflow-wrap, normal);
        line-height: var(--app-button-label-line-height, inherit);
        text-align: var(--app-button-label-align, inherit);
    }

    .app-button--wrap .app-button__label {
        overflow: visible;
        text-overflow: clip;
        white-space: normal;
        overflow-wrap: break-word;
    }

    html[data-shell-layout='compact'] .app-button__label {
        overflow: var(--app-button-label-overflow, visible);
        text-overflow: var(--app-button-label-text-overflow, clip);
        white-space: var(--app-button-label-white-space, normal);
        overflow-wrap: var(--app-button-label-overflow-wrap, break-word);
    }

    @media (pointer: coarse) {
        html[data-shell-runtime='browser'] .app-button__label {
            overflow: var(--app-button-label-overflow, visible);
            text-overflow: var(--app-button-label-text-overflow, clip);
            white-space: var(--app-button-label-white-space, normal);
            overflow-wrap: var(--app-button-label-overflow-wrap, break-word);
        }
    }

    .app-button__icon {
        display: var(--app-button-icon-display, inline-block);
        flex-shrink: 0;
    }

    .app-button__icon--trailing {
        display: inline-block;
    }

    .app-button--xs {
        gap: var(--app-space-sm);
        padding: var(--app-space-sm) var(--app-space-3xl);
        font-size: var(--app-font-size-xs);
        line-height: var(--app-line-height-xs);
    }

    .app-button--sm {
        gap: var(--app-space-lg);
        padding: var(--app-space-lg) var(--app-space-6xl);
        font-size: var(--app-font-size-xs);
        line-height: var(--app-line-height-xs);
    }

    .app-button--md {
        gap: var(--app-space-lg);
        padding: var(--app-space-lg) var(--app-space-6xl);
        font-size: var(--app-font-size-sm);
        line-height: var(--app-line-height-sm);
    }

    .app-button--lg,
    .app-button--xl {
        gap: var(--app-space-3xl);
        padding: var(--app-space-3xl) var(--app-space-9xl);
        font-size: var(--app-font-size-sm);
        line-height: var(--app-line-height-sm);
    }

    .app-button--xl {
        font-size: var(--app-font-size-base);
        line-height: var(--app-line-height-base);
    }

    .app-button--xs .app-button__icon,
    .app-button--sm .app-button__icon {
        width: var(--app-button-icon-size, var(--app-control-icon-sm));
        height: var(--app-button-icon-size, var(--app-control-icon-sm));
    }

    .app-button--md .app-button__icon,
    .app-button--lg .app-button__icon {
        width: var(--app-button-icon-size, var(--app-control-icon-md));
        height: var(--app-button-icon-size, var(--app-control-icon-md));
    }

    .app-button--xl .app-button__icon {
        width: var(--app-button-icon-size, var(--app-control-icon-lg));
        height: var(--app-button-icon-size, var(--app-control-icon-lg));
    }

    .app-button--square.app-button--xs {
        padding: var(--app-space-sm);
    }

    .app-button--square.app-button--sm,
    .app-button--square.app-button--md {
        padding: var(--app-space-lg);
    }

    .app-button--square.app-button--lg,
    .app-button--square.app-button--xl {
        padding: var(--app-space-3xl);
    }

    .app-button--block {
        width: 100%;
        justify-content: center;
    }

    .app-button--block .app-button__icon--trailing {
        margin-inline-start: auto;
    }

    .app-button--success {
        --app-button-tone: var(--app-success);
    }

    .app-button--info {
        --app-button-tone: var(--app-info);
    }

    .app-button--warning {
        --app-button-tone: var(--app-warning);
    }

    .app-button--error {
        --app-button-tone: var(--app-error);
    }

    .app-button--neutral {
        --app-button-tone: var(--app-border-inverted);
    }

    /* Tinted tones */
    .app-button--solid:not(.app-button--neutral) {
        background-color: var(--app-button-tone);
        color: var(--app-text-inverted);
    }

    .app-button--solid:not(.app-button--neutral):is(:hover, :active):enabled {
        background-color: color-mix(in oklab, var(--app-button-tone) 88%, var(--app-text));
    }

    .app-button--solid.app-button--primary {
        color: var(--app-primary-fg);
        font-weight: var(--app-font-weight-semibold);
    }

    .app-button--solid.app-button--primary:is(:hover, :active):enabled {
        background-color: var(--app-primary-hover);
    }

    .app-button--outline:not(.app-button--neutral) {
        box-shadow: inset 0 0 0 var(--app-hairline-height) color-mix(in oklab, var(--app-button-tone) 50%, transparent);
        color: var(--app-button-tone);
    }

    .app-button--subtle:not(.app-button--neutral) {
        box-shadow: inset 0 0 0 var(--app-hairline-height) color-mix(in oklab, var(--app-button-tone) 25%, transparent);
    }

    .app-button--soft:not(.app-button--neutral),
    .app-button--subtle:not(.app-button--neutral) {
        background-color: color-mix(in oklab, var(--app-button-tone) 10%, transparent);
        color: var(--app-button-tone);
    }

    .app-button--soft:not(.app-button--neutral):is(:hover, :active):enabled,
    .app-button--subtle:not(.app-button--neutral):is(:hover, :active):enabled {
        background-color: color-mix(in oklab, var(--app-button-tone) 15%, transparent);
    }

    .app-button--ghost:not(.app-button--neutral),
    .app-button--link:not(.app-button--neutral) {
        color: var(--app-button-tone);
    }

    .app-button--outline:not(.app-button--neutral):is(:hover, :active):enabled,
    .app-button--ghost:not(.app-button--neutral):is(:hover, :active):enabled {
        background-color: color-mix(in oklab, var(--app-button-tone) 10%, transparent);
    }

    .app-button--link:not(.app-button--neutral):is(:hover, :active):enabled {
        color: color-mix(in oklab, var(--app-button-tone) 75%, transparent);
    }

    .app-button--outline:not(.app-button--neutral):focus-visible,
    .app-button--subtle:not(.app-button--neutral):focus-visible {
        box-shadow: inset 0 0 0 var(--app-hairline-height) var(--app-button-tone);
    }

    /* Neutral tone */
    .app-button--neutral.app-button--solid {
        background-color: var(--app-bg-inverted);
        color: var(--app-text-inverted);
    }

    .app-button--neutral.app-button--solid:is(:hover, :active):enabled {
        background-color: color-mix(in oklab, var(--app-bg-inverted) 90%, transparent);
    }

    .app-button--neutral.app-button--outline,
    .app-button--neutral.app-button--subtle {
        box-shadow: inset 0 0 0 var(--app-hairline-height) var(--app-border-accented);
        color: var(--app-text);
    }

    .app-button--neutral.app-button--outline {
        background-color: var(--app-bg);
    }

    .app-button--neutral.app-button--soft,
    .app-button--neutral.app-button--subtle {
        background-color: var(--app-bg-elevated);
        color: var(--app-text);
    }

    .app-button--neutral.app-button--outline:is(:hover, :active):enabled,
    .app-button--neutral.app-button--ghost:is(:hover, :active):enabled {
        background-color: var(--app-chrome-hover);
    }

    .app-button--neutral.app-button--soft:is(:hover, :active):enabled,
    .app-button--neutral.app-button--subtle:is(:hover, :active):enabled {
        background-color: color-mix(in oklab, var(--app-bg-accented) 75%, transparent);
    }

    .app-button--neutral.app-button--outline:focus-visible,
    .app-button--neutral.app-button--subtle:focus-visible {
        box-shadow: inset 0 0 0 var(--app-hairline-height) var(--app-border-inverted);
    }

    .app-button--neutral.app-button--ghost {
        color: var(--app-text);
    }

    .app-button--neutral.app-button--link {
        color: var(--app-text-muted);
    }

    .app-button--neutral.app-button--link:is(:hover, :active):enabled {
        color: var(--app-text);
    }
}
</style>
