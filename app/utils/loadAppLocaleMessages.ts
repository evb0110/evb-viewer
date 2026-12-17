import enMessages from '@i18n-app/messages/en';
import { DEFAULT_LOCALE, resolveLocale, type TLocale } from '@i18n-core';

const LAZY_LOCALE_MESSAGE_LOADERS: Readonly<
    Record<Exclude<TLocale, typeof DEFAULT_LOCALE>, () => Promise<{ default: Record<string, unknown> }>>
> = {
    ru: () => import('@i18n-app/messages/ru'),
    fr: () => import('@i18n-app/messages/fr'),
    de: () => import('@i18n-app/messages/de'),
    es: () => import('@i18n-app/messages/es'),
    it: () => import('@i18n-app/messages/it'),
    pt: () => import('@i18n-app/messages/pt'),
    'pt-BR': () => import('@i18n-app/messages/ptBr'),
    nl: () => import('@i18n-app/messages/nl'),
};

export function getDefaultLocaleMessages(): Record<string, unknown> {
    return enMessages;
}

export async function loadAppLocaleMessages(locale: string): Promise<Record<string, unknown>> {
    const resolved = resolveLocale(locale);
    if (resolved === DEFAULT_LOCALE) {
        return enMessages;
    }
    const { default: messages } = await LAZY_LOCALE_MESSAGE_LOADERS[resolved]();
    return messages;
}
