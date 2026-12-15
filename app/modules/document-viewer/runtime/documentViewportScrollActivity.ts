const DEFAULT_SCROLL_SETTLE_DELAY_MS = 120;
const DEFAULT_TEXT_HYDRATION_DWELL_MS = 400;
// Cap continuous deferral well below PDF_PAGE_TEXT_LAYER_TIMEOUT_MS (15_000 ms)
// so a sustained scroll over a single still-visible page never triggers a stage
// timeout toast.
const DEFAULT_MAX_DEFERRAL_MS = 2_000;

interface IScrollSettleWaiter {
    resolve: () => void;
    reject: (error: unknown) => void;
    cleanup: () => void;
}

interface IViewportMotionState {
    settleTimer: ReturnType<typeof setTimeout> | null;
    waiters: Set<IScrollSettleWaiter>;
    textDwellTimer: ReturnType<typeof setTimeout> | null;
    textWaiters: Set<IScrollSettleWaiter>;
}

export interface IDocumentViewportScrollActivity {
    isMotionActive: (container?: HTMLElement | null) => boolean;
    isTextHydrationDeferred: (container?: HTMLElement | null) => boolean;
    markMotion: (container: HTMLElement | null) => void;
    flushSettled: (container: HTMLElement | null) => void;
    waitUntilSettled: (container: HTMLElement | null, signal?: AbortSignal) => Promise<void>;
    waitUntilTextHydrationReady: (container: HTMLElement | null, signal?: AbortSignal) => Promise<void>;
    observeViewport: (container: HTMLElement) => () => void;
    releaseViewport: (container: HTMLElement) => void;
    reset: () => void;
}

interface ICreateDocumentViewportScrollActivityOptions {
    settleDelayMs?: number | undefined;
    textDwellMs?: number | undefined;
    maxDeferralMs?: number | undefined;
}

function createAbortError() {
    return new DOMException('Viewport scroll wait was cancelled', 'AbortError');
}

