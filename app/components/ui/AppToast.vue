<template>
    <ToastRoot
        ref="rootRef"
        v-slot="{ remaining, duration: totalDuration, open: isOpen }"
        :open="open"
        v-bind="duration === undefined ? {} : { duration }"
        class="app-toast"
        :class="[`app-toast--${color}`, toastClass]"
        data-orientation="vertical"
        data-slot="root"
        :style="{ '--toast-height': height }"
        @update:open="emit('update:open', $event)"
    >
        <AppIcon
            v-if="icon"
            :name="icon"
            class="app-toast__icon"
        />
        <div
            ref="wrapperRef"
            class="app-toast__wrapper"
        >
            <ToastTitle
                v-if="title"
                class="app-toast__title"
                data-slot="title"
                >{{ title }}</ToastTitle
            >
            <ToastDescription
                v-if="description"
                class="app-toast__description"
                :class="{ 'app-toast__description--after-title': Boolean(title) }"
                data-slot="description"
            >
                <component
                    :is="description"
                    v-if="typeof description === 'function'"
                />
                <template v-else>{{ description }}</template>
            </ToastDescription>
            <div
                v-if="actions?.length"
                class="app-toast__actions"
            >
                <ToastAction
                    v-for="(action, index) in actions"
                    :key="index"
                    :alt-text="action.label || 'Action'"
                    as-child
                    @click.stop
                >
                    <AppButton
                        size="xs"
                        :color="color ?? 'primary'"
                        class="app-toast__action"
                        wrap-label
                        v-bind="action"
                    />
                </ToastAction>
            </div>
        </div>
        <div
            v-if="close"
            class="app-toast__close-cell"
        >
            <ToastClose as-child>
                <AppButton
                    icon="i-ph-x"
                    color="neutral"
                    variant="link"
                    class="app-toast__close"
                    :aria-label="t('common.close')"
                    data-slot="close"
                    @click.stop
                />
            </ToastClose>
        </div>
        <div
            v-if="progress && isOpen && remaining > 0 && totalDuration"
            role="progressbar"
            :aria-valuenow="Math.round((remaining / totalDuration) * 100)"
            aria-valuemin="0"
            aria-valuemax="100"
            class="app-toast__progress"
        >
            <div
                class="app-toast__progress-indicator"
                :style="{ transform: `translateX(-${100 - (remaining / totalDuration) * 100}%)` }"
            />
        </div>
    </ToastRoot>
</template>

<script setup lang="ts">
import { useResizeObserver } from '@vueuse/core';
import { ToastAction, ToastClose, ToastDescription, ToastRoot, ToastTitle } from 'reka-ui';
import type { VNode } from 'vue';
import type { IAppToastAction } from '@app/composables/useToast';
import type { TControlColor } from '@app/types/controls';

const {
    title = undefined,
    description = undefined,
    icon = undefined,
    color = 'primary',
    actions = undefined,
    duration = undefined,
    progress = true,
    close = true,
    open = true,
    class: toastClass = undefined,
} = defineProps<{
    title?: string | undefined;
    description?: string | (() => VNode) | undefined;
    icon?: string | undefined;
    color?: TControlColor | undefined;
    actions?: readonly IAppToastAction[] | undefined;
    duration?: number | undefined;
    progress?: boolean | undefined;
    close?: boolean | undefined;
    open?: boolean | undefined;
    class?: string | undefined;
}>();

const emit = defineEmits<{ 'update:open': [value: boolean] }>();
const { t } = useTypedI18n();

const rootRef = useTemplateRef<{ $el?: Element }>('rootRef');
const wrapperRef = useTemplateRef<HTMLDivElement>('wrapperRef');
const toastElement = computed(
    () => wrapperRef.value?.parentElement ?? (rootRef.value?.$el instanceof HTMLElement ? rootRef.value.$el : null),
);
const height = ref(0);

function measureHeight() {
    height.value = toastElement.value?.getBoundingClientRect().height ?? 0;
}

watch(toastElement, measureHeight, { immediate: true });
useResizeObserver(toastElement, measureHeight);

defineExpose({ height });
</script>

