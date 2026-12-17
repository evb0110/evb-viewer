<template>
    <DialogRoot
        v-slot="{ close: closeDialog }"
        :open="open"
        @update:open="emit('update:open', $event)"
    >
        <!-- The default slot is the control that opens the dialog. -->
        <DialogTrigger
            v-if="slots.default"
            as-child
        >
            <slot />
        </DialogTrigger>
        <DialogPortal>
            <DialogOverlay
                class="app-modal-overlay"
                :class="{ 'app-modal--animated': transition }"
                data-slot="overlay"
            />
            <DialogContent
                class="app-modal"
                :class="[
                    fullscreen ? 'app-modal--fullscreen app-task-page' : 'app-modal--floating',
                    { 'app-modal--animated': transition },
                    contentClass,
                ]"
                data-slot="content"
                v-bind="content"
                v-on="dismissGuards"
                @after-enter="emit('after:enter')"
                @after-leave="emit('after:leave')"
            >
                <VisuallyHidden
                    v-if="!description && !slots.description"
                    as-child
                >
                    <DialogDescription />
                </VisuallyHidden>
                <div
                    class="app-modal__header app-scroll-region--balanced"
                    :class="headerClass"
                    data-slot="header"
                >
                    <div
                        class="app-modal__wrapper"
                        data-slot="wrapper"
                    >
                        <DialogTitle
                            class="app-modal__title"
                            data-slot="title"
                        >
                            <slot name="title">{{ title }}</slot>
                        </DialogTitle>
                        <DialogDescription
                            v-if="description || slots.description"
                            class="app-modal__description"
                            data-slot="description"
                        >
                            <slot name="description">{{ description }}</slot>
                        </DialogDescription>
                    </div>
                    <DialogClose
                        v-if="close || slots.close"
                        as-child
                    >
                        <slot name="close">
                            <AppButton
                                icon="i-ph-x"
                                color="neutral"
                                variant="ghost"
                                class="app-modal__close"
                                :class="closeClass"
                                :aria-label="t('common.close')"
                                :disabled="typeof close === 'object' && close.disabled === true"
                                data-slot="close"
                            />
                        </slot>
                    </DialogClose>
                </div>
                <div
                    v-if="slots.body"
                    class="app-modal__body app-scrollbar app-scroll-region--balanced"
                    :class="bodyClass"
                    data-slot="body"
                >
                    <slot
                        name="body"
                        :close="closeDialog"
                    />
                </div>
                <div
                    v-if="slots.footer"
                    class="app-modal__footer app-scroll-region--balanced"
                    :class="footerClass"
                    data-slot="footer"
                >
                    <slot
                        name="footer"
                        :close="closeDialog"
                    />
                </div>
            </DialogContent>
        </DialogPortal>
    </DialogRoot>
</template>

<script setup lang="ts">
import type { TClassValue } from '@app/types/controls';
import {
    DialogClose,
    DialogContent,
    DialogDescription,
    DialogOverlay,
    DialogPortal,
    DialogRoot,
    DialogTitle,
    DialogTrigger,
    VisuallyHidden,
} from 'reka-ui';

type TModalContentOptions = Record<string, unknown>;
const {
    open = false,
    title = undefined,
    description = undefined,
    fullscreen = false,
    transition = true,
    dismissible = true,
    close = true,
    content = undefined,
    contentClass = undefined,
    bodyClass = undefined,
    footerClass = undefined,
    headerClass = undefined,
    closeClass = undefined,
} = defineProps<{
    open?: boolean;
    title?: string | undefined;
    description?: string | undefined;
    /** Covers the viewport as a task page (phones and compact windows). */
    fullscreen?: boolean;
    transition?: boolean;
    /** Escape and outside clicks close the dialog unless false. */
    dismissible?: boolean;
    /** Shows the header Close button; `{ disabled: true }` keeps it visible but inert. */
    close?: boolean | { disabled?: boolean };
    /** Forwarded to reka-ui `DialogContent` (focus hooks and outside-interaction handlers). */
    content?: TModalContentOptions | undefined;
    contentClass?: TClassValue;
    bodyClass?: TClassValue;
    footerClass?: TClassValue;
    headerClass?: TClassValue;
    closeClass?: TClassValue;
}>();

