<template>
    <ToastProvider
        swipe-direction="right"
        :duration="5000"
    >
        <!-- Before the app, so the viewport's place in the body is under every
             dialog the app mounts where neither has a layer of its own. -->
        <ToastPortal>
            <ToastViewport
                class="app-toaster app-toast-viewport"
                :data-expanded="expanded"
                :style="{
                    '--toaster-front-height': `${frontHeight}px`,
                    '--toaster-height': `${stackHeight}px`,
                }"
                @mouseenter="hovered = true"
                @mouseleave="hovered = false"
            />
        </ToastPortal>

        <slot />

        <AppToast
            v-for="(toast, index) of toasts"
            :key="toast.id"
            ref="toastRefs"
            v-bind="toastProps(toast)"
            class="app-toaster__toast"
            :data-expanded="expanded"
            :data-front="!expanded && index === toasts.length - 1"
            :data-pulsing="toast.duplicateCount ? (toast.duplicateCount % 2 === 0 ? 'even' : 'odd') : undefined"
            :style="toastStyle(index)"
            @update:open="onUpdateOpen($event, toast.id)"
        />
    </ToastProvider>
</template>

<script setup lang="ts">
import { omit } from 'es-toolkit/object';
import { ToastPortal, ToastProvider, ToastViewport } from 'reka-ui';
import AppToast from '@app/components/ui/AppToast.vue';
import type { IAppToast } from '@app/composables/useToast';

const { expand = true } = defineProps<{
    /** Shows every toast in full; false collapses the stack until it is hovered. */
    expand?: boolean;
}>();

const { toasts, remove } = useToast();

const hovered = ref(false);
const expanded = computed(() => expand || hovered.value);
const toastRefs = useTemplateRef<Array<{ height: number }>>('toastRefs');
const heights = computed(() => (toastRefs.value ?? []).map((entry) => entry.height));
const gapPx = 16;
const stackHeight = computed(() => heights.value.reduce((total, height) => total + height + gapPx, 0));
const frontHeight = computed(() => heights.value.at(-1) ?? 0);

function toastProps(toast: IAppToast) {
    return omit(toast, ['id', 'duplicateCount', 'updating']);
}

// Toasts stack upward from the bottom-right corner: each sits above the ones
// raised after it, offset by their measured heights.
function toastStyle(index: number) {
    const before = toasts.value.length - 1 - index;
    const offset = heights.value.slice(index + 1).reduce((total, height) => total + height + gapPx, 0);
    return {
        '--toaster-index': String(index),
        '--toaster-before': String(before),
        '--toaster-offset': String(offset),
        '--toaster-scale': expanded.value ? '1' : 'calc(1 - var(--toaster-before) * 0.05)',
        '--toaster-translate': expanded.value ? 'calc(var(--toaster-offset) * -1px)' : 'calc(var(--toaster-before) * -16px)',
        '--toaster-transform': 'translateY(var(--toaster-translate)) scale(var(--toaster-scale))',
    };
}

function onUpdateOpen(open: boolean, id: string | number) {
    if (!open) {
        remove(id);
    }
}
</script>

<style scoped>
@layer app-primitives {
    /* Reka renders the viewport inside a wrapper and teleports each toast into
       it, so neither element takes this component's scope attribute; rules for
       them are global. */
    :global(.app-toaster) {
        position: fixed;
        right: var(--app-space-12xl);
        bottom: var(--app-space-12xl);
        z-index: var(--app-z-toast);
        isolation: isolate;
        display: flex;
        flex-direction: column;
        width: calc(100% - var(--app-overlay-viewport-gutter));
    }

    :global(.app-toaster:focus) {
        outline: none;
    }

    :global(.app-toaster[data-expanded='true']) {
        height: var(--toaster-height);
    }

    @media (width >= 40rem) {
        :global(.app-toaster) {
            width: var(--app-toaster-width);
        }
    }

    :global(.app-toaster__toast) {
        position: absolute;
        inset-inline: 0;
        bottom: 0;
        z-index: var(--toaster-index);
        pointer-events: auto;
        transform: var(--toaster-transform);
        transition-property: transform, translate, height;
        transition-duration: var(--app-duration-overlay);
        transition-timing-function: var(--app-ease-out);
    }

    :global(.app-toaster__toast[data-expanded='false'][data-front='false']) {
        height: var(--toaster-front-height);
    }

    :global(.app-toaster__toast[data-front='false'] > *) {
        transition: opacity var(--app-duration-menu);
    }

    :global(.app-toaster__toast[data-expanded='false'][data-front='false'] > *) {
        opacity: 0;
    }

    :global(.app-toaster__toast[data-state='open']) {
        animation: app-toast-slide-in var(--app-duration-overlay) var(--app-ease-out);
    }

    :global(.app-toaster__toast[data-state='closed']) {
        animation: app-toast-closed var(--app-duration-overlay) var(--app-ease-out);
    }

    :global(.app-toaster__toast[data-swipe='move']) {
        translate: var(--reka-toast-swipe-move-x) 0;
        transition: none;
    }

    :global(.app-toaster__toast[data-swipe='cancel']) {
        translate: 0 0;
    }

    :global(.app-toaster__toast[data-swipe='end']) {
        translate: var(--reka-toast-swipe-end-x) 0;
        animation: app-toast-slide-right var(--app-duration-overlay) var(--app-ease-out);
    }

    @media (prefers-reduced-motion: no-preference) {
        :global(.app-toaster__toast[data-state='open'][data-pulsing='odd']) {
            animation: app-toast-pulse-a var(--app-duration-overlay) var(--app-ease-out);
        }

        :global(.app-toaster__toast[data-state='open'][data-pulsing='even']) {
            animation: app-toast-pulse-b var(--app-duration-overlay) var(--app-ease-out);
        }
    }

    @media (prefers-reduced-motion: reduce) {
        :global(.app-toaster__toast) {
            transition: none;
        }
    }
}

@keyframes app-toast-slide-in {
    from {
        transform: translateY(100%);
    }

    to {
        transform: var(--toaster-transform);
    }
}

@keyframes app-toast-closed {
    from {
        transform: var(--toaster-transform);
    }

    to {
        transform: translateY(calc((var(--toaster-offset) - var(--toast-height)) * -1px));
    }
}

@keyframes app-toast-slide-right {
    from {
        transform: translateX(0) translateY(var(--toaster-translate));
    }

    to {
        transform: translateX(100%) translateY(var(--toaster-translate));
    }
}

@keyframes app-toast-pulse-a {
    0%,
    100% {
        scale: 1;
    }

    50% {
        scale: 1.04;
    }
}

@keyframes app-toast-pulse-b {
    0%,
    100% {
        scale: 1;
    }

    50% {
        scale: 1.04;
    }
}

@media (prefers-reduced-motion: reduce) {
    @keyframes app-toast-slide-in {
        from {
            opacity: 0;
        }

        to {
            opacity: 1;
        }
    }

    @keyframes app-toast-closed {
        from {
            opacity: 1;
        }

        to {
            opacity: 0;
        }
    }
}
</style>
