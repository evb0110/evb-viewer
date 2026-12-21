// Publishes the Next prerelease after reserve_next_tag pins the tag at target_sha.
// No package install, signing secrets, Electron release helpers, mirror writes or
// execution of downloaded files.
import assert from 'node:assert/strict';
import { mkdir, readdir, rename } from 'node:fs/promises';
import { join } from 'node:path';
import { pathToFileURL } from 'node:url';
import { run } from './cut-release.mjs';
import { planNext } from './cut-next.mjs';
import { nativeInstallerNames, nativeMatrix, verifyNativeMatrix } from './nativeArtifacts.ts';

const api = 'repos/{owner}/{repo}';

/** @param {string} root @param {string} version */
async function collect(root, version) {
    const assets = join(root, 'assets');
    const receipts = join(root, 'receipts');
    const input = join(root, 'legs');
    const legs = await readdir(input, { withFileTypes: true });
    assert.equal(legs.length, Object.keys(nativeMatrix).length, 'Expected the five Next build artifacts');
    await mkdir(assets);
    await mkdir(receipts);
    for (const [name, target] of Object.entries(nativeMatrix)) {
        // A failed-jobs rerun can retain legs from earlier attempts of the same run.
        const leg = legs.find((entry) => entry.isDirectory() && entry.name.startsWith('next-' + name + '-'));
        assert.ok(leg, 'Missing Next build artifact for ' + name);
        const directory = join(input, leg.name);
        const { primary, other } = nativeInstallerNames(target, version);
        const receipt = 'native-build-binding-' + name + '.json';
        const files = [primary, ...other, receipt];
        assert.deepEqual((await readdir(directory)).sort(), files.sort(), 'Unexpected contents of ' + leg.name);
        for (const file of files) {
            await rename(join(directory, file), join(file === receipt ? receipts : assets, file));
        }
    }
    return { assets, receipts };
}

/**
 * @param {{sha: string, version: string, tag: string}} plan
 * @param {string} root
 * @param {typeof run} [execute]
 */
export async function publishNext({ sha, version, tag }, root, execute = run) {
    assert.equal(tag, 'next-v' + version);
    const { assets, receipts } = await collect(root, version);
    const verified = await verifyNativeMatrix(sha, version, assets, receipts);
    const files = verified.map(({ name, size, sha256 }) => ({ name, size, digest: 'sha256:' + sha256, state: 'uploaded' }));
    files.sort((a, b) => (a.name < b.name ? -1 : a.name > b.name ? 1 : 0));
    const ref = 'refs/tags/' + tag;
    const title = 'EVB Viewer Next ' + version;
    const notes = 'Opt-in preview for macOS, Windows and Linux. Installs alongside EVB Viewer and uses a separate profile and update feed.';
    const create = ['api', '--method', 'POST'];
    // Accept an existing tag only if it points at exact `sha` (created earlier by
    // reserve_next_tag while target_sha was still main's head). Never move or
    // recreate a tag, and never overwrite a release.
    let existingTagSha = '';
    try {
        existingTagSha = execute('gh', ['api', api + '/git/ref/tags/' + tag, '--jq', '.object.sha']);
    } catch (error) {
        const detail =
            error instanceof Error
                ? [
                      error.message,
                      'stderr' in error ? String(error.stderr ?? '') : '',
                      'stdout' in error ? String(error.stdout ?? '') : '',
                  ].join('\n')
                : String(error);
        if (!/\b404\b|Not Found/iu.test(detail)) {
            throw error;
        }
    }
    if (existingTagSha) {
        assert.equal(existingTagSha, sha, 'Existing Next tag points to a different commit');
    } else {
        // next-v* does not match release.yml's v* push trigger, and tags created by
        // the workflow token do not trigger workflows anyway. An interrupted attempt
        // reserves its own version and leaves its draft intact.
        execute('gh', [...create, api + '/git/refs', '-f', 'ref=' + ref, '-f', 'sha=' + sha]);
    }
    const id = execute('gh', [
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
        '--jq',
        '.id',
    ]);
    assert.match(id, /^[1-9]\d*$/u);
    const release = api + '/releases/' + id;
    execute('gh', ['release', 'upload', tag, ...files.map((file) => join(assets, file.name))]);
    /** @param {boolean} draft */
    function verify(draft) {
        const remote = execute('gh', [
            'api',
            release,
            '--jq',
            '{tag_name, draft, prerelease, assets: [.assets[] | {name,size,digest,state}] | sort_by(.name)}',
        ]);
        assert.deepEqual(
            JSON.parse(remote),
            { tag_name: tag, draft, prerelease: true, assets: files },
            'Unexpected Next release or asset digest',
        );
        assert.equal(execute('gh', ['api', api + '/git/ref/tags/' + tag, '--jq', '.object.sha']), sha, 'Next tag moved');
    }
    verify(true);
    execute('gh', ['api', '--method', 'PATCH', release, '-F', 'draft=false', '-F', 'prerelease=true', '-f', 'make_latest=false']);
    verify(false);
    return { tag, sha, id, files };
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
    const { GITHUB_SHA: sha, GITHUB_RUN_ID: runId, EVB_RELEASE_VERSION: version, RUNNER_TEMP: root } = process.env;
    assert.ok(sha && runId && version && root);
    assert.equal(run('git', ['rev-parse', 'HEAD']), sha);
    const plan = planNext({ candidate: { sha, version, runId }, allowReservedTag: true });
    const result = await publishNext(plan, join(root, 'next-release'));
    console.log(JSON.stringify(result));
}