const emit = defineEmits<{
    'update:open': [value: boolean];
    'after:enter': [];
    'after:leave': [];
    'close:prevent': [];
}>();

const slots = useSlots();
const { t } = useTypedI18n();
const { trackModalOpen } = useOpenModalState();
trackModalOpen(() => open);

function preventDismissal(event: Event) {
    event.preventDefault();
    emit('close:prevent');
}

// A busy dialog keeps Escape and outside clicks from closing it; reka-ui still
// traps focus and restores it when the dialog does close.
const dismissGuards = computed(() => (dismissible ? {} : { interactOutside: preventDismissal, escapeKeyDown: preventDismissal }));
</script>

<style scoped>
@layer app-primitives {
    .app-modal-overlay {
        position: fixed;
        inset: 0;
        background-color: color-mix(in oklab, var(--app-bg-elevated) 75%, transparent);
    }

    .app-modal {
        position: fixed;
        display: flex;
        flex-direction: column;
        background-color: var(--app-bg);
    }

    .app-modal:focus {
        outline: none;
    }

    .app-modal > :not(:last-child) {
        border-block-end: var(--app-hairline-height) solid var(--app-border);
    }

    .app-modal--floating {
        top: 50%;
        left: 50%;
        translate: -50% -50%;
        width: calc(100vw - var(--app-overlay-viewport-gutter));
        max-width: var(--app-modal-max-width);
        max-height: calc(100dvh - var(--app-overlay-viewport-gutter));
        overflow: hidden;
        border-radius: var(--app-radius-2xl);
        box-shadow:
            0 0 0 var(--app-hairline-height) var(--app-border),
            var(--app-shadow-lg);
    }

    .app-modal--fullscreen {
        inset: 0;
    }

    .app-modal-overlay.app-modal--animated[data-state='open'] {
        animation: app-fade-in var(--app-duration-overlay) var(--app-ease-out);
    }

    .app-modal-overlay.app-modal--animated[data-state='closed'] {
        animation: app-fade-out var(--app-duration-overlay) var(--app-ease-out);
    }

    .app-modal.app-modal--animated[data-state='open'] {
        animation: app-scale-in var(--app-duration-overlay) var(--app-ease-out);
    }

    .app-modal.app-modal--animated[data-state='closed'] {
        animation: app-scale-out var(--app-duration-overlay) var(--app-ease-out);
    }

    .app-modal__header,
    .app-modal__footer {
        display: flex;
        align-items: center;
        overflow: hidden;
        padding: var(--app-space-12xl);
    }

    .app-modal__header {
        gap: var(--app-space-lg);
        min-height: var(--app-overlay-header-height);
    }

    .app-modal__wrapper {
        min-width: 0;
    }

    .app-modal__title {
        color: var(--app-text-highlighted);
        font-weight: var(--app-font-weight-semibold);
    }

    .app-modal__description {
        margin-top: var(--app-space-sm);
        color: var(--app-text-muted);
        font-size: var(--app-font-size-sm);
        line-height: var(--app-line-height-sm);
    }

    .app-modal__close {
        position: absolute;
        top: var(--app-space-12xl);
        inset-inline-end: var(--app-space-12xl);
    }

    .app-modal__body {
        flex: 1;
        overflow-y: auto;
        padding: var(--app-space-12xl);
    }

    .app-modal__footer {
        flex-shrink: 0;
        flex-wrap: wrap;
        justify-content: flex-end;
        gap: var(--app-space-3xl);
    }

    @media (width >= 40rem) {
        .app-modal--floating {
            max-height: calc(100dvh - 2 * var(--app-overlay-viewport-gutter));
        }

        .app-modal__header,
        .app-modal__footer {
            padding-inline: var(--app-space-16xl);
        }

        .app-modal__body {
            padding: var(--app-space-16xl);
        }
    }

    /* Short windows tighten the fixed chrome so wrapped actions leave room to scroll. */
    @media (height <= 320px) {
        .app-modal__header,
        .app-modal__body,
        .app-modal__footer {
            padding-block: var(--app-space-3xl);
        }

        .app-modal__footer {
            row-gap: var(--app-space-sm);
        }
    }
}
</style>
