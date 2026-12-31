import { createHash } from 'node:crypto';
import { resolve } from 'node:path';
import {
    DEFAULT_NIGHTLY_UPDATES_MIRROR_METADATA_URL,
    DEFAULT_NIGHTLY_UPDATES_MIRROR_RELEASE_BASE_URL,
} from '@contracts/updateMirrorDefaults.mjs';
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

const nightlyPointer = 'https://mirror.example.test/nightly/channels/nightly.json';
const activeTag = 'v2.0.1-nightly.20261215.2';
const newerTag = 'v2.0.1-nightly.20261215.3';

const producerArchive = 'release-shared-build.tar';

function nightlyAssetNames(tag: string) {
    const prefix = 'EVB-Viewer-' + tag.slice(1);
    return [
        prefix + '-arm64.dmg',
        prefix + '-arm64.dmg.blockmap',
        prefix + '-arm64.zip',
        prefix + '-x64-setup.exe',
        prefix + '-arm64-setup.exe',
        prefix + '-x64-setup.exe.blockmap',
        prefix + '-arm64-setup.exe.blockmap',
        prefix + '-amd64.deb',
        prefix + '-arm64.deb',
        prefix + '-win-x64-provenance.json',
        prefix + '-win-arm64-provenance.json',
        'latest-mac.yml',
        'latest-win-x64.yml',
        'latest-win-arm64.yml',
        prefix + '-android-arm64.apk',
        prefix + '-android-web-manifest.json',
        prefix + '-android-web-manifest.json.sig',
        prefix + '-android-web.zip',
        prefix + '-android-arm64-provenance.json',
        producerArchive,
    ];
}

function checksumFixture(tag: string) {
    return (
        nightlyAssetNames(tag)
            .map(
                (name) =>
                    createHash('sha256')
                        .update(tag + name)
                        .digest('hex') +
                    '  ' +
                    name,
            )
            .join('\n') + '\n'
    );
}

function nightlyRelease(tag: string) {
    return {
        ...release,
        tag_name: tag,
        draft: false,
        prerelease: true,
        assets: [...nightlyAssetNames(tag), 'SHA256SUMS'].map((name, i) => {
            const bytes = name === 'SHA256SUMS' ? checksumFixture(tag) : tag + name;
            return {
                ...release.assets[0]!,
                id: 10 + i,
                size: Buffer.byteLength(bytes),
                name,
                browser_download_url: 'https://github.com/evb0110/evb-viewer/releases/download/' + tag + '/' + name,
                digest: 'sha256:' + createHash('sha256').update(bytes).digest('hex'),
            };
        }),
    };
}

function pointerFor(tag: string) {
    return {
        schemaVersion: 1,
        release: { tag },
        assets: nightlyRelease(tag)
            .assets.filter(({ name }) => name !== producerArchive)
            .map(({ name, size, digest }) => ({ name, size, sha256: digest.slice(7) })),
    };
}

function mirrorFixture(url: string, tag: string) {
    if (url === nightlyPointer) {
        return Response.json(pointerFor(tag));
    }
    if (url.endsWith('/' + tag + '/SHA256SUMS')) {
        return new Response(checksumFixture(tag));
    }
    return new Response(null, { status: 200 });
}

