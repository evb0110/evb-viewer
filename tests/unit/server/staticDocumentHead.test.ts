import { describe, expect, it } from 'vitest';
import {
    buildStaticBootScriptTag,
    buildStaticRouteHeadTags,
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

    it('emits sessionStorage shim only for /electron and adds theme seeding for browser routes', () => {
        const electronScript = buildStaticBootScriptTag('/electron');
        const browserScript = buildStaticBootScriptTag('/');

        expect(electronScript).toContain('window.sessionStorage');
        expect(electronScript).not.toContain('evb-viewer:browser:settings');
        expect(browserScript).toContain('window.sessionStorage');
        expect(browserScript).toContain('evb-viewer:browser:settings');
        expect(browserScript).toContain('nuxt-color-mode');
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
