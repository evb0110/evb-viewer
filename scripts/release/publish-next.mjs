// Stage a native prerelease after reserve_next_tag pins the tag at target_sha.
// Publication is a separate local switch in cut-next.mjs.
// No package install, signing secrets, Electron release helpers, mirror writes or
// execution of downloaded files.
import assert from 'node:assert/strict';
import { mkdir, readdir, rename, writeFile } from 'node:fs/promises';
import { join } from 'node:path';
import { pathToFileURL } from 'node:url';
import { run } from './cut-release.mjs';
import { isGitHubNotFoundError, planNext, readRemoteTagSha, verifyNextRelease } from './cut-next.mjs';
import { nativeInstallerNames, nativeTargets, verifyNativeMatrix } from './nativeArtifacts.ts';

const api = 'repos/{owner}/{repo}';

/**
 * Sorts the selected build artifacts into public files and receipts.
 * @param {string} root @param {string} version @param {'next' | 'stable' | 'native'} [channel]
 * @param {import('./nativeArtifacts.ts').TNativePlatforms} [platforms]
 */
export async function collect(root, version, channel = 'next', platforms = 'all') {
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
        const { primary, other } = nativeInstallerNames(target, version, channel === 'native' ? 'native-nightly' : undefined);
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
        throw new Error('Malformed JSON response when creating Next draft release', { cause: error });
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
 * @param {{sha: string, version: string, tag: string, product?: 'next' | 'native', platforms?: import('./nativeArtifacts.ts').TNativePlatforms}} plan
 * @param {string} root
 * @param {typeof run} [execute]
 */
export async function draftNext({ sha, version, tag, product = 'next', platforms = 'all' }, root, execute = run) {
    assert.equal(tag, product + '-v' + version);
    const native = product === 'native';
    assert.ok(platforms === 'all' || (native && platforms === 'mac'));
    const { assets, receipts } = await collect(root, version, product, platforms);
    const verified = await verifyNativeMatrix(sha, version, assets, receipts, native ? 'native-nightly' : 'nightly', platforms);
    const files = verified.map(({ name, size, sha256 }) => ({ name, size, digest: 'sha256:' + sha256 }));
    files.sort((a, b) => (a.name < b.name ? -1 : a.name > b.name ? 1 : 0));
    const ref = 'refs/tags/' + tag;
    const title = (native ? 'EVB Viewer Nightly ' : 'EVB Viewer Next ') + version;
    const notes = native
        ? 'Experimental build for ' +
          (platforms === 'mac' ? 'Apple silicon Macs' : 'macOS, Windows and Linux') +
          '. Replaces EVB Viewer and shares its profile. Back up your work before installing.'
        : 'Opt-in preview for macOS, Windows and Linux. Installs alongside EVB Viewer and uses a separate profile and update feed.';
    const create = ['api', '--method', 'POST'];
    // Accept an existing tag only if it points at exact `sha` (created earlier by
    // reserve_next_tag while target_sha was still main's head). Never move or
    // recreate a tag, and never overwrite a release.
    let existingTagSha = '';
    try {
        existingTagSha = readRemoteTagSha(tag, execute);
    } catch (error) {
        if (!isGitHubNotFoundError(error)) {
            throw error;
        }
    }
    if (existingTagSha || native) {
        assert.equal(existingTagSha, sha, 'Existing release tag points to a different commit');
    } else {
        // next-v* does not match release.yml's v* push trigger, and tags created by
        // the workflow token do not trigger workflows anyway. An interrupted attempt
        // reserves its own version and leaves its draft intact.
        execute('gh', [...create, api + '/git/refs', '-f', 'ref=' + ref, '-f', 'sha=' + sha]);
    }
    const createdRaw = execute('gh', [
        ...create,
        api + '/releases',
        '-f',
        'tag_name=' + tag,
        '-f',
        'target_commitish=' + sha,
        '-f',
        'name=' + title,
        '-f',
        'body=' + notes,
        '-F',
        'draft=true',
        '-F',
        'prerelease=true',
        '-f',
        'make_latest=false',
    ]);
    const releaseId = parseCreatedReleaseId(createdRaw);
    execute('gh', ['release', 'upload', tag, ...files.map((file) => join(assets, file.name))]);
    verifyNextRelease({ execute, tag, sha, version, releaseId, files, draft: true, product, platforms });
    const manifest = { tag, sha, version, releaseId, files, ...(native && { platforms }) };
    await writeFile(join(root, `${product}-release-${version}.json`), JSON.stringify(manifest, null, 2) + '\n', { flag: 'wx' });
    return manifest;
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
    const { GITHUB_SHA: sha, GITHUB_RUN_ID: runId, EVB_RELEASE_VERSION: version, RUNNER_TEMP: root } = process.env;
    assert.ok(sha && runId && version && root);
    assert.equal(run('git', ['rev-parse', 'HEAD']), sha);
    const product = process.env.EVB_NATIVE_NIGHTLY === 'true' ? 'native' : 'next';
    const platforms = process.env.EVB_NATIVE_PLATFORMS;
    assert.ok(platforms === 'all' || (product === 'native' && platforms === 'mac'));
    const plan = planNext({ product, candidate: { sha, version, runId }, allowReservedTag: true });
    const result = await draftNext({ ...plan, product, platforms }, join(root, 'next-release'));
    console.log(JSON.stringify(result));
}
