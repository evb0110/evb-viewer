import { describe, expect, it } from 'vitest';
import {
    PDF_DECRYPT_PASSWORD_MAX_BYTES,
    isPdfDecryptPassword,
    isPdfDecryptRequest,
    isPdfDecryptResult,
} from '@contracts/pdfDecryptSchemas';

describe('pdf decrypt outcome guard', () => {
    it('accepts optional and malformed decrypt requests', () => {
        expect(isPdfDecryptRequest(undefined)).toBe(true);
        expect(isPdfDecryptRequest({})).toBe(true);
        expect(isPdfDecryptRequest({ password: 'secret' })).toBe(true);
        expect(isPdfDecryptPassword('x'.repeat(PDF_DECRYPT_PASSWORD_MAX_BYTES))).toBe(true);
        expect(isPdfDecryptPassword('x'.repeat(PDF_DECRYPT_PASSWORD_MAX_BYTES + 1))).toBe(false);
        expect(isPdfDecryptRequest({ password: 'x'.repeat(PDF_DECRYPT_PASSWORD_MAX_BYTES + 1) })).toBe(false);
        const maxMultibytePassword = `${'🔒'.repeat(1023)}€`;
        expect(new TextEncoder().encode(maxMultibytePassword)).toHaveLength(PDF_DECRYPT_PASSWORD_MAX_BYTES);
        expect(isPdfDecryptPassword(maxMultibytePassword)).toBe(true);
        expect(isPdfDecryptRequest({ password: 3 })).toBe(false);
        expect(isPdfDecryptRequest(null)).toBe(false);
    });

    it.each([
        {
            outcome: 'encrypted',
            wasEncrypted: true,
            revision: null,
        },
        {
            outcome: 'rewritten',
            wasEncrypted: true,
            revision: -1,
        },
    ])('rejects malformed decrypt results %#', (value) => {
        expect(isPdfDecryptResult(value)).toBe(false);
    });
});
