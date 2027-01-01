export const LOCALE_CODES = ['en', 'ru', 'fr', 'de', 'es', 'it', 'pt', 'pt-BR', 'nl'] as const;

export type TLocale = (typeof LOCALE_CODES)[number];

export const DEFAULT_LOCALE = 'en' satisfies TLocale;

const LOCALE_CODES_BY_NORMALIZED_VALUE = new Map<string, TLocale>(LOCALE_CODES.map((locale) => [locale.toLowerCase(), locale]));

function findSupportedLocale(value: unknown): TLocale | undefined {
    if (typeof value !== 'string') {
        return undefined;
    }

    const normalizedValue = value.trim().toLowerCase().replace(/_/g, '-');
    return (
        LOCALE_CODES_BY_NORMALIZED_VALUE.get(normalizedValue) ?? LOCALE_CODES_BY_NORMALIZED_VALUE.get(normalizedValue.split('-')[0] ?? '')
    );
}

export function isSupportedLocale(value: unknown): boolean {
    return findSupportedLocale(value) !== undefined;
}

export function resolveLocale(value: unknown): TLocale {
    return findSupportedLocale(value) ?? DEFAULT_LOCALE;
}
