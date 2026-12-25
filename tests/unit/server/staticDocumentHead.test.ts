import { describe, expect, it } from 'vitest';
import {
    buildStaticBootScriptTag,
    buildStaticRouteHeadTags,
    markEntryModuleScriptTagRenderBlocking,
    normalizeStaticDocumentPathname,
} from '@server/utils/staticDocumentHead';

describe('staticDocumentHead', () => {
    it('normalizes query strings, index.html suffixes, and trailing slashes', () => {
        expect(normalizeStaticDocumentPathname('/?foo=1')).toBe('/');
        expect(normalizeStaticDocumentPathname('/index.html')).toBe('/');
        expect(normalizeStaticDocumentPathname('/privacy/index.html')).toBe('/privacy');
        expect(normalizeStaticDocumentPathname('/about/')).toBe('/about');
    });

    it('shims sessionStorage and paints the saved theme and compact layout', () => {
        const browserScript = buildStaticBootScriptTag();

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

    it('canonicalizes /privacy to landing and marks /about noindex', () => {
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

        expect(privacyTags).toContain('<link rel="canonical" href="https://evb-viewer.com/privacy">');
        expect(aboutTags).toContain('content="noindex, nofollow"');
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
});
