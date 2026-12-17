import { shallowRef } from 'vue';
import en from '~/locales/en';
import { DEFAULT_LOCALE, createLocaleRuntime, resolveLocale, type TLocale, type TLocaleMessages } from '~/i18n/core';
import { LOCALE_COOKIE_MAX_AGE_SECONDS, LOCALE_COOKIE_NAME, resolveRouteLocale } from '~~/shared/localeRoutes';

const LAZY_LOCALE_MESSAGE_LOADERS: Readonly<Record<Exclude<TLocale, typeof DEFAULT_LOCALE>, () => Promise<{ default: TLocaleMessages }>>> =
    {
        ru: () => import('~/locales/ru'),
        fr: () => import('~/locales/fr'),
        de: () => import('~/locales/de'),
        es: () => import('~/locales/es'),
        it: () => import('~/locales/it'),
        pt: () => import('~/locales/pt'),
        'pt-BR': () => import('~/locales/ptBr'),
        nl: () => import('~/locales/nl'),
    };

// The page's path owns its locale (`/ru/...`), so every navigation applies the
// route's locale before rendering and remembers it for the next root visit.
// The runtime lives per app instance: one per server request, one in the browser.
export default defineNuxtPlugin({
    name: 'landing-locale',
    setup() {
        const runtime = createLocaleRuntime<TLocale>({
            defaultLocale: DEFAULT_LOCALE,
            defaultMessages: en,
            resolveLocale,
            loadMessages: async (locale) => (locale === DEFAULT_LOCALE ? en : (await LAZY_LOCALE_MESSAGE_LOADERS[locale]()).default),
            createCell: shallowRef,
        });
        const localeCookie = useCookie<string | null | undefined>(LOCALE_COOKIE_NAME, {
            path: '/',
            expires: new Date(Date.now() + LOCALE_COOKIE_MAX_AGE_SECONDS * 1000),
            sameSite: 'lax',
            secure: !import.meta.dev,
        });

        addRouteMiddleware(
            'landing-locale',
            async (to) => {
                const locale = resolveRouteLocale(to.name, to.path);
                await runtime.setLocale(locale);
                localeCookie.value = locale;
            },
            { global: true },
        );

        return { provide: { localeRuntime: runtime } };
    },
});
