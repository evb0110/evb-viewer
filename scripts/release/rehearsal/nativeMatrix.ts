/**
 * Exercise the real Next endpoint with this runner's signed packages.
 * Other architectures are clearly labelled fixtures, never installation evidence.
 */
import assert from 'node:assert/strict';
import { createHash } from 'node:crypto';
import { createReadStream } from 'node:fs';
import { lstat, readFile } from 'node:fs/promises';
import { join } from 'node:path';
import { parseUpdateInfo } from 'electron-updater/out/providers/Provider.js';
import * as v from 'valibot';
import { parseNightlyTag } from '@contracts/releaseChannels.mjs';
import { parseNextReleaseVersion } from '../../../landing/shared/nextRelease';
import { nativeInstallerNames, nativeMatrix, type INativeTarget } from '../nativeArtifacts';
import { recordSchema } from './privateUpdateFeedSmoke';
import {
    PRIVATE_FEED_ROUTES as routes,
    electronBuilderFeed,
    fixtureBytes,
    type IPrivateFeedHandle,
    type IPrivateFeedReleaseInput,
} from './privateUpdateFeed';

export type { INativeTarget } from '../nativeArtifacts';

const nextSchema = v.object({
    release: v.object({ tag: v.string() }),
    assets: v.array(
        v.object({
            name: v.string(),
            size: v.number(),
            browser_download_url: v.string(),
            platform: v.string(),
            kind: v.picklist(['installer', 'updater']),
            arch: v.string(),
        }),
    ),
});

export function syntheticNextRelease(tag: string): IPrivateFeedReleaseInput {
    const version = parseNextReleaseVersion(tag);
    assert.ok(version, 'Expected a Next tag');
    const assets = [];
    for (const target of Object.values(nativeMatrix)) {
        const { primary, other } = nativeInstallerNames(target, version);
        const name = target.platform === 'darwin' ? other[0] : primary;
        assert.ok(name);
        const bytes = fixtureBytes(name);
        for (const file of [primary, ...other]) {
            const source = file.endsWith('.yml')
                ? electronBuilderFeed(version, { name, bytes })
                : file === name
                  ? bytes
                  : fixtureBytes(file);
            assets.push({ name: file, source });
        }
    }
    return { tag, assets, publishedAt: new Date().toISOString() };
}

export function installerFiles({ platform, arch }: INativeTarget, tag: string) {
    const version = parseNextReleaseVersion(tag);
    const parsed = parseNightlyTag('v' + version);
    if (!version || parsed?.baseVersion !== '0.0.1' || ![2, 3, 4].includes(parsed.sequence)) {
        throw new Error('Only the private Next slots can enter this rehearsal');
    }
    return nativeInstallerNames({ platform, arch }, version);
}

export async function hostRelease(target: INativeTarget, tag: string, directory: string): Promise<IPrivateFeedReleaseInput> {
    const { primary, other } = installerFiles(target, tag);
    const release = syntheticNextRelease(tag);
    const replacements = new Map<string, string>();
    for (const name of [primary, ...other]) {
        const file = join(directory, name);
        const stat = await lstat(file);
        if (!stat.isFile() || !stat.size || !release.assets.some((asset) => asset.name === name)) {
            throw new Error('Invalid native rehearsal asset ' + name);
        }
        if (name.endsWith('.yml')) {
            // A valid hash for another architecture must not pass this runner's check.
            const feed = parseUpdateInfo(await readFile(file, 'utf8'), name, new URL('file:///' + name));
            assert.equal(feed.path, target.platform === 'darwin' ? other[0] : primary);
        }
        replacements.set(name, file);
    }
    return {
        ...release,
        assets: release.assets.map(({ name, source }) => ({ name, source: replacements.get(name) ?? source })),
    };
}

async function digest(source: AsyncIterable<Uint8Array>) {
    const hash = createHash('sha256');
    let size = 0;
    for await (const chunk of source) {
        size += chunk.byteLength;
        hash.update(chunk);
    }
    return { sha256: hash.digest('hex'), size };
}

const request = (url: string) => fetch(url, { signal: AbortSignal.timeout(60000) });

async function delivered(url: string, expected: string) {
    const response = await request(url);
    assert.equal(response.status, 200);
    const location = new URL(response.url);
    assert.ok(response.redirected);
    assert.equal(location.origin + location.pathname, expected);
    assert.ok(response.body);
    return digest(response.body);
}

export async function verifyHostRelease(feed: IPrivateFeedHandle, target: INativeTarget, tag: string, directory: string) {
    const { primary, other } = installerFiles(target, tag);
    const base = feed.httpsOrigin;
    const latest = base + routes.landingLatest;
    const nightly = latest + '?channel=nightly';
    const next = base + routes.landingNext;
    const activate = await fetch(base + routes.control + 'state', {
        method: 'POST',
        headers: { 'content-type': 'application/json', authorization: 'Bearer ' + feed.controlToken },
        signal: AbortSignal.timeout(30000),
        body: JSON.stringify({ loadTag: tag, policy: { activeNextTag: tag, withdrawnTags: [] } }),
    });
    assert.equal(activate.status, 200);
    await activate.arrayBuffer();
    assert.equal((await request(latest)).status, 503);
    assert.equal((await request(nightly)).status, 503);
    const response = await request(next);
    assert.equal(response.status, 200, 'Next did not select ' + tag);
    const selected = v.parse(nextSchema, await response.json());
    assert.equal(selected.release.tag, tag);
    assert.equal(selected.assets.length, 9);
    const asset = selected.assets.find(({ name }) => name === primary);
    assert.ok(asset);
    assert.equal(asset.kind, 'installer');
    assert.equal(asset.arch, target.arch);
    assert.equal(asset.platform, target.platform === 'darwin' ? 'macos' : target.platform === 'win32' ? 'windows' : 'linux');
    const record = v.parse(recordSchema, await (await request(base + routes.githubReleaseByTag + tag)).json());
    assert.equal(record.tag_name, tag);
    assert.equal(record.prerelease, true);
    assert.equal(record.assets.length, 9);
    const results = [];
    for (const name of [primary, ...other]) {
        const file = await digest(createReadStream(join(directory, name)));
        const entry = record.assets.find((item) => item.name === name);
        const remote = base + routes.githubDownload + tag + '/' + name;
        const listed = selected.assets.find((item) => item.name === name);
        assert.equal(entry?.browser_download_url, remote);
        assert.equal(entry?.size, file.size);
        assert.equal(entry?.digest, 'sha256:' + file.sha256);
        assert.equal(listed?.browser_download_url, remote);
        assert.equal(listed.size, file.size);
        assert.equal(listed.kind, name === primary ? 'installer' : 'updater');
        assert.equal(listed.arch, target.arch);
        assert.equal(listed.platform, asset.platform);
        assert.deepEqual(await delivered(remote, base + routes.githubAssets + tag + '/' + name), file);
        for (const mirror of [routes.nightlyMirrorPublic, routes.stableMirrorPublic]) {
            assert.equal((await request(base + mirror + tag + '/' + name)).status, 404);
        }
        results.push({ name, ...file });
    }
    feed.setPolicy({ withdrawnTags: [tag] });
    assert.equal((await request(next)).status, 503);
    feed.setPolicy({ activeNextTag: null, withdrawnTags: [] });
    assert.equal((await request(next)).status, 503);
    return results;
}
