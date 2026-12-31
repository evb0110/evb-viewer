import { resolve } from 'node:path';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { isEligibleChannelRelease, selectReleaseForRollout } from '@releaseSelection';
import { parseNextReleaseVersion, toCompleteRelease } from '../../../landing/shared/nextRelease';

// H3 helpers are stubbed for this in-process endpoint fixture.
const eventStub = {} as never;
const repo = 'https://github.com/evb0110/evb-viewer';

function nextAssetNames(version: string) {
    return [
        `EVB-Viewer-Next-${version}-arm64.dmg`,
        `EVB-Viewer-Next-${version}-x64-setup.exe`,
        `EVB-Viewer-Next-${version}-arm64-setup.exe`,
        `EVB-Viewer-Next-${version}-amd64.deb`,
        `EVB-Viewer-Next-${version}-arm64.deb`,
        `EVB-Viewer-Next-${version}-arm64.zip`,
        'next-mac.yml',
        'next-win-x64.yml',
        'next-win-arm64.yml',
    ];
}

function githubRelease(tag: string, options: { omit?: string; prerelease?: boolean; draft?: boolean; names?: string[] } = {}) {
    const version = tag.replace(/^next-v|^v/u, '');
    const names = options.names ?? nextAssetNames(version);
    return {
        tag_name: tag,
        name: null,
        draft: options.draft ?? false,
        prerelease: options.prerelease ?? true,
        published_at: '2026-12-21T00:00:00Z',
        html_url: `${repo}/releases/tag/${tag}`,
        assets: names
            .filter((name) => name !== options.omit)
            .map((name, index) => ({
                id: index + 1,
                name,
                size: 1_000 + index,
                state: 'uploaded',
                browser_download_url: `${repo}/releases/download/${tag}/${name}`,
                updated_at: '2026-12-21T00:00:00Z',
                content_type: 'application/octet-stream',
            })),
    };
}

const finalTag = 'next-v0.1.638-nightly.20261225.5';
const electronNightly = githubRelease('v0.1.700-nightly.20261222.1', {
    names: ['EVB-Viewer-0.1.700-nightly.20261222.1-arm64.dmg', 'latest-mac.yml'],
});

async function nextHandler(catalog: unknown, config: Record<string, string> = {}, platform?: string) {
    const github = vi.fn(async () => catalog);
    const setHeader = vi.fn();
    vi.stubGlobal('defineEventHandler', (handler: unknown) => handler);
    vi.stubGlobal('useRuntimeConfig', () => config);
    vi.stubGlobal('setHeader', setHeader);
    vi.stubGlobal('$fetch', github);
    vi.stubGlobal('createError', (details: { statusCode: number; statusMessage: string }) =>
        Object.assign(new Error(details.statusMessage), details),
    );
    vi.stubGlobal('getQuery', () => ({ platform }));
    const endpoint = platform ? 'native-nightly' : 'next';
    const { default: handler } = await import(resolve(process.cwd(), `landing/server/api/releases/${endpoint}.get.ts`));
    return { handler, github, setHeader };
}

