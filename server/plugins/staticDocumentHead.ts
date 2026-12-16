import { resolveSiteUrl } from '@server/utils/normalizeSiteUrl';
import { buildStaticBootScriptTag, buildStaticRouteHeadTags, stripElectronPrefetchLinks } from '@server/utils/staticDocumentHead';

export default defineNitroPlugin((nitroApp) => {
    nitroApp.hooks.hook('render:html', (html, { event }) => {
        const runtimeConfig = useRuntimeConfig(event);
        const pathname = event.path || '/';
        const standaloneWebAppEnabled = runtimeConfig.public.standaloneWebAppEnabled === true;
        const landingUrl = typeof runtimeConfig.public.landingUrl === 'string' ? runtimeConfig.public.landingUrl : undefined;
        const siteUrl = resolveSiteUrl(event);

        const strippedHead = stripElectronPrefetchLinks(html.head, pathname);
        html.head.splice(0, html.head.length, ...strippedHead);

        // Prepend the boot script before @nuxtjs/color-mode's inline script so
        // sessionStorage is shimmed and seeded from localStorage before first paint.
        html.head.unshift(buildStaticBootScriptTag(pathname));

        const routeHeadTags = buildStaticRouteHeadTags({
            pathname,
            siteUrl,
            landingUrl,
            standaloneWebAppEnabled,
        });
        if (routeHeadTags.length > 0) {
            html.head.push(...routeHeadTags);
        }
    });
});