async function channelHandler(config: Record<string, string> = {}, setHeader = vi.fn()) {
    vi.stubGlobal('defineEventHandler', (handler: unknown) => handler);
    vi.stubGlobal('useRuntimeConfig', () => ({
        releaseMirrorBaseUrl: 'https://mirror.example.test/releases',
        releaseNightlyMirrorBaseUrl: 'https://mirror.example.test/nightly/releases',
        ...config,
    }));
    vi.stubGlobal('setHeader', setHeader);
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

    it('serves only the live activated tag without changing Stable caches or cohort cookies', async () => {
        let active = activeTag;
        let channel: string | undefined = 'nightly';
        const setCookie = vi.fn();
        const probe = vi.fn(async (url: string) => mirrorFixture(url, active));
        const github = vi.fn(async (url: string) => {
            if (url.endsWith('/releases')) {
                // The newer public prerelease is visible on GitHub but may not
                // displace the exact tag in the live activation pointer.
                return [nightlyRelease(newerTag), release, nightlyRelease(activeTag)];
            }
            if (url.endsWith('/releases/tags/' + active)) {
                return nightlyRelease(active);
            }
            throw new Error('Unexpected GitHub path: ' + url);
        });
        vi.stubGlobal('getQuery', () => ({ channel }));
        vi.stubGlobal('setCookie', setCookie);
        vi.stubGlobal('getCookie', vi.fn());
        vi.stubGlobal('fetch', probe);
        vi.stubGlobal('$fetch', github);
        const handler = await channelHandler({
            releaseCanaryPercent: '100',
            releaseCanaryTag: newerTag,
            releaseStableTags: release.tag_name,
        });
        const response = await handler(eventStub);
        expect(response.release.tag).toBe(activeTag);
        expect(response.assets[0]?.mirrorDownloadUrl).toContain('https://mirror.example.test/nightly/releases/' + activeTag + '/');
        const installers: Array<{ platform: string; name: string; sha256?: string }> = response.assets;
        expect(installers.find((asset) => asset.platform === 'android')?.sha256).toBe(
            pointerFor(activeTag).assets.find(({ name }) => name.endsWith('.apk'))?.sha256,
        );
        const names = installers.map(({ name }) => name);
        expect(names).toEqual(
            expect.arrayContaining([
                'EVB-Viewer-' + activeTag.slice(1) + '-arm64.dmg',
                'EVB-Viewer-' + activeTag.slice(1) + '-x64-setup.exe',
            ]),
        );
        expect(names).not.toContain(producerArchive);
        expect(setCookie).not.toHaveBeenCalled();
        expect(github.mock.calls.map(([url]) => url)).toEqual([
            'https://api.github.com/repos/evb0110/evb-viewer/releases/tags/' + activeTag,
        ]);
        expect(probe).toHaveBeenCalledWith(nightlyPointer, expect.objectContaining({ cache: 'no-store', redirect: 'error' }));
        channel = 'stable';
        const stable = await handler(eventStub);
        expect(stable.release.tag).toBe(release.tag_name);
        expect(stable.assets[0]?.mirrorDownloadUrl).toContain('https://mirror.example.test/releases/v2.0.0/');
        expect(setCookie).toHaveBeenCalledTimes(2);
        channel = undefined;
        expect((await handler(eventStub)).release.tag).toBe(release.tag_name);
        channel = 'nightly';
        active = newerTag;
        expect((await handler(eventStub)).release.tag).toBe(newerTag);
    });

    it('reads the Nightly pointer and checksums through the mirror’s signed object redirects', async () => {
        const timeoutSpy = vi.spyOn(AbortSignal, 'timeout');
        const base = DEFAULT_NIGHTLY_UPDATES_MIRROR_RELEASE_BASE_URL;
        const storage = 'https://mss-backend.storage.yandexcloud.net/evb-viewer/nightly/';
        const pointer = storage + 'channels/nightly.json?signature=pointer';
        const checksum = storage + 'releases/' + activeTag + '/SHA256SUMS?signature=checksum';
        const probe = vi.fn(async (url: string, options: RequestInit) => {
            if (options.method === 'HEAD') {
                return new Response(null);
            }
            if (url === DEFAULT_NIGHTLY_UPDATES_MIRROR_METADATA_URL || url === base + '/' + activeTag + '/SHA256SUMS') {
                return Response.redirect(url === DEFAULT_NIGHTLY_UPDATES_MIRROR_METADATA_URL ? pointer : checksum, 307);
            }
            return url === pointer ? Response.json(pointerFor(activeTag)) : new Response(checksumFixture(activeTag));
        });
        vi.stubGlobal('getQuery', () => ({ channel: 'nightly' }));
        vi.stubGlobal('fetch', probe);
        vi.stubGlobal('$fetch', async () => nightlyRelease(activeTag));
        try {
            const handler = await channelHandler({ releaseNightlyMirrorBaseUrl: base });
            const response = await handler(eventStub);
            expect(response.release.tag).toBe(activeTag);
            expect(response.assets[0]?.mirrorDownloadUrl).toContain(base + '/' + activeTag + '/');
            for (const target of [pointer, checksum]) {
                expect(probe).toHaveBeenCalledWith(target, expect.objectContaining({ cache: 'no-store', redirect: 'error' }));
            }
            // Nightly pointer + GitHub tag + SHA256SUMS witness each use the 3.2 s budget; HEAD mirror probes keep 1.2 s.
            expect(timeoutSpy.mock.calls.filter(([ms]) => ms === 3_200)).toHaveLength(3);
            expect(timeoutSpy).toHaveBeenCalledWith(1_200);
        } finally {
            timeoutSpy.mockRestore();
        }
    });

    it.each([
        'https://other.example/evb-viewer/nightly/channels/nightly.json?signature=x',
        'https://mss-backend.storage.yandexcloud.net/evb-viewer/channels/stable.json?signature=x',
    ])('rejects a Nightly mirror redirect outside the requested object at %s', async (location) => {
        const probe = vi.fn(async () => Response.redirect(location, 307));
        vi.stubGlobal('getQuery', () => ({ channel: 'nightly' }));
        vi.stubGlobal('fetch', probe);
        const handler = await channelHandler({ releaseNightlyMirrorBaseUrl: DEFAULT_NIGHTLY_UPDATES_MIRROR_RELEASE_BASE_URL });
        await expect(handler(eventStub)).rejects.toMatchObject({ statusCode: 503 });
        expect(probe).toHaveBeenCalledTimes(1);
    });

    it('does not surface a published prerelease when no Nightly has activated', async () => {
        vi.stubGlobal('getQuery', () => ({ channel: 'nightly' }));
        const github = vi.fn(async () => [nightlyRelease(newerTag)]);
        vi.stubGlobal('$fetch', github);
        vi.stubGlobal(
            'fetch',
            vi.fn(async () => new Response(null, { status: 404 })),
        );
        const handler = await channelHandler();
        await expect(handler(eventStub)).rejects.toMatchObject({ statusCode: 503 });
        expect(github).not.toHaveBeenCalled();
    });

    it.each([
        { name: 'stable response', mutate: () => pointerFor(release.tag_name) },
        { name: 'slot greater than nine', mutate: () => pointerFor('v2.0.1-nightly.20261215.10') },
        { name: 'impossible date', mutate: () => pointerFor('v2.0.1-nightly.20260230.2') },
        { name: 'out-of-range Android version', mutate: () => pointerFor('v25.0.1-nightly.20261215.2') },
        { name: 'unhashed asset', mutate: () => ({ ...pointerFor(activeTag), assets: [{ name: 'SHA256SUMS', size: 16 }] }) },
        {
            name: 'duplicate asset',
            mutate: () => ({ ...pointerFor(activeTag), assets: [...pointerFor(activeTag).assets, pointerFor(activeTag).assets[0]] }),
        },
        {
            name: 'missing installer',
            mutate: () => ({ ...pointerFor(activeTag), assets: pointerFor(activeTag).assets.filter(({ name }) => !name.endsWith('.apk')) }),
        },
        {
            name: 'GitHub-only archive in mirror namespace',
            mutate: () => ({
                ...pointerFor(activeTag),
                assets: [...pointerFor(activeTag).assets, { name: producerArchive, size: 10, sha256: 'b'.repeat(64) }],
            }),
        },
    ])('rejects a malformed activation pointer ($name)', async ({ mutate }) => {
        vi.stubGlobal('getQuery', () => ({ channel: 'nightly' }));
        const github = vi.fn();
        vi.stubGlobal('$fetch', github);
        vi.stubGlobal(
            'fetch',
            vi.fn(async () => Response.json(mutate())),
        );
        const handler = await channelHandler();
        await expect(handler(eventStub)).rejects.toMatchObject({ statusCode: 503 });
        expect(github).not.toHaveBeenCalled();
    });

    it.each(['withdrawn', 'untrusted-endpoint', 'oversize'] as const)(
        'refuses an %s activation without fetching a release',
        async (reason) => {
            vi.stubGlobal('getQuery', () => ({ channel: 'nightly' }));
            const github = vi.fn();
            vi.stubGlobal('$fetch', github);
            const mirror = vi.fn(async () =>
                reason === 'oversize' ? new Response('a'.repeat(70_000)) : Response.json(pointerFor(activeTag)),
            );
            vi.stubGlobal('fetch', mirror);
            const config: Record<string, string> =
                reason === 'withdrawn'
                    ? { releaseWithdrawnTags: activeTag }
                    : reason === 'untrusted-endpoint'
                      ? { releaseNightlyMirrorBaseUrl: 'https://evb-viewer.com/api/releases/latest?channel=nightly' }
                      : {};
            const handler = await channelHandler(config);
            await expect(handler(eventStub)).rejects.toMatchObject({ statusCode: 503 });
            expect(github).not.toHaveBeenCalled();
            if (reason === 'untrusted-endpoint') {
                expect(mirror).not.toHaveBeenCalled();
            }
        },
    );

    it.each([
        { name: 'draft', override: { draft: true } },
        { name: 'non-prerelease', override: { prerelease: false } },
        { name: 'not yet published', override: { published_at: null } },
        { name: 'wrong GitHub tag', override: { tag_name: newerTag } },
        {
            name: 'different SHA',
            override: {
                assets: nightlyRelease(activeTag).assets.map((asset, i) => (i ? asset : { ...asset, digest: 'sha256:' + 'e'.repeat(64) })),
            },
        },
        {
            name: 'missing GitHub digest',
            override: { assets: nightlyRelease(activeTag).assets.map((asset, i) => (i ? asset : { ...asset, digest: null })) },
        },
        { name: 'invalid GitHub asset', override: { assets: [null, ...nightlyRelease(activeTag).assets.slice(1)] } },

        {
            name: 'missing producer archive',
            override: { assets: nightlyRelease(activeTag).assets.filter(({ name }) => name !== producerArchive) },
        },
        {
            name: 'other GitHub-only extra',
            override: {
                assets: nightlyRelease(activeTag).assets.map((asset) =>
                    asset.name === producerArchive ? { ...asset, name: 'extra.tar' } : asset,
                ),
            },
        },
        {
            name: 'duplicate producer archive',
            override: { assets: nightlyRelease(activeTag).assets.map((asset, i) => (i ? asset : { ...asset, name: producerArchive })) },
        },
        {
            name: 'producer archive invalid size',
            override: {
                assets: nightlyRelease(activeTag).assets.map((asset) => (asset.name === producerArchive ? { ...asset, size: 0 } : asset)),
            },
        },
        {
            name: 'producer archive invalid hash',
            override: {
                assets: nightlyRelease(activeTag).assets.map((asset) =>
                    asset.name === producerArchive ? { ...asset, digest: 'bad' } : asset,
                ),
            },
        },
        {
            name: 'producer archive digest unrelated to SHA256SUMS',
            override: {
                assets: nightlyRelease(activeTag).assets.map((asset) =>
                    asset.name === producerArchive ? { ...asset, digest: 'sha256:' + 'f'.repeat(64) } : asset,
                ),
            },
        },
    ])('rejects a public-receipt mismatch ($name) rather than falling back', async ({ override }) => {
        vi.stubGlobal('getQuery', () => ({ channel: 'nightly' }));
        vi.stubGlobal(
            'fetch',
            vi.fn(async (url: string) => mirrorFixture(url, activeTag)),
        );
        const github = vi.fn(async () => ({ ...nightlyRelease(activeTag), ...override }));
        vi.stubGlobal('$fetch', github);
        const handler = await channelHandler();
        await expect(handler(eventStub)).rejects.toMatchObject({ statusCode: 503 });
        expect(github).toHaveBeenCalledTimes(1);
    });

    it('does not trust an unreadable or modified SHA256SUMS from the mirror', async () => {
        vi.stubGlobal('getQuery', () => ({ channel: 'nightly' }));
        vi.stubGlobal(
            '$fetch',
            vi.fn(async () => nightlyRelease(activeTag)),
        );
        const handler = await channelHandler();
        for (const checksum of [new Response('modified'), new Response(null, { status: 404 })]) {
            vi.stubGlobal(
                'fetch',
                vi.fn(async (url: string) => (url === nightlyPointer ? Response.json(pointerFor(activeTag)) : checksum)),
            );
            await expect(handler(eventStub)).rejects.toMatchObject({ statusCode: 503 });
        }
    });

    it('serves the same Stable catalog and cohort for old and target-aware requests', async () => {
        const fetchGithub = vi.fn().mockResolvedValue([release]);
        const cohort = '12345678-1234-4321-8321-123456789abc';
        const setCookie = vi.fn();
        vi.stubGlobal('$fetch', fetchGithub);
        vi.stubGlobal('fetch', vi.fn().mockResolvedValue({ ok: false }));
        vi.stubGlobal('getCookie', () => cohort);
        vi.stubGlobal('setCookie', setCookie);
        const handler = await channelHandler();
        const common = await handler(eventStub);
        for (const query of [
            { os: 'macos', arch: 'arm64' },
            { os: 'unknown', arch: 'unknown' },
            { os: 'linux' },
            { os: ['linux', 'windows'], arch: ['arm64', 'x64'] },
            {},
        ]) {
            vi.stubGlobal('getQuery', () => query);
            setCookie.mockClear();
            expect(await handler(eventStub)).toEqual(common);
            expect(setCookie).toHaveBeenCalledWith({}, 'evb_release_cohort', cohort, expect.objectContaining({ path: '/' }));
        }
        expect(fetchGithub).toHaveBeenCalledTimes(1);
    });

    describe('Mac-only Stable', () => {
        const common = 'v2.0.0';
        const mac = 'v2.0.3';
        const windows = 'v2.0.2';
        const linux = 'v2.0.1';
        const record = (tag: string, files: string[]) => ({
            ...release,
            tag_name: tag,
            assets: files.map((name) => ({ ...release.assets[0], name, digest: 'sha256:' + 'a'.repeat(64) })),
        });
        async function fixture(withdrawn = '', percent = '100') {
            const github = vi
                .fn()
                .mockResolvedValue([
                    record(mac, ['EVB-Viewer-2.0.3-arm64.dmg', 'evb-viewer-mac-only.json', 'latest-mac.yml', 'EVB-Viewer-2.0.3-arm64.zip']),
                    record(windows, [
                        'latest-win-x64.yml',
                        'latest-win-arm64.yml',
                        'EVB-Viewer-2.0.2-x64-setup.exe',
                        'EVB-Viewer-2.0.2-arm64-setup.exe',
                    ]),
                    record(linux, ['EVB-Viewer-2.0.1-amd64.deb', 'EVB-Viewer-2.0.1-arm64.deb']),
                    record(common, ['latest-mac.yml', 'latest-win-x64.yml', 'EVB-Viewer-2.0.0-amd64.deb']),
                ]);
            vi.stubGlobal('$fetch', github);
            vi.stubGlobal('fetch', vi.fn().mockResolvedValue({ ok: false }));
            vi.stubGlobal('getCookie', () => '12345678-1234-4321-8321-123456789abc');
            vi.stubGlobal('setCookie', vi.fn());
            const handler = await channelHandler({
                releaseStableTags: common,
                releaseMacCanaryTag: mac,
                releaseMacCanaryPercent: percent,
                releaseWindowsTag: windows,
                releaseLinuxTag: linux,
                releaseCanaryPercent: '100',
                releaseWithdrawnTags: withdrawn,
            });
            return {
                github,
                read(query: Record<string, string | string[]>) {
                    vi.stubGlobal('getQuery', () => query);
                    return handler(eventStub);
                },
            };
        }

        describe.each(['failure', 'hang'])('optional pin %s', (mode) => {
            it.each(['legacy', 'macos', 'windows', 'linux', 'downloads'])('serves common Stable on a cold %s request', async (os) => {
                const { read, github } = await fixture();
                const warn = vi.spyOn(console, 'warn').mockImplementation(() => {});
                github
                    .mockResolvedValueOnce([record(common, ['latest-mac.yml'])])
                    .mockImplementation(() => (mode === 'hang' ? new Promise(() => {}) : Promise.reject(new Error('unavailable'))));
                vi.useFakeTimers();
                try {
                    const query: Record<string, string> = os === 'legacy' ? {} : os === 'downloads' ? { view: os } : { os, arch: 'arm64' };
                    const first = read(query);
                    await vi.advanceTimersByTimeAsync(500);
                    expect((await first).release.tag).toBe(common);
                    if (os === 'legacy') {
                        expect(github).toHaveBeenCalledTimes(1);
                    } else {
                        const expected =
                            os === 'downloads' ? [mac, windows, linux] : [os === 'windows' ? windows : os === 'linux' ? linux : mac];
                        expect(github.mock.calls.slice(1).map(([url]) => new URL(url).pathname.split('/').at(-1))).toEqual(expected);
                        expect(warn).toHaveBeenCalledTimes(expected.length);
                    }
                } finally {
                    vi.useRealTimers();
                    warn.mockRestore();
                }
            });
        });
        it('skips withdrawn pins and unsupported architectures even when pins are outside the first page', async () => {
            const { read, github } = await fixture(mac);
            github.mockResolvedValueOnce([record(common, ['latest-mac.yml'])]).mockRejectedValue(new Error('unexpected pin'));
            for (const query of [
                { os: 'macos', arch: 'arm64' },
                { os: 'macos', arch: 'x64' },
                { os: 'windows', arch: 'ia32' },
                { os: 'linux', arch: 'unknown' },
            ]) {
                expect((await read(query)).release.tag).toBe(common);
            }
            expect(github).toHaveBeenCalledTimes(1);
        });

        // Stable 0.2.1 and 0.2.2 send no target on any OS, even on a manual check.
        it.each([
            { cohort: '12345678-1234-4321-8321-000000000025', expected: mac },
            { cohort: '12345678-1234-4321-8321-000000000000', expected: common },
        ])('keeps unqualified requests on common Stable through withdrawal and rejoin for $cohort', async ({ cohort, expected }) => {
            const target = { os: 'macos', arch: 'arm64' };
            for (const withdrawn of ['', mac]) {
                const { read } = await fixture(withdrawn, '10');
                vi.stubGlobal('getCookie', () => cohort);
                expect((await read(target)).release.tag).toBe(withdrawn ? common : expected);
                expect((await read({})).release.tag).toBe(common);
            }

            const joined = 'v2.0.4';
            vi.resetModules();
            vi.stubGlobal(
                '$fetch',
                vi.fn().mockResolvedValue([record(joined, ['latest-mac.yml', 'latest-win-x64.yml', 'EVB-Viewer-2.0.4-amd64.deb'])]),
            );
            const handler = await channelHandler({ releaseStableTags: joined });
            for (const query of [{}, target]) {
                vi.stubGlobal('getQuery', () => query);
                expect((await handler(eventStub)).release.tag).toBe(joined);
            }
        });

        it('keeps old Macs and unrecognized targets on the common bridge', async () => {
            const { read } = await fixture();
            for (const query of [
                {},
                { os: 'macos' },
                { os: 'macos', arch: 'unknown' },
                { os: 'unknown', arch: 'arm64' },
                { os: ['macos'], arch: 'arm64' },
            ]) {
                expect((await read(query)).release.tag).toBe(common);
            }
        });

        it('retains each Windows and Linux pin with the matching updater files', async () => {
            const { read, github } = await fixture();
            for (const arch of ['x64', 'arm64']) {
                const win = await read({ os: 'windows', arch });
                expect(win.release.tag).toBe(windows);
                expect(win.updateFiles.map(({ name }: { name: string }) => name)).toContain('latest-win-' + arch + '.yml');
                const deb = await read({ os: 'linux', arch });
                expect(deb.release.tag).toBe(linux);
                expect(deb.updateFiles.map(({ name }: { name: string }) => name)).toContain(
                    'EVB-Viewer-2.0.1-' + (arch === 'x64' ? 'amd64' : arch) + '.deb',
                );
            }
            expect(github).toHaveBeenCalledTimes(1);
        });

        it('separates public downloads from automatic offers while rollout is paused', async () => {
            const { read, github } = await fixture('', '0');
            expect((await read({ os: 'macos', arch: 'arm64' })).release.tag).toBe(common);
            const page = await read({ view: 'downloads' });
            expect(page.release.tag).toBe(common);
            expect(page.assets).toContainEqual(expect.objectContaining({ name: 'EVB-Viewer-2.0.3-arm64.dmg', releaseTag: mac }));
            expect(github).toHaveBeenCalledTimes(1);
        });

        it.each(['missing', 'empty', 'bad digest'])('keeps Mac updates and downloads on common Stable for a %s DMG', async (fault) => {
            const { read, github } = await fixture();
            const image = 'EVB-Viewer-2.0.3-arm64.dmg';
            const candidate = record(mac, ['evb-viewer-mac-only.json', 'latest-mac.yml', 'EVB-Viewer-2.0.3-arm64.zip']);
            if (fault !== 'missing') {
                candidate.assets.push({
                    ...release.assets[0],
                    name: image,
                    size: fault === 'empty' ? 0 : 1024,
                    digest: fault === 'bad digest' ? 'sha256:bad' : 'sha256:' + 'a'.repeat(64),
                });
            }
            const fallback = 'EVB-Viewer-2.0.0-arm64.dmg';
            github.mockResolvedValue([candidate, record(common, ['latest-mac.yml', fallback])]);
            expect((await read({ os: 'macos', arch: 'arm64' })).release.tag).toBe(common);
            expect((await read({ view: 'downloads' })).assets).toContainEqual(expect.objectContaining({ name: fallback }));
        });

        it('offers the Mac-only release solely to eligible Mac builds and honors withdrawal', async () => {
            const query = { os: 'macos', arch: 'arm64' };
            const { read } = await fixture();
            expect((await read(query)).release.tag).toBe(mac);
            expect((await read({ ...query, arch: 'x64' })).release.tag).toBe(common);
            expect((await read({})).release.tag).toBe(common);
            const withdrawn = await fixture(mac);
            expect((await withdrawn.read(query)).release.tag).toBe(common);
        });
    });

    it('uses a small cached prefix for automatic rollout and refreshes the newest release', async () => {
        vi.useFakeTimers();
        try {
            const newer = { ...release, tag_name: 'v2.0.1' };
            const fetchGithub = vi.fn().mockResolvedValueOnce([release]).mockResolvedValueOnce([newer, release]);
            vi.stubGlobal('$fetch', fetchGithub);
            vi.stubGlobal('setCookie', vi.fn());
            vi.stubGlobal('getCookie', vi.fn());
            vi.stubGlobal(
                'fetch',
                vi.fn(async () => ({ ok: false })),
            );
            const handler = await channelHandler();
            expect((await handler(eventStub)).release.tag).toBe('v2.0.0');
            expect((await handler(eventStub)).release.tag).toBe('v2.0.0');
            expect(fetchGithub).toHaveBeenCalledTimes(1);
            expect(fetchGithub.mock.calls[0]?.[1].query).toEqual({ page: 1, per_page: 5 });
            vi.advanceTimersByTime(5 * 60_000 + 1);
            expect((await handler(eventStub)).release.tag).toBe('v2.0.1');
        } finally {
            vi.useRealTimers();
        }
    });

    it('preserves the default stable endpoint if the first catalog page is filled by prereleases', async () => {
        const prereleases = Array.from({ length: 100 }, (_, i) => ({
            ...release,
            prerelease: true,
            tag_name: 'v2.0.' + (i + 1) + '-nightly.20261215.1',
        }));
        const fetchGithub = vi
            .fn()
            .mockResolvedValueOnce(prereleases.slice(0, 5))
            .mockResolvedValueOnce(prereleases)
            .mockResolvedValueOnce([release]);
        vi.stubGlobal('$fetch', fetchGithub);
        vi.stubGlobal('setCookie', vi.fn());
        vi.stubGlobal('getCookie', vi.fn());
        vi.stubGlobal(
            'fetch',
            vi.fn(async () => ({ ok: false })),
        );
        const handler = await channelHandler();
        expect((await handler(eventStub)).release.tag).toBe(release.tag_name);
        expect(fetchGithub).toHaveBeenCalledTimes(3);
        expect(fetchGithub.mock.calls[2]?.[1].query).toMatchObject({ page: 2, per_page: 100 });
    });

    it('relays GitHub digests of update files, so an installed app can update while GitHub is blocked', async () => {
        const sha256 = 'a'.repeat(64);
        const asset = (name: string, digest: string | null = `sha256:${sha256}`) => ({ ...release.assets[0], name, digest });
        vi.stubGlobal('getCookie', vi.fn());
        vi.stubGlobal('setCookie', vi.fn());
        vi.stubGlobal(
            'fetch',
            vi.fn(async () => new Response(null)),
        );
        vi.stubGlobal(
            '$fetch',
            vi.fn(async () => [
                {
                    ...release,
                    assets: [
                        asset('latest-win-x64.yml'),
                        asset('EVB-Viewer-2.0.0-x64-setup.exe'),
                        asset('EVB-Viewer-2.0.0-arm64.zip'),
                        asset('EVB-Viewer-2.0.0-amd64.deb'),
                        asset('evb-viewer-native.json'),
                        asset('latest-linux-arm64.yml'),
                        asset('latest-linux-x64.yml'),
                        asset('latest-mac.yml', null),
                        asset('EVB-Viewer-2.0.0-x64-setup.exe.blockmap'),
                        asset('EVB-Viewer-2.0.0-arm64.dmg'),
                    ],
                },
            ]),
        );
        const handler = await channelHandler();
        const response = await handler(eventStub);
        vi.stubGlobal('getQuery', () => ({ os: 'windows', arch: 'x64' }));
        expect((await handler(eventStub)).updateFiles).toEqual(response.updateFiles);
        expect(response.updateFiles).toEqual(
            [
                'latest-win-x64.yml',
                'EVB-Viewer-2.0.0-x64-setup.exe',
                'EVB-Viewer-2.0.0-arm64.zip',
                'EVB-Viewer-2.0.0-amd64.deb',
                'evb-viewer-native.json',
            ].map((name) => ({
                name,
                size: 1_024,
                sha256,
            })),
        );
    });

    const failWith = (statusCode: number) => async () => Promise.reject(Object.assign(new Error('fail'), { statusCode }));

    it.each([
        ['stable withdrawal', 'stable', release.tag_name, async () => [release], 503, 'none-eligible'],
        ['stable outage', 'stable', '', failWith(404), 502, undefined],
        ['nightly withdrawal', 'nightly', activeTag, async () => nightlyRelease(activeTag), 503, 'none-eligible'],
        ['nightly outage', 'nightly', '', failWith(503), 502, undefined],
    ] as const)('distinguishes withdrawal from outage for %s', async (_name, channel, withdrawn, catalog, statusCode, header) => {
        vi.stubGlobal('getQuery', () => (channel === 'nightly' ? { channel: 'nightly' } : {}));
        vi.stubGlobal('getCookie', vi.fn());
        vi.stubGlobal('setCookie', vi.fn());
        vi.stubGlobal(
            'fetch',
            vi.fn(async (url: string) => mirrorFixture(url, activeTag)),
        );
        vi.stubGlobal('$fetch', vi.fn(catalog));
        const setHeader = vi.fn();
        const handler = await channelHandler({ releaseWithdrawnTags: withdrawn }, setHeader);
        await expect(handler(eventStub)).rejects.toMatchObject({ statusCode });
        const sent = setHeader.mock.calls.find(([, name]) => name === 'x-evb-release-catalog');
        expect(sent?.[2]).toBe(header);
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
        vi.useFakeTimers({ toFake: ['Date', 'setTimeout', 'clearTimeout'] });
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

            // The first mocked attempt fails immediately; advance through its
            // jittered retry delay while preserving the actual total budget.
            const [response] = await Promise.all([handler(eventStub), vi.advanceTimersByTimeAsync(1_000)]);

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
            vi.useRealTimers();
        }
    });
});