describe('EVB Viewer Next release selection', () => {
    it('parses only next-v tags with a dated nightly version', () => {
        expect(parseNextReleaseVersion(finalTag)).toBe('0.1.638-nightly.20261225.5');
        for (const tag of [
            'v0.1.638-nightly.20261225.5',
            'next-v0.2.0',
            'next-v0.2.0-nightly.20261332.1',
            'nextv0.2.0-nightly.20261221.1',
        ]) {
            expect(parseNextReleaseVersion(tag)).toBeNull();
        }
    });

    it('returns every contract asset with its kind, platform and arch derived from the name', () => {
        const selected = toCompleteRelease(githubRelease(finalTag), new Set(), 'next');
        expect(selected?.release).toEqual({
            tag: finalTag,
            name: finalTag,
            publishedAt: '2026-12-21T00:00:00Z',
            htmlUrl: `${repo}/releases/tag/${finalTag}`,
        });
        expect(selected?.assets.map(({ name, kind, platform, arch, extension }) => [name, kind, platform, arch, extension])).toEqual([
            ['EVB-Viewer-Next-0.1.638-nightly.20261225.5-arm64.dmg', 'installer', 'macos', 'arm64', 'dmg'],
            ['EVB-Viewer-Next-0.1.638-nightly.20261225.5-x64-setup.exe', 'installer', 'windows', 'x64', 'exe'],
            ['EVB-Viewer-Next-0.1.638-nightly.20261225.5-arm64-setup.exe', 'installer', 'windows', 'arm64', 'exe'],
            ['EVB-Viewer-Next-0.1.638-nightly.20261225.5-amd64.deb', 'installer', 'linux', 'x64', 'deb'],
            ['EVB-Viewer-Next-0.1.638-nightly.20261225.5-arm64.deb', 'installer', 'linux', 'arm64', 'deb'],
            ['EVB-Viewer-Next-0.1.638-nightly.20261225.5-arm64.zip', 'updater', 'macos', 'arm64', 'zip'],
            ['next-mac.yml', 'updater', 'macos', 'arm64', 'yml'],
            ['next-win-x64.yml', 'updater', 'windows', 'x64', 'yml'],
            ['next-win-arm64.yml', 'updater', 'windows', 'arm64', 'yml'],
        ]);
        expect(selected?.assets[0]).toEqual({
            name: 'EVB-Viewer-Next-0.1.638-nightly.20261225.5-arm64.dmg',
            size: 1_000,
            browser_download_url: `${repo}/releases/download/${finalTag}/EVB-Viewer-Next-0.1.638-nightly.20261225.5-arm64.dmg`,
            kind: 'installer',
            platform: 'macos',
            arch: 'arm64',
            extension: 'dmg',
        });
    });

    it('keeps Next out of Stable and Android Nightly', () => {
        const stable = githubRelease('v0.1.700', { prerelease: false });
        const nextStableShaped = githubRelease(finalTag, { prerelease: false });
        const policy = { canaryPercent: 0, canaryTag: null, stableTags: [], withdrawnTags: new Set<string>() };
        expect(selectReleaseForRollout([nextStableShaped, stable], policy, 'cohort')?.tag_name).toBe('v0.1.700');
        expect(isEligibleChannelRelease(githubRelease(finalTag), 'nightly', new Set())).toBe(false);
    });
});

