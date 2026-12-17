import { LOCALE_DEFINITIONS } from '@i18n-core';
import { LANDING_PAGE_PATHS, localizeLandingPath } from '~~/shared/localeRoutes';
import { buildAbsoluteUrl, normalizeSiteUrl } from '~~/shared/seo';

const SORTED_PAGE_PATHS = [...LANDING_PAGE_PATHS].sort();

// One entry per localized page, each listing every language version
// (and `x-default`, the default-locale page) as hreflang alternates.
export default defineEventHandler((event) => {
    const siteUrl = normalizeSiteUrl(useRuntimeConfig(event).public.siteUrl);
    const urls = LOCALE_DEFINITIONS.flatMap((definition) =>
        SORTED_PAGE_PATHS.map((path) => {
            const alternates = [
                `        <xhtml:link rel="alternate" hreflang="x-default" href="${buildAbsoluteUrl(siteUrl, path)}" />`,
                ...LOCALE_DEFINITIONS.map(
                    (alternate) =>
                        `        <xhtml:link rel="alternate" hreflang="${alternate.language}" href="${buildAbsoluteUrl(siteUrl, localizeLandingPath(path, alternate.code))}" />`,
                ),
            ];
            return [
                '    <url>',
                `        <loc>${buildAbsoluteUrl(siteUrl, localizeLandingPath(path, definition.code))}</loc>`,
                ...alternates,
                '    </url>',
            ].join('\n');
        }),
    );

    setHeader(event, 'content-type', 'application/xml; charset=utf-8');
    return `<?xml version="1.0" encoding="UTF-8"?>
<urlset xmlns="http://www.sitemaps.org/schemas/sitemap/0.9"
        xmlns:xhtml="http://www.w3.org/1999/xhtml">
${urls.join('\n')}
</urlset>
`;
});
