import { describe, expect, it } from 'vitest';
import { requireDocumentRef } from '@contracts/documentRef';
import {
    decodeDocumentRevisionChangedEvent,
    isDocumentRevisionInfo,
    parseDocumentRevisionToken,
    requireDocumentRevisionToken,
} from '@contracts/documentRevision';
import { requireEpochMs } from '@contracts/timestamps';

describe('documentRevision contracts', () => {
    it('parses and trims valid revision tokens while rejecting blank or oversized values', () => {
        expect(parseDocumentRevisionToken('  rev-1  ')).toBe('rev-1');
        expect(requireDocumentRevisionToken('rev-2')).toBe('rev-2');
        expect(parseDocumentRevisionToken('')).toBeNull();
        expect(parseDocumentRevisionToken('   ')).toBeNull();
        expect(parseDocumentRevisionToken('x'.repeat(513))).toBeNull();
        expect(parseDocumentRevisionToken(42)).toBeNull();
        expect(() => requireDocumentRevisionToken('   ')).toThrow(TypeError);
    });

    it('validates revision info and decodes revision changed events', () => {
        const info = {
            version: 1 as const,
            token: requireDocumentRevisionToken('rev-10'),
            documentRef: requireDocumentRef('/tmp/paper.pdf'),
            authority: 'electron-working-copy' as const,
            contentRevision: 3,
            mintedAt: requireEpochMs(1_700_000_000_000),
        };
        expect(isDocumentRevisionInfo(info)).toBe(true);
        expect(
            decodeDocumentRevisionChangedEvent({
                ...info,
                previousToken: '  rev-9  ',
                reason: 'write',
            }),
        ).toEqual({
            ...info,
            previousToken: 'rev-9',
            reason: 'write',
        });
        expect(
            decodeDocumentRevisionChangedEvent({
                ...info,
                previousToken: '   ',
                reason: 'write',
            }),
        ).toBeNull();
    });
});
