import { describe, expect, it } from 'vitest';
import { OPEN_BATCH_PROGRESS_SCHEMA, PDF_OPTIMIZE_PROGRESS_SCHEMA } from '@contracts/electronApiDocuments';
import * as v from 'valibot';

describe('progress event payload schemas', () => {
    const optimizePayload = {
        requestId: 'optimize-7',
        preset: 'balancedScanned',
        phase: 'rendering',
        processed: 3,
        total: 12,
        percent: 25,
    };
    const openBatchPayload = {
        operation: 'page-insert',
        requestId: 'open-9',
        processed: 2,
        total: 4,
        percent: 50,
        elapsedMs: 120,
        estimatedRemainingMs: null,
    };

    it.each([
        {
            ...optimizePayload,
            percent: Number.NaN,
        },
        {
            ...optimizePayload,
            requestId: 7,
        },
        'progress',
    ])('rejects malformed optimize progress %#', (payload) => {
        expect(v.safeParse(PDF_OPTIMIZE_PROGRESS_SCHEMA, payload, { abortEarly: true }).success).toBe(false);
    });

    it.each([
        {
            ...openBatchPayload,
            total: Number.NaN,
        },
        {
            ...openBatchPayload,
            operation: 'document-close',
        },
    ])('rejects malformed open-batch progress %#', (payload) => {
        expect(v.safeParse(OPEN_BATCH_PROGRESS_SCHEMA, payload, { abortEarly: true }).success).toBe(false);
    });
});
