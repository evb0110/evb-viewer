import { getAutomationEvents } from '@app/modules/workspace-shell/public/automationEvents';
import { readLastViewerInputAt } from '@app/modules/viewer-invariants/viewerActionLog';
import { findActiveWorkspaceHost } from '@app/modules/viewer-invariants/readViewerSurface';
import { waitForVisualFrames } from '@app/utils/asyncHelpers';

/** The quiet window that makes an interaction finished rather than paused. */
const INPUT_QUIET_MS = 500;
// The behavior contract gives settling its own 10s bound.
const DEFAULT_SETTLE_TIMEOUT_MS = 10_000;
const PAGE_TRACK_SELECTOR = '[data-pdf-page-track]';
const PAGE_SKELETON_SELECTOR = '.document-page-skeleton';
const VIEWPORT_SELECTOR = '[data-document-viewer-chassis-viewport], #pdf-viewer';
const VISIBLE_PAGE_SELECTOR = '.page_container[data-page]:not(.page_container--buffered)';

export interface IViewerSettleOutcome {
    /** Null when settled; otherwise the condition that never became true. */
    reason: string | null;
    settled: boolean;
    waitedMs: number;
}

export interface IViewerSettleOptions {
    /**
     * Requires a `navigation-idle` automation event no older than the last
     * input. Off by default because the event only follows a page report and a
     * plain dev session never publishes it at all. A caller that just drove a
     * navigation turns it on, and then a missing event is a settle failure
     * rather than an unnoticed race.
     */
    requireNavigationIdle?: boolean;
    /** The caller's lifetime; the wait ends unsettled once it aborts. */
    signal?: AbortSignal;
    timeoutMs?: number;
}

/**
 * The navigation the last input asked for has reported idle. Anchoring on the
 * input rather than on the start of the wait keeps the condition true for a
 * caller that already waited for its own scroll to come to rest.
 */
function hasNavigationIdleSinceLastInput() {
    const lastInputAt = readLastViewerInputAt();
    return getAutomationEvents().some((event) => event.type === 'navigation-idle' && event.timestamp >= lastInputAt);
}

/**
 * Page render completion, kept separate from UI readiness. A skeleton element
 * stays mounted for a page the viewer is not currently showing, so only a
 * painted skeleton inside a page that intersects the viewport means the viewer
 * is still resolving what the reader sees.
 */
function findPageRenderPending(host: HTMLElement) {
    const track = host.querySelector<HTMLElement>(PAGE_TRACK_SELECTOR);
    const viewport = host.querySelector<HTMLElement>(VIEWPORT_SELECTOR);
    if (!track || !viewport) {
        return 'the viewer has no page track';
    }
    if (viewport.closest('[aria-busy="true"]')) {
        return 'the document is still opening';
    }
    const viewportRect = viewport.getBoundingClientRect();
    const pending = [...track.querySelectorAll<HTMLElement>(VISIBLE_PAGE_SELECTOR)]
        .filter((container) => {
            const rect = container.getBoundingClientRect();
            return (
                rect.bottom > viewportRect.top &&
                rect.top < viewportRect.bottom &&
                rect.right > viewportRect.left &&
                rect.left < viewportRect.right
            );
        })
        .filter((container) => {
            const skeleton = container.querySelector<HTMLElement>(PAGE_SKELETON_SELECTOR);
            if (!skeleton) {
                return false;
            }
            const style = window.getComputedStyle(skeleton);
            const rect = skeleton.getBoundingClientRect();
            return (
                style.display !== 'none' &&
                style.visibility !== 'hidden' &&
                Number(style.opacity || '1') !== 0 &&
                rect.width > 0 &&
                rect.height > 0
            );
        });
    return pending.length > 0 ? `${String(pending.length)} visible pages were still showing a skeleton` : null;
}

/**
 * Where the reader's document currently is on screen. A pane that is still
 * widening after a sidebar toggle, or a page that is still being re-fitted,
 * moves this between two frames. An observation taken then records a position
 * the layout has not finished choosing, and the next observation reads the
 * difference as a defect.
 */
function sampleViewerGeometry(host: HTMLElement) {
    const viewport = host.querySelector<HTMLElement>(VIEWPORT_SELECTOR);
    if (!viewport) {
        return null;
    }
    const describe = (element: Element) => {
        const rect = element.getBoundingClientRect();
        return `${rect.left.toFixed(2)},${rect.top.toFixed(2)},${rect.width.toFixed(2)},${rect.height.toFixed(2)}`;
    };
    // Named by its tab, so a switch to another pane starts a new sample.
    return [
        host.dataset.workspaceTabId ?? '',
        describe(viewport),
        ...[...host.querySelectorAll<HTMLElement>(VISIBLE_PAGE_SELECTOR)].map(describe),
    ].join('|');
}

/**
 * Waits until the viewer is settled: no input for the quiet window, no page
 * still laying out, the document geometry unchanged from the previous frame,
 * and, when the automation event stream is publishing, a `navigation-idle`
 * observed since the wait began.
 *
 * The timeout is independent of the caller. Failing to settle is reported as
 * an outcome so it can be raised as a violation, never as a reason to skip a
 * check.
 */
export async function waitForViewerSettled(options: IViewerSettleOptions = {}): Promise<IViewerSettleOutcome> {
    const timeoutMs = options.timeoutMs ?? DEFAULT_SETTLE_TIMEOUT_MS;
    const requireNavigationIdle = options.requireNavigationIdle ?? false;
    const startedAt = Date.now();
    const deadline = startedAt + timeoutMs;
    let lastPending = 'the wait never sampled a frame';
    let previousGeometry: string | null = null;

    while (!options.signal?.aborted) {
        const remainingMs = deadline - Date.now();
        if (remainingMs <= 0) {
            break;
        }

        await waitForVisualFrames({
            timeoutMs: Math.min(64, remainingMs),
            hiddenFallbackMs: Math.min(16, remainingMs),
        });
        if (options.signal?.aborted || Date.now() >= deadline) {
            break;
        }
        const quietForMs = Date.now() - readLastViewerInputAt();
        if (quietForMs < INPUT_QUIET_MS) {
            lastPending = `input was still arriving ${String(quietForMs)}ms ago`;
            continue;
        }
        // The active document only: another pane may still be painting.
        const host = findActiveWorkspaceHost(document);
        if (!host) {
            lastPending = 'no single painted workspace host was active';
            continue;
        }
        const pageRenderPending = findPageRenderPending(host);
        if (pageRenderPending) {
            lastPending = pageRenderPending;
            continue;
        }
        const geometry = sampleViewerGeometry(host);
        if (geometry === null || geometry !== previousGeometry) {
            previousGeometry = geometry;
            lastPending = 'the document geometry was still moving between frames';
            continue;
        }
        if (requireNavigationIdle && !hasNavigationIdleSinceLastInput()) {
            lastPending = 'no navigation-idle event followed the last input';
            continue;
        }
        return {
            reason: null,
            settled: true,
            waitedMs: Date.now() - startedAt,
        };
    }

    return {
        reason: options.signal?.aborted ? 'the caller stopped waiting' : `${lastPending} within ${String(timeoutMs)}ms`,
        settled: false,
        waitedMs: Date.now() - startedAt,
    };
}
