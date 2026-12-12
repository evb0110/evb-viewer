import { watch } from 'vue';
import { tryOnScopeDispose } from '@vueuse/core';

export interface IWaitForConditionOptions {
    signal?: AbortSignal | undefined;
}

/**
 * Scope-owned condition waiting and teardown tracking for async flows that run
 * outside `setup()`. Stops active watchers and abort listeners immediately on
 * scope disposal, resolving pending waits to `false`.
 */
export function useScopedConditionWait() {
    let disposed = false;
    const cleanups = new Set<() => void>();

    function trackCleanup(cleanup: () => void) {
        if (disposed) {
            cleanup();
            return () => undefined;
        }
        cleanups.add(cleanup);
        return () => {
            if (cleanups.delete(cleanup)) {
                cleanup();
            }
        };
    }

    tryOnScopeDispose(() => {
        disposed = true;
        for (const cleanup of [...cleanups]) {
            cleanup();
        }
        cleanups.clear();
    });

    function waitForCondition(predicate: () => boolean, options?: IWaitForConditionOptions): Promise<boolean> {
        const signal = options?.signal;
        if (disposed || signal?.aborted) {
            return Promise.resolve(false);
        }
        if (predicate()) {
            return Promise.resolve(true);
        }
        return new Promise<boolean>((resolve) => {
            let settled = false;
            const settle = (matched: boolean) => {
                if (settled) {
                    return;
                }
                settled = true;
                release();
                resolve(matched);
            };
            const onAbort = () => settle(false);
            const stop = watch(
                predicate,
                (matched) => {
                    if (matched) {
                        settle(true);
                    }
                },
                { flush: 'sync' },
            );
            signal?.addEventListener('abort', onAbort, { once: true });
            const release = trackCleanup(() => {
                stop();
                signal?.removeEventListener('abort', onAbort);
                if (!settled) {
                    settled = true;
                    resolve(false);
                }
            });
        });
    }

    return {
        isDisposed: () => disposed,
        trackCleanup,
        waitForCondition,
    };
}
