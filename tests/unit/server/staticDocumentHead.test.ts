import { describe, expect, it } from 'vitest';
import {
    buildStaticBootScriptTag,
    buildStaticRouteHeadTags,
    markEntryModuleScriptTagRenderBlocking,
    normalizeStaticDocumentPathname,
    stripElectronPrefetchLinks,
} from '@server/utils/staticDocumentHead';

describe('staticDocumentHead', () => {
    it('normalizes query strings, index.html suffixes, and trailing slashes', () => {
        expect(normalizeStaticDocumentPathname('/?foo=1')).toBe('/');
        expect(normalizeStaticDocumentPathname('/index.html')).toBe('/');
        expect(normalizeStaticDocumentPathname('/privacy/index.html')).toBe('/privacy');
        expect(normalizeStaticDocumentPathname('/electron/')).toBe('/electron');
    });

    it('shims sessionStorage everywhere and paints the saved theme on browser routes', () => {
        const electronScript = buildStaticBootScriptTag('/electron');
        const browserScript = buildStaticBootScriptTag('/');

        expect(electronScript).toContain('window.sessionStorage');
        expect(electronScript).not.toContain('evb-viewer:browser:settings');
        expect(electronScript).not.toContain('data-shell-layout');
        expect(electronScript).toContain('classList.add("light")');
        expect(browserScript).toContain('window.sessionStorage');
        expect(browserScript).toContain('evb-viewer:browser:settings');
        expect(browserScript).toContain('nuxt-color-mode');
        expect(browserScript).toContain('document.documentElement.classList.add(t||"light")');
        expect(browserScript).toContain("setAttribute('data-shell-layout','compact')");
        expect(browserScript).toContain('(max-width: 640px), (pointer: coarse) and (max-height: 500px)');
    });

    it('emits full OpenGraph, Twitter, canonical, and JSON-LD tags on / for standalone web builds', () => {
        const tags = buildStaticRouteHeadTags({
            pathname: '/',
            siteUrl: 'https://web.evb-viewer.com/',
            landingUrl: 'https://evb-viewer.com',
            standaloneWebAppEnabled: true,
        });
        const joined = tags.join('\n');

        expect(joined).toContain('<title>EVB Viewer Web</title>');
        expect(joined).toContain('property="og:title" content="EVB Viewer Web"');
        expect(joined).toContain('property="og:image" content="https://web.evb-viewer.com/evb-viewer-seo.png"');
        expect(joined).toContain('rel="canonical" href="https://web.evb-viewer.com/"');
        expect(joined.match(/application\/ld\+json/gu)).toHaveLength(3);
    });

    it('omits public web SEO tags on / for client shell builds', () => {
        expect(
            buildStaticRouteHeadTags({
                pathname: '/',
                siteUrl: 'https://web.evb-viewer.com/',
                standaloneWebAppEnabled: false,
            }),
        ).toEqual([]);
    });

    it('canonicalizes /privacy to landing and marks /electron and /about noindex', () => {
        const privacyTags = buildStaticRouteHeadTags({
            pathname: '/privacy',
            siteUrl: 'https://web.evb-viewer.com/',
            landingUrl: 'https://evb-viewer.com',
            standaloneWebAppEnabled: true,
        }).join('\n');
        const aboutTags = buildStaticRouteHeadTags({
            pathname: '/about',
            siteUrl: 'https://web.evb-viewer.com/',
            standaloneWebAppEnabled: true,
        }).join('\n');
        const electronTags = buildStaticRouteHeadTags({
            pathname: '/electron',
            siteUrl: 'https://web.evb-viewer.com/',
            standaloneWebAppEnabled: true,
        }).join('\n');

        expect(privacyTags).toContain('<link rel="canonical" href="https://evb-viewer.com/privacy">');
        expect(aboutTags).toContain('content="noindex, nofollow"');
        expect(electronTags).toContain('content="noindex, nofollow"');
    });

    it('marks external entry module scripts render-blocking without touching inline scripts or import maps', () => {
        const headFragment = [
            '<script type="importmap">{"imports":{"#entry":"/_nuxt/entry.js"}}</script>',
            '<script>window.__boot=1;</script>',
            '<script type="module" src="/_nuxt/entry.js" crossorigin></script>',
            '<script type="application/ld+json">{"@type":"WebSite"}</script>',
        ].join('');

        const rewritten = markEntryModuleScriptTagRenderBlocking(headFragment);

        expect(rewritten).toContain('<script blocking="render" type="module" src="/_nuxt/entry.js" crossorigin></script>');
        expect(rewritten).toContain('<script type="importmap">{"imports":{"#entry":"/_nuxt/entry.js"}}</script>');
        expect(rewritten).toContain('<script>window.__boot=1;</script>');
        expect(rewritten).toContain('<script type="application/ld+json">{"@type":"WebSite"}</script>');
        expect(markEntryModuleScriptTagRenderBlocking(rewritten)).toBe(rewritten);
    });

    it('strips prefetch links on /electron while preserving modulepreload, preload, and web routes', () => {
        const headFragments = [
            '<link rel="stylesheet" href="/_nuxt/entry.css">' +
                '<link rel="preload" as="font" href="/fonts/noto.woff2">' +
                '<link rel="modulepreload" as="script" href="/_nuxt/entry.js">' +
                '<link rel="prefetch" as="script" href="/_nuxt/browserPageOps.worker-123.js">' +
                '<link rel="prefetch" as="style" href="/_nuxt/error-404.css">',
            '<link rel="prefetch" href="/_nuxt/browserPlatformApi.js">',
        ];

        const electronHead = stripElectronPrefetchLinks(headFragments, '/electron/index.html');
        expect(electronHead).toEqual([
            '<link rel="stylesheet" href="/_nuxt/entry.css">' +
                '<link rel="preload" as="font" href="/fonts/noto.woff2">' +
                '<link rel="modulepreload" as="script" href="/_nuxt/entry.js">',
        ]);

        const webHead = stripElectronPrefetchLinks(headFragments, '/');
        expect(webHead).toEqual(headFragments);
    });
});
