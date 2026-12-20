/** The real electron-updater parser runs in Node. No Electron runtime or installer is started. */
import { createHash } from 'node:crypto';
import { findFile, parseUpdateInfo, resolveFiles } from 'electron-updater/out/providers/Provider.js';
import * as v from 'valibot';
import { detectArchitecture, detectPlatform } from '@releaseSelection';
import { PRIVATE_FEED_ROUTES as paths, type IPrivateFeedHandle } from './privateUpdateFeed';

export const latestSchema = v.object({
    release: v.object({ tag: v.string() }),
    assets: v.array(
        v.object({
            name: v.string(),
            size: v.number(),
            downloadUrl: v.string(),
            mirrorDownloadUrl: v.optional(v.string()),
            platform: v.string(),
            arch: v.string(),
        }),
    ),
});
export const recordSchema = v.object({
    tag_name: v.string(),
    draft: v.literal(false),
    prerelease: v.boolean(),
    assets: v.array(
        v.object({
            name: v.string(),
            size: v.number(),
            state: v.literal('uploaded'),
            digest: v.string(),
            browser_download_url: v.string(),
        }),
    ),
});
const targets = [
    ['latest-win-x64.yml', 'x64-setup.exe', 'exe'],
    ['latest-win-arm64.yml', 'arm64-setup.exe', 'exe'],
    ['latest-mac.yml', 'arm64.zip', 'zip'],
] as const satisfies readonly (readonly [string, string, string])[];

export const smokeTags = {
    previousStable: 'v0.0.81',
    stable: 'v0.0.82',
    nightly: 'v0.0.83-nightly.20261220.2',
    unactivatedNightly: 'v0.0.83-nightly.20261220.3',
} as const satisfies Readonly<Record<string, string>>;

async function download(url: string) {
    const response = await fetch(url);
    const bytes = Buffer.from(await response.arrayBuffer());
    return {
        status: response.status,
        finalPath: new URL(response.url).pathname,
        size: bytes.byteLength,
        sha256: createHash('sha256').update(bytes).digest('hex'),
        sha512: createHash('sha512').update(bytes).digest('base64'),
    };
}

