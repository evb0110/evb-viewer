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
            />
            <DialogContent
                class="app-modal"
                :class="[
                    fullscreen ? 'app-modal--fullscreen app-task-page' : 'app-modal--floating',
                    { 'app-modal--animated': transition, 'app-modal--panel-body': hasPanelBody },
                    contentClass,
                ]"
                v-bind="content"
                v-on="dismissGuards"
                @open-auto-focus="handleOpenAutoFocus"
                @keydown.enter="handleModalEnter"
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
                    :class="[headerClass, { 'app-modal__header--no-close': !hasClose() }]"
                >
                    <div class="app-modal__wrapper">
                        <DialogTitle class="app-modal__title">
                            <slot name="title">{{ title }}</slot>
                        </DialogTitle>
                        <DialogDescription
                            v-if="description || slots.description"
                            class="app-modal__description"
                        >
                            <slot name="description">{{ description }}</slot>
                        </DialogDescription>
                    </div>
                    <DialogClose
                        v-if="hasClose()"
                        as-child
                        class="app-modal__close"
                    >
                        <slot name="close">
                            <AppButton
                                icon="i-ph-x"
                                color="neutral"
                                variant="ghost"
                                :class="closeClass"
                                :aria-label="t('common.close')"
                                :disabled="typeof close === 'object' && close.disabled === true"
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

function hasClose() {
    return Boolean(close) || Boolean(slots.close);
}

function classListHas(value: TClassValue, token: string): boolean {
    if (!value) {
        return false;
    }
    if (typeof value === 'string') {
        return value.split(/\s+/u).includes(token);
    }
    if (Array.isArray(value)) {
        return value.some((entry) => classListHas(entry, token));
    }
    return Object.entries(value).some(([key, enabled]) => Boolean(enabled) && key.split(/\s+/u).includes(token));
}

const hasPanelBody = computed(() => classListHas(bodyClass, 'app-task-page-panel'));

function preventDismissal(event: Event) {
    event.preventDefault();
    emit('close:prevent');
}

// A busy dialog keeps Escape and outside clicks from closing it; reka-ui still
// traps focus and restores it when the dialog does close.
const dismissGuards = computed(() => (dismissible ? {} : { interactOutside: preventDismissal, escapeKeyDown: preventDismissal }));

const MODAL_FOCUSABLE_SELECTOR =
    'a[href], button:not(:disabled), input:not(:disabled):not([type="hidden"]), select:not(:disabled), textarea:not(:disabled), [tabindex]:not([tabindex="-1"])';
const NON_TEXT_INPUT_TYPES = new Set(['button', 'checkbox', 'color', 'file', 'hidden', 'image', 'radio', 'range', 'reset', 'submit']);

function isTextEntryControl(element: HTMLElement): boolean {
    return (
        element.isContentEditable ||
        element.tagName === 'TEXTAREA' ||
        (element instanceof HTMLInputElement && !NON_TEXT_INPUT_TYPES.has(element.type))
    );
}

function findInitialFocusTarget(container: HTMLElement): HTMLElement | null {
    for (const slot of ['[data-slot="body"]', '[data-slot="footer"]']) {
        const root = container.querySelector(slot);
        if (!root) {
            continue;
        }
        for (const candidate of root.querySelectorAll<HTMLElement>(MODAL_FOCUSABLE_SELECTOR)) {
            if (
                candidate.getAttribute('tabindex') === '-1' ||
                candidate.classList.contains('app-button--error') ||
                candidate.closest('[hidden], [inert], [data-state="closed"]') ||
                (typeof candidate.checkVisibility === 'function' && !candidate.checkVisibility({ checkVisibilityCSS: true })) ||
                getComputedStyle(candidate).visibility === 'hidden'
            ) {
                continue;
            }
            return candidate;
        }
    }
    return null;
}

