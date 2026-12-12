import { beforeEach, describe, expect, it, vi } from 'vitest';
import type { IFailureReceipt } from '@contracts/diagnostics/failureReceipt';
import { requireEpochMs } from '@contracts/timestamps';

const mocks = vi.hoisted(() => ({ browserLogger: { error: vi.fn() } }));

vi.mock('@app/utils/browserLogger', () => ({ BrowserLogger: mocks.browserLogger }));

function createFailure(eventId: string): IFailureReceipt {
    return {
        eventId: eventId as IFailureReceipt['eventId'],
        code: 'UNCLASSIFIED_RENDERER_ERROR',
        occurredAt: requireEpochMs(1767225600000),
        severity: 'error',
    };
}

function createOptions(key: 'app-bootstrap' | 'electron-platform-contract' | 'electron-preload-bridge') {
    return {
        error: new Error(`${key} failed`),
        key,
        message: 'Bootstrap failed',
        section: 'loader',
        title: 'Startup failure',
    } as const;
}

describe('renderer bootstrap failure ownership', () => {
    beforeEach(() => {
        vi.resetModules();
        vi.clearAllMocks();
        mocks.browserLogger.error.mockReturnValue(createFailure('0123456789abcdef0123456789abcdef'));
    });

    it('reuses one receipt and presentation for the same closed bootstrap key', async () => {
        const { getOrCaptureRendererBootstrapFailure } = await import('@app/utils/getOrCaptureRendererBootstrapFailure');

        const first = getOrCaptureRendererBootstrapFailure(createOptions('electron-preload-bridge'));
        const second = getOrCaptureRendererBootstrapFailure({
            ...createOptions('electron-preload-bridge'),
            error: new Error('a later bridge observation failed'),
            title: 'A different title must not replace the first presentation',
        });

        expect(second).toBe(first);
        expect(second.failure).toBe(first.failure);
        expect(mocks.browserLogger.error).toHaveBeenCalledOnce();
    });
});
