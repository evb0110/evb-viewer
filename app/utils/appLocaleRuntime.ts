import { shallowRef } from 'vue';
import enMessages from '@i18n-app/messages/en';
import type { TTranslateFn } from '@i18n-app';
import { DEFAULT_LOCALE, createLocaleRuntime, resolveLocale, type TLocale, type TLocaleMessages } from '@i18n-core';

const LAZY_LOCALE_MESSAGE_LOADERS: Readonly<Record<Exclude<TLocale, typeof DEFAULT_LOCALE>, () => Promise<{ default: TLocaleMessages }>>> =
    {
        ru: () => import('@i18n-app/messages/ru'),
        fr: () => import('@i18n-app/messages/fr'),
        de: () => import('@i18n-app/messages/de'),
        es: () => import('@i18n-app/messages/es'),
        it: () => import('@i18n-app/messages/it'),
        pt: () => import('@i18n-app/messages/pt'),
        'pt-BR': () => import('@i18n-app/messages/ptBr'),
        nl: () => import('@i18n-app/messages/nl'),
    };

// The renderer's one locale owner. English ships in the entry chunk; other
// locales download on first use. The server only prerenders English static
// pages and never switches locale, so module scope is safe.
export const appLocaleRuntime = createLocaleRuntime<TLocale>({
    defaultLocale: DEFAULT_LOCALE,
    defaultMessages: enMessages,
    resolveLocale,
    loadMessages: async (locale) => (locale === DEFAULT_LOCALE ? enMessages : (await LAZY_LOCALE_MESSAGE_LOADERS[locale]()).default),
    createCell: shallowRef,
});

export const appTranslate: TTranslateFn = (key, ...args) => appLocaleRuntime.translate(key, args[0]);
