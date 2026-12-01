import {afterEach, beforeEach, describe, expect, it, vi} from 'vitest';
import {awaitWithAbort, waitForVisualFrames} from '@app/utils/asyncHelpers';

describe('waitForVisualFrames', () => {
    beforeEach(() => {
        vi.useFakeTimers();
    });

    afterEach(() => {
        vi.useRealTimers();
        vi.unstubAllGlobals();
    });

    it('waits for requestAnimationFrame when the document is visible', async () => {
        const requestAnimationFrame = vi.fn((callback: FrameRequestCallback) => {
            callback(0);
            return 1;
        });
        vi.stubGlobal('window', {requestAnimationFrame});
        vi.stubGlobal('document', {hidden: false});

        await waitForVisualFrames({frames: 2});

        expect(requestAnimationFrame).toHaveBeenCalledTimes(2);
    });

    it('falls back to a timeout when the document is hidden', async () => {
        vi.stubGlobal('window', {requestAnimationFrame: vi.fn()});
        vi.stubGlobal('document', {hidden: true});

        const waitPromise = waitForVisualFrames({hiddenFallbackMs: 25});
        let settled = false;
        void waitPromise.then(() => {
            settled = true;
        });
        await vi.advanceTimersByTimeAsync(24);
        expect(settled).toBe(false);

        await vi.advanceTimersByTimeAsync(1);
        await expect(waitPromise).resolves.toBeUndefined();
    });

    it('uses the watchdog when a visible animation frame never fires', async () => {
        const requestAnimationFrame = vi.fn(() => 1);
        vi.stubGlobal('window', {requestAnimationFrame});
        vi.stubGlobal('document', {hidden: false});

        const waitPromise = waitForVisualFrames({timeoutMs: 64});
        let settled = false;
        void waitPromise.then(() => {
            settled = true;
        });

        await vi.advanceTimersByTimeAsync(63);
        expect(settled).toBe(false);

        await vi.advanceTimersByTimeAsync(1);
        await expect(waitPromise).resolves.toBeUndefined();
        expect(requestAnimationFrame).toHaveBeenCalledOnce();
    });
});

// A late rejection nobody handled would fail the run: Vitest reports every unhandled rejection.
describe('awaitWithAbort', () => {
    it('returns the value of an operation nobody aborts, and the operation itself without a signal', async () => {
        const operation = Promise.resolve('done');
        expect(awaitWithAbort(operation, undefined)).toBe(operation);
        await expect(awaitWithAbort(Promise.resolve('done'), new AbortController().signal)).resolves.toBe('done');
    });

    it('rejects at once with the reason of a signal aborted before the call, and absorbs the late rejection', async () => {
        const controller = new AbortController();
        const reason = new Error('stopped first');
        controller.abort(reason);
        const operation = Promise.withResolvers<string>();

        await expect(awaitWithAbort(operation.promise, controller.signal)).rejects.toBe(reason);
        operation.reject(new Error('the operation failed later'));
    });

    it('stops waiting when aborted while the operation is pending, with an AbortError for a reason that is not an Error', async () => {
        const controller = new AbortController();
        const operation = Promise.withResolvers<string>();
        const waited = awaitWithAbort(operation.promise, controller.signal);

        controller.abort('not an error');

        await expect(waited).rejects.toMatchObject({name: 'AbortError'});
        // The operation's own answer, arriving afterwards, changes nothing.
        operation.resolve('too late');
        await expect(waited).rejects.toMatchObject({name: 'AbortError'});
    });

    it('keeps the abort when the operation rejects after it, without an unhandled rejection', async () => {
        const controller = new AbortController();
        const reason = new DOMException('OCR was canceled', 'AbortError');
        const operation = Promise.withResolvers<string>();
        const waited = awaitWithAbort(operation.promise, controller.signal);

        controller.abort(reason);
        await expect(waited).rejects.toBe(reason);
        operation.reject(new Error('the worker failed after the cancel'));
        await expect(waited).rejects.toBe(reason);
    });
});
