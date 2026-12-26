import { afterEach, describe, expect, it, vi } from 'vitest';
import { waitForBoundedOperation } from '@node-runtime/waitForBoundedOperation';

afterEach(() => vi.useRealTimers());

const never = () => new Promise<never>(() => undefined);

describe('waitForBoundedOperation', () => {
    it('rejects with the custom error at the deadline and calls onTimeout once', async () => {
        vi.useFakeTimers();
        class StatTimeoutError extends Error {}
        const onTimeout = vi.fn();
        const wait = expect(
            waitForBoundedOperation(never(), {
                timeoutMs: 250,
                timeoutError: () => new StatTimeoutError('Assistant interrupt timed out.'),
                onTimeout,
            }),
        ).rejects.toBeInstanceOf(StatTimeoutError);
        await vi.advanceTimersByTimeAsync(1_000);
        await wait;
        expect(onTimeout).toHaveBeenCalledTimes(1);
        expect(vi.getTimerCount()).toBe(0);
    });
});
