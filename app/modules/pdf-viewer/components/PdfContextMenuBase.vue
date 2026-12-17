<template>
    <div
        v-if="visible"
        ref="menuElement"
        class="pdf-context-menu-base app-floating-scroll-region app-scrollbar app-scroll-region--balanced"
        :class="`pdf-context-menu-base--${variant}`"
        :style="resolvedStyle"
        role="menu"
        aria-orientation="vertical"
        :aria-label="accessibleLabel || t('toolbar.appMenu')"
        tabindex="-1"
        @click.stop
        @keydown="handleMenuKeydown"
        @pointermove="handleMenuPointerMove"
        @pointerleave="clearActiveItem"
    >
        <slot />
    </div>
</template>

<script setup lang="ts">
import { useEventListener, useTimeoutFn } from '@vueuse/core';

import '@app/assets/css/pdf-context-menu.css';

type TVariant = 'grid' | 'panel';

interface IProps {
    visible: boolean;
    style?: Record<string, string>;
    variant?: TVariant;
    zIndex?: number | string;
    minWidth?: string;
    accessibleLabel?: string;
}

const {
    style: baseStyle = {},
    variant = 'grid',
    zIndex = 'var(--app-z-menu)',
    minWidth = '',
    accessibleLabel = '',
    visible,
} = defineProps<IProps>();

const resolvedStyle = computed(() => {
    const style: Record<string, string> = {
        ...baseStyle,
        zIndex: String(zIndex),
    };

    if (minWidth) {
        style.minInlineSize = `min(${minWidth}, var(--app-floating-panel-viewport-width))`;
    }

    return style;
});

const { t } = useTypedI18n();
const documentTarget = typeof document === 'undefined' ? undefined : document;
const menuElement = useTemplateRef<HTMLElement>('menuElement');
let previouslyFocusedElement: HTMLElement | null = null;
let pointerFocusPending = false;
let lastInputWasKeyboard = false;
const { start: startPointerFocusReset, stop: stopPointerFocusReset } = useTimeoutFn(
    () => {
        pointerFocusPending = false;
    },
    0,
    { immediate: false },
);

function getMenuItems() {
    return Array.from(
        menuElement.value?.querySelectorAll<HTMLElement>(
            'button:not(:disabled), a[href], [role="menuitem"], [tabindex]:not([tabindex="-1"])',
        ) ?? [],
    ).filter((element) => !element.hasAttribute('disabled') && !element.hasAttribute('aria-hidden'));
}

function focusMenuEntry() {
    // Focus is the menu's only active-item marker. A pointer-opened menu starts
    // with no active item so Enter or Space cannot run an action nobody chose.
    const entry = lastInputWasKeyboard ? getMenuItems()[0] : null;
    (entry ?? menuElement.value)?.focus({ preventScroll: true });
}

function clearActiveItem() {
    const root = menuElement.value;
    if (root && root !== document.activeElement && root.contains(document.activeElement)) {
        root.focus({ preventScroll: true });
    }
}

function handleMenuPointerMove(event: PointerEvent) {
    if (event.pointerType === 'touch') {
        return;
    }
    const target = event.target;
    const item = target instanceof Element ? getMenuItems().find((element) => element.contains(target)) : undefined;
    if (!item) {
        clearActiveItem();
        return;
    }
    if (item !== document.activeElement) {
        item.focus({ preventScroll: true });
    }
}

function handleMenuKeydown(event: KeyboardEvent) {
    if (!['ArrowDown', 'ArrowUp', 'Home', 'End'].includes(event.key)) {
        return;
    }

    const items = getMenuItems();
    if (items.length === 0) {
        event.preventDefault();
        menuElement.value?.focus({ preventScroll: true });
        return;
    }

    event.preventDefault();
    const activeIndex = items.indexOf(document.activeElement as HTMLElement);
    const nextIndex =
        event.key === 'Home'
            ? 0
            : event.key === 'End'
              ? items.length - 1
              : (activeIndex < 0 ? 0 : activeIndex + (event.key === 'ArrowUp' ? -1 : 1) + items.length) % items.length;
    const item = items[nextIndex];
    if (item) {
        item.focus({ preventScroll: true });
        revealMenuItem(item);
    }
}

/**
 * Scrolls only the menu's own scrollport so a keyboard-focused item is fully
 * visible; `scrollIntoView` would also scroll the panes behind a fixed menu.
 */
