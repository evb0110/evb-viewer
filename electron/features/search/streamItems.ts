import { abortErrorFromSignal } from '@electron/utils/abort';

export interface IStreamItemsOptions<T> {
    /** Maximum queued bytes before `waitForDrain()` pauses the producer. */
    maxBufferedBytes?: number | undefined;
    /** Measures one queued item's byte weight when `maxBufferedBytes` is set. */
    measureItemBytes?: ((item: T) => number) | undefined;
}

export type TStreamItemsWaitForDrain = (nextItemBytes?: number, waitSignal?: AbortSignal) => Promise<void>;

/**
 * Adapts a producer that emits items through a callback into an async iterable.
 * Leaving the iteration early aborts the producer. When `maxBufferedBytes` is
 * configured, the producer can await `waitForDrain(nextItemBytes)` before
 * launching more work or admitting queued items so a stalled consumer never
 * accumulates payloads beyond the queue budget, while allowing direct
 * single-item handoff when an individually permitted item exceeds the cap.
 */
export async function* streamItems<T>(
    produce: (emit: (item: T) => void, signal: AbortSignal, waitForDrain: TStreamItemsWaitForDrain) => Promise<unknown>,
    signal?: AbortSignal,
    options: IStreamItemsOptions<T> = {},
): AsyncGenerator<T> {
    const controller = new AbortController();
    const abort = () => controller.abort(signal?.reason);
    signal?.addEventListener('abort', abort, { once: true });
    if (signal?.aborted) {
        abort();
    }
    const maxBufferedBytes =
        options.maxBufferedBytes !== undefined && Number.isFinite(options.maxBufferedBytes) && options.maxBufferedBytes > 0
            ? options.maxBufferedBytes
            : undefined;
    const measureItemBytes = options.measureItemBytes;
    const items: Array<{ item: T; bytes: number }> = [];
    let bufferedBytes = 0;
    let wake: (() => void) | null = null;
    const canAdmit = (nextItemBytes: number | undefined) => {
        if (maxBufferedBytes === undefined) {
            return true;
        }
        if (nextItemBytes === undefined) {
            return bufferedBytes < maxBufferedBytes;
        }
        const normalizedBytes = Math.max(0, nextItemBytes);
        if (normalizedBytes > maxBufferedBytes) {
            // Direct single-item handoff: wait until the queue is empty and the
            // consumer is awaiting the next item so an individually permitted
            // oversized page never deadlocks and never buffers ahead.
            return items.length === 0 && wake !== null;
        }
        return bufferedBytes + normalizedBytes <= maxBufferedBytes;
    };
    const drainWaiters = new Set<{
        readonly nextItemBytes: number | undefined;
        readonly notify: () => void;
    }>();
    const releaseDrainWaiters = () => {
        for (const waiter of [...drainWaiters]) {
            if (canAdmit(waiter.nextItemBytes)) {
                waiter.notify();
            }
        }
    };
    const waitForDrain: TStreamItemsWaitForDrain = async (nextItemBytes?: number, waitSignal?: AbortSignal) => {
        if (controller.signal.aborted) {
            throw abortErrorFromSignal(controller.signal);
        }
        if (waitSignal?.aborted) {
            throw abortErrorFromSignal(waitSignal);
        }
        if (canAdmit(nextItemBytes)) {
            return;
        }
        await new Promise<void>((resolve, reject) => {
            const cleanup = () => {
                controller.signal.removeEventListener('abort', onAbort);
                waitSignal?.removeEventListener('abort', onWaitAbort);
                drainWaiters.delete(waiter);
            };
            const onAbort = () => {
                cleanup();
                reject(abortErrorFromSignal(controller.signal));
            };
            const onWaitAbort = () => {
                cleanup();
                reject(abortErrorFromSignal(waitSignal!));
            };
            const waiter = {
                nextItemBytes,
                notify: () => {
                    cleanup();
                    resolve();
                },
            };
            if (controller.signal.aborted) {
                onAbort();
                return;
            }
            if (waitSignal?.aborted) {
                onWaitAbort();
                return;
            }
            controller.signal.addEventListener('abort', onAbort, { once: true });
            waitSignal?.addEventListener('abort', onWaitAbort, { once: true });
            drainWaiters.add(waiter);
        });
    };
    const run = {
        settled: false,
        failure: null as Error | null,
    };
    const production = produce(
        (item) => {
            const bytes = maxBufferedBytes !== undefined && measureItemBytes ? Math.max(0, measureItemBytes(item)) : 0;
            items.push({ item, bytes });
            bufferedBytes += bytes;
            const notify = wake;
            wake = null;
            notify?.();
        },
        controller.signal,
        waitForDrain,
    )
        .then(
            () => undefined,
            (error: unknown) => {
                run.failure = error instanceof Error ? error : new Error(String(error));
            },
        )
        .finally(() => {
            run.settled = true;
            const notify = wake;
            wake = null;
            notify?.();
        });
    try {
        for (;;) {
            const entry = items.shift();
            if (entry !== undefined) {
                bufferedBytes = Math.max(0, bufferedBytes - entry.bytes);
                releaseDrainWaiters();
                yield entry.item;
                continue;
            }
            if (run.failure !== null) {
                throw run.failure;
            }
            if (run.settled) {
                return;
            }
            await new Promise<void>((resolve) => {
                wake = resolve;
                releaseDrainWaiters();
            });
            wake = null;
        }
    } finally {
        controller.abort();
        signal?.removeEventListener('abort', abort);
        await production;
    }
}
