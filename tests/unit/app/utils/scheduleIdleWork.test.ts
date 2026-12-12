// @vitest-environment happy-dom

import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { scheduleIdleWork } from '@app/utils/scheduleIdleWork';

describe('scheduleIdleWork', () => {
    beforeEach(() => {
        vi.useFakeTimers();
    });

    afterEach(() => {
        vi.unstubAllGlobals();
        vi.useRealTimers();
    });

    it('cancels work before execution', () => {
        Reflect.deleteProperty(window, 'requestIdleCallback');
        const work = vi.fn();
        const cancel = scheduleIdleWork(work);

        cancel();
        vi.runAllTimers();

        expect(work).not.toHaveBeenCalled();
    });

    it('runs at most once and ignores cancellation after start', () => {
        let callback: IdleRequestCallback | undefined;
        window.requestIdleCallback = vi.fn((scheduled) => {
            callback = scheduled;
            return 5;
        });
        window.cancelIdleCallback = vi.fn();
        const work = vi.fn();
        const cancel = scheduleIdleWork(work);

        callback?.({
            didTimeout: false,
            timeRemaining: () => 10,
        });
        callback?.({
            didTimeout: false,
            timeRemaining: () => 10,
        });
        cancel();

        expect(work).toHaveBeenCalledOnce();
        expect(window.cancelIdleCallback).not.toHaveBeenCalled();
    });
});
