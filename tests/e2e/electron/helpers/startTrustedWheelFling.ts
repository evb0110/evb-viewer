import type {CDPSession, Page} from 'puppeteer-core';

// macOS keeps delivering wheel events for one to three seconds after the
// fingers leave the trackpad, with deltas that decay towards zero, and it
// latches those momentum events to the element that owned the gesture. This
// helper reproduces that shape with trusted CDP input so a test can keep the
// burst running while it delivers a real click somewhere else.

export interface ITrustedWheelFlingOptions {
    /** Latched gesture point. Momentum events keep this point for the whole burst. */
    x: number;
    y: number;
    /** Wheel delta of the first event, in CSS pixels. Negative scrolls up. */
    initialDeltaY: number;
    /** Wheel delta of the last event. The burst decays exponentially towards it. */
    finalDeltaY: number;
    durationMs: number;
    /** Event period. The default imitates the 60 Hz macOS momentum cadence. */
    intervalMs?: number;
}

export interface ITrustedWheelFlingRun {
    /** Wall-clock start of the burst, so samples can be aligned to it. */
    startedAt: number;
    /** Resolves with the number of dispatched wheel events once the burst ends. */
    finished: Promise<number>;
    stop: () => void;
}

const DEFAULT_INTERVAL_MS = 16;

function resolveBurstShape(options: ITrustedWheelFlingOptions) {
    const initial = Math.abs(options.initialDeltaY);
    const final = Math.abs(options.finalDeltaY);
    if (final <= 0 || initial < final || Math.sign(options.initialDeltaY) !== Math.sign(options.finalDeltaY)) {
        throw new Error('A wheel burst needs initialDeltaY at least a nonzero finalDeltaY of the same direction');
    }
    return {
        decayPerMs: Math.log(initial / final) / options.durationMs,
        initialMagnitude: initial,
        sign: Math.sign(options.initialDeltaY),
    };
}

async function detachQuietly(client: CDPSession) {
    try {
        await client.detach();
    } catch {
        // The renderer target can go away first; the burst is already over.
    }
}

/**
 * Starts a decaying wheel burst and returns immediately, so the caller can
 * deliver other trusted input while the burst is still running.
 */
export async function startTrustedWheelFling(page: Page, options: ITrustedWheelFlingOptions): Promise<ITrustedWheelFlingRun> {
    // A dedicated CDP session keeps the burst off the page's own input queue,
    // so a concurrent page.mouse.click is not serialized behind it.
    const client = await page.createCDPSession();
    const intervalMs = options.intervalMs ?? DEFAULT_INTERVAL_MS;
    const {decayPerMs, initialMagnitude, sign} = resolveBurstShape(options);
    const startedAt = Date.now();
    let stopped = false;
    let stopTimer: (() => void) | null = null;

    // Pipeline wheel packets at the target cadence without awaiting each
    // individual CDP acknowledgement. Awaiting per-packet acks stalls the
    // producer whenever the renderer is busy (e.g. jumping pages on a loaded
    // 2-worker Linux Xvfb runner), introducing >200 ms gaps that exceed
    // WHEEL_GESTURE_IDLE_MS and split one synthetic fling into two gestures.
    const finished = (async () => {
        let dispatched = 0;
        const pending: Array<Promise<void>> = [];
        const failures: unknown[] = [];
        try {
            await new Promise<void>((resolve) => {
                let settled = false;
                let tick = 0;
                let timer: ReturnType<typeof setInterval> | null = null;
                const finish = () => {
                    if (settled) {
                        return;
                    }
                    settled = true;
                    if (timer !== null) {
                        clearInterval(timer);
                        timer = null;
                    }
                    resolve();
                };
                stopTimer = finish;

                const dispatchTick = () => {
                    const elapsedMs = tick * intervalMs;
                    if (stopped || elapsedMs >= options.durationMs) {
                        finish();
                        return;
                    }
                    try {
                        pending.push(
                            client
                                .send('Input.dispatchMouseEvent', {
                                    type: 'mouseWheel',
                                    x: options.x,
                                    y: options.y,
                                    deltaX: 0,
                                    deltaY: sign * initialMagnitude * Math.exp(-decayPerMs * elapsedMs),
                                    pointerType: 'mouse',
                                })
                                .then(
                                    () => undefined,
                                    (error: unknown) => {
                                        failures.push(error);
                                    },
                                ),
                        );
                        dispatched += 1;
                        tick += 1;
                        if (tick * intervalMs >= options.durationMs) {
                            finish();
                        }
                    } catch (error) {
                        failures.push(error);
                        finish();
                    }
                };

                timer = setInterval(dispatchTick, intervalMs);
                dispatchTick();
            });
            await Promise.all(pending);
        } finally {
            stopTimer = null;
            await detachQuietly(client);
        }
        if (failures.length > 0) {
            throw failures[0];
        }
        return dispatched;
    })();

    return {
        startedAt,
        finished,
        stop: () => {
            stopped = true;
            stopTimer?.();
        },
    };
}
