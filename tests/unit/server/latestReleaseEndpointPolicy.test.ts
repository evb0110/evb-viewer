import { resolve } from 'node:path';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

// H3 query and cookie helpers are stubbed for this in-process endpoint fixture.
const eventStub = {} as never;

const release = {
    tag_name: 'v2.0.0',
    name: 'EVB Viewer v2',
    published_at: '2026-08-19T00:00:00Z',
    html_url: 'https://github.com/evb0110/evb-viewer/releases/tag/v2.0.0',
    assets: [
        {
            id: 1,
            name: 'EVB-Viewer-2.0.0-x64.exe',
            browser_download_url: 'https://github.com/evb0110/evb-viewer/releases/download/v2.0.0/EVB-Viewer-2.0.0-x64.exe',
            size: 1_024,
            updated_at: '2026-08-19T00:00:00Z',
            content_type: 'application/octet-stream',
        },
        {
            id: 3,
            name: 'EVB-Viewer-2.0.0-arm64-setup.exe',
            browser_download_url: 'https://github.com/evb0110/evb-viewer/releases/download/v2.0.0/EVB-Viewer-2.0.0-arm64-setup.exe',
            size: 3_072,
            updated_at: '2026-08-19T00:00:00Z',
            content_type: 'application/octet-stream',
        },
    ],
};

async function channelHandler(config: Record<string, string> = {}) {
    vi.stubGlobal('defineEventHandler', (handler: unknown) => handler);
    vi.stubGlobal('useRuntimeConfig', () => ({
        releaseMirrorBaseUrl: 'https://mirror.example.test/releases',
        releaseNightlyMirrorBaseUrl: 'https://mirror.example.test/nightly/releases',
        ...config,
    }));
    vi.stubGlobal('setHeader', vi.fn());
    vi.stubGlobal('createError', (details: { statusCode: number; statusMessage: string }) =>
        Object.assign(new Error(details.statusMessage), details),
    );
    const { default: handler } = await import(resolve(process.cwd(), 'landing/server/api/releases/latest.get.ts'));
    return handler;
}