function handleOpenAutoFocus(event: Event) {
    if (event.defaultPrevented || typeof content?.onOpenAutoFocus === 'function') {
        return;
    }
    const container =
        event.target instanceof HTMLElement ? event.target : event.currentTarget instanceof HTMLElement ? event.currentTarget : null;
    if (!container) {
        return;
    }
    event.preventDefault();
    const active = document.activeElement;
    if (active instanceof HTMLElement && active !== container && container.contains(active) && !active.closest('.app-modal__close')) {
        return;
    }
    const target = findInitialFocusTarget(container);
    const isTouch =
        typeof window !== 'undefined' && typeof window.matchMedia === 'function' && window.matchMedia('(pointer: coarse)').matches;
    (target && (!isTouch || !isTextEntryControl(target)) ? target : container).focus({ preventScroll: true });
}

function handleModalEnter(event: KeyboardEvent) {
    const target = event.target instanceof HTMLElement ? event.target : null;
    const form = target?.closest('form') ?? null;
    if (!form) {
        return;
    }
    if (event.isComposing) {
        event.preventDefault();
        return;
    }
    if (event.altKey || event.ctrlKey || event.metaKey || event.shiftKey || !target?.matches('[role="radio"], [role="checkbox"]')) {
        return;
    }
    event.preventDefault();
    const submitter = form.id
        ? document.querySelector<HTMLButtonElement>(`button[type="submit"][form="${CSS.escape(form.id)}"]`)
        : form.querySelector<HTMLButtonElement>('button[type="submit"]');
    if (!submitter || !submitter.disabled) {
        form.requestSubmit(submitter ?? undefined);
    }
}
</script>

