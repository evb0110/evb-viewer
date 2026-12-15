import type { ComputedRef, Ref } from 'vue';
import { useEventListener } from '@vueuse/core';

interface IUseOverlaySidebarDialogOptions {
    isDialogActive: ComputedRef<boolean>;
    workspaceMainRef: Readonly<Ref<HTMLElement | null>>;
    sidebarWrapperRef: Readonly<Ref<HTMLElement | null>>;
    onDismiss: () => void;
}

const FOCUSABLE_SELECTOR =
    'button:not(:disabled), [href], input:not(:disabled):not([type="hidden"]), select:not(:disabled), textarea:not(:disabled), [tabindex]:not([tabindex="-1"])';

function isElementVisibleAndInteractive(element: HTMLElement, boundary: HTMLElement): boolean {
    if (element.closest('[hidden], [inert]')) {
        return false;
    }
    for (let current: HTMLElement | null = element; current; current = current.parentElement) {
        if (current.style.display === 'none' || current.style.visibility === 'hidden' || current.style.visibility === 'collapse') {
            return false;
        }
        if (typeof getComputedStyle === 'function') {
            const computed = getComputedStyle(current);
            if (computed.display === 'none' || computed.visibility === 'hidden' || computed.visibility === 'collapse') {
                return false;
            }
        }
        if (current === boundary) {
            break;
        }
    }
    return typeof element.checkVisibility !== 'function' || element.checkVisibility({ checkVisibilityCSS: true });
}

/**
 * Owns modal dialog focus containment, Escape dismissal, and focus restoration
 * when the narrow-viewport overlay sidebar is presented over a workspace.
 */
export function useOverlaySidebarDialog(options: IUseOverlaySidebarDialogOptions) {
    let returnFocusElement: HTMLElement | null = null;

    function getFocusStops() {
        const wrapper = options.sidebarWrapperRef.value;
        if (!wrapper) {
            return [];
        }
        return Array.from(wrapper.querySelectorAll<HTMLElement>(FOCUSABLE_SELECTOR)).filter((element) =>
            isElementVisibleAndInteractive(element, wrapper),
        );
    }

    function isHostActiveAndVisible() {
        const root = options.workspaceMainRef.value;
        if (!root || root.style.display === 'none') {
            return false;
        }
        const workspaceHost = root.closest<HTMLElement>('[data-workspace-active]');
        if (workspaceHost) {
            if (workspaceHost.dataset.workspaceActive !== 'true') {
                return false;
            }
            const startHost = workspaceHost.querySelector<HTMLElement>('.workspace-host__start');
            if (startHost && startHost.style.display !== 'none' && getComputedStyle(startHost).display !== 'none') {
                return false;
            }
        }
        return typeof getComputedStyle !== 'function' || getComputedStyle(root).display !== 'none';
    }

    function handleOverlayKeydown(event: KeyboardEvent) {
        if (!options.isDialogActive.value || event.defaultPrevented) {
            return;
        }
        if (event.key === 'Escape') {
            event.preventDefault();
            event.stopPropagation();
            options.onDismiss();
            return;
        }
        if (event.key !== 'Tab') {
            return;
        }
        const wrapper = options.sidebarWrapperRef.value;
        if (!wrapper) {
            return;
        }
        const stops = getFocusStops();
        if (stops.length === 0) {
            event.preventDefault();
            wrapper.focus({ preventScroll: true });
            return;
        }
        const active = document.activeElement as HTMLElement | null;
        const first = stops[0]!;
        const last = stops[stops.length - 1]!;
        if (event.shiftKey) {
            if (!active || active === first || active === wrapper || !wrapper.contains(active)) {
                event.preventDefault();
                last.focus({ preventScroll: true });
            }
        } else if (!active || active === last || !wrapper.contains(active)) {
            event.preventDefault();
            first.focus({ preventScroll: true });
        }
    }

    useEventListener(
        () => (options.isDialogActive.value && typeof window !== 'undefined' ? window : null),
        'keydown',
        (event: KeyboardEvent) => {
            if (event.key !== 'Escape' || event.defaultPrevented || !isHostActiveAndVisible()) {
                return;
            }
            const target = event.target instanceof Element ? event.target : null;
            const nearestDialog = target?.closest('[role="dialog"], [role="alertdialog"]');
            if (nearestDialog && nearestDialog !== options.sidebarWrapperRef.value) {
                return;
            }
            event.preventDefault();
            options.onDismiss();
        },
    );

    watch(
        options.isDialogActive,
        (open, wasOpen, onCleanup) => {
            if (typeof document === 'undefined') {
                return;
            }
            let cancelled = false;
            onCleanup(() => {
                cancelled = true;
            });
            if (open) {
                returnFocusElement = document.activeElement instanceof HTMLElement ? document.activeElement : null;
                void nextTick(() => {
                    const wrapper = options.sidebarWrapperRef.value;
                    if (cancelled || !wrapper || wrapper.contains(document.activeElement)) {
                        return;
                    }
                    (getFocusStops()[0] ?? wrapper).focus({ preventScroll: true });
                });
                return;
            }
            if (wasOpen) {
                const target = returnFocusElement;
                returnFocusElement = null;
                void nextTick(() => {
                    const active = document.activeElement;
                    if (cancelled || (active !== document.body && !options.sidebarWrapperRef.value?.contains(active))) {
                        return;
                    }
                    const fallback = document.querySelector<HTMLElement>('[data-compact-overflow-trigger]');
                    const destination = target?.isConnected && !target.closest('[inert], [aria-hidden="true"]') ? target : fallback;
                    destination?.focus({ preventScroll: true });
                });
            }
        },
        { flush: 'sync' },
    );

    return { handleOverlayKeydown };
}