<style scoped>
@layer app-primitives {
    /* Reka renders the viewport inside a wrapper and teleports each toast into
       it, so neither element takes this component's scope attribute; rules for
       them are global. */
    :global(.app-toast) {
        --app-toast-tone: var(--app-primary);

        position: relative;
        display: flex;
        align-items: flex-start;
        gap: var(--app-space-6xl);
        overflow: hidden;
        padding: var(--app-space-12xl);
        border-radius: var(--app-radius-xl);
        background-color: var(--app-surface-overlay);
        box-shadow:
            0 0 0 var(--app-hairline-height) var(--app-border),
            var(--app-shadow-popup);
        outline-color: color-mix(in oklab, var(--app-toast-tone) 25%, transparent);
    }

    :global(.app-toast:focus-visible) {
        outline-style: solid;
        outline-width: var(--app-focus-ring-width);
        box-shadow:
            0 0 0 var(--app-hairline-height) var(--app-toast-tone),
            var(--app-shadow-popup);
    }

    :global(.app-toast--success) {
        --app-toast-tone: var(--app-success);
    }

    :global(.app-toast--info) {
        --app-toast-tone: var(--app-info);
    }

    :global(.app-toast--warning) {
        --app-toast-tone: var(--app-warning);
    }

    :global(.app-toast--error) {
        --app-toast-tone: var(--app-error);
    }

    :global(.app-toast--neutral) {
        --app-toast-tone: var(--app-text-highlighted);
    }

    .app-toast__icon {
        flex-shrink: 0;
        width: var(--app-control-icon-md);
        height: var(--app-control-icon-md);
        color: var(--app-toast-tone);
    }

    .app-toast__wrapper {
        display: flex;
        flex: 1;
        flex-direction: column;
        width: 0;
    }

    .app-toast__title {
        color: var(--app-text-highlighted);
        font-size: var(--app-font-size-sm);
        font-weight: var(--app-font-weight-medium);
        line-height: var(--app-line-height-sm);
    }

    /* Toasts name files, and file names often have no break opportunity; a long
       path scrolls inside a toast of bounded height instead of growing it. */
    .app-toast__description {
        color: var(--app-text-muted);
        font-size: var(--app-font-size-sm);
        line-height: var(--app-line-height-body);
        max-block-size: 6lh;
        overflow-wrap: anywhere;
        overflow-y: auto;
        scrollbar-color: var(--app-scrollbar-thumb) var(--app-scrollbar-track);
    }

    html[data-shell-layout='compact'] .app-toast__description {
        max-block-size: 10lh;
    }

    @media (pointer: coarse) and (orientation: landscape) {
        html[data-shell-layout='compact'] .app-toast__description {
            max-block-size: 4lh;
        }
    }

    .app-toast__description--after-title {
        margin-top: var(--app-space-sm);
    }

    /* Toast actions are full sentences in some languages: wrap them instead of truncating. */
    .app-toast__actions {
        --app-button-label-align: start;

        display: flex;
        flex-shrink: 0;
        align-items: flex-start;
        gap: var(--app-space-lg);
        margin-top: var(--app-space-6xl);
    }

    .app-toast__action {
        max-inline-size: 100%;
        block-size: auto;
    }

    .app-toast__close-cell {
        display: flex;
        flex-shrink: 0;
        align-items: center;
        gap: var(--app-space-lg);
    }

    .app-toast .app-toast__close {
        padding: 0;
    }

    html[data-shell-layout='compact'] .app-toast__action,
    html[data-shell-layout='compact'] .app-toast__close {
        min-inline-size: var(--app-compact-touch-target);
        min-block-size: var(--app-compact-touch-target);
    }

    .app-toast__progress {
        position: absolute;
        inset-inline: 0;
        bottom: 0;
        overflow: hidden;
        height: var(--app-space-sm);
        border-radius: var(--app-radius-full);
        background-color: var(--app-bg-accented);
        transform: translateZ(0);
    }

    .app-toast__progress-indicator {
        width: 100%;
        height: 100%;
        border-radius: var(--app-radius-full);
        background-color: var(--app-toast-tone);
        transition: transform var(--app-duration-overlay) var(--app-ease-out);
    }

    @media (prefers-reduced-motion: reduce) {
        .app-toast__progress-indicator {
            transition: none;
        }
    }
}
</style>