export function createDocumentViewportScrollActivityTracker(
    options: ICreateDocumentViewportScrollActivityOptions = {},
): IDocumentViewportScrollActivity {
    const settleDelayMs = options.settleDelayMs ?? DEFAULT_SCROLL_SETTLE_DELAY_MS;
    const textDwellMs = Math.max(settleDelayMs, options.textDwellMs ?? settleDelayMs);
    const maxDeferralMs = options.maxDeferralMs ?? DEFAULT_MAX_DEFERRAL_MS;
    const activeByViewport = new Map<HTMLElement, IViewportMotionState>();
    const globalWaiters = new Set<IScrollSettleWaiter>();
    const globalTextWaiters = new Set<IScrollSettleWaiter>();

    function resolveWaiters(waiters: Set<IScrollSettleWaiter>) {
        if (waiters.size === 0) {
            return;
        }
        const snapshot = [...waiters];
        waiters.clear();
        for (const waiter of snapshot) {
            waiter.cleanup();
            waiter.resolve();
        }
    }

    function maybeCleanupState(container: HTMLElement, state: IViewportMotionState) {
        if (state.settleTimer === null && state.textDwellTimer === null) {
            activeByViewport.delete(container);
        }
    }

    function settleMotionPhase(container: HTMLElement) {
        const state = activeByViewport.get(container);
        if (!state) {
            return;
        }
        if (state.settleTimer !== null) {
            clearTimeout(state.settleTimer);
            state.settleTimer = null;
        }
        maybeCleanupState(container, state);
        resolveWaiters(state.waiters);
        let anyMotionActive = false;
        for (const entry of activeByViewport.values()) {
            if (entry.settleTimer !== null) {
                anyMotionActive = true;
                break;
            }
        }
        if (!anyMotionActive) {
            resolveWaiters(globalWaiters);
        }
    }

    function settleTextDwellPhase(container: HTMLElement) {
        const state = activeByViewport.get(container);
        if (!state) {
            return;
        }
        if (state.textDwellTimer !== null) {
            clearTimeout(state.textDwellTimer);
            state.textDwellTimer = null;
        }
        maybeCleanupState(container, state);
        resolveWaiters(state.textWaiters);
        if (activeByViewport.size === 0) {
            resolveWaiters(globalTextWaiters);
        }
    }

    function settleViewport(container: HTMLElement) {
        settleMotionPhase(container);
        settleTextDwellPhase(container);
    }

    function pruneDisconnectedViewports() {
        for (const container of [...activeByViewport.keys()]) {
            if (container.isConnected === false) {
                settleViewport(container);
            }
        }
    }

    function isMotionActive(container?: HTMLElement | null) {
        pruneDisconnectedViewports();
        if (container) {
            const state = activeByViewport.get(container);
            return state?.settleTimer !== null && state !== undefined;
        }
        for (const state of activeByViewport.values()) {
            if (state.settleTimer !== null) {
                return true;
            }
        }
        return false;
    }

    function isTextHydrationDeferred(container?: HTMLElement | null) {
        pruneDisconnectedViewports();
        if (container) {
            const state = activeByViewport.get(container);
            return state !== undefined && (state.settleTimer !== null || state.textDwellTimer !== null);
        }
        return activeByViewport.size > 0;
    }

    function markMotion(container: HTMLElement | null) {
        if (!container || container.isConnected === false) {
            return;
        }
        let state = activeByViewport.get(container);
        if (!state) {
            state = {
                settleTimer: null,
                waiters: new Set(),
                textDwellTimer: null,
                textWaiters: new Set(),
            };
            activeByViewport.set(container, state);
        }
        if (state.settleTimer !== null) {
            clearTimeout(state.settleTimer);
        }
        if (state.textDwellTimer !== null) {
            clearTimeout(state.textDwellTimer);
        }
        if (textDwellMs <= settleDelayMs) {
            state.textDwellTimer = null;
            state.settleTimer = setTimeout(() => {
                settleViewport(container);
            }, settleDelayMs);
        } else {
            state.settleTimer = setTimeout(() => {
                settleMotionPhase(container);
            }, settleDelayMs);
            state.textDwellTimer = setTimeout(() => {
                settleTextDwellPhase(container);
            }, textDwellMs);
        }
    }

    function flushSettled(container: HTMLElement | null) {
        if (container) {
            settleViewport(container);
            return;
        }
        for (const activeContainer of [...activeByViewport.keys()]) {
            settleViewport(activeContainer);
        }
    }

    function waitOnSet(isActive: () => boolean, resolveTargetSet: () => Set<IScrollSettleWaiter>, signal?: AbortSignal) {
        if (signal?.aborted) {
            return Promise.reject(createAbortError());
        }
        if (!isActive()) {
            return Promise.resolve();
        }
        const targetWaiters = resolveTargetSet();
        return new Promise<void>((resolve, reject) => {
            let settled = false;
            const cleanup = () => {
                if (settled) {
                    return;
                }
                settled = true;
                targetWaiters.delete(waiter);
                clearTimeout(maxWaitTimer);
                signal?.removeEventListener('abort', onAbort);
            };
            const onAbort = () => {
                cleanup();
                reject(createAbortError());
            };
            const maxWaitTimer = setTimeout(() => {
                cleanup();
                resolve();
            }, maxDeferralMs);
            const waiter: IScrollSettleWaiter = {
                resolve: () => {
                    cleanup();
                    resolve();
                },
                reject: (error) => {
                    cleanup();
                    reject(error);
                },
                cleanup,
            };
            targetWaiters.add(waiter);
            signal?.addEventListener('abort', onAbort, { once: true });
        });
    }

    function waitUntilSettled(container: HTMLElement | null, signal?: AbortSignal) {
        return waitOnSet(
            () => isMotionActive(container),
            () => (container ? (activeByViewport.get(container)?.waiters ?? globalWaiters) : globalWaiters),
            signal,
        );
    }

    function waitUntilTextHydrationReady(container: HTMLElement | null, signal?: AbortSignal) {
        return waitOnSet(
            () => isTextHydrationDeferred(container),
            () => {
                if (!container) {
                    return globalTextWaiters;
                }
                const state = activeByViewport.get(container);
                if (!state) {
                    return globalTextWaiters;
                }
                return state.textDwellTimer !== null ? state.textWaiters : state.waiters;
            },
            signal,
        );
    }

    function releaseViewport(container: HTMLElement) {
        settleViewport(container);
    }

    function observeViewport(container: HTMLElement) {
        const onScroll = () => {
            markMotion(container);
        };
        const onImmediateInteraction = () => {
            // Wake deferred text-layer dwell immediately when the user clicks
            // or focuses inside the viewport to select/copy text.
            if (!isMotionActive(container) && isTextHydrationDeferred(container)) {
                settleTextDwellPhase(container);
            }
        };
        container.addEventListener('scroll', onScroll, { passive: true });
        container.addEventListener('pointerdown', onImmediateInteraction, { passive: true });
        container.addEventListener('pointermove', onImmediateInteraction, { passive: true });
        container.addEventListener('focusin', onImmediateInteraction, { passive: true });
        return () => {
            container.removeEventListener('scroll', onScroll);
            container.removeEventListener('pointerdown', onImmediateInteraction);
            container.removeEventListener('pointermove', onImmediateInteraction);
            container.removeEventListener('focusin', onImmediateInteraction);
            releaseViewport(container);
        };
    }

    function reset() {
        for (const container of [...activeByViewport.keys()]) {
            settleViewport(container);
        }
        resolveWaiters(globalWaiters);
        resolveWaiters(globalTextWaiters);
    }

    return {
        isMotionActive,
        isTextHydrationDeferred,
        markMotion,
        flushSettled,
        waitUntilSettled,
        waitUntilTextHydrationReady,
        observeViewport,
        releaseViewport,
        reset,
    };
}

export const documentViewportScrollActivity = createDocumentViewportScrollActivityTracker({
    textDwellMs: DEFAULT_TEXT_HYDRATION_DWELL_MS,
});
