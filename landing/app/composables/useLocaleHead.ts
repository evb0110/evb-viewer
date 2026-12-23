import { LOCALE_DEFINITIONS } from '~/i18n/locales';
import { localizeRouteName, parseLocalizedRouteName } from '~~/shared/localeRoutes';
import { buildAbsoluteUrl, normalizeSiteUrl } from '~~/shared/seo';

function formatOgLocale(language: string) {
    return language.replace(/-/g, '_');
}

// `<html lang dir>`, hreflang alternates (with `x-default` on the default
// locale), the canonical link, and OpenGraph locales for the current page.
// The ids let a page's own `useSeoMeta` override `og:url`.
export function useLocaleHead() {
    const { locale } = useTypedI18n();
    const route = useRoute();
    const router = useRouter();
    const runtimeConfig = useRuntimeConfig();

    return computed(() => {
        const current = LOCALE_DEFINITIONS.find((definition) => definition.code === locale.value) ?? LOCALE_DEFINITIONS[0];
        const htmlAttrs = { dir: 'ltr' as const, lang: current.language };
        const localized = parseLocalizedRouteName(route.name);
        if (!localized) {
            return { htmlAttrs, link: [], meta: [] };
        }
        const siteUrl = normalizeSiteUrl(runtimeConfig.public.siteUrl);
        const hrefFor = (code: (typeof LOCALE_DEFINITIONS)[number]['code']) => {
            const { path } = router.resolve({ name: localizeRouteName(localized.baseName, code), params: route.params });
            return buildAbsoluteUrl(siteUrl, path);
        };
        const alternates = LOCALE_DEFINITIONS.map((definition) => ({
            id: `i18n-alt-${definition.language}`,
            rel: 'alternate' as const,
            href: hrefFor(definition.code),
            hreflang: definition.language,
        }));
        const canonical = hrefFor(current.code);
        return {
            htmlAttrs,
            link: [
                { id: 'i18n-xd', rel: 'alternate' as const, href: hrefFor(LOCALE_DEFINITIONS[0].code), hreflang: 'x-default' },
                ...alternates,
                { id: 'i18n-can', rel: 'canonical' as const, href: canonical },
            ],
            meta: [
                { id: 'i18n-og-url', property: 'og:url', content: canonical },
                { id: 'i18n-og', property: 'og:locale', content: formatOgLocale(current.language) },
                ...LOCALE_DEFINITIONS.filter((definition) => definition.language !== current.language).map((definition) => ({
                    id: `i18n-og-alt-${definition.language}`,
                    property: 'og:locale:alternate',
                    content: formatOgLocale(definition.language),
                })),
            ],
        };
    });
}
