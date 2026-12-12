import { describe, expect, it } from 'vitest';
import { DEFAULT_LOCALE, isSupportedLocale, resolveLocale } from '@i18n-core';

describe('locale registry', () => {
    it('resolves regional browser tags before falling back to a base locale', () => {
        expect(isSupportedLocale('pt-BR')).toBe(true);
        expect(isSupportedLocale('fr-CA')).toBe(true);
        expect(isSupportedLocale('unknown')).toBe(false);
        expect(resolveLocale('pt-BR')).toBe('pt-BR');
        expect(resolveLocale('pt-br')).toBe('pt-BR');
        expect(resolveLocale('fr-CA')).toBe('fr');
        expect(resolveLocale('unknown')).toBe(DEFAULT_LOCALE);
    });
});
