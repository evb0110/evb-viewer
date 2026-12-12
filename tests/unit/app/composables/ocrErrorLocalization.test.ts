import type * as TViMockOriginalModule from '@app/composables/useTypedI18n';

import { describe, expect, it, vi } from 'vitest';

vi.mock('@app/composables/useTypedI18n', async (importOriginal) => ({
    ...(await importOriginal<typeof TViMockOriginalModule>()),
    useTypedI18n: () => ({ t: (key: string) => key }),
}));

describe('useOcrErrorLocalizer', () => {
    it('uses structured OCR error codes before generic fallback messages', async () => {
        const { useOcrErrorLocalizer } = await import('@app/composables/useOcrErrorLocalizer');
        const { localizeOcrError } = useOcrErrorLocalizer();

        expect(
            localizeOcrError(
                {
                    code: 'OCR_QUEUE_BACKPRESSURE',
                    message: 'Queue has 2048 pages waiting',
                    retryable: true,
                    details: { timestamp: 1 },
                },
                'errors.ocr.start',
            ),
        ).toBe('errors.ocr.errorCode.queueBackpressure: Queue has 2048 pages waiting');
    });

    it('normalizes Electron remote and Error prefixes before matching file errors', async () => {
        const { useOcrErrorLocalizer } = await import('@app/composables/useOcrErrorLocalizer');
        const { localizeOcrError } = useOcrErrorLocalizer();

        expect(
            localizeOcrError("Error invoking remote method 'ocr:create-searchable-pdf': Error: Invalid file path", 'errors.ocr.start'),
        ).toBe('errors.file.invalid');
    });

    it('rejects shallow objects with unknown codes or missing envelope fields', async () => {
        const { useOcrErrorLocalizer } = await import('@app/composables/useOcrErrorLocalizer');
        const { localizeOcrError } = useOcrErrorLocalizer();

        expect(
            localizeOcrError(
                {
                    code: 'ENOENT',
                    message: 'file not found',
                },
                'errors.ocr.start',
            ),
        ).toBe('errors.ocr.start');

        expect(
            localizeOcrError(
                {
                    code: 'OCR_INTERNAL_ERROR',
                    message: 'missing required fields',
                },
                'errors.ocr.start',
            ),
        ).toBe('errors.ocr.start');

        expect(
            localizeOcrError(
                {
                    code: 'OCR_INTERNAL_ERROR',
                    message: 'bad retryable',
                    retryable: 'yes',
                    details: { timestamp: 1 },
                },
                'errors.ocr.start',
            ),
        ).toBe('errors.ocr.start');

        expect(
            localizeOcrError(
                {
                    errorEnvelope: {
                        code: 'OCR_WORKER_UNAVAILABLE',
                        message: 'Worker exited',
                        retryable: true,
                        details: { timestamp: 1234 },
                    },
                },
                'errors.ocr.start',
            ),
        ).toBe('errors.ocr.errorCode.workerUnavailable: Worker exited');
    });
});
