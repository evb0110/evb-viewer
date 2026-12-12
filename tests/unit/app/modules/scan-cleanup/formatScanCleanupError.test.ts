import { describe, expect, it } from 'vitest';
import {
    formatScanCleanupErrorByCode,
    formatScanCleanupErrorMessage,
} from '@app/modules/scan-cleanup/runtime/formatScanCleanupErrorMessage';

describe('formatScanCleanupErrorMessage', () => {
    it('bounds opaque technical detail', () => {
        const detail = 'x'.repeat(300);
        expect(formatScanCleanupErrorMessage('scanCleanup.failed', detail)).toBe(`scanCleanup.failed (${`${'x'.repeat(237)}...`})`);
    });
});

describe('formatScanCleanupErrorByCode', () => {
    const translate = ((key: string) => key) as never;

    it('uses the typed scratch figures instead of the native exception text', () => {
        expect(
            formatScanCleanupErrorByCode(
                {
                    t: translate,
                    locale: 'en',
                },
                'insufficient-scratch',
                'English native scratch exception',
                {
                    availableBytes: null,
                    requiredBytes: null,
                },
            ),
        ).toBe('scanCleanup.errors.insufficientScratch');
    });
});
