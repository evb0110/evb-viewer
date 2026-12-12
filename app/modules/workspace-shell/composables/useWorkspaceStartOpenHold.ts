import type { ComputedRef, Ref } from 'vue';
import type { IWorkspaceDocumentSnapshot } from '@app/modules/workspace-shell/document-sessions/workspaceDocumentController';

// Hold an already-visible Start page briefly while a fast open resolves page
// geometry so Start hands off directly to the page shell instead of cutting to
// a bare grey viewer, while capping the hold so slow opens still show progress.
const START_HOLD_CAP_MS = 250;

export interface IUseWorkspaceStartOpenHoldOptions {
    startHostRef: Readonly<Ref<HTMLElement | null>>;
    isOpening: ComputedRef<boolean>;
    isIdleStartVisible: ComputedRef<boolean>;
    isRenderActive: () => boolean;
    hasExtensionLaunchCard: ComputedRef<boolean>;
    hasOpeningVisualSurface: ComputedRef<boolean>;
    phase: () => IWorkspaceDocumentSnapshot['phase'];
}

export function useWorkspaceStartOpenHold(options: IUseWorkspaceStartOpenHoldOptions) {
    const isHoldingStartDuringOpen = ref(false);
    let startHoldTimer: ReturnType<typeof setTimeout> | null = null;
    let focusedBeforeStartHold: HTMLElement | null = null;
    let pendingFocusRestoreTarget: HTMLElement | null = null;

    function clearStartHoldTimer() {
        if (startHoldTimer !== null) {
            clearTimeout(startHoldTimer);
            startHoldTimer = null;
        }
    }

    function releaseStartHold(restoreFocus = false) {
        clearStartHoldTimer();
        const focusTarget = restoreFocus ? focusedBeforeStartHold : null;
        focusedBeforeStartHold = null;
        if (!isHoldingStartDuringOpen.value) {
            pendingFocusRestoreTarget = null;
            return;
        }
        pendingFocusRestoreTarget = focusTarget;
        isHoldingStartDuringOpen.value = false;
    }

    watch(
        [options.isOpening, options.isIdleStartVisible],
        ([opening], [wasOpening, wasIdleStart]) => {
            if (
                opening &&
                !wasOpening &&
                wasIdleStart &&
                options.isRenderActive() &&
                !options.hasExtensionLaunchCard.value &&
                !options.hasOpeningVisualSurface.value
            ) {
                clearStartHoldTimer();
                const active = typeof document !== 'undefined' ? document.activeElement : null;
                pendingFocusRestoreTarget = null;
                focusedBeforeStartHold = active instanceof HTMLElement && options.startHostRef.value?.contains(active) ? active : null;
                isHoldingStartDuringOpen.value = true;
                startHoldTimer = setTimeout(() => releaseStartHold(false), START_HOLD_CAP_MS);
            }
        },
        { flush: 'sync' },
    );

    watch(
        [options.isOpening, options.isRenderActive, options.hasExtensionLaunchCard, options.hasOpeningVisualSurface],
        ([opening, renderActive, hasLaunchCard, visualSurface]) => {
            if (!isHoldingStartDuringOpen.value) {
                return;
            }
            if (!opening) {
                releaseStartHold(true);
                return;
            }
            if (!renderActive || hasLaunchCard || visualSurface) {
                releaseStartHold(false);
            }
        },
        { flush: 'sync' },
    );

    watch(
        [isHoldingStartDuringOpen, options.isIdleStartVisible, options.phase, options.isRenderActive],
        ([holding, idleStart, phase, renderActive]) => {
            if (holding || !pendingFocusRestoreTarget) {
                return;
            }
            if (!renderActive || phase === 'presented' || phase === 'opening') {
                pendingFocusRestoreTarget = null;
                return;
            }
            if (!idleStart) {
                return;
            }
            const focusTarget = pendingFocusRestoreTarget;
            pendingFocusRestoreTarget = null;
            if (
                focusTarget.isConnected &&
                !focusTarget.closest('[inert]') &&
                (document.activeElement === null || document.activeElement === document.body)
            ) {
                focusTarget.focus({ preventScroll: true });
            }
        },
        { flush: 'post' },
    );

    onScopeDispose(() => releaseStartHold(false));

    return isHoldingStartDuringOpen;
}
