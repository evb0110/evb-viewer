import { describe, expect, it } from 'vitest';
import { PDF_DECRYPT_PASSWORD_MAX_BYTES, isPdfDecryptPassword } from '@contracts/pdfDecryptSchemas';

describe('PDF decryption password', () => {
    it('enforces the UTF-8 password byte limit', () => {
        expect(isPdfDecryptPassword('x'.repeat(PDF_DECRYPT_PASSWORD_MAX_BYTES))).toBe(true);
        expect(isPdfDecryptPassword('x'.repeat(PDF_DECRYPT_PASSWORD_MAX_BYTES + 1))).toBe(false);
        const maxMultibytePassword = `${'🔒'.repeat(1023)}€`;
        expect(isPdfDecryptPassword(maxMultibytePassword)).toBe(true);
        expect(isPdfDecryptPassword(maxMultibytePassword + 'x')).toBe(false);
        expect(isPdfDecryptPassword(3)).toBe(false);
    });
});
