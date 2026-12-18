import { describe, expect, it } from 'vitest';
import middleware from '@landing/localeMiddleware';
import { localizeLandingPath, matchAcceptLanguage, parseLocalizedRouteName, resolveRouteLocale } from '@landing/shared/localeRoutes';

describe('landing locale routes', () => {
    it('negotiates only the bare root before serving static English HTML', () => {
        const request = (cookie: string) =>
            middleware(
                new Request('https://evb-viewer.com/?source=abc%20def', {
                    headers: { cookie, 'accept-language': 'pt-BR,fr' },
                }),
            );
        const english = request('i18n_locale=en');
        expect(english.headers.get('x-middleware-next')).toBe('1');
        expect(english.headers.has('set-cookie')).toBe(false);
        const remembered = request('theme=light; i18n_locale=ru');
        expect(remembered.status).toBe(302);
        expect(remembered.headers.get('location')).toBe('https://evb-viewer.com/ru?source=abc%20def');
        expect(remembered.headers.get('cache-control')).toContain('no-store');
        const detected = request('i18n_locale=invalid');
        expect(detected.headers.get('location')).toBe('https://evb-viewer.com/pt-BR?source=abc%20def');
        expect(detected.headers.get('set-cookie')).toContain('i18n_locale=pt-BR;');
    });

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