describe('GET /api/releases/next', () => {
    beforeEach(() => {
        vi.resetModules();
        vi.spyOn(console, 'warn').mockImplementation(() => {});
    });

    afterEach(() => {
        vi.unstubAllGlobals();
        vi.restoreAllMocks();
    });

    it('separates full and Mac-only Nightlies from Next, Stable and Electron', async () => {
        const native = (slot: number, macOnly: boolean) => {
            const version = '0.2.1-nightly.20261226.' + slot;
            const names = nextAssetNames(version)
                .filter((name) => !macOnly || /(?:\.dmg|\.zip|mac\.yml)$/u.test(name))
                .map((name) => name.replace('EVB-Viewer-Next-', 'EVB-Viewer-').replace(/^next-/u, 'native-nightly-'));
            return githubRelease('native-v' + version, { names });
        };
        const full = native(9, false);
        const mac = native(10, true);
        const partial = native(11, true);
        partial.assets.pop();
        const next = githubRelease(finalTag);
        const catalog = [electronNightly, next, full, mac, partial];
        for (const channel of ['stable', 'nightly'] as const) {
            expect(isEligibleChannelRelease(mac, channel, new Set())).toBe(false);
        }
        const macFeed = await nextHandler(catalog, {}, 'mac');
        expect((await macFeed.handler(eventStub)).release.tag).toBe(mac.tag_name);
        const allFeed = await nextHandler(catalog, {}, 'all');
        expect((await allFeed.handler(eventStub)).release.tag).toBe(full.tag_name);
        const paused = await nextHandler(catalog, { releaseWithdrawnTags: [mac.tag_name, full.tag_name].join(',') }, 'mac');
        await expect(paused.handler(eventStub)).rejects.toMatchObject({ statusCode: 503 });
        expect(paused.setHeader).toHaveBeenCalledWith(eventStub, 'x-evb-release-catalog', 'none-eligible');
    });

    it('reads only the final tag and retains the response contract', async () => {
        const { handler, github, setHeader } = await nextHandler(githubRelease(finalTag));
        const response = await handler(eventStub);
        expect(Object.keys(response)).toEqual(['release', 'assets']);
        expect(response.release.tag).toBe(finalTag);
        expect(response.assets).toHaveLength(9);
        expect(setHeader).toHaveBeenCalledWith(eventStub, 'cache-control', 'private, no-store, max-age=0');
        expect(github).toHaveBeenCalledExactlyOnceWith(
            `https://api.github.com/repos/evb0110/evb-viewer/releases/tags/${finalTag}`,
            expect.anything(),
        );
    });

    it.each([
        githubRelease('next-v0.1.638-nightly.20261225.6'),
        githubRelease(finalTag, { draft: true }),
        githubRelease(finalTag, { prerelease: false }),
        githubRelease(finalTag, { omit: 'next-win-arm64.yml' }),
        { ...githubRelease(finalTag), assets: githubRelease(finalTag).assets.map((asset) => ({ ...asset, state: 'open' })) },
    ])('answers 503 for an ineligible tag or incomplete release %#', async (release) => {
        const { handler } = await nextHandler(release);
        await expect(handler(eventStub)).rejects.toMatchObject({ statusCode: 503 });
    });

    it('answers 503 when the only complete Next prerelease is withdrawn', async () => {
        const { handler, setHeader } = await nextHandler(githubRelease(finalTag), { releaseWithdrawnTags: `v0.1.1, ${finalTag}` });
        await expect(handler(eventStub)).rejects.toMatchObject({ statusCode: 503 });
        expect(setHeader).toHaveBeenCalledWith(eventStub, 'x-evb-release-catalog', 'none-eligible');
    });

    it('answers 502 when GitHub fails without a cached catalog', async () => {
        const { handler, github, setHeader } = await nextHandler([]);
        github.mockRejectedValue(Object.assign(new Error('Not Found'), { statusCode: 404 }));
        await expect(handler(eventStub)).rejects.toMatchObject({ statusCode: 502 });
        expect(setHeader).not.toHaveBeenCalledWith(eventStub, 'x-evb-release-catalog', 'none-eligible');
    });

    it('says that there is no Nightly for all systems once the list reaches releases from before the first one', async () => {
        const before = { ...electronNightly, published_at: '2026-12-12T19:04:32Z' };
        const fullPage = [...Array.from({ length: 99 }, () => electronNightly), before];
        const all = await nextHandler(fullPage, {}, 'all');
        await expect(all.handler(eventStub)).rejects.toMatchObject({ statusCode: 503 });
        expect(all.setHeader).toHaveBeenCalledWith(eventStub, 'x-evb-release-catalog', 'none-eligible');
        expect(all.github).toHaveBeenCalledTimes(1);
    });

    it('finds a Nightly on the second page although an old draft or release stands out of order on the first', async () => {
        const version = '0.2.2-nightly.20261228.2';
        const names = nextAssetNames(version).map((name) =>
            name.replace('EVB-Viewer-Next-', 'EVB-Viewer-').replace(/^next-/u, 'native-nightly-'),
        );
        const old = { ...electronNightly, published_at: '2026-12-12T19:04:32Z' };
        const firstPage = [old, ...Array.from({ length: 98 }, () => electronNightly), { ...old, draft: true }];
        const { handler, github } = await nextHandler(firstPage, {}, 'all');
        github.mockResolvedValueOnce(firstPage).mockResolvedValueOnce([githubRelease('native-v' + version, { names })]);
        expect((await handler(eventStub)).release.tag).toBe('native-v' + version);
    });

    it('answers 502 when GitHub returns an unexpected object', async () => {
        const { handler } = await nextHandler({ message: 'unexpected object' });
        await expect(handler(eventStub)).rejects.toMatchObject({ statusCode: 502 });
    });

    it('answers 502 instead of 503 when falling back to a stale catalog with no eligible Next release', async () => {
        let now = 1_700_000_000_000;
        vi.spyOn(Date, 'now').mockImplementation(() => now);
        const { handler, github, setHeader } = await nextHandler(githubRelease(finalTag, { draft: true }));
        await expect(handler(eventStub)).rejects.toMatchObject({ statusCode: 503 });
        setHeader.mockClear();

        now += 6 * 60_000;
        github.mockRejectedValue(Object.assign(new Error('Not Found'), { statusCode: 404 }));
        await expect(handler(eventStub)).rejects.toMatchObject({ statusCode: 502 });
        expect(setHeader).not.toHaveBeenCalledWith(eventStub, 'x-evb-release-catalog', 'none-eligible');
    });
});
