import { describe, expect, it } from 'vitest';
import { MAX_DOCUMENT_ALLOCATION_BYTES, assertDocumentAllocationSize, FILE_STAT_RESULT_SCHEMA } from '@contracts/electronApiDocuments';
import * as v from 'valibot';

describe('trusted IPC payload decoders', () => {
    it('rejects malformed file sizes and oversized allocation requests', () => {
        for (const value of [{ size: '42' }, { size: -1 }, { size: Number.MAX_SAFE_INTEGER + 1 }]) {
            expect(v.safeParse(FILE_STAT_RESULT_SCHEMA, value, { abortEarly: true }).success, JSON.stringify(value)).toBe(false);
        }
        expect(() => assertDocumentAllocationSize(MAX_DOCUMENT_ALLOCATION_BYTES + 1)).toThrow(
            `no greater than ${MAX_DOCUMENT_ALLOCATION_BYTES} bytes`,
        );
    });
});