function revealMenuItem(item: HTMLElement) {
    const root = menuElement.value;
    if (!root) {
        return;
    }
    const scrollportTop = root.getBoundingClientRect().top + root.clientTop;
    const scrollportBottom = scrollportTop + root.clientHeight;
    const itemRect = item.getBoundingClientRect();
    if (itemRect.top < scrollportTop) {
        root.scrollTop -= scrollportTop - itemRect.top;
    } else if (itemRect.bottom > scrollportBottom) {
        root.scrollTop += Math.min(itemRect.bottom - scrollportBottom, itemRect.top - scrollportTop);
    }
}

function containMenuFocus(event: FocusEvent) {
    const target = event.target;
    if (pointerFocusPending) {
        pointerFocusPending = false;
        return;
    }
    if (visible && target instanceof Node && !menuElement.value?.contains(target)) {
        focusMenuEntry();
    }
}

function markKeyboardInput() {
    lastInputWasKeyboard = true;
}

function markPointerFocus() {
    pointerFocusPending = true;
    startPointerFocusReset();
}

useEventListener(documentTarget, 'keydown', markKeyboardInput, { capture: true });
useEventListener(
    documentTarget,
    'pointerdown',
    () => {
        lastInputWasKeyboard = false;
    },
    { capture: true },
);

function removeFocusListeners() {
    if (typeof document !== 'undefined') {
        document.removeEventListener('focusin', containMenuFocus);
        document.removeEventListener('pointerdown', markPointerFocus, true);
    }
    pointerFocusPending = false;
    stopPointerFocusReset();
}

function restoreFocus() {
    const element = previouslyFocusedElement;
    previouslyFocusedElement = null;
    if (element?.isConnected) {
        void nextTick(() => {
            // A menu action may focus an editor or a dialog as it closes.
            // Returning focus to the opener would blur and commit that editor.
            const active = document.activeElement;
            if (active && active !== document.body && active !== element) {
                return;
            }
            element.focus({ preventScroll: true });
        });
    }
}

function syncMenuFocus(isVisible: boolean) {
    if (!isVisible) {
        removeFocusListeners();
        restoreFocus();
        return;
    }

    if (typeof document !== 'undefined') {
        const activeElement = document.activeElement;
        if (activeElement instanceof HTMLElement && activeElement !== menuElement.value) {
            previouslyFocusedElement = activeElement;
        }
        document.addEventListener('focusin', containMenuFocus);
        document.addEventListener('pointerdown', markPointerFocus, true);
    }
    focusMenuEntry();
}

onMounted(() => {
    if (visible) {
        syncMenuFocus(true);
    }
});

watch(() => visible, syncMenuFocus, { flush: 'post' });

onBeforeUnmount(() => {
    removeFocusListeners();
    restoreFocus();
});
</script>

<style scoped>
.pdf-context-menu-base {
    --app-pdf-context-menu-grid-shadow: 0 10px 24px rgb(0 0 0 / 15%), 0 3px 8px rgb(0 0 0 / 10%);
}

html.dark .pdf-context-menu-base {
    --app-pdf-context-menu-grid-shadow: 0 12px 28px rgb(0 0 0 / 40%), 0 4px 12px rgb(0 0 0 / 28%);
}

.pdf-context-menu-base {
    position: fixed;
    box-sizing: border-box;
    width: max-content;
    max-width: var(--app-floating-panel-max-inline-size);
    min-inline-size: min(var(--app-context-menu-preferred-width), var(--app-floating-panel-viewport-width));
    border: 1px solid var(--app-border);
    border-radius: var(--app-radius-2xl);
    background: var(--app-bg);
    box-shadow: var(--app-pdf-context-menu-grid-shadow);
    color: var(--app-pdf-context-menu-item-fg);
}

.pdf-context-menu-base:focus {
    outline: none;
}

.pdf-context-menu-base--grid {
    --pdf-context-menu-inline-padding: var(--app-space-3xl);

    display: grid;
    padding: var(--app-space-sm);
}

.pdf-context-menu-base--panel {
    display: flex;
    flex-direction: column;
    gap: var(--app-space-xs);
    padding: var(--app-space-md);
    background: var(--app-bg);
    box-shadow: var(--app-pdf-context-menu-panel-shadow);
}
</style>
