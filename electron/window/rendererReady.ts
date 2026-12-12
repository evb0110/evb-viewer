import type { BrowserWindow } from 'electron';
import { resolveHostTimeoutScale } from '@contracts/hostResourceProfile';
import type { TRendererStartupPhase } from '@contracts/windowTabsPlatformFeature';
import { getHostResourceProfileSnapshot } from '@electron/resources/hostResourceProfile';
import { onWindowClosed } from '@electron/window/onWindowClosed';

/** Timeout (ms) for waiting for the first renderer to fully signal readiness on standard hosts. */
export const WINDOW_RENDERER_READY_TIMEOUT_MS = 30_000;

function readHostTotalRamBytes(): number {
    try {
        return getHostResourceProfileSnapshot().totalRamBytes ?? 0;
    } catch {
        return 0;
    }
}

export function resolveWindowRendererReadyTimeoutMs(totalRamBytes = readHostTotalRamBytes()): number {
    return WINDOW_RENDERER_READY_TIMEOUT_MS * resolveHostTimeoutScale(totalRamBytes);
}

/** The window's show lifecycle. */
export interface IWindowStartupConsumer {
    onPhase(phase: TRendererStartupPhase): void;
    /** Takes a focus request before the window's first reveal; false once it was revealed. */
    requestReveal(): boolean;
}

interface IWindowStartup {
    /** The current document's phase: none until it reports one or main records its failure. */
    phase: TRendererStartupPhase | null;
    consumer: IWindowStartupConsumer | null;
    /** Settles the initial startup and clears its deadline; null once it settled. */
    settleInitial: ((phase: TRendererStartupPhase, cause?: Error) => void) | null;
    /** Rearms the active startup deadline for a newer automatic recovery generation. */
    rearmInitialDeadline: ((timeoutMs: number, onTimeout?: () => void) => void) | null;
}

const windowStartups = new Map<number, IWindowStartup>();

function getWindowStartup(windowId: number) {
    let startup = windowStartups.get(windowId);
    if (!startup) {
        startup = {
            phase: null,
            consumer: null,
            settleInitial: null,
            rearmInitialDeadline: null,
        };
        windowStartups.set(windowId, startup);
    }
    return startup;
}

export interface IWaitForInitialRendererReadyOptions {
    onInitialLoadFailure?: (error: Error) => void;
    onTimeout?: () => void;
    timeoutMs?: number;
}

export function getWindowStartupPhase(windowId: number) {
    return windowStartups.get(windowId)?.phase ?? null;
}

export function hasPendingInitialRendererReady(windowId: number) {
    return windowStartups.get(windowId)?.settleInitial !== null && windowStartups.get(windowId)?.settleInitial !== undefined;
}

/** Rearms the pending initial-readiness timeout for a fresh automatic recovery generation. */
export function rearmInitialRendererReadyDeadline(windowId: number, timeoutMs: number, onTimeout?: () => void): boolean {
    const startup = windowStartups.get(windowId);
    if (!startup?.rearmInitialDeadline) {
        return false;
    }
    startup.rearmInitialDeadline(timeoutMs, onTimeout);
    return true;
}

/** The consumer gets the window's current phase at once, then each one published. */
export function subscribeWindowStartupPhase(windowId: number, consumer: IWindowStartupConsumer) {
    const startup = getWindowStartup(windowId);
    startup.consumer = consumer;
    if (startup.phase) {
        consumer.onPhase(startup.phase);
    }
}

/** Until a window's first reveal, focusing it means revealing it; false once it was revealed. */
export function requestInitialReveal(windowId: number) {
    return windowStartups.get(windowId)?.consumer?.requestReveal() ?? false;
}

export function publishWindowStartupPhase(windowId: number, phase: TRendererStartupPhase, cause?: Error) {
    const startup = getWindowStartup(windowId);
    // A document fails once, and a load failure is a startup failure only until
    // the initial startup settled; later ones belong to the load failure owner.
    if (phase.phase === 'failed' && (startup.phase?.phase === 'failed' || (phase.reason === 'load-failed' && !startup.settleInitial))) {
        return;
    }
    startup.phase = phase;
    startup.settleInitial?.(phase, cause);
    startup.consumer?.onPhase(phase);
}

/** A replaced main-frame document or a dead renderer has no phase until its successor reports one. */
export function resetWindowStartupPhase(windowId: number) {
    const startup = windowStartups.get(windowId);
    if (startup) {
        startup.phase = null;
    }
}

export function deleteWindowStartup(windowId: number) {
    windowStartups.delete(windowId);
}

/**
 * Armed for every initial window, and again for the reload a failure prompt
 * starts once that failure settled it: resolves when its shell becomes interactive
 * and rejects when its startup fails or when the window closes first. A
 * renderer exit that recovery takes over leaves it pending for the recovered
 * document and may rearm its deadline for the new generation; timeout publishes
 * `failed` with `timed-out`.
 */
export function waitForInitialRendererReady(window: BrowserWindow, options: IWaitForInitialRendererReadyOptions = {}) {
    const windowId = window.id;
    const startup = getWindowStartup(windowId);
    const initialTimeoutMs = options.timeoutMs ?? resolveWindowRendererReadyTimeoutMs();
    return new Promise<void>((resolve, reject) => {
        let disposeClosed = () => {};
        let timeoutHandle: NodeJS.Timeout | null = null;
        let deadlineSequence = 0;
        let currentOnTimeout = options.onTimeout;

        const clearDeadline = () => {
            if (timeoutHandle !== null) {
                clearTimeout(timeoutHandle);
                timeoutHandle = null;
            }
        };

        const armDeadline = (timeoutMs: number) => {
            clearDeadline();
            const sequence = ++deadlineSequence;
            const effectiveTimeoutMs = Math.max(1, Math.floor(timeoutMs));
            timeoutHandle = setTimeout(() => {
                if (startup.settleInitial !== settleInitial || sequence !== deadlineSequence) {
                    return;
                }
                timeoutHandle = null;
                try {
                    currentOnTimeout?.();
                } catch {
                    // Timeout invalidation must not prevent publishing the startup timeout.
                }
                const error = new Error(`Renderer startup timed out after ${effectiveTimeoutMs}ms`);
                try {
                    options.onInitialLoadFailure?.(error);
                } catch {
                    // Diagnostic reporting must not change the published failure.
                }
                publishWindowStartupPhase(
                    windowId,
                    {
                        phase: 'failed',
                        reason: 'timed-out',
                    },
                    error,
                );
            }, effectiveTimeoutMs);
            timeoutHandle.unref();
        };

        const finish = (error?: Error) => {
            if (startup.settleInitial !== settleInitial) {
                return;
            }
            startup.settleInitial = null;
            startup.rearmInitialDeadline = null;
            clearDeadline();
            disposeClosed();
            if (error) {
                reject(error);
            } else {
                resolve();
            }
        };

        const settleInitial = (phase: TRendererStartupPhase, cause?: Error) => {
            finish(phase.phase === 'shell-interactive' ? undefined : (cause ?? new Error(`Renderer startup failed (${phase.reason})`)));
        };

        const handleClosed = () => {
            finish(new Error('Window closed before renderer startup completed'));
        };

        startup.settleInitial = settleInitial;
        startup.rearmInitialDeadline = (timeoutMs: number, nextOnTimeout?: () => void) => {
            if (startup.settleInitial === settleInitial) {
                currentOnTimeout = nextOnTimeout;
                armDeadline(timeoutMs);
            }
        };
        armDeadline(initialTimeoutMs);
        disposeClosed = onWindowClosed(window, handleClosed);
    });
}
