import type { TLocale, TTranslateFn } from '@i18n-app';
import {
    DEFAULT_LOCALE,
    formatTranslationLeaf,
    getNestedTranslationLeaf,
    isSupportedLocale,
    normalizeTranslationParams,
    resolveLocale,
} from '@i18n-core';

export function readNuxtI18nLocale(composer: unknown): TLocale | undefined {
    if (!composer || typeof composer !== 'object') {
        return undefined;
    }
    const localeRef: unknown = Reflect.get(composer, 'locale');
    const rawLocale =
        typeof localeRef === 'string'
            ? localeRef
            : localeRef && typeof localeRef === 'object' && typeof Reflect.get(localeRef, 'value') === 'string'
              ? String(Reflect.get(localeRef, 'value'))
              : null;
    return rawLocale && isSupportedLocale(rawLocale) ? resolveLocale(rawLocale) : undefined;
}

export function createPluginTranslate(
    getLocaleMessages: (locale: TLocale) => Record<string, unknown>,
    getLocale: () => TLocale | null | undefined,
): TTranslateFn {
    const t: TTranslateFn = (key, ...args) => {
        const params = normalizeTranslationParams(args[0]);
        const locale = getLocale() ?? DEFAULT_LOCALE;
        const leaf =
            getNestedTranslationLeaf(getLocaleMessages(locale), key) ??
            getNestedTranslationLeaf(getLocaleMessages(DEFAULT_LOCALE), key) ??
            key;

        return formatTranslationLeaf(leaf, params, locale);
    };

    return t;
}
