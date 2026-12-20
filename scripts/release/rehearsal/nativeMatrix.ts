/** Verify this runner's actual installers through the same Landing routes an old client uses.
 * Other architectures and the Android witness are fixtures, never counted as this leg's proof.
 */
import assert from 'node:assert/strict';
import { createHash } from 'node:crypto';
import { createReadStream } from 'node:fs';
import { lstat, readFile } from 'node:fs/promises';
import { join } from 'node:path';
import { parseUpdateInfo } from 'electron-updater/out/providers/Provider.js';
import * as v from 'valibot';
import { parseNightlyTag } from '@contracts/releaseChannels.mjs';
import { latestSchema, recordSchema } from './privateUpdateFeedSmoke';
import {
    PRIVATE_FEED_ROUTES as routes,
    syntheticDesktopRelease,
    type IPrivateFeedHandle,
    type IPrivateFeedReleaseInput,
} from './privateUpdateFeed';

export interface INativeTarget {
    readonly platform: 'linux' | 'win32' | 'darwin';
    readonly arch: 'x64' | 'arm64';
}

export function installerFiles({ platform, arch }: INativeTarget, tag: string) {
    const parsed = parseNightlyTag(tag);
    if (parsed?.baseVersion !== '0.0.1' || ![2, 3, 4].includes(parsed.sequence)) {
        throw new Error('Only the private Nightly slots can enter this rehearsal');
    }
    const base = 'EVB-Viewer-' + tag.slice(1) + '-';
    if (platform === 'linux') {
        return { primary: base + (arch === 'x64' ? 'amd64' : arch) + '.deb', other: [] };
    }
    if (platform === 'win32') {
        return { primary: base + arch + '-setup.exe', other: ['latest-win-' + arch + '.yml'] };
    }
    if (arch !== 'arm64') {
        throw new Error('The native macOS package requires Apple silicon');
    }
    return { primary: base + 'arm64.dmg', other: [base + 'arm64.zip', 'latest-mac.yml'] };
}

export async function hostRelease(target: INativeTarget, tag: string, directory: string): Promise<IPrivateFeedReleaseInput> {
    const { primary, other } = installerFiles(target, tag);
    const release = syntheticDesktopRelease(tag, { publishedAt: new Date().toISOString() });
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
    // Both providers append an ephemeral signed query at their redirect.
    assert.equal(location.origin + location.pathname, expected);
    assert.ok(response.body);
    return digest(response.body);
}

export async function verifyHostRelease(feed: IPrivateFeedHandle, target: INativeTarget, tag: string, directory: string) {
    const { primary, other } = installerFiles(target, tag);
    const base = feed.httpsOrigin;
    const latest = base + routes.landingLatest;
    const nightly = latest + '?channel=nightly';
    const activate = await fetch(base + routes.control + 'state', {
        method: 'POST',
        headers: { 'content-type': 'application/json', authorization: 'Bearer ' + feed.controlToken },
        signal: AbortSignal.timeout(30000),
        body: JSON.stringify({ loadTag: tag, policy: { activeNightlyTag: tag, withdrawnTags: [] } }),
    });
    assert.equal(activate.status, 200);
    await activate.arrayBuffer();
    assert.equal((await request(latest)).status, 503);
    const selected = v.parse(latestSchema, await (await request(nightly)).json());
    assert.equal(selected.release.tag, tag);
    const asset = selected.assets.find(({ name }) => name === primary);
    assert.ok(asset);
    assert.equal(asset.arch, target.arch);
    assert.equal(asset.platform, target.platform === 'darwin' ? 'macos' : target.platform === 'win32' ? 'windows' : 'linux');
    const record = v.parse(recordSchema, await (await request(base + routes.githubReleaseByTag + tag)).json());
    assert.equal(record.tag_name, tag);
    assert.equal(record.prerelease, true);
    const results = [];
    for (const name of [primary, ...other]) {
        const file = await digest(createReadStream(join(directory, name)));
        const entry = record.assets.find((item) => item.name === name);
        const remote = base + routes.githubDownload + tag + '/' + name;
        const mirror = base + routes.nightlyMirrorPublic + tag + '/' + name;
        assert.equal(entry?.browser_download_url, remote);
        assert.equal(entry?.size, file.size);
        assert.equal(entry?.digest, 'sha256:' + file.sha256);
        if (name === primary) {
            assert.equal(asset.downloadUrl, remote);
            assert.equal(asset.mirrorDownloadUrl, mirror);
            assert.equal(asset.size, file.size);
        }
        const route = name === primary ? base + routes.landingDownload + '/' + tag + '/' + name : remote;
        assert.deepEqual(await delivered(route, base + routes.githubAssets + tag + '/' + name), file);
        assert.deepEqual(await delivered(mirror, base + routes.nightlyMirrorObjects + tag + '/' + name), file);
        results.push({ name, ...file });
    }
    feed.setPolicy({ withdrawnTags: [tag] });
    assert.equal((await request(nightly)).status, 503);
    feed.setPolicy({ activeNightlyTag: null, withdrawnTags: [] });
    assert.equal((await request(nightly)).status, 503);
    return results;
}
