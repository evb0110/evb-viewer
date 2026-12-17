import type { TLocale } from '@i18n-app';
import { appLocaleRuntime, appTranslate } from '@app/utils/appLocaleRuntime';

export const useTypedI18n = () => ({
    locale: computed<TLocale>(() => appLocaleRuntime.locale.value),
    t: appTranslate,
    setLocale: (locale: TLocale) => appLocaleRuntime.setLocale(locale),
    loadLocaleMessages: (locale: TLocale) => appLocaleRuntime.loadLocaleMessages(locale),
});
