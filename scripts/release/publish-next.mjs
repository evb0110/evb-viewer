// Stage a native prerelease after reserve_nightly_tag pins the tag at target_sha.
// Publication is a separate local switch in cut-next.mjs.
// No package install, signing secrets, Electron release helpers, mirror writes or
// execution of downloaded files.
import assert from 'node:assert/strict';
import { mkdir, readdir, rename, writeFile } from 'node:fs/promises';
import { join } from 'node:path';
import { pathToFileURL } from 'node:url';
import { run } from './cut-release.mjs';
import { nightlyNotes, planNightly, readRemoteTagSha, verifyNightlyRelease } from './cut-next.mjs';
import { nativeInstallerNames, nativeTargets, verifyNativeMatrix } from './nativeArtifacts.ts';

const api = 'repos/{owner}/{repo}';

/**
 * Sorts the selected build artifacts into public files and receipts.
 * @param {string} root @param {string} version @param {'stable' | 'native'} channel
 * @param {import('./nativeArtifacts.ts').TNativePlatforms} [platforms]
 */
export async function collect(root, version, channel, platforms = 'all') {
    const targets = nativeTargets(platforms);
    const assets = join(root, 'assets');
    const receipts = join(root, 'receipts');
    const input = join(root, 'legs');
    const legs = await readdir(input, { withFileTypes: true });
    assert.equal(legs.length, Object.keys(targets).length, 'Unexpected native build artifact count');
    await mkdir(assets);
    await mkdir(receipts);
    for (const [name, target] of Object.entries(targets)) {
        // A failed-jobs rerun can retain legs from earlier attempts of the same run.
        /** @type {import('node:fs').Dirent | undefined} */
        const leg = legs.find((entry) => entry.isDirectory() && entry.name.startsWith(channel + '-' + name + '-'));
        assert.ok(leg, 'Missing native build artifact for ' + name);
        const directory = join(input, leg.name);
        const { primary, other } = nativeInstallerNames(target, version, channel === 'native' ? 'native-nightly' : 'stable');
        const receipt = 'native-build-binding-' + name + '.json';
        const files = [primary, ...other, receipt];
        assert.deepEqual((await readdir(directory)).sort(), files.sort(), 'Unexpected contents of ' + leg.name);
        for (const file of files) {
            await rename(join(directory, file), join(file === receipt ? receipts : assets, file));
        }
    }
    return { assets, receipts };
}

/** @param {string} raw @returns {number} */
function parseCreatedReleaseId(raw) {
    let parsed;
    try {
        parsed = JSON.parse(raw);
    } catch (error) {
        throw new Error('Malformed JSON response when creating Nightly draft release', { cause: error });
    }
    const id = typeof parsed === 'object' && parsed !== null ? parsed.id : undefined;
    if (typeof id !== 'number' || !Number.isSafeInteger(id) || id < 1) {
        throw new Error('Missing numeric release ID in GitHub create-release response');
    }
    return id;
}

/**
 * Verifies the requested packages, uploads and verifies the draft assets
 * and tag, then writes the manifest without publishing the draft.
 * @param {{sha: string, version: string, tag: string, platforms?: import('./nativeArtifacts.ts').TNativePlatforms}} plan
 * @param {string} root
 * @param {typeof run} [execute]
 */
export async function draftNightly({ sha, version, tag, platforms = 'all' }, root, execute = run) {
    assert.equal(tag, 'native-v' + version);
    const { assets, receipts } = await collect(root, version, 'native', platforms);
    const verified = await verifyNativeMatrix(sha, version, assets, receipts, 'native-nightly', platforms);
    const files = verified.map(({ name, size, sha256 }) => ({ name, size, digest: 'sha256:' + sha256 }));
    files.sort((a, b) => (a.name < b.name ? -1 : a.name > b.name ? 1 : 0));
    // Only the reservation job may create the tag, while main still points to sha.
    assert.equal(readRemoteTagSha(tag, execute), sha, 'Existing release tag points to a different commit');
    const createdRaw = execute('gh', [
        'api',
        '--method',
        'POST',
        api + '/releases',
        '-f',
        'tag_name=' + tag,
        '-f',
        'target_commitish=' + sha,
        '-f',
        'name=EVB Viewer Nightly ' + version,
        '-f',
        'body=' + nightlyNotes(platforms),
        '-F',
        'draft=true',
        '-F',
        'prerelease=true',
        '-f',
        'make_latest=false',
    ]);
    const releaseId = parseCreatedReleaseId(createdRaw);
    execute('gh', ['release', 'upload', tag, ...files.map((file) => join(assets, file.name))]);
    verifyNightlyRelease({ execute, tag, sha, version, releaseId, files, draft: true, platforms });
    const manifest = { tag, sha, version, releaseId, files, platforms };
    await writeFile(join(root, `native-release-${version}.json`), JSON.stringify(manifest, null, 2) + '\n', { flag: 'wx' });
    return manifest;
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
    const { GITHUB_SHA: sha, GITHUB_RUN_ID: runId, EVB_RELEASE_VERSION: version, RUNNER_TEMP: root } = process.env;
    assert.ok(sha && runId && version && root);
    assert.equal(run('git', ['rev-parse', 'HEAD']), sha);
    const platforms = process.env.EVB_NATIVE_PLATFORMS;
    assert.ok(platforms === 'all' || platforms === 'mac');
    const plan = planNightly({ candidate: { sha, version, runId }, allowReservedTag: true });
    const result = await draftNightly({ ...plan, platforms }, join(root, 'native-release'));
    console.log(JSON.stringify(result));
}
