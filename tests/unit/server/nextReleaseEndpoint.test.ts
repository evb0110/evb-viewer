import { resolve } from 'node:path';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { isEligibleChannelRelease, selectReleaseForRollout } from '@releaseSelection';
import { NEXT_ASSET_SPECS, parseNextReleaseVersion, selectNextRelease } from '../../../landing/shared/nextRelease';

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

const older = 'next-v0.2.0-nightly.20261220.1';
const newer = 'next-v0.2.0-nightly.20261221.2';
const newest = 'next-v0.2.0-nightly.20261221.3';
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
        expect(parseNextReleaseVersion(newer)).toBe('0.2.0-nightly.20261221.2');
        for (const tag of ['v0.2.0-nightly.20261221.2', 'next-v0.2.0', 'next-v0.2.0-nightly.20261332.1', 'nextv0.2.0-nightly.20261221.1']) {
            expect(parseNextReleaseVersion(tag)).toBeNull();
        }
    });

    it('returns every contract asset with its kind, platform and arch derived from the name', () => {
        const selected = selectNextRelease([githubRelease(newer)], new Set());
        expect(selected?.release).toEqual({
            tag: newer,
            name: newer,
            publishedAt: '2026-12-21T00:00:00Z',
            htmlUrl: `${repo}/releases/tag/${newer}`,
        });
        expect(selected?.assets.map(({ name, kind, platform, arch, extension }) => [name, kind, platform, arch, extension])).toEqual([
            ['EVB-Viewer-Next-0.2.0-nightly.20261221.2-arm64.dmg', 'installer', 'macos', 'arm64', 'dmg'],
            ['EVB-Viewer-Next-0.2.0-nightly.20261221.2-x64-setup.exe', 'installer', 'windows', 'x64', 'exe'],
            ['EVB-Viewer-Next-0.2.0-nightly.20261221.2-arm64-setup.exe', 'installer', 'windows', 'arm64', 'exe'],
            ['EVB-Viewer-Next-0.2.0-nightly.20261221.2-amd64.deb', 'installer', 'linux', 'x64', 'deb'],
            ['EVB-Viewer-Next-0.2.0-nightly.20261221.2-arm64.deb', 'installer', 'linux', 'arm64', 'deb'],
            ['EVB-Viewer-Next-0.2.0-nightly.20261221.2-arm64.zip', 'updater', 'macos', 'arm64', 'zip'],
            ['next-mac.yml', 'updater', 'macos', 'arm64', 'yml'],
            ['next-win-x64.yml', 'updater', 'windows', 'x64', 'yml'],
            ['next-win-arm64.yml', 'updater', 'windows', 'arm64', 'yml'],
        ]);
        expect(selected?.assets[0]).toEqual({
            name: 'EVB-Viewer-Next-0.2.0-nightly.20261221.2-arm64.dmg',
            size: 1_000,
            browser_download_url: `${repo}/releases/download/${newer}/EVB-Viewer-Next-0.2.0-nightly.20261221.2-arm64.dmg`,
            kind: 'installer',
            platform: 'macos',
            arch: 'arm64',
            extension: 'dmg',
        });
        expect(NEXT_ASSET_SPECS).toHaveLength(9);
    });

    it.each(nextAssetNames('0.2.0-nightly.20261221.3').map((omit) => ({ omit })))(
        'skips a newer prerelease missing $omit for the newest complete one',
        ({ omit }) => {
            const catalog = [githubRelease(newest, { omit }), githubRelease(older), githubRelease(newer)];
            expect(selectNextRelease(catalog, new Set())?.release.tag).toBe(newer);
        },
    );

    it('skips withdrawn, draft, non-prerelease, still-uploading and malformed entries', () => {
        const uploading = githubRelease(newest);
        uploading.assets[3]!.state = 'open';
        const catalog = [
            uploading,
            githubRelease(newest, { draft: true }),
            githubRelease(newest, { prerelease: false }),
            { ...githubRelease(newest), assets: 'none' },
            githubRelease(newer),
            githubRelease(older),
        ];
        expect(selectNextRelease(catalog, new Set())?.release.tag).toBe(newer);
        expect(selectNextRelease(catalog, new Set([newer]))?.release.tag).toBe(older);
        expect(selectNextRelease(catalog, new Set([newer, older]))).toBeNull();
    });

    it('never selects Electron releases, and Electron channels never select Next', () => {
        const stable = githubRelease('v0.1.700', { prerelease: false });
        expect(selectNextRelease([electronNightly, stable], new Set())).toBeNull();
        const nextStableShaped = githubRelease(newest, { prerelease: false });
        const policy = { canaryPercent: 0, canaryTag: null, stableTags: [], withdrawnTags: new Set<string>() };
        expect(selectReleaseForRollout([nextStableShaped, stable], policy, 'cohort')?.tag_name).toBe('v0.1.700');
        expect(isEligibleChannelRelease(githubRelease(newest), 'nightly', new Set())).toBe(false);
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

    it('separates full and Mac-only Nightlies from Next, Stable and Electron with one shared catalog', async () => {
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
        const next = githubRelease(newer);
        const catalog = [electronNightly, next, full, mac, partial];
        const nextFeed = await nextHandler(catalog);
        expect(await nextFeed.handler(eventStub)).toEqual(selectNextRelease([next], new Set()));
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

    it('returns the newest complete Next prerelease in the contract shape', async () => {
        const { handler, github, setHeader } = await nextHandler([
            electronNightly,
            githubRelease(newest, { omit: 'next-mac.yml' }),
            githubRelease(newer),
        ]);
        const response = await handler(eventStub);
        expect(Object.keys(response)).toEqual(['release', 'assets']);
        expect(response.release.tag).toBe(newer);
        expect(response.assets).toHaveLength(9);
        expect(setHeader).toHaveBeenCalledWith(eventStub, 'cache-control', 'private, no-store, max-age=0');
        expect(github).toHaveBeenCalledWith(
            'https://api.github.com/repos/evb0110/evb-viewer/releases',
            expect.objectContaining({ query: { per_page: 100, page: 1 } }),
        );
    });

    it('never serves a draft Next release even when it has all nine assets and a higher version', async () => {
        const draftRelease = { ...githubRelease(newest, { draft: true }), published_at: null };
        const { handler } = await nextHandler([draftRelease, githubRelease(newer)]);
        expect((await handler(eventStub)).release.tag).toBe(newer);

        vi.resetModules();
        const { handler: draftOnlyHandler } = await nextHandler([draftRelease, githubRelease(newer, { draft: true })]);
        await expect(draftOnlyHandler(eventStub)).rejects.toMatchObject({ statusCode: 503 });
    });

    it('answers 503 when no complete Next prerelease exists', async () => {
        const { handler } = await nextHandler([electronNightly, githubRelease(newest, { omit: 'next-win-arm64.yml' })]);
        await expect(handler(eventStub)).rejects.toMatchObject({ statusCode: 503 });
    });

    it('answers 503 when the only complete Next prerelease is withdrawn', async () => {
        const { handler, setHeader } = await nextHandler([githubRelease(newer)], { releaseWithdrawnTags: `v0.1.1, ${newer}` });
        await expect(handler(eventStub)).rejects.toMatchObject({ statusCode: 503 });
        expect(setHeader).toHaveBeenCalledWith(eventStub, 'x-evb-release-catalog', 'none-eligible');
    });

    it('answers 502 when GitHub fails without a cached catalog', async () => {
        const { handler, github, setHeader } = await nextHandler([]);
        github.mockRejectedValue(Object.assign(new Error('Not Found'), { statusCode: 404 }));
        await expect(handler(eventStub)).rejects.toMatchObject({ statusCode: 502 });
        expect(setHeader).not.toHaveBeenCalledWith(eventStub, 'x-evb-release-catalog', 'none-eligible');
    });

    it('reads a second page when a full first page has no complete Next prerelease', async () => {
        const fullPage = Array.from({ length: 100 }, () => electronNightly);
        const { handler, github } = await nextHandler(fullPage);
        github.mockResolvedValueOnce(fullPage).mockResolvedValueOnce([githubRelease(older)]);
        expect((await handler(eventStub)).release.tag).toBe(older);
        expect(github).toHaveBeenCalledTimes(2);
    });

    it('returns 200 when the eligible Next prerelease is the 200th catalog entry on a full second page', async () => {
        const firstPage = Array.from({ length: 100 }, () => electronNightly);
        const secondPage = [...Array.from({ length: 99 }, () => electronNightly), githubRelease(older)];
        const { handler, github } = await nextHandler(firstPage);
        github.mockResolvedValueOnce(firstPage).mockResolvedValueOnce(secondPage);
        expect((await handler(eventStub)).release.tag).toBe(older);
        expect(github).toHaveBeenCalledTimes(2);
    });

    it('finds a complete Next prerelease beyond the first 200 catalog entries', async () => {
        const fullPage = Array.from({ length: 100 }, () => electronNightly);
        const { handler, github } = await nextHandler(fullPage);
        github
            .mockResolvedValueOnce(fullPage)
            .mockResolvedValueOnce(fullPage)
            .mockResolvedValueOnce([githubRelease(older)]);
        expect((await handler(eventStub)).release.tag).toBe(older);
        expect(github).toHaveBeenCalledTimes(3);
    });

    it('answers 502 at the page limit when the catalog was not exhausted', async () => {
        const fullPage = Array.from({ length: 100 }, () => electronNightly);
        const { handler, github } = await nextHandler(fullPage);
        await expect(handler(eventStub)).rejects.toMatchObject({ statusCode: 502 });
        expect(github).toHaveBeenCalledTimes(8);
    });

    it('says that there is no Nightly for all systems once the list reaches releases from before the first one', async () => {
        const before = { ...electronNightly, published_at: '2026-12-12T19:04:32Z' };
        const fullPage = [...Array.from({ length: 99 }, () => electronNightly), before];
        const all = await nextHandler(fullPage, {}, 'all');
        await expect(all.handler(eventStub)).rejects.toMatchObject({ statusCode: 503 });
        expect(all.setHeader).toHaveBeenCalledWith(eventStub, 'x-evb-release-catalog', 'none-eligible');
        expect(all.github).toHaveBeenCalledTimes(1);

        const next = await nextHandler(fullPage);
        await expect(next.handler(eventStub)).rejects.toMatchObject({ statusCode: 502 });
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

    it('answers 502 when GitHub returns a non-array catalog page', async () => {
        const { handler } = await nextHandler({ message: 'unexpected object' });
        await expect(handler(eventStub)).rejects.toMatchObject({ statusCode: 502 });
    });

    it('answers 502 instead of 503 when falling back to a stale catalog with no eligible Next release', async () => {
        let now = 1_700_000_000_000;
        vi.spyOn(Date, 'now').mockImplementation(() => now);
        const { handler, github, setHeader } = await nextHandler([electronNightly]);
        await expect(handler(eventStub)).rejects.toMatchObject({ statusCode: 503 });
        setHeader.mockClear();

        now += 6 * 60_000;
        github.mockRejectedValue(Object.assign(new Error('Not Found'), { statusCode: 404 }));
        await expect(handler(eventStub)).rejects.toMatchObject({ statusCode: 502 });
        expect(setHeader).not.toHaveBeenCalledWith(eventStub, 'x-evb-release-catalog', 'none-eligible');
    });
});
