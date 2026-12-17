import { computed } from 'vue';
import type { TLocale } from '@i18n-app';
import { appLocaleRuntime, appTranslate } from '@app/utils/appLocaleRuntime';

// The renderer has one locale owner (appLocaleRuntime), so every caller shares
// this interface instead of allocating a computed and closures per call.
const typedI18n = {
    locale: computed<TLocale>(() => appLocaleRuntime.locale.value),
    t: appTranslate,
    setLocale: (locale: TLocale) => appLocaleRuntime.setLocale(locale),
    loadLocaleMessages: (locale: TLocale) => appLocaleRuntime.loadLocaleMessages(locale),
};

export const useTypedI18n = () => typedI18n;
