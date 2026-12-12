import type { Ref } from 'vue';
import { tryOnScopeDispose } from '@vueuse/core';

interface ISelectionOverlayKeyboardController {
    handleKeyboardKey: (event: KeyboardEvent) => boolean;
}

interface IPdfSelectionOverlayFocusOptions {
    isActive: () => boolean;
    overlayRef: Ref<HTMLElement | null>;
    keyboardController: ISelectionOverlayKeyboardController | null;
    onCancel: () => void;
}

export const usePdfSelectionOverlayFocus = (options: IPdfSelectionOverlayFocusOptions) => {
    let previouslyFocusedElement: HTMLElement | null = null;

    function focusOverlay() {
        if (typeof document !== 'undefined') {
            const activeElement = document.activeElement;
            if (activeElement instanceof HTMLElement && activeElement !== options.overlayRef.value) {
                previouslyFocusedElement = activeElement;
            }
        }
        void nextTick(() => options.overlayRef.value?.focus({ preventScroll: true }));
    }

    function restoreFocus() {
        const element = previouslyFocusedElement;
        previouslyFocusedElement = null;
        if (element?.isConnected) {
            void nextTick(() => element.focus({ preventScroll: true }));
        }
    }

    function getDialogTabStops(overlay: HTMLElement) {
        const controls = Array.from(
            overlay.querySelectorAll<HTMLElement>(
                'button:not(:disabled), [href], input:not(:disabled), select:not(:disabled), textarea:not(:disabled), [tabindex]:not([tabindex="-1"])',
            ),
        );
        return [overlay, ...controls];
    }

    function handleKeyboardKey(event: KeyboardEvent) {
        if (!options.isActive()) {
            return;
        }
        if (event.key === 'Tab') {
            event.preventDefault();
            const overlay = options.overlayRef.value;
            if (!overlay) {
                return;
            }
            const stops = getDialogTabStops(overlay);
            const currentIndex = stops.indexOf(document.activeElement as HTMLElement);
            const delta = event.shiftKey ? -1 : 1;
            const nextIndex = currentIndex < 0 ? 0 : (currentIndex + delta + stops.length) % stops.length;
            stops[nextIndex]?.focus({ preventScroll: true });
            return;
        }
        if (event.target === options.overlayRef.value && options.keyboardController?.handleKeyboardKey(event)) {
            return;
        }
        if (event.key === 'Escape') {
            event.preventDefault();
            options.onCancel();
        }
    }

    watch(
        options.isActive,
        (isActive) => {
            if (isActive) {
                focusOverlay();
            } else {
                restoreFocus();
            }
        },
        {
            flush: 'post',
            immediate: true,
        },
    );

    tryOnScopeDispose(restoreFocus);

    return { handleKeyboardKey };
};