<style scoped>
@layer app-primitives {
    .app-modal-overlay {
        position: fixed;
        inset: 0;
        background-color: var(--app-modal-scrim);
    }

    .app-modal {
        position: fixed;
        display: flex;
        flex-direction: column;
        background-color: var(--app-surface-overlay);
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
        border-radius: var(--app-radius-3xl);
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
        font-family: var(--app-font-display);
        font-size: var(--app-text-size-display);
        font-weight: normal;
        line-height: var(--app-line-height-snug);
        overflow-wrap: anywhere;
    }

    .app-modal__description {
        margin-top: var(--app-space-sm);
        color: var(--app-text-muted);
        font-size: var(--app-font-size-sm);
        line-height: var(--app-line-height-sm);
    }

    .app-modal__close {
        flex: none;
        align-self: flex-start;
        margin-inline-start: auto;
    }

    .app-modal__body {
        flex: 1;
        overflow-y: auto;
        overscroll-behavior: contain;
        font-size: var(--app-text-size-body);
        line-height: var(--app-line-height-body);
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

/* Compact and touch browser dialog geometry sits outside @layer app-primitives so
   it wins over desktop caller dialog widths and paddings on narrow viewports. */
/* stylelint-disable-next-line media-feature-range-notation -- Support Safari versions without media range syntax. */
@media (max-width: 640px), (pointer: coarse) {
    html[data-shell-runtime='browser'] .app-modal.app-task-page {
        position: fixed;
        inset: 0;
        display: flex;
        flex-direction: column;
        inline-size: 100%;
        block-size: 100dvh;
        max-inline-size: none;
        max-block-size: none;
        box-sizing: border-box;
        margin: 0;
        padding: env(safe-area-inset-top) env(safe-area-inset-right) env(safe-area-inset-bottom) env(safe-area-inset-left);
        transform: none;
        translate: none;
        border: 0;
        border-radius: 0;
        background: var(--app-bg);
        box-shadow: none;
        outline: none;
    }

    html[data-shell-runtime='browser'] .app-modal.app-task-page > :is(.app-modal__header, .app-modal__footer) {
        flex: 0 0 auto;
        min-block-size: 0;
        padding: var(--app-space-3xl) var(--app-compact-page-inset);
    }

    /* A task page's header is the phone's top app bar: the same height, a leading
       Close or Back icon where the reader keeps its menu icon, then the title. */
    html[data-shell-runtime='browser'] .app-modal.app-task-page > .app-modal__header {
        align-items: center;
        gap: var(--app-space-sm);
        min-block-size: var(--app-compact-topbar-height);
        padding-block: 0;
        padding-inline: var(--app-space-sm);
    }

    html[data-shell-runtime='browser'] .app-modal.app-task-page > .app-modal__header--no-close > .app-modal__wrapper {
        padding-inline-start: calc(var(--app-compact-page-inset) - var(--app-space-sm));
    }

    html[data-shell-runtime='browser'] .app-modal.app-task-page > .app-modal__header .app-modal__title {
        font-size: var(--app-compact-title-size);
        line-height: 1.2;
    }

    html[data-shell-runtime='browser'] .app-modal.app-task-page > .app-modal__body {
        flex: 1 1 auto;
        min-block-size: 0;
        overflow-y: auto;
        overscroll-behavior: contain;
        scrollbar-gutter: auto;
        font-size: var(--app-font-size-base);
    }

    html[data-shell-runtime='browser'] .app-modal.app-task-page > .app-modal__body.app-task-page-panel {
        display: flex;
        flex-direction: column;
        overflow: hidden;
    }

    html[data-shell-runtime='browser'] .app-modal.app-task-page :deep(.app-modal__close:focus-visible) {
        outline: 2px solid var(--app-primary);
        outline-offset: -2px;
    }

    html[data-shell-runtime='browser'] .app-modal > .app-modal__header {
        min-inline-size: 0;
    }

    html[data-shell-runtime='browser'] .app-modal > .app-modal__header > .app-modal__wrapper {
        min-inline-size: 0;
    }

    html[data-shell-runtime='browser'] .app-modal > .app-modal__header .app-modal__title {
        min-inline-size: 0;
        white-space: normal;
        overflow-wrap: anywhere;
    }

    html[data-shell-runtime='browser'] .app-modal > .app-modal__header > :deep(.app-modal__close) {
        position: static;
        display: flex;
        align-items: center;
        justify-content: center;
        flex: none;
        margin-inline-start: auto;
        min-inline-size: var(--app-compact-touch-target);
        min-block-size: var(--app-compact-touch-target);
    }

    /* A task page's Close or Back leads the title, as Android's full-screen dialogs
       and Up affordance do. */
    html[data-shell-runtime='browser'] .app-modal.app-task-page > .app-modal__header > :deep(.app-modal__close) {
        --app-button-icon-size: var(--app-compact-topbar-icon-size);

        order: -1;
        margin-inline-start: 0;
    }

    html[data-shell-runtime='browser'] .app-modal > .app-modal__header > :deep(.app-modal__close.app-task-back) {
        order: -1;
        margin-inline-start: 0;
    }

    html[data-shell-runtime='browser'] .app-modal > .app-modal__footer {
        --app-button-label-line-height: var(--app-line-height-text);

        display: flex;
        flex-wrap: wrap;
        align-items: stretch;
        gap: var(--app-space-3xl);
    }

    html[data-shell-runtime='browser'] .app-modal > .app-modal__footer > :deep(button) {
        height: auto;
        min-inline-size: var(--app-compact-touch-target);
        min-block-size: var(--app-compact-touch-target);
        max-inline-size: 100%;
        flex: 1 1 min-content;
        justify-content: center;
    }
}

/* stylelint-disable-next-line media-feature-range-notation -- Support Safari versions without media range syntax. */
@media (max-height: 500px) {
    html[data-shell-layout='compact'] .app-modal.app-task-page:not(.app-modal--panel-body) {
        overflow-y: auto;
    }

    html[data-shell-layout='compact'] .app-modal.app-task-page > .app-modal__body:not(.app-task-page-panel) {
        flex: 0 0 auto;
        overflow: visible;
    }
}
</style>
