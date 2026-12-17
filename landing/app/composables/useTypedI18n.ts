import type { TLocale, TTranslateFn } from '~/i18n/locales';
import { localizeRouteName, parseLocalizedRouteName } from '~~/shared/localeRoutes';

export function useTypedI18n() {
    const runtime = useNuxtApp().$localeRuntime;
    const route = useRoute();
    const t: TTranslateFn = (key, params) => runtime.translate(key, params);

    // The URL owns the locale, so switching language opens the same page under
    // the other locale's path; the route middleware then applies it.
    async function setLocale(locale: TLocale) {
        const localized = parseLocalizedRouteName(route.name);
        if (!localized) {
            return;
        }
        await navigateTo({
            name: localizeRouteName(localized.baseName, locale),
            params: route.params,
            query: route.query,
            hash: route.hash,
        });
    }

    return {
        locale: computed<TLocale>(() => runtime.locale.value),
        t,
        setLocale,
    };
}