export async function runPrivateFeedSmoke(feed: IPrivateFeedHandle) {
    const { stable, previousStable, nightly } = smokeTags;
    const checks: { name: string; ok: boolean; detail: Record<string, unknown> }[] = [];
    function check(name: string, ok: boolean, detail: Record<string, unknown>) {
        checks.push({ name, ok, detail });
    }
    async function selection(channel: 'stable' | 'nightly', expected: string | null, name: string) {
        const response = await fetch(feed.predecessorEndpoints.landingLatest + (channel === 'nightly' ? '?channel=nightly' : ''));
        const body = response.ok ? v.parse(latestSchema, await response.json()) : null;
        const cookie = response.headers.get('set-cookie')?.includes('evb_release_cohort=') ?? false;
        check(
            name,
            expected
                ? response.status === 200 && body?.release.tag === expected && (channel === 'nightly' || cookie)
                : response.status === 503,
            {
                status: response.status,
                expected,
                tag: body?.release.tag,
                cookie,
            },
        );
        return body?.assets ?? [];
    }
    for (const channel of ['stable', 'nightly'] as const) {
        const tag = smokeTags[channel];
        const mirror = channel === 'stable' ? paths.stableMirrorPublic : paths.nightlyMirrorPublic;
        const objects = channel === 'stable' ? paths.stableMirrorObjects : paths.nightlyMirrorObjects;
        const installers = await selection(channel, tag, channel + ' selection');
        const response = await fetch(feed.httpsOrigin + paths.githubReleaseByTag + tag, { redirect: 'error' });
        const record = v.parse(recordSchema, await response.json());
        const assets = new Map(record.assets.map((asset) => [asset.name, asset]));
        const githubBase = feed.httpsOrigin + paths.githubDownload + tag + '/';
        check(
            channel + ' GitHub release by tag',
            record.tag_name === tag &&
                record.prerelease === (channel === 'nightly') &&
                assets.size === record.assets.length &&
                record.assets.every((asset) => asset.browser_download_url === githubBase + asset.name),
            { tag, count: assets.size },
        );
        const platforms = new Set(installers.map((asset) => asset.platform + '-' + asset.arch));
        check(
            channel + ' platform coverage',
            ['windows-x64', 'windows-arm64', 'macos-arm64', 'linux-x64', 'linux-arm64'].every((key) => platforms.has(key)),
            { platforms: [...platforms].sort() },
        );
        for (const asset of installers) {
            const { name } = asset;
            const remote = assets.get(name);
            const direct = await download(feed.httpsOrigin + paths.landingDownload + '/' + tag + '/' + name);
            const copy = asset.mirrorDownloadUrl ? await download(asset.mirrorDownloadUrl) : null;
            check(
                channel + ' download ' + name,
                asset.downloadUrl === remote?.browser_download_url &&
                    remote.digest === 'sha256:' + direct.sha256 &&
                    direct.status === 200 &&
                    direct.finalPath === paths.githubAssets + tag + '/' + name &&
                    direct.size === asset.size &&
                    direct.size === remote.size &&
                    asset.platform === detectPlatform(name) &&
                    asset.arch === detectArchitecture(name) &&
                    copy?.status === 200 &&
                    copy.finalPath === objects + tag + '/' + name &&
                    copy.sha256 === direct.sha256 &&
                    copy.size === direct.size,
                { direct, copy },
            );
        }
        for (const [metadata, suffix, extension] of targets) {
            const artifact = 'EVB-Viewer-' + tag.slice(1) + '-' + suffix;
            const entry = assets.get(artifact);
            const feedRecord = assets.get(metadata);
            for (const route of [paths.githubDownload, mirror]) {
                const base = feed.httpOrigin + route + tag + '/';
                const url = base + metadata;
                const head = await fetch(url, { method: 'HEAD' });
                const raw = await (await fetch(url)).text();
                const info = parseUpdateInfo(raw, metadata, new URL(url));
                const selected = findFile(resolveFiles(info, new URL(base)), extension);
                const bytes = selected?.url.href === base + artifact ? await download(selected.url.href) : null;
                check(
                    channel + ' ' + route + metadata,
                    head.status === 200 &&
                        feedRecord?.digest === 'sha256:' + createHash('sha256').update(raw).digest('hex') &&
                        feedRecord.size === Buffer.byteLength(raw) &&
                        info.version === tag.slice(1) &&
                        info.path === artifact &&
                        bytes?.status === 200 &&
                        bytes.sha512 === info.sha512 &&
                        bytes.sha512 === selected?.info.sha512 &&
                        bytes.size === selected.info.size &&
                        entry?.size === bytes.size &&
                        entry.digest === 'sha256:' + bytes.sha256,
                    { artifact, resolved: selected?.url.href, bytes },
                );
            }
        }
    }

    const name = 'EVB-Viewer-' + stable.slice(1) + '-arm64-setup.exe';
    feed.setFault({ source: 'github', tag: stable, name, fault: 'corrupt' });
    const corrupted = await download(feed.httpsOrigin + paths.githubDownload + stable + '/' + name);
    const intact = await download(feed.httpsOrigin + paths.stableMirrorPublic + stable + '/' + name);
    feed.clearFaults();
    check(
        'corrupt GitHub copy',
        corrupted.size === intact.size && corrupted.sha256 !== intact.sha256 && intact.sha256 === feed.asset(stable, name)?.sha256,
        { corrupted, intact },
    );
    const controlUrl = feed.httpsOrigin + paths.control + 'state';
    const denied = await fetch(controlUrl);
    await denied.body?.cancel();
    const rejected = await fetch(controlUrl, {
        method: 'POST',
        headers: { authorization: 'Bearer ' + feed.controlToken, 'content-type': 'application/json' },
        body: JSON.stringify({ policy: { canaryPercent: 101 } }),
    });
    await rejected.body?.cancel();
    check('control requires authorization and a valid policy', denied.status === 401 && rejected.status === 400, {
        unauthorized: denied.status,
        invalid: rejected.status,
    });
    const initial = feed.policy();
    feed.setPolicy({ stableTags: [previousStable], canaryTag: stable, canaryPercent: 0 });
    await selection('stable', previousStable, 'disabled canary');
    feed.setPolicy({ canaryPercent: 100 });
    await selection('stable', stable, 'enabled canary');
    feed.setPolicy({ ...initial, withdrawnTags: [stable] });
    await selection('stable', previousStable, 'withdrawn Stable');
    feed.setPolicy({ withdrawnTags: [stable, previousStable] });
    await selection('stable', null, 'paused Stable');
    feed.setPolicy({ withdrawnTags: [nightly] });
    await selection('nightly', null, 'withdrawn Nightly');
    const disabled = await fetch(controlUrl, {
        method: 'POST',
        headers: { authorization: 'Bearer ' + feed.controlToken, 'content-type': 'application/json' },
        body: JSON.stringify({ policy: { withdrawnTags: [], activeNightlyTag: null } }),
    });
    await disabled.body?.cancel();
    check('control disabled the Nightly pointer', disabled.status === 200 && feed.policy().activeNightlyTag === null, {
        status: disabled.status,
    });
    await selection('nightly', null, 'inactive Nightly');
    feed.setPolicy(initial);
    feed.setFault({ source: 'mirror', tag: nightly, name: 'SHA256SUMS', fault: 'corrupt' });
    await selection('nightly', null, 'bad Nightly witness');
    feed.clearFaults();
    await selection('nightly', nightly, 'restored Nightly');
    return { ok: checks.every(({ ok }) => ok), checks };
}
