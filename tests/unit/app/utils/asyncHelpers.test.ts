import { describe, expect, it } from 'vitest';
import { awaitWithAbort } from '@app/utils/asyncHelpers';

// A late rejection nobody handled would fail the run: Vitest reports every unhandled rejection.
describe('awaitWithAbort', () => {
    it('rejects at once with the reason of a signal aborted before the call, and absorbs the late rejection', async () => {
        const controller = new AbortController();
        const reason = new Error('stopped first');
        controller.abort(reason);
        const operation = Promise.withResolvers<string>();

        await expect(awaitWithAbort(operation.promise, controller.signal)).rejects.toBe(reason);
        operation.reject(new Error('the operation failed later'));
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
