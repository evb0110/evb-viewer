import { shallowRef } from 'vue';
import { until } from '@vueuse/core';
import { isAutomationSession } from '@app/utils/isAutomationSession';

const STARTUP_OPEN_VISUAL_READY_EVENT_NAME = 'evb:startup-open-visual-ready';
export const STARTUP_OPEN_VISUAL_READY_TIMEOUT_MS = 15_000;
export const AUTOMATION_STARTUP_OPEN_VISUAL_READY_TIMEOUT_KEY = '__evbAutomationStartupOpenVisualReadyTimeoutMs';
const MIN_AUTOMATION_STARTUP_OPEN_VISUAL_READY_TIMEOUT_MS = 100;

export function resolveStartupOpenVisualReadyTimeoutMs(
    targetWindow: Record<string, unknown> | undefined = typeof window === 'undefined'
        ? undefined
        : (window as unknown as Record<string, unknown>),
    automationSession = isAutomationSession(),
): number {
    if (automationSession && targetWindow) {
        const candidate = targetWindow[AUTOMATION_STARTUP_OPEN_VISUAL_READY_TIMEOUT_KEY];
        if (
            typeof candidate === 'number' &&
            Number.isSafeInteger(candidate) &&
            candidate >= MIN_AUTOMATION_STARTUP_OPEN_VISUAL_READY_TIMEOUT_MS &&
            candidate <= STARTUP_OPEN_VISUAL_READY_TIMEOUT_MS
        ) {
            return candidate;
        }
    }
    return STARTUP_OPEN_VISUAL_READY_TIMEOUT_MS;
}

export function dispatchStartupOpenVisualReady(reason: string, timedOut = false) {
    if (typeof window === 'undefined') {
        return;
    }

    window.dispatchEvent(
        new CustomEvent(STARTUP_OPEN_VISUAL_READY_EVENT_NAME, {
            detail: {
                reason,
                timedOut,
            },
        }),
    );
}

/**
 * Tells the startup overlay that the shown startup document presented its
 * first view, or that it gave up after the startup budget. An open that ends
 * without its first view leaves the overlay to its error or password exit.
 */
export async function reportStartupFirstView(presented: Promise<boolean>) {
    const shown = shallowRef(false);
    void presented.then(
        (value) => {
            shown.value = value;
        },
        () => {},
    );
    await until(shown).toBe(true, { timeout: resolveStartupOpenVisualReadyTimeoutMs() });
    // An expired wait reports that, never that the document painted.
    dispatchStartupOpenVisualReady(shown.value ? 'first-view-presented' : 'timed-out', !shown.value);
}
