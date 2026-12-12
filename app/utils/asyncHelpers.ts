interface IWaitForVisualFramesOptions {
    frames?: number;
    timeoutMs?: number;
    hiddenFallbackMs?: number;
}

export async function waitForVisualFrames(options: IWaitForVisualFramesOptions = {}) {
    const { frames = 1, timeoutMs = 64, hiddenFallbackMs = 16 } = options;

    const normalizedFrames = Math.max(1, Math.floor(frames));
    const normalizedTimeoutMs = Math.max(1, timeoutMs);
    const normalizedHiddenFallbackMs = Math.max(1, hiddenFallbackMs);

    for (let index = 0; index < normalizedFrames; index += 1) {
        await new Promise<void>((resolve) => {
            const settleAfterDelay = (delayMs: number) => {
                setTimeout(resolve, delayMs);
            };

            if (typeof window === 'undefined' || typeof window.requestAnimationFrame !== 'function') {
                settleAfterDelay(normalizedHiddenFallbackMs);
                return;
            }

            if (typeof document !== 'undefined' && document.hidden) {
                settleAfterDelay(normalizedHiddenFallbackMs);
                return;
            }

            let settled = false;
            let timeoutHandle: ReturnType<typeof setTimeout> | null = null;
            const finish = () => {
                if (settled) {
                    return;
                }
                settled = true;
                if (timeoutHandle) {
                    clearTimeout(timeoutHandle);
                    timeoutHandle = null;
                }
                resolve();
            };

            timeoutHandle = setTimeout(finish, normalizedTimeoutMs);
            window.requestAnimationFrame(() => {
                finish();
            });
        });
    }
}

function abortReason(signal: AbortSignal) {
    return signal.reason instanceof Error ? signal.reason : new DOMException('The operation was canceled', 'AbortError');
}

/**
 * Races an operation that cannot be aborted itself (a PDF worker request, a store
 * worker request) against `signal`, so the caller stops waiting at once. The
 * operation keeps running; whoever owns what it touches waits for it.
 */
export function awaitWithAbort<T>(promise: Promise<T>, signal: AbortSignal | undefined): Promise<T> {
    if (signal === undefined) {
        return promise;
    }
    if (signal.aborted) {
        promise.catch(() => undefined);
        return Promise.reject(abortReason(signal));
    }
    return new Promise<T>((resolve, reject) => {
        const onAbort = () => reject(abortReason(signal));
        signal.addEventListener('abort', onAbort, { once: true });
        promise.then(
            (value) => {
                signal.removeEventListener('abort', onAbort);
                resolve(value);
            },
            (error) => {
                signal.removeEventListener('abort', onAbort);
                reject(error);
            },
        );
    });
}
