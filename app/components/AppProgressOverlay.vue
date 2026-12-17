<template>
    <div
        v-if="open"
        ref="overlayElement"
        class="app-progress-overlay"
        :role="modal ? 'dialog' : 'status'"
        :aria-modal="modal ? 'true' : undefined"
        :aria-labelledby="modal ? titleId : undefined"
        :aria-describedby="modal ? descriptionIds : undefined"
        :aria-live="modal ? undefined : 'polite'"
        tabindex="-1"
        @keydown="handleKeydown"
    >
        <div class="app-progress-overlay-card">
            <div class="app-progress-overlay-body">
                <AppSpinner
                    size="lg"
                    tone="primary"
                />
                <div
                    :id="titleId"
                    class="app-progress-overlay-title"
                >
                    {{ title }}
                </div>
                <div
                    v-if="detail"
                    :id="detailId"
                    class="app-progress-overlay-detail"
                >
                    {{ detail }}
                </div>
                <AppProgressBar
                    v-if="value !== null || showIndeterminateBar"
                    :value="value"
                    class="app-progress-overlay-bar"
                />
                <div
                    v-if="formattedPercent"
                    class="app-progress-overlay-percent"
                >
                    {{ formattedPercent }}
                </div>
                <div
                    v-if="subDetail || reserveSubDetail"
                    :id="subDetail ? subDetailId : undefined"
                    :aria-hidden="subDetail ? undefined : 'true'"
                    class="app-progress-overlay-sub-detail"
                >
                    {{ subDetail }}
                </div>
            </div>
            <AppButton
                v-if="cancelLabel"
                class="app-progress-overlay-cancel"
                :label="cancelLabel"
                :disabled="cancelDisabled"
                variant="outline"
                color="neutral"
                size="sm"
                @click="emit('cancel')"
            />
        </div>
    </div>
</template>

<script setup lang="ts">
import { clamp } from 'es-toolkit/math';
import AppProgressBar from '@app/components/AppProgressBar.vue';
import AppSpinner from '@app/components/AppSpinner.vue';

interface IAppProgressOverlayProps {
    open: boolean;
    title: string;
    value: number | null;
    detail?: string;
    subDetail?: string;
    reserveSubDetail?: boolean;
    cancelLabel?: string;
    cancelDisabled?: boolean;
    inertPane?: boolean;
    modal?: boolean;
    /** An animated bar with no value reads as fake progress next to the spinner. */
    showIndeterminateBar?: boolean;
}

const {
    cancelDisabled = false,
    cancelLabel = '',
    detail = '',
    inertPane = false,
    modal = false,
    open,
    reserveSubDetail = false,
    showIndeterminateBar = true,
    subDetail = '',
    value,
} = defineProps<IAppProgressOverlayProps>();

const emit = defineEmits<{ cancel: [] }>();
const overlayElement = useTemplateRef<HTMLElement>('overlayElement');
const titleId = useId();
const detailId = useId();
const subDetailId = useId();
const descriptionIds = computed(
    () => [detail ? detailId : null, subDetail ? subDetailId : null].filter((id) => id !== null).join(' ') || undefined,
);

let previouslyFocusedElement: HTMLElement | null = null;
// Only an overlay that took the focus gives it back. One that mounts closed,
// as every workspace's overlays do, leaves the focus where the user put it.
let heldModalFocus = false;
const inertSiblings = new Map<HTMLElement, boolean>();

function getFocusableElements() {
    return Array.from(
        overlayElement.value?.querySelectorAll<HTMLElement>('button, [href], input, select, textarea, [tabindex]:not([tabindex="-1"])') ??
            [],
    ).filter((element) => !element.hasAttribute('disabled') && element.getAttribute('aria-hidden') !== 'true');
}