describe('latest release endpoint policy', () => {
    beforeEach(() => {
        vi.resetModules();
        vi.stubGlobal('getQuery', () => ({}));
    });

    afterEach(() => {
        vi.unstubAllEnvs();
        vi.unstubAllGlobals();
    });

    it.each(['preview', 'Nightly', '', ['stable', 'nightly'], ['nightly', 'nightly']].map((channel) => ({ channel })))(
        'rejects unsupported or repeated channel values before reading GitHub (%j)',
        async ({ channel }) => {
            const fetchGithub = vi.fn();
            vi.stubGlobal('getQuery', () => ({ channel }));
            vi.stubGlobal('$fetch', fetchGithub);
            const handler = await channelHandler();
            await expect(handler(eventStub)).rejects.toMatchObject({ statusCode: 400 });
            expect(fetchGithub).not.toHaveBeenCalled();
        },
    );

    it('selects by channel without mixing cached catalogs, cohort cookies or mirrors', async () => {
        const newest = 'v2.0.1-nightly.20261215.11';
        const withdrawn = 'v2.0.1-nightly.20261215.12';
        const nightly = (tag_name: string) => ({
            ...release,
            tag_name,
            prerelease: true,
            assets: release.assets.map((asset) => ({
                ...asset,
                name: asset.name.replace('2.0.0', tag_name.slice(1)),
                browser_download_url: asset.browser_download_url.replaceAll('2.0.0', tag_name.slice(1)),
            })),
        });
        const setCookie = vi.fn();
        const probe = vi.fn(async () => ({ ok: true }));
        let channel: string | undefined;
        vi.stubGlobal('getQuery', () => ({ channel }));
        vi.stubGlobal('setCookie', setCookie);
        vi.stubGlobal('getCookie', vi.fn());
        vi.stubGlobal('fetch', probe);
        vi.stubGlobal(
            '$fetch',
            vi.fn(async () => [
                nightly('v2.0.1-nightly.20261215.2'),
                release,
                nightly(withdrawn),
                nightly(newest),
                nightly('v2.0.2-nightly.20260229.1'),
                { ...nightly('v2.0.3-nightly.20261215.1'), draft: true },
                { ...nightly('v2.0.3-nightly.20261215.2'), published_at: null },
            ]),
        );
        const handler = await channelHandler({
            releaseCanaryPercent: '100',
            releaseCanaryTag: newest,
            releaseStableTags: release.tag_name,
            releaseWithdrawnTags: withdrawn,
        });
        channel = 'nightly';
        const response = await handler(eventStub);
        expect(response.release.tag).toBe(newest);
        expect(response.assets[0].mirrorDownloadUrl).toContain('https://mirror.example.test/nightly/releases/' + newest + '/');
        expect(setCookie).not.toHaveBeenCalled();
        channel = 'stable';
        const stable = await handler(eventStub);
        expect(stable.release.tag).toBe(release.tag_name);
        expect(stable.assets[0].mirrorDownloadUrl).toContain('https://mirror.example.test/releases/v2.0.0/');
        expect(setCookie).toHaveBeenCalledTimes(2);
        channel = undefined;
        expect((await handler(eventStub)).release.tag).toBe(release.tag_name);
        channel = 'nightly';
        expect((await handler(eventStub)).release.tag).toBe(newest);
    });

    it('reports unavailable instead of sending a stable release to a nightly client', async () => {
        vi.stubGlobal('getQuery', () => ({ channel: 'nightly' }));
        vi.stubGlobal(
            '$fetch',
            vi.fn(async () => [release]),
        );
        const handler = await channelHandler();
        await expect(handler(eventStub)).rejects.toMatchObject({ statusCode: 503 });
    });

    it('preserves the default stable endpoint if the first catalog page is filled by prereleases', async () => {
        const prereleases = Array.from({ length: 100 }, (_, i) => ({
            ...release,
            prerelease: true,
            tag_name: 'v2.0.' + (i + 1) + '-nightly.20261215.1',
        }));
        const fetchGithub = vi.fn().mockResolvedValueOnce(prereleases).mockResolvedValueOnce([release]);
        vi.stubGlobal('$fetch', fetchGithub);
        vi.stubGlobal('setCookie', vi.fn());
        vi.stubGlobal('getCookie', vi.fn());
        vi.stubGlobal(
            'fetch',
            vi.fn(async () => ({ ok: false })),
        );
        const handler = await channelHandler();
        expect((await handler(eventStub)).release.tag).toBe(release.tag_name);
        expect(fetchGithub).toHaveBeenCalledTimes(2);
        expect(fetchGithub.mock.calls[1]?.[1].query).toMatchObject({ page: 2, per_page: 100 });
    });

    it('sets a private response and an opaque cohort cookie without freezing a device recommendation', async () => {
        vi.stubEnv('NODE_ENV', 'production');
        const setHeader = vi.fn();
        const setCookie = vi.fn();
        const fetch = vi.fn(async () => [release]);
        // The mirror holds the x64 installer but not the ARM64 one yet, as
        // after a partly repaired transfer, so only the x64 link is offered.
        const probedMirrorUrls: string[] = [];
        const mirrorProbe = vi.fn(async (url: string) => {
            probedMirrorUrls.push(url);
            return { ok: url.endsWith('/EVB-Viewer-2.0.0-x64.exe') };
        });
        vi.stubGlobal('fetch', mirrorProbe);
        vi.stubGlobal('defineEventHandler', (handler: unknown) => handler);
        vi.stubGlobal('useRuntimeConfig', () => ({
            githubApiBase: 'https://api.github.com',
            githubOwner: 'evb0110',
            githubRepo: 'evb-viewer',
            githubToken: '',
            releaseMirrorBaseUrl: 'https://mirror.example.test/releases',
            releaseStableTags: '',
            releaseWithdrawnTags: '',
            releaseCanaryTag: '',
            releaseCanaryPercent: '0',
        }));
        vi.stubGlobal('setHeader', setHeader);
        vi.stubGlobal(
            'getCookie',
            vi.fn(() => undefined),
        );
        vi.stubGlobal('setCookie', setCookie);
        vi.stubGlobal('$fetch', fetch);
        vi.stubGlobal('createError', (details: { statusMessage: string }) => new Error(details.statusMessage));
        const endpointPath = resolve(process.cwd(), 'landing/server/api/releases/latest.get.ts');
        const { default: handler } = await import(endpointPath);

        const response = await handler(eventStub);

        expect(setHeader).toHaveBeenCalledWith({}, 'cache-control', 'private, no-store, max-age=0');
        expect(setCookie).toHaveBeenCalledWith(
            {},
            'evb_release_cohort',
            expect.stringMatching(/^[a-f\d-]{36}$/u),
            expect.objectContaining({
                httpOnly: true,
                maxAge: 7_776_000,
                path: '/',
                sameSite: 'lax',
                secure: true,
            }),
        );
        expect(setCookie).toHaveBeenCalledWith(
            {},
            'evb_release_cohort',
            '',
            expect.objectContaining({
                httpOnly: true,
                maxAge: 0,
                path: '/api/releases/latest',
                sameSite: 'lax',
                secure: true,
            }),
        );
        expect(response.recommendation).toEqual({
            platform: 'unknown',
            arch: 'unknown',
            assetId: null,
        });
        const responseAssets = response.assets as Array<{
            name: string;
            mirrorDownloadUrl?: string;
        }>;
        expect(responseAssets.find((asset: { name: string }) => asset.name.endsWith('x64.exe'))?.mirrorDownloadUrl).toBe(
            'https://mirror.example.test/releases/v2.0.0/EVB-Viewer-2.0.0-x64.exe',
        );
        expect(responseAssets.find((asset: { name: string }) => asset.name.endsWith('arm64-setup.exe'))?.mirrorDownloadUrl).toBeUndefined();
        expect(fetch).toHaveBeenCalledTimes(1);
        expect(probedMirrorUrls).toEqual([
            'https://mirror.example.test/releases/v2.0.0/EVB-Viewer-2.0.0-x64.exe',
            'https://mirror.example.test/releases/v2.0.0/EVB-Viewer-2.0.0-arm64-setup.exe',
        ]);
    });

    it.each([true, false])('keeps the mirrored APK available when SHA256SUMS availability is %s', async (available) => {
        const apk = 'EVB-Viewer-2.0.0-android-arm64.apk';
        const digest = 'a'.repeat(64);
        const manifestUrl = 'https://example.test/SHA256SUMS';
        const assets = [
            ...release.assets,
            ...[apk, 'SHA256SUMS'].map((name, index) => ({
                ...release.assets[0],
                id: index + 4,
                name,
                browser_download_url: 'https://example.test/' + name,
            })),
        ];
        const probe = vi.fn(async (url: string) => {
            if (url !== manifestUrl) {
                return new Response(null, { status: 200 });
            }
            if (!available) {
                throw new DOMException('deadline', 'TimeoutError');
            }
            return new Response(digest + '  ' + apk + '\n' + digest + '  EVB-Viewer-2.0.0-x64.exe\n');
        });
        vi.stubGlobal('defineEventHandler', (handler: unknown) => handler);
        vi.stubGlobal('useRuntimeConfig', () => ({ releaseMirrorBaseUrl: 'https://mirror.example.test/releases' }));
        vi.stubGlobal('setHeader', vi.fn());
        vi.stubGlobal('getCookie', vi.fn());
        vi.stubGlobal('setCookie', vi.fn());
        vi.stubGlobal(
            '$fetch',
            vi.fn(async () => [{ ...release, assets }]),
        );
        vi.stubGlobal('fetch', probe);
        const { default: handler } = await import(resolve(process.cwd(), 'landing/server/api/releases/latest.get.ts'));
        const response = await handler(eventStub);
        const android = response.assets.find((asset: { name: string }) => asset.name === apk);
        expect(android).toMatchObject({
            platform: 'android',
            arch: 'arm64',
            downloadUrl: 'https://example.test/' + apk,
            mirrorDownloadUrl: 'https://mirror.example.test/releases/v2.0.0/' + apk,
        });
        expect(android.sha256).toEqual(available ? digest : undefined);
        expect(response.assets[0]).not.toHaveProperty('sha256');
        await handler(eventStub);
        expect(probe.mock.calls.filter(([url]) => url === manifestUrl)).toHaveLength(1);
    });

    it('omits the mirror link instead of failing when the mirror cannot answer', async () => {
        const consoleWarn = vi.spyOn(console, 'warn').mockImplementation(() => undefined);
        const fetch = vi.fn(async () => [release]);
        const mirrorProbe = vi.fn().mockRejectedValue(new Error('TimeoutError'));
        vi.stubGlobal('defineEventHandler', (handler: unknown) => handler);
        vi.stubGlobal('useRuntimeConfig', () => ({
            githubApiBase: 'https://api.github.com',
            githubOwner: 'evb0110',
            githubRepo: 'evb-viewer',
            githubToken: '',
            releaseMirrorBaseUrl: 'https://mirror.example.test/releases',
            releaseStableTags: '',
            releaseWithdrawnTags: '',
            releaseCanaryTag: '',
            releaseCanaryPercent: '0',
        }));
        vi.stubGlobal('setHeader', vi.fn());
        vi.stubGlobal(
            'getCookie',
            vi.fn(() => undefined),
        );
        vi.stubGlobal('setCookie', vi.fn());
        vi.stubGlobal('$fetch', fetch);
        vi.stubGlobal('fetch', mirrorProbe);
        vi.stubGlobal('createError', (details: { statusMessage: string }) => new Error(details.statusMessage));

        try {
            const endpointPath = resolve(process.cwd(), 'landing/server/api/releases/latest.get.ts');
            const { default: handler } = await import(endpointPath);

            const response = await handler(eventStub);

            const responseAssets = response.assets as Array<{
                name: string;
                downloadUrl: string;
                mirrorDownloadUrl?: string;
            }>;
            expect(responseAssets.find((asset) => asset.name.endsWith('x64.exe'))?.mirrorDownloadUrl).toBeUndefined();
            expect(responseAssets.find((asset) => asset.name.endsWith('arm64-setup.exe'))?.mirrorDownloadUrl).toBeUndefined();
            expect(responseAssets.find((asset) => asset.name.endsWith('x64.exe'))?.downloadUrl).toBe(
                'https://github.com/evb0110/evb-viewer/releases/download/v2.0.0/EVB-Viewer-2.0.0-x64.exe',
            );
            expect(consoleWarn).toHaveBeenCalledWith(
                'Unable to probe the release mirror',
                expect.objectContaining({ outcome: 'mirror-link-omitted' }),
            );
        } finally {
            consoleWarn.mockRestore();
        }
    });

    it('bounds GitHub fetch attempts and mirror probes via AbortSignal.any so a retry fits inside the server budget', async () => {
        const timeoutSpy = vi.spyOn(AbortSignal, 'timeout');
        const anySpy = vi.spyOn(AbortSignal, 'any');
        const fetch = vi
            .fn()
            .mockRejectedValueOnce(Object.assign(new Error('GitHub request timed out'), { name: 'TimeoutError' }))
            .mockResolvedValueOnce([release]);
        const mirrorProbe = vi.fn(async () => ({ ok: true }));
        vi.stubGlobal('defineEventHandler', (handler: unknown) => handler);
        vi.stubGlobal('useRuntimeConfig', () => ({
            githubApiBase: 'https://api.github.com',
            githubOwner: 'evb0110',
            githubRepo: 'evb-viewer',
            githubToken: '',
            releaseMirrorBaseUrl: 'https://mirror.example.test/releases',
            releaseStableTags: '',
            releaseWithdrawnTags: '',
            releaseCanaryTag: '',
            releaseCanaryPercent: '0',
        }));
        vi.stubGlobal('setHeader', vi.fn());
        vi.stubGlobal(
            'getCookie',
            vi.fn(() => undefined),
        );
        vi.stubGlobal('setCookie', vi.fn());
        vi.stubGlobal('$fetch', fetch);
        vi.stubGlobal('fetch', mirrorProbe);
        vi.stubGlobal('createError', (details: { statusMessage: string }) => new Error(details.statusMessage));

        try {
            const endpointPath = resolve(process.cwd(), 'landing/server/api/releases/latest.get.ts');
            const { default: handler } = await import(endpointPath);

            const response = await handler(eventStub);

            expect(response.release.tag).toBe('v2.0.0');
            expect(fetch).toHaveBeenCalledTimes(2);
            for (const call of fetch.mock.calls) {
                expect(call[0]).toBe('https://api.github.com/repos/evb0110/evb-viewer/releases');
                expect(call[1]).toEqual(expect.objectContaining({ signal: expect.any(AbortSignal) }));
                expect(call[1]).not.toHaveProperty('timeout');
            }
            expect(anySpy).toHaveBeenCalledTimes(2);
            expect(timeoutSpy).toHaveBeenCalledWith(3_200);
            expect(timeoutSpy).toHaveBeenCalledWith(1_200);
        } finally {
            anySpy.mockRestore();
            timeoutSpy.mockRestore();
        }
    });
});
