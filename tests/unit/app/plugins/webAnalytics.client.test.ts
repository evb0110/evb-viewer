// @vitest-environment happy-dom

import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

const mocks = vi.hoisted(() => ({
    hasElectronAPI: vi.fn<() => boolean>(() => false),
    analyticsEnabled: false as boolean | number,
    analyticsEndpoint: 'https://stats.evb-viewer.com/api/send',
    analyticsWebsiteId: '92a7e187-d86e-40e7-822d-e0836c563297',
    afterEachHooks: [] as Array<(to: { path: string; fullPath?: string }, from: { path: string }) => void>,
    readyCallbacks: [] as Array<() => void>,
    currentFullPath: '/?token=secret#page=4',
}));

vi.mock('@app/utils/platform', () => ({ hasElectronAPI: mocks.hasElectronAPI }));

describe('webAnalytics.client plugin and trackWebEvent', () => {
    let fetchMock: ReturnType<typeof vi.fn>;

    beforeEach(() => {
        vi.resetModules();
        vi.clearAllMocks();
        mocks.hasElectronAPI.mockReturnValue(false);
        mocks.analyticsEnabled = false;
        mocks.analyticsEndpoint = 'https://stats.evb-viewer.com/api/send';
        mocks.analyticsWebsiteId = '92a7e187-d86e-40e7-822d-e0836c563297';
        mocks.afterEachHooks.length = 0;
        mocks.readyCallbacks.length = 0;
        mocks.currentFullPath = '/?token=secret#page=4';

        fetchMock = vi.fn(async () => ({ ok: true }));
        vi.stubGlobal('fetch', fetchMock);
        vi.stubGlobal('defineNuxtPlugin', (plugin: () => void) => plugin);
        vi.stubGlobal('useRuntimeConfig', () => ({
            public: {
                analyticsEnabled: mocks.analyticsEnabled,
                analyticsEndpoint: mocks.analyticsEndpoint,
                analyticsWebsiteId: mocks.analyticsWebsiteId,
            },
        }));
        vi.stubGlobal('useRouter', () => ({
            currentRoute: { value: { fullPath: mocks.currentFullPath } },
            afterEach: (hook: (to: { path: string; fullPath?: string }, from: { path: string }) => void) => {
                mocks.afterEachHooks.push(hook);
            },
        }));
        vi.stubGlobal('onNuxtReady', (cb: () => void) => {
            mocks.readyCallbacks.push(cb);
        });
    });

    afterEach(() => {
        vi.unstubAllGlobals();
    });

    it('sends Umami pageviews on ready and route changes with query strings and fragments stripped', async () => {
        mocks.analyticsEnabled = 1;

        const { default: plugin } = await import('@app/plugins/webAnalytics.client');
        plugin({} as never);
        expect(fetchMock).not.toHaveBeenCalled();

        for (const cb of mocks.readyCallbacks) {
            cb();
        }
        expect(fetchMock).toHaveBeenCalledTimes(1);
        const firstCall = fetchMock.mock.calls[0] as [string, RequestInit];
        expect(firstCall[0]).toBe('https://stats.evb-viewer.com/api/send');
        expect(JSON.parse(String(firstCall[1].body))).toMatchObject({
            type: 'event',
            payload: {
                website: '92a7e187-d86e-40e7-822d-e0836c563297',
                url: '/',
            },
        });

        // Same-path query change must not emit a duplicate pageview.
        mocks.afterEachHooks[0]?.({ path: '/', fullPath: '/?page=2' }, { path: '/' });
        expect(fetchMock).toHaveBeenCalledTimes(1);

        // Route change sends the stripped path.
        mocks.afterEachHooks[0]?.({ path: '/privacy', fullPath: '/privacy?lang=ru#top' }, { path: '/' });
        expect(fetchMock).toHaveBeenCalledTimes(2);
        const secondCall = fetchMock.mock.calls[1] as [string, RequestInit];
        expect(JSON.parse(String(secondCall[1].body))).toMatchObject({
            type: 'event',
            payload: {
                website: '92a7e187-d86e-40e7-822d-e0836c563297',
                url: '/privacy',
            },
        });
    });

    it('sends nothing when disabled or in Electron', async () => {
        const { default: plugin } = await import('@app/plugins/webAnalytics.client');
        const { trackWebEvent } = await import('@app/utils/trackWebEvent');

        mocks.analyticsEnabled = false;
        plugin({} as never);
        trackWebEvent('document_opened', { documentKind: 'pdf', openMethod: 'picker' });
        expect(fetchMock).not.toHaveBeenCalled();

        mocks.analyticsEnabled = 1;
        mocks.hasElectronAPI.mockReturnValue(true);
        plugin({} as never);
        trackWebEvent('document_opened', { documentKind: 'pdf', openMethod: 'picker' });
        expect(fetchMock).not.toHaveBeenCalled();
    });

    it('sends named custom events through trackWebEvent and omits null properties', async () => {
        mocks.analyticsEnabled = 1;

        const { trackWebEvent } = await import('@app/utils/trackWebEvent');
        trackWebEvent('browser_install_hint_interacted', {
            action: 'clicked',
            destinationHost: null,
        });

        expect(fetchMock).toHaveBeenCalledTimes(1);
        const call = fetchMock.mock.calls[0] as [string, RequestInit];
        expect(JSON.parse(String(call[1].body))).toMatchObject({
            type: 'event',
            payload: {
                website: '92a7e187-d86e-40e7-822d-e0836c563297',
                name: 'browser_install_hint_interacted',
                data: {
                    action: 'clicked',
                },
            },
        });
    });
});
