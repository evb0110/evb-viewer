import { describe, expect, it } from 'vitest';
import { DJVU_PLATFORM_FEATURE } from '@contracts/djvuPlatformFeature';
import { requireEpochMs } from '@contracts/timestamps';
import { requireRequestId, type TRequestId } from '@contracts/shared';
import type { IFailureReceipt } from '@contracts/diagnostics/failureReceipt';
import * as v from 'valibot';

const conversionFailure: IFailureReceipt = {
    eventId: '0123456789abcdef0123456789abcdef' as IFailureReceipt['eventId'],
    code: 'UNCLASSIFIED_MAIN_ERROR',
    occurredAt: requireEpochMs(1),
    severity: 'error',
};

describe('DjVu platform feature', () => {
    it('rejects oversized preview request IDs in the IPC schemas', () => {
        const oversizedRequestId = 'x'.repeat(129);
        expect(() =>
            v.parse(
                DJVU_PLATFORM_FEATURE.methods.renderPagePreview.ipc.args,
                ['/tmp/book.djvu', 1, { previewRequestId: oversizedRequestId }],
                { abortEarly: true },
            ),
        ).toThrow('renderPagePreview.options.previewRequestId exceeds maximum length (128)');
        expect(() => v.parse(DJVU_PLATFORM_FEATURE.methods.cancelPagePreview.ipc.args, [oversizedRequestId], { abortEarly: true })).toThrow(
            'cancelPagePreview.requestId exceeds maximum length (128)',
        );
    });

    it('carries usable conversion page sizes and drops the entire array when any tuple is unusable', () => {
        const convertComplete = DJVU_PLATFORM_FEATURE.events.onConvertComplete.payload;
        const pageSize = {
            width: 5100,
            height: 6600,
            dpi: 600,
        };
        expect(
            v.parse(convertComplete, {
                success: true,
                pdfPath: '/tmp/book.pdf',
                pageSizes: [pageSize],
            }),
        ).toEqual({
            success: true,
            pdfPath: '/tmp/book.pdf',
            pageSizes: [pageSize],
        });
        for (const pageSizes of [
            [
                pageSize,
                {
                    ...pageSize,
                    width: 0,
                },
            ],
            [
                {
                    ...pageSize,
                    width: 0,
                },
            ],
            [
                {
                    ...pageSize,
                    height: -1,
                },
            ],
            [
                {
                    ...pageSize,
                    dpi: Number.NaN,
                },
            ],
            [
                {
                    ...pageSize,
                    width: Number.POSITIVE_INFINITY,
                },
            ],
            Array.from({ length: 10_001 }, () => pageSize),
        ]) {
            expect(
                v.parse(convertComplete, {
                    success: true,
                    pdfPath: '/tmp/book.pdf',
                    pageSizes,
                }),
            ).toEqual({
                success: true,
                pdfPath: '/tmp/book.pdf',
            });
        }
        expect(
            v.parse(convertComplete, {
                success: true,
                pdfPath: '/tmp/book.pdf',
            }),
        ).toEqual({
            success: true,
            pdfPath: '/tmp/book.pdf',
        });
    });

    it('keeps the typed reason of a refused open, its receipt and expected cancellation in the open result contract', () => {
        const openResult = DJVU_PLATFORM_FEATURE.events.onOpenComplete.payload;
        const nativeMessage = 'djvused failed with exit code 10. Unrecognized DjVu Message';
        const refused = {
            success: false,
            requestId: 'djvu-open-1',
            error: nativeMessage,
            errorEnvelope: {
                code: 'invalid-djvu',
                message: nativeMessage,
            },
            failure: conversionFailure,
        };
        const canceled = {
            success: false,
            requestId: 'djvu-open-2',
            error: 'The operation was aborted',
            expected: {
                kind: 'expected',
                code: 'canceled',
            },
        };

        const admitted = {
            success: true,
            pageCount: 12,
            source: {
                sourceSize: 8,
                sourceModifiedAt: 1_700_000_000_000,
            },
        };
        expect(v.parse(openResult, admitted)).toEqual(admitted);
        expect(
            v.safeParse(openResult, {
                ...admitted,
                source: { sourceSize: 8 },
            }).success,
        ).toBe(false);
        expect(v.parse(openResult, refused)).toEqual(refused);
        expect(v.parse(openResult, canceled)).toEqual(canceled);
        expect(
            v.safeParse(openResult, {
                ...canceled,
                errorEnvelope: refused.errorEnvelope,
            }).success,
        ).toBe(false);
        expect(
            v.safeParse(openResult, {
                ...canceled,
                failure: conversionFailure,
            }).success,
        ).toBe(false);
        expect(
            v.safeParse(openResult, {
                success: true,
                pageCount: 1,
                errorEnvelope: {
                    code: 'djvu-raster-limit',
                    message: 'x',
                },
            }).success,
        ).toBe(false);
        expect(
            v.safeParse(openResult, {
                ...refused,
                errorEnvelope: {
                    code: 'native-crash',
                    message: nativeMessage,
                },
            }).success,
        ).toBe(false);
    });

    it('validates bounded native text-search request schemas', () => {
        expect(
            v.parse(
                DJVU_PLATFORM_FEATURE.methods.searchText.ipc.args,
                [
                    '/tmp/book.djvu',
                    'needle',
                    {
                        requestId: requireRequestId('djvu-search-1'),
                        pageCount: 431,
                        resultOffset: 'last',
                        wholeWord: true,
                    },
                ],
                { abortEarly: true },
            ),
        ).toEqual([
            '/tmp/book.djvu',
            'needle',
            {
                requestId: 'djvu-search-1',
                resultOffset: 'last',
                pageCount: 431,
                matchCase: false,
                wholeWord: true,
                useRegex: false,
            },
        ]);
        // This deliberately invalid branded value reaches the schema validator.
        const invalidRequestId = 'x'.repeat(129) as TRequestId;
        expect(() =>
            v.parse(
                DJVU_PLATFORM_FEATURE.methods.searchText.ipc.args,
                [
                    '/tmp/book.djvu',
                    'needle',
                    {
                        requestId: invalidRequestId,
                        pageCount: 431,
                    },
                ],
                { abortEarly: true },
            ),
        ).toThrow('searchText.options.requestId exceeds maximum length (128)');
        expect(() =>
            v.parse(
                DJVU_PLATFORM_FEATURE.methods.searchText.ipc.args,
                [
                    '/tmp/book.djvu',
                    'needle',
                    {
                        requestId: requireRequestId('djvu-search-2'),
                        pageCount: 0,
                    },
                ],
                { abortEarly: true },
            ),
        ).toThrow('searchText.options.pageCount must be a positive safe integer');
    });
});