function applyModalInert() {
    const overlay = overlayElement.value;
    const parent = overlay?.parentElement;
    if (!parent) {
        return;
    }
    for (const sibling of Array.from(parent.children)) {
        if (sibling === overlay || !(sibling instanceof HTMLElement)) {
            continue;
        }
        if (!inertSiblings.has(sibling)) {
            inertSiblings.set(sibling, sibling.inert);
        }
        sibling.inert = true;
    }
}

function restoreModalInert() {
    for (const [element, wasInert] of inertSiblings) {
        element.inert = wasInert;
    }
    inertSiblings.clear();
}

function focusModalEntry() {
    const focusableElements = getFocusableElements();
    (focusableElements[0] ?? overlayElement.value)?.focus({ preventScroll: true });
}

function isFocusableFallback(element: HTMLElement) {
    const style = window.getComputedStyle(element);
    return (
        !element.hasAttribute('disabled') &&
        element.getAttribute('aria-hidden') !== 'true' &&
        element.closest('[aria-hidden="true"], [hidden], [inert]') === null &&
        !element.inert &&
        style.display !== 'none' &&
        style.visibility !== 'hidden' &&
        element.getClientRects().length > 0
    );
}

// A control marked as the place to return to wins over the first control in
// document order (the toolbar), whichever comes first on the page.
function findFocusFallback() {
    for (const selector of ['[data-focus-restore]', 'button, [href], input, select, textarea, [tabindex]:not([tabindex="-1"])']) {
        const target = Array.from(document.querySelectorAll<HTMLElement>(selector)).find(isFocusableFallback);
        if (target) {
            return target;
        }
    }
    return null;
}

function restoreFocus() {
    const element = previouslyFocusedElement;
    previouslyFocusedElement = null;
    void nextTick(() => {
        const activeElement = document.activeElement;
        if (activeElement && activeElement !== document.body && !overlayElement.value?.contains(activeElement)) {
            return;
        }
        const target = element?.isConnected ? element : findFocusFallback();
        target?.focus({ preventScroll: true });
    });
}

function releaseModalFocus() {
    if (heldModalFocus) {
        heldModalFocus = false;
        restoreFocus();
    }
}

function handleKeydown(event: KeyboardEvent) {
    if (!modal) {
        return;
    }
    if (event.key === 'Escape') {
        if (!cancelLabel) {
            return;
        }
        event.preventDefault();
        event.stopPropagation();
        emit('cancel');
        return;
    }
    if (event.key !== 'Tab') {
        return;
    }

    const focusableElements = getFocusableElements();
    if (focusableElements.length === 0) {
        event.preventDefault();
        overlayElement.value?.focus({ preventScroll: true });
        return;
    }

    event.preventDefault();
    const activeIndex = focusableElements.indexOf(document.activeElement as HTMLElement);
    const nextIndex =
        activeIndex < 0
            ? event.shiftKey
                ? focusableElements.length - 1
                : 0
            : (activeIndex + (event.shiftKey ? -1 : 1) + focusableElements.length) % focusableElements.length;
    focusableElements[nextIndex]?.focus({ preventScroll: true });
}

watch(
    () => open && (modal || inertPane),
    (blockPane, _previous, onCleanup) => {
        if (!blockPane) {
            restoreModalInert();
            return;
        }
        let cancelled = false;
        onCleanup(() => {
            cancelled = true;
        });
        void nextTick(() => {
            if (!cancelled && open && (modal || inertPane)) {
                applyModalInert();
            }
        });
    },
    {
        immediate: true,
    },
);

watch(
    [() => open, () => modal],
    ([isOpen, isModal], _previous, onCleanup) => {
        if (!isOpen || !isModal) {
            releaseModalFocus();
            return;
        }
        heldModalFocus = true;
        if (typeof document !== 'undefined') {
            const activeElement = document.activeElement;
            if (activeElement instanceof HTMLElement && activeElement !== overlayElement.value) {
                previouslyFocusedElement = activeElement;
            }
        }
        let cancelled = false;
        onCleanup(() => {
            cancelled = true;
        });
        void nextTick(() => {
            if (!cancelled && open && modal) {
                focusModalEntry();
            }
        });
    },
    {
        immediate: true,
    },
);

