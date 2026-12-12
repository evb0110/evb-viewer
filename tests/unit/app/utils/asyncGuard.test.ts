import { beforeEach, describe, expect, it, vi } from 'vitest';
import { guardAsync } from '@app/utils/asyncGuard';

const loggerSpies = vi.hoisted(() => ({
    error: vi.fn(),
    debug: vi.fn(),
    diagnostic: vi.fn(),
    diagnosticThrottled: vi.fn(),
    warn: vi.fn(),
}));

vi.mock('@app/utils/browserLogger', () => ({ BrowserLogger: loggerSpies }));

describe('asyncGuard', () => {
    beforeEach(() => {
        vi.clearAllMocks();
    });

    it('logs rejected promises', async () => {
        guardAsync(Promise.reject(new Error('boom')), {
            category: 'background-diagnostic',
            scope: 'test-scope',
            message: 'Failed to run task',
        });

        await Promise.resolve();

        expect(loggerSpies.error).not.toHaveBeenCalled();
        expect(loggerSpies.warn).toHaveBeenCalledTimes(1);
        expect(loggerSpies.warn).toHaveBeenCalledWith(
            'test-scope',
            'Failed to run task',
            expect.objectContaining({
                category: 'background-diagnostic',
                error: expect.objectContaining({ message: 'boom' }),
            }),
        );
    });

    it('logs expected cancellations at debug level', async () => {
        const error = new DOMException('Aborted', 'AbortError');

        guardAsync(Promise.reject(error), {
            category: 'background-diagnostic',
            scope: 'test-scope',
            message: 'Task was canceled',
        });

        await Promise.resolve();

        expect(loggerSpies.error).not.toHaveBeenCalled();
        expect(loggerSpies.debug).toHaveBeenCalledWith(
            'test-scope',
            'Task was canceled',
            expect.objectContaining({
                category: 'background-diagnostic',
                canceled: true,
                error,
            }),
        );
    });
});
