import { describe, expect, it } from 'vitest';
import { localizeLandingPath, matchAcceptLanguage, parseLocalizedRouteName, resolveRouteLocale } from '@landing/shared/localeRoutes';

describe('landing locale routes', () => {
    it('prefixes every locale except the default', () => {
        expect(localizeLandingPath('/', 'en')).toBe('/');
        expect(localizeLandingPath('/', 'pt-BR')).toBe('/pt-BR');
        expect(localizeLandingPath('/tutorials/bookmarks', 'ru')).toBe('/ru/tutorials/bookmarks');
    });

    it('reads the locale from the matched route, else from an unmatched path prefix', () => {
        expect(parseLocalizedRouteName('tutorials-slug___pt-BR')).toEqual({ baseName: 'tutorials-slug', locale: 'pt-BR' });
        expect(parseLocalizedRouteName('index')).toBeNull();
        // The router matches `/RU` case-insensitively; the route name still says `ru`.
        expect(resolveRouteLocale('index___ru', '/RU')).toBe('ru');
        expect(resolveRouteLocale(undefined, '/ru/missing')).toBe('ru');
        expect(resolveRouteLocale(undefined, '/xx/features')).toBe('en');
    });

    it('matches Accept-Language in header order, preferring an exact tag at the same position', () => {
        expect(matchAcceptLanguage('ru-RU,ru;q=0.9')).toBe('ru');
        expect(matchAcceptLanguage('pt-br')).toBe('pt-BR');
        expect(matchAcceptLanguage('pt-PT')).toBe('pt');
        expect(matchAcceptLanguage('de-AT')).toBe('de');
        expect(matchAcceptLanguage('zh-CN,pt-BR;q=0.5')).toBe('pt-BR');
        expect(matchAcceptLanguage('ja,ru;q=0.5')).toBe('ru');
        expect(matchAcceptLanguage('en-GB,ru;q=0.8')).toBe('en');
        // Weights are not consulted: the first listed language wins.
        expect(matchAcceptLanguage('fr;q=0.3,de;q=0.9')).toBe('fr');
        expect(matchAcceptLanguage('*')).toBeNull();
        expect(matchAcceptLanguage('')).toBeNull();
    });
});
