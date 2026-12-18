import { DEFAULT_LOCALE, LOCALE_CODES, type TLocale } from '../../packages/i18n-core/localeCodes';
import { tutorialRoutes } from './tutorials';

// Every indexable page, in its default-locale form. Other locales add a
// `/<code>` prefix (`prefix_except_default`), so `/features` is also `/ru/features`.
export const LANDING_PAGE_PATHS = ['/', '/docs', '/features', '/privacy', '/tutorials', ...tutorialRoutes] as const;

export const LOCALE_COOKIE_NAME = 'i18n_locale';
export const LOCALE_COOKIE_MAX_AGE_SECONDS = 60 * 60 * 24 * 365;

// Localized route records are named `<page>___<locale>`, so the router (which
// matches paths case-insensitively) still reports the locale for `/RU`.
const LOCALE_ROUTE_NAME_SEPARATOR = '___';

export function isLandingLocale(value: unknown): value is TLocale {
    return LOCALE_CODES.some((code) => code === value);
}

export function localizeLandingPath(path: string, locale: TLocale): string {
    if (locale === DEFAULT_LOCALE) {
        return path;
    }
    return path === '/' ? `/${locale}` : `/${locale}${path}`;
}

export function localizeRouteName(baseName: string, locale: TLocale): string {
    return `${baseName}${LOCALE_ROUTE_NAME_SEPARATOR}${locale}`;
}

export function parseLocalizedRouteName(name: unknown): { baseName: string; locale: TLocale } | null {
    if (typeof name !== 'string') {
        return null;
    }
    const separatorIndex = name.lastIndexOf(LOCALE_ROUTE_NAME_SEPARATOR);
    const locale = name.slice(separatorIndex + LOCALE_ROUTE_NAME_SEPARATOR.length);
    return separatorIndex > 0 && isLandingLocale(locale) ? { baseName: name.slice(0, separatorIndex), locale } : null;
}

// Resolves the page's locale: the matched route's name, else (for a path no
// page matches, such as `/ru/missing`) its first segment, else the default.
export function resolveRouteLocale(name: unknown, path: string): TLocale {
    const segment = path.split('/')[1];
    return parseLocalizedRouteName(name)?.locale ?? (isLandingLocale(segment) ? segment : DEFAULT_LOCALE);
}

// Mirrors browser-language matching the site has always used: an exact tag
// match in header order wins over a base-language match at the same position;
// `q` weights are not consulted.
export function matchAcceptLanguage(header: string): TLocale | null {
    const tags = header.split(',').map((tag) => tag.split(';')[0] ?? '');
    const browserTags = tags.filter((tag) => tag !== '*' && tag !== '');
    const candidates: Array<{ locale: TLocale; score: number }> = [];
    const exactIndex = browserTags.findIndex((tag) => LOCALE_CODES.some((code) => code.toLowerCase() === tag.toLowerCase()));
    const exactTag = browserTags[exactIndex];
    const exact = exactTag === undefined ? undefined : LOCALE_CODES.find((code) => code.toLowerCase() === exactTag.toLowerCase());
    if (exact) {
        candidates.push({ locale: exact, score: 1 - exactIndex / browserTags.length });
    }
    const baseLanguage = (tag: string) => tag.split('-')[0]?.toLowerCase() ?? '';
    const baseIndex = browserTags.findIndex((tag) => LOCALE_CODES.some((code) => baseLanguage(code) === baseLanguage(tag)));
    const baseTag = browserTags[baseIndex];
    const base = baseTag === undefined ? undefined : LOCALE_CODES.find((code) => baseLanguage(code) === baseLanguage(baseTag));
    if (base) {
        candidates.push({ locale: base, score: 0.999 - baseIndex / browserTags.length });
    }
    candidates.sort((a, b) => (a.score === b.score ? b.locale.length - a.locale.length : b.score - a.score));
    return candidates[0]?.locale ?? null;
}

export function rootLocale(cookie: string | undefined, acceptLanguage: string | null | undefined): TLocale {
    return isLandingLocale(cookie) ? cookie : (matchAcceptLanguage(acceptLanguage ?? '') ?? DEFAULT_LOCALE);
}
