import type { TPdfClampedVisibleRefineMode } from '@app/modules/pdf-viewer/engine/pdf-render-performance/resolvePdfRenderPerformancePolicy';

const QUALITY_REFINE_INPUT_IDLE_MS = 160;
// Interrupting an expensive drawing can discard its prepared geometry. Let
// short pauses between wheel bursts pass before starting the detail paint.
const SLOW_PAGE_INPUT_IDLE_MS = 320;
const SCROLL_MOTION_FALLBACK_RETRY_MS = 120;

export interface ICreatePdfRasterQualityRefineGateOptions {
    getClampedVisibleRefineMode: () => TPdfClampedVisibleRefineMode | undefined;
    /** The view write port's physical-interaction epoch. */
    getInteractionEpoch: () => number;
    isZoomGestureActive?: () => boolean;
    /** Whether a viewport transaction is live; its end republishes the demand. */
    hasActiveTransaction: () => boolean;
    /** Whether active scroll motion is currently suppressing quality refines. */
    isScrollMotionActive?: () => boolean;
    /** Resolves once the active scroll settles, avoiding fixed polling intervals. */
    waitForScrollSettle?: (signal: AbortSignal) => Promise<void>;
    requestReconcileFrame: () => void;
}

export interface IPdfRasterQualityRefineGate {
    /**
     * Whether a budget-limited raster may be refined to full quality
     * now. Under the constrained policy the refine waits for the viewport to
     * stay quiet, so a scroll or zoom is never competing with a repaint.
     */
    canRefineVisibleRaster: (waitForInputIdle?: boolean) => boolean;
    clearIdleTimer: () => void;
    /**
     * Restarts the idle window whenever the viewport interaction epoch moves.
     * Called from the demand loop as well, so a burst of scrolling keeps
     * pushing the refine out instead of landing mid-gesture.
     */
    synchronizeViewportInteractionEpoch: () => void;
}

export function createPdfRasterQualityRefineGate(options: ICreatePdfRasterQualityRefineGateOptions): IPdfRasterQualityRefineGate {
    let idleTimer: number | null = null;
    let scrollSettleController: AbortController | null = null;
    let observedInteractionEpoch = options.getInteractionEpoch();
    let lastInteractionAtMs = Date.now();

    function clearEpochIdleTimer() {
        if (idleTimer !== null) {
            window.clearTimeout(idleTimer);
            idleTimer = null;
        }
    }

    function clearScrollSettleWait() {
        if (scrollSettleController !== null) {
            scrollSettleController.abort();
            scrollSettleController = null;
        }
    }

    function clearIdleTimer() {
        clearEpochIdleTimer();
        clearScrollSettleWait();
    }

    function synchronizeViewportInteractionEpoch() {
        const epoch = options.getInteractionEpoch();
        // A pinch keeps the same epoch to preserve its anchor. Its later
        // frames still move the view and must postpone expensive detail.
        if (epoch !== observedInteractionEpoch || options.isZoomGestureActive?.()) {
            observedInteractionEpoch = epoch;
            lastInteractionAtMs = Date.now();
            clearEpochIdleTimer();
        }
    }

    return {
        canRefineVisibleRaster(waitForInputIdle = false) {
            if (options.isScrollMotionActive?.() === true) {
                if (options.waitForScrollSettle) {
                    if (scrollSettleController === null) {
                        const controller = new AbortController();
                        scrollSettleController = controller;
                        void options.waitForScrollSettle(controller.signal).then(
                            () => {
                                if (scrollSettleController !== controller) {
                                    return;
                                }
                                scrollSettleController = null;
                                options.requestReconcileFrame();
                            },
                            () => {
                                if (scrollSettleController === controller) {
                                    scrollSettleController = null;
                                }
                            },
                        );
                    }
                    return false;
                }
                idleTimer ??= window.setTimeout(() => {
                    idleTimer = null;
                    options.requestReconcileFrame();
                }, SCROLL_MOTION_FALLBACK_RETRY_MS);
                return false;
            }
            clearScrollSettleWait();
            if (!waitForInputIdle && (options.getClampedVisibleRefineMode() ?? 'immediate') === 'immediate') {
                return true;
            }
            synchronizeViewportInteractionEpoch();
            const idleMs = waitForInputIdle ? SLOW_PAGE_INPUT_IDLE_MS : QUALITY_REFINE_INPUT_IDLE_MS;
            const remainingIdleMs = idleMs - (Date.now() - lastInteractionAtMs);
            const scheduling =
                typeof navigator === 'undefined'
                    ? undefined
                    : (navigator as Navigator & { scheduling?: { isInputPending?: () => boolean } }).scheduling;
            const isInputPending = typeof scheduling?.isInputPending === 'function' && scheduling.isInputPending();
            if (remainingIdleMs <= 0 && !isInputPending) {
                // A live viewport transaction holds the refine without a
                // timer: its end republishes the demand, which reconciles.
                return !options.hasActiveTransaction();
            }
            // While the idle window is still open, come back exactly when it
            // closes; pending input has no such deadline, so it waits a full
            // idle window before asking again.
            idleTimer ??= window.setTimeout(
                () => {
                    idleTimer = null;
                    options.requestReconcileFrame();
                },
                remainingIdleMs > 0 ? remainingIdleMs : idleMs,
            );
            return false;
        },
        clearIdleTimer,
        synchronizeViewportInteractionEpoch,
    };
}
