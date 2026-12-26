import { describe, expect, it } from 'vitest';
import en from '@i18n-app/messages/en';

describe('DjVu failure wording', () => {
    it('distinguishes an unreadable document from a failed conversion', () => {
        expect(en.errors.djvu.open).toBe('Unable to open DjVu document');
        expect(en.errors.djvu.convert).toBe('Conversion failed');
    });
});
