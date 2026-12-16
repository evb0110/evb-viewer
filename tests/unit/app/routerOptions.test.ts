// @vitest-environment happy-dom

import { afterEach, describe, expect, it, vi } from 'vitest';
import { createRouter } from 'vue-router';

vi.mock('@app/pages/index.vue', () => ({ default: { name: 'MockIndexPage', template: '<div />' } }));
vi.mock('@app/pages/electron.vue', () => ({ default: { name: 'MockElectronPage', template: '<div />' } }));

import ElectronPage from '@app/pages/electron.vue';
import IndexPage from '@app/pages/index.vue';
import { resolveAppRouterOptions } from '@app/router.options';

const LAZY_INDEX_COMPONENT = () => Promise.resolve({ template: '<div />' });
const LAZY_ELECTRON_COMPONENT = () => Promise.resolve({ template: '<div />' });
const LAZY_ABOUT_COMPONENT = () => Promise.resolve({ template: '<div />' });
const LAZY_PRIVACY_COMPONENT = () => Promise.resolve({ template: '<div />' });

const TEST_ROUTES = [
    {
        name: 'index',
        path: '/',
        component: LAZY_INDEX_COMPONENT,
    },
    {
        name: 'electron',
        path: '/electron',
        component: LAZY_ELECTRON_COMPONENT,
    },
    {
        name: 'about',
        path: '/about',
        component: LAZY_ABOUT_COMPONENT,
    },
    {
        name: 'privacy',
        path: '/privacy',
        component: LAZY_PRIVACY_COMPONENT,
    },
];

function setHappyDomUrl(url: string) {
    const happyDom = (window as Window & { happyDOM?: { setURL: (nextUrl: string) => void } }).happyDOM;
    if (!happyDom) {
        throw new Error('Expected happy-dom window.happyDOM');
    }
    happyDom.setURL(url);
}

async function createExtensionRouter(url: string, initialState: Record<string, unknown> | null = null) {
    setHappyDomUrl(url);
    history.replaceState(initialState, '', url);
    const options = resolveAppRouterOptions();
    expect(typeof options.history).toBe('function');
    expect(typeof options.routes).toBe('function');
    const routerHistory = options.history?.('/');
    if (!routerHistory) {
        throw new Error('Expected browser-backed extension history on Chrome extension page');
    }
    const router = createRouter({
        history: routerHistory,
        routes: await options.routes!(TEST_ROUTES),
    });
    await router.push(routerHistory.location);
    await router.isReady();
    return {
        router,
        routerHistory,
    };
}

describe('resolveAppRouterOptions', () => {
    afterEach(() => {
        vi.unstubAllGlobals();
        setHappyDomUrl('about:blank');
    });

    it('keeps default Nuxt router history outside the Chrome extension while eagerly binding workspace routes', async () => {
        setHappyDomUrl('https://web.evb-viewer.com/');
        const options = resolveAppRouterOptions();
        expect(options.history).toBeUndefined();
        expect(typeof options.routes).toBe('function');

        const resolvedRoutes = await options.routes!(TEST_ROUTES);
        expect(resolvedRoutes.find((route) => route.path === '/')?.component).toBe(IndexPage);
        expect(resolvedRoutes.find((route) => route.path === '/electron')?.component).toBe(ElectronPage);
        expect(resolvedRoutes.find((route) => route.path === '/about')?.component).toBe(LAZY_ABOUT_COMPONENT);
        expect(resolvedRoutes.find((route) => route.path === '/privacy')?.component).toBe(LAZY_PRIVACY_COMPONENT);
    });

    it('uses browser-backed history with hash-free viewer URLs, index.html#/ secondary links, preserved query/state, and working Back', async () => {
        const launchQuery = '?file=https://math.phys.msu.ru/data/28/Lecture_1.pdf?token=abc%23page=7';
        const extensionUrl = `chrome-extension://emheppcmboellngecbpoclbkhoonkaem/index.html${launchQuery}`;
        const { router, routerHistory } = await createExtensionRouter(extensionUrl, { evbExtensionDocument: 'doc:launch-1' });

        try {
            // Simulate Nuxt's initial router.replace on /index.html?file=...
            await router.replace(`/index.html${launchQuery}`);
            expect(router.currentRoute.value.path).toBe('/');
            expect(location.href).toBe(extensionUrl);
            expect(location.hash).toBe('');
            expect(location.search).toBe(launchQuery);
            expect((history.state as Record<string, unknown>)?.evbExtensionDocument).toBe('doc:launch-1');

            // Ctrl-click / new-tab href targets index.html#/privacy and index.html#/about (not excluded /privacy).
            expect(router.resolve('/privacy').href).toBe('/index.html#/privacy');
            expect(router.resolve('/about').href).toBe('/index.html#/about');
            expect(router.resolve('/').href).toBe('/index.html');

            // Normal navigation pushes a real browser history entry so Chrome Back can return.
            const viewerState = history.state;
            await router.push('/privacy');
            expect(router.currentRoute.value.path).toBe('/privacy');
            expect(location.pathname).toBe('/index.html');
            expect(location.search).toBe(launchQuery);
            expect(location.hash).toBe('#/privacy');

            // Simulate Chrome Back returning to the viewer's browser history entry.
            history.replaceState(viewerState, '', extensionUrl);
            window.dispatchEvent(new PopStateEvent('popstate', { state: viewerState }));
            await vi.waitFor(() => {
                expect(router.currentRoute.value.path).toBe('/');
            });
            expect(location.href).toBe(extensionUrl);
            expect(location.hash).toBe('');
            expect((history.state as Record<string, unknown>)?.evbExtensionDocument).toBe('doc:launch-1');

            // Navigating to /about and returning via <NuxtLink to="/"> keeps viewer hash-free with launch query.
            await router.push('/about');
            expect(router.currentRoute.value.path).toBe('/about');
            expect(location.hash).toBe('#/about');
            expect(location.search).toBe(launchQuery);

            await router.push('/');
            expect(router.currentRoute.value.path).toBe('/');
            expect(location.href).toBe(extensionUrl);
            expect(location.hash).toBe('');
            // Preserves evbExtensionDocument even after About -> Back to Viewer push.
            expect((history.state as Record<string, unknown>)?.evbExtensionDocument).toBe('doc:launch-1');
        } finally {
            routerHistory.destroy();
        }
    });
});