onBeforeUnmount(() => {
    restoreModalInert();
    releaseModalFocus();
});

const formattedPercent = computed(() =>
    typeof value === 'number' && Number.isFinite(value) ? `${clamp(Math.round(value), 0, 100)}%` : '',
);
</script>

<style scoped>
.app-progress-overlay {
    position: absolute;
    inset: 0;
    z-index: var(--app-progress-overlay-z-index);
    display: flex;
    align-items: center;
    justify-content: center;
    container: progress-overlay / size;
    background: transparent;
    background: color-mix(in oklab, var(--app-bg-elevated) 42%, transparent);
}

.app-progress-overlay-card {
    display: flex;
    flex-direction: column;
    align-items: center;
    gap: var(--app-progress-card-gap);
    padding: var(--app-progress-card-padding);
    border-radius: var(--app-progress-card-radius);
    background: var(--app-bg);
    border: 1px solid var(--app-border);
    box-shadow: var(--app-shadow-popup);
    inline-size: min(var(--app-content-width-xs), calc(100% - (2 * var(--app-space-9xl))));
    max-inline-size: calc(100% - (2 * var(--app-space-9xl)));
    max-block-size: 100%;
    box-sizing: border-box;
}

/* stylelint-disable-next-line media-feature-range-notation -- Support Safari versions without media range syntax. */
@media (max-width: 640px), (pointer: coarse) and (max-height: 500px) {
    html[data-shell-runtime='browser'] .app-progress-overlay-card {
        gap: var(--app-space-sm);
        padding: var(--app-space-md);
        inline-size: min(var(--app-content-width-xs), calc(100% - 2 * var(--app-space-md)));
        max-inline-size: calc(100% - 2 * var(--app-space-md));
    }
}

.app-progress-overlay-body {
    display: grid;
    grid-auto-rows: max-content;
    justify-items: center;
    align-self: stretch;
    gap: inherit;
    min-inline-size: 0;
    min-block-size: 0;
    overflow: auto;
}

.app-progress-overlay-cancel {
    flex-shrink: 0;
}

/* stylelint-disable-next-line media-feature-range-notation -- Support Safari versions without media range syntax. */
@media (max-width: 640px), (pointer: coarse) and (max-height: 500px) {
    html[data-shell-runtime='browser'] .app-progress-overlay-cancel {
        min-inline-size: var(--app-compact-touch-target);
        min-block-size: var(--app-compact-touch-target);
        white-space: normal;
    }
}

@container progress-overlay (max-height: 12rem) {
    .app-progress-overlay-card {
        gap: var(--app-space-sm);
        padding: var(--app-space-sm) var(--app-space-lg);
    }
}

.app-progress-overlay-title {
    font-size: var(--app-text-size-body);
    color: var(--app-text);
    font-weight: 500;
    text-align: center;
}

.app-progress-overlay-detail,
.app-progress-overlay-sub-detail {
    max-inline-size: var(--app-progress-bar-width);
    color: var(--app-text-muted);
    font-size: var(--app-text-size-kicker);
    text-align: center;
}

/* stylelint-disable-next-line media-feature-range-notation -- Support Safari versions without media range syntax. */
@media (max-width: 640px), (pointer: coarse) and (max-height: 500px) {
    html[data-shell-runtime='browser'] .app-progress-overlay-detail,
    html[data-shell-runtime='browser'] .app-progress-overlay-sub-detail {
        overflow-wrap: anywhere;
    }
}

.app-progress-overlay-sub-detail {
    color: var(--app-text-dimmed);
    min-block-size: 1lh;
}

.app-progress-overlay-bar {
    width: min(var(--app-progress-bar-width), 100%);
    max-inline-size: 100%;
}

.app-progress-overlay-percent {
    font-size: var(--app-text-size-kicker);
    color: var(--app-text-muted);
    font-variant-numeric: tabular-nums;
}
</style>
